//! Property tests: logical properties, the font shorthand, and overflow axes.

use aura_layout::{Color, OverflowMode, Style, Val};

use crate::properties::apply_property;
use crate::CssStylesheet;

fn apply(prop: &str, val: &str) -> Style {
    let mut style = Style::default();
    apply_property(&mut style, prop, val);
    style
}

#[test]
fn grid_areas_and_named_placement_parse_and_merge_per_edge() {
    use aura_layout::{GridEdge, GridLine};
    let name = |n: &str| Some(GridEdge::Name(n.to_string()));
    let row = |cells: &[&str]| cells.iter().map(|c| c.to_string()).collect::<Vec<String>>();
    let sheet = CssStylesheet::parse(
        r#"
        .App {
            display: grid;
            grid-template-columns: [full-start] min-content [main-start] 1fr [main-end];
            grid-template-areas: 'offline offline' 'sidebar content' 'sidebar controller';
        }
        .Sidebar { grid-area: sidebar; }
        .wide { grid-column-start: 2; }
        .wide { grid-column-end: span 2; }
        .tab { grid-row: content; }
        .tmpl { grid-template: 'a b' 'a .' / 1fr 1fr; }
        "#,
    );
    let app = sheet.resolve("div", Some("App"), None);
    assert_eq!(
        app.grid_template_areas,
        vec![row(&["offline", "offline"]), row(&["sidebar", "content"]), row(&["sidebar", "controller"])]
    );
    assert_eq!(app.grid_template_columns.len(), 2, "a [line name] adds no track");
    let sidebar = sheet.resolve("div", Some("Sidebar"), None);
    assert_eq!(sidebar.grid_row, Some(GridLine { start: name("sidebar"), end: name("sidebar") }));
    assert_eq!(sidebar.grid_column, Some(GridLine { start: name("sidebar"), end: name("sidebar") }));
    let wide = sheet.resolve("div", Some("wide"), None);
    assert_eq!(
        wide.grid_column,
        Some(GridLine { start: Some(GridEdge::Line(2)), end: Some(GridEdge::Span(2)) }),
        "the end longhand keeps the start from the other rule"
    );
    assert_eq!(
        sheet.resolve("div", Some("tab"), None).grid_row,
        Some(GridLine { start: name("content"), end: name("content") })
    );
    assert_eq!(
        sheet.resolve("div", Some("tmpl"), None).grid_template_areas,
        vec![row(&["a", "b"]), row(&["a", "."])]
    );
    let numbered = apply("grid-area", "1 / 2 / span 3 / 4");
    assert_eq!(numbered.grid_row, Some(GridLine { start: Some(GridEdge::Line(1)), end: Some(GridEdge::Span(3)) }));
    assert_eq!(numbered.grid_column, Some(GridLine { start: Some(GridEdge::Line(2)), end: Some(GridEdge::Line(4)) }));
    assert_eq!(apply("grid-area", "header").grid_row, Some(GridLine { start: name("header"), end: name("header") }));
    assert_eq!(
        apply("grid-column", "1 / -1").grid_column,
        Some(GridLine { start: Some(GridEdge::Line(1)), end: Some(GridEdge::Line(-1)) })
    );
    assert_eq!(
        apply("grid-row", "span 2").grid_row,
        Some(GridLine { start: Some(GridEdge::Span(2)), end: Some(GridEdge::Auto) })
    );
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
fn letter_spacing_in_em_is_a_multiple_of_the_element_font_size() {
    let mut style = Style { font_size: 24.0, ..Style::default() };
    apply_property(&mut style, "letter-spacing", "-0.0195em");
    assert!((style.letter_spacing + 0.468).abs() < 1e-4, "got {}", style.letter_spacing);
    apply_property(&mut style, "letter-spacing", "0.5rem");
    assert_eq!(style.letter_spacing, 8.0, "a rem stays a multiple of the root's 16px");
}

#[test]
fn letter_spacing_var_from_the_font_token_block_keeps_the_size_it_follows() {
    let sheet = CssStylesheet::parse(
        ":root { --ls-body: -0.0088em } .label { font: 600 15px/1.5 Inter; letter-spacing: var(--ls-body) }",
    );
    let style = sheet.resolve("span", Some("label"), None);
    assert_eq!(style.font_size, 15.0);
    assert!((style.letter_spacing + 0.132).abs() < 1e-4, "got {}", style.letter_spacing);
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
fn font_shorthand_families_is_the_text_after_size_and_line_height() {
    use super::properties::font_shorthand_families;
    assert_eq!(font_shorthand_families("400 0.9375rem/1.5 \"Inter\", sans-serif").as_deref(), Some("\"Inter\", sans-serif"));
    assert_eq!(font_shorthand_families("italic bold 12px / 2 \"Helvetica Neue\", Arial").as_deref(), Some("\"Helvetica Neue\", Arial"));
    assert_eq!(font_shorthand_families("14px Inter Fallback: Arial").as_deref(), Some("Inter Fallback: Arial"));
    // A body rule keeps its `!important` in the value it passes here.
    assert_eq!(font_shorthand_families("15px Inter!important").as_deref(), Some("Inter"));
    // No size, or a size with no family after it, names no family.
    assert_eq!(font_shorthand_families("600"), None);
    assert_eq!(font_shorthand_families("12px"), None);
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
fn font_shorthand_follows_a_compound_token_whose_family_is_a_var_chain() {
    // Compound's semibold body font: its weight and size are vars, and its family is a var that holds another var.
    let sheet = CssStylesheet::parse(
        ":root { --cpd-font-weight-semibold: 600; --cpd-font-size-body-md: 15px; --cpd-font-line-height-regular: 1.5; \
         --emoji: \"Apple Color Emoji\", \"Segoe UI Emoji\"; --cpd-font-family-sans: \"Inter\", var(--emoji), sans-serif; \
         --cpd-font-body-md-semibold: var(--cpd-font-weight-semibold) var(--cpd-font-size-body-md)/var(--cpd-font-line-height-regular) var(--cpd-font-family-sans) }\n\
         .x { font: var(--cpd-font-body-md-semibold) }",
    );
    let x = sheet.resolve("div", Some("x"), None);
    assert_eq!((x.font_weight, x.font_size), (600, 15.0));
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

#[test]
fn background_shorthand_takes_its_url_layer_with_the_position_and_cover_size() {
    // Both orders are written by apps: the browser's serialisation, and a template that puts the url last.
    for val in [r#"url("themes/lake.jpg") center center / cover fixed"#, "center/cover fixed url(themes/lake.jpg)"] {
        let s = apply("background", val);
        assert_eq!(s.background_image.as_deref(), Some("themes/lake.jpg"), "{val}");
        assert_eq!(s.background_position, Some((Val::Percent(50.0), Val::Percent(50.0))), "{val}");
        assert!(s.background_cover, "{val}");
    }
    // A gradient list keeps its gradient; the url in it is not taken as the image layer.
    let s = apply("background", "linear-gradient(red, blue), url(x.png)");
    assert!(!s.gradients.is_empty());
}

#[test]
fn background_initial_and_transparent_reset_the_colour_and_the_image() {
    let mut s = Style::default();
    apply_property(&mut s, "background-color", "#2e3649");
    apply_property(&mut s, "background", "url(themes/lake.jpg)");
    apply_property(&mut s, "background", "initial");
    assert_eq!((s.background_color, s.background_image.clone()), (Color::TRANSPARENT, None));
    apply_property(&mut s, "background-color", "#2e3649");
    apply_property(&mut s, "background", "url(themes/lake.jpg)");
    apply_property(&mut s, "background", "transparent");
    assert_eq!((s.background_color, s.background_image.clone()), (Color::TRANSPARENT, None));
}

#[test]
fn backdrop_filter_reads_its_blur_radius_from_a_class_rule() {
    assert_eq!(apply("backdrop-filter", "blur(20px)").backdrop_blur, 20.0);
    assert_eq!(apply("backdrop-filter", "blur(20px) saturate(180%)").backdrop_blur, 20.0);
    assert_eq!(apply("backdrop-filter", "none").backdrop_blur, 0.0);
    let sheet = CssStylesheet::parse("._glass { backdrop-filter: blur(20px); }");
    assert_eq!(sheet.resolve("div", Some("_glass"), None).backdrop_blur, 20.0);
}

#[test]
fn an_inset_box_shadow_ring_is_drawn_without_taking_layout_space() {
    // A browser paints `inset 0 0 0 1.5px` inside the box; it is not a border, so no width is reserved for it.
    let s = apply("box-shadow", "inset 0 0 0 1.5px rgb(204, 204, 204)");
    assert_eq!((s.inset_ring, s.border_width), (1.5, 0.0));
    assert!(s.box_shadow.is_none(), "an inset ring is not an outer shadow");
    // A later box-shadow that is not a ring clears it.
    let mut cleared = s;
    apply_property(&mut cleared, "box-shadow", "none");
    assert_eq!(cleared.inset_ring, 0.0);
}

#[test]
fn a_string_value_has_its_escapes_decoded() {
    let content = |css: &str| apply("content", css).generated_content.flatten().unwrap_or_default();
    assert_eq!(content(r#"'\2022'"#), "\u{2022}");
    // One white space ends the digits and belongs to the escape; a second one is text.
    assert_eq!(content(r#""\2022  a""#), "\u{2022} a");
    assert_eq!(content(r#""\0000411""#), "A1");
    assert_eq!(content(r#""a\"b\\c\d800""#), "a\"b\\c\u{FFFD}");
    assert_eq!(content("\"a\\\r\nb\""), "ab");
    assert_eq!(apply("background-image", r#"url("a\ b\29 .png")"#).background_image.as_deref(), Some("a b).png"));

    let sheet = CssStylesheet::parse(
        r#"body { font-family: "Ic\6Fn s", serif; }
           @font-face { font-family: 'Ic\6Fn s'; src: url(a\20 b.woff2); }
           .dot::before { content: "\2022"; }"#,
    );
    assert_eq!(sheet.primary_font_family.as_deref(), Some("Icon s, serif"));
    assert_eq!((sheet.font_faces[0].family.as_str(), sheet.font_faces[0].src.as_str()), ("Icon s", "a b.woff2"));
}

#[test]
fn a_side_colour_leaves_the_other_sides_theirs() {
    let sheet = CssStylesheet::parse(
        ".tab { border: 1px solid red; border-bottom-color: blue; }
         .line { border-bottom: 1px solid blue; }
         .reset { border-top-color: blue; border-color: red; }",
    );
    let sides = |class: &str| {
        let style = sheet.resolve("div", Some(class), None);
        [0, 1, 2, 3].map(|side| style.side_color(side))
    };
    let (red, blue, none) = (
        crate::values::parse_color("red").unwrap(),
        crate::values::parse_color("blue").unwrap(),
        Color::TRANSPARENT,
    );
    assert_eq!(sides("tab"), [red, red, blue, red]);
    assert_eq!(sides("line"), [none, none, blue, none]);
    assert_eq!(sides("reset"), [red; 4]);
}
