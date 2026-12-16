//! The scroll rules that the engine and a remote client share: how a wheel turn moves a scroll view, and where its scroll
//! bar's thumb sits. The server paints with these, and a client that scrolls a view itself uses the same ones, so the two
//! cannot disagree about where a view is.

use aura_layout::ComputedRect;

/// The arrow area at each end of a scroll bar's track, in CSS px. The thumb runs between the two, as in Chrome's scroll
/// bars, so it stays clear of the arrow buttons.
pub const ARROW: f32 = 13.0;
/// The width of a scroll bar's gutter, in CSS px, which layout reserves inside the right border.
pub const BAR_WIDTH: f32 = 10.0;
/// The space after a scroll view's content, in CSS px, below the padding. A view's content height is its content's bottom
/// plus this.
const TAIL: f32 = 12.0;
/// A wheel turn that moves a view by no more than this is not a scroll.
const MIN_STEP: f32 = 0.01;

/// The height of a scroll view's content, from the bottom of its content (padding included) in its own coordinates.
pub fn content_height(max_bottom: f32) -> f32 {
    max_bottom + TAIL
}

/// The offset a wheel turn of `delta_y` moves a view from, `current`. The view is `height` px tall and its content is
/// `content_height` tall. The new offset is clamped to the content, and None when the view does not move: it is at an end
/// already, or the move is too small to count.
pub fn wheel_offset(current: f32, delta_y: f32, content_height: f32, height: f32) -> Option<f32> {
    let max_scroll = (content_height - height).max(0.0);
    let next = (current - delta_y).clamp(0.0, max_scroll);
    ((next - current).abs() > MIN_STEP).then_some(next)
}

/// Where a view's scroll bar thumb is, when it has one. `rect` is the view's box, `border` its border as [top, right,
/// bottom], `max_bottom` the bottom of its content in its own coordinates (see `content_height`), and `scroll_y` its offset.
/// None when the content fits or the view is too short for a bar.
pub fn thumb(rect: ComputedRect, border: [f32; 3], max_bottom: f32, scroll_y: f32) -> Option<ComputedRect> {
    if !(max_bottom > rect.height && rect.height > 10.0) {
        return None;
    }
    let [top, right_border, bottom] = border;
    // The thumb sits in the gutter that layout reserved inside the right border, between the arrow areas.
    let right = rect.x + rect.width - right_border;
    let track_top = rect.y + top + ARROW;
    let track = rect.height - top - bottom - 2.0 * ARROW;
    let ratio = (rect.height / max_bottom).clamp(0.1, 1.0);
    let bar_h = track * ratio;
    let max_scroll = (max_bottom - rect.height).max(1.0);
    let bar_y = track_top + (scroll_y / max_scroll) * (track - bar_h);
    Some(ComputedRect { x: right - BAR_WIDTH + 2.0, y: bar_y, width: 5.0, height: bar_h })
}

/// A scroll view as the frame marks it, for a client that moves its content itself (`DisplayCommand::Scroll`). The view's
/// own background is drawn before the mark, the content is `first..end` counted from the mark, its `PopClip` is at `end`,
/// and its thumb, if it has one, is the command after that.
#[derive(Debug, Clone)]
pub struct ScrollMark {
    pub id: String,
    /// The view's place among the frame's views in the order paint collects them, which is the order a wheel turn asks them.
    pub order: u32,
    pub rect: ComputedRect,
    /// The view's border as [top, right, bottom], as `thumb` takes it.
    pub border: [f32; 3],
    /// The bottom of the content in the view's own coordinates, as `content_height` takes it.
    pub max_bottom: f32,
    /// The offset the server painted the content at.
    pub offset: f32,
    /// Whether a client may move this view's content itself: nothing in it needs the server (see paint).
    pub local: bool,
    /// The first command of the content, counted from this mark.
    pub first: u32,
    /// The command that ends the content, a `PopClip`, counted from this mark.
    pub end: u32,
    /// Whether the view has a thumb, the command after `end`.
    pub thumb: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(height: f32) -> ComputedRect {
        ComputedRect { x: 0.0, y: 0.0, width: 100.0, height }
    }

    #[test]
    fn a_wheel_turn_moves_the_view_and_is_clamped_to_the_content() {
        // Content 300 tall in a 100 px view: the offset runs from 0 to 200.
        assert_eq!(wheel_offset(0.0, -40.0, 300.0, 100.0), Some(40.0));
        assert_eq!(wheel_offset(180.0, -40.0, 300.0, 100.0), Some(200.0), "clamped at the end");
        assert_eq!(wheel_offset(40.0, 120.0, 300.0, 100.0), Some(0.0), "clamped at the top");
    }

    #[test]
    fn a_view_at_an_end_or_with_no_overflow_does_not_move() {
        assert_eq!(wheel_offset(200.0, -40.0, 300.0, 100.0), None, "already at the end");
        assert_eq!(wheel_offset(0.0, 40.0, 300.0, 100.0), None, "already at the top");
        assert_eq!(wheel_offset(0.0, -40.0, 80.0, 100.0), None, "content shorter than the view");
        assert_eq!(wheel_offset(10.0, -0.005, 300.0, 100.0), None, "a move under the threshold is not a scroll");
    }

    #[test]
    fn the_content_height_keeps_the_tail_below_the_bottom() {
        assert_eq!(content_height(72.0), 84.0);
    }

    #[test]
    fn the_thumb_runs_between_the_arrows_and_moves_with_the_offset() {
        // A 200 px view over 400 px of content: the track is 200 - 2 * 13 = 174 px, the thumb is half of it, and it runs
        // from the top arrow's end to the bottom arrow's start.
        let top = thumb(view(200.0), [0.0; 3], 400.0, 0.0).unwrap();
        assert_eq!((top.x, top.y, top.width, top.height), (92.0, 13.0, 5.0, 87.0));
        let bottom = thumb(view(200.0), [0.0; 3], 400.0, 200.0).unwrap();
        assert_eq!(bottom.y + bottom.height, 13.0 + 174.0, "at the end the thumb touches the bottom arrow's start");
    }

    #[test]
    fn a_view_whose_content_fits_has_no_thumb() {
        assert!(thumb(view(200.0), [0.0; 3], 150.0, 0.0).is_none());
        assert!(thumb(view(10.0), [0.0; 3], 400.0, 0.0).is_none(), "too short for a bar");
    }
}
