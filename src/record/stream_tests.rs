//! A streaming recorder's takes against the recording it writes (stream.rs): applied in order, the takes are that
//! recording.

use mlua::prelude::*;
use serde_json::{Map, Value as Json};

use super::{DeltaAction, DeltaTarget, DeltaValue, LiveDeltaFrame, Recorder, StreamOptions, Streamed};
use crate::{
    Engine, Options,
    lua::{self as engine_lua, globals::CallOutcome},
    scheduler,
};

/// A part that moves every frame, a part made under it that stays put and later moves on its own, a beam between an
/// attachment of each (one reference to an instance of an earlier take), an emitter switched on, a part that comes and
/// goes, a write that changes once.
const SCRIPT: &str = r#"
local a = Instance.new("Part")
a.Name = "A"
a.Anchored = true
a.Parent = workspace
local a0 = Instance.new("Attachment")
a0.Name = "A0"
a0.Parent = a
local emitter = Instance.new("ParticleEmitter")
emitter.Enabled = false
emitter.Parent = a
local frame = 0
game:GetService("RunService").Heartbeat:Connect(function()
    frame += 1
    a.CFrame = CFrame.new(frame, 5, 0)
    if frame == 3 then
        local b = Instance.new("Part")
        b.Name = "B"
        b.Anchored = true
        b.CFrame = CFrame.new(0, 10, 0)
        b.Parent = a
        local b1 = Instance.new("Attachment")
        b1.Name = "B1"
        b1.Parent = b
        local beam = Instance.new("Beam")
        beam.Attachment0 = a0
        beam.Attachment1 = b1
        beam.Parent = a
    end
    if frame == 4 then
        emitter.Enabled = true
    end
    if frame >= 6 then
        a.B.CFrame = CFrame.new(0, 10, frame)
    end
    if frame == 8 then
        local c = Instance.new("Part")
        c.Name = "C"
        c.Parent = workspace
    end
    if frame == 10 then
        a.Transparency = 0.5
    end
    if frame == 12 then
        workspace.C:Destroy()
    end
end)
"#;

/// The script run `frames` frames, taken after each; the takes and the recording written at the end.
fn takes(frames: u32) -> (Vec<Streamed>, Json, rbx_dom_weak::WeakDom) {
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let recorder = Recorder::install(&engine, 60.0);
    recorder.stream();
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Harness")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let function = lua.load(SCRIPT).set_name("=Harness").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("harness failed: {message}");
    }
    let mut taken = Vec::new();
    recorder.sample(&engine, 0);
    taken.push(recorder.take().expect("a take"));
    for frame in 1..=frames {
        scheduler::step(&lua, &engine, Some(1.0 / 60.0)).expect("frame");
        recorder.sample(&engine, frame);
        taken.push(recorder.take().expect("a take"));
    }
    let out = std::env::temp_dir().join(format!("r-engine-stream-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    recorder.write(&engine, &out, Map::new()).expect("write");
    let playback: Json = serde_json::from_str(&std::fs::read_to_string(out.join("playback.json")).unwrap()).unwrap();
    let scene = rbx_binary::from_reader(std::fs::read(out.join("scene.rbxm")).unwrap().as_slice()).expect("scene.rbxm");
    let _ = std::fs::remove_dir_all(&out);
    drop(lua);
    engine.teardown();
    (taken, playback, scene)
}

/// The instance at a dotted path of plain names (the test's names hold no dots).
fn at_path(dom: &rbx_dom_weak::WeakDom, path: &str) -> rbx_dom_weak::types::Ref {
    let mut current = dom.root_ref();
    for name in path.split('.').filter(|name| !name.is_empty()) {
        current = dom.get_by_ref(current).unwrap().children().iter().copied().find(|&child| dom.get_by_ref(child).unwrap().name == name).unwrap_or_else(|| panic!("no {path}"));
    }
    current
}

/// The tree as (depth, class, name) in order, and each Ref property as the path of what it names.
fn shape(dom: &rbx_dom_weak::WeakDom) -> Vec<String> {
    fn path_of(dom: &rbx_dom_weak::WeakDom, referent: rbx_dom_weak::types::Ref) -> String {
        let mut names = Vec::new();
        let mut current = referent;
        while current != dom.root_ref() && !current.is_none() {
            let instance = dom.get_by_ref(current).unwrap();
            names.push(instance.name.to_string());
            current = instance.parent();
        }
        names.reverse();
        names.join(".")
    }
    let mut lines = Vec::new();
    let mut stack: Vec<(rbx_dom_weak::types::Ref, usize)> = dom.root().children().iter().rev().map(|&child| (child, 0)).collect();
    while let Some((referent, depth)) = stack.pop() {
        let instance = dom.get_by_ref(referent).unwrap();
        let mut refs: Vec<String> = instance
            .properties
            .iter()
            .filter_map(|(name, value)| match value {
                rbx_dom_weak::types::Variant::Ref(target) if !target.is_none() => Some(format!("{name}={}", path_of(dom, *target))),
                _ => None,
            })
            .collect();
        refs.sort();
        lines.push(format!("{}{} {} {}", " ".repeat(depth), instance.class, instance.name, refs.join(",")));
        stack.extend(instance.children().iter().rev().map(|&child| (child, depth + 1)));
    }
    lines
}

#[test]
fn the_takes_applied_in_order_are_the_written_recording() {
    let (taken, written, scene) = takes(16);
    // the scene: each take's new instances grafted where it says, its references set by path
    let mut dom = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
    let mut refs = Vec::new();
    for take in &taken {
        if let Some(bytes) = &take.scene {
            let mut fragment = rbx_binary::from_reader(bytes.as_slice()).expect("a take's scene");
            let tops: Vec<_> = fragment.root().children().to_vec();
            assert_eq!(tops.len(), take.parents.len());
            for (top, parent) in tops.into_iter().zip(&take.parents) {
                let parent = at_path(&dom, parent);
                fragment.transfer(top, &mut dom, parent);
            }
        }
        for (instance, property, named) in &take.refs {
            let (instance, named) = (at_path(&dom, instance), at_path(&dom, named));
            dom.get_by_ref_mut(instance).unwrap().properties.insert(property.as_str().into(), rbx_dom_weak::types::Variant::Ref(named));
        }
        refs.extend(take.refs.iter().cloned());
    }
    assert_eq!(shape(&dom), shape(&scene));
    assert!(refs.iter().any(|(instance, property, named)| instance.ends_with("Beam") && property == "Attachment0" && named.ends_with("A0")), "{refs:?}");
    // the playback: the takes' actions in order, each target's keys in order, the frames
    let (mut actions, mut frames) = (Vec::new(), Vec::new());
    let mut motion: Vec<(String, Vec<Json>)> = Vec::new();
    for take in &taken {
        let entries: Json = serde_json::from_slice(&take.playback).unwrap();
        actions.extend(entries["actions"].as_array().unwrap().iter().cloned());
        frames.extend(entries["frames"].as_array().unwrap().iter().cloned());
        for entry in entries["motion"].as_array().unwrap() {
            let target = entry["target"].as_str().unwrap().to_string();
            let keys = entry["keys"].as_array().unwrap().iter().cloned();
            match motion.iter_mut().find(|(kept, _)| *kept == target) {
                Some((_, kept)) => kept.extend(keys),
                None => motion.push((target, keys.collect())),
            }
        }
    }
    assert_eq!(Json::Array(actions), written["actions"]);
    assert_eq!(Json::Array(frames), written["frames"]);
    assert_eq!(written["tweens"], Json::Array(Vec::new()));
    let written_motion: Vec<(String, Vec<Json>)> = written["motion"].as_array().unwrap().iter().map(|entry| (entry["target"].as_str().unwrap().to_string(), entry["keys"].as_array().unwrap().clone())).collect();
    assert_eq!(motion, written_motion);
    // B stays put under A (pinned at 0) until it moves itself, held at its rest the frame before
    let (_, b) = motion.iter().find(|(target, _)| target == "A.B").expect("B's keys");
    assert_eq!(b[0]["at"].as_f64(), Some(0.0));
    let held = b.iter().position(|key| key["at"].as_f64() == Some(super::encode::round(5.0 / 60.0))).expect("the held key");
    assert_eq!(b[held]["cframe"], b[0]["cframe"]);
    // A moved every frame: a key each (none dropped), after its rest held at frame 0
    let (_, a) = motion.iter().find(|(target, _)| target == "A").expect("A's keys");
    assert_eq!(a.len(), 17);
}

#[test]
fn a_recorder_that_does_not_stream_hands_over_nothing() {
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let recorder = Recorder::install(&engine, 60.0);
    recorder.sample(&engine, 0);
    assert!(recorder.take().is_none());
    assert!(recorder.take_typed().is_none());
    drop(lua);
    engine.teardown();
}

fn run_script_typed(script_src: &str, frames: u32, options: StreamOptions) -> (Vec<LiveDeltaFrame>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let recorder = Recorder::install(&engine, 60.0);
    recorder.stream_with(options);
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Harness")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let function = lua.load(script_src).set_name("=Harness").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("harness failed: {message}");
    }
    let mut taken = Vec::new();
    recorder.sample(&engine, 0);
    taken.push(recorder.take_typed().expect("a typed take"));
    for frame in 1..=frames {
        scheduler::step(&lua, &engine, Some(1.0 / 60.0)).expect("frame");
        recorder.sample(&engine, frame);
        taken.push(recorder.take_typed().expect("a typed take"));
    }
    let out = std::env::temp_dir().join(format!("r-engine-typed-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    recorder.write(&engine, &out, Map::new()).expect("write");
    let scene = std::fs::read(out.join("scene.rbxm")).unwrap();
    let playback = std::fs::read(out.join("playback.json")).unwrap();
    let camera = std::fs::read(out.join("camera.json")).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    drop(lua);
    engine.teardown();
    (taken, scene, playback, camera)
}

fn run_script_serialized_bytes(script_src: &str, frames: u32, options: StreamOptions) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let recorder = Recorder::install(&engine, 60.0);
    recorder.stream_with(options);
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Harness")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let function = lua.load(script_src).set_name("=Harness").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("harness failed: {message}");
    }
    recorder.sample(&engine, 0);
    let _ = recorder.take().expect("a take");
    for frame in 1..=frames {
        scheduler::step(&lua, &engine, Some(1.0 / 60.0)).expect("frame");
        recorder.sample(&engine, frame);
        let _ = recorder.take().expect("a take");
    }
    let out = std::env::temp_dir().join(format!("r-engine-ser-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    recorder.write(&engine, &out, Map::new()).expect("write");
    let scene = std::fs::read(out.join("scene.rbxm")).unwrap();
    let playback = std::fs::read(out.join("playback.json")).unwrap();
    let camera = std::fs::read(out.join("camera.json")).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    drop(lua);
    engine.teardown();
    (scene, playback, camera)
}

#[test]
fn typed_takes_match_serialized_takes_and_written_recording_byte_for_byte() {
    if !super::typed_delta_enabled() {
        return;
    }
    let (typed_takes, typed_scene, typed_pb, typed_cam) = run_script_typed(SCRIPT, 16, StreamOptions::default());
    let (ser_scene, ser_pb, ser_cam) = run_script_serialized_bytes(SCRIPT, 16, StreamOptions::default());
    assert_eq!(typed_scene, ser_scene, "scene.rbxm bytes differed between take_typed and take");
    assert_eq!(typed_pb, ser_pb, "playback.json bytes differed between take_typed and take");
    assert_eq!(typed_cam, ser_cam, "camera.json bytes differed between take_typed and take");

    // Reconstruct WeakDom directly from LiveDeltaFrame and compare tree shape & refs to scene.rbxm
    let mut dom = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let mut record_refs: Vec<rbx_dom_weak::types::Ref> = Vec::new();
    let mut folders: std::collections::HashMap<&'static str, rbx_dom_weak::types::Ref> = std::collections::HashMap::new();
    let mut all_actions = Vec::new();
    let mut motion_targets: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    for take in typed_takes {
        let base = record_refs.len();
        for inst in &take.instances {
            if let Some(folder) = inst.create_folder {
                let r = dom.insert(root, rbx_dom_weak::InstanceBuilder::new(folder.class_name).with_name(folder.name));
                folders.insert(folder.name, r);
            }
            assert_eq!(inst.record_id as usize, record_refs.len());
            let parent = match (inst.parent_record, inst.parent_folder) {
                (Some(p), _) => record_refs[p as usize],
                (None, Some(folder)) => folders[folder],
                (None, None) => root,
            };
            let r = dom.insert(parent, rbx_dom_weak::InstanceBuilder::new(&inst.class_name).with_name(&inst.name).with_properties(inst.properties.iter().cloned()));
            record_refs.push(r);
        }
        for (offset, inst) in take.instances.iter().enumerate() {
            for &(prop, target) in &inst.inline_refs {
                dom.get_by_ref_mut(record_refs[base + offset]).unwrap().properties.insert(prop, rbx_dom_weak::types::Variant::Ref(record_refs[target as usize]));
            }
        }
        for builder in take.file_roots {
            dom.insert(root, builder);
        }
        for r in &take.refs {
            dom.get_by_ref_mut(record_refs[r.source_record as usize]).unwrap().properties.insert(r.property, rbx_dom_weak::types::Variant::Ref(record_refs[r.target_record as usize]));
        }
        all_actions.extend(take.actions);
        for m in &take.motion {
            *motion_targets.entry(m.record_id).or_default() += m.keys_len as usize;
        }
    }
    let written_scene = rbx_binary::from_reader(typed_scene.as_slice()).unwrap();
    let written_pb: Json = serde_json::from_slice(&typed_pb).unwrap();
    assert_eq!(shape(&dom), shape(&written_scene));
    let written_actions = written_pb["actions"].as_array().unwrap();
    assert_eq!(all_actions.len(), written_actions.len());
    for (typed_act, written_act) in all_actions.iter().zip(written_actions) {
        if let DeltaAction::Set { property, value, .. } = typed_act {
            assert_eq!(value.to_json(), written_act["set"][property.as_str()], "DeltaValue::to_json mismatch for {property}");
        }
    }
    assert_eq!(motion_targets.len(), written_pb["motion"].as_array().unwrap().len());
}

#[test]
fn skip_screen_gui_omits_screen_guis_while_keeping_adorned_world_guis() {
    if !super::typed_delta_enabled() {
        return;
    }
    const GUI_SCRIPT: &str = r#"
local Players = game:GetService("Players")
local pg = Players.LocalPlayer:FindFirstChildOfClass("PlayerGui")
if not pg then
    pg = Instance.new("PlayerGui")
    pg.Parent = Players.LocalPlayer
end
local board = Instance.new("Part")
board.Name = "Board"
board.Anchored = true
board.Parent = workspace

local hud = Instance.new("ScreenGui")
hud.Name = "Hud"
hud.Parent = pg
local lbl = Instance.new("TextLabel")
lbl.Name = "Shimmer"
lbl.Text = "0"
lbl.Parent = hud

local portal = Instance.new("SurfaceGui")
portal.Name = "PortalSurface"
portal.Adornee = board
portal.Parent = pg
local plbl = Instance.new("TextLabel")
plbl.Name = "PortalLabel"
plbl.Text = "A"
plbl.Parent = portal

local nested = Instance.new("BillboardGui")
nested.Name = "NestedBoard"
nested.Adornee = board
nested.Parent = hud
local nlbl = Instance.new("TextLabel")
nlbl.Name = "NestedLabel"
nlbl.Text = "X"
nlbl.Parent = nested

local frame = 0
game:GetService("RunService").Heartbeat:Connect(function()
    frame += 1
    -- ScreenGui-only mutations and child churn every frame
    lbl.Text = tostring(frame)
    local popup = Instance.new("Frame")
    popup.Name = "Popup" .. tostring(frame)
    popup.Parent = hud
    if frame == 3 then
        plbl.Text = "B"
        nlbl.Text = "Y"
    end
end)
"#;
    let (takes, scene_bytes, _, _) = run_script_typed(GUI_SCRIPT, 6, StreamOptions { skip_screen_gui: true });
    let scene_dom = rbx_binary::from_reader(scene_bytes.as_slice()).unwrap();
    let tree = shape(&scene_dom);
    // ScreenGui, Shimmer, and Popup frames must NOT be recorded
    assert!(!tree.iter().any(|l| l.contains("ScreenGui") || l.contains("Shimmer") || l.contains("Popup")), "ScreenGui leaked into scene: {tree:?}");
    // Both direct SurfaceGui and nested BillboardGui adorned to Board MUST be recorded
    assert!(tree.iter().any(|l| l.contains("SurfaceGui PortalSurface")), "direct adorned SurfaceGui missing: {tree:?}");
    assert!(tree.iter().any(|l| l.contains("BillboardGui NestedBoard")), "nested adorned BillboardGui missing: {tree:?}");
    // Steady-state ScreenGui-only frames (1, 2, 4, 5, 6) must produce zero ScreenGui actions
    let mut saw_portal_update = false;
    let mut saw_nested_update = false;
    let mut id_to_name: std::collections::HashMap<u32, String> = std::collections::HashMap::new();
    for take in &takes {
        for inst in &take.instances {
            id_to_name.insert(inst.record_id, inst.name.clone());
        }
        for action in &take.actions {
            if let DeltaAction::Set { target: DeltaTarget::Record(id), property, .. } = action {
                let name = id_to_name.get(id).map(String::as_str).unwrap_or("");
                assert_ne!(name, "Shimmer", "ScreenGui TextLabel update leaked across bridge");
                if name == "PortalLabel" && property.as_str() == "Text" {
                    saw_portal_update = true;
                }
                if name == "NestedLabel" && property.as_str() == "Text" {
                    saw_nested_update = true;
                }
            }
        }
    }
    assert!(saw_portal_update, "adorned SurfaceGui update was dropped");
    assert!(saw_nested_update, "nested adorned BillboardGui update was dropped");
}

#[test]
fn nested_bone_chain_matches_serialized_take_byte_for_byte() {
    if !super::typed_delta_enabled() {
        return;
    }
    const BONE_SCRIPT: &str = r#"
local root = Instance.new("Part")
root.Name = "RigPart"
root.Anchored = true
root.CFrame = CFrame.new(1, 2, 3)
root.Parent = workspace

local bones = {}
local parent = root
for i = 1, 5 do
    local b = Instance.new("Bone")
    b.Name = "B" .. tostring(i)
    b.CFrame = CFrame.new(0, 1, 0)
    b.Parent = parent
    bones[i] = b
    parent = b
end
local tip = Instance.new("Attachment")
tip.Name = "Tip"
tip.CFrame = CFrame.new(0.5, 0, 0)
tip.Parent = parent

local frame = 0
game:GetService("RunService").Heartbeat:Connect(function()
    frame += 1
    root.CFrame = CFrame.new(frame, 2, 3) * CFrame.Angles(0, frame * 0.1, 0)
    for i = 1, 5 do
        bones[i].Transform = CFrame.Angles(frame * 0.05 * i, 0, 0)
    end
    tip.CFrame = CFrame.new(0.5, frame * 0.02, 0)
end)
"#;
    let (_, typed_scene, typed_pb, typed_cam) = run_script_typed(BONE_SCRIPT, 8, StreamOptions::default());
    let (ser_scene, ser_pb, ser_cam) = run_script_serialized_bytes(BONE_SCRIPT, 8, StreamOptions::default());
    assert_eq!(typed_scene, ser_scene);
    assert_eq!(typed_pb, ser_pb);
    assert_eq!(typed_cam, ser_cam);
}

#[test]
fn typed_delta_actions_preserve_integer_enum_and_float_values() {
    if !super::typed_delta_enabled() {
        return;
    }
    // Direct lossless round-trip check for every serde_json::Number representation
    for (sample, expect_int, expect_uint, expect_float) in [
        (serde_json::json!(-3i64), Some(-3i64), None, Some(-3.0)),
        (serde_json::json!(21u16), Some(21i64), Some(21u64), Some(21.0)),
        (serde_json::json!(u64::MAX), None, Some(u64::MAX), Some(u64::MAX as f64)),
        (serde_json::json!(0.25f64), None, None, Some(0.25)),
        (serde_json::json!(288.0f64), None, None, Some(288.0)),
    ] {
        let roundtripped = DeltaValue::from_json(&sample).to_json();
        assert_eq!(roundtripped, sample, "DeltaValue roundtrip changed JSON representation for {sample}");
        assert_eq!(roundtripped.as_i64(), expect_int);
        assert_eq!(roundtripped.as_u64(), expect_uint);
        assert_eq!(roundtripped.as_f64(), expect_float);
    }

    const VALUE_SCRIPT: &str = r#"
local Players = game:GetService("Players")
local p = Instance.new("Part")
p.Name = "PropPart"
p.Anchored = true
p.Parent = workspace
local bb = Instance.new("BillboardGui")
bb.Name = "PropBoard"
bb.Parent = p
local lbl = Instance.new("TextLabel")
lbl.Name = "PropLabel"
lbl.ZIndex = 1
lbl.Visible = true
lbl.Parent = bb

local frame = 0
game:GetService("RunService").Heartbeat:Connect(function()
    frame += 1
    if frame == 2 then
        p.Material = Enum.Material.Neon
        p.Transparency = 0.25
        lbl.Visible = false
        lbl.ZIndex = -3
        Players.LocalPlayer.TeamColor = BrickColor.new("Bright red")
    end
end)
"#;
    let (typed_takes, _, typed_pb, _) = run_script_typed(VALUE_SCRIPT, 4, StreamOptions::default());
    let written_pb: Json = serde_json::from_slice(&typed_pb).unwrap();
    let written_actions = written_pb["actions"].as_array().unwrap();
    let typed_actions: Vec<DeltaAction> = typed_takes.into_iter().flat_map(|t| t.actions).collect();
    assert_eq!(typed_actions.len(), written_actions.len());

    let mut saw_team_color_int = false;
    let mut saw_material = false;
    let mut saw_zindex = false;
    let mut saw_transparency = false;
    let mut saw_visible_bool = false;
    for (typed_act, written_act) in typed_actions.iter().zip(written_actions) {
        if let DeltaAction::Set { property, value, .. } = typed_act {
            let roundtripped = value.to_json();
            let expected = &written_act["set"][property.as_str()];
            assert_eq!(&roundtripped, expected, "JSON mismatch for {property}");
            match property.as_str() {
                "TeamColor" => {
                    assert!(matches!(value, DeltaValue::Int(21) | DeltaValue::Uint(21)), "BrickColor TeamColor lost integer tag: {value:?}");
                    assert_eq!(roundtripped.as_u64(), Some(21));
                    saw_team_color_int = true;
                }
                "Material" => {
                    assert_eq!(roundtripped.as_f64(), Some(288.0));
                    saw_material = true;
                }
                "ZIndex" => {
                    assert_eq!(roundtripped.as_f64(), Some(-3.0));
                    saw_zindex = true;
                }
                "Transparency" => {
                    assert_eq!(value, &DeltaValue::Float(0.25));
                    assert_eq!(roundtripped.as_f64(), Some(0.25));
                    saw_transparency = true;
                }
                "Visible" => {
                    assert_eq!(value, &DeltaValue::Bool(false));
                    saw_visible_bool = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_team_color_int, "missing BrickColor TeamColor action");
    assert!(saw_material, "missing Material action");
    assert!(saw_zindex, "missing ZIndex action");
    assert!(saw_transparency, "missing Transparency action");
    assert!(saw_visible_bool, "missing Visible action");
}

/// Finding 1: off-tree `Clouds` property writes before parenting to `workspace.Terrain` after frame 0
/// (and temporary unparent + modify + reparent) must be recorded identically to `walk_every_frame`.
#[test]
fn off_tree_clouds_writes_before_parenting_after_frame_zero_are_recorded() {
    const CLOUDS_SCRIPT: &str = r#"
local frame = 0
local clouds
game:GetService("RunService").Heartbeat:Connect(function()
    frame += 1
    if frame == 2 then
        clouds = Instance.new("Clouds")
        clouds.Cover = 0.85
        clouds.Density = 0.25
        clouds.Color = Color3.new(1, 0, 0)
        clouds.Parent = workspace.Terrain
    elseif frame == 4 then
        clouds.Parent = nil
        clouds.Cover = 0.4
        clouds.Parent = workspace.Terrain
    end
end)
"#;
    let (_, ser_pb, _) = run_script_serialized_bytes(CLOUDS_SCRIPT, 5, StreamOptions::default());
    let written_pb: Json = serde_json::from_slice(&ser_pb).unwrap();
    let written_actions = written_pb["actions"].as_array().unwrap();
    let clouds_sets: Vec<(String, Json)> = written_actions
        .iter()
        .filter(|a| a["target"].as_str() == Some("Workspace.Terrain.Clouds"))
        .flat_map(|a| {
            a["set"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(clouds_sets.iter().any(|(k, v)| k == "Cover" && v.as_f64() == Some(0.85)), "missing initial off-tree Clouds.Cover: {clouds_sets:?}");
    assert!(clouds_sets.iter().any(|(k, v)| k == "Density" && v.as_f64() == Some(0.25)), "missing initial off-tree Clouds.Density: {clouds_sets:?}");
    assert!(clouds_sets.iter().any(|(k, _)| k == "Color"), "missing initial off-tree Clouds.Color: {clouds_sets:?}");
    assert!(clouds_sets.iter().any(|(k, v)| k == "Cover" && v.as_f64() == Some(0.4)), "missing re-parented Clouds.Cover: {clouds_sets:?}");

    if !super::typed_delta_enabled() {
        return;
    }
    let (typed_takes, _, typed_pb, _) = run_script_typed(CLOUDS_SCRIPT, 5, StreamOptions::default());
    assert_eq!(typed_pb, ser_pb, "playback.json differed between take_typed and take for off-tree Clouds");
    let typed_clouds_props: Vec<String> = typed_takes
        .iter()
        .flat_map(|t| t.actions.iter())
        .filter_map(|a| match a {
            DeltaAction::Set { target: DeltaTarget::Clouds, property, .. } => Some(property.to_string()),
            _ => None,
        })
        .collect();
    assert!(typed_clouds_props.iter().any(|p| p == "Cover"), "take_typed missed Clouds.Cover: {typed_clouds_props:?}");
    assert!(typed_clouds_props.iter().any(|p| p == "Density"), "take_typed missed Clouds.Density: {typed_clouds_props:?}");
    assert!(typed_clouds_props.iter().any(|p| p == "Color"), "take_typed missed Clouds.Color: {typed_clouds_props:?}");
}

/// Finding 2: a `Visibility::Detach` instance that leaves and returns under another parent
/// (and later leaves and returns again under that new parent) must emit the current `parent_record`,
/// never its stale initial `record.parent`.
#[test]
fn detach_visibility_leave_and_return_under_new_parent_emits_current_parent_record() {
    if !super::typed_delta_enabled() {
        return;
    }
    const DETACH_SCRIPT: &str = r#"
local partA = Instance.new("Part")
partA.Name = "PartA"
partA.Anchored = true
partA.Parent = workspace

local partB = Instance.new("Part")
partB.Name = "PartB"
partB.Anchored = true
partB.Parent = workspace

local mesh = Instance.new("SpecialMesh")
mesh.Name = "MovingMesh"
mesh.Parent = partA

local frame = 0
game:GetService("RunService").Heartbeat:Connect(function()
    frame += 1
    if frame == 1 then
        mesh.Parent = nil
    elseif frame == 2 then
        mesh.Parent = partB
    elseif frame == 3 then
        mesh.Parent = nil
    elseif frame == 4 then
        mesh.Parent = partB
    end
end)
"#;
    let (typed_takes, _, _, _) = run_script_typed(DETACH_SCRIPT, 5, StreamOptions::default());
    let mut name_to_id: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut mesh_parents: Vec<(Option<u32>, String)> = Vec::new();
    for take in &typed_takes {
        for inst in &take.instances {
            name_to_id.insert(inst.name.clone(), inst.record_id);
        }
        let mesh_id = name_to_id["MovingMesh"];
        for action in &take.actions {
            if let DeltaAction::Parent { record_id, parent_record, parent_path, .. } = action
                && *record_id == mesh_id
            {
                mesh_parents.push((*parent_record, parent_path.clone()));
            }
        }
    }
    let part_b_id = name_to_id["PartB"];
    assert!(!mesh_parents.is_empty(), "expected Parent actions for MovingMesh");
    let saw_part_b = mesh_parents.iter().filter(|(_, p)| p == "PartB").count();
    assert!(saw_part_b >= 2, "expected MovingMesh to return under PartB twice, got {mesh_parents:?}");
    for (parent_record, parent_path) in &mesh_parents {
        if parent_path == "PartB" {
            assert_eq!(*parent_record, Some(part_b_id), "stale parent_record emitted for PartB: {mesh_parents:?}");
        } else if parent_path.is_empty() {
            assert_eq!(*parent_record, None, "detach parent_record must be None: {mesh_parents:?}");
        }
    }
}

/// Finding 3: `R_ENGINE_TYPED_DELTA=0` disables `take_typed`, `skip_screen_gui`, and all new recorder fast paths.
#[test]
fn typed_delta_kill_switch_restores_legacy_path() {
    let exe = std::env::current_exe().expect("test executable");
    let output = std::process::Command::new(exe)
        .env("R_ENGINE_TYPED_DELTA", "0")
        .arg("--exact")
        .arg("record::stream_tests::kill_switch_child_check")
        .arg("--nocapture")
        .output()
        .expect("spawn kill_switch_child_check");
    assert!(
        output.status.success(),
        "R_ENGINE_TYPED_DELTA=0 child check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn kill_switch_child_check() {
    if std::env::var("R_ENGINE_TYPED_DELTA").ok().as_deref().map(str::trim) != Some("0") {
        return;
    }
    assert!(!super::typed_delta_enabled(), "typed_delta_enabled() must be false when R_ENGINE_TYPED_DELTA=0");

    const SCRIPT_KS: &str = r#"
local Players = game:GetService("Players")
local pg = Players.LocalPlayer:FindFirstChildOfClass("PlayerGui")
if not pg then
    pg = Instance.new("PlayerGui")
    pg.Parent = Players.LocalPlayer
end
local hud = Instance.new("ScreenGui")
hud.Name = "KillSwitchHud"
hud.Parent = pg
local lbl = Instance.new("TextLabel")
lbl.Name = "Status"
lbl.Text = "A"
lbl.Parent = hud

local frame = 0
game:GetService("RunService").Heartbeat:Connect(function()
    frame += 1
    if frame == 2 then
        lbl.Text = "B"
        local c = Instance.new("Clouds")
        c.Cover = 0.7
        c.Parent = workspace.Terrain
    end
end)
"#;
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let recorder = Recorder::install(&engine, 60.0);
    // Even if caller asks for skip_screen_gui: true, R_ENGINE_TYPED_DELTA=0 forces legacy ScreenGui recording.
    recorder.stream_with(StreamOptions { skip_screen_gui: true });
    assert!(!recorder.inner.borrow().fast_paths, "fast_paths must be disabled under R_ENGINE_TYPED_DELTA=0");
    assert!(!recorder.inner.borrow().skip_screen_gui, "skip_screen_gui must be forced off under R_ENGINE_TYPED_DELTA=0");
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Harness")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let function = lua.load(SCRIPT_KS).set_name("=Harness").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("harness failed: {message}");
    }
    recorder.sample(&engine, 0);
    assert!(recorder.take_typed().is_none(), "take_typed() must return None when R_ENGINE_TYPED_DELTA=0");
    assert!(recorder.take().is_some(), "take() must still work when R_ENGINE_TYPED_DELTA=0");
    for frame in 1..=3 {
        scheduler::step(&lua, &engine, Some(1.0 / 60.0)).expect("frame");
        recorder.sample(&engine, frame);
        assert!(recorder.take_typed().is_none(), "take_typed() must stay None on frame {frame}");
        assert!(recorder.take().is_some());
    }
    let out = std::env::temp_dir().join(format!("r-engine-ks-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    recorder.write(&engine, &out, Map::new()).expect("write");
    let scene = rbx_binary::from_reader(std::fs::read(out.join("scene.rbxm")).unwrap().as_slice()).unwrap();
    let playback: Json = serde_json::from_str(&std::fs::read_to_string(out.join("playback.json")).unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    drop(lua);
    engine.teardown();

    let tree = shape(&scene);
    assert!(tree.iter().any(|l| l.contains("ScreenGui KillSwitchHud")), "R_ENGINE_TYPED_DELTA=0 must keep ScreenGui in scene.rbxm: {tree:?}");
    let actions = playback["actions"].as_array().unwrap();
    assert!(actions.iter().any(|a| a["target"].as_str() == Some("Workspace.Terrain.Clouds")), "R_ENGINE_TYPED_DELTA=0 must record off-tree Clouds: {actions:?}");
}

/// Finding 4: `needs_walk` must not skip `walk_world` when `PlayerGui` is detached (even with only an adorned
/// `BillboardGui` and `skip_screen_gui = false`), when a second `PlayerGui` takes over, or when `Teams`,
/// `Players`, or `Lighting` is detached at the DOM level.
#[test]
fn needs_walk_detects_player_gui_removal_second_player_gui_fallback_and_service_detach() {
    fn run_case(walk_always: bool, mode: &str) -> (Vec<u8>, Vec<u8>) {
        let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
        let lua = Lua::new();
        engine_lua::start(&lua, &engine).expect("start");
        let recorder = Recorder::install(&engine, 60.0);
        if walk_always {
            recorder.walk_every_frame();
        }
        recorder.stream_with(StreamOptions { skip_screen_gui: false });

        let existing_teams = crate::services::find_service(&engine, engine.world().game, "Teams");
        let players_id = crate::services::find_service(&engine, engine.world().game, "Players").unwrap();
        let lighting_id = crate::services::find_service(&engine, engine.world().game, "Lighting").unwrap();
        let (pg1, pg2, teams_id, board, tag1, tag2, adornee_name) = {
            let mut state = engine.state.borrow_mut();
            let world = engine.world();
            let part_cls = engine.reflection.class_id("Part").unwrap();
            let bb_cls = engine.reflection.class_id("BillboardGui").unwrap();
            let pg_cls = engine.reflection.class_id("PlayerGui").unwrap();
            let team_cls = engine.reflection.class_id("Team").unwrap();
            let bloom_cls = engine.reflection.class_id("BloomEffect").unwrap();
            let adornee_name = engine.reflection.name_id("Adornee").unwrap();

            let board = crate::instance::create_named(&mut state, &engine.reflection, part_cls, "Board");
            state.dom.attach(board, world.workspace);

            let local = world.local_player.expect("local player");
            let pg1 = state
                .dom
                .children_of(local)
                .iter()
                .copied()
                .find(|&c| engine.reflection.class(state.dom.at(c).class).name.as_ref() == "PlayerGui")
                .unwrap_or_else(|| {
                    let pg = crate::instance::create_named(&mut state, &engine.reflection, pg_cls, "PlayerGui");
                    state.dom.attach(pg, local);
                    pg
                });
            let tag1 = crate::instance::create_named(&mut state, &engine.reflection, bb_cls, "WorldTag");
            state.dom.attach(tag1, pg1);

            let (pg2, tag2) = if mode == "second_pg" {
                let second = crate::instance::create_named(&mut state, &engine.reflection, pg_cls, "PlayerGui");
                state.dom.attach(second, local);
                let tag2 = crate::instance::create_named(&mut state, &engine.reflection, bb_cls, "BackupTag");
                state.dom.attach(tag2, second);
                (Some(second), Some(tag2))
            } else {
                (None, None)
            };

            let teams_id = existing_teams.unwrap_or_else(|| {
                let t_svc_cls = engine.reflection.class_id("Teams").unwrap();
                let t_svc = crate::instance::create_named(&mut state, &engine.reflection, t_svc_cls, "Teams");
                state.dom.attach(t_svc, world.game);
                t_svc
            });
            let red = crate::instance::create_named(&mut state, &engine.reflection, team_cls, "Red");
            state.dom.attach(red, teams_id);

            let bloom = crate::instance::create_named(&mut state, &engine.reflection, bloom_cls, "Glow");
            state.dom.attach(bloom, lighting_id);

            (pg1, pg2, teams_id, board, tag1, tag2, adornee_name)
        };
        crate::lua::instance::set_property(&engine, tag1, adornee_name, crate::value::Value::Instance(board));
        if let Some(tag2) = tag2 {
            crate::lua::instance::set_property(&engine, tag2, adornee_name, crate::value::Value::Instance(board));
        }

        recorder.sample(&engine, 0);
        if super::typed_delta_enabled() {
            let _ = recorder.take_typed().expect("typed take");
        } else {
            let _ = recorder.take().expect("take");
        }

        {
            let mut state = engine.state.borrow_mut();
            match mode {
                "detach_pg" | "second_pg" => {
                    let _ = pg2;
                    state.dom.detach(pg1);
                }
                "detach_services" => {
                    state.dom.detach(teams_id);
                    state.dom.detach(lighting_id);
                }
                "detach_players" => {
                    state.dom.detach(players_id);
                }
                _ => unreachable!(),
            }
        }
        recorder.sample(&engine, 1);
        if super::typed_delta_enabled() {
            let _ = recorder.take_typed().expect("typed take");
        } else {
            let _ = recorder.take().expect("take");
        }

        let out = std::env::temp_dir().join(format!(
            "r-engine-nw-{mode}-{walk_always}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        recorder.write(&engine, &out, Map::new()).expect("write");
        let scene = std::fs::read(out.join("scene.rbxm")).unwrap();
        let playback = std::fs::read(out.join("playback.json")).unwrap();
        let _ = std::fs::remove_dir_all(&out);
        drop(lua);
        engine.teardown();
        (scene, playback)
    }

    for mode in ["detach_pg", "second_pg", "detach_services", "detach_players"] {
        let (got_scene, got_pb) = run_case(false, mode);
        let (want_scene, want_pb) = run_case(true, mode);
        assert_eq!(got_scene, want_scene, "needs_walk diverged in scene.rbxm for mode={mode}");
        assert_eq!(
            String::from_utf8_lossy(&got_pb),
            String::from_utf8_lossy(&want_pb),
            "needs_walk diverged in playback.json for mode={mode}"
        );
    }
}

/// Finding 5: calling `sample()` twice for the same `frame` with a `take()`/`take_typed()` in between
/// must keep applied takes and `Recorder::write()` identical (lazy `ActionRef` must not read mutated values).
#[test]
fn resampling_same_frame_keeps_takes_and_written_recording_identical() {
    for use_typed in [false, true] {
        if use_typed && !super::typed_delta_enabled() {
            continue;
        }
        let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
        let lua = Lua::new();
        engine_lua::start(&lua, &engine).expect("start");
        let recorder = Recorder::install(&engine, 60.0);
        recorder.stream();

        let (part_id, beam_id, a0_id, a1_id, trans_name, att0_name) = {
            let mut state = engine.state.borrow_mut();
            let world = engine.world();
            let part_cls = engine.reflection.class_id("Part").unwrap();
            let att_cls = engine.reflection.class_id("Attachment").unwrap();
            let beam_cls = engine.reflection.class_id("Beam").unwrap();
            let p = crate::instance::create_named(&mut state, &engine.reflection, part_cls, "P");
            state.dom.attach(p, world.workspace);
            let a0 = crate::instance::create_named(&mut state, &engine.reflection, att_cls, "A0");
            state.dom.attach(a0, p);
            let a1 = crate::instance::create_named(&mut state, &engine.reflection, att_cls, "A1");
            state.dom.attach(a1, p);
            let beam = crate::instance::create_named(&mut state, &engine.reflection, beam_cls, "B");
            state.dom.attach(beam, p);
            (p, beam, a0, a1, engine.reflection.name_id("Transparency").unwrap(), engine.reflection.name_id("Attachment0").unwrap())
        };

        recorder.sample(&engine, 0);
        let mut taken_trans = Vec::new();
        let mut taken_refs = Vec::new();
        let mut record_take = |rec: &Recorder, id_to_name: &mut std::collections::HashMap<u32, String>| {
            if use_typed {
                let delta = rec.take_typed().expect("typed take");
                for inst in &delta.instances {
                    id_to_name.insert(inst.record_id, inst.name.clone());
                }
                for act in delta.actions {
                    match act {
                        DeltaAction::Set { property, value, .. } if property.as_str() == "Transparency" => {
                            taken_trans.push(value.to_json());
                        }
                        DeltaAction::SetRef { property, target_record, .. } if property.as_str() == "Attachment0" => {
                            taken_refs.push(target_record.and_then(|id| id_to_name.get(&id).cloned()));
                        }
                        _ => {}
                    }
                }
            } else {
                let streamed = rec.take().expect("take");
                let pb: Json = serde_json::from_slice(&streamed.playback).unwrap();
                for act in pb["actions"].as_array().unwrap() {
                    if let Some(v) = act["set"].get("Transparency") {
                        taken_trans.push(v.clone());
                    }
                    if let Some(v) = act["set"].get("Attachment0") {
                        taken_refs.push(v.as_str().map(|s| s.rsplit('.').next().unwrap_or(s).to_string()));
                    }
                }
            }
        };
        let mut id_to_name = std::collections::HashMap::new();
        record_take(&recorder, &mut id_to_name);

        // First sample at frame 1: Transparency = 0.25, Attachment0 = A0
        crate::lua::instance::set_property(&engine, part_id, trans_name, crate::value::Value::Number(0.25));
        crate::lua::instance::set_property(&engine, beam_id, att0_name, crate::value::Value::Instance(a0_id));
        recorder.sample(&engine, 1);
        record_take(&recorder, &mut id_to_name);

        // Second sample at the SAME frame 1: Transparency = 0.75, Attachment0 = A1
        crate::lua::instance::set_property(&engine, part_id, trans_name, crate::value::Value::Number(0.75));
        crate::lua::instance::set_property(&engine, beam_id, att0_name, crate::value::Value::Instance(a1_id));
        recorder.sample(&engine, 1);
        record_take(&recorder, &mut id_to_name);

        let out = std::env::temp_dir().join(format!(
            "r-engine-resample-{use_typed}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        recorder.write(&engine, &out, Map::new()).expect("write");
        let written: Json = serde_json::from_str(&std::fs::read_to_string(out.join("playback.json")).unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&out);
        drop(lua);
        engine.teardown();

        let written_trans: Vec<Json> = written["actions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["set"].get("Transparency").cloned())
            .collect();
        let written_refs: Vec<Option<String>> = written["actions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["set"].get("Attachment0").map(|v| v.as_str().map(|s| s.rsplit('.').next().unwrap_or(s).to_string())))
            .collect();
        assert_eq!(taken_trans, written_trans, "use_typed={use_typed}: Transparency takes diverged from written playback.json");
        assert_eq!(taken_refs, written_refs, "use_typed={use_typed}: Attachment0 takes diverged from written playback.json");
    }
}

/// Finding 6: `skip_screen_gui = true` must not descend through `Walk::Skip` (`Configuration`, `LocalScript`)
/// or `Walk::Closed` (`Humanoid`) containers inside a `ScreenGui`, matching `skip_screen_gui = false`.
#[test]
fn skip_screen_gui_respects_walk_skip_and_closed_containers() {
    if !super::typed_delta_enabled() {
        return;
    }
    const CONTAINER_SCRIPT: &str = r#"
local Players = game:GetService("Players")
local pg = Players.LocalPlayer:FindFirstChildOfClass("PlayerGui")
if not pg then
    pg = Instance.new("PlayerGui")
    pg.Parent = Players.LocalPlayer
end
local board = Instance.new("Part")
board.Name = "Board"
board.Anchored = true
board.Parent = workspace

local hud = Instance.new("ScreenGui")
hud.Name = "Hud"
hud.Parent = pg

local cfg = Instance.new("Configuration")
cfg.Name = "Config"
cfg.Parent = hud
local b_cfg = Instance.new("BillboardGui")
b_cfg.Name = "SkippedConfigBoard"
b_cfg.Adornee = board
b_cfg.Parent = cfg

local scr = Instance.new("LocalScript")
scr.Name = "Script"
scr.Parent = hud
local b_scr = Instance.new("BillboardGui")
b_scr.Name = "SkippedScriptBoard"
b_scr.Adornee = board
b_scr.Parent = scr

local hum = Instance.new("Humanoid")
hum.Name = "ClosedHum"
hum.Parent = hud
local b_hum = Instance.new("BillboardGui")
b_hum.Name = "ClosedHumBoard"
b_hum.Adornee = board
b_hum.Parent = hum

local frame = Instance.new("Frame")
frame.Name = "OpenFrame"
frame.Parent = hud
local b_ok = Instance.new("BillboardGui")
b_ok.Name = "AllowedBoard"
b_ok.Adornee = board
b_ok.Parent = frame
"#;
    let (_, skipped_scene, _, _) = run_script_typed(CONTAINER_SCRIPT, 2, StreamOptions { skip_screen_gui: true });
    let (_, full_scene, _, _) = run_script_typed(CONTAINER_SCRIPT, 2, StreamOptions { skip_screen_gui: false });
    let skipped_tree = shape(&rbx_binary::from_reader(skipped_scene.as_slice()).unwrap());
    let full_tree = shape(&rbx_binary::from_reader(full_scene.as_slice()).unwrap());

    let world_boards = |tree: &[String]| -> Vec<String> {
        tree.iter().filter(|l| l.contains("BillboardGui")).cloned().collect()
    };
    assert_eq!(world_boards(&skipped_tree), world_boards(&full_tree), "skip_screen_gui diverged on nested world GUIs");
    assert!(skipped_tree.iter().any(|l| l.contains("BillboardGui AllowedBoard")), "AllowedBoard missing: {skipped_tree:?}");
    assert!(!skipped_tree.iter().any(|l| l.contains("SkippedConfigBoard")), "Walk::Skip Configuration leaked: {skipped_tree:?}");
    assert!(!skipped_tree.iter().any(|l| l.contains("SkippedScriptBoard")), "Walk::Skip LocalScript leaked: {skipped_tree:?}");
    assert!(!skipped_tree.iter().any(|l| l.contains("ClosedHumBoard")), "Walk::Closed Humanoid leaked: {skipped_tree:?}");
}

/// Finding 7: `player_gui_no_world` advances its checked epoch after verifying a mutated `ScreenGui`
/// holds no world GUIs and prunes destroyed `ScreenGui`s so the cache stays bounded.
#[test]
fn player_gui_no_world_prunes_destroyed_screen_guis_and_advances_cache_epoch() {
    if !super::typed_delta_enabled() {
        return;
    }
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let recorder = Recorder::install(&engine, 60.0);
    recorder.stream_with(StreamOptions { skip_screen_gui: true });

    let (pg, hud1, hud2, frame_cls, sg_cls) = {
        let mut state = engine.state.borrow_mut();
        let world = engine.world();
        let local = world.local_player.expect("local player");
        let pg_cls = engine.reflection.class_id("PlayerGui").unwrap();
        let sg_cls = engine.reflection.class_id("ScreenGui").unwrap();
        let frame_cls = engine.reflection.class_id("Frame").unwrap();
        let pg = state
            .dom
            .children_of(local)
            .iter()
            .copied()
            .find(|&c| engine.reflection.class(state.dom.at(c).class).name.as_ref() == "PlayerGui")
            .unwrap_or_else(|| {
                let id = crate::instance::create_named(&mut state, &engine.reflection, pg_cls, "PlayerGui");
                state.dom.attach(id, local);
                id
            });
        let hud1 = crate::instance::create_named(&mut state, &engine.reflection, sg_cls, "Hud1");
        state.dom.attach(hud1, pg);
        let hud2 = crate::instance::create_named(&mut state, &engine.reflection, sg_cls, "Hud2");
        state.dom.attach(hud2, pg);
        (pg, hud1, hud2, frame_cls, sg_cls)
    };
    recorder.sample(&engine, 0);
    let _ = recorder.take_typed();
    let epoch0 = recorder.inner.borrow().player_gui_no_world[&hud1];

    // Frame 1: mutate Hud1 (still no world GUI) -> needs_walk checks Hud1 and advances its cached epoch
    {
        let mut state = engine.state.borrow_mut();
        let child = crate::instance::create_named(&mut state, &engine.reflection, frame_cls, "F1");
        state.dom.attach(child, hud1);
    }
    recorder.sample(&engine, 1);
    let _ = recorder.take_typed();
    let epoch1 = recorder.inner.borrow().player_gui_no_world[&hud1];
    assert!(epoch1 > epoch0, "Hud1 cached epoch did not advance after verification ({epoch0} -> {epoch1})");
    assert!(engine.state.borrow().dom.shape_mark(hud1) < epoch1, "Hud1 would be re-walked on next PlayerGui edit");

    // Frames 2..40: spawn and destroy many temporary ScreenGuis -> cache must prune destroyed ids
    for f in 2..=40u32 {
        let temp = {
            let mut state = engine.state.borrow_mut();
            let sg = crate::instance::create_named(&mut state, &engine.reflection, sg_cls, &format!("Temp{f}"));
            state.dom.attach(sg, pg);
            sg
        };
        recorder.sample(&engine, f);
        let _ = recorder.take_typed();
        {
            let mut state = engine.state.borrow_mut();
            state.dom.detach(temp);
            let f2 = crate::instance::create_named(&mut state, &engine.reflection, frame_cls, &format!("T{f}"));
            state.dom.attach(f2, hud2);
        }
    }
    recorder.sample(&engine, 41);
    let _ = recorder.take_typed();
    let live_count = engine.state.borrow().dom.children_of(pg).len();
    let cache_len = recorder.inner.borrow().player_gui_no_world.len();
    assert!(cache_len <= live_count * 2 + 16, "player_gui_no_world leaked destroyed ScreenGuis: cache={cache_len}, live={live_count}");

    drop(lua);
    engine.teardown();
}

/// A NaN `Camera.FieldOfView` reaches `DeltaCameraKey.fov` as it is: r-object applies its own rule.
#[test]
fn non_finite_camera_fov_is_carried_in_typed_take() {
    if !super::typed_delta_enabled() {
        return;
    }
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let recorder = Recorder::install(&engine, 60.0);
    recorder.stream();
    let (cam_id, fov_name) = {
        let cam = crate::world::camera::current(&engine).expect("camera");
        (cam, engine.reflection.name_id("FieldOfView").unwrap())
    };
    crate::lua::instance::set_property(&engine, cam_id, fov_name, crate::value::Value::Number(f64::NAN));
    recorder.sample(&engine, 0);
    let delta = recorder.take_typed().expect("typed take");
    assert!(!delta.camera.is_empty(), "expected camera key on frame 0");
    for key in &delta.camera {
        assert!(key.fov.is_nan(), "DeltaCameraKey.fov: {}", key.fov);
    }
    drop(lua);
    engine.teardown();
}

/// N2: when `Lighting` is replaced at the DOM level after frame 0, the dirty skip must still pass writes on
/// the current `Lighting` service (not only the install-time `Lighting` id).
#[test]
fn dirty_skip_records_writes_on_dom_replaced_lighting() {
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let recorder = Recorder::install(&engine, 60.0);
    recorder.stream();

    let old_lighting = crate::services::find_service(&engine, engine.world().game, "Lighting").expect("Lighting");
    recorder.sample(&engine, 0);
    if super::typed_delta_enabled() {
        let _ = recorder.take_typed().expect("typed take");
    } else {
        let _ = recorder.take().expect("take");
    }

    let (new_lighting, clock_name) = {
        let mut state = engine.state.borrow_mut();
        let lighting_cls = engine.reflection.class_id("Lighting").unwrap();
        let clock_name = engine.reflection.name_id("ClockTime").unwrap();
        state.dom.detach(old_lighting);
        let replacement = crate::instance::create_named(&mut state, &engine.reflection, lighting_cls, "Lighting");
        state.dom.attach(replacement, engine.world().game);
        (replacement, clock_name)
    };
    crate::lua::instance::set_property(&engine, new_lighting, clock_name, crate::value::Value::Number(16.0));
    recorder.sample(&engine, 1);

    if super::typed_delta_enabled() {
        let delta = recorder.take_typed().expect("typed take");
        let saw_clock = delta.actions.iter().any(|a| {
            matches!(a, DeltaAction::Set { target: DeltaTarget::Lighting, property, value, .. } if property.as_str() == "ClockTime" && value.to_json().as_f64() == Some(16.0))
        });
        assert!(saw_clock, "take_typed dropped ClockTime=16 on DOM-replaced Lighting: {:?}", delta.actions);
    } else {
        let _ = recorder.take().expect("take");
    }

    let out = std::env::temp_dir().join(format!(
        "r-engine-n2-lighting-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    recorder.write(&engine, &out, Map::new()).expect("write");
    let pb: Json = serde_json::from_str(&std::fs::read_to_string(out.join("playback.json")).unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    drop(lua);
    engine.teardown();

    let saw_written = pb["actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["target"].as_str() == Some("Lighting") && a["set"].get("ClockTime").and_then(Json::as_f64) == Some(16.0));
    assert!(saw_written, "written playback.json missed ClockTime=16 on DOM-replaced Lighting: {pb}");
}

/// N3: `skip_screen_gui = true` must match `skip_screen_gui = false` for an adorned world GUI placed below a
/// `Walk::Skip` container inside an unadorned world GUI nested inside a `ScreenGui` (including an inner `ScreenGui`).
#[test]
fn skip_screen_gui_matches_false_below_walk_skip_in_unadorned_world_gui() {
    if !super::typed_delta_enabled() {
        return;
    }
    const NESTED_WORLD_GUI_SCRIPT: &str = r#"
local Players = game:GetService("Players")
local pg = Players.LocalPlayer:FindFirstChildOfClass("PlayerGui")
if not pg then
    pg = Instance.new("PlayerGui")
    pg.Parent = Players.LocalPlayer
end
local board = Instance.new("Part")
board.Name = "Board"
board.Anchored = true
board.Parent = workspace

local hud = Instance.new("ScreenGui")
hud.Name = "Hud"
hud.Parent = pg

-- Direct Walk::Skip inside ScreenGui: must still be skipped
local directCfg = Instance.new("Configuration")
directCfg.Name = "DirectCfg"
directCfg.Parent = hud
local directSkipped = Instance.new("BillboardGui")
directSkipped.Name = "DirectSkippedBoard"
directSkipped.Adornee = board
directSkipped.Parent = directCfg

-- Unadorned world GUI inside ScreenGui -> Walk::Skip container -> adorned world GUI: must match skip_screen_gui=false
local outer = Instance.new("BillboardGui")
outer.Name = "UnadornedOuter"
outer.Parent = hud
local innerCfg = Instance.new("Configuration")
innerCfg.Name = "InnerCfg"
innerCfg.Parent = outer
local innerBoard = Instance.new("BillboardGui")
innerBoard.Name = "InnerAdornedBoard"
innerBoard.Adornee = board
innerBoard.Parent = innerCfg

-- Nested ScreenGui inside unadorned world GUI -> Walk::Skip -> adorned world GUI: must also match skip_screen_gui=false
local innerScreen = Instance.new("ScreenGui")
innerScreen.Name = "NestedScreen"
innerScreen.Parent = outer
local deepCfg = Instance.new("Configuration")
deepCfg.Name = "DeepCfg"
deepCfg.Parent = innerScreen
local deepBoard = Instance.new("BillboardGui")
deepBoard.Name = "DeepAdornedBoard"
deepBoard.Adornee = board
deepBoard.Parent = deepCfg
"#;
    let (_, skipped_scene, _, _) = run_script_typed(NESTED_WORLD_GUI_SCRIPT, 2, StreamOptions { skip_screen_gui: true });
    let (_, full_scene, _, _) = run_script_typed(NESTED_WORLD_GUI_SCRIPT, 2, StreamOptions { skip_screen_gui: false });
    let skipped_tree = shape(&rbx_binary::from_reader(skipped_scene.as_slice()).unwrap());
    let full_tree = shape(&rbx_binary::from_reader(full_scene.as_slice()).unwrap());

    let world_boards = |tree: &[String]| -> Vec<String> {
        tree.iter().filter(|l| l.contains("BillboardGui")).cloned().collect()
    };
    assert_eq!(world_boards(&skipped_tree), world_boards(&full_tree), "skip_screen_gui diverged on unadorned world GUI subtree");
    assert!(skipped_tree.iter().any(|l| l.contains("BillboardGui InnerAdornedBoard")), "InnerAdornedBoard missing: {skipped_tree:?}");
    assert!(skipped_tree.iter().any(|l| l.contains("BillboardGui DeepAdornedBoard")), "DeepAdornedBoard missing: {skipped_tree:?}");
    assert!(!skipped_tree.iter().any(|l| l.contains("DirectSkippedBoard")), "DirectSkippedBoard leaked: {skipped_tree:?}");
}

/// A `Camera.FieldOfView` that is not finite, or overflows `round()` (`1e305`), reaches
/// `DeltaCameraKey.fov` as `camera.json` spells it.
#[test]
fn huge_camera_fov_is_carried_as_an_infinity_in_typed_take() {
    if !super::typed_delta_enabled() {
        return;
    }
    for bad_fov in [1e305_f64, -1e305_f64, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
        let lua = Lua::new();
        engine_lua::start(&lua, &engine).expect("start");
        let recorder = Recorder::install(&engine, 60.0);
        recorder.stream();
        let (cam_id, fov_name) = {
            let cam = crate::world::camera::current(&engine).expect("camera");
            (cam, engine.reflection.name_id("FieldOfView").unwrap())
        };
        crate::lua::instance::set_property(&engine, cam_id, fov_name, crate::value::Value::Number(bad_fov));
        recorder.sample(&engine, 0);
        let delta = recorder.take_typed().expect("typed take");
        assert!(!delta.camera.is_empty(), "expected camera key for fov={bad_fov}");
        for key in &delta.camera {
            assert_eq!(super::encode::number(key.fov), super::encode::number(bad_fov), "input {bad_fov}");
        }
        drop(lua);
        engine.teardown();
    }
}

/// Parts moving every frame, a property set every frame and now and then, an emitter's bursts and switches, a part coming
/// and going: what a recorder hands over each frame, and how much it holds after each.
const BUSY: &str = r#"
local a = Instance.new("Part")
a.Name = "A"
a.Anchored = true
a.Parent = workspace
local a0 = Instance.new("Attachment")
a0.Name = "A0"
a0.Parent = a
local emitter = Instance.new("ParticleEmitter")
emitter.Parent = a0
local b = Instance.new("Part")
b.Name = "B"
b.Anchored = true
b.Parent = workspace
local frame = 0
game:GetService("RunService").Heartbeat:Connect(function()
    frame += 1
    a.CFrame = CFrame.new(frame * 0.1, 5, 0) * CFrame.Angles(0, frame * 0.05, 0)
    b.CFrame = CFrame.new(0, 3 + math.sin(frame * 0.1), 0)
    b.Transparency = (frame % 7) / 10
    if frame % 10 == 0 then
        b.Color = Color3.new((frame % 3) / 3, 0.5, 0.2)
        emitter:Emit(3)
    end
    if frame % 25 == 0 then
        emitter.Enabled = not emitter.Enabled
    end
    if frame % 50 == 0 then
        local c = Instance.new("Part")
        c.Name = "C"
        c.Parent = workspace
    end
    if frame % 50 == 25 then
        workspace.C:Destroy()
    end
end)
"#;

/// A take's text with each new instance's referent (random) put as the order it first comes in.
fn without_referents(text: &str) -> String {
    const REF: &str = "Ref(Some(";
    let mut seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(at) = rest.find(REF) {
        let start = at + REF.len();
        let len = rest[start..].find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len() - start);
        let count = seen.len();
        let index = *seen.entry(&rest[start..start + len]).or_insert(count);
        out.push_str(&rest[..start]);
        out.push_str(&format!("#{index}"));
        rest = &rest[start + len..];
    }
    out.push_str(rest);
    out
}

/// Each frame's take (as text) of two recorders on one engine running `BUSY`, one keeping its history and one keeping none
/// ([`Recorder::keep_no_history`]), and the entries each holds after each frame.
fn busy_takes(frames: u32) -> [(Vec<String>, Vec<usize>); 2] {
    let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
    let lua = Lua::new();
    engine_lua::start(&lua, &engine).expect("start");
    let recorders = [Recorder::install(&engine, 60.0), Recorder::install(&engine, 60.0)];
    for recorder in &recorders {
        recorder.stream_with(StreamOptions::default());
    }
    recorders[1].keep_no_history();
    let script = {
        let mut state = engine.state.borrow_mut();
        let class = engine.reflection.class_id("ModuleScript").unwrap();
        crate::instance::create_named(&mut state, &engine.reflection, class, "Harness")
    };
    let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
    let function = lua.load(BUSY).set_name("=Harness").set_environment(env).into_function().expect("compile");
    let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
    if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
        panic!("harness failed: {message}");
    }
    let mut out: [(Vec<String>, Vec<usize>); 2] = Default::default();
    for frame in 0..=frames {
        if frame > 0 {
            scheduler::step(&lua, &engine, Some(1.0 / 60.0)).expect("frame");
        }
        for (recorder, (taken, held)) in recorders.iter().zip(out.iter_mut()) {
            recorder.sample(&engine, frame);
            taken.push(without_referents(&format!("{:?}", recorder.take_typed().expect("a typed take"))));
            held.push(recorder.held());
        }
    }
    let dir = std::env::temp_dir().join(format!("r-engine-keep-none-{}", std::process::id()));
    assert!(recorders[1].write(&engine, &dir, Map::new()).is_err(), "a recorder that keeps no history writes no recording");
    assert!(
        recorders[1].inner.borrow().records.iter().all(|r| r.properties.is_empty() && r.references.is_empty()),
        "keep_no_history sheds already-streamed record properties and references"
    );
    assert!(
        recorders[1].inner.borrow().records.iter().all(|r| r.file.is_empty()),
        "keep_no_history compacts already-streamed record file maps into file_hashes"
    );
    drop(recorders);
    drop(lua);
    engine.teardown();
    out
}

#[test]
fn a_recorder_that_keeps_no_history_hands_over_the_same_takes_and_holds_a_frames_worth() {
    if !super::typed_delta_enabled() {
        return;
    }
    let frames = 400;
    let [(kept, kept_held), (forgot, forgot_held)] = busy_takes(frames);
    for (frame, (a, b)) in kept.iter().zip(&forgot).enumerate() {
        if a != b {
            let at = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
            panic!("frame {frame}: the takes differ at byte {at}: {} / {}", &a[at.saturating_sub(120)..(at + 120).min(a.len())], &b[at.saturating_sub(120)..(at + 120).min(b.len())]);
        }
    }
    // (keeping it all, it grows by the frames' keys and changes; keeping none, by the last key of each part that came,
    // fell and went: one every 50 frames)
    assert!(kept_held[frames as usize] > kept_held[100] + 600, "kept: {} after 100 frames, {} after {frames}", kept_held[100], kept_held[frames as usize]);
    let most = *forgot_held[50..].iter().max().unwrap();
    assert!(most <= forgot_held[50] + 16, "keeping none: {} after 50 frames, at most {most} after", forgot_held[50]);
}

/// A change in a ScreenGui makes the recorder look for world GUIs (a SurfaceGui in it can be drawn in the world) in what changed,
/// not through the whole ScreenGui again (a lobby's Windows, 1-2 ms at every change). A HUD of 20 windows of 60 labels changes
/// every frame: a label added, a SurfaceGui put deep in a window found clear before and taken out, a panel built elsewhere with a
/// BillboardGui in it put into a window, the window moved into another ScreenGui and out to the PlayerGui. Every take and the
/// recording are those of walks that list everything; a frame that adds a label looks at a few instances.
/// R_ENGINE_RECORD_WALK_INCREMENTAL=0 looks through every changed ScreenGui whole, as before.
#[test]
fn a_changed_screen_gui_is_looked_through_only_where_it_changed() {
    if !super::typed_delta_enabled() {
        return;
    }
    const SCRIPT: &str = r#"
local Players = game:GetService("Players")
local pg = Players.LocalPlayer:FindFirstChildOfClass("PlayerGui")
if not pg then
    pg = Instance.new("PlayerGui")
    pg.Parent = Players.LocalPlayer
end
local board = Instance.new("Part")
board.Name = "Board"
board.Anchored = true
board.Parent = workspace
local hud = Instance.new("ScreenGui")
hud.Name = "Hud"
local windows = {}
for w = 1, 20 do
    local window = Instance.new("Frame")
    window.Name = "Window" .. w
    for l = 1, 60 do
        local label = Instance.new("TextLabel")
        label.Name = "L" .. l
        Instance.new("UIStroke").Parent = label
        label.Parent = window
    end
    window.Parent = hud
    windows[w] = window
end
hud.Parent = pg
local other = Instance.new("ScreenGui")
other.Name = "Other"
other.Parent = pg
local folder = Instance.new("Folder")
folder.Name = "Folder"
folder.Parent = pg
local sign, panel
local frame = 0
game:GetService("RunService").Heartbeat:Connect(function()
    frame += 1
    if frame == 8 then
        sign = Instance.new("SurfaceGui")
        sign.Name = "Sign"
        Instance.new("TextLabel").Parent = sign
        sign.Adornee = board
        sign.Parent = windows[3].L7
    elseif frame == 12 then
        sign.Parent = nil
    elseif frame == 14 then
        panel = Instance.new("Frame")
        panel.Name = "Panel"
        local tag = Instance.new("BillboardGui")
        tag.Name = "Tag"
        tag.Adornee = board
        Instance.new("Frame").Parent = tag
        tag.Parent = panel
    elseif frame == 16 then
        panel.Parent = windows[5]
    elseif frame == 18 then
        windows[5].Parent = other
    elseif frame == 20 then
        windows[5].Parent = folder
    elseif frame == 22 then
        panel.Parent = nil
        windows[6].Parent = folder
    elseif frame == 24 then
        sign.Parent = windows[6]
    elseif frame == 26 then
        sign:Destroy()
    else
        local label = Instance.new("TextLabel")
        label.Name = "Added" .. frame
        label.Parent = windows[frame % 20 + 1].L1
    end
end)
"#;
    let run = |whole: bool| {
        let engine = Engine::new(Options { mode: "play".into(), ..Options::default() }).expect("engine");
        let lua = Lua::new();
        engine_lua::start(&lua, &engine).expect("start");
        let recorder = Recorder::install(&engine, 60.0);
        recorder.stream_with(StreamOptions { skip_screen_gui: true });
        if whole {
            recorder.walk_whole();
        }
        let script = {
            let mut state = engine.state.borrow_mut();
            let class = engine.reflection.class_id("ModuleScript").unwrap();
            crate::instance::create_named(&mut state, &engine.reflection, class, "Harness")
        };
        let env = engine_lua::modules::environment(&lua, &engine, script).expect("environment");
        let function = lua.load(SCRIPT).set_name("=Harness").set_environment(env).into_function().expect("compile");
        let call = engine_lua::globals::call(&lua, &engine, function, LuaMultiValue::new()).expect("call");
        if let CallOutcome::Failed(message, _) = call.outcome().unwrap() {
            panic!("harness failed: {message}");
        }
        let mut taken = Vec::new();
        let mut looked = Vec::new();
        let mut last = 0;
        for frame in 0..=30u32 {
            if frame > 0 {
                scheduler::step(&lua, &engine, Some(1.0 / 60.0)).expect("frame");
            }
            recorder.sample(&engine, frame);
            // (rbx-dom names each file root with a random referent)
            let take = format!("{:?}", recorder.take_typed().expect("a typed take"));
            taken.push(take.split("Ref(Some(").map(|part| part.trim_start_matches(|c: char| c.is_ascii_digit())).collect::<String>());
            let total = recorder.inner.borrow().gui_looked;
            looked.push(total - last);
            last = total;
        }
        let out = std::env::temp_dir().join(format!("r-engine-typed-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        recorder.write(&engine, &out, Map::new()).expect("write");
        let scene = std::fs::read(out.join("scene.rbxm")).unwrap();
        let playback = std::fs::read_to_string(out.join("playback.json")).unwrap();
        let _ = std::fs::remove_dir_all(&out);
        drop(lua);
        engine.teardown();
        (taken, scene, playback, looked)
    };
    let (whole_taken, whole_scene, whole_playback, _) = run(true);
    let (taken, scene, playback, looked) = run(false);
    for (frame, (a, b)) in whole_taken.iter().zip(&taken).enumerate() {
        assert_eq!(a, b, "the take of frame {frame}");
    }
    assert_eq!(playback, whole_playback);
    assert_eq!(scene, whole_scene);
    assert!(playback.contains("Sign") && playback.contains("Tag"), "the world GUIs put into the windows were recorded: {playback}");
    // (the HUD is 2,400 instances; a label added is seen through its window's, its siblings' and the windows' marks)
    for frame in [3usize, 5, 9, 10, 28, 29] {
        assert!((1..=200).contains(&looked[frame]), "frame {frame} looked at {}: {looked:?}", looked[frame]);
    }
}
