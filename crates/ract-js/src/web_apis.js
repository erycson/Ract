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
    setItem: function (k, v) {
      const key = String(k);
      if (!global.__ract_storage_set(key, String(v))) {
        throw new global.DOMException("Setting the value of '" + key + "' exceeded the quota.", "QuotaExceededError");
      }
    },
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
        const m = b.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^\/?#]*)([^?#]*)([^#]*)/);
        const origin = m ? m[1] : "http://localhost";
        const bPath = m && m[2] ? m[2] : "/";
        const bQuery = m ? m[3] : "";
        if (raw === "" || raw.startsWith("#")) {
          // A fragment-only reference keeps the base path and query.
          raw = origin + bPath + bQuery + raw;
        } else if (raw.startsWith("?")) {
          raw = origin + bPath + raw;
        } else if (raw.startsWith("/")) {
          raw = origin + raw;
        } else {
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
  // Blob URLs stay mapped to their blob until revoked. fetch("blob:...") reads them back (see the fetch shim below).
  const blobUrls = new Map();
  global.URL.createObjectURL = function (file) {
    if (file && file.__dataUrl) return file.__dataUrl;
    const url = "blob:" + global.crypto.randomUUID();
    blobUrls.set(url, file);
    return url;
  };
  global.URL.revokeObjectURL = function (url) {
    blobUrls.delete(String(url));
  };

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

  // Bytes of one body or Blob part: strings are UTF-8, a view contributes only its own byte range.
  function partBytes(part) {
    if (part instanceof global.Blob) return part._bytes.slice();
    if (part instanceof ArrayBuffer) return new Uint8Array(part.slice(0));
    if (ArrayBuffer.isView(part)) {
      return new Uint8Array(part.buffer.slice(part.byteOffset, part.byteOffset + part.byteLength));
    }
    return new global.TextEncoder().encode(String(part));
  }
  function joinBytes(list) {
    let total = 0;
    for (const bytes of list) total += bytes.length;
    const out = new Uint8Array(total);
    let offset = 0;
    for (const bytes of list) {
      out.set(bytes, offset);
      offset += bytes.length;
    }
    return out;
  }
  // multipart/form-data body with a random boundary, as a browser sends a FormData.
  function formDataInit(form) {
    const random = new Uint8Array(12);
    global.crypto.getRandomValues(random);
    const boundary = "----RactFormBoundary" + Array.from(random, byte => byte.toString(16).padStart(2, "0")).join("");
    const escapeName = text => String(text).replace(/"/g, "%22").replace(/\r/g, "%0D").replace(/\n/g, "%0A");
    const chunks = [];
    for (const [name, value] of form._entries) {
      if (value instanceof global.Blob) {
        const filename = typeof value.name === "string" ? value.name : "blob";
        chunks.push(partBytes("--" + boundary + "\r\nContent-Disposition: form-data; name=\"" + escapeName(name) +
          "\"; filename=\"" + escapeName(filename) + "\"\r\nContent-Type: " + (value.type || "application/octet-stream") + "\r\n\r\n"));
        chunks.push(partBytes(value));
      } else {
        chunks.push(partBytes("--" + boundary + "\r\nContent-Disposition: form-data; name=\"" + escapeName(name) + "\"\r\n\r\n"));
        chunks.push(partBytes(String(value)));
      }
      chunks.push(partBytes("\r\n"));
    }
    chunks.push(partBytes("--" + boundary + "--\r\n"));
    return { bytes: joinBytes(chunks), type: "multipart/form-data; boundary=" + boundary };
  }
  // A request or Response body as bytes, plus the content-type a browser gives it by default.
  function bodyInit(body) {
    if (body == null) return { bytes: null, type: null };
    if (body instanceof global.Blob) return { bytes: partBytes(body), type: body.type || null };
    if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return { bytes: partBytes(body), type: null };
    if (global.URLSearchParams && body instanceof global.URLSearchParams) {
      return { bytes: partBytes(body.toString()), type: "application/x-www-form-urlencoded;charset=UTF-8" };
    }
    if (global.FormData && body instanceof global.FormData) return formDataInit(body);
    return { bytes: partBytes(String(body)), type: "text/plain;charset=UTF-8" };
  }
  // The rejection a fetch gives when its signal aborts.
  function abortError() {
    return new global.DOMException("The operation was aborted.", "AbortError");
  }

  if (typeof global.Blob !== "function") {
    // Blob keeps its bytes, so binary parts, blob() and responseType "blob" are byte-exact.
    global.Blob = function Blob(parts, opts) {
      const o = opts || {};
      this.type = o.type || "";
      this._bytes = joinBytes(Array.isArray(parts) ? parts.map(part => partBytes(part)) : []);
      this.size = this._bytes.length;
    };
    global.Blob.prototype.text = function () {
      return Promise.resolve(new global.TextDecoder().decode(this._bytes));
    };
    global.Blob.prototype.arrayBuffer = function () {
      return Promise.resolve(this._bytes.slice().buffer);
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
    // A Blob given with a filename is stored as a File carrying that name, as browsers do.
    global.FormData.prototype.append = function (k, v, filename) {
      if (filename !== undefined && v instanceof global.Blob) v = new global.File([v], String(filename), { type: v.type });
      this._entries.push([String(k), v]);
    };
    global.FormData.prototype.set = function (k, v, filename) {
      this.delete(k);
      this.append(k, v, filename);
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

  if (typeof global.Intl.DisplayNames !== "function") {
    // shortcut: language names only, English or the language's own name; regions and scripts echo the code, upgrade with ICU data.
    const LANGS = {
      be: ["Belarusian", "беларуская"], cs: ["Czech", "čeština"], cy: ["Welsh", "Cymraeg"], da: ["Danish", "dansk"],
      de: ["German", "Deutsch"], el: ["Greek", "Ελληνικά"], en: ["English", "English"], eo: ["Esperanto", "esperanto"],
      es: ["Spanish", "español"], et: ["Estonian", "eesti"], fa: ["Persian", "فارسی"], fi: ["Finnish", "suomi"],
      fr: ["French", "français"], gl: ["Galician", "galego"], he: ["Hebrew", "עברית"], hr: ["Croatian", "hrvatski"],
      hu: ["Hungarian", "magyar"], hy: ["Armenian", "հայերեն"], id: ["Indonesian", "Indonesia"], is: ["Icelandic", "íslenska"],
      it: ["Italian", "italiano"], ja: ["Japanese", "日本語"], ka: ["Georgian", "ქართული"], ko: ["Korean", "한국어"],
      lo: ["Lao", "ລາວ"], lt: ["Lithuanian", "lietuvių"], lv: ["Latvian", "latviešu"], mg: ["Malagasy", "Malagasy"],
      "nb-no": ["Norwegian Bokmål (Norway)", "norsk bokmål (Norge)"], nb: ["Norwegian Bokmål", "norsk bokmål"],
      nl: ["Dutch", "Nederlands"], pl: ["Polish", "polski"], pt: ["Portuguese", "português"],
      "pt-br": ["Brazilian Portuguese", "português (Brasil)"], ro: ["Romanian", "română"], ru: ["Russian", "русский"],
      sk: ["Slovak", "slovenčina"], sq: ["Albanian", "shqip"], sv: ["Swedish", "svenska"], tr: ["Turkish", "Türkçe"],
      uk: ["Ukrainian", "українська"], vi: ["Vietnamese", "Tiếng Việt"], zh: ["Chinese", "中文"],
      "zh-hans": ["Simplified Chinese", "简体中文"], "zh-hant": ["Traditional Chinese", "繁體中文"],
    };
    const key = c => String(c || "").toLowerCase().replace(/_/g, "-");
    global.Intl.DisplayNames = function DisplayNames(locales, opts) {
      if (!(this instanceof DisplayNames)) throw new TypeError("Constructor Intl.DisplayNames requires 'new'");
      const first = Array.isArray(locales) ? locales[0] : locales;
      this._locale = first ? String(first) : "en-US";
      this._opts = Object.assign({ style: "long", fallback: "code" }, opts);
    };
    global.Intl.DisplayNames.prototype.of = function (code) {
      const k = key(code);
      const entry = this._opts.type === "language" ? LANGS[k] || LANGS[k.split("-")[0]] : undefined;
      if (!entry) return this._opts.fallback === "none" ? undefined : String(code);
      return key(this._locale).split("-")[0] === k.split("-")[0] ? entry[1] : entry[0];
    };
    global.Intl.DisplayNames.prototype.resolvedOptions = function () {
      return Object.assign({ locale: this._locale }, this._opts);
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
      if (init == null) return;
      if (Array.isArray(init)) {
        for (const pair of init) this.append(pair[0], pair[1]);
      } else if (typeof init.forEach === "function") {
        init.forEach((value, key) => this.append(key, value));
      } else {
        for (const key of Object.keys(init)) this.append(key, init[key]);
      }
    };
    // Repeated names are combined with ", " as the Fetch spec requires.
    global.Headers.prototype.append = function (k, v) {
      const key = String(k).toLowerCase();
      const value = String(v);
      this._map.set(key, this._map.has(key) ? this._map.get(key) + ", " + value : value);
    };
    global.Headers.prototype.get = function (k) {
      const key = String(k).toLowerCase();
      return this._map.has(key) ? this._map.get(key) : null;
    };
    global.Headers.prototype.set = function (k, v) { this._map.set(String(k).toLowerCase(), String(v)); };
    global.Headers.prototype.has = function (k) { return this._map.has(String(k).toLowerCase()); };
    global.Headers.prototype.delete = function (k) { this._map.delete(String(k).toLowerCase()); };
    global.Headers.prototype.forEach = function (fn) { this._map.forEach(function (v, k) { fn(v, k); }); };
  }
  if (typeof global.Request !== "function") {
    global.Request = function Request(input, init) {
      const opts = init || {};
      const base = input instanceof global.Request ? input : null;
      this.url = typeof input === "string" ? input : (input && input.url ? input.url : "");
      this.method = String(opts.method || (input && input.method) || "GET").toUpperCase();
      // init headers replace the input's header list, as the Fetch spec says.
      this.headers = new global.Headers(opts.headers !== undefined ? opts.headers : (input && input.headers));
      this.signal = opts.signal || (input && input.signal) || new global.AbortSignal();
      this.body = opts.body !== undefined ? opts.body : (base ? base.body : null);
      if (this.body != null && (this.method === "GET" || this.method === "HEAD")) {
        throw new TypeError("Request with GET/HEAD method cannot have body.");
      }
      const encoded = bodyInit(this.body);
      if (encoded.type && !this.headers.has("content-type")) this.headers.set("content-type", encoded.type);
    };
  }
  // In-flight fetches by request id. fetch and ractOAuth both register here.
  const fetchCbs = new Map();
  let nextFetchId = 1;

  if (typeof global.Response !== "function") {
    // shortcut: the body is read whole, so response.body is always null and streaming reads are unsupported; upgrade when fetch exposes a byte stream.
    global.Response = function Response(body, init) {
      const opts = init || {};
      this.status = opts.status !== undefined ? Number(opts.status) : 200;
      this.statusText = opts.statusText !== undefined ? String(opts.statusText) : "";
      this.ok = this.status >= 200 && this.status < 300;
      this.headers = new global.Headers(opts.headers);
      this.url = "";
      this.redirected = false;
      this.type = "basic";
      this.body = null;
      this.bodyUsed = false;
      const encoded = bodyInit(body);
      if (encoded.type && !this.headers.has("content-type")) this.headers.set("content-type", encoded.type);
      this._body = encoded.bytes || new Uint8Array(0);
    };
    // One read takes the body; a second read of the same body rejects, as in browsers.
    global.Response.prototype._takeBody = function () {
      if (this.bodyUsed) return Promise.reject(new TypeError("Body has already been consumed."));
      this.bodyUsed = true;
      return Promise.resolve(this._body);
    };
    global.Response.prototype.text = function () {
      return this._takeBody().then(bytes => new global.TextDecoder().decode(bytes));
    };
    global.Response.prototype.json = function () {
      return this._takeBody().then(bytes => JSON.parse(new global.TextDecoder().decode(bytes)));
    };
    global.Response.prototype.arrayBuffer = function () {
      return this._takeBody().then(bytes => bytes.slice().buffer);
    };
    global.Response.prototype.blob = function () {
      const type = this.headers.get("content-type") || "";
      return this._takeBody().then(bytes => new global.Blob([bytes], { type }));
    };
    global.Response.prototype.clone = function () {
      if (this.bodyUsed) throw new TypeError("Cannot clone a Response whose body is already used.");
      const copy = new global.Response(this._body.slice(), { status: this.status, statusText: this.statusText, headers: this.headers });
      copy.url = this.url;
      copy.redirected = this.redirected;
      copy.type = this.type;
      return copy;
    };
    // Response.json(data, init): a JSON body, with a JSON content-type unless init sets one.
    global.Response.json = function (data, init) {
      const opts = init || {};
      const headers = new global.Headers(opts.headers);
      if (!headers.has("content-type")) headers.set("content-type", "application/json");
      return new global.Response(JSON.stringify(data), Object.assign({}, opts, { headers }));
    };
    // Response.error(): the network-error response, status 0 and type "error".
    global.Response.error = function () {
      const response = new global.Response(null, { status: 0 });
      response.ok = false;
      response.type = "error";
      return response;
    };
  }

  if (typeof global.fetch !== "function") {
    global.__ract_invoke_fetch_cb = function (id, reply) {
      const entry = fetchCbs.get(id);
      if (!entry) return;
      fetchCbs.delete(id);
      if (entry.detach) entry.detach();
      if (!reply.ok) {
        if (global.__ract_debug) console.log("[RACT_DEBUG][FETCH_ERR]", entry.url, reply.error);
        entry.reject(new TypeError("Failed to fetch: " + reply.error));
        return;
      }
      if (global.__ract_debug) console.log("[RACT_DEBUG][FETCH_OK]", entry.url, reply.status, reply.body.length);
      const pairs = [];
      for (let i = 0; i + 1 < reply.headers.length; i += 2) pairs.push([reply.headers[i], reply.headers[i + 1]]);
      const resp = new global.Response(reply.body, { status: reply.status, statusText: reply.statusText, headers: pairs });
      resp.url = reply.url || entry.url || "";
      resp.redirected = reply.redirected;
      entry.resolve(resp);
    };
    const networkFetch = function fetch(input, init) {
      const url = typeof input === "string" ? input : (input && input.url ? input.url : String(input || ""));
      const opts = init || {};
      // A Request supplies headers, body and signal; each init member, when present, wins over it.
      const request = input instanceof global.Request ? input : null;
      const method = String(opts.method || (input && input.method) || "GET").toUpperCase();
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
          const response = new global.Response(method === "HEAD" ? null : localBody, { status: 200, statusText: "OK", headers });
          response.url = resolved.href;
          return Promise.resolve(response);
        }
      }
      if (/^https?:\/\//i.test(url) && typeof global.__ract_http_fetch === "function") {
        const body = opts.body !== undefined ? opts.body : (request ? request.body : null);
        const signal = opts.signal !== undefined ? opts.signal : (request ? request.signal : null);
        if (signal && signal.aborted) return Promise.reject(abortError());
        if (body != null && (method === "GET" || method === "HEAD")) {
          return Promise.reject(new TypeError("Request with GET/HEAD method cannot have body."));
        }
        const encoded = bodyInit(body);
        const headers = new global.Headers(opts.headers !== undefined ? opts.headers : (request ? request.headers : undefined));
        if (encoded.type && !headers.has("content-type")) headers.set("content-type", encoded.type);
        // Native takes the headers as one flat [name, value, name, value, ...] array.
        const flat = [];
        headers.forEach((value, key) => { flat.push(key, value); });
        if (global.__ract_debug) console.log("[RACT_DEBUG][FETCH_START]", method, url);
        return new Promise(function (resolve, reject) {
          const id = nextFetchId++;
          const entry = { resolve, reject, url, detach: null };
          if (signal) {
            const onAbort = function () {
              if (!fetchCbs.delete(id)) return;
              if (entry.detach) entry.detach();
              global.__ract_http_abort(id);
              reject(abortError());
            };
            signal.addEventListener("abort", onAbort);
            entry.detach = function () { signal.removeEventListener("abort", onAbort); };
          }
          fetchCbs.set(id, entry);
          global.__ract_http_fetch(url, method, flat, encoded.bytes, id);
        });
      }
      const resp404 = new global.Response("", { status: 404, statusText: "Not Found" });
      resp404.url = url;
      return Promise.resolve(resp404);
    };
    // service_worker.js sets __ract_sw_route while a service worker controls this page. It returns null
    // when no controller applies, else a promise of the worker's Response, or undefined to fall through.
    global.__ract_network_fetch = networkFetch;
    // Blob URLs answer from their blob without a service worker or the network, as browsers do.
    const fetchBlobUrl = function (url) {
      const blob = blobUrls.get(url);
      if (!(blob instanceof global.Blob)) return Promise.reject(new TypeError("Failed to fetch"));
      const response = new global.Response(blob, { status: 200, statusText: "OK" });
      response.url = url;
      return Promise.resolve(response);
    };
    // shortcut: only fetch and XHR reach the worker. A <video> source is never loaded, only its poster; <img>, CSS url(), video posters and new Audio() loads all fetch in the page, so the worker sees them.
    global.fetch = function fetch(input, init) {
      const target = typeof input === "string" ? input : (input && input.url ? input.url : "");
      if (target.startsWith("blob:")) return fetchBlobUrl(target);
      const routed = global.__ract_sw_route ? global.__ract_sw_route(input, init) : null;
      if (!routed) return networkFetch(input, init);
      return routed.then(response => response || networkFetch(input, init));
    };
  }

  // Remote <img>, video posters, CSS url() backgrounds and `new Image()`. The bitmaps live in native (bridge_media.rs).
  // This loader owns the element side. Each mount is an element record (runtime.js __ract_image_mount) and keeps its
  // own src, whether its event has been delivered, and whether its load failed. A mount starts a load when its src
  // changes, so a failed URL is retried only by a new mount or a new src, never on every frame.
  if (typeof global.Image !== "function") global.Image = ImageElement;

  const imageMounts = new Map(); // mount id -> mount
  let imageMountSeq = 0;
  const imageWaiting = new Map(); // url -> Set of mounts waiting on that fetch
  const imageInFlight = new Set();
  let imageDue = []; // { mount, url, ok }: events delivered on the next tick

  // The record's host carries the image state a page reads: naturalWidth, naturalHeight and complete.
  function setImageHost(mount, size, complete) {
    const host = mount.record.host;
    host.naturalWidth = size ? size[0] : 0;
    host.naturalHeight = size ? size[1] : 0;
    host.complete = complete;
  }

  // The event fires on the next tick, never during render, as a browser's does.
  function queueImageEvent(mount, url, ok) {
    imageDue.push({ mount, url, ok });
    global.__ract_image_request_flush();
  }

  function startImageFetch(url) {
    let request;
    try {
      request = global.fetch(url);
    } catch (error) {
      request = Promise.reject(error);
    }
    request.then(function (response) {
      if (!response.ok) throw new TypeError("HTTP " + response.status);
      const type = response.headers.get("content-type") || "";
      return response.arrayBuffer().then(function (buffer) {
        global.__ract_image_bytes(url, type, new Uint8Array(buffer));
      });
    }).catch(function () {
      global.__ract_image_failed(url);
    });
  }

  // Joins the fetch of `url`, starting it when nothing is loading it. The mount hears the result in settled.
  function awaitImage(mount, url) {
    let waiting = imageWaiting.get(url);
    if (!waiting) {
      waiting = new Set();
      imageWaiting.set(url, waiting);
    }
    waiting.add(mount);
    if (imageInFlight.has(url)) return;
    imageInFlight.add(url);
    startImageFetch(url);
  }

  // The image mount's src changed (or it is new). A cached bitmap delivers its load event; otherwise it waits on a fetch.
  function setImageSrc(mount, url) {
    if (mount.url === url) return;
    mount.url = url;
    mount.done = null;
    mount.failed = false;
    if (!url) {
      setImageHost(mount, null, false);
      return;
    }
    const size = global.__ract_image_size(url);
    // [] is a public file that did not decode: its error fires now, since a fetch would fail the same way.
    if (size && size.length === 0) {
      mount.failed = true;
      mount.done = url;
      setImageHost(mount, null, true);
      queueImageEvent(mount, url, false);
      return;
    }
    if (size) {
      setImageHost(mount, size, true);
      mount.done = url;
      queueImageEvent(mount, url, true);
      return;
    }
    setImageHost(mount, null, false);
    awaitImage(mount, url);
  }

  // Native settles a fetch: its bitmap is cached (ok) or it failed. Mounts still on that URL hear the result once.
  global.__ract_image_settled = function (url, ok, width, height) {
    imageInFlight.delete(url);
    const waiting = imageWaiting.get(url);
    if (!waiting) return;
    imageWaiting.delete(url);
    for (const mount of waiting) {
      if (!mount.live) continue;
      if (mount.bgUrl === url) mount.bgFailed = !ok;
      if (mount.url !== url) continue;
      mount.failed = !ok;
      setImageHost(mount, ok ? [width, height] : null, true);
      if (mount.done !== url) {
        mount.done = url;
        queueImageEvent(mount, url, ok);
      }
    }
  };

  // Native calls this when events are queued, from a tick. The handler is read now, so the latest onLoad wins.
  global.__ract_image_flush = function () {
    const due = imageDue;
    imageDue = [];
    for (const { mount, url, ok } of due) {
      if (!mount.live || mount.url !== url) continue;
      const props = mount.record.props;
      const handler = props ? (ok ? props.onLoad : props.onError) : null;
      if (typeof handler !== "function") continue;
      // The target is the element's host, so e.currentTarget.onerror = null and similar writes reach the element.
      const target = mount.record.host;
      const event = new global.Event(ok ? "load" : "error");
      event.target = target;
      event.currentTarget = target;
      try {
        handler.call(target, event);
      } catch (e) {
        global.__ract_console("error", (e && e.stack) ? (String(e) + "\n" + e.stack) : String(e));
      }
    }
  };

  // A mount per element record, made by runtime.js commit and dropped when the element unmounts.
  global.__ract_image_mount = function (record) {
    const id = ++imageMountSeq;
    imageMounts.set(id, {
      record,
      live: true,
      image: false,
      url: null,
      done: null,
      failed: false,
      bgUrl: null,
      bgFailed: false,
    });
    return id;
  };

  global.__ract_image_unmount = function (id) {
    const mount = imageMounts.get(id);
    if (!mount) return;
    imageMounts.delete(id);
    mount.live = false;
    mount.record = null;
  };

  // Commit gives each img, Image and video its src (or poster) after the tree is laid out. Unchanged srcs cost one compare.
  global.__ract_image_src = function (id, url) {
    const mount = imageMounts.get(id);
    if (!mount) return;
    mount.image = true;
    setImageSrc(mount, url);
  };

  // Render found no bitmap for `url` on this mount. That happens while it loads, after a failure, or when the cache
  // evicted an image that was not drawn in the last frame. A mount fetches once per failure: it retries only after a
  // new mount or a new URL, so a broken image is not refetched on every frame.
  global.__ract_image_miss = function (id, url) {
    const mount = imageMounts.get(id);
    if (!mount) return;
    if (mount.url === url) {
      if (!mount.failed) awaitImage(mount, url);
      return;
    }
    if (mount.bgUrl !== url) {
      mount.bgUrl = url;
      mount.bgFailed = false;
    }
    if (!mount.bgFailed) awaitImage(mount, url);
  };

  // `new Image()` is an <img> that no tree mounts. Its src setter runs the same load, and its load or error event fires
  // on the next tick, as a browser's does.
  function ImageElement(width, height) {
    const self = this;
    this.onload = null;
    this.onerror = null;
    this.naturalWidth = 0;
    this.naturalHeight = 0;
    this.complete = true;
    if (width !== undefined) this.width = width;
    if (height !== undefined) this.height = height;
    const props = {
      get onLoad() { return self.onload; },
      get onError() { return self.onerror; },
    };
    const mount = {
      record: { host: this, props },
      live: true,
      image: true,
      url: null,
      done: null,
      failed: false,
      bgUrl: null,
      bgFailed: false,
    };
    let src = "";
    Object.defineProperty(this, "src", {
      configurable: true,
      enumerable: true,
      get() { return src; },
      set(value) {
        src = String(value);
        // A set src always loads, even the same URL again, as a browser's does.
        mount.url = null;
        setImageSrc(mount, src);
      },
    });
  }


  if (typeof global.XMLHttpRequest !== "function") {
    // Event dispatch for XMLHttpRequest and its upload object. This runtime has no global EventTarget.
    class XMLHttpRequestEventTarget {
      constructor() {
        this._listeners = new Map();
      }
      addEventListener(type, listener) {
        if (!listener) return;
        const key = String(type);
        if (!this._listeners.has(key)) this._listeners.set(key, new Set());
        this._listeners.get(key).add(listener);
      }
      removeEventListener(type, listener) {
        this._listeners.get(String(type))?.delete(listener);
      }
      dispatchEvent(event) {
        event.target = this;
        event.currentTarget = this;
        // A throwing handler must not stop the request state machine, so report it as a browser does.
        const run = listener => {
          try {
            if (typeof listener === "function") listener.call(this, event);
            else if (listener && typeof listener.handleEvent === "function") listener.handleEvent(event);
          } catch (error) {
            global.console.error(error);
          }
        };
        const handler = this["on" + event.type];
        if (typeof handler === "function") run(handler);
        const listeners = this._listeners.get(event.type);
        if (listeners) {
          for (const listener of Array.from(listeners)) {
            if (listeners.has(listener)) run(listener);
          }
        }
        return !event.defaultPrevented;
      }
    }

    // shortcut: fetch exposes no request-body progress, so upload listeners never fire; upgrade when native_http_fetch streams request bodies.
    class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {}

    const invalidStateError = message => new global.DOMException(message, "InvalidStateError");

    // Basic credentials need base64 of UTF-8 bytes. btoa is not part of this runtime.
    function base64Utf8(text) {
      const bytes = new global.TextEncoder().encode(text);
      const chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
      let out = "";
      for (let i = 0; i < bytes.length; i += 3) {
        const n = (bytes[i] << 16) | ((bytes[i + 1] || 0) << 8) | (bytes[i + 2] || 0);
        out += chars[(n >> 18) & 63] + chars[(n >> 12) & 63] +
          (i + 1 < bytes.length ? chars[(n >> 6) & 63] : "=") +
          (i + 2 < bytes.length ? chars[n & 63] : "=");
      }
      return out;
    }

    class XMLHttpRequest extends XMLHttpRequestEventTarget {
      constructor() {
        super();
        for (const name of ["onreadystatechange", "onloadstart", "onprogress", "onload", "onerror", "onabort", "ontimeout", "onloadend"]) {
          this[name] = null;
        }
        this.timeout = 0;
        this.withCredentials = false;
        this._upload = new XMLHttpRequestUpload();
        this._readyState = 0;
        this._status = 0;
        this._statusText = "";
        this._responseURL = "";
        this._responseType = "";
        this._text = "";
        this._body = null;
        this._headers = [];
        this._method = "GET";
        this._rawUrl = "";
        this._url = "";
        this._requestHeaders = new Map();
        this._mimeOverride = null;
        this._sending = false;
        this._active = null;
        this._controller = null;
        this._timer = null;
      }

      get readyState() { return this._readyState; }
      get status() { return this._status; }
      get statusText() { return this._statusText; }
      get responseURL() { return this._responseURL; }
      get upload() { return this._upload; }

      get responseType() { return this._responseType; }
      set responseType(value) {
        if (this._readyState === 3 || this._readyState === 4) {
          throw invalidStateError("responseType cannot change while the response is loading");
        }
        const type = String(value);
        // shortcut: 'document' responses need an XML parser, which this runtime lacks; upgrade with a parser binding.
        if (type === "document") {
          throw new global.DOMException("XMLHttpRequest responseType 'document' is not supported in Ract", "NotSupportedError");
        }
        const allowed = ["", "text", "json", "arraybuffer"];
        if (typeof global.Blob === "function") allowed.push("blob");
        if (allowed.includes(type)) this._responseType = type;
      }

      get responseText() {
        if (this._responseType !== "" && this._responseType !== "text") {
          throw invalidStateError("responseText is only available when responseType is '' or 'text'");
        }
        return this._text;
      }

      get response() {
        const type = this._responseType;
        if (type === "" || type === "text") return this._text;
        if (this._readyState !== 4 || this._body === null) return null;
        if (type === "json") {
          try { return JSON.parse(this._text); } catch (_) { return null; }
        }
        if (type === "arraybuffer") return this._body.slice().buffer;
        return new global.Blob([this._body], { type: this.getResponseHeader("content-type") || "" });
      }

      overrideMimeType(mime) {
        if (this._readyState === 3 || this._readyState === 4) {
          throw invalidStateError("overrideMimeType cannot be called while the response is loading");
        }
        // shortcut: the override is stored but not applied, because bodies always decode as UTF-8; upgrade when decoding honours charset.
        this._mimeOverride = String(mime);
      }

      open(method, url, async = true, user, password) {
        const name = String(method);
        if (!/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(name)) {
          throw new global.DOMException("'" + name + "' is not a valid HTTP method", "SyntaxError");
        }
        if (!async) {
          // shortcut: fetch only runs asynchronously, so blocking requests are refused; upgrade when a native request can block.
          throw new global.DOMException("synchronous XMLHttpRequest is not supported in Ract", "InvalidAccessError");
        }
        const upper = name.toUpperCase();
        this._method = ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"].includes(upper) ? upper : name;
        this._rawUrl = String(url);
        this._url = new global.URL(this._rawUrl, global.location?.href || "http://localhost/").href;
        this._release();
        this._requestHeaders = new Map();
        if (user != null || password != null) {
          this._requestHeaders.set("authorization", {
            name: "Authorization",
            value: "Basic " + base64Utf8((user ?? "") + ":" + (password ?? "")),
          });
        }
        this._status = 0;
        this._statusText = "";
        this._responseURL = "";
        this._headers = [];
        this._text = "";
        this._body = null;
        this._setReadyState(1);
      }

      setRequestHeader(name, value) {
        if (this._readyState !== 1 || this._sending) {
          throw invalidStateError("setRequestHeader() needs an opened request that has not been sent");
        }
        const key = String(name).toLowerCase();
        const text = String(value);
        const previous = this._requestHeaders.get(key);
        this._requestHeaders.set(key, previous
          ? { name: previous.name, value: previous.value + ", " + text }
          : { name: String(name), value: text });
      }

      send(body) {
        if (this._readyState !== 1 || this._sending) {
          throw invalidStateError("send() needs an opened request that has not been sent");
        }
        const method = this._method;
        const payload = method === "GET" || method === "HEAD" || body == null ? null : body;
        const token = {};
        this._active = token;
        this._sending = true;
        this._fire("loadstart");
        if (this._active !== token) return; // aborted from a loadstart listener
        const headers = {};
        for (const header of this._requestHeaders.values()) headers[header.name] = header.value;
        const controller = typeof global.AbortController === "function" ? new global.AbortController() : null;
        this._controller = controller;
        const timeout = Number(this.timeout) || 0;
        if (timeout > 0) {
          this._timer = global.setTimeout(() => {
            this._timer = null;
            this._fail(token, "timeout");
          }, timeout);
        }
        // The raw URL goes to fetch, not the resolved one: fetch then answers a missing local file with 404 instead of a network request.
        global.fetch(this._rawUrl, { method, headers, body: payload, signal: controller ? controller.signal : undefined })
          .then(response => this._onResponse(token, response))
          .catch(() => this._fail(token, "error"));
      }

      abort() {
        if (this._active && this._readyState >= 1 && this._readyState <= 3) {
          this._fail(this._active, "abort");
        } else if (this._readyState === 4) {
          this._readyState = 0;
          this._status = 0;
          this._statusText = "";
          this._responseURL = "";
          this._headers = [];
          this._text = "";
          this._body = null;
        }
      }

      getResponseHeader(name) {
        const key = String(name).toLowerCase();
        const values = this._headers.filter(([headerName]) => headerName === key).map(([, value]) => value);
        return values.length ? values.join(", ") : null;
      }

      getAllResponseHeaders() {
        return this._headers.map(([key, value]) => key + ": " + value + "\r\n").join("");
      }

      _onResponse(token, response) {
        if (this._active !== token) return;
        this._status = response.status;
        this._statusText = response.statusText;
        this._responseURL = response.url || this._url;
        this._headers = [];
        if (response.headers) {
          response.headers.forEach((value, key) => this._headers.push([String(key).toLowerCase(), String(value)]));
        }
        this._setReadyState(2);
        if (this._active !== token) return;
        this._setReadyState(3);
        if (this._active !== token) return;
        response.arrayBuffer().then(buffer => {
          if (this._active !== token) return;
          const size = buffer.byteLength;
          this._body = new Uint8Array(buffer);
          this._text = new global.TextDecoder().decode(this._body);
          this._fire("progress", size, size, true);
          if (this._active !== token) return;
          this._release();
          this._setReadyState(4);
          this._fire("load", size, size, true);
          this._fire("loadend", size, size, true);
        }).catch(() => this._fail(token, "error"));
      }

      // Request error steps: a network error, abort or timeout ends the request with status 0.
      _fail(token, type) {
        if (this._active !== token) return;
        this._release();
        this._status = 0;
        this._statusText = "";
        this._responseURL = "";
        this._headers = [];
        this._text = "";
        this._body = null;
        this._setReadyState(4);
        this._fire(type);
        this._fire("loadend");
      }

      // Forgets the in-flight request without events. Aborting the signal is what fetch would honour.
      _release() {
        this._active = null;
        this._sending = false;
        if (this._controller) {
          this._controller.abort();
          this._controller = null;
        }
        if (this._timer !== null) {
          global.clearTimeout(this._timer);
          this._timer = null;
        }
      }

      _setReadyState(state) {
        this._readyState = state;
        this._fire("readystatechange");
      }

      _fire(type, loaded = 0, total = 0, lengthComputable = false) {
        const event = new global.Event(type);
        event.loaded = loaded;
        event.total = total;
        event.lengthComputable = lengthComputable;
        this.dispatchEvent(event);
      }
    }

    for (const [name, value] of Object.entries({ UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 })) {
      Object.defineProperty(XMLHttpRequest, name, { value, enumerable: true });
      Object.defineProperty(XMLHttpRequest.prototype, name, { value, enumerable: true });
    }
    global.XMLHttpRequest = XMLHttpRequest;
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
      fetchCbs.set(id, {
        resolve: function (resp) { resp.text().then(resolve, reject); },
        reject: reject,
      });
      global.__ract_oauth_loopback(String(authUrlTemplate || ""), Number(timeoutMs) || 120000, id);
    });
  };

  // Audio (HTMLAudioElement) is implemented in audio.js on the audio engine.
})(globalThis);
