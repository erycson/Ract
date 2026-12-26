//! DisplayCommand collection, z-index layering, and hit-target lookup.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use aura_layout::{Align, Color, ComputedRect, DisplayMode, OverflowMode, Style, Val, LINE_HEIGHT_NORMAL};
use aura_render::hover::{hover_variant, HoverSlot};
use aura_render::scroll;
use aura_render::select::{Look, SelectSlot};
use aura_render::DisplayCommand;

use crate::calc_tree::CalcTree;
use crate::element::{ClickHandler, InlineBox, InlineRun, LayoutBox, LayoutHandler, RunBox, RunHover};
use crate::events::{HitTarget, InteractionState, ScrollOffsets, ScrollTarget, TextInputTarget};
use crate::inline::{inline_edges, layout_paragraph, same_box_room, same_room, BoxFragment, Line, Measure, ParagraphLayout, WrapMode};
use crate::scrolling::ScrollMetrics;
use crate::layout_tree::{built_style, paints_box, BuiltKind, BuiltNode, TextMeasure};

pub(crate) struct CollectCtx<'a> {
    pub tree: &'a CalcTree<TextMeasure>,
    pub interaction: &'a InteractionState,
    pub commands: &'a mut Vec<DisplayCommand>,
    pub hits: &'a mut Vec<HitTarget>,
    pub scrolls: &'a mut Vec<ScrollTarget>,
    pub inputs: &'a mut Vec<TextInputTarget>,
    pub measure_text: &'a mut dyn FnMut(&str, f32, u16, f32, f32, Option<f32>) -> (f32, f32),
    pub hit_counter: usize,
    /// Whether the box being painted inherits `visibility: hidden`.
    pub hidden: bool,
    /// The stacking context being painted: the child contexts it has collected so far.
    pub layers: Layers,
    /// The boxes for the layout handlers, which `paint_root` runs at the end.
    pub boxes: Boxes,
}

/// The layout handlers of the nodes a walk reached, each with its node's box. They run once the walk is over: a handler
/// is the app's, and one that ran inside the walk would have only what is left of the stack under it.
pub(crate) type Boxes = Vec<(LayoutHandler, LayoutBox)>;

fn run_handlers(boxes: Boxes) {
    for (on_layout, layout) in boxes {
        on_layout(layout);
    }
}

/// A child stacking context's commands and hits, with its z-index.
type Layer = (i32, Vec<DisplayCommand>, Vec<HitTarget>);

/// What a stacking context collects while its content paints (CSS 2.1 Appendix E). `below` holds the children with a
/// negative z-index and `above` those with zero or a positive one. `depth` counts the contexts around the paint.
#[derive(Default)]
pub(crate) struct Layers {
    depth: usize,
    below: Vec<Layer>,
    above: Vec<Layer>,
}

/// The parent context's buffers and layers, kept while a child context paints into fresh ones.
struct SavedContext {
    commands: Vec<DisplayCommand>,
    hits: Vec<HitTarget>,
    layers: Layers,
}

fn open_context(ctx: &mut CollectCtx<'_>) -> SavedContext {
    let (mut commands, mut hits) = (Vec::new(), Vec::new());
    std::mem::swap(ctx.commands, &mut commands);
    std::mem::swap(ctx.hits, &mut hits);
    let depth = ctx.layers.depth + 1;
    let layers = std::mem::replace(&mut ctx.layers, Layers { depth, ..Layers::default() });
    SavedContext { commands, hits, layers }
}

/// Ends the context opened by `open_context` and files it with its parent. `mark` is where its content paints
/// its first child, so the negative layers go there: after the context's own background, before its content.
fn close_context(ctx: &mut CollectCtx<'_>, saved: SavedContext, z: i32, mark: (usize, usize)) {
    let (mut own_cmds, mut own_hits) = (Vec::new(), Vec::new());
    std::mem::swap(ctx.commands, &mut own_cmds);
    std::mem::swap(ctx.hits, &mut own_hits);
    *ctx.commands = saved.commands;
    *ctx.hits = saved.hits;
    let mut layers = std::mem::replace(&mut ctx.layers, saved.layers);
    layers.below.sort_by_key(|layer| layer.0);
    let (mut below_cmds, mut below_hits) = (Vec::new(), Vec::new());
    for (_, cmds, layer_hits) in layers.below {
        below_cmds.extend(cmds);
        below_hits.extend(layer_hits);
    }
    let tail = own_cmds.split_off(mark.0);
    own_cmds.extend(below_cmds);
    own_cmds.extend(tail);
    let tail = own_hits.split_off(mark.1);
    own_hits.extend(below_hits);
    own_hits.extend(tail);
    if z < 0 {
        ctx.layers.below.push((z, own_cmds, own_hits));
    } else {
        ctx.layers.above.push((z, own_cmds, own_hits));
    }
}

/// Paints the child contexts of the current context that sit over its content, lowest z first, in tree order on ties.
fn paint_over(ctx: &mut CollectCtx<'_>) {
    let mut above = std::mem::take(&mut ctx.layers.above);
    above.sort_by_key(|layer| layer.0);
    for (_, cmds, layer_hits) in above {
        ctx.commands.extend(cmds);
        ctx.hits.extend(layer_hits);
    }
}

/// Paints the root of a tree and the contexts that sit over the whole page.
pub(crate) fn paint_root(ctx: &mut CollectCtx<'_>, root: &BuiltNode) {
    ctx.interaction.begin_pointer_pass();
    ctx.interaction.begin_hover_pass();
    collect_commands(ctx, root, 0.0, 0.0, false);
    paint_over(ctx);
    run_handlers(std::mem::take(&mut ctx.boxes));
}

/// How far the content of `node` reaches below its top edge, in its own coordinates. A child that clips (a scroll view, or
/// a box with overflow other than visible) counts only its border box, so its content cannot scroll an ancestor.
pub(crate) fn content_bottom(tree: &CalcTree<TextMeasure>, node: &BuiltNode) -> f32 {
    let mut bottom = 0.0f32;
    for child in &node.children {
        let Ok(cl) = tree.layout(child.taffy_id) else { continue };
        let clips = matches!(child.kind, BuiltKind::Scroll { .. }) || built_style(&child.kind).overflow != OverflowMode::Visible;
        bottom = bottom.max(cl.location.y + cl.size.height);
        if !clips {
            bottom = bottom.max(cl.location.y + content_bottom(tree, child));
        }
    }
    bottom
}

/// The furthest the content of a scroll view can move up, for a view `height` high whose content ends at `max_bottom`.
fn scroll_limit(max_bottom: f32, height: f32) -> f32 {
    (scroll::content_height(max_bottom) - height).max(0.0)
}

/// Gives each measured node of the page its box, and nothing else: no command, no target and no interaction state. The
/// nodes it reaches and the boxes are the ones `paint_root` has with no pointer on the page. Returns each scroll view it
/// reaches, with the furthest its content can move.
pub(crate) fn deliver_boxes(
    tree: &CalcTree<TextMeasure>,
    root: &BuiltNode,
    offsets: &ScrollOffsets,
    measure_text: &mut Measure<'_>,
) -> Vec<(String, f32)> {
    let (mut boxes, mut views) = (Vec::new(), Vec::new());
    collect_boxes(tree, root, 0.0, 0.0, offsets, measure_text, &mut boxes, &mut views);
    run_handlers(boxes);
    views
}

fn collect_boxes(
    tree: &CalcTree<TextMeasure>,
    node: &BuiltNode,
    parent_x: f32,
    parent_y: f32,
    offsets: &ScrollOffsets,
    measure_text: &mut Measure<'_>,
    boxes: &mut Boxes,
    views: &mut Vec<(String, f32)>,
) {
    let layout = tree.layout(node.taffy_id).unwrap();
    let rect = box_rect(layout, parent_x, parent_y);
    note_box(tree, node, layout, rect, offsets, boxes);
    if draws_nothing(node) {
        return;
    }
    note_run_boxes(&paragraph_run_boxes(tree, node, rect, measure_text), boxes);
    let mut scroll_y = 0.0;
    match &node.kind {
        // Paint skips a box nobody can see, with all that is in it.
        BuiltKind::Quad { style, .. } if style.opacity <= 0.001 => return,
        BuiltKind::Scroll { id, .. } => {
            scroll_y = offsets.borrow().get(id).copied().unwrap_or(0.0);
            let max_bottom = content_bottom(tree, node) + layout.padding.bottom;
            views.push((id.clone(), scroll_limit(max_bottom, rect.height)));
        }
        _ => {}
    }
    for child in &node.children {
        let fixed = built_style(&child.kind).position_fixed;
        let (x, y) = if fixed { (0.0, 0.0) } else { (rect.x, rect.y - scroll_y) };
        collect_boxes(tree, child, x, y, offsets, measure_text, boxes, views);
    }
}

fn box_rect(layout: &taffy::Layout, parent_x: f32, parent_y: f32) -> ComputedRect {
    ComputedRect {
        x: parent_x + layout.location.x,
        y: parent_y + layout.location.y,
        width: layout.size.width,
        height: layout.size.height,
    }
}

/// Notes the box of `node`, if the app measures it.
fn note_box(
    tree: &CalcTree<TextMeasure>,
    node: &BuiltNode,
    layout: &taffy::Layout,
    rect: ComputedRect,
    offsets: &ScrollOffsets,
    boxes: &mut Boxes,
) {
    if let Some(on_layout) = &node.on_layout {
        let measured = LayoutBox {
            rect,
            padding: [layout.padding.top, layout.padding.right, layout.padding.bottom, layout.padding.left],
            border: [layout.border.top, layout.border.right, layout.border.bottom, layout.border.left],
            scroll: crate::scrolling::metrics(tree, node, offsets),
        };
        boxes.push((on_layout.clone(), measured));
    }
}

/// Notes the box of each inline element of a paragraph that the app measures.
fn note_run_boxes(run_boxes: &[RunRect], boxes: &mut Boxes) {
    for RunRect { of, rect, edges: (padding, border) } in run_boxes {
        if let RunBox::Measure(on_layout) = of {
            let client_width = (rect.width - border[1] - border[3]).max(0.0);
            let client_height = (rect.height - border[0] - border[2]).max(0.0);
            let scroll = ScrollMetrics { client_width, client_height, scroll_height: client_height, scroll_top: 0.0 };
            boxes.push((on_layout.clone(), LayoutBox { rect: *rect, padding: *padding, border: *border, scroll }));
        }
    }
}

/// Where the text of a paragraph goes in its box `rect`.
fn paragraph_content(layout: &taffy::Layout, rect: ComputedRect) -> ComputedRect {
    let inset_l = layout.padding.left + layout.border.left;
    let inset_r = layout.padding.right + layout.border.right;
    let inset_t = layout.padding.top + layout.border.top;
    let inset_b = layout.padding.bottom + layout.border.bottom;
    ComputedRect {
        x: rect.x + inset_l,
        y: rect.y + inset_t,
        width: (rect.width - inset_l - inset_r).max(0.0),
        height: (rect.height - inset_t - inset_b).max(0.0),
    }
}

/// The lines of a paragraph in `content`, broken now unless `lines` has them for this width.
fn paragraph_lines(
    lines: &RefCell<Option<(Option<f32>, Rc<ParagraphLayout>)>>,
    runs: &[InlineRun],
    style: &Style,
    content: ComputedRect,
    measure_text: &mut Measure<'_>,
) -> Rc<ParagraphLayout> {
    let mode = if style.white_space_nowrap { WrapMode::NoWrap } else { WrapMode::Normal };
    // shortcut: paint breaks 2px wider than the box (as push_text does) because Taffy rounds the box up to 1px narrower than measure's width, so text can overhang by up to 2px, upgrade when layout rounding is off or measure receives the rounded box.
    let max_width = (mode == WrapMode::Normal).then_some(content.width + 2.0);
    let mut last = lines.borrow_mut();
    match &*last {
        Some((width, paragraph)) if *width == max_width => Rc::clone(paragraph),
        _ => {
            let paragraph = Rc::new(layout_paragraph(runs, mode, max_width, measure_text));
            *last = Some((max_width, Rc::clone(&paragraph)));
            paragraph
        }
    }
}

/// How much of the room a line leaves goes before it.
fn align_share(style: &Style) -> f32 {
    match style.text_align {
        Align::Center => 0.5,
        Align::End => 1.0,
        _ => 0.0,
    }
}

/// Where a measured or scrolled-to inline element is, with the padding and the border its rect has inside it.
pub(crate) struct RunRect {
    pub of: RunBox,
    pub rect: ComputedRect,
    edges: ([f32; 4], [f32; 4]),
}

/// Whether the element of `boxes[at]`, a measured or scrolled-to one, has an inline box of its own.
fn has_own_box(boxes: &[RunBox], at: usize) -> bool {
    boxes.iter().enumerate().skip(at).any(|(slot, run_box)| matches!(run_box, RunBox::Box(inline) if slot <= at + inline.own))
}

/// The box of each measured or scrolled-to inline element of a paragraph: the union of its pieces on every line, as
/// `getBoundingClientRect` of an inline element is in a browser. A piece of an element with an inline box is that box. That
/// of another one is its text, as wide as the boxes inside it.
fn union_of_runs(runs: &[InlineRun], paragraph: &ParagraphLayout, content: ComputedRect, share: f32) -> Vec<RunRect> {
    let mut out: Vec<RunRect> = Vec::new();
    let mut add = |of: &RunBox, piece: ComputedRect, edges| match out.iter_mut().find(|known| known.of.same(of)) {
        Some(RunRect { rect: all, .. }) => {
            let right = (all.x + all.width).max(piece.x + piece.width);
            let bottom = (all.y + all.height).max(piece.y + piece.height);
            (all.x, all.y) = (all.x.min(piece.x), all.y.min(piece.y));
            (all.width, all.height) = (right - all.x, bottom - all.y);
        }
        None => out.push(RunRect { of: of.clone(), rect: piece, edges }),
    };
    for line in &paragraph.lines {
        let offset = (content.width - line.width).max(0.0) * share;
        for segment in &line.segments {
            let piece = ComputedRect {
                x: content.x + offset + segment.x,
                y: content.y + line.y + segment.y,
                width: segment.width,
                height: segment.height,
            };
            let boxes = &runs[segment.run].boxes;
            for (at, run_box) in boxes.iter().enumerate() {
                if !matches!(run_box, RunBox::Box(_)) && !has_own_box(boxes, at) {
                    add(run_box, piece, Default::default());
                }
            }
        }
        for fragment in &line.boxes {
            let boxes = &runs[fragment.run].boxes;
            let (Some(RunBox::Box(inline)), Some(text)) =
                (boxes.get(fragment.slot), line.segments.iter().find(|segment| segment.run == fragment.run))
            else {
                continue;
            };
            let rect = fragment_rect(fragment, line, content, offset);
            for (at, run_box) in boxes.iter().enumerate().take(fragment.slot) {
                if at + inline.own >= fragment.slot {
                    add(run_box, rect, inline_edges(&inline.style));
                } else if !matches!(run_box, RunBox::Box(_)) && !has_own_box(boxes, at) {
                    add(run_box, ComputedRect { y: content.y + line.y + text.y, height: text.height, ..rect }, Default::default());
                }
            }
        }
    }
    out
}

fn fragment_rect(fragment: &BoxFragment, line: &Line, content: ComputedRect, offset: f32) -> ComputedRect {
    ComputedRect {
        x: content.x + offset + fragment.x,
        y: content.y + line.y + fragment.y,
        width: fragment.width,
        height: fragment.height,
    }
}

/// `union_of_runs` for the paragraph `node`, whose box is `rect`. Empty for any other node.
pub(crate) fn paragraph_run_boxes(
    tree: &CalcTree<TextMeasure>,
    node: &BuiltNode,
    rect: ComputedRect,
    measure_text: &mut Measure<'_>,
) -> Vec<RunRect> {
    let BuiltKind::Paragraph { style, runs, lines, .. } = &node.kind else { return Vec::new() };
    let Ok(layout) = tree.layout(node.taffy_id) else { return Vec::new() };
    if runs.iter().all(|run| run.boxes.is_empty()) {
        return Vec::new();
    }
    let runs = tree.context(node.taffy_id).and_then(|leaf| leaf.paragraph.clone()).unwrap_or_else(|| Rc::clone(runs));
    let content = paragraph_content(layout, rect);
    let paragraph = paragraph_lines(lines, &runs, style, content, measure_text);
    union_of_runs(&runs, &paragraph, content, align_share(style))
}

/// Whether `node` is a `display: none` leaf or view: it has an empty box, and its text must not be drawn there.
fn draws_nothing(node: &BuiltNode) -> bool {
    built_style(&node.kind).display == DisplayMode::None && !matches!(node.kind, BuiltKind::Quad { .. })
}

/// Whether `node` or a box under it needs the server to hear the pointer or to lay it out: a pointer-move handler, a hover
/// style, a select, a text input, a nested view, or a box placed against the window (a fixed box does not move with its
/// scroll view). Paint records most of these as state it leaves behind, and `paint` checks that too. These are the ones it
/// does not. A click handler is not one of them: a press carries the view's offset to the server before it, and the server's
/// click targets are at that offset when the press is tested against them.
fn pinned(node: &BuiltNode, hover_slots: bool) -> bool {
    if node.on_layout.is_some() || node.on_pointer.is_some() || built_style(&node.kind).position_fixed {
        return true;
    }
    let own = match &node.kind {
        BuiltKind::Quad { style, hover_style, ancestor_hover_style, hover_anchor, select, .. } => {
            // A hover the client resolves from its slot pins nothing: the slot travels with the view. Without slots the
            // client cannot resolve any hover, so every one pins.
            let hover = hover_style.is_some() || ancestor_hover_style.is_some() || *hover_anchor;
            let client_hover = hover_slots && hover_is_local(style, hover_style.as_deref(), ancestor_hover_style.as_deref());
            (hover && !client_hover) || select.is_some()
        }
        BuiltKind::Scroll { .. } | BuiltKind::TextInput { .. } => true,
        BuiltKind::Paragraph { runs, .. } => runs.iter().any(|run| run.boxes.iter().any(|b| matches!(b, RunBox::Measure(_)))),
        _ => false,
    };
    own || node.children.iter().any(|child| pinned(child, hover_slots))
}

/// Whether a client can resolve an element's hover states itself: every variant paints the same commands as the base, so
/// only the quad's own style changes between them (see `same_paint_shape`). Such a variant is one its slot can carry.
fn hover_is_local(base: &Style, hover: Option<&Style>, ancestor: Option<&Style>) -> bool {
    base.opacity > 0.001
        && hover.map_or(true, |v| same_paint_shape(base, v))
        && ancestor.map_or(true, |v| same_paint_shape(base, v))
}

/// Whether a box with `style` is invisible: `visibility` is inherited, and a box that sets it decides for itself.
fn hides(style: &Style, inherited: bool) -> bool {
    style.visibility_hidden || (inherited && !style.visibility_visible)
}

/// Paints a child box. A fixed box is placed against the window, so the origin of its parent does not move it.
fn collect_child(ctx: &mut CollectCtx<'_>, child: &BuiltNode, parent_x: f32, parent_y: f32, under_hover: bool) {
    let (x, y) = if built_style(&child.kind).position_fixed { (0.0, 0.0) } else { (parent_x, parent_y) };
    collect_commands(ctx, child, x, y, under_hover);
}

/// Paints `node` and its children. `under_hover` is set when an ancestor is a hover anchor and the pointer is over it, so
/// this node takes its ancestor-hover style.
pub(crate) fn collect_commands(
    ctx: &mut CollectCtx<'_>,
    node: &BuiltNode,
    parent_x: f32,
    parent_y: f32,
    under_hover: bool,
) {
    let layout = ctx.tree.layout(node.taffy_id).unwrap();
    let rect = box_rect(layout, parent_x, parent_y);
    note_box(ctx.tree, node, layout, rect, &ctx.interaction.scroll_offsets, &mut ctx.boxes);
    if draws_nothing(node) {
        return;
    }
    // A pointer box is the parent of what paint draws inside it, until the scope drops at the end of this box.
    let interaction = ctx.interaction;
    // A frame that asks for pointer slots gets the box's region as a marker, the same region the pointer is tested against.
    if interaction.pointer_slots && node.on_pointer.as_ref().is_some_and(|spec| spec.kinds != 0) {
        ctx.commands.push(DisplayCommand::Pointer(rect));
    }
    let _pointer = interaction.enter_pointer(node.on_pointer.as_ref(), rect);

    match &node.kind {
        BuiltKind::Quad {
            style,
            hover_style,
            ancestor_hover_style,
            hover_anchor,
            on_click,
            select,
        } => {
            let idx = ctx.hit_counter;
            ctx.hit_counter += 1;
            let is_hovered = ctx.interaction.is_hovered(idx);
            // A hovered element takes its own hover style. Under a hovered anchor it takes the ancestor-hover style.
            let effective_style =
                hover_variant(style, hover_style.as_deref(), ancestor_hover_style.as_deref(), is_hovered, under_hover).clone();
            // A frame that asks for hover slots marks the element. A slot the client can resolve goes right before its quad.
            // One it cannot stands alone, so the pointer is sent to the server, and it goes before the element's early return.
            let slot = if ctx.interaction.hover_slots {
                hover_slot(ctx.interaction, idx, rect, style, hover_style.as_deref(), ancestor_hover_style.as_deref(), *hover_anchor)
            } else {
                None
            };
            let (server_slot, local_slot) = match slot {
                Some(slot) if !slot.local => (Some(slot), None),
                other => (None, other),
            };
            if let Some(slot) = server_slot {
                ctx.commands.push(DisplayCommand::Hover(Box::new(slot)));
            }

            if effective_style.opacity <= 0.001 {
                return;
            }
            // z-index 0 is auto, so it makes no context. shortcut: ract has no auto z-index, so an explicit 0 also paints in
            // tree order, upgrade when Style keeps auto apart from 0. A negative z-index makes a context only inside another.
            let z = effective_style.z_index;
            let context = z > 0 || (z < 0 && ctx.layers.depth > 0);
            let saved = context.then(|| open_context(ctx));

            let clipped = effective_style.overflow != OverflowMode::Visible;
            let after_box = effective_style.after_box;
            let inherited = ctx.hidden;
            let hidden = hides(&effective_style, inherited);
            ctx.hidden = hidden;
            if !hidden {
                // An inset ring is drawn as a border, but layout gave it no space, so only the drawn width takes it.
                let mut quad_style = effective_style;
                quad_style.border_width = quad_style.border_width.max(quad_style.inset_ring);
                if let Some(slot) = local_slot {
                    ctx.commands.push(DisplayCommand::Hover(Box::new(slot)));
                }
                // Every select with options is one the window can open (see `add_select`). A remote frame that asks for select
                // slots also gets a marker before the quad, for a client to open, which needs a handler to choose into. Paint
                // drops the marker again if a later target covers the select (see `finish_selects`).
                let mut select_target = None;
                if let Some(info) = select.as_ref().filter(|info| !info.options.is_empty()) {
                    let slot = SelectSlot {
                        id: idx,
                        rect,
                        options: info.options.clone(),
                        selected: info.selected,
                        viewport: ctx.interaction.viewport,
                        look: Look {
                            background: style.background_color,
                            border: style.border_color,
                            color: style.color,
                            font_size: style.font_size,
                            font_weight: style.font_weight,
                            line_height: style.line_height,
                            letter_spacing: style.letter_spacing,
                        },
                    };
                    if ctx.interaction.select_slots && info.on_choose.is_some() {
                        ctx.commands.push(DisplayCommand::Select(Box::new(slot.clone())));
                    }
                    select_target = Some((slot, info.on_choose.clone()));
                }
                ctx.commands.push(DisplayCommand::Quad { rect, style: quad_style });
                paint_background(ctx.commands, rect, node);
                if let Some(cb) = on_click {
                    ctx.hits.push(HitTarget { index: idx, rect, on_click: cb.clone() });
                }
                if hover_style.is_some() || *hover_anchor {
                    ctx.interaction.add_hover_region(idx, rect);
                }
                if let Some((slot, on_choose)) = select_target {
                    let marks = ctx.interaction.paint_marks(ctx.hits.len(), ctx.scrolls.len(), ctx.inputs.len());
                    ctx.interaction.add_select(slot, on_choose, marks);
                }
            }
            if clipped {
                if style.border_radius > 0.0 {
                    ctx.commands.push(DisplayCommand::PushRoundedClip(rect, style.border_radius));
                } else {
                    ctx.commands.push(DisplayCommand::PushClip(rect));
                }
            }
            let mark = (ctx.commands.len(), ctx.hits.len());
            if let Some(after) = after_box.filter(|_| !hidden) {
                let ax = if let Some(l) = after.left {
                    rect.x + l + after.translate_x
                } else if let Some(r) = after.right {
                    rect.x + rect.width - after.width - r + after.translate_x
                } else {
                    rect.x + after.translate_x
                };
                let ay = if let Some(t) = after.top {
                    rect.y + t
                } else if let Some(b) = after.bottom {
                    rect.y + rect.height - after.height - b
                } else {
                    rect.y
                };
                let after_rect = ComputedRect { x: ax, y: ay, width: after.width, height: after.height };
                let mut after_style = Style::default();
                after_style.border_radius = after.border_radius;
                if after.blur > 0.0 {
                    after_style.box_shadow = Some(aura_layout::BoxShadow {
                        offset_x: 0.0,
                        offset_y: 0.0,
                        blur_radius: after.blur * 2.5,
                        spread_radius: 0.0,
                        color: after.background_color,
                    });
                } else {
                    after_style.background_color = after.background_color;
                }
                ctx.commands.push(DisplayCommand::Quad { rect: after_rect, style: after_style });
            }
            let child_under_hover = under_hover || (is_hovered && *hover_anchor);
            if *hover_anchor {
                ctx.interaction.push_hover_anchor(idx);
            }
            for child in &node.children {
                collect_child(ctx, child, rect.x, rect.y, child_under_hover);
            }
            if *hover_anchor {
                ctx.interaction.pop_hover_anchor();
            }
            ctx.hidden = inherited;
            // The layers over this content paint inside its clip, so they go in before the clip ends.
            if context {
                paint_over(ctx);
            }
            if clipped {
                ctx.commands.push(DisplayCommand::PopClip);
            }
            if let Some(saved) = saved {
                close_context(ctx, saved, z, mark);
            }
        }
        BuiltKind::Scroll { id, style } => {
            // The mark is the view's first command when the frame asks for scroll regions. It is written last, once the
            // content's range is known, so the placeholder pushed here is replaced below.
            let marked = ctx.interaction.scroll_regions;
            let mark_at = ctx.commands.len();
            if marked {
                ctx.commands.push(DisplayCommand::PopClip);
            }
            let inherited = ctx.hidden;
            let hidden = hides(style, inherited);
            ctx.hidden = hidden;
            if !hidden {
                ctx.commands.push(DisplayCommand::Quad { rect, style: style.clone() });
                paint_background(ctx.commands, rect, node);
            }
            let scroll_y = ctx.interaction.scroll_offsets.borrow().get(id).copied().unwrap_or(0.0);
            // Taffy's overflow rect would count a clipped child's content too, so the extent is walked here. The end
            // padding is kept, as Taffy 0.7's content_size had it.
            let max_bottom = content_bottom(ctx.tree, node) + layout.padding.bottom;
            let order = ctx.scrolls.len() as u32;
            ctx.scrolls.push(ScrollTarget {
                id: id.clone(),
                rect,
                content_height: scroll::content_height(max_bottom),
            });
            ctx.commands.push(DisplayCommand::PushClip(rect));
            let content = ctx.commands.len();
            let before = ctx.interaction.paint_marks(ctx.hits.len(), ctx.scrolls.len(), ctx.inputs.len());
            let layers_before = ctx.layers.above.len() + ctx.layers.below.len();
            for child in &node.children {
                collect_child(ctx, child, rect.x, rect.y - scroll_y, under_hover);
            }
            // A hover region the content recorded takes the pointer only inside this view, as a client's copy of it does.
            ctx.interaction.clip_hover_regions(before[3], rect);
            let close = ctx.commands.len();
            ctx.commands.push(DisplayCommand::PopClip);

            let border = [layout.border.top, layout.border.right, layout.border.bottom];
            let bar = scroll::thumb(rect, border, max_bottom, scroll_y).filter(|_| !hidden);
            ctx.hidden = inherited;
            if let Some(bar) = bar {
                ctx.commands.push(DisplayCommand::Quad {
                    rect: bar,
                    style: Style {
                        background_color: Color::rgba(204, 204, 204, 1.0),
                        border_radius: 2.5,
                        ..Default::default()
                    },
                });
            }
            if marked {
                // A client moves the content itself only when nothing in it needs the server: no listener, no state that
                // paint left behind, no marker of another kind, no layer that paints elsewhere. Those are checked here,
                // as paint found them, and `pinned` checks what paint does not record.
                let after = ctx.interaction.paint_marks(ctx.hits.len(), ctx.scrolls.len(), ctx.inputs.len());
                let layers_after = ctx.layers.above.len() + ctx.layers.below.len();
                // A client-resolvable hover slot inside the view is carried with it. Any other hover marker, a select, a pointer
                // box or a nested view is not, so it keeps the view on the server.
                let marker_inside = ctx.commands[content..close].iter().any(|cmd| match cmd {
                    DisplayCommand::Hover(slot) => !slot.local,
                    DisplayCommand::Select(_) | DisplayCommand::Pointer(_) | DisplayCommand::Scroll(_) => true,
                    _ => false,
                });
                // The hit targets are not compared: a click target inside the view is at the offset the client sends before a
                // press, so it needs no client copy. Scroll views and inputs are compared, as paint left them. Hover regions are
                // not: each one left by a local slot is in the frame as that slot's box, and the client moves it with the view.
                let hover_slots = ctx.interaction.hover_slots;
                let local = node.on_layout.is_none()
                    && node.on_pointer.is_none()
                    && !node.children.iter().any(|child| pinned(child, hover_slots))
                    && after[1] == before[1]
                    && after[2] == before[2]
                    && layers_after == layers_before
                    && !marker_inside;
                ctx.commands[mark_at] = DisplayCommand::Scroll(Box::new(scroll::ScrollMark {
                    id: id.clone(),
                    order,
                    rect,
                    border,
                    max_bottom,
                    offset: scroll_y,
                    local,
                    first: (content - mark_at) as u32,
                    end: (close - mark_at) as u32,
                    thumb: bar.is_some(),
                }));
            }
        }
        BuiltKind::TextInput {
            id,
            value,
            placeholder,
            multiline,
            auto_focus,
            focused_style,
            placeholder_style,
            style,
            on_change,
            on_key_down,
        } => {
            let is_focused = ctx.interaction.focused_input.as_deref() == Some(id.as_str());
            let style = if is_focused { focused_style } else { style };
            if hides(style, ctx.hidden) {
                return;
            }
            ctx.commands.push(DisplayCommand::Quad { rect, style: style.clone() });
            let display_text = if value.is_empty() { placeholder.clone() } else { value.clone() };
            let text_style = if value.is_empty() { placeholder_style } else { style };
            let left = layout.padding.left + layout.border.left;
            let right = layout.padding.right + layout.border.right;
            let top = layout.padding.top + layout.border.top;
            let bottom = layout.padding.bottom + layout.border.bottom;
            let width = (rect.width - left - right).max(0.0);
            let height = (rect.height - top - bottom).max(0.0);
            // A normal line box comes from the renderer's measure, which knows the face's metrics; a ratio is a plain product.
            let line_height = if style.line_height == LINE_HEIGHT_NORMAL {
                (ctx.measure_text)("", style.font_size, style.font_weight, style.line_height, style.letter_spacing, None).1
            } else {
                style.font_size * style.line_height
            };
            let text_rect = if *multiline {
                ComputedRect {
                    x: rect.x + left,
                    y: rect.y + top,
                    width,
                    height,
                }
            } else {
                // A single-line input never wraps its value or placeholder. Like a nowrap run, the rect widens to the
                // measured line, so the text is clipped at the box edge instead of breaking.
                let (line, _) = (ctx.measure_text)(&display_text, text_style.font_size, text_style.font_weight, text_style.line_height, text_style.letter_spacing, None);
                ComputedRect {
                    x: rect.x + left,
                    y: rect.y + top + (height - line_height) * 0.5,
                    width: width.max(line + 1.0),
                    height: line_height,
                }
            };
            ctx.commands.push(DisplayCommand::PushClip(rect));
            ctx.commands.push(DisplayCommand::Text {
                rect: text_rect,
                rotation: (style.rotate_deg, rect.x + rect.width * 0.5, rect.y + rect.height * 0.5),
                text: display_text,
                font_size: text_style.font_size,
                font_weight: text_style.font_weight,
                italic: text_style.font_italic,
                underline: text_style.text_underline,
                strikeout: text_style.text_line_through,
                line_height: text_style.line_height,
                letter_spacing: text_style.letter_spacing,
                align: text_style.text_align,
                // The element's opacity fades its text as it fades its box, so the text alpha carries it.
                color: Color { a: text_style.color.a * text_style.opacity, ..text_style.color },
            });
            if is_focused {
                let lh_px = line_height;
                let (last_line, line_idx) = if *multiline {
                    let count = value.split('\n').count().saturating_sub(1);
                    (value.rsplit('\n').next().unwrap_or(""), count)
                } else {
                    (value.as_str(), 0)
                };
                let text_w = if last_line.is_empty() {
                    0.0
                } else {
                    (ctx.measure_text)(last_line, style.font_size, style.font_weight, style.line_height, style.letter_spacing, None).0
                };
                let caret_x = (text_rect.x + text_w).min(text_rect.x + text_rect.width - 2.0);
                let caret_y = text_rect.y + line_idx as f32 * lh_px;
                let caret_color = if style.color.a > 0.1 { style.color } else { Color::BLACK };
                ctx.commands.push(DisplayCommand::Quad {
                    rect: ComputedRect {
                        x: caret_x,
                        y: caret_y,
                        width: 1.5,
                        height: (style.font_size * 1.2).max(14.0),
                    },
                    style: Style {
                        background_color: caret_color,
                        ..Default::default()
                    },
                });
            }
            ctx.commands.push(DisplayCommand::PopClip);
            if id.is_empty() {
                ctx.hits.push(HitTarget { index: ctx.hit_counter, rect, on_click: ClickHandler::inert() });
                return;
            }
            ctx.inputs.push(TextInputTarget {
                id: id.clone(),
                rect,
                value: value.clone(),
                multiline: *multiline,
                auto_focus: *auto_focus,
                on_change: on_change.clone(),
                on_key_down: on_key_down.clone(),
            });
        }
        BuiltKind::Image { key, rgba, width, height, style, on_click, file } => {
            if hides(style, ctx.hidden) {
                return;
            }
            ctx.commands.push(DisplayCommand::Image {
                rect,
                key: *key,
                rgba: Arc::clone(rgba),
                width: *width,
                height: *height,
                border_radius: style.border_radius,
                opacity: style.opacity,
                file: file.clone(),
            });
            if let Some(cb) = on_click {
                ctx.hits.push(HitTarget { index: ctx.hit_counter, rect, on_click: cb.clone() });
            }
        }
        BuiltKind::Paragraph { style, runs, on_click, lines } => {
            let hidden = hides(style, ctx.hidden);
            if !hidden {
                if style.background_color.a > 0.01 || style.border_width > 0.0 || style.border_widths.iter().any(|w| *w > 0.0) || style.box_shadow.is_some() {
                    ctx.commands.push(DisplayCommand::Quad { rect, style: style.clone() });
                }
                paint_background(ctx.commands, rect, node);
                // The container takes no quad index, so the hover pass bookkeeping in the Quad arm is unchanged.
                if let Some(cb) = on_click {
                    ctx.hits.push(HitTarget { index: ctx.hit_counter, rect, on_click: cb.clone() });
                }
            }
            let content = paragraph_content(layout, rect);
            // The runs the box was measured with: after a hover that changed the measure, the hovered ones.
            let runs_base = runs.as_slice();
            let measured = ctx.tree.context(node.taffy_id).and_then(|leaf| leaf.paragraph.clone()).unwrap_or_else(|| Rc::clone(runs));
            let runs = measured.as_slice();
            // Each inline element with a `:hover` state takes a hover id, as a box does.
            let mut ids: Vec<(u64, usize)> = Vec::new();
            let hovers = |run: &'_ InlineRun| {
                let boxes = run.inline_boxes().filter_map(|(_, inline)| inline.hover.as_deref().map(|hover| hover.keys.clone()));
                boxes.chain(run.hover.as_deref().map(|hover| hover.keys.clone())).flatten().collect::<Vec<u64>>()
            };
            for key in runs.iter().flat_map(hovers) {
                if !ids.iter().any(|(known, _)| *known == key) {
                    ids.push((key, ctx.hit_counter));
                    ctx.hit_counter += 1;
                }
            }
            let paragraph = paragraph_lines(lines, runs, style, content, &mut *ctx.measure_text);
            let align = align_share(style);
            note_run_boxes(&union_of_runs(runs, &paragraph, content, align), &mut ctx.boxes);
            let rotation = (style.rotate_deg, rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
            for line in &paragraph.lines {
                let offset = (content.width - line.width).max(0.0) * align;
                for fragment in &line.boxes {
                    let at = |runs: &'_ [InlineRun]| match runs[fragment.run].boxes.get(fragment.slot) {
                        Some(RunBox::Box(inline)) => Some(Rc::clone(inline)),
                        _ => None,
                    };
                    let (Some(inline), Some(base)) = (at(runs), at(runs_base)) else { continue };
                    let now = run_style(&inline.style, inline.hover.as_deref(), &ids, interaction, under_hover);
                    if hides(now, hidden) {
                        continue;
                    }
                    let box_rect = fragment_rect(fragment, line, content, offset);
                    paint_fragment(ctx.commands, interaction, fragment, box_rect, &inline, now, &base.style, &ids);
                    if let Some(cb) = &inline.on_click {
                        ctx.hits.push(HitTarget { index: ctx.hit_counter, rect: box_rect, on_click: cb.clone() });
                    }
                }
                for segment in &line.segments {
                    let run = &runs[segment.run];
                    let text_style = run_style(&run.style, run.hover.as_deref(), &ids, interaction, under_hover);
                    // A hidden run keeps the room its line gave it.
                    if text_style.font_size <= 0.0 || hides(text_style, hidden) {
                        continue;
                    }
                    let seg_rect = ComputedRect {
                        x: content.x + offset + segment.x,
                        y: content.y + line.y + segment.y,
                        width: segment.width,
                        height: segment.height,
                    };
                    let hover = run.hover.as_deref();
                    if let Some(hover) = hover {
                        for key in &hover.keys {
                            interaction.add_hover_region(hover_id(&ids, *key), seg_rect);
                        }
                    }
                    let background = |style: &Style| Style { background_color: style.background_color, ..Default::default() };
                    // A client that resolves hover states needs the quad there even while the run has no background.
                    let may_paint = |hover: &RunHover| hover.styles.iter().chain(&hover.within).any(|s| s.background_color.a > 0.01);
                    let empty_slot = interaction.hover_slots && hover.is_some_and(may_paint);
                    if text_style.background_color.a > 0.01 || empty_slot {
                        if let Some(hover) = hover.filter(|_| interaction.hover_slots) {
                            push_run_slots(ctx.commands, interaction, &runs_base[segment.run].style, hover, &ids, seg_rect, background);
                        }
                        ctx.commands.push(DisplayCommand::Quad { rect: seg_rect, style: background(text_style) });
                    }
                    if let Some(hover) = hover.filter(|_| interaction.hover_slots) {
                        push_run_slots(ctx.commands, interaction, &runs_base[segment.run].style, hover, &ids, seg_rect, Style::clone);
                    }
                    ctx.commands.push(DisplayCommand::Text {
                        // One spare pixel: push_text wraps at the rect width, and measure and paint can round apart.
                        rect: ComputedRect { width: seg_rect.width + 1.0, ..seg_rect },
                        rotation,
                        text: segment.text.clone(),
                        font_size: text_style.font_size,
                        font_weight: text_style.font_weight,
                        italic: text_style.font_italic,
                        underline: text_style.text_underline,
                        strikeout: text_style.text_line_through,
                        line_height: text_style.line_height,
                        letter_spacing: text_style.letter_spacing,
                        align: Align::Start,
                        color: Color { a: text_style.color.a * text_style.opacity, ..text_style.color },
                    });
                    // The box around the text takes its click, unless an element inside the box has one of its own.
                    let around = run.inline_boxes().next_back().and_then(|(_, inline)| inline.on_click.as_ref());
                    let same = |a: &ClickHandler, b: &ClickHandler| a.ptr_eq(b) || (a.key() != 0 && a.key() == b.key());
                    if let Some(cb) = run.on_click.as_ref().filter(|cb| !around.is_some_and(|around| same(around, cb))) {
                        ctx.hits.push(HitTarget { index: ctx.hit_counter, rect: seg_rect, on_click: cb.clone() });
                    }
                    // Each inline element with a pointer handler is a box on each line its text is on.
                    for &(span, x, width) in &segment.pointer {
                        let area = ComputedRect { x: content.x + offset + x, width, ..seg_rect };
                        if interaction.pointer_slots {
                            ctx.commands.push(DisplayCommand::Pointer(area));
                        }
                        // Outermost first, so each is the parent of the next until the scopes drop.
                        let specs = run.pointer[span].specs.iter();
                        let _scopes: Vec<_> = specs.map(|spec| interaction.enter_pointer(Some(spec), area)).collect();
                    }
                }
            }
            // A `:hover` rule that changes how much room a text takes has the box measured again, with the runs as
            // the pointer leaves them. `FrameState` does that and paints once more.
            if !ids.is_empty() {
                let style_now = |style: &Style, hover: Option<&RunHover>| run_style(style, hover, &ids, interaction, under_hover).clone();
                let box_now = |run_box: &RunBox| match run_box {
                    RunBox::Box(inline) if inline.hover.is_some() => {
                        RunBox::Box(Rc::new(InlineBox { style: style_now(&inline.style, inline.hover.as_deref()), ..(**inline).clone() }))
                    }
                    other => other.clone(),
                };
                let now: Vec<InlineRun> = runs_base
                    .iter()
                    .map(|run| InlineRun {
                        style: style_now(&run.style, run.hover.as_deref()),
                        boxes: run.boxes.iter().map(box_now).collect(),
                        ..run.clone()
                    })
                    .collect();
                for run in runs_base {
                    let boxes = run.inline_boxes().map(|(_, inline)| (&inline.style, inline.hover.as_deref()));
                    for (base, hover) in boxes.chain([(&run.style, run.hover.as_deref())]) {
                        let Some(hover) = hover else { continue };
                        if hover.styles.iter().chain(&hover.within).any(|style| !same_box_room(style, base)) {
                            interaction.note_reflow_ids(hover.keys.iter().map(|key| hover_id(&ids, *key)));
                        }
                    }
                }
                if now.iter().zip(runs).any(|(now, was)| !same_room(now, was)) {
                    lines.replace(None);
                    interaction.note_reflow(node.taffy_id, now);
                }
            }
        }
        BuiltKind::Text { text, style, line } => {
            if hides(style, ctx.hidden) {
                return;
            }
            if style.background_color.a > 0.01
                || style.border_width > 0.0
                || style.border_widths.iter().any(|w| *w > 0.0)
                || style.box_shadow.is_some()
            {
                ctx.commands.push(DisplayCommand::Quad { rect, style: style.clone() });
            }
            paint_background(ctx.commands, rect, node);
            let pad_l = match style.padding.left { Val::Px(v) => v, _ => 0.0 };
            let pad_r = match style.padding.right { Val::Px(v) => v, _ => 0.0 };
            let pad_t = match style.padding.top { Val::Px(v) => v, _ => 0.0 };
            let pad_b = match style.padding.bottom { Val::Px(v) => v, _ => 0.0 };
            let text_rect = ComputedRect {
                x: rect.x + pad_l,
                y: rect.y + pad_t,
                width: (rect.width - pad_l - pad_r).max(0.0),
                height: (rect.height - pad_t - pad_b).max(0.0),
            };
            if style.font_size <= 0.0 {
                return;
            }
            let display_text = if style.text_uppercase { text.to_uppercase() } else { text.clone() };
            // A nowrap run keeps the one line its measure reserved, even in a box Taffy made narrower.
            // The renderer wraps any text at its rect width, so the rect widens to the measured line.
            let text_rect = if style.white_space_nowrap {
                let line = line.get().unwrap_or_else(|| {
                    let (width, _) = (ctx.measure_text)(&display_text, style.font_size, style.font_weight, style.line_height, style.letter_spacing, None);
                    line.set(Some(width));
                    width
                });
                ComputedRect { width: text_rect.width.max(line + 1.0), ..text_rect }
            } else {
                text_rect
            };
            ctx.commands.push(DisplayCommand::Text {
                rect: text_rect,
                rotation: (style.rotate_deg, rect.x + rect.width * 0.5, rect.y + rect.height * 0.5),
                text: display_text,
                font_size: style.font_size,
                font_weight: style.font_weight,
                italic: style.font_italic,
                underline: style.text_underline,
                strikeout: style.text_line_through,
                line_height: style.line_height,
                letter_spacing: style.letter_spacing,
                align: style.text_align,
                color: Color { a: style.color.a * style.opacity, ..style.color },
            });
        }
    }
}

/// How far past its cut sides a fragment of an inline box is painted, and past the others clipped.
const CLIP_ROOM: f32 = 100.0;

/// Paints the part of an inline box on one line, and hears the pointer there. A side where the box goes on in another line is
/// cut: the box is painted past it, and clipped there, so neither its border nor its round corners are on that side.
#[allow(clippy::too_many_arguments)]
fn paint_fragment(
    commands: &mut Vec<DisplayCommand>,
    interaction: &InteractionState,
    fragment: &BoxFragment,
    rect: ComputedRect,
    inline: &InlineBox,
    style: &Style,
    base: &Style,
    ids: &[(u64, usize)],
) {
    let hover = inline.hover.as_deref();
    for key in hover.iter().flat_map(|hover| &hover.keys) {
        interaction.add_hover_region(hover_id(ids, *key), rect);
    }
    // An inset ring is drawn as a border.
    let drawn = |style: &Style| Style { border_width: style.border_width.max(style.inset_ring), ..style.clone() };
    let slot = hover.filter(|_| interaction.hover_slots);
    let quad = drawn(style);
    if slot.is_some() || paints_box(&quad) {
        let past = quad.border_radius.min(rect.height * 0.5) + inline_edges(&quad).1.into_iter().fold(0.0, f32::max);
        let widened = |left: f32, right: f32, up: f32| ComputedRect {
            x: rect.x - left,
            y: rect.y - up,
            width: rect.width + left + right,
            height: rect.height + 2.0 * up,
        };
        let cut = !fragment.first || !fragment.last;
        if cut {
            let room = |whole: bool| if whole { CLIP_ROOM } else { 0.0 };
            commands.push(DisplayCommand::PushClip(widened(room(fragment.first), room(fragment.last), CLIP_ROOM)));
        }
        if let Some(hover) = slot {
            push_run_slots(commands, interaction, base, hover, ids, rect, drawn);
        }
        let room = |whole: bool| if whole { 0.0 } else { past };
        commands.push(DisplayCommand::Quad { rect: widened(room(fragment.first), room(fragment.last), 0.0), style: quad });
        if cut {
            commands.push(DisplayCommand::PopClip);
        }
    }
    if !inline.pointer.is_empty() {
        if interaction.pointer_slots {
            commands.push(DisplayCommand::Pointer(rect));
        }
        let _scopes: Vec<_> = inline.pointer.iter().map(|spec| interaction.enter_pointer(Some(spec), rect)).collect();
    }
}

/// The hover id that the paragraph gave the element of `key`.
fn hover_id(ids: &[(u64, usize)], key: u64) -> usize {
    ids.iter().find(|(known, _)| *known == key).map_or(usize::MAX, |(_, id)| *id)
}

/// The style a run or an inline box paints with, `base` with no `:hover`: that of the innermost of its elements under the pointer, else that of a hovered box above.
fn run_style<'a>(
    base: &'a Style,
    hover: Option<&'a RunHover>,
    ids: &[(u64, usize)],
    interaction: &InteractionState,
    under: bool,
) -> &'a Style {
    let Some(hover) = hover else { return base };
    let deepest = hover.keys.iter().rposition(|key| interaction.is_hovered(hover_id(ids, *key)));
    match deepest.and_then(|at| hover.styles.get(at)) {
        Some(style) => style,
        None => hover.within.as_ref().filter(|_| under).unwrap_or(base),
    }
}

/// The hover slots of one command of a run or of an inline box, right before it, with `drawn` giving the command's style from the run's. One
/// element, or one inside another, is what a slot can say; more, or a change of measure or visibility, only the server paints.
fn push_run_slots(
    commands: &mut Vec<DisplayCommand>,
    interaction: &InteractionState,
    base: &Style,
    hover: &RunHover,
    ids: &[(u64, usize)],
    rect: ComputedRect,
    drawn: impl Fn(&Style) -> Style,
) {
    let count = hover.keys.len();
    let local = (count < 2 || (count == 2 && hover.within.is_none()))
        && hover.styles.iter().chain(&hover.within).all(|style| {
            same_box_room(style, base)
                && style.opacity > 0.001
                && (style.visibility_hidden, style.visibility_visible) == (base.visibility_hidden, base.visibility_visible)
        });
    let slot = |slot: HoverSlot| DisplayCommand::Hover(Box::new(slot));
    // The elements around the innermost one take the pointer over this text too.
    for key in hover.keys.iter().take(count.saturating_sub(1)) {
        commands.push(slot(HoverSlot {
            id: hover_id(ids, *key),
            region: Some(rect),
            anchors: Vec::new(),
            base: Style::default(),
            hover: None,
            ancestor: None,
            local: true,
        }));
    }
    let inner = count.checked_sub(1);
    let (anchors, ancestor) = match inner {
        Some(at @ 1..) => (vec![hover_id(ids, hover.keys[at - 1])], hover.styles.get(at - 1)),
        _ => (interaction.hover_anchor_ids(), hover.within.as_ref()),
    };
    commands.push(slot(HoverSlot {
        id: inner.map_or(usize::MAX, |at| hover_id(ids, hover.keys[at])),
        region: inner.map(|_| rect),
        anchors,
        base: drawn(base),
        hover: inner.and_then(|at| hover.styles.get(at)).map(&drawn),
        ancestor: ancestor.map(&drawn),
        local,
    }));
}

/// The hover slot of a quad, or None when no hover style, ancestor-hover style or anchor role can change its paint. The
/// slot is local when every variant paints the same commands as the base (see `same_paint_shape`), so a client can switch
/// the quad's style itself.
fn hover_slot(
    interaction: &InteractionState,
    id: usize,
    rect: ComputedRect,
    base: &Style,
    hover: Option<&Style>,
    ancestor: Option<&Style>,
    anchor: bool,
) -> Option<HoverSlot> {
    if hover.is_none() && ancestor.is_none() && !anchor {
        return None;
    }
    // The quad's style as paint draws it: an inset ring is a border.
    let drawn = |style: &Style| {
        let mut quad = style.clone();
        quad.border_width = quad.border_width.max(quad.inset_ring);
        quad
    };
    let local = hover_is_local(base, hover, ancestor);
    Some(HoverSlot {
        id,
        region: (!base.visibility_hidden && (hover.is_some() || anchor)).then_some(rect),
        anchors: interaction.hover_anchor_ids(),
        base: drawn(base),
        hover: hover.map(drawn),
        ancestor: ancestor.map(drawn),
        local,
    })
}

/// Whether a hover variant paints the same commands as the base in every state: it stays visible at the same opacity or
/// above, stacks and clips the same way, keeps its visibility, and has the same after box. Then only the quad's own
/// style differs between the two, and a client can switch it.
fn same_paint_shape(base: &Style, variant: &Style) -> bool {
    variant.opacity > 0.001
        && variant.z_index == base.z_index
        && (variant.overflow != OverflowMode::Visible) == (base.overflow != OverflowMode::Visible)
        && variant.visibility_hidden == base.visibility_hidden
        && variant.visibility_visible == base.visibility_visible
        && variant.after_box == base.after_box
}

fn paint_background(commands: &mut Vec<DisplayCommand>, rect: ComputedRect, node: &BuiltNode) {
    let Some(image) = &node.background else { return };
    let (x, y) = image.style.background_position.unwrap_or((Val::Px(0.0), Val::Px(0.0)));
    let offset = |position, available| match position {
        Val::Px(px) => px,
        Val::Percent(percent) => available * percent / 100.0,
        _ => 0.0,
    };
    let bitmap = (image.width as f32, image.height as f32);
    let (width, height) = if image.style.background_cover { cover_size(bitmap, rect) } else { bitmap };
    commands.push(DisplayCommand::PushRoundedClip(rect, image.style.border_radius));
    commands.push(DisplayCommand::Image {
        rect: ComputedRect {
            x: rect.x + offset(x, rect.width - width),
            y: rect.y + offset(y, rect.height - height),
            width,
            height,
        },
        key: image.key,
        rgba: Arc::clone(&image.rgba),
        width: image.width,
        height: image.height,
        border_radius: 0.0,
        opacity: image.style.opacity,
        file: image.file.clone(),
    });
    commands.push(DisplayCommand::PopClip);
}

/// The size of a bitmap scaled to cover a box with its aspect kept: the scale that fills the box's tighter side.
fn cover_size(bitmap: (f32, f32), rect: ComputedRect) -> (f32, f32) {
    let (w, h) = bitmap;
    if w <= 0.0 || h <= 0.0 {
        return bitmap;
    }
    let scale = (rect.width / w).max(rect.height / h);
    (w * scale, h * scale)
}

pub(crate) fn find_hit_by_label<'a>(
    commands: &[DisplayCommand],
    hits: &'a [HitTarget],
    label: &str,
) -> Option<&'a HitTarget> {
    for cmd in commands {
        if let DisplayCommand::Text { rect, text, .. } = cmd {
            if text.trim() == label {
                let cx = rect.x + rect.width * 0.5;
                let cy = rect.y + rect.height * 0.5;
                if let Some(hit) = hits.iter().rev().find(|h| h.rect.contains(cx, cy)) {
                    return Some(hit);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::{Element, ImageProps, InlineRun};
    use crate::layout_tree::build_taffy_node;
    use taffy::{compute_leaf_layout, AvailableSpace, Size};
    use crate::calc_tree::calc_value;

    /// Every char is 10px wide and each line is 20px tall.
    fn fake_measure(text: &str, _: f32, _: u16, _: f32, _: f32, _: Option<f32>) -> (f32, f32) {
        (text.chars().count() as f32 * 10.0, 20.0)
    }

    fn paint(
        root: &BuiltNode,
        tree: &CalcTree<TextMeasure>,
        interaction: &InteractionState,
    ) -> (Vec<DisplayCommand>, Vec<HitTarget>) {
        paint_with(root, tree, interaction, &mut fake_measure)
    }

    fn paint_with(
        root: &BuiltNode,
        tree: &CalcTree<TextMeasure>,
        interaction: &InteractionState,
        measure: &mut dyn FnMut(&str, f32, u16, f32, f32, Option<f32>) -> (f32, f32),
    ) -> (Vec<DisplayCommand>, Vec<HitTarget>) {
        let mut commands = Vec::new();
        let mut hits = Vec::new();
        let mut scrolls = Vec::new();
        let mut inputs = Vec::new();
        let mut ctx = CollectCtx {
            tree,
            interaction,
            commands: &mut commands,
            hits: &mut hits,
            scrolls: &mut scrolls,
            inputs: &mut inputs,
            measure_text: measure,
            hit_counter: 0,
            hidden: false,
            layers: Layers::default(),
            boxes: Vec::new(),
        };
        paint_root(&mut ctx, root);
        (commands, hits)
    }

    fn container_background(commands: &[DisplayCommand]) -> Color {
        commands
            .iter()
            .find_map(|cmd| match cmd {
                DisplayCommand::Quad { rect, style } if rect.width == 200.0 => Some(style.background_color),
                _ => None,
            })
            .expect("the container quad is painted")
    }

    #[test]
    fn cover_scales_a_bitmap_to_fill_the_box_side_that_is_tighter() {
        let square = ComputedRect { x: 0.0, y: 0.0, width: 100.0, height: 100.0 };
        // A wide bitmap in a square box fills the height, so it overflows the width, which the clip crops.
        assert_eq!(cover_size((200.0, 100.0), square), (200.0, 100.0));
        // A square bitmap in a wide box fills the width, so it overflows the height.
        let wide = ComputedRect { x: 0.0, y: 0.0, width: 300.0, height: 100.0 };
        assert_eq!(cover_size((100.0, 100.0), wide), (300.0, 300.0));
    }

    #[test]
    fn clickable_image_is_a_hit_target_over_its_box() {
        let image = |on_click| {
            Element::Image(ImageProps {
                key: 7,
                rgba: Arc::new(vec![0; 16]),
                width: 2,
                height: 2,
                style: Style { width: Val::Px(50.0), height: Val::Px(50.0), ..Default::default() },
                on_click,
                file: None,
            })
        };
        let mut tree: CalcTree<TextMeasure> = CalcTree::new();
        let root = build_taffy_node(&mut tree, &image(Some(ClickHandler::new(|| {}))), (400.0, 400.0)).pop().unwrap();
        tree.compute_layout(
            root.taffy_id,
            Size { width: AvailableSpace::Definite(400.0), height: AvailableSpace::Definite(400.0) },
        )
        .unwrap();
        let (_, hits) = paint(&root, &tree, &InteractionState::default());
        assert_eq!(hits.len(), 1, "an image with a handler is a click target");
        assert!(hits[0].rect.contains(25.0, 25.0));
        assert!(!hits[0].rect.contains(75.0, 75.0), "the target is the image's box");

        let mut plain: CalcTree<TextMeasure> = CalcTree::new();
        let root = build_taffy_node(&mut plain, &image(None), (400.0, 400.0)).pop().unwrap();
        plain
            .compute_layout(root.taffy_id, Size { width: AvailableSpace::Definite(400.0), height: AvailableSpace::Definite(400.0) })
            .unwrap();
        assert!(paint(&root, &plain, &InteractionState::default()).1.is_empty(), "an image without a handler is not");
    }

    #[test]
    fn hover_style_survives_a_clickable_child_under_the_cursor() {
        let child = Element::div(
            Style { width: Val::Px(50.0), height: Val::Px(50.0), ..Default::default() },
            Some(ClickHandler::new(|| {})),
            Vec::new(),
        );
        let container = Element::Div {
            style: Style { width: Val::Px(200.0), height: Val::Px(200.0), ..Default::default() },
            hover_style: Some(Style { background_color: Color::rgba(200, 0, 0, 1.0), ..Default::default() }),
            ancestor_hover_style: None,
            hover_anchor: false,
            on_click: None,
            children: vec![child],
        };
        let mut tree: CalcTree<TextMeasure> = CalcTree::new();
        let root = build_taffy_node(&mut tree, &container, (400.0, 400.0)).pop().unwrap();
        tree.compute_layout(
            root.taffy_id,
            Size { width: AvailableSpace::Definite(400.0), height: AvailableSpace::Definite(400.0) },
        )
        .unwrap();

        let mut interaction = InteractionState::default();
        let (commands, hits) = paint(&root, &tree, &interaction);
        assert_eq!(hits.len(), 1, "only the clickable child is a click target");
        assert_eq!(container_background(&commands), Style::default().background_color);

        assert!(interaction.update_hover(25.0, 25.0, &hits));
        let (commands, _) = paint(&root, &tree, &interaction);
        assert_eq!(
            container_background(&commands),
            Color::rgba(200, 0, 0, 1.0),
            "the container keeps its hover style while the cursor is over the child"
        );

        assert!(interaction.update_hover(300.0, 300.0, &hits));
        let (commands, _) = paint(&root, &tree, &interaction);
        assert_eq!(container_background(&commands), Style::default().background_color);
    }

    #[test]
    fn ancestor_hover_style_applies_under_a_hovered_anchor_only() {
        // outer > [row (an anchor) > btn, block]. Hovering the row reaches btn, but hovering the block beside it does not.
        let red = Color::rgba(200, 0, 0, 1.0);
        let btn = Element::Div {
            style: boxed(40.0, 40.0),
            hover_style: None,
            ancestor_hover_style: Some(Style { background_color: red, ..Default::default() }),
            hover_anchor: false,
            on_click: None,
            children: Vec::new(),
        };
        // Padding, not a margin on btn: a top margin would collapse through the row and move it down.
        let row = Element::Div {
            style: Style {
                padding: aura_layout::Edges { top: Val::Px(60.0), left: Val::Px(60.0), ..Default::default() },
                ..boxed(100.0, 100.0)
            },
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: true,
            on_click: None,
            children: vec![btn],
        };
        let block = Element::div(boxed(100.0, 100.0), None, Vec::new());
        let outer = Element::div(boxed(200.0, 200.0), None, vec![row, block]);
        let (tree, root) = crate::runner::layout_frame(&outer, 400.0, 400.0, &mut fake_measure).unwrap();

        // The button is the quad at (60, 60). Its colour is the ancestor-hover red only while an anchor reaches it.
        let btn_colour = |commands: &[DisplayCommand]| {
            commands.iter().find_map(|cmd| match cmd {
                DisplayCommand::Quad { rect, style } if rect.x == 60.0 && rect.y == 60.0 => Some(style.background_color),
                _ => None,
            })
        };
        let mut interaction = InteractionState::default();
        let (_, hits) = paint(&root, &tree, &interaction);
        interaction.update_hover(10.0, 10.0, &hits);
        let (commands, _) = paint(&root, &tree, &interaction);
        assert_eq!(btn_colour(&commands), Some(red), "the pointer over the row reaches btn");

        interaction.update_hover(70.0, 70.0, &hits);
        let (commands, _) = paint(&root, &tree, &interaction);
        assert_eq!(btn_colour(&commands), Some(red), "the pointer over btn itself keeps the row's reach");

        interaction.update_hover(10.0, 150.0, &hits);
        let (commands, _) = paint(&root, &tree, &interaction);
        assert_ne!(btn_colour(&commands), Some(red), "the block beside the row does not hover it");
    }

    fn boxed(w: f32, h: f32) -> Style {
        Style { width: Val::Px(w), height: Val::Px(h), display: aura_layout::DisplayMode::Block, ..Default::default() }
    }

    /// The row and button of the ancestor-hover test, with `btn` given `btn_hover` as its hover style.
    fn anchored_row(btn_hover: Option<Style>) -> Element {
        let btn = Element::Div {
            style: boxed(40.0, 40.0),
            hover_style: btn_hover,
            ancestor_hover_style: Some(Style { background_color: Color::rgba(200, 0, 0, 1.0), ..Default::default() }),
            hover_anchor: false,
            on_click: None,
            children: Vec::new(),
        };
        let row = Element::Div {
            style: Style {
                padding: aura_layout::Edges { top: Val::Px(60.0), left: Val::Px(60.0), ..Default::default() },
                ..boxed(100.0, 100.0)
            },
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: true,
            on_click: None,
            children: vec![btn],
        };
        Element::div(boxed(200.0, 200.0), None, vec![row])
    }

    #[test]
    fn a_frame_asking_for_hover_slots_marks_each_hover_element_before_its_quad() {
        let outer = anchored_row(None);
        let (tree, root) = crate::runner::layout_frame(&outer, 400.0, 400.0, &mut fake_measure).unwrap();
        let slots_of = |commands: &[DisplayCommand]| -> Vec<HoverSlot> {
            commands.iter().filter_map(|c| match c {
                DisplayCommand::Hover(slot) => Some((**slot).clone()),
                _ => None,
            }).collect()
        };

        // Off by default: the local window's list has no markers, so its pixels do not change.
        let (plain, _) = paint(&root, &tree, &InteractionState::default());
        assert!(slots_of(&plain).is_empty());

        let mut interaction = InteractionState::default();
        interaction.hover_slots = true;
        let (commands, hits) = paint(&root, &tree, &interaction);
        let slots = slots_of(&commands);
        assert_eq!(slots.len(), 2, "the anchor and the button");
        // Ids are the quad's paint index: the outer box is 0, the row (the anchor) is 1, the button is 2.
        // The anchor has no anchors above it, and its paint has no variants, so it is local.
        assert_eq!((slots[0].id, slots[0].anchors.clone(), slots[0].local), (1, vec![], true));
        assert!(slots[0].region.is_some());
        // The button is under the anchor: its region is none (no hover style, no anchor role), and its ancestor style is the variant.
        assert_eq!((slots[1].id, slots[1].anchors.clone(), slots[1].local), (2, vec![1], true));
        assert!(slots[1].region.is_none() && slots[1].hover.is_none() && slots[1].ancestor.is_some());
        // A local slot is followed by its quad, and the button's quad is the base style.
        let at = commands.iter().position(|c| matches!(c, DisplayCommand::Hover(s) if s.id == 2)).unwrap();
        assert!(matches!(commands[at + 1], DisplayCommand::Quad { rect, .. } if rect.x == 60.0 && rect.y == 60.0));

        // Hovered under the anchor, the client's style is the one the server would paint.
        interaction.update_hover(10.0, 10.0, &hits);
        let (commands, _) = paint(&root, &tree, &interaction);
        let quad_at = commands.iter().position(|c| matches!(c, DisplayCommand::Quad { rect, .. } if rect.x == 60.0 && rect.y == 60.0)).unwrap();
        assert!(matches!(&commands[quad_at], DisplayCommand::Quad { style, .. } if style.background_color == Color::rgba(200, 0, 0, 1.0)));
    }

    #[test]
    fn a_hover_that_changes_the_paint_shape_is_left_to_the_server() {
        // A z-index on hover makes a stacking context only while hovered, so the client cannot switch the quad alone.
        let hover = Style { background_color: Color::rgba(0, 0, 200, 1.0), z_index: 2, ..Default::default() };
        let outer = anchored_row(Some(hover));
        let (tree, root) = crate::runner::layout_frame(&outer, 400.0, 400.0, &mut fake_measure).unwrap();
        let mut interaction = InteractionState::default();
        interaction.hover_slots = true;
        let (commands, _) = paint(&root, &tree, &interaction);
        let btn = commands
            .iter()
            .find_map(|c| match c {
                DisplayCommand::Hover(slot) if slot.id == 2 => Some((**slot).clone()),
                _ => None,
            })
            .expect("the button's slot (paint index 2)");
        assert!(!btn.local, "the server must paint this one");
        assert!(btn.hover.is_some() && btn.region.is_some(), "a hover style makes the button a hover region");
    }

    #[test]
    fn paragraph_centres_its_line_and_each_link_fragment_keeps_its_click_target() {
        let el = Element::Paragraph {
            style: Style { width: Val::Px(200.0), text_align: Align::Center, ..Default::default() },
            runs: vec![
                InlineRun { text: "Hello ".into(), style: Style::default(), on_click: None, pointer: Box::default(), hover: None, boxes: Box::default() },
                InlineRun { text: "world".into(), style: Style::default(), on_click: Some(ClickHandler::new(|| {})), pointer: Box::default(), hover: None, boxes: Box::default() },
            ],
            on_click: None,
        };
        let mut tree: CalcTree<TextMeasure> = CalcTree::new();
        let root = build_taffy_node(&mut tree, &el, (400.0, 400.0)).pop().unwrap();
        tree.compute_layout_with_measure(
            root.taffy_id,
            Size { width: AvailableSpace::Definite(400.0), height: AvailableSpace::Definite(400.0) },
            |inputs, _, context, style, calcs| {
                let Some(runs) = context.and_then(|tm| tm.paragraph.clone()) else {
                    return compute_leaf_layout(inputs, style, |h, b| calc_value(calcs, h, b), |_, _| Size::ZERO);
                };
                compute_leaf_layout(inputs, style, |h, b| calc_value(calcs, h, b), |known, available| {
                    let max = known.width.or(match available.width {
                        AvailableSpace::Definite(w) => Some(w),
                        _ => None,
                    });
                    let layout = layout_paragraph(&runs, WrapMode::Normal, max, &mut fake_measure);
                    Size { width: known.width.unwrap_or(layout.width), height: known.height.unwrap_or(layout.height) }
                })
            },
        )
        .unwrap();

        let interaction = InteractionState::default();
        let (commands, hits) = paint(&root, &tree, &interaction);
        let texts: Vec<(String, f32)> = commands
            .iter()
            .filter_map(|cmd| match cmd {
                DisplayCommand::Text { rect, text, .. } => Some((text.clone(), rect.x)),
                _ => None,
            })
            .collect();
        // The line is 110px wide, so it starts at (200 - 110) / 2 = 45.
        assert_eq!(texts, vec![("Hello ".to_string(), 45.0), ("world".to_string(), 105.0)]);
        assert_eq!(hits.len(), 1, "only the link has a click target");
        assert_eq!(hits[0].rect.x, 105.0);
    }

    #[test]
    fn a_paragraph_with_a_top_border_paints_its_border_quad() {
        // A block with only a top border, holding text and a link: its runs make a paragraph that still paints the border.
        let runs = vec![
            InlineRun { text: "Have a backup? ".into(), style: Style::default(), on_click: None, pointer: Box::default(), hover: None, boxes: Box::default() },
            InlineRun { text: "Restore".into(), style: Style::default(), on_click: Some(ClickHandler::new(|| {})), pointer: Box::default(), hover: None, boxes: Box::default() },
        ];
        let el = Element::Paragraph {
            style: Style { width: Val::Px(200.0), border_widths: [1.0, 0.0, 0.0, 0.0], border_color: Color::BLACK, ..Default::default() },
            runs,
            on_click: None,
        };
        let (tree, root) = crate::runner::layout_frame(&el, 400.0, 400.0, &mut fake_measure).unwrap();
        let (mut commands, mut hits, mut scrolls, mut inputs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let interaction = InteractionState::default();
        let mut ctx = CollectCtx {
            tree: &tree,
            interaction: &interaction,
            commands: &mut commands,
            hits: &mut hits,
            scrolls: &mut scrolls,
            inputs: &mut inputs,
            measure_text: &mut fake_measure,
            hit_counter: 0,
            hidden: false,
            layers: Layers::default(),
            boxes: Vec::new(),
        };
        paint_root(&mut ctx, &root);
        assert!(
            commands.iter().any(|cmd| matches!(cmd, DisplayCommand::Quad { style, .. } if style.border_widths == [1.0, 0.0, 0.0, 0.0])),
            "the top border is painted: {commands:?}"
        );
    }

    /// Every char is 10.2px wide, so line widths are fractional as they are with real fonts.
    fn fractional_measure(text: &str, _: f32, _: u16, _: f32, _: f32, _: Option<f32>) -> (f32, f32) {
        (text.chars().count() as f32 * 10.2, 20.0)
    }

    #[test]
    fn paragraph_paints_the_line_count_it_measured_after_taffy_rounds_the_box() {
        // "aaaa bbbb" measures 91.8px in a 91.9px box at x = 0.5. Taffy rounds the painted
        // box to 91px, so paint must still fit the single line that measure reserved.
        let el = Element::Div {
            style: Style { width: Val::Px(200.0), height: Val::Px(100.0), ..Default::default() },
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: false,
            on_click: None,
            children: vec![Element::Paragraph {
                style: Style {
                    width: Val::Px(91.9),
                    margin: aura_layout::Edges { left: Val::Px(0.5), ..Default::default() },
                    ..Default::default()
                },
                runs: vec![InlineRun { text: "aaaa bbbb".into(), style: Style::default(), on_click: None, pointer: Box::default(), hover: None, boxes: Box::default() }],
                on_click: None,
            }],
        };
        let mut tree: CalcTree<TextMeasure> = CalcTree::new();
        let root = build_taffy_node(&mut tree, &el, (400.0, 400.0)).pop().unwrap();
        tree.compute_layout_with_measure(
            root.taffy_id,
            Size { width: AvailableSpace::Definite(400.0), height: AvailableSpace::Definite(400.0) },
            |inputs, _, context, style, calcs| {
                let Some(runs) = context.and_then(|tm| tm.paragraph.clone()) else {
                    return compute_leaf_layout(inputs, style, |h, b| calc_value(calcs, h, b), |_, _| Size::ZERO);
                };
                compute_leaf_layout(inputs, style, |h, b| calc_value(calcs, h, b), |known, available| {
                    let max = known.width.or(match available.width {
                        AvailableSpace::Definite(w) => Some(w),
                        _ => None,
                    });
                    let layout = layout_paragraph(&runs, WrapMode::Normal, max, &mut fractional_measure);
                    Size { width: known.width.unwrap_or(layout.width), height: known.height.unwrap_or(layout.height) }
                })
            },
        )
        .unwrap();

        let (commands, _) = paint_with(&root, &tree, &InteractionState::default(), &mut fractional_measure);
        let texts: Vec<&str> = commands
            .iter()
            .filter_map(|cmd| match cmd {
                DisplayCommand::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["aaaa bbbb"]);
    }

    /// 10px glyphs and 20px lines that wrap at `max`, as the renderer does for a span.
    fn wrapping_measure(text: &str, _: f32, _: u16, _: f32, _: f32, max: Option<f32>) -> (f32, f32) {
        let Some(max) = max else { return (text.chars().count() as f32 * 10.0, 20.0) };
        let (mut lines, mut cur) = (1, 0usize);
        for word in text.split(' ') {
            let w = word.chars().count();
            if cur > 0 && (cur + 1 + w) as f32 * 10.0 > max { lines += 1; cur = w; } else { cur = if cur == 0 { w } else { cur + 1 + w }; }
        }
        (max.min(text.chars().count() as f32 * 10.0), lines as f32 * 20.0)
    }

    const LONG: &str = "A sync server keeps your budgets safe and lets you use the app on several devices at once.";

    /// A 200px column holding one span: `nowrap` decides whether the span may wrap.
    fn column_with_span(span: Style) -> Element {
        Element::Div {
            style: Style { width: Val::Px(200.0), ..Default::default() },
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: false,
            on_click: None,
            children: vec![Element::span(span, LONG)],
        }
    }

    #[test]
    fn flex_item_text_measures_the_width_taffy_gives_it() {
        let el = Element::Div {
            style: Style { width: Val::Px(200.0), ..Default::default() },
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: false,
            on_click: None,
            children: vec![Element::span(Style::default(), LONG), Element::span(Style::default(), "Second line.")],
        };
        let (tree, root) = crate::runner::layout_frame(&el, 400.0, 400.0, &mut wrapping_measure).unwrap();
        let first = tree.layout(root.children[0].taffy_id).unwrap();
        let second = tree.layout(root.children[1].taffy_id).unwrap();
        assert_eq!(first.size.height, 100.0, "five 20px lines in the 200px item");
        assert!(second.location.y >= first.location.y + first.size.height, "the next item starts below the wrapped text");
    }

    #[test]
    fn clamped_percent_width_measures_its_paragraph_at_the_clamped_width() {
        // A 143-char paragraph is 2 lines at the 736px that 100% of the 800px column gives, but 3 lines at
        // the 700px max-width clamps it to. The box must be tall enough for the 3 lines it paints.
        const TEXT: &str = "Your notes stay on this device unless you turn on sync. Sync encrypts them end to end and lets you use the app on several devices at once, too.";
        let column = Style {
            width: Val::Px(800.0),
            ..Default::default()
        };
        let boxed = Style {
            width: Val::Percent(100.0),
            max_width: Val::Px(700.0),
            margin: aura_layout::Edges::all(Val::Px(32.0)),
            overflow: OverflowMode::Hidden,
            ..Default::default()
        };
        let paragraph = Element::Paragraph {
            style: Style::default(),
            runs: vec![InlineRun { text: TEXT.into(), style: Style::default(), on_click: None, pointer: Box::default(), hover: None, boxes: Box::default() }],
            on_click: None,
        };
        let el = Element::Div {
            style: column,
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: false,
            on_click: None,
            children: vec![Element::div(boxed, None, vec![paragraph])],
        };
        let (tree, root) = crate::runner::layout_frame(&el, 800.0, 800.0, &mut wrapping_measure).unwrap();
        let child = tree.layout(root.children[0].taffy_id).unwrap();
        assert_eq!(child.size.width, 700.0, "100% clamped by max-width 700px");
        assert_eq!(child.size.height, 60.0, "the paragraph is 3 lines of 20px at 700px");
    }

    #[test]
    fn scroll_content_height_keeps_the_end_padding_below_its_last_child() {
        // A 50px child in a 100px scroll box with 10px bottom padding scrolls to 60px, plus the 12px tail.
        let child = Element::div(Style { height: Val::Px(50.0), ..Default::default() }, None, Vec::new());
        let el = Element::ScrollView(crate::element::ScrollViewProps {
            id: "list".into(),
            style: Style {
                width: Val::Px(100.0),
                height: Val::Px(100.0),
                padding: aura_layout::Edges { bottom: Val::Px(10.0), ..Default::default() },
                ..Default::default()
            },
            children: vec![child],
        });
        let (tree, root) = crate::runner::layout_frame(&el, 400.0, 400.0, &mut fake_measure).unwrap();
        let (mut commands, mut hits, mut scrolls, mut inputs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let interaction = InteractionState::default();
        let mut ctx = CollectCtx {
            tree: &tree,
            interaction: &interaction,
            commands: &mut commands,
            hits: &mut hits,
            scrolls: &mut scrolls,
            inputs: &mut inputs,
            measure_text: &mut fake_measure,
            hit_counter: 0,
            hidden: false,
            layers: Layers::default(),
            boxes: Vec::new(),
        };
        paint_root(&mut ctx, &root);
        assert_eq!(scrolls.len(), 1);
        assert_eq!(scrolls[0].content_height, 72.0, "50px child, 10px end padding, 12px tail");
    }

    #[test]
    fn a_clipped_child_does_not_extend_the_scroll_content_of_an_ancestor() {
        // A 300px child in a 50px box: the box clips it, so the scroll view sees only the 50px box plus the 12px tail.
        // Without the clip the child overflows, and the scroll view scrolls to its bottom.
        let content_height = |overflow: OverflowMode| {
            // The child keeps its 300px, so it overflows the 50px box instead of shrinking into it.
            let tall = Element::div(Style { height: Val::Px(300.0), flex_shrink: 0.0, ..Default::default() }, None, Vec::new());
            let inner = Element::div(Style { height: Val::Px(50.0), overflow, ..Default::default() }, None, vec![tall]);
            let el = Element::ScrollView(crate::element::ScrollViewProps {
                id: "list".into(),
                style: Style { width: Val::Px(100.0), height: Val::Px(100.0), ..Default::default() },
                children: vec![inner],
            });
            let (tree, root) = crate::runner::layout_frame(&el, 400.0, 400.0, &mut fake_measure).unwrap();
            let (mut commands, mut hits, mut scrolls, mut inputs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            let interaction = InteractionState::default();
            let mut ctx = CollectCtx {
                tree: &tree,
                interaction: &interaction,
                commands: &mut commands,
                hits: &mut hits,
                scrolls: &mut scrolls,
                inputs: &mut inputs,
                measure_text: &mut fake_measure,
                hit_counter: 0,
                hidden: false,
                layers: Layers::default(),
                boxes: Vec::new(),
            };
            paint_root(&mut ctx, &root);
            scrolls[0].content_height
        };
        assert_eq!(content_height(OverflowMode::Hidden), 62.0, "the clipping box's 50px and the 12px tail");
        assert_eq!(content_height(OverflowMode::Visible), 312.0, "the unclipped child's 300px and the 12px tail");
    }

    #[test]
    fn a_centred_child_keeps_its_fractional_offset() {
        // A 22.5px line centred in a 28px box sits 2.75px down. Taffy's rounding would move it to 3px.
        let line = Element::div(Style { height: Val::Px(22.5), flex_shrink: 0.0, ..Default::default() }, None, Vec::new());
        let row = Element::div(
            Style {
                display: aura_layout::DisplayMode::Flex,
                flex_direction: aura_layout::FlexDir::Column,
                justify_content: aura_layout::Justify::Center,
                height: Val::Px(28.0),
                ..Default::default()
            },
            None,
            vec![line],
        );
        let (tree, root) = crate::runner::layout_frame(&row, 400.0, 400.0, &mut fake_measure).unwrap();
        assert_eq!(tree.layout(root.children[0].taffy_id).unwrap().location.y, 2.75);
    }

    #[test]
    fn a_scroll_box_reserves_its_bar_only_where_its_content_overflows() {
        // Rows of 50px in a 100px box: two fit and keep the full width, three overflow and give up the bar's 10px.
        let row_width = |rows: usize| {
            let items = (0..rows)
                .map(|_| Element::div(Style { height: Val::Px(50.0), flex_shrink: 0.0, ..Default::default() }, None, Vec::new()))
                .collect();
            let el = Element::ScrollView(crate::element::ScrollViewProps {
                id: "list".into(),
                style: Style {
                    display: aura_layout::DisplayMode::Block,
                    width: Val::Px(100.0),
                    height: Val::Px(100.0),
                    overflow: OverflowMode::Scroll,
                    ..Default::default()
                },
                children: items,
            });
            let (tree, root) = crate::runner::layout_frame(&el, 400.0, 400.0, &mut fake_measure).unwrap();
            tree.layout(root.children[0].taffy_id).unwrap().size.width
        };
        assert_eq!(row_width(2), 100.0, "content that fits keeps the full width");
        assert_eq!(row_width(3), 90.0, "overflowing content gives up the bar's 10px");
    }

    #[test]
    fn calc_takes_its_px_offset_from_the_parent_box() {
        // calc(100% - 64px) of the 1000px parent is 936px; calc(10% + 4px) of it is 104px from the left.
        let child = Element::div(
            Style {
                width: Val::Calc(100.0, -64.0),
                margin: aura_layout::Edges { left: Val::Calc(10.0, 4.0), ..Default::default() },
                ..Default::default()
            },
            None,
            Vec::new(),
        );
        let el = Element::div(Style { width: Val::Px(1000.0), ..Default::default() }, None, vec![child]);
        let (tree, root) = crate::runner::layout_frame(&el, 1000.0, 800.0, &mut fake_measure).unwrap();
        let child = tree.layout(root.children[0].taffy_id).unwrap();
        assert_eq!(child.size.width, 936.0);
        assert_eq!(child.location.x, 104.0);
    }

    #[test]
    fn calc_inset_is_a_percent_of_the_parent_padding_box() {
        // The 200px parent has 20px of padding on the right. left: calc(100% - 9px) is 191px, not 171px, from the
        // padding box.
        let handle = Element::div(
            Style {
                position_absolute: true,
                width: Val::Px(18.0),
                height: Val::Px(10.0),
                inset: aura_layout::Edges { left: Val::Calc(100.0, -9.0), ..aura_layout::Edges::all(Val::Auto) },
                ..Default::default()
            },
            None,
            Vec::new(),
        );
        let parent = Element::div(
            Style {
                width: Val::Px(200.0),
                height: Val::Px(100.0),
                padding: aura_layout::Edges { right: Val::Px(20.0), ..Default::default() },
                ..Default::default()
            },
            None,
            vec![handle],
        );
        let (tree, root) = crate::runner::layout_frame(&parent, 400.0, 400.0, &mut fake_measure).unwrap();
        assert_eq!(tree.layout(root.children[0].taffy_id).unwrap().location.x, 191.0);
    }

    #[test]
    fn display_contents_children_are_direct_flex_items_of_the_parent() {
        // The wrapper has no box, so its two 100px children take the first two slots of the 300px row.
        let fixed = || Element::div(Style { width: Val::Px(100.0), height: Val::Px(10.0), ..Default::default() }, None, Vec::new());
        let wrapper = Element::div(
            Style { display: aura_layout::DisplayMode::Contents, ..Default::default() },
            None,
            vec![fixed(), fixed()],
        );
        let row = Element::div(
            Style {
                display: aura_layout::DisplayMode::Flex,
                flex_direction: aura_layout::FlexDir::Row,
                width: Val::Px(300.0),
                ..Default::default()
            },
            None,
            vec![wrapper],
        );
        let (tree, root) = crate::runner::layout_frame(&row, 300.0, 300.0, &mut fake_measure).unwrap();
        assert_eq!(root.children.len(), 2, "the wrapper adds its children to the row, not a box");
        let x = |i: usize| tree.layout(root.children[i].taffy_id).unwrap().location.x;
        assert_eq!((x(0), x(1)), (0.0, 100.0));
    }

    #[test]
    fn display_contents_text_keeps_its_text_and_loses_its_box() {
        // A span and a paragraph with display:contents have no margin or padding box, so each starts where the last ends.
        let contents = |margin_left: f32, padding_left: f32| Style {
            display: aura_layout::DisplayMode::Contents,
            margin: aura_layout::Edges { left: Val::Px(margin_left), ..Default::default() },
            padding: aura_layout::Edges { left: Val::Px(padding_left), ..Default::default() },
            ..Default::default()
        };
        let span = Element::span(contents(50.0, 10.0), "Hi");
        let paragraph = Element::Paragraph {
            style: contents(50.0, 0.0),
            runs: vec![InlineRun { text: "Yo".into(), style: Style::default(), on_click: None, pointer: Box::default(), hover: None, boxes: Box::default() }],
            on_click: None,
        };
        let fixed = Element::div(Style { width: Val::Px(100.0), height: Val::Px(10.0), ..Default::default() }, None, Vec::new());
        let row = Element::div(
            Style {
                display: aura_layout::DisplayMode::Flex,
                flex_direction: aura_layout::FlexDir::Row,
                width: Val::Px(300.0),
                ..Default::default()
            },
            None,
            vec![span, paragraph, fixed],
        );
        let (tree, root) = crate::runner::layout_frame(&row, 300.0, 300.0, &mut fake_measure).unwrap();
        assert_eq!(root.children.len(), 3, "a text leaf is one node, and the contents box adds none");
        let x = |i: usize| tree.layout(root.children[i].taffy_id).unwrap().location.x;
        assert_eq!(x(0), 0.0, "the span's margin is not a box");
        assert_eq!(tree.layout(root.children[0].taffy_id).unwrap().size.width, 20.0, "Hi is two 10px glyphs, with no padding");
        assert_eq!(x(1), 20.0, "the paragraph starts where the span ends, with no margin");
    }

    #[test]
    fn display_contents_replaced_and_scroll_kinds_take_no_box() {
        // An image and an input with display:contents are gone, as display:none would make them. A scroll view with
        // display:contents flattens its child into the row.
        let contents = Style { display: aura_layout::DisplayMode::Contents, ..Default::default() };
        let fixed = |w: f32| Element::div(Style { width: Val::Px(w), height: Val::Px(10.0), ..Default::default() }, None, Vec::new());
        let image = Element::Image(crate::element::ImageProps {
            key: 1,
            rgba: Arc::new(vec![0; 4]),
            width: 10,
            height: 10,
            style: contents.clone(),
            on_click: None,
            file: None,
        });
        let input = Element::TextInput(crate::element::TextInputProps {
            id: "field".into(),
            value: String::new(),
            placeholder: String::new(),
            multiline: false,
            auto_focus: false,
            focused_style: Style::default(),
            placeholder_style: Style::default(),
            style: contents.clone(),
            on_change: None,
            on_key_down: None,
        });
        let scroll = Element::ScrollView(crate::element::ScrollViewProps {
            id: "list".into(),
            style: contents,
            children: vec![fixed(50.0)],
        });
        let row = Element::div(
            Style {
                display: aura_layout::DisplayMode::Flex,
                flex_direction: aura_layout::FlexDir::Row,
                width: Val::Px(300.0),
                ..Default::default()
            },
            None,
            vec![image, input, scroll, fixed(100.0)],
        );
        let (tree, root) = crate::runner::layout_frame(&row, 300.0, 300.0, &mut fake_measure).unwrap();
        assert_eq!(root.children.len(), 2, "the image and input leave no node, and the scroll view flattens to its child");
        let x = |i: usize| tree.layout(root.children[i].taffy_id).unwrap().location.x;
        assert_eq!((x(0), x(1)), (0.0, 50.0), "the scroll view's child takes the place the scroll view had");
    }

    #[test]
    fn fixed_box_is_placed_against_the_window_not_its_positioned_parent() {
        // The fixed box has inset 0 in a 200x100 parent that sits 100px in. Against that parent it would paint at
        // (100, 100), against the window at (0, 0), and the 400x300 root fills the window.
        let blue = Color::rgba(0, 0, 255, 1.0);
        let red = Color::rgba(255, 0, 0, 1.0);
        let fixed = Element::div(
            Style {
                position_absolute: true,
                position_fixed: true,
                inset: aura_layout::Edges::all(Val::Px(0.0)),
                background_color: red,
                ..Default::default()
            },
            None,
            Vec::new(),
        );
        let parent = Element::div(
            Style {
                width: Val::Px(200.0),
                height: Val::Px(100.0),
                margin: aura_layout::Edges { left: Val::Px(100.0), top: Val::Px(100.0), ..Default::default() },
                padding: aura_layout::Edges::all(Val::Px(20.0)),
                ..Default::default()
            },
            None,
            vec![fixed],
        );
        let el = Element::div(Style { background_color: blue, ..Default::default() }, None, vec![parent]);
        let (tree, root) = crate::runner::layout_frame(&el, 400.0, 300.0, &mut fake_measure).unwrap();
        let (commands, _) = paint(&root, &tree, &InteractionState::default());
        let quads: Vec<(f32, f32, f32, f32)> = commands
            .iter()
            .filter_map(|c| match c {
                DisplayCommand::Quad { rect, .. } => Some((rect.x, rect.y, rect.width, rect.height)),
                _ => None,
            })
            .collect();
        assert_eq!(
            quads,
            vec![
                (0.0, 0.0, 400.0, 300.0),     // the window wrapper
                (0.0, 0.0, 400.0, 300.0),     // the root fills the window
                (100.0, 100.0, 200.0, 100.0), // its parent
                (0.0, 0.0, 400.0, 300.0),     // the fixed box, against the window and not the parent
            ]
        );
    }

    #[test]
    fn modal_backdrop_paints_over_the_page_and_under_its_dialog() {
        // The modal root is fixed, inset 100px, z 1300. Its dialog is listed before the z -1 backdrop, so tree order alone
        // would paint the backdrop over the dialog. The page's z 10 layer sits under the modal. The backdrop covers the
        // window, not the modal.
        let green = Color::rgba(0, 255, 0, 1.0);
        let red = Color::rgba(255, 0, 0, 1.0);
        let dim = Color::rgba(0, 0, 0, 0.5);
        let page = Element::div(
            Style { position_absolute: true, z_index: 10, width: Val::Px(100.0), height: Val::Px(100.0), background_color: green, ..Default::default() },
            None,
            Vec::new(),
        );
        let dialog = Element::div(
            Style { width: Val::Px(100.0), height: Val::Px(100.0), background_color: red, ..Default::default() },
            None,
            Vec::new(),
        );
        let backdrop = Element::div(
            Style {
                position_absolute: true,
                position_fixed: true,
                z_index: -1,
                inset: aura_layout::Edges::all(Val::Px(0.0)),
                background_color: dim,
                ..Default::default()
            },
            None,
            Vec::new(),
        );
        let modal = Element::div(
            Style {
                position_absolute: true,
                position_fixed: true,
                z_index: 1300,
                inset: aura_layout::Edges::all(Val::Px(100.0)),
                ..Default::default()
            },
            None,
            vec![dialog, backdrop],
        );
        let root = Element::div(Style { width: Val::Px(400.0), height: Val::Px(300.0), ..Default::default() }, None, vec![page, modal]);
        let (tree, built) = crate::runner::layout_frame(&root, 400.0, 300.0, &mut fake_measure).unwrap();
        let (commands, _) = paint(&built, &tree, &InteractionState::default());
        let index_of = |colour: Color| {
            commands
                .iter()
                .position(|c| matches!(c, DisplayCommand::Quad { style, .. } if style.background_color == colour))
                .unwrap_or_else(|| panic!("{colour:?} is painted"))
        };
        let (page_at, backdrop_at, dialog_at) = (index_of(green), index_of(dim), index_of(red));
        assert!(page_at < backdrop_at, "the backdrop paints over the page");
        assert!(backdrop_at < dialog_at, "the dialog paints over the backdrop");
        let backdrop_rect = commands.iter().find_map(|c| match c {
            DisplayCommand::Quad { rect, style } if style.background_color == dim => Some((rect.x, rect.y, rect.width, rect.height)),
            _ => None,
        });
        assert_eq!(backdrop_rect, Some((0.0, 0.0, 400.0, 300.0)), "fixed, so it covers the window");
    }

    #[test]
    fn calc_padding_is_a_percent_of_the_parent_content_box() {
        // A leaf, so the padding is resolved by the leaf's own layout: 10% of the 300px parent plus 4px.
        let leaf = Element::div(
            Style {
                width: Val::Px(50.0),
                height: Val::Px(10.0),
                padding: aura_layout::Edges { left: Val::Calc(10.0, 4.0), ..Default::default() },
                ..Default::default()
            },
            None,
            Vec::new(),
        );
        let parent = Element::div(Style { width: Val::Px(300.0), ..Default::default() }, None, vec![leaf]);
        let (tree, root) = crate::runner::layout_frame(&parent, 400.0, 400.0, &mut fake_measure).unwrap();
        assert_eq!(tree.layout(root.children[0].taffy_id).unwrap().padding.left, 34.0);
    }

    #[test]
    fn calc_min_and_max_width_are_percents_of_the_parent_content_box() {
        // In a 300px block: max-width calc(50% - 10px) caps the 400px box at 140px, and min-width calc(100% - 40px)
        // lifts the 100px box to 260px. Block children do not shrink, so the widths are the clamped values.
        let capped = Element::div(
            Style {
                width: Val::Px(400.0),
                height: Val::Px(10.0),
                max_width: Val::Calc(50.0, -10.0),
                ..Default::default()
            },
            None,
            Vec::new(),
        );
        let lifted = Element::div(
            Style {
                width: Val::Px(100.0),
                height: Val::Px(10.0),
                min_width: Val::Calc(100.0, -40.0),
                ..Default::default()
            },
            None,
            Vec::new(),
        );
        let parent = Element::div(
            Style { display: aura_layout::DisplayMode::Block, width: Val::Px(300.0), ..Default::default() },
            None,
            vec![capped, lifted],
        );
        let (tree, root) = crate::runner::layout_frame(&parent, 400.0, 400.0, &mut fake_measure).unwrap();
        let width = |i: usize| tree.layout(root.children[i].taffy_id).unwrap().size.width;
        assert_eq!((width(0), width(1)), (140.0, 260.0));
    }

    /// 50 rows of 20 cells, each cell a div around one span: 2,050 nodes. `calc` gives every cell a calc() width.
    fn bench_tree(calc: bool) -> Element {
        let cell = |i: usize| {
            let width = if calc { Val::Calc(100.0, -4.0) } else { Val::Px(40.0 + (i % 3) as f32) };
            Element::div(
                Style { width, height: Val::Px(20.0), ..Default::default() },
                None,
                vec![Element::span(Style::default(), "cell")],
            )
        };
        let rows = (0..50)
            .map(|_| {
                let row = Style { flex_direction: aura_layout::FlexDir::Row, ..Default::default() };
                Element::div(row, None, (0..20).map(cell).collect())
            })
            .collect();
        Element::div(Style { width: Val::Px(1000.0), ..Default::default() }, None, rows)
    }

    /// Timing only: `cargo test --release bench_layout -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_layout_2050_nodes() {
        for (name, calc) in [("plain", false), ("calc", true)] {
            let el = bench_tree(calc);
            let _ = crate::runner::layout_frame(&el, 1000.0, 800.0, &mut fake_measure);
            let runs = 20;
            let start = std::time::Instant::now();
            for _ in 0..runs {
                let _ = crate::runner::layout_frame(&el, 1000.0, 800.0, &mut fake_measure);
            }
            println!("bench {name}: {:.3} ms per layout_frame over {runs} runs", start.elapsed().as_secs_f64() * 1000.0 / runs as f64);
        }
    }

    #[test]
    fn nowrap_text_paints_the_one_line_it_measured() {
        let el = column_with_span(Style { white_space_nowrap: true, flex_shrink: 0.0, inline: true, ..Default::default() });
        let (tree, root) = crate::runner::layout_frame(&el, 400.0, 400.0, &mut wrapping_measure).unwrap();
        assert_eq!(tree.layout(root.children[0].taffy_id).unwrap().size.height, 20.0, "nowrap measures one line");

        let (commands, _) = paint_with(&root, &tree, &InteractionState::default(), &mut wrapping_measure);
        let painted = commands
            .iter()
            .find_map(|cmd| match cmd {
                DisplayCommand::Text { rect, .. } => Some(rect.width),
                _ => None,
            })
            .expect("the span paints its text");
        let (line, _) = wrapping_measure(LONG, 0.0, 400, 0.0, 0.0, None);
        assert!(painted >= line, "the run paints the line it measured, not a wrap in its narrower box");
    }

    #[test]
    fn single_line_input_paints_its_placeholder_on_one_line() {
        let input = Element::TextInput(crate::element::TextInputProps {
            id: "search".into(),
            value: String::new(),
            placeholder: LONG.into(),
            multiline: false,
            auto_focus: false,
            focused_style: Style::default(),
            placeholder_style: Style::default(),
            style: Style { width: Val::Px(100.0), ..Default::default() },
            on_change: None,
            on_key_down: None,
        });
        let el = Element::Div {
            style: Style { width: Val::Px(200.0), ..Default::default() },
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: false,
            on_click: None,
            children: vec![input],
        };
        let (tree, root) = crate::runner::layout_frame(&el, 400.0, 400.0, &mut wrapping_measure).unwrap();
        let (commands, _) = paint_with(&root, &tree, &InteractionState::default(), &mut wrapping_measure);
        let painted = commands
            .iter()
            .find_map(|cmd| match cmd {
                DisplayCommand::Text { rect, .. } => Some(rect.width),
                _ => None,
            })
            .expect("the placeholder paints its text");
        let (line, _) = wrapping_measure(LONG, 0.0, 400, 0.0, 0.0, None);
        assert!(painted >= line, "the placeholder keeps one line and is clipped at the box, not wrapped");
    }

    /// 9.4px glyphs, each measure rounded up as GDI rounds, so the pieces of a string sum past the string.
    fn rounded_measure(text: &str, _: f32, _: u16, _: f32, _: f32, _: Option<f32>) -> (f32, f32) {
        ((text.chars().count() as f32 * 9.4).ceil(), 20.0)
    }

    #[test]
    fn text_after_a_link_starts_where_the_link_paints_its_end() {
        let link = "learn how to set one up";
        let el = Element::Paragraph {
            style: Style { width: Val::Px(600.0), ..Default::default() },
            runs: vec![
                InlineRun { text: "Otherwise you can ".into(), style: Style::default(), on_click: None, pointer: Box::default(), hover: None, boxes: Box::default() },
                InlineRun { text: link.into(), style: Style::default(), on_click: Some(ClickHandler::new(|| {})), pointer: Box::default(), hover: None, boxes: Box::default() },
                InlineRun { text: " and connect it".into(), style: Style::default(), on_click: None, pointer: Box::default(), hover: None, boxes: Box::default() },
            ],
            on_click: None,
        };
        let (tree, root) = crate::runner::layout_frame(&el, 800.0, 400.0, &mut rounded_measure).unwrap();
        let (commands, hits) = paint_with(&root, &tree, &InteractionState::default(), &mut rounded_measure);
        let fragments: Vec<(String, f32)> = commands
            .iter()
            .filter_map(|cmd| match cmd {
                DisplayCommand::Text { rect, text, .. } => Some((text.clone(), rect.x)),
                _ => None,
            })
            .collect();
        let [(lead, lead_x), (linked, link_x), (tail, tail_x)] = fragments.as_slice() else {
            panic!("one fragment per run, got {fragments:?}");
        };
        assert_eq!(lead, "Otherwise you can ");
        assert_eq!(linked, link);
        assert_eq!(tail, " and connect it");
        assert_eq!(hits[0].rect.x, *link_x);

        // Each fragment starts within a pixel of where the text before it ends. Adding up per-piece widths
        // pushed the link and the tail past that point, so the boundary space showed twice.
        let lead_end = lead_x + rounded_measure(lead, 0.0, 0, 0.0, 0.0, None).0;
        assert!((link_x - lead_end).abs() < 2.0, "the link starts at {link_x}, the lead ends at {lead_end}");
        let link_end = link_x + rounded_measure(link, 0.0, 0, 0.0, 0.0, None).0;
        assert!((tail_x - link_end).abs() < 2.0, "the tail starts at {tail_x}, the link ends at {link_end}");
    }

    #[test]
    fn text_is_painted_at_its_elements_opacity() {
        // A label at opacity 0.75 is drawn 75% over the card, as a browser composites it.
        let el = Element::Span { style: Style { opacity: 0.75, color: Color::BLACK, ..Default::default() }, text: "Homeserver".into() };
        let (tree, root) = crate::runner::layout_frame(&el, 800.0, 400.0, &mut rounded_measure).unwrap();
        let (commands, _) = paint_with(&root, &tree, &InteractionState::default(), &mut rounded_measure);
        let alpha = commands
            .iter()
            .find_map(|cmd| match cmd {
                DisplayCommand::Text { color, .. } => Some(color.a),
                _ => None,
            })
            .expect("a text command");
        assert!((alpha - 0.75).abs() < 1e-6, "the text alpha is {alpha}");
    }
}
