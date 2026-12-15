//! Layout tests through the script API of what needs no font: frames, lists, grids, pages, canvases, AutomaticSize, UIScale,
//! the top bar's band, the lazy layout's prices and the layout's caches. Expected values were recorded from the Luau runtime
//! (the reference) running the same script. Text laid out with a host's fonts is the host's to test (r-interface's
//! layout tests run this layout with its text engine).

use std::rc::Rc;

use mlua::prelude::*;

use crate::{
    Engine, Options,
    lua::{self as engine_lua, globals::CallOutcome},
    scheduler,
};

fn start(pixel_scale: f64) -> (Lua, Rc<Engine>) {
    start_in(pixel_scale, None)
}

/// [`start`] with the viewport `viewport` (logical px) instead of the default one.
fn start_in(pixel_scale: f64, viewport: Option<(f64, f64)>) -> (Lua, Rc<Engine>) {
    let mut options = Options { pixel_scale, ..Options::default() };
    if viewport.is_some() {
        options.profile.device.viewport = viewport;
    }
    let engine = Engine::new(options).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    (lua, engine)
}

/// Runs `source` (a chunk returning `function(Target)`) against a full-viewport Target frame in a
/// CoreGui ScreenGui, runs virtual time to `until`, and returns the output lines.
fn run(source: &str, pixel_scale: f64, until: f64) -> Vec<String> {
    run_in(source, pixel_scale, until, None)
}

/// [`run`] in the viewport `viewport` (logical px).
fn run_in(source: &str, pixel_scale: f64, until: f64, viewport: Option<(f64, f64)>) -> Vec<String> {
    let (lua, engine) = start_in(pixel_scale, viewport);
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let wrapper = format!(
        "local Story = (function() {source} end)()\n\
         local Gui = Instance.new('ScreenGui') Gui.Name = 'Story' Gui.Parent = game:GetService('CoreGui')\n\
         local Target = Instance.new('Frame') Target.Name = 'StoryTarget' Target.Size = UDim2.fromScale(1, 1)\n\
         Target.BackgroundTransparency = 1 Target.Parent = Gui\n\
         Story(Target)"
    );
    let function = lua.load(wrapper).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("test script failed: {message}");
    }
    scheduler::run_until(&lua, &engine, until).expect("frames");
    let lines = engine.state.borrow().output.entries.iter().map(|e| format!("{}: {}", e.kind, e.message)).collect();
    drop(lua);
    lines
}

/// AbsolutePosition is measured from below the top-bar inset, as in a playing Roblox client (Studio 0.744, a 58 px
/// inset: an IgnoreGuiInset ScreenGui reads (0, -58) and its frame at offset (10, 20) reads (10, -38); a ScreenGui
/// below the inset reads (0, 0) and the frame (10, 20)); sizes are as drawn.
#[test]
fn absolute_positions_are_measured_from_below_the_top_inset() {
    let mut options = Options::default();
    options.profile.device.topbar_inset = Some(58.0);
    let engine = Engine::new(options).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let source = r#"
        local function V(Value) return `{Value.X},{Value.Y}` end
        for _, Ignore in { true, false } do
            local Gui = Instance.new("ScreenGui")
            Gui.IgnoreGuiInset = Ignore
            local Box = Instance.new("Frame")
            Box.Position = UDim2.fromOffset(10, 20)
            Box.Size = UDim2.fromScale(0.5, 0.5)
            Box.Parent = Gui
            Gui.Parent = game:GetService("CoreGui")
            print(`{tostring(Ignore)} {V(Gui.AbsolutePosition)} {V(Gui.AbsoluteSize)} {V(Box.AbsolutePosition)} {V(Box.AbsoluteSize)}`)
        end
    "#;
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("test script failed: {message}");
    }
    let lines: Vec<String> = engine.state.borrow().output.entries.iter().map(|e| e.message.clone()).collect();
    let (width, height) = engine.options.profile.device.viewport();
    let half = |value: f64| (value / 2.0).floor();
    assert_eq!(lines[0], format!("true 0,-58 {width},{height} 10,-38 {},{}", half(width), half(height)), "{lines:?}");
    assert_eq!(lines[1], format!("false 0,0 {width},{} 10,20 {},{}", height - 58.0, half(width), half(height - 58.0)), "{lines:?}");
}

/// A playing client with Roblox's top bar lays a TopbarSafeInsets ScreenGui out in the band right of its buttons (from 164,
/// 120 once chat is off), the inset's height, and reads it from below the inset (a 0.747 client: (164, -58) and 1116 x 58
/// at 1280 x 720, r-object P9b and notes/interaction.md "Roblox's own GUI"); without the bar (edit mode) over the whole screen.
#[test]
fn topbar_safe_insets_take_the_top_bars_band() {
    let run = |mode: &str| -> Vec<String> {
        let mut options = Options { mode: mode.into(), ..Default::default() };
        options.profile.device.topbar_inset = Some(58.0);
        options.profile.device.viewport = Some((1280.0, 720.0));
        let engine = Engine::new(options).expect("engine");
        let lua = Lua::new();
        engine_lua::start(&lua, &engine).expect("start");
        let script = {
            let mut state = engine.state.borrow_mut();
            let class = engine.reflection.class_id("ModuleScript").unwrap();
            crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
        };
        let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
        let source = r#"
            local function V(Value) return `{Value.X},{Value.Y}` end
            local Gui = Instance.new("ScreenGui")
            Gui.ScreenInsets = Enum.ScreenInsets.TopbarSafeInsets
            -- (a game script gets no CoreGui: a playing client's PlayerGui, or the StarterGui an edit session shows)
            local Player = game:GetService("Players").LocalPlayer
            Gui.Parent = Player and Player:FindFirstChildOfClass("PlayerGui") or game:GetService("StarterGui")
            print(`{V(Gui.AbsolutePosition)} {V(Gui.AbsoluteSize)}`)
            game:GetService("StarterGui"):SetCoreGuiEnabled(Enum.CoreGuiType.Chat, false)
            print(`{V(Gui.AbsolutePosition)} {V(Gui.AbsoluteSize)}`)
        "#;
        let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
        let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
        if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
            panic!("test script failed: {message}");
        }
        let lines = engine.state.borrow().output.entries.iter().map(|e| e.message.clone()).collect();
        drop(lua);
        lines
    };
    assert_eq!(run("play"), ["164,-58 1116,58", "120,-58 1160,58"]);
    assert_eq!(run("edit"), ["0,-58 1280,720", "0,-58 1280,720"]);
}

const API_SCRIPT: &str = r#"
return function(Target)
	local function V(Value) return `{Value.X},{Value.Y}` end
	local Holder = Instance.new("Frame")
	Holder.Size = UDim2.fromOffset(400, 300)
	Holder.Position = UDim2.fromOffset(10, 20)
	Holder.Parent = Target
	local F = Instance.new("Frame")
	F.Size = UDim2.new(0.5, 10, 0, 40)
	F.Position = UDim2.fromScale(0.25, 0.5)
	F.AnchorPoint = Vector2.new(0.5, 0.5)
	F.Parent = Holder
	print("frame", V(F.AbsoluteSize), V(F.AbsolutePosition), F.AbsoluteRotation)
	F.Size = UDim2.fromOffset(100, 50)
	print("resized", V(F.AbsoluteSize), V(F.AbsolutePosition))
	local Changes = 0
	F:GetPropertyChangedSignal("AbsoluteSize"):Connect(function() Changes += 1 end)
	F.Size = UDim2.fromOffset(120, 50)
	print("lazy", V(F.AbsoluteSize))
	task.wait()
	print("changes", Changes)
	local List = Instance.new("UIListLayout")
	List.Padding = UDim.new(0, 5)
	List.Parent = F
	for Index = 1, 3 do
		local Child = Instance.new("Frame")
		Child.Name = `C{4 - Index}`
		Child.Size = UDim2.fromOffset(20 * Index, 10)
		Child.LayoutOrder = -Index
		Child.Parent = F
	end
	print("list", V(List.AbsoluteContentSize))
	List.SortOrder = Enum.SortOrder.Name
	print("byname", V(F.C1.AbsolutePosition), V(F.C3.AbsolutePosition))
	List.FillDirection = Enum.FillDirection.Horizontal
	List.HorizontalAlignment = Enum.HorizontalAlignment.Center
	print("horizontal", V(List.AbsoluteContentSize), V(F.C2.AbsolutePosition))
	local Auto = Instance.new("Frame")
	Auto.AutomaticSize = Enum.AutomaticSize.XY
	Auto.Size = UDim2.fromOffset(10, 10)
	Auto.Parent = Holder
	local Pad = Instance.new("UIPadding")
	Pad.PaddingLeft = UDim.new(0, 4)
	Pad.PaddingTop = UDim.new(0, 6)
	Pad.Parent = Auto
	local Inner = Instance.new("Frame")
	Inner.Size = UDim2.fromOffset(70, 33)
	Inner.Position = UDim2.fromOffset(5, 7)
	Inner.Parent = Auto
	print("auto", V(Auto.AbsoluteSize), V(Inner.AbsolutePosition))
	local Scale = Instance.new("UIScale")
	Scale.Scale = 1.3
	Scale.Parent = Auto
	print("uiscale", V(Auto.AbsoluteSize), V(Inner.AbsoluteSize))
	local Scroll = Instance.new("ScrollingFrame")
	Scroll.Size = UDim2.fromOffset(200, 200)
	Scroll.CanvasSize = UDim2.fromOffset(0, 600)
	Scroll.Parent = Holder
	Scroll.CanvasPosition = Vector2.new(0, 5000)
	print("scroll", V(Scroll.CanvasPosition), V(Scroll.AbsoluteCanvasSize), V(Scroll.AbsoluteWindowSize))
	Scroll.CanvasPosition = Vector2.new(-5, 100.7)
	local Item = Instance.new("Frame")
	Item.Size = UDim2.fromOffset(50, 50)
	Item.Parent = Scroll
	print("scrolled", V(Scroll.CanvasPosition), V(Item.AbsolutePosition))
	local Rotated = Instance.new("Frame")
	Rotated.Size = UDim2.fromOffset(100, 40)
	Rotated.Position = UDim2.fromOffset(50, 50)
	Rotated.Rotation = 30
	Rotated.Parent = Holder
	local Child = Instance.new("Frame")
	Child.Size = UDim2.fromOffset(10, 10)
	Child.Parent = Rotated
	print("rotated", V(Child.AbsolutePosition), Child.AbsoluteRotation)
	local Pages = Instance.new("Frame")
	Pages.Size = UDim2.fromOffset(100, 100)
	Pages.Parent = Holder
	local PageLayout = Instance.new("UIPageLayout")
	PageLayout.Parent = Pages
	for Index = 1, 3 do
		local Page = Instance.new("Frame")
		Page.Name = `P{Index}`
		Page.Size = UDim2.fromScale(1, 1)
		Page.LayoutOrder = Index
		Page.Parent = Pages
	end
	print("page", V(Pages.P1.AbsolutePosition), V(PageLayout.AbsoluteContentSize))
	PageLayout:Next()
	print("next", PageLayout.CurrentPage and PageLayout.CurrentPage.Name, V(Pages.P2.AbsolutePosition))
	PageLayout:JumpToIndex(2)
	print("jump", PageLayout.CurrentPage and PageLayout.CurrentPage.Name, V(Pages.P3.AbsolutePosition))
	local Grid = Instance.new("UIGridLayout")
	local GridHolder = Instance.new("Frame")
	GridHolder.Size = UDim2.fromOffset(210, 100)
	GridHolder.Parent = Holder
	Grid.CellSize = UDim2.fromOffset(50, 20)
	Grid.Parent = GridHolder
	for _ = 1, 5 do Instance.new("Frame").Parent = GridHolder end
	print("grid", V(Grid.AbsoluteContentSize), V(Grid.AbsoluteCellSize), V(Grid.AbsoluteCellCount))
end
"#;

/// Lazy getters, change events of computed properties, lists (sort orders, alignment),
/// AutomaticSize with padding and UIScale, CanvasPosition clamping and physical-pixel canvas
/// offsets, rotation, UIPageLayout navigation and grids: the Luau runtime's values at DPI 1.5.
/// A rect read pays the lazy layout a client runs for it (install.rs `ensure`): a canvas moved and read in the same Heartbeat
/// handler pays the scroll's pass (123 us and 0.051 a record moved); moved in Heartbeat and read in the next frame's PreRender,
/// after the frame's layout point, where a client has laid it out already, it pays nothing.
/// A BillboardGui sized in pixels alone reads its Size's offsets as its AbsoluteSize (at device scale 1.5,
/// round(1.5 x offset) / 1.5: r-object's gui-billboard-basics probes of a 0.747 client), and its content is laid out in it: the
/// game's 544 x 85 name tag read 800 x 600, its content centred 128 pixels right of where a client centres it. One sized in
/// studs keeps the 800 x 600 it read before (its size follows its depth before the camera, which the layout does not).
#[test]
fn a_billboard_sized_in_pixels_reads_its_size() {
    let script = r#"
        return function(Target)
        local Tag = Instance.new("BillboardGui")
        Tag.Size = UDim2.fromOffset(544, 85)
        Tag.Parent = game:GetService("CoreGui")
        local Content = Instance.new("Frame")
        Content.AnchorPoint = Vector2.new(0.5, 1)
        Content.Position = UDim2.fromScale(0.5, 1)
        Content.Size = UDim2.fromScale(0.5, 1)
        Content.Parent = Tag
        local Studs = Instance.new("BillboardGui")
        Studs.Size = UDim2.new(4, 0, 1, 0)
        Studs.Parent = game:GetService("CoreGui")
        task.spawn(function()
            task.wait()
            print(`tag {Tag.AbsoluteSize.X} {Tag.AbsoluteSize.Y} content {Content.AbsolutePosition.X} {Content.AbsoluteSize.X} {Content.AbsoluteSize.Y}`)
            print(`studs {Studs.AbsoluteSize.X} {Studs.AbsoluteSize.Y}`)
        end)
        end
    "#;
    let lines = run(script, 1.0, 0.1);
    assert!(lines.iter().any(|line| line == "print: tag 544 85 content 136 272 85"), "{lines:#?}");
    assert!(lines.iter().any(|line| line == "print: studs 800 600"), "{lines:#?}");
    let lines = run(script, 1.5, 0.1);
    assert!(lines.iter().any(|line| line.starts_with("print: tag 544 85.333")), "{lines:#?}");
}

#[test]
fn a_rect_read_after_a_change_pays_the_lazy_layout_a_client_runs() {
    let output = run(
        r#"
        return function(Target)
            local Scroller = Instance.new("ScrollingFrame")
            Scroller.Size = UDim2.fromOffset(200, 200)
            Scroller.CanvasSize = UDim2.fromOffset(0, 2200)
            Scroller.Parent = Target
            local Cards = {}
            for I = 1, 20 do
                local Card = Instance.new("Frame")
                Card.Size = UDim2.fromOffset(100, 100)
                Card.Position = UDim2.fromOffset(0, I * 100)
                Card.Parent = Scroller
                Cards[I] = Card
            end
            local RunService = game:GetService("RunService")
            local function Twice()
                local T0 = os.clock()
                local _ = Cards[1].AbsolutePosition
                local T1 = os.clock()
                local _ = Cards[1].AbsolutePosition
                local T2 = os.clock()
                return ((T1 - T0) - (T2 - T1)) * 1e6
            end
            task.spawn(function()
                RunService.Heartbeat:Wait()
                RunService.Heartbeat:Wait()
                local _ = Cards[1].AbsolutePosition
                Scroller.CanvasPosition = Vector2.new(0, 50)
                print(string.format("same %.3f", Twice()))
                RunService.Heartbeat:Wait()
                Scroller.CanvasPosition = Vector2.new(0, 100)
                RunService.PreRender:Wait()
                local _ = Cards[2].AbsolutePosition
                local _ = Cards[1].Name
                print(string.format("prerender %.3f", Twice()))
            end)
        end
        "#,
        1.0,
        1.0,
    );
    let value = |name: &str| -> f64 {
        let line = output.iter().find(|line| line.contains(&format!(": {name} "))).unwrap_or_else(|| panic!("{name} missing: {output:?}"));
        line.rsplit(' ').next().unwrap().parse().unwrap()
    };
    let same = value("same");
    assert!((120.0..130.0).contains(&same), "a read after a scroll in its handler pays {same:.2} us, a 0.747 client 123 + 0.05 a card");
    let after = value("prerender");
    assert!(after.abs() < 0.05, "a read in PreRender of a scroll made before the frame's layout point pays {after:.3} us");
}

#[test]
fn layout_api_matches_luau() {
    let lines = run(API_SCRIPT, 1.5, 0.1);
    let expected = [
        "print: frame 210,40 5,150 0",
        "print: resized 100,50 60,145",
        "print: lazy 120,50",
        "print: changes 1",
        "print: list 60,40",
        "print: byname 50,145 50,175",
        "print: horizontal 130,10 110,145",
        "print: auto 79,46 19,33",
        "print: uiscale 102.70000457763672,59.79999542236328 91,42.89999771118164",
        "print: scroll 0,400 200,600 187,200",
        "print: scrolled 0,100.69999694824219 10,-80.66666412353516",
        "print: rotated 73.52885437011719,49.509620666503906 30",
        "print: page 10,20 300,100",
        "print: next P2 10,20",
        "print: jump P3 10,20",
        "print: grid 160,45 50,20 3,2",
    ];
    assert_eq!(lines, expected);
}

/// A ScrollingFrame's own UISizeConstraint and UIAspectRatioConstraint constrain its
/// AutomaticCanvasSize extent before UIPadding offsets and inset scrollbar thickness are added
/// (measured in Roblox Studio 0.747.0.7471481 across MaxSize, MinSize, UIScale, FitWithinMaxSize,
/// ScaleWithParentSize, inset scrollbars and combined constraints).
#[test]
fn automatic_canvas_size_applies_size_and_aspect_constraints() {
    let script = r#"
        return function(Target)
            local function Make(Opts)
                local H = Instance.new("Frame")
                H.Size = UDim2.fromOffset(Opts.hw or 200, Opts.hh or 140)
                H.Parent = Target
                if Opts.uiscale then
                    local U = Instance.new("UIScale")
                    U.Scale = Opts.uiscale
                    U.Parent = H
                end
                local S = Instance.new("ScrollingFrame")
                S.Size = Opts.size or UDim2.fromOffset(180, 100)
                S.AutomaticCanvasSize = Enum.AutomaticSize[Opts.axis or "Y"]
                S.CanvasSize = Opts.canvas or UDim2.new()
                S.ScrollBarThickness = Opts.thickness or 0
                S.BorderSizePixel = 0
                if Opts.hinset then S.HorizontalScrollBarInset = Opts.hinset end
                S.Parent = H
                if Opts.minsize or Opts.maxsize then
                    local C = Instance.new("UISizeConstraint")
                    if Opts.minsize then C.MinSize = Opts.minsize end
                    if Opts.maxsize then C.MaxSize = Opts.maxsize end
                    C.Parent = S
                end
                if Opts.aspect then
                    local A = Instance.new("UIAspectRatioConstraint")
                    A.AspectRatio = Opts.aspect
                    if Opts.atype then A.AspectType = Opts.atype end
                    if Opts.dom then A.DominantAxis = Opts.dom end
                    A.Parent = S
                end
                if Opts.pad then
                    local P = Instance.new("UIPadding")
                    P.PaddingTop = UDim.new(0, Opts.pad[1])
                    P.PaddingBottom = UDim.new(0, Opts.pad[2])
                    P.PaddingLeft = UDim.new(0, Opts.pad[3])
                    P.PaddingRight = UDim.new(0, Opts.pad[4])
                    P.Parent = S
                end
                local F = Instance.new("Frame")
                F.Size = Opts.child or UDim2.fromOffset(50, 300)
                F.Parent = S
                return S
            end
            local Cases = {
                { "maxY", Make({ hw = 110, size = UDim2.new(0.9, 0, 0.7, 4), maxsize = Vector2.new(1000, 70), child = UDim2.fromOffset(200, 220) }), 99, 70 },
                { "maxY_pad", Make({ hw = 110, size = UDim2.new(0.9, 0, 0.7, 4), maxsize = Vector2.new(1000, 70), pad = { 2, 1, 2, 1 }, child = UDim2.fromOffset(200, 220) }), 99, 73 },
                { "maxY_uiscale_pad", Make({ hw = 110, size = UDim2.new(0.9, 0, 0.7, 4), maxsize = Vector2.new(1000, 70), uiscale = 1.25, pad = { 2, 1, 2, 1 }, child = UDim2.fromOffset(200, 220) }), 123.75, 91.25 },
                { "maxY_inset_pad", Make({ size = UDim2.fromOffset(100, 100), maxsize = Vector2.new(1000, 80), thickness = 10, canvas = UDim2.fromOffset(300, 0), hinset = Enum.ScrollBarInset.ScrollBar, pad = { 2, 1, 0, 0 }, child = UDim2.fromOffset(50, 200) }), 300, 93 },
                { "minY_pad", Make({ size = UDim2.fromOffset(100, 80), minsize = Vector2.new(0, 150), pad = { 2, 1, 0, 0 }, child = UDim2.fromOffset(20, 60) }), 100, 153 },
                { "aspectY_w100", Make({ aspect = 0.5, child = UDim2.fromOffset(100, 400) }), 50, 200 },
                { "aspectY_padY", Make({ aspect = 0.5, pad = { 10, 5, 0, 0 }, child = UDim2.fromOffset(50, 300) }), 50, 115 },
                { "aspectXY_pad", Make({ axis = "XY", aspect = 0.5, pad = { 10, 5, 8, 4 }, child = UDim2.fromOffset(120, 400) }), 132, 255 },
                { "aspectXY_scaleH", Make({ hh = 200, axis = "XY", aspect = 0.5, atype = Enum.AspectType.ScaleWithParentSize, dom = Enum.DominantAxis.Height, child = UDim2.fromOffset(60, 180) }), 50, 100 },
                { "both_XY", Make({ axis = "XY", aspect = 2.0, maxsize = Vector2.new(160, 150), child = UDim2.fromOffset(300, 300) }), 160, 80 },
            }
            local Bad = 0
            for _, Case in Cases do
                local Name, S, WantX, WantY = table.unpack(Case)
                local Got = S.AbsoluteCanvasSize
                if math.abs(Got.X - WantX) > 0.01 or math.abs(Got.Y - WantY) > 0.01 then
                    Bad += 1
                    print(`bad {Name}: got ({Got.X}, {Got.Y}), want ({WantX}, {WantY})`)
                end
            end
            print(`checked {#Cases}, bad {Bad}`)
        end
    "#;
    let lines = run(script, 1.0, 0.1);
    assert_eq!(lines.last().map(String::as_str), Some("print: checked 10, bad 0"), "{lines:#?}");
}

/// Per-instance storage (Slots): entries are guarded by the id's generation, and a slot far beyond
/// the ones in use costs one chunk, not everything below it.
#[test]
fn slots_are_guarded_by_generation_and_grow_by_chunks() {
    use crate::InstanceId;
    let id = |index, generation| InstanceId { index, generation };
    let mut slots = super::Slots::<String>::default();
    assert_eq!(slots.get(id(0, 0)), None);
    assert_eq!(slots.take(id(70_000, 0)), None);
    slots.set(id(3, 1), "three".into());
    slots.set(id(70_000, 2), "far".into());
    slots.set(id(255, 0), "edge".into());
    slots.set(id(256, 0), "next chunk".into());
    assert_eq!(slots.get(id(3, 1)).map(String::as_str), Some("three"));
    assert_eq!(slots.get(id(3, 2)), None, "a reused slot does not answer for the old instance");
    assert_eq!(slots.get(id(4, 1)), None);
    assert_eq!(slots.get(id(1_000, 0)), None, "a chunk nothing was written to");
    assert_eq!(slots.get(id(255, 0)).map(String::as_str), Some("edge"));
    assert_eq!(slots.get(id(256, 0)).map(String::as_str), Some("next chunk"));
    slots.get_mut(id(70_000, 2)).unwrap().push_str(" away");
    assert_eq!(slots.take(id(70_000, 3)), None);
    assert_eq!(slots.take(id(70_000, 2)).as_deref(), Some("far away"));
    assert_eq!(slots.get(id(70_000, 2)), None);
    slots.set(id(3, 2), "again".into());
    assert_eq!(slots.get(id(3, 1)), None);
    assert_eq!(slots.get(id(3, 2)).map(String::as_str), Some("again"));
}

/// Pins `shift_children`'s `stats.moved += 1` feeding `lazy_layout_price` (`install.rs`):
/// moving a non-scroll parent with 100 nested children and reading a child's `AbsolutePosition`
/// in the same Heartbeat charges `23 + (stored + 101) * 0.312` us (~55 us), not just the
/// pass (~24 us) and not a 123 us scroll pass.
#[test]
fn lazy_layout_read_after_non_scroll_parent_move_charges_moved_descendants() {
    let output = run(
        r#"
        return function(Target)
            local Panel = Instance.new("Frame")
            Panel.Size = UDim2.fromOffset(200, 200)
            Panel.Position = UDim2.fromOffset(0, 0)
            Panel.Parent = Target
            local Wrapper = Instance.new("Frame")
            Wrapper.Size = UDim2.fromOffset(180, 180)
            Wrapper.Parent = Panel
            local Children = {}
            for I = 1, 100 do
                local Child = Instance.new("Frame")
                Child.Size = UDim2.fromOffset(40, 10)
                Child.Position = UDim2.fromOffset(0, I)
                Child.Parent = Wrapper
                Children[I] = Child
            end
            local RunService = game:GetService("RunService")
            local function Twice()
                local T0 = os.clock()
                local _ = Children[1].AbsolutePosition
                local T1 = os.clock()
                local _ = Children[1].AbsolutePosition
                local T2 = os.clock()
                return ((T1 - T0) - (T2 - T1)) * 1e6
            end
            task.spawn(function()
                RunService.Heartbeat:Wait()
                RunService.Heartbeat:Wait()
                local _ = Children[1].AbsolutePosition
                Panel.Position = UDim2.fromOffset(30, 15)
                print(string.format("same %.3f", Twice()))
                RunService.Heartbeat:Wait()
                Panel.Position = UDim2.fromOffset(60, 15)
                RunService.PreRender:Wait()
                local _ = Children[2].AbsolutePosition
                local _ = Children[1].Name
                print(string.format("prerender %.3f", Twice()))
            end)
        end
        "#,
        1.0,
        1.0,
    );
    let value = |name: &str| -> f64 {
        let line = output
            .iter()
            .find(|line| line.contains(&format!(": {name} ")))
            .unwrap_or_else(|| panic!("{name} missing: {output:?}"));
        line.rsplit(' ').next().unwrap().parse().unwrap()
    };
    let same = value("same");
    assert!(
        (50.0..62.0).contains(&same),
        "same-Heartbeat read after moving parent + 101 descendants should pay ~55 us (23 + ~102 * 0.312), got {same:.2} us"
    );
    let after = value("prerender");
    assert!(
        after.abs() < 0.05,
        "PreRender read after the frame's layout point should pay ~0 us, got {after:.3} us"
    );
}

/// Direct `engine::layout` stats check for ScrollingFrame coalescing (`clamp_canvas_position`
/// does not force `ensure` on write) and separation of `scroll_moved`/`scroll_passes` from `moved`.
#[test]
fn scroll_stats_coalesce_within_frame_and_separate_from_moved() {
    let (lua, engine) = start(1.0);
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let exports = lua.create_table().expect("exports");
    env.set("Exports", exports.clone()).expect("set Exports");
    let source = r#"
        local Gui = Instance.new("ScreenGui")
        Gui.Name = "Story"
        Gui.Parent = game:GetService("CoreGui")
        local Target = Instance.new("Frame")
        Target.Size = UDim2.fromScale(1, 1)
        Target.Parent = Gui
        local Scroller = Instance.new("ScrollingFrame")
        Scroller.Size = UDim2.fromOffset(200, 200)
        Scroller.CanvasSize = UDim2.fromOffset(0, 2000)
        Scroller.Parent = Target
        local First
        for I = 1, 15 do
            local Card = Instance.new("Frame")
            Card.Size = UDim2.fromOffset(100, 40)
            Card.Position = UDim2.fromOffset(0, (I - 1) * 50)
            Card.Parent = Scroller
            if I == 1 then First = Card end
        end
        Exports.act = function(Mode)
            if Mode == "coalesce" then
                Scroller.CanvasPosition = Vector2.new(0, 100)
                Scroller.CanvasPosition = Vector2.new(0, 200)
            elseif Mode == "read_between" then
                Scroller.CanvasPosition = Vector2.new(0, 300)
                local _ = First.AbsolutePosition
                Scroller.CanvasPosition = Vector2.new(0, 400)
                local _ = First.AbsolutePosition
            end
        end
    "#;
    let setup = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, setup, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("setup failed: {message}");
    }
    let act: LuaFunction = exports.get("act").expect("act fn");
    scheduler::run_until(&lua, &engine, 0.1).expect("initial layout");

    // Two writes with no read between them coalesce into 1 scroll pass moving 15 records.
    let before = super::stats_snapshot(&engine);
    let call = engine_lua::globals::call(&lua, &engine, act.clone(), LuaMultiValue::from_vec(vec![LuaValue::String(lua.create_string("coalesce").unwrap())])).expect("coalesce");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("coalesce failed: {message}");
    }
    super::update_all(&engine);
    let delta = super::stats_snapshot(&engine).delta_since(&before);
    assert_eq!(delta.scroll_passes, 1, "two writes without a read must coalesce to 1 scroll pass: {delta:?}");
    assert_eq!(delta.scroll_moved, 15, "expected 15 scrolled cards: {delta:?}");
    assert_eq!(delta.moved, 0, "scroll must not count under non-scroll moved: {delta:?}");

    // Write -> read -> write -> read forces 2 scroll passes moving 30 records total.
    let before2 = super::stats_snapshot(&engine);
    let call2 = engine_lua::globals::call(&lua, &engine, act, LuaMultiValue::from_vec(vec![LuaValue::String(lua.create_string("read_between").unwrap())])).expect("read_between");
    if let CallOutcome::Failed(message, _) = call2.outcome().unwrap() {
        panic!("read_between failed: {message}");
    }
    let delta2 = super::stats_snapshot(&engine).delta_since(&before2);
    assert_eq!(delta2.scroll_passes, 2, "read between writes must force 2 scroll passes: {delta2:?}");
    assert_eq!(delta2.scroll_moved, 30, "expected 30 scrolled card moves across 2 passes: {delta2:?}");
    assert_eq!(delta2.moved, 0, "scroll must not count under non-scroll moved: {delta2:?}");
    drop(lua);
}

/// A scroll written after the layout that moves the canvas basis (layout-canvas-rescroll's g10 frame at device scale 2,
/// UIScale 0.77: (13.37, 21.71) moves the basis an ulp) lays the canvas children out again to the rects a frame scrolled
/// from the start has, and is priced as a scroll: one scroll pass moving its 5 children, nothing stored or laid out.
#[test]
fn a_scroll_that_moves_the_canvas_basis_lays_the_children_out_again_at_a_scrolls_price() {
    let (lua, engine) = start(2.0);
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let exports = lua.create_table().expect("exports");
    env.set("Exports", exports.clone()).expect("set Exports");
    let source = r#"
        local Gui = Instance.new("ScreenGui")
        Gui.Name = "Story"
        Gui.Parent = game:GetService("CoreGui")
        local Scroll = Vector2.new(13.37, 21.71)
        local function Frame(X, Scrolled)
            local H = Instance.new("Frame")
            H.Position = UDim2.fromOffset(X, 286)
            H.Size = UDim2.fromOffset(200, 100)
            H.Parent = Gui
            local UIScale = Instance.new("UIScale")
            UIScale.Scale = 0.77
            UIScale.Parent = H
            local S = Instance.new("ScrollingFrame")
            S.Position = UDim2.new(0.041, 1, 0.122, 0)
            S.Size = UDim2.new(0.412, 3, 0.334, 1)
            S.CanvasSize = UDim2.new(1.762, 13, 2.346, 8)
            S.ScrollBarThickness = 12
            S.Parent = H
            if Scrolled then
                S.CanvasPosition = Scroll
            end
            for _, Spec in { { UDim2.new(0.21, 1, 0.17, 3), UDim2.new(0.19, 1, 0.13, 0), Vector2.new(0.3, 0.2) }, { UDim2.new(), UDim2.fromScale(1, 1), Vector2.zero }, { UDim2.new(), UDim2.new(0.19, 1, 0.13, 0), Vector2.zero }, { UDim2.fromScale(0.5, 0.5), UDim2.fromScale(0.25, 0.25), Vector2.zero }, { UDim2.fromOffset(5, 3), UDim2.fromOffset(10, 6), Vector2.zero } } do
                local Child = Instance.new("Frame")
                Child.Position, Child.Size, Child.AnchorPoint = Spec[1], Spec[2], Spec[3]
                Child.Parent = S
            end
            return S
        end
        local From = Frame(268, true)
        local Later = Frame(268, false)
        local function rects(S)
            local Lines = {}
            for _, Child in S:GetChildren() do
                local P, Size = Child.AbsolutePosition - S.AbsolutePosition, Child.AbsoluteSize
                table.insert(Lines, string.format("%.9g %.9g %.9g %.9g", P.X, P.Y, Size.X, Size.Y))
            end
            return table.concat(Lines, " | ")
        end
        Exports.scroll = function()
            Later.CanvasPosition = Scroll
        end
        Exports.rects = function()
            return rects(From), rects(Later)
        end
        Exports.sizes = function()
            local function sizes(S)
                local Lines = {}
                for _, Child in S:GetChildren() do
                    table.insert(Lines, string.format("%.9g %.9g", Child.AbsoluteSize.X, Child.AbsoluteSize.Y))
                end
                return table.concat(Lines, " | ")
            end
            return sizes(From), sizes(Later)
        end
    "#;
    let setup = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, setup, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("setup failed: {message}");
    }
    scheduler::run_until(&lua, &engine, 0.1).expect("initial layout");
    // (the scroll moves the basis: unscrolled, some children are sized otherwise)
    let sizes: LuaFunction = exports.get("sizes").expect("sizes fn");
    let (from, unscrolled): (String, String) = sizes.call(()).expect("sizes");
    assert_ne!(unscrolled, from, "the scroll should move this frame's canvas basis");
    let before = super::stats_snapshot(&engine);
    let scroll: LuaFunction = exports.get("scroll").expect("scroll fn");
    let call = engine_lua::globals::call(&lua, &engine, scroll, LuaMultiValue::new()).expect("scroll");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("scroll failed: {message}");
    }
    super::update_all(&engine);
    let delta = super::stats_snapshot(&engine).delta_since(&before);
    assert_eq!((delta.scroll_passes, delta.scroll_moved), (1, 5), "one scroll pass moving the 5 children: {delta:?}");
    assert_eq!((delta.passes, delta.stored, delta.moved), (0, 0, 0), "a scroll lays nothing out as a pass: {delta:?}");
    let rects: LuaFunction = exports.get("rects").expect("rects fn");
    let (from, later): (String, String) = rects.call(()).expect("rects");
    assert_eq!(later, from, "scrolled after the layout vs from the start");
    drop(lua);
}

/// A carry list answers as the entry-by-entry list it replaced did (a child set again keeps its place and takes the
/// new entry; the entries stay in the order they were first set), and setting and looking up n children costs in
/// proportion to n: 10,000 children scanned entry by entry were 100 million comparisons.
#[test]
fn a_carry_list_is_the_scanned_list_and_scales_with_its_children() {
    use super::{CarryEntry, CarryList};
    use crate::InstanceId;
    let id = |index: u32| InstanceId { index, generation: index % 3 };
    // The reference: the vector with a linear search that held the carries before
    let mut reference: Vec<(InstanceId, CarryEntry)> = Vec::new();
    let mut list = CarryList::default();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for step in 0..6000u32 {
        // (a third of the sets name a child set before)
        let child = id((next() % 4000) as u32);
        let entry = CarryEntry { height: Some(step as f64), width: (step % 2 == 0).then_some(step as f64 * 0.5) };
        match reference.iter_mut().find(|(other, _)| *other == child) {
            Some(existing) => existing.1 = entry,
            None => reference.push((child, entry)),
        }
        list.set(child, entry);
        if step % 97 == 0 || step < 24 {
            let probe = id((next() % 4100) as u32);
            let expected = reference.iter().find(|(other, _)| *other == probe).map(|(_, entry)| (entry.height, entry.width));
            assert_eq!(list.get(probe).map(|entry| (entry.height, entry.width)), expected, "step {step}");
        }
    }
    let flat = |entries: &[(InstanceId, CarryEntry)]| entries.iter().map(|(id, entry)| (*id, entry.height, entry.width)).collect::<Vec<_>>();
    assert_eq!(flat(list.entries()), flat(&reference));
    assert!(!list.is_empty() && CarryList::default().is_empty());

    // Scaling, counted in entries compared (no clock: the count is the same on any machine under any load). n sets and
    // n lookups of n distinct children, by the list, and by the same list searched entry by entry
    let entry = CarryEntry { height: Some(1.0), width: None };
    let comparisons = |n: u32, scan: bool| {
        super::SCAN_CARRIES.with(|flag| flag.set(scan));
        super::CARRY_COMPARISONS.with(|count| count.set(0));
        let mut list = CarryList::default();
        for index in 0..n {
            list.set(id(index), entry);
        }
        let mut found = 0;
        for index in 0..n {
            found += usize::from(list.get(id(index)).is_some());
        }
        super::SCAN_CARRIES.with(|flag| flag.set(false));
        assert_eq!(found, n as usize);
        super::CARRY_COMPARISONS.with(|count| count.get())
    };
    let mut rows = Vec::new();
    for n in [1250u32, 2500, 5000, 10000, 20000, 40000] {
        let indexed = comparisons(n, false);
        let scanned = if n <= 10000 { Some(comparisons(n, true)) } else { None };
        eprintln!(
            "carry list, {n:>5} children: indexed {indexed:>9} comparisons, scanned {}",
            scanned.map_or("-".to_string(), |scanned| format!("{scanned:>10} ({}x)", scanned / indexed))
        );
        // A set or a lookup is one probe, or a search of at most SCAN entries while the list is that short
        assert!(indexed <= 2 * u64::from(n) + 64, "{n} children took {indexed} comparisons for {} operations", 2 * n);
        if let Some(scanned) = scanned {
            // (n sets and n lookups of a scanned list: about n squared comparisons)
            assert!(scanned >= u64::from(n) * u64::from(n) / 2, "{n} children scanned took {scanned} comparisons");
            assert!(scanned > 100 * indexed, "{n} children: scanned {scanned}, indexed {indexed}");
        }
        rows.push((n, indexed));
    }
    // 32 times the children cost about 32 times the work (a quadratic list would cost 1,024 times): well under 2 times that
    let (few, many) = (rows[0].1.max(1), rows[5].1);
    assert!(many < few * 32 * 2, "40,000 children took {:.1} times 1,250's comparisons", many as f64 / few as f64);
}

/// A wide AutomaticSize frame lays out as it did when every carried label was looked up by a scan of the carry list
/// (the pass run both ways gives the same sizes and positions), and takes milliseconds for thousands of children.
#[test]
fn a_wide_automatic_frame_lays_out_the_same_with_the_carry_index() {
    let script = |count: usize| {
        r#"
        return function(Target)
            local Holder = Instance.new("Frame")
            Holder.AutomaticSize = Enum.AutomaticSize.X
            Holder.Size = UDim2.fromOffset(0, 40)
            Holder.Parent = Target
            local Labels = table.create(COUNT)
            for Index = 1, COUNT do
                local Label = Instance.new("TextLabel")
                Label.Text = if Index % 7 == 0 then "Seven wide words here" else "Label"
                Label.TextSize = 14
                Label.TextWrapped = true
                Label.AutomaticSize = Enum.AutomaticSize.Y
                Label.Size = UDim2.new(0.25 + (Index % 4) * 0.125, 0, 0, 10 + Index % 3)
                Label.Position = UDim2.fromOffset(Index % 50, Index % 9)
                Label.Parent = Holder
                Labels[Index] = Label
            end
            print(`holder {Holder.AbsoluteSize.X} {Holder.AbsoluteSize.Y}`)
            local Sum = 0
            for Index, Label in Labels do
                local S, P = Label.AbsoluteSize, Label.AbsolutePosition
                Sum = (Sum * 31 + S.X * 7 + S.Y * 13 + P.X * 3 + P.Y) % 1000003
                if Index % 500 == 1 then
                    print(`{Index} {S.X} {S.Y} {P.X} {P.Y}`)
                end
            end
            print(`digest {Sum}`)
        end
        "#
        .replace("COUNT", &count.to_string())
    };
    let lay_out = |count: usize, scan: bool| {
        super::SCAN_CARRIES.with(|flag| flag.set(scan));
        super::CARRY_CALLS.with(|calls| calls.set((0, 0)));
        let started = std::time::Instant::now();
        let lines = run(&script(count), 1.0, 0.05);
        let elapsed = started.elapsed().as_secs_f64();
        super::SCAN_CARRIES.with(|flag| flag.set(false));
        let calls = super::CARRY_CALLS.with(|calls| calls.get());
        let printed: Vec<String> = lines.iter().filter(|line| line.starts_with("print: ")).cloned().collect();
        (printed, calls, elapsed)
    };
    for count in [600usize, 5000] {
        // (the first run of the two also loads the fonts: timed after a run that did)
        lay_out(count.min(600), false);
        let (indexed, calls, indexed_time) = lay_out(count, false);
        let (scanned, _, scanned_time) = lay_out(count, true);
        assert_eq!(indexed, scanned, "{count} children");
        assert_eq!(indexed.len(), 2 + count.div_ceil(500), "{indexed:#?}");
        // (the measure carried every label and the layout looked every one up: the test is of the carry list)
        assert!(calls.0 >= count as u64 && calls.1 >= count as u64, "{count} children: {calls:?} carry sets and lookups");
        eprintln!(
            "automatic frame, {count} carried labels: the run (engine, script, layout) took {:.1} ms with the index and {:.1} ms scanning; {} sets, {} lookups",
            indexed_time * 1e3,
            scanned_time * 1e3,
            calls.0,
            calls.1
        );
    }
}

/// What kinds of children an object has is worked out once per change of its child list: a child added or taken out
/// shows at the next read, also through a Folder (GuiChildren looks through Folders).
#[test]
fn child_kinds_follow_the_child_list() {
    let script = r#"
        return function(Target)
            local function V(Value) return `{Value.X},{Value.Y}` end
            local Box = Instance.new("Frame")
            Box.Size = UDim2.fromOffset(100, 60)
            Box.AutomaticSize = Enum.AutomaticSize.XY
            Box.Parent = Target
            local Inner = Instance.new("Frame")
            Inner.Size = UDim2.fromOffset(120, 20)
            print("empty", V(Box.AbsoluteSize))
            local Folder = Instance.new("Folder")
            Folder.Parent = Box
            print("folder", V(Box.AbsoluteSize))
            Inner.Parent = Folder
            print("in folder", V(Box.AbsoluteSize))
            local Pad = Instance.new("UIPadding")
            Pad.PaddingLeft = UDim.new(0, 7)
            Pad.Parent = Box
            print("padded", V(Box.AbsoluteSize), V(Inner.AbsolutePosition))
            local Scale = Instance.new("UIScale")
            Scale.Scale = 2
            Scale.Parent = Box
            print("scaled", V(Box.AbsoluteSize), V(Inner.AbsoluteSize))
            local Limit = Instance.new("UISizeConstraint")
            Limit.MaxSize = Vector2.new(90, 1000)
            Limit.Parent = Box
            print("limited", V(Box.AbsoluteSize))
            Limit.Parent = nil
            Scale:Destroy()
            Pad.Parent = nil
            print("bare", V(Box.AbsoluteSize), V(Inner.AbsolutePosition))
            Inner.Parent = nil
            print("emptied", V(Box.AbsoluteSize))
            local Ratio = Instance.new("UIAspectRatioConstraint")
            Ratio.AspectRatio = 2
            Box.AutomaticSize = Enum.AutomaticSize.None
            Ratio.Parent = Box
            print("ratio", V(Box.AbsoluteSize))
            Ratio.Parent = nil
            print("plain", V(Box.AbsoluteSize))
        end
    "#;
    let lines = run(script, 1.0, 0.05);
    // (the same with the kinds worked out again at every read: what a walk of the children gives)
    super::FRESH_CHILD_FLAGS.with(|flag| flag.set(true));
    let fresh = run(script, 1.0, 0.05);
    super::FRESH_CHILD_FLAGS.with(|flag| flag.set(false));
    assert_eq!(lines, fresh);
    let printed: Vec<&str> = lines.iter().filter_map(|line| line.strip_prefix("print: ")).collect();
    assert_eq!(
        printed,
        [
            "empty 100,60",
            "folder 100,60",
            "in folder 120,60",
            "padded 127,60 7,0",
            "scaled 254,120 240,40",
            "limited 240,120",
            "bare 120,60 0,0",
            "emptied 100,60",
            "ratio 100,50",
            "plain 100,60",
        ],
        "{lines:#?}"
    );
}

/// A child given another class in place (`Dom::set_class`: a bundle's placeholder becoming the bundle's root) keeps
/// its parent's child list as it was, so the list's version does not move: the kinds of children kept for the parent
/// are worked out again all the same, and a child that became a UIScale scales it.
#[test]
fn child_kinds_follow_a_child_given_another_class_in_place() {
    fn lines(fresh: bool) -> Vec<String> {
        super::FRESH_CHILD_FLAGS.with(|flag| flag.set(fresh));
        let (lua, engine) = start(1.0);
        let script = {
            let mut state = engine.state.borrow_mut();
            let class = engine.reflection.class_id("ModuleScript").unwrap();
            crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
        };
        let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
        let exports = lua.create_table().expect("exports");
        env.set("Exports", exports.clone()).expect("set Exports");
        let source = r#"
            local Gui = Instance.new("ScreenGui")
            Gui.Name = "Story"
            Gui.Parent = game:GetService("CoreGui")
            local Box = Instance.new("Frame")
            Box.Size = UDim2.fromOffset(100, 60)
            Box.Parent = Gui
            local Swap = Instance.new("UIScale")
            Swap.Name = "SwappedInPlace"
            Swap.Scale = 2
            Swap.Parent = Box
            local Width = 100
            Exports.read = function(Label, Add)
                if Add then
                    -- (the child list changes: the kinds of children are worked out for the classes of this moment)
                    Instance.new("Folder").Parent = Box
                end
                Width += 1
                Box.Size = UDim2.fromOffset(Width, 60)
                print(Label, `{Box.AbsoluteSize.X},{Box.AbsoluteSize.Y}`)
            end
        "#;
        let setup = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
        let run = |function: LuaFunction, arguments: LuaMultiValue| {
            let call = engine_lua::globals::call(&lua, &engine, function, arguments).expect("call");
            if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
                panic!("test script failed: {message}");
            }
        };
        run(setup, LuaMultiValue::new());
        let read = |label: &str, add: bool| {
            let function: LuaFunction = exports.get("read").expect("read");
            run(function, LuaMultiValue::from_iter([LuaValue::String(lua.create_string(label).unwrap()), LuaValue::Boolean(add)]));
        };
        let turn_into = |class: &str| {
            let mut state = engine.state.borrow_mut();
            let game = state.collection.game.expect("the DataModel");
            let swap = state.dom.descendants(game).into_iter().find(|id| state.dom.at(*id).name.to_string() == "SwappedInPlace").expect("the child");
            let class = engine.reflection.class_id(class).unwrap();
            let children = state.dom.at(state.dom.at(swap).parent.unwrap()).child_version;
            state.dom.set_class(&engine.reflection, swap, class);
            assert_eq!(state.dom.at(state.dom.at(swap).parent.unwrap()).child_version, children, "a class given in place leaves the child list's version");
        };
        read("scale", false);
        turn_into("Folder");
        read("folder", true);
        turn_into("UIScale");
        read("scale again", false);
        turn_into("Folder");
        read("folder again", false);
        let lines = engine.state.borrow().output.entries.iter().map(|e| format!("{}: {}", e.kind, e.message)).collect();
        super::FRESH_CHILD_FLAGS.with(|flag| flag.set(false));
        drop(lua);
        lines
    }
    let kept = lines(false);
    // (the same with the kinds worked out again at every read: what a walk of the children gives)
    assert_eq!(kept, lines(true));
    let printed: Vec<&str> = kept.iter().filter_map(|line| line.strip_prefix("print: ")).collect();
    assert_eq!(printed, ["scale 202,120", "folder 102,60", "scale again 206,120", "folder again 104,60"]);
}

/// Cached `Layout::pseudo_flags` matches fresh recomputation (`FRESH_CHILD_FLAGS = true`) across layout and
/// appearance-only pseudo-instances, tag toggles, real-child shadowing add/remove, and StyleLink detach/reattach.
#[test]
fn pseudo_flags_cache_matches_fresh_across_pseudo_add_remove_and_tag_toggle() {
    fn run_sequence(fresh: bool) -> (Vec<String>, Vec<String>) {
        super::FRESH_CHILD_FLAGS.with(|flag| flag.set(fresh));
        let mut options = Options { mode: "play".into(), pixel_scale: 1.0, ..Options::default() };
        options.profile.device.viewport = Some((800.0, 600.0));
        let engine = Engine::new(options).expect("engine");
        let lua = Lua::new();
        engine_lua::start(&lua, &engine).expect("start");
        let script = {
            let mut state = engine.state.borrow_mut();
            let class = engine.reflection.class_id("ModuleScript").unwrap();
            crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
        };
        let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
        let exports = lua.create_table().expect("exports");
        env.set("Exports", exports.clone()).expect("set Exports");
        let source = r#"
            local Players = game:GetService("Players")
            local PlayerGui = Players.LocalPlayer:FindFirstChildOfClass("PlayerGui")
            local Gui = Instance.new("ScreenGui")
            Gui.Name = "PseudoTest"
            Gui.Parent = PlayerGui
            local Sheet = Instance.new("StyleSheet")
            Sheet.Parent = Gui
            local Link = Instance.new("StyleLink")
            Link.StyleSheet = Sheet
            Link.Parent = Gui
            local function Rule(Selector, Props)
                local R = Instance.new("StyleRule")
                R.Selector = Selector
                R:SetProperties(Props)
                R.Parent = Sheet
                return R
            end
            Rule(".Card", { BackgroundColor3 = Color3.fromRGB(30, 40, 50) })
            Rule(".Card::UIPadding", { PaddingLeft = UDim.new(0, 12), PaddingTop = UDim.new(0, 8) })
            Rule(".Card::UIListLayout", { Padding = UDim.new(0, 6), SortOrder = Enum.SortOrder.LayoutOrder })
            Rule(".Card::UIScale", { Scale = 1.5 })
            Rule(".Card::UISizeConstraint", { MaxSize = Vector2.new(260, 260) })
            Rule(".Card::UICorner", { CornerRadius = UDim.new(0, 10) })
            Rule(".Card::UIStroke", { Thickness = 2, Color = Color3.fromRGB(200, 100, 50) })
            Rule(".Card::UIShadow", { BlurRadius = UDim.new(0, 6) })
            Rule(".Card::UIGradient", { Rotation = 45 })
            Rule(".Hot::UIPadding", { PaddingLeft = UDim.new(0, 24), PaddingTop = UDim.new(0, 4) })
            Rule(".Hot::UICorner", { CornerRadius = UDim.new(0, 4) })
            Rule(".Hot::UIStroke", { Thickness = 5, Color = Color3.fromRGB(10, 220, 80) })

            local Box = Instance.new("Frame")
            Box.Name = "Box"
            Box.Size = UDim2.fromOffset(200, 120)
            Box:AddTag("Card")
            Box.Parent = Gui
            local A = Instance.new("TextLabel")
            A.Name = "A"
            A.LayoutOrder = 1
            A.Size = UDim2.fromOffset(60, 20)
            A.Text = "A"
            A.Parent = Box
            local B = Instance.new("TextLabel")
            B.Name = "B"
            B.LayoutOrder = 2
            B.Size = UDim2.fromOffset(60, 20)
            B.Text = "B"
            B.Parent = Box

            local RealPad, RealCorner
            local function V(P) return `{P.X},{P.Y}` end
            Exports.report = function(Tag)
                print(Tag, V(Box.AbsoluteSize), V(A.AbsolutePosition), V(B.AbsolutePosition))
            end
            Exports.step = function(Which)
                if Which == "shadow" then
                    RealPad = Instance.new("UIPadding")
                    RealPad.PaddingLeft = UDim.new(0, 3)
                    RealPad.PaddingTop = UDim.new(0, 2)
                    RealPad.Parent = Box
                    RealCorner = Instance.new("UICorner")
                    RealCorner.CornerRadius = UDim.new(0, 18)
                    RealCorner.Parent = Box
                elseif Which == "unshadow" then
                    RealPad:Destroy()
                    RealCorner:Destroy()
                elseif Which == "retag" then
                    Box:RemoveTag("Card")
                    Box:AddTag("Hot")
                elseif Which == "unlink" then
                    Link.Parent = nil
                elseif Which == "relink" then
                    Link.Parent = Gui
                end
            end
        "#;
        let setup = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
        let call = |f: LuaFunction, args: LuaMultiValue| {
            let c = engine_lua::globals::call(&lua, &engine, f, args).expect("call");
            if let CallOutcome::Failed(message, _) = c.outcome().unwrap() {
                panic!("script failed: {message}");
            }
        };
        call(setup, LuaMultiValue::new());
        let report_fn: LuaFunction = exports.get("report").expect("report");
        let step_fn: LuaFunction = exports.get("step").expect("step");

        let mut t = 0.0;
        let mut scenes = Vec::new();
        let mut snapshot = |label: &str| {
            t += 0.05;
            scheduler::run_until(&lua, &engine, t).expect("frames");
            call(report_fn.clone(), LuaMultiValue::from_vec(vec![LuaValue::String(lua.create_string(label).unwrap())]));
            // (what a host's drawing reads of the box: the kinds of its real and pseudo children, and the records)
            let roots = super::displayed_roots(&engine);
            let state = engine.state.borrow();
            let layout = engine.layout().borrow();
            let layout = layout.as_ref().unwrap();
            let mut scene = String::new();
            for id in roots.into_iter().flat_map(|root| state.dom.descendants(root)) {
                let Some(record) = layout.record(id) else { continue };
                let rect = (record.x, record.y, record.w, record.h, record.scale);
                scene += &format!("{:?} {:?} {rect:?}\n", layout.child_and_pseudo_flags(&state, id), layout.part_flags(&state, id));
            }
            scenes.push(scene);
        };
        snapshot("card");
        for step in ["shadow", "unshadow", "retag", "unlink", "relink"] {
            call(step_fn.clone(), LuaMultiValue::from_vec(vec![LuaValue::String(lua.create_string(step).unwrap())]));
            snapshot(step);
        }
        assert!(engine.layout().borrow().as_ref().unwrap().styled.get(), "styles should be seen");
        let lines = engine.state.borrow().output.entries.iter().map(|e| format!("{}: {}", e.kind, e.message)).collect();
        super::FRESH_CHILD_FLAGS.with(|flag| flag.set(false));
        drop(lua);
        (lines, scenes)
    }

    let (cached_lines, cached_scenes) = run_sequence(false);
    let (fresh_lines, fresh_scenes) = run_sequence(true);
    assert!(cached_scenes.iter().all(|scene| !scene.is_empty()), "the box is displayed: {cached_scenes:#?}");
    assert_eq!(cached_lines, fresh_lines, "cached pseudo_flags must match fresh layout");
    assert_eq!(cached_scenes, fresh_scenes, "cached pseudo_flags must match fresh scene export");
    // Non-vacuous: shadowing, retagging, and unlinking each visibly changed the scene.
    assert_ne!(cached_scenes[0], cached_scenes[1], "real UICorner/UIPadding should shadow pseudos");
    assert_eq!(cached_scenes[0], cached_scenes[2], "destroying shadowing children should restore pseudos");
    assert_ne!(cached_scenes[2], cached_scenes[3], "retagging .Card -> .Hot should update pseudos");
    assert_ne!(cached_scenes[3], cached_scenes[4], "detaching StyleLink should remove pseudos");
    assert_eq!(cached_scenes[3], cached_scenes[5], "reattaching StyleLink should restore pseudos");
}

/// `install::query_layout` caches the set of roots holding a `StyleQuery` across calm frames, skips
/// re-laying out queried trees when an unrelated tree changes, updates when a queried frame resizes or a
/// `StyleQuery` is reparented across `ScreenGui`s, and returns cleanly when all queries are destroyed.
#[test]
fn query_layout_cache_updates_across_calm_dirty_reparent_and_destroy_frames() {
    let mut options = Options { mode: "play".into(), pixel_scale: 1.0, ..Options::default() };
    options.profile.device.viewport = Some((800.0, 600.0));
    let engine = Engine::new(options).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let exports = lua.create_table().expect("exports");
    env.set("Exports", exports.clone()).expect("set Exports");
    let source = r#"
        local Players = game:GetService("Players")
        local PlayerGui = Players.LocalPlayer:FindFirstChildOfClass("PlayerGui")
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = PlayerGui
        local R1 = Instance.new("StyleRule")
        R1.Selector = ".Card"
        R1:SetProperty("BackgroundTransparency", 0.25)
        R1.Parent = Sheet
        local R2 = Instance.new("StyleRule")
        R2.Selector = ".Card@Compact"
        R2:SetProperty("BackgroundTransparency", 0.75)
        R2.Parent = Sheet

        local Gui1 = Instance.new("ScreenGui")
        Gui1.Name = "Gui1"
        Gui1.Parent = PlayerGui
        local Link1 = Instance.new("StyleLink")
        Link1.StyleSheet = Sheet
        Link1.Parent = Gui1
        local Card1 = Instance.new("Frame")
        Card1.Name = "Card1"
        Card1.Size = UDim2.fromOffset(300, 40)
        Card1:AddTag("Card")
        Card1.Parent = Gui1
        local Query = Instance.new("StyleQuery")
        Query.Name = "Compact"
        Query:SetCondition("MaxSize", Vector2.new(250, 1000))
        Query.Parent = Card1

        local Gui2 = Instance.new("ScreenGui")
        Gui2.Name = "Gui2"
        Gui2.Parent = PlayerGui
        local Link2 = Instance.new("StyleLink")
        Link2.StyleSheet = Sheet
        Link2.Parent = Gui2
        local Card2 = Instance.new("Frame")
        Card2.Name = "Card2"
        Card2.Size = UDim2.fromOffset(180, 40)
        Card2:AddTag("Card")
        Card2.Parent = Gui2

        Exports.state = function()
            return Query.IsActive, Card1:GetStyled("BackgroundTransparency"), Card2:GetStyled("BackgroundTransparency")
        end
        Exports.resize1 = function(W) Card1.Size = UDim2.fromOffset(W, 40) end
        Exports.resize2 = function(W) Card2.Size = UDim2.fromOffset(W, 40) end
        Exports.reparent = function() Query.Parent = Card2 end
        Exports.destroy = function() Query:Destroy() end
    "#;
    let setup = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = |f: LuaFunction, args: LuaMultiValue| -> LuaMultiValue {
        let c = engine_lua::globals::call(&lua, &engine, f, args).expect("call");
        match c.outcome().unwrap() {
            CallOutcome::Finished(values) => values,
            CallOutcome::Failed(message, _) => panic!("script failed: {message}"),
            CallOutcome::Pending => panic!("script yielded unexpectedly"),
        }
    };
    call(setup, LuaMultiValue::new());
    let state_fn: LuaFunction = exports.get("state").expect("state");
    let resize1: LuaFunction = exports.get("resize1").expect("resize1");
    let resize2: LuaFunction = exports.get("resize2").expect("resize2");
    let reparent: LuaFunction = exports.get("reparent").expect("reparent");
    let destroy: LuaFunction = exports.get("destroy").expect("destroy");

    let read_state = || -> (bool, f64, f64) {
        let mut vals = call(state_fn.clone(), LuaMultiValue::new()).into_iter();
        let active = matches!(vals.next(), Some(LuaValue::Boolean(true)));
        let t1 = match vals.next() {
            Some(LuaValue::Number(v)) => v,
            other => panic!("unexpected t1: {other:?}"),
        };
        let t2 = match vals.next() {
            Some(LuaValue::Number(v)) => v,
            other => panic!("unexpected t2: {other:?}"),
        };
        (active, t1, t2)
    };

    // Initial settle: Card1 is 300px (> 250), so Compact is inactive; query cache populated for Gui1.
    let mut t = 0.05;
    scheduler::run_until(&lua, &engine, t).expect("initial");
    assert_eq!(read_state(), (false, 0.25, 0.25));
    let (v_init, roots_init) = {
        let l = engine.layout().borrow();
        let l = l.as_ref().unwrap();
        assert!(l.query_checked.is_some(), "query_checked should be cached after calm pass");
        assert_eq!(l.query_roots.len(), 1, "expected 1 queried root (Gui1)");
        (l.query_roots_version, l.query_roots.clone())
    };

    // Calm frames: 0 layout passes, cached version stays identical.
    let before_calm = super::stats_snapshot(&engine);
    t += 0.1;
    scheduler::run_until(&lua, &engine, t).expect("calm");
    assert_eq!(super::stats_snapshot(&engine).delta_since(&before_calm).passes, 0);
    assert_eq!(engine.layout().borrow().as_ref().unwrap().query_roots_version, v_init);

    // Dirty unrelated Gui2: clock moves, query_roots_version stays identical, Card1 query unaffected.
    call(resize2.clone(), LuaMultiValue::from_vec(vec![LuaValue::Number(190.0)]));
    t += 0.05;
    scheduler::run_until(&lua, &engine, t).expect("unrelated dirty");
    assert_eq!(read_state(), (false, 0.25, 0.25));
    assert_eq!(engine.layout().borrow().as_ref().unwrap().query_roots_version, v_init);

    // Resize Card1 below 250px: query_layout lays out Gui1 before style pass -> Compact activates!
    call(resize1, LuaMultiValue::from_vec(vec![LuaValue::Number(200.0)]));
    t += 0.05;
    scheduler::run_until(&lua, &engine, t).expect("resize1");
    assert_eq!(read_state(), (true, 0.75, 0.25));

    // Reparent StyleQuery to Card2 (Gui2, width 190px): query_roots invalidates and moves to Gui2.
    call(reparent, LuaMultiValue::new());
    t += 0.05;
    scheduler::run_until(&lua, &engine, t).expect("reparent");
    assert_eq!(read_state(), (true, 0.25, 0.75));
    {
        let l = engine.layout().borrow();
        let l = l.as_ref().unwrap();
        assert_ne!(l.query_roots_version, v_init, "reparent must invalidate query_roots_version");
        assert_eq!(l.query_roots.len(), 1);
        assert_ne!(l.query_roots, roots_init, "query_roots must now point to Gui2");
    }

    // Resize Card2 above 250px: Compact deactivates on Gui2.
    call(resize2, LuaMultiValue::from_vec(vec![LuaValue::Number(360.0)]));
    t += 0.05;
    scheduler::run_until(&lua, &engine, t).expect("resize2");
    assert_eq!(read_state(), (false, 0.25, 0.25));

    // Destroy StyleQuery: tracked_count drops to 0 and calm frames run cleanly.
    call(destroy, LuaMultiValue::new());
    t += 0.05;
    scheduler::run_until(&lua, &engine, t).expect("destroy");
    drop(lua);
}

/// A ScreenGui's UIScale scales its content about the ScreenGui's corner, laid out in a screen of its size over the scale,
/// also a ScreenGui nested in another's frame (laid out over the whole screen): a 0.747 client through the sim at 1600 x 1000,
/// device scale 1, UIScale 1.5 (both cases the same): a 200 x 100 frame at (20, 30) reads 300 x 150 at (30, 45), a centred
/// (0.25, 10, 0.25, 10) frame 415.00003 x 265 at (592.5, 367.5), the ScreenGui itself the screen's 1600 x 1000. Sizes match
/// to the float32 bit; the centred frame's x is a float32 step off (592.500061: the client places a scale position against the
/// screen's own 1600 px, this layout against its local 1066.6667 scaled back).
#[test]
fn a_screen_guis_ui_scale_lays_its_content_out_as_a_client_does() {
    let script = r#"
        return function(Target)
            local Container = Target:FindFirstAncestorOfClass("ScreenGui").Parent
            local function Fill(Gui)
                Gui.IgnoreGuiInset = true
                local Scale = Instance.new("UIScale")
                Scale.Scale = 1.5
                Scale.Parent = Gui
                local Box = Instance.new("Frame")
                Box.Name = "Box"
                Box.Size = UDim2.fromOffset(200, 100)
                Box.Position = UDim2.fromOffset(20, 30)
                Box.Parent = Gui
                local Half = Instance.new("Frame")
                Half.Name = "Half"
                Half.AnchorPoint = Vector2.new(0.5, 0.5)
                Half.Position = UDim2.fromScale(0.5, 0.5)
                Half.Size = UDim2.new(0.25, 10, 0.25, 10)
                Half.Parent = Gui
                return Gui
            end
            local Direct = Fill(Instance.new("ScreenGui"))
            Direct.Parent = Container
            local Outer = Instance.new("ScreenGui")
            Outer.IgnoreGuiInset = true
            local Holder = Instance.new("Frame")
            Holder.Position = UDim2.fromOffset(100, 50)
            Holder.Size = UDim2.fromOffset(600, 400)
            Holder.Parent = Outer
            local Nested = Fill(Instance.new("ScreenGui"))
            Nested.Parent = Holder
            Outer.Parent = Container
            task.spawn(function()
                task.wait(0.05)
                for Name, Gui in { direct = Direct, nested = Nested } do
                    local function Rect(O)
                        return string.format("%.9g %.9g %.9g %.9g", O.AbsolutePosition.X, O.AbsolutePosition.Y, O.AbsoluteSize.X, O.AbsoluteSize.Y)
                    end
                    print(string.format("%s gui %s box %s half %s", Name, Rect(Gui), Rect(Gui.Box), Rect(Gui.Half)))
                end
            end)
        end
    "#;
    let lines = run_in(script, 1.0, 0.2, Some((1600.0, 1000.0)));
    let mut printed: Vec<&str> = lines.iter().filter_map(|line| line.strip_prefix("print: ")).collect();
    printed.sort();
    let client = [0.0, 0.0, 1600.0, 1000.0, 30.0, 45.0, 300.0, 150.0, 592.5, 367.5, 415.000031, 265.0];
    assert_eq!(printed.len(), 2, "{lines:#?}");
    for (line, name) in printed.iter().zip(["direct", "nested"]) {
        let values: Vec<f64> = line.split(' ').filter_map(|word| word.parse().ok()).collect();
        assert!(line.starts_with(name) && values.len() == client.len(), "{lines:#?}");
        for (now, want) in values.iter().zip(client) {
            assert!((now - want).abs() < 1e-3, "{name}: {now} against the client's {want}: {lines:#?}");
        }
    }
}

/// A client lays a tree held by nothing (never parented) out its own way (a 0.747 client: tools/parity/probes/gui_layout.luau and
/// readonly_properties.luau): sizes as anywhere, the root at (0, 0) whatever its Position, a ScreenGui 800 x 600, and no
/// TextBounds; parented, the same frame takes its Position.
#[test]
fn a_tree_held_by_nothing_is_sized_but_not_placed_and_reports_no_text_bounds() {
    let lines = run(
        r#"
        return function(Target)
            local function V(Value) return `{Value.X},{Value.Y}` end
            local Loose = Instance.new("Frame")
            Loose.Size = UDim2.fromOffset(120, 40)
            Loose.Position = UDim2.fromOffset(10, 10)
            local Child = Instance.new("Frame")
            Child.Size = UDim2.fromScale(0.5, 0.5)
            Child.Parent = Loose
            local Label = Instance.new("TextLabel")
            Label.Text = "Hello"
            Label.TextSize = 18
            local Gui = Instance.new("ScreenGui")
            local Content = Instance.new("Frame")
            Content.Size = UDim2.fromOffset(50, 30)
            Content.Parent = Gui
            print("loose", V(Loose.AbsoluteSize), V(Loose.AbsolutePosition), V(Child.AbsoluteSize), V(Label.TextBounds), V(Gui.AbsoluteSize), V(Content.AbsoluteSize))
            Loose.Parent = Target
            print("parented", V(Loose.AbsoluteSize), V(Child.AbsoluteSize), V(Loose.AbsolutePosition))
        end
        "#,
        1.0,
        0.1,
    );
    assert!(lines.contains(&"print: loose 120,40 0,0 60,20 0,0 800,600 50,30".to_string()), "{lines:#?}");
    assert!(lines.contains(&"print: parented 120,40 60,20 10,10".to_string()), "{lines:#?}");
}

/// Runs `source` as a script's chunk in an engine started with `options`, runs virtual time to `until`, and returns the
/// output lines and the engine.
fn run_plain(options: Options, source: &str, until: f64) -> (Vec<String>, Rc<Engine>) {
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
    scheduler::run_until(&lua, &engine, until).expect("frames");
    let lines = engine.state.borrow().output.entries.iter().map(|e| format!("{}: {}", e.kind, e.message)).collect();
    (lines, engine)
}

fn server_options() -> Options {
    Options { mode: "play".into(), run_context: crate::RunContext::Server, local_player: false, ..Options::default() }
}

/// A server lays out what its scripts read, as a client does, on an 800 x 600 screen with no inset, its text measured as a
/// client's; a BillboardGui is 0 x 0 there. Measured in Roblox 0.747, a server of a play session (tools/parity/probes/gui_server.luau),
/// and 0.750, the server of a Studio play test.
#[test]
fn a_server_lays_out_what_its_scripts_read() {
    let (lines, _) = run_plain(
        server_options(),
        r#"
        local function V(Value) return `{Value.X},{Value.Y}` end
        local Gui = Instance.new("ScreenGui")
        local F = Instance.new("Frame")
        F.Size = UDim2.fromOffset(100, 50)
        F.Position = UDim2.fromOffset(10, 20)
        local L = Instance.new("TextLabel")
        L.Size = UDim2.fromScale(0.5, 0.5)
        L.Text = "Hello"
        L.TextSize = 14
        L.Parent = F
        local S = Instance.new("Frame")
        S.Size = UDim2.fromScale(0.5, 0.25)
        S.Position = UDim2.fromScale(0.5, 0.5)
        S.Parent = Gui
        F.Parent = Gui
        Gui.Parent = game:GetService("StarterGui")
        print("read", V(F.AbsoluteSize), V(F.AbsolutePosition), V(L.AbsoluteSize), V(L.AbsolutePosition), V(S.AbsoluteSize), V(S.AbsolutePosition), V(Gui.AbsoluteSize))
        print("text", V(L.TextBounds), L.TextFits)
        local Part = Instance.new("Part")
        Part.Parent = workspace
        local Billboard = Instance.new("BillboardGui")
        Billboard.Size = UDim2.fromOffset(200, 50)
        local BF = Instance.new("Frame")
        BF.Size = UDim2.fromOffset(30, 30)
        BF.Position = UDim2.new(0.5, 3, 0, 4)
        BF.Parent = Billboard
        Billboard.Parent = Part
        print("billboard", V(Billboard.AbsoluteSize), V(BF.AbsoluteSize), V(BF.AbsolutePosition))
        "#,
        0.1,
    );
    assert!(lines.contains(&"print: read 100,50 10,20 50,25 10,20 400,150 400,300 800,600".to_string()), "{lines:#?}");
    assert!(lines.contains(&"print: text 44,21 true".to_string()), "{lines:#?}");
    assert!(lines.contains(&"print: billboard 0,0 30,30 3,4".to_string()), "{lines:#?}");
}

/// A server run that reads no layout does no layout work: the layout's state and hooks start at the first read. After it, a
/// ScreenGui a read laid out is laid out at every frame while it stays in the DataModel, and one never read is not (its
/// Changed does not fire).
#[test]
fn a_server_lays_out_nothing_until_a_script_reads_it() {
    let (lines, engine) = run_plain(
        server_options(),
        r#"
        local Gui = Instance.new("ScreenGui")
        local F = Instance.new("Frame")
        F.Size = UDim2.fromOffset(100, 50)
        F.Parent = Gui
        Gui.Parent = game:GetService("StarterGui")
        F.Position = UDim2.fromOffset(5, 5)
        "#,
        0.2,
    );
    assert!(lines.iter().all(|line| !line.starts_with("error")), "{lines:#?}");
    assert!(engine.layout().borrow().is_none(), "a server run that reads no layout starts none");

    let (lines, engine) = run_plain(
        server_options(),
        r#"
        local function Watch(Gui)
            local F = Instance.new("Frame")
            F.Position = UDim2.fromOffset(30, 40)
            local Count = 0
            F:GetPropertyChangedSignal("AbsolutePosition"):Connect(function() Count += 1 end)
            F.Parent = Gui
            for _ = 1, 3 do task.wait() end
            return Count
        end
        local Read = Instance.new("ScreenGui")
        Read.Parent = game:GetService("StarterGui")
        print("read", Read.AbsoluteSize)
        local Never = Instance.new("ScreenGui")
        Never.Parent = game:GetService("StarterGui")
        print("never read", Watch(Never), "read once", Watch(Read))
        Read.Parent = nil
        task.wait()
        Read.Parent = game:GetService("StarterGui")
        print("out and back", Watch(Read))
        "#,
        0.5,
    );
    assert!(engine.layout().borrow().is_some());
    assert!(lines.contains(&"print: read 800, 600".to_string()), "{lines:#?}");
    assert!(lines.contains(&"print: never read 0 read once 1".to_string()), "{lines:#?}");
    assert!(lines.contains(&"print: out and back 0".to_string()), "{lines:#?}");
}

/// A UIGridLayout's item takes the size its UIAspectRatioConstraint or UISizeConstraint leaves it in the cell and sits centred
/// there. Measured in Roblox 0.747, a playing client and a
/// server (tools/parity/probes/gui_grid_constraints.luau).
#[test]
fn a_grid_item_takes_its_constraints_in_its_cell() {
    let lines = run(
        r#"
        return function(Target)
            local function V(Value) return `{Value.X},{Value.Y}` end
            local Grid = Instance.new("Frame")
            Grid.Size = UDim2.fromOffset(200, 400)
            local Layout = Instance.new("UIGridLayout")
            Layout.CellSize = UDim2.fromOffset(100, 80)
            Layout.CellPadding = UDim2.fromOffset(0, 0)
            Layout.Parent = Grid
            local function Item(Constraint)
                local Object = Instance.new("ImageButton")
                Object.Size = UDim2.fromScale(1, 1)
                Constraint.Parent = Object
                Object.Parent = Grid
                return Object
            end
            local Square = Instance.new("UIAspectRatioConstraint")
            local Wide = Instance.new("UIAspectRatioConstraint")
            Wide.AspectRatio = 2
            local Small = Instance.new("UISizeConstraint")
            Small.MaxSize = Vector2.new(50, 50)
            local Items = { Item(Square), Item(Wide), Item(Small) }
            Grid.Parent = Target
            for _, Object in Items do
                print("item", V(Object.AbsoluteSize), V(Object.AbsolutePosition - Grid.AbsolutePosition))
            end
        end
        "#,
        1.0,
        0.1,
    );
    for line in ["item 80,80 10,0", "item 100,50 100,15", "item 50,50 25,95"] {
        assert!(lines.contains(&format!("print: {line}")), "{line}: {lines:#?}");
    }
}

fn client_options() -> Options {
    Options { mode: "play".into(), ..Options::default() }
}

/// A GuiObject in the DataModel with no LayerCollector above it sits at (0, 0) whatever its Position and AnchorPoint, as one
/// held by nothing does, on a client and a server; its descendants are laid out from it. Measured in Roblox 0.747
/// (tools/parity/probes/gui_roots.luau).
#[test]
fn a_gui_object_with_no_layer_collector_above_it_sits_at_the_origin() {
    let source = r#"
        local function V(Value) return `{Value.X},{Value.Y}` end
        local Folder = Instance.new("Folder")
        Folder.Parent = workspace
        local F = Instance.new("Frame")
        F.Size = UDim2.fromOffset(5, 1)
        F.Position = UDim2.fromOffset(1, 2)
        F.Parent = Folder
        local A = Instance.new("Frame")
        A.Size = UDim2.fromOffset(10, 10)
        A.Position = UDim2.fromOffset(1, 2)
        A.AnchorPoint = Vector2.new(0.5, 0.5)
        A.Parent = game:GetService("ReplicatedStorage")
        local Child = Instance.new("Frame")
        Child.Position = UDim2.fromOffset(3, 4)
        Child.Parent = A
        task.wait()
        print("roots", V(F.AbsoluteSize), V(F.AbsolutePosition), V(A.AbsolutePosition), V(Child.AbsolutePosition))
    "#;
    for options in [client_options(), server_options()] {
        let (lines, _) = run_plain(options, source, 0.1);
        assert!(lines.contains(&"print: roots 5,1 0,0 0,0 3,4".to_string()), "{lines:#?}");
    }
}

/// A GuiObject taken out of a GUI keeps where its last placement there put it, in its parent's terms, and grows from that
/// point by the anchor it was placed by; a later Position or AnchorPoint moves nothing; one never laid out in a GUI sits at
/// (0, 0). Measured in Roblox 0.747, a playing client and a server (tools/parity/probes/gui_detached.luau).
#[test]
fn a_gui_object_taken_out_of_a_gui_keeps_its_last_placement() {
    let source = r#"
        local function V(Value) return `{Value.X},{Value.Y}` end
        local Gui = Instance.new("ScreenGui")
        Gui.Parent = game:GetService("StarterGui")
        local Holder = Instance.new("Frame")
        Holder.Size = UDim2.fromOffset(300, 200)
        Holder.Position = UDim2.fromOffset(100, 50)
        local Padding = Instance.new("UIPadding")
        Padding.PaddingLeft = UDim.new(0, 10)
        Padding.Parent = Holder
        Holder.Parent = Gui
        local Folder = Instance.new("Folder")
        Folder.Parent = Holder
        local Label = Instance.new("TextLabel")
        Label.Size = UDim2.fromOffset(10, 10)
        Label.Position = UDim2.fromOffset(20, 20)
        Label.AnchorPoint = Vector2.new(0.5, 0.5)
        Label.Parent = Folder
        local Child = Instance.new("Frame")
        Child.Position = UDim2.fromOffset(3, 4)
        Child.Parent = Label
        print("laid out", V(Label.AbsolutePosition), V(Child.AbsolutePosition))
        Label.Parent = nil
        print("detached", V(Label.AbsolutePosition), V(Child.AbsolutePosition))
        Label.Position = UDim2.fromOffset(70, 80)
        Label.AnchorPoint = Vector2.new(1, 1)
        task.wait()
        print("moved", V(Label.AbsolutePosition))
        Label.Size = UDim2.fromOffset(30, 30)
        print("resized", V(Label.AbsolutePosition))
        local Other = Instance.new("Frame")
        Other.Position = UDim2.fromOffset(1, 2)
        Other.Parent = Holder
        print("in the gui", V(Other.AbsolutePosition))
        Other:Destroy()
        print("destroyed", V(Other.AbsolutePosition))
        local Loose = Instance.new("Frame")
        Loose.Position = UDim2.fromOffset(1, 2)
        print("never laid out", V(Loose.AbsolutePosition))
    "#;
    for options in [client_options(), server_options()] {
        let (lines, _) = run_plain(options, source, 0.1);
        for line in ["laid out 125,65 128,69", "detached 15,15 18,19", "moved 15,15", "resized 5,5", "in the gui 111,52", "destroyed 1,2", "never laid out 0,0"] {
            assert!(lines.contains(&format!("print: {line}")), "{line}: {lines:#?}");
        }
    }
}

#[test]
fn a_change_moves_the_subtree_stamp_of_its_screen_gui_only() {
    let (lua, engine) = start(1.0);
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    lua.load(
        r#"
        local CoreGui = game:GetService("CoreGui")
        local A = Instance.new("ScreenGui")
        A.Name = "StampA"
        local Inner = Instance.new("Frame")
        Inner.Name = "StampInner"
        Inner.Parent = A
        A.Parent = CoreGui
        local B = Instance.new("ScreenGui")
        B.Name = "StampB"
        Instance.new("Frame").Parent = B
        B.Parent = CoreGui
        "#,
    )
    .set_environment(env.clone())
    .exec()
    .expect("guis");
    let game = engine.world().game;
    let find = |name: &[u8]| crate::lua::instance::find_first_child(&engine, game, Some(name), true).expect("named");
    let (a, b) = (find(b"StampA"), find(b"StampB"));
    let stamps = || {
        let layout = engine.layout().borrow();
        let layout = layout.as_ref().expect("layout");
        (layout.subtree_stamp(a), layout.subtree_stamp(b))
    };
    let (a0, b0) = stamps();
    assert_eq!(stamps(), (a0, b0), "a read changes no stamp");
    lua.load(r#"game:GetService("CoreGui").StampA.StampInner.Size = UDim2.fromOffset(10, 20)"#).set_environment(env).exec().expect("write");
    let (a1, b1) = stamps();
    assert!(a1 > a0, "a descendant's write stamps its ScreenGui: {a0} -> {a1}");
    assert_eq!(b1, b0, "another ScreenGui's stamp stays");
}
