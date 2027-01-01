//! Where the text a reader sees stands in the source of a note: for each text
//! of a block, the source bytes of every character it shows. The split view and
//! the places of search hits and backlinks (`backlinks::line_col_place`) are
//! both read from it.

use std::ops::Range;

use pulldown_cmark::{Event, LinkType, Tag};

use crate::doc::Document;
use crate::edit::{ATOM, Step, TextPath};
use crate::model::{Block, ColumnBlock, RawKind};

/// A text of a block, and for each of its characters found in the source: the
/// bytes it takes in the text, and those that write it in the source.
#[derive(Clone, Debug)]
pub struct MappedLeaf {
    pub path: TextPath,
    pub glyphs: Vec<(Range<usize>, Range<usize>)>,
}

/// What a block shows that is not text, or not only, and its source.
#[derive(Clone, Debug)]
pub struct MappedNonText {
    pub path: TextPath,
    pub kind: LocatedBlockKind,
    pub source_range: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocatedBlockKind {
    Block,
    Formula,
    Image(usize),
    TableCell(usize, usize),
}

/// The texts of top-level block `block` of `doc` and what else it shows, each
/// with its place in `text`, whose blocks are at `ranges`
/// ([`block_source_ranges`]). Blocks the reader made of one piece of the source
/// start at the same place, and are read together.
pub fn map_block(
    doc: &Document,
    text: &str,
    ranges: &[Range<usize>],
    block: usize,
) -> Option<(Vec<MappedLeaf>, Vec<MappedNonText>)> {
    let start = ranges.get(block)?.start;
    let first = ranges[..block].partition_point(|r| r.start < start);
    let after = block + ranges[block..].partition_point(|r| r.start <= start);
    let entries = doc.blocks.get(first..after)?;
    let from = text.floor_char_boundary(start);
    let slice = &text[from..text.ceil_char_boundary(ranges[after - 1].end.max(from))];
    let (mut leaves, mut non_text) = (Vec::new(), Vec::new());
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
        if let [entry] = entries {
            collect_block_mappings(doc, &entry.block, &TextPath::top(block), slice, from, &mut leaves, &mut non_text);
        } else {
            let children: Vec<(TextPath, &Block)> =
                entries.iter().enumerate().map(|(i, entry)| (TextPath::top(first + i), &entry.block)).collect();
            collect_seq_children(doc, &children, slice, from, &mut leaves, &mut non_text);
        }
    });
    Some((leaves, non_text))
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
        let clamped = text.floor_char_boundary(s.min(len)).max(last_start);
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

/// Where each block the file was read into starts in the note's text,
/// counted back from its end (exact until the note is edited, close after).
pub fn slot_offsets(doc: &Document, text_len: usize) -> Vec<usize> {
    let slots = doc.slots();
    let mut out = vec![0; slots.len()];
    let mut tail = 0usize;
    for (k, s) in slots.iter().enumerate().rev() {
        tail += s.text.as_ref().map_or(0, |t| t.len()) + s.gap.len();
        out[k] = text_len.saturating_sub(tail);
    }
    out
}

fn char_matches(g: char, c: char) -> bool {
    g == c || (c.is_whitespace() && g.is_whitespace())
}

/// The end of the footnote reference `[^label]` at `at`, which the reader keeps
/// as one object.
fn footnote_ref_end(text: &str, at: usize) -> Option<usize> {
    let end = at + text[at..].find(']')? + 1;
    crate::footnotes::parse_footnote_ref(&text[at..end]).map(|_| end)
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
    let in_text = matches!(event, Event::Text(_));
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
                if at.start < *atom_end {
                    continue;
                }
                if in_text && c == '[' && !raw.starts_with('\\') && let Some(end) = footnote_ref_end(text, at.start) {
                    *atom_end = end;
                    out.push((ATOM, at.start..end));
                    continue;
                }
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

/// The characters of `text` as the reader reads it: its formulas in every form,
/// and the links its note's reference definitions give.
fn cmark_glyphs_and_quote_spans(text: &str) -> (Vec<(char, Range<usize>)>, Vec<Range<usize>>) {
    let source = text;
    let masked = crate::read::mask_formulas(text);
    let text = masked.as_deref().unwrap_or(text);
    let mut glyphs = Vec::new();
    let mut quote_spans = Vec::new();
    let mut atom_end = 0;
    let mut quote_depth = 0usize;
    for (event, range) in crate::read::parse_events(text) {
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
    if masked.is_some() {
        // A pipe hidden from the table rule in what is no formula (code).
        for (c, range) in &mut glyphs {
            if source.get(range.clone()) == Some("|") {
                *c = '|';
            }
        }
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
                for (c, span) in crate::table::row_cell_byte_spans(line)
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
pub fn table_cell_source_ranges(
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
                for (c, span) in crate::table::row_cell_byte_spans(line)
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
        // The reader drops the spaces a paragraph starts with. Matched, one
        // would take a later space and shift every character after it.
        if map.is_empty() && c.is_whitespace() && glyphs.get(next).is_some_and(|(g, _)| !g.is_whitespace()) {
            continue;
        }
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

fn find_details_parts(slice: &str, fold: &crate::details::Fold) -> (Range<usize>, Range<usize>) {
    let lower = slice.to_ascii_lowercase();
    let sum_start = lower
        .find("<summary")
        .and_then(|k| slice.get(k..)?.find('>').map(|gt| k + gt + 1))
        .unwrap_or_else(|| slice.floor_char_boundary(fold.head.len()));
    let sum_start = slice.floor_char_boundary(sum_start);
    let sum_end = lower
        .get(sum_start..)
        .and_then(|s| s.find("</summary>"))
        .map(|k| sum_start + k)
        .unwrap_or(sum_start);
    let sum_end = slice.floor_char_boundary(sum_end);
    let body_start = slice
        .get(sum_end..)
        .and_then(|s| s.find('>'))
        .map(|gt| sum_end + gt + 1)
        .unwrap_or(sum_end);
    let body_start = slice.floor_char_boundary(body_start);
    let body_end = lower
        .rfind("</details>")
        .filter(|&k| k >= body_start)
        .unwrap_or(slice.len());
    let body_end = slice.ceil_char_boundary(body_end.max(body_start));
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
/// `crate::quote::strip_col_indent`) and one CommonMark blockquote prefix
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

/// The columns at `path`, in the first container opening in `slice` from `from`
/// on, each read on its own as the reader does; gives where that one ends.
fn collect_columns(
    doc: &Document,
    cols: &[ColumnBlock],
    path: &TextPath,
    slice: &str,
    from: usize,
    slice_offset: usize,
    leaves: &mut Vec<MappedLeaf>,
    non_text: &mut Vec<MappedNonText>,
) -> usize {
    let containers = crate::columns::Containers::new(slice);
    let found = slice[from..].match_indices("<div class=\"columns\">").find_map(|(k, _)| containers.bodies_at(from + k));
    let Some((bodies, end)) = found else { return from };
    for (c, (col, body)) in cols.iter().zip(bodies).enumerate() {
        let mut sub = Vec::new();
        for (i, b) in col.blocks.iter().enumerate() {
            let mut p = path.clone();
            p.steps.push(Step::Column(c, i));
            sub.push((p, b));
        }
        collect_seq_children(doc, &sub, &slice[body.clone()], slice_offset + body.start, leaves, non_text);
    }
    end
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
                    let sub_start = slice.floor_char_boundary(*src_cursor);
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
                        *src_cursor = slice.floor_char_boundary(last_end.saturating_sub(slice_offset).max(*src_cursor));
                    }
                }
                while *glyph_next < glyphs.len() && glyphs[*glyph_next].1.start < *src_cursor {
                    *glyph_next += 1;
                }
            }
            Block::Details { fold, children: dchildren } => {
                let cur = slice.floor_char_boundary(*src_cursor);
                let lower = slice[cur..].to_ascii_lowercase();
                if let Some(rel) = lower.find("<details") {
                    let start = slice.floor_char_boundary(cur + rel);
                    let end = lower[rel..]
                        .find("</details>")
                        .map(|k| slice.ceil_char_boundary(start + k + "</details>".len()))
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
                let cur = slice.floor_char_boundary(*src_cursor);
                *src_cursor = collect_columns(doc, cols, path, slice, cur, slice_offset, leaves, non_text);
                while *glyph_next < glyphs.len() && glyphs[*glyph_next].1.start < *src_cursor {
                    *glyph_next += 1;
                }
            }
            Block::MathDisplay { tex } => {
                let cur = slice.floor_char_boundary(*src_cursor);
                let needle = tex.lines().next().unwrap_or(tex).trim();
                let at = slice[cur..]
                    .find(needle)
                    .map(|k| cur + k)
                    .unwrap_or(cur);
                let end = slice.ceil_char_boundary((at + tex.len().max(2)).min(slice.len()));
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
                let cur = slice.floor_char_boundary(*src_cursor);
                let at = slice[cur..]
                    .find(source.as_str())
                    .or_else(|| slice[cur..].find(source.trim_end()))
                    .or_else(|| slice[cur..].find(source.trim()))
                    .map(|k| cur + k)
                    .unwrap_or(cur);
                let end = slice.ceil_char_boundary((at + source.len()).min(slice.len()));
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
            collect_columns(doc, cols, base_path, slice, 0, slice_offset, leaves, non_text);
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
                && let Some((_, char_spans)) = crate::codeblock::body_char_spans(slice)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bar_in_code_is_read_as_a_bar() {
        for text in ["```\n$a|b$\n```\n", "    $a|b$\n", "````\n```\n\\(a|b\\)\n````\n"] {
            let read: String = cmark_source_glyphs(text).into_iter().map(|(c, _)| c).collect();
            assert!(!read.chars().any(|c| c.is_control() && c != '\n'), "{text:?}: {read:?}");
        }
    }
}
