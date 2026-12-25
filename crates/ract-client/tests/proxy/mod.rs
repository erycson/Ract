//! A TCP proxy that a test can break: `Freeze` holds the bytes both ways (the connection stays open and silent), `Refuse`
//! closes each new connection at once, `LoseUp` and `LoseDown` throw away the bytes of one way, and `cut` closes the live ones.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Forward,
    Freeze,
    Refuse,
    // Not every test program that has a proxy loses bytes.
    #[allow(dead_code)]
    LoseUp,
    #[allow(dead_code)]
    LoseDown,
}

/// A TCP relay between the client and the server.
pub struct Proxy {
    pub addr: SocketAddr,
    mode: Arc<Mutex<Mode>>,
    /// The client's side of every live connection, so that `cut` can close them.
    live: Arc<Mutex<Vec<TcpStream>>>,
}

impl Proxy {
    pub fn start(upstream: SocketAddr) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
        let addr = listener.local_addr().expect("the listener's address");
        let mode = Arc::new(Mutex::new(Mode::Forward));
        let live = Arc::new(Mutex::new(Vec::new()));
        let (mode_for_accept, live_for_accept) = (Arc::clone(&mode), Arc::clone(&live));
        thread::spawn(move || {
            for client in listener.incoming().flatten() {
                if current(&mode_for_accept) == Mode::Refuse {
                    // Closed at once: the client's handshake fails.
                    continue;
                }
                let Ok(server) = TcpStream::connect(upstream) else {
                    continue;
                };
                let (Ok(keep), Ok(to_client), Ok(to_server)) = (client.try_clone(), client.try_clone(), server.try_clone())
                else {
                    continue;
                };
                live_for_accept.lock().unwrap_or_else(|e| e.into_inner()).push(keep);
                let up = Arc::clone(&mode_for_accept);
                thread::spawn(move || pump(client, to_server, up, Mode::LoseUp));
                let down = Arc::clone(&mode_for_accept);
                thread::spawn(move || pump(server, to_client, down, Mode::LoseDown));
            }
        });
        Proxy { addr, mode, live }
    }

    pub fn set(&self, mode: Mode) {
        *self.mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    }

    /// Closes every live connection, as a cable pulled out would.
    pub fn cut(&self) {
        for stream in self.live.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

fn current(mode: &Mutex<Mode>) -> Mode {
    *mode.lock().unwrap_or_else(|e| e.into_inner())
}

/// Copies bytes from one socket to the other, holding them while the mode is `Freeze`. When either side ends, both close.
fn pump(mut from: TcpStream, mut to: TcpStream, mode: Arc<Mutex<Mode>>, lost: Mode) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        while current(&mode) == Mode::Freeze {
            thread::sleep(Duration::from_millis(5));
        }
        if current(&mode) == lost {
            continue;
        }
        if to.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
}
