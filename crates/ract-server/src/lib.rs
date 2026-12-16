//! Serves a Ract app to clients over WebSocket (step 3 of `core/docs/REMOTE.md`). The app runs with no window: each
//! connection gets its own `Session`, on its own thread, and the session's frames go to the client, whose input comes back.
//!
//! There is no authentication and no TLS yet. `serve` binds the listener it is given; the binary binds 127.0.0.1 unless
//! told otherwise.

use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ract_dom::session::Session;
use ract_net::Link;
use ract_remote::{check_resize, decode, encode, ClientMsg};

/// How often the app's timers and jobs are run, as the runner's window ticks.
const TICK: Duration = Duration::from_millis(16);
/// How long a client has to send its `Hello` after it connects.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the loop sleeps when there was nothing to read, run or send.
const IDLE: Duration = Duration::from_millis(1);

/// The clients served at once when no limit is given.
pub const DEFAULT_MAX_CONNECTIONS: usize = 4;

/// An app as the runner loads it: its CSS, its JS, and the file name it is compiled under.
#[derive(Debug, Clone)]
pub struct AppSpec {
    pub css: String,
    pub source: String,
    pub filename: String,
}

/// Reads an app folder as the runner reads its inputs: `bundle.css` and `bundle.js`, with the styles of the page's
/// `index.html` first, and the file named by `RACT_PRELOAD` in front of the JS. A file that is named but unreadable is an
/// error, where the runner would carry on without it.
pub fn load_app(dir: &Path) -> Result<AppSpec, String> {
    let css_path = dir.join("bundle.css");
    let js_path = dir.join("bundle.js");
    let mut css = read(&css_path)?;
    if let Ok(html) = std::fs::read_to_string(dir.join("index.html")) {
        css.insert_str(0, &ract_dom::inline_styles(&html));
    }
    let js = read(&js_path)?;
    let source = match std::env::var_os("RACT_PRELOAD") {
        Some(path) => format!("{}\n{js}", read(Path::new(&path))?),
        None => js,
    };
    Ok(AppSpec { css, source, filename: "app.js".to_string() })
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Accepts connections until the listener fails. Each runs on its own thread. A connection beyond `max_connections` is
/// closed at once, before its handshake.
pub fn serve(listener: TcpListener, app: AppSpec, max_connections: usize) -> std::io::Result<()> {
    let app = Arc::new(app);
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        let (stream, peer) = listener.accept()?;
        if active.load(Ordering::SeqCst) >= max_connections {
            eprintln!("ract-server: {peer} refused, {max_connections} connections are open");
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let slot = Slot(Arc::clone(&active));
        let app = Arc::clone(&app);
        let spawned = thread::Builder::new().stack_size(CONNECTION_STACK).spawn(move || {
            let _slot = slot;
            if let Err(e) = run_connection(stream, &app) {
                eprintln!("ract-server: {peer}: {e}");
            }
        });
        if let Err(e) = spawned {
            eprintln!("ract-server: {peer}: no thread for the connection: {e}");
        }
    }
}

/// The stack of a connection's thread, as large as the runner's main thread (its `build.rs` links 16 MiB): the JS engine
/// recurses deeply when it runs a real app.
const CONNECTION_STACK: usize = 16 << 20;

/// Holds one of the connection slots, given back when the connection ends.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs one connection: the handshake, the client's `Hello`, then frames out and input in until either side stops.
pub fn run_connection(stream: TcpStream, app: &AppSpec) -> Result<(), String> {
    let mut link = Link::accept(stream).map_err(|e| e.to_string())?;
    let (width, height, scale) = match first_message(&mut link)? {
        ClientMsg::Hello { width, height, scale } => (width, height, scale),
        ClientMsg::Input(_) => return Err("input before the Hello".to_string()),
    };
    check_resize(width, height, scale).map_err(|e| e.to_string())?;
    let mut session = Session::new(&app.css, &app.source, &app.filename, width, height, scale)?;
    serve_session(&mut link, &mut session)
}

fn first_message(link: &mut Link) -> Result<ClientMsg, String> {
    let deadline = Instant::now() + HELLO_TIMEOUT;
    loop {
        if let Some(bytes) = link.recv().map_err(|e| e.to_string())? {
            return decode(&bytes).map_err(|e| e.to_string());
        }
        if Instant::now() >= deadline {
            return Err("no Hello within the timeout".to_string());
        }
        thread::sleep(IDLE);
    }
}

/// The session loop. Input is always read and run, whatever the client's backlog. Timers run every `TICK`. A frame is made
/// only when one is due and the last frame has gone out, so a client that lags receives the newest state and never a
/// queue of stale frames, and an idle app sends nothing.
fn serve_session(link: &mut Link, session: &mut Session) -> Result<(), String> {
    let mut due = true;
    let mut last_tick = Instant::now();
    loop {
        let mut busy = false;
        while let Some(bytes) = link.recv().map_err(|e| e.to_string())? {
            busy = true;
            match decode::<ClientMsg>(&bytes).map_err(|e| e.to_string())? {
                ClientMsg::Input(input) => {
                    if session.apply(&input).map_err(|e| e.to_string())? {
                        due = true;
                    }
                }
                ClientMsg::Hello { .. } => return Err("a second Hello".to_string()),
            }
        }
        if last_tick.elapsed() >= TICK {
            last_tick = Instant::now();
            if session.pump() {
                due = true;
            }
        }
        if due && link.is_idle() {
            for msg in session.next_frame() {
                link.queue(encode(&msg).map_err(|e| e.to_string())?);
            }
            due = false;
            busy = true;
        }
        link.service().map_err(|e| e.to_string())?;
        if !busy {
            thread::sleep(IDLE);
        }
    }
}
