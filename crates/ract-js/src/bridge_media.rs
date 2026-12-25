//! Data-URI and remote image loading, SVG rasterization, and JS object/string helpers.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use aura_core::{decode_image_bytes, rasterize_svg, AssetFile, ClickHandler, Element, ImageProps, Style};
use rquickjs::function::IntoArgs;
use rquickjs::{Ctx, Function, JsLifetime, Object, Result as QjsResult, TypedArray, Value};

use crate::bridge::RenderState;
use crate::qjs::{arr_get, arr_len, format_error, get_str, throw_err, throw_type, val_to_f64, val_to_str};
use crate::wake::Waker;

impl RenderState {
    /// `mount` is the element's mount id (0 for none), which `remote_image` asks to load a missing image. A background
    /// draws at the bitmap size itself (paint_background), so an SVG keeps its intrinsic size.
    pub(crate) fn background_image(&self, ctx: &Ctx<'_>, src: &str, style: &Style, mount: u32) -> Option<ImageProps> {
        // A public file first, as an <img> does: it decodes once, and nothing is fetched for it.
        let local = self.public_dir.as_deref().and_then(|base| public_file(src, base)).is_some();
        let mut image = if src.starts_with("data:") {
            data_image(ctx, src, None)?
        } else if local {
            // A public file that fails to decode stays empty; it is never fetched.
            public_file_image(ctx, src, None, self.public_dir.as_deref())?
        } else {
            remote_image(ctx, src, None, mount)?
        };
        image.style = style.clone();
        Some(image)
    }

    /// The element for an `<img>` or a video poster: a `data:` image from the LRU, a public file, or a remote one from
    /// the cache. `on_click` goes on the image, so a click on the bitmap reaches the element's handler.
    pub(crate) fn image_element(
        &self,
        ctx: &Ctx<'_>,
        src: &str,
        style: &Style,
        on_click: Option<ClickHandler>,
        mount: u32,
    ) -> Option<Element> {
        let image = if src.starts_with("data:") {
            data_image(ctx, src, Some(data_target(style)))
        } else {
            public_file_image(ctx, src, Some(data_target(style)), self.public_dir.as_deref()).or_else(|| remote_image(ctx, src, drawn_size(style), mount))
        }?;
        Some(Element::Image(ImageProps { style: style.clone(), on_click, ..image }))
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
                // The box sizes a percentage. The bitmap takes the attribute's size, and the viewport's share without one.
                aura_core::Val::Percent(pct) if pct > 0.0 => {
                    (p_val.map_or_else(|| (vp_px * pct / 100.0).max(16.0), |pv| pv.clamp(1.0, 4096.0)), None)
                }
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
        let (mut h_px, layout_h) = resolve_dim(eff_h_val, prop_h, w_px * (vb_h / vb_w), 800.0);
        // With no size of its own the bitmap keeps the viewBox's shape, so the icon is not stretched into its box.
        if prop_h.is_none() && matches!(eff_h_val, aura_core::Val::Percent(_)) {
            h_px = w_px * (vb_h / vb_w);
        }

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
        // The stroke is the icon's outline: a `stroke` prop sets it, and an icon with no fill anywhere is drawn as an outline
        // in the text colour. An icon whose paths paint themselves has none, as in a browser, so its paths are not thickened.
        let root_stroke = match props.and_then(|p| get_str(p, "stroke")) {
            Some(v) if v.trim().eq_ignore_ascii_case("currentcolor") => stroke_hex.clone(),
            Some(v) => self.stylesheet.resolve_value(&v),
            None if root_fill == "none" && !paints_own_fill(&body) => stroke_hex.clone(),
            None => "none".to_string(),
        };
        // `color` is what currentColor resolves to, so a fill of currentColor takes the text colour.
        let svg_xml = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{svg_w}" height="{svg_h}" viewBox="{view_box}"{preserve_aspect} color="{stroke_hex}" fill="{}" stroke="{}" stroke-width="{stroke_w}" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#,
            escape_xml_attr(&root_fill),
            escape_xml_attr(&root_stroke)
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
                    on_click: None,
                    file: None,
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
                    on_click: None,
                    file: None,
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

/// Whether an icon's serialized children paint a fill of their own. A browser draws no outline for such an icon, so the
/// root's outline fallback must not be drawn over it.
/// shortcut: a fill set only in a child's style attribute is not seen, upgrade when an icon paints that way.
fn paints_own_fill(body: &str) -> bool {
    body.split(" fill=\"").skip(1).any(|rest| rest.split('"').next().is_some_and(|v| v != "none"))
}

#[cfg(test)]
mod tests {
    use super::paints_own_fill;

    #[test]
    fn a_child_fill_stops_the_outline_fallback() {
        // Cinny's folds icons: the root has fill="none" and each path paints itself with currentColor.
        assert!(paints_own_fill(r#"<path fill-rule="evenodd" d="M1 1" fill="currentColor"/>"#));
        // An outline icon's paths leave the fill to the root, so the outline fallback still applies.
        assert!(!paints_own_fill(r#"<path d="M1 1"/><path fill="none" d="M2 2"/>"#));
    }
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

pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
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

// Remote images. web_apis.js decides when a URL is fetched and which element hears about it. This file holds the
// bitmaps: fetched bytes decode on a worker thread and settle in JsEngine::tick, and the cache keeps them under a cap.

/// Per-engine remote image state. It is the runtime's userdata, so natives and renders both reach it.
pub(crate) struct ImageState(RefCell<ImageCache>);

unsafe impl<'js> JsLifetime<'js> for ImageState {
    type Changed<'to> = ImageState;
}

const IMAGE_CACHE_DEFAULT_BYTES: usize = 64 * 1024 * 1024;

/// A fetch that finished on a worker thread. `decoded` is None when the fetch or the decode failed.
struct ImageReply {
    url: String,
    decoded: Option<Decoded>,
}

struct Decoded {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    /// The SVG source, kept so the image can be rasterized again at the size it is drawn at.
    svg: Option<String>,
    /// The public file the bitmap decodes, for a raster image in the app's folder (see `aura_render::AssetFile`).
    file: Option<AssetFile>,
}

struct Entry {
    /// The intrinsic bitmap.
    image: ImageProps,
    /// The SVG source, when the image is an SVG.
    svg: Option<Arc<str>>,
    /// The SVG rasterized at its last drawn size, as (width, height) in pixels.
    sized: Option<((u32, u32), ImageProps)>,
    stamp: u64,
    /// The frame that last drew this entry.
    used: u64,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.image.rgba.len() + self.sized.as_ref().map_or(0, |(_, s)| s.rgba.len())
    }
}

struct ImageCache {
    queue: Arc<Mutex<Vec<ImageReply>>>,
    entries: HashMap<String, Entry>,
    /// Entry URLs by last-use stamp, oldest first.
    order: BTreeMap<u64, String>,
    stamp: u64,
    /// Advanced by `begin_frame` at the start of each render.
    frame: u64,
    total: usize,
    cap: usize,
    /// Set by web_apis.js when it has loader events to deliver. `tick_images` delivers them.
    flush: bool,
    /// Keys of sources that failed to decode, so they are not decoded again until their key changes.
    // shortcut: this set is not bounded (one short key per broken source); upgrade by evicting it with the LRU if broken sources pile up.
    failed: HashSet<String>,
    /// The engine's public directory: RACT_PUBLIC_DIR at startup, then as of each frame (begin_frame). The loader's size
    /// query reads it, so a public file resolves before the first frame too.
    public_dir: Option<std::path::PathBuf>,
}

impl ImageCache {
    fn new() -> Self {
        let cap = std::env::var("RACT_IMAGE_CACHE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|mb| *mb > 0)
            .map_or(IMAGE_CACHE_DEFAULT_BYTES, |mb| mb * 1024 * 1024);
        Self {
            queue: Arc::new(Mutex::new(Vec::new())),
            entries: HashMap::new(),
            order: BTreeMap::new(),
            stamp: 0,
            frame: 0,
            total: 0,
            cap,
            flush: false,
            failed: HashSet::new(),
            // shortcut: not covered by a test, since one would set the process env that the service worker tests read; upgrade by testing it in its own process.
            public_dir: std::env::var("RACT_PUBLIC_DIR").ok().map(std::path::PathBuf::from),
        }
    }

    fn next_stamp(&mut self) -> u64 {
        self.stamp += 1;
        self.stamp
    }

    /// Whether `url` failed to decode, so it is not decoded again until its key changes.
    fn is_failed(&self, url: &str) -> bool {
        self.failed.contains(cache_key(url).as_ref())
    }

    fn fail(&mut self, url: &str) {
        self.failed.insert(cache_key(url).into_owned());
    }

    /// The cached bitmap for `url`, marked as drawn in this frame. An SVG with a `target` size is rasterized at it,
    /// once per size, so it stays sharp at the size it is drawn.
    fn get(&mut self, url: &str, target: Option<(u32, u32)>) -> Option<ImageProps> {
        let key = cache_key(url);
        let stamp = self.next_stamp();
        let frame = self.frame;
        let entry = self.entries.get_mut(key.as_ref())?;
        let old = std::mem::replace(&mut entry.stamp, stamp);
        entry.used = frame;
        self.order.remove(&old);
        self.order.insert(stamp, key.to_string());
        if let (Some(svg), Some((w, h))) = (&entry.svg, target) {
            if entry.sized.as_ref().map(|(size, _)| *size) != Some((w, h)) {
                let fresh = aura_core::rasterize_svg(svg, w, h).map(|(rw, rh, rgba)| {
                    let image = ImageProps { key: image_key(&key, Some((w, h))), rgba: Arc::new(rgba), width: rw, height: rh, style: Style::default(), on_click: None, file: None };
                    ((w, h), image)
                });
                let before = entry.sized.as_ref().map_or(0, |(_, s)| s.rgba.len());
                let after = fresh.as_ref().map_or(0, |(_, s)| s.rgba.len());
                self.total = self.total + after - before;
                entry.sized = fresh;
            }
        }
        match (&entry.sized, target) {
            (Some((_, sized)), Some(_)) => Some(sized.clone()),
            _ => Some(entry.image.clone()),
        }
    }

    /// Stores a finished fetch and returns the bitmap's size, or None when the fetch failed.
    fn settle(&mut self, url: String, decoded: Option<Decoded>) -> Option<(u32, u32)> {
        let Decoded { width, height, rgba, svg, file } = decoded?;
        let key = cache_key(&url).into_owned();
        if let Some(old) = self.entries.remove(&key) {
            self.order.remove(&old.stamp);
            self.total -= old.bytes();
        }
        let stamp = self.next_stamp();
        // Stamped with the current frame, so the bitmap survives until the frame that draws it.
        let entry = Entry {
            image: ImageProps { key: image_key(&key, None), rgba: Arc::new(rgba), width, height, style: Style::default(), on_click: None, file: file.map(Arc::new) },
            svg: svg.map(Arc::from),
            sized: None,
            stamp,
            used: self.frame,
        };
        self.total += entry.bytes();
        self.order.insert(stamp, key.clone());
        self.entries.insert(key, entry);
        self.evict();
        Some((width, height))
    }

    /// Drops least recently used entries until the total fits the cap. An entry drawn in the current frame is never
    /// dropped, so a cap smaller than the frame's images goes over instead of reloading them every frame.
    fn evict(&mut self) {
        let mut total = self.total;
        let mut victims = Vec::new();
        for (stamp, url) in &self.order {
            if total <= self.cap {
                break;
            }
            let Some(entry) = self.entries.get(url) else { continue };
            if entry.used == self.frame {
                continue;
            }
            total -= entry.bytes();
            victims.push((*stamp, url.clone()));
        }
        for (stamp, url) in victims {
            self.order.remove(&stamp);
            if let Some(entry) = self.entries.remove(&url) {
                self.total -= entry.bytes();
            }
        }
    }
}

/// The cache key for a URL. A data: URI can be megabytes, so it is keyed by a hash of it and its length. The hash is
/// recomputed per lookup: a 1 MB URI hashes in 0.13 ms (median, optimized build, DefaultHasher). A memo keyed by string
/// pointer would be unsafe (freed memory is reused) and would not hit anyway, since each render builds the string from JS.
fn cache_key(url: &str) -> std::borrow::Cow<'_, str> {
    if !url.starts_with("data:") {
        return std::borrow::Cow::Borrowed(url);
    }
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    std::borrow::Cow::Owned(format!("data:{:016x}:{}", hasher.finish(), url.len()))
}

#[cfg(test)]
thread_local! {
    /// Decodes on this thread (data: URIs and public files). A test reads it to check that a cached image is not decoded again.
    pub(crate) static DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_decode() {
    DECODES.with(|count| count.set(count.get() + 1));
}

/// Decodes a `data:` image. An SVG keeps its source, so the cache can rasterize it again at the size it is drawn at.
fn decode_data_uri(src: &str) -> Option<Decoded> {
    #[cfg(test)]
    note_decode();
    if let Some(rest) = src.strip_prefix("data:image/svg+xml") {
        let svg = match rest.split_once("base64,") {
            Some((_, b64)) => String::from_utf8(decode_base64(b64)?).ok()?,
            None => percent_decode_utf8(rest.split_once(',')?.1),
        };
        let (width, height, rgba) = aura_core::rasterize_svg_intrinsic(&svg)?;
        return Some(Decoded { width, height, rgba, svg: Some(svg), file: None });
    }
    let (_, b64) = src.split_once("base64,")?;
    let (width, height, rgba) = decode_image_bytes(&decode_base64(b64)?)?;
    Some(Decoded { width, height, rgba, svg: None, file: None })
}

/// The renderer's cache key for a bitmap: its URL, plus the size an SVG was rasterized at.
fn image_key(url: &str, size: Option<(u32, u32)>) -> u64 {
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    size.hash(&mut hasher);
    hasher.finish()
}

fn with_images<R>(ctx: &Ctx<'_>, f: impl FnOnce(&mut ImageCache) -> R) -> R {
    let state = ctx.userdata::<ImageState>().expect("bridge_media::install stores the image state before any native runs");
    let mut cache = state.0.borrow_mut();
    f(&mut cache)
}

/// Stores the per-engine image state and registers the natives that the loader in web_apis.js calls.
pub(crate) fn install(ctx: &Ctx<'_>) -> Result<(), String> {
    ctx.store_userdata(ImageState(RefCell::new(ImageCache::new())))
        .map_err(|_| "image state could not be stored".to_string())?;
    let globals = ctx.globals();
    let natives = [
        ("__ract_image_bytes", Function::new(ctx.clone(), native_image_bytes)),
        ("__ract_image_failed", Function::new(ctx.clone(), native_image_failed)),
        ("__ract_image_size", Function::new(ctx.clone(), native_image_size)),
        ("__ract_image_request_flush", Function::new(ctx.clone(), native_request_flush)),
    ];
    for (name, func) in natives {
        let func = func.map_err(|e| format_error(ctx, e))?;
        globals.set(name, func).map_err(|e| format_error(ctx, e))?;
    }
    Ok(())
}

/// `__ract_image_bytes(url, contentType, bytes)`: decodes on a worker thread. `tick_images` settles `url` later.
fn native_image_bytes<'js>(ctx: Ctx<'js>, url: String, content_type: String, bytes: Value<'js>) -> QjsResult<()> {
    let ta = TypedArray::<u8>::from_value(bytes).map_err(|_| throw_type(&ctx, "image bytes must be a Uint8Array"))?;
    let data = unsafe { ta.as_bytes() }
        .ok_or_else(|| throw_err(&ctx, "Detached Uint8Array"))?
        .to_vec();
    let queue = with_images(&ctx, |c| Arc::clone(&c.queue));
    let waker = Waker::here();
    std::thread::spawn(move || {
        let decoded = decode_remote_image(&data, &content_type);
        push_reply(&queue, ImageReply { url, decoded });
        waker.wake();
    });
    Ok(())
}

/// `__ract_image_failed(url)`: the fetch failed, or answered with an error status.
fn native_image_failed<'js>(ctx: Ctx<'js>, url: String) {
    let queue = with_images(&ctx, |c| Arc::clone(&c.queue));
    push_reply(&queue, ImageReply { url, decoded: None });
}

/// `__ract_image_size(url)`: `[width, height]` when the bitmap is cached, else undefined. A data: URL and a public file
/// decode here, since neither needs a fetch. A public file that does not decode gives `[]`, so the loader fires its
/// error now instead of fetching a file that would fail the same way.
fn native_image_size<'js>(ctx: Ctx<'js>, url: String) -> Option<Vec<u32>> {
    if let Some(image) = with_images(&ctx, |c| c.get(&url, None)) {
        return Some(vec![image.width, image.height]);
    }
    if url.starts_with("data:") {
        let image = load_cached(&ctx, &url, None, || decode_data_uri(&url))?;
        return Some(vec![image.width, image.height]);
    }
    let base = with_images(&ctx, |c| c.public_dir.clone())?;
    let (key, path, svg, rel) = public_file(&url, &base)?;
    let loaded = load_cached(&ctx, &key, None, || decode_public_file(&std::fs::read(&path).ok()?, svg, &rel));
    Some(loaded.map_or(Vec::new(), |image| vec![image.width, image.height]))
}

/// `__ract_image_request_flush()`: web_apis.js has loader events to deliver, so the next tick delivers them.
fn native_request_flush<'js>(ctx: Ctx<'js>) {
    with_images(&ctx, |c| c.flush = true);
}

fn push_reply(queue: &Mutex<Vec<ImageReply>>, reply: ImageReply) {
    if let Ok(mut q) = queue.lock() {
        q.push(reply);
    }
}

/// Whether `tick_images` has something to do.
pub(crate) fn images_waiting(ctx: &Ctx<'_>) -> bool {
    with_images(ctx, |c| c.flush || c.queue.lock().is_ok_and(|queue| !queue.is_empty()))
}

/// Settles the loads that finished since the last tick and delivers the events web_apis.js queued. JsEngine::tick
/// calls it, so nothing loads on a timer and an idle engine makes no JS calls here. Returns true when a bitmap
/// settled, which marks the frame dirty.
pub(crate) fn tick_images(ctx: &Ctx<'_>) -> bool {
    let replies = with_images(ctx, |c| match c.queue.lock() {
        Ok(mut queue) => std::mem::take(&mut *queue),
        Err(_) => Vec::new(),
    });
    let mut settled = false;
    for ImageReply { url, decoded } in replies {
        if crate::limits::stopped(ctx) {
            break;
        }
        // The cache borrow ends before the hook runs, since the hook may call back into these natives.
        let size = with_images(ctx, |c| c.settle(url.clone(), decoded));
        settled |= size.is_some();
        let (width, height) = size.unwrap_or((0, 0));
        call_image_hook(ctx, "__ract_image_settled", (url, size.is_some(), width, height));
    }
    // Hooks above can queue events, so the flag is read after them.
    if with_images(ctx, |c| std::mem::take(&mut c.flush)) && !crate::limits::stopped(ctx) {
        call_image_hook(ctx, "__ract_image_flush", ());
    }
    if settled {
        let _ = ctx.globals().set("__ract_dirty", true);
    }
    settled
}

/// Starts a render frame. Images the render draws are stamped with its number, so they survive eviction in the
/// tick that follows. `public_dir` is the engine's public directory; commit's size query runs during this frame.
pub(crate) fn begin_frame(ctx: &Ctx<'_>, public_dir: Option<&std::path::Path>) {
    with_images(ctx, |c| {
        c.frame += 1;
        if c.public_dir.as_deref() != public_dir {
            c.public_dir = public_dir.map(std::path::Path::to_path_buf);
        }
    });
}

/// Decodes a fetched image. SVG is recognized by its content-type or a leading `<svg`, as browsers sniff it.
fn decode_remote_image(bytes: &[u8], content_type: &str) -> Option<Decoded> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]);
    if content_type.contains("svg") || head.trim_start().starts_with("<svg") {
        let source = String::from_utf8_lossy(bytes).into_owned();
        let (width, height, rgba) = aura_core::rasterize_svg_intrinsic(&source)?;
        return Some(Decoded { width, height, rgba, svg: Some(source), file: None });
    }
    let (width, height, rgba) = decode_image_bytes(bytes)?;
    Some(Decoded { width, height, rgba, svg: None, file: None })
}

/// The pixel size an element draws at. An SVG is rasterized at twice that, as the data-URI path does. None when the
/// box is not a fixed pixel size, so the SVG keeps its intrinsic bitmap.
// shortcut: an SVG in a box sized by layout (percent, auto, or flex) draws at its intrinsic size; upgrade by sizing from the laid-out rect.
pub(crate) fn drawn_size(style: &Style) -> Option<(u32, u32)> {
    match (style.width, style.height) {
        (aura_core::Val::Px(w), aura_core::Val::Px(h)) => {
            Some(((w * 2.0).clamp(16.0, 512.0) as u32, (h * 2.0).clamp(16.0, 512.0) as u32))
        }
        _ => None,
    }
}

/// The pixel size an SVG rasterizes at: twice its box, clamped to 16..512, or 64 when the box is not in px.
fn data_target(style: &Style) -> (u32, u32) {
    match (style.width, style.height) {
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
    }
}

/// A `data:` image from the LRU, keyed by a hash of its URI. The first render or commit that needs it decodes it, and
/// later renders draw the cached bitmap. `target` is the size an SVG rasterizes at; None keeps its intrinsic size.
fn data_image(ctx: &Ctx<'_>, src: &str, target: Option<(u32, u32)>) -> Option<ImageProps> {
    load_cached(ctx, src, target, || decode_data_uri(src))
}

/// The cached bitmap for `key_src`, decoded by `decode` on a miss. A source that fails to decode is remembered under its
/// key and not tried again until the key changes: a data: URI never changes, and a file's key holds its mtime.
fn load_cached(
    ctx: &Ctx<'_>,
    key_src: &str,
    target: Option<(u32, u32)>,
    decode: impl FnOnce() -> Option<Decoded>,
) -> Option<ImageProps> {
    if let Some(image) = with_images(ctx, |c| c.get(key_src, target)) {
        return Some(image);
    }
    if with_images(ctx, |c| c.is_failed(key_src)) {
        return None;
    }
    match decode() {
        Some(decoded) => {
            with_images(ctx, |c| c.settle(key_src.to_owned(), Some(decoded)))?;
            with_images(ctx, |c| c.get(key_src, target))
        }
        None => {
            with_images(ctx, |c| c.fail(key_src));
            None
        }
    }
}

/// A relative `src` in the public directory, drawn at `target` pixels (None keeps the intrinsic size). See `public_file`.
fn public_file_image(ctx: &Ctx<'_>, src: &str, target: Option<(u32, u32)>, base: Option<&std::path::Path>) -> Option<ImageProps> {
    let (key, path, svg, rel) = public_file(src, base?)?;
    load_cached(ctx, &key, target, || decode_public_file(&std::fs::read(&path).ok()?, svg, &rel))
}

/// The file a relative `src` names in the public directory `base`, as (cache key, path, is an SVG), or None. The key holds
/// the path, mtime and size, so an edited file shows on the next render, and a render that hits the cache costs one stat.
// shortcut: the mtime check is one stat per public image per frame; upgrade to a check at most once a second if a profile shows it.
fn public_file(src: &str, base: &std::path::Path) -> Option<(String, std::path::PathBuf, bool, String)> {
    if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
        return None;
    }
    let rel = src.split('?').next().unwrap_or("").trim_start_matches('/');
    let candidates = [
        base.join(rel),
        base.join("public").join(rel),
        base.join("dist").join(rel),
        base.join("dist-ract").join(rel),
    ];
    let (path, meta) = candidates.iter().find_map(|p| std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| (p, m)))?;
    let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    // The path as joined, not canonical: base and rel are fixed for the process, and canonicalizing opens the file each frame.
    let key = format!("file:{}:{}:{}", path.display(), mtime, meta.len());
    Some((key, path.clone(), rel.ends_with(".svg"), rel.to_string()))
}

/// Decodes a public file's bytes. An SVG keeps its source, so the cache rasterizes it at the size it is drawn at.
fn decode_public_file(bytes: &[u8], svg: bool, rel: &str) -> Option<Decoded> {
    #[cfg(test)]
    note_decode();
    if svg {
        let xml = String::from_utf8(bytes.to_vec()).ok()?;
        let (width, height, rgba) = aura_core::rasterize_svg_intrinsic(&xml)?;
        return Some(Decoded { width, height, rgba, svg: Some(xml), file: None });
    }
    let (width, height, rgba) = decode_image_bytes(bytes)?;
    // The file is named only when its path stays inside the folder, so a client can read it from its own copy.
    // A backslash or a colon is read differently by each system, so a path with one is not named to a client.
    let inside = !rel.contains(['\\', ':']) && rel.split('/').all(|part| !part.is_empty() && part != "." && part != "..");
    let file = inside.then(|| AssetFile::of(rel.to_string(), bytes));
    Some(Decoded { width, height, rgba, svg: None, file })
}

/// Calls a global hook from web_apis.js. A runtime without the loader has no hooks, so a missing one is skipped.
fn call_image_hook<'js, A: IntoArgs<'js>>(ctx: &Ctx<'js>, name: &str, args: A) {
    if let Ok(func) = ctx.globals().get::<_, Function<'js>>(name) {
        if let Err(error) = func.call::<_, Value<'js>>(args) {
            eprintln!("[ract] {name} failed: {}", format_error(ctx, error));
        }
    }
}

/// The cached bitmap for a remote `src` (http, https, blob, or a relative URL that is not a local file), or None
/// until it loads. `target` is the drawn size in pixels, which an SVG is rasterized to. A miss asks `mount` (the
/// element's mount id, 0 for none) to load the image: web_apis.js decides, so a failed URL is not refetched per frame.
pub(crate) fn remote_image(ctx: &Ctx<'_>, src: &str, target: Option<(u32, u32)>, mount: u32) -> Option<ImageProps> {
    if src.starts_with("data:") {
        return None;
    }
    let found = with_images(ctx, |c| c.get(src, target));
    if found.is_none() && mount != 0 {
        call_image_hook(ctx, "__ract_image_miss", (mount, src.to_owned()));
    }
    found
}

#[cfg(test)]
pub(crate) fn image_cache_urls(ctx: &Ctx<'_>) -> Vec<String> {
    with_images(ctx, |c| c.order.values().cloned().collect())
}

#[cfg(test)]
pub(crate) fn set_image_cache_cap(ctx: &Ctx<'_>, bytes: usize) {
    with_images(ctx, |c| {
        c.cap = bytes;
        c.evict();
    });
}
