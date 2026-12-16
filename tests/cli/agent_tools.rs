//! Built-binary checks for agent-facing CLI surfaces: `r-engine capabilities` and streaming the
//! run's JSON summary to `--summary-out` / `--json-out` while keeping stdout pure JSON.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde_json::Value as Json;

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("r-engine-agent-cli-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(root.join("empty")).unwrap();
    root
}

fn r_engine(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_r-engine"));
    command.current_dir(root);
    for name in ["R_ENGINE_PROFILE", "R_ENGINE_PROFILE_OUT", "R_ENGINE_PROFILE_COUNTERS", "R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH", "R_ENGINE_RANDOM_SEED"] {
        command.env_remove(name);
    }
    command
}

#[test]
fn capabilities_prints_a_json_manifest_on_stdout_only() {
    let done = Command::new(env!("CARGO_BIN_EXE_r-engine")).args(["capabilities"]).output().unwrap();
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    assert!(done.stderr.is_empty(), "{}", String::from_utf8_lossy(&done.stderr));
    let report: Json = serde_json::from_slice(&done.stdout).expect("capabilities stdout is JSON");
    assert_eq!(report["schema"], "r-engine.capabilities");
    assert_eq!(report["schemaVersion"], 1);
    assert_eq!(report["renderPolicy"]["inEngineRendering"], false);
    assert_eq!(report["run"]["limits"]["scriptTimeout"]["off"], 0);
    assert_eq!(report["run"]["physics"]["default"], "off");
    assert!(report["run"]["profiles"]["kinds"].as_array().unwrap().iter().any(|kind| kind == "work"));
    assert_eq!(report["run"]["boot"]["summaryField"], "summary.boot");
    assert_eq!(report["run"]["progress"]["flag"], "--progress <file.jsonl>");
    assert_eq!(report["run"]["qa"]["schema"], 1);
    assert!(report["renderPolicy"]["diagnostics"].as_array().unwrap().iter().any(|item| item["flag"] == "--scene-svg <out.svg>"));
}

#[test]
fn summary_out_receives_the_same_spooled_summary_as_stdout() {
    let root = scratch("summary-out");
    let harness = root.join("Summary.luau");
    std::fs::write(&harness, "return function()\n\tprint('hello from a spooled line')\n\tprint('@done')\nend\n").unwrap();
    let out = root.join("nested").join("summary.json");
    let done = r_engine(&root)
        .args(["run", "--harness"])
        .arg(&harness)
        .arg("--roots")
        .arg(root.join("empty"))
        .args(["--seconds", "0.1", "--summary-out"])
        .arg(&out)
        .output()
        .unwrap();
    let stdout = String::from_utf8(done.stdout).unwrap();
    let stderr = String::from_utf8(done.stderr).unwrap();
    assert_eq!(done.status.code(), Some(0), "{stderr}\n{stdout}");
    let parsed: Json = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| panic!("stdout is one JSON line: {error}\n{stdout}"));
    assert_eq!(parsed["status"], "ok");
    assert!(parsed["output"].as_array().is_some_and(|lines| lines.iter().any(|line| line["message"] == "hello from a spooled line")), "{parsed}");
    let file = std::fs::read_to_string(&out).unwrap();
    assert_eq!(file.trim(), stdout.trim(), "the summary file holds the same JSON as stdout, with the spooled output");
    assert!(!file.contains("r-engine: run"), "the stderr status line is not in the JSON summary");
    assert!(stderr.contains("r-engine: run"), "{stderr}");

    // `--json-out` is accepted as the same option.
    let alias = root.join("alias.json");
    let done = r_engine(&root)
        .args(["run", "--harness"])
        .arg(&harness)
        .arg("--roots")
        .arg(root.join("empty"))
        .args(["--seconds", "0.1", "--json-out"])
        .arg(&alias)
        .output()
        .unwrap();
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let file: Json = serde_json::from_str(&std::fs::read_to_string(&alias).unwrap()).unwrap();
    assert_eq!(file["status"], "ok");
    let _ = std::fs::remove_dir_all(&root);
}

fn harness_file(root: &Path, name: &str, source: &str) -> PathBuf {
    let file = root.join(name);
    std::fs::write(&file, source).unwrap();
    file
}

#[test]
fn qa_exit_returns_3_for_non_pass_verdicts_and_0_for_pass() {
    let root = scratch("qa-exit");
    let pass = harness_file(&root, "Pass.luau", "return function(Context)\n\tContext.Pass('ok', { expected = true, observed = true })\n\tprint('@done')\nend\n");
    let fail = harness_file(&root, "Fail.luau", "return function(Context)\n\tContext.Fail('zombies.in_attack_range', { expected = 10, observed = 9 })\n\tprint('@done')\nend\n");
    let unmeasured = harness_file(&root, "Unmeasured.luau", "return function(Context)\n\tContext.Unmeasured('touch', { reason = 'no touch device' })\n\tprint('@done')\nend\n");
    let none = harness_file(&root, "None.luau", "return function() print('@done') end\n");
    let run = |harness: &Path, qa_exit: bool| -> (i32, Json, String) {
        let mut command = r_engine(&root);
        command.args(["run", "--harness"]).arg(harness).arg("--roots").arg(root.join("empty")).args(["--seconds", "0.05"]);
        if qa_exit {
            command.arg("--qa-exit");
        }
        let done = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&done.stdout);
        let summary: Json = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| panic!("stdout JSON: {error}\n{stdout}"));
        (done.status.code().unwrap_or(-1), summary, String::from_utf8_lossy(&done.stderr).into_owned())
    };
    let (code, summary, stderr) = run(&pass, true);
    assert_eq!(code, 0, "{summary}\n{stderr}");
    assert_eq!(summary["status"], "ok");
    assert_eq!(summary["qa"]["verdict"], "pass", "{summary}");
    assert!(stderr.contains("QA: PASS"), "{stderr}");
    let (code, summary, _) = run(&fail, false);
    assert_eq!(code, 0, "without --qa-exit the engine status is still 0: {summary}");
    assert_eq!(summary["status"], "ok");
    assert_eq!(summary["qa"]["verdict"], "fail", "{summary}");
    let (code, summary, stderr) = run(&fail, true);
    assert_eq!(code, 3, "{summary}\n{stderr}");
    assert_eq!(summary["status"], "ok", "motor OK, prueba FALLIDA: {summary}");
    assert_eq!(summary["qa"]["verdict"], "fail", "{summary}");
    assert_eq!(summary["qa"]["assertions"][0]["expected"], 10);
    assert_eq!(summary["qa"]["assertions"][0]["observed"], 9);
    assert!(stderr.contains("QA: FAIL"), "{stderr}");
    let (code, summary, _) = run(&unmeasured, true);
    assert_eq!(code, 3, "{summary}");
    assert_eq!(summary["qa"]["verdict"], "unmeasured", "{summary}");
    let (code, summary, _) = run(&none, true);
    assert_eq!(code, 3, "{summary}");
    assert_eq!(summary["qa"]["verdict"], "none", "{summary}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn qa_verdict_and_code_propagate_through_batch_and_batch_stream() {
    let root = scratch("qa-batch");
    let fail = harness_file(&root, "Fail.luau", "return function(Context)\n\tContext.Assert('not_met', false, { expected = 10, observed = 9 })\n\tprint('@done')\nend\n");
    let job_args = |qa_exit: bool| -> Vec<String> {
        let mut args = vec![
            "--harness".into(),
            fail.to_string_lossy().into_owned(),
            "--roots".into(),
            root.join("empty").to_string_lossy().into_owned(),
            "--seconds".into(),
            "0.05".into(),
        ];
        if qa_exit {
            args.push("--qa-exit".into());
        }
        args
    };
    let jobs = root.join("jobs.json");
    std::fs::write(&jobs, serde_json::json!({ "workers": 1, "jobs": [{ "id": "case", "args": job_args(true) }] }).to_string()).unwrap();
    let done = r_engine(&root).args(["run", "--batch"]).arg(&jobs).output().unwrap();
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let batch: Json = serde_json::from_slice(&done.stdout).unwrap();
    let result = &batch["results"][0];
    assert_eq!(result["code"], 3, "{result}");
    assert_eq!(result["qa"]["verdict"], "fail", "{result}");
    assert_eq!(result["summary"]["qa"]["verdict"], "fail", "{result}");

    let job = serde_json::json!({ "id": "stream-case", "args": job_args(true) }).to_string();
    let mut child = r_engine(&root).args(["run", "--batch-stream", "--workers", "1"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!("{job}\n").as_bytes()).unwrap();
    let done = child.wait_with_output().unwrap();
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let lines: Vec<&str> = std::str::from_utf8(&done.stdout).unwrap().lines().collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let result: Json = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(result["code"], 3, "{result}");
    assert_eq!(result["qa"]["verdict"], "fail", "{result}");
    assert_eq!(result["summary"]["qa"]["verdict"], "fail", "{result}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn qa_metadata_reports_version_seed_and_snapshot_fingerprint() {
    let root = scratch("qa-meta");
    let harness = harness_file(&root, "Meta.luau", "return function(Context)\n\tContext.Pass('ok')\n\tprint('@done')\nend\n");
    let snapshot = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("http-enabled.rbxlx");
    let done = r_engine(&root)
        .args(["run", "--harness"])
        .arg(&harness)
        .arg("--snapshot")
        .arg(&snapshot)
        .args(["--seconds", "0.05"])
        .output()
        .unwrap();
    assert_eq!(done.status.code(), Some(0), "{}{}", String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    let summary: Json = serde_json::from_slice(&done.stdout).unwrap();
    let qa = &summary["qa"];
    assert_eq!(qa["engineVersion"], env!("CARGO_PKG_VERSION"), "{qa}");
    assert_eq!(qa["seed"].as_f64(), Some(1.0), "{qa}");
    assert_eq!(qa["place"]["source"], "snapshots", "{qa}");
    assert_eq!(qa["place"]["count"], 1, "{qa}");
    assert_eq!(qa["place"]["sha256"].as_str().map(str::len), Some(64), "{qa}");
    assert_eq!(qa["verdict"], "pass", "{qa}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn boot_summary_and_progress_file_are_machine_readable() {
    let root = scratch("boot-progress");
    let harness = harness_file(
        &root,
        "Tiny.luau",
        "return { Prepare = function(Context) end, Run = function(Context) Context.Pass('ok') task.wait(0.15) print('@done') end }\n",
    );
    let progress = root.join("out").join("progress.jsonl");
    let done = r_engine(&root)
        .args(["run", "--harness"])
        .arg(&harness)
        .arg("--roots")
        .arg(root.join("empty"))
        .args(["--seconds", "1", "--fps", "10", "--progress"])
        .arg(&progress)
        .output()
        .unwrap();
    let stdout = String::from_utf8(done.stdout).unwrap();
    let stderr = String::from_utf8(done.stderr).unwrap();
    assert_eq!(done.status.code(), Some(0), "{stderr}\n{stdout}");
    let summary: Json = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| panic!("stdout JSON: {error}\n{stdout}"));
    assert_eq!(summary["status"], "ok", "{summary}");
    let boot = &summary["boot"];
    assert_eq!(boot["schema"], 1, "{boot}");
    assert_eq!(boot["runContext"], "client", "{boot}");
    assert_eq!(boot["mode"], "play", "{boot}");
    assert_eq!(boot["hasHarness"], true, "{boot}");
    assert_eq!(boot["placeScriptsBooted"], false, "{boot}");
    assert_eq!(boot["playerScripts"]["status"], "notWanted", "{boot}");
    assert_eq!(boot["scripts"]["client"], serde_json::json!({ "eligible": 0, "started": 0, "failed": 0 }), "{boot}");
    let lines: Vec<Json> = std::fs::read_to_string(&progress).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let names: Vec<&str> = lines.iter().map(|line| line["event"].as_str().unwrap()).collect();
    assert_eq!(&names[..3], &["start", "mounted", "boot"], "{lines:?}");
    assert_eq!(names.last(), Some(&"finish"), "{lines:?}");
    assert!(names.contains(&"frame"), "{lines:?}");
    let boot_event = lines.iter().find(|line| line["event"] == "boot").unwrap();
    assert_eq!(boot_event["boot"], *boot, "{boot_event}");
    let finish = lines.last().unwrap();
    assert_eq!(finish["status"], "ok", "{finish}");
    assert_eq!(finish["code"], 0, "{finish}");
    assert_eq!(finish["frames"], summary["frames"], "{finish}");
    assert_eq!(finish["qa"]["verdict"], "pass", "{finish}");
    assert!(stderr.contains("r-engine: run"), "{stderr}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn record_refuses_qa_assertions_and_qa_exit() {
    let root = scratch("qa-record");
    let harness = harness_file(&root, "QA.luau", "return function(Context)\n\tContext.Pass('x')\nend\n");
    let out = root.join("out");
    let run = |extra: &[&str]| {
        let mut command = r_engine(&root);
        command.args(["record", "--harness"]).arg(&harness).arg("--roots").arg(root.join("empty")).arg("--out").arg(&out).args(["--seconds", "0.05"]).args(extra);
        command.output().unwrap()
    };
    let refused = run(&["--qa-exit"]);
    assert_eq!(refused.status.code(), Some(1), "{}", String::from_utf8_lossy(&refused.stderr));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--qa-exit is a run option"), "{}", String::from_utf8_lossy(&refused.stderr));
    let no_progress = run(&["--progress", "progress.jsonl"]);
    assert_eq!(no_progress.status.code(), Some(1), "{}", String::from_utf8_lossy(&no_progress.stderr));
    assert!(String::from_utf8_lossy(&no_progress.stderr).contains("--progress is a run option"), "{}", String::from_utf8_lossy(&no_progress.stderr));
    let called = run(&[]);
    assert_eq!(called.status.code(), Some(1), "{}{}", String::from_utf8_lossy(&called.stdout), String::from_utf8_lossy(&called.stderr));
    let combined = format!("{}{}", String::from_utf8_lossy(&called.stdout), String::from_utf8_lossy(&called.stderr));
    assert!(combined.contains("QA assertions are a run option (not available in record)"), "{combined}");
    let _ = std::fs::remove_dir_all(&root);
}
