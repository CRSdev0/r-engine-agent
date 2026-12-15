//! A model file's values after rbx-dom's database (Roblox 741) reads it: the properties it migrates on read (an asset id to a
//! Content property, a UICorner's CornerRadius to its four corners) and the ones it files under another name than the engine
//! stores (StyleRule.Properties for PropertiesSerialize) still reach the engine and its scripts as a 0.747 engine has them.

use std::rc::Rc;

use mlua::prelude::*;
use rbx_dom_weak::{
    InstanceBuilder, WeakDom,
    types::{Attributes, ContentId, UDim, Variant, VariantType},
};
use rbx_reflection::{DataType, PropertyKind, PropertySerialization, ReflectionDatabase};

use super::{
    Engine, InstanceId, Options,
    lua::{self as engine_lua, globals::CallOutcome},
    scheduler,
    value::{Str, Value},
};

#[inline(never)]
fn start() -> (Lua, Rc<Engine>) {
    let engine = Engine::new(Options::default()).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    (lua, engine)
}

/// Runs `source` as a script to its end: the output lines ("kind: message").
#[inline(never)]
fn run(lua: &Lua, engine: &Rc<Engine>, source: &str) -> Vec<String> {
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        super::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(lua, engine, script).expect("environment");
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(lua, engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("test script failed: {message}");
    }
    scheduler::run_until(lua, engine, 0.1).unwrap();
    if let Err(message) = call.finish(lua, engine) {
        panic!("test script failed: {message}");
    }
    engine.state.borrow().output.entries.iter().map(|entry| format!("{}: {}", entry.kind, entry.message)).collect()
}

/// rbx-dom's database as a file saved before it migrated these properties has them (an older Studio's save, `rojo build`
/// 7.4.3's, which builds the game's places): each property it migrates written as itself, under its own name
fn unmigrated() -> &'static ReflectionDatabase<'static> {
    static DATABASE: std::sync::LazyLock<ReflectionDatabase<'static>> = std::sync::LazyLock::new(|| {
        let mut database = rbx_reflection_database::get().unwrap().clone();
        for class in database.classes.values_mut() {
            for descriptor in class.properties.values_mut() {
                if let PropertyKind::Canonical { serialization: serialization @ PropertySerialization::Migrate(_) } = &mut descriptor.kind {
                    *serialization = PropertySerialization::Serializes;
                }
            }
        }
        database
    });
    &DATABASE
}

/// A file's instances as it holds them, before rbx-dom's database migrates any
fn raw(file: &[u8]) -> WeakDom {
    rbx_binary::Deserializer::new().reflection_database(unmigrated()).deserialize(file).unwrap()
}

/// `top` of `model` written as an rbxm saved before the migrations ([`unmigrated`]) and loaded the way a project's model file
/// is: (its bytes, the loaded instance).
fn load(engine: &Engine, model: &WeakDom, top: rbx_dom_weak::types::Ref, tag: &str) -> (Vec<u8>, InstanceId) {
    let mut file = Vec::new();
    rbx_binary::Serializer::new().reflection_database(unmigrated()).serialize(&mut file, model, &[top]).unwrap();
    let path = std::env::temp_dir().join(format!("r-engine-migration-{tag}-{}.rbxm", std::process::id()));
    std::fs::write(&path, &file).unwrap();
    let loaded = super::project::load_model(engine, &path).expect("model");
    let _ = std::fs::remove_file(&path);
    (file, loaded[0])
}

/// `name` as a global of the tests' scripts
fn share(lua: &Lua, engine: &Engine, name: &str, id: InstanceId) {
    let value = engine_lua::instance_value(lua, engine, id).unwrap();
    engine.lua.borrow().shared.as_ref().unwrap().raw_set(name, value).unwrap();
}

fn child(engine: &Engine, parent: InstanceId, name: &str) -> InstanceId {
    let state = engine.state.borrow();
    let found = state.dom.at(parent).children.iter().copied().find(|&id| state.dom.at(id).name.as_bytes() == name.as_bytes());
    found.unwrap_or_else(|| panic!("no {name}"))
}

/// Every asset id rbx-dom's database migrates to a Content property when a file is read (ContentIdToContent and
/// Int64ToContent: 68 of them) that the engine has on a class a file can hold (45; the others are hidden ids no script reads,
/// WrapLayer.TemporaryReferenceId, or on a service, UserInputService.MouseIcon): the decoded file holds only the Content
/// property, and the engine's own id property, the one a 0.747 script reads, holds the file's value (a string asset id, or
/// CharacterMesh.MeshId's number, not 0).
#[test]
fn a_files_migrated_asset_ids_reach_the_engine() {
    let database = rbx_reflection_database::get().unwrap();
    let (lua, engine) = start();
    let reflection = &engine.reflection;
    let mut model = WeakDom::new(InstanceBuilder::new("Folder"));
    let root = model.root_ref();
    let top = model.insert(root, InstanceBuilder::new("Folder").with_name("Top"));
    // (instance name, its class, the migrated property, the Content property, the asset number)
    let mut written: Vec<(String, String, &str, &str, i64)> = Vec::new();
    let mut classes: Vec<(&str, _)> = database.classes.iter().map(|(name, class)| (*name, class)).collect();
    classes.sort_by_key(|&(name, _)| name);
    for (class_name, class) in classes {
        let mut properties: Vec<_> = class.properties.iter().collect();
        properties.sort_by_key(|&(name, _)| *name);
        for (&old, descriptor) in properties {
            let PropertyKind::Canonical { serialization: PropertySerialization::Migrate(migration) } = &descriptor.kind else { continue };
            let DataType::Value(old_type @ (VariantType::ContentId | VariantType::Int64)) = descriptor.data_type else { continue };
            let &[new] = migration.new_property_names() else { continue };
            // (a class a file can hold that is this one: Tool for BackpackItem, WrapLayer for BaseWrap)
            let Some(owner) = reflection.class_id(class_name) else { continue };
            let concrete = (0..reflection.class_count() as u32)
                .filter(|&id| {
                    let info = reflection.class(id);
                    info.creatable && !info.service && reflection.is_a(id, class_name)
                })
                .min_by_key(|&id| (id != owner, reflection.class(id).name.clone()));
            let Some(concrete) = concrete else { continue };
            // (only an id the engine has as a script's string or number)
            let Some(info) = reflection.name_id(old).and_then(|id| reflection.class_property(concrete, id)) else { continue };
            assert!(
                matches!(info.script_type, crate::reflection::ScriptType::String | crate::reflection::ScriptType::Number),
                "{class_name}.{old}: {:?}",
                info.script_type
            );
            let number = 1000 + written.len() as i64;
            let value = match old_type {
                VariantType::Int64 => Variant::Int64(number),
                _ => Variant::ContentId(ContentId::from(format!("rbxassetid://{number}"))),
            };
            let name = format!("I{number}");
            let concrete_name = reflection.class(concrete).name.to_string();
            model.insert(top, InstanceBuilder::new(&concrete_name).with_name(&name).with_property(old, value));
            written.push((name, concrete_name, old, new, number));
        }
    }
    let ints = written.iter().filter(|(_, class, ..)| class == "CharacterMesh").count();
    assert_eq!(ints, 3, "CharacterMesh's MeshId, BaseTextureId, OverlayTextureId");
    assert_eq!(written.len(), 45, "{written:?}");

    let (file, loaded) = load(&engine, &model, top, "asset-ids");
    // the file holds each id as itself
    let held = raw(&file);
    let held_top = held.get_by_ref(held.root().children()[0]).unwrap();
    assert_eq!(held_top.children().len(), written.len());
    for &child_ref in held_top.children() {
        let instance = held.get_by_ref(child_ref).unwrap();
        let (_, _, old, ..) = written.iter().find(|(name, ..)| *name == instance.name).unwrap();
        assert!(instance.properties.contains_key(&rbx_dom_weak::ustr(old)), "{}.{old} in the file", instance.class);
    }
    // and rbx-dom reads it with each id moved to its Content property
    let decoded = rbx_binary::from_reader(file.as_slice()).unwrap();
    let decoded_top = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
    for &child_ref in decoded_top.children() {
        let instance = decoded.get_by_ref(child_ref).unwrap();
        let (_, _, old, new, number) = written.iter().find(|(name, ..)| *name == instance.name).unwrap();
        assert!(!instance.properties.contains_key(&rbx_dom_weak::ustr(old)), "{}.{old} migrated", instance.class);
        match instance.properties.get(&rbx_dom_weak::ustr(new)) {
            Some(Variant::Content(content)) => assert_eq!(content.as_uri(), Some(format!("rbxassetid://{number}").as_str())),
            other => panic!("{}.{new}: {other:?}", instance.class),
        }
    }
    // and the engine's id property holds the file's value
    for (name, class, old, _, number) in &written {
        let id = child(&engine, loaded, name);
        let state = engine.state.borrow();
        let held = state.dom.raw_get(id, reflection.name_id(old).unwrap()).cloned();
        let expected = match class.as_str() {
            "CharacterMesh" => Value::Number(*number as f64),
            _ => Value::String(Str::new(format!("rbxassetid://{number}").as_bytes())),
        };
        assert_eq!(format!("{held:?}"), format!("{:?}", Some(expected)), "{class}.{old}");
    }

    // a script reads them (a CharacterMesh's MeshId is the asset's number, not 0)
    share(&lua, &engine, "__top", loaded);
    let mesh = written.iter().find(|(_, class, old, ..)| class == "CharacterMesh" && *old == "MeshId").unwrap();
    let sound = written.iter().find(|(_, class, old, ..)| class == "Sound" && *old == "SoundId").unwrap();
    let output = run(
        &lua,
        &engine,
        &format!(
            "print(__top.{}.MeshId, __top.{}.SoundId, __top.{}.AudioContent.Uri)",
            mesh.0, sound.0, sound.0
        ),
    );
    assert_eq!(output, [format!("print: {} rbxassetid://{} rbxassetid://{}", mesh.4, sound.4, sound.4)]);
}

/// A UICorner's CornerRadius in a file (one rbx_binary 2 or `rojo build` 7.6.1 wrote: database 700's UICorner has no other
/// radius) is read as its four corners (rbx-dom's CornerRadiusToCornerRadii): a script reads CornerRadius as the file gave it,
/// which a 0.747 UICorner reads from TopLeftRadius, and each corner too. A file that holds the corners (what a 0.747 engine
/// saves) keeps each. (Each kind in a file of its own: rbx_binary gives an instance that lacks a property the others of its
/// class hold the default, so one file with both kinds holds default corners beside the old CornerRadius, which no writer makes.)
#[test]
fn a_files_corner_radius_reaches_the_four_corners() {
    let (lua, engine) = start();
    let corner_file = |name: &str, properties: &[(&str, UDim)]| {
        let mut model = WeakDom::new(InstanceBuilder::new("Folder"));
        let root = model.root_ref();
        let top = model.insert(root, InstanceBuilder::new("Frame").with_name("Top"));
        let mut corner = InstanceBuilder::new("UICorner").with_name(name);
        for &(property, value) in properties {
            corner = corner.with_property(property, value);
        }
        model.insert(top, corner);
        let (file, loaded) = load(&engine, &model, top, name);
        share(&lua, &engine, &format!("__{name}"), child(&engine, loaded, name));
        file
    };
    let file = corner_file("Old", &[("CornerRadius", UDim::new(0.25, 20))]);
    let corner = |dom: &WeakDom| {
        let frame = dom.get_by_ref(dom.root().children()[0]).unwrap();
        frame.children().iter().map(|&r| dom.get_by_ref(r).unwrap().properties.clone()).next().unwrap()
    };
    let held = corner(&raw(&file));
    assert_eq!(held.get(&rbx_dom_weak::ustr("CornerRadius")), Some(&Variant::UDim(UDim::new(0.25, 20))), "in the file");
    assert_eq!(held.get(&rbx_dom_weak::ustr("TopLeftRadius")), None, "in the file");
    let decoded = corner(&rbx_binary::from_reader(file.as_slice()).unwrap());
    assert_eq!(decoded.get(&rbx_dom_weak::ustr("CornerRadius")), None, "migrated");
    for property in ["TopLeftRadius", "TopRightRadius", "BottomRightRadius", "BottomLeftRadius"] {
        assert_eq!(decoded.get(&rbx_dom_weak::ustr(property)), Some(&Variant::UDim(UDim::new(0.25, 20))), "{property}");
    }
    corner_file(
        "New",
        &[
            ("TopLeftRadius", UDim::new(0.0, 3)),
            ("TopRightRadius", UDim::new(0.0, 5)),
            ("BottomRightRadius", UDim::new(0.0, 7)),
            ("BottomLeftRadius", UDim::new(0.0, 9)),
        ],
    );
    let output = run(
        &lua,
        &engine,
        r#"
        print(__Old.CornerRadius, __Old.TopLeftRadius, __Old.TopRightRadius, __Old.BottomRightRadius, __Old.BottomLeftRadius)
        print(__New.CornerRadius, __New.TopLeftRadius, __New.TopRightRadius, __New.BottomRightRadius, __New.BottomLeftRadius)
        "#,
    );
    assert_eq!(
        output,
        [
            "print: 0.25, 20 0.25, 20 0.25, 20 0.25, 20 0.25, 20",
            "print: 0, 3 0, 3 0, 5 0, 7 0, 9",
        ]
    );
}

/// Properties rbx-dom's database 741 files under another name than the one a file holds them as, which a 0.747 engine stores:
/// StyleRule.Properties (a file's PropertiesSerialize) and StarterPlayer.AvatarJointUpgrade (a file's
/// AvatarJointUpgrade_SerializedRollout). The engine's own property holds the file's value: a rule's GetProperties reads it.
#[test]
fn a_files_renamed_properties_reach_the_engines_names() {
    let (lua, engine) = start();
    let mut model = WeakDom::new(InstanceBuilder::new("Folder"));
    let root = model.root_ref();
    let top = model.insert(root, InstanceBuilder::new("Folder").with_name("Top"));
    let sheet = model.insert(top, InstanceBuilder::new("StyleSheet").with_name("Sheet"));
    model.insert(
        sheet,
        InstanceBuilder::new("StyleRule")
            .with_name("Rule")
            .with_property("Selector", Variant::String("Frame".into()))
            .with_property("Properties", Attributes::new().with("BackgroundTransparency", Variant::Float64(0.25))),
    );
    // (RolloutState.Disabled)
    let rollout = rbx_dom_weak::types::Enum::from_u32(1);
    model.insert(top, InstanceBuilder::new("StarterPlayer").with_name("Players").with_property("AvatarJointUpgrade", rollout));
    let (file, loaded) = load(&engine, &model, top, "renamed");
    // (the file holds the names a 0.747 engine saves, and rbx-dom reads them back under its own)
    let decoded = rbx_binary::from_reader(file.as_slice()).unwrap();
    let decoded_top = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
    let player = decoded_top.children().iter().map(|&r| decoded.get_by_ref(r).unwrap()).find(|i| i.class == "StarterPlayer").unwrap();
    assert_eq!(player.properties.get(&rbx_dom_weak::ustr("AvatarJointUpgrade")), Some(&Variant::Enum(rollout)));
    let reflection = &engine.reflection;
    let players = child(&engine, loaded, "Players");
    let held = engine.state.borrow().dom.raw_get(players, reflection.name_id("AvatarJointUpgrade_SerializedRollout").unwrap()).cloned();
    assert_eq!(format!("{held:?}"), format!("{:?}", Some(Value::EnumItem(reflection.enum_item("RolloutState", "Disabled").unwrap()))));
    share(&lua, &engine, "__top", loaded);
    let output = run(&lua, &engine, "print(__top.Sheet.Rule:GetProperties().BackgroundTransparency)");
    assert_eq!(output, ["print: 0.25"]);
}
