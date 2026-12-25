//! A headless session: an app runs with no window. Input arrives as `ract_remote` events, and each frame leaves as a
//! `FrameUpdate` with the images the client has not been sent yet. Layout and paint are the window's own, through
//! `FrameState`, and text is measured with the window's font handling, through `TextFonts`.
//!
//! In `PointerMode::Tree` the session sends the tree of each screen instead (`next_tree`), and takes what the user did in it
//! as `Act`s (`act`). The client lays out, paints and tests the pointer, and the session lays out only what the app measures.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use aura_core::runner::{FontFile, FrameState, FrameText};
use aura_core::{ElementState, HookContext, MouseButton, Element, TextFonts, WindowEvent};
use ract_remote::{
    tree::{ActKind, Scroll, Tree, TreeSender, MAX_UPDATE_SCROLLS},
    Act, AssetPolicy, Button, Cmd, Digest, Event, FrameSender, ImageSender, InputEvent, InputGate, PointerMode, ServerMsg, WireError,
};

use crate::screen_tree::{screen_of, wire_scroll, Handlers};
use crate::{
    engine_root, find_asset, read_asset_at, startup_fonts, tick_app, AppHost, AppSource, Fault, JsEngine, JsLimits,
};

/// One font or sans family registered on the session. It is sent to a client as the message `font_message` makes of it.
enum FontItem {
    Face(FontFile),
    Sans(String),
}

/// The space after a scroll view's content, in CSS px, as `aura_render::scroll` adds it to the content's bottom. A session
/// cannot name that module, so the value is kept here, and a test holds it to the wheel's own range.
const SCROLL_TAIL: f32 = 12.0;

/// The most renders made before an input runs on them (see `Session::settle`). One is enough unless an effect of the render
/// sets state, which asks for another. An app whose every render asks for the next would never be done.
const SETTLE_RENDERS: usize = 4;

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
    fonts: Vec<FontItem>,
    /// How many of `fonts` the current connection has been sent.
    fonts_sent: usize,
    /// Where the client gets each file of the app, as the server set it (see `set_assets`).
    assets: AssetPolicy,
    /// The path of each file the client was sent a reference to, by digest. The client's request for a file's bytes is
    /// answered only from these, so a client reads no file the session has not named to it.
    referenced: HashMap<Digest, String>,
    /// Whether the session is in `PointerMode::Stream`: every input that runs gets a frame, whether or not the app changed.
    stream: bool,
    /// Whether the session is in `PointerMode::Tree`.
    tree_mode: bool,
    trees: TreeSender,
    /// The tree of the last screen rendered. None before the first, and after a `resync`, which has to build it again. Its nodes
    /// are gone once it is sent: only its styles stay, for the next one.
    tree: Option<Tree>,
    /// Whether `tree` was sent.
    tree_sent: bool,
    /// The closures of the last screen, by the target its nodes carry.
    handlers: Handlers,
    /// Whether the app reads the box of a node of the last screen, so the session lays it out.
    measured: bool,
    /// The scrolls the app has asked for since the last `next_tree`, which sends them with its tree.
    scrolls: Vec<Scroll>,
    /// The images met in the renders since the last `next_tree`, which sends them ahead of its tree.
    tree_images: Vec<ServerMsg>,
    /// The highest input number a `TreeUpdate` or an `Ack` has told the client of.
    acked: u64,
    /// Whether the client has moved a view since the last draw. The hit targets are the last draw's, so until a draw they
    /// are at the old offset, and a pointer input that tests them draws first.
    scrolled: bool,
    /// The scroll views of the last frame drawn, by id, with the furthest each can be moved: its content less its height.
    /// A client's scroll is taken only for these, and held to that range.
    scroll_limits: HashMap<String, f32>,
    /// The file each referenced digest was found at, with the path it was referenced by. `asset` reads that file again
    /// rather than search the app's folders, and searches again only when the file is gone or no longer has those bytes.
    resolved: RefCell<HashMap<Digest, (String, PathBuf)>>,
}

/// A window drawn from the app of a session with no client between them, which is what a client's screen is compared with.
/// Only tests and measurements use it.
#[doc(hidden)]
pub struct LocalWindow {
    pub frame: FrameState,
    fonts: usize,
}

impl Default for LocalWindow {
    fn default() -> Self {
        Self { frame: FrameState::new(), fonts: 0 }
    }
}

/// The window's text handling, with each font and sans family it takes noted in `fonts`, so that the session can send
/// them on to the client.
struct Recording<'a> {
    text: &'a mut TextFonts,
    fonts: &'a mut Vec<FontItem>,
}

impl FrameText for Recording<'_> {
    fn load_font(&mut self, font: FontFile) {
        self.fonts.push(FontItem::Face(font.clone()));
        self.text.load_font(font);
    }

    fn use_sans_family(&mut self, family: &str) {
        self.fonts.push(FontItem::Sans(family.to_string()));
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
        Self::with_limits(css, source, filename, width, height, scale, JsLimits::default(), "")
    }

    /// As `new`, with the app's JavaScript held to `limits`. A session whose app passes one has a `fault` and is to be
    /// ended; one that passes it while starting fails with `Fault::message`. The app finds `user` in `ract.user`: who the
    /// client is, or "" if that is not known.
    #[allow(clippy::too_many_arguments)]
    pub fn with_limits(
        css: &str,
        source: &str,
        filename: &str,
        width: u32,
        height: u32,
        scale: f32,
        limits: JsLimits,
        user: &str,
    ) -> Result<Self, String> {
        let user = user.to_string();
        let app = AppSource {
            css: css.to_string(),
            source: source.to_string(),
            filename: filename.to_string(),
            limits,
            setup: Box::new(move |engine: &mut JsEngine| engine.set_user(&user)),
        };
        let host = AppHost::start_at(app, (f64::from(width), f64::from(height), f64::from(scale)))?;
        // The fonts and the measure are set up as the window sets them, before the first frame.
        let mut text = TextFonts::new();
        text.set_scale(scale);
        let (faces, sans_family) = startup_fonts(&host);
        let mut fonts = Vec::new();
        for font in faces {
            fonts.push(FontItem::Face(font.clone()));
            text.register_font_bytes(font.data);
        }
        if let Some(family) = sans_family {
            text.set_sans_serif_family(&family);
            fonts.push(FontItem::Sans(family));
        }
        let mut frame = FrameState::new();
        // The client resolves the hover states that need no server, from the slots of each frame (see `Mirror::pointer`).
        frame.interaction.hover_slots = true;
        // The same goes for a select's popup: the client opens it from the options of the frame (see `Mirror::route`).
        frame.interaction.select_slots = true;
        // And the boxes that take a pointer handler are marked, so the client knows where the pointer must reach the server.
        frame.interaction.pointer_slots = true;
        // And each scroll view is marked, so the client can move the content of those with no listener itself.
        frame.interaction.scroll_regions = true;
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
            assets: AssetPolicy::default(),
            referenced: HashMap::new(),
            stream: false,
            tree_mode: false,
            trees: TreeSender::default(),
            tree: None,
            tree_sent: false,
            handlers: Handlers::default(),
            measured: false,
            scrolls: Vec::new(),
            tree_images: Vec::new(),
            acked: 0,
            scrolled: false,
            scroll_limits: HashMap::new(),
            resolved: RefCell::new(HashMap::new()),
        })
    }

    /// Sets where the client gets each file of the app: from the server, from its own folder, or from a URL (see
    /// `AssetPolicy`). The default is the server for every file.
    pub fn set_assets(&mut self, policy: AssetPolicy) {
        self.assets = policy;
    }

    /// The bytes of an asset the client asked for by its digest, if this session has named that file to the client and the
    /// file still has those bytes. Nothing else is read for a client.
    pub fn asset(&self, digest: &Digest) -> Option<Vec<u8>> {
        let path = self.referenced.get(digest)?;
        let known = self.resolved.borrow().get(digest).filter(|(p, _)| p == path).map(|(_, file)| file.clone());
        if let Some(file) = known {
            if let Some(bytes) = read_asset_at(&file, path, digest) {
                return Some(bytes);
            }
        }
        let (file, bytes) = find_asset(path, digest)?;
        self.resolved.borrow_mut().insert(*digest, (path.clone(), file));
        Some(bytes)
    }

    /// Sets how the input reaches this session. A new session is in `Events`, whatever the server's default: the frame marks
    /// the hover states, the selects and the pointer boxes that the client resolves. `Stream` marks none of them, so the client resolves nothing and the server
    /// paints every state, and every input that runs gets a frame. The scroll views are marked in both, so the session knows
    /// them; a `Stream` frame sends them with no mark. `Tree` is for a session driven by `next_tree` and `act`, and is set
    /// before the first of either.
    pub fn set_pointer_mode(&mut self, mode: PointerMode) {
        let events = mode == PointerMode::Events;
        self.frame.interaction.hover_slots = events;
        self.frame.interaction.select_slots = events;
        self.frame.interaction.pointer_slots = events;
        self.stream = mode == PointerMode::Stream;
        self.tree_mode = mode == PointerMode::Tree;
    }

    /// The limit the app passed, if any. Look after each call that runs the app: `apply`, `act`, `pump`,
    /// `next_frame` and `next_screen`.
    pub fn fault(&self) -> Option<Fault> {
        self.host.fault()
    }

    /// The last input number run, 0 if none. A resumed connection tells its client this.
    pub fn input_seq(&self) -> u64 {
        self.gate.last()
    }

    /// Starts the connection again from nothing, as a resumed client needs it: every font is sent again, every image is
    /// sent again, and the next frame is a full one. The app's state is kept, and so is the input gate. A scroll the app asked
    /// for is sent once, so one that went out before is not sent again, and one that did not goes with the next tree.
    pub fn resync(&mut self) {
        self.images = ImageSender::default();
        self.frames = FrameSender::default();
        self.fonts_sent = 0;
        self.trees.reset();
        self.tree = None;
        self.tree_images.clear();
        // The welcome of the connection carries the number.
        self.acked = self.gate.last();
    }

    /// Runs one input event, if the gate admits it. Returns whether a frame should follow: the event asked for one, or the
    /// app's state changed while it ran.
    pub fn apply(&mut self, input: &InputEvent) -> Result<bool, WireError> {
        if !self.gate.admit(input)? {
            return Ok(false);
        }
        // The client of a tree tests the pointer and the keys itself, and says what came of them with `Act`s.
        if self.tree_mode && !matches!(input.event, Event::Resize { .. } | Event::Scroll { .. }) {
            return Ok(false);
        }
        let redraw = self.run(input)?;
        // In stream mode every input that runs is painted, whether or not it changed the app.
        Ok(redraw || self.stream)
    }

    /// Runs the closure an act names, in `PointerMode::Tree`. Returns whether `next_tree` should follow: false for a repeat,
    /// and true for any other, since `next_tree` also answers an act that changed nothing.
    ///
    /// The closure is that of the last screen rendered, whatever `Act::frame` says, as an older one cannot run (see
    /// `Handlers`). A target keeps its node across renders, so an act on an older screen still finds its node. One whose
    /// node is gone runs nothing.
    ///
    /// Many acts may run before the next `next_tree`. A click, a key, an edit and a choice each see the state the one before
    /// left, as React renders between two such events: a changed app is rendered first, and nothing of that render is sent.
    pub fn act(&mut self, act: &Act) -> Result<bool, WireError> {
        if !self.tree_mode {
            return Err(WireError::BadTree("an act on a session that sends no tree"));
        }
        if !self.gate.admit_act(act) {
            return Ok(false);
        }
        if !matches!(act.kind, ActKind::Pointer { .. }) {
            self.settle(Self::render_tree);
        }
        self.handlers.run(act.target, &act.kind);
        Ok(true)
    }

    /// Makes the closures an input runs those of the app as it is now: `render` renders it while its state is ahead of its
    /// last render. An app that has not changed is not rendered.
    fn settle(&mut self, render: fn(&mut Self)) {
        for _ in 0..SETTLE_RENDERS {
            if !self.host.current().borrow_mut().is_dirty() {
                break;
            }
            render(self);
        }
    }

    /// Runs an input event the gate admitted. Returns whether the event asked for a frame, or the app's state changed while
    /// it ran.
    fn run(&mut self, input: &InputEvent) -> Result<bool, WireError> {
        // A pointer input is tested against the last draw's targets. After the client moved a view, those are at the old
        // offset, so the frame is drawn again first. The commands are not sent: the next frame is the one that goes up.
        if self.scrolled && tests_targets(&input.event) {
            self.draw_targets();
        }
        // Many inputs may run before the next frame. A press, a key or a choice sees the state the one before it left, as in
        // `act`.
        if is_discrete(&input.event) {
            self.settle(Self::draw_targets);
        }
        // A press or a wheel turn carries its pointer. In events mode the client does not send every move, so the server's
        // pointer is moved there first, and its hover state is the one the client shows.
        let mut moved = false;
        let at = match input.event {
            Event::PointerDown { x, y, .. }
            | Event::PointerUp { x, y, .. }
            | Event::Wheel { x, y, .. }
            | Event::Choose { x, y, .. } => Some((x, y)),
            _ => None,
        };
        if let Some((x, y)) = at {
            if self.frame.interaction.cursor_pos != (x, y) {
                moved = self.frame.input(&WindowEvent::CursorMoved { x, y }).0;
            }
        }
        let event = match input.event {
            Event::PointerMove { x, y } => WindowEvent::CursorMoved { x, y },
            Event::PointerDown { button, x, y } => {
                WindowEvent::MouseInput { button: mouse_button(button), state: ElementState::Pressed, x, y }
            }
            Event::PointerUp { button, x, y } => {
                WindowEvent::MouseInput { button: mouse_button(button), state: ElementState::Released, x, y }
            }
            Event::Wheel { dx, dy, .. } => WindowEvent::MouseWheel { delta_x: dx, delta_y: dy },
            Event::Key { virtual_key, down } => WindowEvent::KeyInput {
                virtual_key,
                state: if down { ElementState::Pressed } else { ElementState::Released },
            },
            Event::Char { ch } => WindowEvent::CharInput(ch),
            // A choice runs the select's handler, if the last frame had that option with that value. No window event does this.
            // A path runs each point it has in order, the pointer's own position last. Each point is a move, so every box the
            // path crossed gets its enter and its leave.
            Event::PointerPath { x, y, ref via } => {
                let mut redraw = false;
                for &(vx, vy) in via {
                    redraw |= self.frame.input(&WindowEvent::CursorMoved { x: vx, y: vy }).0;
                }
                redraw |= self.frame.input(&WindowEvent::CursorMoved { x, y }).0;
                return Ok(redraw || self.frame.dirty.get());
            }
            Event::Choose { select, index, ref value, .. } => {
                let ran = self.frame.choose(select as usize, index as usize, value);
                return Ok(moved || ran || self.frame.dirty.get());
            }
            Event::Resize { width, height, scale } => {
                self.size = (width, height);
                self.scale = scale;
                self.text.set_scale(scale);
                return Ok(true);
            }
            // The client moved this view's content itself, and says where to. The frame that follows is the server's view at
            // that offset, which the client checks its own against. Only a view the last frame drawn has is moved, and no
            // further than its content goes. A value that is not a number is no scroll.
            Event::Scroll { ref id, offset } => {
                let Some(&furthest) = self.scroll_limits.get(id) else {
                    return Ok(false);
                };
                if !offset.is_finite() {
                    return Ok(false);
                }
                let offset = offset.clamp(0.0, furthest);
                self.frame.interaction.scroll_offsets.borrow_mut().insert(id.clone(), offset);
                self.scrolled = true;
                return Ok(true);
            }
        };
        let (redraw, _hint) = self.frame.input(&event);
        Ok(moved || redraw || self.frame.dirty.get())
    }

    /// Runs the app's timers and jobs, and any reload, as the window does on each tick. Returns whether a frame should follow.
    pub fn pump(&mut self) -> bool {
        tick_app(&self.host)
    }

    /// When `pump` next has something to do. `None` when only an input or another thread can give it work: the latter
    /// says so through `on_work`.
    pub fn next_due(&self) -> Option<Instant> {
        self.host.current().borrow_mut().next_due()
    }

    /// The messages that bring the client up to the app as it is now, in the order to send them: the fonts registered
    /// since the last call (all of them after `resync`), the images the client has not been sent yet, and the frame. The frame is numbered even when
    /// nothing changed, so the client never sees a gap. Call it only when the messages will be sent: each call moves the
    /// session's record of what the client holds.
    pub fn next_frame(&mut self) -> Vec<ServerMsg> {
        let mut text = Recording { text: &mut self.text, fonts: &mut self.fonts };
        let (mut commands, refocus) = self.frame.draw(&mut *self.root, &mut text, self.size, self.scale);
        // A view the client moved brings its hover regions under the pointer, which did not move: the hover state is taken
        // again at the pointer over this draw's regions, and the frame is drawn with it.
        let rehover = self.scrolled && self.frame.interaction.rehover();
        if refocus || rehover {
            // Focus moved while painting. The window draws again on its next redraw, so the session does the same.
            commands = self.frame.draw(&mut *self.root, &mut text, self.size, self.scale).0;
        }
        self.scrolled = false;
        self.note_views(&mut commands, Cmd::from_display);
        let images = self.images.take_new(&commands, &self.assets);
        let mut out = self.assets_first(images);
        out.push(ServerMsg::Frame(self.frames.update(&commands)));
        out
    }

    /// The fonts the connection has not had, then `images`. The files the images name may be asked for from now on.
    fn assets_first(&mut self, images: Vec<ServerMsg>) -> Vec<ServerMsg> {
        let mut out: Vec<ServerMsg> = Vec::new();
        for item in &self.fonts[self.fonts_sent..] {
            out.push(font_message(&self.assets, &mut self.referenced, item));
        }
        self.fonts_sent = self.fonts.len();
        for image in &images {
            if let ServerMsg::ImageRef { path, digest, .. } = image {
                self.referenced.insert(*digest, path.clone());
            }
        }
        out.extend(images);
        out
    }

    /// `next_frame` for `PointerMode::Tree`: the fonts and images as there, then what the client lacks of the screen's tree.
    /// A screen that did not change sends no tree, and an `Ack` if an input ran since the last answer, so every input is
    /// answered by one of the two. Every message must be sent, or `resync` called.
    ///
    /// The screen is laid out only if the app measures a node of it, for the boxes the app then reads. The client makes its
    /// own layout, from the same tree and fonts at the same window size. An error is a screen over the limits of
    /// `ract_remote::tree`, which no client takes.
    pub fn next_tree(&mut self) -> Result<Vec<ServerMsg>, WireError> {
        self.render_tree();
        let images = std::mem::take(&mut self.tree_images);
        let mut out = self.assets_first(images);
        let ran = self.gate.last();
        let scrolls = std::mem::take(&mut self.scrolls);
        let update = if std::mem::replace(&mut self.tree_sent, true) {
            Ok(self.trees.scroll(ran, scrolls))
        } else {
            let tree = self.tree.as_mut().expect("built above when there was none");
            self.trees.update_and_scroll(tree, ran, scrolls)
        };
        match update {
            Ok(Some(update)) => out.push(ServerMsg::Tree(update)),
            Ok(None) if ran > self.acked => out.push(ServerMsg::Ack { seq: ran }),
            Ok(None) => {}
            Err(e) => {
                // The images and fonts are not sent either.
                self.resync();
                return Err(e);
            }
        }
        self.acked = ran;
        Ok(out)
    }

    /// Renders the app, and takes the tree and the closures of the screen if it changed. Nothing is sent, and what the client
    /// holds is not touched: `next_tree` sends the difference from there to the last screen rendered.
    fn render_tree(&mut self) {
        let mut text = Recording { text: &mut self.text, fonts: &mut self.fonts };
        let root = self.frame.render(&mut *self.root, &mut text, self.size, self.scale);
        let changed = !self.frame.cx.root_unchanged() || self.tree.is_none();
        if changed {
            let screen = screen_of(&root, self.tree.take(), &mut self.images, &self.assets);
            self.tree = Some(screen.tree);
            self.tree_sent = false;
            self.handlers = screen.handlers;
            self.measured = screen.measured;
            self.tree_images.extend(screen.images);
            if !self.measured {
                // With no layout there is no end to hold a scroll to.
                self.scroll_limits = screen.views.into_iter().map(|id| (id, f32::INFINITY)).collect();
                self.frame.interaction.scroll_offsets.borrow_mut().retain(|id, _| self.scroll_limits.contains_key(id));
            }
        }
        if self.measured && (changed || self.scrolled) {
            // Only the boxes are wanted, so nothing is painted: the hover, the focus and the targets are the client's. The app's
            // scrolls are made here too, so that the app reads where they lead before the client has answered with the place.
            let views = self.frame.measure(&root, &mut text, self.size, self.scale);
            self.scroll_limits = views.into_iter().collect();
            self.frame.interaction.scroll_offsets.borrow_mut().retain(|id, _| self.scroll_limits.contains_key(id));
            self.scrolls.extend(self.frame.applied_scrolls().iter().map(wire_scroll));
        } else {
            self.scrolls.extend(self.frame.cx.take_scroll_requests().iter().map(wire_scroll));
        }
        let over = self.scrolls.len().saturating_sub(MAX_UPDATE_SCROLLS);
        self.scrolls.drain(..over);
        self.scrolled = false;
    }

    /// Whether the session sends its screen as a tree (`PointerMode::Tree`), and not as frames of commands.
    pub fn sends_trees(&self) -> bool {
        self.tree_mode
    }

    /// The messages that bring the client up to the app as it is now, in the session's mode: `next_tree` or `next_frame`. Only a
    /// tree can fail.
    pub fn next_screen(&mut self) -> Result<Vec<ServerMsg>, WireError> {
        if self.tree_mode {
            self.next_tree()
        } else {
            Ok(self.next_frame())
        }
    }

    /// Draws the app's last render in `window`, as a window of this process does: the same root, with the session's fonts on
    /// the text of the window's own renderer. None when the app has to render again, so that `next_tree` goes first.
    #[doc(hidden)]
    pub fn draw_local<T: FrameText>(&mut self, window: &mut LocalWindow, text: &mut T) -> Option<Vec<aura_core::DisplayCommand>> {
        let mut own = Recording { text: &mut self.text, fonts: &mut self.fonts };
        let root = self.frame.render(&mut *self.root, &mut own, self.size, self.scale);
        if !self.frame.cx.root_unchanged() {
            return None;
        }
        for item in &self.fonts[window.fonts..] {
            match item {
                FontItem::Face(font) => window.frame.fonts.borrow_mut().faces.push(font.clone()),
                FontItem::Sans(family) => window.frame.fonts.borrow_mut().sans_family = Some(family.clone()),
            }
        }
        window.fonts = self.fonts.len();
        let mut component = |_: &mut HookContext, _: f64, _: f64, _: f64| root.clone();
        let (mut commands, refocus) = window.frame.draw(&mut component, text, self.size, self.scale);
        if refocus {
            commands = window.frame.draw(&mut component, text, self.size, self.scale).0;
        }
        Some(commands)
    }

    /// How many times the session has laid its app out for a frame.
    pub fn layouts(&self) -> u64 {
        self.frame.layouts()
    }

    /// Where the scroll view `id` stands, if it was moved.
    #[cfg(test)]
    pub(crate) fn scroll_offset(&self, id: &str) -> Option<f32> {
        self.frame.interaction.scroll_offsets.borrow().get(id).copied()
    }

    /// Draws the frame for its hit targets alone, as `next_frame` draws it. The commands are dropped: the next `next_frame`
    /// sends the frame, and the fonts the draw loaded are sent then with it.
    fn draw_targets(&mut self) {
        let mut text = Recording { text: &mut self.text, fonts: &mut self.fonts };
        let (mut commands, refocus) = self.frame.draw(&mut *self.root, &mut text, self.size, self.scale);
        let rehover = self.scrolled && self.frame.interaction.rehover();
        if refocus || rehover {
            commands = self.frame.draw(&mut *self.root, &mut text, self.size, self.scale).0;
        }
        self.scrolled = false;
        self.note_views(&mut commands, Cmd::from_display);
    }

    /// Notes the scroll views of the frame just drawn, as `wire` reads its commands. The offsets of views the frame no longer
    /// has are dropped, and the furthest each view can move is kept for `Event::Scroll`, as a wheel turn would hold it. A
    /// stream session sends no view marks, so they are taken out of the frame here.
    fn note_views<T>(&mut self, commands: &mut Vec<T>, wire: fn(&T) -> Cmd) {
        let mut limits = HashMap::new();
        for cmd in commands.iter() {
            if let Cmd::Scroll { id, rect, max_bottom, .. } = wire(cmd) {
                limits.insert(id, ((max_bottom + SCROLL_TAIL) - rect.0.height).max(0.0));
            }
        }
        self.frame.interaction.scroll_offsets.borrow_mut().retain(|id, _| limits.contains_key(id));
        self.scroll_limits = limits;
        if self.stream {
            commands.retain(|cmd| !matches!(wire(cmd), Cmd::Scroll { .. }));
        }
    }
}

/// Whether an event is tested against the last draw's targets: a pointer's position, a press, a release, a wheel turn, a
/// path, or a choice in an open select.
fn tests_targets(event: &Event) -> bool {
    matches!(
        event,
        Event::PointerMove { .. }
            | Event::PointerDown { .. }
            | Event::PointerUp { .. }
            | Event::Wheel { .. }
            | Event::PointerPath { .. }
            | Event::Choose { .. }
    )
}

/// Whether an event is one of those React renders between: a press, a release, a key, a character, or a choice.
fn is_discrete(event: &Event) -> bool {
    matches!(
        event,
        Event::PointerDown { .. } | Event::PointerUp { .. } | Event::Key { down: true, .. } | Event::Char { .. } | Event::Choose { .. }
    )
}

fn mouse_button(button: Button) -> MouseButton {
    match button {
        Button::Left => MouseButton::Left,
        Button::Right => MouseButton::Right,
        Button::Middle => MouseButton::Middle,
    }
}

/// The message that brings a client one font or sans family. A font file the policy places on the client goes as a reference,
/// and its digest is noted, so the client's request for the bytes can be answered. Any other font goes as its bytes.
fn font_message(assets: &AssetPolicy, referenced: &mut HashMap<Digest, String>, item: &FontItem) -> ServerMsg {
    match item {
        FontItem::Sans(family) => ServerMsg::Sans { family: family.clone() },
        FontItem::Face(font) => {
            if let Some(file) = &font.file {
                if let Some(via) = assets.via(&file.path) {
                    referenced.insert(file.digest, file.path.clone());
                    return ServerMsg::FontRef { path: file.path.clone(), digest: file.digest, via };
                }
            }
            ServerMsg::Font { data: font.data.clone() }
        }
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

    #[test]
    fn an_input_of_a_batch_runs_on_the_state_the_one_before_it_left() {
        let app = r#"
            function App() {
                const [text, setText] = React.useState("");
                const [sent, setSent] = React.useState("none");
                const [count, setCount] = React.useState(0);
                return <div>
                    <input autoFocus value={text} onChange={(e) => setText(e.target.value)}
                        onKeyDown={(e) => { if (e.key === "Enter") { setSent(text); setText(""); } }} />
                    <span>{"Sent " + sent}</span>
                    <span>{"Count " + count}</span>
                    <button onClick={() => setCount(count + 1)}>Click</button>
                </div>;
            }
            ReactDOM.createRoot(document.getElementById("root")).render(<App />);
        "#;
        for mode in [PointerMode::Events, PointerMode::Stream] {
            let mut session = Session::new("", app, "App.tsx", 400, 300, 1.0).unwrap();
            session.set_pointer_mode(mode);
            let mut screen = Screen::default();
            screen.apply(frame_of(&session.next_frame())).unwrap();
            let (x, y) = centre_of(&screen, "Click");
            let up = Event::PointerUp { button: Button::Left, x, y };
            let enter = Event::Key { virtual_key: 0x0D, down: true };
            // The server takes up to 64 inputs before it draws a frame, so none of these has one of its own.
            let events = [Event::Char { ch: 'a' }, Event::Char { ch: 'b' }, enter, up.clone(), up];
            for (i, event) in events.into_iter().enumerate() {
                session.apply(&InputEvent { seq: i as u64 + 1, event }).unwrap();
            }
            screen.apply(frame_of(&session.next_frame())).unwrap();
            let texts = texts(screen.commands());
            assert!(texts.contains(&"Sent ab".to_string()), "{mode:?}: {texts:?}");
            assert!(texts.contains(&"Count 2".to_string()), "{mode:?}: {texts:?}");
        }
    }

    /// A card with its own hover colour, and a row whose hover colours the box inside it: both need no server.
    const HOVER_CSS: &str = r#"
        .card { width: 120px; height: 40px; background-color: #ffffff; }
        .card:hover { background-color: #ff0000; }
        .row { width: 200px; height: 60px; background-color: #eeeeee; }
        .row:hover .inner { background-color: #00ff00; }
        .inner { width: 50px; height: 20px; background-color: #ffffff; }
    "#;
    const HOVER_APP: &str = r#"
        function App() {
            return (
                <div>
                    <div className="card">Card</div>
                    <div className="row"><div className="inner">Inner</div></div>
                </div>
            );
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    /// The same card, hovered with a z-index: only the server can paint that, so the pointer has to reach it.
    const SERVER_HOVER_CSS: &str = r#"
        .card { width: 120px; height: 40px; background-color: #ffffff; }
        .card:hover { background-color: #ff0000; z-index: 2; }
    "#;
    const CARD_APP: &str = r#"
        function App() {
            return <div><div className="card">Card</div></div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    /// Applies what a session sends to a client's mirror and to a screen that holds the server's own commands.
    fn deliver(msgs: Vec<ServerMsg>, mirror: &mut ract_remote::Mirror, screen: &mut Screen) {
        for msg in msgs {
            if let ServerMsg::Frame(update) = &msg {
                screen.apply(update).unwrap();
            }
            mirror.apply(msg).unwrap();
        }
    }

    /// The colour of the quad of the card, which is the one drawn at the text's centre.
    fn quad_under(screen: &Screen, label: &str) -> Option<aura_core::Color> {
        let (x, y) = centre_of(screen, label);
        screen.commands().iter().rev().find_map(|cmd| match cmd {
            Cmd::Quad { rect, style } if rect.0.contains(x, y) => Some(style.background_color),
            _ => None,
        })
    }

    #[test]
    fn a_hover_the_client_resolves_is_what_the_server_paints_for_the_same_pointer() {
        let mut session = Session::new(HOVER_CSS, HOVER_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut mirror = ract_remote::Mirror::default();
        let mut screen = Screen::default();
        deliver(session.next_frame(), &mut mirror, &mut screen);

        let (card, inner) = (centre_of(&screen, "Card"), centre_of(&screen, "Inner"));
        let outside = (390.0, 290.0);
        let mut seen = Vec::new();
        for (step, (x, y)) in [card, inner, outside, card].into_iter().enumerate() {
            // The client resolves the hover with no message, and the server gets none for it.
            assert!(!mirror.needs_pointer(), "local hover needs no pointer");
            mirror.pointer(x, y);
            let client: Vec<Cmd> = mirror.display().iter().map(Cmd::from_display).collect();

            // The server paints the same pointer, and its frame is what the client's list must equal.
            session.apply(&InputEvent { seq: step as u64 + 1, event: Event::PointerMove { x, y } }).unwrap();
            deliver(session.next_frame(), &mut mirror, &mut screen);
            let server: Vec<Cmd> = screen.commands().iter().filter(|c| !matches!(c, Cmd::Hover { .. } | Cmd::Pointer { .. })).cloned().collect();
            assert_eq!(client, server, "the pointer at ({x}, {y})");
            seen.push(client);
        }
        assert_ne!(seen[0], seen[2], "the hover changes the paint");
        assert_ne!(seen[0], seen[1], "the card and the inner box hover differently");
    }

    #[test]
    fn a_hover_only_the_server_can_paint_needs_the_pointer_and_the_server_paints_it() {
        let mut session = Session::new(SERVER_HOVER_CSS, CARD_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut mirror = ract_remote::Mirror::default();
        let mut screen = Screen::default();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert!(mirror.needs_pointer(), "a z-index on hover changes the paint shape, so the server paints it");

        let (x, y) = centre_of(&screen, "Card");
        session.apply(&InputEvent { seq: 1, event: Event::PointerMove { x, y } }).unwrap();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert_eq!(quad_under(&screen, "Card"), Some(aura_core::Color::rgba(255, 0, 0, 1.0)));
    }

    #[test]
    fn a_press_carries_the_pointer_so_the_server_hovers_where_the_client_shows_it() {
        let mut session = Session::new(SERVER_HOVER_CSS, CARD_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut mirror = ract_remote::Mirror::default();
        let mut screen = Screen::default();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        let (x, y) = centre_of(&screen, "Card");

        // No move was sent: the press alone moves the server's pointer, and its hover is what the frame shows.
        let press = InputEvent { seq: 1, event: Event::PointerDown { button: Button::Left, x, y } };
        session.apply(&press).unwrap();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert_eq!(quad_under(&screen, "Card"), Some(aura_core::Color::rgba(255, 0, 0, 1.0)));
    }

    /// A box that reports its enter and leave to the app, and a line above it that shows the last one.
    const POINTER_APP: &str = r#"
        function App() {
            const [state, setState] = React.useState("idle");
            return (
                <div>
                    <span>State {state}</span>
                    <div onMouseEnter={() => setState("in")} onMouseLeave={() => setState("out")}>Box</div>
                </div>
            );
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    #[test]
    fn a_pointer_move_runs_the_react_enter_and_leave_and_the_app_draws_the_new_state() {
        let mut session = Session::new("", POINTER_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        let (x, y) = centre_of(&screen, "Box");

        // Entering the box changes the app's state, so the move asks for a frame.
        let enter = InputEvent { seq: 1, event: Event::PointerMove { x, y } };
        assert!(session.apply(&enter).unwrap(), "enter changed the app's state, so a frame follows");
        session.pump();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert!(texts(screen.commands()).contains(&"State in".to_string()), "{:?}", texts(screen.commands()));

        // Moving off the box leaves it, and the app shows that too.
        let leave = InputEvent { seq: 2, event: Event::PointerMove { x: 390.0, y: 290.0 } };
        assert!(session.apply(&leave).unwrap());
        session.pump();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert!(texts(screen.commands()).contains(&"State out".to_string()), "{:?}", texts(screen.commands()));
    }

    #[test]
    fn a_pointer_move_over_a_box_without_pointer_handlers_asks_for_no_frame() {
        let mut session = Session::new("", APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        let (x, y) = centre_of(&screen, "Count 0");
        let moved = InputEvent { seq: 1, event: Event::PointerMove { x, y } };
        assert!(!session.apply(&moved).unwrap(), "no pointer handler and no hover change: no frame");
    }

    #[test]
    fn a_stream_session_gives_every_input_a_frame_and_marks_nothing_for_the_client() {
        let mut session = Session::new("", APP, "App.tsx", 400, 300, 1.0).unwrap();
        session.set_pointer_mode(PointerMode::Stream);
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        let (x, y) = centre_of(&screen, "Count 0");
        // Over a box with no handler a move changes nothing, but in stream mode it is run and its frame follows.
        let moved = InputEvent { seq: 1, event: Event::PointerMove { x, y } };
        assert!(session.apply(&moved).unwrap(), "stream mode: every input that runs is painted");
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert!(
            !screen.commands().iter().any(|c| matches!(c, Cmd::Hover { .. } | Cmd::Select { .. } | Cmd::Pointer { .. })),
            "the client is given no marker to resolve anything with"
        );
    }

    #[test]
    fn a_stream_session_paints_the_hover_state_itself() {
        let mut session = Session::new(SERVER_HOVER_CSS, CARD_APP, "App.tsx", 400, 300, 1.0).unwrap();
        session.set_pointer_mode(PointerMode::Stream);
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        let (x, y) = centre_of(&screen, "Card");
        session.apply(&InputEvent { seq: 1, event: Event::PointerMove { x, y } }).unwrap();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert_eq!(quad_under(&screen, "Card"), Some(aura_core::Color::rgba(255, 0, 0, 1.0)));
        assert!(!screen.commands().iter().any(|c| matches!(c, Cmd::Hover { .. })), "the server's paint is the state, no marker");
    }

    #[test]
    fn a_path_that_crosses_a_box_runs_its_enter_and_its_leave_on_the_server() {
        let mut session = Session::new("", POINTER_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        let (x, y) = centre_of(&screen, "Box");
        // The pointer comes from outside, passes the box at its centre, and ends outside. Only a move that runs the box's
        // enter and then its leave leaves the app in its "out" state; a move to the far point alone would leave it "idle".
        let path = InputEvent { seq: 1, event: Event::PointerPath { x: 390.0, y: 290.0, via: vec![(x, y)] } };
        assert!(session.apply(&path).unwrap(), "the state changed, so a frame follows");
        session.pump();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert!(texts(screen.commands()).contains(&"State out".to_string()), "{:?}", texts(screen.commands()));
    }

    #[test]
    fn a_path_outside_every_box_changes_nothing() {
        let mut session = Session::new("", POINTER_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        let path = InputEvent { seq: 1, event: Event::PointerPath { x: 390.0, y: 290.0, via: vec![(395.0, 5.0)] } };
        assert!(!session.apply(&path).unwrap(), "no box is entered or left: no frame");
    }

    /// A select of three options, with its choice shown above it. Its `onChange` is an ordinary handler.
    const SELECT_APP: &str = r#"
        function App() {
            const [choice, setChoice] = React.useState("b");
            return (
                <div>
                    <span>Choice {choice}</span>
                    <select value={choice} onChange={(e) => setChoice(e.target.value)}>
                        <option value="a">Apple</option>
                        <option value="b">Banana</option>
                        <option value="c">Cherry</option>
                    </select>
                </div>
            );
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    /// The same select with no handler: nothing on the server would change, so the client does not open it.
    const SELECT_PLAIN_APP: &str = r#"
        function App() {
            return (
                <div>
                    <select value="b">
                        <option value="a">Apple</option>
                        <option value="b">Banana</option>
                    </select>
                </div>
            );
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    /// A spacer that puts the select near the bottom of the 300 pixel window, so that its popup has to open above it.
    const SELECT_LOW_CSS: &str = ".spacer { height: 240px; }";
    const SELECT_LOW_APP: &str = r#"
        function App() {
            const [choice, setChoice] = React.useState("b");
            return (
                <div>
                    <div className="spacer"></div>
                    <select value={choice} onChange={(e) => setChoice(e.target.value)}>
                        <option value="a">Apple</option>
                        <option value="b">Banana</option>
                        <option value="c">Cherry</option>
                    </select>
                </div>
            );
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    /// A client connected to a session, as the window drives it. Each input goes through the mirror, and only what the
    /// mirror passes on goes up, as one message, to the session.
    struct Remote {
        session: Session,
        mirror: ract_remote::Mirror,
        screen: Screen,
        seq: u64,
        /// The messages the client sent, in order.
        sent: Vec<Event>,
    }

    impl Remote {
        fn start(css: &str, app: &str) -> Self {
            let mut remote = Remote {
                session: Session::new(css, app, "App.tsx", 400, 300, 1.0).unwrap(),
                mirror: ract_remote::Mirror::default(),
                screen: Screen::default(),
                seq: 0,
                sent: Vec::new(),
            };
            remote.draw();
            remote
        }

        /// Runs one input as the window does. Returns whether a message went up.
        fn input(&mut self, event: Event) -> bool {
            let Some(event) = self.mirror.route(event) else { return false };
            self.seq += 1;
            self.session.apply(&InputEvent { seq: self.seq, event: event.clone() }).unwrap();
            self.sent.push(event);
            true
        }

        /// A press and a release at (x, y). Returns whether either went up.
        fn click(&mut self, x: f32, y: f32) -> bool {
            let down = self.input(Event::PointerDown { button: Button::Left, x, y });
            let up = self.input(Event::PointerUp { button: Button::Left, x, y });
            down || up
        }

        /// Brings the client up to the session as it is now.
        fn draw(&mut self) {
            deliver(self.session.next_frame(), &mut self.mirror, &mut self.screen);
        }

        /// The middle of the select's box, where a click lands on it.
        fn select_centre(&self) -> (f32, f32) {
            let rect = self.mirror.selects()[0].rect;
            (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)
        }

        /// A point on row `row` of the open popup.
        fn row(&self, row: usize) -> (f32, f32) {
            let lay = aura_render::select::layout(&self.mirror.selects()[0]);
            (lay.box_rect.x + 5.0, lay.box_rect.y + 1.0 + lay.row_h * (row as f32 + 0.5))
        }
    }

    /// The whole frame the session sends now, as a client that starts from nothing receives it.
    fn full_frame(session: &mut Session) -> Vec<Cmd> {
        session.resync();
        let mut screen = Screen::default();
        for msg in session.next_frame() {
            if let ServerMsg::Frame(update) = &msg {
                screen.apply(update).unwrap();
            }
        }
        screen.commands().to_vec()
    }

    #[test]
    fn a_disabled_control_takes_no_click_and_no_text_and_neither_does_what_is_behind_it() {
        let app = include_str!("../tests/disabled_controls.jsx");
        for mode in [PointerMode::Events, PointerMode::Stream] {
            let app = format!(r#"{app} ReactDOM.createRoot(document.getElementById("root")).render(<App />);"#);
            let mut remote = Remote::start("", &app);
            remote.session.set_pointer_mode(mode);
            remote.draw();
            for row in 0..9 {
                remote.input(Event::Char { ch: 'x' });
                remote.click(20.0, 28.0 * row as f32 + 14.0);
                remote.draw();
                remote.input(Event::Char { ch: 'x' });
                remote.input(Event::Key { virtual_key: 0x0D, down: true });
                remote.draw();
                assert!(!remote.mirror.popup_open());
            }
            let shown = texts(remote.screen.commands());
            assert!(shown.contains(&"Log legend outer enabled outer.".to_string()), "{mode:?}: {shown:?}");
            assert!(shown.contains(&"input".to_string()) && shown.contains(&"area".to_string()), "{mode:?}: {shown:?}");
            assert!(!shown.contains(&"Second".to_string()), "{mode:?}: {shown:?}");
        }
    }

    #[test]
    fn a_select_opens_highlights_scrolls_and_closes_with_no_message_to_the_server() {
        let mut remote = Remote::start("", SELECT_APP);
        assert_eq!(remote.mirror.selects().len(), 1, "the select is one the client may open");

        let (x, y) = remote.select_centre();
        assert!(!remote.click(x, y), "a click opens the select, and nothing goes up");
        assert!(remote.mirror.popup_open());

        let (x, y) = remote.row(2);
        assert!(remote.mirror.pointer(x, y), "the pointer moves the highlight");
        assert!(!remote.mirror.needs_pointer(), "the pointer is not sent while the popup is open");
        assert!(!remote.input(Event::Wheel { x, y, dx: 0.0, dy: -120.0 }), "the wheel is the popup's");
        assert!(!remote.input(Event::Key { virtual_key: 0x26, down: true }), "an arrow is the popup's");
        assert!(!remote.input(Event::Key { virtual_key: 0x26, down: false }), "and so is its release");

        assert!(!remote.click(390.0, 290.0), "a click outside closes the popup, and is not sent");
        assert!(!remote.mirror.popup_open());
        assert!(remote.sent.is_empty(), "no message went up: {:?}", remote.sent);
    }

    #[test]
    fn choosing_an_option_sends_exactly_one_message_and_the_server_runs_its_handler() {
        let mut remote = Remote::start("", SELECT_APP);
        let (x, y) = remote.select_centre();
        remote.click(x, y);
        let (x, y) = remote.row(2);
        remote.mirror.pointer(x, y);
        assert!(remote.click(x, y), "the release on Cherry goes up");

        assert_eq!(remote.sent.len(), 1, "exactly one message: {:?}", remote.sent);
        assert!(matches!(&remote.sent[0], Event::Choose { index: 2, value, .. } if value == "c"), "{:?}", remote.sent[0]);

        remote.draw();
        let drawn = texts(remote.screen.commands());
        assert!(drawn.contains(&"Choice c".to_string()), "the server ran onChange: {drawn:?}");
        assert!(drawn.contains(&"Cherry  v".to_string()), "the select shows the choice: {drawn:?}");
        assert!(!remote.mirror.popup_open());
    }

    #[test]
    fn the_keyboard_moves_the_highlight_and_enter_chooses_it() {
        let mut remote = Remote::start("", SELECT_APP);
        let (x, y) = remote.select_centre();
        remote.click(x, y);
        // The popup opens on the selected option, Banana, which is row 1.
        assert_eq!(remote.mirror.popup().map(|(_, state)| state.highlighted), Some(1));

        assert!(!remote.input(Event::Key { virtual_key: 0x28, down: true }), "Down moves the highlight");
        assert!(!remote.input(Event::Key { virtual_key: 0x28, down: false }));
        assert!(remote.input(Event::Key { virtual_key: 0x0D, down: true }), "Enter chooses");
        assert!(matches!(remote.sent.last(), Some(Event::Choose { index: 2, .. })), "{:?}", remote.sent);
        assert!(!remote.input(Event::Char { ch: '\r' }), "the character Enter types is taken");
        assert!(!remote.input(Event::Key { virtual_key: 0x0D, down: false }));
    }

    #[test]
    fn escape_closes_without_a_message_and_a_choice_the_server_does_not_have_changes_nothing() {
        let mut remote = Remote::start("", SELECT_APP);
        let (x, y) = remote.select_centre();
        remote.click(x, y);
        assert!(!remote.input(Event::Key { virtual_key: 0x1B, down: true }), "Escape closes, and is not sent");
        assert!(!remote.mirror.popup_open());
        assert!(remote.sent.is_empty());

        // A choice that names a value the last frame does not have is refused, and the server's state is kept.
        let select = remote.mirror.selects()[0].id as u64;
        remote.seq += 1;
        let stale = Event::Choose { select, index: 0, value: "zz".into(), x: 0.0, y: 0.0 };
        remote.session.apply(&InputEvent { seq: remote.seq, event: stale }).unwrap();
        remote.draw();
        assert!(texts(remote.screen.commands()).contains(&"Choice b".to_string()), "the choice is refused");
    }

    #[test]
    fn the_popup_the_client_draws_is_the_one_the_server_paints_for_the_same_state() {
        let mut remote = Remote::start("", SELECT_APP);
        let (x, y) = remote.select_centre();
        remote.click(x, y);
        let (x, y) = remote.row(0);
        remote.mirror.pointer(x, y);

        let (id, state) = remote.mirror.popup().unwrap();
        // The server holds the same select, so it would paint the same popup from the same options and state.
        let server_slot = remote.session.frame.interaction.select_slot(id).expect("the server has the select");
        assert!(server_slot.same(&remote.mirror.selects()[0]), "the client's slot is the server's");
        let frame: Vec<Cmd> = remote.screen.commands().iter().filter(|c| !matches!(c, Cmd::Hover { .. } | Cmd::Select { .. } | Cmd::Pointer { .. })).cloned().collect();
        let popup: Vec<Cmd> = aura_render::select::commands(&server_slot, &state).iter().map(Cmd::from_display).collect();
        let expected: Vec<Cmd> = frame.into_iter().chain(popup).collect();
        let client: Vec<Cmd> = remote.mirror.display().iter().map(Cmd::from_display).collect();
        assert_eq!(client, expected, "the client's list is the server's frame, then the popup");
    }

    #[test]
    fn a_window_that_does_not_open_selects_paints_the_frame_it_did_before() {
        let mut session = Session::new("", SELECT_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let remote = full_frame(&mut session);
        session.frame.interaction.select_slots = false;
        let local = full_frame(&mut session);
        assert!(remote.iter().any(|c| matches!(c, Cmd::Select { .. })), "the remote frame marks the select");
        assert!(!local.iter().any(|c| matches!(c, Cmd::Select { .. })), "the local frame has no marker");
        let without: Vec<Cmd> = remote.into_iter().filter(|c| !matches!(c, Cmd::Select { .. })).collect();
        assert_eq!(without, local, "apart from the marker, the frame is the same");
    }

    #[test]
    fn a_select_without_a_handler_stays_on_the_server() {
        let mut remote = Remote::start("", SELECT_PLAIN_APP);
        assert!(remote.mirror.selects().is_empty(), "a select nothing on the server changes is not the client's to open");
        let (x, y) = centre_of(&remote.screen, "Banana  v");
        assert!(remote.click(x, y), "the press and the release go up to the server");
        assert!(!remote.mirror.popup_open(), "the client draws no popup of its own");

        // The server opened the popup on the press, and paints it in the frame it sends.
        remote.draw();
        let drawn = texts(remote.screen.commands());
        assert!(drawn.contains(&"Apple".to_string()), "the server's popup is in the frame: {drawn:?}");
    }

    #[test]
    fn a_popup_near_the_bottom_edge_opens_above_its_select() {
        let mut remote = Remote::start(SELECT_LOW_CSS, SELECT_LOW_APP);
        let (x, y) = remote.select_centre();
        remote.click(x, y);
        let slot = remote.mirror.selects()[0].clone();
        let lay = aura_render::select::layout(&slot);
        assert!(lay.box_rect.y + lay.box_rect.height <= slot.rect.y, "the popup ends above the select: {lay:?} {:?}", slot.rect);
    }

    /// A list of rows in a scroll view, with no handler in it: the client may move its content itself.
    const LIST_CSS: &str = r#"
        .list { width: 160px; height: 100px; overflow: scroll; background-color: #ffffff; }
        .row { height: 30px; background-color: #eeeeee; }
    "#;
    const LIST_APP: &str = r#"
        function App() {
            const rows = [];
            for (let i = 0; i < 12; i++) rows.push(<div className="row" key={i}>Row {i}</div>);
            return <div className="list">{rows}</div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;
    /// The same list, one row of which has a handler, so the server must keep the list.
    const LIST_CLICK_APP: &str = r#"
        function App() {
            const rows = [];
            for (let i = 0; i < 12; i++) {
                rows.push(<div className="row" key={i} onClick={() => {}}>Row {i}</div>);
            }
            return <div className="list">{rows}</div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    /// The same list, one row of which takes the pointer's hover: the server must keep the list, since it paints the hover.
    const LIST_HOVER_APP: &str = r#"
        function App() {
            const rows = [];
            for (let i = 0; i < 12; i++) {
                rows.push(<div className="row" key={i} onMouseEnter={() => {}}>Row {i}</div>);
            }
            return <div className="list">{rows}</div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;
    /// Rows of 30 px in a 100 px list, so a scroll of 45 px puts each row off the rows it was at on the server.
    const PICK_CSS: &str = r#"
        .list { width: 200px; height: 100px; overflow: scroll; }
        .row { height: 30px; }
    "#;
    /// A list whose rows take a click, and say which row was picked.
    const PICK_APP: &str = r#"
        function App() {
            const [picked, setPicked] = React.useState(-1);
            const rows = [];
            for (let i = 0; i < 12; i++) {
                rows.push(<div className="row" key={i} onClick={() => setPicked(i)}>{`Row ${i}`}</div>);
            }
            return (
                <div>
                    <div className="list">{rows}</div>
                    <span>{`Picked ${picked}`}</span>
                </div>
            );
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    /// The centre of the first text the client draws as `label`, which is where a pointer lands on it.
    fn centre_drawn(commands: &[Cmd], label: &str) -> (f32, f32) {
        for cmd in commands {
            if let Cmd::Text { rect, text, .. } = cmd {
                if text == label {
                    return (rect.0.x + rect.0.width / 2.0, rect.0.y + rect.0.height / 2.0);
                }
            }
        }
        panic!("the client draws no text {label:?}");
    }

    /// The scroll views of a frame, as the client reads them: (id, movable by the client, offset the server painted).
    fn views(commands: &[Cmd]) -> Vec<(String, bool, f32)> {
        commands
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Scroll { id, local, offset, .. } => Some((id.clone(), *local, *offset)),
                _ => None,
            })
            .collect()
    }

    /// The box of a command, if it has one, as (x, y, width, height), and the command apart from that box.
    fn boxed(cmd: &Cmd) -> (Option<[f32; 4]>, String) {
        let mut plain = cmd.clone();
        let box_of = match &mut plain {
            Cmd::Quad { rect, .. }
            | Cmd::Text { rect, .. }
            | Cmd::Image { rect, .. }
            | Cmd::PushClip { rect }
            | Cmd::PushRoundedClip { rect, .. } => {
                let r = &mut rect.0;
                let bx = [r.x, r.y, r.width, r.height];
                r.x = 0.0;
                r.y = 0.0;
                r.width = 0.0;
                r.height = 0.0;
                Some(bx)
            }
            _ => None,
        };
        (box_of, format!("{plain:?}"))
    }

    /// What the client draws, as wire commands.
    fn client_drawn(mirror: &ract_remote::Mirror) -> Vec<Cmd> {
        mirror.display().iter().map(Cmd::from_display).collect()
    }

    /// What the server draws in its frame: its commands apart from the markers a client reads and does not draw.
    fn server_drawn(screen: &Screen) -> Vec<Cmd> {
        screen
            .commands()
            .iter()
            .filter(|cmd| !matches!(cmd, Cmd::Hover { .. } | Cmd::Select { .. } | Cmd::Pointer { .. } | Cmd::Scroll { .. }))
            .cloned()
            .collect()
    }

    /// Asserts that two lists draw the same: the same commands in the same order, each box within `tol` of the other.
    /// Returns the largest difference between two boxes.
    fn assert_draws_alike(client: &[Cmd], server: &[Cmd], tol: f32) -> f32 {
        assert_eq!(client.len(), server.len(), "the same number of commands");
        let mut worst = 0.0f32;
        for (i, (c, s)) in client.iter().zip(server).enumerate() {
            let (cb, ct) = boxed(c);
            let (sb, st) = boxed(s);
            assert_eq!(ct, st, "command {i} differs apart from its box");
            match (cb, sb) {
                (Some(a), Some(b)) => {
                    for (p, q) in a.iter().zip(b.iter()) {
                        worst = worst.max((p - q).abs());
                    }
                }
                (None, None) => {}
                _ => panic!("command {i} has a box on one side only"),
            }
        }
        assert!(worst <= tol, "the largest difference between boxes is {worst}");
        worst
    }

    #[test]
    fn a_scroll_view_the_client_moves_draws_what_the_server_paints_at_that_offset() {
        let mut session = Session::new(LIST_CSS, LIST_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        let mut mirror = ract_remote::Mirror::default();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert_eq!(views(screen.commands()), vec![("list".to_string(), true, 0.0)], "a plain list is the client's to move");

        // The client moves the list with no message: what it draws is the list at 40.
        assert!(mirror.scroll("list", 40.0), "the client moves the list");
        let moved = client_drawn(&mirror);
        assert_eq!(mirror.take_scroll_syncs(), vec![("list".to_string(), 40.0)], "the server is told where the list is");

        // The server paints the list at 40 in the frame that follows its own hearing of that offset.
        assert!(session.apply(&InputEvent { seq: 1, event: Event::Scroll { id: "list".into(), offset: 40.0 } }).unwrap());
        session.pump();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert_eq!(views(screen.commands())[0].2, 40.0, "the server's view is at 40");
        assert_draws_alike(&moved, &server_drawn(&screen), 1e-3);

        // The client and the server now agree: the frame that came back changes nothing, and nothing is sent.
        assert!(mirror.take_scroll_syncs().is_empty(), "the server has the client's offset");
        assert_draws_alike(&client_drawn(&mirror), &server_drawn(&screen), 1e-3);
    }

    #[test]
    fn a_frame_that_is_late_does_not_move_a_list_the_client_has_moved() {
        let mut session = Session::new(LIST_CSS, LIST_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        let mut mirror = ract_remote::Mirror::default();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        // A frame the server made at 0 before the client moved is still on its way. It must not move the list back.
        let late = session.next_frame();
        assert!(mirror.scroll("list", 40.0));
        let moved = client_drawn(&mirror);
        assert_eq!(mirror.take_scroll_syncs(), vec![("list".to_string(), 40.0)]);
        deliver(late, &mut mirror, &mut screen);
        assert_draws_alike(&client_drawn(&mirror), &moved, 0.0);
        assert!(mirror.take_scroll_syncs().is_empty(), "the late frame is not a new offset from the server");

        // The server hears the offset, and its next frame agrees, so the list stays where it is.
        assert!(session.apply(&InputEvent { seq: 1, event: Event::Scroll { id: "list".into(), offset: 40.0 } }).unwrap());
        session.pump();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert_draws_alike(&client_drawn(&mirror), &moved, 1e-3);
        assert!(mirror.take_scroll_syncs().is_empty());
    }

    /// The same list with a fixed child. The engine paints a fixed box at the window, outside its scroll view, so the list's
    /// own content can still move on the client, and the fixed box must not move with it.
    const LIST_FIXED_CSS: &str = r#"
        .list { width: 160px; height: 100px; overflow: scroll; background-color: #ffffff; }
        .row { height: 30px; background-color: #eeeeee; }
        .pin { position: fixed; top: 0px; left: 0px; width: 40px; height: 20px; background-color: #000000; }
    "#;
    const LIST_FIXED_APP: &str = r#"
        function App() {
            const rows = [<div className="pin" key="pin">Pin</div>];
            for (let i = 0; i < 12; i++) rows.push(<div className="row" key={i}>Row {i}</div>);
            return <div className="list">{rows}</div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    #[test]
    fn a_fixed_child_stays_where_it_is_when_the_client_moves_the_list() {
        let mut session = Session::new(LIST_FIXED_CSS, LIST_FIXED_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        let mut mirror = ract_remote::Mirror::default();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert_eq!(views(screen.commands()), vec![("list".to_string(), true, 0.0)], "the list's own content is the client's to move");

        assert!(mirror.scroll("list", 40.0), "the client moves the list");
        let moved = client_drawn(&mirror);
        assert!(moved.iter().any(|c| matches!(c, Cmd::Text { text, .. } if text == "Pin")), "the fixed box is still drawn");

        assert!(session.apply(&InputEvent { seq: 1, event: Event::Scroll { id: "list".into(), offset: 40.0 } }).unwrap());
        session.pump();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert_draws_alike(&moved, &server_drawn(&screen), 1e-3);
    }

    #[test]
    fn a_list_whose_rows_take_clicks_is_moved_by_the_client() {
        let mut session = Session::new(LIST_CSS, LIST_CLICK_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        let mut mirror = ract_remote::Mirror::default();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert_eq!(views(screen.commands()), vec![("list".to_string(), true, 0.0)], "a click does not keep the list on the server");
        assert!(mirror.scroll("list", 40.0), "the client moves it");
        assert_eq!(mirror.take_scroll_syncs(), vec![("list".to_string(), 40.0)], "the server is told the offset before a press");
    }

    #[test]
    fn a_list_whose_rows_take_the_hover_stays_on_the_server() {
        let mut session = Session::new(LIST_CSS, LIST_HOVER_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        let mut mirror = ract_remote::Mirror::default();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert_eq!(views(screen.commands()), vec![("list".to_string(), false, 0.0)], "a hover keeps the list on the server");
        assert!(!mirror.scroll("list", 40.0), "the client does not move it");
        assert!(mirror.take_scroll_syncs().is_empty(), "there is nothing to tell the server");
    }

    /// A list whose rows take a CSS hover. The client resolves that hover itself, so it may move the list.
    const HOVER_LIST_CSS: &str = r#"
        .list { width: 160px; height: 100px; overflow: scroll; }
        .row { height: 30px; background-color: #eeeeee; }
        .row:hover { background-color: #ff0000; }
    "#;
    const HOVER_LIST_APP: &str = r#"
        function App() {
            const rows = [];
            for (let i = 0; i < 12; i++) rows.push(<div className="row" key={i}>{`Row ${i}`}</div>);
            return <div className="list">{rows}</div>;
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    /// The background of the quad under the centre of the text `label`, the last one drawn there.
    fn background_under(commands: &[Cmd], label: &str) -> aura_core::Color {
        let (x, y) = centre_drawn(commands, label);
        commands
            .iter()
            .rev()
            .find_map(|cmd| match cmd {
                Cmd::Quad { rect, style } if rect.0.contains(x, y) => Some(style.background_color),
                _ => None,
            })
            .expect("a quad under the text")
    }

    #[test]
    fn a_list_whose_rows_take_a_css_hover_moves_on_the_client_and_hovers_the_row_under_the_pointer() {
        let red = aura_core::Color::rgba(255, 0, 0, 1.0);
        let grey = aura_core::Color::rgba(238, 238, 238, 1.0);
        let mut remote = Remote::start(HOVER_LIST_CSS, HOVER_LIST_APP);
        assert_eq!(views(remote.screen.commands()), vec![("list".to_string(), true, 0.0)], "a CSS hover keeps no list on the server");
        assert!(!remote.mirror.needs_pointer(), "the client resolves the hover, so the pointer is not sent");

        // The pointer rests on the centre of row 0, the top row, which takes the hover.
        let (x, y) = centre_drawn(&client_drawn(&remote.mirror), "Row 0");
        assert!(remote.mirror.pointer(x, y), "the hover is resolved in the client");
        assert_eq!(background_under(&client_drawn(&remote.mirror), "Row 0"), red);

        // The list moves 45 px under the still pointer. Nothing goes up, and row 2 is now the row under the pointer.
        assert!(remote.mirror.scroll("list", 45.0), "the client moves the list");
        assert!(remote.sent.is_empty(), "the scroll sends no message: {:?}", remote.sent);
        let moved = client_drawn(&remote.mirror);
        assert_eq!(background_under(&moved, "Row 2"), red, "row 2 is the row under the pointer now");
        assert_eq!(background_under(&moved, "Row 0"), grey, "row 0 has left the view, so it takes no hover");

        // The server, told the offset and the pointer, draws the list as the client shows it.
        for (id, offset) in remote.mirror.take_scroll_syncs() {
            remote.seq += 1;
            remote.session.apply(&InputEvent { seq: remote.seq, event: Event::Scroll { id, offset } }).unwrap();
        }
        remote.seq += 1;
        remote.session.apply(&InputEvent { seq: remote.seq, event: Event::PointerMove { x, y } }).unwrap();
        remote.session.pump();
        deliver(remote.session.next_frame(), &mut remote.mirror, &mut remote.screen);
        assert_draws_alike(&client_drawn(&remote.mirror), &server_drawn(&remote.screen), 1e-3);
    }

    #[test]
    fn a_press_after_a_local_scroll_runs_the_row_the_client_shows_under_the_pointer() {
        let mut session = Session::new(PICK_CSS, PICK_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        let mut mirror = ract_remote::Mirror::default();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert!(mirror.scroll("list", 45.0), "the client moves the list");
        let syncs = mirror.take_scroll_syncs();
        assert_eq!(syncs, vec![("list".to_string(), 45.0)]);

        // The client's sync goes up first, then the press where the client shows row 5. The server's targets were drawn at
        // offset 0 until that sync, so the press is tested against the targets at the new offset.
        let mut seq = 0;
        for (id, offset) in syncs {
            seq += 1;
            session.apply(&InputEvent { seq, event: Event::Scroll { id, offset } }).unwrap();
        }
        let (x, y) = centre_drawn(&client_drawn(&mirror), "Row 5");
        seq += 1;
        session.apply(&InputEvent { seq, event: Event::PointerDown { button: Button::Left, x, y } }).unwrap();
        seq += 1;
        session.apply(&InputEvent { seq, event: Event::PointerUp { button: Button::Left, x, y } }).unwrap();
        session.pump();
        deliver(session.next_frame(), &mut mirror, &mut screen);
        assert!(texts(screen.commands()).contains(&"Picked 5".to_string()), "the row under the pointer ran: {:?}", texts(screen.commands()));
    }

    /// The digest a client is given for the bytes of a file of the app at `name`.
    fn asset_digest(name: &str, bytes: &[u8]) -> Digest {
        aura_core::AssetFile::of(name.to_string(), bytes).digest
    }

    #[test]
    fn an_asset_the_frame_named_is_read_from_its_file_and_that_file_is_kept() {
        let name = "session-asset-named.bin";
        let bytes = b"a file the frame named";
        let dir = crate::tests::link_public_dir();
        let file = dir.join(name);
        std::fs::write(&file, bytes).unwrap();
        let mut session = Session::new("", APP, "App.tsx", 400, 300, 1.0).unwrap();
        let digest = asset_digest(name, bytes);
        session.referenced.insert(digest, name.to_string());
        assert_eq!(session.asset(&digest), Some(bytes.to_vec()));
        assert_eq!(session.resolved.borrow().get(&digest), Some(&(name.to_string(), file)), "the file it was found at is kept");
    }

    #[test]
    fn an_asset_whose_file_changed_is_not_returned_and_is_found_again_once_it_matches() {
        let name = "session-asset-changed.bin";
        let bytes = b"the bytes first";
        let dir = crate::tests::link_public_dir();
        let file = dir.join(name);
        std::fs::write(&file, bytes).unwrap();
        let mut session = Session::new("", APP, "App.tsx", 400, 300, 1.0).unwrap();
        let digest = asset_digest(name, bytes);
        session.referenced.insert(digest, name.to_string());
        assert_eq!(session.asset(&digest), Some(bytes.to_vec()));
        std::fs::write(&file, b"other bytes now").unwrap();
        assert_eq!(session.asset(&digest), None, "a file that changed since it was found is not returned");
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(session.asset(&digest), Some(bytes.to_vec()), "the file is found again when it has the bytes again");
    }

    #[test]
    fn an_asset_no_frame_named_is_not_read_even_when_a_file_of_the_app_has_its_bytes() {
        let name = "session-asset-unnamed.bin";
        let bytes = b"a file of the app that no frame named";
        let dir = crate::tests::link_public_dir();
        std::fs::write(dir.join(name), bytes).unwrap();
        let session = Session::new("", APP, "App.tsx", 400, 300, 1.0).unwrap();
        assert_eq!(session.asset(&asset_digest(name, bytes)), None, "an unnamed digest gets nothing");
        assert!(session.resolved.borrow().is_empty(), "nothing is resolved for a digest the session did not name");
    }

    /// A list, and a button above it that hides the list.
    const TOGGLE_APP: &str = r#"
        function App() {
            const [shown, setShown] = React.useState(true);
            const rows = [];
            for (let i = 0; i < 12; i++) rows.push(<div className="row" key={i}>{`Row ${i}`}</div>);
            return (
                <div>
                    <button onClick={() => setShown(!shown)}>Toggle</button>
                    {shown ? <div className="list">{rows}</div> : null}
                </div>
            );
        }
        ReactDOM.createRoot(document.getElementById("root")).render(<App />);
    "#;

    /// The centre of the first scroll view the frame marks, where a pointer lands on it.
    fn view_centre(commands: &[Cmd]) -> (f32, f32) {
        commands
            .iter()
            .find_map(|cmd| match cmd {
                Cmd::Scroll { rect, .. } => Some((rect.0.x + rect.0.width / 2.0, rect.0.y + rect.0.height / 2.0)),
                _ => None,
            })
            .expect("a scroll view on the screen")
    }

    #[test]
    fn a_scroll_of_a_view_the_last_frame_does_not_have_is_refused() {
        let scroll = |seq: u64, id: &str| InputEvent { seq, event: Event::Scroll { id: id.into(), offset: 40.0 } };
        let mut early = Session::new(LIST_CSS, LIST_APP, "App.tsx", 400, 300, 1.0).unwrap();
        assert!(!early.apply(&scroll(1, "list")).unwrap(), "no frame is drawn yet, so no view is known");

        let mut session = Session::new(LIST_CSS, LIST_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert!(!session.apply(&scroll(2, "ghost")).unwrap(), "a view the frame does not have is not moved");
        assert!(session.frame.interaction.scroll_offsets.borrow().is_empty(), "and no offset is kept for it");
        assert!(session.apply(&scroll(3, "list")).unwrap(), "the view the frame has is moved");
    }

    #[test]
    fn a_client_scroll_is_held_to_the_range_a_wheel_turn_holds_the_view_to() {
        let mut session = Session::new(LIST_CSS, LIST_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        // A wheel turn far past the end leaves the view at the end the window allows.
        let (x, y) = view_centre(screen.commands());
        session.apply(&InputEvent { seq: 1, event: Event::PointerMove { x, y } }).unwrap();
        session.apply(&InputEvent { seq: 2, event: Event::Wheel { x, y, dx: 0.0, dy: -1.0e6 } }).unwrap();
        session.pump();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        let end = views(screen.commands())[0].2;
        assert!(end > 0.0, "the list scrolls, to {end}");

        // A client's scroll past the end lands at that same end, and one above the top lands at the top.
        session.apply(&InputEvent { seq: 3, event: Event::Scroll { id: "list".into(), offset: 1.0e6 } }).unwrap();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert_eq!(views(screen.commands())[0].2, end, "held to the end");
        session.apply(&InputEvent { seq: 4, event: Event::Scroll { id: "list".into(), offset: -40.0 } }).unwrap();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert_eq!(views(screen.commands())[0].2, 0.0, "held to the top");
    }

    #[test]
    fn a_view_that_leaves_the_frame_takes_its_offset_with_it() {
        let mut session = Session::new(LIST_CSS, TOGGLE_APP, "App.tsx", 400, 300, 1.0).unwrap();
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert!(session.apply(&InputEvent { seq: 1, event: Event::Scroll { id: "list".into(), offset: 40.0 } }).unwrap());
        assert!(session.frame.interaction.scroll_offsets.borrow().contains_key("list"));

        // The button hides the list. The frame that follows has no view of that id, so its offset is not kept.
        let (x, y) = centre_of(&screen, "Toggle");
        session.apply(&InputEvent { seq: 2, event: Event::PointerUp { button: Button::Left, x, y } }).unwrap();
        session.pump();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert!(views(screen.commands()).is_empty(), "the list is hidden");
        assert!(!session.frame.interaction.scroll_offsets.borrow().contains_key("list"), "its offset is not kept");
        let late = InputEvent { seq: 3, event: Event::Scroll { id: "list".into(), offset: 40.0 } };
        assert!(!session.apply(&late).unwrap(), "and a scroll of it is refused");
    }

    #[test]
    fn a_stream_session_still_scrolls_a_view_on_the_server_and_sends_no_view_marks() {
        let mut session = Session::new(HOVER_LIST_CSS, HOVER_LIST_APP, "App.tsx", 400, 300, 1.0).unwrap();
        session.set_pointer_mode(PointerMode::Stream);
        let mut screen = Screen::default();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        assert!(views(screen.commands()).is_empty(), "a stream frame marks no view");

        let (x, y) = centre_of(&screen, "Row 0");
        session.apply(&InputEvent { seq: 1, event: Event::PointerMove { x, y } }).unwrap();
        session.apply(&InputEvent { seq: 2, event: Event::Wheel { x, y, dx: 0.0, dy: -45.0 } }).unwrap();
        session.pump();
        screen.apply(frame_of(&session.next_frame())).unwrap();
        // The wheel moved the view on the server, and the frame drawn after it kept the offset.
        assert_eq!(session.frame.interaction.scroll_offsets.borrow().get("list").copied(), Some(45.0));
    }

    #[test]
    fn a_stream_frame_draws_what_an_events_frame_draws_apart_from_the_view_marks() {
        let events = full_frame(&mut Session::new(LIST_CSS, LIST_APP, "App.tsx", 400, 300, 1.0).unwrap());
        let mut stream = Session::new(LIST_CSS, LIST_APP, "App.tsx", 400, 300, 1.0).unwrap();
        stream.set_pointer_mode(PointerMode::Stream);
        let streamed = full_frame(&mut stream);
        let unmarked: Vec<Cmd> = events.into_iter().filter(|cmd| !matches!(cmd, Cmd::Scroll { .. })).collect();
        assert_eq!(streamed, unmarked);
    }

    /// The cost and size of the screens of a real app in both modes, over one session. The app is the folder in
    /// `RACT_PUBLIC_DIR`, with the script `RACT_PRELOAD` first, as `tools/visual/apps.json` lists them. `RACT_LABEL` is a text
    /// on screen to click.
    #[test]
    #[ignore = "a measurement, not a check, and it needs a built app"]
    fn measure_the_screens_of_a_real_app() {
        // An app's bundle nests its calls deeper than a test's stack allows.
        std::thread::Builder::new().stack_size(64 << 20).spawn(measure_screens).unwrap().join().unwrap();
    }

    fn measure_screens() {
        use std::time::{Duration, Instant};
        const RUNS: u32 = 20;
        let dir = std::path::PathBuf::from(std::env::var_os("RACT_PUBLIC_DIR").expect("RACT_PUBLIC_DIR"));
        let read = |path: std::path::PathBuf| std::fs::read_to_string(path).unwrap_or_default();
        let css = crate::inline_styles(&read(dir.join("index.html"))) + &read(dir.join("bundle.css"));
        let js = std::env::var("RACT_PRELOAD").map(|path| read(path.into())).unwrap_or_default() + "\n" + &read(dir.join("bundle.js"));
        let mut session = Session::new(&css, &js, "bundle.js", 1280, 800, 1.0).unwrap();
        drop((css, js));
        let mut screen = Screen::default();
        let settle = |session: &mut Session, screen: &mut Screen, seconds: u64| {
            let end = Instant::now() + Duration::from_secs(seconds);
            while Instant::now() < end {
                session.pump();
                for msg in session.next_frame() {
                    if let ServerMsg::Frame(update) = msg {
                        screen.apply(&update).unwrap();
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let median = |mut run: Box<dyn FnMut(u32) -> Duration + '_>| {
            let mut times: Vec<Duration> = (0..RUNS).map(&mut run).collect();
            times.sort();
            times[times.len() / 2]
        };
        let bytes = |msg: &ServerMsg| ract_remote::encode(msg).unwrap().len();
        settle(&mut session, &mut screen, 8);
        let labels = texts(screen.commands());
        println!("texts on screen: {:?}", &labels[..labels.len().min(60)]);

        let mut trees = TreeSender::default();
        let mut frames = FrameSender::default();
        let mut tree: Option<Tree> = None;
        for step in ["first", "after a click"] {
            if step == "after a click" {
                let Ok(label) = std::env::var("RACT_LABEL") else { return };
                let (x, y) = centre_of(&screen, &label);
                let seq = session.input_seq();
                session.apply(&InputEvent { seq: seq + 1, event: Event::PointerDown { button: Button::Left, x, y } }).unwrap();
                session.apply(&InputEvent { seq: seq + 2, event: Event::PointerUp { button: Button::Left, x, y } }).unwrap();
                settle(&mut session, &mut screen, 2);
            }
            let (size, scale) = (session.size, session.scale);
            let mut text = Recording { text: &mut session.text, fonts: &mut session.fonts };
            let root = session.frame.render(&mut *session.root, &mut text, size, scale);
            let assets = AssetPolicy::default();

            let mut last = tree.take();
            let mut images = ImageSender::default();
            let mut measured = false;
            let walk = median(Box::new(|_| {
                let start = Instant::now();
                let screen = screen_of(&root, last.take(), &mut images, &assets);
                let time = start.elapsed();
                measured = screen.measured;
                last = Some(screen.tree);
                time
            }));
            let mut screen_tree = last.unwrap();
            let screen_nodes = screen_tree.nodes().len();
            let start = Instant::now();
            let update = trees.update(&mut screen_tree, 0).unwrap();
            let tree_diff = start.elapsed();
            let nodes = update.as_ref().map_or(0, |update| update.nodes.len());
            let tree_bytes = update.map_or(0, |update| bytes(&ServerMsg::Tree(update)));

            // Another height each time, as a layout for the same root and size is reused.
            let mut commands = Vec::new();
            let lay_out = median(Box::new(|run| {
                let start = Instant::now();
                commands = session.frame.lay_out(&root, &mut text, (size.0, size.1 + run % 2), scale).0;
                start.elapsed()
            }));
            commands = session.frame.lay_out(&root, &mut text, size, scale).0;
            // The first call sends, and the later ones compare the frame with itself.
            let start = Instant::now();
            let update = frames.update(&commands);
            let frame_diff = start.elapsed();
            let frame_bytes = bytes(&ServerMsg::Frame(update));
            println!(
                "{step}: {} nodes, {} commands, measured {measured}\n  tree: walk {walk:?} + diff {tree_diff:?}, {tree_bytes} bytes, {nodes} nodes sent\n  \
                 frame: layout and paint {lay_out:?} + diff {frame_diff:?}, {frame_bytes} bytes",
                screen_nodes,
                commands.len(),
            );
            tree = Some(screen_tree);
        }
    }
}
