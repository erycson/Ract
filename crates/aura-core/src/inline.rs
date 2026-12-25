//! Line breaking for text-only paragraphs. `layout_paragraph` is shared by measure and paint,
//! so the size a paragraph reports always matches the segments it paints.
//!
//! shortcut: break opportunities are spaces and hyphens inside one run only (no UAX #14), so
//! scripts without spaces do not break, upgrade with unicode-linebreak once Cargo.toml may change.

use crate::element::InlineRun;

/// Returns (width, line height) of `text` in one font. `max_width` bounds a wrap, as in the renderer. The arguments
/// after the text are the font size, weight, line-height ratio and letter spacing.
pub type Measure<'a> = dyn FnMut(&str, f32, u16, f32, f32, Option<f32>) -> (f32, f32) + 'a;

/// The white-space modes a paragraph lays out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapMode {
    /// `white-space: normal`: spaces collapse across runs, lines break at spaces and after hyphens.
    Normal,
    /// `white-space: nowrap`: spaces collapse, nothing breaks.
    NoWrap,
    // shortcut: Style cannot carry pre or pre-wrap (ract-css maps white-space to nowrap only), so
    // only the breaker tests reach these, upgrade when Style gets a white-space mode.
    /// `white-space: pre`: spaces and newlines are kept, nothing breaks.
    Pre,
    /// `white-space: pre-wrap`: spaces and newlines are kept, lines break at spaces.
    PreWrap,
}

/// A piece of text drawn at once. `x` and `y` are relative to the paragraph line (`y` from its top).
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub run: usize,
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Where the text of the run's pointer spans is on this segment: the span's index, `x` as above, and the width.
    pub pointer: Vec<(usize, f32, f32)>,
}

/// One line of a paragraph. `width` excludes a collapsed space that ends the line.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub segments: Vec<Segment>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParagraphLayout {
    /// Widest line.
    pub width: f32,
    /// Sum of the line heights.
    pub height: f32,
    pub lines: Vec<Line>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Space,
    Break,
}

/// A breakable piece of one run. `breaks_before` is false when the piece continues the word before it.
struct Piece {
    kind: Kind,
    run: usize,
    text: String,
    /// The byte of the run's text the piece starts at.
    start: usize,
    breaks_before: bool,
}

/// A piece on a line. `width` is the piece's own measure, which only the line breaks compare.
struct Placed {
    run: usize,
    text: String,
    start: usize,
    width: f32,
    height: f32,
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')
}

/// Cuts the runs into pieces. Collapsing modes drop spaces at a line start and repeats across runs.
fn split(runs: &[InlineRun], mode: WrapMode) -> Vec<Piece> {
    let collapse = matches!(mode, WrapMode::Normal | WrapMode::NoWrap);
    let mut pieces = Vec::new();
    let mut last_space = true;
    let mut joins = false;
    for (run, item) in runs.iter().enumerate() {
        let chars: Vec<char> = item.text.chars().collect();
        let at: Vec<usize> = item.text.char_indices().map(|(byte, _)| byte).collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c == '\n' && !collapse {
                pieces.push(Piece { kind: Kind::Break, run, text: String::new(), start: at[i], breaks_before: false });
                last_space = true;
                joins = false;
                i += 1;
                continue;
            }
            if is_space(c) {
                let start = i;
                while i < chars.len() && is_space(chars[i]) && (collapse || chars[i] != '\n') {
                    i += 1;
                }
                if collapse {
                    if !last_space {
                        pieces.push(Piece { kind: Kind::Space, run, text: " ".to_string(), start: at[start], breaks_before: true });
                    }
                } else {
                    let text: String = chars[start..i].iter().collect();
                    pieces.push(Piece { kind: Kind::Space, run, text, start: at[start], breaks_before: true });
                }
                last_space = true;
                joins = false;
                continue;
            }
            let start = i;
            while i < chars.len() && !is_space(chars[i]) {
                i += 1;
            }
            // A hyphen between two letters or digits is a break opportunity after it.
            let mut seg = start;
            let mut joined = joins;
            for j in start..i {
                let hyphen = chars[j] == '-'
                    && j > start
                    && j + 1 < i
                    && chars[j - 1].is_alphanumeric()
                    && chars[j + 1].is_alphanumeric();
                if hyphen {
                    let text: String = chars[seg..=j].iter().collect();
                    pieces.push(Piece { kind: Kind::Word, run, text, start: at[seg], breaks_before: !joined });
                    seg = j + 1;
                    joined = false;
                }
            }
            let text: String = chars[seg..i].iter().collect();
            pieces.push(Piece { kind: Kind::Word, run, text, start: at[seg], breaks_before: !joined });
            joins = true;
            last_space = false;
        }
    }
    pieces
}

// shortcut: line breaks compare sums of per-piece widths, and measure_text rounds each piece up, so a line can break a pixel or two early or late at DPI scales; upgrade when measure_text returns unrounded widths.

/// Width and height of `text` drawn as one string. It is measured between two letters, so a leading or
/// trailing space keeps its advance (a lone trailing space can measure as zero), and the bare pair is
/// subtracted to leave the text's own width.
fn measure_drawn(text: &str, style: &aura_layout::Style, measure: &mut Measure<'_>) -> (f32, f32) {
    let (fs, fw, lh, ls) = (style.font_size, style.font_weight, style.line_height, style.letter_spacing);
    let (bare, height) = measure("aa", fs, fw, lh, ls, None);
    let (spaced, _) = measure(&format!("a{text}a"), fs, fw, lh, ls, None);
    ((spaced - bare).max(0.0), height)
}

/// A segment longer than this measures each span boundary from the one before, and not from its start.
const MAX_WHOLE_PREFIX: usize = 4096;

/// The area each pointer span of `run` covers on `segment`, whose pieces are `pieces`, as `layout_paragraph` lists them.
/// The pieces and the spans are both in the order of the text.
fn pointer_areas(
    segment: &Segment,
    pieces: &[(usize, usize, usize)],
    run: &InlineRun,
    measure: &mut Measure<'_>,
) -> Vec<(usize, f32, f32)> {
    let mut areas = Vec::new();
    let (Some(&(first, ..)), Some(&(last, _, len))) = (pieces.first(), pieces.last()) else { return areas };
    let skipped = run.pointer.partition_point(|span| span.range.end <= first);
    // The last boundary measured, and its `x`.
    let mut known = (0, 0.0);
    let mut x_of = |end: usize| {
        if end == segment.text.len() {
            return segment.width;
        }
        let from = if segment.text.len() > MAX_WHOLE_PREFIX { known } else { (0, 0.0) };
        if end > from.0 {
            known = (end, from.1 + measure_drawn(&segment.text[from.0..end], &run.style, measure).0);
            known.1
        } else {
            from.1
        }
    };
    for (index, span) in run.pointer.iter().enumerate().skip(skipped) {
        if span.range.start >= last + len {
            break;
        }
        // The bytes of the segment's text that are in the span: from the first piece it reaches to the last.
        let reached = pieces.partition_point(|&(source, _, len)| source + len <= span.range.start);
        let held = pieces[reached..].iter().take_while(|&&(source, ..)| source < span.range.end).map(|&(source, at, len)| {
            let (from, to) = (span.range.start.max(source), span.range.end.min(source + len));
            (at + from - source, at + to - source)
        });
        let Some((from, to)) = held.reduce(|a, b| (a.0, b.1)) else { continue };
        let left = x_of(from);
        areas.push((index, segment.x + left, x_of(to) - left));
    }
    areas
}

/// The runs with `text-transform: uppercase` applied, and their pointer spans moved with the text. None when the text
/// is already so: only a run whose case a hover changes keeps the text as written.
fn uppercased(runs: &[InlineRun]) -> Option<Vec<InlineRun>> {
    let pending = |run: &InlineRun| run.style.text_uppercase && run.text.chars().any(char::is_lowercase);
    if !runs.iter().any(pending) {
        return None;
    }
    let cased = |run: &InlineRun| {
        let mut out = run.clone();
        if pending(run) {
            let moved = |end: usize| run.text[..end].to_uppercase().len();
            out.text = run.text.to_uppercase();
            for span in out.pointer.iter_mut() {
                span.range = moved(span.range.start)..moved(span.range.end);
            }
        }
        out
    };
    Some(runs.iter().map(cased).collect())
}

/// Lays out the runs in `max_width` (None never breaks). Measure and paint both call this.
pub fn layout_paragraph(
    runs: &[InlineRun],
    mode: WrapMode,
    max_width: Option<f32>,
    measure: &mut Measure<'_>,
) -> ParagraphLayout {
    let breaks = match mode {
        WrapMode::Normal | WrapMode::PreWrap => max_width,
        WrapMode::NoWrap | WrapMode::Pre => None,
    };
    let collapse = matches!(mode, WrapMode::Normal | WrapMode::NoWrap);
    let cased = uppercased(runs);
    let runs = cased.as_deref().unwrap_or(runs);
    let mut lines: Vec<Vec<Placed>> = Vec::new();
    let mut cur: Vec<Placed> = Vec::new();
    let mut cur_w = 0.0f32;
    let mut pending: Option<Placed> = None;
    for piece in split(runs, mode) {
        let run = piece.run;
        let style = &runs[run].style;
        let (fs, fw, lh, ls) = (style.font_size, style.font_weight, style.line_height, style.letter_spacing);
        match piece.kind {
            Kind::Break => {
                let (_, height) = measure("", fs, fw, lh, ls, None);
                cur.push(Placed { run, text: String::new(), start: piece.start, width: 0.0, height });
                lines.push(std::mem::take(&mut cur));
                cur_w = 0.0;
                pending = None;
            }
            Kind::Space => {
                let (width, height) = measure_drawn(&piece.text, style, measure);
                let placed = Placed { run, text: piece.text, start: piece.start, width, height };
                if !collapse {
                    cur_w += width;
                    cur.push(placed);
                } else if !cur.is_empty() {
                    pending = Some(placed);
                }
            }
            Kind::Word => {
                let (width, height) = measure(&piece.text, fs, fw, lh, ls, None);
                let gap = pending.as_ref().map_or(0.0, |p| p.width);
                if piece.breaks_before && !cur.is_empty() {
                    if let Some(max) = breaks {
                        if cur_w + gap + width > max + 0.01 {
                            lines.push(std::mem::take(&mut cur));
                            cur_w = 0.0;
                            pending = None;
                        }
                    }
                }
                if let Some(space) = pending.take() {
                    cur_w += space.width;
                    cur.push(space);
                }
                cur_w += width;
                cur.push(Placed { run, text: piece.text, start: piece.start, width, height });
            }
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }

    let mut y = 0.0f32;
    let mut widest = 0.0f32;
    let mut out = Vec::with_capacity(lines.len());
    for placed in lines {
        let height = placed.iter().fold(0.0f32, |h, p| h.max(p.height));
        let mut segments: Vec<Segment> = Vec::new();
        // For each segment, the pieces in it of a run with pointer spans: where each starts in the run's text and in the
        // segment's, and how long it is.
        let mut sources: Vec<Vec<(usize, usize, usize)>> = Vec::new();
        for p in placed {
            if p.text.is_empty() {
                continue;
            }
            let heard = !runs[p.run].pointer.is_empty();
            let len = p.text.len();
            if let (Some(last), Some(pieces)) = (segments.last_mut(), sources.last_mut()) {
                if last.run == p.run {
                    if heard {
                        pieces.push((p.start, last.text.len(), len));
                    }
                    last.text.push_str(&p.text);
                    last.height = last.height.max(p.height);
                    continue;
                }
            }
            sources.push(if heard { vec![(p.start, 0, len)] } else { Vec::new() });
            segments.push(Segment { run: p.run, text: p.text, x: 0.0, y: 0.0, width: 0.0, height: p.height, pointer: Vec::new() });
        }
        // Each segment is painted as one string, so the next one starts where this one's own measure ends.
        // Summing the pieces instead adds a rounding error per piece at every run boundary.
        let mut x = 0.0f32;
        for (segment, pieces) in segments.iter_mut().zip(&sources) {
            let (width, _) = measure_drawn(&segment.text, &runs[segment.run].style, measure);
            segment.x = x;
            segment.width = width;
            segment.pointer = pointer_areas(segment, pieces, &runs[segment.run], measure);
            x += width;
        }
        // Pieces sit on the line's bottom edge, a stand-in for a shared baseline.
        // shortcut: bottom alignment, not baseline alignment, because measure_text reports no baseline; upgrade when it does.
        for segment in &mut segments {
            segment.y = height - segment.height;
        }
        widest = widest.max(x);
        out.push(Line { y, width: x, height, segments });
        y += height;
    }
    ParagraphLayout { width: widest, height: y, lines: out }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every char is 10px wide and each line is 20px tall.
    fn fake(text: &str, _fs: f32, _fw: u16, _lh: f32, _ls: f32, _max: Option<f32>) -> (f32, f32) {
        (text.chars().count() as f32 * 10.0, 20.0)
    }

    fn run(text: &str) -> InlineRun {
        InlineRun { text: text.to_string(), style: aura_layout::Style::default(), on_click: None, pointer: Box::default(), hover: None, boxes: Box::default() }
    }

    fn link(text: &str) -> InlineRun {
        InlineRun { on_click: Some(crate::element::ClickHandler::new(|| {})), ..run(text) }
    }

    fn line_texts(layout: &ParagraphLayout) -> Vec<String> {
        layout.lines.iter().map(|line| line.segments.iter().map(|s| s.text.as_str()).collect()).collect()
    }

    fn sample() -> Vec<InlineRun> {
        vec![run("Hello "), link("world"), run(" foo bar")]
    }

    #[test]
    fn breaks_across_runs_into_two_lines() {
        let layout = layout_paragraph(&sample(), WrapMode::Normal, Some(110.0), &mut fake);
        assert_eq!(line_texts(&layout), vec!["Hello world", "foo bar"]);
        assert_eq!(layout.width, 110.0);
        assert_eq!(layout.height, 40.0);
    }

    #[test]
    fn link_fragment_stays_on_the_first_line_at_its_offset() {
        let layout = layout_paragraph(&sample(), WrapMode::Normal, Some(110.0), &mut fake);
        let link = layout.lines[0].segments.iter().find(|s| s.run == 1).expect("the link is on line one");
        assert_eq!(link.x, 60.0);
        assert_eq!(link.text, "world");
    }

    #[test]
    fn whitespace_collapses_across_run_boundaries() {
        let runs = vec![run("a  "), run("   b")];
        let layout = layout_paragraph(&runs, WrapMode::Normal, None, &mut fake);
        assert_eq!(line_texts(&layout), vec!["a b"]);
        assert_eq!(layout.width, 30.0);
    }

    #[test]
    fn nowrap_keeps_one_line() {
        let layout = layout_paragraph(&sample(), WrapMode::NoWrap, Some(110.0), &mut fake);
        assert_eq!(line_texts(&layout), vec!["Hello world foo bar"]);
        assert_eq!(layout.lines.len(), 1);
    }

    #[test]
    fn pre_keeps_newlines_and_spaces() {
        let runs = vec![run("a  b\nc")];
        let layout = layout_paragraph(&runs, WrapMode::Pre, None, &mut fake);
        assert_eq!(line_texts(&layout), vec!["a  b", "c"]);
        assert_eq!(layout.height, 40.0);
    }

    #[test]
    fn pre_wrap_breaks_at_spaces_and_keeps_them() {
        let runs = vec![run("aa bb  cc")];
        let layout = layout_paragraph(&runs, WrapMode::PreWrap, Some(60.0), &mut fake);
        assert_eq!(line_texts(&layout), vec!["aa bb  ", "cc"]);
    }

    #[test]
    fn a_wide_word_overflows_its_line() {
        let runs = vec![run("abcdefghijkl")];
        let layout = layout_paragraph(&runs, WrapMode::Normal, Some(50.0), &mut fake);
        assert_eq!(line_texts(&layout), vec!["abcdefghijkl"]);
        assert_eq!(layout.width, 120.0);
    }

    #[test]
    fn breaks_after_a_hyphen() {
        let runs = vec![run("well-known x")];
        let layout = layout_paragraph(&runs, WrapMode::Normal, Some(60.0), &mut fake);
        assert_eq!(line_texts(&layout), vec!["well-", "known", "x"]);
    }

    #[test]
    fn one_space_gap_when_both_runs_touch_the_boundary() {
        // "you can " ends in a space, " and" starts with one; each boundary keeps exactly one space.
        let runs = vec![run("you can "), link("learn"), run(" and")];
        let layout = layout_paragraph(&runs, WrapMode::Normal, None, &mut fake);
        let placed: Vec<(String, f32)> = layout.lines[0]
            .segments
            .iter()
            .map(|s| (s.text.clone(), s.x))
            .collect();
        assert_eq!(placed, vec![("you can ".to_string(), 0.0), ("learn".to_string(), 80.0), (" and".to_string(), 130.0)]);
        // "and" starts one 10px space after "learn" ends at 130.
        assert_eq!(layout.width, 170.0);
    }

    #[test]
    fn pieces_sit_on_the_bottom_of_a_taller_line() {
        let small = InlineRun {
            style: aura_layout::Style { font_size: 10.0, ..Default::default() },
            ..run("a")
        };
        let large = InlineRun {
            style: aura_layout::Style { font_size: 20.0, ..Default::default() },
            ..run("b")
        };
        let mut measure = |t: &str, fs: f32, _: u16, _: f32, _: f32, _: Option<f32>| (t.chars().count() as f32 * 10.0, fs);
        let layout = layout_paragraph(&[small, large], WrapMode::Normal, None, &mut measure);
        assert_eq!(layout.height, 20.0);
        assert_eq!(layout.lines[0].segments[0].y, 10.0);
        assert_eq!(layout.lines[0].segments[1].y, 0.0);
    }
}
