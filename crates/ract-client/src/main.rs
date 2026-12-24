#[cfg(windows)]
mod window;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use ract_client::measure::{self, Options};
use ract_client::{Assets, ClientOptions};

const HELP: &str = "\
ract-client: shows an app that a ract-server runs, in a window, or measures it with no window.

Usage:
  ract-client <ws-address> [asset options]                  open a window (Windows only)
  ract-client <ws-address> --headless [options] [asset options]   print the measurements, with no window

Options for --headless:
  --samples N           events of each kind to measure (default 9)
  --sessions N          sessions open at once, the measured one included (default 1)
  --hold SECONDS        keep the sessions open afterwards, for sampling the server's memory (default 0)
  --click-text TEXT     the text to click (default: the first text on screen)
  --wheel N             wheel turns over the first scroll view with text in it, after the clicks (default 0)
  --wheel-via-server    send every wheel turn to the server, as before the client took turns itself
  --width W --height H  window size in device pixels (default 1600 x 1000)
  --scale S             scale factor (default 1.25)

Asset options, for fonts and images that the server names as local or as a URL (see ract-server --assets):
  --asset-dir DIR       the folder that local files are read from (default: the folder of this program)
  --asset-host HOST[:PORT]  a host that URL files may be fetched from. Repeatable; none by default.

Window option:
  --max-asset-mib N     the largest font, image or frame taken, in MiB (default 64)

The server has no authentication and no TLS yet: connect only to a server on this machine.
";

/// The stack of the window's thread, which only takes the memory that a deep screen uses.
#[cfg(windows)]
const WINDOW_STACK: usize = 64 * 1024 * 1024;

fn main() {
    if let Err(message) = run() {
        eprintln!("ract-client: {message}");
        eprintln!("Run `ract-client --help` for usage.");
        std::process::exit(2);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return Ok(());
    }
    let addr: SocketAddr = args[0].parse().map_err(|e| format!("{}: {e}", args[0]))?;

    if !args.iter().any(|a| a == "--headless") {
        let mut options = ClientOptions::default();
        if let Some(at) = args.iter().position(|a| a == "--max-asset-mib") {
            let value = args.get(at + 1).ok_or("--max-asset-mib needs a number")?;
            options.max_asset_bytes = positive(value, "--max-asset-mib")?.saturating_mul(1 << 20);
        }
        return open_window(addr, asset_options(&args)?, options);
    }

    let mut opts = Options {
        addr,
        width: 1600,
        height: 1000,
        scale: 1.25,
        samples: 9,
        sessions: 1,
        hold: Duration::ZERO,
        click_text: None,
        wheel: 0,
        wheel_via_server: false,
        assets: asset_options(&args)?,
    };
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        let mut value = |name: &str| rest.next().ok_or(format!("{name} needs a value")).cloned();
        match arg.as_str() {
            "--headless" => {}
            "--samples" => opts.samples = positive(&value("--samples")?, "--samples")?,
            "--sessions" => opts.sessions = positive(&value("--sessions")?, "--sessions")?,
            "--hold" => {
                let secs: f64 = value("--hold")?.parse().map_err(|_| "--hold expects seconds".to_string())?;
                opts.hold = Duration::try_from_secs_f64(secs).map_err(|_| "--hold expects seconds".to_string())?;
            }
            "--click-text" => opts.click_text = Some(value("--click-text")?),
            "--wheel" => opts.wheel = positive(&value("--wheel")?, "--wheel")?,
            "--wheel-via-server" => opts.wheel_via_server = true,
            "--width" => opts.width = positive(&value("--width")?, "--width")? as u32,
            "--height" => opts.height = positive(&value("--height")?, "--height")? as u32,
            "--scale" => opts.scale = value("--scale")?.parse().map_err(|_| "--scale expects a number".to_string())?,
            // Read by `asset_options`, with the rest of the arguments that name where the app's files come from.
            "--asset-dir" | "--asset-host" => {
                value(arg.as_str())?;
            }
            other => return Err(format!("unknown option {other}")),
        }
    }
    measure::run(&opts)
}

fn positive(text: &str, name: &str) -> Result<usize, String> {
    text.parse::<usize>().ok().filter(|n| *n >= 1).ok_or(format!("{name} expects a number of at least 1"))
}

/// The asset options among the arguments: `--asset-dir DIR` and each `--asset-host HOST[:PORT]`.
fn asset_options(args: &[String]) -> Result<Assets, String> {
    let mut assets = Assets::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--asset-dir" => {
                let dir = rest.next().ok_or("--asset-dir needs a folder")?;
                assets.dir = Some(PathBuf::from(dir));
            }
            "--asset-host" => assets.hosts.push(rest.next().ok_or("--asset-host needs a host")?.clone()),
            _ => {}
        }
    }
    Ok(assets)
}

#[cfg(windows)]
fn open_window(addr: SocketAddr, assets: Assets, options: ClientOptions) -> Result<(), String> {
    // Layout and paint go as deep as the screen does, which is deeper than the main thread's stack takes. A thread owns the
    // windows it makes, so the whole window lives on this one.
    std::thread::Builder::new()
        .name("ract-window".to_string())
        .stack_size(WINDOW_STACK)
        .spawn(move || window::run(addr, assets, options))
        .map_err(|e| format!("no thread for the window: {e}"))?
        .join()
        .map_err(|_| "the window failed".to_string())?
}

#[cfg(not(windows))]
fn open_window(_addr: SocketAddr, _assets: Assets, _options: ClientOptions) -> Result<(), String> {
    Err("the window needs Windows; use --headless to measure without one".to_string())
}
