use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rquickjs::function::Func;
use rquickjs::{qjs, ArrayBuffer, Ctx, Result as QjsResult, TypedArray, Value};

use crate::qjs::{format_error, throw_err};

/// Value exchanged between JavaScript and native Rust command handlers.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Bytes(Vec<u8>),
    Json(String),
}

impl From<()> for NativeValue {
    fn from(_: ()) -> Self {
        Self::Null
    }
}

impl From<bool> for NativeValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<f64> for NativeValue {
    fn from(v: f64) -> Self {
        Self::Number(v)
    }
}

impl From<i32> for NativeValue {
    fn from(v: i32) -> Self {
        Self::Number(f64::from(v))
    }
}

impl From<i64> for NativeValue {
    fn from(v: i64) -> Self {
        Self::Number(v as f64)
    }
}

impl From<u32> for NativeValue {
    fn from(v: u32) -> Self {
        Self::Number(f64::from(v))
    }
}

impl From<u64> for NativeValue {
    fn from(v: u64) -> Self {
        Self::Number(v as f64)
    }
}

impl From<usize> for NativeValue {
    fn from(v: usize) -> Self {
        Self::Number(v as f64)
    }
}

impl From<String> for NativeValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl From<&str> for NativeValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}

impl From<Vec<u8>> for NativeValue {
    fn from(v: Vec<u8>) -> Self {
        Self::Bytes(v)
    }
}

impl From<&[u8]> for NativeValue {
    fn from(v: &[u8]) -> Self {
        Self::Bytes(v.to_vec())
    }
}

pub type SyncCommandHandler = Box<dyn FnMut(NativeValue) -> Result<NativeValue, String> + 'static>;
pub type AsyncCommandHandler =
    Arc<dyn Fn(NativeValue) -> Result<NativeValue, String> + Send + Sync + 'static>;

type PendingQueue = Arc<Mutex<Vec<(i32, Result<NativeValue, String>)>>>;

struct RuntimeCommands {
    sync: HashMap<String, SyncCommandHandler>,
    async_cmds: HashMap<String, AsyncCommandHandler>,
    pending: PendingQueue,
}

impl Default for RuntimeCommands {
    fn default() -> Self {
        Self {
            sync: HashMap::new(),
            async_cmds: HashMap::new(),
            pending: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

thread_local! {
    static COMMANDS: RefCell<HashMap<usize, RuntimeCommands>> = RefCell::new(HashMap::new());
}

fn rt_key(ctx: &Ctx<'_>) -> usize {
    unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) as usize }
}

pub(crate) fn remove_context(ctx: &Ctx<'_>) {
    let key = rt_key(ctx);
    COMMANDS.with(|c| {
        c.borrow_mut().remove(&key);
    });
}

pub(crate) fn register_sync<F>(ctx: &Ctx<'_>, name: String, handler: F)
where
    F: FnMut(NativeValue) -> Result<NativeValue, String> + 'static,
{
    let key = rt_key(ctx);
    COMMANDS.with(|c| {
        c.borrow_mut()
            .entry(key)
            .or_default()
            .sync
            .insert(name, Box::new(handler));
    });
}

pub(crate) fn register_async<F>(ctx: &Ctx<'_>, name: String, handler: F)
where
    F: Fn(NativeValue) -> Result<NativeValue, String> + Send + Sync + 'static,
{
    let key = rt_key(ctx);
    COMMANDS.with(|c| {
        c.borrow_mut()
            .entry(key)
            .or_default()
            .async_cmds
            .insert(name, Arc::new(handler));
    });
}

fn js_to_native<'js>(ctx: &Ctx<'js>, val: Value<'js>) -> QjsResult<NativeValue> {
    if val.is_null() || val.is_undefined() {
        return Ok(NativeValue::Null);
    }
    if let Some(b) = val.as_bool() {
        return Ok(NativeValue::Bool(b));
    }
    if let Some(n) = val.as_number() {
        return Ok(NativeValue::Number(n));
    }
    if let Some(s) = val.as_string() {
        return Ok(NativeValue::String(s.to_string()?));
    }
    if let Ok(ta) = TypedArray::<u8>::from_value(val.clone()) {
        if let Some(bytes) = unsafe { ta.as_bytes() } {
            return Ok(NativeValue::Bytes(bytes.to_vec()));
        }
    }
    if let Some(ab) = ArrayBuffer::from_value(val.clone()) {
        if let Some(bytes) = unsafe { ab.as_bytes() } {
            return Ok(NativeValue::Bytes(bytes.to_vec()));
        }
    }
    match ctx.json_stringify(val)? {
        Some(s) => Ok(NativeValue::Json(s.to_string()?)),
        None => Ok(NativeValue::Null),
    }
}

fn native_to_js<'js>(ctx: &Ctx<'js>, val: NativeValue) -> QjsResult<Value<'js>> {
    match val {
        NativeValue::Null => Ok(Value::new_undefined(ctx.clone())),
        NativeValue::Bool(b) => Ok(Value::new_bool(ctx.clone(), b)),
        NativeValue::Number(n) => Ok(Value::new_float(ctx.clone(), n)),
        NativeValue::String(s) => Ok(rquickjs::String::from_str(ctx.clone(), &s)?.into_value()),
        NativeValue::Bytes(bytes) => {
            let ta = TypedArray::<u8>::new_copy(ctx.clone(), &bytes)?;
            Ok(ta.into_value())
        }
        NativeValue::Json(json) => ctx.json_parse(json),
    }
}

fn invoke_sync_js<'js>(ctx: Ctx<'js>, cmd: String, arg: Value<'js>) -> QjsResult<Value<'js>> {
    let payload = js_to_native(&ctx, arg)?;
    let key = rt_key(&ctx);
    let outcome = COMMANDS.with(|c| {
        let mut map = c.borrow_mut();
        let Some(rt_cmds) = map.get_mut(&key) else {
            return Err(format!("Unknown native command: {cmd}"));
        };
        if let Some(handler) = rt_cmds.sync.get_mut(&cmd) {
            handler(payload)
        } else if rt_cmds.async_cmds.contains_key(&cmd) {
            Err(format!(
                "Async command '{cmd}' must be called with await Ract.invoke()"
            ))
        } else {
            Err(format!("Unknown native command: {cmd}"))
        }
    });
    match outcome {
        Ok(val) => native_to_js(&ctx, val),
        Err(msg) => Err(throw_err(&ctx, msg)),
    }
}

fn invoke_async_js<'js>(
    ctx: Ctx<'js>,
    cmd: String,
    arg: Value<'js>,
    cb_id: i32,
) -> QjsResult<()> {
    let mut payload = Some(js_to_native(&ctx, arg)?);
    let key = rt_key(&ctx);

    enum Dispatch {
        Async(AsyncCommandHandler, PendingQueue),
        SyncImmediate(Result<NativeValue, String>, PendingQueue),
        Missing(PendingQueue),
    }

    let dispatch = COMMANDS.with(|c| {
        let mut map = c.borrow_mut();
        let rt_cmds = map.entry(key).or_default();
        if let Some(handler) = rt_cmds.async_cmds.get(&cmd) {
            Dispatch::Async(Arc::clone(handler), Arc::clone(&rt_cmds.pending))
        } else if let Some(handler) = rt_cmds.sync.get_mut(&cmd) {
            let res = handler(payload.take().unwrap());
            Dispatch::SyncImmediate(res, Arc::clone(&rt_cmds.pending))
        } else {
            Dispatch::Missing(Arc::clone(&rt_cmds.pending))
        }
    });

    match dispatch {
        Dispatch::Async(handler, pending) => {
            let arg = payload.take().unwrap();
            let waker = crate::wake::Waker::here();
            std::thread::spawn(move || {
                let res = handler(arg);
                if let Ok(mut q) = pending.lock() {
                    q.push((cb_id, res));
                }
                waker.wake();
            });
        }
        Dispatch::SyncImmediate(res, pending) => {
            if let Ok(mut q) = pending.lock() {
                q.push((cb_id, res));
            }
        }
        Dispatch::Missing(pending) => {
            if let Ok(mut q) = pending.lock() {
                q.push((cb_id, Err(format!("Unknown native command: {cmd}"))));
            }
        }
    }
    Ok(())
}

/// Whether `poll` has a result to deliver.
pub(crate) fn waiting(ctx: &Ctx<'_>) -> bool {
    COMMANDS.with(|c| {
        let commands = c.borrow();
        commands.get(&rt_key(ctx)).is_some_and(|cmds| cmds.pending.lock().is_ok_and(|queue| !queue.is_empty()))
    })
}

pub(crate) fn poll(ctx: &Ctx<'_>) -> bool {
    let key = rt_key(ctx);
    let items: Vec<(i32, Result<NativeValue, String>)> = COMMANDS.with(|c| {
        let map = c.borrow();
        let Some(rt_cmds) = map.get(&key) else {
            return Vec::new();
        };
        let mut q = rt_cmds.pending.lock().unwrap();
        std::mem::take(&mut *q)
    });
    if items.is_empty() {
        return false;
    }
    if let Ok(func) = ctx
        .globals()
        .get::<_, rquickjs::Function<'_>>("__ract_resolve_command")
    {
        for (id, res) in items {
            if crate::limits::stopped(ctx) {
                break;
            }
            match res {
                Ok(val) => {
                    if let Ok(js_val) = native_to_js(ctx, val) {
                        let _ = func.call::<_, Value<'_>>((id, true, js_val));
                    }
                }
                Err(msg) => {
                    let _ = func.call::<_, Value<'_>>((id, false, msg));
                }
            }
        }
        crate::qjs::run_jobs(ctx);
    }
    true
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let g = ctx.globals();
    g.set("__ract_invoke_sync", Func::from(invoke_sync_js))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_invoke_async", Func::from(invoke_async_js))
        .map_err(|e| format_error(ctx, e))?;
    Ok(())
}
