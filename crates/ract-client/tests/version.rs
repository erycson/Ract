//! A server that runs another protocol version refuses the client: the client's connect fails naming both versions, and the
//! client does not try again.

use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::Client;
use ract_net::Link;
use ract_remote::{decode, version_refusal, ClientMsg, PROTOCOL_VERSION};

#[test]
fn a_server_of_another_version_refuses_the_client_for_good() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    let server_version = PROTOCOL_VERSION + 1;
    let accepted = Arc::new(AtomicUsize::new(0));
    let version_seen = Arc::new(AtomicU32::new(0));
    let (accepted_by_server, version_by_server) = (Arc::clone(&accepted), Arc::clone(&version_seen));
    thread::spawn(move || {
        // A server that refuses every connection, with its own version.
        for stream in listener.incoming().flatten() {
            accepted_by_server.fetch_add(1, Ordering::SeqCst);
            let Ok(mut link) = Link::accept(stream) else {
                continue;
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                let _ = link.service();
                match link.recv() {
                    Ok(Some(bytes)) => {
                        if let Ok(ClientMsg::Hello { version, .. }) = decode(&bytes) {
                            version_by_server.store(version, Ordering::SeqCst);
                        }
                        let _ = link.refuse(&version_refusal(server_version));
                        break;
                    }
                    Ok(None) => thread::sleep(Duration::from_millis(1)),
                    Err(_) => break,
                }
            }
        }
    });

    let error = Client::connect(addr, 400, 300, 1.0).err().expect("a refused client connects");
    assert_eq!(error, format!("versão incompatível: cliente {PROTOCOL_VERSION}, servidor {server_version}"));
    assert_eq!(version_seen.load(Ordering::SeqCst), PROTOCOL_VERSION, "the client's hello names its own version");

    // No retry: the refusal is final, so no second connection comes.
    thread::sleep(Duration::from_millis(600));
    assert_eq!(accepted.load(Ordering::SeqCst), 1, "the refused client tried again");
}
