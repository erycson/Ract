//! A client that gives up while the app starts leaves no session behind.

mod common;

use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use ract_net::Link;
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
    let mut link = Link::connect(addr).expect("a connection");
    let msg = ClientMsg::Hello { version: PROTOCOL_VERSION, width: 400, height: 300, scale: 1.0, resume, max_asset_bytes: u64::MAX };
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

in_both_isolations!(
    a_client_that_leaves_while_the_app_starts_does_not_take_a_parked_place,
);
