//! `r-engine capabilities`: a deterministic, machine-readable description of what this build
//! offers agents (render policy, timeout defaults, inspection outputs, physics and profiling
//! entry points), so callers do not have to scrape `--help` or guess from a render-less runner.
//!
//! The document is versioned (`schema`, `schemaVersion`) and deliberately curated: it names
//! stable surfaces and their defaults, not an exhaustive reflection of every Roblox class.

use serde_json::{Value as Json, json};

use crate::watchdog::{DEFAULT_SCRIPT_TIMEOUT, DEFAULT_STOP_AFTER, HOST_BACKSTOP};

/// The document's schema identifier.
pub const SCHEMA: &str = "r-engine.capabilities";

/// The document's schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// What `r-engine capabilities` prints.
pub fn report() -> Json {
    let profile_kinds: Vec<&str> = crate::profiler::Kinds::NAMES.iter().map(|(name, _, _)| *name).collect();
    json!({
        "schema": SCHEMA,
        "schemaVersion": SCHEMA_VERSION,
        "engineVersion": env!("CARGO_PKG_VERSION"),
        "renderPolicy": {
            "inEngineRendering": false,
            "realImages": "r-engine record -> r-object render|video (external; may require a GPU)",
            "diagnostics": [
                {
                    "flag": "--inspect <out.json>",
                    "kind": "geometric-json",
                    "description": "Deterministic GUI draw order/clips/overlaps/text fit and Workspace part projections through the CurrentCamera."
                },
                {
                    "flag": "--inspect-svg <out.svg>",
                    "kind": "approximate-geometry-svg",
                    "description": "Approximate camera-view wireframe parts and GUI rectangles from the inspect report; not a Roblox render."
                },
                {
                    "flag": "--scene-svg <out.svg>",
                    "kind": "approximate-top-down-xz-svg",
                    "description": "Approximate top-down +Y orthographic plan of Workspace BasePart footprints (coloured polygons); not a Roblox render and not a PNG."
                }
            ]
        },
        "commands": {
            "run": "Run a place/harness without recording; prints one JSON summary on stdout with boot diagnostics (summary.boot), a QA verdict block (summary.qa) and status/diagnostics on stderr; --progress writes live JSONL lifecycle events.",
            "record": "Run a harness and write a deterministic scene.rbxm + playback.json recording for r-object.",
            "build": "Mount a project and export a .rbxl or .rbxlx place file without running scripts.",
            "lune": "Run standalone Lune scripts with the bundled Luau VM.",
            "serve": "Manage the warm background service used by --service runs.",
            "profile": "Inspect, diff, report and compare profiles from run/record.",
            "capabilities": "Print this machine-readable capability document as JSON."
        },
        "run": {
            "summary": {
                "stdout": "one line of JSON (status, frames, output array, errors, boot, qa, and optional inspect/sceneSvg/saveOut fields)",
                "stderr": "status line, profiler summaries and diagnostics; capture stdout and stderr separately",
                "fileFlags": [
                    "--summary-out <file.json>",
                    "--json-out <file.json>"
                ]
            },
            "boot": {
                "summaryField": "summary.boot",
                "schema": 1,
                "fields": ["schema", "runContext", "mode", "hasHarness", "placeScriptsBooted", "playerScripts", "scripts"],
                "playerScriptsStatuses": ["notWanted", "loaded", "missing", "unreadable"],
                "scripts": "per side (server and client for loopback, one side otherwise): eligible (found by the place's boot), started (compiled and launched before frames), failed (compile errors before frames)",
                "snapshot": "taken once before the frames; also the payload of the boot progress event"
            },
            "progress": {
                "flag": "--progress <file.jsonl>",
                "runOnly": true,
                "format": "JSONL flushed per line; every line has schema, event and wallSeconds",
                "events": ["start", "mounted", "boot", "frame", "finish"],
                "cadence": "frame milestones at about 20 evenly spaced points across totalFrames (every frame for short runs)",
                "notes": "creates parent folders and truncates the file; '-' is refused because stdout carries the summary; not part of the deterministic summary; each --batch job names its own file"
            },
            "qa": {
                "schema": 1,
                "metadata": ["engineVersion", "seed", "place (optional: source=snapshots, count, sha256 over explicit --snapshot files)"],
                "assertionStatuses": ["pass", "fail", "unmeasured"],
                "verdicts": ["pass", "fail", "unmeasured", "none"],
                "verdictRule": "pass requires at least one assertion with no fail and no unmeasured; fail wins over unmeasured; no assertions is none, never pass",
                "contextMethods": [
                    "Context.Pass(id, details?)",
                    "Context.Fail(id, details?)",
                    "Context.Unmeasured(id, details?)",
                    "Context.Assert(id, condition, details?)"
                ],
                "detailsFields": ["expected", "observed", "evidence", "step", "reason"],
                "limits": {
                    "maxDepth": 32,
                    "maxValuesPerAssertion": 4096,
                    "maxStringBytes": 65536,
                    "maxAssertionsPerEngine": 10000
                },
                "exitFlag": {
                    "flag": "--qa-exit",
                    "code": 3,
                    "rule": "run only: exit 3 when the engine ended without error but qa.verdict != pass; engine errors and guard codes keep precedence"
                },
                "batch": "run --batch and run --batch-stream results also carry a compact top-level qa block {verdict,total,passed,failed,unmeasured}",
                "refusedIn": ["record", "harness Prepare"]
            },
            "batchStream": {
                "flag": "--batch-stream",
                "options": ["--workers <n>", "--threads <n>", "--no-parent-watch"],
                "input": "one JSON job per line on stdin: {id, args, harness?, dependencies?, envOverrides?, maxThreads?}",
                "output": "one JSON result line per job as soon as that job ends (not input order), including qa compact block and summary",
                "exit": "0 after input closes and the jobs taken finish, whatever their codes; bad input lines get code 2"
            },
            "harness": {
                "plainRuns": "--harness <file.luau> is required for plain client/server runs",
                "loopbackWithoutHarness": "with --run-context loopback, omitting --harness boots the place's own server and client scripts"
            },
            "parameters": {
                "flag": "--context <json|file>",
                "description": "Parses an inline JSON object or a JSON file and exposes its fields on Context (alongside Context.Seconds, Context.Fps and Context.Side); no temporary parameter harness file is needed."
            },
            "limits": {
                "scriptTimeout": {
                    "flag": "--script-timeout <seconds>",
                    "environment": "R_ENGINE_SCRIPT_TIMEOUT",
                    "defaultWorkSeconds": DEFAULT_SCRIPT_TIMEOUT,
                    "hostCpuBackstopSeconds": DEFAULT_SCRIPT_TIMEOUT * HOST_BACKSTOP,
                    "off": 0,
                    "description": "Per non-yielding resumption: deterministic work-clock limit with a run-thread CPU-time backstop; 0 disables the script timeout."
                },
                "maxScriptTimeouts": {
                    "flag": "--max-script-timeouts <n>",
                    "environment": "R_ENGINE_MAX_SCRIPT_TIMEOUTS",
                    "default": DEFAULT_STOP_AFTER,
                    "never": 0,
                    "description": "Number of script timeouts before the run aborts; 0 never aborts for timeouts."
                },
                "maxWallSeconds": {
                    "flag": "--max-wall-seconds <seconds>",
                    "environment": "R_ENGINE_MAX_WALL_SECONDS",
                    "default": "600 + 20 * --seconds",
                    "off": 0,
                    "description": "Run wall-clock cap; 0 disables it."
                }
            },
            "clocks": {
                "osClock": "deterministic virtual work clock (not host wall/CPU time)",
                "workSeconds": "Context.WorkSeconds() returns deterministic script work charged so far",
                "hostMeasurements": "--profile cpu reports run-thread/process CPU time and memory; --profile time samples host time; real batch timings are in wallSeconds"
            },
            "physics": {
                "default": "off",
                "enable": "--physics on or R_ENGINE_PHYSICS=1",
                "humanoidMoveTo": "Humanoid:MoveTo and character movement are simulated only with physics on; with physics off they report as unemulated and do not move the character"
            },
            "inspection": {
                "report": "--inspect <out.json> (run only)",
                "cameraSvg": "--inspect-svg <out.svg> (run only)",
                "topDownXzSvg": "--scene-svg <out.svg> (run only)",
                "extra": "--unemulated report|error and summary.unemulated expose members the scripts used that are not emulated"
            },
            "profiles": {
                "flag": "--profile <kinds> [--profile-out <dir>]",
                "kinds": profile_kinds,
                "luauAlias": "--profile-luau is an alias for --profile work",
                "report": "r-engine profile report <dir> [--json [--top <n>] [--out <file|->]]"
            },
            "contextHighlights": [
                "Context.WorkSeconds()",
                "Context.Advance(Seconds)",
                "Context.Checkpoint()",
                "Context.FrameCheckpoint()",
                "Context.ProfilePhase(Name)",
                "Context.Mount(Path, File)",
                "Context.ReadSource(Script)",
                "Context.FireEvent(Instance, Event, ...)",
                "Context.Replace(Target, Method, Handler?)",
                "Context.Click(x, y)",
                "Context.Type(text)",
                "Context.Key(name)",
                "Context.GlbBounds(path)"
            ]
        }
    })
}

/// `r-engine capabilities`: prints [`report`] as one JSON line on stdout.
pub fn cli() -> i32 {
    match serde_json::to_string(&report()) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(error) => {
            eprintln!("r-engine capabilities: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_document_names_the_cpu_render_policy_and_agent_flags() {
        let report = report();
        assert_eq!(report["schema"], SCHEMA);
        assert_eq!(report["schemaVersion"], SCHEMA_VERSION);
        assert_eq!(report["renderPolicy"]["inEngineRendering"], false);
        assert_eq!(report["run"]["limits"]["scriptTimeout"]["defaultWorkSeconds"], DEFAULT_SCRIPT_TIMEOUT);
        assert_eq!(report["run"]["limits"]["scriptTimeout"]["off"], 0);
        assert_eq!(report["run"]["limits"]["maxScriptTimeouts"]["never"], 0);
        assert_eq!(report["run"]["limits"]["maxWallSeconds"]["off"], 0);
        assert_eq!(report["run"]["physics"]["default"], "off");
        assert_eq!(report["run"]["boot"]["schema"], 1);
        assert_eq!(report["run"]["boot"]["summaryField"], "summary.boot");
        assert_eq!(report["run"]["progress"]["flag"], "--progress <file.jsonl>");
        assert_eq!(report["run"]["progress"]["events"], serde_json::json!(["start", "mounted", "boot", "frame", "finish"]));
        assert_eq!(report["run"]["qa"]["schema"], 1);
        assert_eq!(report["run"]["qa"]["exitFlag"]["code"], 3);
        assert_eq!(report["run"]["qa"]["verdicts"], serde_json::json!(["pass", "fail", "unmeasured", "none"]));
        assert_eq!(report["run"]["batchStream"]["flag"], "--batch-stream");
        assert_eq!(report["run"]["profiles"]["luauAlias"], "--profile-luau is an alias for --profile work");
        assert!(report["run"]["profiles"]["kinds"].as_array().is_some_and(|kinds| kinds.iter().any(|kind| kind == "work")));
        let diagnostics = report["renderPolicy"]["diagnostics"].as_array().unwrap();
        assert!(diagnostics.iter().any(|item| item["flag"] == "--inspect <out.json>"));
        assert!(diagnostics.iter().any(|item| item["flag"] == "--scene-svg <out.svg>"));
        assert!(diagnostics.iter().all(|item| item["kind"] != "png"));
    }
}
