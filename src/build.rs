//! `r-engine build`: exports the project a Rojo project file, roots, snapshots or mounts define as a place file
//! (`.rbxl` binary or `.rbxlx` XML), using the same mount pipeline `run` and `record` test with. No script runs; the
//! engine's own starting instances (its Camera, its services, the local player a run adds) are left out, so the file is
//! the project's tree as the run sees it, without runtime scaffolding.
//!
//! `r-engine build --rojo <file.project.json> -o <out.rbxlx> [engine project options]` prints a JSON summary with the
//! output path, format, byte size, instance and service counts and the mount's warnings.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use mlua::Lua;
use rbx_dom_weak::{
    InstanceBuilder, WeakDom, ustr,
    types::{self as dom, UniqueId, Variant, VariantType},
};
use rbx_reflection::DataType;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value as Json, json};

use crate::{
    Engine, InstanceId, K, NameId, Options, RunContext, Str, Value,
    dom::flags,
    launch,
    mount::ProjectSpec,
    project,
    record::encode,
};

const USAGE: &str = "usage: r-engine build --rojo <file.project.json> -o <out.rbxl|out.rbxlx> [engine project options]
       r-engine build --roots \"<dir>;<dir>\" -o <out.rbxl|out.rbxlx> [--project <dir>] [--mount ...]
       r-engine build --snapshot <place.rbxl|out.rbxlx> -o <out.rbxl|out.rbxlx>
engine project options: --rojo <file.project.json> [--rojo-at Service/Name], --roots, --project, --place,
                        --mount, --instance, --snapshot, --snapshot-dir, --assets-at <Service.Path>,
                        --assets <prefix>,..., --repo, --offline, --verbose";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Binary,
    Xml,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Format::Binary => "rbxl",
            Format::Xml => "rbxlx",
        }
    }
}

/// The place format an output path names, by its extension (.rbxl binary, .rbxlx XML).
pub(crate) fn format_for(out: &std::path::Path) -> Result<Format, String> {
    let lower = out.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".rbxl") {
        Ok(Format::Binary)
    } else if lower.ends_with(".rbxlx") {
        Ok(Format::Xml)
    } else {
        Err(format!("output {} must end in .rbxl (binary place) or .rbxlx (XML place)", out.display()))
    }
}

struct BuildArgs {
    out: PathBuf,
    format: Format,
    engine: Vec<String>,
    assets_at: Option<String>,
    assets: Option<Vec<String>>,
}

fn parse(args: &[String]) -> Result<Option<BuildArgs>, String> {
    let args = launch::split_equals(args);
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        return Ok(None);
    }
    let mut out = None;
    let mut engine = Vec::new();
    let mut assets_at = None;
    let mut assets = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "-o" || arg == "--out" {
            let value = args.get(index + 1).ok_or_else(|| format!("{arg} needs a file path"))?;
            if out.replace(PathBuf::from(value)).is_some() {
                return Err("the output path is given more than once (-o / --out)".into());
            }
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--out=") {
            if value.is_empty() {
                return Err("--out needs a file path".into());
            }
            if out.replace(PathBuf::from(value)).is_some() {
                return Err("the output path is given more than once (-o / --out)".into());
            }
            index += 1;
        } else if arg == "--assets-at" || arg == "--assets" {
            let value = args.get(index + 1).ok_or_else(|| format!("{arg} needs a value"))?;
            if arg == "--assets-at" {
                assets_at = Some(value.clone());
            } else {
                assets = Some(value.split(',').map(|part| part.trim().trim_matches('/').to_string()).filter(|part| !part.is_empty()).collect());
            }
            index += 2;
        } else {
            engine.push(arg.clone());
            index += 1;
        }
    }
    let Some(out) = out else {
        return Err(format!("no output path: pass -o <out.rbxl|out.rbxlx> (or --out)\n{USAGE}"));
    };
    let format = format_for(&out)?;
    Ok(Some(BuildArgs { out, format, engine, assets_at, assets }))
}

/// What the engine creates before any project is mounted: its serials, stored properties, attributes and tags. The build
/// exports only what the mount added or changed relative to this.
pub(crate) struct Baseline {
    nodes: HashMap<u32, BaselineNode>,
}

struct BaselineNode {
    props: Vec<(NameId, Value)>,
    attributes: Vec<(Str, Value)>,
    tags: Vec<Str>,
}

fn stored_props(instance: &crate::dom::Instance) -> Vec<(NameId, Value)> {
    instance.props().iter().filter(|(_, value)| !matches!(value, Value::Nil)).map(|(name, value)| (name, value.clone())).collect()
}

impl Baseline {
    fn capture(engine: &Engine) -> Self {
        let state = engine.state.borrow();
        let game = engine.world().game;
        let mut nodes = HashMap::new();
        for id in state.dom.descendants(game).into_iter().chain(std::iter::once(game)) {
            let instance = state.dom.at(id);
            nodes.insert(
                instance.serial,
                BaselineNode {
                    props: stored_props(instance),
                    attributes: instance.cold().attributes.as_slice().to_vec(),
                    tags: instance.cold().tags.iter().cloned().collect(),
                },
            );
        }
        Self { nodes }
    }
}

fn instance_from(engine: Options) -> Result<(Lua, Rc<Engine>), String> {
    let engine = Engine::new(engine)?;
    let lua = Lua::new();
    crate::lua::start(&lua, &engine).map_err(|error| error.to_string())?;
    Ok((lua, engine))
}

pub(crate) fn baseline(options: &Options) -> Result<Baseline, String> {
    let (lua, engine) = instance_from(options.clone())?;
    let captured = Baseline::capture(&engine);
    drop(lua);
    engine.teardown();
    Ok(captured)
}

fn props_equal(current: &[(NameId, Value)], baseline: &[(NameId, Value)]) -> bool {
    if current.len() != baseline.len() {
        return false;
    }
    current.iter().all(|(name, value)| baseline.iter().any(|(other, old)| other == name && old.same(value)))
}

fn attributes_equal(current: &[(Str, Value)], baseline: &[(Str, Value)]) -> bool {
    current.len() == baseline.len() && current.iter().zip(baseline).all(|((name, value), (other, old))| name.as_bytes() == other.as_bytes() && old.same(value))
}

fn tags_equal(current: &[Str], baseline: &[Str]) -> bool {
    current.len() == baseline.len() && current.iter().zip(baseline).all(|(name, other)| name.as_bytes() == other.as_bytes())
}

fn fingerprint_differs(state: &crate::State, id: InstanceId, baseline: &BaselineNode) -> bool {
    let instance = state.dom.at(id);
    !props_equal(&stored_props(instance), &baseline.props)
        || !attributes_equal(instance.cold().attributes.as_slice(), &baseline.attributes)
        || !tags_equal(&instance.cold().tags, &baseline.tags)
}

fn materialize_lazy(engine: &Rc<Engine>, game: InstanceId) {
    let mut stack = vec![game];
    while let Some(id) = stack.pop() {
        let (lazy, children) = {
            let state = engine.state.borrow();
            let instance = state.dom.at(id);
            (instance.has(flags::LAZY_PENDING), instance.children.to_vec())
        };
        if lazy {
            project::materialize_lazy(&mut engine.state.borrow_mut(), &engine.reflection, id);
            stack.extend(engine.state.borrow().dom.at(id).children.iter().copied());
        } else {
            stack.extend(children);
        }
    }
}

#[derive(Clone)]
enum PropKind {
    Serialized(&'static DataType<'static>),
    Extra(crate::reflection::EngineType),
    Reference,
}

#[derive(Clone)]
struct Prop {
    dom_name: rbx_dom_weak::Ustr,
    stored: NameId,
    sibling: Option<NameId>,
    kind: PropKind,
}

fn plan_for(engine: &Engine, class: crate::ClassId) -> Vec<Prop> {
    let class_name = &*engine.reflection.class(class).name;
    let reserved = |property: &str| matches!(property, "Parent" | "Name" | "ClassName" | "Tags" | "Attributes" | "Source");
    let mut serialized_names: FxHashSet<&'static str> = FxHashSet::default();
    let mut props = Vec::new();
    for (property, data_type) in encode::serialized_properties(class_name) {
        if reserved(property) {
            continue;
        }
        let own = engine.reflection.name_id(property);
        let stored = match (class_name, property) {
            ("IntConstrainedValue" | "DoubleConstrainedValue", "value") => K::Value as NameId,
            (_, "Health_XML") => match engine.reflection.name_id("Health") {
                Some(health) => health,
                None => continue,
            },
            _ => match own {
                Some(name) => name,
                None => continue,
            },
        };
        let name = own.unwrap_or(stored);
        let sibling = engine.reflection.content_sibling(class, name);
        let is_ref = matches!(data_type, DataType::Value(VariantType::Ref));
        serialized_names.insert(property);
        props.push(Prop {
            dom_name: ustr(property),
            stored,
            sibling,
            kind: if is_ref { PropKind::Reference } else { PropKind::Serialized(data_type) },
        });
    }
    // Serialized in Studio's dump but unknown to rbx-dom's database: written with their Variant type's own encoding
    let info = engine.reflection.class(class);
    let mut extra: Vec<(String, NameId, crate::reflection::EngineType)> = info
        .properties
        .iter()
        .filter_map(|(&name, &index)| {
            let property = engine.reflection.property(index);
            let text = engine.reflection.name(name);
            (property.serialized && !reserved(text) && encode::dom_property(class_name, text).is_none() && !serialized_names.contains(text)).then_some((text.to_string(), name, property.engine_type))
        })
        .collect();
    crate::sort::by(&mut extra, |a, b| a.0.cmp(&b.0));
    for (text, stored, engine_type) in extra {
        let sibling = engine.reflection.content_sibling(class, stored);
        props.push(Prop { dom_name: ustr(&text), stored, sibling, kind: PropKind::Extra(engine_type) });
    }
    props
}

fn stored_value<'a>(state: &'a crate::State, id: InstanceId, name: NameId) -> Option<&'a Value> {
    match state.dom.at(id).stored(name) {
        Some(Value::Nil) | None => None,
        Some(value) => Some(value),
    }
}

fn prop_changed(state: &crate::State, id: InstanceId, baseline: &BaselineNode, prop: &Prop) -> bool {
    let names = [Some(prop.stored), prop.sibling].into_iter().flatten();
    names.into_iter().any(|name| {
        let now = stored_value(state, id, name);
        let old = baseline.props.iter().find(|(other, _)| *other == name).map(|(_, value)| value);
        match (now, old) {
            (None, None) => false,
            (Some(now), Some(old)) if now.same(old) => false,
            _ => true,
        }
    })
}

struct Exporter<'a> {
    engine: &'a Rc<Engine>,
    baseline: &'a Baseline,
    skip: FxHashSet<InstanceId>,
    included: FxHashMap<InstanceId, bool>,
    plans: HashMap<crate::ClassId, Rc<Vec<Prop>>>,
    refs: FxHashMap<InstanceId, dom::Ref>,
    pending_refs: Vec<(dom::Ref, rbx_dom_weak::Ustr, InstanceId)>,
    unique_ids: FxHashSet<UniqueId>,
    next_unique_index: u32,
    warnings: &'a mut Vec<String>,
    instances: usize,
}

impl<'a> Exporter<'a> {
    fn plan(&mut self, class: crate::ClassId) -> Rc<Vec<Prop>> {
        if let Some(plan) = self.plans.get(&class) {
            return plan.clone();
        }
        let plan = Rc::new(plan_for(self.engine, class));
        self.plans.insert(class, plan.clone());
        plan
    }

    fn is_included(&mut self, id: InstanceId) -> bool {
        if self.skip.contains(&id) {
            return false;
        }
        if let Some(&found) = self.included.get(&id) {
            return found;
        }
        let children: Vec<InstanceId> = self.engine.state.borrow().dom.at(id).children.to_vec();
        let mut child_included = false;
        for child in children {
            if self.is_included(child) {
                child_included = true;
            }
        }
        let keep = {
            let state = self.engine.state.borrow();
            let instance = state.dom.at(id);
            match self.baseline.nodes.get(&instance.serial) {
                Some(node) => child_included || fingerprint_differs(&state, id, node),
                None => true,
            }
        };
        self.included.insert(id, keep);
        keep
    }

    fn insert(&mut self, dom: &mut WeakDom, parent: dom::Ref, id: InstanceId) -> Result<dom::Ref, String> {
        let (class, name, serial) = {
            let state = self.engine.state.borrow();
            let instance = state.dom.at(id);
            (instance.class, instance.name.to_str_lossy().into_owned(), instance.serial)
        };
        let class_name = self.engine.reflection.class(class).name.to_string();
        let plan = self.plan(class);
        let baseline_node = self.baseline.nodes.get(&serial);
        let mut properties: Vec<(rbx_dom_weak::Ustr, Variant)> = Vec::new();
        let mut ref_props: Vec<(rbx_dom_weak::Ustr, InstanceId)> = Vec::new();
        {
            let state = self.engine.state.borrow();
            for prop in plan.iter() {
                if let Some(base) = baseline_node
                    && !prop_changed(&state, id, base, prop)
                {
                    continue;
                }
                match prop.kind {
                    PropKind::Reference => {
                        if let Some(Value::Instance(target)) = stored_value(&state, id, prop.stored) {
                            ref_props.push((prop.dom_name, *target));
                        }
                    }
                    PropKind::Serialized(data_type) => {
                        let variant = if let Some(sibling) = prop.sibling
                            && let Some(Value::String(uri)) = stored_value(&state, id, sibling)
                        {
                            encode::content_uri_to_variant(uri, data_type)
                        } else {
                            stored_value(&state, id, prop.stored).and_then(|value| encode::to_variant(self.engine, value, data_type, &|_| None))
                        };
                        if let Some(variant) = variant {
                            properties.push((prop.dom_name, variant));
                        }
                    }
                    PropKind::Extra(engine_type) => {
                        let variant = if let Some(sibling) = prop.sibling
                            && let Some(Value::String(uri)) = stored_value(&state, id, sibling)
                        {
                            Some(encode::content_uri_untyped(uri))
                        } else {
                            stored_value(&state, id, prop.stored).and_then(|value| encode::untyped_variant(self.engine, value, engine_type))
                        };
                        if let Some(variant) = variant {
                            properties.push((prop.dom_name, variant));
                        }
                    }
                }
            }
            let instance = state.dom.at(id);
            let known_attrs = encode::dom_property(&class_name, "Attributes").is_some();
            let attrs = instance.cold().attributes.as_slice();
            let attrs_changed = baseline_node.is_none_or(|base| !attributes_equal(attrs, &base.attributes));
            if known_attrs && !attrs.is_empty() && attrs_changed {
                let mut attributes = dom::Attributes::new();
                for (key, value) in attrs {
                    if let Some(variant) = crate::record::attribute_variant(self.engine, value) {
                        attributes.insert(key.to_str_lossy().into_owned(), variant);
                    } else if let Some(base) = baseline_node
                        && base.attributes.iter().any(|(other, old)| other.as_bytes() == key.as_bytes() && old.same(value))
                    {
                        // unchanged from what the engine itself had
                    } else {
                        let full_name = state.dom.full_name(&self.engine.reflection, id);
                        self.warnings.push(format!("{full_name}: attribute {key} is not serializable and was left out"));
                    }
                }
                if !attributes.is_empty() {
                    properties.push((ustr("Attributes"), Variant::Attributes(attributes)));
                }
            }
            let tags: Vec<Str> = instance.cold().tags.iter().cloned().collect();
            let tags_changed = baseline_node.is_none_or(|base| !tags_equal(&tags, &base.tags));
            if known_attrs && !tags.is_empty() && tags_changed {
                let list: Vec<String> = tags.iter().map(|tag| tag.to_str_lossy().into_owned()).collect();
                properties.push((ustr("Tags"), Variant::Tags(list.into())));
            }
            if let Some(unmodeled) = &instance.cold().unmodeled {
                for (name, value) in unmodeled.iter() {
                    if !properties.iter().any(|(property, _)| property.as_str() == name) {
                        properties.push((ustr(name), value.clone()));
                    }
                }
            }
        }
        // Scripts keep their source beside the instance; read it as the Source getter and Context.ReadSource do.
        let is_script = self.engine.reflection.is_k(class, crate::KClass::LuaSourceContainer);
        if is_script {
            let text = crate::lua::modules::read_source(self.engine, id).map_err(|error| error.to_string())?;
            if let Some(text) = text {
                let bytes: &[u8] = &text;
                if !bytes.is_empty() {
                    properties.push((ustr("Source"), Variant::String(String::from_utf8_lossy(bytes).into_owned())));
                }
            }
        }
        // Deterministic UniqueIds: rbx-dom replaces duplicates with the current time; keep the first and derive the rest.
        let unique_id_key = ustr("UniqueId");
        let mut deduped = Vec::with_capacity(properties.len());
        for (property, value) in properties {
            let value = match value {
                Variant::UniqueId(id) if property == unique_id_key && !self.unique_ids.insert(id) => {
                    let unique = loop {
                        let candidate = UniqueId::new(self.next_unique_index, id.time(), id.random());
                        self.next_unique_index = self.next_unique_index.wrapping_add(1);
                        if self.unique_ids.insert(candidate) {
                            break candidate;
                        }
                    };
                    Variant::UniqueId(unique)
                }
                Variant::UniqueId(id) => {
                    self.unique_ids.insert(id);
                    Variant::UniqueId(id)
                }
                other => other,
            };
            deduped.push((property, value));
        }
        let builder = InstanceBuilder::new(class_name.as_str()).with_name(name.as_str()).with_properties(deduped);
        let referent = dom.insert(parent, builder);
        self.refs.insert(id, referent);
        self.instances += 1;
        for (property, target) in ref_props {
            self.pending_refs.push((referent, property, target));
        }
        let children: Vec<InstanceId> = self.engine.state.borrow().dom.at(id).children.to_vec();
        for child in children {
            if self.is_included(child) {
                self.insert(dom, referent, child)?;
            }
        }
        Ok(referent)
    }
}

/// The place's WeakDom: its top-level services/instances and every project-created or project-changed instance below them.
/// Returns the DOM, the serialized root refs, the instance count and the mount's warnings. With `skip_harness`, the run's
/// harness fixture folder (`ReplicatedStorage.RInterfaceFixtures`) is left out.
fn export_place(engine: &Rc<Engine>, baseline: &Baseline, warnings: &mut Vec<String>, skip_harness: bool) -> Result<(WeakDom, Vec<dom::Ref>, usize, usize), String> {
    let game = engine.world().game;
    let skip: FxHashSet<InstanceId> = if skip_harness {
        let state = engine.state.borrow();
        crate::services::find_service(engine, game, "ReplicatedStorage")
            .and_then(|storage| state.dom.find_child(storage, b"RInterfaceFixtures"))
            .into_iter()
            .collect()
    } else {
        FxHashSet::default()
    };
    materialize_lazy(engine, game);
    let game_children: Vec<InstanceId> = engine.state.borrow().dom.at(game).children.to_vec();
    let mut exporter = Exporter {
        engine,
        baseline,
        skip,
        included: FxHashMap::default(),
        plans: HashMap::new(),
        refs: FxHashMap::default(),
        pending_refs: Vec::new(),
        unique_ids: FxHashSet::default(),
        next_unique_index: 0,
        warnings,
        instances: 0,
    };
    for &child in &game_children {
        exporter.is_included(child);
    }
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let mut roots = Vec::new();
    for id in game_children {
        if exporter.is_included(id) {
            roots.push(exporter.insert(&mut dom, root, id)?);
        }
    }
    for (referent, property, target) in exporter.pending_refs.clone() {
        let target = exporter.refs.get(&target).copied().unwrap_or_else(dom::Ref::none);
        if let Some(instance) = dom.get_by_ref_mut(referent) {
            instance.properties.insert(property, Variant::Ref(target));
        }
    }
    let services = roots.len();
    Ok((dom, roots, exporter.instances, services))
}

fn serialize(dom: &WeakDom, roots: &[dom::Ref], format: Format) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::with_capacity(64 * 1024);
    match format {
        Format::Binary => rbx_binary::to_writer(&mut bytes, dom, roots).map_err(|error| format!("write .rbxl: {error}"))?,
        Format::Xml => rbx_xml::to_writer_default(&mut bytes, dom, roots).map_err(|error| format!("write .rbxlx: {error}"))?,
    }
    Ok(bytes)
}

/// Builds the project to `args`' `-o` / `--out` and returns the JSON summary.
pub fn build(args: &[String]) -> Result<Json, String> {
    let Some(parsed) = parse(args)? else {
        return Err(USAGE.into());
    };
    let engine_args = launch::parse(&parsed.engine)?;
    let prepared = launch::prepare(&engine_args, &crate::default_repo())?;
    let has_source = prepared.rojo.is_some()
        || !prepared.roots.is_empty()
        || !engine_args.snapshots.is_empty()
        || prepared.snapshot_dir.is_some()
        || !prepared.mounts.is_empty();
    if !has_source {
        return Err(format!("nothing to build: name a project source (--rojo, --roots, --snapshot, --snapshot-dir or --mount)\n{USAGE}"));
    }
    let mut options = prepared.options.clone();
    // The build is a headless edit-state mount: no player, no scripts, no clock.
    options.mode = "edit".into();
    options.local_player = false;
    options.run_context = RunContext::Edit;
    options.clock_tape = crate::ClockTapeStart::Off;
    let spec = ProjectSpec {
        roots: prepared.roots.clone(),
        snapshots: engine_args.snapshots.clone(),
        snapshot_dir: prepared.snapshot_dir.clone(),
        mounts: prepared.mounts.clone(),
        model_assets: project::ModelAssetsOverride { mount: parsed.assets_at, prefixes: parsed.assets, scene: None },
        rojo: prepared.rojo.clone(),
    };

    let baseline = baseline(&options)?;
    let engine = Engine::new(options.clone())?;
    let emulator = match crate::Emulator::start(engine, &spec) {
        Ok(emulator) => emulator,
        Err(error) => return Err(error),
    };
    let mut warnings: Vec<String> = emulator.output().into_iter().filter(|line| line.kind == "warn" || line.kind == "error").map(|line| line.message).collect();
    let (dom, roots, instances, services) = export_place(&emulator.engine, &baseline, &mut warnings, false)?;
    let bytes = serialize(&dom, &roots, parsed.format)?;
    drop(emulator);

    let out = std::path::absolute(&parsed.out).unwrap_or_else(|_| parsed.out.clone());
    if let Some(parent) = out.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    crate::files::write_atomic(&out, &bytes).map_err(|error| format!("{}: {error}", out.display()))?;
    Ok(json!({
        "status": "ok",
        "out": out.to_string_lossy(),
        "format": parsed.format.name(),
        "bytes": bytes.len(),
        "instances": instances,
        "services": services,
        "warnings": warnings,
    }))
}

/// Writes `engine`'s current place to `out` (.rbxl or .rbxlx), relative to `baseline`: the instances the project or
/// scripts added or changed. `skip_harness` leaves the run's harness fixture folder out. Returns the summary fields
/// (`out`, `format`, `bytes`, `instances`, `services`, `warnings`).
pub(crate) fn save_snapshot(engine: &Rc<Engine>, baseline: &Baseline, out: &Path, skip_harness: bool, warnings: &mut Vec<String>) -> Result<Json, String> {
    let format = format_for(out)?;
    let (dom, roots, instances, services) = export_place(engine, baseline, warnings, skip_harness)?;
    let bytes = serialize(&dom, &roots, format)?;
    let out = std::path::absolute(out).unwrap_or_else(|_| out.to_path_buf());
    if let Some(parent) = out.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    crate::files::write_atomic(&out, &bytes).map_err(|error| format!("{}: {error}", out.display()))?;
    Ok(json!({
        "out": out.to_string_lossy().into_owned(),
        "format": format.name(),
        "bytes": bytes.len(),
        "instances": instances,
        "services": services,
        "warnings": warnings,
    }))
}

/// `r-engine build ...`: prints the JSON summary on success; errors go to stderr with exit 1 (build error) or 2 (usage).
pub fn cli(args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return 0;
    }
    match build(args) {
        Ok(summary) => {
            println!("{}", serde_json::to_string(&summary).unwrap_or_default());
            0
        }
        Err(error) => {
            eprintln!("r-engine build: {error}");
            let usage = error.contains("usage:") || error.starts_with("nothing to build:") || error.starts_with("no output path") || error.contains("must end in") || error.starts_with("the output path");
            if usage { 2 } else { 1 }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("r-engine-build-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &std::path::Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn project(dir: &std::path::Path) -> String {
        write(&dir.join("src/ReplicatedStorage/Shared/Counter.luau"), "local Count = 0\nreturn { Bump = function() Count += 1 return Count end }\n");
        write(&dir.join("src/ServerScriptService/Main.server.luau"), "local Counter = require(game:GetService('ReplicatedStorage').Shared.Counter)\nprint('main', Counter.Bump())\n");
        write(&dir.join("src/StarterPlayer/StarterPlayerScripts/Hud.client.luau"), "print('hud', script.Parent.ClassName)\n");
        write(
            &dir.join("src/Workspace/Thing.model.json"),
            r#"{"className":"Part","properties":{"Size":[4,1,2],"Anchored":true,"Color":[1,0,0]}}"#,
        );
        let file = dir.join("default.project.json");
        write(
            &file,
            r#"{
                "name": "BuildTest",
                "tree": {
                    "$className": "DataModel",
                    "ReplicatedStorage": {"$path": "src/ReplicatedStorage"},
                    "ServerScriptService": {"$path": "src/ServerScriptService"},
                    "StarterPlayer": {
                        "StarterPlayerScripts": {"$path": "src/StarterPlayer/StarterPlayerScripts"}
                    },
                    "Workspace": {
                        "$path": "src/Workspace",
                        "Model": {
                            "$className": "Model",
                            "$attributes": {"Rojo_Target_PrimaryPart": "door"},
                            "Door": {"$className": "Part", "$attributes": {"Rojo_Id": "door"}, "$properties": {"Size": [2, 4, 1], "Anchored": true}}
                        }
                    },
                    "Players": {"$properties": {"CharacterAutoLoads": false}},
                    "Lighting": {"$properties": {"ClockTime": 12, "Brightness": 3}}
                }
            }"#,
        );
        file.to_string_lossy().into_owned()
    }

    fn args(project: &str, out: &std::path::Path) -> Vec<String> {
        ["build", "--rojo", project, "-o", &out.to_string_lossy()].iter().map(|s| s.to_string()).collect()
    }

    /// Read a built place into a fresh engine (--snapshot) and dump what scripts see, normalized by full name.
    fn reloaded(out: &std::path::Path) -> String {
        let options = Options { mode: "edit".into(), run_context: RunContext::Edit, local_player: false, ..Options::default() };
        let engine = Engine::new(options).unwrap();
        let spec = ProjectSpec { snapshots: vec![out.to_string_lossy().into_owned()], ..ProjectSpec::default() };
        let emulator = crate::Emulator::start(engine, &spec).unwrap();
        let engine = &emulator.engine;
        let state = engine.state.borrow();
        let game = engine.world().game;
        let mut lines = Vec::new();
        fn walk(engine: &Engine, state: &crate::State, id: InstanceId, depth: usize, out: &mut Vec<String>) {
            let instance = state.dom.at(id);
            let class = &*engine.reflection.class(instance.class).name;
            let full = state.dom.full_name(&engine.reflection, id);
            if ["Workspace", "ReplicatedStorage", "ServerScriptService", "StarterPlayer", "Players", "Lighting", "Model"].contains(&class)
                || full.contains("Thing")
                || full.contains("Door")
                || full.contains("Main")
                || full.contains("Hud")
                || full.contains("Counter")
                || full.contains("Shared")
                || full.contains("Model")
                || full.contains("StarterPlayerScripts")
            {
                let mut extra = Vec::new();
                if let Some(Value::Vector3(size)) = state.dom.at(id).stored(engine.reflection.name_id("Size").unwrap()) {
                    extra.push(format!("Size={},{},{}", size.x, size.y, size.z));
                }
                if full.contains("Thing") || full.contains("Door") {
                    if let Some(v) = state.dom.at(id).stored(engine.reflection.name_id("Anchored").unwrap()) {
                        extra.push(format!("Anchored={:?}", v.as_bool()));
                    }
                }
                if let Some(source) = crate::lua::modules::source_of(engine, id) {
                    let text = String::from_utf8_lossy(&source);
                    if !text.trim().is_empty() {
                        extra.push(format!("Source={:?}", text.trim()));
                    }
                }
                let attrs = instance.cold().attributes.as_slice().iter().map(|(k, v)| format!("{k}={v:?}")).collect::<Vec<_>>().join(";");
                if !attrs.is_empty() {
                    extra.push(format!("Attributes={attrs}"));
                }
                if full.contains("Model") {
                    if let Some(primary) = instance.stored(engine.reflection.name_id("PrimaryPart").unwrap()) {
                        if let Value::Instance(target) = primary {
                            extra.push(format!("PrimaryPart={}", state.dom.full_name(&engine.reflection, *target)));
                        }
                    }
                }
                out.push(format!("{} {} {} {}", "  ".repeat(depth), full, class, extra.join(" ")));
            }
            for &child in instance.children.iter() {
                walk(engine, state, child, depth + 1, out);
            }
        }
        let mut children = state.dom.at(game).children.to_vec();
        children.sort_by_key(|id| state.dom.full_name(&engine.reflection, *id));
        for child in children {
            walk(engine, &state, child, 0, &mut lines);
        }
        lines.sort();
        drop(state);
        lines.join("\n")
    }

    #[test]
    fn build_exports_a_rojo_project_deterministically_and_round_trips() {
        let dir = scratch("rojo");
        let project = project(&dir);
        let xml = dir.join("out/game.rbxlx");
        let bin = dir.join("out/game.rbxl");
        let xml2 = dir.join("out/game2.rbxlx");
        let bin2 = dir.join("out/game2.rbxl");
        let summary = build(&args(&project, &xml)).expect("xml build");
        assert_eq!(summary["status"], "ok", "{summary}");
        assert_eq!(summary["format"], "rbxlx");
        assert_eq!(summary["bytes"].as_u64().unwrap(), std::fs::metadata(&xml).unwrap().len());
        assert_eq!(summary["status"], "ok");
        assert!(xml.is_file());
        assert!(summary["instances"].as_u64().unwrap() > 5, "{summary}");
        // Service properties and attributes made it into the file (attributes are a binary blob in XML).
        let text = std::fs::read_to_string(&xml).unwrap();
        assert!(text.contains("CharacterAutoLoads"), "{text}");
        assert!(text.contains("TimeOfDay"), "{text}");
        assert!(text.contains("AttributesSerialize"), "{text}");
        assert!(text.contains("return { Bump"), "{text}");

        // Two builds are byte-identical in both formats.
        build(&args(&project, &xml2)).unwrap();
        assert_eq!(std::fs::read(&xml).unwrap(), std::fs::read(&xml2).unwrap());
        let bin_summary = build(&args(&project, &bin)).unwrap();
        assert_eq!(bin_summary["format"], "rbxl");
        build(&args(&project, &bin2)).unwrap();
        assert_eq!(std::fs::read(&bin).unwrap(), std::fs::read(&bin2).unwrap());

        // A built place loaded as --snapshot has the project's tree and sources; the binary and XML files agree.
        let xml_tree = reloaded(&xml);
        let bin_tree = reloaded(&bin);
        assert_eq!(xml_tree, bin_tree);
        for wanted in [
            "Workspace.Thing Part Size=4,1,2 Anchored=Some(true)",
            "ReplicatedStorage.Shared.Counter ModuleScript Source=\"local Count = 0",
            "ServerScriptService.Main Script Source=\"local Counter = require",
            "StarterPlayer.StarterPlayerScripts.Hud LocalScript Source=\"print('hud'",
            "Workspace.Model.Door Part Size=2,4,1 Anchored=Some(true) Attributes=Rojo_Id=String(\"door\")",
            "Workspace.Model Model Attributes=Rojo_Target_PrimaryPart=String(\"door\") PrimaryPart=Workspace.Model.Door",
            "Players Players ",
        ] {
            assert!(xml_tree.contains(wanted), "{wanted}:\n{xml_tree}");
        }
        assert!(!xml_tree.contains("Workspace.Camera"), "{xml_tree}");
        assert!(!xml_tree.contains("Players.Player"), "{xml_tree}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_refuses_bad_usage_and_writes_no_file() {
        let dir = scratch("usage");
        let project = project(&dir);
        let out = dir.join("x.txt");
        let err = build(&args(&project, &out)).unwrap_err();
        assert!(err.contains("must end in .rbxl"), "{err}");
        assert!(!out.exists());
        let err = build(&["build".into(), "-o".into(), dir.join("x.rbxlx").to_string_lossy().into_owned()]).unwrap_err();
        assert!(err.contains("nothing to build"), "{err}");
        assert!(!dir.join("x.rbxlx").exists());
        let err = build(&["build".into(), "--rojo".into(), project.clone()]).unwrap_err();
        assert!(err.contains("no output path"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
