//! Small rules measured on a 0.747 playing client and a server: the animation providers' registration in a live game,
//! GuiService:GetScreenResolution and TouchControlsEnabled, a server's cameras, GetTranslatorForLocaleAsync's wait, the
//! datatypes' method values, where Euler angles lock and a part's rounded angles, Attachment axis writes, and the mouse wheel's
//! InputActions (tools/parity/probes animation_members, gui_screen, camera_headless, translator_wait, method_values, euler_lock,
//! attachment_axes).

use std::rc::Rc;

use mlua::prelude::*;

use super::{
    Engine, Options, RunContext,
    lua::{self as engine_lua, globals::CallOutcome},
    scheduler,
};

#[inline(never)]
fn start(options: Options) -> (Lua, Rc<Engine>) {
    let engine = Engine::new(options).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    (lua, engine)
}

fn play() -> Options {
    Options { mode: "play".into(), ..Options::default() }
}

fn server() -> Options {
    Options { mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }
}

/// Runs `source` as a script of `engine`, then the clock `seconds` on and the script to its end: the output lines ("kind:
/// message"). A script error fails the test.
#[inline(never)]
fn run_in(lua: &Lua, engine: &Rc<Engine>, source: &str, seconds: f64) -> Vec<String> {
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        super::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(lua, engine, script).expect("environment");
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(lua, engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("test script failed: {message}");
    }
    let now = engine.state.borrow().sched.now;
    scheduler::run_until(lua, engine, now + seconds).unwrap();
    if let Err(message) = call.finish(lua, engine) {
        panic!("test script failed: {message}");
    }
    let lines = engine.state.borrow().output.entries.iter().map(|e| format!("{}: {}", e.kind, e.message)).collect();
    lines
}

fn run(options: Options, source: &str, seconds: f64) -> Vec<String> {
    let (lua, engine) = start(options);
    run_in(&lua, &engine, source, seconds)
}

fn done(lines: &[String]) {
    assert!(lines.iter().any(|line| line == "print: done") && !lines.iter().any(|line| line.starts_with("error")), "{lines:?}");
}

/// A live game (`--studio false`) refuses the providers' registration before its argument; a Studio session registers.
#[test]
fn registering_a_clip_is_refused_in_a_live_game() {
    let source = r#"
        local KSP = game:GetService("KeyframeSequenceProvider")
        local ACP = game:GetService("AnimationClipProvider")
        local KS = Instance.new("KeyframeSequence")
        local function Try(F) local Ok, R = pcall(F) return if Ok then "ok " .. typeof(R) else R end
        print(Try(function() return KSP:RegisterKeyframeSequence(KS) end))
        print(Try(function() return KSP:RegisterKeyframeSequence(nil) end))
        print(Try(function() return KSP:RegisterActiveKeyframeSequence(KS) end))
        print(Try(function() return ACP:RegisterAnimationClip(KS) end))
        print(Try(function() return ACP:RegisterActiveAnimationClip(KS) end))
    "#;
    let live = run(Options { studio: false, ..play() }, source, 0.0);
    assert_eq!(
        live,
        [
            "print: Usage error: RegisterKeyframeSequence can only be called in Studio.",
            "print: Usage error: RegisterKeyframeSequence can only be called in Studio.",
            "print: Usage error: RegisterActiveKeyframeSequence can only be used in Solo mode.",
            "print: Usage error: RegisterAnimationClip can only be called in Studio.",
            "print: Usage error: RegisterActiveKeyframeSequence can only be used in Solo mode.",
        ]
    );
    let studio = run(play(), source, 0.0);
    assert_eq!(studio[0], "print: ok string", "{studio:?}");
    assert_eq!(studio[2], "print: ok string", "{studio:?}");
}

/// GetScreenResolution is a core script's: a game script gets the capability error on both sides. TouchControlsEnabled starts true;
/// a write takes the value's truth and fires only when it changes it.
#[test]
fn screen_resolution_and_touch_controls_answer_as_a_client() {
    for options in [play(), server()] {
        let lines = run(
            options,
            r#"
            local GS = game:GetService("GuiService")
            local Ok, Problem = pcall(function() return GS:GetScreenResolution() end)
            assert(not Ok and Problem == "The current thread cannot call 'GetScreenResolution' (lacking capability RobloxScript)", Problem)
            assert(GS.TouchControlsEnabled == true, "starts on")
            local Log = {}
            GS:GetPropertyChangedSignal("TouchControlsEnabled"):Connect(function() table.insert(Log, tostring(GS.TouchControlsEnabled)) end)
            for _, Box in { { false }, { false }, { true }, { 0 }, { "" }, { nil }, { {} }, { true } } do
                GS.TouchControlsEnabled = Box[1]
                task.wait()
            end
            assert(table.concat(Log, ",") == "false,true,false,true", table.concat(Log, ","))
            local UIS = game:GetService("UserInputService")
            UIS.ModalEnabled = true
            assert(UIS.ModalEnabled == true and GS.TouchControlsEnabled == false, "modal hides the touch controls")
            UIS.ModalEnabled = false
            assert(GS.TouchControlsEnabled == true, "and shows them")
            print("done")
            "#,
            1.0,
        );
        done(&lines);
    }
}

/// A server has no window: its start camera and a script's cameras read 1 x 1 at NearPlaneZ -0.5, a camera the engine makes for a
/// CurrentCamera that left the Workspace 800 x 600, one it makes for a CurrentCamera written nil 1 x 1.
#[test]
fn a_servers_cameras_have_no_window() {
    let lines = run(
        server(),
        r#"
        local function Size(C) return C.ViewportSize.X .. "x" .. C.ViewportSize.Y .. " " .. C.NearPlaneZ end
        local Start = workspace.CurrentCamera
        assert(Size(Start) == "1x1 -0.5", Size(Start))
        local Made = Instance.new("Camera")
        Made.Parent = workspace
        workspace.CurrentCamera = Made
        task.wait()
        Made:Destroy()
        task.wait()
        local Replaced = workspace.CurrentCamera
        assert(Replaced ~= Made and Replaced ~= Start and Size(Replaced) == "800x600 -0.5", Size(Replaced))
        Replaced.Parent = nil
        workspace.CurrentCamera = nil
        task.wait()
        local Fresh = workspace.CurrentCamera
        assert(Fresh ~= Replaced and Size(Fresh) == "1x1 -0.5", Size(Fresh))
        print("done")
        "#,
        1.0,
    );
    done(&lines);
    // (a client keeps its window: the start camera has the screen)
    let lines = run(play(), r#"assert(workspace.CurrentCamera.ViewportSize.X > 1 and math.abs(workspace.CurrentCamera.NearPlaneZ + 0.1) < 1e-6) print("done")"#, 0.0);
    done(&lines);
}

/// GetTranslatorForLocaleAsync casts its locale, raises for fewer than two characters at once, refuses a thread that cannot yield,
/// and answers after 10 s, calls made together waiting together.
#[test]
fn translator_for_locale_waits_ten_seconds() {
    let lines = run(
        play(),
        r#"
        local L = game:GetService("LocalizationService")
        local Line
        table.sort({ 2, 1 }, function(A, B)
            if not Line then Line = select(2, pcall(function() return L:GetTranslatorForLocaleAsync({}) end)) end
            return A < B
        end)
        assert(Line == "thread is not yieldable", Line)
        assert(select(2, pcall(function() return L:GetTranslatorForLocaleAsync("x") end)) == "Too few characters in locale id!")
        local Done = {}
        local T0 = time()
        for _, Locale in { "fr-fr", true } do
            task.spawn(function()
                local T = L:GetTranslatorForLocaleAsync(Locale)
                table.insert(Done, T.LocaleId .. " " .. string.format("%.1f", time() - T0))
            end)
        end
        task.wait(9.9)
        assert(#Done == 0, "still waiting")
        task.wait(0.2)
        table.sort(Done)
        assert(table.concat(Done, ",") == "fr-fr 10.0,true 10.0", table.concat(Done, ","))
        print("done")
        "#,
        11.0,
    );
    done(&lines);
}

/// A CFrame's, Color3's, UDim2's and Vector2's method read as a value is a new function at every read, which still works; fields,
/// `:` calls and the unknown-member error are as they were.
#[test]
fn datatype_method_values_are_new_functions() {
    let lines = run(
        play(),
        r#"
        local Cf, C3, U2, V2 = CFrame.new(1, 2, 3), Color3.new(0.1, 0.2, 0.3), UDim2.new(1, 2, 3, 4), Vector2.new(1, 2)
        assert(not rawequal(Cf.Lerp, Cf.Lerp) and not rawequal(Cf.Inverse, CFrame.identity.Inverse) and not rawequal(C3.Lerp, C3.Lerp))
        assert(not rawequal(U2.Lerp, U2.Lerp) and not rawequal(V2.Lerp, V2.Lerp) and type(Cf.Lerp) == "function")
        assert(Cf.Inverse(Cf) == Cf:Inverse() and Cf.Position == Vector3.new(1, 2, 3) and C3.R == C3.r and U2.X.Offset == 2 and V2.X == 1)
        assert(V2.Lerp(Vector2.zero, Vector2.one, 0.5) == Vector2.one / 2)
        assert(select(2, pcall(function() return Cf.Nope end)) == "Nope is not a valid member of CFrame")
        assert(select(2, pcall(function() return V2:Nope() end)) == "Nope is not a valid member of Vector2")
        print("done")
        "#,
        0.0,
    );
    done(&lines);
}

/// Euler angles lock when the middle term is within seven float steps of 1 (eight is open), whatever the rest of the row; a part's
/// Orientation and Rotation are those angles to the thousandth of a degree, halves up; an Attachment's are not rounded.
#[test]
fn euler_angles_lock_seven_steps_from_one_and_a_part_rounds_them() {
    let lines = run(
        play(),
        r#"
        local Half = math.pi / 2
        local function Middle(K)
            local E = 1 - K * 2 ^ -24
            local S = math.sqrt(1 - E * E)
            local _, Y = CFrame.new(0, 0, 0, S, 0, E, 0, 1, 0, -E, 0, S):ToEulerAnglesXYZ()
            local X = CFrame.new(0, 0, 0, 1, 0, 0, 0, S, -E, 0, E, S):ToOrientation()
            return Y, X
        end
        local Y7, X7 = Middle(7)
        local Y8, X8 = Middle(8)
        assert(math.abs(Y7 - Half) < 1e-7 and math.abs(X7 - Half) < 1e-7, "seven steps lock")
        assert(Y8 < Half - 1e-4 and X8 < Half - 1e-4, "eight are open")
        local _, Wide = CFrame.new(0, 0, 0, 0.5, 0.5, 0.9999999, 0, 1, 0, 0, 0, 1):ToEulerAnglesXYZ()
        assert(math.abs(Wide - Half) < 1e-7, "the entry decides")
        local Part = Instance.new("Part")
        Part.CFrame = CFrame.fromOrientation(math.rad(10.12345), math.rad(20.6789), math.rad(30.5555))
        local O = Part.Orientation
        assert(string.format("%.9g %.9g %.9g", O.X, O.Y, O.Z) == "10.1230001 20.6790009 30.5559998", tostring(O))
        Part.CFrame = CFrame.fromOrientation(math.rad(0.00049), math.rad(-0.0004), math.rad(-0.00051))
        O = Part.Orientation
        assert(O.X == 0 and O.Y == 0 and 1 / O.Y > 0 and string.format("%.9g", O.Z) == "-0.00100000005", tostring(O))
        local Att = Instance.new("Attachment")
        Att.CFrame = CFrame.fromOrientation(math.rad(10.12345), 0, 0)
        assert(math.abs(Att.Orientation.X - 10.12345) < 1e-4 and Att.Orientation.X ~= 10.123, tostring(Att.Orientation))
        Part.CFrame = CFrame.fromOrientation(math.rad(89.95), math.rad(30), math.rad(20))
        assert(Part.Orientation == Vector3.new(90, 10, 0), tostring(Part.Orientation))
        print("done")
        "#,
        0.0,
    );
    done(&lines);
}

/// An Attachment's Axis write shorter than 1e-4 and a SecondaryAxis write whose cross with the Axis is shorter leave it as it was
/// and fire nothing; not-a-number is written; an Axis along the SecondaryAxis keeps the back vector; a SecondaryAxis write that
/// keeps the Axis fires no Axis Changed.
#[test]
fn attachment_axis_writes_follow_a_client() {
    let lines = run(
        play(),
        r#"
        local A = Instance.new("Part")
        A.Anchored = true
        A.Parent = workspace
        local function Fresh()
            local Att = Instance.new("Attachment")
            Att.Parent = A
            Att.CFrame = CFrame.fromMatrix(Vector3.new(1, 2, 3), Vector3.new(0, 1, 0), Vector3.new(0, 0, 1))
            return Att
        end
        local function Write(Name, Value)
            local Att = Fresh()
            local Fired = {}
            Att.Changed:Connect(function(N) table.insert(Fired, N) end)
            Att[Name] = Value
            task.wait()
            table.sort(Fired)
            local C = { Att.CFrame:GetComponents() }
            for I, V in C do C[I] = if V ~= V then "nan" elseif V == 0 then (if 1 / V < 0 then "-0" else "0") else string.format("%.9g", V) end
            return table.concat(C, " ", 4) .. " | " .. table.concat(Fired, ",")
        end
        local Kept = "0 0 1 1 0 0 0 1 0 | "
        assert(Write("Axis", Vector3.zero) == Kept and Write("Axis", Vector3.new(9.9e-5, 0, 0)) == Kept and Write("WorldAxis", Vector3.zero) == Kept)
        assert(Write("SecondaryAxis", Vector3.new(3e-5, 0, 0)) == Kept and Write("SecondaryAxis", Vector3.new(0, 2, 0)) == Kept)
        assert(Write("Axis", Vector3.new(0, 0, 3)) == "0 0 1 0 -1 0 1 0 -0 | Axis,CFrame,Orientation,SecondaryAxis,WorldAxis,WorldCFrame,WorldOrientation,WorldSecondaryAxis", Write("Axis", Vector3.new(0, 0, 3)))
        assert(Write("Axis", Vector3.new(1, 0, 0)) == "1 0 0 0 0 -1 0 1 0 | Axis,CFrame,Orientation,SecondaryAxis,WorldAxis,WorldCFrame,WorldOrientation,WorldSecondaryAxis")
        assert(Write("SecondaryAxis", Vector3.new(1, 0, 0)) == "0 1 0 1 0 0 0 0 -1 | CFrame,Orientation,SecondaryAxis,WorldCFrame,WorldOrientation,WorldSecondaryAxis")
        assert(Write("Axis", Vector3.new(0 / 0, 0, 0)) == "nan nan nan 0 nan nan 0 nan nan | Axis,CFrame,Orientation,SecondaryAxis,WorldAxis,WorldCFrame,WorldOrientation,WorldSecondaryAxis")
        print("done")
        "#,
        1.0,
    );
    done(&lines);
}

/// A Direction1D action bound to KeyCode.MouseWheel reads 60 x Scale x the frame's notches and goes back to 60 x Scale x 0 the next
/// frame the wheel does not turn; a Bool bound to it gets nothing.
#[test]
fn the_mouse_wheel_drives_its_actions_for_a_frame() {
    let (lua, engine) = start(play());
    let lines = run_in(
        &lua,
        &engine,
        r#"
        local Context = Instance.new("InputContext")
        for _, Spec in { { "One", Enum.InputActionType.Direction1D, 1 }, { "Back", Enum.InputActionType.Direction1D, -0.5 }, { "Flag", Enum.InputActionType.Bool, 1 } } do
            local Action = Instance.new("InputAction")
            Action.Name = Spec[1]
            Action.Type = Spec[2]
            local Binding = Instance.new("InputBinding")
            Binding.KeyCode = Enum.KeyCode.MouseWheel
            Binding.Scale = Spec[3]
            Binding.Parent = Action
            Action.Parent = Context
            Action.StateChanged:Connect(function(State) print(Spec[1] .. " " .. tostring(State)) end)
        end
        Context.Parent = workspace
        shared.Context = Context
        "#,
        0.1,
    );
    assert!(lines.is_empty(), "{lines:?}");
    crate::services::input_actions::deliver_wheel(&engine, -2.0);
    let lines = run_in(
        &lua,
        &engine,
        r#"
        local C = shared.Context
        print("read", C.One:GetState(), C.Back:GetState(), C.Flag:GetState())
        task.wait()
        task.wait()
        print("later", C.One:GetState(), C.Back:GetState() == 0)
        "#,
        0.2,
    );
    assert_eq!(lines.first().map(String::as_str), Some("print: read -120 60 false"), "{lines:?}");
    assert_eq!(lines.last().map(String::as_str), Some("print: later 0 true"), "{lines:?}");
    let mut events: Vec<&str> = lines[1..lines.len() - 1].iter().map(String::as_str).collect();
    events.sort();
    assert_eq!(events, ["print: Back -0", "print: Back 60", "print: One -120", "print: One 0"], "{lines:?}");
}

/// What a client stores (tools/parity/probes/cframe_stores.luau): an Attachment's CFrame as an Axis then a SecondaryAxis write,
/// each unit vector made twice (0.70710683 for a column (1, 1, 0)) and a refused one kept, the written position taken; a part's
/// not-finite CFrame as the identity a million studs down, with physics or not; a joint's as the identity, and its zero column as
/// not a number; a part's Orientation write's radians in float32; a write equal to the value held but for a zero's sign keeping it.
#[test]
fn cframe_stores_follow_a_client() {
    let lines = run(
        play(),
        r#"
        local function F(V) return string.format("%.9g", V) end
        local Part = Instance.new("Part")
        Part.Anchored = true
        Part.Parent = workspace
        local Att = Instance.new("Attachment")
        Att.Parent = Part
        Att.CFrame = CFrame.new(0, 0, 0, -1, 0, 0, 1, 1, 0, 0, 0, 1)
        local C = { Att.CFrame:GetComponents() }
        assert(F(C[4]) == "-0.707106829" and F(C[5]) == "0.707106829" and F(C[8]) == "0.707106709" and C[12] == -1, F(C[4]) .. " " .. F(C[8]))
        Att.CFrame = CFrame.new(1, 2, 3) * CFrame.Angles(0.3, 0.2, 0.1)
        local Held = Att.CFrame.Rotation
        Att.CFrame = CFrame.new(7, 8, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0)
        assert(Att.CFrame.Position == Vector3.new(7, 8, 9) and Att.CFrame.Rotation == Held)
        local Loose = Instance.new("Part")
        Loose.CFrame = CFrame.new(0 / 0, 2, 3)
        assert(Loose.CFrame == CFrame.new(0, -1000000, 0))
        local Weld = Instance.new("Weld")
        Weld.C0 = CFrame.new(1, 2, 3, math.huge, 0, 0, 0, 1, 0, 0, 0, 1)
        assert(Weld.C0 == CFrame.new())
        Weld.C0 = CFrame.new(1, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0, 1)
        local W = { Weld.C0:GetComponents() }
        assert(W[4] == 1 and W[5] ~= W[5] and W[12] ~= W[12])
        Part.Orientation = Vector3.new(180.407715, 370.349121, 364.172363)
        local O = { Part.CFrame:GetComponents() }
        assert(F(O[5]) == "-0.072848767" and F(O[7]) == "-0.072755605", F(O[5]) .. " " .. F(O[7]))
        local Value = Instance.new("NumberValue")
        Value.Value = -0
        assert(1 / Value.Value > 0)
        print("done")
        "#,
        0.0,
    );
    done(&lines);
}

/// A tween through subnormal values: a server's step flushes them (the value stays where it was while the step's product is
/// subnormal, then reads 0), a client's render step keeps them (tools/parity/probes/tween_subnormal.luau).
#[test]
fn a_server_tween_flushes_subnormals() {
    let source = r#"
        local Start = math.ldexp(1, -1021)
        local V = Instance.new("NumberValue")
        V.Value = Start
        local Between = false
        game:GetService("RunService").Heartbeat:Connect(function()
            if V.Value > 0 and V.Value < Start then Between = true end
        end)
        local T = game:GetService("TweenService"):Create(V, TweenInfo.new(0.25, Enum.EasingStyle.Linear), { Value = 0 })
        T:Play()
        T.Completed:Wait()
        print("between " .. tostring(Between) .. " end " .. tostring(V.Value))
        print("done")
    "#;
    // (a build without the float mode keeps subnormals everywhere: lua/float_mode.rs supported)
    if !crate::lua::float_mode::supported() {
        return;
    }
    let server_lines = run(server(), source, 1.0);
    done(&server_lines);
    assert!(server_lines.iter().any(|line| line == "print: between false end 0"), "{server_lines:?}");
    let client_lines = run(play(), source, 1.0);
    assert!(client_lines.iter().any(|line| line == "print: between true end 0"), "{client_lines:?}");
}
