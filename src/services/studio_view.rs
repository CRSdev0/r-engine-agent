//! What Studio's own code sees of the services Studio keeps for it, in a play run (issue 78): the harness's own code at `--identity 4`
//! (the command bar's) or `--identity 5` (a plugin's), what it spawns and the modules it requires. A game script gets nil for every one
//! (services/mod.rs HIDDEN_SERVICES); Studio's own code gets some, by every route. Measured: identity 4 on Roblox 0.747 (a playing
//! client's and a server's job, two captures each), identity 5 in a Studio 0.748 playtest (a local plugin in its server and client, two
//! playtests): tools/parity/probes/plugin_services.luau.
//!
//! - GetService answers the services [`SEEN`] lists for the code's identity and side (made the first time, as a game script's are);
//!   FindService, an index of the DataModel, FindFirstChild, FindFirstChildOfClass and a listing of the DataModel's children find each
//!   once it is made, and the ones the DataModel holds from the start ([`held`]: CoreGui, and at identity 5 StudioService and
//!   ScriptEditorService) before anything asks. Its threads and modules see them alike (a spawned thread, a module's chunk and the
//!   function it returns).
//! - A game script still gets nil for them after Studio's own code made them: GetService, FindService, an index (nil, not an error),
//!   FindFirstChild, FindFirstChildOfClass, FindFirstChildWhichIsA, and GetChildren and GetDescendants leave them out. (An
//!   ObjectValue holding one reads nil for a game script as well; r-engine hands it over: an open item.)
//!
//! r-engine makes such a service as an ordinary child of the DataModel, firing nothing (no ServiceAdded, not measured), and keeps it in
//! `Engine::studio_services`: the child searches skip those for the running code when it is not Studio's own ([`hidden_from`],
//! [`hidden_for`]), which costs a run that never made one a flag's read.

use mlua::prelude::*;

use crate::{Engine, InstanceId};

/// [`SEEN`]'s bits: who gets a service, where
const FOUR_CLIENT: u8 = 1;
const FOUR_SERVER: u8 = 2;
const FIVE_CLIENT: u8 = 4;
const FIVE_SERVER: u8 = 8;

/// The services Studio's own code gets in a play run where a game script gets nil, with who gets each ([`FOUR_CLIENT`]...): of every
/// service a game script gets nil for, those GetService answers at identity 4 (Roblox 0.747) and 5 (Studio 0.748) on a playing
/// client and a server. Sorted.
const SEEN: &[(&str, u8)] = &[
    ("ClusterPacketCache", FOUR_SERVER | FIVE_SERVER),
    ("ConfigureServerService", FIVE_SERVER),
    ("ControllerService", FIVE_CLIENT),
    ("CoreGui", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("DraftsService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("DraggerService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("HSRDataContentProvider", FIVE_CLIENT),
    ("InstanceFileSyncService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("LuaWebService", FIVE_CLIENT | FIVE_SERVER),
    ("MeshContentProvider", FIVE_CLIENT),
    ("PlaceSettings", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("PluginConnectionService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("PluginGuiService", FIVE_CLIENT | FIVE_SERVER),
    ("ProcessInstancePhysicsService", FIVE_CLIENT | FIVE_SERVER),
    ("RemoteDebuggerServer", FIVE_CLIENT | FIVE_SERVER),
    ("ScriptDebuggerService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("ScriptEditorService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("SerializationService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("SolidModelContentProvider", FIVE_CLIENT),
    ("SpawnerService", FOUR_SERVER | FIVE_SERVER),
    ("StudioCaptureService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("StudioDeviceSimulatorService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("StudioService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("TeamCreateData", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("TeamCreateService", FOUR_CLIENT | FOUR_SERVER | FIVE_CLIENT | FIVE_SERVER),
    ("VersionControlService", FOUR_CLIENT | FOUR_SERVER),
];

/// The bit of [`SEEN`] that is the run's, when its harness is Studio's own code in a play run
fn run_bit(engine: &Engine) -> Option<u8> {
    if engine.options.edit_mode() {
        return None;
    }
    match (engine.options.identity, engine.options.server()) {
        (4, false) => Some(FOUR_CLIENT),
        (4, true) => Some(FOUR_SERVER),
        (5, false) => Some(FIVE_CLIENT),
        (5, true) => Some(FIVE_SERVER),
        _ => None,
    }
}

/// Whether the running code is Studio's own in a play run: the harness's threads at `--identity 4` or `5` (scripts.rs HARNESS)
pub fn studio_code(lua: &Lua, engine: &Engine) -> bool {
    // SAFETY: the running thread of `lua`
    run_bit(engine).is_some() && unsafe { crate::scripts::harness_identity(lua.current_thread().state()) }
}

/// Whether the running code gets `name`, a service a game script gets nil for ([`SEEN`]; one r-engine knows a class of)
pub fn sees(lua: &Lua, engine: &Engine, name: &str) -> bool {
    let Some(bit) = run_bit(engine) else { return false };
    let Ok(at) = SEEN.binary_search_by(|&(seen, _)| seen.cmp(name)) else { return false };
    SEEN[at].1 & bit != 0 && engine.reflection.class_id(name).is_some() && studio_code(lua, engine)
}

/// Whether the DataModel holds `name` from the start for Studio's own code (found by FindService, an index and a search before
/// anything asks: CoreGui at identity 4 and 5, StudioService and ScriptEditorService at 5, as a Studio playtest holds them)
pub fn held(engine: &Engine, name: &str) -> bool {
    name == "CoreGui" || (engine.options.identity == 5 && matches!(name, "StudioService" | "ScriptEditorService"))
}

/// The service `name` for Studio's own code: the DataModel's, or one made now (no ServiceAdded) and kept as one a game script does not
/// see ([`hidden_from`])
pub fn get(engine: &Engine, game: InstanceId, name: &str) -> Result<InstanceId, crate::lua::Flow> {
    if let Some(found) = super::find_service(engine, game, name) {
        return Ok(found);
    }
    let service = super::make_service(engine, game, name, false)?;
    engine.studio_services.borrow_mut().push(service);
    engine.studio_made.set(true);
    Ok(service)
}

/// The DataModel's services Studio's own code made that the code running on thread `state` does not see: None when there are none,
/// or that code is Studio's own (one flag's read in a run that never made one). The Instance API's inline methods (lua/raw.rs) ask
/// with their own thread.
///
/// # Safety
/// `state` must be a live thread of the running VM.
#[inline]
pub unsafe fn hidden_from(engine: &Engine, state: *mut mlua::ffi::lua_State) -> Option<Vec<InstanceId>> {
    if !engine.studio_made.get() {
        return None;
    }
    // SAFETY: the caller's
    unsafe { hidden_slow(engine, state) }
}

/// [`hidden_from`] the running thread of `lua` (a behaviour's)
#[inline]
pub fn hidden_for(lua: &Lua, engine: &Engine) -> Option<Vec<InstanceId>> {
    if !engine.studio_made.get() {
        return None;
    }
    // SAFETY: the running thread of `lua`
    unsafe { hidden_slow(engine, lua.current_thread().state()) }
}

/// Whether `id` is a service Studio's own code made that the code running on thread `state` does not see ([`hidden_from`]'s test for
/// one instance, without its list: an Instance-valued property read, an index)
///
/// # Safety
/// `state` must be a live thread of the running VM.
#[inline]
pub unsafe fn hides(engine: &Engine, state: *mut mlua::ffi::lua_State, id: InstanceId) -> bool {
    // SAFETY: the caller's
    engine.studio_made.get() && engine.studio_services.borrow().contains(&id) && !(run_bit(engine).is_some() && unsafe { crate::scripts::harness_identity(state) })
}

#[cold]
unsafe fn hidden_slow(engine: &Engine, state: *mut mlua::ffi::lua_State) -> Option<Vec<InstanceId>> {
    // SAFETY: the caller's
    if run_bit(engine).is_some() && unsafe { crate::scripts::harness_identity(state) } {
        return None;
    }
    let services = engine.studio_services.borrow();
    (!services.is_empty()).then(|| services.clone())
}

/// Makes the services the DataModel holds from the start for Studio's own code ([`held`]), as the run's harness at `--identity 4` or `5`
/// starts in a play run (record/run.rs): every route of its finds them before anything asks
pub fn make_start(engine: &Engine) {
    let Some(bit) = run_bit(engine) else { return };
    let game = engine.world().game;
    for name in ["CoreGui", "StudioService", "ScriptEditorService"] {
        let seen = SEEN.iter().any(|&(seen, bits)| seen == name && bits & bit != 0);
        if held(engine, name) && seen && engine.reflection.class_id(name).is_some() {
            let _ = get(engine, game, name);
        }
    }
}

/// `ids` without the services `hidden` lists and what is under them (a listing of the DataModel's children or descendants)
pub fn without(engine: &Engine, ids: &mut Vec<InstanceId>, hidden: &[InstanceId]) {
    let state = engine.state.borrow();
    ids.retain(|&id| {
        let mut at = Some(id);
        while let Some(node) = at {
            if hidden.contains(&node) {
                return false;
            }
            at = state.dom.get(node).and_then(|instance| instance.parent);
        }
        true
    });
}
