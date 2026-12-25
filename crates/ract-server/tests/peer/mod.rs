//! A raw client with no client library, for the tests that look at a session from outside.

// Each test program uses its own part of this.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::thread;
use std::time::{Duration, Instant};

use aura_render::DisplayCommand;
use ract_net::{Heartbeat, Link};
use ract_remote::{decode, encode, Assembler, Button, ClientMsg, Event, InputEvent, Mirror, PointerMode, Resume, ServerMsg, Token, PROTOCOL_VERSION};

/// What the server said about a connection's session in its welcome.
pub struct Welcome {
    pub token: Token,
    pub resume: Resume,
    pub input_seq: u64,
    pub pointer: PointerMode,
}

/// A client with no window: a connection, the mirror it draws into, and the heartbeat it keeps.
pub struct Peer {
    pub link: Link,
    pub mirror: Mirror,
    pub heartbeat: Heartbeat,
    assembler: Assembler,
}

impl Peer {
    /// Connects, says hello with `resume`, and waits for the welcome. Fails if the server closes the connection instead, as it
    /// does for a token that is live.
    pub fn connect(addr: SocketAddr, resume: Option<Token>) -> Result<(Peer, Welcome), String> {
        Self::over(Link::connect(addr).map_err(|e| e.to_string())?, resume)
    }

    /// As `connect`, with a credential.
    pub fn connect_as(addr: SocketAddr, credential: &str, resume: Option<Token>) -> Result<(Peer, Welcome), String> {
        let bearer = format!("Bearer {credential}");
        let link = Link::connect_with(&addr.into(), None, &[("Authorization", &bearer)]).map_err(|e| e.to_string())?;
        Self::over(link, resume)
    }

    /// `connect`, over a connection that is already open.
    pub fn over(link: Link, resume: Option<Token>) -> Result<(Peer, Welcome), String> {
        let mut peer = Peer { link, mirror: Mirror::default(), heartbeat: Heartbeat::default(), assembler: Assembler::new(usize::MAX) };
        let hello = ClientMsg::Hello { version: PROTOCOL_VERSION, width: 400, height: 300, scale: 1.0, resume, max_asset_bytes: u64::MAX };
        peer.link.queue(encode(&hello).map_err(|e| e.to_string())?);
        // The app starts before the welcome, and may take the whole of its turn limit to do it. `ract-client` waits longer.
        let deadline = Instant::now() + Duration::from_secs(60);
        let msg = peer.next(deadline)?.ok_or_else(|| "no welcome in time".to_string())?;
        match msg {
            ServerMsg::Welcome { token, resume, input_seq, pointer } => {
                peer.mirror.begin(resume == Resume::Resumed);
                Ok((peer, Welcome { token, resume, input_seq, pointer }))
            }
            other => Err(format!("the first message was not a welcome: {other:?}")),
        }
    }

    /// The next whole message from the server, or `None` if none came before `deadline`. The socket is serviced and the heartbeat
    /// kept on every call, as a live client does.
    pub fn next(&mut self, deadline: Instant) -> Result<Option<ServerMsg>, String> {
        loop {
            self.link.service().map_err(|e| e.to_string())?;
            self.link.keep_alive(self.heartbeat).map_err(|e| e.to_string())?;
            if let Some(bytes) = self.link.recv().map_err(|e| e.to_string())? {
                let msg: ServerMsg = decode(&bytes).map_err(|e| e.to_string())?;
                match self.assembler.take(msg).map_err(|e| e.to_string())? {
                    Some(msg) => return Ok(Some(msg)),
                    None => continue,
                }
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Sends one input event with its number.
    pub fn send(&mut self, seq: u64, event: Event) {
        let bytes = encode(&ClientMsg::Input(InputEvent { seq, event })).expect("an input event encodes");
        self.link.queue(bytes);
    }

    /// Presses and releases the left button on the centre of the text `label`, with the numbers `seq` and `seq + 1`.
    pub fn click(&mut self, seq: u64, label: &str) {
        let (x, y) = centre(self.mirror.display(), label).expect("the label is on screen");
        self.send(seq, Event::PointerDown { button: Button::Left, x, y });
        self.send(seq + 1, Event::PointerUp { button: Button::Left, x, y });
    }

    /// Applies what the server sends until `text` is on screen.
    pub fn wait_for_text(&mut self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !has_text(self.mirror.display(), text) {
            assert!(Instant::now() < deadline, "no frame showed {text:?}");
            if let Some(msg) = self.next(deadline).expect("the connection") {
                self.mirror.apply(msg).expect("a message the mirror takes");
            }
        }
    }

    /// Applies what the server sends for `span`.
    pub fn read_for(&mut self, span: Duration) {
        let end = Instant::now() + span;
        while Instant::now() < end {
            if let Some(msg) = self.next(end).expect("the connection") {
                self.mirror.apply(msg).expect("a message the mirror takes");
            }
        }
    }
}

/// Runs `work`, and `read` over and over until it is done. A live client always reads: the server drops one that is silent for
/// a few seconds, and starting a session or a program may take longer than that on a loaded machine.
pub fn meanwhile<T: Send>(mut read: impl FnMut(), work: impl FnOnce() -> T + Send) -> T {
    thread::scope(|scope| {
        let work = scope.spawn(work);
        while !work.is_finished() {
            read();
        }
        work.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

pub fn has_text(display: &[DisplayCommand], label: &str) -> bool {
    display.iter().any(|cmd| matches!(cmd, DisplayCommand::Text { text, .. } if text.as_str() == label))
}

pub fn centre(display: &[DisplayCommand], label: &str) -> Option<(f32, f32)> {
    display.iter().find_map(|cmd| match cmd {
        DisplayCommand::Text { rect, text, .. } if text.as_str() == label => {
            Some((rect.x + rect.width / 2.0, rect.y + rect.height / 2.0))
        }
        _ => None,
    })
}

/// Resumes a session as a client does after a drop. The server may still hold the old connection for a moment, and it refuses
/// a live token, so the attempt is repeated until it is served.
pub fn reconnect(addr: SocketAddr, token: &Token) -> (Peer, Welcome) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match Peer::connect(addr, Some(token.clone())) {
            Ok(found) => return found,
            Err(e) => {
                assert!(Instant::now() < deadline, "no welcome to a resume: {e}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
