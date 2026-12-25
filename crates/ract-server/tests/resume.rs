//! The resume protocol, over raw connections with no client library: a dropped session comes back with its state and its input
//! runs once; a token that is wrong or never issued gets a new session; an expired session is told as such; a live token is
//! refused; a session is its user's; the reason a session ended for waits for a client that was away; the parked sessions are capped; a silent client is dropped by the heartbeat and its session waits for it.

mod common;
mod peer;

use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use peer::{has_text, reconnect, Peer};
use ract_net::Heartbeat;
use ract_remote::{AssetPolicy, PointerMode, Resume, Token};
use ract_server::{serve, AppSpec, Auth, Options};

/// "Hoard" keeps its turn for a while and then takes more memory than `with_little_memory` gives.
const APP: &str = r#"
    const kept = [];
    function hoard() {
        const end = Date.now() + 500;
        while (Date.now() < end) {}
        for (let i = 0; i < 256; i++) kept.push(new Uint8Array(1 << 22));
    }
    function App() {
        const [count, setCount] = React.useState(0);
        return (
            <div>
                <span>Count {count}</span>
                <span>{`User [${ract.user}]`}</span>
                <button onClick={() => setCount(count + 1)}>Click</button>
                <button onClick={hoard}>Hoard</button>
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
    // forgotten to make room for it. B and C keep their places. The server says nothing of when it has parked one, and beside
    // the other tests on few processors it may take most of a second to.
    drop(a);
    thread::sleep(Duration::from_millis(1500));
    drop(b);
    thread::sleep(Duration::from_millis(1500));
    drop(c);
    thread::sleep(Duration::from_millis(1500));

    let (_a_again, back_a) = reconnect(addr, &welcome_a.token);
    assert_eq!(back_a.resume, Resume::Expired, "the session that waited longest kept its place");
    let (_b_again, back_b) = reconnect(addr, &welcome_b.token);
    assert_eq!(back_b.resume, Resume::Resumed, "a session that kept its place was lost");
    let (_c_again, back_c) = reconnect(addr, &welcome_c.token);
    assert_eq!(back_c.resume, Resume::Resumed, "the newest session was not parked");
}

fn a_silent_client_is_dropped_by_the_heartbeat_and_its_session_waits_for_it() {
    // The limit holds for the client before it stops too, and for the one that comes back. It is the one that real clients
    // get: beside the other tests on few processors, a client that is well may not get to run for over a second.
    let Heartbeat { silence, .. } = Heartbeat::default();
    let addr = start(options());
    let (mut quiet, welcome) = Peer::connect(addr, None).expect("a first session");
    quiet.wait_for_text("Count 0");

    // The client stops: it neither reads nor pings, and it does not close. The server hears nothing and drops the connection,
    // and until it has it does not give the session to another.
    thread::sleep(silence);
    let (_back, resumed) = reconnect(addr, &welcome.token);
    assert_eq!(resumed.resume, Resume::Resumed, "a silent client's session was not kept for it");
    let closed = quiet.next(Instant::now() + Duration::from_secs(2));
    assert!(closed.is_err(), "the server kept a silent connection open: {closed:?}");
}

/// The options with two users, whose credentials are `ana-secret` and `bia-secret`.
fn with_users(test: &str) -> Options {
    with_users_in(test).0
}

/// The same, and the file they are in.
fn with_users_in(test: &str) -> (Options, std::path::PathBuf) {
    let isolation = common::ISOLATION.get();
    let file = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("users-{test}-{isolation:?}"));
    std::fs::write(&file, "ana:ana-secret\nbia:bia-secret\n").expect("the file of credentials");
    (Options { auth: Auth::Tokens(file.clone()), ..options() }, file)
}

/// Nobody connects between the change of the file and the end of the session.
fn a_session_that_waits_for_its_client_ends_when_the_credential_is_withdrawn() {
    let (options, file) = with_users_in("withdrawn");
    let addr = start(Options { reload_every: Duration::from_millis(200), ..options });
    let (mut ana, hers) = Peer::connect_as(addr, "ana-secret", None).expect("a session");
    ana.wait_for_text("Count 0");
    let (mut bia, other) = Peer::connect_as(addr, "bia-secret", None).expect("a session");
    bia.wait_for_text("Count 0");
    drop((ana, bia));
    thread::sleep(Duration::from_millis(500));

    std::fs::write(&file, "ana:a-new-secret-of-ana\nbia:bia-secret\n").expect("the file of credentials");
    thread::sleep(Duration::from_secs(2));
    let refused = Peer::connect_as(addr, "ana-secret", Some(hers.token.clone())).err().expect("a session for the old secret");
    assert!(refused.contains("401"), "{refused}");
    let told = told_on_return(addr, "a-new-secret-of-ana", &hers.token);
    assert!(told.ends_with("refused: your access was withdrawn"), "{told}");
    let (_, back) = Peer::connect_as(addr, "bia-secret", Some(other.token)).expect("her session");
    assert_eq!(back.resume, Resume::Resumed, "a session of another user ended");
}

fn a_session_is_resumed_by_its_user_and_is_not_there_for_another() {
    let addr = start(with_users("resume"));
    let (mut ana, welcome) = Peer::connect_as(addr, "ana-secret", None).expect("a session");
    ana.wait_for_text("User [ana]");
    ana.click(1, "Click");
    ana.wait_for_text("Count 1");

    // With its client there and without it, another user is told what one with a token of nobody's is.
    let (mut bia, back) = Peer::connect_as(addr, "bia-secret", Some(welcome.token.clone())).expect("a session of her own");
    assert_eq!(back.resume, Resume::Expired);
    assert_ne!(back.token, welcome.token);
    bia.wait_for_text("User [bia]");
    bia.wait_for_text("Count 0");
    drop(ana);
    thread::sleep(Duration::from_millis(300));
    let (mut bia, back) = Peer::connect_as(addr, "bia-secret", Some(welcome.token.clone())).expect("a session of her own");
    assert_eq!(back.resume, Resume::Expired);
    bia.wait_for_text("Count 0");

    let (mut ana, back) = Peer::connect_as(addr, "ana-secret", Some(welcome.token.clone())).expect("her session");
    assert_eq!(back.resume, Resume::Resumed);
    ana.wait_for_text("Count 1");
    ana.wait_for_text("User [ana]");
}

fn a_user_has_no_more_sessions_than_the_limit() {
    let addr = start(Options { sessions_per_user: 1, ..with_users("limit") });
    let (mut first, welcome) = Peer::connect_as(addr, "ana-secret", None).expect("a session");
    first.wait_for_text("Count 0");
    let refused = Peer::connect_as(addr, "ana-secret", None).err().expect("a second session");
    assert!(refused.contains("as many sessions"), "{refused}");
    let (_bia, _) = Peer::connect_as(addr, "bia-secret", None).expect("another user's session");
    first.read_for(Duration::from_millis(50));

    // One that only waits for its client makes room.
    drop(first);
    thread::sleep(Duration::from_millis(300));
    let (second, _) = Peer::connect_as(addr, "ana-secret", None).expect("a session in the place of the first");
    drop(second);
    thread::sleep(Duration::from_millis(300));
    let (_, back) = Peer::connect_as(addr, "ana-secret", Some(welcome.token)).expect("a session");
    assert_eq!(back.resume, Resume::Expired, "the first session is still there");
}

fn with_little_memory(options: Options) -> Options {
    Options { js_memory_bytes: Some(64 << 20), ..options }
}

/// Opens a session whose app goes over its memory, with a client that is gone before it is told. Returns the session's token,
/// once the session has had the time to end.
fn end_unheard(addr: SocketAddr, credential: &str) -> Token {
    let (mut peer, welcome) = Peer::connect_as(addr, credential, None).expect("a session");
    peer.wait_for_text("Count 0");
    peer.click(1, "Hoard");
    while !peer.link.is_idle() {
        peer.link.service().expect("the connection");
    }
    // The click arrives, and nothing is read any more: whatever the server says from here on is not heard.
    thread::sleep(Duration::from_millis(100));
    drop(peer);
    thread::sleep(Duration::from_secs(1));
    welcome.token
}

/// What a client that comes back with `token` is refused with. The session may be about to end, and closes the connection.
fn told_on_return(addr: SocketAddr, credential: &str, token: &Token) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match Peer::connect_as(addr, credential, Some(token.clone())) {
            Ok((_, back)) => panic!("a session, {:?}, and no reason", back.resume),
            Err(e) if e.contains("refused: ") => return e,
            Err(e) => assert!(Instant::now() < deadline, "no reason: {e}"),
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn a_client_that_was_away_when_its_session_ended_is_told_why_once() {
    let addr = start(with_little_memory(options()));
    let token = end_unheard(addr, "any");
    let told = told_on_return(addr, "any", &token);
    assert!(told.ends_with("refused: the app ran out of memory"), "{told}");
    // The server forgets the reason when it has the client's answer, which may be a moment after the client is gone.
    let (_, back) = reconnect(addr, &token);
    assert_eq!(back.resume, Resume::Expired, "the reason was told and is still kept");
}

fn the_reason_a_session_ended_for_is_kept_as_long_as_a_session_is() {
    let park_for = Duration::from_secs(5);
    let addr = start(with_little_memory(Options { park_for, ..options() }));
    // One is asked for as soon as it ended, so that a slow machine does not use up the time, and the other when it is over.
    let told = told_on_return(addr, "any", &end_unheard(addr, "any"));
    assert!(told.contains("ran out of memory"), "{told}");
    let late = end_unheard(addr, "any");
    thread::sleep(park_for + Duration::from_secs(1));
    let (_, back) = reconnect(addr, &late);
    assert_eq!(back.resume, Resume::Expired);
}

fn the_reason_a_session_ended_for_is_for_its_user_alone() {
    let addr = start(with_little_memory(with_users("ended")));
    let token = end_unheard(addr, "ana-secret");
    for _ in 0..2 {
        let (_, back) = Peer::connect_as(addr, "bia-secret", Some(token.clone())).expect("a session of her own");
        assert_eq!(back.resume, Resume::Expired);
        assert_ne!(back.token, token);
    }
    let told = told_on_return(addr, "ana-secret", &token);
    assert!(told.contains("ran out of memory"), "{told}");
}

fn an_app_without_authentication_has_no_user() {
    let (mut peer, _) = Peer::connect(start(options()), None).expect("a session");
    peer.wait_for_text("User []");
}

in_both_isolations!(
    a_session_that_waits_for_its_client_ends_when_the_credential_is_withdrawn,
    a_session_is_resumed_by_its_user_and_is_not_there_for_another,
    a_user_has_no_more_sessions_than_the_limit,
    a_client_that_was_away_when_its_session_ended_is_told_why_once,
    the_reason_a_session_ended_for_is_kept_as_long_as_a_session_is,
    the_reason_a_session_ended_for_is_for_its_user_alone,
    an_app_without_authentication_has_no_user,
    a_dropped_client_resumes_its_session_and_its_input_runs_once,
    a_token_that_is_wrong_or_never_issued_gets_a_new_session,
    an_expired_session_is_told_to_its_client_which_gets_a_new_one,
    a_live_token_is_refused_until_its_connection_drops,
    a_park_time_past_the_end_of_the_clock_keeps_the_session,
    the_parked_sessions_are_capped_and_the_oldest_makes_room_for_the_newest,
    a_silent_client_is_dropped_by_the_heartbeat_and_its_session_waits_for_it,
);
