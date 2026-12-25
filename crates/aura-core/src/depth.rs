//! How deep a screen may be. The walks that convert, lay out and paint one call themselves once for each level, so a screen
//! deeper than the stack has room for would end the process.

use crate::element::Element;

/// The levels of the deepest screen that is laid out and painted, as `Element::depth` counts them.
pub const MAX_DEPTH: usize = 512;

/// The most stack that one level takes, measured on each kind of box. A table takes twice as much: it is laid out as a box
/// in another. A build without optimizations takes several times more.
const LEVEL_STACK: usize = if cfg!(debug_assertions) { 130 << 10 } else { 28 << 10 };

/// A screen of so few levels is drawn on whatever stack there is: the tests draw theirs on threads of 2 MiB.
const SHALLOW: usize = 24;

/// The stack left aside for what does not grow with the screen.
const BASE_STACK: usize = 512 << 10;

/// The stack that a script may use, in a page and in a worker.
pub const SCRIPT_STACK: usize = 8 << 20;

/// The stack a thread needs to run an app and draw any screen of it: what a script may use, and under it a layout of the
/// deepest screen, which a script asks for when it reads a box. It is reserved address space, committed as it is used.
pub const STACK_BYTES: usize = if cfg!(debug_assertions) { 160 << 20 } else { 64 << 20 };

const _: () = assert!(SCRIPT_STACK + stack_for(2 * MAX_DEPTH) <= STACK_BYTES);

const fn stack_for(levels: usize) -> usize {
    BASE_STACK + levels * LEVEL_STACK
}

/// Whether this thread has the stack to go down `levels` levels of a screen. A thread with `STACK_BYTES` has it for
/// `MAX_DEPTH`. The window of an app has the stack its program was linked with, which may be less.
pub fn has_stack_for(levels: usize) -> bool {
    levels <= SHALLOW || stack_left().map_or(true, |left| left >= stack_for(levels))
}

/// Whether `root` can be laid out and painted on this thread.
pub fn fits(root: &Element) -> bool {
    root.depth() <= MAX_DEPTH && has_stack_for(root.stack_levels())
}

/// The stack this thread still has, where the system says.
#[cfg(windows)]
fn stack_left() -> Option<usize> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: it writes the two numbers and nothing else.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    Some((std::ptr::addr_of!(high) as usize).saturating_sub(low))
}

#[cfg(not(windows))]
fn stack_left() -> Option<usize> {
    None
}
