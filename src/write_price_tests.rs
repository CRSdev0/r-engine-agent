//! What scripts' property writes cost on the work clock against a 0.747 client's and server's measured prices (cost.rs
//! numeric_string, name_write, replicated_write): each test runs one script on a client engine and a server engine and reads
//! the price of each row (two writes a call, the median call of 50, less an empty call and a quiet write's) from its prints.

use std::{collections::HashMap, rc::Rc};

use mlua::prelude::*;

use super::{
    Engine, Options, RunContext,
    lua::{self as engine_lua, globals::CallOutcome},
};

/// The rows' helpers: `Row(Name, Call)` prints `price <Name> <ns>`, the price of one of Call's two writes less a quiet write's
const LIB: &str = r#"
local function Each(Call)
	Call()
	local Start = os.clock()
	for _ = 1, 50 do
		Call()
	end
	return (os.clock() - Start) / 50
end
local Holder = Instance.new("Folder")
Holder.Parent = workspace
local QuietPart = Instance.new("Part")
QuietPart.Anchored = true
QuietPart.Parent = Holder
QuietPart.Transparency = 0.1
local Empty = Each(function() end)
local Quiet = Each(function() QuietPart.Transparency = 0.1 QuietPart.Transparency = 0.1 end) - Empty
function Row(Name, Call)
	print(string.format("price %s %.1f", Name, (Each(Call) - Empty - Quiet) / 2 * 1e9))
end
"#;

fn start(server: bool) -> (Lua, Rc<Engine>) {
    let options = if server {
        Options { mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }
    } else {
        Options { mode: "play".into(), ..Options::default() }
    };
    let engine = Engine::new(options).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    (lua, engine)
}

/// Runs `source` (after [`LIB`], in a frame's work) on a client or a server engine: each row's price in ns over a quiet write
#[inline(never)]
fn prices(server: bool, source: &str) -> HashMap<String, f64> {
    let (lua, engine) = start(server);
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        super::instance::create_named(&mut state, &engine.reflection, class, "Test")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let function = lua.load(format!("task.wait()\n{LIB}\n{source}")).set_name("=Test").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    crate::scheduler::run_until(&lua, &engine, 1.0).expect("run");
    match call.outcome().unwrap() {
        CallOutcome::Failed(message, trace) => panic!("test script failed: {message}\n{}", trace.unwrap_or_default()),
        CallOutcome::Pending => panic!("test script did not finish"),
        CallOutcome::Finished(_) => {}
    }
    let state = engine.state.borrow();
    let mut found = HashMap::new();
    for line in &state.output.entries {
        if let Some(rest) = line.message.strip_prefix("price ") {
            let (name, ns) = rest.rsplit_once(' ').expect("a price line");
            found.insert(name.to_string(), ns.parse().expect("a price"));
        }
    }
    found
}

fn near(prices: &HashMap<String, f64>, row: &str, want_ns: f64, within: f64, side: &str) {
    let got = *prices.get(row).unwrap_or_else(|| panic!("{side}: no row {row} in {prices:?}"));
    assert!((got - want_ns).abs() <= within, "{side} {row}: {got} ns over a quiet write, not {want_ns}");
}

/// A numeric string written to a number property costs a client and a server its parse more than the number does, by member,
/// changing the value or not (cost.rs numeric_string: measured in Roblox 0.747 client and server); a member not measured,
/// nothing more. Each was charged nothing more before.
#[test]
fn numeric_strings_cost_their_parse_by_member() {
    // (owner class, property, the instance, two values)
    let members: [(&str, &str, &str, &str, &str); 14] = [
        ("BasePart", "Transparency", r#"local X = Instance.new("Part") X.Anchored = true X.Parent = Holder"#, "0.1", "0.2"),
        ("BasePart", "Reflectance", r#"local X = Instance.new("Part") X.Anchored = true X.Parent = Holder"#, "0.1", "0.2"),
        ("NumberValue", "Value", r#"local X = Instance.new("NumberValue") X.Parent = Holder"#, "1", "2"),
        ("IntValue", "Value", r#"local X = Instance.new("IntValue") X.Parent = Holder"#, "1", "2"),
        ("GuiObject", "BackgroundTransparency", r#"local X = Instance.new("Frame")"#, "0.1", "0.2"),
        ("GuiObject", "Rotation", r#"local X = Instance.new("Frame")"#, "10", "20"),
        ("TextLabel", "TextSize", r#"local X = Instance.new("TextLabel")"#, "14", "18"),
        ("TextLabel", "TextTransparency", r#"local X = Instance.new("TextLabel")"#, "0.1", "0.2"),
        ("TextButton", "TextTransparency", r#"local X = Instance.new("TextButton")"#, "0.1", "0.2"),
        ("Humanoid", "WalkSpeed", r#"local M = Instance.new("Model") local X = Instance.new("Humanoid") X.Parent = M M.Parent = Holder"#, "16", "20"),
        ("Camera", "FieldOfView", r#"local X = Instance.new("Camera") X.Parent = Holder"#, "70", "80"),
        ("Light", "Brightness", r#"local Q = Instance.new("Part") Q.Anchored = true Q.Parent = Holder local X = Instance.new("PointLight") X.Parent = Q"#, "1", "2"),
        ("ParticleEmitter", "Rate", r#"local Q = Instance.new("Part") Q.Anchored = true Q.Parent = Holder local X = Instance.new("ParticleEmitter") X.Enabled = false X.Parent = Q"#, "10", "20"),
        ("Beam", "Width0", r#"local Q = Instance.new("Part") Q.Anchored = true Q.Parent = Holder local X = Instance.new("Beam") X.Parent = Q"#, "1", "2"),
    ];
    let mut source = String::new();
    for (owner, property, make, a, b) in members {
        let label = format!("{owner}.{property}");
        source.push_str(&format!(
            "do\n{make}\nRow(\"num {label}\", function() X.{property} = {a} X.{property} = {b} end)\nRow(\"str {label}\", function() X.{property} = \"{a}\" X.{property} = \"{b}\" end)\n\
             X.{property} = {a}\nRow(\"held {label}\", function() X.{property} = \"{a}\" X.{property} = \"{a}\" end)\nRow(\"heldnum {label}\", function() X.{property} = {a} X.{property} = {a} end)\nend\n"
        ));
    }
    // (a member not measured takes a string at its number's price: a Sound's RollOffMinDistance)
    source.push_str("do\nlocal X = Instance.new(\"Sound\") X.Parent = Holder\nRow(\"num other\", function() X.RollOffMinDistance = 10 X.RollOffMinDistance = 20 end)\nRow(\"str other\", function() X.RollOffMinDistance = \"10\" X.RollOffMinDistance = \"20\" end)\nend\n");
    for server in [false, true] {
        let side = if server { "server" } else { "client" };
        let found = prices(server, &source);
        for (owner, property, ..) in members {
            let label = format!("{owner}.{property}");
            let extra = crate::cost::numeric_string(owner, property, server).unwrap_or_else(|| panic!("{label} priced")) * 1e9;
            let num = found[&format!("num {label}")];
            near(&found, &format!("str {label}"), num + extra, 1.0, side);
            let held = found[&format!("heldnum {label}")];
            near(&found, &format!("held {label}"), held + extra, 1.0, side);
        }
        near(&found, "str other", found["num other"], 1.0, side);
    }
}

/// A Name write that changes it costs by class and by whether the instance is in the DataModel (cost.rs name_write, a 0.747
/// client): about 0.21 us inside for most classes, 0.10 out of it, dearer for GUI objects and parts; a class not measured keeps
/// 0.30. A server pays the same, and more in the replicated containers (cost.rs REPLICATED_WRITE; this server has no client).
/// Each was 0.30 everywhere before.
#[test]
fn name_writes_cost_by_class_and_place() {
    let classes = ["Part", "MeshPart", "Model", "Folder", "Frame", "TextButton", "ScreenGui", "NumberValue", "Sound", "Decal", "Humanoid", "Sky"];
    let mut source = String::new();
    for class in classes {
        source.push_str(&format!(
            "do\nlocal X = Instance.new(\"{class}\") X.Parent = Holder\nRow(\"in {class}\", function() X.Name = \"a\" X.Name = \"b\" end)\n\
             local L = Instance.new(\"{class}\") local F = Instance.new(\"Folder\") L.Parent = F\nRow(\"loose {class}\", function() L.Name = \"a\" L.Name = \"b\" end)\n\
             local N = Instance.new(\"{class}\")\nRow(\"out {class}\", function() N.Name = \"a\" N.Name = \"b\" end)\nend\n"
        ));
    }
    let quiet = crate::cost::WRITE_QUIET * 1e9;
    for server in [false, true] {
        let side = if server { "server" } else { "client" };
        let found = prices(server, &source);
        let replicated = if server { crate::cost::REPLICATED_WRITE[0] * 1e9 } else { 0.0 };
        for class in classes {
            let (inside, outside) = match (crate::cost::name_write(class, true), crate::cost::name_write(class, false)) {
                (Some(inside), Some(outside)) => (inside * 1e9, outside * 1e9),
                _ => (300.0, 300.0),
            };
            // (a GUI object's in the DataModel by side: cost.rs GUI_NAME)
            let inside = if matches!(class, "Frame" | "TextButton") { inside * crate::cost::GUI_NAME[usize::from(server)][1] } else { inside };
            // (a part in the Workspace pays its ancestors' levels on any change too: cost.rs ancestor_levels, about 0.01 us here)
            let levels = if class.ends_with("Part") { 12.0 } else { 1.0 };
            near(&found, &format!("in {class}"), inside + replicated - quiet, levels, side);
            near(&found, &format!("loose {class}"), outside - quiet, 1.0, side);
            near(&found, &format!("out {class}"), outside - quiet, 1.0, side);
        }
    }
}

/// A server's write that changes a property its clients get costs it more (cost.rs replicated_write): an instance in the
/// replicated containers (here ReplicatedStorage and the Workspace) against one in ServerStorage or out of the DataModel; a part's
/// placement and Size and an attribute more again; nothing for a property that stays on the server (LocalTransparencyModifier), a
/// write that changes nothing, a member whose server price is measured whole (a Sound's Volume), or on a client. This server has
/// no client ([`server_writes_with_a_client_cost_more_again`] has one).
#[test]
fn server_writes_cost_more_where_they_replicate() {
    let places = [("rs", "game:GetService(\"ReplicatedStorage\")"), ("ws", "workspace"), ("ss", "game:GetService(\"ServerStorage\")"), ("none", "nil")];
    let mut source = String::from("local CF1, CF2 = CFrame.new(0, 100, 0), CFrame.new(0, 101, 0)\nlocal V1, V2 = Vector3.new(1, 2, 3), Vector3.new(2, 3, 4)\n");
    for (place, parent) in places {
        source.push_str(&format!(
            "do\nlocal P = Instance.new(\"Folder\") P.Parent = {parent}\n\
             local V = Instance.new(\"NumberValue\") V.Parent = P\nRow(\"value {place}\", function() V.Value = 1 V.Value = 2 end)\n\
             Row(\"value held {place}\", function() V.Value = 2 V.Value = 2 end)\n\
             local Q = Instance.new(\"Part\") Q.Anchored = true Q.Parent = P\nRow(\"cframe {place}\", function() Q.CFrame = CF1 Q.CFrame = CF2 end)\n\
             Row(\"size {place}\", function() Q.Size = V1 Q.Size = V2 end)\n\
             Row(\"modifier {place}\", function() Q.LocalTransparencyModifier = 0.1 Q.LocalTransparencyModifier = 0.2 end)\n\
             local S = Instance.new(\"Sound\") S.Parent = P\nRow(\"volume {place}\", function() S.Volume = 0.5 S.Volume = 0.6 end)\n\
             local A = Instance.new(\"Folder\") A.Parent = P\nRow(\"attribute {place}\", function() A:SetAttribute(\"A\", 1) A:SetAttribute(\"A\", 2) end)\nend\n"
        ));
    }
    let ns = |seconds: f64| seconds * 1e9;
    for server in [false, true] {
        let side = if server { "server" } else { "client" };
        let found = prices(server, &source);
        for (place, _) in places {
            let replicated = server && matches!(place, "rs" | "ws");
            let more = |extra: f64| if replicated { ns(extra) } else { 0.0 };
            // (out of the DataModel a write costs less: cost.rs DATA_MODEL_WRITE, part_in_data_model, ATTRIBUTE_OUT_OF_DATA_MODEL)
            let less = |extra: f64| if place == "none" { ns(extra) } else { 0.0 };
            // (against the same write in ServerStorage; the Workspace's part is placed, so its CFrame, Size and
            // LocalTransparencyModifier rows have a base of their own and are left out)
            let base = |row: &str| found[&format!("{row} ss")];
            near(&found, &format!("value {place}"), base("value") + more(crate::cost::REPLICATED_WRITE[0]) - less(crate::cost::DATA_MODEL_WRITE), 1.0, side);
            near(&found, &format!("value held {place}"), base("value held"), 1.0, side);
            near(&found, &format!("volume {place}"), base("volume"), 1.0, side);
            near(&found, &format!("attribute {place}"), base("attribute") + more(crate::cost::REPLICATED_ATTRIBUTE) - less(crate::cost::ATTRIBUTE_OUT_OF_DATA_MODEL), 1.0, side);
            if place != "ws" {
                near(&found, &format!("modifier {place}"), base("modifier") - less(crate::cost::part_in_data_model("LocalTransparencyModifier")), 1.0, side);
                near(&found, &format!("cframe {place}"), base("cframe") + more(crate::cost::REPLICATED_PLACEMENT) - less(crate::cost::part_in_data_model("CFrame")), 1.0, side);
                near(&found, &format!("size {place}"), base("size") + more(crate::cost::REPLICATED_SIZE) - less(crate::cost::part_in_data_model("Size")), 1.0, side);
            }
        }
    }
}

/// With a client connected (a loopback run), a server's replicated write costs [`crate::cost::REPLICATED_WRITE`]'s second price;
/// a part's placement and an attribute what they cost with none.
#[test]
fn server_writes_with_a_client_cost_more_again() {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-write-prices-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    let harness = dir.join("Prices.luau");
    let server = format!(
        "\twhile #game:GetService(\"Players\"):GetPlayers() == 0 do task.wait() end\n\ttask.wait()\n{LIB}\n\
         local CF1, CF2 = CFrame.new(0, 100, 0), CFrame.new(0, 101, 0)\n\
         for _, Place in {{ \"ReplicatedStorage\", \"ServerStorage\" }} do\n\
         local P = Instance.new(\"Folder\") P.Parent = game:GetService(Place)\n\
         local V = Instance.new(\"NumberValue\") V.Parent = P\nRow(\"value \" .. Place, function() V.Value = 1 V.Value = 2 end)\n\
         local Q = Instance.new(\"Part\") Q.Anchored = true Q.Parent = P\nRow(\"cframe \" .. Place, function() Q.CFrame = CF1 Q.CFrame = CF2 end)\n\
         local A = Instance.new(\"Folder\") A.Parent = P\nRow(\"attribute \" .. Place, function() A:SetAttribute(\"A\", 1) A:SetAttribute(\"A\", 2) end)\n\
         local C = Instance.new(\"Part\") C.Anchored = true C.Parent = P\nRow(\"color \" .. Place, function() C.Color = Color3.new(1, 0, 0) C.Color = Color3.new(0, 1, 0) end)\n\
         local G = Instance.new(\"ScreenGui\") G.Parent = P local F = Instance.new(\"Frame\") F.Parent = G\n\
         Row(\"layer \" .. Place, function() F.BackgroundTransparency = 0.1 F.BackgroundTransparency = 0.2 end)\nend\n"
    );
    std::fs::write(&harness, format!("return {{\n\tServer = function(Context)\n{server}\n\tend,\n\tClient = function(Context)\n\t\ttask.wait(2)\n\tend,\n}}\n")).unwrap();
    let words: Vec<String> =
        ["--harness", &harness.to_string_lossy(), "--roots", &dir.join("empty").to_string_lossy(), "--repo", &dir.to_string_lossy(), "--offline", "--seconds", "4", "--run-context", "loopback"]
            .iter()
            .map(|word| word.to_string())
            .collect();
    let summary = crate::record::run::run_only(&crate::record::run::parse(&words, false).unwrap(), &crate::launch::Host::default()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(summary["status"], "ok", "{summary}");
    let mut found = HashMap::new();
    for line in summary["output"].as_array().unwrap() {
        if line["side"].as_str() != Some("server") {
            continue;
        }
        if let Some(rest) = line["message"].as_str().and_then(|message| message.strip_prefix("price ")) {
            let (name, ns) = rest.rsplit_once(' ').unwrap();
            found.insert(name.to_string(), ns.parse::<f64>().unwrap());
        }
    }
    let ns = |seconds: f64| seconds * 1e9;
    near(&found, "value ReplicatedStorage", found["value ServerStorage"] + ns(crate::cost::REPLICATED_WRITE[1]), 1.0, "loopback server");
    near(&found, "cframe ReplicatedStorage", found["cframe ServerStorage"] + ns(crate::cost::REPLICATED_PLACEMENT), 1.0, "loopback server");
    near(&found, "attribute ReplicatedStorage", found["attribute ServerStorage"] + ns(crate::cost::REPLICATED_ATTRIBUTE), 1.0, "loopback server");
    near(&found, "color ReplicatedStorage", found["color ServerStorage"] + ns(crate::cost::REPLICATED_DEARER[0].2[1]), 1.0, "loopback server");
    let layer = crate::cost::REPLICATED_WRITE[1] * crate::cost::REPLICATED_UNDER_LAYER;
    near(&found, "layer ReplicatedStorage", found["layer ServerStorage"] + ns(layer), 1.0, "loopback server");
}

/// The store the place rows use on each side: ReplicatedStorage on a client, ServerStorage on a server (no replication)
const STORE: &str = r#"local Store = game:GetService(if game:GetService("RunService"):IsServer() then "ServerStorage" else "ReplicatedStorage")
local function InStore() local F = Instance.new("Folder") F.Parent = Store return F end
local function Layer(Parent) local G = Instance.new("ScreenGui") G.Parent = Parent return G end
"#;

/// cost.rs GUI_PLAIN's shares, `[client, server]` by place
type Shares = [[f64; 4]; 2];

/// A GUI object's write costs by where it is (cost.rs GUI_PLAIN, GUI_COLOUR, GUI_IMAGE, GUI_NAME): out of the DataModel, in it, and
/// under a layer collector in or out of it, on a client and a server; a TextStrokeColor3 costs what the plain members do. Each was
/// [`crate::cost::write`]'s price (a PlayerGui's) everywhere before, and a TextStrokeColor3 a colour's.
#[test]
fn gui_writes_cost_by_place() {
    let places = [("out", "nil"), ("in", "InStore()"), ("outlayer", "Layer(Instance.new(\"Folder\"))"), ("inlayer", "Layer(InStore())")];
    // (class, property, two values, the price under a layer collector in the DataModel, its shares by side)
    let members: [(&str, &str, &str, &str, f64, &Shares); 6] = [
        ("Frame", "BackgroundTransparency", "0.1", "0.2", 0.203e-6, &crate::cost::GUI_PLAIN),
        ("Frame", "Size", "UDim2.new(0, 10, 0, 10)", "UDim2.new(0, 20, 0, 20)", 0.245e-6, &crate::cost::GUI_PLAIN),
        ("Frame", "BackgroundColor3", "Color3.new(1, 0, 0)", "Color3.new(0, 1, 0)", 0.318e-6, &crate::cost::GUI_COLOUR),
        ("TextLabel", "TextStrokeColor3", "Color3.new(1, 0, 0)", "Color3.new(0, 1, 0)", 0.203e-6, &crate::cost::GUI_PLAIN),
        ("TextLabel", "Text", "\"1\"", "\"2\"", crate::cost::TEXT_WRITE, &crate::cost::GUI_PLAIN),
        ("ImageLabel", "Image", "\"rbxassetid://1\"", "\"rbxassetid://2\"", 0.78e-6, &crate::cost::GUI_IMAGE),
    ];
    let mut source = String::from(STORE);
    for (place, parent) in places {
        for (class, property, a, b, ..) in members {
            source.push_str(&format!(
                "do\nlocal X = Instance.new(\"{class}\") X.Parent = {parent} local A, B = {a}, {b}\nRow(\"{property} {place}\", function() X.{property} = A X.{property} = B end)\nend\n"
            ));
        }
        source.push_str(&format!("do\nlocal X = Instance.new(\"Frame\") X.Parent = {parent}\nRow(\"Name {place}\", function() X.Name = \"a\" X.Name = \"b\" end)\nend\n"));
    }
    let quiet = crate::cost::WRITE_QUIET * 1e9;
    for server in [false, true] {
        let side = if server { "server" } else { "client" };
        let found = prices(server, &source);
        for (index, (place, _)) in places.iter().enumerate() {
            // (an Image string's conversion to a Content costs each row alike: against the same write out of the DataModel)
            for (_, property, _, _, price, shares) in members {
                let shares = shares[usize::from(server)];
                let out = if property == "Image" { found[&format!("{property} out")] + quiet } else { price * shares[0] * 1e9 };
                near(&found, &format!("{property} {place}"), out + price * (shares[index] - shares[0]) * 1e9 - quiet, 1.0, side);
            }
            let name = [crate::cost::name_write("Frame", false).unwrap(), crate::cost::name_write("Frame", true).unwrap()][index & 1];
            near(&found, &format!("Name {place}"), name * crate::cost::GUI_NAME[usize::from(server)][index] * 1e9 - quiet, 1.0, side);
        }
    }
}

/// A write that changes a property costs more in the DataModel than out of it, on a client and a server alike (cost.rs
/// DATA_MODEL_WRITE, part_in_data_model, ATTRIBUTE_OUT_OF_DATA_MODEL): an instance with no parent or in a parentless Folder against
/// one in a Folder of the store (ReplicatedStorage on a client, ServerStorage on a server, where nothing replicates) or the
/// Workspace, where a part is placed and priced by that. Each cost the same in and out before, but a part's in the DataModel.
#[test]
fn writes_cost_more_in_the_data_model() {
    let places = [("out", "nil"), ("loose", "Instance.new(\"Folder\")"), ("in", "InStore()")];
    // (row, how X is made in parent P, two writes, what in costs more than out)
    let members: [(&str, &str, &str, f64); 7] = [
        ("value", "local X = Instance.new(\"NumberValue\") X.Parent = P", "X.Value = 1 X.Value = 2", crate::cost::DATA_MODEL_WRITE),
        ("attachment", "local Q = Instance.new(\"Part\") Q.Parent = P local X = Instance.new(\"Attachment\") X.Parent = Q", "X.Position = Vector3.new(1, 2, 3) X.Position = Vector3.new(2, 3, 4)", crate::cost::DATA_MODEL_WRITE),
        ("transparency", "local X = Instance.new(\"Part\") X.Anchored = true X.Parent = P", "X.Transparency = 0.1 X.Transparency = 0.2", crate::cost::part_in_data_model("Transparency")),
        ("cframe", "local X = Instance.new(\"Part\") X.Anchored = true X.Parent = P", "X.CFrame = CFrame.new(0, 100, 0) X.CFrame = CFrame.new(0, 101, 0)", crate::cost::part_in_data_model("CFrame")),
        ("anchored", "local X = Instance.new(\"Part\") X.Parent = P", "X.Anchored = true X.Anchored = false", crate::cost::part_in_data_model("Anchored")),
        ("color", "local X = Instance.new(\"Part\") X.Anchored = true X.Parent = P", "X.Color = Color3.new(1, 0, 0) X.Color = Color3.new(0, 1, 0)", crate::cost::part_in_data_model("Color")),
        ("attribute", "local X = Instance.new(\"Folder\") X.Parent = P", "X:SetAttribute(\"A\", 1) X:SetAttribute(\"A\", 2)", crate::cost::ATTRIBUTE_OUT_OF_DATA_MODEL),
    ];
    let mut source = String::from(STORE);
    for (place, parent) in places {
        for (row, make, writes, _) in members {
            source.push_str(&format!("do\nlocal P = {parent}\n{make}\nRow(\"{row} {place}\", function() {writes} end)\nend\n"));
        }
    }
    // (in the Workspace a Value costs what it does in the store, a part its placed price)
    source.push_str("do\nlocal X = Instance.new(\"NumberValue\") X.Parent = Holder\nRow(\"value ws\", function() X.Value = 1 X.Value = 2 end)\nend\n");
    for server in [false, true] {
        let side = if server { "server" } else { "client" };
        let found = prices(server, &source);
        for (row, .., extra) in members {
            let inside = found[&format!("{row} in")];
            near(&found, &format!("{row} out"), inside - extra * 1e9, 1.0, side);
            near(&found, &format!("{row} loose"), inside - extra * 1e9, 1.0, side);
        }
        if !server {
            near(&found, "value ws", found["value in"], 1.0, side);
        }
    }
}

/// Some members cost a server more to replicate than [`crate::cost::REPLICATED_WRITE`] (cost.rs REPLICATED_DEARER), and a GUI
/// object's under a layer collector less (REPLICATED_UNDER_LAYER): ReplicatedStorage against ServerStorage, with no client. Each
/// cost REPLICATED_WRITE before, the same under a layer collector.
#[test]
fn server_writes_of_some_members_cost_more_to_replicate() {
    let members: [(&str, &str, &str, &str); 10] = [
        ("Part", "Color", "Color3.new(1, 0, 0)", "Color3.new(0, 1, 0)"),
        ("Part", "BrickColor", "BrickColor.new(\"Bright red\")", "BrickColor.new(\"Bright blue\")"),
        ("Part", "Anchored", "false", "true"),
        ("Part", "Massless", "true", "false"),
        ("Frame", "BackgroundColor3", "Color3.new(1, 0, 0)", "Color3.new(0, 1, 0)"),
        ("Frame", "BorderColor3", "Color3.new(1, 0, 0)", "Color3.new(0, 1, 0)"),
        ("TextLabel", "TextColor3", "Color3.new(1, 0, 0)", "Color3.new(0, 1, 0)"),
        ("TextLabel", "Text", "\"a\"", "\"b\""),
        ("ImageLabel", "Image", "\"rbxassetid://1\"", "\"rbxassetid://2\""),
        ("ObjectValue", "Value", "Target", "nil"),
    ];
    let mut source = String::from("local Target = Instance.new(\"Folder\")\n");
    for store in ["ReplicatedStorage", "ServerStorage"] {
        source.push_str(&format!("do\nlocal P = Instance.new(\"Folder\") P.Parent = game:GetService(\"{store}\")\n"));
        for (class, property, a, b) in members {
            source.push_str(&format!(
                "do local X = Instance.new(\"{class}\") X.Parent = P\nRow(\"{class}.{property} {store}\", function() X.{property} = {a} X.{property} = {b} end) end\n"
            ));
        }
        source.push_str(&format!(
            "do local G = Instance.new(\"ScreenGui\") G.Parent = P local X = Instance.new(\"Frame\") X.Parent = G\n\
             Row(\"layer {store}\", function() X.BackgroundTransparency = 0.1 X.BackgroundTransparency = 0.2 end) end\nend\n"
        ));
    }
    let found = prices(true, &source);
    for (class, property, ..) in members {
        let (owner, .., [no_client, _]) = crate::cost::REPLICATED_DEARER.iter().find(|(_, member, _)| *member == property).unwrap();
        let row = format!("{class}.{property}");
        near(&found, &format!("{row} ReplicatedStorage"), found[&format!("{row} ServerStorage")] + no_client * 1e9, 1.0, &format!("server ({owner})"));
    }
    let layer = crate::cost::REPLICATED_WRITE[0] * crate::cost::REPLICATED_UNDER_LAYER * 1e9;
    near(&found, "layer ReplicatedStorage", found["layer ServerStorage"] + layer, 1.0, "server");
}
