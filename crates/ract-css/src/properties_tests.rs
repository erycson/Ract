//! Property tests: logical properties, the font shorthand, and overflow axes.

use aura_layout::{Style, Val};

use crate::properties::apply_property;

fn apply(prop: &str, val: &str) -> Style {
    let mut style = Style::default();
    apply_property(&mut style, prop, val);
    style
}

#[test]
fn logical_pairs_take_start_then_end() {
    let s = apply("padding-inline", "4px 12px");
    assert_eq!((s.padding.left, s.padding.right), (Val::Px(4.0), Val::Px(12.0)));
    let s = apply("margin-block", "8px 16px");
    assert_eq!((s.margin.top, s.margin.bottom), (Val::Px(8.0), Val::Px(16.0)));
    let s = apply("padding-block", "6px");
    assert_eq!((s.padding.top, s.padding.bottom), (Val::Px(6.0), Val::Px(6.0)));
}

#[test]
fn logical_sizes_and_insets_map_onto_the_physical_ones() {
    assert_eq!(apply("inline-size", "120px").width, Val::Px(120.0));
    assert_eq!(apply("max-block-size", "50%").max_height, Val::Percent(50.0));
    let s = apply("inset-inline", "1px 3px");
    assert_eq!((s.inset.left, s.inset.right), (Val::Px(1.0), Val::Px(3.0)));
    assert_eq!(apply("inset-block-end", "9px").inset.bottom, Val::Px(9.0));
}

#[test]
fn logical_borders_reach_the_physical_side() {
    // Widths are stored top, right, bottom, left.
    assert_eq!(apply("border-inline-start", "2px solid #ff0000").border_widths, [0.0, 0.0, 0.0, 2.0]);
    assert_eq!(apply("border-block-end-width", "3px").border_widths, [0.0, 0.0, 3.0, 0.0]);
    assert_eq!(apply("border-inline-width", "1px 4px").border_widths, [0.0, 4.0, 0.0, 1.0]);
    assert_eq!(apply("border-block", "1px solid #000").border_widths, [1.0, 0.0, 1.0, 0.0]);
}
