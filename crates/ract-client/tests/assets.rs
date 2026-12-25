//! Where the client gets the app's files: from its own folder, from a URL on a listed host, or from the server when neither has
//! them. The servers and the responders here listen on 127.0.0.1 only; nothing goes to the internet.

#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::thread;
use std::time::{Duration, Instant};

use aura_core::runner::{FontFile, FrameText};
use aura_core::TextFonts;
use aura_render::DisplayCommand;
use ract_client::{Assets, Client};
use ract_remote::{AssetPolicy, Mirror, PointerMode, Source};
use ract_server::{serve, AppSpec, Options};

/// A 2x2 PNG: the picture every image scenario draws.
const PNG: [u8; 134] = [
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x02,
    0x00, 0x00, 0x00, 0x02, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72, 0xB6, 0x0D, 0x24, 0x00, 0x00, 0x00, 0x01, 0x73, 0x52, 0x47,
    0x42, 0x00, 0xAE, 0xCE, 0x1C, 0xE9, 0x00, 0x00, 0x00, 0x04, 0x67, 0x41, 0x4D, 0x41, 0x00, 0x00, 0xB1, 0x8F, 0x0B, 0xFC,
    0x61, 0x05, 0x00, 0x00, 0x00, 0x09, 0x70, 0x48, 0x59, 0x73, 0x00, 0x00, 0x0E, 0xC3, 0x00, 0x00, 0x0E, 0xC3, 0x01, 0xC7,
    0x6F, 0xA8, 0x64, 0x00, 0x00, 0x00, 0x1B, 0x49, 0x44, 0x41, 0x54, 0x18, 0x57, 0x63, 0x38, 0x21, 0x27, 0xF7, 0x5F, 0xEE,
    0x84, 0xDC, 0x7F, 0x06, 0x39, 0xB9, 0x13, 0xFF, 0x19, 0x18, 0x18, 0xFE, 0x03, 0x00, 0x41, 0x80, 0x07, 0x09, 0xCD, 0x84,
    0xC7, 0xC1, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// Bytes that are not the picture: a file of the right name whose digest the server does not have.
const NOT_THE_PICTURE: &[u8] = b"not the picture";

/// The bytes of the test font. The server only passes a font on, so they need not be a working font.
const FONT: &[u8] = b"ract test font bytes";

const IMAGE_APP: &str = r#"
    function App() {
        return <div><img src="/img/a.png" /></div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

const FONT_CSS: &str = r#"@font-face { font-family: "Ract Test"; src: url("/fonts/a.woff2"); } .t { font-family: "Ract Test"; }"#;

const FONT_APP: &str = r#"
    function App() {
        return <p className="t">Hello</p>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

static PUBLIC: Once = Once::new();

/// The folder the server reads the app's files from. It is the same for every test in this binary, so it is set once.
fn setup() {
    PUBLIC.call_once(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("assets-public");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("img")).expect("the public folder");
        std::fs::create_dir_all(dir.join("fonts")).expect("the public folder");
        std::fs::write(dir.join("img/a.png"), PNG).expect("the picture");
        std::fs::write(dir.join("fonts/a.woff2"), FONT).expect("the font");
        std::env::set_var("RACT_PUBLIC_DIR", &dir);
    });
}

/// A folder for one scenario's client, with the given files in it, emptied first.
fn client_folder(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    // The scenario runs in each isolation at the same time, and each run empties its own folder.
    let name = format!("{name}-{:?}", common::options().isolation);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("assets-client-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    for (path, bytes) in files {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("the client folder");
        std::fs::write(file, bytes).expect("a client file");
    }
    dir
}

/// Starts a server for an app of `css` and `source` that names its files by `assets`, and returns its address.
fn start(css: &str, source: &str, assets: AssetPolicy) -> SocketAddr {
    start_in(PointerMode::Events, css, source, assets)
}

/// `start`, for a server in the pointer mode `pointer`.
fn start_in(pointer: PointerMode, css: &str, source: &str, assets: AssetPolicy) -> SocketAddr {
    setup();
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: css.to_string(), source: source.to_string(), filename: "App.tsx".to_string() };
    let options = Options { assets, pointer, ..common::options() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    addr
}

/// A localhost HTTP responder. `answer` gives, for a path, the status, the location for a redirect, and the body. Returns its
/// address and how many requests it has taken.
fn responder(answer: impl Fn(&str) -> (u16, Option<&'static str>, Vec<u8>) + Send + 'static) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a localhost port");
    let addr = listener.local_addr().expect("the responder's address");
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            counted.fetch_add(1, Ordering::SeqCst);
            answer_one(stream, &answer);
        }
    });
    (addr, hits)
}

fn answer_one(mut stream: TcpStream, answer: &impl Fn(&str) -> (u16, Option<&'static str>, Vec<u8>)) {
    let Ok(copy) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(copy);
    let mut request = String::new();
    if reader.read_line(&mut request).is_err() {
        return;
    }
    // The headers end at a blank line.
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line == "\r\n" || line == "\n" => break,
            Ok(_) => {}
        }
    }
    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
    let (status, location, body) = answer(&path);
    let mut head = format!("HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    if let Some(location) = location {
        head.push_str(&format!("Location: {location}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
}

/// The picture for `/img/a.png`, and 404 for anything else.
fn picture_only(path: &str) -> (u16, Option<&'static str>, Vec<u8>) {
    if path == "/img/a.png" {
        (200, None, PNG.to_vec())
    } else {
        (404, None, Vec::new())
    }
}

fn has_image(mirror: &mut Mirror) -> bool {
    mirror.display().iter().any(|command| matches!(command, DisplayCommand::Image { .. }))
}

/// Polls until `done` holds of the mirror, and returns the bytes of asset files the polls took in. Fails after 10 seconds.
fn poll_until(client: &mut Client, done: impl Fn(&mut Mirror) -> bool) -> usize {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut asset_bytes = 0;
    loop {
        asset_bytes += client.poll().expect("the poll").asset_bytes;
        if done(client.mirror_mut()) {
            return asset_bytes;
        }
        assert!(Instant::now() < deadline, "the picture was not drawn within 10 s");
        thread::sleep(Duration::from_millis(1));
    }
}

fn connect(addr: SocketAddr, dir: PathBuf, hosts: &[String]) -> Client {
    let assets = Assets { dir: Some(dir), hosts: hosts.to_vec() };
    Client::connect_with(addr, 400, 300, 1.0, assets).expect("a connection")
}

fn a_file_in_the_client_folder_is_read_there_and_no_bytes_come_from_the_server() {
    let folder = client_folder("local", &[("img/a.png", &PNG)]);
    let addr = start("", IMAGE_APP, AssetPolicy::new(Source::Local));
    let mut client = connect(addr, folder, &[]);
    let asset_bytes = poll_until(&mut client, has_image);
    assert_eq!(asset_bytes, 0, "the server sent no file: the client read its own");
}

fn a_file_missing_from_the_client_folder_is_sent_by_the_server() {
    let folder = client_folder("missing", &[]);
    let addr = start("", IMAGE_APP, AssetPolicy::new(Source::Local));
    let mut client = connect(addr, folder, &[]);
    let asset_bytes = poll_until(&mut client, has_image);
    assert!(asset_bytes >= PNG.len(), "the server sent the picture: {asset_bytes} bytes");
}

fn a_file_in_the_client_folder_that_is_not_the_named_file_is_sent_by_the_server() {
    let folder = client_folder("changed", &[("img/a.png", NOT_THE_PICTURE)]);
    let addr = start("", IMAGE_APP, AssetPolicy::new(Source::Local));
    let mut client = connect(addr, folder, &[]);
    let asset_bytes = poll_until(&mut client, has_image);
    assert!(asset_bytes >= PNG.len(), "the digest did not match, so the server sent the picture: {asset_bytes} bytes");
}

fn a_file_is_fetched_from_a_listed_host_and_the_server_sends_nothing() {
    let (host, hits) = responder(picture_only);
    let addr = start("", IMAGE_APP, AssetPolicy::new(Source::Url(format!("http://{host}"))));
    let mut client = connect(addr, client_folder("url-listed", &[]), &[host.to_string()]);
    let asset_bytes = poll_until(&mut client, has_image);
    assert_eq!(asset_bytes, 0, "the picture came from the URL");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the client asked the listed host once");
}

fn a_file_on_a_host_that_is_not_listed_is_never_requested_and_the_server_sends_it() {
    let (host, hits) = responder(|_| (200, None, PNG.to_vec()));
    let addr = start("", IMAGE_APP, AssetPolicy::new(Source::Url(format!("http://{host}"))));
    let mut client = connect(addr, client_folder("url-unlisted", &[]), &[]);
    let asset_bytes = poll_until(&mut client, has_image);
    assert!(asset_bytes >= PNG.len(), "the server sent the picture: {asset_bytes} bytes");
    assert_eq!(hits.load(Ordering::SeqCst), 0, "no host was listed, so nothing was requested");
}

fn a_url_that_answers_with_an_error_falls_back_to_the_server() {
    let (host, hits) = responder(|_| (404, None, Vec::new()));
    let addr = start("", IMAGE_APP, AssetPolicy::new(Source::Url(format!("http://{host}"))));
    let mut client = connect(addr, client_folder("url-404", &[]), &[host.to_string()]);
    let asset_bytes = poll_until(&mut client, has_image);
    assert!(asset_bytes >= PNG.len(), "the server sent the picture: {asset_bytes} bytes");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "one request, and no retry on the same connection");
}

fn a_redirect_from_a_listed_host_is_not_followed() {
    let (host, hits) = responder(|path| match path {
        "/img/a.png" => (302, Some("/elsewhere.png"), Vec::new()),
        "/elsewhere.png" => (200, None, PNG.to_vec()),
        _ => (404, None, Vec::new()),
    });
    let addr = start("", IMAGE_APP, AssetPolicy::new(Source::Url(format!("http://{host}"))));
    let mut client = connect(addr, client_folder("url-redirect", &[]), &[host.to_string()]);
    let asset_bytes = poll_until(&mut client, has_image);
    assert!(asset_bytes >= PNG.len(), "the server sent the picture: {asset_bytes} bytes");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the redirect was not followed");
}

fn a_font_in_the_client_folder_is_registered_from_there() {
    let folder = client_folder("font", &[("fonts/a.woff2", FONT)]);
    let policy = AssetPolicy::new(Source::Server).with_rule("fonts", Source::Local).expect("a rule");
    let addr = start(FONT_CSS, FONT_APP, policy);
    let mut client = connect(addr, folder, &[]);
    let mut fonts: Vec<Vec<u8>> = Vec::new();
    let mut asset_bytes = 0;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fonts.iter().any(|font| font == FONT) {
        asset_bytes += client.poll().expect("the poll").asset_bytes;
        fonts.extend(client.mirror_mut().take_fonts());
        assert!(Instant::now() < deadline, "the font was not sent within 10 s");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(asset_bytes, 0, "the server sent no font file: the client read its own");
}

fn a_picture_the_server_serves_travels_as_its_file_not_as_pixels() {
    let addr = start("", IMAGE_APP, AssetPolicy::default());
    let mut client = connect(addr, client_folder("file-bytes", &[]), &[]);
    let asset_bytes = poll_until(&mut client, has_image);
    assert!(asset_bytes >= PNG.len(), "the server sent the file: {asset_bytes} bytes");
    let pixels = client.mirror_mut().display().iter().find_map(|command| match command {
        DisplayCommand::Image { width, height, rgba, .. } => Some((*width, *height, rgba.len())),
        _ => None,
    });
    assert_eq!(pixels, Some((2, 2, 16)), "the client decoded it");
}

/// The text engine of a client's window, which keeps the font files it is given.
struct Fonts {
    text: TextFonts,
    given: Vec<Vec<u8>>,
}

impl FrameText for Fonts {
    fn load_font(&mut self, font: FontFile) {
        self.given.push(font.data.clone());
        self.text.load_font(font);
    }

    fn use_sans_family(&mut self, family: &str) {
        self.text.use_sans_family(family);
    }

    fn measure(&mut self, text: &str, size: f32, weight: u16, ratio: f32, spacing: f32, max_width: Option<f32>) -> (f32, f32) {
        FrameText::measure(&mut self.text, text, size, weight, ratio, spacing, max_width)
    }
}

/// Polls and draws the tree until `done` holds of the commands and the fonts, and returns the bytes of asset files the polls
/// took in. Fails after 10 seconds.
fn draw_until(client: &mut Client, done: impl Fn(&[DisplayCommand], &[Vec<u8>]) -> bool) -> usize {
    let mut fonts = Fonts { text: TextFonts::new(), given: Vec::new() };
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut asset_bytes = 0;
    loop {
        asset_bytes += client.poll().expect("the poll").asset_bytes;
        let commands = client.draw_tree(&mut fonts).expect("a tree the client can draw").unwrap_or_default();
        if done(&commands, &fonts.given) {
            assert_eq!(client.pointer_mode(), PointerMode::Tree);
            return asset_bytes;
        }
        assert!(Instant::now() < deadline, "the file was not used within 10 s");
        thread::sleep(Duration::from_millis(1));
    }
}

fn drawn(commands: &[DisplayCommand], _: &[Vec<u8>]) -> bool {
    commands.iter().any(|command| matches!(command, DisplayCommand::Image { rgba, .. } if rgba.len() == 16))
}

fn registered(commands: &[DisplayCommand], fonts: &[Vec<u8>]) -> bool {
    fonts.iter().any(|font| font == FONT) && !commands.is_empty()
}

/// The font for `/fonts/a.woff2`, and 404 for anything else.
fn font_only(path: &str) -> (u16, Option<&'static str>, Vec<u8>) {
    if path == "/fonts/a.woff2" {
        (200, None, FONT.to_vec())
    } else {
        (404, None, Vec::new())
    }
}

fn in_tree_mode_an_image_comes_from_the_server() {
    let addr = start_in(PointerMode::Tree, "", IMAGE_APP, AssetPolicy::default());
    let mut client = connect(addr, client_folder("tree-image-server", &[]), &[]);
    let asset_bytes = draw_until(&mut client, drawn);
    assert!(asset_bytes >= PNG.len(), "the server sent the picture: {asset_bytes} bytes");
}

fn in_tree_mode_an_image_is_read_from_the_client_folder() {
    let folder = client_folder("tree-image-local", &[("img/a.png", &PNG)]);
    let addr = start_in(PointerMode::Tree, "", IMAGE_APP, AssetPolicy::new(Source::Local));
    let mut client = connect(addr, folder, &[]);
    assert_eq!(draw_until(&mut client, drawn), 0, "the server sent no file");
}

fn in_tree_mode_an_image_is_fetched_from_a_listed_host() {
    let (host, hits) = responder(picture_only);
    let addr = start_in(PointerMode::Tree, "", IMAGE_APP, AssetPolicy::new(Source::Url(format!("http://{host}"))));
    let mut client = connect(addr, client_folder("tree-image-url", &[]), &[host.to_string()]);
    assert_eq!(draw_until(&mut client, drawn), 0, "the picture came from the URL");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the client asked the listed host once");
}

fn in_tree_mode_a_font_comes_from_the_server() {
    let addr = start_in(PointerMode::Tree, FONT_CSS, FONT_APP, AssetPolicy::default());
    let mut client = connect(addr, client_folder("tree-font-server", &[]), &[]);
    // The client has no file and lists no host, so what it registers is what the server sent.
    draw_until(&mut client, registered);
}

fn in_tree_mode_a_font_is_read_from_the_client_folder() {
    let folder = client_folder("tree-font-local", &[("fonts/a.woff2", FONT)]);
    let addr = start_in(PointerMode::Tree, FONT_CSS, FONT_APP, AssetPolicy::new(Source::Local));
    let mut client = connect(addr, folder, &[]);
    assert_eq!(draw_until(&mut client, registered), 0, "the server sent no file");
}

fn in_tree_mode_a_font_is_fetched_from_a_listed_host() {
    let (host, hits) = responder(font_only);
    let addr = start_in(PointerMode::Tree, FONT_CSS, FONT_APP, AssetPolicy::new(Source::Url(format!("http://{host}"))));
    let mut client = connect(addr, client_folder("tree-font-url", &[]), &[host.to_string()]);
    assert_eq!(draw_until(&mut client, registered), 0, "the font came from the URL");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the client asked the listed host once");
}

in_both_isolations!(
    in_tree_mode_an_image_comes_from_the_server,
    in_tree_mode_an_image_is_read_from_the_client_folder,
    in_tree_mode_an_image_is_fetched_from_a_listed_host,
    in_tree_mode_a_font_comes_from_the_server,
    in_tree_mode_a_font_is_read_from_the_client_folder,
    in_tree_mode_a_font_is_fetched_from_a_listed_host,
    a_file_in_the_client_folder_is_read_there_and_no_bytes_come_from_the_server,
    a_file_missing_from_the_client_folder_is_sent_by_the_server,
    a_file_in_the_client_folder_that_is_not_the_named_file_is_sent_by_the_server,
    a_file_is_fetched_from_a_listed_host_and_the_server_sends_nothing,
    a_file_on_a_host_that_is_not_listed_is_never_requested_and_the_server_sends_it,
    a_url_that_answers_with_an_error_falls_back_to_the_server,
    a_redirect_from_a_listed_host_is_not_followed,
    a_font_in_the_client_folder_is_registered_from_there,
    a_picture_the_server_serves_travels_as_its_file_not_as_pixels,
);
