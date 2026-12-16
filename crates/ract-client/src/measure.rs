//! The measurements of step 3: the bytes and latency of the first frame, of hover and of click, from a client with no
//! window. The server's memory per session is read from outside while `hold` keeps the sessions open.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use aura_render::DisplayCommand;
use ract_remote::{Button, Event};

use crate::{Client, Received};

/// How long the first frame may take, including the server's JS start-up.
const FIRST_FRAME: Duration = Duration::from_secs(60);
/// How long an input event may take to produce its frame before the sample counts as no frame.
const EVENT_FRAME: Duration = Duration::from_secs(5);
/// Time between a press and its release, so the press's own frame is not counted as the click's.
const SETTLE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone)]
pub struct Options {
    pub addr: SocketAddr,
    /// The window's size in device pixels, and its scale factor.
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    /// Events of each kind (hover, click).
    pub samples: usize,
    /// Sessions open at once, the measured one included.
    pub sessions: usize,
    /// How long the sessions stay open after the measurements, for sampling the server's memory.
    pub hold: Duration,
    /// The text to click. Without it the first text on screen is clicked.
    pub click_text: Option<String>,
}

/// Runs the measurements, and prints them.
pub fn run(opts: &Options) -> Result<(), String> {
    // The other sessions connect first and draw their first frame, so the server's memory is read with all of them open.
    let mut others = Vec::new();
    for _ in 1..opts.sessions.max(1) {
        let mut other = connect(opts)?;
        other.wait_frame(FIRST_FRAME)?;
        others.push(other);
    }

    let mut client = connect(opts)?;
    let started = Instant::now();
    let first = client.wait_frame(FIRST_FRAME)?;
    let first_ms = millis(started.elapsed());
    // The server's first frame can come before the app has drawn anything, so the measurements wait for the first frame
    // with commands in it. The bytes up to it are counted too.
    let mut painted = first;
    while client.mirror().display().is_empty() {
        painted.add(client.wait_frame(FIRST_FRAME)?);
    }
    let painted_ms = millis(started.elapsed());

    let (hover_a, hover_b, click_at) = targets(client.mirror().display(), opts)?;
    println!(
        "first frame: {first_ms:.1} ms; bytes {} in total: frame {} ({} frame message(s)), images {}, fonts {}",
        first.frame_bytes + first.image_bytes + first.font_bytes,
        first.frame_bytes,
        first.frames,
        first.image_bytes,
        first.font_bytes,
    );
    println!(
        "first painted frame: {painted_ms:.1} ms; bytes {} in total: frame {} ({} frame message(s)), images {}, fonts {}",
        painted.frame_bytes + painted.image_bytes + painted.font_bytes,
        painted.frame_bytes,
        painted.frames,
        painted.image_bytes,
        painted.font_bytes,
    );
    println!("hover: alternating between ({:.0}, {:.0}) and ({:.0}, {:.0})", hover_a.0, hover_a.1, hover_b.0, hover_b.1);
    println!("click: at ({:.0}, {:.0}), on {}", click_at.0, click_at.1, opts.click_text.as_deref().unwrap_or("the first text"));

    // A move the client can resolve by itself sends nothing. Those are timed apart: the client's own work, no message.
    let mut hover = Vec::new();
    let mut local = Vec::new();
    for i in 0..opts.samples {
        let (x, y) = if i % 2 == 0 { hover_b } else { hover_a };
        let sent = Instant::now();
        match client.move_pointer(x, y)? {
            Some(_) => hover.push(sample(&mut client, sent)),
            None => local.push(millis(sent.elapsed())),
        }
    }
    println!("{}", summary("hover", &hover));
    println!(
        "hover: {} of {} moves resolved in the client with no message; median {} ms",
        local.len(),
        opts.samples,
        fmt_opt(median(&mut local), 3),
    );

    let mut click = Vec::new();
    for _ in 0..opts.samples {
        let (x, y) = click_at;
        client.send(Event::PointerDown { button: Button::Left, x, y })?;
        drain(&mut client, SETTLE)?;
        let sent = Instant::now();
        client.send(Event::PointerUp { button: Button::Left, x, y })?;
        click.push(sample(&mut client, sent));
    }
    println!("{}", summary("click", &click));

    if !opts.hold.is_zero() {
        println!("holding {} session(s) open for {:.0} s", opts.sessions.max(1), opts.hold.as_secs_f64());
        std::thread::sleep(opts.hold);
    }
    drop(others);
    Ok(())
}

fn connect(opts: &Options) -> Result<Client, String> {
    Client::connect(opts.addr, opts.width, opts.height, opts.scale)
}

/// The two points the pointer moves between, and the point clicked. They are the first two texts on screen, and the
/// click is on `click_text` if it is given.
fn targets(display: &[DisplayCommand], opts: &Options) -> Result<((f32, f32), (f32, f32), (f32, f32)), String> {
    let (w, h) = (opts.width as f32, opts.height as f32);
    let centres: Vec<(f32, f32)> = display
        .iter()
        .filter_map(|cmd| match cmd {
            DisplayCommand::Text { rect, text, .. } if !text.is_empty() => {
                Some((rect.x + rect.width / 2.0, rect.y + rect.height / 2.0))
            }
            _ => None,
        })
        .collect();
    let first = centres.first().copied().unwrap_or((w * 0.25, h * 0.5));
    let second = centres.iter().copied().find(|c| *c != first).unwrap_or((w * 0.75, h * 0.5));
    let click = match &opts.click_text {
        Some(label) => crate::text_centre(display, label).ok_or_else(|| format!("no text {label:?} on screen"))?,
        None => first,
    };
    Ok((first, second, click))
}

/// Waits for the frame an event produces. `None` if no frame came in time.
fn sample(client: &mut Client, sent: Instant) -> Option<(usize, f64)> {
    client.wait_frame(EVENT_FRAME).ok().map(|got| (got.frame_bytes, millis(sent.elapsed())))
}

/// Polls for `for_`, and returns what came in.
fn drain(client: &mut Client, for_: Duration) -> Result<Received, String> {
    let end = Instant::now() + for_;
    let mut got = Received::default();
    while Instant::now() < end {
        got.add(client.poll()?);
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(got)
}

fn summary(label: &str, samples: &[Option<(usize, f64)>]) -> String {
    let answered: Vec<(usize, f64)> = samples.iter().flatten().copied().collect();
    let mut bytes: Vec<f64> = answered.iter().map(|(b, _)| *b as f64).collect();
    let mut latency: Vec<f64> = answered.iter().map(|(_, ms)| *ms).collect();
    format!(
        "{label}: {} of {} events produced a frame; median frame bytes {}; median latency {} ms",
        answered.len(),
        samples.len(),
        fmt_opt(median(&mut bytes), 0),
        fmt_opt(median(&mut latency), 2),
    )
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    Some(if values.len() % 2 == 1 { values[mid] } else { (values[mid - 1] + values[mid]) / 2.0 })
}

fn fmt_opt(value: Option<f64>, decimals: usize) -> String {
    match value {
        Some(v) => format!("{v:.decimals$}"),
        None => "-".to_string(),
    }
}

fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
