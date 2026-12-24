//! An app that takes longer to start than the client's patience with a silent server.

#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::net::TcpListener;
use std::thread;

use ract_client::{texts, Client, ConnState};
use ract_server::{serve, AppSpec};

const APP: &str = r#"
    const started = Date.now();
    while (Date.now() - started < 6500) {}
    function App() {
        return <span>Ready</span>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

fn an_app_slow_to_start_still_connects() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    let options = common::options();
    thread::spawn(move || {
        let _ = serve(listener, app, options);
    });
    let mut client = Client::connect(addr, 400, 300, 1.0).expect("a connection");
    client.wait_frame(std::time::Duration::from_secs(30)).expect("the first frame");
    assert_eq!(client.state(), ConnState::Online);
    assert!(texts(client.mirror().display()).contains(&"Ready".to_string()));
}

in_both_isolations!(
    an_app_slow_to_start_still_connects,
);
