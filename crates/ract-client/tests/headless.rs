//! The server and a headless client, in one process: the server listens on an ephemeral loopback port, the client has no
//! window, receives the first frame, clicks the button, and receives the text that the click changed.

use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::{text_centre, texts, Client};
use ract_remote::{Button, Event};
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

#[test]
fn a_click_through_the_server_changes_the_text_the_client_receives() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().unwrap();
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, Options::default());
    });

    let mut client = Client::connect(addr, 400, 300, 1.0).expect("connect to the server");
    client.wait_frame(Duration::from_secs(60)).expect("the first frame");
    assert!(texts(client.mirror().display()).contains(&"Count 0".to_string()), "first frame: {:?}", texts(client.mirror().display()));

    let (x, y) = text_centre(client.mirror().display(), "Click").expect("the button is drawn");
    client.send(Event::PointerDown { button: Button::Left, x, y }).unwrap();
    client.send(Event::PointerUp { button: Button::Left, x, y }).unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        // A frame that does not show the change yet is not the end: keep waiting for the one that does.
        let _ = client.wait_frame(Duration::from_secs(2));
        if texts(client.mirror().display()).contains(&"Count 1".to_string()) {
            break;
        }
        assert!(Instant::now() < deadline, "no frame showed Count 1: {:?}", texts(client.mirror().display()));
    }
}

/// A box that counts its enters and its leaves, with a plain element below it.
const POINTER_APP: &str = r#"
    function App() {
        const [enters, setEnters] = React.useState(0);
        const [leaves, setLeaves] = React.useState(0);
        return (
            <div>
                <span>Enters {enters} Leaves {leaves}</span>
                <div onMouseEnter={() => setEnters((n) => n + 1)} onMouseLeave={() => setLeaves((n) => n + 1)}>Box</div>
                <div>Plain</div>
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// A client connected to a server running `app`, with its first frame received.
fn connected(app: &str) -> Client {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().unwrap();
    let app = AppSpec { css: String::new(), source: app.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, Options::default());
    });
    let mut client = Client::connect(addr, 400, 300, 1.0).expect("connect to the server");
    client.wait_frame(Duration::from_secs(60)).expect("the first frame");
    client
}

/// Polls until the client's frame shows `text`. Fails after a minute.
fn wait_for(client: &mut Client, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !texts(client.mirror().display()).contains(&text.to_string()) {
        // A frame that does not show the text yet is not the end: keep waiting for the one that does.
        let _ = client.wait_frame(Duration::from_secs(2));
        assert!(Instant::now() < deadline, "no frame showed {text:?}: {:?}", texts(client.mirror().display()));
    }
}

/// Two points on the box's middle column: one above the box, which the page's top line is above, and one at the plain
/// element's centre, below the box. The straight line between them crosses the box.
fn across_the_box(client: &Client) -> ((f32, f32), (f32, f32)) {
    let display = client.mirror().display();
    let (x, _) = text_centre(display, "Box").expect("the box is drawn");
    let (_, y) = text_centre(display, "Plain").expect("the plain element is drawn");
    ((x, 0.5), (x, y))
}

#[test]
fn a_move_over_an_element_without_pointer_handlers_sends_no_pointer() {
    let mut client = connected(POINTER_APP);
    let (x, y) = text_centre(client.mirror().display(), "Plain").expect("the plain element is drawn");
    client.move_pointer(x, y).unwrap();
    client.move_pointer(x + 1.0, y).unwrap();
    assert_eq!(client.pointer_sent(), 0, "no element here takes the pointer, so the server is not told");
}

#[test]
fn a_move_over_an_element_with_an_enter_handler_sends_the_pointer_and_the_app_shows_the_enter() {
    let mut client = connected(POINTER_APP);
    let (x, y) = text_centre(client.mirror().display(), "Box").expect("the box is drawn");
    client.move_pointer(x, y).unwrap();
    assert_eq!(client.pointer_sent(), 1, "the box takes the pointer, so the move goes up");
    wait_for(&mut client, "Enters 1 Leaves 0");
}

#[test]
fn a_move_that_crosses_an_element_runs_its_enter_and_its_leave_in_one_message() {
    let mut client = connected(POINTER_APP);
    let (above, below) = across_the_box(&client);
    client.move_pointer(above.0, above.1).unwrap();
    assert_eq!(client.pointer_sent(), 0, "the page above the box takes no pointer");
    client.move_pointer(below.0, below.1).unwrap();
    assert_eq!(client.pointer_sent(), 1, "one message carries the crossing");
    wait_for(&mut client, "Enters 1 Leaves 1");
}

#[test]
fn a_burst_of_crossings_keeps_one_message_unanswered_and_loses_no_enter_or_leave() {
    let mut client = connected(POINTER_APP);
    let (above, below) = across_the_box(&client);
    client.move_pointer(above.0, above.1).unwrap();
    // Three crossings in a row. The first goes up; the others wait, and nothing more goes up until its ack comes back.
    client.move_pointer(below.0, below.1).unwrap();
    client.move_pointer(above.0, above.1).unwrap();
    client.move_pointer(below.0, below.1).unwrap();
    assert_eq!(client.pointer_sent(), 1, "one message is unanswered, the rest wait for it");
    wait_for(&mut client, "Enters 3 Leaves 3");
    assert_eq!(client.pointer_sent(), 2, "the waiting crossings went up together, in one message");
    // The server's pointer is already where this move puts it, so nothing goes up.
    client.move_pointer(below.0, below.1).unwrap();
    assert_eq!(client.pointer_sent(), 2);
}
