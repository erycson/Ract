//! Files and frames larger than one message. The server listens on 127.0.0.1 only.

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Once;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::{Assets, Client};
use ract_remote::{AssetPolicy, Source, MAX_MESSAGE_BYTES};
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

/// Polls until the client has registered a font, and returns it.
fn first_font(client: &mut Client) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        client.poll().expect("the poll");
        if let Some(font) = client.mirror_mut().take_fonts().into_iter().next() {
            return font;
        }
        assert!(Instant::now() < deadline, "the font did not arrive within 60 s");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_font_larger_than_one_message_arrives_whole() {
    let mut client = connect(start(FONT_CSS, FONT_APP, Options::default()));
    assert!(first_font(&mut client) == big_font(), "the font is not the file");
}

#[test]
fn a_requested_file_larger_than_one_message_arrives_whole() {
    let options = Options { assets: AssetPolicy::new(Source::Local), ..Options::default() };
    // The client has no folder, so it asks the server for the file.
    let mut client = connect(start(FONT_CSS, FONT_APP, options));
    assert!(first_font(&mut client) == big_font(), "the font is not the file");
}

#[test]
fn a_requested_file_over_the_limit_is_given_up_and_the_session_goes_on() {
    let options = Options { assets: AssetPolicy::new(Source::Local), max_asset_bytes: 1 << 20, ..Options::default() };
    let mut client = connect(start(FONT_CSS, FONT_APP, options));
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut frames = 0;
    while frames == 0 || !client.mirror().needs().is_empty() {
        frames += client.poll().expect("the session goes on").frames;
        assert!(Instant::now() < deadline, "the client still waits");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_frame_over_the_limit_ends_the_session_with_the_reason() {
    // A limit no frame fits in: a really large frame takes a debug build too long to lay out.
    let mut client = connect(start("", FONT_APP, Options { max_asset_bytes: 64, ..Options::default() }));
    let deadline = Instant::now() + Duration::from_secs(60);
    let error = loop {
        match client.poll() {
            Err(e) => break e,
            Ok(_) => assert!(Instant::now() < deadline, "no error came"),
        }
        thread::sleep(Duration::from_millis(1));
    };
    assert!(error.contains("frame"), "{error}");
}
