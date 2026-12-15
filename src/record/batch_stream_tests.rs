//! `r-engine run --batch-stream` ([`super`]): a line a job, each written as it ends; a job's own switches and threads; the same
//! result whatever ran before it on its thread and whatever its thread count.

use super::*;
use std::io::Read;
use std::path::PathBuf;

/// A folder of this test's own, empty
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("r-engine-batch-stream-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    dir
}

/// A job's line: `harness` run on a server for `seconds`, physics on (NextGen), with `extra` fields
fn job(dir: &std::path::Path, id: &str, harness: &str, seconds: f64, extra: serde_json::Value) -> String {
    let mut value = serde_json::json!({
        "id": id,
        "harness": harness,
        "args": ["--harness", dir.join(format!("{id}.luau")).to_string_lossy(), "--roots", dir.join("empty").to_string_lossy(), "--seconds", seconds.to_string(), "--run-context", "server", "--physics", "on", "--physics-solver", "nextgen"],
    });
    if let serde_json::Value::Object(fields) = extra {
        value.as_object_mut().unwrap().extend(fields);
    }
    value.to_string()
}

/// What a stream writes, as it writes it
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        lock(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Sink {
    fn lines(&self) -> Vec<String> {
        String::from_utf8(lock(&self.0).clone()).unwrap().lines().map(str::to_owned).collect()
    }
}

/// The stream of `lines` on `workers` workers: its exit code and its lines, read by their ids
fn stream(lines: &[String], workers: usize) -> (i32, BTreeMap<String, (serde_json::Value, String)>, usize) {
    let text = lines.iter().map(|line| format!("{line}\n")).collect::<String>();
    let sink = Sink::default();
    let code = serve(move || std::io::Cursor::new(text.into_bytes()), Box::new(sink.clone()), workers, &Host::default(), false);
    let written = sink.lines();
    let count = written.len();
    let by_id = written.into_iter().map(|line| {
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        (value["id"].as_str().unwrap_or("(none)").to_string(), (value, line))
    });
    (code, by_id.collect(), count)
}

/// The summary's text in a result's line, as written (it comes last)
fn summary_text(line: &str) -> &str {
    let at = line.find(",\"summary\":").expect("a summary") + ",\"summary\":".len();
    &line[at..line.len() - 1]
}

/// The trace hash computed another way: the summary read, the excluded members taken out, written again
fn trace_by_value(summary: &str) -> String {
    let mut value: serde_json::Value = serde_json::from_str(summary).unwrap();
    for name in TRACE_EXCLUDED {
        value.as_object_mut().unwrap().remove(name);
    }
    format!("{:x}", Sha256::digest(serde_json::to_string(&value).unwrap().as_bytes()))
}

const PRINTS: &str = "return function(Context) print(\"@hello \" .. tostring(Context ~= nil)) end";

/// Every line gets its line, a good job's with the old summary, its trace's hash, its reads and times; a line that is no job,
/// a job with a switch no run reads and a job that panics fail alone, and the stream goes on to its input's end (exit 0)
#[test]
fn each_job_gets_its_line_and_the_stream_ends_with_its_input() {
    let dir = scratch("lines");
    let lines = vec![
        job(&dir, "a", PRINTS, 0.05, serde_json::json!({})),
        "{\"id\": \"broken\", \"args\": 3}".to_string(),
        job(&dir, "test-panic-1", PRINTS, 0.05, serde_json::json!({})),
        job(&dir, "b", PRINTS, 0.05, serde_json::json!({ "envOverrides": { "R_ENGINE_NOT_A_SWITCH": "1" } })),
        job(&dir, "c", PRINTS, 0.05, serde_json::json!({ "envOverrides": { "R_ENGINE_FROZEN_CLOCK": "1", "R_INTERFACE_EPOCH": null } })),
        "not json".to_string(),
        job(&dir, "d", PRINTS, 0.05, serde_json::json!({ "maxThreads": 4 })),
    ];
    let (code, results, count) = stream(&lines, 2);
    assert_eq!(code, 0);
    assert_eq!(count, lines.len(), "{results:?}");
    for id in ["a", "c", "d"] {
        let (value, line) = &results[id];
        assert_eq!(value["code"], 0, "{line}");
        assert!(value["summary"]["output"].to_string().contains("@hello true"), "{line}");
        let summary = summary_text(line);
        assert_eq!(value["traceSha256"].as_str(), Some(trace_by_value(summary).as_str()), "{line}");
        assert_eq!(value["traceSha256"].as_str().map(str::len), Some(64));
        assert!(value["wallMs"].as_f64().unwrap() > 0.0 && value["wallSeconds"].as_f64().unwrap() > 0.0);
        assert!(value["envReads"].as_array().unwrap().iter().any(|name| name == "R_ENGINE_PHYSICS_WORLD_PHASE"), "{line}");
        assert!(value["envReads"].as_array().unwrap().windows(2).all(|pair| pair[0].as_str() < pair[1].as_str()));
    }
    // (the frozen clock job read the switches it set)
    assert!(results["c"].0["envReads"].as_array().unwrap().iter().any(|name| name == "R_ENGINE_FROZEN_CLOCK"));
    let (panicked, _) = &results["test-panic-1"];
    assert_eq!(panicked["code"], 1);
    assert!(panicked["error"].as_str().unwrap().contains("panicked"), "{panicked}");
    assert_eq!(results["broken"].0["code"], 2);
    assert_eq!(results["(none)"].0["code"], 2);
    assert_eq!(results["b"].0["code"], 2);
    assert!(results["b"].0["error"].as_str().unwrap().contains("R_ENGINE_NOT_A_SWITCH"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A reader of what a test gives it bit by bit, its end when the sender is dropped
struct Fed(std::sync::mpsc::Receiver<Vec<u8>>, std::collections::VecDeque<u8>);

impl Read for Fed {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.1.is_empty() {
            match self.0.recv() {
                Ok(bytes) => self.1.extend(bytes),
                Err(_) => return Ok(0),
            }
        }
        let count = buffer.len().min(self.1.len());
        for (slot, byte) in buffer.iter_mut().zip(self.1.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }
}

/// A result is written the moment its job ends, before the input does: the second job is only sent once the first one's line
/// is out, and the stream ends when the input does
#[test]
fn a_result_is_written_before_the_input_ends() {
    let dir = scratch("flush");
    let (send, receive) = std::sync::mpsc::channel::<Vec<u8>>();
    let sink = Sink::default();
    let served = {
        let sink = sink.clone();
        std::thread::spawn(move || serve(move || std::io::BufReader::new(Fed(receive, Default::default())), Box::new(sink), 1, &Host::default(), false))
    };
    send.send(format!("{}\n", job(&dir, "first", PRINTS, 0.05, serde_json::json!({}))).into_bytes()).unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(120);
    while sink.lines().is_empty() {
        assert!(Instant::now() < deadline, "the first job's line did not come before the input ended");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    send.send(format!("{}\n", job(&dir, "second", PRINTS, 0.05, serde_json::json!({}))).into_bytes()).unwrap();
    drop(send);
    assert_eq!(served.join().unwrap(), 0);
    let ids: Vec<String> = sink.lines().iter().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, ["first", "second"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A job's switches are its own: the world phase one job sets is its run's, not the other's, and in its reads
#[test]
fn a_job_runs_with_its_own_switches() {
    let dir = scratch("switches");
    let lines = vec![
        job(&dir, "phase2", PRINTS, 0.05, serde_json::json!({ "envOverrides": { "R_ENGINE_PHYSICS_WORLD_PHASE": "2" } })),
        job(&dir, "phase1", PRINTS, 0.05, serde_json::json!({ "envOverrides": { "R_ENGINE_PHYSICS_WORLD_PHASE": "1" } })),
        job(&dir, "unset", PRINTS, 0.05, serde_json::json!({ "envOverrides": { "R_ENGINE_PHYSICS_WORLD_PHASE": null } })),
    ];
    let (code, results, _) = stream(&lines, 3);
    assert_eq!(code, 0);
    assert_eq!(results["phase2"].0["summary"]["physicsClock"]["worldPhase"], 2, "{}", results["phase2"].1);
    assert_eq!(results["phase1"].0["summary"]["physicsClock"]["worldPhase"], 1, "{}", results["phase1"].1);
    assert_eq!(results["unset"].0["summary"]["physicsClock"]["worldPhase"], 0, "{}", results["unset"].1);
    for id in ["phase2", "phase1", "unset"] {
        assert!(results[id].0["envReads"].as_array().unwrap().iter().any(|name| name == "R_ENGINE_PHYSICS_WORLD_PHASE"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ten towers of 72 boxes falling onto a floor (ten islands, 720 parts: past the broadphase's, narrowphase's and island
/// solver's thresholds for helpers), every box's position printed with every bit
const TOWERS: &str = r#"return function(Context)
    local floor = Instance.new("Part")
    floor.Anchored = true
    floor.Size = Vector3.new(400, 2, 400)
    floor.Position = Vector3.new(0, -1, 0)
    floor.Parent = workspace
    local boxes = {}
    for tower = 0, 9 do
        for layer = 0, 7 do
            for i = 0, 8 do
                local box = Instance.new("Part")
                box.Size = Vector3.new(2, 2, 2)
                box.Position = Vector3.new(tower * 30 + (i % 3) * 2.05 - 135, 1.2 + layer * 2.1, math.floor(i / 3) * 2.05 + (layer % 2) * 0.3)
                box.Parent = workspace
                table.insert(boxes, box)
            end
        end
    end
    task.wait(0.6)
    local out = {}
    for _, box in boxes do
        local p = box.Position
        table.insert(out, string.format("%.17g %.17g %.17g", p.X, p.Y, p.Z))
    end
    print(table.concat(out, ";"))
end"#;

/// The towers come out with the same bits at maxThreads 1, 2, 4 and 8 on a stream of 8 threads, and as a job with no
/// thread budget of its own (the old path's thread) runs them
#[test]
fn a_job_has_the_same_bits_at_every_thread_count() {
    let dir = scratch("threads");
    crate::world::physics::set_job_tokens(8);
    let lines: Vec<String> = [1, 2, 4, 8].iter().map(|max| job(&dir, &format!("towers-{max}"), TOWERS, 0.75, serde_json::json!({ "maxThreads": max }))).collect();
    let (code, results, _) = stream(&lines, 1);
    assert_eq!(code, 0);
    let hashes: Vec<&str> = [1, 2, 4, 8].iter().map(|max| results[&format!("towers-{max}")].0["traceSha256"].as_str().unwrap()).collect();
    let printed = results["towers-1"].0["summary"]["output"].to_string();
    assert!(printed.matches(';').count() == 719, "the towers did not print: {}", &printed[..printed.len().min(400)]);
    assert!(hashes.iter().all(|hash| *hash == hashes[0]), "{hashes:?}");
    // (the old path: the job alone, no stream job on its thread)
    let words: Vec<String> = serde_json::from_str::<serde_json::Value>(&lines[0]).unwrap()["args"].as_array().unwrap().iter().map(|word| word.as_str().unwrap().to_string()).collect();
    let (done, _) = crate::record::run::batch_job(&words, Some(TOWERS.to_string()), false, &Host::default(), Instant::now()).unwrap();
    assert_eq!(trace_sha256(&serde_json::to_string(&done.summary).unwrap()).as_deref(), Some(hashes[0]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 200 jobs back to back on one worker, five kinds mixed: each comes out as its kind's first did (no global, part, random
/// draw, module or physics state carried from one job to the next)
#[test]
fn back_to_back_jobs_leave_nothing_behind() {
    let dir = scratch("leaks");
    let kinds = [
        ("globals", "return function(Context) _G.count = (_G.count or 0) + 1; shared.count = (shared.count or 0) + 1; print(_G.count, shared.count) end"),
        ("parts", "return function(Context) for i = 1, 5 do local p = Instance.new('Part'); p.Name = 'p' .. i; p.Parent = workspace end; print(#workspace:GetChildren()) end"),
        ("random", "return function(Context) print(math.random(), Random.new():NextNumber(), os.clock() >= 0) end"),
        ("physics", "return function(Context) local p = Instance.new('Part'); p.Position = Vector3.new(0, 10, 0); p.Parent = workspace; task.wait(0.2); print(string.format('%.17g', p.Position.Y)) end"),
        ("frames", "return function(Context) local n = 0; game:GetService('RunService').Heartbeat:Connect(function() n += 1 end); task.wait(0.1); print(n) end"),
    ];
    let lines: Vec<String> = (0..200).map(|index| {
        let (kind, harness) = kinds[index % kinds.len()];
        job(&dir, &format!("{kind}-{index:03}"), harness, 0.3, serde_json::json!({}))
    }).collect();
    let (code, results, count) = stream(&lines, 1);
    assert_eq!((code, count), (0, 200));
    for (kind, _) in kinds {
        let first = &results[&format!("{kind}-{:03}", kinds.iter().position(|(name, _)| *name == kind).unwrap())].0;
        assert_eq!(first["code"], 0, "{first}");
        for (id, (value, _)) in results.iter().filter(|(id, _)| id.starts_with(kind)) {
            assert_eq!(value["traceSha256"], first["traceSha256"], "{id} differs from its kind's first: {} against {}", value["summary"]["output"], first["summary"]["output"]);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where a light job's time goes in a stream (not a check: `cargo test --release stream_job_overhead -- --ignored --nocapture`)
#[test]
#[ignore]
fn stream_job_overhead() {
    let dir = scratch("overhead");
    let harness = std::env::var("WP3_HARNESS").map(|path| std::fs::read_to_string(path).unwrap()).unwrap_or_else(|_| PRINTS.to_string());
    let seconds: f64 = std::env::var("WP3_SECONDS").ok().and_then(|text| text.parse().ok()).unwrap_or(0.02);
    let runs: usize = std::env::var("WP3_RUNS").ok().and_then(|text| text.parse().ok()).unwrap_or(60);
    modules::reuse_compiled_modules();
    modules::set_batch_frozen(true);
    let mut walls = Vec::new();
    let mut tree = String::new();
    for index in 0..runs {
        let line = job(&dir, &format!("j{index}"), &harness, seconds, serde_json::json!({}));
        let parsed: Job = serde_json::from_str(&line).unwrap();
        let started = Instant::now();
        crate::timing::begin(started);
        let (text, _) = run_job(parsed, &Host::default());
        walls.push(started.elapsed().as_secs_f64() * 1000.0);
        if let Some((phases, _)) = crate::timing::finish_tree() {
            tree = phases;
        }
        assert!(text.contains("\"code\":0"), "{text}");
    }
    let mut warm = walls[runs / 6..].to_vec();
    crate::sort::by(&mut warm, f64::total_cmp);
    eprintln!("stream job wall over {} warm jobs: min {:.2} ms, p50 {:.2} ms, p95 {:.2} ms", warm.len(), warm[0], warm[warm.len() / 2], warm[warm.len() * 95 / 100]);
    eprintln!("the last job's phases:\n{tree}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What tracking the switch reads costs a job: a read's time through env_track against the plain `OnceLock` read it replaced,
/// times the reads a light and a heavy job make (not a check: `cargo test --release env_read_cost -- --ignored --nocapture`)
#[test]
#[ignore]
fn env_read_cost() {
    use crate::env_track::{self, Key};
    use std::hint::black_box;
    static CELL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    const ROUNDS: u32 = 20_000_000;
    let time = |read: &dyn Fn() -> bool| {
        let started = Instant::now();
        let mut count = 0u32;
        for _ in 0..ROUNDS {
            count += u32::from(black_box(read()));
        }
        black_box(count);
        started.elapsed().as_secs_f64() * 1e9 / f64::from(ROUNDS)
    };
    let read = || env_track::cached(Key::R_ENGINE_TURN_MAP, &CELL, |value| value != Some("0"));
    let plain = time(&|| *CELL.get_or_init(|| std::env::var("R_ENGINE_TURN_MAP").as_deref() != Ok("0")));
    let outside = time(&read);
    let inside = {
        let _env = env_track::enter(Some(env_track::Job::new([]).unwrap()));
        time(&read)
    };
    let other_set = {
        let _env = env_track::enter(Some(env_track::Job::new([("R_ENGINE_AERO", Some("0"))]).unwrap()));
        time(&read)
    };
    let own = {
        let _env = env_track::enter(Some(env_track::Job::new([("R_ENGINE_TURN_MAP", Some("0"))]).unwrap()));
        time(&read)
    };
    eprintln!("a read: plain OnceLock {plain:.2} ns; env_track outside a job {outside:.2} ns, in a job {inside:.2} ns, in a job setting another switch {other_set:.2} ns, in a job setting this one {own:.2} ns");
    let added = (other_set.max(inside) - plain).max(0.0);
    let dir = scratch("reads");
    for (name, harness, seconds) in [("prints", PRINTS, 0.02), ("towers", TOWERS, 0.75)] {
        let parsed: Job = serde_json::from_str(&job(&dir, name, harness, seconds, serde_json::json!({}))).unwrap();
        let before = env_track::reads_here();
        let started = Instant::now();
        let (text, _) = run_job(parsed, &Host::default());
        let wall = started.elapsed().as_secs_f64();
        let reads = env_track::reads_here() - before;
        assert!(text.contains("\"code\":0"), "{text}");
        eprintln!("{name}: {reads} reads in {:.1} ms: {:.4} % of the job at {added:.2} ns a read", wall * 1000.0, reads as f64 * added * 1e-9 / wall * 100.0);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
