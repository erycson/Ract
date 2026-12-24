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

/// The mip level a bitmap of `w`x`h` pixels is drawn from when it covers `dest_w`x`dest_h` device pixels: the smallest
/// level that is still at least as large as that on both axes. Chromium picks the level this way and then samples it
/// bilinearly at the exact destination geometry, so a photo is filtered once and not resampled a second time.
#[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
pub(crate) fn mip_level(w: u32, h: u32, dest_w: f32, dest_h: f32) -> u32 {
    // The slack keeps a size that float arithmetic left a hair above a whole pixel on that pixel.
    let need = |d: f32| (d - 0.01).ceil().max(1.0) as u32;
    let (need_w, need_h) = (need(dest_w), need(dest_h));
    let mut level = 0;
    while level < 31 && w >> (level + 1) >= need_w && h >> (level + 1) >= need_h {
        level += 1;
    }
    level
}

/// The source pixels one output pixel of `halve_rgba` averages along an axis of `len` pixels, with their weights in
/// quarters: a pair, or three weighted 1-2-1 when the length is odd, so that no pixel is dropped.
#[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
fn half_taps(len: usize, i: usize) -> [(usize, u32); 3] {
    match len {
        1 => [(0, 4), (0, 0), (0, 0)],
        _ if len % 2 == 0 => [(2 * i, 2), (2 * i + 1, 2), (2 * i, 0)],
        _ => [(2 * i, 1), (2 * i + 1, 2), (2 * i + 2, 1)],
    }
}

/// Whether `rgba` holds the pixels of an image of `width`x`height`, and there is one to draw. A size from another process may
/// be any two numbers, so their product is checked.
pub fn holds_pixels(width: u32, height: u32, rgba: &[u8]) -> bool {
    let bytes = (u64::from(width) * u64::from(height)).checked_mul(4);
    !rgba.is_empty() && bytes == Some(rgba.len() as u64)
}

/// The next mip level of an RGBA bitmap, half its size rounded down. It averages premultiplied colour, so a transparent
/// neighbour cannot darken an edge. `src` holds `w * h * 4` bytes and `w`, `h` are not zero.
#[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
pub(crate) fn halve_rgba(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let (w, h) = (w as usize, h as usize);
    let (dw, dh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0u8; dw * dh * 4];
    for y in 0..dh {
        let ys = half_taps(h, y);
        for x in 0..dw {
            let xs = half_taps(w, x);
            // Colour is summed times alpha; both sums carry a weight of 16.
            let (mut color, mut alpha) = ([0u32; 3], 0u32);
            for (sy, wy) in ys {
                for (sx, wx) in xs {
                    let p = &src[(sy * w + sx) * 4..(sy * w + sx) * 4 + 4];
                    let weighted = wx * wy * p[3] as u32;
                    alpha += weighted;
                    for c in 0..3 {
                        color[c] += weighted * p[c] as u32;
                    }
                }
            }
            let o = (y * dw + x) * 4;
            if alpha > 0 {
                for c in 0..3 {
                    out[o + c] = ((color[c] + alpha / 2) / alpha) as u8;
                }
            }
            out[o + 3] = ((alpha + 8) / 16) as u8;
        }
    }
    (out, dw as u32, dh as u32)
}

#[cfg(test)]
mod mip_tests {
    use super::{halve_rgba, mip_level};

    #[test]
    fn the_level_is_the_smallest_one_not_below_the_destination() {
        // A 2560x1709 photo covering 1280x854.5: level 1 is 854 rows, one short, so the full photo is sampled.
        assert_eq!(mip_level(2560, 1709, 1280.0, 854.5), 0);
        assert_eq!(mip_level(2560, 1708, 1280.0, 854.0), 1);
        assert_eq!(mip_level(512, 512, 32.0, 32.0), 4);
        assert_eq!(mip_level(512, 512, 33.0, 33.0), 3);
        assert_eq!(mip_level(100, 100, 400.0, 400.0), 0, "a bitmap drawn larger is sampled as it is");
        assert_eq!(mip_level(1000, 2, 10.0, 2.0), 0, "a short axis holds the level back");
    }

    #[test]
    fn halving_averages_each_pair_of_pixels() {
        let src = [0u8, 0, 0, 255, 100, 200, 40, 255];
        assert_eq!(halve_rgba(&src, 2, 1), (vec![50, 100, 20, 255], 1, 1));
    }

    #[test]
    fn halving_an_odd_length_keeps_its_last_pixel() {
        let src = [0u8, 0, 0, 255, 0, 0, 0, 255, 200, 200, 200, 255];
        assert_eq!(halve_rgba(&src, 3, 1), (vec![50, 50, 50, 255], 1, 1));
    }

    #[test]
    fn a_transparent_neighbour_does_not_darken_an_edge() {
        let src = [255u8, 0, 0, 255, 0, 0, 0, 0];
        assert_eq!(halve_rgba(&src, 2, 1).0, vec![255, 0, 0, 128]);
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
