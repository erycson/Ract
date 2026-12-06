//! Rust-backed Node.js core modules (`fs`, `path`, `os`, `crypto`, `buffer`, `events`, `process`).
//!
//! Always accessible via `Ract.require("node:fs")` / `Ract.require("fs")`.
//! When `RACT_NODE_COMPAT=1` or `JsEngine::enable_node_compat()` is called, also binds
//! `globalThis.require`, `globalThis.Buffer`, and `globalThis.process`.

use std::path::Path;
use std::time::UNIX_EPOCH;

use rquickjs::function::{Func, Opt};
use rquickjs::{Array, Ctx, Object, Result as QjsResult, TypedArray, Value};

use crate::qjs::{format_error, throw_err, val_to_bool, val_to_str};

fn fs_read_bytes<'js>(ctx: Ctx<'js>, path: String) -> QjsResult<Value<'js>> {
    let bytes = std::fs::read(&path).map_err(|e| throw_err(&ctx, format!("ENOENT/EIO {path}: {e}")))?;
    let ta = TypedArray::<u8>::new_copy(ctx, &bytes)?;
    Ok(ta.into_value())
}

fn fs_read_text<'js>(ctx: Ctx<'js>, path: String) -> QjsResult<String> {
    std::fs::read_to_string(&path).map_err(|e| throw_err(&ctx, format!("ENOENT/EIO {path}: {e}")))
}

fn fs_write<'js>(ctx: Ctx<'js>, path: String, data: Value<'js>) -> QjsResult<()> {
    if let Ok(ta) = TypedArray::<u8>::from_value(data.clone()) {
        if let Some(bytes) = unsafe { ta.as_bytes() } {
            return std::fs::write(&path, bytes)
                .map_err(|e| throw_err(&ctx, format!("EIO write {path}: {e}")));
        }
    }
    let text = val_to_str(&data).unwrap_or_default();
    std::fs::write(&path, text.as_bytes())
        .map_err(|e| throw_err(&ctx, format!("EIO write {path}: {e}")))
}

fn fs_exists(path: String) -> bool {
    Path::new(&path).exists()
}

fn fs_mkdir<'js>(ctx: Ctx<'js>, path: String, recursive: Opt<Value<'js>>) -> QjsResult<()> {
    let rec = recursive.0.as_ref().is_some_and(val_to_bool);
    let res = if rec {
        std::fs::create_dir_all(&path)
    } else {
        std::fs::create_dir(&path)
    };
    res.map_err(|e| throw_err(&ctx, format!("EIO mkdir {path}: {e}")))
}

fn fs_readdir<'js>(ctx: Ctx<'js>, path: String) -> QjsResult<Value<'js>> {
    let entries =
        std::fs::read_dir(&path).map_err(|e| throw_err(&ctx, format!("EIO readdir {path}: {e}")))?;
    let arr = Array::new(ctx.clone())?;
    let mut i = 0usize;
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            arr.set(i, name)?;
            i += 1;
        }
    }
    Ok(arr.into_value())
}

fn fs_stat<'js>(ctx: Ctx<'js>, path: String) -> QjsResult<Value<'js>> {
    let meta =
        std::fs::metadata(&path).map_err(|e| throw_err(&ctx, format!("ENOENT stat {path}: {e}")))?;
    let obj = Object::new(ctx.clone())?;
    obj.set("size", meta.len() as f64)?;
    obj.set("_isFile", meta.is_file())?;
    obj.set("_isDirectory", meta.is_dir())?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    obj.set("mtimeMs", mtime)?;
    Ok(obj.into_value())
}

fn fs_unlink<'js>(ctx: Ctx<'js>, path: String) -> QjsResult<()> {
    std::fs::remove_file(&path).map_err(|e| throw_err(&ctx, format!("EIO unlink {path}: {e}")))
}

fn fs_rm<'js>(ctx: Ctx<'js>, path: String, recursive: Opt<Value<'js>>, force: Opt<Value<'js>>) -> QjsResult<()> {
    let rec = recursive.0.as_ref().is_some_and(val_to_bool);
    let frc = force.0.as_ref().is_some_and(val_to_bool);
    let p = Path::new(&path);
    if !p.exists() {
        return if frc {
            Ok(())
        } else {
            Err(throw_err(&ctx, format!("ENOENT rm {path}")))
        };
    }
    let res = if p.is_dir() && rec {
        std::fs::remove_dir_all(p)
    } else if p.is_dir() {
        std::fs::remove_dir(p)
    } else {
        std::fs::remove_file(p)
    };
    res.map_err(|e| throw_err(&ctx, format!("EIO rm {path}: {e}")))
}

fn os_info<'js>(ctx: Ctx<'js>) -> QjsResult<Value<'js>> {
    let obj = Object::new(ctx.clone())?;
    let platform = if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    };
    let homedir = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    let tmpdir = std::env::temp_dir().to_string_lossy().to_string();
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string());
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    obj.set("platform", platform)?;
    obj.set("arch", arch)?;
    obj.set("homedir", homedir)?;
    obj.set("tmpdir", tmpdir)?;
    obj.set("cwd", cwd)?;
    obj.set("pid", std::process::id())?;
    obj.set("cpus", cpus)?;
    obj.set("eol", if cfg!(windows) { "\r\n" } else { "\n" })?;
    obj.set("sep", if cfg!(windows) { "\\" } else { "/" })?;
    Ok(obj.into_value())
}

fn env_object<'js>(ctx: Ctx<'js>) -> QjsResult<Value<'js>> {
    let obj = Object::new(ctx.clone())?;
    for (k, v) in std::env::vars() {
        let _ = obj.set(k, v);
    }
    Ok(obj.into_value())
}

/// Pure-Rust SHA-256 (FIPS 180-4) with zero external crate dependencies.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn crypto_sha256<'js>(ctx: Ctx<'js>, data: Value<'js>) -> QjsResult<Value<'js>> {
    let digest = if let Ok(ta) = TypedArray::<u8>::from_value(data.clone()) {
        let bytes = unsafe { ta.as_bytes() }.unwrap_or(&[]);
        sha256(bytes)
    } else {
        let s = val_to_str(&data).unwrap_or_default();
        sha256(s.as_bytes())
    };
    let ta = TypedArray::<u8>::new_copy(ctx, &digest)?;
    Ok(ta.into_value())
}

fn crypto_random_bytes<'js>(ctx: Ctx<'js>, size: i32) -> QjsResult<Value<'js>> {
    let n = size.max(0) as usize;
    let mut buf = vec![0u8; n];
    if n > 0 {
        getrandom::fill(&mut buf).map_err(|e| throw_err(&ctx, format!("getrandom failed: {e}")))?;
    }
    let ta = TypedArray::<u8>::new_copy(ctx, &buf)?;
    Ok(ta.into_value())
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let g = ctx.globals();
    g.set("__ract_node_fs_read_bytes", Func::from(fs_read_bytes))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_fs_read_text", Func::from(fs_read_text))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_fs_write", Func::from(fs_write))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_fs_exists", Func::from(fs_exists))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_fs_mkdir", Func::from(fs_mkdir))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_fs_readdir", Func::from(fs_readdir))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_fs_stat", Func::from(fs_stat))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_fs_unlink", Func::from(fs_unlink))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_fs_rm", Func::from(fs_rm))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_os_info", Func::from(os_info))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_env", Func::from(env_object))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_sha256", Func::from(crypto_sha256))
        .map_err(|e| format_error(ctx, e))?;
    g.set("__ract_node_random_bytes", Func::from(crypto_random_bytes))
        .map_err(|e| format_error(ctx, e))?;

    ctx.eval::<(), _>(include_str!("node_compat.js"))
        .map_err(|e| format!("Failed to load node_compat.js: {}", format_error(ctx, e)))?;

    if std::env::var_os("RACT_NODE_COMPAT").is_some_and(|v| v == "1" || v == "true") {
        enable_globals(ctx)?;
    }
    Ok(())
}

pub(crate) fn enable_globals<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    ctx.eval::<(), _>("globalThis.__ract_enable_node_globals();")
        .map_err(|e| format_error(ctx, e))
}
