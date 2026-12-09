//! Pair kerning from a font's GPOS table. GDI does not kern, so its advances put "To" as far apart as "T" and "o" are
//! on their own; a browser moves them together. The table comes from the face GDI selected, so the family, weight and
//! subset that are drawn are the ones kerned.

#![cfg_attr(not(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu"))), allow(dead_code))]

use std::cell::RefCell;
use std::collections::HashMap;

use ttf_parser::gpos::{PairAdjustment, PositioningSubtable};
use ttf_parser::{Face, GlyphId, Tag};

/// The 'kern' pair adjustments of one font file. The file is kept whole, and each glyph pair is looked up on first use
/// and remembered, so a run never reads the table again.
pub(crate) struct Kerning {
    bytes: Vec<u8>,
    upem: f32,
    /// The lookups of the 'kern' features, in lookup-list order. Empty when the font has no GPOS kerning.
    lookups: Vec<u16>,
    pairs: RefCell<HashMap<(u16, u16), i16>>,
}

impl Kerning {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        let (upem, lookups) = match Face::parse(&bytes, 0) {
            Ok(face) => (face.units_per_em() as f32, kern_lookups(&face)),
            Err(_) => (1.0, Vec::new()),
        };
        Self { bytes, upem, lookups, pairs: RefCell::new(HashMap::new()) }
    }

    /// The em size in font units, to scale an adjustment by.
    pub(crate) fn upem(&self) -> f32 {
        self.upem
    }

    /// How far `first` moves the glyph after it, in font units, when `second` follows it. Zero when no lookup applies.
    pub(crate) fn x_advance(&self, first: u16, second: u16) -> i16 {
        let cached = self.pairs.borrow().get(&(first, second)).copied();
        if let Some(value) = cached {
            return value;
        }
        let value = self.lookup_pair(first, second);
        self.pairs.borrow_mut().insert((first, second), value);
        value
    }

    fn lookup_pair(&self, first: u16, second: u16) -> i16 {
        if self.lookups.is_empty() {
            return 0;
        }
        let Ok(face) = Face::parse(&self.bytes, 0) else {
            return 0;
        };
        let Some(gpos) = face.tables().gpos else {
            return 0;
        };
        let (first, second) = (GlyphId(first), GlyphId(second));
        let mut total = 0i32;
        for &index in &self.lookups {
            let Some(lookup) = gpos.lookups.get(index) else {
                continue;
            };
            // Within one lookup the first subtable that applies to the pair wins, as in HarfBuzz.
            for subtable in lookup.subtables.into_iter::<PositioningSubtable>() {
                if let PositioningSubtable::Pair(pair) = subtable {
                    if let Some(value) = pair_adjustment(&pair, first, second) {
                        total += value as i32;
                        break;
                    }
                }
            }
        }
        total.clamp(i16::MIN as i32, i16::MAX as i32) as i16
    }
}

/// The lookups of every 'kern' feature, sorted and without repeats, as the lookup list orders them.
fn kern_lookups(face: &Face) -> Vec<u16> {
    let Some(gpos) = face.tables().gpos else {
        return Vec::new();
    };
    let kern = Tag::from_bytes(b"kern");
    let mut lookups: Vec<u16> = gpos
        .features
        .into_iter()
        .filter(|feature| feature.tag == kern)
        .flat_map(|feature| feature.lookup_indices.into_iter())
        .collect();
    lookups.sort_unstable();
    lookups.dedup();
    lookups
}

/// The x advance a pair subtable gives `first` before `second`, or `None` when the subtable does not apply to the pair.
/// A class-based subtable applies to every pair whose first glyph it covers, even one whose value is zero.
fn pair_adjustment(pair: &PairAdjustment, first: GlyphId, second: GlyphId) -> Option<i16> {
    let index = pair.coverage().get(first)?;
    match pair {
        PairAdjustment::Format1 { sets, .. } => {
            let (value, _) = sets.get(index)?.get(second)?;
            Some(value.x_advance)
        }
        PairAdjustment::Format2 { classes, matrix, .. } => {
            let value = matrix.get((classes.0.get(first), classes.1.get(second)));
            Some(value.map_or(0, |(value, _)| value.x_advance))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Kerning;
    use ttf_parser::Face;

    #[test]
    fn segoe_ui_kerns_pairs_from_its_gpos_table() {
        // Segoe UI ships with Windows and kerns "To" by -200 and "AV" by -140 in its 2048-unit em. Without the file the
        // test has nothing to read, so it passes.
        let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") else {
            return;
        };
        let face = Face::parse(&bytes, 0).unwrap();
        let glyph = |c: char| face.glyph_index(c).unwrap().0;
        let (t, o, a, v, x) = (glyph('T'), glyph('o'), glyph('A'), glyph('V'), glyph('x'));
        let kern = Kerning::new(bytes.clone());
        assert_eq!(kern.upem(), 2048.0);
        assert_eq!(kern.x_advance(t, o), -200);
        assert_eq!(kern.x_advance(a, v), -140);
        assert_eq!(kern.x_advance(x, x), 0, "a pair no lookup covers is not moved");
        assert_eq!(kern.x_advance(t, o), -200, "a remembered pair gives the same value");
    }

    #[test]
    fn bytes_without_a_font_kern_nothing() {
        let kern = Kerning::new(vec![1, 2, 3]);
        assert_eq!(kern.x_advance(1, 2), 0);
    }
}
