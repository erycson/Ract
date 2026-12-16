//! Wire protocol of remote rendering (step 1 of `core/docs/REMOTE.md`): the display list of an app goes to a client that
//! draws it, and the client's input comes back. This crate has the types and their encoding only, with no socket: the
//! transport is `ract-net`.
//!
//! The server sends `ServerMsg`s. The fonts the app loads and its sans family go first, as `Font` and `Sans`. Each image's
//! pixels go once per connection as an `ImageMsg` (`ImageSender`). Then comes one `FrameUpdate` per display list
//! (`FrameSender`), which refers to images by key and carries no pixels. The client sends `ClientMsg`s: a `Hello` with its
//! window size first, then `InputEvent`s, which the server runs through an `InputGate`.
//!
//! Messages are encoded with postcard, the format `ract-css` already uses. `encode` and `decode` refuse anything over
//! `MAX_MESSAGE_BYTES`, and a decoded message is checked again by the receiver (`Screen::apply`, `ImageStore::insert`,
//! `InputGate::admit`, `check_resize`), since the peer is untrusted.

mod command;
mod frame;
mod input;
mod mirror;

pub use command::{Cmd, ImageMsg, ImageSender, ImageStore, Rect, StoredImage};
pub use frame::{FrameSender, FrameUpdate, Screen};
pub use input::{check_resize, Button, Event, InputEvent, InputGate};
pub use mirror::Mirror;

use serde::{de::DeserializeOwned, Deserialize, Serialize};

/// The largest encoded message `encode` produces and `decode` reads, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// A message from the server to the client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ServerMsg {
    Image(ImageMsg),
    Frame(FrameUpdate),
    /// Font file bytes, as the app's `@font-face` gave them (WOFF and WOFF2 included), in the order the server registered
    /// them. The client registers them in the same order, before the frame that draws with them.
    Font { data: Vec<u8> },
    /// The sans-serif family to draw with from now on.
    Sans { family: String },
}

/// A message from the client to the server. The first one must be `Hello`, which gives the window the session lays out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    /// The window's size in device pixels and its scale factor.
    Hello { width: u32, height: u32, scale: f32 },
    Input(InputEvent),
}

#[derive(Debug, Clone, PartialEq)]
pub enum WireError {
    /// A message of this many bytes is over `MAX_MESSAGE_BYTES`.
    TooLarge { len: usize },
    /// The bytes are not a valid message of the expected type: truncated, an unknown variant, or trailing data.
    Codec(String),
    /// An update arrived out of sequence: `expected` was next, `got` came.
    OutOfOrder { expected: u64, got: u64 },
    /// An update keeps more commands than the list it applies to has.
    OutOfRange { head: u32, tail: u32, previous: usize },
    /// The pixels of an image do not match its width and height.
    BadImage { key: u64 },
    /// An image arrived a second time on the same connection.
    ImageAlreadySent { key: u64 },
    /// A resize with a width, height or scale outside the accepted range.
    BadResize { width: u32, height: u32, scale: f32 },
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::TooLarge { len } => write!(f, "message of {len} bytes is over the {MAX_MESSAGE_BYTES} byte limit"),
            WireError::Codec(e) => write!(f, "invalid message: {e}"),
            WireError::OutOfOrder { expected, got } => write!(f, "update {got} arrived, {expected} was expected"),
            WireError::OutOfRange { head, tail, previous } => {
                write!(f, "update keeps {head} head and {tail} tail commands of a list of {previous}")
            }
            WireError::BadImage { key } => write!(f, "pixels of image {key} do not match its size"),
            WireError::ImageAlreadySent { key } => write!(f, "image {key} was already sent on this connection"),
            WireError::BadResize { width, height, scale } => {
                write!(f, "resize to {width}x{height} at scale {scale} is out of range")
            }
        }
    }
}

impl std::error::Error for WireError {}

/// Encodes a message with postcard. A message over `MAX_MESSAGE_BYTES` is an error, so a sender cannot send what the
/// receiver would refuse.
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, WireError> {
    let bytes = postcard::to_allocvec(msg).map_err(|e| WireError::Codec(e.to_string()))?;
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(WireError::TooLarge { len: bytes.len() });
    }
    Ok(bytes)
}

/// Decodes a message. The size is checked before anything is read, and bytes left over after the message are an error.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError> {
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(WireError::TooLarge { len: bytes.len() });
    }
    let (msg, rest) = postcard::take_from_bytes(bytes).map_err(|e| WireError::Codec(e.to_string()))?;
    if !rest.is_empty() {
        return Err(WireError::Codec(format!("{} bytes after the message", rest.len())));
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use aura_layout::{Align, Color};

    use super::*;

    fn text(text: String) -> Cmd {
        Cmd::Text {
            rect: Rect::default(),
            text,
            font_size: 12.0,
            font_weight: 400,
            rotation: (0.0, 0.0, 0.0),
            italic: false,
            underline: false,
            strikeout: false,
            line_height: 1.0,
            letter_spacing: 0.0,
            align: Align::Start,
            color: Color::BLACK,
        }
    }

    fn frame_with(cmd: Cmd) -> ServerMsg {
        ServerMsg::Frame(FrameUpdate { seq: 1, head: 0, tail: 0, replace: vec![cmd] })
    }

    #[test]
    fn a_message_over_the_limit_is_refused_both_ways() {
        // Decoding checks the size before it reads anything.
        let too_big = vec![0u8; MAX_MESSAGE_BYTES + 1];
        assert_eq!(decode::<FrameUpdate>(&too_big), Err(WireError::TooLarge { len: MAX_MESSAGE_BYTES + 1 }));
        // Encoding refuses what the receiver would refuse.
        let frame = frame_with(text("a".repeat(MAX_MESSAGE_BYTES)));
        assert!(matches!(encode(&frame), Err(WireError::TooLarge { len }) if len > MAX_MESSAGE_BYTES));
    }

    #[test]
    fn a_message_under_the_limit_round_trips() {
        let frame = frame_with(text("a".repeat(MAX_MESSAGE_BYTES / 2)));
        let bytes = encode(&frame).unwrap();
        assert_eq!(decode::<ServerMsg>(&bytes).unwrap(), frame);
    }

    #[test]
    fn fonts_the_sans_family_and_the_hello_round_trip() {
        let msgs = [
            ServerMsg::Font { data: vec![0, 1, 2, 255] },
            ServerMsg::Sans { family: "Inter, Arial".to_string() },
        ];
        for msg in msgs {
            assert_eq!(decode::<ServerMsg>(&encode(&msg).unwrap()).unwrap(), msg);
        }
        let hello = ClientMsg::Hello { width: 1600, height: 1000, scale: 1.25 };
        assert_eq!(decode::<ClientMsg>(&encode(&hello).unwrap()).unwrap(), hello);
    }

    #[test]
    fn truncated_bytes_an_unknown_variant_and_trailing_bytes_are_errors() {
        let bytes = encode(&frame_with(text("hello".to_string()))).unwrap();
        assert!(matches!(decode::<ServerMsg>(&bytes[..bytes.len() - 1]), Err(WireError::Codec(_))), "truncated");
        // Variant index 9 does not exist in ServerMsg.
        assert!(matches!(decode::<ServerMsg>(&[9]), Err(WireError::Codec(_))), "unknown variant");
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(matches!(decode::<ServerMsg>(&extra), Err(WireError::Codec(_))), "trailing byte");
        assert!(decode::<ServerMsg>(&bytes).is_ok());
    }
}
