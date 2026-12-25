//! Wire protocol of remote rendering (step 1 of `core/docs/REMOTE.md`): the display list of an app goes to a client that
//! draws it, and the client's input comes back. This crate has the types and their encoding only, with no socket: the
//! transport is `ract-net`.
//!
//! The server sends `ServerMsg`s. The fonts the app loads and its sans family go first, as `Font` and `Sans`. Each image's
//! pixels go once per connection as an `ImageMsg` (`ImageSender`). Then comes one `FrameUpdate` per display list
//! (`FrameSender`), which refers to images by key and carries no pixels. The client sends `ClientMsg`s: a `Hello` first, with
//! the protocol version it speaks (`PROTOCOL_VERSION`) and its window size, then `InputEvent`s, which the server runs through
//! an `InputGate`. A server of another version refuses the connection with a close frame (`version_refusal`).
//!
//! A server in `PointerMode::Tree`, which is the default, sends the screen's tree in place of its display list: `Tree`, one `TreeUpdate` per
//! screen that changed (`tree`). The client lays it out, draws it and resolves its interaction itself, and sends an `Act`
//! only for what the app's code has to run. A paragraph's run says which of its text the app's inline elements hear the
//! pointer over (`tree::PointerSpan`). Images and fonts travel as they do with a display list.
//!
//! An asset file the developer keeps on the client, or at a URL, goes as a reference instead: `FontRef` and `ImageRef`
//! name the file's path and digest and where to get it (`asset`). The client takes the bytes from there, checks the
//! digest, and asks the server with `ClientMsg::Want` only if it cannot; the server answers with `AssetBytes`.
//!
//! Messages are encoded with postcard, the format `ract-css` already uses. `encode` and `decode` refuse anything over
//! `MAX_MESSAGE_BYTES`; what is larger goes in pieces (`transfer`), and a decoded message is checked again by the receiver (`Screen::apply`, `ImageStore::insert`,
//! `InputGate::admit`, `check_resize`), since the peer is untrusted.

mod asset;
mod command;
mod decode;
mod edit;
mod frame;
mod input;
mod mirror;
mod transfer;
pub mod tree;

pub use asset::{asset_url, is_safe_path, parse_rule, parse_source, AssetPolicy, Digest, Source, Via};
pub use command::{Cmd, ImageMsg, ImageSender, ImageStore, Rect, StoredImage};
pub use decode::DecodeQueue;
pub use edit::TextEdit;
pub use frame::{FrameSender, FrameUpdate, Screen, MAX_FRAME_COMMANDS};
pub use input::{check_resize, Button, Event, InputEvent, InputGate};
pub use mirror::{Mirror, Need};
pub use transfer::{Assembler, ChunkOf, Outgoing, CHUNK_BYTES, DEFAULT_MAX_ASSET_BYTES};
pub use tree::{Act, TreeUpdate};

use std::fmt;

use serde::{de::DeserializeOwned, Deserialize, Serialize};

/// The largest encoded message `encode` produces and `decode` reads, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
/// The largest message a server takes from a client. What a client says is input and requests, all far smaller.
pub const MAX_CLIENT_MESSAGE_BYTES: usize = 64 * 1024;

/// The length of a session token, in bytes: 256 random bits.
pub const TOKEN_BYTES: usize = 32;

/// The version of this wire protocol, which the client sends in its `Hello`. It changes whenever a message's encoding or
/// meaning changes. A server with another version refuses the connection (see `version_refusal`).
pub const PROTOCOL_VERSION: u32 = 8;

/// The secret that lets a client resume its session after its connection drops. It is never printed: `Debug` hides it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token(pub Vec<u8>);

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Token(redacted, {} bytes)", self.0.len())
    }
}

/// How a connection's session began. `Resumed` means the session the client had is back, with its state, and the input
/// before `input_seq` has run. `New` is a first session. `Expired` is a new session because the old one was not there any
/// more: it was dropped for too long, or the token was never valid. The client has to start again from the new frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resume {
    New,
    Resumed,
    Expired,
}

/// How the input reaches the server, as the server is set up (`ract-server --pointer`). `Tree` is the default: the server
/// sends the screen's tree, not a display list, and the client runs the engine on it and sends an `Act` where the app has a
/// handler. In the other two the server sends display lists. In `Events` the client resolves the hover states and the
/// selects it can, and sends the server the pointer only where a box takes it. `Stream` sends every input as it happens,
/// and the server paints every state: the client resolves nothing itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PointerMode {
    Events,
    Stream,
    /// Last in the enum, so the earlier modes keep their numbers on the wire.
    #[default]
    Tree,
}

/// A message from the server to the client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ServerMsg {
    /// The first message of every connection: the session's token, how the session began, the last input number the
    /// session has run (0 for a new one), and how the input reaches the server.
    Welcome { token: Token, resume: Resume, input_seq: u64, pointer: PointerMode },
    Image(ImageMsg),
    Frame(FrameUpdate),
    /// Font file bytes, as the app's `@font-face` gave them (WOFF and WOFF2 included), in the order the server registered
    /// them. The client registers them in the same order, before the frame that draws with them.
    Font { data: Vec<u8> },
    /// The sans-serif family to draw with from now on.
    Sans { family: String },
    /// The server has run the pointer input numbered `seq`. A client sends one pointer move at a time and waits for this
    /// before it sends the next. Last in the enum, so the earlier messages keep their numbers on the wire.
    Ack { seq: u64 },
    /// A font file the client takes from `via`, in place of `Font`. `path` names it in the app's folder and `digest` is its
    /// SHA-256. It keeps its place in the order of the fonts. Appended after `Ack`, so the earlier numbers do not change.
    FontRef { path: String, digest: Digest, via: Via },
    /// An image whose pixels the client takes from `via`, in place of `Image`: the file at `path`, which decodes to the
    /// pixels of `key` at `width` x `height`. Appended after `FontRef`.
    ImageRef { key: u64, width: u32, height: u32, path: String, digest: Digest, via: Via },
    /// The bytes of a file the client asked for with `ClientMsg::Want`.
    AssetBytes { digest: Digest, data: Vec<u8> },
    /// The server cannot send that file, with a short reason. The client stops waiting for it and draws without it.
    AssetUnavailable { digest: Digest, reason: String },
    /// A piece of a file or of a message too large for one (see `transfer`). `total` is the length of the whole, and the
    /// pieces of one come in order.
    Chunk { of: ChunkOf, total: u64, data: Vec<u8> },
    /// A screen, in `PointerMode::Tree`: what the client lacks of its tree. The images and fonts it uses go before it. An
    /// input or act that left the screen as it was has no update, so an `Ack` with its number answers it. Appended after
    /// `Chunk`.
    Tree(TreeUpdate),
}

/// A message from the client to the server. The first one must be `Hello`, which gives the window the session lays out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    /// The protocol version the client speaks, the window's size in device pixels, its scale factor, and the token of the
    /// session to resume, if the client has one. `max_asset_bytes` is the largest file or message the client takes: the server
    /// sends nothing over it, or over its own limit if that is smaller.
    Hello { version: u32, width: u32, height: u32, scale: f32, resume: Option<Token>, max_asset_bytes: u64 },
    Input(InputEvent),
    /// The client could not get the file with this digest from its own source, so the server sends its bytes. Appended
    /// after `Input`.
    Want { digest: Digest },
    /// What the user did where the app has a handler, in `PointerMode::Tree`. It shares the numbers of the `InputEvent`s,
    /// so `Welcome::input_seq` covers both. Appended after `Want`.
    Act(Act),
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
    /// A file or message of `len` bytes sent in pieces is over the receiver's limit.
    OverLimit { len: usize, limit: usize },
    /// A piece that does not fit the ones before it.
    BadChunk,
    /// The bytes of an asset do not hash to the digest they came with.
    DigestMismatch { digest: Digest },
    /// A display list of more commands than `MAX_FRAME_COMMANDS`.
    TooManyCommands { count: usize },
    /// A screen tree, or an update of one, that breaks a rule of `tree`.
    BadTree(&'static str),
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
            WireError::OverLimit { len, limit } => write!(f, "{len} bytes are over the {limit} byte limit for one asset"),
            WireError::BadChunk => write!(f, "a piece that does not fit the ones before it"),
            WireError::DigestMismatch { .. } => write!(f, "the bytes of an asset do not match its digest"),
            WireError::TooManyCommands { count } => {
                write!(f, "a display list of {count} commands is over the {MAX_FRAME_COMMANDS} limit")
            }
            WireError::BadTree(why) => write!(f, "a bad screen tree: {why}"),
        }
    }
}

impl std::error::Error for WireError {}

/// Encodes a message with postcard. A message over `MAX_MESSAGE_BYTES` is an error, so a sender cannot send what the
/// receiver would refuse.
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, WireError> {
    encode_within(msg, MAX_MESSAGE_BYTES)
}

/// `encode` with another limit, for a message that goes in pieces.
pub fn encode_within<T: Serialize>(msg: &T, limit: usize) -> Result<Vec<u8>, WireError> {
    let bytes = postcard::to_allocvec(msg).map_err(|e| WireError::Codec(e.to_string()))?;
    if bytes.len() > limit {
        return Err(WireError::TooLarge { len: bytes.len() });
    }
    Ok(bytes)
}

/// Decodes a message. The size is checked before anything is read, and bytes left over after the message are an error.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError> {
    decode_within(bytes, MAX_MESSAGE_BYTES)
}

/// `decode` with another limit, for a message that came in pieces.
pub fn decode_within<T: DeserializeOwned>(bytes: &[u8], limit: usize) -> Result<T, WireError> {
    if bytes.len() > limit {
        return Err(WireError::TooLarge { len: bytes.len() });
    }
    let (msg, rest) = postcard::take_from_bytes(bytes).map_err(|e| WireError::Codec(e.to_string()))?;
    if !rest.is_empty() {
        return Err(WireError::Codec(format!("{} bytes after the message", rest.len())));
    }
    Ok(msg)
}

/// The close reason a server gives a client whose `Hello` has another `PROTOCOL_VERSION`. It names the server's version, so
/// the client can say which two versions met (see `refused_version`).
pub fn version_refusal(server: u32) -> String {
    format!("protocol version {server}")
}

/// The server's protocol version, if `reason` is the close reason of a `version_refusal`.
pub fn refused_version(reason: &str) -> Option<u32> {
    reason.strip_prefix("protocol version ")?.parse().ok()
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
            ServerMsg::Ack { seq: 12 },
            ServerMsg::Welcome {
                token: Token(vec![7; TOKEN_BYTES]),
                resume: Resume::Resumed,
                input_seq: 9,
                pointer: PointerMode::Events,
            },
            ServerMsg::Welcome {
                token: Token(vec![7; TOKEN_BYTES]),
                resume: Resume::New,
                input_seq: 0,
                pointer: PointerMode::Stream,
            },
            ServerMsg::Welcome {
                token: Token(vec![7; TOKEN_BYTES]),
                resume: Resume::New,
                input_seq: 0,
                pointer: PointerMode::Tree,
            },
        ];
        for msg in msgs {
            assert_eq!(decode::<ServerMsg>(&encode(&msg).unwrap()).unwrap(), msg);
        }
        for resume in [None, Some(Token(vec![1; TOKEN_BYTES]))] {
            let hello = ClientMsg::Hello { version: PROTOCOL_VERSION, width: 1600, height: 1000, scale: 1.25, resume, max_asset_bytes: 1 };
            assert_eq!(decode::<ClientMsg>(&encode(&hello).unwrap()).unwrap(), hello);
        }
    }

    #[test]
    fn a_version_refusal_names_the_server_version() {
        assert_eq!(refused_version(&version_refusal(7)), Some(7));
        assert_eq!(refused_version("the connection is closed"), None);
        assert_eq!(refused_version("protocol version x"), None);
    }

    #[test]
    fn asset_references_and_bytes_round_trip() {
        let digest = [9u8; 32];
        let msgs = [
            ServerMsg::FontRef { path: "fonts/a.woff2".to_string(), digest, via: Via::Local },
            ServerMsg::ImageRef {
                key: 4,
                width: 2,
                height: 3,
                path: "img/a.png".to_string(),
                digest,
                via: Via::Url("https://cdn.example.com/app".to_string()),
            },
            ServerMsg::AssetBytes { digest, data: vec![1, 2, 3] },
            ServerMsg::AssetUnavailable { digest, reason: "gone".to_string() },
        ];
        for msg in msgs {
            assert_eq!(decode::<ServerMsg>(&encode(&msg).unwrap()).unwrap(), msg);
        }
        let want = ClientMsg::Want { digest };
        assert_eq!(decode::<ClientMsg>(&encode(&want).unwrap()).unwrap(), want);
    }

    #[test]
    fn a_tree_and_an_act_round_trip_and_keep_their_place_in_the_enums() {
        let mut builder = tree::TreeBuilder::new();
        let style = builder.style(&aura_layout::Style::default());
        builder.leaf(tree::Node::Span { style, text: "hi".to_string() });
        let update = tree::TreeSender::default().update(&mut builder.finish(), 5).unwrap().unwrap();
        let msg = ServerMsg::Tree(update);
        let bytes = encode(&msg).unwrap();
        assert_eq!(bytes[0], 11, "appended after Chunk");
        assert_eq!(decode::<ServerMsg>(&bytes).unwrap(), msg);
        let chunk = ServerMsg::Chunk { of: ChunkOf::Message, total: 1, data: vec![0] };
        assert_eq!(encode(&chunk).unwrap()[0], 10, "the earlier messages keep their numbers");

        let act = ClientMsg::Act(Act { target: tree::Target(1), frame: 2, seq: 3, kind: tree::ActKind::Choose { index: 4, value: "d".into() } });
        let bytes = encode(&act).unwrap();
        assert_eq!(bytes[0], 3, "appended after Want");
        assert_eq!(decode::<ClientMsg>(&bytes).unwrap(), act);
        assert_eq!(encode(&ClientMsg::Want { digest: [0; 32] }).unwrap()[0], 2);
        assert_eq!(encode(&[PointerMode::Events, PointerMode::Stream, PointerMode::Tree]).unwrap(), [0, 1, 2]);
    }

    #[test]
    fn a_token_is_not_printed() {
        let token = Token(vec![0xAB; TOKEN_BYTES]);
        let shown = format!(
            "{token:?} {:?}",
            ServerMsg::Welcome { token: token.clone(), resume: Resume::New, input_seq: 0, pointer: PointerMode::Events }
        );
        assert!(!shown.contains("ab") && !shown.contains("AB") && !shown.contains("171"), "{shown}");
        assert!(shown.contains("redacted"));
    }

    #[test]
    fn truncated_bytes_an_unknown_variant_and_trailing_bytes_are_errors() {
        let bytes = encode(&frame_with(text("hello".to_string()))).unwrap();
        assert!(matches!(decode::<ServerMsg>(&bytes[..bytes.len() - 1]), Err(WireError::Codec(_))), "truncated");
        // ServerMsg has no variant of index 127, the last that takes one byte.
        assert!(matches!(decode::<ServerMsg>(&[127]), Err(WireError::Codec(_))), "unknown variant");
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(matches!(decode::<ServerMsg>(&extra), Err(WireError::Codec(_))), "trailing byte");
        assert!(decode::<ServerMsg>(&bytes).is_ok());
    }
}
