//! `wss://` from the client's session to the server's, and what ends a client for good.

#[path = "../../ract-net/tests/certs/mod.rs"]
mod certs;
#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use certs::{Authority, Identity};
use ract_client::{text_centre, texts, Client, ClientOptions, Endpoint, Fingerprint, Target, TlsConnector};
use ract_remote::{Button, Event};
use ract_server::{serve, AppSpec, Options, TlsFiles};

const APP: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        return <div><span>Count {count}</span><button onClick={() => setCount(count + 1)}>Click</button></div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// The files of a server's certificate, in a folder that is deleted at the end of the test.
struct Files {
    folder: PathBuf,
    tls: TlsFiles,
}

impl Files {
    fn new(test: &str, identity: &Identity) -> Self {
        let isolation = common::ISOLATION.get();
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("tls-{test}-{isolation:?}"));
        std::fs::create_dir_all(&folder).unwrap();
        let tls = TlsFiles { certificate: folder.join("cert.pem"), key: folder.join("key.pem") };
        let files = Self { folder, tls };
        files.write(identity);
        files
    }

    fn write(&self, identity: &Identity) {
        std::fs::write(&self.tls.certificate, &identity.certificate).unwrap();
        std::fs::write(&self.tls.key, &identity.key).unwrap();
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn start(options: Options) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().unwrap();
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || serve(listener, app, options).expect("the server starts"));
    addr
}

fn wss(addr: SocketAddr, tls: TlsConnector) -> Target {
    Target::new(format!("wss://{addr}").parse().unwrap(), Some(tls)).unwrap()
}

fn pinned(addr: SocketAddr, identity: &Identity) -> Target {
    let acceptor = ract_net::TlsAcceptor::from_pem(identity.certificate.as_bytes(), identity.key.as_bytes()).unwrap();
    // As a person gives it.
    let pin: Fingerprint = acceptor.fingerprint().to_string().parse().unwrap();
    wss(addr, TlsConnector::pinned(pin).unwrap())
}

fn connect(target: Target) -> Client {
    let mut client = Client::connect(target, 400, 300, 1.0).expect("a session");
    wait_for(&mut client, "Count 0");
    client
}

fn wait_for(client: &mut Client, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !texts(client.mirror().display()).iter().any(|shown| shown == text) {
        assert!(Instant::now() < deadline, "no {text:?}: {:?}", texts(client.mirror().display()));
        client.poll().expect("the connection");
        thread::sleep(Duration::from_millis(2));
    }
}

fn click(client: &mut Client) {
    let (x, y) = text_centre(client.mirror().display(), "Click").expect("the button is drawn");
    client.send(Event::PointerDown { button: Button::Left, x, y }).unwrap();
    client.send(Event::PointerUp { button: Button::Left, x, y }).unwrap();
}

/// What a client that is not to try again says, and it keeps saying it.
fn refused(target: Target) -> String {
    let mut client = Client::start(target, 400, 300, 1.0, ClientOptions::default());
    let deadline = Instant::now() + Duration::from_secs(60);
    let error = loop {
        match client.poll() {
            Err(e) => break e,
            Ok(_) => assert!(Instant::now() < deadline, "the client keeps trying"),
        }
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(client.poll().expect_err("a final error"), error);
    error
}

fn a_pinned_certificate_serves_a_session_and_another_is_refused_for_good() {
    let authority = Authority::new("ract test authority");
    let (identity, other) = (authority.issue("127.0.0.1"), authority.issue("127.0.0.1"));
    let files = Files::new("pin", &identity);
    let addr = start(Options { tls: Some(files.tls.clone()), ..common::options() });

    let mut client = connect(pinned(addr, &identity));
    click(&mut client);
    wait_for(&mut client, "Count 1");

    let error = refused(pinned(addr, &other));
    assert!(error.contains("certificate"), "{error}");
}

fn an_authority_given_to_the_client_is_trusted_and_an_unknown_one_is_not() {
    let authority = Authority::new("ract test authority");
    let files = Files::new("authority", &authority.issue("127.0.0.1"));
    let addr = start(Options { tls: Some(files.tls.clone()), ..common::options() });

    connect(wss(addr, TlsConnector::with_authorities_pem(authority.pem.as_bytes()).unwrap()));
    let error = refused(Target::new(format!("wss://{addr}").parse().unwrap(), None).unwrap());
    assert!(error.contains("certificate"), "{error}");
}

fn a_client_and_a_server_that_do_not_both_have_tls_say_so() {
    let identity = Authority::new("ract test authority").issue("127.0.0.1");
    let files = Files::new("mixed", &identity);
    let secure = start(Options { tls: Some(files.tls.clone()), ..common::options() });
    let plain = start(common::options());

    let error = refused(secure.into());
    assert!(error.contains("wss://"), "{error}");
    let error = refused(pinned(plain, &identity));
    assert!(error.contains("ws://"), "{error}");
}

fn a_new_certificate_is_taken_up_and_open_connections_keep_going() {
    let authority = Authority::new("ract test authority");
    let (first, second) = (authority.issue("127.0.0.1"), authority.issue("127.0.0.1"));
    let files = Files::new("reload", &first);
    let addr = start(Options { tls: Some(files.tls.clone()), reload_every: Duration::ZERO, ..common::options() });
    let mut open = connect(pinned(addr, &first));

    // Half a change cannot be used: the certificate in place stays.
    std::fs::write(&files.tls.certificate, &second.certificate).unwrap();
    drop(connect_while(&mut open, pinned(addr, &first)));
    files.write(&second);
    drop(connect_while(&mut open, pinned(addr, &second)));
    let error = refused(pinned(addr, &first));
    assert!(error.contains("certificate"), "{error}");

    click(&mut open);
    wait_for(&mut open, "Count 1");
}

/// A new session, with `open` read all the while, as a live client is.
fn connect_while(open: &mut Client, target: Target) -> Client {
    let mut client = Client::start(target, 400, 300, 1.0, ClientOptions::default());
    let deadline = Instant::now() + Duration::from_secs(60);
    while !texts(client.mirror().display()).iter().any(|shown| shown == "Count 0") {
        assert!(Instant::now() < deadline, "no session");
        client.poll().expect("the new connection");
        open.poll().expect("the open connection");
        thread::sleep(Duration::from_millis(2));
    }
    client
}

in_both_isolations!(
    a_pinned_certificate_serves_a_session_and_another_is_refused_for_good,
    an_authority_given_to_the_client_is_trusted_and_an_unknown_one_is_not,
    a_client_and_a_server_that_do_not_both_have_tls_say_so,
    a_new_certificate_is_taken_up_and_open_connections_keep_going,
);

#[test]
fn whom_to_trust_means_nothing_without_tls() {
    let authority = Authority::new("ract test authority");
    let tls = TlsConnector::with_authorities_pem(authority.pem.as_bytes()).unwrap();
    let endpoint: Endpoint = "ws://127.0.0.1:9000".parse().unwrap();
    assert!(Target::new(endpoint, Some(tls)).unwrap_err().contains("wss://"));
}
