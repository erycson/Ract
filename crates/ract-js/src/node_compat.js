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

  const processMod = {
    platform: info.platform,
    arch: info.arch,
    pid: info.pid,
    argv: [],
    env: global.__ract_node_env(),
    cwd() { return info.cwd; },
    nextTick(fn, ...args) { Promise.resolve().then(() => fn(...args)); },
  };

  const modules = {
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
