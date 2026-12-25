//! Many clients at once over TLS with credentials, half of a server in events mode and half of one in tree mode: each
//! connects, gets its first screen, clicks a few times and leaves. The servers run in processes of their own (this same
//! program), so that their memory is theirs. It measures and prints; what it asserts is that every client is served, or,
//! with the server as it comes, that those over its limits are turned away at once and nobody hangs.
//!
//! ```text
//! cargo build --release --examples -p ract-client
//! cargo test --release -p ract-client --test load -- --ignored --nocapture --test-threads=1
//! ```
#![cfg(windows)]

#[path = "../../ract-net/tests/certs/mod.rs"]
mod certs;
#[path = "../../ract-server/tests/common/mod.rs"]
mod common;
#[path = "../../ract-server/tests/peer/mod.rs"]
mod peer;

use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use aura_core::TextFonts;
use aura_render::DisplayCommand;
use certs::Authority;
use peer::Peer;
use ract_client::{text_centre, texts, Client, ClientOptions, ConnState, Credential, Endpoint, Fingerprint, Target, TlsConnector};
use ract_net::{Link, TlsAcceptor};
use ract_remote::{Button, Event, PointerMode};
use ract_server::{serve, AppSpec, Auth, Isolation, Options, TlsFiles};

const APP: &str = r#"
    function App() {
        const [count, setCount] = React.useState(0);
        return <div>
            <span>{`Count ${count}`}</span>
            <button onClick={() => setCount(count + 1)}>Click</button>
            {Array.from({ length: 100 }, (_, i) => <div key={i}>{`Row ${i}`}</div>)}
        </div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

const CLICKS: usize = 3;
const SECRET: &str = "load-test-value";
/// The longest one client may take, from its start to its last click.
const PATIENCE: Duration = Duration::from_secs(300);

// The server's process.

/// Not a test: the server of the tests below, in a process of its own. It ends when its input closes.
#[test]
#[ignore = "the server process of the load tests"]
fn server_process() {
    let Ok(folder) = std::env::var("RACT_LOAD_DIR") else { return };
    let folder = PathBuf::from(folder);
    let number = |name: &str| std::env::var(name).ok().and_then(|value| value.parse::<usize>().ok());
    let isolation = if std::env::var_os("RACT_LOAD_THREAD").is_some() { Isolation::Thread } else { Isolation::Process };
    common::ISOLATION.set(Some(isolation));
    let mut options = Options {
        tls: Some(TlsFiles { certificate: folder.join("cert.pem"), key: folder.join("key.pem") }),
        auth: Auth::Tokens(folder.join("tokens")),
        pointer: if std::env::var_os("RACT_LOAD_TREE").is_some() { PointerMode::Tree } else { PointerMode::Events },
        ..common::options()
    };
    if let Some(limit) = number("RACT_LOAD_CONNECTIONS") {
        options.max_connections = limit;
    }
    if let Some(limit) = number("RACT_LOAD_PENDING") {
        options.pending_per_ip = limit;
    }
    thread::spawn(|| {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        std::process::exit(0);
    });
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    println!("ADDR {}", listener.local_addr().unwrap());
    let app = AppSpec { css: String::new(), source: APP.to_string(), filename: "App.tsx".to_string() };
    serve(listener, app, options).expect("the server starts");
}

/// The operator's settings. None is the server's default.
#[derive(Clone, Copy)]
struct Limits {
    connections: Option<usize>,
    pending: Option<usize>,
}

struct Server {
    process: Child,
    addr: SocketAddr,
    log: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(folder: &PathBuf, mode: PointerMode, isolation: Isolation, limits: Limits) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["server_process", "--exact", "--ignored", "--nocapture"])
            .env("RACT_LOAD_DIR", folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(0x0800_0000);
        if mode == PointerMode::Tree {
            command.env("RACT_LOAD_TREE", "1");
        }
        if isolation == Isolation::Thread {
            command.env("RACT_LOAD_THREAD", "1");
        }
        if let Some(limit) = limits.connections {
            command.env("RACT_LOAD_CONNECTIONS", limit.to_string());
        }
        if let Some(limit) = limits.pending {
            command.env("RACT_LOAD_PENDING", limit.to_string());
        }
        let mut process = command.spawn().expect("the server");
        let log = Arc::new(Mutex::new(Vec::new()));
        let (errors, lines) = (process.stderr.take().unwrap(), Arc::clone(&log));
        thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                lines.lock().unwrap().push(line);
            }
        });
        let mut out = BufReader::new(process.stdout.take().unwrap()).lines().map_while(Result::ok);
        let addr = out.find_map(|line| line.split_once("ADDR ").and_then(|(_, addr)| addr.parse().ok()));
        let addr = addr.expect("the server's address");
        thread::spawn(move || out.for_each(drop));
        Self { process, addr, log }
    }

    fn lines_with(&self, part: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|line| line.contains(part)).count()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

// The memory of the server's processes.

#[repr(C)]
struct ProcessEntry {
    size: u32,
    usage: u32,
    pid: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    priority: i32,
    flags: u32,
    name: [u16; 260],
}

#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    size: u32,
    faults: u32,
    peak_working_set: usize,
    working_set: usize,
    quota: [usize; 4],
    pagefile: usize,
    peak_pagefile: usize,
    private: usize,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
    fn Process32FirstW(snapshot: isize, entry: *mut ProcessEntry) -> i32;
    fn Process32NextW(snapshot: isize, entry: *mut ProcessEntry) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn CloseHandle(handle: isize) -> i32;
    fn K32GetProcessMemoryInfo(process: isize, counters: *mut MemoryCounters, size: u32) -> i32;
}

/// The committed private memory of a process, 0 if it has ended.
fn committed(pid: u32) -> usize {
    let mut counters = MemoryCounters::default();
    let size = std::mem::size_of::<MemoryCounters>() as u32;
    // SAFETY: the structure is of the size given, and the handle is closed once.
    unsafe {
        let process = OpenProcess(0x1000, 0, pid);
        if process == 0 {
            return 0;
        }
        let read = K32GetProcessMemoryInfo(process, &mut counters, size);
        CloseHandle(process);
        if read == 0 {
            0
        } else {
            counters.private
        }
    }
}

/// The processes that `parent` started and that run now.
fn children(parent: u32) -> Vec<u32> {
    let mut found = Vec::new();
    // SAFETY: the entry says its size, as the calls want, and the snapshot is closed once.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(2, 0);
        let mut entry: ProcessEntry = std::mem::zeroed();
        entry.size = std::mem::size_of::<ProcessEntry>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            // The console that the system gives a program with none is not a session's.
            let name = String::from_utf16_lossy(&entry.name);
            if entry.parent == parent && !name.starts_with("conhost.exe") {
                found.push(entry.pid);
            }
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    found
}

/// The most that the servers and the processes of their sessions had committed at one look, in bytes.
struct Sampler {
    stop: Arc<AtomicBool>,
    thread: thread::JoinHandle<(usize, usize, usize)>,
}

impl Sampler {
    fn start(servers: Vec<u32>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let (mut own, mut all, mut most) = (0, 0, 0);
            while !stopped.load(Ordering::SeqCst) {
                let sessions: Vec<u32> = servers.iter().flat_map(|server| children(*server)).collect();
                let these: usize = servers.iter().map(|pid| committed(*pid)).sum();
                own = own.max(these);
                all = all.max(these + sessions.iter().map(|pid| committed(*pid)).sum::<usize>());
                most = most.max(sessions.len());
                thread::sleep(Duration::from_millis(100));
            }
            (own, all, most)
        });
        Self { stop, thread }
    }

    /// The peak of the servers alone, of them with their sessions' processes, and the most such processes at once.
    fn finish(self) -> (usize, usize, usize) {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.join().unwrap()
    }
}

// The clients.

struct Setup {
    folder: PathBuf,
    pin: TlsConnector,
}

fn setup(test: &str) -> Setup {
    let identity = Authority::new("ract test authority").issue("127.0.0.1");
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("load-{test}"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("cert.pem"), &identity.certificate).unwrap();
    std::fs::write(folder.join("key.pem"), &identity.key).unwrap();
    std::fs::write(folder.join("tokens"), format!("ana:{SECRET}\n")).unwrap();
    let acceptor = TlsAcceptor::from_pem(identity.certificate.as_bytes(), identity.key.as_bytes()).unwrap();
    let pin: Fingerprint = acceptor.fingerprint().to_string().parse().unwrap();
    Setup { folder, pin: TlsConnector::pinned(pin).unwrap() }
}

#[derive(Debug, Default)]
struct Outcome {
    first_screen: Option<Duration>,
    whole: Duration,
    /// Times that a connection that had shown the screen was lost.
    drops: usize,
    /// Times that one that had not was lost, and tried again.
    retries: usize,
    failure: Option<String>,
}

/// One client's visit: the first screen, `CLICKS` clicks, and away.
fn visit(target: Target, tree: bool, start: &Barrier) -> Outcome {
    let mut fonts = tree.then(TextFonts::new);
    start.wait();
    let began = Instant::now();
    let mut client = Client::start(target, 400, 600, 1.0, ClientOptions::default());
    let mut outcome = Outcome::default();
    let mut screen: Vec<DisplayCommand> = Vec::new();
    let mut count = 0;
    let mut was = ConnState::Connecting;
    let failure = loop {
        if let Err(e) = client.poll() {
            break Some(e);
        }
        if let Some(fonts) = fonts.as_mut() {
            match client.draw_tree(fonts) {
                Ok(Some(commands)) => screen = commands,
                Ok(None) => {}
                Err(e) => break Some(e),
            }
        }
        let state = client.state();
        if state != was && state == ConnState::Reconnecting {
            match outcome.first_screen {
                Some(_) => outcome.drops += 1,
                None => outcome.retries += 1,
            }
        }
        was = state;
        let shown = if tree { &screen[..] } else { client.mirror().display() };
        if state == ConnState::Online && texts(shown).iter().any(|text| *text == format!("Count {count}")) {
            outcome.first_screen.get_or_insert_with(|| began.elapsed());
            if count == CLICKS {
                break None;
            }
            let (x, y) = text_centre(shown, "Click").expect("the button is drawn");
            count += 1;
            for event in [Event::PointerDown { button: Button::Left, x, y }, Event::PointerUp { button: Button::Left, x, y }] {
                if let Err(e) = client.send(event) {
                    panic!("an event: {e}");
                }
            }
        }
        if began.elapsed() > PATIENCE {
            break Some(format!("still {state:?} at count {count}"));
        }
        thread::sleep(Duration::from_millis(5));
    };
    outcome.failure = failure;
    outcome.whole = began.elapsed();
    outcome
}

fn percentile(sorted: &[Duration], percent: usize) -> f64 {
    sorted.get((sorted.len() * percent).div_ceil(100).saturating_sub(1)).map_or(f64::NAN, |d| d.as_secs_f64() * 1000.0)
}

/// `clients` at once, half on a server of each mode. Returns how many were not served.
fn load(name: &str, clients: usize, isolation: Isolation, limits: Limits) -> usize {
    let setup = setup(name);
    let servers = [PointerMode::Events, PointerMode::Tree].map(|mode| Server::start(&setup.folder, mode, isolation, limits));
    let sampler = Sampler::start(servers.iter().map(|server| server.process.id()).collect());
    let barrier = Arc::new(Barrier::new(clients));
    let threads: Vec<_> = (0..clients)
        .map(|n| {
            let tree = n % 2 == 1;
            let endpoint: Endpoint = format!("wss://{}", servers[n % 2].addr).parse().unwrap();
            let target = Target::new(endpoint, Some(setup.pin.clone())).unwrap();
            let target = target.with_credential(Credential::new(SECRET).unwrap(), false).unwrap();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || (tree, visit(target, tree, &barrier)))
        })
        .collect();
    let outcomes: Vec<(bool, Outcome)> = threads.into_iter().map(|thread| thread.join().expect("a client")).collect();
    let (own, all, processes) = sampler.finish();

    let mut not_served = 0;
    for (tree, mode) in [(false, "events"), (true, "tree")] {
        let of: Vec<&Outcome> = outcomes.iter().filter(|(t, _)| *t == tree).map(|(_, outcome)| outcome).collect();
        let mut first: Vec<Duration> = of.iter().filter_map(|outcome| outcome.first_screen).collect();
        first.sort();
        let failures: Vec<&String> = of.iter().filter_map(|outcome| outcome.failure.as_ref()).collect();
        not_served += failures.len();
        println!(
            "LOAD {name} {mode}: {} clients, first screen median {:.0} ms p95 {:.0} ms max {:.0} ms, all done in {:.1} s, {} \
             failures, {} drops after the first screen, {} tries again before it",
            of.len(),
            percentile(&first, 50),
            percentile(&first, 95),
            percentile(&first, 100),
            of.iter().map(|outcome| outcome.whole).max().unwrap().as_secs_f64(),
            failures.len(),
            of.iter().map(|outcome| outcome.drops).sum::<usize>(),
            of.iter().map(|outcome| outcome.retries).sum::<usize>(),
        );
        if let Some(failure) = failures.first() {
            println!("LOAD {name} {mode}: first failure: {failure}");
        }
    }
    let count = |part| servers.iter().map(|server| server.lines_with(part)).sum::<usize>();
    println!(
        "LOAD {name} server: peak commit of the 2 servers {} MiB, with their sessions' processes {} MiB ({processes} \
         processes); log lines: {} over the connection limit, {} over the pending limit",
        own >> 20,
        all >> 20,
        count("connections are open"),
        count("have not said hello yet"),
    );
    // What the servers said, with the numbers out so that lines alike are counted together.
    let mut said = std::collections::BTreeMap::<String, usize>::new();
    for server in &servers {
        for line in server.log.lock().unwrap().iter() {
            let like: String = line.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
            *said.entry(like).or_default() += 1;
        }
    }
    for (line, times) in said {
        println!("LOAD {name} log: {times} x {line}");
    }
    not_served
}

/// As an operator sets a server for clients that share an address: room for all, and no limit of those not yet in.
fn roomy(clients: usize) -> Limits {
    Limits { connections: Some(clients), pending: Some(0) }
}

#[test]
#[ignore = "a load measurement: run it in a release build"]
fn fifty_clients_on_threads() {
    assert_eq!(load("threads-50", 50, Isolation::Thread, roomy(50)), 0);
}

#[test]
#[ignore = "a load measurement: run it in a release build"]
fn two_hundred_clients_on_threads() {
    assert_eq!(load("threads-200", 200, Isolation::Thread, roomy(200)), 0);
}

#[test]
#[ignore = "a load measurement: run it in a release build"]
fn thirty_clients_in_processes() {
    assert_eq!(load("processes-30", 30, Isolation::Process, roomy(30)), 0);
}

/// Only the connection limit raised: those over the 2 connections an address may have not yet in are closed, and come
/// back after their backoff until all are served.
#[test]
#[ignore = "a load measurement: run it in a release build"]
fn fifty_clients_with_the_default_limit_of_pending_connections() {
    let limits = Limits { connections: Some(50), pending: None };
    assert_eq!(load("default-pending-50", 50, Isolation::Thread, limits), 0);
}

/// The server as it comes: 4 sessions of each server, and clients that leave make room for those that keep trying.
#[test]
#[ignore = "a load measurement: run it in a release build"]
fn fifty_clients_on_a_server_as_it_comes() {
    let limits = Limits { connections: None, pending: None };
    assert_eq!(load("defaults-50", 50, Isolation::Process, limits), 0);
}

/// The server as it comes, and clients that do not leave nor try again: each is answered, with a session or with its
/// connection closed, and none is left waiting.
#[test]
#[ignore = "a load measurement: run it in a release build"]
fn a_server_as_it_comes_turns_away_at_once_those_over_its_limits() {
    for isolation in [Isolation::Thread, Isolation::Process] {
        let setup = setup("turned-away");
        let limits = Limits { connections: None, pending: None };
        let server = Server::start(&setup.folder, PointerMode::Events, isolation, limits);
        let barrier = Arc::new(Barrier::new(50));
        let held = Arc::new(Mutex::new(Vec::new()));
        let threads: Vec<_> = (0..50)
            .map(|_| {
                let endpoint: Endpoint = format!("wss://{}", server.addr).parse().unwrap();
                let (pin, barrier, held) = (setup.pin.clone(), Arc::clone(&barrier), Arc::clone(&held));
                thread::spawn(move || {
                    barrier.wait();
                    let began = Instant::now();
                    let bearer = format!("Bearer {SECRET}");
                    let answer = Link::connect_with(&endpoint, Some(&pin), &[("Authorization", &bearer)])
                        .map_err(|e| e.to_string())
                        .and_then(|link| Peer::over(link, None).map(|(peer, _)| peer));
                    let took = began.elapsed();
                    match answer {
                        Ok(peer) => {
                            held.lock().unwrap().push(peer);
                            (None, took)
                        }
                        Err(e) => (Some(e), took),
                    }
                })
            })
            .collect();
        let answers: Vec<(Option<String>, Duration)> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
        let sessions = held.lock().unwrap().len();
        let refused: Vec<&(Option<String>, Duration)> = answers.iter().filter(|(e, _)| e.is_some()).collect();
        let slowest = refused.iter().map(|(_, took)| *took).max().unwrap();
        println!(
            "LOAD defaults {isolation:?}: {sessions} of 50 got a session, {} turned away, the slowest of those after {slowest:?}; \
             first: {}",
            refused.len(),
            refused[0].0.as_ref().unwrap()
        );
        assert!((1..=4).contains(&sessions), "{sessions}");
        assert_eq!(sessions + refused.len(), 50);
        assert!(slowest < Duration::from_secs(30), "one waited for {slowest:?}");
    }
}
