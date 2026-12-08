//! Phase 3: Pure React DOM compatibility layer for migrating React/Tauri apps to Ract without WebView.

use std::cell::RefCell;
use std::rc::Rc;

use aura_core::{runner::run_app_with_viewport, Element, WindowConfig};
pub use ract_js::{JsEngine, NativeValue};

pub fn create_react_engine(css_source: &str, js_source: &str) -> Result<Rc<RefCell<JsEngine>>, String> {
    create_react_engine_with_filename(css_source, js_source, "app.js")
}

pub fn create_react_engine_with_filename(
    css_source: &str,
    source: &str,
    filename: &str,
) -> Result<Rc<RefCell<JsEngine>>, String> {
    let config = WindowConfig::default();
    create_engine_with_setup(css_source, source, filename, &config, |_| Ok(()))
}

fn cache_dir(sub: &str) -> std::path::PathBuf {
    std::env::var_os("RACT_CACHE_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|p| std::path::PathBuf::from(p).join("ract").join(sub))
        })
        .unwrap_or_else(|| std::env::temp_dir().join(format!("ract-{sub}")))
}

fn bytecode_cache_path(source: &str, filename: &str) -> Option<std::path::PathBuf> {
    if source.len() < 64 * 1024
        || std::env::var_os("RACT_BYTECODE_CACHE").is_some_and(|v| v == "0")
    {
        return None;
    }
    let h = ract_js::fnv1a64(source.as_bytes());
    let stem: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    Some(cache_dir("bytecode-cache").join(format!("{h:016x}_{stem}.qbc")))
}

fn css_cache_path(css_source: &str) -> Option<std::path::PathBuf> {
    if css_source.len() < 16 * 1024 || std::env::var_os("RACT_CSS_CACHE").is_some_and(|v| v == "0") {
        return None;
    }
    let h = ract_js::fnv1a64(css_source.as_bytes());
    Some(cache_dir("css-cache").join(format!("{h:016x}.rcss")))
}

#[cfg(test)]
fn create_engine(
    css_source: &str,
    source: &str,
    filename: &str,
    config: &WindowConfig,
) -> Result<Rc<RefCell<JsEngine>>, String> {
    create_engine_with_setup(css_source, source, filename, config, |_| Ok(()))
}

fn create_engine_with_setup(
    css_source: &str,
    source: &str,
    filename: &str,
    config: &WindowConfig,
    setup: impl FnOnce(&mut JsEngine) -> Result<(), String>,
) -> Result<Rc<RefCell<JsEngine>>, String> {
    let css_cache = css_cache_path(css_source);
    let (mut engine, css_hit) = JsEngine::new_with_css_cache(css_source, css_cache.as_deref())?;
    // The runner's CSS is applied already, so a link naming the same bytes must not inject it again.
    engine.ctx.with(|qctx| ract_js::web_apis::set_base_css_hash(&qctx, ract_js::fnv1a64(css_source.as_bytes())));
    engine.eval_script(include_str!("dom_shim.js"))?;
    // Before setup and the app script, so the first geometry read already sees the window's size.
    engine.set_viewport(f64::from(config.width), f64::from(config.height), 1.0)?;
    setup(&mut engine)?;
    let debug = std::env::var_os("RACT_DEBUG").is_some();
    if debug {
        eprintln!(
            "[RACT_DEBUG][SCRIPT_START] {filename} ({} bytes, css_cache={})",
            source.len(),
            if css_hit { "HIT" } else { "MISS" }
        );
    }
    let cache_path = bytecode_cache_path(source, filename);
    let hit = engine.eval_source_cached(source, filename, cache_path.as_deref())?;
    if debug {
        eprintln!(
            "[RACT_DEBUG][SCRIPT_READY] {filename} (bytecode_cache={})",
            if hit { "HIT" } else { "MISS" }
        );
    }
    Ok(Rc::new(RefCell::new(engine)))
}

fn compact_heap() {
    #[cfg(windows)]
    {
        extern "C" {
            fn _heapmin() -> i32;
        }
        unsafe {
            _heapmin();
        }
    }
}

fn load_font_face_bytes(src: &str) -> Option<Vec<u8>> {
    if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
        return None;
    }
    let rel = src.split(['?', '#']).next().unwrap_or("").trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(base) = std::env::var("RACT_PUBLIC_DIR") {
        let bp = std::path::PathBuf::from(base);
        if let Some(parent) = bp.parent() {
            roots.push(parent.join("dist-ract"));
            roots.push(parent.join("dist"));
            roots.push(parent.join("public"));
        }
        roots.push(bp.join("dist-ract"));
        roots.push(bp.join("dist"));
        roots.push(bp.join("public"));
        roots.push(bp);
    }
    for arg in std::env::args().skip(1).take(2) {
        if let Ok(canon) = std::fs::canonicalize(arg) {
            if let Some(dir) = canon.parent() {
                roots.push(dir.to_path_buf());
            }
        }
    }
    for root in roots {
        let p = root.join(rel);
        if let Ok(bytes) = std::fs::read(&p) {
            return Some(bytes);
        }
    }
    None
}

pub fn run_react_app(config: WindowConfig, css_source: &str, js_source: &str) -> Result<(), String> {
    run_react_tsx_app(config, css_source, js_source, "app.js")
}

pub fn run_react_app_owned(
    config: WindowConfig,
    css_source: String,
    js_source: String,
) -> Result<(), String> {
    run_react_tsx_app_owned(config, css_source, js_source, "app.js")
}

pub fn run_react_app_with_setup(
    config: WindowConfig,
    css_source: String,
    js_source: String,
    setup: impl FnOnce(&mut JsEngine) -> Result<(), String>,
) -> Result<(), String> {
    run_react_tsx_app_with_setup(config, css_source, js_source, "app.js", setup)
}

pub fn run_react_tsx_app(
    config: WindowConfig,
    css_source: &str,
    source: &str,
    filename: &str,
) -> Result<(), String> {
    let engine_rc = create_engine_with_setup(css_source, source, filename, &config, |_| Ok(()))?;
    run_engine_loop(config, engine_rc)
}

pub fn run_react_tsx_app_owned(
    config: WindowConfig,
    css_source: String,
    source: String,
    filename: &str,
) -> Result<(), String> {
    run_react_tsx_app_with_setup(config, css_source, source, filename, |_| Ok(()))
}

pub fn run_react_tsx_app_with_setup(
    config: WindowConfig,
    css_source: String,
    source: String,
    filename: &str,
    setup: impl FnOnce(&mut JsEngine) -> Result<(), String>,
) -> Result<(), String> {
    let engine_rc = create_engine_with_setup(&css_source, &source, filename, &config, setup)?;
    drop(css_source);
    drop(source);
    compact_heap();
    run_engine_loop(config, engine_rc)
}

fn run_engine_loop(
    mut config: WindowConfig,
    engine_rc: Rc<RefCell<JsEngine>>,
) -> Result<(), String> {
    {
        let eng = engine_rc.borrow();
        let mut seen_fonts = std::collections::HashSet::new();
        let mut seen_faces = std::collections::HashSet::new();
        for ff in &eng.stylesheet().font_faces {
            if !seen_fonts.insert(ff.src.clone()) {
                continue;
            }
            let stem = ff.src.rsplit_once('.').map(|(s, _)| s).unwrap_or(&ff.src);
            let face_key = (ff.family.to_lowercase(), stem.to_string());
            if seen_faces.contains(&face_key) && !ff.src.ends_with(".woff2") {
                continue;
            }
            if let Some(bytes) = load_font_face_bytes(&ff.src) {
                seen_faces.insert(face_key);
                if std::env::var_os("RACT_DEBUG").is_some() {
                    eprintln!(
                        "[RACT_DEBUG][FONT] @font-face '{}' loaded {} bytes from {}",
                        ff.family,
                        bytes.len(),
                        ff.src
                    );
                }
                config.custom_fonts.push(bytes);
            } else if std::env::var_os("RACT_DEBUG").is_some() {
                eprintln!("[RACT_DEBUG][FONT] @font-face '{}' NOT found: {}", ff.family, ff.src);
            }
        }
        if config.sans_serif_family.is_none() {
            config.sans_serif_family = eng.stylesheet().primary_font_family.clone();
        }
    }
    let tick_eng = Rc::clone(&engine_rc);
    let measure_eng = Rc::clone(&engine_rc);

    let mut viewport = (f64::from(config.width), f64::from(config.height), 1.0);
    let mut cached_element: Option<Element> = None;
    run_app_with_viewport(
        config,
        move || tick_eng.borrow_mut().tick(),
        move |_cx, width, height, scale| {
            let eng = Rc::clone(&engine_rc);
            let mut borrowed = eng.borrow_mut();
            let vp_changed = viewport != (width, height, scale);
            if vp_changed {
                viewport = (width, height, scale);
                if let Err(err) = borrowed.set_viewport(width, height, scale) {
                    eprintln!("Ract viewport error: {err}");
                }
            }
            if !vp_changed && !borrowed.is_dirty() {
                if let Some(ref cached) = cached_element {
                    return cached.clone();
                }
            }
            let el = borrowed
                .render_element(&engine_rc)
                .unwrap_or_else(|err| {
                    eprintln!("Ract DOM render error: {err}");
                    Element::Fragment(Vec::new())
                });
            cached_element = Some(el.clone());
            el
        },
        // The window's measure and scroll offsets serve synchronous layouts. They are set before the first frame.
        move |measure, scroll| {
            let mut eng = measure_eng.borrow_mut();
            eng.set_text_measurer(measure);
            eng.set_scroll_offsets(scroll);
        },
    )
}

#[cfg(test)]
mod tests;
