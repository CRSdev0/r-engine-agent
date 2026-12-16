//! Agent tooling tests beyond `inspect`: `--save-out` place snapshots after a run, `Context.Click` / `Context.Type` /
//! `Context.Key` UI interaction, and `Context.GlbBounds`.

use std::path::PathBuf;

use serde_json::Value as Json;

use crate::{
    launch::Host,
    record::run::{self, RecordArgs},
};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-agent-tools-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    dir
}

/// `r-engine run` of `harness` with `extra` arguments, as `run_only` runs it; returns its summary, output lines and root dir
fn run_harness(name: &str, harness: &str, extra: &[&str]) -> (Json, Vec<String>, PathBuf) {
    let dir = scratch(name);
    let file = dir.join("Harness.luau");
    std::fs::write(&file, harness).unwrap();
    let harness = file.to_string_lossy().into_owned();
    let roots = dir.join("empty").to_string_lossy().into_owned();
    let mut words: Vec<String> = vec!["--harness".into(), harness, "--roots".into(), roots, "--seconds".into(), "1".into()];
    words.extend(extra.iter().map(|word| word.to_string()));
    let args: RecordArgs = run::parse(&words, false).unwrap_or_else(|error| panic!("parse: {error}"));
    let summary = run::run_only(&args, &Host::default()).unwrap_or_else(|error| panic!("run: {error}"));
    let lines: Vec<String> = summary["output"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|line| line["kind"] == "print")
        .map(|line| line["message"].as_str().unwrap_or("").to_string())
        .collect();
    (summary, lines, dir)
}

#[test]
fn save_out_writes_generated_place_after_a_script_run() {
    let harness = r#"
return function()
	local part = Instance.new("Part")
	part.Name = "Generated"
	part.Anchored = true
	part.Size = Vector3.new(4, 1, 2)
	part.Position = Vector3.new(1, 2, 3)
	part:SetAttribute("Kind", "made-by-run")
	part.Parent = workspace
	local folder = Instance.new("Folder")
	folder.Name = "GeneratedFolder"
	folder.Parent = game:GetService("ReplicatedStorage")
	local marker = Instance.new("StringValue")
	marker.Name = "Marker"
	marker.Value = "yes"
	marker.Parent = folder
	print("@done")
end
"#;
    let dir = scratch("save-out");
    let out = dir.join("saved.rbxlx");
    let (summary, lines, run_dir) = run_harness(
        "save-out-run",
        harness,
        &["--run-context", "server", "--save-out", &out.to_string_lossy()],
    );
    assert_eq!(lines, vec!["@done"], "{lines:?}");
    assert_eq!(summary["status"], "ok", "{summary}");
    let save = &summary["saveOut"];
    assert_eq!(save["format"], "rbxlx", "{save}");
    assert_eq!(save["out"].as_str().unwrap(), out.to_string_lossy().as_ref());
    assert!(save["bytes"].as_u64().unwrap() > 0);
    assert!(save["instances"].as_u64().unwrap() >= 2, "{save}");
    assert_eq!(save["warnings"].as_array().unwrap().len(), 0, "{save}");
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("Generated"), "{text}");
    assert!(text.contains("GeneratedFolder"), "{text}");
    assert!(!text.contains("RInterfaceFixtures"), "the harness fixture folder must stay out of the saved place");

    // The saved place loads back with the script-created instances and their properties.
    let verify = r#"
return function()
	local part = workspace:FindFirstChild("Generated")
	print(string.format("part %s %s %s %s", tostring(part ~= nil), tostring(part and part:GetAttribute("Kind")), tostring(part and part.Size == Vector3.new(4, 1, 2)), tostring(part and part.Position == Vector3.new(1, 2, 3))))
	local storage = game:GetService("ReplicatedStorage")
	local marker = storage:FindFirstChild("GeneratedFolder") and storage.GeneratedFolder:FindFirstChild("Marker")
	print(string.format("marker %s %s", tostring(marker ~= nil), tostring(marker and marker.Value)))
	print("@done")
end
"#;
    let (summary, lines, verify_dir) = run_harness("save-out-verify", verify, &["--run-context", "server", "--snapshot", &out.to_string_lossy()]);
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(lines, vec!["part true made-by-run true true", "marker true yes", "@done"], "{lines:?}");

    // Binary `.rbxl` too, and parent folders are created.
    let binary = dir.join("nested").join("saved.rbxl");
    let (summary, _, binary_dir) = run_harness(
        "save-out-binary",
        "return function() local p = Instance.new('Part') p.Name = 'BinaryPart' p.Anchored = true p.Parent = workspace print('@done') end",
        &["--run-context", "server", "--save-out", &binary.to_string_lossy()],
    );
    assert_eq!(summary["saveOut"]["format"], "rbxl", "{}", summary["saveOut"]);
    assert!(binary.is_file());
    assert!(std::fs::metadata(&binary).unwrap().len() > 0);

    let _ = std::fs::remove_dir_all(dir);
    for path in [run_dir, verify_dir, binary_dir] {
        let _ = std::fs::remove_dir_all(path);
    }
}

#[test]
fn save_out_flags_are_run_only_place_paths_and_refuse_loopback() {
    let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    let base = ["--harness", "Harness.luau", "--roots", "empty", "--seconds", "0.1"];
    let mut record = words(&base);
    record.extend(["--save-out", "out.rbxlx"].iter().map(|word| word.to_string()));
    let error = run::parse(&record, true).unwrap_err();
    assert!(error.contains("run option"), "{error}");
    let mut missing = words(&base);
    missing.push("--save-out".into());
    let error = run::parse(&missing, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut wrong = words(&base);
    wrong.extend(["--save-out", "out.txt"].iter().map(|word| word.to_string()));
    let error = run::parse(&wrong, false).unwrap_err();
    assert!(error.contains(".rbxl"), "{error}");
    let mut loopback = words(&base);
    loopback.extend(["--run-context", "loopback", "--save-out", "out.rbxlx"].iter().map(|word| word.to_string()));
    let error = run::parse(&loopback, false).unwrap_err();
    assert!(error.contains("loopback"), "{error}");
}

const UI_HARNESS: &str = r#"
return function(Context)
	local players = game:GetService("Players")
	local gui = Instance.new("ScreenGui")
	gui.Name = "Hud"
	gui.Parent = players.LocalPlayer:WaitForChild("PlayerGui")

	local events = {}
	local button = Instance.new("TextButton")
	button.Name = "Go"
	button.Position = UDim2.fromOffset(100, 80)
	button.Size = UDim2.fromOffset(160, 40)
	button.Text = "Go"
	button.Parent = gui
	for _, name in ipairs({ "InputBegan", "MouseButton1Down", "MouseButton1Up", "MouseButton1Click", "Activated", "InputEnded" }) do
		button[name]:Connect(function()
			table.insert(events, name)
		end)
	end
	local uis = game:GetService("UserInputService")
	uis.InputBegan:Connect(function(_, processed)
		table.insert(events, "uisInputBegan:" .. tostring(processed))
	end)

	local focus = {}
	local box = Instance.new("TextBox")
	box.Name = "Name"
	box.Position = UDim2.fromOffset(100, 160)
	box.Size = UDim2.fromOffset(200, 40)
	box.Text = "old"
	box.ClearTextOnFocus = true
	box.Parent = gui
	box.Focused:Connect(function()
		table.insert(focus, "focused")
	end)
	box.FocusLost:Connect(function(enter)
		table.insert(focus, "lost:" .. tostring(enter) .. ":" .. box.Text)
	end)

	task.wait()
	local clicked = Context.Click(150, 95)
	print(string.format("clicked %s", tostring(clicked == button)))
	print(string.format("focus0 %s %s", tostring(uis:GetFocusedTextBox() == nil), tostring(box:IsFocused())))
	Context.Click(150, 175)
	print(string.format("focus1 %s %s %s %s", tostring(uis:GetFocusedTextBox() == box), tostring(box:IsFocused()), tostring(box.Text == ""), tostring(box.CursorPosition)))
	Context.Type("Alice")
	print(string.format("typed %s %s", box.Text, tostring(box.CursorPosition)))
	Context.Key("Backspace")
	print(string.format("back %s %s", box.Text, tostring(box.CursorPosition)))
	Context.Key("Return")
	print(string.format("afterReturn %s %s %s", tostring(uis:GetFocusedTextBox() == nil), tostring(box:IsFocused()), tostring(box.CursorPosition)))
	Context.Click(150, 175)
	Context.Key("Escape")
	print(string.format("afterEscape %s %s", tostring(uis:GetFocusedTextBox() == nil), tostring(box.CursorPosition)))
	print(string.format("events %s", table.concat(events, ",")))
	print(string.format("focus %s", table.concat(focus, ",")))
	print("@done")
end
"#;

#[test]
fn context_click_type_and_key_drive_gui_buttons_and_text_boxes() {
    let (summary, lines, dir) = run_harness("ui-input", UI_HARNESS, &["--viewport", "800x600"]);
    assert_eq!(summary["status"], "ok", "{summary}\n{lines:#?}");
    assert!(lines.contains(&"clicked true".to_string()), "{lines:#?}");
    assert!(lines.contains(&"focus0 true false".to_string()), "{lines:#?}");
    assert!(lines.contains(&"focus1 true true true 1".to_string()), "{lines:#?}");
    assert!(lines.contains(&"typed Alice 6".to_string()), "{lines:#?}");
    assert!(lines.contains(&"back Alic 5".to_string()), "{lines:#?}");
    assert!(lines.contains(&"afterReturn true false -1".to_string()), "{lines:#?}");
    assert!(lines.contains(&"afterEscape true -1".to_string()), "{lines:#?}");
    let events = lines.iter().find(|line| line.starts_with("events ")).unwrap();
    for expected in ["MouseButton1Down", "InputBegan", "MouseButton1Click", "MouseButton1Up", "Activated", "InputEnded", "uisInputBegan:true"] {
        assert!(events.contains(expected), "{expected} missing from {events}");
    }
    let focus = lines.iter().find(|line| line.starts_with("focus ")).unwrap();
    assert_eq!(focus, "focus focused,lost:true:Alic,focused,lost:false:", "{lines:#?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn summary_out_and_json_out_write_the_run_summary_file() {
    let dir = scratch("summary-out");
    let out = dir.join("nested").join("summary.json");
    let harness = "return function() print('hello summary') print('@done') end";
    let (summary, lines, run_dir) = run_harness("summary-out-run", harness, &["--summary-out", &out.to_string_lossy()]);
    assert_eq!(lines, vec!["hello summary", "@done"], "{lines:?}");
    let written: Json = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(written, summary);
    assert_eq!(written["status"], "ok");
    assert_eq!(written["output"].as_array().unwrap().len(), 2);
    // `--json-out` is an alias, and parent folders are created atomically.
    let alias = dir.join("other").join("alias.json");
    let (summary, _, alias_dir) = run_harness("summary-json-out-run", harness, &["--json-out", &alias.to_string_lossy()]);
    let written: Json = serde_json::from_slice(&std::fs::read(&alias).unwrap()).unwrap();
    assert_eq!(written, summary);
    let _ = std::fs::remove_dir_all(dir);
    for path in [run_dir, alias_dir] {
        let _ = std::fs::remove_dir_all(path);
    }
}

#[test]
fn summary_out_flags_are_run_only_and_refuse_duplicates() {
    let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    let base = ["--harness", "Harness.luau", "--roots", "empty", "--seconds", "0.1"];
    let mut ok = words(&base);
    ok.extend(["--summary-out", "out.json"].iter().map(|word| word.to_string()));
    let args = run::parse(&ok, false).unwrap();
    assert_eq!(args.summary_out.as_deref(), Some(std::path::Path::new("out.json")));
    let mut alias = words(&base);
    alias.extend(["--json-out", "out.json"].iter().map(|word| word.to_string()));
    let args = run::parse(&alias, false).unwrap();
    assert_eq!(args.summary_out.as_deref(), Some(std::path::Path::new("out.json")));
    let mut missing = words(&base);
    missing.push("--summary-out".into());
    let error = run::parse(&missing, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut missing_before_flag = words(&base);
    missing_before_flag.extend(["--summary-out", "--scene-svg", "plan.svg"].iter().map(|word| word.to_string()));
    let error = run::parse(&missing_before_flag, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut missing_json_before_flag = words(&base);
    missing_json_before_flag.extend(["--json-out", "--inspect", "inspect.json"].iter().map(|word| word.to_string()));
    let error = run::parse(&missing_json_before_flag, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut dash = words(&base);
    dash.extend(["--summary-out", "-"].iter().map(|word| word.to_string()));
    let error = run::parse(&dash, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut both = words(&base);
    both.extend(["--summary-out", "a.json", "--json-out", "b.json"].iter().map(|word| word.to_string()));
    let error = run::parse(&both, false).unwrap_err();
    assert!(error.contains("aliases"), "{error}");
    let mut record = words(&base);
    record.extend(["--summary-out", "out.json"].iter().map(|word| word.to_string()));
    let error = run::parse(&record, true).unwrap_err();
    assert!(error.contains("run option"), "{error}");
}

/// A one-triangle GLB with POSITION (0,0,0), (2,0,0), (0,4,1), node translation [10,0,0] and scale [2,1,1].
fn triangle_glb() -> Vec<u8> {
    let json = r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0,"translation":[10,0,0],"scale":[2,1,1]}],"meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],"accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[2,4,1]}],"bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":36}],"buffers":[{"byteLength":36}]}"#;
    let mut json = json.as_bytes().to_vec();
    while json.len() % 4 != 0 {
        json.push(b' ');
    }
    let positions: [f32; 9] = [0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 4.0, 1.0];
    let mut bin = Vec::new();
    for value in positions {
        bin.extend_from_slice(&value.to_le_bytes());
    }
    let total = 12 + 8 + json.len() + 8 + bin.len();
    let mut out = Vec::new();
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
    out.extend_from_slice(&json);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x004E4942u32.to_le_bytes());
    out.extend_from_slice(&bin);
    out
}

#[test]
fn context_glb_bounds_reads_a_local_glb_file() {
    let dir = scratch("glb");
    let file: PathBuf = dir.join("tri.glb");
    std::fs::write(&file, triangle_glb()).unwrap();
    let path = file.to_string_lossy().replace('\\', "/");
    let harness = format!(
        r#"
return function(Context)
	local info = Context.GlbBounds("{path}")
	print(string.format("bounds %s | %s | %s | %s", tostring(info.min), tostring(info.max), tostring(info.size), tostring(info.center)))
	print(string.format("counts %d %d %d %d", info.vertices, info.triangles, info.meshes, info.primitives))
	local ok, err = pcall(function() return Context.GlbBounds("{path}.missing") end)
	print(string.format("missing %s %s", tostring(ok), tostring(string.find(tostring(err), "GlbBounds", 1, true) ~= nil)))
	print("@done")
end
"#
    );
    let (summary, lines, _) = run_harness("glb-bounds", &harness, &[]);
    assert_eq!(summary["status"], "ok", "{summary}\n{lines:#?}");
    assert_eq!(lines[0], "bounds 10, 0, 0 | 14, 4, 1 | 4, 4, 1 | 12, 2, 0.5", "{lines:#?}");
    assert_eq!(lines[1], "counts 3 1 1 1", "{lines:#?}");
    assert_eq!(lines[2], "missing false true", "{lines:#?}");
    let _ = std::fs::remove_dir_all(dir);
}
