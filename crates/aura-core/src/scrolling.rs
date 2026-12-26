//! Scrolling an app asks for. The script records requests, the root hands them to the frame, and the frame applies each
//! one once to the scroll views it has just laid out, so a request reaches content added in the same commit.
//!
//! Views scroll vertically only, so a `left` offset and an `inline` alignment are carried but move nothing. A scroll is
//! always instant, `behavior: "smooth"` included.

use aura_layout::ComputedRect;
use serde::{Deserialize, Serialize};
use taffy::NodeId;

use crate::calc_tree::CalcTree;
use crate::events::ScrollOffsets;
use crate::layout_tree::{built_style, BuiltKind, BuiltNode, TextMeasure};
use crate::element::RunBox;
use crate::inline::Measure;
use crate::paint::{content_bottom, paragraph_run_boxes};

/// The key of the document: the scroll view the root of the page is, if it is one. Element keys start at 1.
pub const DOCUMENT: u64 = 0;

/// One scroll the app asked for. A frame's list of these is what a host applies, and is plain data, so it can be sent.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScrollRequest {
    /// Grows with every request a frame state receives.
    pub seq: u64,
    /// The element the request names (see `Element::Anchor`), or `DOCUMENT`.
    pub key: u64,
    pub action: ScrollAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ScrollAction {
    /// Moves the element, a scroll view, to these offsets. None leaves that axis. An offset past an end stops there.
    To { top: Option<f32>, left: Option<f32> },
    /// Moves every scroll view around the element so that the element shows.
    IntoView { block: ScrollAlign, inline: ScrollAlign },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollAlign {
    Start,
    Center,
    End,
    Nearest,
}

/// What a layout callback says about a box's scrolling. A box that is no scroll view has its client size as its content.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScrollMetrics {
    /// The box inside its border, without the scroll bar.
    pub client_width: f32,
    pub client_height: f32,
    pub scroll_height: f32,
    pub scroll_top: f32,
}

/// How far a scroll view can move: as far as a wheel takes it, and nowhere when its content fits.
fn max_offset(tree: &CalcTree<TextMeasure>, view: &BuiltNode) -> f32 {
    let Ok(layout) = tree.layout(view.taffy_id) else { return 0.0 };
    let max_bottom = content_bottom(tree, view) + layout.padding.bottom;
    let height = layout.size.height;
    if max_bottom > height {
        (aura_render::scroll::content_height(max_bottom) - height).max(0.0)
    } else {
        0.0
    }
}

fn offset_of(offsets: &ScrollOffsets, id: &str, max: f32) -> f32 {
    offsets.borrow().get(id).copied().unwrap_or(0.0).clamp(0.0, max)
}

pub(crate) fn metrics(tree: &CalcTree<TextMeasure>, node: &BuiltNode, offsets: &ScrollOffsets) -> ScrollMetrics {
    let Ok(layout) = tree.layout(node.taffy_id) else { return ScrollMetrics::default() };
    let (border, size) = (layout.border, layout.size);
    let client_width = (size.width - border.left - border.right - layout.scrollbar_size.width).max(0.0);
    let client_height = (size.height - border.top - border.bottom).max(0.0);
    let (max, scroll_top) = match &node.kind {
        BuiltKind::Scroll { id, .. } => {
            let max = max_offset(tree, node);
            (max, offset_of(offsets, id, max))
        }
        _ => (0.0, 0.0),
    };
    ScrollMetrics { client_width, client_height, scroll_height: client_height + max, scroll_top }
}

/// Puts the nodes from `node` down to the box with `key` in `path`. False, with `path` as it was, when no box has it.
fn find<'n>(node: &'n BuiltNode, key: u64, path: &mut Vec<&'n BuiltNode>) -> bool {
    path.push(node);
    // An inline element is found in its paragraph, which has no key of its own for it.
    let in_runs = matches!(&node.kind, BuiltKind::Paragraph { runs, .. }
        if runs.iter().any(|run| run.boxes.iter().any(|b| b.same(&RunBox::Anchor(key)))));
    if node.scroll_key == Some(key) || in_runs || node.children.iter().any(|child| find(child, key, path)) {
        return true;
    }
    path.pop();
    false
}

/// The document's scroll view: the root, or the only box inside it, and so on down.
fn document_view(root: &BuiltNode) -> Option<&BuiltNode> {
    let mut node = root;
    while !matches!(node.kind, BuiltKind::Scroll { .. }) {
        let [only] = node.children.as_slice() else { return None };
        node = only;
    }
    Some(node)
}

fn scroll_to(tree: &CalcTree<TextMeasure>, node: &BuiltNode, top: Option<f32>, offsets: &ScrollOffsets) {
    if let (BuiltKind::Scroll { id, .. }, Some(top)) = (&node.kind, top) {
        let max = max_offset(tree, node);
        // NaN is no offset to a browser either, which takes it as 0.
        offsets.borrow_mut().insert(id.clone(), if top.is_nan() { 0.0 } else { top.clamp(0.0, max) });
    }
}

/// The offset that shows a box `height` tall, `top` px below the top of a view's box, in that view. `start..end` is the
/// part of the view inside its border, and `current` the view's offset.
fn aligned(align: ScrollAlign, top: f32, height: f32, start: f32, end: f32, current: f32) -> f32 {
    let at_start = top - start;
    let at_end = top + height - end;
    match align {
        ScrollAlign::Start => at_start,
        ScrollAlign::End => at_end,
        ScrollAlign::Center => top + height / 2.0 - (start + end) / 2.0,
        ScrollAlign::Nearest => {
            let above = top - current < start;
            let below = top + height - current > end;
            let fits = height <= end - start;
            // A box that covers the view, or shows whole, stays. Otherwise the nearer edge lines up.
            if above == below {
                current
            } else if above == fits {
                at_start
            } else {
                at_end
            }
        }
    }
}

/// Moves each scroll view around the last node of `path`, the innermost first, so an outer view sees where the box went.
/// `part` is the top and height of what to show in that node's box, when it is not all of it.
fn into_view(tree: &CalcTree<TextMeasure>, path: &[&BuiltNode], part: Option<(f32, f32)>, block: ScrollAlign, offsets: &ScrollOffsets) {
    let location = |id: NodeId| tree.layout(id).map_or(0.0, |l| l.location.y);
    let Some(target) = path.last() else { return };
    let Ok(whole) = tree.layout(target.taffy_id).map(|l| l.size.height) else { return };
    // The box's top below the top of the box of the node the loop is at.
    let (mut top, height) = part.unwrap_or((0.0, whole));
    for pair in path.windows(2).rev() {
        let (view, child) = (pair[0], pair[1]);
        top += location(child.taffy_id);
        // A fixed box is placed against the window, so no view around it moves it.
        if built_style(&child.kind).position_fixed {
            return;
        }
        let BuiltKind::Scroll { id, .. } = &view.kind else { continue };
        let Ok(layout) = tree.layout(view.taffy_id) else { continue };
        let max = max_offset(tree, view);
        let current = offset_of(offsets, id, max);
        let (start, end) = (layout.border.top, layout.size.height - layout.border.bottom);
        let next = aligned(block, top, height, start, end, current).clamp(0.0, max);
        offsets.borrow_mut().insert(id.clone(), next);
        top -= next;
    }
}

/// Applies `requests` in order to the views under `root`, which is laid out. A request whose element has no box, or whose
/// view does not scroll, changes nothing.
pub(crate) fn apply(
    tree: &CalcTree<TextMeasure>,
    root: &BuiltNode,
    requests: &[ScrollRequest],
    offsets: &ScrollOffsets,
    measure_text: &mut Measure<'_>,
) {
    for request in requests {
        if request.key == DOCUMENT {
            if let (Some(view), ScrollAction::To { top, .. }) = (document_view(root), request.action) {
                scroll_to(tree, view, top, offsets);
            }
            continue;
        }
        let mut path = Vec::new();
        if !find(root, request.key, &mut path) {
            continue;
        }
        let Some(&node) = path.last() else { continue };
        let inline = node.scroll_key != Some(request.key);
        match request.action {
            // An inline element has no content to scroll.
            ScrollAction::To { top, .. } if !inline => scroll_to(tree, node, top, offsets),
            ScrollAction::To { .. } => {}
            ScrollAction::IntoView { block, .. } => {
                let part = tree.layout(node.taffy_id).ok().filter(|_| inline).and_then(|layout| {
                    let own = ComputedRect { x: 0.0, y: 0.0, width: layout.size.width, height: layout.size.height };
                    let boxes = paragraph_run_boxes(tree, node, own, measure_text);
                    let found = boxes.iter().find(|found| found.of.same(&RunBox::Anchor(request.key)));
                    found.map(|found| (found.rect.y, found.rect.height))
                });
                into_view(tree, &path, part, block, offsets);
            }
        }
    }
}
