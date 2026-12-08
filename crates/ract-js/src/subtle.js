// WebCrypto SubtleCrypto over the RustCrypto natives in subtle.rs.
// Implemented: digest (SHA-1/256/384/512), HMAC, AES-CTR/CBC/GCM (128/192/256-bit keys),
// PBKDF2 and HKDF (deriveBits, deriveKey), importKey/exportKey (raw, jwk), generateKey.
// shortcut: RSA-OAEP, RSASSA-PKCS1-v1_5, RSA-PSS, ECDSA, ECDH, Ed25519, X25519, AES-KW,
// wrapKey/unwrapKey, and the spki/pkcs8 key formats reject with NotSupportedError.
// Add one when a caller needs it.
(function (global) {
  "use strict";

  const natives = {
    digest: global.__ract_subtle_digest,
    hmacSign: global.__ract_subtle_hmac_sign,
    hmacVerify: global.__ract_subtle_hmac_verify,
    aesCtr: global.__ract_subtle_aes_ctr,
    aesCbc: global.__ract_subtle_aes_cbc,
    aesGcm: global.__ract_subtle_aes_gcm,
    pbkdf2: global.__ract_subtle_pbkdf2,
    hkdf: global.__ract_subtle_hkdf,
  };

  const SHA_BLOCK_BITS = { "SHA-1": 512, "SHA-256": 512, "SHA-384": 1024, "SHA-512": 1024 };
  const HMAC_JWK_ALG = { "SHA-1": "HS1", "SHA-256": "HS256", "SHA-384": "HS384", "SHA-512": "HS512" };
  const SHA = Object.keys(SHA_BLOCK_BITS);
  const AES = ["AES-CTR", "AES-CBC", "AES-GCM"];
  const SECRET = [...AES, "HMAC"];
  const DERIVABLE = ["PBKDF2", "HKDF"];
  const IMPORTABLE = [...SECRET, ...DERIVABLE];
  const FORMATS = ["raw", "pkcs8", "spki", "jwk"];
  const USAGES = ["encrypt", "decrypt", "sign", "verify", "deriveKey", "deriveBits", "wrapKey", "unwrapKey"];
  const FAMILY_USAGES = {
    AES: ["encrypt", "decrypt", "wrapKey", "unwrapKey"],
    HMAC: ["sign", "verify"],
    PBKDF2: ["deriveKey", "deriveBits"],
    HKDF: ["deriveKey", "deriveBits"],
  };
  const AES_BITS = [128, 192, 256];
  const AES_BYTES = [16, 24, 32];
  const GCM_TAG_BITS = [32, 64, 96, 104, 112, 120, 128];
  const keyState = new WeakMap();

  function dom(name, message) {
    return new global.DOMException(message, name);
  }

  // Natives throw "<DOMException name>: <detail>". Surface that as a DOMException.
  function native(fn, ...args) {
    try {
      return fn(...args);
    } catch (e) {
      const m = /^([A-Za-z]+): ([\s\S]*)$/.exec(String(e && e.message));
      if (m) throw dom(m[1], m[2]);
      throw e;
    }
  }

  // BufferSource -> private Uint8Array copy of exactly the viewed bytes.
  function bytesOf(src, what) {
    if (src instanceof ArrayBuffer) return new Uint8Array(src).slice();
    if (ArrayBuffer.isView(src)) return new Uint8Array(src.buffer, src.byteOffset, src.byteLength).slice();
    throw new TypeError(`${what} must be a BufferSource`);
  }

  function paramsOf(alg) {
    return alg !== null && typeof alg === "object" ? alg : {};
  }

  function requireMember(params, prop) {
    if (params[prop] === undefined) throw new TypeError(`${prop} is required`);
    return params[prop];
  }

  function nameOf(alg) {
    const name = typeof alg === "string" ? alg : alg !== null && typeof alg === "object" ? alg.name : undefined;
    if (typeof name !== "string") throw new TypeError("algorithm must be a string or an object with a name");
    return name;
  }

  // Case-insensitive match against the supported names. Anything else is NotSupportedError.
  function normalize(alg, supported) {
    const name = nameOf(alg);
    const hit = supported.find((n) => n.toUpperCase() === name.toUpperCase());
    if (!hit) throw dom("NotSupportedError", `unsupported algorithm: ${name}`);
    return hit;
  }

  const familyOf = (name) => (name.startsWith("AES-") ? "AES" : name);

  function checkUsages(usages, family) {
    const list = Array.from(usages);
    for (const u of list) {
      if (!USAGES.includes(u)) throw new TypeError(`invalid key usage: ${u}`);
    }
    if (list.length === 0 || list.some((u) => !FAMILY_USAGES[family].includes(u))) {
      throw dom("SyntaxError", `invalid key usages for ${family}`);
    }
    return [...new Set(list)];
  }

  function jwkAlgOf(name, byteLength, hash) {
    return familyOf(name) === "AES" ? `A${byteLength * 8}${name.slice(4)}` : HMAC_JWK_ALG[hash];
  }

  const B64URL = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

  function b64uEncode(bytes) {
    let out = "";
    for (let i = 0; i < bytes.length; i += 3) {
      const n = (bytes[i] << 16) | ((bytes[i + 1] || 0) << 8) | (bytes[i + 2] || 0);
      const rest = bytes.length - i;
      out += B64URL[(n >> 18) & 63] + B64URL[(n >> 12) & 63];
      if (rest > 1) out += B64URL[(n >> 6) & 63];
      if (rest > 2) out += B64URL[n & 63];
    }
    return out;
  }

  function b64uDecode(s) {
    if (!/^[A-Za-z0-9_-]*$/.test(s) || s.length % 4 === 1) throw dom("DataError", "invalid base64url");
    const out = new Uint8Array(Math.floor((s.length * 3) / 4));
    let acc = 0;
    let bits = 0;
    let o = 0;
    for (const ch of s) {
      acc = (acc << 6) | B64URL.indexOf(ch);
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out[o++] = (acc >> bits) & 0xff;
      }
    }
    return out;
  }

  // jwk -> raw key bytes, with the JWK consistency rules from the WebCrypto spec.
  function jwkBytes(jwk, name, hash, usages, extractable) {
    if (jwk === null || typeof jwk !== "object") throw new TypeError("keyData must be a JsonWebKey for jwk format");
    if (jwk.kty !== "oct" || typeof jwk.k !== "string") throw dom("DataError", "jwk must be an oct key with k");
    if (jwk.ext === false && extractable) throw dom("DataError", "jwk is not extractable");
    if (
      jwk.key_ops !== undefined &&
      !(Array.isArray(jwk.key_ops) && usages.every((u) => jwk.key_ops.includes(u)))
    ) {
      throw dom("DataError", "jwk key_ops do not allow the requested usages");
    }
    if (jwk.use !== undefined && jwk.use !== (familyOf(name) === "AES" ? "enc" : "sig")) {
      throw dom("DataError", "jwk use does not match the algorithm");
    }
    const raw = b64uDecode(jwk.k);
    if (jwk.alg !== undefined && jwk.alg !== jwkAlgOf(name, raw.length, hash)) {
      throw dom("DataError", "jwk alg does not match the algorithm");
    }
    return raw;
  }

  // Key state is private: a WeakMap, so CryptoKey never exposes the raw bytes directly.
  function stateOf(key) {
    const s = keyState.get(key);
    if (!s) throw new TypeError("key is not a CryptoKey");
    return s;
  }

  // The key must be of exactly this algorithm and allow this usage.
  function usableKey(key, name, usage) {
    const s = stateOf(key);
    if (s.algorithm.name !== name) throw dom("InvalidAccessError", `key is not ${name}`);
    if (!s.usages.includes(usage)) throw dom("InvalidAccessError", `key does not allow ${usage}`);
    return s;
  }

  function secretKey(name, raw, extractable, usages, hash) {
    const algorithm = { name };
    if (familyOf(name) === "AES") algorithm.length = raw.length * 8;
    if (name === "HMAC") {
      algorithm.length = raw.length * 8;
      algorithm.hash = { name: hash };
    }
    const key = Object.create(CryptoKey.prototype);
    keyState.set(key, { type: "secret", extractable, algorithm, usages, raw });
    return key;
  }

  // raw bytes -> secret key, applying per-algorithm length rules. `length` is the HMAC
  // importKey/deriveKey option: the key is the first `length` bits of the data.
  function importRaw(name, raw, extractable, usages, hash, length) {
    if (familyOf(name) === "AES") {
      if (!AES_BYTES.includes(raw.length)) {
        throw dom("DataError", "AES key must be 128, 192 or 256 bits");
      }
      return secretKey(name, raw, extractable, usages, null);
    }
    if (name === "HMAC") {
      let key = raw;
      if (length !== undefined) {
        if (!Number.isInteger(length) || length <= 0 || length % 8 || length > raw.length * 8) {
          throw dom("DataError", "invalid HMAC key length");
        }
        key = raw.slice(0, length / 8);
      }
      if (key.length === 0) throw dom("DataError", "HMAC key must not be empty");
      return secretKey(name, key, extractable, usages, hash);
    }
    return secretKey(name, raw, extractable, usages, null);
  }

  // Derives `bits` of output. Callers check usages; lengths must be positive multiples of 8.
  function deriveRaw(name, params, key, bits) {
    if (!Number.isInteger(bits) || bits <= 0 || bits % 8) {
      throw dom("OperationError", "length must be a positive multiple of 8");
    }
    const hash = normalize(params.hash, SHA);
    if (name === "PBKDF2") {
      const iterations = params.iterations;
      if (!Number.isInteger(iterations) || iterations < 0 || iterations > 4294967295) {
        throw new TypeError("iterations must be an unsigned long");
      }
      if (iterations === 0) throw dom("OperationError", "iterations must be non-zero");
      const salt = bytesOf(requireMember(params, "salt"), "salt");
      return native(natives.pbkdf2, hash, key.raw, salt, iterations, bits / 8);
    }
    const salt = bytesOf(requireMember(params, "salt"), "salt");
    const info = bytesOf(requireMember(params, "info"), "info");
    return native(natives.hkdf, hash, key.raw, salt, info, bits / 8);
  }

  function cipher(encrypt, algorithm, key, data) {
    const name = normalize(algorithm, AES);
    const s = usableKey(key, name, encrypt ? "encrypt" : "decrypt");
    const params = paramsOf(algorithm);
    const input = bytesOf(data, "data");
    if (name === "AES-CTR") {
      const bits = params.length;
      if (!(bits >= 0 && bits <= 255)) throw new TypeError("length must be an octet");
      const counter = bytesOf(requireMember(params, "counter"), "counter");
      return native(natives.aesCtr, s.raw, counter, bits, input);
    }
    if (name === "AES-CBC") {
      const iv = bytesOf(requireMember(params, "iv"), "iv");
      return native(natives.aesCbc, encrypt, s.raw, iv, input);
    }
    const iv = bytesOf(requireMember(params, "iv"), "iv");
    const aad = params.additionalData == null ? new Uint8Array(0) : bytesOf(params.additionalData, "additionalData");
    const tagBits = params.tagLength === undefined ? 128 : params.tagLength;
    if (!GCM_TAG_BITS.includes(tagBits)) throw dom("OperationError", "invalid tagLength");
    return native(natives.aesGcm, encrypt, s.raw, iv, aad, tagBits, input);
  }

  class CryptoKey {
    constructor() {
      throw new TypeError("Illegal constructor");
    }

    get type() {
      return stateOf(this).type;
    }

    get extractable() {
      return stateOf(this).extractable;
    }

    get algorithm() {
      const a = stateOf(this).algorithm;
      return a.hash ? { ...a, hash: { ...a.hash } } : { ...a };
    }

    get usages() {
      return stateOf(this).usages.slice();
    }
  }

  class SubtleCrypto {
    async digest(algorithm, data) {
      const name = normalize(algorithm, SHA);
      return native(natives.digest, name, bytesOf(data, "data"));
    }

    async importKey(format, keyData, algorithm, extractable, keyUsages) {
      if (!FORMATS.includes(format)) throw new TypeError(`invalid key format: ${format}`);
      if (format === "spki" || format === "pkcs8") throw dom("NotSupportedError", `${format} keys are not supported`);
      const name = normalize(algorithm, IMPORTABLE);
      const family = familyOf(name);
      if (DERIVABLE.includes(name)) {
        if (format !== "raw") throw dom("NotSupportedError", `${name} keys must be imported as raw`);
        if (extractable) throw dom("SyntaxError", `${name} keys cannot be extractable`);
      }
      const usages = checkUsages(keyUsages, family);
      const params = paramsOf(algorithm);
      const hash = name === "HMAC" ? normalize(params.hash, SHA) : null;
      const raw = format === "raw" ? bytesOf(keyData, "keyData") : jwkBytes(keyData, name, hash, usages, extractable);
      return importRaw(name, raw, Boolean(extractable), usages, hash, params.length);
    }

    async exportKey(format, key) {
      if (!FORMATS.includes(format)) throw new TypeError(`invalid key format: ${format}`);
      if (format === "spki" || format === "pkcs8") throw dom("NotSupportedError", `${format} keys are not supported`);
      const s = stateOf(key);
      if (!s.extractable) throw dom("InvalidAccessError", "key is not extractable");
      if (format === "raw") return new Uint8Array(s.raw).buffer;
      const hash = s.algorithm.hash ? s.algorithm.hash.name : null;
      return {
        kty: "oct",
        k: b64uEncode(s.raw),
        alg: jwkAlgOf(s.algorithm.name, s.raw.length, hash),
        key_ops: s.usages.slice(),
        ext: true,
      };
    }

    async generateKey(algorithm, extractable, keyUsages) {
      const name = normalize(algorithm, SECRET);
      const family = familyOf(name);
      const usages = checkUsages(keyUsages, family);
      const params = paramsOf(algorithm);
      let bits;
      let hash = null;
      if (family === "AES") {
        if (typeof params.length !== "number") throw new TypeError("length is required");
        bits = params.length;
        if (!AES_BITS.includes(bits)) throw dom("OperationError", "AES key length must be 128, 192 or 256");
      } else {
        hash = normalize(params.hash, SHA);
        bits = params.length === undefined ? SHA_BLOCK_BITS[hash] : params.length;
        if (!Number.isInteger(bits) || bits <= 0 || bits % 8) {
          throw dom("OperationError", "HMAC key length must be a positive multiple of 8");
        }
      }
      const raw = new Uint8Array(bits / 8);
      for (let off = 0; off < raw.length; off += 65536) {
        global.crypto.getRandomValues(raw.subarray(off, Math.min(raw.length, off + 65536)));
      }
      return secretKey(name, raw, Boolean(extractable), usages, hash);
    }

    async sign(algorithm, key, data) {
      normalize(algorithm, ["HMAC"]);
      const s = usableKey(key, "HMAC", "sign");
      return native(natives.hmacSign, s.algorithm.hash.name, s.raw, bytesOf(data, "data"));
    }

    async verify(algorithm, key, signature, data) {
      normalize(algorithm, ["HMAC"]);
      const s = usableKey(key, "HMAC", "verify");
      return native(
        natives.hmacVerify,
        s.algorithm.hash.name,
        s.raw,
        bytesOf(signature, "signature"),
        bytesOf(data, "data"),
      );
    }

    async encrypt(algorithm, key, data) {
      return cipher(true, algorithm, key, data);
    }

    async decrypt(algorithm, key, data) {
      return cipher(false, algorithm, key, data);
    }

    async deriveBits(algorithm, baseKey, length) {
      const name = normalize(algorithm, DERIVABLE);
      const s = usableKey(baseKey, name, "deriveBits");
      return deriveRaw(name, paramsOf(algorithm), s, length);
    }

    async deriveKey(algorithm, baseKey, derivedKeyType, extractable, keyUsages) {
      const name = normalize(algorithm, DERIVABLE);
      const s = usableKey(baseKey, name, "deriveKey");
      const target = normalize(derivedKeyType, SECRET);
      const family = familyOf(target);
      const usages = checkUsages(keyUsages, family);
      const params = paramsOf(derivedKeyType);
      let bits;
      let hash = null;
      if (family === "AES") {
        bits = params.length;
        if (!AES_BITS.includes(bits)) throw dom("OperationError", "AES key length must be 128, 192 or 256");
      } else {
        hash = normalize(params.hash, SHA);
        bits = params.length === undefined ? SHA_BLOCK_BITS[hash] : params.length;
      }
      const raw = new Uint8Array(deriveRaw(name, paramsOf(algorithm), s, bits));
      return importRaw(target, raw, Boolean(extractable), usages, hash, params.length);
    }

    // shortcut: wrapKey/unwrapKey need AES-KW or another wrapping algorithm; not implemented.
    async wrapKey() {
      throw dom("NotSupportedError", "wrapKey is not supported");
    }

    async unwrapKey() {
      throw dom("NotSupportedError", "unwrapKey is not supported");
    }
  }

  global.crypto.subtle = new SubtleCrypto();
  global.SubtleCrypto = SubtleCrypto;
  global.CryptoKey = CryptoKey;
})(globalThis);
