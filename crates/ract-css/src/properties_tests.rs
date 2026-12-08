//! Property tests: logical properties, the font shorthand, and overflow axes.

use aura_layout::{OverflowMode, Style, Val};

use crate::properties::apply_property;
use crate::CssStylesheet;

fn apply(prop: &str, val: &str) -> Style {
    let mut style = Style::default();
    apply_property(&mut style, prop, val);
    style
}

#[test]
fn list_style_type_and_its_shorthand_set_the_marker() {
    use aura_layout::ListStyle;
    assert_eq!(apply("list-style-type", "circle").list_style, Some(ListStyle::Circle));
    assert_eq!(apply("list-style", "none").list_style, Some(ListStyle::None));
    assert_eq!(apply("list-style", "square inside").list_style, Some(ListStyle::Square));
    assert_eq!(apply("list-style", "decimal url(x.png)").list_style, Some(ListStyle::Decimal));
    // A keyword this engine does not draw leaves the marker unset, so it inherits.
    assert_eq!(apply("list-style-type", "lower-roman").list_style, None);
    // The cascade carries the value through, and a later rule can clear it.
    let sheet = CssStylesheet::parse("ul { list-style: square } .plain { list-style: none }");
    assert_eq!(sheet.resolve("ul", None, None).list_style, Some(ListStyle::Square));
    assert_eq!(sheet.resolve("ul", Some("plain"), None).list_style, Some(ListStyle::None));
}

#[test]
fn list_style_position_is_outside_unless_inside_is_named() {
    assert!(!Style::default().list_inside, "the browser default is outside");
    assert!(apply("list-style-position", "inside").list_inside);
    assert!(!apply("list-style-position", "outside").list_inside);
    assert!(apply("list-style", "square inside").list_inside);
    // The shorthand resets the position it does not name.
    let mut s = apply("list-style-position", "inside");
    apply_property(&mut s, "list-style", "square");
    assert!(!s.list_inside);
    // The cascade carries the position, and a later rule can set it back to outside.
    let sheet = CssStylesheet::parse("ul { list-style-position: inside } .out { list-style-position: outside }");
    assert!(sheet.resolve("ul", None, None).list_inside);
    assert!(!sheet.resolve("ul", Some("out"), None).list_inside);
}

#[test]
fn min_max_and_clamp_of_absolute_lengths_resolve_to_px() {
    // rem is 16px, as in the browser's default root size. clamp(150px, 10rem, 372px) is 160px.
    assert_eq!(apply("width", "clamp(150px, 10rem, 372px)").width, Val::Px(160.0));
    assert_eq!(apply("width", "clamp(200px, 10rem, 372px)").width, Val::Px(200.0), "the lower bound wins");
    assert_eq!(apply("width", "clamp(0px, 900px, 372px)").width, Val::Px(372.0), "the upper bound wins");
    assert_eq!(apply("width", "max(300px, 2rem)").width, Val::Px(300.0));
    assert_eq!(apply("width", "min(300px, 2rem)").width, Val::Px(32.0));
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
fn font_shorthand_sets_weight_size_and_line_height() {
    let s = apply("font", "600 14px/20px Inter, sans-serif");
    assert_eq!((s.font_weight, s.font_size), (600, 14.0));
    assert!((s.line_height - 20.0 / 14.0).abs() < 1e-4);
    let s = apply("font", "italic bold 12px / 2 \"Helvetica Neue\", Arial");
    assert_eq!((s.font_italic, s.font_weight, s.font_size, s.line_height), (true, 700, 12.0, 2.0));
    // A value with no size is invalid, so it changes nothing.
    let d = Style::default();
    let s = apply("font", "600");
    assert_eq!((s.font_weight, s.font_size), (d.font_weight, d.font_size));
    // Parts the shorthand omits reset to their initial values.
    let mut s = apply("font", "italic bold 12px serif");
    apply_property(&mut s, "font", "13px Arial");
    assert_eq!((s.font_italic, s.font_weight, s.font_size), (false, 400, 13.0));
}

#[test]
fn font_shorthand_reads_a_var_chain_and_ignores_system_keywords() {
    let sheet = CssStylesheet::parse(
        ":root { --w: 600; --s: 14px; --lh: 20px; --f: var(--w) var(--s)/var(--lh) Inter, sans-serif }\n\
         .x { font: var(--f) }\n\
         .y { font-size: 9px }\n\
         .y { font: caption }",
    );
    let x = sheet.resolve("div", Some("x"), None);
    assert_eq!((x.font_weight, x.font_size), (600, 14.0));
    assert_eq!(sheet.resolve("div", Some("y"), None).font_size, 9.0);
}

#[test]
fn overflow_shorthand_and_axes_combine_into_one_mode() {
    assert_eq!(apply("overflow", "hidden auto").overflow, OverflowMode::Scroll);
    assert_eq!(apply("overflow", "hidden hidden").overflow, OverflowMode::Hidden);
    assert_eq!(apply("overflow", "hidden").overflow, OverflowMode::Hidden);
    // A clipped axis beside a visible one computes to auto, so it scrolls.
    assert_eq!(apply("overflow-x", "hidden").overflow, OverflowMode::Scroll);
    // A scroll on one axis survives a later clip on the other.
    let mut s = apply("overflow", "scroll");
    apply_property(&mut s, "overflow-y", "hidden");
    assert_eq!(s.overflow, OverflowMode::Scroll);
}

#[test]
fn logical_borders_reach_the_physical_side() {
    // Widths are stored top, right, bottom, left.
    assert_eq!(apply("border-inline-start", "2px solid #ff0000").border_widths, [0.0, 0.0, 0.0, 2.0]);
    assert_eq!(apply("border-block-end-width", "3px").border_widths, [0.0, 0.0, 3.0, 0.0]);
    assert_eq!(apply("border-inline-width", "1px 4px").border_widths, [0.0, 4.0, 0.0, 1.0]);
    assert_eq!(apply("border-block", "1px solid #000").border_widths, [1.0, 0.0, 1.0, 0.0]);
}

#[test]
fn a_calc_inside_a_four_value_shorthand_stays_one_value() {
    let s = apply("padding", "24px calc(32px + 24px) 0\n    32px");
    assert_eq!((s.padding.top, s.padding.left), (Val::Px(24.0), Val::Px(32.0)));
    assert_ne!(s.padding.right, Val::Px(0.0), "the calc() is the right edge, not split apart");
    let s = apply("margin", "calc(100% - 64px) auto");
    assert_eq!(s.margin.left, Val::Auto);
}
