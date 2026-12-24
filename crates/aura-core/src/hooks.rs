//! React-compatible hooks: `use_state`, `use_effect`, `use_ref`, `use_memo`.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::scrolling::{ScrollAction, ScrollRequest};

struct EffectSlot {
    deps_hash: u64,
    cleanup: Option<Box<dyn FnOnce()>>,
}

pub struct HookContext {
    slots: Rc<RefCell<Vec<Box<dyn Any>>>>,
    effects: Vec<(usize, Box<dyn FnOnce() -> Option<Box<dyn FnOnce()>>>)>,
    cursor: usize,
    dirty: Rc<Cell<bool>>,
    /// Set by a root that returns the element it returned last frame, so the window keeps the layout it made for it.
    root_unchanged: bool,
    /// Scrolls the root asked for that no frame has applied yet, and the sequence number of the last one.
    scroll_requests: Vec<ScrollRequest>,
    scroll_seq: u64,
}

impl HookContext {
    pub fn new(dirty: Rc<Cell<bool>>) -> Self {
        Self {
            slots: Rc::new(RefCell::new(Vec::new())),
            effects: Vec::new(),
            cursor: 0,
            dirty,
            root_unchanged: false,
            scroll_requests: Vec::new(),
            scroll_seq: 0,
        }
    }

    pub fn reset_cursor(&mut self) {
        self.cursor = 0;
        self.effects.clear();
        self.root_unchanged = false;
    }

    /// Tells the window that the root returned the element it returned last frame, so that frame's layout still holds.
    pub fn mark_root_unchanged(&mut self) {
        self.root_unchanged = true;
    }

    /// Whether the root returned the element it returned last frame, as `mark_root_unchanged` says.
    pub fn root_unchanged(&self) -> bool {
        self.root_unchanged
    }

    /// Asks the frame being drawn to scroll, once it is laid out.
    pub fn request_scroll(&mut self, key: u64, action: ScrollAction) {
        self.scroll_seq += 1;
        self.scroll_requests.push(ScrollRequest { seq: self.scroll_seq, key, action });
    }

    /// The scrolls no frame has applied yet. A host that lays nothing out takes them, to have them applied elsewhere.
    pub fn take_scroll_requests(&mut self) -> Vec<ScrollRequest> {
        std::mem::take(&mut self.scroll_requests)
    }

    pub fn flush_effects(&mut self) {
        let pending = std::mem::take(&mut self.effects);
        for (idx, run) in pending {
            let cleanup = run();
            let mut slots = self.slots.borrow_mut();
            if let Some(slot) = slots.get_mut(idx) {
                if let Some(eff) = slot.downcast_mut::<EffectSlot>() {
                    eff.cleanup = cleanup;
                }
            }
        }
    }
}

pub struct StateSetter<T> {
    slots: Rc<RefCell<Vec<Box<dyn Any>>>>,
    index: usize,
    dirty: Rc<Cell<bool>>,
    _marker: std::marker::PhantomData<T>,
}

impl<T> Clone for StateSetter<T> {
    fn clone(&self) -> Self {
        Self {
            slots: Rc::clone(&self.slots),
            index: self.index,
            dirty: Rc::clone(&self.dirty),
            _marker: std::marker::PhantomData,
        }
    }
}

impl<T: 'static + Clone> StateSetter<T> {
    pub fn set(&self, value: T) {
        let mut slots = self.slots.borrow_mut();
        if let Some(slot) = slots.get_mut(self.index) {
            if let Some(typed) = slot.downcast_mut::<T>() {
                *typed = value;
                self.dirty.set(true);
            }
        }
    }

    pub fn update(&self, f: impl FnOnce(&mut T)) {
        let mut slots = self.slots.borrow_mut();
        if let Some(slot) = slots.get_mut(self.index) {
            if let Some(typed) = slot.downcast_mut::<T>() {
                f(typed);
                self.dirty.set(true);
            }
        }
    }
}

pub fn use_state<T: 'static + Clone>(
    cx: &mut HookContext,
    init: impl FnOnce() -> T,
) -> (T, StateSetter<T>) {
    let idx = cx.cursor;
    cx.cursor += 1;

    let mut slots = cx.slots.borrow_mut();
    if idx >= slots.len() {
        slots.push(Box::new(init()));
    }
    let current = slots[idx]
        .downcast_ref::<T>()
        .expect("Hook type mismatch at same call order")
        .clone();

    let setter = StateSetter {
        slots: Rc::clone(&cx.slots),
        index: idx,
        dirty: Rc::clone(&cx.dirty),
        _marker: std::marker::PhantomData,
    };
    (current, setter)
}

pub fn use_ref<T: 'static>(cx: &mut HookContext, init: impl FnOnce() -> T) -> Rc<RefCell<T>> {
    let idx = cx.cursor;
    cx.cursor += 1;

    let mut slots = cx.slots.borrow_mut();
    if idx >= slots.len() {
        slots.push(Box::new(Rc::new(RefCell::new(init()))));
    }
    slots[idx]
        .downcast_ref::<Rc<RefCell<T>>>()
        .expect("use_ref type mismatch")
        .clone()
}

pub fn use_memo<T: 'static + Clone, D: std::hash::Hash>(
    cx: &mut HookContext,
    deps: &D,
    compute: impl FnOnce() -> T,
) -> T {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    deps.hash(&mut hasher);
    let hash = hasher.finish();

    let idx = cx.cursor;
    cx.cursor += 1;

    let mut slots = cx.slots.borrow_mut();
    if idx >= slots.len() {
        let val = compute();
        slots.push(Box::new((hash, val.clone())));
        return val;
    }
    let slot = slots[idx]
        .downcast_mut::<(u64, T)>()
        .expect("use_memo type mismatch");
    if slot.0 != hash {
        slot.0 = hash;
        slot.1 = compute();
    }
    slot.1.clone()
}

pub fn use_effect<D: std::hash::Hash, F>(cx: &mut HookContext, deps: &D, effect: F)
where
    F: FnOnce() -> Option<Box<dyn FnOnce()>> + 'static,
{
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    deps.hash(&mut hasher);
    let hash = hasher.finish();

    let idx = cx.cursor;
    cx.cursor += 1;

    let mut slots = cx.slots.borrow_mut();
    let should_run = if idx >= slots.len() {
        slots.push(Box::new(EffectSlot {
            deps_hash: hash,
            cleanup: None,
        }));
        true
    } else {
        let slot = slots[idx]
            .downcast_mut::<EffectSlot>()
            .expect("use_effect slot mismatch");
        if slot.deps_hash != hash {
            if let Some(cleanup) = slot.cleanup.take() {
                cleanup();
            }
            slot.deps_hash = hash;
            true
        } else {
            false
        }
    };

    if should_run {
        cx.effects.push((idx, Box::new(effect)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn use_state_persists_and_updates() {
        let dirty = Rc::new(Cell::new(false));
        let mut cx = HookContext::new(Rc::clone(&dirty));

        let (val, setter) = use_state(&mut cx, || 10);
        assert_eq!(val, 10);

        setter.update(|v| *v += 5);
        assert!(dirty.get());

        cx.reset_cursor();
        let (val2, _) = use_state(&mut cx, || 0);
        assert_eq!(val2, 15);
    }

    #[test]
    fn the_root_mark_lasts_until_the_next_frame_resets_the_cursor() {
        let mut cx = HookContext::new(Rc::new(Cell::new(false)));
        assert!(!cx.root_unchanged());
        cx.mark_root_unchanged();
        assert!(cx.root_unchanged());
        cx.reset_cursor();
        assert!(!cx.root_unchanged());
    }

    #[test]
    fn use_memo_recomputes_only_on_dep_change() {
        let dirty = Rc::new(Cell::new(false));
        let mut cx = HookContext::new(dirty);
        let mut runs = 0;

        let v1 = use_memo(&mut cx, &1, || {
            runs += 1;
            "a".to_string()
        });
        assert_eq!(v1, "a");
        assert_eq!(runs, 1);

        cx.reset_cursor();
        let v2 = use_memo(&mut cx, &1, || {
            runs += 1;
            "b".to_string()
        });
        assert_eq!(v2, "a");
        assert_eq!(runs, 1);

        cx.reset_cursor();
        let v3 = use_memo(&mut cx, &2, || {
            runs += 1;
            "b".to_string()
        });
        assert_eq!(v3, "b");
        assert_eq!(runs, 2);
    }
}
