//! The measurements of step 3: the bytes and latency of the first frame, of hover and of click, from a client with no
//! window. The server's memory per session is read from outside while `hold` keeps the sessions open.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aura_render::{scroll, DisplayCommand};
use ract_remote::{Button, Event, PointerMode};

use crate::{Assets, Client, Received, Target};

/// How long the first frame may take, including the server's JS start-up.
const FIRST_FRAME: Duration = Duration::from_secs(60);
/// How long an input event may take to produce its frame before the sample counts as no frame.
const EVENT_FRAME: Duration = Duration::from_secs(5);
/// Time between a press and its release, so the press's own frame is not counted as the click's.
const SETTLE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone)]
pub struct Options {
    pub target: Target,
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
    /// Where the app's files come from, as the client reads them (see `Assets`).
    pub assets: Assets,
    /// Wheel turns over the first scroll view with text in it, after the clicks. Zero for none.
    pub wheel: usize,
    /// Send every wheel turn to the server, as before the client took turns itself. For comparing the two.
    pub wheel_via_server: bool,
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
    // A server in tree mode sends no display list, which is what is measured here.
    if client.pointer_mode() == PointerMode::Tree {
        return Err("--headless measures display lists: run ract-server with --pointer events or stream".to_string());
    }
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

    if opts.wheel > 0 {
        match wheel(&mut client, opts.wheel, opts.wheel_via_server)? {
            Some(report) => println!("{report}"),
            None => println!("wheel: no scroll view with text and content to scroll on screen"),
        }
    }

    if !opts.hold.is_zero() {
        println!("holding {} session(s) open for {:.0} s", opts.sessions.max(1), opts.hold.as_secs_f64());
        std::thread::sleep(opts.hold);
    }
    drop(others);
    Ok(())
}

fn connect(opts: &Options) -> Result<Client, String> {
    Client::connect_with(opts.target.clone(), opts.width, opts.height, opts.scale, opts.assets.clone())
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

/// The wheel step, in CSS pixels. Each turn goes down by it, then up by it, so the view returns to where it began.
const WHEEL_STEP: f32 = 30.0;

/// Turns the wheel `turns` times over the first scroll view that has text in it and content to scroll, down and up
/// alternately. The text is followed by its place among the texts with its label, and each turn is timed until that text is
/// where the turn put it. With `via_server` every turn is sent to the server, as the client did before it took turns itself;
/// otherwise the client takes each turn it can and sends nothing. None when no such view is on screen.
fn wheel(client: &mut Client, turns: usize, via_server: bool) -> Result<Option<String>, String> {
    let mut target = None;
    for mark in client.mirror().scroll_views() {
        // The step is a wheel step, or the view's whole overflow when that is less, so a turn is never clamped at an end.
        let content = scroll::content_height(mark.max_bottom);
        let step = WHEEL_STEP.min(content - mark.rect.height);
        if step <= 0.0 {
            continue;
        }
        let rect = (mark.rect.x, mark.rect.y, mark.rect.width, mark.rect.height);
        if let Some((label, index)) = text_in(client.mirror().display(), rect) {
            target = Some((mark, content, step, label, index));
            break;
        }
    }
    let Some((mark, content, step, label, index)) = target else { return Ok(None) };
    let (x, y) = (mark.rect.x + mark.rect.width / 2.0, mark.rect.y + mark.rect.height / 2.0);
    let mut at = label_y(client.mirror().display(), &label, index).ok_or_else(|| format!("no text {label:?} on screen"))?;

    let mut messages = 0u64;
    let mut taken = 0usize;
    let mut latency = Vec::new();
    for turn in 0..turns {
        let dy = if turn % 2 == 0 { -step } else { step };
        let expected = at + dy;
        let pointer_before = client.pointer_sent();
        let sent = Instant::now();
        let message = if via_server {
            client.send(Event::Wheel { x, y, dx: 0.0, dy })?;
            true
        } else {
            client.input(Event::Wheel { x, y, dx: 0.0, dy })?.is_some()
        };
        if message {
            messages += 1;
        } else {
            taken += 1;
        }
        messages += client.pointer_sent() - pointer_before;

        let deadline = sent + EVENT_FRAME;
        let moved = loop {
            if label_y(client.mirror().display(), &label, index).is_some_and(|py| (py - expected).abs() < 1e-3) {
                break Some(millis(sent.elapsed()));
            }
            if Instant::now() >= deadline {
                break None;
            }
            let _ = client.wait_frame(Duration::from_millis(5));
        };
        match moved {
            Some(ms) => {
                latency.push(ms);
                at = expected;
            }
            None => {
                return Err(format!(
                    "wheel turn {turn} did not move {label:?} in {:?} (client moves it: {}, content {content:.0} px in {:.0} px)",
                    mark.id, mark.local, mark.rect.height,
                ));
            }
        }
    }
    let mode = if via_server { "server only" } else { "client first" };
    let mut sorted = latency.clone();
    Ok(Some(format!(
        "wheel ({mode}): {turns} turns over {:?} (box {:.0} x {:.0} px, content {content:.0} px, client moves it: {}, \
         following {label:?}): {taken} with no message, {messages} message(s) sent; median latency {} ms, worst {} ms",
        mark.id,
        mark.rect.width,
        mark.rect.height,
        mark.local,
        fmt_opt(median(&mut sorted), 3),
        fmt_opt(latency.iter().copied().reduce(f64::max), 3),
    )))
}

/// The first text drawn with its centre inside the box `(x, y, width, height)`, and its place among the texts with its
/// label, in drawing order.
fn text_in(display: &[DisplayCommand], (vx, vy, vw, vh): (f32, f32, f32, f32)) -> Option<(String, usize)> {
    let mut before: HashMap<&str, usize> = HashMap::new();
    for cmd in display {
        let DisplayCommand::Text { rect, text, .. } = cmd else { continue };
        if text.is_empty() {
            continue;
        }
        let seen = before.entry(text.as_str()).or_insert(0);
        let index = *seen;
        *seen += 1;
        let (x, y) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        if x >= vx && x < vx + vw && y >= vy && y < vy + vh {
            return Some((text.clone(), index));
        }
    }
    None
}

/// The vertical centre of the text labelled `label` that is `index`th among the texts with that label, wherever it is drawn.
fn label_y(display: &[DisplayCommand], label: &str, index: usize) -> Option<f32> {
    display
        .iter()
        .filter_map(|cmd| match cmd {
            DisplayCommand::Text { rect, text, .. } if text.as_str() == label => Some(rect.y + rect.height / 2.0),
            _ => None,
        })
        .nth(index)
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
