//! `summary.boot`: a compact, machine-readable account of what a run booted before its
//! frames: whether place scripts were booted on which side, how many the boot found, how many
//! script starts compiled and launched, how many failed to compile, and whether Roblox's
//! default player scripts were asked for and found.
//!
//! The snapshot is taken once at the end of setup (after the harness or place scripts had their
//! first resumption and the boot's deferred starts ran, before the frames), so scripts created or
//! started later by game code do not change it. It is also the `boot` payload of the first
//! `--progress` lifecycle event.

use std::rc::Rc;

use serde_json::{Map, Value as Json, json};

use crate::{Engine, record::run::RecordArgs};

/// The boot block's schema version.
pub const SCHEMA: u32 = 1;

#[derive(Clone, Copy, Default)]
struct Counts {
    eligible: u32,
    started: u32,
    failed: u32,
}

impl Counts {
    fn of(engine: &Engine) -> Counts {
        let state = engine.state.borrow();
        let scripts = &state.scripts;
        Counts { eligible: scripts.eligible(), started: scripts.started(), failed: scripts.failed() }
    }

    fn add(&mut self, other: Counts) {
        self.eligible = self.eligible.saturating_add(other.eligible);
        self.started = self.started.saturating_add(other.started);
        self.failed = self.failed.saturating_add(other.failed);
    }

    fn json(self) -> Json {
        json!({ "eligible": self.eligible, "started": self.started, "failed": self.failed })
    }
}

/// What `summary.boot` records for `engine`'s run of `args`.
pub fn summary(engine: &Rc<Engine>, args: &RecordArgs) -> Json {
    let loopback = engine.loopback().is_some() || engine.peer.borrow().is_some();
    let mut scripts = Map::new();
    let player_scripts_engine;
    if loopback {
        let server = engine.peer_server().map(|(_, server)| server);
        let server_counts = server.as_deref().map(Counts::of).unwrap_or_default();
        let mut client_counts = Counts::of(engine);
        for (_, other) in engine.other_clients() {
            client_counts.add(Counts::of(&other));
        }
        scripts.insert("server".into(), server_counts.json());
        scripts.insert("client".into(), client_counts.json());
        player_scripts_engine = server.unwrap_or_else(|| engine.clone());
    } else if engine.options.server() {
        scripts.insert("server".into(), Counts::of(engine).json());
        player_scripts_engine = engine.clone();
    } else {
        scripts.insert("client".into(), Counts::of(engine).json());
        player_scripts_engine = engine.clone();
    }
    let status = crate::player_scripts::status(&player_scripts_engine);
    let run_context = if loopback {
        "loopback"
    } else if engine.options.server() {
        "server"
    } else {
        "client"
    };
    json!({
        "schema": SCHEMA,
        "runContext": run_context,
        "mode": engine.options.mode,
        "hasHarness": !args.harness.is_empty(),
        "placeScriptsBooted": loopback && (args.harness.is_empty() || args.boot_scripts),
        "playerScripts": {
            "wanted": status != crate::player_scripts::Status::NotWanted,
            "status": status.name(),
            "inserted": crate::player_scripts::inserted(&player_scripts_engine),
        },
        "scripts": Json::Object(scripts),
    })
}
