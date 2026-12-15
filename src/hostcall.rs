//! `Context.HostCall(Request)`: a harness talks to the program that started r-engine while the run goes on (public issue 83). A tool
//! that drives runs from outside (it sends the harness the work to do, answers its requests for files or processes, takes its
//! results) needs that in the middle of a run, where `--context` comes only at the start and the summary only at the end.
//!
//! The launcher listens on a loopback port and starts r-engine with two variables: [`ADDRESS_VAR`] (`127.0.0.1:<port>` or
//! `[::1]:<port>`) and [`TOKEN_VAR`] (a secret r-engine sends first, so the host knows it talks to the r-engine it started). r-engine reads
//! both once, at the start of the process, and takes them out of its environment then ([`take_environment`]): no process r-engine
//! starts, and nothing that reads the environment later (a Lune script's `process.env`, a service's key), sees them.
//!
//! - **Who has it.** Only a harness's `Context` (record/run.rs `context_table`), in `r-engine run` and `r-engine record` (each job of a
//!   `--batch`, both sides of a loopback pair and each client of a roster), and only when both variables are set. Game scripts,
//!   Actors and replication never get it: the harness decides what crosses, and the runner holds the harness's Prepare and Run as
//!   it loads them, so game code that reaches the harness's module cannot redirect the Context to a function of its own. Nothing
//!   runs the harness a second time while it talks to a host: a `--service` client with one runs the command itself, a profile's
//!   CPU pass and a recording's timing check are skipped, and a `--batch` runs its jobs one at a time, in their order.
//! - **The address.** A numeric loopback address and a port, written plainly, nothing else: 127.0.0.0/8 or `::1`, never a host
//!   name (nothing is looked up), `0.0.0.0`, another machine's address, an IPv4-mapped form (`[::ffff:127.0.0.1]`), a scope, a port
//!   with leading zeros. Anything else, or one variable without the other, fails the command at its start ([`parse_address`]); the
//!   message names the variable and the form it takes, never the value (a token put there by mistake is not printed).
//! - **The wire** (issue 83's tool's): one TCP connection a process, dialled on the first call. Every message either way is a
//!   frame: its length as 4 bytes, little-endian, then that many bytes. The first frame on the connection is the token, answered by
//!   nothing; then each call sends its request as a frame and reads one frame back, its reply, which becomes the call's string (any
//!   bytes). The host sends nothing unasked: what it sends past a reply is read as the next call's reply.
//! - **Limits.** A request or reply is at most [`MAX_FRAME`] bytes (64 MiB). A longer request raises before anything is sent;
//!   a reply whose length says more raises before any of it is read, and ends the session. The reply's buffer starts at
//!   [`FIRST_RESERVE`] and grows as its bytes come, so a length that promises more than the host sends costs only what it sent.
//! - **Failures raise, at the harness's call** (`Context.HostCall: ...`, which a `pcall` catches), and nothing that fails hangs
//!   the run or ends r-engine. What the call refused before it sent a byte (a request that is not a string or is over the limit, a
//!   deadline that came while it waited for its turn) leaves the connection as it was. A failure of the connection itself (a
//!   refused dial or one that reached r-engine itself, a host that closes it, a broken connection, a reply over the limit, a cap that
//!   came in the middle of an exchange) ends the session: every later call raises that it is gone, and r-engine never dials again,
//!   since nothing proves that a later listener on the port is the host (it would get the token and the requests). Whether the
//!   host acted on a request whose reply was lost is unknown; the launcher starts a new run, with a new token, to go on.
//! - **A host that never answers.** The call waits: a slow host is no error, however slow, because a timeout of its own would
//!   make a run's result depend on the host's speed. What bounds it is the run's own wall-clock cap, from the call's start to its
//!   end (its turn, the dial, each read and write: [`Link::call`]): the process's cap (watchdog.rs `cap_run`: `--max-wall-seconds`,
//!   `R_ENGINE_MAX_WALL_SECONDS`, by default 10 minutes plus 20 s a virtual second) ends a blocked process with exit 124, and a run's
//!   own deadline (each `--batch` job has one, by the same rule) ends the call with an error and the run with 124; and the parent
//!   watch.
//! - **Determinism.** The call blocks the thread the run steps on: no thread resumes, no frame steps (neither does the other
//!   side of a loopback pair or another client) and the virtual clock stands while it waits, so a run reads the same for the same
//!   replies however long the host takes (LogService's timestamps, the one clock a script reads that was the machine's, are the
//!   run's own in a run with a host: lib.rs `log_line`). The wait is no script work: the work clock charges the call as any call
//!   into the engine, the watchdog's host-time looks are given back the time the thread was blocked in it, less the CPU time the
//!   call took ([`Called::blocked`], watchdog.rs `refund`), and the thread's CPU time, which the backstop reads, does not move
//!   while it is blocked.
//! - **Calls are serialized.** A call holds the thread it is made on, so no other coroutine of the run runs until it returns: a
//!   second call is made only after the first has its reply. Calls from other threads take turns on the connection.
//! - **The token** is kept here alone. It is sent as the first frame of the connection and nowhere else: no message, log,
//!   summary, recording or profile has it, and this module has no `Debug` that could print it (the process's memory holds it, so a
//!   dump of the process would).

use std::{
    ffi::OsString,
    io::{ErrorKind, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    sync::{Condvar, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

/// The variable that names the host: the numeric loopback `ip:port` it listens on
pub(crate) const ADDRESS_VAR: &str = "R_ENGINE_HOST_CALL";

/// The variable that holds the token r-engine sends first on the connection
pub(crate) const TOKEN_VAR: &str = "R_ENGINE_HOST_TOKEN";

/// The longest request or reply, in bytes (64 MiB): far past a file, a stream's chunk or a JSON message a harness passes, and
/// small enough that a reply this long is a harness's choice, not a length prefix gone wrong
pub(crate) const MAX_FRAME: usize = 64 << 20;

/// What a reply's buffer reserves before its bytes come (64 KiB); it grows as they come
pub(crate) const FIRST_RESERVE: usize = 64 << 10;

/// A request this short goes out in one write with the bytes before it (the token's frame, its length)
const ONE_WRITE: usize = 4 << 10;

/// How long a dial waits for the host to take the connection (a loopback port answers at once; Windows retries a refused one for
/// about 2 s before it reports it)
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How far before its timeout a socket's wait may end on the run's clock. Windows ends one up to about half a millisecond early
/// (about one read in a hundred on a fresh connection, measured on Windows 11); the slack allows a whole tick of its timer at
/// the default resolution (15.625 ms). A read or write armed with the time left that timed out this near the deadline timed
/// out at it
const TIMER_SLACK: Duration = Duration::from_millis(16);

/// The host the process talks to, once [`take_environment`] read it (`None`: no host, or a command that has none)
static HOST: OnceLock<Option<Link>> = OnceLock::new();

/// What [`take_environment`] came to the first time: a later call reports it again (an error stays one)
static TAKEN: OnceLock<Result<(), String>> = OnceLock::new();

/// A host: where it listens, the token, and the session (calls take turns on it)
pub(crate) struct Link {
    address: SocketAddr,
    token: Vec<u8>,
    session: Mutex<Session>,
    /// Wakes a call waiting for its turn when the call in progress ends
    turn: Condvar,
}

/// The link between calls
#[derive(Default)]
struct Session {
    /// A call is in progress (on another thread), and holds the connection
    busy: bool,
    /// The connection, once dialled
    connection: Option<Connection>,
    /// Why the session ended (its connection failed or was lost): every later call raises it, and nothing dials again
    lost: Option<String>,
}

struct Connection {
    stream: TcpStream,
    /// The token went out on it
    greeted: bool,
    /// Its reads and writes have a timeout set (a call with a deadline set one; a call without clears it)
    timed: bool,
}

/// Why a call failed: the message the harness's call raises (after `Context.HostCall: `), and whether the run's wall-clock cap
/// ended the wait
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub(crate) message: String,
    pub(crate) capped: bool,
}

impl Failure {
    fn new(message: String) -> Failure {
        Failure { message, capped: false }
    }
}

/// What a call came to, and how long its thread was blocked in it: waiting for its turn, for the dial, and inside the socket's
/// reads and writes (the time the watchdog is given back: watchdog.rs `refund`)
pub(crate) struct Called {
    pub(crate) result: Result<Vec<u8>, Failure>,
    pub(crate) blocked: Duration,
}

/// Reads [`ADDRESS_VAR`] and [`TOKEN_VAR`] once, at the start of the process, and takes both out of its environment, so no
/// process r-engine starts (and nothing that reads the environment later) sees them. With `use_them` (`r-engine run`, `r-engine record`) the
/// process's runs get `Context.HostCall` when both are set (an empty one is unset); what is wrong with them is the error, which
/// the command fails with before it starts. Other commands only take them out. A second call is an error: the variables are gone.
///
/// # Safety
/// It changes the process's environment: call it before the process starts a thread (the `r-engine` binary's `main` does, first).
pub unsafe fn take_environment(use_them: bool) -> Result<(), String> {
    if let Some(taken) = TAKEN.get() {
        return Err(match taken {
            Ok(()) => format!("{ADDRESS_VAR} and {TOKEN_VAR} were read already: r-engine reads them once, as it starts"),
            Err(error) => error.clone(),
        });
    }
    let (address, token) = (std::env::var_os(ADDRESS_VAR), std::env::var_os(TOKEN_VAR));
    if address.is_some() || token.is_some() {
        // SAFETY: the caller's: no other thread reads or writes the environment yet
        unsafe {
            std::env::remove_var(ADDRESS_VAR);
            std::env::remove_var(TOKEN_VAR);
        }
    }
    let outcome = match if use_them { setting(address, token) } else { Ok(None) } {
        Ok(host) => {
            let _ = HOST.set(host.map(|(address, token)| Link::new(address, token)));
            Ok(())
        }
        Err(error) => {
            let _ = HOST.set(None);
            Err(error)
        }
    };
    TAKEN.get_or_init(|| outcome).clone()
}

/// Whether this process's runs have `Context.HostCall`
pub(crate) fn configured() -> bool {
    HOST.get().is_some_and(Option::is_some)
}

/// What the two variables' values say: the host's address and the token, none (neither set), or what is wrong (never quoting
/// either value)
fn setting(address: Option<OsString>, token: Option<OsString>) -> Result<Option<(SocketAddr, Vec<u8>)>, String> {
    let (address, token) = (address.filter(|value| !value.is_empty()), token.filter(|value| !value.is_empty()));
    match (address, token) {
        (None, None) => Ok(None),
        (Some(_), None) => Err(format!("{ADDRESS_VAR} is set without {TOKEN_VAR}: Context.HostCall needs both (or neither)")),
        (None, Some(_)) => Err(format!("{TOKEN_VAR} is set without {ADDRESS_VAR}: Context.HostCall needs both (or neither)")),
        (Some(address), Some(token)) => {
            let address = address.into_string().map_err(|_| format!("{ADDRESS_VAR} is not text: {EXPECTED} expected"))?;
            let address = parse_address(&address)?;
            let token = token.into_string().map_err(|_| format!("{TOKEN_VAR} is not text"))?.into_bytes();
            if token.len() > MAX_FRAME {
                return Err(format!("{TOKEN_VAR} is longer than a frame may be ({MAX_FRAME} bytes)"));
            }
            Ok(Some((address, token)))
        }
    }
}

/// The form [`ADDRESS_VAR`] takes, as its errors say it
const EXPECTED: &str = "a numeric loopback address and port, 127.x.y.z:<port> or [::1]:<port> (host names are not looked up)";

/// [`ADDRESS_VAR`]'s value as the address r-engine dials: a numeric IPv4 loopback address (127.0.0.0/8) or `[::1]`, with a port
/// other than 0, written as the address writes itself. A host name (nothing is looked up), `0.0.0.0`, another address, an
/// IPv4-mapped one (`[::ffff:127.0.0.1]`), an IPv6 scope (`%0` included), a port with leading zeros, a missing port and anything
/// that is not exactly an address and a port are refused. The errors name the variable, never its value (a token set there by
/// mistake is not printed); one that parsed says how to write it.
pub(crate) fn parse_address(text: &str) -> Result<SocketAddr, String> {
    let Ok(address) = text.parse::<SocketAddr>() else { return Err(format!("{ADDRESS_VAR} is not {EXPECTED}")) };
    let loopback = match address {
        SocketAddr::V4(v4) => v4.ip().is_loopback(),
        SocketAddr::V6(v6) => v6.ip().is_loopback() && v6.flowinfo() == 0,
    };
    if !loopback {
        let mapped = matches!(address.ip(), IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some());
        let hint = if mapped { " (an IPv4-mapped address: write the IPv4 address itself)" } else { "" };
        return Err(format!("{ADDRESS_VAR} is not a loopback address{hint}: {EXPECTED} expected"));
    }
    if address.port() == 0 {
        return Err(format!("{ADDRESS_VAR} has port 0, which is no port to dial: {EXPECTED} expected"));
    }
    // (one spelling an endpoint: `[::1%0]` and a port written `05000` name the same one as `[::1]` and `5000`)
    let plain = match address {
        SocketAddr::V6(v6) => SocketAddr::from((*v6.ip(), v6.port())),
        v4 => v4,
    };
    if plain.to_string() != text {
        return Err(format!("{ADDRESS_VAR} is not written plainly (no scope, no leading zeros): write {plain}"));
    }
    Ok(plain)
}

/// `Context.HostCall`'s call: `request` sent to this process's host, its reply read. `deadline` is the run's wall-clock deadline,
/// when it has one (watchdog.rs): the call ends there, whatever it is doing.
pub(crate) fn call(request: &[u8], deadline: Option<Instant>) -> Called {
    match HOST.get().and_then(Option::as_ref) {
        Some(link) => link.call(request, deadline),
        None => Called { result: Err(Failure::new(format!("no host ({ADDRESS_VAR} and {TOKEN_VAR} are not set)"))), blocked: Duration::ZERO },
    }
}

/// `bytes` with the unit a person reads them in
fn sized(bytes: u64) -> String {
    if bytes >= 1 << 20 { format!("{bytes} bytes ({:.1} MiB)", bytes as f64 / (1u64 << 20) as f64) } else { format!("{bytes} bytes") }
}

/// The wait ended at the run's wall-clock cap
fn capped() -> Failure {
    Failure { message: "the run reached its wall-clock cap (--max-wall-seconds) while it waited for the host".into(), capped: true }
}

/// The time left before `deadline` (none: it has come)
fn left(deadline: Instant) -> Option<Duration> {
    deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())
}

/// A socket's wait ended at its timeout (Windows says so with `TimedOut`, other systems with `WouldBlock`)
fn timed_out(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock)
}

/// Why a dial gave no connection: it was not tried (the deadline came first), or it was and failed
enum Dialled {
    NotTried(Failure),
    Failed(Failure),
}

/// How an exchange ended for the session: the connection kept (nothing was sent, or the exchange is whole), or lost
enum Ended {
    Kept(Connection),
    /// No connection was made, and nothing that would end the session happened (the deadline came before the dial)
    Untouched,
    Lost,
}

impl Link {
    pub(crate) fn new(address: SocketAddr, token: Vec<u8>) -> Link {
        Link { address, token, session: Mutex::new(Session::default()), turn: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// One call: its turn (calls on other threads take turns), the connection dialled when there is none (the token first), the
    /// request's frame sent, the reply's frame read; all of it no later than `deadline`, checked again before each wait, read and
    /// write and before the reply is given. What it refused before it sent a byte leaves the connection as it was; a failure of the
    /// connection ends the session ([`Session::lost`]).
    pub(crate) fn call(&self, request: &[u8], deadline: Option<Instant>) -> Called {
        let mut blocked = Duration::ZERO;
        let result = self.take_turn(request, deadline, &mut blocked);
        Called { result, blocked }
    }

    fn take_turn(&self, request: &[u8], deadline: Option<Instant>, blocked: &mut Duration) -> Result<Vec<u8>, Failure> {
        if request.len() > MAX_FRAME {
            return Err(Failure::new(format!("the request is {}, over the limit of {}; nothing was sent", sized(request.len() as u64), sized(MAX_FRAME as u64))));
        }
        let mut session = self.lock();
        while session.busy {
            let began = Instant::now();
            session = match deadline {
                None => self.turn.wait(session).unwrap_or_else(|poison| poison.into_inner()),
                Some(deadline) => {
                    let Some(left) = left(deadline) else { return Err(capped()) };
                    self.turn.wait_timeout(session, left).unwrap_or_else(|poison| poison.into_inner()).0
                }
            };
            *blocked += began.elapsed();
        }
        if let Some(lost) = &session.lost {
            return Err(Failure::new(format!("the connection to the host is gone ({lost}); r-engine does not dial again in this run: a new run starts a new session")));
        }
        if deadline.is_some_and(|deadline| left(deadline).is_none()) {
            return Err(capped());
        }
        session.busy = true;
        let connection = session.connection.take();
        drop(session);
        let (ended, result) = self.exchange(connection, request, deadline, blocked);
        let mut session = self.lock();
        session.busy = false;
        match ended {
            Ended::Kept(connection) => session.connection = Some(connection),
            Ended::Untouched => {}
            Ended::Lost => session.lost = Some(result.as_ref().err().map_or_else(|| "lost".into(), |failure| failure.message.clone())),
        }
        drop(session);
        // (every waiter looks again: the next takes its turn, and one that finds the session gone, or its deadline come, leaves)
        self.turn.notify_all();
        // (an exchange that ended past the deadline ends there too: the run stops at its cap)
        match result {
            Ok(_) if deadline.is_some_and(|deadline| left(deadline).is_none()) => Err(capped()),
            result => result,
        }
    }

    fn exchange(&self, connection: Option<Connection>, request: &[u8], deadline: Option<Instant>, blocked: &mut Duration) -> (Ended, Result<Vec<u8>, Failure>) {
        let mut connection = match connection {
            Some(connection) => connection,
            None => match self.dial(deadline, blocked) {
                Ok(connection) => connection,
                Err(Dialled::NotTried(failure)) => return (Ended::Untouched, Err(failure)),
                // (a connection was attempted: whatever answered, or did not, the session is done with it)
                Err(Dialled::Failed(failure)) => return (Ended::Lost, Err(failure)),
            },
        };
        let mut io = Io { connection: &mut connection, deadline, blocked, sent: 0 };
        let result = io.exchange(&self.token, request);
        let sent = io.sent;
        match result {
            Ok(reply) => (Ended::Kept(connection), Ok(reply)),
            // (the deadline came before a byte went out: the connection is as it was)
            Err(failure) if failure.capped && sent == 0 => (Ended::Kept(connection), Err(failure)),
            Err(failure) => (Ended::Lost, Err(failure)),
        }
    }

    /// A new connection to the host, no later than `deadline`. A deadline that came before it is [`Dialled::NotTried`]; a failed
    /// attempt, the deadline's included, is [`Dialled::Failed`] (the cap's message when the deadline ended it)
    fn dial(&self, deadline: Option<Instant>, blocked: &mut Duration) -> Result<Connection, Dialled> {
        let wait = match deadline {
            Some(deadline) => left(deadline).ok_or_else(|| Dialled::NotTried(capped()))?.min(CONNECT_TIMEOUT),
            None => CONNECT_TIMEOUT,
        };
        let began = Instant::now();
        let stream = TcpStream::connect_timeout(&self.address, wait);
        *blocked += began.elapsed();
        let stream = stream.map_err(|error| {
            if deadline.is_some_and(|deadline| left(deadline).is_none()) {
                return Dialled::Failed(capped());
            }
            Dialled::Failed(Failure::new(format!("cannot connect to the host at {} ({ADDRESS_VAR}): {error}", self.address)))
        })?;
        self.connected(stream)
    }

    /// The dial's connection, unless it reached r-engine itself: when nothing listens on the port, the system can give the dial that
    /// same port as its own, and TCP joins the two ends (a simultaneous open). r-engine would send itself the token and read it back
    /// as the reply; it is refused as a refused dial is, before anything is sent
    fn connected(&self, stream: TcpStream) -> Result<Connection, Dialled> {
        if let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr())
            && local == peer
        {
            return Err(Dialled::Failed(Failure::new(format!("cannot connect to the host at {} ({ADDRESS_VAR}): nothing listens there (the dial reached r-engine itself)", self.address))));
        }
        // (a request and its reply are one exchange each: nothing to gain from waiting to fill a segment)
        let _ = stream.set_nodelay(true);
        Ok(Connection { stream, greeted: false, timed: false })
    }
}

/// One exchange's reads and writes on a connection: each no later than the deadline (the time left set as its timeout just
/// before it; one that timed out within [`TIMER_SLACK`] of the deadline ends at it, with the cap), the time blocked in them
/// counted, the bytes sent counted
struct Io<'a> {
    connection: &'a mut Connection,
    deadline: Option<Instant>,
    blocked: &'a mut Duration,
    sent: usize,
}

impl Io<'_> {
    fn exchange(&mut self, token: &[u8], request: &[u8]) -> Result<Vec<u8>, Failure> {
        // (what goes before the request's bytes: the token's frame on a new connection, then the request's length; a short
        // request goes in the same write; a long one on a greeted connection goes after its length, which is on the stack)
        let length = (request.len() as u32).to_le_bytes();
        self.clear_timeouts()?;
        if self.connection.greeted && request.len() > ONE_WRITE {
            self.write_all(&length)?;
            self.write_all(request)?;
        } else {
            let short = request.len() <= ONE_WRITE;
            let mut head = Vec::with_capacity(if self.connection.greeted { 0 } else { 4 + token.len() } + 4 + if short { request.len() } else { 0 });
            if !self.connection.greeted {
                head.extend_from_slice(&(token.len() as u32).to_le_bytes());
                head.extend_from_slice(token);
            }
            head.extend_from_slice(&length);
            if short {
                head.extend_from_slice(request);
            }
            self.write_all(&head)?;
            self.connection.greeted = true;
            if !short {
                self.write_all(request)?;
            }
        }
        let mut length = [0u8; 4];
        let mut got = 0;
        while got < length.len() {
            match self.read(&mut length[got..])? {
                0 if got == 0 => return Err(Failure::new("the host closed the connection before it replied".into())),
                0 => return Err(Failure::new(format!("the host closed the connection after {got} of the 4 bytes of the reply's length"))),
                read => got += read,
            }
        }
        let length = u32::from_le_bytes(length) as usize;
        if length > MAX_FRAME {
            return Err(Failure::new(format!("the host's reply is {}, over the limit of {}; none of it was read", sized(length as u64), sized(MAX_FRAME as u64))));
        }
        // (as it comes: a host that says more than it sends costs only what it sent)
        let mut reply = Vec::with_capacity(length.min(FIRST_RESERVE));
        let mut chunk = [0u8; 16 << 10];
        while reply.len() < length {
            let want = (length - reply.len()).min(chunk.len());
            match self.read(&mut chunk[..want])? {
                0 => return Err(Failure::new(format!("the host closed the connection after {} of the reply's {}", reply.len(), sized(length as u64)))),
                read => reply.extend_from_slice(&chunk[..read]),
            }
        }
        Ok(reply)
    }

    /// With no deadline, a timeout an earlier call set is cleared (once); with one, each read and write sets its own
    fn clear_timeouts(&mut self) -> Result<(), Failure> {
        if self.deadline.is_none() && self.connection.timed {
            let stream = &self.connection.stream;
            stream.set_read_timeout(None).and_then(|()| stream.set_write_timeout(None)).map_err(|error| self.failure(error, "set its timeouts"))?;
            self.connection.timed = false;
        }
        Ok(())
    }

    /// The time left as the next read's or write's timeout (none without a deadline), or the cap's failure once it has come
    fn arm(&mut self, read: bool) -> Result<(), Failure> {
        let Some(deadline) = self.deadline else { return Ok(()) };
        let left = left(deadline).ok_or_else(capped)?;
        let stream = &self.connection.stream;
        let set = if read { stream.set_read_timeout(Some(left)) } else { stream.set_write_timeout(Some(left)) };
        set.map_err(|error| self.failure(error, "set its timeouts"))?;
        self.connection.timed = true;
        Ok(())
    }

    fn write_all(&mut self, mut bytes: &[u8]) -> Result<(), Failure> {
        while !bytes.is_empty() {
            self.arm(false)?;
            let began = Instant::now();
            let written = self.connection.stream.write(bytes);
            *self.blocked += began.elapsed();
            match written {
                Ok(0) => return Err(Failure::new("the connection to the host broke while r-engine sent the request: it took no more bytes".into())),
                Ok(count) => {
                    self.sent += count;
                    bytes = &bytes[count..];
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                // (a write is never made again after a timeout, which leaves what it sent unknown: one that timed out further
                // from the deadline than the timer's slack is a broken connection)
                Err(error) if timed_out(&error) && self.near_deadline() => return Err(self.at_the_cap()),
                Err(error) => return Err(self.failure(error, "sent the request")),
            }
        }
        Ok(())
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Failure> {
        loop {
            self.arm(true)?;
            let began = Instant::now();
            let read = self.connection.stream.read(buffer);
            *self.blocked += began.elapsed();
            match read {
                Ok(count) => return Ok(count),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if matches!(error.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted) && !self.past_deadline() => {
                    return Err(Failure::new(format!("the host closed the connection ({error})")));
                }
                // (the time left was the read's timeout, and the platform's timer can end that wait before the run's clock
                // reaches the deadline: within its slack the deadline has come; a wait that ended earlier waits again for the
                // time still left)
                Err(error) if timed_out(&error) && self.deadline.is_some() => {
                    if self.near_deadline() {
                        return Err(self.at_the_cap());
                    }
                }
                Err(error) => return Err(self.failure(error, "read the reply")),
            }
        }
    }

    fn past_deadline(&self) -> bool {
        self.deadline.is_some_and(|deadline| left(deadline).is_none())
    }

    /// The deadline has come, or is no further than [`TIMER_SLACK`] away
    fn near_deadline(&self) -> bool {
        self.deadline.is_some_and(|deadline| left(deadline).is_none_or(|left| left <= TIMER_SLACK))
    }

    /// The cap's failure, once the run's clock has reached the deadline: what is left of it is slept out (time blocked, as the
    /// socket's wait was), so the call ends no earlier than the deadline and the run stops at its cap
    fn at_the_cap(&mut self) -> Failure {
        if let Some(deadline) = self.deadline {
            let began = Instant::now();
            while let Some(left) = left(deadline) {
                std::thread::sleep(left);
            }
            *self.blocked += began.elapsed();
        }
        capped()
    }

    /// A socket error, as the deadline says it is: the cap's once it has come (a write's timeout further before it than
    /// [`TIMER_SLACK`] is a broken connection)
    fn failure(&self, error: std::io::Error, while_it: &str) -> Failure {
        if self.past_deadline() {
            return capped();
        }
        Failure::new(format!("the connection to the host broke while r-engine {while_it}: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread::JoinHandle,
    };

    /// A test host on an ephemeral port of 127.0.0.1: `serve` gets each connection it accepts on a thread of its own; dropping it
    /// stops the accepting and joins every thread (a connection's reads and writes give up after 30 s, so none can hold the join)
    struct TestHost {
        address: SocketAddr,
        stop: Arc<AtomicBool>,
        accepting: Option<JoinHandle<()>>,
        serving: Arc<Mutex<Vec<JoinHandle<()>>>>,
        connections: Arc<AtomicUsize>,
    }

    impl TestHost {
        fn start(serve: impl Fn(TcpStream) + Send + Sync + 'static) -> TestHost {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            // (the accepting thread looks for connections every millisecond rather than blocking in accept: a stop needs no
            // connection of its own to wake it, which a machine out of ephemeral ports cannot make)
            listener.set_nonblocking(true).unwrap();
            let (stop, serving, connections) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
            let serve = Arc::new(serve);
            let (stopped, threads, counted) = (stop.clone(), serving.clone(), connections.clone());
            let accepting = std::thread::spawn(move || {
                loop {
                    // (read before the look: a stop seen here comes after every connection made before it, so the look finds them)
                    let stopping = stopped.load(Ordering::SeqCst);
                    let stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == ErrorKind::WouldBlock && !stopping => {
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(_) => return,
                    };
                    counted.fetch_add(1, Ordering::SeqCst);
                    // (one the thread takes only after the stop is counted, not served: a busy machine can hold the thread back
                    // past a whole call)
                    if stopping {
                        continue;
                    }
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
                    stream.set_write_timeout(Some(Duration::from_secs(30))).unwrap();
                    let serve = serve.clone();
                    threads.lock().unwrap().push(std::thread::spawn(move || serve(stream)));
                }
            });
            TestHost { address, stop, accepting: Some(accepting), serving, connections }
        }

        /// How many connections were made to it, counted once it has stopped: each one made before this call, however late the
        /// accepting thread took it
        fn connections(mut self) -> usize {
            self.stop();
            self.connections.load(Ordering::SeqCst)
        }

        fn stop(&mut self) {
            let Some(accepting) = self.accepting.take() else { return };
            self.stop.store(true, Ordering::SeqCst);
            let _ = accepting.join();
            for thread in std::mem::take(&mut *self.serving.lock().unwrap()) {
                let _ = thread.join();
            }
        }
    }

    impl Drop for TestHost {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// A frame of at most `limit` bytes, the length read as the wire has it (4 bytes, little-endian) and checked before anything is
    /// allocated for it
    fn read_frame(stream: &mut TcpStream, limit: usize) -> Option<Vec<u8>> {
        let mut length = [0u8; 4];
        stream.read_exact(&mut length).ok()?;
        let length = u32::from_le_bytes(length) as usize;
        if length > limit {
            return None;
        }
        let mut bytes = vec![0u8; length];
        stream.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    fn write_frame(stream: &mut TcpStream, bytes: &[u8]) {
        let _ = stream.write_all(&(bytes.len() as u32).to_le_bytes());
        let _ = stream.write_all(bytes);
    }

    /// A host that checks the token, then answers each request with its bytes reversed
    fn echo(token: &'static [u8]) -> impl Fn(TcpStream) + Send + Sync + 'static {
        move |mut stream| {
            if read_frame(&mut stream, token.len()).as_deref() != Some(token) {
                return;
            }
            while let Some(mut request) = read_frame(&mut stream, MAX_FRAME) {
                request.reverse();
                write_frame(&mut stream, &request);
            }
        }
    }

    /// A host that takes the token and a request, then sends `answer` as it is and holds the connection until r-engine closes it
    fn answering(answer: &'static [u8]) -> impl Fn(TcpStream) + Send + Sync + 'static {
        move |mut stream| {
            let _ = read_frame(&mut stream, 64);
            let _ = read_frame(&mut stream, 1 << 20);
            let _ = stream.write_all(answer);
            let _ = stream.read(&mut [0u8; 1]);
        }
    }

    fn link(host: &TestHost) -> Link {
        Link::new(host.address, b"tok".to_vec())
    }

    /// A port of 127.0.0.1 that refuses dials, held until this is dropped. Windows retries a refused loopback dial for ~2 s, and a
    /// port merely freed was given to the host of a test running beside the one dialling it in that time: the dial reached that
    /// host and both tests failed (4 of 1,600 stressed runs, 2026-12-03). There a connected socket keeps the port (bound, not
    /// listening), so no other socket of the process is given it; its fields drop in order, the accepted end first, so the port
    /// keeps no TIME_WAIT. Elsewhere a refused dial fails at once, and the port is freed (a closing socket that holds it there
    /// would refuse the test's own listener the port afterwards).
    struct Refusing {
        address: SocketAddr,
        _hold: Option<(TcpStream, TcpStream, TcpListener)>,
    }

    fn refusing() -> Refusing {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        if !cfg!(windows) {
            return Refusing { address: listener.local_addr().unwrap(), _hold: None };
        }
        let dialled = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        Refusing { address: dialled.local_addr().unwrap(), _hold: Some((accepted, dialled, listener)) }
    }

    #[test]
    fn only_a_numeric_loopback_address_with_a_port_written_plainly_is_taken() {
        for good in ["127.0.0.1:5000", "127.1.2.3:1", "[::1]:65535"] {
            assert_eq!(parse_address(good).map(|address| address.to_string()).as_deref(), Ok(good));
        }
        for (bad, says) in [
            ("localhost:5000", "is not a numeric loopback address"),
            ("example.com:80", "is not a numeric loopback address"),
            ("127.0.0.1", "is not a numeric loopback address"),
            ("127.0.0.1:", "is not a numeric loopback address"),
            (" 127.0.0.1:5000", "is not a numeric loopback address"),
            ("127.000.000.001:5000", "is not a numeric loopback address"),
            ("0.0.0.0:5000", "is not a loopback address"),
            ("10.0.0.1:5000", "is not a loopback address"),
            ("[::]:5000", "is not a loopback address"),
            ("[::ffff:127.0.0.1]:5000", "an IPv4-mapped address: write the IPv4 address itself"),
            ("127.0.0.1:0", "has port 0"),
            ("127.0.0.1:05000", "is not written plainly (no scope, no leading zeros): write 127.0.0.1:5000"),
            ("[::1%0]:5000", "write [::1]:5000"),
        ] {
            let error = parse_address(bad).unwrap_err();
            assert!(error.starts_with("R_ENGINE_HOST_CALL ") && error.contains(says), "{bad}: {error}");
        }
        // (a scope other than 0: refused, however the parser reads it)
        assert!(parse_address("[::1%3]:5000").is_err());
        // (the value is never quoted: a token set in the address by mistake is not printed)
        for value in ["s3cr3t-token-value", "127.0.0.1:s3cr3t-token-value", "s3cr3t-token-value:5000"] {
            let error = parse_address(value).unwrap_err();
            assert!(!error.contains("s3cr3t"), "{error}");
        }
    }

    #[test]
    fn both_variables_or_neither() {
        let os = |text: &str| Some(OsString::from(text));
        assert_eq!(setting(None, None), Ok(None));
        assert_eq!(setting(os(""), os("")), Ok(None), "an empty variable is unset");
        assert!(setting(os("127.0.0.1:5000"), None).unwrap_err().contains("R_ENGINE_HOST_CALL is set without R_ENGINE_HOST_TOKEN"));
        assert!(setting(None, os("secret")).unwrap_err().contains("R_ENGINE_HOST_TOKEN is set without R_ENGINE_HOST_CALL"));
        let (address, token) = setting(os("127.0.0.1:5000"), os("secret")).unwrap().unwrap();
        assert_eq!((address.to_string().as_str(), token.as_slice()), ("127.0.0.1:5000", &b"secret"[..]));
        let error = setting(os("secret-value"), os("secret-value")).unwrap_err();
        assert!(!error.contains("secret-value"), "{error}");
    }

    /// The bytes on the wire, read and written by a host that uses no codec of this module's: the token's frame first (its length
    /// 4 bytes, little-endian), then each request's frame, and each reply's frame back; lengths over 255 show the byte order
    #[test]
    fn the_wire_is_little_endian_lengths_the_token_first_and_one_frame_each_way() {
        let host = TestHost::start(|mut stream| {
            let expect = |stream: &mut TcpStream, bytes: &[u8]| {
                let mut got = vec![0u8; bytes.len()];
                stream.read_exact(&mut got).unwrap();
                assert_eq!(got, bytes);
            };
            expect(&mut stream, &[3, 0, 0, 0, b't', b'o', b'k']);
            expect(&mut stream, &[5, 0, 0, 0, b'h', b'e', b'l', b'l', b'o']);
            stream.write_all(&[2, 0, 0, 0, b'o', b'k']).unwrap();
            // (a request of 260 bytes: 0x104; a reply of 258)
            expect(&mut stream, &[[4, 1, 0, 0].as_slice(), &[b'x'; 260]].concat());
            stream.write_all(&[[2, 1, 0, 0].as_slice(), &[b'y'; 258]].concat()).unwrap();
            // (a request of 5,000 bytes, past one write: 0x1388)
            expect(&mut stream, &[[0x88, 0x13, 0, 0].as_slice(), &[b'z'; 5000]].concat());
            stream.write_all(&[0, 0, 0, 0]).unwrap();
            let _ = stream.read(&mut [0u8; 1]);
        });
        let link = link(&host);
        assert_eq!(link.call(b"hello", None).result.unwrap(), b"ok");
        assert_eq!(link.call(&[b'x'; 260], None).result.unwrap(), [b'y'; 258]);
        assert_eq!(link.call(&[b'z'; 5000], None).result.unwrap(), b"");
        drop(link);
        assert_eq!(host.connections(), 1);
    }

    /// The token comes first, once a connection; each request is a frame and its reply's bytes come back, binary ones too
    #[test]
    fn a_call_sends_the_token_once_then_one_frame_and_reads_one_back() {
        let host = TestHost::start(echo(b"tok"));
        let link = link(&host);
        assert_eq!(link.call(b"hello", None).result.unwrap(), b"olleh");
        assert_eq!(link.call(b"", None).result.unwrap(), b"");
        assert_eq!(link.call(&[0, 255, 10, 0], None).result.unwrap(), [0, 10, 255, 0]);
        let big = vec![7u8; 3 << 20];
        assert_eq!(link.call(&big, None).result.unwrap(), big);
        // (the host closes a connection whose first frame is not its token: the call raises)
        let stranger = Link::new(host.address, b"not-it".to_vec());
        assert!(stranger.call(b"x", None).result.unwrap_err().message.starts_with("the host closed the connection"));
        drop((link, stranger));
        assert_eq!(host.connections(), 2);
    }

    /// A refused dial ends the session: a later call raises that it is gone and dials nothing, even with a listener on the port
    /// now (nothing proves it is the host)
    #[test]
    fn a_refused_connection_raises_and_nothing_dials_again() {
        let refusing = refusing();
        let address = refusing.address;
        let link = Link::new(address, b"tok".to_vec());
        let failure = link.call(b"x", None).result.unwrap_err();
        assert!(failure.message.starts_with(&format!("cannot connect to the host at {address} (R_ENGINE_HOST_CALL): ")), "{}", failure.message);
        assert!(!failure.capped);
        drop(refusing);
        let listener = TcpListener::bind(address).unwrap();
        listener.set_nonblocking(true).unwrap();
        let again = link.call(b"x", None).result.unwrap_err();
        assert!(again.message.starts_with("the connection to the host is gone (cannot connect to the host at "), "{}", again.message);
        assert!(again.message.ends_with("r-engine does not dial again in this run: a new run starts a new session"), "{}", again.message);
        assert_eq!(listener.accept().map(|_| ()).unwrap_err().kind(), ErrorKind::WouldBlock, "no second dial");
    }

    /// A dial the deadline ended (Windows retries a refused loopback connection for about 2 s, so a 300 ms deadline ends it; a
    /// system that refuses at once fails it before the deadline) ends the session as any failed dial does: the next call raises
    /// that it is gone and dials nothing, though the port has a listener now. Only a deadline that came before the dial leaves the
    /// session as it was ([`a_silent_host_holds_the_call_until_the_runs_deadline`]).
    #[test]
    fn a_dial_that_failed_at_its_deadline_ends_the_session() {
        let refusing = refusing();
        let address = refusing.address;
        let link = Link::new(address, b"tok".to_vec());
        let first = link.call(b"x", Some(Instant::now() + Duration::from_millis(300))).result.unwrap_err();
        assert!(first.capped || first.message.starts_with("cannot connect"), "{}", first.message);
        drop(refusing);
        let listener = TcpListener::bind(address).unwrap();
        listener.set_nonblocking(true).unwrap();
        let started = Instant::now();
        let again = link.call(b"y", Some(Instant::now() + Duration::from_secs(5))).result.unwrap_err();
        assert!(again.message.starts_with("the connection to the host is gone ("), "{}", again.message);
        assert!(started.elapsed() < Duration::from_millis(500), "at once: {:?}", started.elapsed());
        assert_eq!(listener.accept().map(|_| ()).unwrap_err().kind(), ErrorKind::WouldBlock, "no second dial");
    }

    /// A dial that reached r-engine itself is no host: when nothing listens on the port, the system can give the dial that same port as
    /// its own and TCP joins the two ends, so r-engine would read its own token back as the reply. It is refused as a refused dial is,
    /// before anything is sent. Made here on purpose, with a socket bound to the port it then dials (std has no call for that)
    #[cfg(windows)]
    #[test]
    fn a_dial_that_reached_r_engine_itself_is_refused() {
        use std::os::windows::io::FromRawSocket;
        /// Winsock's `sockaddr_in`
        #[allow(dead_code)]
        #[repr(C)]
        struct SockaddrIn {
            family: u16,
            port: u16,
            address: [u8; 4],
            zero: [u8; 8],
        }
        #[link(name = "ws2_32")]
        unsafe extern "system" {
            fn WSASocketW(family: i32, kind: i32, protocol: i32, info: *const std::ffi::c_void, group: u32, flags: u32) -> usize;
            fn bind(socket: usize, address: *const SockaddrIn, length: i32) -> i32;
            fn connect(socket: usize, address: *const SockaddrIn, length: i32) -> i32;
        }
        // (std starts Winsock with its first socket: the host's)
        let host = TestHost::start(echo(b"tok"));
        let at = |port: u16| SockaddrIn { family: 2, port: port.to_be(), address: [127, 0, 0, 1], zero: [0; 8] };
        let length = size_of::<SockaddrIn>() as i32;
        // (AF_INET, SOCK_STREAM, IPPROTO_TCP; WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT, as std makes its sockets)
        // SAFETY: plain Winsock calls on a socket this test owns, with a sockaddr_in that outlives each call
        let raw = unsafe { WSASocketW(2, 1, 6, std::ptr::null(), 0, 0x01 | 0x80) };
        assert_ne!(raw, usize::MAX, "a socket");
        // SAFETY: the socket was just made, and nothing else owns it (closed when this drops)
        let itself = unsafe { TcpStream::from_raw_socket(raw as u64) };
        assert_eq!(unsafe { bind(raw, &at(0), length) }, 0, "bound to a port the system picks");
        let port = itself.local_addr().unwrap().port();
        assert_eq!(unsafe { connect(raw, &at(port), length) }, 0, "dialled its own port");
        assert_eq!(itself.peer_addr().unwrap(), itself.local_addr().unwrap(), "joined to itself");
        let link = Link::new(itself.peer_addr().unwrap(), b"tok".to_vec());
        let Err(Dialled::Failed(failure)) = link.connected(itself) else { panic!("a connection to r-engine itself was taken for the host") };
        assert_eq!(failure, Failure::new(format!("cannot connect to the host at 127.0.0.1:{port} (R_ENGINE_HOST_CALL): nothing listens there (the dial reached r-engine itself)")));
        assert!(self::link(&host).connected(TcpStream::connect(host.address).unwrap()).is_ok(), "a connection to the host is taken");
    }

    /// A host that closes the connection before its reply, in the middle of its length or of its bytes: each raises, named, and
    /// ends the session (a later call is refused without a dial)
    #[test]
    fn a_connection_closed_before_or_in_a_reply_raises_and_ends_the_session() {
        for (answer, says) in [
            (&b""[..], "the host closed the connection before it replied"),
            (&[0, 0][..], "the host closed the connection after 2 of the 4 bytes of the reply's length"),
            (&[10, 0, 0, 0, 1, 2, 3][..], "the host closed the connection after 3 of the reply's 10 bytes"),
        ] {
            let host = TestHost::start(move |mut stream| {
                let _ = read_frame(&mut stream, 64);
                let _ = read_frame(&mut stream, 64);
                let _ = stream.write_all(answer);
            });
            let link = link(&host);
            assert_eq!(link.call(b"req", None).result.unwrap_err().message, says);
            let gone = link.call(b"req", None).result.unwrap_err().message;
            assert_eq!(gone, format!("the connection to the host is gone ({says}); r-engine does not dial again in this run: a new run starts a new session"));
            drop(link);
            assert_eq!(host.connections(), 1);
        }
    }

    /// A reply whose length is over the limit raises at once, before any of it is read (the host sends its length alone and holds
    /// the connection open: a call that waited for the bytes would never return), and ends the session
    #[test]
    fn a_reply_over_the_limit_raises_before_it_is_read() {
        let host = TestHost::start(answering(&[1, 0, 0, 4]));
        let link = link(&host);
        let started = Instant::now();
        let failure = link.call(b"req", None).result.unwrap_err();
        assert_eq!(failure.message, "the host's reply is 67108865 bytes (64.0 MiB), over the limit of 67108864 bytes (64.0 MiB); none of it was read");
        assert!(started.elapsed() < Duration::from_secs(5));
        let session = link.lock();
        assert!(session.connection.is_none() && session.lost.is_some());
        drop(session);
        drop(link);
        let host = TestHost::start(echo(b"tok"));
        let at_limit = vec![1u8; MAX_FRAME];
        let link = self::link(&host);
        assert_eq!(link.call(&at_limit, None).result.unwrap().len(), MAX_FRAME, "a frame of the limit goes both ways");
    }

    /// A request over the limit raises before anything is sent: no connection is made for it, and one made already stays
    #[test]
    fn a_request_over_the_limit_raises_and_sends_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let link = Link::new(listener.local_addr().unwrap(), b"tok".to_vec());
        let failure = link.call(&vec![0u8; MAX_FRAME + 1], None).result.unwrap_err();
        assert_eq!(failure.message, "the request is 67108865 bytes (64.0 MiB), over the limit of 67108864 bytes (64.0 MiB); nothing was sent");
        assert_eq!(listener.accept().map(|_| ()).unwrap_err().kind(), ErrorKind::WouldBlock, "no connection");
        let host = TestHost::start(echo(b"tok"));
        let link = self::link(&host);
        assert_eq!(link.call(b"ab", None).result.unwrap(), b"ba");
        assert!(link.call(&vec![0u8; MAX_FRAME + 1], None).result.is_err());
        assert_eq!(link.call(b"cd", None).result.unwrap(), b"dc", "the connection is as it was");
        drop(link);
        assert_eq!(host.connections(), 1);
    }

    /// A host that takes the request and never answers: the call waits until the run's deadline, then raises as the cap's and
    /// ends the session. The call returns no earlier than the deadline on the run's own clock. A try in which the host never read
    /// the request (a busy machine held r-engine's thread or the host's past the deadline: r-engine sends nothing once it has come) cut no
    /// exchange, and another is made with a deadline four times as far, up to three
    #[test]
    fn a_silent_host_holds_the_call_until_the_runs_deadline() {
        let (mut cut, mut wait) = (false, Duration::from_millis(300));
        for _ in 0..3 {
            // (a host that takes the token and the request, notes that it read the request, and holds the connection until r-engine
            // closes it)
            let had = Arc::new(AtomicBool::new(false));
            let host = TestHost::start({
                let had = had.clone();
                move |mut stream| {
                    let _ = read_frame(&mut stream, 64);
                    if read_frame(&mut stream, 64).is_some() {
                        had.store(true, Ordering::SeqCst);
                    }
                    let _ = stream.read(&mut [0u8; 1]);
                }
            });
            let link = link(&host);
            let started = Instant::now();
            let deadline = started + wait;
            let failure = link.call(b"req", Some(deadline)).result.unwrap_err();
            let ended = Instant::now();
            assert!(failure.capped, "{}", failure.message);
            assert!(ended >= deadline && ended < deadline + Duration::from_secs(10), "{:?} for a deadline of {wait:?}", ended - started);
            let lost = link.lock().lost.is_some();
            // (a deadline gone already: no dial)
            let fresh = self::link(&host);
            assert!(fresh.call(b"req", Some(Instant::now() - Duration::from_millis(1))).result.unwrap_err().capped);
            let session = fresh.lock();
            assert!(session.connection.is_none() && session.lost.is_none(), "nothing happened to the session");
            drop(session);
            drop((link, fresh));
            assert_eq!(host.connections(), 1);
            // (the host read the request: r-engine sent it before the deadline, which cut the exchange)
            if had.load(Ordering::SeqCst) {
                assert!(lost, "the exchange was cut: the session ends");
                cut = true;
                break;
            }
            wait *= 4;
        }
        assert!(cut, "in none of 3 tries, the last with a deadline of {:?}, did the host read the request", wait / 4);
    }

    /// A wait that ended before the deadline, however it ended (a socket the system answers at once stands in for a timer that
    /// ends the wait early): a read further from the deadline than the timer's slack waits again for the time left, and one
    /// within it ends at the deadline with the cap, never before it and never as a broken connection. A write is never made
    /// again: within the slack it ends at the deadline with the cap, and further from it the connection is broken
    #[test]
    fn a_wait_that_ended_before_the_deadline_ends_at_it() {
        fn ended(connection: &mut Connection, wait: Duration, write: bool) -> (Failure, bool) {
            let (mut blocked, deadline) = (Duration::ZERO, Instant::now() + wait);
            let mut io = Io { connection, deadline: Some(deadline), blocked: &mut blocked, sent: 0 };
            let failure = if write {
                // (until the connection takes no more: the host reads nothing)
                let chunk = vec![0u8; 64 << 10];
                (0..4096).find_map(|_| io.write_all(&chunk).err()).expect("a write that waits")
            } else {
                io.read(&mut [0u8; 4]).unwrap_err()
            };
            (failure, Instant::now() >= deadline)
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_host, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        let mut connection = Connection { stream, greeted: true, timed: false };
        for wait in [Duration::from_millis(30), Duration::from_millis(5)] {
            let (failure, at_deadline) = ended(&mut connection, wait, false);
            assert!(failure.capped && at_deadline, "a read {wait:?} from the deadline: {} (at it: {at_deadline})", failure.message);
        }
        let (failure, at_deadline) = ended(&mut connection, Duration::from_millis(5), true);
        assert!(failure.capped && at_deadline, "a write 5 ms from the deadline: {} (at it: {at_deadline})", failure.message);
        let (failure, at_deadline) = ended(&mut connection, Duration::from_secs(5), true);
        assert!(!failure.capped && !at_deadline && failure.message.starts_with("the connection to the host broke while r-engine sent the request: "), "{}", failure.message);
    }

    /// A host that never answers and a short deadline, many times over, each read on a fresh connection that has just sent its
    /// request (where Windows ends a wait armed with the time left a few reads in a hundred before the deadline, by up to half a
    /// millisecond): every read ends with the cap, no earlier than the deadline, and never as a broken connection. Sixteen
    /// threads at once, ten reads each, at deadlines a whole number of milliseconds away (no fraction for the timeout to round
    /// up). The host's end closes with the request unread, so the connection is reset and neither end is held in TIME_WAIT (many
    /// copies of the test at once would run the machine out of ports)
    #[test]
    fn a_silent_host_on_fresh_connections_ends_each_read_at_the_cap() {
        let threads: Vec<_> = (0..16u64)
            .map(|thread| {
                std::thread::spawn(move || {
                    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                    let mut wrong = Vec::new();
                    for read in 0..10 {
                        // (many copies of the tests at once can leave the system without the buffers for a dial for a moment,
                        // os error 10055: it is made again)
                        let dial = || TcpStream::connect(listener.local_addr().unwrap()).inspect_err(|_| std::thread::sleep(Duration::from_millis(20)));
                        let mut stream = (0..50).find_map(|_| dial().ok()).expect("a dial in 50 tries");
                        let (host, _) = listener.accept().unwrap();
                        stream.write_all(&[3, 0, 0, 0, b'r', b'e', b'q']).unwrap();
                        let mut connection = Connection { stream, greeted: true, timed: false };
                        let wait = Duration::from_millis(20 + (thread * 10 + read) % 11);
                        let (mut blocked, deadline) = (Duration::ZERO, Instant::now() + wait);
                        let mut io = Io { connection: &mut connection, deadline: Some(deadline), blocked: &mut blocked, sent: 0 };
                        let failure = io.read(&mut [0u8; 4]).unwrap_err();
                        let ended = Instant::now();
                        if !failure.capped || ended < deadline {
                            wrong.push(format!("{:?} before a deadline {wait:?} away: {}", deadline.saturating_duration_since(ended), failure.message));
                        }
                        drop((host, connection));
                    }
                    wrong
                })
            })
            .collect();
        let wrong: Vec<String> = threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect();
        assert!(wrong.is_empty(), "{} of 160 reads ended otherwise: {wrong:#?}", wrong.len());
    }

    /// A host that trickles its reply, a byte every 50 ms, makes progress all the time: the call still ends at its deadline (each
    /// read waits only for the time left, not a fresh timeout)
    #[test]
    fn a_trickling_reply_ends_at_the_deadline() {
        let host = TestHost::start(|mut stream| {
            let _ = read_frame(&mut stream, 64);
            let _ = read_frame(&mut stream, 64);
            let _ = stream.write_all(&[100, 0, 0, 0]);
            for _ in 0..100 {
                if stream.write_all(b".").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let link = link(&host);
        let started = Instant::now();
        let failure = link.call(b"req", Some(started + Duration::from_millis(400))).result.unwrap_err();
        assert!(failure.capped, "{}", failure.message);
        assert!(started.elapsed() < Duration::from_millis(1500), "{:?}", started.elapsed());
    }

    /// Calls waiting for their turn behind a call whose connection fails all hear that the session is gone, at once
    #[test]
    fn every_call_waiting_behind_a_lost_session_hears_it() {
        let host = TestHost::start(|mut stream| {
            let _ = read_frame(&mut stream, 64);
            let _ = read_frame(&mut stream, 64);
            std::thread::sleep(Duration::from_millis(400));
        });
        let link = Arc::new(link(&host));
        let (sender, receiver) = std::sync::mpsc::channel();
        let first = {
            let (link, sender) = (link.clone(), sender.clone());
            std::thread::spawn(move || sender.send(link.call(b"first", None).result.map_err(|failure| failure.message)).unwrap())
        };
        std::thread::sleep(Duration::from_millis(100));
        let waiting: Vec<_> = (0..3)
            .map(|_| {
                let (link, sender) = (link.clone(), sender.clone());
                std::thread::spawn(move || sender.send(link.call(b"later", None).result.map_err(|failure| failure.message)).unwrap())
            })
            .collect();
        let mut gone = 0;
        for _ in 0..4 {
            let result = receiver.recv_timeout(Duration::from_secs(10)).expect("every call returns");
            gone += usize::from(result.unwrap_err().starts_with("the connection to the host is gone"));
        }
        assert_eq!(gone, 3);
        first.join().unwrap();
        for thread in waiting {
            thread.join().unwrap();
        }
    }

    /// A call that waits for its turn behind a slow call on another thread ends at its own deadline, having sent nothing: the
    /// connection stays, and the slow call gets its reply. The waiting call starts once the host has the slow call's request,
    /// and the host holds that reply until the waiting call has ended (a fixed 200 ms head start let a loaded machine start the
    /// slow call after it: 15 of 960 stressed runs, 2026-12-03).
    #[test]
    fn a_call_waiting_for_its_turn_ends_at_its_own_deadline() {
        let (holding, held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let host = TestHost::start(move |mut stream| {
            let _ = read_frame(&mut stream, 64);
            while let Some(request) = read_frame(&mut stream, 64) {
                if request == b"slow" {
                    holding.send(()).unwrap();
                    // (bounded: a call that waited past its deadline for this reply shows as 10 s, not as a hang)
                    let _ = released.lock().unwrap().recv_timeout(Duration::from_secs(10));
                }
                write_frame(&mut stream, &request);
            }
        });
        let link = Arc::new(link(&host));
        assert_eq!(link.call(b"first", None).result.unwrap(), b"first");
        let slow = {
            let link = link.clone();
            std::thread::spawn(move || link.call(b"slow", None).result)
        };
        held.recv_timeout(Duration::from_secs(30)).expect("the host has the slow call's request");
        let started = Instant::now();
        let called = link.call(b"quick", Some(started + Duration::from_millis(300)));
        let elapsed = started.elapsed();
        release.send(()).unwrap();
        assert!(called.result.unwrap_err().capped);
        assert!(elapsed < Duration::from_millis(1000), "{elapsed:?}");
        assert!(called.blocked >= Duration::from_millis(250), "the wait for its turn is blocked time: {:?}", called.blocked);
        assert_eq!(slow.join().unwrap().unwrap(), b"slow");
        assert_eq!(link.call(b"after", None).result.unwrap(), b"after", "the session goes on");
        drop(link);
        assert_eq!(host.connections(), 1);
    }

    /// A slow host is no failure: the call waits for it, and the wait is blocked time
    #[test]
    fn a_slow_host_is_waited_for() {
        let host = TestHost::start(|mut stream| {
            let _ = read_frame(&mut stream, 64);
            while let Some(request) = read_frame(&mut stream, 64) {
                std::thread::sleep(Duration::from_millis(400));
                write_frame(&mut stream, &request);
            }
        });
        let link = link(&host);
        let started = Instant::now();
        let called = link.call(b"slow", None);
        assert_eq!(called.result.unwrap(), b"slow");
        assert!(started.elapsed() >= Duration::from_millis(350));
        assert!(called.blocked >= Duration::from_millis(350) && called.blocked <= started.elapsed(), "{:?}", called.blocked);
    }

    /// Calls from several threads share the connection, one at a time: each gets its own reply
    #[test]
    fn calls_from_several_threads_take_turns_on_one_connection() {
        let host = TestHost::start(echo(b"tok"));
        let link = Arc::new(link(&host));
        let threads: Vec<_> = (0..8)
            .map(|index| {
                let link = link.clone();
                std::thread::spawn(move || {
                    for turn in 0..20 {
                        let request = format!("{index}-{turn}");
                        let reply = link.call(request.as_bytes(), None).result.unwrap();
                        assert_eq!(reply, request.bytes().rev().collect::<Vec<_>>());
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        drop(link);
        assert_eq!(host.connections(), 1);
    }
}
