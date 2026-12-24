//! Converts `DisplayCommand`s into batched `QuadInstance`s for `wgpu`.

use aura_layout::{Color, ComputedRect, GradientKind, Style, LINE_HEIGHT_NORMAL};
use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, Weight};

use crate::wgpu_atlas::{GlyphAtlas, QuadInstance};
use crate::{resize_rgba_lanczos3, DisplayCommand};

pub(crate) struct DrawBatch {
    pub scissor: [u32; 4],
    pub start: u32,
    pub end: u32,
}

fn flush_batch(
    batches: &mut Vec<DrawBatch>,
    batch_start: &mut u32,
    instances_len: usize,
    scissor: [u32; 4],
) {
    let end = instances_len as u32;
    if end > *batch_start {
        batches.push(DrawBatch {
            scissor,
            start: *batch_start,
            end,
        });
        *batch_start = end;
    }
}

pub(crate) fn build_draw_batches(
    commands: &[DisplayCommand],
    width: u32,
    height: u32,
    scale_factor: f32,
    queue: &wgpu::Queue,
    atlas: &mut GlyphAtlas,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
) -> (Vec<QuadInstance>, Vec<DrawBatch>) {
    let mut instances: Vec<QuadInstance> = Vec::with_capacity(commands.len() * 2);
    let full_scissor = [0u32, 0, width.max(1), height.max(1)];
    let mut clip_stack: Vec<[u32; 4]> = vec![full_scissor];
    let mut rounded_stack: Vec<Option<(ComputedRect, f32)>> = Vec::new();
    let mut batches: Vec<DrawBatch> = Vec::new();
    let mut batch_start = 0u32;

    for cmd in commands {
        match cmd {
            DisplayCommand::PushClip(rect) | DisplayCommand::PushRoundedClip(rect, _) => {
                let cur = *clip_stack.last().unwrap_or(&full_scissor);
                flush_batch(&mut batches, &mut batch_start, instances.len(), cur);
                let max_w = width.max(1);
                let max_h = height.max(1);
                let sx = ((rect.x * scale_factor).max(0.0) as u32).min(max_w - 1);
                let sy = ((rect.y * scale_factor).max(0.0) as u32).min(max_h - 1);
                let ex = (((rect.x + rect.width) * scale_factor).max(0.0) as u32).min(max_w);
                let ey = (((rect.y + rect.height) * scale_factor).max(0.0) as u32).min(max_h);
                let x0 = sx.max(cur[0]).min(max_w - 1);
                let y0 = sy.max(cur[1]).min(max_h - 1);
                let x1 = ex.min(cur[0] + cur[2]).max(x0 + 1).min(max_w);
                let y1 = ey.min(cur[1] + cur[3]).max(y0 + 1).min(max_h);
                clip_stack.push([x0, y0, x1 - x0, y1 - y0]);
                if let DisplayCommand::PushRoundedClip(r, rad) = cmd {
                    rounded_stack.push(Some((*r, *rad)));
                } else {
                    rounded_stack.push(rounded_stack.last().copied().flatten());
                }
            }
            DisplayCommand::PopClip => {
                let cur = *clip_stack.last().unwrap_or(&full_scissor);
                flush_batch(&mut batches, &mut batch_start, instances.len(), cur);
                if clip_stack.len() > 1 {
                    clip_stack.pop();
                }
                rounded_stack.pop();
            }
            // A hover, select or pointer marker is for the remote client's mirror; nothing is drawn for it here.
            DisplayCommand::Hover(_) | DisplayCommand::Select(_) | DisplayCommand::Pointer(_) | DisplayCommand::Scroll(_) => {}
            DisplayCommand::Image {
                rect,
                key,
                rgba,
                width: img_w,
                height: img_h,
                border_radius,
                opacity,
                ..
            } => {
                let dw = ((rect.width * scale_factor).round() as u32).max(1);
                let dh = ((rect.height * scale_factor).round() as u32).max(1);
                let (upload_w, upload_h, upload_rgba, cache_key) =
                    if (*img_w != dw || *img_h != dh) && *img_w > 0 && *img_h > 0 {
                        let ck = key
                            ^ ((dw as u64) << 32)
                            ^ ((dh as u64) << 16)
                            ^ 0x9E37_79B9_7F4A_7C15;
                        let ds = resize_rgba_lanczos3(rgba.as_slice(), *img_w, *img_h, dw, dh);
                        (dw, dh, std::borrow::Cow::Owned(ds), ck)
                    } else {
                        (*img_w, *img_h, std::borrow::Cow::Borrowed(rgba.as_slice()), *key)
                    };
                if let Some(uv) =
                    atlas.get_or_insert_image(queue, cache_key, upload_w, upload_h, upload_rgba.as_ref())
                {
                    let snap_x = (rect.x * scale_factor).round() / scale_factor;
                    let snap_y = (rect.y * scale_factor).round() / scale_factor;
                    instances.push(QuadInstance {
                        rect: [snap_x, snap_y, dw as f32 / scale_factor, dh as f32 / scale_factor],
                        bg_color: [1.0, 1.0, 1.0, *opacity],
                        border_color: [0.0; 4],
                        params: [*border_radius, 0.0, 0.0, 3.0],
                        uv_rect: uv,
                    });
                }
            }
            DisplayCommand::Quad { rect, style } => {
                push_quad(
                    &mut instances,
                    *rect,
                    style,
                    rounded_stack.last().copied().flatten(),
                );
            }
            DisplayCommand::Text {
                rect,
                text,
                font_size,
                font_weight,
                rotation,
                italic,
                underline,
                strikeout,
                line_height,
                letter_spacing: _,
                align,
                color,
            } => {
                push_text(
                    &mut instances,
                    *rect,
                    text,
                    *font_size,
                    *font_weight,
                    *rotation,
                    *italic,
                    *underline,
                    *strikeout,
                    *line_height,
                    *align,
                    *color,
                    scale_factor,
                    queue,
                    atlas,
                    font_system,
                    swash_cache,
                );
            }
        }
    }

    let cur = *clip_stack.last().unwrap_or(&full_scissor);
    flush_batch(&mut batches, &mut batch_start, instances.len(), cur);
    (instances, batches)
}

fn push_quad(
    instances: &mut Vec<QuadInstance>,
    rect: ComputedRect,
    style: &Style,
    rounded_clip: Option<(ComputedRect, f32)>,
) {
    for shadow in style.shadows_in_paint_order() {
        let (bc, uvr) = match rounded_clip {
            Some((cr, rrad)) => {
                let hw = cr.width * 0.5;
                let hh = cr.height * 0.5;
                ([rrad, 0.0, 0.0, 0.0], [cr.x + hw, cr.y + hh, hw, hh])
            }
            None => ([0.0; 4], [0.0; 4]),
        };
        instances.push(QuadInstance {
            rect: [
                rect.x + shadow.offset_x - shadow.spread_radius,
                rect.y + shadow.offset_y - shadow.spread_radius,
                (rect.width + 2.0 * shadow.spread_radius).max(0.0),
                (rect.height + 2.0 * shadow.spread_radius).max(0.0),
            ],
            bg_color: [shadow.color.r, shadow.color.g, shadow.color.b, shadow.color.a * style.opacity],
            border_color: [bc[0], shadow.offset_x, shadow.offset_y, shadow.spread_radius],
            params: [(style.border_radius + shadow.spread_radius).max(0.0), style.border_radius, shadow.blur_radius, 2.0],
            uv_rect: uvr,
        });
    }
    let has_grads = !style.gradients.is_empty();
    let has_side_borders = style.border_widths.iter().any(|&w| w > 0.0);
    if style.background_color.a > 0.0 || (!has_grads && style.border_width > 0.0) {
        instances.push(QuadInstance {
            rect: [rect.x, rect.y, rect.width, rect.height],
            bg_color: style.background_color.to_array(),
            border_color: style.border_color.to_array(),
            params: [style.border_radius, if has_grads { 0.0 } else { style.border_width }, 0.0, 0.0],
            uv_rect: [0.0; 4],
        });
    }
    // shortcut: a box with one width all round is drawn in `border_color` alone, upgrade when the quad shader takes a colour per side.
    if has_side_borders && style.border_width == 0.0 {
        let [bt, br, bb, bl] = style.border_widths;
        let side_rects = [
            (bt, [rect.x, rect.y, rect.width, bt]),
            (br, [rect.x + rect.width - br, rect.y, br, rect.height]),
            (bb, [rect.x, rect.y + rect.height - bb, rect.width, bb]),
            (bl, [rect.x, rect.y, bl, rect.height]),
        ];
        for (side, (w, r)) in side_rects.into_iter().enumerate() {
            let color = style.side_color(side);
            if w > 0.0 && color.a > 0.0 {
                instances.push(QuadInstance {
                    rect: r,
                    bg_color: color.to_array(),
                    border_color: [0.0; 4],
                    params: [0.0; 4],
                    uv_rect: [0.0; 4],
                });
            }
        }
    }
    for grad in style.gradients.iter().rev() {
        match grad.kind {
            GradientKind::Radial { center_x, center_y, radius_x, radius_y, stop_end } => {
                let tile_px = style.background_size.map(|(w, _)| w).unwrap_or(0.0);
                let eff_stop = if stop_end < 0.0 && tile_px > 0.0 {
                    // Negative stop_end from parse_gradient encodes -px_radius for hard-stop dots
                    let px_r = -stop_end;
                    -(px_r / (tile_px * 0.5).max(1.0)).clamp(0.005, 1.0)
                } else {
                    stop_end
                };
                instances.push(QuadInstance {
                    rect: [rect.x, rect.y, rect.width, rect.height],
                    bg_color: grad.color_start.to_array(),
                    border_color: grad.color_end.to_array(),
                    params: [style.border_radius, eff_stop, tile_px, 4.0],
                    uv_rect: [center_x, center_y, radius_x, radius_y],
                });
            }
            GradientKind::Linear { angle_deg, stop_start, stop_end } => {
                instances.push(QuadInstance {
                    rect: [rect.x, rect.y, rect.width, rect.height],
                    bg_color: grad.color_start.to_array(),
                    border_color: grad.color_end.to_array(),
                    params: [style.border_radius, angle_deg.to_radians(), 0.0, 5.0],
                    uv_rect: [stop_start, stop_end, 0.0, 0.0],
                });
            }
        }
    }
    if has_grads && style.border_width > 0.0 {
        instances.push(QuadInstance {
            rect: [rect.x, rect.y, rect.width, rect.height],
            bg_color: [0.0; 4],
            border_color: style.border_color.to_array(),
            params: [style.border_radius, style.border_width, 0.0, 0.0],
            uv_rect: [0.0; 4],
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn push_text(
    instances: &mut Vec<QuadInstance>,
    rect: ComputedRect,
    text: &str,
    font_size: f32,
    font_weight: u16,
    rotation: (f32, f32, f32),
    italic: bool,
    underline: bool,
    strikeout: bool,
    line_height: f32,
    align: aura_layout::Align,
    color: Color,
    scale_factor: f32,
    queue: &wgpu::Queue,
    atlas: &mut GlyphAtlas,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
) {
    let (angle, cx, cy) = rotation;
    let (sin, cos) = angle.to_radians().sin_cos();
    let transform = [cx, cy, sin, cos];
    let phys_font = font_size * scale_factor;
    // shortcut: the same as measure_with, `normal` takes 1.3 until this backend gets the face metrics.
    let ratio = if line_height == LINE_HEIGHT_NORMAL { 1.3 } else { line_height };
    let phys_line = phys_font * ratio.max(0.85);
    let italic_available = italic && font_system.db().faces().any(|face| {
        face.style == cosmic_text::Style::Italic && face.stretch == cosmic_text::Stretch::Normal
    });
    let resolved_weight = if (401..=599).contains(&font_weight) {
        let ss = font_system.db().family_name(&Family::SansSerif).to_string();
        let has_exact = font_system.db().faces().any(|f| {
            f.weight.0 == font_weight && f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(&ss))
        });
        if has_exact { font_weight } else { 400 }
    } else {
        font_weight
    };
    let mut buffer = Buffer::new(font_system, Metrics::new(phys_font, phys_line));
    buffer.set_size(font_system, Some(rect.width * scale_factor + 2.0), None);
    buffer.set_text(
        font_system,
        text,
        Attrs::new().family(Family::SansSerif).weight(Weight(resolved_weight))
            .style(if italic_available { cosmic_text::Style::Italic } else { cosmic_text::Style::Normal }),
        Shaping::Advanced,
    );
    buffer.shape_until_scroll(font_system, false);

    for run in buffer.layout_runs() {
        let spare = (rect.width * scale_factor - run.line_w).max(0.0);
        let offset = match align {
            aura_layout::Align::Center => spare * 0.5,
            aura_layout::Align::End => spare,
            _ => 0.0,
        };
        if underline || strikeout {
            if let Some(font) = run.glyphs.first().and_then(|glyph| font_system.get_font(glyph.font_id)) {
                let metrics = font.as_swash().metrics(&[]).scale(phys_font);
                let thickness = metrics.stroke_size.round().max(1.0);
                for position in [underline.then_some(metrics.underline_offset), strikeout.then_some(metrics.strikeout_offset)].into_iter().flatten() {
                    let top = (rect.y * scale_factor + run.line_y - position - thickness * 0.5).round();
                    instances.push(QuadInstance {
                        rect: [rect.x + offset / scale_factor, top / scale_factor, run.line_w / scale_factor, thickness / scale_factor],
                        bg_color: color.to_array(),
                        border_color: transform,
                        params: [0.0, 0.0, 0.0, -1.0],
                        uv_rect: [0.0; 4],
                    });
                }
            }
        }
        for glyph in run.glyphs.iter() {
            let physical = glyph.physical((0., 0.), 1.0);
            if let Some(cached) =
                atlas.get_or_insert(queue, font_system, swash_cache, physical.cache_key)
            {
                let gx = ((rect.x * scale_factor + offset + (physical.x + cached.left) as f32).round())
                    / scale_factor;
                let gy = ((rect.y * scale_factor + run.line_y + physical.y as f32
                    - cached.top as f32)
                    .round())
                    / scale_factor;
                instances.push(QuadInstance {
                    rect: [gx, gy, cached.width as f32 / scale_factor, cached.height as f32 / scale_factor],
                    bg_color: color.to_array(),
                    border_color: transform,
                    params: [0.0, 0.0, 0.0, 1.0],
                    uv_rect: cached.uv_rect,
                });
            }
        }
    }
}
