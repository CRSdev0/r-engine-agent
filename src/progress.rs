//! Optional live JSONL lifecycle progress for one `r-engine run` (`--progress <file.jsonl>`).
//!
//! The file is created (and truncated) when the run starts and gets one JSON object per line as
//! each phase happens, flushed at once so an agent can tail it while the run is going:
//!
//! - `start`: command/harness/mode/context, `seconds`, `fps` and `totalFrames` (the summary's
//!   frame count, frame 0 included);
//! - `mounted`: the engine and project mounted, before the harness or place scripts boot;
//! - `boot`: the boot finished; its `boot` object is the same `summary.boot` block the run ends
//!   with, and `frame` is the number of frames completed so far (1: frame 0);
//! - `frame`: milestone events while frames step (about 20 evenly spaced points, at least every
//!   frame for short runs), with the completed frame count and its virtual `time`;
//! - `finish`: the run ended (`status`, `frames`, `errors`, `code`, compact `qa` or `error`).
//!
//! Every line has `schema`, `event` and `wallSeconds` since the run began. The file is not part
//! of the deterministic summary and `wallSeconds` is host time; stdout stays reserved for the
//! run's single JSON summary.

use std::cell::RefCell;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use serde_json::{Map, Value as Json, json};

/// The progress line schema version.
pub const SCHEMA: u32 = 1;

struct Session {
    file: std::fs::File,
    started: Instant,
}

thread_local! {
    static ACTIVE: RefCell<Option<Session>> = const { RefCell::new(None) };
}

/// Keeps a run's progress session active until dropped.
pub struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.with(|active| *active.borrow_mut() = None);
    }
}

/// Opens `path` (creating parent folders and truncating an existing file) and starts recording
/// progress on this thread; `None` records nothing.
pub fn begin(path: Option<&Path>) -> Result<Guard, String> {
    if let Some(path) = path {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|error| format!("--progress {}: {error}", parent.display()))?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(path)
            .map_err(|error| format!("--progress {}: {error}", path.display()))?;
        ACTIVE.with(|active| *active.borrow_mut() = Some(Session { file, started: Instant::now() }));
    }
    Ok(Guard)
}

/// Writes one progress line (`event` with `fields`) when a session is active.
pub fn emit(event: &str, fields: Json) {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let Some(session) = active.as_mut() else { return };
        let mut object = match fields {
            Json::Object(map) => map,
            _ => Map::new(),
        };
        object.insert("schema".into(), json!(SCHEMA));
        object.insert("event".into(), json!(event));
        object.insert("wallSeconds".into(), json!(session.started.elapsed().as_secs_f64()));
        if let Ok(text) = serde_json::to_string(&Json::Object(object)) {
            let _ = session.file.write_all(text.as_bytes()).and_then(|()| session.file.write_all(b"\n")).and_then(|()| session.file.flush());
        }
    });
}
