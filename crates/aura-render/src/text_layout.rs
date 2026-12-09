//! Line layout for text drawn by GDI: word wrap over per-unit advances, whole-pixel glyph origins, and the
//! baseline of a line box. The math is pure, so its tests run without a device context, and the GDI measure
//! and draw both call it, so they break lines and place glyphs the same way.

#![cfg_attr(not(all(feature = "backend-win32-gdi", not(feature = "backend-wgpu"))), allow(dead_code))]

use std::collections::HashMap;
use std::rc::Rc;

use aura_layout::LINE_HEIGHT_NORMAL;

const NEWLINE: u16 = 0x0A;

/// The most bytes of text and advances an `AdvanceCache` holds before it starts over.
const ADVANCE_CACHE_BYTES: usize = 4 << 20;

/// The advances of text, by (weight, em size in px) and text, so each text is read from GDI once per font. An entry lasts
/// until `clear`, which runs when the fonts change. The whole cache starts over once it would pass `limit` bytes.
pub(crate) struct AdvanceCache {
    by_style: HashMap<(u16, u32), HashMap<String, Rc<[f32]>>>,
    bytes: usize,
    limit: usize,
}

impl Default for AdvanceCache {
    fn default() -> Self {
        Self::with_limit(ADVANCE_CACHE_BYTES)
    }
}

impl AdvanceCache {
    fn with_limit(limit: usize) -> Self {
        Self { by_style: HashMap::new(), bytes: 0, limit }
    }

    /// The advances of `text` at `weight` and `px`, from `read` the first time they are asked for.
    pub(crate) fn get_or_read(&mut self, weight: u16, px: f32, text: &str, read: impl FnOnce() -> Vec<f32>) -> Rc<[f32]> {
        let key = (weight, px.to_bits());
        if let Some(hit) = self.by_style.get(&key).and_then(|texts| texts.get(text)) {
            return Rc::clone(hit);
        }
        let read: Rc<[f32]> = read().into();
        let size = text.len() + read.len() * std::mem::size_of::<f32>();
        if self.bytes + size > self.limit {
            self.clear();
        }
        self.bytes += size;
        self.by_style.entry(key).or_default().insert(text.to_string(), Rc::clone(&read));
        read
    }

    /// Drops every entry, as a change of font does.
    pub(crate) fn clear(&mut self) {
        self.by_style.clear();
        self.bytes = 0;
    }
}

/// One line of wrapped text: UTF-16 units `start..end` and the width they take in device pixels. Trailing
/// spaces are left out of `end` and of the width, as a browser hangs them past the line end.
#[derive(Debug, PartialEq)]
pub(crate) struct Line {
    pub start: usize,
    pub end: usize,
    pub width: f32,
}

fn is_space(unit: u16) -> bool {
    matches!(unit, 0x20 | 0x09 | 0x0D)
}

/// Splits `units` into lines. `advances[i]` is the device-pixel advance of unit `i`, letter spacing included.
/// Without `max_width` only newlines break, and every line keeps its spaces. With it, a line breaks before a word
/// that would pass the width, and a word wider than the line stays whole on its own line.
pub(crate) fn wrap_lines(units: &[u16], advances: &[f32], max_width: Option<f32>) -> Vec<Line> {
    let mut prefix = vec![0.0f32; units.len() + 1];
    for (i, advance) in advances.iter().enumerate() {
        prefix[i + 1] = prefix[i] + advance;
    }
    let line = |start: usize, end: usize| Line { start, end, width: prefix[end] - prefix[start] };
    let mut lines = Vec::new();
    let mut start = 0;
    match max_width {
        None => {
            for (i, &unit) in units.iter().enumerate() {
                if unit == NEWLINE {
                    lines.push(line(start, i));
                    start = i + 1;
                }
            }
            lines.push(line(start, units.len()));
        }
        Some(max) => {
            let mut end = 0;
            let mut i = 0;
            while i < units.len() {
                if units[i] == NEWLINE {
                    lines.push(line(start, end));
                    start = i + 1;
                    end = start;
                    i += 1;
                    continue;
                }
                if is_space(units[i]) {
                    i += 1;
                    continue;
                }
                let word = i;
                let mut j = i;
                while j < units.len() && units[j] != NEWLINE && !is_space(units[j]) {
                    j += 1;
                }
                if end > start && prefix[j] - prefix[start] > max + 0.01 {
                    lines.push(line(start, end));
                    start = word;
                }
                end = j;
                i = j;
            }
            lines.push(line(start, end));
        }
    }
    lines
}

/// The advances of `units`, measured one run at a time by `measure`. A control character ends a run, because GDI
/// measures a run that holds one with widths wrong for every glyph in it; it is zero wide, except a tab.
pub(crate) fn advances_by_run(units: &[u16], mut measure: impl FnMut(&[u16]) -> Vec<f32>) -> Vec<f32> {
    let mut advances = Vec::with_capacity(units.len());
    let mut runs = units.split(|&unit| unit < 0x20).peekable();
    while let Some(run) = runs.next() {
        if !run.is_empty() {
            advances.extend(measure(run));
        }
        if runs.peek().is_some() {
            // shortcut: a tab is 8 spaces wide (tab-size's default) rather than reaching the next tab stop; upgrade
            // when a page with tab-aligned pre text needs columns.
            let unit = units[advances.len()];
            advances.push(if unit == 0x09 { 8.0 * measure(&[0x20]).first().copied().unwrap_or(0.0) } else { 0.0 });
        }
    }
    advances
}

/// Whole-pixel origins for a run of glyphs with `advances` (letter spacing included) from `x`. Returns the first
/// origin, and for each glyph the distance to the next, which `ExtTextOutW` takes as its `lpDx`. Each origin is
/// rounded from the exact running pen, so the rounding error does not build up along the run. The last step is 0.
pub(crate) fn glyph_steps(advances: &[f32], x: f32) -> (i32, Vec<i32>) {
    let mut origins = Vec::with_capacity(advances.len());
    let mut pen = x;
    for advance in advances {
        origins.push(pen.round() as i32);
        pen += advance;
    }
    let mut steps: Vec<i32> = origins.windows(2).map(|w| w[1] - w[0]).collect();
    steps.push(0);
    (origins.first().copied().unwrap_or(x.round() as i32), steps)
}

/// A face's vertical metrics as fractions of its em: the ascent and descent around the baseline, and the line gap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FaceMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
}

impl FaceMetrics {
    /// Ascent, descent and line gap at `font_size`, each rounded to whole px as Blink rounds them.
    pub(crate) fn px(self, font_size: f32) -> (f32, f32, f32) {
        ((self.ascent * font_size).round(), (self.descent * font_size).round(), (self.line_gap * font_size).round())
    }
}

/// Height of a line box at `font_size`. `normal` is the face's ascent, descent and line gap, each rounded to whole px and
/// added, as a browser builds it. A ratio is the size times the ratio.
pub(crate) fn line_box_px(font_size: f32, line_height: f32, face: FaceMetrics) -> f32 {
    if line_height == LINE_HEIGHT_NORMAL {
        let (ascent, descent, gap) = face.px(font_size);
        ascent + descent + gap
    } else {
        font_size * line_height.max(0.85)
    }
}

/// Baseline of a line box `line_height` tall, from its top. The spare height is split as a browser splits it: the half
/// above the ascent is rounded down to whole pixels and the rest goes below, so the baseline lands where Blink puts it.
pub(crate) fn baseline(top: f32, line_height: f32, ascent: f32, descent: f32) -> f32 {
    top + ((line_height - (ascent + descent)) * 0.5).floor() + ascent
}

/// Snaps a line box height to 1/64 px, the layout unit a browser keeps, so float noise (25 * 1.2 is a little over 30) does
/// not make the ceiling that follows add a pixel.
pub(crate) fn snap_to_layout_unit(px: f32) -> f32 {
    (px * 64.0).round() / 64.0
}

#[cfg(test)]
mod advance_cache_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_text_is_read_once_per_size_and_weight() {
        let reads = Cell::new(0);
        let get = |cache: &mut AdvanceCache, weight: u16, px: f32, text: &str| {
            cache.get_or_read(weight, px, text, || {
                reads.set(reads.get() + 1);
                vec![7.0; text.len()]
            })
        };
        let mut cache = AdvanceCache::default();
        let first = get(&mut cache, 400, 13.0, "Hello");
        let again = get(&mut cache, 400, 13.0, "Hello");
        assert!(Rc::ptr_eq(&first, &again));
        assert_eq!(reads.get(), 1);
        // Another size or weight has other advances, so it is read again.
        get(&mut cache, 400, 14.0, "Hello");
        get(&mut cache, 700, 13.0, "Hello");
        assert_eq!(reads.get(), 3);
    }

    #[test]
    fn clear_drops_every_text_as_a_font_change_does() {
        let reads = Cell::new(0);
        let get = |cache: &mut AdvanceCache, text: &str| {
            cache.get_or_read(400, 13.0, text, || {
                reads.set(reads.get() + 1);
                vec![7.0; text.len()]
            })
        };
        let mut cache = AdvanceCache::default();
        get(&mut cache, "Hello");
        cache.clear();
        get(&mut cache, "Hello");
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn the_cache_starts_over_when_it_would_pass_its_limit() {
        let reads = Cell::new(0);
        let get = |cache: &mut AdvanceCache, text: &str| {
            cache.get_or_read(400, 13.0, text, || {
                reads.set(reads.get() + 1);
                vec![7.0; text.len()]
            })
        };
        // Each entry costs its text bytes plus 4 per advance: "Hello" is 25, "Hi" 10, a 10-letter word 50.
        let mut cache = AdvanceCache::with_limit(100);
        get(&mut cache, "Hello");
        get(&mut cache, "Hi");
        get(&mut cache, "Hello");
        assert_eq!(reads.get(), 2, "both fit, so the repeat is a hit");
        get(&mut cache, "abcdefghij");
        get(&mut cache, "klmnopqrst");
        assert_eq!(reads.get(), 4, "the word that would pass the limit starts the cache over");
        get(&mut cache, "Hello");
        assert_eq!(reads.get(), 5, "Hello was dropped with the rest");
    }
}

#[cfg(test)]
mod advance_run_tests {
    use super::advances_by_run;

    #[test]
    fn a_line_feed_is_zero_wide_and_no_run_holds_it() {
        let units: Vec<u16> = "ab\ncd".encode_utf16().collect();
        let mut runs = Vec::new();
        let advances = advances_by_run(&units, |run| {
            runs.push(run.len());
            vec![10.0; run.len()]
        });
        assert_eq!(advances, vec![10.0, 10.0, 0.0, 10.0, 10.0]);
        assert_eq!(runs, vec![2, 2]);
    }

    #[test]
    fn text_without_a_control_character_is_one_run() {
        let units: Vec<u16> = "a b".encode_utf16().collect();
        let mut runs = Vec::new();
        let advances = advances_by_run(&units, |run| {
            runs.push(run.len());
            vec![1.0; run.len()]
        });
        assert_eq!(advances, vec![1.0, 1.0, 1.0]);
        assert_eq!(runs, vec![3]);
        assert!(advances_by_run(&[] as &[u16], |_| vec![]).is_empty());
        assert_eq!(advances_by_run(&[0x0A], |_| vec![]), vec![0.0]);
        let tabbed: Vec<u16> = "a\tb".encode_utf16().collect();
        assert_eq!(advances_by_run(&tabbed, |run| vec![2.0; run.len()]), vec![2.0, 16.0, 2.0]);
    }
}

#[cfg(test)]
mod layout_unit_tests {
    use super::snap_to_layout_unit;

    #[test]
    fn a_line_box_keeps_its_fraction_without_float_noise() {
        // A 25px heading at line-height 1.2 is 30px, which f32 stores a hair above; a ceiling would make it 31.
        assert_eq!(snap_to_layout_unit(25.0 * 1.2), 30.0);
        assert_eq!(snap_to_layout_unit(12.0 * 1.3), 15.59375);
    }
}

#[cfg(test)]
mod normal_line_box_tests {
    use super::*;

    /// Inter as its file has it: hhea and typo ascender 1984, descender 494 over 2048 units, no line gap.
    const INTER: FaceMetrics = FaceMetrics { ascent: 1984.0 / 2048.0, descent: 494.0 / 2048.0, line_gap: 0.0 };
    /// Outfit: ascender 1000, descender 260 over 1000 units, no line gap.
    const OUTFIT: FaceMetrics = FaceMetrics { ascent: 1.0, descent: 0.26, line_gap: 0.0 };

    #[test]
    fn normal_is_each_metric_rounded_to_whole_px_then_added() {
        // The sizes and heights a 1.25x Edge measured for these faces, in CSS px.
        for (size, px) in [(12.0, 15.0), (13.0, 16.0), (14.0, 17.0), (15.0, 19.0), (16.0, 20.0), (18.0, 21.0), (24.0, 29.0), (32.0, 39.0), (40.0, 49.0)] {
            assert_eq!(line_box_px(size, LINE_HEIGHT_NORMAL, INTER), px, "Inter at {size}px");
        }
        for (size, px) in [(12.0, 15.0), (13.0, 16.0), (14.0, 18.0), (15.0, 19.0), (16.0, 20.0), (18.0, 23.0), (24.0, 30.0), (32.0, 40.0), (40.0, 50.0)] {
            assert_eq!(line_box_px(size, LINE_HEIGHT_NORMAL, OUTFIT), px, "Outfit at {size}px");
        }
    }

    #[test]
    fn normal_adds_the_line_gap_rounded_to_whole_px() {
        let gapped = FaceMetrics { line_gap: 0.1, ..INTER };
        assert_eq!(line_box_px(40.0, LINE_HEIGHT_NORMAL, gapped), 39.0 + 10.0 + 4.0);
    }

    #[test]
    fn a_ratio_is_the_size_times_the_ratio() {
        assert!((line_box_px(13.0, 1.3, INTER) - 16.9).abs() < 1e-4);
        assert!((line_box_px(16.0, 0.5, INTER) - 13.6).abs() < 1e-4, "a ratio below 0.85 is raised to it");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Units "aa bb cc" (or any text of plain letters and spaces) at 10px each.
    fn tens(text: &str) -> (Vec<u16>, Vec<f32>) {
        let units: Vec<u16> = text.encode_utf16().collect();
        let advances = vec![10.0; units.len()];
        (units, advances)
    }

    fn spans(lines: &[Line]) -> Vec<(usize, usize, f32)> {
        lines.iter().map(|l| (l.start, l.end, l.width)).collect()
    }

    #[test]
    fn without_a_width_only_newlines_break() {
        let (units, advances) = tens("ab \ncd");
        assert_eq!(spans(&wrap_lines(&units, &advances, None)), vec![(0, 3, 30.0), (4, 6, 20.0)]);
    }

    #[test]
    fn a_word_that_passes_the_width_starts_a_new_line() {
        let (units, advances) = tens("aa bb cc");
        assert_eq!(spans(&wrap_lines(&units, &advances, Some(50.0))), vec![(0, 5, 50.0), (6, 8, 20.0)]);
    }

    #[test]
    fn a_word_wider_than_the_line_stays_whole() {
        let (units, advances) = tens("abcdef");
        assert_eq!(spans(&wrap_lines(&units, &advances, Some(30.0))), vec![(0, 6, 60.0)]);
    }

    #[test]
    fn trailing_spaces_hang_outside_the_line_width() {
        let (units, advances) = tens("aa   ");
        assert_eq!(spans(&wrap_lines(&units, &advances, Some(100.0))), vec![(0, 2, 20.0)]);
    }

    #[test]
    fn glyph_origins_round_the_running_pen() {
        // Origins 0, 10.4, 20.8 round to 0, 10, 21.
        assert_eq!(glyph_steps(&[10.4, 10.4, 10.4], 0.0), (0, vec![10, 11, 0]));
    }

    #[test]
    fn the_first_origin_rounds_from_x() {
        // Origins 0.5, 10.9, 21.3 round to 1, 11, 21.
        assert_eq!(glyph_steps(&[10.4, 10.4, 10.4], 0.5), (1, vec![10, 10, 0]));
    }

    #[test]
    fn the_baseline_floors_the_half_leading_above_the_ascent() {
        // Half-leading (22.5 - 19) / 2 = 1.75 floors to 1, then the ascent: a browser puts the baseline at 16 below the
        // top of a 22.5px button line, and at 23 below the top of a 35px line.
        assert_eq!(baseline(10.0, 22.5, 15.0, 4.0), 26.0);
        assert_eq!(baseline(10.0, 35.0, 15.0, 4.0), 33.0);
    }
}
