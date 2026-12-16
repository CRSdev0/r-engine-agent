//! Structured QA assertions and verdicts (`Context.Pass`, `Context.Fail`,
//! `Context.Unmeasured`, `Context.Assert`).
//!
//! A harness records assertions in its engine's state; `run_done` turns them into `summary.qa`
//! (with loopback sides merged and tagged) and, with `--qa-exit`, a distinct exit code. Assertions
//! are kept apart from `output`, `errors` and the engine's `status`: a run can finish `ok` while
//! `qa.verdict` is `"fail"` or `"unmeasured"`.
//!
//! Values in `expected`, `observed`, `evidence` and `step` are copied at the call and converted to
//! a deterministic JSON subset: null/booleans/finite numbers/UTF-8 strings, array-like tables
//! (`1..n`) and string-keyed tables, Vector2/Vector3, Color3, UDim/UDim2, CFrame, enum items and
//! Instances (their DataModel path). Limits keep a runaway harness from producing an unbounded
//! summary: 32 nested table levels, 4096 values per assertion detail, 64 KiB per string and
//![MAX_ASSERTIONS] assertions per engine.

use std::{rc::Rc, str};

use mlua::prelude::*;
use rbx_dom_weak::types::Variant;
use rustc_hash::FxHashSet;
use serde::Serialize;
use serde_json::{Map, Number, Value as Json, json};

use crate::{Engine, Value};

/// The QA block's schema version.
pub const SCHEMA: u32 = 1;

/// Exit code of a `run` whose engine ended without error but whose QA verdict is not `pass`, when
/// `--qa-exit` was passed.
pub const EXIT_VERDICT: i32 = 3;

const MAX_DEPTH: usize = 32;
const MAX_VALUES: usize = 4096;
const MAX_STRING_BYTES: usize = 64 * 1024;
const MAX_ASSERTIONS: usize = 10_000;

/// One assertion's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    Fail,
    Unmeasured,
}

/// A recorded assertion, with the simulated time and frame it was made at.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Assertion {
    pub id: String,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<Json>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected: Option<Json>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<Json>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Json>,
    pub time: f64,
    pub frame: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
    #[serde(rename = "userId", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
}

/// Assertions recorded on one engine side (also tracks IDs already used on that side), with the
/// scheduler's initial random seed for reproducibility metadata.
#[derive(Default, Debug)]
pub struct Qa {
    pub seed: f64,
    pub assertions: Vec<Assertion>,
    seen: FxHashSet<String>,
}

impl Qa {
    /// An empty QA state recording `seed` as the run's initial random seed.
    pub fn new(seed: f64) -> Qa {
        Qa { seed, ..Qa::default() }
    }
}

/// `Context.Pass` / `Fail` / `Unmeasured` / `Assert`: validate arguments, copy details as JSON and
/// record one assertion on `engine`'s side.
pub fn record(_lua: &Lua, engine: &Rc<Engine>, method: &str, status: Status, id: LuaValue, details: LuaValue) -> LuaResult<()> {
    let id = assertion_id(&id, method)?;
    let mut budget = MAX_VALUES;
    let details = parse_details(engine, method, details, &mut budget)?;
    if status == Status::Unmeasured && details.reason.is_none() {
        return Err(LuaError::runtime(format!("{method}: Unmeasured needs a non-empty reason")));
    }
    let mut state = engine.state.borrow_mut();
    if state.qa.assertions.len() >= MAX_ASSERTIONS {
        return Err(LuaError::runtime(format!("{method}: too many assertions (limit {MAX_ASSERTIONS})")));
    }
    if state.qa.seen.contains(&id) {
        return Err(LuaError::runtime(format!("{method}: duplicate assertion id {id:?}")));
    }
    let time = state.sched.now;
    let frame = state.sched.frame;
    let side = state.output.side.map(str::to_string);
    let user_id = state.output.user_id;
    state.qa.seen.insert(id.clone());
    state.qa.assertions.push(Assertion {
        id,
        status,
        step: details.step,
        expected: details.expected,
        observed: details.observed,
        reason: details.reason,
        evidence: details.evidence,
        time,
        frame,
        side,
        user_id,
    });
    Ok(())
}

/// The summary's `qa` block: assertions from the client (or plain engine), server and any roster
/// clients merged, in deterministic order (simulated time, side, user id, recording order).
pub fn summary(engine: &Rc<Engine>) -> Json {
    let (mut collected, seed): (Vec<Assertion>, f64) = {
        let state = engine.state.borrow();
        (state.qa.assertions.clone(), state.qa.seed)
    };
    if let Some((_, server)) = engine.peer_server() {
        collected.extend(server.state.borrow().qa.assertions.iter().cloned());
    }
    for (_, other) in engine.other_clients() {
        collected.extend(other.state.borrow().qa.assertions.iter().cloned());
    }
    let mut indexed: Vec<(usize, Assertion)> = collected.into_iter().enumerate().collect();
    indexed.sort_by(|(ia, a), (ib, b)| {
        a.time
            .total_cmp(&b.time)
            .then_with(|| side_rank(a.side.as_deref()).cmp(&side_rank(b.side.as_deref())))
            .then_with(|| a.user_id.unwrap_or(i64::MIN).cmp(&b.user_id.unwrap_or(i64::MIN)))
            .then_with(|| ia.cmp(ib))
    });
    let assertions: Vec<Assertion> = indexed.into_iter().map(|(_, assertion)| assertion).collect();
    let passed = assertions.iter().filter(|item| item.status == Status::Pass).count();
    let failed = assertions.iter().filter(|item| item.status == Status::Fail).count();
    let unmeasured = assertions.iter().filter(|item| item.status == Status::Unmeasured).count();
    let total = assertions.len();
    let verdict = if failed > 0 {
        "fail"
    } else if unmeasured > 0 {
        "unmeasured"
    } else if total > 0 {
        "pass"
    } else {
        "none"
    };
    json!({
        "schema": SCHEMA,
        "engineVersion": env!("CARGO_PKG_VERSION"),
        "seed": seed,
        "verdict": verdict,
        "total": total,
        "passed": passed,
        "failed": failed,
        "unmeasured": unmeasured,
        "assertions": assertions,
    })
}

/// A fingerprint of the explicit `--snapshot` files, when any were given: SHA-256 over the
/// concatenated SHA-256 digests of the files in argument order. `--rojo`/`--roots` projects have
/// no fingerprint here (their file set is resolved by the mount, not by this layer).
pub fn place_fingerprint(snapshots: &[String]) -> Option<Json> {
    if snapshots.is_empty() {
        return None;
    }
    let mut combined = Vec::with_capacity(snapshots.len() * 32);
    for path in snapshots {
        let bytes = std::fs::read(path).ok()?;
        combined.extend_from_slice(&crate::lua::modules::sha256(&bytes));
    }
    let digest = crate::lua::modules::sha256(&combined);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Some(json!({
        "source": "snapshots",
        "count": snapshots.len(),
        "sha256": hex,
    }))
}

/// The compact QA fields echoed at the top level of a batch or batch-stream result.
pub fn compact(qa: &Json) -> Json {
    json!({
        "verdict": qa["verdict"],
        "total": qa["total"],
        "passed": qa["passed"],
        "failed": qa["failed"],
        "unmeasured": qa["unmeasured"],
    })
}

/// The stderr status line's QA suffix, empty when no assertion was recorded.
pub fn line_note(qa: &Json) -> String {
    let total = qa["total"].as_u64().unwrap_or(0);
    if total == 0 {
        return String::new();
    }
    let verdict = qa["verdict"].as_str().unwrap_or("none").to_ascii_uppercase();
    format!(
        "; QA: {verdict} ({} pass, {} fail, {} unmeasured)",
        qa["passed"].as_u64().unwrap_or(0),
        qa["failed"].as_u64().unwrap_or(0),
        qa["unmeasured"].as_u64().unwrap_or(0)
    )
}

fn side_rank(side: Option<&str>) -> u8 {
    match side {
        None => 0,
        Some("server") => 1,
        Some("client") => 2,
        Some(_) => 3,
    }
}

fn assertion_id(value: &LuaValue, method: &str) -> LuaResult<String> {
    let LuaValue::String(text) = value else {
        return Err(LuaError::runtime(format!("{method}: id must be a non-empty string")));
    };
    let bytes = text.as_bytes();
    let id = str::from_utf8(&bytes).map_err(|_| LuaError::runtime(format!("{method}: id must be valid UTF-8")))?;
    if id.trim().is_empty() {
        return Err(LuaError::runtime(format!("{method}: id must be a non-empty string")));
    }
    Ok(id.to_string())
}

#[derive(Default)]
struct Details {
    step: Option<Json>,
    expected: Option<Json>,
    observed: Option<Json>,
    evidence: Option<Json>,
    reason: Option<String>,
}

fn parse_details(engine: &Rc<Engine>, method: &str, details: LuaValue, budget: &mut usize) -> LuaResult<Details> {
    let mut parsed = Details::default();
    if details.is_nil() {
        return Ok(parsed);
    }
    let LuaValue::Table(table) = details else {
        return Err(LuaError::runtime(format!("{method}: details must be a table or nil")));
    };
    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair?;
        let LuaValue::String(key) = key else {
            return Err(LuaError::runtime(format!("{method}: details field names must be strings")));
        };
        let key = utf8(&key, method, "details field name")?;
        match key.as_str() {
            "expected" => parsed.expected = Some(json_value(engine, method, "expected", &value, 0, budget)?),
            "observed" => parsed.observed = Some(json_value(engine, method, "observed", &value, 0, budget)?),
            "evidence" => parsed.evidence = Some(json_value(engine, method, "evidence", &value, 0, budget)?),
            "step" => {
                let step = match value {
                    LuaValue::String(text) => Json::String(utf8(&text, method, "step")?),
                    LuaValue::Integer(value) => Json::Number(Number::from(value)),
                    LuaValue::Number(value) if value.is_finite() => {
                        Number::from_f64(value).map(Json::Number).ok_or_else(|| LuaError::runtime(format!("{method}: step must be a string or a finite number")))?
                    }
                    _ => return Err(LuaError::runtime(format!("{method}: step must be a string or a finite number"))),
                };
                parsed.step = Some(step);
            }
            "reason" => {
                let LuaValue::String(text) = value else {
                    return Err(LuaError::runtime(format!("{method}: reason must be a non-empty string")));
                };
                let reason = utf8(&text, method, "reason")?;
                if reason.trim().is_empty() {
                    return Err(LuaError::runtime(format!("{method}: reason must be a non-empty string")));
                }
                parsed.reason = Some(reason);
            }
            other => {
                return Err(LuaError::runtime(format!(
                    "{method}: unknown details field {other:?} (supported: expected, observed, evidence, step, reason)"
                )));
            }
        }
    }
    Ok(parsed)
}

fn utf8(text: &LuaString, method: &str, what: &str) -> LuaResult<String> {
    let bytes = text.as_bytes();
    if bytes.len() > MAX_STRING_BYTES {
        return Err(LuaError::runtime(format!("{method}: {what} is longer than {MAX_STRING_BYTES} bytes")));
    }
    str::from_utf8(&bytes)
        .map(str::to_string)
        .map_err(|_| LuaError::runtime(format!("{method}: {what} must be valid UTF-8")))
}

fn finite_number(value: f64, method: &str, what: &str) -> LuaResult<Json> {
    if !value.is_finite() {
        return Err(LuaError::runtime(format!("{method}: {what} contains a non-finite number")));
    }
    Number::from_f64(value)
        .map(Json::Number)
        .ok_or_else(|| LuaError::runtime(format!("{method}: {what} is not a JSON number")))
}

fn number_array(values: &[f64], method: &str, what: &str) -> LuaResult<Json> {
    let mut array = Vec::with_capacity(values.len());
    for &value in values {
        array.push(finite_number(value, method, what)?);
    }
    Ok(Json::Array(array))
}

fn json_value(engine: &Rc<Engine>, method: &str, what: &str, value: &LuaValue, depth: usize, budget: &mut usize) -> LuaResult<Json> {
    if depth > MAX_DEPTH {
        return Err(LuaError::runtime(format!("{method}: {what} is nested deeper than {MAX_DEPTH} levels")));
    }
    if *budget == 0 {
        return Err(LuaError::runtime(format!("{method}: {what} has more than {MAX_VALUES} values")));
    }
    *budget -= 1;
    Ok(match value {
        LuaValue::Nil => Json::Null,
        LuaValue::Boolean(flag) => Json::Bool(*flag),
        LuaValue::Integer(number) => Json::Number(Number::from(*number)),
        LuaValue::Number(number) => finite_number(*number, method, what)?,
        LuaValue::String(text) => Json::String(utf8(text, method, what)?),
        LuaValue::Vector(vector) => number_array(&[f64::from(vector.x()), f64::from(vector.y()), f64::from(vector.z())], method, what)?,
        LuaValue::Table(table) => table_json(engine, method, what, table, depth, budget)?,
        LuaValue::UserData(_) => userdata_json(engine, method, what, value)?,
        other => {
            return Err(LuaError::runtime(format!("{method}: {what} has an unsupported {} value", other.type_name())));
        }
    })
}

fn table_json(engine: &Rc<Engine>, method: &str, what: &str, table: &LuaTable, depth: usize, budget: &mut usize) -> LuaResult<Json> {
    let mut strings: Vec<(String, LuaValue)> = Vec::new();
    let mut numbers: Vec<(i64, LuaValue)> = Vec::new();
    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair?;
        match key {
            LuaValue::String(key) => {
                if !numbers.is_empty() {
                    return Err(LuaError::runtime(format!("{method}: {what} mixes string and number keys")));
                }
                strings.push((utf8(&key, method, what)?, value));
            }
            LuaValue::Integer(index) => {
                if !strings.is_empty() {
                    return Err(LuaError::runtime(format!("{method}: {what} mixes string and number keys")));
                }
                numbers.push((index, value));
            }
            LuaValue::Number(index) if index.is_finite() && index.fract() == 0.0 && index >= i64::MIN as f64 && index <= i64::MAX as f64 => {
                if !strings.is_empty() {
                    return Err(LuaError::runtime(format!("{method}: {what} mixes string and number keys")));
                }
                numbers.push((index as i64, value));
            }
            _ => {
                return Err(LuaError::runtime(format!(
                    "{method}: {what} table keys must be strings or array indices 1..n"
                )));
            }
        }
    }
    if !strings.is_empty() {
        let mut object = Map::new();
        for (key, value) in strings {
            let converted = json_value(engine, method, what, &value, depth + 1, budget)?;
            object.insert(key, converted);
        }
        return Ok(Json::Object(object));
    }
    if numbers.is_empty() {
        return Ok(Json::Object(Map::new()));
    }
    numbers.sort_by_key(|(index, _)| *index);
    for (position, (index, _)) in numbers.iter().enumerate() {
        if *index != position as i64 + 1 {
            return Err(LuaError::runtime(format!(
                "{method}: {what} array-like table keys must be 1..n (missing or non-positive key)"
            )));
        }
    }
    let mut array = Vec::with_capacity(numbers.len());
    for (_, value) in numbers {
        array.push(json_value(engine, method, what, &value, depth + 1, budget)?);
    }
    Ok(Json::Array(array))
}

fn userdata_json(engine: &Rc<Engine>, method: &str, what: &str, value: &LuaValue) -> LuaResult<Json> {
    if let Some(id) = crate::lua::instance_id(value) {
        let state = engine.state.borrow();
        if state.dom.get(id).is_none() {
            return Err(LuaError::runtime(format!("{method}: {what} contains a removed Instance")));
        }
        return Ok(Json::String(state.dom.full_name(&engine.reflection, id)));
    }
    match crate::lua::convert::from_lua(value) {
        Value::Instance(id) => {
            let state = engine.state.borrow();
            if state.dom.get(id).is_none() {
                return Err(LuaError::runtime(format!("{method}: {what} contains a removed Instance")));
            }
            Ok(Json::String(state.dom.full_name(&engine.reflection, id)))
        }
        Value::EnumItem(item) => Ok(Json::String(engine.reflection.enum_item_path(item))),
        Value::Vector2(vector) => number_array(&[f64::from(vector.x), f64::from(vector.y)], method, what),
        Value::Vector3(vector) => number_array(&[f64::from(vector.x), f64::from(vector.y), f64::from(vector.z)], method, what),
        Value::Color3(color) => number_array(&[f64::from(color.r), f64::from(color.g), f64::from(color.b)], method, what),
        Value::UDim(udim) => Ok(json!({ "scale": finite_number(f64::from(udim.scale), method, what)?, "offset": udim.offset })),
        Value::UDim2(udim2) => Ok(json!({
            "x": { "scale": finite_number(f64::from(udim2.x.scale), method, what)?, "offset": udim2.x.offset },
            "y": { "scale": finite_number(f64::from(udim2.y.scale), method, what)?, "offset": udim2.y.offset },
        })),
        Value::Dom(variant) => match &*variant {
            Variant::CFrame(cframe) => Ok(json!({
                "position": number_array(&[f64::from(cframe.position.x), f64::from(cframe.position.y), f64::from(cframe.position.z)], method, what)?,
                "rotation": [
                    number_array(&[f64::from(cframe.orientation.x.x), f64::from(cframe.orientation.x.y), f64::from(cframe.orientation.x.z)], method, what)?,
                    number_array(&[f64::from(cframe.orientation.y.x), f64::from(cframe.orientation.y.y), f64::from(cframe.orientation.y.z)], method, what)?,
                    number_array(&[f64::from(cframe.orientation.z.x), f64::from(cframe.orientation.z.y), f64::from(cframe.orientation.z.z)], method, what)?,
                ],
            })),
            _ => Err(LuaError::runtime(format!("{method}: {what} has a value type that cannot be recorded (supported: nil, booleans, finite numbers, UTF-8 strings, tables, Vector2/Vector3, Color3, UDim/UDim2, CFrame, enum items and Instances)"))),
        },
        _ => Err(LuaError::runtime(format!(
            "{method}: {what} has a value type that cannot be recorded (supported: nil, booleans, finite numbers, UTF-8 strings, tables, Vector2/Vector3, Color3, UDim/UDim2, CFrame, enum items and Instances)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_fingerprint_hashes_snapshot_files_deterministically() {
        assert!(place_fingerprint(&[]).is_none());
        let dir = std::env::temp_dir().join(format!(
            "r-engine-qa-place-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("a.rbxlx");
        let second = dir.join("b.rbxlx");
        std::fs::write(&first, b"<roblox>one</roblox>").unwrap();
        std::fs::write(&second, b"<roblox>two</roblox>").unwrap();
        let paths = [first.to_string_lossy().into_owned(), second.to_string_lossy().into_owned()];
        let one = place_fingerprint(&paths).unwrap();
        assert_eq!(one["source"], "snapshots");
        assert_eq!(one["count"], 2);
        let digest = one["sha256"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
        assert_eq!(place_fingerprint(&paths).unwrap(), one);
        // (order is the argument order; changing a byte changes the fingerprint)
        let reversed = place_fingerprint(&[paths[1].clone(), paths[0].clone()]).unwrap();
        assert_ne!(reversed["sha256"], one["sha256"]);
        std::fs::write(&second, b"<roblox>changed</roblox>").unwrap();
        assert_ne!(place_fingerprint(&paths).unwrap()["sha256"], one["sha256"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
