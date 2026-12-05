// Browser / Web APIs shim backed by native Rust functions
(function (global) {
  if (!global.crypto) {
    const integerArrays = new Set([
      "[object Int8Array]", "[object Uint8Array]", "[object Uint8ClampedArray]",
      "[object Int16Array]", "[object Uint16Array]", "[object Int32Array]",
      "[object Uint32Array]", "[object BigInt64Array]", "[object BigUint64Array]",
    ]);
    global.crypto = {
      getRandomValues: function (array) {
        if (!ArrayBuffer.isView(array) || !integerArrays.has(Object.prototype.toString.call(array))) {
          throw new TypeError("Expected an integer TypedArray");
        }
        const bytes = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
        bytes.set(global.__ract_random_bytes(bytes.length));
        return array;
      },
      randomUUID: function () {
        const bytes = global.__ract_random_bytes(16);
        bytes[6] = (bytes[6] & 15) | 64;
        bytes[8] = (bytes[8] & 63) | 128;
        const hex = Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join("");
        return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join("-");
      },
    };
  }
  const timerCallbacks = new Map();
  const timerIds = new Map();
  let nextTimerCbId = 1;

  global.__ract_invoke_timer_cb = function (id) {
    const fn = timerCallbacks.get(id);
    if (typeof fn === "function") {
      try {
        fn(global.__ract_now_ms());
      } catch (e) {
        global.__ract_console("error", (e && e.stack) ? (String(e) + "\n" + e.stack) : String(e));
      }
      global.__ract_dirty = true;
    }
  };

  function fmtArgs(args) {
    const out = [];
    for (let i = 0; i < args.length; i++) {
      const a = args[i];
      if (a instanceof Error) {
        out.push(a.stack ? String(a) + "\n" + a.stack : String(a));
      } else if (typeof a === "object" && a !== null) {
        try { out.push(JSON.stringify(a)); } catch (_) { out.push(String(a)); }
      } else {
        out.push(String(a));
      }
    }
    return out.join(" ");
  }

  global.console = {
    log: function () { global.__ract_console("log", fmtArgs(arguments)); },
    info: function () { global.__ract_console("info", fmtArgs(arguments)); },
    warn: function () { global.__ract_console("warn", fmtArgs(arguments)); },
    error: function () { global.__ract_console("error", fmtArgs(arguments)); },
    debug: function () { global.__ract_console("debug", fmtArgs(arguments)); },
    group: function () { global.__ract_console("log", fmtArgs(arguments)); },
    groupCollapsed: function () { global.__ract_console("log", fmtArgs(arguments)); },
    groupEnd: function () {},
  };

  global.performance = {
    now: function () {
      return global.__ract_now_ms();
    },
  };

  global.localStorage = {
    getItem: function (k) { return global.__ract_storage_get(String(k)); },
    setItem: function (k, v) { global.__ract_storage_set(String(k), String(v)); },
    removeItem: function (k) { global.__ract_storage_remove(String(k)); },
    clear: function () { global.__ract_storage_clear(); },
  };

  if (typeof global.sessionStorage !== "object" || !global.sessionStorage) {
    const ssMap = new Map();
    global.sessionStorage = {
      getItem: function (k) { return ssMap.has(String(k)) ? ssMap.get(String(k)) : null; },
      setItem: function (k, v) { ssMap.set(String(k), String(v)); },
      removeItem: function (k) { ssMap.delete(String(k)); },
      clear: function () { ssMap.clear(); },
    };
  }

  function scheduleTimer(fn, delay, repeat, args) {
    const cbId = nextTimerCbId++;
    const timerId = global.__ract_set_timer(cbId, Number(delay) || 0, repeat);
    timerIds.set(timerId, cbId);
    timerCallbacks.set(cbId, function () {
      if (!repeat) {
        timerIds.delete(timerId);
        timerCallbacks.delete(cbId);
      }
      fn.apply(global, args);
    });
    return timerId;
  }

  global.setTimeout = function (fn, delay, ...args) {
    return scheduleTimer(fn, delay, false, args);
  };

  global.clearTimeout = function (timerId) {
    const id = Number(timerId) || 0;
    timerCallbacks.delete(timerIds.get(id));
    timerIds.delete(id);
    global.__ract_clear_timer(id);
  };

  global.setInterval = function (fn, delay, ...args) {
    return scheduleTimer(fn, delay, true, args);
  };

  global.clearInterval = global.clearTimeout;

  global.requestAnimationFrame = function (fn) {
    return global.setTimeout(function () { fn(global.performance.now()); }, 16);
  };

  global.cancelAnimationFrame = function (id) {
    global.clearTimeout(id);
  };

  if (typeof global.AbortController !== "function") {
    global.AbortSignal = function AbortSignal() {
      this.aborted = false;
      this.reason = undefined;
      this._listeners = [];
    };
    global.AbortSignal.prototype.addEventListener = function (_type, fn) {
      this._listeners.push(fn);
    };
    global.AbortSignal.prototype.removeEventListener = function (_type, fn) {
      this._listeners = this._listeners.filter(function (f) { return f !== fn; });
    };
    global.AbortController = function AbortController() {
      this.signal = new global.AbortSignal();
    };
    global.AbortController.prototype.abort = function (reason) {
      if (this.signal.aborted) return;
      this.signal.aborted = true;
      this.signal.reason = reason;
      const list = this.signal._listeners;
      for (let i = 0; i < list.length; i++) {
        try { list[i]({ type: "abort" }); } catch (_) {}
      }
    };
  }

  if (typeof global.DOMException !== "function") {
    global.DOMException = function DOMException(message, name) {
      const err = new Error(message || "");
      err.name = name || "DOMException";
      return err;
    };
    global.DOMException.prototype = Error.prototype;
  }

  if (typeof global.structuredClone !== "function") {
    global.structuredClone = function (val) {
      return val === undefined ? undefined : JSON.parse(JSON.stringify(val));
    };
  }

  if (typeof global.queueMicrotask !== "function") {
    global.queueMicrotask = function (fn) {
      Promise.resolve().then(fn);
    };
  }

  if (!global.URLSearchParams) {
    const decodeForm = value => {
      const bytes = [];
      const encoder = new global.TextEncoder();
      for (const part of value.replace(/\+/g, " ").match(/%[0-9a-f]{2}|[^%]+|%/gi) || []) {
        if (/^%[0-9a-f]{2}$/i.test(part)) bytes.push(parseInt(part.slice(1), 16));
        else for (const byte of encoder.encode(part)) bytes.push(byte);
      }
      return new global.TextDecoder().decode(Uint8Array.from(bytes));
    };
    const encodeForm = value => encodeURIComponent(value).replace(/%20|[!'()~]/g, ch =>
      ch === "%20" ? "+" : "%" + ch.charCodeAt(0).toString(16).toUpperCase());
    global.URLSearchParams = function (init) {
      this._pairs = [];
      if (typeof init === "string") {
        for (const pair of init.replace(/^\?/, "").split("&")) {
          if (!pair) continue;
          const separator = pair.indexOf("=");
          this.append(decodeForm(separator < 0 ? pair : pair.slice(0, separator)),
            decodeForm(separator < 0 ? "" : pair.slice(separator + 1)));
        }
      } else if (init != null) {
        const entries = typeof init[Symbol.iterator] === "function" ? init : Object.entries(init);
        for (const entry of entries) {
          const pair = Array.from(entry);
          if (pair.length !== 2) throw new TypeError("Expected a name and value pair");
          this.append(pair[0], pair[1]);
        }
      }
    };
    const params = global.URLSearchParams.prototype;
    params.append = function (name, value) { this._pairs.push([String(name), String(value)]); };
    params.get = function (name) {
      return this._pairs.find(([key]) => key === String(name))?.[1] ?? null;
    };
    params.getAll = function (name) {
      return this._pairs.filter(([key]) => key === String(name)).map(([, value]) => value);
    };
    params.has = function (name, value) {
      return this._pairs.some(([key, item]) => key === String(name) &&
        (value === undefined || item === String(value)));
    };
    params.delete = function (name, value) {
      this._pairs = this._pairs.filter(([key, item]) => key !== String(name) ||
        (value !== undefined && item !== String(value)));
    };
    params.set = function (name, value) {
      name = String(name);
      const first = this._pairs.findIndex(([key]) => key === name);
      if (first < 0) this.append(name, value);
      else {
        this._pairs[first][1] = String(value);
        this._pairs = this._pairs.filter(([key], index) => key !== name || index === first);
      }
    };
    params.forEach = function (callback, thisArg) {
      for (let index = 0; index < this._pairs.length; index++) {
        const [key, value] = this._pairs[index];
        callback.call(thisArg, value, key, this);
      }
    };
    params.entries = function* () {
      for (let index = 0; index < this._pairs.length; index++) yield this._pairs[index].slice();
    };
    params.keys = function* () { for (const [key] of this) yield key; };
    params.values = function* () { for (const [, value] of this) yield value; };
    params[Symbol.iterator] = params.entries;
    params.toString = function () {
      return this._pairs.map(([key, value]) => encodeForm(key) + "=" + encodeForm(value)).join("&");
    };
  }

  if (typeof global.URL !== "function") {
    global.URL = function URL(input, base) {
      let raw = String(input || "");
      if (base && !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(raw)) {
        const b = String(base);
        const m = b.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^\/?#]*)(.*)$/);
        const origin = m ? m[1] : "http://localhost";
        if (raw.startsWith("/")) {
          raw = origin + raw;
        } else {
          const bPath = m ? (m[2].split("?")[0].split("#")[0]) : "/";
          const dir = bPath.slice(0, bPath.lastIndexOf("/") + 1);
          raw = origin + dir + raw;
        }
      }
      const m = raw.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:)\/\/([^\/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/);
      this.protocol = m ? m[1] : "http:";
      this.host = m ? m[2] : "localhost";
      const hp = this.host.split(":");
      this.hostname = hp[0] || "localhost";
      this.port = hp[1] || "";
      this.origin = this.protocol + "//" + this.host;
      this.pathname = m && m[3] ? m[3] : "/";
      this.search = m && m[4] ? m[4] : "";
      this.hash = m && m[5] ? m[5] : "";
      this.searchParams = new global.URLSearchParams(this.search);
      this.href = this.origin + this.pathname + this.search + this.hash;
      this.toString = function () { return this.href; };
    };
  }
  if (!global.URL.createObjectURL) {
    global.URL.createObjectURL = function (file) {
      return file && file.__dataUrl ? file.__dataUrl : "";
    };
  }
  if (!global.URL.revokeObjectURL) {
    global.URL.revokeObjectURL = function () {};
  }

  if (typeof global.Image !== "function") {
    global.Image = function Image() {
      this.naturalWidth = 256;
      this.naturalHeight = 256;
      this.onload = null;
      this.onerror = null;
      let _src = "";
      Object.defineProperty(this, "src", {
        get: function () { return _src; },
        set: function (v) {
          _src = String(v || "");
          const self = this;
          global.queueMicrotask(function () {
            if (_src && typeof self.onload === "function") self.onload();
            else if (!_src && typeof self.onerror === "function") self.onerror();
          });
        },
      });
    };
  }
  if (typeof global.TextEncoder !== "function") {
    global.TextEncoder = function TextEncoder() { this.encoding = "utf-8"; };
    global.TextEncoder.prototype.encode = function (str) {
      const s = String(str || "");
      const out = [];
      for (let i = 0; i < s.length; i++) {
        let c = s.charCodeAt(i);
        if (c < 0x80) {
          out.push(c);
        } else if (c < 0x800) {
          out.push(0xc0 | (c >> 6), 0x80 | (c & 0x3f));
        } else if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length) {
          const c2 = s.charCodeAt(++i);
          const cp = 0x10000 + (((c & 0x3ff) << 10) | (c2 & 0x3ff));
          out.push(0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3f), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
        } else {
          out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f));
        }
      }
      return new Uint8Array(out);
    };
  }

  if (typeof global.RegExp === "function") {
    const OrigRegExp = global.RegExp;
    const SafeRegExp = function RegExp(pattern, flags) {
      try {
        return new OrigRegExp(pattern, flags);
      } catch (e) {
        if (e && String(e.message || e).indexOf("Range values reversed") !== -1) {
          try {
            const f = flags ? String(flags) : "";
            return new OrigRegExp(pattern, f.indexOf("u") === -1 ? f + "u" : f);
          } catch (_) {
            return /(?!)/;
          }
        }
        throw e;
      }
    };
    SafeRegExp.prototype = OrigRegExp.prototype;
    try { OrigRegExp.prototype.constructor = SafeRegExp; } catch (_) {}
    Object.setPrototypeOf(SafeRegExp, OrigRegExp);
    try { Object.defineProperty(SafeRegExp, "name", { value: "RegExp", configurable: true }); } catch (_) {}
    global.RegExp = SafeRegExp;
  }

  if (typeof global.Blob !== "function") {
    global.Blob = function Blob(parts, opts) {
      const o = opts || {};
      this.type = o.type || "";
      this._parts = Array.isArray(parts) ? parts : [];
      let sz = 0;
      for (let i = 0; i < this._parts.length; i++) {
        const p = this._parts[i];
        sz += typeof p === "string" ? p.length : (p && p.byteLength ? p.byteLength : 0);
      }
      this.size = sz;
    };
    global.Blob.prototype.text = function () {
      return Promise.resolve(this._parts.map(function (p) { return String(p); }).join(""));
    };
    global.Blob.prototype.arrayBuffer = function () {
      return this.text().then(function (t) { return new global.TextEncoder().encode(t).buffer; });
    };
  }
  if (typeof global.File !== "function") {
    global.File = function File(parts, name, opts) {
      global.Blob.call(this, parts, opts);
      this.name = String(name || "");
      this.lastModified = (opts && opts.lastModified) || Date.now();
    };
    global.File.prototype = Object.create(global.Blob.prototype);
    global.File.prototype.constructor = global.File;
  }
  if (typeof global.FormData !== "function") {
    global.FormData = function FormData() { this._entries = []; };
    global.FormData.prototype.append = function (k, v) { this._entries.push([String(k), v]); };
    global.FormData.prototype.set = function (k, v) {
      this.delete(k);
      this.append(k, v);
    };
    global.FormData.prototype.delete = function (k) {
      const sk = String(k);
      this._entries = this._entries.filter(function (e) { return e[0] !== sk; });
    };
    global.FormData.prototype.get = function (k) {
      const sk = String(k);
      for (let i = 0; i < this._entries.length; i++) if (this._entries[i][0] === sk) return this._entries[i][1];
      return null;
    };
    global.FormData.prototype.entries = function () { return this._entries.values(); };
    global.FormData.prototype.forEach = function (fn) {
      for (let i = 0; i < this._entries.length; i++) fn(this._entries[i][1], this._entries[i][0]);
    };
  }
  if (typeof global.FileReader !== "function") {
    global.FileReader = function FileReader() {
      this.result = null;
      this.onload = null;
      this.onerror = null;
    };
    global.FileReader.prototype.readAsText = function (blob) {
      const self = this;
      Promise.resolve(blob && typeof blob.text === "function" ? blob.text() : "").then(function (txt) {
        self.result = txt;
        if (typeof self.onload === "function") self.onload({ target: self });
      });
    };
    global.FileReader.prototype.readAsDataURL = function (blob) {
      const self = this;
      global.queueMicrotask(function () {
        self.result = (blob && blob.__dataUrl) || "data:text/plain;base64,";
        if (typeof self.onload === "function") self.onload({ target: self });
      });
    };
  }

  if (typeof global.Intl !== "object" || !global.Intl) {
    global.Intl = {
      DateTimeFormat: function (locale, opts) {
        if (!(this instanceof global.Intl.DateTimeFormat)) return new global.Intl.DateTimeFormat(locale, opts);
        this._locale = locale || "en-US";
        this._opts = opts || {};
      },
      NumberFormat: function (locale, opts) {
        if (!(this instanceof global.Intl.NumberFormat)) return new global.Intl.NumberFormat(locale, opts);
        this._locale = locale || "en-US";
        this._opts = opts || {};
      },
      PluralRules: function (locale, opts) {
        if (!(this instanceof global.Intl.PluralRules)) return new global.Intl.PluralRules(locale, opts);
        this._locale = locale || "en-US";
        this._opts = opts || {};
      },
      Collator: function (locale, opts) {
        if (!(this instanceof global.Intl.Collator)) return new global.Intl.Collator(locale, opts);
        this._locale = locale || "en-US";
        this._opts = opts || {};
      },
      RelativeTimeFormat: function (locale, opts) {
        if (!(this instanceof global.Intl.RelativeTimeFormat)) return new global.Intl.RelativeTimeFormat(locale, opts);
        this._locale = locale || "en-US";
        this._opts = opts || {};
      },
      ListFormat: function (locale, opts) {
        if (!(this instanceof global.Intl.ListFormat)) return new global.Intl.ListFormat(locale, opts);
        this._locale = locale || "en-US";
        this._opts = opts || {};
      },
      getCanonicalLocales: function (l) { return Array.isArray(l) ? l : (l ? [String(l)] : []); },
      supportedValuesOf: function () { return []; },
    };
    global.Intl.DateTimeFormat.prototype.format = function (d) {
      const dt = d instanceof Date ? d : new Date(d || Date.now());
      return isNaN(dt.getTime()) ? "" : dt.toISOString().slice(0, 10);
    };
    global.Intl.DateTimeFormat.prototype.formatToParts = function (d) {
      return [{ type: "literal", value: this.format(d) }];
    };
    global.Intl.DateTimeFormat.prototype.resolvedOptions = function () {
      return Object.assign({ locale: this._locale, timeZone: "UTC", calendar: "gregory", numberingSystem: "latn" }, this._opts);
    };
    global.Intl.NumberFormat.prototype.format = function (n) {
      const num = Number(n);
      if (this._opts && this._opts.style === "currency" && this._opts.currency) {
        return this._opts.currency + " " + num.toFixed(2);
      }
      if (this._opts && this._opts.style === "percent") {
        return Math.round(num * 100) + "%";
      }
      return String(num);
    };
    global.Intl.NumberFormat.prototype.formatToParts = function (n) {
      return [{ type: "integer", value: this.format(n) }];
    };
    global.Intl.NumberFormat.prototype.resolvedOptions = function () {
      return Object.assign({ locale: this._locale, numberingSystem: "latn", style: "decimal" }, this._opts);
    };
    global.Intl.PluralRules.prototype.select = function (n) {
      return Number(n) === 1 ? "one" : "other";
    };
    global.Intl.PluralRules.prototype.resolvedOptions = function () {
      return { locale: this._locale, type: (this._opts && this._opts.type) || "cardinal", pluralCategories: ["one", "other"] };
    };
    global.Intl.Collator.prototype.compare = function (a, b) {
      const sa = String(a), sb = String(b);
      return sa < sb ? -1 : (sa > sb ? 1 : 0);
    };
    global.Intl.Collator.prototype.resolvedOptions = function () {
      return Object.assign({ locale: this._locale }, this._opts);
    };
    global.Intl.RelativeTimeFormat.prototype.format = function (v, unit) {
      return v + " " + unit;
    };
    global.Intl.ListFormat.prototype.format = function (list) {
      return Array.isArray(list) ? list.join(", ") : "";
    };
  }

  if (typeof String.prototype.substr !== "function") {
    String.prototype.substr = function (start, length) {
      const s = String(this);
      let st = start | 0;
      if (st < 0) st = Math.max(s.length + st, 0);
      if (length === undefined) return s.slice(st);
      const len = length | 0;
      if (len <= 0) return "";
      return s.slice(st, st + len);
    };
  }

  if (typeof global.TextDecoder !== "function") {
    global.TextDecoder = function TextDecoder(enc) { this.encoding = (enc || "utf-8").toLowerCase(); };
    global.TextDecoder.prototype.decode = function (buf) {
      if (!buf) return "";
      const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf.buffer || buf);
      let out = "";
      for (let i = 0; i < bytes.length; ) {
        const b0 = bytes[i++];
        if (b0 < 0x80) {
          out += String.fromCharCode(b0);
        } else if ((b0 & 0xe0) === 0xc0 && i < bytes.length) {
          out += String.fromCharCode(((b0 & 0x1f) << 6) | (bytes[i++] & 0x3f));
        } else if ((b0 & 0xf0) === 0xe0 && i + 1 < bytes.length) {
          out += String.fromCharCode(((b0 & 0x0f) << 12) | ((bytes[i++] & 0x3f) << 6) | (bytes[i++] & 0x3f));
        } else if ((b0 & 0xf8) === 0xf0 && i + 2 < bytes.length) {
          const cp = ((b0 & 0x07) << 18) | ((bytes[i++] & 0x3f) << 12) | ((bytes[i++] & 0x3f) << 6) | (bytes[i++] & 0x3f);
          const n = cp - 0x10000;
          out += String.fromCharCode(0xd800 + (n >> 10), 0xdc00 + (n & 0x3ff));
        } else {
          out += "\ufffd";
        }
      }
      return out;
    };
  }

  if (typeof global.Headers !== "function") {
    global.Headers = function Headers(init) {
      this._map = new Map();
      if (init && typeof init === "object") {
        const entries = typeof init.forEach === "function" ? null : Object.entries(init);
        if (entries) {
          for (let i = 0; i < entries.length; i++) {
            this._map.set(String(entries[i][0]).toLowerCase(), String(entries[i][1]));
          }
        }
      }
    };
    global.Headers.prototype.get = function (k) { return this._map.get(String(k).toLowerCase()) || null; };
    global.Headers.prototype.set = function (k, v) { this._map.set(String(k).toLowerCase(), String(v)); };
    global.Headers.prototype.has = function (k) { return this._map.has(String(k).toLowerCase()); };
    global.Headers.prototype.delete = function (k) { this._map.delete(String(k).toLowerCase()); };
    global.Headers.prototype.forEach = function (fn) { this._map.forEach(function (v, k) { fn(v, k); }); };
  }
  if (typeof global.Request !== "function") {
    global.Request = function Request(input, init) {
      const opts = init || {};
      this.url = typeof input === "string" ? input : (input && input.url ? input.url : "");
      this.method = (opts.method || (input && input.method) || "GET").toUpperCase();
      this.headers = new global.Headers(opts.headers || (input && input.headers));
      this.signal = opts.signal || (input && input.signal) || new global.AbortSignal();
      this.body = opts.body || null;
    };
  }
  if (typeof global.Response !== "function") {
    global.Response = function Response(body, init) {
      const opts = init || {};
      this.status = opts.status || 200;
      this.statusText = opts.statusText || "OK";
      this.ok = this.status >= 200 && this.status < 300;
      this.headers = new global.Headers(opts.headers);
      this._body = ArrayBuffer.isView(body)
        ? new Uint8Array(body.buffer, body.byteOffset, body.byteLength).slice()
        : body instanceof ArrayBuffer
          ? new Uint8Array(body.slice(0))
          : new global.TextEncoder().encode(body == null ? "" : String(body));
    };
    global.Response.prototype.text = function () { return Promise.resolve(new global.TextDecoder().decode(this._body)); };
    global.Response.prototype.json = function () { return this.text().then(JSON.parse); };
    global.Response.prototype.arrayBuffer = function () { return Promise.resolve(this._body.slice().buffer); };
    global.Response.prototype.clone = function () { return new global.Response(this._body, { status: this.status, statusText: this.statusText, headers: this.headers }); };
  }

  if (typeof global.fetch !== "function") {
    const fetchCbs = new Map();
    let nextFetchId = 1;
    global.__ract_invoke_fetch_cb = function (id, ok, status, bodyOrErr) {
      const entry = fetchCbs.get(id);
      if (!entry) return;
      fetchCbs.delete(id);
      if (!ok) {
        if (global.__ract_debug) console.log("[RACT_DEBUG][FETCH_ERR]", entry.url, bodyOrErr);
        entry.reject(new Error(bodyOrErr || "Network error"));
        return;
      }
      if (global.__ract_debug) console.log("[RACT_DEBUG][FETCH_OK]", entry.url, status, String(bodyOrErr || "").length);
      const resp = new global.Response(bodyOrErr, { status: status });
      resp.url = entry.url;
      entry.resolve(resp);
    };
    global.fetch = function fetch(input, init) {
      const url = typeof input === "string" ? input : (input && input.url ? input.url : String(input || ""));
      const method = String(init?.method || input?.method || "GET").toUpperCase();
      const page = global.location?.href || "http://localhost/";
      const resolved = new global.URL(url, page);
      const isHttpUrl = /^(?:https?:)?\/\//i.test(url);
      if ((method === "GET" || method === "HEAD") &&
          (!isHttpUrl || resolved.origin === new global.URL(page).origin) &&
          typeof global.__ract_read_local_asset === "function") {
        const localBody = global.__ract_read_local_asset(resolved.pathname);
        if (localBody != null) {
          const headers = {};
          if (resolved.pathname.endsWith(".wasm")) headers["content-type"] = "application/wasm";
          const response = new global.Response(method === "HEAD" ? null : localBody, { status: 200, headers });
          response.url = resolved.href;
          return Promise.resolve(response);
        }
      }
      if (/^https?:\/\//i.test(url) && typeof global.__ract_http_fetch === "function") {
        const opts = init || {};
        const hdrs = [];
        if (opts.headers) {
          if (typeof opts.headers.forEach === "function") {
            opts.headers.forEach(function (v, k) { hdrs.push([k, v]); });
          } else if (typeof opts.headers === "object") {
            const keys = Object.keys(opts.headers);
            for (let i = 0; i < keys.length; i++) hdrs.push([keys[i], String(opts.headers[keys[i]])]);
          }
        }
        const body = opts.body != null ? String(opts.body) : null;
        if (global.__ract_debug) console.log("[RACT_DEBUG][FETCH_START]", method, url);
        return new Promise(function (resolve, reject) {
          const id = nextFetchId++;
          fetchCbs.set(id, { resolve, reject, url });
          global.__ract_http_fetch(url, method, JSON.stringify(hdrs), body, id);
        });
      }
      const resp404 = new global.Response("", { status: 404, statusText: "Not Found" });
      resp404.url = url;
      return Promise.resolve(resp404);
    };
  }

  if (typeof global.indexedDB !== "object" || !global.indexedDB) {
    const idbDatabases = new Map();
    function encode(value) {
      if (value === undefined) return ["undefined"];
      if (typeof value === "bigint") return ["bigint", String(value)];
      if (value instanceof ArrayBuffer) return ["ArrayBuffer", Array.from(new Uint8Array(value))];
      if (ArrayBuffer.isView(value)) {
        return [value.constructor.name, Array.from(new Uint8Array(value.buffer, value.byteOffset, value.byteLength))];
      }
      if (Array.isArray(value)) return ["array", value.map(encode)];
      if (value && typeof value === "object") return ["object", Object.entries(value).map(([key, item]) => [key, encode(item)])];
      return ["value", value];
    }
    function decode([tag, value]) {
      if (tag === "undefined") return undefined;
      if (tag === "bigint") return BigInt(value);
      if (tag === "value") return value;
      if (tag === "array") return value.map(decode);
      if (tag === "object") return Object.fromEntries(value.map(([key, item]) => [key, decode(item)]));
      const buffer = Uint8Array.from(value).buffer;
      if (tag === "ArrayBuffer") return buffer;
      if (!/^(?:DataView|(?:Uint|Int|Float)(?:8|16|32|64)(?:Clamped)?Array|Big(?:Uint|Int)64Array)$/.test(tag)) {
        throw new TypeError("Invalid IndexedDB binary value");
      }
      return new global[tag](buffer);
    }
    function persist(name, stores) {
      global.__ract_idb_write(name, JSON.stringify(Array.from(stores, ([key, store]) =>
        [key, store.keyPath, store.autoIncrement, Array.from(store.values, ([key, value]) => [encode(key), encode(value)])])));
    }
    global.IDBKeyRange = class IDBKeyRange {
      constructor(lower, upper, lowerOpen = false, upperOpen = false) {
        Object.assign(this, { lower, upper, lowerOpen, upperOpen });
      }
      static only(key) { return new this(key, key); }
      static lowerBound(key, open) { return new this(key, undefined, open); }
      static upperBound(key, open) { return new this(undefined, key, false, open); }
      static bound(lower, upper, lowerOpen, upperOpen) {
        return new this(lower, upper, lowerOpen, upperOpen);
      }
      includes(key) {
        return (this.lower === undefined || key > this.lower || (!this.lowerOpen && key === this.lower)) &&
          (this.upper === undefined || key < this.upper || (!this.upperOpen && key === this.upper));
      }
    };
    function attachEvents(obj) {
      const map = new Map();
      obj.addEventListener = function (type, fn) {
        if (!fn) return;
        if (!map.has(type)) map.set(type, new Set());
        map.get(type).add(fn);
      };
      obj.removeEventListener = function (type, fn) {
        map.get(type)?.delete(fn);
      };
      obj._fire = function (type, ev) {
        const handler = obj["on" + type];
        if (typeof handler === "function") handler.call(obj, ev);
        const set = map.get(type);
        if (set) {
          for (const fn of Array.from(set)) {
            if (typeof fn === "function") fn.call(obj, ev);
            else if (fn && typeof fn.handleEvent === "function") fn.handleEvent(ev);
          }
        }
      };
      return obj;
    }
    function makeReq(resultFn) {
      const req = attachEvents({ result: undefined, error: null, onsuccess: null, onerror: null, onupgradeneeded: null });
      global.queueMicrotask(function () {
        try {
          req.result = resultFn(req);
          req._fire("success", { target: req });
        } catch (e) {
          req.error = e;
          req._fire("error", { target: req });
        }
      });
      return req;
    }
    function makeStore({ values: storeMap, keyPath, autoIncrement }, tx) {
      const request = (task, write = false) => {
        if (tx?.closed) throw new Error("IndexedDB transaction is closed");
        return makeReq(() => {
          const result = task();
          if (tx && write) tx.dirty = true;
          return result;
        });
      };
      const keys = query => Array.from(storeMap.keys())
        .filter(key => query === undefined || (query instanceof global.IDBKeyRange ? query.includes(key) : key === query))
        .sort((left, right) => left === right ? 0 : typeof left !== typeof right
          ? (typeof left === "number" ? -1 : 1) : (left < right ? -1 : 1));
      const keyOf = (value, key) => {
        const resolved = keyPath == null ? key : keyPath.split(".").reduce((item, part) => item?.[part], value);
        if (resolved !== undefined) return resolved;
        if (autoIncrement) return Math.max(0, ...Array.from(storeMap.keys()).filter(key => typeof key === "number")) + 1;
        throw new Error("IndexedDB object store requires a key");
      };
      return {
        keyPath,
        autoIncrement,
        get: function (k) { return request(function () { return storeMap.get(keys(k)[0]); }); },
        getAll: function (query, count) { return request(() => keys(query).slice(0, count).map(key => storeMap.get(key))); },
        getAllKeys: function (query, count) { return request(() => keys(query).slice(0, count)); },
        put: function (v, k) {
          return request(function () { const key = keyOf(v, k); storeMap.set(key, v); return key; }, true);
        },
        add: function (v, k) {
          return request(function () {
            const key = keyOf(v, k);
            if (storeMap.has(key)) throw new Error("IndexedDB key already exists");
            storeMap.set(key, v);
            return key;
          }, true);
        },
        delete: function (k) { return request(function () { for (const key of keys(k)) storeMap.delete(key); }, true); },
        clear: function () { return request(function () { storeMap.clear(); }, true); },
        openCursor: function (query, direction) {
          let matches;
          let index = 0;
          function next() {
            if (!matches) {
              matches = keys(query);
              if (direction === "prev" || direction === "prevunique") matches.reverse();
            }
            if (index >= matches.length) return null;
            const key = matches[index++];
            return { key, primaryKey: key, value: storeMap.get(key), continue: () => {
              global.queueMicrotask(() => {
                req.result = next();
                req.onsuccess?.({ target: req });
              });
            } };
          }
          const req = request(next);
          return req;
        },
        createIndex: function () { return {}; },
      };
    }
    global.indexedDB = {
      open: function (name) {
        const key = String(name || "default");
        if (!idbDatabases.has(key)) {
          const snapshot = global.__ract_idb_read(key);
          const saved = snapshot == null ? null : JSON.parse(snapshot);
          const stores = new Map(saved?.map(([name, keyPath, autoIncrement, entries]) =>
            [name, { keyPath, autoIncrement, values: new Map(entries.map(([key, value]) => [decode(key), decode(value)])) }]));
          idbDatabases.set(key, { stores, disk: snapshot !== undefined, isNew: !saved });
        }
        const entry = idbDatabases.get(key);
        const stores = entry.stores;
        const db = {
          name: key,
          objectStoreNames: {
            contains: function (n) { return stores.has(String(n)); },
            get length() { return stores.size; },
            item: function (i) { return Array.from(stores.keys())[i] ?? null; },
            [Symbol.iterator]: function () { return stores.keys(); },
          },
          createObjectStore: function (n, options = {}) {
            const sn = String(n);
            if (!stores.has(sn)) stores.set(sn, { values: new Map(), keyPath: options.keyPath ?? null, autoIncrement: !!options.autoIncrement });
            return makeStore(stores.get(sn));
          },
          deleteObjectStore: function (name) { stores.delete(String(name)); },
          transaction: function (names) {
            const tx = attachEvents({
              closed: false,
              dirty: false,
              oncomplete: null,
              onerror: null,
              onabort: null,
              commit: function () { this.closed = true; },
              abort: function () { this.closed = true; this._fire("abort", { target: this }); },
              objectStore: function (n) {
                const sn = String(n);
                if (!stores.has(sn)) throw new Error("Unknown IndexedDB object store");
                return makeStore(stores.get(sn), tx);
              },
            });
            global.setTimeout(function () {
              tx.closed = true;
              try {
                if (entry.disk && tx.dirty) persist(key, stores);
                tx._fire("complete", { target: tx });
              } catch (error) {
                tx.error = error;
                tx._fire("error", { target: tx });
              }
            }, 0);
            return tx;
          },
          close: function () {},
        };
        const req = attachEvents({ result: db, error: null, onsuccess: null, onerror: null, onupgradeneeded: null, transaction: null });
        global.queueMicrotask(function () {
          try {
            if (entry.isNew) {
              req.transaction = db.transaction(Array.from(stores.keys()));
              req._fire("upgradeneeded", { target: req });
              req.transaction = null;
              if (entry.disk) persist(key, stores);
              entry.isNew = false;
            }
            req._fire("success", { target: req });
          } catch (error) {
            req.error = error;
            req._fire("error", { target: req });
          }
        });
        return req;
      },
      deleteDatabase: function (name) {
        return makeReq(function () {
          const key = String(name || "default");
          global.__ract_idb_write(key, "null");
          idbDatabases.delete(key);
        });
      },
    };
  }

  if (typeof global.IntersectionObserver !== "function") {
    global.IntersectionObserver = function IntersectionObserver() {};
    global.IntersectionObserver.prototype.observe = function () {};
    global.IntersectionObserver.prototype.unobserve = function () {};
    global.IntersectionObserver.prototype.disconnect = function () {};
  }
  if (typeof global.MutationObserver !== "function") {
    global.MutationObserver = function MutationObserver() {};
    global.MutationObserver.prototype.observe = function () {};
    global.MutationObserver.prototype.disconnect = function () {};
    global.MutationObserver.prototype.takeRecords = function () { return []; };
  }
  if (typeof global.Event !== "function") {
    global.Event = function Event(type, init) {
      this.type = String(type || "");
      this.bubbles = Boolean(init && init.bubbles);
      this.cancelable = Boolean(init && init.cancelable);
      this.defaultPrevented = false;
      this.preventDefault = function () { this.defaultPrevented = true; };
      this.stopPropagation = function () {};
    };
  }
  if (typeof global.CustomEvent !== "function") {
    global.CustomEvent = function CustomEvent(type, init) {
      global.Event.call(this, type, init);
      this.detail = init && "detail" in init ? init.detail : null;
    };
    global.CustomEvent.prototype = Object.create(global.Event.prototype);
    global.CustomEvent.prototype.constructor = global.CustomEvent;
  }

  global.open = function (url) {
    if (typeof url === "string" && (url.startsWith("http://") || url.startsWith("https://"))) {
      global.__ract_open_external(url);
    }
    return null;
  };

  global.ractOAuth = function (authUrlTemplate, timeoutMs) {
    return new Promise(function (resolve, reject) {
      const id = nextFetchId++;
      fetchCallbacks.set(id, {
        resolve: function (resp) { resp.text().then(resolve, reject); },
        reject: reject,
      });
      global.__ract_oauth_loopback(String(authUrlTemplate || ""), Number(timeoutMs) || 120000, id);
    });
  };

  let nextMediaId = 1;
  global.Audio = function Audio(src) {
    const id = nextMediaId++;
    this._mediaId = id;
    this._src = "";
    this._volume = 1.0;
    this.paused = true;
    this.muted = false;
    this.currentTime = 0;
    if (src) {
      this._src = String(src);
      global.__ract_media_cmd(id, "open", this._src);
    }
  };
  global.Audio.prototype.play = function () {
    this.paused = false;
    global.__ract_media_cmd(this._mediaId, "play", "");
    return Promise.resolve();
  };
  global.Audio.prototype.pause = function () {
    this.paused = true;
    global.__ract_media_cmd(this._mediaId, "pause", "");
  };
  global.Audio.prototype.load = function () {
    if (this._src) global.__ract_media_cmd(this._mediaId, "open", this._src);
  };
  Object.defineProperty(global.Audio.prototype, "src", {
    get: function () { return this._src; },
    set: function (v) {
      this._src = String(v || "");
      if (this._src) global.__ract_media_cmd(this._mediaId, "open", this._src);
    },
  });
  Object.defineProperty(global.Audio.prototype, "volume", {
    get: function () { return this._volume; },
    set: function (v) {
      this._volume = Math.max(0, Math.min(1, Number(v) || 0));
      global.__ract_media_cmd(this._mediaId, "volume", String(this._volume));
    },
  });
})(globalThis);
