//! Roblox's default player scripts: the `PlayerModule` (its CameraModule and ControlModule), `PlayerScriptsLoader` and
//! `RbxCharacterSounds` a server puts into `StarterPlayer.StarterPlayerScripts`, and the code of the `Animate` a character
//! gets. They are Roblox's code: r-engine holds none of it. It reads them at run time from the user's own Roblox Studio install
//! (found as r-interface finds Studio's fonts: [`install`]), and a run with no install runs as before and says so once.
//!
//! Measured on a 0.747 playing client and its server (Roblox, headless and phone clients, R15 and R6 places, two
//! sessions each, 2026-12-03; docs/engine.md "Default player scripts"):
//! - **Where and when:** the server appends them to `StarterPlayerScripts` at its start, after its scripts' first
//!   resumption and the deferred work it left, before the first frame's resumptions: `PlayerModule`, then
//!   `PlayerScriptsLoader`, then `RbxCharacterSounds`, each only when `StarterPlayerScripts` has no child of its name (of
//!   any class: a place's own `PlayerModule` ModuleScript or a Folder of that name keeps Roblox's out, and a place's own
//!   `PlayerScriptsLoader` then requires the place's `PlayerModule`). They replicate as any child does, so a client copies
//!   them into its `PlayerScripts` after the place's own children and starts them in that order. A headless client gets
//!   them as a rendered or phone client does.
//! - **What:** the tree `ExtraContent/scripts/PlayerScripts/OldPlayerScripts.rbxp` describes for the `PlayerModule`,
//!   `PlayerScriptsLoader.rbxp` and `PlayerScriptsCommon.rbxp` for the other two: every script's `Source` was the
//!   install's file, byte for byte (each client script's hash, read at identity 8). A character's `Animate` holds the
//!   `Animate` of `content/avatar/scripts/humanoidAnimateR15_DEPRECATED_20260813.rbxm` (R15) or
//!   `humanoidAnimatePlayEmote.rbxm` (R6); its `Health` is `humanoidHealthRegenScript.rbxmx`'s, which r-engine's own `Health`
//!   already does (server.luau).
//! - **Order:** the server's `PlayerModule` lists its children in an order of its own, not the files': [`ORDER`].
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use crate::{Engine, InstanceId};

/// The names a server puts into `StarterPlayerScripts`, in its order
pub const NAMES: [&str; 3] = ["PlayerModule", "PlayerScriptsLoader", "RbxCharacterSounds"];

/// Whether a run asked for Roblox's default player scripts and where it got them ([`status`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// The run did not ask for them
    #[default]
    NotWanted,
    /// The install's defaults were read
    Loaded,
    /// No Roblox Studio install was found
    Missing,
    /// An install was found but its defaults could not be read
    Unreadable,
}

impl Status {
    /// The name `summary.boot.playerScripts.status` writes.
    pub fn name(self) -> &'static str {
        match self {
            Status::NotWanted => "notWanted",
            Status::Loaded => "loaded",
            Status::Missing => "missing",
            Status::Unreadable => "unreadable",
        }
    }
}

/// A script or folder of the defaults
#[derive(Debug)]
pub struct Node {
    pub name: Box<str>,
    pub class: &'static str,
    pub source: Option<Arc<[u8]>>,
    pub children: Vec<Node>,
}

/// What an install gives
#[derive(Debug, Default)]
pub struct Defaults {
    /// `PlayerModule`, `PlayerScriptsLoader`, `RbxCharacterSounds`, in [`NAMES`]' order (one the install lacks is left out)
    pub roots: Vec<Node>,
    /// The default `Animate`'s code for an R15 rig and an R6 one
    pub animate_r15: Option<Arc<[u8]>>,
    pub animate_r6: Option<Arc<[u8]>>,
}

/// The order a 0.747 server's `PlayerModule` lists the children of each of its folders in (measured: its descendants'
/// names, two sessions alike). A child the list does not name follows those it names, in the install's order.
const ORDER: &[(&str, &[&str])] = &[
    ("PlayerModule", &["CameraModule", "CommonUtils", "ControlModule"]),
    (
        "CameraModule",
        &[
            "MouseLockController", "ClassicCamera", "CameraUtils", "CameraInput", "CameraUI", "BaseCamera", "LegacyCamera", "BaseOcclusion", "VRBaseCamera",
            "CameraToggleStateController", "Invisicam", "OrbitalCamera", "Poppercam", "TransparencyController", "VehicleCamera", "VRCamera",
            "VRCameraTeleportDetector", "VRVehicleCamera", "ZoomController",
        ],
    ),
    ("VehicleCamera", &["VehicleCameraConfig", "VehicleCameraCore"]),
    ("CommonUtils", &["CharacterUtil", "CameraWrapper", "ConnectionUtil", "FlagUtil"]),
    (
        "ControlModule",
        &[
            "PathDisplay", "AvatarAbilitiesInterface", "BaseCharacterController", "ClickToMoveController", "ClickToMoveDisplay", "DynamicThumbstick", "Gamepad",
            "Keyboard", "TouchJump", "TouchThumbstick", "VehicleController", "VRNavigation",
        ],
    ),
];

/// The folder of the user's Roblox Studio install that holds its `content` and `ExtraContent` folders, found as r-interface finds
/// Studio's fonts: the parent of the `content` folder `R_INTERFACE_ROBLOX_CONTENT` names, else the newest
/// `%LOCALAPPDATA%/Roblox/Versions/*` holding Studio, else macOS's `RobloxStudio.app` (its `Contents/Resources`). Only a
/// folder whose `ExtraContent/scripts/PlayerScripts` is there counts.
pub fn install() -> Option<PathBuf> {
    #[cfg(test)]
    {
        tests::INSTALL.with(|root| root.borrow().clone())
    }
    #[cfg(not(test))]
    {
        install_with(&|name| crate::env_track::var_os_named(name), std::env::consts::OS)
    }
}

/// [`install`] with the environment `var` gives on `os`
pub fn install_with(var: &dyn Fn(&str) -> Option<OsString>, os: &str) -> Option<PathBuf> {
    let holds = |root: &Path| root.join("ExtraContent").join("scripts").join("PlayerScripts").is_dir();
    if let Some(content) = var("R_INTERFACE_ROBLOX_CONTENT").map(PathBuf::from)
        && let Some(root) = content.parent().filter(|root| holds(root))
    {
        return Some(root.to_path_buf());
    }
    if os == "windows" {
        let versions = var("LOCALAPPDATA").map(PathBuf::from)?.join("Roblox").join("Versions");
        let mut installs: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&versions)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|dir| dir.join("RobloxStudioBeta.exe").is_file() && holds(dir))
            .filter_map(|dir| Some((std::fs::metadata(&dir).ok()?.modified().ok()?, dir)))
            .collect();
        // (the newest first; one of a time by its name, so the pick never depends on the listing's order)
        installs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        return installs.into_iter().next().map(|(_, dir)| dir);
    }
    if os == "macos" {
        let mut bundles = vec![PathBuf::from("/Applications/RobloxStudio.app")];
        if let Some(home) = var("HOME") {
            bundles.push(PathBuf::from(home).join("Applications").join("RobloxStudio.app"));
        }
        return bundles.into_iter().map(|bundle| bundle.join("Contents").join("Resources")).find(|root| holds(root));
    }
    None
}

/// The defaults of the install at `root`, read once a process (a second run reads them from memory, sharing their text)
pub fn defaults(root: &Path) -> Result<Arc<Defaults>, String> {
    static READ: OnceLock<Mutex<HashMap<PathBuf, Arc<Defaults>>>> = OnceLock::new();
    let read = READ.get_or_init(|| crate::alloc::long_lived(|| Mutex::new(HashMap::new())));
    if let Some(found) = read.lock().ok().and_then(|read| read.get(root).cloned()) {
        return Ok(found);
    }
    let made = Arc::new(crate::alloc::long_lived(|| load(root))?);
    if let Ok(mut read) = read.lock() {
        read.insert(root.to_path_buf(), made.clone());
    }
    Ok(made)
}

fn load(root: &Path) -> Result<Defaults, String> {
    let scripts = root.join("ExtraContent").join("scripts").join("PlayerScripts");
    let mut roots = Vec::new();
    for (file, name) in [("OldPlayerScripts.rbxp", "PlayerModule"), ("PlayerScriptsLoader.rbxp", "PlayerScriptsLoader"), ("PlayerScriptsCommon.rbxp", "RbxCharacterSounds")] {
        let path = scripts.join(file);
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let project = parse_jsonc(&text).map_err(|error| format!("{file}: {error}"))?;
        let node = project
            .pointer(&format!("/instanceHierarchy/tree/StarterPlayer/StarterPlayerScripts/{name}"))
            .ok_or_else(|| format!("{file}: no StarterPlayer.StarterPlayerScripts.{name}"))?;
        roots.push(build(&scripts, name, node).map_err(|error| format!("{file}: {error}"))?);
    }
    let avatar = root.join("content").join("avatar").join("scripts");
    let animate = |files: &[&str]| files.iter().find_map(|file| animate_source(&avatar.join(file)));
    Ok(Defaults {
        roots,
        // (the R15 one a 0.747 client runs; a later install without it runs the plain file, as Studio's own does then)
        animate_r15: animate(&["humanoidAnimateR15_DEPRECATED_20260813.rbxm", "humanoidAnimateR15.lua"]),
        animate_r6: animate(&["humanoidAnimatePlayEmote.rbxm"]),
    })
}

/// JSONC text (comments and trailing commas) as JSON
fn parse_jsonc(text: &str) -> Result<serde_json::Value, String> {
    fn convert(value: jsonc_parser::ast::Value) -> serde_json::Value {
        use jsonc_parser::ast::Value;
        match value {
            Value::Object(object) => serde_json::Value::Object(object.properties.into_iter().map(|property| (property.name.into_string(), convert(property.value))).collect()),
            Value::Array(array) => serde_json::Value::Array(array.elements.into_iter().map(convert).collect()),
            Value::StringLit(text) => serde_json::Value::String(text.value.into_owned()),
            Value::BooleanLit(flag) => serde_json::Value::Bool(flag.value),
            Value::NumberLit(number) => number.value.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map_or(serde_json::Value::Null, serde_json::Value::Number),
            Value::NullKeyword(_) => serde_json::Value::Null,
        }
    }
    let collect = jsonc_parser::CollectOptions { comments: jsonc_parser::CommentCollectionStrategy::Off, tokens: false };
    let parsed = jsonc_parser::parse_to_ast(text, &collect, &Default::default()).map_err(|error| format!("JSONC parse error ({error})"))?;
    parsed.value.map(convert).ok_or_else(|| "no JSON value".into())
}

/// A project node (Rojo's form: `$className`, `$path` as a file, a folder or both, other keys its children) as a [`Node`]
fn build(base: &Path, name: &str, node: &serde_json::Value) -> Result<Node, String> {
    let paths: Vec<PathBuf> = match node.get("$path") {
        Some(serde_json::Value::String(path)) => vec![base.join(path)],
        Some(serde_json::Value::Array(paths)) => paths.iter().filter_map(|path| path.as_str()).map(|path| base.join(path)).collect(),
        _ => Vec::new(),
    };
    let file = paths.iter().find(|path| path.is_file());
    let folder = paths.iter().find(|path| path.is_dir());
    let source = match file {
        Some(file) => Some(Arc::<[u8]>::from(std::fs::read(file).map_err(|error| format!("{}: {error}", file.display()))?)),
        None => None,
    };
    let class = match node.get("$className").and_then(|class| class.as_str()) {
        Some(class) => known_class(class).ok_or_else(|| format!("{name}: class {class}"))?,
        None if source.is_some() => "ModuleScript",
        None => "Folder",
    };
    let mut children = Vec::new();
    if let Some(folder) = folder {
        children.extend(folder_children(folder)?);
    }
    if let Some(object) = node.as_object() {
        for (key, child) in object {
            if !key.starts_with('$') {
                children.retain(|existing: &Node| &*existing.name != key);
                children.push(build(base, key, child)?);
            }
        }
    }
    order(name, &mut children);
    Ok(Node { name: name.into(), class, source, children })
}

/// What a folder holds as Rojo reads it: `X.lua` a ModuleScript (its children `X/`'s), a folder with no `X.lua` a Folder
/// (or, holding `init.lua`, a ModuleScript of it)
fn folder_children(folder: &Path) -> Result<Vec<Node>, String> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(folder).map_err(|error| format!("{}: {error}", folder.display()))?.flatten().map(|entry| entry.path()).collect();
    entries.sort();
    let mut out = Vec::new();
    for path in &entries {
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else { continue };
        if path.is_file() {
            if path.extension().is_some_and(|extension| extension == "lua" || extension == "luau") && stem != "init" {
                let source = Arc::<[u8]>::from(std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?);
                let sub = folder.join(stem);
                let children = if sub.is_dir() { folder_children(&sub)? } else { Vec::new() };
                let mut node = Node { name: stem.into(), class: "ModuleScript", source: Some(source), children };
                order(stem, &mut node.children);
                out.push(node);
            }
        } else if path.is_dir() && !entries.iter().any(|other| other.is_file() && other.file_stem().and_then(|s| s.to_str()) == Some(stem)) {
            let init = ["init.lua", "init.luau"].iter().map(|file| path.join(file)).find(|init| init.is_file());
            let source = match init {
                Some(init) => Some(Arc::<[u8]>::from(std::fs::read(&init).map_err(|error| format!("{}: {error}", init.display()))?)),
                None => None,
            };
            let class = if source.is_some() { "ModuleScript" } else { "Folder" };
            let mut node = Node { name: stem.into(), class, source, children: folder_children(path)? };
            order(stem, &mut node.children);
            out.push(node);
        }
    }
    Ok(out)
}

fn known_class(class: &str) -> Option<&'static str> {
    ["ModuleScript", "LocalScript", "Script", "Folder", "StringValue"].into_iter().find(|known| *known == class)
}

/// `children` of `parent` in [`ORDER`]'s order
fn order(parent: &str, children: &mut [Node]) {
    let Some((_, names)) = ORDER.iter().find(|(name, _)| *name == parent) else { return };
    children.sort_by_key(|child| names.iter().position(|name| *name == &*child.name).unwrap_or(names.len()));
}

/// The `Source` of the `Animate` LocalScript in a model file, or a plain file's text
fn animate_source(path: &Path) -> Option<Arc<[u8]>> {
    let bytes = std::fs::read(path).ok()?;
    if path.extension().is_some_and(|extension| extension == "lua") {
        return Some(Arc::from(bytes));
    }
    let dom = rbx_binary::from_reader(bytes.as_slice()).ok()?;
    let animate = dom.descendants().find(|instance| instance.name == "Animate" && instance.class == "LocalScript")?;
    let source = animate.properties.iter().find(|(name, _)| name.as_str() == "Source").map(|(_, value)| value)?;
    match source {
        rbx_dom_weak::types::Variant::String(text) => Some(Arc::from(text.as_bytes())),
        _ => None,
    }
}

/// Whether `engine`'s run gets the defaults: its client profile's `playerScripts`, else whether it is a play `session`: r-engine's own
/// loopback run with no harness on either side. A host's loopback (r-interface's stories, whose client is the host's own) gets them only
/// when its profile asks, so a story's output stays as it was.
pub fn wanted(engine: &Engine, session: bool) -> bool {
    engine.options.profile.player_scripts.unwrap_or(session)
}

/// The install's defaults for `engine`'s run, or None after saying once that there are none
fn found(engine: &Engine) -> Option<Arc<Defaults>> {
    let Some(root) = install() else {
        engine.player_scripts_status.set(Status::Missing);
        engine.warn(MISSING);
        return None;
    };
    match defaults(&root) {
        Ok(defaults) => {
            engine.player_scripts_status.set(Status::Loaded);
            Some(defaults)
        }
        Err(error) => {
            engine.player_scripts_status.set(Status::Unreadable);
            engine.warn(format!("{MISSING_READ}: {error}"));
            None
        }
    }
}

/// Where `engine`'s run got Roblox's default player scripts ([`Status`]).
pub fn status(engine: &Engine) -> Status {
    engine.player_scripts_status.get()
}

/// The names of the defaults `engine`'s server inserted into `StarterPlayerScripts`, in insertion order.
pub fn inserted(engine: &Engine) -> Vec<String> {
    engine.player_scripts_inserted.borrow().clone()
}

/// What a run that wants the defaults and finds no install says
pub const MISSING: &str = "Roblox's default player scripts (PlayerModule, PlayerScriptsLoader, RbxCharacterSounds and a character's Animate) are missing: no Roblox Studio install was found to read them from (R_INTERFACE_ROBLOX_CONTENT names its content folder)";
const MISSING_READ: &str = "Roblox's default player scripts are missing: the Studio install's could not be read";

/// A server whose run gets the defaults, before any of its scripts runs: the install's defaults read (or said once to be
/// missing), so the characters it loads get the default Animate's code from the first one on
pub fn prepare(engine: &Engine) {
    *engine.player_animate.borrow_mut() = found(engine);
}

/// A server's start, after [`prepare`]: each default whose name `StarterPlayerScripts` does not hold yet, appended to it in
/// [`NAMES`]' order (with its events, as a server's own write). Returns whether there were defaults to put in.
pub fn insert(engine: &Rc<Engine>) -> bool {
    let Some(defaults) = engine.player_animate.borrow().clone() else { return false };
    let game = engine.world().game;
    let Some(starter) = crate::services::find_service(engine, game, "StarterPlayer") else { return true };
    let Some(folder) = crate::lua::instance::find_first_child(engine, starter, Some(b"StarterPlayerScripts"), false) else { return true };
    crate::project::materialize_deep(engine, folder);
    for root in &defaults.roots {
        if crate::lua::instance::find_first_child(engine, folder, Some(root.name.as_bytes()), false).is_some() {
            continue;
        }
        // (RbxCharacterSounds' work is r-engine's own, world/character_sounds.rs: as true to a client's sound log as Roblox's script and
        // cheaper, so its LocalScript comes without the code)
        let sounds = &*root.name == "RbxCharacterSounds";
        if let Some(made) = make(engine, root, !sounds) {
            if sounds {
                engine.default_sounds.set(true);
            }
            let _ = crate::lua::instance::set_parent(engine, made, Some(folder));
            engine.player_scripts_inserted.borrow_mut().push(root.name.to_string());
        }
    }
    true
}

/// `node` and what it holds, made out of the DataModel (`code`: with its own source)
fn make(engine: &Engine, node: &Node, code: bool) -> Option<InstanceId> {
    let class = engine.reflection.class_id(node.class)?;
    let id = {
        let mut state = engine.state.borrow_mut();
        let id = crate::instance::create_named(&mut state, &engine.reflection, class, &node.name);
        if let (Some(source), true) = (&node.source, code) {
            state.dom.at_mut(id).set_pinned_source(Some(source.clone()));
        }
        id
    };
    for child in &node.children {
        if let Some(made) = make(engine, child, true) {
            let _ = crate::lua::instance::set_parent(engine, made, Some(id));
        }
    }
    Some(id)
}

/// The code of the default `Animate` a character of `engine`'s run gets (R6 or R15), when its run has the defaults
pub fn animate(engine: &Engine, r6: bool) -> Option<Arc<[u8]>> {
    let defaults = engine.player_animate.borrow();
    let defaults = defaults.as_ref()?;
    if r6 { defaults.animate_r6.clone() } else { defaults.animate_r15.clone() }
}

/// A loopback client run by a harness, which starts none of the place's scripts: its copies of the defaults it was sent (the
/// children of `StarterPlayerScripts` of [`NAMES`]), put into its `PlayerScripts` and started there as a client starts them
pub fn start_on_client(lua: &mlua::Lua, engine: &Rc<Engine>) -> mlua::Result<()> {
    let Some(player) = engine.world().local_player else { return Ok(()) };
    let game = engine.world().game;
    let Some(starter) = crate::services::find_service(engine, game, "StarterPlayer") else { return Ok(()) };
    let Some(folder) = crate::lua::instance::find_first_child(engine, starter, Some(b"StarterPlayerScripts"), false) else { return Ok(()) };
    let Some(scripts) = engine.reflection.class_id("PlayerScripts").and_then(|class| engine.state.borrow().dom.find_child_of_class(player, class)) else { return Ok(()) };
    // (in StarterPlayerScripts' order, as a client copies its children)
    let mut sent: Vec<InstanceId> = NAMES.iter().filter_map(|name| crate::lua::instance::find_first_child(engine, folder, Some(name.as_bytes()), false)).collect();
    {
        let state = engine.state.borrow();
        let children = &state.dom.at(folder).children;
        sent.sort_by_key(|id| children.iter().position(|child| child == id));
    }
    let mut copies = Vec::new();
    for child in sent {
        if let Some(copy) = crate::lua::instance::clone(engine, child) {
            let _ = crate::lua::instance::set_parent(engine, copy, Some(scripts));
            copies.push(copy);
        }
    }
    let local = engine.reflection.class_id("LocalScript");
    for copy in copies {
        let starts: Vec<InstanceId> = {
            let state = engine.state.borrow();
            std::iter::once(copy).chain(state.dom.descendants(copy)).filter(|&id| Some(state.dom.at(id).class) == local).collect()
        };
        for script in starts {
            crate::scripts::start_now(lua, engine, script)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;

    thread_local! {
        /// The install a test's runs find (a test makes its own: never the machine's)
        pub(crate) static INSTALL: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// Runs `f` with `root` as the install every run on this thread finds
    pub(crate) fn with_install<T>(root: Option<PathBuf>, f: impl FnOnce() -> T) -> T {
        let before = INSTALL.with(|install| install.replace(root));
        let out = f();
        INSTALL.with(|install| *install.borrow_mut() = before);
        out
    }
}
