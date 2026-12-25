//! What TLS costs a link, on loopback: `cargo run --release -p ract-net --example measure`.
//!
//! With no argument, prints the time of a connection and the throughput, with and without TLS. `idle <connections>
//! [tls]` makes that many connections to a second process, prints the ids of both, and waits for the end of its input, so
//! that their memory can be read from outside.

#[path = "../tests/certs/mod.rs"]
mod certs;

use std::io::Read;
use std::net::{SocketAddr, TcpListener};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use certs::Authority;
use ract_net::{Endpoint, Link, TlsAcceptor, TlsConnector};

const PATIENCE: Duration = Duration::from_secs(10);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let authority = Authority::new("ract measure authority");
    let identity = authority.issue("127.0.0.1");
    let acceptor = TlsAcceptor::from_pem(identity.certificate.as_bytes(), identity.key.as_bytes()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    match args.first().map(String::as_str) {
        None => {
            let verified = TlsConnector::with_authorities_pem(authority.pem.as_bytes()).unwrap();
            let pinned = TlsConnector::pinned(acceptor.fingerprint()).unwrap();
            let ways = [("ws", None), ("wss, verified", Some(&verified)), ("wss, pinned", Some(&pinned))];
            for (name, connector) in ways {
                connections(name, &listener, connector.map(|connector| (&acceptor, connector)));
            }
            for (name, connector) in &ways[..2] {
                for size in [16 << 10, 1 << 20] {
                    throughput(name, &listener, connector.map(|connector| (&acceptor, connector)), size);
                }
            }
        }
        Some("idle") => {
            let count: usize = args[1].parse().unwrap();
            let tls = (args.get(2).map(String::as_str) == Some("tls")).then_some(&acceptor);
            let pin = tls.map(|tls| tls.fingerprint().to_string()).unwrap_or_default();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["dial", &addr.to_string(), &count.to_string(), &pin])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let links: Vec<Link> = (0..count).map(|_| accept(&listener, tls)).collect();
            println!("{} links; server is {}, client is {}", links.len(), std::process::id(), child.id());
            wait_for_the_end();
            drop(child.stdin.take());
            child.wait().unwrap();
        }
        Some("dial") => {
            let addr: SocketAddr = args[1].parse().unwrap();
            let pinned = (!args[3].is_empty()).then(|| TlsConnector::pinned(args[3].parse().unwrap()).unwrap());
            let links: Vec<Link> = (0..args[2].parse().unwrap()).map(|_| connect(addr, pinned.as_ref())).collect();
            wait_for_the_end();
            drop(links);
        }
        Some(other) => panic!("{other} is not something to measure"),
    }
}

fn wait_for_the_end() {
    let _ = std::io::stdin().read(&mut [0]);
}

fn accept(listener: &TcpListener, tls: Option<&TlsAcceptor>) -> Link {
    Link::accept_with(listener.accept().unwrap().0, tls, Instant::now() + PATIENCE).unwrap()
}

fn connect(addr: SocketAddr, tls: Option<&TlsConnector>) -> Link {
    let scheme = if tls.is_some() { "wss" } else { "ws" };
    let endpoint: Endpoint = format!("{scheme}://{addr}").parse().unwrap();
    Link::connect_to(&endpoint, tls).unwrap()
}

type Tls<'a> = Option<(&'a TlsAcceptor, &'a TlsConnector)>;

/// The time from the start of the TCP connection to a link that is ready, seen by the client.
fn connections(name: &str, listener: &TcpListener, tls: Tls) {
    const COUNT: usize = 300;
    let addr = listener.local_addr().unwrap();
    let mut times: Vec<Duration> = thread::scope(|scope| {
        scope.spawn(|| (0..COUNT).for_each(|_| drop(accept(listener, tls.map(|tls| tls.0)))));
        (0..COUNT)
            .map(|_| {
                let start = Instant::now();
                let _link = connect(addr, tls.map(|tls| tls.1));
                start.elapsed()
            })
            .collect()
    });
    times.sort();
    println!("connect  {name:<14} median {:>9.2?}  p95 {:>9.2?}", times[COUNT / 2], times[COUNT * 95 / 100]);
}

/// Messages from the server to the client, one after the other.
fn throughput(name: &str, listener: &TcpListener, tls: Tls, size: usize) {
    const TOTAL: usize = 1 << 30;
    let addr = listener.local_addr().unwrap();
    let count = TOTAL / size;
    thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut link = accept(listener, tls.map(|tls| tls.0));
            for _ in 0..count {
                link.queue(vec![7; size]);
                while !link.is_idle() {
                    link.service().unwrap();
                    thread::yield_now();
                }
            }
            link
        });
        let mut link = connect(addr, tls.map(|tls| tls.1));
        let start = Instant::now();
        let mut got = 0;
        while got < count {
            match link.recv().unwrap() {
                Some(message) => {
                    assert_eq!(message.len(), size);
                    got += 1;
                }
                None => thread::yield_now(),
            }
        }
        let rate = TOTAL as f64 / 1e6 / start.elapsed().as_secs_f64();
        println!("transfer {name:<14} {:>4} KiB messages  {rate:>6.0} MB/s", size >> 10);
        drop(server.join().unwrap());
    });
}
