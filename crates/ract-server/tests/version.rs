//! The protocol version, over raw connections: a client whose `Hello` has another version is refused with a close frame that
//! names the server's version, and the server goes on serving the clients that match.

mod common;

use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use ract_net::{Link, NetError};
use ract_remote::{decode, encode, refused_version, ClientMsg, Resume, ServerMsg, PROTOCOL_VERSION};
use ract_server::{serve, AppSpec};

const APP: &str = r#"
    function App() {
        return <span>Version</span>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// Starts a server on an ephemeral loopback port, and returns its address.
fn start() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    let options = common::options();
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    addr
}

/// Connects, sends a `Hello` with `version`, and returns the server's first message. Or the error that ended the connection.
fn hello(addr: SocketAddr, version: u32) -> Result<ServerMsg, NetError> {
    let mut link = Link::connect(addr).expect("the handshake");
    let hello = ClientMsg::Hello { version, width: 400, height: 300, scale: 1.0, resume: None, max_asset_bytes: u64::MAX };
    link.queue(encode(&hello).expect("a hello encodes"));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        link.service()?;
        if let Some(bytes) = link.recv()? {
            return Ok(decode(&bytes).expect("a server message decodes"));
        }
        assert!(Instant::now() < deadline, "no answer to the hello");
        thread::sleep(Duration::from_millis(1));
    }
}

fn a_client_of_another_version_is_refused_with_the_server_version() {
    let addr = start();
    match hello(addr, PROTOCOL_VERSION + 1) {
        Err(NetError::Refused(reason)) => {
            assert_eq!(refused_version(&reason), Some(PROTOCOL_VERSION), "the refusal names the server's version: {reason}")
        }
        other => panic!("a client of another version was not refused: {other:?}"),
    }
    // The refusal ends that connection only: a client of this version is welcomed as before.
    match hello(addr, PROTOCOL_VERSION) {
        Ok(ServerMsg::Welcome { resume, .. }) => assert_eq!(resume, Resume::New),
        other => panic!("a client of this version was not welcomed: {other:?}"),
    }
}

in_both_isolations!(
    a_client_of_another_version_is_refused_with_the_server_version,
);
