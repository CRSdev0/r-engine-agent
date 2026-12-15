//! An `r-engine run` cannot outlive its job (src/watchdog.rs): the wall-clock cap, the stop after repeated script timeouts and
//! the exit when the parent process is gone; a failed run exits 1 with its summary, while a run's exit follows its status,
//! not its scripts' errors; and what a script exhausts (the held values of src/lua/refs.rs, the run's
//! stack) is its error, not the end of the run; and a profile it cannot take (a kind the profiling suite does not know)
//! stops a run before it starts, while the hardware counters' readings leave a recording as it was; through the built
//! `r-engine`.

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("r-engine-guards-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(root.join("empty")).unwrap();
    root
}

fn harness(root: &Path, source: &str) -> String {
    let file = root.join("Guard.luau");
    std::fs::write(&file, source).unwrap();
    file.to_string_lossy().into_owned()
}

fn r_engine(root: &Path, harness: &str, extra: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_r-engine"));
    command.args(["run", "--harness", harness, "--roots", &root.join("empty").to_string_lossy()]).args(extra);
    for name in ["R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH"] {
        command.env_remove(name);
    }
    command
}

#[test]
fn help_after_run_or_record_prints_the_usage() {
    // help after `run` or `record` prints the usage instead of starting a run that lacks its `--harness`
    for words in [&["run", "--help"][..], &["run", "-h"], &["record", "--help"], &["record", "-h"]] {
        let done = Command::new(env!("CARGO_BIN_EXE_r-engine")).args(words).output().unwrap();
        assert_eq!(done.status.code(), Some(0), "{words:?}: {}", String::from_utf8_lossy(&done.stderr));
        assert!(String::from_utf8_lossy(&done.stdout).starts_with("usage: r-engine record --harness"), "{words:?}");
    }
}

/// The cap ends the run with 124 at the deadline the process's cap thread (watchdog.rs cap_run) and the run's own watches both
/// count from the command's start, whichever is first: the thread with its message, or the run itself, its spinning script
/// stopped by the deadline, with its summary and the cap's error in it (on a loaded host the run was first, at 2.99 s of its
/// own clock).
#[test]
fn a_run_past_its_wall_clock_cap_exits_124() {
    let root = scratch("cap");
    let spin = harness(&root, "return function() while true do end end");
    let started = Instant::now();
    let done = r_engine(&root, &spin, &["--seconds", "1", "--script-timeout", "0", "--max-wall-seconds", "3"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&done.stderr);
    assert_eq!(done.status.code(), Some(124), "{stderr}");
    let summary = serde_json::from_slice::<serde_json::Value>(&done.stdout).ok();
    let run_ended_it = summary.as_ref().is_some_and(|summary| {
        summary["status"] == "error"
            && summary["output"].as_array().is_some_and(|output| output.iter().any(|entry| entry["kind"] == "error" && entry["message"].as_str().is_some_and(|message| message.ends_with(": reached wall-clock cap (3.0 s)"))))
    });
    assert!(stderr.contains("wall-clock cap reached after 3 s") || run_ended_it, "{stderr}
{summary:?}");
    assert!(started.elapsed() >= Duration::from_secs(3), "the cap came early: {:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_secs(30));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn repeated_script_timeouts_stop_the_run_with_126_and_its_output() {
    let root = scratch("timeouts");
    let spin = harness(&root, "return function() game:GetService('RunService').Heartbeat:Connect(function() while true do end end) end");
    let done = r_engine(&root, &spin, &["--seconds", "5", "--fps", "10", "--script-timeout", "0.02", "--max-script-timeouts", "2"]).output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    assert_eq!(done.status.code(), Some(126), "{stderr}");
    assert!(stderr.contains("r-engine: script timeout 2 at"), "{stderr}");
    let summary: serde_json::Value = serde_json::from_str(stdout.trim()).expect("the summary on stdout");
    assert_eq!(summary["status"], "error");
    assert!(summary["failure"].as_str().unwrap().contains("2 script timeouts: the run stops"), "{summary}");
    assert!(summary["frames"].as_u64().unwrap() < 10, "{summary}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A call that takes its resumption past the script timeout is followed by the timeout's error at the next safepoint, under
/// `--profile work` as without a profile (src/watchdog.rs): a sort of 3,000,000 numbers, after some script work in a resumption
/// after the first frame, past a 0.05 s limit. The plain run went on (the watchdog counted the resumption's work from its first
/// look, after the sort) while the profiled one timed out after the sort.
#[test]
fn a_long_call_is_followed_by_the_script_timeout_with_or_without_a_profile() {
    let root = scratch("long-call");
    let sorts = harness(
        &root,
        "return function()
	local Base = table.create(1000)
	for I = 1, 1000 do Base[I] = (I * 7919) % 1003 end
	local T = table.create(3e6)
	for K = 0, 2999 do table.move(Base, 1, 1000, K * 1000 + 1, T) end
	task.wait()
	local Sum = 0
	for I = 1, 1e4 do Sum += I end
	print('before', Sum)
	table.sort(T)
	print('after')
end",
    );
    let mut outputs = Vec::new();
    for profile in [None, Some(root.join("profile"))] {
        let mut command = r_engine(&root, &sorts, &["--seconds", "0.1", "--script-timeout", "0.05", "--max-script-timeouts", "0"]);
        if let Some(profile) = &profile {
            command.args(["--profile", "work", "--profile-out", &profile.to_string_lossy()]);
        }
        let done = command.output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
        assert!(stderr.contains("r-engine: script timeout 1 at") && stderr.contains("Guard:11"), "profile {profile:?}: {stderr}");
        let summary: serde_json::Value = serde_json::from_str(stdout.trim()).expect("the summary on stdout");
        assert_eq!(summary["script_timeouts"], 1, "profile {profile:?}: {summary}");
        let lines: Vec<String> = summary["output"].as_array().unwrap().iter().map(|entry| entry["message"].as_str().unwrap().to_string()).collect();
        assert_eq!(lines[..2], ["before 50005000", "Script timeout: exhausted allowed execution time"], "profile {profile:?}");
        outputs.push(lines);
    }
    assert_eq!(outputs[0], outputs[1], "the plain run's output, then the profiled run's");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_run_whose_harness_fails_exits_1_with_its_whole_summary() {
    // it exited 0 with status `error` in its summary, which a caller that checks the exit code first read as a pass
    let root = scratch("failed");
    let fails = harness(&root, "return function() print('before') task.wait(0.1) assert(false, 'boom') end");
    let done = r_engine(&root, &fails, &["--seconds", "0.5"]).output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    assert_eq!(done.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("r-engine: run error; 31 frames; 2 output lines; 1 errors;"), "{stderr}");
    let summary: serde_json::Value = serde_json::from_str(stdout.trim()).expect("the summary on stdout");
    assert_eq!(summary["status"], "error", "{summary}");
    assert!(summary["failure"].as_str().unwrap().contains("boom"), "{summary}");
    assert_eq!((summary["frames"].as_u64(), summary["errors"].as_u64()), (Some(31), Some(1)), "{summary}");
    let output = summary["output"].as_array().unwrap();
    assert_eq!(output[0]["message"], "before", "{summary}");
    assert_eq!(output[1]["kind"], "error", "{summary}");
    // a recording exits the same way, its files written and its summary printed as they were
    let out = root.join("out");
    let mut record = Command::new(env!("CARGO_BIN_EXE_r-engine"));
    record.args(["record", "--harness", &fails, "--roots", &root.join("empty").to_string_lossy(), "--out", &out.to_string_lossy(), "--seconds", "0.5"]);
    for name in ["R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH"] {
        record.env_remove(name);
    }
    let recorded = record.output().unwrap();
    assert_eq!(recorded.status.code(), Some(1), "{}", String::from_utf8_lossy(&recorded.stderr));
    let summary: serde_json::Value = serde_json::from_slice(&recorded.stdout).expect("the summary on stdout");
    assert_eq!(summary["status"], "error", "{summary}");
    assert!(summary["failure"].as_str().unwrap().contains("boom"), "{summary}");
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(out.join("summary.json")).unwrap()).unwrap();
    assert_eq!(saved, summary);
    assert!(out.join("playback.json").is_file() && out.join("events.json").is_file());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_run_exits_by_its_status_not_by_its_script_errors() {
    // a spawned thread's error is the script's (counted in `errors`): the run goes on and ends `ok`, ended by `@done` here
    let root = scratch("clean");
    let spawned = harness(&root, "return function() task.spawn(function() error('a spawned thread fails') end) task.wait(0.1) print('@done') end");
    let done = r_engine(&root, &spawned, &["--seconds", "1"]).output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    assert_eq!(done.status.code(), Some(0), "{stderr}");
    let summary: serde_json::Value = serde_json::from_str(stdout.trim()).expect("the summary on stdout");
    assert_eq!((summary["status"].as_str(), summary["errors"].as_u64(), summary["done"].as_bool()), (Some("ok"), Some(1), Some(true)), "{summary}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn a_run_whose_parent_is_gone_exits() {
    // cmd starts r-engine in the background and exits at once: r-engine's parent is gone
    let root = scratch("parent");
    let wait = harness(&root, "return function() while true do task.wait() end end");
    let log = root.join("r-engine.log");
    let line = format!(
        "start \"\" /b \"{}\" run --harness \"{wait}\" --roots \"{}\" --seconds 1000 --max-wall-seconds 60 > \"{}\" 2>&1",
        env!("CARGO_BIN_EXE_r-engine"),
        root.join("empty").display(),
        log.display()
    );
    // (cmd reads its own quoting: the line goes as it is)
    use std::os::windows::process::CommandExt;
    let status = Command::new("cmd").raw_arg(format!("/d /s /c \"{line}\"")).status().unwrap();
    assert!(status.success());
    let started = Instant::now();
    let mut text = String::new();
    while started.elapsed() < Duration::from_secs(45) {
        text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.contains("is gone; exiting") {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(text.contains("its parent process (pid") && text.contains("is gone; exiting"), "{text}");
    std::thread::sleep(Duration::from_millis(500));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_runaway_that_fills_the_reference_stack_errors_in_its_script_and_the_run_goes_on() {
    // A Heartbeat handler runs in a resumption no Luau pcall wraps: there mlua's panic for a full reference stack ended
    // the run with exit 101 and no summary (a loop that queued a task.defer per hit). A BindableEvent fire
    // with a table argument holds a slot until its handler runs, as a deferred thread does, without a thread's memory.
    let root = scratch("refs");
    let runaway = harness(
        &root,
        "return function()
            local Event = Instance.new('BindableEvent')
            local Handled = 0
            Event.Event:Connect(function() Handled += 1 end)
            local Fired = false
            game:GetService('RunService').Heartbeat:Connect(function()
                if Fired then return end
                Fired = true
                for _ = 1, 2000000 do Event:Fire({}) end
            end)
            task.wait(1)
            print('handled', Handled > 800000)
            print('@done')
        end",
    );
    let done = r_engine(&root, &runaway, &["--seconds", "3"]).output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    assert_eq!(done.status.code(), Some(0), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    let summary: serde_json::Value = serde_json::from_str(stdout.trim()).expect("the summary on stdout");
    assert_eq!(summary["done"], true, "{summary}");
    let output = summary["output"].as_array().unwrap();
    let refused = output.iter().find(|entry| entry["message"].as_str().unwrap().contains("Fire: too many threads and values held for scripts")).expect("the refusal");
    assert_eq!(refused["kind"], "error");
    assert!(refused["trace"].as_str().unwrap().contains("Guard"), "{refused}");
    assert!(output.iter().any(|entry| entry["message"] == "handled true"), "{summary}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_deep_instance_tree_does_not_overflow_a_runs_stack() {
    // GetDescendants, Clone, parenting and Destroy recurse along the tree: on the main thread's 1 MiB they overflowed it
    // on a 3,000-deep tree, where the service's workers (64 MiB) ran the same job
    let root = scratch("deep");
    let deep = harness(
        &root,
        "return function()
            local Root = Instance.new('Folder')
            local At = Root
            for _ = 1, 3000 do
                local Child = Instance.new('Folder')
                Child.Parent = At
                At = Child
            end
            print(#Root:GetDescendants(), Root:Clone() ~= nil)
            Root.Parent = workspace
            Root:Destroy()
            print('@done')
        end",
    );
    let done = r_engine(&root, &deep, &["--seconds", "1"]).output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    assert_eq!(done.status.code(), Some(0), "{stderr}");
    let summary: serde_json::Value = serde_json::from_str(stdout.trim()).expect("the summary on stdout");
    assert!(summary["output"].as_array().unwrap().iter().any(|entry| entry["message"] == "3000 true"), "{summary}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_profile_kind_r_engine_does_not_know_stops_a_recording_before_it_starts() {
    // it used to be taken for `--profile` alone: the recording ran, wrote no profile and exited 0
    let root = scratch("profile-kind");
    let said = harness(&root, "return function() print('ran') end");
    let out = root.join("out");
    let mut record = Command::new(env!("CARGO_BIN_EXE_r-engine"));
    record.args(["record", "--harness", &said, "--roots", &root.join("empty").to_string_lossy(), "--out", &out.to_string_lossy(), "--profile", "memroy"]).current_dir(&root);
    for name in ["R_ENGINE_PROFILE", "R_ENGINE_PROFILE_OUT", "R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH"] {
        record.env_remove(name);
    }
    let done = record.output().unwrap();
    let stderr = String::from_utf8_lossy(&done.stderr);
    assert_eq!(done.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("no kind \"memroy\" (kinds: work, caches, alloc, heap, timeline, cpu, hw, phases, time, boundary, all)"), "{stderr}");
    assert!(done.stdout.is_empty(), "nothing ran: {}", String::from_utf8_lossy(&done.stdout));
    assert!(!out.exists(), "no recording, no profile");
    let _ = std::fs::remove_dir_all(&root);
}

/// The hardware counters change nothing a recording holds: with the mock counter source (R_ENGINE_HW_COUNTERS=mock: the
/// readings at every frame, phase mark, engine step and safepoint sample are taken, the thread's cycle count standing in
/// for the CPU's counters), a frozen-clock recording is byte for byte the unprofiled one, and the profile has its counts
#[test]
fn hardware_counters_leave_a_recording_as_it_was() {
    let root = scratch("hw-recording");
    let busy = harness(&root, "return function(Context)\n\tlocal RunService = game:GetService(\"RunService\")\n\tlocal parts = {}\n\tfor i = 1, 200 do\n\t\tlocal part = Instance.new(\"Part\")\n\t\tpart.Position = Vector3.new(i, 0, 0)\n\t\tpart.Parent = workspace\n\t\tparts[i] = part\n\tend\n\tContext.ProfilePhase(\"steady\")\n\tRunService.Heartbeat:Connect(function(dt)\n\t\tfor i, part in parts do\n\t\t\tpart.Position += Vector3.new(0, dt * (i % 7), 0)\n\t\tend\n\t\tlocal x = 0\n\t\tfor i = 1, 20000 do\n\t\t\tx += i % 13\n\t\tend\n\tend)\nend\n");
    let record = |name: &str, profile: Option<&Path>| -> PathBuf {
        let out = root.join(name);
        let mut command = Command::new(env!("CARGO_BIN_EXE_r-engine"));
        command.args(["record", "--harness", &busy, "--roots", &root.join("empty").to_string_lossy(), "--out", &out.to_string_lossy(), "--seconds", "1"]).current_dir(&root);
        for name in ["R_ENGINE_PROFILE", "R_ENGINE_PROFILE_OUT", "R_ENGINE_PROFILE_COUNTERS", "R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH"] {
            command.env_remove(name);
        }
        command.env("R_ENGINE_FROZEN_CLOCK", "1").env("R_INTERFACE_EPOCH", "1790460000").env("R_ENGINE_HW_COUNTERS", "mock");
        if let Some(profile) = profile {
            command.args(["--profile", "hw,timeline", "--profile-out", &profile.to_string_lossy()]);
        }
        let done = command.output().unwrap();
        assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
        out
    };
    let profile = root.join("profile");
    let (plain, counted) = (record("plain", None), record("counted", Some(&profile)));
    let mut files: Vec<String> = std::fs::read_dir(&plain).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    files.sort();
    assert!(files.iter().any(|file| file == "playback.json") && files.iter().any(|file| file == "scene.rbxm"), "{files:?}");
    for file in &files {
        let (a, b) = (std::fs::read(plain.join(file)).unwrap(), std::fs::read(counted.join(file)).unwrap());
        if file == "summary.json" {
            // (the summary names the folder it was written to)
            let strip = |bytes: &[u8]| -> serde_json::Value {
                let mut summary: serde_json::Value = serde_json::from_slice(bytes).unwrap();
                summary.as_object_mut().unwrap().remove("out");
                summary
            };
            assert_eq!(strip(&a), strip(&b), "summary.json");
        } else {
            assert!(a == b, "{file} differs with --profile hw");
        }
    }
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(profile.join("profile.json")).unwrap()).unwrap();
    let counters = &json["counters"];
    assert_eq!(counters["source"], "mock", "{counters}");
    assert!(counters["run"]["counts"]["cycles"].as_u64().unwrap() > 0, "{counters}");
    assert!(counters["readings"]["calls"].as_u64().unwrap() > 0, "the VM's hook read around calls: {}", counters["readings"]);
    assert_eq!(counters["readings"]["matched"], counters["readings"]["count"], "{}", counters["readings"]);
    // (a row a frame: as many as the timeline's, which the same frame hook takes)
    let frames = counters["frames"]["rows"].as_array().unwrap().len();
    assert!(frames > 0 && frames == json["timeline"]["rows"].as_array().unwrap().len(), "{frames} frames counted");
    let _ = std::fs::remove_dir_all(&root);
}
