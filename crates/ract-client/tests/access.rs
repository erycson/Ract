//! Who may have a session, and of whom: TLS and credentials between a real client and a real server, and what ends a client for
//! good.

#[path = "../../ract-net/tests/certs/mod.rs"]
mod certs;
#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use certs::{Authority, Identity};
use ract_client::{text_centre, texts, Client, ClientOptions, Credential, Endpoint, Fingerprint, Target, TlsConnector};
use ract_remote::{Button, Event};
use ract_server::{serve, AppSpec, Auth, Options, TlsFiles};

const APP: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        return <div><span>Count {count}</span><button onClick={() => setCount(count + 1)}>Click</button></div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// A folder that is deleted at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Self {
        let isolation = common::ISOLATION.get();
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("access-{test}-{isolation:?}"));
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The files of a server's certificate.
struct Files {
    _folder: Folder,
    tls: TlsFiles,
}

impl Files {
    fn new(test: &str, identity: &Identity) -> Self {
        let folder = Folder::new(test);
        let tls = TlsFiles { certificate: folder.0.join("cert.pem"), key: folder.0.join("key.pem") };
        let files = Self { _folder: folder, tls };
        files.write(identity);
        files
    }

    fn write(&self, identity: &Identity) {
        std::fs::write(&self.tls.certificate, &identity.certificate).unwrap();
        std::fs::write(&self.tls.key, &identity.key).unwrap();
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

fn with(target: Target, credential: &str) -> Target {
    target.with_credential(Credential::new(credential).unwrap(), false).unwrap()
}

fn a_credential_of_the_file_opens_a_session_and_any_other_client_is_refused_for_good() {
    let identity = Authority::new("ract test authority").issue("127.0.0.1");
    let files = Files::new("tokens", &identity);
    let tokens = files._folder.0.join("tokens");
    std::fs::write(&tokens, "ana:first-secret\nbia:second-secret\n").unwrap();
    let addr = start(Options { tls: Some(files.tls.clone()), auth: Auth::Tokens(tokens), ..common::options() });

    connect(with(pinned(addr, &identity), "second-secret"));
    let error = refused(pinned(addr, &identity));
    assert!(error.contains("401") && error.contains("--auth-file"), "{error}");
    let error = refused(with(pinned(addr, &identity), "third-secret"));
    assert!(error.contains("401") && !error.contains("third-secret"), "{error}");
}

fn the_file_of_credentials_is_read_again_and_a_bad_one_is_not_taken() {
    let folder = Folder::new("tokens-again");
    let tokens = folder.0.join("tokens");
    std::fs::write(&tokens, "ana:first-secret").unwrap();
    let options = Options { auth: Auth::Tokens(tokens.clone()), reload_every: Duration::ZERO, ..common::options() };
    let addr = start(options);
    let mut open = connect(with(addr.into(), "first-secret"));

    std::fs::write(&tokens, "not a credential").unwrap();
    drop(connect_while(&mut open, with(addr.into(), "first-secret")));
    std::fs::write(&tokens, "ana:a-newer-secret").unwrap();
    drop(connect_while(&mut open, with(addr.into(), "a-newer-secret")));
    assert!(refused(with(addr.into(), "first-secret")).contains("401"));

    // The session that the old one opened goes on.
    click(&mut open);
    wait_for(&mut open, "Count 1");
}

/// A login service. It says what `answer` makes of a credential: the status and the body, after a time. The requests it got
/// are kept, each a list of its lines.
struct Service {
    url: String,
    requests: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Service {
    fn start(answer: fn(&str) -> (&'static str, &'static str, Duration)) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/login", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let got = Arc::clone(&requests);
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let got = Arc::clone(&got);
                thread::spawn(move || {
                    let head = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                    let lines: Vec<String> = head.take_while(|line| !line.is_empty()).collect();
                    let given = lines.iter().find_map(|line| line.split_once(": Bearer ")).map(|(_, given)| given.to_string());
                    got.lock().unwrap().push(lines);
                    let (status, body, wait) = answer(&given.unwrap_or_default());
                    thread::sleep(wait);
                    let length = body.len();
                    let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}");
                });
            }
        });
        Self { url, requests }
    }

    fn requests(&self) -> Vec<Vec<String>> {
        self.requests.lock().unwrap().clone()
    }
}

/// The user of `good` is ana. The others are refused, each in its own way.
fn login(credential: &str) -> (&'static str, &'static str, Duration) {
    const ANA: &str = r#"{"id": 7, "user": "ana"}"#;
    let (status, body) = match credential {
        "good" | "slow" => ("200 OK", ANA),
        "unknown" => ("401 Unauthorized", ANA),
        "broken" => ("500 Internal Server Error", ANA),
        "moved" => ("302 Found\r\nLocation: /other", ANA),
        "created" => ("201 Created", ANA),
        "no-json" => ("200 OK", "ana"),
        "no-user" => ("200 OK", r#"{"name": "ana"}"#),
        "no-name" => ("200 OK", r#"{"user": ""}"#),
        _ => ("404 Not Found", ""),
    };
    (status, body, Duration::from_secs(if credential == "slow" { 20 } else { 0 }))
}

fn a_login_service_says_who_may_have_a_session() {
    let service = Service::start(login);
    let addr = start(Options { auth: Auth::Url(service.url.clone()), ..common::options() });

    connect(with(addr.into(), "good"));
    let requests = service.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0][0], "POST /login HTTP/1.1", "the credential is in the header only");
    assert_eq!(requests[0].iter().filter(|line| line.contains("good")).count(), 1);
    // The answer is kept for the client's next connection.
    connect(with(addr.into(), "good"));
    assert_eq!(service.requests().len(), 1, "the service was asked again");

    for credential in ["unknown", "broken", "moved", "created", "no-json", "no-user", "no-name"] {
        let error = refused(with(addr.into(), credential));
        assert!(error.contains("401"), "{credential}: {error}");
    }
    assert_eq!(service.requests().len(), 8, "a redirect was followed, or a refusal kept");
    refused(with(addr.into(), "unknown"));
    assert_eq!(service.requests().len(), 9, "a refusal was kept");
    refused(addr.into());
    assert_eq!(service.requests().len(), 9, "the service was asked about no credential");
}

fn a_login_service_that_is_slow_or_gone_refuses_the_client_and_holds_up_no_other() {
    let service = Service::start(login);
    let addr = start(Options { auth: Auth::Url(service.url.clone()), ..common::options() });
    let asked = Instant::now();
    let mut slow = Client::start(with(addr.into(), "slow"), 400, 300, 1.0, ClientOptions::default());
    while service.requests().is_empty() {
        slow.poll().expect("the client waits");
        assert!(asked.elapsed() < Duration::from_secs(5), "the service was not asked");
        thread::sleep(Duration::from_millis(2));
    }
    let other = thread::spawn(move || drop(connect(with(addr.into(), "good"))));
    let mut served = None;
    while slow.poll().is_ok() {
        if other.is_finished() {
            served.get_or_insert(asked.elapsed());
        }
        assert!(asked.elapsed() < Duration::from_secs(15), "the service has had more than its time");
        thread::sleep(Duration::from_millis(2));
    }
    assert!(asked.elapsed() >= Duration::from_secs(4), "the service had no time to answer");
    other.join().expect("the other client");
    assert!(served.is_some(), "the other client waited for the slow one");

    let gone = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let addr = start(Options { auth: Auth::Url(format!("http://{gone}/")), ..common::options() });
    assert!(refused(with(addr.into(), "good")).contains("401"));
}

in_both_isolations!(
    a_login_service_says_who_may_have_a_session,
    a_login_service_that_is_slow_or_gone_refuses_the_client_and_holds_up_no_other,
    a_credential_of_the_file_opens_a_session_and_any_other_client_is_refused_for_good,
    the_file_of_credentials_is_read_again_and_a_bad_one_is_not_taken,
    a_pinned_certificate_serves_a_session_and_another_is_refused_for_good,
    an_authority_given_to_the_client_is_trusted_and_an_unknown_one_is_not,
    a_client_and_a_server_that_do_not_both_have_tls_say_so,
    a_new_certificate_is_taken_up_and_open_connections_keep_going,
);

#[test]
fn credentials_over_the_network_need_tls_or_a_word_that_it_is_elsewhere() {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    let options = Options { auth: Auth::Tokens("no such file".into()), ..Options::default() };
    let addr = listener.local_addr().unwrap();
    assert!(Options { auth_over_plain: true, ..options.clone() }.check_address(addr).is_ok());
    assert!(options.check_address(([127, 0, 0, 1], 1).into()).is_ok());
    let error = serve(listener, app, options).unwrap_err().to_string();
    assert!(error.contains("--tls-cert") && error.contains("--auth-over-plain"), "{error}");
}

#[test]
fn whom_to_trust_means_nothing_without_tls() {
    let authority = Authority::new("ract test authority");
    let tls = TlsConnector::with_authorities_pem(authority.pem.as_bytes()).unwrap();
    let endpoint: Endpoint = "ws://127.0.0.1:9000".parse().unwrap();
    assert!(Target::new(endpoint, Some(tls)).unwrap_err().contains("wss://"));
}
