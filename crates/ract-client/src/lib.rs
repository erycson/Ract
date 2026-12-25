//! The client of remote rendering (steps 3 and 4 of `core/docs/REMOTE.md`). It connects to a `ract-server`, shows its app, and
//! sends back the input. It has no JS engine. A server in `PointerMode::Tree`, the default, sends the tree of each screen, and
//! the client lays it out, paints it and runs its input itself (see `TreeScreen`). A server in another mode sends display
//! lists, which the client keeps and draws.
//!
//! A connection can drop. A closed socket is noticed at once. A server that only says nothing may be busy: after the
//! heartbeat's silence the client says it is not answering, and after `ClientOptions::dead_after` it counts the connection
//! as dropped. The client then reconnects with a backoff, presenting the session's token so that the server resumes the
//! session. Until the connection is up again, what the window shows is the overlay: by default a banner over the last frame,
//! and `set_overlay` replaces it. Input sent while the client is not connected is discarded, unless
//! `ClientOptions::queue_limit` keeps it to send after the resume. Input is numbered, so the server never runs an event twice
//! even when the client sends it again.
//!
//! What another attempt would not change is final: `poll` fails with the reason, and nothing is retried. That is a server that
//! runs another protocol version, one whose certificate the client does not accept, one that does not accept the client's
//! credential, and one that has TLS where the client has none or the other way around.
//!
//! `Client` is the connection without a window: the tests and the measurements use it. The binary adds a window (Windows),
//! which draws the list with `aura-render`.

mod assets;
mod banner;
pub mod measure;
mod target;
#[cfg(test)]
mod tests_retained;
#[cfg(test)]
mod tests_tree;
mod tree;

use std::collections::{HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use aura_core::runner::FrameText;
use aura_core::{ComputedRect, ElementState, MouseButton, WindowEvent};
use aura_render::DisplayCommand;
use ract_net::{Heartbeat, Link, NetError, Waiter};
pub use ract_net::{Endpoint, Fingerprint, TlsConnector};
pub use ract_remote::{PointerMode, Resume};
use ract_remote::{
    asset_url, decode, encode, refused_version, Assembler, Button, ChunkOf, ClientMsg, DecodeQueue, Digest, Event, InputEvent,
    Mirror, ServerMsg, Token, Via, DEFAULT_MAX_ASSET_BYTES, PROTOCOL_VERSION,
};

pub use assets::Assets;
use assets::{parse_hosts, read_local, Fetcher};
pub use banner::banner;
pub use target::{Credential, Target};
pub use tree::{TreeScreen, MAX_PENDING_ACTS};

/// How long `Client::connect` waits for a server to answer. An app that is starting is waited for longer (`start_timeout`).
const CONNECT_WAIT: Duration = Duration::from_secs(10);

/// The files fetched from URLs at one time, each on its own thread. The others wait for a later poll.
const MAX_FETCHES: usize = 4;
/// The files asked of the server and not yet answered, at most. The others wait for their turn.
const MAX_PENDING_WANTS: usize = 64;
/// The most points of one pointer path that wait for an ack. Past it the oldest are dropped.
const MAX_PATH: usize = 32;

/// What the client knows about its connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    /// The first connection is being made.
    Connecting,
    /// Connected, with the session running.
    Online,
    /// Connected, but the server has said nothing for the heartbeat's silence. The connection is kept.
    Unanswered,
    /// The connection dropped, and the client is trying to resume the session.
    Reconnecting,
    /// Connecting has failed for longer than `ClientOptions::offline_after`. The client keeps trying.
    Offline,
    /// The server is there and cannot tell now whose the client's credential is, as its login service does not answer. The
    /// client keeps trying.
    Unchecked,
    /// The server closes the connection before it says anything: it is busy, or it has all the connections it takes, in all or
    /// from this address. The client keeps trying. Known only over TLS.
    Busy,
    /// The server no longer had the session, so it started a new one. Shown until the new session's first frame.
    Expired,
}

/// What became of an input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Sent to the server, with this number.
    Sent(u64),
    /// Kept to send once the connection is back, with this number. In `PointerMode::Tree` also an act that waits for the ones
    /// before it to be answered. The number is then the one it gets if no scroll goes up in front of it.
    Queued(u64),
    /// Dropped: the client is not connected and does not queue input, or it keeps as much as it may.
    Discarded,
}

/// The connection's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientOptions {
    /// How often the client pings, and how long the server may be silent before the client says it does not answer.
    pub heartbeat: Heartbeat,
    /// How long the server may be silent before the connection counts as dropped.
    pub dead_after: Duration,
    /// How long the server may be silent during one attempt. A server starting the app pings while it does.
    pub attempt_timeout: Duration,
    /// How long one attempt may take, from the start of the connection to the server's welcome, which comes once the app has
    /// started.
    pub start_timeout: Duration,
    /// The first wait between two attempts. It doubles after each failure, up to `backoff_max`. It is the most the client
    /// waits: a part of it, half at the most, is taken off by chance.
    pub backoff: Duration,
    pub backoff_max: Duration,
    /// How long the client may fail to connect before it says `Offline`.
    pub offline_after: Duration,
    /// How many input events are kept to send in order after a resume. 0 discards input while not connected. In
    /// `PointerMode::Tree` it is the acts made while not connected, at most `tree::MAX_WAITING_ACTS`, and the text typed in one
    /// input without a break is one act. Past the limit a new act is refused, and the banner shows why. The acts that were
    /// sent and not answered are kept besides.
    pub queue_limit: usize,
    /// The largest font, image or frame taken from the server or a URL, in bytes.
    pub max_asset_bytes: usize,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            heartbeat: Heartbeat::default(),
            dead_after: Duration::from_secs(30),
            attempt_timeout: Duration::from_secs(5),
            start_timeout: Duration::from_secs(120),
            backoff: Duration::from_millis(250),
            backoff_max: Duration::from_secs(5),
            offline_after: Duration::from_secs(10),
            queue_limit: 0,
            max_asset_bytes: DEFAULT_MAX_ASSET_BYTES,
        }
    }
}

/// What a poll took in: the bytes of each kind of message, and how many frames.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Received {
    pub frame_bytes: usize,
    pub frames: usize,
    pub image_bytes: usize,
    /// Font files and the sans family.
    pub font_bytes: usize,
    /// Bytes of files the client asked the server for, because it could not get them from its folder or a URL.
    pub asset_bytes: usize,
}

impl Received {
    fn add(&mut self, other: Received) {
        self.frame_bytes += other.frame_bytes;
        self.frames += other.frames;
        self.image_bytes += other.image_bytes;
        self.font_bytes += other.font_bytes;
        self.asset_bytes += other.asset_bytes;
    }
}

/// What the window draws over the last frame for a state. The width and height are the window's in CSS pixels, the units of
/// the display list. Empty when there is nothing to say.
pub type Overlay = Box<dyn Fn(ConnState, f32, f32) -> Vec<DisplayCommand>>;

/// A connection to a server, with the client's copy of what it sends and the state of the connection.
pub struct Client {
    target: Target,
    options: ClientOptions,
    /// The window's size and scale as the last resize sent them. A new connection's hello carries them.
    size: (u32, u32, f32),
    state: ConnState,
    /// When the current outage began, or the start.
    since: Instant,
    state_changed: bool,
    /// Whether a session has started, so that a drop is the loss of a session and not a failed first attempt.
    had_session: bool,
    token: Option<Token>,
    link: Option<Link>,
    /// The attempt in progress, which runs on its own thread so that `poll` never waits for the network.
    attempt: Option<Receiver<Result<(Link, ServerMsg), Failed>>>,
    /// The message of the server's refusal, once it has refused the client. A refused client is finished: every poll fails
    /// with the message.
    refused: Option<String>,
    next_attempt: Instant,
    wait: Duration,
    mirror: Mirror,
    /// The pieces of what the server sends in more than one message, and the bytes of the pieces of the incomplete message.
    assembler: Assembler,
    chunked: usize,
    /// Where the app's files come from (see `Assets`), and the fetcher that reads the URL ones from the listed hosts.
    assets: Assets,
    fetcher: Arc<Fetcher>,
    /// The digests of the files being fetched, one thread each, and the results as they come in.
    fetching: HashSet<Digest>,
    fetched_tx: Sender<(Digest, Result<Vec<u8>, String>)>,
    fetched_rx: Receiver<(Digest, Result<Vec<u8>, String>)>,
    /// The digests the client has asked of the server, or failed to get, on this connection. They are not tried again until the
    /// next connection, so a file that cannot be had is not read or fetched over and over.
    settled: HashSet<Digest>,
    /// The files to ask the server for, and those asked and not yet answered (at most `MAX_PENDING_WANTS`).
    to_want: VecDeque<Digest>,
    wanted: HashSet<Digest>,
    seq: u64,
    /// Input and acts that the session may not have run yet, by number: at most `queue_limit` events, or
    /// `tree::MAX_PENDING_ACTS` acts. After a resume the ones the
    /// session already ran are dropped, and the rest go out again.
    pending: VecDeque<(u64, ClientMsg)>,
    /// The screen of a server in `PointerMode::Tree`. None in the other modes, whose screen is the mirror's.
    tree: Option<TreeScreen>,
    /// Where the pointer is, in CSS pixels, as the last event that carried a position said.
    pointer: Option<(f32, f32)>,
    /// Where the server's pointer is once the pointer messages sent so far have run: the last point of them. None when the
    /// client does not know it, as at the start of a connection. The server hears the pointer only when a box or a hover
    /// state needs it, so this can be behind `pointer`.
    pointer_end: Option<(f32, f32)>,
    /// The number of the pointer message on its way to the server, until its ack comes. There is at most one.
    pointer_in_flight: Option<u64>,
    /// The points of the pointer path that wait for the ack, in order: the last one is where the pointer is. Only filled
    /// while a message is in flight.
    pointer_wait: Vec<(f32, f32)>,
    /// Whether the server's pointer is not known, after a reconnect: the next pointer position goes up whatever the mirror says.
    pointer_unknown: bool,
    /// How many pointer messages have gone up, which the tests count.
    pointer_sent: u64,
    /// How the server takes the input, as its welcome said. `Events` until a connection says otherwise.
    pointer_mode: PointerMode,
    /// What the polls of `connect` took in. `connect` returns without them, so the first `wait_frame` reports them: a first
    /// frame that arrives while the client connects is not lost.
    unreported: Received,
    overlay: Overlay,
    on_state: Option<Box<dyn FnMut(ConnState)>>,
}

/// The pointer position that an event carries, if it carries one.
fn position_of(event: &Event) -> Option<(f32, f32)> {
    match *event {
        Event::PointerMove { x, y }
        | Event::PointerPath { x, y, .. }
        | Event::PointerDown { x, y, .. }
        | Event::PointerUp { x, y, .. }
        | Event::Wheel { x, y, .. }
        | Event::Choose { x, y, .. } => Some((x, y)),
        _ => None,
    }
}

impl Client {
    /// Starts a connection to `target`, an address or a `Target`, for a window of `width` x `height` device pixels at `scale`. Nothing is waited for: the
    /// connection is made by `poll`, and it is made again by itself after a drop.
    pub fn start(target: impl Into<Target>, width: u32, height: u32, scale: f32, options: ClientOptions) -> Self {
        let now = Instant::now();
        let (fetched_tx, fetched_rx) = mpsc::channel();
        // Pictures are decoded off the thread that polls, which is the window's.
        let mut mirror = Mirror::default();
        mirror.set_decoder(DecodeQueue::new());
        Self {
            target: target.into(),
            options,
            size: (width, height, scale),
            state: ConnState::Connecting,
            since: now,
            state_changed: false,
            had_session: false,
            token: None,
            link: None,
            attempt: None,
            refused: None,
            next_attempt: now,
            wait: options.backoff,
            mirror,
            assembler: Assembler::new(options.max_asset_bytes),
            chunked: 0,
            assets: Assets::default(),
            fetcher: Arc::new(Fetcher::new(Vec::new(), options.max_asset_bytes)),
            fetching: HashSet::new(),
            fetched_tx,
            fetched_rx,
            settled: HashSet::new(),
            to_want: VecDeque::new(),
            wanted: HashSet::new(),
            seq: 0,
            pending: VecDeque::new(),
            tree: None,
            pointer: None,
            pointer_end: None,
            pointer_in_flight: None,
            pointer_wait: Vec::new(),
            pointer_unknown: false,
            pointer_sent: 0,
            pointer_mode: PointerMode::Events,
            unreported: Received::default(),
            overlay: Box::new(banner),
            on_state: None,
        }
    }

    /// Sets where the app's files come from: the folder that files from the server's `Via::Local` are read from, and the hosts
    /// that `Via::Url` files may be fetched from. Call it before the first poll. A host that cannot be read is an error.
    pub fn set_assets(&mut self, assets: Assets) -> Result<(), String> {
        self.fetcher = Arc::new(Fetcher::new(parse_hosts(&assets.hosts)?, self.options.max_asset_bytes));
        self.assets = assets;
        Ok(())
    }

    /// Connects, and waits until the first connection is up. Fails after 10 seconds. Used by tests and measurements.
    pub fn connect(target: impl Into<Target>, width: u32, height: u32, scale: f32) -> Result<Self, String> {
        Self::connect_with(target, width, height, scale, Assets::default())
    }

    /// `connect`, with the app's files taken from `assets`.
    pub fn connect_with(
        target: impl Into<Target>,
        width: u32,
        height: u32,
        scale: f32,
        assets: Assets,
    ) -> Result<Self, String> {
        let mut client = Self::start(target, width, height, scale, ClientOptions::default());
        client.set_assets(assets)?;
        let deadline = Instant::now() + CONNECT_WAIT;
        while client.state != ConnState::Online {
            let got = client.poll()?;
            client.unreported.add(got);
            // An attempt still in progress is a server that is there and starting the app: it has its own deadlines.
            if Instant::now() >= deadline && client.attempt.is_none() {
                let server = client.target.endpoint();
                let why = match client.state {
                    ConnState::Unchecked => ": it cannot check the credential now (HTTP 503)",
                    ConnState::Busy => ": it refuses the connection, as it is busy or at its limit of connections",
                    _ => "",
                };
                return Err(format!("no connection to {server} within {} s{why}", CONNECT_WAIT.as_secs()));
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(client)
    }

    /// The connection's state.
    pub fn state(&self) -> ConnState {
        self.state
    }

    /// Calls `f` each time the state changes. The application's own reaction to a drop goes here.
    pub fn on_state(&mut self, f: impl FnMut(ConnState) + 'static) {
        self.on_state = Some(Box::new(f));
    }

    /// Replaces the overlay, which is drawn over the last frame for each state. The default is `banner`.
    pub fn set_overlay(&mut self, f: impl Fn(ConnState, f32, f32) -> Vec<DisplayCommand> + 'static) {
        self.overlay = Box::new(f);
    }

    /// What the overlay draws now, in a window of `width` x `height` CSS pixels.
    pub fn overlay(&self, width: f32, height: f32) -> Vec<DisplayCommand> {
        (self.overlay)(self.state, width, height)
    }

    /// Whether the state changed since the last call. The window draws again when it has.
    pub fn take_state_changed(&mut self) -> bool {
        std::mem::take(&mut self.state_changed)
    }

    /// Sends one input event, with the next sequence number. While the client is not connected the event is queued or
    /// discarded, as `ClientOptions::queue_limit` says. In `PointerMode::Tree` only a resize or a scroll goes up as it is:
    /// any other event runs in the client's screen, and the delivery is that of the acts it made, or `Discarded` for none.
    pub fn send(&mut self, event: Event) -> Result<Delivery, String> {
        if let Event::Resize { width, height, scale } = event {
            self.size = (width, height, scale);
        }
        if self.tree.is_some() && !matches!(event, Event::Resize { .. } | Event::Scroll { .. }) {
            return Ok(self.tree_input(&event)?.unwrap_or(Delivery::Discarded));
        }
        let prev = self.pointer;
        let at = position_of(&event);
        if let Some((x, y)) = at {
            self.locate(x, y);
        }
        if let Event::PointerMove { x, y } = event {
            if self.pointer_mode == PointerMode::Stream {
                return Ok(match self.stream_move(x, y)? {
                    Some(seq) => Delivery::Sent(seq),
                    None => Delivery::Discarded,
                });
            }
            // A pointer move joins the path to the server, as `move_pointer` sends it, rather than going up as it is.
            if self.link.is_none() {
                return Ok(Delivery::Discarded);
            }
            return Ok(match self.reach((x, y), prev, false)? {
                Some(seq) => Delivery::Sent(seq),
                None => Delivery::Queued(self.seq),
            });
        }
        // A press, wheel turn or choice moves the server's pointer to its own position, so the path to that position goes up
        // first, and the event after it. In stream mode every move has gone up already, and the event carries its position.
        // The server first hears the offset of each view the client has moved, so the event lands where the client showed it.
        if matches!(event, Event::PointerDown { .. } | Event::PointerUp { .. } | Event::Choose { .. } | Event::Wheel { .. })
            && self.pointer_mode == PointerMode::Events
        {
            self.sync_scrolls()?;
        }
        if let (Some(at), PointerMode::Events) = (at, self.pointer_mode) {
            self.reach(at, prev, true)?;
        }
        self.seq += 1;
        let seq = self.seq;
        let online = self.link.is_some();
        let kept = self.options.queue_limit > 0;
        if !online && !kept {
            return Ok(Delivery::Discarded);
        }
        let input = ClientMsg::Input(InputEvent { seq, event });
        if online {
            let bytes = encode(&input).map_err(|e| e.to_string())?;
            if let Some(link) = self.link.as_mut() {
                link.queue(bytes);
            }
        }
        // The kept acts of a tree have their own limit, and none makes way for a size: a resume sends the size as it is then.
        if kept && self.tree.is_none() {
            self.keep(seq, input);
        }
        if online {
            self.flush();
            return Ok(Delivery::Sent(seq));
        }
        Ok(Delivery::Queued(seq))
    }

    /// Takes one input event of the window. An open select's popup takes what is its own, with no message, and a choice is
    /// the only thing it sends. Anything else is sent as `send` sends it. Returns the delivery when an event went up.
    pub fn input(&mut self, event: Event) -> Result<Option<Delivery>, String> {
        if self.tree.is_some() {
            return Ok(Some(self.send(event)?).filter(|delivery| *delivery != Delivery::Discarded));
        }
        // In stream mode the client resolves nothing: the server takes every input, a select's popup included.
        if self.pointer_mode == PointerMode::Stream {
            return self.send(event).map(Some);
        }
        // A wheel turn carries the pointer, so the pointer moves as a move does before the turn is taken or sent.
        if let Event::Wheel { x, y, .. } = event {
            self.move_pointer(x, y)?;
        }
        match self.mirror.route(event) {
            Some(event) => self.send(event).map(Some),
            None => Ok(None),
        }
    }

    /// Sends the server the offset of each view the client has moved, where the server has not heard it. Each goes up as an
    /// `Event::Scroll`, so the server's views are at those offsets before the event that follows.
    fn sync_scrolls(&mut self) -> Result<(), String> {
        for (id, offset) in self.mirror.take_scroll_syncs() {
            self.send(Event::Scroll { id, offset })?;
        }
        Ok(())
    }

    /// Moves the pointer to (x, y), in CSS pixels. In events mode the hover states the client can resolve change at once, in
    /// the mirror. The server hears the pointer only when the move reaches a box that takes a pointer, or when a hover state
    /// needs it: then the move goes up with the points of the boxes it crosses, and at most one is unanswered at a time. In
    /// stream mode every move goes up as it happens. Returns the delivery when a message was sent now, None when none was.
    pub fn move_pointer(&mut self, x: f32, y: f32) -> Result<Option<Delivery>, String> {
        if self.tree.is_some() {
            return self.tree_input(&Event::PointerMove { x, y });
        }
        let prev = self.pointer;
        self.locate(x, y);
        if self.pointer_mode == PointerMode::Stream {
            return Ok(self.stream_move(x, y)?.map(Delivery::Sent));
        }
        Ok(self.reach((x, y), prev, false)?.map(Delivery::Sent))
    }

    /// Sends a pointer move as it happens, with no wait for the answer to the one before it. Nothing goes up while the
    /// connection is down: a pointer move is not kept.
    fn stream_move(&mut self, x: f32, y: f32) -> Result<Option<u64>, String> {
        if self.link.is_none() {
            return Ok(None);
        }
        self.put(Event::PointerMove { x, y }).map(Some)
    }

    /// Where the pointer is, in CSS pixels, once it has been known. The wheel carries it.
    pub fn pointer(&self) -> Option<(f32, f32)> {
        self.pointer
    }

    /// Records where the pointer is, and resolves the hover states it changes in the mirror.
    fn locate(&mut self, x: f32, y: f32) {
        self.pointer = Some((x, y));
        // In stream mode the server resolves the hover states, so the mirror does not.
        if self.pointer_mode == PointerMode::Events {
            self.mirror.pointer(x, y);
        }
    }

    /// Sends the pointer to the server, if the server needs it and does not have it yet. Returns the delivery, if it sent one.
    fn sync_pointer(&mut self) -> Result<Option<Delivery>, String> {
        // The acts say what the pointer did, so the server of a tree never hears where it is.
        if self.pointer_mode == PointerMode::Tree {
            return Ok(None);
        }
        if self.pointer_mode == PointerMode::Stream {
            // Every move goes up as it happens, so the server only lacks the pointer after a resume, when the moves made while
            // away were not kept. Then the position goes up once.
            if !std::mem::take(&mut self.pointer_unknown) {
                return Ok(None);
            }
            let Some((x, y)) = self.pointer else { return Ok(None) };
            return self.put(Event::PointerMove { x, y }).map(|seq| Some(Delivery::Sent(seq)));
        }
        let Some(to) = self.pointer else { return Ok(None) };
        Ok(self.reach(to, Some(to), false)?.map(Delivery::Sent))
    }

    /// Brings the server's pointer to `to`, which the pointer reached from `from`, when the path between them crosses a box
    /// that takes a pointer, or a hover state needs it. `from` is the pointer's previous position. A move that touched no box
    /// sends nothing, so the server stays where it last heard the pointer, and that place is outside every box: either the
    /// server is at `from`, or the server is at an earlier point that is outside too. Either way the crossings of this move
    /// are those from `from`. `positioned` is
    /// set for a press, wheel turn or choice, which moves the server's pointer itself, so the server's position must be `to`
    /// once it has run. At most one message is unanswered: a path that comes while one waits is added to the path that
    /// waits, so the latest position wins and no crossing is lost. Returns the number of the message when one went up now.
    fn reach(&mut self, to: (f32, f32), from: Option<(f32, f32)>, positioned: bool) -> Result<Option<u64>, String> {
        if self.link.is_none() {
            // Nothing is kept while the client is away. The next connection sends the pointer's position first.
            self.pointer_unknown = true;
            return Ok(None);
        }
        let forced = std::mem::take(&mut self.pointer_unknown);
        if !forced && self.pointer_end == Some(to) {
            return Ok(None);
        }
        let mut path = if forced {
            Some(vec![to])
        } else {
            self.mirror.pointer_path(from, to).or_else(|| self.mirror.needs_pointer().then(|| vec![to]))
        };
        // The event moves the server's pointer to `to` now, so a path that waits must end at `to` too.
        if positioned && path.is_none() && !self.pointer_wait.is_empty() {
            path = Some(vec![to]);
        }
        let Some(path) = path else {
            if positioned {
                self.pointer_end = Some(to);
            }
            return Ok(None);
        };
        self.pointer_end = Some(to);
        match self.pointer_in_flight {
            None => self.transmit(path).map(Some),
            Some(_) => {
                self.pointer_wait.extend(path);
                let excess = self.pointer_wait.len().saturating_sub(MAX_PATH);
                self.pointer_wait.drain(..excess);
                Ok(None)
            }
        }
    }

    /// Sends a pointer path, whose last point is where the pointer is and the others are the points it crosses before that.
    /// A path with no others is a `PointerMove`. The message is then unanswered until its ack.
    fn transmit(&mut self, mut path: Vec<(f32, f32)>) -> Result<u64, String> {
        let Some((x, y)) = path.pop() else {
            return Err("a pointer path with no point".to_string());
        };
        let event = if path.is_empty() { Event::PointerMove { x, y } } else { Event::PointerPath { x, y, via: path } };
        // The server tests the path against its boxes, so the offsets the client has moved come before it, as before a press.
        self.sync_scrolls()?;
        let seq = self.put(event)?;
        self.pointer_in_flight = Some(seq);
        Ok(seq)
    }

    /// Puts a pointer message on the connection, with the next number. Nothing is kept for it: after a reconnect the pointer's
    /// position is sent again.
    fn put(&mut self, event: Event) -> Result<u64, String> {
        self.seq += 1;
        let seq = self.seq;
        self.pointer_sent += 1;
        let bytes = encode(&ClientMsg::Input(InputEvent { seq, event })).map_err(|e| e.to_string())?;
        if let Some(link) = self.link.as_mut() {
            link.queue(bytes);
        }
        self.flush();
        Ok(seq)
    }

    /// The server has run the pointer message `seq`. The path that waited for it goes up now, if one did.
    fn acked(&mut self, seq: u64) -> Result<(), String> {
        if let Some(tree) = self.tree.as_mut() {
            tree.acked(seq);
        }
        if self.pointer_in_flight != Some(seq) {
            return Ok(());
        }
        self.pointer_in_flight = None;
        let wait = std::mem::take(&mut self.pointer_wait);
        if wait.is_empty() || self.link.is_none() {
            return Ok(());
        }
        self.transmit(wait).map(|_| ())
    }

    /// How many pointer messages have gone up on this client's connections. The tests count them.
    pub fn pointer_sent(&self) -> u64 {
        self.pointer_sent
    }

    /// How the server takes the input, as its welcome said.
    pub fn pointer_mode(&self) -> PointerMode {
        self.pointer_mode
    }

    /// Does what is due on the connection: makes the attempt in progress finish, sends the pings, and applies what the server
    /// sent. A drop is not an error: the client notices it, shows it, and reconnects. Only a message that breaks the protocol
    /// is an error.
    pub fn poll(&mut self) -> Result<Received, String> {
        if let Some(message) = &self.refused {
            return Err(message.clone());
        }
        let mut got = Received::default();
        self.collect_attempt()?;
        self.collect_fetches();
        // The window polls on each tick, so what the decode threads finished is taken in at the next one.
        for digest in self.mirror.take_decoded().map_err(|e| e.to_string())? {
            self.want(digest);
        }
        if self.link.is_some() {
            self.pump(&mut got)?;
            // An answer makes room for the acts and the scrolls that waited for one.
            self.send_tree()?;
            // A new frame may have brought a hover state that only the server can paint, which needs the pointer.
            if got.frames > 0 {
                self.sync_pointer()?;
                // A frame the client holds waits for the server to hear the offset of the view it moved.
                if self.mirror.held() {
                    self.sync_scrolls()?;
                }
            }
        } else {
            self.start_attempt();
        }
        self.resolve_assets();
        Ok(got)
    }

    /// Takes in the files that the fetches brought. A file that does not hash to its digest, or that could not be fetched, is
    /// asked of the server instead.
    fn collect_fetches(&mut self) {
        while let Ok((digest, result)) = self.fetched_rx.try_recv() {
            self.fetching.remove(&digest);
            let bytes = match result {
                Ok(bytes) => bytes,
                Err(e) => {
                    eprintln!("ract-client: {e}; the server sends that file");
                    self.want(digest);
                    continue;
                }
            };
            if !self.mirror.obtain(digest, move || Some(bytes)) {
                self.want(digest);
            }
        }
    }

    /// Gets each file that the mirror still waits for from the place the server named it: the program's folder, or a listed
    /// URL. The file the server sends is asked for only when neither has it (see `want`).
    fn resolve_assets(&mut self) {
        for need in self.mirror.needs() {
            if self.settled.contains(&need.digest) || self.fetching.contains(&need.digest) {
                continue;
            }
            match need.via {
                // Asked for rather than pushed, so that a file the client has is not sent again when it reconnects.
                Via::Server => self.want(need.digest),
                Via::Local => {
                    let asked = self.assets.dir.clone().is_some_and(|dir| {
                        let path = need.path.clone();
                        self.mirror.obtain(need.digest, move || read_local(&dir, &path))
                    });
                    if !asked {
                        self.want(need.digest);
                    }
                }
                Via::Url(base) => {
                    let url = asset_url(&base, &need.path);
                    if !self.fetcher.allows(&url) {
                        eprintln!("ract-client: {url} is not on a listed host; the server sends that file");
                        self.want(need.digest);
                        continue;
                    }
                    if self.fetching.len() >= MAX_FETCHES {
                        continue;
                    }
                    self.fetching.insert(need.digest);
                    let fetcher = Arc::clone(&self.fetcher);
                    let fetched = self.fetched_tx.clone();
                    let digest = need.digest;
                    let spawned = thread::Builder::new().name("ract-fetch".to_string()).spawn(move || {
                        let _ = fetched.send((digest, fetcher.get(&url)));
                    });
                    if let Err(e) = spawned {
                        eprintln!("ract-client: no thread to fetch a file ({e}); the server sends it");
                        self.fetching.remove(&digest);
                        self.want(digest);
                    }
                }
            }
        }
    }

    /// Asks the server for the bytes of a file the client could not get itself. The request goes out with the connection, once
    /// per connection, and a connection that is not up yet sends it when it comes.
    fn want(&mut self, digest: Digest) {
        self.settled.insert(digest);
        self.to_want.push_back(digest);
        self.send_wants();
    }

    /// Sends the requests that wait, as far as `MAX_PENDING_WANTS` allows. Each answer makes room for the next.
    fn send_wants(&mut self) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        while self.wanted.len() < MAX_PENDING_WANTS {
            let Some(digest) = self.to_want.pop_front() else {
                break;
            };
            if let Ok(bytes) = encode(&ClientMsg::Want { digest }) {
                link.queue(bytes);
                self.wanted.insert(digest);
            }
        }
        self.flush();
    }

    /// Polls until a frame has arrived, and returns what the polls took in on the way. A frame that `connect` took in is
    /// reported too, so a first frame that arrives while the client connects is not lost. Fails after `timeout`.
    pub fn wait_frame(&mut self, timeout: Duration) -> Result<Received, String> {
        let deadline = Instant::now() + timeout;
        let mut got = std::mem::take(&mut self.unreported);
        loop {
            got.add(self.poll()?);
            if got.frames > 0 {
                return Ok(got);
            }
            if Instant::now() >= deadline {
                return Err("no frame arrived in time".to_string());
            }
            thread::sleep(Duration::from_micros(500));
        }
    }

    /// The client's copy of the server's output: the display list to draw, and the fonts to register.
    pub fn mirror(&self) -> &Mirror {
        &self.mirror
    }

    pub fn mirror_mut(&mut self) -> &mut Mirror {
        &mut self.mirror
    }

    /// The screen of a server in `PointerMode::Tree`, or None in the other modes.
    pub fn tree(&self) -> Option<&TreeScreen> {
        self.tree.as_ref()
    }

    /// Takes one event of the window in `PointerMode::Tree`. It runs in the client's screen as in a local window, and only the
    /// calls of the app's closures go to the server. Returns whether to draw again, and the box to repaint when nothing
    /// outside it changed. None in the other modes, whose events are `input` and `move_pointer`.
    pub fn window_event(&mut self, event: &WindowEvent) -> Result<Option<(bool, Option<ComputedRect>)>, String> {
        let Some(tree) = self.tree.as_mut() else {
            return Ok(None);
        };
        if let WindowEvent::CursorMoved { x, y } = *event {
            self.pointer = Some((x, y));
        }
        tree.set_room(if self.link.is_some() { tree::MAX_WAITING_ACTS } else { self.options.queue_limit });
        let answer = tree.input(event);
        self.send_tree()?;
        Ok(Some(answer))
    }

    /// Whether what the server sent since the last `draw_tree` changes the screen: a tree, the pixels of an image or a font.
    pub fn take_tree_changed(&mut self) -> bool {
        let assets = self.tree.is_some() && self.mirror.take_frame_changed();
        self.tree.as_ref().is_some_and(|tree| tree.changed(&self.mirror)) || assets
    }

    /// Draws the screen of a server in `PointerMode::Tree` at the window's size, with `text` as the renderer's text. The fonts
    /// that came in are registered on it first. None in the other modes, whose list is `mirror().display()`.
    pub fn draw_tree<T: FrameText>(&mut self, text: &mut T) -> Result<Option<Vec<DisplayCommand>>, String> {
        let (width, height, scale) = self.size;
        let Some(tree) = self.tree.as_mut() else {
            return Ok(None);
        };
        tree.draw(&mut self.mirror, text, (width, height), scale).map(Some).map_err(|e| e.to_string())
    }

    /// Runs an input event as the window event it stands for. A choice is made by the pointer and the keys on the popup the
    /// client opens itself, so `Event::Choose` has nothing to stand for.
    fn tree_input(&mut self, event: &Event) -> Result<Option<Delivery>, String> {
        let button = |button: Button| match button {
            Button::Left => MouseButton::Left,
            Button::Right => MouseButton::Right,
            Button::Middle => MouseButton::Middle,
        };
        let state = |down: bool| if down { ElementState::Pressed } else { ElementState::Released };
        let mut events = Vec::new();
        if let Some((x, y)) = position_of(event).filter(|at| self.pointer != Some(*at)) {
            events.push(WindowEvent::CursorMoved { x, y });
        }
        match *event {
            Event::PointerDown { button: b, x, y } => {
                events.push(WindowEvent::MouseInput { button: button(b), state: state(true), x, y });
            }
            Event::PointerUp { button: b, x, y } => {
                events.push(WindowEvent::MouseInput { button: button(b), state: state(false), x, y });
            }
            Event::Wheel { dx, dy, .. } => events.push(WindowEvent::MouseWheel { delta_x: dx, delta_y: dy }),
            Event::Key { virtual_key, down } => events.push(WindowEvent::KeyInput { virtual_key, state: state(down) }),
            Event::Char { ch } => events.push(WindowEvent::CharInput(ch)),
            _ => {}
        }
        let taken = |client: &Self| client.tree.as_ref().map_or(0, TreeScreen::acts_taken);
        let (seq, acts) = (self.seq, taken(self));
        for event in &events {
            self.window_event(event)?;
        }
        let waiting = self.tree.as_ref().map_or(0, TreeScreen::acts_waiting);
        Ok(if waiting > 0 && taken(self) > acts {
            Some(Delivery::Queued(self.seq + waiting as u64))
        } else {
            (self.seq > seq).then_some(Delivery::Sent(self.seq))
        })
    }

    /// Sends what the client's screen has for the server. While the client is not connected the acts wait in the screen for the
    /// resume, or are dropped, as `ClientOptions::queue_limit` says.
    fn send_tree(&mut self) -> Result<(), String> {
        let Some(tree) = self.tree.as_mut() else {
            return Ok(());
        };
        // The session ran the acts it answered, so a resume never sends them again.
        let first = tree.first_unanswered();
        while self.pending.front().is_some_and(|(seq, _)| first.is_none_or(|first| *seq < first)) {
            self.pending.pop_front();
        }
        let kept = self.options.queue_limit > 0;
        let Some(link) = self.link.as_mut() else {
            if !kept {
                tree.discard();
            }
            return Ok(());
        };
        let msgs = tree.take_messages(&mut self.seq);
        if msgs.is_empty() {
            return Ok(());
        }
        for msg in msgs {
            link.queue(encode(&msg).map_err(|e| e.to_string())?);
            // The scrolls are not kept: a new connection is told where every view stands. The acts have a limit of their own,
            // `tree::MAX_PENDING_ACTS`, so none is dropped for another.
            if let (ClientMsg::Act(act), true) = (&msg, kept) {
                self.pending.push_back((act.seq, msg));
            }
        }
        self.flush();
        Ok(())
    }

    /// Applies what the server sent on the connection, and checks it is alive.
    fn pump(&mut self, got: &mut Received) -> Result<(), String> {
        let mut dropped = false;
        let mut unanswered = false;
        let mut first_frame = false;
        // The acks that came in, applied once the link is no longer borrowed.
        let mut acks = Vec::new();
        if let Some(link) = self.link.as_mut() {
            if link.service().is_err() {
                dropped = true;
            }
        }
        while !dropped {
            let Some(link) = self.link.as_mut() else { break };
            match link.recv() {
                Ok(Some(bytes)) => self.receive(&bytes, got, &mut acks, &mut first_frame)?,
                Ok(None) => break,
                Err(NetError::Protocol(e)) => return Err(e),
                // The server ends the session with a reason, so there is nothing to come back to.
                Err(NetError::Refused(reason)) => {
                    let message = refusal_message(&reason);
                    self.refused = Some(message.clone());
                    return Err(message);
                }
                Err(_) => dropped = true,
            }
        }
        if let Some(link) = self.link.as_mut() {
            if !dropped {
                let silent_for = link.silent_for();
                if silent_for >= self.options.dead_after || link.keep_alive(self.options.heartbeat).is_err() {
                    dropped = true;
                }
                unanswered = silent_for >= self.options.heartbeat.silence;
            }
        }
        for seq in acks {
            self.acked(seq)?;
        }
        self.send_wants();
        if dropped {
            self.lost();
        } else if first_frame && self.state == ConnState::Expired {
            self.set_state(ConnState::Online);
        } else if unanswered && self.state == ConnState::Online {
            self.set_state(ConnState::Unanswered);
        } else if !unanswered && self.state == ConnState::Unanswered {
            self.set_state(ConnState::Online);
        }
        Ok(())
    }

    /// Takes in one message of the connection. The number of an ack goes to `acks`, and `first_frame` is set by a screen.
    fn receive(&mut self, bytes: &[u8], got: &mut Received, acks: &mut Vec<u64>, first_frame: &mut bool) -> Result<(), String> {
        let mut len = bytes.len();
        let msg: ServerMsg = decode(bytes).map_err(|e| e.to_string())?;
        // A piece is counted with what it completes. The pieces of a file are all the file's.
        match &msg {
            ServerMsg::Chunk { of: ChunkOf::Message, .. } => self.chunked += len,
            ServerMsg::Chunk { of: ChunkOf::Asset(_), .. } => got.asset_bytes += len,
            _ => {}
        }
        // A file is taken only when it was asked for: checked on its first piece, before anything is kept.
        if let ServerMsg::AssetBytes { digest, .. } | ServerMsg::Chunk { of: ChunkOf::Asset(digest), .. } = &msg {
            if !self.wanted.contains(digest) {
                return Err("the server sent a file that was not asked for".to_string());
            }
        }
        let pieced = matches!(msg, ServerMsg::Chunk { .. });
        let Some(msg) = self.assembler.take(msg).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        if pieced {
            len = match msg {
                ServerMsg::AssetBytes { .. } => 0,
                _ => std::mem::take(&mut self.chunked),
            };
        }
        match &msg {
            ServerMsg::Frame(_) if self.pointer_mode == PointerMode::Tree => {
                return Err("a frame of commands on a connection that sends screen trees".to_string());
            }
            ServerMsg::Frame(_) | ServerMsg::Tree(_) => {
                got.frame_bytes += len;
                got.frames += 1;
                *first_frame = true;
            }
            ServerMsg::Image(_) | ServerMsg::ImageRef { .. } => got.image_bytes += len,
            ServerMsg::Font { .. } | ServerMsg::FontRef { .. } | ServerMsg::Sans { .. } => got.font_bytes += len,
            ServerMsg::AssetBytes { digest, .. } => {
                got.asset_bytes += len;
                self.wanted.remove(digest);
            }
            ServerMsg::AssetUnavailable { digest, .. } => {
                self.wanted.remove(digest);
            }
            // The assembler gives no piece back.
            ServerMsg::Chunk { .. } => {}
            ServerMsg::Welcome { .. } => return Err("a second welcome on one connection".to_string()),
            ServerMsg::Ack { seq } => acks.push(*seq),
        }
        match (msg, self.tree.as_mut()) {
            (ServerMsg::Tree(update), Some(tree)) => tree.apply(update),
            (msg, _) => self.mirror.apply(msg),
        }
        .map_err(|e| e.to_string())
    }

    /// The connection is gone. The client reconnects from the start of its backoff.
    fn lost(&mut self) {
        self.link = None;
        if self.had_session && matches!(self.state, ConnState::Online | ConnState::Unanswered | ConnState::Expired) {
            self.since = Instant::now();
            self.set_state(ConnState::Reconnecting);
        }
        self.wait = self.options.backoff;
        self.next_attempt = Instant::now();
    }

    /// Writes what is queued. A failed write means the connection is gone.
    fn flush(&mut self) {
        let failed = self.link.as_mut().is_some_and(|link| link.service().is_err());
        if failed {
            self.lost();
        }
    }

    /// Keeps an event or act that the session may not have run yet, dropping the oldest past the limit.
    fn keep(&mut self, seq: u64, input: ClientMsg) {
        if self.pending.len() >= self.options.queue_limit {
            self.pending.pop_front();
        }
        self.pending.push_back((seq, input));
    }

    /// Starts an attempt if one is due and none is in progress.
    fn start_attempt(&mut self) {
        if self.attempt.is_some() || Instant::now() < self.next_attempt {
            return;
        }
        let (width, height, scale) = self.size;
        let max_asset_bytes = self.options.max_asset_bytes as u64;
        let hello = ClientMsg::Hello { version: PROTOCOL_VERSION, width, height, scale, resume: self.token.clone(), max_asset_bytes };
        let Ok(hello) = encode(&hello) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let target = self.target.clone();
        let (silence, timeout) = (self.options.attempt_timeout, self.options.start_timeout);
        let spawned = thread::Builder::new().name("ract-connect".to_string()).spawn(move || {
            let _ = tx.send(attempt(&target, hello, silence, timeout));
        });
        match spawned {
            Ok(_) => self.attempt = Some(rx),
            Err(_) => self.attempt_failed(Failed::Retry),
        }
    }

    /// Takes the result of the attempt in progress, if it has finished. A refusal is returned as the error of the poll.
    fn collect_attempt(&mut self) -> Result<(), String> {
        let Some(rx) = self.attempt.as_ref() else {
            return Ok(());
        };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => Err(Failed::Retry),
        };
        self.attempt = None;
        match outcome {
            Ok((link, welcome)) => self.adopt(link, welcome),
            Err(Failed::Refused(message)) => {
                self.refused = Some(message.clone());
                return Err(message);
            }
            // Once there was a session the interface has only gone for now, as one that is unplugged has.
            Err(Failed::NoAddress(message)) if !self.had_session => {
                self.refused = Some(message.clone());
                return Err(message);
            }
            Err(failed) => self.attempt_failed(failed),
        }
        Ok(())
    }

    /// An attempt failed: the next one waits longer, and a long outage is `Offline`.
    fn attempt_failed(&mut self, failed: Failed) {
        if matches!(failed, Failed::GivenUp) {
            // What the server had begun for this client is lost, and it was slow already: it is not asked again at once.
            self.wait = self.wait.max(self.options.backoff_max / 4);
        }
        self.next_attempt = Instant::now() + self.wait.mul_f64(spread());
        self.wait = (self.wait * 2).min(self.options.backoff_max);
        let told = match failed {
            Failed::Unchecked => Some(ConnState::Unchecked),
            Failed::Busy => Some(ConnState::Busy),
            _ => None,
        };
        if let Some(state) = told {
            self.set_state(state);
            return;
        }
        if matches!(self.state, ConnState::Unchecked | ConnState::Busy) {
            self.set_state(if self.had_session { ConnState::Reconnecting } else { ConnState::Connecting });
        }
        if matches!(self.state, ConnState::Connecting | ConnState::Reconnecting)
            && self.since.elapsed() >= self.options.offline_after
        {
            self.set_state(ConnState::Offline);
        }
    }

    /// A connection is up: the session it names is resumed, or a new one has started. Then the input kept while away goes out.
    fn adopt(&mut self, link: Link, welcome: ServerMsg) {
        let ServerMsg::Welcome { token, resume, input_seq, pointer } = welcome else {
            return;
        };
        self.link = Some(link);
        self.start_session(token, resume, input_seq, pointer);
        let kept: Vec<Vec<u8>> = self.pending.iter().filter_map(|(_, msg)| encode(msg).ok()).collect();
        if let Some(link) = self.link.as_mut() {
            for bytes in kept {
                link.queue(bytes);
            }
        }
        if resume == Resume::Resumed {
            // The window may have been resized while the connection was down. The session takes the size now.
            let (width, height, scale) = self.size;
            let _ = self.send(Event::Resize { width, height, scale });
        }
        self.flush();
    }

    /// What a new connection means for the client's copy of the screen and for the input it kept.
    fn start_session(&mut self, token: Token, resume: Resume, input_seq: u64, pointer: PointerMode) {
        self.pointer_mode = pointer;
        self.token = Some(token);
        self.had_session = true;
        // The pointer messages of the old connection may or may not have run, so none of them is waited for.
        self.pointer_in_flight = None;
        self.pointer_wait.clear();
        self.pointer_end = None;
        // A new connection may name the files again, and the server may have them now.
        self.settled.clear();
        self.to_want.clear();
        self.wanted.clear();
        self.assembler = Assembler::new(self.options.max_asset_bytes);
        self.chunked = 0;
        self.wait = self.options.backoff;
        match resume {
            Resume::New => self.mirror.begin(false),
            Resume::Resumed => self.mirror.begin(true),
            Resume::Expired => {
                self.mirror.begin(false);
                // Input for the session that is gone has nothing to act on.
                self.pending.clear();
            }
        }
        self.set_state(if resume == Resume::Expired { ConnState::Expired } else { ConnState::Online });

        // The session ran the input up to `input_seq`, so only what came after goes out, in order.
        self.pending.retain(|(seq, _)| *seq > input_seq);
        if pointer == PointerMode::Tree {
            let resent = self.pending.iter().map(|(seq, _)| *seq).collect();
            self.tree.get_or_insert_with(TreeScreen::new).begin(resume == Resume::Resumed, input_seq, &resent);
        } else {
            self.tree = None;
        }
        // A resumed session may still have its pointer where the old connection left it, and kept input may move it. Then the
        // pointer's position goes up first. A new session starts with no pointer, outside every box, and needs nothing.
        self.pointer_unknown = resume == Resume::Resumed || !self.pending.is_empty();
    }

    fn set_state(&mut self, state: ConnState) {
        if self.state == state {
            return;
        }
        self.state = state;
        self.state_changed = true;
        if let Some(on_state) = self.on_state.as_mut() {
            on_state(state);
        }
    }
}

/// Why an attempt failed. A refusal is final, the server's (it runs another protocol version, or does not take the credential)
/// or the client's (it does not accept the certificate): the next attempt would end in the same way. Any other failure is
/// tried again after the backoff.
enum Failed {
    Retry,
    /// To be tried again too, after a longer wait: the server took the hello, and this client stopped waiting for the session.
    GivenUp,
    /// To be tried again too: the server cannot check the credential now.
    Unchecked,
    /// To be tried again too: the server closed the connection before it said anything.
    Busy,
    /// To be tried again only if the server was reached before: its address is none on this machine.
    NoAddress(String),
    Refused(String),
}

/// What part of its backoff an attempt waits, from half to all of it, by chance: clients that lost a server at one moment do not
/// all come back at one moment.
fn spread() -> f64 {
    // The keys of a `RandomState` are random, and no two of them are the same.
    let chance = RandomState::new().hash_one(()) as f64 / u64::MAX as f64;
    0.5 + chance / 2.0
}

/// The message the client shows for a server's refusal. The server's version is named, when the refusal names it.
fn refusal_message(reason: &str) -> String {
    match refused_version(reason) {
        Some(server) => format!("versão incompatível: cliente {PROTOCOL_VERSION}, servidor {server}"),
        None => format!("recusado pelo servidor: {reason}"),
    }
}

/// Whether a connection that was not made may be made by trying again.
fn failed_to_connect(e: NetError, target: &Target) -> Failed {
    match e {
        NetError::Unauthorized if target.has_credential() => {
            Failed::Refused("the server does not accept this credential (HTTP 401)".to_string())
        }
        NetError::Unauthorized => {
            Failed::Refused("the server wants a credential (HTTP 401): give one with --auth-file or RACT_AUTH".to_string())
        }
        NetError::Unavailable => Failed::Unchecked,
        NetError::TurnedAway => Failed::Busy,
        NetError::Certificate(_)
        | NetError::PeerSpeaksTls
        | NetError::PeerSpeaksPlain
        | NetError::TlsConfig(_) => Failed::Refused(e.to_string()),
        NetError::Address(_) => Failed::NoAddress(e.to_string()),
        _ => Failed::Retry,
    }
}

/// One attempt: the TCP connection, the handshake, the hello, and the welcome. It runs on its own thread.
fn attempt(target: &Target, hello: Vec<u8>, silence: Duration, timeout: Duration) -> Result<(Link, ServerMsg), Failed> {
    let mut link = target.connect().map_err(|e| failed_to_connect(e, target))?;
    link.queue(hello);
    // A busy server may take long: many clients that look at their sockets every millisecond would be load of their own.
    let waiter = Waiter::new().map_err(|_| Failed::Retry)?;
    let deadline = Instant::now() + timeout;
    loop {
        link.service().map_err(|_| Failed::Retry)?;
        match link.recv() {
            Ok(Some(bytes)) => {
                let msg: ServerMsg = decode(&bytes).map_err(|_| Failed::Retry)?;
                return match msg {
                    ServerMsg::Welcome { .. } => Ok((link, msg)),
                    _ => Err(Failed::Retry),
                };
            }
            Ok(None) => {}
            Err(NetError::Refused(reason)) => return Err(Failed::Refused(refusal_message(&reason))),
            Err(_) => return Err(Failed::Retry),
        }
        if link.silent_for() >= silence || Instant::now() >= deadline {
            return Err(Failed::GivenUp);
        }
        let limit = silence.saturating_sub(link.silent_for()).min(deadline.saturating_duration_since(Instant::now()));
        waiter.wait(Some((&link, true)), limit);
    }
}

/// The centre of the first text drawn as `label`, where a pointer lands on it.
pub fn text_centre(display: &[DisplayCommand], label: &str) -> Option<(f32, f32)> {
    display.iter().find_map(|cmd| match cmd {
        DisplayCommand::Text { rect, text, .. } if text == label => Some((rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)),
        _ => None,
    })
}

/// The text drawn on the screen, in order, for tests and for the measurements.
pub fn texts(display: &[DisplayCommand]) -> Vec<String> {
    display
        .iter()
        .filter_map(|cmd| match cmd {
            DisplayCommand::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}
