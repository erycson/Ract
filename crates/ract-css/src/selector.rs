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

/// A length in a media feature: px, em or rem (16px to the em), or a bare zero.
fn media_len(raw: &str) -> Option<f32> {
    let v = raw.trim();
    if v == "0" {
        return Some(0.0);
    }
    if let Some(px) = v.strip_suffix("px") {
        px.trim().parse::<f32>().ok()
    } else if let Some(rem) = v.strip_suffix("rem").or_else(|| v.strip_suffix("em")) {
        rem.trim().parse::<f32>().ok().map(|n| n * 16.0)
    } else {
        None
    }
}

/// Splits `s` at each `sep` that is outside parentheses.
fn split_outside_parens(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if c == sep && depth == 0 => {
                parts.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// The whitespace-separated tokens of `s` outside parentheses. A parenthesised group is one token.
fn media_tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if c.is_whitespace() && depth == 0 => {
                if let Some(at) = start.take() {
                    out.push(&s[at..i]);
                }
                continue;
            }
            _ => {}
        }
        start.get_or_insert(i);
    }
    if let Some(at) = start {
        out.push(&s[at..]);
    }
    out
}

/// Whether `s` is one parenthesised group with nothing after its closing parenthesis.
fn is_one_group(s: &str) -> bool {
    if !s.starts_with('(') {
        return false;
    }
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i + 1 == s.len();
                }
            }
            _ => {}
        }
    }
    false
}

/// One media feature, `name: value` or a bare `name`, at the viewport `vp`. The engine models a desktop with a
/// mouse, a fine pointer, light colours and no forced colours. A feature it does not model is false.
fn media_feature(inner: &str, vp: (f32, f32)) -> bool {
    let (w, h) = vp;
    let (name, value) = match inner.split_once(':') {
        Some((n, v)) => (n.trim().to_ascii_lowercase(), Some(v.trim().to_ascii_lowercase())),
        None => (inner.trim().to_ascii_lowercase(), None),
    };
    let val = value.as_deref();
    let length = val.and_then(media_len);
    let ratio = val.and_then(|v| v.parse::<f32>().ok());
    match (name.as_str(), val) {
        ("width", _) => length == Some(w),
        ("min-width", _) => length.is_some_and(|px| w >= px),
        ("max-width", _) => length.is_some_and(|px| w <= px),
        ("height", _) => length == Some(h),
        ("min-height", _) => length.is_some_and(|px| h >= px),
        ("max-height", _) => length.is_some_and(|px| h <= px),
        ("orientation", Some("landscape")) => w >= h,
        ("orientation", Some("portrait")) => w < h,
        // The light scheme applies; only an explicit dark request switches the rule off, as before.
        ("prefers-color-scheme", v) => v != Some("dark"),
        ("prefers-reduced-motion", v) | ("prefers-contrast", v) => v == Some("no-preference"),
        ("forced-colors", v) => v == Some("none"),
        ("hover" | "any-hover", v) => v.is_none_or(|v| v == "hover"),
        ("pointer" | "any-pointer", v) => v.is_none_or(|v| v == "fine"),
        ("color", v) => v.is_none(),
        // Dpr 1 is the desktop scale; the WebKit form is true at 0, as Chromium evaluates it.
        ("min-device-pixel-ratio" | "-webkit-min-device-pixel-ratio", _) => ratio.is_some_and(|r| r <= 1.0),
        ("max-device-pixel-ratio" | "-webkit-max-device-pixel-ratio", _) => ratio.is_some_and(|r| r >= 1.0),
        _ => false,
    }
}

/// One operand of a media condition: a parenthesised feature or condition, or a media type. `all` and `screen`
/// match; `print` and any other type do not.
fn eval_operand(t: &str, vp: (f32, f32)) -> bool {
    if is_one_group(t) {
        let inner = t[1..t.len() - 1].trim();
        let bare = !inner.contains(|c: char| c == '(' || c == ')' || c.is_whitespace());
        if bare || (inner.contains(':') && !inner.contains('(')) {
            return media_feature(inner, vp);
        }
        return eval_query(inner, vp);
    }
    if t.starts_with('(') {
        return false;
    }
    t.eq_ignore_ascii_case("all") || t.eq_ignore_ascii_case("screen")
}

/// Operands joined by `and`, or by `or` when the chain has one.
fn eval_terms(toks: &[&str], vp: (f32, f32)) -> bool {
    let any = toks.iter().any(|t| t.eq_ignore_ascii_case("or"));
    let operands: Vec<&str> = toks
        .iter()
        .copied()
        .filter(|t| !t.eq_ignore_ascii_case("and") && !t.eq_ignore_ascii_case("or"))
        .collect();
    if operands.is_empty() {
        return false;
    }
    if any {
        operands.iter().any(|t| eval_operand(t, vp))
    } else {
        operands.iter().all(|t| eval_operand(t, vp))
    }
}

/// One media query: an optional `only`, then either `not` and a condition, or a condition.
fn eval_query(q: &str, vp: (f32, f32)) -> bool {
    let mut toks = media_tokens(q);
    if toks.first().is_some_and(|t| t.eq_ignore_ascii_case("only")) {
        toks.remove(0);
    }
    if toks.first().is_some_and(|t| t.eq_ignore_ascii_case("not")) {
        return toks.len() > 1 && !eval_terms(&toks[1..], vp);
    }
    eval_terms(&toks, vp)
}

/// Whether a media query, or a comma-separated list of them, matches a viewport of `vp` CSS pixels.
pub fn matches_media_query(query: &str, vp: (f32, f32)) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    split_outside_parens(q, ',').into_iter().any(|one| eval_query(one.trim(), vp))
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
