//! Reading, checking and decoding files off the interface thread. A `DecodeQueue` has at most `MAX_WORKERS` threads,
//! started as jobs come in. A job either loads a file and checks its bytes against its digest, or decodes a picture; its
//! result is taken with `try_recv`. A job that waits, runs or has a result not yet taken gets no second one.

use std::collections::{HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use aura_render::{content_digest, Mips};

use crate::Digest;

const MAX_WORKERS: usize = 2;
/// The bytes of the files loaded and the pictures being decoded or waiting to be taken, past which no job starts. A decode
/// that does not fit waits for results to be taken; one larger than this runs alone.
const MAX_PENDING_BYTES: usize = 128 * 1024 * 1024;

/// A decoded picture, with the smaller levels it is drawn from when the renderer uses them.
#[derive(Debug, Clone)]
pub(crate) struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub mips: Option<Arc<Mips>>,
}

impl Decoded {
    pub(crate) fn plain((width, height, rgba): (u32, u32, Vec<u8>)) -> Self {
        Self { width, height, rgba, mips: None }
    }
}

/// None when the bytes are not a picture.
pub(crate) type Picture = Option<Decoded>;

/// The decode of a queue's thread: the pixels, and the levels, so that the thread that paints builds none.
fn decode_and_prepare(bytes: &[u8]) -> Picture {
    let mut picture = Decoded::plain(aura_render::decode_image_bytes(bytes)?);
    if aura_render::DRAWS_FROM_MIPS {
        picture.mips = aura_render::prepare_image(picture.width, picture.height, &picture.rgba).map(Arc::new);
    }
    Some(picture)
}
type Decode = Box<dyn Fn(&[u8]) -> Picture + Send + Sync>;
/// Gets the bytes of a file, or None when it cannot be had.
type Read = Box<dyn FnOnce() -> Option<Vec<u8>> + Send>;

/// Why a file was not loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadError {
    Unreadable,
    /// The bytes do not hash to the file's digest.
    Mismatch,
}

/// What a job is for: the decode of a file, or its load for the connection of this number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Decode,
    Load(u64),
}

enum Work {
    Decode(Arc<Vec<u8>>),
    Load(Read),
}

struct Job {
    key: (Digest, Kind),
    work: Work,
    /// The bytes the picture takes once decoded, as its header says. A load's are counted once it has read them.
    cost: usize,
}

/// A finished job.
pub(crate) enum Done {
    Decoded(Picture),
    Loaded(u64, Result<Vec<u8>, LoadError>),
}

struct Finished {
    key: (Digest, Kind),
    cost: usize,
    done: Done,
}

#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    /// The jobs waiting here, running, or with a result not taken.
    active: HashSet<(Digest, Kind)>,
    pending_bytes: usize,
    workers: usize,
    idle: usize,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    decode: Decode,
    limit: usize,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// See the module docs. Dropping it drops the jobs not started and waits for nothing: a thread that is decoding ends once
/// it has finished.
pub struct DecodeQueue {
    shared: Arc<Shared>,
    sender: Sender<Finished>,
    results: Receiver<Finished>,
}

impl std::fmt::Debug for DecodeQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DecodeQueue")
    }
}

impl Default for DecodeQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl DecodeQueue {
    /// A queue that decodes with `aura_render`. No thread starts until a job comes.
    pub fn new() -> Self {
        Self::with(Box::new(decode_and_prepare), MAX_PENDING_BYTES)
    }

    /// A queue that decodes with `decode`, which gives (width, height, RGBA), for a test of what waits on a decode.
    #[doc(hidden)]
    pub fn with_decoder(decode: impl Fn(&[u8]) -> Option<(u32, u32, Vec<u8>)> + Send + Sync + 'static) -> Self {
        Self::with(Box::new(move |bytes| decode(bytes).map(Decoded::plain)), MAX_PENDING_BYTES)
    }

    pub(crate) fn with(decode: Decode, limit: usize) -> Self {
        let shared = Arc::new(Shared { state: Mutex::default(), changed: Condvar::new(), decode, limit });
        let (sender, results) = mpsc::channel();
        Self { shared, sender, results }
    }

    /// Asks for the picture in `bytes`, whose digest is `digest` and which takes `decoded` bytes once decoded. Never waits.
    /// Returns false, with nothing queued, when there is no thread to decode it.
    pub(crate) fn submit(&mut self, digest: Digest, bytes: Arc<Vec<u8>>, decoded: usize) -> bool {
        self.push(Job { key: (digest, Kind::Decode), work: Work::Decode(bytes), cost: decoded }).is_ok()
    }

    /// Asks for the bytes `read` gets, checked against `digest`, for the connection `generation`. Never waits. Gives `read`
    /// back when there is no thread to run it.
    pub(crate) fn load(&mut self, digest: Digest, generation: u64, read: Read) -> Result<(), Read> {
        match self.push(Job { key: (digest, Kind::Load(generation)), work: Work::Load(read), cost: 0 }) {
            Err(Work::Load(read)) => Err(read),
            _ => Ok(()),
        }
    }

    /// Queues `job`, unless one of its key is there already. Gives the work back when there is no thread for it.
    fn push(&mut self, job: Job) -> Result<(), Work> {
        let mut state = self.shared.lock();
        if !state.active.insert(job.key) {
            return Ok(());
        }
        let key = job.key;
        state.jobs.push_back(job);
        if state.workers < MAX_WORKERS && state.idle < state.jobs.len() {
            let (shared, sender) = (Arc::clone(&self.shared), self.sender.clone());
            match thread::Builder::new().name("ract-decode".to_string()).spawn(move || work(&shared, &sender)) {
                Ok(_) => state.workers += 1,
                Err(e) => eprintln!("ract-client: no thread to decode a picture ({e})"),
            }
        }
        if state.workers == 0 {
            state.active.remove(&key);
            return match state.jobs.pop_back() {
                Some(job) => Err(job.work),
                None => Ok(()),
            };
        }
        drop(state);
        self.shared.changed.notify_all();
        Ok(())
    }

    /// The next finished job, if there is one.
    pub(crate) fn try_recv(&mut self) -> Option<(Digest, Done)> {
        let result = self.results.try_recv().ok()?;
        Some(self.taken(result))
    }

    fn taken(&mut self, Finished { key, cost, done }: Finished) -> (Digest, Done) {
        let mut state = self.shared.lock();
        state.active.remove(&key);
        state.pending_bytes -= cost;
        drop(state);
        self.shared.changed.notify_all();
        (key.0, done)
    }

    /// Drops the jobs not started. One that is running still gives its result.
    pub(crate) fn clear(&mut self) {
        let mut state = self.shared.lock();
        let State { jobs, active, .. } = &mut *state;
        for job in jobs.drain(..) {
            active.remove(&job.key);
        }
    }

    /// Whether a job is queued or running, or a result is not taken.
    #[cfg(test)]
    pub(crate) fn is_pending(&self) -> bool {
        !self.shared.lock().active.is_empty()
    }

    /// Waits for the next finished job.
    #[cfg(test)]
    fn recv(&mut self) -> (Digest, Done) {
        let result = self.results.recv_timeout(std::time::Duration::from_secs(10)).expect("a finished job");
        self.taken(result)
    }
}

impl Drop for DecodeQueue {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.closed = true;
        state.jobs.clear();
        drop(state);
        self.shared.changed.notify_all();
    }
}

/// One thread: takes the jobs in order, each once it fits under the limit.
fn work(shared: &Shared, results: &Sender<Finished>) {
    loop {
        let job = {
            let mut state = shared.lock();
            loop {
                if state.closed {
                    return;
                }
                let pending = state.pending_bytes;
                if let Some(job) = state.jobs.front() {
                    if pending == 0 || pending.saturating_add(job.cost) <= shared.limit {
                        break;
                    }
                }
                state.idle += 1;
                state = shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
                state.idle -= 1;
            }
            let Some(job) = state.jobs.pop_front() else { continue };
            state.pending_bytes += job.cost;
            job
        };
        let Job { key, work, mut cost } = job;
        let done = match (work, key.1) {
            (Work::Load(read), Kind::Load(generation)) => {
                let loaded = load(key.0, read);
                if let Ok(bytes) = &loaded {
                    cost = bytes.len();
                    shared.lock().pending_bytes += cost;
                }
                Done::Loaded(generation, loaded)
            }
            // A decoder that panics fails its picture, so that nothing waits for it for ever.
            (Work::Decode(bytes), _) => {
                Done::Decoded(catch_unwind(AssertUnwindSafe(|| (shared.decode)(&bytes))).unwrap_or(None))
            }
            (Work::Load(_), Kind::Decode) => continue,
        };
        if results.send(Finished { key, cost, done }).is_err() {
            return;
        }
    }
}

/// The bytes `read` gets, when they hash to `digest`.
pub(crate) fn load(digest: Digest, read: Read) -> Result<Vec<u8>, LoadError> {
    let bytes = catch_unwind(AssertUnwindSafe(read)).ok().flatten().ok_or(LoadError::Unreadable)?;
    if content_digest(&bytes) != digest {
        return Err(LoadError::Mismatch);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;

    use super::*;

    const WAIT: Duration = Duration::from_secs(10);

    /// A queue whose decoder says which bytes it was given, then waits to be let go: one send on the gate per decode.
    fn gated(limit: usize) -> (DecodeQueue, Receiver<u8>, Sender<()>) {
        let (started_tx, started) = mpsc::channel();
        let (gate, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let decode = move |bytes: &[u8]| {
            let _ = started_tx.send(bytes[0]);
            let _ = gate_rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
            Some(Decoded::plain((1, 1, vec![bytes[0]; 4])))
        };
        (DecodeQueue::with(Box::new(decode), limit), started, gate)
    }

    fn submit(queue: &mut DecodeQueue, n: u8, decoded: usize) {
        assert!(queue.submit([n; 32], Arc::new(vec![n]), decoded));
    }

    /// The next finished job, which is a decode.
    fn decoded(queue: &mut DecodeQueue) -> (Digest, Option<Vec<u8>>) {
        match queue.recv() {
            (digest, Done::Decoded(picture)) => (digest, picture.map(|p| p.rgba)),
            (_, Done::Loaded(..)) => panic!("a load"),
        }
    }

    #[test]
    fn a_digest_asked_for_twice_is_decoded_once() {
        let (mut queue, started, gate) = gated(usize::MAX);
        submit(&mut queue, 1, 4);
        submit(&mut queue, 1, 4);
        gate.send(()).unwrap();
        assert_eq!(decoded(&mut queue), ([1; 32], Some(vec![1; 4])));
        assert_eq!(started.try_iter().collect::<Vec<_>>(), [1]);
        // Once its result is taken, it may be asked for again.
        submit(&mut queue, 1, 4);
        gate.send(()).unwrap();
        queue.recv();
        assert_eq!(started.try_iter().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn past_the_limit_a_job_waits_for_a_result_to_be_taken_and_none_is_dropped() {
        let (mut queue, started, gate) = gated(100);
        gate.send(()).unwrap();
        gate.send(()).unwrap();
        submit(&mut queue, 1, 100);
        submit(&mut queue, 2, 100);
        assert_eq!(started.recv_timeout(WAIT), Ok(1));
        // The first one's bytes are pending until it is taken, so the second does not start, idle thread or not.
        assert_eq!(started.recv_timeout(Duration::from_millis(200)), Err(RecvTimeoutError::Timeout));
        assert_eq!(queue.recv().0, [1; 32]);
        assert_eq!(started.recv_timeout(WAIT), Ok(2));
        assert_eq!(queue.recv().0, [2; 32]);
    }

    #[test]
    fn a_picture_over_the_limit_is_decoded_alone() {
        let (mut queue, _started, gate) = gated(10);
        gate.send(()).unwrap();
        submit(&mut queue, 1, 1000);
        assert_eq!(queue.recv().0, [1; 32]);
    }

    #[test]
    fn closing_waits_for_no_decode_and_starts_none_of_the_jobs_left() {
        let (mut queue, started, gate) = gated(usize::MAX);
        for n in 1..=4 {
            submit(&mut queue, n, 4);
        }
        // Both threads are inside a decode that has not been let go.
        let mut running = [started.recv_timeout(WAIT).unwrap(), started.recv_timeout(WAIT).unwrap()];
        running.sort_unstable();
        assert_eq!(running, [1, 2]);
        drop(queue);
        drop(gate);
        // The decoder is dropped, and its sender with it, only once every thread has ended.
        assert_eq!(started.recv_timeout(WAIT), Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn a_decoder_that_panics_fails_its_picture() {
        let mut queue = DecodeQueue::with(Box::new(|_| panic!("a decoder that fails")), usize::MAX);
        assert!(queue.submit([1; 32], Arc::new(Vec::new()), 4));
        assert_eq!(decoded(&mut queue), ([1; 32], None));
    }

    #[test]
    fn a_load_runs_on_another_thread_and_checks_the_digest() {
        let mut queue = DecodeQueue::new();
        let bytes = b"a file".to_vec();
        let digest = content_digest(&bytes);
        let cases: [(Digest, Option<Vec<u8>>, Result<Vec<u8>, LoadError>); 3] = [
            (digest, Some(bytes.clone()), Ok(bytes.clone())),
            ([1; 32], Some(bytes), Err(LoadError::Mismatch)),
            ([2; 32], None, Err(LoadError::Unreadable)),
        ];
        let caller = thread::current().id();
        for (digest, file, expected) in cases {
            let read = move || {
                assert_ne!(thread::current().id(), caller);
                file
            };
            assert!(queue.load(digest, 0, Box::new(read)).is_ok());
            let (of, Done::Loaded(0, loaded)) = queue.recv() else { panic!("a load") };
            assert_eq!((of, loaded), (digest, expected));
        }
        assert_eq!(queue.shared.lock().pending_bytes, 0);
    }
}
