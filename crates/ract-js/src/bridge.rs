//! Native Rust <-> QuickJS (`rquickjs`) bridge: converts JS VDOM into `aura_core::Element`
//! and dispatches native UI events back into JS callbacks.

use std::cell::{Ref, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Instant;

use aura_core::depth::{fits, has_stack_for, MAX_DEPTH};
use aura_core::{Color, Element, Style, TextMeasurer};
use aura_core::scrolling::{ScrollAction, ScrollAlign, ScrollRequest};
use rquickjs::context::EvalOptions;
use rquickjs::function::Opt;
use rquickjs::{Array, Context, Ctx, Function, JsLifetime, Runtime, Value};
use ract_css::{apply_property, CssStylesheet};

use crate::bridge_arena::{build_value, NONE};
use crate::bridge_media::{camel_to_kebab, parse_flat_json_str_map};
use crate::qjs::{format_error, val_to_bool, val_to_f64, val_to_str};
use crate::web_apis::CssOp;
use crate::limits::{Turn, Watch};
use crate::{Fault, JsLimits};

pub struct JsEngine {
    pub ctx: Context,
    pub rt: Runtime,
    /// The ctx userdata holds the other handle, so `__ract_layout_now` reaches it while the engine is borrowed.
    pub(crate) state: Rc<RefCell<RenderState>>,
    devtools: std::sync::Arc<crate::devtools::DevToolsState>,
    /// The engine's limits and whether it passed one.
    pub(crate) watch: Arc<Watch>,
}

/// What a render and a synchronous layout need: the stylesheet, the caches that conversion fills, the
/// viewport and the measure. It is apart from `JsEngine`, so a geometry read made inside a click handler
/// can lay out while the engine itself is borrowed.
pub(crate) struct RenderState {
    pub(crate) stylesheet: CssStylesheet,
    /// This frame's node context for the selector engine, rebuilt every render.
    pub(crate) arena: crate::bridge_arena::Arena,
    base_css_len: usize,
    rendered_css: String,
    /// Injected sheets in insertion order, applied after the base CSS and before the rendered tail.
    sheets: Vec<(u32, String)>,
    /// Full stylesheet rebuilds so far. Add-only frames merge in place and do not count.
    pub(crate) css_full_rebuilds: usize,
    /// The directory `<img>` srcs resolve against: RACT_PUBLIC_DIR at startup. A test points an engine at its own directory.
    pub(crate) public_dir: Option<std::path::PathBuf>,
    /// The engine that frame closures dispatch into. `render_element` keeps it current.
    pub(crate) engine: Weak<RefCell<JsEngine>>,
    /// Set only while a synchronous layout runs. Measured boxes land here instead of in the engine.
    pub(crate) bounds_sink: Rc<RefCell<Option<Vec<(usize, [f64; 16])>>>>,
    viewport: (f64, f64),
    measurer: TextMeasurer,
    /// The window's scroll offsets, which synchronous layouts apply.
    scroll_offsets: aura_core::events::ScrollOffsets,
    /// How many scroll views of each id the conversion in progress has made (see `unique_scroll_id`).
    pub(crate) scroll_ids: std::collections::HashMap<String, u32>,
    /// Synchronous layouts run so far.
    sync_layouts: usize,
    /// The disabled fieldset around the node being built.
    pub(crate) fieldset: Fieldset,
    /// The elements that a layout inside the running frame was made of, with the number of the commit they show.
    laid: Option<(f64, Element)>,
}

/// What the document root carries: the classes of `html` and `body`, and the theme.
struct Page {
    html_cls: String,
    body_cls: String,
    theme: Option<String>,
}

/// What a disabled `<fieldset>` means for the node being built: it disables every control in it, except those in its first
/// `<legend>`.
#[derive(Clone, Copy, Default)]
pub(crate) struct Fieldset {
    pub(crate) disabled: bool,
    /// Among the children of a disabled fieldset whose first legend has not come: whether that fieldset is itself in a
    /// disabled one.
    pub(crate) legend: Option<bool>,
}

/// The ctx userdata handle to the render state.
struct RenderHandle(Rc<RefCell<RenderState>>);

unsafe impl<'js> JsLifetime<'js> for RenderHandle {
    type Changed<'to> = RenderHandle;
}

thread_local! {
    static COMPUTED_PROPS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

impl JsEngine {
    pub fn new(css_source: &str) -> Result<Self, String> {
        // The headless default is the size of the render state's viewport below.
        Self::new_with_css_cache(css_source, None, (800.0, 600.0)).map(|(engine, _)| engine)
    }

    pub fn new_with_css_cache(
        css_source: &str,
        css_cache_path: Option<&std::path::Path>,
        viewport: (f64, f64),
    ) -> Result<(Self, bool), String> {
        Self::new_with_limits(css_source, css_cache_path, viewport, JsLimits::default())
    }

    /// An engine held to `limits`. See [`JsLimits`]; [`JsEngine::fault`] says whether one was passed.
    pub fn new_with_limits(
        css_source: &str,
        css_cache_path: Option<&std::path::Path>,
        viewport: (f64, f64),
        limits: JsLimits,
    ) -> Result<(Self, bool), String> {
        let watch = Watch::new(limits, Default::default());
        Self::build(css_source, css_cache_path, viewport, &watch)
            .map_err(|error| watch.fault().map_or(error, |fault| fault.message().to_string()))
    }

    /// The limit this engine passed, if any. A faulted engine runs nothing more.
    pub fn fault(&self) -> Option<Fault> {
        self.watch.fault()
    }

    fn build(
        css_source: &str,
        css_cache_path: Option<&std::path::Path>,
        viewport: (f64, f64),
        watch: &Arc<Watch>,
    ) -> Result<(Self, bool), String> {
        let _turn = watch.enter();
        let rt = crate::limits::runtime(watch, false).map_err(|e| format!("Failed to create QuickJS runtime: {e}"))?;
        rt.set_max_stack_size(aura_core::depth::SCRIPT_STACK);
        rt.set_gc_threshold(8 * 1024 * 1024);
        let devtools = crate::devtools::DevToolsState::new();
        let ctx = Context::full(&rt).map_err(|e| format!("Failed to create QuickJS context: {e}"))?;
        ctx.with(|qctx| -> Result<(), String> {
            // Before any script runs, so every SharedArrayBuffer in this runtime uses the shared allocator.
            crate::worker::enable_shared_memory(&qctx);
            crate::limits::store(&qctx, watch)?;
            if std::env::var_os("RACT_DEBUG").is_some() {
                let _ = qctx.eval::<(), _>("globalThis.__ract_debug = true;");
            }
            crate::web_apis::install(&qctx)?;
            // Only page engines bind the profile; worker runtimes run install too but never write it.
            crate::web_apis::bind_local_storage_from_env();
            crate::native_bridge::install(&qctx)?;
            crate::canvas2d::install(&qctx)?;
            let fn_prop = Function::new(qctx.clone(), |name: String| -> String {
                COMPUTED_PROPS.with(|p| p.borrow().get(&name).cloned().unwrap_or_default())
            })
            .map_err(|e| format_error(&qctx, e))?;
            qctx.globals()
                .set("__ract_get_custom_property", fn_prop)
                .map_err(|e| format_error(&qctx, e))?;
            qctx.eval::<(), _>(include_str!("runtime.js"))
                .map_err(|e| format!("Failed to load Ract JS runtime: {}", format_error(&qctx, e)))?;
            crate::node_compat::install(&qctx)?;
            crate::devtools::install(&qctx, &devtools)?;
            Ok(())
        })?;

        if let Ok(val) = std::env::var("RACT_DEVTOOLS") {
            let trimmed = val.trim();
            if !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false") {
                let port = trimmed.parse::<u16>().unwrap_or(9229);
                let _ = devtools.start_http_server(port);
            }
        }
        devtools.update_memory(&rt);

        let (stylesheet, css_hit) =
            CssStylesheet::parse_cached(css_source, css_cache_path, (viewport.0 as f32, viewport.1 as f32));
        let base_css_len = stylesheet.raw_css_len();
        let state = Rc::new(RefCell::new(RenderState::new(stylesheet, base_css_len)));
        ctx.with(|qctx| -> Result<(), String> {
            qctx.store_userdata(RenderHandle(Rc::clone(&state)))
                .map_err(|_| "render state could not be stored".to_string())?;
            let native = Function::new(qctx.clone(), layout_now).map_err(|e| format_error(&qctx, e))?;
            qctx.globals()
                .set("__ract_layout_now", native)
                .map_err(|e| format_error(&qctx, e))?;
            let stamp = Function::new(qctx.clone(), scroll_stamp).map_err(|e| format_error(&qctx, e))?;
            qctx.globals()
                .set("__ract_scroll_stamp", stamp)
                .map_err(|e| format_error(&qctx, e))?;
            let select = Function::new(qctx.clone(), crate::bridge_arena::select_nodes).map_err(|e| format_error(&qctx, e))?;
            qctx.globals()
                .set("__ract_select", select)
                .map_err(|e| format_error(&qctx, e))?;
            let attrs = Function::new(qctx.clone(), crate::bridge_arena::selector_attrs).map_err(|e| format_error(&qctx, e))?;
            qctx.globals()
                .set("__ract_selector_attrs", attrs)
                .map_err(|e| format_error(&qctx, e))
        })?;
        Ok((Self { ctx, rt, state, devtools, watch: Arc::clone(watch) }, css_hit))
    }

    pub fn register_command<F>(&mut self, name: impl Into<String>, handler: F)
    where
        F: FnMut(crate::native_bridge::NativeValue) -> Result<crate::native_bridge::NativeValue, String>
            + 'static,
    {
        let name = name.into();
        self.ctx.with(|qctx| {
            crate::native_bridge::register_sync(&qctx, name, handler);
        });
    }

    pub fn register_async_command<F>(&mut self, name: impl Into<String>, handler: F)
    where
        F: Fn(crate::native_bridge::NativeValue) -> Result<crate::native_bridge::NativeValue, String>
            + Send
            + Sync
            + 'static,
    {
        let name = name.into();
        self.ctx.with(|qctx| {
            crate::native_bridge::register_async(&qctx, name, handler);
        });
    }

    /// Makes `ract.user` say `user`, who the client of the app's session is. It is "" until then. To be called before the app's
    /// script runs.
    pub fn set_user(&mut self, user: &str) -> Result<(), String> {
        self.ctx.with(|qctx| {
            let set = "(function (user) { globalThis.ract = Object.freeze({ user }); })";
            let set: Function = qctx.eval(set).map_err(|e| format_error(&qctx, e))?;
            set.call::<_, ()>((user,)).map_err(|e| format_error(&qctx, e))
        })
    }

    pub fn enable_node_compat(&mut self) -> Result<(), String> {
        self.ctx.with(|qctx| crate::node_compat::enable_globals(&qctx))
    }

    pub fn enable_electron_compat(&mut self) -> Result<(), String> {
        self.ctx.with(|qctx| crate::node_compat::enable_electron(&qctx))
    }

    pub fn start_devtools(&mut self, port: u16) -> Result<u16, String> {
        self.devtools.update_memory(&self.rt);
        self.devtools.start_http_server(port)
    }

    pub fn devtools_snapshot(&self) -> crate::devtools::DevToolsSnapshot {
        self.devtools.snapshot(&self.rt)
    }

    pub fn is_dirty(&mut self) -> bool {
        // Reading a global may run a getter of the app.
        let Some(_turn) = self.watch.enter() else { return false };
        self.ctx.with(|qctx| {
            qctx.globals()
                .get::<_, Value>("__ract_dirty")
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        })
    }

    pub fn tick(&mut self) -> bool {
        let Some(_turn) = self.watch.enter() else { return false };
        let fired = self.ctx.with(|qctx| {
            Self::run_jobs_in(&qctx);
            let f = crate::web_apis::tick_timers(&qctx);
            Self::run_jobs_in(&qctx);
            let images = crate::bridge_media::tick_images(&qctx);
            Self::run_jobs_in(&qctx);
            let native_cmd = crate::native_bridge::poll(&qctx);
            Self::run_jobs_in(&qctx);
            let dev_eval = self.devtools.poll_evals(&qctx);
            Self::run_jobs_in(&qctx);
            let worker_message = crate::worker::poll(&qctx);
            // The source of each tick that asked for a frame, for RACT_PERF.
            for (source, key) in [(f, "tick_timers"), (images, "tick_images"), (native_cmd, "tick_native"), (dev_eval, "tick_devtools"), (worker_message, "tick_worker")] {
                if source {
                    aura_core::perf::note(key, 1);
                }
            }
            (f || images || native_cmd || dev_eval || worker_message, dev_eval)
        });
        if fired.1 {
            self.devtools.update_memory(&self.rt);
        }
        fired.0 || self.is_dirty()
    }

    /// When the engine next has something to run: now if a job, a reply from another thread or a render is waiting, else when
    /// its first timer is due (`requestAnimationFrame` is one). `None` when only an input or another thread can give it
    /// work, and the latter says so through [`crate::on_work`]. A host may leave the engine alone until then.
    pub fn next_due(&mut self) -> Option<Instant> {
        if self.rt.is_job_pending() || self.is_dirty() || self.devtools.evals_waiting() {
            return Some(Instant::now());
        }
        self.ctx.with(|qctx| {
            let waiting = crate::bridge_media::images_waiting(&qctx)
                || crate::native_bridge::waiting(&qctx)
                || crate::worker::waiting();
            if waiting { Some(Instant::now()) } else { crate::web_apis::next_due(&qctx) }
        })
    }

    /// Starts a turn, or says why the engine runs nothing more.
    fn turn(&self) -> Result<Turn, String> {
        self.watch.enter().ok_or_else(|| self.watch.fault().map_or_else(String::new, |fault| fault.message().to_string()))
    }

    pub fn eval_script(&mut self, script: &str) -> Result<(), String> {
        let _turn = self.turn()?;
        self.ctx.with(|qctx| -> Result<(), String> {
            qctx.eval::<(), _>(script)
                .map_err(|e| format!("JS eval error: {}", format_error(&qctx, e)))?;
            Self::run_jobs_in(&qctx);
            Ok(())
        })?;
        self.rt.run_gc();
        Ok(())
    }

    fn run_jobs_in(qctx: &Ctx<'_>) {
        crate::qjs::run_jobs(qctx);
    }

    /// App bundles run as classic scripts: sloppy mode unless the code says "use strict".
    fn eval_app_script(&mut self, script: &str) -> Result<(), String> {
        let _turn = self.turn()?;
        self.ctx.with(|qctx| -> Result<(), String> {
            eval_classic(&qctx, script)
                .map_err(|e| format!("JS eval error: {}", format_error(&qctx, e)))?;
            Self::run_jobs_in(&qctx);
            Ok(())
        })?;
        self.rt.run_gc();
        Ok(())
    }

    pub fn eval_source(&mut self, source: &str, filename: &str) -> Result<(), String> {
        let needs_transpile = filename.ends_with(".tsx")
            || filename.ends_with(".jsx")
            || filename.ends_with(".ts");
        if needs_transpile {
            let js = ract_jsx::transpile(source, filename)?;
            self.eval_app_script(&ract_jsx::preserve_nested_arrow_receivers(&js))
        } else {
            self.eval_app_script(source)
        }
    }

    pub fn eval_bytecode(&mut self, bytecode: &[u8]) -> Result<(), String> {
        let _turn = self.turn()?;
        self.ctx.with(|qctx| -> Result<(), String> {
            crate::qjs::eval_script_bytecode(&qctx, bytecode)?;
            Self::run_jobs_in(&qctx);
            Ok(())
        })?;
        self.rt.run_gc();
        Ok(())
    }

    pub fn eval_source_cached(
        &mut self,
        source: &str,
        filename: &str,
        cache_path: Option<&std::path::Path>,
    ) -> Result<bool, String> {
        const MAGIC: &[u8; 4] = b"RQBC";
        const VERSION: u32 = 2;
        let src_hash = ract_css::fnv1a64(source.as_bytes());
        let src_len = source.len() as u64;

        if let Some(path) = cache_path {
            if let Ok(data) = std::fs::read(path) {
                if data.len() > 24
                    && &data[0..4] == MAGIC
                    && u32::from_le_bytes(data[4..8].try_into().unwrap()) == VERSION
                    && u64::from_le_bytes(data[8..16].try_into().unwrap()) == src_len
                    && u64::from_le_bytes(data[16..24].try_into().unwrap()) == src_hash
                {
                    if self.eval_bytecode(&data[24..]).is_ok() {
                        return Ok(true);
                    }
                    // The script was stopped, not rejected: do not run it a second time.
                    self.turn()?;
                }
            }
        }

        let Some(path) = cache_path else {
            self.eval_source(source, filename)?;
            return Ok(false);
        };

        let needs_transpile = filename.ends_with(".tsx")
            || filename.ends_with(".jsx")
            || filename.ends_with(".ts");
        let transpiled: std::borrow::Cow<'_, str> = if needs_transpile {
            let js = ract_jsx::transpile(source, filename)?;
            std::borrow::Cow::Owned(ract_jsx::preserve_nested_arrow_receivers(&js).into_owned())
        } else {
            std::borrow::Cow::Borrowed(source)
        };
        let js_code: &str = &transpiled;

        let _turn = self.turn()?;
        let mut compiled_bytes: Option<Vec<u8>> = None;
        self.ctx.with(|qctx| -> Result<(), String> {
            match crate::qjs::compile_script_bytecode(&qctx, js_code, filename) {
                Ok((val, bytes)) => {
                    compiled_bytes = Some(bytes);
                    crate::qjs::eval_compiled_jsval(&qctx, val)?;
                }
                Err(_) => {
                    // A compilation stopped by a limit is not tried again as a classic script.
                    if let Some(fault) = self.watch.fault() {
                        return Err(fault.message().to_string());
                    }
                    eval_classic(&qctx, js_code)
                        .map_err(|e| format!("JS eval error: {}", format_error(&qctx, e)))?;
                }
            }
            Self::run_jobs_in(&qctx);
            Ok(())
        })?;
        self.rt.run_gc();

        if let Some(bytes) = compiled_bytes {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut out = Vec::with_capacity(24 + bytes.len());
            out.extend_from_slice(MAGIC);
            out.extend_from_slice(&VERSION.to_le_bytes());
            out.extend_from_slice(&src_len.to_le_bytes());
            out.extend_from_slice(&src_hash.to_le_bytes());
            out.extend_from_slice(&bytes);
            let _ = std::fs::write(path, out);
        }

        Ok(false)
    }

    /// Renders the React tree. `engine_rc` is the handle that frame closures dispatch through.
    pub fn render_element(&mut self, engine_rc: &Rc<RefCell<JsEngine>>) -> Result<Element, String> {
        let ctx = self.ctx.clone();
        let state = Rc::clone(&self.state);
        state.borrow_mut().engine = Rc::downgrade(engine_rc);
        let _turn = self.turn()?;
        ctx.with(|qctx| RenderState::render_root(&state, &qctx))
    }

    /// Installs the window's text measure, which synchronous layouts use. Without one they use a fixed fallback.
    pub fn set_text_measurer(&mut self, measurer: TextMeasurer) {
        self.state.borrow_mut().measurer = measurer;
    }

    /// Installs the window's scroll offsets, which synchronous layouts apply.
    pub fn set_scroll_offsets(&mut self, scroll_offsets: aura_core::events::ScrollOffsets) {
        self.state.borrow_mut().scroll_offsets = scroll_offsets;
    }

    /// The scrolls the script asked for since the last call, in order, each with the key of the element it names. The
    /// host passes them to the frame it draws (`HookContext::request_scroll`).
    pub fn take_scroll_requests(&mut self) -> Vec<(u64, ScrollAction)> {
        let Some(_turn) = self.watch.enter() else { return Vec::new() };
        self.ctx.with(|qctx| scroll_requests(&qctx, "__ract_take_scroll_requests"))
    }

    /// Records the viewport that layouts use. Engines without the DOM shim call this alone.
    pub fn set_layout_viewport(&mut self, width: f64, height: f64) {
        // The media queries follow the size; a resize that crosses no breakpoint leaves the sheet as it is.
        self.state.borrow_mut().stylesheet.set_viewport((width as f32, height as f32));
        // A resize does not dirty the frame: a measured box that moved dirties it from its layout callback.
        self.state.borrow_mut().viewport = (width, height);
    }

    /// Whether a resize to `width` x `height` would parse the sheet again, because a media query changes its answer.
    pub fn viewport_changes_styles(&self, width: f64, height: f64) -> bool {
        self.state.borrow().stylesheet.viewport_changes_rules((width as f32, height as f32))
    }

    /// How many viewport or geometry reads the page has made (`__ract_viewport_reads`, see runtime.js).
    pub fn viewport_reads(&mut self) -> f64 {
        let Some(_turn) = self.watch.enter() else { return 0.0 };
        self.ctx.with(|qctx| qctx.globals().get::<_, f64>("__ract_viewport_reads").unwrap_or(0.0))
    }

    /// Records the viewport that layouts use, then applies it to the DOM shim's window globals.
    pub fn set_viewport(&mut self, width: f64, height: f64, scale: f64) -> Result<(), String> {
        self.set_layout_viewport(width, height);
        self.eval_script(&format!("__ract_set_viewport({width}, {height}, {scale})"))
    }

    /// The stylesheet that rendering uses.
    pub fn stylesheet(&self) -> Ref<'_, CssStylesheet> {
        Ref::map(self.state.borrow(), |st| &st.stylesheet)
    }

    /// Full stylesheet rebuilds so far.
    pub fn css_full_rebuilds(&self) -> usize {
        self.state.borrow().css_full_rebuilds
    }

    /// Synchronous layouts run so far, for geometry reads.
    pub fn sync_layout_count(&self) -> usize {
        self.state.borrow().sync_layouts
    }

    pub fn invoke_callback_unit(&mut self, id: usize) {
        let Some(_turn) = self.watch.enter() else { return };
        self.ctx.with(|qctx| {
            let v = Value::new_undefined(qctx.clone());
            self.dispatch_callback_in(&qctx, id, v, true);
        });
    }

    pub fn invoke_callback_str(&mut self, id: usize, s: &str) {
        let Some(_turn) = self.watch.enter() else { return };
        self.ctx.with(|qctx| {
            let v = rquickjs::String::from_str(qctx.clone(), s)
                .map(Value::from)
                .unwrap_or_else(|_| Value::new_undefined(qctx.clone()));
            self.dispatch_callback_in(&qctx, id, v, true);
        });
    }

    pub fn invoke_callback_f64_slice(&mut self, id: usize, nums: &[f64]) {
        self.dispatch_callback_f64_slice(id, nums, true);
    }

    pub fn dispatch_callback_f64_slice(&mut self, id: usize, nums: &[f64], redraw: bool) {
        let Some(_turn) = self.watch.enter() else { return };
        self.ctx.with(|qctx| {
            let arg = if let Ok(arr) = Array::new(qctx.clone()) {
                for (i, n) in nums.iter().enumerate() {
                    let _ = arr.set(i, *n);
                }
                arr.into_value()
            } else {
                Value::new_undefined(qctx.clone())
            };
            self.dispatch_callback_in(&qctx, id, arg, redraw);
        });
    }

    fn dispatch_callback_in<'js>(&self, qctx: &Ctx<'js>, id: usize, arg: Value<'js>, redraw: bool) {
        if let Ok(func) = qctx.globals().get::<_, Function<'js>>("__ract_invoke_cb") {
            if let Err(error) = func.call::<_, Value<'js>>((id as i32, arg, redraw)) {
                eprintln!("Ract JS callback error: {}", format_error(qctx, error));
            }
            if redraw {
                Self::run_jobs_in(qctx);
            }
        }
    }
}

/// What QuickJS says of a script that calls too deep.
const STACK_OVERFLOW: &str = "Maximum call stack size exceeded";

/// Faults the engine for a screen that is not to be laid out.
fn too_deep(ctx: &Ctx<'_>) -> String {
    if let Some(watch) = crate::limits::of(ctx) {
        watch.trip(Fault::Depth);
    }
    Fault::Depth.message().to_string()
}

impl RenderState {
    fn new(stylesheet: CssStylesheet, base_css_len: usize) -> Self {
        Self {
            stylesheet,
            arena: Default::default(),
            base_css_len,
            rendered_css: String::new(),
            sheets: Vec::new(),
            css_full_rebuilds: 0,
            public_dir: std::env::var("RACT_PUBLIC_DIR").ok().map(std::path::PathBuf::from),
            engine: Weak::new(),
            bounds_sink: Rc::new(RefCell::new(None)),
            // Headless default: window engines set their size with set_viewport before any script runs.
            viewport: (800.0, 600.0),
            measurer: Box::new(fallback_measure),
            scroll_offsets: Rc::default(),
            scroll_ids: Default::default(),
            sync_layouts: 0,
            fieldset: Fieldset::default(),
            laid: None,
        }
    }

    /// Lays `root` out now, for a geometry read, and gives every measured host's box. The boxes are returned for the caller
    /// to deliver, so no engine borrow happens here.
    fn sync_layout<'js>(&mut self, qctx: &Ctx<'js>, root: &Element) -> Vec<(usize, [f64; 16])> {
        self.sync_layouts += 1;
        let (width, height) = self.viewport;
        // Scrolls no frame has applied yet show in the geometry read now, and stay queued for that frame.
        let pending: Vec<ScrollRequest> = scroll_requests(qctx, "__ract_peek_scroll_requests")
            .into_iter()
            .map(|(key, action)| ScrollRequest { seq: 0, key, action })
            .collect();
        *self.bounds_sink.borrow_mut() = Some(Vec::new());
        aura_core::runner::layout_text_boxes_requested(root, width as f32, height as f32, &mut *self.measurer, &self.scroll_offsets, &pending);
        self.bounds_sink.borrow_mut().take().unwrap_or_default()
    }

    /// One render: the runtime state, the React frame, then the conversion of its tree. The state is not borrowed while the
    /// frame runs, so its refs and effects can lay out what it committed (see `layout_now`).
    fn render_root<'js>(state: &RefCell<Self>, qctx: &Ctx<'js>) -> Result<Element, String> {
        let page = {
            let mut st = state.borrow_mut();
            st.laid = None;
            let page = st.read_page(qctx);
            crate::bridge_media::begin_frame(qctx, st.public_dir.as_deref());
            page
        };
        let react_start = std::time::Instant::now();
        let vdom: Value<'js> = qctx
            .eval("__ract_render_frame()")
            .map_err(|e| {
                let error = format_error(qctx, e);
                // The render walks the page a level at a time, so a page far over the limit ends the walk before it is
                // counted. A script that runs off the stack in its own calls is not that.
                if error.contains(STACK_OVERFLOW) && error.contains("at expandNode") {
                    return too_deep(qctx);
                }
                format!("JS render error: {error}")
            })?;
        aura_core::perf::note_ms("react_ms", react_start);
        let mut st = state.borrow_mut();
        match st.laid.take() {
            None => st.convert(qctx, &vdom, page, None),
            Some((commit, root)) => {
                // An effect may have changed the document root before it read.
                let page = st.read_page(qctx);
                let laid = (commit == commit_seq(qctx)).then_some(root);
                st.convert(qctx, &vdom, page, laid)
            }
        }
    }

    /// Reads the classes, theme and variables of the document root, and gives them to the sheet.
    fn read_page(&mut self, qctx: &Ctx<'_>) -> Page {
        let vars_map = qctx
            .eval::<Value<'_>, _>("JSON.stringify(document.documentElement.style._vars || {})")
            .ok()
            .and_then(|v| val_to_str(&v))
            .and_then(|raw| if raw.len() > 2 { parse_flat_json_str_map(&raw) } else { None })
            .unwrap_or_default();
        let theme = qctx
            .eval::<Value<'_>, _>("(document.documentElement.dataset && document.documentElement.dataset.theme) || ''")
            .ok()
            .and_then(|v| val_to_str(&v))
            .filter(|s| !s.is_empty());
        let html_cls = qctx
            .eval::<Value<'_>, _>("document.documentElement.className || ''")
            .ok()
            .and_then(|v| val_to_str(&v))
            .unwrap_or_default();
        let body_cls = qctx
            .eval::<Value<'_>, _>("document.body.className || ''")
            .ok()
            .and_then(|v| val_to_str(&v))
            .unwrap_or_default();
        let root_classes: Vec<String> = html_cls
            .split_whitespace()
            .chain(body_cls.split_whitespace())
            .map(|s| s.to_string())
            .collect();
        self.stylesheet.update_runtime_state(vars_map, theme.clone(), root_classes);
        COMPUTED_PROPS.with(|p| {
            let mut props = p.borrow_mut();
            if *props != self.stylesheet.vars {
                *props = self.stylesheet.vars.clone();
            }
        });
        Page { html_cls, body_cls, theme }
    }

    /// The elements of the tree a frame committed, with the CSS it produced. `laid` is that same tree converted before, by a
    /// layout inside the frame, and is used unless the CSS changed since.
    fn convert<'js>(&mut self, qctx: &Ctx<'js>, vdom: &Value<'js>, page: Page, laid: Option<Element>) -> Result<Element, String> {
        let Page { html_cls, body_cls, theme: theme_opt } = page;

        // Sheets keep insertion order, with the rendered <style> text last. Any change rebuilds from the base CSS,
        // because the merged rule maps cannot drop one sheet's rules in place.
        // shortcut: each change reparses base, sheets and tail in full, once per frame that changes CSS; upgrade when sheets merge without a reparse.
        let css_start = std::time::Instant::now();
        let css_ops = crate::web_apis::take_css_ops(qctx);
        let rendered_css = qctx
            .globals()
            .get::<_, Value<'js>>("__ract_rendered_styles")
            .ok()
            .and_then(|v| val_to_str(&v))
            .unwrap_or_default();
        let css_changed = !css_ops.is_empty() || rendered_css != self.rendered_css;
        if css_changed {
            // A frame that only adds sheets, with the rendered tail unchanged, merges each sheet in place. Any
            // removal, tail change, or sheet that cannot merge (see append_layer) rebuilds from the base CSS.
            let mut in_place = rendered_css == self.rendered_css && css_ops.iter().all(|op| matches!(op, CssOp::Add(..)));
            for op in css_ops {
                match op {
                    CssOp::Add(id, css) => {
                        if in_place && !self.stylesheet.append_layer(&css) {
                            in_place = false;
                        }
                        self.sheets.push((id, css));
                    }
                    CssOp::Remove(id) => self.sheets.retain(|(sheet, _)| *sheet != id),
                }
            }
            // shortcut: a sheet merged in place lands after the rendered tail in the cascade, as the old append did; the next full rebuild restores base, sheets, tail order.
            self.rendered_css = rendered_css;
            if !in_place {
                self.css_full_rebuilds += 1;
                // shortcut: a full rebuild reparses base, sheets and tail (once per frame that needs one); upgrade when removals merge in place too.
                // shortcut: a re-applied sheet joins the end of the cascade, not its DOM position; upgrade when sheets order by DOM position.
                let layers: Vec<&str> = self
                    .sheets
                    .iter()
                    .map(|(_, css)| css.as_str())
                    .chain(std::iter::once(self.rendered_css.as_str()))
                    .collect();
                self.stylesheet.replace_layers(self.base_css_len, &layers);
            }
        }

        aura_core::perf::note_ms("css_ms", css_start);
        if let Some(root) = laid.filter(|_| !css_changed) {
            return Ok(root);
        }
        if vdom.is_null() || vdom.is_undefined() {
            return Ok(Element::Fragment(Vec::new()));
        }

        // html and body are nodes of the selector tree like any other, so `html.x`, `body .y` and `[data-theme]` match them.
        let convert_start = std::time::Instant::now();
        self.arena.clear();
        let html = self.arena.add("html", "html", NONE, NONE);
        if !html_cls.is_empty() {
            self.arena.set_attr(html, "class", html_cls.clone());
        }
        if let Some(theme) = theme_opt.as_ref() {
            self.arena.set_attr(html, "data-theme", theme.clone());
        }
        let body = self.arena.add("body", "body", html, NONE);
        if !body_cls.is_empty() {
            self.arena.set_attr(body, "class", body_cls.clone());
        }
        let mut prev = NONE;
        build_value(&mut self.arena, vdom, 1, body, "0", &mut prev, &self.stylesheet.used_attr_keys);
        if self.arena.levels > MAX_DEPTH || !has_stack_for(self.arena.levels) {
            return Err(too_deep(qctx));
        }
        let html_style = self.stylesheet.resolve_element(&self.arena.element(html), Style::default());
        let mut body_style = self.stylesheet.resolve_element(&self.arena.element(body), html_style);
        let base_color = if body_style.color != Style::default().color {
            body_style.color
        } else {
            Color::BLACK
        };
        if std::env::var_os("RACT_DEBUG").is_some() {
            eprintln!("[RACT_DEBUG][BASE_COLOR] {:?} html_cls={html_cls:?}", base_color);
        }
        let document_mount = vdom
            .as_object()
            .and_then(|node| node.get::<_, Value<'js>>("props").ok()?.into_object())
            .and_then(|props| props.get::<_, Value<'js>>("__ract_document_mount").ok())
            .is_some_and(|value| val_to_bool(&value));
        body_style.color = base_color;
        self.scroll_ids.clear();
        let mut root_el = self.js_to_element(qctx, vdom, &body_style, "0", None);
        ensure_root_fills_width(&mut root_el);
        // The DOM-to-Element conversion, which runs the cascade for each element.
        aura_core::perf::note_ms("convert_ms", convert_start);
        if document_mount {
            if body_style.display == aura_core::DisplayMode::Unspecified {
                body_style.display = aura_core::DisplayMode::Block;
            }
            let viewport = Style {
                background_color: body_style.background_color,
                ..Style::default()
            };
            // The body is an auto-width block, so its user-agent margin comes off the width it fills.
            let body = Element::div(body_style, None, vec![root_el]);
            root_el = Element::div(viewport, None, vec![body]);
        }
        // One node of the page may be several elements, one in another: a background, a scroll view, a measured box.
        if !fits(&root_el) {
            return Err(too_deep(qctx));
        }
        Ok(root_el)
    }

    /// The base style of a tag: the inherited colour and size, the box sizing, and whether it is an inline box. The
    /// tag's other defaults (display, margins, headings, emphasis) come from the user-agent sheet in the cascade.
    pub(crate) fn default_tag_style(
        &self,
        tag: &str,
        inherited_color: Color,
        inherited_font_size: f32,
    ) -> Style {
        let mut s = Style::default();
        s.color = inherited_color;
        s.font_size = inherited_font_size;
        if tag.starts_with(|c: char| c.is_ascii_lowercase()) {
            s.content_box = Some(!matches!(tag, "button" | "select" | "table"));
        }
        s.inline = matches!(
            tag,
            "a" | "span" | "strong" | "b" | "em" | "i" | "small" | "code" | "kbd" | "label"
        );
        s
    }

    /// Whether an inline style sets a flex display and no direction of its own.
    pub(crate) fn implies_row(&self, val: &Value<'_>) -> bool {
        let is_flex = |display: &str| {
            let display = display.strip_suffix("!important").unwrap_or(display.trim()).trim();
            matches!(display, "flex" | "inline-flex")
        };
        if let Some(object) = val.as_object() {
            let get = |key: &str| object.get::<_, Value<'_>>(key).ok().and_then(|v| val_to_str(&v));
            get("display").is_some_and(|d| is_flex(&self.stylesheet.resolve_value(&d)))
                && get("flexDirection").or_else(|| get("flex-direction")).is_none()
        } else {
            let Some(text) = val_to_str(val) else { return false };
            let declared = |name: &str| {
                text.split(';').filter_map(|d| d.split_once(':')).rfind(|(prop, _)| prop.trim() == name).map(|(_, v)| v)
            };
            declared("display").is_some_and(|d| is_flex(&self.stylesheet.resolve_value(d.trim()))) && declared("flex-direction").is_none()
        }
    }

    pub(crate) fn apply_js_style<'js>(&mut self, _ctx: &Ctx<'js>, style: &mut Style, val: &Value<'js>) {
        if let Some(arr_or_obj) = val.as_object() {
            for key_str in arr_or_obj.keys::<String>().flatten() {
                if let Ok(prop_val) = arr_or_obj.get::<_, Value<'js>>(key_str.as_str()) {
                    let val_str = if let Some(n) = val_to_f64(&prop_val) {
                        let kebab_tmp = camel_to_kebab(&key_str);
                        if matches!(
                            kebab_tmp.as_str(),
                            "flex-grow"
                                | "flex-shrink"
                                | "flex"
                                | "opacity"
                                | "z-index"
                                | "font-weight"
                                | "line-height"
                                | "order"
                                | "zoom"
                                | "scale"
                        ) {
                            format!("{n}")
                        } else {
                            format!("{n}px")
                        }
                    } else if let Some(s) = val_to_str(&prop_val) {
                        s
                    } else {
                        continue;
                    };
                    let kebab = camel_to_kebab(&key_str);
                    apply_property(style, &kebab, &self.stylesheet.resolve_value(&val_str));
                }
            }
        } else if let Some(s) = val_to_str(val) {
            ract_css::apply_declarations_with_vars(
                style,
                &s,
                &self.stylesheet.vars,
            );
        }
    }
}

/// The requests `name`, a function of the runtime, returns: `[key, kind, a, b]` each, kind 0 an offset (top, left, NaN
/// for an axis left alone) and kind 1 an alignment (block, inline).
fn scroll_requests<'js>(qctx: &Ctx<'js>, name: &str) -> Vec<(u64, ScrollAction)> {
    let Ok(list) = qctx.globals().get::<_, Function<'js>>(name).and_then(|f| f.call::<_, Vec<Vec<f64>>>(())) else {
        return Vec::new();
    };
    let offset = |n: f64| (!n.is_nan()).then_some(n as f32);
    let align = |n: f64| match n as u8 {
        0 => ScrollAlign::Start,
        1 => ScrollAlign::Center,
        2 => ScrollAlign::End,
        _ => ScrollAlign::Nearest,
    };
    list.iter()
        .filter_map(|entry| {
            let &[key, kind, a, b] = entry.as_slice() else { return None };
            let action = if kind == 0.0 {
                ScrollAction::To { top: offset(a), left: offset(b) }
            } else {
                ScrollAction::IntoView { block: align(a), inline: align(b) }
            };
            Some((key as u64, action))
        })
        .collect()
}

/// Identifies the window's scroll offsets, so a geometry read knows its cached bounds are for the current ones. The
/// sum of per-entry hashes ignores map order, and any scroll change moves it. 0 while the render state is borrowed.
fn scroll_stamp<'js>(ctx: Ctx<'js>) -> f64 {
    use std::hash::{Hash, Hasher};
    let Some(handle) = ctx.userdata::<RenderHandle>().map(|h| Rc::clone(&h.0)) else {
        return 0.0;
    };
    let Ok(state) = handle.try_borrow() else {
        return 0.0;
    };
    let offsets = state.scroll_offsets.borrow();
    let sum = offsets.iter().fold(0u64, |acc, (id, value)| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut hasher);
        value.to_bits().hash(&mut hasher);
        acc.wrapping_add(hasher.finish())
    });
    (sum & ((1u64 << 52) - 1)) as f64
}

/// The number of the last commit of the page's tree (see `commitTree` in runtime.js).
fn commit_seq(ctx: &Ctx<'_>) -> f64 {
    ctx.globals().get("__ract_commit_seq").unwrap_or(-1.0)
}

/// `__ract_layout_now(tree)`: the synchronous layout behind a geometry read. Returns `[id, box...]` per measured
/// host. `tree` is what the running frame committed, for a read its refs or effects make. Without it the page renders
/// first, as for a frame. It returns nothing while the render state is in use, and the read then gets the bounds it last had.
fn layout_now<'js>(ctx: Ctx<'js>, tree: Opt<Value<'js>>) -> rquickjs::Result<Array<'js>> {
    let out = Array::new(ctx.clone())?;
    let Some(handle) = ctx.userdata::<RenderHandle>().map(|h| Rc::clone(&h.0)) else {
        return Ok(out);
    };
    if handle.try_borrow_mut().is_err() {
        return Ok(out);
    }
    let root = match &tree.0 {
        None => RenderState::render_root(&handle, &ctx),
        Some(tree) => {
            let mut state = handle.borrow_mut();
            let page = state.read_page(&ctx);
            state.convert(&ctx, tree, page, None)
        }
    };
    let root = match root {
        Ok(root) => root,
        Err(err) => {
            eprintln!("Ract layout error: {err}");
            return Ok(out);
        }
    };
    let mut state = handle.borrow_mut();
    let boxes = state.sync_layout(&ctx, &root);
    state.laid = tree.0.is_some().then(|| (commit_seq(&ctx), root));
    drop(state);
    for (index, (id, nums)) in boxes.iter().enumerate() {
        let entry = Array::new(ctx.clone())?;
        let _ = entry.set(0, *id as f64);
        for (slot, value) in nums.iter().enumerate() {
            let _ = entry.set(slot + 1, *value);
        }
        let _ = out.set(index, entry);
    }
    Ok(out)
}

/// The numbers a measured host receives: the border box, padding and border per side, then its scroll metrics
/// (client width and height, scroll height and offset).
pub(crate) fn layout_nums(layout: &aura_core::element::LayoutBox) -> [f64; 16] {
    let r = layout.rect;
    let [pt, pr, pb, pl] = layout.padding;
    let [bt, br, bb, bl] = layout.border;
    let s = layout.scroll;
    [r.x, r.y, r.width, r.height, pt, pr, pb, pl, bt, br, bb, bl, s.client_width, s.client_height, s.scroll_height, s.scroll_top]
        .map(f64::from)
}

/// Stand-in measure for unit tests and headless runs without a window: 0.55em per character, 1.2em lines,
/// wrapped at `max_width`, letter spacing added to each character. shortcut: real glyph widths need a renderer; upgrade by installing its measure.
pub(crate) fn fallback_measure(text: &str, font_size: f32, _weight: u16, _line_height: f32, letter_spacing: f32, max_width: Option<f32>) -> (f32, f32) {
    let char_w = font_size * 0.55 + letter_spacing;
    let chars = text.chars().count();
    let per_line = match max_width {
        Some(mw) if mw > 0.0 => ((mw / char_w).floor() as usize).max(1),
        _ => usize::MAX,
    };
    let lines = chars.div_ceil(per_line).max(1);
    ((chars.min(per_line) as f32) * char_w, lines as f32 * font_size * 1.2)
}

/// Evaluates a classic script in sloppy mode, like a browser `<script>`. rquickjs defaults to strict.
fn eval_classic(qctx: &Ctx<'_>, source: &str) -> rquickjs::Result<()> {
    let mut options = EvalOptions::default();
    options.strict = false;
    qctx.eval_with_options::<(), _>(source, options)
}

fn ensure_root_fills_width(el: &mut Element) {
    match el {
        Element::Measured(element, _) | Element::Pointer(element, _) | Element::Anchor(element, _) | Element::Background(element, _) => ensure_root_fills_width(element),
        // A block-level box fills its container. A table or an inline-level box shrinks to fit, as in a browser.
        Element::Div { style, .. } if !style.inline && style.display != aura_core::DisplayMode::Table => {
            if matches!(style.width, aura_core::Val::Auto) {
                style.width = aura_core::Val::Percent(100.0);
            }
        }
        Element::Fragment(items) => {
            for item in items {
                ensure_root_fills_width(item);
            }
        }
        _ => {}
    }
}

pub(crate) fn propagate_text_style(parent_style: &Style, children: Vec<Element>) -> Vec<Element> {
    children
        .into_iter()
        .map(|c| match c {
            Element::Span { mut style, text } => {
                if style.color == Style::default().color {
                    style.color = parent_style.color;
                }
                if (style.font_size - Style::default().font_size).abs() < 0.01 {
                    style.font_size = parent_style.font_size;
                }
                if style.font_weight == Style::default().font_weight {
                    style.font_weight = parent_style.font_weight;
                }
                if parent_style.white_space_nowrap {
                    style.white_space_nowrap = true;
                }
                // A decoration set on a box is drawn through the text inside it, as in a browser.
                style.text_underline |= parent_style.text_underline;
                style.text_line_through |= parent_style.text_line_through;
                Element::Span { style, text }
            }
            Element::Div { mut style, hover_style, ancestor_hover_style, hover_anchor, on_click, children } => {
                if parent_style.white_space_nowrap {
                    style.white_space_nowrap = true;
                    style.flex_shrink = 0.0;
                }
                // CSS does not carry a decoration into an out-of-flow descendant.
                if !style.position_absolute && !style.position_fixed {
                    style.text_underline |= parent_style.text_underline;
                    style.text_line_through |= parent_style.text_line_through;
                }
                // A box's own text takes the box's style, so a weight the box sets is not overwritten by an ancestor's.
                let kids = propagate_text_style(&style, children);
                Element::Div { style, hover_style, ancestor_hover_style, hover_anchor, on_click, children: kids }
            }
            Element::Pointer(inner, spec) if spec.kinds == 0 => {
                let mut inner = propagate_text_style(parent_style, vec![*inner]);
                match inner.pop() {
                    Some(inner) => Element::Pointer(Box::new(inner), spec),
                    None => Element::Fragment(inner),
                }
            }
            other => other,
        })
        .collect()
}

impl Drop for JsEngine {
    fn drop(&mut self) {
        self.ctx.with(|qctx| {
            crate::native_bridge::remove_context(&qctx);
        });
    }
}
