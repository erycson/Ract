// Web Audio API subset. JS objects are handles: every node, scheduled event and sample lives in
// the Rust graph in audio.rs and is addressed by numeric id.
//
// shortcut: absent (not implemented): AnalyserNode, DynamicsCompressorNode, BiquadFilterNode,
// DelayNode, PannerNode, StereoPannerNode, ConvolverNode, WaveShaperNode, ChannelSplitterNode,
// ChannelMergerNode, ConstantSourceNode, MediaElementAudioSourceNode,
// MediaStreamAudioDestinationNode, AudioWorklet, ScriptProcessorNode, PeriodicWave,
// AudioListener, BaseAudioContext, AudioScheduledSourceNode, OfflineAudioContext.suspend(),
// AudioContext.getOutputTimestamp, setSinkId, and the createX factories not listed above.
// shortcut: AudioParam.setValueCurveAtTime and cancelAndHoldAtTime are absent; connect() to an
// AudioParam throws TypeError; AudioBufferSourceNode.detune is absent.
// shortcut: channelCount, channelCountMode and channelInterpretation are absent on every node
// except AudioDestinationNode.channelCount, which is read-only.
// shortcut: OscillatorNode type "custom" and setPeriodicWave are absent.
// shortcut: latencyHint is accepted and ignored; baseLatency is one 128-frame quantum and does
// not include device buffering.
// shortcut: sample data is copied into Rust when start() runs, and for OfflineAudioContext again
// before startRendering(). A realtime source plays the samples it had when start() ran.
// shortcut: decodeAudioData supports mp3, ogg/vorbis, wav, flac, aac and isomp4 through
// symphonia; Opus is not supported and rejects with EncodingError.
// shortcut: non-source nodes stay in the Rust graph until the context closes; finished sources
// are removed when they end.
// shortcut: OfflineAudioContext renders synchronously on the JS thread inside startRendering().
// shortcut: negative playbackRate is not reversed in Rust; see audio.rs.

(function () {
  "use strict";

  const native = {
    contextCreate: globalThis.__ract_audio_context_create,
    setRunning: globalThis.__ract_audio_set_running,
    close: globalThis.__ract_audio_close,
    contextTime: globalThis.__ract_audio_context_time,
    nodeCreate: globalThis.__ract_audio_node_create,
    connect: globalThis.__ract_audio_connect,
    disconnect: globalThis.__ract_audio_disconnect,
    param: globalThis.__ract_audio_param,
    sourceConfig: globalThis.__ract_audio_source_config,
    start: globalThis.__ract_audio_start,
    stop: globalThis.__ract_audio_stop,
    oscType: globalThis.__ract_audio_osc_type,
    renderOffline: globalThis.__ract_audio_render_offline,
    bufferCreate: globalThis.__ract_audio_buffer_create,
    bufferUpload: globalThis.__ract_audio_buffer_upload,
    bufferRead: globalThis.__ract_audio_buffer_read,
    bufferFree: globalThis.__ract_audio_buffer_free,
    decode: globalThis.__ract_audio_decode,
    drain: globalThis.__ract_audio_drain,
  };

  // Loaded before runtime.js, so DOMException is looked up when an error is made, not here.
  function domError(name, message) {
    const Ctor = globalThis.DOMException;
    if (typeof Ctor === "function") {
      try {
        return new Ctor(message, name);
      } catch (_) {
        // fall through to a plain Error carrying the same name
      }
    }
    const error = new Error(message);
    error.name = name;
    return error;
  }

  function reportError(error) {
    if (typeof console !== "undefined" && console.error) console.error(error);
  }

  const kCreate = Symbol("audio-create");

  function requireNumber(value, name) {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      throw new TypeError(name + " must be a finite number");
    }
    return value;
  }

  function requireNonNegative(value, name) {
    const number = requireNumber(value, name);
    if (number < 0) throw new RangeError(name + " must not be negative");
    return number;
  }

  function checkRate(rate) {
    if (typeof rate !== "number" || !(rate >= 3000 && rate <= 768000)) {
      throw domError("NotSupportedError", "sampleRate is outside the supported range");
    }
    return rate;
  }

  // shortcut: buffers and offline renders are capped at 2^27 frames (about 46 minutes at 48 kHz)
  // so a bad length cannot exhaust memory in Rust; upgrade: size the cap from available memory.
  const MAX_FRAMES = 2 ** 27;

  function checkFrames(length) {
    if (!Number.isInteger(length) || length < 1 || length > MAX_FRAMES) {
      throw domError("NotSupportedError", "length must be a positive integer up to 2^27 frames");
    }
    return length;
  }

  function requireContext(context) {
    if (!(context instanceof ContextBase)) throw new TypeError("context must be an audio context");
  }

  // Minimal event target: `onX` handlers run first, then addEventListener listeners.
  class EventSource {
    addEventListener(type, listener) {
      if (typeof listener !== "function") return;
      if (!this._listeners) this._listeners = new Map();
      let set = this._listeners.get(type);
      if (!set) {
        set = new Set();
        this._listeners.set(type, set);
      }
      set.add(listener);
    }

    removeEventListener(type, listener) {
      const set = this._listeners && this._listeners.get(type);
      if (set) set.delete(listener);
    }

    _dispatch(type, fields) {
      const event = Object.assign({ type, target: this, currentTarget: this }, fields);
      const handler = this["on" + type];
      if (typeof handler === "function") handler.call(this, event);
      const set = this._listeners && this._listeners.get(type);
      if (set) {
        for (const listener of [...set]) listener.call(this, event);
      }
    }
  }

  // ---- AudioBuffer ----------------------------------------------------------------------------

  const bufferRegistry = typeof FinalizationRegistry === "function"
    ? new FinalizationRegistry(native.bufferFree)
    : null;

  function initBuffer(buffer, id, arrays, rate) {
    buffer._id = id;
    buffer._channels = arrays;
    buffer._rate = rate;
    if (bufferRegistry) bufferRegistry.register(buffer, id);
  }

  // Wraps a buffer created in Rust (decode or offline render), copying its samples out.
  function adoptBuffer(id, channels, rate) {
    const arrays = [];
    for (let c = 0; c < channels; c++) arrays.push(native.bufferRead(id, c));
    const buffer = Object.create(AudioBuffer.prototype);
    initBuffer(buffer, id, arrays, rate);
    return buffer;
  }

  function flushBuffer(buffer) {
    for (let c = 0; c < buffer._channels.length; c++) {
      native.bufferUpload(buffer._id, c, buffer._channels[c]);
    }
  }

  function checkChannel(buffer, channel) {
    if (!Number.isInteger(channel) || channel < 0 || channel >= buffer._channels.length) {
      throw domError("IndexSizeError", "channel index is out of range");
    }
    return channel;
  }

  function checkOffset(offset) {
    if (!Number.isInteger(offset) || offset < 0) {
      throw domError("IndexSizeError", "start offset must be a non-negative integer");
    }
    return offset;
  }

  class AudioBuffer {
    constructor(options) {
      if (options === null || typeof options !== "object") {
        throw new TypeError("AudioBuffer requires an options object");
      }
      const channels = options.numberOfChannels === undefined ? 1 : options.numberOfChannels;
      const length = options.length;
      const rate = checkRate(options.sampleRate);
      if (!Number.isInteger(channels) || channels < 1 || channels > 32) {
        throw domError("NotSupportedError", "numberOfChannels must be between 1 and 32");
      }
      checkFrames(length);
      const id = native.bufferCreate(channels, length, rate);
      const arrays = [];
      for (let c = 0; c < channels; c++) arrays.push(new Float32Array(length));
      initBuffer(this, id, arrays, rate);
    }

    get sampleRate() {
      return this._rate;
    }

    get length() {
      return this._channels[0].length;
    }

    get duration() {
      return this._channels[0].length / this._rate;
    }

    get numberOfChannels() {
      return this._channels.length;
    }

    getChannelData(channel) {
      return this._channels[checkChannel(this, channel)];
    }

    copyFromChannel(destination, channelNumber, startInChannel = 0) {
      if (!(destination instanceof Float32Array)) throw new TypeError("destination must be a Float32Array");
      const source = this._channels[checkChannel(this, channelNumber)];
      const start = checkOffset(startInChannel);
      for (let i = 0; i < destination.length && start + i < source.length; i++) {
        destination[i] = source[start + i];
      }
    }

    copyToChannel(source, channelNumber, startInChannel = 0) {
      if (!(source instanceof Float32Array)) throw new TypeError("source must be a Float32Array");
      const target = this._channels[checkChannel(this, channelNumber)];
      const start = checkOffset(startInChannel);
      for (let i = 0; i < source.length && start + i < target.length; i++) {
        target[start + i] = source[i];
      }
    }
  }

  // ---- AudioParam -----------------------------------------------------------------------------

  class AudioParam {
    constructor(token, node, name, defaultValue) {
      if (token !== kCreate) throw new TypeError("Illegal constructor");
      this._node = node;
      this._name = name;
      this._default = defaultValue;
    }

    get defaultValue() {
      return this._default;
    }

    get value() {
      return this._op("get", 0, this._node._c.currentTime, 0);
    }

    set value(value) {
      this._op("value", requireNumber(value, "value"), 0, 0);
    }

    setValueAtTime(value, startTime) {
      this._op("set", requireNumber(value, "value"), Math.max(0, requireNumber(startTime, "startTime")), 0);
      return this;
    }

    linearRampToValueAtTime(value, endTime) {
      this._op("linear", requireNumber(value, "value"), Math.max(0, requireNumber(endTime, "endTime")), 0);
      return this;
    }

    exponentialRampToValueAtTime(value, endTime) {
      this._op("exp", requireNumber(value, "value"), Math.max(0, requireNumber(endTime, "endTime")), 0);
      return this;
    }

    setTargetAtTime(target, startTime, timeConstant) {
      const tau = requireNumber(timeConstant, "timeConstant");
      if (tau < 0) throw new RangeError("timeConstant must not be negative");
      this._op(
        "target",
        requireNumber(target, "target"),
        Math.max(0, requireNumber(startTime, "startTime")),
        tau,
      );
      return this;
    }

    cancelScheduledValues(cancelTime) {
      this._op("cancel", 0, Math.max(0, requireNumber(cancelTime, "cancelTime")), 0);
      return this;
    }

    _op(op, a, b, c) {
      return native.param(this._node._ctxId, this._node._id, this._name, op, a, b, c);
    }
  }

  // ---- AudioNode ------------------------------------------------------------------------------

  class AudioNode extends EventSource {
    constructor(context, id, inputs, outputs) {
      super();
      this._c = context;
      this._ctxId = context._id;
      this._id = id;
      this._in = inputs;
      this._out = outputs;
    }

    get context() {
      return this._c;
    }

    get numberOfInputs() {
      return this._in;
    }

    get numberOfOutputs() {
      return this._out;
    }

    connect(destination) {
      if (!(destination instanceof AudioNode)) throw new TypeError("connect() requires an AudioNode");
      if (destination._c !== this._c) {
        throw domError("InvalidAccessError", "nodes belong to different audio contexts");
      }
      if (this._out === 0 || destination._in === 0) {
        throw domError("InvalidAccessError", "node has no output or input to connect");
      }
      native.connect(this._ctxId, this._id, destination._id);
      return destination;
    }

    disconnect(destination) {
      if (destination === undefined) {
        native.disconnect(this._ctxId, this._id, -1);
        return;
      }
      if (!(destination instanceof AudioNode)) throw new TypeError("disconnect() requires an AudioNode");
      if (!native.disconnect(this._ctxId, this._id, destination._id)) {
        throw domError("InvalidAccessError", "nodes are not connected");
      }
    }
  }

  class AudioDestinationNode extends AudioNode {
    constructor(token, context, id, channels) {
      if (token !== kCreate) throw new TypeError("Illegal constructor");
      super(context, id, 1, 0);
      this._channels = channels;
    }

    get channelCount() {
      return this._channels;
    }

    get maxChannelCount() {
      return this._channels;
    }
  }

  class GainNode extends AudioNode {
    constructor(context, options) {
      requireContext(context);
      const id = native.nodeCreate(context._id, "gain");
      super(context, id, 1, 1);
      this._gain = new AudioParam(kCreate, this, "gain", 1);
      if (options && options.gain !== undefined) this._gain.value = options.gain;
    }

    get gain() {
      return this._gain;
    }
  }

  const liveNodes = new Map();
  const activeNodes = new Set();

  class AudioBufferSourceNode extends AudioNode {
    constructor(context, options) {
      requireContext(context);
      const id = native.nodeCreate(context._id, "source");
      super(context, id, 0, 1);
      // Offline contexts re-upload their sources' buffers before rendering; see startRendering.
      if (context._sources) context._sources.push(this);
      this._buffer = null;
      this._loop = false;
      this._loopStart = 0;
      this._loopEnd = 0;
      this._started = false;
      this._playbackRate = new AudioParam(kCreate, this, "playbackRate", 1);
      if (options) {
        if (options.buffer !== undefined && options.buffer !== null) this.buffer = options.buffer;
        if (options.loop !== undefined) this.loop = options.loop;
        if (options.loopStart !== undefined) this.loopStart = options.loopStart;
        if (options.loopEnd !== undefined) this.loopEnd = options.loopEnd;
        if (options.playbackRate !== undefined) this._playbackRate.value = options.playbackRate;
      }
    }

    get buffer() {
      return this._buffer;
    }

    set buffer(value) {
      if (value !== null && !(value instanceof AudioBuffer)) throw new TypeError("buffer must be an AudioBuffer or null");
      this._buffer = value;
      this._sync();
    }

    get loop() {
      return this._loop;
    }

    set loop(value) {
      this._loop = Boolean(value);
      this._sync();
    }

    get loopStart() {
      return this._loopStart;
    }

    set loopStart(value) {
      this._loopStart = requireNonNegative(value, "loopStart");
      this._sync();
    }

    get loopEnd() {
      return this._loopEnd;
    }

    set loopEnd(value) {
      this._loopEnd = requireNonNegative(value, "loopEnd");
      this._sync();
    }

    get playbackRate() {
      return this._playbackRate;
    }

    start(when = 0, offset = 0, duration) {
      if (this._started) throw domError("InvalidStateError", "start() has already been called");
      const at = requireNonNegative(when, "when");
      const into = requireNonNegative(offset, "offset");
      const length = duration === undefined ? -1 : requireNonNegative(duration, "duration");
      this._started = true;
      if (this._buffer) flushBuffer(this._buffer);
      this._sync();
      native.start(this._ctxId, this._id, at, into, length);
      liveNodes.set(this._id, this);
      activeNodes.add(this);
      ensurePump();
    }

    stop(when = 0) {
      if (!this._started) throw domError("InvalidStateError", "stop() called before start()");
      native.stop(this._ctxId, this._id, requireNonNegative(when, "when"));
    }

    _sync() {
      native.sourceConfig(
        this._ctxId,
        this._id,
        this._buffer ? this._buffer._id : -1,
        this._loop,
        this._loopStart,
        this._loopEnd,
      );
    }
  }

  const OSC_TYPES = ["sine", "square", "sawtooth", "triangle"];

  class OscillatorNode extends AudioNode {
    constructor(context, options) {
      requireContext(context);
      const id = native.nodeCreate(context._id, "oscillator");
      super(context, id, 0, 1);
      this._type = "sine";
      this._started = false;
      this._frequency = new AudioParam(kCreate, this, "frequency", 440);
      this._detune = new AudioParam(kCreate, this, "detune", 0);
      if (options) {
        if (options.type !== undefined) this.type = options.type;
        if (options.frequency !== undefined) this._frequency.value = options.frequency;
        if (options.detune !== undefined) this._detune.value = options.detune;
      }
    }

    get type() {
      return this._type;
    }

    set type(value) {
      if (!OSC_TYPES.includes(value)) throw new TypeError("Invalid OscillatorType: " + value);
      this._type = value;
      native.oscType(this._ctxId, this._id, value);
    }

    get frequency() {
      return this._frequency;
    }

    get detune() {
      return this._detune;
    }

    start(when = 0) {
      if (this._started) throw domError("InvalidStateError", "start() has already been called");
      const at = requireNonNegative(when, "when");
      this._started = true;
      native.start(this._ctxId, this._id, at, 0, -1);
      liveNodes.set(this._id, this);
      activeNodes.add(this);
      ensurePump();
    }

    stop(when = 0) {
      if (!this._started) throw domError("InvalidStateError", "stop() called before start()");
      native.stop(this._ctxId, this._id, requireNonNegative(when, "when"));
    }
  }

  // ---- Contexts -------------------------------------------------------------------------------

  let nextRequest = 1;
  const pendingDecodes = new Map();

  class ContextBase extends EventSource {
    constructor(info) {
      super();
      this._id = info.id;
      this._rate = info.sampleRate;
      this._channelCount = info.channels;
      this._state = "suspended";
      this._destinationNode = new AudioDestinationNode(kCreate, this, info.destination, info.channels);
    }

    get sampleRate() {
      return this._rate;
    }

    get currentTime() {
      return native.contextTime(this._id);
    }

    get state() {
      return this._state;
    }

    get destination() {
      return this._destinationNode;
    }

    createGain() {
      return new GainNode(this);
    }

    createBufferSource() {
      return new AudioBufferSourceNode(this);
    }

    createOscillator() {
      return new OscillatorNode(this);
    }

    createBuffer(numberOfChannels, length, sampleRate) {
      return new AudioBuffer({ numberOfChannels, length, sampleRate });
    }

    decodeAudioData(audioData, successCallback, errorCallback) {
      const promise = new Promise((resolve, reject) => {
        if (!(audioData instanceof ArrayBuffer)) {
          reject(new TypeError("decodeAudioData requires an ArrayBuffer"));
          return;
        }
        const req = nextRequest++;
        pendingDecodes.set(req, {
          resolve,
          reject,
          success: successCallback,
          error: errorCallback,
        });
        native.decode(new Uint8Array(audioData), req, this._rate);
        ensurePump();
      });
      if (typeof errorCallback === "function") promise.catch(() => {});
      return promise;
    }
  }

  class AudioContext extends ContextBase {
    constructor(options) {
      const settings = options === undefined ? {} : options;
      if (settings === null || typeof settings !== "object") {
        throw new TypeError("AudioContext options must be an object");
      }
      const requested = settings.sampleRate;
      if (requested !== undefined) checkRate(requested);
      const info = native.contextCreate("realtime", requested === undefined ? 0 : requested, 2, 0);
      super(info);
      this._state = "running";
    }

    get baseLatency() {
      return 128 / this._rate;
    }

    resume() {
      if (this._state === "closed") {
        return Promise.reject(domError("InvalidStateError", "AudioContext is closed"));
      }
      native.setRunning(this._id, true);
      return this._setState("running");
    }

    suspend() {
      if (this._state === "closed") {
        return Promise.reject(domError("InvalidStateError", "AudioContext is closed"));
      }
      native.setRunning(this._id, false);
      return this._setState("suspended");
    }

    close() {
      if (this._state === "closed") {
        return Promise.reject(domError("InvalidStateError", "AudioContext is already closed"));
      }
      native.close(this._id);
      for (const node of [...activeNodes]) {
        if (node._c === this) {
          activeNodes.delete(node);
          liveNodes.delete(node._id);
        }
      }
      return this._setState("closed");
    }

    _setState(state) {
      if (this._state !== state) {
        this._state = state;
        Promise.resolve().then(() => this._dispatch("statechange", {}));
      }
      return Promise.resolve();
    }
  }

  class OfflineAudioContext extends ContextBase {
    constructor(numberOfChannels, length, sampleRate) {
      const settings = numberOfChannels !== null && typeof numberOfChannels === "object"
        ? numberOfChannels
        : { numberOfChannels, length, sampleRate };
      const channels = settings.numberOfChannels;
      const frames = settings.length;
      const rate = checkRate(settings.sampleRate);
      if (!Number.isInteger(channels) || channels < 1 || channels > 32) {
        throw domError("NotSupportedError", "numberOfChannels must be between 1 and 32");
      }
      checkFrames(frames);
      const info = native.contextCreate("offline", rate, channels, frames);
      super(info);
      this._length = frames;
      this._rendered = false;
      this._sources = [];
    }

    get length() {
      return this._length;
    }

    startRendering() {
      if (this._rendered) {
        return Promise.reject(domError("InvalidStateError", "startRendering() was already called"));
      }
      this._rendered = true;
      this._state = "running";
      for (const source of this._sources) {
        if (source._buffer) flushBuffer(source._buffer);
      }
      const id = native.renderOffline(this._id);
      const buffer = adoptBuffer(id, this._channelCount, this._rate);
      return new Promise((resolve) => {
        // Ended events and the complete event are delivered in a microtask, so a handler set
        // right after startRendering() still sees them.
        Promise.resolve().then(() => {
          drainEvents();
          this._state = "closed";
          this._dispatch("complete", { renderedBuffer: buffer });
          resolve(buffer);
        });
      });
    }
  }

  // ---- Pump: delivers ended events and decode results on the JS thread ------------------------

  function settleDecode(event) {
    const pending = pendingDecodes.get(event.req);
    if (!pending) return;
    pendingDecodes.delete(event.req);
    if (event.type === "decoded") {
      const buffer = adoptBuffer(event.buffer, event.channels, event.rate);
      if (typeof pending.success === "function") pending.success(buffer);
      pending.resolve(buffer);
    } else {
      const error = domError("EncodingError", event.message || "Unable to decode audio data");
      if (typeof pending.error === "function") pending.error(error);
      pending.reject(error);
    }
  }

  function dispatchNative(event) {
    if (event.type === "ended") {
      const node = liveNodes.get(event.node);
      if (!node) return;
      liveNodes.delete(event.node);
      activeNodes.delete(node);
      node._dispatch("ended", {});
    } else {
      settleDecode(event);
    }
  }

  function drainEvents() {
    for (const event of native.drain()) {
      try {
        dispatchNative(event);
      } catch (error) {
        reportError(error);
      }
    }
  }

  let pumpTimer = null;

  function pump() {
    drainEvents();
    if (activeNodes.size === 0 && pendingDecodes.size === 0 && pumpTimer !== null) {
      clearInterval(pumpTimer);
      pumpTimer = null;
    }
  }

  function ensurePump() {
    if (pumpTimer === null) pumpTimer = setInterval(pump, 10);
  }

  // ---- HTMLAudioElement: `new Audio(src)` -----------------------------------------------------
  //
  // The element fetches its source, decodes it with decodeAudioData, and plays it as a buffer
  // source into one GainNode. Its playhead is tracked on the context clock.
  // shortcut: the whole file is fetched and decoded before readyState leaves 0. There is no
  // streaming decode, so the readyState steps 1 to 4 fire back to back after the decode,
  // buffered/seekable/played are absent, and preload "metadata" also loads the whole file.
  // shortcut: data: and blob: sources are not fetched by this runtime, so they fail with code 4.
  // shortcut: a negative playbackRate is not reversed by the engine (see audio.rs); playback
  // stops at the start of the buffer.
  // shortcut: each element that plays keeps one GainNode in the Rust graph until the shared
  // context closes. It is disconnected while idle, so it costs no CPU, but it is never freed.
  // shortcut: media events are queued with setTimeout(0), not the media task source; error is a
  // plain {code, message} object, not a MediaError. autoplay, controls, crossOrigin, <source>
  // children, setSinkId and captureStream are absent.

  const NETWORK_EMPTY = 0;
  const NETWORK_IDLE = 1;
  const NETWORK_LOADING = 2;
  const NETWORK_NO_SOURCE = 3;
  const MEDIA_ERR_NETWORK = 2;
  const MEDIA_ERR_DECODE = 3;
  const MEDIA_ERR_SRC_NOT_SUPPORTED = 4;
  const TIMEUPDATE_MS = 250;

  // One realtime context serves every element. It is created on the first load or play, so an
  // element that is never played, and canPlayType, create nothing.
  let mediaContext = null;
  function sharedMediaContext() {
    if (mediaContext === null) mediaContext = new AudioContext();
    return mediaContext;
  }

  // Load steps and events run as queued tasks, so a handler attached just after a call still sees them.
  function queueTask(task) {
    globalThis.setTimeout(() => {
      try {
        task();
      } catch (error) {
        reportError(error);
      }
    }, 0);
  }

  function queueMediaEvent(element, type) {
    queueTask(() => element._dispatch(type, {}));
  }

  // Starts a source like AudioBufferSourceNode.start(), minus the upload start() makes of the
  // buffer's samples. The element never writes its buffer, so that upload only copies data again.
  function startSourceNow(source, offset) {
    source._started = true;
    native.start(source._ctxId, source._id, 0, offset, -1);
    liveNodes.set(source._id, source);
    activeNodes.add(source);
    ensurePump();
  }

  function resolveMediaUrl(src) {
    try {
      return new URL(src, globalThis.location?.href || "http://localhost/").href;
    } catch (_) {
      return src;
    }
  }

  // Starts the automatic load on a microtask, so a preload set right after construction applies.
  function scheduleAutoLoad(element) {
    const token = element._loadToken;
    Promise.resolve().then(() => {
      if (token === element._loadToken && element._preload !== "none") element._startLoad();
    });
  }

  // opus is never supported; vorbis is supported only inside ogg.
  function mediaCanPlayType(type) {
    const parts = String(type).split(";").map((part) => part.trim().toLowerCase());
    const codecPart = parts.find((part) => part.startsWith("codecs="));
    const codecs = codecPart === undefined ? null : codecPart.slice(7).replace(/["'\s]/g, "");
    if (codecs !== null && codecs.includes("opus")) return "";
    switch (parts[0]) {
      case "audio/ogg":
        return codecs === null || codecs === "vorbis" ? "maybe" : "";
      case "audio/mpeg":
      case "audio/wav":
      case "audio/wave":
      case "audio/x-wav":
      case "audio/flac":
      case "audio/mp4":
      case "audio/aac":
        return "probably";
      default:
        return "";
    }
  }

  class Audio extends EventSource {
    constructor(src) {
      super();
      this._src = "";
      this._currentSrc = "";
      this._preload = "auto";
      this._networkState = NETWORK_EMPTY;
      this._readyState = 0;
      this._buffer = null;
      this._duration = NaN;
      this._paused = true;
      this._ended = false;
      this._loop = false;
      this._volume = 1;
      this._muted = false;
      this._playbackRate = 1;
      // Media time at the last anchor (the start position before the source loads), and the
      // context time of that anchor.
      this._offset = 0;
      this._anchor = 0;
      this._source = null;
      this._gain = null;
      this._error = null;
      this._loading = false;
      this._loadToken = 0;
      this._waiters = [];
      this._timer = null;
      if (src !== undefined) this.src = src;
    }

    get src() {
      return this._src;
    }

    set src(value) {
      this._resetLoad();
      this._src = String(value);
      if (this._src === "") return;
      this._currentSrc = resolveMediaUrl(this._src);
      this._networkState = NETWORK_IDLE;
      scheduleAutoLoad(this);
    }

    get currentSrc() {
      return this._currentSrc;
    }

    get preload() {
      return this._preload;
    }

    set preload(value) {
      const text = String(value);
      this._preload = text === "none" || text === "metadata" ? text : "auto";
    }

    get networkState() {
      return this._networkState;
    }

    get readyState() {
      return this._readyState;
    }

    get duration() {
      return this._duration;
    }

    get paused() {
      return this._paused;
    }

    get ended() {
      return this._ended;
    }

    get error() {
      return this._error;
    }

    get currentTime() {
      return this._buffer === null ? this._offset : this._position();
    }

    set currentTime(value) {
      const at = requireNumber(value, "currentTime");
      if (this._buffer === null) {
        this._offset = Math.max(0, at);
        return;
      }
      this._seek(Math.min(Math.max(at, 0), this._duration));
    }

    get loop() {
      return this._loop;
    }

    set loop(value) {
      this._loop = Boolean(value);
      if (this._source !== null) this._source.loop = this._loop;
    }

    get volume() {
      return this._volume;
    }

    set volume(value) {
      const next = requireNumber(value, "volume");
      if (next < 0 || next > 1) throw domError("IndexSizeError", "volume must be between 0 and 1");
      if (next === this._volume) return;
      this._volume = next;
      this._applyGain();
      queueMediaEvent(this, "volumechange");
    }

    get muted() {
      return this._muted;
    }

    set muted(value) {
      const next = Boolean(value);
      if (next === this._muted) return;
      this._muted = next;
      this._applyGain();
      queueMediaEvent(this, "volumechange");
    }

    get playbackRate() {
      return this._playbackRate;
    }

    set playbackRate(value) {
      const next = requireNumber(value, "playbackRate");
      if (next === this._playbackRate) return;
      if (this._source !== null) {
        // Re-anchor so the playhead keeps its place while the rate changes.
        this._offset = this._position();
        this._anchor = mediaContext.currentTime;
        this._source.playbackRate.value = next;
      }
      this._playbackRate = next;
      queueMediaEvent(this, "ratechange");
    }

    load() {
      this._resetLoad();
      if (this._src === "") return;
      this._currentSrc = resolveMediaUrl(this._src);
      this._startLoad();
    }

    canPlayType(type) {
      return mediaCanPlayType(type);
    }

    play() {
      if (this._src === "" || this._networkState === NETWORK_NO_SOURCE) {
        return Promise.reject(domError("NotSupportedError", "The element has no supported sources."));
      }
      return new Promise((resolve, reject) => {
        this._waiters.push({ resolve, reject });
        if (this._paused) {
          this._paused = false;
          if (this._ended) {
            this._ended = false;
            this._offset = 0;
          }
          queueMediaEvent(this, "play");
        }
        if (this._buffer === null) this._startLoad();
        else this._begin(true);
      });
    }

    pause() {
      if (this._paused) return;
      this._paused = true;
      this._stopSource();
      this._rejectWaiters(domError("AbortError", "The play() request was interrupted by a call to pause()."));
      queueMediaEvent(this, "timeupdate");
      queueMediaEvent(this, "pause");
    }

    _startLoad() {
      if (this._loading || this._buffer !== null || this._src === "") return;
      const token = this._loadToken;
      const current = () => token === this._loadToken;
      const fail = (code, message) => {
        if (current()) this._failLoad(code, message);
      };
      const context = sharedMediaContext();
      this._loading = true;
      this._networkState = NETWORK_LOADING;
      queueMediaEvent(this, "loadstart");
      globalThis.fetch(this._src).then(
        (response) => {
          if (!current()) return;
          if (!response.ok) {
            fail(MEDIA_ERR_SRC_NOT_SUPPORTED, "The server answered HTTP " + response.status + ".");
            return;
          }
          response.arrayBuffer().then(
            (bytes) => context.decodeAudioData(bytes).then(
              (buffer) => {
                if (current()) this._finishLoad(buffer);
              },
              () => fail(MEDIA_ERR_DECODE, "The audio data could not be decoded."),
            ),
            () => fail(MEDIA_ERR_NETWORK, "The response body could not be read."),
          );
        },
        () => fail(MEDIA_ERR_NETWORK, "The media could not be fetched."),
      );
    }

    _finishLoad(buffer) {
      const token = this._loadToken;
      this._loading = false;
      this._buffer = buffer;
      this._duration = buffer.duration;
      this._networkState = NETWORK_IDLE;
      if (this._offset > this._duration) this._offset = this._duration;
      const steps = [
        ["durationchange", 0],
        ["loadedmetadata", 1],
        ["loadeddata", 2],
        ["canplay", 3],
        ["canplaythrough", 4],
      ];
      for (const [type, state] of steps) {
        queueTask(() => {
          if (token !== this._loadToken) return;
          if (state > 0) this._readyState = state;
          this._dispatch(type, {});
        });
      }
      if (!this._paused) this._begin(true);
    }

    _failLoad(code, message) {
      this._loading = false;
      this._networkState = NETWORK_NO_SOURCE;
      this._error = { code, message };
      this._paused = true;
      this._rejectWaiters(domError("NotSupportedError", message));
      queueMediaEvent(this, "error");
    }

    // The media element load algorithm: drops the current source and playback state.
    _resetLoad() {
      this._loadToken++;
      this._loading = false;
      this._stopSource();
      this._paused = true;
      this._rejectWaiters(domError("AbortError", "The play() request was interrupted by a new load request."));
      this._buffer = null;
      this._duration = NaN;
      this._readyState = 0;
      this._networkState = NETWORK_EMPTY;
      this._error = null;
      this._ended = false;
      this._offset = 0;
      this._currentSrc = "";
    }

    _begin(announce) {
      if (this._source !== null) {
        this._resolveWaiters();
        return;
      }
      if (this._paused || this._buffer === null) return;
      const context = sharedMediaContext();
      if (this._gain === null) this._gain = context.createGain();
      this._gain.connect(context.destination);
      this._applyGain();
      const source = context.createBufferSource();
      source.buffer = this._buffer;
      source.loop = this._loop;
      source.playbackRate.value = this._playbackRate;
      source.connect(this._gain);
      source.addEventListener("ended", () => this._sourceEnded(source));
      this._anchor = context.currentTime;
      this._source = source;
      startSourceNow(source, this._offset);
      this._startTimer();
      if (announce) queueMediaEvent(this, "playing");
      this._resolveWaiters();
    }

    // Stops the current source. The ended event that the engine sends for it is ignored by
    // _sourceEnded, because _source is already cleared here.
    _stopSource() {
      const source = this._source;
      if (source === null) return;
      this._offset = this._position();
      this._source = null;
      this._stopTimer();
      source.stop(0);
      this._gain.disconnect();
    }

    _sourceEnded(source) {
      if (source !== this._source) return;
      this._source = null;
      this._stopTimer();
      this._gain.disconnect();
      this._offset = this._duration;
      this._ended = true;
      this._paused = true;
      queueMediaEvent(this, "timeupdate");
      queueMediaEvent(this, "pause");
      queueMediaEvent(this, "ended");
    }

    _position() {
      if (this._source === null) return this._offset;
      let at = this._offset + (mediaContext.currentTime - this._anchor) * this._playbackRate;
      if (this._loop) at = ((at % this._duration) + this._duration) % this._duration;
      return Math.min(Math.max(at, 0), this._duration);
    }

    _seek(at) {
      const playing = this._source !== null;
      queueMediaEvent(this, "seeking");
      this._stopSource();
      this._offset = at;
      this._ended = false;
      if (playing) this._begin(false);
      queueMediaEvent(this, "timeupdate");
      queueMediaEvent(this, "seeked");
    }

    _applyGain() {
      if (this._gain !== null) this._gain.gain.value = this._muted ? 0 : this._volume;
    }

    _resolveWaiters() {
      const waiters = this._waiters;
      this._waiters = [];
      for (const waiter of waiters) waiter.resolve();
    }

    _rejectWaiters(error) {
      const waiters = this._waiters;
      this._waiters = [];
      for (const waiter of waiters) waiter.reject(error);
    }

    _startTimer() {
      if (this._timer === null) {
        this._timer = setInterval(() => {
          try {
            this._dispatch("timeupdate", {});
          } catch (error) {
            reportError(error);
          }
        }, TIMEUPDATE_MS);
      }
    }

    _stopTimer() {
      if (this._timer !== null) {
        clearInterval(this._timer);
        this._timer = null;
      }
    }
  }

  Object.assign(Audio, {
    NETWORK_EMPTY,
    NETWORK_IDLE,
    NETWORK_LOADING,
    NETWORK_NO_SOURCE,
    HAVE_NOTHING: 0,
    HAVE_METADATA: 1,
    HAVE_CURRENT_DATA: 2,
    HAVE_FUTURE_DATA: 3,
    HAVE_ENOUGH_DATA: 4,
  });

  // ---- Globals --------------------------------------------------------------------------------

  const exported = {
    AudioContext,
    OfflineAudioContext,
    AudioBuffer,
    AudioNode,
    AudioDestinationNode,
    AudioParam,
    GainNode,
    AudioBufferSourceNode,
    OscillatorNode,
    Audio,
  };
  for (const name of Object.keys(exported)) globalThis[name] = exported[name];
  globalThis.webkitAudioContext = AudioContext;
})();
