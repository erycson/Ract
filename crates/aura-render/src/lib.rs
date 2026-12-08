//! Pure-Rust 2D renderer with selectable backend targets:
//! - `backend-wgpu` (default): GPU SDF shader + `cosmic-text`
//! - `backend-win32-gdi`: Pure WinAPI GDI CPU rendering (zero GPU / zero `wgpu`)

#[cfg(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]
pub mod gdi_backend;
#[cfg(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]
mod gdi_media;
#[cfg(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]
mod gdi_quad;
#[cfg(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu")))]
pub use gdi_backend::Renderer;

#[cfg(feature = "backend-wgpu")]
mod wgpu_atlas;
#[cfg(feature = "backend-wgpu")]
mod wgpu_backend;
#[cfg(feature = "backend-wgpu")]
mod wgpu_commands;
#[cfg(feature = "backend-wgpu")]
pub use wgpu_backend::Renderer;

/// Text measure with the renderer's fonts, usable apart from the renderer. See `Renderer::measurer`.
pub type TextMeasurer = Box<dyn FnMut(&str, f32, u16, f32, Option<f32>) -> (f32, f32)>;

use aura_layout::{Align, Color, ComputedRect, Style};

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
    },
    PushClip(ComputedRect),
    PushRoundedClip(ComputedRect, f32),
    PopClip,
}

pub fn decode_image_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((w, h, img.into_raw()))
}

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

pub(crate) fn resize_rgba_lanczos3(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if let Some(img) = image::RgbaImage::from_raw(sw, sh, src.to_vec()) {
        let resized =
            image::imageops::resize(&img, dw, dh, image::imageops::FilterType::Lanczos3);
        return resized.into_raw();
    }
    src.to_vec()
}
