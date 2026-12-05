//! Data-URI image, SVG rasterization, and JS object/string helpers.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use aura_core::{decode_image_bytes, rasterize_svg, Element, ImageProps, Style};
use rquickjs::{Ctx, Object, Value};

use crate::bridge::JsEngine;
use crate::qjs::{arr_get, arr_len, get_str, val_to_f64, val_to_str};

impl JsEngine {
    pub(crate) fn background_image(&mut self, src: &str, style: &Style) -> Option<ImageProps> {
        if !self.background_images.contains_key(src) {
            let bitmap = Self::decode_background_image(src);
            self.background_images.insert(src.to_owned(), bitmap);
        }
        let mut image = self.background_images.get(src)?.as_ref()?.clone();
        image.style = style.clone();
        Some(image)
    }

    fn decode_background_image(src: &str) -> Option<ImageProps> {
        let (width, height, rgba) = if let Some(rest) = src.strip_prefix("data:image/svg+xml") {
            let (metadata, payload) = rest.split_once(',')?;
            let xml = if metadata.ends_with(";base64") {
                String::from_utf8(decode_base64(payload)?).ok()?
            } else {
                percent_decode_utf8(payload)
            };
            aura_core::rasterize_svg_intrinsic(&xml)?
        } else if src.starts_with("data:image/") {
            let (_, payload) = src.split_once(";base64,")?;
            decode_image_bytes(&decode_base64(payload)?)?
        } else {
            return None;
        };
        let mut hasher = DefaultHasher::new();
        src.hash(&mut hasher);
        Some(ImageProps { key: hasher.finish(), rgba: Arc::new(rgba), width, height, style: Style::default() })
    }

    pub(crate) fn render_data_uri_image(&self, src: &str, style: &Style) -> Option<Element> {
        let (target_w, target_h) = match (style.width, style.height) {
            (aura_core::Val::Px(w), aura_core::Val::Px(h)) => ((w * 2.0).clamp(16.0, 512.0) as u32, (h * 2.0).clamp(16.0, 512.0) as u32),
            (aura_core::Val::Px(w), _) => {
                let s = (w * 2.0).clamp(16.0, 512.0) as u32;
                (s, s)
            }
            (_, aura_core::Val::Px(h)) => {
                let s = (h * 2.0).clamp(16.0, 512.0) as u32;
                (s, s)
            }
            _ => (64, 64),
        };
        let (w, h, rgba) = if let Some(rest) = src.strip_prefix("data:image/svg+xml") {
            let svg_xml = if let Some(b64) = rest.split_once("base64,").map(|x| x.1) {
                let bytes = decode_base64(b64)?;
                String::from_utf8(bytes).ok()?
            } else if let Some(raw) = rest.split_once(',').map(|x| x.1) {
                percent_decode_utf8(raw)
            } else {
                return None;
            };
            rasterize_svg(&svg_xml, target_w, target_h)?
        } else if let Some((_, b64)) = src.split_once("base64,") {
            let bytes = decode_base64(b64)?;
            decode_image_bytes(&bytes)?
        } else if !src.starts_with("http://") && !src.starts_with("https://") && !src.starts_with("data:") {
            let rel = src.split('?').next().unwrap_or("").trim_start_matches('/');
            let base = std::env::var("RACT_PUBLIC_DIR").ok()?;
            let base_path = std::path::Path::new(&base);
            let candidates = [
                base_path.join(rel),
                base_path.join("public").join(rel),
                base_path.join("dist").join(rel),
                base_path.join("dist-ract").join(rel),
            ];
            let bytes = candidates.iter().find_map(|p| std::fs::read(p).ok())?;
            if rel.ends_with(".svg") {
                let svg_xml = String::from_utf8(bytes).ok()?;
                rasterize_svg(&svg_xml, target_w, target_h)?
            } else {
                decode_image_bytes(&bytes)?
            }
        } else {
            return None;
        };
        let mut hasher = DefaultHasher::new();
        src.hash(&mut hasher);
        Some(Element::Image(ImageProps {
            key: hasher.finish(),
            rgba: Arc::new(rgba),
            width: w,
            height: h,
            style: style.clone(),
        }))
    }

    pub(crate) fn render_svg_element<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        obj: &Object<'js>,
        props: Option<&Object<'js>>,
        style: Style,
    ) -> Element {
        let color = style.color;
        let prop_dim = |key: &str| -> Option<f32> {
            let v: Value<'js> = props.and_then(|p| p.get(key).ok())?;
            if let Some(n) = val_to_f64(&v) {
                return Some(n as f32);
            }
            let s = val_to_str(&v)?;
            let trimmed = s.trim();
            if trimmed.ends_with('%') {
                return None;
            }
            trimmed.trim_end_matches("px").parse::<f32>().ok()
        };
        let prop_w = prop_dim("width");
        let prop_h = prop_dim("height");
        let view_box = props
            .and_then(|p| get_str(p, "viewBox"))
            .unwrap_or_else(|| "0 0 24 24".to_string());
        let vb_parts: Vec<f32> = view_box
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|p| p.parse::<f32>().ok())
            .collect();
        let (vb_w, vb_h) = if vb_parts.len() == 4 {
            (vb_parts[2].max(1.0), vb_parts[3].max(1.0))
        } else {
            (24.0, 24.0)
        };

        let resolve_dim = |s_val: aura_core::Val, p_val: Option<f32>, fallback_px: f32, vp_px: f32| -> (f32, Option<aura_core::Val>) {
            match s_val {
                aura_core::Val::Px(v) if v > 0.0 => (v, None),
                aura_core::Val::Percent(pct) if pct > 0.0 => ((vp_px * pct / 100.0).max(16.0), None),
                aura_core::Val::Viewport { vw, vh, px } => {
                    let v = (1280.0 * vw / 100.0 + 800.0 * vh / 100.0 + px).max(16.0);
                    (v, None)
                }
                _ => {
                    if let Some(pv) = p_val {
                        let clamped = pv.clamp(1.0, 4096.0);
                        (clamped, Some(aura_core::Val::Px(clamped)))
                    } else {
                        let clamped = fallback_px.clamp(8.0, 4096.0);
                        (clamped, Some(aura_core::Val::Px(clamped)))
                    }
                }
            }
        };

        let prop_pct = |key: &str| -> Option<aura_core::Val> {
            let v: Value<'js> = props.and_then(|p| p.get(key).ok())?;
            let s = val_to_str(&v)?;
            let t = s.trim();
            t.strip_suffix('%')?.parse::<f32>().ok().map(aura_core::Val::Percent)
        };
        let eff_w_val = if matches!(style.width, aura_core::Val::Auto) {
            prop_pct("width").unwrap_or(style.width)
        } else {
            style.width
        };
        let eff_h_val = if matches!(style.height, aura_core::Val::Auto) {
            prop_pct("height").unwrap_or(style.height)
        } else {
            style.height
        };

        let default_w = prop_w.unwrap_or(if props.and_then(|p| get_str(p, "viewBox")).is_some() { 18.0 } else { 18.0 });
        let (w_px, layout_w) = resolve_dim(eff_w_val, prop_w, default_w, 1280.0);
        let (h_px, layout_h) = resolve_dim(eff_h_val, prop_h, w_px * (vb_h / vb_w), 800.0);

        let preserve_aspect = props
            .and_then(|p| get_str(p, "preserveAspectRatio"))
            .map(|v| format!(r#" preserveAspectRatio="{}""#, escape_xml_attr(&v)))
            .unwrap_or_default();
        let root_fill = props
            .and_then(|p| get_str(p, "fill"))
            .map(|v| self.stylesheet.resolve_value(&v))
            .unwrap_or_else(|| "none".to_string());

        let stroke_hex = format!(
            "#{:02x}{:02x}{:02x}",
            (color.r * 255.0) as u8,
            (color.g * 255.0) as u8,
            (color.b * 255.0) as u8
        );
        let stroke_w = props
            .and_then(|p| {
                p.get::<_, Value<'js>>("strokeWidth")
                    .ok()
                    .filter(|v| !v.is_undefined())
                    .or_else(|| p.get::<_, Value<'js>>("stroke-width").ok())
            })
            .and_then(|v| val_to_f64(&v))
            .unwrap_or(2.0);
        let mut inner = String::new();
        self.serialize_svg_children(obj, &mut inner);
        let body = if style.rotate_deg.abs() > 0.01 {
            let (cx, cy) = if vb_parts.len() == 4 {
                (vb_parts[0] + vb_parts[2] * 0.5, vb_parts[1] + vb_parts[3] * 0.5)
            } else {
                (12.0, 12.0)
            };
            format!(r#"<g transform="rotate({} {cx} {cy})">{inner}</g>"#, style.rotate_deg)
        } else {
            inner
        };
        let svg_w = (w_px.round() as u32).clamp(1, 4096);
        let svg_h = (h_px.round() as u32).clamp(1, 4096);
        let svg_xml = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{svg_w}" height="{svg_h}" viewBox="{view_box}"{preserve_aspect} fill="{}" stroke="{stroke_hex}" stroke-width="{stroke_w}" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#,
            escape_xml_attr(&root_fill)
        );

        let mut hasher = DefaultHasher::new();
        svg_xml.hash(&mut hasher);
        let key = hasher.finish();

        let scale = if svg_w >= 256 || svg_h >= 256 { 1 } else { 8 };
        let rast_w = (svg_w * scale).clamp(1, 2048);
        let rast_h = (svg_h * scale).clamp(1, 2048);

        if let Some((rw, rh, rgba)) = rasterize_svg(&svg_xml, rast_w, rast_h) {
            let needs_wrapper = style.position_absolute
                || style.background_color.a > 0.0
                || style.border_radius > 0.0
                || style.padding != aura_layout::Edges::default();
            if needs_wrapper {
                let mut img_style = Style::default();
                img_style.width = if matches!(eff_w_val, aura_core::Val::Percent(_) | aura_core::Val::Viewport { .. }) {
                    aura_core::Val::Percent(100.0)
                } else {
                    layout_w.unwrap_or(eff_w_val)
                };
                img_style.height = if matches!(eff_h_val, aura_core::Val::Percent(_) | aura_core::Val::Viewport { .. }) {
                    aura_core::Val::Percent(100.0)
                } else {
                    layout_h.unwrap_or(eff_h_val)
                };
                let img_el = Element::Image(ImageProps {
                    key,
                    rgba: Arc::new(rgba),
                    width: rw,
                    height: rh,
                    style: img_style,
                });
                let mut wrap_style = style;
                if matches!(wrap_style.width, aura_core::Val::Auto) {
                    wrap_style.width = match eff_w_val {
                        aura_core::Val::Auto => aura_core::Val::Px(
                            w_px
                                + match wrap_style.padding.left { aura_core::Val::Px(v) => v, _ => 0.0 }
                                + match wrap_style.padding.right { aura_core::Val::Px(v) => v, _ => 0.0 },
                        ),
                        other => other,
                    };
                }
                if matches!(wrap_style.height, aura_core::Val::Auto) {
                    wrap_style.height = match eff_h_val {
                        aura_core::Val::Auto => aura_core::Val::Px(
                            h_px
                                + match wrap_style.padding.top { aura_core::Val::Px(v) => v, _ => 0.0 }
                                + match wrap_style.padding.bottom { aura_core::Val::Px(v) => v, _ => 0.0 },
                        ),
                        other => other,
                    };
                }
                wrap_style.flex_shrink = 0.0;
                Element::div(wrap_style, None, vec![img_el])
            } else {
                let mut img_style = style;
                img_style.width = layout_w.unwrap_or(eff_w_val);
                img_style.height = layout_h.unwrap_or(eff_h_val);
                Element::Image(ImageProps {
                    key,
                    rgba: Arc::new(rgba),
                    width: rw,
                    height: rh,
                    style: img_style,
                })
            }
        } else {
            Element::Fragment(Vec::new())
        }
    }

    fn serialize_svg_children<'js>(&self, obj: &Object<'js>, out: &mut String) {
        let Ok(children_val) = obj.get::<_, Value<'js>>("children") else {
            return;
        };
        if let Some(s) = val_to_str(&children_val) {
            out.push_str(&escape_xml_text(&s));
            return;
        }
        let Some(arr) = children_val.as_object() else {
            return;
        };
        // Handle single-child VNode object (not an array)
        if !arr.is_array() {
            self.serialize_svg_node(arr, out);
            return;
        }
        let len = arr_len(arr);
        for i in 0..len {
            let Ok(child_val) = arr_get(arr, i) else { continue };
            if let Some(s) = val_to_str(&child_val) {
                out.push_str(&escape_xml_text(&s));
                continue;
            }
            let Some(child) = child_val.as_object() else { continue };
            self.serialize_svg_node(child, out);
        }
    }

    fn serialize_svg_node<'js>(&self, child: &Object<'js>, out: &mut String) {
        let ctag = get_str(child, "type").unwrap_or_default();
        if ctag == "__fragment__" {
            self.serialize_svg_children(child, out);
            return;
        }
        if ctag == "__text__" {
            if let Some(txt) = get_str(child, "text") {
                out.push_str(&escape_xml_text(&txt));
            }
            return;
        }
        if ctag.is_empty() {
            return;
        }
        out.push('<');
        out.push_str(&ctag);
        if let Some(cprops) = child
            .get::<_, Value<'js>>("props")
            .ok()
            .and_then(|v| v.into_object())
        {
            for k in cprops.keys::<String>().flatten() {
                if k == "children" || k == "key" || k.starts_with("__") {
                    continue;
                }
                if let Ok(pv) = cprops.get::<_, Value<'js>>(k.as_str()) {
                    if k == "style" {
                        if let Some(style_obj) = pv.as_object() {
                            let mut style_str = String::new();
                            for sk in style_obj.keys::<String>().flatten() {
                                if let Ok(sv) = style_obj.get::<_, Value<'js>>(sk.as_str()) {
                                    let sval = if let Some(s) = val_to_str(&sv) {
                                        s
                                    } else if let Some(n) = val_to_f64(&sv) {
                                        n.to_string()
                                    } else {
                                        continue;
                                    };
                                    let resolved = self.stylesheet.resolve_value(&sval);
                                    style_str.push_str(&camel_to_kebab(&sk));
                                    style_str.push(':');
                                    style_str.push_str(&resolved);
                                    style_str.push(';');
                                }
                            }
                            if !style_str.is_empty() {
                                out.push_str(" style=\"");
                                out.push_str(&escape_xml_attr(&style_str));
                                out.push('"');
                            }
                        }
                        continue;
                    }
                    let val_s = if let Some(s) = val_to_str(&pv) {
                        s
                    } else if let Some(n) = val_to_f64(&pv) {
                        n.to_string()
                    } else {
                        continue;
                    };
                    let resolved = self.stylesheet.resolve_value(&val_s);
                    let attr_name = svg_attr_name(&k);
                    out.push(' ');
                    out.push_str(&attr_name);
                    out.push_str("=\"");
                    out.push_str(&escape_xml_attr(&resolved));
                    out.push('"');
                }
            }
        }
        let mut child_out = String::new();
        self.serialize_svg_children(child, &mut child_out);
        if child_out.is_empty() {
            out.push_str("/>");
        } else {
            out.push('>');
            out.push_str(&child_out);
            out.push_str("</");
            out.push_str(&ctag);
            out.push('>');
        }
    }
}

fn svg_attr_name(ks: &str) -> std::borrow::Cow<'_, str> {
    match ks {
        "viewBox"
        | "preserveAspectRatio"
        | "gradientUnits"
        | "gradientTransform"
        | "patternUnits"
        | "patternTransform"
        | "patternContentUnits"
        | "clipPathUnits"
        | "maskUnits"
        | "maskContentUnits"
        | "spreadMethod"
        | "stdDeviation"
        | "baseFrequency"
        | "numOctaves"
        | "stitchTiles"
        | "tableValues"
        | "markerWidth"
        | "markerHeight"
        | "refX"
        | "refY"
        | "markerUnits"
        | "startOffset"
        | "primitiveUnits"
        | "filterUnits"
        | "pathLength" => std::borrow::Cow::Borrowed(ks),
        "xlinkHref" => std::borrow::Cow::Borrowed("href"),
        _ => std::borrow::Cow::Owned(camel_to_kebab(ks)),
    }
}

fn escape_xml_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

fn escape_xml_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub(crate) fn camel_to_kebab(s: &str) -> String {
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

pub(crate) fn parse_flat_json_str_map(json: &str) -> Option<std::collections::HashMap<String, String>> {
    let inner = json.trim().strip_prefix('{')?.strip_suffix('}')?.trim();
    if inner.is_empty() {
        return None;
    }
    let mut map = std::collections::HashMap::new();
    let mut rest = inner;
    while let Some(k_start) = rest.find('"') {
        let after_k = &rest[k_start + 1..];
        let k_end = after_k.find('"')?;
        let key = &after_k[..k_end];
        let after_colon = after_k[k_end + 1..].trim_start().strip_prefix(':')?;
        let v_start = after_colon.find('"')?;
        let after_v = &after_colon[v_start + 1..];
        let v_end = after_v.find('"')?;
        let val = &after_v[..v_end];
        map.insert(key.to_string(), val.to_string());
        rest = &after_v[v_end + 1..];
    }
    Some(map)
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
