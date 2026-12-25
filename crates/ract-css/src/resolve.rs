//! Declaration parsing, CSS variable resolution, and rule merging.

use std::collections::HashMap;

use aura_layout::{Color, FlexDir, PseudoBox, Style};

use crate::properties::apply_property;
use crate::values::{parse_color, parse_grid_cols_fr, parse_px, split_top_level, to_kebab_case};
use crate::{
    debug_log_missing, CssRule, BIT_BG, BIT_BORDER_COLOR, BIT_BORDER_RADIUS, BIT_BORDER_WIDTH,
    BIT_COLOR,
    BIT_FLEX_DIR, BIT_FONT_SIZE, BIT_FONT_STYLE, BIT_FONT_WEIGHT, BIT_MARGIN, BIT_MARGIN_BOTTOM, BIT_MARGIN_LEFT,
    BIT_MARGIN_RIGHT, BIT_MARGIN_TOP, BIT_MAX_WIDTH, BIT_PADDING, BIT_PADDING_BOTTOM,
    BIT_PADDING_LEFT, BIT_PADDING_RIGHT, BIT_PADDING_TOP, BIT_TEXT_DECORATION, BIT_TEXT_TRANSFORM,
    BIT_CLEAR_BACKGROUND_IMAGE, BIT_CLEAR_SHADOW, BIT_COLOR_INHERIT, BIT_LINE_HEIGHT, BIT_LIST_POSITION, BIT_POSITION,
};

pub fn apply_declarations(style: &mut Style, decls: &str) {
    let empty = HashMap::new();
    let _ = apply_declarations_with_vars(style, decls, &empty);
}

pub(crate) fn extract_vars_and_var_decls(decls: &str) -> (Vec<(String, String)>, Option<String>) {
    let mut local_vars = Vec::new();
    let mut all_decls = String::new();
    let mut has_var_ref = false;
    for decl in split_top_level(decls, ';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_prop, raw_val)) = trimmed.split_once(':') else {
            continue;
        };
        let prop = raw_prop.trim();
        let val = raw_val.trim();
        if prop.starts_with("--") {
            local_vars.push((prop.to_string(), val.to_string()));
        } else {
            if val.contains("var(") {
                has_var_ref = true;
            }
            if !all_decls.is_empty() {
                all_decls.push(';');
            }
            all_decls.push_str(trimmed);
        }
    }
    let var_decls = if has_var_ref && !all_decls.is_empty() {
        Some(all_decls)
    } else {
        None
    };
    (local_vars, var_decls)
}

pub fn apply_declarations_with_vars(
    style: &mut Style,
    decls: &str,
    vars: &HashMap<String, String>,
) -> u32 {
    let mut explicit_flex_dir = false;
    let mut is_flex_display = false;
    let mut mask = 0u32;
    let mut local_vars: Option<HashMap<String, String>> = None;
    let declarations = split_top_level(decls, ';');
    for decl in &declarations {
        if let Some((k, v)) = decl.trim().split_once(':') {
            let kt = k.trim();
            if kt.starts_with("--") {
                let map = local_vars.get_or_insert_with(|| vars.clone());
                map.insert(kt.to_string(), resolve_css_vars(v.trim(), map));
            }
        }
    }
    let active_vars = local_vars.as_ref().unwrap_or(vars);
    for decl in declarations {
        let decl = decl.trim();
        if decl.is_empty() {
            continue;
        }
        let Some((raw_prop, raw_val)) = decl.split_once(':') else {
            continue;
        };
        let prop_trimmed = raw_prop.trim();
        if prop_trimmed.starts_with("--") {
            continue;
        }
        let prop = to_kebab_case(prop_trimmed);
        match prop.as_str() {
            "padding" => mask |= BIT_PADDING,
            "padding-top" => mask |= BIT_PADDING_TOP,
            "padding-right" => mask |= BIT_PADDING_RIGHT,
            "padding-bottom" => mask |= BIT_PADDING_BOTTOM,
            "padding-left" => mask |= BIT_PADDING_LEFT,
            "margin" => mask |= BIT_MARGIN,
            "margin-block" => mask |= BIT_MARGIN_TOP | BIT_MARGIN_BOTTOM,
            "margin-inline" => mask |= BIT_MARGIN_LEFT | BIT_MARGIN_RIGHT,
            "margin-top" | "margin-block-start" => mask |= BIT_MARGIN_TOP,
            "margin-right" | "margin-inline-end" => mask |= BIT_MARGIN_RIGHT,
            "margin-bottom" | "margin-block-end" => mask |= BIT_MARGIN_BOTTOM,
            "margin-left" | "margin-inline-start" => mask |= BIT_MARGIN_LEFT,
            "border-radius" => mask |= BIT_BORDER_RADIUS,
            "border-width" | "border" => mask |= BIT_BORDER_WIDTH,
            "border-color" => mask |= BIT_BORDER_COLOR,
            "flex-direction" => {
                explicit_flex_dir = true;
                mask |= BIT_FLEX_DIR;
            }
            "background-color" | "background" => mask |= BIT_BG,
            "color" => {}
            "max-width" => mask |= BIT_MAX_WIDTH,
            "font-weight" => mask |= BIT_FONT_WEIGHT,
            "font-style" => mask |= BIT_FONT_STYLE,
            "text-decoration" => mask |= BIT_TEXT_DECORATION,
            "text-transform" => mask |= BIT_TEXT_TRANSFORM,
            "position" => mask |= BIT_POSITION,
            "list-style" | "list-style-position" => mask |= BIT_LIST_POSITION,
            "line-height" => mask |= BIT_LINE_HEIGHT,
            _ => {}
        }
        let raw_clean = raw_val.trim();
        let raw_clean = raw_clean.strip_suffix("!important").unwrap_or(raw_clean).trim();
        let resolved = resolve_css_vars(raw_clean, active_vars);
        if prop == "box-shadow" && resolved.trim() == "none" {
            mask |= BIT_CLEAR_SHADOW;
        }
        // The shorthand resets the image layer whatever colour or image it sets; background-image only resets it to none.
        let resets_image = match prop.as_str() {
            "background" => resolved.trim() != "inherit",
            "background-image" => matches!(resolved.trim(), "none" | "initial" | "unset"),
            _ => false,
        };
        if resets_image {
            mask |= BIT_CLEAR_BACKGROUND_IMAGE;
        }
        if prop == "color" {
            if resolved.trim() == "inherit" {
                mask |= BIT_COLOR_INHERIT;
            } else if parse_color(resolved.trim()).is_some() {
                mask |= BIT_COLOR;
            }
        }
        // Only a size the apply step can read owns the font size; one it cannot read (100%, larger) keeps the
        // inherited size instead of resetting it to the default.
        if prop == "font-size" && (resolved.trim() == "inherit" || parse_px(resolved.trim()).is_some()) {
            mask |= BIT_FONT_SIZE;
        }
        // A font shorthand with a size resets the size, weight and style, so it owns them as a font-size declaration does.
        if prop == "font" && crate::properties::font_shorthand_size(&resolved).is_some() {
            mask |= BIT_FONT_SIZE | BIT_FONT_WEIGHT | BIT_FONT_STYLE | BIT_LINE_HEIGHT;
        }
        if prop == "display" && matches!(resolved.trim(), "flex" | "inline-flex" | "grid") {
            is_flex_display = true;
        }
        if prop == "grid-template-columns" && resolved.contains(' ') {
            style.flex_direction = FlexDir::Row;
            explicit_flex_dir = true;
            mask |= BIT_FLEX_DIR;
            style.grid_cols_fr = parse_grid_cols_fr(&resolved);
        }
        apply_property(style, &prop, resolved.trim());
    }
    // A flex display alone implies a row without owning the direction, so another rule's flex-direction still wins.
    if is_flex_display && !explicit_flex_dir {
        style.flex_direction = FlexDir::Row;
    }
    mask
}

pub(crate) fn resolve_css_vars(val: &str, vars: &HashMap<String, String>) -> String {
    if !val.contains("var(") {
        return val.to_string();
    }
    let mut out = String::from(val);
    for _ in 0..4 {
        let Some(start) = out.find("var(") else { break };
        let mut depth = 1;
        let mut quote = None;
        let mut escaped = false;
        let rel_end = out[start + 4..].char_indices().find_map(|(index, ch)| {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if let Some(delimiter) = quote {
                if ch == delimiter {
                    quote = None;
                }
            } else {
                match ch {
                    '\'' | '"' => quote = Some(ch),
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
            }
            (depth == 0).then_some(index)
        });
        let Some(rel_end) = rel_end else { break };
        let inner = &out[start + 4..start + 4 + rel_end];
        let (var_name, fallback) = match inner.split_once(',') {
            Some((n, f)) => (n.trim(), Some(f.trim())),
            None => (inner.trim(), None),
        };
        let replacement = match vars.get(var_name) {
            Some(v) => v.as_str(),
            None => match fallback {
                Some(f) => f,
                None => {
                    debug_log_missing("UNRESOLVED_VAR", var_name);
                    ""
                }
            },
        };
        out = format!("{}{}{}", &out[..start], replacement, &out[start + 4 + rel_end + 1..]);
    }
    out
}

/// A rule sets only the edges it names, so a longhand in one rule keeps the other edge from an earlier rule.
fn merge_grid_line(target: &mut Option<aura_layout::GridLine>, src: &Option<aura_layout::GridLine>) {
    let Some(src) = src else { return };
    let line = target.get_or_insert_with(Default::default);
    if src.start.is_some() {
        line.start.clone_from(&src.start);
    }
    if src.end.is_some() {
        line.end.clone_from(&src.end);
    }
}

pub(crate) fn merge_rule(target: &mut Style, rule: &CssRule) {
    let src = &rule.style;
    let m = rule.mask;
    let def = Style::default();
    if src.generated_content.is_some() { target.generated_content.clone_from(&src.generated_content); }
    if src.float.is_some() { target.float = src.float; }
    if src.content_box.is_some() { target.content_box = src.content_box; }
    if src.display != def.display { target.display = src.display; }
    if (m & BIT_FLEX_DIR) != 0 || src.flex_direction != def.flex_direction { target.flex_direction = src.flex_direction; }
    if src.justify_content != def.justify_content { target.justify_content = src.justify_content; }
    if src.align_items != def.align_items { target.align_items = src.align_items; }
    if src.flex_grow != def.flex_grow { target.flex_grow = src.flex_grow; }
    if (src.flex_shrink - def.flex_shrink).abs() > 0.001 { target.flex_shrink = src.flex_shrink; }
    if src.gap != def.gap { target.gap = src.gap; }
    if src.width != def.width { target.width = src.width; }
    if src.height != def.height { target.height = src.height; }
    if src.min_width != def.min_width { target.min_width = src.min_width; }
    if src.min_height != def.min_height { target.min_height = src.min_height; }
    if (m & BIT_MAX_WIDTH) != 0 || src.max_width != def.max_width { target.max_width = src.max_width; }
    if (m & BIT_PADDING_TOP) != 0 || src.padding.top != def.padding.top { target.padding.top = src.padding.top; }
    if (m & BIT_PADDING_RIGHT) != 0 || src.padding.right != def.padding.right { target.padding.right = src.padding.right; }
    if (m & BIT_PADDING_BOTTOM) != 0 || src.padding.bottom != def.padding.bottom { target.padding.bottom = src.padding.bottom; }
    if (m & BIT_PADDING_LEFT) != 0 || src.padding.left != def.padding.left { target.padding.left = src.padding.left; }
    if (m & BIT_MARGIN_TOP) != 0 || src.margin.top != def.margin.top { target.margin.top = src.margin.top; }
    if (m & BIT_MARGIN_RIGHT) != 0 || src.margin.right != def.margin.right { target.margin.right = src.margin.right; }
    if (m & BIT_MARGIN_BOTTOM) != 0 || src.margin.bottom != def.margin.bottom { target.margin.bottom = src.margin.bottom; }
    if (m & BIT_MARGIN_LEFT) != 0 || src.margin.left != def.margin.left { target.margin.left = src.margin.left; }
    if src.overflow != def.overflow { target.overflow = src.overflow; }
    if src.inline {
        target.inline = true;
    } else if src.display != def.display {
        target.inline = false;
    }
    if src.position_absolute { target.position_absolute = true; }
    if (m & BIT_POSITION) != 0 { target.position_fixed = src.position_fixed; }
    if src.inset != def.inset { target.inset = src.inset; }
    if (m & BIT_BG) != 0 || src.background_color != def.background_color { target.background_color = src.background_color; }
    if !src.gradients.is_empty() { target.gradients = src.gradients.clone(); }
    if (m & BIT_CLEAR_BACKGROUND_IMAGE) != 0 || src.background_image.is_some() {
        target.background_image.clone_from(&src.background_image);
    }
    if src.background_position.is_some() { target.background_position = src.background_position; }
    if src.background_size.is_some() { target.background_size = src.background_size; }
    if src.background_cover != def.background_cover { target.background_cover = src.background_cover; }
    if src.after_box.is_some() { target.after_box = src.after_box; }
    if (m & BIT_BORDER_RADIUS) != 0 || src.border_radius != def.border_radius { target.border_radius = src.border_radius; }
    if (m & BIT_BORDER_WIDTH) != 0 || src.border_width != def.border_width { target.border_width = src.border_width; }
    if src.inset_ring != def.inset_ring { target.inset_ring = src.inset_ring; }
    if (m & BIT_BORDER_COLOR) != 0 || src.border_color != def.border_color {
        target.border_color = src.border_color;
        target.border_side_colors = src.border_side_colors;
    }
    for i in 0..4 {
        if src.border_side_colors[i].is_some() {
            target.border_side_colors[i] = src.border_side_colors[i];
        }
    }
    if (m & BIT_COLOR) != 0 || src.color != def.color { target.color = src.color; }
    if (m & BIT_FONT_SIZE) != 0 || src.font_size != def.font_size { target.font_size = src.font_size; }
    if (m & BIT_FONT_WEIGHT) != 0 || src.font_weight != def.font_weight { target.font_weight = src.font_weight; }
    if src.align_self.is_some() { target.align_self = src.align_self; }
    if src.flex_wrap { target.flex_wrap = true; }
    if src.flex_basis != def.flex_basis { target.flex_basis = src.flex_basis; }
    if src.z_index != def.z_index { target.z_index = src.z_index; }
    for i in 0..4 {
        if src.border_widths[i] != 0.0 {
            target.border_widths[i] = src.border_widths[i];
        }
    }
    if (m & BIT_LINE_HEIGHT) != 0 || (src.line_height - def.line_height).abs() > 0.01 {
        target.line_height = src.line_height;
    }
    if src.letter_spacing != 0.0 { target.letter_spacing = src.letter_spacing; }
    if src.text_align != def.text_align { target.text_align = src.text_align; }
    if src.list_style.is_some() { target.list_style = src.list_style; }
    if (m & BIT_LIST_POSITION) != 0 { target.list_inside = src.list_inside; }
    if src.white_space_nowrap { target.white_space_nowrap = true; }
    if src.text_overflow_ellipsis { target.text_overflow_ellipsis = true; }
    // A declaration that names the property decides it, even to clear it. Otherwise only a set flag is carried.
    if (m & BIT_TEXT_TRANSFORM) != 0 { target.text_uppercase = src.text_uppercase; } else if src.text_uppercase { target.text_uppercase = true; }
    if (m & BIT_FONT_STYLE) != 0 { target.font_italic = src.font_italic; } else if src.font_italic { target.font_italic = true; }
    if (m & BIT_TEXT_DECORATION) != 0 {
        target.text_underline = src.text_underline;
        target.text_line_through = src.text_line_through;
    } else {
        if src.text_underline { target.text_underline = true; }
        if src.text_line_through { target.text_line_through = true; }
    }
    if !src.grid_cols_fr.is_empty() { target.grid_cols_fr = src.grid_cols_fr.clone(); }
    if !src.grid_template_columns.is_empty() { target.grid_template_columns = src.grid_template_columns.clone(); }
    if !src.grid_template_rows.is_empty() { target.grid_template_rows = src.grid_template_rows.clone(); }
    merge_grid_line(&mut target.grid_column, &src.grid_column);
    merge_grid_line(&mut target.grid_row, &src.grid_row);
    if !src.grid_template_areas.is_empty() { target.grid_template_areas.clone_from(&src.grid_template_areas); }
    if src.row_gap.is_some() { target.row_gap = src.row_gap; }
    if src.column_gap.is_some() { target.column_gap = src.column_gap; }
    if src.vertical_align.is_some() { target.vertical_align = src.vertical_align; }
    if src.border_spacing.is_some() { target.border_spacing = src.border_spacing; }
    if src.border_collapse { target.border_collapse = true; }
    if src.table_fixed { target.table_fixed = true; }
    if src.caption_bottom { target.caption_bottom = true; }
    if (m & BIT_CLEAR_SHADOW) != 0 || src.box_shadow.is_some() {
        target.box_shadow = src.box_shadow;
        target.additional_shadows.clone_from(&src.additional_shadows);
    }
    if src.opacity != def.opacity { target.opacity = src.opacity; }
    if src.visibility_hidden || src.visibility_visible {
        target.visibility_hidden = src.visibility_hidden;
        target.visibility_visible = src.visibility_visible;
    }
    if src.backdrop_blur != def.backdrop_blur { target.backdrop_blur = src.backdrop_blur; }
    if src.rotate_deg.abs() > 0.01 { target.rotate_deg = src.rotate_deg; }
    if src.translate_x.abs() > 0.01 { target.translate_x = src.translate_x; }
    if src.translate_y.abs() > 0.01 { target.translate_y = src.translate_y; }
    if (src.scale_x - def.scale_x).abs() > 0.001 { target.scale_x = src.scale_x; }
    if (src.scale_y - def.scale_y).abs() > 0.001 { target.scale_y = src.scale_y; }
    if src.transition_ms > 0.0 { target.transition_ms = src.transition_ms; }
}

pub(crate) fn parse_pseudo_box(body: &str, vars: &HashMap<String, String>) -> Option<PseudoBox> {
    let mut width = 0.0f32;
    let mut height = 0.0f32;
    let mut top = None;
    let mut right = None;
    let mut bottom = None;
    let mut left = None;
    let mut translate_x = 0.0f32;
    let mut border_radius = 0.0f32;
    let mut radius_pct = false;
    let mut background_color = Color::TRANSPARENT;
    let mut blur = 0.0f32;

    for decl in body.split(';') {
        let Some((raw_prop, raw_val)) = decl.trim().split_once(':') else {
            continue;
        };
        let prop = raw_prop.trim();
        let val = resolve_css_vars(raw_val.trim(), vars);
        let v = val.trim();
        match prop {
            "width" => width = parse_px(v).unwrap_or(0.0),
            "height" => height = parse_px(v).unwrap_or(0.0),
            "top" => top = parse_px(v),
            "right" => right = parse_px(v),
            "bottom" => bottom = parse_px(v),
            "left" => left = parse_px(v),
            "transform" => {
                if let Some(start) = v.find("translateX(") {
                    if let Some(end) = v[start + 11..].find(')') {
                        if let Some(px) = parse_px(&v[start + 11..start + 11 + end]) {
                            translate_x = px;
                        }
                    }
                }
            }
            "border-radius" => {
                if v == "50%" || v == "999px" || v == "9999px" {
                    radius_pct = true;
                } else if let Some(px) = parse_px(v) {
                    border_radius = px;
                }
            }
            "background" | "background-color" => {
                if let Some(c) = parse_color(v) {
                    background_color = c;
                }
            }
            "filter" => {
                if let Some(inner) = v.strip_prefix("blur(").and_then(|s| s.strip_suffix(')')) {
                    blur = parse_px(inner).unwrap_or(0.0);
                }
            }
            _ => {}
        }
    }
    if (width <= 0.0 || height <= 0.0 || background_color.a <= 0.001) && translate_x.abs() < 0.01 {
        return None;
    }
    if radius_pct {
        border_radius = width.min(height) * 0.5;
    }
    Some(PseudoBox {
        width,
        height,
        top,
        right,
        bottom,
        left,
        translate_x,
        border_radius,
        background_color,
        blur,
    })
}
