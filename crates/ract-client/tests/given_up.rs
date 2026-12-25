//! A server that takes the client's hello and never answers it. The server here is a stand-in.

use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::{Client, ClientOptions};
use ract_net::Link;

#[test]
fn a_client_that_gives_up_a_session_that_was_being_made_does_not_ask_again_at_once() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let (tell, hellos) = mpsc::channel();
    thread::spawn(move || loop {
        let (stream, _) = listener.accept().expect("a client");
        let mut link = Link::accept(stream).expect("a handshake");
        while link.recv().expect("a hello").is_none() {
            thread::sleep(Duration::from_millis(1));
        }
        if tell.send(Instant::now()).is_err() {
            return;
        }
        // Until the client gives up.
        while link.recv().is_ok() {
            thread::sleep(Duration::from_millis(1));
        }
    });

    let options = ClientOptions {
        attempt_timeout: Duration::from_millis(200),
        backoff: Duration::from_millis(1),
        backoff_max: Duration::from_secs(4),
        ..ClientOptions::default()
    };
    let mut client = Client::start(addr, 400, 300, 1.0, options);
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut asked = Vec::new();
    while asked.len() < 3 {
        client.poll().expect("the poll");
        asked.extend(hellos.try_iter());
        assert!(Instant::now() < deadline, "asked {} times", asked.len());
        thread::sleep(Duration::from_millis(1));
    }
    // From half a second to one, and then twice that, besides the 200 ms for which the client waited for an answer.
    let (first, second) = (asked[1] - asked[0], asked[2] - asked[1]);
    assert!(first > Duration::from_millis(500), "asked again after {first:?}");
    assert!(second > Duration::from_secs(1), "asked again after {second:?}");
}
