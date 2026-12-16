//! A headless session: an app runs with no window. Input arrives as `ract_remote` events, and each frame leaves as a
//! `FrameUpdate` with the images the client has not been sent yet. Layout and paint are the window's own, through
//! `FrameState`, and text is measured with the window's font handling, through `TextFonts`.

use std::rc::Rc;

use aura_core::runner::{FrameState, FrameText};
use aura_core::{ElementState, HookContext, MouseButton, Element, TextFonts, WindowEvent};
use ract_remote::{Button, Event, FrameSender, ImageSender, InputEvent, InputGate, ServerMsg, WireError};

use crate::{engine_root, startup_fonts, tick_app, AppHost, AppSource, JsEngine};

/// One app running with no window. See the module docs.
pub struct Session {
    host: Rc<AppHost>,
    root: Box<dyn FnMut(&mut HookContext, f64, f64, f64) -> Element>,
    text: TextFonts,
    frame: FrameState,
    size: (u32, u32),
    scale: f32,
    gate: InputGate,
    images: ImageSender,
    frames: FrameSender,
    /// Every font and sans family registered, in order. A resumed connection is sent all of them again.
    fonts: Vec<ServerMsg>,
    /// How many of `fonts` the current connection has been sent.
    fonts_sent: usize,
}

/// The window's text handling, with each font and sans family it takes noted in `fonts`, so that the session can send
/// them on to the client.
struct Recording<'a> {
    text: &'a mut TextFonts,
    fonts: &'a mut Vec<ServerMsg>,
}

impl FrameText for Recording<'_> {
    fn load_font(&mut self, data: Vec<u8>) {
        self.fonts.push(ServerMsg::Font { data: data.clone() });
        self.text.load_font(data);
    }

    fn use_sans_family(&mut self, family: &str) {
        self.fonts.push(ServerMsg::Sans { family: family.to_string() });
        self.text.use_sans_family(family);
    }

    fn measure(
        &mut self,
        text: &str,
        font_size: f32,
        font_weight: u16,
        line_height_ratio: f32,
        letter_spacing: f32,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        self.text.measure(text, font_size, font_weight, line_height_ratio, letter_spacing, max_width)
    }
}

impl Session {
    /// An app of `css` and `source` (named `filename`), laid out in a `width` x `height` window at `scale`.
    pub fn new(css: &str, source: &str, filename: &str, width: u32, height: u32, scale: f32) -> Result<Self, String> {
        let app = AppSource {
            css: css.to_string(),
            source: source.to_string(),
            filename: filename.to_string(),
            setup: Box::new(|_: &mut JsEngine| -> Result<(), String> { Ok(()) }),
        };
        let host = AppHost::start_at(app, (f64::from(width), f64::from(height), f64::from(scale)))?;
        // The fonts and the measure are set up as the window sets them, before the first frame.
        let mut text = TextFonts::new();
        text.set_scale(scale);
        let (faces, sans_family) = startup_fonts(&host);
        let mut fonts = Vec::new();
        for data in faces {
            fonts.push(ServerMsg::Font { data: data.clone() });
            text.register_font_bytes(data);
        }
        if let Some(family) = sans_family {
            text.set_sans_serif_family(&family);
            fonts.push(ServerMsg::Sans { family });
        }
        let frame = FrameState::new();
        host.attach_window(text.measurer(), Rc::clone(&frame.interaction.scroll_offsets), Rc::clone(&frame.fonts));
        Ok(Self {
            root: Box::new(engine_root(Rc::clone(&host))),
            host,
            text,
            frame,
            size: (width, height),
            scale,
            gate: InputGate::default(),
            images: ImageSender::default(),
            frames: FrameSender::default(),
            fonts,
            fonts_sent: 0,
        })
    }

    /// The last input number run, 0 if none. A resumed connection tells its client this.
    pub fn input_seq(&self) -> u64 {
        self.gate.last()
    }

    /// Starts the connection again from nothing, as a resumed client needs it: every font is sent again, every image is
    /// sent again, and the next frame is a full one. The app's state is kept, and so is the input gate.
    pub fn resync(&mut self) {
        self.images = ImageSender::default();
        self.frames = FrameSender::default();
        self.fonts_sent = 0;
    }

    /// Runs one input event, if the gate admits it. Returns whether a frame should follow: the event asked for one, or the
    /// app's state changed while it ran.
    pub fn apply(&mut self, input: &InputEvent) -> Result<bool, WireError> {
        if !self.gate.admit(input)? {
            return Ok(false);
        }
        let event = match input.event {
            Event::PointerMove { x, y } => WindowEvent::CursorMoved { x, y },
            Event::PointerDown { button, x, y } => {
                WindowEvent::MouseInput { button: mouse_button(button), state: ElementState::Pressed, x, y }
            }
            Event::PointerUp { button, x, y } => {
                WindowEvent::MouseInput { button: mouse_button(button), state: ElementState::Released, x, y }
            }
            Event::Wheel { dx, dy } => WindowEvent::MouseWheel { delta_x: dx, delta_y: dy },
            Event::Key { virtual_key, down } => WindowEvent::KeyInput {
                virtual_key,
                state: if down { ElementState::Pressed } else { ElementState::Released },
            },
            Event::Char { ch } => WindowEvent::CharInput(ch),
            Event::Resize { width, height, scale } => {
                self.size = (width, height);
                self.scale = scale;
                self.text.set_scale(scale);
                return Ok(true);
            }
        };
        let (redraw, _hint) = self.frame.input(&event);
        Ok(redraw || self.frame.dirty.get())
    }

    /// Runs the app's timers and jobs, and any reload, as the window does on each tick. Returns whether a frame should follow.
    pub fn pump(&mut self) -> bool {
        tick_app(&self.host)
    }

    /// The messages that bring the client up to the app as it is now, in the order to send them: the fonts registered
    /// since the last call (all of them after `resync`), the images the client has not been sent yet, and the frame. The frame is numbered even when
    /// nothing changed, so the client never sees a gap. Call it only when the messages will be sent: each call moves the
    /// session's record of what the client holds.
    pub fn next_frame(&mut self) -> Vec<ServerMsg> {
        let mut text = Recording { text: &mut self.text, fonts: &mut self.fonts };
        let (mut commands, refocus) = self.frame.draw(&mut *self.root, &mut text, self.size, self.scale);
        if refocus {
            // Focus moved while painting. The window draws again on its next redraw, so the session does the same.
            commands = self.frame.draw(&mut *self.root, &mut text, self.size, self.scale).0;
        }
        let mut out: Vec<ServerMsg> = self.fonts[self.fonts_sent..].to_vec();
        self.fonts_sent = self.fonts.len();
        out.extend(self.images.take_new(&commands).into_iter().map(ServerMsg::Image));
        out.push(ServerMsg::Frame(self.frames.update(&commands)));
        out
    }
}

fn mouse_button(button: Button) -> MouseButton {
    match button {
        Button::Left => MouseButton::Left,
        Button::Right => MouseButton::Right,
        Button::Middle => MouseButton::Middle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ract_remote::{Cmd, FrameUpdate, Screen};

    const APP: &str = r#"
        function App() {
            const [count, setCount] = React.useState(0);
            return (
                <div>
                    <span>Count {count}</span>
                    <button onClick={() => setCount(count + 1)}>Click</button>
                </div>
            );
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    fn texts(commands: &[Cmd]) -> Vec<String> {
        commands
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// The centre of the first text drawn as `label`, which is where a pointer lands on it.
    fn centre_of(screen: &Screen, label: &str) -> (f32, f32) {
        for cmd in screen.commands() {
            if let Cmd::Text { rect, text, .. } = cmd {
                if text == label {
                    return (rect.0.x + rect.0.width / 2.0, rect.0.y + rect.0.height / 2.0);
                }
            }
        }
        panic!("no text {label:?} on screen");
    }

    /// The frame among `msgs`, which must hold exactly one, and no image: this app draws none.
    fn frame_of(msgs: &[ServerMsg]) -> &FrameUpdate {
        assert!(!msgs.iter().any(|m| matches!(m, ServerMsg::Image(_))), "this app draws no images");
        let mut frames = msgs.iter().filter_map(|m| match m {
            ServerMsg::Frame(update) => Some(update),
            _ => None,
        });
        let frame = frames.next().expect("a frame");
        assert!(frames.next().is_none(), "one frame per call");
        frame
    }

    #[test]
    fn a_headless_session_draws_its_first_frame_and_the_next_after_a_click() {
        let mut session = Session::new("", APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();

        let msgs = session.next_frame();
        assert!(matches!(msgs.last(), Some(ServerMsg::Frame(_))), "the frame comes last");
        screen.apply(frame_of(&msgs)).unwrap();
        assert!(texts(screen.commands()).contains(&"Count 0".to_string()), "first frame: {:?}", texts(screen.commands()));

        let (x, y) = centre_of(&screen, "Click");
        let click = InputEvent { seq: 1, event: Event::PointerUp { button: Button::Left, x, y } };
        assert!(session.apply(&click).unwrap(), "a click asks for a frame");
        session.pump();

        let msgs = session.next_frame();
        let second = frame_of(&msgs);
        assert!(
            second.replace.iter().any(|cmd| matches!(cmd, Cmd::Text { text, .. } if text == "Count 1")),
            "the update carries the new count"
        );
        screen.apply(second).unwrap();
        assert!(texts(screen.commands()).contains(&"Count 1".to_string()));
    }

    #[test]
    fn a_resync_sends_the_whole_frame_again_and_keeps_the_input_gate() {
        let mut session = Session::new("", APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        let (x, y) = centre_of(&screen, "Click");
        let click = InputEvent { seq: 1, event: Event::PointerUp { button: Button::Left, x, y } };
        assert!(session.apply(&click).unwrap());
        session.pump();
        assert_eq!(session.input_seq(), 1);

        // A resumed connection starts from nothing: the whole frame comes again, numbered from 1.
        session.resync();
        let msgs = session.next_frame();
        let update = frame_of(&msgs);
        assert_eq!((update.seq, update.head, update.tail), (1, 0, 0));
        let mut resumed = Screen::default();
        resumed.apply(update).unwrap();
        assert!(texts(resumed.commands()).contains(&"Count 1".to_string()));

        // The click that already ran is a repeat, and the gate does not run it again.
        assert!(!session.apply(&click).unwrap());
    }
}
