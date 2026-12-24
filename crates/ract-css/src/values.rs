//! CSS value parsers (lengths, colors, edges, gradients, grid tracks).

use std::borrow::Cow;

use aura_layout::{BackgroundGradient, Color, Edges, GradientKind, Val};

pub(crate) fn to_kebab_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if ch.is_uppercase() {
            out.push('-');
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn parse_px(val: &str) -> Option<f32> {
    let v = val.trim();
    if let Some(inner) = v.strip_prefix("calc(").and_then(|s| s.strip_suffix(')')) {
        if let Some((a, b)) = inner.split_once(" + ") {
            if let (Some(pa), Some(pb)) = (parse_px(a), parse_px(b)) {
                return Some(pa + pb);
            }
        }
        if let Some((a, b)) = inner.split_once(" - ") {
            if let (Some(pa), Some(pb)) = (parse_px(a), parse_px(b)) {
                return Some(pa - pb);
            }
        }
    }
    if let Some(rem) = v.strip_suffix("rem") {
        return rem.parse::<f32>().ok().map(|n| n * 16.0);
    }
    if let Some(em) = v.strip_suffix("em") {
        return em.parse::<f32>().ok().map(|n| n * 16.0);
    }
    v.trim_end_matches("px").parse::<f32>().ok()
}

pub(crate) fn parse_val(val: &str) -> Val {
    let normalized;
    let v = if val.contains("env(") {
        normalized = val
            .replace("env(safe-area-inset-top)", "0px")
            .replace("env(safe-area-inset-right)", "0px")
            .replace("env(safe-area-inset-bottom)", "0px")
            .replace("env(safe-area-inset-left)", "0px");
        normalized.trim()
    } else {
        val.trim()
    };
    if v == "auto" {
        Val::Auto
    } else if v.starts_with("calc(") && v.ends_with(')') {
        if let Some(px) = parse_px(v) {
            return Val::Px(px);
        }
        let inner = v[5..v.len() - 1].trim();
        let parse_calc_term = |a: &str, px_off: f32| -> Option<Val> {
            let at = a.trim();
            if let Some(px) = parse_px(at) {
                return Some(Val::Px(px + px_off));
            }
            if let Some(pct) = at.strip_suffix('%').and_then(|s| s.parse::<f32>().ok()) {
                return Some(Val::Calc(pct, px_off));
            }
            if let Some(vh) = at.strip_suffix("dvh").or_else(|| at.strip_suffix("vh")).and_then(|s| s.parse::<f32>().ok()) {
                return Some(Val::Viewport { vw: 0.0, vh, px: px_off });
            }
            if let Some(vw) = at.strip_suffix("dvw").or_else(|| at.strip_suffix("vw")).and_then(|s| s.parse::<f32>().ok()) {
                return Some(Val::Viewport { vw, vh: 0.0, px: px_off });
            }
            None
        };
        if let Some((a, b)) = inner.split_once(" - ").or_else(|| inner.split_once('-')) {
            if let Some(px) = parse_px(b) {
                if let Some(res) = parse_calc_term(a, -px) {
                    return res;
                }
            }
        }
        if let Some((a, b)) = inner.split_once(" + ").or_else(|| inner.split_once('+')) {
            if let Some(px) = parse_px(b) {
                if let Some(res) = parse_calc_term(a, px) {
                    return res;
                }
            }
        }
        Val::Auto
    } else if let Some(px) = absolute_length_fn(v) {
        Val::Px(px)
    } else if v.starts_with("min(") && v.ends_with(')') {
        let inner = &v[4..v.len() - 1];
        for part in inner.split(',') {
            let p = parse_val(part);
            if !matches!(p, Val::Auto) {
                return p;
            }
        }
        Val::Auto
    } else if let Some(pct) = v.strip_suffix('%') {
        pct.parse::<f32>().map(Val::Percent).unwrap_or(Val::Auto)
    } else if let Some(vh) = v.strip_suffix("dvh").or_else(|| v.strip_suffix("vh")) {
        vh.parse::<f32>().map(|vh| Val::Viewport { vw: 0.0, vh, px: 0.0 }).unwrap_or(Val::Auto)
    } else if let Some(vw) = v.strip_suffix("dvw").or_else(|| v.strip_suffix("vw")) {
        vw.parse::<f32>().map(|vw| Val::Viewport { vw, vh: 0.0, px: 0.0 }).unwrap_or(Val::Auto)
    } else if let Some(px) = parse_px(v) {
        Val::Px(px)
    } else {
        Val::Auto
    }
}

/// `min()`, `max()` or `clamp()` whose arguments are all px, rem or em lengths, resolved now. A percentage or viewport
/// argument needs the layout, so those stay with the caller.
// shortcut: min() and max() with a percentage or vw argument still take the first argument, upgrade when Val can hold a min/max of two lengths.
fn absolute_length_fn(v: &str) -> Option<f32> {
    // 0 is min(), 1 is max(), 2 is clamp(min, value, max).
    let (kind, inner) = [("min(", 0), ("max(", 1), ("clamp(", 2)]
        .iter()
        .find_map(|(f, kind)| v.strip_prefix(f).map(|inner| (*kind, inner)))?;
    let args = split_top_level_commas(inner.strip_suffix(')')?)
        .into_iter()
        .map(|arg| parse_px(arg.trim()))
        .collect::<Option<Vec<f32>>>()?;
    match (kind, args.as_slice()) {
        (0, [first, rest @ ..]) => Some(rest.iter().fold(*first, |a, b| a.min(*b))),
        (1, [first, rest @ ..]) => Some(rest.iter().fold(*first, |a, b| a.max(*b))),
        (2, [lo, value, hi]) => Some(lo.max(value.min(*hi))),
        _ => None,
    }
}

pub(crate) fn parse_edges(val: &str) -> Edges {
    let parts: Vec<Val> = split_ws(val).into_iter().map(parse_val).collect();
    match parts.len() {
        1 => Edges::all(parts[0]),
        2 => Edges::xy(parts[1], parts[0]),
        3 => Edges {
            top: parts[0],
            right: parts[1],
            bottom: parts[2],
            left: parts[1],
        },
        4 => Edges {
            top: parts[0],
            right: parts[1],
            bottom: parts[2],
            left: parts[3],
        },
        _ => Edges::default(),
    }
}

pub fn parse_color(val: &str) -> Option<Color> {
    let v = val.trim();
    if v.starts_with("color-mix(") && v.ends_with(')') {
        let inner = &v[10..v.len() - 1];
        let parts = split_top_level_commas(inner);
        if parts.len() >= 3 {
            let (c1_str, pct1) = split_color_and_pct(parts[1].trim());
            let (c2_str, _) = split_color_and_pct(parts[2].trim());
            if let (Some(c1), Some(c2)) = (parse_color(c1_str), parse_color(c2_str)) {
                let t = (pct1.unwrap_or(50.0) / 100.0).clamp(0.0, 1.0);
                let a = c1.a * t + c2.a * (1.0 - t);
                if a <= 0.0001 {
                    return Some(Color::TRANSPARENT);
                }
                return Some(Color {
                    r: (c1.r * c1.a * t + c2.r * c2.a * (1.0 - t)) / a,
                    g: (c1.g * c1.a * t + c2.g * c2.a * (1.0 - t)) / a,
                    b: (c1.b * c1.a * t + c2.b * c2.a * (1.0 - t)) / a,
                    a,
                });
            }
        }
        return None;
    }
    if v.starts_with('#') {
        return Some(Color::hex(v));
    }
    match v {
        "transparent" => Some(Color::TRANSPARENT),
        "white" => Some(Color::WHITE),
        "black" => Some(Color::BLACK),
        "red" => Some(Color::rgba(255, 0, 0, 1.0)),
        "green" => Some(Color::rgba(0, 128, 0, 1.0)),
        "blue" => Some(Color::rgba(0, 0, 255, 1.0)),
        "yellow" => Some(Color::rgba(255, 255, 0, 1.0)),
        "orange" => Some(Color::rgba(255, 165, 0, 1.0)),
        "purple" => Some(Color::rgba(128, 0, 128, 1.0)),
        "pink" => Some(Color::rgba(255, 192, 203, 1.0)),
        "cyan" | "aqua" => Some(Color::rgba(0, 255, 255, 1.0)),
        "gray" | "grey" => Some(Color::rgba(128, 128, 128, 1.0)),
        "gold" => Some(Color::rgba(255, 215, 0, 1.0)),
        "silver" => Some(Color::rgba(192, 192, 192, 1.0)),
        "navy" => Some(Color::rgba(0, 0, 128, 1.0)),
        "teal" => Some(Color::rgba(0, 128, 128, 1.0)),
        "maroon" => Some(Color::rgba(128, 0, 0, 1.0)),
        "olive" => Some(Color::rgba(128, 128, 0, 1.0)),
        "lime" => Some(Color::rgba(0, 255, 0, 1.0)),
        "fuchsia" | "magenta" => Some(Color::rgba(255, 0, 255, 1.0)),
        "indigo" => Some(Color::rgba(75, 0, 130, 1.0)),
        "brown" => Some(Color::rgba(165, 42, 42, 1.0)),
        _ if v.starts_with("rgb(") || v.starts_with("rgba(") => {
            let inner = v
                .strip_prefix("rgba(")
                .or_else(|| v.strip_prefix("rgb("))
                .unwrap_or(v);
            let inner = inner.strip_suffix(')').unwrap_or(inner);
            let (body, alpha_part) = match inner.split_once('/') {
                Some((b, a)) => (b, Some(a.trim())),
                None => (inner, None),
            };
            let nums: Vec<f32> = body
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect();
            let parse_alpha = |raw: &str| -> Option<f32> {
                let s = raw.trim();
                let s = if let Some(inner_var) = s.strip_prefix("var(").and_then(|x| x.strip_suffix(')')) {
                    inner_var.split_once(',').map(|(_, fb)| fb.trim()).unwrap_or("1")
                } else {
                    s
                };
                if let Some(p) = s.strip_suffix('%') {
                    p.parse::<f32>().ok().map(|p| p / 100.0)
                } else {
                    s.parse::<f32>().ok()
                }
            };
            if nums.len() >= 3 {
                let a = alpha_part
                    .and_then(parse_alpha)
                    .or_else(|| {
                        if alpha_part.is_none() {
                            body.split(',').nth(3).and_then(parse_alpha)
                        } else {
                            None
                        }
                    })
                    .or_else(|| nums.get(3).copied())
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0);
                Some(Color::rgba(nums[0] as u8, nums[1] as u8, nums[2] as u8, a))
            } else {
                None
            }
        }
        _ if v.starts_with("hsl(") || v.starts_with("hsla(") => parse_hsl(v),
        _ if v.starts_with("oklch(") => parse_oklch(v),
        _ => None,
    }
}

fn srgb_to_oklch(c: Color) -> (f32, f32, f32) {
    let to_lin = |v: f32| -> f32 {
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (to_lin(c.r), to_lin(c.g), to_lin(c.b));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    let ok_l = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    let ok_a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    let ok_b = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    let chroma = (ok_a * ok_a + ok_b * ok_b).sqrt();
    let mut hue = ok_b.atan2(ok_a).to_degrees();
    if hue < 0.0 { hue += 360.0; }
    (ok_l, chroma, hue)
}

fn eval_color_expr(expr: &str, l: f32, c: f32, h: f32, alpha: f32) -> Option<f32> {
    let s = expr.trim();
    if let Some(inner) = s.strip_prefix("clamp(").and_then(|x| x.strip_suffix(')')) {
        let args = split_top_level_commas(inner);
        if args.len() == 3 {
            let min_v = eval_color_expr(args[0], l, c, h, alpha)?;
            let val = eval_color_expr(args[1], l, c, h, alpha)?;
            let max_v = eval_color_expr(args[2], l, c, h, alpha)?;
            return Some(val.clamp(min_v, max_v));
        }
    }
    if let Some(inner) = s.strip_prefix("calc(").and_then(|x| x.strip_suffix(')')) {
        return eval_color_expr(inner, l, c, h, alpha);
    }
    eval_arith(s, l, c, h, alpha)
}

fn eval_arith(s: &str, l: f32, c: f32, h: f32, alpha: f32) -> Option<f32> {
    let bytes = s.trim().as_bytes();
    let mut pos = 0;
    fn skip_ws(b: &[u8], p: &mut usize) { while *p < b.len() && b[*p].is_ascii_whitespace() { *p += 1; } }
    fn parse_expr(b: &[u8], p: &mut usize, l: f32, c: f32, h: f32, a: f32) -> Option<f32> {
        let mut lhs = parse_term(b, p, l, c, h, a)?;
        loop {
            skip_ws(b, p);
            if *p >= b.len() { break; }
            match b[*p] {
                b'+' => { *p += 1; lhs += parse_term(b, p, l, c, h, a)?; }
                b'-' => { *p += 1; lhs -= parse_term(b, p, l, c, h, a)?; }
                _ => break,
            }
        }
        Some(lhs)
    }
    fn parse_term(b: &[u8], p: &mut usize, l: f32, c: f32, h: f32, a: f32) -> Option<f32> {
        let mut lhs = parse_factor(b, p, l, c, h, a)?;
        loop {
            skip_ws(b, p);
            if *p >= b.len() { break; }
            match b[*p] {
                b'*' => { *p += 1; lhs *= parse_factor(b, p, l, c, h, a)?; }
                b'/' => { *p += 1; let r = parse_factor(b, p, l, c, h, a)?; lhs = if r != 0.0 { lhs / r } else { 0.0 }; }
                _ => break,
            }
        }
        Some(lhs)
    }
    fn parse_factor(b: &[u8], p: &mut usize, l: f32, c: f32, h: f32, a: f32) -> Option<f32> {
        skip_ws(b, p);
        if *p >= b.len() { return None; }
        if b[*p] == b'-' { *p += 1; return parse_factor(b, p, l, c, h, a).map(|v| -v); }
        if b[*p] == b'(' {
            *p += 1;
            let v = parse_expr(b, p, l, c, h, a)?;
            skip_ws(b, p);
            if *p < b.len() && b[*p] == b')' { *p += 1; }
            return Some(v);
        }
        let start = *p;
        while *p < b.len() && (b[*p].is_ascii_alphanumeric() || b[*p] == b'.' || b[*p] == b'%') { *p += 1; }
        let tok = std::str::from_utf8(&b[start..*p]).ok()?;
        match tok {
            "l" => Some(l),
            "c" => Some(c),
            "h" => Some(h),
            "alpha" => Some(a),
            _ if tok.ends_with('%') => tok.strip_suffix('%')?.parse::<f32>().ok().map(|x| x / 100.0),
            _ if tok.ends_with("deg") => tok.strip_suffix("deg")?.parse::<f32>().ok(),
            _ if tok.ends_with("turn") => tok.strip_suffix("turn")?.parse::<f32>().ok().map(|x| x * 360.0),
            _ if tok.ends_with("rad") => tok.strip_suffix("rad")?.parse::<f32>().ok().map(|x| x.to_degrees()),
            _ => tok.parse::<f32>().ok(),
        }
    }
    let res = parse_expr(bytes, &mut pos, l, c, h, alpha)?;
    skip_ws(bytes, &mut pos);
    if pos == bytes.len() { Some(res) } else { None }
}

fn split_top_level_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => { if start.is_none() { start = Some(i); } depth += 1; }
            ')' => { depth = depth.saturating_sub(1); }
            c if c.is_whitespace() && depth == 0 => {
                if let Some(st) = start.take() { out.push(&s[st..i]); }
            }
            _ => { if start.is_none() { start = Some(i); } }
        }
    }
    if let Some(st) = start { out.push(&s[st..]); }
    out
}

fn parse_oklch(v: &str) -> Option<Color> {
    let inner = v.trim().strip_prefix("oklch(")?.strip_suffix(')')?.trim();
    let (body, alpha_part) = match inner.split_once('/') {
        Some((b, a)) => (b.trim(), Some(a.trim())),
        None => (inner, None),
    };
    let parts = split_top_level_ws(body);
    let (l, c, h_deg, base_a) = if parts.first().copied() == Some("from") && parts.len() >= 5 {
        let base_color = parse_color(parts[1])?;
        let (bl, bc, bh) = srgb_to_oklch(base_color);
        let l = eval_color_expr(parts[2], bl, bc, bh, base_color.a)?;
        let c = eval_color_expr(parts[3], bl, bc, bh, base_color.a)?;
        let h = eval_color_expr(parts[4], bl, bc, bh, base_color.a)?;
        (l, c, h, base_color.a)
    } else if parts.len() >= 3 {
        let l_raw = parts[0];
        let l = if let Some(p) = l_raw.strip_suffix('%') {
            p.parse::<f32>().ok()? / 100.0
        } else {
            l_raw.parse::<f32>().ok()?
        };
        let c_raw = parts[1];
        let c = if let Some(p) = c_raw.strip_suffix('%') {
            p.parse::<f32>().ok()? * 0.004
        } else {
            c_raw.parse::<f32>().ok()?
        };
        let h_raw = parts[2];
        let h_deg = if let Some(d) = h_raw.strip_suffix("deg") {
            d.parse::<f32>().ok()?
        } else if let Some(r) = h_raw.strip_suffix("rad") {
            r.parse::<f32>().ok()?.to_degrees()
        } else if let Some(t) = h_raw.strip_suffix("turn") {
            t.parse::<f32>().ok()? * 360.0
        } else {
            h_raw.parse::<f32>().ok()?
        };
        (l, c, h_deg, 1.0)
    } else {
        return None;
    };
    let alpha = alpha_part
        .and_then(|x| {
            if let Some(p) = x.strip_suffix('%') {
                p.parse::<f32>().ok().map(|p| p / 100.0)
            } else {
                x.parse::<f32>().ok()
            }
        })
        .unwrap_or(base_a)
        .clamp(0.0, 1.0);
    let h = h_deg.to_radians();
    let a_ok = c * h.cos();
    let b_ok = c * h.sin();
    let l_ = l + 0.396_337_78 * a_ok + 0.215_803_76 * b_ok;
    let m_ = l - 0.105_561_346 * a_ok - 0.063_854_17 * b_ok;
    let s_ = l - 0.089_484_18 * a_ok - 1.291_485_5 * b_ok;
    let l3 = l_ * l_ * l_;
    let m3 = m_ * m_ * m_;
    let s3 = s_ * s_ * s_;
    let lr = 4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3;
    let lg = -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3;
    let lb = -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3;
    let to_srgb = |x: f32| -> f32 {
        let x = x.clamp(0.0, 1.0);
        if x <= 0.003_130_8 {
            12.92 * x
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        }
    };
    Some(Color {
        r: to_srgb(lr),
        g: to_srgb(lg),
        b: to_srgb(lb),
        a: alpha,
    })
}

fn parse_hsl(v: &str) -> Option<Color> {
    let inner = v
        .trim_start_matches("hsla(")
        .trim_start_matches("hsl(")
        .trim_end_matches(')');
    let cleaned = inner.replace("!important", "");
    let (body, alpha_part) = match cleaned.split_once('/') {
        Some((b, a)) => (b, Some(a.trim())),
        None => (cleaned.as_str(), None),
    };
    let parts: Vec<&str> = body
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 3 {
        return None;
    }
    let h = parts[0].trim_end_matches("deg").parse::<f32>().ok()?.rem_euclid(360.0);
    let s = (parts[1].trim_end_matches('%').parse::<f32>().ok()? / 100.0).clamp(0.0, 1.0);
    let l = (parts[2].trim_end_matches('%').parse::<f32>().ok()? / 100.0).clamp(0.0, 1.0);
    let a = alpha_part
        .or_else(|| parts.get(3).copied())
        .and_then(|x| {
            if let Some(p) = x.strip_suffix('%') {
                p.parse::<f32>().ok().map(|v| v / 100.0)
            } else {
                x.parse::<f32>().ok()
            }
        })
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);

    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c * 0.5;
    let (r1, g1, b1) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Some(Color {
        r: (r1 + m).clamp(0.0, 1.0),
        g: (g1 + m).clamp(0.0, 1.0),
        b: (b1 + m).clamp(0.0, 1.0),
        a,
    })
}

fn split_color_and_pct(s: &str) -> (&str, Option<f32>) {
    let parts: Vec<&str> = split_ws(s).into_iter().collect();
    if parts.len() >= 2 {
        let last = *parts.last().unwrap();
        if let Some(pct) = last.strip_suffix('%') {
            if let Ok(n) = pct.parse::<f32>() {
                let end = s.rfind(last).unwrap_or(s.len());
                return (s[..end].trim(), Some(n));
            }
        }
        if parse_px(last).is_some() {
            let end = s.rfind(last).unwrap_or(s.len());
            return (s[..end].trim(), None);
        }
    }
    (s.trim(), None)
}

pub(crate) fn split_top_level_commas(s: &str) -> Vec<&str> {
    split_top_level(s, ',')
}

pub(crate) fn split_top_level(s: &str, delimiter: char) -> Vec<&str> {
    split_top_level_by(s, |c| c == delimiter)
}

/// Splits a value at whitespace outside parentheses, brackets and quotes, so `calc(a + b)` stays one token.
pub(crate) fn split_ws(s: &str) -> Vec<&str> {
    split_top_level_by(s, char::is_whitespace).into_iter().filter(|p| !p.is_empty()).collect()
}

fn split_top_level_by(s: &str, is_delimiter: impl Fn(char) -> bool) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut quote = None;
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(mark) = quote {
            if ch == mark {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            value if is_delimiter(value) && depth == 0 => {
                out.push(&s[start..i]);
                start = i + ch.len_utf8();
            }
            _ => {}
        }
    }
    if start <= s.len() {
        out.push(&s[start..]);
    }
    out
}

/// The text of a CSS string or `url()` body with its escapes decoded: one to six hex digits (and one white space after
/// them), a line continuation, or the next character as it is.
pub(crate) fn unescape(s: &str) -> Cow<'_, str> {
    if !s.contains('\\') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mut code = 0;
        let mut digits = 0;
        while digits < 6 {
            let Some(digit) = chars.peek().and_then(|d| d.to_digit(16)) else { break };
            code = code * 16 + digit;
            digits += 1;
            chars.next();
        }
        if digits > 0 {
            if chars.next_if(|w| w.is_ascii_whitespace()) == Some('\r') {
                chars.next_if_eq(&'\n');
            }
            out.push(char::from_u32(code).filter(|_| code != 0).unwrap_or('\u{FFFD}'));
            continue;
        }
        match chars.next() {
            Some('\r') => {
                chars.next_if_eq(&'\n');
            }
            Some('\n' | '\x0c') | None => {}
            Some(other) => out.push(other),
        }
    }
    Cow::Owned(out)
}

fn parse_pct(s: &str) -> Option<f32> {
    s.trim().strip_suffix('%')?.trim().parse::<f32>().ok().map(|v| v / 100.0)
}

pub(crate) fn parse_gradient(val: &str) -> Option<BackgroundGradient> {
    let v = val.trim();
    if let Some(inner) = v.strip_prefix("radial-gradient(").and_then(|s| s.strip_suffix(')')) {
        let parts = split_top_level_commas(inner);
        if parts.len() < 2 {
            return None;
        }
        let (mut cx, mut cy, mut rx, mut ry) = (0.5, 0.5, 0.7, 0.7);
        let first_is_color = {
            let (c_str, _) = split_color_and_pct(parts[0].trim());
            parse_color(c_str).is_some()
        };
        let color_start_idx = if first_is_color {
            rx = 0.5;
            ry = 0.5;
            0
        } else {
            if parts.len() < 3 {
                return None;
            }
            let geom = parts[0].trim();
            if let Some((sizes, pos)) = geom.split_once(" at ") {
                let st: Vec<f32> = split_ws(sizes).into_iter().filter_map(parse_pct).collect();
                if st.len() >= 2 {
                    rx = st[0];
                    ry = st[1];
                } else if st.len() == 1 {
                    rx = st[0];
                    ry = st[0];
                }
                let pt: Vec<f32> = split_ws(pos).into_iter().filter_map(parse_pct).collect();
                if pt.len() >= 2 {
                    cx = pt[0];
                    cy = pt[1];
                }
            } else if let Some(pos) = geom.strip_prefix("at ") {
                let pt: Vec<f32> = split_ws(pos).into_iter().filter_map(parse_pct).collect();
                if pt.len() >= 2 {
                    cx = pt[0];
                    cy = pt[1];
                }
            }
            1
        };
        let (c1_str, _) = split_color_and_pct(parts[color_start_idx].trim());
        let (c2_str, stop2) = split_color_and_pct(parts[parts.len() - 1].trim());
        let color_start = parse_color(c1_str)?;
        let color_end = parse_color(c2_str)?;
        let stop_end = if let Some(p) = stop2 {
            p / 100.0
        } else if let Some((_, tok)) = parts[parts.len() - 1].trim().rsplit_once(char::is_whitespace) {
            parse_px(tok).map(|px| -px).unwrap_or(1.0)
        } else {
            1.0
        };
        return Some(BackgroundGradient {
            kind: GradientKind::Radial {
                center_x: cx,
                center_y: cy,
                radius_x: rx,
                radius_y: ry,
                stop_end,
            },
            color_start,
            color_end,
        });
    }
    if let Some(inner) = v.strip_prefix("repeating-linear-gradient(").and_then(|s| s.strip_suffix(')')) {
        let parts = split_top_level_commas(inner);
        if parts.len() >= 2 {
            let (angle_deg, idx) = if let Some(deg_s) = parts[0].trim().strip_suffix("deg") {
                (deg_s.trim().parse::<f32>().unwrap_or(180.0), 1)
            } else {
                (180.0, 0)
            };
            if parts.len() > idx {
                let (c1_str, _) = split_color_and_pct(parts[idx].trim());
                if let Some(c1) = parse_color(c1_str) {
                    return Some(BackgroundGradient {
                        kind: GradientKind::Linear { angle_deg, stop_start: 0.0, stop_end: 1.0 },
                        color_start: Color { a: c1.a * 0.4, ..c1 },
                        color_end: Color::TRANSPARENT,
                    });
                }
            }
        }
    }
    if let Some(inner) = v.strip_prefix("linear-gradient(").and_then(|s| s.strip_suffix(')')) {
        let parts = split_top_level_commas(inner);
        if parts.len() < 2 {
            return None;
        }
        let first = parts[0].trim();
        let (angle_deg, idx) = if let Some(deg_s) = first.strip_suffix("deg") {
            (deg_s.trim().parse::<f32>().unwrap_or(180.0), 1)
        } else if let Some(dir) = first.strip_prefix("to ") {
            let deg = match dir.trim() {
                "top" => 0.0,
                "top right" | "right top" => 45.0,
                "right" => 90.0,
                "bottom right" | "right bottom" => 135.0,
                "bottom" => 180.0,
                "bottom left" | "left bottom" => 225.0,
                "left" => 270.0,
                "top left" | "left top" => 315.0,
                _ => 180.0,
            };
            (deg, 1)
        } else {
            (180.0, 0)
        };
        if parts.len() <= idx + 1 {
            return None;
        }
        let (c1_str, _) = split_color_and_pct(parts[idx].trim());
        let (c2_str, _) = split_color_and_pct(parts[parts.len() - 1].trim());
        let color_start = parse_color(c1_str)?;
        let color_end = parse_color(c2_str)?;
        let stop_start = parts[idx]
            .split_whitespace()
            .filter_map(|t| t.strip_suffix('%').and_then(|n| n.parse::<f32>().ok()))
            .last()
            .map(|p| (p / 100.0).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let stop_end = parts[parts.len() - 1]
            .split_whitespace()
            .filter_map(|t| t.strip_suffix('%').and_then(|n| n.parse::<f32>().ok()))
            .next()
            .map(|p| (p / 100.0).clamp(0.0, 1.0))
            .unwrap_or(1.0);
        return Some(BackgroundGradient {
            kind: GradientKind::Linear { angle_deg, stop_start, stop_end },
            color_start,
            color_end,
        });
    }
    None
}

pub(crate) fn parse_grid_cols_fr(val: &str) -> Vec<f32> {
    let v = val.trim();
    if let Some(inner) = v.strip_prefix("repeat(").and_then(|s| s.strip_suffix(')')) {
        if let Some((cnt_s, _)) = inner.split_once(',') {
            if let Ok(cnt) = cnt_s.trim().parse::<usize>() {
                return vec![1.0; cnt.min(12)];
            }
        }
    }
    let mut out = Vec::new();
    let mut rest = v;
    while !rest.is_empty() {
        if let Some(fr_idx) = rest.find("fr") {
            let prefix = &rest[..fr_idx];
            if let Some(num_str) = prefix.split(|c: char| c.is_whitespace() || c == ',' || c == '(').last() {
                if let Ok(n) = num_str.parse::<f32>() {
                    out.push(n);
                }
            }
            rest = &rest[fr_idx + 2..];
        } else {
            break;
        }
    }
    out
}

fn parse_single_track(tok: &str) -> Option<aura_layout::GridTrack> {
    use aura_layout::GridTrack;
    let t = tok.trim();
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("auto") || t.eq_ignore_ascii_case("min-content") || t.eq_ignore_ascii_case("max-content") {
        return Some(GridTrack::Auto);
    }
    if let Some(inner) = t.strip_prefix("minmax(").and_then(|s| s.strip_suffix(')')) {
        if let Some((min_s, max_s)) = inner.split_once(',') {
            let min_px = parse_px(min_s.trim()).unwrap_or(0.0);
            let max_t = max_s.trim();
            if let Some(fr_s) = max_t.strip_suffix("fr") {
                if let Ok(fr_v) = fr_s.trim().parse::<f32>() {
                    return Some(GridTrack::MinMaxPxFr(min_px, fr_v.max(0.0)));
                }
            }
            if let Some(max_px) = parse_px(max_t) {
                return Some(GridTrack::MinMaxPx(min_px, max_px));
            }
            return Some(GridTrack::MinMaxPxFr(min_px, 1.0));
        }
    }
    if let Some(fr_s) = t.strip_suffix("fr") {
        if let Ok(v) = fr_s.trim().parse::<f32>() {
            return Some(GridTrack::Fr(v.max(0.0)));
        }
    }
    if let Some(pct_s) = t.strip_suffix('%') {
        if let Ok(v) = pct_s.trim().parse::<f32>() {
            return Some(GridTrack::Percent(v));
        }
    }
    if let Some(px) = parse_px(t) {
        return Some(GridTrack::Px(px));
    }
    None
}

pub(crate) fn parse_grid_tracks(val: &str) -> Vec<aura_layout::GridTrack> {
    let mut out = Vec::new();
    for tok in split_top_level(val.trim(), ' ') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(inner) = t.strip_prefix("repeat(").and_then(|s| s.strip_suffix(')')) {
            if let Some((cnt_s, pattern_s)) = inner.split_once(',') {
                let cnt = cnt_s.trim().parse::<usize>().unwrap_or(1).min(24);
                let pattern: Vec<_> = split_top_level(pattern_s.trim(), ' ')
                    .into_iter()
                    .filter_map(|p| parse_single_track(&p))
                    .collect();
                for _ in 0..cnt {
                    out.extend_from_slice(&pattern);
                }
                continue;
            }
        }
        if let Some(track) = parse_single_track(t) {
            out.push(track);
        }
    }
    out
}

/// A `grid-row` or `grid-column` value: `start / end`, or one edge. A lone name is also the end, as CSS has it.
pub(crate) fn parse_grid_line(val: &str) -> Option<aura_layout::GridLine> {
    use aura_layout::GridEdge;
    let v = val.trim();
    if v.is_empty() {
        return None;
    }
    let (start, end) = match v.split_once('/') {
        Some((start, end)) => (parse_grid_edge(start), parse_grid_edge(end)),
        None => {
            let start = parse_grid_edge(v);
            let end = if matches!(start, GridEdge::Name(_)) { start.clone() } else { GridEdge::Auto };
            (start, end)
        }
    };
    Some(aura_layout::GridLine { start: Some(start), end: Some(end) })
}

/// One grid edge: `auto`, `span N`, a line number (negative counts from the end), or a line or area name.
pub(crate) fn parse_grid_edge(val: &str) -> aura_layout::GridEdge {
    use aura_layout::GridEdge;
    let v = val.trim();
    let mut words = v.split_whitespace();
    if let (Some("span"), Some(n), None) = (words.next(), words.next(), words.next()) {
        return n.parse::<u16>().ok().filter(|n| *n > 0).map_or(GridEdge::Auto, GridEdge::Span);
    }
    if let Ok(line) = v.parse::<i16>() {
        return if line == 0 { GridEdge::Auto } else { GridEdge::Line(line) };
    }
    if v.is_empty() || v == "auto" {
        GridEdge::Auto
    } else {
        GridEdge::Name(v.to_string())
    }
}

/// `grid-area`: `row-start / column-start / row-end / column-end`. An omitted edge is the name before it when that
/// is a name, and auto otherwise.
pub(crate) fn parse_grid_area(val: &str) -> (aura_layout::GridLine, aura_layout::GridLine) {
    use aura_layout::GridEdge;
    let edges: Vec<GridEdge> = val.split('/').map(parse_grid_edge).collect();
    let name_or_auto = |edge: &GridEdge| if matches!(edge, GridEdge::Name(_)) { edge.clone() } else { GridEdge::Auto };
    let row_start = edges[0].clone();
    let column_start = edges.get(1).cloned().unwrap_or_else(|| name_or_auto(&row_start));
    let row_end = edges.get(2).cloned().unwrap_or_else(|| name_or_auto(&row_start));
    let column_end = edges.get(3).cloned().unwrap_or_else(|| name_or_auto(&column_start));
    (
        aura_layout::GridLine { start: Some(row_start), end: Some(row_end) },
        aura_layout::GridLine { start: Some(column_start), end: Some(column_end) },
    )
}

/// The rows of a `grid-template-areas` value: each quoted string is one row of cell names, and `.` is an empty cell.
pub(crate) fn parse_grid_areas(val: &str) -> Vec<Vec<String>> {
    val.split(['\'', '"'])
        .skip(1)
        .step_by(2)
        .map(|row| row.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .filter(|row| !row.is_empty())
        .collect()
}
