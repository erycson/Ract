//! The transport of remote rendering: a WebSocket (RFC 6455) over TCP or TLS, synchronous, with no async runtime. The
//! handshakes are polled against a deadline. Then the socket is nonblocking and carries the binary messages of `ract_remote`.
//!
//! TLS is there when the server has a certificate (`TlsAcceptor`) and the client asks for it (`wss://`, `TlsConnector`). It
//! hides the connection and proves to the client which server it is. It does not tell the server who the client is: for that a
//! client may send a credential in the `Authorization` header of its handshake (`Link::connect_with`), and the server asks a
//! function of its own whose it is (`Link::accept_verified`). Who is refused gets HTTP 401 (or 503 when nobody can tell now) and never a WebSocket. A handshake
//! that carries an `Origin` header is refused, so a web page open in a browser cannot drive the server; the native client
//! sends none.
//!
//! # Threads
//!
//! A `Link` belongs to one thread at a time, which both reads and writes with it, and it may be moved or lent to another.
//! It is not split into a reading and a writing half. In TLS the halves could not be apart: both use the state of one TLS
//! connection, and reading may have to write (an alert, the answer to a key update). Nothing here blocks once the handshake
//! is done, so one thread is enough: a full socket stops the writes and the reads go on, over TLS too (see `stream`).

/// The certificates of the tests in `tests/`, for those here too.
#[cfg(test)]
#[path = "../tests/certs/mod.rs"]
mod certs;
mod endpoint;
mod stream;
mod tls;
mod wait;

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use ract_remote::{MAX_CLIENT_MESSAGE_BYTES, MAX_MESSAGE_BYTES};
use tungstenite::client::IntoClientRequest;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::error::ProtocolError;
use tungstenite::handshake::HandshakeRole;
use tungstenite::http::header::{HeaderName, HeaderValue, AUTHORIZATION, ORIGIN, UPGRADE, WWW_AUTHENTICATE};
use tungstenite::http::{HeaderMap, StatusCode};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tungstenite::{HandshakeError, Message, WebSocket};

use stream::{Stream, TlsStream, Unfinished, HANDSHAKE_POLL};

pub use endpoint::Endpoint;
pub use tls::{CertificateFault, Fingerprint, TlsAcceptor, TlsConnector};
pub use wait::{Waiter, Waker};

/// How long a handshake may take before it is abandoned.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The most that a client's deadline is put off for the time spent verifying the server's certificate, which the system may
/// use the network for. So a client's handshakes take at most `HANDSHAKE_TIMEOUT` and this, unless the verifier itself takes
/// longer: it cannot be interrupted, and the handshake fails when it returns.
const MAX_VERIFICATION_TIME: Duration = Duration::from_secs(30);

/// The least time an attempt to open a connection to one of a host's addresses is given, if that much is left: enough for
/// the system to send its first packet again.
const MIN_ATTEMPT: Duration = Duration::from_secs(2);

/// How long a peer that was answered in the wrong protocol is read after the answer, so that it gets it: a socket closed with
/// bytes still unread is reset, and the reset may overtake the answer.
const TURN_AWAY_DRAIN: Duration = Duration::from_millis(500);

/// The first byte of a TLS connection: the type of a handshake record. No HTTP request starts with it.
const TLS_HANDSHAKE: u8 = 0x16;

/// What a server with TLS answers a client without it (RFC 2817, 4.2), which `NetError::PeerSpeaksTls` is made of.
const TLS_REQUIRED: &str = "HTTP/1.1 426 Upgrade Required\r\nUpgrade: TLS/1.2, HTTP/1.1\r\nConnection: Upgrade, close\r\n\
    Content-Type: text/plain\r\nContent-Length: 32\r\n\r\nThis port speaks TLS: use wss://";
/// What a server without TLS answers a client with it. The client sees that it is no TLS, and never reads it.
const NO_TLS: &str = "HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";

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

/// What `Link::accept_verified` is told of a client's credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It is this user's.
    User(String),
    /// It is nobody's.
    Nobody,
    /// Whose it is cannot be told now.
    Unavailable,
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
    /// What was given as the server's address is none.
    Address(String),
    /// The certificates or the key given to this side cannot be used.
    TlsConfig(String),
    /// The server's certificate is not one that this client accepts. Trying again does not help.
    Certificate(CertificateFault),
    /// The server wants a credential, and the client's is missing or is not one it takes. Both sides get this. Trying again
    /// with the same credential does not help.
    Unauthorized,
    /// The server cannot tell now whose the client's credential is. Both sides get this. Trying again later may help.
    Unavailable,
    /// The server closed the connection before it said anything, over TLS. One that is busy, or that has all the connections it
    /// takes, does so, since an answer would cost it a handshake. Trying again later may help.
    TurnedAway,
    /// The peer speaks TLS and this side does not.
    PeerSpeaksTls,
    /// This side speaks TLS and the peer does not.
    PeerSpeaksPlain,
    /// TLS failed for another reason.
    Tls(String),
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetError::Io(e) => write!(f, "socket: {e}"),
            NetError::WebSocket(e) => write!(f, "websocket: {e}"),
            NetError::Handshake(e) => write!(f, "handshake: {e}"),
            NetError::Closed => write!(f, "the connection is closed"),
            NetError::Unauthorized => write!(f, "the credential is missing or not accepted (HTTP 401)"),
            NetError::Unavailable => write!(f, "the credential cannot be checked now (HTTP 503)"),
            NetError::TurnedAway => {
                write!(f, "the server closed the connection before it said anything: it is busy, or at a limit of connections")
            }
            NetError::Protocol(e) => write!(f, "protocol: {e}"),
            NetError::Refused(reason) => write!(f, "refused: {reason}"),
            NetError::Address(e) => write!(f, "address: {e}"),
            NetError::TlsConfig(e) => write!(f, "TLS setup: {e}"),
            NetError::Certificate(fault) => write!(f, "the server's certificate is refused: {fault}"),
            NetError::PeerSpeaksTls => {
                write!(f, "the peer speaks TLS and this side does not: a server with a certificate is reached with wss://")
            }
            NetError::PeerSpeaksPlain => {
                write!(f, "the peer does not speak TLS and this side does: a server with no certificate is reached with ws://")
            }
            NetError::Tls(e) => write!(f, "TLS: {e}"),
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
            other => match tls_error_in(&other) {
                Some(e) => e.clone().into(),
                None => NetError::WebSocket(other),
            },
        }
    }
}

impl From<rustls::Error> for NetError {
    fn from(e: rustls::Error) -> Self {
        match e {
            rustls::Error::InvalidCertificate(why) => NetError::Certificate(why.into()),
            other => NetError::Tls(other.to_string()),
        }
    }
}

/// The error of the TLS connection under the WebSocket, if that is what `e` is.
fn tls_error_in(e: &tungstenite::Error) -> Option<&rustls::Error> {
    match e {
        tungstenite::Error::Io(e) => e.get_ref()?.downcast_ref(),
        _ => None,
    }
}

fn is_would_block(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if io.kind() == ErrorKind::WouldBlock)
}

/// One WebSocket connection, nonblocking after its handshake. Messages are queued with `queue`, written by `service`, and
/// read by `recv`. Neither blocks.
pub struct Link {
    ws: WebSocket<Stream>,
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
    /// When it sent the first one since the peer was last heard.
    asked: Option<Instant>,
}

impl Link {
    /// Connects to a server at `addr`, without TLS, and does the handshake.
    pub fn connect(addr: SocketAddr) -> Result<Self, NetError> {
        Self::connect_to(&addr.into(), None)
    }

    /// Connects to `endpoint` and does the handshakes. A `wss://` endpoint needs `tls`, and never falls back to a connection
    /// without it; for `ws://` it is not used. The connection has `HANDSHAKE_TIMEOUT` to open, and the handshakes, TLS and
    /// WebSocket together, have as long again. Neither counts the system's lookup of the host name, and the second does not
    /// count the time that the verification of the certificate takes, up to `MAX_VERIFICATION_TIME`.
    pub fn connect_to(endpoint: &Endpoint, tls: Option<&TlsConnector>) -> Result<Self, NetError> {
        Self::connect_with(endpoint, tls, &[])
    }

    /// `connect_to`, with `headers`, names and values, in the request that opens the WebSocket. A value may be a secret: none is
    /// in an error or a log. The caller sees to it that a secret goes only where nobody else reads it, which is over TLS or
    /// to this machine (`Endpoint::is_loopback`).
    pub fn connect_with(endpoint: &Endpoint, tls: Option<&TlsConnector>, headers: &[(&str, &str)]) -> Result<Self, NetError> {
        Self::connect_within(endpoint, tls, headers, HANDSHAKE_TIMEOUT, MAX_VERIFICATION_TIME)
    }

    /// `connect_with`, with `timeout` for the handshakes, put off by at most `verifying` for the verification.
    fn connect_within(
        endpoint: &Endpoint,
        tls: Option<&TlsConnector>,
        headers: &[(&str, &str)],
        timeout: Duration,
        verifying: Duration,
    ) -> Result<Self, NetError> {
        let secure = if endpoint.is_secure() {
            let tls = tls.ok_or_else(|| NetError::TlsConfig(format!("{endpoint} needs to know whom to trust")))?;
            Some(tls.connection(endpoint.server_name()?)?)
        } else {
            None
        };
        let mut request = endpoint.request_url().into_client_request().map_err(|e| handshake_error(&e))?;
        for (name, value) in headers {
            let unusable = || NetError::Handshake(format!("the value given for the header {name} cannot be sent"));
            let key: HeaderName = name.parse().map_err(|_| unusable())?;
            let mut value = HeaderValue::from_str(value).map_err(|_| unusable())?;
            value.set_sensitive(true);
            request.headers_mut().insert(key, value);
        }
        let stream = open(endpoint)?;
        stream.set_nodelay(true)?;
        stream.set_nonblocking(true)?;
        let mut deadline = Instant::now() + timeout;
        let stream = match secure {
            Some(conn) => {
                let secure = TlsStream::handshake(stream, conn, &mut deadline, verifying).map_err(unfinished)?;
                Stream::Tls(Box::new(secure))
            }
            None => Stream::Plain(stream),
        };
        let started = tungstenite::client::client_with_config(request, stream, Some(config()));
        let (ws, _response) = poll_handshake(started, deadline)?;
        Ok(Self::start(ws))
    }

    /// Does the server's side of the handshake on an accepted connection, within `HANDSHAKE_TIMEOUT`. See `accept_with`.
    pub fn accept(stream: TcpStream) -> Result<Self, NetError> {
        Self::accept_by(stream, Instant::now() + HANDSHAKE_TIMEOUT)
    }

    /// `accept_with` without TLS.
    pub fn accept_by(stream: TcpStream, deadline: Instant) -> Result<Self, NetError> {
        Self::accept_with(stream, None, deadline)
    }

    /// Does the server's side of the handshakes on an accepted connection: TLS if `tls` is given, then the WebSocket. Both must be
    /// done by `deadline`, which is total: a peer that sends its bytes one at a time is dropped at it, as one that sends
    /// nothing is. A client with TLS may be silent for up to `MAX_VERIFICATION_TIME` while its system verifies the
    /// certificate, over the network in the worst case, and it does not count that time against its own deadline: a server
    /// should give the handshakes, and what it expects right after them (as `ract-server` does the client's hello), room
    /// for that. With TLS a client without it is turned away, and so is one with it when there is none here. A handshake
    /// with an `Origin` header is refused with 403: a browser always sends one, and a web page must not reach the app through
    /// a socket on this machine.
    pub fn accept_with(stream: TcpStream, tls: Option<&TlsAcceptor>, deadline: Instant) -> Result<Self, NetError> {
        Self::accept_checked(stream, tls, deadline, |_| Ok(()))
    }

    /// `accept_with` for a client that has to say who it is, in the header `Authorization: Bearer <credential>` of its
    /// handshake. `verify` gets the credential, or None without such a header, on this thread, and returns whose it is. The
    /// user is returned with the connection. Otherwise there is no WebSocket: once `verify` has returned, the client is
    /// answered 401 or 503, and this is `NetError::Unauthorized` or `NetError::Unavailable`. `verify` should keep to `deadline`: it is not interrupted. The whole request is at
    /// most 64 KiB, and one that is larger is dropped before `verify` runs.
    pub fn accept_verified(
        stream: TcpStream,
        tls: Option<&TlsAcceptor>,
        deadline: Instant,
        verify: impl FnOnce(Option<&str>) -> Verdict,
    ) -> Result<(Self, String), NetError> {
        let mut user = String::new();
        let link = Self::accept_checked(stream, tls, deadline, |headers| match verify(bearer(headers)) {
            Verdict::User(name) => {
                user = name;
                Ok(())
            }
            Verdict::Nobody => Err(unauthorized()),
            Verdict::Unavailable => Err(unavailable()),
        })?;
        Ok((link, user))
    }

    /// `accept_with`, unless `check` refuses the headers of the client's request.
    fn accept_checked(
        mut stream: TcpStream,
        tls: Option<&TlsAcceptor>,
        deadline: Instant,
        check: impl FnOnce(&HeaderMap) -> Result<(), ErrorResponse>,
    ) -> Result<Self, NetError> {
        stream.set_nodelay(true)?;
        // Nonblocking, so that the handshakes return whenever the peer has nothing more yet, and the deadline is checked then.
        stream.set_nonblocking(true)?;
        let first = first_byte(&stream, deadline)?;
        let stream = match tls {
            Some(_) if first.is_some_and(|byte| byte != TLS_HANDSHAKE) => {
                turn_away(&mut stream, TLS_REQUIRED, deadline);
                return Err(NetError::PeerSpeaksPlain);
            }
            Some(tls) => {
                // Nothing is verified on this side, so the deadline stays as it is.
                let mut tls_deadline = deadline;
                let secure = TlsStream::handshake(stream, tls.connection()?, &mut tls_deadline, Duration::ZERO)
                    .map_err(unfinished)?;
                Stream::Tls(Box::new(secure))
            }
            None if first == Some(TLS_HANDSHAKE) => {
                turn_away(&mut stream, NO_TLS, deadline);
                return Err(NetError::PeerSpeaksTls);
            }
            None => Stream::Plain(stream),
        };
        let answer = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
            if request.headers().contains_key(ORIGIN) {
                let mut refused = ErrorResponse::new(Some("an Origin header is refused".to_string()));
                *refused.status_mut() = StatusCode::FORBIDDEN;
                return Err(refused);
            }
            check(request.headers())?;
            Ok(response)
        };
        // A client's messages are small, so one is not buffered past that.
        let taken = config().max_message_size(Some(MAX_CLIENT_MESSAGE_BYTES)).max_frame_size(Some(MAX_CLIENT_MESSAGE_BYTES));
        let started = tungstenite::accept_hdr_with_config(stream, answer, Some(taken));
        Ok(Self::start(poll_handshake(started, deadline)?))
    }

    fn start(ws: WebSocket<Stream>) -> Self {
        let now = Instant::now();
        Self { ws, outbox: VecDeque::new(), in_flight: false, blocked: false, drained: false, heard: now, pinged: now, asked: None }
    }

    /// Whether the connection is over TLS.
    pub fn is_secure(&self) -> bool {
        matches!(self.ws.get_ref(), Stream::Tls(_))
    }
    /// How long the peer has been silent: since its last message, ping or pong.
    pub fn silent_for(&self) -> Duration {
        self.heard.elapsed()
    }

    /// How long the peer has left this side's pings unanswered: since the first that `keep_alive` sent after the peer was last
    /// heard, and zero when there is none. It is not silent for want of a ping, as when this side's thread did not get to run.
    pub fn unanswered_for(&self) -> Duration {
        self.asked.map_or(Duration::ZERO, |asked| asked.elapsed())
    }

    /// How long until `keep_alive` has a ping to send, or one has gone unanswered for as long as it may. A peer that is
    /// not being read (`reading` is false) is not silent.
    pub fn next_beat(&self, heartbeat: Heartbeat, reading: bool) -> Duration {
        let ping = heartbeat.every.saturating_sub(self.pinged.elapsed());
        match self.asked {
            Some(asked) if reading => ping.min(heartbeat.silence.saturating_sub(asked.elapsed())),
            _ => ping,
        }
    }

    /// Something arrived from the peer.
    fn hear(&mut self) {
        self.heard = Instant::now();
        self.asked = None;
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
            Err(e) if is_would_block(&e) => {
                self.asked.get_or_insert(self.pinged);
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        }
        self.asked.get_or_insert(self.pinged);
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
    /// The answer to a close carries the same reason, so the side that refused gets `NetError::Refused` too, once the peer has
    /// read it.
    pub fn recv(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        let read = self.ws.read();
        if matches!(read, Ok(Message::Close(_))) {
            // The library would send its answer on the next read, and there may be none. A few bytes, which the socket takes at
            // once if it takes any.
            let _ = self.ws.flush();
        }
        self.drained = matches!(&read, Err(e) if is_would_block(e));
        match read {
            Ok(Message::Binary(bytes)) => {
                self.hear();
                return Ok(Some(bytes.into()));
            }
            Ok(Message::Text(_)) => return Err(NetError::Protocol("a text message".to_string())),
            Ok(Message::Close(Some(frame))) if frame.code == CloseCode::Policy => {
                return Err(NetError::Refused(frame.reason.to_string()));
            }
            Ok(Message::Close(_)) => return Err(NetError::Closed),
            Ok(_) => {
                // A ping, or a pong answering ours: the peer is there.
                self.hear();
                return Ok(None);
            }
            Err(e) if is_would_block(&e) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
}

/// Opens the TCP connection to the first address of the host that takes it.
fn open(endpoint: &Endpoint) -> Result<TcpStream, NetError> {
    let addresses = endpoint.addresses()?;
    let opened = connect_any(&addresses, HANDSHAKE_TIMEOUT, TcpStream::connect_timeout)?;
    opened.ok_or_else(|| io::Error::new(ErrorKind::NotFound, format!("{}: no address", endpoint.host())).into())
}

/// Tries `addresses` in turn, with `connect`, for `timeout` in all. Each has an equal share of the time that is left, and at
/// least `MIN_ATTEMPT`, so that one that never answers (an IPv6 address with no route to it, say) does not keep the client
/// from the next. `None` if there is no address.
fn connect_any<T>(
    addresses: &[SocketAddr],
    timeout: Duration,
    mut connect: impl FnMut(&SocketAddr, Duration) -> io::Result<T>,
) -> io::Result<Option<T>> {
    let deadline = Instant::now() + timeout;
    let mut last = None;
    for (tried, addr) in addresses.iter().enumerate() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let to_try = u32::try_from(addresses.len() - tried).unwrap_or(u32::MAX);
        match connect(addr, (left / to_try).max(MIN_ATTEMPT).min(left)) {
            Ok(stream) => return Ok(Some(stream)),
            Err(e) => last = Some(e),
        }
    }
    last.map_or(Ok(None), Err)
}

/// Goes on with a WebSocket handshake on a nonblocking stream until it is done, or `deadline` passes.
fn poll_handshake<R: HandshakeRole>(
    mut result: Result<R::FinalResult, HandshakeError<R>>,
    deadline: Instant,
) -> Result<R::FinalResult, NetError> {
    loop {
        match result {
            Ok(done) => return Ok(done),
            Err(HandshakeError::Interrupted(pending)) => {
                if Instant::now() >= deadline {
                    return Err(late());
                }
                thread::sleep(HANDSHAKE_POLL);
                result = pending.handshake();
            }
            Err(HandshakeError::Failure(e)) => return Err(handshake_error(&e)),
        }
    }
}

fn late() -> NetError {
    NetError::Handshake("not done in time".to_string())
}

/// The credential in the request's `Authorization` header. None if there is not exactly one, of the scheme `Bearer`.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut found = headers.get_all(AUTHORIZATION).iter();
    let (Some(value), None) = (found.next(), found.next()) else {
        return None;
    };
    let (scheme, credential) = value.to_str().ok()?.split_once(' ')?;
    let credential = credential.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !credential.is_empty()).then_some(credential)
}

fn unauthorized() -> ErrorResponse {
    let mut refused = ErrorResponse::new(Some("a credential is needed".to_string()));
    *refused.status_mut() = StatusCode::UNAUTHORIZED;
    refused.headers_mut().insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    refused
}

fn unavailable() -> ErrorResponse {
    let mut refused = ErrorResponse::new(Some("the credential cannot be checked now".to_string()));
    *refused.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    refused
}

fn handshake_error(e: &tungstenite::Error) -> NetError {
    if let Some(e) = tls_error_in(e) {
        return e.clone().into();
    }
    match e {
        // `TLS_REQUIRED`, or the same from another server.
        tungstenite::Error::Http(answer)
            if answer.status() == StatusCode::UPGRADE_REQUIRED
                && answer.headers().get(UPGRADE).is_some_and(|to| to.as_bytes().starts_with(b"TLS/")) =>
        {
            NetError::PeerSpeaksTls
        }
        tungstenite::Error::Http(answer) if answer.status() == StatusCode::UNAUTHORIZED => NetError::Unauthorized,
        // A proxy in front of the server answers so too when the server is gone, which is no more final.
        tungstenite::Error::Http(answer) if answer.status() == StatusCode::SERVICE_UNAVAILABLE => NetError::Unavailable,
        tungstenite::Error::Protocol(ProtocolError::HttparseError(_)) => {
            NetError::Handshake(format!("{e}: the peer speaks no HTTP, and perhaps TLS"))
        }
        _ => NetError::Handshake(e.to_string()),
    }
}

fn unfinished(why: Unfinished) -> NetError {
    match why {
        Unfinished::Late => late(),
        Unfinished::Tls(e) => e.into(),
        Unfinished::Plain => NetError::PeerSpeaksPlain,
        Unfinished::Socket { heard: false, .. } => NetError::TurnedAway,
        Unfinished::Socket { error, heard: true } => NetError::Handshake(format!("TLS: {error}")),
    }
}

/// The first byte that the peer sends, which is left to be read, or `None` if it closes the connection instead.
fn first_byte(stream: &TcpStream, deadline: Instant) -> Result<Option<u8>, NetError> {
    let mut first = [0];
    loop {
        match stream.peek(&mut first) {
            Ok(n) => return Ok((n > 0).then_some(first[0])),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(late());
                }
                thread::sleep(HANDSHAKE_POLL);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Answers a peer that speaks the wrong protocol, then reads what it still sends for a moment (see `TURN_AWAY_DRAIN`).
fn turn_away(stream: &mut TcpStream, answer: &str, deadline: Instant) {
    // The socket is new, so it takes these few bytes at once.
    if stream.write_all(answer.as_bytes()).is_err() || stream.shutdown(Shutdown::Write).is_err() {
        return;
    }
    let deadline = deadline.min(Instant::now() + TURN_AWAY_DRAIN);
    let mut unread = [0; 1024];
    while Instant::now() < deadline {
        match stream.read(&mut unread) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => thread::sleep(HANDSHAKE_POLL),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::thread;

    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};

    use super::*;
    use crate::certs;

    /// A verifier that takes its time, as the system's does when it goes to the network, and then accepts.
    #[derive(Debug)]
    struct Slow(Duration);

    impl ServerCertVerifier for Slow {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            thread::sleep(self.0);
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _signature: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _signature: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ECDSA_NISTP256_SHA256, SignatureScheme::ECDSA_NISTP384_SHA384]
        }
    }

    /// Connects to a server with TLS, through a verifier that takes `verifying`, with `timeout` and `limit` as in
    /// `connect_within`.
    fn connect_slowly(verifying: Duration, timeout: Duration, limit: Duration) -> Result<Link, NetError> {
        let identity = certs::Authority::new("ract test authority").issue("127.0.0.1");
        let acceptor = TlsAcceptor::from_pem(identity.certificate.as_bytes(), identity.key.as_bytes()).unwrap();
        let connector = TlsConnector::verified_by(Arc::new(Slow(verifying))).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint: Endpoint = format!("wss://{}", listener.local_addr().unwrap()).parse().unwrap();
        thread::scope(|scope| {
            let client = scope.spawn(|| Link::connect_within(&endpoint, Some(&connector), &[], timeout, limit));
            let (stream, _) = listener.accept().unwrap();
            // The client may give up, so what the server gets is not looked at.
            let server = Link::accept_with(stream, Some(&acceptor), Instant::now() + Duration::from_secs(30));
            let client = client.join().unwrap();
            drop(server);
            client
        })
    }

    #[test]
    fn the_time_the_verifier_takes_is_not_part_of_the_deadline() {
        let long = Duration::from_secs(30);
        connect_slowly(Duration::from_secs(3), Duration::from_secs(2), long).map(|_| ()).unwrap();
    }

    #[test]
    fn a_verification_is_left_out_of_the_deadline_only_up_to_a_limit() {
        let (verifying, timeout, limit) = (Duration::from_secs(3), Duration::from_secs(1), Duration::from_millis(500));
        let given_up = connect_slowly(verifying, timeout, limit).map(|_| ()).expect_err("the limit was not kept");
        assert!(given_up.to_string().contains("not done in time"), "{given_up}");
    }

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
    fn an_address_that_does_not_answer_leaves_time_for_the_next() {
        let addresses: Vec<SocketAddr> = ["[2001:db8::1]:1", "192.0.2.1:1"].map(|a| a.parse().unwrap()).into();
        // The first is like an address with no route: the attempt ends only when its time does.
        let connected = connect_any(&addresses, Duration::from_secs(3), |addr, time| {
            if addr.is_ipv6() {
                thread::sleep(time);
                return Err(ErrorKind::TimedOut.into());
            }
            Ok(*addr)
        });
        assert_eq!(connected.unwrap(), Some(addresses[1]));
    }

    #[test]
    fn every_attempt_has_a_time_worth_making_it_with() {
        let addresses = vec!["192.0.2.1:1".parse::<SocketAddr>().unwrap(); 100];
        let mut times = Vec::new();
        let failed = connect_any::<()>(&addresses, Duration::from_secs(10), |_, time| {
            times.push(time);
            Err(ErrorKind::ConnectionRefused.into())
        });
        assert_eq!(failed.unwrap_err().kind(), ErrorKind::ConnectionRefused);
        // Attempts that are refused at once take no time, so every address is tried.
        assert_eq!(times.len(), 100);
        assert!(times.iter().all(|time| *time >= Duration::from_secs(1)), "{times:?}");
        assert!(connect_any::<()>(&[], Duration::from_secs(1), |_, _| unreachable!()).unwrap().is_none());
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
        assert_eq!(server.unanswered_for(), Duration::ZERO, "nothing was asked of it");
        // Whether `link` has heard its peer since `moment`. In this order, so that a pause between the two cannot pass for it.
        let heard_since = |link: &Link, moment: Instant| {
            let since = moment.elapsed();
            link.silent_for() < since
        };
        let pinged = Instant::now();
        client.keep_alive(Heartbeat { every: Duration::ZERO, silence: Duration::from_secs(5) }).unwrap();
        for _ in 0..5000 {
            server.recv().unwrap();
            if heard_since(&server, pinged) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(heard_since(&server, pinged), "the ping was not heard");
        assert!(client.unanswered_for() > Duration::ZERO, "a ping with no answer yet");
        // The library's pong goes out on the next write.
        let answered = Instant::now();
        server.service().unwrap();
        for _ in 0..5000 {
            client.recv().unwrap();
            if heard_since(&client, answered) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(heard_since(&client, answered), "the pong was not heard");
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
