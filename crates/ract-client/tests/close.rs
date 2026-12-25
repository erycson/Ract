//! Closing a client whose picture is still being decoded. The server here listens on 127.0.0.1 only.

#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, Once, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ract_client::Client;
use ract_remote::DecodeQueue;
use ract_server::{serve, AppSpec};

const APP: &str = r#"
    function App() {
        return <div><img src="/a.png" /></div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// A 2x2 PNG.
const PNG: [u8; 134] = [
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x02,
    0x00, 0x00, 0x00, 0x02, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72, 0xB6, 0x0D, 0x24, 0x00, 0x00, 0x00, 0x01, 0x73, 0x52, 0x47,
    0x42, 0x00, 0xAE, 0xCE, 0x1C, 0xE9, 0x00, 0x00, 0x00, 0x04, 0x67, 0x41, 0x4D, 0x41, 0x00, 0x00, 0xB1, 0x8F, 0x0B, 0xFC,
    0x61, 0x05, 0x00, 0x00, 0x00, 0x09, 0x70, 0x48, 0x59, 0x73, 0x00, 0x00, 0x0E, 0xC3, 0x00, 0x00, 0x0E, 0xC3, 0x01, 0xC7,
    0x6F, 0xA8, 0x64, 0x00, 0x00, 0x00, 0x1B, 0x49, 0x44, 0x41, 0x54, 0x18, 0x57, 0x63, 0x38, 0x21, 0x27, 0xF7, 0x5F, 0xEE,
    0x84, 0xDC, 0x7F, 0x06, 0x39, 0xB9, 0x13, 0xFF, 0x19, 0x18, 0x18, 0xFE, 0x03, 0x00, 0x41, 0x80, 0x07, 0x09, 0xCD, 0x84,
    0xC7, 0xC1, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

static PUBLIC: Once = Once::new();

/// The folder the server reads the picture from, with a 2x2 one in it.
fn setup() {
    PUBLIC.call_once(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("close-public");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the public folder");
        std::fs::write(dir.join("a.png"), PNG).expect("the picture");
        std::env::set_var("RACT_PUBLIC_DIR", &dir);
    });
}

fn closing_a_client_waits_for_no_decode() {
    setup();
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    let options = common::options();
    thread::spawn(move || drop(serve(listener, app, options)));

    let (started_tx, started) = mpsc::channel();
    let (gate, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Mutex::new(gate_rx);
    let finished = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&finished);
    let decode = move |_: &[u8]| {
        let _ = started_tx.send(());
        // Held until the test lets go. The timeout ends a run in which closing waits for this.
        let _ = gate_rx.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(Duration::from_secs(30));
        done.store(true, Ordering::SeqCst);
        None
    };
    let mut client = Client::start(addr, 800, 600, 1.0, Default::default());
    client.mirror_mut().set_decoder(DecodeQueue::with_decoder(decode));

    let deadline = Instant::now() + Duration::from_secs(10);
    while started.try_recv().is_err() {
        client.poll().expect("the poll");
        assert!(Instant::now() < deadline, "no decode started within 10 s");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(client.mirror().decoding());
    drop(client);
    assert!(!finished.load(Ordering::SeqCst), "closing the client waited for the decode");
    drop(gate);
}

in_both_isolations!(closing_a_client_waits_for_no_decode);
