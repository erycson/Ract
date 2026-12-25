//! Win32 event loop runner, layout pass orchestration, and screenshot harness.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use aura_layout::{Color, ComputedRect, Style, Val};
use aura_pal::{Backdrop, ElementState, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use aura_render::select::Outcome;
use aura_render::{DisplayCommand, Renderer, TextFonts, TextMeasurer};
use taffy::compute_leaf_layout;
use taffy::prelude::*;

use crate::element::Element;
use crate::scrolling::{self, ScrollRequest};
use crate::events::{HitTarget, InteractionState, ScrollOffsets, ScrollTarget, TextInputTarget};
use crate::hooks::HookContext;
use crate::inline::{layout_paragraph, Measure, WrapMode};
use crate::calc_tree::{calc_value, CalcTree, Tags};
use crate::layout_tree::{assign_calc, build_taffy_node, built_style, BuiltKind, BuiltNode, TextMeasure};
use crate::paint::{content_bottom, deliver_boxes, find_hit_by_label, paint_root, CollectCtx, Layers};
use crate::retained;

pub fn run_app<F>(config: WindowConfig, root_component: F) -> Result<(), String>
where
    F: FnMut(&mut HookContext) -> Element + 'static,
{
    run_app_with_tick(config, || false, root_component)
}

pub fn run_app_with_tick<T, F>(
    config: WindowConfig,
    on_tick: T,
    mut root_component: F,
) -> Result<(), String>
where
    T: FnMut() -> bool + 'static,
    F: FnMut(&mut HookContext) -> Element + 'static,
{
    run_app_with_viewport(config, on_tick, || false, move |cx, _, _, _| root_component(cx), |_, _, _| {})
}

/// A font file an app's @font-face loaded: its bytes, and the file in the app's folder they came from, if any. A font
/// embedded in the sheet as a data: URL has no file.
#[derive(Debug, Clone)]
pub struct FontFile {
    pub file: Option<aura_render::AssetFile>,
    pub data: Vec<u8>,
}

/// Fonts an app finds while it renders, for the window to register before that frame lays out. The app fills it from
/// inside `root_component`, and the window takes it right after.
#[derive(Default)]
pub struct FontInbox {
    /// Font files to register, in order.
    pub faces: Vec<FontFile>,
    /// The sans family to draw with from now on.
    pub sans_family: Option<String>,
}

/// The most frames drawn before an input runs on them (see `FrameState::settle`). One is enough unless an effect of the
/// render sets state, which asks for another. An app whose every render asks for the next would never be done.
const SETTLE_DRAWS: usize = 4;

/// `is_stale` says whether the app's state is ahead of its last render, for an app that keeps state outside the hooks.
///
/// `on_measurer` receives the window's text measure, scroll offsets and font inbox once the renderer exists, before the
/// first frame.
pub fn run_app_with_viewport<T, S, F, M>(
    config: WindowConfig,
    mut on_tick: T,
    mut is_stale: S,
    mut root_component: F,
    on_measurer: M,
) -> Result<(), String>
where
    T: FnMut() -> bool + 'static,
    S: FnMut() -> bool + 'static,
    F: FnMut(&mut HookContext, f64, f64, f64) -> Element + 'static,
    M: FnOnce(TextMeasurer, ScrollOffsets, Rc<RefCell<FontInbox>>) + 'static,
{
    #[cfg(feature = "backend-win32-gdi")]
    let config = {
        let mut c = config;
        // GDI BitBlt requires a redirection bitmap, which WS_EX_NOREDIRECTIONBITMAP disables.
        c.backdrop = aura_pal::Backdrop::None;
        c
    };
    let backdrop = config.backdrop;
    let custom_fonts = config.custom_fonts.clone();
    let sans_serif_family = config.sans_serif_family.clone();
    #[cfg(target_os = "windows")]
    use aura_pal_win32::run_event_loop;
    #[cfg(not(target_os = "windows"))]
    use aura_pal_desktop::run_event_loop;
    run_event_loop(config, move |window| {
        let mut renderer = Renderer::new(window).expect("Failed to initialize Renderer");
        crate::perf::milestone("renderer");
        for data in &custom_fonts {
            renderer.register_font_bytes(data.clone());
        }
        if let Some(ref fam) = sans_serif_family {
            renderer.set_sans_serif_family(fam);
        }
        let mut frame = FrameState::new();
        on_measurer(renderer.measurer(), Rc::clone(&frame.interaction.scroll_offsets), Rc::clone(&frame.fonts));
        #[cfg(target_os = "windows")]
        let hwnd = window.inner_hwnd();
        let mut scale = window.scale_factor();
        let mut win_size = window.inner_size();
        let mut start_time: Option<std::time::Instant> = None;
        let mut script_step: usize = 0;
        let mut last_step_time: Option<std::time::Instant> = None;
        // The event that asked for the next frame, for the RACT_PERF frame line.
        let mut pending_reason: &'static str = "start";
        let mut first_paint_seen = false;

        Box::new(move |event| {
            let mut needs_redraw = false;
            let mut reason = event_reason(&event);
            // Input is timed for RACT_PERF: the handlers it runs (clicks, keys) are JS, and their cost shows here.
            let input_start = std::time::Instant::now();
            let is_input = !matches!(event, WindowEvent::RedrawRequested | WindowEvent::Tick);
            // Pointer, wheel, text and key input runs against the last frame's targets. A hover or scroll names the area it changed.
            // The window is not painted between two of them, so the closures are first made those of the app as it is now.
            let settled = start_time.is_some()
                && frame.settle(&event, &mut is_stale, &mut root_component, &mut renderer, win_size, scale);
            let (input_redraw, hint) = frame.input(&event);
            needs_redraw |= input_redraw || settled;
            let hint = if settled { None } else { hint };
            match event {
                WindowEvent::Resized {
                    width,
                    height,
                    scale_factor,
                } => {
                    win_size = (width, height);
                    scale = scale_factor;
                    renderer.resize(width, height, scale_factor);
                    needs_redraw = true;
                }
                WindowEvent::DpiChanged { scale_factor } => {
                    scale = scale_factor;
                    renderer.resize(win_size.0, win_size.1, scale_factor);
                    needs_redraw = true;
                }
                WindowEvent::Tick => {
                    let tick_start = std::time::Instant::now();
                    if on_tick() {
                        needs_redraw = true;
                        crate::perf::note_ms("tick_ms", tick_start);
                    }
                    let shot_ms = std::env::var("RACT_SCREENSHOT_MS")
                        .ok()
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(1000);
                    if (std::env::var_os("RACT_SCREENSHOT").is_some()
                        || std::env::var_os("RACT_SCREENSHOT_DIR").is_some())
                        && start_time.map(|t| t.elapsed() >= std::time::Duration::from_millis(shot_ms)).unwrap_or(false)
                    {
                        needs_redraw = true;
                    }
                }
                WindowEvent::RedrawRequested => {
                    let frame_start = std::time::Instant::now();
                    let frame_reason = std::mem::replace(&mut pending_reason, "paint");
                    if start_time.is_none() {
                        let now = std::time::Instant::now();
                        start_time = Some(now);
                        last_step_time = Some(now);
                    }
                    let (commands, refocus) = frame.draw(&mut root_component, &mut renderer, win_size, scale);
                    if refocus {
                        reason = "focus";
                    }
                    needs_redraw |= refocus;
                    let clear = if backdrop == Backdrop::None {
                        Color::WHITE
                    } else {
                        Color::rgba(15, 17, 26, 0.72)
                    };
                    let draw_start = std::time::Instant::now();
                    if render_or_screenshot(
                        &mut renderer,
                        &commands,
                        frame.hits(),
                        clear,
                        start_time.unwrap_or_else(std::time::Instant::now),
                        &mut script_step,
                        last_step_time.get_or_insert_with(std::time::Instant::now),
                        invalid_area(),
                    ) {
                        needs_redraw = true;
                    }
                    crate::perf::note_ms("draw_ms", draw_start);
                    if !first_paint_seen && !commands.is_empty() {
                        first_paint_seen = true;
                        crate::perf::milestone("first_paint");
                    }
                    crate::perf::end_frame(frame_reason, frame_start);
                }
                _ => {}
            }

            if is_input {
                crate::perf::note_ms("input_ms", input_start);
                if crate::perf::enabled() {
                    eprintln!("[perf] input kind={reason} redraw={}", u8::from(needs_redraw));
                }
            }
            if needs_redraw || frame.dirty.get() {
                pending_reason = if needs_redraw { reason } else { "dirty" };
                #[cfg(target_os = "windows")]
                unsafe {
                    // A hover or scroll that changed only its own box repaints that box. Anything else repaints the window.
                    let area = match hint {
                        Some(rect) if !frame.dirty.get() => Some(device_rect(rect, scale)),
                        _ => None,
                    };
                    let area_ptr = area.as_ref().map(|r| r as *const windows::Win32::Foundation::RECT);
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, area_ptr, false);
                }
                #[cfg(not(target_os = "windows"))]
                aura_pal_desktop::request_redraw_current();
            }
        })
    })
}

/// The text a frame draws with: the fonts a render brings, and the measure layout runs with. A window's `Renderer` and a
/// headless session's `TextFonts` both give it, so a frame lays out the same with either.
pub trait FrameText {
    fn load_font(&mut self, font: FontFile);
    fn use_sans_family(&mut self, family: &str);
    fn measure(&mut self, text: &str, font_size: f32, font_weight: u16, line_height_ratio: f32, letter_spacing: f32, max_width: Option<f32>) -> (f32, f32);
}

impl FrameText for Renderer {
    fn load_font(&mut self, font: FontFile) {
        self.register_font_bytes(font.data);
    }

    fn use_sans_family(&mut self, family: &str) {
        self.set_sans_serif_family(family);
    }

    fn measure(&mut self, text: &str, font_size: f32, font_weight: u16, line_height_ratio: f32, letter_spacing: f32, max_width: Option<f32>) -> (f32, f32) {
        self.measure_text(text, font_size, font_weight, line_height_ratio, letter_spacing, max_width)
    }
}

impl FrameText for TextFonts {
    fn load_font(&mut self, font: FontFile) {
        self.register_font_bytes(font.data);
    }

    fn use_sans_family(&mut self, family: &str) {
        self.set_sans_serif_family(family);
    }

    fn measure(&mut self, text: &str, font_size: f32, font_weight: u16, line_height_ratio: f32, letter_spacing: f32, max_width: Option<f32>) -> (f32, f32) {
        self.measure_text(text, font_size, font_weight, line_height_ratio, letter_spacing, max_width)
    }
}

/// What a frame keeps from the last one: the root's hook state, the interaction, the last layout and its targets. A
/// window keeps one and a headless session keeps one; both feed it input and draw through it, so they paint alike.
pub struct FrameState {
    /// The hook context the root renders with.
    pub cx: HookContext,
    /// Set when the root's state changed, so the next frame has to be drawn.
    pub dirty: Rc<Cell<bool>>,
    pub interaction: InteractionState,
    /// Fonts a render found, which the text registers before the next layout.
    pub fonts: Rc<RefCell<FontInbox>>,
    /// The last frame's layout, kept while the root and the window hold still.
    frame_layout: FrameLayout,
    hits: Vec<HitTarget>,
    scrolls: Vec<ScrollTarget>,
    inputs: Vec<TextInputTarget>,
    /// The scroll requests the last frame drawn applied.
    applied_scrolls: Vec<ScrollRequest>,
}

impl FrameState {
    pub fn new() -> Self {
        let dirty = Rc::new(Cell::new(true));
        Self {
            cx: HookContext::new(Rc::clone(&dirty)),
            dirty,
            interaction: InteractionState::default(),
            fonts: Rc::new(RefCell::new(FontInbox::default())),
            frame_layout: FrameLayout::default(),
            hits: Vec::new(),
            scrolls: Vec::new(),
            inputs: Vec::new(),
            applied_scrolls: Vec::new(),
        }
    }

    /// The scroll requests the last frame drawn applied, in order. A host that mirrors this one can send them on.
    pub fn applied_scrolls(&self) -> &[ScrollRequest] {
        &self.applied_scrolls
    }

    /// The hit targets of the last frame drawn.
    pub fn hits(&self) -> &[HitTarget] {
        &self.hits
    }

    /// The scroll views of the last frame drawn, with the furthest the content of each can move.
    pub fn scroll_limits(&self) -> impl Iterator<Item = (&str, f32)> {
        self.scrolls.iter().map(|view| (view.id.as_str(), (view.content_height - view.rect.height).max(0.0)))
    }

    /// Runs a choice a client made in an open select, against the last frame drawn (see `InteractionState::choose`). Returns
    /// whether the choice ran.
    pub fn choose(&mut self, id: usize, index: usize, value: &str) -> bool {
        self.interaction.choose(id, index, value)
    }

    /// Gives the text input `id` of the last frame the text `value`, so that the next character typed before another frame is
    /// drawn edits that text and not the one the frame drew. A client that edits ahead of its app needs it.
    pub fn set_input_value(&mut self, id: &str, value: &str) {
        for input in self.inputs.iter_mut().filter(|input| input.id == id) {
            input.value = value.to_string();
        }
    }

    /// Before a press, a release, a key or a character: draws the app again while its state is ahead of its last render, as
    /// `is_stale` or the root's hooks say, so that the event runs the closures of what the one before it left. The other
    /// events change nothing here. Returns whether it drew. What it drew is not on screen, so the whole window wants a frame.
    pub fn settle<T: FrameText>(
        &mut self,
        event: &WindowEvent,
        is_stale: &mut dyn FnMut() -> bool,
        root_component: &mut dyn FnMut(&mut HookContext, f64, f64, f64) -> Element,
        text: &mut T,
        size: (u32, u32),
        scale: f32,
    ) -> bool {
        let discrete = matches!(
            event,
            WindowEvent::MouseInput { .. }
                | WindowEvent::CharInput(_)
                | WindowEvent::KeyInput { state: ElementState::Pressed, .. }
        );
        let mut draws = 0;
        while discrete && draws < SETTLE_DRAWS && (self.dirty.get() || is_stale()) {
            let (_, refocus) = self.draw(root_component, text, size, scale);
            // Focus that moved while painting is on the targets of the next frame.
            if refocus {
                self.draw(root_component, text, size, scale);
            }
            draws += 1;
        }
        draws > 0
    }

    /// Runs a pointer, wheel, text or key event against the last frame's targets. Returns whether the frame has to be
    /// drawn again, and the box that a hover or scroll changed, which is all that needs repainting when nothing else did.
    /// The popup of an open select sees the input first, as in a browser; what it leaves goes on to the page.
    pub fn input(&mut self, event: &WindowEvent) -> (bool, Option<ComputedRect>) {
        let (redraw, hint) = self.input_event(event);
        // A popup that opened, moved its highlight or closed needs the whole frame drawn again.
        let popup = self.interaction.popup.take_changed();
        (redraw || popup, if popup { None } else { hint })
    }

    fn input_event(&mut self, event: &WindowEvent) -> (bool, Option<ComputedRect>) {
        match *event {
            WindowEvent::CursorMoved { x, y } => {
                self.interaction.popup.pointer_move(x, y);
                // Pointer handlers run first. One that changed state needs a frame, and then no narrower repaint applies.
                let pointer_redraw = self.interaction.update_pointer(x, y);
                if self.interaction.update_hover(x, y, &self.hits) {
                    return (true, if pointer_redraw { None } else { self.interaction.take_repaint_hint() });
                }
                if pointer_redraw {
                    return (true, None);
                }
            }
            WindowEvent::MouseInput { button, state: ElementState::Pressed, x, y } => {
                let selects = self.interaction.open_selects();
                let outcome = self.interaction.popup.press_down(matches!(button, MouseButton::Left), x, y, &selects);
                if let Some(redraw) = self.popup_outcome(outcome) {
                    // A press the popup takes moves focus off a text input, as a press on a select does in a browser.
                    if self.interaction.popup.is_open() {
                        self.interaction.focused_input = None;
                    }
                    return (redraw, None);
                }
            }
            WindowEvent::MouseInput { button, state: ElementState::Released, x, y } => {
                let outcome = self.interaction.popup.press_up(matches!(button, MouseButton::Left), x, y);
                if let Some(redraw) = self.popup_outcome(outcome) {
                    return (redraw, None);
                }
                if matches!(button, MouseButton::Left) {
                    return (self.interaction.handle_click(x, y, &self.hits, &self.inputs), None);
                }
            }
            WindowEvent::MouseWheel { delta_y, .. } => {
                let (x, y) = self.interaction.cursor_pos;
                let outcome = self.interaction.popup.wheel(x, y, delta_y);
                if let Some(redraw) = self.popup_outcome(outcome) {
                    return (redraw, None);
                }
                if self.interaction.handle_wheel(delta_y, &self.scrolls) {
                    return (true, self.interaction.take_repaint_hint());
                }
            }
            WindowEvent::CharInput(ch) => {
                let outcome = self.interaction.popup.char(ch);
                if let Some(redraw) = self.popup_outcome(outcome) {
                    return (redraw, None);
                }
                return (self.interaction.handle_char(ch, &self.inputs), None);
            }
            WindowEvent::KeyInput { virtual_key, state } => {
                let outcome = match state {
                    ElementState::Pressed => self.interaction.popup.key_down(virtual_key),
                    ElementState::Released => self.interaction.popup.key_up(virtual_key),
                };
                if let Some(redraw) = self.popup_outcome(outcome) {
                    return (redraw, None);
                }
                if let ElementState::Pressed = state {
                    let key = match virtual_key {
                        0x08 => Some("Backspace"),
                        0x09 => Some("Tab"),
                        0x0D => Some("Enter"),
                        0x1B => Some("Escape"),
                        0x25 => Some("ArrowLeft"),
                        0x26 => Some("ArrowUp"),
                        0x27 => Some("ArrowRight"),
                        0x28 => Some("ArrowDown"),
                        0x2E => Some("Delete"),
                        _ => None,
                    };
                    if let Some(key) = key {
                        return (self.interaction.handle_key_down(key, &self.inputs), None);
                    }
                }
            }
            _ => {}
        }
        (false, None)
    }

    /// What a popup's outcome does to the frame: `None` when the input goes on to the page, else whether the frame has to
    /// be drawn again. A choice runs the select's handler, as a choice in a remote session does on the server.
    fn popup_outcome(&mut self, outcome: Outcome) -> Option<bool> {
        match outcome {
            Outcome::Pass => None,
            Outcome::Taken => Some(false),
            Outcome::Chose(choice) => {
                self.interaction.choose(choice.select, choice.index, &choice.value);
                Some(true)
            }
        }
    }

    /// How many times this state has laid a root out. A frame that reuses the last layout does not count.
    pub fn layouts(&self) -> u64 {
        self.frame_layout.count
    }

    /// Draws one frame: the root element, then the fonts it found, then layout and paint. `size` is the window in
    /// pixels. Returns the display list, and whether focus moved while painting, in which case the frame wants one more.
    pub fn draw<T: FrameText>(
        &mut self,
        root_component: &mut dyn FnMut(&mut HookContext, f64, f64, f64) -> Element,
        text: &mut T,
        size: (u32, u32),
        scale: f32,
    ) -> (Vec<DisplayCommand>, bool) {
        let root_el = self.render(root_component, text, size, scale);
        self.lay_out(&root_el, text, size, scale)
    }

    /// The first half of `draw`: the root element, and the fonts it found registered in `text`.
    pub fn render<T: FrameText>(
        &mut self,
        root_component: &mut dyn FnMut(&mut HookContext, f64, f64, f64) -> Element,
        text: &mut T,
        size: (u32, u32),
        scale: f32,
    ) -> Element {
        self.cx.reset_cursor();
        let ratio = f64::from(scale);
        let js_start = std::time::Instant::now();
        let root_el = root_component(
            &mut self.cx,
            f64::from(size.0) / ratio,
            f64::from(size.1) / ratio,
            ratio,
        );
        crate::perf::note_ms("js_ms", js_start);
        self.dirty.set(false);
        self.cx.flush_effects();
        // Fonts the render found are registered before layout, so this frame already measures and draws with them.
        let inbox = std::mem::take(&mut *self.fonts.borrow_mut());
        // Fonts change the widths the last layout measured with, so that layout is made again. So does a new root, even when
        // this frame is not laid out and a later one is.
        if !inbox.faces.is_empty() || inbox.sans_family.is_some() || !self.cx.root_unchanged() {
            self.frame_layout.key = None;
        }
        for font in inbox.faces {
            text.load_font(font);
        }
        if let Some(family) = inbox.sans_family {
            text.use_sans_family(&family);
        }
        root_el
    }

    /// The second half of `draw`: the layout and paint of `root_el`, which `render` just returned.
    pub fn lay_out<T: FrameText>(
        &mut self,
        root_el: &Element,
        text: &mut T,
        size: (u32, u32),
        scale: f32,
    ) -> (Vec<DisplayCommand>, bool) {
        self.paint(Some(root_el), text, size, scale)
    }

    /// `lay_out` for the screen that `rebuild` kept and `patch` changed since, after a `render`.
    pub fn lay_out_kept<T: FrameText>(&mut self, text: &mut T, size: (u32, u32), scale: f32) -> (Vec<DisplayCommand>, bool) {
        self.paint(None, text, size, scale)
    }

    /// Whether the last layout is the one `rebuild` made, for this size and the fonts there are.
    pub fn is_kept(&self, size: (u32, u32), scale: f32) -> bool {
        let vp = (size.0 as f32 / scale, size.1 as f32 / scale);
        self.frame_layout.key == Some(FrameLayout::key_of(vp, scale))
    }

    /// Lays out a new screen and keeps it, so that `patch` can change it. `tags` has the id of each element of `root_el` that a
    /// change will name, by its address. What is the same as in the last screen keeps the layout it had there.
    pub fn rebuild<T: FrameText>(&mut self, root_el: &Element, tags: Tags, text: &mut T, size: (u32, u32), scale: f32) {
        let vp = (size.0 as f32 / scale, size.1 as f32 / scale);
        let last = self.frame_layout.built.take().filter(|_| self.is_kept(size, scale));
        self.frame_layout.built = retained::rebuild(last, root_el, tags, vp, &mut |t, fs, fw, lh, ls, mw| text.measure(t, fs, fw, lh, ls, mw));
        self.frame_layout.key = Some(FrameLayout::key_of(vp, scale));
        self.frame_layout.count += 1;
    }

    /// Puts each element of `changes` in the box that has its id in the screen kept, which `is_kept`. An element comes with
    /// no children: the box keeps those it has. Returns false when a change needs other boxes, and then the screen has to be
    /// built again before it is painted.
    pub fn patch<T: FrameText>(&mut self, changes: HashMap<u32, Element>, text: &mut T, size: (u32, u32), scale: f32) -> bool {
        let vp = (size.0 as f32 / scale, size.1 as f32 / scale);
        let Some(built) = &mut self.frame_layout.built else { return false };
        let mut measure = |t: &str, fs: f32, fw: u16, lh: f32, ls: f32, mw: Option<f32>| text.measure(t, fs, fw, lh, ls, mw);
        let Some(resized) = retained::patch(built, changes, &mut measure) else { return false };
        if resized {
            retained::lay_out_again(built, vp, &mut measure);
            self.frame_layout.count += 1;
        }
        true
    }

    fn paint<T: FrameText>(&mut self, root_el: Option<&Element>, text: &mut T, size: (u32, u32), scale: f32) -> (Vec<DisplayCommand>, bool) {
        let vp = (size.0 as f32 / scale, size.1 as f32 / scale);
        let mut commands = Vec::new();
        self.hits.clear();
        self.scrolls.clear();
        self.inputs.clear();
        self.interaction.begin_selects(vp);

        // Layout and paint both measure, so each measure is counted and timed for RACT_PERF.
        let measure_calls = Cell::new(0u32);
        let measure_ns = Cell::new(0u64);
        let mut measure_fn = |t: &str, fs: f32, fw: u16, lh: f32, ls: f32, mw: Option<f32>| {
            let measure_start = std::time::Instant::now();
            let measured = text.measure(t, fs, fw, lh, ls, mw);
            measure_calls.set(measure_calls.get() + 1);
            measure_ns.set(measure_ns.get() + measure_start.elapsed().as_nanos() as u64);
            measured
        };
        let layout_start = std::time::Instant::now();
        let reused = root_el.is_none_or(|root_el| self.frame_layout.update(root_el, self.cx.root_unchanged(), vp, scale, &mut measure_fn));
        crate::perf::note("layout_reused", u8::from(reused));
        // Scrolls are applied to this frame's layout before it is painted, so they are clamped to what it holds.
        self.applied_scrolls = self.cx.take_scroll_requests();
        if let Some((taffy, root_node)) = self.frame_layout.built.as_ref() {
            scrolling::apply(taffy, root_node, &self.applied_scrolls, &self.interaction.scroll_offsets, &mut measure_fn);
        }
        if let Some((taffy, root_node)) = self.frame_layout.built.as_ref() {
            crate::perf::note_ms("layout_ms", layout_start);
            let paint_start = std::time::Instant::now();
            let mut cctx = CollectCtx {
                tree: taffy,
                interaction: &self.interaction,
                commands: &mut commands,
                hits: &mut self.hits,
                scrolls: &mut self.scrolls,
                inputs: &mut self.inputs,
                measure_text: &mut measure_fn,
                hit_counter: 0,
                hidden: false,
                layers: Layers::default(),
                boxes: Vec::new(),
            };
            paint_root(&mut cctx, root_node);
            // A hover that changed the measure of a text lays the frame out again and paints it once more.
            let reflow = self.interaction.take_reflow();
            if !reflow.is_empty() {
                commands.clear();
                self.hits.clear();
                self.scrolls.clear();
                self.inputs.clear();
                self.interaction.begin_selects(vp);
                if let Some(built) = &mut self.frame_layout.built {
                    retained::reflow(built, reflow, vp, &mut measure_fn);
                    self.frame_layout.count += 1;
                }
                if let Some((taffy, root_node)) = self.frame_layout.built.as_ref() {
                    let mut cctx = CollectCtx {
                        tree: taffy,
                        interaction: &self.interaction,
                        commands: &mut commands,
                        hits: &mut self.hits,
                        scrolls: &mut self.scrolls,
                        inputs: &mut self.inputs,
                        measure_text: &mut measure_fn,
                        hit_counter: 0,
                        hidden: false,
                        layers: Layers::default(),
                        boxes: Vec::new(),
                    };
                    paint_root(&mut cctx, root_node);
                    // What it finds now would only go round again.
                    self.interaction.take_reflow();
                }
            }
            self.interaction.finish_selects(&mut commands, &self.hits, &self.scrolls, &self.inputs);
            crate::perf::note_ms("paint_ms", paint_start);
            if std::env::var_os("RACT_DEBUG").is_some() {
                eprintln!("[RACT_DEBUG] CMDS count={} sample={:?}", commands.len(), commands.iter().take(5).collect::<Vec<_>>());
            }
        } else if std::env::var_os("RACT_DEBUG").is_some() {
            eprintln!("[RACT_DEBUG] EMPTY_ROOT");
        }
        // An open select's popup is painted over the page. A select the frame no longer has closes it first.
        self.interaction.close_stale_popup();
        self.interaction.paint_popup(&mut commands);
        crate::perf::note("cmds", commands.len());
        crate::perf::note("measures", measure_calls.get());
        crate::perf::note("measure_ms", format_args!("{:.2}", measure_ns.get() as f64 / 1.0e6));

        let refocus = self.interaction.reconcile_input_focus(&self.inputs);
        (commands, refocus)
    }

    /// `lay_out` for a frame that nobody sees: the layout alone, and the boxes to the nodes the app measures. It paints
    /// nothing, so the targets of the input are not made. Returns each scroll view with the furthest it can move.
    pub fn measure<T: FrameText>(&mut self, root_el: &Element, text: &mut T, size: (u32, u32), scale: f32) -> Vec<(String, f32)> {
        let vp = (size.0 as f32 / scale, size.1 as f32 / scale);
        let mut measure_fn = |t: &str, fs: f32, fw: u16, lh: f32, ls: f32, mw: Option<f32>| text.measure(t, fs, fw, lh, ls, mw);
        self.frame_layout.update(root_el, self.cx.root_unchanged(), vp, scale, &mut measure_fn);
        self.applied_scrolls = self.cx.take_scroll_requests();
        if let Some((taffy, root_node)) = self.frame_layout.built.as_ref() {
            let offsets = &self.interaction.scroll_offsets;
            scrolling::apply(taffy, root_node, &self.applied_scrolls, offsets, &mut measure_fn);
            return deliver_boxes(taffy, root_node, offsets, &mut measure_fn);
        }
        Vec::new()
    }
}

/// Lays out `root` in a `width` x `height` window and returns each painted text run with its box.
/// Text is measured by `measure_text`, the same measure the window uses through the renderer.
pub fn layout_text_boxes(root: &Element, width: f32, height: f32, measure_text: &mut Measure<'_>) -> Vec<(String, ComputedRect)> {
    layout_text_boxes_scrolled(root, width, height, measure_text, &ScrollOffsets::default())
}

/// `layout_text_boxes` at the window's scroll offsets, so a box inside a scrolled container lands where the frame paints it.
pub fn layout_text_boxes_scrolled(
    root: &Element,
    width: f32,
    height: f32,
    measure_text: &mut Measure<'_>,
    scroll_offsets: &ScrollOffsets,
) -> Vec<(String, ComputedRect)> {
    layout_text_boxes_requested(root, width, height, measure_text, scroll_offsets, &[])
}

/// `layout_text_boxes_scrolled` as the frame will be once it has applied `requests`. `scroll_offsets` is left as it is.
pub fn layout_text_boxes_requested(
    root: &Element,
    width: f32,
    height: f32,
    measure_text: &mut Measure<'_>,
    scroll_offsets: &ScrollOffsets,
    requests: &[ScrollRequest],
) -> Vec<(String, ComputedRect)> {
    let Some((taffy, root_node)) = layout_frame(root, width, height, measure_text) else { return Vec::new() };
    let mut interaction = InteractionState::default();
    interaction.scroll_offsets = Rc::clone(scroll_offsets);
    if !requests.is_empty() {
        interaction.scroll_offsets = Rc::new(RefCell::new(scroll_offsets.borrow().clone()));
        scrolling::apply(&taffy, &root_node, requests, &interaction.scroll_offsets, measure_text);
    }
    let (mut commands, mut hits, mut scrolls, mut inputs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut cctx = CollectCtx {
        tree: &taffy,
        interaction: &interaction,
        commands: &mut commands,
        hits: &mut hits,
        scrolls: &mut scrolls,
        inputs: &mut inputs,
        measure_text,
        hit_counter: 0,
        hidden: false,
        layers: Layers::default(),
        boxes: Vec::new(),
    };
    paint_root(&mut cctx, &root_node);
    commands
        .iter()
        .filter_map(|cmd| match cmd {
            DisplayCommand::Text { rect, text, .. } => Some((text.clone(), *rect)),
            _ => None,
        })
        .collect()
}

/// Builds the Taffy tree of `root_el` in a `width` x `height` window and computes its layout.
/// None when the root has nothing to lay out.
pub(crate) fn layout_frame(
    root_el: &Element,
    width: f32,
    height: f32,
    measure_text: &mut Measure<'_>,
) -> Option<(CalcTree<TextMeasure>, BuiltNode)> {
    let build_start = std::time::Instant::now();
    let mut taffy = CalcTree::new();
    let root_node = build_frame(&mut taffy, root_el, width, height)?;
    crate::perf::note_ms("build_ms", build_start);
    compute_frame(&mut taffy, &root_node, width, height, measure_text, &[]);
    Some((taffy, root_node))
}

/// Builds the boxes of `root_el` in `taffy`, which has none, for a `width` x `height` window.
pub(crate) fn build_frame(taffy: &mut CalcTree<TextMeasure>, root_el: &Element, width: f32, height: f32) -> Option<BuiltNode> {
    let mut roots = build_taffy_node(taffy, root_el, (width, height));
    // position:fixed boxes are placed against the window, so each leaves its parent's box for a window-sized wrapper.
    let mut fixed = Vec::new();
    let mut placed = Vec::new();
    detach_fixed(taffy, &mut roots, false, &mut fixed, &mut placed);
    if roots.len() == 1 {
        fill_window(taffy, roots[0].taffy_id, width, height);
    }
    let root_node = if roots.len() == 1 && placed.is_empty() {
        roots.pop()
    } else if !roots.is_empty() || !placed.is_empty() {
        let mut child_ids: Vec<NodeId> = roots.iter().map(|c| c.taffy_id).collect();
        child_ids.extend(placed);
        roots.append(&mut fixed);
        let root_style = Style {
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            ..Default::default()
        };
        let taffy_id = taffy.new_with_children(root_style.to_taffy(), &child_ids).unwrap();
        Some(BuiltNode {
            taffy_id,
            tag: 0,
            on_layout: None,
            on_pointer: None,
            scroll_key: None,
            background: None,
            kind: BuiltKind::Quad {
                style: root_style,
                hover_style: None,
                ancestor_hover_style: None,
                hover_anchor: false,
                on_click: None,
                select: None,
            },
            children: roots,
        })
    } else {
        None
    }?;
    assign_calc(taffy, &root_node);
    Some(root_node)
}

/// Lays out the boxes of `taffy`, whose root is `root_node`, in a `width` x `height` window. In a retained tree only what its
/// caches do not answer is laid out, and `reserved` are the scroll boxes that had a bar in the last layout.
pub(crate) fn compute_frame(
    taffy: &mut CalcTree<TextMeasure>,
    root_node: &BuiltNode,
    width: f32,
    height: f32,
    measure_text: &mut Measure<'_>,
    reserved: &[NodeId],
) {
    let mut layout = |tree: &mut CalcTree<TextMeasure>| {
        let _ = tree.compute_layout_with_measure(
            root_node.taffy_id,
            Size {
                width: AvailableSpace::Definite(width),
                height: AvailableSpace::Definite(height),
            },
            |inputs, _node_id, node_context, style, calcs| match node_context {
                Some(tm) => compute_leaf_layout(inputs, style, |h, basis| calc_value(calcs, h, basis), |known, available| {
                    let Size { width, height } = measure_text_leaf(tm, known, available, &mut *measure_text);
                    // A text that wraps is as wide as its room, which a calc() can make less than nothing.
                    let size = Size { width: width.max(0.0), height: height.max(0.0) };
                    tm.seen.note((known, available), size);
                    size
                }),
                None => compute_leaf_layout(inputs, style, |h, basis| calc_value(calcs, h, basis), |_, _| Size::ZERO),
            },
        );
    };
    let pass1_start = std::time::Instant::now();
    taffy.start_first();
    layout(taffy);
    crate::perf::note_ms("layout1_ms", pass1_start);
    // A scroll box's bar takes width only where its content overflows, which the first layout shows.
    let scrolled = reserve_scrollbars(taffy, root_node);
    crate::perf::note("scroll_pass", u8::from(scrolled));
    if scrolled {
        let pass2_start = std::time::Instant::now();
        taffy.start_second(root_node.taffy_id, reserved);
        layout(taffy);
        crate::perf::note_ms("layout2_ms", pass2_start);
    } else if !reserved.is_empty() {
        taffy.forget_second();
    }
}

/// Width of a vertical scroll bar in CSS px: the thin bar a browser draws on Windows, reserved inside a scroll box's
/// border.
pub(crate) const SCROLLBAR_WIDTH: f32 = aura_render::scroll::BAR_WIDTH;

/// Reserves the bar's width in each scroll box whose content runs past its height, as a browser does for
/// `overflow: auto`. Taffy reserves that width in every scroll box, and a bar's height along the bottom too, so a
/// reserved box also hides its horizontal overflow. Returns whether a box changed, so the layout runs again.
fn reserve_scrollbars(tree: &mut CalcTree<TextMeasure>, node: &BuiltNode) -> bool {
    let mut changed = false;
    if matches!(node.kind, BuiltKind::Scroll { .. }) {
        let (height, padding_bottom) = tree.layout(node.taffy_id).map_or((0.0, 0.0), |l| (l.size.height, l.padding.bottom));
        if content_bottom(tree, node) + padding_bottom > height {
            if let Ok(current) = tree.style(node.taffy_id) {
                let mut style = current.clone();
                style.scrollbar_width = SCROLLBAR_WIDTH;
                // Ract does not pass overflow to Taffy, so the box is marked here: Taffy reserves the bar on the axis
                // that scrolls, and the other axis is hidden so it reserves nothing.
                style.overflow.x = taffy::style::Overflow::Hidden;
                style.overflow.y = taffy::style::Overflow::Scroll;
                tree.reserve(node.taffy_id, style);
                changed = true;
            }
        }
    }
    for child in &node.children {
        changed |= reserve_scrollbars(tree, child);
    }
    changed
}

/// A root with auto size fills the window.
fn fill_window(taffy: &mut CalcTree<TextMeasure>, id: NodeId, width: f32, height: f32) {
    let mut style = taffy.style(id).unwrap().clone();
    if style.size.width.is_auto() {
        style.size.width = Dimension::length(width);
    }
    if style.size.height.is_auto() {
        style.size.height = Dimension::length(height);
    }
    let _ = taffy.set_style(id, style);
}

/// Takes every position:fixed box out of its parent's layout, so the window-sized wrapper places it. A fixed box inside a
/// stacking context stays in the tree where it is, so it paints in that context's order. Any other moves to `out`, which
/// paints after the page. `placed` gets the taffy id of every fixed box.
// shortcut: a fixed box with auto insets sits at the window's top left, not at its place in the flow, upgrade when a static position is needed.
fn detach_fixed(
    taffy: &mut CalcTree<TextMeasure>,
    nodes: &mut Vec<BuiltNode>,
    in_context: bool,
    out: &mut Vec<BuiltNode>,
    placed: &mut Vec<NodeId>,
) {
    let mut i = 0;
    while i < nodes.len() {
        let style = built_style(&nodes[i].kind);
        let fixed = style.position_fixed;
        let children_in_context = in_context || style.z_index > 0;
        if fixed {
            let id = nodes[i].taffy_id;
            if let Some(parent) = taffy.parent(id) {
                let _ = taffy.remove_child(parent, id);
            }
            placed.push(id);
        }
        if fixed && !in_context {
            let mut node = nodes.remove(i);
            detach_fixed(taffy, &mut node.children, children_in_context, out, placed);
            out.push(node);
        } else {
            detach_fixed(taffy, &mut nodes[i].children, children_in_context, out, placed);
            i += 1;
        }
    }
}

/// Taffy's measure for a text leaf. A paragraph lays out its runs. A single run wraps at the width
/// Taffy gives it, and never wraps when it is nowrap.
pub(crate) fn measure_text_leaf(
    tm: &TextMeasure,
    known: Size<Option<f32>>,
    available: Size<AvailableSpace>,
    measure_text: &mut Measure<'_>,
) -> Size<f32> {
    if let Some(runs) = &tm.paragraph {
        // Min-content breaks at every opportunity; max-content never breaks.
        let (max_w, definite) = match (known.width, available.width) {
            (Some(w), _) | (None, AvailableSpace::Definite(w)) => (Some(w), true),
            (None, AvailableSpace::MinContent) => (Some(0.0), false),
            (None, AvailableSpace::MaxContent) => (None, false),
        };
        let mode = if tm.white_space_nowrap { WrapMode::NoWrap } else { WrapMode::Normal };
        let layout = layout_paragraph(runs, mode, max_w, measure_text);
        // A definite width that the text wraps into is the box width, else the widest line.
        let wrapped = definite && layout.lines.len() > 1;
        let width = if wrapped { max_w.unwrap_or(layout.width) } else { layout.width };
        return Size {
            width: known.width.unwrap_or(width),
            height: known.height.unwrap_or(layout.height),
        };
    }
    let max_w = if tm.white_space_nowrap {
        None
    } else {
        match known.width {
            Some(w) => Some(w),
            None => match available.width {
                AvailableSpace::Definite(w) => Some(w),
                _ => None,
            },
        }
    };
    let (w, h) = measure_text(&tm.text, tm.font_size, tm.font_weight, tm.line_height, tm.letter_spacing, max_w);
    Size {
        width: known.width.unwrap_or(w),
        height: known.height.unwrap_or(h),
    }
}

/// The last frame's layout, with the window size and scale it was made at, so a frame that only repaints (hover, scroll,
/// focus) does not lay out again.
#[derive(Default)]
struct FrameLayout {
    key: Option<[u32; 3]>,
    built: Option<(CalcTree<TextMeasure>, BuiltNode)>,
    /// How many layouts were made.
    count: u64,
}

impl FrameLayout {
    fn key_of(vp: (f32, f32), scale: f32) -> [u32; 3] {
        [vp.0.to_bits(), vp.1.to_bits(), scale.to_bits()]
    }

    /// Lays `root_el` out in a window of `vp` CSS pixels, unless the last layout still holds. Returns whether it did.
    fn update(&mut self, root_el: &Element, root_unchanged: bool, vp: (f32, f32), scale: f32, measure: &mut Measure<'_>) -> bool {
        let key = Self::key_of(vp, scale);
        let reused = layout_still_holds(root_unchanged, self.key, key);
        if !reused {
            self.built = layout_frame(root_el, vp.0, vp.1, measure);
            self.count += 1;
            self.key = Some(key);
        }
        reused
    }
}

/// Whether the last layout holds for this frame: the root is the element it laid out, and the window size and scale are the
/// ones it was made at. Paint alone depends on hover and scroll, so those frames repaint without laying out again.
fn layout_still_holds(root_unchanged: bool, cached: Option<[u32; 3]>, key: [u32; 3]) -> bool {
    root_unchanged && cached == Some(key)
}

#[cfg(test)]
mod layout_reuse_tests {
    use super::layout_still_holds;

    #[test]
    fn a_layout_holds_only_for_the_same_root_size_and_scale() {
        let key = [1, 2, 3];
        assert!(layout_still_holds(true, Some(key), key));
        assert!(!layout_still_holds(false, Some(key), key), "a new root is laid out again");
        assert!(!layout_still_holds(true, Some([1, 2, 4]), key), "a new scale is laid out again");
        assert!(!layout_still_holds(true, None, key), "a frame with no layout yet lays out");
    }
}

#[cfg(test)]
mod measure_tests {
    use super::popup_tests::FixedText;
    use super::*;
    use crate::element::{LayoutHandler, ScrollViewProps};

    type Log = Rc<RefCell<Vec<(&'static str, String)>>>;

    fn sized(height: f32) -> Style {
        Style { width: Val::Px(100.0), height: Val::Px(height), ..Style::default() }
    }

    /// `child`, whose box goes to `log` under `name`.
    fn measured(log: &Log, name: &'static str, child: Element) -> Element {
        let log = Rc::clone(log);
        let handler = LayoutHandler::new(move |b| log.borrow_mut().push((name, format!("{:?} {:?} {:?}", b.rect, b.padding, b.border))));
        Element::Measured(Box::new(child), handler)
    }

    fn list(id: &str, children: Vec<Element>) -> Element {
        Element::ScrollView(ScrollViewProps { id: id.into(), style: sized(50.0), children })
    }

    /// Boxes in the flow, in a scrolled view, in one inside it, against the window, and where nobody sees them.
    fn page(log: &Log) -> Element {
        let leaf = |name, height| measured(log, name, Element::div(sized(height), None, Vec::new()));
        let fixed = Style { position_fixed: true, inset: aura_layout::Edges::all(Val::Px(7.0)), ..sized(10.0) };
        let layered = Style { z_index: 2, ..sized(20.0) };
        let unseen = Style { opacity: 0.0, ..sized(20.0) };
        Element::div(
            Style::default(),
            None,
            vec![
                leaf("flow", 30.0),
                measured(log, "text", Element::span(Style::default(), "Some text")),
                list(
                    "outer",
                    vec![
                        leaf("row", 80.0),
                        list("inner", vec![leaf("deep", 90.0)]),
                        measured(log, "fixed", Element::div(fixed, None, vec![leaf("in fixed", 5.0)])),
                    ],
                ),
                Element::div(layered, None, vec![leaf("layer", 5.0)]),
                measured(log, "unseen", Element::div(unseen, None, vec![leaf("in unseen", 5.0), list("unseen", Vec::new())])),
            ],
        )
    }

    #[test]
    fn a_measured_node_gets_the_box_that_paint_gives_it_and_a_view_the_same_limit() {
        let run = |paint: bool| {
            let log = Log::default();
            let mut frame = FrameState::new();
            frame.interaction.scroll_offsets.borrow_mut().extend([("outer".to_string(), 33.0), ("inner".to_string(), 12.0)]);
            let root = frame.render(&mut |_, _, _, _| page(&log), &mut FixedText, (400, 300), 1.0);
            let views: Vec<(String, f32)> = if paint {
                frame.lay_out(&root, &mut FixedText, (400, 300), 1.0);
                frame.scrolls.iter().map(|s| (s.id.clone(), (s.content_height - s.rect.height).max(0.0))).collect()
            } else {
                frame.measure(&root, &mut FixedText, (400, 300), 1.0)
            };
            assert_eq!(frame.layouts(), 1);
            let boxes = log.borrow().clone();
            (boxes, views)
        };
        let (boxes, views) = run(false);
        assert_eq!((boxes.clone(), views.clone()), run(true));
        let names: Vec<&str> = boxes.iter().map(|(name, _)| *name).collect();
        assert!(names.contains(&"deep") && names.contains(&"in fixed") && names.contains(&"unseen"), "{names:?}");
        assert!(!names.contains(&"in unseen"), "{names:?}");
        assert_eq!(views.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["outer", "inner"]);
        assert!(views.iter().all(|(_, furthest)| *furthest > 0.0), "{views:?}");
    }
}

#[cfg(test)]
mod popup_tests {
    use super::*;
    use crate::element::{SelectInfo, TextChangeHandler};
    use aura_render::select::{self, SelectSlot};

    /// Text whose width is its character count times its size, so that a layout is the same on every run.
    pub(super) struct FixedText;

    impl FrameText for FixedText {
        fn load_font(&mut self, _font: FontFile) {}
        fn use_sans_family(&mut self, _family: &str) {}
        fn measure(&mut self, text: &str, font_size: f32, _font_weight: u16, line_height_ratio: f32, _letter_spacing: f32, _max_width: Option<f32>) -> (f32, f32) {
            (text.chars().count() as f32 * font_size * 0.5, font_size * line_height_ratio)
        }
    }

    type Log = Rc<RefCell<Vec<String>>>;

    /// A page with one select of three fruits, `apple` selected, whose choices go to `log` when it has a handler.
    fn page(log: &Log, with_handler: bool) -> Element {
        let on_choose: Option<TextChangeHandler> = with_handler.then(|| {
            let log = Rc::clone(log);
            TextChangeHandler::new(move |value| log.borrow_mut().push(value))
        });
        let options = vec![
            ("apple".to_string(), "Apple".to_string()),
            ("banana".to_string(), "Banana".to_string()),
            ("cherry".to_string(), "Cherry".to_string()),
        ];
        let mut select_box = Element::button(Style::default(), None, vec![Element::span(Style::default(), "Apple")]);
        if let Element::Button { select, .. } = &mut select_box {
            *select = Some(SelectInfo { options, selected: 0, on_choose });
        }
        Element::div(Style::default(), None, vec![select_box])
    }

    fn draw_page(frame: &mut FrameState, root: Element) -> Vec<DisplayCommand> {
        let mut build = |_: &mut HookContext, _: f64, _: f64, _: f64| root.clone();
        frame.draw(&mut build, &mut FixedText, (400, 300), 1.0).0
    }

    fn select_slot(frame: &FrameState) -> SelectSlot {
        (0..8).find_map(|id| frame.interaction.select_slot(id)).expect("the page has a select")
    }

    fn centre(rect: &ComputedRect) -> (f32, f32) {
        (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)
    }

    fn press(x: f32, y: f32) -> WindowEvent {
        WindowEvent::MouseInput { button: MouseButton::Left, state: ElementState::Pressed, x, y }
    }

    fn release(x: f32, y: f32) -> WindowEvent {
        WindowEvent::MouseInput { button: MouseButton::Left, state: ElementState::Released, x, y }
    }

    fn has_text(commands: &[DisplayCommand], text: &str) -> bool {
        commands.iter().any(|command| matches!(command, DisplayCommand::Text { text: t, .. } if t == text))
    }

    /// The point in the middle of row `row` of the popup open over `slot`, and the row the point is on.
    fn row_point(frame: &FrameState, slot: &SelectSlot, row: usize) -> (f32, f32) {
        let lay = select::layout(slot);
        let at = (lay.box_rect.x + lay.box_rect.width / 2.0, lay.box_rect.y + 1.0 + lay.row_h * (row as f32 + 0.5));
        let state = frame.interaction.popup.opened().expect("a popup is open").state;
        assert_eq!(select::option_at(slot, &state, at.0, at.1), Some(row), "the point is on row {row}");
        at
    }

    #[test]
    fn a_press_opens_the_select_and_a_release_on_an_option_runs_its_handler() {
        let log: Log = Rc::default();
        let mut frame = FrameState::new();
        draw_page(&mut frame, page(&log, true));
        let slot = select_slot(&frame);
        let (x, y) = centre(&slot.rect);

        let (redraw, hint) = frame.input(&press(x, y));
        assert!(redraw && hint.is_none(), "opening a popup redraws the whole frame");
        assert!(frame.interaction.popup.is_open());
        let commands = draw_page(&mut frame, page(&log, true));
        assert!(has_text(&commands, "Cherry"), "the open popup is painted over the page");

        frame.input(&release(x, y));
        assert!(frame.interaction.popup.is_open(), "a release on the select keeps the popup open");

        let at = row_point(&frame, &slot, 2);
        frame.input(&WindowEvent::CursorMoved { x: at.0, y: at.1 });
        frame.input(&press(at.0, at.1));
        frame.input(&release(at.0, at.1));
        assert!(!frame.interaction.popup.is_open());
        assert_eq!(*log.borrow(), vec!["cherry".to_string()]);
        let commands = draw_page(&mut frame, page(&log, true));
        assert!(!has_text(&commands, "Cherry"), "a closed popup is not painted");
    }

    #[test]
    fn a_select_without_a_handler_still_opens_and_a_choice_runs_nothing() {
        let log: Log = Rc::default();
        let mut frame = FrameState::new();
        draw_page(&mut frame, page(&log, false));
        let slot = select_slot(&frame);
        let (x, y) = centre(&slot.rect);

        frame.input(&press(x, y));
        assert!(frame.interaction.popup.is_open(), "the window opens it all the same");
        let at = row_point(&frame, &slot, 1);
        frame.input(&WindowEvent::CursorMoved { x: at.0, y: at.1 });
        frame.input(&press(at.0, at.1));
        frame.input(&release(at.0, at.1));
        assert!(!frame.interaction.popup.is_open());
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn a_press_outside_closes_the_popup_and_the_page_does_not_see_its_release() {
        let log: Log = Rc::default();
        let mut frame = FrameState::new();
        draw_page(&mut frame, page(&log, true));
        let slot = select_slot(&frame);
        let (x, y) = centre(&slot.rect);
        frame.input(&press(x, y));

        let (redraw, _) = frame.input(&press(390.0, 290.0));
        assert!(redraw && !frame.interaction.popup.is_open());
        frame.input(&release(390.0, 290.0));
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn escape_closes_the_popup() {
        let log: Log = Rc::default();
        let mut frame = FrameState::new();
        draw_page(&mut frame, page(&log, true));
        let slot = select_slot(&frame);
        let (x, y) = centre(&slot.rect);
        frame.input(&press(x, y));

        frame.input(&WindowEvent::KeyInput { virtual_key: 0x1B, state: ElementState::Pressed });
        assert!(!frame.interaction.popup.is_open());
        frame.input(&WindowEvent::CharInput('\u{1b}'));
        frame.input(&WindowEvent::KeyInput { virtual_key: 0x1B, state: ElementState::Released });
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn a_popup_closes_when_the_frame_no_longer_has_its_select() {
        let log: Log = Rc::default();
        let mut frame = FrameState::new();
        draw_page(&mut frame, page(&log, true));
        let slot = select_slot(&frame);
        let (x, y) = centre(&slot.rect);
        frame.input(&press(x, y));
        assert!(frame.interaction.popup.is_open());

        draw_page(&mut frame, Element::div(Style::default(), None, Vec::new()));
        assert!(!frame.interaction.popup.is_open());
    }
}

/// The event that asked for a frame, as the short name the RACT_PERF frame line prints.
fn event_reason(event: &WindowEvent) -> &'static str {
    match event {
        WindowEvent::Resized { .. } => "resize",
        WindowEvent::DpiChanged { .. } => "dpi",
        WindowEvent::CursorMoved { .. } => "hover",
        WindowEvent::MouseInput { .. } => "click",
        WindowEvent::MouseWheel { .. } => "wheel",
        WindowEvent::CharInput(_) | WindowEvent::KeyInput { .. } => "key",
        WindowEvent::Tick => "tick",
        WindowEvent::RedrawRequested => "paint",
        _ => "other",
    }
}

fn render_or_screenshot(
    renderer: &mut Renderer,
    commands: &[DisplayCommand],
    hits: &[HitTarget],
    clear: Color,
    start_time: std::time::Instant,
    script_step: &mut usize,
    last_step_time: &mut std::time::Instant,
    invalid: Option<aura_render::damage::Rect>,
) -> bool {
    if let Ok(dir) = std::env::var("RACT_SCREENSHOT_DIR") {
        let ready = if *script_step == 0 {
            let delay = std::env::var("RACT_SCREENSHOT_MS").ok()
                .and_then(|value| value.parse().ok()).unwrap_or(1000);
            start_time.elapsed() >= std::time::Duration::from_millis(delay)
        } else {
            last_step_time.elapsed() >= std::time::Duration::from_millis(350)
        };
        if ready {
            let steps: Vec<(String, Option<String>)> = if let Ok(raw) = std::env::var("RACT_SCREENSHOT_STEPS") {
                raw.split(';')
                    .filter(|s| !s.trim().is_empty())
                    .map(|entry| match entry.split_once(':') {
                        Some((f, lbl)) => (f.trim().to_string(), Some(lbl.trim().to_string())),
                        None => (entry.trim().to_string(), None),
                    })
                    .collect()
            } else {
                vec![("screenshot.png".to_string(), None)]
            };
            if let Some((fname, next_click)) = steps.get(*script_step) {
                let out_path = std::path::Path::new(&dir).join(fname);
                renderer.render_and_save_png(commands, clear, &out_path.to_string_lossy());
                if let Some(label) = next_click {
                    if let Some(hit) = find_hit_by_label(commands, hits, label) {
                        hit.click();
                        *script_step += 1;
                        *last_step_time = std::time::Instant::now();
                        return true;
                    }
                    eprintln!("[RACT_SCREENSHOT] Click target not found: {label}");
                    *script_step += 1;
                    *last_step_time = std::time::Instant::now();
                } else {
                    quit_app();
                }
            }
        } else {
            renderer.present(commands, clear, invalid);
        }
    } else if let Ok(path) = std::env::var("RACT_SCREENSHOT") {
        let shot_ms = std::env::var("RACT_SCREENSHOT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(1000);
        if start_time.elapsed() >= std::time::Duration::from_millis(shot_ms) {
            renderer.render_and_save_png(commands, clear, &path);
            quit_app();
        } else {
            renderer.present(commands, clear, invalid);
        }
    } else {
        renderer.present(commands, clear, invalid);
    }
    false
}

/// The area the system asked this redraw to repaint, in device pixels. None when the whole window is due, or when this
/// redraw is not a WM_PAINT.
#[cfg(target_os = "windows")]
fn invalid_area() -> Option<aura_render::damage::Rect> {
    aura_pal_win32::paint_rect().map(|(left, top, right, bottom)| aura_render::damage::Rect::new(left, top, right, bottom))
}

#[cfg(not(target_os = "windows"))]
fn invalid_area() -> Option<aura_render::damage::Rect> {
    None
}

/// `rect`, a box in CSS pixels, as the device pixels that cover it at `scale`.
#[cfg(target_os = "windows")]
pub fn device_rect(rect: ComputedRect, scale: f32) -> windows::Win32::Foundation::RECT {
    windows::Win32::Foundation::RECT {
        left: (rect.x * scale).floor() as i32,
        top: (rect.y * scale).floor() as i32,
        right: ((rect.x + rect.width) * scale).ceil() as i32,
        bottom: ((rect.y + rect.height) * scale).ceil() as i32,
    }
}

fn quit_app() {
    #[cfg(target_os = "windows")]
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
    }
    #[cfg(not(target_os = "windows"))]
    aura_pal_desktop::request_exit_current();
}
