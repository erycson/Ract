//! Native Browser/Web APIs for QuickJS (`rquickjs`, zero WebView):
//! `console`, `performance.now()`, `localStorage`, `setTimeout`, `setInterval`, `requestAnimationFrame`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rquickjs::{Ctx, Function, JsLifetime, Object, Result as QjsResult, TypedArray, Value};
use crate::qjs::{format_error, throw_err, throw_range, throw_type};
use crate::wake::Waker;

struct TimerEntry {
    id: u64,
    cb_id: usize,
    fire_at: Instant,
    interval: Option<Duration>,
}

/// A finished fetch (or OAuth callback), queued by its worker thread for `tick_timers` to deliver.
struct FetchReply {
    id: usize,
    result: Result<HttpReply, String>,
}

struct HttpReply {
    status: u16,
    status_text: String,
    url: String,
    redirected: bool,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// A stylesheet change queued by JS, applied by the engine at its next render.
pub enum CssOp {
    Add(u32, String),
    Remove(u32),
}

struct WebApiState {
    start_time: Instant,
    timers: Vec<TimerEntry>,
    next_timer_id: u64,
    pending_fetches: Arc<Mutex<Vec<FetchReply>>>,
    /// Cancel flags of fetches still running; an entry is removed when its reply is delivered.
    fetch_cancels: HashMap<usize, Arc<AtomicBool>>,
    css_ops: Vec<CssOp>,
    css_next_id: u32,
    base_css_hash: Option<u64>,
    /// The session a reload handed over (see dom_shim's snapshotSession). The frame loop takes it between frames
    /// and builds the engine again.
    reload_state: Option<String>,
}

impl Default for WebApiState {
    fn default() -> Self {
        Self {
            start_time: Instant::now(),
            timers: Vec::new(),
            next_timer_id: 1,
            pending_fetches: Arc::new(Mutex::new(Vec::new())),
            fetch_cancels: HashMap::new(),
            css_ops: Vec::new(),
            css_next_id: 1,
            base_css_hash: None,
            reload_state: None,
        }
    }
}

/// One engine's web state, stored as its runtime userdata. Dropping the engine drops it, so none of
/// its timers, queued replies or CSS ops can reach another engine on the same thread.
struct WebState(RefCell<WebApiState>);

unsafe impl<'js> JsLifetime<'js> for WebState {
    type Changed<'to> = WebState;
}

/// Total size limit in UTF-8 bytes of keys plus values; close to the browsers' 10 MB.
const LOCAL_STORAGE_QUOTA: usize = 10 * 1024 * 1024;
const LOCAL_STORAGE_FILE: &str = "localStorage.bin";
const LOCAL_STORAGE_MAGIC: &[u8; 4] = b"RLS1";

/// One thread's localStorage. With a profile bound, every change is written through to its file.
#[derive(Default)]
struct LocalStorage {
    file: Option<PathBuf>,
    items: HashMap<String, String>,
}

impl LocalStorage {
    fn size(&self) -> usize {
        self.items.iter().map(|(k, v)| k.len() + v.len()).sum()
    }

    /// Ok(false) when the value would exceed the quota; nothing changes then.
    fn set(&mut self, key: String, val: String) -> Result<bool, String> {
        let replaced = self.items.get(&key).map_or(0, |v| key.len() + v.len());
        if self.size() - replaced + key.len() + val.len() > LOCAL_STORAGE_QUOTA {
            return Ok(false);
        }
        let previous = self.items.insert(key.clone(), val);
        if let Err(err) = self.persist() {
            match previous {
                Some(old) => self.items.insert(key, old),
                None => self.items.remove(&key),
            };
            return Err(err);
        }
        Ok(true)
    }

    fn remove(&mut self, key: &str) -> Result<(), String> {
        let Some(previous) = self.items.remove(key) else {
            return Ok(());
        };
        if let Err(err) = self.persist() {
            self.items.insert(key.to_string(), previous);
            return Err(err);
        }
        Ok(())
    }

    fn clear(&mut self) -> Result<(), String> {
        let previous = std::mem::take(&mut self.items);
        if let Err(err) = self.persist() {
            self.items = previous;
            return Err(err);
        }
        Ok(())
    }

    /// shortcut: every change rewrites the whole file, so each setItem costs a full write of the store (bounded by the 10 MB quota); upgrade to an append log if apps write many keys.
    fn persist(&self) -> Result<(), String> {
        let Some(path) = &self.file else {
            return Ok(());
        };
        write_file_atomic(path, &encode_items(&self.items)).map_err(|err| err.to_string())
    }
}

thread_local! {
    /// localStorage is per thread, not per engine: a new engine on the same thread still sees the values an
    /// earlier one wrote, as a browser keeps an origin's storage across page loads.
    static LOCAL_STORAGE: RefCell<LocalStorage> = RefCell::new(LocalStorage::default());
}

/// Binds this thread's localStorage to the file in `profile_dir`, or to memory alone when None. Binding the
/// file already bound keeps the items. A file that cannot be read or decoded is left alone, and the thread
/// stays in memory, so a later write cannot overwrite it.
pub fn bind_local_storage(profile_dir: Option<&Path>) {
    let file = profile_dir.map(|dir| dir.join(LOCAL_STORAGE_FILE));
    LOCAL_STORAGE.with(|s| {
        let mut s = s.borrow_mut();
        if s.file == file {
            return;
        }
        let loaded = match &file {
            Some(path) => load_items(path).map_err(|err| eprintln!("[ract] localStorage stays in memory: {err}")),
            None => Ok(HashMap::new()),
        };
        match loaded {
            Ok(items) => {
                s.file = file;
                s.items = items;
            }
            Err(()) => {
                s.file = None;
                s.items = HashMap::new();
            }
        }
    });
}

/// Binds to the directory named by RACT_PROFILE_DIR, the same directory IndexedDB uses.
pub fn bind_local_storage_from_env() {
    bind_local_storage(profile_dir().as_deref());
}

/// Reads a bound file. A missing file is an empty store; any other failure is an error.
fn load_items(path: &Path) -> Result<HashMap<String, String>, String> {
    match std::fs::read(path) {
        Ok(bytes) => decode_items(&bytes).ok_or_else(|| format!("{} is not a localStorage file", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// Magic, then each key and value as a little-endian u64 length followed by its UTF-8 bytes.
fn encode_items(items: &HashMap<String, String>) -> Vec<u8> {
    let mut out = LOCAL_STORAGE_MAGIC.to_vec();
    for (key, val) in items {
        for part in [key.as_bytes(), val.as_bytes()] {
            out.extend_from_slice(&(part.len() as u64).to_le_bytes());
            out.extend_from_slice(part);
        }
    }
    out
}

/// Parses what `encode_items` wrote. Each length is checked against the bytes left before any slicing.
fn decode_items(bytes: &[u8]) -> Option<HashMap<String, String>> {
    fn field<'a>(rest: &mut &'a [u8]) -> Option<&'a str> {
        let bytes: &'a [u8] = *rest;
        let head: [u8; 8] = bytes.get(..8)?.try_into().ok()?;
        let body = bytes.get(8..)?;
        let len = usize::try_from(u64::from_le_bytes(head)).ok()?;
        if len > body.len() {
            return None;
        }
        let (text, tail) = body.split_at(len);
        *rest = tail;
        std::str::from_utf8(text).ok()
    }
    let mut rest = bytes.strip_prefix(LOCAL_STORAGE_MAGIC)?;
    let mut items = HashMap::new();
    while !rest.is_empty() {
        let key = field(&mut rest)?.to_string();
        let val = field(&mut rest)?.to_string();
        items.insert(key, val);
    }
    Some(items)
}

/// Writes `data` to `path` through a synced temp file beside it, then renames it over `path`, so a crash
/// leaves the old file or the new one, never a partial write.
fn write_file_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    static SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(&temporary)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Runs `f` on the calling engine's state. `install` stores that state before any native that uses it is registered.
fn with_state<R>(ctx: &Ctx<'_>, f: impl FnOnce(&mut WebApiState) -> R) -> R {
    let state = ctx.userdata::<WebState>().expect("web_apis::install stores the state before any native runs");
    let mut st = state.0.borrow_mut();
    f(&mut st)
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

/// The persistent profile directory, from RACT_PROFILE_DIR. Unset means nothing persists.
fn profile_dir() -> Option<PathBuf> {
    std::env::var_os("RACT_PROFILE_DIR").map(PathBuf::from)
}

fn indexed_db_path(name: &str) -> Option<PathBuf> {
    let root = profile_dir()?;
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
    let Some(path) = indexed_db_path(&name) else {
        return Ok(());
    };
    write_file_atomic(&path, data.as_bytes()).map_err(|err| throw_err(&ctx, err.to_string()))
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

fn native_now_ms<'js>(ctx: Ctx<'js>) -> f64 {
    with_state(&ctx, |st| st.start_time.elapsed().as_secs_f64() * 1000.0)
}

fn native_storage_get<'js>(ctx: Ctx<'js>, key: String) -> QjsResult<Value<'js>> {
    let val = LOCAL_STORAGE.with(|s| s.borrow().items.get(&key).cloned());
    Ok(match val {
        Some(v) => rquickjs::String::from_str(ctx, &v)?.into(),
        None => Value::new_null(ctx),
    })
}

/// False when the quota would be exceeded; the JS side throws QuotaExceededError.
fn native_storage_set<'js>(ctx: Ctx<'js>, key: String, val: String) -> QjsResult<bool> {
    LOCAL_STORAGE.with(|s| s.borrow_mut().set(key, val)).map_err(|err| throw_err(&ctx, err))
}

fn native_storage_remove<'js>(ctx: Ctx<'js>, key: String) -> QjsResult<()> {
    LOCAL_STORAGE.with(|s| s.borrow_mut().remove(&key)).map_err(|err| throw_err(&ctx, err))
}

fn native_storage_clear<'js>(ctx: Ctx<'js>) -> QjsResult<()> {
    LOCAL_STORAGE.with(|s| s.borrow_mut().clear()).map_err(|err| throw_err(&ctx, err))
}

fn native_set_timer<'js>(ctx: Ctx<'js>, cb_id: usize, delay_ms: f64, repeat: bool) -> f64 {
    let delay_ms = delay_ms.max(0.0) as u64;
    let id = with_state(&ctx, |st| {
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

fn native_clear_timer<'js>(ctx: Ctx<'js>, id: f64) {
    let id = id as u64;
    with_state(&ctx, |st| st.timers.retain(|t| t.id != id));
}

pub fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    ctx.store_userdata(WebState(RefCell::new(WebApiState::default())))
        .map_err(|_| "web state could not be stored".to_string())?;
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
    reg("__ract_http_abort", Function::new(ctx.clone(), native_http_abort))?;
    reg("__ract_inject_css", Function::new(ctx.clone(), native_inject_css))?;
    reg("__ract_remove_css", Function::new(ctx.clone(), native_remove_css))?;
    reg("__ract_eval_local_css", Function::new(ctx.clone(), native_eval_local_css))?;
    reg("__ract_eval_local_script", Function::new(ctx.clone(), native_eval_local_script))?;
    reg("__ract_open_external", Function::new(ctx.clone(), native_open_external))?;
    reg("__ract_reload", Function::new(ctx.clone(), native_reload))?;
    reg("__ract_oauth_loopback", Function::new(ctx.clone(), native_oauth_loopback))?;
    reg("__ract_cache_open", Function::new(ctx.clone(), crate::service_worker::cache_open))?;
    reg("__ract_cache_has", Function::new(ctx.clone(), crate::service_worker::cache_has))?;
    reg("__ract_cache_drop", Function::new(ctx.clone(), crate::service_worker::cache_drop))?;
    reg("__ract_cache_names", Function::new(ctx.clone(), crate::service_worker::cache_names))?;
    reg("__ract_cache_put", Function::new(ctx.clone(), crate::service_worker::cache_put))?;
    reg("__ract_cache_find", Function::new(ctx.clone(), crate::service_worker::cache_find))?;
    reg("__ract_cache_keys", Function::new(ctx.clone(), crate::service_worker::cache_keys))?;
    reg("__ract_cache_remove", Function::new(ctx.clone(), crate::service_worker::cache_remove))?;
    crate::bridge_media::install(ctx)?;

    ctx.eval::<(), _>(include_str!("web_apis.js"))
        .map_err(|e| format!("Failed to load web_apis.js: {}", format_error(ctx, e)))?;
    crate::segmenter::install(ctx)?;
    crate::subtle::install(ctx)?;
    crate::audio::install(ctx)?;
    crate::service_worker::install(ctx)?;
    Ok(())
}

/// When `tick_timers` next has something to run: now if a reply or a reload is waiting, else when the first timer is due.
/// `None` when it has nothing until another thread queues a reply.
pub(crate) fn next_due(ctx: &Ctx<'_>) -> Option<Instant> {
    with_state(ctx, |st| {
        let replies = st.pending_fetches.lock().is_ok_and(|replies| !replies.is_empty());
        if replies || st.reload_state.is_some() {
            return Some(Instant::now());
        }
        st.timers.iter().map(|timer| timer.fire_at).min()
    })
}

/// Fires any expired `setTimeout` / `setInterval` / `requestAnimationFrame` callbacks.
/// Returns `true` if `globalThis.__ract_dirty` was set by any callback.
pub fn tick_timers(ctx: &Ctx<'_>) -> bool {
    let mut fired_any = false;
    for _round in 0..8 {
        let now = Instant::now();
        let due_cbs: Vec<usize> = with_state(ctx, |st| {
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
                if crate::limits::stopped(ctx) {
                    break;
                }
                let _ = func.call::<_, Value<'_>>((id as i32,));
            }
            crate::qjs::run_jobs(ctx);
        }
    }

    let completed_fetches: Vec<FetchReply> = with_state(ctx, |st| {
        let done = std::mem::take(&mut *st.pending_fetches.lock().unwrap());
        let cancels = &mut st.fetch_cancels;
        // Replies of aborted fetches are dropped; OAuth replies have no cancel flag and always pass.
        done.into_iter()
            .filter(|reply| !cancels.remove(&reply.id).is_some_and(|flag| flag.load(Ordering::SeqCst)))
            .collect()
    });
    if !completed_fetches.is_empty() {
        if std::env::var_os("RACT_DEBUG").is_some() {
            eprintln!("[RACT_DEBUG][POLL_FETCH] n={}", completed_fetches.len());
        }
        fired_any = true;
        if let Ok(func) = ctx.globals().get::<_, Function<'_>>("__ract_invoke_fetch_cb") {
            for reply in completed_fetches {
                if crate::limits::stopped(ctx) {
                    break;
                }
                match fetch_reply_object(ctx, reply.result) {
                    Ok(payload) => {
                        let _ = func.call::<_, Value<'_>>((reply.id as i32, payload));
                    }
                    Err(err) => eprintln!("[ract] fetch reply {} could not be built: {}", reply.id, format_error(ctx, err)),
                }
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
    // The dialog waits for the user, which is not the script running long.
    let picked = match crate::limits::of(&ctx) {
        Some(watch) => watch.blocked(open_image_file_dialog),
        None => open_image_file_dialog(),
    };
    let Some(path) = picked else {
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

/// Bytes of a JS `Uint8Array` argument. The JS side always passes fresh, zero-offset arrays.
fn body_bytes<'js>(ctx: &Ctx<'js>, val: &Value<'js>) -> QjsResult<Vec<u8>> {
    let ta = TypedArray::<u8>::from_value(val.clone()).map_err(|_| throw_type(ctx, "fetch body must be bytes"))?;
    Ok(unsafe { ta.as_bytes() }
        .ok_or_else(|| throw_err(ctx, "Detached Uint8Array"))?
        .to_vec())
}

/// Builds the object `__ract_invoke_fetch_cb` receives: `{ ok, error }` or the full response.
fn fetch_reply_object<'js>(ctx: &Ctx<'js>, result: Result<HttpReply, String>) -> QjsResult<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    match result {
        Ok(reply) => {
            obj.set("ok", true)?;
            obj.set("status", i32::from(reply.status))?;
            obj.set("statusText", reply.status_text)?;
            obj.set("url", reply.url)?;
            obj.set("redirected", reply.redirected)?;
            let flat: Vec<String> = reply.headers.into_iter().flat_map(|(k, v)| [k, v]).collect();
            obj.set("headers", flat)?;
            obj.set("body", TypedArray::<u8>::new_copy(ctx.clone(), &reply.body)?.into_value())?;
        }
        Err(message) => {
            obj.set("ok", false)?;
            obj.set("error", message)?;
        }
    }
    Ok(obj)
}

/// One agent for all fetches: connect timeout only, so long polls are not cut off.
fn http_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        // The ring provider is passed explicitly: ureq would otherwise need aws-lc-rs for its default.
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(Arc::new({ #[allow(deprecated)] let p = rustls::crypto::ring::default_provider(); p }))
            .build();
        ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .tls_config(tls)
                .timeout_connect(Some(Duration::from_secs(30)))
                .timeout_global(None)
                .timeout_recv_response(None)
                .timeout_recv_body(None)
                .max_redirects(10)
                .save_redirect_history(true)
                .http_status_as_error(false)
                .allow_non_standard_methods(true)
                .build(),
        )
    })
}

/// Runs one request on the calling thread. Error statuses are normal replies; only transport failures are `Err`.
fn perform_http_request(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Option<Vec<u8>>,
    cancel: &AtomicBool,
) -> Result<HttpReply, String> {
    use std::io::Read;
    use ureq::ResponseExt;

    let mut builder = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let agent = http_agent();
    let mut response = match body {
        Some(bytes) => agent.run(builder.body(bytes).map_err(|e| e.to_string())?),
        None => agent.run(builder.body(()).map_err(|e| e.to_string())?),
    }
    .map_err(|e| e.to_string())?;

    let status = response.status();
    // shortcut: ureq does not expose the server's reason phrase, so this is the canonical phrase for the code; upgrade if ureq exposes the raw status line.
    let status_text = status.canonical_reason().unwrap_or("").to_string();
    let final_url = response.get_uri().to_string();
    let redirected = response.get_redirect_history().is_some_and(|hops| hops.len() > 1);
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| (name.as_str().to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();

    let mut body = Vec::new();
    let mut reader = response.body_mut().as_reader();
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("fetch was aborted".to_string());
        }
        let read = reader.read(&mut chunk).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Ok(HttpReply {
        status: status.as_u16(),
        status_text,
        url: final_url,
        redirected,
        headers,
        body,
    })
}

/// Whether `url` names the app's virtual origin, `http://localhost` on port 80, where the app's own files live.
/// Scheme and host compare without case, a trailing dot on the host is ignored, and userinfo is skipped. Any other
/// port, and every other host such as 127.0.0.1, is a real server and stays on the network.
fn is_virtual_origin(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let (host, port) = host_port.rsplit_once(':').unwrap_or((host_port, ""));
    scheme.eq_ignore_ascii_case("http")
        && host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
        && (port.is_empty() || port.parse::<u16>() == Ok(80))
}

/// `__ract_http_fetch(url, method, flatHeaders, body, id)`: starts a request; its reply is queued by id.
/// `flatHeaders` is `[name, value, name, value, ...]`; `body` is a `Uint8Array` or `null`.
fn native_http_fetch<'js>(
    ctx: Ctx<'js>,
    url: String,
    method: String,
    headers: Vec<String>,
    body: Value<'js>,
    cb_id: i32,
) -> QjsResult<()> {
    let request_body = if body.is_null() || body.is_undefined() {
        None
    } else {
        Some(body_bytes(&ctx, &body)?)
    };
    let headers: Vec<(String, String)> = headers.chunks_exact(2).map(|pair| (pair[0].clone(), pair[1].clone())).collect();
    let id = cb_id as usize;

    let queue = with_state(&ctx, |st| st.pending_fetches.clone());
    let virtual_origin = is_virtual_origin(&url);
    if virtual_origin || !url.starts_with("http://") && !url.starts_with("https://") {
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
                        if let Ok(bytes) = std::fs::read(&f) {
                            let reply = HttpReply {
                                status: 200,
                                status_text: "OK".to_string(),
                                url: url.clone(),
                                redirected: false,
                                headers: Vec::new(),
                                body: bytes,
                            };
                            if let Ok(mut q) = queue.lock() {
                                q.push(FetchReply { id, result: Ok(reply) });
                            }
                            return Ok(());
                        }
                    }
                }
            }
        }
        if virtual_origin {
            // Nothing is sent: the app's origin has no server behind it, so a miss fails as a refused connection does.
            if let Ok(mut q) = queue.lock() {
                q.push(FetchReply { id, result: Err("connection refused".to_string()) });
            }
            return Ok(());
        }
    }

    let cancel = Arc::new(AtomicBool::new(false));
    with_state(&ctx, |st| {
        st.fetch_cancels.insert(id, Arc::clone(&cancel));
    });
    let waker = Waker::here();
    std::thread::spawn(move || {
        let result = perform_http_request(&url, &method, &headers, request_body, &cancel);
        if std::env::var_os("RACT_DEBUG").is_some() {
            eprintln!("[RACT_DEBUG][HTTP_DONE] id={id} ok={}", result.is_ok());
        }
        if let Ok(mut q) = queue.lock() {
            q.push(FetchReply { id, result });
        }
        waker.wake();
    });
    Ok(())
}

/// `__ract_http_abort(id)`: marks a running fetch cancelled, so its reply is dropped when it finishes.
fn native_http_abort<'js>(ctx: Ctx<'js>, id: i32) {
    // shortcut: a worker blocked connecting or waiting for response headers cannot be interrupted, so its socket stays open until the server answers; upgrade with a client whose blocking calls can be cancelled.
    with_state(&ctx, |st| {
        if let Some(flag) = st.fetch_cancels.get(&(id as usize)) {
            flag.store(true, Ordering::SeqCst);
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
    let id = with_state(ctx, |st| {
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
        with_state(&ctx, |st| {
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
    if with_state(&ctx, |st| st.base_css_hash) == Some(ract_css::fnv1a64(&bytes)) {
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
pub fn take_css_ops(ctx: &Ctx<'_>) -> Vec<CssOp> {
    with_state(ctx, |st| std::mem::take(&mut st.css_ops))
}

/// Records the hash of the CSS the engine was created with, so a link to the same bytes is not injected twice.
pub fn set_base_css_hash(ctx: &Ctx<'_>, hash: u64) {
    with_state(ctx, |st| st.base_css_hash = Some(hash));
}

fn open_url_in_system_browser(url: &str) -> bool {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return false;
    }
    shell_open(url)
}

/// The schemes a script may hand to the OS. An OS protocol handler can run code for other schemes (ms-msdt: and
/// the like), so they stay refused until each one is reviewed.
fn external_url_allowed(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    ["http://", "https://", "mailto:", "tel:", "sms:"].iter().any(|scheme| lower.starts_with(scheme))
}

fn shell_open(url: &str) -> bool {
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
    external_url_allowed(&url) && shell_open(&url)
}

fn native_reload<'js>(ctx: Ctx<'js>, state: String) {
    with_state(&ctx, |st| st.reload_state = Some(state));
}

/// The session a reload asked for, if one did. The frame loop calls this between frames.
pub fn take_reload_request(ctx: &Ctx<'_>) -> Option<String> {
    with_state(ctx, |st| st.reload_state.take())
}

/// Stores the session a new engine starts with, in a global that dom_shim reads once and deletes.
pub fn seed_reload_state(ctx: &Ctx<'_>, state: &str) -> Result<(), String> {
    ctx.globals().set("__ract_reload_state", state).map_err(|e| format_error(ctx, e))
}

#[cfg(test)]
mod tests {
    use super::{external_url_allowed, is_virtual_origin, with_state};

    #[test]
    fn scripts_reach_only_web_and_mail_phone_schemes_of_the_os() {
        for url in ["https://example.com/", "HTTP://example.com", "mailto:a@b.c", "tel:+15550100", "sms:+15550100"] {
            assert!(external_url_allowed(url), "{url} should open");
        }
        for url in ["javascript:void 0", "blob:http://localhost/a", "data:text/html,hi", "file:///C:/x", "ms-msdt:/id x"] {
            assert!(!external_url_allowed(url), "{url} must stay refused");
        }
    }

    #[test]
    fn only_localhost_on_port_80_is_the_virtual_origin() {
        for url in ["http://localhost", "http://localhost/", "HTTP://LocalHost:80/a?b", "http://u:p@localhost/x", "http://localhost./x"] {
            assert!(is_virtual_origin(url), "{url} is the app's own origin");
        }
        for url in ["http://localhost:8080/", "http://127.0.0.1/", "https://localhost/", "http://localhost2/", "http://example.com/localhost/"] {
            assert!(!is_virtual_origin(url), "{url} must reach the network");
        }
    }

    #[test]
    fn a_virtual_origin_miss_is_refused_at_once_and_other_hosts_still_connect() {
        let mut engine = crate::JsEngine::new("").unwrap();
        // A refusal is queued before the call returns. A request that reached the network is queued later, by its thread.
        for (id, url) in [
            (1, "http://localhost/no-such-file.png"),
            (2, "HTTP://LOCALHOST/no-such-file.png"),
            (3, "http://localhost:80/no-such-file.png"),
            (4, "http://localhost"),
            (5, "http://localhost/../no-such-file.png"),
        ] {
            engine.eval_script(&format!("globalThis.__ract_http_fetch(\"{url}\", \"GET\", [], null, {id});")).unwrap();
        }
        let queued = engine.ctx.with(|q| {
            with_state(&q, |st| {
                let fetches = st.pending_fetches.lock().unwrap();
                fetches.iter().map(|r| (r.id, r.result.is_err())).collect::<Vec<_>>()
            })
        });
        for id in 1..=5 {
            assert!(queued.contains(&(id, true)), "fetch {id} was not refused at once: {queued:?}");
        }

        // The same miss through fetch() rejects with the TypeError a refused connection gives.
        engine
            .eval_script(
                r#"
                globalThis.__miss = "pending";
                fetch("http://localhost/no-such-file.png").then(
                    () => { globalThis.__miss = "resolved"; },
                    (e) => { globalThis.__miss = e instanceof TypeError ? "TypeError" : "other"; });
            "#,
            )
            .unwrap();
        for _ in 0..400 {
            engine.tick();
            if engine.eval_script("if (globalThis.__miss === 'pending') throw Error('pending');").is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        engine
            .eval_script("if (globalThis.__miss !== 'TypeError') throw Error('fetch settled as ' + globalThis.__miss);")
            .unwrap();

        // 127.0.0.1 and localhost on another port are real servers: the request reaches the listener.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        for (id, host) in [(6, "127.0.0.1"), (7, "localhost")] {
            engine
                .eval_script(&format!("globalThis.__ract_http_fetch(\"http://{host}:{port}/x\", \"GET\", [], null, {id});"))
                .unwrap();
            // Windows takes about 2 s to give up on ::1 before it tries 127.0.0.1 for localhost, so the
            // wait is for the connection itself, with a deadline far past that.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let mut reached = listener.accept().is_ok();
            while !reached && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
                reached = listener.accept().is_ok();
            }
            assert!(reached, "fetch {id} to http://{host}:{port} never reached its server");
        }
    }
}

fn native_oauth_loopback<'js>(ctx: Ctx<'js>, auth_url_template: String, timeout_ms: i32, cb_id: i32) {
    let queue = with_state(&ctx, |st| st.pending_fetches.clone());
    let cb_id = cb_id as usize;
    let waker = Waker::here();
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
        // The callback URL travels as the body text, so the JS side reads it with response.text().
        let result = res.map(|(status, text)| HttpReply {
            status,
            status_text: "OK".to_string(),
            url: String::new(),
            redirected: false,
            headers: Vec::new(),
            body: text.into_bytes(),
        });
        if let Ok(mut q) = queue.lock() {
            q.push(FetchReply { id: cb_id, result });
        }
        waker.wake();
    });
}
