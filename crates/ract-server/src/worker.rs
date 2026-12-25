//! The worker: a process that runs one session for a supervisor, which holds its client's socket (see `pipe`). The session
//! loop is the server's own (`serve_session`), on a pipe in place of a socket.

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{self, BufReader, BufWriter};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use ract_dom::session::Session;
use ract_dom::{Fault, JsLimits, STACK_BYTES};
use ract_net::Waiter;
use ract_remote::Resume;

use crate::pipe::{self, FromWorker, Init, Start, ToWorker, ALIVE_EVERY};
use crate::{first_screen, serve_session, welcome, Stop, Transport};

/// The messages of the supervisor read ahead of the session. Past them they wait in the pipe, and then in the supervisor.
const READ_AHEAD: usize = 64;

/// The least between two messages sent because a turn began or ended. It is part of the margin between the turn limit
/// and the supervisor's patience, so it is well under `ALIVE_EVERY`.
const TURN_PULSE_EVERY: Duration = Duration::from_millis(100);

/// Runs a session for the supervisor on the other end of stdin and stdout, until it ends. A program that `WorkerCommand`
/// names calls this first, before it writes anything to stdout.
pub fn run_worker() -> Result<(), String> {
    let (stdin, stdout) = take_pipes().map_err(|e| format!("no pipes to the server: {e}"))?;
    let (tx, rx) = mpsc::sync_channel(READ_AHEAD);
    let waiter = Waiter::new().map_err(|e| format!("nothing to wait on: {e}"))?;
    let arrived = waiter.waker();
    let spawned = thread::Builder::new().name("ract-from-server".to_string()).spawn(move || {
        let mut stdin = BufReader::new(stdin);
        loop {
            match pipe::read::<ToWorker>(&mut stdin, u32::MAX as usize) {
                Ok(Some(msg)) => {
                    if tx.send(msg).is_err() {
                        return;
                    }
                    arrived.wake();
                }
                // The server is gone, so the session is over, whatever its app is doing.
                Ok(None) => std::process::exit(0),
                Err(e) => {
                    eprintln!("ract-server: session process: {e}");
                    std::process::exit(1);
                }
            }
        }
    });
    spawned.map_err(|e| format!("no thread for the pipe: {e}"))?;
    let session = thread::Builder::new().name("ract-session".to_string()).stack_size(STACK_BYTES);
    let ran = session.spawn(move || {
        // Each turn of the app's JavaScript is within its limit, which is below the supervisor's patience; several in
        // one round of the session loop need not be. So the supervisor also hears of the thread between turns.
        let mut pulse = stdout.try_clone().map_err(|e| e.to_string())?;
        let mut said = Instant::now();
        ract_dom::on_turn(move || {
            if said.elapsed() >= TURN_PULSE_EVERY {
                said = Instant::now();
                // A pipe that fails here fails the session's next message.
                let _ = pipe::write(&mut pulse, &FromWorker::Alive);
            }
        });
        let waker = waiter.waker();
        ract_dom::on_work(move || waker.wake());
        let mut client = PipeEnd {
            waiter,
            from: rx,
            to: BufWriter::new(stdout),
            outbox: VecDeque::new(),
            sent: 0,
            taken: 0,
            refusal: None,
            said_alive: Instant::now(),
        };
        let Err(reason) = own(&mut client);
        let end = FromWorker::End { reason, refusal: client.refusal.take() };
        pipe::write(&mut client.to, &end).map_err(|e| e.to_string())
    });
    let ran = ran.map_err(|e| format!("no thread for the session: {e}"))?;
    ran.join().unwrap_or_else(|_| Err("the session failed".to_string()))
}

/// Runs the session on every connection the supervisor gives it. Returns why it cannot go on; a session that ends for
/// another reason ends with the process.
fn own(client: &mut PipeEnd) -> Result<std::convert::Infallible, String> {
    let Some(ToWorker::Init(app)) = client.next() else {
        return Err("no app to run".to_string());
    };
    // The supervisor waits for this from its first worker, to know that one runs in the sandbox.
    pipe::write(&mut client.to, &FromWorker::Alive).map_err(|e| e.to_string())?;
    let Some(ToWorker::Start { mut connection, limit, start }) = client.next() else {
        return Err("no session to run".to_string());
    };
    let mut limit = to_usize(limit);
    let Start { token, resume: mut kind, width, height, scale, user } = start;
    let Init { css, source, filename, pointer, assets, js_memory_bytes, js_turn } = app;
    let limits = JsLimits { memory_bytes: js_memory_bytes, turn: js_turn };
    let started = Session::with_limits(&css, &source, &filename, width, height, scale, limits, &user).and_then(|mut session| {
        session.set_pointer_mode(pointer);
        session.set_assets(assets);
        // The first frame is drawn before the welcome, as it is in the server's own process.
        let first = first_screen(&mut session);
        match session.fault() {
            Some(fault) => Err(fault.message().to_string()),
            None => Ok((session, first)),
        }
    });
    let (mut session, mut first) = started.inspect_err(|error| {
        if Fault::from_message(error).is_some() {
            client.refuse(error);
        }
    })?;
    drop((css, source));
    // The files the session has named to its client. It outlives a connection, as the session does.
    let mut named = HashSet::new();
    loop {
        client.attach(connection)?;
        welcome(client, &mut session, &token, kind, pointer)?;
        if let Stop::Failed(e) = serve_session(client, &mut session, &mut named, std::mem::take(&mut first), limit) {
            return Err(e);
        }
        // The session stands still while it has no client. What is left for the connection that is gone is passed over.
        (connection, limit) = loop {
            match client.from.recv_timeout(ALIVE_EVERY) {
                Ok(ToWorker::Resume { connection, limit }) => break (connection, to_usize(limit)),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("the server is gone".to_string()),
            }
            if client.alive().is_err() {
                return Err("the server is gone".to_string());
            }
        };
        kind = Resume::Resumed;
    }
}

fn to_usize(limit: u64) -> usize {
    usize::try_from(limit).unwrap_or(usize::MAX)
}

/// The pipe to the supervisor, which stands for the client. The supervisor keeps the client's heartbeat and its rate.
struct PipeEnd {
    /// Woken by the thread that reads the pipe, and by the engine's other threads.
    waiter: Waiter,
    from: mpsc::Receiver<ToWorker>,
    to: BufWriter<File>,
    outbox: VecDeque<Vec<u8>>,
    /// The messages of this connection that were sent, and how many of them the client's socket has taken.
    sent: u64,
    taken: u64,
    /// What the client is to be told when the session ends.
    refusal: Option<String>,
    /// When the supervisor was last told that the session's thread is running.
    said_alive: Instant,
}

impl PipeEnd {
    /// The next message, waited for. None when the supervisor is gone.
    fn next(&self) -> Option<ToWorker> {
        self.from.recv().ok()
    }

    /// Begins a connection: what is written from here on is for it.
    fn attach(&mut self, connection: u64) -> Result<(), String> {
        self.outbox.clear();
        self.sent = 0;
        self.taken = 0;
        pipe::write(&mut self.to, &FromWorker::Attached(connection)).map_err(|e| e.to_string())
    }
}

impl Transport for PipeEnd {
    fn recv(&mut self) -> Result<Option<Vec<u8>>, Stop> {
        loop {
            match self.from.try_recv() {
                Ok(ToWorker::Client(bytes)) => return Ok(Some(bytes)),
                Ok(ToWorker::Sent(taken)) => self.taken = taken,
                Ok(ToWorker::Detach) => return Err(Stop::Dropped),
                Ok(ToWorker::Init(_) | ToWorker::Start { .. } | ToWorker::Resume { .. }) => {
                    return Err(Stop::Failed("the server began a connection inside another".to_string()));
                }
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => return Err(Stop::Failed("the server is gone".to_string())),
            }
        }
    }

    fn queue(&mut self, bytes: Vec<u8>) {
        self.outbox.push_back(bytes);
    }

    fn is_idle(&self) -> bool {
        self.outbox.is_empty() && self.taken == self.sent
    }

    /// Writes what is queued, and waits when the pipe is full: the supervisor reads it as the client takes it.
    fn service(&mut self) -> Result<(), Stop> {
        while let Some(bytes) = self.outbox.pop_front() {
            pipe::write(&mut self.to, &FromWorker::Message(bytes)).map_err(|e| Stop::Failed(e.to_string()))?;
            self.sent += 1;
        }
        Ok(())
    }

    fn alive(&mut self) -> Result<(), Stop> {
        if self.said_alive.elapsed() >= ALIVE_EVERY {
            self.said_alive = Instant::now();
            pipe::write(&mut self.to, &FromWorker::Alive).map_err(|e| Stop::Failed(e.to_string()))?;
        }
        Ok(())
    }

    fn wait(&mut self, until: Option<Instant>) {
        let alive = ALIVE_EVERY.saturating_sub(self.said_alive.elapsed());
        let limit = until.map_or(alive, |until| alive.min(until.saturating_duration_since(Instant::now())));
        self.waiter.wait(None, limit);
    }

    fn refuse(&mut self, reason: &str) {
        self.refusal = Some(reason.to_string());
    }
}

/// Takes stdin and stdout for this process's own use. The app may print, read its input or start a process, so what those
/// names stand for from now on is not the pipes: output goes to stderr, there is no input, and no child inherits them.
#[cfg(windows)]
fn take_pipes() -> io::Result<(File, File)> {
    use std::os::windows::io::FromRawHandle;
    use windows::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT};
    use windows::Win32::System::Console::{
        GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    // SAFETY: the two handles are this process's own, and once replaced nothing else names them, so each file owns its handle.
    unsafe {
        let stdin = GetStdHandle(STD_INPUT_HANDLE)?;
        let stdout = GetStdHandle(STD_OUTPUT_HANDLE)?;
        for pipe in [stdin, stdout] {
            if pipe.0.is_null() {
                return Err(io::Error::other("this process was not started by a server"));
            }
            SetHandleInformation(pipe, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
        }
        SetStdHandle(STD_INPUT_HANDLE, HANDLE::default())?;
        SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE).unwrap_or_default())?;
        Ok((File::from_raw_handle(stdin.0), File::from_raw_handle(stdout.0)))
    }
}

#[cfg(unix)]
fn take_pipes() -> io::Result<(File, File)> {
    use std::os::fd::{AsFd, AsRawFd};

    extern "C" {
        fn dup2(from: i32, to: i32) -> i32;
    }
    // The copies are closed in a child, as every descriptor std makes is.
    let stdin = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let stdout = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let null = File::open("/dev/null")?;
    // SAFETY: both sources are open, and 0 and 1 are only made to name them.
    if unsafe { dup2(null.as_raw_fd(), 0) < 0 || dup2(2, 1) < 0 } {
        return Err(io::Error::last_os_error());
    }
    Ok((stdin, stdout))
}
