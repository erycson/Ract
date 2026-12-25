//! How many sessions start at once. Starting one keeps a processor busy: the app is loaded and its first screen is made. With
//! more of them than processors none is done sooner, all are done later, and the threads that answer the clients in the meantime
//! hardly run, so that clients give up and ask for one more session. Past the limit a connection waits for its turn, in the
//! order in which they came, and one whose client leaves while it waits has cost nothing.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use ract_net::Waker;

pub(crate) struct Starts {
    most: usize,
    line: Mutex<Line>,
}

#[derive(Default)]
struct Line {
    /// How many are starting.
    starting: usize,
    /// Those that wait, the first to go first, each with the number of its `Turn`.
    waiting: VecDeque<(u64, Waker)>,
    /// How many have come so far, which numbers each.
    came: u64,
}

impl Starts {
    /// At most `most` at once, or as many as there are processors for this process. Never none, and two when it is not given:
    /// one app that is slow to start then does not hold up every other client.
    pub(crate) fn new(most: Option<usize>) -> Self {
        Self { most: most.unwrap_or_else(|| processors().max(2)).max(1), line: Mutex::default() }
    }

    fn line(&self) -> MutexGuard<'_, Line> {
        self.line.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a place at the end of the line. `waker` is woken when it may be the turn of who took it.
    pub(crate) fn wait(&self, waker: Waker) -> Turn<'_> {
        let mut line = self.line();
        line.came += 1;
        let number = line.came;
        line.waiting.push_back((number, waker));
        Turn { starts: self, number, come: false }
    }
}

/// A place in the line, and then one of those that start. It is given up when dropped.
pub(crate) struct Turn<'a> {
    starts: &'a Starts,
    number: u64,
    come: bool,
}

impl Turn<'_> {
    /// Whether the turn has come. Once it has, it lasts until this is dropped.
    pub(crate) fn has_come(&mut self) -> bool {
        if self.come {
            return true;
        }
        let mut line = self.starts.line();
        let free = self.starts.most - line.starting;
        let Some(at) = line.waiting.iter().take(free).position(|(number, _)| *number == self.number) else {
            return false;
        };
        line.waiting.remove(at);
        line.starting += 1;
        self.come = true;
        true
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut line = self.starts.line();
        if self.come {
            line.starting -= 1;
        } else {
            line.waiting.retain(|(number, _)| *number != self.number);
        }
        let free = self.starts.most - line.starting;
        line.waiting.iter().take(free).for_each(|(_, waker)| waker.wake());
    }
}

/// The processors that this process may run on.
#[cfg(windows)]
fn processors() -> usize {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    // The library's count is of all that the system has.
    let (mut own, mut system) = (0usize, 0usize);
    // SAFETY: the handle is this process's own, and both are written before the call returns.
    let known = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut system) }.is_ok();
    match own.count_ones() as usize {
        // Also what a process with threads in several groups of processors is told.
        0 => everything(),
        _ if !known => everything(),
        count => count,
    }
}

#[cfg(not(windows))]
fn processors() -> usize {
    everything()
}

fn everything() -> usize {
    std::thread::available_parallelism().map_or(1, |count| count.get())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use ract_net::Waiter;

    use super::*;

    #[test]
    fn no_more_start_at_once_than_may_and_the_others_go_in_the_order_they_came() {
        let starts = Starts::new(Some(2));
        let waiters: Vec<Waiter> = (0..5).map(|_| Waiter::new().unwrap()).collect();
        let mut turns: Vec<Turn> = waiters.iter().map(|waiter| starts.wait(waiter.waker())).collect();
        // Whoever asks first, the first two that came go.
        assert!(!turns[3].has_come() && !turns[2].has_come());
        assert!(turns[1].has_come() && turns[0].has_come());
        assert!(!turns[2].has_come());

        // One that leaves while it waits lets those behind it go on.
        drop(turns.remove(2));
        assert!(!turns[2].has_come());
        drop(turns.remove(0));
        let woken = Instant::now();
        waiters[3].wait(None, Duration::from_secs(60));
        assert!(woken.elapsed() < Duration::from_secs(30), "the next one was not woken");
        assert!(turns[0].has_come() && turns[1].has_come() && !turns[2].has_come());

        drop(turns);
        let line = starts.line();
        assert_eq!((line.starting, line.waiting.len()), (0, 0));
    }

    #[test]
    fn the_processors_of_this_process_are_counted() {
        assert!((1..=everything()).contains(&processors()));
        assert!(Starts::new(None).most >= 2);
    }
}
