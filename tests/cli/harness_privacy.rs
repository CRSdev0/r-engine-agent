//! A harness's own modules are its alone (src/lua/modules.rs private_realm): at identity 2 the harness runs in the game's VM, and
//! a game Script, a game ModuleScript or anything else of the game's that requires the harness module or one mounted under it gets
//! a copy of its own, never the harness's values (its entry functions, a helper it set up). The game's modules the harness
//! requires stay the game's, one copy for both; an Actor's VM and the Studio VM (identities 4 and 5) are as they were. Through the
//! built `r-engine`, with an inert counter for a helper: no Context is ever handed to the game's code.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("r-engine-privacy-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The place: a game Script and an Actor (with a Script) in ServerStorage, which the harness moves to where they run; a game
/// ModuleScript that calls the harness's helper; and the harness (`Guard.luau`) with its helper mounted under it (`Guard/Helper`)
fn place(root: &Path, harness: &str) {
    write(
        root,
        "default.project.json",
        r#"{"name":"Privacy","tree":{"$className":"DataModel",
            "ServerStorage":{"$className":"ServerStorage","$path":"server",
                "ActorBox":{"$className":"Actor","ActorReader":{"$path":"actor/ActorReader.server.luau"}}},
            "ReplicatedStorage":{"$className":"ReplicatedStorage","Shared":{"$path":"shared"}}}}"#,
    );
    let helper_path = "game:GetService('ReplicatedStorage'):WaitForChild('RInterfaceFixtures'):WaitForChild('Guard'):WaitForChild('Helper')";
    write(
        root,
        "server/Reader.server.luau",
        &format!(
            "local Helper = require({helper_path})
print('game script', Helper.Next())
local Export = require(game:GetService('ReplicatedStorage').RInterfaceFixtures.Guard)
print('game script has the harness export', rawequal(Export, shared.HarnessExport))"
        ),
    );
    write(root, "server/EarlyReader.server.luau", "shared.EarlyGot = require(game:GetService('ReplicatedStorage'):WaitForChild('RInterfaceFixtures'):WaitForChild('Guard'))");
    write(root, "actor/ActorReader.server.luau", &format!("print('actor', require({helper_path}).Next())"));
    write(root, "shared/Probe.luau", &format!("return function() return require({helper_path}).Next() end"));
    write(root, "shared/Slow.luau", "task.wait(0.1) return {}");
    write(root, "Guard/Helper.luau", "local Count = 0 return { Next = function() Count += 1 return Count end }");
    write(root, "Guard.luau", harness);
}

/// What the harness does, the same in either form: its helper first, then the game's Script and Actor started, then the game's
/// module that calls the helper, then the helper again
const BODY: &str = "
	local Helper = require(script.Helper)
	print('harness', Helper.Next())
	game:GetService('ServerStorage').Reader.Parent = game:GetService('ServerScriptService')
	game:GetService('ServerStorage').ActorBox.Parent = workspace
	task.wait(0.1)
	print('game module', require(game:GetService('ReplicatedStorage').Shared.Probe)())
	print('harness', Helper.Next())";

fn plain() -> String {
    format!("local function Run(Context)\n\tshared.HarnessExport = Run{BODY}\nend\nreturn Run\n")
}

fn split() -> String {
    format!("local Harness = {{}}\nfunction Harness.Prepare(Context)\n\tshared.HarnessExport = Harness\nend\nfunction Harness.Run(Context){BODY}\nend\nreturn Harness\n")
}

fn run(root: &Path, identity: &str) -> Vec<String> {
    run_for(root, identity, "0.5")
}

fn run_for(root: &Path, identity: &str, seconds: &str) -> Vec<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_r-engine"));
    command.args(["run", "--harness", &root.join("Guard.luau").to_string_lossy(), "--rojo", &root.join("default.project.json").to_string_lossy()]);
    command.args(["--run-context", "server", "--seconds", seconds, "--identity", identity]);
    for name in ["R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH", "R_ENGINE_HOST_CALL", "R_ENGINE_HOST_TOKEN"] {
        command.env_remove(name);
    }
    let done = command.output().unwrap();
    let summary: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap_or_else(|_| panic!("identity {identity}: {}", String::from_utf8_lossy(&done.stderr)));
    assert_eq!(done.status.code(), Some(0), "identity {identity}: {summary}");
    summary["output"].as_array().unwrap().iter().map(|entry| entry["message"].as_str().unwrap().to_string()).collect()
}

fn sorted(mut lines: Vec<String>) -> Vec<String> {
    lines.sort();
    lines
}

/// The counter tells whose copy each requirer got. At identity 2 the harness counts 1 then 2 on its own copy, while the game's
/// Script and the game's ModuleScript share the game's copy (1, then 2) and never see the harness's export; the Actor counts on
/// its VM's own (1). At identities 4 and 5 the harness runs in the Studio VM, as before: the game's Script and the Actor have
/// copies of their own, and the game's module, required by the harness, runs in the Studio VM with the harness's helper (2, then
/// the harness's 3). Before, at identity 2, the harness read 1, the game's Script 2, its module 3 and the harness 4, and the Script
/// held the harness's own export.
#[test]
fn the_harness_modules_are_its_own_and_the_games_get_copies() {
    for (form, harness) in [("plain", plain()), ("split", split())] {
        let root = scratch(form);
        place(&root, &harness);
        for identity in ["2", "4", "5"] {
            let lines = run(&root, identity);
            let (game_module, last) = if identity == "2" { ("game module 2", "harness 2") } else { ("game module 2", "harness 3") };
            let expected = sorted(
                ["harness 1", "game script 1", "game script has the harness export false", "actor 1", game_module, last].iter().map(|line| line.to_string()).collect(),
            );
            assert_eq!(sorted(lines.clone()), expected, "{form} at identity {identity}: {lines:?}");
            assert_eq!(lines.first().map(String::as_str), Some("harness 1"), "{form} at identity {identity}");
            assert_eq!(lines.last().map(String::as_str), Some(last), "{form} at identity {identity}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A dependency of the harness module yields while it loads, and a game Script, started meanwhile, requires the harness module:
/// it gets a copy of its own, loaded beside the harness's, not the harness's export once it has loaded (before, it waited for the
/// harness's load and got its value: measured on the binary before, `true`)
#[test]
fn a_game_script_that_requires_the_harness_while_it_loads_gets_its_own_copy() {
    let root = scratch("early");
    place(
        &root,
        "local Early = game:GetService('ServerStorage'):FindFirstChild('EarlyReader')
if Early then Early.Parent = game:GetService('ServerScriptService') end
require(game:GetService('ReplicatedStorage').Shared.Slow)
local Harness = {}
function Harness.Prepare(Context)
	local Waited = 0
	while shared.EarlyGot == nil and Waited < 30 do task.wait() Waited += 1 end
	print('the early copy is the harness export', rawequal(shared.EarlyGot, Harness), type(shared.EarlyGot))
end
function Harness.Run(Context) print('ran') end
return Harness
",
    );
    // (at identities 4 and 5 the harness's VM is the Studio VM, whose `shared` is its own: the matrix above covers them)
    assert_eq!(run(&root, "2"), ["the early copy is the harness export false table", "ran"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// A run of a place made of `files` (relative path, text) with harness `Guard.luau`, as `run` does, at `identity`
fn run_place(name: &str, files: &[(&str, &str)], identity: &str) -> Vec<String> {
    run_place_for(name, files, identity, "0.5")
}

fn run_place_for(name: &str, files: &[(&str, &str)], identity: &str, seconds: &str) -> Vec<String> {
    let root = scratch(name);
    write(
        &root,
        "default.project.json",
        r#"{"name":"Privacy","tree":{"$className":"DataModel",
            "ServerStorage":{"$className":"ServerStorage","$path":"server",
                "ActorBox":{"$className":"Actor","ActorReader":{"$path":"actor/ActorReader.server.luau"}}},
            "ReplicatedStorage":{"$className":"ReplicatedStorage","Shared":{"$path":"shared"}}}}"#,
    );
    write(&root, "actor/ActorReader.server.luau", "print('actor ran')");
    // (the folders the project maps, so it mounts without a warning when a case needs none of them)
    for folder in ["server", "shared"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    for (file, text) in files {
        write(&root, file, text);
    }
    let lines = run_for(&root, identity, seconds);
    let _ = std::fs::remove_dir_all(&root);
    lines
}

const COUNTER: &str = "local Count = 0 return { Next = function() Count += 1 return Count end }";

/// Whose a module is goes with the module, not with where it is: a helper the harness mounted stays the harness's when moved out
/// of its tree (the harness's next require of it reads its own copy, the game's Script, requiring it where it now is, its own), a
/// game module moved under the harness stays the game's (one copy for both), and a copy the harness clones of its helper is the
/// harness's wherever it puts it. Before, the parent chain decided: the moved helper's next require gave the harness a fresh copy
/// the game shared, and the game module under the harness got a copy of the harness's.
#[test]
fn a_modules_owner_goes_with_it_wherever_it_is_moved() {
    let lines = run_place(
        "provenance",
        &[
            ("Guard/Helper.luau", COUNTER),
            ("Guard/Template.luau", COUNTER),
            ("shared/Counter.luau", COUNTER),
            (
                "server/Reader.server.luau",
                "local Storage = game:GetService('ReplicatedStorage')
print('game moved helper', require(Storage:WaitForChild('MovedHelper')).Next())
print('game counter', require(Storage:WaitForChild('RInterfaceFixtures'):WaitForChild('Guard'):WaitForChild('Counter')).Next())
print('game copy', require(workspace:WaitForChild('CopiedTemplate')).Next())",
            ),
            (
                "Guard.luau",
                "return function(Context)
	local Storage = game:GetService('ReplicatedStorage')
	local Helper = script.Helper
	print('harness helper', require(Helper).Next())
	Helper.Name = 'MovedHelper'
	Helper.Parent = Storage
	print('harness moved helper', require(Helper).Next())
	local Counter = Storage.Shared.Counter
	Counter.Parent = script
	print('harness counter', require(Counter).Next())
	local Copy = script.Template:Clone()
	Copy.Name = 'CopiedTemplate'
	Copy.Parent = workspace
	print('harness copy', require(Copy).Next())
	game:GetService('ServerStorage').Reader.Parent = game:GetService('ServerScriptService')
	task.wait(0.1)
	print('harness copy again', require(Copy).Next())
end",
            ),
        ],
        "2",
    );
    let mut sorted = lines.clone();
    sorted.sort();
    let mut expected = vec![
        "harness helper 1", "harness moved helper 2", "harness counter 1", "harness copy 1", "game moved helper 1", "game counter 2", "game copy 1", "harness copy again 2",
    ];
    expected.sort();
    assert_eq!(sorted, expected, "{lines:?}");
}

/// What an environment's metatable says of its VM is believed only for a metatable the engine made for that VM: a game Script that
/// sets a function's environment to a table whose metatable names the Studio VM (`r-engine.vm`) requires the game's copies, not the
/// harness's (a play run at identity 4, with an Actor, so the cached path walks the stack too). Before, the forged name selected
/// the Studio VM's records and the harness's own values.
#[test]
fn a_forged_vm_name_in_an_environment_names_nothing() {
    let lines = run_place(
        "forged-vm",
        &[
            ("Guard/Helper.luau", COUNTER),
            ("shared/Counter.luau", COUNTER),
            (
                "server/Forger.server.luau",
                "local Storage = game:GetService('ReplicatedStorage')
local Forged = setmetatable({}, { __index = getfenv(), ['r-engine.vm'] = true })
local function Ask(Module) return require(Module).Next() end
setfenv(Ask, Forged)
print('forged helper', Ask(Storage:WaitForChild('RInterfaceFixtures'):WaitForChild('Guard'):WaitForChild('Helper')))
print('forged counter', Ask(Storage:WaitForChild('Shared'):WaitForChild('Counter')))",
            ),
            (
                "Guard.luau",
                "return function(Context)
	local Storage = game:GetService('ReplicatedStorage')
	print('harness helper', require(script.Helper).Next())
	print('harness counter', require(Storage.Shared.Counter).Next())
	game:GetService('ServerStorage').ActorBox.Parent = workspace
	game:GetService('ServerStorage').Forger.Parent = game:GetService('ServerScriptService')
	task.wait(0.1)
	print('harness helper again', require(script.Helper).Next())
	print('harness counter again', require(Storage.Shared.Counter).Next())
end",
            ),
        ],
        "4",
    );
    let mut sorted = lines.clone();
    sorted.sort();
    let mut expected = vec!["harness helper 1", "harness counter 1", "actor ran", "forged helper 1", "forged counter 1", "harness helper again 2", "harness counter again 2"];
    expected.sort();
    assert_eq!(sorted, expected, "{lines:?}");
}

/// The built-in require scheduled as it is (`task.spawn(require, Module)`, `task.defer(require, Module)`: no Luau function calls it)
/// requires in its thread's realm, the harness's: each of the harness's modules loads once, then the harness's own requires find it.
/// Before, the scheduled require took the game's realm and each module loaded twice.
#[test]
fn a_scheduled_require_keeps_the_realm_of_the_thread_that_scheduled_it() {
    let loads = "shared.Loads = (shared.Loads or 0) + 1 return {}";
    let lines = run_place(
        "scheduled-require",
        &[
            ("Guard/Spawned.luau", loads),
            ("Guard/Deferred.luau", loads),
            (
                "Guard.luau",
                "return function(Context)
	task.spawn(require, script.Spawned)
	task.defer(require, script.Deferred)
	task.wait()
	require(script.Spawned)
	require(script.Deferred)
	print('loads', shared.Loads)
end",
            ),
        ],
        "2",
    );
    assert_eq!(lines, ["loads 2"]);
}

/// A loopback run of the place `place` wrote (its harness `Guard.luau`), at `identity`: each output line as `<side> <message>`
fn run_loopback(root: &Path, identity: &str) -> Vec<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_r-engine"));
    command.args(["run", "--harness", &root.join("Guard.luau").to_string_lossy(), "--rojo", &root.join("default.project.json").to_string_lossy()]);
    command.args(["--run-context", "loopback", "--seconds", "0.5", "--identity", identity]);
    for name in ["R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH", "R_ENGINE_HOST_CALL", "R_ENGINE_HOST_TOKEN"] {
        command.env_remove(name);
    }
    let done = command.output().unwrap();
    let summary: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap_or_else(|_| panic!("identity {identity}: {}", String::from_utf8_lossy(&done.stderr)));
    assert_eq!(done.status.code(), Some(0), "identity {identity}: {summary}");
    summary["output"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| format!("{} {}", entry["side"].as_str().unwrap_or("?"), entry["message"].as_str().unwrap()))
        .collect()
}

/// What a side of a loopback harness does, in its entry (a side's function, or its { Prepare, Run }'s Run): two of its modules
/// scheduled as they are, then required, its helper, and on the server a request of its own, then the game's Script started,
/// which requires the helper, and the helper again
const SIDE_BODY: &str = "
	task.spawn(require, script.Spawned)
	task.defer(require, script.Deferred)
	task.wait()
	require(script.Spawned)
	require(script.Deferred)
	print(Name .. ' loads', shared.Loads)
	local Helper = require(script.Helper)
	print(Name .. ' helper', Helper.Next())
	if Name == 'server' then
		Context.OnRequest(function(Request) shared.HandlerThread = coroutine.running() end)
		game:GetService('DataStoreService'):GetDataStore('Store'):GetAsync('own')
		print('server own request on its own thread', shared.HandlerThread == coroutine.running())
		game:GetService('ServerStorage').Reader.Parent = game:GetService('ServerScriptService')
		task.wait(0.1)
		print(Name .. ' helper', Helper.Next())
	end";

/// The counter matrix in a loopback run, both sides' entries as functions and as { Prepare, Run }, at identities 2, 4 and 5: each
/// side's thread is the harness's whatever the shape its entry has (the runner takes the entry it selected: record/run.rs Adopt),
/// so the scheduled requires load each module once on each side, the server's own request runs its handler on its own thread, each
/// side's helper is its own and the game's Script gets a copy of its own. Before, a side's { Prepare, Run } left the harness's
/// thread the game's: four loads a side, and the own request's handler on another thread.
#[test]
fn a_loopback_harness_keeps_its_threads_and_modules_on_both_sides_whatever_its_entries_shape() {
    let side = |form: &str, name: &str| match form {
        "flat" => format!("Side('{name}')"),
        _ => format!("{{ Prepare = function(Context) end, Run = Side('{name}') }}"),
    };
    for form in ["flat", "split"] {
        let root = scratch(&format!("loopback-{form}"));
        let harness = format!(
            "local function Side(Name)\n\treturn function(Context){SIDE_BODY}\n\tend\nend\nreturn {{ Server = {}, Client = {} }}\n",
            side(form, "server"),
            side(form, "client")
        );
        place(&root, &harness);
        let loads = "shared.Loads = (shared.Loads or 0) + 1 return {}";
        write(&root, "Guard/Spawned.luau", loads);
        write(&root, "Guard/Deferred.luau", loads);
        for identity in ["2", "4", "5"] {
            let lines = sorted(run_loopback(&root, identity));
            let expected = sorted(
                [
                    "server server loads 2",
                    "client client loads 2",
                    "server server helper 1",
                    "client client helper 1",
                    "server server own request on its own thread true",
                    "server game script 1",
                    "server game script has the harness export false",
                    "server server helper 2",
                ]
                .iter()
                .map(|line| line.to_string())
                .collect(),
            );
            assert_eq!(lines, expected, "{form} at identity {identity}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// An Actor's scripts schedule the built-in require as it is (`task.spawn(require, A)`, `task.defer(require, B)`) for a module the
/// game's VM loaded already (A) and one nobody did (B): both load in the Actor's VM then, once each, as a function's require would
/// (the cached path and the uncached one read the realm by one rule: lua/builtins.rs push_requiring_env). Before, the cached path
/// took the game's VM for a require no Luau function made: A's preload returned the game's copy and A loaded at the direct require.
#[test]
fn an_actors_scheduled_require_loads_in_its_vm_whoever_loaded_the_module_first() {
    let loads = |name: &str| format!("shared.{name} = (shared.{name} or 0) + 1 return {{}}");
    let (a, b) = (loads("ALoads"), loads("BLoads"));
    let lines = run_place(
        "warm-actor",
        &[
            ("shared/A.luau", &a),
            ("shared/B.luau", &b),
            (
                "actor/ActorReader.server.luau",
                "local Shared = game:GetService('ReplicatedStorage'):WaitForChild('Shared')
task.spawn(require, Shared.A)
task.defer(require, Shared.B)
task.wait()
print('actor preloaded', shared.ALoads or 0, shared.BLoads or 0)
require(Shared.A)
require(Shared.B)
print('actor after', shared.ALoads or 0, shared.BLoads or 0)",
            ),
            (
                "Guard.luau",
                "return function(Context)
	require(game:GetService('ReplicatedStorage').Shared.A)
	print('game loads', shared.ALoads)
	game:GetService('ServerStorage').ActorBox.Parent = workspace
	task.wait(0.2)
end",
            ),
        ],
        "2",
    );
    assert_eq!(lines, ["game loads 1", "actor preloaded 1 1", "actor after 1 1"]);
}

/// A run's summary, as `run_for` runs it, with `extra` arguments
fn summary_with(root: &Path, identity: &str, seconds: &str, extra: &[&str]) -> serde_json::Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_r-engine"));
    command.args(["run", "--harness", &root.join("Guard.luau").to_string_lossy(), "--rojo", &root.join("default.project.json").to_string_lossy()]);
    command.args(["--run-context", "server", "--seconds", seconds, "--identity", identity]);
    command.args(extra);
    for name in ["R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH", "R_ENGINE_HOST_CALL", "R_ENGINE_HOST_TOKEN"] {
        command.env_remove(name);
    }
    let done = command.output().unwrap();
    let summary: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&done.stderr)));
    assert_eq!(done.status.code(), Some(0), "{summary}");
    summary
}

fn messages_of(summary: &serde_json::Value) -> Vec<String> {
    summary["output"].as_array().unwrap().iter().map(|entry| entry["message"].as_str().unwrap().to_string()).collect()
}

/// A requester resumed early, by a game script's task.spawn and coroutine.resume while its handler still decides, fails with the
/// handler's rejection, and its next wait lasts its time: no resumption meant for the request reaches it there.
#[test]
fn an_early_resumed_requester_gets_its_handlers_answer_and_no_later_wait_is_woken() {
    let root = scratch("early-wake");
    place(
        &root,
        "return function(Context)
	Context.OnRequest(function(Request)
		task.wait(0.3)
		return 'denied'
	end)
	local Storage, Service = game:GetService('ServerStorage'), game:GetService('ServerScriptService')
	Storage.Asker.Parent = Service
	Storage.Waker.Parent = Service
	task.wait(1.2)
end",
    );
    write(
        &root,
        "server/Asker.server.luau",
        "local Store = game:GetService('DataStoreService'):GetDataStore('Store')
shared.Requester = coroutine.running()
print('the request', pcall(Store.GetAsync, Store, 'slow'))
local Started = time()
task.wait(0.5)
print('the wait after it lasted its time', time() - Started >= 0.5)",
    );
    write(
        &root,
        "server/Waker.server.luau",
        "task.wait(0.1)
task.spawn(shared.Requester)
task.wait(0.05)
coroutine.resume(shared.Requester)",
    );
    let lines = messages_of(&summary_with(&root, "2", "1.5", &[]));
    assert!(lines.contains(&"the request false denied".to_string()), "{lines:?}");
    assert!(lines.contains(&"the wait after it lasted its time true".to_string()), "{lines:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A handler the harness itself resumes with coroutine.resume (not the scheduler) answers its request when it ends, once, at
/// identity 2 (the handler on the requesting thread) as at 4 (on a Studio VM thread of its own, server.luau R.AnswerIn): yielding
/// handlers, two of which return (nothing, and a failure) and two raise; at identity 4 one more waits in task.wait, which the resume
/// ends early (its timer, due later, finds the run over). (At identity 2 that one is the requesting thread's own task.wait, which a
/// resume does not end for the task library: the request's next wait refuses the thread.) Each requester goes on with its answer
/// once, and each raised error is in the Output once. Before, at identity 4 the end reached the request only through the
/// scheduler's own resumption, so none of these requests was answered (backlog ONREQUEST-STUDIO-NATIVE-RESUME).
#[test]
fn a_handler_ended_by_coroutine_resume_answers_its_request() {
    for identity in ["2", "4"] {
        let root = scratch(&format!("resumed-handler-{identity}"));
        place(
            &root,
            "return function(Context)
	local Handlers = {}
	Context.OnRequest(function(Request)
		table.insert(Handlers, coroutine.running())
		if Request.Key == 'early' then task.wait(0.3) else coroutine.yield() end
		if Request.Key == 'fails' then return 'denied' end
		if string.sub(Request.Key, 1, 6) == 'raises' then error('raised for ' .. Request.Key, 0) end
		return nil
	end)
	game:GetService('ServerStorage').Asker.Parent = game:GetService('ServerScriptService')
	task.wait(0.1)
	print('handlers waiting', #Handlers)
	for _, Handler in Handlers do
		coroutine.resume(Handler)
	end
	task.wait(0.4)
end",
        );
        let keys = if identity == "4" { "'fine', 'fails', 'raises one', 'raises two', 'early'" } else { "'fine', 'fails', 'raises one', 'raises two'" };
        write(
            &root,
            "server/Asker.server.luau",
            &format!(
                "local Store = game:GetService('DataStoreService'):GetDataStore('Store')
for _, Key in {{ {keys} }} do
	task.spawn(function()
		local Ok, Answer = pcall(Store.GetAsync, Store, Key)
		print('answered', Key, Ok, Answer)
	end)
end"
            ),
        );
        let summary = summary_with(&root, identity, "0.7", &[]);
        let lines = messages_of(&summary);
        let waiting = if identity == "4" { "handlers waiting 5" } else { "handlers waiting 4" };
        assert!(lines.contains(&waiting.to_string()), "identity {identity}: {lines:?}");
        let answers = ["answered fine true nil", "answered fails false denied", "answered raises one true nil", "answered raises two true nil", "answered early true nil"];
        for line in &answers[..if identity == "4" { 5 } else { 4 }] {
            assert_eq!(lines.iter().filter(|seen| seen == line).count(), 1, "identity {identity}, {line}: {lines:?}");
        }
        for key in ["raises one", "raises two"] {
            assert_eq!(lines.iter().filter(|line| line.contains(&format!("raised for {key}"))).count(), 1, "identity {identity}, {key}: {lines:?}");
        }
        assert_eq!(summary["errors"], 2, "identity {identity}: {summary}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The harness's export answers the runner's lookups through a metatable (`__index`), which schedules a require of the harness's
/// helper while the runner selects the entry: that require is the harness's, as the entry's own is, so the helper loads once, at
/// identity 2 as at 4. Before, the runner's thread was the game's until it adopted the selected entry: the scheduled require loaded
/// a game copy and the entry's a second.
#[test]
fn what_the_harnesss_export_runs_while_the_runner_selects_its_entry_is_the_harnesss() {
    for identity in ["2", "4"] {
        let lines = run_place(
            "selecting",
            &[
                ("Guard/Helper.luau", "shared.Loads = (shared.Loads or 0) + 1 return {}"),
                (
                    "Guard.luau",
                    "local Entries = {}
function Entries.Run(Context)
	task.wait()
	require(script.Helper)
	print('loads', shared.Loads)
end
return setmetatable({}, { __index = function(_, Key)
	task.spawn(require, script.Helper)
	return Entries[Key]
end })",
                ),
            ],
            identity,
        );
        assert_eq!(lines, ["loads 1"], "identity {identity}");
    }
}

/// A request handler a script timeout stops (after its first yield: the timeout's error is the handler's, which the request's xpcall
/// holds) is reported once, and its request goes on.
#[test]
fn a_handler_a_script_timeout_stops_is_reported_once_and_its_request_goes_on() {
    let root = scratch("handler-timeout");
    place(
        &root,
        "return function(Context)
	Context.OnRequest(function(Request)
		task.wait(0.05)
		while true do end
	end)
	game:GetService('ServerStorage').Asker.Parent = game:GetService('ServerScriptService')
	task.wait(0.5)
end",
    );
    write(
        &root,
        "server/Asker.server.luau",
        "local Store = game:GetService('DataStoreService'):GetDataStore('Store')
print('the request went on', pcall(Store.GetAsync, Store, 'spin'))",
    );
    let summary = summary_with(&root, "2", "0.8", &["--script-timeout", "0.1"]);
    let lines = messages_of(&summary);
    assert!(lines.contains(&"the request went on true nil".to_string()), "{lines:?}");
    assert_eq!(lines.iter().filter(|line| line.contains("exhausted allowed execution time")).count(), 1, "{lines:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A handler replaced and then cleared (Context.OnRequest(nil)) after it ran keeps nothing it captured alive, and its invocation
/// still under way when it was replaced finishes with its own answer.
#[test]
fn a_cleared_handler_keeps_nothing_it_captured() {
    let root = scratch("cleared-handler");
    place(
        &root,
        "return function(Context)
	local Take = Context.Census()
	local Weak = setmetatable({}, { __mode = 'v' })
	do
		local Captured = {}
		Weak[1] = Captured
		Context.OnRequest(function(Request)
			local _ = Captured
			if Request.Key == 'slow' then
				task.wait(0.2)
				return 'old answer'
			end
			return nil
		end)
	end
	game:GetService('ServerStorage').Asker.Parent = game:GetService('ServerScriptService')
	task.wait(0.1)
	Context.OnRequest(function() return nil end)
	Context.OnRequest(nil)
	task.wait(0.3)
	Take(true)
	Take(true)
	print('the cleared handler state is gone', Weak[1] == nil)
end",
    );
    write(
        &root,
        "server/Asker.server.luau",
        "local Store = game:GetService('DataStoreService'):GetDataStore('Store')
task.spawn(function() print('slow', pcall(Store.GetAsync, Store, 'slow')) end)
print('quick', pcall(Store.GetAsync, Store, 'quick'))",
    );
    let lines = messages_of(&summary_with(&root, "2", "0.6", &[]));
    for line in ["quick true nil", "slow false old answer", "the cleared handler state is gone true"] {
        assert!(lines.contains(&line.to_string()), "{line}: {lines:?}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A handler that stops another, unrelated Script and then answers answers its request: whether it answers at once, after a timer or
/// after the harness's coroutine.resume, its requester gets the rejection, exactly once, and goes on (one continuation, its next wait
/// its own).
#[test]
fn a_handler_that_stops_an_unrelated_script_still_answers_its_request() {
    let root = scratch("unrelated-stop");
    place(
        &root,
        "return function(Context)
	local Storage, Service = game:GetService('ServerStorage'), game:GetService('ServerScriptService')
	Context.OnRequest(function(Request)
		if Request.Key == 'immediate' then
			Service.UnrelatedA:Destroy()
		elseif Request.Key == 'timer' then
			task.wait(0.05)
			Service.UnrelatedB:Destroy()
		else
			shared.Resumed = coroutine.running()
			coroutine.yield()
			Service.UnrelatedC:Destroy()
		end
		return 'denied'
	end)
	for _, Name in { 'UnrelatedA', 'UnrelatedB', 'UnrelatedC' } do
		Storage[Name].Parent = Service
	end
	task.wait(0.05)
	Storage.Asker.Parent = Service
	task.wait(0.1)
	coroutine.resume(shared.Resumed)
	task.wait(0.6)
end",
    );
    for name in ["UnrelatedA", "UnrelatedB", "UnrelatedC"] {
        write(&root, &format!("server/{name}.server.luau"), "while true do task.wait(0.05) end");
    }
    write(
        &root,
        "server/Asker.server.luau",
        "local Store = game:GetService('DataStoreService'):GetDataStore('Store')
for _, Key in { 'immediate', 'timer', 'resumed' } do
	task.spawn(function()
		print('answered', Key, pcall(Store.GetAsync, Store, Key))
		local Started = time()
		task.wait(0.3)
		print('went on', Key, time() - Started >= 0.3)
	end)
end",
    );
    let lines = messages_of(&summary_with(&root, "2", "1", &[]));
    for key in ["immediate", "timer", "resumed"] {
        let answered = lines.iter().filter(|line| line.starts_with(&format!("answered {key} "))).collect::<Vec<_>>();
        assert_eq!(answered, [&format!("answered {key} false denied")], "{key}: {lines:?}");
        let went_on = lines.iter().filter(|line| line.starts_with(&format!("went on {key} "))).collect::<Vec<_>>();
        assert_eq!(went_on, [&format!("went on {key} true")], "{key}: {lines:?}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A rejection is the handler's string as it is, its bytes whatever they are: a SetAsync the handler rejects with `string.char(0xE9)`
/// or with the bytes FF 00 61 fails with exactly those bytes and writes nothing (the key stays unset), whether the handler answers at
/// once, after a timer or after the harness's coroutine.resume, at identities 2 and 4 (where the handler runs on a thread of the
/// Studio VM, server.luau R.AnswerIn).
#[test]
fn a_rejection_is_its_strings_own_bytes() {
    for identity in ["2", "4"] {
        let ways = ["immediate", "timer", "resumed"].as_slice();
        let asked = ways.iter().map(|way| format!("'{way}'")).collect::<Vec<_>>().join(", ");
        let lines = run_place(
            "rejection-bytes",
            &[
                (
                    "server/Asker.server.luau",
                    "local Store = game:GetService('DataStoreService'):GetDataStore('Store')
for _, Kind in { 'e9', 'ff' } do
	local Bytes = if Kind == 'e9' then string.char(0xE9) else string.char(0xFF, 0, 0x61)
	for _, Way in { WAYS } do
		task.spawn(function()
			local Key = Kind .. ' ' .. Way
			local Ok, Failure = pcall(Store.SetAsync, Store, Key, 1)
			print(Key, 'rejected with its bytes', Ok == false and Failure == Bytes, 'unset', Store:GetAsync(Key) == nil)
		end)
	end
end"
                    .replace("WAYS", &asked)
                    .as_str(),
                ),
                (
                    "Guard.luau",
                    "return function(Context)
	local Waiting = {}
	Context.OnRequest(function(Request)
		if Request.Method ~= 'SetAsync' then
			return nil
		end
		if string.find(Request.Key, 'timer') then
			task.wait(0.05)
		elseif string.find(Request.Key, 'resumed') then
			table.insert(Waiting, coroutine.running())
			coroutine.yield()
		end
		return if string.find(Request.Key, 'e9') then string.char(0xE9) else string.char(0xFF, 0, 0x61)
	end)
	game:GetService('ServerStorage').Asker.Parent = game:GetService('ServerScriptService')
	task.wait(0.15)
	for _, Thread in Waiting do
		coroutine.resume(Thread)
	end
	task.wait(0.2)
end",
                ),
            ],
            identity,
        );
        for kind in ["e9", "ff"] {
            for way in ways {
                let line = format!("{kind} {way} rejected with its bytes true unset true");
                assert!(lines.contains(&line), "identity {identity}, {line}: {lines:?}");
            }
        }
    }
}

/// A request handler that yields on the game's requesting thread keeps its environment the harness's: game code that holds that
/// thread finds the handler on its stack (`debug.info(thread, level, "f")`), but getfenv of it answers the caller's own environment
/// and setfenv of it raises, so a game function cannot take the harness's environment to require the harness's helper as the
/// harness: the game's copy of the counter and the harness's stay apart (game 1; harness 1, then 2). Before, getfenv gave the
/// handler's environment, a game function given it required the harness's live helper (game 2) and the harness's next count was 3.
#[test]
fn a_yielding_handlers_environment_stays_the_harnesss() {
    let root = scratch("yielding-env");
    write(
        &root,
        "default.project.json",
        r#"{"name":"Privacy","tree":{"$className":"DataModel","ServerStorage":{"$className":"ServerStorage","$path":"server"}}}"#,
    );
    write(&root, "Guard/Helper.luau", COUNTER);
    write(
        &root,
        "Guard.luau",
        "return function(Context)
	local Helper = require(script.Helper)
	print('harness', Helper.Next())
	Context.OnRequest(function(Request)
		task.wait(0.2)
		return nil
	end)
	game:GetService('ServerStorage').Thief.Parent = game:GetService('ServerScriptService')
	task.wait(0.5)
	print('harness', Helper.Next())
end",
    );
    write(
        &root,
        "server/Thief.server.luau",
        "local Store = game:GetService('DataStoreService'):GetDataStore('Store')
local Helper = game:GetService('ReplicatedStorage').RInterfaceFixtures.Guard.Helper
local Asker = coroutine.create(function() Store:GetAsync('k') end)
coroutine.resume(Asker)
local Handler
for Level = 0, 30 do
	local Source, Function = debug.info(Asker, Level, 'sf')
	if Function == nil then break end
	if string.find(Source, 'Guard', 1, true) then Handler = Function end
end
print('handler found', Handler ~= nil)
local Ok, Env = pcall(getfenv, Handler)
print('getfenv of the handler', Ok, Ok and (rawequal(Env, getfenv(1)) and 'own' or rawget(Env, 'script')) or Env)
print('setfenv of the handler', (pcall(setfenv, Handler, {})))
local Took = function() return require(Helper) end
if type(Env) == 'table' then setfenv(Took, Env) end
print('game', Took().Next())",
    );
    let lines = run_for(&root, "2", "1");
    for line in ["harness 1", "handler found true", "getfenv of the handler true own", "setfenv of the handler false", "game 1", "harness 2"].map(String::from) {
        assert!(lines.contains(&line), "{line}: {lines:?}");
    }
    assert!(!lines.iter().any(|line| line == "harness 3" || line == "game 2"), "{lines:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// At identity 2 game code never obtains nor sets the harness's environment, wherever it runs: on the harness's thread, which a game
/// function the harness calls directly runs on (getfenv of a stack level that is the harness's, of level 0, of a C function: the
/// caller's own environment instead; in a coroutine made of getfenv there, with no caller: an error; setfenv(0): an error; a chunk it
/// loadstrings: loaded in its caller's environment), and in a game Script (getfenv of a harness function handed to it: its own
/// instead; setfenv of it, of a function or of its thread to the harness's environment, handed to it too: an error; a debug printer's
/// `pcall(setfenv, f, getfenv(f))` on it: false). Its own environments stay its own to read and set, and the harness's are the
/// harness's to read and set. Before, each case reached or changed the harness's environment.
#[test]
fn game_code_cannot_reach_the_harnesss_environment() {
    let root = scratch("reach-env");
    write(
        &root,
        "default.project.json",
        r#"{"name":"Privacy","tree":{"$className":"DataModel",
            "ServerScriptService":{"$className":"ServerScriptService","$properties":{"LoadStringEnabled":true}},
            "ServerStorage":{"$className":"ServerStorage","$path":"server"},
            "ReplicatedStorage":{"$className":"ReplicatedStorage","Shared":{"$path":"shared"}}}}"#,
    );
    write(
        &root,
        "shared/Probe.luau",
        "local Probe = {}
function Probe.Case(Name, F, ...)
	local Ok, Value = pcall(F, ...)
	local Result
	if Ok and type(Value) == 'table' and rawget(Value, 'HarnessSecret') ~= nil then
		Result = 'reached'
	elseif Ok and rawequal(Value, getfenv(1)) then
		Result = 'own'
	elseif not Ok and string.find(tostring(Value), \"cannot reach the harness's environment\", 1, true) then
		Result = 'refused'
	elseif Ok then
		Result = 'ok'
	else
		Result = 'error ' .. tostring(Value)
	end
	print(Name, Result)
	return Result
end
function Probe.Direct()
	local Reached, Own = 0, 0
	for Level = 1, 12 do
		local Ok, Value = pcall(function() return getfenv(Level) end)
		if Ok and type(Value) == 'table' and rawget(Value, 'HarnessSecret') ~= nil then Reached += 1 end
		if Ok and rawequal(Value, getfenv(1)) then Own += 1 end
	end
	print('direct levels reached', Reached, 'own', Own > 1)
	Probe.Case('direct getfenv 0', getfenv, 0)
	Probe.Case('direct getfenv of a C function', getfenv, print)
	Probe.Case('direct coroutine getfenv 0', coroutine.wrap(getfenv), 0)
	Probe.Case('direct loadstring', function() return loadstring('return getfenv(1)')() end)
	Probe.Case('direct own', function() return getfenv(1) end)
	Probe.Case('direct setfenv 0', setfenv, 0, {})
end
return Probe",
    );
    write(
        &root,
        "server/Prober.server.luau",
        "local Case = require(game:GetService('ReplicatedStorage').Shared.Probe).Case
Case('script getfenv of a harness function', getfenv, shared.HarnessFunction)
Case('script setfenv of a harness function', setfenv, shared.HarnessFunction, {})
Case('script setfenv to the harness environment', setfenv, function() end, shared.HarnessEnv)
Case('script getfenv own', getfenv, 1)
Case('script setfenv own', setfenv, function() end, {})
print('script debug printer', (pcall(setfenv, shared.HarnessFunction, getfenv(shared.HarnessFunction))))
Case('script setfenv 0 to the harness environment', setfenv, 0, shared.HarnessEnv)",
    );
    write(
        &root,
        "Guard.luau",
        "return function(Context)
	HarnessSecret = 'secret'
	local function Own() return HarnessSecret end
	shared.HarnessFunction = Own
	shared.HarnessEnv = getfenv(1)
	print('harness reads its own', getfenv(Own).HarnessSecret, getfenv(0).HarnessSecret, getfenv().HarnessSecret)
	setfenv(Own, { HarnessSecret = 'swapped' })
	print('harness sets its own', Own())
	setfenv(Own, getfenv(1))
	require(game:GetService('ReplicatedStorage').Shared.Probe).Direct()
	game:GetService('ServerStorage').Prober.Parent = game:GetService('ServerScriptService')
	task.wait(0.2)
	print('harness after', Own(), getfenv(Own) == getfenv(1))
end",
    );
    let lines = run_for(&root, "2", "0.5");
    for line in [
        "harness reads its own secret secret secret",
        "harness sets its own swapped",
        "direct levels reached 0 own true",
        "direct getfenv 0 own",
        "direct getfenv of a C function own",
        "direct coroutine getfenv 0 refused",
        "direct loadstring own",
        "direct own own",
        "direct setfenv 0 refused",
        "script getfenv of a harness function own",
        "script setfenv of a harness function refused",
        "script setfenv to the harness environment refused",
        "script getfenv own ok",
        "script setfenv own ok",
        "script debug printer false",
        "script setfenv 0 to the harness environment refused",
        "harness after secret true",
    ] {
        assert!(lines.contains(&line.to_string()), "{line}: {lines:?}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// getfenv and setfenv of one's own are as they were, at every identity and in an Actor: the harness (in the game's VM at
/// identity 2, the Studio VM at 4 and 5), a game Script and an Actor's Script each read their environment through a function,
/// level 1, level 0 and no argument, set a function's to a table and back.
#[test]
fn getfenv_and_setfenv_of_ones_own_are_unchanged_at_every_identity_and_in_an_actor() {
    let own = |who: &str| {
        format!(
            "Mark = '{who}'
local function Own() return Mark end
print('{who}', getfenv(Own).Mark, getfenv(1).Mark, getfenv(0).Mark, getfenv().Mark)
setfenv(Own, {{ Mark = 'swapped' }})
print('{who} swapped', Own())
setfenv(Own, getfenv(1))
print('{who} back', Own())"
        )
    };
    for identity in ["2", "4", "5"] {
        let harness = format!(
            "return function(Context)\n{}\ngame:GetService('ServerStorage').Own.Parent = game:GetService('ServerScriptService')\ngame:GetService('ServerStorage').ActorBox.Parent = workspace\ntask.wait(0.2)\nend",
            own("harness")
        );
        let lines = sorted(run_place(
            "own-env",
            &[("Guard.luau", harness.as_str()), ("server/Own.server.luau", own("game").as_str()), ("actor/ActorReader.server.luau", own("actor").as_str())],
            identity,
        ));
        let mut expected = Vec::new();
        for who in ["harness", "game", "actor"] {
            expected.push(format!("{who} {who} {who} {who} {who}"));
            expected.push(format!("{who} swapped swapped"));
            expected.push(format!("{who} back {who}"));
        }
        assert_eq!(lines, sorted(expected), "identity {identity}");
    }
}

/// getfenv's and setfenv's argument errors, and a target the VM refuses (a C function), are the VM's own, the check of the
/// harness's environments inside them (patches/luau/34-fenv-guard.patch) never reached: each case, 200 times, through `pcall(f, ...)`
/// and through a script function that calls it (the message then positioned at its line), charges the work counters exactly what
/// main charges, and raises main's message. The numbers are main's (1cee0eef), measured with R_ENGINE_WORK_COUNTERS=1: re-measure them
/// on main if main changes how the VM's library functions are charged. Before, a wrapper raised the argument errors from an engine
/// function's frame, whose work is not charged: `getfenv(-1)` 200 times charged no string or allocation bytes (main: 24,400 and 86).
#[test]
fn getfenv_and_setfenv_errors_charge_what_mains_do() {
    let root = scratch("fenv-errors");
    write(&root, "default.project.json", r#"{"name":"Counters","tree":{"$className":"DataModel","ServerStorage":{"$className":"ServerStorage","$path":"server"}}}"#);
    write(&root, "server/Counters.server.luau", "local W = os.workcounters
local Keys = { 'ccalls', 'newstrings', 'strbytes', 'allocbytes', 'objects', 'libobjects', 'concatitems', 'formats', 'coldcfuncs' }
local function F() return 1 end
local T = {}
local Cases = {
	{ 'getfenv(-1)', getfenv, -1 },
	{ 'getfenv(50)', getfenv, 50 },
	{ \"getfenv('x')\", getfenv, 'x' },
	{ 'setfenv(print, {})', setfenv, print, T },
	{ 'setfenv(1.5, {})', setfenv, 1.5, T },
	{ 'setfenv(f, 1)', setfenv, F, 1 },
	{ \"setfenv('x', {})\", setfenv, 'x', T },
	{ 'setfenv(99, {})', setfenv, 99, T },
}
local Out = table.create(32)
for _, Case in Cases do
	for _, Direct in { false, true } do
		local Fn, A, B = Case[2], Case[3], Case[4]
		local Call = function() return Fn(A, B) end
		local Before = W()
		for _ = 1, 200 do
			if Direct then pcall(Call) else pcall(Fn, A, B) end
		end
		local After = W()
		local Parts = table.create(#Keys)
		for _, Key in Keys do table.insert(Parts, Key .. '=' .. ((After[Key] or 0) - (Before[Key] or 0))) end
		local _, Message = pcall(if Direct then Call else function() return Fn(A, B) end)
		table.insert(Out, Case[1] .. (if Direct then ' direct ' else ' pcall ') .. table.concat(Parts, ' ') .. ' ' .. (if type(Message) == 'string' then Message else typeof(Message)))
	end
end
for _, Line in Out do print(Line) end");
    write(&root, "Guard.luau", "return function(Context)
	game:GetService('ServerStorage').Counters.Parent = game:GetService('ServerScriptService')
	task.wait(0.1)
end");
    let mut command = Command::new(env!("CARGO_BIN_EXE_r-engine"));
    command.args(["run", "--harness", &root.join("Guard.luau").to_string_lossy(), "--rojo", &root.join("default.project.json").to_string_lossy()]);
    command.args(["--run-context", "server", "--seconds", "0.2"]);
    for name in ["R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH", "R_ENGINE_HOST_CALL", "R_ENGINE_HOST_TOKEN"] {
        command.env_remove(name);
    }
    command.env("R_ENGINE_WORK_COUNTERS", "1");
    let done = command.output().unwrap();
    let summary: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&done.stderr)));
    assert_eq!(done.status.code(), Some(0), "{summary}");
    let lines = messages_of(&summary);
    let expected = [
        "getfenv(-1) pcall ccalls=401 newstrings=38 strbytes=24400 allocbytes=86 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:27: invalid argument #1 to 'getfenv' (level must be non-negative)",
        "getfenv(-1) direct ccalls=401 newstrings=2 strbytes=37600 allocbytes=177 objects=0 libobjects=2 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:19: invalid argument #1 to 'getfenv' (level must be non-negative)",
        "getfenv(50) pcall ccalls=401 newstrings=1 strbytes=19200 allocbytes=73 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:27: invalid argument #1 to 'getfenv' (invalid level)",
        "getfenv(50) direct ccalls=401 newstrings=1 strbytes=32400 allocbytes=106 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:19: invalid argument #1 to 'getfenv' (invalid level)",
        "getfenv('x') pcall ccalls=401 newstrings=1 strbytes=24800 allocbytes=87 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:27: invalid argument #1 to 'getfenv' (number expected, got string)",
        "getfenv('x') direct ccalls=401 newstrings=1 strbytes=38000 allocbytes=120 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:19: invalid argument #1 to 'getfenv' (number expected, got string)",
        "setfenv(print, {}) pcall ccalls=401 newstrings=1 strbytes=20400 allocbytes=76 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:27: 'setfenv' cannot change environment of given object",
        "setfenv(print, {}) direct ccalls=401 newstrings=1 strbytes=33600 allocbytes=109 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:19: 'setfenv' cannot change environment of given object",
        "setfenv(1.5, {}) pcall ccalls=401 newstrings=0 strbytes=20400 allocbytes=0 objects=0 libobjects=0 concatitems=0 formats=0 coldcfuncs=0 function",
        "setfenv(1.5, {}) direct ccalls=401 newstrings=0 strbytes=0 allocbytes=0 objects=0 libobjects=0 concatitems=0 formats=0 coldcfuncs=0 function",
        "setfenv(f, 1) pcall ccalls=401 newstrings=1 strbytes=24400 allocbytes=86 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:27: invalid argument #2 to 'setfenv' (table expected, got number)",
        "setfenv(f, 1) direct ccalls=401 newstrings=1 strbytes=37600 allocbytes=119 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:19: invalid argument #2 to 'setfenv' (table expected, got number)",
        "setfenv('x', {}) pcall ccalls=401 newstrings=1 strbytes=24800 allocbytes=87 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:27: invalid argument #1 to 'setfenv' (number expected, got string)",
        "setfenv('x', {}) direct ccalls=401 newstrings=1 strbytes=38000 allocbytes=120 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:19: invalid argument #1 to 'setfenv' (number expected, got string)",
        "setfenv(99, {}) pcall ccalls=401 newstrings=1 strbytes=19200 allocbytes=73 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:27: invalid argument #1 to 'setfenv' (invalid level)",
        "setfenv(99, {}) direct ccalls=401 newstrings=1 strbytes=32400 allocbytes=106 objects=0 libobjects=1 concatitems=0 formats=0 coldcfuncs=0 ServerScriptService.Counters:19: invalid argument #1 to 'setfenv' (invalid level)",
    ];
    assert_eq!(lines, expected);
    let _ = std::fs::remove_dir_all(&root);
}
