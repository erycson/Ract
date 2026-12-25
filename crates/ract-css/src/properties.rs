//! CSS property application onto `aura_layout::Style`.

use aura_layout::{Align, DisplayMode, FlexDir, Justify, ListStyle, OverflowMode, Style, TableRole, LINE_HEIGHT_NORMAL};

use crate::debug_log_missing;
use crate::values::{split_ws, 
    parse_color, parse_edges, parse_gradient, parse_px, parse_val, split_top_level_commas, unescape,
};

pub fn apply_property(style: &mut Style, prop: &str, val: &str) {
    if apply_layout_property(style, prop, val) || apply_visual_property(style, prop, val) {
        return;
    }
    match prop {
        "font-family"
        | "text-decoration-color"
        | "text-underline-offset"
        | "overflow-wrap"
        | "-webkit-line-clamp"
        | "-webkit-box-orient"
        | "-webkit-font-smoothing"
        | "text-rendering"
        // shortcut: taffy 0.7 has no order field on its style, so children keep document order, upgrade when layout reorders by order.
        | "order"
        | "scrollbar-gutter"
        | "scrollbar-width"
        | "scrollbar-color"
        | "cursor"
        | "outline"
        | "outline-offset"
        | "pointer-events"
        | "appearance"
        | "resize"
        | "accent-color"
        | "color-scheme"
        | "object-fit"
        | "clip"
        | "-webkit-app-region"
        | "isolation"
        | "background-repeat"
        | "background-clip"
        | "filter"
        | "clip-path"
        | "transition"
        | "transition-timing-function"
        | "animation"
        | "animation-delay"
        | "will-change"
        | "grid-template-columns"
        | "grid-auto-rows" => {}
        other => debug_log_missing("UNIMPL_PROP", other),
    }
}

/// Sets one edge of a placement, as the longhands do, and keeps the other edge.
fn set_grid_edge(line: &mut Option<aura_layout::GridLine>, start: bool, edge: aura_layout::GridEdge) {
    let line = line.get_or_insert_with(Default::default);
    if start {
        line.start = Some(edge);
    } else {
        line.end = Some(edge);
    }
}

fn apply_layout_property(style: &mut Style, prop: &str, val: &str) -> bool {
    match prop {
        "float" => match val {
            "left" => style.float = Some(aura_layout::FloatSide::Left),
            "right" => style.float = Some(aura_layout::FloatSide::Right),
            "none" => style.float = Some(aura_layout::FloatSide::None),
            _ => {}
        },
        "box-sizing" => match val {
            "border-box" => style.content_box = Some(false),
            "content-box" | "initial" => style.content_box = Some(true),
            _ => {}
        },
        "position" => {
            style.position_absolute = matches!(val, "absolute" | "fixed");
            style.position_fixed = val == "fixed";
        }
        "top" => style.inset.top = parse_val(val),
        "right" => style.inset.right = parse_val(val),
        "bottom" => style.inset.bottom = parse_val(val),
        "left" => style.inset.left = parse_val(val),
        "inset" => style.inset = parse_edges(val),
        "display" => {
            style.display = match val {
                "none" => DisplayMode::None,
                "contents" => DisplayMode::Contents,
                "block" => DisplayMode::Block,
                "grid" | "inline-grid" => DisplayMode::Grid,
                "table" | "inline-table" => DisplayMode::Table,
                "table-row" => DisplayMode::TableRole(TableRole::Row),
                "table-row-group" => DisplayMode::TableRole(TableRole::RowGroup),
                "table-header-group" => DisplayMode::TableRole(TableRole::HeaderGroup),
                "table-footer-group" => DisplayMode::TableRole(TableRole::FooterGroup),
                "table-cell" => DisplayMode::TableRole(TableRole::Cell),
                "table-caption" => DisplayMode::TableRole(TableRole::Caption),
                "table-column" => DisplayMode::TableRole(TableRole::Column),
                "table-column-group" => DisplayMode::TableRole(TableRole::ColumnGroup),
                _ => DisplayMode::Flex,
            };
            style.inline = matches!(val, "inline-flex" | "inline-block" | "inline" | "inline-grid" | "inline-table");
        }
        "vertical-align" => {
            style.vertical_align = match val {
                "top" | "text-top" | "baseline" | "sub" | "super" => Some(Align::Start),
                "middle" => Some(Align::Center),
                "bottom" | "text-bottom" => Some(Align::End),
                _ => style.vertical_align,
            };
        }
        "border-spacing" => {
            if let Some(px) = split_ws(val).into_iter().next().and_then(parse_px) {
                style.border_spacing = Some(px);
            }
        }
        "border-collapse" => style.border_collapse = val == "collapse",
        "table-layout" => style.table_fixed = val == "fixed",
        "caption-side" => style.caption_bottom = val == "bottom",
        "grid-template-columns" => {
            let tracks = crate::values::parse_grid_tracks(val);
            if !tracks.is_empty() {
                style.grid_template_columns = tracks;
            }
        }
        "grid-template-rows" => {
            let tracks = crate::values::parse_grid_tracks(val);
            if !tracks.is_empty() {
                style.grid_template_rows = tracks;
            }
        }
        "grid-column" => style.grid_column = crate::values::parse_grid_line(val),
        "grid-row" => style.grid_row = crate::values::parse_grid_line(val),
        "grid-column-start" => set_grid_edge(&mut style.grid_column, true, crate::values::parse_grid_edge(val)),
        "grid-column-end" => set_grid_edge(&mut style.grid_column, false, crate::values::parse_grid_edge(val)),
        "grid-row-start" => set_grid_edge(&mut style.grid_row, true, crate::values::parse_grid_edge(val)),
        "grid-row-end" => set_grid_edge(&mut style.grid_row, false, crate::values::parse_grid_edge(val)),
        "grid-area" => {
            let (row, column) = crate::values::parse_grid_area(val);
            style.grid_row = Some(row);
            style.grid_column = Some(column);
        }
        "grid-template-areas" => style.grid_template_areas = crate::values::parse_grid_areas(val),
        // shortcut: the grid-template shorthand sets only its areas here, its track sizes stay with grid-template-columns and -rows.
        "grid-template" => {
            let areas = crate::values::parse_grid_areas(val);
            if !areas.is_empty() {
                style.grid_template_areas = areas;
            }
        }
        "row-gap" => {
            if let Some(px) = parse_px(val) {
                style.row_gap = Some(px);
            }
        }
        "column-gap" => {
            if let Some(px) = parse_px(val) {
                style.column_gap = Some(px);
            }
        }
        "flex-direction" => {
            style.flex_direction = match val {
                "row" => FlexDir::Row,
                "row-reverse" => FlexDir::RowReverse,
                "column-reverse" => FlexDir::ColumnReverse,
                _ => FlexDir::Column,
            };
        }
        "justify-content" => {
            style.justify_content = match val {
                "center" => Justify::Center,
                "flex-end" | "end" => Justify::End,
                "space-between" => Justify::SpaceBetween,
                "space-around" => Justify::SpaceAround,
                "space-evenly" => Justify::SpaceEvenly,
                _ => Justify::Start,
            };
        }
        "align-items" => {
            style.align_items = match val {
                "center" => Align::Center,
                "flex-start" | "start" => Align::Start,
                "flex-end" | "end" => Align::End,
                _ => Align::Stretch,
            };
        }
        "place-items" => {
            if val == "center" {
                style.align_items = Align::Center;
                style.justify_content = Justify::Center;
            }
        }
        "flex" => {
            let parts: Vec<&str> = split_ws(val).into_iter().collect();
            if parts.len() == 1 {
                if parts[0] == "none" {
                    style.flex_grow = 0.0;
                    style.flex_shrink = 0.0;
                    style.flex_basis = aura_layout::Val::Auto;
                } else if parts[0] == "auto" {
                    style.flex_grow = 1.0;
                    style.flex_shrink = 1.0;
                    style.flex_basis = aura_layout::Val::Auto;
                } else if let Ok(n) = parts[0].parse::<f32>() {
                    style.flex_grow = n;
                    if n > 0.0 {
                        style.flex_shrink = 1.0;
                        style.flex_basis = aura_layout::Val::Px(0.0);
                    }
                }
            } else if parts.len() >= 2 {
                if let Ok(g) = parts[0].parse::<f32>() {
                    style.flex_grow = g;
                }
                if let Ok(sh) = parts[1].parse::<f32>() {
                    style.flex_shrink = sh;
                }
                if parts.len() >= 3 {
                    style.flex_basis = parse_val(parts[2]);
                }
            }
        }
        "flex-grow" => {
            if let Some(n) = split_ws(val).into_iter().next().and_then(|s| s.parse::<f32>().ok()) {
                style.flex_grow = n;
            }
        }
        "flex-shrink" => {
            if let Some(n) = split_ws(val).into_iter().next().and_then(|s| s.parse::<f32>().ok()) {
                style.flex_shrink = n;
            }
        }
        "gap" => {
            if let Some(px) = parse_px(val) {
                style.gap = px;
            }
        }
        "width" => style.width = parse_val(val),
        "height" => style.height = parse_val(val),
        "min-width" => style.min_width = parse_val(val),
        "min-height" => style.min_height = parse_val(val),
        "max-width" => style.max_width = parse_val(val),
        "max-height" => style.max_height = parse_val(val),
        "padding" => style.padding = parse_edges(val),
        "padding-top" => style.padding.top = parse_val(val),
        "padding-right" => style.padding.right = parse_val(val),
        "padding-bottom" => style.padding.bottom = parse_val(val),
        "padding-left" => style.padding.left = parse_val(val),
        // Logical properties in horizontal-tb ltr: inline is left/right, block is top/bottom. Two values are start, then end.
        "padding-block" => {
            let (start, end) = logical_pair(val);
            style.padding.top = start;
            style.padding.bottom = end;
        }
        "padding-block-start" => style.padding.top = parse_val(val),
        "padding-block-end" => style.padding.bottom = parse_val(val),
        "padding-inline" => {
            let (start, end) = logical_pair(val);
            style.padding.left = start;
            style.padding.right = end;
        }
        "padding-inline-start" => style.padding.left = parse_val(val),
        "padding-inline-end" => style.padding.right = parse_val(val),
        "margin" => style.margin = parse_edges(val),
        "margin-block" => {
            let (start, end) = logical_pair(val);
            style.margin.top = start;
            style.margin.bottom = end;
        }
        "margin-block-start" => style.margin.top = parse_val(val),
        "margin-block-end" => style.margin.bottom = parse_val(val),
        "margin-top" => style.margin.top = parse_val(val),
        "margin-right" => style.margin.right = parse_val(val),
        "margin-bottom" => style.margin.bottom = parse_val(val),
        "margin-left" => style.margin.left = parse_val(val),
        "margin-inline" => {
            let (start, end) = logical_pair(val);
            style.margin.left = start;
            style.margin.right = end;
        }
        "margin-inline-start" => style.margin.left = parse_val(val),
        "margin-inline-end" => style.margin.right = parse_val(val),
        "inline-size" => style.width = parse_val(val),
        "block-size" => style.height = parse_val(val),
        "min-inline-size" => style.min_width = parse_val(val),
        "min-block-size" => style.min_height = parse_val(val),
        "max-inline-size" => style.max_width = parse_val(val),
        "max-block-size" => style.max_height = parse_val(val),
        "inset-inline" => {
            let (start, end) = logical_pair(val);
            style.inset.left = start;
            style.inset.right = end;
        }
        "inset-inline-start" => style.inset.left = parse_val(val),
        "inset-inline-end" => style.inset.right = parse_val(val),
        "inset-block" => {
            let (start, end) = logical_pair(val);
            style.inset.top = start;
            style.inset.bottom = end;
        }
        "inset-block-start" => style.inset.top = parse_val(val),
        "inset-block-end" => style.inset.bottom = parse_val(val),
        "align-self" => {
            style.align_self = match val {
                "flex-start" | "start" => Some(Align::Start),
                "center" => Some(Align::Center),
                "flex-end" | "end" => Some(Align::End),
                "stretch" => Some(Align::Stretch),
                _ => None,
            };
        }
        "flex-wrap" => style.flex_wrap = matches!(val, "wrap" | "wrap-reverse"),
        "flex-basis" => style.flex_basis = parse_val(val),
        "z-index" => {
            if let Ok(z) = val.parse::<i32>() {
                style.z_index = z;
            }
        }
        "overflow" => {
            let mut axes = split_ws(val).into_iter().map(overflow_axis);
            let x = axes.next().unwrap_or(OverflowMode::Visible);
            style.overflow = combine_axes(x, axes.next().unwrap_or(x));
        }
        "overflow-x" | "overflow-y" => style.overflow = combine_axes(overflow_axis(val), style.overflow),
        _ => return false,
    }
    true
}

/// The marker a `list-style-type` keyword names. Other keywords are not read, so they leave the value unset.
fn list_style_keyword(val: &str) -> Option<ListStyle> {
    match val {
        "none" => Some(ListStyle::None),
        "disc" => Some(ListStyle::Disc),
        "circle" => Some(ListStyle::Circle),
        "square" => Some(ListStyle::Square),
        "decimal" => Some(ListStyle::Decimal),
        _ => None,
    }
}

/// A `url(...)` image layer. In a `background` shorthand the url can sit anywhere, so `center/cover fixed url(x)` and
/// `url(x) center center / cover` both give the layer its position and size. Repeat is not read.
// shortcut: background-attachment fixed is not read, so the image scrolls with its box; it matches only while the box fills the window, upgrade by pinning it to the viewport.
fn apply_background_layer(style: &mut Style, prop: &str, val: &str) -> bool {
    let Some(start) = val.find("url(") else {
        return false;
    };
    let Some(end) = val[start..].find(')').map(|i| start + i) else {
        return false;
    };
    style.background_image = Some(unescape(val[start + 4..end].trim().trim_matches(['"', '\''])).into_owned());
    if prop != "background" {
        return true;
    }
    // Without the url, a `/` written without spaces still splits the position from the size.
    let rest = format!("{} {}", &val[..start], &val[end + 1..]);
    let (position, size) = rest.split_once('/').unwrap_or((rest.as_str(), ""));
    style.background_color = aura_layout::Color::TRANSPARENT;
    style.background_position = None;
    style.background_size = None;
    style.background_cover = false;
    let position: Vec<&str> = split_ws(position).into_iter().filter(|part| is_background_position(part)).collect();
    if !position.is_empty() {
        apply_property(style, "background-position", &position.join(" "));
    }
    if let Some(size) = split_ws(size).first() {
        apply_property(style, "background-size", size);
    }
    true
}

/// A token `background-position` reads: a keyword, a length or a percentage.
fn is_background_position(part: &str) -> bool {
    matches!(part, "left" | "right" | "top" | "bottom" | "center") || part.ends_with('%') || parse_px(part).is_some()
}

fn apply_visual_property(style: &mut Style, prop: &str, val: &str) -> bool {
    match prop {
        "background-color" | "background" | "background-image" => {
            // initial and unset are the default for these, which is no colour and no image layers.
            let reset = matches!(val, "initial" | "unset");
            if (val == "none" || reset) && prop != "background-color" {
                style.background_image = None;
                style.gradients.clear();
                if prop == "background" {
                    style.background_color = aura_layout::Color::TRANSPARENT;
                }
            } else if reset {
                style.background_color = aura_layout::Color::TRANSPARENT;
            } else if prop != "background-color" && !val.contains("gradient(") && apply_background_layer(style, prop, val) {
                // The url layer and the position and size around it are read by apply_background_layer.
            } else if val.eq_ignore_ascii_case("currentcolor") {
                style.background_color = style.color;
                // Only the shorthand resets the image layers; background-color alone leaves them painted.
                if prop == "background" {
                    style.background_image = None;
                    style.gradients.clear();
                }
            } else if let Some(c) = parse_color(val) {
                style.background_color = c;
                if prop == "background" {
                    style.background_image = None;
                    style.gradients.clear();
                }
            } else if val.contains("gradient(") {
                let mut grads = Vec::new();
                for layer in split_top_level_commas(val) {
                    let l = layer.trim();
                    if let Some(g) = parse_gradient(l) {
                        grads.push(g);
                    } else if let Some(c) = parse_color(l) {
                        style.background_color = c;
                    } else {
                        debug_log_missing("UNPARSED_BG_LAYER", l);
                    }
                }
                if !grads.is_empty() {
                    style.gradients = grads;
                }
            } else if val != "none" && val != "inherit" {
                debug_log_missing("UNPARSED_BG", val);
            }
        }
        "background-size" => {
            style.background_cover = val == "cover";
            let mut parts = split_ws(val).into_iter();
            if let Some(w) = parts.next().and_then(parse_px) {
                let h = parts.next().and_then(parse_px).unwrap_or(w);
                style.background_size = Some((w, h));
            }
        }
        "background-position" => {
            let position = |part: &str| match part {
                "left" | "top" => Some(aura_layout::Val::Percent(0.0)),
                "center" => Some(aura_layout::Val::Percent(50.0)),
                "right" | "bottom" => Some(aura_layout::Val::Percent(100.0)),
                other => Some(parse_val(other)),
            };
            let mut parts = split_ws(val).into_iter();
            if let Some(x) = parts.next().and_then(position) {
                let y = parts.next().and_then(position).unwrap_or(aura_layout::Val::Percent(50.0));
                style.background_position = Some((x, y));
            }
        }
        "background-repeat" if val == "no-repeat" => {}
        // The first blur() in the list is the radius; other filter functions are not painted, so they are not read.
        "backdrop-filter" => {
            style.backdrop_blur = split_ws(val)
                .into_iter()
                .find_map(|f| parse_px(f.strip_prefix("blur(")?.strip_suffix(')')?))
                .unwrap_or(0.0);
        }
        "color" => {
            if let Some(c) = parse_color(val) {
                style.color = c;
            } else if val != "inherit" && !val.eq_ignore_ascii_case("currentcolor") {
                debug_log_missing("UNPARSED_COLOR", val);
            }
        }
        "border-radius"
        | "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-left-radius"
        | "border-bottom-right-radius"
        | "border-start-start-radius"
        | "border-start-end-radius"
        | "border-end-start-radius"
        | "border-end-end-radius" => {
            if val.ends_with('%') {
                style.border_radius = 999.0;
            } else if let Some(px) = parse_px(val) {
                style.border_radius = px;
            }
        }
        "border-width" => {
            if let Some(px) = parse_px(val) {
                style.border_width = px;
            }
        }
        "border-color" => {
            if let Some(c) = parse_color(val) {
                style.border_color = c;
                style.border_side_colors = [None; 4];
            }
        }
        "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            if let Some(c) = parse_color(val) {
                style.border_side_colors[border_side_idx(prop)] = Some(c);
            }
        }
        "border" => {
            if split_ws(val).into_iter().any(|part| matches!(part, "none" | "hidden")) {
                style.border_width = 0.0;
                style.border_widths = [0.0; 4];
            } else {
                for part in split_ws(val).into_iter() {
                    if let Some(px) = parse_px(part) {
                        style.border_width = px;
                    } else if part.eq_ignore_ascii_case("currentcolor") {
                        style.border_color = style.color;
                        style.border_side_colors = [None; 4];
                    } else if let Some(c) = parse_color(part) {
                        style.border_color = c;
                        style.border_side_colors = [None; 4];
                    }
                }
            }
        }
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let idx = border_side_idx(prop);
            if val == "none" {
                style.border_widths[idx] = 0.0;
            } else {
                for part in split_ws(val).into_iter() {
                    if let Some(px) = parse_px(part) {
                        style.border_widths[idx] = px;
                    } else if let Some(c) = parse_color(part) {
                        style.border_side_colors[idx] = Some(c);
                    }
                }
            }
        }
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            let idx = border_side_idx(prop);
            if let Some(px) = parse_px(val) {
                style.border_widths[idx] = px;
            }
        }
        // Logical borders in horizontal-tb ltr map onto the physical sides.
        "border-inline-start" => apply_property(style, "border-left", val),
        "border-inline-end" => apply_property(style, "border-right", val),
        "border-block-start" => apply_property(style, "border-top", val),
        "border-block-end" => apply_property(style, "border-bottom", val),
        "border-inline-start-width" => apply_property(style, "border-left-width", val),
        "border-inline-end-width" => apply_property(style, "border-right-width", val),
        "border-block-start-width" => apply_property(style, "border-top-width", val),
        "border-block-end-width" => apply_property(style, "border-bottom-width", val),
        "border-inline-start-color" => apply_property(style, "border-left-color", val),
        "border-inline-end-color" => apply_property(style, "border-right-color", val),
        "border-block-start-color" => apply_property(style, "border-top-color", val),
        "border-block-end-color" => apply_property(style, "border-bottom-color", val),
        "border-inline" | "border-inline-color" => {
            apply_property(style, "border-left", val);
            apply_property(style, "border-right", val);
        }
        "border-block" | "border-block-color" => {
            apply_property(style, "border-top", val);
            apply_property(style, "border-bottom", val);
        }
        "border-inline-width" => {
            let (start, end) = logical_pair_str(val);
            apply_property(style, "border-left-width", start);
            apply_property(style, "border-right-width", end);
        }
        "border-block-width" => {
            let (start, end) = logical_pair_str(val);
            apply_property(style, "border-top-width", start);
            apply_property(style, "border-bottom-width", end);
        }
        "border-style" => {
            if val == "none" {
                style.border_width = 0.0;
                style.border_widths = [0.0; 4];
            }
        }
        "font" => apply_font_shorthand(style, val),
        "font-size" => {
            if let Some(px) = parse_px(val) {
                style.font_size = px;
            }
        }
        "font-weight" => {
            style.font_weight = match val {
                "bold" => 700,
                "semibold" => 600,
                "medium" => 500,
                "normal" => 400,
                _ => val.parse::<u16>().unwrap_or(400),
            };
        }
        "line-height" => {
            if val == "normal" {
                style.line_height = LINE_HEIGHT_NORMAL;
            } else if let Some(px) = parse_px(val) {
                if val.ends_with("px") || val.ends_with("rem") || val.ends_with("em") {
                    if style.font_size > 0.0 {
                        style.line_height = (px / style.font_size).clamp(0.85, 3.0);
                    }
                } else {
                    style.line_height = px.clamp(0.85, 3.0);
                }
            }
        }
        "letter-spacing" => {
            // An em is the element's own font size, which a font shorthand earlier in the rule has set, not the root's 16px.
            let em = val.trim().strip_suffix("em").and_then(|n| n.trim().parse::<f32>().ok());
            if let Some(n) = em {
                style.letter_spacing = n * style.font_size;
            } else if let Some(px) = parse_px(val) {
                style.letter_spacing = px;
            }
        }
        "text-align" => {
            style.text_align = match val {
                "center" => Align::Center,
                "right" | "end" => Align::End,
                _ => Align::Start,
            };
        }
        "white-space" => style.white_space_nowrap = val == "nowrap",
        "text-overflow" => style.text_overflow_ellipsis = val == "ellipsis",
        "text-transform" => style.text_uppercase = val == "uppercase",
        "font-style" => style.font_italic = val == "italic",
        "list-style-type" => style.list_style = list_style_keyword(val).or(style.list_style),
        // shortcut: list-style images are not read, so a marker is always a bullet or a number.
        "list-style" => {
            for part in split_ws(val) {
                style.list_style = list_style_keyword(part).or(style.list_style);
            }
            // The shorthand resets the position it does not name, so the marker is outside unless it says inside.
            style.list_inside = split_ws(val).contains(&"inside");
        }
        "list-style-position" => style.list_inside = val == "inside",
        "text-decoration" => {
            style.text_underline = val.contains("underline");
            style.text_line_through = val.contains("line-through");
        }
        "content" => {
            if let Some(quote) = val.chars().next().filter(|q| *q == '\'' || *q == '"') {
                if let Some(inner) = val.strip_prefix(quote).and_then(|s| s.strip_suffix(quote)) {
                    style.generated_content = Some(Some(unescape(inner).into_owned()));
                }
            } else if matches!(val, "none" | "normal") {
                style.generated_content = Some(None);
            }
        }
        "box-shadow" => apply_box_shadow(style, val),
        "opacity" => {
            if let Ok(n) = val.parse::<f32>() {
                style.opacity = n.clamp(0.0, 1.0);
            }
        }
        "visibility" => {
            style.visibility_hidden = val == "hidden" || val == "collapse";
            style.visibility_visible = val == "visible" || val == "initial";
        }
        "transform" => {
            if let Some(start) = val.find("rotate(") {
                if let Some(end) = val[start + 7..].find("deg)") {
                    if let Ok(deg) = val[start + 7..start + 7 + end].trim().parse::<f32>() {
                        style.rotate_deg = deg;
                    }
                }
            }
            if let Some(start) = val.find("translateX(") {
                if let Some(end) = val[start + 11..].find(')') {
                    if let Some(px) = parse_px(val[start + 11..start + 11 + end].trim()) {
                        style.translate_x = px;
                    }
                }
            }
            if let Some(start) = val.find("translateY(") {
                if let Some(end) = val[start + 11..].find(')') {
                    if let Some(px) = parse_px(val[start + 11..start + 11 + end].trim()) {
                        style.translate_y = px;
                    }
                }
            }
            if let Some(start) = val.find("translate(") {
                if let Some(end) = val[start + 10..].find(')') {
                    let inner = &val[start + 10..start + 10 + end];
                    let mut parts = inner.split(',');
                    if let Some(x) = parts.next().and_then(|s| parse_px(s.trim())) {
                        style.translate_x = x;
                    }
                    if let Some(y) = parts.next().and_then(|s| parse_px(s.trim())) {
                        style.translate_y = y;
                    }
                }
            }
            if let Some(start) = val.find("scaleX(") {
                if let Some(end) = val[start + 7..].find(')') {
                    if let Ok(s) = val[start + 7..start + 7 + end].trim().parse::<f32>() {
                        style.scale_x = s;
                    }
                }
            }
            if let Some(start) = val.find("scaleY(") {
                if let Some(end) = val[start + 7..].find(')') {
                    if let Ok(s) = val[start + 7..start + 7 + end].trim().parse::<f32>() {
                        style.scale_y = s;
                    }
                }
            }
            if let Some(start) = val.find("scale(") {
                if let Some(end) = val[start + 6..].find(')') {
                    let inner = &val[start + 6..start + 6 + end];
                    let mut parts = inner.split(',');
                    if let Some(sx) = parts.next().and_then(|s| s.trim().parse::<f32>().ok()) {
                        style.scale_x = sx;
                        style.scale_y = parts
                            .next()
                            .and_then(|s| s.trim().parse::<f32>().ok())
                            .unwrap_or(sx);
                    }
                }
            }
        }
        "transition" | "transition-duration" => {
            for part in split_ws(val).into_iter() {
                if let Some(ms) = part.strip_suffix("ms").and_then(|s| s.parse::<f32>().ok()) {
                    style.transition_ms = ms;
                    break;
                } else if let Some(sec) = part.strip_suffix('s').and_then(|s| s.parse::<f32>().ok()) {
                    style.transition_ms = sec * 1000.0;
                    break;
                }
            }
        }
        _ => return false,
    }
    true
}

/// The `font` shorthand: [style] [variant] [weight] [stretch] size[/line-height] family. Style has no family field, so the
/// family is dropped. A value with no size is invalid and changes nothing, as in CSS.
/// The size token of a `font` shorthand: the value the shorthand sets the font size from. None when it names none.
pub(crate) fn font_shorthand_size(val: &str) -> Option<String> {
    // A slash counts as a token of its own whether or not spaces surround it.
    let spaced = val.replace('/', " / ");
    split_ws(&spaced).into_iter().find(|t| font_size_px(t).is_some()).map(str::to_string)
}

/// The family list of a `font` shorthand: the text after its size and line height, which the shorthand ends with.
pub(crate) fn font_shorthand_families(val: &str) -> Option<String> {
    let spaced = val.replace("!important", "").replace('/', " / ");
    let tokens = split_ws(&spaced);
    let size_at = tokens.iter().position(|t| font_size_px(t).is_some())?;
    let start = if tokens.get(size_at + 1) == Some(&"/") { size_at + 3 } else { size_at + 1 };
    let families = tokens.get(start..)?.join(" ");
    (!families.is_empty()).then_some(families)
}

fn apply_font_shorthand(style: &mut Style, val: &str) {
    // System font keywords name a font this engine does not model, so they leave the style as it is.
    if matches!(val.trim(), "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar" | "inherit") {
        return;
    }
    // A slash counts as a token of its own whether or not spaces surround it.
    let spaced = val.replace('/', " / ");
    let tokens: Vec<&str> = split_ws(&spaced).into_iter().collect();
    let Some((size_at, size)) = tokens.iter().enumerate().find_map(|(i, t)| font_size_px(t).map(|px| (i, px))) else {
        return;
    };
    let line_height = if tokens.get(size_at + 1) == Some(&"/") { tokens.get(size_at + 2).copied() } else { None };

    // The parts the shorthand resets go back to their initial values before the ones it names are read.
    style.font_italic = false;
    style.font_weight = 400;
    style.line_height = Style::default().line_height;
    for token in &tokens[..size_at] {
        match *token {
            "italic" | "oblique" => style.font_italic = true,
            // shortcut: the relative weights bolder and lighter are ignored, upgrade when the parent weight reaches the cascade.
            t if t.parse::<u16>().is_ok() || t == "bold" => apply_property(style, "font-weight", t),
            _ => {}
        }
    }
    style.font_size = size;
    if let Some(lh) = line_height {
        apply_property(style, "line-height", lh);
    }
}

fn overflow_axis(val: &str) -> OverflowMode {
    match val {
        "hidden" => OverflowMode::Hidden,
        "scroll" | "auto" => OverflowMode::Scroll,
        _ => OverflowMode::Visible,
    }
}

/// Style keeps one overflow for both axes. A visible axis beside a clipped one computes to auto in CSS, so it scrolls,
/// and scroll on either axis means scroll.
// shortcut: one value serves both axes, so a visible on one axis cannot clear a hidden on the same axis, upgrade when Style keeps each axis.
fn combine_axes(x: OverflowMode, y: OverflowMode) -> OverflowMode {
    match (x, y) {
        (OverflowMode::Visible, OverflowMode::Visible) => OverflowMode::Visible,
        (OverflowMode::Hidden, OverflowMode::Hidden) => OverflowMode::Hidden,
        _ => OverflowMode::Scroll,
    }
}

/// A font size in px for the sizes the shorthand may name. A bare number is a weight, not a size, so a size needs a unit.
fn font_size_px(token: &str) -> Option<f32> {
    match token {
        "xx-small" => Some(9.0),
        "x-small" => Some(10.0),
        "small" => Some(13.0),
        "medium" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "xxx-large" => Some(48.0),
        _ if token.ends_with("px") || token.ends_with("rem") || token.ends_with("em") => parse_px(token),
        _ => None,
    }
}

/// A logical pair: one value sets both sides, two values are the start side then the end side.
fn logical_pair_str(val: &str) -> (&str, &str) {
    let mut parts = split_ws(val).into_iter();
    let start = parts.next().unwrap_or(val);
    (start, parts.next().unwrap_or(start))
}

fn logical_pair(val: &str) -> (aura_layout::Val, aura_layout::Val) {
    let (start, end) = logical_pair_str(val);
    (parse_val(start), parse_val(end))
}

fn border_side_idx(prop: &str) -> usize {
    if prop.starts_with("border-top") {
        0
    } else if prop.starts_with("border-right") {
        1
    } else if prop.starts_with("border-bottom") {
        2
    } else {
        3
    }
}

fn apply_box_shadow(style: &mut Style, val: &str) {
    style.box_shadow = None;
    style.additional_shadows.clear();
    style.inset_ring = 0.0;
    if val == "none" {
        return;
    }
    for shadow in split_top_level_commas(val) {
        let is_inset = split_ws(shadow).into_iter().any(|part| part == "inset");
        let cleaned = if is_inset {
            split_ws(shadow)
                .into_iter()
                .filter(|&p| p != "inset")
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            shadow.trim().to_owned()
        };
        let shadow = cleaned.as_str();
        let (lengths, color) = if let Some(index) = shadow.find("rgb") {
            let tail = &shadow[index..];
            let Some(end) = tail.find(')') else { continue };
            let Some(color) = parse_color(&tail[..=end]) else { continue };
            (format!("{} {}", &shadow[..index], &tail[end+1..]), color)
        } else if let Some((lengths, token)) = shadow.rsplit_once(char::is_whitespace) {
            if token.eq_ignore_ascii_case("currentcolor") {
                (lengths.to_owned(), style.color)
            } else if let Some(color) = parse_color(token) {
                (lengths.to_owned(), color)
            } else {
                (shadow.to_owned(), style.color)
            }
        } else {
            (shadow.to_owned(), style.color)
        };
        let Some(nums) = split_ws(&lengths).into_iter().map(parse_px).collect::<Option<Vec<_>>>()
        else { continue };
        if is_inset {
            if nums.len() == 4
                && nums[0].abs() < 0.01
                && nums[1].abs() < 0.01
                && nums[2].abs() < 0.01
                && nums[3] > 0.0
                && style.border_width == 0.0
            {
                style.inset_ring = nums[3];
                style.border_color = color;
            }
            continue;
        }
        if (2..=4).contains(&nums.len()) {
            let layer = aura_layout::BoxShadow {
                offset_x: nums[0],
                offset_y: nums[1],
                blur_radius: nums.get(2).copied().unwrap_or_default(),
                spread_radius: nums.get(3).copied().unwrap_or_default(),
                color,
            };
            if style.box_shadow.is_none() {
                style.box_shadow = Some(layer);
            } else {
                style.additional_shadows.push(layer);
            }
        }
    }
}
