//! How many files the client asks the server for at one time. The server here is a stand-in that names them by hand.

use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::Client;
use ract_net::Link;
use ract_remote::{decode, encode, ClientMsg, PointerMode, Resume, ServerMsg, Token, Via, TOKEN_BYTES};

const FILES: u32 = 1500;
const MOST: u32 = 64;

fn digest(n: u32) -> [u8; 32] {
    let mut digest = [0; 32];
    digest[..4].copy_from_slice(&n.to_le_bytes());
    digest
}

/// The digests asked for that have arrived.
fn wants(link: &mut Link) -> Vec<[u8; 32]> {
    let mut found = Vec::new();
    link.service().expect("the connection");
    while let Some(bytes) = link.recv().expect("the connection") {
        if let ClientMsg::Want { digest } = decode(&bytes).expect("a message") {
            found.push(digest);
        }
    }
    found
}

#[test]
fn many_files_are_asked_for_a_few_at_a_time() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let (tell, told) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("a client");
        let mut link = Link::accept(stream).expect("a handshake");
        while link.recv().expect("a hello").is_none() {
            thread::sleep(Duration::from_millis(1));
        }
        let token = Token(vec![1; TOKEN_BYTES]);
        let welcome = ServerMsg::Welcome { token, resume: Resume::New, input_seq: 0, pointer: PointerMode::Events };
        link.queue(encode(&welcome).expect("a welcome"));
        for n in 0..FILES {
            let font = ServerMsg::FontRef { path: format!("fonts/{n}.woff2"), digest: digest(n), via: Via::Server };
            link.queue(encode(&font).expect("a reference"));
        }
        // Nothing is answered for a while, so what has arrived by then is what the client asks for at once.
        let mut asked = Vec::new();
        let quiet = Instant::now() + Duration::from_secs(1);
        while Instant::now() < quiet {
            asked.extend(wants(&mut link));
            thread::sleep(Duration::from_millis(1));
        }
        let at_once = asked.len();
        let mut answered = 0;
        let deadline = Instant::now() + Duration::from_secs(20);
        while answered < FILES as usize && Instant::now() < deadline {
            while answered < asked.len() {
                let refusal = ServerMsg::AssetUnavailable { digest: asked[answered], reason: "none".to_string() };
                link.queue(encode(&refusal).expect("an answer"));
                answered += 1;
            }
            asked.extend(wants(&mut link));
            thread::sleep(Duration::from_millis(1));
        }
        let _ = tell.send((at_once, answered));
        // Reads until the client leaves, so that it is heard and its pings are answered.
        while link.service().is_ok() && link.recv().is_ok() {
            thread::sleep(Duration::from_millis(1));
        }
    });

    let mut client = Client::connect(addr, 400, 300, 1.0).expect("a connection");
    let deadline = Instant::now() + Duration::from_secs(30);
    let (at_once, answered) = loop {
        client.poll().expect("the poll");
        if let Ok(result) = told.try_recv() {
            break result;
        }
        assert!(Instant::now() < deadline, "the stand-in server did not finish");
        thread::sleep(Duration::from_millis(1));
    };
    assert!((1..=MOST as usize).contains(&at_once), "{at_once} files were asked for at once");
    assert_eq!(answered, FILES as usize, "not every file was asked for");
}
