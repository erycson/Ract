//! How many files the client fetches at one time. The server here is a stand-in that names them by hand.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::{Assets, Client};
use ract_net::Link;
use ract_remote::{encode, PointerMode, Resume, ServerMsg, Token, Via, TOKEN_BYTES};

const FILES: u8 = 16;

#[derive(Default)]
struct Requests {
    open: AtomicUsize,
    most: AtomicUsize,
    total: AtomicUsize,
}

#[test]
fn many_files_are_fetched_a_few_at_a_time() {
    let web = TcpListener::bind("127.0.0.1:0").expect("a localhost port");
    let host = web.local_addr().expect("the responder's address");
    let requests = Arc::new(Requests::default());
    let counted = Arc::clone(&requests);
    thread::spawn(move || {
        for mut stream in web.incoming().flatten() {
            let counted = Arc::clone(&counted);
            thread::spawn(move || {
                let _ = stream.read(&mut [0; 4096]);
                let open = counted.open.fetch_add(1, Ordering::SeqCst) + 1;
                counted.most.fetch_max(open, Ordering::SeqCst);
                // Long enough that requests the client makes together are open together.
                thread::sleep(Duration::from_millis(100));
                counted.open.fetch_sub(1, Ordering::SeqCst);
                counted.total.fetch_add(1, Ordering::SeqCst);
                let _ = stream.write_all(b"HTTP/1.1 404 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            });
        }
    });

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
        for n in 0..FILES {
            let via = Via::Url(format!("http://{host}"));
            let font = ServerMsg::FontRef { path: format!("fonts/{n}.woff2"), digest: [n; 32], via };
            link.queue(encode(&font).expect("a reference"));
        }
        // Reads until the client leaves, so that it is heard and its pings are answered.
        while link.service().is_ok() && link.recv().is_ok() {
            thread::sleep(Duration::from_millis(1));
        }
    });

    let assets = Assets { dir: None, hosts: vec![host.to_string()] };
    let mut client = Client::connect_with(addr, 400, 300, 1.0, assets).expect("a connection");
    let deadline = Instant::now() + Duration::from_secs(20);
    while requests.total.load(Ordering::SeqCst) < usize::from(FILES) {
        client.poll().expect("the poll");
        assert!(Instant::now() < deadline, "not every file was requested");
        thread::sleep(Duration::from_millis(1));
    }
    let most = requests.most.load(Ordering::SeqCst);
    assert!((2..=4).contains(&most), "{most} requests were open at once");
}
