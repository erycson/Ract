//! Limits on what one QuickJS runtime may use: the memory of its heap, and the time of one turn (one call from the host
//! into JS). A runtime that passes a limit is faulted for good. Its running script is interrupted with an error that
//! `try` cannot catch, and the host runs nothing more in it: an app that was stopped halfway is not continued.
//!
//! One limit has no switch: a screen nested past `aura_core::depth::MAX_DEPTH` faults its runtime.
//!
//! The memory limit covers the QuickJS heap and the bytes of the ArrayBuffers a `postMessage` delivers. It does not
//! cover what else Rust allocates for the app (decoded images, audio, canvas pixels, fetch bodies, fonts, layout and the
//! frame), WebAssembly memory, or SharedArrayBuffer memory.
//!
//! The turn limit counts the processor time of the thread that runs the script, so that a turn is not ended for the time it
//! waited for a processor on a busy machine. A thread that does nothing and does not return uses none, so a turn is also over
//! `WALL_TURNS` times its limit after it began by the clock. Not covered by either while it lasts: a native call that does
//! not return (a blocking read). One that returns late faults the runtime then. Time spent blocked in a wait (`Atomics.wait`
//! in a worker, a file dialog) is not counted.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rquickjs::allocator::{Allocator, RustAllocator};
use rquickjs::{qjs, Ctx, JsLifetime, Runtime};

/// The limits of a runtime. Zero turns a limit off, which is the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JsLimits {
    /// Bytes the QuickJS heap may hold. Under `MIN_MEMORY` is taken as `MIN_MEMORY`.
    pub memory_bytes: u64,
    /// How long one turn may run, in processor time of its thread. By the clock it may last ten times as long.
    pub turn: Duration,
}

/// The limit a runtime passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Memory,
    Turn,
    /// A screen nested past `aura_core::depth::MAX_DEPTH`, or past what the stack of its thread has room for. This limit is
    /// always on.
    Depth,
}

impl Fault {
    /// What the client is told. An engine that fails because of a fault fails with exactly this text.
    pub fn message(self) -> &'static str {
        match self {
            Self::Memory => "the app ran out of memory",
            Self::Turn => "the app ran too long without yielding",
            Self::Depth => "the app's screen is nested too deep",
        }
    }

    pub fn from_message(message: &str) -> Option<Self> {
        [Self::Memory, Self::Turn, Self::Depth].into_iter().find(|fault| fault.message() == message)
    }
}

/// Memory allowed past the limit once the runtime has failed or been cancelled, so that QuickJS can still build the
/// error and unwind. Without it, an error that cannot be allocated reaches paths in QuickJS that abort the process.
const UNWIND_RESERVE: usize = 16 * 1024 * 1024;

/// Memory allowed past what is held when the script is interrupted, whatever the script did with the reserve. An
/// interrupt whose error cannot be allocated is thrown as `null`, which `try` catches.
const INTERRUPT_HEADROOM: usize = 256 * 1024;

/// The least memory limit: enough to create a runtime, which QuickJS does not survive failing at every point.
const MIN_MEMORY: usize = 4 * 1024 * 1024;

/// How many times its limit a turn may last by the clock, whatever processor time it had.
const WALL_TURNS: u32 = 10;

/// The processor time this thread has used, in nanoseconds. Counted in steps of some milliseconds on Windows. Where it is
/// not known all the time that passes counts, as if the thread had run all along.
#[cfg(windows)]
fn thread_time() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let [mut created, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the handle is this thread's own, and the four are written before the call returns.
    if unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut ended, &mut kernel, &mut user) }.is_err() {
        return u64::MAX;
    }
    // Both are in units of 100 ns.
    let units = |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    (units(kernel) + units(user)) * 100
}

#[cfg(unix)]
fn thread_time() -> u64 {
    // SAFETY: a `timespec` is plain numbers, and the call only writes it.
    let (read, time) = unsafe {
        let mut time: libc::timespec = std::mem::zeroed();
        (libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time), time)
    };
    if read != 0 {
        return u64::MAX;
    }
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

#[cfg(not(any(windows, unix)))]
fn thread_time() -> u64 {
    u64::MAX
}

thread_local! {
    static TURN_HOOK: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
    static STOP: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Calls `hook` as each turn of a runtime on this thread starts and ends, for whoever watches that the thread is not
/// stuck: a host may run several turns, each within its limit, without returning.
pub fn on_turn(hook: impl FnMut() + 'static) {
    TURN_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

/// Stops the runtimes that this thread makes from here on once `stop` is set, which any thread may do: a script that runs is
/// interrupted as one that ran too long, and nothing more runs. Until then a host has no other hold on an app that does
/// not return as it starts.
pub fn stop_with(stop: Arc<AtomicBool>) {
    STOP.with(|slot| *slot.borrow_mut() = Some(stop));
}

fn turn_boundary() {
    TURN_HOOK.with(|slot| {
        // A turn started from inside the hook does not call it again.
        if let Ok(mut slot) = slot.try_borrow_mut() {
            if let Some(hook) = slot.as_mut() {
                hook();
            }
        }
    });
}

/// The state of one runtime's limits, shared by its allocator, its interrupt handler and its host.
pub(crate) struct Watch {
    limits: JsLimits,
    /// `limits.turn` in nanoseconds, apart so that a test can shorten it once an engine has started.
    turn: AtomicU64,
    start: Instant,
    /// Nanoseconds after `start` before which the running turn cannot be over, as if it had run all along. Zero between
    /// turns.
    deadline: AtomicU64,
    /// The `thread_time` at which the running turn is over. Read once `deadline` has passed.
    thread_deadline: AtomicU64,
    fault: AtomicU8,
    /// Set by the owner of a worker that no longer wants it.
    cancelled: Arc<AtomicBool>,
    /// See `stop_with`.
    stop: Option<Arc<AtomicBool>>,
    /// Whether the runtime has an interrupt handler for `cancelled`.
    cancellable: AtomicBool,
    /// Turns entered and not left.
    depth: AtomicU32,
    /// Bytes of the QuickJS heap, and of the buffers Rust holds for it.
    heap: AtomicUsize,
    external: AtomicUsize,
    /// What may be held whatever the limit says, set by an interrupt.
    headroom: AtomicUsize,
    /// Bytes held past which the next new object starts a collection.
    collect_at: AtomicUsize,
    /// The runtime, once a context exists. Only its GC threshold is written through this.
    rt: AtomicPtr<qjs::JSRuntime>,
}

impl Watch {
    pub(crate) fn new(limits: JsLimits, cancelled: Arc<AtomicBool>) -> Arc<Self> {
        let mut watch = Self {
            limits,
            turn: AtomicU64::new(limits.turn.as_nanos() as u64),
            start: Instant::now(),
            deadline: AtomicU64::new(0),
            thread_deadline: AtomicU64::new(0),
            fault: AtomicU8::new(0),
            cancelled,
            stop: STOP.with(|slot| slot.borrow().clone()),
            cancellable: AtomicBool::new(false),
            depth: AtomicU32::new(0),
            heap: AtomicUsize::new(0),
            external: AtomicUsize::new(0),
            headroom: AtomicUsize::new(0),
            collect_at: AtomicUsize::new(0),
            rt: AtomicPtr::new(std::ptr::null_mut()),
        };
        watch.collect_at = AtomicUsize::new(watch.soft_limit());
        Arc::new(watch)
    }

    pub(crate) fn limits(&self) -> JsLimits {
        self.limits
    }

    pub(crate) fn fault(&self) -> Option<Fault> {
        match self.fault.load(Ordering::Relaxed) {
            1 => Some(Fault::Memory),
            2 => Some(Fault::Turn),
            3 => Some(Fault::Depth),
            _ if self.stop.as_ref().is_some_and(|stop| stop.load(Ordering::Relaxed)) => Some(Fault::Turn),
            _ => None,
        }
    }

    /// Faults the runtime. The first fault is the one that stays.
    pub(crate) fn trip(&self, fault: Fault) {
        let code = match fault {
            Fault::Memory => 1,
            Fault::Turn => 2,
            Fault::Depth => 3,
        };
        let _ = self.fault.compare_exchange(0, code, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Whether nothing more of the app is to run.
    pub(crate) fn stopped(&self) -> bool {
        self.fault().is_some() || self.cancelled.load(Ordering::Relaxed)
    }

    /// Whether a script of the runtime can be stopped while it runs.
    pub(crate) fn can_stop(&self) -> bool {
        !self.limits.turn.is_zero() || self.stop.is_some() || self.cancellable.load(Ordering::Relaxed)
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    /// Whether a turn whose `deadline` is this is over. Asked on the thread that runs it.
    fn over(&self, deadline: u64) -> bool {
        let now = self.now();
        if deadline == 0 || now < deadline {
            return false;
        }
        let rest = self.turn.load(Ordering::Relaxed).saturating_mul(u64::from(WALL_TURNS - 1));
        thread_time() >= self.thread_deadline.load(Ordering::Relaxed) || now >= deadline.saturating_add(rest)
    }

    /// The interrupt handler: whether the running script must stop.
    pub(crate) fn should_stop(&self) -> bool {
        if !self.stopped() {
            if !self.over(self.deadline.load(Ordering::Relaxed)) {
                return false;
            }
            self.trip(Fault::Turn);
        }
        self.headroom.store(self.held().saturating_add(INTERRUPT_HEADROOM), Ordering::Relaxed);
        true
    }

    /// Starts a turn, which ends when the guard is dropped. A turn started inside another is part of it. `None` when
    /// the runtime is faulted: nothing more runs in it.
    pub(crate) fn enter(self: &Arc<Self>) -> Option<Turn> {
        if self.fault().is_some() {
            return None;
        }
        if self.depth.fetch_add(1, Ordering::Relaxed) == 0 {
            turn_boundary();
            let limit = self.turn.load(Ordering::Relaxed);
            if limit != 0 {
                self.thread_deadline.store(thread_time().saturating_add(limit), Ordering::Relaxed);
                self.deadline.store(self.now().saturating_add(limit), Ordering::Relaxed);
            }
        }
        Some(Turn(Arc::clone(self)))
    }

    /// Runs `wait`, a call that only blocks, without counting its time against the running turn.
    pub(crate) fn blocked<T>(&self, wait: impl FnOnce() -> T) -> T {
        let began = self.now();
        let value = wait();
        if self.deadline.load(Ordering::Relaxed) != 0 {
            self.deadline.fetch_add(self.now() - began, Ordering::Relaxed);
        }
        value
    }

    fn memory_limit(&self) -> usize {
        match usize::try_from(self.limits.memory_bytes).unwrap_or(usize::MAX) {
            0 => 0,
            limit => limit.max(MIN_MEMORY),
        }
    }

    fn held(&self) -> usize {
        self.heap.load(Ordering::Relaxed).saturating_add(self.external.load(Ordering::Relaxed))
    }

    /// Whether `more` bytes may be held. Refusing faults the runtime.
    fn admits(&self, more: usize) -> bool {
        let reserve = if self.stopped() { UNWIND_RESERVE } else { 0 };
        let ceiling = self.memory_limit().saturating_add(reserve).max(self.headroom.load(Ordering::Relaxed));
        let fits = self.held().saturating_add(more) <= ceiling;
        if !fits {
            self.trip(Fault::Memory);
        }
        fits
    }

    // QuickJS collects cycles when the heap passes 1.5 times what the last collection left, which is past the limit
    // once that is over two thirds of it: the runtime would fail holding garbage. So near the limit a collection is
    // also asked for each time the heap has grown by half of what was left. It cannot run from inside an allocation;
    // lowering the threshold makes QuickJS run it at its next new object.
    fn soft_limit(&self) -> usize {
        self.memory_limit() / 4 * 3
    }

    fn next_collection(&self, held: usize) -> usize {
        let limit = self.memory_limit();
        held.saturating_add((limit.saturating_sub(held) / 2).max(limit / 32)).max(self.soft_limit())
    }

    fn grew(&self) {
        let held = self.held();
        if held <= self.collect_at.load(Ordering::Relaxed) {
            return;
        }
        let rt = self.rt.load(Ordering::Relaxed);
        if !rt.is_null() {
            // SAFETY: the runtime is the one that is allocating, on this thread, and this only writes its threshold.
            unsafe { qjs::JS_SetGCThreshold(rt, 0) };
            self.collect_at.store(self.next_collection(held), Ordering::Relaxed);
        }
    }

    fn shrank(&self) {
        let next = self.next_collection(self.held());
        self.collect_at.fetch_min(next, Ordering::Relaxed);
    }

    /// Counts `bytes` that Rust holds for a script, or refuses them.
    pub(crate) fn hold(&self, bytes: usize) -> bool {
        if self.memory_limit() == 0 {
            return true;
        }
        if !self.admits(bytes) {
            return false;
        }
        self.external.fetch_add(bytes, Ordering::Relaxed);
        self.grew();
        true
    }

    pub(crate) fn release(&self, bytes: usize) {
        if self.memory_limit() != 0 {
            self.external.fetch_sub(bytes, Ordering::Relaxed);
            self.shrank();
        }
    }
}

pub(crate) struct Turn(Arc<Watch>);

impl Drop for Turn {
    fn drop(&mut self) {
        let watch = &self.0;
        if watch.depth.fetch_sub(1, Ordering::Relaxed) == 1 {
            // A native call runs no interrupt handler, so a turn it made late is found here.
            let deadline = watch.deadline.swap(0, Ordering::Relaxed);
            if watch.over(deadline) {
                watch.trip(Fault::Turn);
            }
            turn_boundary();
        }
    }
}

/// The Rust allocator, refusing what would take the heap past the limit.
struct Capped(Arc<Watch>);

impl Capped {
    fn count(&mut self, ptr: *mut u8) -> *mut u8 {
        if !ptr.is_null() {
            // SAFETY: `ptr` came from `RustAllocator`.
            self.0.heap.fetch_add(unsafe { RustAllocator::usable_size(ptr) }, Ordering::Relaxed);
            self.0.grew();
        }
        ptr
    }
}

// SAFETY: every pointer is `RustAllocator`'s; this only counts them and refuses some requests.
unsafe impl Allocator for Capped {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if !self.0.admits(size) {
            return std::ptr::null_mut();
        }
        let ptr = RustAllocator.alloc(size);
        self.count(ptr)
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        if !self.0.admits(count.saturating_mul(size)) {
            return std::ptr::null_mut();
        }
        let ptr = RustAllocator.calloc(count, size);
        self.count(ptr)
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        // SAFETY: the caller passes a pointer of this allocator.
        unsafe {
            self.0.heap.fetch_sub(RustAllocator::usable_size(ptr), Ordering::Relaxed);
            RustAllocator.dealloc(ptr);
        }
        self.0.shrank();
    }

    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        if ptr.is_null() {
            return self.alloc(new_size);
        }
        // SAFETY: the caller passes a pointer of this allocator, which stays valid when the request is refused.
        unsafe {
            let old = RustAllocator::usable_size(ptr);
            if !self.0.admits(new_size.saturating_sub(old)) {
                return std::ptr::null_mut();
            }
            let moved = RustAllocator.realloc(ptr, new_size);
            if !moved.is_null() {
                self.0.heap.fetch_sub(old, Ordering::Relaxed);
                self.count(moved);
            }
            moved
        }
    }

    unsafe fn usable_size(ptr: *mut u8) -> usize {
        // SAFETY: the caller passes a pointer of this allocator.
        unsafe { RustAllocator::usable_size(ptr) }
    }
}

/// A runtime held to the watch's limits. `interruptible` installs the interrupt handler even with no turn limit, for a
/// runtime that its owner may cancel.
pub(crate) fn runtime(watch: &Arc<Watch>, interruptible: bool) -> rquickjs::Result<Runtime> {
    let rt = match watch.memory_limit() {
        0 => Runtime::new()?,
        _ => Runtime::new_with_alloc(Capped(Arc::clone(watch)))?,
    };
    watch.cancellable.store(interruptible, Ordering::Relaxed);
    if interruptible || watch.stop.is_some() || watch.limits() != JsLimits::default() {
        let watch = Arc::clone(watch);
        rt.set_interrupt_handler(Some(Box::new(move || watch.should_stop())));
    }
    Ok(rt)
}

struct WatchHandle(Arc<Watch>);

// SAFETY: the handle holds no JS values.
unsafe impl<'js> JsLifetime<'js> for WatchHandle {
    type Changed<'to> = WatchHandle;
}

/// Keeps the watch in its context, for the native functions that need it.
pub(crate) fn store(ctx: &Ctx<'_>, watch: &Arc<Watch>) -> Result<(), String> {
    // SAFETY: a live context has a runtime.
    watch.rt.store(unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) }, Ordering::Relaxed);
    ctx.store_userdata(WatchHandle(Arc::clone(watch)))
        .map(|_| ())
        .map_err(|_| "runtime limits could not be stored".to_string())
}

pub(crate) fn of(ctx: &Ctx<'_>) -> Option<Arc<Watch>> {
    ctx.userdata::<WatchHandle>().map(|handle| Arc::clone(&handle.0))
}

/// Whether nothing more of the app is to run in `ctx`. A host that calls several callbacks asks before each one.
pub(crate) fn stopped(ctx: &Ctx<'_>) -> bool {
    ctx.userdata::<WatchHandle>().is_some_and(|handle| handle.0.stopped())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JsEngine;
    use rquickjs::{Context, Function, Value};

    const MIB: usize = 1 << 20;

    fn limits(memory_mib: usize, turn_ms: u64) -> JsLimits {
        JsLimits { memory_bytes: (memory_mib * MIB) as u64, turn: Duration::from_millis(turn_ms) }
    }

    fn scripted(watch: &Arc<Watch>) -> (Runtime, Context) {
        let rt = runtime(watch, false).expect("a runtime");
        let ctx = Context::full(&rt).expect("a context");
        ctx.with(|q| {
            store(&q, watch).expect("the watch");
            let held = Arc::clone(watch);
            let used = Function::new(q.clone(), move || held.held() as f64).expect("a function");
            q.globals().set("used", used).expect("a global");
        });
        (rt, ctx)
    }

    fn run(ctx: &Context, script: &str) -> Result<(), String> {
        ctx.with(|q| {
            let result = q.eval::<(), _>(script).map_err(|e| crate::qjs::format_error(&q, e));
            crate::qjs::run_jobs(&q);
            result
        })
    }

    #[test]
    fn small_objects_are_refused_at_the_limit_and_the_error_is_not_the_end_of_the_process() {
        let watch = Watch::new(limits(16, 0), Default::default());
        let (_rt, ctx) = scripted(&watch);
        assert!(run(&ctx, "let head = null; for (;;) head = { next: head };").is_err());
        assert_eq!(watch.fault(), Some(Fault::Memory));
        assert!(watch.held() <= 16 * MIB + UNWIND_RESERVE, "held {}", watch.held());
        assert!(watch.enter().is_none(), "nothing more runs");
    }

    #[test]
    fn the_reserve_is_given_to_any_failure_and_an_interrupt_has_room_past_it() {
        for fault in [Fault::Memory, Fault::Turn] {
            let watch = Watch::new(limits(8, 0), Default::default());
            assert!(watch.admits(8 * MIB));
            watch.trip(fault);
            assert!(watch.hold(8 * MIB + UNWIND_RESERVE), "the reserve after {fault:?}");
            assert!(!watch.admits(1), "the reserve is used up");
            assert!(watch.should_stop());
            assert!(watch.admits(INTERRUPT_HEADROOM), "room for the interrupt's error");
            assert!(!watch.admits(INTERRUPT_HEADROOM + 1));
            assert_eq!(watch.fault(), Some(fault), "the first fault stays");
        }
    }

    #[test]
    fn a_tiny_limit_is_taken_as_the_least_that_a_runtime_can_start_with() {
        let watch = Watch::new(JsLimits { memory_bytes: 1, turn: Duration::ZERO }, Default::default());
        let (_rt, ctx) = scripted(&watch);
        run(&ctx, "[1, 2, 3].map(x => x * 2)").expect("a script runs");
        assert_eq!(watch.fault(), None);
    }

    #[test]
    fn turns_nest_and_only_the_outer_one_ends_the_deadline() {
        let watch = Watch::new(limits(0, 60_000), Default::default());
        let boundaries = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = std::rc::Rc::clone(&boundaries);
        on_turn(move || seen.set(seen.get() + 1));
        let outer = watch.enter().expect("a turn");
        let deadline = watch.deadline.load(Ordering::Relaxed);
        assert_ne!(deadline, 0);
        let inner = watch.enter().expect("a turn");
        drop(inner);
        assert_eq!(watch.deadline.load(Ordering::Relaxed), deadline);
        drop(outer);
        assert_eq!(watch.deadline.load(Ordering::Relaxed), 0);
        assert_eq!(boundaries.get(), 2);
        on_turn(|| {});
    }

    #[test]
    fn a_late_turn_faults_and_time_blocked_does_not_count() {
        let watch = Watch::new(limits(0, 200), Default::default());
        let turn = watch.enter();
        watch.blocked(|| std::thread::sleep(Duration::from_millis(3_000)));
        assert!(!watch.should_stop());
        drop(turn);
        assert_eq!(watch.fault(), None);
        let turn = watch.enter();
        std::thread::sleep(Duration::from_millis(2_500));
        drop(turn);
        assert_eq!(watch.fault(), Some(Fault::Turn));
    }

    #[test]
    fn a_turn_is_over_by_the_time_its_thread_ran_and_not_by_the_clock() {
        let watch = Watch::new(limits(0, 1_000), Default::default());
        let (began, used) = (Instant::now(), thread_time());
        let turn = watch.enter();
        std::thread::sleep(Duration::from_millis(2_000));
        assert!(!watch.should_stop(), "the time that the thread did not run counts");
        while !watch.should_stop() {
            assert!(thread_time() - used < 1_500_000_000, "the time that the thread ran does not count");
        }
        // On a machine too busy to give it a second in ten, the clock ends it first.
        assert!(thread_time() - used >= 1_000_000_000 || began.elapsed() >= Duration::from_secs(10), "it ended early");
        drop(turn);
        assert_eq!(watch.fault(), Some(Fault::Turn));
    }

    #[test]
    fn a_wait_in_a_worker_is_not_part_of_its_turn() {
        let watch = Watch::new(limits(0, 3_000), Default::default());
        let rt = runtime(&watch, false).expect("a runtime");
        let ctx = Context::full(&rt).expect("a context");
        ctx.with(|q| {
            crate::worker::enable_shared_memory(&q);
            store(&q, &watch).expect("the watch");
            // SAFETY: a live context has a runtime.
            unsafe { qjs::JS_SetCanBlock(qjs::JS_GetRuntime(q.as_raw().as_ptr()), true) };
            crate::worker::discount_waits(&q).expect("the wrapper");
        });
        let turn = watch.enter();
        run(
            &ctx,
            "const a = new Int32Array(new SharedArrayBuffer(8)), b = new BigInt64Array(new SharedArrayBuffer(8));
             if (Atomics.wait(a, 0, 0, 4000) !== 'timed-out' || Atomics.wait(b, 0, 0n, 1) !== 'timed-out') throw 1;
             if (Atomics.wait(a, '0', 1) !== 'not-equal' || Atomics.wait.length !== 4) throw 2;
             for (let i = 0; i < 100000; i++);",
        )
        .expect("the waits are not counted");
        drop(turn);
        assert_eq!(watch.fault(), None);
        let turn = watch.enter();
        assert!(run(&ctx, "Atomics.wait(a, 0, 0, 1); for (;;) {}").is_err(), "compute still counts");
        drop(turn);
    }

    /// Runs `before` with the heap empty, fills the heap until no allocation of any small size fits, and lets the turn
    /// run out in the function `before` left in `spin`, or in the job it left. Nothing is compiled once the heap is full.
    fn stops_with_a_full_heap(before: &str) {
        let watch = Watch::new(limits(32, 200), Default::default());
        let (rt, ctx) = scripted(&watch);
        ctx.with(|q| q.eval::<(), _>(before).expect("the script starts"));
        rt.set_interrupt_handler(None);
        ctx.with(|q| {
            // Every function is made before the heap is full.
            q.eval::<(), _>(
                "globalThis.keep = null;
                 globalThis.fill = (make) => { for (;;) keep = make(keep); };
                 const makers = [(k) => new Array(100000).fill(k)];
                 for (let size = 512; size >= 0; size -= size > 96 ? 8 : 1) makers.push((k) => [k, 'x'.repeat(size) + 'y']);
                 const small = [(k) => [k, new Error('e')], (k) => ({ k }), (k) => [k]];
                 globalThis.makers = makers.concat(small, makers, small, small, small);",
            )
            .expect("the makers");
            let fill: Function = q.globals().get("fill").expect("fill");
            let makers: rquickjs::Array = q.globals().get("makers").expect("the makers");
            let makers: Vec<Function> = makers.iter().collect::<rquickjs::Result<_>>().expect("functions");
            // Each is called until it is refused. A refusal whose error fits cannot be caught, so it ends the call.
            for make in makers {
                assert!(fill.call::<_, ()>((make,)).is_err());
                let _ = q.catch();
            }
        });
        // The scenario is a turn that runs out first, with the heap already full.
        watch.fault.store(0, Ordering::Relaxed);
        let handler = Arc::clone(&watch);
        rt.set_interrupt_handler(Some(Box::new(move || handler.should_stop())));
        let turn = watch.enter();
        ctx.with(|q| {
            if let Ok(spin) = q.globals().get::<_, Function>("spin") {
                assert!(spin.call::<_, ()>(()).is_err(), "the script caught the interrupt and went on");
                let _ = q.catch();
            }
            crate::qjs::run_jobs(&q);
            assert!(!q.globals().contains_key("on").expect("a global"), "the job caught the interrupt and went on");
        });
        drop(turn);
        assert!(watch.fault().is_some());
    }

    #[test]
    fn a_turn_that_ends_with_a_full_heap_cannot_be_caught() {
        stops_with_a_full_heap("globalThis.spin = () => { for (let n = 0; n < 3; n++) { try { for (;;) {} } catch {} } };");
    }

    #[test]
    fn a_turn_that_ends_in_an_async_function_with_a_full_heap_does_not_abort() {
        stops_with_a_full_heap(
            "(async () => { await 0; for (let n = 0; n < 3; n++) { try { for (;;) {} } catch {} } globalThis.on = 1; })();",
        );
    }

    #[test]
    fn an_app_that_catches_a_refusal_and_goes_on_is_stopped() {
        let watch = Watch::new(limits(16, 60_000), Default::default());
        let (_rt, ctx) = scripted(&watch);
        let turn = watch.enter();
        let script = "(async () => { await 0; let head = null; for (;;) { try { for (;;) head = { next: head }; } catch {} } })();";
        let _ = run(&ctx, script);
        drop(turn);
        assert_eq!(watch.fault(), Some(Fault::Memory));
    }

    #[test]
    fn cyclic_garbage_near_the_limit_is_collected_before_an_allocation_is_refused() {
        let watch = Watch::new(limits(64, 0), Default::default());
        let (rt, ctx) = scripted(&watch);
        rt.set_gc_threshold(8 * MIB);
        // Live data up to 70% of the limit, then several times the limit in cycles.
        run(
            &ctx,
            "globalThis.head = null;
             while (used() < 0.7 * 64 * 1048576) head = { next: head };
             for (let i = 0; i < 3000000; i++) { const a = {}, b = { a }; a.b = b; }",
        )
        .expect("garbage is collected");
        assert_eq!(watch.fault(), None);
    }

    #[test]
    fn delivered_bytes_count_until_the_buffer_lets_them_go() {
        let watch = Watch::new(limits(32, 0), Default::default());
        let (rt, ctx) = scripted(&watch);
        ctx.with(|q| {
            let keep = |name: &str| {
                let buffer = crate::worker::delivered_buffer(&q, vec![7; 12 * MIB])?;
                q.globals().set(name, buffer)
            };
            keep("a").expect("the first fits");
            keep("b").expect("the second fits");
            assert_eq!(watch.external.load(Ordering::Relaxed), 24 * MIB);
        });
        run(&ctx, "a.transfer(0); globalThis.c = b.transfer(13 * 1048576); if (new Uint8Array(c)[5] !== 7) throw 1;")
            .expect("the buffers are ordinary ones");
        assert_eq!(watch.external.load(Ordering::Relaxed), 13 * MIB);
        ctx.with(|q| {
            assert!(crate::worker::delivered_buffer(&q, vec![0; 30 * MIB]).is_err());
            let _ = q.catch();
        });
        assert_eq!(watch.fault(), Some(Fault::Memory));
        run(&ctx, "delete globalThis.a; delete globalThis.b; delete globalThis.c;").expect("they are dropped");
        rt.run_gc();
        assert_eq!(watch.external.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_cancelled_runtime_stops_wasm_with_no_turn_limit() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let watch = Watch::new(JsLimits::default(), Arc::clone(&cancelled));
        let rt = runtime(&watch, true).expect("a runtime");
        let ctx = Context::full(&rt).expect("a context");
        ctx.with(|q| {
            store(&q, &watch).expect("the watch");
            crate::wasm::install(&q).expect("WebAssembly");
        });
        let (sent, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            cancelled.store(true, Ordering::Relaxed);
            // A loop that does not end would hang the test: fail the run instead.
            if done.recv_timeout(Duration::from_secs(30)).is_err() {
                eprintln!("the Wasm loop was not stopped");
                std::process::abort();
            }
        });
        // (module (func (export "f") (loop br 0)))
        let result = run(
            &ctx,
            "const code = new Uint8Array([0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 7,5,1,1,102,0,0,
                 10,9,1,7,0,3,64,12,0,11,11]);
             new WebAssembly.Instance(new WebAssembly.Module(code)).exports.f();",
        );
        sent.send(()).expect("the guard");
        assert!(result.is_err());
    }

    #[test]
    fn a_runtime_with_no_limits_is_stopped_by_who_holds_its_stop() {
        let stop = Arc::new(AtomicBool::new(false));
        stop_with(Arc::clone(&stop));
        let mut engine = engine(JsLimits::default());
        engine.eval_script("globalThis.__second = false;").expect("the app starts");
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.store(true, Ordering::Relaxed);
        });
        assert!(engine.eval_script("try { for (;;) {} } catch {} globalThis.__second = true;").is_err());
        assert_eq!(engine.fault(), Some(Fault::Turn));
        assert!(!flag(&engine));
        assert!(engine.eval_script("globalThis.__second = true;").is_err() && !flag(&engine), "it ran on");
        setter.join().expect("the setter");
    }

    fn engine(limits: JsLimits) -> JsEngine {
        JsEngine::new_with_limits("", None, (800.0, 600.0), limits).expect("an engine").0
    }

    /// An engine whose turns, once it has started, last `turn_ms`. Starting is a turn too, and in a debug build on a
    /// loaded machine it takes longer than a test wants to wait for a loop to be ended.
    fn started_then_given(turn_ms: u64) -> JsEngine {
        let engine = engine(limits(0, 600_000));
        engine.watch.turn.store(Duration::from_millis(turn_ms).as_nanos() as u64, Ordering::Relaxed);
        engine
    }

    fn flag(engine: &JsEngine) -> bool {
        engine.ctx.with(|q| q.globals().get::<_, Value>("__second").ok().and_then(|v| v.as_bool()).unwrap_or(false))
    }

    #[test]
    fn nothing_else_of_a_tick_runs_after_the_fault() {
        for script in [
            "setTimeout(() => { for (;;); }, 0); setTimeout(() => { globalThis.__second = true; }, 0);",
            "setTimeout(() => {
                 Promise.resolve().then(() => { for (;;); });
                 Promise.resolve().then(() => { globalThis.__second = true; });
             }, 0);",
        ] {
            let mut engine = started_then_given(2_000);
            engine.eval_script(script).expect("the app starts");
            std::thread::sleep(Duration::from_millis(20));
            engine.tick();
            assert_eq!(engine.fault(), Some(Fault::Turn));
            assert!(!flag(&engine), "{script}");
        }
    }

    #[test]
    fn a_getter_read_between_turns_has_a_deadline() {
        let mut engine = started_then_given(2_000);
        engine
            .eval_script("Object.defineProperty(globalThis, '__ract_viewport_reads', { get() { for (;;); } });")
            .expect("the app starts");
        engine.viewport_reads();
        assert_eq!(engine.fault(), Some(Fault::Turn));
    }

    #[test]
    fn a_compilation_stopped_by_the_limit_reports_it() {
        let mut engine = engine(limits(16, 0));
        let source = format!("globalThis.s = '{}';", "a".repeat(40 * MIB));
        let cache = std::env::temp_dir().join(format!("ract-too-large-{}.bin", std::process::id()));
        let error = engine.eval_source_cached(&source, "app.js", Some(&cache)).expect_err("too large to compile");
        assert_eq!(error, Fault::Memory.message());
    }

    /// `JS_FreeRuntime` asserts that nothing is left; a refusal at any point must not leak what would trip it.
    #[test]
    fn a_runtime_refused_at_any_point_can_be_dropped() {
        let scripts = [
            "let head = null; for (;;) head = { next: head };",
            "const k = []; for (let i = 0;; i++) k.push('x'.repeat(i % 5000) + i, [i], () => i, new Map([[i, {}]]));",
            "const k = []; for (;;) k.push(new ArrayBuffer(70000), new Float64Array(500));",
            "const k = []; for (let i = 0;; i++) k.push(eval('(function f' + i + '(a) { return () => a + ' + i + ' })'));",
            "(async () => { const k = []; for (let i = 0;; i++) { k.push(new Promise(() => {})); await i; } })();",
            "function* g() { let i = 0; for (;;) yield i++; } const k = []; for (;;) { const it = g(); it.next(); k.push(it, new Proxy({}, {}), /a(b)c/g.exec('abc'), new Error('e')); }",
            "let s = ''; const k = []; for (;;) { s += 'abcdefgh'; k.push(JSON.parse('{\"a\":[1,2,{\"b\":\"' + s.length + '\"}]}'), 1n << 4000n, Symbol('q'), new WeakRef({}), new FinalizationRegistry(() => {})); }",
        ];
        for i in 0..350 {
            let memory_bytes = (MIN_MEMORY + i * 7919) as u64;
            let watch = Watch::new(JsLimits { memory_bytes, turn: Duration::from_secs(60) }, Default::default());
            let (rt, ctx) = scripted(&watch);
            let _turn = watch.enter();
            let _ = run(&ctx, scripts[i % scripts.len()]);
            assert_eq!(watch.fault(), Some(Fault::Memory), "script {}", i % scripts.len());
            drop(ctx);
            drop(rt);
        }
    }
}
