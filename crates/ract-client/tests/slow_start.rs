//! An app that takes longer to start than the client's patience with a silent server.

use std::net::TcpListener;
use std::thread;

use ract_client::{texts, Client, ConnState};
use ract_server::{serve, AppSpec, Options};

const APP: &str = r#"
    const started = Date.now();
    while (Date.now() - started < 6500) {}
    function App() {
        return <span>Ready</span>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

#[test]
fn an_app_slow_to_start_still_connects() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || {
        let _ = serve(listener, app, Options::default());
    });
    let mut client = Client::connect(addr, 400, 300, 1.0).expect("a connection");
    client.wait_frame(std::time::Duration::from_secs(30)).expect("the first frame");
    assert_eq!(client.state(), ConnState::Online);
    assert!(texts(client.mirror().display()).contains(&"Ready".to_string()));
}
