//! Tells the thread that runs an engine that work for it came from another thread: the reply of a fetch, a decoded
//! image, a message of a Web Worker. A host that ticks the engine on a clock needs none of this. One that sleeps until
//! `JsEngine::next_due` does, since nothing in that time says when a reply will come.

use std::cell::RefCell;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

thread_local! {
    static HOOK: RefCell<Waker> = const { RefCell::new(Waker(None)) };
}

/// Calls `wake` when another thread has queued something for an engine of this thread, which its next tick will deliver.
/// Set it before the engine starts: work begun earlier does not know of it. `wake` runs on the thread that queued it.
pub fn on_work(wake: impl Fn() + Send + Sync + 'static) {
    HOOK.with(|slot| *slot.borrow_mut() = Waker(Some(Arc::new(wake))));
}

/// The hook of the thread it was taken on, for another thread to call.
#[derive(Clone)]
pub(crate) struct Waker(Option<Arc<dyn Fn() + Send + Sync>>);

impl Waker {
    pub(crate) fn here() -> Self {
        HOOK.with(|slot| slot.borrow().clone())
    }

    /// Called once the work is in its queue, never before.
    pub(crate) fn wake(&self) {
        if let Some(wake) = &self.0 {
            wake();
        }
    }
}

/// What the thread of a Web Worker sleeps on: a flag that stays raised until a wait takes it, so that no signal is lost
/// between looking for work and sleeping.
#[derive(Default)]
pub(crate) struct Signal {
    raised: Mutex<bool>,
    changed: Condvar,
}

impl Signal {
    pub(crate) fn raise(&self) {
        *self.raised.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_one();
    }

    /// Waits for a signal, or until `due` if there is one, and lowers the flag.
    pub(crate) fn wait(&self, due: Option<Instant>) {
        let mut raised = self.raised.lock().unwrap_or_else(PoisonError::into_inner);
        while !*raised {
            raised = match due.map(|due| due.saturating_duration_since(Instant::now())) {
                Some(Duration::ZERO) => break,
                Some(left) => self.changed.wait_timeout(raised, left).unwrap_or_else(PoisonError::into_inner).0,
                None => self.changed.wait(raised).unwrap_or_else(PoisonError::into_inner),
            };
        }
        *raised = false;
    }
}
