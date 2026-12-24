//! The resume protocol, over raw connections with no client library: a dropped session comes back with its state and its input
//! runs once; a token that is wrong or never issued gets a new session; an expired session is told as such; a live token is
//! refused; the parked sessions are capped; a silent client is dropped by the heartbeat and its session waits for it.

mod common;

use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use aura_render::DisplayCommand;
use ract_net::{Heartbeat, Link};
use ract_remote::{
    decode, encode, AssetPolicy, Button, ClientMsg, Event, InputEvent, Mirror, PointerMode, Resume, ServerMsg, Token,
    PROTOCOL_VERSION,
};
use ract_server::{serve, AppSpec, Options};

const APP: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        return (
            <div>
                <span>Count {count}</span>
                <button onClick={() => setCount(count + 1)}>Click</button>
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// Starts a server with `options` on an ephemeral loopback port, and returns its address.
fn start(options: Options) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    addr
}

fn options() -> Options {
    Options {
        max_connections: 4,
        park_for: Duration::from_secs(60),
        max_parked: 4,
        heartbeat: Heartbeat::default(),
        pointer: PointerMode::Events,
        assets: AssetPolicy::default(),
        ..common::options()
    }
}

/// What the server said about a connection's session in its welcome.
struct Welcome {
    token: Token,
    resume: Resume,
    input_seq: u64,
}

/// A client with no window: a connection, the mirror it draws into, and the heartbeat it keeps.
struct Peer {
    link: Link,
    mirror: Mirror,
    heartbeat: Heartbeat,
}

impl Peer {
    /// Connects, says hello with `resume`, and waits for the welcome. Fails if the server closes the connection instead, as it
    /// does for a token that is live.
    fn connect(addr: SocketAddr, resume: Option<Token>) -> Result<(Peer, Welcome), String> {
        let link = Link::connect(addr).map_err(|e| e.to_string())?;
        let mut peer = Peer { link, mirror: Mirror::default(), heartbeat: Heartbeat::default() };
        let hello = ClientMsg::Hello { version: PROTOCOL_VERSION, width: 400, height: 300, scale: 1.0, resume, max_asset_bytes: u64::MAX };
        peer.link.queue(encode(&hello).map_err(|e| e.to_string())?);
        let deadline = Instant::now() + Duration::from_secs(10);
        let msg = peer.next(deadline)?.ok_or_else(|| "no welcome in time".to_string())?;
        match msg {
            ServerMsg::Welcome { token, resume, input_seq, .. } => {
                peer.mirror.begin(resume == Resume::Resumed);
                Ok((peer, Welcome { token, resume, input_seq }))
            }
            other => Err(format!("the first message was not a welcome: {other:?}")),
        }
    }

    /// The next message from the server, or `None` if none came before `deadline`. The socket is serviced and the heartbeat
    /// kept on every call, as a live client does.
    fn next(&mut self, deadline: Instant) -> Result<Option<ServerMsg>, String> {
        loop {
            self.link.service().map_err(|e| e.to_string())?;
            self.link.keep_alive(self.heartbeat).map_err(|e| e.to_string())?;
            if let Some(bytes) = self.link.recv().map_err(|e| e.to_string())? {
                let msg: ServerMsg = decode(&bytes).map_err(|e| e.to_string())?;
                return Ok(Some(msg));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Sends one input event with its number.
    fn send(&mut self, seq: u64, event: Event) {
        let bytes = encode(&ClientMsg::Input(InputEvent { seq, event })).expect("an input event encodes");
        self.link.queue(bytes);
    }

    /// Presses and releases the left button on the centre of the text `label`, with the numbers `seq` and `seq + 1`.
    fn click(&mut self, seq: u64, label: &str) {
        let (x, y) = centre(self.mirror.display(), label).expect("the label is on screen");
        self.send(seq, Event::PointerDown { button: Button::Left, x, y });
        self.send(seq + 1, Event::PointerUp { button: Button::Left, x, y });
    }

    /// Applies what the server sends until `text` is on screen.
    fn wait_for_text(&mut self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !has_text(self.mirror.display(), text) {
            assert!(Instant::now() < deadline, "no frame showed {text:?}");
            if let Some(msg) = self.next(deadline).expect("the connection") {
                self.mirror.apply(msg).expect("a message the mirror takes");
            }
        }
    }

    /// Applies what the server sends for `span`.
    fn read_for(&mut self, span: Duration) {
        let end = Instant::now() + span;
        while Instant::now() < end {
            if let Some(msg) = self.next(end).expect("the connection") {
                self.mirror.apply(msg).expect("a message the mirror takes");
            }
        }
    }
}

fn has_text(display: &[DisplayCommand], label: &str) -> bool {
    display.iter().any(|cmd| matches!(cmd, DisplayCommand::Text { text, .. } if text.as_str() == label))
}

fn centre(display: &[DisplayCommand], label: &str) -> Option<(f32, f32)> {
    display.iter().find_map(|cmd| match cmd {
        DisplayCommand::Text { rect, text, .. } if text.as_str() == label => {
            Some((rect.x + rect.width / 2.0, rect.y + rect.height / 2.0))
        }
        _ => None,
    })
}

/// Resumes a session as a client does after a drop. The server may still hold the old connection for a moment, and it refuses
/// a live token, so the attempt is repeated until it is served.
fn reconnect(addr: SocketAddr, token: &Token) -> (Peer, Welcome) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match Peer::connect(addr, Some(token.clone())) {
            Ok(found) => return found,
            Err(e) => {
                assert!(Instant::now() < deadline, "no welcome to a resume: {e}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn a_dropped_client_resumes_its_session_and_its_input_runs_once() {
    let addr = start(options());
    let (mut first, welcome) = Peer::connect(addr, None).expect("a first session");
    assert_eq!(welcome.resume, Resume::New);
    assert_eq!(welcome.input_seq, 0);
    first.wait_for_text("Count 0");
    first.click(1, "Click");
    first.wait_for_text("Count 1");
    drop(first);

    let (mut again, back) = reconnect(addr, &welcome.token);
    assert_eq!(back.resume, Resume::Resumed, "the session came back");
    assert_eq!(back.input_seq, 2, "the click's two events ran before the drop");
    assert_eq!(back.token, welcome.token, "the session keeps its token");
    again.wait_for_text("Count 1");

    // The client resends the click it is not sure of, then clicks once more. The resent one must not run.
    again.click(1, "Click");
    again.click(3, "Click");
    again.wait_for_text("Count 2");
    again.read_for(Duration::from_millis(500));
    assert!(has_text(again.mirror.display(), "Count 2"), "an input ran twice: the count moved past 2");
}

fn a_token_that_is_wrong_or_never_issued_gets_a_new_session() {
    let addr = start(options());
    let (mut first, welcome) = Peer::connect(addr, None).expect("a first session");
    first.wait_for_text("Count 0");
    first.click(1, "Click");
    first.wait_for_text("Count 1");
    drop(first);

    let mut wrong = welcome.token.0.clone();
    wrong[0] ^= 0xff;
    let (mut other, back) = Peer::connect(addr, Some(Token(wrong))).expect("a session for the wrong token");
    assert_eq!(back.resume, Resume::Expired, "a wrong token is told it expired");
    assert_eq!(back.input_seq, 0);
    assert_ne!(back.token, welcome.token, "the new session has a new token");
    other.wait_for_text("Count 0");
    drop(other);

    let (_short, back) = Peer::connect(addr, Some(Token(vec![1, 2, 3]))).expect("a session for a short token");
    assert_eq!(back.resume, Resume::Expired, "a token of the wrong length is told it expired");
}

fn an_expired_session_is_told_to_its_client_which_gets_a_new_one() {
    let addr = start(Options { park_for: Duration::from_millis(300), ..options() });
    let (mut first, welcome) = Peer::connect(addr, None).expect("a first session");
    first.wait_for_text("Count 0");
    first.click(1, "Click");
    first.wait_for_text("Count 1");
    drop(first);

    thread::sleep(Duration::from_millis(900));
    let (mut again, back) = Peer::connect(addr, Some(welcome.token.clone())).expect("a session after expiry");
    assert_eq!(back.resume, Resume::Expired, "the parked session was gone");
    assert_eq!(back.input_seq, 0, "the new session has run no input");
    assert_ne!(back.token, welcome.token);
    again.wait_for_text("Count 0");
}

fn a_live_token_is_refused_until_its_connection_drops() {
    let addr = start(options());
    let (mut first, welcome) = Peer::connect(addr, None).expect("a first session");
    first.wait_for_text("Count 0");

    assert!(Peer::connect(addr, Some(welcome.token.clone())).is_err(), "a live session took a second connection");
    // The first connection is unaffected by the refused one.
    first.click(1, "Click");
    first.wait_for_text("Count 1");

    drop(first);
    let (mut again, back) = reconnect(addr, &welcome.token);
    assert_eq!(back.resume, Resume::Resumed, "the session resumes once its connection has dropped");
    again.wait_for_text("Count 1");
}

fn the_parked_sessions_are_capped_and_the_oldest_makes_room_for_the_newest() {
    let addr = start(Options { max_parked: 2, ..options() });
    let (mut a, welcome_a) = Peer::connect(addr, None).expect("session A");
    a.wait_for_text("Count 0");
    let (mut b, welcome_b) = Peer::connect(addr, None).expect("session B");
    b.wait_for_text("Count 0");
    let (mut c, welcome_c) = Peer::connect(addr, None).expect("session C");
    c.wait_for_text("Count 0");

    // A parks first, then B: both places are taken. C parks last, and finds the places full: A, which has waited longest, is
    // forgotten to make room for it. B and C keep their places.
    drop(a);
    thread::sleep(Duration::from_millis(300));
    drop(b);
    thread::sleep(Duration::from_millis(300));
    drop(c);
    thread::sleep(Duration::from_millis(300));

    let (_a_again, back_a) = reconnect(addr, &welcome_a.token);
    assert_eq!(back_a.resume, Resume::Expired, "the session that waited longest kept its place");
    let (_b_again, back_b) = reconnect(addr, &welcome_b.token);
    assert_eq!(back_b.resume, Resume::Resumed, "a session that kept its place was lost");
    let (_c_again, back_c) = reconnect(addr, &welcome_c.token);
    assert_eq!(back_c.resume, Resume::Resumed, "the newest session was not parked");
}

fn a_silent_client_is_dropped_by_the_heartbeat_and_its_session_waits_for_it() {
    let heartbeat = Heartbeat { every: Duration::from_millis(100), silence: Duration::from_millis(500) };
    let addr = start(Options { heartbeat, ..options() });
    let (mut quiet, welcome) = Peer::connect(addr, None).expect("a first session");
    quiet.heartbeat = heartbeat;
    quiet.wait_for_text("Count 0");

    // The client stops: it neither reads nor pings, and it does not close. The server hears nothing and drops the connection.
    thread::sleep(Duration::from_millis(1500));
    let closed = quiet.next(Instant::now() + Duration::from_secs(2));
    assert!(closed.is_err(), "the server kept a silent connection open: {closed:?}");
    drop(quiet);

    let (_back, resumed) = reconnect(addr, &welcome.token);
    assert_eq!(resumed.resume, Resume::Resumed, "a silent client's session was not kept for it");
}

in_both_isolations!(
    a_dropped_client_resumes_its_session_and_its_input_runs_once,
    a_token_that_is_wrong_or_never_issued_gets_a_new_session,
    an_expired_session_is_told_to_its_client_which_gets_a_new_one,
    a_live_token_is_refused_until_its_connection_drops,
    the_parked_sessions_are_capped_and_the_oldest_makes_room_for_the_newest,
    a_silent_client_is_dropped_by_the_heartbeat_and_its_session_waits_for_it,
);
