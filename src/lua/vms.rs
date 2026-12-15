//! The VMs of one DataModel, and what a thread runs as (issue 77). One place for both: which VM code runs in and the identity a
//! thread runs at, how the harness picks them, and what crosses from one VM to another.
//!
//! A DataModel runs the game's scripts in one Luau VM and Studio's own code (the command bar, plugins, StudioMCP) in another, and
//! each Actor's scripts in one of its own. Measured on Roblox 0.747, a playing client and a server alike, a job at identity 4
//! (which the sim runs in a VM of its own) against a game script it made, three captures each
//! (tools/parity/probes/vm_split.luau), as Studio 0.748 did for issue 77's reporter:
//! - each VM has its own `_G` and `shared`, and its own copy of every module it requires (a module loads once in each VM that
//!   requires it, a failure and a load that yields included: a game script's require does not wait for the other VM's load);
//! - a function crosses as a new function that raises `Attempt to load a function from a different Lua VM` (no position) when
//!   called: at top level or anywhere in a table, BindableEvent:Fire and BindableFunction:Invoke alike (arguments and results), to
//!   a handler, a waiting thread or a callback, from an Actor's VM too; each crossing makes a new one (one function sent twice, or
//!   twice in a table, arrives as two that are not rawequal), and one sent back is another such function, not the original.
//!   `debug.info` reads it as a C function (`[C]`, line -1, no name, vararg), `setfenv` refuses it, `getfenv` answers the caller's
//!   globals. Within one VM a function passes as it is;
//! - Instances, their properties and attributes cross (one DataModel), as do SharedTables (their data is the engine's);
//! - every library table is frozen (string, table, math, task, debug, os, Instance, the datatype constructors ...: isfrozen,
//!   a write and rawset all refused, "attempt to modify a readonly table"), so no VM can change another's;
//! - `math.random` is each VM's own stream, of the same generator: a job that reseeds and draws between two of a game
//!   script's draws (in one frame) leaves the game's second draw as it was, and a job seeded as the game was draws what it does;
//! - each VM has its own heap (`gcinfo()`: a job holding 47 MB left a game script's reading at 0.3 MB). r-engine's VMs share one Luau
//!   state, so `gcinfo()` and the collector's timing are the whole state's: the documented limit of this emulation;
//! - code at identity 4 and what it makes run at identity 4, a module's chunk it requires too (the game's copy of that module,
//!   loaded by a game script, runs at 2); a callback it sets (OnInvoke) runs in its VM at its identity whoever invokes it.
//!
//! r-engine keeps one Luau state. A VM is a key ([`Vm`]): its script environments carry it (their metatable, which the state's
//! realm table names: [`register_realm`]) and it keys the module records and chunk names (lua/modules.rs), each VM's `_G` and
//! `shared` (LuaRefs::vm_envs). A thread's trusted context is in its owner tag (patches/luau/30-thread-script-globals.patch), which every
//! thread made from it inherits, a handler's thread from its connector, a callback's from its setter: the low bits are the script
//! run it belongs to (scripts.rs), the high bits [`HARNESS`] (the run's harness identity) and [`STUDIO`] (the Studio VM). A
//! thread's VM is [`STUDIO`] when it has it, else the VM its script globals carry (an Actor's), else the game's: a `setfenv` of a
//! Studio function's environment moves no require and no crossing to the game's VM.

use std::os::raw::{c_int, c_uint, c_void};
use std::rc::Rc;

use mlua::{ffi, prelude::*};

use crate::{Engine, InstanceId, value::Value};

unsafe extern "C" {
    pub(crate) fn lua_getthreadglobals(state: *mut ffi::lua_State, thread: *mut ffi::lua_State) -> c_int;
    fn lua_getthreadowner(thread: *mut ffi::lua_State) -> c_uint;
    fn lua_threadglobalspointer(thread: *mut ffi::lua_State) -> *const c_void;
    fn lua_pushrandomstream(state: *mut ffi::lua_State);
}

/// The VM code runs in, within its DataModel
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Vm {
    /// The game's scripts and the modules they require; a harness at identity 2 (r-engine's default) and an edit run's
    #[default]
    Game,
    /// Studio's own code: a play run's harness at `--identity 4` (the command bar's), what it makes and the modules it requires
    Studio,
    /// An Actor's scripts and the modules they require, by the Actor's key ([`vm_key`])
    Actor(u64),
}

/// An Actor VM's key: its instance id as a number (what the environments' metatable holds)
pub fn vm_key(actor: InstanceId) -> u64 {
    (u64::from(actor.generation) << 32) | u64::from(actor.index)
}

/// Owner tag bit: the thread runs at the run's harness identity (`--identity 4`: the command bar's; 5: a plugin's), whatever its
/// VM. No script's run has it, so such threads never stop with a script (scripts.rs)
pub const HARNESS: u32 = 1 << 31;
/// Owner tag bit: the thread runs in its DataModel's Studio VM
pub const STUDIO: u32 = 1 << 30;
/// The owner tag's context bits; the rest is the script run's tag (scripts.rs keeps its tags below [`STUDIO`])
pub const CONTEXT: u32 = HARNESS | STUDIO;

/// Whether the run gives its harness's own code an identity of Studio's own code: the command bar's 4 or a plugin's 5
/// (`--identity`; Options::identity)
pub fn studio_identity(engine: &Engine) -> bool {
    matches!(engine.options.identity, 4 | 5)
}

/// The VM a run's harness runs in: the Studio VM in a play run at `--identity 4` or `5` (the command bar's code and a plugin's run
/// there, and share it: measured in a Studio 0.748 playtest, a plugin's and StudioMCP's code one `_G`, one copy of each module, a
/// chunk at its first requirer's identity), else the game's (the default identity 2; an edit run, where no game script runs).
pub fn harness_vm(engine: &Engine) -> Vm {
    if studio_identity(engine) && !engine.options.edit_mode() { Vm::Studio } else { Vm::Game }
}

/// The owner tag the harness's own threads carry ([`HARNESS`] at `--identity 4` or `5`, [`STUDIO`] in the Studio VM), set before
/// its module is first required (record/run.rs), so its chunk, what it makes and the handlers and callbacks it sets run so too
pub fn harness_owner(engine: &Engine) -> u32 {
    let identity = if studio_identity(engine) { HARNESS } else { 0 };
    let studio = if harness_vm(engine) == Vm::Studio {
        STUDIO_MADE.store(true, std::sync::atomic::Ordering::Relaxed);
        engine.has_studio_vm.set(true);
        STUDIO
    } else {
        0
    };
    identity | studio
}

/// The script identity the running thread of `lua` runs at, which printidentity prints: the run's harness identity (4 or 5) for
/// the harness's own threads ([`HARNESS`]), else a plugin's 5 in an edit run (unless the command line gave `--identity 2`:
/// Options::edit_plugin) and a game script's 2 in a play run
pub fn thread_identity(lua: &Lua, engine: &Engine) -> u8 {
    if engine.harness_capabilities().is_some() && running_owner(lua) & HARNESS != 0 {
        engine.options.identity
    } else if engine.options.edit_plugin() {
        5
    } else {
        2
    }
}

/// The owner tag of a module's chunk's thread required by a thread of tag `requirer`: the requirer's context and no script run
/// (measured: a chunk required at identity 4 writes RunContext, the game's copy of the module refuses it; what the chunk starts
/// goes on when the requiring script stops)
pub fn chunk_owner(requirer: u32) -> u32 {
    requirer & CONTEXT
}

/// Whether any engine of this process made a Studio VM yet (until then no thread is one's, and require reads no owner tag)
static STUDIO_MADE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the thread `state` runs in the Studio VM ([`STUDIO`] in its owner tag)
///
/// # Safety
/// `state` must be a live thread of the running VM.
#[inline]
pub unsafe fn studio_thread(state: *mut ffi::lua_State) -> bool {
    // SAFETY: the caller's
    STUDIO_MADE.load(std::sync::atomic::Ordering::Relaxed) && unsafe { lua_getthreadowner(state) & STUDIO != 0 }
}

/// Per-engine [`studio_thread`]: stays false in game-only engines even after another engine in the process used Studio VM.
///
/// # Safety
/// `state` must be a live thread of `engine`'s VM.
#[inline]
pub(crate) unsafe fn studio_thread_in(engine: &Engine, state: *mut ffi::lua_State) -> bool {
    // SAFETY: the caller's
    engine.has_studio_vm.get() && unsafe { lua_getthreadowner(state) & STUDIO != 0 }
}

/// The running thread's owner tag
#[inline]
pub fn running_owner(lua: &Lua) -> u32 {
    // SAFETY: the running thread of `lua`
    unsafe { lua_getthreadowner(lua.state()) }
}

/// The registry field holding the VM's realm table: each environment metatable an engine made for a VM other than the game's, or
/// for the harness's own modules (lua/modules.rs environment_with), keyed by the metatable itself, with what it names. It is the
/// Luau state's own, so it lives and goes with the state; a table no engine made is no key of it, whatever its fields.
const REALMS: &std::ffi::CStr = c"r-engine.realms";

/// `meta`, an environment metatable just made for the realm `(vm, private)` (lua/modules.rs environment_with), names it from now on
/// ([`meta_realm`]): the private marker for the harness's own, true for the Studio VM, an Actor's whole key ([`actor_key_value`])
pub(crate) fn register_realm(lua: &Lua, meta: &LuaTable, (vm, private): (Vm, bool)) -> LuaResult<()> {
    let name = REALMS.to_str().expect("ascii");
    let realms = match lua.named_registry_value::<Option<LuaTable>>(name)? {
        Some(realms) => realms,
        None => {
            let realms = lua.create_table()?;
            lua.set_named_registry_value(name, &realms)?;
            realms
        }
    };
    let named = match vm {
        _ if private => LuaValue::LightUserData(mlua::LightUserData(super::modules::private_marker())),
        Vm::Actor(key) => actor_key_value(lua, key)?,
        vm => to_lua(vm),
    };
    realms.raw_set(meta.clone(), named)
}

/// An Actor VM's key as a Luau value that holds all of its 64 bits: its eight bytes, little-endian, as a string (a number holds 53:
/// a key past 2^53, a slot's generation past 2^21, would read as its neighbour). [`actor_key_of`] reads it back.
pub(crate) fn actor_key_value(lua: &Lua, key: u64) -> LuaResult<LuaValue> {
    Ok(LuaValue::String(lua.create_string(key.to_le_bytes())?))
}

/// [`actor_key_value`]'s key, for a string of eight bytes
pub(crate) fn actor_key_of(bytes: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// The realm the metatable at the top of `state`'s stack names: the VM an engine registered it for, and whether it is the
/// harness's own ([`register_realm`]); the game's VM for any other metatable. Leaves the stack as it was.
///
/// # Safety
/// `state` must be a live thread with a value at the top of its stack and room for two more ([`env_realm`]'s check).
pub(crate) unsafe fn meta_realm(state: *mut ffi::lua_State) -> (Vm, bool) {
    // SAFETY: the caller's
    unsafe {
        super::raw::stack_checked(state, 0, || {
            ffi::lua_rawgetfield(state, ffi::LUA_REGISTRYINDEX, REALMS.as_ptr());
            if ffi::lua_type(state, -1) != ffi::LUA_TTABLE {
                ffi::lua_pop(state, 1);
                return (Vm::Game, false);
            }
            ffi::lua_pushvalue(state, -2);
            ffi::lua_rawget(state, -2);
            let realm = match ffi::lua_type(state, -1) {
                ffi::LUA_TBOOLEAN => (Vm::Studio, false),
                ffi::LUA_TSTRING => {
                    let mut len = 0usize;
                    let bytes = ffi::lua_tolstring(state, -1, &mut len);
                    let key = actor_key_of(std::slice::from_raw_parts(bytes.cast::<u8>(), len));
                    key.map_or((Vm::Game, false), |key| (Vm::Actor(key), false))
                }
                ffi::LUA_TLIGHTUSERDATA => (Vm::Game, true),
                _ => (Vm::Game, false),
            };
            ffi::lua_pop(state, 2);
            realm
        })
    }
}

/// The realm of the environment at the top of `state`'s stack, by its metatable ([`meta_realm`]): the game's for a value that is no
/// table, a table without one or with the game's own (`game_meta`, by address: a shortcut that can only answer the game's, the realm
/// any other metatable names too). Leaves the stack as it was.
///
/// # Safety
/// `state` must be a live thread with a value at the top of its stack and room for three more.
pub(crate) unsafe fn env_realm(state: *mut ffi::lua_State, game_meta: *const c_void) -> (Vm, bool) {
    // SAFETY: the caller's
    unsafe {
        super::raw::stack_checked(state, 0, || {
            if ffi::lua_type(state, -1) != ffi::LUA_TTABLE || ffi::lua_getmetatable(state, -1) == 0 {
                return (Vm::Game, false);
            }
            let realm = if !game_meta.is_null() && ffi::lua_topointer(state, -1) == game_meta { (Vm::Game, false) } else { meta_realm(state) };
            ffi::lua_pop(state, 1);
            realm
        })
    }
}

/// A VM key as a Luau value (an environment metatable's [`super::builtins::VM_FIELD`], prelude.luau Require's `Vm`): nil for the
/// game's, true for Studio's, a number for an Actor's
pub fn to_lua(vm: Vm) -> LuaValue {
    match vm {
        Vm::Game => LuaValue::Nil,
        Vm::Studio => LuaValue::Boolean(true),
        Vm::Actor(key) => LuaValue::Number(key as f64),
    }
}

/// [`to_lua`]'s inverse
pub fn from_lua(value: &LuaValue) -> Vm {
    match value {
        LuaValue::Boolean(true) => Vm::Studio,
        LuaValue::Integer(key) => Vm::Actor(*key as u64),
        LuaValue::Number(key) => Vm::Actor(*key as u64),
        // (an Actor's whole key, as the realm table and a require's realm hold it: actor_key_value)
        LuaValue::String(bytes) => actor_key_of(&bytes.as_bytes()).map_or(Vm::Game, Vm::Actor),
        _ => Vm::Game,
    }
}

/// The VM of `target`, using `state` for stack ops only when `target` could belong to an Actor VM.
///
/// # Safety
/// `state` and `target` must be live threads of the same Luau VM.
pub(crate) unsafe fn thread_vm_raw(state: *mut ffi::lua_State, target: *mut ffi::lua_State, engine: Option<&Engine>) -> Vm {
    // SAFETY: live threads of the VM
    unsafe {
        super::raw::stack_checked(state, 0, || {
            if lua_getthreadowner(target) & STUDIO != 0 {
                return Vm::Studio;
            }
            if engine.is_some_and(|e| !e.has_actor_vm.get()) {
                return Vm::Game;
            }
            if lua_threadglobalspointer(target).is_null() {
                return Vm::Game;
            }
            ffi::luaL_checkstack(state, 4, c"vm".as_ptr());
            lua_getthreadglobals(state, target);
            // (only a metatable an engine made for a VM names one: env_realm)
            let (vm, _) = env_realm(state, engine.map_or(std::ptr::null(), |e| e.game_env_meta.get()));
            ffi::lua_pop(state, 1);
            vm
        })
    }
}

/// The VM `thread` runs in: [`STUDIO`] in its owner tag, else the VM its script globals' metatable names (an Actor's script, a
/// module an Actor's script required), else the game's
pub fn thread_vm(lua: &Lua, thread: &LuaThread) -> Vm {
    // SAFETY: live threads of `lua`
    unsafe { thread_vm_raw(lua.state(), thread.state(), None) }
}

/// Engine-aware [`thread_vm`]: skips stack and metatable lookups when no Actor VM exists (or when the metatable is the game VM's).
#[inline]
pub(crate) fn thread_vm_for(engine: &Engine, lua: &Lua, thread: &LuaThread) -> Vm {
    // SAFETY: live threads of `lua`
    unsafe { thread_vm_raw(lua.state(), thread.state(), Some(engine)) }
}

/// The VM of the running thread ([`thread_vm`])
#[inline]
pub fn running_vm(lua: &Lua) -> Vm {
    let state = lua.state();
    // SAFETY: the running thread of `lua`
    unsafe { thread_vm_raw(state, state, None) }
}

/// Engine-aware [`running_vm`].
#[inline]
pub(crate) fn running_vm_for(engine: &Engine, lua: &Lua) -> Vm {
    let state = lua.state();
    // SAFETY: the running thread of `lua`
    unsafe { thread_vm_raw(state, state, Some(engine)) }
}

/// Whether this DataModel runs code in more than its game VM yet (a Studio or an Actor environment was made): until then nothing
/// crosses, and the crossing checks cost nothing
#[inline]
pub fn split(engine: &Engine) -> bool {
    engine.split_vms.get()
}

/// What a client raises when code calls a function another VM sent (measured: no position)
pub const FOREIGN: &str = "Attempt to load a function from a different Lua VM";

unsafe extern "C-unwind" fn refuse_foreign(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: a C function's own state; lua_error raises the message on top
    unsafe {
        ffi::lua_pushstring(state, c"Attempt to load a function from a different Lua VM".as_ptr());
        ffi::lua_error(state)
    }
}

/// Pushes a new foreign C function directly onto `state`'s stack without creating an mlua registry ref.
///
/// # Safety
/// `state` must be a live thread with at least 1 free stack slot.
#[inline]
pub(crate) unsafe fn push_foreign(state: *mut ffi::lua_State) {
    // SAFETY: caller's contract; `refuse_foreign` touches only its own stack
    unsafe {
        ffi::lua_pushcclosurek(state, refuse_foreign, std::ptr::null(), 0, None);
    }
}

/// A function another VM sent, as the receiving VM gets it: a new C function each time (each crossing makes one) that raises
/// [`FOREIGN`] when called, read by `debug.info` as a C function with no name.
pub fn foreign(lua: &Lua) -> LuaResult<LuaFunction> {
    // SAFETY: `refuse_foreign` touches only its own stack
    unsafe { lua.create_c_function(refuse_foreign) }
}

/// Replaces every function reachable from the table at `index` with a fresh foreign C closure, in place on `state`.
/// Updating an existing non-nil key's value via `lua_rawset` never inserts a new key or rehashes (ltable.cpp `luaH_set`),
/// so `lua_next` traversal remains valid.
///
/// # Safety
/// `state` must be a live thread and `index` must refer to a Luau table on its stack.
unsafe fn cross_table_on_stack(state: *mut ffi::lua_State, index: c_int, seen: &mut Vec<*const c_void>) {
    unsafe {
        let table_idx = if index < 0 { ffi::lua_gettop(state) + 1 + index } else { index };
        ffi::luaL_checkstack(state, 5, c"vm".as_ptr());
        ffi::lua_pushnil(state);
        while ffi::lua_next(state, table_idx) != 0 {
            match ffi::lua_type(state, -1) {
                ffi::LUA_TFUNCTION => {
                    ffi::lua_pushvalue(state, -2);
                    push_foreign(state);
                    ffi::lua_rawset(state, table_idx);
                }
                ffi::LUA_TTABLE => {
                    if seen.is_empty() {
                        seen.push(ffi::lua_topointer(state, table_idx));
                    }
                    let child = ffi::lua_topointer(state, -1);
                    if !seen.contains(&child) {
                        seen.push(child);
                        cross_table_on_stack(state, -1, seen);
                    }
                }
                _ => {}
            }
            ffi::lua_pop(state, 1);
        }
    }
}

/// A value the receiving VM owns (a copy made for it: a new table, never one the sender holds) as it arrives from another VM:
/// each function in it, at top level or in its tables, a [`foreign`] one, replaced in place
pub fn cross(lua: &Lua, value: LuaValue) -> LuaResult<LuaValue> {
    match value {
        LuaValue::Function(_) => Ok(LuaValue::Function(foreign(lua)?)),
        LuaValue::Table(table) => {
            // SAFETY: `table` is pushed as the sole argument at index 1 and mutated in place on the C stack
            unsafe {
                lua.exec_raw::<()>(table.clone(), |state| {
                    let mut seen = Vec::new();
                    cross_table_on_stack(state, 1, &mut seen);
                })?;
            }
            Ok(LuaValue::Table(table))
        }
        other => Ok(other),
    }
}

/// Crosses a BindableFunction:Invoke's copied arguments in place (zero `exec_raw` pcall or `LuaMultiValue` reallocation).
pub(crate) fn cross_args(lua: &Lua, engine: &Engine, args: &mut LuaMultiValue) -> LuaResult<()> {
    let mut seen = Vec::new();
    let state = lua.state();
    for value in args.iter_mut() {
        match value {
            LuaValue::Function(_) => *value = LuaValue::Function(foreign(lua)?),
            LuaValue::Table(_) => {
                seen.clear();
                // SAFETY: `state` is the running thread of `engine`'s VM; the pushed table is popped before moving on
                let bridged = unsafe {
                    if ffi::lua_checkstack(state, 6) != 0 && super::raw::push_bridged(state, engine, &*value) {
                        cross_table_on_stack(state, -1, &mut seen);
                        ffi::lua_pop(state, 1);
                        true
                    } else {
                        false
                    }
                };
                if !bridged {
                    let taken = std::mem::replace(value, LuaValue::Nil);
                    *value = cross(lua, taken)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Converts a single BindableEvent:Fire argument for a receiver in another VM than the sender's (no `FromVm` userdata wrapper).
pub(crate) fn value_crossed(lua: &Lua, engine: &Engine, value: &Value) -> LuaResult<LuaValue> {
    if let Value::Lua(held) = value {
        match &**held {
            LuaValue::Function(_) => return Ok(LuaValue::Function(foreign(lua)?)),
            LuaValue::UserData(userdata) => {
                if let Ok(copied) = userdata.borrow::<super::bindable::Copied>() {
                    return super::bindable::rebuild_in(lua, engine, &copied.0, true);
                }
            }
            _ => {}
        }
    }
    super::convert::to_lua(lua, engine, value)
}

/// A BindableEvent:Fire argument that holds a function, sent from the VM `from`: each receiver converts it for its own VM
/// ([`received`]). Only a DataModel that runs more than one VM ([`split`]) wraps one.
pub struct FromVm {
    pub from: Vm,
    pub value: Value,
}

impl LuaUserData for FromVm {}

/// Whether an engine value of a sent argument holds a function (at top level, or in a table Fire copied)
fn holds_function(value: &Value) -> bool {
    let Value::Lua(held) = value else { return false };
    match &**held {
        LuaValue::Function(_) => true,
        LuaValue::UserData(userdata) => userdata.borrow::<super::bindable::Copied>().is_ok_and(|copied| holds_function_sent(&copied.0)),
        _ => false,
    }
}

fn holds_function_sent(sent: &super::bindable::Sent) -> bool {
    match sent {
        super::bindable::Sent::Value(value) => matches!(value, LuaValue::Function(_)),
        super::bindable::Sent::Buffer(_) => false,
        super::bindable::Sent::Table(entries) => entries.iter().any(|(_, item)| holds_function_sent(item)),
    }
}

/// BindableEvent:Fire's arguments, marked with the sending VM where they hold a function and the DataModel runs more than one VM
/// (each receiver then gets them as its VM does: [`received`])
pub fn mark_sent(lua: &Lua, engine: &Engine, arguments: &mut [Value]) -> LuaResult<()> {
    if !split(engine) {
        return Ok(());
    }
    let mut from = None;
    for argument in arguments.iter_mut() {
        if holds_function(argument) {
            let sender = *from.get_or_insert_with(|| running_vm_for(engine, lua));
            let value = std::mem::replace(argument, Value::Nil);
            let userdata = lua.create_userdata(FromVm { from: sender, value })?;
            *argument = Value::Lua(Box::new(LuaValue::UserData(userdata)));
        }
    }
    Ok(())
}

/// A sent argument as a receiver in the VM `receiver` gets it: a [`FromVm`] as it was sent in its own VM, crossed in another
/// (None: no such argument, converted as usual)
pub fn received(lua: &Lua, engine: &Engine, value: &Value, receiver: &dyn Fn() -> Vm) -> LuaResult<Option<LuaValue>> {
    let Value::Lua(held) = value else { return Ok(None) };
    let LuaValue::UserData(userdata) = &**held else { return Ok(None) };
    let Ok(sent) = userdata.borrow::<FromVm>() else { return Ok(None) };
    if receiver() == sent.from {
        return super::convert::to_lua(lua, engine, &sent.value).map(Some);
    }
    let Value::Lua(inner) = &sent.value else { return super::convert::to_lua(lua, engine, &sent.value).map(Some) };
    match &**inner {
        LuaValue::Function(_) => Ok(Some(LuaValue::Function(foreign(lua)?))),
        LuaValue::UserData(copied) => match copied.borrow::<super::bindable::Copied>() {
            Ok(copied) => super::bindable::rebuild_in(lua, engine, &copied.0, true).map(Some),
            Err(_) => Ok(Some(LuaValue::UserData(copied.clone()))),
        },
        other => Ok(Some(other.clone())),
    }
}

/// The VM a connection's handlers run in: its connecting thread's (kept for a script's thread: scripts.rs), else the game's
pub fn connection_vm(lua: &Lua, engine: &Engine, connection: crate::signal::ConnectionId) -> Vm {
    let connector = engine.state.borrow().signals.connector(connection);
    connector.map_or(Vm::Game, |thread| thread_vm_for(engine, lua, &thread))
}

thread_local! {
    /// The next copy of an Invoke's results crosses VMs: set by the invoker's Answer for an outcome of a callback of another VM
    /// (services.luau, `Outcome.Crossed`: lua/bindable.rs run_own) and taken by the copy that follows it at once (R.InvokeCopied)
    static CROSS_NEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// R.CrossNext: the next copy of an Invoke's results crosses VMs
pub fn cross_next() {
    CROSS_NEXT.with(|next| next.set(true));
}

/// Whether this copy of an Invoke's results crosses VMs ([`cross_next`]), which it uses up
pub fn take_cross_next() -> bool {
    CROSS_NEXT.with(|next| next.replace(false))
}

/// What a BindableFunction's callback of the VM `to` gets from an invoker of the VM `from`, and how its outcome goes back: `args`
/// (Invoke's copies, new tables) crossed in place, and `finished` given outcomes marked `Crossed` (a successful one: its
/// results' copy crosses, [`cross_next`]). As they are when both are one VM's.
pub fn invoke_across(lua: &Lua, from: Vm, to: Vm, args: LuaMultiValue, finished: LuaFunction) -> LuaResult<(LuaMultiValue, LuaFunction)> {
    if from == to {
        return Ok((args, finished));
    }
    let args = args.into_iter().map(|value| cross(lua, value)).collect::<LuaResult<LuaMultiValue>>()?;
    let finished = lua.create_function(move |_, outcome: LuaTable| {
        if outcome.raw_get::<bool>(1)? {
            outcome.raw_set("Crossed", true)?;
        }
        finished.call::<()>(outcome)
    })?;
    Ok((args, finished))
}

// The Studio VM's own libraries: its `math` (its own random stream) and `Random` (its own unseeded sequence), frozen copies of
// the game VM's with those members replaced; every other global its environments read through to the shared globals.

/// The Studio VM's `math.random` and `math.randomseed`, sharing one 64-bit PCG32 state of their own inside Luau
/// (patches/luau/32-random-stream.patch)
fn studio_math_functions(lua: &Lua) -> LuaResult<(LuaFunction, LuaFunction)> {
    // SAFETY: `lua_pushrandomstream` pushes the `(random, randomseed)` pair backed by a fresh 8-byte upvalue userdata.
    unsafe {
        lua.exec_raw::<(LuaFunction, LuaFunction)>((), |state| {
            lua_pushrandomstream(state);
        })
    }
}

/// Shallow-copies all key-value pairs from `source` into `dest` directly on the Luau stack (zero mlua registry refs).
fn copy_table_raw(lua: &Lua, source: &LuaTable, dest: &LuaTable) -> LuaResult<()> {
    // SAFETY: `source` is at index 1 and `dest` at index 2; `lua_next` pushes key/value pairs which are raw-set into `dest`.
    unsafe {
        lua.exec_raw::<()>((source, dest), |state| {
            ffi::luaL_checkstack(state, 5, c"copy".as_ptr());
            ffi::lua_pushnil(state);
            while ffi::lua_next(state, 1) != 0 {
                ffi::lua_pushvalue(state, -2);
                ffi::lua_insert(state, -2);
                ffi::lua_rawset(state, 2);
            }
        })
    }
}

/// A frozen copy of `library` with `replaced` set over its members
fn library_copy(lua: &Lua, library: &LuaTable, replaced: &[(&str, LuaValue)]) -> LuaResult<LuaTable> {
    let copy = lua.create_table()?;
    copy_table_raw(lua, library, &copy)?;
    for (name, value) in replaced {
        copy.raw_set(*name, value.clone())?;
    }
    copy.set_readonly(true);
    Ok(copy)
}

/// What the Studio VM's environments read through (their metatable's `__index`): the shared globals as they are when the VM is
/// made, copied (a global read takes one table, as the game VM's), with its own `math` and `Random`; what a host adds to the
/// shared globals later is read through to them. Made with the VM's first environment; its random stream starts from the run's
/// seed, as the game VM's does ([`reseed`]).
pub fn studio_globals(lua: &Lua, engine: &Rc<Engine>, shared: &LuaTable) -> LuaResult<LuaTable> {
    let (random, randomseed) = studio_math_functions(lua)?;
    let math: LuaTable = shared.raw_get("math")?;
    let math = library_copy(lua, &math, &[("random", LuaValue::Function(random)), ("randomseed", LuaValue::Function(randomseed.clone()))])?;
    let globals = lua.create_table_with_capacity(0, 128)?;
    copy_table_raw(lua, shared, &globals)?;
    globals.raw_set("math", math)?;
    if let LuaValue::Table(library) = shared.raw_get::<LuaValue>("Random")? {
        let new = super::types::random_constructor(lua, engine, true)?;
        globals.raw_set("Random", library_copy(lua, &library, &[("new", LuaValue::Function(new))])?)?;
    }
    let meta = lua.create_table_with_capacity(0, 1)?;
    meta.raw_set("__index", shared)?;
    globals.set_metatable(Some(meta))?;
    globals.set_readonly(true);
    engine.lua.borrow_mut().studio_randomseed = Some(randomseed);
    reseed(engine)?;
    Ok(globals)
}

/// The Studio VM's math.random from the run's seed, as the game VM's is reseeded (lua/globals.rs randomseed)
pub fn reseed(engine: &Engine) -> LuaResult<()> {
    let function = engine.lua.borrow().studio_randomseed.clone();
    if let Some(function) = function {
        let seed = engine.state.borrow().sched.random_seed;
        function.call::<()>(seed)?;
    }
    Ok(())
}

/// Freezes the library tables of the shared globals, as every VM's are (measured, see the module's notes): each table a global
/// name holds but `_G`, `shared` and the engine's own (`__` names)
pub fn freeze_libraries(shared: &LuaTable) -> LuaResult<()> {
    for pair in shared.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair?;
        let (LuaValue::String(name), LuaValue::Table(library)) = (&key, &value) else { continue };
        let name = name.as_bytes();
        if &*name == b"_G" || &*name == b"shared" || name.starts_with(b"__") {
            continue;
        }
        library.set_readonly(true);
    }
    Ok(())
}

/// [`freeze_libraries`] directly on the Luau stack (zero mlua registry refs per global at engine boot).
pub(crate) fn freeze_libraries_in(lua: &Lua, shared: &LuaTable) -> LuaResult<()> {
    // SAFETY: `shared` is at index 1; `lua_next` walks every entry without allocating mlua handles.
    unsafe {
        lua.exec_raw::<()>(shared, |state| {
            ffi::luaL_checkstack(state, 4, c"freeze".as_ptr());
            ffi::lua_pushnil(state);
            while ffi::lua_next(state, 1) != 0 {
                if ffi::lua_type(state, -1) == ffi::LUA_TTABLE && ffi::lua_type(state, -2) == ffi::LUA_TSTRING {
                    let mut len = 0usize;
                    let ptr = ffi::lua_tolstring(state, -2, &mut len) as *const u8;
                    if !ptr.is_null() {
                        let name = std::slice::from_raw_parts(ptr, len);
                        if name != b"_G" && name != b"shared" && !name.starts_with(b"__") {
                            ffi::lua_setreadonly(state, -1, 1);
                        }
                    }
                }
                ffi::lua_pop(state, 1);
            }
        })
    }
}
