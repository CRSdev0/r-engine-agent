//! `r-engine run --inspect` / `--inspect-svg` tests (inspect.rs): the report is deterministic JSON over the layout's draw
//! order and the camera's projection, with overlaps, issues and an explicitly approximate SVG debug preview.

use std::path::{Path, PathBuf};

use serde_json::Value as Json;

use crate::{
    launch::Host,
    record::run::{self, RecordArgs},
};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("r-engine-inspect-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    dir
}

/// `r-engine run` of `harness` with `extra` arguments (after `--seconds 1`), as `run_only` runs it: its summary
fn run_harness(name: &str, harness: &str, extra: &[&str]) -> (Json, PathBuf) {
    let dir = scratch(name);
    let file = dir.join("Harness.luau");
    std::fs::write(&file, harness).unwrap();
    let harness = file.to_string_lossy().into_owned();
    let roots = dir.join("empty").to_string_lossy().into_owned();
    let mut words: Vec<String> = vec!["--harness".into(), harness, "--roots".into(), roots, "--seconds".into(), "1".into()];
    words.extend(extra.iter().map(|word| word.to_string()));
    let args = run::parse(&words, false).unwrap_or_else(|error| panic!("parse: {error}"));
    let summary = run::run_only(&args, &Host::default()).unwrap_or_else(|error| panic!("run: {error}"));
    (summary, dir)
}

fn read_report(path: &Path) -> Json {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn gui<'a>(report: &'a Json, suffix: &str) -> &'a Json {
    report["gui"]["drawOrder"]
        .as_array()
        .unwrap()
        .iter()
        .find(|object| object["path"].as_str().unwrap().ends_with(suffix))
        .unwrap_or_else(|| panic!("no GUI object ending in {suffix}: {}", report["gui"]))
}

fn part<'a>(report: &'a Json, suffix: &str) -> &'a Json {
    report["parts"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|object| object["path"].as_str().unwrap().ends_with(suffix))
        .unwrap_or_else(|| panic!("no part ending in {suffix}: {}", report["parts"]))
}

fn numbers(value: &Json) -> Vec<f64> {
    value.as_array().unwrap().iter().map(|number| number.as_f64().unwrap()).collect()
}

fn close(actual: &[f64], expected: &[f64], tolerance: f64) {
    assert_eq!(actual.len(), expected.len(), "{actual:?} vs {expected:?}");
    for (actual, expected) in actual.iter().zip(expected) {
        assert!((actual - expected).abs() <= tolerance, "{actual} vs {expected} in {actual:?} vs {expected:?}");
    }
}

const GUI_HARNESS: &str = r#"
return function()
	local players = game:GetService("Players")
	local gui = Instance.new("ScreenGui")
	gui.Name = "Hud"
	gui.Parent = players.LocalPlayer:WaitForChild("PlayerGui")
	local panel = Instance.new("Frame")
	panel.Name = "Panel"
	panel.Position = UDim2.fromOffset(100, 80)
	panel.Size = UDim2.fromOffset(200, 120)
	panel.BackgroundColor3 = Color3.new(1, 0, 0)
	panel.BackgroundTransparency = 0.25
	panel.Parent = gui
	local button = Instance.new("TextButton")
	button.Name = "Button"
	button.Position = UDim2.fromOffset(220, 120)
	button.Size = UDim2.fromOffset(140, 50)
	button.Text = "Play Now Longer Text"
	button.TextSize = 24
	button.Parent = gui
	local hidden = Instance.new("Frame")
	hidden.Name = "Hidden"
	hidden.Visible = false
	hidden.Parent = gui
	local rotated = Instance.new("Frame")
	rotated.Name = "Rotated"
	rotated.Position = UDim2.fromOffset(500, 300)
	rotated.Size = UDim2.fromOffset(100, 60)
	rotated.Rotation = 90
	rotated.Parent = gui
	local clipParent = Instance.new("Frame")
	clipParent.Name = "ClipParent"
	clipParent.Position = UDim2.fromOffset(50, 400)
	clipParent.Size = UDim2.fromOffset(100, 80)
	clipParent.ClipsDescendants = true
	clipParent.Parent = gui
	local clipped = Instance.new("Frame")
	clipped.Name = "Clipped"
	clipped.Position = UDim2.fromOffset(60, 20)
	clipped.Size = UDim2.fromOffset(120, 60)
	clipped.Parent = clipParent
	local off = Instance.new("Frame")
	off.Name = "Off"
	off.Position = UDim2.fromOffset(2000, 2000)
	off.Size = UDim2.fromOffset(20, 20)
	off.Parent = gui
	print("@done")
end
"#;

#[test]
fn inspect_reports_gui_geometry_order_clips_overlaps_and_issues() {
    let dir = scratch("gui");
    let report_path = dir.join("report.json");
    let harness = dir.join("Harness.luau");
    std::fs::write(&harness, GUI_HARNESS).unwrap();
    let (summary, run_dir) = run_harness(
        "gui-run",
        GUI_HARNESS,
        &["--viewport", "800x600", "--inspect", &report_path.to_string_lossy()],
    );
    let report = read_report(&report_path);
    assert_eq!(report["schema"], 1);
    assert_eq!(report["runContext"], "client");
    assert_eq!(report["mode"], "play");
    assert_eq!(report["screen"]["width"], 800.0);
    assert_eq!(report["screen"]["height"], 600.0);

    // Hidden objects are not in the draw order; the rest are bottom to top
    let objects = report["gui"]["drawOrder"].as_array().unwrap();
    assert_eq!(objects.len(), 6, "{objects:#?}");
    assert!(objects.iter().all(|object| !object["path"].as_str().unwrap().ends_with(".Hidden")));
    for (index, object) in objects.iter().enumerate() {
        assert_eq!(object["order"].as_u64().unwrap() as usize, index);
    }

    let panel = gui(&report, ".Hud.Panel");
    close(&numbers(&panel["rect"]), &[100.0, 80.0, 200.0, 120.0], 1e-6);
    close(&numbers(&panel["screenRect"]), &[100.0, 80.0, 200.0, 120.0], 1e-6);
    close(&numbers(&panel["backgroundColor"]), &[1.0, 0.0, 0.0], 1e-6);
    assert_eq!(panel["backgroundTransparency"].as_f64().unwrap(), 0.25);
    assert_eq!(panel["onScreen"], true);
    assert_eq!(panel["culled"], false);
    assert_eq!(panel["clip"], Json::Null);
    assert_eq!(panel["text"], Json::Null);
    assert_eq!(panel["class"], "Frame");
    assert_eq!(panel["root"], "Players.Player.PlayerGui.Hud");

    let button = gui(&report, ".Hud.Button");
    close(&numbers(&button["rect"]), &[220.0, 120.0, 140.0, 50.0], 1e-6);
    let text = &button["text"];
    assert_eq!(text["text"], "Play Now Longer Text");
    assert_eq!(text["fontSize"], 24.0);
    assert_eq!(text["fits"], false, "a 322 px wide text in a 140 px button does not fit");
    assert!(text["bounds"][0].as_f64().unwrap() > 140.0);
    assert_eq!(text["transparency"].as_f64().unwrap(), 0.0);

    let rotated = gui(&report, ".Hud.Rotated");
    close(&numbers(&rotated["screenRect"]), &[520.0, 280.0, 60.0, 100.0], 1e-3);
    assert!((rotated["rotation"].as_f64().unwrap() - 90.0).abs() < 1e-3);
    let corners = rotated["corners"].as_array().unwrap();
    close(&numbers(&corners[0]), &[580.0, 280.0], 1e-3);
    close(&numbers(&corners[2]), &[520.0, 380.0], 1e-3);

    let clipped = gui(&report, ".ClipParent.Clipped");
    close(&numbers(&clipped["clip"]), &[50.0, 400.0, 100.0, 80.0], 1e-6);
    close(&numbers(&clipped["clippedRect"]), &[110.0, 420.0, 40.0, 60.0], 1e-6);
    close(&numbers(&clipped["visibleRect"]), &[110.0, 420.0, 40.0, 60.0], 1e-6);
    assert_eq!(clipped["onScreen"], true);

    let off = gui(&report, ".Hud.Off");
    assert_eq!(off["onScreen"], false);
    assert_eq!(off["visibleRect"], Json::Null);

    // Overlaps: unrelated objects only (parent/child pairs are excluded), lower order below higher
    let overlaps = report["gui"]["overlaps"].as_array().unwrap();
    assert_eq!(report["gui"]["overlapCount"], 1);
    assert_eq!(overlaps.len(), 1);
    let overlap = &overlaps[0];
    assert!(overlap["below"].as_str().unwrap().ends_with(".Hud.Panel"));
    assert!(overlap["above"].as_str().unwrap().ends_with(".Hud.Button"));
    assert_eq!(overlap["belowOrder"], 0);
    assert_eq!(overlap["aboveOrder"], 1);
    close(&numbers(&overlap["rect"]), &[220.0, 120.0, 80.0, 50.0], 1e-6);
    assert_eq!(overlap["area"].as_f64().unwrap(), 4000.0);

    // Issues name what is off screen, culled or text that does not fit
    let issues = report["issues"].as_array().unwrap();
    let has_issue = |kind: &str, suffix: &str| {
        issues.iter().any(|issue| issue["kind"] == kind && issue["path"].as_str().unwrap().ends_with(suffix))
    };
    assert!(has_issue("gui-offscreen", ".Hud.Off"), "{issues:#?}");
    assert!(has_issue("text-does-not-fit", ".Hud.Button"), "{issues:#?}");
    assert_eq!(report["issuesTruncated"], false);

    // The run summary names the files and counts
    let inspect = &summary["inspect"];
    assert_eq!(inspect["guiObjects"], 6);
    assert_eq!(inspect["parts"], 0);
    assert_eq!(inspect["overlaps"], 1);
    assert_eq!(inspect["json"].as_str().unwrap(), report_path.to_string_lossy().as_ref());
    assert_eq!(summary["done"], true);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(run_dir);
}

const PARTS_HARNESS: &str = r#"
return function()
	local cam = workspace.CurrentCamera
	cam.CFrame = CFrame.new(0, 0, 10)
	cam.FieldOfView = 70
	local box = Instance.new("Part")
	box.Name = "Box"
	box.Anchored = true
	box.Size = Vector3.new(2, 2, 2)
	box.Position = Vector3.new(0, 0, 0)
	box.Color = Color3.new(0, 1, 0)
	box.Transparency = 0.5
	box.Parent = workspace
	local behind = Instance.new("Part")
	behind.Name = "Behind"
	behind.Anchored = true
	behind.Size = Vector3.new(2, 2, 2)
	behind.Position = Vector3.new(0, 0, 30)
	behind.Parent = workspace
	local farRight = Instance.new("Part")
	farRight.Name = "FarRight"
	farRight.Anchored = true
	farRight.Size = Vector3.new(2, 2, 2)
	farRight.Position = Vector3.new(1000, 0, 0)
	farRight.Parent = workspace
	local near = Instance.new("Part")
	near.Name = "Near"
	near.Anchored = true
	near.Shape = Enum.PartType.Ball
	near.Size = Vector3.new(2, 2, 2)
	near.Position = Vector3.new(0, 0, 9.95)
	near.Parent = workspace
	print("@done")
end
"#;

#[test]
fn inspect_projects_workspace_parts_through_the_current_camera() {
    let dir = scratch("parts");
    let report_path = dir.join("report.json");
    let (summary, run_dir) = run_harness(
        "parts-run",
        PARTS_HARNESS,
        &["--viewport", "800x600", "--inspect", &report_path.to_string_lossy()],
    );
    let report = read_report(&report_path);
    let camera = &report["camera"];
    assert_eq!(camera["path"], "Workspace.Camera");
    close(&numbers(&camera["position"]), &[0.0, 0.0, 10.0], 1e-4);
    close(&numbers(&camera["look"]), &[0.0, 0.0, -1.0], 1e-4);
    assert!((camera["fieldOfView"].as_f64().unwrap() - 70.0).abs() < 0.01);
    close(&numbers(&camera["viewport"]), &[800.0, 600.0], 1e-6);
    assert_eq!(camera["nearPlane"], 0.1);

    let parts = report["parts"]["items"].as_array().unwrap();
    assert_eq!(parts.len(), 4);
    assert_eq!(report["parts"]["count"], 4);

    let cube = part(&report, "Workspace.Box");
    assert_eq!(cube["class"], "Part");
    assert_eq!(cube["shape"], "Block");
    close(&numbers(&cube["size"]), &[2.0, 2.0, 2.0], 1e-6);
    close(&numbers(&cube["color"]), &[0.0, 1.0, 0.0], 1e-6);
    assert_eq!(cube["transparency"].as_f64().unwrap(), 0.5);
    assert_eq!(cube["anchored"], true);
    let projection = &cube["projection"];
    assert_eq!(projection["onScreen"], true);
    assert_eq!(projection["behindCamera"], false);
    assert_eq!(projection["nearClipped"], false);
    let rect = numbers(&projection["screenRect"]);
    close(&rect, &[352.4, 252.4, 95.2, 95.2], 0.2);
    close(&numbers(&projection["viewportRect"]), &rect, 1e-9);
    let fraction = projection["screenAreaFraction"].as_f64().unwrap();
    assert!((0.018..0.020).contains(&fraction), "{fraction}");
    assert!((projection["depth"].as_f64().unwrap() - 10.0).abs() < 1e-4);
    assert!((projection["distance"].as_f64().unwrap() - 10.0).abs() < 1e-4);
    let corners = projection["projectedCorners"].as_array().unwrap();
    assert_eq!(corners.len(), 8);
    assert!(corners.iter().all(|corner| corner.is_array()), "{corners:?}");

    let behind = part(&report, "Workspace.Behind");
    let projection = &behind["projection"];
    assert_eq!(projection["onScreen"], false);
    assert_eq!(projection["behindCamera"], true);
    assert_eq!(projection["nearClipped"], true);
    assert_eq!(projection["screenRect"], Json::Null);
    assert_eq!(projection["viewportRect"], Json::Null);
    assert_eq!(projection["screenAreaFraction"], 0.0);
    assert!((projection["depth"].as_f64().unwrap() + 20.0).abs() < 1e-4);
    assert!(projection["projectedCorners"].as_array().unwrap().iter().all(Json::is_null));

    let far = part(&report, "Workspace.FarRight");
    let projection = &far["projection"];
    assert_eq!(projection["onScreen"], false);
    assert_eq!(projection["behindCamera"], false);
    assert_eq!(projection["nearClipped"], false);
    assert!(projection["screenRect"].is_array());
    assert!(projection["screenRect"][0].as_f64().unwrap() > 39_000.0, "{}", projection["screenRect"]);
    assert_eq!(projection["viewportRect"], Json::Null);
    assert_eq!(projection["screenAreaFraction"], 0.0);

    let near = part(&report, "Workspace.Near");
    assert_eq!(near["shape"], "Ball");
    let projection = &near["projection"];
    assert_eq!(projection["onScreen"], true);
    assert_eq!(projection["behindCamera"], false);
    assert_eq!(projection["nearClipped"], true);
    assert!(projection["screenRect"].is_array());
    assert!(projection["viewportRect"].is_array());
    assert!((projection["depth"].as_f64().unwrap() - 0.05).abs() < 1e-3);

    // Nearest first: parts in front of the camera by center depth; behind-camera parts are left out
    let order: Vec<&str> = report["parts"]["nearestFirst"]
        .as_array()
        .unwrap()
        .iter()
        .map(|index| parts[index.as_u64().unwrap() as usize]["path"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["Workspace.Near", "Workspace.Box", "Workspace.FarRight"]);
    assert_eq!(summary["inspect"]["parts"], 4);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(run_dir);
}

#[test]
fn inspect_svg_is_an_explicitly_approximate_debug_preview() {
    let dir = scratch("svg");
    let report_path = dir.join("report.json");
    let svg_path = dir.join("preview.svg");
    let harness = r#"
return function()
	local players = game:GetService("Players")
	local gui = Instance.new("ScreenGui")
	gui.Name = "Hud"
	gui.Parent = players.LocalPlayer:WaitForChild("PlayerGui")
	local clipBox = Instance.new("Frame")
	clipBox.Name = "ClipBox"
	clipBox.Position = UDim2.fromOffset(580, 50)
	clipBox.Size = UDim2.fromOffset(200, 50)
	clipBox.ClipsDescendants = true
	clipBox.Parent = gui
	local label = Instance.new("TextLabel")
	label.Name = "Label"
	label.Position = UDim2.fromOffset(20, 10)
	label.Size = UDim2.fromOffset(160, 30)
	label.Text = "A & B < C"
	label.Parent = clipBox
	local cam = workspace.CurrentCamera
	cam.CFrame = CFrame.new(0, 0, 10)
	cam.FieldOfView = 70
	local part = Instance.new("Part")
	part.Name = "Box"
	part.Anchored = true
	part.Size = Vector3.new(2, 2, 2)
	part.Parent = workspace
	print("@done")
end
"#;
    let (summary, run_dir) = run_harness(
        "svg-run",
        &harness,
        &[
            "--viewport",
            "800x600",
            "--inspect",
            &report_path.to_string_lossy(),
            "--inspect-svg",
            &svg_path.to_string_lossy(),
        ],
    );
    let svg = std::fs::read_to_string(&svg_path).unwrap();
    assert!(svg.starts_with("<svg "), "{svg}");
    assert!(svg.contains(r#"data-approximate="true""#), "{svg}");
    assert!(svg.contains("APPROXIMATE geometry debug preview"), "{svg}");
    assert!(svg.contains("Not a Roblox render"), "{svg}");
    assert!(svg.contains("<polygon"), "{svg}");
    assert!(svg.contains("<line"), "{svg}");
    assert!(svg.contains("A &amp; B &lt; C"), "{svg}");
    assert!(svg.contains("clip-"), "{svg}");
    assert!(svg.trim_end().ends_with("</svg>"));
    assert_eq!(summary["inspect"]["svg"].as_str().unwrap(), svg_path.to_string_lossy().as_ref());
    assert_eq!(summary["inspect"]["json"].as_str().unwrap(), report_path.to_string_lossy().as_ref());
    // The report itself is the same data (the part and the GUI objects the SVG draws)
    let report = read_report(&report_path);
    assert_eq!(report["parts"]["count"], 1);
    assert!(report["gui"]["drawOrder"].as_array().unwrap().iter().any(|object| object["path"].as_str().unwrap().ends_with(".ClipBox.Label")));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(run_dir);
}

#[test]
fn inspect_reports_are_deterministic() {
    let dir = scratch("deterministic");
    let first = dir.join("first.json");
    let second = dir.join("second.json");
    let (_, run_dir) = run_harness(
        "deterministic",
        PARTS_HARNESS,
        &["--viewport", "800x600", "--inspect", &first.to_string_lossy()],
    );
    // (one run of a harness whose reports are equal: the same harness with the second output path)
    let (_, run_dir2) = run_harness(
        "deterministic",
        PARTS_HARNESS,
        &["--viewport", "800x600", "--inspect", &second.to_string_lossy()],
    );
    assert_eq!(std::fs::read(&first).unwrap(), std::fs::read(&second).unwrap());
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(run_dir);
    let _ = std::fs::remove_dir_all(run_dir2);
}

#[test]
fn scene_svg_writes_an_approximate_top_down_xz_plan() {
    let dir = scratch("scene-svg");
    let plan = dir.join("nested").join("plan.svg");
    let harness = r#"
return function()
	local floor = Instance.new("Part")
	floor.Name = "Floor"
	floor.Anchored = true
	floor.Size = Vector3.new(10, 1, 6)
	floor.Position = Vector3.new(0, 0, 0)
	floor.Color = Color3.new(0, 0, 1)
	floor.Parent = workspace
	local rotated = Instance.new("Part")
	rotated.Name = "Rotated"
	rotated.Anchored = true
	rotated.Size = Vector3.new(4, 2, 2)
	rotated.CFrame = CFrame.new(2, 5, 1) * CFrame.Angles(0, math.rad(45), 0)
	rotated.Color = Color3.new(1, 0, 0)
	rotated.Parent = workspace
	print("@done")
end
"#;
    let (summary, run_dir) = run_harness("scene-svg-plan", harness, &["--scene-svg", &plan.to_string_lossy()]);
    let svg = std::fs::read_to_string(&plan).unwrap();
    assert!(svg.starts_with("<svg "), "{svg}");
    assert!(svg.contains(r#"data-approximate="true""#), "{svg}");
    assert!(svg.contains(r#"data-view="top-down-xz""#), "{svg}");
    assert!(svg.contains("APPROXIMATE top-down XZ plan"), "{svg}");
    assert!(svg.contains("not a Roblox render"), "{svg}");
    assert!(svg.contains("+X right, +Z down"), "{svg}");
    assert!(svg.contains("<polygon"), "{svg}");
    assert!(svg.contains("Workspace.Floor (Part Block)"), "{svg}");
    assert!(svg.contains("Workspace.Rotated (Part Block)"), "{svg}");
    assert!(svg.contains(r##"fill="#0000ff""##), "{svg}");
    assert!(svg.contains(r##"fill="#ff0000""##), "{svg}");
    assert!(svg.trim_end().ends_with("</svg>"));
    let scene = &summary["sceneSvg"];
    assert_eq!(scene["svg"].as_str().unwrap(), plan.to_string_lossy().as_ref());
    assert_eq!(scene["parts"], 2);
    assert_eq!(scene["approximate"], true);
    let bounds = scene["bounds"].as_array().unwrap();
    assert_eq!(bounds.len(), 4);
    assert!(bounds.iter().all(|value| value.as_f64().is_some_and(f64::is_finite)));
    assert!(bounds[0].as_f64().unwrap() <= -5.0 && bounds[2].as_f64().unwrap() >= 5.0);

    // Two identical runs write byte-identical plans.
    let second = dir.join("second.svg");
    let (_, second_dir) = run_harness("scene-svg-plan", harness, &["--scene-svg", &second.to_string_lossy()]);
    assert_eq!(std::fs::read(&plan).unwrap(), std::fs::read(&second).unwrap());
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(run_dir);
    let _ = std::fs::remove_dir_all(second_dir);
}

#[test]
fn scene_svg_without_parts_is_a_valid_empty_plan() {
    let dir = scratch("scene-svg-empty");
    let plan = dir.join("empty.svg");
    let harness = "return function() print(\"@done\") end";
    let (summary, run_dir) = run_harness("scene-svg-empty", harness, &["--scene-svg", &plan.to_string_lossy()]);
    let svg = std::fs::read_to_string(&plan).unwrap();
    assert!(svg.starts_with("<svg "), "{svg}");
    assert!(svg.contains("No BaseParts in Workspace"), "{svg}");
    assert!(svg.contains(r#"data-view="top-down-xz""#), "{svg}");
    assert_eq!(summary["sceneSvg"]["parts"], 0);
    assert_eq!(summary["sceneSvg"]["bounds"], Json::Null);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(run_dir);
}

#[test]
fn inspect_flags_are_run_only_and_need_paths() {
    let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    let base = ["--harness", "Harness.luau", "--roots", "empty", "--seconds", "0.1"];
    let mut record = words(&base);
    record.extend(["--inspect", "out.json"].iter().map(|word| word.to_string()));
    let error = run::parse(&record, true).unwrap_err();
    assert!(error.contains("run option"), "{error}");
    let mut record_svg = words(&base);
    record_svg.extend(["--inspect-svg", "out.svg"].iter().map(|word| word.to_string()));
    let error = run::parse(&record_svg, true).unwrap_err();
    assert!(error.contains("run option"), "{error}");
    let mut missing = words(&base);
    missing.push("--inspect".into());
    let error = run::parse(&missing, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut missing_svg = words(&base);
    missing_svg.push("--inspect-svg".into());
    let error = run::parse(&missing_svg, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut missing_scene = words(&base);
    missing_scene.push("--scene-svg".into());
    let error = run::parse(&missing_scene, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut missing_scene_before_flag = words(&base);
    missing_scene_before_flag.extend(["--scene-svg", "--inspect", "out.json"].iter().map(|word| word.to_string()));
    let error = run::parse(&missing_scene_before_flag, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut missing_inspect_before_flag = words(&base);
    missing_inspect_before_flag.extend(["--inspect", "--inspect-svg", "out.svg"].iter().map(|word| word.to_string()));
    let error = run::parse(&missing_inspect_before_flag, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut record_scene = words(&base);
    record_scene.extend(["--scene-svg", "plan.svg"].iter().map(|word| word.to_string()));
    let error = run::parse(&record_scene, true).unwrap_err();
    assert!(error.contains("run option"), "{error}");
    let mut stdout = words(&base);
    stdout.extend(["--inspect", "-"].iter().map(|word| word.to_string()));
    let error = run::parse(&stdout, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    let mut scene_stdout = words(&base);
    scene_stdout.extend(["--scene-svg", "-"].iter().map(|word| word.to_string()));
    let error = run::parse(&scene_stdout, false).unwrap_err();
    assert!(error.contains("needs a file path"), "{error}");
    // Valid run parse keeps the paths and defaults them to None otherwise
    let mut ok = words(&base);
    ok.extend(["--inspect", "out.json", "--inspect-svg", "out.svg", "--scene-svg", "plan.svg"].iter().map(|word| word.to_string()));
    let args: RecordArgs = run::parse(&ok, false).unwrap();
    assert_eq!(args.inspect.as_deref(), Some(Path::new("out.json")));
    assert_eq!(args.inspect_svg.as_deref(), Some(Path::new("out.svg")));
    assert_eq!(args.scene_svg.as_deref(), Some(Path::new("plan.svg")));
    let args = run::parse(&words(&base), false).unwrap();
    assert_eq!(args.inspect, None);
    assert_eq!(args.inspect_svg, None);
    assert_eq!(args.scene_svg, None);
}
