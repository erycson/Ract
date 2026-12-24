//! SDF quad, gradient, border, and soft-shadow rasterizer for Win32 GDI DIB.

use aura_layout::{Color, ComputedRect, GradientKind, Style};
use windows::Win32::Foundation::RECT;

use crate::gdi_backend::Renderer;

#[inline]
pub(crate) fn sdf_rounded_box(px: f32, py: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let r = r.min(hw).min(hh).max(0.0);
    let qx = px.abs() - (hw - r);
    let qy = py.abs() - (hh - r);
    let mx = qx.max(0.0);
    let my = qy.max(0.0);
    (mx * mx + my * my).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
pub(crate) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-5)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub(crate) fn mix_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
/// The box-pass radius of a backdrop blur with deviation `sigma` device pixels. A box of width 2r+1 adds (w^2 - 1) / 12
/// to the variance, so three of them give (w^2 - 1) / 4 = sigma^2. Zero means the blur does nothing.
pub(crate) fn blur_radius(sigma: f32) -> usize {
    (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) * 0.5).round().max(0.0) as usize
}

fn mix_color(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: mix_f32(a.r, b.r, t),
        g: mix_f32(a.g, b.g, t),
        b: mix_f32(a.b, b.b, t),
        a: mix_f32(a.a, b.a, t),
    }
}

/// One box blur pass of radius `r` along the rows, or along the columns when `vertical`. Edge pixels repeat outward.
fn box_pass(src: &[[f32; 3]], dst: &mut [[f32; 3]], w: usize, h: usize, r: usize, vertical: bool) {
    let (lines, len, step) = if vertical { (w, h, w) } else { (h, w, 1) };
    let norm = 1.0 / (2 * r + 1) as f32;
    for line in 0..lines {
        let first = if vertical { line } else { line * w };
        let at = |i: usize| first + i * step;
        let clamp = |i: isize| i.clamp(0, len as isize - 1) as usize;
        let mut sum = [0.0f32; 3];
        for k in -(r as isize)..=(r as isize) {
            let p = src[at(clamp(k))];
            for c in 0..3 {
                sum[c] += p[c];
            }
        }
        for i in 0..len {
            dst[at(i)] = sum.map(|v| v * norm);
            let add = src[at(clamp(i as isize + r as isize + 1))];
            let sub = src[at(clamp(i as isize - r as isize))];
            for c in 0..3 {
                sum[c] += add[c] - sub[c];
            }
        }
    }
}

impl Renderer {
    #[inline]
    pub(crate) unsafe fn blend_pixel_clipped(
        &self,
        px: i32,
        py: i32,
        mut c: Color,
        rounded_clip: Option<(f32, f32, f32, f32, f32)>,
    ) {
        if let Some((rcx, rcy, rhw, rhh, rrad)) = rounded_clip {
            let d = sdf_rounded_box((px as f32 + 0.5) - rcx, (py as f32 + 0.5) - rcy, rhw, rhh, rrad);
            let ca = 1.0 - smoothstep(-0.75, 0.75, d);
            if ca <= 0.002 {
                return;
            }
            c.a *= ca;
        }
        self.blend_pixel(px, py, c);
    }

    #[inline]
    pub(crate) unsafe fn blend_pixel(&self, px: i32, py: i32, c: Color) {
        if c.a <= 0.002 {
            return;
        }
        let di = ((py * self.width as i32 + px) * 4) as usize;
        let dst = std::slice::from_raw_parts_mut(self.bits.add(di), 4);
        let a = c.a.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        dst[0] = ((c.b * 255.0) * a + dst[0] as f32 * inv).clamp(0.0, 255.0) as u8;
        dst[1] = ((c.g * 255.0) * a + dst[1] as f32 * inv).clamp(0.0, 255.0) as u8;
        dst[2] = ((c.r * 255.0) * a + dst[2] as f32 * inv).clamp(0.0, 255.0) as u8;
        dst[3] = 255;
    }

    pub(crate) fn draw_shadow(
        &self,
        rect: &ComputedRect,
        style: &Style,
        shadow: &aura_layout::BoxShadow,
        clip: RECT,
        rounded_clip: Option<(f32, f32, f32, f32, f32)>,
    ) {
        if shadow.color.a <= 0.002 {
            return;
        }
        let s = self.scale_factor;
        let pad = shadow.blur_radius * 1.2 * s;
        let sx = (rect.x + shadow.offset_x) * s;
        let sy = (rect.y + shadow.offset_y) * s;
        let sw = rect.width * s;
        let sh = rect.height * s;
        let cx = sx + sw * 0.5;
        let cy = sy + sh * 0.5;
        let spread = shadow.spread_radius * s;
        let hw = (sw * 0.5 + spread).max(0.0);
        let hh = (sh * 0.5 + spread).max(0.0);
        let rad = style.border_radius * s;
        let blur = (shadow.blur_radius * s).max(1.0);

        let x0 = ((cx - hw - pad).floor() as i32).max(clip.left);
        let y0 = ((cy - hh - pad).floor() as i32).max(clip.top);
        let x1 = ((cx + hw + pad).ceil() as i32).min(clip.right);
        let y1 = ((cy + hh + pad).ceil() as i32).min(clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let opaque_card = style.background_color.a * style.opacity >= 0.996;
        let skip_x0 = ((rect.x * s + rad).ceil() as i32).max(x0);
        let skip_y0 = ((rect.y * s + rad).ceil() as i32).max(y0);
        let skip_x1 = (((rect.x + rect.width) * s - rad).floor() as i32).min(x1);
        let skip_y1 = (((rect.y + rect.height) * s - rad).floor() as i32).min(y1);

        unsafe {
            for py in y0..y1 {
                let ly = (py as f32 + 0.5) - cy;
                let row_in_skip = opaque_card && py >= skip_y0 && py < skip_y1 && skip_x0 < skip_x1;
                let mut px = x0;
                while px < x1 {
                    if row_in_skip && px == skip_x0 {
                        px = skip_x1;
                        continue;
                    }
                    let lx = (px as f32 + 0.5) - cx;
                    let dist = sdf_rounded_box(lx, ly, hw, hh, (rad + spread).max(0.0));
                    let original_dist = sdf_rounded_box(
                        lx + shadow.offset_x * s, ly + shadow.offset_y * s,
                        sw * 0.5, sh * 0.5, rad,
                    );
                    let alpha = (1.0 - smoothstep(-blur * 0.5, blur * 0.5, dist))
                        * smoothstep(-0.75, 0.75, original_dist);
                    if alpha > 0.002 {
                        self.blend_pixel_clipped(
                            px,
                            py,
                            Color { a: shadow.color.a * alpha * style.opacity, ..shadow.color },
                            rounded_clip,
                        );
                    }
                    px += 1;
                }
            }
        }
    }

    /// `backdrop-filter: blur()`: blurs the pixels painted so far under the box, inside its rounded rect. Three box passes
    /// approximate a gaussian with the blur as its deviation, in device pixels.
    pub(crate) unsafe fn draw_backdrop_blur(&self, rect: &ComputedRect, style: &Style, clip: RECT) {
        let s = self.scale_factor;
        let sigma = style.backdrop_blur * s;
        let r = blur_radius(sigma);
        if r == 0 {
            return;
        }
        let rx = rect.x * s;
        let ry = rect.y * s;
        let rw = rect.width * s;
        let rh = rect.height * s;
        let x0 = (rx.floor() as i32).max(clip.left);
        let y0 = (ry.floor() as i32).max(clip.top);
        let x1 = ((rx + rw).ceil() as i32).min(clip.right);
        let y1 = ((ry + rh).ceil() as i32).min(clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        // The blur reads three radii beyond the box, so its edge pixels see what lies past it.
        let pad = 3 * r as i32 + 2;
        let bw = self.width as i32;
        let (sx0, sy0) = ((x0 - pad).max(0), (y0 - pad).max(0));
        let (sx1, sy1) = ((x1 + pad).min(bw), (y1 + pad).min(self.height as i32));
        let (sw, sh) = ((sx1 - sx0) as usize, (sy1 - sy0) as usize);
        let at = |x: i32, y: i32| ((y * bw + x) * 4) as usize;
        let buf = std::slice::from_raw_parts_mut(self.bits, (bw * self.height as i32 * 4) as usize);

        let mut a: Vec<[f32; 3]> = Vec::with_capacity(sw * sh);
        for y in sy0..sy1 {
            for x in sx0..sx1 {
                let i = at(x, y);
                a.push([buf[i] as f32, buf[i + 1] as f32, buf[i + 2] as f32]);
            }
        }
        let mut b = vec![[0.0f32; 3]; sw * sh];
        for _ in 0..3 {
            box_pass(&a, &mut b, sw, sh, r, false);
            box_pass(&b, &mut a, sw, sh, r, true);
        }

        // Only the box's own pixels take the blur, feathered at its rounded edge like the box fill.
        let (hw, hh) = (rw * 0.5, rh * 0.5);
        let (cx, cy) = (rx + hw, ry + hh);
        let rad = style.border_radius * s;
        for py in y0..y1 {
            let ly = (py as f32 + 0.5) - cy;
            for px in x0..x1 {
                let lx = (px as f32 + 0.5) - cx;
                let cover = 1.0 - smoothstep(-0.75, 0.75, sdf_rounded_box(lx, ly, hw, hh, rad));
                if cover <= 0.002 {
                    continue;
                }
                let blurred = a[(py - sy0) as usize * sw + (px - sx0) as usize];
                let i = at(px, py);
                for c in 0..3 {
                    buf[i + c] = mix_f32(buf[i + c] as f32, blurred[c], cover).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    pub(crate) fn draw_quad(
        &self,
        rect: &ComputedRect,
        style: &Style,
        clip: RECT,
        rounded_clip: Option<(f32, f32, f32, f32, f32)>,
    ) {
        let has_bg = style.background_color.a > 0.002;
        let has_grads = !style.gradients.is_empty();
        let has_border = style.border_width > 0.0 && (0..4).any(|i| style.side_color(i).a > 0.002);
        let has_side_borders =
            (0..4).any(|i| style.border_widths[i] > 0.0 && style.side_color(i).a > 0.002);
        if !has_bg && !has_grads && !has_border && !has_side_borders {
            return;
        }

        let s = self.scale_factor;
        let rx = rect.x * s;
        let ry = rect.y * s;
        let rw = rect.width * s;
        let rh = rect.height * s;
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let hw = rw * 0.5;
        let hh = rh * 0.5;
        let cx = rx + hw;
        let cy = ry + hh;
        let rad = style.border_radius * s;
        let bw = style.border_width * s;

        let x0 = (rx.floor() as i32).max(clip.left);
        let y0 = (ry.floor() as i32).max(clip.top);
        let x1 = ((rx + rw).ceil() as i32).min(clip.right);
        let y1 = ((ry + rh).ceil() as i32).min(clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        unsafe {
            if has_bg || (has_border && !has_grads) {
                let inset = rad.max(0.0) + if has_border { bw } else { 0.0 } + 1.0;
                let ix0 = ((rx + inset).ceil() as i32).clamp(x0, x1);
                let iy0 = ((ry + inset).ceil() as i32).clamp(y0, y1);
                let ix1 = ((rx + rw - inset).floor() as i32).clamp(ix0, x1);
                let iy1 = ((ry + rh - inset).floor() as i32).clamp(iy0, y1);
                let bg_a = style.background_color.a * style.opacity;
                let bg_u32 = 0xFF00_0000u32
                    | (((style.background_color.r * 255.0).clamp(0.0, 255.0) as u32) << 16)
                    | (((style.background_color.g * 255.0).clamp(0.0, 255.0) as u32) << 8)
                    | ((style.background_color.b * 255.0).clamp(0.0, 255.0) as u32);
                let buf_w = self.width as usize;
                let buf_u32 = std::slice::from_raw_parts_mut(
                    self.bits as *mut u32,
                    buf_w * self.height as usize,
                );

                for py in y0..y1 {
                    let ly = (py as f32 + 0.5) - cy;
                    let row_inner = py >= iy0 && py < iy1 && ix0 < ix1;
                    let mut px = x0;
                    while px < x1 {
                        if row_inner && px == ix0 && rounded_clip.is_none() {
                            if bg_a >= 0.996 {
                                let row_off = py as usize * buf_w;
                                buf_u32[row_off + ix0 as usize..row_off + ix1 as usize].fill(bg_u32);
                            } else if bg_a > 0.002 {
                                let c = Color { a: bg_a, ..style.background_color };
                                for ipx in ix0..ix1 {
                                    self.blend_pixel(ipx, py, c);
                                }
                            }
                            px = ix1;
                            continue;
                        }
                        let lx = (px as f32 + 0.5) - cx;
                        let dist = sdf_rounded_box(lx, ly, hw, hh, rad);
                        let fill_alpha = 1.0 - smoothstep(-0.75, 0.75, dist);
                        if fill_alpha > 0.002 {
                            let mut col = style.background_color;
                            if has_border {
                                let border_t = smoothstep(-0.75, 0.75, dist + bw);
                                // The nearest side paints the pixel, so two colours meet on the corner's diagonal.
                                let edges = [ly + hh, hw - lx, hh - ly, lx + hw];
                                let side = (1..4).fold(0, |near, i| if edges[i] < edges[near] { i } else { near });
                                col = mix_color(col, style.side_color(side), border_t);
                            }
                            col.a *= fill_alpha * style.opacity;
                            self.blend_pixel_clipped(px, py, col, rounded_clip);
                        }
                        px += 1;
                    }
                }
            }

            if has_grads {
                self.draw_gradients(style, rx, ry, rw, rh, cx, cy, hw, hh, rad, bw, has_border, x0, y0, x1, y1, rounded_clip);
            }

            if has_side_borders {
                let [bt, br, bb, bl] = style.border_widths;
                let sides = [
                    (bt > 0.0, rx, ry, rw, bt * s),
                    (br > 0.0, rx + rw - br * s, ry, br * s, rh),
                    (bb > 0.0, rx, ry + rh - bb * s, rw, bb * s),
                    (bl > 0.0, rx, ry, bl * s, rh),
                ];
                for (side, (active, sx, sy, sw, sh)) in sides.into_iter().enumerate() {
                    if !active {
                        continue;
                    }
                    let color = style.side_color(side);
                    let bcol = Color { a: color.a * style.opacity, ..color };
                    let sx0 = (sx.floor() as i32).max(clip.left);
                    let sy0 = (sy.floor() as i32).max(clip.top);
                    let sx1 = ((sx + sw).ceil() as i32).min(clip.right);
                    let sy1 = ((sy + sh).ceil() as i32).min(clip.bottom);
                    // A side can start at a fractional pixel, so an edge pixel takes the share of it that the side covers.
                    for py in sy0..sy1 {
                        let cover_y = ((py + 1) as f32).min(sy + sh) - (py as f32).max(sy);
                        for px in sx0..sx1 {
                            let cover_x = ((px + 1) as f32).min(sx + sw) - (px as f32).max(sx);
                            let a = bcol.a * cover_x.clamp(0.0, 1.0) * cover_y.clamp(0.0, 1.0);
                            self.blend_pixel(px, py, Color { a, ..bcol });
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_gradients(
        &self,
        style: &Style,
        rx: f32,
        ry: f32,
        rw: f32,
        rh: f32,
        cx: f32,
        cy: f32,
        hw: f32,
        hh: f32,
        rad: f32,
        bw: f32,
        has_border: bool,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        rounded_clip: Option<(f32, f32, f32, f32, f32)>,
    ) {
        let tile = style
            .background_size
            .map(|(w, h)| (w * self.scale_factor, h * self.scale_factor));
        for grad in style.gradients.iter().rev() {
            for py in y0..y1 {
                let ly = (py as f32 + 0.5) - cy;
                let uvy = match tile {
                    Some((_, th)) if th > 0.0 => ((py as f32 + 0.5 - ry) / th).rem_euclid(1.0),
                    _ => ((py as f32 + 0.5) - ry) / rh.max(1.0),
                };
                for px in x0..x1 {
                    let lx = (px as f32 + 0.5) - cx;
                    let dist = sdf_rounded_box(lx, ly, hw, hh, rad);
                    let fill_alpha = 1.0 - smoothstep(-0.75, 0.75, dist);
                    if fill_alpha <= 0.002 {
                        continue;
                    }
                    let uvx = match tile {
                        Some((tw, _)) if tw > 0.0 => ((px as f32 + 0.5 - rx) / tw).rem_euclid(1.0),
                        _ => ((px as f32 + 0.5) - rx) / rw.max(1.0),
                    };
                    let t = match grad.kind {
                        GradientKind::Radial { center_x, center_y, radius_x, radius_y, stop_end } => {
                            let dx = (uvx - center_x) / radius_x.max(0.001);
                            let dy = (uvy - center_y) / radius_y.max(0.001);
                            let d = (dx * dx + dy * dy).sqrt();
                            if stop_end < 0.0 {
                                let eff = match style.background_size {
                                    Some((tw, _)) if tw > 0.0 => (-stop_end / (tw * 0.5).max(1.0)).clamp(0.005, 1.0),
                                    _ => 0.1,
                                };
                                smoothstep(eff - 0.03, eff + 0.03, d)
                            } else {
                                (d / stop_end.max(0.001)).clamp(0.0, 1.0)
                            }
                        }
                        GradientKind::Linear { angle_deg, stop_start, stop_end } => {
                            let r = angle_deg.to_radians();
                            let raw_t = ((uvx - 0.5) * r.sin() + (uvy - 0.5) * (-r.cos()) + 0.5)
                                .clamp(0.0, 1.0);
                            if (stop_end - stop_start).abs() < 0.001 {
                                if raw_t >= stop_start { 1.0 } else { 0.0 }
                            } else {
                                ((raw_t - stop_start) / (stop_end - stop_start).max(0.0001))
                                    .clamp(0.0, 1.0)
                            }
                        }
                    };
                    let mut col = mix_color(grad.color_start, grad.color_end, t);
                    col.a *= fill_alpha * style.opacity;
                    self.blend_pixel_clipped(px, py, col, rounded_clip);
                }
            }
        }
        if has_border {
            for py in y0..y1 {
                let ly = (py as f32 + 0.5) - cy;
                for px in x0..x1 {
                    let lx = (px as f32 + 0.5) - cx;
                    let dist = sdf_rounded_box(lx, ly, hw, hh, rad);
                    let fill_alpha = 1.0 - smoothstep(-0.75, 0.75, dist);
                    let border_t = smoothstep(-0.75, 0.75, dist + bw);
                    let a = fill_alpha * border_t * style.border_color.a * style.opacity;
                    if a > 0.002 {
                        self.blend_pixel(px, py, Color { a, ..style.border_color });
                    }
                }
            }
        }
    }
}
