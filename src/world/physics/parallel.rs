//! Dedicated affinity-aware warm worker pool and work-based scheduling policy for physics.
//!
//! Physics substeps run 4 times per 60 Hz frame with short microsecond-scale barriers. Sharing
//! rayon's global I/O/precompile pool caused severe OS scheduler and Windows EcoQoS wake stalls
//! (10–500 ms frames on loaded machines) and oversubscribed processes pinned by affinity masks.
//! This module keeps physics threading isolated:
//! - Workers are spawned lazily only when a scene exceeds a measured break-even work threshold;
//!   small scenes and physics-off runs spawn zero threads and pay zero synchronization cost.
//! - Dispatch uses a lock-free generation-stamped atomic work queue (`OPEN | in_flight | epoch`):
//!   the calling thread runs work immediately alongside awake workers, closes `OPEN` as soon as
//!   all tasks are claimed, and never blocks on a parked/EcoQoS worker that failed to wake in time.
//! - Workers stay warm in a short bounded spin across substeps inside [`StepGuard`] and park
//!   immediately on guard drop (before DOM publication and idle frames) for 0% idle CPU.
//! - All parallel stages preserve deterministic item/island order so traces are bit-identical
//!   regardless of worker count (1, 2, 4, 8) or adaptive contention throttling.
//! - An `r-engine run --batch-stream` job (record/batch_stream.rs) runs on its own thread with a pool of its own, and
//!   takes helpers from the process's thread tokens while they are free ([`enter_job`]): light jobs
//!   one thread each, a heavy one its `maxThreads` once the stream's other jobs leave tokens free.

use std::any::Any;
use std::cell::{Cell, UnsafeCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

/// Maximum total participants (calling thread + up to 15 helper threads).
pub(super) const MAX_WORKERS: usize = 16;
const MAX_HELPERS: usize = MAX_WORKERS - 1;
/// Default worker cap when `RAYON_NUM_THREADS` is unset (matches `serve::size_pool`).
const DEFAULT_MAX_WORKERS: usize = 8;
/// Maximum parallel work chunks per dispatch (fits on stack with zero heap allocation).
pub(super) const MAX_CHUNKS: usize = 32;

/// Solver work weights (1 unit ~= 1 scalar PGS equation sweep ~= 2-3 ns).
pub(super) const SOLVER_EXT_ROW_WORK: usize = 12;
pub(super) const SOLVER_CONTACT_ROW_WORK: usize = 36;
pub(super) const SOLVER_CONTACT_BIAS_WORK: usize = 4;

/// Solver break-even thresholds (calibrated against single-thread solve + gather/scatter cost).
/// 512 uncoupled external rows (`movers-grouped`) = 6,144 units; 200-walker crowds (`walking-cost`
/// ~14.4k ext, `walk-200` ~28.8k contacts); small 100-box / 200-ball piles (`perf/pile-100` ~56k,
/// `perf/bowl-200` ~54k) all stay strictly serial. Multi-island piles (`pile-1000-fall` ~160k,
/// `pile-3000-fall` ~480k) and two-wall `blast-500` (~140k) scale across cores.
pub(super) const SOLVER_MIN_TOTAL_WORK: usize = 80_000;
pub(super) const SOLVER_MIN_OFF_CRITICAL_WORK: usize = 36_000;
pub(super) const SOLVER_TARGET_BATCH_WORK: usize = 32_000;

/// Narrowphase break-even thresholds (1 unit ~= 1 Ball-Ball test ~= 3-4 ns).
pub(super) const NARROW_MIN_PAIRS: usize = 64;
pub(super) const NARROW_MIN_TOTAL_WORK: usize = 24_000;
pub(super) const NARROW_TARGET_CHUNK_WORK: usize = 8_000;

/// Broadphase break-even thresholds (1 unit ~= 1 AABB/BVH test ~= 3-5 ns).
pub(super) const BROAD_MIN_ACTIVE: usize = 384;
pub(super) const BROAD_MIN_TOTAL_WORK: usize = 40_000;
pub(super) const BROAD_TARGET_CHUNK_WORK: usize = 16_000;

// Bounded warm spin durations (ns): keep workers hot across back-to-back substeps inside a frame,
// but park immediately when a step ends or if the main thread is delayed. Under OS EcoQoS / idle
// priority (e.g. background job rate-limiting), keep spin windows tiny so idle spins never consume
// CPU rate-control quota.
const WORKER_WARM_SPIN_NS: u64 = 150_000;
const ECO_WORKER_WARM_SPIN_NS: u64 = 15_000;
const MAIN_JOIN_SPIN_NS: u64 = 80_000;
const ECO_MAIN_JOIN_SPIN_NS: u64 = 20_000;

// Refresh OS affinity / EcoQoS budget once every 64 frames (~1 s at 60 Hz) instead of making
// Win32 syscalls on every 60 Hz frame of tiny scenes.
const BUDGET_REFRESH_FRAMES: u32 = 64;

// Adaptive EcoQoS / contention guard: track net join-wait debt (`wait_ns - est_saved_ns`) across
// dispatches so isolated OS quantum preemptions on busy machines do not pin the pool serial, while
// sustained contention or hard OS/EcoQoS freezes halve the active worker cap promptly and recover
// smoothly back to the active budget.
const MIN_STALL_WAIT_NS: u64 = 500_000;
const ECO_MIN_STALL_WAIT_NS: u64 = 250_000;
const HARD_STALL_WAIT_NS: u64 = 10_000_000;
const ECO_HARD_STALL_WAIT_NS: u64 = 3_000_000;
const STALL_DEBT_LIMIT_US: u32 = 10_000;
const ECO_STALL_DEBT_LIMIT_US: u32 = 3_000;
const CLEAN_RECOVERY_DISPATCHES: u32 = 16;
const THROTTLE_COOLDOWN_FRAMES: u32 = 8;
const ECO_THROTTLE_COOLDOWN_FRAMES: u32 = 16;
const MAX_BACKOFF_SHIFT: u32 = 2;

// `state` bit layout: bit 0 = OPEN, bits 1..EPOCH_SHIFT = in_flight, bits EPOCH_SHIFT.. = epoch.
#[cfg(target_pointer_width = "64")]
const EPOCH_SHIFT: u32 = 16;
#[cfg(not(target_pointer_width = "64"))]
const EPOCH_SHIFT: u32 = 12;

const OPEN_BIT: usize = 1;
const IN_FLIGHT_ONE: usize = 2;
const IN_FLIGHT_MASK: usize = ((1usize << EPOCH_SHIFT) - 1) & !OPEN_BIT;
const EPOCH_MASK: usize = usize::MAX >> EPOCH_SHIFT;

/// Planned batch/worker counts for the parallel island solver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SolverPlan {
    pub workers: usize,
    pub batches: usize,
}

/// Planned worker and chunk counts for parallel narrowphase or broadphase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ChunkPlan {
    pub workers: usize,
    pub chunks: usize,
}

/// Decide worker and batch counts for the island solver using work units and Amdahl critical path.
/// Never splits when total work is below break-even or when work outside the largest island
/// (`total_work - largest_work`) cannot repay dispatch and gather/scatter overhead.
pub(super) fn plan_solver(total_work: usize, largest_work: usize, island_count: usize, max_workers: usize) -> SolverPlan {
    if max_workers < 2 || island_count < 2 || total_work < SOLVER_MIN_TOTAL_WORK {
        return SolverPlan { workers: 1, batches: 1 };
    }
    let off_critical = total_work.saturating_sub(largest_work);
    if off_critical < SOLVER_MIN_OFF_CRITICAL_WORK {
        return SolverPlan { workers: 1, batches: 1 };
    }
    // Makespan is lower-bounded by `largest_work`; workers past `ceil(total_work / largest_work)`
    // cannot shrink the critical path.
    let critical_cap = total_work.div_ceil(largest_work.max(1));
    let work_cap = (total_work / SOLVER_TARGET_BATCH_WORK).min(1 + off_critical / SOLVER_MIN_OFF_CRITICAL_WORK);
    let workers = max_workers.min(island_count).min(critical_cap).min(work_cap);
    if workers < 2 {
        return SolverPlan { workers: 1, batches: 1 };
    }
    // When islands are small relative to a worker's share, emit 2x micro-batches so dynamic atomic
    // claiming balances irregular convergence and tolerates OS preemption without stalling.
    let batches = if largest_work.saturating_mul(workers).saturating_mul(2) <= total_work {
        (workers * 2).min(island_count).min(total_work / SOLVER_TARGET_BATCH_WORK).min(MAX_CHUNKS).max(workers)
    } else {
        workers.min(MAX_CHUNKS)
    };
    SolverPlan { workers, batches }
}

/// Decide worker and chunk counts for narrowphase pair evaluation.
pub(super) fn plan_narrowphase(total_work: usize, pair_count: usize, max_workers: usize) -> ChunkPlan {
    if max_workers < 2 || pair_count < NARROW_MIN_PAIRS || total_work < NARROW_MIN_TOTAL_WORK {
        return ChunkPlan { workers: 1, chunks: 1 };
    }
    let workers = max_workers.min(total_work / NARROW_TARGET_CHUNK_WORK).min(pair_count);
    if workers < 2 {
        return ChunkPlan { workers: 1, chunks: 1 };
    }
    let min_chunk_work = (NARROW_TARGET_CHUNK_WORK / 2).max(1);
    let chunks = (workers * 2).min(total_work / min_chunk_work).min(pair_count).min(MAX_CHUNKS).max(workers);
    ChunkPlan { workers, chunks }
}

/// Decide worker and chunk counts for broadphase active-proxy queries.
pub(super) fn plan_broadphase(total_work: usize, active_count: usize, max_workers: usize) -> ChunkPlan {
    if max_workers < 2 || active_count < BROAD_MIN_ACTIVE || total_work < BROAD_MIN_TOTAL_WORK {
        return ChunkPlan { workers: 1, chunks: 1 };
    }
    let workers = max_workers.min(total_work / BROAD_TARGET_CHUNK_WORK);
    if workers < 2 {
        return ChunkPlan { workers: 1, chunks: 1 };
    }
    let chunks = (workers * 4).min(active_count / 32).min(MAX_CHUNKS).max(workers);
    ChunkPlan { workers, chunks }
}

/// Detect usable logical CPUs and OS throttling (EcoQoS / idle priority) for this process.
#[cfg(windows)]
fn host_cpu_budget() -> (usize, bool) {
    #[repr(C)]
    struct PowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }
    const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
    const PROCESS_POWER_THROTTLING: u32 = 4;
    const EXECUTION_SPEED: u32 = 0x1;

    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetProcessAffinityMask(process: *mut std::ffi::c_void, process_mask: *mut usize, system_mask: *mut usize) -> i32;
        fn GetPriorityClass(process: *mut std::ffi::c_void) -> u32;
        fn GetProcessInformation(process: *mut std::ffi::c_void, class: u32, info: *mut std::ffi::c_void, size: u32) -> i32;
    }

    let avail = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut process_mask = 0usize;
    let mut system_mask = 0usize;
    let mut throttle = PowerThrottlingState { version: 1, control_mask: 0, state_mask: 0 };
    // Safety: `GetCurrentProcess` returns a valid pseudo-handle; all output buffers are valid stack
    // locals matching the exact documented Win32 sizes.
    let (aff_ok, prio, eco_ok) = unsafe {
        let proc = GetCurrentProcess();
        let aff = GetProcessAffinityMask(proc, &mut process_mask, &mut system_mask);
        let p = GetPriorityClass(proc);
        let eco = GetProcessInformation(
            proc,
            PROCESS_POWER_THROTTLING,
            (&mut throttle as *mut PowerThrottlingState).cast(),
            std::mem::size_of::<PowerThrottlingState>() as u32,
        );
        (aff, p, eco)
    };
    let cpus = if aff_ok != 0 && process_mask != 0 {
        (process_mask.count_ones() as usize).min(avail)
    } else {
        avail
    };
    let eco = prio == IDLE_PRIORITY_CLASS
        || (eco_ok != 0 && (throttle.state_mask & EXECUTION_SPEED) != 0);
    (cpus.max(1), eco)
}

#[cfg(not(windows))]
fn host_cpu_budget() -> (usize, bool) {
    (std::thread::available_parallelism().map_or(1, |n| n.get()).max(1), false)
}

fn parse_env_threads(raw: &str) -> Option<usize> {
    // Match Rayon's `RAYON_NUM_THREADS=0` semantics ("choose automatically").
    raw.trim().parse::<usize>().ok().filter(|&n| n > 0)
}

/// Cached `RAYON_NUM_THREADS` override (process env does not change during a run).
fn env_num_threads() -> Option<usize> {
    static ENV_THREADS: OnceLock<Option<usize>> = OnceLock::new();
    *ENV_THREADS.get_or_init(|| std::env::var("RAYON_NUM_THREADS").ok().as_deref().and_then(parse_env_threads))
}

/// Effective worker limit and OS-throttling state for the calling thread.
/// Respects explicit `rayon::ThreadPool::install` contexts (unit tests), `RAYON_NUM_THREADS`,
/// live CPU affinity masks, and OS EcoQoS / idle-priority throttling.
fn effective_budget() -> (usize, bool) {
    if rayon::current_thread_index().is_some() {
        return (rayon::current_num_threads().clamp(1, MAX_WORKERS), false);
    }
    if let Some((threads, max)) = job_budget() {
        return if max > 1 { (threads, host_cpu_budget().1) } else { (1, false) };
    }
    let env = env_num_threads();
    if let Some(n) = env && n <= 1 {
        return (1, false);
    }
    let (cpus, eco) = host_cpu_budget();
    if let Some(n) = env {
        return (n.clamp(1, MAX_WORKERS), eco);
    }
    // Under OS EcoQoS / idle priority, stay within physical cores (avoid SMT oversubscription and
    // Windows Job Object CPU rate-control freezes); otherwise scale up to `DEFAULT_MAX_WORKERS`.
    let cap = if eco {
        (cpus / 2).clamp(1, 4)
    } else {
        cpus.clamp(1, DEFAULT_MAX_WORKERS)
    };
    (cap, eco)
}

/// Current worker budget visible to physics stages inside or outside a [`StepGuard`].
pub(super) fn max_workers() -> usize {
    STEP_TLS.with(|tls| {
        if tls.depth.get() > 0 {
            tls.max_workers.get()
        } else {
            effective_budget().0
        }
    })
}

/// Effective worker budget after applying the pool's adaptive contention cap (if leased).
pub(super) fn active_workers() -> usize {
    let base = max_workers();
    if base < 2 {
        return 1;
    }
    // Inside explicit test pools (`rayon::ThreadPool::install`), honor the exact requested count.
    if rayon::current_thread_index().is_some() {
        return base;
    }
    if let Some(pool) = current_pool() {
        base.min(pool.throttle_cap.load(Ordering::Relaxed).max(1))
    } else {
        base
    }
}

struct StepTls {
    depth: Cell<u32>,
    step_id: Cell<u64>,
    max_workers: Cell<usize>,
    eco: Cell<bool>,
    holds_pool: Cell<bool>,
    in_dispatch: Cell<bool>,
    refresh_countdown: Cell<u32>,
}

thread_local! {
    static STEP_TLS: StepTls = const {
        StepTls {
            depth: Cell::new(0),
            step_id: Cell::new(0),
            max_workers: Cell::new(1),
            eco: Cell::new(false),
            holds_pool: Cell::new(false),
            in_dispatch: Cell::new(false),
            refresh_countdown: Cell::new(0),
        }
    };
}

/// Non-zero monotonic step identifier while inside a [`StepGuard`], or `0` outside one.
pub(super) fn step_id() -> u64 {
    STEP_TLS.with(|tls| if tls.depth.get() > 0 { tls.step_id.get() } else { 0 })
}

/// RAII frame guard spanning the substep loop of `Physics::advance`.
/// Zero-cost on small frames (never touches globals or atomics unless a stage actually dispatches).
/// Dropping before publication immediately clears `keep_warm` so workers park with 0% CPU.
/// `!Send` / `!Sync` so the lease is always released on the acquiring thread, even on out-of-order drops.
pub(super) struct StepGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

pub(super) fn begin_step() -> StepGuard {
    STEP_TLS.with(|tls| {
        let depth = tls.depth.get();
        tls.depth.set(depth + 1);
        if depth == 0 {
            let next = tls.step_id.get().wrapping_add(1);
            tls.step_id.set(if next == 0 { 1 } else { next });
            let (workers, eco) = if rayon::current_thread_index().is_some() {
                (rayon::current_num_threads().clamp(1, MAX_WORKERS), false)
            } else {
                let countdown = tls.refresh_countdown.get();
                if countdown == 0 {
                    let budget = effective_budget();
                    tls.max_workers.set(budget.0);
                    tls.eco.set(budget.1);
                    tls.refresh_countdown.set(BUDGET_REFRESH_FRAMES - 1);
                    budget
                } else {
                    tls.refresh_countdown.set(countdown - 1);
                    (tls.max_workers.get(), tls.eco.get())
                }
            };
            let workers = job_step_budget().unwrap_or(workers);
            tls.max_workers.set(workers);
            tls.eco.set(eco);
            tls.holds_pool.set(false);
            if let Some(pool) = current_pool() {
                pool.eco_mode.store(eco, Ordering::Relaxed);
                pool.tick_cooldown(workers);
            }
        }
    });
    StepGuard { _not_send: std::marker::PhantomData }
}

impl Drop for StepGuard {
    fn drop(&mut self) {
        STEP_TLS.with(|tls| {
            let new_depth = tls.depth.get().saturating_sub(1);
            tls.depth.set(new_depth);
            if new_depth == 0 && tls.holds_pool.replace(false) && let Some(pool) = current_pool() {
                pool.release();
            }
        });
    }
}

/// Run `f(index)` for every `index` in `0..task_count`, using up to `requested_workers` threads
/// (including the calling thread). Falls back cleanly to serial execution when `task_count < 2`,
/// `requested_workers < 2`, the calling thread is already inside a dispatch, or another thread
/// already holds the pool lease.
pub(super) fn dispatch(task_count: usize, requested_workers: usize, f: impl Fn(usize) + Sync) {
    if task_count < 2 || requested_workers < 2 || STEP_TLS.with(|tls| tls.in_dispatch.get()) {
        for idx in 0..task_count {
            f(idx);
        }
        return;
    }
    let budget = max_workers().min(MAX_WORKERS);
    let limit = requested_workers.min(budget).min(task_count);
    if limit < 2 {
        for idx in 0..task_count {
            f(idx);
        }
        return;
    }

    let pool = current_pool().unwrap_or_else(|| POOL.get_or_init(PhysicsPool::new));
    let in_step = STEP_TLS.with(|tls| tls.depth.get() > 0);
    let mut single_shot_release = false;

    if in_step {
        let already = STEP_TLS.with(|tls| tls.holds_pool.get());
        if !already {
            let eco = STEP_TLS.with(|tls| tls.eco.get());
            if !pool.try_acquire(true, eco) {
                for idx in 0..task_count {
                    f(idx);
                }
                return;
            }
            STEP_TLS.with(|tls| tls.holds_pool.set(true));
        }
    } else {
        let eco = effective_budget().1;
        if !pool.try_acquire(false, eco) {
            for idx in 0..task_count {
                f(idx);
            }
            return;
        }
        single_shot_release = true;
    }

    struct SingleShotGuard<'a>(&'a PhysicsPool, bool);
    impl Drop for SingleShotGuard<'_> {
        fn drop(&mut self) {
            if self.1 {
                self.0.release();
            }
        }
    }
    let _single = SingleShotGuard(pool, single_shot_release);

    let in_test_pool = rayon::current_thread_index().is_some();
    let workers = if in_test_pool {
        limit
    } else {
        limit.min(pool.throttle_cap.load(Ordering::Relaxed).max(1))
    };
    if workers < 2 {
        if !in_step && !in_test_pool {
            pool.tick_cooldown(budget);
        }
        for idx in 0..task_count {
            f(idx);
        }
        return;
    }

    // (a stream job's switches are its helpers' too: each task runs in the dispatching thread's view of them, src/env_track.rs)
    let job = crate::env_track::current();
    pool.run_scoped(task_count, workers, budget, in_test_pool, &|idx: usize| {
        crate::env_track::adopt(job.as_ref());
        f(idx);
    });
}

struct SyncMutPtr<T>(*mut T);
impl<T> SyncMutPtr<T> {
    #[inline]
    fn as_ptr(&self) -> *mut T {
        self.0
    }
}
// Safety: `par_for_each_mut` only creates `&mut T` at distinct indices `idx` guaranteed unique by
// `dispatch`'s monotonic `next_task.fetch_add(1)` bijection, and joins all workers before returning.
unsafe impl<T: Send> Send for SyncMutPtr<T> {}
unsafe impl<T: Send> Sync for SyncMutPtr<T> {}

/// Run `f(index, &mut slice[index])` across disjoint elements of `slice` in parallel.
pub(super) fn par_for_each_mut<T: Send>(slice: &mut [T], requested_workers: usize, f: impl Fn(usize, &mut T) + Sync) {
    let len = slice.len();
    if len < 2 || requested_workers < 2 {
        for (idx, item) in slice.iter_mut().enumerate() {
            f(idx, item);
        }
        return;
    }
    let ptr = SyncMutPtr(slice.as_mut_ptr());
    dispatch(len, requested_workers, |idx| {
        debug_assert!(idx < len);
        // Safety: `dispatch` visits each `idx in 0..len` at most once across all threads, and
        // `run_scoped` joins every active worker before returning, so `&mut *ptr.as_ptr().add(idx)`
        // is uniquely borrowed, valid, aligned, and lives strictly within `slice`'s lifetime.
        let item = unsafe { &mut *ptr.as_ptr().add(idx) };
        f(idx, item);
    });
}

#[repr(align(64))]
struct HotAtomics {
    state: AtomicUsize,
    next_task: AtomicUsize,
    active_helpers: AtomicUsize,
}

#[derive(Clone, Copy)]
struct JobDescriptor {
    func: fn(*const (), usize),
    data: *const (),
    task_count: usize,
}

#[repr(align(64))]
struct JobSlot {
    desc: UnsafeCell<JobDescriptor>,
    keep_warm: AtomicBool,
}

struct WorkerWake {
    mutex: Mutex<bool>,
    cond: Condvar,
}

impl WorkerWake {
    fn new() -> Self {
        Self { mutex: Mutex::new(false), cond: Condvar::new() }
    }
}

struct PhysicsPool {
    hot: HotAtomics,
    job: JobSlot,
    busy: AtomicBool,
    eco_mode: AtomicBool,
    parked_mask: AtomicU32,
    spawned: AtomicUsize,
    throttle_cap: AtomicUsize,
    cooldown_frames: AtomicU32,
    backoff_level: AtomicU32,
    stall_debt_us: AtomicU32,
    clean_dispatches: AtomicU32,
    epoch: AtomicUsize,
    spawn_lock: Mutex<()>,
    main_waiting: AtomicBool,
    main_wait: (Mutex<()>, Condvar),
    wakes: [WorkerWake; MAX_HELPERS],
    has_panic: AtomicBool,
    panic_slot: Mutex<Option<Box<dyn Any + Send>>>,
}

// Safety: `PhysicsPool` is only ever stored in a `static OnceLock` or leaked for stream jobs
// ([`enter_job`]), so it is never moved nor freed after worker threads spawn, and `job.desc` is
// only mutated by the single thread holding `busy == true` while not already inside `run_scoped`
// and with `state` observed to have `OPEN == 0 && in_flight == 0`.
// Workers only read `job.desc` after an `Acquire` CAS increments `in_flight` while `OPEN == 1`,
// and finish reading before decrementing `in_flight`.
unsafe impl Send for PhysicsPool {}
unsafe impl Sync for PhysicsPool {}

static POOL: OnceLock<PhysicsPool> = OnceLock::new();

/// The physics threads of the process's `r-engine run --batch-stream` jobs (record/batch_stream.rs): `total` tokens, one held by every
/// running job (its own thread) and the rest by the jobs that asked for more threads (`maxThreads`) and found them free
struct Tokens {
    total: usize,
    used: AtomicUsize,
    /// The pools of jobs that ended, for the next jobs asking for helpers: as many as such jobs ran at once
    pools: Mutex<Vec<&'static PhysicsPool>>,
}

static TOKENS: OnceLock<Tokens> = OnceLock::new();

/// Gives the process's stream jobs `total` physics threads together ([`enter_job`]); the first call's count stays. Without
/// a call, the first job sets it to the logical CPU count.
pub fn set_job_tokens(total: usize) {
    let _ = TOKENS.set(Tokens { total: total.max(1), used: AtomicUsize::new(0), pools: Mutex::new(Vec::new()) });
}

/// `R_ENGINE_JOB_PARALLEL_TOKENS=0` keeps every stream job on its own thread
fn tokens_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("R_ENGINE_JOB_PARALLEL_TOKENS").is_none_or(|value| value != "0"))
}

struct JobTls {
    /// The thread's stream job's `maxThreads` (0: no job)
    max: Cell<usize>,
    /// The extra tokens it holds
    held: Cell<usize>,
    /// Its pool, when it may use helpers
    pool: Cell<Option<&'static PhysicsPool>>,
}

thread_local! {
    static JOB_TLS: JobTls = const { JobTls { max: Cell::new(0), held: Cell::new(0), pool: Cell::new(None) } };
}

/// A stream job's physics threads on this thread, until it drops: [`enter_job`]
pub struct JobThreads {
    _not_send: std::marker::PhantomData<*const ()>,
}

/// Runs this thread's physics as a stream job's until the returned guard drops: on its own thread, with up to
/// `max_threads - 1` helpers of a pool of its own while the process's tokens ([`set_job_tokens`]) have them free. A job
/// takes free tokens as a step starts and gives back, at its next step, what jobs that started since lack.
/// `R_ENGINE_JOB_PARALLEL_TOKENS=0` keeps it on its own thread. Its result bits are the same at any count (the module's doc).
pub fn enter_job(max_threads: usize) -> JobThreads {
    let max = if tokens_on() { max_threads.clamp(1, MAX_WORKERS) } else { 1 };
    let tokens = TOKENS.get_or_init(|| {
        let total = std::thread::available_parallelism().map_or(1, |count| count.get());
        Tokens { total, used: AtomicUsize::new(0), pools: Mutex::new(Vec::new()) }
    });
    tokens.used.fetch_add(1, Ordering::AcqRel);
    let pool = (max > 1).then(|| tokens.pools.lock().unwrap_or_else(|e| e.into_inner()).pop().unwrap_or_else(|| &*Box::leak(Box::new(PhysicsPool::new()))));
    JOB_TLS.with(|job| {
        job.max.set(max);
        job.held.set(0);
        job.pool.set(pool);
    });
    JobThreads { _not_send: std::marker::PhantomData }
}

impl Drop for JobThreads {
    fn drop(&mut self) {
        let (held, pool) = JOB_TLS.with(|job| {
            job.max.set(0);
            (job.held.replace(0), job.pool.take())
        });
        if let Some(tokens) = TOKENS.get() {
            tokens.used.fetch_sub(1 + held, Ordering::AcqRel);
            if let Some(pool) = pool {
                tokens.pools.lock().unwrap_or_else(|e| e.into_inner()).push(pool);
            }
        }
    }
}

/// The thread's stream job's threads now and its `maxThreads` (`None`: no job)
fn job_budget() -> Option<(usize, usize)> {
    JOB_TLS.with(|job| (job.max.get() > 0).then_some((1 + job.held.get(), job.max.get())))
}

/// The thread's stream job's threads for the step starting, its tokens rebalanced first (`None`: no job): it gives back what
/// the jobs that started since lack, else takes free tokens up to its `maxThreads`
fn job_step_budget() -> Option<usize> {
    JOB_TLS.with(|job| {
        let max = job.max.get();
        if max == 0 {
            return None;
        }
        if max > 1 && let Some(tokens) = TOKENS.get() {
            job.held.set(rebalance(tokens.total, &tokens.used, job.held.get(), max));
        }
        Some(1 + job.held.get())
    })
}

/// The extra tokens a job of `maxThreads` `max` holding `held` of them holds for its next step, of `total` tokens of which
/// `used` are held: what the jobs started since lack given back (`used` past `total`), else free ones taken up to `max - 1`
fn rebalance(total: usize, used: &AtomicUsize, held: usize, max: usize) -> usize {
    let mut seen = used.load(Ordering::Acquire);
    if seen > total && held > 0 {
        let give = (seen - total).min(held);
        used.fetch_sub(give, Ordering::AcqRel);
        return held - give;
    }
    while held + 1 < max && seen < total {
        let take = (max - 1 - held).min(total - seen);
        match used.compare_exchange_weak(seen, seen + take, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return held + take,
            Err(now) => seen = now,
        }
    }
    held
}

/// The pool this thread's dispatches use: its stream job's own, else (no job) the process's
fn current_pool() -> Option<&'static PhysicsPool> {
    JOB_TLS.with(|job| if job.max.get() > 0 { job.pool.get() } else { POOL.get() })
}

impl PhysicsPool {
    fn new() -> Self {
        Self {
            hot: HotAtomics { state: AtomicUsize::new(0), next_task: AtomicUsize::new(0), active_helpers: AtomicUsize::new(0) },
            job: JobSlot {
                desc: UnsafeCell::new(JobDescriptor { func: noop_job, data: std::ptr::null(), task_count: 0 }),
                keep_warm: AtomicBool::new(false),
            },
            busy: AtomicBool::new(false),
            eco_mode: AtomicBool::new(false),
            parked_mask: AtomicU32::new(0),
            spawned: AtomicUsize::new(0),
            throttle_cap: AtomicUsize::new(MAX_WORKERS),
            cooldown_frames: AtomicU32::new(0),
            backoff_level: AtomicU32::new(0),
            stall_debt_us: AtomicU32::new(0),
            clean_dispatches: AtomicU32::new(0),
            epoch: AtomicUsize::new(0),
            spawn_lock: Mutex::new(()),
            main_waiting: AtomicBool::new(false),
            main_wait: (Mutex::new(()), Condvar::new()),
            wakes: std::array::from_fn(|_| WorkerWake::new()),
            has_panic: AtomicBool::new(false),
            panic_slot: Mutex::new(None),
        }
    }

    fn try_acquire(&self, keep_warm: bool, eco: bool) -> bool {
        if self.busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            self.eco_mode.store(eco, Ordering::Relaxed);
            self.job.keep_warm.store(keep_warm, Ordering::Release);
            true
        } else {
            false
        }
    }

    fn tick_cooldown(&self, budget: usize) {
        let cur = self.throttle_cap.load(Ordering::Relaxed);
        if cur >= MAX_WORKERS {
            return;
        }
        let target = budget.clamp(1, MAX_WORKERS);
        if cur >= target {
            self.throttle_cap.store(MAX_WORKERS, Ordering::Relaxed);
            self.cooldown_frames.store(0, Ordering::Relaxed);
            self.backoff_level.store(0, Ordering::Relaxed);
            self.stall_debt_us.store(0, Ordering::Relaxed);
            self.clean_dispatches.store(0, Ordering::Relaxed);
            return;
        }
        let rem = self.cooldown_frames.load(Ordering::Relaxed);
        if rem > 1 {
            self.cooldown_frames.store(rem - 1, Ordering::Relaxed);
        } else {
            let next = (cur + 1).min(MAX_WORKERS);
            let cooldown = if self.eco_mode.load(Ordering::Relaxed) {
                ECO_THROTTLE_COOLDOWN_FRAMES
            } else {
                THROTTLE_COOLDOWN_FRAMES
            };
            if next >= target {
                self.throttle_cap.store(MAX_WORKERS, Ordering::Relaxed);
                self.cooldown_frames.store(0, Ordering::Relaxed);
                self.backoff_level.store(0, Ordering::Relaxed);
                self.stall_debt_us.store(0, Ordering::Relaxed);
                self.clean_dispatches.store(0, Ordering::Relaxed);
            } else {
                self.throttle_cap.store(next, Ordering::Relaxed);
                self.cooldown_frames.store(cooldown, Ordering::Relaxed);
            }
        }
    }

    fn record_dispatch_timing(
        &self,
        work_ns: u64,
        wait_ns: u64,
        task_count: usize,
        main_tasks: usize,
        workers: usize,
        budget: usize,
    ) {
        let helper_tasks = task_count.saturating_sub(main_tasks);
        if helper_tasks == 0 {
            return;
        }
        let max_mult = workers.saturating_sub(1).min(3) as u64;
        let est_saved_ns = if main_tasks > 0 {
            work_ns.saturating_mul(helper_tasks as u64) / (main_tasks as u64)
        } else {
            work_ns
        };
        let saved_ns = est_saved_ns.min(work_ns.saturating_mul(max_mult));
        let eco = self.eco_mode.load(Ordering::Relaxed);
        let min_stall_ns = if eco { ECO_MIN_STALL_WAIT_NS } else { MIN_STALL_WAIT_NS };
        let hard_stall_ns = if eco { ECO_HARD_STALL_WAIT_NS } else { HARD_STALL_WAIT_NS };
        let debt_limit_us = if eco { ECO_STALL_DEBT_LIMIT_US } else { STALL_DEBT_LIMIT_US };

        let hard_stall = wait_ns > hard_stall_ns;
        if hard_stall || (wait_ns > saved_ns && wait_ns > min_stall_ns) {
            let loss_ns = if hard_stall {
                wait_ns.saturating_sub(saved_ns.min(hard_stall_ns / 2))
            } else {
                wait_ns - saved_ns
            };
            let loss_us = (loss_ns / 1_000).max(1).min(u32::MAX as u64) as u32;
            let debt = self.stall_debt_us.load(Ordering::Relaxed).saturating_add(loss_us);
            self.clean_dispatches.store(0, Ordering::Relaxed);
            if debt >= debt_limit_us {
                let reduced = (workers / 2).max(1);
                let cur_backoff = self.backoff_level.load(Ordering::Relaxed);
                let shift = cur_backoff.min(MAX_BACKOFF_SHIFT);
                self.backoff_level.store(cur_backoff.saturating_add(1).min(MAX_BACKOFF_SHIFT), Ordering::Relaxed);
                let base = if eco { ECO_THROTTLE_COOLDOWN_FRAMES } else { THROTTLE_COOLDOWN_FRAMES };
                let cooldown = base << shift;
                self.throttle_cap.store(reduced, Ordering::Relaxed);
                self.cooldown_frames.store(cooldown, Ordering::Relaxed);
                self.stall_debt_us.store(0, Ordering::Relaxed);
            } else {
                self.stall_debt_us.store(debt, Ordering::Relaxed);
            }
        } else if wait_ns <= saved_ns {
            let gain_us = (((saved_ns - wait_ns) / 1_000).max(1)).min(u32::MAX as u64) as u32;
            let cur_debt = self.stall_debt_us.load(Ordering::Relaxed);
            if cur_debt != 0 {
                self.stall_debt_us.store(cur_debt.saturating_sub(gain_us), Ordering::Relaxed);
            }
            let clean = self.clean_dispatches.load(Ordering::Relaxed).saturating_add(1);
            if clean >= CLEAN_RECOVERY_DISPATCHES {
                self.clean_dispatches.store(0, Ordering::Relaxed);
                let cur_backoff = self.backoff_level.load(Ordering::Relaxed);
                if cur_backoff > 0 {
                    self.backoff_level.store(cur_backoff - 1, Ordering::Relaxed);
                }
                let cap = self.throttle_cap.load(Ordering::Relaxed);
                if cap < MAX_WORKERS {
                    let target = budget.clamp(1, MAX_WORKERS);
                    let next = cap + 1;
                    if next >= target {
                        self.throttle_cap.store(MAX_WORKERS, Ordering::Relaxed);
                        self.cooldown_frames.store(0, Ordering::Relaxed);
                        self.backoff_level.store(0, Ordering::Relaxed);
                    } else {
                        self.throttle_cap.store(next, Ordering::Relaxed);
                    }
                }
            } else {
                self.clean_dispatches.store(clean, Ordering::Relaxed);
            }
        }
    }

    fn release(&self) {
        self.job.keep_warm.store(false, Ordering::Release);
        self.busy.store(false, Ordering::Release);
    }

    fn ensure_helpers(&'static self, needed: usize) {
        let target = needed.min(MAX_HELPERS);
        if self.spawned.load(Ordering::Acquire) >= target {
            return;
        }
        let _guard = self.spawn_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = self.spawned.load(Ordering::Relaxed);
        while count < target {
            let id = count;
            let spawned = std::thread::Builder::new()
                .name(format!("r-engine-phys-{id}"))
                .stack_size(1024 * 1024)
                .spawn(move || self.worker_loop(id));
            if spawned.is_err() {
                break;
            }
            count += 1;
            self.spawned.store(count, Ordering::Release);
        }
    }

    fn wake_helpers(&self, needed: usize) {
        let count = needed.min(self.spawned.load(Ordering::Acquire)).min(MAX_HELPERS);
        if count == 0 {
            return;
        }
        let need_mask = (1u32 << count) - 1;
        let mut to_wake = self.parked_mask.load(Ordering::SeqCst) & need_mask;
        while to_wake != 0 {
            let id = to_wake.trailing_zeros() as usize;
            to_wake &= to_wake - 1;
            let wake = &self.wakes[id];
            let mut flag = wake.mutex.lock().unwrap_or_else(|e| e.into_inner());
            *flag = true;
            wake.cond.notify_one();
        }
    }

    fn run_scoped<F: Fn(usize) + Sync>(
        &'static self,
        task_count: usize,
        workers: usize,
        budget: usize,
        in_test_pool: bool,
        f: &F,
    ) {
        fn trampoline<F: Fn(usize) + Sync>(data: *const (), idx: usize) {
            // Safety: `data` points to `f: &F` on the calling thread's stack, which remains valid
            // until `WaitGuard::drop` observes `in_flight == 0` with `Acquire` ordering.
            let closure = unsafe { &*(data as *const F) };
            closure(idx);
        }

        // Guard against re-entrant dispatch on the lease-holding thread (normal return or unwind).
        // Declared before `WaitGuard` so `WaitGuard` joins all helpers before `in_dispatch` clears.
        struct InDispatchGuard;
        impl Drop for InDispatchGuard {
            fn drop(&mut self) {
                STEP_TLS.with(|tls| tls.in_dispatch.set(false));
            }
        }
        let _in_dispatch = STEP_TLS.with(|tls| {
            if tls.in_dispatch.replace(true) {
                None
            } else {
                Some(InDispatchGuard)
            }
        });
        if _in_dispatch.is_none() {
            for idx in 0..task_count {
                f(idx);
            }
            return;
        }

        let helpers = workers.saturating_sub(1).min(MAX_HELPERS);
        self.ensure_helpers(helpers);
        let available_helpers = self.spawned.load(Ordering::Acquire).min(helpers);
        if available_helpers == 0 {
            for idx in 0..task_count {
                f(idx);
            }
            return;
        }

        // Runtime enforcement of the `job.desc` exclusivity invariant in all build profiles.
        if self.hot.state.load(Ordering::Acquire) & (OPEN_BIT | IN_FLIGHT_MASK) != 0 {
            for idx in 0..task_count {
                f(idx);
            }
            return;
        }

        let next_epoch = {
            let mut e = (self.epoch.load(Ordering::Relaxed) + 1) & EPOCH_MASK;
            if e == 0 {
                e = 1;
            }
            self.epoch.store(e, Ordering::Relaxed);
            e
        };

        // Clear any stale panic left by an earlier caller-side unwind before opening a new epoch.
        if self.has_panic.swap(false, Ordering::Acquire) {
            *self.panic_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        // Safety: caller holds the exclusive pool lease, `_in_dispatch` rules out re-entry on this
        // thread, and the `Acquire` check above verified `OPEN == 0 && in_flight == 0` so no helper
        // can read `job.desc`.
        unsafe {
            *self.job.desc.get() = JobDescriptor {
                func: trampoline::<F>,
                data: (f as *const F).cast::<()>(),
                task_count,
            };
        }
        self.hot.next_task.store(0, Ordering::Relaxed);
        self.hot.active_helpers.store(available_helpers, Ordering::Relaxed);

        let t_start = if in_test_pool { None } else { Some(Instant::now()) };
        // `SeqCst` pairs with workers' `parked_mask.fetch_or(SeqCst)` + `state.load(SeqCst)` so
        // no wake can be lost, and publishes `job.desc`, `next_task`, and `active_helpers`.
        self.hot.state.store((next_epoch << EPOCH_SHIFT) | OPEN_BIT, Ordering::SeqCst);

        struct WaitGuard<'a> {
            pool: &'a PhysicsPool,
            t_start: Option<Instant>,
            workers: usize,
            budget: usize,
            task_count: usize,
            main_tasks: usize,
            completed: bool,
        }

        impl Drop for WaitGuard<'_> {
            fn drop(&mut self) {
                let t_main_done = self.t_start.map(|_| Instant::now());
                // Close `OPEN` so no delayed/EcoQoS worker can enter this epoch anymore.
                let prev = self.pool.hot.state.fetch_and(!OPEN_BIT, Ordering::SeqCst);
                let mut in_flight = (prev & IN_FLIGHT_MASK) >> 1;
                if in_flight != 0 {
                    let spin_limit = if self.pool.eco_mode.load(Ordering::Relaxed) {
                        ECO_MAIN_JOIN_SPIN_NS
                    } else {
                        MAIN_JOIN_SPIN_NS
                    };
                    let spin_start = Instant::now();
                    loop {
                        for _ in 0..32 {
                            std::hint::spin_loop();
                            in_flight = (self.pool.hot.state.load(Ordering::Acquire) & IN_FLIGHT_MASK) >> 1;
                            if in_flight == 0 {
                                break;
                            }
                        }
                        if in_flight == 0 {
                            break;
                        }
                        if spin_start.elapsed().as_nanos() as u64 >= spin_limit {
                            let mut guard = self.pool.main_wait.0.lock().unwrap_or_else(|e| e.into_inner());
                            self.pool.main_waiting.store(true, Ordering::SeqCst);
                            loop {
                                in_flight = (self.pool.hot.state.load(Ordering::SeqCst) & IN_FLIGHT_MASK) >> 1;
                                if in_flight == 0 {
                                    break;
                                }
                                guard = self.pool.main_wait.1.wait(guard).unwrap_or_else(|e| e.into_inner());
                            }
                            self.pool.main_waiting.store(false, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                if self.completed && let (Some(t0), Some(t1)) = (self.t_start, t_main_done) {
                    let wait_ns = t1.elapsed().as_nanos() as u64;
                    let work_ns = t1.saturating_duration_since(t0).as_nanos() as u64;
                    self.pool.record_dispatch_timing(
                        work_ns,
                        wait_ns,
                        self.task_count,
                        self.main_tasks,
                        self.workers,
                        self.budget,
                    );
                }
            }
        }

        let mut guard = WaitGuard {
            pool: self,
            t_start,
            workers,
            budget,
            task_count,
            main_tasks: 0,
            completed: false,
        };
        self.wake_helpers(available_helpers);

        // Calling thread claims task 0 first (critical-path batch in solver) and helps finish all
        // remaining tasks so slow-waking workers never stall the frame.
        loop {
            if self.hot.next_task.load(Ordering::Relaxed) >= task_count {
                break;
            }
            let idx = self.hot.next_task.fetch_add(1, Ordering::Relaxed);
            if idx >= task_count {
                break;
            }
            guard.main_tasks += 1;
            f(idx);
        }

        guard.completed = true;
        drop(guard);

        if self.has_panic.swap(false, Ordering::Acquire) {
            let worker_panic = self.panic_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(payload) = worker_panic {
                resume_unwind(payload);
            }
        }
    }

    fn worker_loop(&self, id: usize) {
        // Pool helper threads never acquire the pool lease; marking `in_dispatch` permanently
        // makes any nested `dispatch` inside a helper closure fall back to serial immediately
        // without OS budget queries or pool lock traffic.
        STEP_TLS.with(|tls| tls.in_dispatch.set(true));
        let mut last_epoch = 0usize;
        let bit = 1u32 << id;
        let wake = &self.wakes[id];

        loop {
            let s = self.hot.state.load(Ordering::Acquire);
            let epoch = s >> EPOCH_SHIFT;
            let active = self.hot.active_helpers.load(Ordering::Relaxed);
            if (s & OPEN_BIT) != 0 && epoch != last_epoch {
                if id >= active {
                    // Surplus helper for this smaller dispatch: skip this epoch and park immediately
                    // so we neither contend on the queue nor burn warm-spin CPU.
                    last_epoch = epoch;
                } else if self.hot.state.compare_exchange_weak(s, s + IN_FLIGHT_ONE, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                    last_epoch = epoch;

                    struct FlightGuard<'a>(&'a PhysicsPool);
                    impl Drop for FlightGuard<'_> {
                        fn drop(&mut self) {
                            let prev = self.0.hot.state.fetch_sub(IN_FLIGHT_ONE, Ordering::SeqCst);
                            let was_closed = (prev & OPEN_BIT) == 0;
                            let was_last = ((prev & IN_FLIGHT_MASK) >> 1) == 1;
                            if was_closed && was_last && self.0.main_waiting.load(Ordering::SeqCst) {
                                let _guard = self.0.main_wait.0.lock().unwrap_or_else(|e| e.into_inner());
                                self.0.main_wait.1.notify_one();
                            }
                        }
                    }
                    let _flight = FlightGuard(self);

                    // Safety: `Acquire` CAS succeeded while `OPEN == 1`, guaranteeing `job.desc`
                    // was published by main's `SeqCst` store and remains immutable until `_flight` drops.
                    let desc = unsafe { *self.job.desc.get() };
                    let ran = catch_unwind(AssertUnwindSafe(|| {
                        loop {
                            if self.hot.next_task.load(Ordering::Relaxed) >= desc.task_count {
                                break;
                            }
                            let idx = self.hot.next_task.fetch_add(1, Ordering::Relaxed);
                            if idx >= desc.task_count {
                                break;
                            }
                            (desc.func)(desc.data, idx);
                        }
                    }));
                    if let Err(payload) = ran {
                        let mut slot = self.panic_slot.lock().unwrap_or_else(|e| e.into_inner());
                        if slot.is_none() {
                            *slot = Some(payload);
                            self.has_panic.store(true, Ordering::Release);
                        }
                    }
                    continue;
                } else {
                    std::hint::spin_loop();
                    continue;
                }
            }

            // Stay hot across back-to-back substeps while a physics step is active and this helper
            // is within the current active worker count; surplus helpers park immediately.
            if self.job.keep_warm.load(Ordering::Acquire) && id < self.hot.active_helpers.load(Ordering::Relaxed) {
                let spin_limit = if self.eco_mode.load(Ordering::Relaxed) {
                    ECO_WORKER_WARM_SPIN_NS
                } else {
                    WORKER_WARM_SPIN_NS
                };
                let spin_start = Instant::now();
                let mut found = false;
                while self.job.keep_warm.load(Ordering::Relaxed) {
                    for _ in 0..64 {
                        std::hint::spin_loop();
                        let next = self.hot.state.load(Ordering::Relaxed);
                        if (next & OPEN_BIT) != 0 && (next >> EPOCH_SHIFT) != last_epoch {
                            found = true;
                            break;
                        }
                    }
                    if found || spin_start.elapsed().as_nanos() as u64 >= spin_limit {
                        break;
                    }
                }
                if found {
                    continue;
                }
            }

            // Double-checked park with `SeqCst` ordering matching `run_scoped` + `wake_helpers`.
            let mut flag = wake.mutex.lock().unwrap_or_else(|e| e.into_inner());
            if *flag {
                *flag = false;
                drop(flag);
                continue;
            }
            self.parked_mask.fetch_or(bit, Ordering::SeqCst);
            let check = self.hot.state.load(Ordering::SeqCst);
            if (check & OPEN_BIT) != 0
                && (check >> EPOCH_SHIFT) != last_epoch
                && id < self.hot.active_helpers.load(Ordering::Relaxed)
            {
                self.parked_mask.fetch_and(!bit, Ordering::Relaxed);
                drop(flag);
                continue;
            }
            while !*flag {
                flag = wake.cond.wait(flag).unwrap_or_else(|e| e.into_inner());
                let cur = self.hot.state.load(Ordering::Acquire);
                if (cur & OPEN_BIT) != 0
                    && (cur >> EPOCH_SHIFT) != last_epoch
                    && id < self.hot.active_helpers.load(Ordering::Relaxed)
                {
                    break;
                }
            }
            *flag = false;
            self.parked_mask.fetch_and(!bit, Ordering::Relaxed);
            // Reset `last_epoch` after parking only once the previous epoch is no longer open,
            // guarding against epoch wraparound on long-parked workers without allowing re-entry.
            let after = self.hot.state.load(Ordering::Acquire);
            if (after & OPEN_BIT) == 0 || (after >> EPOCH_SHIFT) != last_epoch {
                last_epoch = 0;
            }
        }
    }
}

fn noop_job(_: *const (), _: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solver_plan_rejects_small_and_skewed_workloads() {
        // 512 uncoupled external rows (movers-grouped): 6,144 units -> strictly serial.
        assert_eq!(plan_solver(512 * SOLVER_EXT_ROW_WORK, 3 * SOLVER_EXT_ROW_WORK, 192, 8), SolverPlan { workers: 1, batches: 1 });
        // 1,200 uncoupled external rows (200-walker controller): 14,400 units -> strictly serial.
        assert_eq!(plan_solver(1200 * SOLVER_EXT_ROW_WORK, 6 * SOLVER_EXT_ROW_WORK, 200, 8), SolverPlan { workers: 1, batches: 1 });
        // 800 floor contact rows (walk-200 on main): 28,800 units -> strictly serial.
        assert_eq!(plan_solver(800 * SOLVER_CONTACT_ROW_WORK, 4 * SOLVER_CONTACT_ROW_WORK, 200, 8), SolverPlan { workers: 1, batches: 1 });
        // Small 100-box / 200-ball piles (~1,400 contact rows = 56,000 units): strictly serial.
        assert_eq!(plan_solver(1400 * (SOLVER_CONTACT_ROW_WORK + SOLVER_CONTACT_BIAS_WORK), 8000, 20, 8), SolverPlan { workers: 1, batches: 1 });
        // Review nit: one 500-row pile + twelve 1-row islands -> off-critical work too small -> serial.
        let big = 500 * SOLVER_CONTACT_ROW_WORK;
        let small = 12 * SOLVER_CONTACT_ROW_WORK;
        assert_eq!(plan_solver(big + small, big, 13, 8), SolverPlan { workers: 1, batches: 1 });
        // Bowl-1000: one giant 3,000-row island + 10 tiny stray balls -> strictly serial.
        let giant = 3000 * SOLVER_CONTACT_ROW_WORK;
        let stray = 10 * SOLVER_CONTACT_ROW_WORK;
        assert_eq!(plan_solver(giant + stray, giant, 11, 8), SolverPlan { workers: 1, batches: 1 });
        // Single giant island -> strictly serial.
        assert_eq!(plan_solver(400_000, 400_000, 1, 8), SolverPlan { workers: 1, batches: 1 });
    }

    #[test]
    fn solver_plan_matches_critical_path_and_balances_large_piles() {
        // Two equal 1,000-contact walls (blast-500): caps workers to 2 even when 8 are available.
        let wall = 1000 * (SOLVER_CONTACT_ROW_WORK + SOLVER_CONTACT_BIAS_WORK);
        assert_eq!(plan_solver(2 * wall, wall, 2, 8), SolverPlan { workers: 2, batches: 2 });
        // One 60k island + twenty 3k islands (120k total): critical path is 60k -> 2 workers optimal.
        assert_eq!(plan_solver(120_000, 60_000, 21, 8), SolverPlan { workers: 2, batches: 2 });
        // 1,600 equal 2-box stacks (pile-3000-fall, ~512k work): scales cleanly to all 8 workers.
        let plan = plan_solver(512_000, 320, 1600, 8);
        assert_eq!(plan.workers, 8);
        assert_eq!(plan.batches, 16);
    }

    #[test]
    fn narrowphase_and_broadphase_plans_respect_breakeven() {
        // 400 Box-Box pairs = 9,600 units -> serial.
        assert_eq!(plan_narrowphase(9_600, 400, 8), ChunkPlan { workers: 1, chunks: 1 });
        // 3,000 Box-Box pairs = 72,000 units -> parallel across 8 workers.
        let np = plan_narrowphase(72_000, 3000, 8);
        assert_eq!(np.workers, 8);
        assert!(np.chunks >= 8 && np.chunks <= MAX_CHUNKS);
        // Broadphase below 384 active shapes -> serial.
        assert_eq!(plan_broadphase(100_000, 200, 8), ChunkPlan { workers: 1, chunks: 1 });
        // Broadphase on 1,000 dense balls -> parallel.
        let bp = plan_broadphase(200_000, 1000, 8);
        assert_eq!(bp.workers, 8);
        assert!(bp.chunks >= 8 && bp.chunks <= MAX_CHUNKS);
    }

    #[test]
    fn pool_par_for_each_mut_is_exact_across_worker_counts_and_recovers_from_panic() {
        // Empty and 1-element slices never fail and stay serial.
        let mut empty: [u32; 0] = [];
        par_for_each_mut(&mut empty, 8, |_, _| unreachable!());
        let mut single = [41u32];
        par_for_each_mut(&mut single, 8, |idx, slot| *slot += idx as u32 + 1);
        assert_eq!(single, [42]);

        for threads in [1, 2, 4, 8] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            pool.install(|| {
                let _step = begin_step();
                // Stress 256 back-to-back warm dispatches to catch any lost-wakeup or epoch race.
                let mut values: Vec<u64> = (0..64).collect();
                for round in 0..256u64 {
                    par_for_each_mut(&mut values, threads, |idx, slot| {
                        *slot = (*slot).wrapping_mul(31).wrapping_add(idx as u64 + round + 7);
                    });
                }
                let mut expected: Vec<u64> = (0..64).collect();
                for round in 0..256u64 {
                    for (idx, slot) in expected.iter_mut().enumerate() {
                        *slot = (*slot).wrapping_mul(31).wrapping_add(idx as u64 + round + 7);
                    }
                }
                assert_eq!(values, expected);
            });
        }
        // Verify `requested_workers` cap is strictly respected even when more helpers are warm.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        pool.install(|| {
            let _step = begin_step();
            let mut warm = [0u32; 32];
            par_for_each_mut(&mut warm, 8, |idx, slot| *slot = idx as u32);
            let mut seen = [std::thread::current().id(); 32];
            par_for_each_mut(&mut seen, 2, |_, slot| {
                std::thread::yield_now();
                *slot = std::thread::current().id();
            });
            let unique: std::collections::HashSet<_> = seen.into_iter().collect();
            assert!(unique.len() <= 2, "expected <= 2 active threads, observed {}", unique.len());
        });
        // Panic safety: a panic in a worker propagates cleanly and leaves the pool usable.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        pool.install(|| {
            let tripped = catch_unwind(AssertUnwindSafe(|| {
                let mut items = [0u32; 8];
                par_for_each_mut(&mut items, 4, |idx, slot| {
                    if idx == 3 {
                        panic!("intentional worker panic");
                    }
                    *slot = idx as u32 + 1;
                });
            }));
            assert!(tripped.is_err());
            let mut after = [0u32; 8];
            par_for_each_mut(&mut after, 4, |idx, slot| *slot = (idx as u32) * 2);
            assert_eq!(after, [0, 2, 4, 6, 8, 10, 12, 14]);
        });
    }

    /// Retries `attempt` until it returns true, failing the test after 120 s.
    fn retry_until(what: &str, mut attempt: impl FnMut() -> bool) {
        let deadline = Instant::now() + std::time::Duration::from_secs(120);
        while !attempt() {
            assert!(Instant::now() < deadline, "{what}: not within 120 s");
            std::thread::yield_now();
        }
    }

    /// Dispatches on this thread, inside a step, until it holds the process-wide pool lease, which
    /// it then keeps until the step ends. Other tests in the binary (these and the solver's) hold
    /// the lease for whole steps, and a dispatch that finds it taken runs serially: one attempt can
    /// leave the caller without the lease, and a call nested in such a dispatch isn't re-entrant.
    fn hold_lease_for_step() {
        assert!(STEP_TLS.with(|tls| tls.depth.get()) > 0, "hold_lease_for_step needs a step");
        let mut probe = [0u32; 16];
        retry_until("pool lease", || {
            par_for_each_mut(&mut probe, 4, |idx, slot| *slot = idx as u32 + 1);
            STEP_TLS.with(|tls| tls.holds_pool.get())
        });
        assert_eq!(probe[15], 16);
    }

    #[test]
    fn nested_reentrant_dispatch_on_lease_holder_falls_back_to_serial() {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        pool.install(|| {
            let caller = std::thread::current().id();
            // Every counted round nests inside an outer dispatch that went through the pool. A
            // round where the helpers took every outer task before the caller got one is repeated.
            let mut nested_rounds = 0usize;
            let mut round = 0usize;
            while nested_rounds < 32 {
                assert!(round < 100_000, "the calling thread ran no outer task in {round} rounds");
                round += 1;
                let _step = begin_step();
                hold_lease_for_step();
                // Warm helpers so they actively compete during the outer dispatch.
                let mut warm = [0u32; 16];
                par_for_each_mut(&mut warm, 4, |idx, slot| *slot = idx as u32);

                let outer_hits: Vec<AtomicUsize> = (0..32).map(|_| AtomicUsize::new(0)).collect();
                let mut outer_cells = vec![0u64; 32];
                let inner_ran = AtomicUsize::new(0);
                let nested_once = AtomicBool::new(false);

                par_for_each_mut(&mut outer_cells, 4, |idx, cell| {
                    outer_hits[idx].fetch_add(1, Ordering::SeqCst);
                    *cell = (idx as u64 + 1) * (round as u64 + 1);
                    for _ in 0..200 {
                        std::hint::spin_loop();
                    }
                    if std::thread::current().id() == caller && !nested_once.swap(true, Ordering::SeqCst) {
                        // The outer call holds the lease and is inside `run_scoped`, so the calls
                        // below are re-entrant.
                        assert!(STEP_TLS.with(|tls| tls.holds_pool.get() && tls.in_dispatch.get()));
                        // Nested `dispatch` on the lease-holding thread must run serially.
                        dispatch(8, 4, |_| {
                            assert_eq!(std::thread::current().id(), caller);
                            inner_ran.fetch_add(1, Ordering::SeqCst);
                        });
                        // Nested `begin_step` + `par_for_each_mut` must also run serially.
                        let _nested_step = begin_step();
                        let mut inner_buf = [0u32; 8];
                        par_for_each_mut(&mut inner_buf, 4, |i, slot| {
                            assert_eq!(std::thread::current().id(), caller);
                            *slot = (i as u32) + 10;
                        });
                        assert_eq!(inner_buf, [10, 11, 12, 13, 14, 15, 16, 17]);
                    }
                });

                if nested_once.load(Ordering::SeqCst) {
                    assert_eq!(inner_ran.load(Ordering::SeqCst), 8);
                    nested_rounds += 1;
                }
                for (idx, hit) in outer_hits.iter().enumerate() {
                    assert_eq!(hit.load(Ordering::SeqCst), 1, "outer index {idx} ran wrong count");
                    assert_eq!(outer_cells[idx], (idx as u64 + 1) * (round as u64 + 1));
                }
            }

            // A panic inside a nested dispatch unwinds cleanly and leaves `in_dispatch` cleared.
            let _step = begin_step();
            hold_lease_for_step();
            let tripped = catch_unwind(AssertUnwindSafe(|| {
                dispatch(16, 4, |idx| {
                    if idx == 0 {
                        dispatch(4, 4, |inner| {
                            if inner == 2 {
                                panic!("nested panic");
                            }
                        });
                    }
                });
            }));
            assert!(tripped.is_err());
            assert!(STEP_TLS.with(|tls| !tls.in_dispatch.get() && tls.holds_pool.get()));
            let mut after = [0u32; 8];
            par_for_each_mut(&mut after, 4, |idx, slot| *slot = (idx as u32) + 1);
            assert_eq!(after, [1, 2, 3, 4, 5, 6, 7, 8]);
        });
    }

    #[test]
    fn out_of_order_step_guard_drop_releases_pool_lease() {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        pool.install(|| {
            let outer = begin_step();
            let inner = begin_step();
            drop(outer);
            assert_eq!(STEP_TLS.with(|tls| tls.depth.get()), 1);

            // Acquire the process-wide pool lease while `depth == 1`.
            hold_lease_for_step();

            drop(inner);
            assert_eq!(STEP_TLS.with(|tls| (tls.depth.get(), tls.holds_pool.get())), (0, false));

            // If `drop(inner)` had leaked `busy`, no thread could ever acquire the lease again.
            let p = POOL.get().unwrap();
            retry_until("pool lease after out-of-order drop", || {
                let got = p.try_acquire(false, false);
                if got {
                    p.release();
                }
                got
            });
        });
    }

    /// A job takes free tokens up to its maxThreads, gives back what jobs that started since lack, and never more than it holds
    #[test]
    fn a_job_takes_free_tokens_and_gives_back_what_others_lack() {
        // (8 tokens: this job and two others running, 5 free)
        let used = AtomicUsize::new(3);
        assert_eq!(rebalance(8, &used, 0, 4), 3);
        assert_eq!(used.load(Ordering::Relaxed), 6);
        // (at its maxThreads it takes no more; one alone takes no extra)
        assert_eq!(rebalance(8, &used, 3, 4), 3);
        assert_eq!(rebalance(8, &used, 0, 1), 0);
        assert_eq!(used.load(Ordering::Relaxed), 6);
        // (two free left: a second heavy job takes them, short of its 8)
        assert_eq!(rebalance(8, &used, 0, 8), 2);
        assert_eq!(used.load(Ordering::Relaxed), 8);
        // (three jobs start: 11 held of 8; the first gives back 3, all it has to give)
        used.fetch_add(3, Ordering::Relaxed);
        assert_eq!(rebalance(8, &used, 3, 4), 0);
        assert_eq!(used.load(Ordering::Relaxed), 8);
        // (the jobs end: free again)
        used.fetch_sub(4, Ordering::Relaxed);
        assert_eq!(rebalance(8, &used, 0, 4), 3);
        assert_eq!(used.load(Ordering::Relaxed), 7);
    }

    /// A stream job's helpers run its tasks in its view of the switches (its own values, its reads), the result the same at
    /// every thread count, and its tokens back when it ends
    #[test]
    fn a_job_runs_on_its_helpers_with_its_switches_at_every_count() {
        use crate::env_track::{self, Key};
        set_job_tokens(8);
        let reference: Vec<u64> = (0..64u64).map(|index| index.wrapping_mul(2_654_435_761) ^ 7).collect();
        for max in [1usize, 2, 4, 8] {
            let reference = reference.clone();
            std::thread::spawn(move || {
                let job = env_track::Job::new([("R_ENGINE_TURN_MAP", Some("0"))]).unwrap();
                let _env = env_track::enter(Some(job.clone()));
                let threads = enter_job(max);
                let _step = begin_step();
                let budget = max_workers();
                assert!((1..=max).contains(&budget), "budget {budget} of maxThreads {max}");
                let mut values: Vec<(u64, bool, std::thread::ThreadId)> = vec![(0, false, std::thread::current().id()); 64];
                par_for_each_mut(&mut values, max, |index, slot| {
                    for _ in 0..2000 {
                        std::hint::spin_loop();
                    }
                    let seen = env_track::var(Key::R_ENGINE_TURN_MAP);
                    *slot = ((index as u64).wrapping_mul(2_654_435_761) ^ 7, seen.as_deref() == Some("0"), std::thread::current().id());
                });
                assert!(values.iter().all(|(_, own, _)| *own), "a task did not see the job's value");
                assert_eq!(values.iter().map(|(value, _, _)| *value).collect::<Vec<_>>(), reference);
                let threads_seen = values.iter().map(|(_, _, thread)| *thread).collect::<std::collections::HashSet<_>>().len();
                assert!(threads_seen <= budget, "{threads_seen} threads ran a job of budget {budget}");
                drop(_step);
                drop(threads);
                // (its tokens and pool given back with the job)
                assert_eq!(JOB_TLS.with(|job| (job.max.get(), job.held.get(), job.pool.get().is_some())), (0, 0, false));
                assert!(job.reads().names.contains(&"R_ENGINE_TURN_MAP"));
            })
            .join()
            .unwrap();
        }
    }

    #[test]
    fn env_num_threads_zero_means_automatic() {
        assert_eq!(parse_env_threads("0"), None);
        assert_eq!(parse_env_threads(" 0 "), None);
        assert_eq!(parse_env_threads(""), None);
        assert_eq!(parse_env_threads("abc"), None);
        assert_eq!(parse_env_threads("1"), Some(1));
        assert_eq!(parse_env_threads("4"), Some(4));
    }

    #[test]
    fn stall_debt_ignores_isolated_blips_throttles_sustained_stalls_and_recovers_at_budget() {
        let pool = PhysicsPool::new();
        // Isolated 5 ms OS preemption on a dispatch saving 2 ms (net loss 3 ms < 12 ms limit):
        // must not throttle, and clean dispatches drain the debt back to 0.
        pool.record_dispatch_timing(400_000, 5_000_000, 16, 2, 8, 8);
        assert_eq!(pool.throttle_cap.load(Ordering::Relaxed), MAX_WORKERS);
        assert!(pool.stall_debt_us.load(Ordering::Relaxed) > 0);
        for _ in 0..4 {
            pool.record_dispatch_timing(400_000, 100_000, 16, 2, 8, 8);
        }
        assert_eq!(pool.stall_debt_us.load(Ordering::Relaxed), 0);

        // Sustained net stall (>= 12 ms net wasted wait): halves 8 -> 4 with 8-frame cooldown.
        pool.record_dispatch_timing(500_000, 16_000_000, 16, 2, 8, 8);
        assert_eq!(pool.throttle_cap.load(Ordering::Relaxed), 4);
        assert_eq!(pool.cooldown_frames.load(Ordering::Relaxed), THROTTLE_COOLDOWN_FRAMES);
        assert_eq!(pool.backoff_level.load(Ordering::Relaxed), 1);

        // Cooldown recovery reaches active budget (8, NOT MAX_WORKERS=16) and resets backoff to 0.
        for _ in 0..(THROTTLE_COOLDOWN_FRAMES * 4) {
            pool.tick_cooldown(8);
        }
        assert_eq!(pool.throttle_cap.load(Ordering::Relaxed), MAX_WORKERS);
        assert_eq!(pool.backoff_level.load(Ordering::Relaxed), 0);

        // Hard OS freeze (18 ms wait even when `work_ns` was also preempted to 10 ms) must still
        // halve workers promptly rather than being masked by an inflated `saved_ns`.
        pool.eco_mode.store(false, Ordering::Relaxed);
        pool.record_dispatch_timing(10_000_000, 18_000_000, 16, 2, 8, 8);
        assert_eq!(pool.throttle_cap.load(Ordering::Relaxed), 4);

        // EcoQoS mode reacts rapidly to a 5 ms stall (> 3 ms debt limit) and recovers at budget 4.
        pool.throttle_cap.store(MAX_WORKERS, Ordering::Relaxed);
        pool.backoff_level.store(0, Ordering::Relaxed);
        pool.stall_debt_us.store(0, Ordering::Relaxed);
        pool.eco_mode.store(true, Ordering::Relaxed);
        pool.record_dispatch_timing(400_000, 5_000_000, 8, 2, 4, 4);
        assert_eq!(pool.throttle_cap.load(Ordering::Relaxed), 2);
        for _ in 0..(CLEAN_RECOVERY_DISPATCHES * 2) {
            pool.record_dispatch_timing(400_000, 50_000, 8, 2, 2, 4);
        }
        assert_eq!(pool.throttle_cap.load(Ordering::Relaxed), MAX_WORKERS);
        assert_eq!(pool.backoff_level.load(Ordering::Relaxed), 0);
    }
}
