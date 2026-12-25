use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::limits::{Fault, JsLimits, Watch};
use crate::qjs::{eval_sloppy, format_error, throw_err};
use crate::wake::{Signal, Waker};
use rquickjs::qjs;
use rquickjs::{Array, ArrayBuffer, Context, Ctx, Function, Result as QjsResult, Value};

struct Worker {
    /// None once the worker is being dropped.
    input: Option<Sender<WorkerMessage>>,
    /// Raised for each message, and once more when there will be none.
    signal: Arc<Signal>,
    output: Receiver<Result<WorkerMessage, String>>,
    native: bool,
    /// Stops the worker's script once the page no longer has the worker.
    cancelled: Arc<AtomicBool>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.input = None;
        self.signal.raise();
    }
}

/// Where a worker's thread sends its messages and its end.
#[derive(Clone)]
struct Output {
    to: Sender<Result<WorkerMessage, String>>,
    /// `Workers::unread` of the thread that started the worker, and what wakes it.
    unread: Arc<AtomicBool>,
    waker: Waker,
}

impl Output {
    /// False when the page no longer has the worker.
    fn send(&self, message: Result<WorkerMessage, String>) -> bool {
        let sent = self.to.send(message).is_ok();
        self.unread.store(true, Ordering::SeqCst);
        self.waker.wake();
        sent
    }
}

#[derive(Default)]
struct Workers {
    next_id: Cell<u32>,
    active: RefCell<HashMap<u32, Worker>>,
    /// Set after a worker sent something, and cleared before the messages are taken.
    unread: Arc<AtomicBool>,
}

struct WorkerScope {
    root: PathBuf,
    script: PathBuf,
    output: Output,
}

thread_local! {
    static SCOPE: RefCell<Option<WorkerScope>> = const { RefCell::new(None) };
    static WORKERS: RefCell<Workers> = RefCell::new(Workers::default());
}

/// A postMessage payload. `json` is the descriptor tree written by worker.js, `blobs` are copied
/// ArrayBuffer bytes, and `shared` are references to SharedArrayBuffer memory.
struct WorkerMessage {
    json: String,
    blobs: Vec<Vec<u8>>,
    shared: Vec<SharedRef>,
}

impl WorkerMessage {
    fn text(json: String) -> Self {
        Self { json, blobs: Vec::new(), shared: Vec::new() }
    }
}

// SharedArrayBuffer memory uses the protocol of quickjs-libc (js_sab_alloc/free/dup): a header with
// an atomic refcount, then the data. The header also records the size so the block can be freed.
const SAB_HEADER: usize = 16;
const SAB_ALIGN: usize = 16;

#[repr(C)]
struct SabHeader {
    refs: AtomicUsize,
    len: usize,
}

const _: () = assert!(std::mem::size_of::<SabHeader>() <= SAB_HEADER);

unsafe fn sab_header(ptr: *mut c_void) -> *mut SabHeader {
    unsafe { ptr.cast::<u8>().sub(SAB_HEADER).cast::<SabHeader>() }
}

unsafe extern "C" fn sab_alloc(_opaque: *mut c_void, size: qjs::size_t) -> *mut c_void {
    let size = size as usize;
    let Ok(layout) = Layout::from_size_align(SAB_HEADER + size, SAB_ALIGN) else {
        return null_mut();
    };
    let base = unsafe { alloc_zeroed(layout) };
    if base.is_null() {
        return null_mut();
    }
    unsafe {
        base.cast::<SabHeader>().write(SabHeader { refs: AtomicUsize::new(1), len: size });
        base.add(SAB_HEADER).cast::<c_void>()
    }
}

unsafe extern "C" fn sab_dup(_opaque: *mut c_void, ptr: *mut c_void) {
    unsafe {
        let _ = (*sab_header(ptr)).refs.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn sab_free(_opaque: *mut c_void, ptr: *mut c_void) {
    unsafe {
        let header = sab_header(ptr);
        if (*header).refs.fetch_sub(1, Ordering::AcqRel) == 1 {
            let layout = Layout::from_size_align_unchecked(SAB_HEADER + (*header).len, SAB_ALIGN);
            dealloc(header.cast::<u8>(), layout);
        }
    }
}

/// Installs the SharedArrayBuffer allocator on the runtime of `ctx`. Call before any SharedArrayBuffer
/// exists in that runtime, since QuickJS releases every shared buffer through these hooks.
pub(crate) fn enable_shared_memory(ctx: &Ctx<'_>) {
    let funcs = qjs::JSSharedArrayBufferFunctions {
        sab_alloc: Some(sab_alloc),
        sab_free: Some(sab_free),
        sab_dup: Some(sab_dup),
        sab_opaque: null_mut(),
    };
    unsafe {
        qjs::JS_SetSharedArrayBufferFunctions(qjs::JS_GetRuntime(ctx.as_raw().as_ptr()), &funcs);
    }
}

/// One reference to SharedArrayBuffer memory held by a message in flight. Dropping it releases the reference.
struct SharedRef {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: the memory is refcounted, and the raw pointer is only read through QuickJS views or Atomics.
unsafe impl Send for SharedRef {}

impl SharedRef {
    fn share(ptr: *mut u8, len: usize) -> Self {
        unsafe { sab_dup(null_mut(), ptr.cast::<c_void>()) };
        Self { ptr, len }
    }
}

impl Drop for SharedRef {
    fn drop(&mut self) {
        unsafe { sab_free(null_mut(), self.ptr.cast::<c_void>()) };
    }
}

fn script_error(ctx: &Ctx<'_>, message: impl AsRef<str>) -> rquickjs::Error {
    throw_err(ctx, message)
}

fn local_script(ctx: &Ctx<'_>, root: &Path, directory: &Path, url_path: &str) -> QjsResult<PathBuf> {
    let path = url_path.split(['?', '#']).next().unwrap_or("");
    let relative = Path::new(path.trim_start_matches('/'));
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(script_error(ctx, "Invalid local Worker script path"));
    }
    let base = if path.starts_with('/') {
        root
    } else {
        directory
    };
    let file = base
        .join(relative)
        .canonicalize()
        .map_err(|error| script_error(ctx, format!("Cannot open Worker script {path}: {error}")))?;
    if !file.starts_with(root) {
        return Err(script_error(
            ctx,
            "Worker script is outside the application root",
        ));
    }
    Ok(file)
}

fn call_global<'js>(ctx: &Ctx<'js>, name: &str, args: impl rquickjs::function::IntoArgs<'js>) -> QjsResult<Value<'js>> {
    let func: Function<'js> = ctx
        .globals()
        .get(name)
        .map_err(|_| script_error(ctx, "Missing Worker callback"))?;
    func.call(args)
}

fn array_values<'js>(array: &Array<'js>) -> QjsResult<Vec<Value<'js>>> {
    (0..array.len()).map(|index| array.get::<Value<'js>>(index)).collect()
}

/// Copies the bytes of an ArrayBuffer or SharedArrayBuffer. A detached buffer fails with the pending exception.
fn buffer_bytes(ctx: &Ctx<'_>, value: &Value<'_>) -> QjsResult<(*mut u8, usize)> {
    let mut len: qjs::size_t = 0;
    let ptr = unsafe { qjs::JS_GetArrayBuffer(ctx.as_raw().as_ptr(), &mut len, value.as_raw()) };
    if ptr.is_null() {
        return Err(rquickjs::Error::Exception);
    }
    Ok((ptr, len as usize))
}

/// Builds a message from a sender's JS arguments. Every byte is copied and every shared reference is
/// taken before any transferred buffer is detached, so a failure leaves the sender's buffers intact.
// shortcut: transfer copies the bytes and then detaches the sender's buffer instead of moving the memory, upgrade when large transfers show up in profiles
fn outgoing<'js>(
    ctx: &Ctx<'js>,
    json: String,
    blobs: Array<'js>,
    shared: Array<'js>,
    transfer: Array<'js>,
) -> QjsResult<WorkerMessage> {
    let mut message = WorkerMessage::text(json);
    for value in array_values(&blobs)? {
        let (ptr, len) = buffer_bytes(ctx, &value)?;
        message.blobs.push(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec());
    }
    for value in array_values(&shared)? {
        let (ptr, len) = buffer_bytes(ctx, &value)?;
        message.shared.push(SharedRef::share(ptr, len));
    }
    for value in array_values(&transfer)? {
        unsafe { qjs::JS_DetachArrayBuffer(ctx.as_raw().as_ptr(), value.as_raw()) };
    }
    Ok(message)
}

/// The bytes of a delivered ArrayBuffer, which count against the runtime's memory limit while the buffer holds them.
struct Delivered {
    watch: Arc<Watch>,
    bytes: Vec<u8>,
}

/// Resizes the bytes of a delivered buffer, or frees them when `size` is zero.
unsafe extern "C" fn resize_delivered(
    _rt: *mut qjs::JSRuntime,
    opaque: *mut c_void,
    _ptr: *mut c_void,
    size: qjs::size_t,
) -> *mut c_void {
    let delivered = opaque.cast::<Delivered>();
    // SAFETY: QuickJS passes the opaque of the buffer, and calls with a zero size once, the last time.
    unsafe {
        let size = size as usize;
        if size == 0 {
            let delivered = Box::from_raw(delivered);
            delivered.watch.release(delivered.bytes.len());
            return null_mut();
        }
        let delivered = &mut *delivered;
        let old = delivered.bytes.len();
        if size > old {
            if !delivered.watch.hold(size - old) {
                return null_mut();
            }
        } else {
            delivered.watch.release(old - size);
        }
        delivered.bytes.resize(size, 0);
        delivered.bytes.shrink_to_fit();
        delivered.bytes.as_mut_ptr().cast()
    }
}

/// An ArrayBuffer over `bytes`, refused when they do not fit in the memory limit.
pub(crate) fn delivered_buffer<'js>(ctx: &Ctx<'js>, bytes: Vec<u8>) -> QjsResult<Value<'js>> {
    let Some(watch) = crate::limits::of(ctx) else {
        return ArrayBuffer::new(ctx.clone(), bytes).map(|buffer| buffer.into_value());
    };
    if !watch.hold(bytes.len()) {
        return Err(script_error(ctx, Fault::Memory.message()));
    }
    let len = bytes.len();
    let delivered = Box::into_raw(Box::new(Delivered { watch, bytes }));
    // SAFETY: the buffer owns `delivered` from here, through `resize_delivered`, unless it could not be made.
    unsafe {
        let raw = qjs::JS_NewArrayBuffer(
            ctx.as_raw().as_ptr(),
            (*delivered).bytes.as_mut_ptr(),
            len as qjs::size_t,
            0,
            Some(resize_delivered),
            delivered.cast(),
            false,
        );
        if qjs::JS_IsException(raw) {
            resize_delivered(null_mut(), delivered.cast(), null_mut(), 0);
            return Err(rquickjs::Error::Exception);
        }
        Ok(Value::from_raw(ctx.clone(), raw))
    }
}

/// Creates the JS arguments for a received message inside `ctx`. Each shared reference becomes a new
/// SharedArrayBuffer that holds its own reference, and the message's reference is released on drop.
fn incoming<'js>(ctx: &Ctx<'js>, message: WorkerMessage) -> QjsResult<(String, Array<'js>, Array<'js>)> {
    let blobs = Array::new(ctx.clone())?;
    for (index, bytes) in message.blobs.into_iter().enumerate() {
        blobs.set(index, delivered_buffer(ctx, bytes)?)?;
    }
    let shared = Array::new(ctx.clone())?;
    for (index, reference) in message.shared.iter().enumerate() {
        let raw = unsafe {
            qjs::JS_NewArrayBuffer(
                ctx.as_raw().as_ptr(),
                reference.ptr,
                reference.len as qjs::size_t,
                0,
                None,
                null_mut(),
                true,
            )
        };
        if unsafe { qjs::JS_IsException(raw) } {
            return Err(rquickjs::Error::Exception);
        }
        shared.set(index, unsafe { Value::from_raw(ctx.clone(), raw) })?;
    }
    Ok((message.json, blobs, shared))
}

/// Takes the time a worker sleeps in `Atomics.wait` out of its turn. The arguments are converted first, since converting
/// them may run code of the app.
pub(crate) fn discount_waits(ctx: &Ctx<'_>) -> QjsResult<()> {
    let wrap: Function<'_> = ctx.eval(
        r#"(function (block) {
            const wait = Atomics.wait;
            const Int64 = BigInt64Array;
            const asIntN = BigInt.asIntN;
            Atomics.wait = {
                wait(array, index, value, timeout) {
                    index = +index;
                    value = array instanceof Int64 ? asIntN(64, value) : +value;
                    timeout = timeout === undefined ? Infinity : +timeout;
                    return block(wait, array, index, value, timeout);
                },
            }.wait;
        })"#,
    )?;
    wrap.call((Function::new(ctx.clone(), block)?,))
}

fn block<'js>(
    ctx: Ctx<'js>,
    wait: Function<'js>,
    array: Value<'js>,
    index: Value<'js>,
    value: Value<'js>,
    timeout: Value<'js>,
) -> QjsResult<Value<'js>> {
    match crate::limits::of(&ctx) {
        Some(watch) => watch.blocked(|| wait.call((array, index, value, timeout))),
        None => wait.call((array, index, value, timeout)),
    }
}

/// The least a worker's thread sleeps for its timers. A message ends the sleep at once.
const MIN_NAP: Duration = Duration::from_millis(4);

fn worker_main(
    root: PathBuf,
    script: PathBuf,
    url: String,
    scope: Option<String>,
    (input, signal): (Receiver<WorkerMessage>, Arc<Signal>),
    output: Output,
    watch: Arc<Watch>,
) {
    // The replies of the worker's own fetches, and the messages of the workers it starts.
    let own = Arc::clone(&signal);
    crate::wake::on_work(move || own.raise());
    let result = (|| -> Result<(), String> {
        SCOPE.with(|state| {
            *state.borrow_mut() = Some(WorkerScope {
                root,
                script: script.clone(),
                output: output.clone(),
            });
        });
        let rt = crate::limits::runtime(&watch, true).map_err(|e| e.to_string())?;
        rt.set_max_stack_size(aura_core::depth::SCRIPT_STACK);
        let ctx = Context::full(&rt).map_err(|e| e.to_string())?;
        ctx.with(|qctx| -> Result<(), String> {
            // Workers may block in Atomics.wait; the main thread may not (as in browsers).
            enable_shared_memory(&qctx);
            crate::limits::store(&qctx, &watch)?;
            let turn = watch.enter();
            unsafe { qjs::JS_SetCanBlock(qjs::JS_GetRuntime(qctx.as_raw().as_ptr()), true) };
            let debug = std::env::var_os("RACT_DEBUG").is_some();
            if debug {
                qctx.eval::<(), _>("globalThis.__ract_debug = true;")
                    .map_err(|e| format_error(&qctx, e))?;
            }
            crate::web_apis::install(&qctx)?;
            discount_waits(&qctx).map_err(|e| format_error(&qctx, e))?;
            match scope {
                Some(scope) => call_global(&qctx, "__ract_enter_service_worker", (url, scope)),
                None => call_global(&qctx, "__ract_enter_worker", (url,)),
            }
            .map_err(|e| format_error(&qctx, e))?;
            let bytes = std::fs::read(&script).map_err(|e| e.to_string())?;
            eval_sloppy(&qctx, bytes).map_err(|e| format_error(&qctx, e))?;
            if debug {
                eprintln!("[RACT_DEBUG][WORKER_READY] {}", script.display());
            }
            drop(turn);
            loop {
                if let Some(_turn) = watch.enter() {
                    crate::qjs::run_jobs(&qctx);
                    crate::web_apis::tick_timers(&qctx);
                    poll(&qctx);
                }
                // A faulted worker ends here. The page is told and goes on.
                if let Some(fault) = watch.fault() {
                    break Err(fault.message().to_string());
                }
                match input.try_recv() {
                    Ok(message) => {
                        let Some(_turn) = watch.enter() else { continue };
                        let (json, blobs, shared) =
                            incoming(&qctx, message).map_err(|e| format_error(&qctx, e))?;
                        call_global(&qctx, "__ract_worker_receive", (json, blobs, shared))
                            .map_err(|e| format_error(&qctx, e))?;
                    }
                    Err(TryRecvError::Empty) => {
                        let due = if waiting() { Some(Instant::now()) } else { crate::web_apis::next_due(&qctx) };
                        // A script that sets one timer after another gets the least delay a browser gives them.
                        signal.wait(due.map(|due| due.max(Instant::now() + MIN_NAP)));
                    }
                    Err(TryRecvError::Disconnected) => break Ok(()),
                }
            }
        })
    })();
    if let Err(error) = result {
        // Whatever the script threw while it was being stopped, the reason is the limit.
        let error = match watch.fault() {
            Some(Fault::Memory) => "the worker ran out of memory".to_string(),
            Some(Fault::Turn) => "the worker ran too long without yielding".to_string(),
            // Only a screen has a depth.
            Some(Fault::Depth) | None => error,
        };
        if watch.fault().is_some() {
            eprintln!("Ract Worker ended: {error}");
        }
        output.send(Err(error));
    }
}

/// How often the process of a native worker is looked at, for its end.
const NATIVE_HOST_LOOK: Duration = Duration::from_millis(250);

fn native_worker_main(
    entry: PathBuf,
    input: Receiver<WorkerMessage>,
    output: Output,
) {
    let result = (|| -> std::io::Result<()> {
        let mut command = Command::new("node");
        command
            .arg(&entry)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().expect("Worker stdin is piped");
        let stdout = child.stdout.take().expect("Worker stdout is piped");
        let response = output.clone();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if !response.send(Ok(WorkerMessage::text(line))) {
                    break;
                }
            }
        });
        loop {
            match input.recv_timeout(NATIVE_HOST_LOOK) {
                Ok(message) => {
                    // Native hosts speak JSON lines only; worker.js never sends them blobs or shared memory.
                    if writeln!(stdin, "{}", message.json).is_err() {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if child.try_wait()?.is_some() {
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        drop(stdin);
        // Give the native host a chance to flush its database on stdin EOF.
        for _ in 0..40 {
            if child.try_wait()?.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
        let _ = reader.join();
        Ok(())
    })();
    match result {
        Ok(()) => {
            output.send(Err("Native Worker host exited".into()));
        }
        Err(error) => {
            output.send(Err(format!("Native Worker host failed: {error}")));
        }
    }
}

fn spawn<'js>(ctx: Ctx<'js>, path: String, url: String) -> QjsResult<u32> {
    start_thread(&ctx, path, url, None)
}

/// `__ract_service_worker_start(path, url, scope)`: a service worker runs on its own thread, through the
/// same channel as a Worker, with the service worker entry point and no native host.
fn spawn_service<'js>(ctx: Ctx<'js>, path: String, url: String, scope: String) -> QjsResult<u32> {
    start_thread(&ctx, path, url, Some(scope))
}

fn start_thread(ctx: &Ctx<'_>, path: String, url: String, scope: Option<String>) -> QjsResult<u32> {
    let root = std::env::var_os("RACT_PUBLIC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .canonicalize()
        .map_err(|error| script_error(ctx, error.to_string()))?;
    let script = local_script(ctx, &root, &root, &path)?;
    let host = if scope.is_none() && std::env::var("RACT_NATIVE_WORKER_SCRIPT").as_deref() == Ok(path.as_str()) {
        std::env::var_os("RACT_NATIVE_WORKER_ENTRY").map(PathBuf::from)
    } else {
        None
    };
    let native = host.is_some();
    // A worker has the limits of the runtime that starts it, each its own.
    let limits = crate::limits::of(ctx).map_or_else(JsLimits::default, |watch| watch.limits());
    let cancelled = Arc::new(AtomicBool::new(false));
    let watch = Watch::new(limits, Arc::clone(&cancelled));
    let (send, input) = mpsc::channel();
    let (to, receive) = mpsc::channel();
    let output = Output { to, unread: WORKERS.with(|w| Arc::clone(&w.borrow().unread)), waker: Waker::here() };
    let signal = Arc::new(Signal::default());
    let woken = Arc::clone(&signal);
    std::thread::Builder::new()
        .name("ract-worker".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || match host {
            Some(entry) => native_worker_main(entry, input, output),
            None => worker_main(root, script, url, scope, (input, woken), output, watch),
        })
        .map_err(|error| script_error(&ctx, error.to_string()))?;
    let id = WORKERS.with(|w| {
        let workers = w.borrow();
        let id = workers.next_id.get();
        workers.next_id.set(id + 1);
        workers.active.borrow_mut().insert(
            id,
            Worker {
                input: Some(send),
                signal,
                output: receive,
                native,
                cancelled,
            },
        );
        id
    });
    Ok(id)
}

fn is_native(id: u32) -> bool {
    WORKERS.with(|w| {
        w.borrow()
            .active
            .borrow()
            .get(&id)
            .is_some_and(|worker| worker.native)
    })
}

fn send<'js>(
    ctx: Ctx<'js>,
    id: u32,
    json: String,
    blobs: Array<'js>,
    shared: Array<'js>,
    transfer: Array<'js>,
) -> QjsResult<()> {
    let message = outgoing(&ctx, json, blobs, shared, transfer)?;
    WORKERS.with(|w| {
        if let Some(worker) = w.borrow().active.borrow().get(&id) {
            if let Some(input) = &worker.input {
                let _ = input.send(message);
            }
            worker.signal.raise();
        }
    });
    Ok(())
}

// shortcut: a worker blocked in Atomics.wait ignores terminate() until it is notified, its thread leaks until then; upgrade when QuickJS exposes an interrupt for Atomics.wait
fn terminate(id: u32) {
    WORKERS.with(|w| {
        w.borrow().active.borrow_mut().remove(&id);
    });
}

fn reply<'js>(
    ctx: Ctx<'js>,
    json: String,
    blobs: Array<'js>,
    shared: Array<'js>,
    transfer: Array<'js>,
) -> QjsResult<()> {
    let message = outgoing(&ctx, json, blobs, shared, transfer)?;
    SCOPE.with(|scope| {
        if let Some(scope) = scope.borrow().as_ref() {
            scope.output.send(Ok(message));
        }
    });
    Ok(())
}

fn import_script<'js>(ctx: Ctx<'js>, request: String) -> QjsResult<()> {
    let path = SCOPE.with(|scope| {
        let scope = scope.borrow();
        let scope = scope
            .as_ref()
            .ok_or_else(|| script_error(&ctx, "Expected a Worker scope"))?;
        local_script(
            &ctx,
            &scope.root,
            scope.script.parent().unwrap_or(&scope.root),
            &request,
        )
    })?;
    let bytes = std::fs::read(&path).map_err(|error| script_error(&ctx, error.to_string()))?;
    let debug = std::env::var_os("RACT_DEBUG").is_some();
    if debug {
        eprintln!("[RACT_DEBUG][WORKER_IMPORT] {}", path.display());
    }
    eval_sloppy(&ctx, bytes)?;
    if debug {
        eprintln!("[RACT_DEBUG][WORKER_IMPORT_READY] {}", path.display());
    }
    Ok(())
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let globals = ctx.globals();
    let reg = |name: &str, f: rquickjs::Result<Function<'js>>| -> Result<(), String> {
        let func = f.map_err(|e| format_error(ctx, e))?;
        globals.set(name, func).map_err(|e| format_error(ctx, e))
    };
    reg("__ract_worker_start", Function::new(ctx.clone(), spawn))?;
    reg("__ract_service_worker_start", Function::new(ctx.clone(), spawn_service))?;
    reg("__ract_worker_native", Function::new(ctx.clone(), is_native))?;
    reg("__ract_worker_send", Function::new(ctx.clone(), send))?;
    reg("__ract_worker_terminate", Function::new(ctx.clone(), terminate))?;
    reg("__ract_worker_reply", Function::new(ctx.clone(), reply))?;
    reg("__ract_worker_import", Function::new(ctx.clone(), import_script))?;
    ctx.eval::<(), _>(include_str!("worker.js"))
        .map_err(|error| format_error(ctx, error))?;
    Ok(())
}

/// Whether a worker of this thread has sent something that `poll` has not taken.
pub(crate) fn waiting() -> bool {
    WORKERS.with(|w| w.borrow().unread.load(Ordering::SeqCst))
}

pub(crate) fn poll(ctx: &Ctx<'_>) -> bool {
    WORKERS.with(|w| w.borrow().unread.store(false, Ordering::SeqCst));
    let messages: Vec<_> = WORKERS.with(|w| {
        w.borrow()
            .active
            .borrow()
            .iter()
            .flat_map(|(&id, worker)| worker.output.try_iter().map(move |message| (id, message)))
            .collect()
    });
    let fired = !messages.is_empty();
    for (id, message) in messages {
        if crate::limits::stopped(ctx) {
            break;
        }
        let (message, is_error) = match message {
            Ok(message) => (message, false),
            Err(text) => (WorkerMessage::text(text), true),
        };
        let result = incoming(ctx, message).and_then(|(json, blobs, shared)| {
            call_global(ctx, "__ract_worker_dispatch", (id, json, blobs, shared, is_error))
        });
        if let Err(error) = result {
            eprintln!("Ract Worker callback error: {}", format_error(ctx, error));
        }
    }
    fired
}
