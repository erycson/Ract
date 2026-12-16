//! The popup of an open `<select>`: its options listed under the box, the highlighted one filled, and the list scrolled to
//! show it. The server's paint and a client that opens a select both build the popup with these functions, so for the same
//! options and the same state they produce the same display list. The options come with the frame; only the state (the
//! highlight and the scroll) changes on the client.

use std::collections::HashSet;

use aura_layout::{Align, Color, ComputedRect, Style};
use serde::{Deserialize, Serialize};

use crate::DisplayCommand;

/// The most rows the popup shows at once. A longer list scrolls.
pub const MAX_ROWS: usize = 8;
/// The space between a row's edge and its text, in CSS pixels.
const ROW_PAD: f32 = 4.0;
/// The popup's border, in CSS pixels.
const BORDER: f32 = 1.0;
/// A row's text height as a multiple of the font size. The row is the text plus its padding.
const ROW_TEXT: f32 = 1.25;

/// The parts of a select's style that its popup paints with.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub background: Color,
    pub border: Color,
    pub color: Color,
    pub font_size: f32,
    pub font_weight: u16,
    pub line_height: f32,
    pub letter_spacing: f32,
}

/// A select that a client can open itself: where it is, its options as (value, label), which one is selected, the window
/// it lies in (the popup keeps inside it), and the look its popup takes.
#[derive(Debug, Clone)]
pub struct SelectSlot {
    /// The id of the select's quad in the frame, as hover slots have it.
    pub id: usize,
    pub rect: ComputedRect,
    pub options: Vec<(String, String)>,
    pub selected: usize,
    pub viewport: (f32, f32),
    pub look: Look,
}

impl SelectSlot {
    /// Whether two slots describe the same select in the same state. A frame that leaves the select as it was keeps an
    /// open popup open.
    pub fn same(&self, other: &Self) -> bool {
        let r = |rect: &ComputedRect| [rect.x, rect.y, rect.width, rect.height].map(f32::to_bits);
        self.id == other.id
            && r(&self.rect) == r(&other.rect)
            && self.options == other.options
            && self.selected == other.selected
            && self.viewport.0.to_bits() == other.viewport.0.to_bits()
            && self.viewport.1.to_bits() == other.viewport.1.to_bits()
            && self.look == other.look
    }
}

/// Where a popup's box goes, and how tall its rows are.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub box_rect: ComputedRect,
    pub row_h: f32,
    /// How many rows the box shows.
    pub rows: usize,
}

/// The popup's state while it is open: which option is highlighted, and the index of the first row shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PopupState {
    pub highlighted: usize,
    pub scroll: usize,
}

/// The rows the popup shows: every option up to `MAX_ROWS`.
pub fn rows_shown(slot: &SelectSlot) -> usize {
    slot.options.len().min(MAX_ROWS)
}

/// The largest scroll position: the options that do not fit above the first row shown.
fn max_scroll(slot: &SelectSlot) -> usize {
    slot.options.len() - rows_shown(slot)
}

/// Where the popup box goes: under the select, its left edge at the select's, or above it when it does not fit below and
/// does fit above. The box is kept inside the window; it is clamped to the bottom edge when it fits on neither side.
pub fn layout(slot: &SelectSlot) -> Layout {
    let row_h = (slot.look.font_size * ROW_TEXT).ceil() + 2.0 * ROW_PAD;
    let rows = rows_shown(slot);
    let height = rows as f32 * row_h + 2.0 * BORDER;
    let width = slot.rect.width;
    let (view_w, view_h) = slot.viewport;
    let x = slot.rect.x.min(view_w - width).max(0.0);
    let below = slot.rect.y + slot.rect.height;
    let above = slot.rect.y - height;
    let y = if below + height > view_h && above >= 0.0 {
        above
    } else {
        below.min(view_h - height).max(0.0)
    };
    Layout { box_rect: ComputedRect { x, y, width, height }, row_h, rows }
}

impl PopupState {
    /// The state when the popup opens: the selected option highlighted, and in view.
    pub fn opened(slot: &SelectSlot) -> Self {
        let mut state = Self { highlighted: slot.selected.min(slot.options.len().saturating_sub(1)), scroll: 0 };
        state.reveal(slot);
        state
    }

    /// Moves the highlight to `index`, clamped to the options, and scrolls it into view.
    pub fn highlight(&mut self, slot: &SelectSlot, index: usize) {
        self.highlighted = index.min(slot.options.len().saturating_sub(1));
        self.reveal(slot);
    }

    /// Scrolls the list by `rows` (positive is down), within its ends. The highlight does not move.
    pub fn scroll_by(&mut self, slot: &SelectSlot, rows: isize) {
        let max = max_scroll(slot) as isize;
        self.scroll = (self.scroll as isize + rows).clamp(0, max) as usize;
    }

    /// Scrolls the least that brings the highlighted option into the rows shown.
    fn reveal(&mut self, slot: &SelectSlot) {
        let shown = rows_shown(slot);
        if self.highlighted < self.scroll {
            self.scroll = self.highlighted;
        } else if shown > 0 && self.highlighted >= self.scroll + shown {
            self.scroll = self.highlighted + 1 - shown;
        }
        self.scroll = self.scroll.min(max_scroll(slot));
    }
}

/// Whether (x, y) is on the popup's box.
pub fn in_box(slot: &SelectSlot, x: f32, y: f32) -> bool {
    layout(slot).box_rect.contains(x, y)
}

/// The option under (x, y) in the open popup, if the point is on one of its rows shown.
pub fn option_at(slot: &SelectSlot, state: &PopupState, x: f32, y: f32) -> Option<usize> {
    let lay = layout(slot);
    if !lay.box_rect.contains(x, y) {
        return None;
    }
    let inside = y - (lay.box_rect.y + BORDER);
    if inside < 0.0 {
        return None;
    }
    let row = (inside / lay.row_h) as usize;
    if row >= lay.rows {
        return None;
    }
    let index = state.scroll + row;
    (index < slot.options.len()).then_some(index)
}

/// The popup's display list: its box, then each row shown. The highlighted row is filled, and each label is clipped to its
/// row, so a label too long for the box shows only its first line.
pub fn commands(slot: &SelectSlot, state: &PopupState) -> Vec<DisplayCommand> {
    let lay = layout(slot);
    let b = lay.box_rect;
    let look = &slot.look;
    let mut out = vec![DisplayCommand::Quad { rect: b, style: box_style(look) }];
    let width = b.width - 2.0 * BORDER;
    for row in 0..lay.rows {
        let index = state.scroll + row;
        let Some((_, label)) = slot.options.get(index) else { break };
        let rect = ComputedRect {
            x: b.x + BORDER,
            y: b.y + BORDER + row as f32 * lay.row_h,
            width,
            height: lay.row_h,
        };
        let color = if index == state.highlighted {
            out.push(DisplayCommand::Quad { rect, style: Style { background_color: HIGHLIGHT, ..Style::default() } });
            Color::WHITE
        } else {
            look.color
        };
        let text = ComputedRect {
            x: rect.x + ROW_PAD,
            y: rect.y + ROW_PAD,
            width: rect.width - 2.0 * ROW_PAD,
            height: rect.height - 2.0 * ROW_PAD,
        };
        out.push(DisplayCommand::PushClip(rect));
        out.push(DisplayCommand::Text {
            rect: text,
            text: label.clone(),
            font_size: look.font_size,
            font_weight: look.font_weight,
            rotation: (0.0, text.x + text.width * 0.5, text.y + text.height * 0.5),
            italic: false,
            underline: false,
            strikeout: false,
            line_height: look.line_height,
            letter_spacing: look.letter_spacing,
            align: Align::Start,
            color,
        });
        out.push(DisplayCommand::PopClip);
    }
    out
}

/// Where a press went, until its release: to the popup, to the page (`Pass`), or nowhere yet.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Press {
    #[default]
    None,
    Pass,
    Popup,
}

/// An open popup: its select as the last paint drew it, and the popup's state.
#[derive(Debug, Clone)]
pub struct Opened {
    pub slot: SelectSlot,
    pub state: PopupState,
}

/// A choice made in an open popup: option `index` of the select `select`, its `value`, and the pointer position it was made at.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub select: usize,
    pub index: usize,
    pub value: String,
    pub at: (f32, f32),
}

/// What an open popup did with an input.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The input is not the popup's, so it goes on to the page (or to the server).
    Pass,
    /// The popup took the input, so the page does not see it.
    Taken,
    /// A choice of an option other than the selected one.
    Chose(Choice),
}

/// The popup of an open `<select>` as a state machine over the input a window gets. A left press on a select opens it, the
/// pointer highlights the option under it, the wheel and the keys scroll and move the highlight, and a release on an option
/// (or Enter) chooses it. Escape, Tab and a press outside close it. The window's engine runs it, and so does a client that
/// opens selects itself, so the two open, highlight, scroll and choose alike. It knows only positions, keys and characters:
/// each caller turns the `Outcome` into its own result, and calls `take_changed` to learn whether to paint again.
#[derive(Debug, Default)]
pub struct SelectPopup {
    open: Option<Opened>,
    /// Where the last press went, until its release.
    press: Press,
    /// Keys the popup took the press of, so that their release is taken too.
    swallowed_keys: HashSet<u32>,
    /// Set when Enter or Escape closed the popup: the control character the key types comes next, and is taken.
    after_key: bool,
    /// The last pointer position, in the frame's coordinates.
    pointer: (f32, f32),
    /// Whether the popup changed since `take_changed` was last called.
    changed: bool,
}

impl SelectPopup {
    /// The open popup, if one is open.
    pub fn opened(&self) -> Option<&Opened> {
        self.open.as_ref()
    }

    /// Whether a popup is open.
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Whether the popup changed since the last call, so that the frame is drawn again.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// Forgets the press and the keys of a connection that ended: their releases and key ups will not come.
    pub fn reset_input(&mut self) {
        self.press = Press::None;
        self.swallowed_keys.clear();
        self.after_key = false;
    }

    /// Closes the popup if the select it is open on is not one of `selects` as they are now: the frame changed it.
    pub fn retain(&mut self, selects: &[SelectSlot]) {
        if let Some(open) = &self.open {
            if !selects.iter().any(|s| s.same(&open.slot)) {
                self.open = None;
            }
        }
    }

    /// Closes the popup without a choice.
    pub fn close(&mut self) {
        if self.open.take().is_some() {
            self.changed = true;
        }
    }

    /// Any input other than the ones below. The character after an Enter or Escape must come straight after its key.
    pub fn other_input(&mut self) {
        self.after_key = false;
    }

    /// The pointer moved to (x, y): an open popup highlights the option under it.
    pub fn pointer_move(&mut self, x: f32, y: f32) {
        self.pointer = (x, y);
        let Some(open) = &mut self.open else { return };
        if let Some(index) = option_at(&open.slot, &open.state, x, y) {
            if index != open.state.highlighted {
                open.state.highlight(&open.slot, index);
                self.changed = true;
            }
        }
    }

    /// A press at (x, y), `left` for the primary button, over the `selects` of the last paint. A left press on a select opens
    /// its popup with the selected option highlighted, and is taken. With a popup open, a left press on it is taken and the
    /// popup stays; any other press closes it, and is taken with it. Otherwise the press goes on.
    pub fn press_down(&mut self, left: bool, x: f32, y: f32, selects: &[SelectSlot]) -> Outcome {
        self.pointer = (x, y);
        self.after_key = false;
        if let Some(open) = &self.open {
            let on_popup = left && in_box(&open.slot, x, y);
            self.press = Press::Popup;
            if !on_popup {
                self.close();
            }
            return Outcome::Taken;
        }
        if left {
            // The topmost select under the pointer, as paint draws them in order.
            if let Some(slot) = selects.iter().rev().find(|s| s.rect.contains(x, y)) {
                self.open = Some(Opened { state: PopupState::opened(slot), slot: slot.clone() });
                self.press = Press::Popup;
                self.changed = true;
                return Outcome::Taken;
            }
        }
        self.press = Press::Pass;
        Outcome::Pass
    }

    /// A release at (x, y). A release that ends a press the popup took is the popup's: on an option it chooses that option,
    /// when it is not the selected one, and closes; elsewhere the popup stays open. A press the page had goes on.
    pub fn press_up(&mut self, left: bool, x: f32, y: f32) -> Outcome {
        self.pointer = (x, y);
        self.after_key = false;
        match std::mem::take(&mut self.press) {
            Press::Popup => {
                if !left {
                    return Outcome::Taken;
                }
                let index = self.open.as_ref().and_then(|open| option_at(&open.slot, &open.state, x, y));
                match index {
                    Some(index) => self.finish(Some(index)),
                    None => Outcome::Taken,
                }
            }
            Press::None | Press::Pass => Outcome::Pass,
        }
    }

    /// A wheel turn at (x, y), `dy` as the window gives it (negative is toward the later rows). Over an open popup it scrolls
    /// the list, and is taken. Anywhere else it closes an open popup, and goes on.
    pub fn wheel(&mut self, x: f32, y: f32, dy: f32) -> Outcome {
        self.pointer = (x, y);
        self.after_key = false;
        let on_popup = match &self.open {
            Some(open) => in_box(&open.slot, x, y),
            None => return Outcome::Pass,
        };
        if !on_popup {
            self.close();
            return Outcome::Pass;
        }
        if let Some(open) = &mut self.open {
            // A wheel notch moves about as many rows as it moves pixels, as the page's own scroll does. Negative `dy` is toward
            // the later rows, as it is for the page's scroll offset.
            let row_h = layout(&open.slot).row_h;
            let rows = (dy.abs() / row_h).round().max(1.0) as isize;
            open.state.scroll_by(&open.slot, if dy > 0.0 { -rows } else { rows });
        }
        self.changed = true;
        Outcome::Taken
    }

    /// A key down, by its virtual key code. With no popup open the key goes on. An open popup takes it: Tab closes it and goes
    /// on; Enter chooses the highlighted option; Escape closes; the arrows, Home, End and the page keys move the highlight;
    /// any other key is taken, so the page does not see it.
    pub fn key_down(&mut self, key: u32) -> Outcome {
        self.after_key = false;
        if self.open.is_none() {
            return Outcome::Pass;
        }
        match key {
            0x09 => {
                self.close();
                Outcome::Pass
            }
            0x0D => {
                self.after_key = true;
                self.swallowed_keys.insert(key);
                let highlighted = self.open.as_ref().map(|open| open.state.highlighted);
                self.finish(highlighted)
            }
            0x1B => {
                self.after_key = true;
                self.swallowed_keys.insert(key);
                self.close();
                Outcome::Taken
            }
            _ => {
                self.swallowed_keys.insert(key);
                self.move_highlight(key);
                Outcome::Taken
            }
        }
    }

    /// A key release, by its virtual key code: taken when the popup took the key's press.
    pub fn key_up(&mut self, key: u32) -> Outcome {
        self.after_key = false;
        if self.swallowed_keys.remove(&key) {
            Outcome::Taken
        } else {
            Outcome::Pass
        }
    }

    /// A character typed: taken while a popup is open, and when it is the control character that Enter or Escape types.
    pub fn char(&mut self, ch: char) -> Outcome {
        let after_key = std::mem::take(&mut self.after_key);
        if self.open.is_some() || (after_key && ch.is_control()) {
            Outcome::Taken
        } else {
            Outcome::Pass
        }
    }

    /// Closes the popup, choosing option `index` if it is an option other than the selected one.
    fn finish(&mut self, index: Option<usize>) -> Outcome {
        let Some(open) = self.open.take() else { return Outcome::Taken };
        self.changed = true;
        match index.filter(|&i| i != open.slot.selected && i < open.slot.options.len()) {
            Some(index) => Outcome::Chose(Choice {
                select: open.slot.id,
                index,
                value: open.slot.options[index].0.clone(),
                at: self.pointer,
            }),
            None => Outcome::Taken,
        }
    }

    /// Moves the highlight for an arrow, Home, End or page key, and scrolls it into view. Other keys do nothing.
    fn move_highlight(&mut self, key: u32) {
        let Some(open) = &mut self.open else { return };
        let (current, page) = (open.state.highlighted, rows_shown(&open.slot));
        let last = open.slot.options.len().saturating_sub(1);
        let target = match key {
            0x26 => current.saturating_sub(1),
            0x28 => current + 1,
            0x24 => 0,
            0x23 => last,
            0x21 => current.saturating_sub(page),
            0x22 => current + page,
            _ => return,
        };
        open.state.highlight(&open.slot, target.min(last));
        self.changed = true;
    }
}

/// The highlight of a row: the same blue in every select, and white text on it.
const HIGHLIGHT: Color = Color { r: 0.12, g: 0.44, b: 0.86, a: 1.0 };
/// What a popup paints when its select has no background or border of its own.
const FALLBACK_BACKGROUND: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const FALLBACK_BORDER: Color = Color { r: 0.6, g: 0.6, b: 0.6, a: 1.0 };

fn box_style(look: &Look) -> Style {
    let background = if look.background.a > 0.0 { look.background } else { FALLBACK_BACKGROUND };
    let border = if look.border.a > 0.0 { look.border } else { FALLBACK_BORDER };
    Style { background_color: background, border_color: border, border_width: BORDER, ..Style::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look() -> Look {
        Look {
            background: Color::WHITE,
            border: Color::BLACK,
            color: Color::BLACK,
            font_size: 14.0,
            font_weight: 400,
            line_height: 1.2,
            letter_spacing: 0.0,
        }
    }

    fn slot(count: usize, selected: usize, rect: ComputedRect, viewport: (f32, f32)) -> SelectSlot {
        SelectSlot {
            id: 7,
            rect,
            options: (0..count).map(|i| (format!("v{i}"), format!("Option {i}"))).collect(),
            selected,
            viewport,
            look: look(),
        }
    }

    fn at(x: f32, y: f32) -> ComputedRect {
        ComputedRect { x, y, width: 120.0, height: 30.0 }
    }

    #[test]
    fn the_box_opens_below_the_select_when_it_fits() {
        let s = slot(3, 0, at(10.0, 10.0), (800.0, 600.0));
        let lay = layout(&s);
        assert_eq!(lay.box_rect.y, 40.0, "the box starts at the select's bottom edge");
        assert_eq!(lay.box_rect.x, 10.0);
        assert_eq!(lay.box_rect.width, 120.0);
        assert_eq!(lay.rows, 3);
    }

    #[test]
    fn the_box_flips_above_near_the_bottom_edge() {
        // Three rows do not fit under a select at the bottom of a 200 pixel window, but they fit above it.
        let s = slot(3, 0, at(10.0, 170.0), (800.0, 200.0));
        let lay = layout(&s);
        assert!(lay.box_rect.y + lay.box_rect.height <= 170.0, "the box ends above the select");
        assert!(lay.box_rect.y >= 0.0);
    }

    #[test]
    fn the_box_is_clamped_inside_the_window_when_it_fits_on_neither_side() {
        // A window too short for the box on either side keeps it on the bottom edge, not off it.
        let s = slot(8, 0, at(10.0, 20.0), (800.0, 60.0));
        let lay = layout(&s);
        assert!(lay.box_rect.y >= 0.0);
        assert!(lay.box_rect.y + lay.box_rect.height <= 60.0 + 1e-3 || lay.box_rect.y == 0.0);
    }

    #[test]
    fn the_box_is_kept_inside_the_right_edge() {
        let s = slot(2, 0, at(760.0, 10.0), (800.0, 600.0));
        assert_eq!(layout(&s).box_rect.x, 680.0, "the box moves left so it ends at the window's edge");
    }

    #[test]
    fn a_long_list_shows_eight_rows_and_scrolls() {
        let s = slot(20, 0, at(0.0, 0.0), (800.0, 600.0));
        assert_eq!(rows_shown(&s), MAX_ROWS);
        let mut state = PopupState::opened(&s);
        assert_eq!(state, PopupState { highlighted: 0, scroll: 0 });
        state.scroll_by(&s, 100);
        assert_eq!(state.scroll, 20 - MAX_ROWS, "scrolling stops at the last full page");
        state.scroll_by(&s, -100);
        assert_eq!(state.scroll, 0);
    }

    #[test]
    fn highlighting_an_option_scrolls_it_into_view() {
        let s = slot(20, 0, at(0.0, 0.0), (800.0, 600.0));
        let mut state = PopupState::opened(&s);
        state.highlight(&s, 12);
        assert_eq!(state.highlighted, 12);
        assert_eq!(state.scroll, 12 + 1 - MAX_ROWS, "the highlight is the last row shown");
        state.highlight(&s, 3);
        assert_eq!(state.scroll, 3, "moving above the view brings the highlight to the top");
        state.highlight(&s, 999);
        assert_eq!(state.highlighted, 19, "the highlight is clamped to the last option");
    }

    #[test]
    fn the_popup_opens_on_the_selected_option() {
        let s = slot(20, 15, at(0.0, 0.0), (800.0, 600.0));
        let state = PopupState::opened(&s);
        assert_eq!(state.highlighted, 15);
        assert!(state.scroll <= 15 && 15 < state.scroll + MAX_ROWS);
    }

    #[test]
    fn a_point_on_a_row_is_that_option_and_a_point_outside_is_none() {
        let s = slot(3, 0, at(10.0, 10.0), (800.0, 600.0));
        let state = PopupState::default();
        let lay = layout(&s);
        let row = lay.row_h;
        let top = lay.box_rect.y + BORDER;
        assert_eq!(option_at(&s, &state, 20.0, top + 0.5), Some(0));
        assert_eq!(option_at(&s, &state, 20.0, top + row + 0.5), Some(1));
        assert_eq!(option_at(&s, &state, 20.0, top + 2.0 * row + 0.5), Some(2));
        assert_eq!(option_at(&s, &state, 20.0, top + 3.0 * row + 0.5), None, "past the last row");
        assert_eq!(option_at(&s, &state, 500.0, top + 0.5), None, "beside the box");
        assert_eq!(option_at(&s, &state, 20.0, 5.0), None, "above the box, on the select");
    }

    #[test]
    fn hit_testing_follows_the_scroll() {
        let s = slot(20, 0, at(10.0, 10.0), (800.0, 600.0));
        let state = PopupState { highlighted: 0, scroll: 5 };
        let lay = layout(&s);
        assert_eq!(option_at(&s, &state, 20.0, lay.box_rect.y + BORDER + 0.5), Some(5));
    }

    #[test]
    fn the_commands_are_a_box_then_each_shown_row_with_its_label() {
        let s = slot(3, 1, at(10.0, 10.0), (800.0, 600.0));
        let state = PopupState::opened(&s);
        let list = commands(&s, &state);
        // Box, then for each of three rows: a highlight for the one highlighted, clip, text, unclip.
        let quads = list.iter().filter(|c| matches!(c, DisplayCommand::Quad { .. })).count();
        let texts: Vec<&str> = list
            .iter()
            .filter_map(|c| match c {
                DisplayCommand::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(quads, 2, "the box and the highlighted row");
        assert_eq!(texts, ["Option 0", "Option 1", "Option 2"]);
    }

    #[test]
    fn the_same_slot_and_state_give_the_same_commands() {
        let s = slot(12, 4, at(10.0, 100.0), (800.0, 300.0));
        let mut state = PopupState::opened(&s);
        state.highlight(&s, 9);
        let a = format!("{:?}", commands(&s, &state));
        let b = format!("{:?}", commands(&s.clone(), &state));
        assert_eq!(a, b);
    }

    #[test]
    fn a_slot_is_the_same_only_when_nothing_about_it_changed() {
        let a = slot(3, 0, at(10.0, 10.0), (800.0, 600.0));
        assert!(a.same(&a.clone()));
        let mut moved = a.clone();
        moved.rect.x += 1.0;
        assert!(!a.same(&moved));
        let mut relabelled = a.clone();
        relabelled.options[1].1 = "Other".into();
        assert!(!a.same(&relabelled));
    }

    /// A popup over one select of `count` options at (10, 10), with its selected option `selected`.
    fn one(count: usize, selected: usize) -> Vec<SelectSlot> {
        vec![slot(count, selected, at(10.0, 10.0), (800.0, 600.0))]
    }

    /// The point on row `row` of the open popup, in the middle of the row.
    fn row_point(selects: &[SelectSlot], row: usize) -> (f32, f32) {
        let lay = layout(&selects[0]);
        (20.0, lay.box_rect.y + BORDER + lay.row_h * (row as f32 + 0.5))
    }

    #[test]
    fn a_press_on_a_select_opens_it_and_a_release_on_another_option_chooses_it() {
        let selects = one(3, 0);
        let mut popup = SelectPopup::default();
        assert_eq!(popup.press_down(true, 20.0, 20.0, &selects), Outcome::Taken);
        assert!(popup.is_open() && popup.take_changed());

        let at = row_point(&selects, 2);
        popup.pointer_move(at.0, at.1);
        assert_eq!(
            popup.press_up(true, at.0, at.1),
            Outcome::Chose(Choice { select: 7, index: 2, value: "v2".into(), at }),
        );
        assert!(!popup.is_open());
    }

    #[test]
    fn a_release_on_the_selected_option_or_on_the_select_chooses_nothing_and_keeps_the_popup() {
        let selects = one(3, 1);
        let mut popup = SelectPopup::default();
        popup.press_down(true, 20.0, 20.0, &selects);
        let at = row_point(&selects, 1);
        assert_eq!(popup.press_up(true, at.0, at.1), Outcome::Taken, "the selected option is no choice");
        assert!(!popup.is_open(), "a release on the selected option still closes the popup");

        popup.press_down(true, 20.0, 20.0, &selects);
        assert_eq!(popup.press_up(true, 20.0, 20.0), Outcome::Taken, "a release on the select itself");
        assert!(popup.is_open(), "the popup stays open");
    }

    #[test]
    fn a_press_outside_closes_and_its_release_is_taken_too() {
        let selects = one(3, 0);
        let mut popup = SelectPopup::default();
        popup.press_down(true, 20.0, 20.0, &selects);
        assert_eq!(popup.press_down(true, 500.0, 500.0, &selects), Outcome::Taken);
        assert!(!popup.is_open());
        assert_eq!(popup.press_up(true, 500.0, 500.0), Outcome::Taken);
        assert_eq!(popup.press_up(true, 500.0, 500.0), Outcome::Pass, "a later release goes on");
    }

    #[test]
    fn a_press_that_is_not_on_a_select_or_not_left_goes_on() {
        let selects = one(3, 0);
        let mut popup = SelectPopup::default();
        assert_eq!(popup.press_down(true, 500.0, 500.0, &selects), Outcome::Pass);
        assert_eq!(popup.press_up(true, 500.0, 500.0), Outcome::Pass);
        assert_eq!(popup.press_down(false, 20.0, 20.0, &selects), Outcome::Pass, "a right press on a select is the page's");
        assert!(!popup.is_open());
    }

    #[test]
    fn escape_closes_and_takes_its_release_and_the_character_it_types() {
        let selects = one(3, 0);
        let mut popup = SelectPopup::default();
        popup.press_down(true, 20.0, 20.0, &selects);
        assert_eq!(popup.key_down(0x1B), Outcome::Taken);
        assert!(!popup.is_open());
        assert_eq!(popup.char('\u{1b}'), Outcome::Taken, "the control character Escape types");
        assert_eq!(popup.key_up(0x1B), Outcome::Taken);
        assert_eq!(popup.char('a'), Outcome::Pass, "a letter after Escape is the page's");
    }

    #[test]
    fn enter_chooses_the_highlighted_option_and_tab_closes_and_goes_on() {
        let selects = one(3, 1);
        let mut popup = SelectPopup::default();
        popup.press_down(true, 20.0, 20.0, &selects);
        assert_eq!(popup.key_down(0x28), Outcome::Taken, "Down moves the highlight");
        assert_eq!(popup.key_up(0x28), Outcome::Taken);
        assert_eq!(
            popup.key_down(0x0D),
            Outcome::Chose(Choice { select: 7, index: 2, value: "v2".into(), at: (20.0, 20.0) }),
        );
        assert_eq!(popup.char('\r'), Outcome::Taken);
        assert_eq!(popup.key_up(0x0D), Outcome::Taken);

        popup.press_down(true, 20.0, 20.0, &selects);
        assert_eq!(popup.key_down(0x09), Outcome::Pass, "Tab moves on from the select");
        assert_eq!(popup.key_up(0x09), Outcome::Pass);
        assert!(!popup.is_open());
    }

    #[test]
    fn with_no_popup_a_key_or_a_character_goes_on() {
        let mut popup = SelectPopup::default();
        assert_eq!(popup.key_down(0x41), Outcome::Pass);
        assert_eq!(popup.key_up(0x41), Outcome::Pass);
        assert_eq!(popup.char('x'), Outcome::Pass);
    }

    #[test]
    fn the_wheel_scrolls_the_popup_and_outside_it_closes_the_popup_and_goes_on() {
        let selects = one(20, 0);
        let mut popup = SelectPopup::default();
        popup.press_down(true, 20.0, 20.0, &selects);
        let at = row_point(&selects, 0);
        assert_eq!(popup.wheel(at.0, at.1, 120.0), Outcome::Taken);
        assert_eq!(popup.opened().map(|open| open.state.scroll), Some(0), "a notch toward the first row cannot pass it");
        assert_eq!(popup.wheel(at.0, at.1, -120.0), Outcome::Taken);
        assert!(popup.opened().is_some_and(|open| open.state.scroll > 0), "a notch up the list scrolls the rows");

        assert_eq!(popup.wheel(500.0, 500.0, -120.0), Outcome::Pass, "outside the popup the page scrolls");
        assert!(!popup.is_open());
    }

    #[test]
    fn a_popup_whose_select_changed_closes_and_one_whose_select_stayed_stays_open() {
        let selects = one(3, 0);
        let mut popup = SelectPopup::default();
        popup.press_down(true, 20.0, 20.0, &selects);
        popup.retain(&selects);
        assert!(popup.is_open(), "the frame left the select as it was");
        let mut changed = selects.clone();
        changed[0].selected = 2;
        popup.retain(&changed);
        assert!(!popup.is_open(), "the frame changed the select, so the popup closes");
    }
}
