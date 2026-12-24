//! What does not fit in one message goes in pieces (`ServerMsg::Chunk`): a file the client takes by digest, or the encoding
//! of a large message (a font, the pixels of an image, a frame). The server cuts one piece at a time (`Outgoing`), so it
//! holds the bytes once and no queue of copies; the client puts them back together (`Assembler`), up to a limit, since the
//! peer is untrusted.

use serde::{Deserialize, Serialize};

use crate::{decode_within, encode, Digest, ServerMsg, WireError};

/// The bytes of one piece. Small enough that the pings and the acks between pieces are heard in time on a slow connection.
pub const CHUNK_BYTES: usize = 64 * 1024;

/// The largest file or message sent or taken in pieces, when no other limit is given.
pub const DEFAULT_MAX_ASSET_BYTES: usize = 64 * 1024 * 1024;

/// What the pieces of a `ServerMsg::Chunk` make.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChunkOf {
    /// The encoding of a `ServerMsg`.
    Message,
    /// The file with this digest, as `ServerMsg::AssetBytes` would carry it.
    Asset(Digest),
}

/// Server side: one file or encoded message on its way out.
#[derive(Debug)]
pub struct Outgoing {
    of: ChunkOf,
    bytes: Vec<u8>,
    sent: usize,
}

impl Outgoing {
    /// A message that is already encoded.
    pub fn message(encoded: Vec<u8>) -> Self {
        Self { of: ChunkOf::Message, bytes: encoded, sent: 0 }
    }

    /// The file with `digest`.
    pub fn asset(digest: Digest, data: Vec<u8>) -> Self {
        Self { of: ChunkOf::Asset(digest), bytes: data, sent: 0 }
    }

    /// The next message to put on the wire, and whether it is the last one.
    pub fn next_wire(&mut self) -> Result<(Vec<u8>, bool), WireError> {
        if self.sent == 0 && self.bytes.len() <= CHUNK_BYTES {
            let bytes = std::mem::take(&mut self.bytes);
            let wire = match self.of {
                ChunkOf::Message => bytes,
                ChunkOf::Asset(digest) => encode(&ServerMsg::AssetBytes { digest, data: bytes })?,
            };
            return Ok((wire, true));
        }
        let end = self.bytes.len().min(self.sent + CHUNK_BYTES);
        let chunk = ServerMsg::Chunk { of: self.of, total: self.bytes.len() as u64, data: self.bytes[self.sent..end].to_vec() };
        self.sent = end;
        Ok((encode(&chunk)?, end == self.bytes.len()))
    }
}

/// Client side, one per connection: the pieces received so far. At most one message and one file are incomplete at a time,
/// which is what a server sends.
#[derive(Debug)]
pub struct Assembler {
    limit: usize,
    message: Vec<u8>,
    asset: Option<(Digest, Vec<u8>)>,
    /// The totals the first pieces of the message and of the file gave.
    message_total: usize,
    asset_total: usize,
}

impl Assembler {
    /// An assembler that takes no file or message of more than `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self { limit, message: Vec::new(), asset: None, message_total: 0, asset_total: 0 }
    }

    /// Takes one message as it came. A message that is not a piece comes back as it is; a piece gives None until the one
    /// that completes its file or message.
    pub fn take(&mut self, msg: ServerMsg) -> Result<Option<ServerMsg>, WireError> {
        let ServerMsg::Chunk { of, total, data } = msg else {
            return Ok(Some(msg));
        };
        let total = usize::try_from(total).unwrap_or(usize::MAX);
        if total > self.limit {
            return Err(WireError::OverLimit { len: total, limit: self.limit });
        }
        let (buffer, pinned) = match of {
            ChunkOf::Message => (&mut self.message, &mut self.message_total),
            ChunkOf::Asset(digest) => {
                let (current, buffer) = self.asset.get_or_insert_with(|| (digest, Vec::new()));
                if *current != digest {
                    return Err(WireError::BadChunk);
                }
                (buffer, &mut self.asset_total)
            }
        };
        if buffer.is_empty() {
            *pinned = total;
        } else if total != *pinned {
            return Err(WireError::BadChunk);
        }
        if data.is_empty() || data.len() > total.saturating_sub(buffer.len()) {
            return Err(WireError::BadChunk);
        }
        // One allocation for the whole thing, so no copy is made as it grows.
        buffer.reserve_exact(total - buffer.len());
        buffer.extend_from_slice(&data);
        if buffer.len() < total {
            return Ok(None);
        }
        match of {
            ChunkOf::Message => {
                let bytes = std::mem::take(&mut self.message);
                match decode_within::<ServerMsg>(&bytes, self.limit)? {
                    ServerMsg::Chunk { .. } => Err(WireError::BadChunk),
                    msg => Ok(Some(msg)),
                }
            }
            ChunkOf::Asset(digest) => Ok(self.asset.take().map(|(_, data)| ServerMsg::AssetBytes { digest, data })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(mut out: Outgoing) -> Vec<ServerMsg> {
        let mut msgs = Vec::new();
        loop {
            let (wire, last) = out.next_wire().unwrap();
            msgs.push(crate::decode(&wire).unwrap());
            if last {
                return msgs;
            }
        }
    }

    #[test]
    fn a_large_file_and_a_large_message_are_put_back_together() {
        let data: Vec<u8> = (0..CHUNK_BYTES * 2 + 5).map(|i| (i % 253) as u8).collect();
        let font = ServerMsg::Font { data: data.clone() };
        let file = ServerMsg::AssetBytes { digest: [4; 32], data: data.clone() };
        let mut assembler = Assembler::new(DEFAULT_MAX_ASSET_BYTES);
        let encoded = crate::encode(&font).unwrap();
        for (out, whole) in [(Outgoing::message(encoded), font), (Outgoing::asset([4; 32], data), file)] {
            let msgs = pieces(out);
            assert_eq!(msgs.len(), 3);
            let got: Vec<ServerMsg> = msgs.into_iter().filter_map(|m| assembler.take(m).unwrap()).collect();
            assert_eq!(got, vec![whole]);
        }
    }

    #[test]
    fn a_piece_leaves_the_link_free_soon() {
        let mut out = Outgoing::asset([1; 32], vec![0; 1 << 20]);
        loop {
            let (wire, last) = out.next_wire().unwrap();
            assert!(wire.len() <= 64 * 1024 + 64, "a piece of {} bytes", wire.len());
            if last {
                break;
            }
        }
    }

    #[test]
    fn the_first_piece_fixes_the_total() {
        let chunk = |of, total| ServerMsg::Chunk { of, total, data: vec![0; 2] };
        for of in [ChunkOf::Message, ChunkOf::Asset([1; 32])] {
            for total in [4, 8] {
                let mut assembler = Assembler::new(100);
                assert_eq!(assembler.take(chunk(of, 6)), Ok(None));
                assert_eq!(assembler.take(chunk(of, total)), Err(WireError::BadChunk), "a total of {total} after 6");
            }
        }
    }

    #[test]
    fn a_total_over_the_limit_or_more_bytes_than_the_total_are_refused() {
        let chunk = |total, data| ServerMsg::Chunk { of: ChunkOf::Message, total, data };
        assert_eq!(Assembler::new(10).take(chunk(11, vec![0])), Err(WireError::OverLimit { len: 11, limit: 10 }));
        assert_eq!(Assembler::new(10).take(chunk(2, vec![0; 3])), Err(WireError::BadChunk));
        assert_eq!(Assembler::new(10).take(chunk(2, vec![])), Err(WireError::BadChunk));
    }
}
