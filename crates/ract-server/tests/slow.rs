//! A client that connects and does not finish in time. The handshake and the Hello share one deadline, which is total: a client
//! that sends nothing is dropped at it, and so is one that trickles its bytes. The connection slot is given back then.

mod common;

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use ract_net::Link;
use ract_remote::{decode, encode, ClientMsg, ServerMsg, PROTOCOL_VERSION};
use ract_server::{serve, AppSpec, Options};

const APP: &str = r#"
    function App() {
        return <span>Slow</span>;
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

/// Sends `request` one byte per `gap` on `stream`, and returns how long the server kept the connection: until it closed it,
/// or `max` if it did not. Each read waits out a gap, and it also notices a close.
fn kept_open(mut stream: TcpStream, request: &[u8], gap: Duration, max: Duration) -> Duration {
    stream.set_read_timeout(Some(gap)).expect("a read timeout");
    let started = Instant::now();
    let mut pending = request.iter();
    let mut buf = [0u8; 1];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return started.elapsed(),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return started.elapsed(),
        }
        if started.elapsed() >= max {
            return max;
        }
        if let Some(byte) = pending.next() {
            if stream.write_all(&[*byte]).is_err() {
                return started.elapsed();
            }
        }
    }
}

/// Connects, says hello, and returns the server's first message.
fn welcome(addr: SocketAddr) -> Result<ServerMsg, String> {
    let mut link = Link::connect(addr).map_err(|e| e.to_string())?;
    let hello = ClientMsg::Hello { version: PROTOCOL_VERSION, width: 400, height: 300, scale: 1.0, resume: None, max_asset_bytes: u64::MAX };
    link.queue(encode(&hello).map_err(|e| e.to_string())?);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        link.service().map_err(|e| e.to_string())?;
        if let Some(bytes) = link.recv().map_err(|e| e.to_string())? {
            return decode(&bytes).map_err(|e| e.to_string());
        }
        if Instant::now() >= deadline {
            return Err("no welcome in time".to_string());
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn a_silent_connection_is_dropped_at_the_deadline_and_its_slot_is_given_back() {
    let addr = start(Options { max_connections: 1, ..common::options() });
    let silent = TcpStream::connect(addr).expect("a connection");
    // The silent connection holds the only slot, so a client that comes now is refused.
    assert!(Link::connect(addr).is_err(), "a second connection was served while the only slot was taken");

    // The server drops the silent connection at its deadline, which gives the slot back.
    let kept = kept_open(silent, &[], Duration::from_millis(100), Duration::from_secs(30));
    assert!(kept < Duration::from_secs(15), "a silent connection was kept for {kept:?}");

    // The slot is given back as the connection ends, so a client that comes right after may still find it taken for a moment.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match welcome(addr) {
            Ok(msg) => {
                assert!(matches!(msg, ServerMsg::Welcome { .. }), "the first message was not a welcome: {msg:?}");
                break;
            }
            Err(e) => {
                assert!(Instant::now() < deadline, "no welcome once the slot was free: {e}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn a_client_that_trickles_its_handshake_is_dropped_at_the_deadline() {
    let addr = start(common::options());
    // One byte of a request a second. Each byte comes within any per-read limit, so only a total deadline cuts it off: this
    // request would take thirty seconds to arrive whole.
    let request = b"GET / HTTP/1.1\r\nHost: server\r\n\r\n";
    let stream = TcpStream::connect(addr).expect("a connection");
    let kept = kept_open(stream, request, Duration::from_secs(1), Duration::from_secs(25));
    assert!(kept < Duration::from_secs(20), "a client that trickled its handshake was kept for {kept:?}");
}

in_both_isolations!(
    a_silent_connection_is_dropped_at_the_deadline_and_its_slot_is_given_back,
    a_client_that_trickles_its_handshake_is_dropped_at_the_deadline,
);
