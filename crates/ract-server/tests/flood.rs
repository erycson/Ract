//! A client that sends more messages than a person could is disconnected, and told why.

use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use ract_net::{Link, NetError};
use ract_remote::{encode, ClientMsg, PROTOCOL_VERSION};
use ract_server::{serve, AppSpec, Options};

const APP: &str = r#"
    function App() {
        return <span>Flood</span>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

#[test]
fn a_flood_of_messages_ends_the_connection_with_the_reason() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, Options { max_message_rate: 50, ..Options::default() });
    });

    let mut link = Link::connect(addr).expect("a connection");
    let hello = ClientMsg::Hello { version: PROTOCOL_VERSION, width: 400, height: 300, scale: 1.0, resume: None, max_asset_bytes: u64::MAX };
    link.queue(encode(&hello).expect("a hello"));
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut welcomed = false;
    let reason = loop {
        assert!(Instant::now() < deadline, "the client was not refused");
        // A write may fail once the server has closed; the reason is still to be read.
        let _ = link.service();
        match link.recv() {
            Ok(Some(_)) if !welcomed => {
                welcomed = true;
                for _ in 0..500 {
                    link.queue(encode(&ClientMsg::Want { digest: [1; 32] }).expect("a request"));
                }
            }
            Ok(_) => thread::sleep(Duration::from_millis(1)),
            Err(NetError::Refused(reason)) => break reason,
            Err(e) => panic!("closed without a reason: {e}"),
        }
    };
    assert!(reason.contains("too many messages"), "{reason}");
}
