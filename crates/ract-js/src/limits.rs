//! Limits on what one QuickJS runtime may use: the memory of its heap, and the time of one turn (one call from the host
//! into JS). A runtime that passes a limit is faulted for good. Its running script is interrupted with an error that
//! `try` cannot catch, and the host runs nothing more in it: an app that was stopped halfway is not continued.
//!
//! Not covered by the memory limit: what Rust allocates for the app (decoded images, audio, canvas pixels, fetch
//! bodies, fonts, layout and the frame), WebAssembly memory, and SharedArrayBuffer memory. Not covered by the turn
//! limit while it lasts: a native call that does not return (a blocking read, `Atomics.wait` in a worker). One that
//! returns late faults the runtime then.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rquickjs::allocator::{Allocator, RustAllocator};
use rquickjs::{Ctx, JsLifetime, Runtime};

/// The limits of a runtime. Zero turns a limit off, which is the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JsLimits {
    /// Bytes the QuickJS heap may hold.
    pub memory_bytes: u64,
    /// How long one turn may run.
    pub turn: Duration,
}

/// The limit a runtime passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Memory,
    Turn,
}

impl Fault {
    /// What the client is told. An engine that fails because of a fault fails with exactly this text.
    pub fn message(self) -> &'static str {
        match self {
            Self::Memory => "the app ran out of memory",
            Self::Turn => "the app ran too long without yielding",
        }
    }

    pub fn from_message(message: &str) -> Option<Self> {
        [Self::Memory, Self::Turn].into_iter().find(|fault| fault.message() == message)
    }
}

/// Memory allowed past the limit once it has been passed, so that QuickJS can still build the error and unwind.
/// Without it, an error that cannot be allocated reaches paths in QuickJS that abort the process.
const UNWIND_RESERVE: usize = 16 * 1024 * 1024;

/// The state of one runtime's limits, shared by its allocator, its interrupt handler and its host.
pub(crate) struct Watch {
    limits: JsLimits,
    start: Instant,
    /// Nanoseconds after `start` at which the running turn is over. Zero between turns.
    deadline: AtomicU64,
    fault: AtomicU8,
    /// Set by the owner of a worker that no longer wants it.
    cancelled: Arc<AtomicBool>,
}

impl Watch {
    pub(crate) fn new(limits: JsLimits, cancelled: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Self { limits, start: Instant::now(), deadline: AtomicU64::new(0), fault: AtomicU8::new(0), cancelled })
    }

    pub(crate) fn limits(&self) -> JsLimits {
        self.limits
    }

    pub(crate) fn fault(&self) -> Option<Fault> {
        match self.fault.load(Ordering::Relaxed) {
            1 => Some(Fault::Memory),
            2 => Some(Fault::Turn),
            _ => None,
        }
    }

    /// Faults the runtime. The first fault is the one that stays.
    pub(crate) fn trip(&self, fault: Fault) {
        let code = match fault {
            Fault::Memory => 1,
            Fault::Turn => 2,
        };
        let _ = self.fault.compare_exchange(0, code, Ordering::Relaxed, Ordering::Relaxed);
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    /// The interrupt handler: whether the running script must stop.
    fn should_stop(&self) -> bool {
        if self.fault().is_some() || self.cancelled.load(Ordering::Relaxed) {
            return true;
        }
        let deadline = self.deadline.load(Ordering::Relaxed);
        if deadline != 0 && self.now() >= deadline {
            self.trip(Fault::Turn);
            return true;
        }
        false
    }

    /// The time the running turn has left, or `None` when turns have no limit.
    pub(crate) fn time_left(&self) -> Option<Duration> {
        let deadline = self.deadline.load(Ordering::Relaxed);
        (deadline != 0).then(|| Duration::from_nanos(deadline.saturating_sub(self.now())))
    }

    /// Starts a turn, which ends when the guard is dropped. A turn started inside another is part of it. `None` when
    /// the runtime is faulted: nothing more runs in it.
    pub(crate) fn enter(self: &Arc<Self>) -> Option<Turn> {
        if self.fault().is_some() {
            return None;
        }
        let limit = self.limits.turn.as_nanos() as u64;
        let outer = limit != 0 && self.deadline.load(Ordering::Relaxed) == 0;
        if outer {
            self.deadline.store(self.now().saturating_add(limit), Ordering::Relaxed);
        }
        Some(Turn(outer.then(|| Arc::clone(self))))
    }
}

pub(crate) struct Turn(Option<Arc<Watch>>);

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(watch) = &self.0 {
            // A native call runs no interrupt handler, so a turn it made late is found here.
            if watch.now() >= watch.deadline.swap(0, Ordering::Relaxed) {
                watch.trip(Fault::Turn);
            }
        }
    }
}

/// The Rust allocator, refusing what would take the heap past the limit.
struct Capped {
    used: usize,
    limit: usize,
    watch: Arc<Watch>,
}

impl Capped {
    fn admits(&self, more: usize) -> bool {
        let reserve = if self.watch.fault() == Some(Fault::Memory) { UNWIND_RESERVE } else { 0 };
        let fits = self.used.saturating_add(more) <= self.limit.saturating_add(reserve);
        if !fits {
            self.watch.trip(Fault::Memory);
        }
        fits
    }

    fn count(&mut self, ptr: *mut u8) -> *mut u8 {
        if !ptr.is_null() {
            // SAFETY: `ptr` came from `RustAllocator`.
            self.used += unsafe { RustAllocator::usable_size(ptr) };
        }
        ptr
    }
}

// SAFETY: every pointer is `RustAllocator`'s; this only counts them and refuses some requests.
unsafe impl Allocator for Capped {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if !self.admits(size) {
            return std::ptr::null_mut();
        }
        let ptr = RustAllocator.alloc(size);
        self.count(ptr)
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        if !self.admits(count.saturating_mul(size)) {
            return std::ptr::null_mut();
        }
        let ptr = RustAllocator.calloc(count, size);
        self.count(ptr)
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        // SAFETY: the caller passes a pointer of this allocator.
        unsafe {
            self.used -= RustAllocator::usable_size(ptr);
            RustAllocator.dealloc(ptr);
        }
    }

    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        if ptr.is_null() {
            return self.alloc(new_size);
        }
        // SAFETY: the caller passes a pointer of this allocator, which stays valid when the request is refused.
        unsafe {
            let old = RustAllocator::usable_size(ptr);
            if !self.admits(new_size.saturating_sub(old)) {
                return std::ptr::null_mut();
            }
            let moved = RustAllocator.realloc(ptr, new_size);
            if !moved.is_null() {
                self.used -= old;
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
    let limits = watch.limits();
    let rt = match usize::try_from(limits.memory_bytes).unwrap_or(usize::MAX) {
        0 => Runtime::new()?,
        limit => Runtime::new_with_alloc(Capped { used: 0, limit, watch: Arc::clone(watch) })?,
    };
    if interruptible || limits != JsLimits::default() {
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
    ctx.store_userdata(WatchHandle(Arc::clone(watch)))
        .map(|_| ())
        .map_err(|_| "runtime limits could not be stored".to_string())
}

pub(crate) fn of(ctx: &Ctx<'_>) -> Option<Arc<Watch>> {
    ctx.userdata::<WatchHandle>().map(|handle| Arc::clone(&handle.0))
}
