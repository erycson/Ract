//! The transport of remote rendering: a WebSocket (RFC 6455) over TCP, synchronous, with no async runtime. The client's
//! handshake blocks, and the server's is polled against a deadline. Then the socket is nonblocking and carries the binary
//! messages of `ract_remote`.
//!
//! There is no TLS and no authentication here. The server binds loopback unless it is told otherwise (`ract-server`), and
//! the protocol is only safe for a peer on that same machine until those exist. A handshake that carries an `Origin`
//! header is refused, so a web page open in a browser cannot drive the server; the native client sends none.

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, ErrorKind};
use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use ract_remote::{MAX_CLIENT_MESSAGE_BYTES, MAX_MESSAGE_BYTES};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::header::ORIGIN;
use tungstenite::http::StatusCode;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tungstenite::{HandshakeError, Message, WebSocket};

mod wait;

pub use wait::{Waiter, Waker};

/// How long a handshake may take before it is abandoned.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How often each side pings the other, and how long a silent peer is waited for before the connection counts as dropped.
/// A dropped TCP connection is seen at once; this catches a peer that vanished without closing, such as a cable pulled or a
/// network that stops passing packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heartbeat {
    pub every: Duration,
    pub silence: Duration,
}

impl Default for Heartbeat {
    fn default() -> Self {
        Self { every: Duration::from_secs(1), silence: Duration::from_secs(5) }
    }
}

/// The limits of every connection: a message is at most `MAX_MESSAGE_BYTES`, and a write buffer holds one message and
/// its frame header, since a message is written only once the one before it has been flushed.
fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES))
        .max_write_buffer_size(2 * MAX_MESSAGE_BYTES)
}

#[derive(Debug)]
pub enum NetError {
    Io(io::Error),
    WebSocket(tungstenite::Error),
    Handshake(String),
    /// The peer closed the connection.
    Closed,
    /// The peer sent something other than a binary message.
    Protocol(String),
    /// The peer refused the connection, and gave its reason (see `Link::refuse`).
    Refused(String),
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetError::Io(e) => write!(f, "socket: {e}"),
            NetError::WebSocket(e) => write!(f, "websocket: {e}"),
            NetError::Handshake(e) => write!(f, "handshake: {e}"),
            NetError::Closed => write!(f, "the connection is closed"),
            NetError::Protocol(e) => write!(f, "protocol: {e}"),
            NetError::Refused(reason) => write!(f, "refused: {reason}"),
        }
    }
}

impl std::error::Error for NetError {}

impl From<io::Error> for NetError {
    fn from(e: io::Error) -> Self {
        NetError::Io(e)
    }
}

impl From<tungstenite::Error> for NetError {
    fn from(e: tungstenite::Error) -> Self {
        match e {
            tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => NetError::Closed,
            // A message over the size limit: the peer's doing, not the network's.
            tungstenite::Error::Capacity(e) => NetError::Protocol(e.to_string()),
            other => NetError::WebSocket(other),
        }
    }
}

fn is_would_block(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if io.kind() == ErrorKind::WouldBlock)
}

/// One WebSocket connection, nonblocking after its handshake. Messages are queued with `queue`, written by `service`, and
/// read by `recv`. Neither blocks.
pub struct Link {
    ws: WebSocket<TcpStream>,
    outbox: VecDeque<Vec<u8>>,
    /// Whether the library holds bytes of the last message written that the socket has not taken yet.
    in_flight: bool,
    /// Whether the last flush left bytes the socket had no room for, and whether the last read found nothing more. A
    /// `Waiter` waits for either to change.
    blocked: bool,
    drained: bool,
    /// When anything last arrived from the peer: a message, a ping or a pong.
    heard: Instant,
    /// When this side last sent a ping.
    pinged: Instant,
}

impl Link {
    /// Connects to a server at `addr` and does the handshake.
    pub fn connect(addr: SocketAddr) -> Result<Self, NetError> {
        let stream = TcpStream::connect_timeout(&addr, HANDSHAKE_TIMEOUT)?;
        prepare(&stream)?;
        let (ws, _response) = tungstenite::client::client_with_config(format!("ws://{addr}/"), stream, Some(config()))
            .map_err(|e| NetError::Handshake(e.to_string()))?;
        Self::finish(ws)
    }

    /// Does the server's side of the handshake on an accepted connection, within `HANDSHAKE_TIMEOUT`. See `accept_by`.
    pub fn accept(stream: TcpStream) -> Result<Self, NetError> {
        Self::accept_by(stream, Instant::now() + HANDSHAKE_TIMEOUT)
    }

    /// Does the server's side of the handshake on an accepted connection, which must be done by `deadline`. The deadline is
    /// total: a peer that sends its bytes one at a time is dropped at it, as one that sends nothing is. A handshake with an
    /// `Origin` header is refused with 403: a browser always sends one, and a web page must not reach the app through a socket
    /// on this machine.
    pub fn accept_by(stream: TcpStream, deadline: Instant) -> Result<Self, NetError> {
        stream.set_nodelay(true)?;
        // Nonblocking, so that the handshake returns whenever the peer has nothing more yet, and the deadline is checked then.
        stream.set_nonblocking(true)?;
        let refuse_origin = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
            if request.headers().contains_key(ORIGIN) {
                let mut refused = ErrorResponse::new(Some("an Origin header is refused".to_string()));
                *refused.status_mut() = StatusCode::FORBIDDEN;
                return Err(refused);
            }
            Ok(response)
        };
        // A client's messages are small, so one is not buffered past that.
        let taken = config().max_message_size(Some(MAX_CLIENT_MESSAGE_BYTES)).max_frame_size(Some(MAX_CLIENT_MESSAGE_BYTES));
        let mut result = tungstenite::accept_hdr_with_config(stream, refuse_origin, Some(taken));
        loop {
            match result {
                Ok(ws) => return Self::finish(ws),
                Err(HandshakeError::Interrupted(pending)) => {
                    if Instant::now() >= deadline {
                        return Err(NetError::Handshake("not done in time".to_string()));
                    }
                    thread::sleep(Duration::from_millis(1));
                    result = pending.handshake();
                }
                Err(HandshakeError::Failure(e)) => return Err(NetError::Handshake(e.to_string())),
            }
        }
    }

    fn finish(mut ws: WebSocket<TcpStream>) -> Result<Self, NetError> {
        let stream = ws.get_mut();
        stream.set_read_timeout(None)?;
        stream.set_write_timeout(None)?;
        stream.set_nonblocking(true)?;
        let now = Instant::now();
        Ok(Self { ws, outbox: VecDeque::new(), in_flight: false, blocked: false, drained: false, heard: now, pinged: now })
    }

    /// How long the peer has been silent: since its last message, ping or pong.
    pub fn silent_for(&self) -> Duration {
        self.heard.elapsed()
    }

    /// How long until `keep_alive` has a ping to send, or the peer has been silent for as long as it may. A peer that is
    /// not being read (`reading` is false) is not silent.
    pub fn next_beat(&self, heartbeat: Heartbeat, reading: bool) -> Duration {
        let ping = heartbeat.every.saturating_sub(self.pinged.elapsed());
        if reading { ping.min(heartbeat.silence.saturating_sub(self.heard.elapsed())) } else { ping }
    }

    /// Sends a ping if one is due under `heartbeat`. The peer's library answers it with a pong, which counts as the peer being
    /// heard. A ping that does not fit the library's write buffer is skipped: the next one will do.
    pub fn keep_alive(&mut self, heartbeat: Heartbeat) -> Result<(), NetError> {
        if self.pinged.elapsed() < heartbeat.every {
            return Ok(());
        }
        self.pinged = Instant::now();
        match self.ws.write(Message::Ping(Vec::new().into())) {
            Ok(()) => {}
            Err(tungstenite::Error::WriteBufferFull(_)) => return Ok(()),
            // Over its write buffer the library writes to the socket at once. A full socket says so, with the frame already
            // queued: a slow peer, not a failed connection.
            Err(e) if is_would_block(&e) => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        // `write` only buffers the frame. Flushing sends it now, rather than at the next `service`; a full socket keeps it for
        // the next flush.
        self.flush().map(|_| ())
    }

    /// Writes what the library holds. False when the socket has no room for all of it.
    fn flush(&mut self) -> Result<bool, NetError> {
        self.blocked = match self.ws.flush() {
            Ok(()) => false,
            Err(e) if is_would_block(&e) => true,
            Err(e) => return Err(e.into()),
        };
        Ok(!self.blocked)
    }

    /// Queues one binary message. It goes out on the next `service` calls, one message at a time.
    pub fn queue(&mut self, bytes: Vec<u8>) {
        self.outbox.push_back(bytes);
    }

    /// Whether everything queued has been taken by the socket. A sender that wants a new message out waits for this, so
    /// that a slow peer makes the sender skip work rather than queue it.
    pub fn is_idle(&self) -> bool {
        self.outbox.is_empty() && !self.in_flight
    }

    /// Writes queued messages as far as the socket takes them, without blocking. It also sends any pong the library owes.
    pub fn service(&mut self) -> Result<(), NetError> {
        loop {
            if !self.flush()? {
                return Ok(());
            }
            self.in_flight = false;
            let Some(bytes) = self.outbox.pop_front() else {
                return Ok(());
            };
            match self.ws.write(Message::Binary(bytes.into())) {
                Ok(()) => {}
                // The frame is already in the library's buffer; the flush above finishes it.
                Err(e) if is_would_block(&e) => {}
                Err(e) => return Err(e.into()),
            }
            self.in_flight = true;
        }
    }

    /// Refuses the connection: a close frame with `reason` goes out, and the call waits for the socket to take it, for at most
    /// `HANDSHAKE_TIMEOUT`. The peer's `recv` reports the reason as `NetError::Refused`.
    pub fn refuse(&mut self, reason: &str) -> Result<(), NetError> {
        let frame = CloseFrame { code: CloseCode::Policy, reason: reason.into() };
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        let mut sent = self.ws.close(Some(frame));
        loop {
            match sent {
                Ok(()) => return Ok(()),
                Err(e) if is_would_block(&e) && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1));
                    sent = self.ws.flush();
                }
                // The peer is too slow to take the frame: the connection is dropped anyway, so this is as far as it goes.
                Err(e) if is_would_block(&e) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// The next binary message, or `None` if none has arrived yet. Pings are answered by the library, and one call takes no
    /// more than one of them, so a peer that floods them does not keep the caller here. A close from the peer
    /// is `NetError::Closed`, a close with a refusal's reason is `NetError::Refused`, and any text message is a protocol error.
    pub fn recv(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        let read = self.ws.read();
        self.drained = matches!(&read, Err(e) if is_would_block(e));
        match read {
            Ok(Message::Binary(bytes)) => {
                self.heard = Instant::now();
                return Ok(Some(bytes.into()));
            }
            Ok(Message::Text(_)) => return Err(NetError::Protocol("a text message".to_string())),
            Ok(Message::Close(Some(frame))) if frame.code == CloseCode::Policy => {
                return Err(NetError::Refused(frame.reason.to_string()));
            }
            Ok(Message::Close(_)) => return Err(NetError::Closed),
            Ok(_) => {
                // A ping, or a pong answering ours: the peer is there.
                self.heard = Instant::now();
                return Ok(None);
            }
            Err(e) if is_would_block(&e) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
}

fn prepare(stream: &TcpStream) -> Result<(), NetError> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    /// Polls until `recv` yields a message, or fails after a few seconds.
    fn recv_wait(link: &mut Link) -> Vec<u8> {
        for _ in 0..5000 {
            if let Some(bytes) = link.recv().unwrap() {
                return bytes;
            }
            thread::sleep(Duration::from_millis(1));
        }
        panic!("no message arrived");
    }

    #[test]
    fn messages_cross_a_loopback_connection_in_both_directions() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut link = Link::connect(addr).unwrap();
            link.queue(b"hello".to_vec());
            link.queue(b"second".to_vec());
            while !link.is_idle() {
                link.service().unwrap();
                thread::sleep(Duration::from_millis(1));
            }
            recv_wait(&mut link)
        });

        let (stream, _) = listener.accept().unwrap();
        let mut server = Link::accept(stream).unwrap();
        assert_eq!(recv_wait(&mut server), b"hello");
        assert_eq!(recv_wait(&mut server), b"second");
        server.queue(b"back".to_vec());
        while !server.is_idle() {
            server.service().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(client.join().unwrap(), b"back");
    }

    #[test]
    fn a_closed_peer_is_reported_as_closed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let _link = Link::connect(addr).unwrap();
        });
        let (stream, _) = listener.accept().unwrap();
        let mut server = Link::accept(stream).unwrap();
        client.join().unwrap();
        let mut result = Ok(None);
        for _ in 0..5000 {
            result = server.recv();
            if !matches!(result, Ok(None)) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        // A peer that drops the socket without a close frame may show up as a protocol error or as `Closed`.
        assert!(result.is_err(), "got {result:?}");
    }

    #[test]
    fn a_handshake_with_an_origin_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // What a web page does: the browser sends an Origin header on the handshake.
        let page = thread::spawn(move || {
            let stream = TcpStream::connect(addr).unwrap();
            let uri: tungstenite::http::Uri = format!("ws://{addr}/").parse().unwrap();
            let request = tungstenite::ClientRequestBuilder::new(uri).with_header("Origin", "http://page.example");
            tungstenite::client::client_with_config(request, stream, None).is_err()
        });
        let (stream, _) = listener.accept().unwrap();
        let refused = match Link::accept(stream) {
            Ok(_) => panic!("a handshake with an Origin header was served"),
            Err(e) => e.to_string(),
        };
        assert!(refused.contains("403"), "refused, but not with 403: {refused}");
        assert!(page.join().unwrap(), "the client that sent an Origin header was not refused");
    }

    #[test]
    fn a_handshake_without_an_origin_is_served() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // The native client sends no Origin header.
        let native = thread::spawn(move || Link::connect(addr).is_ok());
        let (stream, _) = listener.accept().unwrap();
        assert!(Link::accept(stream).is_ok(), "a handshake without an Origin header was refused");
        assert!(native.join().unwrap(), "the native client was refused");
    }

    #[test]
    fn a_ping_is_answered_and_the_peer_counts_as_heard() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || Link::connect(addr).unwrap());
        let (stream, _) = listener.accept().unwrap();
        let mut server = Link::accept(stream).unwrap();
        let mut client = client.join().unwrap();

        thread::sleep(Duration::from_millis(100));
        assert!(server.silent_for() >= Duration::from_millis(100), "a silent peer is not silent");
        client.keep_alive(Heartbeat { every: Duration::ZERO, silence: Duration::from_secs(5) }).unwrap();
        for _ in 0..5000 {
            server.recv().unwrap();
            if server.silent_for() < Duration::from_millis(50) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(server.silent_for() < Duration::from_millis(50), "the ping was not heard");
        // The library's pong goes out on the next write.
        server.service().unwrap();
        for _ in 0..5000 {
            client.recv().unwrap();
            if client.silent_for() < Duration::from_millis(50) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(client.silent_for() < Duration::from_millis(50), "the pong was not heard");
    }

    #[test]
    fn a_handshake_that_is_not_done_by_the_deadline_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // A peer that connects and sends nothing.
        let silent = TcpStream::connect(addr).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let started = Instant::now();
        let served = Link::accept_by(stream, Instant::now() + Duration::from_millis(200)).is_ok();
        assert!(!served, "a silent peer was served");
        assert!(started.elapsed() < Duration::from_secs(2), "the deadline was not kept: {:?}", started.elapsed());
        drop(silent);
    }

    #[test]
    fn a_ping_to_a_slow_reader_is_queued_and_the_transfer_goes_on() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || Link::connect(addr).unwrap());
        let (stream, _) = listener.accept().unwrap();
        let mut server = Link::accept(stream).unwrap();
        let mut client = client.join().unwrap();

        // The client does not read, so the socket fills and the library keeps the rest, far over its write buffer.
        let mut sent = 0;
        while server.is_idle() {
            assert!(sent < 64, "the socket took {sent} messages with nobody reading");
            server.queue(vec![7; MAX_MESSAGE_BYTES / 2]);
            sent += 1;
            server.service().unwrap();
        }
        let every_time = Heartbeat { every: Duration::ZERO, silence: Duration::from_secs(5) };
        server.keep_alive(every_time).expect("a ping on a full socket");

        let mut got = 0;
        let deadline = Instant::now() + Duration::from_secs(20);
        while got < sent {
            server.service().unwrap();
            while let Some(bytes) = client.recv().unwrap() {
                assert_eq!(bytes.len(), MAX_MESSAGE_BYTES / 2);
                got += 1;
            }
            assert!(Instant::now() < deadline, "{got} of {sent} messages arrived");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_server_takes_no_message_over_the_limit_of_a_client() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut link = Link::connect(addr).unwrap();
            link.queue(vec![1; 100 * 1024]);
            while link.service().is_ok() && link.recv().is_ok() {
                thread::sleep(Duration::from_millis(1));
            }
        });
        let (stream, _) = listener.accept().unwrap();
        let mut server = Link::accept(stream).unwrap();
        let mut result = Ok(None);
        for _ in 0..5000 {
            result = server.recv();
            if !matches!(result, Ok(None)) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(matches!(result, Err(NetError::Protocol(_))), "got {:?}", result.map(|m| m.map(|m| m.len())));
        drop(server);
        client.join().unwrap();
    }

    #[test]
    fn a_refusal_reaches_the_peer_with_its_reason() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || Link::connect(addr).unwrap());
        let (stream, _) = listener.accept().unwrap();
        let mut server = Link::accept(stream).unwrap();
        let mut client = client.join().unwrap();

        server.refuse("protocol version 7").unwrap();
        let mut result = Ok(None);
        for _ in 0..5000 {
            result = client.recv();
            if !matches!(result, Ok(None)) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        match result {
            Err(NetError::Refused(reason)) => assert_eq!(reason, "protocol version 7"),
            other => panic!("the refusal did not arrive: {other:?}"),
        }
    }
}
