//! Built-binary checks for agent-facing CLI surfaces: `r-engine capabilities` and streaming the
//! run's JSON summary to `--summary-out` / `--json-out` while keeping stdout pure JSON.

use std::{
    path::{Path, PathBuf},
    process::Command,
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
    for name in ["R_ENGINE_PROFILE", "R_ENGINE_PROFILE_OUT", "R_ENGINE_PROFILE_COUNTERS", "R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH"] {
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
