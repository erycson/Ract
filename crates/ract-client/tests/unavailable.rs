//! A client told that a file is unavailable gives up on it. The server here is a stand-in that sends the messages by hand.

use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::{Assets, Client};
use ract_net::Link;
use ract_remote::{decode, encode, ClientMsg, PointerMode, Resume, ServerMsg, Token, Via, TOKEN_BYTES};

fn recv(link: &mut Link) -> ClientMsg {
    loop {
        link.service().expect("the connection");
        if let Some(bytes) = link.recv().expect("the connection") {
            return decode(&bytes).expect("a message");
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn send(link: &mut Link, msg: ServerMsg) {
    link.queue(encode(&msg).expect("a message"));
    link.service().expect("the connection");
}

#[test]
fn an_unavailable_file_no_longer_holds_back_what_follows_it() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("a client");
        let mut link = Link::accept(stream).expect("a handshake");
        recv(&mut link);
        let token = Token(vec![1; TOKEN_BYTES]);
        send(&mut link, ServerMsg::Welcome { token, resume: Resume::New, input_seq: 0, pointer: PointerMode::Events });
        send(&mut link, ServerMsg::FontRef { path: "fonts/gone.woff2".to_string(), digest: [7; 32], via: Via::Local });
        send(&mut link, ServerMsg::Font { data: vec![2] });
        loop {
            if let ClientMsg::Want { digest } = recv(&mut link) {
                send(&mut link, ServerMsg::AssetUnavailable { digest, reason: "gone".to_string() });
            }
        }
    });

    let assets = Assets { dir: None, hosts: Vec::new() };
    let mut client = Client::connect_with(addr, 400, 300, 1.0, assets).expect("a connection");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut fonts = Vec::new();
    while fonts.is_empty() {
        client.poll().expect("the poll");
        fonts = client.mirror_mut().take_fonts();
        assert!(Instant::now() < deadline, "the client still waits for the unavailable file");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(fonts, vec![vec![2]]);
    assert!(client.mirror().needs().is_empty());
}
