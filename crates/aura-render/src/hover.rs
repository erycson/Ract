//! Hover state that a client can resolve itself. The server's display list carries a `DisplayCommand::Hover` before each
//! element with a hover style, a hover anchor or an ancestor-hover style, when the frame asks for them (see
//! `InteractionState::hover_slots` in aura-core). These helpers are the server's own rules, so the server's paint and a
//! client that resolves a slot pick the same style for the same pointer.

use std::collections::HashSet;

use aura_layout::{ComputedRect, Style};

/// The hover state of one element, as the server's paint knows it.
#[derive(Debug, Clone)]
pub struct HoverSlot {
    /// The element's id in the hover regions: the index of its quad in the frame.
    pub id: usize,
    /// The element's box, when it is a hover region: it has a hover style or is a hover anchor, and is not hidden.
    pub region: Option<ComputedRect>,
    /// The ids of the hover-anchor ancestors. Under any of them that is hovered, the element takes its ancestor-hover style.
    pub anchors: Vec<usize>,
    /// The quad's style with no hover, with its hover style, and with its ancestor-hover style, as the quad paints them.
    pub base: Style,
    pub hover: Option<Style>,
    pub ancestor: Option<Style>,
    /// True when every variant paints the same commands as the base, so a client can switch the quad's style itself. The
    /// local slot is then followed by the quad it describes. False when only the server can paint the hover state: the
    /// slot stands alone, and the pointer has to reach the server.
    pub local: bool,
}

/// The style an element paints with: its hover style while it is hovered, else its ancestor-hover style under a hovered
/// anchor, else its base style. A variant that the element does not set is skipped.
pub fn hover_variant<'a>(
    base: &'a Style,
    hover: Option<&'a Style>,
    ancestor: Option<&'a Style>,
    hovered: bool,
    under: bool,
) -> &'a Style {
    if hovered {
        if let Some(hover) = hover {
            return hover;
        }
    }
    if under {
        if let Some(ancestor) = ancestor {
            return ancestor;
        }
    }
    base
}

/// Whether a hover region takes the point. A region with no area, such as one clipped away from its view, takes nothing.
pub fn region_contains(rect: &ComputedRect, x: f32, y: f32) -> bool {
    rect.width > 0.0 && rect.height > 0.0 && rect.contains(x, y)
}

/// The ids of the regions that contain the point. A region is an element's box with its id.
pub fn hovered_ids(regions: impl IntoIterator<Item = (usize, ComputedRect)>, x: f32, y: f32) -> HashSet<usize> {
    regions.into_iter().filter(|(_, rect)| region_contains(rect, x, y)).map(|(id, _)| id).collect()
}

/// The part of a hover region that a clip box shows: the two boxes' overlap, with no area when they do not meet. The server
/// clips each region it records to the scroll views around it, and a client that moves a view clips the same way, so both
/// take the pointer over the same part of a box.
pub fn clip_region(region: ComputedRect, clip: ComputedRect) -> ComputedRect {
    let x = region.x.max(clip.x);
    let y = region.y.max(clip.y);
    let right = (region.x + region.width).min(clip.x + clip.width);
    let bottom = (region.y + region.height).min(clip.y + clip.height);
    ComputedRect { x, y, width: (right - x).max(0.0), height: (bottom - y).max(0.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(colour: u8) -> Style {
        Style { z_index: i32::from(colour), ..Default::default() }
    }

    #[test]
    fn the_hover_style_wins_under_the_pointer_then_the_ancestor_style_then_the_base() {
        let (base, hover, ancestor) = (style(1), style(2), style(3));
        let pick = |hovered, under| hover_variant(&base, Some(&hover), Some(&ancestor), hovered, under).z_index;
        assert_eq!(pick(true, true), 2, "a hovered element takes its own hover style first");
        assert_eq!(pick(false, true), 3, "under a hovered anchor it takes the ancestor style");
        assert_eq!(pick(false, false), 1);
        // Without a hover style, a hovered element under an anchor still takes the ancestor style, as paint always did.
        assert_eq!(hover_variant(&base, None, Some(&ancestor), true, true).z_index, 3);
        assert_eq!(hover_variant(&base, None, None, true, true).z_index, 1);
    }

    #[test]
    fn the_regions_under_the_point_are_all_hovered() {
        let rect = |x, y, w, h| ComputedRect { x, y, width: w, height: h };
        let regions = [(0, rect(0.0, 0.0, 100.0, 100.0)), (1, rect(10.0, 10.0, 20.0, 20.0)), (2, rect(200.0, 0.0, 5.0, 5.0))];
        assert_eq!(hovered_ids(regions, 15.0, 15.0), HashSet::from([0, 1]));
        assert_eq!(hovered_ids(regions, 300.0, 300.0), HashSet::new());
    }

    #[test]
    fn a_region_takes_the_pointer_only_where_its_clip_shows_it() {
        let rect = |x, y, w, h| ComputedRect { x, y, width: w, height: h };
        let clip = rect(0.0, 100.0, 200.0, 100.0);
        // A row half above the view: only its lower half, inside the view, takes the pointer.
        let row = clip_region(rect(10.0, 60.0, 100.0, 60.0), clip);
        assert_eq!((row.x, row.y, row.width, row.height), (10.0, 100.0, 100.0, 20.0));
        assert!(!hovered_ids([(0, row)], 50.0, 90.0).contains(&0), "above the view is not the row");
        assert!(hovered_ids([(0, row)], 50.0, 110.0).contains(&0));
        // A row wholly outside the view has no area to take the pointer with.
        let gone = clip_region(rect(10.0, 300.0, 100.0, 30.0), clip);
        assert_eq!((gone.width, gone.height), (100.0, 0.0));
        assert!(!hovered_ids([(1, gone)], 50.0, 300.0).contains(&1));
    }
}
