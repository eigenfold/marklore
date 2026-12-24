//! Edit mode's split source pane (`editSplit`, `richEdit` off, and `richBlocked`),
//! matching Electron `src/app.js` (`richActive`, `sourcePaneShown`, `richTarget`),
//! `src/split-pane.js` (`#split` drag & arrow keys, 25%..=75%), and `src/layout.css`.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, BorderStyle, Bounds, ContentMask, Context, Corners, CursorStyle,
    DispatchPhase, Edges, Entity, EntityId, FocusHandle, HitboxBehavior, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, RenderOnce,
    StyleRefinement, Subscription, Task, WeakEntity, Window, canvas, div, fill, point, px, quad,
    size,
};
use marklore_core::edit::{ATOM, Caret, Flat, Step, TextPath};
use marklore_core::{Block, Document, Inline, RawKind};
use pulldown_cmark::{Event, LinkType, Parser, Tag};

use crate::editor::Editor;
use crate::modes::{Mode, slot_offsets};
use crate::settings::{SPLIT_DEFAULT, SPLIT_MAX, SPLIT_MIN};
use crate::shell::Shell;
use crate::shell_style::layout;
use crate::theme::Theme;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActivePane {
    #[default]
    Preview,
    Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneDecision {
    pub rich_active: bool,
    pub source_pane_shown: bool,
    pub blocked_toast: bool,
}

/// Mode/pane decision table matching Electron `src/app.js` (`richActive`,
/// `sourcePaneShown`) and `showRich`'s blocked fallback.
pub fn decide(
    mode: Mode,
    rich_edit: bool,
    edit_split: bool,
    rich_ok: bool,
    is_diff: bool,
) -> PaneDecision {
    let edit = !is_diff && mode == Mode::Edit;
    PaneDecision {
        rich_active: edit && rich_edit && rich_ok,
        source_pane_shown: edit && (edit_split || !rich_edit || !rich_ok),
        blocked_toast: edit && rich_edit && !rich_ok,
    }
}

/// Whether formatting toolbar, `Ctrl+B/I/K`, and image insertion target the
/// rich editor (`true`) or the source pane (`false`), matching Electron's `richTarget()`.
pub fn is_rich_target(decision: PaneDecision, last_pane: ActivePane) -> bool {
    decision.rich_active && (!decision.source_pane_shown || last_pane != ActivePane::Source)
}

pub fn clamp_split(pct: i32) -> u16 {
    pct.clamp(SPLIT_MIN as i32, SPLIT_MAX as i32) as u16
}

/// Pointer X inside `#panes` -> continuous split percentage clamped to `25.0..=75.0`
/// for smooth live divider dragging.
pub fn split_from_pointer_f32(x: f32, panes_left: f32, panes_width: f32) -> f32 {
    if !panes_width.is_finite() || panes_width <= 0.0 || !x.is_finite() || !panes_left.is_finite() {
        return SPLIT_DEFAULT as f32;
    }
    (((x - panes_left) / panes_width) * 100.0).clamp(SPLIT_MIN as f32, SPLIT_MAX as f32)
}

/// Pointer X inside `#panes` -> split percentage clamped to 25..=75, matching
/// Electron `src/split-pane.js` (`Math.round(((e.clientX - r.left) / r.width) * 100)`).
#[cfg_attr(not(test), allow(dead_code))]
pub fn split_from_pointer(x: f32, panes_left: f32, panes_width: f32) -> u16 {
    let pct = split_from_pointer_f32(x, panes_left, panes_width).round() as i32;
    clamp_split(pct)
}

pub fn step_split(current: u16, delta: i16) -> u16 {
    clamp_split(current as i32 + delta as i32)
}

/// Byte span in `text` for every top-level block of `doc`, guaranteed to lie on
/// valid UTF-8 char boundaries.
pub fn block_source_ranges(doc: &Document, text: &str) -> Vec<Range<usize>> {
    let n = doc.blocks.len();
    if n == 0 {
        return Vec::new();
    }
    if doc.editable() {
        let (saved, ranges) = doc.save_with_ranges();
        if saved == text {
            return ranges;
        }
    }
    let len = text.len();
    let slots = doc.slots();
    let use_slot_spans = slots
        .last()
        .is_some_and(|s| s.span.end + s.gap.len() == len);
    let offsets = if use_slot_spans {
        Vec::new()
    } else {
        slot_offsets(doc, len)
    };
    let mut starts = Vec::with_capacity(n);
    let mut last_start = 0usize;
    for b in 0..n {
        let s = doc.blocks[b]
            .origin
            .and_then(|k| {
                if use_slot_spans {
                    slots.get(k).map(|sl| sl.span.start)
                } else {
                    offsets.get(k).copied()
                }
            })
            .unwrap_or(last_start);
        let clamped = floor_char_boundary(text, s.min(len)).max(last_start);
        last_start = clamped;
        starts.push(clamped);
    }
    let mut out = Vec::with_capacity(n);
    for b in 0..n {
        let start = starts[b];
        let end = if b + 1 < n {
            starts[b + 1].max(start)
        } else {
            len.max(start)
        };
        out.push(start..end);
    }
    out
}

fn floor_char_boundary(s: &str, mut at: usize) -> usize {
    at = at.min(s.len());
    while at > 0 && !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn ceil_char_boundary(s: &str, mut at: usize) -> usize {
    at = at.min(s.len());
    while at < s.len() && !s.is_char_boundary(at) {
        at += 1;
    }
    at
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocatedBlockKind {
    Block,
    Formula,
    Image(usize),
    TableCell(usize, usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewLocation {
    Text {
        path: TextPath,
        range: Range<usize>,
    },
    Block {
        path: TextPath,
        kind: LocatedBlockKind,
    },
}

impl PreviewLocation {
    pub fn path(&self) -> &TextPath {
        match self {
            Self::Text { path, .. } | Self::Block { path, .. } => path,
        }
    }
}

pub const LOCATE_HOLD_MS: u64 = 1200;
pub const LOCATE_FADE_MS: u64 = 600;
pub const LOCATE_TOTAL_MS: u64 = LOCATE_HOLD_MS + LOCATE_FADE_MS;
const LOCATE_TOP_OFFSET: f32 = 32.0;
const LOCATE_MAX_SCROLL_TRIES: u8 = 5;
const LOCATE_TEXT_ALPHA: f32 = 0.24;
const LOCATE_BLOCK_FILL_ALPHA: f32 = 0.20;
const LOCATE_BLOCK_BORDER_ALPHA: f32 = 0.30;
const LOCATE_BLOCK_BORDER_W: f32 = 2.0;
const LOCATE_SCROLL_EPSILON: f32 = 2.0;

pub(crate) fn sort_button_hit_bounds(
    col_right: Pixels,
    header_top: Pixels,
    header_bottom: Pixels,
) -> Bounds<Pixels> {
    let right = col_right - px(crate::shell_style::space::INSET_HAIR);
    let w = px(crate::icons::COMPACT_BOX);
    let header_h = (header_bottom - header_top).max(px(0.0));
    let h = w.min(header_h);
    let top = header_top + (header_h - h) * 0.5;
    Bounds::new(point(right - w, top), size(w, h))
}

pub fn location_highlight_alpha(elapsed_ms: u64, reduce_motion: bool) -> f32 {
    if elapsed_ms >= LOCATE_TOTAL_MS {
        return 0.0;
    }
    if reduce_motion || elapsed_ms < LOCATE_HOLD_MS {
        return 1.0;
    }
    (1.0 - (elapsed_ms - LOCATE_HOLD_MS) as f32 / LOCATE_FADE_MS as f32).clamp(0.0, 1.0)
}

pub(crate) struct LocationHighlight {
    pub loc: PreviewLocation,
    pub started: Instant,
    pub scroll_tries: Cell<u8>,
    view: Rc<RefCell<Option<WeakEntity<LocationHighlightView>>>>,
    _task: Task<()>,
}

impl LocationHighlight {
    pub(crate) fn new(loc: PreviewLocation, scroll: bool, task: Task<()>) -> Self {
        Self {
            loc,
            started: Instant::now(),
            scroll_tries: Cell::new(if scroll { LOCATE_MAX_SCROLL_TRIES } else { 0 }),
            view: Rc::new(RefCell::new(None)),
            _task: task,
        }
    }

    fn overlay_id(&self) -> Option<EntityId> {
        self.view
            .borrow()
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .map(|e| e.entity_id())
    }
}

pub(crate) fn spawn_location_highlight_task(cx: &mut Context<Editor>) -> Task<()> {
    let reduce_motion = cx.reduce_motion();
    cx.spawn(async move |this, cx| {
        if !reduce_motion {
            cx.background_executor()
                .timer(Duration::from_millis(LOCATE_HOLD_MS))
                .await;
            let _ = cx.update(|cx| {
                let Some(ed) = this.upgrade() else { return };
                if let Some(view_id) = ed.read(cx).locate.as_ref().and_then(LocationHighlight::overlay_id) {
                    cx.notify(view_id);
                } else {
                    cx.notify(ed.entity_id());
                }
            });
            cx.background_executor()
                .timer(Duration::from_millis(LOCATE_FADE_MS))
                .await;
        } else {
            cx.background_executor()
                .timer(Duration::from_millis(LOCATE_TOTAL_MS))
                .await;
        }
        let _ = this.update(cx, |e, cx| {
            if e.locate.take().is_some() {
                cx.notify();
            }
        });
    })
}

#[derive(Clone, Debug)]
struct MappedLeaf {
    path: TextPath,
    glyphs: Vec<(Range<usize>, Range<usize>)>,
}

#[derive(Clone, Debug)]
struct MappedNonText {
    path: TextPath,
    kind: LocatedBlockKind,
    source_range: Range<usize>,
}

fn char_matches(g: char, c: char) -> bool {
    g == c || (c.is_whitespace() && g.is_whitespace())
}

fn push_cmark_event_glyphs(
    text: &str,
    event: Event<'_>,
    range: Range<usize>,
    atom_end: &mut usize,
    out: &mut Vec<(char, Range<usize>)>,
) {
    if range.start < *atom_end {
        return;
    }
    match event {
        Event::Text(value) | Event::Code(value) => {
            let raw = &text[range.clone()];
            if raw.starts_with('&') && raw.ends_with(';') && raw != value.as_ref() {
                out.extend(value.chars().map(|c| (c, range.clone())));
                return;
            }
            let start = range.start + raw.find(value.as_ref()).unwrap_or(0);
            let exact = text.get(start..start + value.len()) == Some(value.as_ref());
            let mut from = start;
            for c in value.chars() {
                let at = if exact {
                    let at = from;
                    from += c.len_utf8();
                    at..from
                } else if let Some(i) = text.get(from..range.end).and_then(|s| s.find(c)) {
                    let at = from + i;
                    from = at + c.len_utf8();
                    at..from
                } else {
                    range.clone()
                };
                out.push((c, at));
            }
        }
        Event::SoftBreak => out.push((' ', range)),
        Event::Start(
            Tag::Image { .. }
            | Tag::Link {
                link_type: LinkType::Autolink | LinkType::Email,
                ..
            },
        ) => {
            *atom_end = range.end;
            out.push((ATOM, range));
        }
        Event::HardBreak
        | Event::InlineMath(_)
        | Event::DisplayMath(_)
        | Event::FootnoteReference(_)
        | Event::InlineHtml(_) => out.push((ATOM, range)),
        _ => {}
    }
}

fn cmark_source_glyphs(text: &str) -> Vec<(char, Range<usize>)> {
    cmark_glyphs_and_quote_spans(text).0
}

fn cmark_glyphs_and_quote_spans(text: &str) -> (Vec<(char, Range<usize>)>, Vec<Range<usize>>) {
    let mut glyphs = Vec::new();
    let mut quote_spans = Vec::new();
    let mut atom_end = 0;
    let mut quote_depth = 0usize;
    for (event, range) in Parser::new_ext(text, marklore_core::read::options()).into_offset_iter() {
        match &event {
            Event::Start(Tag::BlockQuote(_)) => {
                if quote_depth == 0 {
                    let s = range.start.min(text.len());
                    let mut e = range.end.min(text.len());
                    while e > s && matches!(text.as_bytes()[e - 1], b'\n' | b'\r') {
                        e -= 1;
                    }
                    quote_spans.push(s..e);
                }
                quote_depth += 1;
            }
            Event::End(pulldown_cmark::TagEnd::BlockQuote(_)) => {
                quote_depth = quote_depth.saturating_sub(1);
            }
            _ => {}
        }
        push_cmark_event_glyphs(text, event, range, &mut atom_end, &mut glyphs);
    }
    (glyphs, quote_spans)
}

fn table_cell_glyphs(
    slice: &str,
    rows: usize,
    cols: usize,
) -> Vec<Vec<Vec<(char, Range<usize>)>>> {
    let mut out = vec![vec![Vec::new(); cols]; rows];
    let mut line_start = 0usize;
    let mut line_ix = 0usize;
    for raw_line in slice.split_inclusive('\n') {
        let line_len = raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if !line.trim().is_empty() && line_ix != 1 {
            let row_ix = if line_ix == 0 { 0 } else { line_ix - 1 };
            if row_ix < rows {
                for (c, span) in marklore_core::table::row_cell_byte_spans(line)
                    .into_iter()
                    .enumerate()
                    .take(cols)
                {
                    let raw_cell = &line[span.clone()];
                    let lead = raw_cell.len() - raw_cell.trim_start().len();
                    let trimmed = raw_cell.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let wrapped = format!("x {trimmed}");
                    let cell_base = line_start + span.start + lead;
                    let cell_end = line_start + span.end;
                    let glyphs: Vec<(char, Range<usize>)> = cmark_source_glyphs(&wrapped)
                        .into_iter()
                        .filter(|(_, r)| r.start >= 2)
                        .map(|(ch, r)| {
                            let s0 = (cell_base + r.start - 2).min(cell_end);
                            let s1 = (cell_base + r.end - 2).clamp(s0, cell_end);
                            (ch, s0..s1)
                        })
                        .collect();
                    out[row_ix][c] = glyphs;
                }
            }
        }
        line_start += line_len;
        line_ix += 1;
    }
    out
}

/// Computes source byte ranges for each `(row, col)` cell in a GFM pipe table slice
/// (row 0 = header, skipping the delimiter row 1 in line indexing) using the core
/// table parser's pipe rules.
fn table_cell_source_ranges(
    slice: &str,
    base: usize,
    rows: usize,
    cols: usize,
) -> Vec<(usize, usize, Range<usize>)> {
    let mut out = Vec::new();
    let mut line_start = 0usize;
    let mut line_ix = 0usize;
    for raw_line in slice.split_inclusive('\n') {
        let line_len = raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if !line.trim().is_empty() && line_ix != 1 {
            let row_ix = if line_ix == 0 { 0 } else { line_ix - 1 };
            if row_ix < rows {
                for (c, span) in marklore_core::table::row_cell_byte_spans(line)
                    .into_iter()
                    .enumerate()
                    .take(cols)
                {
                    out.push((
                        row_ix,
                        c,
                        base + line_start + span.start..base + line_start + span.end,
                    ));
                }
            }
        }
        line_start += line_len;
        line_ix += 1;
    }
    out
}

fn match_glyphs(
    flat_text: &str,
    glyphs: &[(char, Range<usize>)],
    base: usize,
    mut next: usize,
) -> (Vec<(Range<usize>, Range<usize>)>, usize) {
    let mut map = Vec::new();
    for (at, c) in flat_text.char_indices() {
        let matched = glyphs[next..]
            .iter()
            .take(24)
            .position(|(g, _)| char_matches(*g, c));
        if let Some(i) = matched {
            let range = &glyphs[next + i].1;
            map.push((at..at + c.len_utf8(), base + range.start..base + range.end));
            next += i + 1;
        }
    }
    (map, next)
}

fn find_details_parts(slice: &str, fold: &marklore_core::details::Fold) -> (Range<usize>, Range<usize>) {
    let lower = slice.to_ascii_lowercase();
    let sum_start = lower
        .find("<summary")
        .and_then(|k| slice.get(k..)?.find('>').map(|gt| k + gt + 1))
        .unwrap_or_else(|| floor_char_boundary(slice, fold.head.len()));
    let sum_start = floor_char_boundary(slice, sum_start);
    let sum_end = lower
        .get(sum_start..)
        .and_then(|s| s.find("</summary>"))
        .map(|k| sum_start + k)
        .unwrap_or(sum_start);
    let sum_end = floor_char_boundary(slice, sum_end);
    let body_start = slice
        .get(sum_end..)
        .and_then(|s| s.find('>'))
        .map(|gt| sum_end + gt + 1)
        .unwrap_or(sum_end);
    let body_start = floor_char_boundary(slice, body_start);
    let body_end = lower
        .rfind("</details>")
        .filter(|&k| k >= body_start)
        .unwrap_or(slice.len());
    let body_end = ceil_char_boundary(slice, body_end.max(body_start));
    (sum_start..sum_end, body_start..body_end)
}

#[derive(Clone, Debug)]
struct OffsetSpan {
    stripped: Range<usize>,
    orig: Range<usize>,
}

struct QuoteStripped {
    base: usize,
    text: String,
    spans: Vec<OffsetSpan>,
}

impl QuoteStripped {
    fn remap_pos_start(&self, pos: usize) -> usize {
        if self.spans.is_empty() {
            return self.base;
        }
        let idx = self.spans.partition_point(|s| s.stripped.end <= pos);
        if let Some(span) = self.spans.get(idx) {
            if pos <= span.stripped.start {
                span.orig.start
            } else if span.orig.len() == span.stripped.len() {
                span.orig.start + (pos - span.stripped.start)
            } else {
                span.orig.start
            }
        } else {
            self.spans.last().map_or(self.base, |s| s.orig.end)
        }
    }

    fn remap_pos_end(&self, pos: usize) -> usize {
        if pos == 0 {
            return self.remap_pos_start(0);
        }
        let probe = pos - 1;
        let idx = self.spans.partition_point(|s| s.stripped.end <= probe);
        if let Some(span) = self.spans.get(idx) {
            if probe < span.stripped.start {
                span.orig.start
            } else if span.orig.len() == span.stripped.len() {
                span.orig.start + (pos.min(span.stripped.end) - span.stripped.start)
            } else {
                span.orig.end
            }
        } else {
            self.spans.last().map_or(self.base, |s| s.orig.end)
        }
    }

    fn remap_range(&self, r: Range<usize>) -> Range<usize> {
        if r.start >= r.end {
            let p = self.remap_pos_start(r.start);
            p..p
        } else {
            let a = self.remap_pos_start(r.start);
            let b = self.remap_pos_end(r.end).max(a);
            a..b
        }
    }
}

/// Strips up to `col_indent` leading spaces on continuation lines (matching
/// `marklore_core::quote::strip_col_indent`) and one CommonMark blockquote prefix
/// layer (`<= 3` spaces, `>`, optional space/tab) while retaining exact source
/// byte ranges for every kept byte.
fn strip_quote_layer_with_offsets(slice: &str, col_indent: usize, base: usize) -> QuoteStripped {
    let mut text = String::with_capacity(slice.len());
    let mut spans = Vec::new();
    let bytes = slice.as_bytes();
    let mut pos = 0usize;
    let mut line_ix = 0usize;
    while pos < bytes.len() {
        let line_start = pos;
        let nl = slice[pos..].find('\n').map(|k| pos + k);
        let raw_end = nl.unwrap_or(bytes.len());
        let has_cr = raw_end > line_start && bytes[raw_end - 1] == b'\r';
        let body_end = if has_cr { raw_end - 1 } else { raw_end };
        let col_spaces = if line_ix > 0 && col_indent > 0 {
            slice[line_start..body_end]
                .bytes()
                .take(col_indent)
                .take_while(|&b| b == b' ')
                .count()
        } else {
            0
        };
        let after_col = line_start + col_spaces;
        let line = &slice[after_col..body_end];

        let indent = line.bytes().take_while(|&b| b == b' ').count();
        let mut kept_start = after_col;
        if indent <= 3 && line.as_bytes().get(indent) == Some(&b'>') {
            let after_gt = indent + 1;
            match line.as_bytes().get(after_gt).copied() {
                Some(b' ') => {
                    kept_start = after_col + after_gt + 1;
                }
                Some(b'\t') => {
                    let expand = 4 - (after_gt % 4);
                    if expand > 1 {
                        let s0 = text.len();
                        for _ in 1..expand {
                            text.push(' ');
                        }
                        let tab_abs = base + after_col + after_gt;
                        spans.push(OffsetSpan {
                            stripped: s0..text.len(),
                            orig: tab_abs..tab_abs + 1,
                        });
                    }
                    kept_start = after_col + after_gt + 1;
                }
                _ => {
                    kept_start = after_col + after_gt;
                }
            }
        }
        if kept_start < body_end {
            let s0 = text.len();
            text.push_str(&slice[kept_start..body_end]);
            spans.push(OffsetSpan {
                stripped: s0..text.len(),
                orig: base + kept_start..base + body_end,
            });
        }
        if let Some(nl_at) = nl {
            let s0 = text.len();
            text.push('\n');
            let eol_start = if has_cr { raw_end - 1 } else { nl_at };
            spans.push(OffsetSpan {
                stripped: s0..text.len(),
                orig: base + eol_start..base + nl_at + 1,
            });
            pos = nl_at + 1;
        } else {
            break;
        }
        line_ix += 1;
    }
    QuoteStripped { base, text, spans }
}

fn collect_quote_mappings(
    doc: &Document,
    children: &[Block],
    base_path: &TextPath,
    slice: &str,
    col_indent: usize,
    slice_offset: usize,
    leaves: &mut Vec<MappedLeaf>,
    non_text: &mut Vec<MappedNonText>,
) {
    let stripped = strip_quote_layer_with_offsets(slice, col_indent, slice_offset);
    let mut sub = Vec::new();
    for (i, b) in children.iter().enumerate() {
        let mut p = base_path.clone();
        p.steps.push(Step::Quote(i));
        sub.push((p, b));
    }
    let mut sub_leaves = Vec::new();
    let mut sub_non_text = Vec::new();
    collect_seq_children(
        doc,
        &sub,
        &stripped.text,
        0,
        &mut sub_leaves,
        &mut sub_non_text,
    );
    for mut leaf in sub_leaves {
        for (_, src_r) in &mut leaf.glyphs {
            *src_r = stripped.remap_range(src_r.clone());
        }
        leaves.push(leaf);
    }
    for mut nt in sub_non_text {
        nt.source_range = stripped.remap_range(nt.source_range);
        non_text.push(nt);
    }
}

fn collect_seq_children(
    doc: &Document,
    children: &[(TextPath, &Block)],
    slice: &str,
    slice_offset: usize,
    leaves: &mut Vec<MappedLeaf>,
    non_text: &mut Vec<MappedNonText>,
) {
    let (glyphs, quote_spans) = cmark_glyphs_and_quote_spans(slice);
    let mut glyph_next = 0usize;
    let mut src_cursor = 0usize;
    let mut quote_next = 0usize;
    collect_seq_children_in_slice(
        doc,
        children,
        slice,
        slice_offset,
        &glyphs,
        &quote_spans,
        &mut glyph_next,
        &mut src_cursor,
        &mut quote_next,
        leaves,
        non_text,
    );
}

#[allow(clippy::too_many_arguments)]
fn collect_seq_children_in_slice(
    doc: &Document,
    children: &[(TextPath, &Block)],
    slice: &str,
    slice_offset: usize,
    glyphs: &[(char, Range<usize>)],
    quote_spans: &[Range<usize>],
    glyph_next: &mut usize,
    src_cursor: &mut usize,
    quote_next: &mut usize,
    leaves: &mut Vec<MappedLeaf>,
    non_text: &mut Vec<MappedNonText>,
) {
    for (path, child) in children {
        match child {
            Block::Paragraph(_) | Block::Heading { .. } => {
                if let Some(flat) = doc.flat(path) {
                    let (map, advanced) = match_glyphs(&flat.text, glyphs, slice_offset, *glyph_next);
                    if let Some(last) = map.last() {
                        *src_cursor = (last.1.end.saturating_sub(slice_offset)).max(*src_cursor);
                    }
                    *glyph_next = advanced;
                    leaves.push(MappedLeaf {
                        path: path.clone(),
                        glyphs: map,
                    });
                }
            }
            Block::List { items, .. } => {
                let mut sub = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    for (c, b) in item.blocks.iter().enumerate() {
                        let mut p = path.clone();
                        p.steps.push(Step::List(i, c));
                        sub.push((p, b));
                    }
                }
                collect_seq_children_in_slice(
                    doc,
                    &sub,
                    slice,
                    slice_offset,
                    glyphs,
                    quote_spans,
                    glyph_next,
                    src_cursor,
                    quote_next,
                    leaves,
                    non_text,
                );
            }
            Block::Quote(qchildren) => {
                while *quote_next < quote_spans.len() && quote_spans[*quote_next].start < *src_cursor {
                    *quote_next += 1;
                }
                if let Some(span) = quote_spans.get(*quote_next).cloned() {
                    *quote_next += 1;
                    let line_start = slice[..span.start].rfind('\n').map_or(0, |k| k + 1);
                    let col_indent = span.start.saturating_sub(line_start);
                    collect_quote_mappings(
                        doc,
                        qchildren,
                        path,
                        &slice[span.start..span.end],
                        col_indent,
                        slice_offset + span.start,
                        leaves,
                        non_text,
                    );
                    *src_cursor = span.end.max(*src_cursor);
                } else {
                    let sub_start = floor_char_boundary(slice, *src_cursor);
                    let sub_slice = &slice[sub_start..];
                    collect_quote_mappings(
                        doc,
                        qchildren,
                        path,
                        sub_slice,
                        0,
                        slice_offset + sub_start,
                        leaves,
                        non_text,
                    );
                    if let Some(last_end) = leaves.last().and_then(|l| l.glyphs.last()).map(|g| g.1.end) {
                        *src_cursor = floor_char_boundary(slice, last_end.saturating_sub(slice_offset).max(*src_cursor));
                    }
                }
                while *glyph_next < glyphs.len() && glyphs[*glyph_next].1.start < *src_cursor {
                    *glyph_next += 1;
                }
            }
            Block::Details { fold, children: dchildren } => {
                let cur = floor_char_boundary(slice, *src_cursor);
                let lower = slice[cur..].to_ascii_lowercase();
                if let Some(rel) = lower.find("<details") {
                    let start = floor_char_boundary(slice, cur + rel);
                    let end = lower[rel..]
                        .find("</details>")
                        .map(|k| ceil_char_boundary(slice, start + k + "</details>".len()))
                        .unwrap_or(slice.len());
                    collect_block_mappings(
                        doc,
                        child,
                        path,
                        &slice[start..end],
                        slice_offset + start,
                        leaves,
                        non_text,
                    );
                    *src_cursor = end;
                    while *glyph_next < glyphs.len() && glyphs[*glyph_next].1.start < *src_cursor {
                        *glyph_next += 1;
                    }
                } else {
                    let _ = (fold, dchildren);
                }
            }
            Block::Columns(cols) => {
                for (c, col) in cols.iter().enumerate() {
                    for (i, ch) in col.blocks.iter().enumerate() {
                        let mut p = path.clone();
                        p.steps.push(Step::Column(c, i));
                        collect_block_mappings(doc, ch, &p, "", slice_offset, leaves, non_text);
                    }
                }
            }
            Block::MathDisplay { tex } => {
                let cur = floor_char_boundary(slice, *src_cursor);
                let needle = tex.lines().next().unwrap_or(tex).trim();
                let at = slice[cur..]
                    .find(needle)
                    .map(|k| cur + k)
                    .unwrap_or(cur);
                let end = ceil_char_boundary(slice, (at + tex.len().max(2)).min(slice.len()));
                non_text.push(MappedNonText {
                    path: path.clone(),
                    kind: LocatedBlockKind::Formula,
                    source_range: slice_offset + at..slice_offset + end,
                });
                *src_cursor = end;
                while *glyph_next < glyphs.len() && glyphs[*glyph_next].1.start < *src_cursor {
                    *glyph_next += 1;
                }
            }
            Block::Raw { source, .. } => {
                let cur = floor_char_boundary(slice, *src_cursor);
                let at = slice[cur..]
                    .find(source.as_str())
                    .or_else(|| slice[cur..].find(source.trim_end()))
                    .or_else(|| slice[cur..].find(source.trim()))
                    .map(|k| cur + k)
                    .unwrap_or(cur);
                let end = ceil_char_boundary(slice, (at + source.len()).min(slice.len()));
                collect_block_mappings(
                    doc,
                    child,
                    path,
                    &slice[at..end],
                    slice_offset + at,
                    leaves,
                    non_text,
                );
                *src_cursor = end;
                while *glyph_next < glyphs.len() && glyphs[*glyph_next].1.start < *src_cursor {
                    *glyph_next += 1;
                }
            }
        }
    }
}

fn collect_block_mappings(
    doc: &Document,
    block: &Block,
    base_path: &TextPath,
    slice: &str,
    slice_offset: usize,
    leaves: &mut Vec<MappedLeaf>,
    non_text: &mut Vec<MappedNonText>,
) {
    match block {
        Block::Paragraph(_) | Block::Heading { .. } => {
            if let Some(flat) = doc.flat(base_path) {
                let glyphs = cmark_source_glyphs(slice);
                let (map, _) = match_glyphs(&flat.text, &glyphs, slice_offset, 0);
                leaves.push(MappedLeaf {
                    path: base_path.clone(),
                    glyphs: map,
                });
            }
        }
        Block::List { items, .. } => {
            let mut sub = Vec::new();
            for (i, item) in items.iter().enumerate() {
                for (c, b) in item.blocks.iter().enumerate() {
                    let mut p = base_path.clone();
                    p.steps.push(Step::List(i, c));
                    sub.push((p, b));
                }
            }
            collect_seq_children(doc, &sub, slice, slice_offset, leaves, non_text);
        }
        Block::Quote(children) => {
            let (_, quote_spans) = cmark_glyphs_and_quote_spans(slice);
            if let Some(span) = quote_spans.into_iter().next() {
                let line_start = slice[..span.start].rfind('\n').map_or(0, |k| k + 1);
                let col_indent = span.start.saturating_sub(line_start);
                collect_quote_mappings(
                    doc,
                    children,
                    base_path,
                    &slice[span.start..span.end],
                    col_indent,
                    slice_offset + span.start,
                    leaves,
                    non_text,
                );
            } else {
                collect_quote_mappings(doc, children, base_path, slice, 0, slice_offset, leaves, non_text);
            }
        }
        Block::Details { fold, children } => {
            let (sum_r, body_r) = find_details_parts(slice, fold);
            if let Some(sum_block) = children.first() {
                let mut p = base_path.clone();
                p.steps.push(Step::Details(0));
                collect_block_mappings(
                    doc,
                    sum_block,
                    &p,
                    &slice[sum_r.clone()],
                    slice_offset + sum_r.start,
                    leaves,
                    non_text,
                );
            }
            if children.len() > 1 {
                let mut sub = Vec::new();
                for (i, b) in children.iter().enumerate().skip(1) {
                    let mut p = base_path.clone();
                    p.steps.push(Step::Details(i));
                    sub.push((p, b));
                }
                collect_seq_children(
                    doc,
                    &sub,
                    &slice[body_r.clone()],
                    slice_offset + body_r.start,
                    leaves,
                    non_text,
                );
            }
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = base_path.clone();
                    p.steps.push(Step::Column(c, i));
                    collect_block_mappings(doc, child, &p, "", slice_offset, leaves, non_text);
                }
            }
        }
        Block::MathDisplay { .. } => {
            non_text.push(MappedNonText {
                path: base_path.clone(),
                kind: LocatedBlockKind::Formula,
                source_range: slice_offset..slice_offset + slice.len(),
            });
        }
        Block::Raw { kind, .. } => {
            if *kind == RawKind::Table
                && let Some((rows, cols)) = doc.table_cells(base_path)
            {
                let cells = table_cell_glyphs(slice, rows, cols);
                for r in 0..rows {
                    for c in 0..cols {
                        let cell_path = TextPath {
                            cell: Some((r, c)),
                            ..base_path.clone()
                        };
                        if let (Some(flat), Some(cell_glyphs)) =
                            (doc.flat(&cell_path), cells.get(r).and_then(|row| row.get(c)))
                        {
                            let (map, _) = match_glyphs(&flat.text, cell_glyphs, slice_offset, 0);
                            leaves.push(MappedLeaf {
                                path: cell_path,
                                glyphs: map,
                            });
                        }
                    }
                }
                for (r, c, sr) in table_cell_source_ranges(slice, slice_offset, rows, cols) {
                    non_text.push(MappedNonText {
                        path: TextPath {
                            cell: Some((r, c)),
                            ..base_path.clone()
                        },
                        kind: LocatedBlockKind::TableCell(r, c),
                        source_range: sr,
                    });
                }
                non_text.push(MappedNonText {
                    path: base_path.clone(),
                    kind: LocatedBlockKind::Block,
                    source_range: slice_offset..slice_offset + slice.len(),
                });
                return;
            }
            if *kind == RawKind::Code
                && let Some((_, char_spans)) = marklore_core::codeblock::body_char_spans(slice)
            {
                let glyphs: Vec<(Range<usize>, Range<usize>)> = char_spans
                    .into_iter()
                    .map(|(body_r, src_r)| (body_r, slice_offset + src_r.start..slice_offset + src_r.end))
                    .collect();
                leaves.push(MappedLeaf {
                    path: base_path.clone(),
                    glyphs,
                });
            }
            non_text.push(MappedNonText {
                path: base_path.clone(),
                kind: LocatedBlockKind::Block,
                source_range: slice_offset..slice_offset + slice.len(),
            });
        }
    }
}

fn is_image_atom(inline: &Inline) -> bool {
    matches!(inline, Inline::Raw { source } if marklore_core::images::is_image_raw(source))
}

fn inline_image_index_at(flat: &Flat, atom_at: usize) -> Option<usize> {
    let idx = flat.atom_index(atom_at)?;
    if !flat.atoms.get(idx).is_some_and(is_image_atom) {
        return None;
    }
    let img_ix = flat.atoms[..idx]
        .iter()
        .filter(|a| is_image_atom(a))
        .count();
    Some(img_ix)
}

/// Maps a source byte range in `source_text` to a preview location using
/// precomputed `ranges` (exact text range inside a block/list/table
/// cell/code/details, or a block-level target).
pub fn source_range_to_preview_location_with_ranges(
    doc: &Document,
    source_text: &str,
    ranges: &[Range<usize>],
    src_range: Range<usize>,
) -> Option<PreviewLocation> {
    if ranges.is_empty() || doc.blocks.is_empty() {
        return None;
    }
    let start = floor_char_boundary(source_text, src_range.start);
    let end = ceil_char_boundary(source_text, src_range.end.max(start));
    let block_ix = ranges
        .partition_point(|r| r.start <= start)
        .saturating_sub(1)
        .min(doc.blocks.len() - 1);
    let raw_range = &ranges[block_ix];
    let r0 = floor_char_boundary(source_text, raw_range.start);
    let r1 = ceil_char_boundary(source_text, raw_range.end.max(r0));
    let block_range = r0..r1;
    let block = &doc.blocks[block_ix].block;
    let mut leaves = Vec::new();
    let mut non_text = Vec::new();
    collect_block_mappings(
        doc,
        block,
        &TextPath::top(block_ix),
        &source_text[block_range.clone()],
        block_range.start,
        &mut leaves,
        &mut non_text,
    );

    let probe = if start < end {
        start..end
    } else {
        start..(start + 1).min(source_text.len())
    };

    for leaf in &leaves {
        let mut covered = leaf
            .glyphs
            .iter()
            .filter(|(_, s)| s.start < probe.end && probe.start < s.end);
        if let Some((first, _)) = covered.next() {
            let last = covered.next_back().map_or(first.clone(), |(f, _)| f.clone());
            let flat_range = first.start..last.end;
            if flat_range.len() == ATOM.len_utf8()
                && let Some(flat) = doc.flat(&leaf.path)
                && let Some(img_ix) = inline_image_index_at(&flat, flat_range.start)
            {
                return Some(PreviewLocation::Block {
                    path: leaf.path.clone(),
                    kind: LocatedBlockKind::Image(img_ix),
                });
            }
            return Some(PreviewLocation::Text {
                path: leaf.path.clone(),
                range: flat_range,
            });
        }
    }

    let mut best_nt: Option<&MappedNonText> = None;
    for nt in &non_text {
        if nt.source_range.start <= start && start <= nt.source_range.end {
            let span = nt.source_range.len();
            if best_nt.is_none_or(|b| span < b.source_range.len()) {
                best_nt = Some(nt);
            }
        }
    }
    if let Some(nt) = best_nt {
        return Some(PreviewLocation::Block {
            path: nt.path.clone(),
            kind: nt.kind,
        });
    }

    // Caret/word on markdown syntax or line end: snap to nearest glyph in the block.
    let mut nearest: Option<(&TextPath, &Range<usize>, usize)> = None;
    for leaf in &leaves {
        for (f, s) in &leaf.glyphs {
            let dist = if start < s.start {
                s.start - start
            } else if start > s.end {
                start - s.end
            } else {
                0
            };
            if nearest.is_none_or(|(_, _, best_d)| dist < best_d) {
                nearest = Some((&leaf.path, f, dist));
            }
        }
    }
    if let Some((path, f, _)) = nearest {
        if f.len() == ATOM.len_utf8()
            && let Some(flat) = doc.flat(path)
            && let Some(img_ix) = inline_image_index_at(&flat, f.start)
        {
            return Some(PreviewLocation::Block {
                path: path.clone(),
                kind: LocatedBlockKind::Image(img_ix),
            });
        }
        return Some(PreviewLocation::Text {
            path: path.clone(),
            range: f.clone(),
        });
    }

    Some(PreviewLocation::Block {
        path: TextPath::top(block_ix),
        kind: LocatedBlockKind::Block,
    })
}

/// Maps a preview `(path, flat_range)` back to a byte range in `source_text`
/// using precomputed `ranges`.
pub fn preview_path_range_to_source_range_with_ranges(
    doc: &Document,
    source_text: &str,
    ranges: &[Range<usize>],
    path: &TextPath,
    flat_range: Range<usize>,
) -> Option<Range<usize>> {
    map_to_source(doc, source_text, ranges, path, flat_range).map(|(range, _)| range)
}

/// Where a caret of the editing view stands in `source_text`. A text without
/// glyphs (an empty item or quote line) or one the mapping does not know (in a
/// column) is found by writing the note with a mark at the caret; `None` where
/// that finds no place of its own, and for a picture, a table cell or a formula.
pub fn caret_source_offset(doc: &Document, source_text: &str, ranges: &[Range<usize>], caret: &Caret) -> Option<usize> {
    const MARK: char = '\u{E000}';
    let (range, by_glyph) = map_to_source(doc, source_text, ranges, &caret.path, caret.at..caret.at)?;
    let plain = caret.path.steps.is_empty() && matches!(doc.blocks[caret.path.block].block, Block::Paragraph(_));
    if by_glyph || (plain && range.is_empty()) {
        return Some(range.start);
    }
    if !range.is_empty() {
        return None;
    }
    let mut marked = doc.clone();
    marked.insert_text(caret, MARK.encode_utf8(&mut [0; 4]));
    let saved = marked.save();
    let (before, after) = saved.split_once(MARK)?;
    let head = source_text.strip_suffix(after)?;
    // The mark may change the blank lines above it; an empty paragraph the note
    // is written without has other marks or another line end before it.
    if !before.split_whitespace().eq(head.split_whitespace()) || before.ends_with('\n') != head.ends_with('\n') {
        return None;
    }
    let rest = source_text[head.len()..].lines().next().unwrap_or("");
    Some(head.len() + if rest.trim().is_empty() { rest.len() } else { 0 })
}

/// The source range of `flat_range` in the text at `path`, and whether its
/// glyphs gave it: else the range of what stands there, or the block's start.
fn map_to_source(
    doc: &Document,
    source_text: &str,
    ranges: &[Range<usize>],
    path: &TextPath,
    flat_range: Range<usize>,
) -> Option<(Range<usize>, bool)> {
    let raw_range = ranges.get(path.block)?;
    let r0 = floor_char_boundary(source_text, raw_range.start);
    let r1 = ceil_char_boundary(source_text, raw_range.end.max(r0));
    let block_range = r0..r1;
    let block = &doc.blocks.get(path.block)?.block;
    let mut leaves = Vec::new();
    let mut non_text = Vec::new();
    collect_block_mappings(
        doc,
        block,
        &TextPath::top(path.block),
        &source_text[block_range.clone()],
        block_range.start,
        &mut leaves,
        &mut non_text,
    );
    if let Some(leaf) = leaves.iter().find(|l| &l.path == path) {
        if flat_range.start < flat_range.end {
            let mut covered = leaf
                .glyphs
                .iter()
                .filter(|(f, _)| f.start < flat_range.end && flat_range.start < f.end);
            if let Some((_, first_s)) = covered.next() {
                let last_s = covered.next_back().map_or(first_s.clone(), |(_, s)| s.clone());
                return Some((first_s.start..last_s.end, true));
            }
        }
        if let Some((_, s)) = leaf.glyphs.iter().find(|(f, _)| f.start >= flat_range.start) {
            return Some((s.start..s.start, true));
        }
        if let Some((_, s)) = leaf.glyphs.last() {
            return Some((s.end..s.end, true));
        }
    }
    if let Some(nt) = non_text.iter().find(|n| &n.path == path) {
        return Some((nt.source_range.clone(), false));
    }
    Some((block_range.start..block_range.start, false))
}

fn trimmed_source_span(source_text: &str, r: Range<usize>) -> Range<usize> {
    let r0 = floor_char_boundary(source_text, r.start);
    let r1 = ceil_char_boundary(source_text, r.end.max(r0));
    let slice = &source_text[r0..r1];
    let lead = slice.len() - slice.trim_start().len();
    let trail = slice.len() - slice.trim_end().len();
    let a = (r0 + lead).min(r1);
    let b = r1.saturating_sub(trail).max(a);
    a..b
}

fn preview_dblclick_excluded(ed: &Editor, pos: Point<Pixels>, cx: &App) -> bool {
    if ed.modal_dialog.is_some()
        || ed.backlinks.repair_dialog.is_some()
        || ed.diagram_viewer.is_some()
        || ed.find_bar_bounds().is_some_and(|b| b.contains(&pos))
        || ed.link_box_bounds().is_some_and(|b| b.contains(&pos))
        || ed.link_picker_bounds().is_some_and(|b| b.contains(&pos))
        || ed.backlinks.card_bounds().is_some_and(|b| b.contains(&pos))
        || ed.preview_bounds(cx).is_some_and(|b| b.contains(&pos))
        || ed.bubble_bounds().is_some_and(|b| b.contains(&pos))
        || ed.color_picker_bounds().is_some_and(|b| b.contains(&pos))
        || ed.prop_edit_bounds().is_some_and(|b| b.contains(&pos))
        || ed.breadcrumb.menu_bounds.get().is_some_and(|b| b.contains(&pos))
        || ed.math_pop_bounds().is_some_and(|b| b.contains(&pos))
        || ed.ctx_menu_bounds().is_some_and(|b| b.contains(&pos))
        || ed.breadcrumb_anchor_contains(pos)
    {
        return true;
    }
    if ed.backlinks.badge_hits.borrow().values().any(|b| b.contains(&pos)) {
        return true;
    }
    if ed.task_hits.borrow().iter().any(|(_, _, b)| b.contains(&pos))
        || ed.fold_hits.borrow().iter().any(|(_, b)| b.contains(&pos))
    {
        return true;
    }
    {
        let prop = ed.prop_card.hits.borrow();
        let prop_btns = [
            prop.title,
            prop.summary,
            prop.more,
            prop.add,
            prop.source,
            prop.source_done,
        ];
        if prop_btns.into_iter().flatten().any(|b| b.contains(&pos))
            || prop
                .rows
                .iter()
                .any(|(_, vb, db)| vb.contains(&pos) || db.contains(&pos))
        {
            return true;
        }
    }
    // Sort buttons and links only where shown (a table scrolled sideways).
    let on_head = ed.table_hits.cell_at(pos).filter(|(_, row, _)| *row == 0).map(|(table, ..)| table);
    for (table, boxes) in ed.table_hits.tables() {
        if boxes.rows.len() > 1
            && let Some(head) = boxes.rows.first()
            && on_head.as_ref() == Some(&table)
        {
            let mut right = head.left();
            for &w in &boxes.cols {
                right += w;
                if sort_button_hit_bounds(right, head.top(), head.bottom()).contains(&pos) {
                    return true;
                }
            }
        }
    }
    for (path, (bounds, lay)) in ed.painted_for(pos) {
        if matches!(path.steps.last(), Some(Step::Details(0))) {
            let expanded = Bounds::new(
                point(bounds.left() - px(crate::detailsedit::DETAILS_INSET), bounds.top()),
                size(bounds.size.width + px(crate::detailsedit::DETAILS_INSET), bounds.size.height),
            );
            if expanded.contains(&pos) {
                return true;
            }
        }
        if bounds.contains(&pos) && lay.link_at(pos - bounds.origin).is_some() {
            return true;
        }
    }
    false
}

fn fallback_block_at_point(
    laid_out: Range<usize>,
    ranges: &[Range<usize>],
    pos: Point<Pixels>,
    mut bounds_of: impl FnMut(usize) -> Option<Bounds<Pixels>>,
    mut item_to_block: impl FnMut(usize) -> Option<usize>,
) -> Option<Range<usize>> {
    for ix in laid_out {
        let Some(bounds) = bounds_of(ix) else {
            continue;
        };
        if bounds.top() > pos.y {
            break;
        }
        if bounds.contains(&pos) {
            let block = item_to_block(ix)?;
            let r = ranges.get(block)?;
            return Some(r.start..r.start);
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewPanePressAction {
    Ignore,
    DropStale,
    HandleFresh,
}

pub(crate) fn preview_pane_press_action(
    has_modal: bool,
    preview_stale: bool,
    on_overlay: bool,
    is_left: bool,
) -> PreviewPanePressAction {
    if has_modal {
        PreviewPanePressAction::Ignore
    } else if preview_stale && !on_overlay {
        PreviewPanePressAction::DropStale
    } else if is_left {
        PreviewPanePressAction::HandleFresh
    } else {
        PreviewPanePressAction::Ignore
    }
}

/// Maps a pointer position in the preview pane to a byte range in `source_text`,
/// using precomputed `ranges`, matching Electron `src/app.js` `#content dblclick`
/// exclusions and selection rules.
pub fn preview_point_to_source_range_with_ranges(
    ed: &Editor,
    source_text: &str,
    ranges: &[Range<usize>],
    pos: Point<Pixels>,
    word_select: bool,
    cx: &App,
) -> Option<Range<usize>> {
    if ed.preview_paint_is_stale() || preview_dblclick_excluded(ed, pos, cx) {
        return None;
    }
    if ranges.is_empty() {
        return None;
    }
    for (path, (bounds, lay)) in ed.painted_for(pos).filter(|(_, (b, _))| b.contains(&pos)) {
        let local = pos - bounds.origin;
        let clamped_y = local
            .y
            .max(px(0.0))
            .min((bounds.size.height - px(1.0)).max(px(0.0)));
        let local_pt = point(local.x.max(px(0.0)), clamped_y);
        let Some(flat) = ed.doc.flat(path) else {
            let r = ranges.get(path.block)?;
            return Some(r.start..r.start);
        };
        let span = if let Some(f_at) = lay.formula_at(local_pt) {
            f_at..f_at + ATOM.len_utf8()
        } else {
            let flat_at = lay.index_for(local_pt);
            if word_select && !flat.text.is_empty() {
                let w = crate::words::word_at(&flat.text, flat_at);
                if w.start < w.end { w } else { flat_at..flat_at }
            } else {
                flat_at..flat_at
            }
        };
        return preview_path_range_to_source_range_with_ranges(
            &ed.doc,
            source_text,
            ranges,
            path,
            span,
        );
    }
    for (path, bounds) in ed.math_edit.hits.borrow().iter() {
        if bounds.contains(&pos)
            && let Some(r) = ranges.get(path.block)
        {
            return Some(trimmed_source_span(source_text, r.clone()));
        }
    }
    if let Some((table_path, row, col)) = ed.table_hits.cell_at(pos)
        && let Some(r) = ranges.get(table_path.block)
        && let Some((rows, cols)) = ed.doc.table_cells(&table_path)
    {
        let r0 = floor_char_boundary(source_text, r.start);
        let r1 = ceil_char_boundary(source_text, r.end.max(r0));
        let block_src = &source_text[r0..r1];
        if let Some((_, _, sr)) = table_cell_source_ranges(block_src, r0, rows, cols)
            .into_iter()
            .find(|(rr, cc, _)| *rr == row && *cc == col)
        {
            return Some(trimmed_source_span(source_text, sr));
        }
        return Some(trimmed_source_span(source_text, r0..r1));
    }
    for hit in ed.shown_images() {
        if hit.bounds.contains(&pos)
            && let Some(r) = ranges.get(hit.block)
        {
            return Some(trimmed_source_span(source_text, r.clone()));
        }
    }
    if let Some(entry_range) = ed.index_entry_source_range_at(pos, source_text) {
        return Some(entry_range);
    }
    fallback_block_at_point(
        ed.list.laid_out_item_range(),
        ranges,
        pos,
        |ix| ed.list.bounds_for_item(ix),
        |ix| ed.list_item_to_block(ix),
    )
}

fn location_rects(ed: &Editor, loc: &PreviewLocation) -> Vec<(Bounds<Pixels>, bool)> {
    match loc {
        PreviewLocation::Text { path, range } => {
            let Some((bounds, lay)) = ed.painted.get(path) else {
                return Vec::new();
            };
            let len = lay.len();
            if len == 0 {
                return vec![(*bounds, false)];
            }
            let a = range.start.min(len);
            let b = range.end.min(len);
            let rects = if a < b {
                lay.rects(a..b)
            } else {
                let c = lay.caret_rect(a, false);
                vec![c]
            };
            rects
                .into_iter()
                .map(|r| (Bounds::new(bounds.origin + r.origin, r.size), false))
                .collect()
        }
        PreviewLocation::Block { path, kind } => {
            let item_bounds = || ed.block_to_list_item(path.block).and_then(|ix| ed.list.bounds_for_item(ix));
            let rect = match *kind {
                LocatedBlockKind::Formula => ed
                    .math_edit
                    .hits
                    .borrow()
                    .iter()
                    .find(|(p, _)| p == path)
                    .map(|(_, b)| *b)
                    .or_else(item_bounds),
                LocatedBlockKind::Image(img_ix) => ed
                    .shown_images()
                    .into_iter()
                    .find(|s| s.block == path.block && s.steps == path.steps && s.index == img_ix)
                    .map(|s| s.bounds)
                    .or_else(item_bounds),
                LocatedBlockKind::TableCell(row, col) => ed
                    .table_hits
                    .tables()
                    .into_iter()
                    .find(|(p, _)| p.block == path.block && p.steps == path.steps)
                    .and_then(|(_, boxes)| {
                        let shown_row = boxes.shown_row(row);
                        let rb = boxes.rows.get(shown_row)?;
                        let &w = boxes.cols.get(col)?;
                        let left: Pixels = boxes.cols.iter().take(col).copied().fold(rb.left(), |a, cw| a + cw);
                        Some(Bounds::new(point(left, rb.top()), size(w, rb.size.height)))
                    })
                    .or_else(item_bounds),
                LocatedBlockKind::Block => item_bounds().map(|b| {
                    let col_w = crate::settings::current().column_width_px(f32::from(ed.style.size));
                    let space_above = ed.places.get(path.block).map_or(0.0, |p| p.space_above)
                        + if path.block == 0 {
                            f32::from(ed.note_top_inset)
                        } else {
                            0.0
                        };
                    let top = (b.top() + px(space_above)).min(b.bottom());
                    let w = f32::from(b.size.width).min(col_w);
                    let left = b.left() + px(((f32::from(b.size.width) - w) * 0.5).max(0.0));
                    Bounds::new(point(left, top), size(px(w), (b.bottom() - top).max(px(1.0))))
                }),
            };
            rect.into_iter().map(|b| (b, true)).collect()
        }
    }
}

pub(crate) fn paint_location_highlight(ed_entity: &Entity<Editor>, window: &mut Window, cx: &mut App) {
    let (view, rects, scroll_tries, elapsed_ms) = {
        let ed = ed_entity.read(cx);
        let Some(locate) = ed.locate.as_ref() else {
            return;
        };
        let view = ed.list.viewport_bounds();
        let rects = location_rects(ed, &locate.loc);
        let elapsed_ms = locate.started.elapsed().as_millis() as u64;
        (view, rects, locate.scroll_tries.get(), elapsed_ms)
    };
    if scroll_tries > 0 && view.size.height > px(0.0) {
        if let Some((first_rect, _)) = rects.first() {
            let desired_y = view.top() + px(LOCATE_TOP_OFFSET);
            let delta = first_rect.top() - desired_y;
            let top = ed_entity.read(cx).list.logical_scroll_top();
            let at_top = top.item_ix == 0 && top.offset_in_item <= px(0.0);
            let at_bottom = {
                let ed = ed_entity.read(cx);
                ed.list
                    .item_count()
                    .checked_sub(1)
                    .and_then(|last| ed.list.bounds_for_item(last))
                    .is_some_and(|b| b.bottom() <= view.bottom() + px(1.0))
            };
            let clamped = (at_top && delta < px(0.0)) || (at_bottom && delta > px(0.0));
            if f32::from(delta).abs() > LOCATE_SCROLL_EPSILON && !clamped {
                ed_entity.update(cx, |e, _| {
                    e.list.scroll_by(delta);
                    if let Some(l) = e.locate.as_mut() {
                        l.scroll_tries.set(l.scroll_tries.get().saturating_sub(1));
                    }
                });
                window.refresh();
                window.request_animation_frame();
                return;
            } else if let Some(l) = ed_entity.read(cx).locate.as_ref() {
                l.scroll_tries.set(0);
            }
        }
    }
    let reduce = cx.reduce_motion();
    let alpha = location_highlight_alpha(elapsed_ms, reduce);
    if alpha <= 0.0 {
        let ed_clear = ed_entity.clone();
        window.defer(cx, move |_, cx| {
            ed_clear.update(cx, |e, cx| {
                if e.locate.take().is_some() {
                    cx.notify();
                }
            });
        });
        return;
    }
    let p = crate::theme::palette();
    window.with_content_mask(Some(ContentMask { bounds: view }), |window| {
        for (rect, is_block) in rects {
            if is_block {
                window.paint_quad(quad(
                    rect,
                    Corners::all(px(crate::shell_style::radius::SM)),
                    p.accent.opacity(LOCATE_BLOCK_FILL_ALPHA * alpha),
                    Edges::all(px(LOCATE_BLOCK_BORDER_W)),
                    p.accent.opacity(LOCATE_BLOCK_BORDER_ALPHA * alpha),
                    BorderStyle::Solid,
                ));
            } else {
                window.paint_quad(fill(rect, p.accent.opacity(LOCATE_TEXT_ALPHA * alpha)));
            }
        }
    });
    if !reduce && elapsed_ms >= LOCATE_HOLD_MS {
        window.request_animation_frame();
    }
}

#[derive(Clone)]
struct LocationHighlightProps {
    editor: Entity<Editor>,
    started: Instant,
    theme: Theme,
}

impl PartialEq for LocationHighlightProps {
    fn eq(&self, other: &Self) -> bool {
        self.editor.entity_id() == other.editor.entity_id()
            && self.started == other.started
            && self.theme == other.theme
    }
}

struct LocationHighlightView {
    props: Rc<RefCell<LocationHighlightProps>>,
}

impl LocationHighlightView {
    fn new(props: Rc<RefCell<LocationHighlightProps>>) -> Self {
        Self { props }
    }
}

impl Render for LocationHighlightView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = self.props.borrow().editor.clone();
        if let Some(loc) = editor.read(cx).locate.as_ref() {
            *loc.view.borrow_mut() = Some(cx.weak_entity());
        }
        canvas(
            |_, _, _| {},
            move |_, _, window, cx| {
                paint_location_highlight(&editor, window, cx);
            },
        )
        .size_full()
    }
}

#[derive(IntoElement)]
struct LocationHighlightElement {
    props: LocationHighlightProps,
}

impl RenderOnce for LocationHighlightElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = self.props.editor.entity_id().as_u64() as usize;
        crate::motion::keyed_view(
            ("location-highlight-view", key).into(),
            window,
            cx,
            LocationHighlightView::new,
            self.props,
        )
        .cached(StyleRefinement::default().absolute().inset_0())
    }
}

impl Editor {
    pub(crate) fn render_location_highlight(&self, this: &Entity<Editor>) -> Option<AnyElement> {
        let locate = self.locate.as_ref()?;
        Some(
            LocationHighlightElement {
                props: LocationHighlightProps {
                    editor: this.clone(),
                    started: locate.started,
                    theme: crate::theme::current(),
                },
            }
            .into_any_element(),
        )
    }

    pub(crate) fn preview_overlay_contains(&self, pos: Point<Pixels>, cx: &App) -> bool {
        self.ctx_menu_contains(pos)
            || [
                self.find_bar_bounds(),
                self.link_box_bounds(),
                self.link_picker_bounds(),
                self.backlinks.card_bounds(),
                self.preview_bounds(cx),
                self.bubble_bounds(),
                self.color_picker_bounds(),
                self.prop_edit_bounds(),
                self.breadcrumb.menu_bounds.get(),
                self.math_pop_bounds(),
                self.ai_marks.popup.get(),
            ]
            .into_iter()
            .flatten()
            .any(|b| b.contains(&pos))
    }

    pub(crate) fn locate_read_dblclick_in_source(
        &mut self,
        caret: &Caret,
        formula: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editable || !self.is_split_shown() {
            return false;
        }
        let Some(src) = self.modes.source.clone() else {
            return false;
        };
        let caret = crate::editor::sanitize_caret(&self.doc, caret.clone());
        let flat_range = if let Some(at) = formula {
            at..at + ATOM.len_utf8()
        } else {
            let text = self.doc.flat(&caret.path).map(|f| f.text).unwrap_or_default();
            crate::words::word_at(&text, caret.at)
        };
        let (text, ranges) = self.cached_source_map();
        let Some(range) = preview_path_range_to_source_range_with_ranges(
            &self.doc,
            &text,
            &ranges,
            &caret.path,
            flat_range.clone(),
        ) else {
            return false;
        };
        let focus = src.update(cx, |s, cx| {
            s.select_range_and_center(range.start, range.end, cx);
            s.focus.clone()
        });
        window.focus(&focus, cx);
        let focus_defer = focus;
        window.defer(cx, move |w, cx| w.focus(&focus_defer, cx));
        let loc = source_range_to_preview_location_with_ranges(&self.doc, &text, &ranges, range)
            .unwrap_or(PreviewLocation::Text {
                path: caret.path,
                range: flat_range,
            });
        self.set_location_highlight(loc, false, cx);
        self.anchor = None;
        self.dragging = false;
        self.pressed = None;
        self.modes.set_last_pane(ActivePane::Source);
        true
    }

    pub(crate) fn preview_paint_is_stale(&self) -> bool {
        self.paint_is_stale(self.doc_rev())
    }

    pub(crate) fn preview_hit_is_stale(&self, paint_rev: u64) -> bool {
        self.hit_is_stale(self.doc_rev(), paint_rev)
    }

    /// Caret placement alone may use the paint current when the press arrived,
    /// across that press's own commit, while `path` still names the painted text.
    pub(crate) fn preview_caret_hit_is_stale(&self, paint_rev: u64, path: &TextPath, text: &str) -> bool {
        let rev = self.modes.preview_press_rev(self.doc_rev());
        self.hit_is_stale(rev, paint_rev)
            || (rev != self.doc_rev()
                && !crate::editor::caret_path_kept(&self.doc, self.modes.press_change.as_ref(), path, text))
    }
}

#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub(crate) fn locate_state_summary(ed: &Editor, cx: &App) -> String {
    let Some(locate) = ed.locate.as_ref() else {
        return "active=false".to_string();
    };
    let elapsed_ms = locate.started.elapsed().as_millis() as u64;
    let alpha = location_highlight_alpha(elapsed_ms, cx.reduce_motion());
    let view = ed.list.viewport_bounds();
    let rects = location_rects(ed, &locate.loc);
    let rel_y = rects
        .first()
        .map(|(r, _)| format!("{:.1}", f32::from(r.top() - view.top())))
        .unwrap_or_else(|| "none".to_string());
    let kind = match &locate.loc {
        PreviewLocation::Text { range, .. } => format!("text({}..{})", range.start, range.end),
        PreviewLocation::Block { kind, .. } => format!("block({kind:?})"),
    };
    let path = locate.loc.path();
    format!(
        "active=true kind={kind} block={} steps={:?} cell={:?} alpha={alpha:.2} rel_y={rel_y}",
        path.block, path.steps, path.cell
    )
}

#[derive(Clone)]
struct SplitToolbarOverlayProps {
    editor: Entity<Editor>,
    theme: Theme,
    viewport_w_bits: u32,
    insets_bits: [u32; 5],
}

impl PartialEq for SplitToolbarOverlayProps {
    fn eq(&self, other: &Self) -> bool {
        self.editor.entity_id() == other.editor.entity_id()
            && self.theme == other.theme
            && self.viewport_w_bits == other.viewport_w_bits
            && self.insets_bits == other.insets_bits
    }
}

struct SplitToolbarOverlayView {
    props: Rc<RefCell<SplitToolbarOverlayProps>>,
    sub: Option<(EntityId, Subscription)>,
}

impl SplitToolbarOverlayView {
    fn new(props: Rc<RefCell<SplitToolbarOverlayProps>>) -> Self {
        Self { props, sub: None }
    }
}

impl Render for SplitToolbarOverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = self.props.borrow().editor.clone();
        let ed_id = editor.entity_id();
        if self.sub.as_ref().is_none_or(|(e, _)| *e != ed_id) {
            let sub = cx.observe(&editor, |_, _, cx| cx.notify());
            self.sub = Some((ed_id, sub));
        }
        let overlay = match Editor::render_editing_toolbar_overlay_read(&editor, window, cx) {
            Some(overlay) => overlay,
            None => editor.update(cx, |e, cx| e.render_editing_toolbar_overlay(window, cx)),
        };
        div().size_full().children(overlay).into_any_element()
    }
}

#[derive(IntoElement)]
struct SplitToolbarOverlayElement {
    props: SplitToolbarOverlayProps,
}

impl RenderOnce for SplitToolbarOverlayElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = self.props.editor.entity_id().as_u64() as usize;
        crate::motion::keyed_view(
            ("split-toolbar-overlay", key).into(),
            window,
            cx,
            SplitToolbarOverlayView::new,
            self.props,
        )
        .cached(StyleRefinement::default().absolute().inset_0())
    }
}

pub(crate) struct SplitDragState {
    pub resizing: bool,
    pub live_split: Option<f32>,
    pub panes_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub divider_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub source_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub preview_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub divider_focus: FocusHandle,
    pub captured_anchor: Option<(usize, Option<(usize, Pixels)>)>,
    pub drag_editor: Option<Entity<Editor>>,
}

impl SplitDragState {
    pub fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            resizing: false,
            live_split: None,
            panes_bounds: Rc::new(Cell::new(None)),
            divider_bounds: Rc::new(Cell::new(None)),
            source_bounds: Rc::new(Cell::new(None)),
            preview_bounds: Rc::new(Cell::new(None)),
            divider_focus: cx.focus_handle(),
            captured_anchor: None,
            drag_editor: None,
        }
    }
}

#[cfg(feature = "fast")]
pub(crate) fn set_split_drag_lists_fast(ed: &Entity<Editor>, fast: bool, cx: &App) {
    let overdraw = if fast {
        px(0.0)
    } else {
        px(crate::scrollbar::OVERDRAW)
    };
    let e = ed.read(cx);
    e.list.set_live_resize(fast);
    e.list.set_overdraw(overdraw);
    e.list.pause_idle_measure(fast);
    if let Some(src) = &e.modes.source {
        let sl = &src.read(cx).list;
        sl.set_live_resize(fast);
        sl.set_overdraw(overdraw);
    }
}

#[cfg(not(feature = "fast"))]
pub(crate) fn set_split_drag_lists_fast(_ed: &Entity<Editor>, _fast: bool, _cx: &App) {}

fn resolve_split_panes_width(
    live_editor_w: f32,
    measured_panes_w: Option<f32>,
    viewport_w: f32,
) -> f32 {
    if live_editor_w > 0.0 {
        live_editor_w
    } else {
        measured_panes_w
            .filter(|&w| w > 0.0)
            .unwrap_or(viewport_w)
    }
}

impl Shell {
    fn capture_split_anchor(
        &self,
        ed: &Entity<Editor>,
        cx: &App,
    ) -> Option<(usize, Option<(usize, Pixels)>)> {
        let e = ed.read(cx);
        if e.rich_active() {
            let top = e.list.logical_scroll_top();
            let text = e.note_text();
            Some((
                e.source_offset_for_block(top.item_ix, text.len()),
                Some((top.item_ix, top.offset_in_item)),
            ))
        } else {
            e.modes
                .source
                .as_ref()
                .map(|s| (s.read(cx).top_offset(), None))
        }
    }

    fn restore_split_anchor(
        &self,
        ed: &Entity<Editor>,
        anchor: Option<(usize, Option<(usize, Pixels)>)>,
        cx: &mut App,
    ) {
        let Some((at, preview_pos)) = anchor else { return };
        ed.update(cx, |e, cx| {
            let text = e.note_text();
            let block = e
                .block_for_source_offset(at, text.len())
                .min(e.doc.blocks.len().saturating_sub(1));
            let offset_in_item = match preview_pos {
                Some((orig_block, off)) if orig_block == block => off,
                _ => px(0.0),
            };
            e.list.scroll_to(gpui::ListOffset {
                item_ix: block,
                offset_in_item,
            });
            if let Some(src) = e.modes.source.clone() {
                src.update(cx, |s, _| s.scroll_to_offset_quiet(at));
            }
            cx.notify();
        });
    }

    pub(crate) fn update_split_drag(
        &mut self,
        x: Pixels,
        pressed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.split_drag.resizing {
            return;
        }
        if !pressed {
            let _ = self.finish_split_drag(window, cx);
            return;
        }
        let Some(bounds) = self.split_drag.panes_bounds.get() else {
            return;
        };
        let next = split_from_pointer_f32(
            f32::from(x),
            f32::from(bounds.left()),
            f32::from(bounds.size.width),
        );
        if self
            .split_drag
            .live_split
            .is_none_or(|prev| (next - prev).abs() > 1e-4)
        {
            self.split_drag.live_split = Some(next);
            cx.notify();
        }
    }

    pub(crate) fn finish_split_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.split_drag.resizing {
            return false;
        }
        self.split_drag.resizing = false;
        if let Some(ed) = self.split_drag.drag_editor.take() {
            set_split_drag_lists_fast(&ed, false, cx);
        }
        let anchor = self.split_drag.captured_anchor.take();
        let next_split = self
            .split_drag
            .live_split
            .take()
            .map(|pct| clamp_split(pct.round() as i32));
        if let Some(pct) = next_split {
            let mut s = crate::settings::current();
            if s.split != pct {
                s.split = pct;
                self.apply_settings(s, window, cx);
            }
        }
        if let Some(ed) = self.editor().cloned() {
            self.restore_split_anchor(&ed, anchor, cx);
        }
        cx.notify();
        true
    }

    fn step_split_by_key(&mut self, delta: i16, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = self.editor().and_then(|ed| self.capture_split_anchor(ed, cx));
        let mut s = crate::settings::current();
        let next = step_split(s.split, delta);
        if s.split != next {
            s.split = next;
            self.apply_settings(s, window, cx);
        }
        if let Some(ed) = self.editor().cloned() {
            self.restore_split_anchor(&ed, anchor, cx);
        }
        cx.notify();
    }

    /// Renders Edit mode's `#panes` container: `#editor-pane` (left), 5 px `#split`
    /// divider, `#reader` / `#rich-reader` (right), and the shared floating toolbar & toast.
    pub(crate) fn render_split_panes(
        &mut self,
        ed: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = crate::theme::palette();
        let (src, insets_bits) = {
            let e = ed.read(cx);
            let Some(src) = e.modes.source.clone() else {
                return ed.clone().into_any_element();
            };
            let style = e.style.clone();
            let inset = px(e.source_toolbar_inset(window));
            let cover = px(e.toolbar_note_top(window));
            e.modes.hand_source_layout((style, inset, cover));
            let ci = e.chrome_insets.get();
            (
                src,
                [
                    ci.left_toggle_clear.to_bits(),
                    ci.right_toggle_clear.to_bits(),
                    ci.left_overlay_w.to_bits(),
                    ci.right_overlay_w.to_bits(),
                    ci.editor_w.to_bits(),
                ],
            )
        };

        let split_pct = self
            .split_drag
            .live_split
            .unwrap_or_else(|| crate::settings::current().split as f32);
        let panes_w = resolve_split_panes_width(
            ed.read(cx).chrome_insets.get().editor_w,
            self.split_drag
                .panes_bounds
                .get()
                .map(|b| f32::from(b.size.width)),
            f32::from(window.viewport_size().width),
        );
        let left_w = ((panes_w * (split_pct / 100.0))
            .min((panes_w - layout::SPLIT_DIVIDER_W).max(0.0)))
        .max(0.0);

        let panes_bounds_cell = self.split_drag.panes_bounds.clone();
        let divider_bounds_cell = self.split_drag.divider_bounds.clone();
        let source_bounds_cell = self.split_drag.source_bounds.clone();
        let preview_bounds_cell = self.split_drag.preview_bounds.clone();
        let resizing = self.split_drag.resizing;
        let divider_focused = self.split_drag.divider_focus.is_focused(window);
        let shell_for_drag = cx.entity().downgrade();

        let ed_for_split_down = ed.clone();
        let ed_for_preview_down = ed.clone();
        let src_for_preview_down = src.clone();

        let toolbar_overlay = SplitToolbarOverlayElement {
            props: SplitToolbarOverlayProps {
                editor: ed.clone(),
                theme: crate::theme::current(),
                viewport_w_bits: f32::from(window.viewport_size().width).to_bits(),
                insets_bits,
            },
        };
        let toast_overlay = ed.read(cx).render_toast_overlay(cx);

        div()
            .id("edit-split-panes")
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| {
                        panes_bounds_cell.set(Some(bounds));
                    },
                    move |_, _, window, _| {
                        if !resizing {
                            return;
                        }
                        let shell_move = shell_for_drag.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            let pressed = ev.pressed_button == Some(MouseButton::Left);
                            let _ = shell_move.update(cx, |s, cx| {
                                s.update_split_drag(ev.position.x, pressed, window, cx);
                            });
                            cx.stop_propagation();
                        });
                        let shell_up = shell_for_drag.clone();
                        window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture || ev.button != MouseButton::Left {
                                return;
                            }
                            if shell_up
                                .update(cx, |s, cx| s.finish_split_drag(window, cx))
                                .unwrap_or(false)
                            {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child({
                let ed_zi = ed.clone();
                let ed_zo = ed.clone();
                let ed_zr = ed.clone();
                let ed_of = ed.clone();
                let ed_or = ed.clone();
                let ed_fn = ed.clone();
                let ed_fp = ed.clone();
                let ed_cf = ed.clone();
                let ed_el = ed.clone();
                let ed_tc = ed.clone();
                div()
                    .id("editor-pane")
                    .key_context("Editor")
                    .relative()
                    .flex_none()
                    .w(px(left_w))
                    .h_full()
                    .bg(p.bg)
                    .overflow_hidden()
                    .on_action(cx.listener(move |_, _: &crate::editor::ZoomIn, w, cx| {
                        ed_zi.update(cx, |e, cx| e.set_zoom(e.zoom_pct.saturating_add(10), w, cx));
                    }))
                    .on_action(cx.listener(move |_, _: &crate::editor::ZoomOut, w, cx| {
                        ed_zo.update(cx, |e, cx| e.set_zoom(e.zoom_pct.saturating_sub(10), w, cx));
                    }))
                    .on_action(cx.listener(move |_, _: &crate::editor::ZoomReset, w, cx| {
                        ed_zr.update(cx, |e, cx| e.set_zoom(100, w, cx));
                    }))
                    .on_action(cx.listener(move |_, _: &crate::editor::OpenFind, w, cx| {
                        ed_of.update(cx, |e, cx| {
                            e.modes.set_last_pane(ActivePane::Source);
                            e.open_find(w, cx);
                        });
                    }))
                    .on_action(cx.listener(move |_, _: &crate::find::OpenReplace, w, cx| {
                        ed_or.update(cx, |e, cx| {
                            e.modes.set_last_pane(ActivePane::Source);
                            e.open_find_replace(w, cx);
                        });
                    }))
                    .on_action(cx.listener(move |_, _: &crate::editor::FindNext, w, cx| {
                        ed_fn.update(cx, |e, cx| {
                            if e.find.is_some() {
                                e.step_find(true, w, cx);
                            }
                        });
                    }))
                    .on_action(cx.listener(move |_, _: &crate::editor::FindPrev, w, cx| {
                        ed_fp.update(cx, |e, cx| {
                            if e.find.is_some() {
                                e.step_find(false, w, cx);
                            }
                        });
                    }))
                    .on_action(cx.listener(move |_, _: &crate::editor::CloseFind, w, cx| {
                        ed_cf.update(cx, |e, cx| {
                            if e.find.is_some() {
                                e.close_find(w, cx);
                            } else {
                                cx.propagate();
                            }
                        });
                    }))
                    .on_action(cx.listener(move |_, _: &crate::editor::EditLink, w, cx| {
                        ed_el.update(cx, |e, cx| {
                            e.modes.set_last_pane(ActivePane::Source);
                            e.open_source_link_form(w, cx);
                        });
                    }))
                    .on_action(cx.listener(move |_, _: &crate::editor::toolbar::ToggleCode, _, cx| {
                        ed_tc.update(cx, |e, cx| {
                            e.modes.set_last_pane(ActivePane::Source);
                            e.run_toggle_code(cx);
                        });
                    }))
                    .child(src.cached(StyleRefinement::default().size_full()))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                source_bounds_cell.set(Some(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
            })
            .child(
                div()
                    .id("split-divider")
                    .relative()
                    .flex_none()
                    .w(px(layout::SPLIT_DIVIDER_W))
                    .h_full()
                    .bg(if resizing || divider_focused {
                        p.accent
                    } else {
                        p.line
                    })
                    .hover(move |s| s.bg(p.accent))
                    .focus(move |s| s.bg(p.accent))
                    .cursor(CursorStyle::ResizeColumn)
                    .focusable()
                    .tab_stop(true)
                    .track_focus(&self.split_drag.divider_focus)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            window.focus(&shell.split_drag.divider_focus, cx);
                            shell.split_drag.resizing = true;
                            shell.split_drag.live_split =
                                Some(crate::settings::current().split as f32);
                            shell.split_drag.captured_anchor =
                                shell.capture_split_anchor(&ed_for_split_down, cx);
                            shell.split_drag.drag_editor = Some(ed_for_split_down.clone());
                            set_split_drag_lists_fast(&ed_for_split_down, true, cx);
                            cx.notify();
                        }),
                    )
                    .on_key_down(cx.listener(|shell, ev: &KeyDownEvent, window, cx| {
                        let m = ev.keystroke.modifiers;
                        if !m.control && !m.alt && !m.platform {
                            match ev.keystroke.key.as_str() {
                                "tab" => {
                                    cx.stop_propagation();
                                    if m.shift { window.focus_prev(cx); } else { window.focus_next(cx); }
                                    return window.refresh();
                                }
                                "escape" => {
                                    cx.stop_propagation();
                                    return shell.restore_focus_origin(window, cx);
                                }
                                _ => {}
                            }
                        }
                        match ev.keystroke.key.as_str() {
                            "left" => {
                                cx.stop_propagation();
                                shell.step_split_by_key(-5, window, cx);
                            }
                            "right" => {
                                cx.stop_propagation();
                                shell.step_split_by_key(5, window, cx);
                            }
                            _ => {}
                        }
                    }))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                divider_bounds_cell.set(Some(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .child(
                div()
                    .id("preview-pane")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(ed.clone())
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                preview_bounds_cell.set(Some(bounds));
                                window.insert_hitbox(bounds, HitboxBehavior::Normal)
                            },
                            move |bounds, hit, window, _cx| {
                                let ed_mouse = ed_for_preview_down.clone();
                                let src_mouse = src_for_preview_down.clone();
                                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                                    if phase != DispatchPhase::Capture
                                        || !matches!(ev.button, MouseButton::Left | MouseButton::Right)
                                        || !bounds.contains(&ev.position)
                                        || !hit.is_hovered(window)
                                    {
                                        return;
                                    }
                                    let (editable, has_modal, preview_stale, on_overlay) = {
                                        let e = ed_mouse.read(cx);
                                        (
                                            e.editable,
                                            e.has_l3_modal(),
                                            e.paint_is_stale(e.modes.preview_press_rev(e.doc_rev())),
                                            e.preview_overlay_contains(ev.position, cx),
                                        )
                                    };
                                    match preview_pane_press_action(
                                        has_modal,
                                        preview_stale,
                                        on_overlay,
                                        ev.button == MouseButton::Left,
                                    ) {
                                        PreviewPanePressAction::Ignore => return,
                                        PreviewPanePressAction::DropStale => {
                                            cx.stop_propagation();
                                            ed_mouse.update(cx, |e, cx| {
                                                e.modes.note_dropped_preview_press(ev.button, ev.click_count);
                                                e.commit_pending_source(cx);
                                            });
                                            return;
                                        }
                                        PreviewPanePressAction::HandleFresh => {}
                                    }
                                    if ed_mouse.read(cx).modes.preview_click_count(ev.button, ev.click_count) == 2 {
                                        let alt = ev.modifiers.alt;
                                        let mapped = {
                                            let e = ed_mouse.read(cx);
                                            let (text, ranges) = e.cached_source_map();
                                            preview_point_to_source_range_with_ranges(
                                                e,
                                                &text,
                                                &ranges,
                                                ev.position,
                                                true,
                                                cx,
                                            )
                                        };
                                        ed_mouse.update(cx, |e, cx| {
                                            e.commit_pending_source(cx);
                                            e.modes.set_last_pane(ActivePane::Preview);
                                        });
                                        let Some(range) = mapped else {
                                            return;
                                        };
                                        if alt {
                                            cx.stop_propagation();
                                            let focus = src_mouse.update(cx, |s, cx| {
                                                s.select_range_and_center(
                                                    range.start,
                                                    range.end,
                                                    cx,
                                                );
                                                s.focus.clone()
                                            });
                                            window.focus(&focus, cx);
                                            ed_mouse.update(cx, |e, cx| {
                                                let (text, ranges) = e.cached_source_map();
                                                if let Some(loc) =
                                                    source_range_to_preview_location_with_ranges(
                                                        &e.doc,
                                                        &text,
                                                        &ranges,
                                                        range.clone(),
                                                    )
                                                {
                                                    e.set_location_highlight(loc, false, cx);
                                                }
                                            });
                                        } else if editable {
                                            let src_defer = src_mouse.clone();
                                            let ed_defer = ed_mouse.clone();
                                            let r = range.clone();
                                            window.defer(cx, move |_, cx| {
                                                src_defer.update(cx, |s, cx| {
                                                    s.select_range_and_center(r.start, r.end, cx);
                                                });
                                                ed_defer.update(cx, |e, _| {
                                                    e.modes.set_last_pane(ActivePane::Preview);
                                                });
                                            });
                                        } else {
                                            cx.stop_propagation();
                                            let focus = src_mouse.update(cx, |s, cx| {
                                                s.select_range_and_center(
                                                    range.start,
                                                    range.end,
                                                    cx,
                                                );
                                                s.focus.clone()
                                            });
                                            window.focus(&focus, cx);
                                        }
                                    } else {
                                        ed_mouse.update(cx, |e, cx| {
                                            e.commit_pending_source(cx);
                                            e.modes.set_last_pane(ActivePane::Preview);
                                        });
                                    }
                                });
                            },
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .when(resizing, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .cursor(CursorStyle::ResizeColumn),
                )
            })
            .child(toolbar_overlay)
            .children(toast_overlay)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
