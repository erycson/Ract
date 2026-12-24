//! The server and a headless client, in one process: the server listens on an ephemeral loopback port, the client has no
//! window, receives the first frame, clicks the button, and receives the text that the click changed.

#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::{text_centre, texts, Client};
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

fn a_click_through_the_server_changes_the_text_the_client_receives() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().unwrap();
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    let options = common::options();
    thread::spawn(move || {
        let _ = serve(listener, app, options);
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
    connected_with(app, common::options())
}

/// A client connected to a server running `app` with `options`, with its first frame received.
fn connected_with(app: &str, options: Options) -> Client {
    connected_in("", app, options)
}

/// A client connected to a server running `app`, styled by `css`, with `options`, with its first frame received.
fn connected_in(css: &str, app: &str, options: Options) -> Client {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().unwrap();
    let app = AppSpec { css: css.to_string(), source: app.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, options);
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

fn a_move_over_an_element_without_pointer_handlers_sends_no_pointer() {
    let mut client = connected(POINTER_APP);
    let (x, y) = text_centre(client.mirror().display(), "Plain").expect("the plain element is drawn");
    client.move_pointer(x, y).unwrap();
    client.move_pointer(x + 1.0, y).unwrap();
    assert_eq!(client.pointer_sent(), 0, "no element here takes the pointer, so the server is not told");
}

fn a_move_over_an_element_with_an_enter_handler_sends_the_pointer_and_the_app_shows_the_enter() {
    let mut client = connected(POINTER_APP);
    let (x, y) = text_centre(client.mirror().display(), "Box").expect("the box is drawn");
    client.move_pointer(x, y).unwrap();
    assert_eq!(client.pointer_sent(), 1, "the box takes the pointer, so the move goes up");
    wait_for(&mut client, "Enters 1 Leaves 0");
}

fn a_move_that_crosses_an_element_runs_its_enter_and_its_leave_in_one_message() {
    let mut client = connected(POINTER_APP);
    let (above, below) = across_the_box(&client);
    client.move_pointer(above.0, above.1).unwrap();
    assert_eq!(client.pointer_sent(), 0, "the page above the box takes no pointer");
    client.move_pointer(below.0, below.1).unwrap();
    assert_eq!(client.pointer_sent(), 1, "one message carries the crossing");
    wait_for(&mut client, "Enters 1 Leaves 1");
}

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

fn streamed(app: &str) -> Client {
    connected_with(app, Options { pointer: PointerMode::Stream, ..common::options() })
}

fn a_stream_client_sends_every_move_whatever_the_element_under_the_pointer() {
    let mut client = streamed(POINTER_APP);
    assert_eq!(client.pointer_mode(), PointerMode::Stream, "the welcome says the server streams its input");
    let (x, y) = text_centre(client.mirror().display(), "Plain").expect("the plain element is drawn");
    for step in 0..20 {
        client.move_pointer(x + step as f32, y).unwrap();
    }
    assert_eq!(client.pointer_sent(), 20, "stream mode sends each movement, though no element here takes the pointer");
}

/// A select of two options, with its choice shown above it. Its `onChange` is an ordinary handler.
const SELECT_APP: &str = r#"
    function App() {
        const [choice, setChoice] = React.useState("a");
        return (
            <div>
                <span>Choice {choice}</span>
                <select value={choice} onChange={(e) => setChoice(e.target.value)}>
                    <option value="a">Apple</option>
                    <option value="b">Banana</option>
                </select>
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn an_events_client_opens_a_select_itself_and_sends_nothing() {
    let mut client = connected(SELECT_APP);
    assert_eq!(client.pointer_mode(), PointerMode::Events, "the default server is told to resolve the states in the client");
    let (x, y) = text_centre(client.mirror().display(), "Apple  v").expect("the select is drawn");
    assert_eq!(client.input(Event::PointerDown { button: Button::Left, x, y }).unwrap(), None, "the press opens the popup");
    assert_eq!(client.input(Event::PointerUp { button: Button::Left, x, y }).unwrap(), None, "the release is the popup's");
    assert!(client.mirror().popup_open(), "the select is open in the client");
    assert_eq!(client.pointer_sent(), 0);
}

fn a_stream_client_sends_a_select_click_and_the_server_opens_and_runs_its_popup() {
    let mut client = streamed(SELECT_APP);
    let (x, y) = text_centre(client.mirror().display(), "Apple  v").expect("the select is drawn");
    assert!(matches!(client.input(Event::PointerDown { button: Button::Left, x, y }), Ok(Some(_))), "the press goes up");
    assert!(matches!(client.input(Event::PointerUp { button: Button::Left, x, y }), Ok(Some(_))), "the release goes up");
    // The server opened the popup on the press, and its options come down in the frame that follows.
    wait_for(&mut client, "Banana");
    assert!(!client.mirror().popup_open(), "no popup is opened in the client");

    // A press and a release on Banana's row go up, and the server chooses it and runs onChange.
    let (x, y) = text_centre(client.mirror().display(), "Banana").expect("the server's popup lists Banana");
    assert!(matches!(client.input(Event::PointerDown { button: Button::Left, x, y }), Ok(Some(_))), "the press goes up");
    assert!(matches!(client.input(Event::PointerUp { button: Button::Left, x, y }), Ok(Some(_))), "the release goes up");
    wait_for(&mut client, "Choice b");
}

fn a_stream_client_leaves_the_state_to_the_server_and_shows_the_enter_and_the_leave() {
    let mut client = streamed(POINTER_APP);
    let (x, y) = text_centre(client.mirror().display(), "Box").expect("the box is drawn");
    let (_, below) = across_the_box(&client);
    client.move_pointer(x, y).unwrap();
    wait_for(&mut client, "Enters 1 Leaves 0");
    client.move_pointer(below.0, below.1).unwrap();
    wait_for(&mut client, "Enters 1 Leaves 1");
    assert_eq!(client.pointer_sent(), 2, "each move went up on its own");
}

/// A list of twelve rows, 100 px tall, with a button under it: the button is what a press lands on after the list moves.
const LIST_CSS: &str = r#"
    .list { width: 160px; height: 100px; overflow: scroll; background-color: #ffffff; }
    .row { height: 30px; background-color: #eeeeee; }
    .go { width: 80px; height: 30px; background-color: #cccccc; }
"#;
const LIST_APP: &str = r#"
    function App() {
        const [clicks, setClicks] = React.useState(0);
        const rows = [];
        for (let i = 0; i < 12; i++) rows.push(<div className="row" key={i}>{`Row ${i}`}</div>);
        return (
            <div>
                <div className="list">{rows}</div>
                <button className="go" onClick={() => setClicks(clicks + 1)}>Go</button>
                <span>Clicks {clicks}</span>
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;
/// The same list, with a hover handler in its rows: the server paints the hover, so it must keep the list.
const LIST_LISTENER_APP: &str = r#"
    function App() {
        const rows = [];
        for (let i = 0; i < 12; i++) {
            rows.push(<div className="row" key={i} onMouseEnter={() => {}}>{`Row ${i}`}</div>);
        }
        return <div className="list">{rows}</div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;
/// The same list, whose rows take a click and say which row was picked.
const LIST_PICK_APP: &str = r#"
    function App() {
        const [picked, setPicked] = React.useState(-1);
        const rows = [];
        for (let i = 0; i < 12; i++) {
            rows.push(<div className="row" key={i} onClick={() => setPicked(i)}>{`Row ${i}`}</div>);
        }
        return (
            <div>
                <div className="list">{rows}</div>
                <span>{`Picked ${picked}`}</span>
            </div>
        );
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn a_wheel_turn_over_a_list_with_no_listeners_is_taken_by_the_client_with_no_message() {
    let mut client = connected_in(LIST_CSS, LIST_APP, common::options());
    wait_for(&mut client, "Row 0");
    let (x, y) = text_centre(client.mirror().display(), "Row 0").expect("row 0 is drawn");
    assert_eq!(client.input(Event::Wheel { x, y, dx: 0.0, dy: -40.0 }).unwrap(), None, "the client moves the list itself");
    assert_eq!(client.pointer_sent(), 0, "no pointer message either");

    let (_, moved) = text_centre(client.mirror().display(), "Row 0").expect("row 0 is still drawn");
    assert!((moved - (y - 40.0)).abs() < 1e-3, "the list's content moved up by the turn: {y} -> {moved}");
    assert_eq!(client.mirror().local_scroll("list"), Some(40.0));
    assert_eq!(client.mirror().server_scroll("list"), Some(0.0), "the server has not been told the offset yet");
}

fn a_click_on_a_row_after_a_local_turn_runs_the_handler_of_the_row_under_the_pointer() {
    let mut client = connected_in(LIST_CSS, LIST_PICK_APP, common::options());
    wait_for(&mut client, "Row 0");
    let (x, y) = text_centre(client.mirror().display(), "Row 0").expect("row 0 is drawn");
    assert_eq!(client.input(Event::Wheel { x, y, dx: 0.0, dy: -40.0 }).unwrap(), None, "the client moves the list itself");

    // Row 4 is where the client shows it after the turn. The press goes up after the offset, and the server tests it against
    // the list at that offset, so the row the client shows is the one whose handler runs.
    let (rx, ry) = text_centre(client.mirror().display(), "Row 4").expect("row 4 is drawn after the turn");
    assert!(matches!(client.input(Event::PointerDown { button: Button::Left, x: rx, y: ry }), Ok(Some(_))));
    assert!(matches!(client.input(Event::PointerUp { button: Button::Left, x: rx, y: ry }), Ok(Some(_))));
    wait_for(&mut client, "Picked 4");
    assert_eq!(client.mirror().server_scroll("list"), Some(40.0), "the server painted the list at the offset the client showed");
}

fn a_wheel_turn_over_a_list_with_a_listener_goes_to_the_server_and_the_server_moves_it() {
    let mut client = connected_in(LIST_CSS, LIST_LISTENER_APP, common::options());
    wait_for(&mut client, "Row 0");
    let (x, y) = text_centre(client.mirror().display(), "Row 0").expect("row 0 is drawn");
    assert!(matches!(client.input(Event::Wheel { x, y, dx: 0.0, dy: -40.0 }), Ok(Some(_))), "the server takes the turn");

    // The server moves the list, and its frame draws the content where it is.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let _ = client.wait_frame(Duration::from_secs(2));
        if text_centre(client.mirror().display(), "Row 0").is_some_and(|(_, now)| (now - (y - 40.0)).abs() < 1e-3) {
            break;
        }
        assert!(Instant::now() < deadline, "the server's frame never moved the list");
    }
}

fn a_press_after_a_local_turn_hears_the_offset_first_and_the_button_under_the_list_still_runs() {
    let mut client = connected_in(LIST_CSS, LIST_APP, common::options());
    wait_for(&mut client, "Row 0");
    let (x, y) = text_centre(client.mirror().display(), "Row 0").expect("row 0 is drawn");
    assert_eq!(client.input(Event::Wheel { x, y, dx: 0.0, dy: -40.0 }).unwrap(), None);

    // The button is below the list, where the list's moved content does not reach. The press and the release go up, and
    // the offset goes up before the press.
    let (gx, gy) = text_centre(client.mirror().display(), "Go").expect("the button is drawn");
    assert!(matches!(client.input(Event::PointerDown { button: Button::Left, x: gx, y: gy }), Ok(Some(_))));
    assert!(matches!(client.input(Event::PointerUp { button: Button::Left, x: gx, y: gy }), Ok(Some(_))));
    wait_for(&mut client, "Clicks 1");
    assert_eq!(client.mirror().server_scroll("list"), Some(40.0), "the server painted the list at the offset the client showed");
}

in_both_isolations!(
    a_click_through_the_server_changes_the_text_the_client_receives,
    a_move_over_an_element_without_pointer_handlers_sends_no_pointer,
    a_move_over_an_element_with_an_enter_handler_sends_the_pointer_and_the_app_shows_the_enter,
    a_move_that_crosses_an_element_runs_its_enter_and_its_leave_in_one_message,
    a_burst_of_crossings_keeps_one_message_unanswered_and_loses_no_enter_or_leave,
    a_stream_client_sends_every_move_whatever_the_element_under_the_pointer,
    an_events_client_opens_a_select_itself_and_sends_nothing,
    a_stream_client_sends_a_select_click_and_the_server_opens_and_runs_its_popup,
    a_stream_client_leaves_the_state_to_the_server_and_shows_the_enter_and_the_leave,
    a_wheel_turn_over_a_list_with_no_listeners_is_taken_by_the_client_with_no_message,
    a_click_on_a_row_after_a_local_turn_runs_the_handler_of_the_row_under_the_pointer,
    a_wheel_turn_over_a_list_with_a_listener_goes_to_the_server_and_the_server_moves_it,
    a_press_after_a_local_turn_hears_the_offset_first_and_the_button_under_the_list_still_runs,
);
