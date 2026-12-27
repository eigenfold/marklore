//! Where a shaped text wraps: its lines at a width, and its height at any
//! width from laying it out once (`TextWraps`).

use super::{BlockLayout, Draw, Flat, Piece, TextStyle, base_line_metrics, line_vertical_extents};
use gpui::{Pixels, Window, px};
use marklore_core::edit::ATOM;
use std::borrow::Cow;
use std::ops::Range;

/// The narrowest a text is wrapped at.
pub(super) const MIN_WRAP_WIDTH: Pixels = px(24.0);

pub(super) fn line_breaks(text: &str) -> Vec<usize> {
    thread_local! {
        static LINE_SEGMENTER: icu_segmenter::LineSegmenterBorrowed<'static> =
            icu_segmenter::LineSegmenter::new_for_non_complex_scripts(Default::default());
    }
    // Treat inline objects like letters for line breaking, preserving byte
    // offsets. This keeps a formula or code pill attached to adjacent text.
    let text = if text.contains(ATOM) {
        Cow::Owned(text.replace(ATOM, "ạ"))
    } else {
        Cow::Borrowed(text)
    };
    LINE_SEGMENTER.with(|seg| seg.segment_str(&text).collect())
}

/// Map shaped advances back to source bytes. Multiple glyphs in a cluster
/// share an index, and RTL runs can list indices in visual order.
pub(super) fn add_shaped_advances(piece: &Piece, start: usize, advances: &mut [Pixels]) {
    let Draw::Text(line) = &piece.draw else { return };
    let mut x = line.width;
    let mut first = None;
    for glyph in line.runs.iter().rev().flat_map(|r| r.glyphs.iter().rev()) {
        let at = piece.range.start - start + glyph.index;
        advances[at] += x - glyph.position.x;
        x = glyph.position.x;
        first = Some(at);
    }
    if let Some(at) = first {
        advances[at] += x;
    }
    if piece.pill.is_some_and(|pill| pill.inset) {
        advances[piece.range.start - start] += piece.text_pad();
        if let Some((last, _)) = line.text.char_indices().next_back() {
            advances[piece.range.start - start + last] += piece.text_pad();
        }
    }
}

struct Grapheme {
    at: usize,
    width: Pixels,
    /// A line may start here.
    breaks: bool,
    /// Starts with a space.
    blank: bool,
    /// A space alone: it hangs past a wrap, kept at the end of the wrapped
    /// line instead of starting the next one. Adapted from `gpui-kit`
    /// (`crates/base/src/text/inline_flow.rs::hanging_len`, Apache-2.0).
    hangs: bool,
}

/// A text without hard breaks, as wrapping looks at it.
struct Wrap {
    graphemes: Vec<Grapheme>,
    len: usize,
}

impl Wrap {
    fn new(text: &str, advances: &[Pixels]) -> Self {
        thread_local! {
            static GRAPHEME_SEGMENTER: icu_segmenter::GraphemeClusterSegmenterBorrowed<'static> =
                icu_segmenter::GraphemeClusterSegmenter::new();
        }
        let cuts: Vec<usize> = GRAPHEME_SEGMENTER.with(|seg| seg.segment_str(text).collect());
        let mut breaks = line_breaks(text).into_iter().peekable();
        let graphemes = cuts
            .windows(2)
            .map(|cut| {
                let (at, to) = (cut[0], cut[1]);
                while breaks.next_if(|&b| b < at).is_some() {}
                Grapheme {
                    at,
                    width: advances[at..to].iter().copied().sum(),
                    breaks: breaks.peek() == Some(&at),
                    blank: text.as_bytes()[at] == b' ',
                    hangs: &text[at..to] == " ",
                }
            })
            .collect();
        Self { graphemes, len: text.len() }
    }

    fn lines(&self, wrap_width: Pixels) -> Vec<Range<usize>> {
        let byte_at = |g: usize| self.graphemes.get(g).map_or(self.len, |g| g.at);
        let mut out = Vec::new();
        let mut first = 0;
        while first < self.graphemes.len() {
            let mut opportunity = None;
            let mut width = px(0.0);
            let mut seen_text = false;
            let mut end = self.graphemes.len();
            for (i, g) in self.graphemes.iter().enumerate().skip(first) {
                if g.breaks && seen_text {
                    opportunity = Some((i, width));
                }
                seen_text |= !g.blank;
                width += g.width;
                if width > wrap_width && i > first {
                    end = opportunity
                        .filter(|&(_, before)| width - before <= wrap_width)
                        .map_or(i, |(b, _)| b);
                    end += self.graphemes[end..].iter().take_while(|g| g.hangs).count();
                    break;
                }
            }
            out.push(byte_at(first)..byte_at(end));
            first = end;
        }
        out
    }
}

pub(super) fn wrap_shaped(text: &str, advances: &[Pixels], wrap_width: Pixels) -> Vec<Range<usize>> {
    Wrap::new(text, advances).lines(wrap_width)
}

/// The text between two hard breaks.
struct Segment {
    width: Pixels,
    wrap: Wrap,
    /// The pieces that can make their line taller, as `line_vertical_extents`
    /// takes them, by their place in the text and in its order.
    tall: Vec<(Range<usize>, (Pixels, Pixels, Pixels, bool))>,
}

/// The lines a text has at any width, from laying it out once.
pub(crate) struct TextWraps {
    segments: Vec<Segment>,
    /// `base_line_metrics` of its style.
    base: (Pixels, Pixels, Pixels),
}

impl TextWraps {
    /// The lines the text has before any wrapping.
    pub(crate) fn own_lines(&self) -> usize {
        self.segments.len()
    }

    /// The height of the text laid out `width` wide.
    pub(crate) fn height(&self, width: Pixels) -> Pixels {
        let (base_a, base_d, half) = self.base;
        let width = width.max(MIN_WRAP_WIDTH);
        let mut y = px(0.0);
        for segment in &self.segments {
            let lines = if segment.width <= width { vec![Range { start: 0, end: segment.wrap.len }] } else { segment.wrap.lines(width) };
            let mut tall = &segment.tall[..];
            for line in lines {
                tall = &tall[tall.partition_point(|(r, _)| r.end <= line.start)..];
                let on_line = tall.iter().take_while(|(r, _)| r.start < line.end);
                let (asc, desc) = line_vertical_extents(base_a, base_d, half, on_line.map(|&(_, piece)| piece));
                y = y + asc + desc;
            }
        }
        y
    }
}

impl BlockLayout {
    /// The lines at any width of `flat`, which this lays out unwrapped.
    pub(crate) fn wraps(&self, flat: &Flat, style: &TextStyle, window: &mut Window) -> TextWraps {
        let text = flat.text.replace('\n', " ");
        let segments = self
            .lines
            .iter()
            .map(|line| {
                let pieces = || line.pieces.iter().filter(|p| !matches!(p.draw, Draw::Break));
                let start = pieces().next().map_or(line.range.end, |p| p.range.start);
                let end = pieces().last().map_or(start, |p| p.range.end);
                let mut advances = vec![px(0.0); end - start];
                for piece in pieces() {
                    if piece.is_atom {
                        advances[piece.range.start - start] = piece.width;
                    } else {
                        add_shaped_advances(piece, start, &mut advances);
                    }
                }
                Segment {
                    width: pieces().map(|p| p.width).sum(),
                    wrap: Wrap::new(&text[start..end], &advances),
                    tall: pieces()
                        .map(|p| (p.range.start - start..p.range.end - start, p.line_extents()))
                        .filter(|&(_, (_, _, y_offset, grows))| grows || y_offset != px(0.0))
                        .collect(),
                }
            })
            .collect();
        TextWraps { segments, base: base_line_metrics(style, window) }
    }
}
