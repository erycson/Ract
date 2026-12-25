use std::ffi::OsString;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::time::Duration;

use ract_remote::{parse_rule, parse_source, AssetPolicy, PointerMode, Source};
use ract_server::{
    load_app, run_worker, serve, Auth, Isolation, Options, TlsFiles, DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_PARKED,
    DEFAULT_PARK_FOR, NO_SANDBOX,
};

/// The first argument of the process of a session, which this program starts itself. It is not in the help.
const WORKER: &str = "--worker";

const HELP: &str = "\
ract-server: serves a Ract app to ract-client over WebSocket, with no window.

Usage: ract-server <app-folder> [--addr ADDR] [--tls-cert PEM --tls-key PEM]
                   [--auth-tokens FILE | --auth-url URL [--auth-recheck S]] [--auth-over-plain] [--sessions-per-user N]
                   [--auth-failures-per-ip N] [--pending-per-ip N] [--max-connections N] [--starts-at-once N] [--park-secs S] [--max-parked N] [--pointer tree|events|stream]
                   [--assets SOURCE] [--asset PREFIX=SOURCE]... [--max-asset-mib N] [--max-message-rate N]
                   [--isolation process|thread] [--sandbox on|off] [--spare-workers N] [--session-memory-mib N] [--app-stall-secs S]
                   [--js-memory-mib N] [--js-turn-secs S] [--pass-env NAME]... [--profile-dir DIR] [--state-dir DIR]

The folder holds bundle.css and bundle.js, as ract-runner loads them. index.html styles and the file named by RACT_PRELOAD
are read as the runner reads them.

Options:
  --addr ADDR           address to listen on (default 127.0.0.1:7878). Any other address makes the app reachable from
                        the network.
  --tls-cert PEM        the server's certificate chain, and its private key. With them a client has to connect with wss://.
  --tls-key PEM         Both or neither. The files are read again when they change, with no restart: they are looked at when
                        a client connects, at most every 30 s. The log has the SHA-256 that ract-client --tls-pin takes.
  --auth-tokens FILE    who may connect: a line name:secret for each client. Empty lines and those that start with # are left
                        out. A client sends its secret (ract-client --auth-file), and one with none of them is refused
                        with HTTP 401. The file is read again when it changes, within 30 s while a session is open. The
                        sessions of a name that is gone from it, or that has another secret, end then, and their clients
                        are told that their access was withdrawn. A file that cannot be read, or has no credential in it, is
                        not taken, and the log says so: give the last name another secret to shut it out.
  --auth-url URL        ask a login service who may connect, instead of a file: https://, or http:// on this machine. For each
                        client it gets a POST with the header Authorization: Bearer <credential>, and has 5 s to answer 200
                        with {\"user\": \"name\"}. With status 401 or 403 the client is refused with HTTP 401. Any other answer, or
                        none, is a service that does not work: the client gets HTTP 503, and tries again after a while. A
                        credential that it took is not asked about again for 60 s when a client connects.
                        In both the app finds the user's name in ract.user, and only that user can resume the session.
  --auth-recheck S      seconds between two questions to the login service about the credential of a client that stays connected
                        (default 300). When it answers 401 or 403 the session ends, and the client is told that its access
                        was withdrawn. When it does not work the session goes on, and it is asked again after as long. 0 asks
                        only when a client connects. Needs --auth-url.
  --auth-over-plain     take credentials without TLS on an address other than loopback, for a server behind a proxy that
                        has the TLS. Without it such a server does not start.
  --sessions-per-user N the sessions of one user at once, with those kept for a dropped client (default 0, no limit). A new one
                        past it ends the user's dropped one that has waited longest, or is refused if there is none. Needs
                        --auth-tokens or --auth-url.
  --auth-failures-per-ip N  the refused credentials (HTTP 401) of one address in 60 s (default 10). When it has had as many, its
                        new connections are closed at once until 60 s have passed since the last one, whatever credential
                        they have. The sessions it has go on. 0 sets no limit.
  --pending-per-ip N    the connections of one address at once that have not finished connecting (default 2). One more is
                        closed at once. 0 sets no limit.
                        For both, the addresses of an IPv6 /64 are one, but for
                        link-local ones. Behind a proxy all clients have the proxy's address,
                        so there raise both limits or set them to 0, and have the proxy limit each client. Many clients
                        behind one NAT share an address too.
  --max-connections N   clients served at once (default 4). A client over the limit is closed at once.
  --starts-at-once N    sessions that start at once (default as many as the server has processors, and at least 2). The others
                        wait for their turn, in the order they came. Raise it for an app that waits for something as it starts.
  --park-secs S         seconds a dropped client's session is kept for it to come back (default 180).
  --max-parked N        dropped sessions kept at once (default 4). 0 turns resuming off.
  --pointer MODE        how the input reaches the server: tree (default), events or stream. Tree: the client is sent the
                        screen's elements, and lays them out, paints them and scrolls them itself. A tree screen has limits:
                        200000 elements, text runs and options, 256 MiB of built elements (at least 3 KiB each), 512 levels,
                        and 16 KiB for one element's style without its image URLs. An app over one is told which, and its
                        session ends; it runs in the other modes. A list that changes needs React keys, or a click can meet
                        another item. In events and stream the client is sent what to draw. Events: the client resolves the
                        hover states and selects it can, and sends the pointer only where a box takes it. Stream: every input
                        is sent as it happens, and the server paints every state.
  --assets SOURCE       where each client gets the app's fonts and images (default server). server: sent as bytes by this
                        server. local: read from the client's own program folder, checked by digest, server as fallback.
                        url:BASE: downloaded from BASE/path by the client, checked by digest, server as fallback.
  --asset PREFIX=SOURCE the same, for the files under PREFIX (the longest prefix that names a file decides). Repeatable.
  --max-asset-mib N     the largest font, image or frame sent to a client, in MiB (default 64).
  --max-message-rate N  the messages a second read from a client (default 2000). More than that waits, and a
                        client that stays over it for 10 s is disconnected.
  --isolation MODE      where each session runs: process (default) or thread. process: in a process of its own, so an app that
                        aborts, runs out of memory or loops ends or holds up its own session only, and no two sessions
                        share localStorage. thread: all in this process, which takes less memory.
  --sandbox on|off      whether the process of each session runs in a Windows AppContainer (default on, on Windows with
                        --isolation process; other systems have none yet). With it an app, or native code that it
                        compromises, cannot read this server's credentials and key, the user's files or another session. It
                        reads the app's folder (with dist-ract, dist and public beside it), what Windows opens to every
                        AppContainer and much of the registry (some of the user's keys too), writes to its own profile only, and reaches the internet but not this machine nor the
                        addresses of its private network: an app that calls a service there needs off. The server does not
                        start if the sandbox cannot be set up, or if --auth-tokens, --tls-key or --state-dir is in the app's
                        folder. It adds an entry to the access list of that folder and of its own program, and the log has
                        the icacls command that removes it. off: isolates faults and resources only, since the process has
                        the access of the server's user.
  --spare-workers N     session processes started ahead of their clients (default 1).
  --session-memory-mib N  the memory the process of a session may commit, in MiB (default 1024). A session that asks for more
                        is ended. What its app starts is held to as much, and all of it together to twice as much. 0 sets no
                        limit. Windows only.
  --app-stall-secs S    seconds the app of a session may run without returning, as in a loop that does not end, before the
                        session is ended (default 30, at least 3; 2 minutes at least while it starts). 0 sets no limit.
  --js-memory-mib N     the memory the JavaScript of a session may hold, in MiB, and that of each of its Web Workers
                        (default three quarters of --session-memory-mib, or 768 when that is 0). An app that asks for more
                        is ended and its client is told.
                        Images, audio, canvas, layout, WebAssembly memory and SharedArrayBuffers are not counted. 0 sets
                        no limit; at least 4 is used otherwise. With process isolation it must be under
                        --session-memory-mib, when that is not 0.
  --js-turn-secs S      seconds one turn of JavaScript (an event, a tick of timers, a render) may run before it is
                        interrupted and the session ends (default 10, or less under a short --app-stall-secs, which a
                        given S must be under). They are seconds of a processor: what the turn waits for one is not counted,
                        up to ten times S by the clock. A Web Worker that overruns ends alone. 0 sets no limit.
  --pass-env NAME       also give this environment variable to the process of each session, by its exact name.
                        Repeatable. With --isolation thread the app sees the whole environment of the server.
  --profile-dir DIR     holds the profile of each session, deleted with it (default RACT_PROFILE_DIR, or a folder in the
                        temporary one).
  --state-dir DIR       a folder where the server keeps, over a restart, why a session ended whose client was away: the client is
                        told when it comes back, within --park-secs of that end. It holds the names of the users and the reasons,
                        and the SHA-256 of the sessions' tokens. The sessions themselves end with the server. For one server at
                        a time. Without it the reasons are lost with the server.
  -h, --help            show this help

Security: with no --auth option anyone who can reach the address can run the app and send it input: keep the default loopback
address then. TLS hides the connection and proves the server to the client, and does not say who the client is.
";

fn main() {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == WORKER) {
        if let Err(message) = run_worker() {
            eprintln!("ract-server: session process: {message}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(message) = run() {
        eprintln!("ract-server: {message}");
        eprintln!("Run `ract-server --help` for usage.");
        std::process::exit(2);
    }
}

/// The longest time a flag takes: over a century, and still a time a clock can be moved by.
const MAX_FLAG_SECS: u64 = u32::MAX as u64;

fn seconds(flag: &str, value: &str) -> Result<Duration, String> {
    let secs = value.parse().ok().filter(|secs| *secs <= MAX_FLAG_SECS);
    secs.map(Duration::from_secs).ok_or(format!("{flag} {value}: expected a whole number up to {MAX_FLAG_SECS}"))
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return Ok(());
    }

    let mut folder: Option<PathBuf> = None;
    let mut addr: SocketAddr = "127.0.0.1:7878".parse().expect("a valid default address");
    let mut options = Options {
        max_connections: DEFAULT_MAX_CONNECTIONS,
        park_for: DEFAULT_PARK_FOR,
        max_parked: DEFAULT_MAX_PARKED,
        ..Options::default()
    };
    let mut assets_default = Source::Server;
    let mut asset_rules: Vec<(String, Source)> = Vec::new();
    let (mut certificate, mut key) = (None, None);
    let mut recheck = None;
    let mut sandbox = None;
    let mut rest = args.into_iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--addr" => {
                let value = rest.next().ok_or("--addr needs an address")?;
                addr = value.parse().map_err(|e| format!("--addr {value}: {e}"))?;
            }
            "--tls-cert" => certificate = Some(PathBuf::from(rest.next().ok_or("--tls-cert needs a file")?)),
            "--tls-key" => key = Some(PathBuf::from(rest.next().ok_or("--tls-key needs a file")?)),
            "--auth-tokens" => {
                let file = rest.next().ok_or("--auth-tokens needs a file")?;
                if std::mem::replace(&mut options.auth, Auth::Tokens(file.into())) != Auth::None {
                    return Err("give one of --auth-tokens and --auth-url, once".to_string());
                }
            }
            "--auth-url" => {
                let url = rest.next().ok_or("--auth-url needs an address")?;
                if std::mem::replace(&mut options.auth, Auth::Url(url)) != Auth::None {
                    return Err("give one of --auth-tokens and --auth-url, once".to_string());
                }
            }
            "--auth-recheck" => {
                let value = rest.next().ok_or("--auth-recheck needs a number of seconds")?;
                recheck = Some(seconds("--auth-recheck", &value)?);
            }
            "--auth-over-plain" => options.auth_over_plain = true,
            "--sessions-per-user" => {
                let value = rest.next().ok_or("--sessions-per-user needs a number")?;
                options.sessions_per_user =
                    value.parse().map_err(|_| format!("--sessions-per-user {value}: expected a number"))?;
            }
            "--auth-failures-per-ip" => {
                let value = rest.next().ok_or("--auth-failures-per-ip needs a number")?;
                options.auth_failures_per_ip =
                    value.parse().map_err(|_| format!("--auth-failures-per-ip {value}: expected a number"))?;
            }
            "--pending-per-ip" => {
                let value = rest.next().ok_or("--pending-per-ip needs a number")?;
                options.pending_per_ip = value.parse().map_err(|_| format!("--pending-per-ip {value}: expected a number"))?;
            }
            "--max-connections" => {
                let value = rest.next().ok_or("--max-connections needs a number")?;
                options.max_connections = value
                    .parse()
                    .ok()
                    .filter(|n| *n >= 1)
                    .ok_or(format!("--max-connections {value}: expected a number of at least 1"))?;
            }
            "--starts-at-once" => {
                let value = rest.next().ok_or("--starts-at-once needs a number")?;
                let count = value.parse().ok().filter(|n| *n >= 1);
                options.starts_at_once =
                    Some(count.ok_or(format!("--starts-at-once {value}: expected a number of at least 1"))?);
            }
            "--park-secs" => {
                let value = rest.next().ok_or("--park-secs needs a number of seconds")?;
                options.park_for = seconds("--park-secs", &value)?;
            }
            "--max-parked" => {
                let value = rest.next().ok_or("--max-parked needs a number")?;
                options.max_parked = value.parse().map_err(|_| format!("--max-parked {value}: expected a number"))?;
            }
            "--pointer" => {
                let value = rest.next().ok_or("--pointer needs tree, events or stream")?;
                options.pointer = match value.as_str() {
                    "events" => PointerMode::Events,
                    "stream" => PointerMode::Stream,
                    "tree" => PointerMode::Tree,
                    _ => return Err(format!("--pointer {value}: expected tree, events or stream")),
                };
            }
            "--assets" => {
                let value = rest.next().ok_or("--assets needs server, local or url:BASE")?;
                assets_default = parse_source(&value).map_err(|e| format!("--assets {value}: {e}"))?;
            }
            "--asset" => {
                let value = rest.next().ok_or("--asset needs PREFIX=SOURCE")?;
                asset_rules.push(parse_rule(&value).map_err(|e| format!("--asset {value}: {e}"))?);
            }
            "--max-asset-mib" => {
                let value = rest.next().ok_or("--max-asset-mib needs a number")?;
                options.max_asset_bytes = value
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n >= 1)
                    .and_then(|n| n.checked_mul(1 << 20))
                    .ok_or(format!("--max-asset-mib {value}: expected a number of at least 1"))?;
            }
            "--max-message-rate" => {
                let value = rest.next().ok_or("--max-message-rate needs a number")?;
                options.max_message_rate = value
                    .parse()
                    .ok()
                    .filter(|n| *n >= 1)
                    .ok_or(format!("--max-message-rate {value}: expected a number of at least 1"))?;
            }
            "--isolation" => {
                let value = rest.next().ok_or("--isolation needs process or thread")?;
                options.isolation = match value.as_str() {
                    "process" => Isolation::Process,
                    "thread" => Isolation::Thread,
                    _ => return Err(format!("--isolation {value}: expected process or thread")),
                };
            }
            "--sandbox" => {
                let value = rest.next().ok_or("--sandbox needs on or off")?;
                sandbox = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Err(format!("--sandbox {value}: expected on or off")),
                });
            }
            "--spare-workers" => {
                let value = rest.next().ok_or("--spare-workers needs a number")?;
                options.spare_workers = value.parse().map_err(|_| format!("--spare-workers {value}: expected a number"))?;
            }
            "--session-memory-mib" => {
                let value = rest.next().ok_or("--session-memory-mib needs a number")?;
                options.session_memory_bytes = value
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_mul(1 << 20))
                    .ok_or(format!("--session-memory-mib {value}: expected a number"))?;
            }
            "--app-stall-secs" => {
                let value = rest.next().ok_or("--app-stall-secs needs a number of seconds")?;
                options.app_stall = seconds("--app-stall-secs", &value)?;
            }
            "--js-memory-mib" => {
                let value = rest.next().ok_or("--js-memory-mib needs a number")?;
                options.js_memory_bytes = value
                    .parse::<u64>()
                    .ok()
                    .and_then(|n| n.checked_mul(1 << 20))
                    .map(Some)
                    .ok_or(format!("--js-memory-mib {value}: expected a number"))?;
            }
            "--js-turn-secs" => {
                let value = rest.next().ok_or("--js-turn-secs needs a number of seconds")?;
                options.js_turn = Some(seconds("--js-turn-secs", &value)?);
            }
            "--pass-env" => {
                options.pass_env.push(rest.next().ok_or("--pass-env needs the name of a variable")?);
            }
            "--profile-dir" => {
                options.profile_root = PathBuf::from(rest.next().ok_or("--profile-dir needs a folder")?);
            }
            "--state-dir" => {
                options.state_dir = Some(PathBuf::from(rest.next().ok_or("--state-dir needs a folder")?));
            }
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
            path => {
                if folder.replace(PathBuf::from(path)).is_some() {
                    return Err("more than one app folder given".to_string());
                }
            }
        }
    }
    let folder = folder.ok_or("no app folder given")?;
    if let Some(recheck) = recheck {
        if !matches!(options.auth, Auth::Url(_)) {
            return Err("--auth-recheck needs --auth-url".to_string());
        }
        options.auth_recheck = recheck;
    }
    match sandbox {
        Some(true) if !cfg!(windows) => return Err(NO_SANDBOX.to_string()),
        Some(true) if options.isolation == Isolation::Thread => {
            return Err("--sandbox on needs --isolation process: a thread of this process has its access".to_string());
        }
        Some(sandbox) => options.sandbox = sandbox,
        None => {}
    }
    options.tls = match (certificate, key) {
        (Some(certificate), Some(key)) => Some(TlsFiles { certificate, key }),
        (None, None) => None,
        (Some(_), None) => return Err("--tls-cert needs --tls-key too".to_string()),
        (None, Some(_)) => return Err("--tls-key needs --tls-cert too".to_string()),
    };
    let folder = std::fs::canonicalize(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut assets = AssetPolicy::new(assets_default);
    for (prefix, source) in asset_rules {
        assets = assets.with_rule(&prefix, source)?;
    }
    options.assets = assets;
    options.js_limits()?;
    // The app's files are also looked for beside the folder the first arguments name (see `ract_dom::find_asset`).
    options.worker.args = vec![OsString::from(WORKER), folder.clone().into_os_string()];

    // The runner points font lookups at the bundle's folder unless told otherwise; the server does the same.
    if std::env::var_os("RACT_PUBLIC_DIR").is_none() {
        std::env::set_var("RACT_PUBLIC_DIR", &folder);
    }
    let app = load_app(&folder)?;

    options.check_address(addr)?;
    if options.auth == Auth::None && !addr.ip().is_loopback() {
        eprintln!(
            "ract-server: warning: listening on {addr}, which is not loopback, with no authentication: anyone who can reach \
             it can run the app (see --auth-tokens and --auth-url)"
        );
    }
    let listener = TcpListener::bind(addr).map_err(|e| format!("{addr}: {e}"))?;
    // The port the system gave, when the address leaves it to the system.
    let addr = listener.local_addr().unwrap_or(addr);
    eprintln!(
        "ract-server: serving {} on {addr}, up to {} clients; a dropped session waits {} s, {} at most; pointer {:?}; isolation {:?}, sandbox {}",
        folder.display(),
        options.max_connections,
        options.park_for.as_secs(),
        options.max_parked,
        options.pointer,
        options.isolation,
        if options.sandbox && options.isolation == Isolation::Process { "on" } else { "off" },
    );
    serve(listener, app, options).map_err(|e| e.to_string())
}
