//! Binary CSS stylesheet cache (`.rcss`) and shared FNV-1a 64-bit hash helper.

use std::path::Path;

use crate::stylesheet::UA_CSS;
use crate::CssStylesheet;

/// Fast non-cryptographic 64-bit FNV-1a hash used for cache keys.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl CssStylesheet {
    pub fn parse_cached(css: &str, cache_path: Option<&Path>, vp: (f32, f32)) -> (Self, bool) {
        const MAGIC: &[u8; 4] = b"RCSS";
        // postcard is positional: bump this whenever Style or a rule gains a field, or old caches misread. A value that
        // parses to a different meaning, as an em letter-spacing now does, bumps it too, or old caches keep the old one.
        const VERSION: u32 = 19;
        // The user-agent sheet is part of every parsed sheet, so a change to it must miss the cache too.
        let h = fnv1a64(css.as_bytes()) ^ fnv1a64(UA_CSS.as_bytes());
        let len = css.len() as u64;

        if let Some(path) = cache_path {
            if let Ok(data) = std::fs::read(path) {
                if data.len() > 24
                    && &data[0..4] == MAGIC
                    && u32::from_le_bytes(data[4..8].try_into().unwrap()) == VERSION
                    && u64::from_le_bytes(data[8..16].try_into().unwrap()) == len
                    && u64::from_le_bytes(data[16..24].try_into().unwrap()) == h
                {
                    if let Ok(mut sheet) = postcard::from_bytes::<Self>(&data[24..]) {
                        // The cached answers hold for another viewport only when none of its media queries flips.
                        if !sheet.media_stale(vp) {
                            sheet.viewport = vp;
                            sheet.rules.shrink_to_fit();
                            sheet.decls.shrink_to_fit();
                            sheet.index = crate::cascade::Index::build(&sheet.rules, &sheet.decls);
                            return (sheet, true);
                        }
                    }
                }
            }
        }

        let sheet = Self::parse_at(css, vp);
        if let Some(path) = cache_path {
            if let Ok(payload) = postcard::to_allocvec(&sheet) {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let mut out = Vec::with_capacity(24 + payload.len());
                out.extend_from_slice(MAGIC);
                out.extend_from_slice(&VERSION.to_le_bytes());
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&h.to_le_bytes());
                out.extend_from_slice(&payload);
                let _ = std::fs::write(path, out);
            }
        }
        (sheet, false)
    }
}
