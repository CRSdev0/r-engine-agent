//! The style classes' data through the script API and the blobs a model file holds them in. The bytes are a 0.747 client's
//! (tests/data/styles/styles.rbxm: SerializationService's model of a folder of style instances, what
//! tools/parity's style probes' spec calls styles.rbxm).

use std::{path::Path, rc::Rc};

use mlua::prelude::*;

use super::codec::{self, Held, Transition};
use crate::{
    Engine, Options, Reflection,
    lua::{self as engine_lua, globals::CallOutcome},
    scheduler,
    value::Value,
};

fn start() -> (Lua, Rc<Engine>) {
    let engine = Engine::new(Options::default()).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    (lua, engine)
}

/// Runs `source` as a script, then the clock to `until`: the output lines ("kind: message")
fn run_in(lua: &Lua, engine: &Rc<Engine>, source: &str, until: f64) -> Vec<String> {
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(lua, engine, script).expect("environment");
    let function = lua.load(source).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(lua, engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("test script failed: {message}");
    }
    scheduler::run_until(lua, engine, until).unwrap();
    if let Err(message) = call.finish(lua, engine) {
        panic!("test script failed: {message}");
    }
    engine.state.borrow().output.entries.iter().map(|entry| format!("{}: {}", entry.kind, entry.message)).collect()
}

fn run(source: &str) -> Vec<String> {
    let (lua, engine) = start();
    run_in(&lua, &engine, source, 0.2)
}

fn model_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("styles").join("styles.rbxm")
}

/// Every style blob of the model file as the client wrote it (tests/data/styles/blobs.txt): (class, name, property, bytes)
fn model_blobs() -> Vec<(String, String, String, Vec<u8>)> {
    let text = std::fs::read_to_string(model_path().with_file_name("blobs.txt")).unwrap();
    let mut out = Vec::new();
    for line in text.lines().filter(|line| !line.starts_with('#') && !line.is_empty()) {
        let parts: Vec<&str> = line.split(' ').collect();
        let hex = parts[3];
        let bytes = (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect();
        out.push((parts[0].to_string(), parts[1].to_string(), parts[2].to_string(), bytes));
    }
    out
}

/// A client's blobs decode, and encode back to the same bytes: values of every type the model holds, a token, a name no class
/// has, the transitions with the default `*`, and a query's seven conditions.
#[test]
fn a_clients_blobs_decode_and_encode_back_byte_for_byte() {
    let reflection = Reflection::shared().unwrap();
    let blobs = model_blobs();
    assert_eq!(blobs.iter().filter(|(_, _, property, _)| property == "PropertiesSerialize").count(), 23);
    assert_eq!(blobs.iter().filter(|(_, _, property, _)| property == "ConditionsSerialize").count(), 2);
    for (class, name, property, bytes) in &blobs {
        if property == "PropertyTransitionsSerialize" {
            let transitions = codec::decode_transitions(bytes);
            assert_eq!(&codec::encode_transitions(&transitions), bytes, "{class} {name} {property}");
        } else {
            let table = codec::decode_table(&reflection, bytes);
            assert!(table.iter().all(|(_, held)| matches!(held, Held::Value(_))), "{class} {name}: {table:?}");
            assert_eq!(&codec::encode_table(&reflection, &table), bytes, "{class} {name} {property}");
        }
    }
    let find = |name: &str, property: &str| blobs.iter().find(|blob| blob.1 == name && blob.2 == property).map(|blob| blob.3.clone()).unwrap();
    let table = |name: &str| codec::decode_table(&reflection, &find(name, "PropertiesSerialize"));
    let shown = |name: &str| table(name).iter().map(|(key, held)| format!("{key}={held:?}")).collect::<Vec<_>>().join(",");
    assert_eq!(find("Empty", "PropertiesSerialize"), [0, 0, 0, 0]);
    assert!(table("Empty").is_empty());
    assert_eq!(shown("Num"), "BackgroundTransparency=Value(Number(0.5))");
    assert_eq!(shown("Int"), "ZIndex=Value(Number(3.0))");
    assert_eq!(shown("Tok"), "BackgroundColor3=Value(String(\"$Tok\"))");
    assert_eq!(shown("Content"), "ImageContent=Value(String(\"rbxassetid://123\"))");
    assert_eq!(shown("Nope"), "Nope=Value(Number(5.0))");
    let Held::Value(Value::EnumItem(item)) = &table("Enum")[0].1 else { panic!("{:?}", table("Enum")) };
    assert_eq!(reflection.enum_item_path(*item), "Enum.TextXAlignment.Left");
    let Held::Value(Value::Font(font)) = &table("Font")[0].1 else { panic!("{:?}", table("Font")) };
    assert_eq!(
        (&*font.family.to_str_lossy(), &*reflection.enum_item_info(font.weight).name, &*reflection.enum_item_info(font.style).name),
        ("rbxasset://fonts/families/Arial.json", "Bold", "Italic")
    );
    // (sorted by name: the blob's order)
    assert_eq!(table("Two").iter().map(|(key, _)| key.to_string()).collect::<Vec<_>>(), ["BackgroundTransparency", "LayoutOrder"]);
    assert_eq!(table("Seq").iter().map(|(key, _)| key.to_string()).collect::<Vec<_>>(), ["Color", "Transparency"]);
    // the transitions: none, one, the default
    assert_eq!(find("Num", "PropertyTransitionsSerialize"), [2, 0, 0, 0, 0, 0]);
    assert_eq!(
        codec::decode_transitions(&find("Trans", "PropertyTransitionsSerialize")),
        [("BackgroundTransparency".into(), Transition { time: 0.25, delay: 0.5, repeats: 2, style: 0, direction: 0, reverses: true })]
    );
    assert_eq!(
        codec::decode_transitions(&find("Trans2", "PropertyTransitionsSerialize")),
        [("*".into(), Transition { time: 0.3, delay: 0.0, repeats: 0, style: 3, direction: 1, reverses: false })]
    );
    let conditions = codec::decode_table(&reflection, &find("Q", "ConditionsSerialize"));
    assert_eq!(
        conditions.iter().map(|(key, _)| key.to_string()).collect::<Vec<_>>(),
        ["AspectRatioRange", "MaxSize", "MinSize", "PreferredInput", "PreferredTextSize", "ReducedMotionEnabled", "ViewportDisplaySize"]
    );
    // a cut or foreign blob holds what parses whole
    let bytes = find("Two", "PropertiesSerialize");
    assert_eq!(codec::decode_table(&reflection, &bytes[..bytes.len() - 3]).len(), 1);
    assert!(codec::decode_table(&reflection, &[]).is_empty() && codec::decode_transitions(&[1]).is_empty());
    let mut foreign = vec![1, 0, 0, 0, 1, 0, 0, 0, b'A', 0x7f];
    foreign.extend_from_slice(&[1, 2, 3]);
    assert!(codec::decode_table(&reflection, &foreign).is_empty());
    // a model r-engine writes (a recording's scene) holds the transitions as the client's bytes (a BinaryString in rbx-dom's database
    // 741). It leaves the rule's values out: rbx-dom files them as StyleRule.Properties, attributes it writes under the name
    // PropertiesSerialize, which the engine holds as the client's bytes (a BinaryString there would fail the whole file)
    let engine = Engine::new(Options::default()).expect("engine");
    let transitions = find("Trans", "PropertyTransitionsSerialize");
    let written = |bytes: &[u8]| Value::String(crate::value::Str::new(bytes));
    let serialized = crate::record::encode::serialized_properties("StyleRule");
    let rule_class = engine.reflection.class_id("StyleRule").unwrap();
    assert!(!serialized.iter().any(|(name, _)| *name == "PropertiesSerialize"));
    assert!(serialized.iter().any(|(name, _)| *name == "Properties"));
    assert!(engine.reflection.name_id("Properties").and_then(|name| engine.reflection.class_property(rule_class, name)).is_none());
    let (_, binary) = serialized.iter().find(|(name, _)| *name == "PropertyTransitionsSerialize").expect("rbx-dom's descriptor");
    let mut dom = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("Folder"));
    let root = dom.root_ref();
    let rule = dom.insert(
        root,
        rbx_dom_weak::InstanceBuilder::new("StyleRule")
            .with_property("PropertyTransitionsSerialize", crate::record::encode::to_variant(&engine, &written(&transitions), binary, &|_| None).unwrap()),
    );
    let mut file = Vec::new();
    rbx_binary::to_writer(&mut file, &dom, &[rule]).unwrap();
    let (read, _) = crate::project::decode_model(&file).unwrap();
    let copy = read.get_by_ref(read.root().children()[0]).unwrap();
    let back = copy.properties.get(&rbx_dom_weak::ustr("PropertyTransitionsSerialize")).and_then(|variant| crate::value::from_dom(&reflection, variant));
    assert!(matches!(&back, Some(Value::String(held)) if held.as_bytes() == &transitions[..]), "{back:?}");
    // an enum the engine does not know is kept as its bytes and written back as read
    let mut unknown = vec![1, 0, 0, 0, 1, 0, 0, 0, b'A', 0x15, 4, 0, 0, 0];
    unknown.extend_from_slice(b"Nope");
    unknown.extend_from_slice(&[7, 0, 0, 0]);
    let table = codec::decode_table(&reflection, &unknown);
    assert!(matches!(table[0].1, Held::Raw(0x15, _)));
    assert_eq!(codec::encode_table(&reflection, &table), unknown);
}

/// A model file's rules reach the engine as their blobs: a script reads their values, transitions and conditions, the sheet's list
/// is by Priority then the file's order, its derive is listed, and a clone carries all of it.
#[test]
fn a_model_files_style_instances_read_as_a_client_reads_them() {
    let (lua, engine) = start();
    let loaded = crate::project::load_model(&engine, &model_path()).expect("model");
    // (each blob is the bytes the client wrote, through rbx-dom, which reads PropertiesSerialize as attributes)
    {
        let state = engine.state.borrow();
        let blobs = model_blobs();
        let mut seen = 0;
        for node in state.dom.descendants(loaded[0]) {
            let instance = state.dom.at(node);
            for (class, name, property, bytes) in &blobs {
                if *engine.reflection.class(instance.class).name == **class && &*instance.name.to_str_lossy() == name {
                    let stored = state.dom.raw_get(node, engine.reflection.name_id(property).unwrap());
                    assert!(matches!(stored, Some(Value::String(held)) if held.as_bytes() == &bytes[..]), "{class} {name} {property}: {stored:?}");
                    seen += 1;
                }
            }
        }
        assert_eq!(seen, blobs.len());
    }
    let holder = engine_lua::instance_value(&lua, &engine, loaded[0]).unwrap();
    engine.lua.borrow().shared.as_ref().unwrap().raw_set("__styles", holder).unwrap();
    let output = run_in(
        &lua,
        &engine,
        r#"
        local Folder = __styles
        local Sheet = Folder.Sheet
        local Names = {}
        for _, Rule in Sheet:GetStyleRules() do
            table.insert(Names, Rule.Name)
        end
        print(table.concat(Names, ","))
        local function Show(T)
            local Out = {}
            for K, V in T do
                table.insert(Out, K .. "=" .. typeof(V) .. ":" .. tostring(V))
            end
            table.sort(Out)
            return table.concat(Out, ";")
        end
        print(Show(Sheet.Num:GetProperties()), Show(Sheet.Font:GetProperties()), Show(Sheet.Seq:GetProperties()))
        print(Show(Sheet.Trans:GetPropertyTransitions()), tostring(Sheet.Trans2:GetDefaultPropertyTransition()), Show(Sheet.Trans2:GetPropertyTransitions()))
        print(Show(Folder.Frame.Q:GetConditions()))
        print(#Sheet:GetDerives(), Folder.StyleDerive.StyleSheet == Sheet, Folder.StyleDerive.Priority, Folder.StyleLink.StyleSheet == Sheet)
        local Copy = Sheet:Clone()
        print(#Copy:GetStyleRules(), Show(Copy.Num:GetProperties()), Copy.Parent, #Copy:FindFirstChild("Parent"):GetStyleRules())
        "#,
        0.1,
    );
    let printed: Vec<&str> = output.iter().map(|line| line.strip_prefix("print: ").unwrap_or(line)).collect();
    assert_eq!(printed[0], "Empty,Num,Int,Bool,Str,Tok,Color,UDim2,UDim,Vector2,Enum,Font,Two,Seq,Content,Image,Rect,Nope,Trans,Trans2,Parent,Prio");
    assert_eq!(
        printed[1],
        "BackgroundTransparency=number:0.5 FontFace=Font:Font { Family = rbxasset://fonts/families/Arial.json, Weight = Bold, Style = Italic } Color=ColorSequence:0 1 0 0 0 1 0 0 1 0 ;Transparency=NumberSequence:0 0 0 1 1 0 "
    );
    assert_eq!(
        printed[2],
        "BackgroundTransparency=TweenInfo:Time:0.25 DelayTime:0.5 RepeatCount:2 Reverses:True EasingDirection:In EasingStyle:Linear Time:0.3 DelayTime:0 RepeatCount:0 Reverses:False EasingDirection:Out EasingStyle:Quad *=TweenInfo:Time:0.3 DelayTime:0 RepeatCount:0 Reverses:False EasingDirection:Out EasingStyle:Quad"
    );
    assert_eq!(
        printed[3],
        "AspectRatioRange=NumberRange:1 2 ;MaxSize=Vector2:800, 600;MinSize=Vector2:100, 50;PreferredInput=EnumItem:Enum.PreferredInput.Touch;PreferredTextSize=EnumItem:Enum.PreferredTextSize.Large;ReducedMotionEnabled=boolean:true;ViewportDisplaySize=EnumItem:Enum.DisplaySize.Medium"
    );
    assert_eq!(printed[4], "0 true 2 true");
    assert_eq!(printed[5], "22 BackgroundTransparency=number:0.5 nil 1", "{output:?}");
    assert!(output.iter().all(|line| line.starts_with("print: ")), "{output:?}");
}

/// The rule lists: Priority then entry; a Folder in the sheet passes its rules through and brings them in with it; a rule under a
/// link is in no list; StyleRulesChanged fires once for each rule in or out and for a listed rule's new Priority, and once for a
/// SetStyleRules call that moved rules; SetStyleRules' rules that were in the list stay children out of it; SetDerives makes new
/// derives.
#[test]
fn rule_lists_follow_priority_entry_and_folders() {
    let output = run(
        r#"
        local Sheet = Instance.new("StyleSheet")
        local Changes = 0
        Sheet.StyleRulesChanged:Connect(function() Changes += 1 end)
        local function Names(List)
            local Out = {}
            for _, I in List do table.insert(Out, I.Name .. "/" .. I.Priority) end
            return table.concat(Out, ",")
        end
        local function R(Name, Parent)
            local Rule = Instance.new("StyleRule")
            Rule.Name = Name
            Rule.Parent = Parent
            return Rule
        end
        local A, B = R("A", Sheet), R("B", Sheet)
        local Folder = Instance.new("Folder")
        local C = R("C", Folder)
        local D = R("D", Folder)
        Folder.Parent = Sheet
        task.wait()
        print("folder in", Names(Sheet:GetStyleRules()), Changes)
        A.Priority = 2
        task.wait()
        print("A at 2", Names(Sheet:GetStyleRules()), Changes)
        B.Parent = nil
        B.Parent = Folder
        print("B into the folder", Names(Sheet:GetStyleRules()))
        Folder.Parent = nil
        task.wait()
        print("folder out", Names(Sheet:GetStyleRules()), Changes)
        local Link = Instance.new("StyleLink")
        Link.Parent = Sheet
        R("E", Link)
        print("under a link", Names(Sheet:GetStyleRules()))
        Changes = 0
        Sheet:SetStyleRules({ A, R("F") })
        task.wait()
        print("set", Names(Sheet:GetStyleRules()), "children", #Sheet:GetChildren(), Changes)
        print("nested", Names(A:GetStyleRules()), #R("G", A).Parent:GetStyleRules())
        local Base = Instance.new("StyleSheet")
        Base.Name = "Base"
        Sheet:SetDerives({ Base, Base })
        local Derived = {}
        for _, Derive in Sheet:GetDerives() do table.insert(Derived, Derive.Name) end
        local Priorities = {}
        for _, Child in Sheet:GetChildren() do if Child:IsA("StyleDerive") then table.insert(Priorities, Child.Name .. "/" .. Child.Priority) end end
        print("derives", table.concat(Derived, ","), table.concat(Priorities, ","), #Sheet:GetChildren())
        "#,
    );
    assert_eq!(
        output,
        [
            "print: folder in A/0,B/0,C/0,D/0 4",
            "print: A at 2 B/0,C/0,D/0,A/2 5",
            "print: B into the folder C/0,D/0,B/0,A/2",
            "print: folder out A/2 10",
            "print: under a link A/2",
            "print: set F/1 children 3 1",
            "print: nested  1",
            "print: derives Base,Base StyleDerive/0,StyleDerive/1 5",
        ]
    );
}

/// SetProperty keeps names and values as given and drops what a blob cannot hold with a warning; the transitions and the
/// conditions keep what they can; each blob is the instance's own stored value.
#[test]
fn rule_values_transitions_and_conditions_are_kept_as_given() {
    let (lua, engine) = start();
    let output = run_in(
        &lua,
        &engine,
        r#"
        local Rule = Instance.new("StyleRule")
        Rule:SetProperty("BackgroundColor3", BrickColor.new("Bright red"))
        Rule:SetProperty(5, "$Token")
        Rule:SetProperty("Parent", workspace)
        Rule:SetProperty("Size", {})
        Rule:SetProperty("Position", Ray.new(Vector3.zero, Vector3.one))
        print(Rule:GetProperty("BackgroundColor3"), Rule:GetProperty("5"), Rule:GetProperty("Parent"), Rule:GetProperty("Size"))
        Rule:SetProperty("5", nil)
        local N = 0
        for _ in Rule:GetProperties() do N += 1 end
        print(N)
        Rule:SetPropertyTransition("Size", TweenInfo.new(0.5, Enum.EasingStyle.Sine))
        Rule:SetPropertyTransition("Size", 3)
        Rule:SetDefaultPropertyTransition(TweenInfo.new(1))
        Rule:SetPropertyTransitions({ Rotation = TweenInfo.new(2), Size = "x" })
        local Names = {}
        for K in Rule:GetPropertyTransitions() do table.insert(Names, K) end
        print(table.concat(Names, ","), Rule:GetDefaultPropertyTransition())
        local Q = Instance.new("StyleQuery")
        Q:SetCondition("MinSize", Vector2.new(1, 2))
        Q:SetCondition("Nope", 1)
        Q:SetCondition("MaxSize", workspace)
        print(Q:GetCondition("MinSize"), Q:GetCondition("Nope"), Q:GetCondition("MaxSize"))
        Rule.Name, Q.Name = "KeptRule", "KeptQuery"
        Rule.Parent, Q.Parent = workspace, workspace
        "#,
        0.1,
    );
    assert_eq!(
        output,
        [
            "warn: Type `Instance` is not supported as a StyleRule property value",
            "warn: Type `Array` is not supported as a StyleRule property value",
            "warn: Type `Ray` is not supported as a StyleRule property value",
            "print: Bright red $Token nil nil",
            "print: 1",
            "print: Rotation nil",
            "warn: Type `Instance` is not supported as a StyleQuery condition value",
            "print: 1, 2 nil nil",
        ]
    );
    let state = engine.state.borrow();
    let named = |name: &str| state.dom.descendants(engine.world().game).into_iter().find(|&node| &*state.dom.at(node).name.to_str_lossy() == name).unwrap();
    let (rule, query) = (named("KeptRule"), named("KeptQuery"));
    let reflection = &engine.reflection;
    let names = state.styles.names.unwrap();
    let Some(Value::String(bytes)) = state.dom.raw_get(rule, names.properties) else { panic!("no blob") };
    assert_eq!(bytes.as_bytes(), codec::encode_table(reflection, &super::properties(&state, reflection, rule)));
    assert_eq!(super::properties(&state, reflection, rule).len(), 1);
    let transitions = super::transitions(&state, rule);
    // (SetPropertyTransitions replaced the default too)
    assert_eq!(transitions.iter().map(|(name, _)| name.to_string()).collect::<Vec<_>>(), ["Rotation"]);
    assert_eq!(super::conditions(&state, reflection, query).len(), 1);
}

fn start_play() -> (Lua, Rc<Engine>) {
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    (lua, engine)
}

/// The instance named `name` in the DataModel
fn named(engine: &Engine, name: &str) -> crate::InstanceId {
    let state = engine.state.borrow();
    state.dom.descendants(engine.world().game).into_iter().find(|&node| &*state.dom.at(node).name.to_str_lossy() == name).unwrap()
}

/// A run with no StyleLink notes nothing for a pass and styles nothing: renames, tags, moves and a rule's writes leave the pass's
/// sets empty and the store too (the cost goal: a run without styles pays a branch a hook and a count a frame); a rule's Selector
/// and moves are noted for its SelectorError alone, which a client sets with no link anywhere.
#[test]
fn a_run_with_no_link_runs_no_pass() {
    let (lua, engine) = start_play();
    let output = run_in(
        &lua,
        &engine,
        r#"
        local F = Instance.new("Frame")
        F.Parent = workspace
        for Index = 1, 10 do
            F.Name = "F" .. Index
            F:AddTag("T" .. Index)
            F.Parent = if Index % 2 == 0 then nil else workspace
            task.wait()
        end
        local Sheet = Instance.new("StyleSheet")
        local Rule = Instance.new("StyleRule")
        Rule.Selector = "Frame"
        Rule:SetProperty("BackgroundTransparency", 0.5)
        Rule.Parent = Sheet
        local Bad = Instance.new("StyleRule")
        Bad.Selector = "Frame Frame"
        Bad.Parent = Sheet
        Sheet.Parent = workspace
        task.wait()
        print(F:GetStyled("BackgroundTransparency"), Rule.SelectorError, Bad.SelectorError)
        "#,
        0.5,
    );
    assert_eq!(output, ["print: 0  Matching more than one class on the same element is impossible"]);
    let state = engine.state.borrow();
    let pass = &state.styles.pass;
    assert!(!pass.live && pass.calm() && pass.store.is_empty() && pass.cascades.is_empty());
    // (the styles' property hook is a keyed one: a write of another property calls nothing of it)
    let hooks = engine.hooks.borrow();
    for name in ["Priority", "Name", "Selector", "PropertiesSerialize", "StyleSheet", "Interactable", "GuiState"] {
        assert_ne!(hooks.property_mask_for(engine.reflection.name_id(name).unwrap()), 0, "{name} is not keyed");
    }
}

/// `styles::styled` gives a layer what GetStyled reads where a style gives it, and nothing where the own value differs from the
/// default; the pass tells the property hooks of each styled value it changes, with `State::styled_write` raised and the new
/// value readable there, and fires no Changed.
#[test]
fn a_layer_reads_styled_values_and_hears_them_change() {
    let (lua, engine) = start_play();
    type Heard = Vec<(crate::InstanceId, crate::NameId, bool, Option<f64>)>;
    let heard: Rc<std::cell::RefCell<Heard>> = Rc::default();
    {
        let heard = heard.clone();
        engine.hooks.borrow_mut().property_changed.push(Box::new(move |state, id, name| {
            let styled = super::styled(state, id, name).and_then(Value::as_number);
            heard.borrow_mut().push((id, name, state.styled_write, styled));
        }));
    }
    let output = run_in(
        &lua,
        &engine,
        r##"
        local Gui = Instance.new("ScreenGui")
        local F = Instance.new("Frame")
        F.Name = "Styled"
        F.Parent = Gui
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = Gui
        local Rule = Instance.new("StyleRule")
        Rule.Selector = "#Styled"
        Rule:SetProperty("BackgroundTransparency", 0.5)
        Rule.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        F.Changed:Connect(function(Name) print("Changed", Name) end)
        task.wait()
        task.wait()
        print(F:GetStyled("BackgroundTransparency"), F.BackgroundTransparency)
        "##,
        0.2,
    );
    assert_eq!(output, ["print: 0.5 0"]);
    let frame = named(&engine, "Styled");
    let name = crate::K::BackgroundTransparency as crate::NameId;
    {
        let state = engine.state.borrow();
        assert_eq!(super::styled(&state, frame, name).and_then(Value::as_number), Some(0.5));
        assert_eq!(super::styled(&state, frame, crate::K::BackgroundColor3 as crate::NameId).map(|_| ()), None);
    }
    let styled: Vec<_> = heard.borrow().iter().filter(|(id, _, styled, _)| *id == frame && *styled).map(|&(_, name, _, value)| (name, value)).collect();
    assert_eq!(styled, [(name, Some(0.5))]);
    // (an own value that differs from the default: the layer reads it, not the style)
    crate::lua::instance::set_property(&engine, frame, name, Value::Number(0.25));
    assert_eq!(super::styled(&engine.state.borrow(), frame, name).map(|_| ()), None);
}

/// A GUI in CoreGui is styled as one under the Workspace is, and one in ReplicatedStorage is not (a 0.747 playing client at
/// identity 8 and Studio 0.749's edit session alike, where a story host mounts a story: tools/parity/probes/style_edit_places.luau).
/// A game script has no CoreGui: engine code makes it and moves the first GUI into it.
#[test]
fn a_gui_in_core_gui_is_styled() {
    let (lua, engine) = start_play();
    let output = run_in(
        &lua,
        &engine,
        r##"
        local function Case(Name)
            local Gui = Instance.new("ScreenGui")
            Gui.Name = Name
            local Root = Instance.new("Frame")
            Root.Parent = Gui
            local Sheet = Instance.new("StyleSheet")
            Sheet.Parent = Root
            local Rule = Instance.new("StyleRule")
            Rule.Selector = ".Box"
            Rule:SetProperty("BackgroundTransparency", 0.5)
            Rule.Parent = Sheet
            local Link = Instance.new("StyleLink")
            Link.StyleSheet = Sheet
            Link.Parent = Root
            local A = Instance.new("Frame")
            A.Name = Name .. "A"
            A:AddTag("Box")
            A.Parent = Root
            Gui.Parent = game:GetService("ReplicatedStorage")
        end
        Case("Core")
        Case("Stored")
        "##,
        0.1,
    );
    assert!(output.is_empty(), "{output:?}");
    let game = engine.world().game;
    let core = crate::services::studio_view::get(&engine, game, "CoreGui").ok().expect("CoreGui");
    crate::lua::instance::set_parent(&engine, named(&engine, "Core"), Some(core)).ok().expect("moved");
    frames(&lua, &engine, 3);
    let name = crate::K::BackgroundTransparency as crate::NameId;
    let state = engine.state.borrow();
    assert_eq!(super::styled(&state, named(&engine, "CoreA"), name).and_then(Value::as_number), Some(0.5));
    assert_eq!(super::styled(&state, named(&engine, "StoredA"), name).map(|_| ()), None);
}

/// Steps the engine `frames` frames of 1/60 s
fn frames(lua: &Lua, engine: &Rc<Engine>, frames: u32) {
    for _ in 0..frames {
        scheduler::step(lua, engine, Some(1.0 / 60.0)).unwrap();
    }
}

/// `styles::pseudo` gives a layer the pseudo-instances a rule's `::Class` makes, each with its styled values (a UICorner's
/// CornerRadius as its four corners), and the property hooks hear each change with `State::styled_pseudo` its class (`Parent`
/// where one is made or goes); GetStyled reads them through its selector.
#[test]
fn a_layer_reads_pseudo_instances_and_hears_them_change() {
    let (lua, engine) = start_play();
    let heard: Rc<std::cell::RefCell<Vec<(crate::InstanceId, crate::NameId, Option<crate::ClassId>)>>> = Rc::default();
    {
        let heard = heard.clone();
        engine.hooks.borrow_mut().property_changed.push(Box::new(move |state, id, name| {
            if state.styled_write {
                heard.borrow_mut().push((id, name, state.styled_pseudo));
            }
        }));
    }
    let output = run_in(
        &lua,
        &engine,
        r##"
        local Gui = Instance.new("ScreenGui")
        local A = Instance.new("Frame")
        A.Name = "A"
        A.Parent = Gui
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = Gui
        local Corner = Instance.new("StyleRule")
        Corner.Name = "Corner"
        Corner.Selector = "#A::UICorner"
        Corner:SetProperty("CornerRadius", UDim.new(0, 9))
        Corner.Parent = Sheet
        local Stroke = Instance.new("StyleRule")
        Stroke.Selector = "Frame::UIStroke"
        Stroke:SetProperty("Thickness", 3)
        Stroke.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        task.wait()
        task.wait()
        print(A:GetStyled("CornerRadius", "::UICorner"), A:GetStyled("TopRightRadius", "::UICorner"), A:GetStyled("Thickness", "::UIStroke"), #A:GetChildren())
        "##,
        0.2,
    );
    assert_eq!(output, ["print: 0, 9 0, 9 3 0"]);
    let a = named(&engine, "A");
    let reflection = &engine.reflection;
    let (corner, stroke) = (reflection.class_id("UICorner").unwrap(), reflection.class_id("UIStroke").unwrap());
    {
        let state = engine.state.borrow();
        let pseudo = super::pseudo(&state, a);
        assert_eq!(pseudo.iter().map(|p| p.class).collect::<Vec<_>>(), {
            let mut classes = vec![corner, stroke];
            classes.sort_unstable();
            classes
        });
        let held = pseudo.iter().find(|p| p.class == corner).unwrap();
        for name in ["TopLeftRadius", "TopRightRadius", "BottomLeftRadius", "BottomRightRadius"] {
            assert!(matches!(held.get(reflection.name_id(name).unwrap()), Some(Value::UDim(radius)) if radius.offset == 9), "{name}");
        }
        assert!(super::pseudo(&state, named(&engine, "Corner")).is_empty());
    }
    let parent = crate::K::Parent as crate::NameId;
    let made: Vec<_> = heard.borrow().iter().filter(|(id, name, of)| *id == a && *name == parent && of.is_some()).map(|&(_, _, of)| of.unwrap()).collect();
    assert_eq!(made.len(), 2, "each pseudo-instance's making: {:?}", heard.borrow());
    heard.borrow_mut().clear();
    // (the stroke goes when no rule makes it: a layer hears its Parent)
    let rule = named(&engine, "Corner");
    crate::lua::instance::set_property(&engine, rule, reflection.name_id("Selector").unwrap(), Value::String("#Nope::UICorner".into()));
    frames(&lua, &engine, 2);
    assert!(heard.borrow().iter().any(|&(id, name, of)| id == a && name == parent && of == Some(corner)));
    assert!(super::pseudo(&engine.state.borrow(), a).iter().all(|p| p.class != corner));
}

/// A StyleQuery compares the AbsoluteSize a layer stores and tells the pass of (`styles::size_changed`): plain r-engine's 0 x 0 holds
/// no MinSize; a size the layer gives makes it active at the next pass, and the styles it gates follow a pass later.
#[test]
fn a_layer_feeds_the_sizes_queries_compare() {
    let (lua, engine) = start_play();
    let output = run_in(
        &lua,
        &engine,
        r##"
        local Gui = Instance.new("ScreenGui")
        local F = Instance.new("Frame")
        F.Name = "F"
        F.Parent = Gui
        local Q = Instance.new("StyleQuery")
        Q.Name = "Wide"
        Q:SetCondition("MinSize", Vector2.new(100, 50))
        Q.Parent = F
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = Gui
        local Rule = Instance.new("StyleRule")
        Rule.Selector = "@Wide"
        Rule:SetProperty("BackgroundTransparency", 0.75)
        Rule.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        task.wait()
        task.wait()
        print(Q.IsActive, F:GetStyled("BackgroundTransparency"))
        "##,
        0.2,
    );
    assert_eq!(output, ["print: false 0"]);
    let (f, q) = (named(&engine, "F"), named(&engine, "Wide"));
    let active = |engine: &Engine| engine.state.borrow().dom.raw_get(q, engine.reflection.name_id("IsActive").unwrap()).and_then(Value::as_bool) == Some(true);
    let styled = |engine: &Engine| super::styled(&engine.state.borrow(), f, crate::K::BackgroundTransparency as crate::NameId).and_then(Value::as_number);
    // (nothing calls it: the query stays as it was, frame after frame)
    frames(&lua, &engine, 3);
    assert!(!active(&engine));
    {
        let mut state = engine.state.borrow_mut();
        crate::instance::raw_set_silent(&mut state, &engine.reflection, f, crate::K::AbsoluteSize as crate::NameId, Value::Vector2(rbx_dom_weak::types::Vector2::new(150.0, 60.0)));
        super::size_changed(&mut state, f);
    }
    frames(&lua, &engine, 1);
    assert!(active(&engine), "active at the pass after the size");
    assert_eq!(styled(&engine), None, "the gated style a pass later");
    frames(&lua, &engine, 1);
    assert_eq!(styled(&engine), Some(0.75));
    assert!(engine.state.borrow().styles.queries.calm());
}

/// A transition steps at each pass while it runs, and only then: once it ends the pass is calm again.
#[test]
fn a_transition_steps_only_while_it_runs() {
    let (lua, engine) = start_play();
    let output = run_in(
        &lua,
        &engine,
        r##"
        local Gui = Instance.new("ScreenGui")
        local F = Instance.new("Frame")
        F.Name = "F"
        F.Parent = Gui
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = Gui
        local Rule = Instance.new("StyleRule")
        Rule.Name = "Rule"
        Rule.Selector = "#F"
        Rule:SetProperty("BackgroundTransparency", 0)
        Rule:SetPropertyTransition("BackgroundTransparency", TweenInfo.new(0.1, Enum.EasingStyle.Linear))
        Rule.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        task.wait(0.05)
        Rule:SetProperty("BackgroundTransparency", 1)
        "##,
        0.01,
    );
    assert!(output.is_empty(), "{output:?}");
    let f = named(&engine, "F");
    let read = |engine: &Engine| super::styled(&engine.state.borrow(), f, crate::K::BackgroundTransparency as crate::NameId).and_then(Value::as_number).unwrap_or(0.0);
    let mut seen = Vec::new();
    for _ in 0..14 {
        frames(&lua, &engine, 1);
        seen.push((read(&engine) * 1000.0).round() / 1000.0);
    }
    let moved: Vec<f64> = seen.iter().copied().skip_while(|&value| value == 0.0).collect();
    assert_eq!(&moved[..7], [0.167, 0.333, 0.5, 0.667, 0.833, 1.0, 1.0], "6 frames of 1/60 s from the pass that took the change: {seen:?}");
    let state = engine.state.borrow();
    assert!(state.styles.pass.running.is_empty() && state.styles.pass.calm(), "nothing runs once it ends");
}

/// A StyleQuery is active with no StyleLink anywhere (measured, style_extras.luau), and a run with neither runs no pass.
#[test]
fn a_query_is_active_with_no_link() {
    let (lua, engine) = start_play();
    let output = run_in(
        &lua,
        &engine,
        r##"
        local Gui = Instance.new("ScreenGui")
        local F = Instance.new("Frame")
        F.Parent = Gui
        local Q = Instance.new("StyleQuery")
        Q.Parent = F
        local Changes = 0
        Q:GetPropertyChangedSignal("IsActive"):Connect(function() Changes += 1 end)
        Gui.Parent = workspace
        task.wait()
        task.wait()
        print(Q.IsActive, Changes)
        Q:Destroy()
        "##,
        0.2,
    );
    assert_eq!(output, ["print: true 1"]);
    let state = engine.state.borrow();
    assert!(!state.styles.pass.live && state.styles.pass.store.is_empty());
}

/// A device's queries (measured in Roblox 0.747 clients with `--device-input` keyboard and mouse, touch and gamepad on 1920 x
/// 1080, 844 x 390 and 1180 x 820 screens; tools/parity/probes/style_devices.luau the phone): PreferredInput's query of the
/// device's input holds, and ViewportDisplaySize reads Small on every screen (Studio's display-size API is off), Medium text
#[test]
fn a_devices_queries_hold_its_preferred_input() {
    use crate::client_profile::DeviceKind;
    let source = r##"
        local Gui = Instance.new("ScreenGui")
        local F = Instance.new("Frame")
        F.Parent = Gui
        local Queries = {}
        for _, Pair in { { "PreferredInput", Enum.PreferredInput }, { "ViewportDisplaySize", Enum.DisplaySize }, { "PreferredTextSize", Enum.PreferredTextSize } } do
            for _, Item in Pair[2]:GetEnumItems() do
                local Q = Instance.new("StyleQuery")
                Q.Name = Item.Name
                Q:SetCondition(Pair[1], Item)
                Q.Parent = F
                table.insert(Queries, Q)
            end
        end
        Gui.Parent = workspace
        task.wait()
        task.wait()
        local Active = {}
        for _, Q in Queries do
            if Q.IsActive then
                table.insert(Active, Q.Name)
            end
        end
        print(table.concat(Active, " "))
        Gui:Destroy()
        "##;
    let active = |kind: DeviceKind| {
        let mut options = Options { mode: "play".into(), ..Options::default() };
        options.profile.device.kind = Some(kind);
        let engine = Engine::new(options).expect("engine");
        let lua = Lua::new();
        engine_lua::start(&lua, &engine).expect("start");
        run_in(&lua, &engine, source, 0.2)
    };
    assert_eq!(active(DeviceKind::Desktop), ["print: KeyboardAndMouse Small Medium"]);
    assert_eq!(active(DeviceKind::Touch), ["print: Touch Small Medium"]);
    assert_eq!(active(DeviceKind::Phone), ["print: Touch Small Medium"]);
    assert_eq!(active(DeviceKind::Gamepad), ["print: Gamepad Small Medium"]);
}

/// The pass's host time for 5,000 instances restyled through one token (`cargo test --release -- --ignored --nocapture
/// restyling_5000`): the client takes about 1 us an instance (styling/probes/reference cost-1.txt); prints the median of 9.
/// A layer's input state, stored at `Phase::Input` (its input step), restyles at the frame's state pass after the PreRender
/// handlers: its Changed "GuiState" runs before the render-step bindings, which and RenderStepped read the styled value of
/// before, and StyledPropertiesChanged comes before Heartbeat (measured in a 0.747 client, native input, two
/// sessions: ST4b st4_order)
#[test]
fn a_layers_input_state_restyles_after_the_prerender_handlers() {
    let (lua, engine) = start_play();
    {
        // (a host's input step: stores Hover on the Frame named B once its attribute asks for it)
        let hook: crate::scheduler::PhaseHook = Rc::new(|_, engine, _| {
            let reflection = &engine.reflection;
            let (gui_state, hover) = (reflection.name_id("GuiState").unwrap(), reflection.enum_item("GuiState", "Hover").unwrap());
            let target = {
                let state = engine.state.borrow();
                state.dom.descendants(engine.world().game).into_iter().find(|&node| {
                    &*state.dom.at(node).name.to_str_lossy() == "B"
                        && state.dom.at(node).attribute(b"Hover").is_some_and(|value| matches!(value, Value::Bool(true)))
                        && !matches!(state.dom.raw_get(node, gui_state), Some(Value::EnumItem(item)) if *item == hover)
                })
            };
            if let Some(target) = target {
                let hooks = engine.hooks.borrow();
                crate::instance::raw_set(&mut engine.state.borrow_mut(), reflection, &hooks, target, gui_state, Value::EnumItem(hover));
            }
            Ok(())
        });
        engine.state.borrow_mut().sched.add_hook(scheduler::Phase::Input, hook);
    }
    let output = run_in(
        &lua,
        &engine,
        r#"
        local RunService = game:GetService("RunService")
        local Gui = Instance.new("ScreenGui")
        local B = Instance.new("TextButton")
        B.Name = "B"
        B.Parent = Gui
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = Gui
        local Rule = Instance.new("StyleRule")
        Rule.Selector = ":Hover"
        Rule:SetProperty("BackgroundTransparency", 0.25)
        Rule.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        local Log, Watch, Beats = {}, false, 0
        local function Note(Where)
            if Watch then
                table.insert(Log, string.format("%s %s/%g", Where, B.GuiState.Name, B:GetStyled("BackgroundTransparency")))
            end
        end
        RunService:BindToRenderStep("Probe", Enum.RenderPriority.First.Value, function() Note("bind") end)
        RunService.RenderStepped:Connect(function() Note("RS") end)
        B.StyledPropertiesChanged:Connect(function() Note("Styled") end)
        B.Changed:Connect(function(Name) if Name == "GuiState" then Note("GuiState") end end)
        RunService.Heartbeat:Connect(function()
            Note("HB")
            if Watch then
                Beats += 1
                if Beats == 2 then
                    Watch = false
                    print(table.concat(Log, ", "))
                end
            end
        end)
        task.wait()
        task.wait()
        Watch = true
        B:SetAttribute("Hover", true)
        "#,
        0.2,
    );
    // (the watch starts in a resumption, before that frame's Heartbeat handlers; the attribute is taken at the next frame's input)
    assert_eq!(output, ["print: HB Idle/0, GuiState Hover/0, bind Hover/0, RS Hover/0, Styled Hover/0.25, HB Hover/0.25"]);
}

/// A rule's Interactable false makes an object and the GuiObjects below it NonInteractable as its own would, with Changed
/// "GuiState" on each and the :NonInteractable style; the rule gone, they are Idle again (measured in a 0.747 client, two
/// sessions: ST4b st4_interact). A server alike (not measured: it has no state pass, its pass takes the flips' roots)
#[test]
fn a_styled_interactable_counts_for_gui_state() {
    for server in [false, true] {
        let engine = Engine::new(Options {
            mode: "play".into(),
            run_context: if server { crate::RunContext::Server } else { crate::RunContext::Client },
            ..Options::default()
        })
        .expect("engine");
        let lua = Lua::new();
        engine_lua::start(&lua, &engine).expect("start");
        styled_interactable_case(&lua, &engine, server);
    }
}

fn styled_interactable_case(lua: &Lua, engine: &Rc<Engine>, server: bool) {
    let output = run_in(
        &lua,
        &engine,
        r##"
        local Gui = Instance.new("ScreenGui")
        local S = Instance.new("TextButton")
        S.Name = "S"
        S.Parent = Gui
        local Kid = Instance.new("TextButton")
        Kid.Name = "Kid"
        Kid.Parent = S
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = Gui
        local function Rule(Selector, Name, Value)
            local R = Instance.new("StyleRule")
            R.Selector = Selector
            R:SetProperty(Name, Value)
            R.Parent = Sheet
            return R
        end
        Rule(":NonInteractable", "BackgroundTransparency", 0.75)
        local Off = Rule("#S", "Interactable", false)
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        for _, O in { S, Kid } do
            O.Changed:Connect(function(Name) print(O.Name .. "." .. Name .. "=" .. tostring(O[Name])) end)
        end
        Gui.Parent = workspace
        for _ = 1, 3 do task.wait() end
        print("on", S.Interactable, S:GetStyled("Interactable"), S.GuiState.Name, S:GetStyled("BackgroundTransparency"), Kid.GuiState.Name)
        Off.Parent = nil
        for _ = 1, 3 do task.wait() end
        print("off", S.Interactable, S:GetStyled("Interactable"), S.GuiState.Name, S:GetStyled("BackgroundTransparency"), Kid.GuiState.Name)
        "##,
        0.3,
    );
    assert_eq!(
        output,
        [
            "print: S.GuiState=Enum.GuiState.NonInteractable",
            "print: Kid.GuiState=Enum.GuiState.NonInteractable",
            "print: on true false NonInteractable 0.75 NonInteractable",
            "print: S.GuiState=Enum.GuiState.Idle",
            "print: Kid.GuiState=Enum.GuiState.Idle",
            "print: off true true Idle 0 Idle",
        ],
        "server: {server}"
    );
}

/// A host's input step for the tests: at each `Phase::Input`, stores on each object whose attribute `Want` names a state it did
/// not store yet that GuiState (`Flick`: Hover, then Idle again)
fn input_wants(engine: &Rc<Engine>) {
    let applied: Rc<std::cell::RefCell<rustc_hash::FxHashMap<crate::InstanceId, String>>> = Rc::default();
    let hook: crate::scheduler::PhaseHook = Rc::new(move |_, engine, _| {
        let reflection = &engine.reflection;
        let gui_state = reflection.name_id("GuiState").unwrap();
        let wants: Vec<(crate::InstanceId, String)> = {
            let state = engine.state.borrow();
            state
                .dom
                .descendants(engine.world().game)
                .into_iter()
                .filter_map(|node| match state.dom.at(node).attribute(b"Want") {
                    Some(Value::String(want)) => Some((node, want.to_str_lossy().into_owned())),
                    _ => None,
                })
                .collect()
        };
        for (id, want) in wants {
            if applied.borrow().get(&id) == Some(&want) {
                continue;
            }
            applied.borrow_mut().insert(id, want.clone());
            let states: Vec<&str> = if want == "Flick" { vec!["Hover", "Idle"] } else { vec![want.as_str()] };
            for name in states {
                let item = reflection.enum_item("GuiState", name).unwrap();
                let hooks = engine.hooks.borrow();
                crate::instance::raw_set(&mut engine.state.borrow_mut(), reflection, &hooks, id, gui_state, Value::EnumItem(item));
            }
        }
        Ok(())
    });
    engine.state.borrow_mut().sched.add_hook(scheduler::Phase::Input, hook);
}

/// A client's style signals come once a frame, after its state pass: an object the frame's pass restyled (a rule's value written
/// between frames) and the input's state restyled again fires one StyledPropertiesChanged, reading the frame's last values, and
/// the objects fire in tree order, not in the order their states were stored (measured in a 0.747 client: ST0 st_states, two
/// sessions; ST4b st4_interact)
#[test]
fn a_frames_style_signals_come_once_an_object_after_the_state_pass_in_tree_order() {
    let (lua, engine) = start_play();
    input_wants(&engine);
    let output = run_in(
        &lua,
        &engine,
        r##"
        local RunService = game:GetService("RunService")
        local Gui = Instance.new("ScreenGui")
        -- (made N1 to N4, in the tree N4 to N1)
        local Buttons = {}
        for I = 1, 4 do
            local B = Instance.new("TextButton")
            B.Name = "N" .. I
            Buttons[I] = B
        end
        for I = 4, 1, -1 do
            Buttons[I].Parent = Gui
        end
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = Gui
        local function Rule(Selector, Name, Value)
            local R = Instance.new("StyleRule")
            R.Selector = Selector
            R:SetProperty(Name, Value)
            R.Parent = Sheet
            return R
        end
        Rule(":Hover", "BackgroundTransparency", 0.25)
        local Border = Rule("TextButton", "BorderSizePixel", 2)
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        for _ = 1, 3 do task.wait() end
        for _, O in Buttons do
            O.StyledPropertiesChanged:Connect(function()
                print(O.Name, O.GuiState.Name, O:GetStyled("BackgroundTransparency"), O:GetStyled("BorderSizePixel"))
            end)
        end
        local Watch = true
        RunService.RenderStepped:Connect(function()
            if Watch then
                Watch = false
                print("RS")
            end
        end)
        -- (one frame: the rule's value for the frame's pass, the states for the input after it)
        Border:SetProperty("BorderSizePixel", 5)
        for _, O in Buttons do
            O:SetAttribute("Want", "Hover")
        end
        print("frame")
        task.wait()
        task.wait()
        print("done")
        "##,
        0.3,
    );
    let from = output.iter().position(|line| line == "print: frame").expect("the frame");
    assert_eq!(
        output[from..],
        [
            "print: frame",
            "print: RS",
            "print: N4 Hover 0.25 5",
            "print: N3 Hover 0.25 5",
            "print: N2 Hover 0.25 5",
            "print: N1 Hover 0.25 5",
            "print: done",
        ]
    );
}

/// A state the input stores and puts back before the state pass restyles nothing: its two Changed "GuiState" fire, no
/// StyledPropertiesChanged (measured in a 0.747 client, ST0 st_states: a script's selection a keyboard-and-mouse client
/// dropped at once)
#[test]
fn a_state_put_back_before_the_state_pass_restyles_nothing() {
    let (lua, engine) = start_play();
    input_wants(&engine);
    let output = run_in(
        &lua,
        &engine,
        r##"
        local Gui = Instance.new("ScreenGui")
        local B = Instance.new("TextButton")
        B.Name = "B"
        B.Parent = Gui
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = Gui
        local Rule = Instance.new("StyleRule")
        Rule.Selector = ":Hover"
        Rule:SetProperty("BackgroundTransparency", 0.25)
        Rule.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        B:SetAttribute("Want", "Idle")
        for _ = 1, 3 do task.wait() end
        B.Changed:Connect(function(Name) if Name == "GuiState" then print("Changed", B.GuiState.Name) end end)
        B.StyledPropertiesChanged:Connect(function() print("Styled", B:GetStyled("BackgroundTransparency")) end)
        B:SetAttribute("Want", "Flick")
        for _ = 1, 3 do task.wait() end
        B:SetAttribute("Want", "Hover")
        for _ = 1, 3 do task.wait() end
        "##,
        0.4,
    );
    assert_eq!(output, ["print: Changed Idle", "print: Changed Idle", "print: Changed Hover", "print: Styled 0.25"]);
}

#[test]
#[ignore]
fn restyling_5000_instances() {
    let (lua, engine) = start_play();
    let output = run_in(
        &lua,
        &engine,
        r#"
        local Gui = Instance.new("ScreenGui")
        for Index = 1, 5000 do
            local L = Instance.new("TextLabel")
            L.Name = "L" .. Index
            L.Parent = Gui
        end
        local Sheet = Instance.new("StyleSheet")
        Sheet:SetAttribute("T", 0.5)
        Sheet.Parent = Gui
        local Rule = Instance.new("StyleRule")
        Rule.Selector = "TextLabel"
        Rule:SetProperty("BackgroundTransparency", "$T")
        Rule.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        task.wait()
        task.wait()
        print(Gui.L1:GetStyled("BackgroundTransparency"))
        "#,
        0.1,
    );
    assert_eq!(output, ["print: 0.5"]);
    let sheet = named(&engine, "StyleSheet");
    let mut times = Vec::new();
    for round in 0..9 {
        crate::lua::instance::set_attribute(&engine, sheet, crate::value::Str::from("T"), Value::Number(0.25 + round as f64 / 100.0));
        let start = std::time::Instant::now();
        super::pass(&engine);
        times.push(start.elapsed().as_secs_f64());
        // (the labels and their ScreenGui, whose AutoLocalize and SelectionGroup take styles)
        assert_eq!(engine.state.borrow().styles.pass.store.len(), 5001);
    }
    times.sort_by(f64::total_cmp);
    let calm = {
        let start = std::time::Instant::now();
        super::pass(&engine);
        start.elapsed().as_secs_f64()
    };
    println!("restyling 5000: median {:.3} ms ({:.3} us an instance), a calm pass {:.1} us", times[4] * 1e3, times[4] * 1e6 / 5000.0, calm * 1e6);
}

/// The pass's host time with 1,000 transitions running, one per Frame (`cargo test --release -- --ignored --nocapture
/// stepping_1000`): prints the median of 9 passes that step them, and a calm pass after they end.
#[test]
#[ignore]
fn stepping_1000_transitions() {
    let (lua, engine) = start_play();
    let output = run_in(
        &lua,
        &engine,
        r#"
        local Gui = Instance.new("ScreenGui")
        for Index = 1, 1000 do
            local F = Instance.new("Frame")
            F.Name = "F" .. Index
            F.Parent = Gui
        end
        local Sheet = Instance.new("StyleSheet")
        Sheet:SetAttribute("T", 0)
        Sheet.Parent = Gui
        local Rule = Instance.new("StyleRule")
        Rule.Selector = "Frame"
        Rule:SetProperty("BackgroundTransparency", "$T")
        Rule:SetPropertyTransition("BackgroundTransparency", TweenInfo.new(1, Enum.EasingStyle.Linear))
        Rule.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        task.wait()
        task.wait()
        Sheet:SetAttribute("T", 1)
        task.wait()
        task.wait()
        print(#Gui:GetChildren())
        "#,
        0.1,
    );
    assert_eq!(output, ["print: 1002"]);
    let mut times = Vec::new();
    for _ in 0..9 {
        engine.state.borrow_mut().sched.now += 1.0 / 60.0;
        let start = std::time::Instant::now();
        super::pass(&engine);
        times.push(start.elapsed().as_secs_f64());
        assert_eq!(engine.state.borrow().styles.pass.running.len(), 1000);
    }
    times.sort_by(f64::total_cmp);
    engine.state.borrow_mut().sched.now += 2.0;
    super::pass(&engine);
    assert!(engine.state.borrow().styles.pass.running.is_empty());
    let calm = {
        let start = std::time::Instant::now();
        super::pass(&engine);
        start.elapsed().as_secs_f64()
    };
    println!("stepping 1000: median {:.3} ms ({:.3} us a transition), a calm pass {:.1} us", times[4] * 1e3, times[4] * 1e6 / 1000.0, calm * 1e6);
}

#[test]
fn style_store_and_mask_track_updates_removals_and_transitions() {
    let (lua, engine) = start_play();
    let output = run_in(
        &lua,
        &engine,
        r#"
        local Gui = Instance.new("ScreenGui")
        local A = Instance.new("Frame")
        A.Name = "A"
        A.Parent = Gui
        local B = Instance.new("Frame")
        B.Name = "B"
        B.Parent = Gui
        local C = Instance.new("Frame")
        C.Name = "C"
        C.Parent = Gui
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = Gui
        local Rule = Instance.new("StyleRule")
        Rule.Selector = "Frame"
        Rule:SetProperties({ BackgroundTransparency = 0.25, BorderSizePixel = 2 })
        Rule:SetPropertyTransition("BackgroundTransparency", TweenInfo.new(0.1, Enum.EasingStyle.Linear))
        Rule.Parent = Sheet
        local Corner = Instance.new("StyleRule")
        Corner.Selector = "Frame::UICorner"
        Corner:SetProperty("CornerRadius", UDim.new(0, 8))
        Corner.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        Gui.Parent = workspace
        task.wait()
        task.wait()
        print("init", A:GetStyled("BackgroundTransparency"), B:GetStyled("BorderSizePixel"), C:GetStyled("CornerRadius", "::UICorner").Offset)
        -- Remove A from reach (tests sparse-set swap-remove keeping B and C intact)
        A.Parent = nil
        task.wait()
        task.wait()
        print("after_remove", A:GetStyled("BackgroundTransparency"), B:GetStyled("BackgroundTransparency"), C:GetStyled("BorderSizePixel"))
        -- Remove BackgroundTransparency from rule so its transition steps to gone and clears the Entry mask bit
        Rule:SetProperties({ BorderSizePixel = 4 })
        task.wait(0.25)
        print("after_gone", B:GetStyled("BackgroundTransparency"), B:GetStyled("BorderSizePixel"), C:GetStyled("BackgroundTransparency"), C:GetStyled("BorderSizePixel"))
        -- Re-parent A back in reach
        A.Parent = Gui
        task.wait()
        task.wait()
        print("readded", A:GetStyled("BorderSizePixel"), B:GetStyled("BorderSizePixel"))
        "#,
        0.5,
    );
    assert_eq!(
        output,
        [
            "print: init 0.25 2 8",
            "print: after_remove 0 0.25 2",
            "print: after_gone 0 4 0 4",
            "print: readded 4 4",
        ]
    );
    // Verify styles::styled and styles::pseudo directly on B and C after swap-remove and transition end
    let state = engine.state.borrow();
    let bt = engine.reflection.name_id("BackgroundTransparency").unwrap();
    let bsp = engine.reflection.name_id("BorderSizePixel").unwrap();
    let vis = engine.reflection.name_id("Visible").unwrap();
    let b = named(&engine, "B");
    let c = named(&engine, "C");
    assert!(super::styled(&state, b, bt).is_none(), "ended transition removed BackgroundTransparency from mask and values");
    assert!(super::styled(&state, b, vis).is_none(), "unstyled property rejected by mask");
    assert_eq!(super::styled(&state, b, bsp).and_then(Value::as_number), Some(4.0));
    assert_eq!(super::styled(&state, c, bsp).and_then(Value::as_number), Some(4.0));
    assert_eq!(super::pseudo(&state, b).len(), 1);
    assert_eq!(super::pseudo(&state, c).len(), 1);
}

/// Unrelated reparents (including subtrees crossing the DataModel boundary) leave queries calm, while
/// moving ancestors of StyleQueries, nested StyleQueries, Clone, Destroy, and GC frees keep `counted`
/// and `ancestors` exact and update `IsActive` identically.
#[test]
fn query_ancestor_index_tracks_moves_clones_and_frees() {
    let (lua, engine) = start_play();
    let assert_index_matches_dom = |engine: &Engine, label: &str| {
        let mut state = engine.state.borrow_mut();
        let query_class = state.styles.names.unwrap().query;
        let live_queries = state.dom.instances_of_class(query_class);
        let mut expected_ancestors: rustc_hash::FxHashMap<crate::InstanceId, u32> = rustc_hash::FxHashMap::default();
        for &q in &live_queries {
            let mut at = state.dom.at(q).parent;
            while let Some(here) = at {
                *expected_ancestors.entry(here).or_insert(0) += 1;
                at = state.dom.get(here).and_then(|i| i.parent);
            }
        }
        let queries = &state.styles.queries;
        assert_eq!(queries.counted.len(), live_queries.len(), "{label}: counted len");
        for q in &live_queries {
            assert!(queries.counted.contains(q), "{label}: missing query {q:?} in counted");
        }
        assert_eq!(queries.ancestors, expected_ancestors, "{label}: ancestors mismatch");
    };

    let output = run_in(
        &lua,
        &engine,
        r##"
        local Gui = Instance.new("ScreenGui")
        Gui.Name = "Gui"
        local Host = Instance.new("Frame")
        Host.Name = "Host"
        Host.Parent = Gui
        local Q = Instance.new("StyleQuery")
        Q.Name = "Q1"
        Q.Parent = Host
        -- Nested StyleQuery inside another StyleQuery
        local Nested = Instance.new("StyleQuery")
        Nested.Name = "Q2"
        Nested.Parent = Q
        Gui.Parent = workspace
        task.wait()
        task.wait()
        print("init", Q.IsActive, Nested.IsActive)
        "##,
        0.1,
    );
    assert_eq!(output, ["print: init true false"]);
    assert!(engine.state.borrow().styles.queries.calm());
    assert_index_matches_dom(&engine, "after init");

    // Unrelated non-empty subtree crossing DM boundary must leave queries calm.
    let unrelated = run_in(
        &lua,
        &engine,
        r##"
        local Junk = Instance.new("Folder")
        local Child = Instance.new("Part")
        Child.Parent = Junk
        Junk.Parent = workspace
        Junk.Parent = nil
        Junk.Parent = workspace
        "##,
        0.1,
    );
    assert_eq!(unrelated, ["print: init true false"]);
    assert!(engine.state.borrow().styles.queries.calm(), "unrelated subtree DM crossing must not dirty queries");
    assert_index_matches_dom(&engine, "after unrelated move");

    // Ancestor holding queries leaves and re-enters DataModel; Clone adds an unindexed query; Destroy+GC removes both.
    let output2 = run_in(
        &lua,
        &engine,
        r##"
        local Gui = workspace:FindFirstChild("Gui")
        local Host = Gui:FindFirstChild("Host")
        local Q = Host:FindFirstChild("Q1")
        Gui.Parent = nil
        task.wait()
        task.wait()
        print("out", Q.IsActive)
        Gui.Parent = workspace
        task.wait()
        task.wait()
        print("back", Q.IsActive)
        local Copy = Host:Clone()
        Copy.Name = "Copy"
        Copy.Parent = Gui
        task.wait()
        task.wait()
        local CQ = Copy:FindFirstChild("Q1")
        print("clone", CQ.IsActive)
        Copy:Destroy()
        task.wait()
        task.wait()
        "##,
        0.4,
    );
    assert_eq!(output2, ["print: init true false", "print: out false", "print: back true", "print: clone true"]);
    lua.gc_collect().unwrap();
    crate::lua::raw::collect(&lua, &engine).unwrap();
    frames(&lua, &engine, 1);
    assert!(engine.state.borrow().styles.queries.calm());
    assert_index_matches_dom(&engine, "after clone destroy gc");
}

/// Unrelated reparents outside any StyleLink leave both pass and queries calm, while moving a
/// container holding a StyleSheet/StyleLink across the DataModel (including multi-hop same-frame
/// moves) and same-frame ancestor+child removals still restyle accurately.
#[test]
fn style_pass_skips_unrelated_moves_and_tracks_sheet_link_crossings() {
    let (lua, engine) = start_play();
    let output = run_in(
        &lua,
        &engine,
        r##"
        local Gui = Instance.new("ScreenGui")
        Gui.Name = "Gui"
        local Outer = Instance.new("Frame")
        Outer.Name = "Outer"
        Outer.Parent = Gui
        local Inner = Instance.new("Frame")
        Inner.Name = "Inner"
        Inner.Parent = Outer
        local SheetBox = Instance.new("Folder")
        SheetBox.Name = "SheetBox"
        local Sheet = Instance.new("StyleSheet")
        Sheet.Parent = SheetBox
        local Rule = Instance.new("StyleRule")
        Rule.Selector = "Frame"
        Rule:SetProperty("BackgroundTransparency", 0.5)
        Rule.Parent = Sheet
        local Link = Instance.new("StyleLink")
        Link.StyleSheet = Sheet
        Link.Parent = Gui
        SheetBox.Parent = workspace
        Gui.Parent = game:GetService("Players").LocalPlayer:WaitForChild("PlayerGui")
        task.wait()
        task.wait()
        print("styled", Inner:GetStyled("BackgroundTransparency"))
        "##,
        0.2,
    );
    assert_eq!(output, ["print: styled 0.5"]);
    assert!(engine.state.borrow().styles.pass.calm());

    // Moving an unrelated non-empty Model into/out of workspace must leave pass calm.
    let _ = run_in(
        &lua,
        &engine,
        r##"
        local M = Instance.new("Model")
        local P = Instance.new("Part")
        P.Parent = M
        M.Parent = workspace
        M.Parent = nil
        M.Parent = workspace
        "##,
        0.2,
    );
    assert!(engine.state.borrow().styles.pass.calm(), "unrelated workspace model move must not wake style pass");

    // Moving SheetBox out of DM unstyles Inner; two-hop move back into DM restyles Inner;
    // same-frame Outer.Parent = nil then Inner.Parent = nil unstyles Inner.
    let output2 = run_in(
        &lua,
        &engine,
        r##"
        local SheetBox = workspace:FindFirstChild("SheetBox")
        local Gui = game:GetService("Players").LocalPlayer.PlayerGui:FindFirstChild("Gui")
        local Outer = Gui:FindFirstChild("Outer")
        local Inner = Outer:FindFirstChild("Inner")
        SheetBox.Parent = nil
        task.wait()
        task.wait()
        print("sheet_out", Inner:GetStyled("BackgroundTransparency"))
        local Carrier = Instance.new("Folder")
        SheetBox.Parent = Carrier
        Carrier.Parent = workspace
        task.wait()
        task.wait()
        print("sheet_back", Inner:GetStyled("BackgroundTransparency"))
        Outer.Parent = nil
        Inner.Parent = nil
        task.wait()
        task.wait()
        print("both_out", Inner:GetStyled("BackgroundTransparency"))
        "##,
        0.6,
    );
    assert_eq!(output2, ["print: styled 0.5", "print: sheet_out 0", "print: sheet_back 0.5", "print: both_out 0"]);
    assert!(engine.state.borrow().styles.pass.calm());
}
