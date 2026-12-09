//! Opt-in frame timing for `RACT_PERF=1`. Each frame prints one `[perf] frame` line to stderr with the time of each
//! phase, and startup prints `[perf] milestone` lines with wall-clock time. Unset, every call returns at once.

use std::cell::RefCell;
use std::fmt::{Display, Write as _};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Whether `RACT_PERF` is set. Read once, so a frame does not read the environment.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RACT_PERF").is_some())
}

thread_local! {
    /// The ` key=value` pairs noted since the last frame line.
    static NOTES: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Adds ` key=value` to the frame line printed next.
pub fn note(key: &str, value: impl Display) {
    if enabled() {
        NOTES.with(|notes| {
            let _ = write!(notes.borrow_mut(), " {key}={value}");
        });
    }
}

/// Adds ` key=<ms since start>` to the frame line printed next, in milliseconds with two decimals.
pub fn note_ms(key: &str, start: Instant) {
    if enabled() {
        note(key, format_args!("{:.2}", start.elapsed().as_secs_f64() * 1000.0));
    }
}

/// Prints the frame line that holds the notes so far, with the frame's total time since `start`, and clears them.
pub fn end_frame(reason: &str, start: Instant) {
    if enabled() {
        let notes = NOTES.with(|notes| std::mem::take(&mut *notes.borrow_mut()));
        eprintln!("[perf] frame reason={reason} total_ms={:.2}{notes}", start.elapsed().as_secs_f64() * 1000.0);
    }
}

/// Prints a startup milestone with the wall-clock time in epoch milliseconds, so a driver can time it from its launch.
pub fn milestone(name: &str) {
    if enabled() {
        let epoch_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        eprintln!("[perf] milestone {name} epoch_ms={epoch_ms}");
    }
}
