//! What the server answers when a client asks for the bytes of a file.

use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use ract_net::Link;
use ract_remote::{decode, encode, ClientMsg, ServerMsg, PROTOCOL_VERSION};
use ract_server::{serve, AppSpec, Options};

const APP: &str = r#"
    function App() {
        return <span>Assets</span>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn start(options: Options) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    addr
}

fn connect(addr: SocketAddr) -> Link {
    let mut link = Link::connect(addr).expect("a connection");
    let hello = ClientMsg::Hello { version: PROTOCOL_VERSION, width: 400, height: 300, scale: 1.0, resume: None, max_asset_bytes: u64::MAX };
    link.queue(encode(&hello).expect("a hello"));
    link
}

/// The first message that `wanted` picks, within 10 seconds.
fn wait_for<T>(link: &mut Link, mut wanted: impl FnMut(ServerMsg) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        link.service().expect("the connection");
        if let Some(bytes) = link.recv().expect("the connection") {
            if let Some(found) = wanted(decode(&bytes).expect("a message")) {
                return found;
            }
        }
        assert!(Instant::now() < deadline, "the message did not come within 10 s");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_file_the_server_cannot_send_is_answered_with_why() {
    let mut link = connect(start(Options::default()));
    // A client says nothing before the welcome.
    wait_for(&mut link, |msg| matches!(msg, ServerMsg::Welcome { .. }).then_some(()));
    link.queue(encode(&ClientMsg::Want { digest: [7; 32] }).expect("a request"));
    let (digest, reason) = wait_for(&mut link, |msg| match msg {
        ServerMsg::AssetUnavailable { digest, reason } => Some((digest, reason)),
        _ => None,
    });
    assert_eq!(digest, [7; 32]);
    assert!(!reason.is_empty());
}

#[test]
fn a_client_that_asks_for_more_files_than_the_app_has_is_answered_and_kept() {
    let mut link = connect(start(Options::default()));
    wait_for(&mut link, |msg| matches!(msg, ServerMsg::Welcome { .. }).then_some(()));
    // Over the 1024 requests that used to end the session. None of them is a file the server named.
    for n in 0..1500u32 {
        let mut digest = [0; 32];
        digest[..4].copy_from_slice(&n.to_le_bytes());
        link.queue(encode(&ClientMsg::Want { digest }).expect("a request"));
    }
    let mut answered = 0;
    wait_for(&mut link, |msg| {
        answered += u32::from(matches!(msg, ServerMsg::AssetUnavailable { .. }));
        (answered == 1500).then_some(())
    });
}
