//! A SoundGroup's and a Sound's Volume write stores the same number on every write path (lua/instance.rs volume_for), on a client
//! and a server: the C fast path with a number and with a numeric string (lua/raw.rs Write::Volume), and the slow path
//! (instance::assign: coerce, then script_set_property). Each stores the float32 the number narrows to, held to 0..10, NaN keeping
//! the value and a -0 kept, as a 0.747 client and server do (parity probe sound_group_volume). Rust 1.90 builds of the fast path
//! stored +0 for a -0 before volume_for tested it by its bits.

use mlua::prelude::*;

use crate::{Emulator, Engine, Options, RunContext, lua::globals::CallOutcome, mount::ProjectSpec};

/// The Volume each write starts from, and what a NaN keeps
const BEFORE: f64 = 2.5;

/// Each number written and what it stores: the float32 it narrows to, held to 0..10; a -0, and a negative number narrowing to
/// one, kept; NaN (also with the sign bit, as x86's 0/0 makes it) keeping [`BEFORE`]. (No float32 subnormals: a script's write
/// narrows in the VM's flushing float mode, lua/float_mode.rs, and the slow path's call here does not run in a script.)
const CASES: [(f64, f64); 16] = [
    (-0.0, -0.0),
    (-1e-300, -0.0),
    (0.0, 0.0),
    (-1e-30, 0.0),
    (-0.001, 0.0),
    (-1.0, 0.0),
    (f64::NEG_INFINITY, 0.0),
    (1e-30, 1.0000000031710769e-30),
    (0.3, 0.30000001192092896),
    (10.0, 10.0),
    (10.000001, 10.0),
    (10.5, 10.0),
    (1e9, 10.0),
    (f64::INFINITY, 10.0),
    (f64::NAN, BEFORE),
    (f64::from_bits(0xFFF8_0000_0000_0000), BEFORE),
];

const SOURCE: &str = r#"
local Group = Instance.new("SoundGroup")
Group.Parent = game:GetService("SoundService")
local Sound = Instance.new("Sound")
Sound.Parent = workspace
return function(Target, Value)
	Target.Volume = Value
end, Group, Sound
"#;

fn same(got: Option<f64>, want: f64) -> bool {
    got.is_some_and(|got| got.to_bits() == want.to_bits())
}

#[test]
fn volume_writes_store_the_same_number_on_every_path() {
    for server in [false, true] {
        let side = if server { "server" } else { "client" };
        let options = if server {
            Options { mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }
        } else {
            Options { mode: "play".into(), ..Options::default() }
        };
        let emulator = Emulator::start(Engine::new(options).expect("engine"), &ProjectSpec::default()).expect("start");
        let (lua, engine) = (&*emulator.lua, &emulator.engine);
        let call = emulator.run("VolumeWrites", SOURCE).expect("run");
        let values = match call.outcome().expect("outcome") {
            CallOutcome::Finished(values) => values,
            CallOutcome::Failed(message, _) => panic!("{side}: {message}"),
            CallOutcome::Pending => panic!("{side}: the script yielded"),
        };
        let write: LuaFunction = lua.unpack(values[0].clone()).expect("the write function");
        let volume = engine.reflection.name_id("Volume").expect("Volume");
        let key = LuaValue::String(lua.create_string("Volume").unwrap());
        for (class, target) in [("SoundGroup", values[1].clone()), ("Sound", values[2].clone())] {
            let id = super::instance_id(&target).expect("an instance");
            let stored = || engine.state.borrow().dom.number(id, volume);
            let reset = || {
                write.call::<()>((target.clone(), BEFORE)).expect("reset");
                assert!(same(stored(), BEFORE), "{side} {class}: the reset to {BEFORE} stored {:?}", stored());
            };
            for (written, want) in CASES {
                let mut paths = vec![("fast, a number", LuaValue::Number(written))];
                if written.is_finite() {
                    paths.push(("fast, a numeric string", LuaValue::String(lua.create_string(format!("{written:?}")).unwrap())));
                }
                for (path, value) in paths {
                    reset();
                    write.call::<()>((target.clone(), value)).expect("write");
                    let got = stored();
                    assert!(same(got, want), "{side} {class} {path}: {written:?} stored {got:?}, not {want:?}");
                }
                reset();
                assert!(super::instance::assign(lua, engine, id, &key, &LuaValue::Number(written)).is_ok(), "{side} {class}: slow write");
                let got = stored();
                assert!(same(got, want), "{side} {class} slow path: {written:?} stored {got:?}, not {want:?}");
            }
        }
    }
}
