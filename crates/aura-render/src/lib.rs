//! Pure-Rust 2D renderer with selectable backend targets:
//! - `backend-wgpu` (default): GPU SDF shader + `cosmic-text`
//! - `backend-win32-gdi`: Pure WinAPI GDI CPU rendering (zero GPU / zero `wgpu`)

#[cfg(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]
pub mod gdi_backend;
#[cfg(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]
mod gdi_media;
#[cfg(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]
mod gdi_damage;
#[cfg(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]
mod gdi_quad;
#[cfg(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]
pub use gdi_backend::{Renderer, TextFonts};

#[cfg(feature = "backend-wgpu")]
mod wgpu_atlas;
#[cfg(feature = "backend-wgpu")]
mod wgpu_backend;
#[cfg(feature = "backend-wgpu")]
mod wgpu_commands;
#[cfg(feature = "backend-wgpu")]
pub use wgpu_backend::{Renderer, TextFonts};

pub mod damage;
pub mod hover;
mod kerning;
pub mod perf;
pub mod scroll;
pub mod select;
mod text_layout;

/// Text measure with the renderer's fonts, usable apart from the renderer. See `Renderer::measurer`. Its arguments are
/// the text, font size, weight, line-height ratio, letter spacing and max width.
pub type TextMeasurer = Box<dyn FnMut(&str, f32, u16, f32, f32, Option<f32>) -> (f32, f32)>;

use aura_layout::{Align, Color, ComputedRect, Style};

/// A file the app loaded from its own folder (an image or a font), named by its path under that folder (`img/logo.png`)
/// and by the SHA-256 of its bytes. A remote session sends the path and the digest where it would send the bytes, and the
/// client fetches the file from wherever the developer placed it (see `ract-remote`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetFile {
    pub path: String,
    pub digest: [u8; 32],
}

impl AssetFile {
    /// The file at `path`, whose bytes are `bytes`.
    pub fn of(path: String, bytes: &[u8]) -> Self {
        Self { path, digest: content_digest(bytes) }
    }
}

/// The SHA-256 of `bytes`: the digest an `AssetFile` carries, and the one a client checks a fetched file against.
pub fn content_digest(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&hash);
    out
}

#[derive(Debug, Clone)]
pub enum DisplayCommand {
    Quad {
        rect: ComputedRect,
        style: Style,
    },
    Text {
        rect: ComputedRect,
        text: String,
        font_size: f32,
        font_weight: u16,
        rotation: (f32, f32, f32),
        italic: bool,
        underline: bool,
        strikeout: bool,
        line_height: f32,
        /// CSS pixels added after each character.
        letter_spacing: f32,
        align: Align,
        color: Color,
    },
    Image {
        rect: ComputedRect,
        key: u64,
        rgba: std::sync::Arc<Vec<u8>>,
        width: u32,
        height: u32,
        border_radius: f32,
        opacity: f32,
        /// The file in the app's folder these pixels were decoded from, when it has one (a raster image from a public
        /// file). A remote session may send this instead of the pixels.
        file: Option<std::sync::Arc<AssetFile>>,
    },
    PushClip(ComputedRect),
    PushRoundedClip(ComputedRect, f32),
    PopClip,
    /// The hover state of the element whose quad follows, for a client to resolve without the server. Only a frame that
    /// asks for it has these (see `hover`). Renderers draw nothing for it.
    Hover(Box<hover::HoverSlot>),
    /// A `<select>` that a client may open itself, placed before its quad. Only a frame that asks for them has these (see
    /// `select`). Renderers draw nothing for it: an open popup is drawn from the slot.
    Select(Box<select::SelectSlot>),
    /// The region of a box that takes a pointer handler, so that a client knows where the pointer must reach the server. Only
    /// a frame that asks for pointer slots has these (`InteractionState::pointer_slots`). Renderers draw nothing for it.
    Pointer(ComputedRect),
    /// A scroll view, marked for a client that moves its content itself (see `scroll::ScrollMark`). Renderers draw nothing
    /// for it. Only a frame that asks for scroll regions has these (`InteractionState::scroll_regions`).
    Scroll(Box<scroll::ScrollMark>),
}

pub fn decode_image_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((w, h, img.into_raw()))
}

#[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
pub(crate) fn decode_font_bytes(data: Vec<u8>) -> Option<Vec<u8>> {
    if data.starts_with(b"wOF2") {
        wuff::decompress_woff2(&data).ok()
    } else if data.starts_with(b"wOFF") {
        wuff::decompress_woff1(&data).ok()
    } else if !data.is_empty() {
        Some(data)
    } else {
        None
    }
}

/// Gives a TrueType font its typographic family (name ID 16) as its Windows family (name ID 1). GDI matches a weight only
/// inside one family, and a semibold face's ID 1 is "Inter SemiBold", so without this "Inter" at 600 falls back to bold.
/// shortcut: a Windows name is overwritten in place, so a typographic name longer than it is skipped; upgrade when a face needs one.
#[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
pub(crate) fn use_typographic_family(font: &mut [u8]) {
    let be16 = |at: usize| Some(usize::from(u16::from_be_bytes(font.get(at..at + 2)?.try_into().ok()?)));
    let be32 = |at: usize| Some(u32::from_be_bytes(font.get(at..at + 4)?.try_into().ok()?) as usize);
    let Some(tables) = be16(4) else { return };
    let Some(name) = (0..tables).map(|i| 12 + 16 * i).find(|&rec| font.get(rec..rec + 4) == Some(&b"name"[..])) else {
        return;
    };
    let Some(table) = be32(name + 8) else { return };
    let (Some(count), Some(strings)) = (be16(table + 2), be16(table + 4)) else { return };
    let mut typographic: Option<Vec<u8>> = None;
    let mut legacy: Vec<(usize, usize, usize)> = Vec::new();
    for i in 0..count {
        let rec = table + 6 + 12 * i;
        let (Some(platform), Some(name_id), Some(len), Some(offset)) = (be16(rec), be16(rec + 6), be16(rec + 8), be16(rec + 10))
        else {
            return;
        };
        if platform != 3 {
            continue;
        }
        let at = table + strings + offset;
        let Some(text) = font.get(at..at + len) else { continue };
        match name_id {
            16 if typographic.is_none() => typographic = Some(text.to_vec()),
            1 => legacy.push((rec, at, len)),
            _ => {}
        }
    }
    let Some(typographic) = typographic.filter(|t| !t.is_empty()) else { return };
    for (rec, at, len) in legacy {
        if typographic.len() <= len {
            font[at..at + typographic.len()].copy_from_slice(&typographic);
            font[rec + 8..rec + 10].copy_from_slice(&(typographic.len() as u16).to_be_bytes());
        }
    }
}

pub fn rasterize_svg(svg_str: &str, target_w: u32, target_h: u32) -> Option<(u32, u32, Vec<u8>)> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_str(svg_str, &opt).ok()?;
    rasterize_tree(&tree, target_w, target_h)
}

pub fn rasterize_svg_intrinsic(svg_str: &str) -> Option<(u32, u32, Vec<u8>)> {
    let tree = resvg::usvg::Tree::from_str(svg_str, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size().to_int_size();
    if size.width() > 4096 || size.height() > 4096 {
        return None;
    }
    rasterize_tree(&tree, size.width(), size.height())
}

fn rasterize_tree(tree: &resvg::usvg::Tree, target_w: u32, target_h: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut pixmap = resvg::tiny_skia::Pixmap::new(target_w.max(1), target_h.max(1))?;
    let sx = target_w as f32 / tree.size().width();
    let sy = target_h as f32 / tree.size().height();
    let transform = resvg::tiny_skia::Transform::from_scale(sx, sy);
    resvg::render(tree, transform, &mut pixmap.as_mut());
    let mut data = pixmap.take();
    // Convert tiny_skia premultiplied RGBA to straight RGBA
    for px in data.chunks_exact_mut(4) {
        let a = px[3];
        if a > 0 && a < 255 {
            let inv = 255.0 / a as f32;
            px[0] = (px[0] as f32 * inv).round().min(255.0) as u8;
            px[1] = (px[1] as f32 * inv).round().min(255.0) as u8;
            px[2] = (px[2] as f32 * inv).round().min(255.0) as u8;
        }
    }
    Some((target_w.max(1), target_h.max(1), data))
}

#[cfg_attr(not(feature = "backend-wgpu"), allow(dead_code))]
pub(crate) fn resize_rgba_lanczos3(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if let Some(img) = image::RgbaImage::from_raw(sw, sh, src.to_vec()) {
        let resized =
            image::imageops::resize(&img, dw, dh, image::imageops::FilterType::Lanczos3);
        return resized.into_raw();
    }
    src.to_vec()
}

/// The Hamming-windowed sinc that browsers resample photos with (PIL's HAMMING filter). Its support is one source pixel.
#[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
fn hamming_kernel(x: f32) -> f32 {
    let x = x.abs();
    if x >= 1.0 {
        0.0
    } else if x < 1e-6 {
        1.0
    } else {
        let px = std::f32::consts::PI * x;
        px.sin() / px * (0.54 + 0.46 * px.cos())
    }
}

/// For each output pixel along one axis: the first source index it reads and its normalised weights.
/// Shrinking widens the kernel by the scale, so each output pixel averages its whole footprint, as PIL does.
#[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
fn hamming_taps(src_len: usize, dst_len: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = src_len as f32 / dst_len as f32;
    let support = scale.max(1.0);
    (0..dst_len)
        .map(|i| {
            let center = (i as f32 + 0.5) * scale;
            let lo = (center - support + 0.5).floor().max(0.0) as usize;
            let hi = ((center + support + 0.5).floor() as usize).min(src_len);
            let mut w: Vec<f32> = (lo..hi).map(|j| hamming_kernel((j as f32 + 0.5 - center) / support)).collect();
            let sum: f32 = w.iter().sum();
            if sum.abs() > 1e-9 {
                w.iter_mut().for_each(|v| *v /= sum);
            }
            (lo, w)
        })
        .collect()
}

/// Resamples RGBA with the Hamming kernel for the GDI image cache. It filters premultiplied colour, so a transparent
/// neighbour cannot darken an edge. The wgpu path keeps `resize_rgba_lanczos3`.
#[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
pub(crate) fn resize_rgba_hamming(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw * sh * 4 {
        return src.to_vec();
    }
    let xt = hamming_taps(sw, dw);
    let yt = hamming_taps(sh, dh);
    // Horizontal pass: premultiplied colour in 0..255, alpha in 0..255 in the fourth channel.
    let mut mid = vec![0f32; dw * sh * 4];
    for y in 0..sh {
        let row = &src[y * sw * 4..(y + 1) * sw * 4];
        for (x, (start, w)) in xt.iter().enumerate() {
            let mut acc = [0f32; 4];
            for (k, wk) in w.iter().enumerate() {
                let p = &row[(start + k) * 4..(start + k) * 4 + 4];
                let a = p[3] as f32;
                for c in 0..3 {
                    acc[c] += wk * p[c] as f32 * a / 255.0;
                }
                acc[3] += wk * a;
            }
            mid[(y * dw + x) * 4..(y * dw + x) * 4 + 4].copy_from_slice(&acc);
        }
    }
    // Vertical pass, then divide the premultiplied colour back out by alpha.
    let mut out = vec![0u8; dw * dh * 4];
    for (y, (start, w)) in yt.iter().enumerate() {
        for x in 0..dw {
            let mut acc = [0f32; 4];
            for (k, wk) in w.iter().enumerate() {
                let i = ((start + k) * dw + x) * 4;
                for c in 0..4 {
                    acc[c] += wk * mid[i + c];
                }
            }
            let a = acc[3].clamp(0.0, 255.0);
            let o = (y * dw + x) * 4;
            if a > 0.0 {
                for c in 0..3 {
                    out[o + c] = (acc[c] * 255.0 / a).round().clamp(0.0, 255.0) as u8;
                }
            }
            out[o + 3] = a.round() as u8;
        }
    }
    out
}

#[cfg(test)]
mod resize_tests {
    use super::resize_rgba_hamming;

    #[test]
    fn a_constant_image_stays_constant_when_shrunk_and_grown() {
        let src: Vec<u8> = (0..5 * 4).flat_map(|_| [100u8, 150, 200, 255]).collect();
        for (dw, dh) in [(3u32, 7u32), (9, 2)] {
            let out = resize_rgba_hamming(&src, 5, 4, dw, dh);
            assert_eq!(out.len(), (dw * dh * 4) as usize);
            for px in out.chunks(4) {
                assert!(px.iter().zip([100u8, 150, 200, 255]).all(|(a, b)| a.abs_diff(b) <= 1), "{px:?}");
            }
        }
    }

    #[test]
    fn a_same_size_resize_is_the_identity() {
        let src: Vec<u8> = (0..4 * 3 * 4).map(|i| (i * 7 % 256) as u8).collect();
        assert_eq!(resize_rgba_hamming(&src, 4, 3, 4, 3), src);
    }

    #[test]
    fn a_transparent_neighbour_does_not_darken_an_edge() {
        // Opaque red beside fully transparent black: the colour stays pure red where the two are averaged.
        let src = [255u8, 0, 0, 255, 0, 0, 0, 0];
        let out = resize_rgba_hamming(&src, 2, 1, 1, 1);
        assert_eq!(&out[..3], &[255, 0, 0]);
        assert!(out[3] > 0 && out[3] < 255, "alpha is averaged: {}", out[3]);
    }
}

#[cfg(test)]
mod font_name_tests {
    use super::use_typographic_family;

    /// A TrueType file whose only table is `name`, holding `records` as (Windows name ID, text), in that order.
    fn font_with_names(records: &[(u16, &str)]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut table = Vec::new();
        table.extend_from_slice(&0u16.to_be_bytes()); // format
        table.extend_from_slice(&(records.len() as u16).to_be_bytes());
        table.extend_from_slice(&(6 + 12 * records.len() as u16).to_be_bytes()); // offset of the strings
        for &(name_id, text) in records {
            let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            for v in [3, 1, 0x409, name_id, bytes.len() as u16, strings.len() as u16] {
                table.extend_from_slice(&v.to_be_bytes());
            }
            strings.extend_from_slice(&bytes);
        }
        table.extend_from_slice(&strings);
        let mut font = Vec::new();
        font.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // sfnt version
        font.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // one table, then the search fields
        font.extend_from_slice(b"name");
        font.extend_from_slice(&[0; 4]); // checksum
        font.extend_from_slice(&28u32.to_be_bytes()); // the table starts after the directory
        font.extend_from_slice(&(table.len() as u32).to_be_bytes());
        font.extend_from_slice(&table);
        font
    }

    /// The text of the first Windows family name (name ID 1) in `font`.
    fn windows_family(font: &[u8]) -> String {
        let count = u16::from_be_bytes([font[30], font[31]]) as usize;
        let strings = 28 + u16::from_be_bytes([font[32], font[33]]) as usize;
        let field = |rec: usize, at: usize| u16::from_be_bytes([font[rec + at], font[rec + at + 1]]) as usize;
        let rec = (0..count).map(|i| 34 + 12 * i).find(|&rec| field(rec, 6) == 1).unwrap();
        let units: Vec<u16> = font[strings + field(rec, 10)..][..field(rec, 8)]
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn a_face_takes_its_typographic_family_as_its_windows_family() {
        let mut font = font_with_names(&[(1, "Inter SemiBold"), (2, "Regular"), (16, "Inter"), (4, "Inter SemiBold")]);
        use_typographic_family(&mut font);
        assert_eq!(windows_family(&font), "Inter");
    }

    #[test]
    fn a_face_without_a_typographic_family_keeps_its_name() {
        let mut font = font_with_names(&[(1, "KaTeX_AMS")]);
        use_typographic_family(&mut font);
        assert_eq!(windows_family(&font), "KaTeX_AMS");
    }

    #[test]
    fn a_longer_typographic_family_is_not_written_over_a_shorter_name() {
        let mut font = font_with_names(&[(1, "Inter"), (16, "Inter Display Semibold")]);
        use_typographic_family(&mut font);
        assert_eq!(windows_family(&font), "Inter");
    }

    #[test]
    fn a_damaged_font_is_left_alone() {
        let font = font_with_names(&[(1, "Inter SemiBold"), (16, "Inter")]);
        let mut short = font[..40].to_vec();
        use_typographic_family(&mut short);
        assert_eq!(short, font[..40]);
        let mut none = vec![0u8; 8];
        use_typographic_family(&mut none);
        assert_eq!(none, vec![0u8; 8]);
    }
}
