//! The `R_ENGINE_*` and `R_INTERFACE_*` switches a run can read, read through one place, so that a job knows which of them it read
//! and an `r-engine run --batch-stream` job can carry its own values for them (record/batch_stream.rs).
//!
//! - **What a job read** (`envReads`): every [`Key`] read on the job's thread, or on a physics helper thread working for it
//!   (world/physics/parallel.rs), and every key read outside any job (at the process's start, on a shared thread), which
//!   every job counts as read. A run whose result depends on a switch reads it here, so a job whose list lacks a switch
//!   gives the same result whatever that switch is set to.
//! - **Complete or not** (`envReadsComplete`): a read through a name (`var_os_named`) that is a `R_ENGINE_`/`R_INTERFACE_` name but no
//!   key of the registry marks the job's list incomplete, as does `R_ENGINE_ENV_TRACK=0`, which also stops the noting.
//! - **A job's own values** (`envOverrides`): a job made with [`Job::new`] answers its keys with its values (or unset) in
//!   place of the process's, on its thread and its helpers'.
//!
//! With no job on the thread, or a key the job does not set, a read is the process's environment as `std::env` reads it:
//! [`var`] and [`with`] read it each time, [`cached`] once a process into the switch's own `OnceLock`, as the switches
//! read it before. The keys a run never reads during a job (a service's, a profiler's, a test child's) are listed in
//! [`PROCESS`] and read with `std::env` where they are; `tests::every_switch_read_is_tracked` scans `src/` for reads
//! past this module.

use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

macro_rules! keys {
    ($($key:ident,)*) => {
        /// A switch a run can read: the environment variable of its name ([`Key::name`])
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Key {
            $($key,)*
        }

        /// Every key, by its index
        const ALL: &[Key] = &[
            $(Key::$key,)*
        ];

        /// Every key's variable name, by its index
        const NAMES: &[&str] = &[
            $(stringify!($key),)*
        ];
    };
}

// One key a line, in name order (a new switch is a new line: merges of two new switches never conflict).
keys! {
    R_ENGINE_AERO,
    R_ENGINE_AERO_SHIELD,
    R_ENGINE_AERO_SHIELD_LAG,
    R_ENGINE_AERO_TRAPEZOID,
    R_ENGINE_ALIGN_RESPONSE_FLOOR,
    R_ENGINE_ANCHORED_FIRST_FRAME,
    R_ENGINE_ANIMCON_PHYS,
    R_ENGINE_ANIM_CONSTRAINT_READS,
    R_ENGINE_ASSEMBLY_GRAVITY,
    R_ENGINE_ASSEMBLY_ROOT_STEP,
    R_ENGINE_ASSEMBLY_WORLD_STEP,
    R_ENGINE_AUTO_OWNER_DISTANCE,
    R_ENGINE_AWAKE_CHECK_TICK,
    R_ENGINE_AWAKE_LAG_RESIDUE,
    R_ENGINE_AXIAL_FRICTION,
    R_ENGINE_AXIAL_FRICTION_FIRST,
    R_ENGINE_BALL_CONTACT_CARRY,
    R_ENGINE_BOX_OFFCENTRE_TIE,
    R_ENGINE_BOX_OVERLAP,
    R_ENGINE_BULK_DEFERS_ASSEMBLIES,
    R_ENGINE_BULK_HOLDS_TOUCH_CELLS,
    R_ENGINE_CLIENT_PROFILE,
    R_ENGINE_COLD_CONTACT,
    R_ENGINE_COLD_TANGENT_CAP,
    R_ENGINE_CONE_FLOOR,
    R_ENGINE_CONTROLLERS,
    R_ENGINE_CONTROLLER_COMPLIANT,
    R_ENGINE_CONTROLLER_CONVEYOR,
    R_ENGINE_CONTROLLER_DISC,
    R_ENGINE_CONTROLLER_DISC_F32,
    R_ENGINE_CONTROLLER_EDGE,
    R_ENGINE_CONTROLLER_EDGE_ALONG,
    R_ENGINE_CONTROLLER_FRESH_STAND,
    R_ENGINE_CONTROLLER_LADDER,
    R_ENGINE_CONTROLLER_LEAN_AHEAD,
    R_ENGINE_CONTROLLER_RAMP_DT,
    R_ENGINE_CONTROLLER_RATE,
    R_ENGINE_CONTROLLER_SLOPE,
    R_ENGINE_CONTROLLER_THRESHOLD,
    R_ENGINE_COOKED_RESTING_CORNERS,
    R_ENGINE_CUT_BIRTH_CLOCK,
    R_ENGINE_DENSE_MOTION,
    R_ENGINE_DESTROY_CONSTRAINT_PASS,
    R_ENGINE_DEVICE,
    R_ENGINE_DISABLE_WORK_JIT,
    R_ENGINE_DISTANCE_PROJECTOR,
    R_ENGINE_FILTER_WAKE_LAG,
    R_ENGINE_FORCE_FLAT,
    R_ENGINE_FRAME_COMPOSE,
    R_ENGINE_FREE_FRAME_RAW,
    R_ENGINE_FROZEN_CLOCK,
    R_ENGINE_GROUP_FILTER_WAKE,
    R_ENGINE_GUI_LAYOUT,
    R_ENGINE_HUMANOID_IDLE_PAIRS,
    R_ENGINE_HUMANOID_MOVER_ROOT,
    R_ENGINE_HUMANOID_O_AIR,
    R_ENGINE_HUMANOID_O_BELT,
    R_ENGINE_HUMANOID_O_CADENCE,
    R_ENGINE_HUMANOID_O_CADENCE_FIRST,
    R_ENGINE_HUMANOID_O_CADENCE_RESET,
    R_ENGINE_HUMANOID_O_CLIMB,
    R_ENGINE_HUMANOID_O_FREE_FLOOR,
    R_ENGINE_HUMANOID_O_LAUNCH,
    R_ENGINE_HUMANOID_O_SEAT,
    R_ENGINE_HUMANOID_O_SENSE_FRAME,
    R_ENGINE_HUMANOID_O_STATES,
    R_ENGINE_HUMANOID_O_WALK,
    R_ENGINE_HUMANOID_PAIRED_TRANSLATION,
    R_ENGINE_HUMANOID_PAIRS,
    R_ENGINE_HUMANOID_RETURN,
    R_ENGINE_HUMANOID_STEADY,
    R_ENGINE_HUMANOID_SUPPORT_FORCE,
    R_ENGINE_HUMANOID_WALK,
    R_ENGINE_IDLE_LIMIT_ROWS,
    R_ENGINE_IDLE_ROPE_ROWS,
    R_ENGINE_IDLE_SPRING_ROWS,
    R_ENGINE_IMPACT_RELATIVE,
    R_ENGINE_IMPACT_WAKES_CELLS,
    R_ENGINE_IMPACT_WAKES_LOADS,
    R_ENGINE_LAZY_LOAD,
    R_ENGINE_LEGACY_UNSIMULATED_REPORT,
    R_ENGINE_LEGACY_WELDED_MASS,
    R_ENGINE_LOCALIZED_PLACES,
    R_ENGINE_LOOPBACK_CLIENT_LATENCY,
    R_ENGINE_LOOPBACK_OWN_HASH_IDS,
    R_ENGINE_LOOPBACK_SHARE_PLAN,
    R_ENGINE_LOOPBACK_THREADS,
    R_ENGINE_MAKE_JOINTS,
    R_ENGINE_MASSLESS_CARRIER,
    R_ENGINE_MASS_ORDER,
    R_ENGINE_MATCH_PLACES,
    R_ENGINE_MATERIAL_VARIANT_PHYSICS,
    R_ENGINE_MAX_SCRIPT_TIMEOUTS,
    R_ENGINE_MAX_WALL_SECONDS,
    R_ENGINE_MODULE_CACHE,
    R_ENGINE_MOTION_HOOKS,
    R_ENGINE_MOTION_SLOTS,
    R_ENGINE_MOTOR_WARM,
    R_ENGINE_MOVED_LOAD,
    R_ENGINE_NEARMISS_FLIGHT_TWIST,
    R_ENGINE_NEARMISS_FRAME_STEP,
    R_ENGINE_NEARMISS_IMPULSE,
    R_ENGINE_NEXTGEN_C7,
    R_ENGINE_NEXTGEN_CELL_TRIM,
    R_ENGINE_NEXTGEN_CONNECT_HOLD,
    R_ENGINE_NEXTGEN_CONSTRAINT_BIRTH_BAND,
    R_ENGINE_NEXTGEN_CONSTRAINT_HALF_GRID,
    R_ENGINE_NEXTGEN_CYL_CORES,
    R_ENGINE_NEXTGEN_CYL_WITNESS,
    R_ENGINE_NEXTGEN_DISTANCE_STOP_RATE,
    R_ENGINE_NEXTGEN_FINE_CORRECTION_HOLD,
    R_ENGINE_NEXTGEN_FRICTION_BASIS,
    R_ENGINE_NEXTGEN_ISLAND_SPIN,
    R_ENGINE_NEXTGEN_NEWBORN_HOLD,
    R_ENGINE_NEXTGEN_RAIL_CURVATURE,
    R_ENGINE_NEXTGEN_ROPE_LATE_PROMOTE,
    R_ENGINE_NEXTGEN_ROPE_PAST_BIRTH,
    R_ENGINE_NEXTGEN_SLEEP_GRID,
    R_ENGINE_NEXTGEN_SPRING_JOINED_BIRTH,
    R_ENGINE_NEXTGEN_THIN_FLOOR,
    R_ENGINE_NEXTGEN_WALK,
    R_ENGINE_NG_BOX_FACE_SNAP,
    R_ENGINE_NG_BOX_UNIT_SAT,
    R_ENGINE_NG_CYL_FIRST,
    R_ENGINE_NG_FLOAT32,
    R_ENGINE_NG_FLOAT32_POSITION,
    R_ENGINE_NG_GROW,
    R_ENGINE_NG_NEW_CONTACT_ORDER,
    R_ENGINE_NG_POSE_MATRIX,
    R_ENGINE_NG_SCALED_INERTIA,
    R_ENGINE_NG_WEDGE_UNROUNDED,
    R_ENGINE_PENALTY_ANGULAR,
    R_ENGINE_PHYSICS,
    R_ENGINE_PHYSICS_BAND_HOLD,
    R_ENGINE_PHYSICS_BIRTH_TICKS,
    R_ENGINE_PHYSICS_LAZY_MESH_COLLIDERS,
    R_ENGINE_PHYSICS_SOLVER,
    R_ENGINE_PHYSICS_SOLVER_TRACE,
    R_ENGINE_PHYSICS_SOLVER_TRACE_ROWS,
    R_ENGINE_PHYSICS_SOLVER_TRACE_ROWS_FROM,
    R_ENGINE_PHYSICS_TIMING,
    R_ENGINE_PHYSICS_WORLD_PHASE,
    R_ENGINE_PIN_D2B,
    R_ENGINE_PIVOT_DUAL_AFTER_CUT,
    R_ENGINE_POSE_SPLIT,
    R_ENGINE_POSITION_FRICTION,
    R_ENGINE_RANDOM_SEED,
    R_ENGINE_RECENT_MERGE,
    R_ENGINE_RECORDER_COMPACT_FILE,
    R_ENGINE_RECORDER_SHED_STREAMED,
    R_ENGINE_RECORD_GUI_PROPS,
    R_ENGINE_RECORD_WALK_INCREMENTAL,
    R_ENGINE_REGISTRY_LAG_WAKE,
    R_ENGINE_REGISTRY_WAKE_HOLD,
    R_ENGINE_REGROUP_ONCE,
    R_ENGINE_RESIZE_OVERLAP,
    R_ENGINE_ROLL_ALLOWANCE,
    R_ENGINE_ROPE_CHAIN,
    R_ENGINE_ROPE_FRESH_LINEAR,
    R_ENGINE_ROTATE_HINGE,
    R_ENGINE_SCRIPT_TIMEOUT,
    R_ENGINE_SLACK_EXIT,
    R_ENGINE_SNAPSHOT_SHARE_PLAN,
    R_ENGINE_SOLVED_FORCES,
    R_ENGINE_SPIN_RESTART,
    R_ENGINE_SPRING_STOP_WARM,
    R_ENGINE_STANDBY_COMPACT,
    R_ENGINE_STILL_FRAME_PER_STEP,
    R_ENGINE_STILL_FRAME_STEP,
    R_ENGINE_STOP_WARM,
    R_ENGINE_STRUCK_SINK,
    R_ENGINE_TANGENT_BASIS_CARRY,
    R_ENGINE_TERRAIN_VOXELS,
    R_ENGINE_TIMING_CHECK,
    R_ENGINE_TIMING_PROBES,
    R_ENGINE_TURN_ABOUT_OFFSET,
    R_ENGINE_TURN_MAP,
    R_ENGINE_TWO_BODY_ORDER,
    R_ENGINE_TWO_BODY_PLANE,
    R_ENGINE_TYPED_DELTA,
    R_ENGINE_UNEMULATED,
    R_ENGINE_UNIVERSAL_PERP,
    R_ENGINE_UNKICKED_START,
    R_ENGINE_WALK_EACH,
    R_ENGINE_WALK_FLIGHT,
    R_ENGINE_WALK_FLOORS,
    R_ENGINE_WALK_GROUPS,
    R_ENGINE_WALK_LANES,
    R_ENGINE_WALK_LOOSE,
    R_ENGINE_WALK_MIXED,
    R_ENGINE_WALK_MIXED_CROWDED,
    R_ENGINE_WALK_PLACED,
    R_ENGINE_WALK_POSES,
    R_ENGINE_WALK_REACH,
    R_ENGINE_WALK_SCREEN,
    R_ENGINE_WALK_SLEEP,
    R_ENGINE_WALK_SLICES,
    R_ENGINE_WALK_TILES,
    R_ENGINE_WALK_TURNED,
    R_ENGINE_WARM_TANGENT_RHO,
    R_ENGINE_WORK_COUNTERS,
    R_ENGINE_WORK_JIT_THRESHOLD,
    R_ENGINE_ZERO_AXIS_ROWS,
    R_INTERFACE_BOOT_PACK,
    R_INTERFACE_CAMERA,
    R_INTERFACE_CLOCK,
    R_INTERFACE_EPOCH,
    R_INTERFACE_LAYOUT_STATS,
    R_INTERFACE_PLACE_ID,
    R_INTERFACE_PLAYER,
    R_INTERFACE_PLAYER_DISPLAY,
    R_INTERFACE_PLAYER_ID,
    R_INTERFACE_REAL_CLOCK,
    R_INTERFACE_ROBLOX_CONTENT,
    R_INTERFACE_ROTATION_CLIPPING,
    R_INTERFACE_SCREEN_UISCALE,
    R_INTERFACE_VERBOSE,
}

/// The variables no run reads during a job, each read with `std::env` where it is: where a process keeps its
/// state and caches, its service, its asset worker and its host link (read once, before any job), its profilers (which write
/// their own files, never a run's output), the children of tests, and the physics helpers' thread count (world/physics/parallel.rs:
/// the same result bits at any count). A name here is never a [`Key`].
pub const PROCESS: &[&str] = &[
    "RAYON_NUM_THREADS",
    "R_ENGINE_ASSET_WORKER",
    "R_ENGINE_ASSET_WORKER_ARGS",
    "R_ENGINE_ASSET_WORKER_ERROR",
    "R_ENGINE_BATCH_STREAM",
    "R_ENGINE_BYTECODE_CACHE",
    "R_ENGINE_CALIBRATE_SESSIONS",
    "R_ENGINE_CLIENT_PROFILE_TEST_CHILD",
    "R_ENGINE_CLIP_WARM",
    "R_ENGINE_ENV_TRACK",
    "R_ENGINE_HOST_CALL",
    "R_ENGINE_HOST_TOKEN",
    "R_ENGINE_HW_COUNTERS",
    "R_ENGINE_HW_PIN",
    "R_ENGINE_JOB_PARALLEL_TOKENS",
    "R_ENGINE_LAUNCH_PROFILE_CHILD",
    "R_ENGINE_MODSTORE_FROZEN_CHILD",
    "R_ENGINE_MODSTORE_HOLD_LOCK",
    "R_ENGINE_MODSTORE_HOLD_READY",
    "R_ENGINE_MODSTORE_STRESS_DIR",
    "R_ENGINE_MODSTORE_STRESS_TRIES",
    "R_ENGINE_MODSTORE_STRESS_WORKER",
    "R_ENGINE_MODSTORE_STRESS_WORKERS",
    "R_ENGINE_PARENT_WATCH",
    "R_ENGINE_PROFILE",
    "R_ENGINE_PROFILE_COUNTERS",
    "R_ENGINE_PROFILE_OUT",
    "R_ENGINE_PROFILE_TOOL_HARNESS",
    "R_ENGINE_SERVE_IDLE",
    "R_ENGINE_SERVE_WORKERS",
    "R_ENGINE_SERVICE_LINK",
    "R_ENGINE_SHARED_CACHE",
    "R_ENGINE_SNAPSHOT_PLAN_CACHE",
    "R_ENGINE_VM_ASSERT_TEST_CHILD",
    "R_INTERFACE_BOUNDARY_PROFILE",
    "R_INTERFACE_CACHE_DIR",
    "R_INTERFACE_CHARGE_TALLY",
    "R_INTERFACE_ENGINE_DUMP",
    "R_INTERFACE_ENGINE_TIMINGS",
    "R_INTERFACE_LUAU_ALLOC_PROFILE",
    "R_INTERFACE_LUAU_ALLOC_STEP",
    "R_INTERFACE_LUAU_PROFILE",
    "R_INTERFACE_LUAU_PROFILE_CLOCK",
    "R_INTERFACE_LUAU_PROFILE_UNIT",
    "R_INTERFACE_PROFILE_CALLBACKS",
    "R_INTERFACE_STATE_DIR",
];

const COUNT: usize = NAMES.len();
const WORDS: usize = COUNT.div_ceil(64);

impl Key {
    /// The environment variable's name
    pub fn name(self) -> &'static str {
        NAMES[self as usize]
    }

    /// The key of a variable's name
    pub fn from_name(name: &str) -> Option<Key> {
        NAMES.iter().position(|known| *known == name).map(|index| ALL[index])
    }

    fn word_bit(self) -> (usize, u64) {
        (self as usize / 64, 1u64 << (self as usize % 64))
    }
}

/// Every key's name, in order
pub fn names() -> &'static [&'static str] {
    NAMES
}

/// One job's view of the switches: its own values and what it read
pub struct Job {
    /// By key: `Some(Some(value))` set to `value`, `Some(None)` unset, `None` the process's
    overrides: Box<[Option<Option<OsString>>]>,
    reads: [AtomicU64; WORDS],
    unknown: AtomicBool,
}

/// What a job read: the names of the keys, in order, and whether that list is complete
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reads {
    pub names: Vec<&'static str>,
    pub complete: bool,
}

impl Job {
    /// A job whose keys of `overrides` are set to their values (`None`: unset) in place of the process's. A name that is no
    /// key is refused: nothing reads it through here, so the job could not have it.
    pub fn new<'a>(overrides: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Result<Arc<Job>, String> {
        let mut table: Vec<Option<Option<OsString>>> = vec![None; COUNT];
        for (name, value) in overrides {
            if name == "RAYON_NUM_THREADS" {
                return Err("envOverrides: RAYON_NUM_THREADS is the process's; a job asks for its physics threads with maxThreads".into());
            }
            let Some(key) = Key::from_name(name) else {
                return Err(format!("envOverrides: {name} is not a switch a run reads (src/env_track.rs lists them)"));
            };
            table[key as usize] = Some(value.map(OsString::from));
        }
        Ok(Arc::new(Job { overrides: table.into_boxed_slice(), reads: [const { AtomicU64::new(0) }; WORDS], unknown: AtomicBool::new(false) }))
    }

    /// The keys this job sets, as bits
    fn overridden(&self) -> [u64; WORDS] {
        let mut bits = [0; WORDS];
        for (index, own) in self.overrides.iter().enumerate() {
            if own.is_some() {
                bits[index / 64] |= 1 << (index % 64);
            }
        }
        bits
    }

    /// The keys this job read so far, with those read outside any job
    pub fn reads(&self) -> Reads {
        let mut names = Vec::new();
        for key in ALL {
            let (word, bit) = key.word_bit();
            if (self.reads[word].load(Ordering::Relaxed) | AMBIENT[word].load(Ordering::Relaxed)) & bit != 0 {
                names.push(key.name());
            }
        }
        let complete = tracking() && !self.unknown.load(Ordering::Relaxed) && !AMBIENT_UNKNOWN.load(Ordering::Relaxed);
        Reads { names, complete }
    }
}

/// The thread's job, the keys it noted for that job already and the keys the job sets (so a switch read every step costs two
/// tests unless the job sets it)
struct Here {
    job: RefCell<Option<Arc<Job>>>,
    seen: Cell<[u64; WORDS]>,
    overridden: Cell<[u64; WORDS]>,
}

thread_local! {
    static HERE: Here = const { Here { job: RefCell::new(None), seen: Cell::new([0; WORDS]), overridden: Cell::new([0; WORDS]) } };
}

/// Keys read outside any job: every job counts them as read
static AMBIENT: [AtomicU64; WORDS] = [const { AtomicU64::new(0) }; WORDS];
static AMBIENT_UNKNOWN: AtomicBool = AtomicBool::new(false);

/// `R_ENGINE_ENV_TRACK=0` stops the noting: every job's list is then empty and incomplete
fn tracking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("R_ENGINE_ENV_TRACK").is_none_or(|value| value != "0"))
}

/// Notes `key` as read by the thread's job (outside any job: by every job), once a job
fn note(here: &Here, key: Key) {
    if !tracking() {
        return;
    }
    let (word, bit) = key.word_bit();
    let mut seen = here.seen.get();
    seen[word] |= bit;
    here.seen.set(seen);
    match here.job.borrow().as_deref() {
        Some(job) => job.reads[word].fetch_or(bit, Ordering::Relaxed),
        None => AMBIENT[word].fetch_or(bit, Ordering::Relaxed),
    };
}

/// `f` of the thread's job's own value of `key` (`Some`: set, or unset) or of `None` (the process's is the value), `key` noted
/// as read
fn job_value<R>(key: Key, f: impl FnOnce(Option<Option<&OsStr>>) -> R) -> R {
    #[cfg(test)]
    READS_HERE.with(|count| count.set(count.get() + 1));
    let (word, bit) = key.word_bit();
    let mut f = Some(f);
    let own = HERE.try_with(|here| {
        if here.seen.get()[word] & bit == 0 {
            note(here, key);
        }
        if here.overridden.get()[word] & bit == 0 {
            return None;
        }
        let job = here.job.borrow();
        let value = job.as_ref().and_then(|job| job.overrides[key as usize].as_ref()).map(|value| value.as_deref());
        f.take().map(|f| f(value))
    });
    match (own, f.take()) {
        (Ok(Some(result)), _) => result,
        (Ok(None), Some(f)) => f(None),
        // (a read while the thread's locals are going: outside any job)
        (Err(_), Some(f)) => {
            AMBIENT[word].fetch_or(bit, Ordering::Relaxed);
            f(None)
        }
        (_, None) => unreachable!("job_value's function runs once"),
    }
}

/// `f` of `key`'s value now (the job's, else the process's as `std::env::var_os` reads it), noted as read
pub fn with_os<R>(key: Key, f: impl FnOnce(Option<&OsStr>) -> R) -> R {
    job_value(key, |own| match own {
        Some(value) => f(value),
        None => f(std::env::var_os(key.name()).as_deref()),
    })
}

/// `f` of `key`'s value now as text (`None`: unset or not Unicode, as `std::env::var(..).ok()`), noted as read
pub fn with<R>(key: Key, f: impl FnOnce(Option<&str>) -> R) -> R {
    with_os(key, |value| f(value.and_then(OsStr::to_str)))
}

/// `key`'s value now, as `std::env::var_os` reads it (the job's own first), noted as read
pub fn var_os(key: Key) -> Option<OsString> {
    with_os(key, |value| value.map(OsStr::to_os_string))
}

/// `key`'s value now as text, as `std::env::var(..).ok()` reads it (the job's own first), noted as read
pub fn var(key: Key) -> Option<String> {
    with(key, |value| value.map(str::to_owned))
}

/// A switch a process reads once: `f` of the process's value, kept in the switch's `cell` (as its `OnceLock` kept it before),
/// unless the thread's job sets its own, which is `f`'s then. Noted as read every time.
pub fn cached<T: Copy>(key: Key, cell: &OnceLock<T>, f: impl Fn(Option<&str>) -> T) -> T {
    job_value(key, |own| match own {
        Some(value) => f(value.and_then(OsStr::to_str)),
        None => *cell.get_or_init(|| f(std::env::var(key.name()).ok().as_deref())),
    })
}

/// [`cached`] of a switch read as `std::env::var_os` reads it
pub fn cached_os<T: Copy>(key: Key, cell: &OnceLock<T>, f: impl Fn(Option<&OsStr>) -> T) -> T {
    job_value(key, |own| match own {
        Some(value) => f(value),
        None => *cell.get_or_init(|| f(std::env::var_os(key.name()).as_deref())),
    })
}

/// A variable read through its name: a key's as [`var_os`] reads it; a `R_ENGINE_`/`R_INTERFACE_` name that is neither a key nor a
/// [`PROCESS`] variable marks the job's list incomplete; any other name is the process's.
pub fn var_os_named(name: &str) -> Option<OsString> {
    if let Some(key) = Key::from_name(name) {
        return var_os(key);
    }
    if (name.starts_with("R_ENGINE_") || name.starts_with("R_INTERFACE_")) && !PROCESS.contains(&name) {
        note_unknown();
    }
    std::env::var_os(name)
}

/// [`var_os_named`] as text (`std::env::var(..).ok()`)
pub fn var_named(name: &str) -> Option<String> {
    var_os_named(name).and_then(|value| value.into_string().ok())
}

fn note_unknown() {
    match HERE.try_with(|here| here.job.borrow().as_ref().map(|job| job.unknown.store(true, Ordering::Relaxed)).is_some()) {
        Ok(true) => {}
        _ => AMBIENT_UNKNOWN.store(true, Ordering::Relaxed),
    }
}

/// The thread's job until this is dropped (then the one before it): [`enter`]
pub struct Entered {
    previous: Option<Arc<Job>>,
    seen: [u64; WORDS],
    overridden: [u64; WORDS],
}

/// Makes `job` the thread's (`None`: no job) until the returned guard drops
pub fn enter(job: Option<Arc<Job>>) -> Entered {
    let overridden = job.as_deref().map_or([0; WORDS], Job::overridden);
    HERE.with(|here| Entered { previous: here.job.replace(job), seen: here.seen.replace([0; WORDS]), overridden: here.overridden.replace(overridden) })
}

impl Drop for Entered {
    fn drop(&mut self) {
        let previous = self.previous.take();
        let (seen, overridden) = (self.seen, self.overridden);
        let _ = HERE.try_with(|here| {
            here.job.replace(previous);
            here.seen.set(seen);
            here.overridden.set(overridden);
        });
    }
}

/// The thread's job (a helper thread working for it adopts it: [`adopt`])
pub fn current() -> Option<Arc<Job>> {
    HERE.try_with(|here| here.job.borrow().clone()).ok().flatten()
}

/// Makes `job` (`None`: no job) this thread's from now on, unless it is already: a physics helper thread runs each task in the
/// view of the thread that dispatched it (world/physics/parallel.rs), so its job changes only when another job's tasks come
pub fn adopt(job: Option<&Arc<Job>>) {
    let _ = HERE.try_with(|here| {
        let same = match (here.job.borrow().as_ref(), job) {
            (Some(own), Some(job)) => Arc::ptr_eq(own, job),
            (None, None) => true,
            _ => false,
        };
        if !same {
            here.job.replace(job.cloned());
            here.seen.set([0; WORDS]);
            here.overridden.set(job.map_or([0; WORDS], |job| job.overridden()));
        }
    });
}

#[cfg(test)]
thread_local! {
    static READS_HERE: Cell<u64> = const { Cell::new(0) };
}

/// How many switch reads this thread made (tests: what the reads cost a job)
#[cfg(test)]
pub(crate) fn reads_here() -> u64 {
    READS_HERE.with(Cell::get)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The registry is in name order, without repeats, and shares no name with [`PROCESS`]
    #[test]
    fn the_keys_are_sorted_and_apart_from_the_process_variables() {
        assert!(NAMES.windows(2).all(|pair| pair[0] < pair[1]), "keys out of order or repeated");
        assert!(PROCESS.windows(2).all(|pair| pair[0] < pair[1]), "process variables out of order or repeated");
        for name in PROCESS {
            assert!(Key::from_name(name).is_none(), "{name} is both a key and a process variable");
        }
        assert_eq!(Key::from_name("R_ENGINE_PHYSICS_WORLD_PHASE"), Some(Key::R_ENGINE_PHYSICS_WORLD_PHASE));
        assert_eq!(Key::R_ENGINE_TURN_MAP.name(), "R_ENGINE_TURN_MAP");
    }

    /// A job's values take the place of the process's on its thread alone, unset included; it notes what it read, other threads
    /// and jobs see none of it, and a cached switch keeps the process's value for every reader without a value of its own
    #[test]
    fn a_job_reads_its_own_values_and_notes_them() {
        static CELL: OnceLock<bool> = OnceLock::new();
        let job = Job::new([("R_ENGINE_PHYSICS_WORLD_PHASE", Some("2")), ("R_ENGINE_TURN_MAP", Some("0")), ("R_ENGINE_FROZEN_CLOCK", None)]).unwrap();
        let other = Job::new([]).unwrap();
        let process_turn_map = std::env::var("R_ENGINE_TURN_MAP").as_deref() != Ok("0");
        {
            let _here = enter(Some(job.clone()));
            assert_eq!(var(Key::R_ENGINE_PHYSICS_WORLD_PHASE).as_deref(), Some("2"));
            assert_eq!(var(Key::R_ENGINE_FROZEN_CLOCK), None);
            assert!(!cached(Key::R_ENGINE_TURN_MAP, &CELL, |value| value != Some("0")));
            // (another thread has no job: the process's values, and nothing noted for this job)
            let seen_elsewhere = std::thread::spawn(|| var(Key::R_ENGINE_PHYSICS_WORLD_PHASE)).join().unwrap();
            assert_eq!(seen_elsewhere, std::env::var("R_ENGINE_PHYSICS_WORLD_PHASE").ok());
            {
                let _nested = enter(Some(other.clone()));
                assert_eq!(cached(Key::R_ENGINE_TURN_MAP, &CELL, |value| value != Some("0")), process_turn_map);
            }
            // (back in the first job: its values again)
            assert_eq!(var(Key::R_ENGINE_PHYSICS_WORLD_PHASE).as_deref(), Some("2"));
        }
        let reads = job.reads();
        for name in ["R_ENGINE_FROZEN_CLOCK", "R_ENGINE_PHYSICS_WORLD_PHASE", "R_ENGINE_TURN_MAP"] {
            assert!(reads.names.contains(&name), "{name} not noted: {reads:?}");
        }
        // (the other job read the turn map alone; the phase it never read is not its, unless read outside any job)
        let other_reads = other.reads();
        assert!(other_reads.names.contains(&"R_ENGINE_TURN_MAP"));
        let (word, bit) = Key::R_ENGINE_PHYSICS_WORLD_PHASE.word_bit();
        assert_eq!(other_reads.names.contains(&"R_ENGINE_PHYSICS_WORLD_PHASE"), AMBIENT[word].load(Ordering::Relaxed) & bit != 0);
        assert!(Job::new([("NOT_A_SWITCH", Some("1"))]).is_err());
        assert!(Job::new([("RAYON_NUM_THREADS", Some("1"))]).is_err());
    }

    /// A `R_ENGINE_` name read through its name that is no key leaves the job's list incomplete; a key's or a process variable's does not
    #[test]
    fn an_unknown_switch_makes_the_list_incomplete() {
        let job = Job::new([("R_ENGINE_PHYSICS", Some("1"))]).unwrap();
        let _here = enter(Some(job.clone()));
        assert_eq!(var_named("R_ENGINE_PHYSICS").as_deref(), Some("1"));
        let _ = var_os_named("R_ENGINE_PROFILE");
        let _ = var_os_named("PATH");
        let complete_before = job.reads().complete;
        let _ = var_os_named("R_ENGINE_SOMETHING_NEW");
        assert!(!job.reads().complete);
        assert!(complete_before || !tracking() || AMBIENT_UNKNOWN.load(Ordering::Relaxed));
    }

    /// A helper thread takes on the job of each thread that dispatches to it, notes its reads for that job, and has the
    /// process's values again once a thread with no job dispatches
    #[test]
    fn a_helper_adopts_each_dispatchers_job() {
        let first = Job::new([("R_ENGINE_TURN_MAP", Some("0"))]).unwrap();
        let second = Job::new([("R_ENGINE_TURN_MAP", Some("1"))]).unwrap();
        let (first_here, second_here) = (first.clone(), second.clone());
        std::thread::spawn(move || {
            adopt(Some(&first_here));
            assert_eq!(var(Key::R_ENGINE_TURN_MAP).as_deref(), Some("0"));
            adopt(Some(&first_here));
            assert_eq!(var(Key::R_ENGINE_TURN_MAP).as_deref(), Some("0"));
            adopt(Some(&second_here));
            assert_eq!(var(Key::R_ENGINE_TURN_MAP).as_deref(), Some("1"));
            adopt(None);
            assert_eq!(var(Key::R_ENGINE_TURN_MAP), std::env::var("R_ENGINE_TURN_MAP").ok());
            assert!(current().is_none());
        })
        .join()
        .unwrap();
        assert!(first.reads().names.contains(&"R_ENGINE_TURN_MAP"));
        assert!(second.reads().names.contains(&"R_ENGINE_TURN_MAP"));
    }

    /// A file's lines that are no test and no comment: an item marked `#[cfg(test)]` is skipped to the line its braces close
    /// on (or its `;`)
    fn production_lines(text: &str) -> Vec<(usize, &str)> {
        let mut out = Vec::new();
        let mut lines = text.lines().enumerate();
        while let Some((index, line)) = lines.next() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("#[cfg(test)]") {
                let (mut depth, mut opened) = (0i32, false);
                for (_, item) in lines.by_ref() {
                    for ch in item.chars() {
                        match ch {
                            '{' => {
                                depth += 1;
                                opened = true;
                            }
                            '}' => depth -= 1,
                            _ => {}
                        }
                    }
                    if (opened && depth <= 0) || (!opened && item.trim_end().ends_with(';')) {
                        break;
                    }
                }
                continue;
            }
            if !trimmed.starts_with("//") {
                out.push((index, line));
            }
        }
        out
    }

    /// Every environment read in `src/` of a `R_ENGINE_`/`R_INTERFACE_` variable must go through this module (a [`Key`]) or be listed in
    /// [`PROCESS`]; in the world and the recorder no raw `std::env` read is left at all (a switch read there by a name a
    /// scan cannot see would be untracked). Each failure prints the `file:line` and exact one-line fix.
    #[test]
    fn every_switch_read_is_tracked() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    files.push(path);
                }
            }
        }
        files.sort();
        // Two controller switches being migrated on separate branches: report-only solely while
        // not yet in `Key` (once added to `Key`, `Key::from_name` matches first and enforces strictly).
        const PENDING_MIGRATION: &[&str] = &["R_ENGINE_CONTROLLER_DISC_F32", "R_ENGINE_CONTROLLER_RAMP_DT"];
        let mut problems = Vec::new();
        for file in files {
            let relative = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            if relative == "env_track.rs" || name == "tests.rs" || name.ends_with("_tests.rs") || relative.contains("/tests/") || relative.ends_with("collide/differential.rs") {
                continue;
            }
            let strict = relative.starts_with("world/") || relative.starts_with("record/");
            let text = std::fs::read_to_string(&file).unwrap();
            for (index, line) in production_lines(&text) {
                for call in ["env::var(", "env::var_os("] {
                    let is_os = call == "env::var_os(";
                    let (read_fn, cached_fn) = if is_os { ("var_os", "cached_os") } else { ("var", "cached") };
                    let mut rest = line;
                    while let Some(at) = rest.find(call) {
                        let argument = rest[at + call.len()..].trim_start();
                        rest = &rest[at + call.len()..];
                        let literal = argument.strip_prefix('"').and_then(|text| text.split('"').next());
                        match literal {
                            Some(variable) if PROCESS.contains(&variable) => {}
                            Some(variable) if Key::from_name(variable).is_some() => problems.push(format!(
                                "src/{relative}:{}: {variable} read past env_track -> replace with env_track::{read_fn}(Key::{variable}) (or env_track::{cached_fn}(Key::{variable}, &CELL, ...))",
                                index + 1
                            )),
                            Some(variable) if PENDING_MIGRATION.contains(&variable) => {
                                eprintln!(
                                    "env_track (pending migration): src/{relative}:{}: {variable} not yet migrated -> add `{variable},` in name order to `keys!` in src/env_track.rs and read via env_track::{read_fn}(Key::{variable}) (or env_track::{cached_fn}(Key::{variable}, &CELL, ...))",
                                    index + 1
                                );
                            }
                            Some(variable) if variable.starts_with("R_ENGINE_") || variable.starts_with("R_INTERFACE_") => problems.push(format!(
                                "src/{relative}:{}: {variable} is untracked -> add `{variable},` in name order to `keys!` in src/env_track.rs (or to `PROCESS` if process-only) and read via env_track::{read_fn}(Key::{variable}) (or env_track::{cached_fn}(Key::{variable}, &CELL, ...))",
                                index + 1
                            )),
                            _ if strict => problems.push(format!(
                                "src/{relative}:{}: dynamic env read in {relative} past env_track -> route through env_track::{read_fn}(Key::...) or env_track::{read_fn}_named(...)",
                                index + 1
                            )),
                            _ => {}
                        }
                    }
                }
            }
        }
        assert!(
            problems.is_empty(),
            "untracked environment reads (apply each fix below):\n{}",
            problems.join("\n")
        );
    }
}
