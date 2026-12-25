//! What the supervisor (the server's process) and a worker (the process of one session) say to each other, over the worker's
//! stdin and stdout. Each message is a little-endian `u32` length and that many bytes of postcard.
//!
//! The supervisor sends `ToWorker`, and trusts nothing that comes back: a message that does not decode ends the session. The
//! messages of the client and of the server cross as bytes already encoded, and the supervisor does not decode them.
//!
//! - **Start.** `Init` goes as soon as the process is up, and carries what does not depend on the client, so a spare worker
//!   has the app before one comes. `Start` goes with the first client: the session is made then, since the app lays out in the
//!   client's window from its first line.
//! - **Connections.** `Start` and each `Resume` open a connection, which has a number. The worker answers with `Attached` and
//!   that number, and then sends the `Welcome` and what follows. The supervisor drops whatever comes before the `Attached` it
//!   waits for: it was for a connection that is gone. `Detach` says the connection dropped; the session then stands still
//!   until the next `Resume`.
//! - **Backpressure.** The supervisor takes a message from the worker only when the client's socket has taken the ones
//!   before, and says so with `Sent`. The worker makes a frame only once all it sent is gone (`Transport::is_idle`), so a slow
//!   client gets the newest state and no queue. A worker that ignores this fills the pipe and blocks. The other way, the
//!   supervisor stops reading a client whose messages the worker does not take.
//! - **Alive.** The session loop of a worker says `Alive` every `ALIVE_EVERY`, and so does a worker whose session waits for
//!   a connection. One whose app never returns says nothing, and the supervisor ends it (`Options::app_stall`).
//! - **End.** The worker sends `End` when the session cannot go on. The supervisor ends a worker by killing it, and a worker
//!   whose stdin closes exits, since its supervisor is gone.

use std::io::{self, ErrorKind, Read, Write};
use std::time::Duration;

use ract_remote::{decode_within, encode_within, AssetPolicy, PointerMode, Resume, MAX_MESSAGE_BYTES};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The largest message taken from a worker: a message for the client, and what is around it.
pub const MAX_FROM_WORKER: usize = MAX_MESSAGE_BYTES + 1024;

/// How often a worker says it is alive.
pub const ALIVE_EVERY: Duration = Duration::from_secs(1);

/// What every session of the server has in common.
#[derive(Serialize, Deserialize)]
pub struct Init {
    pub css: String,
    pub source: String,
    pub filename: String,
    pub pointer: PointerMode,
    pub assets: AssetPolicy,
    /// See `ract_dom::JsLimits`.
    pub js_memory_bytes: u64,
    pub js_turn: Duration,
}

/// The session a worker is to run, for its first client.
#[derive(Serialize, Deserialize)]
pub struct Start {
    pub token: Vec<u8>,
    pub resume: Resume,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    /// Who the client is, or "" without authentication. The credential itself never gets here.
    pub user: String,
}

/// `limit` is the largest file or message the connection's client takes.
#[derive(Serialize, Deserialize)]
pub enum ToWorker {
    Init(Init),
    Start { connection: u64, limit: u64, start: Start },
    Resume { connection: u64, limit: u64 },
    /// A message of the client, as it came.
    Client(Vec<u8>),
    /// The client's socket has taken this many messages since the connection began.
    Sent(u64),
    Detach,
}

#[derive(Serialize, Deserialize)]
pub enum FromWorker {
    Attached(u64),
    /// A message for the client, encoded.
    Message(Vec<u8>),
    /// The session is over: why, for the log, and what the client is told, if it is.
    End { reason: String, refusal: Option<String> },
    /// The session's thread has come round: its app has returned.
    Alive,
}

/// The bytes of a message as they go on the pipe.
pub fn frame<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    let body = encode_within(msg, u32::MAX as usize).map_err(|e| io::Error::new(ErrorKind::InvalidInput, e))?;
    let mut bytes = Vec::with_capacity(4 + body.len());
    // `encode_within` held the length to a u32.
    bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

/// Writes a message, and waits for the pipe to take it.
pub fn write<T: Serialize>(to: &mut impl Write, msg: &T) -> io::Result<()> {
    to.write_all(&frame(msg)?)?;
    to.flush()
}

/// The next message, or None when the other side has closed the pipe between two of them. One over `limit` is an error,
/// before anything is read of it.
pub fn read<T: DeserializeOwned>(from: &mut impl Read, limit: usize) -> io::Result<Option<T>> {
    let mut len = [0; 4];
    match from.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if matches!(e.kind(), ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe) => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > limit {
        return Err(io::Error::new(ErrorKind::InvalidData, format!("a message of {len} bytes, over the {limit} byte limit")));
    }
    // Read as it comes, so that a length alone makes no room.
    let mut body = Vec::new();
    from.take(len as u64).read_to_end(&mut body)?;
    decode_within(&body, limit).map(Some).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_cross_in_order_and_the_end_is_none() {
        let mut pipe = Vec::new();
        write(&mut pipe, &FromWorker::Attached(3)).unwrap();
        write(&mut pipe, &FromWorker::Message(vec![1, 2])).unwrap();
        let mut from = &pipe[..];
        assert!(matches!(read(&mut from, MAX_FROM_WORKER).unwrap(), Some(FromWorker::Attached(3))));
        assert!(matches!(read(&mut from, MAX_FROM_WORKER).unwrap(), Some(FromWorker::Message(b)) if b == [1, 2]));
        assert!(read::<FromWorker>(&mut from, MAX_FROM_WORKER).unwrap().is_none());
    }

    #[test]
    fn a_message_that_is_too_long_cut_or_unknown_is_an_error() {
        let long = [0xff; 4];
        assert!(read::<FromWorker>(&mut &long[..], MAX_FROM_WORKER).is_err());
        let whole = frame(&FromWorker::Message(vec![7; 10])).unwrap();
        assert!(read::<FromWorker>(&mut &whole[..whole.len() - 1], MAX_FROM_WORKER).is_err());
        let unknown = [1, 0, 0, 0, 99];
        assert!(read::<FromWorker>(&mut &unknown[..], MAX_FROM_WORKER).is_err());
    }
}
