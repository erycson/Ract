//! Hit-testing, hover/focus tracking, ScrollView offsets, and TextInput editing.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use aura_layout::ComputedRect;
use aura_render::hover::{clip_region, hovered_ids, region_contains};
use aura_render::scroll;
use aura_render::select::{self, SelectPopup, SelectSlot};
use aura_render::DisplayCommand;

use crate::element::{ClickHandler, InlineRun, PointerHandler, PointerKind, PointerSpec, TextChangeHandler};

/// Scroll offsets by ScrollView id. The window's frame and a synchronous layout share one map.
pub type ScrollOffsets = Rc<RefCell<HashMap<String, f32>>>;

pub struct HitTarget {
    pub index: usize,
    pub rect: ComputedRect,
    pub on_click: ClickHandler,
}

thread_local! {
    static CLICK_RECT: std::cell::Cell<Option<ComputedRect>> = const { std::cell::Cell::new(None) };
}

pub fn current_click_rect() -> Option<ComputedRect> {
    CLICK_RECT.get()
}

impl HitTarget {
    pub fn click(&self) {
        CLICK_RECT.with(|rect| {
            let previous = rect.replace(Some(self.rect));
            (self.on_click)();
            rect.set(previous);
        });
    }
}

pub struct ScrollTarget {
    pub id: String,
    pub rect: ComputedRect,
    pub content_height: f32,
}

pub struct TextInputTarget {
    pub id: String,
    pub rect: ComputedRect,
    pub value: String,
    pub multiline: bool,
    pub auto_focus: bool,
    pub on_change: Option<TextChangeHandler>,
    pub on_key_down: Option<TextChangeHandler>,
}

/// A select the window can open: its slot as the frame paints it, the handler a choice calls (if it has one), and how many
/// targets paint had when the select was painted. A target painted after it that overlaps it means a press on it would not
/// reach it, so such a select is not opened (see `finish_selects`).
pub(crate) struct SelectTarget {
    pub slot: SelectSlot,
    pub on_choose: Option<TextChangeHandler>,
    /// The counts of hit targets, scroll views, text inputs and hover regions when the select was painted.
    marks: [usize; 4],
}

/// Whether two boxes share an area.
fn overlaps(a: ComputedRect, b: ComputedRect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

/// Paragraphs, each with the runs a hover gives it.
pub(crate) type Reflows = Vec<(taffy::NodeId, Rc<Vec<InlineRun>>)>;

#[derive(Default)]
pub struct InteractionState {
    pub hovered_index: Option<usize>,
    pub focused_input: Option<String>,
    pub scroll_offsets: ScrollOffsets,
    pub cursor_pos: (f32, f32),
    /// Whether the pointer has been over the frame, so `cursor_pos` is a position and not the default.
    pointer_known: bool,
    mounted_inputs: HashSet<String>,
    // (quad index, rect) of every element with a hover style, in paint order. Filled by paint.
    // Kept apart from HitTarget: an element's hover must not depend on whether it is clickable.
    hover_regions: RefCell<Vec<(usize, ComputedRect)>>,
    // The hover ids whose change measures a text again, and the paragraphs paint found measured with other runs.
    reflow_ids: RefCell<HashSet<usize>>,
    reflow: RefCell<Reflows>,
    // The ids of the hover-anchor ancestors of the quad paint is at, outermost first. Filled by paint.
    hover_anchors: RefCell<Vec<usize>>,
    hovered: HashSet<usize>,
    /// Whether paint marks each hover-capable element with a `DisplayCommand::Hover`, so a client can resolve the hover
    /// state itself. Only a remote session asks for them; the local window draws without.
    pub hover_slots: bool,
    /// Whether paint marks each select a client may open with a `DisplayCommand::Select`: those with a handler to choose into.
    /// Like `hover_slots`, only a remote session asks for them. Every select with options opens, in the window and in
    /// a session alike (see `popup`).
    pub select_slots: bool,
    /// The popup of the open select, if one is open. A press on a select opens it, and its input is run here (see
    /// `aura_render::select::SelectPopup`), in the window and in a remote session alike.
    pub popup: SelectPopup,
    /// Whether paint marks each box that takes a pointer handler with a `DisplayCommand::Pointer`, so a client knows where
    /// the pointer must reach the server. Only a remote session asks for them.
    pub pointer_slots: bool,
    /// Whether paint marks each scroll view with a `DisplayCommand::Scroll`, so a client can move a view's content itself
    /// (see `aura_render::scroll::ScrollMark`). Only a remote session asks for them.
    pub scroll_regions: bool,
    /// The window in CSS pixels, as the last draw laid it out. An open select's popup keeps inside it.
    pub(crate) viewport: (f32, f32),
    /// The selects the last paint found that a client may open, in paint order.
    select_targets: RefCell<Vec<SelectTarget>>,
    /// The area the last hover or scroll changed, in CSS pixels, for the runner to repaint alone. None when no narrower
    /// area is known. Taken after each interaction.
    repaint_hint: Option<ComputedRect>,
    /// The boxes with pointer handlers the last paint found, in paint order.
    pointer_regions: RefCell<Vec<PointerRegion>>,
    /// The keys of the pointer boxes paint is inside of, innermost last. Only paint moves it.
    pointer_stack: RefCell<Vec<u64>>,
    /// The keys of the boxes the pointer is over, innermost first, as the last move left them.
    pointer_chain: Vec<u64>,
    /// Where the pointer was last, in CSS pixels, or None once it has left the window.
    pointer_pos: Option<(f32, f32)>,
}

/// A box with pointer handlers as paint placed it. `parent` is the key of the nearest pointer box around it.
pub(crate) struct PointerRegion {
    key: u64,
    parent: Option<u64>,
    rect: ComputedRect,
    kinds: u8,
    handler: PointerHandler,
}

/// Paint holds one of these while it is inside a pointer box. Dropping it leaves the box.
pub(crate) struct PointerScope<'a> {
    state: Option<&'a InteractionState>,
}

impl Drop for PointerScope<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.state {
            state.pointer_stack.borrow_mut().pop();
        }
    }
}

/// The keys of the innermost region under (x, y) and then its parents, innermost first. The last region in paint order
/// that holds the point is the innermost one.
fn pointer_chain_at(regions: &[PointerRegion], x: f32, y: f32) -> Vec<u64> {
    let Some(mut at) = regions.iter().rev().find(|r| r.rect.contains(x, y)) else { return Vec::new() };
    let mut chain = vec![at.key];
    // A parent is painted before the box inside it, so the walk ends within as many steps as there are regions.
    for _ in 0..regions.len() {
        let Some(parent) = at.parent else { break };
        let Some(next) = regions.iter().rev().find(|r| r.key == parent) else { break };
        chain.push(parent);
        at = next;
    }
    chain
}

/// The smallest box holding `a` and `b`, with `a` optional.
fn union_rect(a: Option<ComputedRect>, b: ComputedRect) -> ComputedRect {
    let Some(a) = a else { return b };
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    ComputedRect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
}

impl InteractionState {
    pub(crate) fn reconcile_input_focus(&mut self, inputs: &[TextInputTarget]) -> bool {
        let previous = self.focused_input.clone();
        if self.focused_input.as_ref().is_some_and(|id| !inputs.iter().any(|input| &input.id == id)) {
            self.focused_input = None;
        }
        let mut mounted = HashSet::new();
        let mut new_target = None;
        for input in inputs {
            if input.auto_focus && new_target.is_none() && !self.mounted_inputs.contains(&input.id) {
                new_target = Some(input.id.clone());
            }
            mounted.insert(input.id.clone());
        }
        self.mounted_inputs = mounted;
        if let Some(target) = new_target {
            self.focused_input = Some(target);
        }
        self.focused_input != previous
    }
    /// Every hover region under the cursor is hovered, as CSS :hover applies to ancestors too.
    /// `hovered_index` keeps the deepest one. Click targets are not consulted here.
    pub fn update_hover(&mut self, x: f32, y: f32, _hits: &[HitTarget]) -> bool {
        self.cursor_pos = (x, y);
        self.pointer_known = true;
        self.repaint_hint = None;
        let regions = self.hover_regions.borrow();
        let hovered = hovered_ids(regions.iter().copied(), x, y);
        let deepest = regions
            .iter()
            .rev()
            .find(|(_, rect)| region_contains(rect, x, y))
            .map(|(index, _)| *index);
        let changed = hovered != self.hovered || deepest != self.hovered_index;
        if changed {
            // The boxes of the regions whose hover moved, the deepest before and after included.
            let moved = regions.iter().filter(|(index, _)| {
                hovered.contains(index) != self.hovered.contains(index)
                    || Some(*index) == deepest
                    || Some(*index) == self.hovered_index
            });
            self.repaint_hint = moved.fold(None, |area, (_, rect)| Some(union_rect(area, *rect)));
            // A hover that changes the measure of a text moves what is around it, so no one box holds the change.
            if self.reflow_ids.borrow().iter().any(|id| hovered.contains(id) != self.hovered.contains(id)) {
                self.repaint_hint = None;
            }
        }
        drop(regions);
        self.hovered = hovered;
        self.hovered_index = deepest;
        changed
    }

    /// The area the last hover or scroll changed, for the runner to repaint alone. Taken once per interaction.
    pub fn take_repaint_hint(&mut self) -> Option<ComputedRect> {
        self.repaint_hint.take()
    }

    pub fn is_hovered(&self, index: usize) -> bool {
        self.hovered.contains(&index)
    }

    /// Paint calls this as a pass starts, so pointer boxes never outlive their frame.
    pub(crate) fn begin_pointer_pass(&self) {
        self.pointer_regions.borrow_mut().clear();
        self.pointer_stack.borrow_mut().clear();
    }

    /// Paint enters a box at `rect`. A box with no pointer spec, or one that wants no kind, is no region and changes
    /// nothing. The region stays the parent of what paint draws inside it until the returned scope drops.
    pub(crate) fn enter_pointer(&self, spec: Option<&PointerSpec>, rect: ComputedRect) -> PointerScope<'_> {
        let Some(spec) = spec.filter(|spec| spec.kinds != 0) else { return PointerScope { state: None } };
        let parent = self.pointer_stack.borrow().last().copied();
        self.pointer_regions.borrow_mut().push(PointerRegion {
            key: spec.key,
            parent,
            rect,
            kinds: spec.kinds,
            handler: spec.handler.clone(),
        });
        self.pointer_stack.borrow_mut().push(spec.key);
        PointerScope { state: Some(self) }
    }

    /// Moves the pointer to (x, y) and fires what it crossed, against the last paint's boxes. Hosts the pointer left get
    /// out (the one left, then its parents, innermost first) and leave. Hosts it reached get enter (outermost first), then
    /// over (innermost first) when the innermost host changed. Then move, if the pointer moved, to every host it is over.
    /// A host that a later paint dropped gets nothing. Returns whether a handler changed state, so the frame is drawn again.
    pub fn update_pointer(&mut self, x: f32, y: f32) -> bool {
        let moved = self.pointer_pos != Some((x, y));
        self.pointer_pos = Some((x, y));
        let chain = pointer_chain_at(&self.pointer_regions.borrow(), x, y);
        self.run_pointer(chain, moved, x, y)
    }

    /// The pointer left the window. Every host it was over gets out and leave, as a move away from all of them would send.
    pub fn leave_pointer(&mut self) -> bool {
        let (x, y) = self.pointer_pos.take().unwrap_or((0.0, 0.0));
        self.run_pointer(Vec::new(), false, x, y)
    }

    /// Sends the calls that moving to `chain` makes, then keeps `chain` as the hosts the pointer is over.
    fn run_pointer(&mut self, chain: Vec<u64>, moved: bool, x: f32, y: f32) -> bool {
        let calls = self.pointer_calls(&chain, moved);
        self.pointer_chain = chain;
        let mut redraw = false;
        for (handler, kind, target) in calls {
            redraw |= handler(kind, x, y, target);
        }
        redraw
    }

    /// The handlers to call for a move to `chain`, in order, with the key of each one's target. A kind is sent only to a
    /// region that asked for it. Out and over name the innermost host as their target, and enter and leave name the box.
    fn pointer_calls(&self, chain: &[u64], moved: bool) -> Vec<(PointerHandler, PointerKind, u64)> {
        let regions = self.pointer_regions.borrow();
        let old = &self.pointer_chain;
        let changed = old.first() != chain.first();
        let mut wanted: Vec<(u64, PointerKind, u64)> = Vec::new();
        if let (true, Some(&from)) = (changed, old.first()) {
            for &key in old {
                wanted.push((key, PointerKind::Out, from));
            }
        }
        for &key in old.iter().filter(|&&key| !chain.contains(&key)) {
            wanted.push((key, PointerKind::Leave, key));
        }
        for &key in chain.iter().rev().filter(|&&key| !old.contains(&key)) {
            wanted.push((key, PointerKind::Enter, key));
        }
        if let (true, Some(&to)) = (changed, chain.first()) {
            for &key in chain {
                wanted.push((key, PointerKind::Over, to));
            }
        }
        if let (true, Some(&to)) = (moved, chain.first()) {
            for &key in chain {
                wanted.push((key, PointerKind::Move, to));
            }
        }
        wanted
            .into_iter()
            .filter_map(|(key, kind, target)| {
                // A host the later paint dropped has no region, so no call reaches a stale callback.
                let region = regions.iter().rev().find(|r| r.key == key)?;
                (region.kinds & kind.bit() != 0).then(|| (region.handler.clone(), kind, target))
            })
            .collect()
    }

    /// Paint calls this when the first quad of a pass starts, so regions never outlive their frame.
    pub(crate) fn begin_hover_pass(&self) {
        self.hover_regions.borrow_mut().clear();
        self.reflow_ids.borrow_mut().clear();
    }

    /// The hover ids whose change measures a text again.
    pub(crate) fn note_reflow_ids(&self, ids: impl IntoIterator<Item = usize>) {
        self.reflow_ids.borrow_mut().extend(ids);
    }

    /// Paint found a paragraph that the hover states give other runs than its box was measured with.
    pub(crate) fn note_reflow(&self, node: taffy::NodeId, runs: Vec<InlineRun>) {
        self.reflow.borrow_mut().push((node, Rc::new(runs)));
    }

    pub(crate) fn take_reflow(&self) -> Reflows {
        self.reflow.take()
    }

    pub(crate) fn add_hover_region(&self, index: usize, rect: ComputedRect) {
        self.hover_regions.borrow_mut().push((index, rect));
    }

    /// Clips the hover regions recorded since the `from`th to `clip`, the box of the scroll view they are inside. A region
    /// takes the pointer only where its view shows it, so a row half out of the view is hovered only in its visible part.
    pub(crate) fn clip_hover_regions(&self, from: usize, clip: ComputedRect) {
        for (_, rect) in self.hover_regions.borrow_mut().iter_mut().skip(from) {
            *rect = clip_region(*rect, clip);
        }
    }

    /// Moves the hover state to the pointer's position over the regions of the last draw. A scroll moves the regions under a
    /// pointer that did not move, so the server asks again where the pointer is. Returns whether the hovered set changed.
    pub fn rehover(&mut self) -> bool {
        if !self.pointer_known {
            return false;
        }
        let (x, y) = self.cursor_pos;
        self.update_hover(x, y, &[])
    }

    /// The ids of the hover anchors paint is inside of, outermost first.
    pub(crate) fn hover_anchor_ids(&self) -> Vec<usize> {
        self.hover_anchors.borrow().clone()
    }

    pub(crate) fn push_hover_anchor(&self, index: usize) {
        self.hover_anchors.borrow_mut().push(index);
    }

    pub(crate) fn pop_hover_anchor(&self) {
        self.hover_anchors.borrow_mut().pop();
    }

    /// Starts a paint pass in a window of `viewport`: the selects of the last pass are forgotten.
    pub(crate) fn begin_selects(&mut self, viewport: (f32, f32)) {
        self.viewport = viewport;
        self.select_targets.get_mut().clear();
    }

    /// The counts of what paint has pushed so far: hit targets, scroll views, text inputs and hover regions. Paint takes
    /// these before a box's children and again after, to see whether the children left a listener behind.
    pub(crate) fn paint_marks(&self, hits: usize, scrolls: usize, inputs: usize) -> [usize; 4] {
        [hits, scrolls, inputs, self.hover_regions.borrow().len()]
    }

    pub(crate) fn add_select(&self, slot: SelectSlot, on_choose: Option<TextChangeHandler>, marks: [usize; 4]) {
        self.select_targets.borrow_mut().push(SelectTarget { slot, on_choose, marks });
    }

    /// The selects the last paint found that the window can open, as their slots.
    pub(crate) fn open_selects(&self) -> Vec<SelectSlot> {
        self.select_targets.borrow().iter().map(|t| t.slot.clone()).collect()
    }

    /// Closes the open popup if the last paint no longer has its select as it was. Called after a paint, once the selects
    /// that paint kept are known.
    pub(crate) fn close_stale_popup(&mut self) {
        if self.popup.is_open() {
            let slots = self.open_selects();
            self.popup.retain(&slots);
        }
    }

    /// Appends the open popup to the frame's commands, over the page. A remote session that asks for pointer slots also
    /// marks the popup's box, so that the client sends the pointer over it to the server, which runs the popup.
    pub(crate) fn paint_popup(&self, commands: &mut Vec<DisplayCommand>) {
        let Some(open) = self.popup.opened() else { return };
        if self.pointer_slots {
            commands.push(DisplayCommand::Pointer(select::layout(&open.slot).box_rect));
        }
        commands.extend(select::commands(&open.slot, &open.state));
    }

    /// Ends a paint pass. A select that a target painted after it overlaps is not one the window may open: a press on it
    /// would reach that target instead, so it is dropped from the selects, and its marker from `commands`. The rest keep
    /// their markers.
    pub(crate) fn finish_selects(
        &self,
        commands: &mut Vec<DisplayCommand>,
        hits: &[HitTarget],
        scrolls: &[ScrollTarget],
        inputs: &[TextInputTarget],
    ) {
        let regions = self.hover_regions.borrow();
        let mut targets = self.select_targets.borrow_mut();
        targets.retain(|t| {
            let rect = t.slot.rect;
            let [h, s, i, r] = t.marks;
            let covered = hits[h..].iter().any(|hit| overlaps(hit.rect, rect))
                || scrolls[s..].iter().any(|scroll| overlaps(scroll.rect, rect))
                || inputs[i..].iter().any(|input| overlaps(input.rect, rect))
                || regions[r..].iter().any(|(_, region)| overlaps(*region, rect));
            !covered
        });
        commands.retain(|cmd| match cmd {
            DisplayCommand::Select(slot) => targets.iter().any(|t| t.slot.id == slot.id),
            _ => true,
        });
    }

    /// The slot of the select `id` as the last paint drew it, if a client may open it.
    pub fn select_slot(&self, id: usize) -> Option<SelectSlot> {
        self.select_targets.borrow().iter().find(|t| t.slot.id == id).map(|t| t.slot.clone())
    }

    /// Runs a choice made in an open select: option `index` of the select `id`, whose value must be `value` as the last paint
    /// drew it. Returns whether the choice matched the frame; one that does not is dropped. A select with no handler accepts
    /// a choice and runs nothing.
    pub fn choose(&self, id: usize, index: usize, value: &str) -> bool {
        let handler = {
            let targets = self.select_targets.borrow();
            let Some(target) = targets.iter().find(|t| t.slot.id == id) else { return false };
            if target.slot.options.get(index).map(|(v, _)| v.as_str()) != Some(value) {
                return false;
            }
            target.on_choose.clone()
        };
        if let Some(handler) = handler {
            handler(value.to_string());
        }
        true
    }

    pub fn handle_click(
        &mut self,
        x: f32,
        y: f32,
        hits: &[HitTarget],
        inputs: &[TextInputTarget],
    ) -> bool {
        let mut changed = false;

        let new_focus = inputs
            .iter()
            .rev()
            .find(|inp| inp.rect.contains(x, y))
            .map(|inp| inp.id.clone());
        if new_focus != self.focused_input {
            self.focused_input = new_focus;
            changed = true;
        }

        if let Some(hit) = hits.iter().rev().find(|h| h.rect.contains(x, y)) {
            hit.click();
            changed = true;
        }
        changed
    }

    pub fn handle_wheel(&mut self, delta_y: f32, scrolls: &[ScrollTarget]) -> bool {
        let (x, y) = self.cursor_pos;
        self.repaint_hint = None;
        for s in scrolls.iter().rev() {
            if s.rect.contains(x, y) {
                let cur = self.scroll_offsets.borrow().get(&s.id).copied().unwrap_or(0.0);
                let Some(next) = scroll::wheel_offset(cur, delta_y, s.content_height, s.rect.height) else {
                    return false;
                };
                self.scroll_offsets.borrow_mut().insert(s.id.clone(), next);
                // The scrolled box is the area the runner repaints for this scroll. Anything the scroll changes outside
                // it is still repainted, since the frame's diff finds it.
                self.repaint_hint = Some(s.rect);
                return true;
            }
        }
        false
    }

    pub fn handle_char(&mut self, ch: char, inputs: &[TextInputTarget]) -> bool {
        let Some(focused_id) = &self.focused_input else {
            return false;
        };
        let Some(target) = inputs.iter().find(|i| &i.id == focused_id) else {
            return false;
        };
        let mut next = target.value.clone();
        match ch {
            '\u{0008}' => {
                // Backspace
                next.pop();
            }
            '\r' | '\n' => {
                if target.multiline {
                    next.push('\n');
                } else {
                    return false;
                }
            }
            '\t' => return false,
            c if !c.is_control() => {
                next.push(c);
            }
            _ => return false,
        }
        if let Some(cb) = &target.on_change {
            cb(next);
        }
        true
    }

    pub fn handle_key_down(&self, key: &str, inputs: &[TextInputTarget]) -> bool {
        let handler = self.focused_input.as_ref()
            .and_then(|id| inputs.iter().find(|input| &input.id == id))
            .and_then(|input| input.on_key_down.as_ref());
        if let Some(handler) = handler {
            handler(key.to_owned());
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn autofocus_runs_on_mount_and_allows_blur() {
        let mut state = InteractionState::default();
        let field = TextInputTarget {
            id: "field".into(),
            rect: ComputedRect::default(),
            value: String::new(),
            multiline: false,
            auto_focus: true,
            on_change: None,
            on_key_down: None,
        };
        let inputs = std::slice::from_ref(&field);
        assert!(state.reconcile_input_focus(inputs));
        assert_eq!(state.focused_input.as_deref(), Some("field"));
        state.focused_input = None;
        assert!(!state.reconcile_input_focus(inputs));
        assert!(!state.reconcile_input_focus(&[]));
        assert!(state.reconcile_input_focus(inputs));
        assert!(state.reconcile_input_focus(&[]));
        assert!(state.focused_input.is_none());
    }

    #[test]
    fn scroll_offset_clamps_within_content() {
        let mut state = InteractionState::default();
        state.cursor_pos = (50.0, 50.0);
        let scrolls = vec![ScrollTarget {
            id: "list".to_string(),
            rect: ComputedRect { x: 0.0, y: 0.0, width: 200.0, height: 100.0 },
            content_height: 250.0,
        }];

        assert!(state.handle_wheel(-40.0, &scrolls));
        assert_eq!(state.scroll_offsets.borrow().get("list").copied(), Some(40.0));

        assert!(state.handle_wheel(-500.0, &scrolls));
        assert_eq!(state.scroll_offsets.borrow().get("list").copied(), Some(150.0));

        assert!(state.handle_wheel(500.0, &scrolls));
        assert_eq!(state.scroll_offsets.borrow().get("list").copied(), Some(0.0));
    }

    #[test]
    fn text_input_accepts_portuguese_chars_and_backspace() {
        let mut state = InteractionState::default();
        state.focused_input = Some("name".to_string());
        let latest = Rc::new(std::cell::RefCell::new(String::from("Olá")));
        let latest_cb = Rc::clone(&latest);
        let inputs = vec![TextInputTarget {
            id: "name".to_string(),
            rect: ComputedRect { x: 0.0, y: 0.0, width: 200.0, height: 40.0 },
            value: "Olá".to_string(),
            multiline: false,
            auto_focus: false,
            on_change: Some(TextChangeHandler::new(move |s| *latest_cb.borrow_mut() = s)),
            on_key_down: None,
        }];

        assert!(state.handle_char('ç', &inputs));
        assert_eq!(&*latest.borrow(), "Oláç");

        let inputs2 = vec![TextInputTarget {
            id: "name".to_string(),
            rect: ComputedRect { x: 0.0, y: 0.0, width: 200.0, height: 40.0 },
            value: "Oláç".to_string(),
            multiline: false,
            auto_focus: false,
            on_change: Some(TextChangeHandler::new(move |s| *latest.borrow_mut() = s)),
            on_key_down: None,
        }];
        let changed = Cell::new(false);
        assert!(state.handle_char('\u{0008}', &inputs2));
        let _ = changed;
    }

    #[test]
    fn hover_is_not_stolen_by_a_clickable_child() {
        let mut state = InteractionState::default();
        state.begin_hover_pass();
        state.add_hover_region(0, ComputedRect { x: 0.0, y: 0.0, width: 200.0, height: 200.0 });
        let hits = vec![HitTarget {
            index: 1,
            rect: ComputedRect { x: 0.0, y: 0.0, width: 50.0, height: 50.0 },
            on_click: ClickHandler::new(|| {}),
        }];
        assert!(state.update_hover(25.0, 25.0, &hits));
        assert!(state.is_hovered(0), "the container must stay hovered over its clickable child");
        assert_eq!(state.hovered_index, Some(0));
        assert!(!state.update_hover(25.0, 25.0, &hits), "an unchanged cursor reports no change");
        assert!(state.update_hover(500.0, 500.0, &hits));
        assert!(!state.is_hovered(0));
    }

    /// Every call a pointer handler heard, as (box key, kind, target key).
    type Calls = Rc<RefCell<Vec<(u64, PointerKind, u64)>>>;

    /// A spec whose handler logs its calls to `calls` and answers `redraw`.
    fn logging(calls: &Calls, key: u64, kinds: u8, redraw: bool) -> PointerSpec {
        let calls = Rc::clone(calls);
        let handler = PointerHandler::new(move |kind, _x, _y, target| {
            calls.borrow_mut().push((key, kind, target));
            redraw
        });
        PointerSpec { key, kinds, handler, hover: None }
    }

    const EVERY_KIND: u8 = 0b1_1111;

    fn square(x: f32, y: f32, size: f32) -> ComputedRect {
        ComputedRect { x, y, width: size, height: size }
    }

    /// Paints an outer box (key 1) that holds an inner box (key 2) at (50, 50), as paint would: each scope ends with its box.
    fn paint_nested(state: &InteractionState, calls: &Calls, redraw: bool) {
        state.begin_pointer_pass();
        let outer = logging(calls, 1, EVERY_KIND, redraw);
        let inner = logging(calls, 2, EVERY_KIND, redraw);
        let _outer = state.enter_pointer(Some(&outer), square(0.0, 0.0, 200.0));
        let _inner = state.enter_pointer(Some(&inner), square(50.0, 50.0, 50.0));
    }

    #[test]
    fn pointer_enters_outermost_first_then_overs_and_moves_innermost_first() {
        let calls = Calls::default();
        let mut state = InteractionState::default();
        paint_nested(&state, &calls, false);
        assert!(!state.update_pointer(60.0, 60.0));
        assert_eq!(
            *calls.borrow(),
            vec![
                (1, PointerKind::Enter, 1),
                (2, PointerKind::Enter, 2),
                (2, PointerKind::Over, 2),
                (1, PointerKind::Over, 2),
                (2, PointerKind::Move, 2),
                (1, PointerKind::Move, 2),
            ]
        );
    }

    #[test]
    fn a_move_within_the_same_host_sends_only_move_and_an_unmoved_pointer_nothing() {
        let calls = Calls::default();
        let mut state = InteractionState::default();
        paint_nested(&state, &calls, false);
        state.update_pointer(60.0, 60.0);
        calls.borrow_mut().clear();
        state.update_pointer(61.0, 60.0);
        assert_eq!(*calls.borrow(), vec![(2, PointerKind::Move, 2), (1, PointerKind::Move, 2)]);
        calls.borrow_mut().clear();
        state.update_pointer(61.0, 60.0);
        assert!(calls.borrow().is_empty(), "a pointer that did not move sends no move");
    }

    #[test]
    fn leaving_the_inner_box_outs_and_leaves_it_and_only_overs_the_parent_again() {
        let calls = Calls::default();
        let mut state = InteractionState::default();
        paint_nested(&state, &calls, false);
        state.update_pointer(60.0, 60.0);
        calls.borrow_mut().clear();
        state.update_pointer(10.0, 10.0);
        // Out bubbles from the box left to its parent. Leave goes to the box only. The parent is still under the pointer.
        assert_eq!(
            *calls.borrow(),
            vec![
                (2, PointerKind::Out, 2),
                (1, PointerKind::Out, 2),
                (2, PointerKind::Leave, 2),
                (1, PointerKind::Over, 1),
                (1, PointerKind::Move, 1),
            ]
        );
    }

    #[test]
    fn leaving_the_window_outs_and_leaves_every_host_the_pointer_was_over() {
        let calls = Calls::default();
        let mut state = InteractionState::default();
        paint_nested(&state, &calls, false);
        state.update_pointer(60.0, 60.0);
        calls.borrow_mut().clear();
        assert!(!state.leave_pointer());
        assert_eq!(
            *calls.borrow(),
            vec![(2, PointerKind::Out, 2), (1, PointerKind::Out, 2), (2, PointerKind::Leave, 2), (1, PointerKind::Leave, 1)]
        );
        calls.borrow_mut().clear();
        state.update_pointer(60.0, 60.0);
        assert_eq!(calls.borrow().first(), Some(&(1, PointerKind::Enter, 1)), "coming back enters again");
    }

    #[test]
    fn a_kind_goes_only_to_the_boxes_that_asked_for_it() {
        let calls = Calls::default();
        let mut state = InteractionState::default();
        {
            state.begin_pointer_pass();
            let outer = logging(&calls, 1, PointerKind::Enter.bit(), false);
            let inner = logging(&calls, 2, PointerKind::Move.bit(), false);
            let _outer = state.enter_pointer(Some(&outer), square(0.0, 0.0, 200.0));
            let _inner = state.enter_pointer(Some(&inner), square(50.0, 50.0, 50.0));
        }
        state.update_pointer(60.0, 60.0);
        assert_eq!(*calls.borrow(), vec![(1, PointerKind::Enter, 1), (2, PointerKind::Move, 2)]);
    }

    #[test]
    fn a_box_that_asks_for_no_kind_is_no_region() {
        let calls = Calls::default();
        let mut state = InteractionState::default();
        state.begin_pointer_pass();
        {
            let none = logging(&calls, 1, 0, false);
            let _scope = state.enter_pointer(Some(&none), square(0.0, 0.0, 100.0));
        }
        assert!(state.pointer_regions.borrow().is_empty());
        assert!(!state.update_pointer(10.0, 10.0));
        assert!(calls.borrow().is_empty());
    }

    #[test]
    fn a_handler_that_changed_state_asks_for_a_redraw() {
        let calls = Calls::default();
        let mut state = InteractionState::default();
        paint_nested(&state, &calls, true);
        assert!(state.update_pointer(60.0, 60.0), "enter changed state, so the frame is drawn again");
        let quiet = Calls::default();
        let mut quiet_state = InteractionState::default();
        paint_nested(&quiet_state, &quiet, false);
        assert!(!quiet_state.update_pointer(60.0, 60.0), "handlers that changed nothing draw nothing");
        assert!(!quiet_state.update_pointer(61.0, 60.0));
    }

    #[test]
    fn a_host_a_later_paint_dropped_hears_nothing_more() {
        let calls = Calls::default();
        let mut state = InteractionState::default();
        paint_nested(&state, &calls, false);
        state.update_pointer(60.0, 60.0);
        calls.borrow_mut().clear();
        // The next paint has the outer box only, so the inner one, which the pointer was over, is gone.
        state.begin_pointer_pass();
        {
            let outer = logging(&calls, 1, EVERY_KIND, false);
            let _outer = state.enter_pointer(Some(&outer), square(0.0, 0.0, 200.0));
        }
        state.update_pointer(10.0, 10.0);
        assert_eq!(*calls.borrow(), vec![(1, PointerKind::Out, 2), (1, PointerKind::Over, 1), (1, PointerKind::Move, 1)]);
    }
}
