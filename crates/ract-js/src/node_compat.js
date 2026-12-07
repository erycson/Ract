(function (global) {
  function toHex(bytes) {
    let out = "";
    for (let i = 0; i < bytes.length; i++) {
      out += bytes[i].toString(16).padStart(2, "0");
    }
    return out;
  }

  function fromHex(hex) {
    const clean = String(hex).trim();
    const out = new Uint8Array(Math.floor(clean.length / 2));
    for (let i = 0; i < out.length; i++) {
      out[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16) || 0;
    }
    return out;
  }

  class NodeBuffer extends Uint8Array {
    static isBuffer(v) {
      return v instanceof NodeBuffer;
    }
    static alloc(size, fill) {
      const b = new NodeBuffer(size);
      if (fill !== undefined) b.fill(typeof fill === "string" ? fill.charCodeAt(0) : fill);
      return b;
    }
    static from(input, encoding = "utf8") {
      if (typeof input === "string") {
        const enc = String(encoding).toLowerCase();
        if (enc === "hex") return new NodeBuffer(fromHex(input));
        if (enc === "base64") {
          const bin = global.atob(input);
          const u8 = new NodeBuffer(bin.length);
          for (let i = 0; i < bin.length; i++) u8[i] = bin.charCodeAt(i);
          return u8;
        }
        return new NodeBuffer(new global.TextEncoder().encode(input));
      }
      if (input instanceof ArrayBuffer) return new NodeBuffer(new Uint8Array(input));
      if (ArrayBuffer.isView(input)) {
        return new NodeBuffer(new Uint8Array(input.buffer, input.byteOffset, input.byteLength));
      }
      if (Array.isArray(input)) return new NodeBuffer(input);
      return new NodeBuffer(0);
    }
    static concat(list, totalLength) {
      const len = totalLength !== undefined ? totalLength : list.reduce((a, b) => a + b.length, 0);
      const out = new NodeBuffer(len);
      let off = 0;
      for (const item of list) {
        if (off >= len) break;
        const slice = item.subarray(0, Math.min(item.length, len - off));
        out.set(slice, off);
        off += slice.length;
      }
      return out;
    }
    toString(encoding = "utf8") {
      const enc = String(encoding).toLowerCase();
      if (enc === "hex") return toHex(this);
      if (enc === "base64") {
        let bin = "";
        for (let i = 0; i < this.length; i++) bin += String.fromCharCode(this[i]);
        return global.btoa(bin);
      }
      return new global.TextDecoder().decode(this);
    }
  }

  class EventEmitter {
    constructor() {
      this._events = new Map();
    }
    on(ev, fn) {
      let list = this._events.get(ev);
      if (!list) { list = []; this._events.set(ev, list); }
      list.push(fn);
      return this;
    }
    addListener(ev, fn) { return this.on(ev, fn); }
    once(ev, fn) {
      const wrap = (...args) => { this.off(ev, wrap); fn.apply(this, args); };
      wrap._orig = fn;
      return this.on(ev, wrap);
    }
    off(ev, fn) {
      const list = this._events.get(ev);
      if (!list) return this;
      this._events.set(ev, list.filter(f => f !== fn && f._orig !== fn));
      return this;
    }
    removeListener(ev, fn) { return this.off(ev, fn); }
    removeAllListeners(ev) {
      if (ev === undefined) this._events.clear();
      else this._events.delete(ev);
      return this;
    }
    listeners(ev) { return (this._events.get(ev) || []).slice(); }
    emit(ev, ...args) {
      const list = this._events.get(ev);
      if (!list || list.length === 0) return false;
      for (const fn of list.slice()) fn.apply(this, args);
      return true;
    }
  }

  const info = global.__ract_node_os_info();
  const sep = info.sep;

  function normParts(p) {
    const raw = String(p).replace(/\\/g, "/");
    const parts = raw.split("/");
    const out = [];
    for (const part of parts) {
      if (!part || part === ".") continue;
      if (part === "..") { if (out.length && out[out.length - 1] !== "..") out.pop(); else out.push(".."); }
      else out.push(part);
    }
    return { abs: raw.startsWith("/") || /^[A-Za-z]:\//.test(raw), drive: /^[A-Za-z]:/.test(raw) ? raw.slice(0, 2) : "", out };
  }

  const pathMod = {
    sep,
    delimiter: info.platform === "win32" ? ";" : ":",
    isAbsolute(p) {
      const s = String(p);
      return s.startsWith("/") || s.startsWith("\\") || /^[A-Za-z]:[\\/]/.test(s);
    },
    normalize(p) {
      const n = normParts(p);
      let joined = n.out.join(sep);
      if (n.drive) {
        if (!joined.toLowerCase().startsWith(n.drive.toLowerCase())) joined = n.drive + sep + joined;
      } else if (n.abs) {
        joined = sep + joined;
      }
      return joined || ".";
    },
    join(...segs) {
      return pathMod.normalize(segs.filter(Boolean).join(sep));
    },
    resolve(...segs) {
      let cur = info.cwd;
      for (const s of segs) {
        if (!s) continue;
        cur = pathMod.isAbsolute(s) ? s : cur + sep + s;
      }
      return pathMod.normalize(cur);
    },
    basename(p, ext) {
      const s = String(p).replace(/[\\/]+$/, "");
      const idx = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\"));
      let base = idx >= 0 ? s.slice(idx + 1) : s;
      if (ext && base.endsWith(ext)) base = base.slice(0, -ext.length);
      return base;
    },
    dirname(p) {
      const s = String(p).replace(/[\\/]+$/, "");
      const idx = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\"));
      if (idx < 0) return ".";
      if (idx === 0) return sep;
      return s.slice(0, idx);
    },
    extname(p) {
      const b = pathMod.basename(p);
      const idx = b.lastIndexOf(".");
      return idx > 0 ? b.slice(idx) : "";
    },
  };

  function wrapStat(raw) {
    return {
      size: raw.size,
      mtimeMs: raw.mtimeMs,
      isFile() { return !!raw._isFile; },
      isDirectory() { return !!raw._isDirectory; },
    };
  }

  const fsMod = {
    existsSync(p) { return !!global.__ract_node_fs_exists(String(p)); },
    readFileSync(p, opts) {
      const enc = typeof opts === "string" ? opts : opts && opts.encoding;
      if (enc && String(enc).toLowerCase().startsWith("utf")) {
        return global.__ract_node_fs_read_text(String(p));
      }
      const bytes = global.__ract_node_fs_read_bytes(String(p));
      const buf = new NodeBuffer(bytes);
      return enc ? buf.toString(enc) : buf;
    },
    writeFileSync(p, data) {
      global.__ract_node_fs_write(String(p), data);
    },
    mkdirSync(p, opts) {
      global.__ract_node_fs_mkdir(String(p), !!(opts && opts.recursive));
    },
    readdirSync(p) {
      return global.__ract_node_fs_readdir(String(p));
    },
    statSync(p) {
      return wrapStat(global.__ract_node_fs_stat(String(p)));
    },
    unlinkSync(p) {
      global.__ract_node_fs_unlink(String(p));
    },
    rmSync(p, opts) {
      global.__ract_node_fs_rm(String(p), !!(opts && opts.recursive), !!(opts && opts.force));
    },
    openSync(p, flags) {
      return global.__ract_node_fs_open(String(p), flags == null ? "r" : String(flags));
    },
    // writeSync(fd, buffer[, offset[, length[, position]]]) or writeSync(fd, string[, position])
    writeSync(fd, data, a, b, c) {
      if (typeof data === "string") {
        return global.__ract_node_fs_write_fd(fd, data, typeof a === "number" ? a : -1);
      }
      const bytes = ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : new Uint8Array(data);
      const offset = typeof a === "number" ? a : 0;
      const length = typeof b === "number" ? b : bytes.length - offset;
      return global.__ract_node_fs_write_fd(fd, bytes.subarray(offset, offset + length), typeof c === "number" ? c : -1);
    },
    fsyncSync(fd) { global.__ract_node_fs_fsync(fd); },
    fdatasyncSync(fd) { global.__ract_node_fs_fsync(fd); },
    closeSync(fd) { global.__ract_node_fs_close(fd); },
    renameSync(from, to) { global.__ract_node_fs_rename(String(from), String(to)); },
    realpathSync(p) { return global.__ract_node_fs_realpath(String(p)); },
    chmodSync(p, mode) {
      global.__ract_node_fs_chmod(String(p), typeof mode === "string" ? parseInt(mode, 8) : Number(mode));
    },
    // Node's chown is a no-op on Windows; elsewhere this runtime has no uid/gid model yet.
    chownSync() {},
    promises: {
      readFile: (p, opts) => Promise.resolve().then(() => fsMod.readFileSync(p, opts)),
      writeFile: (p, d) => Promise.resolve().then(() => fsMod.writeFileSync(p, d)),
      mkdir: (p, opts) => Promise.resolve().then(() => fsMod.mkdirSync(p, opts)),
      readdir: (p) => Promise.resolve().then(() => fsMod.readdirSync(p)),
      stat: (p) => Promise.resolve().then(() => fsMod.statSync(p)),
      unlink: (p) => Promise.resolve().then(() => fsMod.unlinkSync(p)),
      rm: (p, opts) => Promise.resolve().then(() => fsMod.rmSync(p, opts)),
    },
  };

  const osMod = {
    EOL: info.eol,
    platform() { return info.platform; },
    arch() { return info.arch; },
    homedir() { return info.homedir; },
    tmpdir() { return info.tmpdir; },
    cpus() { return Array.from({ length: info.cpus }, () => ({ model: "native", speed: 0 })); },
  };

  const cryptoMod = {
    randomBytes(size) { return new NodeBuffer(global.__ract_node_random_bytes(size | 0)); },
    randomUUID() { return global.crypto.randomUUID(); },
    createHash(alg) {
      if (String(alg).toLowerCase() !== "sha256") {
        throw new Error("Unsupported hash algorithm in node:crypto shim: " + alg);
      }
      const chunks = [];
      return {
        update(data, enc) {
          chunks.push(typeof data === "string" ? NodeBuffer.from(data, enc || "utf8") : NodeBuffer.from(data));
          return this;
        },
        digest(enc) {
          const joined = NodeBuffer.concat(chunks);
          const out = new NodeBuffer(global.__ract_node_sha256(joined));
          return enc ? out.toString(enc) : out;
        },
      };
    },
  };

  // Like Node, process is an EventEmitter (libraries hook process.on("exit"), etc.).
  const processMod = Object.assign(new EventEmitter(), {
    platform: info.platform,
    arch: info.arch,
    pid: info.pid,
    argv: [],
    env: global.__ract_node_env(),
    cwd() { return info.cwd; },
    nextTick(fn, ...args) { Promise.resolve().then(() => fn(...args)); },
  });

  function isDeepStrictEqual(a, b) {
    if (Object.is(a, b)) return true;
    if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
    if (Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
    if (a instanceof Date) return a.getTime() === b.getTime();
    if (a instanceof RegExp) return String(a) === String(b);
    if (a instanceof Map || a instanceof Set) {
      if (a.size !== b.size) return false;
      return isDeepStrictEqual(Array.from(a), Array.from(b));
    }
    const ka = Object.keys(a), kb = Object.keys(b);
    if (ka.length !== kb.length) return false;
    for (const k of ka) {
      if (!Object.prototype.hasOwnProperty.call(b, k) || !isDeepStrictEqual(a[k], b[k])) return false;
    }
    return true;
  }

  function inspect(value) {
    if (typeof value === "string") return "'" + value + "'";
    if (typeof value === "function") return "[Function: " + (value.name || "anonymous") + "]";
    if (value instanceof Error) return value.stack || String(value);
    try {
      const seen = new WeakSet();
      return JSON.stringify(value, function (_k, v) {
        if (typeof v === "bigint") return v.toString() + "n";
        if (typeof v === "object" && v !== null) {
          if (seen.has(v)) return "[Circular]";
          seen.add(v);
        }
        return v;
      }) ?? String(value);
    } catch (_) {
      return String(value);
    }
  }

  function format(fmt) {
    const args = Array.prototype.slice.call(arguments, 1);
    let out = typeof fmt === "string"
      ? fmt.replace(/%[sdifjoO%]/g, function (tok) {
          if (tok === "%%") return "%";
          if (!args.length) return tok;
          const v = args.shift();
          if (tok === "%s") return typeof v === "string" ? v : inspect(v);
          if (tok === "%d" || tok === "%i") return String(tok === "%i" ? parseInt(v, 10) : Number(v));
          if (tok === "%f") return String(parseFloat(v));
          return inspect(v);
        })
      : inspect(fmt);
    for (const v of args) out += " " + (typeof v === "string" ? v : inspect(v));
    return out;
  }

  const utilMod = {
    format: format,
    inspect: inspect,
    isDeepStrictEqual: isDeepStrictEqual,
    inherits(ctor, superCtor) {
      Object.setPrototypeOf(ctor.prototype, superCtor.prototype);
      Object.setPrototypeOf(ctor, superCtor);
      ctor.super_ = superCtor;
    },
    promisify(fn) {
      return function () {
        const args = Array.prototype.slice.call(arguments);
        const self = this;
        return new Promise(function (resolve, reject) {
          fn.apply(self, args.concat(function (err, val) { err ? reject(err) : resolve(val); }));
        });
      };
    },
    callbackify(fn) {
      return function () {
        const args = Array.prototype.slice.call(arguments);
        const cb = args.pop();
        fn.apply(this, args).then(function (v) { cb(null, v); }, function (e) { cb(e); });
      };
    },
    deprecate(fn, msg) {
      let warned = false;
      return function () {
        if (!warned) { warned = true; console.warn("DeprecationWarning: " + msg); }
        return fn.apply(this, arguments);
      };
    },
    types: {
      isDate: (v) => v instanceof Date,
      isRegExp: (v) => v instanceof RegExp,
      isPromise: (v) => v instanceof Promise,
      isUint8Array: (v) => v instanceof Uint8Array,
    },
    TextEncoder: global.TextEncoder,
    TextDecoder: global.TextDecoder,
  };

  class AssertionError extends Error {
    constructor(options) {
      super(options.message);
      this.name = "AssertionError";
      this.code = "ERR_ASSERTION";
      this.actual = options.actual;
      this.expected = options.expected;
      this.operator = options.operator;
    }
  }
  function check(ok, message, actual, expected, operator) {
    if (ok) return;
    if (message instanceof Error) throw message;
    throw new AssertionError({
      message: message || inspect(actual) + " " + operator + " " + inspect(expected),
      actual: actual, expected: expected, operator: operator,
    });
  }
  function assertMod(value, message) { check(!!value, message || "The expression evaluated to a falsy value", value, true, "=="); }
  Object.assign(assertMod, {
    AssertionError: AssertionError,
    ok: assertMod,
    equal: (a, b, m) => check(a == b, m, a, b, "=="),
    notEqual: (a, b, m) => check(a != b, m, a, b, "!="),
    strictEqual: (a, b, m) => check(Object.is(a, b), m, a, b, "==="),
    notStrictEqual: (a, b, m) => check(!Object.is(a, b), m, a, b, "!=="),
    deepEqual: (a, b, m) => check(isDeepStrictEqual(a, b), m, a, b, "deepEqual"),
    deepStrictEqual: (a, b, m) => check(isDeepStrictEqual(a, b), m, a, b, "deepStrictEqual"),
    notDeepStrictEqual: (a, b, m) => check(!isDeepStrictEqual(a, b), m, a, b, "notDeepStrictEqual"),
    fail: (m) => check(false, m || "Failed", undefined, undefined, "fail"),
    throws(fn, _expected, m) {
      let threw = false;
      try { fn(); } catch (_) { threw = true; }
      check(threw, typeof _expected === "string" ? _expected : m || "Missing expected exception", undefined, undefined, "throws");
    },
  });
  assertMod.strict = assertMod;

  // Rust raises "CODE: message, syscall 'path'"; expose those parts like Node's SystemError.
  for (const name of Object.keys(fsMod)) {
    const fn = fsMod[name];
    if (typeof fn !== "function" || !name.endsWith("Sync")) continue;
    fsMod[name] = function () {
      try {
        return fn.apply(fsMod, arguments);
      } catch (e) {
        const m = /^([A-Z]+): .*, (\w+) '(.*)'$/.exec(e && e.message);
        if (m) { e.code = m[1]; e.syscall = m[2]; e.path = m[3]; e.errno = -1; }
        throw e;
      }
    };
  }

  // Callback (fs.open(p, cb)) and promise (fs.promises.open) forms of every Sync function.
  for (const name of Object.keys(fsMod)) {
    if (!name.endsWith("Sync") || name === "existsSync") continue;
    const base = name.slice(0, -4);
    const sync = fsMod[name];
    if (!fsMod[base]) {
      fsMod[base] = function () {
        const args = Array.prototype.slice.call(arguments);
        const cb = typeof args[args.length - 1] === "function" ? args.pop() : null;
        Promise.resolve().then(function () {
          let out;
          try { out = sync.apply(fsMod, args); } catch (e) { if (cb) cb(e); return; }
          if (cb) cb(null, out);
        });
      };
    }
    if (!fsMod.promises[base]) {
      fsMod.promises[base] = function () {
        const args = arguments;
        return Promise.resolve().then(function () { return sync.apply(fsMod, args); });
      };
    }
  }
  fsMod.realpathSync.native = fsMod.realpathSync;
  fsMod.realpath.native = fsMod.realpath;

  const modules = {
    util: utilMod,
    // web_apis may install performance after this file runs.
    get perf_hooks() { return { performance: global.performance }; },
    assert: assertMod,
    "assert/strict": assertMod,
    fs: fsMod,
    "fs/promises": fsMod.promises,
    path: pathMod,
    os: osMod,
    crypto: cryptoMod,
    buffer: { Buffer: NodeBuffer },
    events: { EventEmitter },
    process: processMod,
  };

  function ractRequire(specifier) {
    const key = String(specifier).replace(/^node:/, "");
    if (Object.prototype.hasOwnProperty.call(modules, key)) {
      return modules[key];
    }
    throw new Error("Cannot find built-in module: " + specifier);
  }

  global.__ract_require = ractRequire;
  // Opt-in compat layers (e.g. electron_compat.js) add their modules here.
  global.__ract_register_module = function (name, exports) {
    modules[String(name).replace(/^node:/, "")] = exports;
  };
  global.__ract_enable_node_globals = function () {
    if (!global.require) global.require = ractRequire;
    if (!global.Buffer) global.Buffer = NodeBuffer;
    if (!global.process) global.process = processMod;
  };
  if (global.Ract) {
    global.Ract.require = ractRequire;
    global.Ract.Buffer = NodeBuffer;
  }
})(globalThis);
