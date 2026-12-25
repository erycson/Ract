//! A session process that misbehaves, and a server that starts it, for `tests/hostile.rs`.
//!
//! `hostile-worker serve MODE [NAME=NUMBER]...` is a server whose session processes are `hostile-worker worker MODE`. The
//! worker speaks the protocol of `ract_server`'s `pipe` module, written out here again since the server does not export it.

use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use ract_remote::{decode_within, encode, encode_within, AssetPolicy, PointerMode, Resume, ServerMsg, Token};
use ract_server::{serve, AppSpec, Options, WorkerCommand};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[allow(dead_code)]
struct Init {
    css: String,
    source: String,
    filename: String,
    pointer: PointerMode,
    assets: AssetPolicy,
    js_memory_bytes: u64,
    js_turn: Duration,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Start {
    token: Vec<u8>,
    resume: Resume,
    width: u32,
    height: u32,
    scale: f32,
    user: String,
}

#[derive(Deserialize)]
#[allow(dead_code)]
enum ToWorker {
    Init(Init),
    Start { connection: u64, limit: u64, start: Start },
    Resume { connection: u64, limit: u64 },
    Client(Vec<u8>),
    Sent(u64),
    Detach,
}

#[derive(Serialize)]
#[allow(dead_code)]
enum FromWorker {
    Attached(u64),
    Message(Vec<u8>),
    End { reason: String, refusal: Option<String> },
    Alive,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["serve", mode, set @ ..] => server(mode, set),
        ["worker", mode] => worker(mode),
        ["hoard", mib] => hoard(mib.parse().expect("a number")),
        _ => panic!("hostile-worker serve MODE [NAME=NUMBER]... | worker MODE"),
    }
}

fn server(mode: &str, set: &[&str]) {
    let mut options = Options {
        // What the welcome of these workers says.
        pointer: PointerMode::Events,
        worker: WorkerCommand {
            program: std::env::current_exe().expect("the path of this program"),
            args: vec!["worker".into(), mode.into()],
        },
        ..Options::default()
    };
    for setting in set {
        let (name, number) = setting.split_once('=').expect("NAME=NUMBER");
        let number: u64 = number.parse().expect("a number");
        match name {
            "spare" => options.spare_workers = number as usize,
            "sandbox" => options.sandbox = number != 0,
            "park_ms" => options.park_for = Duration::from_millis(number),
            "connections" => options.max_connections = number as usize,
            "memory_mib" => options.session_memory_bytes = (number as usize) << 20,
            _ => panic!("unknown setting {name}"),
        }
    }
    if mode == "reaches" {
        std::env::set_var("RACT_REACH_SERVER", std::process::id().to_string());
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    eprintln!("hostile-worker: listening on {}", listener.local_addr().expect("the address"));
    let app = AppSpec { css: String::new(), source: String::new(), filename: "app.js".to_string() };
    if let Err(e) = serve(listener, app, options) {
        eprintln!("hostile-worker: {e}");
        std::process::exit(1);
    }
}

/// The next message of the server, or None once it is gone.
fn read(from: &mut impl Read) -> Option<ToWorker> {
    let mut len = [0; 4];
    from.read_exact(&mut len).ok()?;
    let mut body = vec![0; u32::from_le_bytes(len) as usize];
    from.read_exact(&mut body).ok()?;
    Some(decode_within(&body, u32::MAX as usize).expect("a message of the server"))
}

fn write(msg: &FromWorker) {
    let body = encode_within(msg, u32::MAX as usize).expect("a message that encodes");
    let mut out = io::stdout().lock();
    let written = out.write_all(&(body.len() as u32).to_le_bytes()).and_then(|()| out.write_all(&body));
    if written.and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

/// What a worker does first for a session: it says it is attached, and welcomes the client.
fn welcome(connection: u64, start: Start) {
    write(&FromWorker::Attached(connection));
    let welcome = ServerMsg::Welcome { token: Token(start.token), resume: start.resume, input_seq: 0, pointer: PointerMode::Events };
    write(&FromWorker::Message(encode(&welcome).expect("a welcome")));
}

/// Waits until the server is gone.
fn until_the_end(from: &mut impl Read) -> ! {
    while read(from).is_some() {}
    std::process::exit(0)
}

/// A process a worker starts: it takes `mib` MiB, says on stdout whether it got them, and keeps them.
fn hoard(mib: usize) {
    let mut held = Vec::<u8>::new();
    let got = held.try_reserve_exact(mib << 20).is_ok();
    println!("{}", if got { "held" } else { "refused" });
    thread::sleep(Duration::from_secs(60));
    drop(held);
}

/// Whether the process `id` can be opened to read its memory.
#[cfg(windows)]
fn opens_process(id: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_VM_READ};
    // SAFETY: the handle is closed once, right after it is opened.
    unsafe { OpenProcess(PROCESS_VM_READ, false, id).and_then(|process| CloseHandle(process)).is_ok() }
}

#[cfg(not(windows))]
fn opens_process(_id: u32) -> bool {
    false
}

/// Starts a `hoard` of `mib` MiB, and waits for it to say what it got. None when it did not start.
fn start_hoard(mib: usize) -> Option<(Child, bool)> {
    let mut child = Command::new(std::env::current_exe().expect("the path of this program"))
        .args(["hoard", &mib.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut said = [0];
    let held = child.stdout.as_mut().expect("its output").read_exact(&mut said).is_ok() && said == *b"h";
    Some((child, held))
}

fn worker(mode: &str) {
    let mut from = io::stdin().lock();
    let Some(ToWorker::Init(_)) = read(&mut from) else {
        return;
    };
    // Any worker says so when it has its app.
    write(&FromWorker::Alive);
    if mode == "chatter" {
        eprintln!("ract-server: a session starts in process 1");
        eprintln!("{}", "y".repeat(1 << 20));
        for line in 0..100_000 {
            eprintln!("chatter {line}");
        }
        eprintln!("chatter over");
        until_the_end(&mut from);
    }
    if mode == "environment" {
        let names: Vec<String> = std::env::vars_os().map(|(name, _)| name.to_string_lossy().to_uppercase()).collect();
        // A few to a line: the server cuts a long one.
        for some in names.chunks(8) {
            eprintln!("environment: |{}|", some.join("|"));
        }
        eprintln!("environment over");
        until_the_end(&mut from);
    }
    if mode == "reaches" {
        // As native code in the engine would: by the system's own calls.
        for (name, value) in std::env::vars_os() {
            let name = name.to_string_lossy().into_owned();
            let reached = if name.starts_with("RACT_REACH_FILE") {
                std::fs::File::open(&value).is_ok()
            } else if name == "RACT_REACH_SERVER" {
                opens_process(value.to_str().and_then(|pid| pid.parse().ok()).expect("a process id"))
            } else {
                continue;
            };
            eprintln!("reaches {name}: {reached}");
        }
        eprintln!("reaches over");
        until_the_end(&mut from);
    }
    if mode == "deaf" {
        // Neither it nor what it started notices that the server is gone, so only what holds them can end them.
        let child = start_hoard(0).expect("a process").0;
        eprintln!("deaf: {} {}", std::process::id(), child.id());
        thread::sleep(Duration::from_secs(120));
        return;
    }
    let Some(ToWorker::Start { connection, start, .. }) = read(&mut from) else {
        return;
    };
    match mode {
        "wrong-attached" => {
            welcome(connection, start);
            thread::sleep(Duration::from_millis(300));
            write(&FromWorker::Attached(connection + 98));
        }
        "huge-end" => {
            welcome(connection, start);
            thread::sleep(Duration::from_millis(300));
            let reason = format!("boom\nract-server: a line the worker forged\r\n{}", "x".repeat(1 << 20));
            write(&FromWorker::End { reason, refusal: Some("\u{e9}".repeat(1 << 16)) });
        }
        "garbage" | "endless-frame" => {
            welcome(connection, start);
            thread::sleep(Duration::from_millis(300));
            // Bytes that are no message, or the length of a message of 4 GiB.
            let bytes: &[u8] = if mode == "garbage" { &[4, 0, 0, 0, 0xff, 0xff, 0xff, 0xff] } else { &[0xff; 4] };
            let mut out = io::stdout().lock();
            out.write_all(bytes).and_then(|()| out.flush()).expect("the server's pipe");
        }
        "hoards" => {
            welcome(connection, start);
            let too_much = start_hoard(600).expect("a process");
            let hoards: Vec<_> = (0..4).map(|_| start_hoard(200).expect("a process")).collect();
            let held = hoards.iter().filter(|hoard| hoard.1).count();
            eprintln!("one of 600 MiB held: {}; of 200 MiB held: {held} of 4", too_much.1);
        }
        "many-processes" => {
            welcome(connection, start);
            // One that starts and is ended at once says nothing.
            let running: Vec<_> = (0..40).filter_map(|_| start_hoard(0)).filter(|hoard| hoard.1).collect();
            eprintln!("processes started: {}", running.len());
        }
        _ => panic!("unknown mode {mode}"),
    }
    until_the_end(&mut from)
}
