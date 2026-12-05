//! Pure-Rust CSS parser & stylesheet resolver for Ract.
//!
//! Converts standard CSS rules (`.class`, `tag`) and inline CSS declarations
//! into `aura_layout::Style` for Flexbox + SDF GPU rendering.

use std::collections::{HashMap, HashSet};

use aura_layout::{PseudoBox, Style};

mod properties;
mod resolve;
mod stylesheet;
mod values;

pub use properties::apply_property;
pub use resolve::{apply_declarations, apply_declarations_with_vars};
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
pub(crate) const BIT_BORDER_RADIUS: u32 = 1 << 2;
pub(crate) const BIT_BORDER_WIDTH: u32 = 1 << 3;
pub(crate) const BIT_FLEX_DIR: u32 = 1 << 4;
pub(crate) const BIT_BG: u32 = 1 << 5;
pub(crate) const BIT_COLOR: u32 = 1 << 6;
pub(crate) const BIT_MAX_WIDTH: u32 = 1 << 7;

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
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct FontFaceRule {
    pub family: String,
    pub src: String,
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct CssStylesheet {
    before: Option<Box<CssStylesheet>>,
    pub rules: HashMap<String, CssRule>,
    pub descendant_rules: Vec<(Vec<String>, String, CssRule)>,
    pub after_rules: HashMap<String, PseudoBox>,
    pub after_checked_rules: HashMap<String, PseudoBox>,
    pub used_attr_keys: HashSet<String>,
    pub vars: HashMap<String, String>,
    pub primary_font_family: Option<String>,
    pub font_faces: Vec<FontFaceRule>,
    raw_css: String,
    runtime_vars: HashMap<String, String>,
    runtime_theme: Option<String>,
    runtime_root_classes: Vec<String>,
    #[serde(skip)]
    injected_hashes: HashSet<u64>,
}

pub use stylesheet::matches_media_query;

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
    fn supports_camel_case_properties() {
        let mut style = Style::default();
        apply_property(&mut style, &to_kebab_case("backgroundColor"), "#ff0000");
        apply_property(&mut style, &to_kebab_case("fontSize"), "20px");
        assert_eq!(style.background_color, Color::hex("#ff0000"));
        assert_eq!(style.font_size, 20.0);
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
        let (s1, hit1) = CssStylesheet::parse_cached(css1, Some(&path));
        assert!(!hit1);
        assert!(path.exists());
        assert_eq!(s1.resolve("div", Some("card"), None).border_radius, 8.0);

        let (s2, hit2) = CssStylesheet::parse_cached(css1, Some(&path));
        assert!(hit2);
        assert_eq!(s2.resolve("div", Some("card"), None).border_radius, 8.0);
        assert_eq!(s2.resolve("div", Some("card"), None).background_color, Color::hex("#1e293b"));

        let css2 = ".card { background-color: #ef4444; border-radius: 16px; }";
        let (s3, hit3) = CssStylesheet::parse_cached(css2, Some(&path));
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
        assert_eq!(w.grid_column, Some(aura_layout::GridLine { start: 1, end: 0, span: 2 }));
    }
}
