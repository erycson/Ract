//! CSS selector utilities, comment stripping, media-query matching, and unescaping.

use std::collections::HashSet;

pub(crate) fn split_adjacent_selector(selector: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in selector.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' {
            escaped = true;
            continue;
        }
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
            continue;
        }
        match character {
            '\'' | '"' => quote = Some(character),
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            '+' | '~' if depth == 0 => return Some((&selector[..index], &selector[index + 1..])),
            _ => {}
        }
    }
    None
}

pub(crate) fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 2..].find("*/") {
            rest = &rest[start + 2 + end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn find_matching_brace(s: &str, open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, ch) in s[open_idx..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open_idx + i);
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn extract_attr_keys(sel: &str, out: &mut HashSet<String>) {
    let mut rest = sel;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else { break };
        let inside = &after[..close];
        let attr_name = inside
            .split(|c: char| {
                c == '='
                    || c == '~'
                    || c == '|'
                    || c == '^'
                    || c == '$'
                    || c == '*'
                    || c.is_whitespace()
            })
            .next()
            .unwrap_or("")
            .trim();
        if !attr_name.is_empty() {
            out.insert(attr_name.to_string());
        }
        rest = &after[close + 1..];
    }
}

fn parse_media_px(raw: &str) -> Option<f32> {
    let v = raw.trim();
    if let Some(px) = v.strip_suffix("px") {
        px.trim().parse::<f32>().ok()
    } else if let Some(rem) = v.strip_suffix("rem").or_else(|| v.strip_suffix("em")) {
        rem.trim().parse::<f32>().ok().map(|n| n * 16.0)
    } else {
        None
    }
}

pub fn matches_media_query(query: &str, vp_w: f32) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    q.split(',').any(|branch| {
        let mut ok = true;
        for part in branch.split("and") {
            let p = part.trim().trim_start_matches("only ").trim();
            if p.is_empty() || p == "all" || p == "screen" {
                continue;
            }
            if p == "print" {
                ok = false;
                break;
            }
            if p.starts_with('(') && p.ends_with(')') {
                let inner = p[1..p.len() - 1].trim();
                if let Some((k, v)) = inner.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim().to_ascii_lowercase();
                    match key.as_str() {
                        "prefers-color-scheme" => {
                            if val == "dark" {
                                ok = false;
                                break;
                            }
                        }
                        "min-width" => {
                            if let Some(px) = parse_media_px(&val) {
                                if vp_w < px {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        "max-width" => {
                            if let Some(px) = parse_media_px(&val) {
                                if vp_w > px {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        "forced-colors" if val == "active" => {
                            ok = false;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        ok
    })
}

pub(crate) fn unwrap_css_blocks(css: &str, vp_w: f32) -> String {
    let mut out = String::with_capacity(css.len());
    let mut pos = 0usize;
    while pos < css.len() {
        let next_layer = css[pos..].find("@layer").map(|i| (pos + i, false));
        let next_media = css[pos..].find("@media").map(|i| (pos + i, true));
        let next = match (next_layer, next_media) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let Some((start, is_media)) = next else {
            break;
        };
        let Some(rel_brace) = css[start..].find('{') else {
            break;
        };
        let header = css[start..start + rel_brace].trim();
        if header.contains(';') {
            out.push_str(&css[pos..start + rel_brace]);
            pos = start + rel_brace;
            continue;
        }
        let open = start + rel_brace;
        let Some(close) = find_matching_brace(css, open) else {
            break;
        };
        out.push_str(&css[pos..start]);
        if !is_media || matches_media_query(header.trim_start_matches("@media").trim(), vp_w) {
            out.push_str(&unwrap_css_blocks(&css[open + 1..close], vp_w));
        }
        pos = close + 1;
    }
    out.push_str(&css[pos..]);
    out
}

/// Rewrites id selectors (`#name`, `div#name`) to the attribute selector `[id=name]`, which matches the
/// element's id attribute. Text inside an attribute selector is left alone.
pub(crate) fn id_selectors_as_attributes(sel: &str) -> String {
    let mut out = String::with_capacity(sel.len() + 8);
    let mut chars = sel.chars().peekable();
    let mut in_brackets = false;
    while let Some(c) = chars.next() {
        match c {
            '[' => {
                in_brackets = true;
                out.push(c);
            }
            ']' => {
                in_brackets = false;
                out.push(c);
            }
            '#' if !in_brackets => {
                let mut name = String::new();
                while let Some(&next) = chars.peek() {
                    if !(next.is_alphanumeric() || next == '-' || next == '_') {
                        break;
                    }
                    name.push(next);
                    chars.next();
                }
                if name.is_empty() {
                    out.push(c);
                } else {
                    out.push_str(&format!("[id={name}]"));
                }
            }
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn unescape_css_selector(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let mut hex = String::new();
        while hex.len() < 6 && chars.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
            hex.push(chars.next().unwrap());
        }
        if !hex.is_empty() {
            if chars
                .peek()
                .is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
            {
                let _ = chars.next();
            }
            if let Ok(code) = u32::from_str_radix(&hex, 16) {
                if let Some(decoded) = char::from_u32(code) {
                    out.push(decoded);
                    continue;
                }
            }
        }
        if let Some(escaped) = chars.next() {
            out.push(escaped);
        }
    }
    out
}
