//! Captured script output (print / warn / error / engine diagnostics), mirrored to stderr when
//! verbose. Port of `runtime/engine/output.luau`.

use std::cell::RefCell;

use rustc_hash::FxHashMap;

thread_local! {
    static CAPTURED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Writes an engine diagnostic line (verbose script output, mount timings) to stderr, or to this
/// thread's capture while one is open ([`capture`]: `r-engine serve` returns a job's lines to its client).
pub fn diagnostic(line: &str) {
    let captured = CAPTURED.with(|captured| match captured.borrow_mut().as_mut() {
        Some(text) => {
            text.push_str(line);
            text.push('\n');
            true
        }
        None => false,
    });
    if !captured {
        eprintln!("{line}");
    }
}

/// Writes `text`'s lines as [`diagnostic`] writes each (lines captured earlier, replayed).
pub fn replay(text: &str) {
    for line in text.lines() {
        diagnostic(line);
    }
}

/// Captures this thread's diagnostics until [`take_captured`].
pub fn capture() {
    CAPTURED.with(|captured| *captured.borrow_mut() = Some(String::new()));
}

/// The diagnostics captured since [`capture`]; ends the capture.
pub fn take_captured() -> String {
    CAPTURED.with(|captured| captured.borrow_mut().take()).unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub kind: &'static str,
    pub message: String,
    /// Virtual time (Scheduler.Now) when it was written
    pub time: f64,
    pub trace: Option<String>,
    /// A loopback run's side that wrote it ("server", "client"); none in every other run
    pub side: Option<&'static str>,
    /// A loopback session of several clients: the user id of the client's player that wrote it (none on the server's lines and
    /// in a run of one client)
    pub user_id: Option<i64>,
}

impl Entry {
    /// The line as `r-engine run` prints it in its `output` array.
    pub fn json(&self) -> serde_json::Value {
        let mut line = serde_json::json!({ "kind": self.kind, "message": self.message, "time": self.time });
        if let Some(trace) = &self.trace {
            line["trace"] = serde_json::json!(trace);
        }
        if let Some(side) = self.side {
            line["side"] = serde_json::json!(side);
        }
        if let Some(user_id) = self.user_id {
            line["userId"] = serde_json::json!(user_id);
        }
        line
    }
}

#[derive(Default, Debug)]
pub struct Output {
    pub entries: Vec<Entry>,
    pub verbose: bool,
    /// `Class.Member` of unemulated members scripts used, with use counts (first-use order)
    pub missing: Vec<(String, u64)>,
    /// Beside each of `missing`: where a script first used it (`<chunk>:<line>`, the chunk the script's path in the
    /// DataModel; none when no script's Luau was running) and the virtual time it did
    pub missing_first: Vec<(Option<String>, f64)>,
    missing_index: FxHashMap<String, usize>,
    /// Where lines go instead of `entries` while one is set ([`Output::spool`])
    spool: Option<Box<Spool>>,
    /// A script printed a line that is exactly [`DONE`]: `r-engine run` / `r-engine record` stop at the end of the frame
    pub done: bool,
    /// A loopback run's side: its lines carry it ([`Entry::side`])
    pub side: Option<&'static str>,
    /// A loopback session's client of several: its lines carry its player's user id ([`Entry::user_id`])
    pub user_id: Option<i64>,
    /// A loopback session's server of several clients: its verbose lines say `[server]`, as each client's say `[client <userId>]`
    pub several: bool,
    /// A loopback run's server: its lines go to the client's list, which holds both sides' in the order written
    pub forward: Option<Forward>,
    /// Optional per-run byte cap on collected output (used by `--batch` jobs so a runaway printing probe cannot
    /// exhaust memory or exceed the batch stdout buffer; matches one-shot `maxBuffer = 256 MiB`).
    byte_cap: Option<usize>,
    /// Approximate serialized bytes accumulated in `entries` so far.
    bytes_used: usize,
    /// True once `bytes_used` exceeded `byte_cap`.
    pub cap_exceeded: bool,
    /// A loopback client whose server steps on a thread of its own: the lines it writes during a frame, kept until the server's
    /// lines of that frame went in before them ([`Output::hold`], [`Output::release`])
    held: Option<Vec<Entry>>,
    /// A loopback server on a thread of its own: how many of its lines are its own, written before it was linked, which stay here as an
    /// unlinked server's do ([`Output::take_lines`])
    own_lines: usize,
}

/// The engine whose list a loopback server's lines go to ([`Output::forward`])
pub struct Forward(pub std::rc::Weak<crate::Engine>);

impl std::fmt::Debug for Forward {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Forward")
    }
}

/// The line a harness prints to end its run early (record/run.rs).
pub const DONE: &str = "@done";

impl Output {
    pub fn add(&mut self, kind: &'static str, message: String, trace: Option<String>, time: f64) {
        if kind == "print" && message == DONE {
            self.done = true;
        }
        if self.verbose {
            let prefix = if kind == "print" { String::new() } else { format!("[{kind}] ") };
            // (a session of several clients: whose line it is)
            let who = match (self.user_id, self.several) {
                (Some(id), _) => format!("[client {id}] "),
                (None, true) => "[server] ".into(),
                (None, false) => String::new(),
            };
            diagnostic(&format!("{who}{prefix}{message}"));
            if let (Some(trace), "error") = (&trace, kind) {
                diagnostic(trace);
            }
        }
        self.deliver(Entry { kind, message, time, trace, side: self.side, user_id: self.user_id });
    }

    /// Keeps a line: in a loopback server's (and a session's other client's), in the first client's list
    fn deliver(&mut self, entry: Entry) {
        if let Some(client) = self.forward.as_ref().and_then(|forward| forward.0.upgrade()) {
            // (the client's own list is never borrowed while the server runs: the pair steps one side at a time)
            if let Ok(mut state) = client.state.try_borrow_mut() {
                state.output.push(entry);
                return;
            }
        }
        self.push(entry);
    }

    /// Caps approximate output bytes kept in memory; once exceeded, further lines are dropped and [`Self::cap_exceeded`] is set.
    pub fn set_byte_cap(&mut self, cap: usize) {
        self.byte_cap = Some(cap);
    }

    /// A loopback client's frame begins beside its server's on another thread: its lines are kept back until [`Output::release`]
    pub(crate) fn hold(&mut self) {
        self.held.get_or_insert_with(Vec::new);
    }

    /// The frame ended: `first` (its server's lines of the frame, written before the client's as when the server steps first) go
    /// into the list, then the lines kept back
    pub(crate) fn release(&mut self, first: Vec<Entry>) {
        let held = self.held.take().unwrap_or_default();
        for entry in first.into_iter().chain(held) {
            self.push(entry);
        }
    }

    /// A loopback server on a thread of its own: the lines it kept since the last take, for its client's list (not those it wrote
    /// before it was linked: [`Output::keep_own_lines`])
    pub(crate) fn take_lines(&mut self) -> Vec<Entry> {
        let from = self.own_lines.min(self.entries.len());
        self.entries.split_off(from)
    }

    /// A loopback server on a thread of its own is linked: the lines it wrote so far stay here, as a server on its client's thread
    /// keeps the lines it wrote before its link (its later ones go to the client's list)
    pub(crate) fn keep_own_lines(&mut self) {
        self.own_lines = self.entries.len();
    }

    /// Keeps a line written (a loopback server's, forwarded: its `done` counts here too)
    fn push(&mut self, entry: Entry) {
        if let Some(held) = &mut self.held {
            held.push(entry);
            return;
        }
        if entry.kind == "print" && entry.message == DONE {
            self.done = true;
        }
        if let Some(cap) = self.byte_cap {
            let approx = entry.message.len().saturating_add(entry.trace.as_ref().map_or(0, String::len)).saturating_add(64);
            self.bytes_used = self.bytes_used.saturating_add(approx);
            if self.bytes_used > cap {
                self.cap_exceeded = true;
                return;
            }
        }
        match &mut self.spool {
            Some(spool) => spool.write(&entry),
            None => self.entries.push(entry),
        }
    }

    /// From now on, lines (and those kept so far) are written to a temporary file as `r-engine run` prints
    /// them ([`Entry::json`]) instead of kept in `entries`, and [`Output::take_spool`] returns them.
    /// False (and lines kept as before) when no temporary file can be made.
    pub fn spool(&mut self) -> bool {
        self.spool_as(run_line, b",")
    }

    /// [`Output::spool`] with each line written by `format`, `separator` between two (`r-engine record`'s
    /// events.json holds them otherwise).
    pub fn spool_as(&mut self, format: LineFormat, separator: &'static [u8]) -> bool {
        if self.spool.is_none() {
            self.spool = Spool::new(format, separator).map(Box::new);
            if let Some(spool) = &mut self.spool {
                for entry in self.entries.drain(..) {
                    spool.write(&entry);
                }
            }
        }
        self.spool.is_some()
    }

    /// The lines written since [`Output::spool`]; lines are kept in `entries` again from now on.
    pub fn take_spool(&mut self) -> Option<Box<Spool>> {
        self.spool.take()
    }

    /// Output.Missing: an unemulated member was used, at virtual time `time`. Its first use writes a line of kind `missing`
    /// (`<Class.Member> is not emulated`, its trace where the script used it: `at`, asked only for a line); every use counts.
    /// With `each` (`--unemulated error`) every use writes its own line, in order with the rest of the output, so a reader
    /// can tell which part of a run made a use whose error a script caught. These lines have no bound of their own: a reader
    /// needs every one. Like printed lines they count towards a run's byte cap, if it has one ([`Output::set_byte_cap`]), and
    /// a run that passes it fails, so no run that succeeds is short of a line.
    /// Hosts call [`crate::Engine::missing`], which finds the script's position. The line is not one a script logged:
    /// LogService (MessageOut, GetLogHistory) never gets it.
    pub fn missing(&mut self, class: &str, member: &str, time: f64, raises: bool, each: bool, at: impl FnOnce() -> Option<String>) {
        let key = format!("{class}.{member}");
        let known = self.missing_index.get(&key).copied();
        if let Some(index) = known {
            self.missing[index].1 += 1;
            if !each {
                return;
            }
        }
        if self.verbose {
            diagnostic(&format!("[stub] {key} is not emulated; {}", if raises { "raised" } else { "returned nil" }));
        }
        let at = at();
        let message = format!("{key} is not emulated");
        if known.is_none() {
            self.missing_index.insert(key.clone(), self.missing.len());
            self.missing_first.push((at.clone(), time));
            self.missing.push((key, 1));
        }
        // (the verbose line above stands for it: hosts' recorded verbose output keeps that one)
        self.deliver(Entry { kind: MISSING, message, time, trace: at, side: self.side, user_id: self.user_id });
    }

    /// The unemulated members used, as `r-engine run` and `r-engine record` summaries list them ([`unemulated`]).
    pub fn unemulated(&self) -> Vec<Unemulated> {
        self.missing.iter().zip(&self.missing_first).map(|((member, count), (at, time))| Unemulated { member: member.clone(), count: *count, first: at.clone(), time: *time }).collect()
    }
}

/// The kind of an [`Output::missing`] line
pub const MISSING: &str = "missing";

/// An unemulated member a run used: how many times, and where and when a script first did ([`Output::missing`])
#[derive(Clone, Debug, PartialEq)]
pub struct Unemulated {
    pub member: String,
    pub count: u64,
    pub first: Option<String>,
    pub time: f64,
}

/// A summary's `unemulated` list from the members each side used (one list; a loopback run's two sides' merged: counts summed,
/// the earlier first use kept): `{member, count, first}` objects (`first`: `<script path>:<line>`, or null when no script's Luau
/// was running), most used first, then by member. None when nothing was used: the key is left out.
pub fn unemulated(sides: &[Vec<Unemulated>]) -> Option<serde_json::Value> {
    let mut merged: Vec<Unemulated> = Vec::new();
    for side in sides {
        for entry in side {
            match merged.iter_mut().find(|known| known.member == entry.member) {
                Some(known) => {
                    known.count += entry.count;
                    if entry.time < known.time {
                        (known.first, known.time) = (entry.first.clone(), entry.time);
                    }
                }
                None => merged.push(entry.clone()),
            }
        }
    }
    if merged.is_empty() {
        return None;
    }
    crate::sort::by(&mut merged, |a, b| b.count.cmp(&a.count).then_with(|| a.member.cmp(&b.member)));
    Some(serde_json::Value::Array(merged.into_iter().map(|entry| serde_json::json!({ "member": entry.member, "count": entry.count, "first": entry.first })).collect()))
}

/// Output lines written to a temporary file as they come, each as [`Entry::json`] with commas between:
/// the inside of `r-engine run`'s `output` array. A run printing a write trace (~600k lines) kept ~0.25-0.6
/// GB of lines and built a JSON of them several times that size at its end; a file's pages are the
/// system's cache, not the process's memory. The file is deleted when it is closed (Windows), or as
/// soon as it is open (elsewhere).
pub struct Spool {
    file: std::io::BufWriter<std::fs::File>,
    format: LineFormat,
    separator: &'static [u8],
    /// A line's bytes, reused
    line: Vec<u8>,
    lines: usize,
    errors: usize,
    warnings: usize,
    failed: Option<String>,
}

/// How a spooled line is written ([`Output::spool_as`]).
pub type LineFormat = fn(&Entry, &mut Vec<u8>);

/// A line as `r-engine run` prints it in its `output` array.
fn run_line(entry: &Entry, out: &mut Vec<u8>) {
    let _ = serde_json::to_writer(out, &entry.json());
}

impl std::fmt::Debug for Spool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spool").field("lines", &self.lines).field("errors", &self.errors).finish()
    }
}

impl Spool {
    fn new(format: LineFormat, separator: &'static [u8]) -> Option<Spool> {
        let file = temporary_file().ok()?;
        Some(Spool { file: std::io::BufWriter::with_capacity(1 << 16, file), format, separator, line: Vec::new(), lines: 0, errors: 0, warnings: 0, failed: None })
    }

    fn write(&mut self, entry: &Entry) {
        use std::io::Write;
        if self.failed.is_none() {
            self.line.clear();
            (self.format)(entry, &mut self.line);
            let written = if self.lines > 0 { self.file.write_all(self.separator) } else { Ok(()) }.and_then(|()| self.file.write_all(&self.line));
            if let Err(error) = written {
                self.failed = Some(error.to_string());
            }
        }
        self.lines += 1;
        self.errors += (entry.kind == "error") as usize;
        self.warnings += (entry.kind == "warn") as usize;
    }

    /// The lines of kind `warn` written.
    pub fn warnings(&self) -> usize {
        self.warnings
    }

    /// The lines written.
    pub fn lines(&self) -> usize {
        self.lines
    }

    /// The lines of kind `error` written.
    pub fn errors(&self) -> usize {
        self.errors
    }

    /// The file, to read the lines' JSON from its start.
    pub fn finish(self) -> Result<std::fs::File, String> {
        use std::io::Seek;
        if let Some(error) = self.failed {
            return Err(format!("output lines: {error}"));
        }
        let mut file = self.file.into_inner().map_err(|error| format!("output lines: {}", error.error()))?;
        file.seek(std::io::SeekFrom::Start(0)).map_err(|error| format!("output lines: {error}"))?;
        Ok(file)
    }
}

/// The folder the spool's files go in: `output` in state for a standalone run, which writes only where state is, else the
/// temporary directory.
fn spool_directory() -> std::io::Result<std::path::PathBuf> {
    if !crate::is_standalone_binary() {
        return Ok(std::env::temp_dir());
    }
    let state = crate::try_state_dir(&crate::default_repo()).map_err(std::io::Error::other)?;
    let directory = state.join("output");
    std::fs::create_dir_all(&directory)?;
    Ok(directory)
}

/// A new file in the spool's folder, read and written, that is gone once closed.
fn temporary_file() -> std::io::Result<std::fs::File> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let directory = spool_directory()?;
    loop {
        let count = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = directory.join(format!("r-engine-output-{}-{count}.json", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_ATTRIBUTE_TEMPORARY (kept in the cache while memory allows), FILE_FLAG_DELETE_ON_CLOSE
            options.attributes(0x100).custom_flags(0x0400_0000);
        }
        match options.open(&path) {
            Ok(file) => {
                #[cfg(not(windows))]
                let _ = std::fs::remove_file(&path);
                return Ok(file);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && count < 1 << 20 => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loopback session of several clients: each verbose line says whose it is (a client's by its user id, the server's);
    /// a run of one client's lines stay as they were
    #[test]
    fn a_session_of_several_clients_says_whose_each_verbose_line_is() {
        capture();
        let mut client = Output { verbose: true, side: Some("client"), user_id: Some(93), ..Default::default() };
        client.add("print", "hello".into(), None, 0.0);
        let mut server = Output { verbose: true, side: Some("server"), several: true, ..Default::default() };
        server.add("warn", "careful".into(), None, 0.0);
        let mut alone = Output { verbose: true, side: Some("server"), ..Default::default() };
        alone.add("print", "one client".into(), None, 0.0);
        assert_eq!(take_captured(), "[client 93] hello\n[server] [warn] careful\none client\n");
    }
}
