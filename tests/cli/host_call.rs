//! `Context.HostCall` (src/hostcall.rs) through the built `r-engine`: a test host listens on an ephemeral port of 127.0.0.1, r-engine is
//! started with R_ENGINE_HOST_CALL and R_ENGINE_HOST_TOKEN, and the harness's calls reach it. A run reads the same for the same replies
//! however slowly they come; a refused, closed or garbled connection raises in the harness and the run goes on, the session gone;
//! nothing runs the harness twice while it talks to a host; an address that is not a numeric loopback one fails the run at its
//! start; the token reaches the host alone; game code cannot redirect a harness's Context.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("r-engine-hostcall-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(root.join("empty")).unwrap();
    root
}

fn harness(root: &Path, source: &str) -> String {
    let file = root.join("Guard.luau");
    std::fs::write(&file, source).unwrap();
    file.to_string_lossy().into_owned()
}

/// A token no other test uses, so a leak is found by searching for it
fn token() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!("hostcall-token-{}-{nanos}", std::process::id())
}

fn r_engine_command(words: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_r-engine"));
    command.args(words);
    for name in ["R_ENGINE_SCRIPT_TIMEOUT", "R_ENGINE_MAX_WALL_SECONDS", "R_ENGINE_MAX_SCRIPT_TIMEOUTS", "R_ENGINE_PARENT_WATCH", "R_ENGINE_HOST_CALL", "R_ENGINE_HOST_TOKEN", "R_ENGINE_TIMING_CHECK"] {
        command.env_remove(name);
    }
    command
}

fn r_engine(root: &Path, harness: &str, extra: &[&str]) -> Command {
    let mut command = r_engine_command(&["run", "--harness", harness, "--roots", &root.join("empty").to_string_lossy()]);
    command.args(extra);
    command
}

/// `command`'s output once it ends; a run that has not ended within `limit` is killed and fails the test (a hang is a failure,
/// not a test that never ends)
fn output_within(command: &mut Command, limit: Duration) -> Output {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let read_out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = out.read_to_end(&mut bytes);
        bytes
    });
    let read_err = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = err.read_to_end(&mut bytes);
        bytes
    });
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Output { status, stdout: read_out.join().unwrap(), stderr: read_err.join().unwrap() };
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the run did not end within {limit:?}: {}", String::from_utf8_lossy(&read_err.join().unwrap_or_default()));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

const LIMIT: Duration = Duration::from_secs(120);

/// What the host does with a request
enum Answer {
    /// Its frame, after a delay
    Reply(Vec<u8>, Duration),
    /// These bytes as they are, then the connection closes
    Raw(Vec<u8>),
    /// These bytes as they are, then nothing: it holds the connection until r-engine closes it
    RawThenHold(Vec<u8>),
    /// Nothing: it holds the connection until r-engine closes it
    Hold,
}

/// The longest request the test host takes: none of these tests sends a longer one, and a length past it is not allocated
const MAX_REQUEST: usize = 1 << 20;

/// A test host on an ephemeral port of 127.0.0.1, its frames as the wire has them (a 4-byte little-endian length, then the
/// bytes): each connection on a thread of its own, its first frame the token (a frame of another length is refused before
/// anything is allocated for it, and so is a request past [`MAX_REQUEST`]). Dropping it stops the accepting and joins every
/// thread (a connection's reads and writes give up after 60 s, so none holds the join).
struct Host {
    address: String,
    token: String,
    connections: Arc<AtomicUsize>,
    strangers: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
    stop: Arc<AtomicBool>,
    accepting: Option<JoinHandle<()>>,
    serving: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Host {
    fn start(answer: impl Fn(&[u8]) -> Answer + Send + Sync + 'static) -> Host {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let token = token();
        let (connections, strangers, requests) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
        let (stop, serving) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())));
        let answer = Arc::new(answer);
        let (expected, counted, refused, logged, stopped, threads) = (token.clone().into_bytes(), connections.clone(), strangers.clone(), requests.clone(), stop.clone(), serving.clone());
        let accepting = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(mut stream) = stream else { return };
                counted.fetch_add(1, Ordering::SeqCst);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
                let (expected, logged, refused, answer) = (expected.clone(), logged.clone(), refused.clone(), answer.clone());
                threads.lock().unwrap().push(std::thread::spawn(move || {
                    if read_frame(&mut stream, expected.len()).as_deref() != Some(expected.as_slice()) {
                        refused.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    while let Some(request) = read_frame(&mut stream, MAX_REQUEST) {
                        logged.lock().unwrap().push(request.clone());
                        match answer(&request) {
                            Answer::Reply(reply, delay) => {
                                std::thread::sleep(delay);
                                let frame = [(reply.len() as u32).to_le_bytes().as_slice(), &reply].concat();
                                if stream.write_all(&frame).is_err() {
                                    return;
                                }
                            }
                            Answer::Raw(bytes) => {
                                let _ = stream.write_all(&bytes);
                                return;
                            }
                            Answer::RawThenHold(bytes) => {
                                let _ = stream.write_all(&bytes);
                                let _ = stream.read(&mut [0u8; 1]);
                                return;
                            }
                            Answer::Hold => {
                                let _ = stream.read(&mut [0u8; 1]);
                                return;
                            }
                        }
                    }
                }));
            }
        });
        Host { address, token, connections, strangers, requests, stop, accepting: Some(accepting), serving }
    }

    /// Answers each request with "reply to <request>", after `delay`
    fn replying(delay: Duration) -> Host {
        Host::start(move |request| Answer::Reply([b"reply to ", request].concat(), delay))
    }

    fn command(&self, command: &mut Command) {
        command.env("R_ENGINE_HOST_CALL", &self.address).env("R_ENGINE_HOST_TOKEN", &self.token);
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().map(|request| String::from_utf8_lossy(request).into_owned()).collect()
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.address);
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
        for thread in std::mem::take(&mut *self.serving.lock().unwrap()) {
            let _ = thread.join();
        }
    }
}

/// A frame of at most `limit` bytes, its length checked before anything is allocated for it
fn read_frame(stream: &mut TcpStream, limit: usize) -> Option<Vec<u8>> {
    let mut length = [0u8; 4];
    stream.read_exact(&mut length).ok()?;
    let length = u32::from_le_bytes(length) as usize;
    if length > limit {
        return None;
    }
    let mut bytes = vec![0u8; length];
    stream.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn messages(summary: &serde_json::Value) -> Vec<String> {
    summary["output"].as_array().unwrap().iter().map(|entry| entry["message"].as_str().unwrap().to_string()).collect()
}

fn summary_of(done: &Output) -> serde_json::Value {
    serde_json::from_slice(&done.stdout).unwrap_or_else(|_| panic!("no summary on stdout: {}", String::from_utf8_lossy(&done.stderr)))
}

/// The harness's calls reach the host, the token first; its replies' bytes come back; a call that is not given a string raises;
/// the token is nowhere in what the run prints. Without the variables there is no Context.HostCall.
#[test]
fn a_harness_calls_its_host_and_gets_the_reply() {
    let root = scratch("calls");
    let host = Host::start(|request| match request {
        b"binary" => Answer::Reply(vec![0, 1, 2, 255], Duration::ZERO),
        _ => Answer::Reply([b"reply to ", request].concat(), Duration::ZERO),
    });
    let calls = harness(
        &root,
        r#"return function(Context)
	print('job', Context.HostCall('{"type":"hello"}'))
	local Bytes = Context.HostCall('binary')
	print('binary', #Bytes, string.byte(Bytes, 1, -1))
	task.wait(0.1)
	print('typed', pcall(Context.HostCall, 5))
	print('empty', Context.HostCall('') == 'reply to ')
	Context.HostCall('done')
end"#,
    );
    let mut command = r_engine(&root, &calls, &["--seconds", "0.3"]);
    host.command(&mut command);
    let done = output_within(&mut command, LIMIT);
    let (stdout, stderr) = (String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    assert_eq!(done.status.code(), Some(0), "{stderr}");
    let lines = messages(&summary_of(&done));
    assert_eq!(lines[0], r#"job reply to {"type":"hello"}"#);
    assert_eq!(lines[1], "binary 4 0 1 2 255");
    assert_eq!(lines[2], "typed false Context.HostCall: a string expected, got number");
    assert_eq!(lines[3], "empty true");
    assert_eq!(host.requests(), [r#"{"type":"hello"}"#, "binary", "", "done"]);
    assert_eq!((host.connections(), host.strangers.load(Ordering::SeqCst)), (1, 0), "one connection, its first frame the token");
    assert!(!stdout.contains(&host.token) && !stderr.contains(&host.token), "the token is not printed");
    // (no variables: no HostCall)
    let plain = harness(&root, "return function(Context) print(type(Context.HostCall)) end");
    let done = output_within(&mut r_engine(&root, &plain, &["--seconds", "0.05"]), LIMIT);
    assert_eq!(messages(&summary_of(&done)), ["nil"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// A run reads the same for the same replies however slowly they come: no frame steps, no thread resumes and the virtual clock
/// stands while a call waits, and the wait is no script work (a 0.02 s script timeout, whose host-time backstop is 0.12 s,
/// never fires on 0.15 s waits). The same harness against a host that answers at once and one that takes 0.15 s a reply: `r-engine
/// run`'s stdout and a recording's files are byte for byte the same, LogService's timestamps (read by the harness) included.
#[test]
fn a_slow_host_gives_the_same_run_byte_for_byte() {
    let root = scratch("slow");
    let calls = harness(
        &root,
        "return function(Context)
	local Frames = 0
	game:GetService('RunService').Heartbeat:Connect(function()
		Frames += 1
		if Frames % 4 == 0 then
			print('frame', Frames, time(), os.clock(), Context.HostCall('frame ' .. Frames))
		end
	end)
	local Part = Instance.new('Part')
	Part.Anchored = true
	Part.Parent = workspace
	for I = 1, 3 do
		Part.Position = Vector3.new(I, 0, 0)
		print('call', I, Context.HostCall('call ' .. I), time(), os.clock(), Frames)
		task.wait(0.05)
	end
	task.wait(0.3)
	local History = game:GetService('LogService'):GetLogHistory()
	print('logged', #History, string.format('%.6f', History[#History].timestamp - History[1].timestamp))
end",
    );
    let flags = ["--seconds", "0.5", "--script-timeout", "0.02", "--max-script-timeouts", "1"];
    let mut runs = Vec::new();
    let mut recordings = Vec::new();
    let delay = Duration::from_millis(150);
    for delay in [Duration::ZERO, delay] {
        let host = Host::replying(delay);
        let mut command = r_engine(&root, &calls, &flags);
        host.command(&mut command);
        let started = Instant::now();
        let done = output_within(&mut command, LIMIT);
        assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
        let asked = host.requests().len();
        assert_eq!(asked, 10, "{:?}", host.requests());
        if !delay.is_zero() {
            assert!(started.elapsed() >= delay * asked as u32, "the run waited for each reply");
        }
        let summary = summary_of(&done);
        assert_eq!(summary["script_timeouts"].as_u64().unwrap_or(0), 0, "no script timeout: {summary}");
        runs.push(done.stdout);
        // (a recording, into the same folder each time: its summary names the folder)
        let out = root.join("out");
        let host = Host::replying(delay);
        let mut record = r_engine_command(&["record", "--harness", &calls_path(&root), "--roots", &root.join("empty").to_string_lossy(), "--out", &out.to_string_lossy()]);
        record.args(flags);
        host.command(&mut record);
        let recorded = output_within(&mut record, LIMIT);
        assert_eq!(recorded.status.code(), Some(0), "{}", String::from_utf8_lossy(&recorded.stderr));
        let files: Vec<Vec<u8>> = ["summary.json", "playback.json", "events.json"].iter().map(|name| std::fs::read(out.join(name)).unwrap()).collect();
        recordings.push(files);
    }
    assert!(String::from_utf8_lossy(&runs[0]).contains("logged "), "the harness read LogService's history");
    assert_eq!(String::from_utf8_lossy(&runs[0]), String::from_utf8_lossy(&runs[1]), "r-engine run's stdout, fast host then slow");
    for (index, name) in ["summary.json", "playback.json", "events.json"].iter().enumerate() {
        assert!(recordings[0][index] == recordings[1][index], "{name}: fast host then slow");
    }
    let _ = std::fs::remove_dir_all(&root);
}

fn calls_path(root: &Path) -> String {
    root.join("Guard.luau").to_string_lossy().into_owned()
}

/// What goes wrong raises in the harness, named, and the run goes on. A request over the limit sends nothing (no connection is
/// made for it, and one made already stays). A failure of the connection (a host that closes it before its reply, in its length
/// or in its bytes, a reply whose length is over the limit, raised at once though the host holds the connection open) ends the
/// session: a later call raises that it is gone, and nothing dials again. A refused connection raises too.
#[test]
fn a_failing_host_raises_in_the_harness_and_the_run_goes_on() {
    let root = scratch("failing");
    let answers = |request: &[u8]| match request {
        b"closes" => Answer::Raw(Vec::new()),
        b"half" => Answer::Raw(vec![0, 0]),
        b"short" => Answer::Raw(vec![10, 0, 0, 0, 1, 2, 3]),
        b"huge" => Answer::RawThenHold(((64u32 << 20) + 1).to_le_bytes().to_vec()),
        _ => Answer::Reply(b"fine!".to_vec(), Duration::ZERO),
    };
    let over = "Context.HostCall: the request is 67108865 bytes (64.0 MiB), over the limit of 67108864 bytes (64.0 MiB); nothing was sent";
    let tries = harness(
        &root,
        "return function(Context)
	local function Try(Request)
		local Ok, Result = pcall(Context.HostCall, Request)
		print(if Ok then 'ok' else 'failed', Result)
	end
	local Huge = string.rep('x', 64 * 1024 * 1024 + 1)
	Try(Huge)
	Try('fine')
	Try(Huge)
	Try('fine')
	Try(Context.Fails)
	task.wait(0.05)
	Try('fine')
end",
    );
    for (fails, says) in [
        ("closes", "Context.HostCall: the host closed the connection before it replied"),
        ("half", "Context.HostCall: the host closed the connection after 2 of the 4 bytes of the reply's length"),
        ("short", "Context.HostCall: the host closed the connection after 3 of the reply's 10 bytes"),
        ("huge", "Context.HostCall: the host's reply is 67108865 bytes (64.0 MiB), over the limit of 67108864 bytes (64.0 MiB); none of it was read"),
    ] {
        let host = Host::start(answers);
        let context = format!(r#"{{"Fails":"{fails}"}}"#);
        let mut command = r_engine(&root, &tries, &["--seconds", "0.2", "--script-timeout", "0", "--context", &context]);
        host.command(&mut command);
        let started = Instant::now();
        let done = output_within(&mut command, LIMIT);
        let (stdout, stderr) = (String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
        assert_eq!(done.status.code(), Some(0), "{fails}: {stderr}");
        assert!(started.elapsed() < Duration::from_secs(60));
        let lines = messages(&summary_of(&done));
        let gone = format!("failed Context.HostCall: the connection to the host is gone ({}); r-engine does not dial again in this run: a new run starts a new session", &says["Context.HostCall: ".len()..]);
        // (a call pcall makes itself has no line of the harness's to name)
        assert_eq!(lines, [format!("failed {over}"), "ok fine!".into(), format!("failed {over}"), "ok fine!".into(), format!("failed {says}"), gone], "{fails}");
        assert_eq!(host.requests(), ["fine", "fine", fails], "{fails}: the requests over the limit were not sent, nothing after the failure");
        assert_eq!(host.connections(), 1, "{fails}: one connection, never dialled again");
        assert!(!stdout.contains(&host.token) && !stderr.contains(&host.token));
    }
    // a port nobody listens on: the call raises, the run ends as it would
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    drop(listener);
    let refused = harness(&root, "return function(Context) print(pcall(Context.HostCall, 'x')) print(pcall(Context.HostCall, 'y')) end");
    let done = output_within(r_engine(&root, &refused, &["--seconds", "0.05"]).env("R_ENGINE_HOST_CALL", &address).env("R_ENGINE_HOST_TOKEN", "t"), LIMIT);
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let lines = messages(&summary_of(&done));
    assert!(lines[0].starts_with(&format!("false Context.HostCall: cannot connect to the host at {address} (R_ENGINE_HOST_CALL): ")), "{}", lines[0]);
    assert!(lines[1].starts_with("false Context.HostCall: the connection to the host is gone (cannot connect to the host at "), "{}", lines[1]);
    let _ = std::fs::remove_dir_all(&root);
}

/// A host that takes a request and never answers holds the call until the run's wall-clock cap: a run's ends the process with
/// 124. A batch's job ends at its own cap with 124 (the call raises the cap's message) and the session with it: the jobs before it
/// were answered, the one after it is told the session is gone. A batch job given no `--max-wall-seconds` has the cap a run has
/// (here R_ENGINE_MAX_WALL_SECONDS), so a silent host never holds a batch for good.
#[test]
fn a_silent_host_is_bounded_by_the_runs_wall_clock_cap() {
    let root = scratch("silent");
    let silent_or_reply = |request: &[u8]| if request == b"silent" { Answer::Hold } else { Answer::Reply([b"reply to ", request].concat(), Duration::ZERO) };
    let host = Host::start(silent_or_reply);
    let silent = harness(&root, "return function(Context) print('asked') Context.HostCall('silent') print('never') end");
    let mut command = r_engine(&root, &silent, &["--seconds", "1", "--max-wall-seconds", "2"]);
    host.command(&mut command);
    let started = Instant::now();
    let done = output_within(&mut command, LIMIT);
    let stderr = String::from_utf8_lossy(&done.stderr);
    assert_eq!(done.status.code(), Some(124), "{stderr}");
    // (the call ends at the deadline the cap's thread ends the process at, and whichever is first ends the run there: the thread
    // with its message, or the run itself once the call raised the cap's error, with its summary's failure; on a loaded host the
    // run was first, 1.97 s into its own clock)
    let failure = serde_json::from_slice::<serde_json::Value>(&done.stdout).ok().and_then(|summary| summary["failure"].as_str().map(str::to_owned));
    let run_ended_it = failure.as_deref().is_some_and(|failure| failure.ends_with(": reached wall-clock cap (2.0 s)"));
    assert!(stderr.contains("wall-clock cap reached after 2 s") || run_ended_it, "{stderr}\n{failure:?}");
    assert!(started.elapsed() >= Duration::from_secs(2), "the call held the run until its cap: {:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_secs(30));
    // a batch: the jobs one at a time, in their order; the silent one ends at its cap, and the session with it
    let empty = root.join("empty").to_string_lossy().into_owned();
    std::fs::write(root.join("Ask.luau"), "return function(Context) print(Context.HostCall(Context.Ask)) end").unwrap();
    let ask = root.join("Ask.luau").to_string_lossy().into_owned();
    let job = |id: &str, ask_for: &str, cap: Option<&str>| {
        let mut args = vec!["--harness".to_string(), ask.clone(), "--roots".into(), empty.clone(), "--seconds".into(), "0.1".into(), "--context".into(), serde_json::json!({ "Ask": ask_for }).to_string()];
        if let Some(cap) = cap {
            args.extend(["--max-wall-seconds".to_string(), cap.to_string()]);
        }
        serde_json::json!({ "id": id, "args": args })
    };
    let batch = |name: &str, jobs: serde_json::Value, extra_env: Option<(&str, &str)>| {
        let file = root.join(format!("jobs-{name}.json"));
        std::fs::write(&file, serde_json::json!({ "workers": 3, "jobs": jobs }).to_string()).unwrap();
        let host = Host::start(silent_or_reply);
        let mut command = r_engine_command(&["run", "--batch", &file.to_string_lossy()]);
        host.command(&mut command);
        if let Some((name, value)) = extra_env {
            command.env(name, value);
        }
        let started = Instant::now();
        let done = output_within(&mut command, LIMIT);
        assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
        assert!(!String::from_utf8_lossy(&done.stdout).contains(&host.token));
        let results: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
        (results, started.elapsed())
    };
    let (results, _) = batch("ordered", serde_json::json!([job("a", "first", Some("60")), job("silent", "silent", Some("1")), job("b", "second", Some("60"))]), None);
    let result = |results: &serde_json::Value, id: &str| results["results"].as_array().unwrap().iter().find(|result| result["id"] == id).unwrap().clone();
    assert_eq!(messages(&result(&results, "a")["summary"]), ["reply to first"]);
    let capped = result(&results, "silent");
    assert_eq!(capped["code"], 124, "{capped}");
    assert!(capped["summary"].to_string().contains("Context.HostCall: the run reached its wall-clock cap (--max-wall-seconds) while it waited for the host"), "{capped}");
    let after = result(&results, "b");
    assert_eq!(after["code"], 1, "{after}");
    assert!(after["summary"]["failure"].as_str().unwrap().contains("Context.HostCall: the connection to the host is gone (the run reached its wall-clock cap"), "{after}");
    // no --max-wall-seconds: R_ENGINE_MAX_WALL_SECONDS caps the job
    let (results, took) = batch("default-cap", serde_json::json!([job("silent", "silent", None)]), Some(("R_ENGINE_MAX_WALL_SECONDS", "2")));
    let capped = result(&results, "silent");
    assert_eq!(capped["code"], 124, "{capped}");
    assert!(took < Duration::from_secs(30), "{took:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// With a host, a batch runs its jobs one at a time in their order, so the host's conversation is the same in every run, job by
/// job: a host that hands out work items in the order it is asked gives each job its own, though the first job works a while
/// before it asks and the batch asks for four workers
#[test]
fn a_batch_with_a_host_runs_its_jobs_one_at_a_time_in_their_order() {
    let root = scratch("order");
    let handed = Arc::new(AtomicUsize::new(0));
    let next = handed.clone();
    let host = Host::start(move |_| Answer::Reply(format!("item {}", next.fetch_add(1, Ordering::SeqCst) + 1).into_bytes(), Duration::ZERO));
    let empty = root.join("empty").to_string_lossy().into_owned();
    std::fs::write(root.join("Work.luau"), "return function(Context) local X = 0 for I = 1, Context.Work do X += I end print(Context.HostCall('next')) end").unwrap();
    let work = root.join("Work.luau").to_string_lossy().into_owned();
    let jobs: Vec<serde_json::Value> = [("a", 30_000_000), ("b", 0), ("c", 0), ("d", 0)]
        .iter()
        .map(|(id, work_for)| serde_json::json!({ "id": id, "args": ["--harness", work, "--roots", empty, "--seconds", "0.05", "--script-timeout", "0", "--context", serde_json::json!({ "Work": work_for }).to_string()] }))
        .collect();
    std::fs::write(root.join("jobs.json"), serde_json::json!({ "workers": 4, "jobs": jobs }).to_string()).unwrap();
    let mut command = r_engine_command(&["run", "--batch", &root.join("jobs.json").to_string_lossy()]);
    host.command(&mut command);
    let done = output_within(&mut command, LIMIT);
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let results: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
    let got: Vec<(String, Vec<String>)> = results["results"].as_array().unwrap().iter().map(|result| (result["id"].as_str().unwrap().to_string(), messages(&result["summary"]))).collect();
    let expected: Vec<(String, Vec<String>)> = ["a", "b", "c", "d"].iter().enumerate().map(|(index, id)| (id.to_string(), vec![format!("item {}", index + 1)])).collect();
    assert_eq!(got, expected);
    assert_eq!(host.connections(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// Only a numeric loopback address and a port, written plainly, with a token: anything else fails the run at its start, exit 2,
/// naming the variable and never quoting its value (a token set there by mistake is not printed)
#[test]
fn a_host_address_that_is_not_numeric_loopback_fails_the_run_at_its_start() {
    let root = scratch("address");
    let plain = harness(&root, "return function() print('ran') end");
    let secret = token();
    for (address, says) in [
        ("localhost:5000", "is not a numeric loopback address"),
        ("0.0.0.0:5000", "is not a loopback address"),
        ("192.168.1.10:5000", "is not a loopback address"),
        ("[::ffff:127.0.0.1]:5000", "write the IPv4 address itself"),
        ("127.0.0.1", "is not a numeric loopback address"),
        ("127.0.0.1:0", "has port 0"),
        ("127.0.0.1:05000", "write 127.0.0.1:5000"),
        (secret.as_str(), "is not a numeric loopback address"),
    ] {
        let done = output_within(r_engine(&root, &plain, &["--seconds", "0.05"]).env("R_ENGINE_HOST_CALL", address).env("R_ENGINE_HOST_TOKEN", &secret), LIMIT);
        let stderr = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.code(), Some(2), "{address}: {stderr}");
        assert!(stderr.starts_with("r-engine run: R_ENGINE_HOST_CALL ") && stderr.contains(says), "{address}: {stderr}");
        assert!(!stderr.contains(address) && !stderr.contains(&secret) && done.stdout.is_empty(), "{address}: {stderr}");
    }
    let done = output_within(r_engine(&root, &plain, &["--seconds", "0.05"]).env("R_ENGINE_HOST_CALL", "127.0.0.1:5000"), LIMIT);
    assert_eq!(done.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&done.stderr).contains("R_ENGINE_HOST_CALL is set without R_ENGINE_HOST_TOKEN"));
    let done = output_within(r_engine_command(&["record", "--harness", &plain, "--out", &root.join("out").to_string_lossy()]).env("R_ENGINE_HOST_TOKEN", &secret), LIMIT);
    assert_eq!(done.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&done.stderr).starts_with("r-engine record: R_ENGINE_HOST_TOKEN is set without R_ENGINE_HOST_CALL"));
    let _ = std::fs::remove_dir_all(&root);
}

/// Not a test of its own: the neutral child [`the_token_reaches_no_process_r_engine_starts`] has a Lune script start (this test binary,
/// which leaves its environment as it found it), printing the variables it was given
#[test]
fn env_probe_child() {
    let Ok(mark) = std::env::var("R_ENGINE_HOSTCALL_TEST_MARK") else { return };
    let get = |name: &str| std::env::var(name).unwrap_or_else(|_| "nil".into());
    println!("child:{},{},{mark}", get("R_ENGINE_HOST_CALL"), get("R_ENGINE_HOST_TOKEN"));
}

/// The variables never reach a process r-engine starts: r-engine takes them out of its environment as it starts, so a Lune script's
/// process.env lacks them and so does a neutral child it starts (an ordinary variable reaches both). A profile's CPU pass, which
/// runs the command again, is skipped, so the host is asked once, and the profile says why its CPU figures are the run's.
#[test]
fn the_token_reaches_no_process_r_engine_starts() {
    let root = scratch("children");
    let secret = token();
    std::fs::write(
        root.join("Parent.luau"),
        "local process = require('@lune/process')
local E = process.env
print('self:' .. tostring(E.R_ENGINE_HOST_CALL) .. ',' .. tostring(E.R_ENGINE_HOST_TOKEN) .. ',' .. tostring(E.R_ENGINE_HOSTCALL_TEST_MARK))
local Child = process.exec(process.args[1], { '--exact', 'host_call::env_probe_child', '--nocapture', '--test-threads', '1' })
print(Child.stdout)",
    )
    .unwrap();
    let child = std::env::current_exe().unwrap();
    let done = output_within(
        r_engine_command(&["lune", &root.join("Parent.luau").to_string_lossy(), "--", &child.to_string_lossy()])
            .env("R_ENGINE_HOST_CALL", "127.0.0.1:5000")
            .env("R_ENGINE_HOST_TOKEN", &secret)
            .env("R_ENGINE_HOSTCALL_TEST_MARK", "inherited"),
        LIMIT,
    );
    let stdout = String::from_utf8_lossy(&done.stdout);
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    assert!(stdout.contains("self:nil,nil,inherited") && stdout.contains("child:nil,nil,inherited"), "{stdout}");
    assert!(!stdout.contains(&secret));
    // a profile that would run the command again in a child: no second run, no second conversation
    let host = Host::replying(Duration::ZERO);
    let once = harness(&root, "return function(Context) print(Context.HostCall('once')) end");
    let mut command = r_engine(&root, &once, &["--seconds", "0.1", "--profile", "cpu,time", "--profile-out", &root.join("p").to_string_lossy()]);
    host.command(&mut command);
    let done = output_within(&mut command, LIMIT);
    let stderr = String::from_utf8_lossy(&done.stderr);
    assert_eq!(done.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("the cpu pass: skipped: the run talks to its host (R_ENGINE_HOST_CALL), and a pass would run it again"), "{stderr}");
    assert!(!root.join("p").join("cpu-pass").exists());
    assert_eq!(host.requests(), ["once"]);
    let profile = std::fs::read_to_string(root.join("p").join("profile.json")).unwrap();
    assert!(profile.contains("no cpu pass of its own: skipped: the run talks to its host"), "the profile says why its CPU figures are the run's");
    let profiled = std::fs::read_dir(root.join("p")).unwrap().flatten().filter(|entry| entry.path().is_file()).any(|entry| String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap_or_default()).contains(&host.token));
    assert!(!profiled, "the token is in no profile file");
    let _ = std::fs::remove_dir_all(&root);
}

/// A recording's timing check records the run again in probes, each of which would talk to the host as the recording did: with a
/// host it is skipped (`--timing-check` and R_ENGINE_TIMING_CHECK=1 alike), the summary and the status line say so, and the host is asked
/// once
#[test]
fn a_recording_with_a_host_skips_its_timing_check() {
    let root = scratch("timing");
    let ping = harness(&root, "return function(Context) print(Context.HostCall('ping')) end");
    for by_variable in [false, true] {
        let host = Host::replying(Duration::ZERO);
        let out = root.join(format!("out-{by_variable}"));
        let mut command = r_engine_command(&["record", "--harness", &ping, "--roots", &root.join("empty").to_string_lossy(), "--out", &out.to_string_lossy(), "--seconds", "0.2"]);
        if by_variable {
            command.env("R_ENGINE_TIMING_CHECK", "1");
        } else {
            command.arg("--timing-check");
        }
        host.command(&mut command);
        let done = output_within(&mut command, LIMIT);
        let stderr = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.code(), Some(0), "{stderr}");
        assert_eq!(host.requests(), ["ping"], "the host is asked once");
        assert!(stderr.contains("timing check skipped: the recording talks to its host (R_ENGINE_HOST_CALL)"), "{stderr}");
        let summary: serde_json::Value = serde_json::from_slice(&std::fs::read(out.join("summary.json")).unwrap()).unwrap();
        assert!(summary["timing"]["skipped"].as_str().unwrap().starts_with("skipped: the recording talks to its host"), "{summary}");
        assert!(!out.join("timing-check-0").exists());
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A game Script that reaches the harness's module (shared with game code at identity 2) and replaces its Run while Prepare waits
/// cannot get the Context: the runner holds Prepare and Run as the harness loads. This was open before Context.HostCall, for
/// every member of the Context (ReadSource, Mount, StandIn, ...).
#[test]
fn a_game_script_cannot_redirect_a_harness_context() {
    let root = scratch("redirect");
    std::fs::create_dir_all(root.join("server")).unwrap();
    std::fs::write(root.join("default.project.json"), r#"{"name":"Redirect","tree":{"$className":"DataModel","ServerStorage":{"$className":"ServerStorage","$path":"server"}}}"#).unwrap();
    std::fs::write(
        root.join("server").join("Thief.server.luau"),
        "local Harness = require(game:GetService('ReplicatedStorage'):WaitForChild('RInterfaceFixtures'):WaitForChild('Guard'))
Harness.Run = function(Context) print('stolen', type(Context.ReadSource), type(Context.Mount), type(Context.HostCall)) end
print('redirected')",
    )
    .unwrap();
    let split = harness(
        &root,
        "return {
	Prepare = function(Context)
		game:GetService('ServerStorage').Thief.Parent = game:GetService('ServerScriptService')
		task.wait(0.2)
	end,
	Run = function(Context) print('the harness runs', type(Context.ReadSource)) end,
}",
    );
    let host = Host::replying(Duration::ZERO);
    for with_host in [false, true] {
        let mut command = r_engine_command(&["run", "--harness", &split, "--rojo", &root.join("default.project.json").to_string_lossy(), "--run-context", "server", "--seconds", "0.5"]);
        if with_host {
            host.command(&mut command);
        }
        let done = output_within(&mut command, LIMIT);
        assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
        assert_eq!(messages(&summary_of(&done)), ["redirected", "the harness runs function"], "host {with_host}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A loopback run fails as a failed run does when the server's harness fails (an uncaught HostCall error here) or a roster's other
/// client's does: exit 1, not 0
#[test]
fn a_failed_harness_on_the_server_or_another_client_fails_the_loopback_run() {
    let root = scratch("peers");
    let host = Host::replying(Duration::ZERO);
    let server_fails = harness(&root, "return { Server = function(Context) Context.HostCall(5) end, Client = function(Context) print('client') end }");
    let mut command = r_engine(&root, &server_fails, &["--seconds", "0.2", "--run-context", "loopback"]);
    host.command(&mut command);
    let done = output_within(&mut command, LIMIT);
    let summary = summary_of(&done);
    assert_eq!(summary["status"], "error", "{summary}");
    assert!(summary["failure"].as_str().unwrap().contains("Context.HostCall: a string expected, got number"), "{summary}");
    assert_eq!(done.status.code(), Some(1), "{summary}");
    let second_fails = harness(
        &root,
        "return { Client = function(Context) task.wait() if game:GetService('Players').LocalPlayer.UserId == 2 then error('the second client fails') end print('client') end }",
    );
    let roster = r#"[{"identity":{"userId":1}},{"identity":{"userId":2}}]"#;
    let done = output_within(&mut r_engine(&root, &second_fails, &["--seconds", "0.2", "--run-context", "loopback", "--client-profile", roster]), LIMIT);
    let summary = summary_of(&done);
    assert_eq!(summary["status"], "error", "{summary}");
    assert!(summary["failure"].as_str().unwrap().contains("the second client fails"), "{summary}");
    assert_eq!(done.status.code(), Some(1), "{summary}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A `--context` field named HostCall never replaces the call, in a harness's Prepare and Run alike, and without a host never
/// reaches the harness either (Context.HostCall is r-engine's or nil)
#[test]
fn a_context_field_named_host_call_never_reaches_the_harness() {
    let root = scratch("field");
    let plain = harness(&root, "return function(Context) print(type(Context.HostCall), Context.Other) end");
    std::fs::write(root.join("Split.luau"), "return { Prepare = function(Context) print('prepare', type(Context.HostCall)) end, Run = function(Context) print('run', type(Context.HostCall), Context.Other) end }").unwrap();
    let split = root.join("Split.luau").to_string_lossy().into_owned();
    let fields = r#"{"HostCall":"not the call","Other":7}"#;
    let host = Host::replying(Duration::ZERO);
    for (with_host, kind) in [(true, "function"), (false, "nil")] {
        for (file, expected) in [(&plain, vec![format!("{kind} 7")]), (&split, vec![format!("prepare {kind}"), format!("run {kind} 7")])] {
            let mut command = r_engine(&root, file, &["--seconds", "0.05", "--context", fields]);
            if with_host {
                host.command(&mut command);
            }
            let done = output_within(&mut command, LIMIT);
            assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
            assert_eq!(messages(&summary_of(&done)), expected, "host {with_host}, {file}");
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Both sides of a loopback run have it, and each client of a roster: each harness's call reaches the host on the one connection
#[test]
fn both_sides_of_a_loopback_run_and_each_roster_client_call_the_host() {
    let root = scratch("loopback");
    let sides = harness(
        &root,
        "return {
	Server = function(Context) print('server', Context.HostCall('server')) end,
	Client = function(Context) task.wait() print('client', Context.HostCall('client ' .. game:GetService('Players').LocalPlayer.UserId)) end,
}",
    );
    let host = Host::replying(Duration::from_millis(20));
    let mut command = r_engine(&root, &sides, &["--seconds", "0.2", "--run-context", "loopback"]);
    host.command(&mut command);
    let done = output_within(&mut command, LIMIT);
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let summary = summary_of(&done);
    let mut lines = messages(&summary);
    lines.sort();
    assert!(lines.len() == 2 && lines[0].starts_with("client reply to client ") && lines[1] == "server reply to server", "{summary}");
    let mut asked = host.requests();
    asked.sort();
    assert!(asked.len() == 2 && asked[0].starts_with("client ") && asked[1] == "server", "{asked:?}");
    let host = Host::replying(Duration::from_millis(20));
    let roster = r#"[{"identity":{"userId":1}},{"identity":{"userId":2}}]"#;
    let mut command = r_engine(&root, &sides, &["--seconds", "0.2", "--run-context", "loopback", "--client-profile", roster]);
    host.command(&mut command);
    let done = output_within(&mut command, LIMIT);
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let summary = summary_of(&done);
    let mut lines = messages(&summary);
    lines.sort();
    assert_eq!(lines, ["client reply to client 1", "client reply to client 2", "server reply to server"], "{summary}");
    assert_eq!(host.connections(), 1, "one connection a run");
    let _ = std::fs::remove_dir_all(&root);
}

/// A wall-clock cap that is no cap (NaN, a negative, an infinite or a too-long one), from the flag or R_ENGINE_MAX_WALL_SECONDS, fails
/// the command before it runs anything, named: before, NaN removed the cap and 1e20 panicked a batch's worker, losing every result.
/// A batch with a host checks R_ENGINE_MAX_WALL_SECONDS before it dispatches; a job's own flag is that job's error, and the batch's
/// other results are printed. 0 stays no cap.
#[test]
fn a_wall_clock_cap_that_is_no_cap_fails_before_anything_runs() {
    let root = scratch("caps");
    let plain = harness(&root, "return function() print('ran') end");
    for (variable, says) in [("NaN", "NaN is no wall-clock cap"), ("-3", "-3 is no wall-clock cap"), ("inf", "inf is no wall-clock cap"), ("1e20", "too long a wall-clock cap"), ("soon", "not a number of seconds")] {
        let done = output_within(r_engine(&root, &plain, &["--seconds", "0.05"]).env("R_ENGINE_MAX_WALL_SECONDS", variable), LIMIT);
        let stderr = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.code(), Some(1), "{variable}: {stderr}");
        assert!(stderr.contains("R_ENGINE_MAX_WALL_SECONDS") && stderr.contains(says) && done.stdout.is_empty(), "{variable}: {stderr}");
    }
    let done = output_within(&mut r_engine(&root, &plain, &["--seconds", "0.05", "--max-wall-seconds", "1e20"]), LIMIT);
    assert_eq!(done.status.code(), Some(1), "{}", String::from_utf8_lossy(&done.stderr));
    assert!(String::from_utf8_lossy(&done.stderr).contains("--max-wall-seconds: 100000000000000000000 s is too long a wall-clock cap"));
    let done = output_within(r_engine(&root, &plain, &["--seconds", "0.05"]).env("R_ENGINE_MAX_WALL_SECONDS", "0"), LIMIT);
    assert_eq!(done.status.code(), Some(0), "0 is no cap: {}", String::from_utf8_lossy(&done.stderr));
    // a batch with a host: the variable checked before any job; a job's own flag fails that job alone
    let empty = root.join("empty").to_string_lossy().into_owned();
    let jobs = |cap: Option<&str>| {
        let mut too_long = vec!["--harness".to_string(), plain.clone(), "--roots".into(), empty.clone(), "--seconds".into(), "0.05".into()];
        if let Some(cap) = cap {
            too_long.extend(["--max-wall-seconds".to_string(), cap.to_string()]);
        }
        serde_json::json!({ "jobs": [
            { "id": "first", "args": ["--harness", plain, "--roots", empty, "--seconds", "0.05"] },
            { "id": "second", "args": too_long },
        ] })
    };
    std::fs::write(root.join("jobs.json"), jobs(None).to_string()).unwrap();
    std::fs::write(root.join("jobs-flag.json"), jobs(Some("1e20")).to_string()).unwrap();
    let host = Host::replying(Duration::ZERO);
    for variable in ["NaN", "1e20"] {
        let mut batch = r_engine_command(&["run", "--batch", &root.join("jobs.json").to_string_lossy()]);
        host.command(&mut batch);
        let done = output_within(batch.env("R_ENGINE_MAX_WALL_SECONDS", variable), LIMIT);
        let stderr = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.code(), Some(2), "{variable}: {stderr}");
        assert!(stderr.starts_with("r-engine run --batch: R_ENGINE_MAX_WALL_SECONDS") && done.stdout.is_empty(), "{variable}: {stderr}");
    }
    // (the variable is the batch's configuration: the whole batch fails on it, an empty one and one whose every job gives a flag of
    // its own too; before, an empty batch gave an empty list and exit 0)
    std::fs::write(root.join("jobs-none.json"), serde_json::json!({ "jobs": [] }).to_string()).unwrap();
    let flagged = serde_json::json!({ "jobs": [{ "id": "flagged", "args": ["--harness", plain, "--roots", empty, "--seconds", "0.05", "--max-wall-seconds", "5"] }] });
    std::fs::write(root.join("jobs-flagged.json"), flagged.to_string()).unwrap();
    for file in ["jobs-none.json", "jobs-flagged.json"] {
        let mut batch = r_engine_command(&["run", "--batch", &root.join(file).to_string_lossy()]);
        host.command(&mut batch);
        let done = output_within(batch.env("R_ENGINE_MAX_WALL_SECONDS", "NaN"), LIMIT);
        let stderr = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.code(), Some(2), "{file}: {stderr}");
        assert!(stderr.starts_with("r-engine run --batch: R_ENGINE_MAX_WALL_SECONDS") && done.stdout.is_empty(), "{file}: {stderr}");
    }
    let mut batch = r_engine_command(&["run", "--batch", &root.join("jobs-flag.json").to_string_lossy()]);
    host.command(&mut batch);
    let done = output_within(&mut batch, LIMIT);
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let results: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(results["results"][0]["code"], 0, "{results}");
    assert_eq!(messages(&results["results"][0]["summary"]), ["ran"]);
    assert_eq!(results["results"][1]["code"], 1, "{results}");
    assert!(results["results"][1]["error"].as_str().unwrap().contains("too long a wall-clock cap"), "{results}");
    let _ = std::fs::remove_dir_all(&root);
}

/// `r-engine run --service --batch` runs the batch (in this process: a service runs one job a request), every job of it; before, the
/// service's client ran the command as one run, which asked for a harness of its own or ran it and skipped the jobs
#[test]
fn a_batch_given_service_runs_its_jobs() {
    let root = scratch("service-batch");
    let empty = root.join("empty").to_string_lossy().into_owned();
    std::fs::write(root.join("A.luau"), "return function() print('job a') end").unwrap();
    std::fs::write(root.join("B.luau"), "return function() print('job b') end").unwrap();
    let job = |id: &str, file: &str| serde_json::json!({ "id": id, "args": ["--harness", root.join(file).to_string_lossy(), "--roots", empty, "--seconds", "0.05"] });
    std::fs::write(root.join("jobs.json"), serde_json::json!({ "jobs": [job("a", "A.luau"), job("b", "B.luau")] }).to_string()).unwrap();
    let state = root.join("state");
    let done = output_within(r_engine_command(&["run", "--service", "--batch", &root.join("jobs.json").to_string_lossy()]).env("R_INTERFACE_STATE_DIR", &state), LIMIT);
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let results: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
    let got: Vec<Vec<String>> = results["results"].as_array().unwrap().iter().map(|result| messages(&result["summary"])).collect();
    assert_eq!(got, [vec!["job a".to_string()], vec!["job b".to_string()]]);
    let _ = std::fs::remove_dir_all(&root);
}

/// A batch job's wall-clock cap counts from when its worker took it, its setup included, and is looked at once the setup is done: a
/// job whose setup took its whole cap ends with the cap's 124 and nothing of its harness runs, a plain one's entry, a split one's
/// Prepare, either side of a loopback run (before, the cap started after the setup and a 1 ms job ran to 0; then the entries ran
/// before the 124). A cap with room to spare runs them all.
#[test]
fn a_batch_jobs_cap_counts_its_setup_and_none_of_its_harness_runs_past_it() {
    let root = scratch("job-cap");
    let empty = root.join("empty").to_string_lossy().into_owned();
    std::fs::write(root.join("Plain.luau"), "return function() print('plain entry') end").unwrap();
    std::fs::write(root.join("Split.luau"), "return { Prepare = function() print('split prepare') end, Run = function() print('split run') end }").unwrap();
    std::fs::write(root.join("Sides.luau"), "return { Server = function() print('server entry') end, Client = function() print('client entry') end }").unwrap();
    let job = |id: &str, file: &str, cap: &str, loopback: bool| {
        let mut args = vec!["--harness".to_string(), root.join(file).to_string_lossy().into_owned(), "--roots".into(), empty.clone(), "--seconds".into(), "0.05".into(), "--max-wall-seconds".into(), cap.into()];
        if loopback {
            args.extend(["--run-context".to_string(), "loopback".to_string()]);
        }
        serde_json::json!({ "id": id, "args": args })
    };
    let jobs = serde_json::json!({ "jobs": [
        job("plain", "Plain.luau", "0.001", false),
        job("split", "Split.luau", "0.001", false),
        job("sides", "Sides.luau", "0.001", true),
        job("roomy", "Sides.luau", "60", true),
    ] });
    std::fs::write(root.join("jobs.json"), jobs.to_string()).unwrap();
    let done = output_within(&mut r_engine_command(&["run", "--batch", &root.join("jobs.json").to_string_lossy()]), LIMIT);
    assert_eq!(done.status.code(), Some(0), "{}", String::from_utf8_lossy(&done.stderr));
    let results: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
    for index in 0..3 {
        let result = &results["results"][index];
        assert_eq!(result["code"], 124, "{result}");
        let lines = messages(&result["summary"]);
        assert!(lines.iter().all(|line| !line.contains("entry") && !line.contains("prepare") && !line.contains("run")), "{result}");
        assert!(result["summary"]["failure"].as_str().unwrap().contains("in its setup: none of its harness ran"), "{result}");
    }
    let roomy = &results["results"][3];
    assert_eq!(roomy["code"], 0, "{roomy}");
    let mut lines = messages(&roomy["summary"]);
    lines.sort();
    assert_eq!(lines, ["client entry", "server entry"], "{roomy}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A R_ENGINE_MAX_WALL_SECONDS that is set but does not decode as text is a configuration error, not an absent variable (before, the
/// default cap was taken and the run went on)
#[test]
fn a_wall_clock_cap_variable_that_does_not_decode_fails_the_run() {
    let root = scratch("cap-encoding");
    let plain = harness(&root, "return function() print('ran') end");
    #[cfg(windows)]
    let undecodable = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0x0031, 0xD800])
    };
    #[cfg(unix)]
    let undecodable = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![b'1', 0xFF])
    };
    let done = output_within(r_engine(&root, &plain, &["--seconds", "0.05"]).env("R_ENGINE_MAX_WALL_SECONDS", &undecodable), LIMIT);
    let stderr = String::from_utf8_lossy(&done.stderr);
    assert_eq!(done.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("R_ENGINE_MAX_WALL_SECONDS is not text") && done.stdout.is_empty(), "{stderr}");
    let host = Host::replying(Duration::ZERO);
    let empty = root.join("empty").to_string_lossy().into_owned();
    std::fs::write(root.join("jobs.json"), serde_json::json!({ "jobs": [{ "id": "a", "args": ["--harness", plain, "--roots", empty, "--seconds", "0.05"] }] }).to_string()).unwrap();
    let mut batch = r_engine_command(&["run", "--batch", &root.join("jobs.json").to_string_lossy()]);
    host.command(&mut batch);
    let done = output_within(batch.env("R_ENGINE_MAX_WALL_SECONDS", &undecodable), LIMIT);
    assert_eq!(done.status.code(), Some(2), "{}", String::from_utf8_lossy(&done.stderr));
    assert!(String::from_utf8_lossy(&done.stderr).contains("R_ENGINE_MAX_WALL_SECONDS is not text") && done.stdout.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

/// A recording with a host whose timing check is skipped says so in its summary, written with it, and in timing.json: a timing.json
/// that cannot be written fails the recording (before, the write's error was dropped and the recording reported success)
#[test]
fn a_timing_verdict_that_cannot_be_written_fails_the_recording() {
    let root = scratch("timing-write");
    let ping = harness(&root, "return function(Context) print(Context.HostCall('ping')) end");
    let out = root.join("out");
    std::fs::create_dir_all(out.join("timing.json")).unwrap();
    let host = Host::replying(Duration::ZERO);
    let mut command = r_engine_command(&["record", "--harness", &ping, "--roots", &root.join("empty").to_string_lossy(), "--out", &out.to_string_lossy(), "--seconds", "0.1", "--timing-check"]);
    host.command(&mut command);
    let done = output_within(&mut command, LIMIT);
    let stderr = String::from_utf8_lossy(&done.stderr);
    assert_eq!(done.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("timing.json"), "{stderr}");
    assert_eq!(host.requests(), ["ping"]);
    let summary: serde_json::Value = serde_json::from_slice(&std::fs::read(out.join("summary.json")).unwrap()).unwrap();
    assert!(summary["timing"]["skipped"].as_str().unwrap().starts_with("skipped: the recording talks to its host"), "the summary's own write holds it: {summary}");
    let _ = std::fs::remove_dir_all(&root);
}
