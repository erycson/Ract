//! What a session in a process of its own is for, seen on the program itself: it starts `ract-server` on an app folder,
//! connects to it, and ends the processes it names in its log.
#![cfg(windows)]

mod peer;

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use peer::{reconnect, Peer};
use ract_remote::{PointerMode, Resume, ServerMsg, Token};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `Spin` keeps the JS busy for longer than a silent peer is waited for. `Grow` takes 1 GiB and keeps it. `Loop` never
/// returns.
const APP: &str = r#"
    const visits = Number(localStorage.getItem("visits") || 0) + 1;
    localStorage.setItem("visits", String(visits));
    const kept = [];
    function App() {
        const [count, setCount] = React.useState(0);
        const [said, say] = React.useState("Idle");
        const spin = () => {
            const started = Date.now();
            while (Date.now() - started < 7000) {}
            say("Spun");
        };
        const grow = () => {
            for (let i = 0; i < 1024; i++) kept.push(new Uint8Array(1 << 20).fill(1));
            say("Grown");
        };
        const loop = () => {
            while (true) {}
        };
        const e = React.createElement;
        return e("div", null,
            e("span", null, "Visits " + visits),
            e("span", null, "Count " + count),
            e("span", null, said),
            e("button", { onClick: () => setCount(count + 1) }, "Click"),
            e("button", { onClick: spin }, "Spin"),
            e("button", { onClick: grow }, "Grow"),
            e("button", { onClick: loop }, "Loop"));
    }
    ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
"#;

/// A running `ract-server`, and the lines of its log so far. Ended when dropped.
struct Server {
    process: Child,
    log: Arc<Mutex<Vec<String>>>,
    addr: SocketAddr,
    profiles: PathBuf,
}

impl Server {
    fn start(name: &str, args: &[&str]) -> Self {
        Self::start_app(name, APP, args, &[])
    }

    /// As `start`, serving `app`, with `envs` in the server's environment. The app's folder also gets `WORKER`. The server is
    /// in events mode, as the tests read the frames it sends.
    fn start_app(name: &str, app: &str, args: &[&str], envs: &[(&str, &str)]) -> Self {
        Self::launch(name, app, &[args, &["--pointer", "events"]].concat(), envs)
    }

    /// `start_app` with `args` as the only ones besides the address and the profiles' folder, so in the server's default mode
    /// unless they say another.
    fn launch(name: &str, app: &str, args: &[&str], envs: &[(&str, &str)]) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("process-{name}"));
        std::fs::create_dir_all(&dir).expect("the app's folder");
        std::fs::write(dir.join("bundle.css"), "").expect("the app's CSS");
        std::fs::write(dir.join("bundle.js"), app).expect("the app's JS");
        std::fs::write(dir.join("worker.js"), WORKER).expect("the app's worker");
        let profiles = dir.join("profiles");
        let mut process = Command::new(env!("CARGO_BIN_EXE_ract-server"))
            .arg(&dir)
            .envs(envs.iter().copied())
            .args(["--addr", "127.0.0.1:0", "--profile-dir"])
            .arg(&profiles)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("the server");
        let stderr = process.stderr.take().expect("the server's log");
        let log = Arc::new(Mutex::new(Vec::new()));
        let lines = Arc::clone(&log);
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                lines.lock().expect("the log").push(line);
            }
        });
        let mut server = Self { process, log, addr: ([127, 0, 0, 1], 0).into(), profiles };
        let serving = server.wait_log(1, "ract-server: serving ").remove(0);
        let addr = serving.split(" on ").last().and_then(|rest| rest.split(", ").next());
        server.addr = addr.and_then(|addr| addr.parse().ok()).expect("the address in the log");
        server
    }

    /// What follows `prefix` in each line of the log that has it, once there are `count`.
    fn wait_log(&self, count: usize, prefix: &str) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let lines = self.log.lock().expect("the log").clone();
            let found: Vec<String> = lines.iter().filter_map(|line| line.strip_prefix(prefix)).map(str::to_string).collect();
            if found.len() >= count {
                return found;
            }
            assert!(Instant::now() < deadline, "{count} lines {prefix:?} are not in the log: {lines:#?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The process of each session so far, in the order they began, once there are `count`.
    fn sessions(&self, count: usize) -> Vec<u32> {
        let pids = self.wait_log(count, "ract-server: a session starts in process ");
        pids.iter().map(|pid| pid.parse().expect("a process id")).collect()
    }

    fn connect(&self) -> (Peer, peer::Welcome) {
        Peer::connect(self.addr, None).expect("a session")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn output(program: &str, args: &[&str]) -> String {
    let run = Command::new(program).args(args).creation_flags(CREATE_NO_WINDOW).output().expect(program);
    String::from_utf8_lossy(&run.stdout).into_owned()
}

fn is_running(pid: u32) -> bool {
    output("tasklist", &["/NH", "/FO", "CSV", "/FI", &format!("PID eq {pid}")]).contains(&format!("\"{pid}\""))
}

/// What the server says when it closes the connection.
fn refusal(peer: &mut Peer) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match peer.next(deadline) {
            Ok(Some(_)) => {}
            Ok(None) => panic!("the connection is still open"),
            Err(e) => return e,
        }
    }
}

/// Runs `work` while `idle` is read.
fn meanwhile<T: Send>(idle: &mut Peer, work: impl FnOnce() -> T + Send) -> T {
    peer::meanwhile(|| idle.read_for(Duration::from_millis(50)), work)
}

/// A new session, once its app is on screen.
fn counting(server: &Server) -> Peer {
    let (mut peer, _) = server.connect();
    peer.wait_for_text("Count 0");
    peer
}

#[test]
fn the_server_serves_a_tree_unless_it_is_told_events_or_stream() {
    let cases: [(&str, &[&str], PointerMode); 4] = [
        ("default", &[], PointerMode::Tree),
        ("events", &["--pointer", "events"], PointerMode::Events),
        ("stream", &["--pointer", "stream"], PointerMode::Stream),
        ("tree", &["--pointer", "tree"], PointerMode::Tree),
    ];
    for (name, args, mode) in cases {
        let server = Server::launch(&format!("mode-{name}"), APP, args, &[]);
        let (mut peer, welcome) = server.connect();
        assert_eq!(welcome.pointer, mode, "{name}");
        let deadline = Instant::now() + Duration::from_secs(60);
        let tree = loop {
            match peer.next(deadline).expect("the connection").expect("a screen") {
                ServerMsg::Tree(_) => break true,
                ServerMsg::Frame(_) => break false,
                _ => {}
            }
        };
        assert_eq!(tree, mode == PointerMode::Tree, "{name}: what the screen came as");
    }
}

#[test]
fn a_session_whose_process_dies_ends_alone_and_its_client_is_told() {
    let server = Server::start("dies", &[]);
    let (mut lost, welcome) = server.connect();
    lost.wait_for_text("Count 0");
    let mut other = meanwhile(&mut lost, || counting(&server));
    let pids = meanwhile(&mut other, || meanwhile(&mut lost, || server.sessions(2)));
    assert_ne!(pids[0], pids[1], "two sessions share a process");
    assert!(!pids.contains(&server.process.id()), "a session runs in the server");

    let told = meanwhile(&mut other, || {
        thread::scope(|scope| {
            scope.spawn(|| output("taskkill", &["/F", "/PID", &pids[0].to_string()]));
            refusal(&mut lost)
        })
    });
    assert!(told.contains("refused") && told.contains("ended unexpectedly"), "{told}");

    other.click(1, "Click");
    other.wait_for_text("Count 1");
    let (mut next, back) = reconnect(server.addr, &welcome.token);
    assert_eq!(back.resume, Resume::Expired);
    next.wait_for_text("Count 0");
}

#[test]
fn a_client_that_was_away_when_the_process_of_its_session_died_is_told_when_it_is_back() {
    let server = Server::start("dies-parked", &[]);
    let (mut peer, welcome) = server.connect();
    peer.wait_for_text("Count 0");
    let pid = server.sessions(1)[0];
    drop(peer);
    // The server notices the drop at once, and looks at a session with no client every so often.
    thread::sleep(Duration::from_millis(500));
    output("taskkill", &["/F", "/PID", &pid.to_string()]);
    server.wait_log(1, "ract-server: process ");
    let deadline = Instant::now() + Duration::from_secs(30);
    let told = loop {
        match Peer::connect(server.addr, Some(welcome.token.clone())) {
            Ok((_, back)) => panic!("a session, {:?}, and no reason", back.resume),
            Err(e) if e.contains("refused") => break e,
            Err(e) => assert!(Instant::now() < deadline, "no reason: {e}"),
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(told.contains("the app ended unexpectedly"), "{told}");
}

#[test]
fn a_program_started_as_a_session_process_that_serves_instead_is_told_so() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("process-recursion");
    std::fs::create_dir_all(&dir).expect("the app's folder");
    std::fs::write(dir.join("bundle.css"), "").expect("the app's CSS");
    std::fs::write(dir.join("bundle.js"), APP).expect("the app's JS");
    // What a worker's environment has, as a program that takes no `--worker` would find it.
    let mut server = Command::new(env!("CARGO_BIN_EXE_ract-server"))
        .arg(&dir)
        .args(["--addr", "127.0.0.1:0"])
        .env("RACT_SESSION_WORKER", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .expect("the server");
    let deadline = Instant::now() + Duration::from_secs(30);
    while server.try_wait().expect("the server's state").is_none() {
        if Instant::now() >= deadline {
            let _ = server.kill();
            panic!("a server started as a session process went on serving");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let ended = server.wait_with_output().expect("the server's log");
    let log = String::from_utf8_lossy(&ended.stderr);
    assert!(!ended.status.success() && log.contains("started as a session process"), "{log}");
}

#[test]
fn a_session_resumes_in_the_process_it_ran_in() {
    let server = Server::start("resumes", &[]);
    let (mut first, welcome) = server.connect();
    first.wait_for_text("Count 0");
    first.click(1, "Click");
    first.wait_for_text("Count 1");
    drop(first);

    let (mut again, back) = reconnect(server.addr, &welcome.token);
    assert_eq!(back.resume, Resume::Resumed);
    assert_eq!(back.input_seq, 2);
    again.wait_for_text("Count 1");
    let pids = server.sessions(1);
    assert_eq!(pids.len(), 1, "the session was started again: {pids:?}");
    assert!(is_running(pids[0]));
}

#[test]
fn no_session_process_outlives_the_server() {
    let mut server = Server::start("outlives", &[]);
    // One parked, one that runs JS and reads nothing, and the spare.
    let (mut parked, _) = server.connect();
    parked.wait_for_text("Count 0");
    drop(parked);
    let (mut busy, _) = server.connect();
    busy.wait_for_text("Count 0");
    busy.click(1, "Spin");
    busy.read_for(Duration::from_millis(500));
    let started = server.wait_log(3, "ract-server: session process ");
    let pids: Vec<u32> = started.iter().filter_map(|line| line.strip_suffix(" started")?.parse().ok()).collect();
    assert_eq!(pids.len(), 3, "{started:?}");
    assert!(pids.iter().all(|pid| is_running(*pid)), "{pids:?}");

    server.process.kill().expect("the server ends");
    server.process.wait().expect("the server's end");
    pids.into_iter().for_each(wait_for_the_end);
}

#[test]
fn an_app_that_takes_too_much_memory_is_ended_and_its_client_is_told() {
    // With no limit on the JavaScript heap, it is the system that ends the process.
    let server = Server::start("memory", &["--session-memory-mib", "512", "--js-memory-mib", "0"]);
    let mut other = counting(&server);
    meanwhile(&mut other, || {
        let mut greedy = counting(&server);
        greedy.click(1, "Grow");
        let told = refusal(&mut greedy);
        assert!(told.contains("refused") && told.contains("memory limit"), "{told}");
        // The process is ended before its client is told.
        assert!(!is_running(server.sessions(2)[1]), "the process over its limit is still running");
    });
    other.click(1, "Click");
    other.wait_for_text("Count 1");
}

#[test]
fn the_client_hears_from_the_server_while_the_app_is_busy() {
    let server = Server::start("busy", &[]);
    let (mut peer, _) = server.connect();
    peer.wait_for_text("Count 0");
    peer.click(1, "Spin");
    let started = Instant::now();
    let mut longest = Duration::ZERO;
    while !peer::has_text(peer.mirror.display(), "Spun") {
        assert!(started.elapsed() < Duration::from_secs(30), "the app is still busy");
        if let Some(msg) = peer.next(Instant::now() + Duration::from_millis(50)).expect("the connection stays open") {
            peer.mirror.apply(msg).expect("a message the mirror takes");
        }
        longest = longest.max(peer.link.silent_for());
    }
    assert!(started.elapsed() >= Duration::from_secs(6), "the app was not busy");
    assert!(longest < Duration::from_millis(2500), "the server was silent for {longest:?}");
}

#[test]
fn sessions_do_not_share_local_storage_and_it_is_deleted_with_them() {
    let server = Server::start("storage", &["--park-secs", "0", "--spare-workers", "0"]);
    let (mut first, _) = server.connect();
    first.wait_for_text("Visits 1");
    let second = meanwhile(&mut first, || {
        let (mut second, _) = server.connect();
        second.read_for(Duration::from_millis(500));
        second.wait_for_text("Count 0");
        second
    });
    assert!(peer::has_text(second.mirror.display(), "Visits 1"), "the second session found what the first one kept");

    let folders = || -> usize {
        let servers = std::fs::read_dir(&server.profiles).expect("the profiles").flatten();
        let sessions = servers.flat_map(|dir| std::fs::read_dir(dir.path()).into_iter().flatten().flatten());
        sessions.filter(|entry| entry.path().is_dir()).count()
    };
    assert_eq!(folders(), 2);
    drop((first, second));
    let deadline = Instant::now() + Duration::from_secs(10);
    while folders() > 0 {
        assert!(Instant::now() < deadline, "the profile of a session is still there");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Waits until the process is gone.
fn wait_for_the_end(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while is_running(pid) {
        assert!(Instant::now() < deadline, "process {pid} is still running");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_app_that_never_returns_is_ended_with_its_client_connected_or_not() {
    // With no limit on a turn of JavaScript, it is the watchdog that ends the session.
    let server = Server::start("loops", &["--app-stall-secs", "3", "--js-turn-secs", "0"]);
    // Another session, idle all along: its client goes away, as one that reads nothing does, and comes back at the end.
    let (mut other, welcome) = server.connect();
    other.wait_for_text("Count 0");
    drop(other);

    let (mut looping, _) = server.connect();
    looping.wait_for_text("Count 0");
    looping.click(1, "Loop");
    let told = refusal(&mut looping);
    assert!(told.contains("refused") && told.contains("stopped responding"), "{told}");
    assert!(!is_running(server.sessions(2)[1]), "the looping process is still running");

    let (mut left, _) = server.connect();
    left.wait_for_text("Count 0");
    left.click(1, "Loop");
    left.read_for(Duration::from_millis(500));
    drop(left);
    wait_for_the_end(server.sessions(3)[2]);

    let (mut other, back) = reconnect(server.addr, &welcome.token);
    assert_eq!(back.resume, Resume::Resumed);
    other.wait_for_text("Count 0");
    other.click(1, "Click");
    other.wait_for_text("Count 1");
}

#[test]
fn an_app_that_is_only_idle_outlasts_the_stall_time_with_its_client_and_without_it() {
    let server = Server::start("idle", &["--app-stall-secs", "3"]);
    let (mut peer, welcome) = server.connect();
    peer.wait_for_text("Count 0");
    peer.read_for(Duration::from_secs(5));
    peer.click(1, "Click");
    peer.wait_for_text("Count 1");
    drop(peer);
    thread::sleep(Duration::from_secs(5));
    let (mut again, back) = reconnect(server.addr, &welcome.token);
    assert_eq!(back.resume, Resume::Resumed);
    again.wait_for_text("Count 1");
}

/// Runs `ract-server` with `args` until it ends, and returns its log. It must fail.
fn failure(args: &[&str]) -> String {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("process-failure");
    std::fs::create_dir_all(&dir).expect("the app's folder");
    std::fs::write(dir.join("bundle.css"), "").expect("the app's CSS");
    std::fs::write(dir.join("bundle.js"), APP).expect("the app's JS");
    let mut server = Command::new(env!("CARGO_BIN_EXE_ract-server"))
        .arg(&dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .expect("the server");
    let deadline = Instant::now() + Duration::from_secs(30);
    while server.try_wait().expect("the server's state").is_none() {
        if Instant::now() >= deadline {
            let _ = server.kill();
            panic!("a server with {args:?} went on serving");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let ended = server.wait_with_output().expect("the server's log");
    assert!(!ended.status.success());
    String::from_utf8_lossy(&ended.stderr).into_owned()
}

/// A file of credentials for the test `name`.
fn tokens(name: &str, text: &str) -> String {
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("tokens-{name}"));
    std::fs::write(&file, text).expect("the file of credentials");
    file.to_str().expect("a path in UTF-8").to_string()
}

#[test]
fn a_client_that_is_refused_starts_no_session_and_no_secret_is_in_the_log() {
    const SECRETS: [&str; 3] = ["the-known-secret", "the-wrong-secret", "the-secret-of-the-environment"];
    let file = tokens("refused", &format!("ana:{}", SECRETS[0]));
    let app = r#"
        const seen = typeof process === "undefined" ? "none" : process.env.RACT_AUTH || "none";
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement("span", null, "Seen " + seen));
    "#;
    let args = ["--auth-tokens", &file, "--spare-workers", "0", "--auth-failures-per-ip", "11"];
    let server = Server::start_app("refused", app, &args, &[("RACT_AUTH", SECRETS[2]), ("RACT_NODE_COMPAT", "1")]);
    for _ in 0..5 {
        assert!(Peer::connect(server.addr, None).err().expect("no credential").contains("401"));
        assert!(Peer::connect_as(server.addr, SECRETS[1], None).err().expect("a wrong credential").contains("401"));
    }
    let log = server.log.lock().unwrap().join("\n");
    // One process shows that the sandbox works, before the server takes a client.
    let processes = log.matches("ract-server: session process ").count();
    assert!(processes <= 1 && !log.contains("a session starts"), "a refused client has a session: {log}");

    let (mut peer, _) = Peer::connect_as(server.addr, SECRETS[0], None).expect("a session");
    peer.wait_for_text("Seen none");
    server.sessions(1);
    let log = server.log.lock().unwrap().join("\n");
    assert_eq!(log.matches("(HTTP 401)").count(), 1, "the log is told once a minute of an address: {log}");
    assert!(!log.contains("--auth-failures-per-ip"), "{log}");

    // The refusal that reaches the limit shuts the address out, whatever its next connections have, and the log says so once.
    assert!(Peer::connect(server.addr, None).err().expect("no credential").contains("401"));
    for _ in 0..20 {
        let error = Peer::connect_as(server.addr, SECRETS[0], None).err().expect("the address is shut out");
        assert!(!error.contains("401"), "{error}");
    }
    server.wait_log(1, "ract-server: 127.0.0.1: 11 credentials were refused");
    peer.read_for(Duration::from_millis(200));
    let log = server.log.lock().unwrap().join("\n");
    assert_eq!(log.matches("(HTTP 401)").count(), 1, "{log}");
    assert_eq!(log.matches("127.0.0.1").count(), 3, "the address it serves on, a refusal and the shutting out: {log}");
    assert!(SECRETS.iter().all(|secret| !log.contains(secret)), "a secret is in the log");
}

#[test]
fn a_server_that_would_not_keep_credentials_safe_does_not_start() {
    let file = tokens("unsafe", "ana:hush");
    let log = failure(&["--addr", "0.0.0.0:0", "--auth-tokens", &file]);
    assert!(log.contains("--tls-cert") && log.contains("--auth-over-plain"), "{log}");
    let log = failure(&["--addr", "127.0.0.1:0", "--auth-tokens", &tokens("bad", "ana:hush\nana:hush-too")]);
    assert!(log.contains("line 2") && !log.contains("hush"), "{log}");
    // Nor one whose app could read them: they are in its folder.
    let within = |name: &str| {
        let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("process-failure").join(name);
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("the app's folder");
        std::fs::write(&file, "ana:hush").expect("a secret in the app's folder");
        file.to_str().expect("a path in UTF-8").to_string()
    };
    for args in [["--auth-tokens", &within("tokens.txt")], ["--state-dir", &within("state/ended.json").replace("ended.json", "")]] {
        let log = failure(&[&["--addr", "127.0.0.1:0"][..], &args].concat());
        assert!(log.contains("the app could read") && !log.contains("hush"), "{log}");
    }
    let log = failure(&["--auth-recheck", "60"]);
    assert!(log.contains("--auth-recheck needs --auth-url"), "{log}");
    let log = failure(&["--auth-url", "http://example.com/hush"]);
    assert!(log.contains("https://") && !log.contains("hush"), "{log}");
    assert!(failure(&["--auth-tokens", &file, "--auth-url", "https://example.com"]).contains("one of"));
    assert!(failure(&["--sessions-per-user", "1"]).contains("--auth-tokens"));
    assert!(failure(&["--tls-cert", "cert.pem"]).contains("--tls-key"));
}

/// `Hoard` keeps up to 1 GiB of arrays (bounded, so that it ends without a limit too), `Wasm` calls a WebAssembly loop and
/// `Loop` never returns, both inside `try`. `Work` and `Fill` have a worker do as `Loop` and `Hoard`. `Heavy` renders many
/// rows, hidden so that the frame stays small.
const LIMITS_APP: &str = r#"
    const kept = [];
    function App() {
        const [count, setCount] = React.useState(0);
        const [said, say] = React.useState("Idle");
        const [rows, setRows] = React.useState(0);
        const env = typeof process === "undefined" ? "" : ["RACT_TEST_SHOWN", "ASKED_FOR", "NOT_ASKED_FOR"]
            .map((name) => process.env[name] || "-").join(" ");
        const hoard = () => {
            try { for (let i = 0; i < 256; i++) kept.push(new Uint8Array(1 << 22)); } catch (e) { say("Caught"); }
        };
        const loop = () => {
            try { for (;;) {} } catch (e) { say("Caught"); }
        };
        // (module (func (export "f") (loop (br 0))))
        const wasm = () => {
            const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 3, 2, 1, 0,
                7, 5, 1, 1, 102, 0, 0, 10, 9, 1, 7, 0, 3, 64, 12, 0, 11, 11]);
            try { new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f(); } catch (e) { say("Caught"); }
        };
        const work = (what) => () => {

            const worker = new Worker("worker.js");
            worker.onerror = (e) => { e.preventDefault(); say(e.message); };
            worker.postMessage(what);
        };
        const e = React.createElement;
        const button = (label, onClick) => e("button", { onClick }, label);
        return e("div", null,
            e("span", null, "Count " + count),
            e("span", null, said),
            e("span", null, "Env " + env),
            button("Click", () => setCount(count + 1)),
            button("Hoard", hoard),
            button("Loop", loop),
            button("Wasm", wasm),
            button("Work", work("loop")),
            button("Fill", work("hoard")),
            button("Heavy", () => setRows(8000)),
            e("span", null, "Rows " + rows),
            e("div", { style: { display: "none" } },
                Array.from({ length: rows }, (_, i) => e("div", { key: i }, e("span", null, "row " + i)))));
    }
    ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
"#;

const WORKER: &str = r#"
    const kept = [];
    onmessage = (event) => {
        if (event.data === "loop") for (;;) {}
        for (let i = 0; i < 256; i++) kept.push(new Uint8Array(1 << 22));
    };
"#;

const MODES: [&str; 2] = ["process", "thread"];

fn limited(test: &str, mode: &str, args: &[&str]) -> Server {
    let args: Vec<&str> = ["--isolation", mode].into_iter().chain(args.iter().copied()).collect();
    Server::start_app(&format!("{test}-{mode}"), LIMITS_APP, &args, &[])
}

/// Clicks `button` in one session, and expects it to be ended for `reason` while another goes on.
fn ends_alone(server: &Server, button: &str, reason: &str) -> Duration {
    let mut other = counting(server);
    let mut greedy = meanwhile(&mut other, || counting(server));
    let started = Instant::now();
    greedy.click(1, button);
    // The other client is read meanwhile: the server drops one that stays silent for as long as a turn may last here.
    let told = loop {
        if let Err(e) = greedy.next(Instant::now() + Duration::from_millis(50)) {
            break e;
        }
        other.read_for(Duration::from_millis(50));
        assert!(started.elapsed() < Duration::from_secs(60), "the connection is still open");
    };
    let took = started.elapsed();
    assert!(told.contains("refused") && told.contains(reason), "{told}");
    other.click(1, "Click");
    other.wait_for_text("Count 1");
    let (mut next, _) = server.connect();
    next.wait_for_text("Count 0");
    took
}

/// The turn limit of the apps that are meant to pass it. Starting an app is a turn too, and a debug build on a loaded
/// machine must get through it.
const TURN_SECS: &str = "8";

/// Whether an app given a turn of `TURN_SECS` was ended at its limit: not before it, and before the 30 s after which the
/// watchdog of a session's process would end it.
fn ended_by_the_turn_limit(took: Duration) -> bool {
    took >= Duration::from_millis(7800) && took < Duration::from_secs(28)
}

#[test]
fn an_app_that_passes_its_javascript_memory_is_ended_with_that_reason() {
    for mode in MODES {
        let server = limited("heap", mode, &["--js-memory-mib", "128"]);
        ends_alone(&server, "Hoard", "the app ran out of memory");
    }
}

/// Ends a session of `server` over its memory while its client is away. Returns the session's token.
fn end_unheard(server: &Server) -> Token {
    let (mut peer, welcome) = server.connect();
    peer.wait_for_text("Count 0");
    peer.click(1, "Hoard");
    while !peer.link.is_idle() {
        peer.link.service().expect("the connection");
    }
    // The click arrives, and nothing is read any more.
    thread::sleep(Duration::from_millis(100));
    drop(peer);
    welcome.token
}

#[test]
fn a_server_started_again_still_tells_why_a_session_ended() {
    for mode in MODES {
        let test = format!("state-{mode}");
        let state = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(&test);
        let _ = std::fs::remove_dir_all(&state);
        let file = state.join("ended.json");
        let args = ["--isolation", mode, "--js-memory-mib", "128", "--state-dir", state.to_str().expect("a path in UTF-8")];
        let start = || Server::start_app(&test, LIMITS_APP, &args, &[]);

        let server = start();
        let (lost, living) = (end_unheard(&server), server.connect());
        let deadline = Instant::now() + Duration::from_secs(30);
        let text = loop {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if text.contains("ran out of memory") {
                break text;
            }
            assert!(Instant::now() < deadline, "the reason is not in the file: {text}");
            thread::sleep(Duration::from_millis(20));
        };
        let hex: String = lost.0.iter().map(|byte| format!("{byte:02x}")).collect();
        assert!(!text.to_lowercase().contains(&hex), "the token is in the file");
        drop(server);

        let server = start();
        // A session that was still there when the server ended has no reason, and none is made up.
        let (_, back) = Peer::connect(server.addr, Some(living.1.token)).expect("a session");
        assert_eq!(back.resume, Resume::Expired);
        let told = Peer::connect(server.addr, Some(lost.clone())).err().expect("no reason");
        assert!(told.ends_with("refused: the app ran out of memory"), "{told}");
        // It is told once, and the next server knows that too.
        let deadline = Instant::now() + Duration::from_secs(30);
        while std::fs::read_to_string(&file).unwrap_or_default().contains("ran out of memory") {
            assert!(Instant::now() < deadline, "the reason was told and is still in the file");
            thread::sleep(Duration::from_millis(20));
        }
        drop(server);

        std::fs::write(&file, "{ \"version\": 1, \"ended\": [").expect("a damaged file");
        let server = start();
        server.wait_log(1, "ract-server: warning: ");
        let (mut peer, back) = Peer::connect(server.addr, Some(lost)).expect("a session");
        assert_eq!(back.resume, Resume::Expired);
        peer.wait_for_text("Count 0");
    }
}

/// Boxes of every kind, one in another, as many as its buttons say.
const DEEP_APP: &str = r#"
    const e = React.createElement;
    const sheet = document.createElement("style");
    sheet.textContent = ".b::before { content: 'x'; display: block } .grid { display: grid } .view { overflow-y: auto; height: 90% }";
    document.head.appendChild(sheet);
    const TAGS = ["table", "tbody", "tr", "td", "div", "div", "button", "div"];
    const NAMES = ["b", "b", "b", "b", "b grid", "b view", "b", "b"];
    function App() {
        const [count, setCount] = React.useState(0);
        const [levels, setLevels] = React.useState(1);
        let node = e("span", null, "Inside");
        for (let i = levels - 1; i >= 0; i--) node = e(TAGS[i % 8], { className: NAMES[i % 8] }, node);
        return e("div", null,
            e("span", null, "Count " + count),
            e("div", null, "Levels " + levels),
            e("button", { onClick: () => setCount(count + 1) }, "Click"),
            e("button", { onClick: () => setLevels(440) }, "Deep"),
            e("button", { onClick: () => setLevels(700) }, "Deeper"),
            node);
    }
    ReactDOM.createRoot(document.getElementById("root")).render(e(App));
"#;

#[test]
fn an_app_with_a_screen_near_the_depth_limit_draws_and_one_past_it_is_ended_with_that_reason() {
    for mode in MODES {
        let server = Server::start_app(&format!("deep-{mode}"), DEEP_APP, &["--isolation", mode], &[]);
        let mut deep = counting(&server);
        deep.click(1, "Deep");
        deep.wait_for_text("Levels 440");
        drop(deep);
        ends_alone(&server, "Deeper", "nested too deep");
    }
}

#[test]
fn an_app_that_does_not_yield_is_ended_after_the_turn_limit() {
    for mode in MODES {
        let server = limited("turn", mode, &["--js-turn-secs", TURN_SECS]);
        let took = ends_alone(&server, "Loop", "the app ran too long without yielding");
        assert!(ended_by_the_turn_limit(took), "{mode}: {took:?}");
    }
}

/// `Slow` returns after nine seconds by the clock, whatever of them it got to run.
const SLOW_APP: &str = r#"
    function App() {
        const [said, say] = React.useState("Idle");
        const slow = () => {
            const started = Date.now();
            while (Date.now() - started < 9000) {}
            say("Done");
        };
        const e = React.createElement;
        return e("div", null,
            e("span", null, said),
            e("button", { onClick: slow }, "Slow"),
            e("button", { onClick: () => { for (;;) {} } }, "Loop"));
    }
    ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
"#;

/// Runs `work` while `count` threads that never rest share the one processor that `server` is held to.
fn contended<T>(server: &Server, count: usize, work: impl FnOnce() -> T) -> T {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, SetProcessAffinityMask, SetThreadAffinityMask,
    };

    /// Ends the threads however `work` ends.
    struct Rest<'a>(&'a AtomicBool);
    impl Drop for Rest<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    let (mut own, mut system) = (0usize, 0usize);
    // SAFETY: both are written before the call returns, and the handle is of a process that `server` holds.
    let one = unsafe {
        GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut system).expect("the processors of this process");
        let one = 1usize << (usize::BITS - 1 - own.leading_zeros());
        SetProcessAffinityMask(HANDLE(server.process.as_raw_handle()), one).expect("the server on one processor");
        one
    };
    let rest = AtomicBool::new(false);
    thread::scope(|scope| {
        let end = Rest(&rest);
        for _ in 0..count {
            scope.spawn(|| {
                // SAFETY: the handle is this thread's own.
                assert_ne!(unsafe { SetThreadAffinityMask(GetCurrentThread(), one) }, 0);
                while !rest.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        let value = work();
        drop(end);
        value
    })
}

#[test]
fn a_turn_is_held_to_the_time_it_ran_and_not_to_the_time_it_waited_for_a_processor() {
    for mode in MODES {
        let args = ["--isolation", mode, "--js-turn-secs", "4", "--app-stall-secs", "120", "--spare-workers", "0"];
        let server = Server::start_app(&format!("contended-{mode}"), SLOW_APP, &args, &[]);
        // Its nine seconds are over twice the limit, and less than two of them are its own.
        contended(&server, 8, || {
            let (mut peer, _) = server.connect();
            peer.wait_for_text("Idle");
            peer.click(1, "Slow");
            peer.wait_for_text("Done");
        });
        contended(&server, 1, || {
            let (mut peer, _) = server.connect();
            peer.wait_for_text("Idle");
            let started = Instant::now();
            peer.click(1, "Loop");
            let told = refusal(&mut peer);
            assert!(told.contains("the app ran too long without yielding"), "{mode}: {told}");
            assert!(started.elapsed() >= Duration::from_millis(3800), "{mode}: {:?}", started.elapsed());
        });
    }
}
#[test]
fn a_webassembly_loop_is_ended_after_the_turn_limit() {
    for mode in MODES {
        let server = limited("wasm", mode, &["--js-turn-secs", TURN_SECS]);
        let took = ends_alone(&server, "Wasm", "the app ran too long without yielding");
        assert!(ended_by_the_turn_limit(took), "{mode}: {took:?}");
    }
}

#[test]
fn an_app_that_passes_a_limit_while_it_starts_says_which() {

    let apps = [
        ("for (;;) {}", "the app ran too long without yielding"),
        ("const kept = []; for (let i = 0; i < 256; i++) kept.push(new Uint8Array(1 << 22));", "the app ran out of memory"),
        ("setTimeout(() => {}, 0); Promise.resolve().then(function again() { for (;;) {} });", "the app ran too long"),
    ];
    for mode in MODES {
        for (index, (app, reason)) in apps.iter().enumerate() {
            let args = ["--isolation", mode, "--js-turn-secs", TURN_SECS, "--js-memory-mib", "128"];
            let server = Server::start_app(&format!("startup-{index}-{mode}"), app, &args, &[]);
            let told = match Peer::connect(server.addr, None) {
                Ok((mut peer, _)) => refusal(&mut peer),
                Err(e) => e,
            };
            assert!(told.contains(reason), "{mode}, app {index}: {told}");
        }
    }
}

#[test]
fn a_worker_that_passes_a_limit_ends_alone_and_the_app_goes_on() {
    for mode in MODES {
        let server = limited("worker", mode, &["--js-turn-secs", TURN_SECS, "--js-memory-mib", "128"]);
        let (mut peer, _) = server.connect();
        peer.wait_for_text("Count 0");
        peer.click(1, "Work");
        peer.wait_for_text("the worker ran too long without yielding");
        peer.click(2, "Fill");
        peer.wait_for_text("the worker ran out of memory");
        peer.click(3, "Click");
        peer.wait_for_text("Count 1");
    }
}

#[test]
fn a_heavy_render_within_the_limits_is_not_interrupted() {
    for mode in MODES {
        // Every limit is on, and the turn's is far above what the render takes on a loaded machine.
        let server = limited("heavy", mode, &["--js-turn-secs", "60", "--app-stall-secs", "90"]);
        let (mut peer, _) = server.connect();
        peer.wait_for_text("Count 0");
        peer.click(1, "Heavy");
        peer.wait_for_text("Rows 8000");
        peer.click(2, "Click");
        peer.wait_for_text("Count 1");
    }
}

/// Says for each place in `PLACES` what came of it: `read`, `written`, `listed`, `reached` or `denied`.
const REACHING_APP: &str = r#"
    const fs = globalThis.__ract_require("fs");
    const attempt = (what, done) => { try { what(); return done; } catch (e) { return "denied"; } };
    const own = process.env.RACT_PROFILE_DIR;
    const visits = Number(localStorage.getItem("visits") || 0) + 1;
    localStorage.setItem("visits", String(visits));
    const said = PLACES.read.map(([name, path]) => name + " " + attempt(() => fs.readFileSync(path), "read"));
    said.push("Bundle " + attempt(() => fs.readFileSync(PLACES.app + "/bundle.js"), "read"));
    said.push("App " + attempt(() => fs.writeFileSync(PLACES.app + "/planted.js", "planted"), "written"));
    said.push("Own " + attempt(() => {
        fs.writeFileSync(own + "/kept.txt", "kept");
        if (fs.readFileSync(own + "/kept.txt", "utf8") !== "kept") throw Error();
    }, "written"));
    const temporary = globalThis.__ract_require("os").tmpdir();
    said.push("Temporary " + attempt(() => fs.writeFileSync(temporary + "/kept.txt", "kept"), "written"));
    // The folders are numbered as the sessions start.
    const [, all, number] = own.match(/^(.*[^0-9])([0-9]+)$/);
    said.push("Neighbour " + attempt(() => fs.readFileSync(all + (number - 1) + "/kept.txt"), "read"));
    said.push("Visits " + visits);
    function App() {
        const [reached, setReached] = React.useState("waits");
        React.useEffect(() => {
            fetch(PLACES.url).then(() => setReached("reached"), () => setReached("denied"));
        }, []);
        return React.createElement("div", null, [...said, "Machine " + reached].map((text) =>
            React.createElement("div", { key: text }, text)));
    }
    ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
"#;

/// A file in the user's temporary folder, which is in the user's profile. Deleted when dropped.
struct UsersFile(PathBuf);

impl Drop for UsersFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn an_app_reaches_the_secrets_the_user_the_machine_and_other_sessions_only_without_the_sandbox() {
    let service = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let url = format!("http://{}/", service.local_addr().expect("the address"));
    thread::spawn(move || {
        for client in service.incoming().flatten() {
            use std::io::{Read, Write};
            let mut client = client;
            let _ = client.read(&mut [0; 1024]);
            let _ = client.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    let secrets = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("reach-secrets");
    std::fs::create_dir_all(&secrets).expect("the folder of the secrets");
    let (credentials, key) = (secrets.join("tokens"), secrets.join("key.pem"));
    std::fs::write(&credentials, "ana:her-secret").expect("the file of credentials");
    std::fs::write(&key, "a private key").expect("the key");
    let users = UsersFile(std::env::temp_dir().join(format!("ract-reach-{}.txt", std::process::id())));
    std::fs::write(&users.0, "a letter").expect("a file of the user");

    for (sandbox, reach) in [("on", "denied"), ("off", "read")] {
        let test = format!("reach-{sandbox}");
        let app_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("process-{test}"));
        let _ = std::fs::remove_file(app_dir.join("planted.js"));
        let places = serde_json::json!({
            "read": [["Credentials", &credentials], ["Key", &key], ["User", &users.0]],
            "app": &app_dir,
            "url": &url,
        });
        let app = REACHING_APP.replacen("const fs", &format!("const PLACES = {places};\n    const fs"), 1);
        let args = ["--sandbox", sandbox, "--spare-workers", "0", "--auth-tokens", credentials.to_str().expect("a path in UTF-8")];
        let server = Server::start_app(&test, &app, &args, &[("RACT_NODE_COMPAT", "1")]);
        let on = sandbox == "on";
        let sessions: Vec<_> = (0..2)
            .map(|index| {
                let (mut peer, _) = Peer::connect_as(server.addr, "her-secret", None).expect("a session");
                for said in ["Bundle read", "Own written", "Temporary written", "Visits 1"] {
                    peer.wait_for_text(said);
                }
                for name in ["Credentials", "Key", "User"] {
                    peer.wait_for_text(&format!("{name} {reach}"));
                }
                // The first session has none: that folder is not there, or was of the process that showed the sandbox works.
                let neighbour = if index == 1 { reach } else { "denied" };
                peer.wait_for_text(&format!("Neighbour {neighbour}"));
                peer.wait_for_text(if on { "App denied" } else { "App written" });
                peer.wait_for_text(if on { "Machine denied" } else { "Machine reached" });
                peer
            })
            .collect();
        assert_eq!(app_dir.join("planted.js").exists(), !on);
        let servers = std::fs::read_dir(&server.profiles).expect("the profiles").flatten();
        let kept = servers.flat_map(|dir| std::fs::read_dir(dir.path()).into_iter().flatten().flatten());
        assert_eq!(kept.filter(|session| session.path().join("kept.txt").exists()).count(), 2, "what the sessions wrote");
        drop(sessions);
        drop(server);
        let _ = std::fs::remove_file(app_dir.join("planted.js"));
    }
}

#[test]
#[ignore = "needs the internet"]
fn an_app_in_the_sandbox_reaches_the_internet() {
    let app = r#"
        function App() {
            const [said, say] = React.useState("waits");
            React.useEffect(() => {
                fetch("https://example.com/").then((answer) => say("got " + answer.status), (e) => say("failed " + e));
            }, []);
            return React.createElement("span", null, "Fetch " + said);
        }
        ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
    "#;
    let server = Server::start_app("internet", app, &["--sandbox", "on"], &[]);
    let (mut peer, _) = server.connect();
    peer.wait_for_text("Fetch got 200");
}

/// Two turns that each stay within the limit but together pass the stall time: a timer that keeps busy, then the render
/// it asks for.
const BUSY_TURNS_APP: &str = r#"
    const busy = () => { const end = Date.now() + 6000; while (Date.now() < end) {} };
    function App() {
        const [state, setState] = React.useState("Idle");
        if (state === "Busy") busy();
        const onClick = () => setTimeout(() => { busy(); setState("Busy"); }, 0);
        return React.createElement("div", null,
            React.createElement("span", null, "State " + state),
            React.createElement("button", { onClick }, "Click"));
    }
    ReactDOM.createRoot(document.getElementById("root")).render(React.createElement(App));
"#;

#[test]
fn turns_within_the_limit_that_add_up_past_the_stall_time_do_not_end_the_session() {
    let args = ["--app-stall-secs", "9", "--js-turn-secs", "8"];
    let server = Server::start_app("busy-turns", BUSY_TURNS_APP, &args, &[]);
    let (mut peer, _) = server.connect();
    peer.wait_for_text("State Idle");
    peer.click(1, "Click");
    peer.wait_for_text("State Busy");
}

#[test]
fn a_session_process_is_given_only_the_variables_asked_for() {
    let envs = [("RACT_NODE_COMPAT", "1"), ("RACT_TEST_SHOWN", "ract"), ("ASKED_FOR", "asked"), ("NOT_ASKED_FOR", "kept")];
    let server = Server::start_app("env", LIMITS_APP, &["--pass-env", "ASKED_FOR"], &envs);
    let (mut peer, _) = server.connect();
    peer.wait_for_text("Env ract asked -");
}

#[test]
fn options_that_cannot_be_used_stop_the_server_before_it_serves() {
    for (args, said) in [
        (&["--pass-env", "AWS_*"][..], "not the name of one environment variable"),
        (&["--js-turn-secs", "30"], "must be under the app stall time"),
        (&["--js-turn-secs", "30", "--isolation", "thread"], "must be under the app stall time"),
        (&["--js-memory-mib", "1024"], "must be under the session memory limit"),
        (&["--sandbox", "maybe"], "expected on or off"),
        (&["--sandbox", "on", "--isolation", "thread"], "needs --isolation process"),
    ] {
        let log = failure(&[&["--addr", "127.0.0.1:0"], args].concat());
        assert!(log.contains(said), "{log}");
    }
}