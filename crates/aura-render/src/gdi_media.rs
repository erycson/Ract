//! GDI text drawing, bilinear RGBA image blitting, and PNG export helpers.

use std::ffi::c_void;

use aura_layout::{Align, Color, ComputedRect};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    ExtTextOutW, GdiFlush, GetFontData, GetGlyphIndicesW, GetTextExtentExPointW, IntersectClipRect, RestoreDC, SaveDC,
    SelectObject, SetTextAlign, SetTextColor, ETO_OPTIONS, GGI_MARK_NONEXISTING_GLYPHS, HDC, HFONT, HGDIOBJ, TA_BASELINE,
};

use crate::gdi_backend::{Renderer, DESIGN_PX};
use crate::gdi_quad::{mix_f32, sdf_rounded_box, smoothstep};
use crate::kerning::Kerning;
use crate::text_layout::{advances_by_run, baseline, glyph_steps, line_box_px, wrap_lines, FaceMetrics};

pub(crate) fn to_colorref(c: Color) -> COLORREF {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(r | (g << 8) | (b << 16))
}

pub(crate) fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Advances of `units` in device pixels at `px` pixels per em, read from `design`, the same face at `DESIGN_PX`.
/// At that size GDI's integer advances are the face's design units, so the scaled advances are not rounded to pixels.
/// GDI does not kern, so each pair `kern` moves is added to the advance of its first unit, as a browser places it.
pub(crate) fn unit_advances(dc: HDC, design: HFONT, units: &[u16], px: f32, kern: &Kerning) -> Vec<f32> {
    advances_by_run(units, |run| run_advances(dc, design, run, px, kern))
}

/// The advances of one run of printable units, as `unit_advances` gives them.
fn run_advances(dc: HDC, design: HFONT, units: &[u16], px: f32, kern: &Kerning) -> Vec<f32> {
    let mut partial = vec![0i32; units.len()];
    // A glyph index of 0xFFFF is a character the face lacks, which is never kerned.
    let mut glyphs = vec![0xFFFFu16; units.len()];
    let mut size = SIZE::default();
    let ok = unsafe {
        let old = SelectObject(dc, HGDIOBJ(design.0));
        // The partial widths are running totals, one per unit.
        let ok = GetTextExtentExPointW(dc, PCWSTR(units.as_ptr()), units.len() as i32, i32::MAX, None, Some(partial.as_mut_ptr()), &mut size).as_bool();
        GetGlyphIndicesW(dc, PCWSTR(units.as_ptr()), units.len() as i32, glyphs.as_mut_ptr(), GGI_MARK_NONEXISTING_GLYPHS);
        SelectObject(dc, old);
        ok
    };
    if !ok {
        return vec![0.0; units.len()];
    }
    let scale = px / DESIGN_PX as f32;
    let mut prev = 0;
    let mut advances: Vec<f32> = partial
        .iter()
        .map(|&total| {
            let advance = (total - prev) as f32 * scale;
            prev = total;
            advance
        })
        .collect();
    let per_unit = px / kern.upem();
    for (i, pair) in glyphs.windows(2).enumerate() {
        if pair[0] != 0xFFFF && pair[1] != 0xFFFF {
            advances[i] += kern.x_advance(pair[0], pair[1]) as f32 * per_unit;
        }
    }
    advances
}

/// The kerning table of the face `design` selects on `dc`: the whole file as GDI holds it, so a system face or one
/// registered from an @font-face is kerned as it is drawn. An empty table when GDI gives no file.
pub(crate) fn read_kerning(dc: HDC, design: HFONT) -> Kerning {
    let mut bytes = Vec::new();
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(design.0));
        // Table 0 is the whole file. GDI_ERROR (all ones) means it has none.
        let size = GetFontData(dc, 0, 0, None, 0);
        if size != 0 && size != u32::MAX {
            bytes = vec![0u8; size as usize];
            if GetFontData(dc, 0, 0, Some(bytes.as_mut_ptr() as *mut c_void), size) != size {
                bytes.clear();
            }
        }
        SelectObject(dc, old);
    }
    Kerning::new(bytes)
}

/// The vertical metrics of the font selected on `dc`, as fractions of its em. A browser places line boxes with them, not
/// with the Windows metrics GDI reports: the OS/2 typo values when USE_TYPO_METRICS is set, else the hhea table.
pub(crate) fn vertical_metrics(dc: HDC) -> Option<FaceMetrics> {
    const USE_TYPO_METRICS: u16 = 1 << 7;
    let read = |tag: &[u8; 4], offset: u32, out: &mut [u8]| -> bool {
        let got = unsafe { GetFontData(dc, u32::from_le_bytes(*tag), offset, Some(out.as_mut_ptr() as *mut c_void), out.len() as u32) };
        got as usize == out.len()
    };
    let (mut units_per_em, mut hhea) = ([0u8; 2], [0u8; 6]);
    if !read(b"head", 18, &mut units_per_em) || !read(b"hhea", 4, &mut hhea) {
        return None;
    }
    let em = u16::from_be_bytes(units_per_em) as f32;
    // hhea holds the ascender, the descender and the line gap, in that order.
    let (mut ascent, mut descent, mut gap) = (
        i16::from_be_bytes([hhea[0], hhea[1]]) as f32,
        i16::from_be_bytes([hhea[2], hhea[3]]) as f32,
        i16::from_be_bytes([hhea[4], hhea[5]]) as f32,
    );
    // OS/2 from fsSelection (offset 62) on: the typo ascender, descender and line gap follow at 68, 70 and 72.
    let mut os2 = [0u8; 12];
    if read(b"OS/2", 62, &mut os2) && u16::from_be_bytes([os2[0], os2[1]]) & USE_TYPO_METRICS != 0 {
        ascent = i16::from_be_bytes([os2[6], os2[7]]) as f32;
        descent = i16::from_be_bytes([os2[8], os2[9]]) as f32;
        gap = i16::from_be_bytes([os2[10], os2[11]]) as f32;
    }
    (em > 0.0).then_some(FaceMetrics { ascent: ascent / em, descent: -descent / em, line_gap: gap / em })
}

/// One line of a text run, placed where `draw_text_gdi` draws it, in device pixels.
pub(crate) struct PlacedLine {
    /// The glyphs of the line are the text's units `start..end`.
    pub start: usize,
    pub end: usize,
    /// Device x of the first glyph's origin.
    pub origin: i32,
    /// Device y of the baseline.
    pub baseline: i32,
    /// The width of the line's advances.
    pub width: f32,
    /// The advance of each glyph, as ExtTextOutW takes it.
    pub steps: Vec<i32>,
}

impl Renderer {
    /// Wraps, aligns and places `text` in `rect` as `draw_text_gdi` draws it. Returns the text's UTF-16 units and its
    /// non-empty lines. The advances are the ones `measure_text` reads, so the lines are the drawn ones.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn place_text(
        &mut self,
        rect: &ComputedRect,
        text: &str,
        font_size: f32,
        font_weight: u16,
        line_height: f32,
        letter_spacing: f32,
        align: Align,
    ) -> (Vec<u16>, Vec<PlacedLine>) {
        let s = self.scale_factor;
        let design = self.font_at(-DESIGN_PX, font_weight, false, false, false);
        let kern = self.kerning(font_weight);
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut advances = self.advances_of(design, font_weight, text, font_size * s, &kern).to_vec();
        for advance in &mut advances {
            *advance += letter_spacing * s;
        }
        // One spare pixel, as paint gives a text rect: the measure and the draw can round apart.
        let lines = wrap_lines(&units, &advances, Some((rect.width + 1.0) * s));
        let face = self.vertical(font_weight);
        let line_px = line_box_px(font_size, line_height, face);
        let (ascent, descent, _) = face.px(font_size);
        let placed = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.end != line.start)
            .map(|(index, line)| {
                let slack = rect.width * s - line.width;
                let shift = match align {
                    Align::Center => slack * 0.5,
                    Align::End => slack,
                    _ => 0.0,
                };
                let (origin, steps) = glyph_steps(&advances[line.start..line.end], rect.x * s + shift);
                // Blink rounds ascent and descent to whole px before it splits the leading.
                let y = baseline(rect.y + index as f32 * line_px, line_px, ascent, descent);
                PlacedLine {
                    start: line.start,
                    end: line.end,
                    origin,
                    baseline: (y * s).round() as i32,
                    width: line.width,
                    steps,
                }
            })
            .collect();
        (units, placed)
    }

    #[allow(clippy::too_many_arguments)]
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
        letter_spacing: f32,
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
            // Glyphs are placed by their baseline, which `place_text` computes.
            SetTextAlign(self.mem_dc, TA_BASELINE);
            let (units, lines) = self.place_text(rect, text, font_size, font_weight, line_height, letter_spacing, align);
            let tr = RECT {
                left: (rect.x * s).round() as i32,
                top: (rect.y * s).round() as i32,
                right: ((rect.x + rect.width + 6.0) * s).round() as i32,
                bottom: ((rect.y + rect.height + 6.0) * s).round() as i32,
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
            for line in &lines {
                let _ = ExtTextOutW(
                    self.mem_dc,
                    line.origin,
                    line.baseline,
                    ETO_OPTIONS(0),
                    None,
                    PCWSTR(units[line.start..].as_ptr()),
                    (line.end - line.start) as u32,
                    Some(line.steps.as_ptr()),
                );
            }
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

                    let mix4 = |p00: f32, p10: f32, p01: f32, p11: f32| {
                        mix_f32(mix_f32(p00, p10, fx), mix_f32(p01, p11, fx), fy)
                    };
                    let alpha = |i: usize| src[i + 3] as f32;
                    let src_alpha = mix4(alpha(i00), alpha(i10), alpha(i01), alpha(i11));
                    // Colour is mixed premultiplied, as browsers do, so a transparent texel cannot darken an edge.
                    let opaque = src[i00 + 3] & src[i10 + 3] & src[i01 + 3] & src[i11 + 3] == 255;
                    let sample = |ch: usize| -> f32 {
                        let p = |i: usize| src[i + ch] as f32;
                        if opaque {
                            mix4(p(i00), p(i10), p(i01), p(i11))
                        } else {
                            let pm = |i: usize| p(i) * alpha(i);
                            mix4(pm(i00), pm(i10), pm(i01), pm(i11)) / src_alpha.max(f32::MIN_POSITIVE)
                        }
                    };

                    let a = (src_alpha / 255.0) * opacity * fill_alpha;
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
