//! Who may have a session, and of whom: TLS and credentials between a real client and a real server, and what ends a client for
//! good.

#[path = "../../ract-net/tests/certs/mod.rs"]
mod certs;
#[path = "../../ract-server/tests/common/mod.rs"]
mod common;

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use certs::{Authority, Identity};
use ract_client::{text_centre, texts, Client, ClientOptions, ConnState, Credential, Endpoint, Fingerprint, Target, TlsConnector};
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

/// Room over a limit for a test whose clock starts before the server accepts: with `Isolation::Process` the server first
/// starts a session's process in its sandbox, which takes seconds on a loaded machine, and only then do its limits run.
const START_SLACK: Duration = Duration::from_secs(20);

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
    drop(connect(with(addr.into(), "a-newer-secret")));
    assert!(refused(with(addr.into(), "first-secret")).contains("401"));

    // The bad file ended nothing, and the new secret ends the session that the old one opened.
    assert!(ended(&mut open).contains("your access was withdrawn"));
}

/// Why a session that is open ends for good.
fn ended(client: &mut Client) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    let error = loop {
        match client.poll() {
            Err(e) => break e,
            Ok(_) => assert!(Instant::now() < deadline, "the session goes on"),
        }
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(client.poll().expect_err("a final error"), error);
    error
}

/// Polls `client` for `span`, in which its session must not end.
fn stays(client: &mut Client, span: Duration) {
    let end = Instant::now() + span;
    while Instant::now() < end {
        client.poll().expect("the session goes on");
        thread::sleep(Duration::from_millis(2));
    }
}

/// Nobody connects after the file has changed: the sessions themselves have it read.
fn a_user_taken_out_of_the_file_loses_the_open_session_and_the_others_keep_theirs() {
    let folder = Folder::new("tokens-withdrawn");
    let tokens = folder.0.join("tokens");
    std::fs::write(&tokens, "ana:first-secret\nbia:second-secret\n").unwrap();
    let options = Options { auth: Auth::Tokens(tokens.clone()), reload_every: Duration::from_secs(1), ..common::options() };
    let addr = start(options);
    let mut ana = connect(with(addr.into(), "first-secret"));
    let mut bia = connect_while(&mut ana, with(addr.into(), "second-secret"));

    std::fs::write(&tokens, "bia:second-secret\n").unwrap();
    let began = Instant::now();
    assert!(ended(&mut ana).contains("your access was withdrawn"));
    assert!(began.elapsed() < Duration::from_secs(10), "after {:?}", began.elapsed());
    stays(&mut bia, Duration::from_secs(2));
    click(&mut bia);
    wait_for(&mut bia, "Count 1");
    assert!(refused(with(addr.into(), "first-secret")).contains("401"));
}

/// A login service. It says what `answer` makes of a credential: the status and the body, after a time. The requests it got
/// are kept, each a list of its lines.
struct Service {
    url: String,
    requests: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Service {
    fn start(answer: impl Fn(&str) -> (&'static str, &'static str, Duration) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/login", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let got = Arc::clone(&requests);
        let answer = Arc::new(answer);
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let (got, answer) = (Arc::clone(&got), Arc::clone(&answer));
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

/// Polls a client that is to try again until it says that its credential could not be checked.
fn wait_unchecked(client: &mut Client) {
    wait_state(client, ConnState::Unchecked);
}

/// Polls a client that is to go on until it is in `state`.
fn wait_state(client: &mut Client, state: ConnState) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while client.state() != state {
        client.poll().expect("the client goes on");
        assert!(Instant::now() < deadline, "the client is {:?}", client.state());
        thread::sleep(Duration::from_millis(2));
    }
}

/// The user of `good` is ana. The others get no session, each in its own way.
fn login(credential: &str) -> (&'static str, &'static str, Duration) {
    const ANA: &str = r#"{"id": 7, "user": "ana"}"#;
    let (status, body) = match credential {
        "good" | "slow" => ("200 OK", ANA),
        "unknown" => ("401 Unauthorized", ANA),
        "forbidden" => ("403 Forbidden", ANA),
        "timeout" => ("408 Request Timeout", ANA),
        "too-many" => ("429 Too Many Requests", ANA),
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

    for credential in ["unknown", "forbidden"] {
        let error = refused(with(addr.into(), credential));
        assert!(error.contains("401"), "{credential}: {error}");
    }
    assert_eq!(service.requests().len(), 3);
    refused(with(addr.into(), "unknown"));
    assert_eq!(service.requests().len(), 4, "a refusal was kept");
    refused(addr.into());
    assert_eq!(service.requests().len(), 4, "the service was asked about no credential");

    // What is neither a yes nor a no is a service that does not work.
    let once = ClientOptions { backoff: Duration::from_secs(60), backoff_max: Duration::from_secs(60), ..Default::default() };
    let failing = ["broken", "moved", "created", "no-json", "no-user", "no-name", "absent", "timeout", "too-many"];
    for (n, credential) in failing.into_iter().enumerate() {
        wait_unchecked(&mut Client::start(with(addr.into(), credential), 400, 300, 1.0, once));
        assert_eq!(service.requests().len(), 5 + n, "{credential}: a redirect was followed");
    }
}

fn a_login_service_that_is_slow_or_gone_keeps_the_client_waiting_and_holds_up_no_other() {
    let service = Service::start(login);
    let addr = start(Options { auth: Auth::Url(service.url.clone()), ..common::options() });
    let asked = Instant::now();
    let mut slow = Client::start(with(addr.into(), "slow"), 400, 300, 1.0, ClientOptions::default());
    while service.requests().is_empty() {
        slow.poll().expect("the client waits");
        // The server's start is in this time too (see `START_SLACK`).
        assert!(asked.elapsed() < Duration::from_secs(15), "the service was not asked");
        thread::sleep(Duration::from_millis(2));
    }
    let other = thread::spawn(move || drop(connect(with(addr.into(), "good"))));
    let mut served = None;
    while slow.state() != ConnState::Unchecked {
        slow.poll().expect("the client goes on");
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
    wait_unchecked(&mut Client::start(with(addr.into(), "good"), 400, 300, 1.0, ClientOptions::default()));
}

fn a_client_gets_its_session_once_the_login_service_is_back_and_an_outage_is_no_wrong_credential() {
    let works = Arc::new(AtomicBool::new(false));
    let now = Arc::clone(&works);
    let service = Service::start(move |credential| login(if now.load(Ordering::SeqCst) { credential } else { "too-many" }));
    let addr = start(Options { auth: Auth::Url(service.url.clone()), auth_failures_per_ip: 1, ..common::options() });
    let quick = ClientOptions { backoff: Duration::from_millis(20), backoff_max: Duration::from_millis(20), ..Default::default() };
    let mut client = Client::start(with(addr.into(), "good"), 400, 300, 1.0, quick);
    // More failures than the address may have refusals.
    while service.requests().len() < 5 {
        client.poll().expect("the client goes on");
        thread::sleep(Duration::from_millis(2));
    }
    wait_unchecked(&mut client);
    works.store(true, Ordering::SeqCst);
    wait_for(&mut client, "Count 0");
}

fn a_login_service_is_asked_again_and_ends_the_session_of_a_credential_it_no_longer_takes() {
    let now = Arc::new(Mutex::new("good"));
    let answer = Arc::clone(&now);
    let service = Service::start(move |_| login(*answer.lock().unwrap()));
    let auth_recheck = Duration::from_secs(1);
    let addr = start(Options { auth: Auth::Url(service.url.clone()), auth_recheck, ..common::options() });
    let mut client = connect(with(addr.into(), "the-credential"));
    let asked_past = |client: &mut Client, count: usize| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while service.requests().len() <= count {
            assert!(Instant::now() < deadline, "the service was not asked again");
            stays(client, Duration::from_millis(20));
        }
    };
    // It still takes it, and then does not work for a while, which ends nothing.
    asked_past(&mut client, 1);
    *now.lock().unwrap() = "broken";
    asked_past(&mut client, service.requests().len() + 2);
    click(&mut client);
    wait_for(&mut client, "Count 1");

    // The yes of less than 60 s ago is not used, here or for a new connection.
    *now.lock().unwrap() = "forbidden";
    assert!(ended(&mut client).contains("your access was withdrawn"));
    assert!(refused(with(addr.into(), "the-credential")).contains("401"));
    let asked = service.requests().len();
    thread::sleep(auth_recheck * 3);
    assert_eq!(service.requests().len(), asked, "a credential with no session is still asked about");
}

fn a_login_service_is_not_asked_again_when_that_is_off() {
    let service = Service::start(login);
    let options = Options { auth: Auth::Url(service.url.clone()), auth_recheck: Duration::ZERO, ..common::options() };
    let mut client = connect(with(start(options).into(), "good"));
    stays(&mut client, Duration::from_secs(2));
    assert_eq!(service.requests().len(), 1);
}

/// Waits until the server closes `stream`, to which it sends nothing.
fn wait_closed(mut stream: TcpStream) {
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    match stream.read(&mut [0; 1]) {
        Ok(0) => {}
        Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
        other => panic!("the server did not close the connection: {other:?}"),
    }
}

fn an_address_with_too_many_wrong_credentials_is_shut_out_for_a_while() {
    let folder = Folder::new("tokens-guessed");
    let tokens = folder.0.join("tokens");
    std::fs::write(&tokens, "ana:the-secret").unwrap();
    let window = Duration::from_secs(3);
    let options = Options { auth: Auth::Tokens(tokens), auth_failures_per_ip: 3, failure_window: window, ..common::options() };
    let addr = start(options);
    let mut open = connect(with(addr.into(), "the-secret"));

    // The right credential in between does not start the count again.
    let began = Instant::now();
    for credential in ["guess-1", "guess-2", "the-secret", "guess-3"] {
        if credential == "the-secret" {
            drop(connect_while(&mut open, with(addr.into(), credential)));
        } else {
            assert!(refused(with(addr.into(), credential)).contains("401"));
        }
    }
    let last = Instant::now();
    assert!(last - began < window, "the test ran too slowly to say anything");
    // It is closed with nothing said to it, and the session that is open goes on.
    wait_closed(TcpStream::connect(addr).unwrap());
    assert!(last.elapsed() < Duration::from_secs(1), "the connection was not closed at once");
    click(&mut open);
    wait_for(&mut open, "Count 1");

    // The client tries again by itself until it is let in.
    drop(connect_while(&mut open, with(addr.into(), "the-secret")));
    assert!(last.elapsed() >= window - Duration::from_millis(500), "let in after {:?}", last.elapsed());
}

fn an_address_has_only_so_many_connections_that_have_not_said_hello() {
    let addr = start(Options { max_connections: 8, pending_per_ip: 2, ..common::options() });
    // Those with a session do not count.
    let mut open = connect(addr.into());
    let silent = [TcpStream::connect(addr).unwrap(), TcpStream::connect(addr).unwrap()];
    let started = Instant::now();
    wait_closed(TcpStream::connect(addr).unwrap());
    assert!(started.elapsed() < Duration::from_secs(5), "it was kept for {:?}", started.elapsed());
    drop(silent);
    drop(connect_while(&mut open, addr.into()));
}

fn a_client_closed_for_a_limit_before_tls_says_so_and_tries_again() {
    let identity = Authority::new("ract test authority").issue("127.0.0.1");
    let files = Files::new("busy", &identity);
    let addr = start(Options { tls: Some(files.tls.clone()), pending_per_ip: 2, ..common::options() });
    let silent = [TcpStream::connect(addr).unwrap(), TcpStream::connect(addr).unwrap()];
    let mut client = Client::start(pinned(addr, &identity), 400, 300, 1.0, ClientOptions::default());
    wait_state(&mut client, ConnState::Busy);
    drop(silent);
    wait_state(&mut client, ConnState::Online);
}

fn a_client_that_stops_in_its_tls_handshake_is_dropped_in_time() {
    let identity = Authority::new("ract test authority").issue("127.0.0.1");
    let files = Files::new("silent", &identity);
    let time = Duration::from_secs(1);
    let options = Options { tls: Some(files.tls.clone()), hello_timeout: Some(time), max_connections: 2, ..common::options() };
    let addr = start(options);
    // Nothing at all, and the first byte of a TLS handshake.
    let started = Instant::now();
    let silent = [&[][..], &[0x16]].map(|sent| {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(sent).unwrap();
        stream
    });
    for stream in silent {
        wait_closed(stream);
        let kept = started.elapsed();
        // Far under the 45 s it would have without `hello_timeout`.
        assert!(kept >= time * 9 / 10 && kept < time + START_SLACK, "it was kept for {kept:?}");
    }
    // The only two places are free again. The app may take longer to start than the client had for its hello.
    connect(pinned(addr, &identity));
}

in_both_isolations!(
    an_address_with_too_many_wrong_credentials_is_shut_out_for_a_while,
    an_address_has_only_so_many_connections_that_have_not_said_hello,
    a_client_closed_for_a_limit_before_tls_says_so_and_tries_again,
    a_client_that_stops_in_its_tls_handshake_is_dropped_in_time,
    a_login_service_says_who_may_have_a_session,
    a_login_service_that_is_slow_or_gone_keeps_the_client_waiting_and_holds_up_no_other,
    a_client_gets_its_session_once_the_login_service_is_back_and_an_outage_is_no_wrong_credential,
    a_credential_of_the_file_opens_a_session_and_any_other_client_is_refused_for_good,
    the_file_of_credentials_is_read_again_and_a_bad_one_is_not_taken,
    a_user_taken_out_of_the_file_loses_the_open_session_and_the_others_keep_theirs,
    a_login_service_is_asked_again_and_ends_the_session_of_a_credential_it_no_longer_takes,
    a_login_service_is_not_asked_again_when_that_is_off,
    a_pinned_certificate_serves_a_session_and_another_is_refused_for_good,
    an_authority_given_to_the_client_is_trusted_and_an_unknown_one_is_not,
    a_client_and_a_server_that_do_not_both_have_tls_say_so,
    a_new_certificate_is_taken_up_and_open_connections_keep_going,
);

#[test]
fn credentials_over_the_network_need_tls_or_a_word_that_it_is_elsewhere() {
    let options = Options { auth: Auth::Tokens("no such file".into()), ..Options::default() };
    let addr = SocketAddr::from(([0, 0, 0, 0], 1));
    assert!(Options { auth_over_plain: true, ..options.clone() }.check_address(addr).is_ok());
    assert!(options.check_address(([127, 0, 0, 1], 1).into()).is_ok());
    let error = options.check_address(addr).unwrap_err();
    assert!(error.contains("--tls-cert") && error.contains("--auth-over-plain"), "{error}");
}

#[test]
#[ignore = "listens on the local network: run with --ignored"]
fn a_server_on_the_network_does_not_start_with_credentials_in_the_clear() {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    let options = Options { auth: Auth::Tokens("no such file".into()), ..Options::default() };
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
