//! What the client does with a file it did not ask for. The server here is a stand-in that sends it by hand.

use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::Client;
use ract_net::Link;
use ract_remote::{encode, ChunkOf, PointerMode, Resume, ServerMsg, Token, TOKEN_BYTES};

/// The error the client's poll gives for `msg`, sent right after the welcome.
fn error_for(msg: ServerMsg) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("a client");
        let mut link = Link::accept(stream).expect("a handshake");
        while link.recv().expect("a hello").is_none() {
            thread::sleep(Duration::from_millis(1));
        }
        let token = Token(vec![1; TOKEN_BYTES]);
        let welcome = ServerMsg::Welcome { token, resume: Resume::New, input_seq: 0, pointer: PointerMode::Events };
        link.queue(encode(&welcome).expect("a welcome"));
        link.queue(encode(&msg).expect("a message"));
        while link.service().is_ok() && link.recv().is_ok() {
            thread::sleep(Duration::from_millis(1));
        }
    });
    let mut client = Client::start(addr, 400, 300, 1.0, Default::default());
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Err(e) = client.poll() {
            return e;
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("the client took a file it never asked for");
}

#[test]
fn a_file_nobody_asked_for_is_refused() {
    let error = error_for(ServerMsg::AssetBytes { digest: [3; 32], data: vec![1, 2, 3] });
    assert!(error.contains("not asked"), "{error}");
}

#[test]
fn a_piece_of_a_file_nobody_asked_for_is_refused_before_it_is_kept() {
    let error = error_for(ServerMsg::Chunk { of: ChunkOf::Asset([3; 32]), total: 1 << 20, data: vec![0; 16] });
    assert!(error.contains("not asked"), "{error}");
}
