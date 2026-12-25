//! The limit of 200 000 items of a screen tree (`MAX_TREE_ITEMS`), reached end to end by a real app, a real server and a
//! real client. The limit is a constant, so the screen has to be that large. The app is as lean as it can be: the options
//! of selects, which weigh little, so that the limit of bytes is nowhere near, and no state for each. The limit of the
//! JavaScript's memory is raised, as an operator would (`--js-memory-mib`), since the default ends the app first.
//!
//! ```text
//! cargo test --release -p ract-client --test tree_items -- --ignored --nocapture --test-threads=1
//! ```
#![cfg(windows)]

#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use aura_core::TextFonts;
use ract_client::{text_centre, texts, Client, ClientOptions, ConnState};
use ract_remote::tree::MAX_TREE_ITEMS;
use ract_remote::{Button, Event, PointerMode};
use ract_server::{serve, AppSpec, Options};

/// The options of one select.
const EACH: u64 = 60_000;

/// `FIRST` selects from the start, and as many as a button says after it. A repeated select is one node on the wire and
/// counts each time it is there.
const APP: &str = r#"
    const options = Array.from({ length: 60000 }, (_, i) => <option key={i} value="v">o</option>);
    function App() {
        const [count, setCount] = React.useState(0);
        const [copies, setCopies] = React.useState(FIRST);
        const selects = [];
        for (let i = 0; i < copies; i++) selects.push(<select key={i} value="v">{options}</select>);
        return <div>
            <span>{`Count ${count}`}</span>
            <span>{`Selects ${copies}`}</span>
            <button onClick={() => setCount(count + 1)}>Click</button>
            <button onClick={() => setCopies(3)}>Under</button>
            <button onClick={() => setCopies(4)}>Over</button>
            {selects}
        </div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// Room for the JavaScript, and time for the turns that make so many elements.
fn roomy(options: Options) -> Options {
    Options {
        pointer: PointerMode::Tree,
        js_memory_bytes: Some(6 << 30),
        session_memory_bytes: 0,
        js_turn: Some(Duration::from_secs(600)),
        app_stall: Duration::from_secs(900),
        ..options
    }
}

fn start(first: u32, options: Options) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().unwrap();
    let source = APP.replace("FIRST", &first.to_string());
    let app = AppSpec { css: String::new(), source, filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    addr
}

struct Window {
    client: Client,
    text: TextFonts,
    screen: Vec<aura_render::DisplayCommand>,
}

impl Window {
    fn open(addr: SocketAddr) -> Self {
        // A thread isolation has nobody to ping while its app runs, so the client is patient.
        let patient = Duration::from_secs(900);
        let options = ClientOptions { dead_after: patient, attempt_timeout: patient, start_timeout: patient, ..Default::default() };
        let client = Client::start(addr, 400, 600, 1.0, options);
        Self { client, text: TextFonts::new(), screen: Vec::new() }
    }

    /// Polls until `text` is on the screen, or the client is told why it is not to be. Returns the time it took.
    fn until(&mut self, text: &str) -> Result<Duration, String> {
        let started = Instant::now();
        loop {
            self.client.poll()?;
            if let Some(commands) = self.client.draw_tree(&mut self.text).expect("a tree the client can draw") {
                self.screen = commands;
            }
            if self.client.state() == ConnState::Online && texts(&self.screen).iter().any(|shown| shown == text) {
                return Ok(started.elapsed());
            }
            assert!(started.elapsed() < Duration::from_secs(900), "no {text:?}: {:?}", self.client.state());
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Polls for `time`. A window that nobody polls says nothing to the server, which drops its connection; this takes it
    /// up again, as a client's own loop would have.
    fn settle(&mut self, time: Duration) {
        let started = Instant::now();
        while started.elapsed() < time {
            self.client.poll().expect("the session goes on");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn click(&mut self, label: &str) {
        let (x, y) = text_centre(&self.screen, label).unwrap_or_else(|| panic!("no {label:?} in {:?}", texts(&self.screen)));
        self.client.send(Event::PointerDown { button: Button::Left, x, y }).unwrap();
        self.client.send(Event::PointerUp { button: Button::Left, x, y }).unwrap();
    }

    fn items(&self) -> (u64, u64) {
        self.client.tree().expect("a tree").store().weight()
    }
}

fn a_screen_past_the_item_limit_ends_the_session_and_the_client_is_told() {
    let addr = start(0, roomy(common::options()));
    let mut other = Window::open(addr);
    other.until("Selects 0").expect("another session");
    let mut window = Window::open(addr);
    window.until("Selects 0").expect("a session");

    window.click("Under");
    let took = window.until("Selects 3").expect("a screen under the limit");
    let (items, bytes) = window.items();
    eprintln!("under the limit: {items} items, {} MiB as the tree counts, in {took:?}", bytes >> 20);
    assert!(items > 3 * EACH && items <= MAX_TREE_ITEMS, "{items}");

    window.click("Over");
    let started = Instant::now();
    let told = window.until("Selects 4").expect_err("a screen past the limit");
    eprintln!("over the limit: told after {:?}: {told}", started.elapsed());
    // The bytes of a fourth select are a third more than those above, far from their own limit: it is the items.
    assert!(bytes * 4 / 3 < ract_remote::tree::MAX_TREE_BYTES);
    assert!(told.contains("a tree too large"), "{told}");

    other.settle(Duration::from_secs(3));
    other.until("Selects 0").expect("the other session is there");
    other.click("Click");
    other.until("Count 1").expect("the other session goes on");
}

fn a_first_screen_past_the_item_limit_is_told_to_the_client() {
    let mut window = Window::open(start(4, roomy(common::options())));
    let started = Instant::now();
    let told = window.until("Selects 4").expect_err("a screen past the limit");
    eprintln!("first screen over the limit: told after {:?}: {told}", started.elapsed());
    assert!(told.contains("a tree too large"), "{told}");
}

/// The reason that the limit is out of reach of an app with the server as it comes.
fn with_the_default_memory_the_javascript_ends_first() {
    let options = Options { pointer: PointerMode::Tree, js_turn: Some(Duration::from_secs(600)), app_stall: Duration::from_secs(900), ..common::options() };
    let mut window = Window::open(start(0, options));
    window.until("Selects 0").expect("a session");
    window.click("Over");
    let told = window.until("Selects 4").expect_err("an app past a limit");
    eprintln!("with the default memory: {told}");
    assert!(told.contains("out of memory"), "{told}");
}

in_both_isolations!(
    #[ignore = "takes GiB of memory and minutes: run it in a release build"]
    a_screen_past_the_item_limit_ends_the_session_and_the_client_is_told,
    #[ignore = "takes GiB of memory and minutes: run it in a release build"]
    a_first_screen_past_the_item_limit_is_told_to_the_client,
    #[ignore = "takes GiB of memory and minutes: run it in a release build"]
    with_the_default_memory_the_javascript_ends_first,
);
