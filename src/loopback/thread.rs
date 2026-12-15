//! An engine on a thread of its own (R_ENGINE_LOOPBACK_THREADS=1): a loopback pair's server, which steps beside its client.
//! Engines are not Send (`Rc` state, a Luau VM each), so the engine is made on its thread by a factory that is, and lives and
//! drops there; the other thread reaches it only through calls whose closures and answers are Send ([`EngineThread::call`],
//! [`EngineThread::post`]), each run between the engine's frames, in the order sent. A panic on the engine's thread comes back
//! as the same panic in the caller.
//!
//! The thread runs in the view of the thread that made it: its env job (a profile's switches, a test's) and the per-thread
//! modes that change what an engine does ([`Inherited`]). Nothing here is the loopback's own: another host may put an engine of
//! its own on a thread so (a place opened beside the window's).

use std::{
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    rc::Rc,
    sync::mpsc,
};

use mlua::Lua;

use crate::{Emulator, Engine};

type Call = Box<dyn FnOnce(&Emulator) + Send>;

/// What a thread of an engine takes from the thread that made it ([`EngineThread::spawn`]): what decides what an engine does. The
/// thread's own profiles (luau_profile, profiler, timing, files' notes) and caches (a kept bundle store, template files) are its own:
/// they change what is measured or how soon something loads, never what an engine does.
struct Inherited {
    /// Its env job (a profile's switches, a test's)
    job: Option<std::sync::Arc<crate::env_track::Job>>,
    /// The hour its engines' wall clocks start at (a batch's: scheduler.rs pin_hour)
    hour: Option<f64>,
}

impl Inherited {
    fn here() -> Inherited {
        Inherited { job: crate::env_track::current(), hour: crate::scheduler::pinned_hour() }
    }

    fn enter(self) -> (crate::env_track::Entered, Option<crate::scheduler::HourPin>) {
        (crate::env_track::enter(self.job), self.hour.map(crate::scheduler::pin_hour))
    }
}

/// An engine on a thread of its own: calls to it run there in the order sent; dropped, it drops the engine there and the
/// thread ends
pub struct EngineThread {
    calls: Option<mpsc::Sender<Call>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// A call [`EngineThread::post`]ed, its answer to come
pub struct Pending<R> {
    answer: mpsc::Receiver<std::thread::Result<R>>,
}

impl<R> Pending<R> {
    /// Waits for the answer (the call's panic, again here)
    pub fn wait(self) -> R {
        match self.answer.recv() {
            Ok(Ok(answer)) => answer,
            Ok(Err(panic)) => resume_unwind(panic),
            Err(_) => panic!("an engine's thread ended before it answered"),
        }
    }
}

impl EngineThread {
    /// A thread named `name` with the run stack, on which `make` makes the engine (its error comes back here, the thread gone)
    pub fn spawn(name: &str, make: impl FnOnce() -> Result<Emulator, String> + Send + 'static) -> Result<EngineThread, String> {
        let inherited = Inherited::here();
        let (calls, incoming) = mpsc::channel::<Call>();
        let (made_tx, made_rx) = mpsc::sync_channel::<std::thread::Result<Result<(), String>>>(1);
        let thread = std::thread::Builder::new()
            .name(name.into())
            .stack_size(crate::record::run::RUN_STACK)
            .spawn(move || {
                let _entered = inherited.enter();
                let emulator = match catch_unwind(AssertUnwindSafe(make)) {
                    Ok(Ok(emulator)) => emulator,
                    Ok(Err(error)) => {
                        let _ = made_tx.send(Ok(Err(error)));
                        return;
                    }
                    Err(panic) => {
                        let _ = made_tx.send(Err(panic));
                        return;
                    }
                };
                let _ = made_tx.send(Ok(Ok(())));
                while let Ok(call) = incoming.recv() {
                    call(&emulator);
                }
                // (its Lua values go before its VM: loopback::release, as an Emulator's drop does on the thread that holds it)
                crate::loopback::release(&emulator.engine);
                drop(emulator);
            })
            .map_err(|error| format!("cannot start an engine's thread: {error}"))?;
        match made_rx.recv() {
            Ok(Ok(Ok(()))) => Ok(EngineThread { calls: Some(calls), thread: Some(thread) }),
            Ok(Ok(Err(error))) => {
                let _ = thread.join();
                Err(error)
            }
            Ok(Err(panic)) => {
                let _ = thread.join();
                resume_unwind(panic)
            }
            Err(_) => {
                let _ = thread.join();
                Err("an engine's thread ended before its engine was made".into())
            }
        }
    }

    /// Runs `f` on the engine's thread after the calls sent before it, its answer to come ([`Pending::wait`])
    pub fn post<R: Send + 'static>(&self, f: impl FnOnce(&Lua, &Rc<Engine>) -> R + Send + 'static) -> Pending<R> {
        let (answer_tx, answer) = mpsc::sync_channel(1);
        let call: Call = Box::new(move |emulator: &Emulator| {
            let answer = catch_unwind(AssertUnwindSafe(|| f(&emulator.lua, &emulator.engine)));
            let _ = answer_tx.send(answer);
        });
        if let Some(calls) = &self.calls {
            let _ = calls.send(call);
        }
        Pending { answer }
    }

    /// Runs `f` on the engine's thread and waits for its answer
    pub fn call<R: Send + 'static>(&self, f: impl FnOnce(&Lua, &Rc<Engine>) -> R + Send + 'static) -> R {
        self.post(f).wait()
    }
}

impl Drop for EngineThread {
    fn drop(&mut self) {
        drop(self.calls.take());
        if let Some(thread) = self.thread.take() {
            // (a panic there came back through its call already)
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made() -> Result<Emulator, String> {
        let engine = Engine::new(crate::Options::default())?;
        Emulator::start(engine, &crate::mount::ProjectSpec::default())
    }

    /// An engine made on a thread of its own answers calls in order, runs Luau there, and a panic in a call comes back as one
    #[test]
    fn an_engine_on_its_thread_answers_calls_in_order() {
        let thread = EngineThread::spawn("engine test", made).unwrap();
        let caller = std::thread::current().id();
        let first = thread.post(move |_, _| std::thread::current().id() != caller);
        let second = thread.post(|lua, _| lua.load("return 40 + 2").eval::<i64>().unwrap());
        assert!(first.wait());
        assert_eq!(second.wait(), 42);
        let panicked = catch_unwind(AssertUnwindSafe(|| thread.call(|_, _| -> () { panic!("in a call") })));
        assert!(panicked.is_err());
        assert!(thread.call(|_, engine| engine.loopback().is_none()));
    }

    /// An engine that cannot be made gives its error, and the thread is gone
    #[test]
    fn an_engine_that_cannot_be_made_gives_its_error() {
        let error = EngineThread::spawn("engine test", || Err("no engine".to_string())).err();
        assert_eq!(error.as_deref(), Some("no engine"));
    }
}
