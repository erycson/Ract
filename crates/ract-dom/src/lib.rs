//! Phase 3: Pure React DOM compatibility layer for migrating React/Tauri apps to Ract without WebView.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use aura_core::{
    events::ScrollOffsets,
    runner::{run_app_with_viewport, FontFile, FontInbox},
    Element, HookContext, Style, TextMeasurer, WindowConfig,
};
pub use aura_core::depth::STACK_BYTES;
pub use ract_js::{on_turn, on_work, stop_with, Fault, JsEngine, JsLimits, NativeValue};

mod screen_tree;
pub mod session;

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

/// Byte budget of each cache directory: `RACT_CACHE_MAX_MB`, 512 MB by default.
fn cache_budget() -> u64 {
    std::env::var("RACT_CACHE_MAX_MB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(512) * 1024 * 1024
}

/// Marks a cache entry used (its mtime is the recency `prune_cache` orders by) and, when the entry was just written,
/// deletes the least recently used entries of its directory until the directory fits `budget`. The entry itself stays.
fn touch_and_prune(entry: &std::path::Path, written: bool, budget: u64) {
    if let Ok(file) = std::fs::File::options().write(true).open(entry) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
    let Some(dir) = entry.parent().filter(|_| written) else { return };
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = read
        .flatten()
        .filter(|e| e.path() != entry && matches!(e.path().extension().and_then(|x| x.to_str()), Some("qbc" | "rcss")))
        .filter_map(|e| e.metadata().ok().filter(|m| m.is_file()).map(|m| (m.modified().ok(), m.len(), e.path())))
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum::<u64>() + std::fs::metadata(entry).map_or(0, |m| m.len());
    files.sort_by_key(|f| f.0);
    for (_, len, path) in files {
        if total <= budget {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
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
    let viewport = (f64::from(config.width), f64::from(config.height), 1.0);
    build_engine(css_source, source, filename, viewport, None, JsLimits::default(), setup)
}

/// Builds an engine with the shim, the window's viewport and the app. `reloaded` is the session a reload handed
/// over, and the first engine has none, so it starts at the shim's default page.
fn build_engine(
    css_source: &str,
    source: &str,
    filename: &str,
    viewport: (f64, f64, f64),
    reloaded: Option<&str>,
    limits: JsLimits,
    setup: impl FnOnce(&mut JsEngine) -> Result<(), String>,
) -> Result<Rc<RefCell<JsEngine>>, String> {
    let css_cache = css_cache_path(css_source);
    let (mut engine, css_hit) =
        JsEngine::new_with_limits(css_source, css_cache.as_deref(), (viewport.0, viewport.1), limits)?;
    aura_core::perf::milestone("js_engine");
    // The runner's CSS is applied already, so a link naming the same bytes must not inject it again.
    engine.ctx.with(|qctx| ract_js::web_apis::set_base_css_hash(&qctx, ract_js::fnv1a64(css_source.as_bytes())));
    if let Some(state) = reloaded {
        engine
            .ctx
            .with(|qctx| ract_js::web_apis::seed_reload_state(&qctx, state))
            .map_err(|e| engine.fault().map_or(e, |fault| fault.message().to_string()))?;
    }
    let faulted = |engine: &JsEngine, error: String| engine.fault().map_or(error, |fault| fault.message().to_string());
    engine.eval_script(include_str!("dom_shim.js")).map_err(|e| faulted(&engine, e))?;
    // Before setup and the app script, so the first geometry read already sees the window's size.
    engine.set_viewport(viewport.0, viewport.1, viewport.2).map_err(|e| faulted(&engine, e))?;
    setup(&mut engine).map_err(|e| faulted(&engine, e))?;
    let debug = std::env::var_os("RACT_DEBUG").is_some();
    if debug {
        eprintln!(
            "[RACT_DEBUG][SCRIPT_START] {filename} ({} bytes, css_cache={})",
            source.len(),
            if css_hit { "HIT" } else { "MISS" }
        );
    }
    let cache_path = bytecode_cache_path(source, filename);
    let hit = engine.eval_source_cached(source, filename, cache_path.as_deref()).map_err(|e| faulted(&engine, e))?;
    // A limit passed in a timer or a promise job fails no call above.
    if let Some(fault) = engine.fault() {
        return Err(fault.message().to_string());
    }
    aura_core::perf::milestone("bundle_eval");
    let budget = cache_budget();
    for (path, written) in [(css_cache.as_deref(), !css_hit), (cache_path.as_deref(), !hit)] {
        if let Some(path) = path {
            touch_and_prune(path, written, budget);
        }
    }
    if debug {
        eprintln!(
            "[RACT_DEBUG][SCRIPT_READY] {filename} (bytecode_cache={})",
            if hit { "HIT" } else { "MISS" }
        );
    }
    Ok(Rc::new(RefCell::new(engine)))
}

/// The app as it was given: its CSS, its script and its setup. It is kept for the app's life, so a reload can
/// build the engine again.
struct AppSource {
    css: String,
    source: String,
    filename: String,
    limits: JsLimits,
    setup: Box<dyn Fn(&mut JsEngine) -> Result<(), String>>,
}

impl AppSource {
    fn build(&self, viewport: (f64, f64, f64), reloaded: Option<&str>) -> Result<Rc<RefCell<JsEngine>>, String> {
        build_engine(&self.css, &self.source, &self.filename, viewport, reloaded, self.limits, |engine| (self.setup)(engine))
    }
}

/// The running app. It holds the engine that is live now, and a reload swaps that engine for a new one. The
/// window's callbacks reach the engine through `current`, so they keep working across a reload.
struct AppHost {
    app: AppSource,
    engine: RefCell<Rc<RefCell<JsEngine>>>,
    /// The window's size and scale, as the live engine last saw them.
    viewport: Cell<(f64, f64, f64)>,
    /// The window's text measure, shared by every engine the app builds. Set once the window exists.
    measurer: RefCell<Option<Rc<RefCell<TextMeasurer>>>>,
    scroll: RefCell<Option<ScrollOffsets>>,
    /// The window's font inbox, where the fonts a render brings are handed to the window. Set with the measure.
    inbox: RefCell<Option<Rc<RefCell<FontInbox>>>>,
    /// The @font-face files offered so far, across every engine the app builds.
    faces: RefCell<FontFaceLoader>,
    /// Bumped by each reload, so the frame cache from the old engine is not reused.
    generation: Cell<u64>,
    /// The limit an engine passed while a reload built it.
    reload_fault: Cell<Option<Fault>>,
}

impl AppHost {
    fn start(app: AppSource, config: &WindowConfig) -> Result<Rc<Self>, String> {
        Self::start_at(app, (f64::from(config.width), f64::from(config.height), 1.0))
    }

    fn start_at(app: AppSource, viewport: (f64, f64, f64)) -> Result<Rc<Self>, String> {
        let engine = app.build(viewport, None)?;
        Ok(Rc::new(Self {
            app,
            engine: RefCell::new(engine),
            viewport: Cell::new(viewport),
            measurer: RefCell::new(None),
            scroll: RefCell::new(None),
            inbox: RefCell::new(None),
            faces: RefCell::new(FontFaceLoader::default()),
            generation: Cell::new(0),
            reload_fault: Cell::new(None),
        }))
    }

    fn current(&self) -> Rc<RefCell<JsEngine>> {
        Rc::clone(&self.engine.borrow())
    }

    /// The limit the app passed, if any. It runs nothing more then.
    fn fault(&self) -> Option<Fault> {
        self.reload_fault.get().or_else(|| self.current().borrow().fault())
    }

    /// Hands the window's text measure, scroll offsets and font inbox to the live engine. Called once, before the first frame.
    fn attach_window(&self, measure: TextMeasurer, scroll: ScrollOffsets, inbox: Rc<RefCell<FontInbox>>) {
        *self.measurer.borrow_mut() = Some(Rc::new(RefCell::new(measure)));
        *self.scroll.borrow_mut() = Some(scroll);
        *self.inbox.borrow_mut() = Some(inbox);
        self.apply_window(&self.current());
    }

    fn apply_window(&self, engine: &Rc<RefCell<JsEngine>>) {
        let mut eng = engine.borrow_mut();
        if let Some(shared) = self.measurer.borrow().as_ref() {
            eng.set_text_measurer(shared_measurer(shared));
        }
        if let Some(scroll) = self.scroll.borrow().as_ref() {
            eng.set_scroll_offsets(Rc::clone(scroll));
        }
    }

    /// Builds a new engine when the app's script asked for a reload. The new engine resumes the session the old one
    /// left, keeps the window's size and text measure, and replaces the old engine, which is dropped. Returns true
    /// when it did. Runs between frames, never inside a script call.
    fn reload_if_requested(&self) -> bool {
        if self.fault().is_some() {
            return false;
        }
        let Some(state) = pending_reload(&self.current()) else {
            return false;
        };
        let viewport = self.viewport.get();
        match self.app.build(viewport, Some(state.as_str())) {
            Ok(fresh) => {
                self.apply_window(&fresh);
                let old = self.engine.replace(fresh);
                self.generation.set(self.generation.get() + 1);
                drop(old);
                true
            }
            Err(err) => {
                self.reload_fault.set(Fault::from_message(&err));
                eprintln!("Ract reload failed; the page stays as it was: {err}");
                false
            }
        }
    }
}

fn pending_reload(engine: &Rc<RefCell<JsEngine>>) -> Option<String> {
    let eng = engine.borrow();
    eng.ctx.with(|qctx| ract_js::web_apis::take_reload_request(&qctx))
}

/// A measure for one engine that calls the window's shared measure, so every engine the app builds measures alike.
fn shared_measurer(shared: &Rc<RefCell<TextMeasurer>>) -> TextMeasurer {
    let shared = Rc::clone(shared);
    Box::new(move |text: &str, size: f32, weight: u16, line_height: f32, letter_spacing: f32, max_width: Option<f32>| {
        (shared.borrow_mut())(text, size, weight, line_height, letter_spacing, max_width)
    })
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

/// The path under the served root that a font URL names. The sheets sit at the root, so a `..` that would climb above it
/// is dropped, as a browser resolves it. shortcut: resolves against the root, not the sheet's directory; upgrade when a sheet in a subdirectory loads fonts.
fn root_relative_path(src: &str) -> Option<String> {
    if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in src.split(['?', '#']).next().unwrap_or("").split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn load_font_face_bytes(src: &str) -> Option<FontFile> {
    // A font embedded in the sheet, as Heroic's Outfit is, carries its bytes in the URL, so it is no file of the app.
    if let Some(data) = src.strip_prefix("data:") {
        let data = ract_js::decode_base64(data.split_once("base64,")?.1)?;
        return Some(FontFile { file: None, data });
    }
    let rel = root_relative_path(src)?;
    for root in asset_roots() {
        let p = root.join(&rel);
        if let Ok(bytes) = std::fs::read(&p) {
            // The path is the one under the served root, which `root_relative_path` keeps inside it.
            let file = aura_core::AssetFile::of(rel.clone(), &bytes);
            return Some(FontFile { file: Some(file), data: bytes });
        }
    }
    None
}

/// The folders an app's own files are read from, in the order they are tried: the bundle's public folders, then the
/// parents of the first two program arguments.
fn asset_roots() -> Vec<std::path::PathBuf> {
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
    roots
}

/// The file at `path` under the app's folders whose bytes hash to `digest`, with those bytes. A path that leaves those
/// folders is no file of the app, and a file that differs from the digest the client was given is not the one it asked
/// for, so nothing is found for either.
pub fn find_asset(path: &str, digest: &[u8; 32]) -> Option<(std::path::PathBuf, Vec<u8>)> {
    if !ract_remote::is_safe_path(path) {
        return None;
    }
    asset_roots().into_iter().find_map(|root| {
        let file = root.join(path);
        let bytes = std::fs::read(&file).ok()?;
        (aura_core::AssetFile::of(path.to_string(), &bytes).digest == *digest).then_some((file, bytes))
    })
}

/// The bytes of `file`, if they hash to `digest` under `path`, the name the digest was referenced by. The file must be one
/// that `find_asset` found for the same digest: this reads it again, so a file changed since then is not returned.
pub fn read_asset_at(file: &std::path::Path, path: &str, digest: &[u8; 32]) -> Option<Vec<u8>> {
    let bytes = std::fs::read(file).ok()?;
    (aura_core::AssetFile::of(path.to_string(), &bytes).digest == *digest).then_some(bytes)
}

/// The bytes of the file at `path` under the app's folders, if they hash to `digest` (see `find_asset`).
pub fn read_asset(path: &str, digest: &[u8; 32]) -> Option<Vec<u8>> {
    find_asset(path, digest).map(|(_, bytes)| bytes)
}

/// The text of each `<style>` block in `html`, in document order. The page's own styles come before the bundle's
/// sheet in a browser, so a bundle built from a script entry still gets what index.html sets, as Actual's root font.
pub fn inline_styles(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut pos = 0;
    while let Some(open) = lower[pos..].find("<style").map(|i| pos + i) {
        let Some(body) = lower[open..].find('>').map(|i| open + i + 1) else { break };
        let Some(close) = lower[body..].find("</style").map(|i| body + i) else { break };
        out.push_str(&html[body..close]);
        out.push('\n');
        pos = close;
    }
    out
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

/// `setup` runs on every engine the app builds, including the one after a reload, so it must be repeatable.
pub fn run_react_app_with_setup(
    config: WindowConfig,
    css_source: String,
    js_source: String,
    setup: impl Fn(&mut JsEngine) -> Result<(), String> + 'static,
) -> Result<(), String> {
    run_react_tsx_app_with_setup(config, css_source, js_source, "app.js", setup)
}

pub fn run_react_tsx_app(
    config: WindowConfig,
    css_source: &str,
    source: &str,
    filename: &str,
) -> Result<(), String> {
    run_react_tsx_app_owned(config, css_source.to_string(), source.to_string(), filename)
}

pub fn run_react_tsx_app_owned(
    config: WindowConfig,
    css_source: String,
    source: String,
    filename: &str,
) -> Result<(), String> {
    run_react_tsx_app_with_setup(config, css_source, source, filename, |_| Ok(()))
}

/// `setup` runs on every engine the app builds, including the one after a reload, so it must be repeatable.
pub fn run_react_tsx_app_with_setup(
    config: WindowConfig,
    css_source: String,
    source: String,
    filename: &str,
    setup: impl Fn(&mut JsEngine) -> Result<(), String> + 'static,
) -> Result<(), String> {
    aura_core::perf::milestone("entry");
    let app = AppSource {
        css: css_source,
        source,
        filename: filename.to_string(),
        limits: JsLimits::default(),
        setup: Box::new(setup),
    };
    let host = AppHost::start(app, &config)?;
    aura_core::perf::milestone("engine_ready");
    compact_heap();
    run_engine_loop(config, host)
}

/// The @font-face files an app's engines have offered. A file is offered once however often the sheets that name it are
/// merged, so each loads once, and a sheet injected later loads its own faces.
#[derive(Default)]
struct FontFaceLoader {
    /// Each `src` offered, loaded or not.
    offered: std::collections::HashSet<String>,
    /// Each (family, file stem) loaded, so the woff of a loaded woff2 is skipped.
    loaded: std::collections::HashSet<(String, String)>,
}

impl FontFaceLoader {
    /// The bytes of the engine's faces not offered yet, in source order.
    fn take_new(&mut self, eng: &JsEngine) -> Vec<FontFile> {
        let mut fresh = Vec::new();
        for ff in &eng.stylesheet().font_faces {
            // shortcut: GDI cannot pick a face by unicode-range, so only faces covering basic Latin load; upgrade when text outside Latin needs its own subset.
            if !self.offered.insert(ff.src.clone()) || !ff.covers('A') {
                continue;
            }
            let stem = ff.src.rsplit_once('.').map(|(s, _)| s).unwrap_or(&ff.src);
            let key = (ff.family.to_lowercase(), stem.to_string());
            if self.loaded.contains(&key) && !ff.src.ends_with(".woff2") {
                continue;
            }
            if let Some(bytes) = load_font_face_bytes(&ff.src) {
                if std::env::var_os("RACT_DEBUG").is_some() {
                    eprintln!(
                        "[RACT_DEBUG][FONT] @font-face '{}' loaded {} bytes from {}",
                        ff.family,
                        bytes.data.len(),
                        ff.src.chars().take(80).collect::<String>()
                    );
                }
                self.loaded.insert(key);
                fresh.push(bytes);
            } else if std::env::var_os("RACT_DEBUG").is_some() {
                eprintln!("[RACT_DEBUG][FONT] @font-face '{}' NOT found: {}", ff.family, ff.src);
            }
        }
        fresh
    }
}

/// Whether a resize can reuse the last render's element. It can when the scale is the same, no `@media` query changes
/// its answer, and the page has read no viewport or geometry value since that render began. The element then comes out
/// as it was, and the layout runs again with the new size (`vw` and `vh` resolve there).
fn resize_reuses_render(scale_same: bool, styles_change: bool, reads_at_render: f64, reads_now: f64) -> bool {
    scale_same && !styles_change && reads_now == reads_at_render
}

/// The fonts an app starts with: the @font-face files its first engine offers, and the sans family its sheet names.
fn startup_fonts(host: &AppHost) -> (Vec<FontFile>, Option<String>) {
    let engine = host.current();
    let eng = engine.borrow();
    let faces = host.faces.borrow_mut().take_new(&eng);
    let family = eng.stylesheet().primary_font_family.clone();
    (faces, family)
}

/// One tick of the app: the engine runs its jobs and timers, and a reload swaps the engine. True when a frame is due.
fn tick_app(host: &AppHost) -> bool {
    let dirty = host.current().borrow_mut().tick();
    let reloaded = host.reload_if_requested();
    dirty || reloaded
}

/// The app's root element for each frame: the engine's render, reused while nothing it reads has changed. The window and
/// a headless session both draw through it.
fn engine_root(host: Rc<AppHost>) -> impl FnMut(&mut HookContext, f64, f64, f64) -> Element {
    let render_host = host;

    let mut cached_element: Option<Element> = None;
    let mut cached_generation = 0;
    // The page's viewport and geometry read count when the cached render began (see resize_reuses_render).
    let mut cached_reads = 0.0;
    // The engine's sync-layout and CSS-rebuild counts at the last frame, so each frame notes its own share.
    let mut perf_counts = (0usize, 0usize);
    move |cx: &mut HookContext, width: f64, height: f64, scale: f64| {
        let eng = render_host.current();
        let mut borrowed = eng.borrow_mut();
        let viewport = (width, height, scale);
        let previous = render_host.viewport.get();
        let vp_changed = previous != viewport;
        // Read before the sheet moves, so the answers compared are the old size's and the new size's.
        let styles_change = vp_changed && borrowed.viewport_changes_styles(width, height);
        if vp_changed {
            render_host.viewport.set(viewport);
            if let Err(err) = borrowed.set_viewport(width, height, scale) {
                eprintln!("Ract viewport error: {err}");
            }
        }
        let generation = render_host.generation.get();
        let reusable = cached_element.is_some() && generation == cached_generation && !borrowed.is_dirty();
        if reusable
            && (!vp_changed
                || resize_reuses_render(previous.2 == scale, styles_change, cached_reads, borrowed.viewport_reads()))
        {
            if let Some(ref cached) = cached_element {
                aura_core::perf::note("root_cached", 1);
                if vp_changed {
                    // Only the window size moved: the layout runs again with it, and the render is skipped.
                    aura_core::perf::note("viewport_skip", 1);
                } else {
                    // The same element as last frame, so the window reuses that frame's layout.
                    cx.mark_root_unchanged();
                }
                return cached.clone();
            }
        }
        // Reads from here on are the render's own, and they block the next size-only skip.
        cached_reads = borrowed.viewport_reads();
        let render_start = std::time::Instant::now();
        let el = borrowed
            .render_element(&eng)
            .unwrap_or_else(|err| {
                eprintln!("Ract DOM render error: {err}");
                Element::Fragment(Vec::new())
            });
        aura_core::perf::note("root_cached", 0);
        aura_core::perf::note_ms("render_ms", render_start);
        if let Some(path) = std::env::var_os("RACT_DUMP_STYLES") {
            let mut dump = String::new();
            dump_element_tree(&el, 0, &mut dump);
            if let Err(err) = std::fs::write(&path, dump) {
                eprintln!("RACT_DUMP_STYLES: cannot write {}: {err}", path.to_string_lossy());
            }
        }
        // A sheet the render merged may bring @font-face files, which the window registers before this frame lays out.
        let fresh = render_host.faces.borrow_mut().take_new(&borrowed);
        if !fresh.is_empty() {
            if let Some(window_inbox) = render_host.inbox.borrow().as_ref() {
                let mut window_inbox = window_inbox.borrow_mut();
                window_inbox.faces.extend(fresh);
                window_inbox.sans_family = borrowed.stylesheet().primary_font_family.clone();
            }
        }
        if aura_core::perf::enabled() {
            let counts = (borrowed.sync_layout_count(), borrowed.css_full_rebuilds());
            // A reload starts a new engine with zero counts, so the delta saturates rather than underflows.
            aura_core::perf::note("sync_layouts", counts.0.saturating_sub(perf_counts.0));
            aura_core::perf::note("css_rebuilds", counts.1.saturating_sub(perf_counts.1));
            perf_counts = counts;
        }
        // The scrolls the script has asked for are applied to the frame that draws this element.
        for (key, action) in borrowed.take_scroll_requests() {
            cx.request_scroll(key, action);
        }
        cached_element = Some(el.clone());
        cached_generation = generation;
        el
    }
}

fn run_engine_loop(mut config: WindowConfig, host: Rc<AppHost>) -> Result<(), String> {
    let (custom_fonts, sans_family) = startup_fonts(&host);
    config.custom_fonts.extend(custom_fonts.into_iter().map(|font| font.data));
    if config.sans_serif_family.is_none() {
        config.sans_serif_family = sans_family;
    }
    let tick_host = Rc::clone(&host);
    let stale_host = Rc::clone(&host);
    let measure_host = Rc::clone(&host);
    run_app_with_viewport(
        config,
        move || tick_app(&tick_host),
        move || stale_host.current().borrow_mut().is_dirty(),
        engine_root(host),
        // The window's measure, scroll offsets and font inbox serve the engine. They are set before the first frame.
        move |measure, scroll, inbox| measure_host.attach_window(measure, scroll, inbox),
    )
}

/// Writes one line per element, indented by depth: the variant, the text of a text leaf, then each Style field that
/// differs from `Style::default()`, in Debug form. Used by the RACT_DUMP_STYLES debug output.
fn dump_element_tree(el: &Element, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    match el {
        Element::Div { style, hover_style, children, .. } | Element::Button { style, hover_style, children, .. } => {
            let name = if matches!(el, Element::Div { .. }) { "Div" } else { "Button" };
            out.push_str(&format!("{pad}{name}{}\n", style_diff_suffix(style)));
            if let Some(hover) = hover_style {
                out.push_str(&format!("{pad}  hover{}\n", style_diff_suffix(hover)));
            }
            for child in children {
                dump_element_tree(child, depth + 1, out);
            }
        }
        Element::Span { style, text } => {
            out.push_str(&format!("{pad}Span text={text:?}{}\n", style_diff_suffix(style)));
        }
        Element::Paragraph { style, runs, .. } => {
            out.push_str(&format!("{pad}Paragraph{}\n", style_diff_suffix(style)));
            for run in runs {
                out.push_str(&format!("{pad}  Run text={:?}{}\n", run.text, style_diff_suffix(&run.style)));
            }
        }
        Element::ScrollView(props) => {
            out.push_str(&format!("{pad}ScrollView id={:?}{}\n", props.id, style_diff_suffix(&props.style)));
            for child in &props.children {
                dump_element_tree(child, depth + 1, out);
            }
        }
        Element::TextInput(props) => {
            out.push_str(&format!("{pad}TextInput text={:?}{}\n", props.value, style_diff_suffix(&props.style)));
            out.push_str(&format!("{pad}  focused{}\n", style_diff_suffix(&props.focused_style)));
            out.push_str(&format!("{pad}  placeholder{}\n", style_diff_suffix(&props.placeholder_style)));
        }
        Element::Image(image) => {
            out.push_str(&format!("{pad}Image {}x{}{}\n", image.width, image.height, style_diff_suffix(&image.style)));
        }
        Element::Fragment(children) => {
            out.push_str(&format!("{pad}Fragment\n"));
            for child in children {
                dump_element_tree(child, depth + 1, out);
            }
        }
        Element::Measured(inner, _) | Element::Pointer(inner, _) | Element::Anchor(inner, _) => {
            out.push_str(&format!("{pad}Measured\n"));
            dump_element_tree(inner, depth + 1, out);
        }
        Element::Background(inner, image) => {
            out.push_str(&format!("{pad}Background {}x{}\n", image.width, image.height));
            dump_element_tree(inner, depth + 1, out);
        }
    }
}

/// The differing fields of a Style, as ` name=value` pairs in declaration order, or nothing for a default Style.
fn style_diff_suffix(style: &Style) -> String {
    if *style == Style::default() {
        return String::new();
    }
    let default = format!("{:?}", Style::default());
    let current = format!("{style:?}");
    let default_fields = debug_struct_fields(&default);
    let mut out = String::new();
    for (index, (name, value)) in debug_struct_fields(&current).into_iter().enumerate() {
        if default_fields.get(index).map(|(_, v)| v.as_str()) != Some(value.as_str()) {
            out.push_str(&format!(" {name}={value}"));
        }
    }
    out
}

/// Splits derived Debug output `Name { a: x, b: y }` into `(a, x)`, `(b, y)`. Commas inside nested braces,
/// brackets, parentheses or string literals do not split.
fn debug_struct_fields(debug: &str) -> Vec<(String, String)> {
    let Some(open) = debug.find(" { ") else { return Vec::new() };
    let body = debug[open + 3..].strip_suffix(" }").unwrap_or(&debug[open + 3..]);
    let mut parts = Vec::new();
    let (mut depth, mut in_str, mut escaped, mut start) = (0usize, false, false, 0usize);
    for (index, ch) in body.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&body[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&body[start..]);
    parts
        .into_iter()
        .filter_map(|part| {
            let (name, value) = part.trim().split_once(": ")?;
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_depth;

#[cfg(test)]
mod tests_location;

#[cfg(test)]
mod tests_measure;

#[cfg(test)]
mod tests_tree;

#[cfg(test)]
mod font_path_tests {
    use super::root_relative_path;

    #[test]
    fn a_font_url_climbing_above_the_root_resolves_to_the_root() {
        assert_eq!(
            root_relative_path("../../fonts/inter-latin-600-normal.69a8d1d.woff2").as_deref(),
            Some("fonts/inter-latin-600-normal.69a8d1d.woff2")
        );
        assert_eq!(root_relative_path("/fonts/a.woff2?v=2#x").as_deref(), Some("fonts/a.woff2"));
        assert_eq!(root_relative_path("fonts/KaTeX/../a.woff2").as_deref(), Some("fonts/a.woff2"));
        assert_eq!(root_relative_path("./a.woff2").as_deref(), Some("a.woff2"));
    }

    #[test]
    fn a_remote_data_or_empty_font_url_names_no_file() {
        assert_eq!(root_relative_path("https://example.com/a.woff2"), None);
        assert_eq!(root_relative_path("data:font/woff2;base64,AAAA"), None);
        let embedded = super::load_font_face_bytes("data:font/woff2;base64,AAEC").expect("an embedded font decodes from its URL");
        assert_eq!(embedded.data, vec![0, 1, 2], "an embedded font decodes from its URL");
        assert!(embedded.file.is_none(), "an embedded font is no file of the app");
        let html = r#"<head><STYLE type="text/css">html{font-size:13px}</STYLE><link rel=x><style>a{b:c}</style></head>"#;
        assert_eq!(super::inline_styles(html), "html{font-size:13px}\na{b:c}\n");
        assert_eq!(root_relative_path("/?v=1"), None);
    }
}

#[cfg(test)]
mod cache_prune_tests {
    #[test]
    fn a_written_entry_evicts_the_least_recently_used_until_the_budget_fits() {
        let dir = std::env::temp_dir().join(format!("ract-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t0 = std::time::SystemTime::now() - std::time::Duration::from_secs(100);
        for (i, name) in ["old.qbc", "mid.rcss", "new.qbc"].iter().enumerate() {
            let p = dir.join(name);
            std::fs::write(&p, vec![0u8; 100]).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(t0 + std::time::Duration::from_secs(i as u64 * 10)).unwrap();
        }
        std::fs::write(dir.join("other.txt"), vec![0u8; 1000]).unwrap();
        let fresh = dir.join("fresh.qbc");
        std::fs::write(&fresh, vec![0u8; 100]).unwrap();
        super::touch_and_prune(&fresh, true, 250);
        let left = |n: &str| dir.join(n).exists();
        assert!(!left("old.qbc") && !left("mid.rcss"), "the two oldest entries go");
        assert!(left("new.qbc") && left("fresh.qbc") && left("other.txt"), "the newest, the entry and foreign files stay");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod dump_tests {
    use super::*;
    use aura_core::Color;

    #[test]
    fn dump_lists_only_fields_that_differ_from_default() {
        assert_eq!(style_diff_suffix(&Style::default()), "");
        let style = Style { background_color: Color::rgba(1, 2, 3, 1.0), ..Style::default() };
        let line = style_diff_suffix(&style);
        assert!(line.starts_with(" background_color="), "{line}");
        assert!(!line.contains("opacity"), "{line}");
        let mut out = String::new();
        dump_element_tree(&Element::div(style, None, vec![Element::span(Style::default(), "a, b")]), 0, &mut out);
        assert_eq!(out.lines().count(), 2, "{out}");
        assert!(out.lines().nth(1).unwrap().starts_with("  Span text=\"a, b\""), "{out}");
    }
}
