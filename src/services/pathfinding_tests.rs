//! PathfindingService and its Paths (pathfinding.rs): what CreatePath answers and refuses, that every computation ends in NoPath,
//! reported once, and when and where in the frame it answers. Measured rules: tools/parity/probes/pathfinding.luau,
//! pathfinding_compute.luau.

use std::rc::Rc;

use mlua::prelude::*;

use crate::{
    Engine, Options, RunContext,
    lua::{self as engine_lua, globals::CallOutcome},
    scheduler,
};

fn play() -> Options {
    Options { mode: "play".into(), ..Options::default() }
}

fn server() -> Options {
    Options { mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }
}

/// Runs `source` as a script for `seconds` of game time, to its end: the output lines ("kind: message") and what the run used that
/// is not emulated ("member count"). A script error fails the test.
#[inline(never)]
fn run(options: Options, source: &str, seconds: f64) -> (Vec<String>, Vec<String>) {
    let engine = Engine::new(options).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("test script failed: {message}");
    }
    let now = engine.state.borrow().sched.now;
    scheduler::run_until(&lua, &engine, now + seconds).unwrap();
    if let Err(message) = call.finish(&lua, &engine) {
        panic!("test script failed: {message}");
    }
    outcome(&engine)
}

fn outcome(engine: &Rc<Engine>) -> (Vec<String>, Vec<String>) {
    let state = engine.state.borrow();
    let lines = state.output.entries.iter().map(|e| format!("{}: {}", e.kind, e.message)).collect();
    let missing = state.output.unemulated().into_iter().map(|used| format!("{} {}", used.member, used.count)).collect();
    (lines, missing)
}

/// The test script ran to its end ("done" printed last), with no error on the way
#[track_caller]
fn done(lines: &[String]) {
    assert_eq!(lines.last().map(String::as_str), Some("print: done"), "{lines:?}");
    assert!(!lines.iter().any(|line| line.starts_with("error")), "{lines:?}");
}

/// CreatePath makes a Path on a client and on a server, its members those of a path not computed; its argument is cast as a client
/// casts it, the known entries in their own order; making one reports nothing.
#[test]
fn create_path_answers_a_path_and_checks_its_argument() {
    for options in [play(), server()] {
        let (lines, missing) = run(
            options,
            r##"
            local PS = game:GetService("PathfindingService")
            local p = PS:CreatePath({ AgentRadius = 2, AgentHeight = "5", AgentCanJump = "True", Costs = { Water = 20, Grass = true }, PathSettings = { SupportPartialPath = 1 }, Other = print })
            assert(p.ClassName == "Path" and p.Name == "Instance" and p.Parent == nil and p ~= PS:CreatePath())
            assert(p.Status == Enum.PathStatus.NoPath and p.status == p.Status)
            assert(#p:GetWaypoints() == 0 and p:GetWaypoints() ~= p:GetWaypoints() and #p:GetPointCoordinates() == 0)
            assert(p:CheckOcclusionAsync(1) == -1 and p:CheckOcclusionAsync(" -5 ") == -1 and p:CheckOcclusionAsync(true) == -1)
            local Calls = 0
            p.Blocked:Connect(function() Calls += 1 end)
            local function Fails(Want, F, ...)
                local Ok, Why = pcall(F, ...)
                assert(not Ok and Why == Want, `{Ok} {Why} (wanted {Want})`)
            end
            Fails("Argument 1 missing or nil", p.CheckOcclusionAsync, p)
            for _, Text in { "x", "", "1.5", "5a", "+5", "99999999999" } do
                Fails("Unable to cast string to int", p.CheckOcclusionAsync, p, Text)
            end
            Fails("Unable to assign property Status. Property is read only", function() p.Status = Enum.PathStatus.Success end)
            Fails('Unable to create an Instance of type "Path"', Instance.new, "Path")
            Fails('Unable to create an Instance of type "Path"', Instance.fromExisting, p)
            Fails("ResetPropertyToDefault() cannot be used on Path instances", p.ResetPropertyToDefault, p, "Status")
            Fails("Invalid argument to ResetPropertyToDefault(): Class Path has no property named `Nope`", p.ResetPropertyToDefault, p, "Nope")
            -- nothing copies one
            assert(p:Clone() == nil)
            local Folder = Instance.new("Folder")
            p.Parent = Folder
            Instance.new("Part").Parent = Folder
            local Copy = Folder:Clone()
            assert(#Copy:GetChildren() == 1 and Copy:FindFirstChildOfClass("Part"))

            local function Create(Want, Parameters)
                Fails(Want, PS.CreatePath, PS, Parameters)
            end
            Create("Unable to cast string to Dictionary", "a")
            Create("Unable to cast double to Dictionary", 1)
            Create("Unable to cast Instance to Dictionary", workspace)
            Create("Unable to cast Array to Dictionary", { 1 })
            Create("Invalid table key type used", { [true] = 1 })
            Create("Invalid table key type used", { Other = { [true] = 1 }, AgentRadius = "x" })
            local Cyclic = {}
            Cyclic.a = Cyclic
            Create("tables cannot be cyclic", { Other = Cyclic })
            local Deep = {}
            for _ = 1, 150 do Deep = { a = Deep } end
            Create("Max lua stack size reached", Deep)
            Create("Unable to cast string to float", { AgentRadius = "x" })
            Create("Unable to cast Array to float", { AgentHeight = {} })
            Create("Unable to cast Dictionary to float", { WaypointSpacing = { W = 1 } })
            Create("Unable to cast null to float", { AgentRadius = coroutine.running() })
            Create("Unable to cast string to bool", { AgentCanJump = "1" })
            Create("Unable to cast Function to bool", { AgentCanClimb = print })
            Create("Unable to cast Array to Dictionary", { Costs = { 1 } })
            Create("Unable to cast bool to Dictionary", { PathSettings = true })
            Create("Unable to cast string to bool", { PathSettings = { SupportPartialPath = "x" } })
            Create("The cost for A should be a number.", { Costs = { B = "5", A = "5", C = 1 } })
            Create("The cost for <token> (Enum.Material.Grass) should be a number.", { Costs = { [Enum.Material.Grass] = "5" } })
            -- which of two is refused: the bools, PathSettings, the radius, the height, the costs, the spacing
            Create("Unable to cast Vector3 to bool", { AgentCanJump = Vector3.one, AgentCanClimb = {} })
            Create("Unable to cast Vector3 to bool", { AgentCanClimb = Vector3.one, PathSettings = 5 })
            Create("Unable to cast double to Dictionary", { PathSettings = 5, AgentRadius = "x" })
            Create("Unable to cast Vector3 to float", { AgentRadius = Vector3.one, AgentHeight = {} })
            Create("Unable to cast Vector3 to float", { AgentHeight = Vector3.one, Costs = 5 })
            Create("The cost for W should be a number.", { Costs = { W = "x" }, WaypointSpacing = {} })
            for _, Text in { "5a", " 5", "0x10", ".5", "1e", "-inf", "nanx", "5\0" } do
                PS:CreatePath({ AgentRadius = Text })
            end
            PS:CreatePath(setmetatable({}, { __index = function() return "x" end }))
            PS:CreatePath(nil, 5)
            assert(Calls == 0)
            -- the deprecated cutoff keeps nothing
            PS.EmptyCutoff = 5
            assert(PS.EmptyCutoff == 0)
            print("done")
            "##,
            0.1,
        );
        done(&lines);
        assert_eq!(missing, Vec::<String>::new());
    }
}

/// ComputeAsync and the service's calls check their arguments at once, yield, and leave NoPath with no waypoints and no change
/// signal; each member reports itself once, however often it is called.
#[test]
fn a_computation_ends_in_no_path_and_reports_itself() {
    for options in [play(), server()] {
        let (lines, missing) = run(
            options,
            r##"
            local PS = game:GetService("PathfindingService")
            local o, f = Vector3.zero, Vector3.new(20, 0, 0)
            local p = PS:CreatePath()
            local function Fails(Want, F, ...)
                local Ok, Why = pcall(F, ...)
                assert(not Ok and Why == Want, `{Ok} {Why} (wanted {Want})`)
            end
            for _, F in { function(...) p:ComputeAsync(...) end, function(...) PS:FindPathAsync(...) end } do
                Fails("Argument 2 missing or nil", F)
                Fails("Argument 2 missing or nil", F, "x")
                Fails("Argument 1 missing or nil", F, nil, f)
                Fails("Unable to cast Array to Vector3", F, "x", {})
                Fails("Unable to cast CoordinateFrame to Vector3", F, CFrame.identity, f)
                Fails("Unable to cast Rect2D to Vector3", F, Rect.new(0, 0, 0, 0), f)
                Fails("Unable to cast string to Vector3", F, "5000, 0", f)
                Fails("PathfindingService: path request is too long.", F, "5000; 0; 0", o)
                Fails("PathfindingService: path request is too long.", F, o, Vector3.new(2000, 2000, 1000.5))
            end
            Fails("Argument 3 missing or nil", PS.ComputeRawPathAsync, PS, "x", {})
            Fails("Unable to cast string to float", PS.ComputeSmoothPathAsync, PS, "x", {}, "x")
            Fails("PathfindingService: path request is too long.", PS.ComputeRawPathAsync, PS, o, Vector3.new(0, 3000.5, 0), "5a")
            local Line
            table.sort({ 2, 1 }, function(A, B)
                if not Line then
                    Line = select(2, pcall(p.ComputeAsync, p, o, f))
                    Fails("PathfindingService: path request is too long.", p.ComputeAsync, p, o, Vector3.new(0, -math.huge, 0))
                end
                return A < B
            end)
            assert(Line == "thread is not yieldable", Line)

            local Changes = 0
            p.Changed:Connect(function() Changes += 1 end)
            for _ = 1, 3 do
                assert(select("#", p:ComputeAsync(o, Vector3.new(2000, 2000, 1000))) == 0)
                assert(p.Status == Enum.PathStatus.NoPath and #p:GetWaypoints() == 0 and p:CheckOcclusionAsync(1) == -1)
            end
            p:ComputeAsync(Vector3.new(0 / 0, 0, 0), f)
            for _, Member in { "FindPathAsync", "ComputeRawPathAsync", "ComputeSmoothPathAsync" } do
                local Found = PS[Member](PS, o, f, 100)
                assert(Found.ClassName == "Path" and Found ~= p and Found.Status == Enum.PathStatus.NoPath and #Found:GetWaypoints() == 0)
            end
            -- destroyed before and while it computes, and cancelled
            local Gone = PS:CreatePath()
            Gone:Destroy()
            Gone:ComputeAsync(o, f)
            task.defer(p.Destroy, p)
            p:ComputeAsync(o, f)
            local Cancelled = task.spawn(function()
                p:ComputeAsync(o, f)
                error("a cancelled thread ran")
            end)
            task.cancel(Cancelled)
            task.wait(0.3)
            assert(coroutine.status(Cancelled) == "dead" and Changes <= 1)
            print("done")
            "##,
            3.0,
        );
        done(&lines);
        assert_eq!(
            lines[..lines.len() - 1],
            [
                "missing: Path.ComputeAsync is not emulated",
                "missing: PathfindingService.FindPathAsync is not emulated",
                "missing: PathfindingService.ComputeRawPathAsync is not emulated",
                "missing: PathfindingService.ComputeSmoothPathAsync is not emulated",
            ]
        );
        assert_eq!(
            missing,
            ["Path.ComputeAsync 7", "PathfindingService.FindPathAsync 1", "PathfindingService.ComputeRawPathAsync 1", "PathfindingService.ComputeSmoothPathAsync 1"]
        );
    }
}

/// A computation answers at a step of a 10 Hz job: 6 frames a call in a row, 2 to 7 frames for a call made at Heartbeat and 1 to 6 for
/// one made at wait()'s resumptions; a step answers its calls in the order they were made, before the frame's wait() resumptions.
#[test]
fn computations_answer_at_the_steps_of_a_ten_hertz_job() {
    for options in [play(), server()] {
        let (lines, _) = run(
            options,
            r##"
            local RunService = game:GetService("RunService")
            local PS = game:GetService("PathfindingService")
            local o, f = Vector3.zero, Vector3.new(20, 0, 0)
            local p = PS:CreatePath()
            local Frame = 0
            RunService.PreAnimation:Connect(function() Frame += 1 end)
            local function Took()
                local From = Frame
                p:ComputeAsync(o, f)
                return Frame - From
            end
            -- (PreAnimation follows a frame's start: a call made at one counts its own frame)
            p:ComputeAsync(o, f)
            for _ = 1, 4 do
                local Frames = Took()
                assert(Frames == 6, Frames)
            end
            local function Range(Wait)
                local Least, Most = math.huge, 0
                for Index = 1, 12 do
                    for _ = 1, Index % 7 do task.wait() end
                    Wait()
                    local Frames = Took()
                    Least, Most = math.min(Least, Frames), math.max(Most, Frames)
                end
                return `{Least} {Most}`
            end
            -- (a call made after PreAnimation does not count its own frame: 2 to 7 frames on are 1 to 6 of these)
            local Beat, Wait = Range(function() RunService.Heartbeat:Wait() end), Range(wait)
            assert(Beat == "1 6", Beat)
            assert(Wait == "1 6", Wait)

            -- (a wait() thread resumes every other frame: of three rounds started a frame apart, some answer in one of its frames)
            local Order = {}
            local Beats
            local Alive = true
            local WithWait = 0
            task.spawn(function() while Alive do wait() table.insert(Order, "wait") end end)
            RunService.PreAnimation:Connect(function() table.insert(Order, "|") end)
            RunService.Heartbeat:Connect(function() Beats = time() end)
            for Round = 1, 3 do
                for _ = 1, Round do RunService.Heartbeat:Wait() end
                table.clear(Order)
                for _, Name in { "a", "b", "c" } do
                    task.spawn(function()
                        if Name == "b" then PS:FindPathAsync(o, f) else p:ComputeAsync(o, f) end
                        assert(time() == Beats, "time() is the last frame's")
                        table.insert(Order, Name)
                        task.defer(table.insert, Order, "deferred " .. Name)
                    end)
                end
                task.wait(0.3)
                local Text = table.concat(Order, " ")
                local Frame = string.match(Text, "| ([^|]*a b c[^|]*)|")
                assert(Frame == "a b c deferred a deferred b deferred c " or Frame == "a b c wait deferred a deferred b deferred c ", Text)
                if string.find(Frame, "wait") then WithWait += 1 end
            end
            Alive = false
            assert(WithWait > 0)
            print("done")
            "##,
            14.0,
        );
        done(&lines);
    }
}

/// Edit mode's scripts (a plugin's) get the same answers, and the call resumes there too.
#[test]
fn an_edit_run_answers_too() {
    let (lines, missing) = run(
        Options::default(),
        r##"
        local p = game:GetService("PathfindingService"):CreatePath()
        p:ComputeAsync(Vector3.zero, Vector3.one)
        assert(p.Status == Enum.PathStatus.NoPath and #p:GetWaypoints() == 0)
        print("done")
        "##,
        0.5,
    );
    done(&lines);
    assert_eq!(missing, ["Path.ComputeAsync 1"]);
}
