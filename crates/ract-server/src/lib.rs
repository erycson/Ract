//! Serves a Ract app to clients over WebSocket (steps 3 and 4 of `core/docs/REMOTE.md`). The app runs with no window: each
//! connection gets its own `Session`, whose screen goes to the client and whose input comes back. The screen goes as its
//! tree by default, or as the frames to draw (`Options::pointer`).
//!
//! Where a session runs is `Options::isolation`. With `Process`, the default, each one has a process of its own (`worker`),
//! and this process runs no JS: it holds the connections and relays the messages (`supervisor`, and `pipe` for what the two
//! say to each other). An app that aborts, runs out of memory or loops touches its own session only. With `Thread` the
//! session runs on its connection's thread in this process, which costs less memory and isolates nothing.
//!
//! On Windows each session's process also runs in a sandbox (`Options::sandbox`), an AppContainer of its own, so that native
//! code that is compromised there, in the engine or in a library it decodes with, does not have what the server has. The
//! process can read the app's folders, what Windows lets every AppContainer read and much of the registry, can write to its session's profile only,
//! and can reach the internet. The server's credentials and key, the files of its user, the other sessions, the server itself
//! and the machine's own services are out of its reach. `sandbox` says exactly what is given, and what that leaves on the
//! system. It does not protect from a hole in Windows itself.
//!
//! Without the sandbox, on other systems or when it is turned off, a process for each session isolates faults and resources
//! only. It runs as the server's user, with its access to files, the network and other processes, and an app that is not
//! trusted needs a sandbox around the server, or around `Options::worker`, that this crate does not give.
//!
//! A session outlives its connection. When the connection drops, the session waits for `park_for`, and a client
//! that presents the session's token on a new connection gets it back: its state, and the input it had sent, which does not
//! run twice. A token resumes one live connection only. At most `max_parked` sessions wait at once, so memory stays bounded:
//! when the places are full, the session that has waited longest is forgotten to make room for the one that just dropped.
//! A token that is unknown, wrong or expired gets a new session, and the client is told so.
//!
//! A session that ends for a reason of its own, such as an app over a limit, tells its client that reason as it closes the
//! connection. If the client was away, the reason is kept under the session's token for `park_for`, and the client is refused
//! with it when it comes back. With `Options::state_dir` that reason is also kept in a file, so that a server started again
//! still has it. The sessions themselves do not outlive their server: a token of one is unknown to the next.
//!
//! With `Options::tls` the server has a certificate and speaks TLS only. With `Options::auth` a client has to say who it is
//! before it gets anything, and a session is resumed by the user who opened it and by no other; the app reads the name in
//! `ract.user`. A session ends when its credential is withdrawn: the file of credentials no longer has it, or the login service,
//! which is asked again every `auth_recheck`, refuses it. Without `auth`, whoever can connect can run the app. The credentials stay in the server's own process: with
//! `Process` a session's process gets the name alone. An address may have only so many connections that have not said hello,
//! and be refused only so many credentials in a while (`visitors`). That is no reason for a credential that can be guessed:
//! many addresses have as many tries each. `serve` uses the listener it is given; the binary binds 127.0.0.1 unless told
//! otherwise.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use access::{Access, Denied, Lease, WITHDRAWN};
use auth::{hash, Hash};
use pipe::Start;
use ract_dom::session::Session;
use ract_dom::{Fault, JsLimits, STACK_BYTES};
use ract_net::{Heartbeat, Link, NetError, Verdict, Waiter, Waker};
use ract_remote::{
    check_resize, decode, encode, encode_within, version_refusal, AssetPolicy, ClientMsg, Digest, Event, Outgoing,
    PointerMode, Resume, ServerMsg, Token, MAX_FRAME_COMMANDS, PROTOCOL_VERSION, TOKEN_BYTES,
};
use starts::Starts;
use state::{Kept, State};
use supervisor::Pool;
use visitors::{Notice, Pending, Visitors};

mod access;
mod auth;
mod job;
mod login;
mod pipe;
mod profile;
#[cfg(windows)]
mod sandbox;
mod starts;
mod state;
mod supervisor;
mod visitors;
mod worker;

pub use ract_remote::DEFAULT_MAX_ASSET_BYTES;
pub use auth::Auth;
pub use worker::run_worker;

/// The least between two runs of the app's timers and jobs, as the runner's window ticks. They run only when there is one to
/// run (`Session::next_due`), so an app at rest is not run at all.
const TICK: Duration = Duration::from_millis(16);
/// How long a client has to connect, do the WebSocket handshake and send its `Hello`, all together. The limit is total, not per
/// read, so a client that trickles its bytes is cut off at it too.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// The same with TLS, where the client may say nothing for up to 30 s while its system verifies the certificate.
const TLS_HELLO_TIMEOUT: Duration = Duration::from_secs(45);
/// How often the end of a session's process is looked for once its pipe has closed.
const EXIT_LOOK: Duration = Duration::from_millis(1);
/// How long the accept loop waits after an error from `accept`, before it tries again.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
/// The refusals of requests that wait to go out at once. Only a client that makes digests up, or repeats itself, sends such
/// requests, so past this they are dropped with no answer.
const MAX_REFUSALS: usize = 4096;
/// The messages of a client run before the session loop does the rest of its turn. It also does after `TICK` of running
/// them, so a client that sends them faster than the app runs them does not keep the timers, the acks and the frames waiting.
const INPUT_BATCH: usize = 64;

/// The longest a refused client is read after the reason was sent, so that it gets the reason: a socket closed with bytes
/// still unread, or sent to after it closed, is reset, and the reset may overtake it. A client that reads answers the close,
/// which ends the wait at once, so only one that is busy or gone takes this long: as long as a silent one is waited for.
const REFUSAL_DRAIN: Duration = Duration::from_secs(5);
/// The most bytes of a reason that a close frame holds: a control frame has 125, and the code takes two.
const MAX_REFUSAL_BYTES: usize = 123;

/// The messages a client may send per second, when no other limit is given. A person at the keyboard and mouse stays far
/// below it.
pub const DEFAULT_MAX_MESSAGE_RATE: u32 = 2000;
/// How long a client may keep sending over its rate before it is disconnected, when no other time is given.
pub const DEFAULT_FLOOD_PATIENCE: Duration = Duration::from_secs(10);
/// A client that has stayed within its rate for this long has stopped flooding.
const FLOOD_OVER_AFTER: Duration = Duration::from_secs(1);
/// The stack of a connection's thread when the session is in another process, and no JS runs here.
const RELAY_STACK: usize = 1 << 20;

/// How often the login service is asked again about the credential of a connected client, when no time is given.
pub const DEFAULT_AUTH_RECHECK: Duration = Duration::from_secs(300);
/// The clients served at once when no limit is given.
pub const DEFAULT_MAX_CONNECTIONS: usize = 4;
/// The connections of one address that may be without their hello at once, when no limit is given.
pub const DEFAULT_PENDING_PER_IP: usize = 2;
/// The credentials of one address that may be refused in `DEFAULT_FAILURE_WINDOW`, when no limit is given.
pub const DEFAULT_AUTH_FAILURES_PER_IP: usize = 10;
/// How long a refused credential counts against its address, when no time is given.
pub const DEFAULT_FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// How long a dropped session is kept for its client when no time is given.
pub const DEFAULT_PARK_FOR: Duration = Duration::from_secs(180);
/// The dropped sessions kept at once when no limit is given. Each one holds its app's memory, so the limit is kept low.
pub const DEFAULT_MAX_PARKED: usize = 4;

/// The session processes kept ready when no number is given.
pub const DEFAULT_SPARE_WORKERS: usize = 1;
/// The memory a session's process may commit when no limit is given: over ten times what a real app takes, so that only
/// one that runs away meets it.
pub const DEFAULT_SESSION_MEMORY_BYTES: usize = 1 << 30;
/// How long the app of a session's process may keep its thread before the session ends, when no time is given.
pub const DEFAULT_APP_STALL: Duration = Duration::from_secs(30);
/// The memory the JavaScript of a session may hold when neither it nor the session's memory is given.
pub const DEFAULT_JS_MEMORY_BYTES: u64 = 768 << 20;
/// How long one turn of JavaScript may run, when no time is given.
pub const DEFAULT_JS_TURN: Duration = Duration::from_secs(10);

/// What `--sandbox on` says where there is none.
pub const NO_SANDBOX: &str = "the sandbox of the sessions is not available on this system yet";

/// Where the sessions run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Isolation {
    /// Each in a process of its own, which `Options::worker` starts.
    #[default]
    Process,
    /// Each on its connection's thread, in the server's process. An app that aborts ends the server, and the sessions
    /// share the process's profile.
    Thread,
}

/// The program that runs one session: it has to call `run_worker` at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

impl Default for WorkerCommand {
    /// This same program with `--worker`, as `ract-server` takes it. A program that embeds the server has to call
    /// `run_worker` when it gets that argument, or name another program: `serve` fails in a process that was started as a
    /// worker, so that one that does neither does not start itself without end.
    ///
    /// The program does not get the whole environment of the server: every `RACT_*` variable, and what the system and the
    /// engine need (`PATH`, the temporary and user folders and the like).
    fn default() -> Self {
        // With no path to itself the program is looked up by name, and a failure is reported when a worker starts.
        let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ract-server"));
        Self { program, args: vec![OsString::from("--worker")] }
    }
}

/// The server's certificate chain and its private key, in PEM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    pub certificate: PathBuf,
    pub key: PathBuf,
}

/// How the server is set up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The certificate of the server. With one, a client has to use TLS. The files are read again when they change, and the
    /// connections that are open keep going.
    pub tls: Option<TlsFiles>,
    /// Who may connect.
    pub auth: Auth,
    /// Lets a server with `auth` and without `tls` listen on an address other than loopback, for one whose TLS ends at a proxy
    /// in front of it. Without that proxy the credentials cross the network for anyone to read.
    pub auth_over_plain: bool,
    /// The sessions of one user at once, those that wait for their client among them. When a user has them all, a new one ends
    /// the one of those waiting that has waited longest, and is refused with that reason if none waits. 0 sets no limit. It
    /// needs `auth`.
    pub sessions_per_user: usize,
    /// How often the files of the server's certificate and of its credentials are looked at for a change, at most. They are
    /// looked at when a client connects, and the file of credentials while there is a session that it opened, with a client or
    /// waiting for one: a session whose credential is no longer in it ends.
    pub reload_every: Duration,
    /// How often `Auth::Url` is asked again about the credential of a client that is connected. The session ends when the
    /// service refuses it, and goes on when the service does not work. The credential is kept in memory for that until the
    /// client is gone. A session that waits for its client is not asked about: the client shows its credential when it comes
    /// back. 0 asks only when a client connects.
    pub auth_recheck: Duration,
    /// How long a client has for the handshakes and its hello, all together. `None` is 10 s, or 45 s with `tls`: the client may
    /// say nothing for up to 30 s while its system verifies the certificate.
    pub hello_timeout: Option<Duration>,
    /// Live connections served at once. A connection over the limit is closed before its handshake.
    pub max_connections: usize,
    /// The sessions that start at once, at least 1. A client past them waits for its turn, which is kept for it while it stays.
    /// `None` is as many as there are processors for the server, and at least 2: more of them would only make all take longer.
    pub starts_at_once: Option<usize>,
    /// The connections of one address that may be without their hello at once: one over the limit is closed before its
    /// handshake. The addresses of an IPv6 /64 count as one, here and below, but for link-local ones (`fe80::`), which count one
    /// by one. All clients behind one proxy or NAT count as one.
    /// 0 sets no limit.
    pub pending_per_ip: usize,
    /// The credentials of one address that may be refused within `failure_window`. When it has had as many, its new
    /// connections are closed before their handshake until none has been refused for that long. The sessions it has go on,
    /// and a credential that is taken in between does not start the count again. 0 sets no limit.
    pub auth_failures_per_ip: usize,
    /// How long a refused credential counts. The log also says a thing of one address, that it is refused or that its
    /// handshake failed, once in this time.
    pub failure_window: Duration,
    /// How long a dropped session waits for its client to come back. Also how long the reason a session ended for is kept for a
    /// client that has not heard it.
    pub park_for: Duration,
    /// Dropped sessions waiting at once. 0 turns resuming off: a dropped session ends at once. When the places are full, the
    /// session that has waited longest is forgotten to make room.
    pub max_parked: usize,
    /// The ping and silence limits that tell a vanished client from a slow one.
    pub heartbeat: Heartbeat,
    /// How the input reaches the server, and what the client is sent: `Tree` (the default), `Events` or `Stream`. Told to each
    /// client in its Welcome.
    pub pointer: PointerMode,
    /// Where each client gets the files of the app: the server (the default), its own folder, or a URL (see `AssetPolicy`).
    pub assets: AssetPolicy,
    /// The largest file or message sent to a client, in pieces when it does not fit in one. A file over it is answered as
    /// unavailable; a frame over it ends the session with that reason.
    pub max_asset_bytes: usize,
    /// The messages per second read from a client on one connection, with bursts of twice that. What is over the rate waits
    /// in the socket, which slows the client down.
    pub max_message_rate: u32,
    /// How long a client may keep its allowance used up before it is disconnected with that reason.
    pub flood_patience: Duration,
    /// Where the sessions run. The options below are for `Isolation::Process` only, unless they say otherwise.
    pub isolation: Isolation,
    /// Whether each session's process runs in a sandbox (see the documentation of the crate). On by default on Windows, and an
    /// error on other systems, which have none yet. A sandbox that cannot be set up is an error of `serve`, and so are a file of
    /// credentials, a key or a `state_dir` that a session could read. The sessions get no access to a folder above the app's.
    /// A process in it starts in its profile's folder, so the paths in `worker` have to be absolute. The app reaches no service of this
    /// machine or of its private network.
    pub sandbox: bool,
    /// The program of a session's process.
    pub worker: WorkerCommand,
    /// Processes started ahead of the clients that will need them, so that a client does not wait for one to start.
    pub spare_workers: usize,
    /// The memory a session's process may commit, in bytes. The session of one that asks for more ends, and its client is
    /// told. What its app starts is held to the same, and all of it together to twice as much. 0 sets no limit. Enforced on
    /// Windows only.
    pub session_memory_bytes: usize,
    /// How long the app of a session's process may run without returning, as in a loop that does not end, before the session
    /// ends and its client is told. It counts while the session waits for its client too. Under 3 s is taken as 3 s, and
    /// an app that is starting has at least 2 minutes, as long as `ract-client` waits for it. 0 sets no limit. With
    /// `Isolation::Thread` nothing ends such an app once it has started, and this only bounds `js_turn`. It counts by the clock, so on a machine
    /// too busy to run the app it ends one whose turn has used little of its `js_turn`.
    pub app_stall: Duration,
    /// The memory the QuickJS heap of a session may hold, in bytes, and that of each Web Worker it starts. The session of an
    /// app that asks for more ends with that reason. `None` is three quarters of `session_memory_bytes`, or
    /// `DEFAULT_JS_MEMORY_BYTES` with no session limit; 0 sets no limit. What Rust allocates for the app (images, audio,
    /// canvas, fetch bodies, layout), WebAssembly memory and SharedArrayBuffer memory are not counted. For both isolations.
    pub js_memory_bytes: Option<u64>,
    /// How long one turn of JavaScript (an event, a tick of timers, a render) may run before it is interrupted and the
    /// session ends with that reason. It is the processor time of the thread that runs the turn, measured there, so in the
    /// session's process if it has one: what the turn waits for a processor is not counted. A turn is also over once it has
    /// lasted ten times as long by the clock, for one that is blocked; in a session's process `app_stall` may come first,
    /// and it is never before `js_turn`. A Web Worker has turns of its own, and only the worker ends. `None` is
    /// `DEFAULT_JS_TURN`, or less when `app_stall` is as short; 0 sets no limit. A given time must be under `app_stall`.
    /// For both isolations.
    pub js_turn: Option<Duration>,
    /// Environment variables of the server that a session's process is given too, by their exact names. With
    /// `Isolation::Thread` the app sees the server's environment as it is.
    pub pass_env: Vec<String>,
    /// The folder that holds the profile of each session (its `localStorage` and IndexedDB), which is deleted with it.
    pub profile_root: PathBuf,
    /// A folder where the server keeps why sessions ended whose clients have not been told, so that one that is started again
    /// can still tell them. For one server at a time. For both isolations. `None` keeps them in memory only.
    pub state_dir: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            tls: None,
            auth: Auth::None,
            auth_over_plain: false,
            sessions_per_user: 0,
            reload_every: access::DEFAULT_RELOAD_EVERY,
            auth_recheck: DEFAULT_AUTH_RECHECK,
            hello_timeout: None,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            starts_at_once: None,
            pending_per_ip: DEFAULT_PENDING_PER_IP,
            auth_failures_per_ip: DEFAULT_AUTH_FAILURES_PER_IP,
            failure_window: DEFAULT_FAILURE_WINDOW,
            park_for: DEFAULT_PARK_FOR,
            max_parked: DEFAULT_MAX_PARKED,
            heartbeat: Heartbeat::default(),
            pointer: PointerMode::default(),
            assets: AssetPolicy::default(),
            max_asset_bytes: DEFAULT_MAX_ASSET_BYTES,
            max_message_rate: DEFAULT_MAX_MESSAGE_RATE,
            flood_patience: DEFAULT_FLOOD_PATIENCE,
            isolation: Isolation::default(),
            sandbox: cfg!(windows),
            worker: WorkerCommand::default(),
            spare_workers: DEFAULT_SPARE_WORKERS,
            session_memory_bytes: DEFAULT_SESSION_MEMORY_BYTES,
            app_stall: DEFAULT_APP_STALL,
            js_memory_bytes: None,
            js_turn: None,
            pass_env: Vec::new(),
            profile_root: profile::default_root(),
            state_dir: None,
        }
    }
}

impl Options {
    /// Why a server with these options is not to listen on `addr`, if it is not. `serve` fails with the same.
    pub fn check_address(&self, addr: SocketAddr) -> Result<(), String> {
        if self.auth == Auth::None && self.sessions_per_user != 0 {
            return Err("--sessions-per-user needs to know the users: --auth-tokens or --auth-url".to_string());
        }
        if self.auth != Auth::None && self.tls.is_none() && !self.auth_over_plain && !addr.ip().to_canonical().is_loopback() {
            return Err(format!(
                "on {addr} the credentials of the clients would cross the network unprotected: give the server a certificate \
                 (--tls-cert and --tls-key), or --auth-over-plain if a proxy in front of it has the TLS"
            ));
        }
        Ok(())
    }

    /// The most reasons of ended sessions that are kept.
    fn max_ended(&self) -> usize {
        self.max_parked.max(MIN_ENDED)
    }

    /// How long a client has from its connection to its hello.
    fn hello_time(&self) -> Duration {
        self.hello_timeout.unwrap_or(if self.tls.is_some() { TLS_HELLO_TIMEOUT } else { HELLO_TIMEOUT })
    }

    /// The limits of each session's JavaScript, or why the options cannot be used.
    pub fn js_limits(&self) -> Result<JsLimits, String> {
        for name in &self.pass_env {
            if name.is_empty() || name.contains(['=', '*', '?', '\0']) {
                return Err(format!("`{name}` is not the name of one environment variable"));
            }
        }
        // A process at its limit is ended without a word, so the heap's limit must be under it to say anything.
        let session = self.session_memory_bytes as u64;
        if let Some(js) = self.js_memory_bytes {
            if self.isolation == Isolation::Process && session != 0 && js >= session {
                return Err(format!(
                    "the JavaScript memory limit ({} MiB) must be under the session memory limit ({} MiB)",
                    js >> 20,
                    session >> 20
                ));
            }
        }
        let memory_bytes = self.js_memory_bytes.unwrap_or(match self.session_memory_bytes as u64 {
            0 => DEFAULT_JS_MEMORY_BYTES,
            session => session / 4 * 3,
        });
        // The watchdog of a session's process must not end it before the app is told. A session in a thread has none, and is
        // held to the same, so that the options mean one thing wherever it runs.
        let stall = (!self.app_stall.is_zero()).then(|| self.app_stall.max(supervisor::MIN_APP_STALL));
        let turn = match (self.js_turn, stall) {
            (Some(turn), Some(stall)) if turn >= stall => {
                return Err(format!(
                    "the JavaScript turn limit ({} s) must be under the app stall time ({} s)",
                    turn.as_secs(),
                    stall.as_secs()
                ));
            }
            (Some(turn), _) => turn,
            (None, Some(stall)) => DEFAULT_JS_TURN.min(stall - Duration::from_secs(1)),
            (None, None) => DEFAULT_JS_TURN,
        };
        Ok(JsLimits { memory_bytes, turn })
    }
}

/// An app as the runner loads it: its CSS, its JS, and the file name it is compiled under.
#[derive(Debug, Clone)]
pub struct AppSpec {
    pub css: String,
    pub source: String,
    pub filename: String,
}

/// Reads an app folder as the runner reads its inputs: `bundle.css` and `bundle.js`, with the styles of the page's
/// `index.html` first, and the file named by `RACT_PRELOAD` in front of the JS. A file that is named but unreadable is an
/// error, where the runner would carry on without it.
pub fn load_app(dir: &Path) -> Result<AppSpec, String> {
    let css_path = dir.join("bundle.css");
    let js_path = dir.join("bundle.js");
    let mut css = read(&css_path)?;
    if let Ok(html) = std::fs::read_to_string(dir.join("index.html")) {
        css.insert_str(0, &ract_dom::inline_styles(&html));
    }
    let js = read(&js_path)?;
    let source = match std::env::var_os("RACT_PRELOAD") {
        Some(path) => format!("{}\n{js}", read(Path::new(&path))?),
        None => js,
    };
    Ok(AppSpec { css, source, filename: "app.js".to_string() })
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// What runs the sessions of new connections.
enum Runner {
    Process(Pool),
    Thread(AppSpec),
}

/// Accepts connections for as long as the server runs. Each runs on its own thread. A connection beyond `max_connections` is
/// closed at once, before its handshake, and so is one of an address that is over its own limits. An error from `accept` is logged, and the loop goes on after a short pause, so a
/// listener that fails for a moment does not end the server.
pub fn serve(listener: TcpListener, app: AppSpec, options: Options) -> io::Result<()> {
    options.check_address(listener.local_addr()?).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    serve_from(|| listener.accept(), app, options)
}

/// The accept loop of `serve`, which takes its connections from `accept`.
fn serve_from(
    mut accept: impl FnMut() -> io::Result<(TcpStream, SocketAddr)>,
    app: AppSpec,
    options: Options,
) -> io::Result<()> {
    let invalid = |e| io::Error::new(io::ErrorKind::InvalidInput, e);
    options.js_limits().map_err(invalid)?;
    let access = Access::new(&options).map_err(invalid)?;
    if let Some(tls) = access.tls() {
        eprintln!("ract-server: the SHA-256 of the certificate is {}", tls.fingerprint());
    }
    for name in options.pass_env.iter().filter(|name| std::env::var_os(name).is_none()) {
        eprintln!("ract-server: --pass-env {name}: the server's environment has no such variable");
    }
    let limit = options.max_connections;
    let stack = match options.isolation {
        Isolation::Process => RELAY_STACK,
        Isolation::Thread => STACK_BYTES,
    };
    let visitors = Visitors::new(&options);
    let shared = Arc::new(Shared::new(options, access)?);
    let runner = Arc::new(match shared.options.isolation {
        Isolation::Process => Runner::Process(Pool::start(&app, &shared.options)?),
        Isolation::Thread => Runner::Thread(app),
    });
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        let (stream, peer) = match accept() {
            Ok(accepted) => accepted,
            Err(e) => {
                eprintln!("ract-server: accept failed: {e}");
                thread::sleep(ACCEPT_PAUSE);
                continue;
            }
        };
        let now = Instant::now();
        let pending = match visitors.admit(peer, now) {
            Ok(pending) => pending,
            Err(say) => {
                if let Some(line) = say {
                    eprintln!("ract-server: {line}");
                }
                continue;
            }
        };
        shared.access.refresh();
        if active.load(Ordering::SeqCst) >= limit {
            if pending.first(Notice::Full, now) {
                eprintln!("ract-server: {peer} refused, {limit} connections are open");
            }
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let slot = Slot(Arc::clone(&active));
        let runner = Arc::clone(&runner);
        let shared = Arc::clone(&shared);
        let spawned = thread::Builder::new().stack_size(stack).spawn(move || {
            let greeted = match greet(stream, &shared, &pending) {
                Ok(greeted) => greeted,
                Err((notice, e)) => {
                    if pending.first(notice, Instant::now()) {
                        eprintln!("ract-server: {peer}: {e}");
                    }
                    return;
                }
            };
            drop(pending);
            if let Err(e) = run_connection(greeted, &runner, &shared, slot) {
                eprintln!("ract-server: {peer}: {e}");
            }
        });
        if let Err(e) = spawned {
            eprintln!("ract-server: {peer}: no thread for the connection: {e}");
        }
    }
}

/// Holds one of the connection slots, given back when the connection ends or the session parks.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A connection handed to the parked session it resumes: the link, the slot it holds, and the largest file or message its
/// client takes, and what is held of its credential.
type Handoff = (Link, Slot, usize, Lease);

/// What a session's token is in the table.
enum Entry {
    /// A session with a connection.
    Live,
    /// A session waiting for its client. The thread that owns the session receives the client's connection on the other
    /// end of this channel. The number is the order in which it parked: the smallest has waited longest.
    Parked(mpsc::Sender<Handoff>, u64),
}

/// What a token presented on a new connection found, when it did not resume.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    /// No session has this token: it never existed, it is wrong, or it expired.
    Unknown,
    /// The session has a connection already, so the token cannot resume a second one.
    Live,
    /// The session ended for this reason, and its client has not been told.
    Ended(String),
}

/// A session, and the user who opened it: "" without authentication.
struct Held {
    user: String,
    entry: Entry,
}

/// Why a session ended that could not tell its client.
struct Ended {
    user: String,
    reason: String,
    /// Until when it is kept: by this process's clock, and by the system's for `State`. None is a time past what a clock counts
    /// to, which does not come.
    until: Option<Instant>,
    expires: Option<SystemTime>,
    /// The order in which they came: the smallest is the oldest.
    order: u64,
}

impl Ended {
    fn is_over(&self) -> bool {
        self.until.is_some_and(|until| Instant::now() >= until)
    }
}

/// A time since 1970 that is past any use, and that every system can hold.
const FAR: Duration = Duration::from_secs(1 << 33);
/// The least number of `Ended` that are kept, whatever `Options::max_parked`: they are small.
const MIN_ENDED: usize = 64;

#[derive(Default)]
struct Table {
    sessions: HashMap<Vec<u8>, Held>,
    /// How many entries are `Parked`.
    parked: usize,
    /// How many sessions have parked so far, which numbers each parking.
    parks: u64,
    /// By the SHA-256 of the tokens of their sessions, which are no longer in `sessions`.
    ended: HashMap<Hash, Ended>,
    /// How many of them there have been.
    ends: u64,
}

impl Table {
    /// Adds to `ended`, which holds no more than `most`: those that are over are dropped here, and then the oldest.
    fn keep_ended(&mut self, session: Hash, mut new: Ended, most: usize) {
        self.ended.retain(|_, ended| !ended.is_over());
        if self.ended.len() >= most {
            let oldest = self.ended.iter().min_by_key(|(_, ended)| ended.order).map(|(session, _)| *session);
            oldest.map(|session| self.ended.remove(&session));
        }
        self.ends += 1;
        new.order = self.ends;
        self.ended.insert(session, new);
    }

    /// Forgets the parked session that has waited longest, of all or of one user. Its owner sees its channel close, and ends.
    /// Returns whether there was one.
    fn forget_oldest_parked(&mut self, of: Option<&str>) -> bool {
        let oldest = self
            .sessions
            .iter()
            .filter(|(_, held)| of.is_none_or(|user| held.user == user))
            .filter_map(|(token, held)| match &held.entry {
                Entry::Parked(_, order) => Some((*order, token.clone())),
                Entry::Live => None,
            })
            .min();
        let Some((_, token)) = oldest else {
            return false;
        };
        self.sessions.remove(&token);
        self.parked -= 1;
        true
    }
}

/// The sessions of the server, shared by every connection.
struct Shared {
    table: Mutex<Table>,
    options: Options,
    access: Arc<Access>,
    starts: Starts,
    /// Locked before `table` by whoever needs both.
    state: Option<Mutex<State>>,
}

impl Shared {
    fn new(options: Options, access: Access) -> io::Result<Self> {
        let mut table = Table::default();
        let state = match &options.state_dir {
            None => None,
            Some(dir) => {
                let (state, kept) = State::open(dir)?;
                let now = SystemTime::now();
                for Kept { session, user, reason, expires } in kept {
                    // No longer than one that ends now, whatever became of the clock or of `park_for` meanwhile.
                    let left = expires.duration_since(now).unwrap_or_default().min(options.park_for);
                    let ended = Ended { user, reason, until: Instant::now().checked_add(left), expires: now.checked_add(left), order: 0 };
                    table.keep_ended(session, ended, options.max_ended());
                }
                Some(Mutex::new(state))
            }
        };
        let starts = Starts::new(options.starts_at_once);
        Ok(Self { table: Mutex::new(table), options, access: Arc::new(access), starts, state })
    }

    /// Writes down why sessions ended, for the next server. What is written is what is true once the file is this thread's.
    fn save_ended(&self) {
        let Some(state) = &self.state else {
            return;
        };
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut kept: Vec<_> = {
            let table = self.table();
            let lasting = table.ended.iter().filter(|(_, ended)| !ended.is_over());
            let kept = |(session, ended): (&Hash, &Ended)| {
                // One with no end is kept for as long as a file can say.
                let expires = ended.expires.unwrap_or(SystemTime::UNIX_EPOCH + FAR);
                let Ended { user, reason, .. } = ended;
                (ended.order, Kept { session: *session, user: user.clone(), reason: reason.clone(), expires })
            };
            lasting.map(kept).collect()
        };
        kept.sort_by_key(|(order, _)| *order);
        state.write(&kept.into_iter().map(|(_, kept)| kept).collect::<Vec<_>>());
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a new session of `user`, which has a connection, until what is returned is dropped. None if the user has as many
    /// sessions as they may, all with a client. The user's sessions are counted and the new one recorded under one lock, so
    /// that two that start at once are both counted.
    fn insert_live(&self, token: &[u8], user: &str) -> Option<Forget<'_>> {
        let mut table = self.table();
        let limit = self.options.sessions_per_user;
        if limit != 0 {
            while table.sessions.values().filter(|held| held.user == user).count() >= limit {
                if !table.forget_oldest_parked(Some(user)) {
                    return None;
                }
            }
        }
        table.sessions.insert(token.to_vec(), Held { user: user.to_string(), entry: Entry::Live });
        Some(Forget(self, token.to_vec()))
    }

    /// Keeps the reason that the session with `token` ended for, which its client was not told. Called before the session is
    /// forgotten, so that a client that comes back finds the one or the other. Those kept too long are dropped here, and the
    /// oldest when they are too many.
    fn bury(&self, token: &[u8], reason: &str) {
        {
            let mut table = self.table();
            let Some(user) = table.sessions.get(token).map(|held| held.user.clone()) else {
                return;
            };
            let reason = clip(reason, MAX_REFUSAL_BYTES).to_string();
            let kept_for = self.options.park_for;
            let (until, expires) = (Instant::now().checked_add(kept_for), SystemTime::now().checked_add(kept_for));
            table.keep_ended(hash(token), Ended { user, reason, until, expires, order: 0 }, self.options.max_ended());
        }
        self.save_ended();
    }

    /// Why the session with `token` ended, if it was one of `user` and its client was not told.
    fn why_ended(&self, token: &[u8], user: &str) -> Option<String> {
        let table = self.table();
        let ended = table.ended.get(&hash(token))?;
        (ended.user == user && !ended.is_over()).then(|| ended.reason.clone())
    }

    /// Forgets why a session ended, once its client was told.
    fn told(&self, token: &[u8]) {
        self.table().ended.remove(&hash(token));
        self.save_ended();
    }

    /// Gives a connection of `user` to the parked session with `token`. Otherwise the handoff comes back with why. The session
    /// of another user is not found, so that nobody learns that it exists or did.
    fn resume(&self, token: &[u8], user: &str, handoff: Handoff) -> Result<(), (Handoff, Found)> {
        let mut table = self.table();
        let Table { sessions, parked, .. } = &mut *table;
        let Some(Held { entry, .. }) = sessions.get_mut(token).filter(|held| held.user == user) else {
            drop(table);
            return Err((handoff, self.why_ended(token, user).map_or(Found::Unknown, Found::Ended)));
        };
        let tx = match entry {
            Entry::Live => return Err((handoff, Found::Live)),
            Entry::Parked(tx, _) => tx.clone(),
        };
        match tx.send(handoff) {
            Ok(()) => {
                *entry = Entry::Live;
                *parked -= 1;
                Ok(())
            }
            // The owner is gone, so the session is gone too.
            Err(mpsc::SendError(handoff)) => Err((handoff, Found::Unknown)),
        }
    }

    /// Makes a session wait for its client, which the owner receives on the returned channel. When the waiting places are full,
    /// the session that has waited longest is forgotten to make room. None if resuming is off: the session is then forgotten.
    fn park(&self, token: &[u8]) -> Option<mpsc::Receiver<Handoff>> {
        let mut table = self.table();
        if self.options.max_parked == 0 {
            table.sessions.remove(token);
            return None;
        }
        if table.parked >= self.options.max_parked {
            table.forget_oldest_parked(None);
        }
        table.parks += 1;
        let order = table.parks;
        let Some(held) = table.sessions.get_mut(token) else {
            return None;
        };
        let (tx, rx) = mpsc::channel();
        held.entry = Entry::Parked(tx, order);
        table.parked += 1;
        Some(rx)
    }

    /// Called when a parked session's wait is over. True if a client came back just in time, so its connection is in the
    /// channel. Otherwise the session is forgotten and its owner ends.
    fn expired(&self, token: &[u8]) -> bool {
        let mut table = self.table();
        let state = match table.sessions.get(token).map(|held| &held.entry) {
            Some(Entry::Live) => Some(true),
            Some(Entry::Parked(..)) => Some(false),
            None => None,
        };
        match state {
            Some(true) => true,
            Some(false) => {
                table.sessions.remove(token);
                table.parked -= 1;
                false
            }
            None => false,
        }
    }

    /// Forgets a session that ended.
    fn forget(&self, token: &[u8]) {
        self.table().sessions.remove(token);
    }
}

/// Forgets a session when dropped. The thread of its first connection, which owns it, holds one, so that no way out of there
/// leaves the token in the table.
struct Forget<'a>(&'a Shared, Vec<u8>);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.forget(&self.1);
    }
}

/// Why a connection stopped being served.
enum Stop {
    /// The connection dropped, so the session may wait for its client.
    Dropped,
    /// The client broke the protocol, so the session ends.
    Failed(String),
}

/// A connection whose client has said hello.
struct Greeted {
    link: Link,
    waiter: Arc<Waiter>,
    /// Who the client is: "" without authentication.
    user: String,
    lease: Lease,
    size: (u32, u32, f32),
    resume: Option<Token>,
    /// The largest file or message sent to this client.
    limit: usize,
}

/// Does the handshakes and takes the client's `Hello`. An error is what the log says of it, and under which notice.
fn greet(stream: TcpStream, shared: &Shared, pending: &Pending) -> Result<Greeted, (Notice, String)> {
    // The handshakes and the Hello share one deadline. Past it the connection is dropped, and so is its slot.
    let tls = shared.access.tls();
    let deadline = Instant::now() + shared.options.hello_time();
    // A client that is nobody ends here, before anything is set aside for it.
    let mut why = None;
    let mut lease = Lease::default();
    let accepted = if shared.access.is_restricted() {
        Link::accept_verified(stream, tls, deadline, |credential| {
            let nobody = || Denied::Nobody("the client sent no credential (HTTP 401)".to_string());
            match credential.ok_or_else(nobody).and_then(|credential| shared.access.user_of(credential, deadline)) {
                Ok(user) => {
                    lease = shared.access.lease(credential.unwrap_or_default(), &user);
                    Verdict::User(user)
                }
                Err(Denied::Nobody(e)) => {
                    // Counted before the client is told, so that what it does next finds it counted.
                    if let Some(line) = pending.unauthorized(Instant::now()) {
                        eprintln!("ract-server: {line}");
                    }
                    pending.settle();
                    why = Some((Notice::Unauthorized, e));
                    Verdict::Nobody
                }
                Err(Denied::Unavailable(e)) => {
                    pending.settle();
                    why = Some((Notice::Unavailable, e));
                    Verdict::Unavailable
                }
            }
        })
    } else {
        Link::accept_with(stream, tls, deadline).map(|link| (link, String::new()))
    };
    let (link, user) = accepted.map_err(|e| why.unwrap_or_else(|| (Notice::Unfinished, e.to_string())))?;
    hello(link, user, lease, deadline, shared.options.max_asset_bytes).map_err(|e| (Notice::Unfinished, e))
}

/// Takes the client's `Hello`, which has to come by `deadline`.
fn hello(mut link: Link, user: String, lease: Lease, deadline: Instant, max_asset: usize) -> Result<Greeted, String> {
    let waiter = Arc::new(Waiter::new().map_err(|e| format!("nothing to wait on: {e}"))?);
    let (width, height, scale, resume, limit) = match first_message(&mut link, &waiter, deadline)? {
        ClientMsg::Hello { version, width, height, scale, resume, max_asset_bytes } => {
            if version != PROTOCOL_VERSION {
                // The client is told this server's version, so it can say which two versions met. Then the connection ends.
                let _ = link.refuse(&version_refusal(PROTOCOL_VERSION));
                return Err(format!("protocol version {version}, this server speaks {PROTOCOL_VERSION}"));
            }
            // What goes to this client is within both limits.
            let limit = usize::try_from(max_asset_bytes).unwrap_or(usize::MAX).min(max_asset);
            (width, height, scale, resume, limit)
        }
        ClientMsg::Input(_) => return Err("input before the Hello".to_string()),
        ClientMsg::Want { .. } => return Err("an asset request before the Hello".to_string()),
        ClientMsg::Act(_) => return Err("an act before the Hello".to_string()),
    };
    check_resize(width, height, scale).map_err(|e| e.to_string())?;
    Ok(Greeted { link, waiter, user, lease, size: (width, height, scale), resume, limit })
}

/// Runs a connection from its client's `Hello` on, with either a new session or the parked one the token names.
fn run_connection(greeted: Greeted, runner: &Runner, shared: &Shared, mut slot: Slot) -> Result<(), String> {
    let Greeted { mut link, waiter, user, mut lease, size: (width, height, scale), resume, limit } = greeted;
    let mut kind = Resume::New;
    if let Some(Token(token)) = resume {
        // A token that does not resume is an expired session, which the client is told of and gets a new one for.
        kind = Resume::Expired;
        if token.len() == TOKEN_BYTES {
            match shared.resume(&token, &user, (link, slot, limit, lease)) {
                Ok(()) => return Ok(()),
                // The connection is dropped here, which closes it: the client tries again after a while.
                Err((_, Found::Live)) => return Err("the session is in use by another connection".to_string()),
                // The reason is kept until the client has it for certain: it asks again if this connection drops too.
                Err(((mut link, _slot, ..), Found::Ended(reason))) => {
                    if refuse_and_drain(&mut link, &reason) {
                        shared.told(&token);
                    }
                    return Err("the session has ended, and the client is told why".to_string());
                }
                Err(((back_link, back_slot, _, back_lease), Found::Unknown)) => {
                    link = back_link;
                    slot = back_slot;
                    lease = back_lease;
                }
            }
        }
    }

    // At once, so that a client whose app has to wait, or starts slowly, hears that the server is there. A client that has left
    // already takes no session from anyone.
    let heartbeat = shared.options.heartbeat;
    let left = |why| format!("the client left before its app started: {why}");
    link.keep_alive(Heartbeat { every: Duration::ZERO, ..heartbeat }).map_err(|e| left(e.to_string()))?;
    tend(&mut link, heartbeat).map_err(left)?;
    let token = new_token()?;
    // Before a process is taken for it. The client learns the token with the welcome, so nobody asks for the session until then.
    let Some(_forget) = shared.insert_live(&token, &user) else {
        refuse_and_drain(&mut link, "this user has as many sessions open as one may have");
        return Err(format!("the user has {} sessions, which is the limit", shared.options.sessions_per_user));
    };
    let mut turn = shared.starts.wait(waiter.waker());
    loop {
        tend(&mut link, heartbeat).map_err(left)?;
        if turn.has_come() {
            break;
        }
        waiter.wait(Some((&link, true)), link.next_beat(heartbeat, true));
    }
    let app = match runner {
        Runner::Process(pool) => {
            let start = Start { token: token.clone(), resume: kind, width, height, scale, user };
            return supervisor::own((link, slot, limit, lease), pool, start, turn, shared);
        }
        Runner::Thread(app) => app,
    };
    // Said as the supervisor says it, so that the log tells where each session runs.
    eprintln!("ract-server: a session starts in process {}", std::process::id());
    // The app starts and draws its first frame before the welcome, which may take long.
    let waker = waiter.waker();
    ract_dom::on_work(move || waker.wake());
    // One that is given up stops at once, or as soon as a call of the app to the system returns, and what it is given up for
    // does not depend on it: its place is for the next client from then on.
    let stop = Arc::new(AtomicBool::new(false));
    ract_dom::stop_with(Arc::clone(&stop));
    let overdue = Overdue {
        after: supervisor::stall_limit(shared.options.app_stall, false),
        give_up: move || {
            stop.store(true, Ordering::Relaxed);
            drop(turn);
        },
    };
    let started = while_starting(&mut link, &waiter, heartbeat, thread::Builder::new(), overdue, || -> Result<_, String> {
        let limits = shared.options.js_limits()?;
        let mut session = Session::with_limits(&app.css, &app.source, &app.filename, width, height, scale, limits, &user)?;
        session.set_pointer_mode(shared.options.pointer);
        session.set_assets(shared.options.assets.clone());
        let first = first_screen(&mut session);
        match session.fault() {
            Some(fault) => Err(fault.message().to_string()),
            None => Ok((session, first)),
        }
    });
    // A client that left while the app started never got a token, so its session could not be resumed: it ends here.
    let (session, first) = match started {
        (value, None) => value.inspect_err(|error| {
            // Why it did not start is told only when it is the app's limit: other errors may name the server's files.
            if Fault::from_message(error).is_some() {
                refuse_and_drain(&mut link, error);
            }
        })?,
        (_, Some(why)) => return Err(why),
    };
    own((link, slot, limit, lease), waiter, session, first, token, kind, shared)
}

/// Keeps a connection whose session has not started: it pings, so that the client knows the server is alive, and it notices a
/// client that gives up, which is the error. A client says nothing between its Hello and the welcome.
fn tend(link: &mut Link, heartbeat: Heartbeat) -> Result<(), String> {
    if link.recv().map_err(|e| e.to_string())?.is_some() {
        return Err("a message before the welcome".to_string());
    }
    link.service().and_then(|()| link.keep_alive(heartbeat)).map_err(|e| e.to_string())?;
    if link.unanswered_for() >= heartbeat.silence {
        return Err("no answer".to_string());
    }
    Ok(())
}

/// When a start is given up though its client waits, and what is done as it is, for that or because the client left.
struct Overdue<G> {
    /// Zero is never.
    after: Duration,
    /// Called while the start still runs. Dropped if the start ends first.
    give_up: G,
}

/// Runs `start` on this thread, which a session is pinned to, while another tends the connection (see `tend`).
/// Returns why it was given up, if it was.
fn while_starting<T>(
    link: &mut Link,
    waiter: &Waiter,
    heartbeat: Heartbeat,
    keeper: thread::Builder,
    overdue: Overdue<impl FnOnce() + Send>,
    start: impl FnOnce() -> T,
) -> (T, Option<String>) {
    /// Ends the keeper however `start` ends, a panic included.
    struct Done<'a>(&'a AtomicBool, Waker);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
            self.1.wake();
        }
    }

    let done = AtomicBool::new(false);
    let Overdue { after, give_up } = overdue;
    let began = Instant::now();
    thread::scope(|scope| {
        let done = &done;
        let keeper = keeper.spawn_scoped(scope, move || {
            loop {
                // Looked at before the client is, so that one that left as the start ended has left.
                let done = done.load(Ordering::SeqCst);
                if let Err(why) = tend(link, heartbeat) {
                    give_up();
                    return Some(format!("the client left while the app started: {why}"));
                }
                if done {
                    return None;
                }
                let mut nap = link.next_beat(heartbeat, true);
                if !after.is_zero() {
                    let left = after.saturating_sub(began.elapsed());
                    if left.is_zero() {
                        give_up();
                        refuse_and_drain(link, supervisor::STALLED);
                        return Some(supervisor::STALLED.to_string());
                    }
                    nap = nap.min(left);
                }
                waiter.wait(Some((&*link, true)), nap);
            }
        });
        let finish = Done(done, waiter.waker());
        let value = start();
        drop(finish);
        let left = match keeper {
            Ok(keeper) => keeper.join().unwrap_or_else(|_| Some("the connection's keeper failed".to_string())),
            // With nothing tending it, the connection is not kept.
            Err(e) => Some(format!("no thread to tend the connection: {e}")),
        };
        (value, left)
    })
}

/// Runs a session on this thread for as long as it has a connection or a client that may come back. `link` is its first
/// connection. Returns when the session ends for good.
fn own(
    connection: Handoff,
    waiter: Arc<Waiter>,
    mut session: Session,
    mut first: Vec<ServerMsg>,
    token: Vec<u8>,
    mut kind: Resume,
    shared: &Shared,
) -> Result<(), String> {
    let (link, slot, mut limit, lease) = connection;
    let mut client = Client::new(link, lease, shared, Arc::clone(&waiter));
    let mut slot = Some(slot);
    // The files the session has named to its client, which are the only ones it may ask for. It outlives a connection, as the
    // session does.
    let mut named = HashSet::new();
    loop {
        welcome(&mut client, &mut session, &token, kind, shared.options.pointer)?;
        if let Stop::Failed(e) = serve_session(&mut client, &mut session, &mut named, std::mem::take(&mut first), limit) {
            if let Some(reason) = client.untold.take() {
                shared.bury(&token, &reason);
            }
            return Err(e);
        }
        // The connection is gone: its socket closes now, and it no longer counts against the connection limit while the
        // session waits.
        let mut lease = client.leave();
        drop(slot.take());
        let Some(waiting) = shared.park(&token) else {
            return Ok(());
        };
        // None for a time past what the clock counts to, which does not come.
        let deadline = Instant::now().checked_add(shared.options.park_for);
        let (link, new_slot, new_limit, lease) = loop {
            let left = deadline.map_or(Duration::MAX, |deadline| deadline.saturating_duration_since(Instant::now()));
            match waiting.recv_timeout(left.min(lease.next_look())) {
                Ok(handoff) => break handoff,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if shared.access.withdrawn(&mut lease) {
                shared.bury(&token, WITHDRAWN);
                // A client that came back at this very moment has its connection closed, asks again, and is told.
                shared.expired(&token);
                return Err(format!("a session without a client ended: {WITHDRAWN}"));
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                match shared.expired(&token).then(|| waiting.recv()) {
                    Some(Ok(handoff)) => break handoff,
                    _ => return Ok(()),
                }
            }
        };
        client = Client::new(link, lease, shared, Arc::clone(&waiter));
        slot = Some(new_slot);
        limit = new_limit;
        kind = Resume::Resumed;
    }
}

/// Queues the first message of a connection, and makes a session that comes back start its connection again from nothing.
fn welcome(
    client: &mut impl Transport,
    session: &mut Session,
    token: &[u8],
    resume: Resume,
    pointer: PointerMode,
) -> Result<(), String> {
    let welcome = ServerMsg::Welcome { token: Token(token.to_vec()), resume, input_seq: session.input_seq(), pointer };
    client.queue(encode(&welcome).map_err(|e| e.to_string())?);
    if resume == Resume::Resumed {
        session.resync();
    }
    Ok(())
}

/// The messages of a new session's first screen, made before the welcome. None when the screen is over a limit: the session loop
/// then makes it again, and tells the client why it ends.
fn first_screen(session: &mut Session) -> Vec<ServerMsg> {
    session.next_screen().unwrap_or_default()
}

fn new_token() -> Result<Vec<u8>, String> {
    let mut bytes = vec![0u8; TOKEN_BYTES];
    getrandom::getrandom(&mut bytes).map_err(|e| format!("no random source for a session token: {e}"))?;
    Ok(bytes)
}

fn first_message(link: &mut Link, waiter: &Waiter, deadline: Instant) -> Result<ClientMsg, String> {
    loop {
        if let Some(bytes) = link.recv().map_err(|e| e.to_string())? {
            return decode(&bytes).map_err(|e| e.to_string());
        }
        if Instant::now() >= deadline {
            return Err("no Hello in time".to_string());
        }
        waiter.wait(Some((&*link, true)), deadline.saturating_duration_since(Instant::now()));
    }
}

/// A session's connection to its client, as the session loop uses it: the socket itself (`Client`), or the pipe to the process
/// that holds the socket (`worker::PipeEnd`).
trait Transport {
    /// The client's next message, or None when there is none to run now. An error is the end of the connection.
    fn recv(&mut self) -> Result<Option<Vec<u8>>, Stop>;
    /// Queues one message, which goes out on the next `service`.
    fn queue(&mut self, bytes: Vec<u8>);
    /// Whether the client's socket has taken everything queued.
    fn is_idle(&self) -> bool;
    fn service(&mut self) -> Result<(), Stop>;
    /// Called on each turn of the session loop, for whoever watches that the app returns, or that the client may stay.
    fn alive(&mut self) -> Result<(), Stop> {
        Ok(())
    }
    /// Waits until the client may have something for `recv`, its socket may take more, the engine is given work by
    /// another thread, the transport has something of its own to do, or `until` comes. It may return early. Called
    /// after a turn of the loop in which `recv` came to its end and nothing was done.
    fn wait(&mut self, until: Option<Instant>);
    /// Closes the connection with a reason the client is told. What was queued and not yet sent does not go out.
    fn refuse(&mut self, reason: &str);
}

/// A client's socket, with what keeps a client in its bounds: the heartbeat that finds it gone, the message rate, and the
/// credential that may be withdrawn.
struct Client {
    link: Link,
    heartbeat: Heartbeat,
    allowance: MessageAllowance,
    patience: Duration,
    waiter: Arc<Waiter>,
    access: Arc<Access>,
    lease: Lease,
    /// The reason the client was refused with, when it is not known to have read it.
    untold: Option<String>,
}

impl Client {
    fn new(link: Link, lease: Lease, shared: &Shared, waiter: Arc<Waiter>) -> Self {
        let options = &shared.options;
        Self {
            link,
            heartbeat: options.heartbeat,
            allowance: MessageAllowance::new(options.max_message_rate),
            patience: options.flood_patience,
            waiter,
            access: Arc::clone(&shared.access),
            lease,
            untold: None,
        }
    }

    /// Whether the client's credential opens nothing any more. Asked on every turn of the loop that serves the client.
    fn withdrawn(&mut self) -> bool {
        self.access.withdrawn(&mut self.lease)
    }

    /// Closes the connection, and gives what is left of the client's credential while its session waits.
    fn leave(self) -> Lease {
        self.lease.parked()
    }

    /// Waits for the client, for the next thing the connection itself needs, for a wake, or for `limit`. With `read`
    /// unset the client's messages are left alone and do not end the wait.
    fn wait_for(&mut self, read: bool, limit: Duration) {
        let refill = self.allowance.refill();
        let read = read && refill.is_none();
        let beat = self.link.next_beat(self.heartbeat, read);
        let limit = limit.min(beat).min(refill.unwrap_or(limit)).min(self.lease.next_look());
        self.waiter.wait(Some((&self.link, read)), limit);
    }

    /// Pings the client when a ping is due. This is all that is done for a client whose messages are left unread, which is
    /// not silent: what it sent is still to be read.
    fn keep_alive(&mut self) -> Result<(), Stop> {
        self.link.keep_alive(self.heartbeat).map_err(|_| Stop::Dropped)
    }
}

impl Transport for Client {
    /// A client over its rate is not read, which slows it down, and is refused when it stays there. One that stays silent
    /// counts as dropped.
    fn recv(&mut self) -> Result<Option<Vec<u8>>, Stop> {
        if let Some(over_for) = self.allowance.over() {
            if over_for >= self.patience {
                let reason = format!("too many messages, over {} a second", self.allowance.rate);
                self.refuse(&reason);
                return Err(Stop::Failed(reason));
            }
            self.keep_alive()?;
            return Ok(None);
        }
        match self.link.recv() {
            Ok(Some(bytes)) => {
                self.allowance.take();
                Ok(Some(bytes))
            }
            Ok(None) if self.link.unanswered_for() >= self.heartbeat.silence => Err(Stop::Dropped),
            Ok(None) => self.keep_alive().map(|()| None),
            Err(NetError::Protocol(e)) => Err(Stop::Failed(e)),
            Err(_) => Err(Stop::Dropped),
        }
    }

    fn queue(&mut self, bytes: Vec<u8>) {
        self.link.queue(bytes);
    }

    fn is_idle(&self) -> bool {
        self.link.is_idle()
    }

    fn service(&mut self) -> Result<(), Stop> {
        self.link.service().map_err(|_| Stop::Dropped)
    }

    fn alive(&mut self) -> Result<(), Stop> {
        if !self.withdrawn() {
            return Ok(());
        }
        self.refuse(WITHDRAWN);
        Err(Stop::Failed(WITHDRAWN.to_string()))
    }

    fn wait(&mut self, until: Option<Instant>) {
        self.wait_for(true, until.map_or(Duration::MAX, |until| until.saturating_duration_since(Instant::now())));
    }

    fn refuse(&mut self, reason: &str) {
        self.untold = (!refuse_and_drain(&mut self.link, reason)).then(|| reason.to_string());
    }
}

/// Ends the session of an app that passed a limit, and tells its client which.
fn within_limits(client: &mut impl Transport, session: &Session) -> Result<(), Stop> {
    let Some(fault) = session.fault() else {
        return Ok(());
    };
    client.refuse(fault.message());
    Err(Stop::Failed(fault.message().to_string()))
}

/// The session loop, on one connection. Input is always read and run, whatever the client's backlog. Timers run when they
/// are due, at most every `TICK`, and between two things to do the thread sleeps (`Transport::wait`). A frame is made only
/// when one is due and the last frame has gone out, so a client that lags receives the newest state and never a queue of
/// stale frames, and an idle app sends nothing.
///
/// A tree (`PointerMode::Tree`) is held to the same rule for another reason. Each `TreeUpdate` carries only what the ones before
/// it did not, so one that was made cannot be dropped or replaced by a newer one: the client would lack its nodes for good.
/// Nothing is made ahead, then: while the last update is still on its way the session only runs what comes in, and the next
/// update is the whole difference from what the client holds to the screen as it is once the link is free. The one update that
/// is lost is that of a connection that drops, and `Session::resync` begins the next connection from nothing.
///
/// What is large goes one piece each time the link is free. The messages of a frame go in order; the files the client asked
/// for go between frames, and each is read only when its turn comes, so at most one is held.
fn serve_session(
    client: &mut impl Transport,
    session: &mut Session,
    named: &mut HashSet<Digest>,
    first: Vec<ServerMsg>,
    limit: usize,
) -> Stop {
    let mut ordered: VecDeque<Outgoing> = VecDeque::new();
    let mut requested: VecDeque<Digest> = VecDeque::new();
    // The digests in `requested`, so that a file asked for twice waits once.
    let mut waiting: HashSet<Digest> = HashSet::new();
    // What became of each file asked for on this connection: sent (None), or why it cannot be. A file is read once.
    let mut answered: HashMap<Digest, Option<String>> = HashMap::new();
    // The requests answered with a reason alone: for a file the session never named, or one that could not be sent before.
    let mut refusals: VecDeque<(Digest, String)> = VecDeque::new();
    let mut file: Option<(Digest, Outgoing)> = None;
    // The acknowledgement waiting for the link to be free. Only the latest is kept: a client waits for the ack of the last
    // pointer message it sent, so a client that reads slowly does not make a queue of them.
    let mut ack = None;
    let tree = session.sends_trees();
    // A new session comes with its first frame drawn.
    let mut due = first.is_empty();
    if let Err(stop) = queue_messages(client, first, limit, named, &mut ordered) {
        return stop;
    }
    let mut last_tick = Instant::now();
    loop {
        if let Err(stop) = client.alive() {
            return stop;
        }
        let mut busy = false;
        let turn = Instant::now();
        for _ in 0..INPUT_BATCH {
            let bytes = match client.recv() {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(stop) => return stop,
            };
            busy = true;
            match decode::<ClientMsg>(&bytes) {
                Ok(ClientMsg::Input(input)) => {
                    let pointer = matches!(input.event, Event::PointerMove { .. } | Event::PointerPath { .. });
                    let applied = session.apply(&input);
                    if let Err(stop) = within_limits(client, session) {
                        return stop;
                    }
                    // A pointer move is acknowledged once it has run, whether or not it changed anything, so that the client
                    // can send the next one. The ack goes out before any frame this input makes, on the same connection.
                    // With trees `next_screen` answers every input itself, once all that ran before it is on the screen.
                    if tree {
                        due = true;
                    } else if pointer {
                        ack = Some(input.seq);
                    }
                    match applied {
                        Ok(true) => due = true,
                        Ok(false) => {}
                        Err(e) => return Stop::Failed(e.to_string()),
                    }
                }
                Ok(ClientMsg::Act(act)) => {
                    let ran = session.act(&act);
                    if let Err(stop) = within_limits(client, session) {
                        return stop;
                    }
                    match ran {
                        Ok(ran) => due |= ran,
                        Err(e) => return Stop::Failed(e.to_string()),
                    }
                }
                // The bytes of a file the client could not get from its own folder or a URL. They go when their turn comes.
                Ok(ClientMsg::Want { digest }) => {
                    let sending = file.as_ref().is_some_and(|(current, _)| *current == digest);
                    let refusal = match answered.get(&digest) {
                        _ if !named.contains(&digest) => Some("the app has not named this file".to_string()),
                        Some(Some(reason)) => Some(reason.clone()),
                        Some(None) => None,
                        None => {
                            if !sending && waiting.insert(digest) {
                                requested.push_back(digest);
                            }
                            None
                        }
                    };
                    if let Some(reason) = refusal.filter(|_| refusals.len() < MAX_REFUSALS) {
                        refusals.push_back((digest, reason));
                    }
                }
                Ok(ClientMsg::Hello { .. }) => return Stop::Failed("a second Hello".to_string()),
                Err(e) => return Stop::Failed(e.to_string()),
            }
            if turn.elapsed() >= TICK {
                break;
            }
        }
        if last_tick.elapsed() >= TICK && session.next_due().is_some_and(|at| at <= Instant::now()) {
            last_tick = Instant::now();
            if session.pump() {
                due = true;
            }
            if let Err(stop) = within_limits(client, session) {
                return stop;
            }
        }
        if client.is_idle() {
            if let Some(seq) = ack.take() {
                match encode(&ServerMsg::Ack { seq }) {
                    Ok(bytes) => client.queue(bytes),
                    Err(e) => return Stop::Failed(e.to_string()),
                }
                busy = true;
            }
            if due && ordered.is_empty() {
                let screen = session.next_screen();
                if let Err(stop) = within_limits(client, session) {
                    return stop;
                }
                let msgs = match screen {
                    Ok(msgs) => msgs,
                    Err(e) => {
                        // The client cannot go on without the screen, so it is told why, and the session ends.
                        let reason = format!("a screen cannot be sent: {e}");
                        client.refuse(&reason);
                        return Stop::Failed(reason);
                    }
                };
                if let Err(stop) = queue_messages(client, msgs, limit, named, &mut ordered) {
                    return stop;
                }
                due = false;
                busy = true;
            }
            // Every message that goes whole, or the next piece of one that does not.
            while let Some(out) = ordered.front_mut() {
                let (bytes, last) = match out.next_wire() {
                    Ok(next) => next,
                    Err(e) => return Stop::Failed(e.to_string()),
                };
                client.queue(bytes);
                busy = true;
                if !last {
                    break;
                }
                ordered.pop_front();
            }
            if ordered.is_empty() {
                while let Some((digest, reason)) = refusals.pop_front() {
                    match encode(&ServerMsg::AssetUnavailable { digest, reason }) {
                        Ok(bytes) => client.queue(bytes),
                        Err(e) => return Stop::Failed(e.to_string()),
                    }
                    busy = true;
                }
                if file.is_none() {
                    if let Some(digest) = requested.pop_front() {
                        waiting.remove(&digest);
                        match asset_of(session, digest, limit) {
                            Ok(out) => {
                                answered.insert(digest, None);
                                file = Some((digest, out));
                            }
                            Err(reason) => {
                                answered.insert(digest, Some(reason.clone()));
                                match encode(&ServerMsg::AssetUnavailable { digest, reason }) {
                                    Ok(bytes) => client.queue(bytes),
                                    Err(e) => return Stop::Failed(e.to_string()),
                                }
                            }
                        }
                        busy = true;
                    }
                }
                if let Some((_, out)) = file.as_mut() {
                    match out.next_wire() {
                        Ok((bytes, last)) => {
                            client.queue(bytes);
                            if last {
                                file = None;
                            }
                        }
                        Err(e) => return Stop::Failed(e.to_string()),
                    }
                    busy = true;
                }
            }
        }
        let full = !client.is_idle();
        if let Err(stop) = client.service() {
            return stop;
        }
        // The last of it may just have gone, and what waited for that goes now.
        let freed = full && client.is_idle();
        if !busy && !freed {
            client.wait(session.next_due().map(|at| at.max(last_tick + TICK)));
        }
    }
}

/// The least a client over its rate is left alone for.
const MIN_REFILL: Duration = Duration::from_millis(1);

/// The messages a connection may still send: a bucket that holds two seconds' worth and fills at the rate.
struct MessageAllowance {
    rate: f64,
    left: f64,
    at: Instant,
    /// When the client began to use up its allowance, and when it last had it used up.
    over: Option<(Instant, Instant)>,
}

impl MessageAllowance {
    fn new(rate: u32) -> Self {
        Self { rate: f64::from(rate), left: f64::from(rate) * 2.0, at: Instant::now(), over: None }
    }

    /// None when a message may be read. Otherwise how long the client has been over its rate, with no pause of
    /// `FLOOD_OVER_AFTER`.
    fn over(&mut self) -> Option<Duration> {
        let now = Instant::now();
        self.left = (self.left + now.duration_since(self.at).as_secs_f64() * self.rate).min(self.rate * 2.0);
        self.at = now;
        if self.left >= 1.0 {
            return None;
        }
        let since = match self.over {
            Some((since, last)) if now.duration_since(last) < FLOOD_OVER_AFTER => since,
            _ => now,
        };
        self.over = Some((since, now));
        Some(now.duration_since(since))
    }

    /// How long until a message may be read, or None when one may be now. A tick of the clock at the least, so that a client
    /// at its limit is not waited for once for each message.
    fn refill(&self) -> Option<Duration> {
        let left = self.left + self.at.elapsed().as_secs_f64() * self.rate;
        (left < 1.0).then(|| Duration::try_from_secs_f64((1.0 - left) / self.rate).unwrap_or(TICK).clamp(MIN_REFILL, TICK))
    }

    /// Takes one message from the allowance, once `over` has said it may be read.
    fn take(&mut self) {
        self.left -= 1.0;
    }
}

/// Refuses the client with `reason`, then reads what it still sends for a moment (see `REFUSAL_DRAIN`). Returns whether the
/// client answered, and so has the reason. A socket that takes the reason says nothing of that: the client may be gone.
fn refuse_and_drain(link: &mut Link, reason: &str) -> bool {
    if link.refuse(clip(reason, MAX_REFUSAL_BYTES)).is_err() {
        return false;
    }
    let deadline = Instant::now() + REFUSAL_DRAIN;
    while Instant::now() < deadline {
        match link.recv() {
            Ok(Some(_)) => {}
            Ok(None) => thread::sleep(Duration::from_millis(1)),
            Err(e) => return matches!(e, NetError::Refused(_)),
        }
    }
    false
}

/// The start of `text`, at most `max` bytes of it, cut between two characters.
fn clip(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Puts the messages of a frame in the order they go out, and notes the files they name. A frame over `limit` ends the
/// session.
fn queue_messages(
    client: &mut impl Transport,
    msgs: Vec<ServerMsg>,
    limit: usize,
    named: &mut HashSet<Digest>,
    ordered: &mut VecDeque<Outgoing>,
) -> Result<(), Stop> {
    for msg in msgs {
        if matches!(&msg, ServerMsg::Frame(update) if update.commands_after() > MAX_FRAME_COMMANDS) {
            // The client would not read it.
            let reason = format!("a frame has over {MAX_FRAME_COMMANDS} commands");
            client.refuse(&reason);
            return Err(Stop::Failed(reason));
        }
        if let ServerMsg::FontRef { digest, .. } | ServerMsg::ImageRef { digest, .. } = &msg {
            named.insert(*digest);
        }
        match encode_within(&msg, limit) {
            Ok(bytes) => ordered.push_back(Outgoing::message(bytes)),
            Err(e) if matches!(msg, ServerMsg::Frame(_) | ServerMsg::Tree(_)) => {
                // The client cannot go on without the frame, so it is told why, and the session ends.
                let reason = format!("a frame is over the {limit} byte limit");
                client.refuse(&reason);
                return Err(Stop::Failed(format!("{reason} ({e:?})")));
            }
            Err(e) => eprintln!("ract-server: a font or image is not sent, over the {limit} byte limit ({e:?})"),
        }
    }
    Ok(())
}

/// The file with `digest`, ready to be sent, or why it is not.
fn asset_of(session: &Session, digest: Digest, limit: usize) -> Result<Outgoing, String> {
    let data = session.asset(&digest).ok_or("the server cannot read it")?;
    if data.len() > limit {
        return Err(format!("{} bytes, over the limit of {limit}", data.len()));
    }
    Ok(Outgoing::asset(digest, data))
}

#[cfg(test)]
mod tests {
    use ract_remote::tree::{ActKind, Node, TreeStore};
    use ract_remote::Act;

    use super::*;

    const APP: &str = r#"
        function App() {
            return <span>Accept</span>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    #[test]
    fn a_client_has_longer_for_its_hello_with_tls() {
        let tls = Some(TlsFiles { certificate: "cert.pem".into(), key: "key.pem".into() });
        assert_eq!(Options::default().hello_time(), Duration::from_secs(10));
        assert_eq!(Options { tls: tls.clone(), ..Options::default() }.hello_time(), Duration::from_secs(45));
        let given = Some(Duration::from_secs(1));
        assert_eq!(Options { tls, hello_timeout: given, ..Options::default() }.hello_time(), Duration::from_secs(1));
    }

    #[test]
    fn a_thread_the_system_will_not_start_ends_the_connection_and_no_panic() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || Link::connect(addr).unwrap());
        let mut link = Link::accept(listener.accept().unwrap().0).unwrap();
        // No system reserves a stack of this size.
        let builder = thread::Builder::new().stack_size(usize::MAX / 4);
        let (value, left) = while_starting(&mut link, &Waiter::new().unwrap(), Heartbeat::default(), builder, never(), || 7);
        assert_eq!(value, 7);
        assert!(left.as_deref().is_some_and(|reason| reason.starts_with("no thread")), "{left:?}");
        drop(client.join());
    }

    /// As when the thread that pings does not get to run: it has heard nothing for longer than the limit, and asked nothing.
    #[test]
    fn a_client_that_was_not_pinged_is_not_dropped_for_its_silence() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || Link::connect(addr).unwrap());
        let mut link = Link::accept(listener.accept().unwrap().0).unwrap();
        let _client = client.join().unwrap();
        let starting = |link: &mut Link, every| {
            let heartbeat = Heartbeat { every, silence: Duration::from_millis(50) };
            let start = || thread::sleep(Duration::from_millis(500));
            while_starting(link, &Waiter::new().unwrap(), heartbeat, thread::Builder::new(), never(), start).1
        };
        assert_eq!(starting(&mut link, Duration::from_secs(60)), None);
        // The client is there and nothing reads for it, so a ping has no answer.
        let left = starting(&mut link, Duration::from_millis(10));
        assert_eq!(left.as_deref(), Some("the client left while the app started: no answer"));
    }

    fn never() -> Overdue<impl FnOnce() + Send> {
        Overdue { after: Duration::ZERO, give_up: || {} }
    }

    /// Its JavaScript has no limit of its own, so nothing else ends either app.
    #[test]
    fn an_app_that_hangs_as_it_starts_is_given_up_at_its_time_and_its_place_goes_to_the_next() {
        for app in ["for (;;) {}", "(async () => { for (;;) await 0; })();"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let client = thread::spawn(move || {
                let mut link = Link::connect(addr).unwrap();
                loop {
                    match link.service().and_then(|()| link.recv()) {
                        Ok(_) => thread::sleep(Duration::from_millis(5)),
                        Err(e) => return e.to_string(),
                    }
                }
            });
            let mut link = Link::accept(listener.accept().unwrap().0).unwrap();
            let (waiter, next) = (Waiter::new().unwrap(), Waiter::new().unwrap());
            let starts = Starts::new(Some(1));
            let (mut turn, mut waiting) = (starts.wait(waiter.waker()), starts.wait(next.waker()));
            assert!(turn.has_come() && !waiting.has_come());

            let stop = Arc::new(AtomicBool::new(false));
            ract_dom::stop_with(Arc::clone(&stop));
            let given_up = AtomicBool::new(false);
            let overdue = Overdue {
                after: Duration::from_secs(1),
                give_up: || {
                    // The place is free though the app still runs.
                    drop(turn);
                    given_up.store(waiting.has_come(), Ordering::SeqCst);
                    stop.store(true, Ordering::SeqCst);
                },
            };
            let start = || Session::with_limits("", app, "app.js", 400, 300, 1.0, JsLimits::default(), "").err();
            let builder = thread::Builder::new();
            let (error, why) = while_starting(&mut link, &waiter, Heartbeat::default(), builder, overdue, start);
            assert_eq!(why.as_deref(), Some(supervisor::STALLED), "{app}");
            assert!(error.is_some() && given_up.load(Ordering::SeqCst), "{app}: {error:?}");
            let told = client.join().unwrap();
            assert!(told.contains(supervisor::STALLED), "{told}");
        }
    }

    /// The sessions of a server whose options are `options`, with those of `tokens` recorded.
    fn sessions_of(options: Options, tokens: impl IntoIterator<Item = u8>) -> Shared {
        let access = Access::new(&options).unwrap();
        let shared = Shared::new(options, access).unwrap();
        for token in tokens {
            std::mem::forget(shared.insert_live(&[token], "ana").unwrap());
        }
        shared
    }

    #[test]
    fn the_reasons_kept_are_bounded_and_the_oldest_goes_first() {
        for (max_parked, kept) in [(0, MIN_ENDED), (70, 70)] {
            let shared = sessions_of(Options { max_parked, ..Options::default() }, 0..100);
            for token in 0..100 {
                shared.bury(&[token], &format!("reason {token}"));
                shared.forget(&[token]);
            }
            assert_eq!(shared.table().ended.len(), kept);
            let first = 100 - kept as u8;
            assert_eq!(shared.why_ended(&[first - 1], "ana"), None);
            assert!((first..100).all(|token| shared.why_ended(&[token], "ana") == Some(format!("reason {token}"))));
        }
    }

    #[test]
    fn a_reason_is_its_users_for_the_time_a_session_is_kept_and_once() {
        let park_for = Duration::from_millis(200);
        let shared = sessions_of(Options { park_for, ..Options::default() }, 0..3);
        shared.bury(&[0], "over a limit");
        shared.bury(&[9], "of no session");
        let began = Instant::now();
        assert_eq!(shared.why_ended(&[0], "bia"), None);
        assert_eq!(shared.why_ended(&[9], "ana"), None);
        let found = shared.why_ended(&[0], "ana");
        assert!(found.as_deref() == Some("over a limit") || began.elapsed() >= park_for, "{found:?}");
        thread::sleep(park_for);
        assert_eq!(shared.why_ended(&[0], "ana"), None);
        shared.bury(&[1], "over a limit");
        assert!(!shared.table().ended.contains_key(&hash([0])), "one that is over is still kept");
        shared.told(&[1]);
        assert!(shared.table().ended.is_empty());

        let shared = sessions_of(Options { park_for: Duration::MAX, ..Options::default() }, 0..1);
        shared.bury(&[0], &"\u{e9}".repeat(100));
        assert_eq!(shared.why_ended(&[0], "ana"), Some("\u{e9}".repeat(61)), "no more than is told");
    }

    #[test]
    fn the_reasons_kept_over_a_restart_are_bounded_and_last_no_longer_than_new_ones() {
        let dir = std::env::temp_dir().join(format!("ract-reasons-{}", std::process::id()));
        let hour = Duration::from_secs(3600);
        let options = Options { max_parked: 70, park_for: hour, state_dir: Some(dir.clone()), ..Options::default() };
        let shared = sessions_of(options.clone(), 0..70);
        for token in 0..70 {
            shared.bury(&[token], &format!("reason {token}"));
        }
        shared.told(&[69]);
        drop(shared);
        let shared = sessions_of(Options { max_parked: 0, park_for: Duration::from_secs(1), ..options }, []);
        assert_eq!(shared.table().ended.len(), MIN_ENDED);
        assert_eq!(shared.why_ended(&[69], "ana"), None, "one that was told");
        assert_eq!(shared.why_ended(&[68], "bia"), None);
        assert_eq!(shared.why_ended(&[4], "ana"), None, "not the oldest was dropped");
        assert_eq!(shared.why_ended(&[5], "ana").as_deref(), Some("reason 5"));
        thread::sleep(Duration::from_secs(1));
        assert_eq!(shared.why_ended(&[5], "ana"), None);
        drop(shared);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The thread of a connection may be held up after its client was answered, and the client may be back before it ends. Here
    /// it has not ended: what it holds is still held.
    #[test]
    fn a_client_told_that_it_is_nobody_can_connect_again_at_once() {
        let file = std::env::temp_dir().join(format!("ract-nobody-{}", std::process::id()));
        std::fs::write(&file, "ana:the-secret\n").unwrap();
        let options = Options { auth: Auth::Tokens(file.clone()), pending_per_ip: 1, ..Options::default() };
        let visitors = Visitors::new(&options);
        let access = Access::new(&options).unwrap();
        let _ = std::fs::remove_file(file);
        let shared = Shared::new(options, access).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || Link::connect(addr).err());
        let (stream, peer) = listener.accept().unwrap();
        let pending = visitors.admit(peer, Instant::now()).ok().unwrap();
        assert!(matches!(greet(stream, &shared, &pending), Err((Notice::Unauthorized, _))));
        assert!(matches!(client.join().unwrap(), Some(NetError::Unauthorized)));
        assert!(visitors.admit(peer, Instant::now()).is_ok(), "the connection that was answered still counts");
    }

    /// A client may be busy when it is refused, and send before it reads: input, or a ping. The socket is still open then, so
    /// what it sends does not reset the connection and take the reason with it.
    #[test]
    fn a_client_that_reads_late_still_gets_the_reason_it_was_refused_for() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut link = Link::accept(listener.accept().unwrap().0).unwrap();
            assert!(refuse_and_drain(&mut link, "the app ran out of memory"), "the client's answer did not come");
        });
        let mut client = Link::connect(addr).unwrap();
        // How late the client is, not a wait for the server.
        thread::sleep(Duration::from_millis(1500));
        // Twice, with time for a reset to come back from the first: the second write is the one that would fail.
        for _ in 0..2 {
            client.queue(vec![0]);
            client.service().expect("the connection was reset");
            thread::sleep(Duration::from_millis(100));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let told = loop {
            match client.recv() {
                Ok(_) => assert!(Instant::now() < deadline, "the connection is still open"),
                Err(e) => break e,
            }
            thread::sleep(EXIT_LOOK);
        };
        assert!(matches!(&told, NetError::Refused(reason) if reason == "the app ran out of memory"), "{told}");
        server.join().unwrap();
    }

    /// A client that always has one more message, and counts those taken from it before the session first serves it.
    struct Endless {
        taken: usize,
    }

    impl Transport for Endless {
        fn recv(&mut self) -> Result<Option<Vec<u8>>, Stop> {
            self.taken += 1;
            if self.taken > 100 * INPUT_BATCH {
                return Err(Stop::Failed("the session loop never left its input".to_string()));
            }
            Ok(Some(encode(&ClientMsg::Want { digest: [0; 32] }).expect("a message")))
        }

        fn queue(&mut self, _bytes: Vec<u8>) {}

        fn is_idle(&self) -> bool {
            true
        }

        fn service(&mut self) -> Result<(), Stop> {
            Err(Stop::Dropped)
        }

        fn wait(&mut self, _until: Option<Instant>) {}

        fn refuse(&mut self, _reason: &str) {}
    }

    #[test]
    fn a_client_that_never_stops_sending_does_not_keep_the_session_from_its_turn() {
        let mut session = Session::new("", APP, "App.tsx", 400, 300, 1.0).expect("a session");
        let mut client = Endless { taken: 0 };
        let first = session.next_frame();
        let stop = serve_session(&mut client, &mut session, &mut HashSet::new(), first, usize::MAX);
        assert!(matches!(stop, Stop::Dropped), "the session was not served");
        assert!(client.taken <= INPUT_BATCH, "{} messages before the session was served", client.taken);
    }

    /// Each click adds a row, and the rows of the clicks before it stay.
    const ROWS: &str = r#"
        function App() {
            const [rows, setRows] = React.useState([]);
            return (
                <div>
                    <button onClick={() => setRows((r) => [...r, "Row " + r.length])}>Add</button>
                    {rows.map((row) => <span key={row}>{row}</span>)}
                </div>
            );
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    fn tree_session(source: &str) -> Session {
        let mut session = Session::new("", source, "App.tsx", 400, 300, 1.0).expect("a session");
        session.set_pointer_mode(PointerMode::Tree);
        session
    }

    /// A client of trees whose link takes `HELD` turns of the loop to take what it was given. It clicks on each of `CLICKS`
    /// turns once the first screen is in, and leaves when a screen answers the last click.
    #[derive(Default)]
    struct Slow {
        store: TreeStore,
        /// What was queued and has not reached the client.
        link: Vec<Vec<u8>>,
        waited: usize,
        sent: u64,
        answered: u64,
        updates: usize,
        /// The most trees that were on their way at once.
        most: usize,
        /// Whether the link came free and the loop has not looked at it since.
        freed: std::cell::Cell<bool>,
        refused: Option<String>,
    }

    impl Slow {
        const HELD: usize = 20;
        const CLICKS: u64 = 50;

        fn walk(&self) -> Vec<Node> {
            let mut out = Vec::new();
            let mut left: Vec<_> = self.store.root().into_iter().collect();
            while let Some(id) = left.pop() {
                let node = self.store.node(id).expect("the client holds every node of the screen");
                left.extend(self.store.children(id).iter().rev());
                out.push(node.clone());
            }
            out
        }

        fn rows(&self) -> Vec<String> {
            let text = |node: Node| match node {
                Node::Span { text, .. } if text.starts_with("Row ") => Some(text),
                _ => None,
            };
            self.walk().into_iter().filter_map(text).collect()
        }
    }

    impl Transport for Slow {
        fn recv(&mut self) -> Result<Option<Vec<u8>>, Stop> {
            let button = self.walk().into_iter().find_map(|node| match node {
                Node::Button { click, .. } => click,
                _ => None,
            });
            let Some(target) = button.filter(|_| self.sent < Self::CLICKS) else {
                return Ok(None);
            };
            // One click on each turn: every other read finds nothing, which ends the turn's input.
            if self.waited == 0 {
                return Ok(None);
            }
            self.sent += 1;
            let kind = ActKind::Click { x: 1.0, y: 1.0, width: 10.0, height: 10.0 };
            let act = Act { target, frame: self.store.seq(), seq: self.sent, kind };
            Ok(Some(encode(&ClientMsg::Act(act)).expect("a message")))
        }

        fn queue(&mut self, bytes: Vec<u8>) {
            self.link.push(bytes);
            let trees = self.link.iter().filter(|bytes| matches!(decode(bytes), Ok(ServerMsg::Tree(_)))).count();
            self.most = self.most.max(trees);
        }

        fn is_idle(&self) -> bool {
            self.freed.set(false);
            self.link.is_empty()
        }

        fn service(&mut self) -> Result<(), Stop> {
            self.waited += 1;
            if self.waited < Self::HELD {
                return Ok(());
            }
            self.waited = 0;
            self.freed.set(!self.link.is_empty());
            for bytes in std::mem::take(&mut self.link) {
                match decode::<ServerMsg>(&bytes).expect("a message") {
                    ServerMsg::Tree(update) => {
                        self.answered = update.acked;
                        self.updates += 1;
                        self.store.apply(update).expect("an update on what the client holds");
                    }
                    ServerMsg::Ack { seq } => self.answered = seq,
                    _ => {}
                }
            }
            if self.answered == Self::CLICKS { Err(Stop::Dropped) } else { Ok(()) }
        }

        fn wait(&mut self, _until: Option<Instant>) {
            assert!(!self.freed.get(), "asleep on a link that came free");
        }

        fn refuse(&mut self, reason: &str) {
            self.refused = Some(reason.to_string());
        }
    }

    /// A client that sends nothing, waits on a real `Waiter`, and leaves once it was given `leave_after` messages or
    /// `patience` is over.
    struct Quiet {
        waiter: Waiter,
        waits: usize,
        queued: usize,
        leave_after: usize,
        until: Instant,
    }

    impl Quiet {
        fn new(leave_after: usize, patience: Duration) -> Self {
            let waiter = Waiter::new().unwrap();
            let waker = waiter.waker();
            ract_dom::on_work(move || waker.wake());
            Self { waiter, waits: 0, queued: 0, leave_after, until: Instant::now() + patience }
        }

        /// Serves `source` until this client leaves.
        fn sit_through(&mut self, source: &str) {
            let mut session = Session::new("", source, "App.tsx", 400, 300, 1.0).expect("a session");
            let first = session.next_frame();
            self.waits = 0;
            let stop = serve_session(self, &mut session, &mut HashSet::new(), first, usize::MAX);
            assert!(matches!(stop, Stop::Dropped));
        }
    }

    impl Transport for Quiet {
        fn recv(&mut self) -> Result<Option<Vec<u8>>, Stop> {
            if self.queued >= self.leave_after || Instant::now() >= self.until { Err(Stop::Dropped) } else { Ok(None) }
        }

        fn queue(&mut self, _bytes: Vec<u8>) {
            self.queued += 1;
        }

        fn is_idle(&self) -> bool {
            true
        }

        fn service(&mut self) -> Result<(), Stop> {
            Ok(())
        }

        fn wait(&mut self, until: Option<Instant>) {
            self.waits += 1;
            let until = until.map_or(self.until, |until| until.min(self.until));
            self.waiter.wait(None, until.saturating_duration_since(Instant::now()));
        }

        fn refuse(&mut self, _reason: &str) {}
    }

    #[test]
    fn a_session_at_rest_sleeps() {
        let mut client = Quiet::new(usize::MAX, Duration::from_secs(3));
        client.sit_through(APP);
        // The app's own start may leave a few timers.
        assert!(client.waits < 20, "{} waits in a session with nothing to do", client.waits);
    }

    #[test]
    fn a_timer_ends_the_sleep_of_its_session() {
        let source = r#"
            function App() {
                const [text, setText] = React.useState("before");
                React.useEffect(() => { setTimeout(() => setText("after"), 400); }, []);
                return <span>{text}</span>;
            }
            ReactDOM.createRoot(document.getElementById("root")).render(<App />);
        "#;
        // The first screen is a message or more, and what the timer drew is the next.
        let mut client = Quiet::new(2, Duration::from_secs(20));
        client.sit_through(source);
        assert!(Instant::now() < client.until, "the timer did not draw");
        assert!(client.waits < 20, "{} waits for one timer", client.waits);
    }

    #[test]
    fn a_slow_client_of_trees_misses_no_update_and_gets_one_for_all_that_ran_meanwhile() {
        let mut session = tree_session(ROWS);
        let mut client = Slow::default();
        let first = first_screen(&mut session);
        let stop = serve_session(&mut client, &mut session, &mut HashSet::new(), first, usize::MAX);
        assert!(matches!(stop, Stop::Dropped), "the session ended by itself: {:?}", client.refused);
        let rows: Vec<String> = (0..Slow::CLICKS).map(|n| format!("Row {n}")).collect();
        assert_eq!(client.rows(), rows, "the screen after the last click");
        assert_eq!(client.most, 1, "an update was made while another was on its way");
        assert!(client.updates < 10, "{} updates for {} clicks: they were not joined", client.updates, Slow::CLICKS);
    }

    #[test]
    fn a_tree_over_the_limit_ends_the_session_with_the_reason() {
        let mut session = tree_session(ROWS);
        let mut client = Slow::default();
        let first = first_screen(&mut session);
        let stop = serve_session(&mut client, &mut session, &mut HashSet::new(), first, 16);
        assert!(matches!(stop, Stop::Failed(_)));
        assert_eq!(client.refused.as_deref(), Some("a frame is over the 16 byte limit"));
    }

    #[test]
    fn a_screen_no_tree_can_hold_ends_the_session_with_the_reason() {
        // A style over `MAX_STYLE_BYTES`, which the session finds before the welcome and again in the loop.
        let mut session = tree_session(
            r#"
            const areas = JSON.stringify("a".repeat(20000));
            const page = <div style={{ display: "grid", gridTemplateAreas: areas }}><span>Areas</span></div>;
            ReactDOM.createRoot(document.getElementById("root")).render(page);
        "#,
        );
        let mut client = Slow::default();
        let first = first_screen(&mut session);
        assert!(first.is_empty());
        let stop = serve_session(&mut client, &mut session, &mut HashSet::new(), first, usize::MAX);
        assert!(matches!(stop, Stop::Failed(_)));
        assert!(client.refused.as_deref().is_some_and(|r| r.starts_with("a screen cannot be sent: ")), "{:?}", client.refused);
    }

    /// A worker is started while clients are connected, and must not get their sockets: it would hold them open.
    #[cfg(windows)]
    #[test]
    fn a_process_started_by_the_server_does_not_inherit_a_clients_socket() {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        for socket in [accepted.as_raw_socket(), listener.as_raw_socket()] {
            let mut flags = 0;
            // SAFETY: the socket is open, and the call writes the one number.
            unsafe { GetHandleInformation(HANDLE(socket as usize as *mut _), &mut flags) }.expect("the socket's flags");
            assert_eq!(flags & HANDLE_FLAG_INHERIT.0, 0, "the socket is inherited");
        }
    }

    #[test]
    fn an_accept_error_is_logged_and_the_server_goes_on_accepting() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut failed = false;
        let accept = move || {
            if !failed {
                failed = true;
                return Err(io::Error::other("accept failed on purpose"));
            }
            listener.accept()
        };
        let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
        // The test's own program starts no worker.
        let options = Options { isolation: Isolation::Thread, ..Options::default() };
        thread::spawn(move || {
            let _ = serve_from(accept, app, options);
        });

        let mut link = Link::connect(addr).expect("the handshake after the failed accept");
        let hello = ClientMsg::Hello { version: PROTOCOL_VERSION, width: 400, height: 300, scale: 1.0, resume: None, max_asset_bytes: u64::MAX };
        link.queue(encode(&hello).unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            link.service().unwrap();
            if let Some(bytes) = link.recv().unwrap() {
                let msg: ServerMsg = decode(&bytes).unwrap();
                assert!(matches!(msg, ServerMsg::Welcome { .. }), "the first message was not a welcome: {msg:?}");
                break;
            }
            assert!(Instant::now() < deadline, "no welcome after the failed accept");
            thread::sleep(Duration::from_millis(1));
        }
    }
}
