//! The realm a function's or a thread's environment names (lua/vms.rs meta_realm, env_realm; lua/builtins.rs push_requiring_env)
//! and the stack its readers leave: for each kind of environment (the game's, the harness's own, an Actor's, the Studio VM's, a
//! script's table whose metatable carries a made-up VM field, a table without one, a value that is no table), every helper reads
//! the realm the engine registered alone and leaves the caller's stack as its contract says, a value below untouched.

use std::cell::RefCell;
use std::ffi::c_int;

use mlua::{ffi, prelude::*};

use super::vms::{self, Vm};
use crate::{Emulator, Engine, Options, mount::ProjectSpec};

/// The environments, by name, with the realm each names
fn environments(lua: &Lua, engine: &std::rc::Rc<Engine>) -> Vec<(&'static str, LuaValue, (Vm, bool))> {
    let script = engine.world().workspace;
    // (as a run's harness mount says, lua/modules.rs mark_harness_tree: the harness's own environments come after it)
    engine.modules.borrow_mut().harness_mounted = true;
    let forged = |vm: LuaValue| {
        let env = lua.create_table().unwrap();
        let meta = lua.create_table().unwrap();
        meta.raw_set("r-engine.vm", vm).unwrap();
        meta.raw_set("__index", lua.globals()).unwrap();
        env.set_metatable(Some(meta)).unwrap();
        LuaValue::Table(env)
    };
    vec![
        ("game", LuaValue::Table(super::modules::environment_in(lua, engine, script, Vm::Game).unwrap()), (Vm::Game, false)),
        ("harness", LuaValue::Table(super::modules::environment_with(lua, engine, script, Vm::Game, true).unwrap()), (Vm::Game, true)),
        ("actor", LuaValue::Table(super::modules::environment_in(lua, engine, script, Vm::Actor(7)).unwrap()), (Vm::Actor(7), false)),
        ("studio", LuaValue::Table(super::modules::environment_in(lua, engine, script, Vm::Studio).unwrap()), (Vm::Studio, false)),
        ("forged studio", forged(LuaValue::Boolean(true)), (Vm::Game, false)),
        ("forged actor", forged(LuaValue::Number(7.0)), (Vm::Game, false)),
        ("no metatable", LuaValue::Table(lua.create_table().unwrap()), (Vm::Game, false)),
        ("no table", LuaValue::Number(1.0), (Vm::Game, false)),
    ]
}

fn emulator() -> Emulator {
    Emulator::start(Engine::new(Options::default()).unwrap(), &ProjectSpec::default()).unwrap()
}

/// The realm value prelude.luau Require takes for a realm, as its Luau type: what push_caller pushes
fn realm_type(realm: (Vm, bool)) -> c_int {
    match realm {
        (_, true) => ffi::LUA_TLIGHTUSERDATA,
        (Vm::Game, false) => ffi::LUA_TNIL,
        (Vm::Studio, false) => ffi::LUA_TBOOLEAN,
        (Vm::Actor(_), false) => ffi::LUA_TSTRING,
    }
}

/// env_realm and meta_realm, the environment on top of a sentinel: the realm the engine registered, the stack as it was
#[test]
fn an_environments_realm_is_read_with_the_stack_left_as_it_was() {
    let emulator = emulator();
    let (lua, engine) = (&*emulator.lua, &emulator.engine);
    let cases = environments(lua, engine);
    let game_meta = engine.game_env_meta.get();
    assert!(!game_meta.is_null(), "the game's environments have their metatable");
    for (name, env, expected) in cases {
        let got = std::cell::Cell::new(None);
        // SAFETY: the sentinel and the environment are pushed as the arguments; the closure leaves the stack as it found it
        unsafe {
            lua.exec_raw::<()>(("sentinel", env), |state| {
                ffi::lua_rawcheckstack(state, 4);
                let top = ffi::lua_gettop(state);
                let realm = vms::env_realm(state, game_meta);
                assert_eq!(ffi::lua_gettop(state), top, "{name}: env_realm's stack");
                let by_address_alone = vms::env_realm(state, std::ptr::null());
                assert_eq!(ffi::lua_gettop(state), top, "{name}: env_realm's stack without the game's metatable");
                assert_eq!(realm, by_address_alone, "{name}: the game's metatable is a shortcut, not a rule");
                if ffi::lua_type(state, -1) == ffi::LUA_TTABLE && ffi::lua_getmetatable(state, -1) != 0 {
                    let meta = vms::meta_realm(state);
                    assert_eq!(ffi::lua_gettop(state), top + 1, "{name}: meta_realm's stack");
                    ffi::lua_pop(state, 1);
                    if name != "game" {
                        assert_eq!(meta, realm, "{name}: the metatable's realm");
                    }
                }
                assert_eq!(ffi::lua_type(state, -2), ffi::LUA_TSTRING, "{name}: the value below");
                got.set(Some(realm));
                ffi::lua_settop(state, 0);
            })
            .unwrap();
        }
        assert_eq!(got.get(), Some(expected), "{name}");
    }
}

/// thread_vm_raw (a thread's VM, read on another's stack), for a thread whose script globals are each environment: the VM the engine
/// registered, the stack as it was
#[test]
fn a_threads_vm_is_read_with_the_stack_left_as_it_was() {
    let emulator = emulator();
    let (lua, engine) = (&*emulator.lua, &emulator.engine);
    for (name, env, (vm, _)) in environments(lua, engine) {
        let LuaValue::Table(env) = env else { continue };
        let thread = lua.create_thread(lua.create_function(|_, ()| Ok(())).unwrap()).unwrap();
        crate::scripts::set_thread(lua, &thread, Some(&env), 0);
        let got = std::cell::Cell::new(None);
        // SAFETY: the sentinel is pushed as the argument; `thread` is a live thread of the VM, not running
        unsafe {
            lua.exec_raw::<()>("sentinel", |state| {
                let top = ffi::lua_gettop(state);
                got.set(Some(vms::thread_vm_raw(state, thread.state(), Some(engine))));
                assert_eq!(ffi::lua_gettop(state), top, "{name}: thread_vm_raw's stack");
                assert_eq!(ffi::lua_type(state, -1), ffi::LUA_TSTRING, "{name}: the value below");
                ffi::lua_settop(state, 0);
            })
            .unwrap();
        }
        assert_eq!(got.get(), Some(vm), "{name}: the thread's VM");
    }
}

/// What [`probe`] runs, on the stack of the thread that calls it
type Probe = Box<dyn FnMut(*mut ffi::lua_State)>;

thread_local! {
    static PROBE: RefCell<Option<Probe>> = const { RefCell::new(None) };
}

/// A C function that runs [`PROBE`] on its caller's stack (a Luau function's, or a thread's whose bottom it is) and returns nothing
unsafe extern "C-unwind" fn probe(state: *mut ffi::lua_State) -> c_int {
    let mut run = PROBE.with(|cell| cell.borrow_mut().take()).expect("a probe");
    run(state);
    PROBE.with(|cell| *cell.borrow_mut() = Some(run));
    0
}

/// The require's two readers, cached path (caller_vm_from_stack) and uncached (push_caller, which pushes the script and the realm),
/// called from a Luau function whose environment is each one, and from a thread with no Luau function on it (a require scheduled as
/// it is) whose script globals are each one: the same realm by either path, the script the function's or `false`, the stack as the
/// contract says. And the Actor checks' reader (actors::caller_vm) from the same function, its stack as it was.
#[test]
fn a_requires_realm_is_one_rule_on_either_path_with_the_stack_as_its_contract_says() {
    let emulator = emulator();
    let (lua, engine) = (&*emulator.lua, &emulator.engine);
    let api = super::raw::api(engine).expect("the engine's raw API");
    let cases = environments(lua, engine);
    let game_meta = engine.game_env_meta.get();
    // SAFETY: `probe` follows the C function protocol
    let probe_function = unsafe { lua.create_c_function(probe) }.unwrap();
    let actor_reader = lua
        .create_function(|lua, ()| {
            // SAFETY: the running thread of `lua`
            let top = unsafe { ffi::lua_gettop(lua.state()) };
            let vm = super::actors::caller_vm(lua);
            assert_eq!(unsafe { ffi::lua_gettop(lua.state()) }, top, "actors::caller_vm's stack");
            Ok(super::vms::to_lua(vm.unwrap_or(Vm::Game)))
        })
        .unwrap();
    for (name, env, realm) in cases {
        let LuaValue::Table(env) = env else { continue };
        for from_function in [true, false] {
            let seen: std::rc::Rc<RefCell<Vec<(Vm, c_int, c_int)>>> = Default::default();
            let record = seen.clone();
            let api = api.clone();
            PROBE.with(|cell| {
                *cell.borrow_mut() = Some(Box::new(move |state| unsafe {
                    ffi::lua_pushstring(state, c"sentinel".as_ptr());
                    let top = ffi::lua_gettop(state);
                    let vm = super::builtins::caller_vm_from_stack(state, game_meta);
                    assert_eq!(ffi::lua_gettop(state), top, "caller_vm_from_stack's stack");
                    super::builtins::push_caller(state, Some(&*api), true, true);
                    assert_eq!(ffi::lua_gettop(state), top + 2, "push_caller pushes the script and the realm");
                    assert_eq!(ffi::lua_type(state, top), ffi::LUA_TSTRING, "the value below");
                    record.borrow_mut().push((vm, ffi::lua_type(state, -2), ffi::lua_type(state, -1)));
                    ffi::lua_settop(state, top - 1);
                }))
            });
            if from_function {
                let chunk = lua.load("local probe = ... probe()").set_name("=probe").set_environment(env.clone()).into_function().unwrap();
                chunk.call::<()>(probe_function.clone()).unwrap();
            } else {
                let thread = lua.create_thread(probe_function.clone()).unwrap();
                crate::scripts::set_thread(lua, &thread, Some(&env), 0);
                thread.resume::<()>(()).unwrap();
            }
            let seen = seen.borrow();
            let (vm, script, realm_value) = seen[0];
            let place = if from_function { "a function's" } else { "a thread's own" };
            assert_eq!(vm, realm.0, "{name}, {place}: the cached path's VM");
            assert_eq!(realm_value, realm_type(realm), "{name}, {place}: the uncached path's realm");
            let expected_script = match (from_function, name) {
                (false, _) => ffi::LUA_TBOOLEAN,
                (true, "game" | "harness" | "actor" | "studio") => ffi::LUA_TUSERDATA,
                (true, _) => ffi::LUA_TNIL,
            };
            assert_eq!(script, expected_script, "{name}, {place}: the requiring script");
        }
        let chunk = lua.load("local read = ... return read()").set_name("=probe").set_environment(env.clone()).into_function().unwrap();
        let vm = super::vms::from_lua(&chunk.call::<LuaValue>(actor_reader.clone()).unwrap());
        assert_eq!(vm, realm.0, "{name}: the Actor checks' VM");
    }
    PROBE.with(|cell| cell.borrow_mut().take());
}

/// require's caller, and so the getfenv and setfenv guard's, is the nearest Luau function on the stack that is not the engine's own
/// (lua/builtins.rs push_calling_env), told by the mark the engine gives its own Luau as it loads it (cost.rs engine_luau), never
/// by an environment a script's function can have too: a script's function in the VM's globals, in the builtins table or in a game
/// environment is a caller of its own, so the harness's function that called it lends it nothing; the engine's own Luau between
/// them is passed over whatever its environment. Before, a function in the VM's globals was taken for the engine's and passed
/// over, the harness's function above it found, and the require was the harness's.
#[test]
fn the_requiring_code_is_the_nearest_that_is_not_the_engines_own() {
    let emulator = emulator();
    let (lua, engine) = (&*emulator.lua, &emulator.engine);
    let script = engine.world().workspace;
    let harness = super::modules::environment_with(lua, engine, script, Vm::Game, true).unwrap();
    let game = super::modules::environment_in(lua, engine, script, Vm::Game).unwrap();
    let builtins = engine.lua.borrow().shared.clone().unwrap();
    let api = super::raw::api(engine).expect("the engine's raw API");
    // SAFETY: `probe` follows the C function protocol
    let probe_function = unsafe { lua.create_c_function(probe) }.unwrap();
    for (name, middle, engine_own, harness_realm) in [
        ("a script's function in the VM's globals", lua.globals(), false, false),
        ("a script's function in the builtins table", builtins.clone(), false, false),
        ("a script's function in a game environment", game.clone(), false, false),
        ("the engine's own Luau in a game environment", game.clone(), true, true),
        ("the engine's own Luau in the builtins table", builtins.clone(), true, true),
    ] {
        let seen: std::rc::Rc<std::cell::Cell<Option<c_int>>> = Default::default();
        let record = seen.clone();
        let api = api.clone();
        PROBE.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(move |state| unsafe {
                super::builtins::push_caller(state, Some(&*api), true, true);
                record.set(Some(ffi::lua_type(state, -1)));
                ffi::lua_pop(state, 2);
            }))
        });
        let function = lua.load("local probe = ... probe()").set_name("=Middle").set_environment(middle).into_function().unwrap();
        let function = if engine_own { crate::cost::engine_luau(lua, function).unwrap() } else { function };
        let caller = lua.load("local middle, probe = ... middle(probe)").set_name("=Harness").set_environment(harness.clone()).into_function().unwrap();
        caller.call::<()>((function, probe_function.clone())).unwrap();
        let expected = if harness_realm { ffi::LUA_TLIGHTUSERDATA } else { ffi::LUA_TNIL };
        assert_eq!(seen.get(), Some(expected), "{name}: the requiring code's realm");
    }
    PROBE.with(|cell| cell.borrow_mut().take());
}

/// The realm table is the Luau state's own (lua/vms.rs register_realm): a VM that closed while its Engine was kept leaves nothing
/// behind for another VM on the same thread. The next VM has no realm table until it makes an environment of its own that names a
/// realm, and then knows that one alone; a script's tables in it, forged or not, name the game's VM.
#[test]
fn the_realm_table_lives_and_goes_with_its_luau_state() {
    // (the first emulator's parts owned apart: its drop never runs, each part goes once, by hand, so the VM can close while the
    // Engine is kept, as an embedder may, and both go in the end)
    let mut first = std::mem::ManuallyDrop::new(emulator());
    let script = first.engine.world().workspace;
    super::modules::environment_in(&first.lua, &first.engine, script, Vm::Actor(3)).unwrap();
    super::modules::environment_with(&first.lua, &first.engine, script, Vm::Game, true).unwrap();
    let kept = first.engine.clone();
    let gone = std::rc::Rc::downgrade(&kept);
    // SAFETY: each field of the Emulator is dropped once here and never used again (the Emulator's own drop never runs): the Lua
    // first, closing the VM, then its project and its handle of the engine, which `kept` keeps
    unsafe {
        std::mem::ManuallyDrop::drop(&mut first.lua);
        std::ptr::drop_in_place(&mut first.project);
        std::ptr::drop_in_place(&mut first.engine);
    }
    let second = emulator();
    let lua = &*second.lua;
    assert!(lua.named_registry_value::<Option<LuaTable>>("r-engine.realms").unwrap().is_none(), "a new VM has no realm table of its own yet");
    let script = second.engine.world().workspace;
    let actor = super::modules::environment_in(lua, &second.engine, script, Vm::Actor(5)).unwrap();
    let realms: LuaTable = lua.named_registry_value("r-engine.realms").unwrap();
    assert_eq!(realms.pairs::<LuaValue, LuaValue>().count(), 1, "the new VM's realm table holds its own metatable alone");
    for (env, expected) in [(LuaValue::Table(actor), (Vm::Actor(5), false))].into_iter().chain(
        (0..64).map(|_| {
            let env = lua.create_table().unwrap();
            let meta = lua.create_table().unwrap();
            meta.raw_set("r-engine.vm", 3).unwrap();
            env.set_metatable(Some(meta)).unwrap();
            (LuaValue::Table(env), (Vm::Game, false))
        }),
    ) {
        let got = std::cell::Cell::new(None);
        // SAFETY: the environment is pushed as the argument; the closure leaves the stack as it found it
        unsafe {
            lua.exec_raw::<()>(env, |state| {
                ffi::lua_rawcheckstack(state, 4);
                got.set(Some(vms::env_realm(state, std::ptr::null())));
                ffi::lua_settop(state, 0);
            })
            .unwrap();
        }
        assert_eq!(got.get(), Some(expected));
    }
    // (the kept engine goes too: its teardown, as the Emulator's drop does after the VM, then its last handle)
    kept.teardown();
    drop(kept);
    assert!(gone.upgrade().is_none(), "the first engine is gone once its last handle is");
}

/// An Actor VM's key is all of its 64 bits wherever the state holds it (lua/vms.rs actor_key_value): two Actors whose keys differ
/// past 2^53 (2^53 and 2^53 + 1: a slot's generation of 2^21 already reaches there) keep their own realm in the realm table, in a
/// thread's VM and in the realm a require is made in. Before, a key was a Luau number: 2^53 + 1 read as 2^53.
#[test]
fn an_actors_whole_key_is_kept_past_two_to_the_fifty_three() {
    let emulator = emulator();
    let (lua, engine) = (&*emulator.lua, &emulator.engine);
    let script = engine.world().workspace;
    let api = super::raw::api(engine).expect("the engine's raw API");
    // SAFETY: `probe` follows the C function protocol
    let probe_function = unsafe { lua.create_c_function(probe) }.unwrap();
    for key in [(1u64 << 53) - 1, 1 << 53, (1 << 53) + 1, u64::MAX] {
        let env = super::modules::environment_in(lua, engine, script, Vm::Actor(key)).unwrap();
        let got = std::cell::Cell::new(None);
        // SAFETY: the environment is pushed as the argument; the closure leaves the stack as it found it
        unsafe {
            lua.exec_raw::<()>(LuaValue::Table(env.clone()), |state| {
                ffi::lua_rawcheckstack(state, 4);
                got.set(Some(vms::env_realm(state, std::ptr::null())));
                ffi::lua_settop(state, 0);
            })
            .unwrap();
        }
        assert_eq!(got.get(), Some((Vm::Actor(key), false)), "the realm table's key {key}");
        let thread = lua.create_thread(lua.create_function(|_, ()| Ok(())).unwrap()).unwrap();
        crate::scripts::set_thread(lua, &thread, Some(&env), 0);
        // SAFETY: `thread` is a live thread of the VM, not running
        let vm = unsafe { lua.exec_raw::<()>((), |state| got.set(Some((vms::thread_vm_raw(state, thread.state(), Some(engine)), false)))) };
        vm.unwrap();
        assert_eq!(got.get(), Some((Vm::Actor(key), false)), "the thread's VM, key {key}");
        let pushed: std::rc::Rc<RefCell<Option<(Vm, bool)>>> = Default::default();
        let (record, api) = (pushed.clone(), api.clone());
        PROBE.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(move |state| unsafe {
                super::builtins::push_caller(state, Some(&*api), false, true);
                // (the realm value pushed, as prelude.luau Require hands it to RequireBegin: lua/modules.rs realm_of reads it)
                let realm = match ffi::lua_type(state, -1) {
                    ffi::LUA_TSTRING => {
                        let mut len = 0usize;
                        let bytes = ffi::lua_tolstring(state, -1, &mut len);
                        vms::actor_key_of(std::slice::from_raw_parts(bytes.cast::<u8>(), len)).map(|key| (Vm::Actor(key), false))
                    }
                    _ => None,
                };
                *record.borrow_mut() = realm;
                ffi::lua_pop(state, 2);
            }))
        });
        let chunk = lua.load("local probe = ... probe()").set_name("=probe").set_environment(env).into_function().unwrap();
        chunk.call::<()>(probe_function.clone()).unwrap();
        assert_eq!(*pushed.borrow(), Some((Vm::Actor(key), false)), "the realm a require is made in, key {key}");
        let value = vms::actor_key_value(lua, key).unwrap();
        assert_eq!(super::modules::realm_of(&value), (Vm::Actor(key), false), "RequireBegin's reading of it, key {key}");
    }
    PROBE.with(|cell| cell.borrow_mut().take());
}
