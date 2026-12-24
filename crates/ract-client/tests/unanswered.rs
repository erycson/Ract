//! A server that says nothing for a while, on a connection that stays open. The server here is a stand-in.

use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::{Client, ConnState};
use ract_net::Link;
use ract_remote::{encode, PointerMode, Resume, ServerMsg, Token, TOKEN_BYTES};

#[test]
fn a_server_that_is_quiet_for_a_few_seconds_is_warned_of_and_kept() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let wake = Arc::new(AtomicBool::new(false));
    let awake = Arc::clone(&wake);
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("a client");
        let mut link = Link::accept(stream).expect("a handshake");
        while link.recv().expect("a hello").is_none() {
            thread::sleep(Duration::from_millis(1));
        }
        let token = Token(vec![1; TOKEN_BYTES]);
        let welcome = ServerMsg::Welcome { token, resume: Resume::New, input_seq: 0, pointer: PointerMode::Events };
        link.queue(encode(&welcome).expect("a welcome"));
        link.service().expect("the connection");
        // Nothing is read, so no ping is answered, as when the app is busy.
        while !awake.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
        while link.service().is_ok() && link.recv().is_ok() {
            thread::sleep(Duration::from_millis(1));
        }
    });

    let mut client = Client::connect(addr, 400, 300, 1.0).expect("a connection");
    let quiet = Instant::now() + Duration::from_millis(6500);
    while Instant::now() < quiet {
        client.poll().expect("the poll");
        assert_ne!(client.state(), ConnState::Reconnecting, "the connection was given up");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(!client.overlay(400.0, 300.0).is_empty(), "nothing tells that the server does not answer");

    wake.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(5);
    while client.state() != ConnState::Online {
        client.poll().expect("the poll");
        assert!(Instant::now() < deadline, "the warning stayed");
        thread::sleep(Duration::from_millis(1));
    }
}
