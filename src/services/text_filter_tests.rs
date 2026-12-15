//! The text filter (text_filter.rs): who may ask it, what it answers and refuses, that a result is a client's, and that each call that
//! filters nothing reports itself. Measured rules: tools/parity/probes/text_filter.luau, loopback/text_filter_players.luau.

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

/// Runs `source` as a script with a harness's `Context` (its Join): the output lines ("kind: message") and what the run used that is not
/// emulated ("member count"). A script error fails the test.
#[inline(never)]
fn run(options: Options, source: &str) -> (Vec<String>, Vec<String>) {
    let engine = Engine::new(options).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    env.raw_set("Context", crate::record::run::players_context(&lua, &engine)).expect("Context");
    // (its players load no characters: a character's lines are no filter's)
    let function = lua.load(format!("{TRY}game:GetService('Players').CharacterAutoLoads = false\n{source}\nprint('done')")).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("test script failed: {message}");
    }
    let now = engine.state.borrow().sched.now;
    scheduler::run_until(&lua, &engine, now + 2.0).unwrap();
    if let Err(message) = call.finish(&lua, &engine) {
        panic!("test script failed: {message}");
    }
    let (lines, missing) = outcome(&engine);
    assert_eq!(lines.last().map(String::as_str), Some("print: done"), "{lines:?}");
    (lines, missing)
}

fn outcome(engine: &Rc<Engine>) -> (Vec<String>, Vec<String>) {
    let state = engine.state.borrow();
    let lines = state.output.entries.iter().map(|e| format!("{}: {}", e.kind, e.message)).collect();
    let missing = state.output.unemulated().into_iter().map(|used| format!("{} {}", used.member, used.count)).collect();
    (lines, missing)
}

/// `Try(f, ...)`: what a call answers, or its error with "!" before it
const TRY: &str = r#"
local TextService, Chat, Players = game:GetService("TextService"), game:GetService("Chat"), game:GetService("Players")
local function Try(Function, ...)
    local Ok, Value = pcall(Function, ...)
    return if not Ok then "!" .. tostring(Value) elseif typeof(Value) == "Instance" then Value.ClassName else tostring(Value)
end
local function Filter(...)
    return TextService:FilterStringAsync(...)
end
"#;

#[track_caller]
fn printed(lines: &[String], expected: &[&str]) {
    let prints: Vec<&str> = lines.iter().filter_map(|line| line.strip_prefix("print: ")).filter(|line| *line != "done").collect();
    assert_eq!(prints, expected);
}

/// TextService:FilterStringAsync answered nil, so the next line of a game's code raised "attempt to index nil"; a server's script gets a
/// TextFilterResult at once, which answers the text as it is, and the run says nothing was filtered.
#[test]
fn a_server_filters_a_players_text_to_itself() {
    let (lines, missing) = run(server(), r#"
        local Player = Context.Join({ identity = { userId = 77 } })
        local Deferred = false
        task.defer(function() Deferred = true end)
        local Result = Filter("hello \0\255", 77)
        print(Result.ClassName, Result.Name, Result.Parent, Result == Filter("hello", 77))
        print(Result:GetNonChatStringForBroadcastAsync() == "hello \0\255", Result:GetNonChatStringForUserAsync(77) == "hello \0\255", Deferred)
        print(Filter(0.1, "77", 2):GetNonChatStringForBroadcastAsync(), Filter({}, 77.4, Enum.TextFilterContext.PublicChat):GetNonChatStringForUserAsync(" 77 "))
        -- (where a thread cannot yield too)
        table.sort({ 1, 2 }, function(A, B)
            Result = Filter("sorted", 77)
            return A < B
        end)
        print(Result:GetNonChatStringForBroadcastAsync())
    "#);
    printed(&lines, &["TextFilterResult TextFilterResult nil false", "true true false", "0.10000000000000000555 {}", "sorted"]);
    assert_eq!(missing, ["TextService.FilterStringAsync 5"]);
    assert!(lines.contains(&"missing: TextService.FilterStringAsync is not emulated".to_string()), "{lines:?}");
}

/// The arguments are cast last to first before anything else, then a client is refused and a sender who is not in the game.
#[test]
fn a_filter_call_checks_its_arguments_its_side_and_its_sender() {
    let calls = r#"
        print(Try(Filter))
        print(Try(Filter, nil, Id))
        print(Try(Filter, {}, {}, {}))
        print(Try(Filter, "a", "1.0"))
        print(Try(Filter, "a", nil, "zz"))
        print(Try(Filter, "a", Id + 1000))
        print(Try(Filter, "a", Id))
        print(Try(TextService.FilterStringAsync, "a", Id))
        print(Try(TextService.FilterAndTranslateStringAsync, TextService, "a", Id + 1000, {}))
        print(Try(TextService.FilterAndTranslateStringAsync, TextService, "a", Id))
    "#;
    let casts = ["!Argument 2 missing or nil", "!Argument 1 missing or nil", "!Unable to cast Array to TextFilterContext", "!Unable to cast string to int64", "!Unable to cast string to TextFilterContext"];
    let refused = "!Must only be called from server scripts";
    let (lines, missing) = run(play(), &format!("local Id = Players.LocalPlayer.UserId\n{calls}"));
    let dot = "!Expected ':' not '.' calling member function FilterStringAsync";
    printed(&lines, &[&casts[..], &[refused, refused, dot, refused, "!Argument 3 missing or nil"]].concat());
    assert_eq!(missing, [""; 0]);
    let (lines, _) = run(server(), &format!("local Id = Context.Join().UserId\n{calls}"));
    let left = "!The sender must be connected to the current server";
    printed(&lines, &[&casts[..], &[left, "TextFilterResult", dot, left, "!Argument 3 missing or nil"]].concat());
}

/// A result's answers are for players in the game; one kept from a player who left answers the others.
#[test]
fn a_filter_result_answers_for_the_players_in_the_game() {
    let (lines, _) = run(server(), r#"
        local First, Second = Context.Join({ identity = { userId = 7 } }), Context.Join({ identity = { userId = 8 } })
        local Result = Filter("kept", 8)
        print(Try(Result.GetNonChatStringForUserAsync, Result), Try(Result.GetNonChatStringForUserAsync, Result, {}), Try(Result.GetNonChatStringForUserAsync, Result, 9))
        print(Try(Result.GetNonChatStringForUserAsync, Result, 7), Try(Result.GetChatForUserAsync, Result, 9), Try(Result.GetChatForUserAsync, Result, 7))
        Context.Leave(Second)
        task.wait(0.2)
        print(Result:GetNonChatStringForBroadcastAsync(), Try(Result.GetNonChatStringForUserAsync, Result, 7), Try(Result.GetNonChatStringForUserAsync, Result, 8))
        print(Try(Result.GetChatForUserAsync, Result, 7), Try(Filter, "a", 8))
        Result:Destroy()
        print(Result:GetNonChatStringForBroadcastAsync())
    "#);
    printed(&lines, &[
        "!Argument 1 missing or nil !Unable to cast Array to int64 !The target user must be connected to the current server",
        "kept !Both users must be connected to the current server kept",
        "kept kept !The target user must be connected to the current server",
        "!Both users must be connected to the current server !The sender must be connected to the current server",
        "kept",
    ]);
}

/// A result's Parent is locked by its class from the start, no script makes or copies one, and what it holds is no member of it.
#[test]
fn a_filter_result_is_locked_and_copied_by_nothing() {
    let (lines, _) = run(server(), r#"
        local Id = Context.Join().UserId
        local Result = Filter("hello", Id)
        local function Set(Name, Value)
            Result[Name] = Value
        end
        print(Try(Set, "Parent", workspace), Try(Set, "Parent", nil))
        print(Try(Result.Clone, Result), Try(Instance.fromExisting, Result), Try(Instance.new, "TextFilterResult"), Try(Result.ResetPropertyToDefault, Result, "Name"))
        print(Try(function() return Result.Text end), Try(function() return Result.UserId end), Try(Set, "Text", "x"))
        print(Try(Result.GetPropertyChangedSignal, Result, "Text"), Try(Result.IsPropertyModified, Result, "UserId"))
    "#);
    printed(&lines, &[
        "!Cannot change Parent of type TextFilterResult !Cannot change Parent of type TextFilterResult",
        "nil !Unable to create an Instance of type \"TextFilterResult\" !Unable to create an Instance of type \"TextFilterResult\" !ResetPropertyToDefault() cannot be used on TextFilterResult instances",
        "!Text is not a valid member of TextFilterResult \"TextFilterResult\" !UserId is not a valid member of TextFilterResult \"TextFilterResult\" !Text is not a valid member of TextFilterResult \"TextFilterResult\"",
        "!Text is not a valid property name. !Invalid argument to IsPropertyModified(): Class TextFilterResult has no property named `UserId`",
    ]);
}

/// The Chat service's filters answer the text on both sides, warning once on a client; FilterStringForPlayerAsync logs an error, and
/// answers on a server alone, which waits unless the text is empty.
#[test]
fn chats_filters_answer_the_text_and_say_they_are_deprecated() {
    let calls = r#"
        print(Try(Chat.FilterStringForBroadcast, Chat, "hello", Player), Try(Chat.FilterStringAsync, Chat, 5, Player, Player))
        print(Try(Chat.FilterStringAsync, Chat, "a", Player), Try(Chat.FilterStringForBroadcast, Chat, "a", workspace))
        print(Try(Chat.FilterStringForPlayerAsync, Chat, "a", Player), Try(Chat.FilterStringForPlayerAsync, Chat, "a"))
        local Refused
        table.sort({ 1, 2 }, function(A, B)
            Refused = Try(Chat.FilterStringForPlayerAsync, Chat, "a", Player) .. " " .. Try(Chat.FilterStringForPlayerAsync, Chat, "", Player)
            return A < B
        end)
        print(Refused)
    "#;
    let logged = |lines: &[String], kind: &str| lines.iter().filter(|line| line.starts_with(kind) && line.contains("Filter")).count();
    let wrong = "!Argument 3 missing or nil !Argument 2 is invalid: expected 'Player' instance type";
    let (lines, missing) = run(play(), &format!("local Player = Players.LocalPlayer\n{calls}"));
    let client = "!ChatService:FilterString called on a client, only works from server.";
    printed(&lines, &["hello 5", wrong, &format!("{client} !Argument 2 missing or nil"), &format!("{client} {client}")]);
    assert_eq!((logged(&lines, "warn"), logged(&lines, "error")), (1, 3), "{lines:?}");
    assert_eq!(missing.len(), 2, "{missing:?}");
    let (lines, missing) = run(server(), &format!("local Player = Context.Join()\n{calls}"));
    printed(&lines, &["hello 5", wrong, "a !Argument 2 missing or nil", "!thread is not yieldable "]);
    assert_eq!((logged(&lines, "warn"), logged(&lines, "error")), (0, 3), "{lines:?}");
    assert_eq!(missing.len(), 3, "{missing:?}");
}
