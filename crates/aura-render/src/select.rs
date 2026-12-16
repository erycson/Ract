//! The popup of an open `<select>`: its options listed under the box, the highlighted one filled, and the list scrolled to
//! show it. The server's paint and a client that opens a select both build the popup with these functions, so for the same
//! options and the same state they produce the same display list. The options come with the frame; only the state (the
//! highlight and the scroll) changes on the client.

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
}
