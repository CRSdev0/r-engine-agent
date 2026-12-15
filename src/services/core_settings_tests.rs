//! StarterGui:SetCore (core_settings.rs) in short: tools/parity/probes/set_core.luau and set_core_args.luau have it whole.

use std::rc::Rc;

use mlua::prelude::*;

use crate::{
    Engine, Options,
    lua::{self as engine_lua, globals::CallOutcome},
    scheduler,
};

/// Runs `source` as a client's script: its output lines and what it used that is not emulated
#[inline(never)]
fn run(source: &str) -> (Vec<String>, Vec<String>) {
    let engine: Rc<Engine> = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    env.set("Context", crate::record::run::players_context(&lua, &engine)).expect("Context");
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("test script failed: {message}");
    }
    scheduler::run_until(&lua, &engine, 0.5).unwrap();
    if let Err(message) = call.finish(&lua, &engine) {
        panic!("test script failed: {message}");
    }
    let state = engine.state.borrow();
    let lines = state.output.entries.iter().filter(|e| e.kind != "missing").map(|e| format!("{}: {}", e.kind, e.message)).collect();
    (lines, state.output.unemulated().into_iter().map(|used| used.member).collect())
}

#[test]
fn set_core_takes_the_core_scripts_names_and_draws_nothing() {
    let (lines, missing) = run(
        r#"
        local StarterGui = game:GetService("StarterGui")
        local Errors = 0
        game:GetService("ScriptContext").Error:Connect(function() Errors += 1 end)
        local Cyclic = {}
        Cyclic.Self = Cyclic
        local Event = Instance.new("BindableEvent")
        StarterGui:SetCore("SendNotification", { Title = "a", Text = "b", Callback = Instance.new("BindableFunction") })
        StarterGui:SetCore("SendNotification", 5)
        StarterGui:SetCore("ChatMakeSystemMessage", { Text = "a" })
        StarterGui:SetCore("AddAvatarContextMenuOption", { "a", Event })
        StarterGui:SetCore("AvatarContextMenuTheme", { Font = Enum.Font.Arial })
        StarterGui:SetCore("VRLaserPointerMode", 1)
        StarterGui:SetCore("TopbarEnabled", 5)
        StarterGui:SetCore("ResetButtonCallback", 5)
        StarterGui:SetCore("PromptBlockPlayer", game:GetService("Players").LocalPlayer)
        StarterGui:SetCore("PromptBlockPlayer", "x")
        StarterGui:SetCore("AddAvatarContextMenuOption", { "a" })
        StarterGui:SetCore("RemoveAvatarContextMenuOption", Enum.Material.Plastic)
        StarterGui:SetCore("AvatarContextMenuTheme", { Nope = 1 })
        StarterGui:SetCore("AvatarContextMenuTheme", { TextScale = "1" })
        StarterGui:SetCore("CoreGuiChatConnections", {})
        print(pcall(StarterGui.SetCore, StarterGui, "Nope", Cyclic))
        print(pcall(StarterGui.SetCore, StarterGui, nil, Cyclic))
        print(pcall(StarterGui.SetCore, StarterGui, "Nope", 1))
        task.wait()
        print(Errors)
        "#,
    );
    let refused = |text: &str| format!("error: SetCore: Unexpected error while invoking callback: {text}");
    assert_eq!(
        lines,
        [
            refused("SetCore TopbarEnabled argument must be a boolean"),
            "warn: ResetButtonCallback must be set to a BindableEvent or a boolean".into(),
            refused("PromptBlockPlayer: A user can not block themselves!"),
            refused("Invalid argument to PromptBlockPlayer"),
            refused("AddAvatarContextMenuOption second table entry must be a BindableEvent"),
            refused("RemoveAvatarContextMenuOption given EnumItem is not valid"),
            refused("AvatarContextMenuTheme got invalid key: Nope"),
            refused("AvatarContextMenuTheme wrong type for key TextScale: string. Expected type number"),
            refused("Table 'ChatWindow' must be provided!"),
            "print: false tables cannot be cyclic".into(),
            "print: false tables cannot be cyclic".into(),
            "print: false SetCore: Nope has not been registered by the CoreScripts".into(),
            "print: 0".into(),
        ]
    );
    assert!(missing.is_empty(), "{missing:?}");
}

/// ChatActive reads a copy of its value once the deferred queue reaches it
#[test]
fn chat_active_reads_its_value_from_the_next_place_in_the_queue() {
    let (lines, _) = run(
        r#"
        local StarterGui = game:GetService("StarterGui")
        local function Show(Label)
            local Value = StarterGui:GetCore("ChatActive")
            print(Label, if type(Value) == "table" then "table " .. tostring(Value[1]) else tostring(Value))
        end
        local Given = { 1 }
        task.defer(Show, "deferred before")
        StarterGui:SetCore("ChatActive", Given)
        Show("at once")
        task.defer(Show, "deferred after")
        task.wait()
        Given[1] = 2
        StarterGui:GetCore("ChatActive")[1] = 3
        Show("later")
        StarterGui:SetCore("ChatActive", false)
        StarterGui:SetCore("ChatActive", nil)
        task.wait()
        Show("nil")
        "#,
    );
    assert_eq!(lines, ["print: at once true", "print: deferred before true", "print: deferred after table 1", "print: later table 1", "print: nil nil"]);
}

/// A prompt for another player is Roblox's dialog, which r-engine has none of: it reports itself
#[test]
fn a_prompt_of_another_player_reports_itself() {
    let (lines, missing) = run(r#"
        local Other = Context.Join({ identity = { userId = 5 } })
        game:GetService("StarterGui"):SetCore("PromptBlockPlayer", Other)
    "#);
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(missing, ["StarterGui.SetCore PromptBlockPlayer of another player"]);
}
