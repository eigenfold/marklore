//! Laying out and drawing one text block (paragraph, heading, list item
//! text): its flat text wrapped into lines, inline objects (formulas, code,
//! links, raw HTML) placed in the line with their own width, ascent and
//! descent, so a formula sits on the text baseline. The same layout answers
//! where the caret is and which character a click hits.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, AvailableSpace, Bounds, Corners, CursorStyle, DispatchPhase, Element, ElementId, Entity, Font, FontStyle,
    FontWeight, GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId,
    MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, ShapedLine, SharedString, StrikethroughStyle, Style, TextAlign, TextRun,
    UnderlineStyle, Window, fill, point, px, quad, relative, size,
};
use marklore_core::edit::{ATOM, Caret, Flat, LinkMeta, TextPath};
use marklore_core::htmlmark::HtmlMark;
use marklore_core::model::plain;
use marklore_core::rawview::{InlineAtom, inline_atom};
use marklore_core::{Inline, Marks};
use marklore_math::Formula;

use crate::backlinks::BrokenMarks;
use crate::editor::{Editor, OpenDisposition};
use crate::formula::paint_formula;
mod highlights;
mod layout_cache;
pub(crate) mod linkhover;

use layout_cache::{CachedBlockLayout, ImageLayoutScope, LAYOUT_CACHE, block_layout_bytes, layout_cache_key};

pub(crate) fn ai_mark_ink() -> Hsla {
    gpui::rgb(if crate::theme::current().is_dark() { 0xe0b25c } else { 0x8f6119 }).into()
}

#[derive(Clone)]
pub struct TextStyle {
    pub font: Font,
    pub mono: Font,
    pub size: Pixels,
    pub color: Hsla,
    pub muted: Hsla,
    pub link: Hsla,
    pub code_bg: Hsla,
    pub caret: Hsla,
    pub selection: Hsla,
    /// Line height as a multiple of the size (Marklore reads at 1.7).
    pub line_height: f32,
    pub cjk: SharedString,
    /// Display scale factor used when resolving `auto` optical weights.
    pub dpr: f32,
}

impl TextStyle {
    /// A heading of `level`: `--hN-scale` times the body size, weight 600,
    /// line height 1.3 (as `rich.css`).
    pub fn heading(&self, level: u8) -> TextStyle {
        self.heading_for_cfg(level, &crate::settings::current())
    }

    pub(crate) fn heading_for_cfg(&self, level: u8, cfg: &crate::settings::Settings) -> TextStyle {
        let mut s = self.clone();
        let scales = match cfg.reading_style {
            crate::settings::ReadingStyle::Compact => crate::sections::HEAD_SCALE_COMPACT,
            _ => crate::sections::HEAD_SCALE,
        };
        s.size = self.size * scales[(level.clamp(1, 6) - 1) as usize];
        s.font.weight = cfg.heading_font_weight(self.dpr);
        s.line_height = 1.3;
        s
    }

    pub(crate) fn table_header_for_cfg(&self, cfg: &crate::settings::Settings) -> TextStyle {
        let mut s = self.clone();
        if cfg.weight == crate::settings::TextWeight::Auto
            && cfg.typeface == crate::settings::Typeface::Yahei
        {
            s.font.weight = FontWeight::SEMIBOLD;
        } else {
            apply_strong_font(&mut s.font, self.dpr, cfg);
        }
        s
    }

    #[allow(dead_code)]
    pub(crate) fn summary_for_cfg(&self, cfg: &crate::settings::Settings) -> TextStyle {
        let mut s = self.clone();
        if cfg.typeface.is_serif_pairing() {
            apply_strong_font(&mut s.font, self.dpr, cfg);
        } else {
            s.font.weight = FontWeight::SEMIBOLD;
        }
        s
    }
}

const MAX_FORMULAS: usize = 1024;
pub type Formulas = Rc<RefCell<HashMap<(String, bool), Option<Rc<Formula>>>>>;

pub fn formula(cache: &Formulas, tex: &str, display: bool) -> Option<Rc<Formula>> {
    let mut map = cache.borrow_mut();
    let key = (tex.to_string(), display);
    if let Some(hit) = map.get(&key) { return hit.clone(); }
    let val = crate::formula::take_prewarmed_formula(tex, display).unwrap_or_else(|| {
        crate::trace::count_miss("formula");
        marklore_math::layout(tex, display).ok().map(Rc::new)
    });
    if map.len() >= MAX_FORMULAS { map.clear(); }
    map.insert(key, val.clone());
    val
}

#[derive(Clone, Copy)]
struct PillBox {
    pad_x: Pixels,
    pad_y: Pixels,
    bg: Hsla,
    border: Hsla,
    code: bool,
    inset: bool,
}

impl Piece {
    fn text_pad(&self) -> Pixels {
        self.pill.filter(|pill| pill.inset).map_or(px(0.0), |pill| pill.pad_x)
    }

    fn empty_break(range: Range<usize>, x: Pixels) -> Self {
        Self { range, x, width: px(0.0), ascent: px(0.0), descent: px(0.0), y_offset: px(0.0), pill: None, is_atom: false, draw: Draw::Break }
    }
}

enum Draw {
    Text(ShapedLine),
    Formula {
        formula: Rc<Formula>,
        color: Option<Hsla>,
        bg: Option<Hsla>,
        underline: bool,
        strike: bool,
    },
    Image(crate::images::InlineImageLayout),
    Break,
}

struct Piece {
    range: Range<usize>,
    x: Pixels,
    width: Pixels,
    ascent: Pixels,
    descent: Pixels,
    y_offset: Pixels,
    pill: Option<PillBox>,
    is_atom: bool,
    draw: Draw,
}

pub struct Line {
    pub range: Range<usize>,
    pieces: Vec<Piece>,
    highlights: Vec<(Bounds<Pixels>, Hsla)>,
    pub top: Pixels,
    pub baseline: Pixels,
    pub bottom: Pixels,
    /// Where the line starts (a table cell's text aligned to the middle or
    /// right: `BlockLayout::align_lines`).
    pub x0: Pixels,
}

pub struct BlockLayout {
    pub lines: Vec<Line>,
    pub width: Pixels,
    pub height: Pixels,
    pub(crate) line_height_px: Pixels,
    body_px: f32,
    em: Pixels,
    color: Hsla,
    cjk: SharedString,
    pub links: Vec<(Range<usize>, LinkMeta)>,
    pub broken_ranges: Vec<Range<usize>>,
    footnote_offsets: HashSet<usize>,
    /// The text laid out (set by `build`, whose cache compares it).
    pub(crate) flat: Flat,
}

/// Syntax-highlighted byte span inside a code block (`codeedit.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CodeSpan {
    pub range: Range<usize>,
    pub color: u32,
    pub bold: bool,
    pub italic: bool,
}

pub(crate) fn apply_strong_font(font: &mut Font, dpr: f32, cfg: &crate::settings::Settings) {
    font.weight = cfg.emphasis_font_weight(dpr);
}

fn font_for(style: &TextStyle, m: Marks) -> Font {
    let mut f = style.font.clone();
    if m.strong {
        apply_strong_font(&mut f, style.dpr, &crate::settings::current());
    }
    if m.em {
        f.style = FontStyle::Italic;
    }
    f
}

fn run(_style: &TextStyle, len: usize, font: Font, color: Hsla) -> TextRun {
    TextRun { len, font, color, background_color: None, underline: None, strikethrough: None }
}

fn shape(window: &mut Window, text: String, size: Pixels, runs: &[TextRun]) -> ShapedLine {
    let sw = crate::settings::with_current(|s| s.serif_weights_active());
    if let Some(split) = crate::fonts::apply_serif_cjk_weights(&text, runs, sw) {
        window.text_system().shape_line(text.into(), size, &split, None)
    } else {
        window.text_system().shape_line(text.into(), size, runs, None)
    }
}

fn is_anchor(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.starts_with("<a ") && (l.contains(" id=") || l.contains(" name=")) && !l.contains("href")
}

pub(crate) fn stroke_thickness(style: &TextStyle) -> Pixels {
    px((f32::from(style.size) / 16.0).max(1.0))
}

pub(crate) const INLINE_CODE_SCALE: f32 = 0.88;

/// Font size and box padding for inline code (`src/style.css`: `0.88em`,
/// `padding: 0.1em 0.3em`), scaled by any enclosing `sub`/`sup`/`small` factor.
pub(crate) fn inline_code_metrics_scaled(style: &TextStyle, scale: f32) -> (Pixels, Pixels, Pixels) {
    let code_size = style.size * INLINE_CODE_SCALE * scale;
    (code_size, code_size * 0.3, code_size * 0.1)
}

/// Font size and box padding for inline code (`src/style.css`: `0.88em`,
/// `padding: 0.1em 0.3em`).
#[cfg(test)]
pub(crate) fn inline_code_metrics(style: &TextStyle) -> (Pixels, Pixels, Pixels) {
    inline_code_metrics_scaled(style, 1.0)
}

/// Ascent and descent of a line from its base metrics and any tall inline
/// boxes (formulas, inline-code/kbd pills, sub/sup shifted pieces).
fn line_vertical_extents(
    base_a: Pixels,
    base_d: Pixels,
    half: Pixels,
    pieces: impl IntoIterator<Item = (Pixels, Pixels, Pixels, bool)>,
) -> (Pixels, Pixels) {
    let mut asc = base_a + half;
    let mut desc = base_d + half;
    for (p_asc, p_desc, y_offset, grows_line) in pieces {
        if grows_line || y_offset != px(0.0) {
            asc = asc.max(p_asc - y_offset);
            desc = desc.max(p_desc + y_offset);
        }
    }
    (asc, desc)
}

/// The footnotes a text shows, as `layout_full` draws them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct ShownNotes {
    /// They read as links.
    links: bool,
    /// The number of each, by its byte offset.
    nums: Vec<(usize, usize)>,
}

impl ShownNotes {
    /// Looks up the footnotes of `flat` at `path`; `occ_offsets` counts the inline footnotes
    /// of the same source that come before this text there.
    pub(crate) fn of(
        flat: &Flat,
        footnotes: Option<(&marklore_core::footnotes::FootnoteIndex, bool)>,
        path: Option<&TextPath>,
        occ_offsets: &[(String, usize)],
    ) -> Self {
        let Some((index, links)) = footnotes.filter(|(index, _)| !index.is_empty()) else {
            return Self::default();
        };
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut nums = Vec::new();
        for (at, atom) in flat.objects() {
            let Inline::Raw { source } = atom else { continue };
            let mut occ = 0;
            if marklore_core::footnotes::parse_inline_footnote(source).is_some() {
                let next = seen
                    .entry(source.as_str())
                    .or_insert_with(|| occ_offsets.iter().find(|(s, _)| s == source).map_or(0, |&(_, n)| n));
                occ = *next;
                *next += 1;
            }
            if let Some(num) = index.number_for_raw(path, source, occ) {
                nums.push((at, num));
            }
        }
        Self { links: links && !nums.is_empty(), nums }
    }

    fn number_at(&self, at: usize) -> Option<usize> {
        let ix = self.nums.binary_search_by_key(&at, |&(at, _)| at).ok()?;
        Some(self.nums[ix].1)
    }
}

/// What an object atom draws as, and its width. `note`: the number of the footnote it shows
/// and whether that reads as a link.
#[allow(clippy::too_many_arguments)]
fn atom_draw(
    a: &Inline,
    read: bool,
    in_link: bool,
    is_broken: bool,
    html_marks: &[HtmlMark],
    note: Option<(usize, bool)>,
    style: &TextStyle,
    formulas: &Formulas,
    dark: bool,
    window: &mut Window,
) -> (Draw, Pixels, Pixels, Pixels, Pixels, Option<PillBox>) {
    let em = style.size * crate::formula::math_scale(false);
    let hs = crate::htmlstyle::resolve_html_marks(html_marks, style, dark);
    let thick = stroke_thickness(style);
    let y_off = style.size * hs.y_offset_em;
    let text_piece = |window: &mut Window, text: String, r: TextRun, size: Pixels, y_offset: Pixels, pill: Option<PillBox>| {
        let mut r = r;
        r.len = text.len();
        let s = shape(window, text, size, &[r]);
        let (pad_x, pad_y) = pill
            .filter(|pill| pill.inset)
            .map_or((px(0.0), px(0.0)), |pill| (pill.pad_x, pill.pad_y));
        let (w, a, d) = (s.width + pad_x * 2.0, s.ascent + pad_y, s.descent + pad_y);
        (Draw::Text(s), w, a, d, y_offset, pill)
    };
    match a {
        Inline::Math { tex, delim } => {
            if tex.trim().is_empty() {
                let p = crate::theme::palette();
                text_piece(window, "$…$".to_string(), run(style, 0, style.mono.clone(), p.muted), style.size, px(0.0), None)
            } else {
                match formula(formulas, tex, delim.is_display()) {
                    Some(f) => {
                        let (ink_top, ink_bot) = f.vertical_ink_bounds();
                        let asc = (f.height() - ink_top).max(0.0) as f32;
                        let desc = (ink_bot - f.height()).max(0.0) as f32;
                        let (w, a, d) = (em * f.width() as f32, em * asc, em * desc);
                        (
                            Draw::Formula {
                                formula: f,
                                color: hs.color,
                                bg: hs.bg.filter(|_| highlights::mark(html_marks).is_none()),
                                underline: hs.underline == Some(true),
                                strike: hs.strike == Some(true),
                            },
                            w,
                            a,
                            d,
                            px(0.0),
                            None,
                        )
                    }
                    None => {
                        let (err_ink, err_bg) = crate::formula::math_error_colors();
                        let shown = crate::formula::math_error_inline_text(tex);
                        let pill = PillBox {
                            pad_x: px(4.0),
                            pad_y: px(1.0),
                            bg: err_bg,
                            border: Hsla { a: 0.25, ..err_ink },
                            code: false,
                            inset: true,
                        };
                        text_piece(
                            window,
                            shown,
                            run(style, 0, style.mono.clone(), err_ink),
                            style.size * 0.9,
                            px(0.0),
                            Some(pill),
                        )
                    }
                }
            }
        }
        Inline::Code { text, marks } => {
            let (code_size, pad_x, pad_y) = inline_code_metrics_scaled(style, hs.size_scale);
            let mut font = style.mono.clone();
            if hs.bold.unwrap_or(marks.strong) {
                font.weight = FontWeight::BOLD;
            }
            if hs.italic.unwrap_or(marks.em) {
                font.style = FontStyle::Italic;
            }
            let link_col = if is_broken {
                crate::theme::palette().broken_link_fg
            } else {
                style.link
            };
            let color = hs.color.unwrap_or(if in_link { link_col } else { style.color });
            let mut r = run(style, 0, font, color);
            if (in_link && !is_broken) || hs.underline == Some(true) {
                let u_color = hs.color.unwrap_or(if in_link { link_col } else { color });
                r.underline = Some(UnderlineStyle { color: Some(u_color), thickness: thick, wavy: false });
            }
            if hs.strike.unwrap_or(marks.strike) {
                r.strikethrough = Some(StrikethroughStyle { thickness: thick, color: Some(color) });
            }
            let clean = text.replace('\n', " ");
            r.len = clean.len();
            let s = shape(window, clean, code_size, &[r]);
            let p = crate::theme::palette();
            let pill = PillBox {
                pad_x,
                pad_y,
                bg: hs.bg.unwrap_or_else(|| p.ink.opacity(0.08)),
                border: p.ink.opacity(0.12),
                code: true,
                inset: true,
            };
            let (w, a, d) = (s.width + pad_x * 2.0, s.ascent + pad_y, s.descent + pad_y);
            (Draw::Text(s), w, a, d, y_off, Some(pill))
        }
        Inline::Link { children, .. } => {
            let link_col = if is_broken {
                crate::theme::palette().broken_link_fg
            } else {
                style.link
            };
            let mut r = run(style, 0, style.font.clone(), link_col);
            if !is_broken {
                r.underline = Some(UnderlineStyle { color: Some(style.link), thickness: thick, wavy: false });
            }
            text_piece(window, plain(children).replace('\n', " "), r, style.size, px(0.0), None)
        }
        // A link target (`<a id=…></a>`): in Edit a small mark, so it is seen
        // before it is deleted (`rich.css` `.raw-inline[data-kind="anchor"]`:
        // 0.75 em, muted at 60 %, 1 px each side); in Read nothing, as the page.
        Inline::Raw { source } if is_anchor(source) && !read => {
            let clear = gpui::transparent_black();
            let pad = PillBox { pad_x: px(1.0), pad_y: px(0.0), bg: clear, border: clear, code: false, inset: true };
            let r = run(style, 0, style.font.clone(), style.muted.opacity(0.6));
            text_piece(window, "#".into(), r, style.size * 0.75, px(0.0), Some(pad))
        }
        Inline::Raw { source } if is_anchor(source) || source.eq_ignore_ascii_case("</a>") => (Draw::Break, px(0.0), px(0.0), px(0.0), px(0.0), None),
        Inline::Raw { source } if read && inline_atom(source) != InlineAtom::Source => match inline_atom(source) {
            InlineAtom::Autolink { text, dest } => {
                let mut r = run(style, 0, style.font.clone(), if dest.is_some() { style.link } else { style.color });
                if dest.is_some() {
                    r.underline = Some(UnderlineStyle { color: Some(style.link), thickness: thick, wavy: false });
                }
                text_piece(window, text, r, style.size, px(0.0), None)
            }
            _ => (Draw::Break, px(0.0), px(0.0), px(0.0), px(0.0), None),
        },
        Inline::Raw { source } => {
            if let Some((num, links)) = note {
                let sub_size = style.size * 0.75;
                let y_off = -style.size * 0.35;
                let (shown, font) = if links {
                    (format!("[{num}]"), style.font.clone())
                } else if let Some(label) = marklore_core::footnotes::parse_footnote_ref(source) {
                    (format!("^{label}"), style.mono.clone())
                } else {
                    (format!("^{num}"), style.mono.clone())
                };
                return text_piece(window, shown, run(style, 0, font, style.link), sub_size, y_off, None);
            }
            if marklore_core::footnotes::is_any_footnote_ref(source) {
                return text_piece(window, source.clone(), run(style, 0, style.font.clone(), style.color), style.size, px(0.0), None);
            }
            text_piece(window, source.replace('\n', " "), run(style, 0, style.mono.clone(), style.muted), style.size, px(0.0), None)
        }
        Inline::HardBreak => (Draw::Break, px(0.0), px(0.0), px(0.0), px(0.0), None),
        Inline::Text { .. } | Inline::SoftBreak | Inline::Html { .. } => {
            (Draw::Break, px(0.0), px(0.0), px(0.0), px(0.0), None)
        }
    }
}

/// Trailing ASCII spaces hanging past a wrap boundary, kept at the end of the
/// wrapped line instead of starting the continuation line with a leading space.
/// Adapted from `gpui-kit` (`crates/base/src/text/inline_flow.rs::hanging_len`,
/// Apache-2.0).
fn hanging_space_len(rest: &str) -> usize {
    rest.len() - rest.trim_start_matches(' ').len()
}

fn line_breaks(text: &str) -> Vec<usize> {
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

fn runs_byte_ordered_with_glyphs(runs: &[gpui::ShapedRun], line_len: usize, text_len: usize, cuts: &[usize]) -> bool {
    if line_len != text_len || cuts.is_empty() {
        return false;
    }
    let mut prev_idx = 0usize;
    let mut cut_ix = 0usize;
    for run in runs {
        for g in &run.glyphs {
            if g.index < prev_idx {
                return false;
            }
            prev_idx = g.index;
            while cut_ix < cuts.len() && cuts[cut_ix] < g.index {
                return false;
            }
            if cut_ix < cuts.len() && cuts[cut_ix] == g.index {
                cut_ix += 1;
            }
        }
    }
    cut_ix == cuts.len()
}

fn shaped_is_byte_ordered_with_glyphs(shaped: &ShapedLine, cuts: &[usize]) -> bool {
    runs_byte_ordered_with_glyphs(&shaped.runs, shaped.len(), shaped.text.len(), cuts)
}

fn split_pieces_by_ranges(pieces: Vec<Piece>, ranges: &[Range<usize>]) -> Vec<Option<VecDeque<Piece>>> {
    if ranges.is_empty() {
        return Vec::new();
    }
    if ranges.len() == 1 {
        return vec![Some(VecDeque::from(pieces))];
    }
    let mut out: Vec<Option<VecDeque<Piece>>> = (0..ranges.len()).map(|_| Some(VecDeque::new())).collect();
    let mut line_ix = 0usize;
    for piece in pieces {
        while line_ix < ranges.len() && ranges[line_ix].end <= piece.range.start {
            line_ix += 1;
        }
        if line_ix >= ranges.len() {
            break;
        }
        let mut end_ix = line_ix;
        while end_ix + 1 < ranges.len() && ranges[end_ix + 1].start < piece.range.end {
            end_ix += 1;
        }
        if line_ix == end_ix {
            if let Some(q) = out[line_ix].as_mut() {
                q.push_back(piece);
            }
            continue;
        }
        let can_slice = if piece.pill.is_some() {
            false
        } else if let Draw::Text(ref shaped) = piece.draw {
            let mut rel_cuts = Vec::with_capacity(end_ix - line_ix);
            let mut valid = true;
            for r in &ranges[line_ix..end_ix] {
                if r.end <= piece.range.start || r.end >= piece.range.end {
                    valid = false;
                    break;
                }
                let rel = r.end - piece.range.start;
                if !shaped.text.is_char_boundary(rel) {
                    valid = false;
                    break;
                }
                rel_cuts.push(rel);
            }
            valid && shaped_is_byte_ordered_with_glyphs(shaped, &rel_cuts)
        } else {
            false
        };
        if !can_slice {
            for slot in &mut out[line_ix..=end_ix] {
                *slot = None;
            }
            line_ix = end_ix;
            continue;
        }
        let y_offset = piece.y_offset;
        let p_start = piece.range.start;
        let p_end = piece.range.end;
        let Draw::Text(shaped) = piece.draw else {
            continue;
        };
        let mut cursor = shaped.cursor();
        for (idx, r) in ranges.iter().enumerate().take(end_ix + 1).skip(line_ix) {
            let seg_start = p_start.max(r.start);
            let seg_end = p_end.min(r.end);
            let sub_line = cursor.take_until(seg_end - p_start);
            if let Some(q) = out[idx].as_mut() {
                q.push_back(Piece {
                    range: seg_start..seg_end,
                    x: px(0.0),
                    width: sub_line.width(),
                    ascent: sub_line.ascent,
                    descent: sub_line.descent,
                    y_offset,
                    pill: None,
                    is_atom: false,
                    draw: Draw::Text(sub_line),
                });
            }
        }
        line_ix = end_ix;
    }
    out
}

fn probe_line_metrics(style: &TextStyle, window: &mut Window) -> (Pixels, Pixels) {
    type ProbeKey = (Font, u32, Option<((u16, u16), (u16, u16), (u16, u16))>);
    thread_local! {
        static PROBE_CACHE: RefCell<HashMap<ProbeKey, (Pixels, Pixels)>> = RefCell::new(HashMap::new());
    }
    let sw = crate::settings::with_current(|s| s.serif_weights_active())
        .map(|w| ((w.body.weight, w.body.cjk), (w.strong.weight, w.strong.cjk), (w.heading.weight, w.heading.cjk)));
    let key: ProbeKey = (style.font.clone(), f32::from(style.size).to_bits(), sw);
    if let Some(hit) = PROBE_CACHE.with(|c| c.borrow().get(&key).copied()) {
        return hit;
    }
    let probe = shape(window, "国g".into(), style.size, &[run(style, "国g".len(), style.font.clone(), style.color)]); // i18n-ignore: font metrics probe
    let ext = (probe.ascent, probe.descent);
    PROBE_CACHE.with(|c| {
        let mut m = c.borrow_mut();
        if m.len() >= 64 {
            m.clear();
        }
        m.insert(key, ext);
    });
    ext
}

/// Map shaped advances back to source bytes. Multiple glyphs in a cluster
/// share an index, and RTL runs can list indices in visual order.
fn add_shaped_advances(piece: &Piece, start: usize, advances: &mut [Pixels]) {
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

fn wrap_shaped(text: &str, advances: &[Pixels], wrap_width: Pixels) -> Vec<Range<usize>> {
    thread_local! {
        static GRAPHEME_SEGMENTER: icu_segmenter::GraphemeClusterSegmenterBorrowed<'static> =
            icu_segmenter::GraphemeClusterSegmenter::new();
    }
    let breaks = line_breaks(text);
    let graphemes: Vec<_> = GRAPHEME_SEGMENTER.with(|seg| seg.segment_str(text).collect());
    let mut out = Vec::new();
    let mut first = 0;
    while first + 1 < graphemes.len() {
        let start = graphemes[first];
        let mut opportunity = None;
        let mut next_break = breaks.partition_point(|&at| at <= start);
        let mut width = px(0.0);
        let mut seen_text = false;
        let mut end = text.len();
        for g in graphemes[first..].windows(2) {
            let (at, to) = (g[0], g[1]);
            while breaks.get(next_break).is_some_and(|&b| b <= at) {
                if breaks[next_break] == at && seen_text {
                    opportunity = Some((at, width));
                }
                next_break += 1;
            }
            seen_text |= text.as_bytes()[at] != b' ';
            width += advances[at..to].iter().copied().sum::<Pixels>();
            if width > wrap_width && at > start {
                end = opportunity
                    .filter(|&(_, before)| width - before <= wrap_width)
                    .map_or(at, |(b, _)| b);
                let hanging_end = end + hanging_space_len(&text[end..]);
                end = graphemes[graphemes.partition_point(|&b| b <= hanging_end) - 1];
                break;
            }
        }
        out.push(start..end);
        first += graphemes[first..].partition_point(|&at| at < end);
    }
    out
}

/// Lays out `flat` at `width`. `marked` is the IME composition, underlined.
pub fn layout(
    flat: &Flat,
    style: &TextStyle,
    width: Pixels,
    formulas: &Formulas,
    marked: Option<Range<usize>>,
    img_ctx: Option<(&crate::images::ImageContext, &App)>,
    code_highlights: Option<&[CodeSpan]>,
    window: &mut Window,
) -> BlockLayout {
    layout_with_broken(flat, style, width, formulas, marked, img_ctx, code_highlights, None, window)
}

#[allow(clippy::too_many_arguments)]
pub fn layout_with_broken(
    flat: &Flat,
    style: &TextStyle,
    width: Pixels,
    formulas: &Formulas,
    marked: Option<Range<usize>>,
    img_ctx: Option<(&crate::images::ImageContext, &App)>,
    code_highlights: Option<&[CodeSpan]>,
    broken_links: Option<&HashSet<String>>,
    window: &mut Window,
) -> BlockLayout {
    layout_full(flat, style, width, true, true, formulas, marked, img_ctx, code_highlights, broken_links, &ShownNotes::default(), window)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_with_footnotes(
    flat: &Flat,
    style: &TextStyle,
    width: Pixels,
    formulas: &Formulas,
    footnotes: Option<(&marklore_core::footnotes::FootnoteIndex, bool)>,
    window: &mut Window,
) -> BlockLayout {
    layout_with_notes(flat, style, width, formulas, &ShownNotes::of(flat, footnotes, None, &[]), window)
}

pub(crate) fn layout_with_notes(
    flat: &Flat,
    style: &TextStyle,
    width: Pixels,
    formulas: &Formulas,
    notes: &ShownNotes,
    window: &mut Window,
) -> BlockLayout {
    layout_full(flat, style, width, true, true, formulas, None, None, None, None, notes, window)
}

/// Measure unwrapped text and image boxes capped to the available room.
pub(crate) fn layout_unwrapped_with_footnotes(
    flat: &Flat,
    style: &TextStyle,
    image_room: Pixels,
    formulas: &Formulas,
    img_ctx: Option<(&crate::images::ImageContext, &App)>,
    footnotes: Option<(&marklore_core::footnotes::FootnoteIndex, bool)>,
    window: &mut Window,
) -> BlockLayout {
    layout_full(
        flat,
        style,
        image_room,
        false,
        true,
        formulas,
        None,
        img_ctx,
        None,
        None,
        &ShownNotes::of(flat, footnotes, None, &[]),
        window,
    )
}

/// The width of a block that does not wrap (`no_wrap`, code without line wrapping).
pub(crate) const UNWRAPPED_W: Pixels = Pixels::MAX;

/// Lays out a read-only block (`preview_render.rs`, image-holding inline text in
/// `rawdraw.rs`, a diff's bands) with optional images, code highlighting, footnotes
/// (looked up at `path`, with the occurrence offsets, and whether they read as
/// links), and the alignment of the text and of its lines of images (`effective_image_align`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_read_only_at(
    flat: &Flat,
    path: Option<&TextPath>,
    style: &TextStyle,
    width: Pixels,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    code_highlights: Option<&Rc<Vec<CodeSpan>>>,
    footnotes: Option<(&marklore_core::footnotes::FootnoteIndex, bool)>,
    fn_occ_offsets: &[(String, usize)],
    align: TextAlign,
    image_align: Option<marklore_core::images::ImageAlign>,
    window: &mut Window,
    cx: &App,
) -> Rc<BlockLayout> {
    cached_layout(
        flat, path, style, width, true, formulas, None, images, code_highlights,
        BrokenMarks::default(), footnotes, fn_occ_offsets, align, image_align, window, cx,
    )
}

/// The part of the sorted `offsets` inside `r`.
fn offsets_in(offsets: &[usize], r: Range<usize>) -> &[usize] {
    &offsets[offsets.partition_point(|&at| at < r.start)..offsets.partition_point(|&at| at < r.end)]
}

#[allow(clippy::too_many_arguments)]
fn layout_full(
    flat: &Flat,
    style: &TextStyle,
    width: Pixels,
    wrap: bool,
    read: bool,
    formulas: &Formulas,
    marked: Option<Range<usize>>,
    img_ctx: Option<(&crate::images::ImageContext, &App)>,
    code_highlights: Option<&[CodeSpan]>,
    broken_links: Option<&HashSet<String>>,
    notes: &ShownNotes,
    window: &mut Window,
) -> BlockLayout {
    let t_lay = crate::trace::begin();
    let is_code = code_highlights.is_some();
    // A soft line break shows as a space, as Electron draws it (same byte
    // length, so offsets hold); only a hard break starts a new line.
    // Code blocks keep raw `\n` as hard line breaks.
    let shown_owned;
    let text = if is_code {
        flat.text.as_str()
    } else {
        shown_owned = flat.text.replace('\n', " ");
        shown_owned.as_str()
    };
    let dark = crate::theme::current().is_dark();
    // Objects, by byte offset (`Flat` knows which U+FFFC are objects).
    let object_at: Vec<usize> = flat.objects().map(|(at, _)| at).collect();
    let mut objects = flat.objects().peekable();
    let mut atoms: HashMap<usize, (Draw, Pixels, Pixels, Pixels, Pixels, Option<PillBox>)> = HashMap::new();
    let mut breaks: Vec<usize> = Vec::new(); // byte offsets of '\n' and hard breaks
    let mut img_specs: Vec<(usize, marklore_core::images::ImageSpec)> = Vec::new();
    let mut footnote_offsets: HashSet<usize> = HashSet::new();
    let mut extra_links: Vec<(Range<usize>, LinkMeta)> = Vec::new();
    let mut only_images_and_ws = true;
    for (i, c) in text.char_indices() {
        if let Some((_, a)) = objects.next_if(|&(at, _)| at == i) {
            let note = notes.number_at(i);
            if matches!(a, Inline::HardBreak) {
                breaks.push(i);
            } else if let Inline::Raw { source } = a {
                if let Some(spec) = marklore_core::images::parse_inline_image(source) {
                    img_specs.push((i, spec));
                    continue;
                }
                // Read shows inline HTML as the sanitized page does (`rawview::inline_atom`).
                match read.then(|| inline_atom(source)) {
                    Some(InlineAtom::Break) => breaks.push(i),
                    Some(InlineAtom::Autolink { dest: Some(dest), .. }) => {
                        extra_links.push((i..i + ATOM.len_utf8(), LinkMeta { dest, title: String::new(), ref_label: None }));
                    }
                    _ => {}
                }
                if let Some(num) = note {
                    footnote_offsets.insert(i);
                    if notes.links {
                        extra_links.push((
                            i..i + ATOM.len_utf8(),
                            LinkMeta {
                                dest: format!("#fn{num}"),
                                title: String::new(),
                                ref_label: None,
                            },
                        ));
                    }
                }
                only_images_and_ws = false;
            } else {
                only_images_and_ws = false;
            }
            let link_meta = flat.link_at_byte(i);
            let is_broken = link_meta.is_some_and(|lm| broken_links.is_some_and(|set| set.contains(&lm.dest)));
            atoms.insert(
                i,
                atom_draw(
                    a,
                    read,
                    link_meta.is_some(),
                    is_broken,
                    flat.html_marks_at_byte(i),
                    note.map(|num| (num, notes.links)),
                    style,
                    formulas,
                    dark,
                    window,
                ),
            );
        } else {
            if c == '\n' {
                breaks.push(i);
            }
            if c != ' ' && c != '\n' {
                only_images_and_ws = false;
            }
        }
    }

    let is_row = only_images_and_ws
        && img_specs.len() > 1
        && img_specs.iter().all(|(_, s)| s.width.is_some());
    if is_row {
        if let Some((ctx, cx)) = img_ctx {
            let specs = img_specs.iter().map(|(_, s)| s.clone()).collect();
            let (slots, total_h) = crate::images::layout_image_row(specs, width, Some((ctx, cx)), style, window);
            let mut lines: Vec<Line> = Vec::new();
            let mut byte_pos = 0usize;
            let mut iter = slots.into_iter().enumerate().peekable();
            while let Some((first_idx, first_slot)) = iter.next() {
                let r_ix = first_slot.row_ix;
                let row_y = first_slot.y;
                let row_h = first_slot.row_height;
                let mut row_slots = vec![(first_idx, first_slot)];
                while iter.peek().is_some_and(|(_, s)| s.row_ix == r_ix) {
                    row_slots.push(iter.next().unwrap());
                }
                let is_last_row = iter.peek().is_none();
                let last_idx = row_slots.last().unwrap().0;
                let row_end_byte = if is_last_row {
                    text.len()
                } else {
                    img_specs[last_idx].0 + ATOM.len_utf8()
                };
                let mut pieces = Vec::new();
                for (idx, slot) in row_slots {
                    let atom_at = img_specs[idx].0;
                    if byte_pos < atom_at {
                        pieces.push(Piece::empty_break(byte_pos..atom_at, slot.x));
                    }
                    let w = slot.img.box_w;
                    let h = slot.img.total_h();
                    pieces.push(Piece {
                        range: atom_at..atom_at + ATOM.len_utf8(),
                        x: slot.x,
                        width: w,
                        ascent: h,
                        descent: px(0.0),
                        y_offset: px(0.0),
                        pill: None,
                        is_atom: true,
                        draw: Draw::Image(slot.img),
                    });
                    byte_pos = atom_at + ATOM.len_utf8();
                }
                if byte_pos < row_end_byte {
                    let end_x = pieces.last().map(|p| p.x + p.width).unwrap_or(px(0.0));
                    pieces.push(Piece::empty_break(byte_pos..row_end_byte, end_x));
                    byte_pos = row_end_byte;
                }
                lines.push(Line {
                    range: pieces.first().map(|p| p.range.start).unwrap_or(row_end_byte)..row_end_byte,
                    pieces,
                    highlights: Vec::new(),
                    top: row_y,
                    baseline: row_y + row_h,
                    bottom: row_y + row_h,
                    x0: px(0.0),
                });
            }
            let out = BlockLayout {
                lines,
                width,
                height: total_h,
                line_height_px: style.size * style.line_height,
                body_px: f32::from(style.size),
                em: style.size * crate::formula::math_scale(false),
                color: style.color,
                cjk: style.cjk.clone(),
                links: flat.link_ranges(),
                broken_ranges: Vec::new(),
                footnote_offsets: std::collections::HashSet::new(),
                flat: Flat::default(),
            };
            crate::trace::end(t_lay, "text_layout", "");
            return out;
        }
    }

    let mut image_atoms: HashMap<usize, crate::images::InlineImageLayout> = HashMap::new();
    for (img_at, spec) in img_specs {
        let mut im = crate::images::build_inline_image(&spec, img_ctx, width, style, window);
        if only_images_and_ws {
            let wrap_w = crate::images::caption::lone_caption_wrap_width(f32::from(im.box_w), f32::from(width));
            im.attach_caption(spec.title.as_deref(), wrap_w, TextAlign::Center, style, window);
        }
        image_atoms.insert(img_at, im);
    }

    // Base metrics of the body font.
    let (base_a, base_d) = probe_line_metrics(style, window);
    // CSS half-leading: negative when the line height is below the font's
    // own height (headings at 1.3).
    let half = ((style.size * style.line_height) - (base_a + base_d)) / 2.0;

    let shape_pieces = |pieces: &mut Vec<Piece>, x: &mut Pixels, from: usize, to: usize, window: &mut Window| {
        if from >= to {
            return;
        }
        if let Some(spans) = code_highlights {
            let mut runs: Vec<TextRun> = Vec::new();
            let mut cuts: Vec<usize> = vec![from, to];
            let first_ix = spans.partition_point(|sp| sp.range.end <= from);
            for sp in &spans[first_ix..] {
                if sp.range.start >= to {
                    break;
                }
                if sp.range.start > from {
                    cuts.push(sp.range.start);
                }
                if sp.range.end < to {
                    cuts.push(sp.range.end);
                }
            }
            if let Some(m) = &marked {
                for c in [m.start, m.end] {
                    if c > from && c < to {
                        cuts.push(c);
                    }
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            let mut sp_ix = first_ix;
            for w in cuts.windows(2) {
                let (a, b) = (w[0], w[1]);
                while sp_ix < spans.len() && spans[sp_ix].range.end <= a {
                    sp_ix += 1;
                }
                let active = spans.get(sp_ix).filter(|sp| sp.range.start <= a && b <= sp.range.end);
                let mut font = style.font.clone();
                let mut color = style.color;
                if let Some(sp) = active {
                    color = gpui::rgb(sp.color).into();
                    if sp.bold {
                        font.weight = FontWeight::BOLD;
                    }
                    if sp.italic {
                        font.style = FontStyle::Italic;
                    }
                }
                let mut r = run(style, b - a, font, color);
                if marked.as_ref().is_some_and(|mk| a >= mk.start && b <= mk.end) {
                    r.underline = Some(UnderlineStyle {
                        color: Some(style.color),
                        thickness: stroke_thickness(style),
                        wavy: false,
                    });
                }
                runs.push(r);
            }
            let s = shape(window, text[from..to].to_string(), style.size, &runs);
            let w = s.width;
            pieces.push(Piece {
                range: from..to,
                x: *x,
                width: w,
                ascent: s.ascent,
                descent: s.descent,
                y_offset: px(0.0),
                pill: None,
                is_atom: false,
                draw: Draw::Text(s),
            });
            *x += w;
        } else {
            let mut pos = 0;
            let mut cuts: Vec<usize> = vec![from, to];
            for &(len, _) in &flat.marks {
                pos += len;
                if pos > from && pos < to {
                    cuts.push(pos);
                }
            }
            let mut lpos = 0;
            for (len, _) in &flat.links {
                lpos += *len;
                if lpos > from && lpos < to {
                    cuts.push(lpos);
                }
            }
            let mut hpos = 0;
            for (len, _) in &flat.html_marks {
                hpos += *len;
                if hpos > from && hpos < to {
                    cuts.push(hpos);
                }
            }
            if let Some(m) = &marked {
                for c in [m.start, m.end] {
                    if c > from && c < to {
                        cuts.push(c);
                    }
                }
            }
            cuts.sort();
            cuts.dedup();
            let thick = stroke_thickness(style);
            let mut cur_key: Option<(f32, f32, bool, bool, Option<Hsla>)> = None;
            let mut cur_start = from;
            let mut cur_end = from;
            let mut cur_runs: Vec<TextRun> = Vec::new();
            let emit_group = |pieces: &mut Vec<Piece>,
                              x: &mut Pixels,
                              g_start: usize,
                              g_end: usize,
                              g_key: (f32, f32, bool, bool, Option<Hsla>),
                              g_runs: Vec<TextRun>,
                              window: &mut Window| {
                if g_start >= g_end || g_runs.is_empty() {
                    return;
                }
                let (scale, y_off_em, kbd, code, bg) = g_key;
                let (size, pad_x, pad_y) = if code {
                    inline_code_metrics_scaled(style, scale)
                } else {
                    (style.size * scale, px(0.0), px(0.0))
                };
                let s = shape(window, text[g_start..g_end].to_string(), size, &g_runs);
                let w = s.width + pad_x * 2.0;
                let pill = if code {
                    let p = crate::theme::palette();
                    Some(PillBox { pad_x, pad_y, bg: bg.unwrap_or_else(|| p.ink.opacity(0.08)), border: p.ink.opacity(0.12), code, inset: true })
                } else { kbd.then(|| {
                    let (kbd_bg, kbd_border) = crate::htmlstyle::kbd_colors(dark);
                    PillBox { pad_x: px(2.0), pad_y: px(0.0), bg: kbd_bg, border: kbd_border, code, inset: false }
                }) };
                pieces.push(Piece {
                    range: g_start..g_end,
                    x: *x,
                    width: w,
                    ascent: s.ascent + pad_y,
                    descent: s.descent + pad_y,
                    y_offset: style.size * y_off_em,
                    pill,
                    is_atom: false,
                    draw: Draw::Text(s),
                });
                *x += w;
            };
            for w in cuts.windows(2) {
                let (a, b) = (w[0], w[1]);
                let m = flat.marks_at(a + text[a..].chars().next().map(char::len_utf8).unwrap_or(0));
                let link_meta = (!m.src).then(|| flat.link_at_byte(a)).flatten();
                let in_link = link_meta.is_some();
                let is_broken = link_meta.is_some_and(|lm| broken_links.is_some_and(|set| set.contains(&lm.dest)));
                let html = flat.html_marks_at_byte(a);
                let hs = if m.src {
                    crate::htmlstyle::ResolvedHtmlStyle::default()
                } else {
                    crate::htmlstyle::resolve_html_marks(html, style, dark)
                };
                let eff_marks = Marks {
                    strong: hs.bold.unwrap_or(m.strong),
                    em: hs.italic.unwrap_or(m.em),
                    strike: hs.strike.unwrap_or(m.strike),
                    ..m
                };
                let mut font = if hs.mono || m.code {
                    let mut mf = style.mono.clone();
                    if eff_marks.strong {
                        mf.weight = FontWeight::BOLD;
                    }
                    if eff_marks.em {
                        mf.style = FontStyle::Italic;
                    }
                    mf
                } else {
                    font_for(style, eff_marks)
                };
                let link_col = if is_broken {
                    crate::theme::palette().broken_link_fg
                } else {
                    style.link
                };
                let base_color = hs.color.unwrap_or(if in_link { link_col } else { style.color });
                let mut r = run(style, b - a, font.clone(), base_color);
                r.background_color = if m.code || (!hs.kbd && highlights::mark(html).is_some()) { None } else { hs.bg };
                if (in_link && !is_broken) || hs.underline == Some(true) {
                    let u_color = hs.color.unwrap_or(if in_link { link_col } else { base_color });
                    r.underline = Some(UnderlineStyle {
                        color: Some(u_color),
                        thickness: thick,
                        wavy: false,
                    });
                }
                if m.src {
                    // A formula's source, open for editing (Electron's `.math-src`).
                    font = style.mono.clone();
                    r.font = font;
                    r.color = style.caret;
                    r.background_color = Some(Hsla { a: 0.08, ..style.caret });
                }
                if eff_marks.strike && !m.src {
                    r.strikethrough = Some(StrikethroughStyle { thickness: thick, color: Some(base_color) });
                }
                if marked.as_ref().is_some_and(|mk| a >= mk.start && b <= mk.end) {
                    r.underline = Some(UnderlineStyle { color: Some(style.color), thickness: thick, wavy: false });
                }
                let key = (hs.size_scale, hs.y_offset_em, hs.kbd, m.code, hs.bg.filter(|_| m.code));
                if cur_key.is_some_and(|k| k != key) {
                    emit_group(pieces, x, cur_start, cur_end, cur_key.unwrap(), std::mem::take(&mut cur_runs), window);
                    cur_start = a;
                }
                if cur_key.is_none() {
                    cur_start = a;
                }
                cur_key = Some(key);
                cur_end = b;
                cur_runs.push(r);
            }
            if let Some(key) = cur_key {
                emit_group(pieces, x, cur_start, cur_end, key, cur_runs, window);
            }
        }
    };

    // Hard segments, then wrapped lines (block images occupy their own centered lines).
    let mut segments: Vec<Range<usize>> = Vec::new();
    let mut s = 0;
    for &b in &breaks {
        segments.push(s..b);
        s = b + text[b..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    segments.push(s..text.len());

    enum LineItem {
        Text(Range<usize>, Option<VecDeque<Piece>>),
        Image(usize),
    }

    let mut line_items: Vec<LineItem> = Vec::new();
    let has_images = !image_atoms.is_empty();
    {
        let wrap_w = width.max(px(24.0));
        let mut wrap_range = |line_items: &mut Vec<LineItem>, sub: Range<usize>| {
            if sub.is_empty() || !wrap || wrap_w == Pixels::MAX {
                line_items.push(LineItem::Text(sub, None));
                return;
            }
            let segment = &text[sub.clone()];
            let mut pieces = Vec::new();
            let mut x = px(0.0);
            let mut start = sub.start;
            let mut boxes = Vec::new();
            if !atoms.is_empty() {
                for &at in offsets_in(&object_at, sub.clone()) {
                    let Some(atom_width) = atoms.get(&at).map(|a| a.1) else {
                        continue;
                    };
                    shape_pieces(&mut pieces, &mut x, start, at, window);
                    boxes.push((at, atom_width));
                    x += atom_width;
                    start = at + ATOM.len_utf8();
                }
            }
            shape_pieces(&mut pieces, &mut x, start, sub.end, window);
            if x <= wrap_w {
                line_items.push(LineItem::Text(sub, Some(VecDeque::from(pieces))));
                return;
            }
            let mut advances = vec![px(0.0); segment.len()];
            for (at, width) in boxes {
                advances[at - sub.start] = width;
            }
            for piece in &pieces {
                add_shaped_advances(piece, sub.start, &mut advances);
            }
            let wrapped: Vec<Range<usize>> = wrap_shaped(segment, &advances, wrap_w)
                .into_iter()
                .map(|r| sub.start + r.start..sub.start + r.end)
                .collect();
            let pre_lines = split_pieces_by_ranges(pieces, &wrapped);
            for (abs_r, pre) in wrapped.into_iter().zip(pre_lines) {
                line_items.push(LineItem::Text(abs_r, pre));
            }
        };

        for seg in &segments {
            if !has_images {
                wrap_range(&mut line_items, seg.clone());
                continue;
            }
            let mut cur = seg.start;
            let mut seg_imgs: Vec<usize> = image_atoms
                .keys()
                .copied()
                .filter(|&p| p >= seg.start && p < seg.end)
                .collect();
            seg_imgs.sort_unstable();
            if seg_imgs.is_empty() {
                wrap_range(&mut line_items, seg.clone());
                continue;
            }
            for img_at in seg_imgs {
                if cur < img_at && !text[cur..img_at].trim().is_empty() {
                    wrap_range(&mut line_items, cur..img_at);
                }
                line_items.push(LineItem::Image(img_at));
                cur = img_at + ATOM.len_utf8();
            }
            if cur < seg.end && !text[cur..seg.end].trim().is_empty() {
                wrap_range(&mut line_items, cur..seg.end);
            }
        }
    }

    let mut lines = Vec::new();
    let mut y = px(0.0);
    let mut byte_cursor = 0usize;
    let mut prev_was_block_img = false;

    for (item_ix, item) in line_items.into_iter().enumerate() {
        match item {
            LineItem::Image(img_at) => {
                let mut im = image_atoms.remove(&img_at).expect("image present");
                let lead_start = byte_cursor;
                let margin_top = if item_ix == 0 {
                    px(0.0)
                } else {
                    px(crate::images::IMG_GAP_Y)
                };
                im.margin_top = margin_top;
                im.margin_bottom = px(0.0);
                let x = ((width - im.box_w) / 2.0).max(px(0.0));
                let box_w = im.box_w;
                let total_h = im.total_h();
                let mut pieces = Vec::new();
                if lead_start < img_at {
                    pieces.push(Piece::empty_break(lead_start..img_at, x));
                }
                pieces.push(Piece {
                    range: img_at..img_at + ATOM.len_utf8(),
                    x,
                    width: box_w,
                    ascent: total_h,
                    descent: px(0.0),
                    y_offset: px(0.0),
                    pill: None,
                    is_atom: true,
                    draw: Draw::Image(im),
                });
                let end_byte = img_at + ATOM.len_utf8();
                byte_cursor = end_byte;
                let top = y;
                let baseline = top + margin_top + total_h;
                let bottom = baseline;
                y = bottom;
                lines.push(Line {
                    range: lead_start..end_byte,
                    pieces,
                    top,
                    baseline,
                    bottom,
                    x0: px(0.0), highlights: Vec::new(),
                });
                prev_was_block_img = true;
            }
            LineItem::Text(mut lr, mut pre_shaped) => {
                if prev_was_block_img {
                    if let Some(last) = lines.last_mut() {
                        if let Some(Piece { draw: Draw::Image(im), .. }) = last.pieces.last_mut() {
                            im.margin_bottom = px(crate::images::IMG_GAP_Y);
                        }
                        last.bottom += px(crate::images::IMG_GAP_Y);
                        y += px(crate::images::IMG_GAP_Y);
                    }
                    prev_was_block_img = false;
                }
                let mut pieces = Vec::new();
                let mut x = px(0.0);
                if !is_code && byte_cursor < lr.start {
                    pieces.push(Piece::empty_break(byte_cursor..lr.start, px(0.0)));
                    lr.start = byte_cursor;
                }
                let mut t0 = lr.start;
                for p in &pieces {
                    t0 = t0.max(p.range.end);
                }
                let mut emit_text = |pieces: &mut Vec<Piece>, x: &mut Pixels, from: usize, to: usize, window: &mut Window| {
                    if from >= to {
                        return;
                    }
                    let mut cur = from;
                    if let Some(q) = pre_shaped.as_mut() {
                        while let Some(front) = q.front() {
                            if front.range.end <= cur {
                                q.pop_front();
                            } else {
                                break;
                            }
                        }
                        while let Some(front) = q.front() {
                            if front.range.start != cur || front.range.end > to {
                                break;
                            }
                            if let Some(mut p) = q.pop_front() {
                                cur = p.range.end;
                                p.x = *x;
                                *x += p.width;
                                pieces.push(p);
                                if cur == to {
                                    return;
                                }
                            }
                        }
                    }
                    shape_pieces(pieces, x, cur, to, window);
                };
                if !atoms.is_empty() {
                    for &i in offsets_in(&object_at, t0..lr.end) {
                        let Some((draw, w, a, d, y_offset, pill)) = atoms.remove(&i) else {
                            continue;
                        };
                        emit_text(&mut pieces, &mut x, t0, i, window);
                        pieces.push(Piece {
                            range: i..i + ATOM.len_utf8(),
                            x,
                            width: w,
                            ascent: a,
                            descent: d,
                            y_offset,
                            pill,
                            is_atom: true,
                            draw,
                        });
                        x += w;
                        t0 = i + ATOM.len_utf8();
                    }
                }
                emit_text(&mut pieces, &mut x, t0, lr.end, window);
                byte_cursor = lr.end;
                let (asc, desc) = line_vertical_extents(
                    base_a,
                    base_d,
                    half,
                    pieces
                        .iter()
                        .map(|p| (p.ascent, p.descent, p.y_offset, matches!(p.draw, Draw::Formula { .. }) || p.pill.is_some())),
                );
                let top = y;
                let baseline = top + asc;
                let bottom = baseline + desc;
                y = bottom;
                lines.push(Line { range: lr, pieces, highlights: Vec::new(), top, baseline, bottom, x0: px(0.0) });
            }
        }
    }
    if byte_cursor < text.len() {
        if let Some(last) = lines.last_mut() {
            let end_x = last.pieces.last().map(|p| p.x + p.width).unwrap_or(px(0.0));
            last.pieces.push(Piece::empty_break(byte_cursor..text.len(), end_x));
            last.range.end = text.len();
        }
    }
    let mut links = flat.link_ranges();
    links.extend(extra_links);
    let broken_ranges = match broken_links {
        Some(set) if !set.is_empty() => links
            .iter()
            .filter(|(_, lm)| set.contains(&lm.dest))
            .map(|(r, _)| r.clone())
            .collect(),
        _ => Vec::new(),
    };
    let mut out = BlockLayout {
        lines,
        width,
        height: y,
        line_height_px: style.size * style.line_height,
        body_px: f32::from(style.size),
        em: style.size * crate::formula::math_scale(false),
        color: style.color,
        cjk: style.cjk.clone(),
        links,
        broken_ranges,
        footnote_offsets,
        flat: Flat::default(),
    };
    if !is_code {
        out.layout_highlights(flat, style, dark, base_a, base_d);
    }
    crate::trace::end(t_lay, "text_layout", "");
    out
}

impl BlockLayout {
    pub(crate) fn content_width(&self) -> Pixels {
        self.lines
            .iter()
            .flat_map(|l| l.pieces.iter())
            .map(|p| p.x + p.width)
            .fold(px(0.0), |a, b| a.max(b))
            .ceil()
    }

    /// Natural, unbreakable and atomic widths of an unwrapped table cell.
    pub(crate) fn intrinsic_widths(&self, flat: &Flat) -> (Pixels, Pixels, Pixels) {
        let text = flat.text.replace('\n', " ");
        let mut natural = px(0.0);
        let mut narrowest = px(0.0);
        let mut atomic = px(0.0);
        for (k, line) in self.lines.iter().enumerate() {
            // Images have their own lines. Their centered offset is empty
            // space, and only the span of the image boxes needs to fit.
            let mut images = line.pieces.iter().filter(|p| matches!(p.draw, Draw::Image(_)));
            if let Some(first) = images.next() {
                let width = images.next_back().map_or(first.width, |last| last.x - first.x + last.width);
                natural = natural.max(width);
                atomic = atomic.max(width);
                continue;
            }
            natural = natural.max(self.x_in_line(k, line.range.end));
            let s = &text[line.range.clone()];
            let mut from = 0;
            for to in line_breaks(s).into_iter().skip(1) {
                let end = from + s[from..to].trim_end_matches(' ').len();
                let x0 = self.x_in_line(k, line.range.start + from);
                let x1 = self.x_in_line(k, line.range.start + end);
                narrowest = narrowest.max((x1 - x0).abs());
                from = to;
            }
            for piece in &line.pieces {
                if piece.is_atom {
                    atomic = atomic.max(piece.width);
                }
            }
        }
        (natural, narrowest.max(atomic), atomic)
    }

    /// Where the images of the block are drawn, in order, from `origin`
    /// (a block of left-aligned text: `imgedit.rs`).
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn image_rects(&self, origin: Point<Pixels>) -> Vec<Bounds<Pixels>> {
        self.image_boxes(origin).into_iter().map(|(_, b)| b).collect()
    }

    pub(crate) fn image_figures(&self, origin: Point<Pixels>) -> Vec<(Bounds<Pixels>, Option<Bounds<Pixels>>)> {
        self.lines.iter().flat_map(|l| l.pieces.iter().filter_map(move |p| match &p.draw {
            Draw::Image(im) => Some((
                Bounds { origin: point(origin.x + p.x, origin.y + l.top + im.margin_top), size: size(im.box_w, im.box_h) },
                im.caption.as_ref().map(|c| crate::images::caption::caption_bounds_in_block(origin, p.x, im.box_w, l.top + im.margin_top, im.box_h, self.width, c)),
            )),
            _ => None,
        })).collect()
    }

    /// The images of the block with their text ranges, drawn from `origin`.
    pub(crate) fn image_boxes(&self, origin: Point<Pixels>) -> Vec<(Range<usize>, Bounds<Pixels>)> {
        let mut out = Vec::new();
        for l in &self.lines {
            for p in &l.pieces {
                if let Draw::Image(im) = &p.draw {
                    let b = Bounds { origin: point(origin.x + p.x, origin.y + l.top + im.margin_top), size: size(im.box_w, im.box_h) };
                    out.push((p.range.clone(), b));
                }
            }
        }
        out
    }

    /// The line holding `at`. At a wrap the offset ends one line and starts
    /// the next: `upstream` picks the first.
    fn line_of(&self, at: usize, upstream: bool) -> usize {
        if upstream {
            if let Some(k) = self.lines.iter().position(|l| l.range.end == at && l.range.start < at) {
                return k;
            }
        }
        for (k, l) in self.lines.iter().enumerate() {
            let next_starts_here = self.lines.get(k + 1).is_some_and(|n| n.range.start == at && l.range.end == at);
            if at >= l.range.start && at <= l.range.end && !next_starts_here {
                return k;
            }
        }
        self.lines.len().saturating_sub(1)
    }

    fn x_in_line(&self, k: usize, at: usize) -> Pixels {
        let l = &self.lines[k];
        for p in &l.pieces {
            if at >= p.range.start && at <= p.range.end {
                return match &p.draw {
                    Draw::Text(s) if !p.is_atom && (p.text_pad() == px(0.0) || (at > p.range.start && at < p.range.end)) => {
                        p.x + p.text_pad() + s.x_for_index(at - p.range.start)
                    }
                    _ if at == p.range.start => p.x,
                    _ => p.x + p.width,
                };
            }
        }
        l.pieces.last().map(|p| p.x + p.width).unwrap_or(l.x0)
    }

    /// Moves each line right as `align` puts it in `width` (a table cell's
    /// alignment), so the caret, selections and hits go with the text.
    pub fn align_lines(&mut self, width: Pixels, align: TextAlign) {
        if align == TextAlign::Left {
            return;
        }
        for k in 0..self.lines.len() {
            if !self.lines[k].pieces.is_empty()
                && self.lines[k].pieces.iter().all(|p| matches!(p.draw, Draw::Image(_) | Draw::Break))
            {
                continue;
            }
            let dx = if self.lines[k].pieces.is_empty() {
                // An empty line: the caret where its text would start.
                if align == TextAlign::Center { width * 0.5 } else { (width - px(2.0)).max(px(0.0)) }
            } else {
                self.line_align_dx(k, width, align)
            };
            let l = &mut self.lines[k];
            for p in &mut l.pieces {
                p.x += dx;
                if let Draw::Image(im) = &mut p.draw
                    && let Some(cap) = &mut im.caption
                {
                    cap.align = align;
                }
            }
            l.x0 = dx;
        }
    }

    /// The caret at byte `at`, relative to the block's origin.
    /// Length of the flat text laid out.
    pub fn len(&self) -> usize {
        self.lines.last().map(|l| l.range.end).unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test(len: usize) -> Self {
        Self {
            lines: vec![Line {
                range: 0..len,
                highlights: Vec::new(),
                pieces: Vec::new(),
                top: px(0.0),
                baseline: px(16.0),
                bottom: px(24.0),
                x0: px(0.0),
            }],
            width: px(400.0),
            height: px(24.0),
            line_height_px: px(24.0),
            body_px: 16.0,
            em: px(16.0),
            color: gpui::black(),
            cjk: SharedString::default(),
            links: Vec::new(),
            broken_ranges: Vec::new(),
            footnote_offsets: Default::default(),
            flat: Flat::default(),
        }
    }

    fn line_vertical_box(l: &Line) -> (Pixels, Pixels) {
        let mut img_pieces = l.pieces.iter().filter_map(|p| match &p.draw {
            Draw::Image(im) => Some(im),
            _ => None,
        });
        if let (Some(im), None) = (img_pieces.next(), img_pieces.next()) {
            let top = l.top + im.margin_top;
            let h = (l.bottom - l.top - im.margin_top - im.margin_bottom).max(im.box_h);
            return (top, h);
        }
        (l.top, l.bottom - l.top)
    }

    pub fn caret_rect(&self, at: usize, upstream: bool) -> Bounds<Pixels> {
        if self.lines.is_empty() {
            return Bounds { origin: point(px(0.0), px(0.0)), size: size(px(2.0), self.line_height_px) };
        }
        let k = self.line_of(at, upstream);
        let l = &self.lines[k];
        let (top, h) = Self::line_vertical_box(l);
        Bounds { origin: point(self.x_in_line(k, at), top), size: size(px(2.0), h) }
    }

    /// Rectangles covering `range`, relative to the block's origin.
    pub fn rects(&self, range: Range<usize>) -> Vec<Bounds<Pixels>> {
        let mut out = Vec::new();
        for (k, l) in self.lines.iter().enumerate() {
            let (a, b) = (range.start.max(l.range.start), range.end.min(l.range.end));
            if a > b || (a == b && !range.is_empty()) {
                continue;
            }
            let (x0, x1) = (self.x_in_line(k, a), self.x_in_line(k, b));
            let (top, h) = Self::line_vertical_box(l);
            out.push(Bounds { origin: point(x0, top), size: size((x1 - x0).max(px(2.0)), h) });
        }
        out
    }

    pub(crate) fn paint_ai_marks(
        &self,
        origin: Point<Pixels>,
        width: Pixels,
        align: TextAlign,
        spans: &[crate::aimarks::Span],
        window: &mut Window,
    ) -> Vec<(Bounds<Pixels>, String)> {
        let ink = ai_mark_ink();
        let mut hits = Vec::new();
        for span in spans {
            for (ix, line) in self.lines.iter().enumerate() {
                let from = span.range.start.max(line.range.start);
                let to = span.range.end.min(line.range.end);
                if from >= to {
                    continue;
                }
                let dx = self.line_align_dx(ix, width, align);
                let left = origin.x + dx + self.x_in_line(ix, from);
                let right = origin.x + dx + self.x_in_line(ix, to);
                let hit = Bounds::new(point(left, origin.y + line.top), size(right - left, line.bottom - line.top));
                let y = origin.y + line.baseline + px(3.0);
                if span.taken {
                    let mut x = left;
                    while x < right {
                        window.paint_quad(fill(Bounds::new(point(x, y), size(px(2.0).min(right - x), px(2.0))), ink.opacity(0.70)));
                        x += px(4.0);
                    }
                } else {
                    window.paint_quad(fill(hit, ink.opacity(0.12)));
                    window.paint_quad(fill(Bounds::new(point(left, y), size(right - left, px(2.0))), ink.opacity(0.75)));
                }
                hits.push((hit, span.id.clone()));
            }
        }
        hits
    }

    fn line_align_dx(&self, line_ix: usize, width: Pixels, align: TextAlign) -> Pixels {
        let l = &self.lines[line_ix];
        match align {
            TextAlign::Left => px(0.0),
            TextAlign::Center | TextAlign::Right => {
                let mut line_w = px(0.0);
                let last_ix = l.pieces.len().saturating_sub(1);
                for (ix, p) in l.pieces.iter().enumerate() {
                    line_w = if ix == last_ix {
                        match &p.draw {
                            Draw::Text(s) if !p.is_atom => {
                                if p.text_pad() > px(0.0) { p.x + p.width }
                                else { p.x + s.x_for_index(s.text.trim_end_matches(' ').len()) }
                            }
                            _ => p.x + p.width,
                        }
                    } else {
                        p.x + p.width
                    };
                }
                let slack = (width - line_w).max(px(0.0));
                if align == TextAlign::Center { slack * 0.5 } else { slack }
            }
        }
    }

    /// Rectangles covering one `HitSpan`, relative to the block's origin.
    pub fn span_rects(&self, span: &crate::find::HitSpan) -> Vec<Bounds<Pixels>> {
        self.span_rects_aligned(span, self.width, TextAlign::Left)
    }

    pub fn span_rects_aligned(
        &self,
        span: &crate::find::HitSpan,
        width: Pixels,
        align: TextAlign,
    ) -> Vec<Bounds<Pixels>> {
        match span {
            crate::find::HitSpan::Flat(r) => {
                let mut out = Vec::new();
                for (k, l) in self.lines.iter().enumerate() {
                    let (a, b) = (r.start.max(l.range.start), r.end.min(l.range.end));
                    if a > b || (a == b && !r.is_empty()) {
                        continue;
                    }
                    let dx = self.line_align_dx(k, width, align);
                    let (x0, x1) = (self.x_in_line(k, a), self.x_in_line(k, b));
                    out.push(Bounds {
                        origin: point(dx + x0, l.top),
                        size: size((x1 - x0).max(px(2.0)), l.bottom - l.top),
                    });
                }
                out
            }
            crate::find::HitSpan::Atom { flat_at, sub } => {
                let mut out = Vec::new();
                for (k, l) in self.lines.iter().enumerate() {
                    for p in &l.pieces {
                        if p.range.start == *flat_at {
                            if let Draw::Text(s) = &p.draw {
                                let dx_pad = p.pill.filter(|_| p.is_atom).map_or(px(0.0), |pill| pill.pad_x);
                                let dx = self.line_align_dx(k, width, align);
                                let x0 = p.x + dx_pad + s.x_for_index(sub.start.min(s.text.len()));
                                let x1 = p.x + dx_pad + s.x_for_index(sub.end.min(s.text.len()));
                                out.push(Bounds {
                                    origin: point(dx + x0, l.top),
                                    size: size((x1 - x0).max(px(2.0)), l.bottom - l.top),
                                });
                            } else if let Draw::Image(im) = &p.draw && let Some(cap) = &im.caption {
                                let dx = self.line_align_dx(k, width, align);
                                out.push(crate::images::caption::caption_bounds_in_block(point(dx, px(0.0)), p.x, im.box_w, l.top + im.margin_top, im.box_h, self.width, cap));
                            }
                        }
                    }
                }
                out
            }
        }
    }

    /// The byte offset and wrapped-line upstream affinity nearest to a point
    /// relative to the block's origin.
    pub fn hit_for(&self, p: Point<Pixels>) -> (usize, bool) {
        let Some((line_ix, l)) = self
            .lines
            .iter()
            .enumerate()
            .find(|(_, l)| p.y < l.bottom)
            .or_else(|| self.lines.len().checked_sub(1).map(|i| (i, &self.lines[i])))
        else {
            return (0, false);
        };
        for piece in &l.pieces {
            if p.x < piece.x + piece.width {
                let at = match &piece.draw {
                    Draw::Text(s) if !piece.is_atom => {
                        piece.range.start + s.closest_index_for_x(p.x - piece.x - piece.text_pad())
                    }
                    _ if p.x < piece.x + piece.width / 2.0 => piece.range.start,
                    _ => piece.range.end,
                };
                return (at, false);
            }
        }
        let upstream = self
            .lines
            .get(line_ix + 1)
            .is_some_and(|next| next.range.start == l.range.end);
        (l.range.end, upstream)
    }

    /// The byte offset nearest to a point relative to the block's origin.
    pub fn index_for(&self, p: Point<Pixels>) -> usize {
        self.hit_for(p).0
    }

    /// The drawn formula under a point relative to the block's origin: its
    /// offset.
    pub fn formula_at(&self, p: Point<Pixels>) -> Option<usize> {
        let l = self.lines.iter().find(|l| p.y >= l.top && p.y < l.bottom)?;
        l.pieces
            .iter()
            .find(|piece| matches!(piece.draw, Draw::Formula { .. }) && p.x >= piece.x && p.x < piece.x + piece.width)
            .map(|piece| piece.range.start)
    }

    /// The defined footnote reference atom under a point relative to the block's origin.
    pub fn footnote_ref_at(&self, p: Point<Pixels>) -> Option<usize> {
        if self.footnote_offsets.is_empty() {
            return None;
        }
        let l = self.lines.iter().find(|l| p.y >= l.top && p.y < l.bottom)?;
        l.pieces
            .iter()
            .find(|piece| {
                piece.is_atom
                    && self.footnote_offsets.contains(&piece.range.start)
                    && p.x >= piece.x
                    && p.x < piece.x + piece.width
            })
            .map(|piece| piece.range.start)
    }

    /// The link under a point relative to the block's origin, with its local
    /// bounding rectangle on that line.
    pub fn link_at(&self, p: Point<Pixels>) -> Option<(Range<usize>, &LinkMeta, Bounds<Pixels>)> {
        for (range, meta) in &self.links {
            for r in self.rects(range.clone()) {
                if r.contains(&p) {
                    return Some((range.clone(), meta, r));
                }
            }
        }
        None
    }

    pub(crate) fn link_at_aligned(&self, p: Point<Pixels>, width: Pixels, align: TextAlign) -> bool {
        for (range, _) in &self.links {
            if self.span_rects_aligned(&crate::find::HitSpan::Flat(range.clone()), width, align)
                .into_iter()
                .any(|r| r.contains(&p))
            {
                return true;
            }
        }
        false
    }

    /// The first or last offset of the line holding `at`.
    pub fn line_edge(&self, at: usize, end: bool, upstream: bool) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        let l = &self.lines[self.line_of(at, upstream)];
        if end { l.range.end } else { l.range.start }
    }

    /// The offset one line up or down from `at` at the same x (`goal_x`, the
    /// column kept from the first press, else `at`'s), if that line is in this
    /// block, and whether it belongs to that line's end (a wrap offset ends one
    /// line and starts the next: landing there keeps it on that line, as in Chromium).
    pub fn vertical(&self, at: usize, down: bool, upstream: bool, goal_x: Option<Pixels>) -> Option<(usize, bool)> {
        let k = self.line_of(at, upstream);
        let x = goal_x.unwrap_or_else(|| self.x_in_line(k, at));
        let target = if down { k + 1 } else { k.checked_sub(1)? };
        let l = self.lines.get(target)?;
        let to = self.index_for(point(x, l.top + px(1.0)));
        Some((to, to == l.range.end && to > l.range.start))
    }

    pub fn paint_backgrounds(
        &self,
        origin: Point<Pixels>,
        width: Pixels,
        align: TextAlign,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (line_ix, l) in self.lines.iter().enumerate() {
            let dx = self.line_align_dx(line_ix, width, align);
            for &(band, color) in &l.highlights {
                let offset = point(dx + l.x0, px(0.0));
                window.paint_quad(fill(Bounds::new(origin + offset + band.origin, band.size), color));
            }
            for p in &l.pieces {
                let x = origin.x + dx + p.x;
                match &p.draw {
                    Draw::Text(s) => {
                        let top = origin.y + l.baseline - s.ascent + p.y_offset;
                        let dx_text = if let Some(pill) = p.pill {
                            let quad_x = if pill.inset { x } else { x - pill.pad_x };
                            let pill_bounds = Bounds {
                                origin: point(quad_x, top - pill.pad_y),
                                size: size(s.width + pill.pad_x * 2.0, s.ascent + s.descent + pill.pad_y * 2.0),
                            };
                            window.paint_quad(quad(
                                pill_bounds,
                                Corners::all(px(3.0)),
                                pill.bg,
                                gpui::Edges::all(px(1.0)),
                                pill.border,
                                gpui::BorderStyle::Solid,
                            ));
                            p.text_pad()
                        } else {
                            px(0.0)
                        };
                        let _ = s.paint_background(point(x + dx_text, top), s.ascent + s.descent, TextAlign::Left, None, window, cx);
                    }
                    Draw::Formula { bg: Some(bg_col), .. } => {
                        let top = origin.y + l.baseline - p.ascent;
                        window.paint_quad(fill(Bounds { origin: point(x, top), size: size(p.width, p.ascent + p.descent) }, *bg_col));
                    }
                    _ => {}
                }
            }
        }
    }

    pub fn paint_foregrounds(
        &self,
        origin: Point<Pixels>,
        width: Pixels,
        align: TextAlign,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (line_ix, l) in self.lines.iter().enumerate() {
            let dx = self.line_align_dx(line_ix, width, align);
            for p in &l.pieces {
                let x = origin.x + dx + p.x;
                match &p.draw {
                    Draw::Text(s) => {
                        let top = origin.y + l.baseline - s.ascent + p.y_offset;
                        let dx_text = p.text_pad();
                        let _ = s.paint(point(x + dx_text, top), s.ascent + s.descent, TextAlign::Left, None, window, cx);
                    }
                    Draw::Formula { formula: f, color, underline, strike, .. } => {
                        let top = origin.y + l.baseline - self.em * f.height() as f32;
                        let ink = color.unwrap_or(self.color);
                        paint_formula(f, self.body_px, f32::from(self.em), point(x, top), ink, &self.cjk, window, cx);
                        if *underline || *strike {
                            let thick = px((f32::from(self.line_height_px) / 28.0).max(1.0));
                            if *underline {
                                let y = origin.y + l.baseline + p.descent - thick;
                                window.paint_quad(fill(Bounds { origin: point(x, y), size: size(p.width, thick) }, ink));
                            }
                            if *strike {
                                let y = origin.y + l.baseline - p.ascent * 0.45;
                                window.paint_quad(fill(Bounds { origin: point(x, y), size: size(p.width, thick) }, ink));
                            }
                        }
                    }
                    Draw::Image(im) => {
                        crate::images::paint_inline_image(im, origin, dx + p.x, l.top, self.width, window, cx);
                    }
                    Draw::Break => {}
                }
            }
        }
        if !self.broken_ranges.is_empty() {
            let u_col = crate::theme::palette().broken_link_underline;
            let thick = px((f32::from(self.line_height_px) / 28.0).max(1.0));
            for r in &self.broken_ranges {
                for b in self.rects(r.clone()) {
                    let y = origin.y + b.bottom() - px(2.0);
                    let mut x = px(0.0);
                    let dash = px(4.0);
                    let gap = px(3.0);
                    while x < b.size.width {
                        let w = dash.min(b.size.width - x);
                        window.paint_quad(fill(
                            Bounds {
                                origin: point(origin.x + b.origin.x + x, y),
                                size: size(w, thick),
                            },
                            u_col,
                        ));
                        x += dash + gap;
                    }
                }
            }
        }
    }

    pub(crate) fn prepaint_images(
        &self, store: &Entity<crate::images::ImageStore>, path: &TextPath, origin: Point<Pixels>,
        window: &mut Window, cx: &mut App,
    ) -> Vec<gpui::AnyElement> {
        let mut items = Vec::new();
        let mut cards = Vec::new();
        for l in &self.lines {
            for p in &l.pieces {
                if let Draw::Image(im) = &p.draw {
                    items.push(im);
                    if let Some(card) = im.prepaint_problem_card(
                        origin + point(p.x, l.top),
                        || format!("inline-image-problem:{path:?}:{}", p.range.start).into(),
                        window, cx,
                    ) {
                        cards.push(card);
                    }
                }
            }
        }
        if !items.is_empty() {
            crate::images::request_loads_in_items(&items, store, cx);
        }
        cards
    }
}

/// The style of a text element: text that wraps fills the width of what holds it, text that does
/// not has its own width and is never squeezed.
pub(crate) fn text_element_style(no_wrap: bool) -> Style {
    let mut style = Style::default();
    if no_wrap {
        style.size.width = gpui::Length::Auto;
        style.flex_shrink = 0.0;
    } else {
        style.size.width = relative(1.).into();
    }
    style
}

/// Measures a text element: `lay_out` at the width it is given, kept in `laid` for `laid_text`.
/// Text that wraps fills what holds it, so it asks for no room of its own while that has no
/// width yet.
pub(crate) fn measure_text(
    no_wrap: bool,
    known: gpui::Size<Option<Pixels>>,
    available: gpui::Size<AvailableSpace>,
    laid: &RefCell<Option<Rc<BlockLayout>>>,
    lay_out: impl FnOnce(Pixels) -> Rc<BlockLayout>,
) -> gpui::Size<Pixels> {
    let width = match (known.width, available.width) {
        _ if no_wrap => UNWRAPPED_W,
        (Some(w), _) | (None, AvailableSpace::Definite(w)) => w,
        _ => return size(px(0.0), px(0.0)),
    };
    let lay = lay_out(width);
    let measured = size(if no_wrap { lay.content_width() } else { width }, lay.height);
    *laid.borrow_mut() = Some(lay);
    measured
}

/// The layout of a text element drawn `width` wide: the one measured, or a new one when it was
/// measured at another width.
pub(crate) fn laid_text(
    no_wrap: bool,
    width: Pixels,
    laid: &RefCell<Option<Rc<BlockLayout>>>,
    lay_out: impl FnOnce(Pixels) -> Rc<BlockLayout>,
) -> Rc<BlockLayout> {
    let width = if no_wrap { UNWRAPPED_W } else { width };
    let measured = laid.borrow().clone().filter(|lay| lay.width == width);
    measured.unwrap_or_else(|| lay_out(width))
}

/// The hitboxes of the links of a text element, and the cards over its images that cannot be
/// shown; its images begin to load.
pub(crate) fn prepaint_text_links_and_images(
    lay: &BlockLayout,
    path: &TextPath,
    bounds: Bounds<Pixels>,
    store: Option<&Entity<crate::images::ImageStore>>,
    window: &mut Window,
    cx: &mut App,
) -> (Vec<Hitbox>, Vec<gpui::AnyElement>) {
    let mut links = Vec::new();
    for (range, _) in &lay.links {
        for r in lay.rects(range.clone()) {
            links.push(window.insert_hitbox(
                Bounds { origin: bounds.origin + r.origin, size: r.size },
                HitboxBehavior::Normal,
            ));
        }
    }
    let cards = store.map(|store| lay.prepaint_images(store, path, bounds.origin, window, cx)).unwrap_or_default();
    (links, cards)
}

/// How the lines of images of the text at `path` are aligned: as it says itself (`<p align="...">`),
/// and in a table cell otherwise as the cell's text.
pub(crate) fn effective_image_align(
    path: Option<&TextPath>,
    align: TextAlign,
    image_align: Option<marklore_core::images::ImageAlign>,
    has_images: bool,
) -> Option<marklore_core::images::ImageAlign> {
    use marklore_core::images::ImageAlign;
    let in_cell = has_images && path.is_some_and(|p| p.cell.is_some());
    image_align.or_else(|| {
        in_cell.then_some(match align {
            TextAlign::Left => ImageAlign::Left,
            TextAlign::Center => ImageAlign::Center,
            TextAlign::Right => ImageAlign::Right,
        })
    })
}

/// The element for one text block of the editor.
#[derive(Clone)]
pub struct TextBlock {
    editor: Entity<Editor>,
    path: TextPath,
    style: TextStyle,
    cell: Rc<RefCell<Option<Rc<BlockLayout>>>>,
    /// A table cell's alignment (`tablecell.rs`).
    align: TextAlign,
    /// Explicit image alignment (`<p align="...">`), if any.
    image_align: Option<marklore_core::images::ImageAlign>,
    /// The text when the caller has it (a table's cells, read once).
    flat: Option<Flat>,
    /// Syntax highlights when drawing a code block (`codeedit.rs`).
    code_highlights: Option<Rc<Vec<CodeSpan>>>,
    /// When `true`, lays out lines without wrapping at container width (for horizontal scroll).
    no_wrap: bool,
}

impl TextBlock {
    pub fn new(editor: Entity<Editor>, path: TextPath, style: TextStyle) -> TextBlock {
        TextBlock { editor, path, style, cell: Rc::new(RefCell::new(None)), align: TextAlign::Left, image_align: None, flat: None, code_highlights: None, no_wrap: false }
    }

    pub fn with_flat(mut self, flat: Flat) -> TextBlock {
        self.flat = Some(flat);
        self
    }

    pub fn aligned(mut self, align: TextAlign) -> TextBlock {
        self.align = align;
        self
    }

    pub fn with_image_align(mut self, align: Option<marklore_core::images::ImageAlign>) -> TextBlock {
        self.image_align = align;
        self
    }

    pub fn as_code(mut self, highlights: Rc<Vec<CodeSpan>>) -> TextBlock {
        self.code_highlights = Some(highlights);
        self
    }

    pub fn no_wrap(mut self, on: bool) -> TextBlock {
        self.no_wrap = on;
        self
    }

    fn lay_out(&self, width: Pixels, window: &mut Window, cx: &mut App) -> Rc<BlockLayout> {
        build(
            &self.editor, &self.path, &self.style, self.align, self.image_align, self.flat.as_ref(),
            self.code_highlights.as_ref(), width, window, cx,
        )
    }
}

#[cfg(test)]
#[cfg(feature = "shot")]
/// Tests: block layouts built through the cache every tab shares, as a text
/// block builds them when it is painted.
pub(crate) mod shared_cache {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{App, Entity, TextAlign, Window, px};
    use marklore_core::edit::TextPath;

    use super::BlockLayout;
    use crate::editor::Editor;

    thread_local! {
        /// Every layout takes this key: lookups collide, and the entry's own fields decide.
        pub(super) static FORCED_KEY: Cell<Option<u64>> = const { Cell::new(None) };
    }

    pub(crate) fn force_key(key: Option<u64>) {
        FORCED_KEY.with(|k| k.set(key));
    }

    pub(crate) fn clear() {
        super::LAYOUT_CACHE.with(|c| c.borrow_mut().clear());
    }

    /// Top-level block `block` of `editor`, laid out 600 px wide.
    pub(crate) fn layout(editor: &Entity<Editor>, block: usize, window: &mut Window, cx: &mut App) -> Rc<BlockLayout> {
        let style = editor.read(cx).style.clone();
        super::build(editor, &TextPath::top(block), &style, TextAlign::Left, None, None, None, px(600.0), window, cx)
    }
}

fn align_image_lines(lines: &mut [Line], width: Pixels, align: marklore_core::images::ImageAlign) {
    for line in lines {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for p in &line.pieces {
            if !p.is_atom && matches!(p.draw, Draw::Break) && p.width == px(0.0) {
                continue;
            }
            let x0 = f32::from(p.x);
            let x1 = x0 + f32::from(p.width);
            lo = lo.min(x0);
            hi = hi.max(x1);
        }
        if !lo.is_finite() || !hi.is_finite() {
            continue;
        }
        let cw = (hi - lo).max(0.0);
        let w = f32::from(width);
        let target = match align {
            marklore_core::images::ImageAlign::Left => 0.0,
            marklore_core::images::ImageAlign::Center => ((w - cw) / 2.0).max(0.0),
            marklore_core::images::ImageAlign::Right => (w - cw).max(0.0),
        };
        let delta = px(target - lo);
        let cap_align = crate::images::caption::image_align_to_text_align(align);
        for p in &mut line.pieces {
            if delta != px(0.0) {
                p.x += delta;
            }
            if let Draw::Image(im) = &mut p.draw
                && let Some(cap) = &mut im.caption
            {
                cap.align = cap_align;
            }
        }
    }
}

/// The layout of the text block at `path` of `editor`.
fn build(
    editor: &Entity<Editor>,
    path: &TextPath,
    style: &TextStyle,
    align: TextAlign,
    image_align: Option<marklore_core::images::ImageAlign>,
    preset: Option<&Flat>,
    code_highlights: Option<&Rc<Vec<CodeSpan>>>,
    width: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Rc<BlockLayout> {
    let (flat, marked, formulas, images, broken, footnotes, is_read, ref_defs) = {
        let ed = editor.read(cx);
        let flat = ed.preview_flat(
            path,
            preset.cloned().or_else(|| ed.doc.flat(path)).unwrap_or_else(|| Flat::from_inlines(&[])),
        );
        let images = has_image_atom(&flat).then(|| {
            let mut ctx = ed.image_context(path.block);
            if ctx.hits.is_some() && path.cell.is_none() {
                ctx.layout = Some(marklore_core::imglayout::ImagePlace { line: path.clone(), index: 0 });
            }
            ctx
        });
        let has_links = flat.links.iter().any(|(_, l)| l.is_some());
        let broken = if has_links { ed.broken_link_dests() } else { BrokenMarks::default() };
        (
            flat,
            (ed.caret.path == *path).then(|| ed.marked.clone()).flatten(),
            ed.formulas.clone(),
            images,
            broken,
            ed.footnotes.clone(),
            ed.modes.is_read(),
            std::sync::Arc::clone(ed.doc.ref_defs_arc()),
        )
    };
    marklore_core::read::with_ref_defs_arc(&ref_defs, || {
        cached_layout(
            &flat,
            Some(path),
            style,
            width,
            is_read,
            &formulas,
            marked,
            images.as_ref(),
            code_highlights,
            broken,
            Some((&*footnotes, is_read)),
            &[],
            align,
            image_align,
            window,
            cx,
        )
    })
}

fn has_image_atom(flat: &Flat) -> bool {
    flat.atoms.iter().any(|a| matches!(a, Inline::Raw { source } if marklore_core::images::is_image_raw(source)))
}

/// A block's layout out of `LAYOUT_CACHE`, laid out when it is not there. The editors and every
/// read-only drawing go through here, so the entry holds all that `layout_full` reads; reference
/// definitions are the ones active around the call (`with_ref_defs_arc`).
#[allow(clippy::too_many_arguments)]
fn cached_layout(
    flat: &Flat,
    path: Option<&TextPath>,
    style: &TextStyle,
    width: Pixels,
    read: bool,
    formulas: &Formulas,
    marked: Option<Range<usize>>,
    images: Option<&crate::images::ImageContext>,
    code_highlights: Option<&Rc<Vec<CodeSpan>>>,
    broken: BrokenMarks,
    footnotes: Option<(&marklore_core::footnotes::FootnoteIndex, bool)>,
    fn_occ_offsets: &[(String, usize)],
    align: TextAlign,
    image_align: Option<marklore_core::images::ImageAlign>,
    window: &mut Window,
    cx: &App,
) -> Rc<BlockLayout> {
    let t = crate::trace::begin();
    let has_img = has_image_atom(flat);
    let images = images.filter(|_| has_img);
    let image_align = effective_image_align(path, align, image_align, has_img);
    let img_rev = if has_img {
        images.map_or(0, |ctx| ctx.store.read(cx).rev()) ^ marklore_core::read::active_ref_defs_hash()
    } else {
        0
    };
    let vh_px = images.map_or(0, |ctx| ctx.viewport_h.round().max(0.0) as u32);
    // A picture that cannot be shown says so in the interface's size and language.
    let img_ui = has_img.then(|| (crate::settings::with_current(|s| s.ui_size), marklore_core::i18n::lang()));
    let notes = ShownNotes::of(flat, footnotes, path, fn_occ_offsets);
    let align_tag = (align as u8) | (image_align.map_or(0, |a| a as u8 + 1) << 4);
    let dark = crate::theme::current().is_dark();
    // The layout contains editor-bound image actions and paths resolved from
    // this particular note and library, even when two tabs have identical text.
    let img_scope = images.map(|ctx| ImageLayoutScope {
        store: ctx.store.entity_id(),
        note: ctx.note_path.clone(),
        library: ctx.library_root.clone(),
        row: ctx.block_ix,
        preview: ctx.hits.as_ref().and_then(|hits| hits.row_preview(&ctx.layout.as_ref()?.line))
            .map(|(left, pair)| (left, pair.map(f32::to_bits))),
    });
    // Bold runs take their weight from the settings (`font_for`), not `style`.
    let strong = crate::settings::with_current(|s| s.emphasis_font_weight(style.dpr));
    // Read draws raw inline HTML rendered, Edit as source: keep both layouts apart.
    let read = read && flat.atoms.iter().any(|a| matches!(a, Inline::Raw { .. }));
    let read_salt = if read { 0x9e37_79b9_7f4a_7c15 } else { 0 };
    let key = layout_cache_key(flat, style, width, &marked, dark, img_rev, img_scope.as_ref(), img_ui, vh_px, broken.key(), &notes, code_highlights.map(|c| c.as_slice()), strong) ^ u64::from(align_tag) ^ read_salt;
    #[cfg(all(test, feature = "shot"))] let key = shared_cache::FORCED_KEY.with(|k| k.get()).unwrap_or(key);
    let size_bits = f32::from(style.size).to_bits();
    let lh_bits = style.line_height.to_bits();
    let dpr_bits = style.dpr.to_bits();
    if let Some(hit) = LAYOUT_CACHE.with(|c| {
        c.borrow_mut().get_matching(key, |e| {
            let hl_eq = match (&e.code_highlights, code_highlights) {
                (None, None) => true,
                (Some(a), Some(b)) => Rc::ptr_eq(a, b) || a == b,
                _ => false,
            };
            e.width == width
                && e.size_bits == size_bits
                && e.lh_bits == lh_bits
                && e.dpr_bits == dpr_bits
                && e.font == style.font
                && e.strong == strong
                && e.mono == style.mono
                && e.color == style.color
                && e.dark == dark
                && e.read == read
                && e.img_rev == img_rev
                && e.img_scope == img_scope
                && e.img_ui == img_ui
                && e.vh_px == vh_px
                && e.broken.same(&broken)
                && e.notes == notes
                && e.align == align_tag
                && e.marked == marked
                && e.lay.flat == *flat
                && hl_eq
        })
    }) {
        crate::trace::end(t, "text_build", "");
        return hit;
    }

    crate::trace::count_miss("text");
    let mut lay = layout_full(
        flat,
        style,
        width,
        true,
        read,
        formulas,
        marked.clone(),
        images.map(|ctx| (ctx, cx)),
        code_highlights.map(|c| c.as_slice()),
        broken.dests().map(|d| &**d),
        &notes,
        window,
    );
    lay.align_lines(width, align);
    if let Some(ia) = image_align {
        align_image_lines(&mut lay.lines, width, ia);
    }
    lay.flat = flat.clone();
    let lay = Rc::new(lay);
    let approx_bytes = block_layout_bytes(&lay);
    LAYOUT_CACHE.with(|c| {
        c.borrow_mut().insert(
            key,
            CachedBlockLayout {
                marked,
                width,
                size_bits,
                lh_bits,
                dpr_bits,
                font: style.font.clone(),
                strong,
                mono: style.mono.clone(),
                color: style.color,
                dark,
                read,
                img_rev,
                img_scope,
                img_ui,
                vh_px,
                broken,
                notes,
                align: align_tag,
                code_highlights: code_highlights.cloned(),
                lay: Rc::clone(&lay),
                approx_bytes,
                last_used: 0,
            },
        );
    });
    crate::trace::end(t, "text_build", "");
    lay
}

impl Element for TextBlock {
    type RequestLayoutState = ();
    type PrepaintState = Option<(Rc<BlockLayout>, Vec<Hitbox>, Vec<gpui::AnyElement>)>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let el = self.clone();
        let id = window.request_measured_layout(text_element_style(self.no_wrap), move |known, available, window, cx| {
            measure_text(el.no_wrap, known, available, &el.cell, |width| el.lay_out(width, window, cx))
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let lay = laid_text(self.no_wrap, bounds.size.width, &self.cell, |width| self.lay_out(width, window, cx));
        let store = self.editor.read(cx).images.clone();
        self.editor.read(cx).apply_pre_paint_pin(&self.path, bounds, &lay, window);
        self.editor.read(cx).apply_pre_paint_outline(&self.path, bounds, window);
        let (link_hitboxes, cards) = prepaint_text_links_and_images(&lay, &self.path, bounds, Some(&store), window, cx);
        Some((lay, link_hitboxes, cards))
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        state: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some((layout, link_hitboxes, cards)) = state else { return };
        crate::startup::note_painted();
        let layout = layout.clone();
        for hb in link_hitboxes {
            window.set_cursor_style(CursorStyle::PointingHand, hb);
        }
        let (paint_rev, active, focus, caret_at, selected, same_block_sel, any_sel, dragging, has_pin, read_only, is_read, upstream, reveal, zoom_pin, list, smooth_scroll, find_hits, bar_bounds, ctx_bounds, link_box_bounds, bubble_bounds, color_picker_bounds, has_dialog, has_marks, mark_popup, whole_note, has_img_frame, picked_formula) = {
            let ed = self.editor.read(cx);
            (
                ed.doc_rev(),
                ed.caret.path == self.path,
                ed.focus.clone(),
                ed.caret.at,
                ed.selected_in(&self.path),
                ed.selection_range().is_some_and(|r| {
                    r.start.path == self.path && r.end.path == self.path && !r.start_before && !r.end_after
                }),
                crate::quoteedit::hides_text_caret(ed),
                ed.dragging,
                ed.has_pending_pin(),
                !ed.editable || ed.doc.raw_html_slot(&self.path).is_some(),
                ed.modes.is_read(),
                ed.upstream,
                ed.reveal,
                ed.zoom_pin,
                ed.list.clone(),
                ed.smooth_scroll.clone(),
                ed.find_text_hits(&self.path),
                ed.find_bar_bounds(),
                ed.ctx_menu_bounds(),
                ed.link_box_bounds(),
                ed.bubble_bounds(),
                ed.color_picker_bounds(),
                ed.modal_dialog.is_some(),
                !ed.ai_marks.spans.is_empty(),
                ed.ai_marks.popup.clone(),
                ed.node_selection() == Some(None),
                ed.selected_image().is_some(),
                ed.formula_selected().filter(|c| c.path == self.path && ed.math_pop.is_none()).map(|c| c.at),
            )
        };
        if active {
            if let Some(target_rel) = zoom_pin {
                let c = layout.caret_rect(caret_at, upstream);
                let caret_y = bounds.origin.y + c.origin.y;
                let view = list.viewport_bounds();
                if view.size.height > px(0.0) {
                    let diff = (caret_y - view.origin.y) - target_rel;
                    if f32::from(diff).abs() > 1.0 {
                        list.scroll_by(diff);
                        window.request_animation_frame();
                    }
                }
                self.editor.update(cx, |e, _| {
                    e.zoom_pin = None;
                    e.reveal = 0;
                });
            } else if reveal > 0 {
                if dragging {
                    self.editor.update(cx, |e, _| e.reveal = 0);
                } else if !has_pin {
                    // Scroll just enough to show the caret's line (revealing the
                    // whole block would jump to the top of a long paragraph).
                    let c = layout.caret_rect(caret_at, upstream);
                    let (top, bottom) = (bounds.origin.y + c.origin.y, bounds.origin.y + c.origin.y + c.size.height);
                    let view = list.viewport_bounds();
                    let margin = px(f32::from(self.style.size) * 0.75);
                    if view.size.height > px(0.0) {
                        let shift = crate::smooth_scroll::bring_into_view_shift(
                            top,
                            bottom,
                            (view.top() + self.editor.read(cx).toolbar_cover()).min(view.bottom()),
                            view.bottom(),
                            margin,
                        );
                        if shift != px(0.0) {
                            crate::trace::count_scroll_adjust();
                            let jump = f32::from(shift);
                            if cx.reduce_motion() {
                                list.scroll_by(shift);
                                window.request_animation_frame();
                            } else if jump.abs() > f32::from(view.size.height) * 0.75 {
                                smooth_scroll.scroll_by_reveal(jump, window, cx);
                            } else {
                                // The caret stepped past the edge: follow it
                                // smoothly over a few frames.
                                smooth_scroll.scroll_by_caret(jump, window, cx);
                            }
                        }
                    }
                    if self.path.cell.is_some() && crate::rawdraw::hscroll::reveal_table_caret(self.editor.read(cx).table_hits.scope_id(), &self.path, bounds.origin.x, &c, selected.as_ref(), &layout) {
                        window.request_animation_frame();
                    }
                    self.editor.update(cx, |e, _| e.reveal = 0);
                }
            }
        }
        layout.paint_backgrounds(bounds.origin, layout.width, TextAlign::Left, window, cx);
        let mark_hits = if has_marks {
            self.editor.read(cx).ai_marks.spans.get(&self.path)
                .map(|spans| layout.paint_ai_marks(bounds.origin, layout.width, TextAlign::Left, spans, window))
        } else {
            None
        };
        if active && !read_only && !any_sel && focus.is_focused(window) && !self.editor.read(cx).index_row_focused()
            && let Some(code) = self.editor.read(cx).inline_code_ring()
        {
            let ring = px(1.5);
            for line in &layout.lines {
                for piece in &line.pieces {
                    if piece.range.start >= code.end || piece.range.end <= code.start
                        || !piece.pill.is_some_and(|pill| pill.code)
                    {
                        continue;
                    }
                    window.paint_quad(quad(
                        Bounds {
                            origin: bounds.origin + point(
                                piece.x - ring,
                                line.baseline + piece.y_offset - piece.ascent - ring,
                            ),
                            size: size(piece.width + ring * 2.0, piece.ascent + piece.descent + ring * 2.0),
                        },
                        Corners::all(px(3.0)),
                        gpui::transparent_black(),
                        gpui::Edges::all(ring),
                        self.style.caret,
                        gpui::BorderStyle::Solid,
                    ));
                }
            }
        }
        if let Some(r) = selected.as_ref().filter(|r| r.start < r.end.min(layout.len())) {
            // This block's part of the selection (it may run on over others).
            let end = r.end.min(layout.len());
            let is_picked_formula = picked_formula.is_some_and(|at| r.start == at && end == r.end);
            let visual = if is_picked_formula {
                crate::quoteedit::AtomSelVisual::Picked
            } else {
                crate::quoteedit::AtomSelVisual::Covered
            };
            let accent = crate::theme::palette().accent;
            let fill_col = if is_picked_formula { Hsla { a: 0.12, ..accent } } else { self.style.selection };
            for b in layout.rects(r.start..end) {
                crate::quoteedit::paint_atom_sel_quad(
                    Bounds { origin: bounds.origin + b.origin, size: b.size },
                    visual,
                    accent,
                    fill_col,
                    window,
                );
            }
        }
        for (spans, is_current) in &find_hits {
            let bg = if *is_current { crate::find::current_match_bg() } else { crate::find::match_bg() };
            for span in spans {
                for b in layout.span_rects(span) {
                    window.paint_quad(fill(Bounds { origin: bounds.origin + b.origin, size: b.size }, bg));
                }
            }
        }
        layout.paint_foregrounds(bounds.origin, layout.width, TextAlign::Left, window, cx);
        if is_read {
            let focused_link = {
                let ed = self.editor.read(cx);
                if focus.is_focused(window) || ed.prose_peek.opened_by_focus {
                    ed.prose_peek.focused_link_range(&self.path)
                } else {
                    None
                }
            };
            if let Some(r) = focused_link.filter(|r| r.start < r.end.min(layout.len())) {
                let ring = px(2.0);
                for b in layout.rects(r.start..r.end.min(layout.len())) {
                    window.paint_quad(quad(
                        Bounds {
                            origin: bounds.origin + point(b.origin.x - ring, b.origin.y - ring),
                            size: size(b.size.width + ring * 2.0, b.size.height + ring * 2.0),
                        },
                        Corners::all(px(crate::shell_style::radius::SM)),
                        gpui::transparent_black(),
                        gpui::Edges::all(ring),
                        crate::theme::palette().accent,
                        gpui::BorderStyle::Solid,
                    ));
                }
            }
        }
        if whole_note || selected.is_some() {
            let boxes = layout.image_boxes(bounds.origin);
            let sel = crate::imgedit::ImageSel { whole_note, selected: selected.as_ref(), same_block_sel, has_img_frame };
            crate::imgedit::paint_image_selection(&boxes, sel, self.style.selection, window);
        }
        if active && !read_only && focus.is_focused(window) && !self.editor.read(cx).index_row_focused() {
            if !any_sel {
                let c = layout.caret_rect(caret_at, upstream);
                window.paint_quad(fill(Bounds { origin: bounds.origin + c.origin, size: c.size }, self.style.caret));
            }
        }
        {
            let (lay, path) = (layout.clone(), self.path.clone());
            self.editor.update(cx, |e, _| {
                e.note_math_pop_paint(&path, &lay);
                e.painted.insert(path, (bounds, lay));
            });
        }
        if active {
            // The caret block as laid out, for Home, End and the arrows (kept
            // also without focus: a window may get keys while gaining it).
            let lay = layout.clone();
            self.editor.update(cx, |e, _| e.active = Some((bounds, lay)));
        }
        let (editor, path, lay) = (self.editor.clone(), self.path.clone(), layout.clone());
        if let Some(hits) = mark_hits.filter(|hits| !hits.is_empty() && !has_dialog) {
            let editor = editor.clone();
            let path = path.clone();
            let lay = lay.clone();
            let mark_popup = mark_popup.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left
                    || ev.modifiers.shift || ev.modifiers.control || ev.modifiers.alt || ev.modifiers.platform
                    || !editor.read(cx).takes_press_at(ev.position, window)
                    || mark_popup.get().is_some_and(|b| b.contains(&ev.position))
                {
                    return;
                }
                editor.update(cx, |e, _| e.sync_cached_hit_positions());
                let Some(live_bounds) = editor.read(cx).painted.get(&path).map(|(b, _)| *b) else {
                    return;
                };
                if lay.link_at(ev.position - live_bounds.origin).is_some() {
                    return;
                }
                let dy = live_bounds.origin.y - bounds.origin.y;
                let hit_pos = point(ev.position.x, ev.position.y - dy);
                if let Some((_, id)) = hits.iter().find(|(hit, _)| hit.contains(&hit_pos)) {
                    let ed = editor.read(cx);
                    if !ed.preview_hit_is_stale(paint_rev)
                        && !ed.table_hits.hides(&path, ev.position)
                        && ed.caret.path == path
                        && ed.sel().is_none()
                        && ed.cells.sel.is_none()
                        && !ed.shell_modal_open
                    {
                        let shell = ed.ai_marks.shell.clone();
                        crate::aimarks::EditorMarks::open(shell, id.clone(), window, cx);
                    }
                }
            });
        }
        {
            let (editor, path, lay) = (editor.clone(), path.clone(), lay.clone());
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !matches!(ev.button, MouseButton::Left | MouseButton::Middle) || !editor.read(cx).takes_press_at(ev.position, window) {
                    return;
                }
                editor.update(cx, |e, _| e.sync_cached_hit_positions());
                let Some(live_bounds) = editor.read(cx).painted.get(&path).map(|(b, _)| *b) else {
                    return;
                };
                if live_bounds.contains(&ev.position)
                    && !has_dialog
                    && !bar_bounds.is_some_and(|b| b.contains(&ev.position))
                    && !ctx_bounds.is_some_and(|b| b.contains(&ev.position))
                    && !link_box_bounds.is_some_and(|b| b.contains(&ev.position))
                    && !bubble_bounds.is_some_and(|b| b.contains(&ev.position))
                    && !color_picker_bounds.is_some_and(|b| b.contains(&ev.position))
                    && !mark_popup.get().is_some_and(|b| b.contains(&ev.position))
                    && !editor.read(cx).table_hits.hides(&path, ev.position)
                    && !editor.read(cx).code_hides(&path, ev.position)
                {
                    let local = ev.position - live_bounds.origin;
                    let disposition = OpenDisposition::of_press(ev);
                    let click_count = editor.read(cx).modes.preview_click_count(ev.button, ev.click_count);
                    if (is_read || disposition == OpenDisposition::NewTab) && click_count == 1
                        && let Some((_, meta, _)) = lay.link_at(local)
                    {
                        editor.update(cx, |e, cx| {
                            if !e.preview_hit_is_stale(paint_rev) {
                                e.open_link(&meta.dest, disposition, window, cx);
                            }
                        });
                        return;
                    }
                    if ev.button != MouseButton::Left { return; }
                    let (at, upstream) = lay.hit_for(local);
                    let formula = lay.formula_at(local).or_else(|| lay.footnote_ref_at(local));
                    editor.update(cx, |e, cx| {
                        if e.preview_caret_hit_is_stale(paint_rev, &path, &lay.flat.text) {
                            e.modes.note_dropped_preview_press(ev.button, ev.click_count);
                        } else {
                            e.click_at(Caret { path: path.clone(), at }, upstream, ev.modifiers.shift, ev.modifiers.alt, ev.click_count, formula, Some(ev.position), window, cx);
                        }
                    });
                }
            });
        }
        for card in cards {
            card.paint(window, cx);
        }
    }
}

pub(crate) use crate::inlinelabel::InlineLabel;

#[cfg(test)]
mod tests {
    use super::{
        BlockLayout, Draw, Line, Piece, inline_code_metrics,
        line_vertical_extents, wrap_shaped,
    };
    use crate::textblock::TextStyle;
    use gpui::{SharedString, font, hsla, px};
    use marklore_core::Inline;
    use marklore_core::edit::Flat;

    #[test]
    fn intrinsic_image_width_excludes_centering_space() {
        for (attribute, width, height) in [(" width=\"140\"", 140.0, 60.0), ("", 280.0, 120.0)] {
            let flat = Flat::from_inlines(&[Inline::Raw {
                source: format!("<img src=\"arrow.svg\"{attribute}>"),
            }]);
            let (width, height) = (px(width), px(height));
            let image = crate::images::InlineImageLayout::test_image(width, height);
            let range = 0..flat.text.len();
            let layout = BlockLayout {
                lines: vec![Line {
                    range: range.clone(),
                    highlights: Vec::new(),
                    pieces: vec![Piece {
                        range,
                        x: gpui::Pixels::MAX / 2.0,
                        width,
                        ascent: height,
                        descent: px(0.0),
                        y_offset: px(0.0),
                        pill: None,
                        is_atom: true,
                        draw: Draw::Image(image),
                    }],
                    top: px(0.0),
                    baseline: height,
                    bottom: height,
                    x0: px(0.0),
                }],
                width: gpui::Pixels::MAX,
                height,
                line_height_px: px(26.0),
                body_px: 16.0,
                em: px(16.0),
                color: gpui::black(),
                cjk: SharedString::default(),
                links: Vec::new(),
                broken_ranges: Vec::new(),
                footnote_offsets: Default::default(),
                flat: Flat::default(),
            };
            assert_eq!(layout.intrinsic_widths(&flat), (width, width, width));
        }
    }

    #[test]
    fn painted_text_outlives_a_layout_cache_flush() {
        use marklore_core::edit::TextPath;
        let lay = std::rc::Rc::new(BlockLayout {
            lines: Vec::new(),
            width: px(100.0),
            height: px(26.0),
            line_height_px: px(26.0),
            body_px: 16.0,
            em: px(16.0),
            color: gpui::black(),
            cjk: SharedString::default(),
            links: Vec::new(),
            broken_ranges: Vec::new(),
            footnote_offsets: Default::default(),
            flat: marklore_core::Document::open("one\n").flat(&TextPath::top(0)).unwrap(),
        });
        // Another block's layout fills the cache between this paint and the click.
        super::LAYOUT_CACHE.with(|c| c.borrow_mut().clear());
        let after = marklore_core::Document::open("one\n\ntwo\n");
        assert!(crate::editor::caret_path_kept(&after, Some(&(1..3)), &TextPath::top(0), &lay.flat.text));
    }

    #[test]
    fn inline_code_metrics_match_electron_css() {
        let style = TextStyle {
            font: font("Microsoft YaHei"),
            mono: font("Consolas"),
            size: px(16.0),
            color: hsla(0.0, 0.0, 0.1, 1.0),
            muted: hsla(0.0, 0.0, 0.5, 1.0),
            link: hsla(0.5, 0.5, 0.4, 1.0),
            code_bg: hsla(0.0, 0.0, 0.9, 1.0),
            caret: hsla(0.5, 0.5, 0.4, 1.0),
            selection: hsla(0.5, 0.5, 0.4, 0.2),
            line_height: 1.8,
            cjk: SharedString::from("Microsoft YaHei"),
            dpr: 1.0,
        };
        let (sz, px_pad, py_pad) = inline_code_metrics(&style);
        assert!((f32::from(sz) - 16.0 * 0.88).abs() < 1e-4);
        assert!((f32::from(px_pad) - 16.0 * 0.88 * 0.3).abs() < 1e-4);
        assert!((f32::from(py_pad) - 16.0 * 0.88 * 0.1).abs() < 1e-4);
    }

    #[test]
    fn heading_emphasis_weight_uses_style_dpr() {
        let mut cfg = crate::settings::Settings::default();
        cfg.typeface = crate::settings::Typeface::Balanced;
        let mut style = TextStyle {
            font: font("Microsoft YaHei"),
            mono: font("Consolas"),
            size: px(18.0),
            color: hsla(0.0, 0.0, 0.1, 1.0),
            muted: hsla(0.0, 0.0, 0.5, 1.0),
            link: hsla(0.5, 0.5, 0.4, 1.0),
            code_bg: hsla(0.0, 0.0, 0.9, 1.0),
            caret: hsla(0.5, 0.5, 0.4, 1.0),
            selection: hsla(0.5, 0.5, 0.4, 0.2),
            line_height: 1.8,
            cjk: SharedString::from("Microsoft YaHei"),
            dpr: 1.0,
        };
        assert_eq!(style.heading_for_cfg(1, &cfg).font.weight, gpui::FontWeight(650.0));
        style.dpr = 1.5;
        assert_eq!(style.heading_for_cfg(1, &cfg).font.weight, gpui::FontWeight(600.0));

        // Serif uses heading/strong Latin weights while keeping SERIF_CJK in fallbacks.
        cfg.typeface = crate::settings::Typeface::Serif;
        style.font = font(crate::fonts::SERIF_LATIN);
        style.font.fallbacks = Some(gpui::FontFallbacks::from_fonts(vec![
            crate::fonts::SERIF_CJK.to_string(),
        ]));
        style.dpr = 1.0;
        let h_light = style.heading_for_cfg(1, &cfg);
        assert_eq!(h_light.font.weight, gpui::FontWeight(725.0));
        assert_eq!(
            h_light.font.fallbacks.as_ref().unwrap().fallback_list(),
            &[crate::fonts::SERIF_CJK.to_string()]
        );
        let th_light = style.table_header_for_cfg(&cfg);
        assert_eq!(th_light.font.weight, gpui::FontWeight(750.0));
        assert_eq!(
            th_light.font.fallbacks.as_ref().unwrap().fallback_list(),
            &[crate::fonts::SERIF_CJK.to_string()]
        );
        let sum_light = style.summary_for_cfg(&cfg);
        assert_eq!(sum_light.font.weight, gpui::FontWeight(750.0));
        assert_eq!(
            sum_light.font.fallbacks.as_ref().unwrap().fallback_list(),
            &[crate::fonts::SERIF_CJK.to_string()]
        );

        cfg.theme = crate::theme::Theme::Dark;
        style.dpr = 1.5;
        assert_eq!(style.heading_for_cfg(2, &cfg).font.weight, gpui::FontWeight(725.0));
        assert_eq!(style.table_header_for_cfg(&cfg).font.weight, gpui::FontWeight(750.0));
        assert_eq!(style.summary_for_cfg(&cfg).font.weight, gpui::FontWeight(750.0));

        // Non-serif summary keeps SEMIBOLD unchanged.
        cfg.typeface = crate::settings::Typeface::Balanced;
        assert_eq!(style.summary_for_cfg(&cfg).font.weight, gpui::FontWeight::SEMIBOLD);
    }

    #[test]
    fn wrapping_uses_shaped_advances_and_keeps_spaces_on_the_previous_line() {
        // Each AV pair takes 16px with kerning, versus 18px as isolated
        // characters. Two pairs fit at 32px.
        let text = "AVAV AV";
        let advances = [7., 9., 7., 9., 4., 7., 9.].map(px);
        assert_eq!(wrap_shaped(text, &advances, px(32.0)), [0..5, 5..7]);
        assert_eq!(wrap_shaped("foo ", &[px(8.0); 4], px(24.0)), [0..4]);
    }

    #[test]
    fn wrapping_keeps_graphemes_and_inline_objects_intact() {
        let text = "a\u{0301} \u{fffc}b";
        let advances = [8., 0., 0., 4., 18., 0., 0., 8.].map(px);
        assert_eq!(wrap_shaped(text, &advances, px(26.0)), [0..4, 4..8]);
        assert_eq!(wrap_shaped(text, &advances, px(6.0)), [0..4, 4..7, 7..8]);
    }

    #[test]
    fn line_vertical_extents_grows_for_inline_code_pill() {
        // Heading-like tight line (1.3 line-height): half-leading is small or negative,
        // so an inline code pill taller than base + half must expand ascent and descent.
        let base_a = px(14.0);
        let base_d = px(4.0);
        let half = px(1.0);
        let (asc_plain, desc_plain) =
            line_vertical_extents(base_a, base_d, half, [(px(17.0), px(6.5), px(0.0), false)]);
        assert_eq!(asc_plain, px(15.0));
        assert_eq!(desc_plain, px(5.0));

        let (asc_pill, desc_pill) =
            line_vertical_extents(base_a, base_d, half, [(px(17.0), px(6.5), px(0.0), true)]);
        assert_eq!(asc_pill, px(17.0));
        assert_eq!(desc_pill, px(6.5));
    }

    #[test]
    fn layout_cache_key_tells_auto_from_fixed_350_on_dark() {
        use crate::settings::{Settings, TextWeight, Typeface};
        let mut auto = Settings::default();
        auto.typeface = Typeface::Serif;
        auto.theme = crate::theme::Theme::Dark;
        let fixed = Settings { weight: TextWeight::Step(350), ..auto.clone() };
        // Same body weight, different bold: the body font alone cannot key them.
        assert_eq!(auto.body_font_weight_px(2.0), fixed.body_font_weight_px(2.0));
        let (strong_auto, strong_fixed) = (auto.emphasis_font_weight(2.0), fixed.emphasis_font_weight(2.0));
        assert_eq!((strong_auto, strong_fixed), (gpui::FontWeight(750.0), gpui::FontWeight(500.0)));
        let mut style = TextStyle {
            font: font(crate::fonts::SERIF_LATIN),
            mono: font("Consolas"),
            size: px(18.0),
            color: hsla(0.0, 0.0, 0.9, 1.0),
            muted: hsla(0.0, 0.0, 0.5, 1.0),
            link: hsla(0.5, 0.5, 0.4, 1.0),
            code_bg: hsla(0.0, 0.0, 0.2, 1.0),
            caret: hsla(0.5, 0.5, 0.4, 1.0),
            selection: hsla(0.5, 0.5, 0.4, 0.2),
            line_height: 1.7,
            cjk: SharedString::from(crate::fonts::SERIF_LATIN),
            dpr: 2.0,
        };
        style.font.weight = auto.body_font_weight_px(2.0);
        let flat = Flat::from_inlines(&[Inline::Text { text: "bold".into(), marks: marklore_core::Marks { strong: true, ..Default::default() } }]);
        let key = |strong| super::layout_cache_key(&flat, &style, px(600.0), &None, true, 0, None, None, 0, 0, &Default::default(), None, strong);
        assert_ne!(key(strong_auto), key(strong_fixed));
    }

    #[test]
    fn layout_cache_lru_evicts_by_entries_and_bytes() {
        use marklore_core::edit::TextPath;
        use std::rc::Rc;
        let mk_entry = |approx_bytes: usize| {
            let flat = marklore_core::Document::open("item\n")
                .flat(&TextPath::top(0))
                .unwrap();
            let lay = Rc::new(BlockLayout {
                lines: Vec::new(),
                width: px(100.0),
                height: px(20.0),
                line_height_px: px(20.0),
                body_px: 16.0,
                em: px(16.0),
                color: gpui::black(),
                cjk: SharedString::default(),
                links: Vec::new(),
                broken_ranges: Vec::new(),
                footnote_offsets: Default::default(),
                flat,
            });
            super::CachedBlockLayout {
                marked: None,
                width: px(100.0),
                size_bits: 16.0f32.to_bits(),
                lh_bits: 1.8f32.to_bits(),
                dpr_bits: 1.0f32.to_bits(),
                font: font("Microsoft YaHei"),
                strong: gpui::FontWeight::BOLD,
                mono: font("Consolas"),
                color: gpui::black(),
                dark: false,
                read: true,
                img_rev: 0,
                img_scope: None,
                img_ui: None,
                vh_px: 0,
                broken: super::BrokenMarks::default(),
                notes: Default::default(),
                align: 0,
                code_highlights: None,
                lay,
                approx_bytes,
                last_used: 0,
            }
        };

        // Entry limit: touching key 1 keeps it hot when key 3 forces eviction of key 2.
        let mut cache = super::layout_cache::LayoutCache::new(2, 1024 * 1024);
        cache.insert(1, mk_entry(100));
        cache.insert(2, mk_entry(100));
        assert!(cache.get_matching(1, |_| true).is_some());
        cache.insert(3, mk_entry(100));
        assert!(cache.map.contains_key(&1));
        assert!(!cache.map.contains_key(&2));
        assert!(cache.map.contains_key(&3));

        // Byte limit: inserting a 600B item into an 800B budget evicts oldest entries until <= 800B.
        let mut by_bytes = super::layout_cache::LayoutCache::new(16, 800);
        by_bytes.insert(10, mk_entry(300));
        by_bytes.insert(20, mk_entry(300));
        assert!(by_bytes.get_matching(10, |_| true).is_some());
        by_bytes.insert(30, mk_entry(500));
        assert!(!by_bytes.map.contains_key(&20));
        assert!(by_bytes.bytes <= 800);
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "gpui's macOS platform must be created on the main thread; a test runs on a worker")]
    fn shaped_line_slice_safety_and_slicing_preserve_widths_and_ranges() {
        let mk_run = |glyph_indices: &[usize], x_step: f32| -> gpui::ShapedRun {
            let glyphs = glyph_indices
                .iter()
                .enumerate()
                .map(|(i, &idx)| gpui::ShapedGlyph {
                    id: gpui::GlyphId(i as u32 + 1),
                    position: gpui::point(gpui::px(i as f32 * x_step), gpui::px(0.0)),
                    index: idx,
                    is_emoji: false,
                })
                .collect();
            gpui::ShapedRun { font_id: gpui::FontId(0), glyphs }
        };

        let run = mk_run(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 8.0);
        assert!(super::runs_byte_ordered_with_glyphs(std::slice::from_ref(&run), 11, 11, &[6]));
        assert!(!super::runs_byte_ordered_with_glyphs(std::slice::from_ref(&run), 11, 11, &[15]));

        // A merged ligature ("fi" -> single glyph at index 0) skips index 1 so cutting at 1 is rejected.
        let lig = mk_run(&[0], 10.0);
        assert!(!super::runs_byte_ordered_with_glyphs(&[lig], 2, 2, &[1]));

        #[cfg(target_os = "linux")]
        let pts: std::sync::Arc<dyn gpui::PlatformTextSystem> =
            std::sync::Arc::new(gpui_fast_wgpu::CosmicTextSystem::new_without_system_fonts(""));
        #[cfg(not(target_os = "linux"))]
        let pts = gpui_platform::current_platform(true).text_system();
        pts.add_fonts(crate::fonts::serif_font_bytes().expect("bundled serif fonts")).expect("add fonts");
        let wts = gpui::WindowTextSystem::new(std::sync::Arc::new(gpui::TextSystem::new(pts)));

        let text = "hello world";
        let serif = gpui::font(crate::fonts::SERIF_LATIN);
        let trun = gpui::TextRun {
            len: text.len(),
            font: serif.clone(),
            ..Default::default()
        };
        let full = wts.shape_line(text.into(), gpui::px(16.0), &[trun], None);
        let full_w = full.width();
        let left_ref = wts.shape_line(
            "hello ".into(),
            gpui::px(16.0),
            &[gpui::TextRun { len: 6, font: serif, ..Default::default() }],
            None,
        );
        let piece = super::Piece {
            range: 2..13,
            x: gpui::px(0.0),
            width: full_w,
            ascent: full.ascent,
            descent: full.descent,
            y_offset: gpui::px(0.0),
            pill: None,
            is_atom: false,
            draw: super::Draw::Text(full),
        };
        let split = super::split_pieces_by_ranges(vec![piece], &[2..8, 8..13]);
        assert_eq!(split.len(), 2);
        let first = split[0].as_ref().unwrap();
        let second = split[1].as_ref().unwrap();
        assert_eq!(first[0].range, 2..8);
        assert_eq!(second[0].range, 8..13);
        assert!((first[0].width + second[0].width - full_w).abs() < gpui::px(0.5));
        assert!(left_ref.width() > gpui::px(0.0) && first[0].width > gpui::px(0.0));
    }

    #[test]
    fn closest_index_final_multibyte_cluster_uses_midpoint() {
        let mk_layout = |glyph_indices: &[(f32, usize)], width: f32, len: usize| gpui::LineLayout {
            font_size: px(16.0),
            width: px(width),
            ascent: px(12.0),
            descent: px(4.0),
            runs: vec![gpui::ShapedRun {
                font_id: gpui::FontId(0),
                glyphs: glyph_indices
                    .iter()
                    .enumerate()
                    .map(|(i, &(x, idx))| gpui::ShapedGlyph {
                        id: gpui::GlyphId(i as u32 + 1),
                        position: gpui::point(px(x), px(0.0)),
                        index: idx,
                        is_emoji: false,
                    })
                    .collect(),
            }],
            len,
        };
        let single = mk_layout(&[(0.0, 0)], 18.0, 4);
        assert_eq!(single.closest_index_for_x(px(4.0)), 0);
        assert_eq!(single.closest_index_for_x(px(12.0)), 4);
        assert_eq!(single.closest_index_for_x(px(20.0)), 4);

        let run = mk_layout(&[(0.0, 0), (8.0, 1)], 24.0, 4);
        assert_eq!(run.closest_index_for_x(px(12.0)), 1);
        assert_eq!(run.closest_index_for_x(px(15.0)), 1);
        assert_eq!(run.closest_index_for_x(px(17.0)), 4);
        assert_eq!(run.closest_index_for_x(px(25.0)), 4);
    }

    /// A footnote whose number changes is laid out again, though neither its text nor its place
    /// does; one whose number stays is not, whatever else becomes of the footnotes.
    #[cfg(feature = "shot")]
    #[test]
    fn a_layout_is_kept_for_as_long_as_its_footnotes_have_their_numbers() {
        use super::{Formulas, layout_read_only_at, shared_cache};
        use gpui::TextAlign;
        use marklore_core::Document;
        use marklore_core::edit::{Step, TextPath};
        use marklore_core::footnotes::FootnoteIndex;
        use std::rc::Rc;
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let style = crate::editor::state_tests::test_style();
            let mut path = TextPath::top(0);
            path.steps.push(Step::List(1, 0));
            let mut lay = |text: &str| {
                let doc = Document::open(text);
                let flat = doc.flat(&path).expect("the second item");
                assert_eq!(flat.atoms.len(), 1, "{text}");
                let index = FootnoteIndex::build(&doc);
                layout_read_only_at(
                    &flat, Some(&path), &style, px(300.0), &Formulas::default(), None, None, Some((&index, true)), &[],
                    TextAlign::Left, None, window, cx,
                )
            };
            shared_cache::clear();
            for key in [None, Some(7)] {
                shared_cache::force_key(key);
                let first = lay("- one\n- two^[b]\n- three^[c]\n");
                assert_eq!(first.links[0].1.dest, "#fn1");
                let second = lay("- one^[c]\n- two^[b]\n- three\n");
                assert_eq!(second.links[0].1.dest, "#fn2", "with the key {key:?}");
                assert!(Rc::ptr_eq(&second, &lay("- one^[d]\n- two^[b]\n- three^[c]\n")));
            }
            shared_cache::force_key(None);
        });
    }

    /// The box in place of a picture is laid out again when the interface changes its size.
    #[cfg(feature = "shot")]
    #[test]
    fn a_picture_that_cannot_be_shown_follows_the_interface_size() {
        use super::{Formulas, layout_read_only_at, shared_cache};
        use gpui::TextAlign;
        use std::rc::Rc;
        let settings = crate::settings::current();
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let style = crate::editor::state_tests::test_style();
            let mut lay = |inline: Inline, ui_size: u16| {
                let mut next = settings.clone();
                next.ui_size = ui_size;
                crate::settings::set(next);
                let flat = Flat::from_inlines(&[inline]);
                layout_read_only_at(
                    &flat, None, &style, px(600.0), &Formulas::default(), None, None, None, &[], TextAlign::Left, None, window, cx,
                )
            };
            let picture = || Inline::Raw { source: "![Map](https://example.com/map.png)".into() };
            let words = || Inline::Text { text: "Map".into(), marks: Default::default() };
            shared_cache::clear();
            for key in [None, Some(7)] {
                shared_cache::force_key(key);
                let small = lay(picture(), 14);
                assert!(Rc::ptr_eq(&small, &lay(picture(), 14)));
                let big = lay(picture(), 20);
                assert!(big.height > small.height, "{:?} after {:?} with the key {key:?}", big.height, small.height);
                assert!(Rc::ptr_eq(&lay(words(), 14), &lay(words(), 20)), "text has a size of its own");
            }
            shared_cache::force_key(None);
        });
        crate::settings::set(settings);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_layout_key_tells_the_languages_of_a_picture_apart() {
        use marklore_core::i18n::Lang;
        let style = crate::editor::state_tests::test_style();
        let flat = Flat::from_inlines(&[Inline::Raw { source: "![](https://example.com/map.png)".into() }]);
        let key = |img_ui| {
            super::layout_cache_key(
                &flat, &style, px(600.0), &None, true, 0, None, img_ui, 0, 0, &Default::default(), None, gpui::FontWeight::BOLD,
            )
        };
        assert_ne!(key(Some((14, Lang::Zh))), key(Some((14, Lang::En))));
        assert_ne!(key(Some((14, Lang::Zh))), key(Some((15, Lang::Zh))));
    }

    /// A line of code that does not wrap stays one line, however long.
    #[cfg(feature = "shot")]
    #[test]
    fn a_line_that_does_not_wrap_has_no_limit() {
        use super::{Formulas, UNWRAPPED_W, layout_read_only_at};
        use std::rc::Rc;
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let mut style = crate::editor::state_tests::test_style();
            style.size = px(20_000.0);
            let flat = Flat::from_inlines(&[Inline::Text { text: "word ".repeat(60), marks: Default::default() }]);
            let lay = layout_read_only_at(
                &flat, None, &style, UNWRAPPED_W, &Formulas::default(), None, Some(&Rc::new(Vec::new())), None, &[],
                gpui::TextAlign::Left, None, window, cx,
            );
            let wide = lay.lines.iter().flat_map(|l| &l.pieces).map(|p| p.width).fold(px(0.0), |a, b| a + b);
            assert!(wide > px(1_000_000.0), "{wide:?}");
            assert_eq!(lay.lines.len(), 1);
        });
    }

    /// The images of a table cell stand where the cell's text does, or where they are told to, in a
    /// preview as in Read: both take the one layout.
    #[cfg(feature = "shot")]
    #[test]
    fn a_preview_aligns_the_images_of_a_cell_as_reading_does() {
        use super::{Draw, Formulas, build, layout_read_only_at, shared_cache};
        use gpui::TextAlign;
        use marklore_core::edit::TextPath;
        use marklore_core::images::ImageAlign;
        use std::rc::Rc;
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let text = "| a |\n|:-:|\n| ![Map](https://example.com/map.png) |\n";
            let ed = crate::editor::state_tests::test_editor("Note.md".into(), text, cx);
            ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, window, cx));
            let (style, images, footnotes) = {
                let e = ed.read(cx);
                (e.style.clone(), e.image_context(0), e.footnotes.clone())
            };
            let path = TextPath { cell: Some((1, 0)), ..TextPath::top(0) };
            let flat = ed.read(cx).doc.flat(&path).expect("the cell");
            shared_cache::clear();
            for (own, expected) in [(None, 0.5), (Some(ImageAlign::Left), 0.0), (Some(ImageAlign::Right), 1.0)] {
                let read = build(&ed, &path, &style, TextAlign::Center, own, None, None, px(2000.0), window, cx);
                let shown = layout_read_only_at(
                    &flat, Some(&path), &style, px(2000.0), &Formulas::default(), Some(&images), None,
                    Some((&*footnotes, true)), &[], TextAlign::Center, own, window, cx,
                );
                assert!(Rc::ptr_eq(&read, &shown), "{own:?}");
                let image = shown.lines.iter().flat_map(|l| &l.pieces).find(|p| matches!(p.draw, Draw::Image(_)));
                let image = image.expect("the image");
                let free = f32::from(px(2000.0) - image.width);
                assert!(free > 0.0 && (f32::from(image.x) - free * expected).abs() < 0.5, "{own:?}: {:?}", image.x);
            }
        });
    }

    /// Read-only drawings take a layout from the cache only when it is the one they would make,
    /// also when their keys collide.
    #[cfg(feature = "shot")]
    #[test]
    fn read_only_layouts_share_only_what_is_the_same() {
        use super::{CodeSpan, Formulas, layout_read_only_at, shared_cache};
        use gpui::TextAlign;
        use std::rc::Rc;
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let style = crate::editor::state_tests::test_style();
            let mut lay = |text: &str, style: &TextStyle, width: f32, code: Option<&Rc<Vec<CodeSpan>>>, align| {
                let flat = Flat::from_inlines(&[Inline::Text { text: text.into(), marks: Default::default() }]);
                layout_read_only_at(
                    &flat, None, style, px(width), &Formulas::default(), None, code, None, &[], align, None, window, cx,
                )
            };
            shared_cache::clear();
            for key in [None, Some(7)] {
                shared_cache::force_key(key);
                let mut other = style.clone();
                other.color = hsla(0.5, 1.0, 0.5, 1.0);
                let red = Rc::new(vec![CodeSpan { range: 0..3, color: 0xff0000, bold: false, italic: false }]);
                let blue = Rc::new(vec![CodeSpan { range: 0..3, color: 0x0000ff, bold: false, italic: false }]);
                let plain = lay("One two", &style, 300.0, None, TextAlign::Left);
                assert!(Rc::ptr_eq(&plain, &lay("One two", &style, 300.0, None, TextAlign::Left)));
                let seen = [
                    plain,
                    lay("One six", &style, 300.0, None, TextAlign::Left),
                    lay("One two", &style, 200.0, None, TextAlign::Left),
                    lay("One two", &other, 300.0, None, TextAlign::Left),
                    lay("One two", &style, 300.0, None, TextAlign::Right),
                    lay("One two", &style, 300.0, Some(&red), TextAlign::Left),
                    lay("One two", &style, 300.0, Some(&blue), TextAlign::Left),
                ];
                for (i, a) in seen.iter().enumerate() {
                    assert!(seen[..i].iter().all(|b| !Rc::ptr_eq(a, b)), "layout {i} with the key {key:?}");
                }
            }
            shared_cache::force_key(None);
        });
    }
}
