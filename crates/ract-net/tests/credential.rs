//! The credential in the client's handshake, and what a client without the right one gets.

mod certs;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ract_net::{Endpoint, Link, NetError, TlsAcceptor, TlsConnector, Verdict};

const SECRET: &str = "a-secret-of-the-test";

type Accepted = Result<(Link, String), NetError>;

/// A server that takes one connection, and knows one credential.
fn server(tls: Option<TlsAcceptor>) -> (SocketAddr, JoinHandle<Accepted>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        Link::accept_verified(stream, tls.as_ref(), deadline, |given| match given {
            Some(SECRET) => Verdict::User("ana".to_string()),
            Some("nobody-can-tell") => Verdict::Unavailable,
            _ => Verdict::Nobody,
        })
    });
    (addr, accepted)
}

/// The status line of the answer to a request with `headers`, and what the server made of it.
fn answer(headers: &str) -> (String, Accepted) {
    let (addr, accepted) = server(None);
    let mut stream = TcpStream::connect(addr).unwrap();
    let request = format!(
        "GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{headers}\r\n"
    );
    // The server may stop reading a request that is too long.
    let _ = stream.write_all(request.as_bytes());
    let accepted = accepted.join().unwrap();
    let mut answer = [0; 256];
    let read = stream.read(&mut answer).unwrap_or(0);
    (String::from_utf8_lossy(&answer[..read]).into_owned(), accepted)
}

#[test]
fn the_right_credential_opens_a_connection_with_its_user() {
    let identity = certs::Authority::new("ract test authority").issue("127.0.0.1");
    let acceptor = TlsAcceptor::from_pem(identity.certificate.as_bytes(), identity.key.as_bytes()).unwrap();
    let connector = TlsConnector::pinned(acceptor.fingerprint()).unwrap();
    for (scheme, tls) in [("ws", None), ("wss", Some(acceptor))] {
        let (addr, accepted) = server(tls);
        let endpoint: Endpoint = format!("{scheme}://{addr}").parse().unwrap();
        let bearer = format!("Bearer {SECRET}");
        Link::connect_with(&endpoint, Some(&connector), &[("Authorization", &bearer)]).unwrap();
        assert_eq!(accepted.join().unwrap().unwrap().1, "ana");
    }
}

#[test]
fn both_sides_are_told_of_a_credential_that_is_missing_or_wrong() {
    for headers in [&[][..], &[("Authorization", "Bearer another")][..]] {
        let (addr, accepted) = server(None);
        let error = Link::connect_with(&addr.into(), None, headers).err().expect("a refused client");
        assert!(matches!(error, NetError::Unauthorized), "{error:?}");
        assert!(matches!(accepted.join().unwrap(), Err(NetError::Unauthorized)));
    }
}

#[test]
fn a_credential_that_cannot_be_checked_now_is_not_a_wrong_one() {
    let (addr, accepted) = server(None);
    let headers = [("Authorization", "Bearer nobody-can-tell")];
    let error = Link::connect_with(&addr.into(), None, &headers).err().expect("no connection");
    assert!(matches!(error, NetError::Unavailable), "{error:?}");
    assert!(matches!(accepted.join().unwrap(), Err(NetError::Unavailable)));
    let (status, _) = answer("Authorization: Bearer nobody-can-tell\r\n");
    assert!(status.starts_with("HTTP/1.1 503"), "{status}");
}

#[test]
fn the_answer_is_401_unless_there_is_one_bearer_credential_and_it_is_right() {
    let right = format!("Authorization: bearer {SECRET}\r\n");
    let (status, accepted) = answer(&right);
    assert!(status.starts_with("HTTP/1.1 101"), "{status}");
    assert!(accepted.is_ok());

    let basic = format!("Authorization: Basic {SECRET}\r\n");
    let bare = format!("Authorization: {SECRET}\r\n");
    let longer = format!("Authorization: Bearer {SECRET}x\r\n");
    let twice = format!("{right}{right}");
    for headers in ["", "Authorization: Bearer\r\n", "Authorization: Bearer \u{e9}\r\n", &basic, &bare, &longer, &twice] {
        let (status, accepted) = answer(headers);
        assert!(status.starts_with("HTTP/1.1 401"), "{headers:?}: {status}");
        assert!(status.to_ascii_lowercase().contains("www-authenticate: bearer"), "{status}");
        assert!(matches!(accepted, Err(NetError::Unauthorized)), "{headers:?}");
    }
    // A web page is refused as one, whatever it knows.
    let (status, accepted) = answer(&format!("Origin: http://127.0.0.1\r\n{right}"));
    assert!(status.starts_with("HTTP/1.1 403"), "{status}");
    assert!(accepted.is_err());
}

#[test]
fn a_request_that_is_too_long_is_dropped() {
    let long = format!("Authorization: Bearer {}\r\n", "x".repeat(80 * 1024));
    let (_, accepted) = answer(&long);
    assert!(matches!(accepted, Err(NetError::Handshake(_))), "{:?}", accepted.err());
}

#[test]
fn a_value_that_cannot_be_sent_is_not_in_the_error() {
    let endpoint: Endpoint = "127.0.0.1:1".parse().unwrap();
    let error = Link::connect_with(&endpoint, None, &[("Authorization", "Bearer hush\n")]).err().unwrap();
    assert!(matches!(&error, NetError::Handshake(_)), "{error:?}");
    assert!(!format!("{error:?} {error}").contains("hush"));
}
