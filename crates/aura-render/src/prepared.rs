//! The smaller levels of a bitmap, built ahead of its first draw. A renderer draws a picture shown much smaller than it is
//! from one of them, and building them on the thread that paints is what made the first draw of a large picture slow.
//! `prepare_image` is pure, so any thread may run it; `attach_prepared` hands the result over with the pixels it came from.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};

/// Whether the renderer of this build draws from these levels, so that building them ahead is not wasted.
pub const DRAWS_FROM_MIPS: bool = cfg!(feature = "backend-win32-gdi");

/// A picture of at most this many pixels is not prepared: its levels take well under a millisecond to build when drawn.
const SMALL_PIXELS: u64 = 256 * 256;

/// Every level of a bitmap below its own size, each half the one before.
#[derive(Debug)]
pub struct Mips {
    width: u32,
    height: u32,
    levels: Vec<Vec<u8>>,
}

impl Mips {
    /// The pixels of level `level`, which is `width >> level` by `height >> level`. Level 0 is the bitmap itself.
    #[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
    pub(crate) fn level(&self, level: u32) -> Option<&[u8]> {
        self.levels.get(level.checked_sub(1)? as usize).map(Vec::as_slice)
    }
}

/// The levels of a `width`x`height` RGBA bitmap, the same bytes the renderer builds when it draws one. None when the
/// bitmap is small or `rgba` does not hold its pixels.
pub fn prepare_image(width: u32, height: u32, rgba: &[u8]) -> Option<Mips> {
    if !crate::holds_pixels(width, height, rgba) || u64::from(width) * u64::from(height) <= SMALL_PIXELS {
        return None;
    }
    let mut levels: Vec<Vec<u8>> = Vec::new();
    let (mut w, mut h) = (width, height);
    while w > 1 && h > 1 {
        let (next, next_w, next_h) = crate::halve_rgba(levels.last().map_or(rgba, Vec::as_slice), w, h);
        levels.push(next);
        (w, h) = (next_w, next_h);
    }
    Some(Mips { width, height, levels })
}

/// The prepared levels by the address of the pixels they came from. The weak pointer keeps that address from being given to
/// other pixels while the entry is here.
type Attached = HashMap<usize, (Weak<Vec<u8>>, Arc<Mips>)>;

fn attached() -> MutexGuard<'static, Attached> {
    static ATTACHED: LazyLock<Mutex<Attached>> = LazyLock::new(Mutex::default);
    ATTACHED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Has every renderer draw `pixels`, shared with the commands that draw them, from `mips`. The levels are let go of once
/// the pixels are dropped, at the next call here or to `release_prepared`.
pub fn attach_prepared(pixels: &Arc<Vec<u8>>, mips: Arc<Mips>) {
    let mut attached = attached();
    attached.retain(|_, (pixels, _)| pixels.strong_count() > 0);
    attached.insert(Arc::as_ptr(pixels) as usize, (Arc::downgrade(pixels), mips));
}

/// Lets go of the levels of pixels that are gone.
pub fn release_prepared() {
    attached().retain(|_, (pixels, _)| pixels.strong_count() > 0);
}

/// The levels attached to `pixels`, drawn as a `width`x`height` bitmap.
#[cfg_attr(not(feature = "backend-win32-gdi"), allow(dead_code))]
pub(crate) fn prepared(pixels: &Arc<Vec<u8>>, width: u32, height: u32) -> Option<Arc<Mips>> {
    let attached = attached();
    let (_, mips) = attached.get(&(Arc::as_ptr(pixels) as usize))?;
    (mips.width == width && mips.height == height).then(|| Arc::clone(mips))
}
