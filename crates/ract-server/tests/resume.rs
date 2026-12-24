//! The resume protocol, over raw connections with no client library: a dropped session comes back with its state and its input
//! runs once; a token that is wrong or never issued gets a new session; an expired session is told as such; a live token is
//! refused; the parked sessions are capped; a silent client is dropped by the heartbeat and its session waits for it.

mod common;
mod peer;

use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use peer::{has_text, reconnect, Peer};
use ract_net::Heartbeat;
use ract_remote::{AssetPolicy, PointerMode, Resume, Token};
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

fn a_park_time_past_the_end_of_the_clock_keeps_the_session() {
    let addr = start(Options { park_for: Duration::MAX, ..options() });
    let (mut first, welcome) = Peer::connect(addr, None).expect("a first session");
    first.wait_for_text("Count 0");
    drop(first);
    thread::sleep(Duration::from_millis(300));
    let (_again, back) = reconnect(addr, &welcome.token);
    assert_eq!(back.resume, Resume::Resumed, "the session was lost");
}

fn a_live_token_is_refused_until_its_connection_drops() {
    let addr = start(options());
    let (mut first, welcome) = Peer::connect(addr, None).expect("a first session");
    first.wait_for_text("Count 0");

    // The server closes the connection, with no welcome: a client that gets none in time has not been refused.
    let refused = Peer::connect(addr, Some(welcome.token.clone())).err().expect("a live session took a second connection");
    assert!(refused.contains("Connection reset") || refused.contains("os error 10054"), "{refused}");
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
    a_park_time_past_the_end_of_the_clock_keeps_the_session,
    the_parked_sessions_are_capped_and_the_oldest_makes_room_for_the_newest,
    a_silent_client_is_dropped_by_the_heartbeat_and_its_session_waits_for_it,
);
