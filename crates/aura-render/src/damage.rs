//! Which device pixels a frame repaints. The display list is diffed against the one last drawn to the back buffer. The
//! commands that differ, and the pixels they can paint, bound what changes. Repainting only that region, from the clear
//! colour and with the commands that reach it in their order, gives the pixels a full repaint gives.
//!
//! A backend supplies where each command can paint through `Painter`. This module holds the rules, so every backend and
//! the tests share them.

use aura_layout::ComputedRect;

use crate::DisplayCommand;

/// A rectangle of device pixels: `x0..x1` by `y0..y1`, half-open. Empty when either side has no length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Rect {
    pub const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub fn is_empty(self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    pub fn area(self) -> i64 {
        if self.is_empty() {
            0
        } else {
            i64::from(self.x1 - self.x0) * i64::from(self.y1 - self.y0)
        }
    }

    pub fn intersect(self, other: Rect) -> Rect {
        Rect::new(self.x0.max(other.x0), self.y0.max(other.y0), self.x1.min(other.x1), self.y1.min(other.y1))
    }

    /// The smallest rectangle holding both. An empty side adds nothing.
    pub fn union(self, other: Rect) -> Rect {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Rect::new(self.x0.min(other.x0), self.y0.min(other.y0), self.x1.max(other.x1), self.y1.max(other.y1))
    }

    pub fn overlaps(self, other: Rect) -> bool {
        !self.intersect(other).is_empty()
    }

    /// Whether `other` lies within `self`. An empty `other` always does.
    pub fn contains(self, other: Rect) -> bool {
        other.is_empty() || (self.x0 <= other.x0 && self.y0 <= other.y0 && self.x1 >= other.x1 && self.y1 >= other.y1)
    }

    pub fn grow(self, by: i32) -> Rect {
        Rect::new(self.x0 - by, self.y0 - by, self.x1 + by, self.y1 + by)
    }
}

/// Where a backend's commands can paint. The planner asks it for each command under the clip it is drawn with.
pub trait Painter {
    /// The device pixels `cmd` may paint when it is drawn under `clip`, cut to `clip`. None when they cannot be bounded,
    /// which makes the frame repaint everything.
    fn paint_reach(&mut self, cmd: &DisplayCommand, clip: Rect) -> Option<Rect>;

    /// The device pixels a backdrop blur reads when it is drawn under `clip`. None when they cannot be bounded.
    fn blur_reads(&mut self, cmd: &DisplayCommand, clip: Rect) -> Option<Rect>;
}

/// What a frame repaints, against the frame last drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// No pixel of the window changes.
    Unchanged,
    /// Only the pixels in this rectangle change. Repaint it.
    Region(Rect),
    /// Repaint the whole target.
    Full,
}

/// The device pixels a clip command covers under `outer`, as the renderer clips to them: the rectangle grown to whole
/// pixels and cut to `outer`.
pub fn device_clip(rect: &ComputedRect, scale: f32, outer: Rect) -> Rect {
    Rect::new(
        ((rect.x * scale).floor() as i32).max(outer.x0),
        ((rect.y * scale).floor() as i32).max(outer.y0),
        (((rect.x + rect.width) * scale).ceil() as i32).min(outer.x1),
        (((rect.y + rect.height) * scale).ceil() as i32).min(outer.y1),
    )
}

/// Plans the repaint of `cur` over `prev`, the list last drawn, in a `window` of device pixels at `scale`.
///
/// The commands before the first difference and after the last are the same in both lists, under the same clips, so
/// they paint the same. The middle differs. It must leave the clip stack as it found it, or the commands after it would
/// be clipped differently. The pixels of the middle, in both lists, form the region. A backdrop blur that reads from the
/// region must read only from it, since its output depends on what it reads.
pub fn plan(prev: &[DisplayCommand], cur: &[DisplayCommand], window: Rect, scale: f32, painter: &mut impl Painter) -> Plan {
    let head = prev.iter().zip(cur).take_while(|(a, b)| same_command(a, b)).count();
    let tail = prev[head..]
        .iter()
        .rev()
        .zip(cur[head..].iter().rev())
        .take_while(|(a, b)| same_command(a, b))
        .count();
    let (prev_end, cur_end) = (prev.len() - tail, cur.len() - tail);
    if prev_end == head && cur_end == head {
        return Plan::Unchanged;
    }
    if !balanced(&prev[head..prev_end]) || !balanced(&cur[head..cur_end]) {
        return Plan::Full;
    }

    let mut region = Rect::default();
    for (list, range) in [(prev, head..prev_end), (cur, head..cur_end)] {
        let painted = clip_at_each(list, scale, window, |i, clip| {
            if !range.contains(&i) {
                return true;
            }
            match painter.paint_reach(&list[i], clip) {
                Some(reach) => {
                    region = region.union(reach);
                    true
                }
                None => false,
            }
        });
        if !painted {
            return Plan::Full;
        }
    }
    if region.is_empty() {
        return Plan::Unchanged;
    }

    for list in [prev, cur] {
        let mut blocked = false;
        clip_at_each(list, scale, window, |i, clip| {
            if let DisplayCommand::Quad { style, .. } = &list[i] {
                if style.backdrop_blur > 0.0 {
                    match painter.blur_reads(&list[i], clip) {
                        Some(reads) if reads.overlaps(region) && !region.contains(reads) => blocked = true,
                        Some(_) => {}
                        None => blocked = true,
                    }
                    return !blocked;
                }
            }
            true
        });
        if blocked {
            return Plan::Full;
        }
    }
    Plan::Region(region)
}

/// Calls `visit(index, clip)` for each command of `list`, with the clip it is drawn under, kept as the renderer keeps it:
/// each clip is cut from the one before it, and the window is the first. Stops and returns false when `visit` does.
fn clip_at_each(list: &[DisplayCommand], scale: f32, window: Rect, mut visit: impl FnMut(usize, Rect) -> bool) -> bool {
    let mut stack: Vec<Rect> = Vec::new();
    for (i, cmd) in list.iter().enumerate() {
        let clip = stack.last().copied().unwrap_or(window);
        if !visit(i, clip) {
            return false;
        }
        match cmd {
            DisplayCommand::PushClip(rect) | DisplayCommand::PushRoundedClip(rect, _) => {
                stack.push(device_clip(rect, scale, clip));
            }
            DisplayCommand::PopClip => {
                stack.pop();
            }
            _ => {}
        }
    }
    true
}

/// Whether `list` never pops a clip it did not push, and ends with every clip it pushed popped.
fn balanced(list: &[DisplayCommand]) -> bool {
    let mut depth = 0usize;
    for cmd in list {
        match cmd {
            DisplayCommand::PushClip(_) | DisplayCommand::PushRoundedClip(..) => depth += 1,
            DisplayCommand::PopClip => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    depth == 0
}

/// Whether two commands paint the same thing. A float that is NaN never matches, so the frame repaints it: that is safe.
/// Images match by allocation or by pixels.
pub fn same_command(a: &DisplayCommand, b: &DisplayCommand) -> bool {
    fn same_rect(a: &ComputedRect, b: &ComputedRect) -> bool {
        a.x == b.x && a.y == b.y && a.width == b.width && a.height == b.height
    }
    match (a, b) {
        (DisplayCommand::Quad { rect: ra, style: sa }, DisplayCommand::Quad { rect: rb, style: sb }) => {
            same_rect(ra, rb) && sa == sb
        }
        (
            DisplayCommand::Text {
                rect: ra,
                text: ta,
                font_size: fa,
                font_weight: wa,
                rotation: ro_a,
                italic: ia,
                underline: ua,
                strikeout: sa,
                line_height: la,
                letter_spacing: spa,
                align: aa,
                color: ca,
            },
            DisplayCommand::Text {
                rect: rb,
                text: tb,
                font_size: fb,
                font_weight: wb,
                rotation: ro_b,
                italic: ib,
                underline: ub,
                strikeout: sb,
                line_height: lb,
                letter_spacing: spb,
                align: ab,
                color: cb,
            },
        ) => {
            same_rect(ra, rb)
                && ta == tb
                && fa == fb
                && wa == wb
                && ro_a == ro_b
                && ia == ib
                && ua == ub
                && sa == sb
                && la == lb
                && spa == spb
                && aa == ab
                && ca == cb
        }
        (
            DisplayCommand::Image {
                rect: ra,
                key: ka,
                rgba: pa,
                width: wa,
                height: ha,
                border_radius: ra_r,
                opacity: oa,
                ..
            },
            DisplayCommand::Image {
                rect: rb,
                key: kb,
                rgba: pb,
                width: wb,
                height: hb,
                border_radius: rb_r,
                opacity: ob,
                ..
            },
        ) => {
            same_rect(ra, rb)
                && ka == kb
                && wa == wb
                && ha == hb
                && ra_r == rb_r
                && oa == ob
                && (std::sync::Arc::ptr_eq(pa, pb) || pa == pb)
        }
        (DisplayCommand::PushClip(ra), DisplayCommand::PushClip(rb)) => same_rect(ra, rb),
        (DisplayCommand::PushRoundedClip(ra, qa), DisplayCommand::PushRoundedClip(rb, qb)) => {
            same_rect(ra, rb) && qa == qb
        }
        (DisplayCommand::PopClip, DisplayCommand::PopClip) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use aura_layout::{Color, ComputedRect, Style};

    use super::{plan, Painter, Plan, Rect};
    use crate::DisplayCommand;

    const WINDOW: Rect = Rect::new(0, 0, 100, 100);

    fn at(x: f32, y: f32, w: f32, h: f32) -> ComputedRect {
        ComputedRect { x, y, width: w, height: h }
    }

    fn boxed(x: f32, y: f32, w: f32, h: f32, red: f32) -> DisplayCommand {
        let style = Style { background_color: Color { r: red, g: 0.0, b: 0.0, a: 1.0 }, ..Style::default() };
        DisplayCommand::Quad { rect: at(x, y, w, h), style }
    }

    fn blur(x: f32, y: f32, w: f32, h: f32) -> DisplayCommand {
        let style = Style { backdrop_blur: 4.0, ..Style::default() };
        DisplayCommand::Quad { rect: at(x, y, w, h), style }
    }

    /// Reach at one device pixel per CSS pixel: a quad's box, cut to the clip. Blur reads two pixels beyond its box.
    struct Boxes;

    impl Painter for Boxes {
        fn paint_reach(&mut self, cmd: &DisplayCommand, clip: Rect) -> Option<Rect> {
            Some(match cmd {
                DisplayCommand::Quad { rect, .. } => {
                    Rect::new(rect.x as i32, rect.y as i32, (rect.x + rect.width) as i32, (rect.y + rect.height) as i32)
                        .intersect(clip)
                }
                _ => Rect::default(),
            })
        }

        fn blur_reads(&mut self, cmd: &DisplayCommand, clip: Rect) -> Option<Rect> {
            Some(self.paint_reach(cmd, clip)?.grow(2).intersect(WINDOW))
        }
    }

    fn planned(prev: &[DisplayCommand], cur: &[DisplayCommand]) -> Plan {
        plan(prev, cur, WINDOW, 1.0, &mut Boxes)
    }

    #[test]
    fn rectangles_intersect_union_and_contain() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 20, 8);
        assert_eq!(a.intersect(b), Rect::new(5, 5, 10, 8));
        assert_eq!(a.union(b), Rect::new(0, 0, 20, 10));
        assert_eq!(a.union(Rect::default()), a, "an empty side adds nothing");
        assert!(a.contains(Rect::new(2, 2, 10, 10)));
        assert!(!a.contains(b));
        assert!(a.contains(Rect::default()), "an empty rectangle lies within any");
        assert!(!a.overlaps(Rect::new(10, 0, 12, 10)), "touching edges do not overlap");
        assert_eq!(a.grow(2), Rect::new(-2, -2, 12, 12));
        assert_eq!(b.area(), 15 * 3);
    }

    #[test]
    fn an_identical_list_changes_nothing() {
        let list = [boxed(0.0, 0.0, 10.0, 10.0, 1.0), boxed(20.0, 20.0, 10.0, 10.0, 0.5)];
        assert_eq!(planned(&list, &list), Plan::Unchanged);
    }

    #[test]
    fn a_changed_box_repaints_its_own_bounds() {
        let prev = [boxed(0.0, 0.0, 10.0, 10.0, 1.0), boxed(20.0, 20.0, 10.0, 10.0, 1.0)];
        let cur = [boxed(0.0, 0.0, 10.0, 10.0, 1.0), boxed(20.0, 20.0, 10.0, 10.0, 0.0)];
        assert_eq!(planned(&prev, &cur), Plan::Region(Rect::new(20, 20, 30, 30)));
    }

    #[test]
    fn a_moved_box_repaints_where_it_was_and_where_it_is() {
        let prev = [boxed(0.0, 0.0, 10.0, 10.0, 1.0)];
        let cur = [boxed(50.0, 0.0, 10.0, 10.0, 1.0)];
        assert_eq!(planned(&prev, &cur), Plan::Region(Rect::new(0, 0, 60, 10)));
    }

    #[test]
    fn a_change_clipped_away_repaints_nothing() {
        let clipped = |red: f32| {
            [
                DisplayCommand::PushClip(at(0.0, 0.0, 5.0, 5.0)),
                boxed(20.0, 20.0, 10.0, 10.0, red),
                DisplayCommand::PopClip,
            ]
        };
        assert_eq!(planned(&clipped(1.0), &clipped(0.0)), Plan::Unchanged);
    }

    #[test]
    fn a_clip_change_repaints_what_the_old_and_new_clip_show() {
        let frame = |clip_w: f32, last_red: f32| {
            [
                DisplayCommand::PushClip(at(0.0, 0.0, clip_w, 100.0)),
                boxed(10.0, 10.0, 40.0, 40.0, 1.0),
                DisplayCommand::PopClip,
                boxed(90.0, 90.0, 4.0, 4.0, last_red),
            ]
        };
        // The old clip shows the 40 px box whole, the new one only 10 px of it, so the region keeps the whole old box. The
        // last box changed too, which keeps the clip scope inside the changed middle.
        assert_eq!(planned(&frame(100.0, 1.0), &frame(20.0, 0.5)), Plan::Region(Rect::new(10, 10, 94, 94)));
    }

    #[test]
    fn a_middle_that_leaves_a_clip_open_repaints_everything() {
        let prev = [boxed(0.0, 0.0, 10.0, 10.0, 1.0)];
        let cur = [DisplayCommand::PushClip(at(0.0, 0.0, 50.0, 50.0)), boxed(0.0, 0.0, 10.0, 10.0, 1.0)];
        assert_eq!(planned(&prev, &cur), Plan::Full);
    }

    #[test]
    fn a_blur_reading_past_the_region_repaints_everything() {
        let prev = [blur(0.0, 0.0, 10.0, 10.0), boxed(8.0, 8.0, 4.0, 4.0, 1.0)];
        let cur = [blur(0.0, 0.0, 10.0, 10.0), boxed(8.0, 8.0, 4.0, 4.0, 0.0)];
        assert_eq!(planned(&prev, &cur), Plan::Full, "the blur reads pixels outside the 8..12 region");
    }

    #[test]
    fn a_blur_far_from_the_change_keeps_the_region_small() {
        let prev = [blur(0.0, 0.0, 10.0, 10.0), boxed(50.0, 50.0, 4.0, 4.0, 1.0)];
        let cur = [blur(0.0, 0.0, 10.0, 10.0), boxed(50.0, 50.0, 4.0, 4.0, 0.0)];
        assert_eq!(planned(&prev, &cur), Plan::Region(Rect::new(50, 50, 54, 54)));
    }
}
