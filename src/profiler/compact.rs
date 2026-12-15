//! `r-engine profile report <dir> --json`: a compact, deterministic summary of a profile's `profile.json` for tools and
//! agents. It keeps the hottest functions and lines, allocations, repeated engine operations and per-frame alerts without
//! the full call tree, timeline and inline-cache tables.

use std::collections::HashMap;

use serde_json::{Map, Value as Json, json};


pub const SCHEMA: &str = "r-engine.profile.report";
pub const SCHEMA_VERSION: u64 = 1;
pub const DEFAULT_TOP: usize = 20;

fn number(value: &Json, key: &str) -> f64 {
    value.get(key).and_then(Json::as_f64).unwrap_or(0.0)
}

fn integer(value: &Json, key: &str) -> u64 {
    value.get(key).and_then(Json::as_u64).unwrap_or(0)
}

fn text<'a>(value: &'a Json, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Json::as_str)
}

fn phase_figures(function: &Json, phase: &str) -> Option<(u64, f64, f64)> {
    let phase = function.get("phases")?.get(phase)?;
    Some((integer(phase, "calls"), number(phase, "self_work_ms"), number(phase, "total_work_ms")))
}

fn line_frames_work(lines: &[&Json], function: i32, line: i32) -> Option<f64> {
    lines.iter().find(|row| integer(row, "function") as i32 == function && integer(row, "line") as i32 == line).and_then(|row| {
        row.get("phases")?.get("frames").map(|phase| number(phase, "self_work_ms"))
    })
}

#[derive(Clone)]
struct FunctionInfo {
    id: i32,
    key: String,
    name: String,
    module: Option<String>,
    short: Option<String>,
    line: Option<i64>,
    kind: String,
    harness: bool,
    tool: bool,
    calls: u64,
    self_work_ms: f64,
    total_work_ms: f64,
    self_alloc_bytes: f64,
    self_allocs: f64,
    total_alloc_bytes: f64,
    total_allocs: f64,
    frames: Option<(u64, f64, f64)>,
}

impl FunctionInfo {
    fn from_json(value: &Json) -> Option<Self> {
        let id = value.get("id")?.as_i64()? as i32;
        let own = value.get("self")?;
        let total = value.get("total")?;
        Some(Self {
            id,
            key: text(value, "key").unwrap_or("").to_string(),
            name: text(value, "name").unwrap_or("").to_string(),
            module: text(value, "module").map(str::to_string),
            short: text(value, "short").map(str::to_string),
            line: value.get("line").and_then(Json::as_i64),
            kind: text(value, "kind").unwrap_or("").to_string(),
            harness: value.get("harness").and_then(Json::as_bool).unwrap_or(false),
            tool: value.get("tool").and_then(Json::as_bool).unwrap_or(false),
            calls: integer(value, "calls"),
            self_work_ms: number(own, "work_ms"),
            total_work_ms: number(total, "work_ms"),
            self_alloc_bytes: number(own, "alloc_bytes"),
            self_allocs: number(own, "allocs"),
            total_alloc_bytes: number(total, "alloc_bytes"),
            total_allocs: number(total, "allocs"),
            frames: phase_figures(value, "frames"),
        })
    }

    fn identity(&self) -> Json {
        json!({
            "id": self.id,
            "key": self.key,
            "name": self.name,
            "module": self.module,
            "short": self.short,
            "line": self.line,
            "kind": self.kind,
            "harness": self.harness,
            "tool": self.tool,
        })
    }
}

fn is_instance_call(name: &str) -> bool {
    (name.starts_with("Instance:") || name.starts_with("Instance.")) && !name.contains("__index") && !name.contains("__newindex")
}

fn sort_map(rows: Vec<(f64, String, Json)>) -> Vec<Json> {
    let mut rows = rows;
    rows.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter().map(|(_, _, row)| row).collect()
}

/// A compact summary of `profile.json`'s JSON value: at most `top` entries per ranking (at least one).
pub fn report(profile: &Json, top: usize) -> Result<Json, String> {
    let top = top.max(1);
    if !profile.is_object() {
        return Err("profile.json is not a JSON object".into());
    }
    let run = profile.get("run").cloned().unwrap_or_else(|| json!({}));
    let scope = profile.get("scope").cloned().unwrap_or_else(|| json!({}));
    let phases: Vec<String> = scope.get("phases").and_then(Json::as_array).map(|list| list.iter().filter_map(Json::as_str).map(str::to_string).collect()).unwrap_or_default();

    // The reported part of the run is the `frames` phase: frame 0 (startup) is left out of per-frame rates.
    let timeline = profile.get("timeline");
    let timeline_rows = timeline.and_then(|timeline| timeline.get("rows")).and_then(Json::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let columns: Vec<&str> = timeline.and_then(|timeline| timeline.get("columns")).and_then(Json::as_array).map(|columns| columns.iter().filter_map(Json::as_str).collect()).unwrap_or_default();
    let frames_phase = phases.iter().position(|phase| phase == "frames");
    let mut timed_frames = 0usize;
    if let (Some(phase_column), Some(frames_phase)) = (columns.iter().position(|column| *column == "phase"), frames_phase) {
        for row in timeline_rows {
            if row.get(phase_column).and_then(Json::as_u64) == Some(frames_phase as u64) {
                timed_frames += 1;
            }
        }
    }
    if timed_frames == 0 {
        timed_frames = if !timeline_rows.is_empty() { timeline_rows.len() } else { run.get("frames").and_then(Json::as_u64).unwrap_or(0) as usize };
    }
    let frames = timed_frames.max(1) as f64;

    let functions_json: Vec<&Json> = profile.get("functions").and_then(Json::as_array).map(|list| list.iter().collect()).unwrap_or_default();
    let lines_json: Vec<&Json> = profile.get("lines").and_then(Json::as_array).map(|list| list.iter().collect()).unwrap_or_default();
    let mut functions: Vec<FunctionInfo> = functions_json.iter().filter_map(|value| FunctionInfo::from_json(value)).collect();
    functions.sort_by(|a, b| a.id.cmp(&b.id));
    let by_id: HashMap<i32, usize> = functions.iter().enumerate().map(|(index, function)| (function.id, index)).collect();

    // Totals
    let work = profile.get("work");
    let alloc = profile.get("alloc");
    let totals = json!({
        "work_ms": work.map(|work| number(work, "total_ms")).unwrap_or_else(|| number(&scope, "game_self_ms") + number(&scope, "harness_self_ms")),
        "work_ms_per_frame": work.map(|work| number(work, "per_frame_ms")).unwrap_or(0.0),
        "game_self_ms": number(&scope, "game_self_ms"),
        "harness_self_ms": number(&scope, "harness_self_ms"),
        "cold_work_ms": number(&scope, "cold_work_ms"),
        "collector_ms": number(&scope, "collector_ms"),
        "alloc_bytes": alloc.map(|alloc| number(alloc, "bytes")).unwrap_or(0.0),
        "alloc_objects": alloc.map(|alloc| number(alloc, "objects")).unwrap_or(0.0),
    });

    // Top functions by self work, with allocations and frame-phase rates alongside.
    let mut ranked_functions: Vec<(f64, String, Json)> = Vec::new();
    for function in functions.iter().filter(|function| function.calls > 0 || function.self_work_ms > 0.0 || function.total_work_ms > 0.0 || function.total_alloc_bytes > 0.0) {
        let frames_calls = function.frames.map(|(calls, _, _)| calls).unwrap_or(function.calls);
        let row = json!({
            "id": function.id,
            "key": function.key,
            "name": function.name,
            "module": function.module,
            "short": function.short,
            "line": function.line,
            "kind": function.kind,
            "harness": function.harness,
            "tool": function.tool,
            "calls": function.calls,
            "calls_per_frame": frames_calls as f64 / frames,
            "self_work_ms": function.self_work_ms,
            "total_work_ms": function.total_work_ms,
            "self_work_ms_per_frame": function.self_work_ms / frames,
            "self_alloc_bytes": function.self_alloc_bytes,
            "self_allocs": function.self_allocs,
            "total_alloc_bytes": function.total_alloc_bytes,
            "total_allocs": function.total_allocs,
        });
        ranked_functions.push((function.self_work_ms, format!("{:012}:{}", function.id as i64 + 1_000_000_000, function.key), row));
    }
    let top_functions = sort_map(ranked_functions).into_iter().take(top).collect::<Vec<_>>();

    // Top lines by self work (and allocation sites from the same table).
    let mut ranked_lines: Vec<(f64, String, Json)> = Vec::new();
    for line in &lines_json {
        let self_work = number(line, "self_work_ms");
        let alloc_bytes = number(line, "alloc_bytes");
        if self_work <= 0.0 && alloc_bytes <= 0.0 {
            continue;
        }
        let function_id = integer(line, "function") as i32;
        let line_number = integer(line, "line") as i32;
        let function = by_id.get(&function_id).map(|&index| &functions[index]);
        let row = json!({
            "function_id": function_id,
            "function": function.map(|function| function.name.clone()),
            "module": function.and_then(|function| function.module.clone()),
            "key": function.map(|function| function.key.clone()),
            "line": line_number,
            "self_work_ms": self_work,
            "work_ms": number(line, "work_ms"),
            "total_work_ms": number(line, "total_work_ms"),
            "insns": integer(line, "insns"),
            "alloc_bytes": alloc_bytes,
            "allocs": number(line, "allocs"),
            "self_work_ms_per_frame": line_frames_work(&lines_json, function_id, line_number).unwrap_or(self_work) / frames,
        });
        ranked_lines.push((self_work, format!("{:012}:{:012}:{}", function_id as i64 + 1_000_000_000, line_number + 1_000_000_000, function.map(|function| function.key.as_str()).unwrap_or("")), row));
    }
    let top_lines = sort_map(ranked_lines).into_iter().take(top).collect::<Vec<_>>();

    // Allocations: totals, types and allocating stacks with frames resolved to functions.
    let allocations = match alloc {
        Some(alloc) => {
            let types = {
                let rows: Vec<(f64, String, Json)> = alloc
                    .get("by_type")
                    .and_then(Json::as_array)
                    .map(|rows| {
                        rows.iter()
                            .map(|row| {
                                let ty = text(row, "type").unwrap_or("").to_string();
                                let bytes = number(row, "bytes");
                                let result = json!({
                                    "type": ty.clone(),
                                    "group": text(row, "group").unwrap_or(""),
                                    "bytes": bytes,
                                    "count": number(row, "count"),
                                });
                                (bytes, ty, result)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let mut result = sort_map(rows);
                result.truncate(top);
                result
            };
            let mut stacks: Vec<(f64, String, Json)> = Vec::new();
            for stack in alloc.get("by_stack").and_then(Json::as_array).into_iter().flatten() {
                let ty = text(stack, "type").unwrap_or("").to_string();
                let stack_frames: Vec<Json> = stack
                    .get("frames")
                    .and_then(Json::as_array)
                    .into_iter()
                    .flatten()
                    .map(|frame| {
                        let function_id = frame.get(0).and_then(Json::as_i64).unwrap_or(0) as i32;
                        let line = frame.get(1).and_then(Json::as_i64).map(|line| if line < 0 { Json::Null } else { json!(line) }).unwrap_or(Json::Null);
                        let function = by_id.get(&function_id).map(|&index| &functions[index]);
                        json!({
                            "function_id": function_id,
                            "name": function.map(|function| function.name.clone()),
                            "module": function.and_then(|function| function.module.clone()),
                            "key": function.map(|function| function.key.clone()),
                            "line": line,
                        })
                    })
                    .collect();
                let row = json!({
                    "bytes": number(stack, "bytes"),
                    "count": number(stack, "count"),
                    "type": ty.clone(),
                    "frames": stack_frames,
                });
                stacks.push((number(stack, "bytes"), format!("{:020}\u{0}{}", number(stack, "bytes") as u64, ty), row));
            }
            let mut stacks = sort_map(stacks);
            stacks.truncate(top);
            Some(json!({
                "bytes": number(alloc, "bytes"),
                "objects": number(alloc, "objects"),
                "by_type": types,
                "top_stacks": stacks,
            }))
        }
        None => None,
    };

    // Engine calls during the frames phase, and alerts: issue_stats' per-frame sort/builtin/cache sites plus engine calls
    // repeated at least once a frame (FindFirstChild, GetDescendants, ...).
    let mut engine_ops: Vec<(f64, String, Json)> = Vec::new();
    let mut alerts: Vec<(f64, String, Json)> = Vec::new();
    for function in &functions {
        let Some((calls, self_work, total_work)) = function.frames else { continue };
        if function.kind != "C" || calls == 0 {
            continue;
        }
        let per_frame = calls as f64 / frames;
        let work_per_frame = self_work / frames;
        let op = json!({
            "name": function.name,
            "calls": calls,
            "calls_per_frame": per_frame,
            "self_work_ms": self_work,
            "self_work_ms_per_frame": work_per_frame,
            "total_work_ms": total_work,
            "total_work_ms_per_frame": total_work / frames,
        });
        engine_ops.push((self_work, format!("{:020}{}", (self_work * 1e6) as i64, function.name), op));
        if is_instance_call(&function.name) && per_frame >= 1.0 && self_work > 0.0 {
            let row = json!({
                "kind": "repeated_engine_call",
                "name": function.name,
                "function": function.identity(),
                "calls": calls,
                "calls_per_frame": per_frame,
                "work_ms": self_work,
                "work_ms_per_frame": work_per_frame,
                "active_frames": timed_frames,
                "frames": timed_frames,
            });
            alerts.push((work_per_frame, format!("0:repeated_engine_call:{}", function.name), row));
        }
    }
    let engine_ops = {
        let mut rows = sort_map(engine_ops);
        rows.truncate(top);
        rows
    };

    if let Some(issue_stats) = timeline.and_then(|timeline| timeline.get("issue_stats")).and_then(Json::as_array) {
        for stat in issue_stats {
            let Some(key) = stat.get(0).and_then(Json::as_str) else { continue };
            let active_frames = stat.get(1).and_then(Json::as_u64).unwrap_or(0);
            let largest_us = stat.get(2).and_then(Json::as_f64).unwrap_or(0.0);
            let largest_frame = stat.get(3).and_then(Json::as_u64);
            let largest_over_budget_us = stat.get(4).and_then(Json::as_f64).unwrap_or(0.0);
            let (kind, name, function, line, pc) = if let Some(rest) = key.strip_prefix("sort:") {
                let (caller, line) = rest.rsplit_once(':').and_then(|(caller, line)| Some((caller.parse::<i32>().ok()?, line.parse::<i32>().ok()?))).unzip();
                (Some("sort_per_frame"), Some("table.sort".to_string()), caller, line, None)
            } else if let Some(rest) = key.strip_prefix("builtin:") {
                let (rest, line) = rest.rsplit_once(':').map(|(rest, line)| (rest, line.parse::<i32>().ok())).unwrap_or((rest, None));
                let (caller, builtin) = rest.rsplit_once(':').map(|(name, caller)| (caller.parse::<i32>().ok(), Some(name.to_string()))).unwrap_or((None, None));
                (Some("builtin_per_frame"), builtin, caller, line, None)
            } else if let Some(rest) = key.strip_prefix("cache:") {
                let (caller, pc) = rest.rsplit_once(':').map(|(caller, pc)| (caller.parse::<i32>().ok(), pc.parse::<i32>().ok())).unwrap_or((None, None));
                (Some("cache_per_frame"), Some("inline cache".to_string()), caller, None, pc)
            } else {
                (None, None, None, None, None)
            };
            let Some(kind) = kind else { continue };
            let function_info = function.and_then(|id| by_id.get(&id).map(|&index| functions[index].clone()));
            let line_work = function.zip(line).and_then(|(function, line)| line_frames_work(&lines_json, function, line));
            let per_frame_work = line_work.map(|work| work / frames);
            let mut row = Map::new();
            row.insert("kind".into(), json!(kind));
            row.insert("name".into(), json!(name));
            row.insert("function".into(), function_info.as_ref().map(FunctionInfo::identity).unwrap_or(Json::Null));
            row.insert("line".into(), json!(line));
            row.insert("pc".into(), json!(pc));
            row.insert("active_frames".into(), json!(active_frames));
            row.insert("frames".into(), json!(timed_frames));
            row.insert("largest_frame_ms".into(), json!(largest_us / 1000.0));
            row.insert("largest_frame".into(), json!(largest_frame));
            row.insert("largest_over_budget_ms".into(), json!(largest_over_budget_us / 1000.0));
            if let Some(work) = line_work {
                row.insert("work_ms".into(), json!(work));
                row.insert("work_ms_per_frame".into(), json!(work / frames));
            }
            let score = per_frame_work.unwrap_or(largest_us / 1000.0);
            let label = format!("1:{}:{}:{}", kind, name.clone().unwrap_or_default(), key);
            alerts.push((score, label, Json::Object(row)));
        }
    }
    let alerts = {
        let mut rows = sort_map(alerts);
        rows.truncate(top);
        rows
    };

    Ok(json!({
        "schema": SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "profile_version": profile.get("version").cloned().unwrap_or(Json::Null),
        "run": {
            "command": run.get("command").cloned().unwrap_or(Json::Null),
            "status": run.get("status").cloned().unwrap_or(Json::Null),
            "harness": run.get("harness").cloned().unwrap_or(Json::Null),
            "harness_hash": run.get("harness_hash").cloned().unwrap_or(Json::Null),
            "frames": run.get("frames").cloned().unwrap_or(Json::Null),
            "fps": run.get("fps").cloned().unwrap_or(Json::Null),
            "seconds": run.get("seconds").cloned().unwrap_or(Json::Null),
            "elapsed": run.get("elapsed").cloned().unwrap_or(Json::Null),
        },
        "phases": phases,
        "timed_frames": timed_frames,
        "totals": totals,
        "top_functions": top_functions,
        "top_lines": top_lines,
        "allocations": allocations,
        "engine_ops": engine_ops,
        "alerts": alerts,
        "warnings": profile.get("warnings").cloned().unwrap_or_else(|| json!([])),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Json {
        json!({
            "version": 2,
            "run": {"command": "run", "status": "ok", "harness": "Demo.luau", "harness_hash": "abc", "frames": 4, "fps": 60.0, "seconds": 0.05, "elapsed": 0.01},
            "scope": {"phases": ["startup", "frames"], "game_self_ms": 0.2, "harness_self_ms": 0.001, "cold_work_ms": 0.01, "collector_ms": 0.0},
            "work": {"total_ms": 0.201, "per_frame_ms": 0.05},
            "alloc": {
                "bytes": 1200, "objects": 3,
                "by_type": [
                    {"type": "table storage", "group": "table", "bytes": 1000.0, "count": 2.0},
                    {"type": "string", "group": "string", "bytes": 200.0, "count": 1.0}
                ],
                "by_stack": [
                    {"bytes": 1000.0, "count": 2.0, "type": "table storage", "frames": [[1, 7], [-1, -1]]},
                    {"bytes": 200.0, "count": 1.0, "type": "string", "frames": [[1, 8]]}
                ]
            },
            "functions": [
                {"id": 1, "key": "Demo:Update@7", "name": "Update", "module": "ReplicatedStorage.Demo", "short": "Demo", "line": 7, "kind": "Luau", "harness": false, "tool": false, "calls": 6,
                 "self": {"work_ms": 2.0, "alloc_bytes": 1000.0, "allocs": 2.0}, "total": {"work_ms": 3.0, "alloc_bytes": 1200.0, "allocs": 3.0},
                 "phases": {"frames": {"calls": 6, "self_work_ms": 2.0, "total_work_ms": 3.0}}},
                {"id": -5, "key": "C:FindFirstChild", "name": "Instance:FindFirstChild", "module": null, "short": null, "line": null, "kind": "C", "harness": false, "tool": false, "calls": 12,
                 "self": {"work_ms": 0.8, "alloc_bytes": 0.0, "allocs": 0.0}, "total": {"work_ms": 0.8, "alloc_bytes": 0.0, "allocs": 0.0},
                 "phases": {"frames": {"calls": 12, "self_work_ms": 0.8, "total_work_ms": 0.8}}},
                {"id": 2, "key": "Demo:Setup@2", "name": "Setup", "module": "ReplicatedStorage.Demo", "short": "Demo", "line": 2, "kind": "Luau", "harness": false, "tool": false, "calls": 1,
                 "self": {"work_ms": 0.1, "alloc_bytes": 0.0, "allocs": 0.0}, "total": {"work_ms": 0.1, "alloc_bytes": 0.0, "allocs": 0.0},
                 "phases": {"startup": {"calls": 1, "self_work_ms": 0.1, "total_work_ms": 0.1}}}
            ],
            "lines": [
                {"function": 1, "line": 7, "self_work_ms": 1.8, "work_ms": 1.0, "total_work_ms": 2.5, "insns": 100, "alloc_bytes": 1000.0, "allocs": 2.0,
                 "phases": {"frames": {"self_work_ms": 1.8}}},
                {"function": 1, "line": 8, "self_work_ms": 0.2, "work_ms": 0.2, "total_work_ms": 0.5, "insns": 20, "alloc_bytes": 200.0, "allocs": 1.0,
                 "phases": {"frames": {"self_work_ms": 0.2}}}
            ],
            "timeline": {
                "columns": ["frame", "phase", "work_ms"],
                "rows": [[1, 1, 0.05], [2, 1, 0.05], [3, 1, 0.05]],
                "issue_stats": [
                    ["function:1", 3, 40.0, 2, 0.0],
                    ["sort:1:7", 3, 30.0, 2, 10.0],
                    ["builtin:tostring:1:8", 3, 20.0, 1, 0.0]
                ]
            },
            "warnings": ["a warning"]
        })
    }

    #[test]
    fn compact_report_summarizes_functions_lines_allocations_and_alerts() {
        let summary = report(&sample(), 10).unwrap();
        assert_eq!(summary["schema"], SCHEMA);
        assert_eq!(summary["schema_version"], SCHEMA_VERSION);
        assert_eq!(summary["timed_frames"], 3);
        assert_eq!(summary["totals"]["work_ms"], 0.201);
        assert_eq!(summary["totals"]["alloc_bytes"], 1200.0);
        // Functions are ranked by self work; frame-phase rates use the frames phase's calls (not startup's).
        assert_eq!(summary["top_functions"][0]["id"], 1);
        assert_eq!(summary["top_functions"][0]["calls_per_frame"], 2.0);
        assert_eq!(summary["top_functions"][1]["name"], "Instance:FindFirstChild");
        assert_eq!(summary["top_functions"][1]["calls_per_frame"], 4.0);
        // Lines and allocation stacks resolve their function ids.
        assert_eq!(summary["top_lines"][0]["line"], 7);
        assert_eq!(summary["top_lines"][0]["function"], "Update");
        assert_eq!(summary["top_lines"][0]["self_work_ms_per_frame"], 0.6);
        assert_eq!(summary["allocations"]["by_type"][0]["type"], "table storage");
        assert_eq!(summary["allocations"]["top_stacks"][0]["frames"][0]["name"], "Update");
        assert_eq!(summary["allocations"]["top_stacks"][0]["frames"][0]["line"], 7);
        assert_eq!(summary["allocations"]["top_stacks"][0]["frames"][1]["line"], Json::Null);
        // Repeated engine calls and issue_stats' per-frame sites are alerts; plain hot functions are not.
        let kinds: Vec<&str> = summary["alerts"].as_array().unwrap().iter().map(|alert| alert["kind"].as_str().unwrap()).collect();
        assert!(kinds.contains(&"repeated_engine_call"), "{kinds:?}");
        assert!(kinds.contains(&"sort_per_frame"), "{kinds:?}");
        assert!(kinds.contains(&"builtin_per_frame"), "{kinds:?}");
        assert!(!kinds.iter().any(|kind| *kind == "hot_function"), "{kinds:?}");
        let engine = summary["alerts"].as_array().unwrap().iter().find(|alert| alert["kind"] == "repeated_engine_call").unwrap();
        assert_eq!(engine["name"], "Instance:FindFirstChild");
        assert_eq!(engine["calls"], 12);
        assert_eq!(engine["calls_per_frame"], 4.0);
        let sort = summary["alerts"].as_array().unwrap().iter().find(|alert| alert["kind"] == "sort_per_frame").unwrap();
        assert_eq!(sort["name"], "table.sort");
        assert_eq!(sort["function"]["name"], "Update");
        assert_eq!(sort["line"], 7);
        assert_eq!(sort["largest_over_budget_ms"], 0.01);
        let builtin = summary["alerts"].as_array().unwrap().iter().find(|alert| alert["kind"] == "builtin_per_frame").unwrap();
        assert_eq!(builtin["name"], "tostring");
        assert_eq!(builtin["line"], 8);
        assert_eq!(summary["engine_ops"][0]["name"], "Instance:FindFirstChild");
        assert_eq!(summary["warnings"], json!(["a warning"]));
    }

    #[test]
    fn top_limits_each_ranking_and_missing_kinds_stay_objects() {
        let summary = report(&sample(), 1).unwrap();
        assert_eq!(summary["top_functions"].as_array().unwrap().len(), 1);
        assert_eq!(summary["top_lines"].as_array().unwrap().len(), 1);
        assert_eq!(summary["allocations"]["by_type"].as_array().unwrap().len(), 1);
        assert_eq!(summary["alerts"].as_array().unwrap().len(), 1);
        let minimal = report(&json!({"version": 2, "run": {"command": "run", "frames": 2, "fps": 60.0}, "scope": {"phases": []}, "functions": [], "lines": [], "timeline": {"columns": [], "rows": []}}), 5).unwrap();
        assert_eq!(minimal["allocations"], Json::Null);
        assert_eq!(minimal["top_functions"], json!([]));
        assert_eq!(minimal["alerts"], json!([]));
        assert_eq!(minimal["timed_frames"], 2);
        assert!(report(&json!([]), 5).unwrap_err().contains("JSON object"));
    }
}
