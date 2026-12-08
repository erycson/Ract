(function (global) {
  const workers = new Map();
  // Workers running in a native host process keep the JSON-line protocol.
  const nativeWorkers = new Set();
  // shortcut: reports SharedArrayBuffer and Atomics.wait support, not a cross-origin isolation policy; the host has no origin isolation to enforce
  if (typeof global.SharedArrayBuffer === "function" && typeof global.Atomics?.wait === "function") {
    global.crossOriginIsolated = true;
  }

  function addListeners(target) {
    const listeners = new Map();
    target.addEventListener = function (type, callback) {
      if (!callback) return;
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(callback);
    };
    target.removeEventListener = function (type, callback) {
      listeners.get(type)?.delete(callback);
    };
    target.dispatchEvent = function (event) {
      const callbacks = listeners.get(event.type);
      if (callbacks) {
        for (const callback of Array.from(callbacks)) {
          if (!callbacks.has(callback)) continue;
          if (typeof callback === "function") callback.call(target, event);
          else callback.handleEvent?.(event);
        }
      }
      const handler = target["on" + event.type];
      if (typeof handler === "function") handler.call(target, event);
      return !event.defaultPrevented;
    };
  }

  function cloneError(message) {
    return new global.DOMException(message, "DataCloneError");
  }

  // Numbers that JSON cannot carry (NaN, Infinity, -0) travel as strings.
  function encodeNumber(value) {
    return Object.is(value, -0) ? "-0" : Number.isFinite(value) ? value : String(value);
  }

  function decodeNumber(value) {
    return value === "-0" ? -0 : typeof value === "string" ? Number(value) : value;
  }

  const VIEWS = new Map(
    ["Int8Array", "Uint8Array", "Uint8ClampedArray", "Int16Array", "Uint16Array", "Int32Array",
      "Uint32Array", "Float32Array", "Float64Array", "BigInt64Array", "BigUint64Array", "DataView"]
      .map((name) => [name, global[name]]),
  );
  // shortcut: error names outside the standard Error types arrive as Error, upgrade when DOMException names must survive a hop
  const ERRORS = new Map(
    ["Error", "EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError", "URIError"]
      .map((name) => [name, global[name]]),
  );
  const UNCLONEABLE = [global.WeakMap, global.WeakSet, global.WeakRef, global.Promise].filter(Boolean);

  // Transfer lists are the array form or the { transfer } options form. Each entry must be a
  // non-shared, attached ArrayBuffer, listed once.
  function transferList(options) {
    const list = Array.isArray(options) ? options : options?.transfer;
    if (list === undefined || list === null) return [];
    const items = Array.from(list);
    const seen = new Set();
    for (const item of items) {
      if (!(item instanceof ArrayBuffer) || item.detached || seen.has(item)) {
        throw cloneError("Value could not be transferred.");
      }
      seen.add(item);
    }
    return items;
  }

  function register(value, state) {
    const id = state.ids.size;
    state.ids.set(value, id);
    return id;
  }

  // Each value becomes a descriptor object with a kind `k`. Object identity is kept by ids, so
  // cycles and shared references survive. Binary data goes to `blobs` and `shared`, not into JSON.
  function encodeValue(value, state) {
    switch (typeof value) {
      case "undefined": return { k: "undef" };
      case "boolean": return { k: "bool", v: value };
      case "number": return { k: "num", v: encodeNumber(value) };
      case "string": return { k: "str", v: value };
      case "bigint": return { k: "big", v: String(value) };
      case "symbol": throw cloneError("Symbol could not be cloned.");
      case "function": throw cloneError("Function could not be cloned.");
    }
    if (value === null) return { k: "null" };
    const known = state.ids.get(value);
    if (known !== undefined) return { k: "ref", id: known };
    if (UNCLONEABLE.some((type) => value instanceof type) || value instanceof global.MessagePort) {
      throw cloneError("Object could not be cloned.");
    }
    // shortcut: host objects are recognised by a numeric nodeType and string nodeName; a plain object with that shape is rejected too, upgrade when runtime.js brands its host objects
    if (typeof value.nodeType === "number" && typeof value.nodeName === "string") {
      throw cloneError("Host object could not be cloned.");
    }
    if (value instanceof SharedArrayBuffer) {
      // shortcut: a growable SharedArrayBuffer arrives at its current length and is not growable, upgrade when the receiver needs resize
      const id = register(value, state);
      state.shared.push(value);
      return { k: "sab", id, s: state.shared.length - 1 };
    }
    if (value instanceof ArrayBuffer) {
      if (value.detached) throw cloneError("ArrayBuffer is detached and could not be cloned.");
      const id = register(value, state);
      state.blobs.push(value);
      return { k: "ab", id, b: state.blobs.length - 1 };
    }
    if (ArrayBuffer.isView(value)) {
      const type = value instanceof DataView ? "DataView" : value[Symbol.toStringTag];
      if (!VIEWS.has(type)) throw cloneError("View could not be cloned.");
      const id = register(value, state);
      const length = type === "DataView" ? value.byteLength : value.length;
      return { k: "view", id, ty: type, off: value.byteOffset, len: length, buf: encodeValue(value.buffer, state) };
    }
    if (value instanceof Date) {
      return { k: "date", id: register(value, state), v: encodeNumber(value.getTime()) };
    }
    if (value instanceof RegExp) {
      return { k: "re", id: register(value, state), src: value.source, flags: value.flags };
    }
    if (value instanceof Map) {
      const desc = { k: "map", id: register(value, state), e: [] };
      for (const [key, item] of value) desc.e.push([encodeValue(key, state), encodeValue(item, state)]);
      return desc;
    }
    if (value instanceof Set) {
      const desc = { k: "set", id: register(value, state), e: [] };
      for (const item of value) desc.e.push(encodeValue(item, state));
      return desc;
    }
    if (value instanceof Error) {
      const desc = { k: "err", id: register(value, state), name: String(value.name), message: String(value.message) };
      if (typeof value.stack === "string") desc.stack = value.stack;
      return desc;
    }
    if (value instanceof Boolean) return { k: "box", id: register(value, state), t: "bool", v: value.valueOf() };
    if (value instanceof Number) return { k: "box", id: register(value, state), t: "num", v: encodeNumber(value.valueOf()) };
    if (value instanceof String) return { k: "box", id: register(value, state), t: "str", v: value.valueOf() };
    if (value instanceof BigInt) return { k: "box", id: register(value, state), t: "big", v: String(value.valueOf()) };
    if (Array.isArray(value)) {
      const desc = { k: "arr", id: register(value, state), len: value.length, e: [] };
      for (let index = 0; index < value.length; index++) {
        desc.e.push(index in value ? encodeValue(value[index], state) : { k: "hole" });
      }
      return desc;
    }
    // Other objects, including class instances, clone as plain objects of their own enumerable keys.
    const desc = { k: "obj", id: register(value, state), e: [] };
    for (const key of Object.keys(value)) desc.e.push([key, encodeValue(value[key], state)]);
    return desc;
  }

  // Validates the transfer list first, then encodes. The host detaches the transferred buffers only
  // after the whole payload has been copied, so a throw here leaves the sender's buffers attached.
  function encodeMessage(message, options) {
    const transfer = transferList(options);
    const state = { ids: new Map(), blobs: [], shared: [] };
    const json = JSON.stringify(encodeValue(message, state));
    return { json, blobs: state.blobs, shared: state.shared, transfer };
  }

  function decodeValue(d, state) {
    switch (d.k) {
      case "undef": return undefined;
      case "null": return null;
      case "bool":
      case "str": return d.v;
      case "num": return decodeNumber(d.v);
      case "big": return BigInt(d.v);
      case "ref": return state.refs[d.id];
      case "ab": state.refs[d.id] = state.blobs[d.b]; return state.refs[d.id];
      case "sab": state.refs[d.id] = state.shared[d.s]; return state.refs[d.id];
      case "view": {
        const View = VIEWS.get(d.ty);
        const view = new View(decodeValue(d.buf, state), d.off, d.len);
        state.refs[d.id] = view;
        return view;
      }
      case "date": {
        const date = new Date(decodeNumber(d.v));
        state.refs[d.id] = date;
        return date;
      }
      case "re": {
        const re = new RegExp(d.src, d.flags);
        state.refs[d.id] = re;
        return re;
      }
      case "map": {
        const map = new Map();
        state.refs[d.id] = map;
        for (const [key, item] of d.e) map.set(decodeValue(key, state), decodeValue(item, state));
        return map;
      }
      case "set": {
        const set = new Set();
        state.refs[d.id] = set;
        for (const item of d.e) set.add(decodeValue(item, state));
        return set;
      }
      case "err": {
        const ErrorType = ERRORS.get(d.name) || Error;
        const error = new ErrorType(d.message);
        if (d.stack !== undefined) error.stack = d.stack;
        state.refs[d.id] = error;
        return error;
      }
      case "box": {
        const primitive = d.t === "num" ? decodeNumber(d.v) : d.t === "big" ? BigInt(d.v) : d.v;
        const box = Object(primitive);
        state.refs[d.id] = box;
        return box;
      }
      case "arr": {
        const array = new Array(d.len);
        state.refs[d.id] = array;
        d.e.forEach((item, index) => {
          if (item.k !== "hole") array[index] = decodeValue(item, state);
        });
        return array;
      }
      case "obj": {
        const object = {};
        state.refs[d.id] = object;
        for (const [key, item] of d.e) {
          Object.defineProperty(object, key, {
            value: decodeValue(item, state), writable: true, enumerable: true, configurable: true,
          });
        }
        return object;
      }
      default: throw new TypeError("Unknown Worker message kind: " + d.k);
    }
  }

  function decodeMessage(json, blobs, shared) {
    return decodeValue(JSON.parse(json), { refs: [], blobs, shared });
  }

  // Native hosts read one JSON array per line, so binary data and transfer lists are unsupported there.
  // shortcut: native Worker hosts speak JSON lines only; upgrade when the host protocol gains a binary frame
  function serializeJsonLine(message, transfer) {
    if (transfer && (transfer.length || transfer.transfer?.length)) {
      throw new TypeError("Worker transfer lists are unsupported");
    }
    return JSON.stringify([message], (_key, value) => {
      if (value instanceof ArrayBuffer || value instanceof SharedArrayBuffer || ArrayBuffer.isView(value)) {
        throw new TypeError("Binary Worker messages are unsupported");
      }
      return value;
    });
  }

  class MessagePort {
    #peer;
    #open = true;
    #started = false;
    #queue = [];
    #handler = null;

    constructor() {
      addListeners(this);
    }

    static pair() {
      const port1 = new MessagePort();
      const port2 = new MessagePort();
      port1.#peer = port2;
      port2.#peer = port1;
      return { port1, port2 };
    }

    postMessage(message, transfer) {
      const peer = this.#peer;
      if (!this.#open || !peer?.#open) return;
      // shortcut: transfer lists only work across Worker boundaries; upgrade when a MessagePort needs to move buffers
      if ((Array.isArray(transfer) ? transfer : transfer?.transfer)?.length) {
        throw new TypeError("MessagePort transfer lists are unsupported");
      }
      // The same-runtime clone copies blobs so the receiver never shares bytes with the sender.
      const encoded = encodeMessage(message, undefined);
      const data = decodeMessage(encoded.json, encoded.blobs.map((blob) => blob.slice(0)), encoded.shared);
      peer.#queue.push(data);
      peer.#flush();
    }

    get onmessage() { return this.#handler; }
    set onmessage(handler) {
      this.#handler = handler;
      this.start();
    }

    start() {
      this.#started = true;
      this.#flush();
    }

    close() {
      this.#open = false;
      this.#queue.length = 0;
    }

    #flush() {
      if (!this.#started || !this.#open) return;
      for (const data of this.#queue.splice(0)) {
        global.setTimeout(() => {
          if (this.#open) this.dispatchEvent({ type: "message", data });
        }, 0);
      }
    }
  }

  global.MessagePort = MessagePort;
  global.MessageChannel = class MessageChannel {
    constructor() { Object.assign(this, MessagePort.pair()); }
  };

  global.Worker = class Worker {
    constructor(script, options) {
      if (options?.type && options.type !== "classic") {
        throw new TypeError("Only classic Worker scripts are supported");
      }
      const page = global.location?.href || "http://localhost/";
      const url = new global.URL(String(script), page);
      if (url.origin !== new global.URL(page).origin) {
        throw new TypeError("Worker requires a same-origin script");
      }
      addListeners(this);
      const id = global.__ract_worker_start(url.pathname, url.href);
      workers.set(id, this);
      if (global.__ract_worker_native(id)) nativeWorkers.add(id);
      this.postMessage = function (message, transfer) {
        if (nativeWorkers.has(id)) {
          const line = serializeJsonLine(message, transfer);
          if (workers.has(id)) global.__ract_worker_send(id, line, [], [], []);
          return;
        }
        const encoded = encodeMessage(message, transfer);
        if (workers.has(id)) {
          global.__ract_worker_send(id, encoded.json, encoded.blobs, encoded.shared, encoded.transfer);
        }
      };
      this.terminate = function () {
        workers.delete(id);
        nativeWorkers.delete(id);
        global.__ract_worker_terminate(id);
      };
    }
  };

  global.__ract_worker_dispatch = function (id, payload, blobs, shared, isError) {
    const worker = workers.get(id);
    if (!worker) return;
    if (isError) {
      worker.terminate();
      const event = new global.Event("error", { cancelable: true });
      event.message = payload;
      if (worker.dispatchEvent(event)) console.error("Worker error:", payload);
    } else {
      const data = nativeWorkers.has(id) ? JSON.parse(payload)[0] : decodeMessage(payload, blobs, shared);
      worker.dispatchEvent({ type: "message", data });
    }
  };

  global.__ract_enter_worker = function (url) {
    global.self = global;
    global.location = new global.URL(url);
    global.navigator = {
      userAgent: "Ract/0.1 (Windows)",
      platform: "Win32",
      language: "en-US",
      languages: ["en-US", "en"],
    };
    addListeners(global);
    global.postMessage = function (message, transfer) {
      const encoded = encodeMessage(message, transfer);
      global.__ract_worker_reply(encoded.json, encoded.blobs, encoded.shared, encoded.transfer);
    };
    global.importScripts = function (...scripts) {
      for (const script of scripts) global.__ract_worker_import(String(script));
    };
  };

  global.__ract_worker_receive = function (payload, blobs, shared) {
    global.dispatchEvent({ type: "message", data: decodeMessage(payload, blobs, shared) });
  };

  // The same structured clone as postMessage, in-process: buffers are copied, transferred ones move.
  global.structuredClone = function structuredClone(value, options) {
    if (arguments.length === 0) throw new TypeError("structuredClone requires a value");
    const encoded = encodeMessage(value, options);
    const moved = new Set(encoded.transfer);
    const blobs = encoded.blobs.map(buffer => {
      if (!moved.has(buffer)) return buffer.slice(0);
      if (typeof buffer.transfer === "function") return buffer.transfer();
      // shortcut: without ArrayBuffer.prototype.transfer a transferred buffer is copied and left attached, upgrade when QuickJS ships transfer.
      return buffer.slice(0);
    });
    return decodeMessage(encoded.json, blobs, encoded.shared);
  };

  // service_worker.js sends its envelopes through the same clone codec and thread channel, and it
  // registers its own endpoints under the id that __ract_worker_dispatch looks up.
  global.__ract_worker_internals = {
    addListeners,
    encodeMessage,
    decodeMessage,
    attach(id, endpoint) { workers.set(id, endpoint); },
    detach(id) { workers.delete(id); },
  };
})(globalThis);
