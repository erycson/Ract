//! The device pixels each command can paint on the GDI back buffer, for the partial repaint in `damage`. Each bound covers
//! what the draw code writes or reads, and where the draw code is not exact it is grown: a bound too small would leave
//! stale pixels on the window.

use aura_layout::{BoxShadow, Color, ComputedRect, Style};

use crate::damage::{Painter, Rect};
use crate::gdi_backend::Renderer;
use crate::gdi_quad::blur_radius;
use crate::DisplayCommand;

/// The device pixels of `rect`, its edges floored and ceiled as `draw_quad` and `draw_backdrop_blur` take them.
fn box_px(rect: &ComputedRect, s: f32) -> Rect {
    let (x, y) = (rect.x * s, rect.y * s);
    Rect::new(x.floor() as i32, y.floor() as i32, (x + rect.width * s).ceil() as i32, (y + rect.height * s).ceil() as i32)
}

/// The device pixels a shadow of `rect` paints, as `draw_shadow` takes them: its box, spread and blur margin.
fn shadow_px(rect: &ComputedRect, shadow: &BoxShadow, s: f32) -> Rect {
    let pad = shadow.blur_radius * 1.2 * s;
    let cx = (rect.x + shadow.offset_x) * s + rect.width * s * 0.5;
    let cy = (rect.y + shadow.offset_y) * s + rect.height * s * 0.5;
    let spread = shadow.spread_radius * s;
    let hw = (rect.width * s * 0.5 + spread).max(0.0);
    let hh = (rect.height * s * 0.5 + spread).max(0.0);
    Rect::new(
        (cx - hw - pad).floor() as i32,
        (cy - hh - pad).floor() as i32,
        (cx + hw + pad).ceil() as i32,
        (cy + hh + pad).ceil() as i32,
    )
}

/// The device pixels a quad paints: its box and its shadows, with a pixel more against rounding at the edges.
fn quad_reach(rect: &ComputedRect, style: &Style, s: f32) -> Rect {
    let mut reach = box_px(rect, s);
    for shadow in style.shadows_in_paint_order() {
        if shadow.color.a > 0.002 {
            reach = reach.union(shadow_px(rect, shadow, s));
        }
    }
    if reach.is_empty() {
        reach
    } else {
        reach.grow(1)
    }
}

/// The device pixels an image paints, as `blit_rgba_scaled` takes them: a box at least one pixel wide and high.
fn image_reach(rect: &ComputedRect, s: f32) -> Rect {
    let (x, y) = (rect.x * s, rect.y * s);
    let (w, h) = ((rect.width * s).max(1.0), (rect.height * s).max(1.0));
    Rect::new(x.floor() as i32, y.floor() as i32, (x + w).ceil() as i32, (y + h).ceil() as i32)
}

impl Renderer {
    /// The device pixels a text can paint, or None when it is rotated: its bounds are then the transformed box, which
    /// this does not model. The glyphs of a line reach past its origin and baseline by less than an em, so each line is
    /// grown by two ems. The text's own rect is kept, as its backdrop is blended within it.
    #[allow(clippy::too_many_arguments)]
    fn text_reach(
        &mut self,
        rect: &ComputedRect,
        text: &str,
        font_size: f32,
        font_weight: u16,
        rotation: (f32, f32, f32),
        line_height: f32,
        letter_spacing: f32,
        color: Color,
        align: aura_layout::Align,
    ) -> Option<Rect> {
        if rotation.0 != 0.0 {
            return None;
        }
        if text.is_empty() || color.a <= 0.01 {
            return Some(Rect::default());
        }
        let s = self.scale_factor;
        let (_, lines) = self.place_text(rect, text, font_size, font_weight, line_height, letter_spacing, align);
        let m = (2.0 * font_size * s).ceil() as i32 + 6;
        let mut reach = Rect::new(
            (rect.x * s).round() as i32,
            (rect.y * s).round() as i32,
            ((rect.x + rect.width + 6.0) * s).round() as i32,
            ((rect.y + rect.height + 6.0) * s).round() as i32,
        );
        for line in &lines {
            reach = reach.union(Rect::new(
                line.origin - m,
                line.baseline - m,
                line.origin + line.width.ceil() as i32 + m,
                line.baseline + m,
            ));
        }
        Some(reach)
    }
}

impl Painter for Renderer {
    fn paint_reach(&mut self, cmd: &DisplayCommand, clip: Rect) -> Option<Rect> {
        let s = self.scale_factor;
        let reach = match cmd {
            DisplayCommand::PushClip(_) | DisplayCommand::PushRoundedClip(..) | DisplayCommand::PopClip | DisplayCommand::Hover(_) | DisplayCommand::Select(_) | DisplayCommand::Pointer(_) | DisplayCommand::Scroll(_) => Rect::default(),
            DisplayCommand::Quad { rect, style } => quad_reach(rect, style, s),
            DisplayCommand::Image { rect, .. } => image_reach(rect, s),
            DisplayCommand::Text { rect, text, font_size, font_weight, rotation, line_height, letter_spacing, color, align, .. } => {
                self.text_reach(rect, text, *font_size, *font_weight, *rotation, *line_height, *letter_spacing, *color, *align)?
            }
        };
        Some(reach.intersect(clip))
    }

    fn blur_reads(&mut self, cmd: &DisplayCommand, clip: Rect) -> Option<Rect> {
        let DisplayCommand::Quad { rect, style } = cmd else {
            return Some(Rect::default());
        };
        if style.backdrop_blur <= 0.0 {
            return Some(Rect::default());
        }
        let s = self.scale_factor;
        let r = blur_radius(style.backdrop_blur * s);
        let edge = box_px(rect, s).intersect(clip);
        if r == 0 || edge.is_empty() {
            return Some(Rect::default());
        }
        // The blur reads its box with `3r + 2` pixels beyond it, within the buffer.
        let buffer = Rect::new(0, 0, self.width as i32, self.height as i32);
        Some(edge.grow(3 * r as i32 + 2).intersect(buffer))
    }
}
