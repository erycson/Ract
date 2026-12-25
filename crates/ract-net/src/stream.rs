//! The byte stream under the WebSocket: a TCP socket, or TLS over one. Both are nonblocking once the handshakes are done,
//! and both report `WouldBlock` as a socket does, so what is above them does not tell them apart.

use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, Instant};

use rustls::{Connection, InvalidMessage};

use crate::tls;

/// How long a handshake that waits for the peer sleeps between two looks at the socket.
pub(crate) const HANDSHAKE_POLL: Duration = Duration::from_millis(1);

/// The most of a message encrypted ahead of the socket. The library above drains its buffer from the front on every write, so
/// a small bound here would make a large message quadratic.
const WRITE_AHEAD: usize = 1 << 20;

/// The socket reads in a row that may bring no data before `read` returns to its caller. A record of 16 KiB takes a few, and
/// a peer that floods TLS messages with no data in them does not keep the caller here.
const EMPTY_READS: usize = 64;

pub(crate) enum Stream {
    Plain(TcpStream),
    Tls(Box<TlsStream>),
}

impl Stream {
    /// The socket under it, for a `Waiter`. Over TLS too it is what to wait on once a read has found nothing more, since
    /// the library then holds nothing of the peer's that is ready to be read.
    pub(crate) fn socket(&self) -> &TcpStream {
        match self {
            Stream::Plain(stream) => stream,
            Stream::Tls(stream) => &stream.sock,
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(stream) => stream.read(buf),
            Stream::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(stream) => stream.write(buf),
            Stream::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(stream) => stream.flush(),
            Stream::Tls(stream) => stream.flush(),
        }
    }
}

/// TLS over a nonblocking socket, after its handshake.
///
/// `rustls::Stream` is not used: it writes what is pending before it reads, and returns `WouldBlock` when the socket takes
/// no more. Two peers that both send a lot would then both stop reading, and neither would go on. Here, as on a TCP socket, a
/// full socket stops only the writes.
pub(crate) struct TlsStream {
    sock: TcpStream,
    conn: Connection,
    /// The error that ended the TLS connection. It comes back on every read after the one that met it.
    failed: Option<rustls::Error>,
}

/// Why a TLS handshake did not finish.
pub(crate) enum Unfinished {
    Late,
    Tls(rustls::Error),
    /// The first that the server sent was no TLS record.
    Plain,
    /// The socket failed or closed. `heard` is whether the peer had sent anything.
    Socket { error: io::Error, heard: bool },
}

impl TlsStream {
    /// Does the handshake on a nonblocking socket. It must be done by `deadline`, which is total: it is looked at after every
    /// read, so a peer that sends a byte at a time does not extend it. Only the time that the certificate is being verified
    /// puts it off, by at most `verifying` in all, since that is not the peer's time.
    pub(crate) fn handshake(
        mut sock: TcpStream,
        conn: impl Into<Connection>,
        deadline: &mut Instant,
        mut verifying: Duration,
    ) -> Result<Self, Unfinished> {
        let mut conn = conn.into();
        conn.set_buffer_limit(Some(WRITE_AHEAD));
        let mut heard = false;
        // Whether what the peer sent first starts as a TLS record does: with one of the four content types.
        let mut record = true;
        loop {
            let sent = drain(&mut conn, &mut sock);
            if let Err(error) = sent {
                if error.kind() != ErrorKind::WouldBlock {
                    return Err(Unfinished::Socket { error, heard });
                }
            }
            if !conn.is_handshaking() && !conn.wants_write() {
                return Ok(Self { sock, conn, failed: None });
            }
            if Instant::now() >= *deadline {
                return Err(Unfinished::Late);
            }
            if !conn.is_handshaking() {
                // Only the last flight is still to go out.
                thread::sleep(HANDSHAKE_POLL);
                continue;
            }
            if !heard {
                let mut first = [0];
                match sock.peek(&mut first) {
                    Ok(1..) => record = (20..=23).contains(&first[0]),
                    // Looked at again before anything is read, so that no first byte goes by unseen.
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(HANDSHAKE_POLL);
                        continue;
                    }
                    // The read says what is wrong.
                    Ok(0) | Err(_) => {}
                }
            }
            match conn.read_tls(&mut sock) {
                Ok(0) => return Err(Unfinished::Socket { error: ErrorKind::UnexpectedEof.into(), heard }),
                Ok(_) => {
                    heard = true;
                    tls::take_verification_time();
                    let processed = conn.process_new_packets();
                    let left_out = tls::take_verification_time().min(verifying);
                    verifying -= left_out;
                    *deadline += left_out;
                    if let Err(error) = processed {
                        // The peer is told why, if the socket takes it.
                        let _ = drain(&mut conn, &mut sock);
                        let plain = !record && matches!(conn, Connection::Client(_));
                        return Err(match error {
                            rustls::Error::InvalidMessage(InvalidMessage::InvalidContentType) if plain => Unfinished::Plain,
                            error => Unfinished::Tls(error),
                        });
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => thread::sleep(HANDSHAKE_POLL),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(Unfinished::Socket { error, heard }),
            }
        }
    }

    /// Reads once from the socket and decrypts what came. True if the peer may still send more.
    fn fill(&mut self) -> io::Result<bool> {
        if let Some(error) = &self.failed {
            return Err(tls_error(error.clone()));
        }
        let open = self.conn.read_tls(&mut self.sock)? > 0;
        let owed = self.conn.wants_write();
        let processed = self.conn.process_new_packets();
        if !owed && self.conn.wants_write() {
            // An alert, or the answer to a key update. If the socket is full it goes out with the next flush.
            let _ = drain(&mut self.conn, &mut self.sock);
        }
        if let Err(error) = processed {
            self.failed = Some(error.clone());
            return Err(tls_error(error));
        }
        Ok(open)
    }
}

impl Read for TlsStream {
    /// Fills `buf` as far as what has arrived goes. The end of the stream is `Ok(0)` whether or not the peer said goodbye in
    /// TLS, as it is on a TCP socket: the WebSocket above has its own close frame, so a stream cut short is still told apart.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut got = 0;
        let mut empty = 0;
        while got < buf.len() {
            match self.conn.reader().read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(n) => {
                    got += n;
                    empty = 0;
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
                Err(e) => return if got > 0 { Ok(got) } else { Err(e) },
            }
            empty += 1;
            let filled = if empty > EMPTY_READS { Err(ErrorKind::WouldBlock.into()) } else { self.fill() };
            match filled {
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                // What was read goes first. The error, or the end, comes back on the next call.
                Err(_) if got > 0 => break,
                Err(e) => return Err(e),
            }
        }
        Ok(got)
    }
}

impl Write for TlsStream {
    /// Encrypts and sends part of `buf`. Nothing is taken while the socket still owes bytes of an earlier write, so at most
    /// `WRITE_AHEAD` is held encrypted, and a slow peer is seen here as it is on a TCP socket.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        drain(&mut self.conn, &mut self.sock)?;
        let taken = self.conn.writer().write(buf)?;
        match drain(&mut self.conn, &mut self.sock) {
            Err(e) if e.kind() != ErrorKind::WouldBlock => Err(e),
            _ => Ok(taken),
        }
    }

    /// `WouldBlock` until the socket has taken everything written.
    fn flush(&mut self) -> io::Result<()> {
        drain(&mut self.conn, &mut self.sock)
    }
}

impl Drop for TlsStream {
    /// Says goodbye, if the socket takes it at once.
    fn drop(&mut self) {
        self.conn.send_close_notify();
        let _ = drain(&mut self.conn, &mut self.sock);
    }
}

/// Writes what is encrypted and not sent, until none is left or the socket fails or is full.
fn drain(conn: &mut Connection, sock: &mut TcpStream) -> io::Result<()> {
    while conn.wants_write() {
        match conn.write_tls(sock) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn tls_error(error: rustls::Error) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, error)
}
