//! Native Browser/Web APIs for QuickJS (`rquickjs`, zero WebView):
//! `console`, `performance.now()`, `localStorage`, `setTimeout`, `setInterval`, `requestAnimationFrame`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::{Ctx, Function, Object, Result as QjsResult, TypedArray, Value};
use crate::qjs::{format_error, throw_err, throw_range};

struct TimerEntry {
    id: u64,
    cb_id: usize,
    fire_at: Instant,
    interval: Option<Duration>,
}

type FetchResult = (usize, Result<(u16, String), String>);

/// A stylesheet change queued by JS, applied by the engine at its next render.
pub enum CssOp {
    Add(u32, String),
    Remove(u32),
}

struct WebApiState {
    start_time: Instant,
    storage: HashMap<String, String>,
    timers: Vec<TimerEntry>,
    next_timer_id: u64,
    pending_fetches: Arc<Mutex<Vec<FetchResult>>>,
    css_ops: Vec<CssOp>,
    css_next_id: u32,
    base_css_hash: Option<u64>,
}

impl Default for WebApiState {
    fn default() -> Self {
        Self {
            start_time: Instant::now(),
            storage: HashMap::new(),
            timers: Vec::new(),
            next_timer_id: 1,
            pending_fetches: Arc::new(Mutex::new(Vec::new())),
            css_ops: Vec::new(),
            css_next_id: 1,
            base_css_hash: None,
        }
    }
}

thread_local! {
    static WEB_STATE: RefCell<WebApiState> = RefCell::new(WebApiState::default());
}

fn native_random_bytes<'js>(ctx: Ctx<'js>, len: u32) -> QjsResult<Value<'js>> {
    let len = len as usize;
    if len > 65_536 {
        return Err(throw_range(&ctx, "Random byte quota exceeded"));
    }
    let mut bytes = vec![0; len];
    getrandom::fill(&mut bytes).map_err(|err| throw_err(&ctx, err.to_string()))?;
    Ok(TypedArray::<u8>::new(ctx, bytes)?.into_value())
}

fn native_console(level: String, msg: String) {
    if level == "error" || level == "warn" {
        eprintln!("[ract:{level}] {msg}");
    } else {
        println!("[ract:{level}] {msg}");
    }
}

fn indexed_db_path(name: &str) -> Option<std::path::PathBuf> {
    let root = std::env::var_os("RACT_PROFILE_DIR").map(std::path::PathBuf::from)?;
    // Encode the database name as an opaque filename. A stable full-width
    // hash also accommodates names longer than the filesystem permits.
    let hash = name.as_bytes().iter().fold(0x6c62272e07bb014262b821756295c58du128, |hash, byte| {
        (hash ^ u128::from(*byte)).wrapping_mul(0x0000000001000000000000000000013b)
    });
    Some(root.join("indexeddb").join(format!("{hash:032x}.json")))
}

fn indexed_db_read<'js>(ctx: Ctx<'js>, name: String) -> QjsResult<Value<'js>> {
    let Some(path) = indexed_db_path(&name) else {
        return Ok(Value::new_undefined(ctx));
    };
    match std::fs::read_to_string(path) {
        Ok(value) => Ok(rquickjs::String::from_str(ctx, &value)?.into()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Value::new_null(ctx)),
        Err(err) => Err(throw_err(&ctx, err.to_string())),
    }
}

fn indexed_db_write<'js>(ctx: Ctx<'js>, name: String, data: String) -> QjsResult<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let Some(path) = indexed_db_path(&name) else {
        return Ok(());
    };
    let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)));
    let write = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().expect("profile has a directory"))?;
        let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(&temporary)?;
        file.write_all(data.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, &path)
    })();
    if let Err(err) = write {
        let _ = std::fs::remove_file(&temporary);
        return Err(throw_err(&ctx, err.to_string()));
    }
    Ok(())
}

fn native_read_local_asset<'js>(ctx: Ctx<'js>, raw_url: String) -> QjsResult<Value<'js>> {
    let rel = raw_url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches('/');
    let relative = std::path::Path::new(rel);
    if rel.is_empty() || relative.components().any(|component| {
        !matches!(component, std::path::Component::Normal(_) | std::path::Component::CurDir)
    }) {
        return Ok(Value::new_null(ctx));
    }
    let mut roots = Vec::new();
    if let Ok(base) = std::env::var("RACT_PUBLIC_DIR") {
        let b = std::path::PathBuf::from(base);
        roots.push(b.join("public"));
        roots.insert(0, b);
    }
    roots.push(std::path::PathBuf::from("."));
    roots.push(std::path::PathBuf::from("public"));
    for root in roots {
        let Ok(root) = root.canonicalize() else { continue };
        let Ok(file) = root.join(relative).canonicalize() else { continue };
        if file.starts_with(&root) {
            if let Ok(bytes) = std::fs::read(file) {
                return Ok(TypedArray::<u8>::new(ctx, bytes)?.into_value());
            }
        }
    }
    Ok(Value::new_null(ctx))
}

fn native_now_ms() -> f64 {
    WEB_STATE.with(|s| s.borrow().start_time.elapsed().as_secs_f64() * 1000.0)
}

fn native_storage_get<'js>(ctx: Ctx<'js>, key: String) -> QjsResult<Value<'js>> {
    let val = WEB_STATE.with(|s| s.borrow().storage.get(&key).cloned());
    Ok(match val {
        Some(v) => rquickjs::String::from_str(ctx, &v)?.into(),
        None => Value::new_null(ctx),
    })
}

fn native_storage_set(key: String, val: String) {
    WEB_STATE.with(|s| s.borrow_mut().storage.insert(key, val));
}

fn native_storage_remove(key: String) {
    WEB_STATE.with(|s| s.borrow_mut().storage.remove(&key));
}

fn native_storage_clear() {
    WEB_STATE.with(|s| s.borrow_mut().storage.clear());
}

fn native_set_timer(cb_id: usize, delay_ms: f64, repeat: bool) -> f64 {
    let delay_ms = delay_ms.max(0.0) as u64;
    let id = WEB_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let id = st.next_timer_id;
        st.next_timer_id += 1;
        let dur = Duration::from_millis(delay_ms);
        st.timers.push(TimerEntry {
            id,
            cb_id,
            fire_at: Instant::now() + dur,
            interval: if repeat { Some(dur.max(Duration::from_millis(16))) } else { None },
        });
        id
    });
    id as f64
}

fn native_clear_timer(id: f64) {
    let id = id as u64;
    WEB_STATE.with(|s| s.borrow_mut().timers.retain(|t| t.id != id));
}

pub fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let globals = ctx.globals();
    let reg = |name: &str, f: rquickjs::Result<Function<'js>>| -> Result<(), String> {
        let func = f.map_err(|e| format_error(ctx, e))?;
        globals.set(name, func).map_err(|e| format_error(ctx, e))
    };
    reg("__ract_idb_read", Function::new(ctx.clone(), indexed_db_read))?;
    reg("__ract_idb_write", Function::new(ctx.clone(), indexed_db_write))?;
    crate::wasm::install(ctx)?;
    crate::worker::install(ctx)?;
    reg("__ract_random_bytes", Function::new(ctx.clone(), native_random_bytes))?;
    reg("__ract_console", Function::new(ctx.clone(), native_console))?;
    reg("__ract_read_local_asset", Function::new(ctx.clone(), native_read_local_asset))?;
    reg("__ract_now_ms", Function::new(ctx.clone(), native_now_ms))?;
    reg("__ract_storage_get", Function::new(ctx.clone(), native_storage_get))?;
    reg("__ract_storage_set", Function::new(ctx.clone(), native_storage_set))?;
    reg("__ract_storage_remove", Function::new(ctx.clone(), native_storage_remove))?;
    reg("__ract_storage_clear", Function::new(ctx.clone(), native_storage_clear))?;
    reg("__ract_set_timer", Function::new(ctx.clone(), native_set_timer))?;
    reg("__ract_clear_timer", Function::new(ctx.clone(), native_clear_timer))?;
    reg("__ract_pick_image_file", Function::new(ctx.clone(), native_pick_image_file))?;
    reg("__ract_http_fetch", Function::new(ctx.clone(), native_http_fetch))?;
    reg("__ract_inject_css", Function::new(ctx.clone(), native_inject_css))?;
    reg("__ract_remove_css", Function::new(ctx.clone(), native_remove_css))?;
    reg("__ract_eval_local_css", Function::new(ctx.clone(), native_eval_local_css))?;
    reg("__ract_eval_local_script", Function::new(ctx.clone(), native_eval_local_script))?;
    reg("__ract_open_external", Function::new(ctx.clone(), native_open_external))?;
    reg("__ract_oauth_loopback", Function::new(ctx.clone(), native_oauth_loopback))?;
    reg("__ract_media_cmd", Function::new(ctx.clone(), native_media_cmd))?;

    ctx.eval::<(), _>(include_str!("web_apis.js"))
        .map_err(|e| format!("Failed to load web_apis.js: {}", format_error(ctx, e)))?;
    crate::segmenter::install(ctx)?;
    crate::subtle::install(ctx)?;
    Ok(())
}

/// Fires any expired `setTimeout` / `setInterval` / `requestAnimationFrame` callbacks.
/// Returns `true` if `globalThis.__ract_dirty` was set by any callback.
pub fn tick_timers(ctx: &Ctx<'_>) -> bool {
    let mut fired_any = false;
    for _round in 0..8 {
        let now = Instant::now();
        let due_cbs: Vec<usize> = WEB_STATE.with(|s| {
            let mut st = s.borrow_mut();
            let mut due = Vec::new();
            let mut remaining = Vec::with_capacity(st.timers.len());
            for mut t in st.timers.drain(..) {
                if t.fire_at <= now {
                    due.push(t.cb_id);
                    if let Some(iv) = t.interval {
                        t.fire_at = now + iv;
                        remaining.push(t);
                    }
                } else {
                    remaining.push(t);
                }
            }
            st.timers = remaining;
            due
        });

        if due_cbs.is_empty() {
            break;
        }
        fired_any = true;
        if let Ok(func) = ctx.globals().get::<_, Function<'_>>("__ract_invoke_timer_cb") {
            for id in due_cbs {
                let _ = func.call::<_, Value<'_>>((id as i32,));
            }
            crate::qjs::run_jobs(ctx);
        }
    }

    let completed_fetches: Vec<FetchResult> = WEB_STATE.with(|s| {
        let st = s.borrow();
        let mut q = st.pending_fetches.lock().unwrap();
        std::mem::take(&mut *q)
    });
    if !completed_fetches.is_empty() {
        if std::env::var_os("RACT_DEBUG").is_some() {
            eprintln!("[RACT_DEBUG][POLL_FETCH] n={}", completed_fetches.len());
        }
        fired_any = true;
        if let Ok(func) = ctx.globals().get::<_, Function<'_>>("__ract_invoke_fetch_cb") {
            for (id, res) in completed_fetches {
                let (ok, status, body) = match res {
                    Ok((st, b)) => (true, st as i32, b),
                    Err(e) => (false, 0, e),
                };
                let _ = func.call::<_, Value<'_>>((id as i32, ok, status, body));
            }
            crate::qjs::run_jobs(ctx);
        }
    }

    if !fired_any {
        return false;
    }

    ctx.globals()
        .get::<_, Value<'_>>("__ract_dirty")
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) & 63] as char);
        out.push(TABLE[(n >> 12) & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n & 63] as char } else { '=' });
    }
    out
}

#[cfg(windows)]
fn open_image_file_dialog() -> Option<String> {
    std::thread::spawn(|| {
        #[repr(C)]
        struct OpenFileNameW {
            l_struct_size: u32,
            hwnd_owner: usize,
            h_instance: usize,
            lpstr_filter: *const u16,
            lpstr_custom_filter: *mut u16,
            n_max_custom_filter: u32,
            n_filter_index: u32,
            lpstr_file: *mut u16,
            n_max_file: u32,
            lpstr_file_title: *mut u16,
            n_max_file_title: u32,
            lpstr_initial_dir: *const u16,
            lpstr_title: *const u16,
            flags: u32,
            n_file_offset: u16,
            n_file_extension: u16,
            lpstr_def_ext: *const u16,
            l_cust_data: isize,
            lpfn_hook: usize,
            lp_template_name: *const u16,
            pv_reserved: usize,
            dw_reserved: u32,
            flags_ex: u32,
        }
        #[link(name = "comdlg32")]
        extern "system" {
            fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
        }
        #[link(name = "ole32")]
        extern "system" {
            fn CoInitializeEx(pv_reserved: *mut core::ffi::c_void, dw_coinit: u32) -> i32;
            fn CoUninitialize();
        }
        unsafe {
            let _ = CoInitializeEx(std::ptr::null_mut(), 2); // COINIT_APARTMENTTHREADED
        }
        let filter: Vec<u16> = "Image Files (*.png;*.jpg;*.jpeg;*.webp;*.gif)\0*.png;*.jpg;*.jpeg;*.webp;*.gif\0All Files\0*.*\0\0"
            .encode_utf16()
            .collect();
        let mut file_buf = vec![0u16; 4096];
        let mut ofn = OpenFileNameW {
            l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: 0,
            h_instance: 0,
            lpstr_filter: filter.as_ptr(),
            lpstr_custom_filter: std::ptr::null_mut(),
            n_max_custom_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: std::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: std::ptr::null(),
            lpstr_title: std::ptr::null(),
            flags: 0x0008_1808, // OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: std::ptr::null(),
            l_cust_data: 0,
            lpfn_hook: 0,
            lp_template_name: std::ptr::null(),
            pv_reserved: 0,
            dw_reserved: 0,
            flags_ex: 0,
        };
        let ok = unsafe { GetOpenFileNameW(&mut ofn) };
        unsafe {
            CoUninitialize();
        }
        if ok == 0 {
            return None;
        }
        let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        Some(String::from_utf16_lossy(&file_buf[..end]))
    })
    .join()
    .ok()
    .flatten()
}

#[cfg(not(windows))]
fn open_image_file_dialog() -> Option<String> {
    None
}

fn native_pick_image_file<'js>(ctx: Ctx<'js>) -> QjsResult<Value<'js>> {
    let Some(path) = open_image_file_dialog() else {
        return Ok(Value::new_null(ctx));
    };
    let path = std::path::Path::new(&path);
    let Ok(bytes) = std::fs::read(path) else {
        return Ok(Value::new_null(ctx));
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mime = image::guess_format(&bytes).map(|format| format.to_mime_type()).unwrap_or("");
    let data_url = format!("data:{mime};base64,{}", encode_base64(&bytes));
    let obj = Object::new(ctx.clone())?;
    obj.set("name", name.as_ref())?;
    obj.set("type", mime)?;
    obj.set("size", bytes.len() as f64)?;
    obj.set("__dataUrl", data_url)?;
    Ok(obj.into_value())
}

fn native_eval_local_script<'js>(ctx: Ctx<'js>, url: String) -> bool {
    let rel = url
        .strip_prefix("http://localhost/")
        .unwrap_or(&url)
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches("./")
        .trim_start_matches('/');
    if rel.is_empty() || rel.contains("..") {
        return false;
    }
    let mut roots = Vec::new();
    if let Ok(base) = std::env::var("RACT_PUBLIC_DIR") {
        let b = std::path::PathBuf::from(base);
        roots.push(b.clone());
        roots.push(b.join("public"));
    }
    roots.push(std::path::PathBuf::from("."));
    roots.push(std::path::PathBuf::from("public"));
    for root in roots {
        if let (Ok(r), Ok(f)) = (root.canonicalize(), root.join(rel).canonicalize()) {
            if f.starts_with(&r) {
                if let Ok(bytes) = std::fs::read(&f) {
                    if let Err(err) = ctx.eval::<(), _>(bytes) {
                        eprintln!("[RACT_DEBUG][SCRIPT_EVAL_ERR] {rel}: {}", format_error(&ctx, err));
                    }
                    return true;
                }
            }
        }
    }
    false
}

fn native_http_fetch<'js>(
    url: String,
    method: String,
    headers_json: String,
    body: Value<'js>,
    cb_id: i32,
) {
    let body_str = if body.is_null() || body.is_undefined() {
        None
    } else {
        crate::qjs::val_to_str(&body)
    };
    let cb_id = cb_id as usize;

    let queue = WEB_STATE.with(|s| s.borrow().pending_fetches.clone());
    if !url.starts_with("http://") && !url.starts_with("https://") || url.starts_with("http://localhost/") {
        let rel = url
            .strip_prefix("http://localhost/")
            .unwrap_or(&url)
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_start_matches("./")
            .trim_start_matches('/');
        if !rel.is_empty() && !rel.contains("..") {
            let mut roots = Vec::new();
            if let Ok(base) = std::env::var("RACT_PUBLIC_DIR") {
                let b = std::path::PathBuf::from(base);
                roots.push(b.clone());
                roots.push(b.join("public"));
            }
            roots.push(std::path::PathBuf::from("."));
            roots.push(std::path::PathBuf::from("public"));
            for root in roots {
                if let (Ok(r), Ok(f)) = (root.canonicalize(), root.join(rel).canonicalize()) {
                    if f.starts_with(&r) {
                        if let Ok(text) = std::fs::read_to_string(&f) {
                            if let Ok(mut q) = queue.lock() {
                                q.push((cb_id, Ok((200, text))));
                            }
                            return;
                        }
                    }
                }
            }
        }
    }
    std::thread::spawn(move || {
        let mut cmd = if cfg!(windows) {
            std::process::Command::new("C:\\Windows\\System32\\curl.exe")
        } else {
            std::process::Command::new("curl")
        };
        cmd.arg("-sS").arg("-L").arg("--connect-timeout").arg("3").arg("-m").arg("6");
        if !method.is_empty() && method != "GET" {
            cmd.arg("-X").arg(&method);
        }
        if headers_json.starts_with('[') {
            let trimmed = headers_json.trim_matches(|c| c == '[' || c == ']');
            for pair in trimmed.split("],[") {
                let p = pair.trim_matches(|c| c == '[' || c == ']');
                if let Some((k, v)) = p.split_once("\",\"") {
                    let hk = k.trim_matches('"');
                    let hv = v.trim_matches('"');
                    if !hk.is_empty() {
                        cmd.arg("-H").arg(format!("{hk}: {hv}"));
                    }
                }
            }
        }
        if let Some(b) = body_str {
            cmd.arg("--data-raw").arg(b);
        }
        cmd.arg("-w").arg("\n__RACT_STATUS__:%{http_code}").arg("--url").arg(&url);

        let res = match cmd.output() {
            Ok(out) => {
                if !out.status.success() {
                    let message = String::from_utf8_lossy(&out.stderr);
                    Err(message.trim().to_string())
                } else {
                    let text = String::from_utf8_lossy(&out.stdout).to_string();
                    if let Some((body_part, code_part)) = text.rsplit_once("\n__RACT_STATUS__:") {
                        let status = code_part.trim().parse::<u16>().unwrap_or(0);
                        if status == 0 {
                            Err("Network error".to_string())
                        } else {
                            Ok((status, body_part.to_string()))
                        }
                    } else {
                        Ok((200, text))
                    }
                }
            }
            Err(e) => Err(format!("{e}")),
        };
        if std::env::var_os("RACT_DEBUG").is_some() {
            eprintln!("[RACT_DEBUG][HTTP_DONE] id={cb_id} ok={}", res.is_ok());
        }
        if let Ok(mut q) = queue.lock() {
            q.push((cb_id, res));
        }
    });
}

/// Queues a sheet and returns its id. Empty CSS injects nothing and returns 0, which removal ignores.
fn native_inject_css<'js>(ctx: Ctx<'js>, css: String) -> u32 {
    if css.trim().is_empty() {
        return 0;
    }
    queue_css_add(&ctx, css)
}

fn queue_css_add(ctx: &Ctx<'_>, css: String) -> u32 {
    let id = WEB_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let id = st.css_next_id;
        st.css_next_id += 1;
        st.css_ops.push(CssOp::Add(id, css));
        id
    });
    mark_css_dirty(ctx);
    id
}

/// Removes a sheet from `__ract_inject_css` or `__ract_eval_local_css`. Id 0 is the runner's own CSS and stays.
fn native_remove_css<'js>(ctx: Ctx<'js>, id: u32) {
    if id != 0 {
        WEB_STATE.with(|s| {
            let mut st = s.borrow_mut();
            // An add still waiting for the next render is cancelled instead of queuing a removal.
            match st.css_ops.iter().position(|op| matches!(op, CssOp::Add(added, _) if *added == id)) {
                Some(at) => {
                    st.css_ops.remove(at);
                }
                None => st.css_ops.push(CssOp::Remove(id)),
            }
        });
    }
    mark_css_dirty(&ctx);
}

/// Injects the file a head `<link rel=stylesheet>` names. Returns its sheet id, 0 when the bytes equal the
/// runner's own CSS (already applied), or -1 when the file cannot be read.
fn native_eval_local_css<'js>(ctx: Ctx<'js>, href: String) -> i32 {
    let path = href.strip_prefix("http://localhost/").unwrap_or(&href);
    if path.contains("://") || path.starts_with("data:") {
        return -1;
    }
    let rel = path.split(['?', '#']).next().unwrap_or("").trim_start_matches('/');
    let relative = std::path::Path::new(rel);
    if rel.is_empty()
        || relative.components().any(|component| {
            !matches!(component, std::path::Component::Normal(_) | std::path::Component::CurDir)
        })
    {
        return -1;
    }
    let Some(bytes) = read_local_file(relative) else {
        return -1;
    };
    if WEB_STATE.with(|s| s.borrow().base_css_hash) == Some(ract_css::fnv1a64(&bytes)) {
        // shortcut: the runner's own CSS is applied at creation, so a link to the same bytes can be neither disabled nor removed (theme switching between it and another sheet keeps the base rules), upgrade when the base sheet is a removable layer.
        return 0;
    }
    // shortcut: relative url(...) inside the file resolves against the app root, not the file's directory (ract-css has no base-URL hook), upgrade when ract-css takes a base URL.
    queue_css_add(&ctx, String::from_utf8_lossy(&bytes).into_owned()) as i32
}

/// Same roots and containment check as `native_read_local_asset`.
fn read_local_file(relative: &std::path::Path) -> Option<Vec<u8>> {
    let mut roots = Vec::new();
    if let Ok(base) = std::env::var("RACT_PUBLIC_DIR") {
        let b = std::path::PathBuf::from(base);
        roots.push(b.join("public"));
        roots.insert(0, b);
    }
    roots.push(std::path::PathBuf::from("."));
    roots.push(std::path::PathBuf::from("public"));
    for root in roots {
        let Ok(root) = root.canonicalize() else { continue };
        let Ok(file) = root.join(relative).canonicalize() else { continue };
        if file.starts_with(&root) {
            if let Ok(bytes) = std::fs::read(file) {
                return Some(bytes);
            }
        }
    }
    None
}

fn mark_css_dirty(ctx: &Ctx<'_>) {
    let _ = ctx.globals().set("__ract_dirty", true);
}

/// Takes the sheet changes queued since the last render, in call order.
pub fn take_css_ops() -> Vec<CssOp> {
    WEB_STATE.with(|s| std::mem::take(&mut s.borrow_mut().css_ops))
}

/// Records the hash of the CSS the engine was created with, so a link to the same bytes is not injected twice.
pub fn set_base_css_hash(hash: u64) {
    WEB_STATE.with(|s| s.borrow_mut().base_css_hash = Some(hash));
}

fn open_url_in_system_browser(url: &str) -> bool {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return false;
    }
    #[cfg(windows)]
    {
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        false
    }
}

fn native_open_external(url: String) -> bool {
    open_url_in_system_browser(&url)
}

fn native_oauth_loopback(auth_url_template: String, timeout_ms: i32, cb_id: i32) {
    let queue = WEB_STATE.with(|s| s.borrow().pending_fetches.clone());
    let cb_id = cb_id as usize;
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let res = (|| -> Result<(u16, String), String> {
            let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            let redirect_uri = format!("http://127.0.0.1:{port}/callback");
            let auth_url = auth_url_template.replace("{redirect_uri}", &redirect_uri);
            if !open_url_in_system_browser(&auth_url) {
                return Err("Failed to open system browser for OAuth".to_string());
            }
            let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(5_000) as u64);
            listener.set_nonblocking(true).map_err(|e| e.to_string())?;
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/callback");
                        let body = "<!doctype html><html><body style='font-family:sans-serif;background:#0b0f14;color:#f1f5f9;display:grid;place-items:center;height:100vh'><div><h2>Authentication complete</h2><p>You can close this tab and return to the app.</p></div></body></html>";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        return Ok((200, format!("http://127.0.0.1:{port}{path}")));
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            return Err("OAuth loopback timed out".to_string());
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(e) => return Err(e.to_string()),
                }
            }
        })();
        if let Ok(mut q) = queue.lock() {
            q.push((cb_id, res));
        }
    });
}

fn resolve_local_media_path(src: &str) -> Option<std::path::PathBuf> {
    if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
        return None;
    }
    let rel = src.split(['?', '#']).next().unwrap_or("").trim_start_matches('/');
    if rel.is_empty() || rel.contains("..") {
        return None;
    }
    let mut roots = Vec::new();
    if let Ok(base) = std::env::var("RACT_PUBLIC_DIR") {
        roots.push(std::path::PathBuf::from(base));
    }
    roots.push(std::path::PathBuf::from("."));
    for r in roots {
        let p = r.join(rel);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn native_media_cmd(id: i32, action: String, arg: String) -> bool {
    #[cfg(windows)]
    {
        #[link(name = "winmm")]
        extern "system" {
            fn mciSendStringW(
                lpszCommand: *const u16,
                lpszReturnString: *mut u16,
                cchReturn: u32,
                hwndCallback: *mut core::ffi::c_void,
            ) -> u32;
        }
        let alias = format!("ract_media_{id}");
        let cmd = match action.as_str() {
            "open" => {
                let path = resolve_local_media_path(&arg)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or(arg);
                format!("open \"{path}\" alias {alias}")
            }
            "play" => format!("play {alias}"),
            "pause" => format!("pause {alias}"),
            "stop" => format!("stop {alias}"),
            "close" => format!("close {alias}"),
            "volume" => {
                let vol = arg.parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0);
                format!("setaudio {alias} volume to {}", (vol * 1000.0) as u32)
            }
            _ => return false,
        };
        let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
        let rc = unsafe { mciSendStringW(wide.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut()) };
        rc == 0
    }
    #[cfg(not(windows))]
    {
        let _ = (id, action, arg);
        false
    }
}
