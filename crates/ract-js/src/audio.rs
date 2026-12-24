//! Web Audio API subset: `AudioContext` and `OfflineAudioContext` over a Rust graph.
//!
//! JS holds only numeric ids. The graph is rendered by `Graph::render`, which is pure and needs
//! no device. Realtime contexts pull it from a driver thread that owns the cpal output stream;
//! when no f32 output device is usable the same driver renders on a clock and discards the
//! output, so `currentTime` and `ended` still advance in CI. Decoding runs on a background
//! thread and its results are drained by the JS pump in audio.js.
//!
//! shortcut: absent (not implemented; the JS side is listed in audio.js): AnalyserNode,
//! DynamicsCompressorNode, BiquadFilterNode, DelayNode, PannerNode, StereoPannerNode,
//! ConvolverNode, WaveShaperNode, ChannelSplitterNode, ChannelMergerNode, ConstantSourceNode,
//! MediaElementAudioSourceNode, MediaStreamAudioDestinationNode, AudioWorklet,
//! ScriptProcessorNode, PeriodicWave, AudioListener and PannerNode automation.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rquickjs::{Array, Ctx, Function, JsLifetime, Object, Result as QjsResult, TypedArray, Value};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::qjs::format_error;

/// Render quantum, the same 128 frames the Web Audio spec processes per block.
const BLOCK: usize = 128;
const DEFAULT_RATE: u32 = 48_000;

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

fn next_id() -> u32 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Frame index for a context-time `when`, rounded up so a start lands on or after `when`.
fn frames_at(when: f64, sample_rate: f64) -> u64 {
    (when * sample_rate - 1e-6).ceil().max(0.0) as u64
}

/// Sample data a source plays. The planes are Arc-shared with the store, so the realtime
/// callback reads them without a lock and without copying.
#[derive(Clone)]
struct Clip {
    sample_rate: f64,
    channels: Vec<Arc<[f32]>>,
}

/// A stored buffer and the engine that owns it. Dropping the engine frees its buffers.
struct Stored {
    owner: u32,
    clip: Clip,
}

fn buffers() -> MutexGuard<'static, HashMap<u32, Stored>> {
    static STORE: OnceLock<Mutex<HashMap<u32, Stored>>> = OnceLock::new();
    STORE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Moves decoded or rendered planes into the shared, read-only form the store and sources use.
fn share(planes: Vec<Vec<f32>>) -> Vec<Arc<[f32]>> {
    planes.into_iter().map(Arc::from).collect()
}

/// The clip a source should play for buffer `id`, if that buffer exists.
fn clip_of(id: u32) -> Option<Clip> {
    buffers().get(&id).map(|s| s.clip.clone())
}

enum Event {
    Ended(u32),
    Decoded { req: u32, buffer: u32, clip: Clip },
    DecodeError { req: u32, message: String },
}

thread_local! {
    /// Decode results for requests made on this JS thread, tagged with the owner that asked.
    /// Engines on one thread share it, so each engine drains only its own entries.
    static DECODE_QUEUE: Arc<Mutex<Vec<(u32, Event)>>> = Arc::new(Mutex::new(Vec::new()));
}

/// One scheduled change to an AudioParam, in seconds of context time.
#[derive(Clone, Copy)]
enum Auto {
    Set(f64, f64),
    Linear(f64, f64),
    Exp(f64, f64),
    /// target, start time, time constant
    Target(f64, f64, f64),
}

impl Auto {
    fn time(&self) -> f64 {
        match *self {
            Auto::Set(_, t) | Auto::Linear(_, t) | Auto::Exp(_, t) | Auto::Target(_, t, _) => t,
        }
    }
}

/// Value an event leaves behind at its own time. A setTarget curve starts from the value in
/// effect at its time, so it is computed from the events before it.
fn anchor(events: &[Auto], base: f64, index: usize) -> f64 {
    match events[index] {
        Auto::Set(v, _) | Auto::Linear(v, _) | Auto::Exp(v, _) => v,
        Auto::Target(_, t, _) => value_at(&events[..index], base, t),
    }
}

/// Evaluates the automation timeline at `t`. Before the first event the base value holds; a
/// leading ramp starts from the base at time zero.
fn value_at(events: &[Auto], base: f64, t: f64) -> f64 {
    let k = events.partition_point(|e| e.time() <= t);
    let (t0, v0) = if k == 0 {
        (0.0, base)
    } else {
        (events[k - 1].time(), anchor(events, base, k - 1))
    };
    if let Some(next) = events.get(k) {
        match *next {
            Auto::Linear(v1, t1) => {
                let f = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
                return v0 + (v1 - v0) * f;
            }
            Auto::Exp(v1, t1) => {
                // Exponential ramps cannot cross zero, so they hold the start value until the event.
                if v0 == 0.0 || v1 == 0.0 || (v0 < 0.0) != (v1 < 0.0) {
                    return v0;
                }
                let f = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
                return v0 * (v1 / v0).powf(f);
            }
            _ => {}
        }
    }
    if k == 0 {
        return base;
    }
    match events[k - 1] {
        Auto::Set(v, _) | Auto::Linear(v, _) | Auto::Exp(v, _) => v,
        Auto::Target(target, t_event, time_constant) => {
            if time_constant <= 0.0 {
                target
            } else {
                target + (v0 - target) * (-(t - t_event) / time_constant).exp()
            }
        }
    }
}

#[derive(Clone)]
struct Param {
    base: f64,
    events: Vec<Auto>,
}

impl Param {
    fn new(base: f64) -> Param {
        Param { base, events: Vec::new() }
    }

    fn at(&self, t: f64) -> f64 {
        if self.events.is_empty() {
            return self.base;
        }
        value_at(&self.events, self.base, t)
    }

    fn schedule(&mut self, event: Auto) {
        let index = self.events.partition_point(|e| e.time() <= event.time());
        self.events.insert(index, event);
    }

    fn cancel(&mut self, from: f64) {
        self.events.retain(|e| e.time() < from);
    }
}

#[derive(Clone, Copy)]
enum Wave {
    Sine,
    Square,
    Sawtooth,
    Triangle,
}

fn wave_sample(wave: Wave, phase: f64) -> f64 {
    match wave {
        Wave::Sine => (phase * std::f64::consts::TAU).sin(),
        Wave::Square => {
            if phase < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        Wave::Sawtooth => 2.0 * phase - 1.0,
        Wave::Triangle => {
            if phase < 0.25 {
                4.0 * phase
            } else if phase < 0.75 {
                2.0 - 4.0 * phase
            } else {
                4.0 * phase - 4.0
            }
        }
    }
}

struct Source {
    buffer: Option<u32>,
    /// Samples read from the store by start(); see render_source.
    clip: Option<Clip>,
    looping: bool,
    loop_start: f64,
    loop_end: f64,
    rate: Param,
    start: Option<u64>,
    stop: Option<u64>,
    duration: Option<u64>,
    offset: f64,
    position: f64,
    playing: bool,
    done: bool,
}

impl Source {
    fn new() -> Source {
        Source {
            buffer: None,
            clip: None,
            looping: false,
            loop_start: 0.0,
            loop_end: 0.0,
            rate: Param::new(1.0),
            start: None,
            stop: None,
            duration: None,
            offset: 0.0,
            position: 0.0,
            playing: false,
            done: false,
        }
    }
}

struct Oscillator {
    wave: Wave,
    frequency: Param,
    detune: Param,
    start: Option<u64>,
    stop: Option<u64>,
    phase: f64,
    done: bool,
}

impl Oscillator {
    fn new() -> Oscillator {
        Oscillator {
            wave: Wave::Sine,
            frequency: Param::new(440.0),
            detune: Param::new(0.0),
            start: None,
            stop: None,
            phase: 0.0,
            done: false,
        }
    }
}

enum Kind {
    Destination,
    Gain { gain: Param },
    Source(Source),
    Oscillator(Oscillator),
}

/// One render quantum of audio: `channels` planes of `BLOCK` samples each.
struct Block {
    channels: usize,
    data: Vec<f32>,
}

impl Block {
    fn silent(channels: usize) -> Block {
        Block { channels, data: vec![0.0; channels * BLOCK] }
    }
}

/// Adds `src` into `dst` with the Web Audio speaker rules for mono and stereo.
fn mix_add(dst: &mut Block, src: &Block) {
    if dst.channels == src.channels {
        for (d, s) in dst.data.iter_mut().zip(&src.data) {
            *d += *s;
        }
    } else if src.channels == 1 && dst.channels == 2 {
        for i in 0..BLOCK {
            let mono = src.data[i];
            dst.data[i] += mono;
            dst.data[BLOCK + i] += mono;
        }
    } else if src.channels == 2 && dst.channels == 1 {
        for i in 0..BLOCK {
            dst.data[i] += 0.5 * (src.data[i] + src.data[BLOCK + i]);
        }
    } else {
        // shortcut: channel counts other than mono and stereo map index by index and extra
        // channels are dropped; upgrade to the spec's speaker layouts for 4.0, 5.1, and so on.
        for c in 0..dst.channels.min(src.channels) {
            for i in 0..BLOCK {
                dst.data[c * BLOCK + i] += src.data[c * BLOCK + i];
            }
        }
    }
}

/// Renders one source block. Positions are in buffer frames; the step is scaled by the ratio
/// of buffer rate to context rate, with linear interpolation between samples.
/// shortcut: a realtime source plays the samples it had when start() ran; offline renders re-read
/// their buffers first (native_render_offline).
fn render_source(src: &mut Source, sample_rate: f64, frame0: u64) -> Block {
    let data = src.clip.as_ref();
    let channels = data.map_or(1, |d| d.channels.len().max(1));
    let mut out = Block::silent(channels);
    let Some(start) = src.start else {
        return out;
    };
    let buffer_rate = data.map_or(sample_rate, |d| d.sample_rate);
    let length = data.map_or(0.0, |d| d.channels.first().map_or(0, |c| c.len()) as f64);
    let ratio = buffer_rate / sample_rate;
    let mut end = src.stop.unwrap_or(u64::MAX);
    if let Some(duration) = src.duration {
        end = end.min(start.saturating_add(duration));
    }
    for i in 0..BLOCK {
        let frame = frame0 + i as u64;
        if src.done {
            break;
        }
        if frame < start {
            continue;
        }
        if !src.playing {
            src.playing = true;
            src.position = src.offset * buffer_rate;
        }
        if frame >= end {
            src.done = true;
            break;
        }
        let Some(d) = data else {
            continue;
        };
        if src.looping && length > 0.0 {
            let loop_start = src.loop_start * buffer_rate;
            let loop_end = if src.loop_end > src.loop_start {
                (src.loop_end * buffer_rate).min(length)
            } else {
                length
            };
            if loop_end > loop_start && src.position >= loop_end {
                src.position = loop_start + (src.position - loop_end) % (loop_end - loop_start);
            }
        }
        // shortcut: negative playbackRate plays the buffer backwards only until it reaches the
        // start, then the source ends; upgrade to a bidirectional playhead.
        if src.position < 0.0 || src.position >= length {
            src.done = true;
            break;
        }
        let index = src.position as usize;
        let frac = (src.position - index as f64) as f32;
        let next = (index + 1).min(length as usize - 1);
        for (c, plane) in d.channels.iter().enumerate() {
            if plane.is_empty() {
                continue;
            }
            let a = plane[index.min(plane.len() - 1)];
            let b = plane[next.min(plane.len() - 1)];
            out.data[c * BLOCK + i] = a + (b - a) * frac;
        }
        src.position += src.rate.at(frame as f64 / sample_rate) * ratio;
    }
    out
}

fn render_oscillator(osc: &mut Oscillator, sample_rate: f64, frame0: u64) -> Block {
    let mut out = Block::silent(1);
    let Some(start) = osc.start else {
        return out;
    };
    for i in 0..BLOCK {
        let frame = frame0 + i as u64;
        if osc.done {
            break;
        }
        if frame < start {
            continue;
        }
        if let Some(stop) = osc.stop {
            if frame >= stop {
                osc.done = true;
                break;
            }
        }
        let t = frame as f64 / sample_rate;
        let frequency = osc.frequency.at(t) * (osc.detune.at(t) / 1200.0).exp2();
        out.data[i] = wave_sample(osc.wave, osc.phase) as f32;
        osc.phase = (osc.phase + frequency / sample_rate).rem_euclid(1.0);
    }
    out
}

/// A render graph. Nodes stay until their source finishes or the context closes.
pub struct Graph {
    sample_rate: f64,
    channels: usize,
    /// Frames processed so far; this is the context clock and the scheduling reference.
    frame: u64,
    destination: u32,
    nodes: HashMap<u32, Kind>,
    /// (source, destination) connections, without duplicates.
    edges: Vec<(u32, u32)>,
    ended: Vec<u32>,
    pending: Vec<f32>,
    pending_pos: usize,
}

impl Graph {
    fn new(sample_rate: f64, channels: usize) -> Graph {
        let destination = next_id();
        let mut nodes = HashMap::new();
        nodes.insert(destination, Kind::Destination);
        Graph {
            sample_rate,
            channels,
            frame: 0,
            destination,
            nodes,
            edges: Vec::new(),
            ended: Vec::new(),
            pending: Vec::new(),
            pending_pos: 0,
        }
    }

    /// Computes the output of `id` for the block at `frame0`, pulling its inputs first.
    fn output(&mut self, id: u32, frame0: u64, memo: &mut HashMap<u32, Block>) {
        if memo.contains_key(&id) {
            return;
        }
        // Cycle guard: a node that pulls itself sees silence instead of recursing forever.
        memo.insert(id, Block::silent(1));
        let inputs: Vec<u32> = self
            .edges
            .iter()
            .filter(|(_, dst)| *dst == id)
            .map(|(src, _)| *src)
            .collect();
        let mut bus_channels = 1;
        for src in &inputs {
            self.output(*src, frame0, memo);
            if let Some(block) = memo.get(src) {
                bus_channels = bus_channels.max(block.channels);
            }
        }
        let mut bus = Block::silent(bus_channels);
        for src in &inputs {
            if let Some(block) = memo.get(src) {
                mix_add(&mut bus, block);
            }
        }
        let sample_rate = self.sample_rate;
        let channels = self.channels;
        let out = match self.nodes.get_mut(&id) {
            Some(Kind::Destination) => {
                let mut out = Block::silent(channels);
                mix_add(&mut out, &bus);
                out
            }
            Some(Kind::Gain { gain }) => {
                let mut out = bus;
                for i in 0..BLOCK {
                    let g = gain.at((frame0 + i as u64) as f64 / sample_rate) as f32;
                    for c in 0..out.channels {
                        out.data[c * BLOCK + i] *= g;
                    }
                }
                out
            }
            Some(Kind::Source(src)) => render_source(src, sample_rate, frame0),
            Some(Kind::Oscillator(osc)) => render_oscillator(osc, sample_rate, frame0),
            None => Block::silent(1),
        };
        memo.insert(id, out);
    }

    fn render_block(&mut self) {
        // shortcut: each quantum allocates a Block per node and a memo map on the driver thread;
        // upgrade to a preallocated block pool if the callback ever underruns.
        let frame0 = self.frame;
        let mut memo: HashMap<u32, Block> = HashMap::new();
        // Sources and oscillators run whether or not they reach the destination, so their
        // ended events still fire.
        let roots: Vec<u32> = self
            .nodes
            .iter()
            .filter(|(_, kind)| matches!(kind, Kind::Source(_) | Kind::Oscillator(_)))
            .map(|(id, _)| *id)
            .collect();
        for id in roots {
            self.output(id, frame0, &mut memo);
        }
        let destination = self.destination;
        self.output(destination, frame0, &mut memo);
        let block = memo
            .remove(&destination)
            .unwrap_or_else(|| Block::silent(self.channels));
        let finished: Vec<u32> = self
            .nodes
            .iter()
            .filter(|(_, kind)| match kind {
                Kind::Source(src) => src.done,
                Kind::Oscillator(osc) => osc.done,
                _ => false,
            })
            .map(|(id, _)| *id)
            .collect();
        for id in finished {
            self.nodes.remove(&id);
            self.edges.retain(|(src, dst)| *src != id && *dst != id);
            self.ended.push(id);
        }
        for i in 0..BLOCK {
            for c in 0..block.channels {
                self.pending.push(block.data[c * BLOCK + i]);
            }
        }
        self.frame += BLOCK as u64;
    }

    /// Fills `out` with interleaved frames at the graph's channel count, rendering whole
    /// quanta as needed. Leftover samples carry over to the next call.
    pub fn render(&mut self, out: &mut [f32]) {
        let mut written = 0;
        while written < out.len() {
            if self.pending_pos == self.pending.len() {
                self.pending.clear();
                self.pending_pos = 0;
                self.render_block();
            }
            let n = (self.pending.len() - self.pending_pos).min(out.len() - written);
            out[written..written + n]
                .copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + n]);
            self.pending_pos += n;
            written += n;
        }
    }
}

struct Context {
    owner: u32,
    graph: Arc<Mutex<Graph>>,
    running: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    sample_rate: f64,
    channels: usize,
    length: u64,
    offline: bool,
}

impl Drop for Context {
    /// Clearing `alive` lets the driver thread exit, so dropping a context stops its output.
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.alive.store(false, Ordering::Relaxed);
    }
}

thread_local! {
    static CONTEXTS: RefCell<HashMap<u32, Context>> = RefCell::new(HashMap::new());
}

/// Identifies one JS engine, stored as its runtime userdata. Dropping it, which happens when the
/// engine is dropped, closes that engine's contexts, forgets its queued decodes and frees its
/// buffers.
/// shortcut: a decode still running at drop leaves its result in the queue until thread exit.
struct Owner(u32);

unsafe impl<'js> JsLifetime<'js> for Owner {
    type Changed<'to> = Owner;
}

impl Drop for Owner {
    fn drop(&mut self) {
        // try_with: during thread teardown the thread-locals may already be gone, and dropping
        // them stops the drivers anyway.
        let _ = CONTEXTS.try_with(|contexts| contexts.borrow_mut().retain(|_, c| c.owner != self.0));
        let _ = DECODE_QUEUE.try_with(|queue| {
            queue.lock().unwrap_or_else(|e| e.into_inner()).retain(|(owner, _)| *owner != self.0)
        });
        buffers().retain(|_, s| s.owner != self.0);
    }
}

fn owner_of(ctx: &Ctx<'_>) -> u32 {
    ctx.userdata::<Owner>().map_or(0, |owner| owner.0)
}

fn with_graph<R>(context: u32, f: impl FnOnce(&mut Graph) -> R) -> Option<R> {
    let graph = CONTEXTS.with(|contexts| contexts.borrow().get(&context).map(|c| c.graph.clone()))?;
    let mut graph = graph.lock().unwrap_or_else(|e| e.into_inner());
    Some(f(&mut graph))
}

/// The f32 output configuration the realtime context should use, or None when the default
/// device cannot play f32 at all.
fn device_config(requested: Option<u32>) -> Option<cpal::SupportedStreamConfig> {
    let device = cpal::default_host().default_output_device()?;
    let ranges: Vec<cpal::SupportedStreamConfigRange> = device
        .supported_output_configs()
        .ok()?
        .filter(|range| range.sample_format() == cpal::SampleFormat::F32 && range.channels() > 0)
        .collect();
    if ranges.is_empty() {
        return None;
    }
    if let Some(rate) = requested {
        if let Some(config) = ranges.iter().find_map(|range| range.try_with_sample_rate(rate)) {
            return Some(config);
        }
    }
    // shortcut: a requested rate the device cannot play is replaced by the device's default
    // rate; the context reports the rate it actually runs at.
    match device.default_output_config() {
        Ok(config) if config.sample_format() == cpal::SampleFormat::F32 && config.channels() > 0 => {
            Some(config)
        }
        _ => Some(ranges[0].with_max_sample_rate()),
    }
}

fn build_stream(
    graph: Arc<Mutex<Graph>>,
    running: Arc<AtomicBool>,
    supported: cpal::SupportedStreamConfig,
) -> Option<cpal::Stream> {
    let device = cpal::default_host().default_output_device()?;
    let channels = usize::from(supported.channels()).max(1);
    let mut scratch: Vec<f32> = Vec::new();
    let stream = device
        .build_output_stream::<f32, _, _>(
            supported.config(),
            move |data: &mut [f32], _info: &cpal::OutputCallbackInfo| {
                if !running.load(Ordering::Relaxed) {
                    data.fill(0.0);
                    return;
                }
                let frames = data.len() / channels;
                scratch.resize(frames * 2, 0.0);
                graph.lock().unwrap_or_else(|e| e.into_inner()).render(&mut scratch);
                for f in 0..frames {
                    let (l, r) = (scratch[f * 2], scratch[f * 2 + 1]);
                    let frame = &mut data[f * channels..(f + 1) * channels];
                    if channels == 1 {
                        frame[0] = 0.5 * (l + r);
                    } else {
                        frame[0] = l;
                        frame[1] = r;
                        frame[2..].fill(0.0);
                    }
                }
            },
            |err| eprintln!("[ract:audio] output stream error: {err}"),
            None,
        )
        .ok()?;
    stream.play().ok()?;
    Some(stream)
}

/// The clock of the driver without a device: each call waits one period and returns the seconds
/// that passed since the previous one (since the call itself, the first time).
fn wall_clock() -> impl FnMut() -> f64 + Send + 'static {
    let mut last = None;
    move || {
        let from = last.unwrap_or_else(Instant::now);
        std::thread::sleep(Duration::from_millis(5));
        let now = Instant::now();
        last = Some(now);
        now.duration_since(from).as_secs_f64()
    }
}

/// Starts the driver thread for a realtime context. With a config it owns the cpal stream;
/// without one (or if the stream fails) it renders on `tick`, which waits and returns the seconds
/// that passed, and discards the output.
fn spawn_driver(
    graph: Arc<Mutex<Graph>>,
    running: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    config: Option<cpal::SupportedStreamConfig>,
    mut tick: impl FnMut() -> f64 + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        // The stream is created and dropped on this thread, which keeps non-Send stream types
        // away from the JS thread.
        let stream = config.and_then(|c| build_stream(graph.clone(), running.clone(), c));
        if stream.is_some() {
            while alive.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
            return;
        }
        let rate = graph.lock().unwrap_or_else(|e| e.into_inner()).sample_rate;
        let mut owed = 0.0f64;
        let mut scratch: Vec<f32> = Vec::new();
        while alive.load(Ordering::Relaxed) {
            let elapsed = tick();
            if !running.load(Ordering::Relaxed) {
                continue;
            }
            owed += elapsed * rate;
            let frames = owed.floor() as usize;
            if frames == 0 {
                continue;
            }
            owed -= frames as f64;
            scratch.resize(frames * 2, 0.0);
            graph.lock().unwrap_or_else(|e| e.into_inner()).render(&mut scratch);
        }
    })
}

fn decode_audio(bytes: Vec<u8>, target_rate: f64) -> Result<Vec<Vec<f32>>, String> {
    let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&Hint::new(), mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| e.to_string())?;
    let (track_id, params) = {
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| "no audio track".to_string())?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| "unsupported audio codec".to_string())?
            .clone();
        (track.id, params)
    };
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| e.to_string())?;
    let mut planes: Vec<Vec<f32>> = Vec::new();
    let mut source_rate = 0u32;
    let mut interleaved: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(err) if planes.is_empty() => return Err(err.to_string()),
            Err(_) => break,
        };
        if packet.track_id != track_id {
            continue;
        }
        let buffer = match decoder.decode(&packet) {
            Ok(buffer) => buffer,
            Err(SymError::DecodeError(_)) => continue,
            Err(err) => return Err(err.to_string()),
        };
        let spec = buffer.spec();
        let channels = spec.channels().count();
        if channels == 0 {
            continue;
        }
        source_rate = spec.rate();
        if planes.is_empty() {
            planes = vec![Vec::new(); channels];
        }
        let samples = buffer.samples_interleaved();
        interleaved.clear();
        interleaved.resize(samples, 0.0);
        buffer.copy_to_slice_interleaved(&mut interleaved);
        for frame in 0..samples / channels {
            for c in 0..channels.min(planes.len()) {
                planes[c].push(interleaved[frame * channels + c]);
            }
        }
    }
    if source_rate == 0 || planes.first().map_or(true, |p| p.is_empty()) {
        return Err("no decodable audio frames".to_string());
    }
    let source_rate = f64::from(source_rate);
    if (source_rate - target_rate).abs() < 0.5 {
        return Ok(planes);
    }
    Ok(planes.iter().map(|p| resample_linear(p, source_rate, target_rate)).collect())
}

/// shortcut: linear interpolation with no anti-alias filter; upgrade to a windowed-sinc resampler.
fn resample_linear(input: &[f32], from: f64, to: f64) -> Vec<f32> {
    let out_len = ((input.len() as f64) * to / from).round() as usize;
    let step = from / to;
    let last = input.len() - 1;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * step;
            let index = (pos.floor() as usize).min(last);
            let frac = (pos - index as f64) as f32;
            let a = input[index];
            let b = input[(index + 1).min(last)];
            a + (b - a) * frac
        })
        .collect()
}

fn read_f32(array: &TypedArray<'_, f32>) -> Vec<f32> {
    match array.as_raw() {
        Some(raw) => unsafe { raw.as_ref() }
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
        None => Vec::new(),
    }
}

fn native_context_create<'js>(
    ctx: Ctx<'js>,
    kind: String,
    sample_rate: f64,
    channels: f64,
    length: f64,
) -> QjsResult<Object<'js>> {
    let owner = owner_of(&ctx);
    let offline = kind == "offline";
    let requested = (sample_rate > 0.0).then_some(sample_rate as u32);
    let config = if offline { None } else { device_config(requested) };
    #[cfg(test)]
    let config = config.filter(|_| !MANUAL_CLOCK.get());
    let rate = match (&config, requested) {
        (Some(config), _) => f64::from(config.sample_rate()),
        (None, Some(rate)) => f64::from(rate),
        (None, None) => f64::from(DEFAULT_RATE),
    };
    let out_channels = if offline { (channels as usize).clamp(1, 32) } else { 2 };
    let graph = Graph::new(rate, out_channels);
    let destination = graph.destination;
    let id = next_id();
    let running = Arc::new(AtomicBool::new(!offline));
    let alive = Arc::new(AtomicBool::new(true));
    let graph = Arc::new(Mutex::new(graph));
    #[cfg(test)]
    let driven = !offline && !MANUAL_CLOCK.get();
    #[cfg(not(test))]
    let driven = !offline;
    if driven {
        spawn_driver(graph.clone(), running.clone(), alive.clone(), config, wall_clock());
    }
    CONTEXTS.with(|contexts| {
        contexts.borrow_mut().insert(
            id,
            Context {
                owner,
                graph,
                running,
                alive,
                sample_rate: rate,
                channels: out_channels,
                length: length.max(0.0) as u64,
                offline,
            },
        )
    });
    let object = Object::new(ctx)?;
    object.set("id", f64::from(id))?;
    object.set("sampleRate", rate)?;
    object.set("destination", f64::from(destination))?;
    object.set("channels", out_channels as f64)?;
    Ok(object)
}

fn native_set_running(context: f64, on: bool) {
    CONTEXTS.with(|contexts| {
        if let Some(c) = contexts.borrow().get(&(context as u32)) {
            c.running.store(on, Ordering::Relaxed);
        }
    });
}

fn native_close(context: f64) {
    // Removing the entry drops the Context, which stops its driver.
    CONTEXTS.with(|contexts| contexts.borrow_mut().remove(&(context as u32)));
}

fn native_context_time(context: f64) -> f64 {
    with_graph(context as u32, |g| g.frame as f64 / g.sample_rate).unwrap_or(0.0)
}

fn native_node_create(context: f64, kind: String) -> f64 {
    let node = match kind.as_str() {
        "gain" => Kind::Gain { gain: Param::new(1.0) },
        "source" => Kind::Source(Source::new()),
        "oscillator" => Kind::Oscillator(Oscillator::new()),
        _ => return 0.0,
    };
    let id = next_id();
    with_graph(context as u32, |g| {
        g.nodes.insert(id, node);
    });
    f64::from(id)
}

fn native_connect(context: f64, src: f64, dst: f64) -> bool {
    let (src, dst) = (src as u32, dst as u32);
    with_graph(context as u32, |g| {
        if !g.nodes.contains_key(&src) || !g.nodes.contains_key(&dst) {
            return false;
        }
        if !g.edges.contains(&(src, dst)) {
            g.edges.push((src, dst));
        }
        true
    })
    .unwrap_or(false)
}

/// Removes the edge src to dst, or every edge out of src when dst is negative. Returns whether
/// anything was removed.
fn native_disconnect(context: f64, src: f64, dst: f64) -> bool {
    let src = src as u32;
    let dst = if dst < 0.0 { None } else { Some(dst as u32) };
    with_graph(context as u32, |g| {
        let before = g.edges.len();
        g.edges.retain(|(s, d)| {
            if *s != src {
                return true;
            }
            match dst {
                Some(target) => *d != target,
                None => false,
            }
        });
        g.edges.len() != before
    })
    .unwrap_or(false)
}

fn param_mut<'a>(kind: &'a mut Kind, name: &str) -> Option<&'a mut Param> {
    match kind {
        Kind::Gain { gain } if name == "gain" => Some(gain),
        Kind::Source(src) if name == "playbackRate" => Some(&mut src.rate),
        Kind::Oscillator(osc) => match name {
            "frequency" => Some(&mut osc.frequency),
            "detune" => Some(&mut osc.detune),
            _ => None,
        },
        _ => None,
    }
}

/// Dispatches one AudioParam operation. `op` is one of: value (a, from now on; the spec's
/// setValueAtTime(a, currentTime)), get (value at time b), set, linear, exp (value a at time b),
/// target (target a, time b, time constant c), cancel (events at or after b).
fn native_param(context: f64, node: f64, name: String, op: String, a: f64, b: f64, c: f64) -> f64 {
    with_graph(context as u32, |g| {
        let now = g.frame as f64 / g.sample_rate;
        let Some(kind) = g.nodes.get_mut(&(node as u32)) else {
            return 0.0;
        };
        let Some(param) = param_mut(kind, &name) else {
            return 0.0;
        };
        match op.as_str() {
            "value" => {
                param.base = a;
                if !param.events.is_empty() {
                    // Past events can no longer affect the output, so dropping them keeps a
                    // slider that sets .value every frame from growing the timeline.
                    param.events.retain(|e| e.time() >= now);
                    param.schedule(Auto::Set(a, now));
                }
            }
            "get" => return param.at(b),
            "set" => param.schedule(Auto::Set(a, b)),
            "linear" => param.schedule(Auto::Linear(a, b)),
            "exp" => param.schedule(Auto::Exp(a, b)),
            "target" => param.schedule(Auto::Target(a, b, c)),
            "cancel" => param.cancel(b),
            _ => {}
        }
        0.0
    })
    .unwrap_or(0.0)
}

fn native_source_config(context: f64, node: f64, buffer: f64, looping: bool, loop_start: f64, loop_end: f64) {
    with_graph(context as u32, |g| {
        if let Some(Kind::Source(src)) = g.nodes.get_mut(&(node as u32)) {
            src.buffer = (buffer >= 0.0).then_some(buffer as u32);
            src.looping = looping;
            src.loop_start = loop_start.max(0.0);
            src.loop_end = loop_end.max(0.0);
        }
    });
}

fn native_start(context: f64, node: f64, when: f64, offset: f64, duration: f64) {
    with_graph(context as u32, |g| {
        let sample_rate = g.sample_rate;
        let start = frames_at(when, sample_rate).max(g.frame);
        match g.nodes.get_mut(&(node as u32)) {
            Some(Kind::Source(src)) => {
                src.clip = src.buffer.and_then(clip_of);
                src.start = Some(start);
                src.offset = offset.max(0.0);
                src.duration = (duration >= 0.0).then(|| (duration * sample_rate).round() as u64);
            }
            Some(Kind::Oscillator(osc)) => osc.start = Some(start),
            _ => {}
        }
    });
}

fn native_stop(context: f64, node: f64, when: f64) {
    with_graph(context as u32, |g| {
        let stop = frames_at(when, g.sample_rate).max(g.frame);
        match g.nodes.get_mut(&(node as u32)) {
            Some(Kind::Source(src)) => src.stop = Some(stop),
            Some(Kind::Oscillator(osc)) => osc.stop = Some(stop),
            _ => {}
        }
    });
}

/// Removes a node from the graph and every connection to or from it. The element releases its
/// gain when playback stops, since nothing else would ever drop it. Sources and oscillators
/// remove themselves when they finish, so JS never releases them.
fn native_node_release(context: f64, node: f64) {
    let node = node as u32;
    with_graph(context as u32, |g| {
        if node != g.destination && g.nodes.remove(&node).is_some() {
            g.edges.retain(|(src, dst)| *src != node && *dst != node);
        }
    });
}

/// Reads a whole local file for an Audio source, at the path as given. fetch's local-asset lookup
/// is confined to the public roots and cannot name an absolute path. audio.js removes this global
/// once it holds the function, so page scripts cannot call it. Returns null when the file cannot
/// be read.
/// shortcut: any readable path is accepted, and a page can tell from the error code whether a file
/// exists (4 when it cannot be read, 3 when it is not audio); the read is synchronous on the JS
/// thread, so a large file blocks until it is read.
fn native_read_file<'js>(ctx: Ctx<'js>, path: String) -> QjsResult<Value<'js>> {
    match std::fs::read(&path) {
        Ok(bytes) => Ok(TypedArray::<u8>::new(ctx, bytes)?.into_value()),
        Err(_) => Ok(Value::new_null(ctx)),
    }
}

fn native_osc_type(context: f64, node: f64, kind: String) {
    let wave = match kind.as_str() {
        "sine" => Wave::Sine,
        "square" => Wave::Square,
        "sawtooth" => Wave::Sawtooth,
        "triangle" => Wave::Triangle,
        _ => return,
    };
    with_graph(context as u32, |g| {
        if let Some(Kind::Oscillator(osc)) = g.nodes.get_mut(&(node as u32)) {
            osc.wave = wave;
        }
    });
}

/// Renders an OfflineAudioContext's full length synchronously and stores the result.
fn native_render_offline(context: f64) -> f64 {
    let rendered = CONTEXTS.with(|contexts| {
        contexts
            .borrow()
            .get(&(context as u32))
            .filter(|c| c.offline)
            .map(|c| (c.graph.clone(), c.length as usize, c.channels, c.sample_rate, c.owner))
    });
    let Some((graph, frames, channels, rate, owner)) = rendered else {
        return 0.0;
    };
    let mut interleaved = vec![0.0f32; frames * channels];
    {
        let mut g = graph.lock().unwrap_or_else(|e| e.into_inner());
        // Re-read buffers so samples written after start() reach this render.
        for kind in g.nodes.values_mut() {
            if let Kind::Source(src) = kind {
                src.clip = src.buffer.and_then(clip_of);
            }
        }
        g.render(&mut interleaved);
    }
    let mut planes = vec![Vec::with_capacity(frames); channels];
    for frame in 0..frames {
        for (c, plane) in planes.iter_mut().enumerate() {
            plane.push(interleaved[frame * channels + c]);
        }
    }
    let id = next_id();
    buffers().insert(id, Stored { owner, clip: Clip { sample_rate: rate, channels: share(planes) } });
    f64::from(id)
}

fn native_buffer_create<'js>(ctx: Ctx<'js>, channels: f64, length: f64, rate: f64) -> f64 {
    let channels = (channels as usize).clamp(1, 32);
    let length = length.max(0.0) as usize;
    let id = next_id();
    // Channels start as one shared zero plane; an upload replaces a channel's Arc, never mutates it.
    let zeros: Arc<[f32]> = vec![0.0; length].into();
    let clip = Clip { sample_rate: rate, channels: vec![zeros; channels] };
    buffers().insert(id, Stored { owner: owner_of(&ctx), clip });
    f64::from(id)
}

fn native_buffer_upload(id: f64, channel: f64, data: TypedArray<'_, f32>) {
    let samples = read_f32(&data);
    if let Some(buffer) = buffers().get_mut(&(id as u32)) {
        if let Some(slot) = buffer.clip.channels.get_mut(channel as usize) {
            *slot = samples.into();
        }
    }
}

fn native_buffer_read<'js>(ctx: Ctx<'js>, id: f64, channel: f64) -> QjsResult<TypedArray<'js, f32>> {
    // Clone the Arc under the lock and copy the samples out after it is released.
    let plane = buffers()
        .get(&(id as u32))
        .and_then(|b| b.clip.channels.get(channel as usize).cloned());
    TypedArray::<f32>::new(ctx, plane.map_or_else(Vec::new, |p| p.to_vec()))
}

fn native_buffer_free(id: f64) {
    buffers().remove(&(id as u32));
}

/// Decodes on a background thread; the result arrives through `drain` as a `decoded` or
/// `decodeError` event tagged with `req`.
fn native_decode<'js>(ctx: Ctx<'js>, bytes: TypedArray<'js, u8>, req: f64, sample_rate: f64) {
    let owner = owner_of(&ctx);
    let data: Vec<u8> = bytes
        .as_raw()
        .map(|raw| unsafe { raw.as_ref() }.to_vec())
        .unwrap_or_default();
    let req = req as u32;
    let queue = DECODE_QUEUE.with(|q| q.clone());
    std::thread::spawn(move || {
        let event = match decode_audio(data, sample_rate) {
            Ok(planes) => Event::Decoded {
                req,
                buffer: next_id(),
                clip: Clip { sample_rate, channels: share(planes) },
            },
            Err(message) => Event::DecodeError { req, message },
        };
        queue.lock().unwrap_or_else(|e| e.into_inner()).push((owner, event));
    });
}

/// Returns the events since the last call: `{type: "ended", node}` for finished sources and
/// oscillators, and `{type: "decoded"|"decodeError", req, ...}` for decode results.
fn native_drain<'js>(ctx: Ctx<'js>) -> QjsResult<Array<'js>> {
    let owner = owner_of(&ctx);
    let mut events: Vec<Event> = Vec::new();
    CONTEXTS.with(|contexts| {
        for context in contexts.borrow().values().filter(|c| c.owner == owner) {
            let mut graph = context.graph.lock().unwrap_or_else(|e| e.into_inner());
            events.extend(graph.ended.drain(..).map(Event::Ended));
        }
    });
    let shared = DECODE_QUEUE.with(|q| q.clone());
    {
        let mut queue = shared.lock().unwrap_or_else(|e| e.into_inner());
        let (mine, others): (Vec<_>, Vec<_>) =
            std::mem::take(&mut *queue).into_iter().partition(|(o, _)| *o == owner);
        *queue = others;
        events.extend(mine.into_iter().map(|(_, event)| event));
    }
    let array = Array::new(ctx.clone())?;
    for (index, event) in events.into_iter().enumerate() {
        let object = Object::new(ctx.clone())?;
        match event {
            Event::Ended(node) => {
                object.set("type", "ended")?;
                object.set("node", f64::from(node))?;
            }
            Event::Decoded { req, buffer, clip } => {
                let channels = clip.channels.len();
                let length = clip.channels.first().map_or(0, |p| p.len());
                let rate = clip.sample_rate;
                buffers().insert(buffer, Stored { owner, clip });
                object.set("type", "decoded")?;
                object.set("req", f64::from(req))?;
                object.set("buffer", f64::from(buffer))?;
                object.set("channels", channels as f64)?;
                object.set("length", length as f64)?;
                object.set("rate", rate)?;
            }
            Event::DecodeError { req, message } => {
                object.set("type", "decodeError")?;
                object.set("req", f64::from(req))?;
                object.set("message", message)?;
            }
        }
        array.set(index, object)?;
    }
    Ok(array)
}

/// Buffers the calling engine owns, for checking that collected buffers are freed.
#[cfg(test)]
fn native_live_buffers<'js>(ctx: Ctx<'js>) -> f64 {
    let owner = owner_of(&ctx);
    buffers().values().filter(|s| s.owner == owner).count() as f64
}

/// Nodes in the graphs the calling engine owns (destination included), for checking that
/// released and finished nodes leave the graph.
#[cfg(test)]
fn native_node_count<'js>(ctx: Ctx<'js>) -> f64 {
    let owner = owner_of(&ctx);
    let graphs: Vec<Arc<Mutex<Graph>>> = CONTEXTS.with(|contexts| {
        contexts.borrow().values().filter(|c| c.owner == owner).map(|c| c.graph.clone()).collect()
    });
    graphs
        .iter()
        .map(|graph| graph.lock().unwrap_or_else(|e| e.into_inner()).nodes.len())
        .sum::<usize>() as f64
}

pub fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    ctx.store_userdata(Owner(next_id()))
        .map_err(|_| "audio owner could not be stored".to_string())?;
    let globals = ctx.globals();
    let reg = |name: &str, f: rquickjs::Result<Function<'js>>| -> Result<(), String> {
        let func = f.map_err(|e| format_error(ctx, e))?;
        globals.set(name, func).map_err(|e| format_error(ctx, e))
    };
    reg("__ract_audio_context_create", Function::new(ctx.clone(), native_context_create))?;
    reg("__ract_audio_set_running", Function::new(ctx.clone(), native_set_running))?;
    reg("__ract_audio_close", Function::new(ctx.clone(), native_close))?;
    reg("__ract_audio_context_time", Function::new(ctx.clone(), native_context_time))?;
    reg("__ract_audio_node_create", Function::new(ctx.clone(), native_node_create))?;
    reg("__ract_audio_connect", Function::new(ctx.clone(), native_connect))?;
    reg("__ract_audio_disconnect", Function::new(ctx.clone(), native_disconnect))?;
    reg("__ract_audio_param", Function::new(ctx.clone(), native_param))?;
    reg("__ract_audio_source_config", Function::new(ctx.clone(), native_source_config))?;
    reg("__ract_audio_start", Function::new(ctx.clone(), native_start))?;
    reg("__ract_audio_stop", Function::new(ctx.clone(), native_stop))?;
    reg("__ract_audio_osc_type", Function::new(ctx.clone(), native_osc_type))?;
    reg("__ract_audio_render_offline", Function::new(ctx.clone(), native_render_offline))?;
    reg("__ract_audio_buffer_create", Function::new(ctx.clone(), native_buffer_create))?;
    reg("__ract_audio_buffer_upload", Function::new(ctx.clone(), native_buffer_upload))?;
    reg("__ract_audio_buffer_read", Function::new(ctx.clone(), native_buffer_read))?;
    reg("__ract_audio_buffer_free", Function::new(ctx.clone(), native_buffer_free))?;
    reg("__ract_audio_decode", Function::new(ctx.clone(), native_decode))?;
    reg("__ract_audio_drain", Function::new(ctx.clone(), native_drain))?;
    reg("__ract_audio_node_release", Function::new(ctx.clone(), native_node_release))?;
    reg("__ract_audio_read_file", Function::new(ctx.clone(), native_read_file))?;
    #[cfg(test)]
    reg("__ract_audio_live_buffers", Function::new(ctx.clone(), native_live_buffers))?;
    #[cfg(test)]
    reg("__ract_audio_node_count", Function::new(ctx.clone(), native_node_count))?;

    ctx.eval::<(), _>(include_str!("audio.js"))
        .map_err(|e| format!("Failed to load audio.js: {}", format_error(ctx, e)))
}

/// Opens the default output device directly, waits until its callback has pulled more than
/// `frames_wanted` frames and reports how many it pulled. A device takes from tens to hundreds of
/// milliseconds to start on a loaded machine, so the wait ends on the frames, not on a fixed time;
/// a callback that stays silent gives up after 10 s. Returns None when the machine has no usable f32
/// output device.
#[cfg(test)]
pub(crate) fn device_stream_pulls_for_test(frames_wanted: u64) -> Option<u64> {
    let config = device_config(None)?;
    let graph = Arc::new(Mutex::new(Graph::new(f64::from(config.sample_rate()), 2)));
    let Some(stream) = build_stream(graph.clone(), Arc::new(AtomicBool::new(true)), config) else {
        // A device that enumerates but refuses an f32 stream (RDP, exclusive mode) is an
        // environment limit, so the test skips rather than fails.
        eprintln!("[ract:audio] device test skipped: default output device did not start a stream");
        return None;
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let frames = loop {
        let frames = graph.lock().unwrap_or_else(|e| e.into_inner()).frame;
        if frames > frames_wanted || Instant::now() >= deadline {
            break frames;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    drop(stream);
    Some(frames)
}

#[cfg(test)]
thread_local! {
    static MANUAL_CLOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Realtime contexts created on this thread from now on get no device and no driver: their audio
/// advances only in `advance_manual_clock_for_test`, so a test sees the playhead where it put it,
/// however late the machine runs the test.
#[cfg(test)]
pub(crate) fn use_manual_clock_for_test() {
    MANUAL_CLOCK.set(true);
}

/// Renders `frames` on each running realtime context of this thread's manual clock. Does nothing on
/// a thread that did not ask for the manual clock.
#[cfg(test)]
pub(crate) fn advance_manual_clock_for_test(frames: usize) {
    if !MANUAL_CLOCK.get() {
        return;
    }
    let graphs: Vec<Arc<Mutex<Graph>>> = CONTEXTS.with(|contexts| {
        let realtime = |c: &&Context| !c.offline && c.running.load(Ordering::Relaxed);
        contexts.borrow().values().filter(realtime).map(|c| c.graph.clone()).collect()
    });
    let mut scratch = vec![0.0f32; frames * 2];
    for graph in graphs {
        graph.lock().unwrap_or_else(|e| e.into_inner()).render(&mut scratch);
    }
}

/// Realtime contexts registered on this thread, for checking engine teardown.
#[cfg(test)]
pub(crate) fn live_contexts_for_test() -> usize {
    CONTEXTS.with(|contexts| contexts.borrow().len())
}

/// Runs a realtime graph on the clock driver (no device) for `ticks` ticks of `step` seconds each,
/// on a clock the test controls, and reports how many frames it processed. Used by the lib.rs test
/// so the fallback path runs even on machines that have an audio device.
#[cfg(test)]
pub(crate) fn clock_driver_frames_for_test(ticks: u32, step: f64) -> u64 {
    let graph = Arc::new(Mutex::new(Graph::new(44_100.0, 2)));
    let running = Arc::new(AtomicBool::new(true));
    let alive = Arc::new(AtomicBool::new(true));
    let stop = alive.clone();
    let mut left = ticks;
    let driver = spawn_driver(graph.clone(), running, alive, None, move || {
        left -= 1;
        if left == 0 {
            stop.store(false, Ordering::Relaxed);
        }
        step
    });
    driver.join().expect("the clock driver panicked");
    let frames = graph.lock().unwrap_or_else(|e| e.into_inner()).frame;
    frames
}

/// Seconds the real clock of the driver reports for its first two ticks.
#[cfg(test)]
pub(crate) fn wall_clock_ticks_for_test() -> [f64; 2] {
    let mut tick = wall_clock();
    [tick(), tick()]
}
