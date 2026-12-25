//! Files and frames larger than one message. The server listens on 127.0.0.1 only.

#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ract_client::{Assets, Client, ClientOptions};
use ract_remote::{decode, AssetPolicy, Assembler, ServerMsg, Source, MAX_MESSAGE_BYTES};
use ract_server::{serve, AppSpec, Options};

const FONT_CSS: &str = r#"@font-face { font-family: "Ract Big"; src: url("/fonts/big.woff2"); } .t { font-family: "Ract Big"; }"#;

const FONT_APP: &str = r#"
    function App() {
        return <p className="t">Hello</p>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

static PUBLIC: Once = Once::new();

/// A font larger than one message. The server only passes it on, so it need not be a working font.
fn big_font() -> Vec<u8> {
    (0..MAX_MESSAGE_BYTES + 100_000).map(|i| (i % 251) as u8).collect()
}

fn start(css: &str, source: &str, options: Options) -> SocketAddr {
    PUBLIC.call_once(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("large-public");
        std::fs::create_dir_all(dir.join("fonts")).expect("the public folder");
        std::fs::write(dir.join("fonts/big.woff2"), big_font()).expect("the font");
        std::env::set_var("RACT_PUBLIC_DIR", &dir);
    });
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: css.to_string(), source: source.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    addr
}

fn connect(addr: SocketAddr) -> Client {
    Client::connect_with(addr, 400, 300, 1.0, Assets { dir: None, hosts: Vec::new() }).expect("a connection")
}

/// How the bytes that came differ from the file: both lengths, where the first difference is, and the bytes around it.
fn difference(got: &[u8], file: &[u8]) -> String {
    let same = got.iter().zip(file).take_while(|(a, b)| a == b).count();
    let near = |bytes: &[u8]| {
        let bytes = &bytes[same.saturating_sub(16).min(bytes.len())..(same + 32).min(bytes.len())];
        bytes.iter().map(|byte| format!("{byte:02x}")).collect::<Vec<_>>().join(" ")
    };
    let (from, differ) = (same.saturating_sub(16), got.iter().zip(file).filter(|(a, b)| a != b).count());
    format!(
        "{} bytes came of {}, the first difference is at {same}, and {differ} differ\n  came, from {from}: {}\n  file, from {from}: {}",
        got.len(),
        file.len(),
        near(got),
        near(file)
    )
}

/// The bytes a server sent on one connection.
type Sent = Arc<Mutex<Vec<u8>>>;

/// Relays one connection to `server`, and keeps what the server sends: the client drops a file that it refuses.
fn record(server: SocketAddr) -> (SocketAddr, Sent) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let sent = Sent::default();
    let keep = Arc::clone(&sent);
    thread::spawn(move || {
        let (client, _) = listener.accept().expect("the client");
        let server = TcpStream::connect(server).expect("the server");
        let (from, to) = (client.try_clone().expect("the socket"), server.try_clone().expect("the socket"));
        thread::spawn(move || relay(from, to, |_| {}));
        relay(server, client, |bytes| keep.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(bytes));
    });
    (addr, sent)
}

fn relay(mut from: TcpStream, mut to: TcpStream, mut seen: impl FnMut(&[u8])) {
    let mut buf = vec![0; 64 * 1024];
    while let Ok(n @ 1..) = from.read(&mut buf) {
        seen(&buf[..n]);
        if to.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
}

/// The first file in what a server sent: the answer to the handshake, then WebSocket frames, which a server does not mask.
fn sent_file(sent: &[u8]) -> Option<Vec<u8>> {
    let mut rest = &sent[sent.windows(4).position(|end| end == b"\r\n\r\n")? + 4..];
    let mut assembler = Assembler::new(usize::MAX);
    loop {
        let binary = rest.first()? & 0x0f == 2;
        let (start, len): (usize, usize) = match rest.get(1)? {
            126 => (4, u16::from_be_bytes(rest.get(2..4)?.try_into().ok()?) as usize),
            127 => (10, u64::from_be_bytes(rest.get(2..10)?.try_into().ok()?) as usize),
            len => (2, *len as usize),
        };
        let payload = rest.get(start..start.checked_add(len)?)?;
        rest = &rest[start + len..];
        if binary {
            if let Some(ServerMsg::AssetBytes { data, .. }) = assembler.take(decode(payload).ok()?).ok()? {
                return Some(data);
            }
        }
    }
}

/// Polls until the client has registered a font, and returns it, or the error that ended the session.
fn first_font(client: &mut Client) -> Result<Vec<u8>, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        client.poll()?;
        if let Some(font) = client.mirror_mut().take_fonts().into_iter().next() {
            return Ok(font);
        }
        assert!(Instant::now() < deadline, "the font did not arrive within 60 s");
        thread::sleep(Duration::from_millis(1));
    }
}

fn a_font_larger_than_one_message_arrives_whole() {
    let mut client = connect(start(FONT_CSS, FONT_APP, common::options()));
    let (font, file) = (first_font(&mut client).expect("the poll"), big_font());
    assert!(font == file, "the font is not the file: {}", difference(&font, &file));
}

fn a_requested_file_larger_than_one_message_arrives_whole() {
    let options = Options { assets: AssetPolicy::new(Source::Local), ..common::options() };
    // The client has no folder, so it asks the server for the file.
    let (addr, sent) = record(start(FONT_CSS, FONT_APP, options));
    let mut client = connect(addr);
    let file = big_font();
    let font = first_font(&mut client).unwrap_or_else(|error| {
        let sent = sent_file(&sent.lock().unwrap_or_else(PoisonError::into_inner));
        panic!("the poll: {error}: {}", sent.map_or("no whole file came".to_string(), |sent| difference(&sent, &file)))
    });
    assert!(font == file, "the font is not the file: {}", difference(&font, &file));
}

fn a_requested_file_over_the_limit_is_given_up_and_the_session_goes_on() {
    let options = Options { assets: AssetPolicy::new(Source::Local), max_asset_bytes: 1 << 20, ..common::options() };
    let mut client = connect(start(FONT_CSS, FONT_APP, options));
    client.wait_frame(Duration::from_secs(30)).expect("the first frame");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !client.mirror().needs().is_empty() {
        client.poll().expect("the session goes on");
        assert!(Instant::now() < deadline, "the client still waits");
        thread::sleep(Duration::from_millis(1));
    }
}

fn a_file_over_the_clients_limit_is_unavailable_and_the_session_goes_on() {
    let options = Options { assets: AssetPolicy::new(Source::Local), ..common::options() };
    let addr = start(FONT_CSS, FONT_APP, options);
    // The client takes less than the server sends by default.
    let limit = ClientOptions { max_asset_bytes: 1 << 20, ..ClientOptions::default() };
    let mut client = Client::start(addr, 400, 300, 1.0, limit);
    client.wait_frame(Duration::from_secs(30)).expect("the first frame");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !client.mirror().needs().is_empty() {
        client.poll().expect("the session goes on");
        assert!(Instant::now() < deadline, "the client still waits");
        thread::sleep(Duration::from_millis(1));
    }
}

fn a_frame_over_the_limit_ends_the_session_with_the_reason() {
    // A limit no frame fits in: a really large frame takes a debug build too long to lay out.
    let addr = start("", FONT_APP, Options { max_asset_bytes: 64, ..common::options() });
    // The first frame is drawn before the welcome, so the refusal comes in place of it.
    let error = Client::connect(addr, 400, 300, 1.0).err().expect("a refusal");
    assert!(error.contains("frame"), "{error}");
}

in_both_isolations!(
    a_font_larger_than_one_message_arrives_whole,
    a_requested_file_larger_than_one_message_arrives_whole,
    a_requested_file_over_the_limit_is_given_up_and_the_session_goes_on,
    a_file_over_the_clients_limit_is_unavailable_and_the_session_goes_on,
    a_frame_over_the_limit_ends_the_session_with_the_reason,
);
