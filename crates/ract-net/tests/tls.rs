//! TLS over loopback, with certificates made here: what crosses it, what each side refuses, and that no peer holds a
//! handshake past its deadline.

mod certs;

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use certs::{Authority, Identity};
use ract_net::{CertificateFault, Endpoint, Heartbeat, Link, NetError, TlsAcceptor, TlsConnector, Waiter};
use ract_remote::{MAX_CLIENT_MESSAGE_BYTES, MAX_MESSAGE_BYTES};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned};

const HOST: &str = "127.0.0.1";
/// How long a test waits for what should come at once, on a loaded machine.
const PATIENCE: Duration = Duration::from_secs(20);
/// How long the server of `meet` waits for the handshakes. The system's verifier, which `trusting` asks, may go to the
/// network for a root that it does not know, and the client does not count that time against its own deadline.
const HANDSHAKE_PATIENCE: Duration = Duration::from_secs(60);
/// The stack that the server gives a connection's thread when the session runs in another process.
const RELAY_STACK: usize = 1 << 20;

fn acceptor(identity: &Identity) -> TlsAcceptor {
    TlsAcceptor::from_pem(identity.certificate.as_bytes(), identity.key.as_bytes()).unwrap()
}

fn trusting(authority: &Authority) -> TlsConnector {
    TlsConnector::with_authorities_pem(authority.pem.as_bytes()).unwrap()
}

fn endpoint(scheme: &str, addr: SocketAddr) -> Endpoint {
    format!("{scheme}://{addr}").parse().unwrap()
}

/// Both sides of one handshake: what the server got, and what the client got.
fn meet(
    server: Option<&TlsAcceptor>,
    scheme: &str,
    client: Option<&TlsConnector>,
) -> (Result<Link, NetError>, Result<Link, NetError>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = endpoint(scheme, listener.local_addr().unwrap());
    thread::scope(|scope| {
        let connecting = scope.spawn(move || Link::connect_to(&endpoint, client));
        let (stream, _) = listener.accept().unwrap();
        let accepting = thread::Builder::new()
            .stack_size(RELAY_STACK)
            .spawn_scoped(scope, move || Link::accept_with(stream, server, Instant::now() + HANDSHAKE_PATIENCE))
            .unwrap();
        (accepting.join().unwrap(), connecting.join().unwrap())
    })
}

/// The two ends of a TLS connection.
fn pair(server: &TlsAcceptor, client: &TlsConnector) -> (Link, Link) {
    let (server, client) = meet(Some(server), "wss", Some(client));
    let (server, client) = (server.unwrap(), client.unwrap());
    assert!(server.is_secure() && client.is_secure());
    (server, client)
}

/// The two ends of a TLS connection with a certificate of its own. The client pins it: what is tested with these is not the
/// verification, and the system's verifier may go to the network.
fn any_pair() -> (Link, Link) {
    let server = acceptor(&Authority::new("ract test authority").issue(HOST));
    pair(&server, &TlsConnector::pinned(server.fingerprint()).unwrap())
}

fn error(result: Result<Link, NetError>) -> NetError {
    match result {
        Ok(_) => panic!("the handshake was served"),
        Err(e) => e,
    }
}

/// Runs both ends on this thread until `to` has a message, or its connection ends.
fn next(from: &mut Link, to: &mut Link) -> Result<Vec<u8>, NetError> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        // An end that is closed says so where it reads.
        let _ = from.service();
        if let Some(bytes) = to.recv()? {
            return Ok(bytes);
        }
        assert!(Instant::now() < deadline, "no message arrived");
        thread::sleep(Duration::from_micros(100));
    }
}

/// The next message that `link` gets.
fn receive(link: &mut Link) -> Vec<u8> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(bytes) = link.recv().unwrap() {
            return bytes;
        }
        assert!(Instant::now() < deadline, "no message arrived");
        thread::sleep(Duration::from_millis(1));
    }
}

/// What ends the connection as `link` sees it.
fn ending(link: &mut Link) -> NetError {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match link.recv() {
            Ok(_) => assert!(Instant::now() < deadline, "the connection did not end"),
            Err(e) => return e,
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// A client of another make: rustls's own blocking stream, which says no goodbye when it is dropped.
fn foreign(authority: &Authority, addr: SocketAddr, versions: &[&'static rustls::SupportedProtocolVersion]) -> StreamOwned<ClientConnection, TcpStream> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_slice(authority.pem.as_bytes()).unwrap()).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let conn = ClientConnection::new(Arc::new(config), ServerName::try_from(HOST).unwrap()).unwrap();
    StreamOwned::new(conn, TcpStream::connect(addr).unwrap())
}

/// A server's certificate chain with a key to sign with, whether or not they belong together.
#[derive(Debug)]
struct Presents(Arc<CertifiedKey>);

impl ResolvesServerCert for Presents {
    fn resolve(&self, _: ClientHello) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }
}

/// A server of another make, for one connection that the client opens to `listener`.
fn foreign_server(
    listener: &TcpListener,
    certificate: &str,
    key: &str,
    version: &'static rustls::SupportedProtocolVersion,
) -> StreamOwned<ServerConnection, TcpStream> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap();
    let key = provider.key_provider.load_private_key(key).unwrap();
    let chain = vec![CertificateDer::from_pem_slice(certificate.as_bytes()).unwrap()];
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[version])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Presents(Arc::new(CertifiedKey::new(chain, key)))));
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    StreamOwned::new(ServerConnection::new(Arc::new(config)).unwrap(), stream)
}

/// A `Link` of ours, the server's end, and the client of another make that it talks to, after both handshakes.
fn with_foreign_client() -> (Link, tungstenite::WebSocket<StreamOwned<ClientConnection, TcpStream>>) {
    let authority = Authority::new("ract test authority");
    let acceptor = acceptor(&authority.issue(HOST));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::scope(|scope| {
        let authority = &authority;
        let client = scope.spawn(move || {
            let stream = foreign(authority, addr, &[&rustls::version::TLS13]);
            tungstenite::client(format!("wss://{addr}/"), stream).unwrap().0
        });
        let (stream, _) = listener.accept().unwrap();
        let server = Link::accept_with(stream, Some(&acceptor), Instant::now() + PATIENCE).unwrap();
        (server, client.join().unwrap())
    })
}

/// A `Link` of ours, the client's end, and the server of another make that it talks to, after both handshakes.
fn with_foreign_server() -> (Link, tungstenite::WebSocket<StreamOwned<ServerConnection, TcpStream>>) {
    let identity = Authority::new("ract test authority").issue(HOST);
    let connector = TlsConnector::pinned(acceptor(&identity).fingerprint()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = endpoint("wss", listener.local_addr().unwrap());
    thread::scope(|scope| {
        let client = scope.spawn(|| Link::connect_to(&endpoint, Some(&connector)));
        let stream = foreign_server(&listener, &identity.certificate, &identity.key, &rustls::version::TLS13);
        let server = tungstenite::accept(stream).unwrap();
        (client.join().unwrap().unwrap(), server)
    })
}

/// A pattern that a lost, repeated or moved record would break.
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i ^ i >> 8 ^ i >> 16) as u8).collect()
}

#[test]
fn messages_of_every_size_cross_in_both_directions() {
    let (mut server, mut client) = any_pair();
    for len in [0, 1, 125, 126, 16 * 1024 - 14, 16 * 1024, 65_535, 65_536, 1 << 20, (1 << 20) + 1, MAX_MESSAGE_BYTES] {
        server.queue(pattern(len));
        assert!(next(&mut server, &mut client).unwrap() == pattern(len), "{len} bytes from the server");
        assert!(server.is_idle());
    }
    for len in [0, 1, 126, 16 * 1024, 64 * 1024] {
        client.queue(pattern(len));
        assert!(next(&mut client, &mut server).unwrap() == pattern(len), "{len} bytes from the client");
    }
    // Many small ones in a row keep their order and their edges.
    for i in 0..1000u32 {
        client.queue(i.to_le_bytes().to_vec());
    }
    for i in 0..1000u32 {
        assert_eq!(next(&mut client, &mut server).unwrap(), i.to_le_bytes());
    }
}

#[test]
fn a_server_takes_no_message_over_the_limit_of_a_client() {
    let (mut server, mut client) = any_pair();
    client.queue(vec![1; 100 * 1024]);
    let ended = next(&mut client, &mut server);
    assert!(matches!(ended, Err(NetError::Protocol(_))), "got {:?}", ended.map(|bytes| bytes.len()));
}

#[test]
fn a_full_socket_stops_the_writes_and_not_the_reads() {
    let (mut server, mut client) = any_pair();
    // The client does not read, so the socket fills.
    let mut sent = 0;
    while server.is_idle() {
        assert!(sent < 64, "the socket took {sent} messages with nobody reading");
        server.queue(vec![7; MAX_MESSAGE_BYTES / 2]);
        sent += 1;
        server.service().unwrap();
    }
    let every_time = Heartbeat { every: Duration::ZERO, silence: Duration::from_secs(5) };
    server.keep_alive(every_time).expect("a ping on a full socket");

    // What the client sends still arrives, while the server's own message does not move.
    client.queue(b"input".to_vec());
    assert_eq!(next(&mut client, &mut server).unwrap(), b"input");
    assert!(!server.is_idle());

    for _ in 0..sent {
        assert_eq!(next(&mut server, &mut client).unwrap().len(), MAX_MESSAGE_BYTES / 2);
    }
    // The ping was in there too, and its pong comes back. Nothing else is left to come from the client, so the server has
    // heard it once it has heard anything after this moment.
    let read_all = Instant::now();
    let deadline = read_all + PATIENCE;
    loop {
        // In this order, so that a pause between the two cannot pass for something heard.
        let since = read_all.elapsed();
        if server.silent_for() < since {
            break;
        }
        assert!(Instant::now() < deadline, "no pong");
        server.service().unwrap();
        client.recv().unwrap();
        client.service().unwrap();
        server.recv().unwrap();
    }
}

#[test]
fn two_sides_that_both_send_more_than_the_socket_holds_go_on() {
    let (mut server, mut client) = any_pair();
    let (large, small) = (pattern(MAX_MESSAGE_BYTES / 2), pattern(MAX_CLIENT_MESSAGE_BYTES));
    // Nobody reads yet, so both directions fill.
    let (mut from_server, mut from_client) = (0, 0);
    while server.is_idle() {
        assert!(from_server < 64, "the socket took {from_server} messages with nobody reading");
        server.queue(large.clone());
        from_server += 1;
        server.service().unwrap();
    }
    while client.is_idle() {
        assert!(from_client < 4096, "the socket took {from_client} messages with nobody reading");
        client.queue(small.clone());
        from_client += 1;
        client.service().unwrap();
    }
    // More behind each, so that neither runs out while the other is still full.
    for _ in 0..3 {
        server.queue(large.clone());
        from_server += 1;
    }
    for _ in 0..64 {
        client.queue(small.clone());
        from_client += 1;
    }
    server.service().unwrap();
    client.service().unwrap();
    assert!(!server.is_idle() && !client.is_idle());

    let (mut to_server, mut to_client) = (0, 0);
    let deadline = Instant::now() + PATIENCE;
    while to_server < from_client || to_client < from_server {
        server.service().unwrap();
        client.service().unwrap();
        if let Some(bytes) = server.recv().unwrap() {
            assert!(bytes == small, "message {to_server} of the client");
            to_server += 1;
        }
        if let Some(bytes) = client.recv().unwrap() {
            assert!(bytes == large, "message {to_client} of the server");
            to_client += 1;
        }
        assert!(Instant::now() < deadline, "{to_server} of {from_client} and {to_client} of {from_server} arrived");
    }
}

#[test]
fn a_record_changed_on_the_way_ends_the_connection() {
    // A record of application data that no key of the connection made.
    let mut forged = vec![0x17, 3, 3, 0, 32];
    forged.resize(5 + 32, 0);

    let (mut server, mut client) = with_foreign_client();
    client.get_mut().sock.write_all(&forged).unwrap();
    let ended = ending(&mut server);
    assert!(matches!(ended, NetError::Tls(_)), "{ended}");
    // And it stays ended.
    let ended = ending(&mut server);
    assert!(matches!(ended, NetError::Tls(_) | NetError::WebSocket(_) | NetError::Closed), "{ended}");

    let (mut client, mut server) = with_foreign_server();
    server.get_mut().sock.write_all(&forged).unwrap();
    let ended = ending(&mut client);
    assert!(matches!(ended, NetError::Tls(_)), "{ended}");
}

#[test]
fn a_stream_that_ends_inside_a_message_is_no_clean_end() {
    // Ten bytes of a frame of a hundred, and a whole first frame of a message that has more. Their mask is zero.
    let cut_frame = [&[0x82, 0x80 | 100, 0, 0, 0, 0][..], &[7; 10]].concat();
    let cut_message = [&[0x02, 0x80 | 10, 0, 0, 0, 0][..], &[7; 10]].concat();
    for sent in [cut_frame, cut_message] {
        for goodbye_in_tls in [false, true] {
            let (mut server, mut client) = with_foreign_client();
            let stream = client.get_mut();
            stream.write_all(&sent).unwrap();
            stream.flush().unwrap();
            if goodbye_in_tls {
                stream.conn.send_close_notify();
                stream.conn.write_tls(&mut stream.sock).unwrap();
            }
            stream.sock.shutdown(Shutdown::Write).unwrap();
            let deadline = Instant::now() + PATIENCE;
            let ended = loop {
                match server.recv() {
                    Ok(None) => assert!(Instant::now() < deadline, "the connection did not end"),
                    Ok(Some(part)) => panic!("{} bytes of a message that was cut were taken", part.len()),
                    Err(e) => break e,
                }
                thread::sleep(Duration::from_millis(1));
            };
            assert!(matches!(ended, NetError::WebSocket(_)), "goodbye in TLS: {goodbye_in_tls}: {ended}");
        }
    }
}

#[test]
fn new_keys_that_the_peer_asks_for_are_taken_up() {
    let message = |bytes: &[u8]| tungstenite::Message::Binary(bytes.to_vec().into());
    let (mut server, mut client) = with_foreign_client();
    client.get_ref().sock.set_read_timeout(Some(PATIENCE)).unwrap();
    for _ in 0..3 {
        // TLS 1.3: the peer changes its keys and asks for this side's to be changed too.
        client.get_mut().conn.refresh_traffic_keys().unwrap();
        client.send(message(b"after the update")).unwrap();
        assert_eq!(receive(&mut server), b"after the update");
        server.queue(b"answer".to_vec());
        server.service().unwrap();
        assert_eq!(client.read().unwrap(), message(b"answer"));
    }

    let (mut client, mut server) = with_foreign_server();
    for _ in 0..3 {
        server.get_mut().conn.refresh_traffic_keys().unwrap();
        server.send(message(b"after the update")).unwrap();
        assert_eq!(receive(&mut client), b"after the update");
        client.queue(b"answer".to_vec());
        client.service().unwrap();
        assert_eq!(server.read().unwrap(), message(b"answer"));
    }
}

#[test]
fn a_certificate_the_client_cannot_trust_is_refused_with_why() {
    let authority = Authority::new("ract test authority");
    let stranger = Authority::new("ract other authority");
    let good = authority.issue(HOST);
    let cases = [
        ("another host's", authority.issue("other.example"), &authority, CertificateFault::WrongName),
        ("another address's", authority.issue("127.0.0.2"), &authority, CertificateFault::WrongName),
        ("an expired one", authority.issue_for_years(HOST, 2001, 2002), &authority, CertificateFault::Expired),
        ("one not valid yet", authority.issue_for_years(HOST, 2080, 2090), &authority, CertificateFault::Expired),
        ("a stranger's", good, &stranger, CertificateFault::UnknownIssuer),
    ];
    for (what, identity, trusted, expected) in cases {
        let (server, client) = meet(Some(&acceptor(&identity)), "wss", Some(&trusting(trusted)));
        match error(client) {
            NetError::Certificate(fault) => assert_eq!(fault, expected, "{what}"),
            other => panic!("{what}: {other}"),
        }
        error(server);
    }
    // With no authority of its own, the client has only the system's, which do not know the test's.
    let system = match TlsConnector::new(None) {
        Ok(system) => system,
        // A Unix system other than macOS may have no CA file, and then there is no authority to trust at all.
        Err(NetError::TlsConfig(_)) if cfg!(all(unix, not(target_vendor = "apple"))) => return,
        Err(e) => panic!("{e}"),
    };
    let (_, client) = meet(Some(&acceptor(&authority.issue(HOST))), "wss", Some(&system));
    let refused = error(client);
    assert!(matches!(refused, NetError::Certificate(CertificateFault::UnknownIssuer)), "{refused}");
}

#[test]
fn a_host_name_is_looked_up_and_verified() {
    let authority = Authority::new("ract test authority");
    let acceptor = acceptor(&authority.issue("localhost"));
    // Whichever address the name has first.
    let listener = TcpListener::bind("localhost:0").unwrap();
    let endpoint: Endpoint = format!("wss://localhost:{}", listener.local_addr().unwrap().port()).parse().unwrap();
    let connector = trusting(&authority);
    let client = thread::spawn(move || Link::connect_to(&endpoint, Some(&connector)).map(|_| ()));
    let (stream, _) = listener.accept().unwrap();
    Link::accept_with(stream, Some(&acceptor), Instant::now() + HANDSHAKE_PATIENCE).unwrap();
    client.join().unwrap().unwrap();
}

#[test]
fn a_pin_takes_one_certificate_and_no_other() {
    let authority = Authority::new("ract test authority");
    // Neither its name nor its dates count.
    let pinned = acceptor(&authority.issue_for_years("other.example", 2001, 2002));
    let connector = TlsConnector::pinned(pinned.fingerprint().to_string().parse().unwrap()).unwrap();
    pair(&pinned, &connector);
    let (_, client) = meet(Some(&acceptor(&authority.issue(HOST))), "wss", Some(&connector));
    let refused = error(client);
    assert!(matches!(refused, NetError::Certificate(CertificateFault::NotPinned)), "{refused}");
}

#[test]
fn a_pinned_certificate_is_taken_only_with_its_key() {
    let authority = Authority::new("ract test authority");
    let (pinned, other) = (authority.issue(HOST), authority.issue(HOST));
    let connector = TlsConnector::pinned(acceptor(&pinned).fingerprint()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = endpoint("wss", listener.local_addr().unwrap());
    for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
        // The server shows the pinned certificate, which anyone may have a copy of, and signs with a key: its own, or not.
        for (key, its_own) in [(&pinned.key, true), (&other.key, false)] {
            let connected = thread::scope(|scope| {
                let client = scope.spawn(|| Link::connect_to(&endpoint, Some(&connector)).map(|_| ()));
                let mut stream = foreign_server(&listener, &pinned.certificate, key, version);
                if its_own {
                    tungstenite::accept(stream).unwrap();
                } else {
                    // Until the client refuses it, or has nothing more to say.
                    while stream.conn.is_handshaking() && stream.conn.complete_io(&mut stream.sock).is_ok() {}
                    drop(stream);
                }
                client.join().unwrap()
            });
            match connected {
                Ok(()) => assert!(its_own, "{version:?}: a server without the key was taken"),
                Err(NetError::Certificate(CertificateFault::Other(why))) if !its_own => {
                    assert!(why.contains("BadSignature"), "{version:?}: {why}");
                }
                Err(e) => panic!("{version:?}: {e}"),
            }
        }
    }
}

#[test]
fn a_side_without_tls_and_one_with_it_say_so_at_once() {
    let authority = Authority::new("ract test authority");
    let started = Instant::now();
    let (server, client) = meet(Some(&acceptor(&authority.issue(HOST))), "ws", None);
    let (server, client) = (error(server), error(client));
    assert!(matches!(server, NetError::PeerSpeaksPlain), "{server}");
    assert!(matches!(client, NetError::PeerSpeaksTls), "{client}");

    let (server, client) = meet(None, "wss", Some(&trusting(&authority)));
    let (server, client) = (error(server), error(client));
    assert!(matches!(server, NetError::PeerSpeaksTls), "{server}");
    assert!(matches!(client, NetError::PeerSpeaksPlain), "{client}");
    assert!(started.elapsed() < Duration::from_secs(5), "it took {:?}", started.elapsed());
}

#[test]
fn what_is_no_tls_record_on_a_tls_connection_is_not_a_peer_without_tls() {
    let junk = b"HTTP/1.1 200 OK\r\n\r\n";
    let (mut server, mut client) = with_foreign_client();
    client.get_mut().sock.write_all(junk).unwrap();
    let ended = ending(&mut server);
    assert!(matches!(ended, NetError::Tls(_)), "{ended}");

    let (mut client, mut server) = with_foreign_server();
    server.get_mut().sock.write_all(junk).unwrap();
    let ended = ending(&mut client);
    assert!(matches!(ended, NetError::Tls(_)), "{ended}");
}

#[test]
fn a_handshake_that_goes_wrong_after_its_first_record_is_not_a_peer_without_tls() {
    let authority = Authority::new("ract test authority");
    let acceptor = acceptor(&authority.issue(HOST));
    let connector = TlsConnector::pinned(acceptor.fingerprint()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // A handshake record that holds the first byte of a message, and then no record.
    thread::scope(|scope| {
        scope.spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(b"\x16\x03\x01\x00\x01\x01no record").unwrap();
            wait_for_the_end(&mut stream);
        });
        let (stream, _) = listener.accept().unwrap();
        let refused = error(Link::accept_with(stream, Some(&acceptor), Instant::now() + PATIENCE));
        assert!(matches!(refused, NetError::Tls(_)), "{refused}");
    });
    // The same from a server, after the record that a server may send for old middleboxes.
    let endpoint = endpoint("wss", addr);
    thread::scope(|scope| {
        scope.spawn(|| {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"\x14\x03\x03\x00\x01\x01no record").unwrap();
            wait_for_the_end(&mut stream);
        });
        let refused = error(Link::connect_to(&endpoint, Some(&connector)));
        assert!(matches!(refused, NetError::Tls(_)), "{refused}");
    });
}

#[test]
fn a_secure_endpoint_is_never_reached_without_tls() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let refused = error(Link::connect_to(&endpoint("wss", listener.local_addr().unwrap()), None));
    assert!(matches!(refused, NetError::TlsConfig(_)), "{refused}");
}

#[test]
fn a_server_that_never_answers_is_given_up_on() {
    // The system takes the connection, and nobody accepts it.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let connector = trusting(&Authority::new("ract test authority"));
    let started = Instant::now();
    let given_up = error(Link::connect_to(&endpoint("wss", listener.local_addr().unwrap()), Some(&connector)));
    assert!(given_up.to_string().contains("not done in time"), "{given_up}");
    assert!(started.elapsed() < Duration::from_secs(15), "it took {:?}", started.elapsed());
}

/// Serves one connection with a short deadline while `peer` talks to it, and checks that the deadline was kept.
fn drops_in_time(peer: impl FnOnce(SocketAddr, &Authority) + Send) {
    let authority = Authority::new("ract test authority");
    let acceptor = acceptor(&authority.issue(HOST));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::scope(|scope| {
        let authority = &authority;
        scope.spawn(move || peer(addr, authority));
        let (stream, _) = listener.accept().unwrap();
        let started = Instant::now();
        let dropped = error(Link::accept_with(stream, Some(&acceptor), started + Duration::from_millis(400)));
        let took = started.elapsed();
        assert!(dropped.to_string().contains("not done in time"), "{dropped}");
        assert!((Duration::from_millis(400)..Duration::from_secs(3)).contains(&took), "the deadline was not kept: {took:?}");
    });
}

/// Waits until the server closes the connection.
fn wait_for_the_end(stream: &mut TcpStream) {
    let _ = stream.set_read_timeout(Some(PATIENCE));
    let mut rest = [0; 256];
    while matches!(stream.read(&mut rest), Ok(n) if n > 0) {}
}

#[test]
fn a_peer_that_connects_and_says_nothing_is_dropped_in_time() {
    drops_in_time(|addr, _| wait_for_the_end(&mut TcpStream::connect(addr).unwrap()));
}

#[test]
fn a_tls_handshake_sent_a_byte_at_a_time_is_dropped_in_time() {
    drops_in_time(|addr, _| {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_nodelay(true).unwrap();
        // The start of a client hello of 508 bytes, whose bytes never all come.
        let hello = [0x16, 3, 1, 2, 0, 1, 0, 1, 252, 3, 3].into_iter().chain(std::iter::repeat(0));
        for byte in hello.take(400) {
            if stream.write_all(&[byte]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    });
}

#[test]
fn a_peer_that_stops_after_the_tls_handshake_is_dropped_in_time() {
    drops_in_time(|addr, authority| {
        let mut stream = foreign(authority, addr, rustls::ALL_VERSIONS);
        while stream.conn.is_handshaking() {
            stream.conn.complete_io(&mut stream.sock).unwrap();
        }
        // Half of a WebSocket handshake.
        stream.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n").unwrap();
        wait_for_the_end(&mut stream.sock);
    });
}

#[test]
fn a_client_of_either_version_is_served_and_its_sudden_end_is_seen() {
    let authority = Authority::new("ract test authority");
    let acceptor = acceptor(&authority.issue(HOST));
    for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::scope(|scope| {
            let authority = &authority;
            scope.spawn(move || {
                let stream = foreign(authority, addr, &[version]);
                let (mut ws, _) = tungstenite::client(format!("wss://{addr}/"), stream).unwrap();
                assert_eq!(ws.get_ref().conn.protocol_version(), Some(version.version));
                ws.send(tungstenite::Message::Binary(b"hello".to_vec().into())).unwrap();
                // Dropped here: the socket closes with no goodbye of the WebSocket or of TLS.
            });
            let (stream, _) = listener.accept().unwrap();
            let mut server = Link::accept_with(stream, Some(&acceptor), Instant::now() + PATIENCE).unwrap();
            let deadline = Instant::now() + PATIENCE;
            let hello = loop {
                if let Some(bytes) = server.recv().unwrap() {
                    break bytes;
                }
                assert!(Instant::now() < deadline, "no message arrived");
                thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(hello, b"hello");
            let ended = ending(&mut server);
            assert!(matches!(ended, NetError::WebSocket(_) | NetError::Closed), "{ended}");
        });
    }
}

#[test]
fn a_dropped_link_and_a_refusal_are_seen_by_the_peer() {
    let (mut server, client) = any_pair();
    drop(client);
    ending(&mut server);
    // A connection that ended stays ended.
    ending(&mut server);

    let (mut server, mut client) = any_pair();
    server.refuse("protocol version 7").unwrap();
    match ending(&mut client) {
        NetError::Refused(reason) => assert_eq!(reason, "protocol version 7"),
        other => panic!("the refusal did not arrive: {other}"),
    }
}

#[test]
fn a_handshake_with_an_origin_is_refused_over_tls_too() {
    let authority = Authority::new("ract test authority");
    let acceptor = acceptor(&authority.issue(HOST));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::scope(|scope| {
        let page = scope.spawn(|| {
            let uri = format!("wss://{addr}/").parse().unwrap();
            let request = tungstenite::ClientRequestBuilder::new(uri).with_header("Origin", "https://page.example");
            match tungstenite::client(request, foreign(&authority, addr, rustls::ALL_VERSIONS)) {
                Ok(_) => panic!("a handshake with an Origin header was served"),
                Err(e) => e.to_string(),
            }
        });
        let (stream, _) = listener.accept().unwrap();
        let refused = error(Link::accept_with(stream, Some(&acceptor), Instant::now() + PATIENCE));
        assert!(refused.to_string().contains("403"), "{refused}");
        let page = page.join().unwrap();
        assert!(page.contains("403"), "{page}");
    });
}

#[test]
fn a_replaced_certificate_is_used_by_new_connections_and_the_old_ones_go_on() {
    let authority = Authority::new("ract test authority");
    let (first, second) = (authority.issue(HOST), authority.issue(HOST));
    let acceptor = acceptor(&first);
    let old_pin = TlsConnector::pinned(acceptor.fingerprint()).unwrap();
    let (mut old_server, mut old_client) = pair(&acceptor, &old_pin);

    acceptor.reload_pem(second.certificate.as_bytes(), second.key.as_bytes()).unwrap();
    let new_pin = TlsConnector::pinned(acceptor.fingerprint()).unwrap();
    pair(&acceptor, &new_pin);
    let refused = error(meet(Some(&acceptor), "wss", Some(&old_pin)).1);
    assert!(matches!(refused, NetError::Certificate(CertificateFault::NotPinned)), "{refused}");

    // One that cannot be used changes nothing.
    assert!(acceptor.reload_pem(first.certificate.as_bytes(), second.key.as_bytes()).is_err());
    pair(&acceptor, &new_pin);

    old_server.queue(pattern(1 << 20));
    assert!(next(&mut old_server, &mut old_client).unwrap() == pattern(1 << 20));
    old_client.queue(b"still here".to_vec());
    assert_eq!(next(&mut old_client, &mut old_server).unwrap(), b"still here");
}

#[test]
fn the_files_are_read_and_an_error_names_them_and_not_the_key() {
    let folder = std::env::temp_dir().join(format!("ract-net-tls-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let (certificate, key, authority_file) = (folder.join("cert.pem"), folder.join("key.pem"), folder.join("ca.pem"));
    let authority = Authority::new("ract test authority");
    let mut identity = authority.issue(HOST);
    identity.key = identity.key.replace('\r', "");
    std::fs::write(&certificate, &identity.certificate).unwrap();
    std::fs::write(&key, &identity.key).unwrap();
    std::fs::write(&authority_file, &authority.pem).unwrap();

    let acceptor = TlsAcceptor::from_pem_files(&certificate, &key).unwrap();
    pair(&acceptor, &TlsConnector::new(Some(&authority_file)).unwrap());

    // The key of another certificate, and a key that is damaged, in every place that a parser may quote.
    std::fs::write(&key, authority.issue(HOST).key).unwrap();
    let other = acceptor.reload_pem_files(&certificate, &key).unwrap_err().to_string();
    assert!(other.contains("key.pem") && other.contains("not that of"), "{other}");
    for damaged in [
        identity.key.replace("PRIVATE KEY-----\n", "PRIVATE KEY-----\n!SECRET!"),
        identity.key.replace("-----END", "SECRET\n-----BEGIN"),
        "-----BEGIN SECRET".to_string(),
        "-----BEGIN PRIVATE KEY-----\nU0VDUkVU\n-----END PRIVATE KEY-----\n".to_string(),
    ] {
        std::fs::write(&key, &damaged).unwrap();
        let said = acceptor.reload_pem_files(&certificate, &key).expect_err(&damaged);
        assert!(said.to_string().contains("key.pem"), "{said}");
        assert!(!format!("{said} {said:?}").contains("SECRET"), "{said}");
        // A key in the place of a certificate is not repeated either.
        let said = TlsConnector::new(Some(&key)).unwrap_err();
        assert!(!format!("{said} {said:?}").contains("SECRET"), "{said}");
    }
    let missing = TlsConnector::new(Some(&folder.join("missing.pem"))).unwrap_err();
    assert!(missing.to_string().contains("missing.pem"), "{missing}");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn an_older_form_of_the_key_is_read() {
    let identity = Authority::new("ract test authority").issue(HOST);
    let der = rustls::pki_types::PrivatePkcs8KeyDer::from_pem_slice(identity.key.as_bytes()).unwrap();
    // PKCS#8 of a P-384 key is 27 bytes about the algorithm and then the SEC1 form.
    let sec1 = pem("EC PRIVATE KEY", &der.secret_pkcs8_der()[27..]);
    TlsAcceptor::from_pem(identity.certificate.as_bytes(), sec1.as_bytes()).unwrap();
}

/// PEM with the DER in base64, on one line.
fn pem(label: &str, der: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for group in der.chunks(3) {
        let bits = group.iter().fold(0u32, |bits, byte| bits << 8 | u32::from(*byte)) << (8 * (3 - group.len()));
        for i in 0..4 {
            let digit = DIGITS[(bits >> (18 - 6 * i) & 63) as usize];
            text.push(if i <= group.len() { char::from(digit) } else { '=' });
        }
    }
    format!("-----BEGIN {label}-----\n{text}\n-----END {label}-----\n")
}

#[test]
fn a_link_may_be_moved_to_another_thread_and_an_acceptor_shared() {
    fn sent<T: Send>() {}
    fn shared<T: Send + Sync>() {}
    sent::<Link>();
    shared::<TlsAcceptor>();
    shared::<TlsConnector>();
}

/// A `Waiter` looks at the socket alone, so nothing may be left behind in the TLS library when it sleeps: neither what it
/// has decrypted nor what the socket had no room for.
#[test]
fn both_ends_may_sleep_until_the_socket_has_something() {
    const ROUNDS: usize = 12;
    let (server, client) = any_pair();
    // Small ones, and ones that fill the socket. A server takes only small ones.
    let run = |mut link: Link, large: usize, theirs: usize| {
        let size = move |round: usize, large: usize| if round % 3 == 2 { large } else { 1 + round };
        move || {
            let waiter = Waiter::new().unwrap();
            let began = Instant::now();
            for round in 0..ROUNDS {
                link.queue(vec![round as u8; size(round, large)]);
                let mut got = false;
                while !got || !link.is_idle() {
                    link.service().unwrap();
                    if !got {
                        if let Some(bytes) = link.recv().unwrap() {
                            assert!(bytes.len() == size(round, theirs) && bytes.iter().all(|byte| *byte == round as u8));
                            got = true;
                            continue;
                        }
                    }
                    if !got || !link.is_idle() {
                        waiter.wait(Some((&link, !got)), PATIENCE);
                    }
                    assert!(began.elapsed() < PATIENCE, "asleep in round {round}");
                }
            }
            link
        }
    };
    let (large, small) = (6 << 20, MAX_CLIENT_MESSAGE_BYTES);
    let (server, client) = (thread::spawn(run(server, large, small)), thread::spawn(run(client, small, large)));
    drop((server.join().unwrap(), client.join().unwrap()));
}
