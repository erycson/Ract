//! What the server answers when a client asks for the bytes of a file.

mod common;

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use ract_net::Link;
use ract_remote::{decode, encode, AssetPolicy, ClientMsg, Digest, ServerMsg, Source, PROTOCOL_VERSION};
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

fn a_file_the_server_cannot_send_is_answered_with_why() {
    let mut link = connect(start(common::options()));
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

fn a_client_that_asks_for_more_files_than_the_app_has_is_answered_and_kept() {
    let mut link = connect(start(common::options()));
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

/// Starts an app with one font file of `len` bytes, which the client is told of by reference. Returns the connection and the
/// file's digest and path.
fn with_font(name: &str, len: usize, max_asset_bytes: usize) -> (Link, Digest, PathBuf) {
    // A test deletes its file, so the same test in the other isolation has another.
    let name = format!("{name}-{:?}", common::options().isolation);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("server-assets-public");
    std::fs::create_dir_all(dir.join("fonts")).expect("the public folder");
    let file = dir.join(format!("fonts/{name}.woff2"));
    std::fs::write(&file, vec![name.len() as u8; len]).expect("the font");
    // Every test here names the same folder.
    std::env::set_var("RACT_PUBLIC_DIR", &dir);

    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let css = format!(r#"@font-face {{ font-family: "Ract Test"; src: url("/fonts/{name}.woff2"); }}"#);
    let app = AppSpec { css, source: APP.to_string(), filename: "App.tsx".to_string() };
    let options = Options { assets: AssetPolicy::new(Source::Local), max_asset_bytes, ..common::options() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    let mut link = connect(addr);
    let digest = wait_for(&mut link, |msg| match msg {
        ServerMsg::FontRef { digest, .. } => Some(digest),
        _ => None,
    });
    (link, digest, file)
}

/// The answers about files that arrive in the next half second.
fn answers(link: &mut Link) -> Vec<ServerMsg> {
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut found = Vec::new();
    while Instant::now() < deadline {
        link.service().expect("the connection");
        while let Some(bytes) = link.recv().expect("the connection") {
            let msg: ServerMsg = decode(&bytes).expect("a message");
            if matches!(msg, ServerMsg::AssetBytes { .. } | ServerMsg::AssetUnavailable { .. }) {
                found.push(msg);
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
    found
}

fn want(link: &mut Link, digest: Digest) -> Vec<ServerMsg> {
    link.queue(encode(&ClientMsg::Want { digest }).expect("a request"));
    answers(link)
}

fn a_file_is_sent_once_on_a_connection() {
    let (mut link, digest, _) = with_font("once", 1000, 1 << 20);
    assert_eq!(want(&mut link, digest).len(), 1, "the file was not sent");
    assert_eq!(want(&mut link, digest), Vec::new(), "the file was read and sent again");
}

fn a_file_that_cannot_be_sent_is_not_read_again() {
    let (mut link, digest, file) = with_font("large", 2000, 1000);
    let first = want(&mut link, digest);
    assert!(matches!(&first[..], [ServerMsg::AssetUnavailable { reason, .. }] if reason.contains("limit")), "{first:?}");
    // Reading it again would give another reason.
    std::fs::remove_file(file).expect("the font");
    assert_eq!(want(&mut link, digest), first);
}

/// A backslash separates folders on Windows only, so the file is found there and nowhere else.
#[cfg(windows)]
fn a_picture_named_with_a_backslash_reaches_the_client() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("server-assets-public");
    std::fs::create_dir_all(dir.join("pics")).expect("the public folder");
    // The other isolation's run writes its picture at the same time, so each has its own.
    let name = format!("slash-{:?}.png", common::options().isolation);
    image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255])).save(dir.join("pics").join(&name)).expect("the picture");
    std::env::set_var("RACT_PUBLIC_DIR", &dir);

    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let source = r#"
        function App() {
            return <img src="pics\NAME" />;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;
    let app = AppSpec { css: String::new(), source: source.replace("NAME", &name), filename: "App.tsx".to_string() };
    let options = Options { assets: AssetPolicy::new(Source::Local), ..common::options() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    let mut link = connect(addr);
    let named = wait_for(&mut link, |msg| match msg {
        ServerMsg::ImageRef { path, .. } => Some(Some(path)),
        ServerMsg::Image(_) => Some(None),
        _ => None,
    });
    // A client refuses a path it could not read from its own folder, so such a picture has to go as its pixels.
    assert!(named.as_deref().is_none_or(ract_remote::is_safe_path), "{named:?}");
}

in_both_isolations!(
    a_file_the_server_cannot_send_is_answered_with_why,
    a_client_that_asks_for_more_files_than_the_app_has_is_answered_and_kept,
    a_file_is_sent_once_on_a_connection,
    a_file_that_cannot_be_sent_is_not_read_again,
    #[cfg(windows)] a_picture_named_with_a_backslash_reaches_the_client,
);
