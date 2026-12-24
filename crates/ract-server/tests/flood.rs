//! A client that sends more messages than a person could is disconnected, and told why.

mod common;

use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use ract_net::{Link, NetError};
use ract_remote::{decode, encode, ClientMsg, ServerMsg, PROTOCOL_VERSION};
use ract_server::{serve, AppSpec, Options};

const APP: &str = r#"
    function App() {
        return <span>Flood</span>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// Sends `count` requests once welcomed, and returns the reason of the refusal, or None when all were answered.
fn flood(options: Options, count: usize) -> Option<String> {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });

    let mut link = Link::connect(addr).expect("a connection");
    let hello = ClientMsg::Hello { version: PROTOCOL_VERSION, width: 400, height: 300, scale: 1.0, resume: None, max_asset_bytes: u64::MAX };
    link.queue(encode(&hello).expect("a hello"));
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut welcomed = false;
    let mut answered = 0;
    loop {
        assert!(Instant::now() < deadline, "neither refused nor answered: {answered} of {count}");
        // A write may fail once the server has closed; the reason is still to be read.
        let _ = link.service();
        match link.recv() {
            Ok(Some(_)) if !welcomed => {
                welcomed = true;
                for _ in 0..count {
                    link.queue(encode(&ClientMsg::Want { digest: [1; 32] }).expect("a request"));
                }
            }
            Ok(Some(bytes)) => {
                answered += usize::from(matches!(decode(&bytes), Ok(ServerMsg::AssetUnavailable { .. })));
                if answered == count {
                    return None;
                }
            }
            Ok(None) => thread::sleep(Duration::from_millis(1)),
            Err(NetError::Refused(reason)) => return Some(reason),
            Err(e) => panic!("closed without a reason: {e}"),
        }
    }
}

fn a_burst_over_the_rate_is_slowed_down_and_not_cut() {
    // 400 go at once, and the other 200 at 200 a second.
    let started = Instant::now();
    assert_eq!(flood(Options { max_message_rate: 200, ..common::options() }, 600), None);
    assert!(started.elapsed() >= Duration::from_millis(900), "not slowed down: {:?}", started.elapsed());
}

fn a_flood_that_goes_on_ends_the_connection_with_the_reason() {
    let options = Options { max_message_rate: 50, flood_patience: Duration::from_secs(1), ..common::options() };
    let reason = flood(options, 500).expect("a refusal");
    assert!(reason.contains("too many messages"), "{reason}");
}

in_both_isolations!(
    a_burst_over_the_rate_is_slowed_down_and_not_cut,
    a_flood_that_goes_on_ends_the_connection_with_the_reason,
);
