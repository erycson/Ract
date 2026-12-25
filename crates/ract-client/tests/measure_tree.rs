//! What a screen that changes on a timer costs in events mode and in tree mode: CPU of the client and of the server, and
//! bytes and updates that arrive. The server runs in a process of its own (this same program), sessions on threads, so that
//! the cycles of each process are of one side. Neither side rasterizes: the client's cost is what it takes to have the
//! drawing commands, which in tree mode it lays out itself. Bytes are those of the messages, before any TLS. It measures
//! and asserts no more than that the screen changed.
//!
//! `RACT_MEASURE_ONLY` names one scenario, as "Notely 16 tree". The memory of the client is the most its process has
//! committed, so it is of one scenario only when that is the only one run.
//!
//! ```text
//! cargo test --release -p ract-client --test measure_tree -- --ignored --nocapture --test-threads=1
//! ```
#![cfg(windows)]

use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use aura_core::TextFonts;
use aura_render::DisplayCommand;
use ract_client::{texts, Client, ClientOptions, ConnState};
use ract_remote::PointerMode;
use ract_server::{serve, AppSpec, Isolation, Options};

/// About 2000 elements, and one text that a timer changes.
const APP: &str = r#"
    function Clock() {
        const [tick, setTick] = React.useState(0);
        React.useEffect(() => { const timer = setInterval(() => setTick((n) => n + 1), INTERVAL); return () => clearInterval(timer); }, []);
        return <div>{`tick ${tick}`}</div>;
    }
    const rows = Array.from({ length: 500 }, (_, i) => (
        <div key={i} style={{ display: "flex" }}><span>{`Row ${i}`}</span><span>name</span><span>{i * 7}</span></div>
    ));
    function App() {
        return <div><Clock />{rows}</div>;
    }
    ReactDOM.createRoot(document.getElementById("root")).render(<App />);
"#;

/// A counter put on top of a real app.
const ADDED: &str = r#"
;(() => {
    const clock = document.createElement("div");
    clock.style.cssText = "position:fixed;left:0;top:0;background-color:#ffffff;color:#000000;z-index:99999";
    clock.textContent = "tick 0";
    let tick = 0;
    setTimeout(() => {
        document.body.appendChild(clock);
        setInterval(() => { clock.textContent = "tick " + (++tick); }, INTERVAL);
    }, 1000);
})();
"#;

const WARM_UP: Duration = Duration::from_secs(5);
const MEASURED: Duration = Duration::from_secs(10);

/// Not a test: the server of the measurement, in a process of its own. It ends when its input closes.
#[test]
#[ignore = "the server process of the measurement"]
fn server_process() {
    let Ok(interval) = std::env::var("RACT_MEASURE_INTERVAL") else { return };
    let app = match std::env::var_os("RACT_PUBLIC_DIR") {
        Some(dir) => {
            let mut app = ract_server::load_app(Path::new(&dir)).expect("a built app");
            app.source.push_str(&ADDED.replace("INTERVAL", &interval));
            app
        }
        None => {
            let source = APP.replace("INTERVAL", &interval);
            AppSpec { css: String::new(), source, filename: "App.tsx".to_string() }
        }
    };
    let options = Options {
        isolation: Isolation::Thread,
        pointer: if std::env::var_os("RACT_MEASURE_TREE").is_some() { PointerMode::Tree } else { PointerMode::Events },
        profile_root: PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("measure-profiles"),
        ..Options::default()
    };
    thread::spawn(|| {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        std::process::exit(0);
    });
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    println!("ADDR {}", listener.local_addr().unwrap());
    serve(listener, app, options).expect("the server starts");
}

struct Server {
    process: Child,
    addr: SocketAddr,
}

impl Server {
    fn start(mode: PointerMode, interval: u32, app: Option<&Path>) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["server_process", "--exact", "--ignored", "--nocapture"])
            .env("RACT_MEASURE_INTERVAL", interval.to_string())
            .env_remove("RACT_PUBLIC_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000);
        if mode == PointerMode::Tree {
            command.env("RACT_MEASURE_TREE", "1");
        }
        if let Some(app) = app {
            command.env("RACT_PUBLIC_DIR", app);
        }
        let mut process = command.spawn().expect("the server");
        let mut out = BufReader::new(process.stdout.take().unwrap()).lines().map_while(Result::ok);
        let addr = out.find_map(|line| line.split_once("ADDR ").and_then(|(_, addr)| addr.parse().ok()));
        let addr = addr.expect("the server's address");
        thread::spawn(move || out.for_each(drop));
        Self { process, addr }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetCurrentThread() -> isize;
    fn QueryProcessCycleTime(process: isize, cycles: *mut u64) -> i32;
    fn QueryThreadCycleTime(thread: isize, cycles: *mut u64) -> i32;
    fn K32GetProcessMemoryInfo(process: isize, counters: *mut MemoryCounters, size: u32) -> i32;
}

/// `PROCESS_MEMORY_COUNTERS` of Windows.
#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    size: u32,
    page_faults: u32,
    peak_working_set: usize,
    working_set: usize,
    pool: [usize; 4],
    commit: usize,
    peak_commit: usize,
}

fn memory(process: isize) -> MemoryCounters {
    let size = size_of::<MemoryCounters>() as u32;
    let mut counters = MemoryCounters { size, ..Default::default() };
    // SAFETY: the handle is of a process that is held, and the call writes one struct of the size given.
    assert_ne!(unsafe { K32GetProcessMemoryInfo(process, &mut counters, size) }, 0);
    counters
}

fn process_cycles(process: isize) -> u64 {
    let mut cycles = 0;
    // SAFETY: the handle is of a process that is held, and the call writes one number.
    assert_ne!(unsafe { QueryProcessCycleTime(process, &mut cycles) }, 0);
    cycles
}

fn thread_cycles() -> u64 {
    let mut cycles = 0;
    // SAFETY: the handle is the calling thread's own, and the call writes one number.
    assert_ne!(unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) }, 0);
    cycles
}

/// The cycles that a thread which never waits counts in a second: the most of several short spins, so that one that was
/// taken off the processor does not count.
fn cycles_per_second() -> f64 {
    (0..20)
        .map(|_| {
            let (from, started) = (thread_cycles(), Instant::now());
            while started.elapsed() < Duration::from_millis(20) {
                std::hint::black_box(0);
            }
            (thread_cycles() - from) as f64 / started.elapsed().as_secs_f64()
        })
        .fold(0.0, f64::max)
}

struct Window {
    client: Client,
    fonts: Option<TextFonts>,
    screen: Vec<DisplayCommand>,
    bytes: usize,
    frames: usize,
}

impl Window {
    fn step(&mut self) {
        let received = self.client.poll().expect("the connection");
        self.bytes += received.frame_bytes;
        self.frames += received.frames;
        // The window draws only what changed, too.
        if let Some(fonts) = self.fonts.as_mut().filter(|_| self.client.take_tree_changed()) {
            if let Some(commands) = self.client.draw_tree(fonts).expect("a tree the client can draw") {
                self.screen = commands;
            }
        }
        thread::sleep(Duration::from_millis(1));
    }

    fn tick(&self) -> Option<u64> {
        let shown = if self.fonts.is_some() { &self.screen[..] } else { self.client.mirror().display() };
        texts(shown).iter().find_map(|text| text.strip_prefix("tick ").and_then(|n| n.parse().ok()))
    }
}

fn mib(bytes: usize) -> f64 {
    bytes as f64 / 1_048_576.0
}

fn measure(name: &str, mode: PointerMode, interval: u32, app: Option<&Path>, hertz: f64) {
    let label = if mode == PointerMode::Tree { "tree" } else { "events" };
    if std::env::var("RACT_MEASURE_ONLY").is_ok_and(|only| only != format!("{name} {interval} {label}")) {
        return;
    }
    let server = Server::start(mode, interval, app);
    let handle = server.process.as_raw_handle() as isize;
    let mut window = Window {
        client: Client::start(server.addr, 1280, 800, 1.0, ClientOptions::default()),
        fonts: (mode == PointerMode::Tree).then(TextFonts::new),
        screen: Vec::new(),
        bytes: 0,
        frames: 0,
    };
    let started = Instant::now();
    while window.tick().is_none() {
        window.step();
        assert!(started.elapsed() < Duration::from_secs(120), "{name}: no counter, {:?}", window.client.state());
    }
    let warm = Instant::now();
    while warm.elapsed() < WARM_UP {
        window.step();
    }
    let first = window.tick().unwrap();
    (window.bytes, window.frames) = (0, 0);
    // SAFETY: the call returns a handle of the calling process itself, which needs no closing.
    let own = unsafe { GetCurrentProcess() };
    let (client_from, server_from) = (process_cycles(own), process_cycles(handle));
    let measured = Instant::now();
    while measured.elapsed() < MEASURED {
        window.step();
    }
    let seconds = measured.elapsed().as_secs_f64();
    let client = (process_cycles(own) - client_from) as f64 / hertz / seconds;
    let server_cpu = (process_cycles(handle) - server_from) as f64 / hertz / seconds;
    let changed = window.tick().unwrap() - first;
    assert_eq!(window.client.state(), ConnState::Online);
    assert!(changed > 0, "{name}: the screen did not change");
    println!(
        "MEASURE {name} | {interval} ms | {label} | client {:.1} ms/s | server {:.1} ms/s | {:.0} bytes/update | {:.1} KiB/s | \
         {:.1} updates/s | {:.1} ticks/s of the app | client {:.1} MiB committed, {:.1} at its peak, {:.1} in its peak \
         working set | server {:.1} MiB at its peak",
        client * 1000.0,
        server_cpu * 1000.0,
        window.bytes as f64 / window.frames.max(1) as f64,
        window.bytes as f64 / seconds / 1024.0,
        window.frames as f64 / seconds,
        changed as f64 / seconds,
        mib(memory(own).commit),
        mib(memory(own).peak_commit),
        mib(memory(own).peak_working_set),
        mib(memory(handle).peak_commit),
    );
}

#[test]
#[ignore = "a measurement of a minute and more: run it in a release build"]
fn a_screen_that_changes_on_a_timer_in_events_and_in_tree_mode() {
    let hertz = cycles_per_second();
    // As `tree_pixels` finds it: beside the repository.
    let notely = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join("../notely/dist-ract");
    let mut apps = vec![("2000 elements", None)];
    if notely.join("bundle.js").exists() {
        apps.push(("Notely", Some(notely.as_path())));
    } else {
        println!("MEASURE Notely: SKIPPED, {} is not there", notely.display());
    }
    for (name, app) in apps {
        for interval in [16, 100] {
            for mode in [PointerMode::Events, PointerMode::Tree] {
                measure(name, mode, interval, app, hertz);
            }
        }
    }
}
