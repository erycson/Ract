//! The client through a TCP proxy that the test can break: `Freeze` holds the bytes both ways (the connection stays open and
//! silent), `Refuse` closes each new connection at once, and `cut` closes the live ones. The server and the client are the
//! real ones, with no window.

#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ract_client::{text_centre, texts, Client, ClientOptions, ConnState, Delivery};
use ract_net::Heartbeat;
use ract_remote::{Button, Event, PointerMode};
use ract_server::{serve, AppSpec, Options};

const APP: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        return (
            <div>
                <span>Count {count}</span>
                <button onClick={() => setCount(count + 1)}>Click</button>
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Forward,
    Freeze,
    Refuse,
}

/// A TCP relay between the client and the server.
struct Proxy {
    addr: SocketAddr,
    mode: Arc<Mutex<Mode>>,
    /// The client's side of every live connection, so that `cut` can close them.
    live: Arc<Mutex<Vec<TcpStream>>>,
}

impl Proxy {
    fn start(upstream: SocketAddr) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
        let addr = listener.local_addr().expect("the listener's address");
        let mode = Arc::new(Mutex::new(Mode::Forward));
        let live = Arc::new(Mutex::new(Vec::new()));
        let (mode_for_accept, live_for_accept) = (Arc::clone(&mode), Arc::clone(&live));
        thread::spawn(move || {
            for client in listener.incoming().flatten() {
                if current(&mode_for_accept) == Mode::Refuse {
                    // Closed at once: the client's handshake fails.
                    continue;
                }
                let Ok(server) = TcpStream::connect(upstream) else {
                    continue;
                };
                let (Ok(keep), Ok(to_client), Ok(to_server)) = (client.try_clone(), client.try_clone(), server.try_clone())
                else {
                    continue;
                };
                live_for_accept.lock().unwrap_or_else(|e| e.into_inner()).push(keep);
                let up = Arc::clone(&mode_for_accept);
                thread::spawn(move || pump(client, to_server, up));
                let down = Arc::clone(&mode_for_accept);
                thread::spawn(move || pump(server, to_client, down));
            }
        });
        Proxy { addr, mode, live }
    }

    fn set(&self, mode: Mode) {
        *self.mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    }

    /// Closes every live connection, as a cable pulled out would.
    fn cut(&self) {
        for stream in self.live.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

fn current(mode: &Mutex<Mode>) -> Mode {
    *mode.lock().unwrap_or_else(|e| e.into_inner())
}

/// Copies bytes from one socket to the other, holding them while the mode is `Freeze`. When either side ends, both close.
fn pump(mut from: TcpStream, mut to: TcpStream, mode: Arc<Mutex<Mode>>) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        while current(&mode) == Mode::Freeze {
            thread::sleep(Duration::from_millis(5));
        }
        if to.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
}

/// Starts a server that keeps a dropped session for `park_for`, and returns its address.
fn start_server(park_for: Duration) -> SocketAddr {
    start_app(APP, Options { park_for, ..common::options() })
}

/// Starts a server running `source` with `options`, and returns its address.
fn start_app(source: &str, options: Options) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: source.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    addr
}

/// The client's settings for these tests: quick retries, and a long outage before `Offline` unless a test shortens it.
fn options(queue_limit: usize) -> ClientOptions {
    ClientOptions {
        heartbeat: Heartbeat { every: Duration::from_millis(100), silence: Duration::from_secs(2) },
        attempt_timeout: Duration::from_secs(2),
        backoff: Duration::from_millis(20),
        backoff_max: Duration::from_millis(100),
        offline_after: Duration::from_secs(60),
        queue_limit,
        ..ClientOptions::default()
    }
}

/// Polls the client until `done` holds. Fails after 60 s, with the state and the text on screen.
fn drive_until(client: &mut Client, what: &str, done: impl Fn(&Client) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done(client) {
        if let Err(e) = client.poll() {
            panic!("{what}: the client failed: {e}");
        }
        assert!(
            Instant::now() < deadline,
            "{what}: state {:?}, text on screen {:?}",
            client.state(),
            texts(client.mirror().display())
        );
        thread::sleep(Duration::from_millis(2));
    }
}

/// Polls the client for `span`.
fn drive_for(client: &mut Client, span: Duration) {
    let end = Instant::now() + span;
    while Instant::now() < end {
        client.poll().expect("the client keeps polling");
        thread::sleep(Duration::from_millis(2));
    }
}

fn on_screen(client: &Client, label: &str) -> bool {
    texts(client.mirror().display()).iter().any(|t| t.as_str() == label)
}

/// Presses and releases the left button on the button. The two events' results are returned in order.
fn click(client: &mut Client) -> (Delivery, Delivery) {
    let (x, y) = text_centre(client.mirror().display(), "Click").expect("the button is drawn");
    let down = client.send(Event::PointerDown { button: Button::Left, x, y }).expect("the press is handled");
    let up = client.send(Event::PointerUp { button: Button::Left, x, y }).expect("the release is handled");
    (down, up)
}

/// Records every state the client moves to, in order.
fn record_states(client: &mut Client) -> Arc<Mutex<Vec<ConnState>>> {
    let states = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&states);
    client.on_state(move |state| log.lock().unwrap_or_else(|e| e.into_inner()).push(state));
    states
}

fn a_cut_connection_resumes_and_a_queued_click_runs_once() {
    let proxy = Proxy::start(start_server(Duration::from_secs(30)));
    let mut client = Client::start(proxy.addr, 400, 300, 1.0, options(16));
    drive_until(&mut client, "the first frame", |c| c.state() == ConnState::Online && on_screen(c, "Count 0"));

    // The network goes: new connections are refused and the live one is cut.
    proxy.set(Mode::Refuse);
    proxy.cut();
    drive_until(&mut client, "the drop", |c| c.state() == ConnState::Reconnecting);

    // With a queue, a click made while the connection is down is kept, and it is not sent yet.
    let (down, up) = click(&mut client);
    assert_eq!((down, up), (Delivery::Queued(1), Delivery::Queued(2)));

    // The network is back: the session resumes and the queued events go out once.
    proxy.set(Mode::Forward);
    drive_until(&mut client, "the resume", |c| c.state() == ConnState::Online && on_screen(c, "Count 1"));
    drive_for(&mut client, Duration::from_millis(500));
    assert!(on_screen(&client, "Count 1"), "the click did not run: {:?}", texts(client.mirror().display()));
    assert!(!on_screen(&client, "Count 2"), "the queued click ran twice");
}

fn input_while_the_connection_is_down_is_discarded_by_default() {
    let proxy = Proxy::start(start_server(Duration::from_secs(30)));
    let mut client = Client::start(proxy.addr, 400, 300, 1.0, options(0));
    drive_until(&mut client, "the first frame", |c| c.state() == ConnState::Online && on_screen(c, "Count 0"));

    proxy.set(Mode::Refuse);
    proxy.cut();
    drive_until(&mut client, "the drop", |c| c.state() == ConnState::Reconnecting);

    let (down, up) = click(&mut client);
    assert_eq!((down, up), (Delivery::Discarded, Delivery::Discarded));

    proxy.set(Mode::Forward);
    drive_until(&mut client, "the resume", |c| c.state() == ConnState::Online);
    drive_for(&mut client, Duration::from_millis(500));
    assert!(on_screen(&client, "Count 0"), "discarded input ran: {:?}", texts(client.mirror().display()));
    assert!(!on_screen(&client, "Count 1"), "discarded input ran");
}

fn a_session_that_expired_while_the_client_was_away_is_replaced_and_the_client_says_so() {
    let proxy = Proxy::start(start_server(Duration::from_millis(300)));
    let mut client = Client::start(proxy.addr, 400, 300, 1.0, options(0));
    let states = record_states(&mut client);
    drive_until(&mut client, "the first frame", |c| c.state() == ConnState::Online && on_screen(c, "Count 0"));

    proxy.set(Mode::Refuse);
    proxy.cut();
    drive_until(&mut client, "the drop", |c| c.state() == ConnState::Reconnecting);
    // Away for longer than the server keeps a dropped session.
    drive_for(&mut client, Duration::from_millis(1000));

    proxy.set(Mode::Forward);
    drive_until(&mut client, "a new session", |c| c.state() == ConnState::Online && on_screen(c, "Count 0"));
    let seen = states.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(
        seen,
        vec![ConnState::Online, ConnState::Reconnecting, ConnState::Expired, ConnState::Online],
        "the states the client went through"
    );
}

fn a_silent_connection_is_noticed_by_the_client_which_reconnects_and_resumes() {
    let proxy = Proxy::start(start_server(Duration::from_secs(30)));
    let heartbeat = Heartbeat { every: Duration::from_millis(100), silence: Duration::from_millis(500) };
    let attempt_timeout = Duration::from_millis(300);
    let settings = ClientOptions { heartbeat, dead_after: Duration::from_secs(1), attempt_timeout, ..options(0) };
    let mut client = Client::start(proxy.addr, 400, 300, 1.0, settings);
    let states = record_states(&mut client);
    drive_until(&mut client, "the first frame", |c| c.state() == ConnState::Online && on_screen(c, "Count 0"));

    // The bytes stop in both directions. Nothing is closed, so only the heartbeat can tell.
    proxy.set(Mode::Freeze);
    drive_until(&mut client, "the silence", |c| c.state() == ConnState::Reconnecting);
    drive_for(&mut client, Duration::from_millis(1500));

    proxy.set(Mode::Forward);
    drive_until(&mut client, "the resume", |c| c.state() == ConnState::Online);
    let (down, _) = click(&mut client);
    assert!(matches!(down, Delivery::Sent(_)), "after the resume, input is sent: {down:?}");
    drive_until(&mut client, "the click", |c| on_screen(c, "Count 1"));

    let seen = states.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let through = vec![ConnState::Online, ConnState::Unanswered, ConnState::Reconnecting, ConnState::Online];
    assert_eq!(seen, through, "the states the client went through");
}

/// A box that counts its enters, with a plain element below it.
const HOVER_APP: &str = r#"
    function App() {
        const [enters, setEnters] = React.useState(0);
        return (
            <div>
                <span>Enters {enters}</span>
                <div onMouseEnter={() => setEnters((n) => n + 1)}>Box</div>
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn a_stream_client_gives_the_server_its_pointer_once_a_session_resumes() {
    let server = Options { park_for: Duration::from_secs(30), pointer: PointerMode::Stream, ..common::options() };
    let proxy = Proxy::start(start_app(HOVER_APP, server));
    let mut client = Client::start(proxy.addr, 400, 300, 1.0, options(16));
    drive_until(&mut client, "the first frame", |c| c.state() == ConnState::Online && on_screen(c, "Enters 0"));

    proxy.set(Mode::Refuse);
    proxy.cut();
    drive_until(&mut client, "the drop", |c| c.state() == ConnState::Reconnecting);

    // The pointer reaches the box while the client is away. The move is not kept, so the server has not heard it.
    let (x, y) = text_centre(client.mirror().display(), "Box").expect("the box is drawn");
    client.move_pointer(x, y).unwrap();

    // After the resume the pointer's position goes up once, and the server runs the enter the move made.
    proxy.set(Mode::Forward);
    drive_until(&mut client, "the resume", |c| c.state() == ConnState::Online && on_screen(c, "Enters 1"));
}

fn a_client_that_cannot_connect_says_offline_and_connects_when_the_server_is_back() {
    let proxy = Proxy::start(start_server(Duration::from_secs(30)));
    proxy.set(Mode::Refuse);
    let settings = ClientOptions { offline_after: Duration::from_millis(300), ..options(0) };
    let mut client = Client::start(proxy.addr, 400, 300, 1.0, settings);
    drive_until(&mut client, "offline", |c| c.state() == ConnState::Offline);

    proxy.set(Mode::Forward);
    drive_until(&mut client, "online", |c| c.state() == ConnState::Online && on_screen(c, "Count 0"));
}

in_both_isolations!(
    a_cut_connection_resumes_and_a_queued_click_runs_once,
    input_while_the_connection_is_down_is_discarded_by_default,
    a_session_that_expired_while_the_client_was_away_is_replaced_and_the_client_says_so,
    a_silent_connection_is_noticed_by_the_client_which_reconnects_and_resumes,
    a_stream_client_gives_the_server_its_pointer_once_a_session_resumes,
    a_client_that_cannot_connect_says_offline_and_connects_when_the_server_is_back,
);
