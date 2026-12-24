//! Serves a Ract app to clients over WebSocket (steps 3 and 4 of `core/docs/REMOTE.md`). The app runs with no window: each
//! connection gets its own `Session`, which stays on the thread that made it (the JS engine is bound to that thread), and the
//! session's frames go to the client, whose input comes back.
//!
//! A session outlives its connection. When the connection drops, the session waits on its thread for `park_for`, and a client
//! that presents the session's token on a new connection gets it back: its state, and the input it had sent, which does not
//! run twice. A token resumes one live connection only. At most `max_parked` sessions wait at once, so memory stays bounded:
//! when the places are full, the session that has waited longest is forgotten to make room for the one that just dropped.
//! A token that is unknown, wrong or expired gets a new session, and the client is told so.
//!
//! There is no authentication and no TLS yet. `serve` binds the listener it is given; the binary binds 127.0.0.1 unless
//! told otherwise.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ract_dom::session::Session;
use ract_net::{Heartbeat, Link, NetError};
use ract_remote::{
    check_resize, decode, encode, encode_within, version_refusal, AssetPolicy, ClientMsg, Digest, Event, Outgoing,
    PointerMode, Resume, ServerMsg, Token, MAX_FRAME_COMMANDS, PROTOCOL_VERSION, TOKEN_BYTES,
};

pub use ract_remote::DEFAULT_MAX_ASSET_BYTES;

/// How often the app's timers and jobs are run, as the runner's window ticks.
const TICK: Duration = Duration::from_millis(16);
/// How long a client has to connect, do the WebSocket handshake and send its `Hello`, all together. The limit is total, not per
/// read, so a client that trickles its bytes is cut off at it too.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the loop sleeps when there was nothing to read, run or send.
const IDLE: Duration = Duration::from_millis(1);
/// How long the accept loop waits after an error from `accept`, before it tries again.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
/// The refusals of requests that wait to go out at once. Only a client that makes digests up, or repeats itself, sends such
/// requests, so past this they are dropped with no answer.
const MAX_REFUSALS: usize = 4096;

/// How long a refused client is read after the reason was sent, so that it gets the reason: a socket closed with bytes
/// still unread is reset, and the reset may overtake it.
const REFUSAL_DRAIN: Duration = Duration::from_millis(500);

/// The messages a client may send per second, when no other limit is given. A person at the keyboard and mouse stays far
/// below it.
pub const DEFAULT_MAX_MESSAGE_RATE: u32 = 2000;
/// How long a client may keep sending over its rate before it is disconnected, when no other time is given.
pub const DEFAULT_FLOOD_PATIENCE: Duration = Duration::from_secs(10);
/// A client that has stayed within its rate for this long has stopped flooding.
const FLOOD_OVER_AFTER: Duration = Duration::from_secs(1);
/// The stack of a connection's thread, as large as the runner's main thread (its `build.rs` links 16 MiB): the JS engine
/// recurses deeply when it runs a real app.
const CONNECTION_STACK: usize = 16 << 20;

/// The clients served at once when no limit is given.
pub const DEFAULT_MAX_CONNECTIONS: usize = 4;
/// How long a dropped session is kept for its client when no time is given.
pub const DEFAULT_PARK_FOR: Duration = Duration::from_secs(180);
/// The dropped sessions kept at once when no limit is given. Each one holds its app's memory, so the limit is kept low.
pub const DEFAULT_MAX_PARKED: usize = 4;

/// How the server is set up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Live connections served at once. A connection over the limit is closed before its handshake.
    pub max_connections: usize,
    /// How long a dropped session waits for its client to come back.
    pub park_for: Duration,
    /// Dropped sessions waiting at once. 0 turns resuming off: a dropped session ends at once. When the places are full, the
    /// session that has waited longest is forgotten to make room.
    pub max_parked: usize,
    /// The ping and silence limits that tell a vanished client from a slow one.
    pub heartbeat: Heartbeat,
    /// How the input reaches the server: `Events` (the default) or `Stream`. Told to each client in its Welcome.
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
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_connections: DEFAULT_MAX_CONNECTIONS,
            park_for: DEFAULT_PARK_FOR,
            max_parked: DEFAULT_MAX_PARKED,
            heartbeat: Heartbeat::default(),
            pointer: PointerMode::default(),
            assets: AssetPolicy::default(),
            max_asset_bytes: DEFAULT_MAX_ASSET_BYTES,
            max_message_rate: DEFAULT_MAX_MESSAGE_RATE,
            flood_patience: DEFAULT_FLOOD_PATIENCE,
        }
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

/// Accepts connections for as long as the server runs. Each runs on its own thread. A connection beyond `max_connections` is
/// closed at once, before its handshake. An error from `accept` is logged, and the loop goes on after a short pause, so a
/// listener that fails for a moment does not end the server.
pub fn serve(listener: TcpListener, app: AppSpec, options: Options) -> io::Result<()> {
    serve_from(|| listener.accept(), app, options)
}

/// The accept loop of `serve`, which takes its connections from `accept`.
fn serve_from(
    mut accept: impl FnMut() -> io::Result<(TcpStream, SocketAddr)>,
    app: AppSpec,
    options: Options,
) -> io::Result<()> {
    let app = Arc::new(app);
    let limit = options.max_connections;
    let shared = Arc::new(Shared::new(options));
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
        if active.load(Ordering::SeqCst) >= limit {
            eprintln!("ract-server: {peer} refused, {limit} connections are open");
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let slot = Slot(Arc::clone(&active));
        let app = Arc::clone(&app);
        let shared = Arc::clone(&shared);
        let spawned = thread::Builder::new().stack_size(CONNECTION_STACK).spawn(move || {
            if let Err(e) = run_connection(stream, &app, &shared, slot) {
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
/// client takes.
type Handoff = (Link, Slot, usize);

/// What a session's token is in the table.
enum Entry {
    /// A session with a connection.
    Live,
    /// A session waiting for its client. The thread that owns the session receives the client's connection on the other
    /// end of this channel. The number is the order in which it parked: the smallest has waited longest.
    Parked(mpsc::Sender<Handoff>, u64),
}

/// What a token presented on a new connection found, when it did not resume.
enum Found {
    /// No session has this token: it never existed, it is wrong, or it expired.
    Unknown,
    /// The session has a connection already, so the token cannot resume a second one.
    Live,
}

#[derive(Default)]
struct Table {
    sessions: HashMap<Vec<u8>, Entry>,
    /// How many entries are `Parked`.
    parked: usize,
    /// How many sessions have parked so far, which numbers each parking.
    parks: u64,
}

impl Table {
    /// Forgets the parked session that has waited longest. Its owner sees its channel close, and ends.
    fn forget_oldest_parked(&mut self) {
        let oldest = self
            .sessions
            .iter()
            .filter_map(|(token, entry)| match entry {
                Entry::Parked(_, order) => Some((*order, token.clone())),
                Entry::Live => None,
            })
            .min();
        if let Some((_, token)) = oldest {
            self.sessions.remove(&token);
            self.parked -= 1;
        }
    }
}

/// The sessions of the server, shared by every connection.
struct Shared {
    table: Mutex<Table>,
    options: Options,
}

impl Shared {
    fn new(options: Options) -> Self {
        Self { table: Mutex::new(Table::default()), options }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a new session, which has a connection.
    fn insert_live(&self, token: &[u8]) {
        self.table().sessions.insert(token.to_vec(), Entry::Live);
    }

    /// Gives a connection to the parked session with `token`. Otherwise the handoff comes back with why.
    fn resume(&self, token: &[u8], handoff: Handoff) -> Result<(), (Handoff, Found)> {
        let mut table = self.table();
        let Table { sessions, parked, .. } = &mut *table;
        let Some(entry) = sessions.get_mut(token) else {
            return Err((handoff, Found::Unknown));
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
            table.forget_oldest_parked();
        }
        let (tx, rx) = mpsc::channel();
        table.parks += 1;
        let order = table.parks;
        table.sessions.insert(token.to_vec(), Entry::Parked(tx, order));
        table.parked += 1;
        Some(rx)
    }

    /// Called when a parked session's wait is over. True if a client came back just in time, so its connection is in the
    /// channel. Otherwise the session is forgotten and its owner ends.
    fn expired(&self, token: &[u8]) -> bool {
        let mut table = self.table();
        let state = match table.sessions.get(token) {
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

    /// Forgets a session that ended while it had a connection.
    fn forget(&self, token: &[u8]) {
        self.table().sessions.remove(token);
    }
}

/// Why a connection stopped being served.
enum Stop {
    /// The connection dropped, so the session may wait for its client.
    Dropped,
    /// The client broke the protocol, so the session ends.
    Failed(String),
}

/// Runs one connection: the handshake, the client's `Hello`, then either a new session or the parked one the token names.
fn run_connection(stream: TcpStream, app: &AppSpec, shared: &Shared, slot: Slot) -> Result<(), String> {
    // The handshake and the Hello share one deadline. Past it the connection is dropped, and so is its slot.
    let deadline = Instant::now() + HELLO_TIMEOUT;
    let mut link = Link::accept_by(stream, deadline).map_err(|e| e.to_string())?;
    let (width, height, scale, resume, limit) = match first_message(&mut link, deadline)? {
        ClientMsg::Hello { version, width, height, scale, resume, max_asset_bytes } => {
            if version != PROTOCOL_VERSION {
                // The client is told this server's version, so it can say which two versions met. Then the connection ends.
                let _ = link.refuse(&version_refusal(PROTOCOL_VERSION));
                return Err(format!("protocol version {version}, this server speaks {PROTOCOL_VERSION}"));
            }
            // What goes to this client is within both limits.
            let limit = usize::try_from(max_asset_bytes).unwrap_or(usize::MAX).min(shared.options.max_asset_bytes);
            (width, height, scale, resume, limit)
        }
        ClientMsg::Input(_) => return Err("input before the Hello".to_string()),
        ClientMsg::Want { .. } => return Err("an asset request before the Hello".to_string()),
    };
    check_resize(width, height, scale).map_err(|e| e.to_string())?;

    let mut slot = slot;
    let mut kind = Resume::New;
    if let Some(Token(token)) = resume {
        // A token that does not resume is an expired session, which the client is told of and gets a new one for.
        kind = Resume::Expired;
        if token.len() == TOKEN_BYTES {
            match shared.resume(&token, (link, slot, limit)) {
                Ok(()) => return Ok(()),
                // The connection is dropped here, which closes it: the client tries again after a while.
                Err((_, Found::Live)) => return Err("the session is in use by another connection".to_string()),
                Err(((back_link, back_slot, _), Found::Unknown)) => {
                    link = back_link;
                    slot = back_slot;
                }
            }
        }
    }

    let token = new_token()?;
    // The app starts and draws its first frame before the welcome, which may take long.
    let started = while_starting(&mut link, shared.options.heartbeat, thread::Builder::new(), || -> Result<_, String> {
        let mut session = Session::new(&app.css, &app.source, &app.filename, width, height, scale)?;
        session.set_pointer_mode(shared.options.pointer);
        session.set_assets(shared.options.assets.clone());
        let first = session.next_frame();
        Ok((session, first))
    });
    // A client that left while the app started never got a token, so its session could not be resumed: it ends here.
    let (session, first) = match started {
        (value, None) => value?,
        (_, Some(why)) => return Err(format!("the client left while the app started: {why}")),
    };
    shared.insert_live(&token);
    own((link, slot, limit), session, first, token, kind, shared)
}

/// Runs `start` on this thread, which a session is pinned to, while another tends the connection: it pings, so that the
/// client knows the server is alive, and it notices a client that gives up. Returns why it did, if it did. A client says
/// nothing between its Hello and the welcome.
fn while_starting<T>(
    link: &mut Link,
    heartbeat: Heartbeat,
    keeper: thread::Builder,
    start: impl FnOnce() -> T,
) -> (T, Option<String>) {
    /// Ends the keeper however `start` ends, a panic included.
    struct Done<'a>(&'a AtomicBool);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let keeper = keeper.spawn_scoped(scope, || {
            while !done.load(Ordering::SeqCst) {
                match link.recv() {
                    Ok(Some(_)) => return Some("a message before the welcome".to_string()),
                    Ok(None) => {}
                    Err(e) => return Some(e.to_string()),
                }
                if let Err(e) = link.service().and_then(|()| link.keep_alive(heartbeat)) {
                    return Some(e.to_string());
                }
                if link.silent_for() >= heartbeat.silence {
                    return Some("no answer".to_string());
                }
                thread::sleep(IDLE);
            }
            None
        });
        let finish = Done(&done);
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
    mut session: Session,
    mut first: Vec<ServerMsg>,
    token: Vec<u8>,
    mut kind: Resume,
    shared: &Shared,
) -> Result<(), String> {
    let (mut link, slot, mut limit) = connection;
    let mut slot = Some(slot);
    // The files the session has named to its client, which are the only ones it may ask for. It outlives a connection, as the
    // session does.
    let mut named = HashSet::new();
    loop {
        let welcome = ServerMsg::Welcome {
            token: Token(token.clone()),
            resume: kind,
            input_seq: session.input_seq(),
            pointer: shared.options.pointer,
        };
        link.queue(encode(&welcome).map_err(|e| e.to_string())?);
        if kind == Resume::Resumed {
            session.resync();
        }
        if let Stop::Failed(e) = serve_session(&mut link, &mut session, &mut named, std::mem::take(&mut first), limit, &shared.options) {
            shared.forget(&token);
            return Err(e);
        }
        // The connection is gone: its socket closes now, and it no longer counts against the connection limit while the
        // session waits.
        drop(link);
        drop(slot.take());
        let Some(waiting) = shared.park(&token) else {
            return Ok(());
        };
        let handoff = match waiting.recv_timeout(shared.options.park_for) {
            Ok(handoff) => handoff,
            Err(mpsc::RecvTimeoutError::Timeout) if shared.expired(&token) => match waiting.recv() {
                Ok(handoff) => handoff,
                Err(_) => return Ok(()),
            },
            Err(_) => return Ok(()),
        };
        link = handoff.0;
        slot = Some(handoff.1);
        limit = handoff.2;
        kind = Resume::Resumed;
    }
}

fn new_token() -> Result<Vec<u8>, String> {
    let mut bytes = vec![0u8; TOKEN_BYTES];
    getrandom::getrandom(&mut bytes).map_err(|e| format!("no random source for a session token: {e}"))?;
    Ok(bytes)
}

fn first_message(link: &mut Link, deadline: Instant) -> Result<ClientMsg, String> {
    loop {
        if let Some(bytes) = link.recv().map_err(|e| e.to_string())? {
            return decode(&bytes).map_err(|e| e.to_string());
        }
        if Instant::now() >= deadline {
            return Err("no Hello in time".to_string());
        }
        thread::sleep(IDLE);
    }
}

/// The session loop, on one connection. Input is always read and run, whatever the client's backlog. Timers run every
/// `TICK`. A frame is made only when one is due and the last frame has gone out, so a client that lags receives the newest
/// state and never a queue of stale frames, and an idle app sends nothing. The heartbeat pings the client, and a client that
/// stays silent for `silence` counts as dropped.
///
/// What is large goes one piece each time the link is free. The messages of a frame go in order; the files the client asked
/// for go between frames, and each is read only when its turn comes, so at most one is held.
fn serve_session(
    link: &mut Link,
    session: &mut Session,
    named: &mut HashSet<Digest>,
    first: Vec<ServerMsg>,
    limit: usize,
    options: &Options,
) -> Stop {
    let heartbeat = options.heartbeat;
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
    let mut allowance = MessageAllowance::new(options.max_message_rate);
    // A new session comes with its first frame drawn.
    let mut due = first.is_empty();
    if let Err(stop) = queue_messages(link, first, limit, named, &mut ordered) {
        return stop;
    }
    let mut last_tick = Instant::now();
    loop {
        let mut busy = false;
        // Whether the client is over its rate, so that what it sent is left unread.
        let mut held = false;
        loop {
            if let Some(over_for) = allowance.over() {
                if over_for >= options.flood_patience {
                    let reason = format!("too many messages, over {} a second", options.max_message_rate);
                    refuse_and_drain(link, &reason);
                    return Stop::Failed(reason);
                }
                held = true;
                break;
            }
            let bytes = match link.recv() {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(NetError::Protocol(e)) => return Stop::Failed(e),
                Err(_) => return Stop::Dropped,
            };
            busy = true;
            allowance.take();
            match decode::<ClientMsg>(&bytes) {
                Ok(ClientMsg::Input(input)) => {
                    let pointer = matches!(input.event, Event::PointerMove { .. } | Event::PointerPath { .. });
                    let applied = session.apply(&input);
                    // A pointer move is acknowledged once it has run, whether or not it changed anything, so that the client
                    // can send the next one. The ack goes out before any frame this input makes, on the same connection.
                    if pointer {
                        ack = Some(input.seq);
                    }
                    match applied {
                        Ok(true) => due = true,
                        Ok(false) => {}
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
        }
        // A client held back is not silent: what it sent is still to be read.
        if (!held && link.silent_for() >= heartbeat.silence) || link.keep_alive(heartbeat).is_err() {
            return Stop::Dropped;
        }
        if last_tick.elapsed() >= TICK {
            last_tick = Instant::now();
            if session.pump() {
                due = true;
            }
        }
        if link.is_idle() {
            if let Some(seq) = ack.take() {
                match encode(&ServerMsg::Ack { seq }) {
                    Ok(bytes) => link.queue(bytes),
                    Err(e) => return Stop::Failed(e.to_string()),
                }
                busy = true;
            }
            if due && ordered.is_empty() {
                if let Err(stop) = queue_messages(link, session.next_frame(), limit, named, &mut ordered) {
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
                link.queue(bytes);
                busy = true;
                if !last {
                    break;
                }
                ordered.pop_front();
            }
            if ordered.is_empty() {
                while let Some((digest, reason)) = refusals.pop_front() {
                    match encode(&ServerMsg::AssetUnavailable { digest, reason }) {
                        Ok(bytes) => link.queue(bytes),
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
                                    Ok(bytes) => link.queue(bytes),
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
                            link.queue(bytes);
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
        if link.service().is_err() {
            return Stop::Dropped;
        }
        if !busy {
            thread::sleep(IDLE);
        }
    }
}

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

    /// Takes one message from the allowance, once `over` has said it may be read.
    fn take(&mut self) {
        self.left -= 1.0;
    }
}

/// Refuses the client with `reason`, then reads what it still sends for a moment (see `REFUSAL_DRAIN`).
fn refuse_and_drain(link: &mut Link, reason: &str) {
    if link.refuse(reason).is_err() {
        return;
    }
    let deadline = Instant::now() + REFUSAL_DRAIN;
    while Instant::now() < deadline {
        match link.recv() {
            Ok(Some(_)) => {}
            Ok(None) => thread::sleep(Duration::from_millis(1)),
            Err(_) => return,
        }
    }
}

/// Puts the messages of a frame in the order they go out, and notes the files they name. A frame over `limit` ends the
/// session.
fn queue_messages(
    link: &mut Link,
    msgs: Vec<ServerMsg>,
    limit: usize,
    named: &mut HashSet<Digest>,
    ordered: &mut VecDeque<Outgoing>,
) -> Result<(), Stop> {
    for msg in msgs {
        if matches!(&msg, ServerMsg::Frame(update) if update.commands_after() > MAX_FRAME_COMMANDS) {
            // The client would not read it.
            let reason = format!("a frame has over {MAX_FRAME_COMMANDS} commands");
            refuse_and_drain(link, &reason);
            return Err(Stop::Failed(reason));
        }
        if let ServerMsg::FontRef { digest, .. } | ServerMsg::ImageRef { digest, .. } = &msg {
            named.insert(*digest);
        }
        match encode_within(&msg, limit) {
            Ok(bytes) => ordered.push_back(Outgoing::message(bytes)),
            Err(e) if matches!(msg, ServerMsg::Frame(_)) => {
                // The client cannot go on without the frame, so it is told why, and the session ends.
                let reason = format!("a frame is over the {limit} byte limit");
                refuse_and_drain(link, &reason);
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
    use super::*;

    const APP: &str = r#"
        function App() {
            return <span>Accept</span>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    #[test]
    fn a_thread_the_system_will_not_start_ends_the_connection_and_no_panic() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || Link::connect(addr).unwrap());
        let mut link = Link::accept(listener.accept().unwrap().0).unwrap();
        // No system reserves a stack of this size.
        let builder = thread::Builder::new().stack_size(usize::MAX / 4);
        let (value, left) = while_starting(&mut link, Heartbeat::default(), builder, || 7);
        assert_eq!(value, 7);
        assert!(left.as_deref().is_some_and(|reason| reason.starts_with("no thread")), "{left:?}");
        drop(client.join());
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
        thread::spawn(move || {
            let _ = serve_from(accept, app, Options::default());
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
