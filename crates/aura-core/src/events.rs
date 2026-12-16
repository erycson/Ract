//! Hit-testing, hover/focus tracking, ScrollView offsets, and TextInput editing.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use aura_layout::ComputedRect;
use aura_render::hover::hovered_ids;
use aura_render::select::SelectSlot;
use aura_render::DisplayCommand;

use crate::element::{ClickHandler, TextChangeHandler};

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

/// A select a client may open itself: its slot as the frame paints it, the handler a choice calls, and how many targets
/// paint had when the select was painted. A target painted after it that overlaps it means a click on it would not reach it
/// on the server, so such a select is not one a client may open (see `finish_selects`).
pub(crate) struct SelectTarget {
    pub slot: SelectSlot,
    pub on_choose: TextChangeHandler,
    /// The counts of hit targets, scroll views, text inputs and hover regions when the select was painted.
    marks: [usize; 4],
}

/// Whether two boxes share an area.
fn overlaps(a: ComputedRect, b: ComputedRect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

#[derive(Default)]
pub struct InteractionState {
    pub hovered_index: Option<usize>,
    pub focused_input: Option<String>,
    pub scroll_offsets: ScrollOffsets,
    pub cursor_pos: (f32, f32),
    mounted_inputs: HashSet<String>,
    // (quad index, rect) of every element with a hover style, in paint order. Filled by paint.
    // Kept apart from HitTarget: an element's hover must not depend on whether it is clickable.
    hover_regions: RefCell<Vec<(usize, ComputedRect)>>,
    // The ids of the hover-anchor ancestors of the quad paint is at, outermost first. Filled by paint.
    hover_anchors: RefCell<Vec<usize>>,
    hovered: HashSet<usize>,
    /// Whether paint marks each hover-capable element with a `DisplayCommand::Hover`, so a client can resolve the hover
    /// state itself. Only a remote session asks for them; the local window draws without.
    pub hover_slots: bool,
    /// Whether paint marks each select a client may open with a `DisplayCommand::Select`. Like `hover_slots`, only a remote
    /// session asks for them; the local window draws the select with its click cycle as before.
    pub select_slots: bool,
    /// The window in CSS pixels, as the last draw laid it out. An open select's popup keeps inside it.
    pub(crate) viewport: (f32, f32),
    /// The selects the last paint found that a client may open, in paint order.
    select_targets: RefCell<Vec<SelectTarget>>,
    /// The area the last hover or scroll changed, in CSS pixels, for the runner to repaint alone. None when no narrower
    /// area is known. Taken after each interaction.
    repaint_hint: Option<ComputedRect>,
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
        self.repaint_hint = None;
        let regions = self.hover_regions.borrow();
        let hovered = hovered_ids(regions.iter().copied(), x, y);
        let deepest = regions
            .iter()
            .rev()
            .find(|(_, rect)| rect.contains(x, y))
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

    /// Paint calls this when the first quad of a pass starts, so regions never outlive their frame.
    pub(crate) fn begin_hover_pass(&self) {
        self.hover_regions.borrow_mut().clear();
    }

    pub(crate) fn add_hover_region(&self, index: usize, rect: ComputedRect) {
        self.hover_regions.borrow_mut().push((index, rect));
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

    /// The marks a select takes as paint reaches it, after its own hit target and hover region: the counts of what paint
    /// has pushed so far, for `finish_selects` to look at what came after.
    pub(crate) fn select_marks(&self, hits: usize, scrolls: usize, inputs: usize) -> [usize; 4] {
        [hits, scrolls, inputs, self.hover_regions.borrow().len()]
    }

    pub(crate) fn add_select(&self, slot: SelectSlot, on_choose: TextChangeHandler, marks: [usize; 4]) {
        self.select_targets.borrow_mut().push(SelectTarget { slot, on_choose, marks });
    }

    /// Ends a paint pass. A select that a target painted after it overlaps is not one a client may open: a click on it
    /// would reach that target on the server, which the client cannot know. Such a select loses its marker from
    /// `commands`, and it stays a server click. The rest keep their markers.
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

    /// Runs a choice a client made in an open select: option `index` of the select `id`, whose value must be `value` as the
    /// last paint drew it. Returns whether the choice ran; one that does not match the frame is dropped.
    pub fn choose(&self, id: usize, index: usize, value: &str) -> bool {
        let handler = {
            let targets = self.select_targets.borrow();
            let Some(target) = targets.iter().find(|t| t.slot.id == id) else { return false };
            if target.slot.options.get(index).map(|(v, _)| v.as_str()) != Some(value) {
                return false;
            }
            Rc::clone(&target.on_choose)
        };
        handler(value.to_string());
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
                let max_scroll = (s.content_height - s.rect.height).max(0.0);
                let cur = self.scroll_offsets.borrow().get(&s.id).copied().unwrap_or(0.0);
                let next = (cur - delta_y).clamp(0.0, max_scroll);
                if (next - cur).abs() > 0.01 {
                    self.scroll_offsets.borrow_mut().insert(s.id.clone(), next);
                    // The scrolled box is the area the runner repaints for this scroll. Anything the scroll changes outside
                    // it is still repainted, since the frame's diff finds it.
                    self.repaint_hint = Some(s.rect);
                    return true;
                }
                return false;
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
            on_change: Some(Rc::new(move |s| *latest_cb.borrow_mut() = s)),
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
            on_change: Some(Rc::new(move |s| *latest.borrow_mut() = s)),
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
            on_click: Rc::new(|| {}),
        }];
        assert!(state.update_hover(25.0, 25.0, &hits));
        assert!(state.is_hovered(0), "the container must stay hovered over its clickable child");
        assert_eq!(state.hovered_index, Some(0));
        assert!(!state.update_hover(25.0, 25.0, &hits), "an unchanged cursor reports no change");
        assert!(state.update_hover(500.0, 500.0, &hits));
        assert!(!state.is_hovered(0));
    }
}
