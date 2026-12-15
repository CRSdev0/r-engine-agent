//! A profile directory as the viewer reads it: `profile.json` (typed: every field the views use, each optional so a
//! profile from an older r-engine, or of fewer kinds, loads), the folded stacks the JSON leaves out (`time.folded`,
//! `alloc.folded`, `alloc.counts.folded`, `heap.folded`, `counters.<name>.folded`) and `boundary.json`.
//!
//! Nothing here is computed beyond indexing: the figures are the profile's own.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use rustc_hash::FxHashMap;
use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Run {
    pub command: String,
    pub status: String,
    pub harness: Option<String>,
    /// The harness file's contents hashed (two copies of one harness in other folders are the same harness)
    pub harness_hash: Option<String>,
    pub frames: u64,
    pub seconds: f64,
    pub fps: f64,
    pub elapsed: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Mark {
    pub phase: String,
    pub frame: u64,
    pub seconds: f64,
    pub work_ms: f64,
    /// What the scripts had asked the engine to do so far, each count by name (r-engine 64fb6e6: cloned, created,
    /// destroyed, entered, writes, changed, geometry, toggles, pivots, bulk_moved, emits, queries)
    pub engine: Option<BTreeMap<String, f64>>,
}

/// A function's figures (self or total)
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Figures {
    pub insns: f64,
    pub work_ms: f64,
    pub time_ms: f64,
    pub alloc_bytes: f64,
    pub allocs: f64,
    /// Of `work_ms`, the cold and first-use charges (the work clock's split; absent where the profile does not split them)
    pub cold_work_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RawFunction {
    pub id: i64,
    pub key: String,
    pub name: String,
    pub module: Option<String>,
    pub line: Option<i64>,
    pub last_line: Option<i64>,
    /// Its compiled code and its text hashed: what pairs it across an edit that moved it (r-engine's report.rs)
    pub code_hash: Option<String>,
    pub source_hash: Option<String>,
    pub kind: String,
    pub native: bool,
    pub native_entries: u64,
    pub native_work_ms: f64,
    pub calls: u64,
    #[serde(rename = "self")]
    pub own: Figures,
    pub total: Figures,
    /// The harness's own code (its module under ReplicatedStorage.RInterfaceFixtures); absent before r-engine c692e40
    pub harness: Option<bool>,
    /// r-engine's own code (its r-interface.* and r-engine.* chunks, a what-if run's harness), never the game's or a user's harness (a
    /// newer r-engine's)
    pub tool: Option<bool>,
    /// The module's short name, qualified where two would read the same (a newer r-engine's)
    pub short: Option<String>,
    /// Per phase, by name: self and total work, calls, self instructions, and the self work done for the harness
    pub phases: Option<BTreeMap<String, PhaseFigures>>,
}

/// A function's figures in one phase (profile.json `functions[].phases`)
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
pub struct PhaseFigures {
    pub self_work_ms: f64,
    pub total_work_ms: f64,
    pub calls: f64,
    pub insns: f64,
    /// The part of the self work done for the harness's code: all of a harness function's, and a C function's, the
    /// engine's Luau's or mlua's helpers' when the harness called them
    pub harness_self_work_ms: f64,
    /// Of the self work, the cold and first-use charges (the work clock's split; absent where the profile does not split them)
    pub cold_work_ms: Option<f64>,
    /// Cold charges paid for the harness, on the same side as `harness_self_work_ms`.
    pub harness_cold_work_ms: Option<f64>,
}

/// The phases the profile's summary reports (`--profile-phase`; by default steady when the run marked one, else every
/// phase), and each side's self work in them (profile.json `scope`)
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RawScope {
    pub phases: Vec<String>,
    pub game_self_ms: f64,
    pub harness_self_ms: f64,
    pub harness_folder: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RawLine {
    pub function: i64,
    pub line: i64,
    pub insns: f64,
    pub work_ms: f64,
    pub total_work_ms: f64,
    pub total_insns: f64,
    pub time_ms: f64,
    pub total_time_ms: f64,
    /// (not read: a line's allocations here add its own to what its calls allocated, and count the allocating line
    /// twice; the views take a line's own allocations from the allocation stacks, sites.rs)
    pub alloc_bytes: f64,
    pub allocs: f64,
    pub ops: BTreeMap<String, u64>,
    /// Its figures per phase, by name (a newer r-engine's; before, a line's figures were the whole run's)
    pub phases: Option<BTreeMap<String, LinePhase>>,
}

/// A line's figures in one phase (profile.json `lines[].phases`)
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LinePhase {
    pub work_ms: f64,
    pub total_work_ms: f64,
    pub insns: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Edge {
    pub caller: i64,
    pub callee: i64,
    pub calls: u64,
    pub work_ms: f64,
    pub insns: f64,
}

/// A call-tree row: `[parent, function, calls, self work us, self instructions, label]`; older builds appended the calling line.
/// `line` (a newer r-engine's) is the calling function's line of the call, -1 when not known
#[derive(Clone, Debug, Default, Deserialize)]
pub struct TreeNode(pub i64, pub i64, pub u64, pub f64, pub f64, #[serde(default)] pub Option<String>, #[serde(default)] pub Option<i64>);

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Opcode {
    pub op: String,
    pub count: u64,
    pub work_ms: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct NativeFunction {
    pub name: String,
    pub module: String,
    pub line: i64,
    pub entries: u64,
    pub work_ms: f64,
}

/// The work clock's price of one count of what an issue prices (ns), profile.json `work.prices`
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Prices {
    pub object_ns: f64,
    pub stored_byte_ns: f64,
    pub rehashed_key_ns: f64,
    /// A byte the scripts' work allocated, and the collector's work for it (a newer work clock's; 0 where not priced)
    pub allocated_byte_ns: f64,
    pub collector_byte_ns: f64,
    pub c_call_ns: f64,
    pub sort_compare_ns: f64,
    pub sort_call_ns: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Work {
    pub total_ms: f64,
    pub outside_instructions_ms: f64,
    pub per_second_ms: f64,
    pub per_frame_ms: f64,
    pub fidelity: String,
    pub script_insns: f64,
    pub engine_insns: f64,
    pub native_functions: Vec<NativeFunction>,
    pub opcodes: Vec<Opcode>,
    /// C functions are recorded by name at their call sites, whether or not Luau runs under them (a newer r-engine's): a
    /// `table.sort` with no comparator is a node of the call tree, and no C function in it means none was called
    pub c_calls: bool,
    /// A Luau function a C function calls (a sort's comparator) counts a call per entry from C, not one per C call
    pub c_invocations: bool,
    pub prices: Option<Prices>,
    /// What the collector's work added to the work clock (a newer r-engine's), already in every work figure
    pub collector_ms: Option<f64>,
    /// The units the run's clock ran in (a newer r-engine's): a phone run's work figures are desktop prices times `scale`
    pub units: Option<Units>,
}

/// The work clock's units (profile.json `work.units`): the device it priced for and what it multiplied desktop prices by.
/// The profile's work figures are in them already; a price in ns (`work.prices`, boundary.json's costs) is a desktop one
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Units {
    pub device: String,
    pub scale: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CacheKind {
    pub kind: String,
    /// The counts profiles had before the outcomes (a version 1 profile's only ones)
    pub hits: f64,
    pub misses: f64,
    pub slow: f64,
    pub other: f64,
    /// What each lookup did as the interpreter ran it, by outcome (version 2)
    pub outcomes: BTreeMap<String, f64>,
    /// The work clock's charge at the sites past their dispatch, and the uncharged outcomes' work at the committed prices, in
    /// microseconds a frame of the reported phases (version 2)
    pub charged_work_us_per_frame: f64,
    pub extra_work_us_per_frame: f64,
}

/// The lookups a table serves (every outcome but not_table) and the hits among them: one definition, as r-engine's summary and
/// `r-engine profile diff` read it; a profile before the outcomes counts hits, misses and slow paths
fn lookups_and_hits(outcomes: &BTreeMap<String, f64>, legacy: (f64, f64, f64)) -> (f64, f64) {
    if outcomes.is_empty() {
        let (hits, misses, slow) = legacy;
        return (hits + misses + slow, hits);
    }
    let all: f64 = outcomes.values().sum();
    (all - outcomes.get("not_table").copied().unwrap_or(0.0), outcomes.get("hit").copied().unwrap_or(0.0))
}

impl CacheKind {
    /// The lookups a table serves
    pub fn lookups(&self) -> f64 {
        lookups_and_hits(&self.outcomes, (self.hits, self.misses, self.slow)).0
    }

    /// The hits among them
    pub fn hit_count(&self) -> f64 {
        lookups_and_hits(&self.outcomes, (self.hits, self.misses, self.slow)).1
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CacheSite {
    pub nodes: Option<Vec<CacheContext>>,
    pub node: Option<usize>,
    pub function: i64,
    pub line: i64,
    pub pc: i64,
    pub op: String,
    /// The counts profiles had before the outcomes (a version 1 profile's only ones)
    pub hits: f64,
    pub misses: f64,
    pub slow: f64,
    pub other: f64,
    /// The outcomes by what happened (a newer r-engine's): hit, repredicted, absent, inserted, rehashed, metatable_table,
    /// metatable_function, unsafe_env, not_table, readonly
    pub outcomes: Option<BTreeMap<String, f64>>,
    /// For `metatable_table` lookups: how many walked each metatable depth (the depth as the key)
    pub depth: BTreeMap<String, f64>,
    /// The measured host time its outcomes other than a hit cost over the run and a frame (us; not the work clock)
    pub extra_us: Option<f64>,
    pub extra_us_per_frame: Option<f64>,
    /// A newer r-engine's (profile.json version 2), in the reported phases and a frame of them (us): what the outcomes the work
    /// clock does not charge cost over hits at the committed prices (another slot, an absent key, an insert with room, a
    /// metatable walk, an `__index` function's call), beyond its work; and what it charged at the site past its dispatch
    /// (a rehash, a looked-up import, its first touch of a table in a frame), part of the function's work
    pub extra_work_us: Option<f64>,
    pub extra_work_us_per_frame: Option<f64>,
    pub charged_work_us: Option<f64>,
    pub charged_work_us_per_frame: Option<f64>,
    /// How the charge splits (a newer r-engine's, in the reported phases, us): the part for a table's first touch in a frame,
    /// which a fix keeps paying; the part for the outcomes themselves; and, for a rehash, what building the table at its
    /// final size costs instead (`presized_us`), which a fix also keeps paying. A profile without the split leaves them None
    pub first_touch_us: Option<f64>,
    pub outcome_charged_us: Option<f64>,
    pub presized_us: Option<f64>,
    /// The cache's kind (`table key slot`, ...): the key into `luau_caches.prices.kinds`
    pub kind: String,
    /// The outcomes whose prices are within their noise, left out of `extra_work_us`
    pub within_noise: Option<f64>,
    /// The constant it looks up (a key, a method, a global, an import path), and whether it is in the harness's own code
    /// (a newer r-engine's)
    pub key: Option<String>,
    pub harness: Option<bool>,
    pub tool: Option<bool>,
}

/// What a cache outcome means and what removes it (profile.json `luau_caches.outcome_info`, a newer r-engine's)
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct OutcomeInfo {
    pub meaning: String,
    pub advice: String,
}

impl CacheSite {
    pub fn lookups(&self) -> f64 {
        match &self.outcomes {
            Some(outcomes) => lookups_and_hits(outcomes, (self.hits, self.misses, self.slow)).0,
            None => self.hits + self.misses + self.slow,
        }
    }

    pub fn hit_count(&self) -> f64 {
        match &self.outcomes {
            Some(outcomes) => lookups_and_hits(outcomes, (self.hits, self.misses, self.slow)).1,
            None => self.hits,
        }
    }

    /// Absent and inserted outcomes miss too; a type's own handler and a read-only error are apart.
    pub fn missed(&self) -> f64 {
        match self.outcomes.as_ref().filter(|outcomes| !outcomes.is_empty()) {
            Some(outcomes) => outcomes.iter().filter(|(name, _)| !matches!(name.as_str(), "hit" | "not_table" | "readonly")).map(|(_, count)| count).sum(),
            None => self.misses + self.slow,
        }
    }

    pub fn runs(&self) -> f64 {
        match self.outcomes.as_ref().filter(|outcomes| !outcomes.is_empty()) {
            Some(outcomes) => outcomes.values().sum(),
            None => self.hits + self.misses + self.slow + self.other,
        }
    }

    pub fn commonest_miss(&self) -> Option<(&str, f64)> {
        self.outcomes.as_ref()?.iter().filter(|(name, n)| !matches!(name.as_str(), "hit" | "not_table" | "readonly") && **n > 0.0)
            .max_by(|a, b| a.1.total_cmp(b.1).then(b.0.cmp(a.0))).map(|(name, n)| (name.as_str(), *n))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LuauCaches {
    pub by_kind: Vec<CacheKind>,
    pub sites: Vec<CacheSite>,
    pub outcome_info: BTreeMap<String, OutcomeInfo>,
    /// The committed prices of the outcomes and of a declined builtin call (a newer r-engine's, version 2)
    pub prices: Option<CachePrices>,
}

/// profile.json `luau_caches.prices`: `clock` "work" when the prices are the work clock's, in its units (each site's
/// charged and uncharged figures come priced with them)
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CachePrices {
    /// Each cache kind's outcomes, saying which the work clock already charged
    pub kinds: BTreeMap<String, CachePriceKind>,
    pub clock: Option<String>,
    pub units: String,
}

/// One cache kind's outcome prices: the VM declares which outcomes the work clock already charged
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CachePriceKind {
    pub outcomes: BTreeMap<String, CacheOutcomePrice>,
    /// The price of a `metatable_table` lookup by how deep its walk went (the depth as the key)
    pub metatable_depths: BTreeMap<String, CacheOutcomePrice>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CacheOutcomePrice {
    /// The work clock already charges the outcome, so it is not extra work
    pub charged: bool,
    /// The price is within its measurement noise, so it is left out of sums
    pub within_noise: bool,
    /// The committed price over a hit (ns)
    pub ns: Option<f64>,
    /// The calibration's lowest and highest price over a hit (ns): the spread of the estimate, not a clock charge
    pub low_ns: Option<f64>,
    pub high_ns: Option<f64>,
}

/// The charged outcomes of a cache site in one exact calling context.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CacheContext {
    pub node: usize,
    pub outcomes: Option<BTreeMap<String, f64>>,
    pub charged_work_us: Option<f64>,
    pub first_touch_us: Option<f64>,
    pub outcome_charged_us: Option<f64>,
    pub presized_us: Option<f64>,
    pub extra_work_us: Option<f64>,
}

/// A builtin's call site (profile.json `builtins[].sites`)
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct BuiltinSite {
    /// An independently measured replacement, including its source setup. Opcode-only rules are not exact.
    pub fix_cost_exact: bool,
    /// Last instruction of the declined call's fallback, inclusive.
    pub fallback_end_pc: Option<usize>,
    pub fix_unpriced: Option<String>,
    pub fix_instructions_us: Option<f64>,
    pub fix_cold_us: Option<f64>,
    pub nodes: Option<Vec<BuiltinContext>>,
    pub pc: usize,
    pub node: Option<usize>,
    pub fast_equivalent_us: Option<f64>,
    pub decline_charged_us: Option<f64>,
    pub function: i64,
    pub line: i64,
    pub calls: f64,
    pub fast: f64,
    pub declines: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct BuiltinContext {
    pub fix_instructions_us: Option<f64>,
    pub node: usize,
    pub calls: f64,
    pub fast: f64,
    pub declines: BTreeMap<String, f64>,
    pub decline_charged_us: Option<f64>,
    pub fast_equivalent_us: Option<f64>,
}

impl BuiltinSite {
    /// One record for each calling context of the site. A context inherits the site's location and its fix's unpriced note,
    /// never its aggregate amounts; a site without contexts is its own only one.
    pub fn contexts(&self) -> Vec<Self> {
        let Some(contexts) = &self.nodes else { return vec![self.clone()] };
        let mut records = Vec::new();
        for context in contexts {
            records.push(Self {
                fix_cost_exact: self.fix_cost_exact,
                fallback_end_pc: self.fallback_end_pc,
                nodes: None,
                node: Some(context.node),
                function: self.function,
                pc: self.pc,
                line: self.line,
                fix_instructions_us: context.fix_instructions_us,
                // (the cold code is the whole prototype's, not any one context's)
                fix_cold_us: None,
                fix_unpriced: self.fix_unpriced.clone(),
                calls: context.calls,
                fast: context.fast,
                declines: context.declines.clone(),
                decline_charged_us: context.decline_charged_us,
                fast_equivalent_us: context.fast_equivalent_us,
            });
        }
        records
    }
}

/// A builtin's calls and the times its fast path turned them down (profile.json `builtins`, a newer r-engine's)
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Builtin {
    pub fast_equivalent_us: Option<f64>,
    pub name: String,
    pub calls: f64,
    pub fast: f64,
    /// Declines by reason (args, types, results, gc_debt, unsafe_env, values)
    pub declines: BTreeMap<String, f64>,
    /// The measured host time one declined call costs over a fast one (ns), None when not calibrated
    pub decline_extra_ns: Option<f64>,
    /// A newer r-engine's (version 2): what the work clock charged a declined call (ns) and the declines in the reported phases
    /// (us): part of the work of the functions that made them
    pub decline_charged_ns: Option<f64>,
    pub decline_charged_us: Option<f64>,
    /// Its call sites (a newer r-engine's): the function and line, and their declines by reason
    pub sites: Vec<BuiltinSite>,
    /// For a reason an equivalent call avoids: what to write instead
    pub advice: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Time {
    pub sampled_ms: f64,
    /// What a sample weighs: "thread CPU" (the run thread's CPU time, a newer r-engine's) or "wall"
    pub weight: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct TypeAmount {
    #[serde(rename = "type")]
    pub ty: String,
    pub group: String,
    pub bytes: f64,
    pub count: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct StackAmount {
    /// (function id, line), innermost first
    pub frames: Option<Vec<(i64, i64)>>,
    #[serde(rename = "type")]
    pub ty: String,
    pub bytes: f64,
    pub count: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Alloc {
    pub bytes: f64,
    pub objects: f64,
    pub step: f64,
    pub by_type: Vec<TypeAmount>,
    pub by_stack: Vec<StackAmount>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CountBytes {
    pub count: f64,
    pub bytes: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Unswept {
    pub count: f64,
    pub bytes: f64,
    pub by_type: Vec<TypeAmount>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Held {
    #[serde(rename = "type")]
    pub ty: String,
    pub name: String,
    pub size: f64,
    pub retained: f64,
    pub path: String,
    pub stack: Option<Vec<(i64, i64)>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub label: String,
    pub frame: u64,
    pub seconds: f64,
    pub gcinfo_kb: f64,
    pub total_bytes: f64,
    pub objects: f64,
    pub object_bytes: f64,
    pub reachable: Option<CountBytes>,
    pub unswept: Option<Unswept>,
    /// Profiles from before reachable memory was counted apart
    pub unreachable: Option<CountBytes>,
    pub by_type: Vec<TypeAmount>,
    pub allocated_since: CountBytes,
    pub biggest: Vec<Held>,
    pub by_stack: Vec<StackAmount>,
    /// Fields a newer r-engine adds (table shapes and the like), read by name where the views know them
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Snapshot {
    /// (reachable bytes, reachable objects, garbage not swept yet in bytes): an older profile counted its walk's
    /// unreachable objects apart, and its reachable heap is the rest
    pub fn split(&self) -> (f64, f64, f64) {
        if let Some(reachable) = self.reachable {
            return (reachable.bytes, reachable.count, self.unswept.as_ref().map_or(0.0, |u| u.bytes));
        }
        let unreachable = self.unreachable.unwrap_or_default();
        (self.object_bytes - unreachable.bytes, self.objects - unreachable.count, unreachable.bytes)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct GcState {
    pub state: String,
    pub steps: f64,
    pub ms: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Gc {
    pub cycles: f64,
    pub steps: f64,
    pub freed: f64,
    pub ms: f64,
    pub by_state: Vec<GcState>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Heap {
    pub snapshots: Vec<Snapshot>,
    pub gc: Gc,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Emulator {
    pub caches: Vec<REngineCache>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct REngineCache {
    pub name: String,
    pub about: String,
    pub hits: f64,
    pub misses: f64,
    pub evictions: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(from = "(i64, f64, usize, f64, i64)")]
pub struct FunctionStats {
    pub function: i64,
    pub total_us: f64,
    pub active: usize,
    pub largest_us: f64,
    pub frame: i64,
}

impl From<(i64, f64, usize, f64, i64)> for FunctionStats {
    fn from((function, total_us, active, largest_us, frame): (i64, f64, usize, f64, i64)) -> Self {
        Self { function, total_us, active, largest_us, frame }
    }
}

/// A table of rows by named columns (the timeline, the counters' frames)
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Columns {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    /// The timeline's: each row's script functions with a microsecond of work or more, heaviest first, flat: `[function
    /// id, work us, id, us, ...]` (a function's own instructions' and the C functions' it called; its side is its own)
    pub functions: Option<Vec<Vec<f64>>>,
    /// A newer r-engine's frame histories, run-encoded: for each function `[id, first row, row count, work us, first row, ...]`,
    /// equal work in consecutive rows stored once. Only functions the issue list can use are kept
    pub function_runs: Option<Vec<Vec<f64>>>,
    pub function_stats: Vec<FunctionStats>,
    /// Each issue's frame summary, written from every frame before the frame detail is dropped
    pub issue_stats: Vec<IssueStats>,
    pub node_frames: Vec<Vec<f64>>,
    pub site_frames: Vec<SiteFrame>,
    pub replacement_frames: Vec<(usize, String, f64)>,
    /// Cold-code prototypes only: [function, node, first frame, last frame, ...], inclusive ranges.
    pub function_contexts: Vec<Vec<i64>>,
}

/// One issue's summary over every frame of the reported phases: its key, the frames it was active in, its largest frame
/// (us) and that frame's number, and its largest own work in a frame over the budget (us).
#[derive(Clone, Debug, Deserialize)]
#[serde(from = "(String, usize, f64, i64, f64)")]
pub struct IssueStats {
    pub key: String,
    pub active: usize,
    pub largest_us: f64,
    pub frame: i64,
    pub over_budget_us: f64,
}

impl From<(String, usize, f64, i64, f64)> for IssueStats {
    fn from((key, active, largest_us, frame, over_budget_us): (String, usize, f64, i64, f64)) -> Self {
        Self { key, active, largest_us, frame, over_budget_us }
    }
}

/// Net site savings on a heavy frame: row, kind, function id, pc, context node, us.
#[derive(Clone, Debug, Deserialize)]
#[serde(from = "(usize, String, i64, i64, usize, f64)")]
pub struct SiteFrame {
    pub row: usize,
    pub kind: String,
    pub function: i64,
    pub pc: i64,
    pub node: usize,
    pub saving_us: f64,
}
impl From<(usize, String, i64, i64, usize, f64)> for SiteFrame {
    fn from((row, kind, function, pc, node, saving_us): (usize, String, i64, i64, usize, f64)) -> Self {
        Self { row, kind, function, pc, node, saving_us }
    }
}

/// A timeline row's `functions` as (function id, work ms)
pub fn function_cells(cells: &[f64]) -> Vec<(i64, f64)> {
    cells.as_chunks::<2>().0.iter().map(|[id, us]| (*id as i64, us / 1e3)).collect()
}

/// The numbers in one run of a function's `function_runs` history: first row, row count, work us
const NUMBERS_IN_RUN: usize = 3;

impl Columns {
    /// Each row's script functions as (function id, work ms), from whichever history the profile holds: the run-encoded
    /// `function_runs` of a newer r-engine, else the older flat `functions`. None for a profile with neither
    pub fn function_rows(&self) -> Option<Vec<Vec<(i64, f64)>>> {
        if let Some(runs) = &self.function_runs {
            return Some(self.expand_function_runs(runs));
        }
        let flat_rows = self.functions.as_ref()?;
        Some(flat_rows.iter().map(|cells| function_cells(cells)).collect())
    }

    /// Spreads `function_runs` back out to one list of (function id, work ms) for each row. A run that reaches past the
    /// last row is cut to it
    fn expand_function_runs(&self, runs: &[Vec<f64>]) -> Vec<Vec<(i64, f64)>> {
        let row_count = self.rows.len();
        let mut rows = vec![Vec::new(); row_count];
        for function in runs {
            // a function is `[id, first row, row count, work us, first row, row count, work us, ...]`
            let Some((&id, runs_of_function)) = function.split_first() else { continue };
            let id = id as i64;
            let (function_runs, _unfinished_run) = runs_of_function.as_chunks::<NUMBERS_IN_RUN>();
            for &[first_row, row_span, work_us] in function_runs {
                let first = (first_row.max(0.0) as usize).min(row_count);
                let end = first.saturating_add(row_span.max(0.0) as usize).min(row_count);
                for row in &mut rows[first..end] {
                    row.push((id, work_us / 1e3));
                }
            }
        }
        rows
    }

    pub fn index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|column| column == name)
    }

    /// A column's values, row by row (0 where a row lacks it); None for a column no row has a figure in (a run a profiling kind
    /// slowed has no host time a frame: its host_ms are null, never 0)
    pub fn values(&self, name: &str) -> Option<Vec<f64>> {
        let index = self.index(name)?;
        if self.rows.iter().all(|row| row.get(index).is_none_or(serde_json::Value::is_null)) {
            return None;
        }
        Some(self.rows.iter().map(|row| row.get(index).and_then(serde_json::Value::as_f64).unwrap_or(0.0)).collect())
    }

    pub fn value(&self, row: usize, name: &str) -> Option<f64> {
        let index = self.index(name)?;
        self.rows.get(row)?.get(index)?.as_f64()
    }

    /// Whether a column has no value in any row (a newer r-engine writes null where a kind's slowing makes a figure the
    /// run's no longer)
    pub fn all_null(&self, name: &str) -> bool {
        self.index(name).is_some_and(|index| self.rows.iter().all(|row| row.get(index).is_none_or(serde_json::Value::is_null)))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CounterRun {
    pub counts: BTreeMap<String, f64>,
    pub rates: BTreeMap<String, f64>,
    pub seconds: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CounterFunction {
    pub id: i64,
    pub key: String,
    pub name: String,
    #[serde(rename = "self")]
    pub own: BTreeMap<String, f64>,
    pub total: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CounterLine {
    pub function: i64,
    pub line: i64,
    #[serde(rename = "self")]
    pub own: BTreeMap<String, f64>,
    pub total: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Counters {
    pub source: String,
    pub names: Vec<String>,
    /// What each counter counts (a profile from before the field: none)
    pub about: Vec<Option<String>>,
    pub error: Option<String>,
    pub notes: Vec<String>,
    /// Seconds captured before the service reached its slice limit
    pub cut_short: Option<f64>,
    /// How counts reached functions: `{"method": "calls", "version": 2, ...}` from readings around sampled calls (a
    /// line's figures are then what the calls made from it cost; no version: one call drawn of each run of calls, and
    /// threads' switches not read); none for a profile from before, whose stacks are 1 ms samples'
    pub attribution: Option<serde_json::Value>,
    pub run: CounterRun,
    pub frames: Columns,
    pub functions: Vec<CounterFunction>,
    pub lines: Vec<CounterLine>,
}

impl Counters {
    /// Old counter names as the names they have now (hw_counters::OLD_NAMES): a profile from before the fill counters
    /// were named for what they count opens with the names a new one has, so the views, the metric switch and a diff
    /// between the two match them
    pub fn normalize(&mut self) {
        let renamed = |name: &str| crate::hw_counters::canonical(name).to_string();
        let map = |map: &mut BTreeMap<String, f64>| *map = std::mem::take(map).into_iter().map(|(name, value)| (renamed(&name), value)).collect();
        for name in &mut self.names {
            *name = renamed(name);
        }
        map(&mut self.run.counts);
        for column in &mut self.frames.columns {
            *column = renamed(column);
        }
        for row in &mut self.functions {
            map(&mut row.own);
            map(&mut row.total);
        }
        for row in &mut self.lines {
            map(&mut row.own);
            map(&mut row.total);
        }
    }

    /// Whether counts reached functions from readings around sampled calls (a line's figures then being its calls')
    pub fn by_calls(&self) -> bool {
        self.attribution.as_ref().is_some_and(|attribution| attribution["method"] == "calls")
    }

    /// How counts reached functions, in words (the Compare view says when two profiles differ)
    pub fn attribution_text(&self) -> &'static str {
        let attribution = self.attribution.as_ref();
        match (attribution.and_then(|a| a["method"].as_str()), attribution.and_then(|a| a["version"].as_u64())) {
            (Some("calls"), Some(2..)) => "readings around sampled calls, each drawn on its own, and where threads switch",
            (Some("calls"), _) => "readings around sampled calls, one drawn of each run of calls, threads' switches not read",
            _ => "1 ms samples, each booked to the stack the next reading found",
        }
    }

    /// What a counter counts, one line
    pub fn about_of(&self, index: usize) -> Option<String> {
        self.about.get(index).cloned().flatten().or_else(|| self.names.get(index).and_then(|name| crate::hw_counters::known(name)).map(|known| known.about.to_string()))
    }

    /// The derived figures of a function's or a stretch's counts, in `names` order (hw_counters::figures)
    pub fn figures(&self, counts: &[f64]) -> Vec<crate::hw_counters::Figure> {
        crate::hw_counters::figures(&self.names, counts)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Listing {
    pub path: String,
    pub lines: Vec<(i64, String)>,
}

/// profile.json
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Raw {
    pub version: u32,
    pub tool: String,
    pub kinds: Vec<String>,
    pub run: Run,
    pub phases: Vec<String>,
    pub marks: Vec<Mark>,
    pub warnings: Vec<String>,
    pub functions: Vec<RawFunction>,
    pub lines: Vec<RawLine>,
    pub edges: Vec<Edge>,
    pub tree: Vec<TreeNode>,
    /// Calling lines parallel to the six-element tree rows.
    #[serde(default)]
    pub tree_lines: Vec<Option<i64>>,
    pub work: Option<Work>,
    pub luau_caches: Option<LuauCaches>,
    pub time: Option<Time>,
    pub alloc: Option<Alloc>,
    pub heap: Option<Heap>,
    pub r_engine_caches: Option<Vec<REngineCache>>,
    /// r-engine's own caches in a newer profile (`emulator.caches`; read into `r_engine_caches`)
    pub emulator: Option<Emulator>,
    pub timeline: Option<Columns>,
    pub cpu: Option<serde_json::Value>,
    pub counters: Option<Counters>,
    pub builtins: Option<Vec<Builtin>>,
    pub phase_timing: Option<String>,
    pub boundary: Option<String>,
    pub listings: BTreeMap<String, Listing>,
    pub source_hashes: BTreeMap<String, String>,
    pub summary: String,
    pub scope: Option<RawScope>,
    /// The run's end, with the counts so far as a mark carries them
    pub end: Option<Mark>,
}

/// boundary.json: a crossing site (a Luau line reading, writing or calling an engine member)
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct BoundarySite {
    pub script: String,
    pub function: String,
    pub line: i64,
    pub kind: String,
    pub member: String,
    pub count: f64,
    pub per_s: f64,
    pub cost_ms_per_s: f64,
    pub unchanged_writes: f64,
    pub repeat_reads: f64,
    pub repeat_reads_per_s: f64,
    /// A newer r-engine's split of the repeats (a read that saw the value an earlier read in the frame saw): in the same call,
    /// in a later call of the same function (`repeat_reads` is the two), and in another function (not in `repeat_reads`)
    pub repeat_same_call: Option<f64>,
    pub repeat_later_call: Option<f64>,
    pub repeat_other_function: Option<f64>,
    /// What the work clock charged the repeat reads and the unchanged writes themselves, ms over the phase (a newer
    /// r-engine's): a site's first read in a frame takes the frame's cold charge, which a kept value keeps
    pub repeat_cost_ms: Option<f64>,
    pub unchanged_cost_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct BoundaryMember {
    pub member: String,
    pub kind: String,
    pub count: f64,
    pub per_s: f64,
    pub cost_ms_per_s: f64,
    pub call_sites: f64,
    pub reads_per_frame: f64,
    pub distinct_per_frame: f64,
    pub same_function_repeats_per_frame: f64,
    pub cross_function_repeats_per_frame: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Boundary {
    pub phase: String,
    pub emulated_seconds: f64,
    pub frames: f64,
    pub crossings: f64,
    pub crossings_per_s: f64,
    pub cost_ms_per_s: f64,
    pub by_site_count: Vec<BoundarySite>,
    pub by_site_cost: Vec<BoundarySite>,
    pub by_member: Vec<BoundaryMember>,
    pub repeat_reads: Vec<BoundarySite>,
    /// Every site with writes that changed nothing, most first (a newer r-engine's; before, only the site tables had them)
    pub unchanged_writes: Vec<BoundarySite>,
}

/// What a function is
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// A script's Luau: what the game or the harness runs
    Script,
    /// The engine's own Luau (prelude, services): not charged as a script's work
    Engine,
    /// A C function (the VM's libraries, the engine's API)
    C,
    /// An engine step outside Luau (Animator, joints, physics) or counts no Luau stack took
    Step,
}

/// A function as the views name it
#[derive(Clone, Debug)]
pub struct Func {
    pub id: i64,
    pub key: String,
    /// `layout`, `anonymous`, `insert [C]`, `(r-engine engine step: physics)`
    pub name: String,
    /// The chunk's module name (`ReplicatedStorage.Interface.Grid`), empty for C functions
    pub module: String,
    /// The module's last segment (`Grid`)
    pub short: String,
    pub line: i64,
    pub last_line: i64,
    /// Its compiled code's hash and its text's (None from an r-engine before them, and for C functions)
    pub code_hash: Option<String>,
    pub source_hash: Option<String>,
    pub kind: Kind,
    pub native: bool,
    pub calls: u64,
    pub own: Figures,
    pub total: Figures,
    /// The harness's own code: a Luau function whose module is under [`HARNESS_FOLDER`] (a C function, the engine's
    /// Luau and mlua's helpers are never the harness's themselves: their work goes with their caller's side)
    pub harness: bool,
    /// r-engine's own code: profile.json's `tool`, else a script function of the engine's own chunks (r-interface.*, r-engine.*). Never an
    /// issue, whatever the game's share
    pub tool: bool,
    /// Its figures per phase, by phase index (profile.json `phases`, from r-engine c692e40; empty before)
    pub phases: BTreeMap<u32, PhaseFigures>,
}

/// Where a run's `--harness` module and what it brings along are mounted: code there is the harness's, not the code it
/// measures (r-engine's report.rs `HARNESS_FOLDER`)
pub const HARNESS_FOLDER: &str = "ReplicatedStorage.RInterfaceFixtures";

/// Whether a module is the harness's own code: under [`HARNESS_FOLDER`], or the engine's chunks that drive it
/// (`r-interface.record`, which calls the harness, is compiled as script code), as r-engine's report.rs `harness_module` (f8050ce)
pub fn harness_module(module: &str) -> bool {
    module.strip_prefix(HARNESS_FOLDER).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')) || module.starts_with("r-interface.") || module.starts_with("r-engine.")
}

/// Whether the views set the harness's code apart, given the self work of the game's code and the harness's in the
/// reported phases: when the harness did some and the game's code at least 1% of the two. A run whose own code is all
/// the harness's (code measured by `--harness` alone) is reported whole
pub fn harness_apart(game: f64, harness: f64) -> bool {
    harness > 0.0 && game >= 0.01 * (game + harness)
}

/// The phases a view reports: some of the run's, or every phase
#[derive(Clone, Debug, PartialEq)]
pub struct Scope {
    /// Phase indexes, None for every phase
    pub phases: Option<Vec<u32>>,
    /// `phase steady`, `phases setup, run`, `every phase` (the summary's words)
    pub label: String,
}

impl Scope {
    pub fn covers(&self, phase: u32) -> bool {
        self.phases.as_ref().is_none_or(|phases| phases.contains(&phase))
    }
}

impl Func {
    /// `layout  Grid:32`
    pub fn label(&self) -> String {
        if self.module.is_empty() { self.name.clone() } else { format!("{}  {}:{}", self.name, self.short, self.line) }
    }

    /// `Grid:32`, or the name for a function without a module
    pub fn place(&self) -> String {
        if self.module.is_empty() { self.name.clone() } else { format!("{}:{}", self.short, self.line) }
    }

    pub fn is_script(&self) -> bool {
        self.kind == Kind::Script
    }
}

/// A chunk's name as a module: `[string "ReplicatedStorage.X"]` is `ReplicatedStorage.X` (as r-engine names them)
pub fn module_name(source: &str) -> &str {
    source.strip_prefix("[string \"").and_then(|inner| inner.strip_suffix("\"]")).or_else(|| source.strip_prefix('=')).or_else(|| source.strip_prefix('@')).unwrap_or(source)
}

/// A module's last segment (`Grid` of `ReplicatedStorage.Interface.Grid`)
pub fn short_module(module: &str) -> &str {
    let module = module.trim_end_matches(".luau").trim_end_matches(".lua");
    module.rsplit(['.', '/', '\\']).next().unwrap_or(module)
}

/// A folded stack file: (phase index or None, frames outermost first as function indexes, the innermost frame's line
/// when it carries one, weight)
#[derive(Clone, Debug, Default)]
pub struct Folded {
    pub rows: Vec<FoldedRow>,
    pub total: f64,
}

#[derive(Clone, Debug)]
pub struct FoldedRow {
    pub phase: Option<u32>,
    pub frames: Vec<u32>,
    pub line: Option<i64>,
    pub weight: f64,
}

/// A loaded profile
pub struct Profile {
    pub dir: PathBuf,
    /// A name given by whoever opened it (a comparison's run: its variant and size), else the folder's
    pub label: Option<String>,
    pub raw: Raw,
    pub funcs: Vec<Func>,
    by_id: FxHashMap<i64, usize>,
    by_frame: FxHashMap<String, usize>,
    /// Folded stacks by file stem (`time`, `alloc`, `alloc.counts`, `heap`, `counters.cycles`)
    pub folded: BTreeMap<String, Folded>,
    pub boundary: Option<Boundary>,
    /// Lines' own allocations, (function index, line) -> (bytes, count), and whether they cover every stack
    pub line_alloc: FxHashMap<(usize, i64), (f64, f64)>,
    pub line_alloc_complete: bool,
    /// Every line with figures, by (function index, line)
    pub lines: BTreeMap<(usize, i64), LineFig>,
    /// Hardware counters by function index: (self, total), in `counters.names` order
    pub counter_funcs: FxHashMap<usize, (Vec<f64>, Vec<f64>)>,
    /// Luau inline cache misses (the lookups a table serves but the hits) and those lookups, by function index
    pub miss_funcs: FxHashMap<usize, (f64, f64)>,
}

/// A line's figures, every kind's
#[derive(Clone, Debug, Default)]
pub struct LineFig {
    pub work: f64,
    pub total_work: f64,
    pub insns: f64,
    pub total_insns: f64,
    pub time: f64,
    pub total_time: f64,
    pub alloc: f64,
    pub allocs: f64,
    pub misses: f64,
    pub cache_runs: f64,
    pub counters: Vec<f64>,
    pub ops: BTreeMap<String, u64>,
    /// Its own work per phase index, when the profile counts lines per phase
    pub phases: BTreeMap<u32, f64>,
}

/// The profile.json version this viewer reads (r-engine's report.rs PROFILE_VERSION); an older one reads with what it has, and says so
pub const READS_VERSION: u32 = 2;

impl Profile {
    /// Reads a profile directory (or its profile.json): one of a newer version than [`READS_VERSION`] is an error
    pub fn load(path: &Path) -> Result<Profile, String> {
        let (dir, file) = if path.is_file() { (path.parent().unwrap_or(Path::new(".")).to_path_buf(), path.to_path_buf()) } else { (path.to_path_buf(), path.join("profile.json")) };
        let text = std::fs::read(&file).map_err(|error| format!("{}: {error}", file.display()))?;
        let mut raw: Raw = serde_json::from_slice(&text).map_err(|error| format!("{}: {error}", file.display()))?;
        if raw.version > READS_VERSION {
            return Err(format!("{}: profile version {} is newer than this viewer reads ({READS_VERSION}): build the viewer of the r-engine that wrote it", file.display(), raw.version));
        }
        if raw.version < READS_VERSION {
            raw.warnings.push(format!("profile version {} (this viewer reads {READS_VERSION}): its host time is the wall clock's, its caches' outcomes and prices are as that version counted them", raw.version.max(1)));
        }
        let mut profile = Profile::from_raw(dir.clone(), raw);
        // folded stacks the JSON does not carry
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut names: Vec<String> = entries.filter_map(|entry| entry.ok().map(|entry| entry.file_name().to_string_lossy().into_owned())).collect();
            names.sort();
            for name in names {
                let Some(stem) = name.strip_suffix(".folded") else { continue };
                if stem == "work" || stem == "instructions" {
                    continue; // the call tree in profile.json carries these, with call counts
                }
                if let Ok(text) = std::fs::read_to_string(dir.join(&name)) {
                    let folded = profile.parse_folded(&text);
                    // (a counter's file under its old name is its new name's: Counters::normalize)
                    let stem = match stem.strip_prefix("counters.") {
                        Some(counter) => format!("counters.{}", crate::hw_counters::canonical(counter)),
                        None => stem.to_string(),
                    };
                    profile.folded.insert(stem, folded);
                }
            }
        }
        if let Ok(text) = std::fs::read_to_string(dir.join("boundary.json")) {
            profile.boundary = serde_json::from_str(&text).ok();
        }
        // (again, with the folded stacks' allocations)
        profile.index();
        Ok(profile)
    }

    /// A profile from its parsed JSON (tests build them this way)
    pub fn from_raw(dir: PathBuf, mut raw: Raw) -> Profile {
        if raw.r_engine_caches.is_none() {
            raw.r_engine_caches = raw.emulator.as_ref().map(|emulator| emulator.caches.clone());
        }
        if let Some(counters) = raw.counters.as_mut() {
            counters.normalize();
        }
        let mut profile = Profile {
            dir,
            label: None,
            raw,
            funcs: Vec::new(),
            by_id: FxHashMap::default(),
            by_frame: FxHashMap::default(),
            folded: BTreeMap::new(),
            boundary: None,
            line_alloc: FxHashMap::default(),
            line_alloc_complete: true,
            lines: BTreeMap::new(),
            counter_funcs: FxHashMap::default(),
            miss_funcs: FxHashMap::default(),
        };
        let functions = std::mem::take(&mut profile.raw.functions);
        for function in &functions {
            // (the JSON's module is already the chunk's module name)
            let module = function.module.clone().unwrap_or_default();
            let kind = match function.kind.as_str() {
                // (mlua's own chunks, a userdata's __index and __newindex in Luau: the engine's, though the profile
                // names them Luau)
                "Luau" if module.starts_with("__mlua") => Kind::Engine,
                "Luau" => Kind::Script,
                "engine Luau" => Kind::Engine,
                "engine step" | "outside Luau" => Kind::Step,
                _ if function.name.starts_with('(') => Kind::Step,
                _ => Kind::C,
            };
            let name = if function.name.is_empty() && !module.is_empty() { "anonymous".to_string() } else { function.name.clone() };
            // (the flag profile.json gives, else the rule r-engine applies: a script function under the harness's folder)
            let harness = function.harness.unwrap_or(kind == Kind::Script && harness_module(&module));
            let tool = function.tool.unwrap_or(kind == Kind::Script && (module.starts_with("r-interface.") || module.starts_with("r-engine.")));
            let phases = function
                .phases
                .iter()
                .flatten()
                .map(|(name, figures)| (profile.raw.phases.iter().position(|phase| phase == name).unwrap_or(0) as u32, *figures))
                .collect();
            profile.push_func(Func {
                id: function.id,
                key: function.key.clone(),
                short: function.short.clone().filter(|short| !short.is_empty()).unwrap_or_else(|| short_module(&module).to_string()),
                module,
                name,
                line: function.line.unwrap_or(0),
                last_line: function.last_line.or(function.line).unwrap_or(0),
                code_hash: function.code_hash.clone(),
                source_hash: function.source_hash.clone(),
                kind,
                native: function.native,
                calls: function.calls,
                own: function.own,
                total: function.total,
                harness,
                tool,
                phases,
            });
        }
        profile.raw.functions = functions;
        profile.index();
        profile
    }

    /// The per-line figures: each line's own allocations from the allocation sites, then every kind's figures by line
    pub fn index(&mut self) {
        self.index_line_alloc();
        self.index_lines();
    }

    /// Every line's figures in one place, and the counters' and caches' per-function sums
    fn index_lines(&mut self) {
        let counters = self.raw.counters.as_ref().map_or(0, |c| c.names.len());
        let mut lines: BTreeMap<(usize, i64), LineFig> = BTreeMap::new();
        let blank = || LineFig { counters: vec![0.0; counters], ..LineFig::default() };
        for line in &self.raw.lines {
            let Some(func) = self.func_of_id(line.function) else { continue };
            let fig = lines.entry((func, line.line)).or_insert_with(blank);
            fig.work += line.work_ms;
            fig.total_work += line.total_work_ms;
            fig.insns += line.insns;
            fig.total_insns += line.total_insns;
            fig.time += line.time_ms;
            fig.total_time += line.total_time_ms;
            for (op, count) in &line.ops {
                *fig.ops.entry(op.clone()).or_default() += count;
            }
            for (name, figures) in line.phases.iter().flatten() {
                if let Some(phase) = self.raw.phases.iter().position(|known| known == name) {
                    *fig.phases.entry(phase as u32).or_default() += figures.work_ms;
                }
            }
        }
        for (&key, &(bytes, count)) in &self.line_alloc {
            let fig = lines.entry(key).or_insert_with(blank);
            fig.alloc += bytes;
            fig.allocs += count;
        }
        let mut miss_funcs: FxHashMap<usize, (f64, f64)> = FxHashMap::default();
        if let Some(caches) = &self.raw.luau_caches {
            for site in &caches.sites {
                let Some(func) = self.func_of_id(site.function) else { continue };
                let fig = lines.entry((func, site.line)).or_insert_with(blank);
                fig.misses += site.missed();
                fig.cache_runs += site.lookups();
                let entry = miss_funcs.entry(func).or_default();
                entry.0 += site.missed();
                entry.1 += site.lookups();
            }
        }
        let mut counter_funcs: FxHashMap<usize, (Vec<f64>, Vec<f64>)> = FxHashMap::default();
        if let Some(c) = &self.raw.counters {
            let read = |map: &BTreeMap<String, f64>| -> Vec<f64> { c.names.iter().map(|name| map.get(name).copied().unwrap_or(0.0)).collect() };
            for row in &c.functions {
                if let Some(func) = self.func_of_id(row.id) {
                    counter_funcs.insert(func, (read(&row.own), read(&row.total)));
                }
            }
            // (from readings around sampled calls a line's own code is its function's: its figure is what the calls made
            // from it cost; from 1 ms samples, what the samples there booked)
            let by_calls = c.by_calls();
            for row in &c.lines {
                let Some(func) = self.func_of_id(row.function) else { continue };
                let fig = lines.entry((func, row.line)).or_insert_with(blank);
                for (slot, value) in fig.counters.iter_mut().zip(read(if by_calls { &row.total } else { &row.own })) {
                    *slot += value;
                }
            }
        }
        self.lines = lines;
        self.miss_funcs = miss_funcs;
        self.counter_funcs = counter_funcs;
    }

    /// A function's lines with figures, in line order
    pub fn lines_of(&self, func: usize) -> impl Iterator<Item = (i64, &LineFig)> {
        self.lines.range((func, i64::MIN)..=(func, i64::MAX)).map(|(&(_, line), fig)| (line, fig))
    }

    /// The lines of a module with figures, (line, function index, figures), in line order
    pub fn module_lines(&self, module: &str) -> Vec<(i64, usize, &LineFig)> {
        let mut rows: Vec<(i64, usize, &LineFig)> = self.lines.iter().filter(|((func, _), _)| self.funcs[*func].module == module).map(|(&(func, line), fig)| (line, func, fig)).collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        rows
    }

    fn push_func(&mut self, func: Func) -> usize {
        let index = self.funcs.len();
        self.by_id.insert(func.id, index);
        self.by_frame.entry(frame_name(&func)).or_insert(index);
        self.funcs.push(func);
        index
    }

    /// The function with this id (functions with no figures are not in the profile)
    pub fn func_of_id(&self, id: i64) -> Option<usize> {
        self.by_id.get(&id).copied()
    }

    /// The function a folded frame names, made up from the name when the profile lists none
    fn func_of_frame(&mut self, frame: &str) -> usize {
        if let Some(&index) = self.by_frame.get(frame) {
            return index;
        }
        // `name Module:line` of a Luau function the JSON did not list, `name [C]`, `(label)`
        let (name, module, line) = match frame.rsplit_once(' ') {
            Some((name, place)) if !frame.ends_with("[C]") && !frame.starts_with('(') => match place.rsplit_once(':') {
                Some((module, line)) if line.parse::<i64>().is_ok() => (name.to_string(), module.to_string(), line.parse().unwrap_or(0)),
                _ => (frame.to_string(), String::new(), 0),
            },
            _ => (frame.to_string(), String::new(), 0),
        };
        let kind = if frame.starts_with('(') {
            Kind::Step
        } else if module.is_empty() {
            Kind::C
        } else {
            Kind::Script
        };
        let id = -3_000_000_000 - self.funcs.len() as i64;
        let harness = kind == Kind::Script && harness_module(&module);
        let tool = kind == Kind::Script && (module.starts_with("r-interface.") || module.starts_with("r-engine."));
        self.push_func(Func { id, key: frame.to_string(), short: short_module(&module).to_string(), module, name, line, last_line: line, code_hash: None, source_hash: None, kind, native: false, calls: 0, own: Figures::default(), total: Figures::default(), harness, tool, phases: BTreeMap::new() })
    }

    /// Parses a folded file: `phase;outermost;...;innermost @line weight`
    pub fn parse_folded(&mut self, text: &str) -> Folded {
        let mut folded = Folded::default();
        for line in text.lines() {
            let Some((stack, weight)) = line.rsplit_once(' ') else { continue };
            let Ok(weight) = weight.trim().parse::<f64>() else { continue };
            let mut parts: Vec<&str> = stack.split(';').collect();
            let phase = parts.first().and_then(|first| self.raw.phases.iter().position(|phase| phase == first)).map(|index| index as u32);
            if phase.is_some() {
                parts.remove(0);
            }
            let mut innermost_line = None;
            if let Some(last) = parts.last_mut() {
                if let Some((frame, line)) = last.rsplit_once(" @") {
                    if let Ok(line) = line.parse::<i64>() {
                        innermost_line = Some(line);
                        *last = frame;
                    }
                }
            }
            let frames: Vec<u32> = parts.iter().filter(|part| !part.is_empty()).map(|part| self.func_of_frame(part) as u32).collect();
            folded.total += weight;
            folded.rows.push(FoldedRow { phase, frames, line: innermost_line, weight });
        }
        folded
    }

    /// Each line's own allocations: what the allocation sites (sites.rs) book to it. Complete when the folded stacks
    /// are there (every stack, by phase) or the JSON's stacks cover the run's bytes
    fn index_line_alloc(&mut self) {
        self.line_alloc.clear();
        let Some(alloc) = &self.raw.alloc else { return };
        let folded = self.folded.contains_key("alloc");
        let covered: f64 = alloc.by_stack.iter().map(|stack| stack.bytes).sum();
        let sites = crate::sites::alloc_sites(self);
        let mut unplaced = 0.0;
        for site in &sites {
            if site.func == crate::sites::ENGINE || site.line < 0 {
                unplaced += site.bytes;
                continue;
            }
            let entry = self.line_alloc.entry((site.func as usize, site.line)).or_default();
            entry.0 += site.bytes;
            entry.1 += site.count;
        }
        let _ = unplaced;
        self.line_alloc_complete = folded || alloc.bytes <= 0.0 || covered >= alloc.bytes * 0.999;
    }

    pub fn has_kind(&self, kind: &str) -> bool {
        self.raw.kinds.iter().any(|k| k == kind)
    }

    /// The profile's directory name, for headers (`profile`'s parent when the directory is called profile)
    pub fn name(&self) -> String {
        if let Some(label) = &self.label {
            return label.clone();
        }
        let leaf = self.dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        if leaf == "profile" {
            if let Some(parent) = self.dir.parent().and_then(Path::file_name) {
                return format!("{}/profile", parent.to_string_lossy());
            }
        }
        if leaf.is_empty() { self.dir.display().to_string() } else { leaf }
    }

    /// The harness's file name, when the run had one
    pub fn harness(&self) -> Option<String> {
        self.raw.run.harness.as_deref().map(|path| path.rsplit(['/', '\\']).next().unwrap_or(path).to_string())
    }

    /// What tells the run's harness apart, and whether by content: its file's contents hashed (run.harness_hash), else its
    /// module's source hash, else (a profile from before r-engine hashed it) its file's name
    pub fn harness_identity(&self) -> Option<(bool, String)> {
        // (both forms the plain hash: run.harness_hash hashes the text the harness's module loaded as source_hashes does,
        // so a profile from before it and one after read the same harness as the same)
        if let Some(hash) = &self.raw.run.harness_hash {
            return Some((true, hash.clone()));
        }
        let name = self.harness()?;
        let stem = name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem);
        match self.raw.source_hashes.get(&format!("{HARNESS_FOLDER}.{stem}")) {
            Some(hash) => Some((true, hash.clone())),
            None => Some((false, name)),
        }
    }

    pub fn phase_name(&self, phase: u32) -> &str {
        self.raw.phases.get(phase as usize).map_or("?", String::as_str)
    }

    /// A phase as prose names it: `the steady phase`, or nothing for `frames` (r-engine run's and r-interface's name for the run
    /// after the mount, which a frame's figures need no word for)
    pub fn phase_words(&self, phase: u32) -> Option<String> {
        let name = self.phase_name(phase);
        (name != "frames").then(|| format!("the {name} phase"))
    }

    /// A timeline column of flows (work, time, bytes allocated) frame by frame past startup (all of them when the run
    /// marks no phase after it): a frame a phase mark split is one frame, its parts past startup summed
    pub fn frames_past_startup(&self, values: &[f64]) -> Vec<f64> {
        let phases = self.raw.timeline.as_ref().and_then(|t| t.values("phase")).unwrap_or_default();
        let later = phases.iter().any(|phase| *phase > 0.0);
        self.whole_frames(values, |row| !later || phases.get(row).is_some_and(|phase| *phase > 0.0))
    }

    /// A timeline column of flows frame by frame over the rows `keep` keeps: the parts of a frame its phase marks split
    /// (the `part` column, r-engine's timeline since rows split at marks) summed into one value
    pub fn whole_frames(&self, values: &[f64], keep: impl Fn(usize) -> bool) -> Vec<f64> {
        let timeline = self.raw.timeline.as_ref();
        let frames = timeline.and_then(|t| t.values("frame")).unwrap_or_default();
        let parts = timeline.and_then(|t| t.values("part")).unwrap_or_default();
        let mut out: Vec<f64> = Vec::new();
        let mut last_frame: Option<f64> = None;
        for (row, value) in values.iter().enumerate() {
            if !keep(row) {
                continue;
            }
            let frame = frames.get(row).copied();
            let continues = parts.get(row).is_some_and(|part| *part > 1.0) && frame.is_some() && frame == last_frame;
            match out.last_mut().filter(|_| continues) {
                Some(last) => *last += value,
                None => out.push(*value),
            }
            last_frame = frame;
        }
        out
    }

    /// Whether the profile is a run of `r-engine profile try` (its harness WhatIf, phases setup, run and after): each variant's
    /// call runs once in one frame, so figures across frames say nothing about it
    /// What the run's clock multiplied desktop prices by (`work.units.scale`): 1 for a desktop run and before r-engine said
    pub fn price_scale(&self) -> f64 {
        self.raw.work.as_ref().and_then(|work| work.units.as_ref()).map(|units| units.scale).filter(|scale| *scale > 0.0).unwrap_or(1.0)
    }

    /// Whether the cache outcomes' and builtin declines' prices are the work clock's committed ones (a newer r-engine's,
    /// `luau_caches.prices.clock`), counted in the reported phases, not host time measured over the run
    pub fn cache_prices_work(&self) -> bool {
        self.raw.luau_caches.as_ref().and_then(|caches| caches.prices.as_ref()).and_then(|prices| prices.clock.as_deref()) == Some("work")
    }

    pub fn is_what_if(&self) -> bool {
        let harness = self.raw.run.harness.as_deref().unwrap_or("");
        let file = harness.rsplit(['/', '\\']).next().unwrap_or(harness);
        file.eq_ignore_ascii_case("WhatIf.luau") && ["setup", "run", "after"].iter().all(|phase| self.raw.phases.iter().any(|known| known == phase))
    }

    /// Why the checks that read the run frame by frame (spikes, growth across frames, bursts) do not apply to this
    /// profile, None when they do: a what-if run, or no timeline
    pub fn per_frame_unchecked(&self) -> Option<String> {
        if self.is_what_if() {
            return Some("a what-if run (r-engine profile try): each variant's call runs in one frame, so a frame's figures are the call's, not a frame rate".into());
        }
        if self.raw.timeline.is_none() {
            return Some("needs timeline".into());
        }
        None
    }

    /// A frame's time at the run's frame rate (ms): the scale an issue's milliseconds are read against
    pub fn budget_ms(&self) -> f64 {
        let fps = if self.raw.run.fps > 0.0 { self.raw.run.fps } else { 60.0 };
        1000.0 / fps
    }

    /// Whether the profile holds the work the VM stepped: its `work` section, or a call tree with a node that did work (a
    /// timeline or cpu profile keeps a call tree of one empty node)
    pub fn has_work(&self) -> bool {
        self.raw.work.is_some() || self.raw.tree.iter().any(|node| node.3 > 0.0 || node.4 > 0.0)
    }

    /// Whether the VM stepped (work or caches): its interpreter ran several times slower than a plain run, so host time
    /// and CPU cycles say little of a client's
    pub fn steps(&self) -> bool {
        self.has_kind("work") || self.has_kind("caches")
    }

    /// Whether the timeline's host time and cycles are the run's own: a profile that did not step, or whose CPU figures
    /// a run of its own took (a newer r-engine's cpu pass, `cpu.pass`), and that has them (a newer r-engine writes null where a kind
    /// slowed the run)
    pub fn host_frames(&self) -> bool {
        let Some(timeline) = &self.raw.timeline else { return false };
        let pass = self.raw.cpu.as_ref().is_some_and(|cpu| cpu.get("pass").is_some_and(|pass| !pass.is_null()));
        timeline.index("host_ms").is_some() && !timeline.all_null("host_ms") && (pass || !self.steps())
    }

    /// The frames a scope's phases ran in: from the timeline (a frame two of its phases share counts once), else from the
    /// marks (each phase's mark to the next mark, the last to the run's end), else the run's frames for every phase
    pub fn scope_frames(&self, scope: &Scope) -> Option<f64> {
        if let Some(timeline) = &self.raw.timeline {
            let (Some(frames), Some(phases)) = (timeline.values("frame"), timeline.values("phase")) else { return None };
            let mut seen: Vec<f64> = frames.iter().zip(&phases).filter(|(_, phase)| scope.covers(**phase as u32)).map(|(frame, _)| *frame).collect();
            seen.dedup();
            return (!seen.is_empty()).then_some(seen.len() as f64);
        }
        if scope.phases.is_none() {
            return (self.raw.run.frames > 0).then_some(self.raw.run.frames as f64);
        }
        let marks = &self.raw.marks;
        let mut frames = 0.0;
        for (index, mark) in marks.iter().enumerate() {
            let Some(phase) = self.raw.phases.iter().position(|phase| *phase == mark.phase) else { continue };
            if scope.covers(phase as u32) {
                let end = marks.get(index + 1).or(self.raw.end.as_ref()).map_or(self.raw.run.frames, |next| next.frame);
                frames += end.saturating_sub(mark.frame) as f64;
            }
        }
        (frames > 0.0).then_some(frames)
    }

    /// The calling-context tree as profile.json holds it, each node with its function (an index into `funcs`), its phase
    /// and the calling line: what the merged views lose (a sort's call sites, a comparator's caller)
    pub fn raw_nodes(&self) -> Vec<RawNode> {
        let raw = &self.raw.tree;
        let mut out: Vec<RawNode> = Vec::with_capacity(raw.len());
        for (index, node) in raw.iter().enumerate() {
            let parent = (node.0 >= 0 && (node.0 as usize) < index).then_some(node.0 as usize);
            let phase = if index == 0 || node.1 == -1 {
                node.5.as_deref().and_then(|label| self.raw.phases.iter().position(|phase| phase == label)).unwrap_or(0) as u32
            } else {
                parent.map_or(0, |parent| out[parent].phase)
            };
            let func = if node.1 == -1 { None } else { self.func_of_id(node.1) };
            out.push(RawNode { parent, func, calls: node.2, own: node.3 / 1000.0, phase, line: self.raw.tree_lines.get(out.len()).copied().flatten().or(node.6).filter(|line| *line >= 0) });
        }
        out
    }

    /// A timeline column's mean a frame past startup
    pub fn frames_mean(&self, values: &[f64]) -> f64 {
        let kept = self.frames_past_startup(values);
        if kept.is_empty() { 0.0 } else { kept.iter().sum::<f64>() / kept.len() as f64 }
    }

    /// The phases the views report: the profile's scope (what its summary reports: `--profile-phase`, by default steady
    /// when the run marked one, else every phase), else, for a profile from before r-engine c692e40, the same default
    pub fn scope(&self) -> Scope {
        let names: Vec<String> = match &self.raw.scope {
            Some(scope) => scope.phases.clone(),
            None => self.raw.phases.iter().filter(|phase| *phase == "steady").cloned().collect(),
        };
        self.scope_of(&names)
    }

    /// A scope of named phases (the ones this run marked; every phase when none is, or when they all are)
    pub fn scope_of(&self, names: &[String]) -> Scope {
        let mut phases: Vec<u32> = names.iter().filter_map(|name| self.raw.phases.iter().position(|phase| phase == name)).map(|index| index as u32).collect();
        phases.sort_unstable();
        phases.dedup();
        if phases.is_empty() || phases.len() >= self.raw.phases.len().max(1) {
            return Scope { phases: None, label: "every phase".into() };
        }
        let label = format!("{} {}", if phases.len() == 1 { "phase" } else { "phases" }, phases.iter().map(|&phase| self.phase_name(phase).to_string()).collect::<Vec<_>>().join(", "));
        Scope { phases: Some(phases), label }
    }

    /// Whether the views set the harness's code apart in the profile's scope ([`harness_apart`] on the work clock, from
    /// the profile's own figures: a profile from before r-engine c692e40 keeps it together)
    pub fn harness_set_apart(&self) -> bool {
        self.has_harness() && self.scope_work().is_some_and(|(game, harness)| harness_apart(game, harness))
    }

    /// Whether any of the profile's code is the harness's
    pub fn has_harness(&self) -> bool {
        self.funcs.iter().any(|f| f.harness) || self.raw.scope.as_ref().is_some_and(|scope| scope.harness_self_ms > 0.0)
    }

    /// The work clock's self work of the game's code and of the harness's in the scope: the profile's own figures (its
    /// summary's), else the functions' per phase; None for a profile from before r-engine c692e40 (the call tree has them)
    pub fn scope_work(&self) -> Option<(f64, f64)> {
        match &self.raw.scope {
            Some(scope) => Some((scope.game_self_ms, scope.harness_self_ms)),
            None => self.side_work(&self.scope()),
        }
    }

    /// What the scripts asked the engine to do in a scope's phases, each count by name: each of the phases' marks to
    /// the next mark (the last to the run's end), as r-engine's report and diff count them. None for a profile from before
    /// the counts (r-engine 64fb6e6)
    pub fn engine_ops(&self, scope: &Scope) -> Option<BTreeMap<String, f64>> {
        let marks = &self.raw.marks;
        let mut sum: BTreeMap<String, f64> = BTreeMap::new();
        let mut counted = false;
        for (index, mark) in marks.iter().enumerate() {
            let Some(phase) = self.raw.phases.iter().position(|phase| *phase == mark.phase) else { continue };
            if !scope.covers(phase as u32) {
                continue;
            }
            let next = marks.get(index + 1).or(self.raw.end.as_ref());
            let (Some(from), Some(to)) = (mark.engine.as_ref(), next.and_then(|next| next.engine.as_ref())) else { continue };
            counted = true;
            for (name, value) in to {
                *sum.entry(name.clone()).or_default() += (value - from.get(name).copied().unwrap_or(0.0)).max(0.0);
            }
        }
        counted.then_some(sum)
    }

    /// Whether the functions carry their figures per phase (r-engine c692e40 and later)
    pub fn has_phase_figures(&self) -> bool {
        self.funcs.iter().any(|f| !f.phases.is_empty())
    }

    /// The self work of the game's code and of the harness's in a scope's phases, from the functions' figures per phase:
    /// None for a profile from before r-engine c692e40
    pub fn side_work(&self, scope: &Scope) -> Option<(f64, f64)> {
        if !self.has_phase_figures() {
            return None;
        }
        let mut sides = (0.0, 0.0);
        for f in &self.funcs {
            for (&phase, figures) in &f.phases {
                if scope.covers(phase) {
                    sides.0 += (figures.self_work_ms - figures.harness_self_work_ms).max(0.0);
                    sides.1 += figures.harness_self_work_ms;
                }
            }
        }
        Some(sides)
    }

    /// The work clock each marked phase took, from the marks (phase index, milliseconds)
    pub fn phase_work(&self) -> Vec<(u32, f64)> {
        let Some(work) = &self.raw.work else { return Vec::new() };
        let marks = &self.raw.marks;
        marks
            .iter()
            .enumerate()
            .filter_map(|(at, mark)| {
                let phase = self.raw.phases.iter().position(|name| *name == mark.phase)? as u32;
                let end = marks.get(at + 1).map_or(work.total_ms, |next| next.work_ms);
                Some((phase, (end - mark.work_ms).max(0.0)))
            })
            .collect()
    }

    /// Frames per phase (from the timeline), by phase index
    pub fn phase_frames(&self) -> BTreeMap<u32, (u64, u64, u64)> {
        // phase -> (frames, first frame, last frame)
        let mut out: BTreeMap<u32, (u64, u64, u64)> = BTreeMap::new();
        if let Some(timeline) = &self.raw.timeline {
            let (Some(frame), Some(phase)) = (timeline.index("frame"), timeline.index("phase")) else { return out };
            for row in &timeline.rows {
                let f = row.get(frame).and_then(serde_json::Value::as_u64).unwrap_or(0);
                let p = row.get(phase).and_then(serde_json::Value::as_u64).unwrap_or(0) as u32;
                let entry = out.entry(p).or_insert((0, f, f));
                entry.0 += 1;
                entry.1 = entry.1.min(f);
                entry.2 = entry.2.max(f);
            }
        }
        out
    }

    /// The steady state: the last phase past startup with frames that holds at least a tenth of them (or 10), else the
    /// last phase past startup. (phase index, frames in it). Never startup (phase 0), which holds the mount: a run that
    /// marks no phase after it has no steady state the profile can tell apart
    pub fn steady_phase(&self) -> Option<(u32, u64)> {
        let frames: BTreeMap<u32, (u64, u64, u64)> = self.phase_frames().into_iter().filter(|(phase, _)| *phase > 0).collect();
        let all: u64 = frames.values().map(|entry| entry.0).sum();
        let pick = frames.iter().rev().find(|(_, entry)| entry.0 >= 10.min(all.max(1)) && entry.0 * 10 >= all).or_else(|| frames.iter().next_back());
        if let Some((&phase, entry)) = pick {
            return Some((phase, entry.0));
        }
        if self.raw.phases.len() > 1 && self.raw.timeline.is_none() {
            return Some((self.raw.phases.len() as u32 - 1, self.raw.run.frames));
        }
        None
    }

    /// The source of a module: (path, lines by number) from its listings, or the file on disk when the profile names it
    /// (the listings hold the hottest functions only), and whether the file on disk is the one the profile ran
    pub fn source(&self, module: &str) -> Option<Source> {
        let mut path = None;
        let mut listed: BTreeMap<i64, String> = BTreeMap::new();
        for (id, listing) in &self.raw.listings {
            let Some(func) = id.parse::<i64>().ok().and_then(|id| self.func_of_id(id)) else { continue };
            if self.funcs[func].module != module {
                continue;
            }
            path.get_or_insert_with(|| listing.path.clone());
            for (number, text) in &listing.lines {
                listed.insert(*number, text.clone());
            }
        }
        let path = path?;
        if let Ok(bytes) = std::fs::read(&path) {
            let hash = format!("{:016x}", fxhash(&bytes));
            let same = self.raw.source_hashes.get(module).is_none_or(|known| *known == hash);
            if same {
                let text = String::from_utf8_lossy(&bytes);
                let lines = text.lines().enumerate().map(|(index, line)| (index as i64 + 1, line.trim_end_matches('\r').to_string())).collect();
                return Some(Source { path, lines, whole: true, changed: false });
            }
            return Some(Source { path, lines: listed, whole: false, changed: true });
        }
        Some(Source { path, lines: listed, whole: false, changed: false })
    }

    /// The listing path of a module, when any of its functions was listed
    pub fn module_path(&self, module: &str) -> Option<String> {
        self.raw.listings.iter().find(|(id, _)| id.parse::<i64>().ok().and_then(|id| self.func_of_id(id)).is_some_and(|func| self.funcs[func].module == module)).map(|(_, listing)| listing.path.clone())
    }
}

/// A node of profile.json's calling-context tree ([`Profile::raw_nodes`])
#[derive(Clone, Copy, Debug)]
pub struct RawNode {
    /// The parent node (None for the root)
    pub parent: Option<usize>,
    /// The function (an index into `Profile::funcs`), None for the root and a phase's node
    pub func: Option<usize>,
    pub calls: u64,
    /// Its own work (ms)
    pub own: f64,
    pub phase: u32,
    /// The calling function's line of the call, when the profile has it
    pub line: Option<i64>,
}

/// A module's source as the Source view shows it
#[derive(Clone, Debug)]
pub struct Source {
    pub path: String,
    pub lines: BTreeMap<i64, String>,
    /// Every line of the file (else the profile's listings only)
    pub whole: bool,
    /// The file on disk is not the source the profile ran: the listings are shown instead
    pub changed: bool,
}

/// How a folded file names a function (report.rs `Names::frame`)
fn frame_name(func: &Func) -> String {
    match func.kind {
        Kind::Script | Kind::Engine if !func.module.is_empty() => format!("{} {}:{}", func.name, func.module, func.line),
        _ => func.name.clone(),
    }
}

/// The source hash profile.json's `source_hashes` holds (rustc-hash's FxHasher over the bytes, as r-engine hashes them)
pub fn fxhash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    bytes.hash(&mut hasher);
    hasher.finish()
}
