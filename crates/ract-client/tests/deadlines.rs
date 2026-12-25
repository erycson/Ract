//! The deadlines of a server as it comes, waited for in full: the time a silent client has to say hello, with and without
//! TLS, and the time the refusals of an address take to be forgotten. The other tests set shorter ones.
//!
//! ```text
//! cargo test --release -p ract-client --test deadlines -- --ignored --nocapture
//! ```

#[path = "../../ract-net/tests/certs/mod.rs"]
mod certs;

use std::io::{ErrorKind, Read};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use certs::Authority;
use ract_net::{Endpoint, Link, TlsAcceptor};
use ract_server::{serve, AppSpec, Auth, Isolation, Options, TlsFiles};

fn start(options: Options) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().unwrap();
    let app = AppSpec { css: String::new(), source: String::new(), filename: "App.tsx".to_string() };
    thread::spawn(move || serve(listener, app, options).expect("the server starts"));
    addr
}

/// How long the server keeps a connection over which nothing is said.
fn dropped_after(addr: SocketAddr) -> Duration {
    let mut stream = TcpStream::connect(addr).expect("a connection");
    let connected = Instant::now();
    stream.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
    match stream.read(&mut [0; 1]) {
        Ok(0) => {}
        Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
        other => panic!("not closed in 2 minutes: {other:?}"),
    }
    connected.elapsed()
}

/// Files of TLS and of one user, `ana`, and what connects to them.
fn secured(test: &str) -> (Options, ract_net::TlsConnector) {
    let identity = Authority::new("ract test authority").issue("127.0.0.1");
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("deadlines-{test}"));
    std::fs::create_dir_all(&folder).unwrap();
    let tls = TlsFiles { certificate: folder.join("cert.pem"), key: folder.join("key.pem") };
    std::fs::write(&tls.certificate, &identity.certificate).unwrap();
    std::fs::write(&tls.key, &identity.key).unwrap();
    std::fs::write(folder.join("tokens"), "ana:deadline-test-value\n").unwrap();
    let acceptor = TlsAcceptor::from_pem(identity.certificate.as_bytes(), identity.key.as_bytes()).unwrap();
    let pin = acceptor.fingerprint().to_string().parse().unwrap();
    let options = Options {
        tls: Some(tls),
        auth: Auth::Tokens(folder.join("tokens")),
        isolation: Isolation::Thread,
        ..Options::default()
    };
    (options, ract_net::TlsConnector::pinned(pin).unwrap())
}

#[test]
#[ignore = "waits for the server's own deadlines: a minute"]
fn a_silent_client_is_dropped_at_the_default_deadline() {
    let plain = dropped_after(start(Options { isolation: Isolation::Thread, ..Options::default() }));
    let tls = dropped_after(start(secured("hello").0));
    println!("DEADLINE silent client: without TLS {plain:?}, with TLS {tls:?}");
    assert!((Duration::from_secs(9)..Duration::from_secs(13)).contains(&plain), "{plain:?}");
    assert!((Duration::from_secs(44)..Duration::from_secs(50)).contains(&tls), "{tls:?}");
}

#[test]
#[ignore = "waits for the server's own window of refusals: over a minute"]
fn the_refusals_of_an_address_are_forgotten_after_the_default_window() {
    let (options, pin) = secured("window");
    assert_eq!((options.auth_failures_per_ip, options.failure_window), (10, Duration::from_secs(60)));
    let addr = start(options);
    let endpoint: Endpoint = format!("wss://{addr}").parse().unwrap();
    let connect = |credential: &str| {
        let bearer = format!("Bearer {credential}");
        Link::connect_with(&endpoint, Some(&pin), &[("Authorization", &bearer)])
    };
    let first = Instant::now();
    let mut last = first;
    for attempt in 0..10 {
        let error = connect("wrong").err().expect("a wrong credential").to_string();
        assert!(error.contains("401"), "attempt {attempt}: {error}");
        last = Instant::now();
    }
    let error = connect("deadline-test-value").err().expect("an address that is shut out").to_string();
    println!("DEADLINE shut out, the right credential gets: {error}");
    loop {
        thread::sleep(Duration::from_millis(500));
        if connect("deadline-test-value").is_ok() {
            break;
        }
        assert!(last.elapsed() < Duration::from_secs(90), "still shut out");
    }
    let (since_first, since_last) = (first.elapsed(), last.elapsed());
    println!("DEADLINE served again {since_last:?} after the tenth refusal, {since_first:?} after the first");
    assert!((Duration::from_secs(59)..Duration::from_secs(64)).contains(&since_last), "{since_last:?}");
}
