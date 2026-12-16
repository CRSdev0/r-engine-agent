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

#[test]
fn boot_summary_reports_booted_scripts_player_scripts_and_compile_failures() {
    let root = scratch("boot-summary");
    let write = |path: &str, text: &str| {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write("ServerScriptService/Main.server.luau", "print('server boot ok')");
    write("ServerScriptService/Broken.server.luau", "local broken = (");
    write("ReplicatedFirst/First.client.luau", "print('client first')");
    write("StarterPlayer/StarterPlayerScripts/Main.client.luau", "print('client main')");
    // A harness for the `--boot-scripts` variant (the place's scripts start before it).
    let harness = root.join("Observer.luau");
    std::fs::write(&harness, "return { Server = function() end, Client = function() end }").unwrap();
    let run = |extra: &[&str]| {
        let mut words: Vec<String> = ["--roots", &root.to_string_lossy(), "--seconds", "0.2", "--run-context", "loopback"]
            .iter()
            .map(|word| word.to_string())
            .collect();
        words.extend(extra.iter().map(|word| word.to_string()));
        let args = run::parse(&words, false).unwrap();
        run::run_only(&args, &Host::default()).unwrap()
    };

    // Without a harness the place's own scripts boot on both sides; one server script fails to compile.
    let summary = run(&[]);
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(summary["errors"], 1, "{summary}");
    let boot = &summary["boot"];
    assert_eq!(boot["schema"], 1, "{boot}");
    assert_eq!(boot["runContext"], "loopback", "{boot}");
    assert_eq!(boot["mode"], "play", "{boot}");
    assert_eq!(boot["hasHarness"], false, "{boot}");
    assert_eq!(boot["placeScriptsBooted"], true, "{boot}");
    // (in tests no Studio install is found: the session wants the defaults and reports them missing)
    assert_eq!(boot["playerScripts"], serde_json::json!({ "wanted": true, "status": "missing", "inserted": [] }), "{boot}");
    assert_eq!(boot["scripts"]["server"], serde_json::json!({ "eligible": 2, "started": 1, "failed": 1 }), "{boot}");
    assert_eq!(boot["scripts"]["client"], serde_json::json!({ "eligible": 2, "started": 2, "failed": 0 }), "{boot}");

    // A harness with --boot-scripts boots the place first; a profile that says no keeps the defaults out.
    let observed = run(&["--harness", &harness.to_string_lossy(), "--boot-scripts", "--client-profile", r#"{"playerScripts": false}"#]);
    assert_eq!(observed["status"], "ok", "{observed}");
    let boot = &observed["boot"];
    assert_eq!(boot["hasHarness"], true, "{boot}");
    assert_eq!(boot["placeScriptsBooted"], true, "{boot}");
    assert_eq!(boot["playerScripts"], serde_json::json!({ "wanted": false, "status": "notWanted", "inserted": [] }), "{boot}");
    assert_eq!(boot["scripts"]["server"], serde_json::json!({ "eligible": 2, "started": 1, "failed": 1 }), "{boot}");
    assert_eq!(boot["scripts"]["client"], serde_json::json!({ "eligible": 2, "started": 2, "failed": 0 }), "{boot}");

    // A harness without --boot-scripts boots no place scripts.
    let un = run(&["--harness", &harness.to_string_lossy()]);
    assert_eq!(un["status"], "ok", "{un}");
    let boot = &un["boot"];
    assert_eq!(boot["hasHarness"], true, "{boot}");
    assert_eq!(boot["placeScriptsBooted"], false, "{boot}");
    assert_eq!(boot["scripts"]["server"], serde_json::json!({ "eligible": 0, "started": 0, "failed": 0 }), "{boot}");
    assert_eq!(boot["scripts"]["client"], serde_json::json!({ "eligible": 0, "started": 0, "failed": 0 }), "{boot}");

    // A plain harness run reports its one side and no place script boot; its scripts have booted before frames.
    let (plain, _, plain_dir) = run_harness("boot-plain", "return function() print('@done') end", &[]);
    let boot = &plain["boot"];
    assert_eq!(boot["runContext"], "client", "{boot}");
    assert_eq!(boot["hasHarness"], true, "{boot}");
    assert_eq!(boot["placeScriptsBooted"], false, "{boot}");
    assert_eq!(boot["playerScripts"], serde_json::json!({ "wanted": false, "status": "notWanted", "inserted": [] }), "{boot}");
    assert_eq!(boot["scripts"], serde_json::json!({ "client": { "eligible": 0, "started": 0, "failed": 0 } }), "{boot}");
    let (server, _, server_dir) = run_harness("boot-plain-server", "return function() print('@done') end", &["--run-context", "server"]);
    let boot = &server["boot"];
    assert_eq!(boot["runContext"], "server", "{boot}");
    assert_eq!(boot["scripts"], serde_json::json!({ "server": { "eligible": 0, "started": 0, "failed": 0 } }), "{boot}");
    let _ = std::fs::remove_dir_all(&root);
    for path in [plain_dir, server_dir] {
        let _ = std::fs::remove_dir_all(path);
    }
}

#[test]
fn progress_flag_writes_jsonl_lifecycle_events() {
    let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    let base = ["--harness", "Harness.luau", "--roots", "empty", "--seconds", "0.1"];
    let mut run = words(&base);
    run.extend(["--progress", "out/progress.jsonl"].iter().map(|word| word.to_string()));
    let args = run::parse(&run, false).unwrap();
    assert_eq!(args.progress.as_deref(), Some(std::path::Path::new("out/progress.jsonl")));
    let mut missing = words(&base);
    missing.push("--progress".into());
    let error = run::parse(&missing, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut dash = words(&base);
    dash.extend(["--progress", "-"].iter().map(|word| word.to_string()));
    let error = run::parse(&dash, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut record = words(&base);
    record.extend(["--progress", "out/progress.jsonl"].iter().map(|word| word.to_string()));
    let error = run::parse(&record, true).unwrap_err();
    assert!(error.contains("run option"), "{error}");

    // A harness that ends early with @done: milestones stop at the frame the run ended on.
    let dir = scratch("progress-run");
    let progress_path = dir.join("nested").join("progress.jsonl");
    let harness = "return function() task.wait(0.45) print('@done') end";
    let (summary, _, run_dir) = run_harness("progress-events", harness, &["--fps", "10", "--progress", &progress_path.to_string_lossy()]);
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(summary["frames"], 6, "{summary}");
    assert_eq!(summary["boot"]["runContext"], "client", "{summary}");
    let text = std::fs::read_to_string(&progress_path).unwrap();
    let events: Vec<Json> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("progress line is JSON: {error}: {line}")))
        .collect();
    assert!(events.len() >= 5, "{events:?}");
    for line in &events {
        assert_eq!(line["schema"], 1, "{line}");
        assert!(line["event"].as_str().is_some(), "{line}");
        assert!(line["wallSeconds"].as_f64().is_some_and(|seconds| seconds >= 0.0), "{line}");
    }
    let names: Vec<&str> = events.iter().map(|line| line["event"].as_str().unwrap()).collect();
    assert_eq!(&names[..3], &["start", "mounted", "boot"], "{events:?}");
    assert_eq!(names.last(), Some(&"finish"), "{events:?}");
    let start = &events[0];
    assert_eq!(start["command"], "run", "{start}");
    assert_eq!(start["engineVersion"], env!("CARGO_PKG_VERSION"), "{start}");
    assert_eq!(start["mode"], "play", "{start}");
    assert_eq!(start["runContext"], "client", "{start}");
    assert_eq!(start["seconds"].as_f64(), Some(1.0), "{start}");
    assert_eq!(start["fps"].as_f64(), Some(10.0), "{start}");
    assert_eq!(start["totalFrames"], 11, "{start}");
    let boot = events.iter().find(|line| line["event"] == "boot").unwrap();
    assert_eq!(boot["frame"], 1, "{boot}");
    assert_eq!(boot["boot"], summary["boot"], "{boot}");
    let frames: Vec<(u64, f64)> = events
        .iter()
        .filter(|line| line["event"] == "frame")
        .map(|line| (line["frame"].as_u64().unwrap(), line["time"].as_f64().unwrap()))
        .collect();
    assert_eq!(frames.iter().map(|(frame, _)| *frame).collect::<Vec<_>>(), vec![2, 3, 4, 5, 6], "{events:?}");
    assert!(frames.windows(2).all(|pair| pair[1].1 > pair[0].1), "{frames:?}");
    let finish = events.last().unwrap();
    assert_eq!(finish["status"], "ok", "{finish}");
    assert_eq!(finish["frames"], 6, "{finish}");
    assert_eq!(finish["errors"], 0, "{finish}");
    assert_eq!(finish["code"], 0, "{finish}");
    assert_eq!(finish["qa"]["verdict"], "none", "{finish}");
    assert!(summary.get("progress").is_none(), "the progress path is not part of the summary: {summary}");

    // A harness that fails still writes a finish event with the error and code 1.
    let error_path = dir.join("error.jsonl");
    let (failed, _, failed_dir) = run_harness("progress-error", "return function() error('boom') end", &["--progress", &error_path.to_string_lossy()]);
    assert_eq!(failed["status"], "error", "{failed}");
    let lines: Vec<Json> = std::fs::read_to_string(&error_path).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let finish = lines.last().unwrap();
    assert_eq!(finish["event"], "finish", "{finish}");
    assert_eq!(finish["status"], "error", "{finish}");
    assert_eq!(finish["code"], 1, "{finish}");
    assert!(finish["failure"].as_str().is_some_and(|failure| failure.contains("boom")), "{finish}");

    // A run that errors before producing a summary (here a harness file that does not exist) still ends the stream.
    let setup_path = dir.join("setup-error.jsonl");
    let missing_harness = dir.join("NoSuchHarness.luau");
    let words: Vec<String> = [
        "--harness",
        &missing_harness.to_string_lossy(),
        "--roots",
        &dir.join("empty").to_string_lossy(),
        "--seconds",
        "0.1",
        "--progress",
        &setup_path.to_string_lossy(),
    ]
    .iter()
    .map(|word| word.to_string())
    .collect();
    let args = run::parse(&words, false).unwrap();
    let error = run::run_only(&args, &Host::default()).unwrap_err();
    assert!(error.contains("NoSuchHarness") || !error.is_empty(), "{error}");
    let lines: Vec<Json> = std::fs::read_to_string(&setup_path).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let finish = lines.last().unwrap();
    assert_eq!(finish["event"], "finish", "{finish}");
    assert_eq!(finish["status"], "error", "{finish}");
    assert_eq!(finish["code"], 1, "{finish}");
    assert_eq!(finish["error"], error.as_str(), "{finish}");
    let _ = std::fs::remove_dir_all(dir);
    for path in [run_dir, failed_dir] {
        let _ = std::fs::remove_dir_all(path);
    }
}

#[test]
fn qa_assertions_record_statuses_details_evidence_and_verdict() {
    let harness = r#"
return function(Context)
	local part = Instance.new("Part")
	part.Name = "Marker"
	part.Parent = workspace
	Context.Pass("pass-basic")
	Context.Assert("assert-true", true, { expected = true, observed = true, step = 1 })
	Context.Fail("fail-values", {
		expected = 10,
		observed = 9,
		step = "count",
		evidence = {
			{ id = "Zombie17", position = Vector3.new(10, 4, -3), color = Color3.new(1, 0.5, 0) },
			{ part = part },
			"note",
		},
	})
	Context.Unmeasured("unmeasured-touch", { reason = "no touch device", evidence = { reason = "missing" } })
	Context.Assert("assert-false", false, { expected = true, observed = false })
	print("@done")
end
"#;
    let (summary, lines, dir) = run_harness("qa-basic", harness, &[]);
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(summary["errors"], 0, "{summary}");
    assert_eq!(lines, vec!["@done"], "{lines:?}");
    let qa = &summary["qa"];
    assert_eq!(qa["schema"], 1);
    assert!(qa["engineVersion"].as_str().is_some_and(|version| !version.is_empty()), "{qa}");
    assert_eq!(qa["seed"].as_f64(), Some(1.0), "{qa}");
    assert!(qa.get("place").is_none(), "no --snapshot was passed: {qa}");
    assert_eq!(qa["verdict"], "fail");
    assert_eq!((qa["total"].as_u64(), qa["passed"].as_u64(), qa["failed"].as_u64(), qa["unmeasured"].as_u64()), (Some(5), Some(2), Some(2), Some(1)), "{qa}");
    let items = qa["assertions"].as_array().unwrap();
    assert_eq!(items.len(), 5, "{qa}");
    let find = |id: &str| items.iter().find(|item| item["id"] == id).unwrap_or_else(|| panic!("no assertion {id}: {qa}"));
    let pass = find("pass-basic");
    assert_eq!(pass["status"], "pass");
    assert!(pass.get("expected").is_none() && pass.get("evidence").is_none(), "{pass}");
    assert!(pass["time"].as_f64().is_some() && pass["frame"].as_u64().is_some(), "{pass}");
    let assert_true = find("assert-true");
    assert_eq!(assert_true["status"], "pass");
    assert_eq!(assert_true["step"].as_f64(), Some(1.0));
    assert_eq!((assert_true["expected"].as_bool(), assert_true["observed"].as_bool()), (Some(true), Some(true)));
    let fail = find("fail-values");
    assert_eq!(fail["status"], "fail");
    assert_eq!(fail["expected"].as_f64(), Some(10.0));
    assert_eq!(fail["observed"].as_f64(), Some(9.0));
    assert_eq!(fail["step"], "count");
    let evidence = fail["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 3, "{evidence:?}");
    assert_eq!(evidence[0]["id"], "Zombie17");
    let position: Vec<f64> = evidence[0]["position"].as_array().unwrap().iter().map(|value| value.as_f64().unwrap()).collect();
    assert_eq!(position, vec![10.0, 4.0, -3.0]);
    let color: Vec<f64> = evidence[0]["color"].as_array().unwrap().iter().map(|value| value.as_f64().unwrap()).collect();
    assert_eq!(color, vec![1.0, 0.5, 0.0]);
    assert_eq!(evidence[1]["part"], "Workspace.Marker");
    assert_eq!(evidence[2], "note");
    let unmeasured = find("unmeasured-touch");
    assert_eq!(unmeasured["status"], "unmeasured");
    assert_eq!(unmeasured["reason"], "no touch device");
    assert_eq!(unmeasured["evidence"]["reason"], "missing");
    assert_eq!(find("assert-false")["status"], "fail");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn qa_verdicts_cover_none_pass_and_unmeasured() {
    let (none, _, none_dir) = run_harness("qa-none", "return function() print('@done') end", &[]);
    assert_eq!(none["status"], "ok");
    assert_eq!(none["qa"]["verdict"], "none");
    assert_eq!(none["qa"]["total"], 0);
    assert_eq!(none["qa"]["assertions"], serde_json::json!([]));

    let (pass, _, pass_dir) = run_harness("qa-pass", "return function(Context) Context.Pass('ok') Context.Assert('also', true) print('@done') end", &[]);
    assert_eq!(pass["qa"]["verdict"], "pass");
    assert_eq!((pass["qa"]["total"].as_u64(), pass["qa"]["passed"].as_u64()), (Some(2), Some(2)));

    let (unmeasured, _, unmeasured_dir) = run_harness("qa-unmeasured", "return function(Context) Context.Unmeasured('skip', {reason='no device'}) print('@done') end", &[]);
    assert_eq!(unmeasured["qa"]["verdict"], "unmeasured");
    assert_eq!(unmeasured["qa"]["unmeasured"], 1);
    assert_eq!(unmeasured["qa"]["passed"], 0);
    for dir in [none_dir, pass_dir, unmeasured_dir] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn qa_invalid_calls_raise_clear_errors_and_keep_valid_assertions() {
    let harness = r#"
return function(Context)
	local function check(name, fn)
		local ok, err = pcall(fn)
		print(name .. "|" .. tostring(ok) .. "|" .. tostring(err))
	end
	check("nonbool", function() Context.Assert("x", 1) end)
	check("reason", function() Context.Unmeasured("u", {}) end)
	check("blank-id", function() Context.Pass("  ") end)
	check("bad-details", function() Context.Pass("d", 5) end)
	check("unknown-field", function() Context.Pass("k", { Expected = true }) end)
	check("mixed-keys", function() Context.Pass("m", { expected = { [1] = 1, a = 2 } }) end)
	check("nan", function() Context.Pass("n", { expected = 0 / 0 }) end)
	local deep = {}
	local at = deep
	for _ = 1, 40 do
		at.next = {}
		at = at.next
	end
	check("deep", function() Context.Pass("deep", { evidence = deep }) end)
	check("dup", function() Context.Pass("dup") Context.Pass("dup") end)
	print("@done")
end
"#;
    let (summary, lines, dir) = run_harness("qa-invalid", harness, &[]);
    assert_eq!(summary["status"], "ok", "{summary}");
    let line = |name: &str| lines.iter().find(|line| line.starts_with(&format!("{name}|"))).unwrap_or_else(|| panic!("no line {name}: {lines:?}"));
    assert!(line("nonbool").starts_with("nonbool|false|") && line("nonbool").contains("boolean condition expected"), "{}", line("nonbool"));
    assert!(line("reason").contains("Unmeasured needs a non-empty reason"), "{}", line("reason"));
    assert!(line("blank-id").contains("id must be a non-empty string"), "{}", line("blank-id"));
    assert!(line("bad-details").contains("details must be a table or nil"), "{}", line("bad-details"));
    assert!(line("unknown-field").contains("unknown details field \"Expected\""), "{}", line("unknown-field"));
    assert!(line("mixed-keys").contains("mixes string and number keys"), "{}", line("mixed-keys"));
    assert!(line("nan").contains("non-finite number"), "{}", line("nan"));
    assert!(line("deep").contains("nested deeper than 32 levels"), "{}", line("deep"));
    assert!(line("dup").contains("duplicate assertion id \"dup\""), "{}", line("dup"));
    // (only the first "dup" assertion was recorded; failed calls left no entries)
    let qa = &summary["qa"];
    assert_eq!(qa["verdict"], "pass", "{qa}");
    assert_eq!(qa["total"], 1, "{qa}");
    assert_eq!(qa["assertions"][0]["id"], "dup");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn qa_loopback_merges_both_sides_and_allows_same_id_per_side() {
    let harness = r#"
return {
	Server = function(Context)
		Context.Pass("shared", { expected = "server" })
		Context.Assert("server-fail", false, { expected = true, observed = false })
	end,
	Client = function(Context)
		Context.Fail("shared", { expected = 10, observed = 9 })
		Context.Unmeasured("client-skip", { reason = "not measured" })
		print("@done")
	end,
}
"#;
    let (summary, _, dir) = run_harness("qa-loopback", harness, &["--run-context", "loopback"]);
    assert_eq!(summary["status"], "ok", "{summary}");
    let qa = &summary["qa"];
    assert_eq!(qa["verdict"], "fail", "{qa}");
    assert_eq!((qa["total"].as_u64(), qa["passed"].as_u64(), qa["failed"].as_u64(), qa["unmeasured"].as_u64()), (Some(4), Some(1), Some(2), Some(1)), "{qa}");
    let items = qa["assertions"].as_array().unwrap();
    let shared: Vec<&Json> = items.iter().filter(|item| item["id"] == "shared").collect();
    assert_eq!(shared.len(), 2, "{qa}");
    assert!(shared.iter().any(|item| item["status"] == "pass" && item["side"] == "server"));
    assert!(shared.iter().any(|item| item["status"] == "fail" && item["side"] == "client" && item["observed"] == 9));
    assert!(items.iter().any(|item| item["id"] == "server-fail" && item["side"] == "server"));
    assert!(items.iter().any(|item| item["id"] == "client-skip" && item["side"] == "client" && item["status"] == "unmeasured"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn qa_assertions_are_refused_in_prepare() {
    let harness = r#"
return {
	Prepare = function(Context)
		Context.Pass("prepared")
	end,
	Run = function(Context) end,
}
"#;
    let (summary, _, dir) = run_harness("qa-prepare", harness, &[]);
    assert_eq!(summary["status"], "error", "{summary}");
    let messages: Vec<String> = summary["output"].as_array().unwrap().iter().filter_map(|line| line["message"].as_str().map(str::to_string)).collect();
    assert!(messages.iter().any(|message| message.contains("not available in a harness's Prepare")), "{messages:?}");
    assert_eq!(summary["qa"]["verdict"], "none", "{summary}");
    let _ = std::fs::remove_dir_all(dir);

    // (the same Context table is used by Run after Fill: assertions are allowed there)
    let harness = r#"
return {
	Prepare = function(Context) end,
	Run = function(Context)
		Context.Assert("in-run", true, { expected = true, observed = true })
		print("@done")
	end,
}
"#;
    let (summary, _, dir) = run_harness("qa-prepare-run", harness, &[]);
    assert_eq!(summary["status"], "ok", "{summary}");
    assert_eq!(summary["qa"]["verdict"], "pass", "{summary}");
    assert_eq!(summary["qa"]["assertions"][0]["id"], "in-run");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn qa_exit_flag_is_run_only() {
    let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    let base = ["--harness", "Harness.luau", "--roots", "empty", "--seconds", "0.1"];
    let mut run = words(&base);
    run.push("--qa-exit".into());
    let args = run::parse(&run, false).unwrap();
    assert!(args.qa_exit && args.qa_allowed);
    let args = run::parse(&words(&base), false).unwrap();
    assert!(!args.qa_exit && args.qa_allowed);
    let mut record = words(&base);
    record.push("--qa-exit".into());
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
