//! Off the loopback: the server on an address of this machine's network, IPv4 and IPv6, and clients that reach it from
//! several addresses, so that what is counted by address is counted by real ones. The addresses are found as the tests
//! run, every port is the system's choice, and a test whose kind of address the machine has not is skipped with a word.
//! Nothing here goes on the network: a machine that connects to its own address does not leave itself.
//!
//! Listening off the loopback makes Windows' firewall ask about each new test program, so the tests that do are ignored
//! unless asked for: `cargo test -p ract-client --test lan -- --include-ignored`.
//!
//! To come from a chosen address a socket has to be bound before it connects, which `std` does not do, so it is made with
//! the system's calls, and a client of the library reaches the server through a relay in the test that does so.
#![cfg(windows)]

#[path = "../../ract-net/tests/certs/mod.rs"]
mod certs;
#[path = "../../ract-server/tests/common/mod.rs"]
mod common;
#[path = "../../ract-server/tests/peer/mod.rs"]
mod peer;

use std::io::{self, ErrorKind, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV6, TcpListener, TcpStream, UdpSocket};
use std::os::windows::io::{FromRawSocket, RawSocket};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use certs::{Authority, Identity};
use peer::Peer;
use ract_client::{text_centre, texts, Client, ClientOptions, ConnState, Credential, Endpoint, Fingerprint, Target, TlsConnector};
use ract_net::TlsAcceptor;
use ract_remote::{Button, Event, Resume};
use ract_server::{serve, AppSpec, Auth, Options, TlsFiles};

const APP: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        return <div><span>Count {count}</span><button onClick={() => setCount(count + 1)}>Click</button></div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

// The addresses of the machine.

/// The addresses of this machine that are not loopback, each with port 0 and, when it is link-local, its zone.
struct Machine {
    v4: Vec<SocketAddr>,
    global: Vec<SocketAddr>,
    link_local: Vec<SocketAddr>,
}

/// The address this machine would send from to reach `far`. A UDP socket that is connected sends nothing.
fn route_to(far: &str) -> Option<IpAddr> {
    let far: SocketAddr = far.parse().unwrap();
    let any: SocketAddr = if far.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }.parse().unwrap();
    let socket = UdpSocket::bind(any).ok()?;
    socket.connect(far).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// What `ipconfig` lists and this process can listen on, which leaves out the masks and the routers in its list.
fn machine() -> Machine {
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let listed = Command::new(format!(r"{system}\System32\ipconfig.exe")).creation_flags(0x0800_0000).output().expect("ipconfig");
    let mut found = Machine { v4: Vec::new(), global: Vec::new(), link_local: Vec::new() };
    for word in String::from_utf8_lossy(&listed.stdout).split_whitespace() {
        let (ip, zone) = word.split_once('%').map_or((word, 0), |(ip, zone)| (ip, zone.parse().unwrap_or(0)));
        let Ok(ip) = ip.parse::<IpAddr>() else { continue };
        if ip.is_loopback() || ip.is_unspecified() {
            continue;
        }
        let (kind, addr) = match ip {
            IpAddr::V4(v4) if v4.is_link_local() => continue,
            IpAddr::V4(_) => (&mut found.v4, SocketAddr::new(ip, 0)),
            IpAddr::V6(v6) if v6.segments()[0] & 0xffc0 == 0xfe80 => {
                (&mut found.link_local, SocketAddrV6::new(v6, 0, 0, zone).into())
            }
            IpAddr::V6(_) => (&mut found.global, SocketAddr::new(ip, 0)),
        };
        if !kind.contains(&addr) && TcpListener::bind(addr).is_ok() {
            kind.push(addr);
        }
    }
    // The one that the machine's route leaves from comes first.
    for (list, far) in [(&mut found.v4, "192.0.2.1:9"), (&mut found.global, "[2001:db8::1]:9")] {
        if let Some(route) = route_to(far) {
            list.sort_by_key(|addr| addr.ip() != route);
        }
    }
    found
}

fn skip(what: &str) {
    eprintln!("SKIPPED: this machine has no {what}");
}

// A connection from a chosen address.

#[link(name = "ws2_32")]
extern "system" {
    fn WSASocketW(family: i32, kind: i32, protocol: i32, info: *const u8, group: u32, flags: u32) -> usize;
    fn bind(socket: usize, name: *const u8, len: i32) -> i32;
    fn connect(socket: usize, name: *const u8, len: i32) -> i32;
}

/// `addr` as the system's calls take it: `sockaddr_in` or `sockaddr_in6`.
fn sockaddr(addr: SocketAddr) -> Vec<u8> {
    let mut bytes = Vec::new();
    match addr {
        SocketAddr::V4(v4) => {
            bytes.extend(2u16.to_ne_bytes());
            bytes.extend(v4.port().to_be_bytes());
            bytes.extend(v4.ip().octets());
            bytes.extend([0; 8]);
        }
        SocketAddr::V6(v6) => {
            bytes.extend(23u16.to_ne_bytes());
            bytes.extend(v6.port().to_be_bytes());
            bytes.extend(0u32.to_ne_bytes());
            bytes.extend(v6.ip().octets());
            bytes.extend(v6.scope_id().to_ne_bytes());
        }
    }
    bytes
}

/// A TCP connection to `to` from the address of `from`.
fn connect_from(from: SocketAddr, to: SocketAddr) -> io::Result<TcpStream> {
    // Winsock is started by the first socket that `std` makes.
    drop(TcpListener::bind("127.0.0.1:0")?);
    let mut from = from;
    from.set_port(0);
    let family = if from.is_ipv4() { 2 } else { 23 };
    // SAFETY: the socket is new and the stream takes it, so it is closed once; the names are whole and their lengths theirs.
    unsafe {
        // Not inherited: a session's process that the server starts in this one would hold it open after it is dropped here.
        let made = WSASocketW(family, 1, 6, std::ptr::null(), 0, 0x01 | 0x80);
        if made == usize::MAX {
            return Err(io::Error::last_os_error());
        }
        let stream = TcpStream::from_raw_socket(made as RawSocket);
        for (call, addr) in [(bind as unsafe extern "system" fn(usize, *const u8, i32) -> i32, from), (connect, to)] {
            let name = sockaddr(addr);
            if call(made, name.as_ptr(), name.len() as i32) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(stream)
    }
}

/// A server that listens on every IPv4 address, reached from the address `from`: over the loopback from a loopback one, and
/// at `from` itself from another, as a machine can.
fn to_server(from: SocketAddr, port: u16) -> SocketAddr {
    let mut to = from;
    if from.ip().is_loopback() {
        to.set_ip(Ipv4Addr::LOCALHOST.into());
    }
    to.set_port(port);
    to
}

fn loopback(last: u8) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::new(127, 0, 0, last).into(), 0)
}

/// Passes connections on to the server's port from the address in `from`, which a test may change.
struct Relay {
    addr: SocketAddr,
    from: Arc<Mutex<SocketAddr>>,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Relay {
    fn start(from: SocketAddr, port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
        let relay = Self {
            addr: listener.local_addr().unwrap(),
            from: Arc::new(Mutex::new(from)),
            open: Arc::default(),
        };
        let (from, open) = (Arc::clone(&relay.from), Arc::clone(&relay.open));
        thread::spawn(move || {
            for near in listener.incoming().flatten() {
                let from = *from.lock().unwrap();
                let far = connect_from(from, to_server(from, port)).expect("a connection from the chosen address");
                for (mut read, mut write) in [(near.try_clone(), far.try_clone()), (far.try_clone(), near.try_clone())]
                    .map(|(read, write)| (read.unwrap(), write.unwrap()))
                {
                    thread::spawn(move || {
                        let _ = io::copy(&mut read, &mut write);
                        let _ = write.shutdown(Shutdown::Both);
                    });
                }
                open.lock().unwrap().extend([near, far]);
            }
        });
        relay
    }

    /// Drops every connection, and takes the next ones to the server from `from`.
    fn move_to(&self, from: SocketAddr) {
        *self.from.lock().unwrap() = from;
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

// Servers and clients.

/// Starts a server on `bind`, whose port is 0, and returns its address.
fn start(bind: SocketAddr, options: Options) -> SocketAddr {
    let listener = TcpListener::bind(bind).expect("an ephemeral port");
    let mut addr = bind;
    addr.set_port(listener.local_addr().unwrap().port());
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    thread::spawn(move || serve(listener, app, options).expect("the server starts"));
    addr
}

/// The certificate of a server for `ip`, and where its files are.
fn certificate(test: &str, ip: IpAddr) -> (Authority, Identity, TlsFiles) {
    let authority = Authority::new("ract test authority");
    let identity = authority.issue(&ip.to_string());
    let isolation = common::ISOLATION.get();
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("lan-{test}-{isolation:?}"));
    std::fs::create_dir_all(&folder).unwrap();
    let tls = TlsFiles { certificate: folder.join("cert.pem"), key: folder.join("key.pem") };
    std::fs::write(&tls.certificate, &identity.certificate).unwrap();
    std::fs::write(&tls.key, &identity.key).unwrap();
    (authority, identity, tls)
}

/// A file with one user, `ana`, and her credential.
fn tokens(test: &str) -> (Auth, &'static str) {
    let isolation = common::ISOLATION.get();
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("lan-users-{test}-{isolation:?}"));
    std::fs::write(&file, "ana:lan-test-value\n").unwrap();
    (Auth::Tokens(file), "lan-test-value")
}

fn pin(identity: &Identity) -> TlsConnector {
    let acceptor = TlsAcceptor::from_pem(identity.certificate.as_bytes(), identity.key.as_bytes()).unwrap();
    let pin: Fingerprint = acceptor.fingerprint().to_string().parse().unwrap();
    TlsConnector::pinned(pin).unwrap()
}

/// The target of `addr` as a person writes it, the zone of a link-local address included.
fn target(addr: SocketAddr, tls: Option<TlsConnector>) -> Target {
    let written = Endpoint::from(addr).to_string();
    let written = if tls.is_some() { written.replacen("ws://", "wss://", 1) } else { written };
    let endpoint: Endpoint = written.parse().expect("an endpoint as it is written");
    assert!(!endpoint.is_loopback() || addr.ip().is_loopback());
    Target::new(endpoint, tls).unwrap()
}

fn credential(text: &str) -> Credential {
    Credential::new(text).unwrap()
}

fn wait_for(client: &mut Client, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while client.state() != ConnState::Online || !texts(client.mirror().display()).iter().any(|shown| shown == text) {
        assert!(Instant::now() < deadline, "no {text:?}: {:?} {:?}", client.state(), texts(client.mirror().display()));
        client.poll().expect("the connection");
        thread::sleep(Duration::from_millis(2));
    }
}

fn click(client: &mut Client) {
    let (x, y) = text_centre(client.mirror().display(), "Click").expect("the button is drawn");
    client.send(Event::PointerDown { button: Button::Left, x, y }).unwrap();
    client.send(Event::PointerUp { button: Button::Left, x, y }).unwrap();
}

/// A session over `target`, in which a click changes the screen.
fn a_session(target: Target) -> Client {
    let mut client = Client::start(target, 400, 300, 1.0, ClientOptions::default());
    wait_for(&mut client, "Count 0");
    click(&mut client);
    wait_for(&mut client, "Count 1");
    client
}

/// Why a client is refused for good.
fn refused(target: Target) -> String {
    let mut client = Client::start(target, 400, 300, 1.0, ClientOptions::default());
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Err(e) = client.poll() {
            return e;
        }
        assert!(Instant::now() < deadline, "the client keeps trying: {:?}", client.state());
        thread::sleep(Duration::from_millis(2));
    }
}

/// Everything a server on the address `bind`, which is not loopback, does with and without TLS and credentials.
fn serves_off_the_loopback(test: &str, bind: SocketAddr) {
    let (authority, identity, tls) = certificate(test, bind.ip());
    let secure = Options { tls: Some(tls), ..common::options() };
    let (auth, secret) = tokens(test);

    // No TLS, no authentication.
    let addr = start(bind, common::options());
    a_session(target(addr, None));

    // TLS, by the pin of the certificate and by its authority, which checks the address in the certificate.
    let addr = start(bind, secure.clone());
    a_session(target(addr, Some(pin(&identity))));
    a_session(target(addr, Some(TlsConnector::with_authorities_pem(authority.pem.as_bytes()).unwrap())));

    // TLS and a credential.
    let addr = start(bind, Options { auth: auth.clone(), ..secure });
    a_session(target(addr, Some(pin(&identity))).with_credential(credential(secret), false).expect("over TLS"));
    let error = refused(target(addr, Some(pin(&identity))));
    assert!(error.contains("401"), "{error}");

    // A credential and no TLS: the server does not start without the word for it.
    let options = Options { auth: auth.clone(), ..common::options() };
    let listener = TcpListener::bind(bind).unwrap();
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    let error = serve(listener, app, options.clone()).expect_err("credentials in the clear").to_string();
    assert!(error.contains("--auth-over-plain"), "{error}");

    // And with it, the client has to be told too before it sends one.
    let addr = start(bind, Options { auth_over_plain: true, ..options });
    let error = target(addr, None).with_credential(credential(secret), false).expect_err("a credential in the clear");
    assert!(error.contains("--auth-over-plain") && !error.contains(secret), "{error}");
    a_session(target(addr, None).with_credential(credential(secret), true).expect("with the word"));
}

fn the_lan_ipv4_address_serves_ws_and_wss_and_credentials_need_tls() {
    let Some(bind) = machine().v4.first().copied() else { return skip("IPv4 address besides loopback") };
    serves_off_the_loopback("v4", bind);
}

fn a_global_ipv6_address_serves_ws_and_wss_and_credentials_need_tls() {
    let Some(bind) = machine().global.first().copied() else { return skip("global IPv6 address") };
    serves_off_the_loopback("v6-global", bind);
}

fn a_link_local_ipv6_address_with_its_zone_serves_ws_and_wss_and_credentials_need_tls() {
    let Some(bind) = machine().link_local.first().copied() else { return skip("link-local IPv6 address") };
    let SocketAddr::V6(v6) = bind else { unreachable!() };
    assert_ne!(v6.scope_id(), 0, "a link-local address with no zone");
    assert!(Endpoint::from(bind).host().ends_with(&format!("%{}", v6.scope_id())));
    serves_off_the_loopback("v6-link-local", bind);
}

/// The name of the interface `index` as the system's own calls know it, such as `ethernet_32769`.
fn interface_name(index: u32) -> Option<String> {
    #[link(name = "iphlpapi")]
    extern "system" {
        fn if_indextoname(index: u32, name: *mut u8) -> *const u8;
    }
    let mut name = [0u8; 257];
    // SAFETY: the buffer is over the IF_MAX_STRING_SIZE + 1 that the call may write.
    let found = unsafe { !if_indextoname(index, name.as_mut_ptr()).is_null() };
    let end = name.iter().position(|byte| *byte == 0)?;
    found.then(|| String::from_utf8_lossy(&name[..end]).into_owned())
}

/// The name that the interface `index` is shown with, such as `Ethernet 3`.
fn interface_alias(index: u32) -> Option<String> {
    #[link(name = "iphlpapi")]
    extern "system" {
        fn ConvertInterfaceIndexToLuid(index: u32, luid: *mut u64) -> u32;
        fn ConvertInterfaceLuidToAlias(luid: *const u64, alias: *mut u16, length: usize) -> u32;
    }
    let (mut luid, mut alias) = (0, [0u16; 257]);
    // SAFETY: a NET_LUID is 64 bits, and the length is that of the buffer.
    let found = unsafe {
        ConvertInterfaceIndexToLuid(index, &mut luid) == 0
            && ConvertInterfaceLuidToAlias(&luid, alias.as_mut_ptr(), alias.len()) == 0
    };
    let end = alias.iter().position(|unit| *unit == 0)?;
    found.then(|| String::from_utf16_lossy(&alias[..end]))
}

#[test]
#[ignore = "listens on the local network: run with --ignored"]
fn a_zone_given_by_either_name_of_the_interface_connects_and_an_unknown_one_is_refused() {
    let Some(bind @ SocketAddr::V6(v6)) = machine().link_local.first().copied() else {
        return skip("link-local IPv6 address");
    };
    let Some(name) = interface_name(v6.scope_id()) else { return skip("name for the interface") };
    common::ISOLATION.set(Some(ract_server::Isolation::Thread));
    let addr = start(bind, common::options());
    let alias = interface_alias(v6.scope_id()).expect("the name that the interface is shown with");
    let zoned = |zone: &str| {
        let endpoint: Endpoint = format!("ws://[{}%{zone}]:{}", v6.ip(), addr.port()).parse().expect("a zone that is a name");
        Target::new(endpoint, None).unwrap()
    };
    for zone in [&name, &alias] {
        a_session(zoned(zone));
    }
    let error = refused(zoned("no_such_interface"));
    assert!(error.contains("no network interface \"no_such_interface\""), "{error}");
}

/// Whether the server closes `stream`, to which it sends nothing, within `time`.
fn is_closed(stream: &TcpStream, time: Duration) -> bool {
    stream.set_read_timeout(Some(time)).unwrap();
    match (&*stream).read(&mut [0; 1]) {
        Ok(0) => true,
        Err(e) if e.kind() == ErrorKind::ConnectionReset => true,
        Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => false,
        // What Windows sometimes says of a read that timed out: that it is still under way.
        Err(e) if e.raw_os_error() == Some(997) => false,
        other => panic!("neither closed nor silent: {other:?}"),
    }
}

const EVERY_IPV4: &str = "0.0.0.0:0";

/// The places to come from: three of the loopback network and, with `lan`, the machine's address in its network, if it
/// has one.
fn origins(lan: bool) -> Vec<SocketAddr> {
    let mut origins = vec![loopback(1), loopback(2), loopback(3)];
    if lan {
        match machine().v4.first() {
            Some(address) => origins.push(*address),
            None => skip("IPv4 address besides loopback: the origins are of the loopback alone"),
        }
    }
    origins
}

/// Where a server that is reached from `origins(lan)` listens.
fn listen_for(lan: bool) -> SocketAddr {
    if lan { EVERY_IPV4.parse().unwrap() } else { loopback(1) }
}

fn pending_connections_are_counted_by_each_address_of_its_own() {
    count_pending_connections(false);
}

fn the_lan_address_has_pending_connections_counted_of_its_own() {
    count_pending_connections(true);
}

fn count_pending_connections(lan: bool) {
    let origins = origins(lan);
    let options = Options { max_connections: 16, pending_per_ip: 2, ..common::options() };
    let port = start(listen_for(lan), options).port();
    let come = |from| connect_from(from, to_server(from, port)).expect("a connection");

    let mut silent = Vec::new();
    for &from in &origins {
        // Two each, which is all that any has.
        silent.extend([come(from), come(from)]);
        let over = come(from);
        assert!(is_closed(&over, Duration::from_secs(5)), "a third from origin {}", silent.len() / 2);
    }
    assert!(silent.iter().all(|held| !is_closed(held, Duration::from_millis(20))), "one that was within its limit");
    // With the two of one address gone, that address alone has its places again.
    silent.drain(..2);
    // The server sees that they are gone a moment later, well before the 10 s that they had to say hello.
    let gone = Instant::now();
    while is_closed(&come(origins[0]), Duration::from_millis(500)) {
        assert!(gone.elapsed() < Duration::from_secs(5), "its places were not given back");
        thread::sleep(Duration::from_millis(100));
    }
    assert!(is_closed(&come(origins[1]), Duration::from_secs(5)), "another address got places");
}

fn refused_credentials_shut_out_their_address_and_no_other() {
    shut_out_each_address(false);
}

fn refused_credentials_shut_out_the_lan_address_and_no_other() {
    shut_out_each_address(true);
}

fn shut_out_each_address(lan: bool) {
    let origins = origins(lan);
    let (auth, secret) = tokens("origins");
    let (_, identity, tls) = certificate("origins", Ipv4Addr::LOCALHOST.into());
    let options = Options {
        tls: Some(tls),
        auth,
        auth_failures_per_ip: 3,
        failure_window: Duration::from_secs(120),
        max_connections: 16,
        ..common::options()
    };
    let port = start(listen_for(lan), options).port();
    let relays: Vec<Relay> = origins.iter().map(|from| Relay::start(*from, port)).collect();
    let through = |n: usize, credential_text: &str| {
        target(relays[n].addr, Some(pin(&identity))).with_credential(credential(credential_text), false).unwrap()
    };

    // Each address in turn is shut out, and those after it are served as before.
    for (n, &from) in origins.iter().enumerate() {
        a_session(through(n, secret));
        for attempt in 0..3 {
            assert!(refused(through(n, &format!("wrong-{attempt}"))).contains("401"));
        }
        let next = connect_from(from, to_server(from, port)).expect("a connection");
        assert!(is_closed(&next, Duration::from_secs(5)), "origin {n} was not shut out");
        for later in n + 1..origins.len() {
            a_session(through(later, secret));
        }
    }
}

fn a_session_is_resumed_from_another_address_unless_that_one_is_shut_out() {
    resume_from_other_addresses(false);
}

fn a_session_is_resumed_from_the_lan_address() {
    resume_from_other_addresses(true);
}

fn resume_from_other_addresses(lan: bool) {
    let origins = origins(lan);
    let (auth, secret) = tokens("moving");
    let (_, identity, tls) = certificate("moving", Ipv4Addr::LOCALHOST.into());
    let options = Options {
        tls: Some(tls),
        auth,
        auth_failures_per_ip: 3,
        failure_window: Duration::from_secs(120),
        max_connections: 16,
        ..common::options()
    };
    let port = start(listen_for(lan), options).port();
    let relay = Relay::start(origins[1], port);
    let way = |text: &str| target(relay.addr, Some(pin(&identity))).with_credential(credential(text), false).unwrap();
    let mut client = a_session(way(secret));

    let resumed = |client: &mut Client, count: &str| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while client.state() == ConnState::Online {
            assert!(Instant::now() < deadline, "the client does not see the drop");
            client.poll().expect("the client goes on");
            thread::sleep(Duration::from_millis(2));
        }
        wait_for(client, count);
    };
    // The token and the user are what resume a session. The address is not looked at.
    let others: Vec<SocketAddr> = origins.iter().copied().skip(2).collect();
    for (n, &from) in others.iter().enumerate() {
        relay.move_to(from);
        resumed(&mut client, &format!("Count {}", n + 1));
        click(&mut client);
        wait_for(&mut client, &format!("Count {}", n + 2));
    }
    let count = others.len() + 1;

    // An address that is shut out does not resume it: the connection is closed before the token is heard.
    let shut = loopback(9);
    let guesses = Relay::start(shut, port);
    for attempt in 0..3 {
        let guess = target(guesses.addr, Some(pin(&identity))).with_credential(credential(&format!("wrong-{attempt}")), false);
        assert!(refused(guess.unwrap()).contains("401"));
    }
    relay.move_to(shut);
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        client.poll().expect("the client keeps trying");
        thread::sleep(Duration::from_millis(2));
    }
    assert_ne!(client.state(), ConnState::Online, "a shut out address was served");
    // And the session has waited: from an address that is not, it is there.
    relay.move_to(origins[0]);
    resumed(&mut client, &format!("Count {count}"));

    // A raw client says what the server calls it.
    let bearer = format!("Bearer {secret}");
    let raw = |from: SocketAddr, token| {
        let relay = Relay::start(from, port);
        let endpoint: Endpoint = format!("wss://{}", relay.addr).parse().unwrap();
        let link = ract_net::Link::connect_with(&endpoint, Some(&pin(&identity)), &[("Authorization", &bearer)]).expect("a link");
        (Peer::over(link, token).expect("a welcome"), relay)
    };
    let ((first, welcome), relay_a) = raw(origins[1], None);
    drop(first);
    drop(relay_a);
    thread::sleep(Duration::from_millis(500));
    let ((_again, back), _relay_b) = raw(origins[origins.len() - 1], Some(welcome.token.clone()));
    assert_eq!(back.resume, Resume::Resumed);
    assert_eq!(back.token, welcome.token);
}

/// Two global addresses of one /64, as a machine with a temporary address has.
fn neighbours(addrs: &[SocketAddr]) -> Option<(SocketAddr, SocketAddr)> {
    let prefix = |addr: &SocketAddr| match addr.ip() {
        IpAddr::V6(ip) => u128::from(ip) >> 64,
        IpAddr::V4(_) => u128::from(Ipv6Addr::UNSPECIFIED),
    };
    let pair = |a: &SocketAddr| addrs.iter().find(|b| *b != a && prefix(a) == prefix(b)).map(|b| (*a, *b));
    addrs.iter().find_map(pair)
}

fn two_ipv6_addresses_of_one_network_are_counted_as_one() {
    let Some((one, other)) = neighbours(&machine().global) else {
        return skip("two global IPv6 addresses in one /64");
    };
    let options = Options { max_connections: 8, pending_per_ip: 2, ..common::options() };
    let addr = start(one, options);
    let held = [connect_from(one, addr).unwrap(), connect_from(one, addr).unwrap()];
    let third = connect_from(other, addr).expect("a connection from the other address");
    assert!(is_closed(&third, Duration::from_secs(5)), "the other address of the /64 has places of its own");
    assert!(held.iter().all(|stream| !is_closed(stream, Duration::from_millis(20))));
}

in_both_isolations!(
    #[ignore = "listens on the local network: run with --ignored"]
    the_lan_ipv4_address_serves_ws_and_wss_and_credentials_need_tls,
    #[ignore = "listens on the local network: run with --ignored"]
    a_global_ipv6_address_serves_ws_and_wss_and_credentials_need_tls,
    #[ignore = "listens on the local network: run with --ignored"]
    a_link_local_ipv6_address_with_its_zone_serves_ws_and_wss_and_credentials_need_tls,
    #[ignore = "listens on the local network: run with --ignored"]
    the_lan_address_has_pending_connections_counted_of_its_own,
    #[ignore = "listens on the local network: run with --ignored"]
    refused_credentials_shut_out_the_lan_address_and_no_other,
    #[ignore = "listens on the local network: run with --ignored"]
    a_session_is_resumed_from_the_lan_address,
    a_session_is_resumed_from_another_address_unless_that_one_is_shut_out,
    pending_connections_are_counted_by_each_address_of_its_own,
    refused_credentials_shut_out_their_address_and_no_other,
    #[ignore = "listens on the local network: run with --ignored"]
    two_ipv6_addresses_of_one_network_are_counted_as_one,
);

/// What the other tests found to test, with no address written.
#[test]
#[ignore = "listens on the local network: run with --ignored"]
fn the_families_of_address_that_are_tested_here() {
    let found = machine();
    eprintln!(
        "IPv4 besides loopback: {}; global IPv6: {}, two in one /64: {}; link-local IPv6: {}",
        found.v4.len(),
        found.global.len(),
        neighbours(&found.global).is_some(),
        found.link_local.len()
    );
}
