//! CSS selector utilities, comment stripping, media-query matching, and unescaping.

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
