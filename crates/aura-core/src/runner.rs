//! Win32 event loop runner, layout pass orchestration, and screenshot harness.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use aura_layout::{Color, ComputedRect, Style, Val};
use aura_pal::{Backdrop, ElementState, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use aura_render::{DisplayCommand, Renderer, TextMeasurer};
use taffy::compute_leaf_layout;
use taffy::prelude::*;

use crate::element::Element;
use crate::events::{HitTarget, InteractionState, ScrollOffsets, ScrollTarget, TextInputTarget};
use crate::hooks::HookContext;
use crate::inline::{layout_paragraph, Measure, WrapMode};
use crate::calc_tree::{calc_value, CalcTree};
use crate::layout_tree::{assign_calc, build_taffy_node, built_style, BuiltKind, BuiltNode, TextMeasure};
use crate::paint::{content_bottom, find_hit_by_label, paint_root, CollectCtx, Layers};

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
    run_app_with_viewport(config, on_tick, move |cx, _, _, _| root_component(cx), |_, _, _| {})
}

/// Fonts an app finds while it renders, for the window to register before that frame lays out. The app fills it from
/// inside `root_component`, and the window takes it right after.
#[derive(Default)]
pub struct FontInbox {
    /// Font file bytes to register, in order.
    pub faces: Vec<Vec<u8>>,
    /// The sans family to draw with from now on.
    pub sans_family: Option<String>,
}

/// `on_measurer` receives the window's text measure, scroll offsets and font inbox once the renderer exists, before the
/// first frame.
pub fn run_app_with_viewport<T, F, M>(
    config: WindowConfig,
    mut on_tick: T,
    mut root_component: F,
    on_measurer: M,
) -> Result<(), String>
where
    T: FnMut() -> bool + 'static,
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
        for data in &custom_fonts {
            renderer.register_font_bytes(data.clone());
        }
        if let Some(ref fam) = sans_serif_family {
            renderer.set_sans_serif_family(fam);
        }
        let dirty = Rc::new(Cell::new(true));
        let mut cx = HookContext::new(Rc::clone(&dirty));
        let mut interaction = InteractionState::default();
        let fonts = Rc::new(RefCell::new(FontInbox::default()));
        on_measurer(renderer.measurer(), Rc::clone(&interaction.scroll_offsets), Rc::clone(&fonts));
        let mut hits: Vec<HitTarget> = Vec::new();
        let mut scrolls: Vec<ScrollTarget> = Vec::new();
        let mut inputs: Vec<TextInputTarget> = Vec::new();
        #[cfg(target_os = "windows")]
        let hwnd = window.inner_hwnd();
        let mut scale = window.scale_factor();
        let mut win_size = window.inner_size();
        let mut start_time: Option<std::time::Instant> = None;
        let mut script_step: usize = 0;
        let mut last_step_time: Option<std::time::Instant> = None;

        Box::new(move |event| {
            let mut needs_redraw = false;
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
                WindowEvent::CursorMoved { x, y } => {
                    if interaction.update_hover(x, y, &hits) {
                        needs_redraw = true;
                    }
                }
                WindowEvent::MouseInput {
                    button: MouseButton::Left,
                    state: ElementState::Released,
                    x,
                    y,
                } => {
                    if interaction.handle_click(x, y, &hits, &inputs) {
                        needs_redraw = true;
                    }
                }
                WindowEvent::MouseWheel { delta_y, .. } => {
                    if interaction.handle_wheel(delta_y, &scrolls) {
                        needs_redraw = true;
                    }
                }
                WindowEvent::CharInput(ch) => {
                    if interaction.handle_char(ch, &inputs) {
                        needs_redraw = true;
                    }
                }
                WindowEvent::KeyInput { virtual_key, state: ElementState::Pressed } => {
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
                        needs_redraw = interaction.handle_key_down(key, &inputs);
                    }
                }
                WindowEvent::Tick => {
                    if on_tick() {
                        needs_redraw = true;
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
                    if start_time.is_none() {
                        let now = std::time::Instant::now();
                        start_time = Some(now);
                        last_step_time = Some(now);
                    }
                    cx.reset_cursor();
                    let ratio = f64::from(scale);
                    let root_el = root_component(
                        &mut cx,
                        f64::from(win_size.0) / ratio,
                        f64::from(win_size.1) / ratio,
                        ratio,
                    );
                    dirty.set(false);
                    cx.flush_effects();
                    // Fonts the render found are registered before layout, so this frame already measures and draws with them.
                    let inbox = std::mem::take(&mut *fonts.borrow_mut());
                    for data in inbox.faces {
                        renderer.register_font_bytes(data);
                    }
                    if let Some(family) = inbox.sans_family {
                        renderer.set_sans_serif_family(&family);
                    }

                    let vp = (win_size.0 as f32 / scale, win_size.1 as f32 / scale);
                    let mut commands = Vec::new();
                    hits.clear();
                    scrolls.clear();
                    inputs.clear();

                    let mut measure_fn = |t: &str, fs: f32, fw: u16, lh: f32, ls: f32, mw: Option<f32>| {
                        renderer.measure_text(t, fs, fw, lh, ls, mw)
                    };
                    if let Some((taffy, root_node)) = layout_frame(&root_el, vp.0, vp.1, &mut measure_fn) {
                        let mut cctx = CollectCtx {
                            tree: &taffy,
                            interaction: &interaction,
                            commands: &mut commands,
                            hits: &mut hits,
                            scrolls: &mut scrolls,
                            inputs: &mut inputs,
                            measure_text: &mut measure_fn,
                            hit_counter: 0,
                            layers: Layers::default(),
                        };
                        paint_root(&mut cctx, &root_node);
                        if std::env::var_os("RACT_DEBUG").is_some() {
                            eprintln!("[RACT_DEBUG] CMDS count={} sample={:?}", commands.len(), commands.iter().take(5).collect::<Vec<_>>());
                        }
                    } else if std::env::var_os("RACT_DEBUG").is_some() {
                        eprintln!("[RACT_DEBUG] EMPTY_ROOT");
                    }

                    needs_redraw |= interaction.reconcile_input_focus(&inputs);
                    let clear = if backdrop == Backdrop::None {
                        Color::WHITE
                    } else {
                        Color::rgba(15, 17, 26, 0.72)
                    };
                    if render_or_screenshot(
                        &mut renderer,
                        &commands,
                        &hits,
                        clear,
                        start_time.unwrap_or_else(std::time::Instant::now),
                        &mut script_step,
                        last_step_time.get_or_insert_with(std::time::Instant::now),
                    ) {
                        needs_redraw = true;
                    }
                }
                _ => {}
            }

            if needs_redraw || dirty.get() {
                #[cfg(target_os = "windows")]
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, false);
                }
                #[cfg(not(target_os = "windows"))]
                aura_pal_desktop::request_redraw_current();
            }
        })
    })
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
    let Some((taffy, root_node)) = layout_frame(root, width, height, measure_text) else { return Vec::new() };
    let mut interaction = InteractionState::default();
    interaction.scroll_offsets = Rc::clone(scroll_offsets);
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
        layers: Layers::default(),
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
    let mut taffy: CalcTree<TextMeasure> = CalcTree::new();
    let mut roots = build_taffy_node(&mut taffy, root_el, (width, height));
    // position:fixed boxes are placed against the window, so each leaves its parent's box for a window-sized wrapper.
    let mut fixed = Vec::new();
    let mut placed = Vec::new();
    detach_fixed(&mut taffy, &mut roots, false, &mut fixed, &mut placed);
    if roots.len() == 1 {
        fill_window(&mut taffy, roots[0].taffy_id, width, height);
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
            on_layout: None,
            background: None,
            kind: BuiltKind::Quad {
                style: root_style,
                hover_style: None,
                ancestor_hover_style: None,
                hover_anchor: false,
                on_click: None,
            },
            children: roots,
        })
    } else {
        None
    }?;
    assign_calc(&mut taffy, &root_node);
    let mut layout = |tree: &mut CalcTree<TextMeasure>| {
        let _ = tree.compute_layout_with_measure(
            root_node.taffy_id,
            Size {
                width: AvailableSpace::Definite(width),
                height: AvailableSpace::Definite(height),
            },
            |inputs, _node_id, node_context, style, calcs| match node_context {
                Some(tm) => compute_leaf_layout(inputs, style, |h, basis| calc_value(calcs, h, basis), |known, available| {
                    measure_text_leaf(tm, known, available, &mut *measure_text)
                }),
                None => compute_leaf_layout(inputs, style, |h, basis| calc_value(calcs, h, basis), |_, _| Size::ZERO),
            },
        );
    };
    layout(&mut taffy);
    // A scroll box's bar takes width only where its content overflows, which the first layout shows.
    if reserve_scrollbars(&mut taffy, &root_node) {
        taffy.clear_caches();
        layout(&mut taffy);
    }
    Some((taffy, root_node))
}

/// Width of a vertical scroll bar in CSS px: the thin bar a browser draws on Windows, reserved inside a scroll box's
/// border.
pub(crate) const SCROLLBAR_WIDTH: f32 = 10.0;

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
                let _ = tree.set_style(node.taffy_id, style);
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
fn measure_text_leaf(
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

fn render_or_screenshot(
    renderer: &mut Renderer,
    commands: &[DisplayCommand],
    hits: &[HitTarget],
    clear: Color,
    start_time: std::time::Instant,
    script_step: &mut usize,
    last_step_time: &mut std::time::Instant,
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
            renderer.render(commands, clear);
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
            renderer.render(commands, clear);
        }
    } else {
        renderer.render(commands, clear);
    }
    false
}

fn quit_app() {
    #[cfg(target_os = "windows")]
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
    }
    #[cfg(not(target_os = "windows"))]
    aura_pal_desktop::request_exit_current();
}
