//! GDI text drawing, bilinear RGBA image blitting, and PNG export helpers.

use aura_layout::{Align, Color, ComputedRect};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    DrawTextW, GdiFlush, GetTextMetricsW, TEXTMETRICW, IntersectClipRect, RestoreDC, SaveDC, SelectObject, SetTextColor, DT_CENTER, DT_LEFT, DT_RIGHT,
    DT_NOPREFIX, DT_TOP, DT_WORDBREAK, HGDIOBJ,
};

use crate::gdi_backend::Renderer;
use crate::gdi_quad::{mix_f32, sdf_rounded_box, smoothstep};

pub(crate) fn to_colorref(c: Color) -> COLORREF {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(r | (g << 8) | (b << 16))
}

pub(crate) fn to_wide_vec(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub(crate) fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl Renderer {
    pub(crate) fn draw_text_gdi(
        &mut self,
        rect: &ComputedRect,
        text: &str,
        font_size: f32,
        font_weight: u16,
        rotation: (f32, f32, f32),
        italic: bool,
        underline: bool,
        strikeout: bool,
        line_height: f32,
        color: Color,
        align: Align,
        clip: RECT,
    ) {
        if text.is_empty() || color.a <= 0.01 {
            return;
        }
        let s = self.scale_factor;
        unsafe {
            let saved = SaveDC(self.mem_dc);
            IntersectClipRect(self.mem_dc, clip.left, clip.top, clip.right, clip.bottom);
            let font = self.get_or_create_font(font_size, font_weight, italic, underline, strikeout);
            let old_f = SelectObject(self.mem_dc, HGDIOBJ(font.0));
            SetTextColor(self.mem_dc, to_colorref(color));
            let mut wide = to_wide_vec(text);
            let mut metrics = TEXTMETRICW::default();
            let leading = if GetTextMetricsW(self.mem_dc, &mut metrics).as_bool() {
                (font_size * line_height * s - metrics.tmHeight as f32) * 0.5
            } else {
                0.0
            };
            let mut tr = RECT {
                left: (rect.x * s).round() as i32,
                top: (rect.y * s + leading).round() as i32,
                right: ((rect.x + rect.width + 6.0) * s).round() as i32,
                bottom: ((rect.y + rect.height + 6.0) * s).round() as i32,
            };
            let alignment = match align {
                Align::Center => DT_CENTER,
                Align::End => DT_RIGHT,
                _ => DT_LEFT,
            };
            let mut bounds = tr;
            let (angle, cx, cy) = rotation;
            if angle != 0.0 {
                use windows::Win32::Graphics::Gdi::{SetGraphicsMode, SetWorldTransform, GM_ADVANCED, XFORM};
                let (sin, cos) = angle.to_radians().sin_cos();
                let dx = s * (cx - cos * cx + sin * cy);
                let dy = s * (cy - sin * cx - cos * cy);
                let matrix = XFORM { eM11: cos, eM12: sin, eM21: -sin, eM22: cos, eDx: dx, eDy: dy };
                SetGraphicsMode(self.mem_dc, GM_ADVANCED);
                if SetWorldTransform(self.mem_dc, &matrix).as_bool() {
                    bounds = RECT { left: i32::MAX, right: i32::MIN, top: i32::MAX, bottom: i32::MIN };
                    for x in [tr.left as f32, tr.right as f32] {
                        for y in [tr.top as f32, tr.bottom as f32] {
                            let tx = cos * x - sin * y + dx;
                            let ty = sin * x + cos * y + dy;
                            bounds.left = bounds.left.min(tx.floor() as i32);
                            bounds.right = bounds.right.max(tx.ceil() as i32);
                            bounds.top = bounds.top.min(ty.floor() as i32);
                            bounds.bottom = bounds.bottom.max(ty.ceil() as i32);
                        }
                    }
                }
            }
            let left = bounds.left.max(clip.left).clamp(0, self.width as i32) as usize;
            let right = bounds.right.min(clip.right).clamp(0, self.width as i32) as usize;
            let top = bounds.top.max(clip.top).clamp(0, self.height as i32) as usize;
            let bottom = bounds.bottom.min(clip.bottom).clamp(0, self.height as i32) as usize;
            let row_bytes = right.saturating_sub(left) * 4;
            let mut background = Vec::new();
            if color.a < 1.0 && row_bytes > 0 && top < bottom {
                let _ = GdiFlush();
                background.reserve(row_bytes * (bottom - top));
                for y in top..bottom {
                    let offset = (y * self.width as usize + left) * 4;
                    background.extend_from_slice(std::slice::from_raw_parts(self.bits.add(offset), row_bytes));
                }
            }
            DrawTextW(
                self.mem_dc,
                &mut wide,
                &mut tr,
                alignment | DT_TOP | DT_WORDBREAK | DT_NOPREFIX | windows::Win32::Graphics::Gdi::DT_NOCLIP,
            );
            if !background.is_empty() {
                let _ = GdiFlush();
                let alpha = color.a.clamp(0.0, 1.0);
                for (y, before) in (top..bottom).zip(background.chunks_exact(row_bytes)) {
                    let offset = (y * self.width as usize + left) * 4;
                    let after = std::slice::from_raw_parts_mut(self.bits.add(offset), row_bytes);
                    for (src, dst) in before.chunks_exact(4).zip(after.chunks_exact_mut(4)) {
                        for channel in 0..3 {
                            dst[channel] = (src[channel] as f32
                                + (dst[channel] as f32 - src[channel] as f32) * alpha).round() as u8;
                        }
                        dst[3] = src[3];
                    }
                }
            }
            SelectObject(self.mem_dc, old_f);
            let _ = RestoreDC(self.mem_dc, saved);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn blit_rgba_scaled(
        &self,
        rect: &ComputedRect,
        src: &[u8],
        sw: u32,
        sh: u32,
        border_radius: f32,
        opacity: f32,
        clip: RECT,
    ) {
        if sw == 0 || sh == 0 || self.bits.is_null() {
            return;
        }
        let s = self.scale_factor;
        let rx = rect.x * s;
        let ry = rect.y * s;
        let rw = (rect.width * s).max(1.0);
        let rh = (rect.height * s).max(1.0);
        let hw = rw * 0.5;
        let hh = rh * 0.5;
        let cx = rx + hw;
        let cy = ry + hh;
        let rad = border_radius * s;

        let x0 = (rx.floor() as i32).max(clip.left);
        let y0 = (ry.floor() as i32).max(clip.top);
        let x1 = ((rx + rw).ceil() as i32).min(clip.right);
        let y1 = ((ry + rh).ceil() as i32).min(clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        unsafe {
            for py in y0..y1 {
                let ly = (py as f32 + 0.5) - cy;
                // Texel centres sit at half pixels, so a bitmap drawn at its own size maps each pixel onto one texel.
                let v = ((py as f32 + 0.5 - ry) / rh * sh as f32 - 0.5).clamp(0.0, sh as f32 - 1.0);
                let sy0 = (v.floor() as u32).min(sh - 1);
                let sy1 = (sy0 + 1).min(sh - 1);
                let fy = v - sy0 as f32;

                for px in x0..x1 {
                    let lx = (px as f32 + 0.5) - cx;
                    let fill_alpha = if rad > 0.0 {
                        1.0 - smoothstep(-0.75, 0.75, sdf_rounded_box(lx, ly, hw, hh, rad))
                    } else {
                        1.0
                    };
                    if fill_alpha <= 0.002 {
                        continue;
                    }
                    let u = ((px as f32 + 0.5 - rx) / rw * sw as f32 - 0.5).clamp(0.0, sw as f32 - 1.0);
                    let sx0 = (u.floor() as u32).min(sw - 1);
                    let sx1 = (sx0 + 1).min(sw - 1);
                    let fx = u - sx0 as f32;

                    let i00 = ((sy0 * sw + sx0) * 4) as usize;
                    let i10 = ((sy0 * sw + sx1) * 4) as usize;
                    let i01 = ((sy1 * sw + sx0) * 4) as usize;
                    let i11 = ((sy1 * sw + sx1) * 4) as usize;

                    let sample = |ch: usize| -> f32 {
                        let a = mix_f32(src[i00 + ch] as f32, src[i10 + ch] as f32, fx);
                        let b = mix_f32(src[i01 + ch] as f32, src[i11 + ch] as f32, fx);
                        mix_f32(a, b, fy)
                    };

                    let a = (sample(3) / 255.0) * opacity * fill_alpha;
                    if a <= 0.002 {
                        continue;
                    }
                    let di = ((py * self.width as i32 + px) * 4) as usize;
                    let dst = std::slice::from_raw_parts_mut(self.bits.add(di), 4);
                    let inv = 1.0 - a;
                    dst[0] = (sample(2) * a + dst[0] as f32 * inv).clamp(0.0, 255.0) as u8;
                    dst[1] = (sample(1) * a + dst[1] as f32 * inv).clamp(0.0, 255.0) as u8;
                    dst[2] = (sample(0) * a + dst[2] as f32 * inv).clamp(0.0, 255.0) as u8;
                    dst[3] = 255;
                }
            }
        }
    }

    pub(crate) unsafe fn save_dib_png(&self, out_path: &str, total: usize) {
        let bgra = std::slice::from_raw_parts(self.bits, total * 4);
        let mut out_rgba = Vec::with_capacity(total * 4);
        for px in bgra.chunks_exact(4) {
            out_rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
        let _ = image::save_buffer(
            out_path,
            &out_rgba,
            self.width,
            self.height,
            image::ColorType::Rgba8,
        );
    }
}
