//! ContextActionService (context_actions.rs): the device side, which the parity probes cannot reach (a client's own input: the handlers
//! an input runs, in which order, what sinks it), the script side in short (tools/parity/probes/context_actions.luau has it whole), and
//! a host's touch buttons.

use std::{cell::RefCell, rc::Rc};

use mlua::prelude::*;
use rbx_dom_weak::types as dom;

use super::context_actions::{self, TouchButtons};
use crate::{
    Engine, InstanceId, Options, RunContext,
    lua::{self as engine_lua, globals::CallOutcome},
    scheduler,
    value::Value,
};

fn client() -> Options {
    Options { mode: "play".into(), ..Options::default() }
}

fn touch() -> Options {
    let mut options = client();
    options.profile = crate::client_profile::ClientProfile::parse(r#"{"device":{"kind":"touch"}}"#).expect("profile");
    options
}

struct Run {
    lua: Lua,
    engine: Rc<Engine>,
}

impl Run {
    fn new(options: Options) -> Run {
        let engine = Engine::new(options).expect("engine");
        let lua = Lua::new();
        engine_lua::start(&lua, &engine).expect("start");
        // (a play run's game script, which a test's Luau is, may not write or read Source: __setSource and __readSource do)
        engine_lua::instance::install_test_source_access(&lua, &engine);
        Run { lua, engine }
    }

    /// Runs `source` as a script, to its end within `seconds`. `E(...)` logs a line.
    fn script(&self, source: &str, seconds: f64) {
        self.script_with(source, seconds, None);
    }

    /// [`Run::script`] with a host function as the global `name`
    fn script_with(&self, source: &str, seconds: f64, global: Option<(&str, LuaFunction)>) {
        let script = {
            let mut state = self.engine.state.borrow_mut();
            let class = self.engine.reflection.class_id("ModuleScript").unwrap();
            crate::instance::create_named(&mut state, &self.engine.reflection, class, "Test")
        };
        let env = engine_lua::modules::environment(&self.lua, &self.engine, script).expect("environment");
        if let Some((name, function)) = global {
            env.raw_set(name, function).expect("global");
        }
        let source = format!("local CAS = game:GetService('ContextActionService') local Sink, Pass = Enum.ContextActionResult.Sink, Enum.ContextActionResult.Pass local function H(Tag, Result) return function(_, State) print(Tag .. ':' .. State.Name) return Result end end {source}");
        let function = self.lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
        let call = engine_lua::globals::call(&self.lua, &self.engine, function, LuaMultiValue::new()).expect("call");
        if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
            panic!("test script failed: {message}");
        }
        let now = self.engine.state.borrow().sched.now;
        scheduler::run_until(&self.lua, &self.engine, now + seconds).unwrap();
        if let Err(message) = call.finish(&self.lua, &self.engine) {
            panic!("test script failed: {message}");
        }
    }

    /// An InputObject of a device
    fn input(&self, kind: &str, key: &str, state: &str) -> InstanceId {
        let reflection = &self.engine.reflection;
        let mut dom = self.engine.state.borrow_mut();
        let id = crate::instance::create_named(&mut dom, reflection, reflection.class_id("InputObject").unwrap(), "InputObject");
        for (name, of, item) in [("UserInputType", "UserInputType", kind), ("KeyCode", "KeyCode", key), ("UserInputState", "UserInputState", state)] {
            let item = reflection.enum_item(of, item).unwrap_or_else(|| panic!("{of}.{item}"));
            crate::instance::raw_set_silent(&mut dom, reflection, id, reflection.name_id(name).unwrap(), Value::EnumItem(item));
        }
        id
    }

    /// What an input ran and whether it was sunk, as "tag:State tag:State = sunk"
    fn deliver(&self, kind: &str, key: &str, state: &str) -> String {
        self.take();
        let input = self.input(kind, key, state);
        let sunk = context_actions::deliver(&self.lua, &self.engine, input).expect("deliver");
        format!("{}{}", self.take().iter().map(|line| format!("{} ", line.trim_start_matches("print: "))).collect::<String>(), if sunk { "sunk" } else { "passed" })
    }

    fn key(&self, key: &str) -> [String; 2] {
        ["Begin", "End"].map(|state| self.deliver("Keyboard", key, state))
    }

    /// The output so far, taken
    fn take(&self) -> Vec<String> {
        let mut state = self.engine.state.borrow_mut();
        std::mem::take(&mut state.output.entries).iter().map(|e| format!("{}: {}", e.kind, e.message.lines().next().unwrap_or_default())).collect()
    }
}

/// The handlers of a key run from the top until one sinks it: only Pass, as the first value, passes it on (measured: keys.luau of the
/// kit, a 0.747 and a 0.748 client)
#[test]
fn a_key_runs_its_handlers_until_one_sinks_it() {
    let run = Run::new(client());
    assert_eq!(run.key("K"), ["passed", "passed"]);
    run.script("CAS:BindAction('low', H('low', Pass), false, Enum.KeyCode.K) CAS:BindAction('mid', H('mid', Pass), false, Enum.KeyCode.K) CAS:BindActionAtPriority('top', H('top', Pass), false, 3000, Enum.KeyCode.K) CAS:BindActionAtPriority('bottom', H('bottom', Pass), false, 1, Enum.KeyCode.K) CAS:BindAction('other', H('other', Sink), false, Enum.KeyCode.J)", 0.1);
    assert_eq!(run.key("K"), ["top:Begin mid:Begin low:Begin bottom:Begin passed", "top:End mid:End low:End bottom:End passed"]);
    run.script("CAS:BindAction('mid', H('mid', Sink), false, Enum.KeyCode.K)", 0.1);
    assert_eq!(run.deliver("Keyboard", "K", "Begin"), "top:Begin mid:Begin sunk");
    for (result, passes) in [("Sink", false), ("nil", false), ("true", false), ("false", false), ("0", false), ("1", false), ("'Pass'", false), ("Pass.Value", false), ("Enum.KeyCode.K", false), ("{}", false), ("Pass, Sink", true), ("Sink, Pass", false), ("Pass", true)] {
        run.script(&format!("CAS:UnbindAllActions() CAS:BindAction('low', H('low', Sink), false, Enum.KeyCode.K) CAS:BindAction('top', function() return {result} end, false, Enum.KeyCode.K)"), 0.1);
        assert_eq!(run.deliver("Keyboard", "K", "Begin"), if passes { "low:Begin sunk" } else { "sunk" }, "{result}");
    }
}

/// A handler that yields, errors, is no function or a C function that returns nothing sinks its input; its error is logged twice
#[test]
fn a_yield_an_error_and_no_function_sink() {
    let run = Run::new(client());
    let top = |body: &str| run.script(&format!("CAS:UnbindAllActions() CAS:BindAction('low', H('low', Sink), false, Enum.KeyCode.K) CAS:BindAction('top', {body}, false, Enum.KeyCode.K)"), 0.1);
    top("function() task.wait() return Pass end");
    assert_eq!(run.deliver("Keyboard", "K", "Begin"), "sunk");
    top("newproxy(true)");
    assert_eq!(run.deliver("Keyboard", "K", "Begin"), "sunk");
    top("function() error('boom') end");
    run.take();
    let input = run.input("Keyboard", "K", "Begin");
    assert!(context_actions::deliver(&run.lua, &run.engine, input).unwrap());
    let lines: Vec<String> = run.take().into_iter().filter(|line| line.starts_with("error")).collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].ends_with("boom"), "{lines:?}");
    assert!(lines[1].starts_with("error: ContextActionService: Unexpected error while invoking callback: ") && lines[1].ends_with("boom"), "{lines:?}");
}

/// Begin and End each start at the top: an End goes to a binding that never had the Begin, and what was unbound gets none
#[test]
fn each_state_walks_the_bindings_of_its_time() {
    let run = Run::new(client());
    run.script("CAS:BindAction('low', H('low', Pass), false, Enum.KeyCode.K) CAS:BindAction('top', H('top', Sink), false, Enum.KeyCode.K)", 0.1);
    assert_eq!(run.deliver("Keyboard", "K", "Begin"), "top:Begin sunk");
    run.take();
    run.script("CAS:UnbindAction('top')", 0.1);
    assert_eq!(run.take(), ["print: top:Cancel"]);
    assert_eq!(run.deliver("Keyboard", "K", "End"), "low:End passed");
    run.deliver("Keyboard", "K", "Begin");
    run.script("CAS:BindAction('over', H('over', Sink), false, Enum.KeyCode.K)", 0.1);
    assert_eq!(run.take(), ["print: low:Cancel"]);
    assert_eq!(run.deliver("Keyboard", "K", "End"), "over:End sunk");
    run.deliver("Keyboard", "K", "Begin");
    run.script("CAS:UnbindAllActions()", 0.1);
    assert!(run.take().is_empty());
    assert_eq!(run.deliver("Keyboard", "K", "End"), "passed");
}

/// What a handler binds or unbinds changes nothing for the input it runs for
#[test]
fn an_input_runs_the_handlers_bound_when_it_came() {
    let run = Run::new(client());
    let case = |body: &str| {
        run.script(&format!("CAS:UnbindAllActions() CAS:BindAction('low', H('low', Pass), false, Enum.KeyCode.K) CAS:BindAction('mid', H('mid', Pass), false, Enum.KeyCode.K) CAS:BindAction('top', function(_, State) print('top:' .. State.Name) if State == Enum.UserInputState.Begin then {body} end return Pass end, false, Enum.KeyCode.K)"), 0.1);
        run.key("K")
    };
    assert_eq!(case("CAS:UnbindAction('mid')"), ["top:Begin mid:Cancel mid:Begin low:Begin passed", "top:End low:End passed"]);
    assert_eq!(case("CAS:UnbindAllActions()"), ["top:Begin mid:Begin low:Begin passed", "passed"]);
    assert_eq!(case("CAS:BindActionAtPriority('new', H('new', Pass), false, 1, Enum.KeyCode.K)"), ["top:Begin top:Cancel mid:Begin low:Begin passed", "top:End mid:End low:End new:End passed"]);
    assert_eq!(case("CAS:BindAction('low', H('low again', Pass), false, Enum.KeyCode.K)"), ["top:Begin top:Cancel low:Cancel mid:Begin low:Begin passed", "low again:End top:End mid:End passed"]);
}

/// Which inputs a binding takes: its type, its key, a player action's keys, the one byte of a string; once for each input
#[test]
fn a_binding_takes_its_types_keys_and_strings() {
    let run = Run::new(client());
    let bound = |inputs: &str| run.script(&format!("CAS:UnbindAllActions() CAS:BindAction('A', H('A', Sink), false, {inputs})"), 0.1);
    let taken = |kind: &str, key: &str| run.deliver(kind, key, "Begin") == "A:Begin sunk";
    bound("Enum.UserInputType.Keyboard");
    assert!(taken("Keyboard", "K") && taken("Keyboard", "J") && !taken("Gamepad1", "ButtonA") && !taken("MouseButton1", "None"));
    bound("Enum.KeyCode.K, Enum.UserInputType.Keyboard, Enum.KeyCode.K");
    assert!(taken("Keyboard", "K"));
    bound("Enum.KeyCode.ButtonA");
    assert!(taken("Gamepad1", "ButtonA") && taken("Gamepad2", "ButtonA") && !taken("Gamepad1", "ButtonB"));
    bound("Enum.UserInputType.Gamepad1");
    assert!(taken("Gamepad1", "Thumbstick1") && !taken("Gamepad2", "ButtonA"));
    bound("Enum.UserInputType.MouseButton1, Enum.UserInputType.MouseWheel, Enum.UserInputType.Touch");
    assert!(taken("MouseButton1", "None") && taken("MouseWheel", "None") && taken("Touch", "None") && !taken("MouseButton2", "None") && !taken("MouseMovement", "None"));
    bound("Enum.KeyCode.MouseLeftButton, Enum.KeyCode.MouseWheel, Enum.KeyCode.None, Enum.UserInputType.None");
    assert!(!taken("MouseButton1", "None") && !taken("MouseWheel", "None") && !taken("Keyboard", "K"));
    bound("Enum.PlayerActions.CharacterForward");
    assert!(taken("Keyboard", "W") && taken("Keyboard", "Up") && !taken("Keyboard", "S") && !taken("Gamepad1", "ButtonA"));
    bound("Enum.PlayerActions.CharacterJump");
    assert!(taken("Keyboard", "Space"));
    bound("'k'");
    assert!(taken("Keyboard", "K") && !taken("Keyboard", "J"));
    bound("'K', 'kk', 'F1', ''");
    assert!(!taken("Keyboard", "K") && !taken("Keyboard", "F1"));
    bound("'\\r', '0', ' '");
    assert!(taken("Keyboard", "Return") && taken("Keyboard", "Zero") && taken("Keyboard", "Space") && !taken("Keyboard", "KeypadZero"));
}

/// The handler's arguments, its thread, and the order of what it fires and defers
#[test]
fn a_handler_gets_the_input_and_runs_on_a_thread_of_its_own() {
    let run = Run::new(client());
    run.script(
        r##"
        local Event = Instance.new("BindableEvent")
        Event.Event:Connect(function() print("event") end)
        local Main = coroutine.running()
        CAS:BindAction("A", function(...)
            local Name, State, Input = ...
            print(select("#", ...), Name, State, Input.ClassName, Input.KeyCode.Name, Input.Parent, coroutine.running() ~= Main, coroutine.isyieldable(), debug.info(2, "l"))
            Event:Fire()
            task.defer(print, "deferred")
            task.spawn(print, "spawned")
            return Sink
        end, false, Enum.KeyCode.K)
        "##,
        0.1,
    );
    run.take();
    let input = run.input("Keyboard", "K", "Begin");
    assert!(context_actions::deliver(&run.lua, &run.engine, input).unwrap());
    assert_eq!(run.take(), ["print: 3 A Enum.UserInputState.Begin InputObject K nil true true", "print: spawned"]);
    scheduler::flush_deferred(&run.lua, &run.engine).unwrap();
    assert_eq!(run.take(), ["print: event", "print: deferred"]);
}

/// The deferred work a host queued for an input (its GUI objects' events) runs before the handlers that take it (a key's
/// LastInputTypeChanged too when the host queued it before, where a client fires it after them: `context_actions::deliver`); an input no
/// binding takes leaves the queue to the host (measured: U01's kit, a mouse over a plain Frame, and r-engine issue 74's order.luau, two 0.747 sessions each)
#[test]
fn the_queued_work_of_an_input_runs_before_its_handlers() {
    let run = Run::new(client());
    run.script(
        r#"
        local Event = Instance.new("BindableEvent")
        Event.Name = "GuiEvent"
        Event.Event:Connect(function() print("gui event") end)
        Event.Parent = workspace
        CAS:BindAction("A", H("A", Sink), false, Enum.KeyCode.K)
        "#,
        0.1,
    );
    let queue = || {
        let reflection = &run.engine.reflection;
        let mut state = run.engine.state.borrow_mut();
        let event = state.dom.find_child(run.engine.world().workspace, b"GuiEvent").expect("event");
        crate::instance::fire_event(&mut state, event, reflection.name_id("Event").unwrap(), Vec::new());
    };
    run.take();
    queue();
    assert_eq!(run.deliver("Keyboard", "K", "Begin"), "gui event A:Begin sunk");
    queue();
    assert_eq!(run.deliver("Keyboard", "J", "Begin"), "passed");
    scheduler::flush_deferred(&run.lua, &run.engine).unwrap();
    assert_eq!(run.take(), ["print: gui event"]);
}

/// A binding of a script that was destroyed stays bound, calls nothing and sinks its input
#[test]
fn a_destroyed_scripts_handler_is_not_called_and_sinks() {
    let run = Run::new(client());
    run.script(
        r#"
        local PG = game:GetService("Players").LocalPlayer.PlayerGui
        CAS:BindAction("low", H("low", Pass), false, Enum.KeyCode.K)
        local S = Instance.new("LocalScript")
        S.Name = "Binder"
        __setSource(S, [[
            game:GetService("ContextActionService"):BindAction("A", function(_, State)
                print("A:" .. State.Name, script.Name)
                return Enum.ContextActionResult.Pass
            end, false, Enum.KeyCode.K)
        ]])
        S.Parent = PG
        task.wait(0.1)
        _G.Binder = S
        "#,
        0.3,
    );
    assert_eq!(run.deliver("Keyboard", "K", "Begin"), "A:Begin Binder low:Begin passed");
    run.script("_G.Binder:Destroy() task.wait(0.1) print(next(CAS:GetBoundActionInfo('A')) ~= nil)", 0.3);
    assert_eq!(run.take(), ["print: true"]);
    assert_eq!(run.deliver("Keyboard", "K", "Begin"), "sunk");
    run.script("CAS:UnbindAction('A')", 0.1);
    assert!(run.take().is_empty());
    assert_eq!(run.deliver("Keyboard", "K", "Begin"), "low:Begin passed");
}

/// The script side in short: the order, the Cancels, the errors
#[test]
fn binds_and_unbinds_cancel_and_order_as_a_client() {
    let run = Run::new(client());
    run.script(
        r#"
        local K = Enum.KeyCode.F1
        local function Order()
            local Parts = {}
            for Name, Info in CAS:GetAllBoundActionInfo() do
                Parts[Info.stackOrder] = `{Name}@{Info.priorityLevel}`
            end
            print(table.concat(Parts, " "))
        end
        CAS:BindAction("A", H("A"), false, K)
        CAS:BindAction("B", H("B"), false, K)
        CAS:BindActionAtPriority("C", H("C"), false, 1, K)
        Order()
        CAS:BindAction("A", H("A2"), false, K)
        Order()
        CAS:UnbindAction("A")
        print(pcall(CAS.BindAction, CAS, "D", H("D"), false, K, 5))
        print(pcall(CAS.BindAction, CAS, "", H("D"), false, K))
        print(pcall(CAS.BindActionToInputTypes, CAS, "D", 5, false, K))
        CAS:UnbindAllActions()
        Order()
        CAS:SetTitle("A", "x")
        print(CAS:GetButton("A"))
        "#,
        0.1,
    );
    assert_eq!(
        run.take(),
        [
            "print: A:Cancel",
            "print: B:Cancel",
            "print: C@1 A@2000 B@2000",
            "print: B:Cancel",
            "print: A:Cancel",
            "print: C@1 B@2000 A@2000",
            "print: A2:Cancel",
            "print: B:Cancel",
            "print: false ContextActionService:BindAction called with an invalid hotkey (should be either Enum.KeyCode, Enum.UserInputType or string)",
            "print: false ContextActionService:BindAction called with an empty actionName",
            "print: false Unable to cast double to Function",
            "print: ",
            "warn: ContextActionService could not find the function passed in, doing nothing.",
            "warn: ContextActionService could not find the function passed in, doing nothing.",
            "print: nil",
        ]
    );
    let missing: Vec<String> = run.engine.state.borrow().output.unemulated().into_iter().map(|used| used.member).collect();
    assert!(missing.is_empty(), "{missing:?}");
}

/// A selection's start (a host's `selection_started`) cancels the top binding of each navigation key, in a client's order, as a bind
/// of the keys would: a binding of several gets a Cancel for each, so does one of their UserInputType or PlayerActions item, and what
/// a handler binds or unbinds meanwhile counts; inside a script's call they come before it returns (measured in Roblox 0.747
/// clients, two sessions alike: U-CAS-NAV-CANCEL's nav4 and nav5, U01's stack3)
#[test]
fn a_selections_start_cancels_the_navigation_keys_top_bindings() {
    let run = Run::new(client());
    let started = || {
        run.take();
        context_actions::selection_started(&run.lua, &run.engine).unwrap();
        run.take().iter().map(|line| line.trim_start_matches("print: ").to_string()).collect::<Vec<_>>().join(" ")
    };
    let bound = |source: &str| {
        run.script(&format!("CAS:UnbindAllActions() {source}"), 0.1);
        run.take();
    };
    assert_eq!(started(), "");
    // every KeyCode bound alone (nav5's I): the navigation's keys, in its order
    bound("for _, Code in Enum.KeyCode:GetEnumItems() do CAS:BindAction(Code.Name, H(Code.Name), false, Code) end");
    let all = "ButtonA:Cancel Thumbstick1:Cancel Left:Cancel ButtonLeft:Cancel DPadUp:Cancel DPadDown:Cancel DPadLeft:Cancel Right:Cancel D:Cancel DPadRight:Cancel Up:Cancel A:Cancel W:Cancel S:Cancel ButtonUp:Cancel ButtonDown:Cancel ButtonRight:Cancel ButtonCenter:Cancel";
    assert_eq!(started(), all);
    assert_eq!(started(), all, "each start cancels");
    // the top binding of each key only (nav4's C)
    bound(
        "CAS:BindActionAtPriority('lowLeft', H('lowLeft'), false, 1000, Enum.KeyCode.Left) CAS:BindActionAtPriority('highLeft', H('highLeft'), false, 3000, Enum.KeyCode.Left) \
         CAS:BindActionAtPriority('highRight', H('highRight'), false, 3000, Enum.KeyCode.Right) CAS:BindActionAtPriority('lowRight', H('lowRight'), false, 1000, Enum.KeyCode.Right) \
         CAS:BindAction('up1', H('up1'), false, Enum.KeyCode.Up) CAS:BindAction('up2', H('up2'), false, Enum.KeyCode.Up)",
    );
    assert_eq!(started(), "highLeft:Cancel highRight:Cancel up2:Cancel");
    // a binding of several keys, of a UserInputType, of a PlayerActions item; strings cover nothing (nav4's D, nav5's J)
    let cancels = |input: &str| {
        bound(&format!("CAS:BindAction('T', H('T'), false, {input})"));
        started().matches("T:Cancel").count()
    };
    for (input, count) in [
        ("Enum.KeyCode.W, Enum.KeyCode.A, Enum.KeyCode.S, Enum.KeyCode.D", 4),
        ("Enum.KeyCode.Down", 0),
        ("Enum.KeyCode.ButtonBack", 0),
        ("Enum.UserInputType.Keyboard", 7),
        ("Enum.UserInputType.Gamepad1", 11),
        ("Enum.UserInputType.Gamepad8", 11),
        ("Enum.UserInputType.MouseButton1", 0),
        ("Enum.UserInputType.Touch", 0),
        ("Enum.PlayerActions.CharacterForward", 2),
        ("Enum.PlayerActions.CharacterBackward", 1),
        ("Enum.PlayerActions.CharacterRight", 1),
        ("Enum.PlayerActions.CharacterJump", 0),
        ("'w', 'a', ' '", 0),
    ] {
        assert_eq!(cancels(input), count, "{input}");
    }
    // a Cancel's handler unbinds a later key's binding and binds another over a later one (nav4's E)
    bound(
        "for _, Name in { 'ButtonA', 'Thumbstick1', 'Left', 'DPadUp', 'DPadDown', 'DPadLeft', 'Right', 'D', 'DPadRight', 'Up', 'A', 'W', 'S' } do CAS:BindAction(Name, H(Name), false, Enum.KeyCode[Name]) end \
         CAS:BindAction('Left', function(_, State) print('Left:' .. State.Name) CAS:UnbindAction('Right') CAS:BindAction('newUp', H('newUp'), false, Enum.KeyCode.Up) print('done') end, false, Enum.KeyCode.Left)",
    );
    assert_eq!(
        started(),
        "ButtonA:Cancel Thumbstick1:Cancel Left:Cancel Right:Cancel Up:Cancel done DPadUp:Cancel DPadDown:Cancel DPadLeft:Cancel D:Cancel DPadRight:Cancel newUp:Cancel A:Cancel W:Cancel S:Cancel"
    );
    // inside a script's call (a write of SelectedObject), before it returns
    bound("CAS:BindAction('Left', H('Left'), false, Enum.KeyCode.Left)");
    let engine = run.engine.clone();
    let start = run.lua.create_function(move |lua, ()| context_actions::selection_started(lua, &engine)).unwrap();
    run.script_with("print('before') Started() print('after')", 0.1, Some(("Started", start)));
    assert_eq!(run.take(), ["print: before", "print: Left:Cancel", "print: after"]);
}

/// A server refuses the binding methods, after their casts
#[test]
fn a_server_binds_nothing() {
    let run = Run::new(Options { mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() });
    run.script("print(pcall(CAS.BindAction, CAS, 'A', H('A'), false, 5)) print(pcall(CAS.BindAction, CAS, 'A', 5, false)) print(next(CAS:GetAllBoundActionInfo()))", 0.1);
    assert_eq!(run.take(), ["print: false ContextActionService:BindAction can only be called from a local script", "print: false Unable to cast double to Function", "print: nil"]);
}

impl Run {
    /// [`Run::deliver`] with the deferred work run after it: the tool events the input fired
    fn click(&self, kind: &str, key: &str, state: &str) -> String {
        self.take();
        let input = self.input(kind, key, state);
        let sunk = context_actions::deliver(&self.lua, &self.engine, input).expect("deliver");
        scheduler::flush_deferred(&self.lua, &self.engine).unwrap();
        format!("{}{}", self.take().iter().map(|line| format!("{} ", line.trim_start_matches("print: "))).collect::<String>(), if sunk { "sunk" } else { "passed" })
    }

    /// How many MouseButton1 presses BindActivate's keys make of an input ([`context_actions::activations`])
    fn activations(&self, kind: &str, key: &str, state: &str) -> usize {
        let input = self.input(kind, key, state);
        context_actions::activations(&self.engine, input)
    }
}

/// The local player's character with a Tool A that prints its Activated and Deactivated; `_G.Tool(name)` makes another
const TOOL_CHARACTER: &str = r#"
    local Player = game:GetService("Players").LocalPlayer
    local C = Instance.new("Model") C.Name = "C"
    Instance.new("Humanoid").Parent = C
    C.Parent = workspace
    Player.Character = C
    function _G.Tool(Name)
        local T = Instance.new("Tool") T.Name = Name T.RequiresHandle = false
        T.Activated:Connect(function() print(Name .. ".Activated") end)
        T.Deactivated:Connect(function() print(Name .. ".Deactivated") end)
        _G[Name] = T
        return T
    end
    _G.C = C
    _G.Tool("A").Parent = C
"#;

/// MouseButton1 activates the local player's tool after the bindings, when none sank it (measured, E10: parity-backlog/probe/
/// e10-activate tools.luau and r-engine issue 74's activate.luau, 0.747 clients, every take alike): Activated on its Begin (none for a
/// ManualActivationOnly tool), Deactivated on its End whatever the Begin did, nothing for a disabled or unequipped tool. The tool is
/// the last that came into the character; any tool leaving it and any Character written (nil aside) leave none.
#[test]
fn mouse_button1_activates_the_local_players_tool() {
    let run = Run::new(client());
    run.script(TOOL_CHARACTER, 0.1);
    run.take();
    let mouse = || ["Begin", "End"].map(|state| run.click("MouseButton1", "None", state));
    assert_eq!(mouse(), ["A.Activated passed", "A.Deactivated passed"]);
    assert_eq!(run.click("MouseButton2", "None", "Begin"), "passed");
    assert_eq!(run.click("Keyboard", "F", "Begin"), "passed");
    // (a binding's handlers come first: one that sinks it keeps it from the tool, Begin and End alike)
    run.script("CAS:BindAction('P', H('P', Pass), false, Enum.UserInputType.MouseButton1)", 0.1);
    assert_eq!(mouse(), ["P:Begin A.Activated passed", "P:End A.Deactivated passed"]);
    run.script("CAS:BindAction('S', function(_, State) print('S:' .. State.Name) return if State == Enum.UserInputState.End then Sink else Pass end, false, Enum.UserInputType.MouseButton1)", 0.1);
    assert_eq!(mouse(), ["S:Begin P:Begin A.Activated passed", "S:End sunk"]);
    run.script("CAS:UnbindAllActions()", 0.1);
    assert_eq!(mouse(), ["A.Activated passed", "A.Deactivated passed"], "UnbindAllActions leaves MouseButton1's");
    run.script("_G.A.ManualActivationOnly = true", 0.1);
    assert_eq!(mouse(), ["passed", "A.Deactivated passed"]);
    run.script("_G.A.ManualActivationOnly = false _G.A.Enabled = false", 0.1);
    assert_eq!(mouse(), ["passed", "passed"]);
    run.script("_G.A.Enabled = true", 0.1);
    // (a second tool is the one; once a tool left, none, until one comes)
    run.script("_G.Tool('B').Parent = _G.C", 0.1);
    assert_eq!(mouse(), ["B.Activated passed", "B.Deactivated passed"]);
    run.script("_G.B.Parent = nil", 0.1);
    assert_eq!(mouse(), ["passed", "passed"]);
    run.script("_G.A.Parent = nil _G.A.Parent = _G.C", 0.1);
    assert_eq!(mouse(), ["A.Activated passed", "A.Deactivated passed"]);
    // (an End after the tool came, its Begin before)
    run.script("_G.A.Parent = nil", 0.1);
    assert_eq!(run.click("MouseButton1", "None", "Begin"), "passed");
    run.script("_G.A.Parent = _G.C", 0.1);
    assert_eq!(run.click("MouseButton1", "None", "End"), "A.Deactivated passed");
    // (out of the Workspace with its character the tool is unequipped; back, it is the one again)
    run.script("_G.C.Parent = nil", 0.1);
    assert_eq!(mouse(), ["passed", "passed"]);
    run.script("_G.C.Parent = workspace", 0.1);
    assert_eq!(mouse(), ["A.Activated passed", "A.Deactivated passed"]);
    // (Character written nil keeps it; written a model, the same one too, leaves none)
    run.script("game:GetService('Players').LocalPlayer.Character = nil", 0.1);
    assert_eq!(mouse(), ["A.Activated passed", "A.Deactivated passed"]);
    run.script("game:GetService('Players').LocalPlayer.Character = _G.C", 0.1);
    assert_eq!(mouse(), ["passed", "passed"]);
    // (a tool that needs a handle and has none is not held: it comes, and activates nothing)
    run.script("local T = _G.Tool('H') T.RequiresHandle = true T.Parent = _G.C", 0.1);
    assert_eq!(mouse(), ["passed", "passed"]);
}

/// BindActivate keeps a list of keys for each UserInputType: a bind takes the list's last key out and adds its own, an unbind takes
/// the last out whichever key it names, UnbindAllActions empties them all; each key of the input's type that is its KeyCode is one
/// MouseButton1 press for the host to make (measured, E10: parity-backlog/probe/e10-activate bind.luau and pad.luau, 0.747 clients)
#[test]
fn bind_activate_keeps_a_list_of_keys_for_each_type() {
    let run = Run::new(client());
    let keys = |body: &str| {
        run.script(&format!("CAS:UnbindAllActions() local T, K = Enum.UserInputType, Enum.KeyCode {body}"), 0.1);
        ["F", "G", "H"].map(|key| run.activations("Keyboard", key, "Begin"))
    };
    assert_eq!(keys(""), [0, 0, 0]);
    assert_eq!(keys("CAS:BindActivate(T.Keyboard, K.F, K.G, K.H)"), [1, 1, 1]);
    for unbound in ["K.F", "K.G", "K.H", "K.J", "nil"] {
        assert_eq!(keys(&format!("CAS:BindActivate(T.Keyboard, K.F, K.G, K.H) CAS:UnbindActivate(T.Keyboard, {unbound})")), [1, 1, 0], "{unbound}");
    }
    assert_eq!(keys("CAS:BindActivate(T.Keyboard, K.F, K.G, K.H) CAS:UnbindActivate(T.Keyboard, K.F) CAS:UnbindActivate(T.Keyboard, K.F)"), [1, 0, 0]);
    assert_eq!(keys("CAS:BindActivate(T.Keyboard, K.F) CAS:BindActivate(T.Keyboard)"), [0, 0, 0]);
    assert_eq!(keys("CAS:BindActivate(T.Keyboard) CAS:BindActivate(T.Keyboard, K.F)"), [1, 0, 0]);
    assert_eq!(keys("CAS:BindActivate(T.Keyboard, K.F) CAS:BindActivate(T.Keyboard, K.G)"), [0, 1, 0]);
    assert_eq!(keys("CAS:BindActivate(T.Keyboard, K.F, K.F, K.G) CAS:UnbindActivate(T.Keyboard, K.F)"), [2, 0, 0]);
    assert_eq!(keys("CAS:BindActivate(T.Keyboard, K.F, K.G) CAS:BindActivate(T.Keyboard, K.H, K.F)"), [2, 0, 1]);
    assert_eq!(keys("CAS:BindActivate(T.Keyboard, K.F, K.G) CAS:UnbindActivate(T.Gamepad1, K.F)"), [1, 1, 0]);
    assert_eq!(keys("CAS:BindActivate(T.Gamepad1, K.G) CAS:BindActivate(T.Keyboard, K.F) CAS:UnbindActivate(T.Gamepad1)"), [1, 0, 0]);
    assert_eq!(keys("CAS:BindActivate(T.Keyboard, K.F) CAS:BindActivate(T.Gamepad1, K.G) CAS:BindActivate(T.Keyboard, K.H) CAS:UnbindActivate(T.Keyboard, K.F)"), [0, 0, 0]);
    assert_eq!(keys("CAS:BindActivate(T.MouseButton1, K.F)"), [0, 0, 0]);
    // (a key counts for its own UserInputType alone, its press and its release; a move, and a mouse's input, none)
    keys("CAS:BindActivate(T.Gamepad1, K.ButtonX) CAS:BindActivate(T.Gamepad2, K.ButtonY) CAS:BindActivate(T.Keyboard, K.ButtonR2)");
    assert_eq!([run.activations("Gamepad1", "ButtonX", "Begin"), run.activations("Gamepad1", "ButtonX", "End"), run.activations("Gamepad1", "ButtonX", "Change")], [1, 1, 0]);
    assert_eq!([run.activations("Gamepad1", "ButtonY", "Begin"), run.activations("Gamepad2", "ButtonY", "Begin"), run.activations("Gamepad1", "ButtonR2", "Begin")], [0, 1, 0]);
    assert_eq!(run.activations("MouseButton1", "None", "Begin"), 0);
    run.script("CAS:UnbindAllActions()", 0.1);
    assert_eq!(run.activations("Gamepad1", "ButtonX", "Begin"), 0);
}

/// A host's buttons, logging what the core asks of them
#[derive(Default)]
struct Buttons(RefCell<Vec<String>>);

impl Buttons {
    fn log(&self, text: String) -> LuaResult<()> {
        self.0.borrow_mut().push(text);
        Ok(())
    }
}

impl TouchButtons for Buttons {
    fn bound(&self, _: &Lua, _: &Rc<Engine>, action: &LuaString) -> LuaResult<()> {
        self.log(format!("bound {}", action.to_string_lossy()))
    }
    fn unbound(&self, _: &Lua, _: &Rc<Engine>, action: &LuaString) -> LuaResult<()> {
        self.log(format!("unbound {}", action.to_string_lossy()))
    }
    fn cleared(&self, _: &Lua, _: &Rc<Engine>) -> LuaResult<()> {
        self.log("cleared".into())
    }
    fn set(&self, _: &Lua, engine: &Rc<Engine>, action: &LuaString, what: &'static str, value: LuaValue) -> LuaResult<()> {
        assert!(engine.state.try_borrow_mut().is_ok(), "no engine borrow is held");
        let value = match engine_lua::convert::from_lua(&value) {
            Value::String(text) => text.to_str_lossy().into_owned(),
            Value::UDim2(position) => {
                assert_eq!(position, dom::UDim2::new(dom::UDim::new(0.0, 1), dom::UDim::new(0.0, 2)));
                "{0, 1}, {0, 2}".into()
            }
            other => format!("{other:?}"),
        };
        self.log(format!("{what} {} {value}", action.to_string_lossy()))
    }
    fn button(&self, lua: &Lua, _: &Rc<Engine>, action: &LuaString) -> LuaResult<LuaValue> {
        self.log(format!("button {}", action.to_string_lossy()))?;
        lua.create_string("the button").map(LuaValue::String)
    }
}

/// A host's touch buttons follow the actions, inside each call, and call them; without a host a touch device's button reports itself
#[test]
fn a_host_gives_the_touch_buttons() {
    let source = r#"
        CAS:BindAction("A", H("A"), true, Enum.KeyCode.K)
        CAS:BindAction("B", H("B"), false, Enum.KeyCode.J)
        CAS:SetTitle("A", "title") CAS:SetImage("A", "image") CAS:SetDescription("A", "text") CAS:SetPosition("A", "{0, 1}, {0, 2}") CAS:SetTitle("none", "x")
        print(CAS:GetButton("A"))
        CAS:BindAction("A", H("A2"), true, Enum.KeyCode.K)
        CAS:UnbindAction("A")
        CAS:UnbindAction("A")
        CAS:BindAction("C", H("C"), true)
        CAS:UnbindAllActions()
    "#;
    let run = Run::new(touch());
    let buttons = Rc::new(Buttons::default());
    context_actions::set_touch_buttons(&run.engine, buttons.clone());
    run.script(source, 0.1);
    assert_eq!(*buttons.0.borrow(), ["bound A", "Title A title", "Image A image", "Position A {0, 1}, {0, 2}", "button A", "unbound A", "bound A", "unbound A", "bound C", "cleared"]);
    assert_eq!(run.take().iter().filter(|line| line.starts_with("print: the button")).count(), 1);
    run.script("CAS:BindAction('A', H('A'), true, Enum.KeyCode.K)", 0.1);
    let name = run.lua.create_string("A").unwrap();
    let input = engine_lua::instance_value(&run.lua, &run.engine, run.input("Touch", "None", "Begin")).unwrap();
    assert!(context_actions::call(&run.lua, &run.engine, &name, "Begin", input).unwrap());
    assert_eq!(run.take(), ["print: A:Begin"]);
    let none = run.lua.create_string("none").unwrap();
    assert!(!context_actions::call(&run.lua, &run.engine, &none, "Begin", LuaValue::Nil).unwrap());

    for (options, missing) in [(touch(), vec!["ContextActionService.BindAction with createTouchButton on a touch device (no button is made)"]), (client(), Vec::new())] {
        let run = Run::new(options);
        run.script(source, 0.1);
        let used: Vec<String> = run.engine.state.borrow().output.unemulated().into_iter().map(|used| used.member).collect();
        assert_eq!(used, missing);
    }
}
