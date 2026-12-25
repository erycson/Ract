//! What the server holds to when a session process is not to be trusted: each test runs a server whose workers misbehave (see
//! `examples/hostile-worker.rs`), as a client and the server's log see it.
#![cfg(windows)]

#[allow(dead_code)]
mod common;
mod peer;

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use peer::{reconnect, Peer};
use ract_remote::Resume;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A server with hostile workers, and the lines of its log so far. Ended when dropped.
struct Server {
    process: Child,
    log: Arc<Mutex<Vec<String>>>,
    addr: SocketAddr,
}

impl Server {
    fn start(mode: &str, settings: &[&str]) -> Self {
        Self::start_with(mode, settings, &[])
    }

    fn start_with(mode: &str, settings: &[&str], env: &[(&str, &str)]) -> Self {
        let mut process = Command::new(common::example("hostile-worker"))
            .args(["serve", mode])
            .args(settings)
            .env("RACT_PROFILE_DIR", std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("hostile-profiles"))
            .envs(env.iter().copied())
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
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                lines.lock().expect("the log").push(String::from_utf8_lossy(&line).into_owned());
            }
        });
        let mut server = Self { process, log, addr: ([127, 0, 0, 1], 0).into() };
        let listening = server.wait_log("hostile-worker: listening on ");
        server.addr = listening.parse().expect("the address in the log");
        server
    }

    fn lines(&self) -> Vec<String> {
        self.log.lock().expect("the log").clone()
    }

    /// What follows `part` in the first line of the log that has it, once there is one.
    fn wait_log(&self, part: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let lines = self.lines();
            if let Some(found) = lines.iter().find_map(|line| line.split_once(part)) {
                return found.1.to_string();
            }
            assert!(Instant::now() < deadline, "no line with {part:?} in the log: {lines:#?}");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// How the server closed the connection, which it must do before `within` has passed.
fn closed(peer: &mut Peer, within: Duration) -> String {
    let deadline = Instant::now() + within;
    loop {
        match peer.next(deadline) {
            Ok(Some(_)) => {}
            Ok(None) => panic!("the connection is still open"),
            Err(e) => return e,
        }
    }
}

#[test]
fn a_worker_that_says_it_is_attached_to_another_connection_ends_its_session() {
    let server = Server::start("wrong-attached", &[]);
    let (mut peer, welcome) = Peer::connect(server.addr, None).expect("a session");
    let told = closed(&mut peer, Duration::from_secs(10));
    assert!(told.contains("refused"), "{told}");
    // The token is forgotten with the session, so it is not taken for one that has a connection.
    drop(peer);
    // The session's end may still be on its way; a token that was kept would be refused for as long as this waits.
    let (_again, back) = reconnect(server.addr, &welcome.token);
    assert_eq!(back.resume, Resume::Expired);
}

#[test]
fn a_worker_that_sends_what_is_no_message_ends_its_session_and_no_more() {
    for mode in ["garbage", "endless-frame"] {
        let server = Server::start(mode, &[]);
        let (mut peer, _) = Peer::connect(server.addr, None).expect("a session");
        let told = closed(&mut peer, Duration::from_secs(10));
        assert!(told.contains("ended unexpectedly"), "{mode}: {told}");
        // The server goes on: the next client gets a session.
        let (mut next, welcome) = Peer::connect(server.addr, None).expect("the next session");
        assert_eq!(welcome.resume, Resume::New);
        closed(&mut next, Duration::from_secs(10));
    }
}

#[test]
fn a_worker_cannot_flood_the_log_or_the_close_of_its_client() {
    let server = Server::start("huge-end", &[]);
    let (mut peer, _) = Peer::connect(server.addr, None).expect("a session");
    let told = closed(&mut peer, Duration::from_secs(10));
    // A close frame holds 123 bytes of reason: 61 of these characters, and no half of one.
    assert_eq!(told, format!("refused: {}", "\u{e9}".repeat(61)));
    server.wait_log("the session of process ");
    let lines = server.lines();
    assert!(!lines.iter().any(|line| line.starts_with("ract-server: a line the worker forged")), "a forged line");
    let longest = lines.iter().map(String::len).max().unwrap_or(0);
    assert!(longest < 1024, "a line of {longest} bytes in the log");
}

#[test]
fn a_worker_that_prints_without_end_neither_forges_the_log_nor_floods_it() {
    // The spare worker prints as soon as it starts, and needs no client.
    let server = Server::start("chatter", &[]);
    server.wait_log("lines dropped");
    let lines = server.lines();
    let from_worker: Vec<&String> = lines.iter().filter(|line| line.contains("chatter") || line.contains("yyy") || line.contains("in process 1")).collect();
    assert!(from_worker.iter().all(|line| line.starts_with("ract-server: output of process ")), "a line of its own");
    assert!(from_worker.len() < 5_000, "{} lines of 100000 reached the log", from_worker.len());
    assert!(lines.iter().all(|line| line.len() < 1200), "a long line");
}

/// Asserts that the session is still served for a while: the connection stays open.
fn stays_open(peer: &mut Peer) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        peer.next(deadline).expect("the session ended");
    }
}

#[test]
fn what_an_app_starts_is_held_to_the_memory_of_the_session_and_does_not_end_it() {
    let server = Server::start("hoards", &["memory_mib=256"]);
    let (mut peer, _) = Peer::connect(server.addr, None).expect("a session");
    // Each may have 256 MiB, and the job 512: two of 200 MiB fit beside the worker.
    let said = server.wait_log("one of 600 MiB held: ");
    assert!(said == "false; of 200 MiB held: 2 of 4", "{said}");
    stays_open(&mut peer);
}

#[test]
fn an_app_starts_only_so_many_processes() {
    let server = Server::start("many-processes", &[]);
    let (mut peer, _) = Peer::connect(server.addr, None).expect("a session");
    let started: usize = server.wait_log("processes started: ").trim().parse().expect("a number");
    assert!((8..32).contains(&started), "{started} of 40 processes started");
    stays_open(&mut peer);
}

#[test]
fn a_session_process_gets_only_what_it_needs_of_the_servers_environment() {
    let secret = [("SECRET_OF_THE_SERVER", "hunter2"), ("RACT_DEBUG_OF_THE_TEST", "1")];
    // The spare worker tells what it has.
    let server = Server::start_with("environment", &[], &secret);
    server.wait_log("environment over");
    let names = server.lines().into_iter().filter(|line| line.contains("environment: ")).collect::<String>();
    assert!(!names.contains("SECRET_OF_THE_SERVER"), "{names}");
    for needed in ["|SYSTEMROOT|", "|PATH|", "|LOCALAPPDATA|", "|RACT_DEBUG_OF_THE_TEST|", "|RACT_PROFILE_DIR|"] {
        assert!(names.contains(needed), "no {needed} in {names}");
    }
}

#[test]
fn native_code_in_a_session_opens_neither_the_server_nor_its_files_in_the_sandbox() {
    let secret = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("hostile-secret.txt");
    std::fs::write(&secret, "hunter2").expect("a file");
    let paths = [("RACT_REACH_FILE", secret.to_str().expect("a path in UTF-8"))];
    for (sandbox, reached) in [("sandbox=1", false), ("sandbox=0", true)] {
        let server = Server::start_with("reaches", &[sandbox], &paths);
        server.wait_log("reaches over");
        let lines = server.lines();
        for what in ["RACT_REACH_FILE", "RACT_REACH_SERVER"] {
            assert!(lines.iter().any(|line| line.ends_with(&format!("reaches {what}: {reached}"))), "{sandbox}: {lines:#?}");
        }
    }
}

fn is_running(pid: u32) -> bool {
    let filter = format!("PID eq {pid}");
    let run = Command::new("tasklist").args(["/NH", "/FO", "CSV", "/FI", &filter]).creation_flags(CREATE_NO_WINDOW).output();
    String::from_utf8_lossy(&run.expect("tasklist").stdout).contains(&format!("\"{pid}\""))
}

#[test]
fn a_session_process_that_does_not_end_by_itself_ends_with_the_server_and_so_does_what_it_started() {
    let mut server = Server::start("deaf", &[]);
    let said = server.wait_log("deaf: ");
    let pids: Vec<u32> = said.split_whitespace().map(|pid| pid.parse().expect("a process id")).collect();
    assert!(pids.len() == 2 && pids.iter().all(|pid| is_running(*pid)), "{said}");
    server.process.kill().expect("the server ends");
    server.process.wait().expect("the server's end");
    let deadline = Instant::now() + Duration::from_secs(30);
    while pids.iter().any(|pid| is_running(*pid)) {
        assert!(Instant::now() < deadline, "still running: {pids:?}");
        thread::sleep(Duration::from_millis(50));
    }
}
