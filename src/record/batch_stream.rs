//! `r-engine run --batch-stream`: the jobs of `--batch` ([`super::run::batch_cli`]) as a stream. One process runs a caller's jobs
//! for as long as it gives them: each comes as one line of JSON on standard input and starts as soon as a worker is free, and its
//! result goes out as one line on standard output the moment it ends (no job waits for another, no result is kept). At the end
//! of the input the jobs taken finish and the process exits 0.
//!
//! - **A job:** `{"id", "args", "harness"?, "dependencies"?, "envOverrides"?, "maxThreads"?}`. `id`, `args`, `harness` and
//!   `dependencies` are a `--batch` job's. `envOverrides` gives the job its own values of the switches a run reads (a name to a
//!   text, or null for unset: [`crate::env_track`]), which no other job sees. `maxThreads` (1 when absent) is how many physics
//!   threads the job may use, taken from the process's `--threads` while other jobs leave them free (world/physics/parallel.rs).
//! - **A result:** `{"id", "code", "wallSeconds", "wallMs", "cpuMs", "traceSha256", "envReadsComplete", "envReads",
//!   "dependencies"?, "error"?, "summary"?}`. `id`, `code`, `wallSeconds`, `dependencies`, `error` and `summary` (its bytes) are
//!   a `--batch` result's; `summary` comes last. `cpuMs` is the CPU time of the job's thread (its physics helpers' not
//!   counted), `traceSha256` the SHA-256 of the summary without the members that name a file or time the host ([`trace_sha256`]),
//!   `envReads` the switches the job read and `envReadsComplete` whether that list holds every one ([`crate::env_track::Job::reads`]).
//!   A line that is no job gets a result of code 2 (its `id` when it has one).
//! - **Workers:** `--workers <n>` jobs at once and `--threads <n>` physics threads for all of them (both the logical CPU count,
//!   `--threads` as many as `--workers` when only that is given). A job that panics fails alone: its worker's thread, whose state
//!   was the job's, ends, and a new one takes the next job.
//! - **Kill switches:** `R_ENGINE_BATCH_STREAM=0` runs each job as a `--batch` of its own in a child process, its overrides set in
//!   the child's environment: the old path's results, with `envReads` empty and `envReadsComplete` false.
//!   `R_ENGINE_BYTECODE_CACHE=0` keeps the jobs from sharing their compiled Luau: each compiles its own, as a lone run does.
//! - **No host:** jobs that call a launcher (Context.HostCall) run one at a time in their order, which `--batch` does; the stream
//!   refuses them.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use serde_json::{Value as Json, value::RawValue};
use sha2::{Digest, Sha256};

use crate::launch::Host;
use crate::lua::modules;

/// One job of the stream
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    id: String,
    args: Vec<String>,
    #[serde(default)]
    dependencies: bool,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default, rename = "envOverrides")]
    env_overrides: BTreeMap<String, Option<String>>,
    #[serde(default, rename = "maxThreads")]
    max_threads: Option<usize>,
}

/// A result's line, but its summary (which [`line`] puts last, as its bytes)
#[derive(serde::Serialize)]
struct Line<'a> {
    id: Option<&'a str>,
    code: i32,
    #[serde(rename = "wallSeconds")]
    wall_seconds: f64,
    #[serde(rename = "wallMs")]
    wall_ms: f64,
    #[serde(rename = "cpuMs", skip_serializing_if = "Option::is_none")]
    cpu_ms: Option<f64>,
    #[serde(rename = "traceSha256", skip_serializing_if = "Option::is_none")]
    trace_sha256: Option<String>,
    #[serde(rename = "envReadsComplete")]
    env_reads_complete: bool,
    #[serde(rename = "envReads")]
    env_reads: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dependencies: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    qa: Option<Json>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// The summary members that name a file (`harness`: a scratch path) or time the host: a trace is the summary without them
pub const TRACE_EXCLUDED: [&str; 3] = ["harness", "physicsTiming", "physicsTimingBySide"];

/// SHA-256 (lower-case hex) of a summary's trace: its text, a JSON object as `--batch` writes it, without the members of
/// [`TRACE_EXCLUDED`], the others in their order (`{` + the members, each `"name":value` as written, joined by `,` + `}`).
/// `None` when the text is no JSON object.
pub fn trace_sha256(summary: &str) -> Option<String> {
    // (a summary's members are in name order, as serde_json writes a map: a map read back keeps that order)
    let members: BTreeMap<String, &RawValue> = serde_json::from_str(summary).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(b"{");
    let mut first = true;
    for (name, value) in &members {
        if TRACE_EXCLUDED.contains(&name.as_str()) {
            continue;
        }
        if !first {
            hasher.update(b",");
        }
        first = false;
        hasher.update(serde_json::to_string(name).ok()?.as_bytes());
        hasher.update(b":");
        hasher.update(value.get().as_bytes());
    }
    hasher.update(b"}");
    Some(format!("{:x}", hasher.finalize()))
}

/// A result's line: `fields`, then the summary's text when there is one
fn line(fields: &Line, summary: Option<&str>) -> String {
    let mut text = serde_json::to_string(fields).unwrap_or_else(|_| String::from("{}"));
    if let Some(summary) = summary {
        text.pop();
        text.push_str(",\"summary\":");
        text.push_str(summary);
        text.push('}');
    }
    text
}

/// The line of a job that failed before or without a run
fn failed(id: Option<&str>, code: i32, started: Instant, error: String) -> String {
    let wall = started.elapsed().as_secs_f64();
    line(&Line { id, code, wall_seconds: wall, wall_ms: wall * 1000.0, cpu_ms: None, trace_sha256: None, env_reads_complete: false, env_reads: Vec::new(), dependencies: None, qa: None, error: Some(error) }, None)
}

struct Queue {
    jobs: VecDeque<Job>,
    /// The input ended: no job comes after those queued
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
    out: Mutex<Box<dyn Write + Send>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes one result's line and flushes it. A caller that closed the output takes no more results: the process stops.
fn write_line(shared: &Shared, text: &str) {
    let mut out = lock(&shared.out);
    if out.write_all(text.as_bytes()).and_then(|()| out.write_all(b"\n")).and_then(|()| out.flush()).is_err() {
        eprintln!("r-engine run --batch-stream: the standard output is closed: stopping");
        std::process::exit(1);
    }
}

/// `r-engine run --batch-stream [--workers <n>] [--threads <n>] [--no-parent-watch]` (the module's doc)
pub fn cli(args: &[String], host: &Host) -> i32 {
    let value = |key: &str| args.iter().position(|arg| arg == key).and_then(|index| args.get(index + 1));
    let count = |key: &str| -> Result<Option<usize>, String> {
        value(key).map(|text| text.trim().parse::<usize>().ok().filter(|&n| n >= 1).ok_or_else(|| format!("{key}: a whole number, 1 or more, not {text}"))).transpose()
    };
    let (workers, threads) = match (count("--workers"), count("--threads")) {
        (Ok(workers), Ok(threads)) => {
            let cpus = std::thread::available_parallelism().map_or(1, |count| count.get());
            let workers = workers.unwrap_or(cpus);
            (workers, threads.unwrap_or(if value("--workers").is_some() { workers } else { cpus }))
        }
        (Err(error), _) | (_, Err(error)) => {
            eprintln!("{} run --batch-stream: {error}", host.name);
            return 2;
        }
    };
    if let Err(error) = crate::require_standalone_state(&host.repo) {
        eprintln!("{} run --batch-stream: {error}", host.name);
        return 1;
    }
    if crate::hostcall::configured() {
        eprintln!("{} run --batch-stream: jobs with a host (Context.HostCall) run one at a time in their order: --batch runs them", host.name);
        return 2;
    }
    if !args.iter().any(|arg| arg == "--no-parent-watch") {
        crate::watchdog::watch_parent("run --batch-stream");
    }
    let old_path = std::env::var_os("R_ENGINE_BATCH_STREAM").is_some_and(|value| value == "0");
    // (the jobs share compiled modules, parsed JSON and listings, as a batch's do: its files are frozen while it runs)
    struct StoreFlush(bool);
    impl Drop for StoreFlush {
        fn drop(&mut self) {
            if self.0 {
                modules::store::set_suppress_per_run_flush(false);
                modules::set_batch_frozen(false);
                modules::flush_module_store();
            }
        }
    }
    if !old_path {
        // (R_ENGINE_BYTECODE_CACHE=0: every job compiles its Luau, as a lone run does)
        if std::env::var_os("R_ENGINE_BYTECODE_CACHE").is_none_or(|value| value != "0") {
            modules::reuse_compiled_modules();
        }
        modules::set_batch_frozen(true);
        modules::store::set_suppress_per_run_flush(true);
    }
    let _store_flush = StoreFlush(!old_path);
    crate::world::physics::set_job_tokens(threads);
    serve(|| std::io::stdin().lock(), Box::new(std::io::stdout()), workers, host, old_path)
}

/// The stream of the jobs `input` gives, their lines written to `out` by `workers` workers (the module's doc); its exit code
fn serve<I: BufRead>(input: impl FnOnce() -> I + Send + 'static, out: Box<dyn Write + Send>, workers: usize, host: &Host, old_path: bool) -> i32 {
    // (every job's wall clock starts at the hour the stream did, unless R_INTERFACE_EPOCH or a frozen clock sets one: scheduler.rs pin_hour)
    let hour = crate::scheduler::wall_hour_millis();
    let shared = Arc::new(Shared { queue: Mutex::new(Queue { jobs: VecDeque::new(), closed: false }), ready: Condvar::new(), out: Mutex::new(out) });

    let reader = {
        let shared = shared.clone();
        std::thread::Builder::new().name("r-engine-stream-input".into()).spawn(move || read_jobs(&shared, input()))
    };
    let reader = match reader {
        Ok(reader) => reader,
        Err(error) => {
            eprintln!("{} run --batch-stream: cannot start the input's thread: {error}", host.name);
            return 1;
        }
    };

    // (a worker's thread says when it ends, and whether a job's panic ended it: a new thread then takes its place)
    struct Exit {
        index: usize,
        panicked: bool,
        exits: std::sync::mpsc::Sender<(usize, bool)>,
    }
    impl Drop for Exit {
        fn drop(&mut self) {
            let _ = self.exits.send((self.index, self.panicked || std::thread::panicking()));
        }
    }
    let (exits, exited) = std::sync::mpsc::channel::<(usize, bool)>();
    let spawn = |index: usize| -> std::io::Result<()> {
        let (shared, exits, repo, name) = (shared.clone(), exits.clone(), host.repo.clone(), host.name);
        std::thread::Builder::new()
            .name(format!("r-engine-batch-{index}"))
            .stack_size(64 << 20)
            .spawn(move || {
                let mut exit = Exit { index, panicked: true, exits };
                let host = Host { name, repo, ..Host::default() };
                let _hour = crate::scheduler::pin_hour(hour);
                exit.panicked = work(&shared, &host, old_path);
            })
            .map(drop)
    };
    let mut running = 0usize;
    for index in 0..workers {
        match spawn(index) {
            Ok(()) => running += 1,
            Err(error) => eprintln!("{} run --batch-stream: cannot start worker {index}: {error}", host.name),
        }
    }
    while running > 0 {
        let Ok((index, panicked)) = exited.recv() else { break };
        running -= 1;
        if panicked {
            match spawn(index) {
                Ok(()) => running += 1,
                Err(error) => eprintln!("{} run --batch-stream: cannot start a worker in place of worker {index}: {error}", host.name),
            }
        }
    }
    // (no worker is left: a job still queued says so, every job has its line)
    let left: Vec<Job> = lock(&shared.queue).jobs.drain(..).collect();
    for job in left {
        write_line(&shared, &failed(Some(&job.id), 1, Instant::now(), "not run: no worker was left to run it".into()));
    }
    if !lock(&shared.queue).closed {
        // (no worker could be started: the input is not read to its end)
        return 1;
    }
    let _ = reader.join();
    0
}

/// The input's jobs, one a line, queued as they come; a line that is no job is answered at once (code 2)
fn read_jobs(shared: &Shared, input: impl BufRead) {
    for text in input.lines() {
        let text = match text {
            Ok(text) => text,
            Err(error) => {
                eprintln!("r-engine run --batch-stream: the standard input: {error}");
                break;
            }
        };
        if text.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Job>(&text) {
            Ok(job) => {
                lock(&shared.queue).jobs.push_back(job);
                shared.ready.notify_one();
            }
            Err(error) => {
                let id = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|value| value.get("id")?.as_str().map(str::to_owned));
                write_line(shared, &failed(id.as_deref(), 2, Instant::now(), format!("a line that is no job: {error}")));
            }
        }
    }
    lock(&shared.queue).closed = true;
    shared.ready.notify_all();
}

/// A worker: takes jobs until the input ended and none is left (false), or until a job panicked (true: its thread ends)
fn work(shared: &Shared, host: &Host, old_path: bool) -> bool {
    loop {
        let job = {
            let mut queue = lock(&shared.queue);
            loop {
                if let Some(job) = queue.jobs.pop_front() {
                    break job;
                }
                if queue.closed {
                    return false;
                }
                queue = shared.ready.wait(queue).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let (text, panicked) = if old_path { (run_as_batch(&job), false) } else { run_job(job, host) };
        write_line(shared, &text);
        if panicked {
            return true;
        }
    }
}

/// A job run here: its line, and whether it panicked
fn run_job(mut job: Job, host: &Host) -> (String, bool) {
    let started = Instant::now();
    let cpu_started = crate::watchdog::thread_cpu_seconds();
    let env = match crate::env_track::Job::new(job.env_overrides.iter().map(|(name, value)| (name.as_str(), value.as_deref()))) {
        Ok(env) => env,
        Err(error) => return (failed(Some(&job.id), 2, started, error), false),
    };
    let harness = job.harness.take();
    let outcome = {
        let _env = crate::env_track::enter(Some(env.clone()));
        let _threads = crate::world::physics::enter_job(job.max_threads.unwrap_or(1));
        catch_unwind(AssertUnwindSafe(|| {
            #[cfg(test)]
            if job.id.starts_with("test-panic") {
                panic!("a test's panic");
            }
            super::run::batch_job(&job.args, harness, job.dependencies, host, started)
        }))
    };
    let reads = env.reads();
    let wall = started.elapsed().as_secs_f64();
    let cpu_ms = cpu_started.zip(crate::watchdog::thread_cpu_seconds()).map(|(before, after)| (after - before) * 1000.0);
    let panicked = outcome.is_err();
    let outcome = outcome.unwrap_or_else(|panic| {
        let message = panic.downcast_ref::<&str>().map(|text| text.to_string()).or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic".into());
        Err(format!("the job panicked (a bug): {message}"))
    });
    let mut fields = Line { id: Some(&job.id), code: 1, wall_seconds: wall, wall_ms: wall * 1000.0, cpu_ms, trace_sha256: None, env_reads_complete: reads.complete, env_reads: reads.names, dependencies: None, qa: None, error: None };
    let text = match outcome {
        Ok((done, dependencies)) => {
            eprintln!("{}", done.line);
            fields.qa = done.summary.get("qa").map(crate::qa::compact);
            match serde_json::to_string(&done.summary) {
                Ok(summary) => {
                    fields.code = done.code;
                    fields.trace_sha256 = trace_sha256(&summary);
                    fields.dependencies = dependencies;
                    line(&fields, Some(&summary))
                }
                Err(error) => {
                    fields.error = Some(format!("the summary cannot be written: {error}"));
                    line(&fields, None)
                }
            }
        }
        Err(error) => {
            eprintln!("{} run ({}): {error}", host.name, job.id);
            fields.error = Some(error);
            line(&fields, None)
        }
    };
    (text, panicked)
}

/// `R_ENGINE_BATCH_STREAM=0`: a job run as a `--batch` of its own, in a child process whose environment holds its overrides
fn run_as_batch(job: &Job) -> String {
    #[derive(serde::Deserialize)]
    struct Batch {
        results: Vec<BatchResult>,
    }
    #[derive(serde::Deserialize)]
    struct BatchResult {
        code: i32,
        #[serde(rename = "wallSeconds")]
        wall_seconds: Option<f64>,
        summary: Option<Box<RawValue>>,
        qa: Option<Json>,
        error: Option<String>,
        dependencies: Option<Vec<String>>,
    }
    let started = Instant::now();
    // (the overrides a job here may have, as a job of the stream may: the same refusals)
    if let Err(error) = crate::env_track::Job::new(job.env_overrides.iter().map(|(name, value)| (name.as_str(), value.as_deref()))) {
        return failed(Some(&job.id), 2, started, error);
    }
    let ran = (|| -> Result<BatchResult, String> {
        let exe = std::env::current_exe().map_err(|error| format!("r-engine's own path: {error}"))?;
        let mut command = std::process::Command::new(exe);
        command.args(["run", "--batch", "-"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::inherit());
        for (name, value) in &job.env_overrides {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        // (the old path's physics threads: one, unless the job asked for more)
        command.env("RAYON_NUM_THREADS", job.max_threads.unwrap_or(1).to_string());
        let spec = serde_json::json!({ "workers": 1, "jobs": [{ "id": job.id, "args": job.args, "harness": job.harness, "dependencies": job.dependencies }] });
        let mut child = command.spawn().map_err(|error| format!("cannot start r-engine run --batch: {error}"))?;
        let written = child.stdin.take().map(|mut input| input.write_all(spec.to_string().as_bytes()));
        let output = child.wait_with_output().map_err(|error| format!("r-engine run --batch: {error}"))?;
        if let Some(Err(error)) = written {
            return Err(format!("r-engine run --batch: its input: {error}"));
        }
        if !output.status.success() {
            return Err(format!("r-engine run --batch exited with {}", output.status));
        }
        let text = String::from_utf8(output.stdout).map_err(|_| "r-engine run --batch wrote no text".to_string())?;
        let last = text.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("");
        let batch: Batch = serde_json::from_str(last).map_err(|error| format!("r-engine run --batch's result: {error}"))?;
        batch.results.into_iter().next().ok_or_else(|| "r-engine run --batch gave no result".to_string())
    })();
    let wall = started.elapsed().as_secs_f64();
    match ran {
        Ok(result) => {
            let summary = result.summary.as_deref().map(RawValue::get);
            let fields = Line {
                id: Some(&job.id),
                code: result.code,
                wall_seconds: result.wall_seconds.unwrap_or(wall),
                wall_ms: wall * 1000.0,
                cpu_ms: None,
                trace_sha256: summary.and_then(trace_sha256),
                env_reads_complete: false,
                env_reads: Vec::new(),
                dependencies: result.dependencies,
                qa: result.qa,
                error: result.error,
            };
            line(&fields, summary)
        }
        Err(error) => failed(Some(&job.id), 1, started, error),
    }
}

#[cfg(test)]
#[path = "batch_stream_tests.rs"]
mod tests;
