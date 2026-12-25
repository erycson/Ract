//! A server in `PointerMode::Tree` and a client with no window, over loopback: the server sends the tree of each screen, and
//! the client lays it out, runs its input and sends the acts back.

#[path = "../../ract-net/tests/certs/mod.rs"]
mod certs;
#[path = "../../ract-server/tests/common/mod.rs"]
mod common;
#[path = "../../ract-server/tests/peer/mod.rs"]
mod peer;
mod proxy;

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::{Duration, Instant};

use aura_core::TextFonts;
use aura_render::DisplayCommand;
use certs::Authority;
use peer::{Peer, Welcome};
use proxy::{Mode, Proxy};
use ract_client::{text_centre, texts, Assets, Client, ClientOptions, ConnState, Credential, Delivery, Endpoint, Fingerprint, Target, TlsConnector};
use ract_net::{Heartbeat, Link, TlsAcceptor};
use ract_remote::{AssetPolicy, Button, Event, PointerMode, Resume, ServerMsg, Source, Token};
use ract_server::{serve, AppSpec, Auth, Isolation, Options, TlsFiles};

const CSS: &str = "
    .list { height: 60px; overflow-y: auto; }
    .row { height: 30px; flex-shrink: 0; }
    input { width: 200px; height: 24px; }
    .narrow { width: 70px; }
";

const APP: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        const [name, setName] = React.useState("");
        const [pick, setPick] = React.useState("a");
        const [top, setTop] = React.useState("?");
        const row = React.useRef(null);
        const list = React.useRef(null);
        const jump = () => {
            list.current.scrollTop = 45;
            list.current.scrollTo(0, 45);
            row.current.scrollIntoView();
            setTop("jumped");
        };
        return (
            <div>
                <input value={name} onChange={(e) => setName(e.target.value)} />
                <span>{`Hello ${name}.`}</span>
                <span>{`Count ${count}`}</span>
                <button onClick={() => setCount(count + 1)}>Click</button>
                <select value={pick} onChange={(e) => setPick(e.target.value)}>
                    <option value="a">First</option><option value="b">Second</option>
                </select>
                <span>{`Picked ${pick}`}</span>
                <div className="list" ref={list}>
                    {[1, 2, 3, 4, 5, 6].map((n) => <div className="row" key={n} ref={n === 1 ? row : null}>{`Row ${n}`}</div>)}
                </div>
                <button onClick={() => setTop(Math.round(row.current.getBoundingClientRect().top - list.current.getBoundingClientRect().top))}>Measure</button>
                <button onClick={jump}>Jump</button>
                <span>{`Top ${top}`}</span>
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

const SIZE: (u32, u32) = (400, 600);

/// Starts a server that sends `source` as trees, with `options` for the rest, and returns its address.
fn start(source: &str, options: Options) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: CSS.to_string(), source: source.to_string(), filename: "App.tsx".to_string() };
    let options = Options { pointer: PointerMode::Tree, ..options };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    addr
}

/// The client's settings for these tests: quick retries, and input kept while the connection is down.
fn options() -> ClientOptions {
    ClientOptions {
        heartbeat: Heartbeat { every: Duration::from_millis(100), silence: Duration::from_secs(2) },
        attempt_timeout: Duration::from_secs(2),
        backoff: Duration::from_millis(20),
        backoff_max: Duration::from_millis(100),
        offline_after: Duration::from_secs(60),
        queue_limit: 16,
        ..ClientOptions::default()
    }
}

/// A client and what its window would draw with.
struct Window {
    client: Client,
    text: TextFonts,
}

impl Window {
    fn open(addr: SocketAddr) -> Self {
        Self::with(Client::start(addr, SIZE.0, SIZE.1, 1.0, options()))
    }

    fn with(client: Client) -> Self {
        Self { client, text: TextFonts::new() }
    }

    fn draw(&mut self) -> Vec<DisplayCommand> {
        self.client.draw_tree(&mut self.text).expect("a tree the client can draw").unwrap_or_default()
    }

    fn shows(&mut self, text: &str) -> bool {
        texts(&self.draw()).iter().any(|t| t == text)
    }

    /// Polls and draws until `done` holds. Returns the screens that came in on the way. Fails after a minute.
    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) -> usize {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut screens = 0;
        loop {
            screens += self.client.poll().unwrap_or_else(|e| panic!("{what}: the client failed: {e}")).frames;
            if done(self) {
                return screens;
            }
            assert!(Instant::now() < deadline, "{what}: {:?}, on screen {:?}", self.client.state(), texts(&self.draw()));
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn until_shown(&mut self, text: &str) {
        self.until(text, |w| w.client.state() == ConnState::Online && w.shows(text));
    }

    fn poll_for(&mut self, span: Duration) {
        let end = Instant::now() + span;
        while Instant::now() < end {
            self.client.poll().expect("the client keeps polling");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn centre(&mut self, label: &str) -> (f32, f32) {
        let commands = self.draw();
        text_centre(&commands, label).unwrap_or_else(|| panic!("no {label:?} in {:?}", texts(&commands)))
    }

    /// Presses and releases the left button. Returns what became of the release, which is where a click runs.
    fn press(&mut self, (x, y): (f32, f32)) -> Delivery {
        self.client.send(Event::PointerDown { button: Button::Left, x, y }).expect("the press");
        let up = self.client.send(Event::PointerUp { button: Button::Left, x, y }).expect("the release");
        self.draw();
        up
    }

    fn click(&mut self, label: &str) -> Delivery {
        let at = self.centre(label);
        self.press(at)
    }

    fn typed(&mut self, text: &str) {
        for ch in text.chars() {
            self.client.send(Event::Char { ch }).expect("a character");
        }
    }
}

fn the_first_screen_comes_as_a_tree_and_a_click_changes_it() {
    let mut window = Window::open(start(APP, common::options()));
    window.until_shown("Count 0");
    assert_eq!(window.client.pointer_mode(), PointerMode::Tree);
    assert!(window.client.mirror().display().is_empty(), "no command of the server's");
    assert!(matches!(window.click("Click"), Delivery::Sent(_)));
    window.until_shown("Count 1");
}

fn typing_shows_at_once_while_the_answers_are_held_and_the_app_gets_all_of_it() {
    let proxy = Proxy::start(start(APP, common::options()));
    let mut window = Window::open(proxy.addr);
    window.until_shown("Hello .");
    window.press((20.0, 12.0));
    proxy.set(Mode::Freeze);
    for (typed, so_far) in [("a", "a"), ("bc", "abc"), ("d", "abcd")] {
        window.typed(typed);
        assert!(window.shows(so_far), "{:?}", texts(&window.draw()));
        assert!(window.shows("Hello ."), "the app has not heard any of it");
    }
    proxy.set(Mode::Forward);
    // No answer on the way takes a character back.
    window.until("the app's text", |w| {
        assert!(w.shows("abcd"), "{:?}", texts(&w.draw()));
        w.shows("Hello abcd.")
    });
}

fn a_choice_in_a_select_opened_by_the_client_reaches_the_app() {
    let mut window = Window::open(start(APP, common::options()));
    window.until_shown("Picked a");
    assert_eq!(window.click("First  v"), Delivery::Discarded, "the popup is the client's own");
    assert!(window.shows("Second"), "{:?}", texts(&window.draw()));
    let at = window.centre("Second");
    window.press(at);
    window.until_shown("Picked b");
    assert!(window.shows("Second  v"));
}

/// Turns the wheel over the list and returns how far its first row went.
fn wheel(window: &mut Window) -> f32 {
    let (x, y) = window.centre("Row 1");
    window.client.send(Event::Wheel { x, y, dx: 0.0, dy: -20.0 }).expect("a wheel turn");
    let list = window.draw();
    let after = text_centre(&list, "Row 1").expect("the row is drawn, clipped").1;
    assert!(after < y, "the list moved before any answer");
    y - after
}

fn a_scroll_moves_the_client_at_once_and_the_app_measures_it_there() {
    let mut window = Window::open(start(APP, common::options()));
    window.until_shown("Top ?");
    let moved = wheel(&mut window);
    let place = window.centre("Row 1");
    window.click("Measure");
    window.until_shown(&format!("Top {}", -moved.round()));
    assert_eq!(window.centre("Row 1"), place, "the answer leaves the list where the user put it");
}

/// A tip placed by the box of a word of a paragraph, and the width of a card, both measured as they are first shown.
const TIP: &str = r#"
    function App() {
        const card = React.useRef(null);
        const word = React.useRef(null);
        const [width, setWidth] = React.useState("unknown");
        const [tall, setTall] = React.useState(20);
        const [heard, setHeard] = React.useState("");
        const [at, setAt] = React.useState({ left: 300, top: 300 });
        React.useLayoutEffect(() => {
            const box = card.current.getBoundingClientRect();
            setWidth(`${box.width}x${box.height}`);
            const { left, bottom } = word.current.getBoundingClientRect();
            if (left !== at.left || bottom !== at.top) setAt({ left, top: bottom });
        });
        React.useEffect(() => {
            new ResizeObserver(([entry]) => setHeard(`${entry.contentRect.width}x${entry.contentRect.height}`)).observe(card.current);
        }, []);
        return (
            <div>
                <div ref={card} style={{ width: "50%" }}><div style={{ height: tall }} /></div>
                <button onClick={() => setTall(tall + 30)}>Grow</button>
                <p>a tip for <b ref={word}>word</b> here</p>
                <div>{`Width ${width}`}</div><div>{`Heard ${heard}`}</div>
                <div style={{ position: "absolute", ...at }}>tip</div>
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// Whether the tip is right under its word, as the client draws them.
fn tip_is_placed(window: &mut Window) -> bool {
    let commands = window.draw();
    let left = |label: &str| {
        commands.iter().find_map(|cmd| match cmd {
            DisplayCommand::Text { text, rect, .. } if text.trim() == label => Some((rect.x, rect.y, rect.height)),
            _ => None,
        })
    };
    let (Some(word), Some(tip)) = (left("word"), left("tip")) else { return false };
    (word.0 - tip.0).abs() < 1.0 && tip.1 > word.1 && tip.1 < word.1 + 2.0 * word.2
}

fn a_layout_effect_measures_the_first_screen_before_it_is_shown() {
    let proxy = Proxy::start(start(TIP, Options { park_for: Duration::from_secs(30), ..common::options() }));
    let mut window = Window::open(proxy.addr);
    window.until("the first screen", |w| {
        let shown = !w.draw().is_empty();
        assert!(!shown || w.shows("Width 200x20") && tip_is_placed(w), "{:?}", texts(&w.draw()));
        shown
    });
    window.until_shown("Heard 200x20");
    // New content and a new window size.
    window.click("Grow");
    window.until("the growth", |w| w.shows("Width 200x50") && w.shows("Heard 200x50") && tip_is_placed(w));
    window.client.send(Event::Resize { width: 500, height: 600, scale: 1.0 }).expect("a resize");
    window.until("the resize", |w| w.shows("Width 250x50") && w.shows("Heard 250x50") && tip_is_placed(w));
    // A resize while away is measured once the session is back.
    drop_connection(&proxy, &mut window);
    window.client.send(Event::Resize { width: 600, height: 600, scale: 1.0 }).expect("a resize");
    proxy.set(Mode::Forward);
    window.until("the resume", |w| w.client.state() == ConnState::Online && w.shows("Width 300x50") && tip_is_placed(w));
    // The boxes are the server's own, so a screen that measures and does not change is sent once.
    window.poll_for(Duration::from_millis(700));
    assert_eq!(window.client.poll().expect("the client").frames, 0);
}

fn a_scroll_of_the_app_moves_the_client_which_tells_the_app_where_it_stands() {
    let mut window = Window::open(start(APP, common::options()));
    window.until_shown("Top ?");
    let place = window.centre("Row 1");
    // The app writes 45 twice and then shows the first row, so the list ends at its top wherever the user had it.
    wheel(&mut window);
    window.click("Jump");
    window.until("the scroll", |w| w.shows("Top jumped") && w.centre("Row 1") == place);
    // The app reads the place the user leaves it at after that, and no scroll of its own comes back.
    let moved = wheel(&mut window);
    window.click("Measure");
    window.until_shown(&format!("Top {}", -moved.round()));
    window.poll_for(Duration::from_millis(200));
    assert_eq!(window.centre("Row 1").1, place.1 - moved);
}

/// A chat: each message is added at the end and scrolled to, as such apps do.
const CHAT: &str = r#"
    function App() {
        const [messages, setMessages] = React.useState(Array.from({ length: 10 }, (_, i) => i + 1));
        const [shown, setShown] = React.useState(true);
        const [heard, setHeard] = React.useState(-1);
        const list = React.useRef(null);
        const third = React.useRef(null);
        React.useEffect(() => { if (list.current) list.current.scrollTop = list.current.scrollHeight; }, [messages]);
        const late = () => {
            setShown(false);
            // The list has no box yet when it is scrolled, and the same commit gives it one.
            setTimeout(() => { setShown(true); setMessages((all) => [...all, all.length + 1]); }, 50);
        };
        return (
            <div>
                <button onClick={() => setMessages([...messages, messages.length + 1])}>Add</button>
                <button onClick={() => third.current.scrollIntoView({ block: "start" })}>Third</button>
                <button onClick={late}>Late</button>
                <span>{`Heard ${heard}`}</span>
                {shown && <div className="list" ref={list} onScroll={(e) => setHeard(Math.round(e.currentTarget.scrollTop))}>
                    {messages.map((n) => <div className="row" key={n} ref={n === 3 ? third : null}>{`Message ${n}`}</div>)}
                </div>}
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// How far down the row `label` is, if it is on the screen or clipped off it.
fn row_at(window: &mut Window, label: &str) -> Option<f32> {
    let commands = window.draw();
    text_centre(&commands, label).map(|(_, y)| y)
}

fn a_chat_stays_at_its_end_and_leaves_the_user_where_they_scroll() {
    let proxy = Proxy::start(start(CHAT, Options { park_for: Duration::from_secs(30), ..common::options() }));
    let mut window = Window::open(proxy.addr);
    // Ten rows of 30 and the tail of 12, in a view of 60.
    window.until_shown("Heard 252");
    let end = row_at(&mut window, "Message 10").unwrap();
    window.click("Add");
    window.until("the new message at the end", |w| w.shows("Heard 282") && row_at(w, "Message 11") == Some(end));

    window.click("Third");
    window.until_shown("Heard 60");
    let top = row_at(&mut window, "Message 3").unwrap();
    assert!(top < end);

    // What the user does after a scroll of the app stays.
    let (x, y) = window.centre("Message 3");
    window.client.send(Event::Wheel { x, y, dx: 0.0, dy: -7.0 }).expect("a wheel turn");
    window.until("the user's scroll", |w| row_at(w, "Message 3").is_some_and(|at| at < top) && !w.shows("Heard 60"));
    let place = row_at(&mut window, "Message 3");
    window.poll_for(Duration::from_millis(200));
    assert_eq!(row_at(&mut window, "Message 3"), place);

    // Nor does a resume make an old scroll again.
    drop_connection(&proxy, &mut window);
    proxy.set(Mode::Forward);
    window.until("the resume", |w| w.client.state() == ConnState::Online);
    window.poll_for(Duration::from_millis(200));
    assert_eq!(row_at(&mut window, "Message 3"), place);

    // A scroll in the commit that brings its view back finds the view there.
    window.click("Late");
    // The view is gone for 50 ms, which a loaded machine may not show: the message only a new view has says it came back.
    window.until("the list at its end again", |w| row_at(w, "Message 12") == Some(end));
}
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

fn an_image_the_client_has_no_file_of_is_asked_for_and_drawn() {
    PUBLIC.call_once(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("tree-public");
        std::fs::create_dir_all(dir.join("img")).expect("the public folder");
        std::fs::write(dir.join("img/a.png"), PNG).expect("the picture");
        std::env::set_var("RACT_PUBLIC_DIR", &dir);
    });
    let app = r#"ReactDOM.createRoot(document.getElementById("root")).render(<div><img src="/img/a.png" /><p>After</p></div>);"#;
    let addr = start(app, Options { assets: AssetPolicy::new(Source::Local), ..common::options() });
    let mut client = Client::start(addr, SIZE.0, SIZE.1, 1.0, options());
    // A folder with nothing in it, so the client has to ask. Each isolation runs at the same time, in its own.
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("tree-client-{:?}", common::options().isolation));
    std::fs::create_dir_all(&dir).expect("the client's folder");
    client.set_assets(Assets { dir: Some(dir), hosts: Vec::new() }).expect("the client's files");
    let mut window = Window::with(client);
    // The client draws an image only once it has the pixels.
    window.until("the picture", |w| {
        w.draw().iter().any(|cmd| matches!(cmd, DisplayCommand::Image { rgba, .. } if rgba.len() == 16))
    });
    assert!(window.shows("After"));
}

/// Records every state the client moves to, in order.
fn record_states(client: &mut Client) -> Arc<Mutex<Vec<ConnState>>> {
    let states = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&states);
    client.on_state(move |state| log.lock().unwrap_or_else(|e| e.into_inner()).push(state));
    states
}

/// Drops the connection and holds the next ones off.
fn drop_connection(proxy: &Proxy, window: &mut Window) {
    proxy.set(Mode::Refuse);
    proxy.cut();
    window.until("the drop", |w| w.client.state() == ConnState::Reconnecting);
}

fn a_resumed_session_keeps_the_place_and_runs_what_was_done_while_away_once() {
    let proxy = Proxy::start(start(APP, Options { park_for: Duration::from_secs(30), ..common::options() }));
    let mut window = Window::open(proxy.addr);
    window.until_shown("Count 0");
    let moved = wheel(&mut window);
    let place = window.centre("Row 1");

    drop_connection(&proxy, &mut window);
    assert!(window.shows("Count 0"), "the last screen stays");
    window.press((20.0, 12.0));
    window.typed("ab");
    assert!(window.shows("ab"), "{:?}", texts(&window.draw()));
    assert!(matches!(window.click("Click"), Delivery::Queued(_)));

    proxy.set(Mode::Forward);
    window.until("the resume", |w| w.client.state() == ConnState::Online && w.shows("Count 1") && w.shows("Hello ab."));
    assert_eq!(window.centre("Row 1"), place, "the list stands where it was");
    // Acts run in order, so a second run of the click would show before the answer to this one.
    window.click("Measure");
    window.until_shown(&format!("Top {}", -moved.round()));
    assert!(window.shows("Count 1"), "the click ran once: {:?}", texts(&window.draw()));
}

/// Elements inside paragraphs that hear the pointer, one of them over two lines.
const SPANS: &str = r#"
    function App() {
        const [log, setLog] = React.useState("");
        const heard = (what) => () => setLog((all) => all + what + ".");
        return <div>
            <p>Say <b onMouseEnter={heard("in")} onMouseLeave={heard("out")} onClick={heard("click")}>here</b> now</p>
            <div className="narrow"><p>z <i onMouseEnter={heard("wrap")} onMouseLeave={heard("gone")}>aaaaaa bbbbbb</i></p></div>
            <span>{`Heard ${log}`}</span>
        </div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn an_element_inside_a_paragraph_hears_the_pointer_and_still_does_after_a_resume() {
    let proxy = Proxy::start(start(SPANS, Options { park_for: Duration::from_secs(30), ..common::options() }));
    let mut window = Window::open(proxy.addr);
    window.until_shown("Heard ");
    let here = window.centre("here");
    let (first, second) = (window.centre("aaaaaa"), window.centre("bbbbbb"));
    assert!(first.1 < second.1, "the element is over two lines");
    let off = (300.0, 500.0);
    let hover = |window: &mut Window, (x, y): (f32, f32)| {
        window.client.move_pointer(x, y).expect("a move");
        window.draw();
    };

    hover(&mut window, here);
    window.until_shown("Heard in.");
    window.press(here);
    window.until_shown("Heard in.click.");
    hover(&mut window, off);
    window.until_shown("Heard in.click.out.");

    // Both lines are the one element's, so it is left and entered once over them.
    hover(&mut window, first);
    hover(&mut window, off);
    hover(&mut window, second);
    hover(&mut window, off);
    let so_far = "Heard in.click.out.wrap.gone.wrap.gone.";
    window.until_shown(so_far);

    drop_connection(&proxy, &mut window);
    proxy.set(Mode::Forward);
    window.until("the resume", |w| w.client.state() == ConnState::Online && w.shows(so_far));
    hover(&mut window, here);
    window.until_shown(&format!("{so_far}in."));
    window.press(here);
    window.until_shown(&format!("{so_far}in.click."));
}

/// A field whose Enter sends its text and empties it, and a counter whose click adds to the count of its own render.
const COMPOSER: &str = r#"
    function App() {
        const [text, setText] = React.useState("");
        const [sent, setSent] = React.useState([]);
        const [count, setCount] = React.useState(0);
        return <div>
            <input value={text} onChange={(e) => setText(e.target.value)}
                onKeyDown={(e) => { if (e.key === "Enter") { setSent([...sent, text]); setText(""); } }} />
            <span>{`Sent ${sent.join("|")}.`}</span>
            <span>{`Count ${count}`}</span>
            <button onClick={() => setCount(count + 1)}>Click</button>
        </div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn enter(window: &mut Window) {
    window.client.send(Event::Key { virtual_key: 0x0D, down: true }).expect("the key");
    window.client.send(Event::Char { ch: '\r' }).expect("its character");
}

fn acts_that_arrive_together_each_see_what_the_one_before_them_did() {
    let proxy = Proxy::start(start(COMPOSER, Options { park_for: Duration::from_secs(30), ..common::options() }));
    let mut window = Window::open(proxy.addr);
    window.until_shown("Count 0");
    // What is done while away arrives in one burst at the resume.
    drop_connection(&proxy, &mut window);
    window.press((20.0, 12.0));
    window.typed("abc");
    enter(&mut window);
    window.press((20.0, 12.0));
    window.typed("de");
    window.click("Click");
    window.click("Click");
    proxy.set(Mode::Forward);
    window.until_shown("Count 2");
    assert!(window.shows("Sent abc."), "{:?}", texts(&window.draw()));
    assert!(window.shows("de"), "the Enter emptied the field in front of it: {:?}", texts(&window.draw()));
}

fn a_long_text_typed_while_away_drops_no_click() {
    let proxy = Proxy::start(start(COMPOSER, Options { park_for: Duration::from_secs(30), ..common::options() }));
    let mut window = Window::open(proxy.addr);
    window.until_shown("Count 0");
    drop_connection(&proxy, &mut window);
    window.click("Click");
    window.press((20.0, 12.0));
    let text = "a text of far more letters than the acts that are kept";
    window.typed(text);
    enter(&mut window);
    // The text is one act. Past the limit it is the new act that is refused, and the caller is told.
    let kept = (0..20).filter(|_| matches!(window.click("Click"), Delivery::Queued(_))).count();
    assert_eq!(kept, options().queue_limit - 3);
    assert_eq!(window.click("Click"), Delivery::Discarded);
    proxy.set(Mode::Forward);
    window.until_shown(&format!("Count {}", kept + 1));
    assert!(window.shows(&format!("Sent {text}.")), "{:?}", texts(&window.draw()));
}

fn a_session_that_expired_is_replaced_by_a_new_screen_that_works() {
    let proxy = Proxy::start(start(APP, Options { park_for: Duration::from_millis(50), ..common::options() }));
    let mut window = Window::open(proxy.addr);
    let states = record_states(&mut window.client);
    window.until_shown("Count 0");
    let rest = window.centre("Row 1");
    wheel(&mut window);
    window.click("Click");
    window.until_shown("Count 1");

    drop_connection(&proxy, &mut window);
    window.click("Click");
    // Nothing tells the client that the server let the session go, so this gives it many times what it takes.
    window.poll_for(Duration::from_secs(3));
    proxy.set(Mode::Forward);
    // The click was for the session that is gone.
    window.until_shown("Count 0");
    assert_eq!(window.centre("Row 1"), rest, "nothing of the old session's place is left");
    let seen = states.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(seen, [ConnState::Online, ConnState::Reconnecting, ConnState::Expired, ConnState::Online]);
    window.click("Click");
    window.until_shown("Count 1");
}

/// Changes a megabyte of its screen every few milliseconds, so the connection of a client that does not read is soon full.
const TICKER: &str = r#"
    function App() {
        const [tick, setTick] = React.useState(0);
        React.useEffect(() => { const id = setInterval(() => setTick((n) => n + 1), 10); return () => clearInterval(id); }, []);
        return <div><p>{`Tick ${tick}`}</p><input value={"x".repeat(1000000) + tick} /></div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn tick(client: &Client) -> Option<u32> {
    let store = client.tree()?.store();
    let mut at = vec![store.root()?];
    while let Some(id) = at.pop() {
        let node = store.node(id)?;
        if let ract_remote::tree::Node::Span { text, .. } = node {
            if let Some(n) = text.strip_prefix("Tick ") {
                return n.parse().ok();
            }
        }
        at.extend(store.children(id));
    }
    None
}

fn a_client_that_stops_reading_gets_one_screen_for_all_it_missed() {
    let mut window = Window::open(start(TICKER, common::options()));
    window.until("the first screen", |w| tick(&w.client).is_some());
    let before = tick(&window.client).expect("a tick");
    // While the client reads nothing the connection fills up, and what does not fit on it is never made: a jump in the ticks.
    // How long that takes is the machine's business, so each round waits longer than the last.
    // Each update is checked against the ones before it, so one that was dropped would be an error here.
    let mut at = before;
    let mut screens = 0;
    let mut largest = 0;
    for pause in [1, 2, 4, 8, 16, 32] {
        thread::sleep(Duration::from_secs(pause));
        let end = Instant::now() + Duration::from_secs(10);
        while largest < 20 && Instant::now() < end {
            screens += window.client.poll().expect("a whole tree each time").frames;
            let now = tick(&window.client).expect("a tick");
            largest = largest.max(now - at);
            at = now;
        }
        if largest >= 20 {
            break;
        }
    }
    assert!(largest >= 20, "no jump: tick {at} after {screens} screens from {before}");
    assert!(at - before > screens as u32, "{} ticks in {screens} screens", at - before);
    // The connection keeps up again afterwards.
    window.until("another tick", |w| tick(&w.client).is_some_and(|now| now > at + 3));
}

/// Apps stopped by a limit in each place that runs their code: the closure of an act, the render before the next act, and
/// the closure told of a layout.
const GREEDY: &str = r#"
    const kept = [];
    const loop = () => { try { for (;;) {} } catch (e) {} };
    const hoard = () => { try { for (let i = 0; i < 256; i++) kept.push(new Uint8Array(1 << 22)); } catch (e) {} };
    function App() {
        const [count, setCount] = React.useState(0);
        const [mode, setMode] = React.useState("");
        if (mode === "render") loop();
        return <div>
            <span>{`Count ${count}`}</span>
            <button onClick={() => setCount(count + 1)}>Click</button>
            <button onClick={loop}>Act</button>
            <button onClick={hoard}>Memory</button>
            <button onClick={() => setMode("render")}>Render</button>
            <button onClick={() => setMode("layout")}>Layout</button>
            {mode === "layout" && <div ref={(el) => { if (el) new ResizeObserver(loop).observe(el); }}>Measured</div>}
        </div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// Presses `button`, then "Click" before any answer, and expects the session to be ended for `reason`, alone.
fn is_ended_alone(button: &str, reason: &str) {
    ended_alone(GREEDY, button, reason);
}

/// `is_ended_alone` for the app `source`.
fn ended_alone(source: &str, button: &str, reason: &str) {
    // To start is a turn too, and a debug build on a loaded machine must get through it.
    let options = Options { js_turn: Some(Duration::from_secs(8)), js_memory_bytes: Some(128 << 20), ..common::options() };
    ended_alone_with(options, source, button, reason);
}

/// `ended_alone` for a server of `options`.
fn ended_alone_with(options: Options, source: &str, button: &str, reason: &str) {
    let addr = start(source, options);
    let mut other = Window::open(addr);
    other.until_shown("Count 0");
    let mut greedy = Window::open(addr);
    greedy.until_shown("Count 0");
    greedy.click(button);
    greedy.click("Click");
    let deadline = Instant::now() + Duration::from_secs(60);
    let told = loop {
        if let Err(e) = greedy.client.poll() {
            break e;
        }
        other.client.poll().expect("the other session goes on");
        assert!(Instant::now() < deadline, "{button}: the session goes on: {:?}", greedy.client.state());
        thread::sleep(Duration::from_millis(2));
    };
    assert!(told.contains(reason), "{button}: {told}");
    other.click("Click");
    other.until_shown("Count 1");
}

fn an_app_that_does_not_yield_in_the_closure_of_an_act_is_ended_with_that_reason() {
    is_ended_alone("Act", "the app ran too long without yielding");
}

fn an_app_that_does_not_yield_in_a_render_between_two_acts_is_ended_with_that_reason() {
    is_ended_alone("Render", "the app ran too long without yielding");
}

fn an_app_that_does_not_yield_when_it_is_measured_is_ended_with_that_reason() {
    is_ended_alone("Layout", "the app ran too long without yielding");
}

fn an_app_that_passes_its_memory_in_an_act_is_ended_with_that_reason() {
    is_ended_alone("Memory", "the app ran out of memory");
}

/// Boxes of every kind, one in another, as many as its buttons say.
const DEEP: &str = r#"
    const TAGS = ["table", "tbody", "tr", "td", "div", "div", "button", "div"];
    const STYLES = { 4: { display: "grid" }, 5: { overflowY: "auto", height: "90%" }, 6: { display: "flex" } };
    function App() {
        const [count, setCount] = React.useState(0);
        const [levels, setLevels] = React.useState(1);
        let node = <span>Inside</span>;
        for (let i = levels - 1; i >= 0; i--) node = React.createElement(TAGS[i % 8], { style: STYLES[i % 8] }, node);
        return <div>
            <span>{`Count ${count}`}</span>
            <div>{`Levels ${levels}`}</div>
            <button onClick={() => setCount(count + 1)}>Click</button>
            <button onClick={() => setLevels(440)}>Deep</button>
            <button onClick={() => setLevels(700)}>Deeper</button>
            {node}
        </div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn a_screen_near_the_depth_limit_is_drawn_by_both_ends() {
    let options = common::options();
    let run = move || {
        let mut window = Window::open(start(DEEP, options));
        window.until_shown("Levels 1");
        window.click("Deep");
        window.until_shown("Levels 440");
        window.click("Click");
        window.until_shown("Count 1");
    };
    thread::Builder::new().stack_size(aura_core::depth::STACK_BYTES).spawn(run).unwrap().join().unwrap();
}

fn an_app_with_a_screen_past_the_depth_limit_is_ended_with_that_reason() {
    ended_alone(DEEP, "Deeper", "nested too deep");
}

/// Screens at and past each limit, each behind a button.
const LARGE: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        const [mode, setMode] = React.useState("");
        // Only the label of the selected option is laid out, so the others weigh on the message alone.
        const big = mode === "big" ? "x".repeat(50000) : "";
        const options = mode === "big" ? 200 : 0;
        const areas = mode === "style" ? { gridTemplateAreas: `"${"a".repeat(17000)}"` } : undefined;
        return <div>
            <span>{`Count ${count}`}</span>
            <div>{`Mode ${mode}.`}</div>
            <button onClick={() => setCount(count + 1)}>Click</button>
            <button onClick={() => setMode("big")}>Big</button>
            <button onClick={() => setMode("style")}>Styled</button>
            <div style={areas}>Box</div>
            {options > 0 && <select value="0">
                {Array.from({ length: options }, (_, i) => <option key={i} value={String(i)}>{i === 0 ? "Zero" : big}</option>)}
            </select>}
        </div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn a_tree_over_one_message_arrives_whole() {
    let mut window = Window::open(start(LARGE, common::options()));
    window.until_shown("Count 0");
    window.click("Big");
    window.until_shown("Mode big.");
    let store = window.client.tree().expect("a tree").store();
    let mut at = vec![store.root().expect("a screen")];
    let mut bytes = 0;
    while let Some(id) = at.pop() {
        let node = store.node(id).expect("a node of the screen");
        if let ract_remote::tree::Node::Button { select: Some(select), .. } = node {
            bytes += select.options.iter().map(|(value, label)| value.len() + label.len()).sum::<usize>();
        }
        at.extend(store.children(id));
    }
    assert!(bytes > ract_remote::MAX_MESSAGE_BYTES, "only {bytes} bytes");
    window.click("Click");
    window.until_shown("Count 1");
}

fn a_tree_over_the_byte_limit_ends_the_session_with_that_reason() {
    // The limit that is given stands for the 64 MiB of the default.
    let options = Options { max_asset_bytes: 64 << 10, ..common::options() };
    ended_alone_with(options, LARGE, "Big", "over the 65536 byte limit");
}

fn a_style_too_large_to_send_ends_the_session_with_that_reason() {
    ended_alone_with(common::options(), LARGE, "Styled", "a style too large");
}

/// A turn longer than the client waits for a sign of life, after which the screen is over a limit.
const SLOW: &str = r#"
    function App() {
        const [slow, setSlow] = React.useState(false);
        const spin = () => { const end = Date.now() + 8000; while (Date.now() < end) {} setSlow(true); };
        const areas = slow ? { gridTemplateAreas: `"${"a".repeat(17000)}"` } : undefined;
        return <div><button onClick={spin}>Slow</button><div style={areas}>Count 0</div></div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// With the heartbeat of the client as it is by default.
fn a_reason_that_comes_after_a_long_turn_still_reaches_the_client() {
    let addr = start(SLOW, Options { js_turn: Some(Duration::from_secs(20)), ..common::options() });
    let patient = ClientOptions { heartbeat: Heartbeat::default(), ..options() };
    let mut window = Window::with(Client::start(addr, SIZE.0, SIZE.1, 1.0, patient));
    window.until_shown("Count 0");
    window.click("Slow");
    let deadline = Instant::now() + Duration::from_secs(40);
    let told = loop {
        if let Err(e) = window.client.poll() {
            break e;
        }
        assert!(Instant::now() < deadline, "the reason never came: {:?}", window.client.state());
        thread::sleep(Duration::from_millis(2));
    };
    assert!(told.contains("a style too large"), "{told}");
}

fn a_first_screen_over_a_limit_is_refused_with_that_reason() {
    let app = r#"ReactDOM.createRoot(document.getElementById("root"))
        .render(<div style={{ gridTemplateAreas: `"${"a".repeat(17000)}"` }}>Box</div>);"#;
    let mut client = Client::start(start(app, common::options()), SIZE.0, SIZE.1, 1.0, options());
    let deadline = Instant::now() + Duration::from_secs(60);
    let told = loop {
        match client.poll() {
            Err(e) => break e,
            Ok(_) => assert!(Instant::now() < deadline, "the session goes on: {:?}", client.state()),
        }
        thread::sleep(Duration::from_millis(2));
    };
    assert!(told.contains("a style too large"), "{told}");
}

/// A server with TLS and two users, its address and how a client of `ana` or `bia` reaches it through `through`.
struct Secured {
    addr: SocketAddr,
    pin: TlsConnector,
}

impl Secured {
    fn start(test: &str) -> Self {
        let identity = Authority::new("ract test authority").issue("127.0.0.1");
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("tree-tls-{test}-{:?}", common::options().isolation));
        std::fs::create_dir_all(&dir).expect("a folder");
        let tls = TlsFiles { certificate: dir.join("cert.pem"), key: dir.join("key.pem") };
        std::fs::write(&tls.certificate, &identity.certificate).expect("the certificate");
        std::fs::write(&tls.key, &identity.key).expect("the key");
        let tokens = dir.join("tokens");
        std::fs::write(&tokens, "ana:ana-secret\nbia:bia-secret\n").expect("the file of credentials");
        let park_for = Duration::from_secs(30);
        let addr = start(APP, Options { tls: Some(tls), auth: Auth::Tokens(tokens), park_for, ..common::options() });
        let acceptor = TlsAcceptor::from_pem(identity.certificate.as_bytes(), identity.key.as_bytes()).expect("a certificate");
        let pin: Fingerprint = acceptor.fingerprint().to_string().parse().expect("a fingerprint");
        Self { addr, pin: TlsConnector::pinned(pin).expect("a connector") }
    }

    fn endpoint(addr: SocketAddr) -> Endpoint {
        format!("wss://{addr}").parse().expect("an endpoint")
    }

    /// A raw client of the user `credential`, with what the server told it and its first screen taken.
    fn peer(&self, credential: &str, resume: Option<Token>) -> (Peer, Welcome) {
        let deadline = Instant::now() + Duration::from_secs(60);
        let bearer = format!("Bearer {credential}");
        loop {
            let headers = [("Authorization", bearer.as_str())];
            let link = Link::connect_with(&Self::endpoint(self.addr), Some(&self.pin), &headers).expect("a connection");
            // A token is refused for as long as the server holds its old connection.
            match Peer::over(link, resume.clone()) {
                Ok((mut peer, welcome)) => {
                    let first = peer.next(deadline).expect("the connection");
                    assert!(matches!(first, Some(ServerMsg::Tree(_))), "not a screen: {first:?}");
                    return (peer, welcome);
                }
                Err(e) => assert!(Instant::now() < deadline, "no welcome: {e}"),
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn a_session_over_tls_is_resumed_with_its_place_and_focus_and_each_act_runs_once() {
    let server = Secured::start("resume");
    let proxy = Proxy::start(server.addr);
    let target = Target::new(Secured::endpoint(proxy.addr), Some(server.pin.clone())).expect("a target");
    let target = target.with_credential(Credential::new("ana-secret").expect("a credential"), false).expect("over TLS");
    let mut window = Window::with(Client::start(target, SIZE.0, SIZE.1, 1.0, options()));
    window.until_shown("Count 0");
    let moved = wheel(&mut window);
    let place = window.centre("Row 1");

    // The act never reaches the server, so it is sent again.
    proxy.set(Mode::LoseUp);
    assert!(matches!(window.click("Click"), Delivery::Sent(_)));
    window.poll_for(Duration::from_millis(200));
    drop_connection(&proxy, &mut window);
    proxy.set(Mode::Forward);
    window.until("the click sent again", |w| w.client.state() == ConnState::Online && w.shows("Count 1"));
    assert_eq!(window.centre("Row 1"), place, "the list stands where it was");

    // The same for what is typed, with the focus on the input when the connection drops.
    window.press((20.0, 12.0));
    window.typed("a");
    window.until_shown("Hello a.");
    proxy.set(Mode::LoseUp);
    window.typed("b");
    window.poll_for(Duration::from_millis(200));
    drop_connection(&proxy, &mut window);
    proxy.set(Mode::Forward);
    window.until("the edit sent again", |w| w.client.state() == ConnState::Online && w.shows("Hello ab."));
    // With no press: the input still has the focus.
    window.typed("c");
    window.until_shown("Hello abc.");
    assert_eq!(window.centre("Row 1"), place);

    // The act runs and its answer is lost, so it is not run again.
    proxy.set(Mode::LoseDown);
    assert!(matches!(window.click("Click"), Delivery::Sent(_)));
    window.poll_for(Duration::from_millis(500));
    drop_connection(&proxy, &mut window);
    proxy.set(Mode::Forward);
    window.until("the resume", |w| w.client.state() == ConnState::Online && w.shows("Count 2"));
    // Acts run in order, so a second run of the click would show before the answer to this one.
    window.click("Measure");
    window.until_shown(&format!("Top {}", -moved.round()));
    assert!(window.shows("Count 2"), "the click ran twice: {:?}", texts(&window.draw()));
}

fn the_token_of_a_tree_session_is_nothing_to_another_user() {
    let server = Secured::start("users");
    let (ana, welcome) = server.peer("ana-secret", None);
    // With its client there and without it.
    let (_bia, back) = server.peer("bia-secret", Some(welcome.token.clone()));
    assert_eq!(back.resume, Resume::Expired);
    assert_ne!(back.token, welcome.token);
    drop(ana);
    thread::sleep(Duration::from_millis(300));
    let (_bia, back) = server.peer("bia-secret", Some(welcome.token.clone()));
    assert_eq!(back.resume, Resume::Expired);
    let (_ana, back) = server.peer("ana-secret", Some(welcome.token));
    assert_eq!(back.resume, Resume::Resumed);
}

/// A click that takes `SPIN` of the turn it may have. The one numbered `LAST` then takes all the memory the app may have.
const SPINNER: &str = r#"
    const kept = [];
    let clicks = 0;
    function App() {
        const work = () => {
            const end = Date.now() + SPIN;
            while (Date.now() < end) {}
            if (++clicks === LAST) try { for (let i = 0; i < 256; i++) kept.push(new Uint8Array(1 << 22)); } catch (e) {}
        };
        return <div><span>Count 0</span><button onClick={work}>Work</button></div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// Clicks `clicks` times, each a turn of `spin`, with the last one out of memory, and returns what the client, with its default
/// settings, says when the session ends. Panics if it gets a new session instead.
fn told_of_the_end(options: Options, spin: Duration, clicks: u32) -> String {
    let app = SPINNER.replace("SPIN", &spin.as_millis().to_string()).replace("LAST", &clicks.to_string());
    let addr = start(&app, Options { js_memory_bytes: Some(128 << 20), ..options });
    let mut window = Window::with(Client::start(addr, SIZE.0, SIZE.1, 1.0, ClientOptions::default()));
    window.until_shown("Count 0");
    let states = record_states(&mut window.client);
    (0..clicks).for_each(|_| {
        window.click("Work");
    });
    the_end(&mut window, &states, spin * clicks + Duration::from_secs(30))
}

/// What the client says when its session ends, which it must within `limit`. Panics if it gets a new session instead.
fn the_end(window: &mut Window, states: &Mutex<Vec<ConnState>>, limit: Duration) -> String {
    let deadline = Instant::now() + limit;
    loop {
        if let Err(e) = window.client.poll() {
            return e;
        }
        let states = states.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let again = states.contains(&ConnState::Reconnecting) && window.client.state() == ConnState::Online;
        assert!(!again, "the client has a new session and was not told why: {states:?}");
        assert!(Instant::now() < deadline, "no end: {states:?}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// With the heartbeat, the turn limit and the stall time as they are by default, over several turns in a row.
fn an_app_out_of_memory_after_long_turns_tells_its_client() {
    let told = told_of_the_end(common::options(), Duration::from_secs(9), 4);
    assert!(told.contains("ran out of memory"), "{told}");
}

/// A turn longer than the client's `dead_after`, which only a `js_turn` and an `app_stall` above the default allow.
#[test]
fn a_session_that_ends_after_its_client_gave_up_on_the_turn_still_says_why() {
    let turn = Some(Duration::from_secs(45));
    let stall = Duration::from_secs(60);
    let options = Options { isolation: Isolation::Thread, js_turn: turn, app_stall: stall, ..Options::default() };
    let told = told_of_the_end(options, Duration::from_secs(33), 1);
    assert!(told.contains("ran out of memory"), "{told}");
}

/// The connection drops during a turn, which ends the session while the client is away. With the server's times as they are by
/// default.
fn a_session_that_ends_while_the_network_is_down_says_why_once_it_is_back() {
    let spin = Duration::from_secs(4);
    let app = SPINNER.replace("SPIN", &spin.as_millis().to_string()).replace("LAST", "1");
    let proxy = Proxy::start(start(&app, Options { js_memory_bytes: Some(128 << 20), ..common::options() }));
    let mut window = Window::open(proxy.addr);
    window.until_shown("Count 0");
    let states = record_states(&mut window.client);
    assert!(matches!(window.click("Work"), Delivery::Sent(_)));
    window.poll_for(Duration::from_secs(1));
    drop_connection(&proxy, &mut window);
    window.poll_for(spin + Duration::from_secs(1));
    proxy.set(Mode::Forward);
    let told = the_end(&mut window, &states, Duration::from_secs(30));
    assert!(told.contains("the app ran out of memory"), "{told}");

    // It stays that way: the client does not connect again.
    proxy.set(Mode::Refuse);
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        assert_eq!(window.client.poll().err().as_ref(), Some(&told));
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*states.lock().unwrap(), [ConnState::Reconnecting], "the states since the click");
}

in_both_isolations!(
    a_session_that_ends_while_the_network_is_down_says_why_once_it_is_back,
    an_app_out_of_memory_after_long_turns_tells_its_client,
    a_session_over_tls_is_resumed_with_its_place_and_focus_and_each_act_runs_once,
    the_token_of_a_tree_session_is_nothing_to_another_user,
    a_tree_over_one_message_arrives_whole,
    a_tree_over_the_byte_limit_ends_the_session_with_that_reason,
    a_style_too_large_to_send_ends_the_session_with_that_reason,
    a_first_screen_over_a_limit_is_refused_with_that_reason,
    a_reason_that_comes_after_a_long_turn_still_reaches_the_client,
    a_screen_near_the_depth_limit_is_drawn_by_both_ends,
    an_app_with_a_screen_past_the_depth_limit_is_ended_with_that_reason,
    an_app_that_does_not_yield_in_the_closure_of_an_act_is_ended_with_that_reason,
    an_app_that_does_not_yield_in_a_render_between_two_acts_is_ended_with_that_reason,
    an_app_that_does_not_yield_when_it_is_measured_is_ended_with_that_reason,
    an_app_that_passes_its_memory_in_an_act_is_ended_with_that_reason,
    the_first_screen_comes_as_a_tree_and_a_click_changes_it,
    typing_shows_at_once_while_the_answers_are_held_and_the_app_gets_all_of_it,
    a_choice_in_a_select_opened_by_the_client_reaches_the_app,
    a_scroll_moves_the_client_at_once_and_the_app_measures_it_there,
    a_layout_effect_measures_the_first_screen_before_it_is_shown,
    a_scroll_of_the_app_moves_the_client_which_tells_the_app_where_it_stands,
    a_chat_stays_at_its_end_and_leaves_the_user_where_they_scroll,
    an_image_the_client_has_no_file_of_is_asked_for_and_drawn,
    a_resumed_session_keeps_the_place_and_runs_what_was_done_while_away_once,
    an_element_inside_a_paragraph_hears_the_pointer_and_still_does_after_a_resume,
    acts_that_arrive_together_each_see_what_the_one_before_them_did,
    a_long_text_typed_while_away_drops_no_click,
    a_session_that_expired_is_replaced_by_a_new_screen_that_works,
    a_client_that_stops_reading_gets_one_screen_for_all_it_missed,
);
