//! The screen of `PointerMode::Tree`: the tree the server sent, turned back into the app's elements and run by the engine's own
//! frame, as a local window runs it. Layout, paint, hover, focus, scrolling, selects and typing happen here with no message.
//! What the server hears is each call of a closure of the app, as an `Act`, and where each scroll view stands.
//!
//! Nothing here knows the network: `TreeUpdate`s and window events go in, and commands and numbered messages come out.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use aura_core::events::current_click_rect;
use aura_core::runner::{FontFile, FrameState, FrameText};
use aura_core::scrolling::{ScrollAction, ScrollAlign};
use aura_core::{
    ClickHandler, ComputedRect, Element, Handler, ImageProps, InlineBox, InlineRun, LayoutHandler, PointerHandler, PointerKind, PointerSpan,
    PointerSpec, RunBox, RunHover, ScrollViewProps, SelectInfo, Style, Tags, TextChangeHandler, TextInputProps, WindowEvent,
};
use aura_render::DisplayCommand;
use ract_remote::tree::{self, Act, ActKind, Changes, Node, NodeId, Op, Scroll, StyleId, Target, TreeStore, TreeUpdate};
use ract_remote::{ClientMsg, Event, InputEvent, Mirror, TextEdit, WireError};

/// The acts sent and not yet answered, at most. The others wait for their turn.
pub const MAX_PENDING_ACTS: usize = 64;
/// The acts that wait for their turn, at most. Past it a pointer move gives its place up, and then a new act is refused: the
/// ones the user did first are not lost for it. Only a pointer's leave of a box still waits then (see `TreeScreen::wait`).
pub const MAX_WAITING_ACTS: usize = 256;
/// The scroll views whose place is kept, at most, before those not on screen lose theirs.
const MAX_SCROLL_PLACES: usize = 1024;

/// What a closure of the screen was called with.
struct Call {
    target: Target,
    did: Did,
}

enum Did {
    Act(ActKind),
    /// The text input `input` was given `text`, as the engine edits it.
    Edit { input: String, text: String },
}

/// The calls the closures made since they were last taken. Each closure of the screen holds this, so an element does not
/// depend on the update it came from.
type Calls = Rc<RefCell<Vec<Call>>>;

/// An act that waits for its number, with the update the user saw when it was made. `input` is the id of the text input of a
/// `Change`.
struct Waiting {
    target: Target,
    kind: ActKind,
    input: Option<String>,
    frame: u64,
}

/// One side of a pointer's visit to a box: the handler's target, whether it hears over and out rather than enter and leave,
/// and the key of the innermost box. An enter and the leave that ends it are the same crossing.
type Crossing = (Target, bool, u64);

/// The crossing `kind` is a side of, and whether it is the way in. None for any act but these four.
fn crossing(target: Target, kind: &ActKind) -> Option<(Crossing, bool)> {
    let ActKind::Pointer { kind, target: inner, .. } = *kind else { return None };
    let (over, enters) = match kind {
        tree::PointerKind::Enter => (false, true),
        tree::PointerKind::Leave => (false, false),
        tree::PointerKind::Over => (true, true),
        tree::PointerKind::Out => (true, false),
        tree::PointerKind::Move => return None,
    };
    Some(((target, over, inner), enters))
}

/// One screen, from the first update of a connection on. See the module docs.
pub struct TreeScreen {
    store: TreeStore,
    /// The screen of the last connection. It stays drawn while a new one has sent none yet.
    last: Option<TreeStore>,
    /// The update the last draw showed.
    shown: u64,
    /// The nodes whose content the updates changed since the last draw, and whether they changed more than that.
    changes: HashSet<NodeId>,
    moved: bool,
    /// Whether the last draw is behind the store or the edits, and whether it is behind the edits.
    stale: bool,
    edited: bool,
    /// The mirror's count of images at the last draw.
    images: u64,
    /// Whether the next screen is another session's, so nothing of the interaction with the last one holds for it.
    renew: bool,
    frame: FrameState,
    calls: Calls,
    waiting: VecDeque<Waiting>,
    /// How many acts may wait now, and how many were taken in since the start.
    room: usize,
    taken: u64,
    /// The boxes the pointer entered with no room for the act, so the server hears of no leave either (see `Crossing`).
    unheard: HashSet<Crossing>,
    /// The numbers of the acts the server has not answered, in order.
    unanswered: VecDeque<u64>,
    /// The edits the server has not answered, by the id of their input and in order. Those that wait are not here.
    edits: HashMap<String, Vec<(u64, TextEdit)>>,
    fields: Fields,
    /// The scroll views of the store's screen, once something asks after an update.
    views: Option<HashSet<String>>,
    /// Where the server was last told each scroll view stands, with how far the view could move here then (None before its
    /// first draw), and the number of a scroll it has not answered.
    told: HashMap<String, (f32, Option<f32>)>,
    scroll_unanswered: Option<u64>,
    /// The scrolls the app asked for that wait for the layout of the next draw, and the number of the last one taken in.
    scrolls: Vec<Scroll>,
    scroll_seq: u64,
}

impl Default for TreeScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeScreen {
    pub fn new() -> Self {
        Self {
            store: TreeStore::default(),
            last: None,
            shown: 0,
            changes: HashSet::new(),
            moved: false,
            stale: false,
            edited: false,
            images: 0,
            renew: false,
            frame: FrameState::new(),
            calls: Calls::default(),
            waiting: VecDeque::new(),
            room: MAX_WAITING_ACTS,
            taken: 0,
            unheard: HashSet::new(),
            unanswered: VecDeque::new(),
            edits: HashMap::new(),
            fields: Fields::default(),
            views: None,
            told: HashMap::new(),
            scroll_unanswered: None,
            scrolls: Vec::new(),
            scroll_seq: 0,
        }
    }

    /// Starts a connection. The server sends the whole screen again on each one, so the store starts from nothing, and the
    /// last screen stays drawn until then. A resumed session keeps the focus, the scrolling and the acts that wait. It ran the
    /// input up to `input_seq`, and the acts numbered in `resent` go to it again; an edit whose act is in neither is lost, and
    /// is no longer shown. Any other session starts from nothing.
    pub fn begin(&mut self, resumed: bool, input_seq: u64, resent: &HashSet<u64>) {
        let last = std::mem::take(&mut self.store);
        if last.root().is_some() {
            self.last = Some(last);
        }
        self.views = None;
        self.told.clear();
        self.scroll_unanswered = None;
        self.unanswered.clear();
        if resumed {
            self.keep_edits(|seq| seq <= input_seq || resent.contains(&seq));
            let mut again: Vec<u64> = resent.iter().copied().collect();
            again.sort_unstable();
            self.unanswered.extend(again);
        } else {
            self.edits.clear();
            self.waiting.clear();
            self.unheard.clear();
            self.scrolls.clear();
            self.scroll_seq = 0;
            self.renew = true;
        }
    }

    /// Takes one update. An update that breaks a rule of the tree is an error and changes nothing.
    pub fn apply(&mut self, update: TreeUpdate) -> Result<(), WireError> {
        let acked = update.acked;
        let scrolls = update.scrolls.clone();
        // An update of texts and the like leaves the scroll views as they are.
        let is_view = |node: Option<&Node>| matches!(node, Some(Node::ScrollView { .. }));
        let same_views = !update.reset
            && update.ops.iter().all(|op| match op {
                Op::Content { id, node } => !is_view(Some(node)) && !is_view(self.store.node(*id)),
                Op::Splice { .. } => false,
            });
        self.store.apply(update)?;
        self.last = None;
        let Changes { all, content, children } = self.store.take_changes();
        self.moved |= all || !children.is_empty();
        if self.moved {
            self.changes.clear();
        } else {
            self.changes.extend(content);
        }
        // Only the last ones are kept for a window that does not draw.
        self.scrolls.extend(scrolls.into_iter().filter(|scroll| scroll.seq > self.scroll_seq));
        self.scroll_seq = self.scrolls.last().map_or(self.scroll_seq, |scroll| scroll.seq);
        let over = self.scrolls.len().saturating_sub(tree::MAX_UPDATE_SCROLLS);
        self.scrolls.drain(..over);
        // The server forgets where a view stood once a screen lacks it. The client keeps the place, so it tells it again if
        // the view comes back.
        if !same_views {
            self.views = None;
        }
        if !same_views && !self.told.is_empty() {
            let views = views_of(&mut self.views, &self.store);
            self.told.retain(|id, _| views.contains(id));
            let mut places = self.frame.interaction.scroll_offsets.borrow_mut();
            if places.len() > MAX_SCROLL_PLACES {
                places.retain(|id, _| views.contains(id));
            }
        }
        self.stale = true;
        self.acked(acked);
        Ok(())
    }

    /// The server has run every input and act up to `seq`, so its text of an input has the edits up to there, as the app took
    /// them. Only the later ones are still made on it here.
    pub fn acked(&mut self, seq: u64) {
        while self.unanswered.front().is_some_and(|&first| first <= seq) {
            self.unanswered.pop_front();
        }
        if self.scroll_unanswered.is_some_and(|sent| sent <= seq) {
            self.scroll_unanswered = None;
        }
        self.keep_edits(|edit| edit > seq);
    }

    /// Drops the edits whose number `keep` refuses, and what they showed.
    fn keep_edits(&mut self, keep: impl Fn(u64) -> bool) {
        let mut dropped = false;
        self.edits.retain(|_, edits| {
            let before = edits.len();
            edits.retain(|(seq, _)| keep(*seq));
            dropped |= edits.len() != before;
            !edits.is_empty()
        });
        self.stale |= dropped;
        self.edited |= dropped;
    }

    /// Whether the next draw shows something the last one did not, other than what `input` answers.
    pub fn changed(&self, mirror: &Mirror) -> bool {
        self.store.root().is_some() && (self.stale || self.images != mirror.images_taken())
    }

    /// The tree the server sent.
    pub fn store(&self) -> &TreeStore {
        &self.store
    }

    /// The state of the window's side of the screen, for a test to compare.
    #[doc(hidden)]
    pub fn frame(&self) -> &FrameState {
        &self.frame
    }

    #[cfg(test)]
    pub(crate) fn frame_mut(&mut self) -> &mut FrameState {
        &mut self.frame
    }

    /// How many times this screen has been laid out. A draw that changes only the hover, the scrolling or the popup does not.
    pub fn layouts(&self) -> u64 {
        self.frame.layouts()
    }

    /// The text the input `id` shows, if an edit of it has no answer yet.
    pub fn edited(&self, id: &str) -> Option<&str> {
        let waits = self.waiting.iter().any(|act| act.input.as_deref() == Some(id));
        self.fields.texts.get(id).filter(|_| waits || self.edits.contains_key(id)).map(String::as_str)
    }

    /// Runs one event of the window against the last frame drawn, as the runner runs it. Returns whether to draw again, and
    /// the box to repaint when nothing outside it changed. What the server has to hear waits in `take_messages`.
    pub fn input(&mut self, event: &WindowEvent) -> (bool, Option<ComputedRect>) {
        let (redraw, hint) = self.frame.input(event);
        let calls = std::mem::take(&mut *self.calls.borrow_mut());
        // The screen drawn is of a session that is gone, and its closures with it. While a resumed one has sent no screen yet,
        // what is done in the last one waits for it: a target keeps its node.
        if self.renew {
            return (redraw, hint);
        }
        let mut edited = false;
        for Call { target, did } in calls {
            match did {
                Did::Act(kind) => {
                    if fits(&kind) {
                        self.wait(target, kind, None);
                    }
                }
                Did::Edit { input, text } => edited |= self.edit(target, input, &text),
            }
        }
        self.stale |= edited;
        self.edited |= edited;
        (redraw || edited, if edited { None } else { hint })
    }

    /// Makes the edit that gives the input `id` the text `new`, and shows it. Returns whether the input shows another text.
    fn edit(&mut self, target: Target, id: String, new: &str) -> bool {
        let mut shown = self.fields.texts.get(&id).cloned().unwrap_or_default();
        let Some(edit) = TextEdit::between(&shown, new) else {
            return false;
        };
        let mut edited = false;
        // A paste may be longer than an act carries.
        for part in edit.split(tree::MAX_CHANGE_BYTES) {
            let text = part.apply(&shown);
            if !self.wait(target, ActKind::Change(part), Some(id.clone())) {
                break;
            }
            shown = text;
            edited = true;
        }
        if edited {
            // The next character edits this text, even with no draw between them.
            self.frame.set_input_value(&id, &shown);
            self.fields.texts.insert(id, shown);
        }
        edited
    }

    /// How many acts may wait from now on, at most `MAX_WAITING_ACTS`. Those that wait already stay.
    pub fn set_room(&mut self, room: usize) {
        self.room = room.min(MAX_WAITING_ACTS);
    }

    /// How many acts were taken in since the start, sent or not. One that was refused does not count.
    pub fn acts_taken(&self) -> u64 {
        self.taken
    }

    /// The first act the server has not answered.
    pub fn first_unanswered(&self) -> Option<u64> {
        self.unanswered.front().copied()
    }

    /// How many acts wait for their number.
    pub fn acts_waiting(&self) -> usize {
        self.waiting.len()
    }

    /// Puts an act behind the ones that wait. Returns false when there is no room for it.
    fn wait(&mut self, target: Target, kind: ActKind, input: Option<String>) -> bool {
        let moved = matches!(kind, ActKind::Pointer { kind: tree::PointerKind::Move, .. });
        let taken = self.take_in(target, kind, input);
        self.taken += u64::from(taken);
        if !taken && !moved {
            eprintln!("ract-client: {} acts wait for the server already, so a new one is dropped", self.waiting.len());
        }
        taken
    }

    fn take_in(&mut self, target: Target, mut kind: ActKind, input: Option<String>) -> bool {
        // Only the last position matters of a pointer that moves over one box. Edits of one input go up as one, so that what
        // is typed while the server is slow or away is one act and not one per key.
        if let Some(last) = self.waiting.back_mut().filter(|last| last.target == target) {
            kind = match (&mut last.kind, kind) {
                (
                    old @ ActKind::Pointer { kind: tree::PointerKind::Move, .. },
                    new @ ActKind::Pointer { kind: tree::PointerKind::Move, .. },
                ) => {
                    *old = new;
                    last.frame = self.shown;
                    return true;
                }
                (ActKind::Change(edit), ActKind::Change(next)) => match edit.join(next) {
                    Ok(()) => {
                        last.frame = self.shown;
                        return true;
                    }
                    Err(next) => ActKind::Change(next),
                },
                (_, kind) => kind,
            };
        }
        let crossing = crossing(target, &kind);
        if let Some((crossing, false)) = &crossing {
            // The server did not hear of the enter, so it hears of no leave.
            if self.unheard.remove(crossing) {
                return true;
            }
        }
        if self.waiting.len() >= self.room {
            let moved = |w: &Waiting| matches!(w.kind, ActKind::Pointer { kind: tree::PointerKind::Move, .. });
            if let Some(at) = self.waiting.iter().position(moved) {
                self.waiting.remove(at);
            } else {
                match crossing {
                    // A box the server heard the pointer enter must not stay entered. The leave takes its enter out when that
                    // still waits, and goes past the limit when not: once, however often the box is left.
                    Some((left, false)) => {
                        let same = |w: &Waiting| self::crossing(w.target, &w.kind).filter(|(crossing, _)| *crossing == left);
                        match self.waiting.iter().rposition(|w| same(w).is_some()) {
                            Some(at) if same(&self.waiting[at]).is_some_and(|(_, enters)| enters) => {
                                self.waiting.remove(at);
                                return true;
                            }
                            Some(_) => return true,
                            None => {}
                        }
                    }
                    Some((entered, true)) => {
                        self.unheard.insert(entered);
                        return false;
                    }
                    None => return false,
                }
            }
        }
        self.waiting.push_back(Waiting { target, kind, input, frame: self.shown });
        true
    }

    /// What the server has to hear now, numbered on from `seq`: where the scroll views stand, and then the acts, of which at
    /// most `MAX_PENDING_ACTS` are unanswered. With no other act one scroll is unanswered at a time, so a wheel that turns
    /// fast sends the last place and not each one. Nothing goes before the first screen of the connection: until then, as while
    /// there is no connection, the acts wait, where the edits of one input are one act. Call it only when the messages will be
    /// sent.
    pub fn take_messages(&mut self, seq: &mut u64) -> Vec<ClientMsg> {
        let mut out = Vec::new();
        if self.store.root().is_none() {
            return out;
        }
        let acts = MAX_PENDING_ACTS.saturating_sub(self.unanswered.len()).min(self.waiting.len());
        let places = self.frame.interaction.scroll_offsets.borrow();
        if !places.is_empty() && (acts > 0 || self.scroll_unanswered.is_none()) {
            let views = views_of(&mut self.views, &self.store);
            let limits: HashMap<&str, f32> = self.frame.scroll_limits().collect();
            for (id, &offset) in places.iter().filter(|(id, _)| views.contains(*id)) {
                // The server holds a scroll to the end the view has there. When that end moves here, what it did with the last
                // scroll may not be this place, so it hears of it again.
                let place = (offset, limits.get(id.as_str()).copied());
                let told = self.told.get(id).copied();
                if told == Some(place) || (offset == 0.0 && told.is_none_or(|(told, _)| told == 0.0)) {
                    continue;
                }
                *seq += 1;
                self.scroll_unanswered = Some(*seq);
                out.push(ClientMsg::Input(InputEvent { seq: *seq, event: Event::Scroll { id: id.clone(), offset } }));
                self.told.insert(id.clone(), place);
            }
        }
        drop(places);
        for Waiting { target, kind, input, frame } in self.waiting.drain(..acts) {
            *seq += 1;
            if let (Some(id), ActKind::Change(edit)) = (input, &kind) {
                self.edits.entry(id).or_default().push((*seq, edit.clone()));
            }
            self.unanswered.push_back(*seq);
            out.push(ClientMsg::Act(Act { target, frame, seq: *seq, kind }));
        }
        out
    }

    /// Drops the acts that wait, as a client that keeps no input does while it is not connected. The inputs they edited go
    /// back to the text they had.
    pub fn discard(&mut self) {
        self.edited |= self.waiting.iter().any(|act| act.input.is_some());
        self.stale |= self.edited;
        self.waiting.clear();
    }

    /// Draws the screen for a window of `size` device pixels at `scale`: the fonts that came in go to `text` first, then
    /// layout and paint run as in a local window. What changed since the last draw is put in the boxes that draw left, and
    /// with no change only the paint runs. An error is a tree that lacks a node or a style.
    pub fn draw<T: FrameText>(
        &mut self,
        mirror: &mut Mirror,
        text: &mut T,
        size: (u32, u32),
        scale: f32,
    ) -> Result<Vec<DisplayCommand>, WireError> {
        if self.store.root().is_some() && std::mem::take(&mut self.renew) {
            let cursor = self.frame.interaction.cursor_pos;
            self.frame = FrameState::new();
            self.frame.interaction.cursor_pos = cursor;
        }
        {
            let mut inbox = self.frame.fonts.borrow_mut();
            inbox.faces.extend(mirror.take_fonts().into_iter().map(|data| FontFile { file: None, data }));
            if let Some(family) = mirror.take_sans() {
                inbox.sans_family = Some(family);
            }
        }
        let scrolls = std::mem::take(&mut self.scrolls);
        // The render has no root to make: it asks for the app's scrolls, as the app's root does in a local window, and
        // registers the fonts.
        let mut root = |cx: &mut aura_core::HookContext, _: f64, _: f64, _: f64| {
            scrolls.iter().for_each(|scroll| cx.request_scroll(scroll.key, action_of(scroll)));
            cx.mark_root_unchanged();
            Element::Fragment(Vec::new())
        };
        self.frame.render(&mut root, text, size, scale);
        if self.changed(mirror) || !self.frame.is_kept(size, scale) {
            self.update(mirror, text, size, scale)?;
        }
        let (mut commands, refocus) = self.frame.lay_out_kept(text, size, scale);
        if refocus {
            // Focus moved while painting. The window draws again on its next redraw, so the screen does the same at once.
            commands = self.frame.lay_out_kept(text, size, scale).0;
        }
        if !scrolls.is_empty() {
            // The server may have made the scrolls on a layout of its own, so it hears where each view stands here, moved or not.
            let views = views_of(&mut self.views, &self.store);
            for id in self.frame.interaction.scroll_offsets.borrow().keys().filter(|id| views.contains(*id)) {
                self.told.insert(id.clone(), (f32::NAN, None));
            }
        }
        // An image whose pixels have not come, or that has none, keeps its box and draws nothing.
        commands.retain(|cmd| match cmd {
            DisplayCommand::Image { rgba, width, height, .. } => {
                aura_render::holds_pixels(*width, *height, rgba)
            }
            _ => true,
        });
        Ok(commands)
    }

    /// Brings the boxes of the frame up to the store, the edits and the images: only those that changed, when what changed is
    /// in nodes that stay where they are.
    fn update<T: FrameText>(&mut self, mirror: &Mirror, text: &mut T, size: (u32, u32), scale: f32) -> Result<(), WireError> {
        let store = self.last.as_ref().unwrap_or(&self.store);
        let mut edits: HashMap<&str, Vec<&TextEdit>> = HashMap::new();
        for (id, sent) in &self.edits {
            edits.insert(id, sent.iter().map(|(_, edit)| edit).collect());
        }
        for act in &self.waiting {
            if let (Some(id), ActKind::Change(edit)) = (&act.input, &act.kind) {
                edits.entry(id).or_default().push(edit);
            }
        }
        let shown = std::mem::take(&mut self.fields);
        let builder = Builder { store, mirror, edits, fields: RefCell::new(shown), calls: &self.calls };
        let mut ids = std::mem::take(&mut self.changes);
        let mut patched = false;
        if self.frame.is_kept(size, scale) && !std::mem::take(&mut self.moved) {
            let fields = builder.fields.borrow();
            if self.edited {
                ids.extend(&fields.inputs);
            }
            if self.images != mirror.images_taken() {
                ids.extend(&fields.images);
            }
            drop(fields);
            let elements: Result<HashMap<u32, Element>, WireError> =
                ids.into_iter().map(|id| Ok((id.0, builder.assemble(builder.node(id)?, Vec::new())?))).collect();
            patched = self.frame.patch(elements?, text, size, scale);
        }
        if !patched {
            // The fields are found again on the way.
            builder.fields.take();
            let root = store.root().map_or(Ok(Element::Fragment(Vec::new())), |root| builder.element(root))?;
            let mut tags = Tags::with_capacity(store.len());
            store.root().into_iter().for_each(|id| tag(store, id, &root, &mut tags));
            self.frame.rebuild(&root, tags, text, size, scale);
        }
        self.shown = store.seq();
        self.fields = builder.fields.into_inner();
        self.images = mirror.images_taken();
        self.stale = false;
        self.edited = false;
        Ok(())
    }
}

/// Notes the id of each element that is a box of its own, from `element`, which is the node `id`, in.
fn tag(store: &TreeStore, id: NodeId, element: &Element, tags: &mut Tags) {
    let children = match element {
        Element::Div { children, .. } | Element::Button { children, .. } => children,
        Element::ScrollView(props) => &props.children,
        Element::Fragment(items) => items,
        Element::Background(inner, _) | Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) => {
            std::slice::from_ref(&**inner)
        }
        Element::Span { .. } | Element::Paragraph { .. } | Element::TextInput(_) | Element::Image(_) => &[],
    };
    // What a wrapper adds goes in the box of its child, which has the child's id.
    if !matches!(
        element,
        Element::Fragment(_) | Element::Background(..) | Element::Measured(..) | Element::Pointer(..) | Element::Anchor(..)
    ) {
        tags.insert(std::ptr::from_ref(element) as usize, id.0);
    }
    store.children(id).iter().zip(children).for_each(|(id, child)| tag(store, *id, child, tags));
}
fn action_of(scroll: &Scroll) -> ScrollAction {
    let align = |align| match align {
        tree::ScrollAlign::Start => ScrollAlign::Start,
        tree::ScrollAlign::Center => ScrollAlign::Center,
        tree::ScrollAlign::End => ScrollAlign::End,
        tree::ScrollAlign::Nearest => ScrollAlign::Nearest,
    };
    match scroll.action {
        tree::ScrollAction::To { top, left } => ScrollAction::To { top, left },
        tree::ScrollAction::IntoView { block, inline } => ScrollAction::IntoView { block: align(block), inline: align(inline) },
    }
}

/// The scroll views of the store's screen, found once per update.
fn views_of<'a>(views: &'a mut Option<HashSet<String>>, store: &TreeStore) -> &'a HashSet<String> {
    views.get_or_insert_with(|| {
        let mut found = HashSet::new();
        store.root().into_iter().for_each(|root| scroll_views(store, root, &mut found));
        found
    })
}

/// Adds the id of each scroll view of the screen from `node` in to `views`.
fn scroll_views(store: &TreeStore, node: NodeId, views: &mut HashSet<String>) {
    if let Some(Node::ScrollView { id, .. }) = store.node(node) {
        views.insert(id.clone());
    }
    store.children(node).iter().for_each(|child| scroll_views(store, *child, views));
}

/// Whether the server takes `kind`: its numbers are finite and its text is not too long.
fn fits(kind: &ActKind) -> bool {
    match kind {
        ActKind::Click { x, y, width, height } => [x, y, width, height].iter().all(|v| v.is_finite()),
        ActKind::Pointer { x, y, .. } => x.is_finite() && y.is_finite(),
        ActKind::Change(edit) => edit.inserted.len() <= tree::MAX_CHANGE_BYTES,
        ActKind::KeyDown(key) => key.len() <= tree::MAX_KEY_BYTES,
        ActKind::Choose { value, .. } => value.len() <= tree::MAX_CHANGE_BYTES,
        ActKind::Layout { .. } => true,
    }
}

const _: () = assert!(size_of::<Element>() as u64 <= tree::ELEMENT_BYTES && size_of::<InlineRun>() as u64 <= tree::RUN_BYTES);
// The blocks a span and a host take are counted with room for the allocator's part and the host's closure.
const _: () = assert!(size_of::<PointerSpan>() as u64 + 32 <= tree::SPAN_BYTES && size_of::<PointerSpec>() as u64 + 128 <= tree::HOST_BYTES);

/// The nodes of the last screen drawn that change with more than the store.
#[derive(Default)]
struct Fields {
    /// The text each input shows, by the input's id: the server's, with the edits it has not answered made on it.
    texts: HashMap<String, String>,
    inputs: Vec<NodeId>,
    /// The images, whose pixels may come after them.
    images: Vec<NodeId>,
}

/// Turns the nodes of a store back into the elements they were made of.
struct Builder<'a> {
    store: &'a TreeStore,
    mirror: &'a Mirror,
    /// The edits to make on the server's text of an input, by its id and in order.
    edits: HashMap<&'a str, Vec<&'a TextEdit>>,
    fields: RefCell<Fields>,
    calls: &'a Calls,
}

impl Builder<'_> {
    fn element(&self, id: NodeId) -> Result<Element, WireError> {
        let node = self.node(id)?;
        match node {
            Node::TextInput { .. } => self.fields.borrow_mut().inputs.push(id),
            Node::Image(_) | Node::Background { .. } => self.fields.borrow_mut().images.push(id),
            _ => (),
        }
        let below = self.store.children(id);
        let mut children = Vec::with_capacity(below.len());
        for child in below {
            children.push(self.element(*child)?);
        }
        self.assemble(node, children)
    }

    fn node(&self, id: NodeId) -> Result<&Node, WireError> {
        self.store.node(id).ok_or(WireError::BadTree("a node the tree does not have"))
    }

    /// The element of `node`, whose children are built. It is apart from the walk so that a deep tree takes little stack.
    #[inline(never)]
    fn assemble(&self, node: &Node, mut children: Vec<Element>) -> Result<Element, WireError> {
        // A node that wraps one child always has it: the store takes no other.
        let mut only = || Box::new(children.pop().unwrap_or(Element::Fragment(Vec::new())));
        Ok(match node {
            Node::Div { style, hover_style, ancestor_hover_style, hover_anchor, click, .. } => Element::Div {
                style: self.style(*style)?,
                hover_style: self.optional(*hover_style)?,
                ancestor_hover_style: self.optional(*ancestor_hover_style)?,
                hover_anchor: *hover_anchor,
                on_click: self.click(*click),
                children,
            },
            Node::Button { style, hover_style, ancestor_hover_style, hover_anchor, click, select, .. } => Element::Button {
                style: self.style(*style)?,
                hover_style: self.optional(*hover_style)?,
                ancestor_hover_style: self.optional(*ancestor_hover_style)?,
                hover_anchor: *hover_anchor,
                on_click: self.click(*click),
                children,
                select: select.as_ref().map(|select| self.select(select)),
            },
            Node::Span { style, text } => Element::Span { style: self.style(*style)?, text: text.clone() },
            Node::Paragraph { style, runs, click } => Element::Paragraph {
                style: self.style(*style)?,
                runs: runs.iter().map(|run| self.run(run)).collect::<Result<_, _>>()?,
                on_click: self.click(*click),
            },
            Node::ScrollView { id, style, .. } => Element::ScrollView(ScrollViewProps {
                id: id.clone(),
                style: self.style(*style)?,
                children,
            }),
            Node::TextInput {
                id,
                value,
                placeholder,
                multiline,
                auto_focus,
                focused_style,
                placeholder_style,
                style,
                change,
                key_down,
            } => Element::TextInput(TextInputProps {
                id: id.clone(),
                value: self.text(id, value),
                placeholder: placeholder.clone(),
                multiline: *multiline,
                auto_focus: *auto_focus,
                focused_style: self.style(*focused_style)?,
                placeholder_style: self.style(*placeholder_style)?,
                style: self.style(*style)?,
                on_change: change.map(|target| self.edit_handler(target, id.clone())),
                on_key_down: key_down.map(|target| self.key_handler(target)),
            }),
            Node::Image(image) => Element::Image(self.image(image)?),
            Node::Fragment => Element::Fragment(children),
            // The server lays out what its app measures, so the box is not sent.
            Node::Measured { layout, .. } => {
                Element::Measured(only(), keyed(LayoutHandler::new(|_| {}), *layout))
            }
            Node::Background { image, .. } => Element::Background(only(), self.image(image)?),
            Node::Pointer { key, kinds, target, .. } => Element::Pointer(
                only(),
                PointerSpec { key: *key, kinds: *kinds, handler: self.pointer(*target), hover: None },
            ),
            Node::Anchor { key, .. } => Element::Anchor(only(), *key),
        })
    }

    /// What the input `id` shows for `value`, the server's text.
    fn text(&self, id: &str, value: &str) -> String {
        let edits = self.edits.get(id).into_iter().flatten();
        let text = edits.fold(value.to_string(), |text, edit| edit.apply(&text));
        self.fields.borrow_mut().texts.insert(id.to_string(), text.clone());
        text
    }

    fn style(&self, id: StyleId) -> Result<Style, WireError> {
        self.store.style(id).cloned().ok_or(WireError::BadTree("a style the tree does not have"))
    }

    fn optional(&self, id: Option<StyleId>) -> Result<Option<Style>, WireError> {
        id.map(|id| self.style(id)).transpose()
    }

    /// An image with the pixels that came under its key, or with none until they do. Its size is the node's either way, so
    /// the layout does not move when they come.
    fn image(&self, image: &tree::Image) -> Result<ImageProps, WireError> {
        let stored = self.mirror.image(image.key).filter(|stored| (stored.width, stored.height) == (image.width, image.height));
        Ok(ImageProps {
            key: image.key,
            rgba: stored.map(|stored| stored.rgba.clone()).unwrap_or_default(),
            width: image.width,
            height: image.height,
            style: self.style(image.style)?,
            on_click: self.click(image.click),
            file: None,
        })
    }

    fn run(&self, run: &tree::Run) -> Result<InlineRun, WireError> {
        let host = |host: &tree::PointerHost| {
            PointerSpec { key: host.key, kinds: host.kinds, handler: self.pointer(host.target), hover: None }
        };
        // The store takes only spans that the text has.
        let span = |span: &tree::PointerSpan| PointerSpan {
            range: span.start as usize..span.end as usize,
            specs: span.hosts.iter().map(host).collect(),
        };
        let run_box = |run_box: &tree::RunBox| -> Result<RunBox, WireError> {
            let inline = match run_box {
                tree::RunBox::Anchor(key) => return Ok(RunBox::Anchor(*key)),
                tree::RunBox::Box(inline) => inline,
            };
            Ok(RunBox::Box(Rc::new(InlineBox {
                key: inline.key,
                style: self.style(inline.style)?,
                hover: inline.hover.as_ref().map(|hover| self.run_hover(hover)).transpose()?,
                on_click: self.click(inline.click),
                pointer: inline.pointer.iter().map(host).collect(),
                own: inline.own as usize,
            })))
        };
        Ok(InlineRun {
            text: run.text.clone(),
            style: self.style(run.style)?,
            on_click: self.click(run.click),
            pointer: run.pointer.iter().map(span).collect(),
            hover: run.hover.as_ref().map(|hover| self.run_hover(hover)).transpose()?,
            boxes: run.boxes.iter().map(run_box).collect::<Result<_, _>>()?,
        })
    }

    fn run_hover(&self, hover: &tree::RunHover) -> Result<Box<RunHover>, WireError> {
        Ok(Box::new(RunHover {
            keys: hover.keys.clone(),
            styles: hover.styles.iter().map(|id| self.style(*id)).collect::<Result<_, _>>()?,
            within: self.optional(hover.within)?,
        }))
    }

    fn click(&self, target: Option<Target>) -> Option<ClickHandler> {
        let target = target?;
        if target == Target::NOTHING {
            return Some(ClickHandler::inert());
        }
        let calls = Rc::clone(self.calls);
        let run = move || {
            let rect = current_click_rect().unwrap_or(ComputedRect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 });
            let kind = ActKind::Click { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
            calls.borrow_mut().push(Call { target, did: Did::Act(kind) });
        };
        Some(keyed(ClickHandler::new(run), target))
    }

    fn edit_handler(&self, target: Target, input: String) -> TextChangeHandler {
        let calls = Rc::clone(self.calls);
        let run = move |text| calls.borrow_mut().push(Call { target, did: Did::Edit { input: input.clone(), text } });
        keyed(TextChangeHandler::new(run), target)
    }

    fn key_handler(&self, target: Target) -> TextChangeHandler {
        let calls = Rc::clone(self.calls);
        let run = move |key| calls.borrow_mut().push(Call { target, did: Did::Act(ActKind::KeyDown(key)) });
        keyed(TextChangeHandler::new(run), target)
    }

    fn select(&self, select: &tree::Select) -> SelectInfo {
        let on_choose = select.choose.map(|target| {
            let calls = Rc::clone(self.calls);
            let values: Vec<String> = select.options.iter().map(|(value, _)| value.clone()).collect();
            // The engine gives the value. Two options of one value are the same choice to the app.
            let run = move |value: String| {
                if let Some(index) = values.iter().position(|known| *known == value) {
                    calls.borrow_mut().push(Call { target, did: Did::Act(ActKind::Choose { index: index as u32, value }) });
                }
            };
            keyed(TextChangeHandler::new(run), target)
        });
        SelectInfo { options: select.options.clone(), selected: select.selected as usize, on_choose }
    }

    fn pointer(&self, target: Target) -> PointerHandler {
        let calls = Rc::clone(self.calls);
        let run = move |kind, x, y, inner| {
            let kind = match kind {
                PointerKind::Enter => tree::PointerKind::Enter,
                PointerKind::Leave => tree::PointerKind::Leave,
                PointerKind::Over => tree::PointerKind::Over,
                PointerKind::Out => tree::PointerKind::Out,
                PointerKind::Move => tree::PointerKind::Move,
            };
            calls.borrow_mut().push(Call { target, did: Did::Act(ActKind::Pointer { kind, x, y, target: inner }) });
            // Only the app knows whether the call changed anything, and its next screen says so.
            false
        };
        keyed(PointerHandler::new(run), target)
    }
}

fn keyed<F: ?Sized>(handler: Handler<F>, target: Target) -> Handler<F> {
    handler.with_key(target.0)
}
