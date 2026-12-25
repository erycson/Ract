//! Keeps a frame's boxes for the next one. A content that changed is put in the boxes it has, and boxes built again take
//! over the layout of those that are the same. Either way, only what a change moves is laid out again, to the layout the
//! whole tree would get from nothing.

use std::collections::HashMap;
use std::rc::Rc;

use aura_layout::{DisplayMode, Style};

use crate::calc_tree::{CalcTree, Tags};
use crate::element::{Element, InlineRun};
use crate::events::Reflows;
use crate::inline::Measure;
use crate::layout_tree::{built_style, contents_text_style, BuiltKind, BuiltNode, Seen, TextMeasure};
use crate::runner::{build_frame, compute_frame, measure_text_leaf};

pub(crate) type Built = (CalcTree<TextMeasure>, BuiltNode);

/// Builds and lays out `root_el`, whose elements have their ids in `tags`. `last` is the screen before, laid out at the same
/// size with the same fonts.
pub(crate) fn rebuild(last: Option<Built>, root_el: &Element, tags: Tags, vp: (f32, f32), measure: &mut Measure<'_>) -> Option<Built> {
    let mut tree = CalcTree::retained(tags, last.as_ref().map(|(tree, _)| tree));
    let root = build_frame(&mut tree, root_el, vp.0, vp.1)?;
    tree.tags = Tags::new();
    let mut reserved = Vec::new();
    if let Some((mut before, before_root)) = last {
        reserved = before.unreserve();
        reserved = tree.adopt(root.taffy_id, before, before_root.taffy_id, &reserved, adopt_text);
    }
    compute_frame(&mut tree, &root, vp.0, vp.1, measure, &reserved);
    Some((tree, root))
}

/// Puts each element of `changes` in the box with its id. An element comes without its children, which are as they were.
/// Returns whether a size changed, so the boxes have to be laid out again, or None when a change needs other boxes.
pub(crate) fn patch((tree, root): &mut Built, mut changes: HashMap<u32, Element>, measure: &mut Measure<'_>) -> Option<bool> {
    let mut resized = false;
    let mut left = vec![root];
    while let Some(node) = left.pop() {
        if changes.is_empty() {
            break;
        }
        if let Some(element) = Some(node.tag).filter(|tag| *tag != 0).and_then(|tag| changes.remove(&tag)) {
            resized |= put(tree, node, element, measure)?;
        }
        left.extend(&mut node.children);
    }
    changes.is_empty().then_some(resized)
}

/// Lays the boxes out again after `patch` said that a size changed.
pub(crate) fn lay_out_again((tree, root): &mut Built, vp: (f32, f32), measure: &mut Measure<'_>) {
    let reserved = tree.unreserve();
    compute_frame(tree, root, vp.0, vp.1, measure, &reserved);
}

/// Measures paragraphs with other runs, which a hover gave them, and lays the boxes out again.
pub(crate) fn reflow(built: &mut Built, runs: Reflows, vp: (f32, f32), measure: &mut Measure<'_>) {
    let mut resized = false;
    for (id, runs) in runs {
        resized |= retext(&mut built.0, id, measure, |old| old.paragraph = Some(runs));
    }
    if resized {
        lay_out_again(built, vp, measure);
    }
}

/// Makes `node` the box of `element`, when it is a box of that shape. Returns whether its size may have changed.
fn put(tree: &mut CalcTree<TextMeasure>, node: &mut BuiltNode, element: Element, measure: &mut Measure<'_>) -> Option<bool> {
    let taffy_id = node.taffy_id;
    match (&mut node.kind, element) {
        (BuiltKind::Text { text, style, line }, Element::Span { style: new, text: new_text }) => {
            let new = text_style(new);
            // A blank text can be left out of what is around it.
            if !same_layout(style, &new) || text.trim().is_empty() != new_text.trim().is_empty() {
                return None;
            }
            *style = new;
            let resized = *text != new_text && retext(tree, taffy_id, measure, |old| old.text.clone_from(&new_text));
            *text = new_text;
            line.set(None);
            Some(resized)
        }
        (BuiltKind::Paragraph { style, runs, on_click, lines }, Element::Paragraph { style: new, runs: new_runs, on_click: new_click }) => {
            let new = text_style(new);
            if !same_layout(style, &new) {
                return None;
            }
            *style = new;
            *on_click = new_click;
            *runs = Rc::new(new_runs);
            lines.replace(None);
            Some(retext(tree, taffy_id, measure, |old| old.paragraph = Some(Rc::clone(runs))))
        }
        (
            BuiltKind::Quad { style, hover_style, ancestor_hover_style, hover_anchor, on_click, select },
            Element::Div { style: new, hover_style: hover, ancestor_hover_style: ancestor, hover_anchor: anchor, on_click: click, .. },
        ) if same_box(style, &new) => {
            *style = new;
            (*hover_style, *ancestor_hover_style) = (hover.map(Box::new), ancestor.map(Box::new));
            (*hover_anchor, *on_click, *select) = (anchor, click, None);
            Some(false)
        }
        (
            BuiltKind::Quad { style, hover_style, ancestor_hover_style, hover_anchor, on_click, select },
            Element::Button {
                style: new,
                hover_style: hover,
                ancestor_hover_style: ancestor,
                hover_anchor: anchor,
                on_click: click,
                select: new_select,
                ..
            },
        ) if same_box(style, &new) => {
            *style = new;
            (*hover_style, *ancestor_hover_style) = (hover.map(Box::new), ancestor.map(Box::new));
            (*hover_anchor, *on_click, *select) = (anchor, click, new_select);
            Some(false)
        }
        (BuiltKind::Scroll { id, style }, Element::ScrollView(new)) if same_box(style, &new.style) => {
            *id = new.id;
            *style = new.style;
            Some(false)
        }
        (kind @ BuiltKind::TextInput { .. }, Element::TextInput(new)) => {
            let same = matches!(kind, BuiltKind::TextInput { multiline, .. } if *multiline == new.multiline);
            if !same || !same_layout(built_style(kind), &new.style) {
                return None;
            }
            *kind = BuiltKind::TextInput {
                id: new.id,
                value: new.value,
                placeholder: new.placeholder,
                multiline: new.multiline,
                auto_focus: new.auto_focus,
                focused_style: Box::new(new.focused_style),
                placeholder_style: Box::new(new.placeholder_style),
                style: new.style,
                on_change: new.on_change,
                on_key_down: new.on_key_down,
            };
            Some(false)
        }
        (kind @ BuiltKind::Image { .. }, Element::Image(new)) => {
            let same = matches!(kind, BuiltKind::Image { width, height, .. } if (*width, *height) == (new.width, new.height));
            if !same || !same_layout(built_style(kind), &new.style) {
                return None;
            }
            *kind = BuiltKind::Image {
                key: new.key,
                rgba: new.rgba,
                width: new.width,
                height: new.height,
                style: new.style,
                on_click: new.on_click,
                file: new.file,
            };
            Some(false)
        }
        _ => None,
    }
}

/// The style the box of a text gets (see `build_taffy_node`).
fn text_style(style: Style) -> Style {
    if style.display == DisplayMode::Contents { contents_text_style(&style) } else { style }
}

/// Changes the text the leaf `id` measures. Returns whether it takes another size anywhere the last layout asked for it.
/// Its box and those around it then lose their layout.
fn retext(tree: &mut CalcTree<TextMeasure>, id: taffy::NodeId, measure: &mut Measure<'_>, change: impl FnOnce(&mut TextMeasure)) -> bool {
    let Some(text) = tree.context_mut(id) else { return false };
    change(text);
    let same = match &text.seen {
        Seen::Sizes(sizes) => sizes.iter().all(|((known, room), size)| {
            let now = measure_text_leaf(text, *known, *room, measure);
            (now.width.max(0.0), now.height.max(0.0)) == (size.width, size.height)
        }),
        Seen::Unknown => false,
    };
    if !same {
        text.seen = Seen::Sizes(Vec::new());
        tree.clear_caches_above(id);
    }
    !same
}

/// Whether two texts measure the same. The new one, first, then gets the sizes the old one gave.
fn adopt_text(new: &mut TextMeasure, old: &mut TextMeasure) -> bool {
    let font = |style: &Style| (style.font_size, style.font_weight, style.line_height, style.letter_spacing);
    let same_run = |(a, b): (&InlineRun, &InlineRun)| a.text == b.text && font(&a.style) == font(&b.style);
    let same = (new.font_size, new.font_weight, new.line_height, new.letter_spacing, new.white_space_nowrap)
        == (old.font_size, old.font_weight, old.line_height, old.letter_spacing, old.white_space_nowrap)
        && new.text == old.text
        && match (&new.paragraph, &old.paragraph) {
            (Some(new), Some(old)) => new.len() == old.len() && new.iter().zip(old.iter()).all(same_run),
            (None, None) => true,
            _ => false,
        };
    if same {
        new.seen = std::mem::take(&mut old.seen);
    }
    same
}

/// Whether a box of the style `old` is laid out the same with `new`, and holds its children the same. The boxes of a table
/// depend on more than their layout.
fn same_box(old: &Style, new: &Style) -> bool {
    !matches!(new.display, DisplayMode::Table | DisplayMode::TableRole(_)) && same_layout(old, new)
}

/// Whether two styles differ only in what paint alone reads.
fn same_layout(old: &Style, new: &Style) -> bool {
    /// Gives `style` the values of `from` in each of the fields named.
    macro_rules! level {
        ($style:ident, $from:ident, $($field:ident),+) => { $($style.$field.clone_from(&$from.$field);)+ };
    }
    if old == new {
        return true;
    }
    let mut level = old.clone();
    level!(
        level, new, background_color, background_image, background_position, background_size, background_cover, gradients,
        border_radius, border_color, border_side_colors, inset_ring, box_shadow, additional_shadows, color, text_align,
        text_overflow_ellipsis, text_uppercase, font_italic, text_underline, text_line_through, opacity, backdrop_blur,
        rotate_deg, translate_x, translate_y, scale_x, scale_y, transition_ms, visibility_hidden, visibility_visible
    );
    level == *new
}
