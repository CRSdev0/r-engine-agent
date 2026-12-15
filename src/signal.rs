//! RBXScriptSignal / RBXScriptConnection state with Roblox's deferred event semantics (port of
//! `runtime/engine/signal.luau`). Firing queues one fresh thread per connected handler (and
//! resumes threads blocked in :Wait()) at the next resumption point. Measured in Studio: handlers
//! run newest first; :Once() and :Wait() are part of the same chain (with Connect A, B, C, then
//! Once, then Wait, a fire resumes Wait, Once, C, B, A).
//!
//! Storage is reused: a disconnected connection's slot and a freed instance's signal slots go
//! back to a free list, so a session that builds and destroys UIs for hours holds what its live
//! signals and connections need, not one entry per signal ever made. What can outlive a slot
//! carries its generation: a connection id (script-held RBXScriptConnection values, queued handler
//! jobs) and a script-held RBXScriptSignal ([`Signals::generation`]). A stale one is a
//! disconnected connection / a signal nothing fires.

use super::dom::ThinVec;
use super::value::Str;

/// A signal's slot. Ids held by the engine (an instance's signals, the services') are live by
/// construction; a script's RBXScriptSignal value also keeps the slot's generation.
pub type SignalId = u32;

/// Signal flags computed once at creation (lua/types.rs Connect/Once/Wait fast path)
pub(crate) const FLAG_RENDER_STEPPED: u8 = 1 << 0;
pub(crate) const FLAG_CAPABILITY_RESTRICTED: u8 = 1 << 1;
pub(crate) const FLAG_EQUIPPED: u8 = 1 << 2;
pub(crate) const FLAG_REMOTE_EVENT: u8 = 1 << 3;
pub(crate) const FLAG_TOUCH: u8 = 1 << 4;

fn signal_flags(label: &[u8]) -> u8 {
    match label {
        b"RunService.RenderStepped" => FLAG_RENDER_STEPPED,
        b"Tool.Equipped" => FLAG_EQUIPPED,
        b"BasePart.Touched" | b"BasePart.TouchEnded" => FLAG_TOUCH,
        _ => {
            if label.ends_with(b".OnServerEvent") || label.ends_with(b".OnClientEvent") {
                FLAG_REMOTE_EVENT
            } else if crate::reflection::CAPABILITY_EVENTS.iter().any(|&(class, event, _)| {
                label.len() == class.len() + 1 + event.len()
                    && label.starts_with(class.as_bytes())
                    && label.ends_with(event.as_bytes())
            }) {
                FLAG_CAPABILITY_RESTRICTED
            } else {
                0
            }
        }
    }
}

/// A connection: its slot and the slot's generation when it was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConnectionId {
    index: u32,
    generation: u32,
}

impl ConnectionId {
    /// A connection that was never connected (Connect on a signal whose instance was freed)
    pub const DISCONNECTED: ConnectionId = ConnectionId { index: u32::MAX, generation: 0 };

    /// The connection's slot (reused once it is disconnected; diagnostics: census.rs)
    #[inline]
    pub fn slot(&self) -> u32 {
        self.index
    }
}

/// A registered handler: a connection, or a thread blocked in :Wait().
#[derive(Clone, Debug)]
pub enum Handler {
    Connection(ConnectionId),
    Thread(mlua::Thread),
}

#[derive(Debug)]
pub struct SignalData {
    /// Signal name (tostring "Signal <Name>")
    pub name: Str,
    /// The name Roblox's diagnostics give it: the declaring class and the event (`IntValue.Changed`,
    /// `BindableEvent.Event`), `Object.<Property>Changed` for a property's signal, `Instance.<Name>AttributeChanged`
    pub label: Str,
    pub handlers: Vec<Handler>,
    /// The signal whose handlers this one's join ([`Signals::share`]): a value object's `changed` is Changed under another name
    /// (`SignalId::MAX` = none)
    shared: SignalId,
    generation: u32,
    /// How many of `handlers` are connections disconnected since: a long list keeps them where they are until a fire
    /// or a sweep takes them out ([`Signals::disconnect`])
    dead: u32,
    /// Bitmask of `FLAG_*` computed once from `label` at creation
    flags: u8,
    /// The connections its instance's Destroy took out of `handlers` ([`Signals::retire_all`]), whose queued handlers are still
    /// to run: their slots go at [`Signals::release_retired`] (one pointer while empty)
    retired: ThinVec<ConnectionId>,
}

/// The longest handler list a disconnect looks its connection up in and closes the gap of. A longer one leaves the
/// entry where it is ([`Signals::disconnect`]).
const SEARCHED_HANDLERS: usize = 32;

/// Whether a handler entry is still one: a waiting thread, or a connection that is connected (a disconnected one's slot
/// has another generation by now, whoever has it)
#[inline]
fn live_handler(connections: &[ConnectionData], handler: &Handler) -> bool {
    match handler {
        Handler::Connection(id) => connections.get(id.index as usize).is_some_and(|data| data.connected && data.generation == id.generation),
        Handler::Thread(_) => true,
    }
}

#[derive(Debug)]
pub struct ConnectionData {
    pub connected: bool,
    /// The handler while connected, when it is not in the handler table (`Signals::handlers`)
    callback: Option<mlua::Function>,
    pub once: bool,
    /// A :Once() connection whose signal fired: it reads disconnected and left the signal's handlers, and its queued
    /// handler still runs once (then the slot goes)
    fired: bool,
    /// Connected with ConnectParallel: runs in the parallel phase, after the signal's serial handlers (actors.rs)
    pub parallel: bool,
    /// Its instance was destroyed: it reads disconnected and left the signal's handlers, and the handlers queued for it before
    /// still run ([`Signals::retire_all`])
    destroyed: bool,
    pub signal: SignalId,
    generation: u32,
    /// The owner tag of the script run whose thread made it (scripts.rs; 0: none): a stopped run's runs no handler
    owner: u32,
}

#[derive(Default, Debug)]
pub struct Signals {
    signals: Vec<SignalData>,
    free_signals: Vec<SignalId>,
    /// The signals freed since the collector last asked ([`Signals::take_freed`])
    freed: Vec<SignalId>,
    connections: Vec<ConnectionData>,
    free_connections: Vec<u32>,
    /// The handlers of connected connections, by connection slot + 1, in one Luau table (`hold_in`):
    /// a Rust-side handle per handler takes a slot of the VM's reference stack each, and a story
    /// that rebuilds a large UI and keeps the old ones connected ran out of them (a million) after
    /// a few hundred rebuilds.
    ///
    /// A disconnected connection lets go of its handler: the closure and the instances it captures
    /// must be collectable, as in Roblox. (Kept, a UI a story removed stayed alive through the
    /// handlers it had disconnected.)
    handlers: Option<mlua::Table>,
    /// By connection slot + 1, the thread of a connection's last run when that run returned (its next run goes on it, as a
    /// client's does), and by -(slot + 1) the thread that connected it while memory categories are in use (a new thread of the
    /// connection's takes its category then): one Luau table, as the handlers are ([`Signals::take_threads`])
    threads: Option<mlua::Table>,
    /// How many connected connections are ConnectParallel ones
    parallel_connections: usize,
    /// A signal whose next fire reaches only the handlers it had when it was frozen ([`Signals::freeze`]), and how many of its
    /// handlers came after (they are its last ones: handlers join at the end)
    frozen: Option<(SignalId, usize)>,
}

impl Signals {
    /// Keeps handlers in `table` from now on (the engine's Luau state gives one at start).
    pub fn hold_in(&mut self, table: mlua::Table, threads: mlua::Table) {
        self.handlers = Some(table);
        self.threads = Some(threads);
    }

    /// The thread that connected `id` (Connect, Once), kept while memory categories are in use (lua/globals.rs)
    pub fn set_connector(&mut self, id: ConnectionId, thread: mlua::Thread) {
        if let (Some(threads), Some(_)) = (&self.threads, self.connection(id)) {
            let _ = threads.raw_set(-(id.index as i64 + 1), thread);
        }
    }

    /// The thread that connected `id`, when it was kept (memory categories in use, or a script run's thread: [`Self::set_connector`])
    pub fn connector(&self, id: ConnectionId) -> Option<mlua::Thread> {
        let threads = self.threads.as_ref()?;
        self.connection(id)?;
        threads.raw_get::<Option<mlua::Thread>>(-(id.index as i64 + 1)).ok().flatten()
    }

    /// The owner tag of the script run whose thread made `id` (scripts.rs), while it is connected
    pub fn owner(&self, id: ConnectionId) -> Option<u32> {
        self.connection(id).map(|data| data.owner)
    }

    /// Gives `id` the owner tag of the script run whose thread made it
    pub fn set_owner(&mut self, id: ConnectionId, owner: u32) {
        if let Some(data) = self.connections.get_mut(id.index as usize).filter(|data| data.generation == id.generation && data.connected) {
            data.owner = owner;
        }
    }

    /// For a handler of `id` about to run (before [`Self::begin_handler`]): the thread its last run returned on, taken (its next
    /// run goes on it), and the thread that connected it, if kept
    pub fn take_threads(&mut self, id: ConnectionId) -> (Option<mlua::Thread>, Option<mlua::Thread>) {
        let Some(threads) = &self.threads else { return (None, None) };
        if self.connection(id).is_none() {
            return (None, None);
        }
        let key = id.index as i64 + 1;
        let kept = threads.raw_get::<Option<mlua::Thread>>(key).ok().flatten();
        if kept.is_some() {
            let _ = threads.raw_set(key, mlua::Value::Nil);
        }
        let connector = if crate::lua::globals::memory_categories_set() { threads.raw_get::<Option<mlua::Thread>>(-key).ok().flatten() } else { None };
        (kept, connector)
    }

    /// A handler of `id` returned on `thread` without yielding: its next run goes on it, while `id` stays connected
    pub fn keep_thread(&mut self, id: ConnectionId, thread: &mlua::Thread) {
        if let (Some(threads), Some(_)) = (&self.threads, self.connection(id)) {
            let _ = threads.raw_set(id.index as i64 + 1, thread);
        }
    }

    pub fn create(&mut self, name: Str) -> SignalId {
        let label = name.clone();
        self.create_labelled(name, label)
    }

    /// [`Self::create`] with the name Roblox's diagnostics give the signal
    pub fn create_labelled(&mut self, name: Str, label: Str) -> SignalId {
        let flags = signal_flags(label.as_bytes());
        if let Some(id) = self.free_signals.pop() {
            let slot = &mut self.signals[id as usize];
            slot.name = name;
            slot.label = label;
            slot.flags = flags;
            return id;
        }
        self.signals.push(SignalData { name, label, handlers: Vec::new(), shared: SignalId::MAX, generation: 0, dead: 0, flags, retired: ThinVec::default() });
        (self.signals.len() - 1) as SignalId
    }

    /// [`Self::create_labelled`] for an event only Roblox's reflection data lists, whose Connect asks whether the calling code
    /// may connect (lua/listed_members.rs `connect_refusal`)
    pub(crate) fn create_restricted(&mut self, name: Str, label: Str) -> SignalId {
        let id = self.create_labelled(name, label);
        self.signals[id as usize].flags |= FLAG_CAPABILITY_RESTRICTED;
        id
    }

    /// What connects to `signal` or waits on it joins `other`'s handlers from now on, in one list with them: a signal of its own to
    /// scripts (`Value.changed ~= Value.Changed`) that fires as the other does.
    pub fn share(&mut self, signal: SignalId, other: SignalId) {
        self.signals[signal as usize].shared = other;
    }

    #[inline]
    pub fn get(&self, id: SignalId) -> &SignalData {
        &self.signals[id as usize]
    }

    #[inline]
    pub(crate) fn flags(&self, id: SignalId) -> u8 {
        self.signals[id as usize].flags
    }

    /// The generation of a signal's slot: what a script's RBXScriptSignal value remembers, to
    /// know later whether the slot is still its signal (`is_current`).
    #[inline]
    pub fn generation(&self, id: SignalId) -> u32 {
        self.signals[id as usize].generation
    }

    #[inline]
    pub fn is_current(&self, id: SignalId, generation: u32) -> bool {
        self.signals.get(id as usize).is_some_and(|signal| signal.generation == generation)
    }

    /// Frees a signal whose owner is gone (a freed instance): its connections are disconnected,
    /// waiting threads dropped, and the slot is reused by a later `create`.
    pub fn free(&mut self, id: SignalId) {
        self.disconnect_all(id);
        let signal = &mut self.signals[id as usize];
        signal.name = Str::default();
        signal.handlers = Vec::new();
        signal.shared = SignalId::MAX;
        signal.flags = 0;
        if self.frozen.is_some_and(|(frozen, _)| frozen == id) {
            self.frozen = None;
        }
        signal.generation = signal.generation.wrapping_add(1);
        self.free_signals.push(id);
        self.freed.push(id);
    }

    /// The signals freed since this was last called: the collector's own and those a hook of a freed instance let go
    /// of (a track's marker signals). Their slots are reused, so what scripts were handed for them must be forgotten
    /// with them (lua::raw): a script asking for the slot's next signal got the dead one's userdata, and its handlers
    /// connected to nothing.
    pub fn take_freed(&mut self) -> Vec<SignalId> {
        std::mem::take(&mut self.freed)
    }

    /// (live signals, live connections) (diagnostics and tests)
    pub fn counts(&self) -> (usize, usize) {
        (self.signals.len() - self.free_signals.len(), self.connections.len() - self.free_connections.len())
    }

    /// (signal slots, connection slots) ever allocated (diagnostics and tests)
    pub fn capacity(&self) -> (usize, usize) {
        (self.signals.len(), self.connections.len())
    }

    /// The connection `id` names, while it is connected.
    #[inline]
    pub fn connection(&self, id: ConnectionId) -> Option<&ConnectionData> {
        self.connections.get(id.index as usize).filter(|data| data.generation == id.generation && data.connected)
    }

    /// RBXScriptConnection.Connected: false from the fire on for a :Once() connection (measured in a playing client,
    /// Studio 0.744: tools/parity/probes/signals.luau), while its queued handler is still to run.
    pub fn is_connected(&self, id: ConnectionId) -> bool {
        self.connection(id).is_some_and(|data| !data.fired && !data.destroyed)
    }

    pub fn connect(&mut self, signal: SignalId, callback: mlua::Function, once: bool) -> ConnectionId {
        self.connect_with(signal, callback, once, false)
    }

    pub fn connect_with(&mut self, signal: SignalId, callback: mlua::Function, once: bool, parallel: bool) -> ConnectionId {
        let shared = self.signals[signal as usize].shared;
        let signal = if shared != SignalId::MAX { shared } else { signal };
        let index = match self.free_connections.pop() {
            Some(index) => index,
            None => {
                self.connections.push(ConnectionData { connected: false, callback: None, once: false, fired: false, parallel: false, destroyed: false, signal: 0, generation: 0, owner: 0 });
                (self.connections.len() - 1) as u32
            }
        };
        let callback = match &self.handlers {
            Some(table) if table.raw_set(index as i64 + 1, &callback).is_ok() => None,
            _ => Some(callback),
        };
        let data = &mut self.connections[index as usize];
        (data.connected, data.callback, data.once, data.parallel, data.signal) = (true, callback, once, parallel, signal);
        data.fired = false;
        data.destroyed = false;
        data.owner = 0;
        self.parallel_connections += usize::from(parallel);
        let id = ConnectionId { index, generation: data.generation };
        self.signals[signal as usize].handlers.push(Handler::Connection(id));
        self.joined(signal);
        id
    }

    /// Lets a connection's slot go (it was just disconnected): its handler is dropped and ids of
    /// it become stale.
    fn release(&mut self, index: u32) {
        let data = &mut self.connections[index as usize];
        self.parallel_connections -= usize::from(data.parallel && data.connected);
        data.connected = false;
        data.fired = false;
        data.destroyed = false;
        data.generation = data.generation.wrapping_add(1);
        if data.callback.take().is_none() {
            if let Some(table) = &self.handlers {
                let _ = table.raw_set(index as i64 + 1, mlua::Value::Nil);
            }
        }
        if let Some(threads) = &self.threads {
            let _ = threads.raw_set(index as i64 + 1, mlua::Value::Nil);
            let _ = threads.raw_set(-(index as i64 + 1), mlua::Value::Nil);
        }
        self.free_connections.push(index);
        crate::census::released(index);
    }

    /// Registers a thread blocked in :Wait() (resumed once by the next fire).
    pub fn wait(&mut self, signal: SignalId, thread: mlua::Thread) {
        let shared = self.signals[signal as usize].shared;
        let signal = if shared != SignalId::MAX { shared } else { signal };
        self.signals[signal as usize].handlers.push(Handler::Thread(thread));
        self.joined(signal);
    }

    pub fn disconnect(&mut self, connection: ConnectionId) {
        let Some(data) = self.connection(connection) else {
            return;
        };
        // (a :Once() connection that fired left the signal's handlers already; a Disconnect before its queued handler runs drops
        // that run, as for any connection: measured in a 0.747 playing client and a server, tools/parity/probes/signal_cut.luau;
        // one of a destroyed instance left them too, at `retire_all`)
        if data.fired || data.destroyed {
            self.release(connection.index);
            return;
        }
        let signal = data.signal;
        let entry = &mut self.signals[signal as usize];
        let handlers = &mut entry.handlers;
        if handlers.len() > SEARCHED_HANDLERS {
            // A long list keeps the entry where it is. Looked up and taken out, each disconnect went through the list
            // and moved what came after: a signal's 100,000 connections disconnected one by one (a UI of that many
            // buttons torn down) cost 5 billion steps. The entry is told from a live one by its connection's slot,
            // whose generation `release` moves on: every reader of the list passes it over, the next fire drops it, and
            // a sweep drops them all once they are half the list, so a signal that is connected to and disconnected
            // from without ever firing holds no more than twice its live handlers. Its place among the others, and so
            // the order they run in and the count of those a frozen signal took after it froze, are as they were.
            debug_assert!(handlers.iter().any(|h| matches!(h, Handler::Connection(c) if *c == connection)), "a connected connection is among its signal's handlers");
            entry.dead += 1;
            self.release(connection.index);
            if self.signals[signal as usize].dead as usize * 2 >= self.signals[signal as usize].handlers.len() {
                self.sweep(signal);
            }
            return;
        }
        if let Some(index) = handlers
            .iter()
            .position(|h| matches!(h, Handler::Connection(c) if *c == connection))
        {
            // (one that joined a frozen signal after it froze leaves the count)
            if let Some((frozen, added)) = &mut self.frozen
                && *frozen == signal
                && index + *added >= handlers.len()
            {
                *added -= 1;
            }
            handlers.remove(index);
        }
        self.release(connection.index);
    }

    /// Takes the disconnected connections' entries out of a signal's handlers ([`Self::disconnect`]): those among the
    /// handlers a frozen signal took after it froze leave that count.
    fn sweep(&mut self, signal: SignalId) {
        let connections = &self.connections;
        let entry = &mut self.signals[signal as usize];
        let len = entry.handlers.len();
        let later = match self.frozen {
            Some((frozen, added)) if frozen == signal => added.min(len),
            _ => 0,
        };
        let (mut index, mut later_gone) = (0, 0);
        entry.handlers.retain(|handler| {
            index += 1;
            let live = live_handler(connections, handler);
            later_gone += usize::from(!live && index > len - later);
            live
        });
        entry.dead = 0;
        if let Some((frozen, added)) = &mut self.frozen
            && *frozen == signal
        {
            *added -= later_gone.min(*added);
        }
    }

    #[inline]
    pub fn has_handlers(&self, signal: SignalId) -> bool {
        let signal = &self.signals[signal as usize];
        signal.handlers.len() > signal.dead as usize
    }

    /// The next fire of `signal` reaches the handlers it has now, not those added before it fires (RunService.Heartbeat: a
    /// client takes its handlers between the wait step's resumptions and the deferred pass after them; a connection or a Wait
    /// that pass makes waits for the next frame's. Measured, a 0.747 playing client and server, the scripts' and a job's alike,
    /// and Studio 0.748's edit session: tools/parity/probes/edit_points.luau)
    pub fn freeze(&mut self, signal: SignalId) {
        self.frozen = Some((signal, 0));
    }

    /// A handler joined `signal` (at the end of its list)
    #[inline]
    fn joined(&mut self, signal: SignalId) {
        if let Some((frozen, added)) = &mut self.frozen
            && *frozen == signal
        {
            *added += 1;
        }
    }

    /// The handlers of one fire, newest first, the ConnectParallel ones (also newest first) after the others; waiting
    /// threads leave the chain, and so do :Once() connections (they read disconnected from the fire on, and a second
    /// fire before their handler runs does not reach them: measured, Studio 0.744, tools/parity/probes/signals.luau).
    pub fn take_handlers(&mut self, signal: SignalId) -> Vec<Handler> {
        // (a frozen signal's fire takes the handlers it had when it froze, those still there: the ones after them stay)
        let later = match self.frozen {
            Some((frozen, added)) if frozen == signal => {
                self.frozen = None;
                added
            }
            _ => 0,
        };
        let connections = &mut self.connections;
        let entry = &mut self.signals[signal as usize];
        let handlers = &mut entry.handlers;
        let held = handlers.len() - later.min(handlers.len());
        // (a long list's disconnected connections are still in it, where they were: [`Self::disconnect`])
        let mut result: Vec<Handler> = if entry.dead == 0 {
            handlers[..held].iter().rev().cloned().collect()
        } else {
            handlers[..held].iter().rev().filter(|handler| live_handler(connections, handler)).cloned().collect()
        };
        let swept = entry.dead > 0;
        let mut index = 0;
        handlers.retain(|handler| {
            index += 1;
            (!swept || live_handler(connections, handler))
                && (index > held
                    || match handler {
                        Handler::Connection(id) => match connections.get_mut(id.index as usize) {
                            Some(data) if data.once && data.connected && data.generation == id.generation => {
                                data.fired = true;
                                false
                            }
                            _ => true,
                        },
                        Handler::Thread(_) => false,
                    })
        });
        entry.dead = 0;
        if self.parallel_connections > 0 {
            let parallel = |handler: &Handler| matches!(handler, Handler::Connection(id) if self.connection(*id).is_some_and(|data| data.parallel));
            if result.iter().any(parallel) {
                crate::sort::by_key(&mut result, parallel);
            }
        }
        result
    }

    /// Whether `connection` was made with ConnectParallel.
    pub fn is_parallel(&self, connection: ConnectionId) -> bool {
        self.connection(connection).is_some_and(|data| data.parallel)
    }

    /// Disconnects every connection and drops waiting threads.
    pub fn disconnect_all(&mut self, signal: SignalId) {
        let handlers = self.take_all(signal);
        for handler in handlers {
            if let Handler::Connection(id) = handler
                && self.connection(id).is_some()
            {
                self.release(id.index);
            }
        }
        self.release_retired(signal);
    }

    /// Takes every handler out of a signal (a frozen one's count of those that joined after it froze with them)
    fn take_all(&mut self, signal: SignalId) -> Vec<Handler> {
        let handlers = std::mem::take(&mut self.signals[signal as usize].handlers);
        self.signals[signal as usize].dead = 0;
        if let Some((frozen, added)) = &mut self.frozen
            && *frozen == signal
        {
            *added = 0;
        }
        handlers
    }

    /// Destroy's disconnect of a signal of the instance: each connection reads disconnected from now on and no later fire reaches
    /// it, while the handlers already queued for it still run; waiting threads are dropped (a later fire resumes none). Roblox's
    /// documentation (Deferred engine events) says so: a Destroy disconnects at once, yet the handlers of events already pending
    /// still run; measured, Studio 0.750: `Connected` is false right after Destroy returns, and a
    /// thread waiting on an event of the instance stays suspended when the event fires after it. The slots go at
    /// [`Self::release_retired`], which Destroy queues after what it fired.
    pub fn retire_all(&mut self, signal: SignalId) {
        let handlers = self.take_all(signal);
        for handler in handlers {
            if let Handler::Connection(id) = handler
                && let Some(data) = self.connections.get_mut(id.index as usize).filter(|data| data.connected && data.generation == id.generation)
            {
                data.destroyed = true;
                self.signals[signal as usize].retired.push(id);
            }
        }
    }

    /// Lets the connections [`Self::retire_all`] took out go (those not disconnected since)
    pub fn release_retired(&mut self, signal: SignalId) {
        let retired = std::mem::take(&mut self.signals[signal as usize].retired);
        for id in retired {
            if self.connection(id).is_some() {
                self.release(id.index);
            }
        }
    }

    /// For a connection handler about to run: whether it is still connected (a :Once()
    /// connection disconnects here, as RunHandler does), its callback and its signal.
    pub fn begin_handler(&mut self, connection: ConnectionId) -> Option<(mlua::Function, SignalId)> {
        let data = self.connection(connection)?;
        let (once, fired, held, signal) = (data.once, data.fired, data.callback.clone(), data.signal);
        let callback = held.or_else(|| self.handlers.as_ref()?.raw_get::<Option<mlua::Function>>(connection.index as i64 + 1).ok()?);
        if fired {
            // (it left the signal's handlers when the signal fired)
            self.release(connection.index);
        } else if once {
            self.disconnect(connection);
        }
        callback.map(|callback| (callback, signal))
    }

    /// Threads blocked in :Wait() on any signal (diagnostics: census.rs).
    pub fn visit_waiting(&self, visit: &mut dyn FnMut(&mlua::Thread)) {
        for signal in &self.signals {
            for handler in &signal.handlers {
                if let Handler::Thread(thread) = handler {
                    visit(thread);
                }
            }
        }
    }

    /// Every connected connection with its signal (diagnostics: census.rs).
    pub fn visit_connections(&self, visit: &mut dyn FnMut(SignalId, ConnectionId)) {
        for (index, signal) in self.signals.iter().enumerate() {
            for handler in &signal.handlers {
                if let Handler::Connection(id) = handler {
                    if self.connection(*id).is_some() {
                        visit(index as SignalId, *id);
                    }
                }
            }
        }
    }

    /// The connected handlers of a signal with their callbacks (diagnostics: `lua::leaks`).
    pub fn connected(&self, signal: SignalId) -> Vec<mlua::Function> {
        self.signals[signal as usize]
            .handlers
            .iter()
            .filter_map(|handler| match handler {
                Handler::Connection(id) => {
                    let data = self.connection(*id)?;
                    data.callback.clone().or_else(|| self.handlers.as_ref()?.raw_get::<Option<mlua::Function>>(id.index as i64 + 1).ok()?)
                }
                Handler::Thread(_) => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A signal's handlers as they were kept before a long list kept its disconnected connections in place: one list,
    /// each disconnect looked up and taken out.
    #[derive(Default)]
    struct Plain {
        handlers: Vec<(ConnectionId, bool)>,
        fired: Vec<ConnectionId>,
        frozen: Option<usize>,
    }

    impl Plain {
        fn connect(&mut self, id: ConnectionId, once: bool) {
            self.handlers.push((id, once));
            if let Some(added) = &mut self.frozen {
                *added += 1;
            }
        }

        fn disconnect(&mut self, id: ConnectionId) {
            if let Some(at) = self.fired.iter().position(|fired| *fired == id) {
                self.fired.remove(at);
                return;
            }
            if let Some(index) = self.handlers.iter().position(|(handler, _)| *handler == id) {
                if let Some(added) = &mut self.frozen
                    && index + *added >= self.handlers.len()
                {
                    *added -= 1;
                }
                self.handlers.remove(index);
            }
        }

        fn take(&mut self) -> Vec<ConnectionId> {
            let later = self.frozen.take().unwrap_or(0);
            let held = self.handlers.len() - later.min(self.handlers.len());
            let result = self.handlers[..held].iter().rev().map(|(id, _)| *id).collect();
            let mut index = 0;
            let fired = &mut self.fired;
            self.handlers.retain(|&(id, once)| {
                index += 1;
                if index <= held && once {
                    fired.push(id);
                }
                index > held || !once
            });
            result
        }
    }

    fn next(seed: &mut u64) -> u64 {
        *seed ^= *seed >> 12;
        *seed ^= *seed << 25;
        *seed ^= *seed >> 27;
        seed.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// A connection a Destroy retired left its signal's handlers then: disconnected later, with more handlers on the signal than a
    /// disconnect searches, it lets its slot go and counts no entry of the list as dead; a :Once() one the same, when its queued
    /// handler runs.
    #[test]
    fn a_retired_connection_disconnects_outside_a_long_handler_list() {
        let lua = mlua::Lua::new();
        let callback = lua.create_function(|_, ()| Ok(())).unwrap();
        let mut signals = Signals::default();
        let signal = signals.create(Str::from("Probe"));
        let retired = signals.connect(signal, callback.clone(), false);
        let once = signals.connect(signal, callback.clone(), true);
        signals.retire_all(signal);
        for _ in 0..=SEARCHED_HANDLERS {
            signals.connect(signal, callback.clone(), false);
        }
        signals.disconnect(retired);
        assert!(signals.connection(retired).is_none());
        assert!(signals.begin_handler(once).is_some(), "its queued handler still runs");
        assert!(signals.connection(once).is_none());
        let entry = &signals.signals[signal as usize];
        assert_eq!((entry.dead, entry.handlers.len()), (0, SEARCHED_HANDLERS + 1));
    }

    /// A signal with many connections fires, freezes, counts and disconnects exactly as one whose every disconnect is
    /// looked up and taken out of the list: the same connections in the same order at every fire, the same answer to
    /// whether it has handlers, through connects, :Once() connections, disconnects in any order (before and after a
    /// fire), freezes and connection slots reused.
    #[test]
    fn a_long_handler_list_fires_as_one_whose_disconnects_are_taken_out() {
        let lua = mlua::Lua::new();
        let callback = lua.create_function(|_, ()| Ok(())).unwrap();
        for round in 0..40u64 {
            let mut seed = 0x9e37_79b9_7f4a_7c15 ^ (round + 1).wrapping_mul(0x1234_5678_9abc_def1);
            let mut signals = Signals::default();
            let signal = signals.create(Str::from("Probe"));
            let other = signals.create(Str::from("Other"));
            let mut plain = Plain::default();
            let mut known: Vec<ConnectionId> = Vec::new();
            // (rounds that stay short, rounds that grow long, rounds that go back and forth across the threshold)
            let target = [8, 40, 120, 400][(round % 4) as usize];
            for step in 0..3000 {
                let live = plain.handlers.len();
                let roll = next(&mut seed) % 100;
                if roll < if live < target { 60 } else { 35 } {
                    let once = next(&mut seed) % 5 == 0;
                    let id = signals.connect(signal, callback.clone(), once);
                    plain.connect(id, once);
                    known.push(id);
                    // (now and then a connection of another signal, so slots are shared and reused across signals)
                    if next(&mut seed) % 7 == 0 {
                        let stray = signals.connect(other, callback.clone(), false);
                        signals.disconnect(stray);
                    }
                } else if roll < 90 {
                    if !known.is_empty() {
                        // (the newest, the oldest or any; some of them disconnected already)
                        let at = match next(&mut seed) % 3 {
                            0 => known.len() - 1,
                            1 => 0,
                            _ => (next(&mut seed) % known.len() as u64) as usize,
                        };
                        let id = if next(&mut seed) % 4 == 0 { known[at] } else { known.swap_remove(at) };
                        signals.disconnect(id);
                        plain.disconnect(id);
                    }
                } else if roll < 95 {
                    signals.freeze(signal);
                    plain.frozen = Some(0);
                } else {
                    let taken: Vec<ConnectionId> = signals
                        .take_handlers(signal)
                        .into_iter()
                        .map(|handler| match handler {
                            Handler::Connection(id) => id,
                            Handler::Thread(_) => unreachable!(),
                        })
                        .collect();
                    assert_eq!(taken, plain.take(), "round {round}, step {step}: the handlers of a fire, newest first");
                    // (a :Once() connection's queued handler runs, or it is disconnected first)
                    for id in taken {
                        if next(&mut seed) % 2 == 0 && signals.begin_handler(id).is_some() {
                            plain.disconnect_if_once(id);
                        }
                    }
                }
                assert_eq!(signals.has_handlers(signal), !plain.handlers.is_empty(), "round {round}, step {step}");
                let entry = signals.get(signal);
                assert_eq!(entry.handlers.len() - entry.dead as usize, plain.handlers.len(), "round {round}, step {step}: live handlers");
                assert!(entry.handlers.len() <= SEARCHED_HANDLERS.max(2 * plain.handlers.len()) + 1, "round {round}, step {step}: no more than twice the live ones are kept");
                let mut listed = Vec::new();
                signals.visit_connections(&mut |of, id| {
                    if of == signal {
                        listed.push(id);
                    }
                });
                assert_eq!(listed, plain.handlers.iter().map(|(id, _)| *id).collect::<Vec<_>>(), "round {round}, step {step}: the connected ones, oldest first");
            }
            for id in known {
                assert_eq!(signals.is_connected(id), plain.handlers.iter().any(|(handler, _)| *handler == id));
            }
        }
    }

    impl Plain {
        /// A :Once() connection's handler ran: its connection is gone
        fn disconnect_if_once(&mut self, id: ConnectionId) {
            if let Some(at) = self.fired.iter().position(|fired| *fired == id) {
                self.fired.remove(at);
            }
        }
    }

    /// Disconnecting a signal's connections one by one costs their number, whichever end they are taken from: 100,000
    /// of them in milliseconds, where each disconnect went through the list and moved the rest of it (5 billion
    /// steps). The signal then has no handlers and holds no entry.
    #[test]
    fn disconnecting_every_connection_of_a_signal_costs_their_number() {
        const CONNECTIONS: usize = 100_000;
        let lua = mlua::Lua::new();
        let callback = lua.create_function(|_, ()| Ok(())).unwrap();
        for (order, name) in [(0, "oldest first"), (1, "newest first"), (2, "every other, then the rest")] {
            let mut signals = Signals::default();
            let signal = signals.create(Str::from("Probe"));
            let mut ids: Vec<ConnectionId> = (0..CONNECTIONS).map(|_| signals.connect(signal, callback.clone(), false)).collect();
            match order {
                1 => ids.reverse(),
                2 => ids = ids.iter().step_by(2).chain(ids.iter().skip(1).step_by(2)).copied().collect(),
                _ => {}
            }
            let started = std::time::Instant::now();
            for &id in &ids {
                signals.disconnect(id);
            }
            let took = started.elapsed();
            eprintln!("Signal: {CONNECTIONS} connections disconnected {name}: {took:?}");
            assert!(!signals.has_handlers(signal));
            assert!(signals.get(signal).handlers.len() <= SEARCHED_HANDLERS, "{} entries left", signals.get(signal).handlers.len());
            assert_eq!(signals.counts().1, 0);
            assert!(signals.take_handlers(signal).is_empty());
            assert!(took < std::time::Duration::from_millis(1500), "{name}: {took:?}");
        }
    }
}
