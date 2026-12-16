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
