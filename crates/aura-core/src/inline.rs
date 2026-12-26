//! Line breaking for text-only paragraphs. `layout_paragraph` is shared by measure and paint,
//! so the size a paragraph reports always matches the segments it paints.
//!
//! shortcut: break opportunities are spaces and hyphens inside one run only (no UAX #14), so
//! scripts without spaces do not break, upgrade with unicode-linebreak once Cargo.toml may change.

use std::collections::HashMap;

use aura_layout::{Style, Val, LINE_HEIGHT_NORMAL};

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
    /// The parts of the inline boxes that are on this line, each before the ones inside it.
    pub boxes: Vec<BoxFragment>,
}

/// The part of an inline box on one line, its padding and border included. `x` and `y` are as in `Segment`.
#[derive(Debug, Clone, PartialEq)]
pub struct BoxFragment {
    /// The box is `boxes[slot]` of the run `run`, the first one of it on the line.
    pub run: usize,
    pub slot: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Whether the box starts and ends here. Another fragment has no edge on that side (`box-decoration-break: slice`).
    pub first: bool,
    pub last: bool,
}

/// The padding and the border of an inline box: top, right, bottom, left. A length that needs the size of a box is 0.
pub fn inline_edges(style: &Style) -> ([f32; 4], [f32; 4]) {
    let px = |val: Val| if let Val::Px(px) = val { px } else { 0.0 };
    let Style { padding, border_widths, border_width, .. } = style;
    ([padding.top, padding.right, padding.bottom, padding.left].map(px), border_widths.map(|width| width.max(*border_width)))
}

/// How much room an inline box takes past its text on each side: top, right, bottom, left.
fn outset(style: &Style) -> [f32; 4] {
    let (padding, border) = inline_edges(style);
    std::array::from_fn(|side| padding[side] + border[side])
}

/// The fields of a style that change how much room its text takes.
pub(crate) fn font(style: &Style) -> (f32, u16, f32, f32, bool) {
    (style.font_size, style.font_weight, style.line_height, style.letter_spacing, style.text_uppercase)
}

/// Whether two styles of an inline box give it the same room, in the line and around it.
pub(crate) fn same_box_room(a: &Style, b: &Style) -> bool {
    font(a) == font(b) && outset(a) == outset(b) && a.white_space_nowrap == b.white_space_nowrap
}

/// Whether two runs of the same text take the same room.
pub(crate) fn same_room(a: &InlineRun, b: &InlineRun) -> bool {
    font(&a.style) == font(&b.style)
        && a.inline_boxes().count() == b.inline_boxes().count()
        && a.inline_boxes().zip(b.inline_boxes()).all(|((_, a), (_, b))| a.key == b.key && same_box_room(&a.style, &b.style))
}

/// Where the boxes of a paragraph start and end in its pieces.
struct Extents {
    /// By the box's key: its first and last words, among the pieces. A box of no words is not drawn.
    boxes: HashMap<u64, Extent>,
    /// The left edges before each piece, and the right ones after it.
    edges: Vec<(f32, f32)>,
}

struct Extent {
    first: usize,
    last: usize,
    outset: [f32; 4],
    /// The font's own line, which the padding and border go around, from the top of the text's line box, and its height.
    top: f32,
    content: f32,
    line: f32,
}

impl Extents {
    fn new(runs: &[InlineRun], pieces: &[Piece], measure: &mut Measure<'_>) -> Self {
        let mut boxes: HashMap<u64, Extent> = HashMap::new();
        let mut edges = Vec::new();
        if runs.iter().all(|run| run.inline_boxes().next().is_none()) {
            return Self { boxes, edges };
        }
        for (at, piece) in pieces.iter().enumerate().filter(|(_, piece)| piece.kind == Kind::Word) {
            for (_, inline) in runs[piece.run].inline_boxes() {
                let new = || {
                    let style = &inline.style;
                    let mut height = |ratio| measure("aa", style.font_size, style.font_weight, ratio, style.letter_spacing, None).1;
                    let (content, line) = (height(LINE_HEIGHT_NORMAL), height(style.line_height));
                    // The spare leading is split as the renderer splits it.
                    let top = ((line - content) * 0.5).floor();
                    Extent { first: at, last: at, outset: outset(style), top, content, line }
                };
                boxes.entry(inline.key).or_insert_with(new).last = at;
            }
        }
        edges.resize(pieces.len(), (0.0, 0.0));
        for extent in boxes.values() {
            edges[extent.first].0 += extent.outset[3];
            edges[extent.last].1 += extent.outset[1];
        }
        Self { boxes, edges }
    }

    fn edges_of(&self, piece: usize) -> (f32, f32) {
        self.edges.get(piece).copied().unwrap_or_default()
    }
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
    piece: usize,
    run: usize,
    text: String,
    start: usize,
    width: f32,
    height: f32,
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')
}

/// Whether no line breaks inside the run.
// shortcut: `nowrap` is kept inside an inline box only, so that of a plain span still wraps, upgrade when ract-js stops setting it on `code` and `kbd` for their flex row.
fn keeps_line(run: &InlineRun) -> bool {
    run.inline_boxes().any(|(_, inline)| inline.style.white_space_nowrap)
}

/// For each word of a run that keeps its line, how much comes after it with no break before. None when there is no such run.
fn unbroken(runs: &[InlineRun], pieces: &[Piece], extents: &Extents, measure: &mut Measure<'_>) -> Option<Vec<f32>> {
    runs.iter().any(keeps_line).then(|| {
        let mut out = vec![0.0; pieces.len()];
        let mut after: Option<f32> = None;
        for (at, piece) in pieces.iter().enumerate().rev() {
            let (width, _) = measure_drawn(&piece.text, &runs[piece.run].style, measure);
            after = match piece.kind {
                Kind::Break => None,
                Kind::Space => after.map(|after| after + width),
                Kind::Word => {
                    let rest = after.unwrap_or(0.0);
                    if keeps_line(&runs[piece.run]) {
                        out[at] = rest;
                    }
                    let (left, right) = extents.edges_of(at);
                    (!piece.breaks_before).then_some(left + width + right + rest)
                }
            };
        }
        out
    })
}

/// Cuts the runs into pieces. Collapsing modes drop spaces at a line start and repeats across runs.
fn split(runs: &[InlineRun], mode: WrapMode) -> Vec<Piece> {
    let collapse = matches!(mode, WrapMode::Normal | WrapMode::NoWrap);
    let mut pieces = Vec::new();
    let mut last_space = true;
    let mut joins = false;
    for (run, item) in runs.iter().enumerate() {
        let nowrap = keeps_line(item);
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
                        joins = nowrap;
                    } else if !nowrap {
                        joins = false;
                    }
                } else {
                    let text: String = chars[start..i].iter().collect();
                    pieces.push(Piece { kind: Kind::Space, run, text, start: at[start], breaks_before: true });
                    joins = nowrap;
                }
                last_space = true;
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
                let hyphen = !nowrap
                    && chars[j] == '-'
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
    let pieces = split(runs, mode);
    let extents = Extents::new(runs, &pieces, measure);
    let unbroken = unbroken(runs, &pieces, &extents, measure);
    for (at, piece) in pieces.into_iter().enumerate() {
        let run = piece.run;
        let style = &runs[run].style;
        let (fs, fw, lh, ls) = (style.font_size, style.font_weight, style.line_height, style.letter_spacing);
        match piece.kind {
            Kind::Break => {
                let (_, height) = measure("", fs, fw, lh, ls, None);
                cur.push(Placed { piece: at, run, text: String::new(), start: piece.start, width: 0.0, height });
                lines.push(std::mem::take(&mut cur));
                cur_w = 0.0;
                pending = None;
            }
            Kind::Space => {
                let (width, height) = measure_drawn(&piece.text, style, measure);
                let placed = Placed { piece: at, run, text: piece.text, start: piece.start, width, height };
                if !collapse {
                    cur_w += width;
                    cur.push(placed);
                } else if !cur.is_empty() {
                    pending = Some(placed);
                }
            }
            Kind::Word => {
                let (width, height) = measure(&piece.text, fs, fw, lh, ls, None);
                let (left, right) = extents.edges_of(at);
                let width = left + width + right;
                let gap = pending.as_ref().map_or(0.0, |p| p.width);
                if piece.breaks_before && !cur.is_empty() {
                    if let Some(max) = breaks {
                        let after = unbroken.as_ref().map_or(0.0, |after| after[at]);
                        if cur_w + gap + width + after > max + 0.01 {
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
                cur.push(Placed { piece: at, run, text: piece.text, start: piece.start, width, height });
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
        let on_line = placed.first().map_or(0, |p| p.piece)..placed.last().map_or(0, |p| p.piece + 1);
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
        let mut boxes: Vec<BoxFragment> = Vec::new();
        // The boxes that the text before is in, outermost first: the key, and the index of the fragment.
        let mut open: Vec<(u64, usize)> = Vec::new();
        for (segment, pieces) in segments.iter_mut().zip(&sources) {
            close_boxes(&mut open, &mut boxes, &mut x, &extents, Some(&runs[segment.run]));
            for (slot, inline) in runs[segment.run].inline_boxes() {
                let Some(extent) = extents.boxes.get(&inline.key) else { continue };
                if open.iter().any(|(key, _)| *key == inline.key) {
                    continue;
                }
                let first = on_line.contains(&extent.first);
                open.push((inline.key, boxes.len()));
                boxes.push(BoxFragment {
                    run: segment.run,
                    slot,
                    x,
                    y: height - extent.line + extent.top - extent.outset[0],
                    width: 0.0,
                    height: extent.outset[0] + extent.content + extent.outset[2],
                    first,
                    last: on_line.contains(&extent.last),
                });
                if first {
                    x += extent.outset[3];
                }
            }
            let (width, _) = measure_drawn(&segment.text, &runs[segment.run].style, measure);
            segment.x = x;
            segment.width = width;
            segment.pointer = pointer_areas(segment, pieces, &runs[segment.run], measure);
            x += width;
        }
        close_boxes(&mut open, &mut boxes, &mut x, &extents, None);
        // Pieces sit on the line's bottom edge, a stand-in for a shared baseline.
        // shortcut: bottom alignment, not baseline alignment, because measure_text reports no baseline; upgrade when it does.
        for segment in &mut segments {
            segment.y = height - segment.height;
        }
        widest = widest.max(x);
        out.push(Line { y, width: x, height, segments, boxes });
        y += height;
    }
    ParagraphLayout { width: widest, height: y, lines: out }
}

/// Ends at `x` the open boxes that the run `next` is not in, from the innermost out, each with its right edge if it ends here.
fn close_boxes(
    open: &mut Vec<(u64, usize)>,
    boxes: &mut [BoxFragment],
    x: &mut f32,
    extents: &Extents,
    next: Option<&InlineRun>,
) {
    while let Some(&(key, index)) = open.last() {
        if next.is_some_and(|run| run.inline_boxes().any(|(_, inline)| inline.key == key)) {
            break;
        }
        let fragment = &mut boxes[index];
        if fragment.last {
            *x += extents.boxes[&key].outset[1];
        }
        fragment.width = *x - fragment.x;
        open.pop();
    }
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

    /// A run in an inline box of `padding` (top and bottom, left and right) and a border of 1px.
    fn boxed(key: u64, text: &str, vertical: f32, horizontal: f32) -> InlineRun {
        let (v, h) = (Val::Px(vertical), Val::Px(horizontal));
        let padding = aura_layout::Edges { top: v, right: h, bottom: v, left: h };
        let style = Style { padding, border_width: 1.0, ..Style::default() };
        let inline = crate::element::InlineBox { key, style, hover: None, on_click: None, pointer: Vec::new(), own: 0 };
        InlineRun { boxes: Box::new([crate::element::RunBox::Box(std::rc::Rc::new(inline))]), ..run(text) }
    }

    /// The fragments of each line: x, y, width, height, and whether the box starts and ends there.
    fn fragments(layout: &ParagraphLayout) -> Vec<Vec<(f32, f32, f32, f32, bool, bool)>> {
        let of = |b: &BoxFragment| (b.x, b.y, b.width, b.height, b.first, b.last);
        layout.lines.iter().map(|line| line.boxes.iter().map(of).collect()).collect()
    }

    #[test]
    fn an_inline_box_takes_room_in_the_line_and_none_above_or_below() {
        let runs = [run("a "), boxed(1, "bb", 2.0, 6.0), run(" c")];
        let layout = layout_paragraph(&runs, WrapMode::Normal, None, &mut fake);
        assert_eq!(layout.lines[0].segments.iter().map(|s| s.x).collect::<Vec<_>>(), [0.0, 27.0, 54.0]);
        assert_eq!(fragments(&layout), [[(20.0, -3.0, 34.0, 26.0, true, true)]]);
        assert_eq!((layout.width, layout.height), (74.0, 20.0));
    }

    #[test]
    fn an_inline_box_that_wraps_has_its_left_edge_on_the_first_line_and_its_right_one_on_the_last() {
        let runs = [run("aa "), boxed(1, "bbb ccc", 2.0, 6.0), run(" d")];
        let layout = layout_paragraph(&runs, WrapMode::Normal, Some(100.0), &mut fake);
        assert_eq!(line_texts(&layout), ["aa bbb", "ccc d"]);
        assert_eq!(fragments(&layout), [[(30.0, -3.0, 37.0, 26.0, true, false)], [(0.0, -3.0, 37.0, 26.0, false, true)]]);
        assert_eq!(layout.lines[1].segments.iter().map(|s| s.x).collect::<Vec<_>>(), [0.0, 37.0]);
        assert_eq!(layout.height, 40.0);
        let last_px = layout_paragraph(&runs, WrapMode::Normal, Some(104.0), &mut fake);
        assert_eq!(line_texts(&last_px), ["aa bbb", "ccc d"], "the right edge counts for the break");
        assert_eq!(line_texts(&layout_paragraph(&runs, WrapMode::Normal, Some(114.0), &mut fake)), ["aa bbb ccc", "d"]);
    }

    #[test]
    fn an_inline_box_that_does_not_wrap_goes_whole_to_the_next_line() {
        let mut tag = boxed(1, "bbb ccc", 0.0, 6.0);
        let crate::element::RunBox::Box(inline) = &mut tag.boxes[0] else { panic!("a box") };
        std::rc::Rc::get_mut(inline).unwrap().style.white_space_nowrap = true;
        let layout = layout_paragraph(&[run("aa "), tag, run(" d")], WrapMode::Normal, Some(100.0), &mut fake);
        assert_eq!(line_texts(&layout), ["aa", "bbb ccc", "d"]);
    }

    #[test]
    fn nested_inline_boxes_have_their_edges_side_by_side() {
        let (outer, inner) = (boxed(1, "a ", 0.0, 4.0), boxed(2, "b", 0.0, 2.0));
        let both = InlineRun { boxes: outer.boxes.iter().chain(inner.boxes.iter()).cloned().collect(), ..run("b") };
        let layout = layout_paragraph(&[outer, both, run("c")], WrapMode::Normal, None, &mut fake);
        assert_eq!(fragments(&layout), [[(0.0, -1.0, 46.0, 22.0, true, true), (25.0, -1.0, 16.0, 22.0, true, true)]]);
        assert_eq!(layout.lines[0].segments[2].x, 46.0);
    }
}
