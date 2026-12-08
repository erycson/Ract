//! Native primitives behind `crypto.subtle` (driven by `subtle.js`).
//!
//! Every function is synchronous and takes or returns bytes. WebCrypto argument rules
//! (algorithm names, usages, key formats, key state) live in `subtle.js`; this file only
//! enforces what the primitives themselves need. Failures throw an `Error` whose message
//! is `"<DOMException name>: <detail>"`, which `subtle.js` turns into a DOMException.

use aes::cipher::{Block, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use ghash::universal_hash::UniversalHash;
use ghash::{GHash, Key as GhashKey};
use hmac::{Hmac, Mac};
use rquickjs::function::Func;
use rquickjs::{ArrayBuffer, Ctx, Result as QjsResult, TypedArray, Value};
use sha2::Digest;

use crate::qjs::{format_error, throw_err};

#[derive(Clone, Copy)]
enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

/// Expands `$body` once per hash, with `$d` bound to the concrete digest type.
macro_rules! with_hash {
    ($hash:expr, $d:ident => $body:expr) => {
        match $hash {
            Hash::Sha1 => {
                type $d = sha1::Sha1;
                $body
            }
            Hash::Sha256 => {
                type $d = sha2::Sha256;
                $body
            }
            Hash::Sha384 => {
                type $d = sha2::Sha384;
                $body
            }
            Hash::Sha512 => {
                type $d = sha2::Sha512;
                $body
            }
        }
    };
}

/// AES key schedule for the three WebCrypto key sizes.
enum Aes {
    K128(Aes128),
    K192(Aes192),
    K256(Aes256),
}

impl Aes {
    fn new(key: &[u8]) -> Result<Self, &'static str> {
        let bad = "AES key must be 128, 192 or 256 bits";
        Ok(match key.len() {
            16 => Aes::K128(Aes128::new_from_slice(key).map_err(|_| bad)?),
            24 => Aes::K192(Aes192::new_from_slice(key).map_err(|_| bad)?),
            32 => Aes::K256(Aes256::new_from_slice(key).map_err(|_| bad)?),
            _ => return Err(bad),
        })
    }

    fn encrypt(&self, block: &mut [u8; 16]) {
        let mut b = Block::<Aes128>::from(*block);
        match self {
            Aes::K128(c) => c.encrypt_block(&mut b),
            Aes::K192(c) => c.encrypt_block(&mut b),
            Aes::K256(c) => c.encrypt_block(&mut b),
        }
        *block = b.into();
    }

    fn decrypt(&self, block: &mut [u8; 16]) {
        let mut b = Block::<Aes128>::from(*block);
        match self {
            Aes::K128(c) => c.decrypt_block(&mut b),
            Aes::K192(c) => c.decrypt_block(&mut b),
            Aes::K256(c) => c.decrypt_block(&mut b),
        }
        *block = b.into();
    }
}

fn fail(ctx: &Ctx<'_>, name: &str, detail: impl AsRef<str>) -> rquickjs::Error {
    throw_err(ctx, format!("{name}: {}", detail.as_ref()))
}

fn hash_of(ctx: &Ctx<'_>, name: &str) -> QjsResult<Hash> {
    Ok(match name {
        "SHA-1" => Hash::Sha1,
        "SHA-256" => Hash::Sha256,
        "SHA-384" => Hash::Sha384,
        "SHA-512" => Hash::Sha512,
        other => return Err(fail(ctx, "NotSupportedError", format!("unsupported hash {other}"))),
    })
}

fn bytes_of(ctx: &Ctx<'_>, v: Value<'_>) -> QjsResult<Vec<u8>> {
    let ta = TypedArray::<u8>::from_value(v)
        .map_err(|_| fail(ctx, "TypeError", "expected a Uint8Array"))?;
    Ok(unsafe { ta.as_bytes() }.unwrap_or_default().to_vec())
}

fn aes_of(ctx: &Ctx<'_>, key: Value<'_>) -> QjsResult<Aes> {
    let key = bytes_of(ctx, key)?;
    Aes::new(&key).map_err(|e| fail(ctx, "DataError", e))
}

fn iv_block(ctx: &Ctx<'_>, bytes: Vec<u8>, what: &str) -> QjsResult<[u8; 16]> {
    bytes
        .try_into()
        .map_err(|_| fail(ctx, "OperationError", format!("{what} must be 16 bytes")))
}

fn out<'js>(ctx: &Ctx<'js>, data: &[u8]) -> QjsResult<Value<'js>> {
    Ok(ArrayBuffer::new_copy(ctx.clone(), data)?.into_value())
}

// ---------------------------------------------------------------- digest / HMAC

fn subtle_digest<'js>(ctx: Ctx<'js>, hash: String, data: Value<'js>) -> QjsResult<Value<'js>> {
    let h = hash_of(&ctx, &hash)?;
    let input = bytes_of(&ctx, data)?;
    let digest = with_hash!(h, D => D::digest(&input).to_vec());
    out(&ctx, &digest)
}

fn subtle_hmac_sign<'js>(
    ctx: Ctx<'js>,
    hash: String,
    key: Value<'js>,
    data: Value<'js>,
) -> QjsResult<Value<'js>> {
    let h = hash_of(&ctx, &hash)?;
    let key = bytes_of(&ctx, key)?;
    let data = bytes_of(&ctx, data)?;
    let tag = with_hash!(h, D => {
        let mut mac = <Hmac<D> as KeyInit>::new_from_slice(&key)
            .map_err(|_| fail(&ctx, "DataError", "bad HMAC key"))?;
        mac.update(&data);
        mac.finalize().into_bytes().to_vec()
    });
    out(&ctx, &tag)
}

fn subtle_hmac_verify<'js>(
    ctx: Ctx<'js>,
    hash: String,
    key: Value<'js>,
    sig: Value<'js>,
    data: Value<'js>,
) -> QjsResult<bool> {
    let h = hash_of(&ctx, &hash)?;
    let key = bytes_of(&ctx, key)?;
    let sig = bytes_of(&ctx, sig)?;
    let data = bytes_of(&ctx, data)?;
    // `verify_slice` compares in constant time and rejects a wrong-length signature.
    Ok(with_hash!(h, D => {
        let mut mac = <Hmac<D> as KeyInit>::new_from_slice(&key)
            .map_err(|_| fail(&ctx, "DataError", "bad HMAC key"))?;
        mac.update(&data);
        mac.verify_slice(&sig).is_ok()
    }))
}

// ---------------------------------------------------------------- AES modes

/// AES-CTR keystream XOR. Only the low `bits` of the counter block advance (mod 2^bits);
/// the high bits stay fixed. That is what WebCrypto's `length` member means.
fn ctr_xor(aes: &Aes, counter: [u8; 16], bits: u32, data: &[u8]) -> Vec<u8> {
    let mask = if bits >= 128 { u128::MAX } else { (1u128 << bits) - 1 };
    let mut ctr = u128::from_be_bytes(counter);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let mut ks = ctr.to_be_bytes();
        aes.encrypt(&mut ks);
        out.extend(chunk.iter().zip(ks).map(|(p, k)| p ^ k));
        ctr = (ctr & !mask) | (ctr.wrapping_add(1) & mask);
    }
    out
}

fn subtle_aes_ctr<'js>(
    ctx: Ctx<'js>,
    key: Value<'js>,
    counter: Value<'js>,
    bits: u32,
    data: Value<'js>,
) -> QjsResult<Value<'js>> {
    let aes = aes_of(&ctx, key)?;
    let counter = iv_block(&ctx, bytes_of(&ctx, counter)?, "counter")?;
    if bits == 0 || bits > 128 {
        return Err(fail(&ctx, "OperationError", "counter length must be 1..128 bits"));
    }
    let input = bytes_of(&ctx, data)?;
    // Each block uses one counter value; more blocks than 2^bits would reuse keystream.
    if bits < 128 && (input.len() as u128).div_ceil(16) > (1u128 << bits) {
        return Err(fail(&ctx, "OperationError", "data is longer than the counter space"));
    }
    out(&ctx, &ctr_xor(&aes, counter, bits, &input))
}

fn cbc_encrypt(aes: &Aes, iv: [u8; 16], data: &[u8]) -> Vec<u8> {
    let mut prev = iv;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks_exact(16) {
        let mut b: [u8; 16] = std::array::from_fn(|i| chunk[i] ^ prev[i]);
        aes.encrypt(&mut b);
        out.extend_from_slice(&b);
        prev = b;
    }
    out
}

fn cbc_decrypt(aes: &Aes, iv: [u8; 16], data: &[u8]) -> Vec<u8> {
    let mut prev = iv;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks_exact(16) {
        let cipher_block: [u8; 16] = std::array::from_fn(|i| chunk[i]);
        let mut b = cipher_block;
        aes.decrypt(&mut b);
        out.extend((0..16).map(|i| b[i] ^ prev[i]));
        prev = cipher_block;
    }
    out
}

fn subtle_aes_cbc<'js>(
    ctx: Ctx<'js>,
    encrypt: bool,
    key: Value<'js>,
    iv: Value<'js>,
    data: Value<'js>,
) -> QjsResult<Value<'js>> {
    let aes = aes_of(&ctx, key)?;
    let iv = iv_block(&ctx, bytes_of(&ctx, iv)?, "iv")?;
    let mut input = bytes_of(&ctx, data)?;
    let output = if encrypt {
        // PKCS#7: always add 1..16 bytes so the padding can be removed unambiguously.
        let pad = 16 - input.len() % 16;
        input.resize(input.len() + pad, pad as u8);
        cbc_encrypt(&aes, iv, &input)
    } else {
        if input.is_empty() || input.len() % 16 != 0 {
            return Err(fail(&ctx, "OperationError", "ciphertext is not a whole number of blocks"));
        }
        let mut plain = cbc_decrypt(&aes, iv, &input);
        let pad = usize::from(*plain.last().unwrap_or(&0));
        let padded_ok = pad >= 1
            && pad <= 16
            && pad <= plain.len()
            && plain[plain.len() - pad..].iter().all(|&b| usize::from(b) == pad);
        if !padded_ok {
            return Err(fail(&ctx, "OperationError", "invalid PKCS#7 padding"));
        }
        plain.truncate(plain.len() - pad);
        plain
    };
    out(&ctx, &output)
}

/// GCM hash subkey H = E_K(0^128).
fn gcm_hash_key(aes: &Aes) -> GhashKey {
    let mut h = [0u8; 16];
    aes.encrypt(&mut h);
    GhashKey::from(h)
}

/// Pre-counter block J0: IV || 0^31 || 1 for a 96-bit IV, otherwise GHASH over the padded IV
/// and its bit length (SP 800-38D section 7.1).
fn gcm_j0(h: &GhashKey, iv: &[u8]) -> [u8; 16] {
    if iv.len() == 12 {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        return j0;
    }
    let mut g = GHash::new(h);
    g.update_padded(iv);
    let mut len_block = [0u8; 16];
    len_block[8..].copy_from_slice(&((iv.len() as u64) * 8).to_be_bytes());
    g.update(&[len_block.into()]);
    g.finalize().into()
}

/// Full 16-byte GCM tag over `aad` and ciphertext `ct`.
fn gcm_tag(h: &GhashKey, aes: &Aes, j0: [u8; 16], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let mut g = GHash::new(h);
    g.update_padded(aad);
    g.update_padded(ct);
    let mut len_block = [0u8; 16];
    len_block[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
    len_block[8..].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
    g.update(&[len_block.into()]);
    let mut s: [u8; 16] = g.finalize().into();
    let mut ek_j0 = j0;
    aes.encrypt(&mut ek_j0);
    for (s, e) in s.iter_mut().zip(ek_j0) {
        *s ^= e;
    }
    s
}

/// inc32(J0): the counter block where encryption starts. Its low 32 bits advance.
fn gcm_counter_start(j0: [u8; 16]) -> [u8; 16] {
    let mut icb = j0;
    let low = u32::from_be_bytes([j0[12], j0[13], j0[14], j0[15]]).wrapping_add(1);
    icb[12..].copy_from_slice(&low.to_be_bytes());
    icb
}

/// GCM payload limit from SP 800-38D: 2^39 - 256 bits of plaintext.
const GCM_MAX_BYTES: u64 = (1 << 36) - 32;

fn subtle_aes_gcm<'js>(
    ctx: Ctx<'js>,
    encrypt: bool,
    key: Value<'js>,
    iv: Value<'js>,
    aad: Value<'js>,
    tag_bits: u32,
    data: Value<'js>,
) -> QjsResult<Value<'js>> {
    let aes = aes_of(&ctx, key)?;
    let iv = bytes_of(&ctx, iv)?;
    let aad = bytes_of(&ctx, aad)?;
    let input = bytes_of(&ctx, data)?;
    if iv.is_empty() {
        return Err(fail(&ctx, "OperationError", "GCM IV must not be empty"));
    }
    if !matches!(tag_bits, 32 | 64 | 96 | 104 | 112 | 120 | 128) {
        return Err(fail(&ctx, "OperationError", "invalid GCM tagLength"));
    }
    if input.len() as u64 > GCM_MAX_BYTES {
        return Err(fail(&ctx, "OperationError", "GCM input is too long"));
    }
    let tag_len = (tag_bits / 8) as usize;
    let h = gcm_hash_key(&aes);
    let j0 = gcm_j0(&h, &iv);
    let icb = gcm_counter_start(j0);
    let output = if encrypt {
        let mut ct = ctr_xor(&aes, icb, 32, &input);
        let tag = gcm_tag(&h, &aes, j0, &aad, &ct);
        ct.extend_from_slice(&tag[..tag_len]);
        ct
    } else {
        if input.len() < tag_len {
            return Err(fail(&ctx, "OperationError", "data is shorter than the GCM tag"));
        }
        let (ct, given) = input.split_at(input.len() - tag_len);
        let tag = gcm_tag(&h, &aes, j0, &aad, ct);
        // Constant-time compare of the truncated tag. A mismatch is an authentication failure.
        let ok: bool = ::subtle::ConstantTimeEq::ct_eq(&tag[..tag_len], given).into();
        if !ok {
            return Err(fail(&ctx, "OperationError", "GCM authentication tag mismatch"));
        }
        ctr_xor(&aes, icb, 32, ct)
    };
    out(&ctx, &output)
}

// ---------------------------------------------------------------- KDFs

fn subtle_pbkdf2<'js>(
    ctx: Ctx<'js>,
    hash: String,
    password: Value<'js>,
    salt: Value<'js>,
    iterations: u32,
    out_len: u32,
) -> QjsResult<Value<'js>> {
    let h = hash_of(&ctx, &hash)?;
    if iterations == 0 {
        return Err(fail(&ctx, "OperationError", "PBKDF2 iterations must be non-zero"));
    }
    let password = bytes_of(&ctx, password)?;
    let salt = bytes_of(&ctx, salt)?;
    let mut okm = vec![0u8; out_len as usize];
    with_hash!(h, D => pbkdf2::pbkdf2_hmac::<D>(&password, &salt, iterations, &mut okm));
    out(&ctx, &okm)
}

fn subtle_hkdf<'js>(
    ctx: Ctx<'js>,
    hash: String,
    ikm: Value<'js>,
    salt: Value<'js>,
    info: Value<'js>,
    out_len: u32,
) -> QjsResult<Value<'js>> {
    let h = hash_of(&ctx, &hash)?;
    let ikm = bytes_of(&ctx, ikm)?;
    let salt = bytes_of(&ctx, salt)?;
    let info = bytes_of(&ctx, info)?;
    let mut okm = vec![0u8; out_len as usize];
    let expanded = with_hash!(h, D => {
        hkdf::Hkdf::<D>::new(Some(salt.as_slice()), &ikm).expand(&info, &mut okm)
    });
    expanded.map_err(|_| fail(&ctx, "OperationError", "HKDF output length is too large"))?;
    out(&ctx, &okm)
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let g = ctx.globals();
    g.set("__ract_subtle_digest", Func::from(subtle_digest))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_subtle_hmac_sign", Func::from(subtle_hmac_sign))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_subtle_hmac_verify", Func::from(subtle_hmac_verify))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_subtle_aes_ctr", Func::from(subtle_aes_ctr))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_subtle_aes_cbc", Func::from(subtle_aes_cbc))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_subtle_aes_gcm", Func::from(subtle_aes_gcm))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_subtle_pbkdf2", Func::from(subtle_pbkdf2))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_subtle_hkdf", Func::from(subtle_hkdf))
        .map_err(|e| format_error(ctx, e))?;

    ctx.eval::<(), _>(include_str!("subtle.js"))
        .map_err(|e| format!("Failed to load subtle.js: {}", format_error(ctx, e)))?;
    Ok(())
}
