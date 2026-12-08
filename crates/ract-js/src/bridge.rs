//! Native Rust <-> QuickJS (`rquickjs`) bridge: converts JS VDOM into `aura_core::Element`
//! and dispatches native UI events back into JS callbacks.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use aura_core::{Color, Element, Style};
use rquickjs::context::EvalOptions;
use rquickjs::{Array, Context, Ctx, Function, Runtime, Value};
use ract_css::{apply_property, CssStylesheet};

use crate::bridge_media::{camel_to_kebab, parse_flat_json_str_map};
use crate::qjs::{format_error, val_to_bool, val_to_f64, val_to_str};
use crate::web_apis::CssOp;

pub struct JsEngine {
    pub ctx: Context,
    pub rt: Runtime,
    pub stylesheet: CssStylesheet,
    base_css_len: usize,
    rendered_css: String,
    /// Injected sheets in insertion order, applied after the base CSS and before the rendered tail.
    sheets: Vec<(u32, String)>,
    /// Full stylesheet rebuilds so far. Add-only frames merge in place and do not count.
    pub css_full_rebuilds: usize,
    /// The directory `<img>` srcs resolve against: RACT_PUBLIC_DIR at startup. A test points an engine at its own directory.
    pub(crate) public_dir: Option<std::path::PathBuf>,
    devtools: std::sync::Arc<crate::devtools::DevToolsState>,
}

thread_local! {
    static COMPUTED_PROPS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

impl JsEngine {
    pub fn new(css_source: &str) -> Result<Self, String> {
        Self::new_with_css_cache(css_source, None).map(|(engine, _)| engine)
    }

    pub fn new_with_css_cache(
        css_source: &str,
        css_cache_path: Option<&std::path::Path>,
    ) -> Result<(Self, bool), String> {
        let rt = Runtime::new().map_err(|e| format!("Failed to create QuickJS runtime: {e}"))?;
        rt.set_max_stack_size(8 * 1024 * 1024);
        rt.set_gc_threshold(8 * 1024 * 1024);
        let devtools = crate::devtools::DevToolsState::new();
        let ctx = Context::full(&rt).map_err(|e| format!("Failed to create QuickJS context: {e}"))?;
        ctx.with(|qctx| -> Result<(), String> {
            // Before any script runs, so every SharedArrayBuffer in this runtime uses the shared allocator.
            crate::worker::enable_shared_memory(&qctx);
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

        let (stylesheet, css_hit) = CssStylesheet::parse_cached(css_source, css_cache_path);
        let base_css_len = stylesheet.raw_css_len();
        Ok((
            Self {
                ctx,
                rt,
                stylesheet,
                base_css_len,
                rendered_css: String::new(),
                sheets: Vec::new(),
                css_full_rebuilds: 0,
                public_dir: std::env::var("RACT_PUBLIC_DIR").ok().map(std::path::PathBuf::from),
                devtools,
            },
            css_hit,
        ))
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
        self.ctx.with(|qctx| {
            qctx.globals()
                .get::<_, Value>("__ract_dirty")
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        })
    }

    pub fn tick(&mut self) -> bool {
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
            (f || images || native_cmd || dev_eval || worker_message, dev_eval)
        });
        if fired.1 {
            self.devtools.update_memory(&self.rt);
        }
        fired.0 || self.is_dirty()
    }

    pub fn eval_script(&mut self, script: &str) -> Result<(), String> {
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

        let mut compiled_bytes: Option<Vec<u8>> = None;
        self.ctx.with(|qctx| -> Result<(), String> {
            match crate::qjs::compile_script_bytecode(&qctx, js_code, filename) {
                Ok((val, bytes)) => {
                    compiled_bytes = Some(bytes);
                    crate::qjs::eval_compiled_jsval(&qctx, val)?;
                }
                Err(_) => {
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

    pub fn render_element(&mut self, engine_rc: &Rc<RefCell<JsEngine>>) -> Result<Element, String> {
        let ctx = self.ctx.clone();
        ctx.with(|qctx| self.render_element_in(&qctx, engine_rc))
    }

    fn render_element_in<'js>(
        &mut self,
        qctx: &Ctx<'js>,
        engine_rc: &Rc<RefCell<JsEngine>>,
    ) -> Result<Element, String> {
        let vars_map = qctx
            .eval::<Value<'js>, _>("JSON.stringify(document.documentElement.style._vars || {})")
            .ok()
            .and_then(|v| val_to_str(&v))
            .and_then(|raw| if raw.len() > 2 { parse_flat_json_str_map(&raw) } else { None })
            .unwrap_or_default();
        let theme_opt = qctx
            .eval::<Value<'js>, _>("(document.documentElement.dataset && document.documentElement.dataset.theme) || ''")
            .ok()
            .and_then(|v| val_to_str(&v))
            .filter(|s| !s.is_empty());
        let html_cls = qctx
            .eval::<Value<'js>, _>("document.documentElement.className || ''")
            .ok()
            .and_then(|v| val_to_str(&v))
            .unwrap_or_default();
        let body_cls = qctx
            .eval::<Value<'js>, _>("document.body.className || ''")
            .ok()
            .and_then(|v| val_to_str(&v))
            .unwrap_or_default();
        let root_classes: Vec<String> = html_cls
            .split_whitespace()
            .chain(body_cls.split_whitespace())
            .map(|s| s.to_string())
            .collect();
        self.stylesheet.update_runtime_state(vars_map, theme_opt, root_classes);
        COMPUTED_PROPS.with(|p| {
            let mut props = p.borrow_mut();
            if *props != self.stylesheet.vars {
                *props = self.stylesheet.vars.clone();
            }
        });
        crate::bridge_media::begin_frame(qctx, self.public_dir.as_deref());
        let vdom: Value<'js> = qctx
            .eval("__ract_render_frame()")
            .map_err(|e| format!("JS render error: {}", format_error(qctx, e)))?;

        // Sheets keep insertion order, with the rendered <style> text last. Any change rebuilds from the base CSS,
        // because the merged rule maps cannot drop one sheet's rules in place.
        // shortcut: each change reparses base, sheets and tail in full, once per frame that changes CSS; upgrade when sheets merge without a reparse.
        let css_ops = crate::web_apis::take_css_ops(qctx);
        let rendered_css = qctx
            .globals()
            .get::<_, Value<'js>>("__ract_rendered_styles")
            .ok()
            .and_then(|v| val_to_str(&v))
            .unwrap_or_default();
        if !css_ops.is_empty() || rendered_css != self.rendered_css {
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
                // shortcut: @font-face in an injected sheet is parsed but never loaded, because run_engine_loop registers fonts once at startup; upgrade when fonts load per sheet.
                let layers: Vec<&str> = self
                    .sheets
                    .iter()
                    .map(|(_, css)| css.as_str())
                    .chain(std::iter::once(self.rendered_css.as_str()))
                    .collect();
                self.stylesheet.replace_layers(self.base_css_len, &layers);
            }
        }

        if vdom.is_null() || vdom.is_undefined() {
            return Ok(Element::Fragment(Vec::new()));
        }

        let html_style = self.stylesheet.resolve(
            "html",
            if html_cls.is_empty() { None } else { Some(html_cls.as_str()) },
            None,
        );
        let mut body_style = self.stylesheet.resolve(
            "body",
            if body_cls.is_empty() { None } else { Some(body_cls.as_str()) },
            Some(html_style),
        );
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
        let mut root_el = self.js_to_element(qctx, &vdom, engine_rc, &body_style, &[], 0, "0", None);
        ensure_root_fills_width(&mut root_el);
        if document_mount {
            if body_style.display == aura_core::DisplayMode::Unspecified {
                body_style.display = aura_core::DisplayMode::Block;
            }
            let viewport = Style {
                background_color: body_style.background_color,
                ..Style::default()
            };
            let mut body = Element::div(body_style, None, vec![root_el]);
            ensure_root_fills_width(&mut body);
            return Ok(Element::div(viewport, None, vec![body]));
        }
        Ok(root_el)
    }

    pub fn invoke_callback_unit(&mut self, id: usize) {
        self.ctx.with(|qctx| {
            let v = Value::new_undefined(qctx.clone());
            self.dispatch_callback_in(&qctx, id, v, true);
        });
    }

    pub fn invoke_callback_str(&mut self, id: usize, s: &str) {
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

    pub(crate) fn default_tag_style(
        &self,
        tag: &str,
        inherited_color: Color,
        inherited_font_size: f32,
    ) -> Style {
        let mut s = Style::default();
        s.color = inherited_color;
        s.font_size = match tag {
            "h1" => 28.0,
            "h2" => 22.0,
            "h3" => 18.0,
            _ => inherited_font_size,
        };
        s.font_weight = match tag {
            "h1" | "h2" | "h3" | "strong" | "b" => 700,
            _ => 400,
        };
        if tag.starts_with(|c: char| c.is_ascii_lowercase()) {
            s.content_box = Some(!matches!(tag, "button" | "select" | "table"));
        }
        if matches!(tag, "footer" | "p") {
            s.display = aura_core::DisplayMode::Block;
        }
        if tag == "p" {
            s.margin.top = aura_core::Val::Px(s.font_size);
            s.margin.bottom = aura_core::Val::Px(s.font_size);
        }
        s.inline = matches!(
            tag,
            "a" | "span" | "strong" | "b" | "em" | "i" | "small" | "code" | "kbd" | "label"
        );
        s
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

/// Evaluates a classic script in sloppy mode, like a browser `<script>`. rquickjs defaults to strict.
fn eval_classic(qctx: &Ctx<'_>, source: &str) -> rquickjs::Result<()> {
    let mut options = EvalOptions::default();
    options.strict = false;
    qctx.eval_with_options::<(), _>(source, options)
}

fn ensure_root_fills_width(el: &mut Element) {
    match el {
        Element::Measured(element, _) | Element::Background(element, _) => ensure_root_fills_width(element),
        Element::Div { style, .. } => {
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
                Element::Span { style, text }
            }
            Element::Div { mut style, hover_style, on_click, children } => {
                if parent_style.white_space_nowrap {
                    style.white_space_nowrap = true;
                    style.flex_shrink = 0.0;
                }
                let kids = propagate_text_style(parent_style, children);
                Element::Div { style, hover_style, on_click, children: kids }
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
