//! What a Luau assertion leaves behind. A build that keeps the VM's assertions (`LUAU_ASSERT`, `api_check`) stops the process at
//! one that fails, as it did before (a breakpoint: STATUS_BREAKPOINT on Windows): a VM that broke an invariant must not run on.
//! Before it stops, the hook installed here ([`install`], through src/vm_assert.cpp) writes to stderr what failed: the expression,
//! the VM's file and line, the job this thread was running (`--batch`: [`Job`]) and the script the scheduler was resuming
//! ([`Resumed`]: its innermost script frame), and a `--batch` writes its results so far ([`batch_results`]): the jobs that had
//! finished with their summaries, every other one as not finished. Nothing else changes.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_int};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};

use serde_json::{Value as Json, json};

unsafe extern "C" {
    fn r_engine_vm_assert_install();
}

/// Hands Luau's assertion hook to [`r_engine_vm_assert_failed`] (once a process: Engine::new)
pub fn install() {
    static ONCE: Once = Once::new();
    // SAFETY: sets the hook's static; no VM runs Luau through it before the first engine exists
    ONCE.call_once(|| unsafe { r_engine_vm_assert_install() });
}

thread_local! {
    /// The id of the `--batch` job this thread runs
    static JOB: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The thread the scheduler is resuming on this OS thread, innermost (its state), or 0
    static RESUMED: Cell<usize> = const { Cell::new(0) };
}

/// This thread runs the `--batch` job `id` while this lives
pub struct Job(Option<String>);

impl Job {
    pub fn enter(id: &str) -> Job {
        Job(JOB.with(|job| job.replace(Some(id.to_string()))))
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        JOB.with(|job| *job.borrow_mut() = self.0.take());
    }
}

/// The scheduler resumes `state` while this lives (scheduler.rs resume_core)
pub(crate) struct Resumed(usize);

impl Resumed {
    #[inline]
    pub(crate) fn enter(state: *mut mlua::ffi::lua_State) -> Resumed {
        Resumed(RESUMED.with(|resumed| resumed.replace(state as usize)))
    }
}

impl Drop for Resumed {
    #[inline]
    fn drop(&mut self) {
        RESUMED.with(|resumed| resumed.set(self.0));
    }
}

/// A `--batch`'s results by job (None: not finished) and its jobs' ids, in order
pub(crate) type Results = Arc<Mutex<Vec<Option<Json>>>>;

static BATCH: Mutex<Option<(Results, Vec<String>)>> = Mutex::new(None);

/// While this lives an assertion writes these results to stdout first (record/run.rs batch_cli)
pub(crate) struct BatchResults(());

pub(crate) fn batch_results(results: &Results, ids: &[String]) -> BatchResults {
    if let Ok(mut batch) = BATCH.lock() {
        *batch = Some((results.clone(), ids.to_vec()));
    }
    BatchResults(())
}

impl Drop for BatchResults {
    fn drop(&mut self) {
        if let Ok(mut batch) = BATCH.lock() {
            *batch = None;
        }
    }
}

/// Luau's assertion hook (src/vm_assert.cpp): says what failed, then answers 1, so the VM breaks as it would without the hook
#[unsafe(no_mangle)]
extern "C" fn r_engine_vm_assert_failed(expression: *const c_char, file: *const c_char, line: c_int, function: *const c_char) -> c_int {
    // (nothing unwinds into the VM's C++)
    let _ = std::panic::catch_unwind(|| report(text(expression), text(file), line, text(function)));
    1
}

fn text(pointer: *const c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
    // SAFETY: Luau passes string literals (the expression, __FILE__, __FUNCTION__)
    unsafe { CStr::from_ptr(pointer) }.to_string_lossy().into_owned()
}

fn report(expression: String, file: String, line: c_int, function: String) {
    let job = JOB.with(|job| job.try_borrow().ok().and_then(|job| job.clone()));
    let mut first = format!("r-engine: Luau assertion failed: {expression} at {file}:{line} ({function})");
    if let Some(job) = &job {
        first.push_str(&format!("; job {job}"));
    }
    {
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "{first}");
        let _ = stderr.flush();
    }
    // (once a process: the first assertion's thread writes the batch's results; another thread's goes on to its break)
    static WRITTEN: AtomicBool = AtomicBool::new(false);
    if !WRITTEN.swap(true, Ordering::SeqCst) {
        write_batch_results(&format!("{expression} at {file}:{line}"));
    }
    // (last: it reads the VM's frames, which a broken VM may not survive)
    let state = RESUMED.with(Cell::get);
    if state != 0 {
        // SAFETY: the state the scheduler is resuming on this thread, live while it does
        if let Some(script) = unsafe { script_line(state as *mut mlua::ffi::lua_State) } {
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "r-engine: Luau assertion failed in script {script}");
            let _ = stderr.flush();
        }
    }
}

/// The batch's results so far to stdout, as it writes them at its end: each finished job's, every other job as not finished
fn write_batch_results(assertion: &str) {
    let Ok(batch) = BATCH.try_lock() else { return };
    let Some((results, ids)) = batch.as_ref() else { return };
    // (a worker holds the lock only to store a result: wait for it a little, never for good)
    let mut slots = None;
    for _ in 0..100 {
        if let Ok(locked) = results.try_lock() {
            slots = Some(locked.clone());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let Some(slots) = slots else { return };
    let entries: Vec<Json> = slots
        .into_iter()
        .zip(ids)
        .map(|(slot, id)| slot.unwrap_or_else(|| json!({ "id": id, "code": 1, "error": format!("not finished: the process stopped at a Luau assertion ({assertion})") })))
        .collect();
    let payload = serde_json::to_string(&json!({ "results": entries })).unwrap_or_default();
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{payload}");
    let _ = stdout.flush();
}

/// `<chunk>:<line>` of the innermost script frame on `state` (as lua/mod.rs script_of_thread finds it: no C function, no engine
/// chunk)
///
/// # Safety
/// `state` must be a live thread.
unsafe fn script_line(state: *mut mlua::ffi::lua_State) -> Option<String> {
    use mlua::ffi;
    unsafe {
        let mut debug: ffi::lua_Debug = std::mem::zeroed();
        let mut level = 0;
        while level < 128 && ffi::lua_getinfo(state, level, c"sl".as_ptr(), &mut debug) != 0 {
            level += 1;
            if debug.currentline < 0 || debug.source.is_null() {
                continue;
            }
            let source = CStr::from_ptr(debug.source).to_string_lossy();
            let chunk = source.strip_prefix('=').or_else(|| source.strip_prefix('@')).unwrap_or(&source);
            if chunk != "[C]" && !chunk.starts_with("r-interface.") && !chunk.starts_with("r-engine.") {
                return Some(format!("{chunk}:{}", debug.currentline));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed assertion says what failed, in which job and script, and writes the batch's results so far, then stops the
    /// process as before. (A child process runs into an assertion of the VM's on purpose: an `api_check` of lua_settop.)
    #[test]
    fn an_assertion_says_what_failed_where_and_writes_the_finished_jobs_before_it_stops() {
        if std::env::var_os("R_ENGINE_VM_ASSERT_TEST_CHILD").is_none() {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "vm_assert::tests::an_assertion_says_what_failed_where_and_writes_the_finished_jobs_before_it_stops", "--nocapture"]);
            child.env("R_ENGINE_VM_ASSERT_TEST_CHILD", "1");
            let output = child.output().unwrap();
            let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            assert!(!output.status.success(), "the child went on past the assertion\n{stdout}\n{stderr}");
            #[cfg(windows)]
            assert_eq!(output.status.code(), Some(0x8000_0003_u32 as i32), "{stderr}");
            let reported = stderr.lines().find(|line| line.starts_with("r-engine: Luau assertion failed: ")).unwrap_or_else(|| panic!("no assertion line\n{stderr}"));
            assert!(reported.contains(" at ") && reported.contains("lapi.cpp:") && reported.ends_with("; job assert-job"), "{reported}");
            assert!(stderr.lines().any(|line| line == "r-engine: Luau assertion failed in script Assert:3"), "{stderr}");
            let payload = stdout.lines().find(|line| line.starts_with("{\"results\"")).unwrap_or_else(|| panic!("no results\n{stdout}"));
            let payload: Json = serde_json::from_str(payload).unwrap();
            let results = payload["results"].as_array().unwrap();
            assert_eq!(results[0], json!({ "id": "done", "code": 0, "summary": "kept" }));
            assert_eq!((&results[1]["id"], &results[1]["code"]), (&json!("assert-job"), &json!(1)));
            assert!(results[1]["error"].as_str().unwrap().starts_with("not finished: the process stopped at a Luau assertion ("), "{payload}");
            return;
        }
        // (the child: a batch whose first job finished and whose second runs a script that reaches the assertion)
        let results: Results = Arc::new(Mutex::new(vec![Some(json!({ "id": "done", "code": 0, "summary": "kept" })), None]));
        let _batch = batch_results(&results, &["done".to_string(), "assert-job".to_string()]);
        let _job = Job::enter("assert-job");
        let engine = crate::Engine::new(crate::Options::default()).expect("engine");
        let lua = mlua::Lua::new();
        crate::lua::start(&lua, &engine).expect("start");
        let script = {
            let mut state = engine.state.borrow_mut();
            let class = engine.reflection.class_id("ModuleScript").unwrap();
            crate::instance::create_named(&mut state, &engine.reflection, class, "Assert")
        };
        let env = crate::lua::modules::environment(&lua, &engine, script).expect("environment");
        // SAFETY: a deliberate api_check failure: the VM asserts before lua_settop touches the stack
        let broken = lua.create_function(|lua, ()| unsafe { lua.exec_raw::<()>((), |state| mlua::ffi::lua_settop(state, -1000)) }).unwrap();
        env.raw_set("Break", broken).unwrap();
        let function = lua.load("local Before = 1\nlocal After = Before + 1\nBreak()\n").set_name("=Assert").set_environment(env).into_function().unwrap();
        let _ = crate::lua::globals::call(&lua, &engine, function, mlua::MultiValue::new());
        unreachable!("the VM went on past its assertion");
    }
}
