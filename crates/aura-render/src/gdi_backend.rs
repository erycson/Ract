//! Pure WinAPI (GDI) CPU Render Backend using Microsoft's official `windows` crate.
//!
//! Zero GPU (`wgpu`/`naga`), zero `cosmic-text` — renders directly into a Win32 GDI
//! double-buffered 32bpp DIBSection and presents via `BitBlt`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;

use aura_layout::Color;
use aura_pal::PlatformWindow;
use raw_window_handle::RawWindowHandle;
use windows::Win32::Foundation::{HANDLE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    AddFontMemResourceEx, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    CreateSolidBrush, DeleteDC, DeleteObject, FillRect, GetDC, GetTextFaceW, ReleaseDC,
    RemoveFontMemResourceEx, SelectObject, SetBkMode, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    FF_SWISS, HBITMAP, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, SRCCOPY, TRANSPARENT,
};

use crate::damage::{self, Painter, Plan, Rect};
use crate::gdi_media::{read_kerning, to_colorref, to_wide_z, unit_advances, vertical_metrics};
use crate::kerning::Kerning;
use crate::text_layout::{line_box_px, wrap_lines, AdvanceCache, FaceMetrics};
use crate::{DisplayCommand, TextMeasurer};

/// The em size, in device pixels, that advances are read at. Each glyph advance is then a whole number of design
/// units, so GDI's integer widths lose nothing and the measure scales them to the drawn size.
pub(crate) const DESIGN_PX: i32 = 2048;

/// The sans family the renderer draws with, shared with its measurer. Each change moves `generation` on, so a font cache
/// made before it is dropped.
#[derive(Default)]
struct SansFamily {
    name: String,
    generation: u32,
    /// The kerning of the sans face at each weight, read once and dropped with the fonts.
    kerning: HashMap<u16, Rc<Kerning>>,
    /// The vertical metrics of the sans face at each weight, read once and dropped with the fonts.
    vertical: HashMap<u16, FaceMetrics>,
    /// The advances of each text, read once and dropped with the fonts.
    advances: AdvanceCache,
}

impl SansFamily {
    /// Moves the generation on and drops what was read from the fonts: their kerning, vertical metrics and the advances of their text.
    fn forget_fonts(&mut self) {
        self.generation += 1;
        self.kerning.clear();
        self.vertical.clear();
        self.advances.clear();
    }
}

impl Renderer {
    /// The advances `text_advances` gives for a text drawn on the memory DC, so a draw and a measure share one read.
    pub(crate) fn advances_of(&self, design: HFONT, weight: u16, text: &str, px: f32, kern: &Kerning) -> Rc<[f32]> {
        text_advances(&self.sans, self.mem_dc, design, weight, text, px, kern)
    }
}

/// The advances of `text` at `px` pixels per em, read from the design font `design` at `weight`. Each text is read from GDI
/// once and kept in `sans` until the fonts change, so a measure and the draw of the same text share one read.
fn text_advances(
    sans: &RefCell<SansFamily>,
    dc: HDC,
    design: HFONT,
    weight: u16,
    text: &str,
    px: f32,
    kern: &Kerning,
) -> Rc<[f32]> {
    sans.borrow_mut().advances.get_or_read(weight, px, text, || {
        let units: Vec<u16> = text.encode_utf16().collect();
        unit_advances(dc, design, &units, px, kern)
    })
}

pub struct Renderer {
    hwnd: HWND,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) scale_factor: f32,
    /// Mirrors `scale_factor` for the measurer, which outlives any borrow of the renderer.
    scale: Rc<Cell<f32>>,
    pub(crate) mem_dc: HDC,
    dib: HBITMAP,
    pub(crate) bits: *mut u8,
    sans: Rc<RefCell<SansFamily>>,
    font_handles: Vec<HANDLE>,
    font_cache: HashMap<(i32, u16, bool, bool, bool), HFONT>,
    image_cache: HashMap<(u64, u32, u32), Vec<u8>>,
    /// The clear colour and command list of the frame the back buffer holds, which the next present diffs against. None
    /// when the back buffer holds nothing that can be diffed, so the next frame is painted whole.
    drawn: Option<(Color, Vec<DisplayCommand>)>,
}

impl Renderer {
    pub fn new<W: PlatformWindow>(window: &W) -> Result<Self, String> {
        let hwnd = match window
            .window_handle()
            .map_err(|e| format!("window_handle error: {e}"))?
            .as_raw()
        {
            RawWindowHandle::Win32(h) => HWND(h.hwnd.get() as *mut c_void),
            _ => return Err("Win32 GDI backend requires a Win32 window".to_string()),
        };

        let (w, h) = window.inner_size();
        let mut r = Self::bare(hwnd, window.scale_factor());
        r.recreate_backbuffer(w.max(1), h.max(1));
        Ok(r)
    }

    /// A renderer with no window, for text alone. Its back buffer is one pixel, and nothing is presented to it.
    pub fn headless(scale_factor: f32) -> Self {
        let mut r = Self::bare(HWND::default(), scale_factor);
        r.recreate_backbuffer(1, 1);
        r
    }

    fn bare(hwnd: HWND, scale_factor: f32) -> Self {
        Self {
            hwnd,
            width: 0,
            height: 0,
            scale_factor,
            scale: Rc::new(Cell::new(scale_factor)),
            mem_dc: HDC::default(),
            dib: HBITMAP::default(),
            bits: std::ptr::null_mut(),
            sans: Rc::new(RefCell::new(SansFamily { name: "Segoe UI".to_string(), ..Default::default() })),
            font_handles: Vec::new(),
            font_cache: HashMap::new(),
            image_cache: HashMap::new(),
            drawn: None,
        }
    }

    pub fn register_font_bytes(&mut self, data: Vec<u8>) {
        let Some(mut ttf) = crate::decode_font_bytes(data) else {
            return;
        };
        crate::use_typographic_family(&mut ttf);
        unsafe {
            let mut count = 0u32;
            let handle = AddFontMemResourceEx(
                ttf.as_ptr() as *const c_void,
                ttf.len() as u32,
                None,
                &mut count,
            );
            if !handle.is_invalid() {
                self.font_handles.push(handle);
                // A font cached before this face existed may have been a fallback, so every cache starts over.
                self.drop_fonts();
            }
        }
    }

    pub fn set_sans_serif_family(&mut self, family: &str) {
        // As a browser walks a font-family list, the first family this system has wins: Bruno's list opens with
        // -apple-system, which Windows lacks, and GDI would substitute a font of its own choosing for it.
        // A variable font may register under its full name ("Inter Variable") or its family alone, so both are tried.
        let chosen = family
            .split(',')
            .map(|p| p.trim().trim_matches(|c| c == '"' || c == '\''))
            .flat_map(|p| [p, p.trim_end_matches("Variable").trim()])
            .find(|p| !p.is_empty() && has_family(self.mem_dc, p))
            .unwrap_or("");
        if std::env::var_os("RACT_DEBUG").is_some() {
            eprintln!("[RACT_DEBUG][FONT] sans family list '{family}' -> '{chosen}'");
        }
        if !chosen.is_empty() && self.sans.borrow().name != chosen {
            self.sans.borrow_mut().name = chosen.to_string();
            self.drop_fonts();
        }
    }

    /// Deletes every cached font and moves the generation on, so the measurer drops its own fonts too.
    fn drop_fonts(&mut self) {
        self.drawn = None;
        self.sans.borrow_mut().forget_fonts();
        unsafe {
            for (_, hf) in self.font_cache.drain() {
                let _ = DeleteObject(HGDIOBJ(hf.0));
            }
        }
    }

    fn recreate_backbuffer(&mut self, w: u32, h: u32) {
        self.drawn = None;
        unsafe {
            if !self.dib.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.dib.0));
                self.dib = HBITMAP::default();
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
                self.mem_dc = HDC::default();
            }
            let screen_dc = GetDC(self.hwnd);
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .unwrap_or_default();
            if !dib.is_invalid() {
                SelectObject(mem_dc, HGDIOBJ(dib.0));
            }
            let _ = ReleaseDC(self.hwnd, screen_dc);
            self.mem_dc = mem_dc;
            self.dib = dib;
            self.bits = bits as *mut u8;
            self.width = w;
            self.height = h;
        }
    }

    pub fn resize(&mut self, width: u32, height: u32, scale_factor: f32) {
        if width == 0 || height == 0 {
            return;
        }
        if scale_factor != self.scale_factor {
            // Every size in the frame changes with the scale, so nothing drawn can be diffed.
            self.drawn = None;
        }
        self.scale_factor = scale_factor;
        self.scale.set(scale_factor);
        if width != self.width || height != self.height {
            self.recreate_backbuffer(width, height);
        }
    }

    pub(crate) fn get_or_create_font(&mut self, font_size: f32, font_weight: u16, italic: bool, underline: bool, strikeout: bool) -> HFONT {
        let font_h = -(font_size * self.scale_factor).round() as i32;
        self.font_at(font_h, font_weight, italic, underline, strikeout)
    }

    /// The sans font at `font_h` pixels (negative, GDI's character height), cached by its style.
    pub(crate) fn font_at(&mut self, font_h: i32, font_weight: u16, italic: bool, underline: bool, strikeout: bool) -> HFONT {
        if let Some(&hf) = self.font_cache.get(&(font_h, font_weight, italic, underline, strikeout)) {
            return hf;
        }
        let hf = create_font(&self.sans.borrow().name, font_h, font_weight, italic, underline, strikeout);
        self.font_cache.insert((font_h, font_weight, italic, underline, strikeout), hf);
        hf
    }

    pub fn measure_text(
        &mut self,
        text: &str,
        font_size: f32,
        font_weight: u16,
        line_height_ratio: f32,
        letter_spacing: f32,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        let design = self.font_at(-DESIGN_PX, font_weight, false, false, false);
        let kern = self.kerning(font_weight);
        measure_drawn_text(
            &self.sans,
            self.mem_dc,
            design,
            font_weight,
            self.scale_factor,
            text,
            font_size,
            line_height_ratio,
            letter_spacing,
            max_width,
            &kern,
        )
    }

    /// The kerning of the sans face at `weight`, the face the design font at that weight selects.
    pub(crate) fn kerning(&mut self, weight: u16) -> Rc<Kerning> {
        let design = self.font_at(-DESIGN_PX, weight, false, false, false);
        kerning_at(&self.sans, self.mem_dc, design, weight)
    }

    /// The vertical metrics of the sans face at `weight`, the face the design font at that weight selects.
    pub(crate) fn vertical(&mut self, weight: u16) -> FaceMetrics {
        let design = self.font_at(-DESIGN_PX, weight, false, false, false);
        vertical_at(&self.sans, self.mem_dc, design, weight)
    }

    /// A text measure for the engine's synchronous layouts. It owns a memory DC and font cache, so it
    /// never borrows the renderer. It shares the sans family and its generation, so a font change reaches its cache
    /// too; DPI changes reach it through the shared scale cell.
    pub fn measurer(&self) -> TextMeasurer {
        let mut text = GdiText {
            dc: unsafe { CreateCompatibleDC(None) },
            fonts: HashMap::new(),
            sans: Rc::clone(&self.sans),
            generation: self.sans.borrow().generation,
            scale: Rc::clone(&self.scale),
        };
        Box::new(move |t, fs, fw, lh, ls, mw| text.measure(t, fs, fw, lh, ls, mw))
    }

    /// Paints `commands` whole, into the back buffer and onto the window.
    pub fn render(&mut self, commands: &[DisplayCommand], clear_color: Color) {
        let window = self.window_rect();
        self.render_internal(commands, clear_color, window, window, None);
        self.remember(commands, clear_color);
    }

    pub fn render_and_save_png(&mut self, commands: &[DisplayCommand], clear_color: Color, path: &str) {
        let window = self.window_rect();
        self.render_internal(commands, clear_color, window, window, Some(path));
        self.remember(commands, clear_color);
    }

    /// Paints `commands` onto the window, repainting only the pixels that differ from the frame last painted. Then copies
    /// to the window the repainted pixels and `invalid`, the area the system asks to repaint (None: the whole window).
    /// The window shows what a full repaint gives: every pixel that changed is in the region repainted.
    pub fn present(&mut self, commands: &[DisplayCommand], clear_color: Color, invalid: Option<Rect>) {
        let window = self.window_rect();
        let drawn = self.drawn.take();
        let plan = match &drawn {
            // A new clear colour changes the pixels the commands leave bare, which the plan does not look at.
            Some((clear, last)) if *clear == clear_color => damage::plan(last, commands, window, self.scale_factor, self),
            _ => Plan::Full,
        };
        let region = match plan {
            Plan::Unchanged => Rect::default(),
            Plan::Region(region) => region,
            Plan::Full => window,
        };
        let present = match invalid {
            Some(area) => region.union(area).intersect(window),
            None => window,
        };
        match plan {
            Plan::Unchanged => self.blit(present),
            Plan::Region(_) | Plan::Full => self.render_internal(commands, clear_color, region, present, None),
        }
        self.remember(commands, clear_color);
    }

    fn window_rect(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    /// Keeps `commands` as the frame the back buffer now holds, for the next present to diff against.
    fn remember(&mut self, commands: &[DisplayCommand], clear_color: Color) {
        if !self.mem_dc.is_invalid() && !self.bits.is_null() {
            self.drawn = Some((clear_color, commands.to_vec()));
        }
    }

    /// Copies `area` of the back buffer to the window. An empty area copies nothing.
    fn blit(&self, area: Rect) {
        if area.is_empty() || self.mem_dc.is_invalid() {
            return;
        }
        let blit_start = std::time::Instant::now();
        unsafe {
            let screen_dc = GetDC(self.hwnd);
            let _ = BitBlt(
                screen_dc,
                area.x0,
                area.y0,
                area.x1 - area.x0,
                area.y1 - area.y0,
                self.mem_dc,
                area.x0,
                area.y0,
                SRCCOPY,
            );
            let _ = ReleaseDC(self.hwnd, screen_dc);
        }
        crate::perf::note_ms("blit_ms", blit_start);
    }

    fn current_clip(&self, clip_stack: &[RECT]) -> RECT {
        clip_stack.last().copied().unwrap_or(RECT {
            left: 0,
            top: 0,
            right: self.width as i32,
            bottom: self.height as i32,
        })
    }

    /// Paints `commands` into the back buffer over `region`, the whole window for a full repaint, then copies `present` to
    /// the window. A screenshot saves the back buffer instead and copies nothing.
    fn render_internal(
        &mut self,
        commands: &[DisplayCommand],
        clear_color: Color,
        region: Rect,
        present: Rect,
        screenshot_path: Option<&str>,
    ) {
        if self.mem_dc.is_invalid() || self.bits.is_null() {
            return;
        }

        let raster_start = std::time::Instant::now();
        let s = self.scale_factor;
        let window = self.window_rect();
        let region = region.intersect(window);
        // A region short of the window skips the commands that cannot reach it. A full repaint paints every command.
        let cull = region != window;
        let fill = to_win(region);
        let mut clip_stack: Vec<RECT> = Vec::new();
        let mut rounded_stack: Vec<Option<(f32, f32, f32, f32, f32)>> = Vec::new();

        unsafe {
            let bg_brush = CreateSolidBrush(to_colorref(clear_color));
            FillRect(self.mem_dc, &fill, bg_brush);
            let _ = DeleteObject(HGDIOBJ(bg_brush.0));
            SetBkMode(self.mem_dc, TRANSPARENT);

            // Each command kind's share of the raster, for RACT_PERF; read only when it is on.
            let timed = crate::perf::enabled();
            let (mut quad_ms, mut text_ms, mut image_ms) = (0.0f64, 0.0f64, 0.0f64);
            for cmd in commands {
                let cmd_start = timed.then(std::time::Instant::now);
                let clip_command = matches!(cmd, DisplayCommand::PushClip(_) | DisplayCommand::PushRoundedClip(..) | DisplayCommand::PopClip);
                if cull && !clip_command {
                    let top = from_win(self.current_clip(&clip_stack));
                    if self.paint_reach(cmd, top).is_some_and(|reach| !reach.overlaps(region)) {
                        continue;
                    }
                }
                match cmd {
                    DisplayCommand::PushClip(crect) | DisplayCommand::PushRoundedClip(crect, _) => {
                        let prev = self.current_clip(&clip_stack);
                        let nr = RECT {
                            left: ((crect.x * s).floor() as i32).max(prev.left),
                            top: ((crect.y * s).floor() as i32).max(prev.top),
                            right: (((crect.x + crect.width) * s).ceil() as i32).min(prev.right),
                            bottom: (((crect.y + crect.height) * s).ceil() as i32).min(prev.bottom),
                        };
                        clip_stack.push(nr);
                        if let DisplayCommand::PushRoundedClip(_, rad) = cmd {
                            let rhw = crect.width * s * 0.5;
                            let rhh = crect.height * s * 0.5;
                            rounded_stack.push(Some((
                                crect.x * s + rhw,
                                crect.y * s + rhh,
                                rhw,
                                rhh,
                                *rad * s,
                            )));
                        } else {
                            rounded_stack.push(rounded_stack.last().copied().flatten());
                        }
                    }
                    DisplayCommand::PopClip => {
                        clip_stack.pop();
                        rounded_stack.pop();
                    }
                    // A hover, select or pointer marker is for the remote client's mirror; nothing is drawn for it here.
                    DisplayCommand::Hover(_) | DisplayCommand::Select(_) | DisplayCommand::Pointer(_) | DisplayCommand::Scroll(_) => {}
                    DisplayCommand::Quad { rect, style } => {
                        let clip = clip_within(self.current_clip(&clip_stack), fill);
                        let rclip = rounded_stack.last().copied().flatten();
                        // The blur reads what is painted under the box, so it runs before the box, its shadow and its fill.
                        if style.backdrop_blur > 0.0 {
                            self.draw_backdrop_blur(rect, style, clip);
                        }
                        for shadow in style.shadows_in_paint_order() {
                            self.draw_shadow(rect, style, shadow, clip, rclip);
                        }
                        self.draw_quad(rect, style, clip, rclip);
                    }
                    DisplayCommand::Text { rect, text, font_size, font_weight, rotation, italic, underline, strikeout, line_height, letter_spacing, color, align } => {
                        let clip = clip_within(self.current_clip(&clip_stack), fill);
                        self.draw_text_gdi(rect, text, *font_size, *font_weight, *rotation, *italic, *underline, *strikeout, *line_height, *letter_spacing, *color, *align, clip);
                    }
                    DisplayCommand::Image {
                        rect,
                        key,
                        rgba,
                        width,
                        height,
                        border_radius,
                        opacity,
                        ..
                    } => {
                        if !crate::holds_pixels(*width, *height, rgba) {
                            continue;
                        }
                        let clip = clip_within(self.current_clip(&clip_stack), fill);
                        let level = crate::mip_level(*width, *height, rect.width * s, rect.height * s);
                        // Levels built ahead, on another thread, are drawn as they are.
                        let ahead = (level > 0).then(|| crate::prepared::prepared(rgba, *width, *height)).flatten();
                        if level == 0 {
                            self.blit_rgba_scaled(rect, rgba, *width, *height, *border_radius, *opacity, clip);
                        } else if let Some(mip) = ahead.as_ref().and_then(|mips| mips.level(level)) {
                            self.blit_rgba_scaled(rect, mip, *width >> level, *height >> level, *border_radius, *opacity, clip);
                        } else {
                            // Built once per bitmap and level; the sampling to the destination size is the blit's.
                            let (mw, mh) = (*width >> level, *height >> level);
                            let ck = (*key, mw, mh);
                            if !self.image_cache.contains_key(&ck) {
                                if self.image_cache.len() >= 64 {
                                    self.image_cache.clear();
                                }
                                let mut mip = crate::halve_rgba(rgba, *width, *height);
                                for _ in 1..level {
                                    mip = crate::halve_rgba(&mip.0, mip.1, mip.2);
                                }
                                self.image_cache.insert(ck, mip.0);
                            }
                            if let Some(mip) = self.image_cache.get(&ck) {
                                self.blit_rgba_scaled(rect, mip, mw, mh, *border_radius, *opacity, clip);
                            }
                        }
                    }
                }
                if let Some(start) = cmd_start {
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    match cmd {
                        DisplayCommand::Quad { .. } => quad_ms += ms,
                        DisplayCommand::Text { .. } => text_ms += ms,
                        DisplayCommand::Image { .. } => image_ms += ms,
                        _ => {}
                    }
                }
            }
            if timed {
                crate::perf::note("quad_ms", format_args!("{quad_ms:.2}"));
                crate::perf::note("text_ms", format_args!("{text_ms:.2}"));
                crate::perf::note("image_ms", format_args!("{image_ms:.2}"));
            }

            // The commands wrote colour; the back buffer's alpha is opaque over the region, as over the whole window.
            let total = (self.width * self.height) as usize;
            if !region.is_empty() {
                let stride = self.width as usize;
                let buf_u32 = std::slice::from_raw_parts_mut(self.bits as *mut u32, total);
                for y in region.y0..region.y1 {
                    let row = y as usize * stride + region.x0 as usize;
                    for px in &mut buf_u32[row..row + (region.x1 - region.x0) as usize] {
                        *px |= 0xFF00_0000;
                    }
                }
            }

            crate::perf::note_ms("raster_ms", raster_start);
            crate::perf::note("repaint", if region == window { "full" } else { "region" });
            crate::perf::note("repaint_px", region.area());
            if let Some(out_path) = screenshot_path {
                self.save_dib_png(out_path, total);
                return;
            }
        }
        self.blit(present);
    }
}

/// `top` cut to `region`: the clip a draw paints under when only `region` is repainted.
fn clip_within(top: RECT, region: RECT) -> RECT {
    RECT {
        left: top.left.max(region.left),
        top: top.top.max(region.top),
        right: top.right.min(region.right),
        bottom: top.bottom.min(region.bottom),
    }
}

fn to_win(r: Rect) -> RECT {
    RECT { left: r.x0, top: r.y0, right: r.x1, bottom: r.y1 }
}

fn from_win(r: RECT) -> Rect {
    Rect::new(r.left, r.top, r.right, r.bottom)
}

/// The fonts and text measure of a `Renderer`, with no window. A headless session lays text out with it.
pub struct TextFonts {
    renderer: Renderer,
}

impl TextFonts {
    pub fn new() -> Self {
        Self { renderer: Renderer::headless(1.0) }
    }

    /// Sets the scale the measure works at. GDI picks its pixel font size from the scale, so the measure follows it.
    pub fn set_scale(&mut self, scale: f32) {
        let (width, height) = (self.renderer.width, self.renderer.height);
        self.renderer.resize(width, height, scale);
    }

    pub fn register_font_bytes(&mut self, data: Vec<u8>) {
        self.renderer.register_font_bytes(data);
    }

    pub fn set_sans_serif_family(&mut self, family: &str) {
        self.renderer.set_sans_serif_family(family);
    }

    pub fn measure_text(
        &mut self,
        text: &str,
        font_size: f32,
        font_weight: u16,
        line_height_ratio: f32,
        letter_spacing: f32,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        self.renderer.measure_text(text, font_size, font_weight, line_height_ratio, letter_spacing, max_width)
    }

    pub fn measurer(&self) -> TextMeasurer {
        self.renderer.measurer()
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            for (_, hf) in self.font_cache.drain() {
                let _ = DeleteObject(HGDIOBJ(hf.0));
            }
            for h in self.font_handles.drain(..) {
                let _ = RemoveFontMemResourceEx(h);
            }
            if !self.dib.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.dib.0));
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

/// Whether GDI has `family`, installed or registered from an app's @font-face: the face it selects for the name is
/// that family, not a substitute. A generic name such as sans-serif is no family, so it is false.
fn has_family(dc: HDC, family: &str) -> bool {
    let font = create_face(family, -16, 400, false, false, false);
    let mut face = [0u16; 64];
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        GetTextFaceW(dc, Some(&mut face));
        SelectObject(dc, previous);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
    let end = face.iter().position(|&c| c == 0).unwrap_or(face.len());
    let selected = String::from_utf16_lossy(&face[..end]);
    if std::env::var_os("RACT_DEBUG").is_some() {
        eprintln!("[RACT_DEBUG][FONT] GDI selects '{selected}' for '{family}'");
    }
    selected.eq_ignore_ascii_case(family)
}

/// The GDI family and weight that draw amily at weight. Windows registers some weights of a system font as
/// families of their own, as "Segoe UI Semibold", and asked for "Segoe UI" at 600 GDI picks the bold face instead,
/// which is wider than the browser's semibold. Those weights take their own family at the regular weight.
fn weight_face(family: &str, weight: u16) -> (String, u16) {
    thread_local! {
        static FACES: RefCell<HashMap<(String, u16), (String, u16)>> = RefCell::new(HashMap::new());
    }
    let suffix = match weight {
        300 => "Light",
        350 => "Semilight",
        600 => "Semibold",
        900 => "Black",
        _ => return (family.to_string(), weight),
    };
    FACES.with(|faces| {
        faces
            .borrow_mut()
            .entry((family.to_string(), weight))
            .or_insert_with(|| {
                let named = format!("{family} {suffix}");
                let found = unsafe {
                    let dc = CreateCompatibleDC(None);
                    let found = has_family(dc, &named);
                    let _ = DeleteDC(dc);
                    found
                };
                if found { (named, 400) } else { (family.to_string(), weight) }
            })
            .clone()
    })
}

/// Creates the sans font at a pixel height, the same font the renderer draws with.
fn create_font(family: &str, font_h: i32, weight: u16, italic: bool, underline: bool, strikeout: bool) -> HFONT {
    let (family, weight) = weight_face(family, weight);
    create_face(&family, font_h, weight, italic, underline, strikeout)
}

/// Creates the GDI font named amily as it is, with no weight mapping.
fn create_face(family: &str, font_h: i32, weight: u16, italic: bool, underline: bool, strikeout: bool) -> HFONT {
    let face = to_wide_z(family);
    unsafe {
        CreateFontW(
            font_h,
            0,
            0,
            0,
            weight as i32,
            u32::from(italic),
            u32::from(underline),
            u32::from(strikeout),
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            windows::core::PCWSTR(face.as_ptr()),
        )
    }
}

/// The kerning of the sans face at `weight`, read once from `design` on `dc` and kept in `sans` until the fonts change.
fn kerning_at(sans: &RefCell<SansFamily>, dc: HDC, design: HFONT, weight: u16) -> Rc<Kerning> {
    let mut family = sans.borrow_mut();
    Rc::clone(family.kerning.entry(weight).or_insert_with(|| Rc::new(read_kerning(dc, design))))
}

/// The vertical metrics of the sans face at `weight`, read once from `design` on `dc` and kept in `sans` until the fonts change.
/// A face whose tables GDI gives no way to read gets the metrics a draw has always fallen back to.
fn vertical_at(sans: &RefCell<SansFamily>, dc: HDC, design: HFONT, weight: u16) -> FaceMetrics {
    let mut family = sans.borrow_mut();
    *family.vertical.entry(weight).or_insert_with(|| {
        let metrics = unsafe {
            let old = SelectObject(dc, HGDIOBJ(design.0));
            let metrics = vertical_metrics(dc);
            SelectObject(dc, old);
            metrics
        };
        metrics.unwrap_or(FaceMetrics { ascent: 0.8, descent: 0.2, line_gap: 0.0 })
    })
}

/// Measures `text` in the design font `design` on `dc`, at `scale` device pixels per CSS pixel. The advances, kerning,
/// letter spacing and wrap are those `draw_text_gdi` uses, so the measured lines are the drawn ones. Returns CSS pixels.
#[allow(clippy::too_many_arguments)]
fn measure_drawn_text(
    sans: &RefCell<SansFamily>,
    dc: HDC,
    design: HFONT,
    weight: u16,
    scale: f32,
    text: &str,
    font_size: f32,
    line_height_ratio: f32,
    letter_spacing: f32,
    max_width: Option<f32>,
    kern: &Kerning,
) -> (f32, f32) {
    let face = vertical_at(sans, dc, design, weight);
    let min_lh = line_box_px(font_size, line_height_ratio, face);
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut advances = text_advances(sans, dc, design, weight, text, font_size * scale, kern).to_vec();
    for advance in &mut advances {
        *advance += letter_spacing * scale;
    }
    let lines = wrap_lines(&units, &advances, max_width.map(|mw| mw * scale));
    let width = lines.iter().fold(0.0f32, |w, line| w.max(line.width));
    (width / scale, crate::text_layout::snap_to_layout_unit(lines.len() as f32 * min_lh).ceil())
}

/// The measurer's own DC and fonts, which `Renderer::measurer` hands to the engine.
struct GdiText {
    dc: HDC,
    /// The design font per weight, which is all a measure needs.
    fonts: HashMap<u16, HFONT>,
    sans: Rc<RefCell<SansFamily>>,
    /// The generation `fonts` were made at. A different one means the sans family or a face changed.
    generation: u32,
    scale: Rc<Cell<f32>>,
}

impl GdiText {
    fn measure(&mut self, text: &str, font_size: f32, font_weight: u16, line_height_ratio: f32, letter_spacing: f32, max_width: Option<f32>) -> (f32, f32) {
        let scale = self.scale.get();
        let generation = self.sans.borrow().generation;
        if generation != self.generation {
            unsafe {
                for (_, hf) in self.fonts.drain() {
                    let _ = DeleteObject(HGDIOBJ(hf.0));
                }
            }
            self.generation = generation;
        }
        if !self.fonts.contains_key(&font_weight) {
            let font = create_font(&self.sans.borrow().name, -DESIGN_PX, font_weight, false, false, false);
            self.fonts.insert(font_weight, font);
        }
        let design = self.fonts[&font_weight];
        let kern = kerning_at(&self.sans, self.dc, design, font_weight);
        measure_drawn_text(
            &self.sans,
            self.dc,
            design,
            font_weight,
            scale,
            text,
            font_size,
            line_height_ratio,
            letter_spacing,
            max_width,
            &kern,
        )
    }
}

impl Drop for GdiText {
    fn drop(&mut self) {
        unsafe {
            for (_, hf) in self.fonts.drain() {
                let _ = DeleteObject(HGDIOBJ(hf.0));
            }
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

#[cfg(test)]
mod prepared_tests {
    use std::sync::Arc;

    use aura_layout::ComputedRect;

    use super::*;

    /// The back buffer after painting `rgba` at `side`x`side`.
    fn painted(rgba: &Arc<Vec<u8>>, width: u32, height: u32, rect: ComputedRect) -> Vec<u8> {
        let mut renderer = Renderer::headless(1.0);
        renderer.resize(128, 128, 1.0);
        let image = DisplayCommand::Image { rect, key: 1, rgba: Arc::clone(rgba), width, height, border_radius: 4.0, opacity: 0.8, file: None };
        renderer.render(&[image], Color::WHITE);
        unsafe { std::slice::from_raw_parts(renderer.bits, 128 * 128 * 4).to_vec() }
    }

    #[test]
    fn levels_built_ahead_paint_the_same_bytes_as_levels_built_when_drawn() {
        // Odd sides, and alpha, so that the three-texel and premultiplied paths are taken.
        let (width, height) = (701u32, 503u32);
        let pixels: Vec<u8> = (0..width * height).flat_map(|i| [i as u8, (i / 7) as u8, (i / 701) as u8, (i % 256) as u8]).collect();
        for side in [100.0, 40.0, 3.0] {
            let rect = ComputedRect { x: 1.5, y: 2.0, width: side, height: side * 0.7 };
            let drawn = Arc::new(pixels.clone());
            let ahead = Arc::new(pixels.clone());
            let mips = crate::prepare_image(width, height, &ahead).expect("a picture large enough to prepare");
            crate::attach_prepared(&ahead, Arc::new(mips));
            assert!(crate::prepared::prepared(&ahead, width, height).is_some());
            assert!(painted(&drawn, width, height, rect) == painted(&ahead, width, height, rect), "at {side}");
        }
    }

    #[test]
    fn small_pictures_are_not_prepared_and_levels_go_with_their_pixels() {
        assert!(crate::prepare_image(256, 256, &vec![0; 256 * 256 * 4]).is_none());
        assert!(crate::prepare_image(400, 400, &[0; 4]).is_none());
        let pixels = Arc::new(vec![0; 400 * 400 * 4]);
        let mips = Arc::new(crate::prepare_image(400, 400, &pixels).unwrap());
        crate::attach_prepared(&pixels, Arc::clone(&mips));
        drop(pixels);
        crate::release_prepared();
        assert_eq!(Arc::strong_count(&mips), 1);
    }
}
