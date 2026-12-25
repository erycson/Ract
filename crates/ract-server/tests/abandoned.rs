//! A client that gives up while the app starts leaves no session behind.

mod common;

use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use ract_net::{Heartbeat, Link};
use ract_remote::{decode, encode, ClientMsg, Resume, ServerMsg, Token, PROTOCOL_VERSION};
use ract_server::{serve, AppSpec, Options};

const APP: &str = r#"
    const started = Date.now();
    while (Date.now() - started < 1000) {}
    function App() {
        return <span>Slow</span>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn hello(addr: SocketAddr, resume: Option<Token>) -> Link {
    hello_sized(addr, resume, 400)
}

fn hello_sized(addr: SocketAddr, resume: Option<Token>, width: u32) -> Link {
    let mut link = Link::connect(addr).expect("a connection");
    let msg = ClientMsg::Hello { version: PROTOCOL_VERSION, width, height: 300, scale: 1.0, resume, max_asset_bytes: u64::MAX };
    link.queue(encode(&msg).expect("a hello"));
    link.service().expect("the hello goes out");
    link
}

/// The token and kind of the session the welcome names, or None while the server does not serve the connection.
fn welcome(link: &mut Link) -> Option<(Token, Resume)> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        link.service().ok()?;
        if let Some(bytes) = link.recv().ok()? {
            match decode(&bytes).expect("a message") {
                ServerMsg::Welcome { token, resume, .. } => return Some((token, resume)),
                other => panic!("the first message was not a welcome: {other:?}"),
            }
        }
        assert!(Instant::now() < deadline, "no welcome");
        thread::sleep(Duration::from_millis(1));
    }
}

fn a_client_that_leaves_while_the_app_starts_does_not_take_a_parked_place() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    // One place for a session without a client, so an orphan would push out the one parked there.
    let options = Options { max_parked: 1, ..common::options() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });

    let mut first = hello(addr, None);
    let (token, _) = welcome(&mut first).expect("a session");
    drop(first);
    thread::sleep(Duration::from_millis(200));

    let abandoned = hello(addr, None);
    thread::sleep(Duration::from_millis(100));
    drop(abandoned);
    thread::sleep(Duration::from_secs(3));

    let mut again = hello(addr, Some(token));
    let (_, resume) = welcome(&mut again).expect("the resumed session");
    assert_eq!(resume, Resume::Resumed);
}

/// The app takes a second to start, one at a time.
fn clients_that_leave_while_they_wait_for_their_turn_cost_the_others_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    // The one ping that a client gets is the one that its hello is answered with.
    let heartbeat = Heartbeat { every: Duration::from_secs(60), silence: Duration::from_secs(120) };
    let options = Options { max_connections: 32, pending_per_ip: 0, starts_at_once: Some(1), heartbeat, ..common::options() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });

    let mut first = hello(addr, None);
    thread::sleep(Duration::from_millis(100));
    let leaving: Vec<Link> = (0..15).map(|_| hello(addr, None)).collect();
    thread::sleep(Duration::from_millis(100));
    let mut last = hello(addr, None);
    let said = Instant::now();
    drop(leaving);

    while last.silent_for() >= said.elapsed() {
        assert!(last.recv().expect("the connection").is_none(), "a session before any sign that the server is there");
        assert!(said.elapsed() < Duration::from_secs(30), "no sign that the server is there");
        thread::sleep(Duration::from_millis(1));
    }
    welcome(&mut first).expect("the first session");
    welcome(&mut last).expect("the last session");
    // Its own second and what was left of the first's, and none of the fifteen others.
    assert!(said.elapsed() < Duration::from_secs(10), "it waited for {:?}", said.elapsed());
}

/// Hangs in a client's window that is 400 wide, and nothing but the end of its session ends it.
const HANGS: &str = r#"
    if (window.innerWidth === 400) for (;;) {}
    ReactDOM.createRoot(document.getElementById("root")).render(<span>Well</span>);
"#;

fn apps_that_hang_as_they_start_leave_their_places_with_their_clients() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: HANGS.to_string(), filename: "App.tsx".to_string() };
    let options = Options {
        max_connections: 32,
        pending_per_ip: 0,
        starts_at_once: Some(3),
        js_turn: Some(Duration::ZERO),
        ..common::options()
    };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });

    let hung: Vec<Link> = (0..3).map(|_| hello(addr, None)).collect();
    thread::sleep(Duration::from_secs(2));
    let mut last = hello_sized(addr, None, 500);
    drop(hung);
    welcome(&mut last).expect("a session behind those that hung");
}

in_both_isolations!(
    apps_that_hang_as_they_start_leave_their_places_with_their_clients,
    clients_that_leave_while_they_wait_for_their_turn_cost_the_others_nothing,
    a_client_that_leaves_while_the_app_starts_does_not_take_a_parked_place,
);
