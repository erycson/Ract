//! The client of remote rendering (step 3 of `core/docs/REMOTE.md`). It connects to a `ract-server`, keeps the display list
//! the server sends, and sends back the input. It has no JS engine.
//!
//! `Client` is the connection without a window: the tests and the measurements use it. The binary adds a window (Windows),
//! which draws the list with `aura-render`.

pub mod measure;

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use aura_render::DisplayCommand;
use ract_net::Link;
use ract_remote::{decode, encode, ClientMsg, Event, InputEvent, Mirror, ServerMsg};

/// What a poll took in: the bytes of each kind of message, and how many frames.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Received {
    pub frame_bytes: usize,
    pub frames: usize,
    pub image_bytes: usize,
    /// Font files and the sans family.
    pub font_bytes: usize,
}

impl Received {
    fn add(&mut self, other: Received) {
        self.frame_bytes += other.frame_bytes;
        self.frames += other.frames;
        self.image_bytes += other.image_bytes;
        self.font_bytes += other.font_bytes;
    }
}

/// A connection to a server, with the client's copy of what it sends.
pub struct Client {
    link: Link,
    mirror: Mirror,
    seq: u64,
}

impl Client {
    /// Connects and sends the `Hello` that gives the window's size in device pixels and its scale factor.
    pub fn connect(addr: SocketAddr, width: u32, height: u32, scale: f32) -> Result<Self, String> {
        let mut link = Link::connect(addr).map_err(|e| e.to_string())?;
        link.queue(encode(&ClientMsg::Hello { width, height, scale }).map_err(|e| e.to_string())?);
        link.service().map_err(|e| e.to_string())?;
        Ok(Self { link, mirror: Mirror::default(), seq: 0 })
    }

    /// Sends one input event, with the next sequence number, and returns that number.
    pub fn send(&mut self, event: Event) -> Result<u64, String> {
        self.seq += 1;
        let bytes = encode(&ClientMsg::Input(InputEvent { seq: self.seq, event })).map_err(|e| e.to_string())?;
        self.link.queue(bytes);
        self.link.service().map_err(|e| e.to_string())?;
        Ok(self.seq)
    }

    /// Writes what is queued and applies every message that has arrived. Never blocks.
    pub fn poll(&mut self) -> Result<Received, String> {
        self.link.service().map_err(|e| e.to_string())?;
        let mut got = Received::default();
        while let Some(bytes) = self.link.recv().map_err(|e| e.to_string())? {
            let len = bytes.len();
            let msg: ServerMsg = decode(&bytes).map_err(|e| e.to_string())?;
            match msg {
                ServerMsg::Frame(_) => {
                    got.frame_bytes += len;
                    got.frames += 1;
                }
                ServerMsg::Image(_) => got.image_bytes += len,
                ServerMsg::Font { .. } | ServerMsg::Sans { .. } => got.font_bytes += len,
            }
            self.mirror.apply(msg).map_err(|e| e.to_string())?;
        }
        Ok(got)
    }

    /// Polls until a frame has arrived, and returns what the polls took in on the way. Fails after `timeout`.
    pub fn wait_frame(&mut self, timeout: Duration) -> Result<Received, String> {
        let deadline = Instant::now() + timeout;
        let mut got = Received::default();
        loop {
            got.add(self.poll()?);
            if got.frames > 0 {
                return Ok(got);
            }
            if Instant::now() >= deadline {
                return Err("no frame arrived in time".to_string());
            }
            std::thread::sleep(Duration::from_micros(500));
        }
    }

    /// The client's copy of the server's output: the display list to draw, and the fonts to register.
    pub fn mirror(&self) -> &Mirror {
        &self.mirror
    }

    pub fn mirror_mut(&mut self) -> &mut Mirror {
        &mut self.mirror
    }
}

/// The centre of the first text drawn as `label`, where a pointer lands on it.
pub fn text_centre(display: &[DisplayCommand], label: &str) -> Option<(f32, f32)> {
    display.iter().find_map(|cmd| match cmd {
        DisplayCommand::Text { rect, text, .. } if text == label => Some((rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)),
        _ => None,
    })
}

/// The text drawn on the screen, in order, for tests and for the measurements.
pub fn texts(display: &[DisplayCommand]) -> Vec<String> {
    display
        .iter()
        .filter_map(|cmd| match cmd {
            DisplayCommand::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}
