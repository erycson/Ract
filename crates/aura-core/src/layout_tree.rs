//! Builds the Taffy layout tree from declarative `Element` nodes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use aura_layout::{Align, Color, DisplayMode, FlexDir, GridLine, Style, TableRole, Val};
use taffy::prelude::*;
use taffy::TrackSizingFunction;

use crate::calc_tree::CalcTree;
use crate::element::{
    ClickHandler, Element, ImageProps, InlineRun, LayoutHandler, PointerSpec, SelectInfo, TextChangeHandler,
};
use crate::inline::ParagraphLayout;

pub(crate) enum BuiltKind {
    Quad {
        style: Style,
        hover_style: Option<Box<Style>>,
        ancestor_hover_style: Option<Box<Style>>,
        hover_anchor: bool,
        on_click: Option<ClickHandler>,
        /// The options of a `<select>`'s box, when it is one.
        select: Option<SelectInfo>,
    },
    Text {
        text: String,
        style: Style,
        /// The width of its line when it does not wrap, once a paint measured it.
        line: Cell<Option<f32>>,
    },
    Paragraph {
        style: Style,
        runs: Rc<Vec<InlineRun>>,
        on_click: Option<ClickHandler>,
        /// Its lines, once a paint broke them, with the width it broke them at.
        lines: RefCell<Option<(Option<f32>, Rc<ParagraphLayout>)>>,
    },
    Scroll {
        id: String,
        style: Style,
    },
    TextInput {
        id: String,
        value: String,
        placeholder: String,
        multiline: bool,
        auto_focus: bool,
        focused_style: Box<Style>,
        placeholder_style: Box<Style>,
        style: Style,
        on_change: Option<TextChangeHandler>,
        on_key_down: Option<TextChangeHandler>,
    },
    Image {
        key: u64,
        rgba: Arc<Vec<u8>>,
        width: u32,
        height: u32,
        style: Style,
        on_click: Option<ClickHandler>,
        file: Option<Arc<aura_render::AssetFile>>,
    },
}

pub(crate) struct BuiltNode {
    pub taffy_id: NodeId,
    /// The id of the element this box is of, in a retained tree (see `Tags`), or 0.
    pub tag: u32,
    pub on_layout: Option<LayoutHandler>,
    pub on_pointer: Option<PointerSpec>,
    /// The key a scroll request names this box by.
    pub scroll_key: Option<u64>,
    pub background: Option<ImageProps>,
    pub kind: BuiltKind,
    pub children: Vec<BuiltNode>,
}

pub(crate) struct TextMeasure {
    pub text: String,
    pub font_size: f32,
    pub font_weight: u16,
    pub line_height: f32,
    pub letter_spacing: f32,
    pub white_space_nowrap: bool,
    /// Set for a paragraph leaf, which measures its runs instead of `text`.
    pub paragraph: Option<Rc<Vec<InlineRun>>>,
    /// The sizes this text gave since its box was last laid out, with what each was asked for.
    pub seen: Seen,
}

/// The space a text leaf is measured in: the known size and the available one.
pub(crate) type Room = (Size<Option<f32>>, Size<AvailableSpace>);

/// What a text leaf of a retained tree was asked, so that another text can be asked the same.
#[derive(Default)]
pub(crate) enum Seen {
    /// Not kept, or more than a box is worth.
    #[default]
    Unknown,
    Sizes(Vec<(Room, Size<f32>)>),
}

impl Seen {
    /// The most sizes kept. Taffy asks a leaf for a few in one layout.
    const MAX: usize = 12;

    pub(crate) fn note(&mut self, room: Room, size: Size<f32>) {
        if let Self::Sizes(sizes) = self {
            if sizes.len() == Self::MAX {
                *self = Self::Unknown;
            } else if !sizes.iter().any(|(before, _)| *before == room) {
                sizes.push((room, size));
            }
        }
    }
}

/// The box `el` paints becomes known by the id the tree's `tags` have for it.
fn tag(tree: &CalcTree<TextMeasure>, el: &Element, nodes: &mut [BuiltNode]) {
    if let (Some(tag), [node]) = (tree.tag(el), nodes) {
        if !is_contents(el) {
            box_node(node, el).tag = tag;
        }
    }
}

pub(crate) fn build_taffy_node(tree: &mut CalcTree<TextMeasure>, el: &Element, vp: (f32, f32)) -> Vec<BuiltNode> {
    let mut nodes = build_nodes(tree, el, vp);
    tag(tree, el, &mut nodes);
    nodes
}

fn build_nodes(tree: &mut CalcTree<TextMeasure>, el: &Element, vp: (f32, f32)) -> Vec<BuiltNode> {
    match el {
        Element::Background(element, background) => {
            let mut nodes = build_taffy_node(tree, element, vp);
            if let [node] = nodes.as_mut_slice() {
                if !is_contents(element) {
                    box_node(node, element).background = Some(background.clone());
                }
            }
            nodes
        }
        Element::Measured(element, handler) => {
            let mut nodes = build_taffy_node(tree, element, vp);
            if let [node] = nodes.as_mut_slice() {
                if !is_contents(element) {
                    box_node(node, element).on_layout = Some(handler.clone());
                }
            }
            nodes
        }
        Element::Pointer(element, spec) => {
            let mut nodes = build_taffy_node(tree, element, vp);
            if let [node] = nodes.as_mut_slice() {
                if !is_contents(element) {
                    box_node(node, element).on_pointer = Some(spec.clone());
                }
            }
            nodes
        }
        Element::Anchor(element, key) => {
            let mut nodes = build_taffy_node(tree, element, vp);
            if let [node] = nodes.as_mut_slice() {
                if !is_contents(element) {
                    box_node(node, element).scroll_key = Some(*key);
                }
            }
            nodes
        }
        Element::Fragment(items) => items.iter().flat_map(|c| build_taffy_node(tree, c, vp)).collect(),
        Element::Div {
            style,
            hover_style,
            ancestor_hover_style,
            hover_anchor,
            on_click,
            children,
        }
        | Element::Button {
            style,
            hover_style,
            ancestor_hover_style,
            hover_anchor,
            on_click,
            children,
            ..
        } => {
            // Only a button can be a select; a div has none.
            let select = if let Element::Button { select, .. } = el { select.clone() } else { None };
            if style.display == DisplayMode::None {
                return Vec::new();
            }
            if style.display == DisplayMode::Table {
                let hover = HoverFields { hover_style, ancestor_hover_style, hover_anchor: *hover_anchor };
                return vec![build_table(tree, style, hover, on_click, children, vp)];
            }
            if style.display == DisplayMode::Contents {
                // No box of its own: the children lay out as siblings, as a fragment's do.
                return children.iter().flat_map(|c| build_taffy_node(tree, c, vp)).collect();
            }
            let built_children: Vec<BuiltNode> =
                children.iter().flat_map(|c| build_taffy_node(tree, c, vp)).collect();
            let child_ids: Vec<NodeId> = built_children.iter().map(|c| c.taffy_id).collect();
            let mut container_taffy = style.to_taffy_with_viewport(vp.0, vp.1);
            let row_has_auto_left = style.flex_direction == aura_layout::FlexDir::Row
                && style.gap > 0.0
                && child_ids.iter().skip(1).any(|cid| {
                    tree.style(*cid)
                        .map(|s| s.margin.left.is_auto())
                        .unwrap_or(false)
                });
            if row_has_auto_left {
                container_taffy.gap.width = taffy::style::LengthPercentage::length(0.0);
                for cid in child_ids.iter().skip(1) {
                    if let Ok(mut cs) = tree.style(*cid).cloned() {
                        if cs.margin.left == taffy::style::LengthPercentageAuto::length(0.0) {
                            cs.margin.left = taffy::style::LengthPercentageAuto::length(style.gap);
                            let _ = tree.set_style(*cid, cs);
                        }
                    }
                }
            }
            // A block containing only floats and positioned children can place its
            // left and right floats on one row. Keep DOM paint and hit-test order.
            let mut layout_ids = child_ids;
            if matches!(style.display, DisplayMode::Unspecified | DisplayMode::Block)
                && style.height != Val::Auto
            {
                let mut left = Vec::new();
                let mut right = Vec::new();
                let mut positioned = Vec::new();
                for child in &built_children {
                    let child_style = built_style(&child.kind);
                    if child_style.position_absolute {
                        positioned.push(child.taffy_id);
                    } else {
                        match child_style.float {
                            Some(aura_layout::FloatSide::Left) => left.push(child.taffy_id),
                            Some(aura_layout::FloatSide::Right) => right.push(child.taffy_id),
                            _ => break,
                        }
                    }
                }
                if left.len() + right.len() > 0
                    && left.len() + right.len() + positioned.len() == built_children.len()
                {
                    container_taffy.display = Display::Flex;
                    container_taffy.flex_direction = FlexDirection::Row;
                    container_taffy.align_items = AlignItems::FLEX_START;
                    let spacer = tree.new_leaf(taffy::Style { flex_grow: 1.0, ..Default::default() }).unwrap();
                    left.push(spacer);
                    left.extend(right.into_iter().rev());
                    left.extend(positioned);
                    layout_ids = left;
                }
            }
            // A block box stacks its children as a column, and CSS collapses the margins between its block siblings.
            if style.display == DisplayMode::Unspecified
                && matches!(container_taffy.display, Display::Flex)
                && matches!(container_taffy.flex_direction, FlexDirection::Column)
            {
                collapse_sibling_margins(tree, &built_children);
            }
            let taffy_id = tree.new_with_children(container_taffy, &layout_ids).unwrap();
            vec![BuiltNode {
                taffy_id,
                tag: 0,
                on_layout: None,
                on_pointer: None,
                scroll_key: None,
                background: None,
                kind: BuiltKind::Quad {
                    style: style.clone(),
                    hover_style: hover_style.clone().map(Box::new),
                    ancestor_hover_style: ancestor_hover_style.clone().map(Box::new),
                    hover_anchor: *hover_anchor,
                    on_click: on_click.clone(),
                    select: select.clone(),
                },
                children: built_children,
            }]
        }
        Element::ScrollView(props) => {
            // With no box there is nothing to scroll: the children lay out where it was, as a display:contents div's do.
            if props.style.display == DisplayMode::Contents {
                return props.children.iter().flat_map(|c| build_taffy_node(tree, c, vp)).collect();
            }
            let built_children: Vec<BuiltNode> = props
                .children
                .iter()
                .flat_map(|c| build_taffy_node(tree, c, vp))
                .collect();
            let child_ids: Vec<NodeId> = built_children.iter().map(|c| c.taffy_id).collect();
            let taffy_id = tree.new_with_children(props.style.to_taffy_with_viewport(vp.0, vp.1), &child_ids).unwrap();
            vec![BuiltNode {
                taffy_id,
                tag: 0,
                on_layout: None,
                on_pointer: None,
                scroll_key: None,
                background: None,
                kind: BuiltKind::Scroll {
                    id: props.id.clone(),
                    style: props.style.clone(),
                },
                children: built_children,
            }]
        }
        Element::TextInput(props) => {
            // A replaced element with display:contents has no box, the same as display:none.
            if matches!(props.style.display, DisplayMode::None | DisplayMode::Contents) {
                return Vec::new();
            }
            let mut taffy_style = props.style.to_taffy_with_viewport(vp.0, vp.1);
            if matches!(props.style.height, Val::Auto) {
                let h = if props.multiline {
                    180.0
                } else {
                    props.style.font_size * 1.5 + 16.0
                };
                taffy_style.size.height = Dimension::length(h);
            }
            if matches!(props.style.width, Val::Auto) {
                taffy_style.size.width = if props.multiline {
                    Dimension::percent(1.0)
                } else {
                    Dimension::length(240.0)
                };
            }
            let taffy_id = tree.new_leaf(taffy_style).unwrap();
            vec![BuiltNode {
                taffy_id,
                tag: 0,
                on_layout: None,
                on_pointer: None,
                scroll_key: None,
                background: None,
                kind: BuiltKind::TextInput {
                    id: props.id.clone(),
                    value: props.value.clone(),
                    placeholder: props.placeholder.clone(),
                    multiline: props.multiline,
                    auto_focus: props.auto_focus,
                    focused_style: Box::new(props.focused_style.clone()),
                    placeholder_style: Box::new(props.placeholder_style.clone()),
                    style: props.style.clone(),
                    on_change: props.on_change.clone(),
                    on_key_down: props.on_key_down.clone(),
                },
                children: Vec::new(),
            }]
        }
        Element::Image(props) => {
            // A replaced element with display:contents has no box, the same as display:none.
            if props.style.display == DisplayMode::Contents {
                return Vec::new();
            }
            let mut taffy_style = props.style.to_taffy_with_viewport(vp.0, vp.1);
            taffy_style.flex_shrink = 0.0;
            // An unset side follows the set one through the natural aspect ratio, as CSS sizes a replaced element.
            // shortcut: an SVG rasterizes into a square or stretched bitmap, so its ratio here is not its intrinsic one; upgrade by carrying the intrinsic size in ImageProps.
            let (natural_w, natural_h) = (props.width as f32, props.height as f32);
            if matches!(props.style.width, Val::Auto) {
                let width = match props.style.height {
                    Val::Px(height) if natural_h > 0.0 => height * natural_w / natural_h,
                    _ => natural_w,
                };
                taffy_style.size.width = Dimension::length(width);
                taffy_style.min_size.width = LengthPercentageAuto::length(width);
            }
            if matches!(props.style.height, Val::Auto) {
                let height = match props.style.width {
                    Val::Px(width) if natural_w > 0.0 => width * natural_h / natural_w,
                    _ => natural_h,
                };
                taffy_style.size.height = Dimension::length(height);
            }
            let taffy_id = tree.new_leaf(taffy_style).unwrap();
            vec![BuiltNode {
                taffy_id,
                tag: 0,
                on_layout: None,
                on_pointer: None,
                scroll_key: None,
                background: None,
                kind: BuiltKind::Image {
                    key: props.key,
                    rgba: Arc::clone(&props.rgba),
                    width: props.width,
                    height: props.height,
                    style: props.style.clone(),
                    on_click: props.on_click.clone(),
                    file: props.file.clone(),
                },
                children: Vec::new(),
            }]
        }
        Element::Paragraph { style, runs, on_click } => {
            if style.display == DisplayMode::None {
                return Vec::new();
            }
            let text_style;
            let style = if style.display == DisplayMode::Contents {
                text_style = contents_text_style(style);
                &text_style
            } else {
                style
            };
            let mut taffy_style = style.to_taffy_with_viewport(vp.0, vp.1);
            if style.white_space_nowrap {
                taffy_style.flex_shrink = 0.0;
            } else {
                taffy_style.flex_shrink = 1.0;
                taffy_style.min_size.width = LengthPercentageAuto::length(0.0);
            }
            let runs = Rc::new(runs.clone());
            let taffy_id = tree
                .new_leaf_with_context(
                    taffy_style,
                    TextMeasure {
                        text: String::new(),
                        font_size: style.font_size,
                        font_weight: style.font_weight,
                        line_height: style.line_height,
                        letter_spacing: style.letter_spacing,
                        white_space_nowrap: style.white_space_nowrap,
                        paragraph: Some(Rc::clone(&runs)),
                        seen: if tree.retained { Seen::Sizes(Vec::new()) } else { Seen::Unknown },
                    },
                )
                .unwrap();
            vec![BuiltNode {
                taffy_id,
                tag: 0,
                on_layout: None,
                on_pointer: None,
                scroll_key: None,
                background: None,
                kind: BuiltKind::Paragraph {
                    style: style.clone(),
                    runs,
                    on_click: on_click.clone(),
                    lines: RefCell::default(),
                },
                children: Vec::new(),
            }]
        }
        Element::Span { style, text } => {
            let text_style;
            let style = if style.display == DisplayMode::Contents {
                text_style = contents_text_style(style);
                &text_style
            } else {
                style
            };
            let mut taffy_style = style.to_taffy_with_viewport(vp.0, vp.1);
            if style.white_space_nowrap {
                taffy_style.flex_shrink = 0.0;
            } else {
                taffy_style.flex_shrink = 1.0;
                taffy_style.min_size.width = LengthPercentageAuto::length(0.0);
            }
            let taffy_id = if style.font_size <= 0.0 {
                tree.new_leaf(taffy_style)
            } else {
                tree.new_leaf_with_context(
                    taffy_style,
                    TextMeasure {
                        text: text.clone(),
                        font_size: style.font_size,
                        font_weight: style.font_weight,
                        line_height: style.line_height,
                        letter_spacing: style.letter_spacing,
                        white_space_nowrap: style.white_space_nowrap,
                        paragraph: None,
                        seen: if tree.retained { Seen::Sizes(Vec::new()) } else { Seen::Unknown },
                    },
                )
            }.unwrap();
            vec![BuiltNode {
                taffy_id,
                tag: 0,
                on_layout: None,
                on_pointer: None,
                scroll_key: None,
                background: None,
                kind: BuiltKind::Text {
                    text: text.clone(),
                    style: style.clone(),
                    line: Cell::new(None),
                },
                children: Vec::new(),
            }]
        }
    }
}

fn track_auto() -> TrackSizingFunction {
    TrackSizingFunction { min: MinTrackSizingFunction::auto(), max: MaxTrackSizingFunction::auto() }
}

fn track_px(px: f32) -> TrackSizingFunction {
    TrackSizingFunction { min: MinTrackSizingFunction::length(px), max: MaxTrackSizingFunction::length(px) }
}

/// A track at least `px` long, which grows with its content.
fn track_at_least(px: f32) -> TrackSizingFunction {
    TrackSizingFunction { min: MinTrackSizingFunction::length(px), max: MaxTrackSizingFunction::auto() }
}

fn track_fr() -> TrackSizingFunction {
    TrackSizingFunction { min: MinTrackSizingFunction::auto(), max: MaxTrackSizingFunction::fr(1.0) }
}

/// A row's track. Its `height` or `min-height` is the least it takes, and its content can make it taller.
fn row_track(height: Option<f32>) -> TrackSizingFunction {
    height.map_or_else(track_auto, track_at_least)
}

pub(crate) fn built_style(kind: &BuiltKind) -> &Style {
    match kind {
        BuiltKind::Quad { style, .. } | BuiltKind::Text { style, .. }
        | BuiltKind::Paragraph { style, .. } | BuiltKind::Scroll { style, .. }
        | BuiltKind::TextInput { style, .. } | BuiltKind::Image { style, .. } => style,
    }
}

/// Whether a built child is a box in its parent's block flow: not text, not an inline box, and not out of the flow.
fn in_block_flow(node: &BuiltNode) -> bool {
    let style = built_style(&node.kind);
    !matches!(node.kind, BuiltKind::Text { .. }) && !style.position_absolute && !style.inline && !style.inline_row
}

/// Collapses the vertical margins between adjacent block siblings as CSS block flow does: the two facing margins leave
/// one gap of the larger. The gap moves to the lower sibling's top, so the flow's first and last margins are unchanged.
// shortcut: positive margins only, a negative one keeps adding; a parent does not collapse with its first or last child, upgrade with Taffy's Display::Block.
fn collapse_sibling_margins(tree: &mut CalcTree<TextMeasure>, children: &[BuiltNode]) {
    for pair in children.windows(2) {
        if !in_block_flow(&pair[0]) || !in_block_flow(&pair[1]) {
            continue;
        }
        let (Ok(upper), Ok(lower)) = (tree.style(pair[0].taffy_id).cloned(), tree.style(pair[1].taffy_id).cloned()) else {
            continue;
        };
        let (
            taffy::style::ExpandedLengthPercentageAuto::Length(bottom),
            taffy::style::ExpandedLengthPercentageAuto::Length(top),
        ) = (upper.margin.bottom.expand(), lower.margin.top.expand())
        else {
            continue;
        };
        if bottom < 0.0 || top < 0.0 {
            continue;
        }
        let mut upper = upper;
        upper.margin.bottom = LengthPercentageAuto::length(0.0);
        let mut lower = lower;
        lower.margin.top = LengthPercentageAuto::length(bottom.max(top));
        let _ = tree.set_style(pair[0].taffy_id, upper);
        let _ = tree.set_style(pair[1].taffy_id, lower);
    }
}

/// Writes each calc() in the built styles into the tree as a handle, which the tree resolves during layout.
pub(crate) fn assign_calc(tree: &mut CalcTree<TextMeasure>, node: &BuiltNode) {
    let style = built_style(&node.kind);
    let sides = |e: &aura_layout::Edges| [e.top, e.right, e.bottom, e.left];
    let sized = [style.width, style.height, style.min_width, style.min_height, style.max_width, style.max_height, style.flex_basis];
    let has_calc = sized
        .iter()
        .chain(sides(&style.margin).iter())
        .chain(sides(&style.padding).iter())
        .chain(sides(&style.inset).iter())
        .any(|v| matches!(v, Val::Calc(..)));
    if has_calc {
        let mut ts = tree.style(node.taffy_id).unwrap().clone();
        if let Some(d) = calc_of(tree, style.width, Dimension::calc) { ts.size.width = d; }
        if let Some(d) = calc_of(tree, style.height, Dimension::calc) { ts.size.height = d; }
        if let Some(d) = calc_of(tree, style.min_width, LengthPercentageAuto::calc) { ts.min_size.width = d; }
        if let Some(d) = calc_of(tree, style.min_height, LengthPercentageAuto::calc) { ts.min_size.height = d; }
        if let Some(d) = calc_of(tree, style.max_width, LengthPercentageAuto::calc) { ts.max_size.width = d; }
        if let Some(d) = calc_of(tree, style.max_height, LengthPercentageAuto::calc) { ts.max_size.height = d; }
        if let Some(d) = calc_of(tree, style.flex_basis, Dimension::calc) { ts.flex_basis = d; }
        let (m, p, i) = (style.margin, style.padding, style.inset);
        for (slot, v) in [(&mut ts.margin.top, m.top), (&mut ts.margin.right, m.right), (&mut ts.margin.bottom, m.bottom), (&mut ts.margin.left, m.left)] {
            if let Some(l) = calc_of(tree, v, LengthPercentageAuto::calc) { *slot = l; }
        }
        for (slot, v) in [(&mut ts.padding.top, p.top), (&mut ts.padding.right, p.right), (&mut ts.padding.bottom, p.bottom), (&mut ts.padding.left, p.left)] {
            if let Some(l) = calc_of(tree, v, LengthPercentage::calc) { *slot = l; }
        }
        for (slot, v) in [(&mut ts.inset.top, i.top), (&mut ts.inset.right, i.right), (&mut ts.inset.bottom, i.bottom), (&mut ts.inset.left, i.left)] {
            if let Some(l) = calc_of(tree, v, LengthPercentageAuto::calc) { *slot = l; }
        }
        let _ = tree.set_style(node.taffy_id, ts);
    }
    for child in &node.children {
        assign_calc(tree, child);
    }
}

/// A calc() value as a handle of the tree, in the length type a style field takes.
fn calc_of<T>(tree: &mut CalcTree<TextMeasure>, v: Val, make: fn(taffy::CalcHandle) -> T) -> Option<T> {
    match v {
        Val::Calc(pct, px) => Some(make(tree.calc(pct, px))),
        _ => None,
    }
}

/// Whether the element is `display: contents`. Its wrappers must not reach the child it flattens into.
fn is_contents(el: &Element) -> bool {
    element_style(el).is_some_and(|s| s.display == DisplayMode::Contents)
}

/// The style of a text leaf with `display: contents`. Its box goes: margin, padding, size, background and border. Its text
/// keeps the font, colour, wrapping and visibility, which a box-less element still passes to its text.
pub(crate) fn contents_text_style(style: &Style) -> Style {
    Style {
        inline: style.inline,
        color: style.color,
        font_size: style.font_size,
        font_weight: style.font_weight,
        font_italic: style.font_italic,
        line_height: style.line_height,
        letter_spacing: style.letter_spacing,
        text_align: style.text_align,
        text_uppercase: style.text_uppercase,
        text_underline: style.text_underline,
        text_line_through: style.text_line_through,
        text_overflow_ellipsis: style.text_overflow_ellipsis,
        white_space_nowrap: style.white_space_nowrap,
        visibility_hidden: style.visibility_hidden,
        visibility_visible: style.visibility_visible,
        ..Style::default()
    }
}

/// The style of an element's box, looking through its wrappers. None for a fragment, which has no box.
fn element_style(el: &Element) -> Option<&Style> {
    match el {
        Element::Div { style, .. }
        | Element::Button { style, .. }
        | Element::Paragraph { style, .. }
        | Element::Span { style, .. } => Some(style),
        Element::ScrollView(props) => Some(&props.style),
        Element::TextInput(props) => Some(&props.style),
        Element::Image(props) => Some(&props.style),
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => element_style(inner),
        Element::Fragment(_) => None,
    }
}

fn children_of(el: &Element) -> &[Element] {
    match el {
        Element::Div { children, .. } | Element::Button { children, .. } => children,
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) | Element::Background(inner, _) => children_of(inner),
        _ => &[],
    }
}

fn flatten_children<'a>(children: &'a [Element], out: &mut Vec<&'a Element>) {
    for child in children {
        match child {
            Element::Fragment(items) => flatten_children(items, out),
            other => out.push(other),
        }
    }
}

/// A child of a table or row that is not a table part and holds only whitespace. CSS drops it.
fn is_blank_text(el: &Element) -> bool {
    matches!(el, Element::Span { text, .. } if text.trim().is_empty())
}

/// A table cell, or consecutive stray children of a row that share one anonymous cell (CSS 2.1 17.2.1).
enum TableCell<'a> {
    Element(&'a Element),
    Anonymous(Vec<&'a Element>),
}

/// A cell placed on the grid: its first row and column, its spans, and the vertical-align it lays out by.
struct Placed<'a> {
    row: usize,
    col: usize,
    cols: usize,
    rows: usize,
    align: Align,
    cell: TableCell<'a>,
}

struct TableRowIn<'a> {
    /// 0 for a header group, 1 for the body and 2 for a footer group.
    section: u8,
    /// The larger of the row's `height` and `min-height`.
    height: Option<f32>,
    /// The row's vertical-align, or else its row group's, which its cells inherit.
    align: Option<Align>,
    /// The row group the row is in, as an index into `TableParts::groups`.
    group: Option<usize>,
    /// The row's element, whose box it paints. None for the anonymous row of loose cells.
    el: Option<&'a Element>,
    cells: Vec<TableCell<'a>>,
}

#[derive(Default)]
struct TableParts<'a> {
    rows: Vec<TableRowIn<'a>>,
    groups: Vec<&'a Element>,
    /// Each column's span and width, from the `col` and `colgroup` elements in document order.
    cols: Vec<(usize, Option<f32>)>,
    top_captions: Vec<&'a Element>,
    bottom_captions: Vec<&'a Element>,
}

fn push_table_cell<'a>(cells: &mut Vec<TableCell<'a>>, el: &'a Element, is_cell: bool) {
    if is_cell {
        cells.push(TableCell::Element(el));
    } else if let Some(TableCell::Anonymous(items)) = cells.last_mut() {
        items.push(el);
    } else {
        cells.push(TableCell::Anonymous(vec![el]));
    }
}

/// The cells of a row. Fragments and display:none children are skipped, and the rest are cells or strays.
fn row_cells<'a>(row: &'a Element) -> Vec<TableCell<'a>> {
    let mut items = Vec::new();
    flatten_children(children_of(row), &mut items);
    let mut cells = Vec::new();
    for el in items {
        let Some(style) = element_style(el) else { continue };
        match style.display {
            DisplayMode::None | DisplayMode::TableRole(TableRole::Column | TableRole::ColumnGroup) => continue,
            _ if is_blank_text(el) => continue,
            _ => {}
        }
        let is_cell = style.display == DisplayMode::TableRole(TableRole::Cell);
        push_table_cell(&mut cells, el, is_cell);
    }
    cells
}

/// A row's height: its `height` or `min-height`, whichever is larger.
fn row_height(style: &Style) -> Option<f32> {
    [style.height, style.min_height]
        .into_iter()
        .filter_map(|v| match v {
            Val::Px(px) => Some(px),
            _ => None,
        })
        .reduce(f32::max)
}

/// A `col` or `colgroup` element's span and width. Each spanned column takes the width.
fn col_spec(style: &Style) -> (usize, Option<f32>) {
    let span = style.grid_column.as_ref().map_or(1, |g| usize::from(g.span()));
    let width = match style.width {
        Val::Px(px) => Some(px),
        _ => None,
    };
    (span, width)
}

/// Collects the rows, row groups, columns and captions of a table or row group, in document order.
/// Loose cells form anonymous rows. `group` and `group_align` belong to the enclosing row group.
fn collect_table_parts<'a>(
    children: &'a [Element],
    section: u8,
    group: Option<usize>,
    group_align: Option<Align>,
    parts: &mut TableParts<'a>,
) {
    let mut items = Vec::new();
    flatten_children(children, &mut items);
    let mut loose: Option<TableRowIn<'a>> = None;
    for el in items {
        let Some(style) = element_style(el) else { continue };
        if is_blank_text(el) {
            continue;
        }
        match style.display {
            DisplayMode::None => {}
            DisplayMode::TableRole(TableRole::Column) => parts.cols.push(col_spec(style)),
            // A column group with col children takes its columns from them, and otherwise is a column (or span) itself.
            DisplayMode::TableRole(TableRole::ColumnGroup) => {
                let mut kids = Vec::new();
                flatten_children(children_of(el), &mut kids);
                let cols: Vec<(usize, Option<f32>)> = kids
                    .iter()
                    .filter_map(|kid| element_style(kid))
                    .filter(|kid| kid.display == DisplayMode::TableRole(TableRole::Column))
                    .map(col_spec)
                    .collect();
                if cols.is_empty() {
                    parts.cols.push(col_spec(style));
                } else {
                    parts.cols.extend(cols);
                }
            }
            DisplayMode::TableRole(TableRole::Row) => {
                parts.rows.extend(loose.take());
                parts.rows.push(TableRowIn {
                    section,
                    height: row_height(style),
                    align: style.vertical_align.or(group_align),
                    group,
                    el: Some(el),
                    cells: row_cells(el),
                });
            }
            DisplayMode::TableRole(role @ (TableRole::RowGroup | TableRole::HeaderGroup | TableRole::FooterGroup)) => {
                parts.rows.extend(loose.take());
                let section = match role {
                    TableRole::HeaderGroup => 0,
                    TableRole::FooterGroup => 2,
                    _ => section,
                };
                let id = parts.groups.len();
                parts.groups.push(el);
                collect_table_parts(children_of(el), section, Some(id), style.vertical_align.or(group_align), parts);
            }
            DisplayMode::TableRole(TableRole::Caption) => {
                if style.caption_bottom {
                    parts.bottom_captions.push(el);
                } else {
                    parts.top_captions.push(el);
                }
            }
            _ => {
                let is_cell = style.display == DisplayMode::TableRole(TableRole::Cell);
                let row = loose.get_or_insert_with(|| TableRowIn {
                    section,
                    height: None,
                    align: group_align,
                    group,
                    el: None,
                    cells: Vec::new(),
                });
                push_table_cell(&mut row.cells, el, is_cell);
            }
        }
    }
    parts.rows.extend(loose);
}

/// Places a laid-out table part on the table's grid, 1-based as Taffy counts lines.
fn place_in_grid(tree: &mut CalcTree<TextMeasure>, id: NodeId, (row, col): (usize, usize), (cols, rows): (usize, usize)) {
    let Ok(mut style) = tree.style(id).cloned() else { return };
    style.grid_row = Line { start: line(row as i16), end: span(rows as u16) };
    style.grid_column = Line { start: line(col as i16), end: span(cols as u16) };
    let _ = tree.set_style(id, style);
}

/// Aligns a cell's content by its vertical-align, along the axis its flow runs. A column cell centres on its main
/// axis. A row cell centres each item on the cross axis, and a wrapping row also centres its lines.
fn align_cell(tree: &mut CalcTree<TextMeasure>, id: NodeId, align: Align) {
    let Ok(mut style) = tree.style(id).cloned() else { return };
    // shortcut: baseline aligns as top, upgrade when cells in a row share a text baseline.
    let (justify, cross, lines) = match align {
        Align::Center => (JustifyContent::CENTER, AlignItems::CENTER, AlignContent::CENTER),
        Align::End => (JustifyContent::FLEX_END, AlignItems::FLEX_END, AlignContent::FLEX_END),
        _ => (JustifyContent::FLEX_START, AlignItems::FLEX_START, AlignContent::FLEX_START),
    };
    match style.flex_direction {
        FlexDirection::Column | FlexDirection::ColumnReverse => style.justify_content = justify,
        _ => {
            style.align_items = cross;
            if style.flex_wrap == FlexWrap::Wrap {
                style.align_content = lines;
            }
        }
    }
    let _ = tree.set_style(id, style);
}

/// A paragraph cell is two boxes. The box keeps the cell's padding, border, background and size, is a column, and is
/// what the vertical-align centres. The text inside it keeps the inline layout and paints no box of its own.
fn split_paragraph_cell(tree: &mut CalcTree<TextMeasure>, node: BuiltNode) -> BuiltNode {
    let BuiltNode { taffy_id: text_id, tag, on_layout, on_pointer, scroll_key, background, kind, children } = node;
    let BuiltKind::Paragraph { style, runs, on_click, lines } = kind else {
        return BuiltNode { taffy_id: text_id, tag, on_layout, on_pointer, scroll_key, background, kind, children };
    };
    let Ok(mut text) = tree.style(text_id).cloned() else {
        let kind = BuiltKind::Paragraph { style, runs, on_click, lines };
        return BuiltNode { taffy_id: text_id, tag, on_layout, on_pointer, scroll_key, background, kind, children };
    };
    let zero = taffy::style::LengthPercentage::length(0.0);
    let zero_auto = taffy::style::LengthPercentageAuto::length(0.0);
    let auto = taffy::style::LengthPercentageAuto::auto();
    let mut box_style = text.clone();
    box_style.display = Display::Flex;
    box_style.flex_direction = FlexDirection::Column;
    box_style.flex_wrap = FlexWrap::NoWrap;
    text.padding = taffy::Rect { top: zero, right: zero, bottom: zero, left: zero };
    text.border = taffy::Rect { top: zero, right: zero, bottom: zero, left: zero };
    text.margin = taffy::Rect { top: zero_auto, right: zero_auto, bottom: zero_auto, left: zero_auto };
    text.inset = taffy::Rect { top: auto, right: auto, bottom: auto, left: auto };
    text.position = Position::Relative;
    text.size = Size { width: Dimension::auto(), height: Dimension::auto() };
    text.min_size = Size { width: LengthPercentageAuto::length(0.0), height: LengthPercentageAuto::auto() };
    text.max_size = Size { width: LengthPercentageAuto::auto(), height: LengthPercentageAuto::auto() };
    text.flex_grow = 0.0;
    text.flex_shrink = 1.0;
    text.flex_basis = Dimension::auto();
    text.align_self = None;
    let _ = tree.set_style(text_id, text);
    let box_id = tree.new_with_children(box_style, &[text_id]).unwrap();
    let text_style = Style { background_color: Color::TRANSPARENT, border_width: 0.0, box_shadow: None, ..style.clone() };
    let text_node = BuiltNode {
        taffy_id: text_id,
        tag: 0,
        on_layout: None,
        on_pointer: None,
        scroll_key: None,
        background: None,
        kind: BuiltKind::Paragraph { style: text_style, runs, on_click: None, lines },
        children: Vec::new(),
    };
    BuiltNode {
        taffy_id: box_id,
        tag,
        on_layout,
        on_pointer,
        scroll_key,
        background,
        kind: BuiltKind::Quad { style, hover_style: None, ancestor_hover_style: None, hover_anchor: false, on_click, select: None },
        children: vec![text_node],
    }
}

/// The hover parts of a `Div` or `Button`, which the table builders carry over to the box they make.
#[derive(Clone, Copy)]
struct HoverFields<'a> {
    hover_style: &'a Option<Style>,
    ancestor_hover_style: &'a Option<Style>,
    hover_anchor: bool,
}

/// A table part's box: its style, hover style, click handler and background image, looking through wrappers.
struct PartBox<'a> {
    style: &'a Style,
    hover_style: Option<&'a Style>,
    ancestor_hover_style: Option<&'a Style>,
    hover_anchor: bool,
    on_click: Option<&'a ClickHandler>,
    select: Option<&'a SelectInfo>,
    background: Option<&'a ImageProps>,
    on_layout: Option<&'a LayoutHandler>,
    on_pointer: Option<&'a PointerSpec>,
    scroll_key: Option<u64>,
}

fn part_box(el: &Element) -> Option<PartBox<'_>> {
    match el {
        Element::Div { style, hover_style, ancestor_hover_style, hover_anchor, on_click, .. }
        | Element::Button { style, hover_style, ancestor_hover_style, hover_anchor, on_click, .. } => Some(PartBox {
            style,
            hover_style: hover_style.as_ref(),
            ancestor_hover_style: ancestor_hover_style.as_ref(),
            hover_anchor: *hover_anchor,
            on_click: on_click.as_ref(),
            select: match el {
                Element::Button { select, .. } => select.as_ref(),
                _ => None,
            },
            background: None,
            on_layout: None,
            on_pointer: None,
            scroll_key: None,
        }),
        Element::Anchor(inner, key) => part_box(inner).map(|part| PartBox { scroll_key: Some(*key), ..part }),
        Element::Background(inner, image) => part_box(inner).map(|part| PartBox { background: Some(image), ..part }),
        Element::Measured(inner, handler) => part_box(inner).map(|part| PartBox { on_layout: Some(handler), ..part }),
        Element::Pointer(inner, spec) => part_box(inner).map(|part| PartBox { on_pointer: Some(spec), ..part }),
        _ => None,
    }
}

/// Whether a box paints anything of its own: a background, a border or a shadow.
pub(crate) fn paints_box(style: &Style) -> bool {
    style.background_color.a > 0.01
        || style.border_width > 0.0
        || style.border_widths.iter().any(|w| *w > 0.0)
        || style.box_shadow.is_some()
        || !style.gradients.is_empty()
        || style.background_image.is_some()
        || style.backdrop_blur > 0.0
}

/// A table row's or row group's box: a grid item that spans its rows and every column, so it paints behind the cells
/// and takes the click. None when the box has nothing to paint.
// shortcut: the cells are grid items beside this box, not its children, so `tr:hover td` does not reach them; upgrade when cells nest in their row box.
fn part_box_node(
    tree: &mut CalcTree<TextMeasure>,
    el: &Element,
    first_row: usize,
    rows: usize,
    cols: usize,
) -> Option<BuiltNode> {
    let part = part_box(el)?;
    // A box a layout callback or a pointer handler watches is kept even when it paints nothing, so a synchronous read of the
    // row gets its rect, and the pointer finds its box.
    let paints = paints_box(part.style) || part.background.is_some() || part.on_click.is_some() || part.hover_style.is_some();
    if !paints && part.on_layout.is_none() && part.on_pointer.is_none() && part.scroll_key.is_none() {
        return None;
    }
    let taffy_id = tree.new_leaf(taffy::Style::default()).unwrap();
    place_in_grid(tree, taffy_id, (first_row, 1), (cols, rows));
    Some(BuiltNode {
        taffy_id,
        tag: 0,
        on_layout: part.on_layout.cloned(),
        on_pointer: part.on_pointer.cloned(),
        scroll_key: part.scroll_key,
        background: part.background.cloned(),
        kind: BuiltKind::Quad {
            style: part.style.clone(),
            hover_style: part.hover_style.cloned().map(Box::new),
            ancestor_hover_style: part.ancestor_hover_style.cloned().map(Box::new),
            hover_anchor: part.hover_anchor,
            on_click: part.on_click.cloned(),
            select: part.select.cloned(),
        },
        children: Vec::new(),
    })
}

/// A table without a width is as wide as its content (CSS fit-content). Such a table is wrapped by `shrink_table`.
fn table_wraps(style: &Style) -> bool {
    style.display == DisplayMode::Table && style.width == Val::Auto && !style.position_absolute
}

/// The node that paints an element's box. A table without a width is wrapped, so its box is the table inside.
fn box_node<'n>(node: &'n mut BuiltNode, element: &Element) -> &'n mut BuiltNode {
    match part_box(element) {
        Some(part) if table_wraps(part.style) => &mut node.children[0],
        _ => node,
    }
}

/// A table without a width sits in a row box that gives it its max-content width, capped by the space the box has.
/// Taffy's block layout ignores align-self, so this is what makes the table shrink in a block parent too. The box
/// takes the table's margin, flex and position, and centres the table between auto margins.
fn shrink_table(tree: &mut CalcTree<TextMeasure>, style: &Style, table: BuiltNode) -> BuiltNode {
    if !table_wraps(style) {
        return table;
    }
    let Ok(mut inner) = tree.style(table.taffy_id).cloned() else { return table };
    let is_auto = |m: taffy::style::LengthPercentageAuto| m.is_auto();
    let justify = match (is_auto(inner.margin.left), is_auto(inner.margin.right)) {
        (true, true) => JustifyContent::CENTER,
        (true, false) => JustifyContent::FLEX_END,
        _ => JustifyContent::FLEX_START,
    };
    let outer = taffy::Style {
        display: Display::Flex,
        justify_content: justify,
        margin: inner.margin,
        align_self: inner.align_self,
        flex_grow: inner.flex_grow,
        flex_shrink: inner.flex_shrink,
        flex_basis: inner.flex_basis,
        position: inner.position,
        inset: inner.inset,
        ..Default::default()
    };
    let zero_auto = taffy::style::LengthPercentageAuto::length(0.0);
    let auto = taffy::style::LengthPercentageAuto::auto();
    inner.margin = taffy::Rect { top: zero_auto, right: zero_auto, bottom: zero_auto, left: zero_auto };
    inner.align_self = (style.height == Val::Auto).then_some(AlignSelf::FLEX_START);
    inner.flex_grow = 0.0;
    inner.flex_shrink = 1.0;
    inner.flex_basis = Dimension::auto();
    inner.position = Position::Relative;
    inner.inset = taffy::Rect { top: auto, right: auto, bottom: auto, left: auto };
    let _ = tree.set_style(table.taffy_id, inner);
    let taffy_id = tree.new_with_children(outer, &[table.taffy_id]).unwrap();
    // The box paints nothing. It keeps the float, which the parent's layout reads from it.
    BuiltNode {
        taffy_id,
        tag: 0,
        on_layout: None,
        on_pointer: None,
        scroll_key: None,
        background: None,
        kind: BuiltKind::Quad {
            select: None,
            style: Style { float: style.float, ..Style::default() },
            hover_style: None,
            ancestor_hover_style: None,
            hover_anchor: false,
            on_click: None,
        },
        children: vec![table],
    }
}

/// A `display: table` box with no table cells is a block that shrinks to its content, so a clearfix or a
/// centring wrapper takes no more space than its content needs.
fn block_table(
    tree: &mut CalcTree<TextMeasure>,
    style: &Style,
    hover: HoverFields,
    on_click: &Option<ClickHandler>,
    children: &[Element],
    vp: (f32, f32),
) -> BuiltNode {
    // shortcut: children of a cell-less table stack as block boxes, not as one anonymous cell of inline content, upgrade when inline text in it flows.
    let kids: Vec<BuiltNode> = children.iter().flat_map(|c| build_taffy_node(tree, c, vp)).collect();
    let child_ids: Vec<NodeId> = kids.iter().map(|k| k.taffy_id).collect();
    let mut container = style.to_taffy_with_viewport(vp.0, vp.1);
    container.display = Display::Flex;
    let taffy_id = tree.new_with_children(container, &child_ids).unwrap();
    BuiltNode {
        taffy_id,
        tag: 0,
        on_layout: None,
        on_pointer: None,
        scroll_key: None,
        background: None,
        kind: BuiltKind::Quad {
            select: None,
            style: style.clone(),
            hover_style: hover.hover_style.clone().map(Box::new),
            ancestor_hover_style: hover.ancestor_hover_style.clone().map(Box::new),
            hover_anchor: hover.hover_anchor,
            on_click: on_click.clone(),
        },
        children: kids,
    }
}

/// Lays out a `display: table` box as a CSS grid of its cells. Rows and row groups have no box of their own, so the
/// boxes they paint are grid items spanning them, placed before the cells. Every row shares the column tracks, as
/// table columns do.
fn build_table<'a>(
    tree: &mut CalcTree<TextMeasure>,
    style: &Style,
    hover: HoverFields,
    on_click: &Option<ClickHandler>,
    children: &'a [Element],
    vp: (f32, f32),
) -> BuiltNode {
    let mut parts = TableParts::default();
    collect_table_parts(children, 1, None, None, &mut parts);
    parts.rows.sort_by_key(|row| row.section);
    if !parts.rows.iter().any(|row| row.cells.iter().any(|cell| matches!(cell, TableCell::Element(_)))) {
        let block = block_table(tree, style, hover, on_click, children, vp);
        return shrink_table(tree, style, block);
    }
    let row_count = parts.rows.len();
    // Each group's rows, as (first row, count) in the sorted rows. A group's rows are contiguous after the sort.
    let mut group_span: Vec<Option<(usize, usize)>> = vec![None; parts.groups.len()];
    for (r, row) in parts.rows.iter().enumerate() {
        if let Some(g) = row.group {
            let (first, count) = group_span[g].get_or_insert((r, 0));
            *count = r + 1 - *first;
        }
    }

    // Each cell takes the first column its row has free, after rowspans from earlier rows. Its colspan
    // and rowspan come from `grid-column: span N` and `grid-row: span N`, which the bridge sets from the
    // colspan and rowspan attributes.
    let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); row_count];
    let mut placed: Vec<Placed<'a>> = Vec::new();
    let mut row_meta: Vec<(Option<&'a Element>, Option<f32>)> = Vec::with_capacity(row_count);
    let mut ncols = 0;
    for (r, row) in parts.rows.into_iter().enumerate() {
        row_meta.push((row.el, row.height));
        let row_align = row.align;
        let mut col = 0;
        for cell in row.cells {
            let (cs, rs, own) = match &cell {
                TableCell::Element(el) => element_style(el).map_or((1, 1, None), |s| {
                    let span_of = |grid: Option<&GridLine>| grid.map_or(1, |g| usize::from(g.span()));
                    (span_of(s.grid_column.as_ref()), span_of(s.grid_row.as_ref()), s.vertical_align)
                }),
                TableCell::Anonymous(_) => (1, 1, None),
            };
            let rs = rs.min(row_count - r);
            while (col..col + cs).any(|c| occupied[r].get(c).copied().unwrap_or(false)) {
                col += 1;
            }
            for occ in occupied.iter_mut().skip(r).take(rs) {
                if occ.len() < col + cs {
                    occ.resize(col + cs, false);
                }
                occ[col..col + cs].iter_mut().for_each(|slot| *slot = true);
            }
            ncols = ncols.max(col + cs);
            placed.push(Placed { row: r, col, cols: cs, rows: rs, align: own.or(row_align).unwrap_or(Align::Start), cell });
            col += cs;
        }
    }

    let top = parts.top_captions.len();
    let bottom = parts.bottom_captions.len();
    let col_widths: Vec<Option<f32>> = parts
        .cols
        .iter()
        .flat_map(|&(span, width)| std::iter::repeat(width).take(span))
        .collect();
    let ncols = ncols.max(col_widths.len()).max(1);

    // table-layout: fixed takes column widths from the col elements, then from the first row's cells, then an
    // equal share of the width. Otherwise each column is at least its col width and grows with its cells.
    let fixed = style.table_fixed && style.width != Val::Auto;
    let column_tracks: Vec<TrackSizingFunction> = (0..ncols)
        .map(|c| {
            let width = col_widths.get(c).copied().flatten();
            if fixed {
                let cell_width = placed.iter().find_map(|p| match &p.cell {
                    TableCell::Element(el) if p.row == 0 && p.col == c && p.cols == 1 => match element_style(el)?.width {
                        Val::Px(px) => Some(px),
                        _ => None,
                    },
                    _ => None,
                });
                width.or(cell_width).map_or_else(track_fr, track_px)
            } else {
                width.map_or_else(track_auto, track_at_least)
            }
        })
        .collect();
    let row_tracks: Vec<TrackSizingFunction> = (0..top)
        .map(|_| track_auto())
        .chain(row_meta.iter().map(|(_, height)| row_track(*height)))
        .chain((0..bottom).map(|_| track_auto()))
        .collect();

    let mut container = style.to_taffy_with_viewport(vp.0, vp.1);
    // to_taffy aligns the tracks to the start, which would stop the columns from sharing the table width.
    container.justify_content = JustifyContent::NORMAL;
    container.display = Display::Grid;
    // shortcut: border-collapse only drops the spacing, not the merging of cell borders, upgrade when cells have borders.
    let spacing = if style.border_collapse { 0.0 } else { style.border_spacing.unwrap_or(2.0) };
    container.gap = Size {
        width: LengthPercentage::length(spacing),
        height: LengthPercentage::length(spacing),
    };
    container.grid_template_columns = column_tracks.into_iter().map(GridTemplateComponent::Single).collect();
    container.grid_template_rows = row_tracks.into_iter().map(GridTemplateComponent::Single).collect();
    // A table without a height has no spare height to give its rows, even in a box that is taller than it.
    if style.height == Val::Auto {
        container.align_content = AlignContent::FLEX_START;
    }

    let mut kids: Vec<BuiltNode> = Vec::new();
    for (i, caption) in parts.top_captions.iter().enumerate() {
        for node in build_taffy_node(tree, caption, vp) {
            place_in_grid(tree, node.taffy_id, (i + 1, 1), (ncols, 1));
            kids.push(node);
        }
    }
    // The row groups and then the rows paint before any cell, so a cell that spans into the next row paints over them.
    for (g, span) in group_span.iter().enumerate() {
        let Some((first, count)) = *span else { continue };
        if let Some(node) = part_box_node(tree, parts.groups[g], top + first + 1, count, ncols) {
            kids.push(node);
        }
    }
    for (r, (el, _)) in row_meta.iter().enumerate() {
        if let Some(el) = el {
            if let Some(node) = part_box_node(tree, el, top + r + 1, 1, ncols) {
                kids.push(node);
            }
        }
    }
    for p in placed {
        let nodes = match p.cell {
            TableCell::Element(el) => build_taffy_node(tree, el, vp),
            TableCell::Anonymous(items) => {
                // shortcut: stray content lays out as wrapping flex items, not as inline text, upgrade when cells hold inline content.
                let anon = Element::Div {
                    style: Style {
                        display: DisplayMode::TableRole(TableRole::Cell),
                        flex_direction: FlexDir::Row,
                        flex_wrap: true,
                        ..Default::default()
                    },
                    hover_style: None,
                    ancestor_hover_style: None,
                    hover_anchor: false,
                    on_click: None,
                    children: items.into_iter().cloned().collect(),
                };
                build_taffy_node(tree, &anon, vp)
            }
        };
        for node in nodes {
            let node = split_paragraph_cell(tree, node);
            place_in_grid(tree, node.taffy_id, (top + p.row + 1, p.col + 1), (p.cols, p.rows));
            align_cell(tree, node.taffy_id, p.align);
            kids.push(node);
        }
    }
    for (i, caption) in parts.bottom_captions.iter().enumerate() {
        for node in build_taffy_node(tree, caption, vp) {
            place_in_grid(tree, node.taffy_id, (top + row_count + i + 1, 1), (ncols, 1));
            kids.push(node);
        }
    }

    let child_ids: Vec<NodeId> = kids.iter().map(|k| k.taffy_id).collect();
    let taffy_id = tree.new_with_children(container, &child_ids).unwrap();
    let grid = BuiltNode {
        taffy_id,
        tag: 0,
        on_layout: None,
        on_pointer: None,
        scroll_key: None,
        background: None,
        kind: BuiltKind::Quad {
            select: None,
            style: style.clone(),
            hover_style: hover.hover_style.clone().map(Box::new),
            ancestor_hover_style: hover.ancestor_hover_style.clone().map(Box::new),
            hover_anchor: hover.hover_anchor,
            on_click: on_click.clone(),
        },
        children: kids,
    };
    shrink_table(tree, style, grid)
}

#[cfg(test)]
mod table_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::events::InteractionState;
    use crate::paint::{paint_root, CollectCtx, Layers};
    use crate::runner::layout_frame;
    use aura_layout::{GridEdge, GridTrack};

    fn measure(text: &str) -> (f32, f32) {
        (text.chars().count() as f32 * 10.0, 20.0)
    }

    fn text(s: &str) -> Element {
        Element::span(Style::default(), s)
    }

    fn role(role: TableRole) -> Style {
        Style { display: DisplayMode::TableRole(role), ..Default::default() }
    }

    fn cell(children: Vec<Element>) -> Element {
        Element::div(role(TableRole::Cell), None, children)
    }

    fn spanning_cell(children: Vec<Element>, grid_column: Option<GridLine>, grid_row: Option<GridLine>) -> Element {
        let style = Style { display: DisplayMode::TableRole(TableRole::Cell), grid_column, grid_row, ..Default::default() };
        Element::div(style, None, children)
    }

    fn row(cells: Vec<Element>) -> Element {
        Element::div(role(TableRole::Row), None, cells)
    }

    fn table(style: Style, parts: Vec<Element>) -> Element {
        Element::div(Style { display: DisplayMode::Table, ..style }, None, parts)
    }

    fn layout(el: &Element) -> (CalcTree<TextMeasure>, BuiltNode) {
        layout_frame(el, 400.0, 400.0, &mut |t: &str, _: f32, _: u16, _: f32, _: f32, _: Option<f32>| measure(t))
            .expect("the element has content")
    }

    /// A table without a width is laid out in a row box that gives it its width. The table is the box's child.
    fn table_of(mut root: BuiltNode) -> BuiltNode {
        let is_row_box = matches!(&root.kind, BuiltKind::Quad { style, .. } if style.display == DisplayMode::Unspecified)
            && root.children.len() == 1
            && matches!(&root.children[0].kind, BuiltKind::Quad { style, .. } if style.display == DisplayMode::Table);
        if is_row_box {
            root.children.pop().unwrap()
        } else {
            root
        }
    }

    fn rect_of(taffy: &CalcTree<TextMeasure>, node: &BuiltNode) -> (f32, f32, f32, f32) {
        let l = taffy.layout(node.taffy_id).unwrap();
        (l.location.x, l.location.y, l.size.width, l.size.height)
    }

    /// The table's laid out root, and the (x, y, width, height) of each of its direct children in order.
    fn laid_out(el: &Element) -> (CalcTree<TextMeasure>, BuiltNode, Vec<(f32, f32, f32, f32)>) {
        let (taffy, root) = layout(el);
        let root = table_of(root);
        let rects = root.children.iter().map(|c| rect_of(&taffy, c)).collect();
        (taffy, root, rects)
    }

    /// Clicks at (x, y) through the hit targets of `el`, and reports whether a handler ran.
    fn click_at(el: &Element, x: f32, y: f32) -> bool {
        let (taffy, root) = layout(el);
        let interaction = InteractionState::default();
        let (mut commands, mut hits, mut scrolls, mut inputs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut measure_fn = |t: &str, _: f32, _: u16, _: f32, _: f32, _: Option<f32>| measure(t);
        let mut cctx = CollectCtx {
            tree: &taffy,
            interaction: &interaction,
            commands: &mut commands,
            hits: &mut hits,
            scrolls: &mut scrolls,
            inputs: &mut inputs,
            measure_text: &mut measure_fn,
            hit_counter: 0,
            hidden: false,
            layers: Layers::default(),
            boxes: Vec::new(),
        };
        paint_root(&mut cctx, &root);
        match hits.iter().rev().find(|h| h.rect.contains(x, y)) {
            Some(hit) => {
                hit.click();
                true
            }
            None => false,
        }
    }

    /// The y of a node's first child, relative to the node.
    fn first_child_y(taffy: &CalcTree<TextMeasure>, node: &BuiltNode) -> f32 {
        taffy.layout(node.children[0].taffy_id).unwrap().location.y
    }

    #[test]
    fn cells_of_a_row_sit_side_by_side_with_the_spacing_between() {
        // Modernizr's displaytable probe: two table-cell children of a table are two columns.
        let el = table(Style::default(), vec![row(vec![cell(vec![text("A")]), cell(vec![text("B")])])]);
        let (_, _, rects) = laid_out(&el);
        let (a, b) = (rects[0], rects[1]);
        assert!(b.0 > a.0, "the second cell is to the right of the first");
        assert_eq!(a.1, b.1, "the cells share a row");
        assert_eq!(b.0, a.0 + a.2 + 2.0, "the cells are separated by the default 2px border-spacing");
    }

    #[test]
    fn cells_stretch_to_the_row_height_so_their_backgrounds_fill_it() {
        let red = Color::rgba(255, 0, 0, 1.0);
        let short = Element::div(Style { background_color: red, ..role(TableRole::Cell) }, None, vec![text("A")]);
        let tall = Element::div(Style { background_color: red, ..role(TableRole::Cell) }, None, vec![text("B"), text("C")]);
        let el = table(Style::default(), vec![row(vec![short, tall])]);
        let (_, _, rects) = laid_out(&el);
        assert_eq!(rects[0].3, 40.0, "the short cell is as tall as the row");
        assert_eq!(rects[1].3, 40.0, "the tall cell is the row's height");
    }

    #[test]
    fn cell_contents_centre_by_the_vertical_align_they_inherit_or_set() {
        let middle_row = Element::div(
            Style { vertical_align: Some(Align::Center), ..role(TableRole::Row) },
            None,
            vec![
                cell(vec![text("A")]),
                Element::div(Style { vertical_align: Some(Align::Start), ..role(TableRole::Cell) }, None, vec![text("B")]),
                cell(vec![text("C"), text("D")]),
            ],
        );
        let (taffy, root) = layout(&table(Style::default(), vec![middle_row]));
        let root = table_of(root);
        let (inherits, own, tall) = (&root.children[0], &root.children[1], &root.children[2]);
        assert_eq!(first_child_y(&taffy, inherits), 10.0, "the cell takes the row's middle: (40 - 20) / 2");
        assert_eq!(first_child_y(&taffy, own), 0.0, "a cell's own vertical-align wins over the row's");
        assert_eq!(first_child_y(&taffy, tall), 0.0, "the tallest cell has no room to move");
    }

    #[test]
    fn row_background_paints_the_full_width_of_the_row_before_its_cells() {
        let blue = Color::rgba(0, 0, 255, 1.0);
        let striped = Element::div(Style { background_color: blue, ..role(TableRole::Row) }, None, vec![cell(vec![text("a")]), cell(vec![text("bb")])]);
        let el = table(Style::default(), vec![striped]);
        let (_, root, rects) = laid_out(&el);
        assert!(matches!(&root.children[0].kind, BuiltKind::Quad { style, .. } if style.background_color.a > 0.5), "the row's box comes first");
        let (row_box, a, b) = (rects[0], rects[1], rects[2]);
        assert_eq!(row_box.0, a.0, "the row box starts at the first cell");
        assert_eq!(row_box.2, b.0 + b.2 - a.0, "the row box covers both cells and the spacing between them");
        assert_eq!((row_box.1, row_box.3), (a.1, a.3), "and is as tall as the row");
    }

    #[test]
    fn click_between_cells_hits_the_row_handler() {
        let clicked = Rc::new(Cell::new(false));
        let handler: ClickHandler = {
            let clicked = Rc::clone(&clicked);
            ClickHandler::new(move || clicked.set(true))
        };
        let striped = Element::div(role(TableRole::Row), Some(handler), vec![cell(vec![text("a")]), cell(vec![text("b")])]);
        let el = table(Style::default(), vec![striped]);
        // The first cell is 0..10 and the 2px spacing is 10..12, so x = 11 is in the gap.
        assert!(click_at(&el, 11.0, 10.0), "a click in the gap reaches the row");
        assert!(clicked.get(), "the row's onClick ran");
    }

    #[test]
    fn row_height_is_a_minimum_that_content_can_grow() {
        let tall_min = Element::div(Style { height: Val::Px(50.0), ..role(TableRole::Row) }, None, vec![cell(vec![text("a")])]);
        let grows = Element::div(Style { min_height: Val::Px(10.0), ..role(TableRole::Row) }, None, vec![cell(vec![text("b"), text("c")])]);
        let el = table(Style::default(), vec![tall_min, grows]);
        let (_, _, rects) = laid_out(&el);
        assert_eq!(rects[0].3, 50.0, "the row is at least its height");
        assert_eq!(rects[1].3, 40.0, "a minimum height smaller than the content gives way to the content");
    }

    #[test]
    fn row_group_background_spans_its_rows() {
        let green = Color::rgba(0, 255, 0, 1.0);
        let group = Element::div(
            Style { background_color: green, ..role(TableRole::RowGroup) },
            None,
            vec![row(vec![cell(vec![text("a")])]), row(vec![cell(vec![text("b")])])],
        );
        let el = table(Style::default(), vec![group]);
        let (_, _, rects) = laid_out(&el);
        let (group_box, first, second) = (rects[0], rects[1], rects[2]);
        assert_eq!(group_box.1, first.1, "the group's box starts with its first row");
        assert_eq!(group_box.3, second.1 + second.3 - first.1, "and ends with its last row, the spacing between included");
    }

    #[test]
    fn col_width_sets_its_column_track() {
        let col = Element::div(Style { width: Val::Px(120.0), ..role(TableRole::Column) }, None, Vec::new());
        let el = table(Style::default(), vec![col, row(vec![cell(vec![text("a")]), cell(vec![text("b")])])]);
        let (_, _, rects) = laid_out(&el);
        let (a, b) = (rects[0], rects[1]);
        assert_eq!(a.2, 120.0, "the first column is the col's width");
        assert_eq!(b.0, a.0 + 120.0 + 2.0, "the second column starts after it and the spacing");
    }

    #[test]
    fn table_without_a_width_shrinks_in_a_block_parent_as_in_a_flex_parent() {
        // The first cell's x, and the table's width, for a parent of the given display with 12px of padding.
        fn first_cell(parent: DisplayMode) -> (f32, f32) {
            let parts = vec![row(vec![cell(vec![text("a")]), cell(vec![text("b")])])];
            let padding = aura_layout::Edges { top: Val::Px(0.0), right: Val::Px(0.0), bottom: Val::Px(0.0), left: Val::Px(12.0) };
            let el = Element::div(Style { display: parent, padding, ..Default::default() }, None, vec![table(Style::default(), parts)]);
            let (taffy, root) = layout(&el);
            let table_box = &root.children[0];
            let grid = &table_box.children[0];
            let cell = &grid.children[0];
            let x = taffy.layout(table_box.taffy_id).unwrap().location.x
                + taffy.layout(grid.taffy_id).unwrap().location.x
                + taffy.layout(cell.taffy_id).unwrap().location.x;
            (x, taffy.layout(grid.taffy_id).unwrap().size.width)
        }
        let (flex_x, _) = first_cell(DisplayMode::Flex);
        let (block_x, block_width) = first_cell(DisplayMode::Block);
        assert_eq!(flex_x, 12.0, "the flex parent places the table after its padding");
        assert_eq!(block_x, flex_x, "a block parent places it the same way");
        assert!(block_width < 400.0 - 12.0, "the table is as wide as its columns, not its parent ({block_width})");
    }

    #[test]
    fn colspan_cell_spans_the_columns_it_covers() {
        let wide = spanning_cell(
            vec![text("xxxxxxxxxxxxxxxxxxxx")],
            Some(GridLine::spanning(2)),
            None,
        );
        let el = table(Style::default(), vec![row(vec![wide]), row(vec![cell(vec![text("a")]), cell(vec![text("b")])])]);
        let (_, _, rects) = laid_out(&el);
        let (wide, a, b) = (rects[0], rects[1], rects[2]);
        assert!(wide.1 < a.1, "the spanning cell is in the first row");
        assert_eq!(wide.0, a.0, "the spanning cell starts in the first column");
        assert_eq!(wide.2, b.0 + b.2 - a.0, "the spanning cell covers both columns");
    }

    #[test]
    fn rowspan_cell_keeps_its_column_in_the_next_row() {
        let tall = spanning_cell(vec![text("R")], None, Some(GridLine::spanning(2)));
        let el = table(Style::default(), vec![row(vec![tall, cell(vec![text("a")])]), row(vec![cell(vec![text("b")])])]);
        let (_, _, rects) = laid_out(&el);
        let (tall, a, b) = (rects[0], rects[1], rects[2]);
        assert_eq!(b.0, a.0, "the cell after a rowspan starts in the column after the spanned one");
        assert!(b.1 > a.1, "the cell is in the second row");
        assert_eq!(tall.0, 0.0, "the spanning cell is in the first column");
    }

    /// The Heroic shape: `grid-template-areas` with a sidebar spanning two rows, and an empty controller at column 2,
    /// row 3. Without the areas the controller would land in column 1 under the sidebar.
    #[test]
    fn grid_template_areas_place_items_by_name() {
        let name = |n: &str| Some(GridEdge::Name(n.to_string()));
        let placed = |n: &str, width: Val, height: Val| {
            let at = Some(GridLine { start: name(n), end: name(n) });
            Element::div(Style { grid_row: at.clone(), grid_column: at, width, height, ..Default::default() }, None, Vec::new())
        };
        let grid = Element::div(
            Style {
                display: DisplayMode::Grid,
                width: Val::Px(400.0),
                height: Val::Px(400.0),
                grid_template_columns: vec![GridTrack::Auto, GridTrack::Fr(1.0)],
                grid_template_rows: vec![GridTrack::Auto, GridTrack::Fr(1.0), GridTrack::Auto],
                grid_template_areas: vec![
                    vec!["offline".into(), "offline".into()],
                    vec!["sidebar".into(), "content".into()],
                    vec!["sidebar".into(), "controller".into()],
                ],
                ..Default::default()
            },
            None,
            vec![
                placed("offline", Val::Auto, Val::Px(20.0)),
                placed("sidebar", Val::Px(100.0), Val::Auto),
                placed("content", Val::Auto, Val::Px(50.0)),
                placed("controller", Val::Auto, Val::Px(0.0)),
            ],
        );
        let (_, _, rects) = laid_out(&grid);
        assert_eq!(rects[0], (0.0, 0.0, 400.0, 20.0), "the offline message spans both columns in the first row");
        assert_eq!(rects[1], (0.0, 20.0, 100.0, 380.0), "the sidebar spans rows two and three, down to the bottom");
        assert_eq!(rects[2].0, 100.0, "the content is in column two");
        assert_eq!(rects[2].1, 20.0, "the content is in row two");
        assert_eq!(rects[3], (100.0, 400.0, 300.0, 0.0), "the empty controller is in column two, row three, with no height");
    }

    #[test]
    fn fixed_layout_splits_the_width_equally_when_no_first_row_width_is_set() {
        let style = Style { width: Val::Px(300.0), table_fixed: true, ..Default::default() };
        let el = table(style, vec![row(vec![cell(vec![text("a")]), cell(vec![text("b")])])]);
        let (_, _, rects) = laid_out(&el);
        let (a, b) = (rects[0], rects[1]);
        assert!((a.2 - b.2).abs() < 0.01, "both columns are the same width");
        assert!((b.0 - (a.0 + a.2 + 2.0)).abs() < 0.01, "the second column starts after the first and the spacing");
    }

    #[test]
    fn caption_is_a_full_row_above_the_cells() {
        let caption = Element::div(role(TableRole::Caption), None, vec![text("Caption")]);
        let el = table(Style::default(), vec![caption, row(vec![cell(vec![text("a")])])]);
        let (_, _, rects) = laid_out(&el);
        let (caption, a) = (rects[0], rects[1]);
        assert_eq!(caption.1, 0.0, "the caption is the first row");
        assert!(a.1 > caption.1 + caption.3 - 0.01, "the cells start below the caption");
    }

    #[test]
    fn row_cells_centre_their_items_on_the_cross_axis() {
        // A cell whose inline items flow in a wrapping row centres them vertically, as a row's cells do.
        let flow = Element::div(
            Style { flex_direction: FlexDir::Row, flex_wrap: true, ..role(TableRole::Cell) },
            None,
            vec![text("A"), text("B")],
        );
        let tall = cell(vec![text("C"), text("D")]);
        let middle_row = Element::div(Style { vertical_align: Some(Align::Center), ..role(TableRole::Row) }, None, vec![flow, tall]);
        let (taffy, root) = layout(&table(Style::default(), vec![middle_row]));
        let root = table_of(root);
        assert_eq!(first_child_y(&taffy, &root.children[0]), 10.0, "the items sit in the middle of the 40px row");
    }

    #[test]
    fn table_without_cells_takes_no_height() {
        // The clearfix and centring wrappers are display:table boxes with nothing in them.
        let empty = table(Style::default(), Vec::new());
        let below = Element::span(Style::default(), "Hello");
        let el = Element::div(Style { display: DisplayMode::Flex, ..Default::default() }, None, vec![empty, below]);
        let (_, _, rects) = laid_out(&el);
        assert_eq!(rects[0].3, 0.0, "the empty table has no height");
        assert_eq!(rects[1].1, 0.0, "the content after it starts at the top");
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::runner::layout_frame;

    /// The (width, height) an image of the given natural size lays out at inside a block.
    fn image_size(natural_w: u32, natural_h: u32, style: Style) -> (f32, f32) {
        let image = Element::Image(ImageProps {
            key: 0,
            rgba: Arc::new(Vec::new()),
            width: natural_w,
            height: natural_h,
            style,
            on_click: None,
            file: None,
        });
        let root = Element::div(Style::default(), None, vec![image]);
        let (taffy, built) = layout_frame(&root, 400.0, 400.0, &mut |_: &str, _: f32, _: u16, _: f32, _: f32, _: Option<f32>| (0.0, 0.0))
            .expect("the image has a box");
        let l = taffy.layout(built.children[0].taffy_id).unwrap();
        (l.size.width, l.size.height)
    }

    #[test]
    fn a_height_alone_scales_the_natural_width_by_the_aspect_ratio() {
        // A 96x48 image is 2:1, so a 24px height is a 48px width.
        let size = image_size(96, 48, Style { height: Val::Px(24.0), ..Default::default() });
        assert_eq!(size, (48.0, 24.0));
    }

    #[test]
    fn a_width_alone_scales_the_natural_height_by_the_aspect_ratio() {
        let size = image_size(96, 48, Style { width: Val::Px(48.0), ..Default::default() });
        assert_eq!(size, (48.0, 24.0));
    }

    #[test]
    fn an_image_with_no_size_set_keeps_its_natural_size() {
        assert_eq!(image_size(96, 48, Style::default()), (96.0, 48.0));
    }
}

#[cfg(test)]
mod flow_tests {
    use super::*;
    use crate::runner::layout_frame;
    use aura_layout::Edges;

    fn block(height: f32, top: f32, bottom: f32) -> Element {
        let margin = Edges { top: Val::Px(top), bottom: Val::Px(bottom), ..Edges::default() };
        Element::div(Style { height: Val::Px(height), margin, ..Default::default() }, None, Vec::new())
    }

    /// The gap between each child of `parent` and the child after it, from one child's bottom edge to the next top edge.
    fn gaps(parent: Style, children: Vec<Element>) -> Vec<f32> {
        let root = Element::div(parent, None, children);
        let (taffy, built) = layout_frame(&root, 400.0, 400.0, &mut |_: &str, _: f32, _: u16, _: f32, _: f32, _: Option<f32>| (0.0, 0.0))
            .expect("the box has content");
        let edges: Vec<(f32, f32)> = built
            .children
            .iter()
            .map(|c| {
                let l = taffy.layout(c.taffy_id).unwrap();
                (l.location.y, l.location.y + l.size.height)
            })
            .collect();
        edges.windows(2).map(|w| w[1].0 - w[0].1).collect()
    }

    #[test]
    fn margins_between_block_siblings_collapse_to_the_larger() {
        // The welcome page: the h1's margin-bottom 8 and the p's margin-top 8 leave 8, not 16.
        assert_eq!(gaps(Style::default(), vec![block(30.0, 0.0, 8.0), block(20.0, 8.0, 0.0)]), vec![8.0]);
        // The p's margin-bottom 15 and the buttons' margin-top 24 leave 24, not 39.
        assert_eq!(gaps(Style::default(), vec![block(20.0, 0.0, 15.0), block(120.0, 24.0, 0.0)]), vec![24.0]);
    }

    #[test]
    fn flex_containers_keep_their_margins_additive() {
        let flex = Style { display: DisplayMode::Flex, ..Default::default() };
        assert_eq!(gaps(flex, vec![block(30.0, 0.0, 8.0), block(20.0, 8.0, 0.0)]), vec![16.0]);
    }
}
