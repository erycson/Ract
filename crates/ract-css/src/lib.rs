//! Pure-Rust CSS parser & stylesheet resolver for Ract.
//!
//! Converts standard CSS rules (`.class`, `tag`) and inline CSS declarations
//! into `aura_layout::Style` for Flexbox + SDF GPU rendering.

use std::collections::{HashMap, HashSet};

use aura_layout::Style;

mod cache;
mod cascade;
mod compat;
mod properties;
mod resolve;
mod selector;
mod selector_match;
mod selector_parse;
#[cfg(test)]
mod selector_tests;
#[cfg(test)]
mod properties_tests;
mod stylesheet;
mod values;

pub use cache::fnv1a64;
pub use cascade::HoverStyles;
pub use properties::apply_property;
pub use resolve::{apply_declarations, apply_declarations_with_vars};
pub use selector::matches_media_query;
pub use selector_match::{CompiledSelector, ElementState, SelectorElement};
pub use values::parse_color;

pub(crate) const BIT_PADDING_TOP: u32 = 1 << 0;
pub(crate) const BIT_PADDING_RIGHT: u32 = 1 << 8;
pub(crate) const BIT_PADDING_BOTTOM: u32 = 1 << 9;
pub(crate) const BIT_PADDING_LEFT: u32 = 1 << 10;
pub(crate) const BIT_PADDING: u32 =
    BIT_PADDING_TOP | BIT_PADDING_RIGHT | BIT_PADDING_BOTTOM | BIT_PADDING_LEFT;
pub(crate) const BIT_MARGIN_TOP: u32 = 1 << 1;
pub(crate) const BIT_MARGIN_RIGHT: u32 = 1 << 11;
pub(crate) const BIT_MARGIN_BOTTOM: u32 = 1 << 12;
pub(crate) const BIT_MARGIN_LEFT: u32 = 1 << 13;
pub(crate) const BIT_MARGIN: u32 =
    BIT_MARGIN_TOP | BIT_MARGIN_RIGHT | BIT_MARGIN_BOTTOM | BIT_MARGIN_LEFT;
pub(crate) const BIT_FONT_WEIGHT: u32 = 1 << 14;
pub(crate) const BIT_CLEAR_SHADOW: u32 = 1 << 15;
pub(crate) const BIT_CLEAR_BACKGROUND_IMAGE: u32 = 1 << 16;
pub(crate) const BIT_COLOR_INHERIT: u32 = 1 << 17;
pub(crate) const BIT_BORDER_COLOR: u32 = 1 << 18;
pub(crate) const BIT_BORDER_RADIUS: u32 = 1 << 2;
pub(crate) const BIT_BORDER_WIDTH: u32 = 1 << 3;
pub(crate) const BIT_FLEX_DIR: u32 = 1 << 4;
pub(crate) const BIT_BG: u32 = 1 << 5;
pub(crate) const BIT_COLOR: u32 = 1 << 6;
pub(crate) const BIT_MAX_WIDTH: u32 = 1 << 7;
pub(crate) const BIT_POSITION: u32 = 1 << 19;
pub(crate) const BIT_FONT_SIZE: u32 = 1 << 20;
pub(crate) const BIT_FONT_STYLE: u32 = 1 << 21;
pub(crate) const BIT_TEXT_DECORATION: u32 = 1 << 22;
pub(crate) const BIT_LIST_POSITION: u32 = 1 << 23;
pub(crate) const BIT_LINE_HEIGHT: u32 = 1 << 24;
pub(crate) const BIT_TEXT_TRANSFORM: u32 = 1 << 25;

pub(crate) fn debug_log_missing(category: &str, item: &str) {
    if std::env::var_os("RACT_DEBUG").is_none() {
        return;
    }
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    let set = SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    let key = format!("{category}:{item}");
    if let Ok(mut guard) = set.lock() {
        if guard.insert(key) {
            eprintln!("[RACT_DEBUG][CSS][{category}] {item}");
        }
    }
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct CssRule {
    pub style: Style,
    pub mask: u32,
    pub local_vars: Vec<(String, String)>,
    pub var_decls: Option<String>,
    /// Lengths that depend on the font size, which the cascade resolves once the element's own size is known.
    pub(crate) rel: Option<Box<RelLen>>,
}

/// A font-size declaration whose value depends on the parent's size.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum FontRel {
    /// `em`: a multiple of the parent's font size.
    Em(f32),
    Inherit,
}

/// The font-relative parts of a declaration block. Margins are in `em` of the element's own final font size.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct RelLen {
    /// Top, right, bottom, left. None where the block sets no `em` margin on that side.
    pub margin_em: [Option<f32>; 4],
    pub font: Option<FontRel>,
    /// A px or rem line height, which the cascade turns into a ratio of the element's final font size.
    pub line_px: Option<f32>,
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct FontFaceRule {
    pub family: String,
    pub src: String,
    /// The `unicode-range` code points as inclusive (first, last) pairs. Empty when the face names none.
    pub unicode_range: Vec<(u32, u32)>,
}

impl FontFaceRule {
    /// Whether the face covers `ch`. A face with no `unicode-range` covers every character.
    pub fn covers(&self, ch: char) -> bool {
        self.unicode_range.is_empty() || self.unicode_range.iter().any(|&(first, last)| (first..=last).contains(&(ch as u32)))
    }
}

/// The viewport that `CssStylesheet::parse` evaluates `@media` queries at, in CSS pixels (width, height).
pub const DEFAULT_VIEWPORT: (f32, f32) = (1280.0, 800.0);

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct CssStylesheet {
    /// Every style rule, one per complex selector, in source order. Pseudo-element rules are in here too.
    pub(crate) rules: Vec<cascade::Rule>,
    /// The declaration blocks the rules point at. A block is kept once, however many selectors in its list share it.
    pub(crate) decls: Vec<CssRule>,
    /// The buckets over `rules`. Rebuilt after a cache load, so it is not stored.
    #[serde(skip)]
    pub(crate) index: cascade::Index,
    pub keyframes: HashMap<String, CssRule>,
    /// Attribute names that selectors read, which the bridge supplies with each element.
    pub used_attr_keys: HashSet<String>,
    pub vars: HashMap<String, String>,
    pub primary_font_family: Option<String>,
    pub font_faces: Vec<FontFaceRule>,
    raw_css: String,
    runtime_vars: HashMap<String, String>,
    runtime_theme: Option<String>,
    runtime_root_classes: Vec<String>,
    /// Layer names by rank, so a later sheet's layers continue the same order.
    layer_names: Vec<String>,
    /// A hash of each rule's selector text, so an appended sheet can tell when it repeats one. A collision only makes
    /// the append rebuild the sheet, which is always correct.
    rule_keys: HashSet<u64>,
    /// The next source-order number.
    next_order: u32,
    /// The viewport the `@media` queries were last evaluated at.
    viewport: (f32, f32),
    /// Every `@media` query text the parse evaluated, so a viewport change can tell whether one of its answers flips.
    media_seen: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use aura_layout::{Color, FlexDir, Val};
    use crate::values::to_kebab_case;

    #[test]
    fn parses_css_stylesheet_and_resolves_classes() {
        let css = r#"
            .card {
                background-color: #1e293b;
                border-radius: 12px;
                padding: 16px 24px;
                flex-direction: row;
                gap: 8px;
            }
            .primary {
                background-color: #6366f1;
            }
        "#;
        let sheet = CssStylesheet::parse(css);
        let style = sheet.resolve("div", Some("card primary"), None);
        assert_eq!(style.background_color, Color::hex("#6366f1"));
        assert_eq!(style.border_radius, 12.0);
        assert_eq!(style.padding.top, Val::Px(16.0));
        assert_eq!(style.padding.left, Val::Px(24.0));
        assert_eq!(style.flex_direction, FlexDir::Row);
        assert_eq!(style.gap, 8.0);
    }

    #[test]
    fn a_later_flex_display_keeps_an_earlier_flex_direction() {
        let sheet = CssStylesheet::parse(
            ".page{flex-direction:column}.page,.modal{display:flex}.row{display:flex}",
        );
        assert_eq!(sheet.resolve("div", Some("page"), None).flex_direction, FlexDir::Column);
        assert_eq!(sheet.resolve("div", Some("row"), None).flex_direction, FlexDir::Row);
    }

    #[test]
    fn supports_camel_case_properties() {
        let mut style = Style::default();
        apply_property(&mut style, &to_kebab_case("backgroundColor"), "#ff0000");
        apply_property(&mut style, &to_kebab_case("fontSize"), "20px");
        assert_eq!(style.background_color, Color::hex("#ff0000"));
        assert_eq!(style.font_size, 20.0);
    }

    #[test]
    fn binary_css_cache_reparses_for_a_viewport_that_changes_a_media_answer() {
        let dir = std::env::temp_dir().join(format!("ract_rcss_vp_test_{}", std::process::id()));
        let path = dir.join("test.rcss");
        let _ = std::fs::remove_dir_all(&dir);
        let css = ".card { border-radius: 8px; } @media (max-width: 600px) { .card { border-radius: 2px; } }";

        let (wide, hit_wide) = CssStylesheet::parse_cached(css, Some(&path), (1280.0, 800.0));
        assert!(!hit_wide);
        assert_eq!(wide.resolve("div", Some("card"), None).border_radius, 8.0);

        // Same breakpoint side: the cached sheet still holds.
        let (wide_again, hit_again) = CssStylesheet::parse_cached(css, Some(&path), (1100.0, 700.0));
        assert!(hit_again);
        assert_eq!(wide_again.resolve("div", Some("card"), None).border_radius, 8.0);

        // Across the breakpoint the cache is not used, and the narrow answer is what the sheet gives.
        let (narrow, hit_narrow) = CssStylesheet::parse_cached(css, Some(&path), (500.0, 800.0));
        assert!(!hit_narrow);
        assert_eq!(narrow.resolve("div", Some("card"), None).border_radius, 2.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_selector_list_shares_one_declaration_block() {
        let sheet = CssStylesheet::parse(".a, .b, .c { margin: 4px; } .d { color: #111111; }");
        // The user-agent rules come first in the store, so count and index only the author ones.
        let ua_blocks = CssStylesheet::parse("").decls.len();
        let author: Vec<&cascade::Rule> = sheet.rules.iter().filter(|r| !r.ua).collect();
        assert_eq!(author.len(), 4, "one rule per complex selector");
        assert_eq!(sheet.decls.len() - ua_blocks, 2, "the three selectors of the list point at one block");
        assert_eq!(author[0].normal, author[2].normal);
        assert_eq!(sheet.resolve("div", Some("b"), None).margin.top, Val::Px(4.0));
    }

    #[test]
    fn resolves_css_custom_properties() {
        let css = r#"
            :root { --bg: #0f172a; --radius: 10px; }
            .panel { background-color: var(--bg); border-radius: var(--radius); }
        "#;
        let sheet = CssStylesheet::parse(css);
        let style = sheet.resolve("div", Some("panel"), None);
        assert_eq!(style.background_color, Color::hex("#0f172a"));
        assert_eq!(style.border_radius, 10.0);
    }

    #[test]
    fn binary_css_cache_hits_and_invalidates_on_change() {
        let dir = std::env::temp_dir().join(format!("ract_rcss_test_{}", std::process::id()));
        let path = dir.join("test.rcss");
        let _ = std::fs::remove_dir_all(&dir);

        let css1 = ".card { background-color: #1e293b; border-radius: 8px; }";
        let (s1, hit1) = CssStylesheet::parse_cached(css1, Some(&path), DEFAULT_VIEWPORT);
        assert!(!hit1);
        assert!(path.exists());
        assert_eq!(s1.resolve("div", Some("card"), None).border_radius, 8.0);

        let (s2, hit2) = CssStylesheet::parse_cached(css1, Some(&path), DEFAULT_VIEWPORT);
        assert!(hit2);
        assert_eq!(s2.resolve("div", Some("card"), None).border_radius, 8.0);
        assert_eq!(s2.resolve("div", Some("card"), None).background_color, Color::hex("#1e293b"));

        let css2 = ".card { background-color: #ef4444; border-radius: 16px; }";
        let (s3, hit3) = CssStylesheet::parse_cached(css2, Some(&path), DEFAULT_VIEWPORT);
        assert!(!hit3);
        assert_eq!(s3.resolve("div", Some("card"), None).border_radius, 16.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_css_grid_tracks_and_spans() {
        let css = r#"
            .grid {
                display: grid;
                grid-template-columns: repeat(3, 1fr);
                grid-template-rows: 80px auto;
                column-gap: 12px;
                row-gap: 8px;
            }
            .wide {
                grid-column: 1 / span 2;
            }
        "#;
        let sheet = CssStylesheet::parse(css);
        let g = sheet.resolve("div", Some("grid"), None);
        assert_eq!(g.display, aura_layout::DisplayMode::Grid);
        assert_eq!(g.grid_template_columns.len(), 3);
        assert_eq!(g.grid_template_rows.len(), 2);
        assert_eq!(g.column_gap, Some(12.0));
        assert_eq!(g.row_gap, Some(8.0));
        let w = sheet.resolve("div", Some("wide"), None);
        assert_eq!(
            w.grid_column,
            Some(aura_layout::GridLine { start: Some(aura_layout::GridEdge::Line(1)), end: Some(aura_layout::GridEdge::Span(2)) })
        );
    }

    #[test]
    fn parses_table_display_roles_and_table_properties() {
        use aura_layout::{DisplayMode, TableRole};
        let css = r#"
            .t { display: inline-table; border-spacing: 4px 2px; table-layout: fixed; }
            .c { display: table-cell; vertical-align: middle; }
            .r { display: table-row; }
            .g { display: table-column-group; }
            .k { display: table-caption; caption-side: bottom; }
            .l { border-collapse: collapse; }
        "#;
        let sheet = CssStylesheet::parse(css);
        let t = sheet.resolve("div", Some("t"), None);
        assert_eq!(t.display, DisplayMode::Table);
        assert!(t.inline, "inline-table is inline");
        assert_eq!(t.border_spacing, Some(4.0));
        assert!(t.table_fixed);
        assert_eq!(sheet.resolve("div", Some("c"), None).display, DisplayMode::TableRole(TableRole::Cell));
        assert_eq!(sheet.resolve("div", Some("c"), None).vertical_align, Some(aura_layout::Align::Center));
        assert_eq!(sheet.resolve("div", Some("r"), None).display, DisplayMode::TableRole(TableRole::Row));
        assert_eq!(sheet.resolve("div", Some("g"), None).display, DisplayMode::TableRole(TableRole::ColumnGroup));
        let k = sheet.resolve("div", Some("k"), None);
        assert_eq!(k.display, DisplayMode::TableRole(TableRole::Caption));
        assert!(k.caption_bottom);
        assert!(sheet.resolve("div", Some("l"), None).border_collapse);
    }

    #[test]
    fn display_contents_is_its_own_display_mode() {
        let sheet = CssStylesheet::parse(".w { display: contents; }");
        assert_eq!(sheet.resolve("div", Some("w"), None).display, aura_layout::DisplayMode::Contents);
    }

    #[test]
    fn position_fixed_is_cleared_by_a_later_position() {
        assert!(CssStylesheet::parse(".f { position: fixed; }").resolve("div", Some("f"), None).position_fixed);
        // The more specific rule comes later and sets position: relative, so the element is no longer fixed.
        let sheet = CssStylesheet::parse(".f { position: fixed; } div.f { position: relative; }");
        assert!(!sheet.resolve("div", Some("f"), None).position_fixed);
    }

    #[test]
    fn cached_sheet_keeps_position_fixed() {
        let css = ".f { position: fixed; } div.f { position: fixed; }";
        let path = std::env::temp_dir().join(format!("ract-css-fixed-{}.rcss", std::process::id()));
        let (_, first_hit) = CssStylesheet::parse_cached(css, Some(&path), (800.0, 600.0));
        let (sheet, second_hit) = CssStylesheet::parse_cached(css, Some(&path), (800.0, 600.0));
        let _ = std::fs::remove_file(&path);
        assert!(!first_hit && second_hit, "the second parse reads the cache written by the first");
        assert!(sheet.resolve("div", Some("f"), None).position_fixed);
    }

    #[test]
    fn supports_tailwind_v3_escaped_selectors_color4_and_borders() {
        let css = r#"
            .bg-\[\#1c2128\] {
                --tw-bg-opacity: 1;
                background-color: rgb(28 33 40 / var(--tw-bg-opacity, 1));
            }
            .w-\[804px\] { width: 804px; }
            .text-\[14px\] { font-size: 14px; }
            .py-2\.5 { padding-top: 10px; padding-bottom: 10px; }
            .border { border-width: 1px; }
            .border-b { border-bottom-width: 1px; }
            .border-\[\#444e5c\] {
                --tw-border-opacity: 1;
                border-color: rgb(68 78 92 / var(--tw-border-opacity, 1));
            }
        "#;
        let sheet = CssStylesheet::parse(css);
        let s = sheet.resolve(
            "div",
            Some("bg-[#1c2128] w-[804px] text-[14px] py-2.5 border border-[#444e5c]"),
            None,
        );
        assert_eq!(s.background_color, Color::rgba(28, 33, 40, 1.0));
        assert_eq!(s.width, Val::Px(804.0));
        assert_eq!(s.font_size, 14.0);
        assert_eq!(s.padding.top, Val::Px(10.0));
        assert_eq!(s.padding.bottom, Val::Px(10.0));
        assert_eq!(s.border_width, 1.0);
        assert_eq!(s.border_color, Color::rgba(68, 78, 92, 1.0));

        let sb = sheet.resolve("div", Some("border-b border-[#444e5c]"), None);
        assert_eq!(sb.border_widths[2], 1.0);
        assert_eq!(sb.border_color, Color::rgba(68, 78, 92, 1.0));

        // Direct parse_color with Color 4 var() fallback
        assert_eq!(
            parse_color("rgb(28 33 40 / var(--tw-bg-opacity, 0.5))"),
            Some(Color::rgba(28, 33, 40, 0.5))
        );
    }

    #[test]
    fn supports_combinators_pseudo_classes_transforms_and_keyframes() {
        let css = r#"
            @keyframes fadeIn {
                from { opacity: 0; }
                to { opacity: 0.75; }
            }
            .nav > a { color: #38bdf8; }
            input:checked ~ .panel { opacity: 0.5; }
            .item:first-child { margin-top: 0px; }
            .item:last-child { margin-bottom: 0px; }
            button:disabled { opacity: 0.4; }
            .tab:not(.active) { color: #94a3b8; }
            .moved {
                transform: translate(12px, 24px) scale(1.5) rotate(30deg);
                transition: all 250ms ease;
            }
        "#;
        let sheet = CssStylesheet::parse(css);
        assert!(sheet.keyframes.contains_key("fadeIn"));
        assert!((sheet.keyframes["fadeIn"].style.opacity - 0.75).abs() < 0.01);

        let nav_link = sheet.resolve_with_ancestors("a", None, &["nav".to_string()], None);
        assert_eq!(nav_link.color, Color::hex("#38bdf8"));

        let panel = sheet.resolve_with_sibling(
            "div",
            Some("panel"),
            &[],
            &[],
            Some(("input", "", true)),
            None,
        );
        assert!((panel.opacity - 0.5).abs() < 0.01);

        let first = sheet.resolve_with_attrs("div", Some("item"), &[("nth-child", "1")], &[], None);
        assert_eq!(first.margin.top, Val::Px(0.0));

        let last = sheet.resolve_with_attrs("div", Some("item"), &[("last-child", "true")], &[], None);
        assert_eq!(last.margin.bottom, Val::Px(0.0));

        let dis = sheet.resolve_with_attrs("button", None, &[("disabled", "true")], &[], None);
        assert!((dis.opacity - 0.4).abs() < 0.01);

        let inactive = sheet.resolve("div", Some("tab"), None);
        assert_eq!(inactive.color, Color::hex("#94a3b8"));
        let active = sheet.resolve("div", Some("tab active"), None);
        assert_ne!(active.color, Color::hex("#94a3b8"));

        let moved = sheet.resolve("div", Some("moved"), None);
        assert!((moved.translate_x - 12.0).abs() < 0.01);
        assert!((moved.translate_y - 24.0).abs() < 0.01);
        assert!((moved.scale_x - 1.5).abs() < 0.01);
        assert!((moved.scale_y - 1.5).abs() < 0.01);
        assert!((moved.rotate_deg - 30.0).abs() < 0.01);
        assert!((moved.transition_ms - 250.0).abs() < 0.01);
    }

    #[test]
    fn appended_layers_resolve_like_a_full_parse() {
        let base = r#"
            :root { --accent: #336699; }
            .a { color: #111111; }
            .c { margin: 4px; }
            @keyframes spin { to { opacity: 0.5; } }
        "#;
        let layer = r#"
            .z { color: var(--accent); }
            .b > .z { padding: 2px; }
            .q::before { content: "x"; }
            .c:not(.d) { width: 7px; }
            @keyframes spin { to { opacity: 0.25; } }
            @keyframes pulse { to { opacity: 1; } }
            body { font-family: Other, sans-serif; }
            @font-face { font-family: Icons; src: url(icons.woff2); }
        "#;
        let mut fast = CssStylesheet::parse(base);
        assert!(fast.append_layer(layer), "new keys and no new variables merge in place");
        let full = CssStylesheet::parse(&format!("{base}\n{layer}"));

        let same = |tag: &str, class: &str, ancestors: &[String]| {
            fast.resolve_with_ancestors(tag, Some(class), ancestors, None)
                == full.resolve_with_ancestors(tag, Some(class), ancestors, None)
        };
        assert!(same("div", "z", &["b".to_string()]));
        assert!(same("div", "z", &[]));
        assert!(same("div", "q", &[]));
        assert!(same("div", "c", &[]));
        assert!(same("div", "a", &[]));
        assert_eq!(fast.keyframes["spin"].style.opacity, full.keyframes["spin"].style.opacity);
        assert_eq!(fast.keyframes["pulse"].style.opacity, full.keyframes["pulse"].style.opacity);
        assert_eq!(fast.font_faces.len(), full.font_faces.len());
        assert_eq!(fast.primary_font_family, full.primary_font_family);

        assert!(!fast.append_layer(".k { --fresh: 1px; }"), "a new variable needs a rebuild");
        assert!(!fast.vars.contains_key("--fresh"), "a refused layer changes nothing");
        assert!(!fast.append_layer(".a { margin: 9px; }"), "a shared rule key needs a rebuild");
    }

    #[test]
    fn a_later_declaration_clears_a_value_an_earlier_one_set() {
        let sheet = CssStylesheet::parse(
            ".big { font-size: 40px } .std { font-size: 16px } i { font-style: italic } \
             .plain { font-style: normal } u { text-decoration: underline } .none { text-decoration: none }",
        );
        // A font size equal to the default still overrides a larger one before it.
        assert_eq!(sheet.resolve("div", Some("big std"), None).font_size, 16.0);
        assert!(sheet.resolve("i", None, None).font_italic);
        assert!(!sheet.resolve("i", Some("plain"), None).font_italic);
        assert!(sheet.resolve("u", None, None).text_underline);
        assert!(!sheet.resolve("u", Some("none"), None).text_underline);
    }

    #[test]
    fn em_margins_and_font_sizes_resolve_against_the_final_font_size() {
        let sheet = CssStylesheet::parse(
            "h2 { font-size: 1.5em; margin-block: 0.83em; } .big { font-size: 40px } .gap { margin: 0.5em 2px } \
             .inh { font-size: inherit } .a { margin-top: 1em } .b { margin-top: 3px }",
        );
        let parent = |px: f32| Some(Style { font_size: px, ..Style::default() });
        // A heading takes 1.5em of its parent's size, and its margin is in the size it ends with.
        let h2 = sheet.resolve("h2", None, parent(20.0));
        assert_eq!(h2.font_size, 30.0);
        assert_eq!(h2.margin.top, Val::Px(0.83 * 30.0));
        // A px size later in the cascade wins, and the margin still scales with it.
        let big = sheet.resolve("h2", Some("big"), parent(20.0));
        assert_eq!(big.font_size, 40.0);
        assert_eq!(big.margin.bottom, Val::Px(0.83 * 40.0));
        // inherit takes the parent's size.
        assert_eq!(sheet.resolve("div", Some("inh"), parent(20.0)).font_size, 20.0);
        // A shorthand with a px value on one axis: the em sides scale, the px side is exact.
        let gap = sheet.resolve("p", Some("gap"), parent(10.0));
        assert_eq!((gap.margin.top, gap.margin.left), (Val::Px(5.0), Val::Px(2.0)));
        // A later px margin on the same side replaces the em one.
        assert_eq!(sheet.resolve("div", Some("a b"), parent(10.0)).margin.top, Val::Px(3.0));
    }

    #[test]
    fn a_px_line_height_is_a_ratio_of_the_final_font_size() {
        let sheet = CssStylesheet::parse(
            ".px { line-height: 35px } .rem { line-height: 2.1875rem } .sized { font-size: 12px; line-height: 24px } \
             .unitless { line-height: 1.5 } .later { line-height: 35px; line-height: 1.5 }",
        );
        let parent = |px: f32| Some(Style { font_size: px, ..Style::default() });
        // 35px is 35 / 15 of a 15px inherited size, not of the 16px default it is written against.
        assert!((sheet.resolve("div", Some("px"), parent(15.0)).line_height - 35.0 / 15.0).abs() < 1e-4);
        assert!((sheet.resolve("div", Some("rem"), parent(15.0)).line_height - 35.0 / 15.0).abs() < 1e-4);
        // The size the box ends with counts, including one it declares itself.
        assert!((sheet.resolve("div", Some("sized"), parent(16.0)).line_height - 2.0).abs() < 1e-4);
        // A unitless ratio is taken as it is, and a later one replaces an earlier px value.
        assert_eq!(sheet.resolve("div", Some("unitless"), parent(15.0)).line_height, 1.5);
        assert_eq!(sheet.resolve("div", Some("later"), parent(15.0)).line_height, 1.5);
        // A font shorthand later in the cascade sets the line height too: 22.5px of its 15px font is 1.5.
        let font = CssStylesheet::parse(".a { line-height: 35px } .b { font: 600 15px/22.5px sans-serif }");
        assert_eq!(font.resolve("div", Some("a b"), parent(16.0)).line_height, 1.5);
    }

    #[test]
    fn normal_line_height_replaces_a_ratio_or_px_and_a_font_shorthand_resets_to_it() {
        let sheet = CssStylesheet::parse(
            ".ratio { line-height: 1.5 } .px { line-height: 35px } .normal { line-height: 1.5; line-height: normal } \
             .later { line-height: 35px; line-height: normal } .shorthand { font: 15px sans-serif }",
        );
        let parent = |px: f32| Some(Style { font_size: px, ..Style::default() });
        assert_eq!(sheet.resolve("div", Some("normal"), parent(16.0)).line_height, aura_layout::LINE_HEIGHT_NORMAL);
        assert_eq!(sheet.resolve("div", Some("later"), parent(16.0)).line_height, aura_layout::LINE_HEIGHT_NORMAL, "a later normal replaces a px one");
        // A font shorthand with no line height in it resets the line height to normal, as a browser does.
        assert_eq!(sheet.resolve("div", Some("ratio shorthand"), parent(16.0)).line_height, aura_layout::LINE_HEIGHT_NORMAL);
    }

    #[test]
    fn a_font_size_it_cannot_read_keeps_the_inherited_size() {
        let sheet = CssStylesheet::parse(".pct { font-size: 100% } .kw { font-size: larger }");
        let parent = || Some(Style { font_size: 13.0, ..Style::default() });
        assert_eq!(sheet.resolve("button", Some("pct"), parent()).font_size, 13.0);
        assert_eq!(sheet.resolve("button", Some("kw"), parent()).font_size, 13.0);
    }

    #[test]
    fn an_author_px_size_beats_the_ua_em_size() {
        let sheet = CssStylesheet::parse("h1.big { font-size: 1.5rem }");
        let parent = Some(Style { font_size: 15.0, ..Style::default() });
        assert_eq!(sheet.resolve("h1", Some("big"), parent).font_size, 24.0);
    }

    #[test]
    fn a_descendant_px_size_beats_the_ua_em_size() {
        let sheet = CssStylesheet::parse(".wrap h1 { font-size: 1.5rem }");
        let parent = Some(Style { font_size: 15.0, ..Style::default() });
        let ancestors = ["wrap".to_string()];
        assert_eq!(sheet.resolve_with_ancestors("h1", None, &ancestors, parent).font_size, 24.0);
        let real = CssStylesheet::parse(
            ".mx_AuthBody h1{color:var(--c);font-size:1.5rem;font-weight:var(--w);margin-top:var(--m)}",
        );
        let parent = Some(Style { font_size: 15.0, ..Style::default() });
        let ancestors = ["mx_AuthBody".to_string()];
        assert_eq!(real.resolve_with_ancestors("h1", None, &ancestors, parent).font_size, 24.0);
    }

    #[test]
    fn a_font_shorthand_resets_the_ua_size_and_weight() {
        let sheet = CssStylesheet::parse("h1.x { font: 600 1.5rem/1.875rem sans-serif } h2.y { font: 400 1rem serif }");
        let parent = || Some(Style { font_size: 15.0, ..Style::default() });
        let h1 = sheet.resolve("h1", Some("x"), parent());
        assert_eq!((h1.font_size, h1.font_weight), (24.0, 600));
        let h2 = sheet.resolve("h2", Some("y"), parent());
        assert_eq!((h2.font_size, h2.font_weight), (16.0, 400));
    }

    #[test]
    fn ua_rules_apply_only_where_no_author_rule_speaks() {
        let none = CssStylesheet::parse("");
        let h1 = none.resolve("h1", None, None);
        assert_eq!((h1.font_size, h1.font_weight), (32.0, 700));
        assert_eq!(h1.margin.top, Val::Px(0.67 * 32.0));
        assert_eq!(none.resolve("p", None, None).margin.top, Val::Px(16.0));
        assert_eq!(none.resolve("div", None, None).font_size, 16.0, "a plain div keeps the inherited size");
        assert_eq!(none.resolve("script", None, None).display, aura_layout::DisplayMode::None);
        assert_eq!(none.resolve("body", None, None).margin.top, Val::Px(8.0));
        assert!(none.resolve("em", None, None).font_italic);
        assert!(none.resolve("s", None, None).text_line_through);
    }

    #[test]
    fn author_rules_beat_ua_rules_whatever_their_specificity() {
        // The user-agent `ul ul` rule is the more specific selector, but the author rule still wins.
        let sheet = CssStylesheet::parse("ul { list-style-type: square } ul { margin: 0 }");
        let nested = sheet.resolve_with_ancestors("ul", None, &["ul".to_string()], None);
        assert_eq!(nested.list_style, Some(aura_layout::ListStyle::Square));
        assert_eq!(nested.margin.top, Val::Px(0.0));
        // An author font size and weight win over the heading's.
        let plain = CssStylesheet::parse("h1 { font-size: inherit; font-weight: normal }");
        let h1 = plain.resolve("h1", None, Some(Style { font_size: 20.0, ..Style::default() }));
        assert_eq!((h1.font_size, h1.font_weight), (20.0, 400));
    }

    #[test]
    fn a_preflight_style_reset_leaves_the_ua_headings_and_lists_plain() {
        // A reset in the shape of Tailwind's preflight: it zeroes margins and padding, sets list-style to none,
        // and inherits heading sizes. Each rule must win over the user-agent one it resets.
        let sheet = CssStylesheet::parse(
            "*, ::before, ::after { margin: 0; padding: 0; } \
             h1, h2 { font-size: inherit; font-weight: inherit; } \
             ol, ul { list-style: none; } \
             i.fa { font-style: normal; }",
        );
        let h1 = sheet.resolve("h1", None, None);
        assert_eq!((h1.font_size, h1.font_weight), (16.0, 400));
        assert_eq!(h1.margin.top, Val::Px(0.0));
        let ul = sheet.resolve("ul", None, None);
        assert_eq!((ul.list_style, ul.padding.left), (Some(aura_layout::ListStyle::None), Val::Px(0.0)));
        assert!(!sheet.resolve("i", Some("fa"), None).font_italic);
        assert!(sheet.resolve("i", None, None).font_italic);
    }
}
