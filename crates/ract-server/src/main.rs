use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;

use ract_server::{load_app, serve, DEFAULT_MAX_CONNECTIONS};

const HELP: &str = "\
ract-server: serves a Ract app to ract-client over WebSocket, with no window.

Usage: ract-server <app-folder> [--addr ADDR] [--max-connections N]

The folder holds bundle.css and bundle.js, as ract-runner loads them. index.html styles and the file named by RACT_PRELOAD
are read as the runner reads them.

Options:
  --addr ADDR           address to listen on (default 127.0.0.1:7878). Any other address makes the app reachable from
                        the network.
  --max-connections N   clients served at once (default 4). A client over the limit is closed at once.
  -h, --help            show this help

Security: there is no authentication and no TLS yet. Anyone who can reach the address can run the app and send it input.
Keep the default loopback address until both exist.
";

fn main() {
    if let Err(message) = run() {
        eprintln!("ract-server: {message}");
        eprintln!("Run `ract-server --help` for usage.");
        std::process::exit(2);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return Ok(());
    }

    let mut folder: Option<PathBuf> = None;
    let mut addr: SocketAddr = "127.0.0.1:7878".parse().expect("a valid default address");
    let mut max_connections = DEFAULT_MAX_CONNECTIONS;
    let mut rest = args.into_iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--addr" => {
                let value = rest.next().ok_or("--addr needs an address")?;
                addr = value.parse().map_err(|e| format!("--addr {value}: {e}"))?;
            }
            "--max-connections" => {
                let value = rest.next().ok_or("--max-connections needs a number")?;
                max_connections = value
                    .parse()
                    .ok()
                    .filter(|n| *n >= 1)
                    .ok_or(format!("--max-connections {value}: expected a number of at least 1"))?;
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
    let folder = std::fs::canonicalize(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;

    // The runner points font lookups at the bundle's folder unless told otherwise; the server does the same.
    if std::env::var_os("RACT_PUBLIC_DIR").is_none() {
        std::env::set_var("RACT_PUBLIC_DIR", &folder);
    }
    let app = load_app(&folder)?;

    if !addr.ip().is_loopback() {
        eprintln!("ract-server: warning: listening on {addr}, which is not loopback; there is no authentication or TLS");
    }
    let listener = TcpListener::bind(addr).map_err(|e| format!("{addr}: {e}"))?;
    eprintln!("ract-server: serving {} on {addr}, up to {max_connections} clients", folder.display());
    serve(listener, app, max_connections).map_err(|e| e.to_string())
}
