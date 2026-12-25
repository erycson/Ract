//! The supervisor's side of a session that runs in a process of its own: it starts the workers and keeps some ready, relays
//! one between its worker and its client, and ends the worker with the session. No JS runs here, and nothing here waits
//! for a worker, so a client is pinged and timed out while its app is busy. See `pipe` for what the two processes say.

use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ract_net::{Waiter, Waker};

use crate::access::{Lease, WITHDRAWN};
use crate::job::Job;
use crate::pipe::{self, FromWorker, Init, Start, ToWorker, MAX_FROM_WORKER};
use crate::profile::{Profile, Profiles};
#[cfg(windows)]
use crate::sandbox::{Contained, Sandbox};
use crate::starts::Turn;
use crate::{clip, AppSpec, Client, Handoff, Options, Shared, Stop, Transport, EXIT_LOOK};

/// Set in the environment of every worker, and so of what a worker starts: a server there starts no workers of its own.
const WORKER_MARK: &str = "RACT_SESSION_WORKER";
/// The variables of the server's environment that its workers get, beside every `RACT_*` one. The rest is not theirs: a
/// server's environment holds its secrets, and an app reads its process's as `process.env`.
#[cfg(windows)]
const WORKER_ENV: &[&str] = &[
    // What Windows and the libraries it loads look for.
    "SystemRoot", "windir", "SystemDrive", "ProgramData", "ProgramFiles", "ProgramFiles(x86)",
    // Finding `rundll32` for `native_open_external`, and `node` for the app's native workers.
    "PATH", "PATHEXT", "ComSpec",
    // Temporary files, the engine's caches, and `os.homedir()`; the browser that opens a link looks for its profile here.
    "TEMP", "TMP", "LOCALAPPDATA", "APPDATA", "USERPROFILE",
    // A panic's trace.
    "RUST_BACKTRACE",
];
#[cfg(not(windows))]
const WORKER_ENV: &[&str] = &[
    "PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE", "TZ", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "RUST_BACKTRACE",
];

/// The variable with a person's credential that `ract-client` reads. No app gets it, for all that its name starts as others do.
const CREDENTIAL_ENV: &str = "RACT_AUTH";

/// The part of the server's environment that a worker is started with: the fixed list, and the names the operator gave.
fn worker_env(pass: &[String]) -> impl Iterator<Item = (OsString, OsString)> + '_ {
    std::env::vars_os().filter(move |(name, _)| {
        let Some(name) = name.to_str() else {
            return false;
        };
        // Windows does not tell names apart by case.
        let name_is = |known: &str| if cfg!(windows) { name.eq_ignore_ascii_case(known) } else { name == known };
        name.get(..5).is_some_and(|start| start.eq_ignore_ascii_case("RACT_")) && !name.eq_ignore_ascii_case(CREDENTIAL_ENV)
            || WORKER_ENV.iter().any(|known| name_is(known))
            || pass.iter().any(|passed| name_is(passed))
    })
}

/// The messages of a worker read ahead of the client that takes them. A worker sends no more until these are gone.
const READ_AHEAD: usize = 4;
/// The bytes that may wait for a worker to take them. Past it the client is not read, so what it sends waits in its socket.
const MAX_UNTAKEN: usize = 1 << 20;
/// How long a client is left unread for a worker that takes nothing. Its app is hung by then, and a client that went away
/// meanwhile would never be noticed.
const HUNG_AFTER: Duration = Duration::from_secs(30);
/// The messages of a worker relayed before the client is read again.
const RELAY_BURST: usize = 64;
/// How often a worker is looked at for what does not wake its relay: a refused allocation, an app that does not return, and
/// everything a parked one says. What a worker sends its client wakes the relay at once.
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// The least `Options::app_stall` is taken as: a few of a worker's signs of life.
pub(crate) const MIN_APP_STALL: Duration = Duration::from_secs(3);
/// The most a process has to say that it runs in the sandbox, as the server starts.
#[cfg(windows)]
const PROOF: Duration = Duration::from_secs(60);
/// The least time an app has to start: as long as `ract-client` waits for the welcome of a new session.
const APP_START: Duration = Duration::from_secs(120);
/// The messages of a parked worker taken before its deadline and its client are looked for again.
const PARKED_BATCH: usize = 64;
/// How long the end of a worker whose pipe has closed is waited for, to say how it ended.
const EXIT_WAIT: Duration = Duration::from_secs(1);

/// The most bytes of a line of a worker's output that are passed on.
const MAX_OUTPUT_LINE: usize = 1024;
/// The lines of a worker's output passed on each second, after a first burst of two seconds' worth. What is over is counted.
const OUTPUT_LINES_PER_SECOND: f64 = 100.0;

/// Starts the workers. A thread keeps `spare_workers` of them ready.
pub struct Pool {
    starter: Arc<Starter>,
    /// Asks the thread for new spares.
    refill: mpsc::Sender<()>,
}

struct Starter {
    options: Options,
    /// `ToWorker::Init`, as it goes to every worker.
    init: Vec<u8>,
    /// Before `profiles`, whose folder is deleted once those of the workers are.
    spares: Mutex<Vec<Worker>>,
    profiles: Profiles,
    #[cfg(windows)]
    sandbox: Option<Sandbox>,
}

impl Pool {
    pub fn start(app: &AppSpec, options: &Options) -> io::Result<Self> {
        if std::env::var_os(WORKER_MARK).is_some() {
            // A program that starts a server when it was started to be a worker would start workers without end.
            return Err(io::Error::other(format!(
                "this process was started as a session process ({WORKER_MARK} is set), and starts none of its own: the \
                 program that `Options::worker` names has to call `run_worker` in place of serving"
            )));
        }
        let limits = options.js_limits().map_err(io::Error::other)?;
        let init = pipe::frame(&ToWorker::Init(Init {
            css: app.css.clone(),
            source: app.source.clone(),
            filename: app.filename.clone(),
            pointer: options.pointer,
            assets: options.assets.clone(),
            js_memory_bytes: limits.memory_bytes,
            js_turn: limits.turn,
        }))?;
        let profiles = Profiles::create(&options.profile_root)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", options.profile_root.display())))?;
        #[cfg(not(windows))]
        if options.sandbox {
            return Err(io::Error::new(io::ErrorKind::Unsupported, crate::NO_SANDBOX));
        }
        #[cfg(windows)]
        let sandbox = if options.sandbox { Some(Sandbox::new(options).map_err(no_sandbox)?) } else { None };
        let starter = Arc::new(Starter {
            options: options.clone(),
            init,
            profiles,
            #[cfg(windows)]
            sandbox,
            spares: Mutex::new(Vec::new()),
        });
        // One is started now, so that a system that does not let it says so before there is a client.
        #[cfg(windows)]
        if starter.sandbox.is_some() {
            let mut first = starter.start_worker().map_err(no_sandbox)?;
            first.prove().map_err(no_sandbox)?;
            if options.spare_workers > 0 {
                starter.spares().push(first);
            }
        }
        let (refill, asked) = mpsc::channel();
        let keeper = Arc::clone(&starter);
        thread::Builder::new().name("ract-spares".to_string()).spawn(move || loop {
            // A worker that does not start is not tried again until the next client asks for one.
            while keeper.spares().len() < keeper.options.spare_workers {
                match keeper.start_worker() {
                    Ok(worker) => keeper.spares().push(worker),
                    Err(e) => {
                        eprintln!("ract-server: no spare session process: {e}");
                        break;
                    }
                }
            }
            if asked.recv().is_err() {
                return;
            }
        })?;
        Ok(Self { starter, refill })
    }

    /// A worker for a new session: a spare one, or one started now.
    fn take(&self) -> io::Result<Worker> {
        let spare = loop {
            // The lock is given back before a dead spare is dropped, which waits for its process.
            let spare = self.starter.spares().pop();
            match spare {
                Some(mut worker) => {
                    if matches!(worker.child.try_wait(), Ok(None)) {
                        break Some(worker);
                    }
                }
                None => break None,
            }
        };
        // Asked every time, with a spare or without one: a spare that did not start is tried again. The thread ends only
        // with the server.
        let _ = self.refill.send(());
        match spare {
            Some(worker) => Ok(worker),
            None => self.starter.start_worker(),
        }
    }
}

impl Starter {
    fn spares(&self) -> std::sync::MutexGuard<'_, Vec<Worker>> {
        self.spares.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start_worker(&self) -> io::Result<Worker> {
        let profile = self.profiles.session()?;
        let mut job = Job::new(self.options.session_memory_bytes)?;
        let (mut child, pipes) = self
            .spawn(&profile, &mut job)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", self.options.worker.program.display())))?;
        let set_up = || -> io::Result<_> {
            let Pipes { stdin, stdout, stderr } = pipes;
            log_output(stderr, child.id())?;
            child.run()?;
            let untaken = Arc::new(AtomicUsize::new(0));
            let waiter = Arc::new(Waiter::new()?);
            let to = write_to(stdin, Arc::clone(&untaken), waiter.waker())?;
            let pulse = Arc::new(Pulse::default());
            let from = read_from(stdout, Arc::clone(&pulse), waiter.waker())?;
            Ok((untaken, to, from, pulse, waiter))
        };
        let (untaken, to, from, pulse, waiter) = match set_up() {
            Ok(parts) => parts,
            Err(e) => {
                end(&mut child);
                return Err(e);
            }
        };
        let worker = Worker { child, to, untaken, from, pulse, waiter, over_memory: false, job, _profile: profile };
        eprintln!("ract-server: session process {} started", worker.child.id());
        worker.push(self.init.clone());
        Ok(worker)
    }

    /// Starts a worker's process and has it in `job` before it can use memory or start another: one in the sandbox from the
    /// first, and any other before its `Init`, until when it does nothing. If this process ends before that, the first ends
    /// with the job, and the other as it sees its stdin close.
    fn spawn(&self, profile: &Profile, job: &mut Job) -> io::Result<(Process, Pipes)> {
        let command = &self.options.worker;
        let own = [("RACT_PROFILE_DIR".into(), profile.path().into()), (WORKER_MARK.into(), "1".into())];
        let env = worker_env(&self.options.pass_env).filter(|(name, _)| own.iter().all(|(other, _)| !name.eq_ignore_ascii_case(other)));
        let env: Vec<(OsString, OsString)> = env.chain(own.clone()).collect();
        #[cfg(windows)]
        if let Some(sandbox) = &self.sandbox {
            let (process, stdin, stdout, stderr) = sandbox.start(command, env, profile.path(), job.as_handle())?;
            job.born_in(process.id());
            let pipes = Pipes { stdin: Box::new(stdin), stdout: Box::new(stdout), stderr: Box::new(stderr) };
            return Ok((Process::Contained(process), pipes));
        }
        let mut process = std::process::Command::new(&command.program);
        process.args(&command.args).env_clear().envs(env);
        process.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows::Win32::System::Threading::CREATE_NO_WINDOW;
            process.creation_flags(CREATE_NO_WINDOW.0);
        }
        let mut child = process.spawn()?;
        #[cfg(windows)]
        if let Err(e) = job.hold(std::os::windows::io::AsHandle::as_handle(&child), child.id()) {
            end(&mut Process::Plain(child));
            return Err(e);
        }
        #[cfg(not(windows))]
        let _ = job;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            end(&mut Process::Plain(child));
            return Err(io::Error::other("a session process with no pipes"));
        };
        Ok((Process::Plain(child), Pipes { stdin: Box::new(stdin), stdout: Box::new(stdout), stderr: Box::new(stderr) }))
    }
}

/// What is said when the server does not start for want of its sandbox. It does not go on without one by itself.
#[cfg(windows)]
fn no_sandbox(e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("the sandbox of the sessions cannot be set up: {e} (--sandbox off runs them without one)"))
}

/// The supervisor's ends of a worker's pipes.
struct Pipes {
    stdin: Box<dyn Write + Send>,
    stdout: Box<dyn Read + Send>,
    stderr: Box<dyn Read + Send>,
}

/// The process of a worker, as the server's user or in the sandbox.
enum Process {
    Plain(Child),
    #[cfg(windows)]
    Contained(Contained),
}

impl Process {
    fn id(&self) -> u32 {
        match self {
            Self::Plain(child) => child.id(),
            #[cfg(windows)]
            Self::Contained(process) => process.id(),
        }
    }

    /// Lets a process that was started held go on.
    fn run(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(_) => Ok(()),
            #[cfg(windows)]
            Self::Contained(process) => process.resume(),
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            Self::Plain(child) => child.try_wait(),
            #[cfg(windows)]
            Self::Contained(process) => process.try_wait(),
        }
    }
}

/// Writes to a worker on a thread of its own, since a worker that runs JS does not read. `untaken` is what waits for it.
/// The relay is woken when that is no longer too much for the client to be read.
fn write_to(
    mut pipe: impl Write + Send + 'static,
    untaken: Arc<AtomicUsize>,
    relay: Waker,
) -> io::Result<mpsc::Sender<Vec<u8>>> {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::Builder::new().name("ract-to-worker".to_string()).stack_size(PIPE_STACK).spawn(move || {
        for bytes in rx {
            // A worker that is gone is noticed by the thread that reads it.
            if pipe.write_all(&bytes).and_then(|()| pipe.flush()).is_err() {
                return;
            }
            let before = untaken.fetch_sub(bytes.len(), Ordering::SeqCst);
            if before >= MAX_UNTAKEN && before - bytes.len() < MAX_UNTAKEN {
                relay.wake();
            }
        }
    })?;
    Ok(tx)
}

/// Passes a worker's output (what it and its app print) on to the server's log, on a thread of its own. Each line is told
/// apart from the server's own and from those of other sessions by the process it came from.
fn log_output(output: impl Read + Send + 'static, pid: u32) -> io::Result<()> {
    thread::Builder::new().name("ract-worker-log".to_string()).stack_size(PIPE_STACK).spawn(move || {
        relay_output(BufReader::new(output), Instant::now, |line| {
            // A log that cannot be written is no reason to stop reading: the worker would block on it.
            let _ = writeln!(io::stderr(), "ract-server: output of process {pid}: {line}");
        });
    })?;
    Ok(())
}

/// Reads lines until the end, and says each one cut short and escaped. The lines over the rate are dropped, and their number
/// said before the next one that is not. It reads all the time, so a worker is never left waiting to print.
fn relay_output(mut from: impl BufRead, mut now: impl FnMut() -> Instant, mut say: impl FnMut(String)) {
    let burst = 2.0 * OUTPUT_LINES_PER_SECOND;
    let (mut allowance, mut at, mut dropped) = (burst, now(), 0u64);
    let mut line = Vec::new();
    loop {
        let read = match from.fill_buf() {
            Ok(read) => read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => &[],
        };
        let ended = read.is_empty();
        let newline = read.iter().position(|byte| *byte == b'\n');
        let part = &read[..newline.unwrap_or(read.len())];
        // What is past the limit is read and let go.
        line.extend_from_slice(&part[..part.len().min(MAX_OUTPUT_LINE - line.len())]);
        let used = part.len() + usize::from(newline.is_some());
        from.consume(used);
        if newline.is_some() || (ended && !line.is_empty()) {
            let time = now();
            allowance = (allowance + time.duration_since(at).as_secs_f64() * OUTPUT_LINES_PER_SECOND).min(burst);
            at = time;
            if allowance >= 1.0 {
                allowance -= 1.0;
                if dropped > 0 {
                    say(format!("({dropped} lines dropped)"));
                    dropped = 0;
                }
                say(one_line(String::from_utf8_lossy(&line).trim_end_matches('\r'), MAX_OUTPUT_LINE));
            } else {
                dropped += 1;
            }
            line.clear();
        }
        if ended {
            if dropped > 0 {
                say(format!("({dropped} lines dropped)"));
            }
            return;
        }
    }
}

/// Since when the thread that reads a worker has waited for its next message. None while it waits for the supervisor to
/// take one, when a worker that says nothing may only be waiting to be read.
#[derive(Default)]
struct Pulse {
    waiting: Mutex<Option<Instant>>,
    /// Whether it has said anything yet.
    spoke: AtomicBool,
}

/// Reads a worker on a thread of its own. The channel is short, so a worker whose messages are not taken blocks. Its signs
/// of life go to `pulse` and no further. The relay is woken for each message, and for the end.
fn read_from(pipe: impl Read + Send + 'static, pulse: Arc<Pulse>, relay: Waker) -> io::Result<mpsc::Receiver<FromWorker>> {
    /// Closes the channel, then says so.
    struct Sending(Option<mpsc::SyncSender<FromWorker>>, Waker);
    impl Drop for Sending {
        fn drop(&mut self) {
            self.0 = None;
            self.1.wake();
        }
    }
    let (tx, rx) = mpsc::sync_channel(READ_AHEAD);
    let to = Sending(Some(tx), relay);
    thread::Builder::new().name("ract-from-worker".to_string()).stack_size(PIPE_STACK).spawn(move || {
        let mut pipe = BufReader::new(pipe);
        let Sending(Some(tx), relay) = &to else { return };
        let waiting = |since| *pulse.waiting.lock().unwrap_or_else(PoisonError::into_inner) = since;
        loop {
            waiting(Some(Instant::now()));
            let read = pipe::read(&mut pipe, MAX_FROM_WORKER);
            pulse.spoke.fetch_or(matches!(read, Ok(Some(_))), Ordering::SeqCst);
            match read {
                Ok(Some(FromWorker::Alive)) => {}
                Ok(Some(msg)) => {
                    waiting(None);
                    if tx.send(msg).is_err() {
                        return;
                    }
                    relay.wake();
                }
                Ok(None) => return,
                Err(e) => {
                    eprintln!("ract-server: a session process sent what cannot be read: {e}");
                    return;
                }
            }
        }
    })?;
    Ok(rx)
}

/// The most bytes of a worker's own words that go to the log or to a client.
const MAX_SAID: usize = 512;
/// What a client is told of a session that did not say itself why it ended.
const OVER_MEMORY: &str = "the app went over its memory limit";
const ENDED: &str = "the app ended unexpectedly";
pub(crate) const STALLED: &str = "the app stopped responding";

/// A worker's own words as they are passed on: cut short, and with nothing that could begin a line of its own.
fn one_line(said: &str, max: usize) -> String {
    let mut line = String::new();
    for c in clip(said, max).chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            line.extend(c.escape_default());
        } else {
            line.push(c);
        }
    }
    line
}

/// The stack of the threads that only move bytes.
const PIPE_STACK: usize = 256 << 10;

/// The process of one session. Dropping it kills the process, with any the app started, and deletes the session's profile.
struct Worker {
    child: Process,
    to: mpsc::Sender<Vec<u8>>,
    /// The bytes sent to `to` that the process has not taken.
    untaken: Arc<AtomicUsize>,
    /// Closed when the process ends.
    from: mpsc::Receiver<FromWorker>,
    pulse: Arc<Pulse>,
    /// What the relay waits on. The threads that read and write the process wake it.
    waiter: Arc<Waiter>,
    /// Whether the process has asked for more memory than it may have.
    over_memory: bool,
    /// Dropped before the profile, whose files the processes in it may hold.
    job: Job,
    _profile: Profile,
}

impl Worker {
    fn send(&self, msg: &ToWorker) -> io::Result<()> {
        self.push(pipe::frame(msg)?);
        Ok(())
    }

    fn push(&self, bytes: Vec<u8>) {
        self.untaken.fetch_add(bytes.len(), Ordering::SeqCst);
        // The thread that writes is gone when the process is, which `from` reports.
        let _ = self.to.send(bytes);
    }

    /// Whether the worker has given no sign of life for `limit`, all of it after `since`. A limit of 0 is none.
    fn stalled(&self, since: Instant, limit: Duration) -> bool {
        let waiting = *self.pulse.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        !limit.is_zero() && waiting.is_some_and(|waiting| waiting.max(since).elapsed() >= limit)
    }

    fn over_memory(&mut self) -> bool {
        self.over_memory = self.over_memory || self.job.over_memory();
        self.over_memory
    }

    /// Waits for the first sign of life of a worker that has its `Init`: an error if it ends or stays silent.
    #[cfg(windows)]
    fn prove(&mut self) -> io::Result<()> {
        let started = Instant::now();
        while started.elapsed() < PROOF {
            if let Some(status) = self.child.try_wait()? {
                return Err(io::Error::other(format!("a session process ended as it started: {status}")));
            }
            if self.pulse.spoke.load(Ordering::SeqCst) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "a session process said nothing as it started"))
    }

    /// How the process ended, once its pipe has closed.
    fn exit(&mut self) -> Option<ExitStatus> {
        let deadline = Instant::now() + EXIT_WAIT;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Some(status);
            }
            thread::sleep(EXIT_LOOK);
        }
        None
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        end(&mut self.child);
    }
}

fn end(child: &mut Process) {
    // An error here is a process that has ended already.
    match child {
        Process::Plain(child) => {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(windows)]
        Process::Contained(process) => {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

/// Runs a new session in a worker for as long as it has a connection or a client that may come back. `handoff` is its first
/// connection, and `turn` its turn to start, given up once it has. Returns when the session ends for good.
pub fn own(handoff: Handoff, pool: &Pool, start: Start, turn: Turn, shared: &Shared) -> Result<(), String> {
    let (link, slot, limit, lease) = handoff;
    let token = start.token.clone();
    // Declared before the worker, so that the slot is given back once its process has ended.
    let mut slot = Some(slot);
    let mut worker = pool.take().map_err(|e| format!("no session process: {e}"))?;
    let pid = worker.child.id();
    eprintln!("ract-server: a session starts in process {pid}");
    let mut connection = 1;
    let mut starting = Some(turn);
    let mut opening = ToWorker::Start { connection, limit: limit as u64, start };
    let mut client = Client::new(link, lease, shared, Arc::clone(&worker.waiter));
    loop {
        worker.send(&opening).map_err(|e| e.to_string())?;
        let mut relay = Relay { connection, starting: starting.take(), attached: false, relayed: 0, reported: 0, full_since: None };
        match relay.run(&mut client, &mut worker, shared) {
            Stop::Failed(e) => {
                // A client that never got a token does not ask for the session.
                if let Some(reason) = client.untold.take().filter(|_| connection > 1 || relay.attached) {
                    shared.bury(&token, &reason);
                }
                return Err(format!("the session of process {pid}: {e}"));
            }
            // A client that left while the app started never got a token, so its session could not be resumed: it ends here.
            Stop::Dropped if connection == 1 && !relay.attached => {
                return Err("the client left while the app started".to_string());
            }
            Stop::Dropped => {}
        }
        worker.send(&ToWorker::Detach).map_err(|e| e.to_string())?;
        // The socket closes now, and it no longer counts against the connection limit while the session waits.
        let lease = client.leave();
        drop(slot.take());
        let Some((link, new_slot, limit, lease)) = wait_parked(&mut worker, connection, &token, lease, shared)? else {
            return Ok(());
        };
        client = Client::new(link, lease, shared, Arc::clone(&worker.waiter));
        slot = Some(new_slot);
        connection += 1;
        opening = ToWorker::Resume { connection, limit: limit as u64 };
    }
}

/// Keeps a worker for its client, and returns the connection it comes back on, or None when it does not.
fn wait_parked(
    worker: &mut Worker,
    connection: u64,
    token: &[u8],
    mut lease: Lease,
    shared: &Shared,
) -> Result<Option<Handoff>, String> {
    let Some(waiting) = shared.park(token) else {
        return Ok(None);
    };
    let parked = Instant::now();
    let stall = stall_limit(shared.options.app_stall, true);
    // None for a time past what the clock counts to, which does not come.
    let deadline = Instant::now().checked_add(shared.options.park_for);
    loop {
        let left = deadline.map_or(LOOK_EVERY, |deadline| deadline.saturating_duration_since(Instant::now()));
        match waiting.recv_timeout(left.min(LOOK_EVERY)) {
            Ok(handoff) => return Ok(Some(handoff)),
            // Forgotten, to make room for another.
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let ended = drain_parked(&worker.from, connection)
            .or_else(|| worker.over_memory().then(|| ParkedEnd::Told(OVER_MEMORY.to_string())))
            .or_else(|| shared.access.withdrawn(&mut lease).then(|| ParkedEnd::Told(WITHDRAWN.to_string())))
            .or_else(|| worker.stalled(parked, stall).then(|| ParkedEnd::Told(STALLED.to_string())));
        if ended.is_none() && deadline.map_or(true, |deadline| Instant::now() < deadline) {
            continue;
        }
        let ended = ended.map(|ended| match ended {
            ParkedEnd::Said { reason, refusal } => (reason, refusal),
            ParkedEnd::Told(reason) => (reason.clone(), Some(reason)),
            ParkedEnd::Died => {
                let reason = cause(worker);
                (reason.clone(), Some(reason))
            }
        });
        // What the client would have been told if it were here.
        if let Some((_, Some(told))) = &ended {
            shared.bury(token, told);
        }
        // A client that came back at this very moment is in the channel. With a session it gets it, and without one its
        // connection closes, so that it asks again and is told why the session ended.
        let back = if shared.expired(token) { waiting.recv().ok() } else { None };
        return match ended {
            Some((reason, _)) => Err(format!("a session without a client ended: {reason}")),
            None => Ok(back),
        };
    }
}

/// How long a worker may give no sign of life under `Options::app_stall`, before its app has started or after. Before, it is
/// also how long an app in a thread may take to start.
pub(crate) fn stall_limit(app_stall: Duration, started: bool) -> Duration {
    match app_stall {
        Duration::ZERO => Duration::ZERO,
        stall if started => stall.max(MIN_APP_STALL),
        stall => stall.max(APP_START),
    }
}

/// How a session without a client came to its end.
#[derive(Debug, PartialEq, Eq)]
enum ParkedEnd {
    /// Its worker said why, and what the client is to be told if anything.
    Said { reason: String, refusal: Option<String> },
    /// For this reason, which is also the client's to know.
    Told(String),
    /// Its process is gone.
    Died,
}

/// Takes some of what a parked worker sends, which was for the connection that is gone, so that the worker is not left
/// blocked on it. Returns why the session is over, if it is. A worker may send without end, so this takes no more than
/// `PARKED_BATCH` messages.
fn drain_parked(from: &mpsc::Receiver<FromWorker>, connection: u64) -> Option<ParkedEnd> {
    for _ in 0..PARKED_BATCH {
        match from.try_recv() {
            Ok(FromWorker::End { reason, refusal }) => {
                let refusal = refusal.map(|refusal| one_line(&refusal, MAX_SAID));
                return Some(ParkedEnd::Said { reason: one_line(&reason, MAX_SAID), refusal });
            }
            // One of an earlier connection may still be on its way; no other has been opened.
            Ok(FromWorker::Attached(number)) if number > connection => {
                return Some(ParkedEnd::Said { reason: unexpected(number), refusal: Some(ENDED.to_string()) });
            }
            Ok(_) => {}
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => return Some(ParkedEnd::Died),
        }
    }
    None
}

/// One connection between a client and a worker.
struct Relay<'a> {
    /// Its number, which the worker answers with.
    connection: u64,
    /// The session's turn to start, until it has.
    starting: Option<Turn<'a>>,
    /// Whether the worker has answered, so that what it sends is for this connection.
    attached: bool,
    /// The messages of the worker the client was given, and how many of them the worker knows to be gone.
    relayed: u64,
    reported: u64,
    /// Since when the worker has taken nothing and the client is left unread.
    full_since: Option<Instant>,
}

impl Relay<'_> {
    fn run(&mut self, client: &mut Client, worker: &mut Worker, shared: &Shared) -> Stop {
        let mut looked = Instant::now();
        let began = looked;
        loop {
            if client.withdrawn() {
                turn_away(client, worker, WITHDRAWN);
                return Stop::Failed(WITHDRAWN.to_string());
            }
            let busy = match self.up(client, worker).and_then(|up| Ok(self.down(client, worker)? || up)) {
                Ok(busy) => busy,
                Err(stop) => return stop,
            };
            if looked.elapsed() >= LOOK_EVERY {
                looked = Instant::now();
                // The app may go on after a refused allocation, but in no state anyone meant.
                if worker.over_memory() {
                    return died(client, worker);
                }
                let started = self.attached || self.connection > 1;
                if worker.stalled(began, stall_limit(shared.options.app_stall, started)) {
                    turn_away(client, worker, STALLED);
                    return Stop::Failed(STALLED.to_string());
                }
            }
            let full = !client.is_idle();
            if let Err(stop) = client.service() {
                return stop;
            }
            // Once the last of it has gone, the worker is told so.
            let freed = full && client.is_idle();
            if !busy && !freed {
                // A client that is left unread is not waited for.
                client.wait_for(self.full_since.is_none(), LOOK_EVERY.saturating_sub(looked.elapsed()));
            }
        }
    }

    /// Hands the client's messages to the worker. Returns whether there was any.
    fn up(&mut self, client: &mut Client, worker: &mut Worker) -> Result<bool, Stop> {
        let mut busy = false;
        loop {
            if worker.untaken.load(Ordering::SeqCst) >= MAX_UNTAKEN {
                if self.full_since.get_or_insert_with(Instant::now).elapsed() >= HUNG_AFTER {
                    let reason = "the app does not answer";
                    turn_away(client, worker, reason);
                    return Err(Stop::Failed(reason.to_string()));
                }
                client.keep_alive()?;
                return Ok(busy);
            }
            self.full_since = None;
            let Some(bytes) = client.recv()? else {
                return Ok(busy);
            };
            // A client says nothing between its Hello and the welcome.
            if !self.attached {
                return Err(Stop::Failed("a message before the welcome".to_string()));
            }
            worker.send(&ToWorker::Client(bytes)).map_err(|e| Stop::Failed(e.to_string()))?;
            busy = true;
        }
    }

    /// Hands the worker's messages to the client, each once its socket has taken the one before. Returns whether there was
    /// any.
    fn down(&mut self, client: &mut Client, worker: &mut Worker) -> Result<bool, Stop> {
        let mut busy = false;
        for _ in 0..RELAY_BURST {
            if !client.is_idle() {
                break;
            }
            match worker.from.try_recv() {
                // The thread that reads the worker keeps these to itself.
                Ok(FromWorker::Alive) => {}
                Ok(FromWorker::Attached(connection)) => {
                    // The worker answers each connection once, in order: a lower number is for one that is gone.
                    if connection > self.connection || self.attached {
                        turn_away(client, worker, ENDED);
                        return Err(Stop::Failed(unexpected(connection)));
                    }
                    self.attached = connection == self.connection;
                    if self.attached {
                        self.starting = None;
                    }
                }
                Ok(FromWorker::End { reason, refusal }) => {
                    if let Some(refusal) = refusal {
                        turn_away(client, worker, &one_line(&refusal, MAX_SAID));
                    }
                    return Err(Stop::Failed(one_line(&reason, MAX_SAID)));
                }
                // For a connection that is gone.
                Ok(FromWorker::Message(_)) if !self.attached => {}
                Ok(FromWorker::Message(bytes)) => {
                    client.queue(bytes);
                    self.relayed += 1;
                    client.service()?;
                }
                Err(TryRecvError::Empty) => {
                    if self.relayed > self.reported {
                        self.reported = self.relayed;
                        worker.send(&ToWorker::Sent(self.relayed)).map_err(|e| Stop::Failed(e.to_string()))?;
                    }
                    break;
                }
                Err(TryRecvError::Disconnected) => return Err(died(client, worker)),
            }
            busy = true;
        }
        Ok(busy)
    }
}

fn unexpected(connection: u64) -> String {
    format!("its process said it was attached to connection {connection}, which it was not asked to be")
}

/// The end of a session whose worker is gone, or has to go. The client is told.
fn died(client: &mut Client, worker: &mut Worker) -> Stop {
    let reason = cause(worker);
    turn_away(client, worker, &reason);
    Stop::Failed(reason)
}

/// Why a worker is gone, or has to go, in the words its client is told.
fn cause(worker: &mut Worker) -> String {
    if worker.over_memory() {
        return OVER_MEMORY.to_string();
    }
    let how = worker.exit().map_or_else(|| "its pipe closed".to_string(), |status| status.to_string());
    // Asked again: the end may have come before the word of the refused allocation.
    if worker.over_memory() {
        return OVER_MEMORY.to_string();
    }
    eprintln!("ract-server: process {} ended by itself: {how}", worker.child.id());
    ENDED.to_string()
}

/// Ends the worker, then tells its client why: a refusal takes a while to be read, and nothing is left running meanwhile.
fn turn_away(client: &mut Client, worker: &mut Worker, reason: &str) {
    end(&mut worker.child);
    client.refuse(reason);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parked_worker_that_keeps_sending_is_not_drained_without_end() {
        let (to, from) = mpsc::channel();
        for _ in 0..10 * PARKED_BATCH {
            to.send(FromWorker::Message(Vec::new())).unwrap();
        }
        assert_eq!(drain_parked(&from, 1), None);
        assert_eq!(from.try_iter().count(), 9 * PARKED_BATCH, "what one look takes");
    }

    #[test]
    fn the_output_of_a_worker_is_cut_escaped_and_held_to_its_rate() {
        let long = "x".repeat(4 * MAX_OUTPUT_LINE);
        let output = format!("one\r\ntwo\u{1b}[2J\n{long}\n{}last", "noise\n".repeat(1000));
        let mut said = Vec::new();
        let at = Instant::now();
        // No time passes, so only the first burst gets through.
        relay_output(output.as_bytes(), || at, |line| said.push(line));
        assert_eq!(&said[..2], ["one", "two\\u{1b}[2J"]);
        assert_eq!(said[2], "x".repeat(MAX_OUTPUT_LINE));
        let burst = 2 * OUTPUT_LINES_PER_SECOND as usize;
        assert_eq!(said.len(), burst + 1);
        assert_eq!(said[burst], format!("({} lines dropped)", 1004 - burst));
    }

    /// A test's folder, deleted when dropped, a panic included. The pool ends its spare workers on a thread of its own, and
    /// until then they hold their program, which is in the folder.
    struct TestDir(std::path::PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while std::fs::remove_dir_all(&self.0).is_err() && self.0.exists() && Instant::now() < deadline {
                thread::sleep(EXIT_LOOK);
            }
        }
    }

    #[test]
    fn a_spare_that_did_not_start_is_tried_again_for_the_next_session() {
        // Dropped after the pool and its workers, which are declared later.
        let folder = TestDir(std::env::temp_dir().join(format!("ract-spares-{}", std::process::id())));
        let dir = &folder.0;
        std::fs::create_dir_all(dir).unwrap();
        let program = dir.join(format!("worker{}", std::env::consts::EXE_SUFFIX));
        let app = AppSpec { css: String::new(), source: String::new(), filename: "app.js".to_string() };
        // This test program, told to list its tests, is a process that starts and ends and does nothing else.
        let worker = crate::WorkerCommand { program: program.clone(), args: vec!["--list".into()] };
        let pool = Pool::start(&app, &Options { worker, profile_root: dir.join("profiles"), sandbox: false, ..Options::default() }).unwrap();
        assert!(pool.take().is_err(), "a program that is not there started");
        thread::sleep(Duration::from_millis(500));
        assert!(pool.starter.spares().is_empty());

        std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let taken = pool.take().expect("a process started now");
        let deadline = Instant::now() + Duration::from_secs(20);
        while pool.starter.spares().is_empty() {
            assert!(Instant::now() < deadline, "no spare since the one that did not start");
            thread::sleep(EXIT_LOOK);
        }
        drop(taken);
    }

    #[test]
    fn an_app_has_longer_to_start_than_to_return_once_started() {
        let secs = Duration::from_secs;
        assert_eq!(stall_limit(secs(30), true), secs(30));
        assert_eq!(stall_limit(secs(30), false), APP_START);
        assert_eq!(stall_limit(secs(600), false), secs(600));
        assert_eq!(stall_limit(secs(1), true), MIN_APP_STALL);
        assert_eq!(stall_limit(Duration::ZERO, false), Duration::ZERO);
    }
}
