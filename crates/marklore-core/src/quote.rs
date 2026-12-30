//! Editing block quotes (`Block::Quote(Vec<Block>)`) as the Electron editor
//! does: CommonMark quote-prefix stripping, recursive inner blocks (paragraphs,
//! headings, lists, code, tables, display math, and nested quotes up to
//! `MAX_QUOTE_DEPTH`), ProseMirror-equivalent serialization, `merge_quote` onto
//! original Markdown source, and Enter/Backspace/Delete quote transitions.

use crate::doc::{Document, Entry};
use crate::edit::{Caret, Step, TextPath, block_at_mut, sibling_before};
use crate::merge::splices_apart_paired;
use crate::model::{Block, RawKind};
use crate::read::{parse_blocks, parse_blocks_depth, split};
use std::ops::Range;
use crate::write::{write_inlines, write_paragraph_inlines, write_with};

/// Maximum nested blockquote depth kept editable (deeper quotes stay `RawKind::Quote`).
pub const MAX_QUOTE_DEPTH: usize = 8;

/// Strips up to `col_indent` leading space bytes on lines after the first,
/// for a blockquote indented inside an enclosing list item.
fn strip_col_indent(source: &str, col_indent: usize) -> String {
    if col_indent == 0 {
        return source.to_string();
    }
    let mut out = String::with_capacity(source.len());
    for (idx, (r, next)) in crate::properties::line_ranges(source).enumerate() {
        let line = &source[r.clone()];
        if idx > 0 {
            let spaces = line.bytes().take(col_indent).take_while(|&b| b == b' ').count();
            out.push_str(&line[spaces..]);
        } else {
            out.push_str(line);
        }
        out.push_str(&source[r.end..next]);
    }
    out
}

/// Strips one CommonMark blockquote prefix layer (`<= 3` spaces, `>`, optional space/tab).
fn strip_quote_layer(source: &str) -> String {
    let mut inner = String::new();
    for (idx, (r, _next)) in crate::properties::line_ranges(source).enumerate() {
        if idx > 0 {
            inner.push('\n');
        }
        let line = &source[r];
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        if indent <= 3 {
            if let Some(rest) = trimmed.strip_prefix('>') {
                if let Some(after_sp) = rest.strip_prefix(' ') {
                    inner.push_str(after_sp);
                } else if let Some(after_tab) = rest.strip_prefix('\t') {
                    // CommonMark §5.1: a tab after `>` expands to column 4; the
                    // optional space consumes 1 column, leaving the remaining spaces.
                    let col_after_gt = indent + 1;
                    let expand = 4 - (col_after_gt % 4);
                    for _ in 1..expand {
                        inner.push(' ');
                    }
                    inner.push_str(after_tab);
                } else {
                    inner.push_str(rest);
                }
                continue;
            }
        }
        inner.push_str(line);
    }
    inner
}

/// The Markdown inside a blockquote's raw slice, line for line: each line of
/// it ends as the line of `raw` does.
pub fn quote_inner(raw: &str, col_indent: usize) -> String {
    strip_quote_layer(&strip_col_indent(raw, col_indent))
}

/// For every byte of `inner`, and for its end, the byte it stands at when `raw`
/// stands at `start`. Each line of `inner` is the end of that line of `raw`,
/// handling CRLF, lone CR and LF via [`crate::properties::line_ranges`].
pub fn quote_places(raw: &str, inner: &str, start: usize) -> Vec<usize> {
    let mut places = Vec::with_capacity(inner.len() + 1);
    for ((outer_r, outer_next), (inner_r, inner_next)) in
        crate::properties::line_ranges(raw).zip(crate::properties::line_ranges(inner))
    {
        let outer_start = start + outer_r.start;
        let outer_end = start + outer_r.end;
        let inner_len = inner_r.len();
        // Only the start of a line was taken away, so both end together.
        places.extend((0..inner_len).map(|i| (outer_end + i).saturating_sub(inner_len).max(outer_start)));
        // So do the line endings: the `\n` read for a CRLF is its last byte.
        let ending = inner_next - inner_r.end;
        places.extend((0..ending).map(|k| (start + outer_next + k).saturating_sub(ending).max(outer_end)));
    }
    places.push(start + raw.len());
    places
}

/// Map a span through `quote_places`. End just after the last byte, before
/// any prefix skipped on the next line.
pub fn quote_range(places: &[usize], r: Range<usize>) -> Option<Range<usize>> {
    let start = *places.get(r.start)?;
    if r.start == r.end {
        return Some(start..start);
    }
    let last = r.end - 1;
    let end = places.get(last).map_or(start, |p| p + 1);
    Some(start..end.max(start))
}

/// The path of the quote kept as its source inside `block`, walking down
/// leading editable `Block::Quote` layers.
pub fn raw_quote_path(doc: &Document, block: usize) -> TextPath {
    let mut path = TextPath::top(block);
    while let Some(Block::Quote(_)) = doc.node(&path) {
        path.steps.push(Step::Quote(0));
    }
    path
}

/// Parses a blockquote's raw Markdown slice into its inner `Block` children.
pub fn parse_quote_children(raw: &str, col_indent: usize, next_depth: usize) -> Vec<Block> {
    parse_quote_children_with_spans(raw, col_indent, next_depth, false, None, false).0
}

pub(crate) fn parse_quote_children_with_spans(
    raw: &str,
    col_indent: usize,
    next_depth: usize,
    want_headings: bool,
    folds_of: Option<crate::read::FoldReader>,
    want_locs: bool,
) -> (Vec<Block>, Vec<Option<Range<usize>>>, Vec<crate::read::FoldNode>, Vec<crate::read::LocNode>) {
    let want_folds = folds_of.is_some();
    let inner = quote_inner(raw, col_indent);
    if inner.trim().is_empty() {
        let b = vec![Block::Paragraph(Vec::new())];
        let f = if want_folds { vec![crate::read::FoldNode::None] } else { Vec::new() };
        let l = if want_locs { vec![crate::read::LocNode::None] } else { Vec::new() };
        return (b, Vec::new(), f, l);
    }
    let spans = split(&inner);
    if spans.is_empty() {
        let b = vec![Block::Paragraph(Vec::new())];
        let f = if want_folds { vec![crate::read::FoldNode::None] } else { Vec::new() };
        let l = if want_locs { vec![crate::read::LocNode::None] } else { Vec::new() };
        return (b, Vec::new(), f, l);
    }
    let places = (want_headings || want_folds || want_locs).then(|| quote_places(raw, &inner, 0));
    let map_span = |r: Range<usize>| -> Range<usize> {
        let Some(pl) = places.as_deref() else { return r };
        quote_range(pl, r).unwrap_or(0..0)
    };
    let map_off = |pos: usize| -> usize {
        places.as_deref().and_then(|pl| pl.get(pos).copied()).unwrap_or(pos)
    };
    let mut out = Vec::new();
    let mut heading_spans = Vec::new();
    let mut folds = Vec::new();
    let mut locs = Vec::new();
    for s in spans {
        let text = &inner[s.from..s.to];
        match s.raw {
            Some(kind) => {
                if let Some(reader) = folds_of {
                    let map = |r: Range<usize>| map_span(s.from + r.start..s.from + r.end);
                    folds.push(crate::read::FoldNode::raw(reader, kind, text, next_depth, map));
                }
                if want_locs {
                    let loc = match kind {
                        RawKind::Table => crate::read::LocNode::Leaf(
                            map_off(s.from),
                            crate::read::BlockRefKind::Table,
                        ),
                        RawKind::Html => {
                            if crate::columns::parse(text).is_some()
                                && let Some(bodies) = crate::columns::Containers::new(text).whole()
                            {
                                let col_locs = bodies
                                    .into_iter()
                                    .map(|b| {
                                        let (_, mut bl) = crate::read::parse_blocks_with_locs(&text[b.clone()]);
                                        crate::read::LocNode::map_offsets(&mut bl, |off| {
                                            map_off(s.from + b.start + off)
                                        });
                                        bl
                                    })
                                    .collect();
                                crate::read::LocNode::Columns(col_locs)
                            } else {
                                crate::read::LocNode::Leaf(
                                    map_off(s.from),
                                    crate::read::BlockRefKind::RawHtml,
                                )
                            }
                        }
                        RawKind::Quote if text.contains("[^") || text.contains("^[") => {
                            let qinner = quote_inner(text, 0);
                            if qinner.trim().is_empty() {
                                crate::read::LocNode::None
                            } else {
                                let qplaces = quote_places(text, &qinner, s.from);
                                let (_, mut cl) = crate::read::parse_blocks_with_locs(&qinner);
                                crate::read::LocNode::map_offsets(&mut cl, |off| {
                                    map_off(qplaces.get(off).copied().unwrap_or(s.from))
                                });
                                crate::read::LocNode::Quote(cl)
                            }
                        }
                        _ => crate::read::LocNode::None,
                    };
                    locs.push(loc);
                }
                out.push(Block::raw(text, kind));
            }
            None => {
                if want_headings || want_folds || want_locs {
                    let (b, bh, mut bf, mut bl) = crate::read::parse_blocks_depth_with_spans(
                        text,
                        next_depth,
                        want_headings,
                        folds_of,
                        want_locs,
                    );
                    if b.is_empty() {
                        out.push(Block::raw(text, RawKind::Other));
                        if want_folds {
                            folds.push(crate::read::FoldNode::None);
                        }
                        if want_locs {
                            locs.push(crate::read::LocNode::None);
                        }
                    } else {
                        if want_headings {
                            heading_spans.extend(bh.into_iter().map(|opt| {
                                opt.map(|r| map_span(s.from + r.start..s.from + r.end))
                            }));
                        }
                        if want_folds {
                            for f in &mut bf {
                                f.map_ranges(&|r| map_span(s.from + r.start..s.from + r.end));
                            }
                            folds.extend(bf);
                        }
                        if want_locs {
                            crate::read::LocNode::map_offsets(&mut bl, |off| map_off(s.from + off));
                            locs.extend(bl);
                        }
                        out.extend(b);
                    }
                } else {
                    let b = parse_blocks_depth(text, next_depth);
                    if b.is_empty() {
                        out.push(Block::raw(text, RawKind::Other));
                    } else {
                        out.extend(b);
                    }
                }
            }
        }
    }
    if out.is_empty() {
        out.push(Block::Paragraph(Vec::new()));
        if want_folds {
            folds.push(crate::read::FoldNode::None);
        }
        if want_locs {
            locs.push(crate::read::LocNode::None);
        }
    }
    (out, heading_spans, folds, locs)
}

// ---------------------------------------------------------------------------
// ProseMirror-equivalent Markdown writer & Electron merge
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    None,
    Other,
    BulletList,
    OrderedList,
}

pub(crate) struct PmWriter {
    delim: String,
    pub(crate) closed: Closed,
    pub(crate) out: String,
}

impl PmWriter {
    pub(crate) fn new() -> Self {
        Self { delim: String::new(), closed: Closed::None, out: String::new() }
    }

    fn at_blank(&self) -> bool {
        self.out.is_empty() || self.out.ends_with('\n')
    }

    fn flush_close_n(&mut self, size: usize) {
        if self.closed != Closed::None {
            if !self.at_blank() {
                self.out.push('\n');
            }
            let delim_min = self.delim.trim_end_matches([' ', '\t']);
            for _ in 1..size {
                self.out.push_str(delim_min);
                self.out.push('\n');
            }
            self.closed = Closed::None;
        }
    }

    fn flush_close(&mut self) {
        self.flush_close_n(2);
    }

    pub(crate) fn write(&mut self, content: &str) {
        self.flush_close();
        if !self.delim.is_empty() && self.at_blank() {
            self.out.push_str(&self.delim);
        }
        self.out.push_str(content);
    }

    fn text_lines(&mut self, text: &str) {
        let mut it = text.split('\n').peekable();
        while let Some(line) = it.next() {
            self.write("");
            self.out.push_str(line);
            if it.peek().is_some() {
                self.out.push('\n');
            }
        }
    }

    fn render_quote(&mut self, children: &[Block], escaping: bool) {
        self.write("> ");
        let old_len = self.delim.len();
        self.delim.push_str("> ");
        for child in children {
            self.render_child(child, escaping);
        }
        self.delim.truncate(old_len);
        self.closed = Closed::Other;
    }

    pub(crate) fn render_child(&mut self, child: &Block, escaping: bool) {
        match child {
            Block::Paragraph(inlines) => {
                if inlines.is_empty() {
                    self.closed = Closed::Other;
                    return;
                }
                let md = write_paragraph_inlines(inlines, escaping);
                self.text_lines(&md);
                self.closed = Closed::Other;
            }
            Block::Heading { level, content } => {
                let prefix = format!("{} ", "#".repeat(*level as usize));
                self.write(&prefix);
                let md = write_inlines(content, escaping);
                self.text_lines(&md);
                self.closed = Closed::Other;
            }
            Block::Quote(sub) => self.render_quote(sub, escaping),
            Block::Details { fold, children } => self.render_details(fold, children, escaping),
            Block::Raw { source, kind: RawKind::Code, .. }
                if crate::codeblock::parse(source).is_some() =>
            {
                let cb = crate::codeblock::parse(source).unwrap();
                let fence = cb.fence();
                self.write(&format!("{fence}{}\n", cb.params));
                self.text_lines(&cb.text);
                if !self.at_blank() {
                    self.out.push('\n');
                }
                self.write(&fence);
                self.closed = Closed::Other;
            }
            Block::MathDisplay { tex } => {
                let raw = format!("$$\n{tex}\n$$");
                if tex.is_empty() {
                    self.text_lines(&raw);
                } else {
                    self.write_block_lines(&raw);
                }
                self.closed = Closed::Other;
            }
            other => {
                let list_kind = match other {
                    Block::List { start: None, .. } => Closed::BulletList,
                    Block::List { start: Some(_), .. } => Closed::OrderedList,
                    _ => Closed::Other,
                };
                if matches!(list_kind, Closed::BulletList | Closed::OrderedList) && self.closed == list_kind {
                    self.flush_close_n(3);
                }
                let md = write_with(other, escaping);
                self.write_block_lines(&md);
                self.closed = list_kind;
            }
        }
    }

    fn write_block_lines(&mut self, md: &str) {
        let mut it = md.split('\n').peekable();
        while let Some(line) = it.next() {
            self.flush_close();
            if !self.delim.is_empty() && self.at_blank() {
                if line.strip_suffix('\r').unwrap_or(line).is_empty() {
                    self.out.push_str(self.delim.trim_end_matches([' ', '\t']));
                } else {
                    self.out.push_str(&self.delim);
                }
            }
            self.out.push_str(line);
            if it.peek().is_some() {
                self.out.push('\n');
            }
        }
    }
}

/// Serializes `children` as a Markdown blockquote matching `prosemirror-markdown`.
pub fn serialize_quote(children: &[Block], escaping: bool) -> String {
    let mut w = PmWriter::new();
    w.render_quote(children, escaping);
    w.out.trim_end_matches('\n').to_string()
}

fn reads_as_quote(cand: &str, target_parsed: &[Block]) -> bool {
    let blocks = parse_blocks(cand);
    let [Block::Quote(children)] = blocks.as_slice() else {
        return false;
    };
    crate::write::same_blocks(target_parsed, children)
}

/// Electron's `written` for a blockquote: unescaped when that reads back
/// equivalently, else escaped.
pub fn write_quote(children: &[Block]) -> String {
    let escaped = serialize_quote(children, true);
    let target = parse_blocks(&escaped);
    let [Block::Quote(target_children)] = target.as_slice() else {
        return escaped;
    };
    let plain = serialize_quote(children, false);
    if reads_as_quote(&plain, target_children) {
        plain
    } else {
        escaped
    }
}

/// Electron's `merge` for one touched blockquote: carries edits onto
/// `origin_source` when that reads back as the same parsed tree, preserving
/// lazy continuation lines, `>no-space`, and untouched inner blocks.
pub fn merge_quote(origin_source: &str, origin_children: &[Block], node_children: &[Block]) -> String {
    merge_quote_paired(origin_source, origin_children, node_children, None)
}

pub(crate) fn merge_quote_paired(
    origin_source: &str,
    origin_children: &[Block],
    node_children: &[Block],
    pairing: Option<&crate::merge::ListPairing<'_>>,
) -> String {
    if origin_children == node_children {
        return origin_source.to_string();
    }
    let escaped = serialize_quote(node_children, true);
    let target = parse_blocks(&escaped);
    let target_parsed = match target.as_slice() {
        [Block::Quote(c)] => c.as_slice(),
        // Written from the tree it may not read back (a fold's tag lines
        // inside a quote): the source with the edit still may (`readsAs`).
        _ => node_children,
    };

    if let Some(spaced) = crate::merge::spaced_as(origin_children, node_children) {
        let (before, after) = (serialize_quote(origin_children, false), serialize_quote(&spaced, false));
        for cand in splices_apart_paired(origin_source, &before, &after, pairing) {
            let blocks = parse_blocks(&cand);
            if let [Block::Quote(children)] = blocks.as_slice()
                && crate::write::same_blocks(target_parsed, children)
                && crate::merge::keeps_tight(node_children, &spaced, children)
            {
                return cand;
            }
        }
    }
    for cand in splices_apart_paired(
        origin_source,
        &serialize_quote(origin_children, false),
        &serialize_quote(node_children, false),
        pairing,
    ) {
        if reads_as_quote(&cand, target_parsed) {
            return cand;
        }
    }
    let after = write_quote(node_children);
    let before = write_quote(origin_children);
    for cand in splices_apart_paired(origin_source, &before, &after, pairing) {
        if reads_as_quote(&cand, target_parsed) {
            return cand;
        }
    }
    crate::match_crlf(origin_source, &after)
}

// ---------------------------------------------------------------------------
// Document quote editing operations
// ---------------------------------------------------------------------------

impl Document {
    /// Inserts an empty paragraph immediately before (`after == false`) or after
    /// (`after == true`) top-level block `block` (for `leaveBlock` gap cursor typing).
    pub fn insert_paragraph_beside_quote(&mut self, block: usize, after: bool) -> Caret {
        let ix = if after { (block + 1).min(self.blocks.len()) } else { block.min(self.blocks.len()) };
        self.blocks.insert(ix, Entry::new(Block::empty_paragraph(), None));
        Caret { path: TextPath::top(ix), at: 0 }
    }

    /// Enter inside a blockquote paragraph/heading, matching Electron's
    /// `chainCommands(liftEmptyBlock, splitBlock)`.
    pub(crate) fn enter_in_quote(&mut self, caret: &Caret) -> Caret {
        let p = &caret.path;
        let Some(&Step::Quote(i)) = p.steps.last() else {
            return caret.clone();
        };
        let Some(mut left) = self.flat(p) else { return caret.clone() };
        let parent_steps = p.steps[..p.steps.len() - 1].to_vec();
        let quote_path = TextPath { block: p.block, steps: parent_steps.clone(), cell: None };

        if left.text.is_empty() {
            let Some(Block::Quote(children)) = block_at_mut(&mut self.blocks[p.block].block, &parent_steps) else {
                return caret.clone();
            };
            let len = children.len();
            if i == 0 || i + 1 == len {
                let lifted = children.remove(i);
                let empty = children.is_empty();
                let before = i == 0 && len > 1;
                if empty {
                    self.replace_block_with(&quote_path, vec![lifted]);
                    return Caret { path: quote_path, at: 0 };
                }
                let origin = quote_path.steps.is_empty().then(|| self.hidden_defs_origin(quote_path.block)).flatten();
                let inserted = self.insert_blocks_at(&quote_path, before, vec![lifted]);
                if let Some(k) = origin && let Some(entry) = self.blocks.get_mut(inserted.block) {
                    entry.origin = Some(k);
                }
                return Caret { path: inserted, at: 0 };
            }
            // Empty middle paragraph (`0 < i < len - 1`): `liftEmptyBlock` splits
            // the enclosing quote at `before` so the lifted paragraph starts a new
            // quote (matching ProseMirror `tr.split(before)`).
            let rest_children: Vec<Block> = children.drain(i..).collect();
            let inserted = self.insert_blocks_at(&quote_path, false, vec![Block::Quote(rest_children)]);
            let mut next_path = inserted;
            next_path.steps.push(Step::Quote(0));
            return Caret { path: next_path, at: 0 };
        }

        let at_end = caret.at >= left.text.len();
        let right = left.split_off(caret.at);
        let Some(Block::Quote(children)) = block_at_mut(&mut self.blocks[p.block].block, &parent_steps) else {
            return caret.clone();
        };
        let next_child = match &mut children[i] {
            Block::Heading { level, content } if !at_end => {
                *content = left.to_inlines();
                Block::Heading { level: *level, content: right.to_inlines() }
            }
            Block::Paragraph(inl) | Block::Heading { content: inl, .. } => {
                *inl = left.to_inlines();
                Block::Paragraph(right.to_inlines())
            }
            _ => return caret.clone(),
        };
        children.insert(i + 1, next_child);
        let mut next_steps = parent_steps;
        next_steps.push(Step::Quote(i + 1));
        Caret { path: TextPath { block: p.block, steps: next_steps, cell: None }, at: 0 }
    }

    /// Backspace at start of the first child of a blockquote (`Step::Quote(0)`):
    /// joins onto a previous sibling quote if any, else lifts it out before the quote.
    pub(crate) fn lift_or_merge_first_quote_child(&mut self, caret: &Caret) -> Option<Caret> {
        let p = &caret.path;
        let Some(&Step::Quote(0)) = p.steps.last() else {
            return None;
        };
        let parent_steps = p.steps[..p.steps.len() - 1].to_vec();
        let quote_path = TextPath { block: p.block, steps: parent_steps, cell: None };

        if let Some(prev) = sibling_before(&quote_path) {
            if matches!(self.node(&prev), Some(Block::Quote(_))) {
                let removed_origin = quote_path.steps.is_empty().then(|| self.hidden_defs_origin(quote_path.block)).flatten();
                let Some(Block::Quote(moved)) = self.take_block(&quote_path) else {
                    return None;
                };
                let Some(Block::Quote(prev_children)) = self.node_mut(&prev) else {
                    return None;
                };
                let first_moved = prev_children.len();
                prev_children.extend(moved);
                let mut next_path = prev;
                next_path.steps.push(Step::Quote(first_moved));
                let shift = self.rescue_hidden_defs(removed_origin, next_path.block);
                next_path.block += shift;
                return Some(Caret { path: next_path, at: 0 });
            }
        }

        let Some(Block::Quote(children)) = self.node_mut(&quote_path) else {
            return None;
        };
        if children.is_empty() {
            return None;
        }
        let lifted = children.remove(0);
        if children.is_empty() {
            self.replace_block_with(&quote_path, vec![lifted]);
            Some(Caret { path: quote_path, at: 0 })
        } else {
            let origin = quote_path.steps.is_empty().then(|| self.hidden_defs_origin(quote_path.block)).flatten();
            let inserted = self.insert_blocks_at(&quote_path, true, vec![lifted]);
            if let Some(k) = origin && let Some(entry) = self.blocks.get_mut(inserted.block) {
                entry.origin = Some(k);
            }
            Some(Caret { path: inserted, at: 0 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{FormatMark, apply_input_rule, insert_text_with_marks, toggle_format_selection};
    use crate::table::TableEdit;

    fn qpath(block: usize, quote: &[usize]) -> TextPath {
        TextPath {
            block,
            steps: quote.iter().copied().map(Step::Quote).collect(),
            cell: None,
        }
    }

    #[test]
    fn untouched_quotes_round_trip_byte_for_byte() {
        for src in [
            "> plain\n",
            ">hello\n",
            "> first\nlazy second\n",
            "> a\n>\n> b\n",
            "> outer\n>\n> > inner\n",
            "> intro\n>\n> - item 1\n> - item 2\n",
            "> ```rust\n> fn f() {}\n> ```\n",
            "> | A | B |\n> | :--- | ---: |\n> | 1 | 2 |\n",
            "> $$\n> x^2\n> $$\n",
            ">\n",
            "> \n",
        ] {
            assert_eq!(Document::open(src).save(), src, "src={src:?}");
        }
    }

    #[test]
    fn typing_and_marks_match_electron() {
        let mut doc = Document::open("> hello\n");
        let p = qpath(0, &[0]);
        let c = doc.insert_text(&Caret { path: p.clone(), at: 5 }, " world");
        assert_eq!(c.at, 11);
        assert_eq!(doc.save(), "> hello world\n");

        doc.delete_range(&p, 5, 11);
        assert_eq!(doc.save(), "> hello\n");

        let mut doc = Document::open(">hello\n");
        doc.insert_text(&Caret { path: qpath(0, &[0]), at: 5 }, "!");
        assert_eq!(doc.save(), ">hello!\n");

        let mut doc = Document::open("> first line\nlazy second\n");
        let p = qpath(0, &[0]);
        let len = doc.flat(&p).unwrap().text.len();
        doc.insert_text(&Caret { path: p, at: len }, "!");
        assert_eq!(doc.save(), "> first line\nlazy second!\n");

        let mut doc = Document::open("> **bold** text\n");
        let p = qpath(0, &[0]);
        assert!(toggle_format_selection(
            &mut doc,
            &Caret { path: p.clone(), at: 0 },
            &Caret { path: p, at: 4 },
            FormatMark::Em,
        ));
        assert_eq!(doc.save(), "> ***bold*** text\n");
    }

    #[test]
    fn enter_splitting_and_leaving_quote_match_electron() {
        let mut doc = Document::open("> hello\n");
        let c = doc.enter(&Caret { path: qpath(0, &[0]), at: 5 });
        assert_eq!(c, Caret { path: qpath(0, &[1]), at: 0 });
        assert_eq!(doc.save(), "> hello\n");

        let c = doc.enter(&c);
        assert_eq!(c, Caret { path: TextPath::top(1), at: 0 });
        assert_eq!(doc.save(), "> hello\n\n\n");
        let c = doc.insert_text(&c, "out");
        assert_eq!(c.at, 3);
        assert_eq!(doc.save(), "> hello\n\nout\n");

        let mut doc = Document::open("> hello world\n");
        let c = doc.enter(&Caret { path: qpath(0, &[0]), at: 5 });
        assert_eq!(c, Caret { path: qpath(0, &[1]), at: 0 });
        assert_eq!(doc.save(), "> hello\n>\n>  world\n");

        let mut doc = Document::open("> hello\n");
        let c = doc.enter(&Caret { path: qpath(0, &[0]), at: 0 });
        assert_eq!(c, Caret { path: qpath(0, &[1]), at: 0 });
        assert_eq!(doc.save(), "> \n>\n> hello\n");

        let mut doc = Document::open("> one\n>\n> two\n");
        let c = doc.delete_range(&qpath(0, &[0]), 0, 3);
        assert_eq!(doc.save(), "> \n>\n> two\n");
        let c = doc.enter(&c);
        assert_eq!(c, Caret { path: TextPath::top(0), at: 0 });
        assert_eq!(doc.save(), "\n\n> two\n");

        let mut doc = Document::open("> a\n>\n> b\n>\n> c\n");
        let c = doc.delete_range(&qpath(0, &[1]), 0, 1);
        let c = doc.enter(&c);
        assert_eq!(c, Caret { path: qpath(1, &[0]), at: 0 });
        assert_eq!(doc.save(), "> a\n\n> \n>\n> c\n");
    }

    #[test]
    fn backspace_lifting_and_joining_match_electron() {
        let mut doc = Document::open("> only\n");
        let c = doc.join_backward(&Caret { path: qpath(0, &[0]), at: 0 }).unwrap();
        assert_eq!(c, Caret { path: TextPath::top(0), at: 0 });
        assert_eq!(doc.save(), "only\n");

        let mut doc = Document::open("before\n\n> one\n>\n> two\n");
        let c = doc.join_backward(&Caret { path: qpath(1, &[0]), at: 0 }).unwrap();
        assert_eq!(c, Caret { path: TextPath::top(1), at: 0 });
        assert_eq!(doc.save(), "before\n\none\n\n> two\n");

        let mut doc = Document::open("> one\n>\n> two\n");
        let c = doc.join_backward(&Caret { path: qpath(0, &[1]), at: 0 }).unwrap();
        assert_eq!(c, Caret { path: qpath(0, &[0]), at: 3 });
        assert_eq!(doc.save(), "> onetwo\n");

        let mut doc = Document::open("> one\n\nafter\n");
        let c = doc.join_backward(&Caret { path: TextPath::top(1), at: 0 }).unwrap();
        assert_eq!(c, Caret { path: qpath(0, &[1]), at: 0 });
        assert_eq!(doc.save(), "> one\n>\n> after\n");

        let mut doc = Document::open("> a\n\n> b\n");
        let c = doc.join_backward(&Caret { path: qpath(1, &[0]), at: 0 }).unwrap();
        assert_eq!(c, Caret { path: qpath(0, &[1]), at: 0 });
        assert_eq!(doc.save(), "> a\n>\n> b\n");

        let mut doc = Document::open("before\n\n> one\n>\n> two\n");
        let (c, _) = doc.delete_at_boundary(&Caret { path: TextPath::top(0), at: 6 }, true).unwrap();
        assert_eq!(c, crate::edit::Landing::Caret(Caret { path: TextPath::top(0), at: 6 }));
        assert_eq!(doc.save(), "before\n\none\n\n> two\n");

        let mut doc = Document::open("> hello\n");
        doc.insert_text(&Caret { path: qpath(0, &[0]), at: 5 }, " *x*");
        assert_eq!(doc.save(), "> hello \\*x\\*\n");
    }

    #[test]
    fn nested_quotes_and_quote_with_list_match_electron() {
        let mut doc = Document::open("> outer\n>\n> > inner\n");
        let c = doc.enter(&Caret { path: qpath(0, &[1, 0]), at: 5 });
        assert_eq!(c, Caret { path: qpath(0, &[1, 1]), at: 0 });
        assert_eq!(doc.save(), "> outer\n>\n> > inner\n");
        let c = doc.enter(&c);
        assert_eq!(c, Caret { path: qpath(0, &[2]), at: 0 });
        let c = doc.insert_text(&c, "back");
        assert_eq!(c.at, 4);
        assert_eq!(doc.save(), "> outer\n>\n> > inner\n>\n> back\n");

        let mut doc = Document::open("> outer\n>\n> > inner\n");
        let c = doc.join_backward(&Caret { path: qpath(0, &[1, 0]), at: 0 }).unwrap();
        assert_eq!(c, Caret { path: qpath(0, &[1]), at: 0 });
        assert_eq!(doc.save(), "> outer\n>\n> inner\n");

        let mut doc = Document::open("> intro\n>\n> - item 1\n> - item 2\n");
        doc.insert_text(&Caret { path: qpath(0, &[0]), at: 5 }, "!");
        assert_eq!(doc.save(), "> intro!\n>\n> - item 1\n> - item 2\n");
    }

    #[test]
    fn lists_inside_quotes_match_electron() {
        // Enter twice leaves list into quote; Enter third time leaves quote.
        let mut doc = Document::open("> - a\n> - b\n");
        let b_path = TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(1, 0)], cell: None };
        let c = doc.enter(&Caret { path: b_path, at: 1 });
        let c = doc.enter(&c);
        assert_eq!(c, Caret { path: qpath(0, &[1]), at: 0 });
        doc.insert_text(&c, "in-quote");
        assert_eq!(doc.save(), "> - a\n> - b\n>\n> in-quote\n");

        let mut doc2 = Document::open("> - a\n> - b\n");
        let b_path2 = TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(1, 0)], cell: None };
        let c = doc2.enter(&Caret { path: b_path2, at: 1 });
        let c = doc2.enter(&c);
        let c = doc2.enter(&c);
        assert_eq!(c, Caret { path: TextPath::top(1), at: 0 });
        doc2.insert_text(&c, "outside");
        assert_eq!(doc2.save(), "> - a\n> - b\n\noutside\n");

        // Backspace at first item lifts into quote, second lifts out of quote.
        let mut doc3 = Document::open("> - a\n> - b\n");
        let a_path = TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(0, 0)], cell: None };
        let c = doc3.join_backward(&Caret { path: a_path, at: 0 }).unwrap();
        assert_eq!(doc3.save(), "> a\n>\n> - b\n");
        doc3.join_backward(&c).unwrap();
        assert_eq!(doc3.save(), "a\n\n> - b\n");

        // Backspace on paragraph after list in quote pulls into list.
        let mut doc4 = Document::open("> - a\n>\n> after\n");
        let c = doc4.join_backward(&Caret { path: qpath(0, &[1]), at: 0 }).unwrap();
        assert_eq!(c.path.steps, vec![Step::Quote(0), Step::List(1, 0)]);
        assert_eq!(doc4.save(), "> - a\n> - after\n");

        // Tab & Shift+Tab inside quote list.
        let mut doc5 = Document::open("> - a\n> - b\n> - c\n");
        let b_p = TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(1, 0)], cell: None };
        let c = doc5.indent(&Caret { path: b_p.clone(), at: 0 }).unwrap();
        assert_eq!(doc5.save(), "> - a\n>   - b\n> - c\n");
        let c = doc5.outdent(&c).unwrap();
        assert_eq!(c.path, b_p);
        assert_eq!(doc5.save(), "> - a\n> - b\n> - c\n");
        doc5.outdent(&c).unwrap();
        assert_eq!(doc5.save(), "> - a\n>\n> b\n>\n> - c\n");

        // Task list toggle & Enter in quote.
        let mut doc6 = Document::open("> - [ ] todo\n> - [x] done\n");
        assert!(doc6.toggle_task(&qpath(0, &[0]), 0));
        assert_eq!(doc6.save(), "> - [x] todo\n> - [x] done\n");

        // Nested quote holding a list.
        let mut doc7 = Document::open("> outer\n>\n> > - one\n> > - two\n");
        let p7 = TextPath { block: 0, steps: vec![Step::Quote(1), Step::Quote(0), Step::List(1, 0)], cell: None };
        doc7.insert_text(&Caret { path: p7, at: 3 }, "!");
        assert_eq!(doc7.save(), "> outer\n>\n> > - one\n> > - two!\n");
    }

    #[test]
    fn code_tables_and_math_inside_quotes_match_electron() {
        // Code block inside quote: typing, blank line, exit_code, fence lengthening.
        let mut d1 = Document::open("> ```rust\n> let a = 1;\n> ```\n");
        let cp = qpath(0, &[0]);
        assert!(d1.is_code(&cp));
        let c = d1.enter(&Caret { path: cp.clone(), at: 10 });
        let c = d1.enter(&c);
        d1.insert_text(&c, "let b = 2;");
        assert_eq!(d1.save(), "> ```rust\n> let a = 1;\n> \n> let b = 2;\n> ```\n");
        let ex = d1.exit_code(&Caret { path: cp, at: 0 }).unwrap();
        assert_eq!(ex, Caret { path: qpath(0, &[1]), at: 0 });
        d1.insert_text(&ex, "after");
        assert_eq!(d1.save(), "> ```rust\n> let a = 1;\n> \n> let b = 2;\n> ```\n>\n> after\n");

        // Table inside quote: cell edit, padded edit, pipe escape, addRowAfter.
        let mut d2 = Document::open("> | Name   | Val |\n> | ------ | --- |\n> | apple  | 1   |\n");
        let tp = TextPath { block: 0, steps: vec![Step::Quote(0)], cell: Some((1, 0)) };
        d2.insert_text(&Caret { path: tp, at: 5 }, "pie");
        assert_eq!(d2.save(), "> | Name      | Val |\n> | -------- | --- |\n> | applepie  | 1   |\n");

        let mut d3 = Document::open("> | A | B |\n> | :--- | ---: |\n> | 1 | 2 |\n");
        assert!(d3.edit_table(&qpath(0, &[0]), 1, 0, TableEdit::AddRowAfter));
        assert_eq!(d3.save(), "> | A | B |\n> | :-- | --: |\n> | 1 | 2 |\n> |   |   |\n");

        // Display formula inside quote: single-line & multi-line edit, exit.
        let mut d4 = Document::open("> $$x^2$$\n");
        let mp = qpath(0, &[0]);
        assert!(d4.is_math_display(&mp));
        d4.insert_text(&Caret { path: mp.clone(), at: 3 }, "+1");
        assert_eq!(d4.save(), "> $$x^2+1$$\n");

        let mut d4m = Document::open("> $$\n> x^2\n> $$\n");
        let mp_m = qpath(0, &[0]);
        d4m.insert_text(&Caret { path: mp_m.clone(), at: 3 }, "+1");
        let ex4 = d4m.exit_math_display(&Caret { path: mp_m, at: 0 }).unwrap();
        d4m.insert_text(&ex4, "next");
        assert_eq!(d4m.save(), "> $$\n> x^2+1\n> $$\n>\n> next\n");
    }

    #[test]
    fn input_rules_and_paste_and_selection_in_quote() {
        let mut d = Document::open("hello\n\nafter\n");
        let mut c = Caret { path: TextPath::top(0), at: 0 };
        c = insert_text_with_marks(&mut d, &c, ">", None);
        c = insert_text_with_marks(&mut d, &c, " ", None);
        let res = apply_input_rule(&mut d, &c, 1).unwrap();
        assert_eq!(res.caret, Caret { path: qpath(0, &[0]), at: 0 });
        insert_text_with_marks(&mut d, &res.caret, "X", None);
        assert_eq!(d.save(), "> Xhello\n\nafter\n");

        // Nested `> ` inside quote
        let mut d = Document::open("> hi\n");
        let mut c = Caret { path: qpath(0, &[0]), at: 0 };
        c = insert_text_with_marks(&mut d, &c, ">", None);
        c = insert_text_with_marks(&mut d, &c, " ", None);
        let res = apply_input_rule(&mut d, &c, 1).unwrap();
        assert_eq!(res.caret, Caret { path: qpath(0, &[0, 0]), at: 0 });
        assert_eq!(d.save(), "> > hi\n");

        // `- `, `[ ] `, `1. `, ```` ```rs ````, `$$ ` inside quote
        let mut dl = Document::open("> \n");
        let p = qpath(0, &[0]);
        let c = insert_text_with_marks(&mut dl, &Caret { path: p, at: 0 }, "- ", None);
        let res = apply_input_rule(&mut dl, &c, 1).unwrap();
        let c = insert_text_with_marks(&mut dl, &res.caret, "[ ] ", None);
        let res = apply_input_rule(&mut dl, &c, 1).unwrap();
        insert_text_with_marks(&mut dl, &res.caret, "task", None);
        assert_eq!(dl.save(), "> - [ ] task\n");

        let mut dc = Document::open("> \n");
        let c = insert_text_with_marks(&mut dc, &Caret { path: qpath(0, &[0]), at: 0 }, "```rs ", None);
        let res = apply_input_rule(&mut dc, &c, 1).unwrap();
        insert_text_with_marks(&mut dc, &res.caret, "let x = 1;", None);
        assert_eq!(dc.save(), "> ```rs\n> let x = 1;\n> ```\n");

        let mut dm = Document::open("> \n");
        let c = insert_text_with_marks(&mut dm, &Caret { path: qpath(0, &[0]), at: 0 }, "$$ ", None);
        let res = apply_input_rule(&mut dm, &c, 1).unwrap();
        insert_text_with_marks(&mut dm, &res.caret, "a^2", None);
        assert_eq!(dm.save(), "> $$\n> a^2\n> $$\n");

        // Paste multi-paragraph inside quote
        let mut d = Document::open("> headtail\n");
        let c = d.paste(&Caret { path: qpath(0, &[0]), at: 4 }, "one\n\ntwo");
        assert_eq!(c, Caret { path: qpath(0, &[1]), at: 3 });
        assert_eq!(d.save(), "> headone\n>\n> twotail\n");

        // Copy & delete across two paragraphs in quote
        let d = Document::open("> first\n>\n> second\n");
        let a = Caret { path: qpath(0, &[0]), at: 2 };
        let b = Caret { path: qpath(0, &[1]), at: 3 };
        assert_eq!(d.copy_markdown(&a, &b), "> rst\n>\n> sec");
        let mut d2 = d.clone();
        let c = d2.delete_between(&a, &b);
        assert_eq!(c, a);
        assert_eq!(d2.save(), "> fiond\n");

        // Adjacent bullet lists in quote match prosemirror-markdown's flushClose(3)
        let mut da = Document::open("> - one\n>   - sub\n> - two\n");
        let p = Caret { path: TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(0, 0)], cell: None }, at: 3 };
        let c = da.enter(&p);
        let c = insert_text_with_marks(&mut da, &c, "mid", None);
        let c = da.enter(&c);
        let c = da.enter(&c);
        insert_text_with_marks(&mut da, &c, "p", None);
        assert_eq!(da.save(), "> - one\n> - mid\n>\n> p\n>\n> - sub\n>\n>\n> - two\n");
    }

    #[test]
    fn editing_a_nested_quote_after_a_tight_list_keeps_the_rest_of_the_quote() {
        for eol in ["\n", "\r\n"] {
            // Lifting `inner` out of a nested quote placed directly after a tight list keeps `_rest_`.
            let src = "> - a\n> > inner\n>\n> _rest_\n".replace('\n', eol);
            let mut doc = Document::open(&src);
            assert_eq!(doc.save(), src);
            let inner = TextPath { block: 0, steps: vec![Step::Quote(1), Step::Quote(0)], cell: None };
            doc.join_backward(&Caret { path: inner, at: 0 }).unwrap();
            let saved = doc.save();
            assert_eq!(saved, "> - a\n>\n> inner\n>\n> _rest_\n".replace('\n', eol));

            // Inserting a paragraph between the tight list and the nested quote keeps `_rest_`.
            let mut doc = Document::open(&src);
            let list_item = TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(0, 0)], cell: None };
            let c = doc.enter(&Caret { path: list_item, at: 1 });
            let c = doc.enter(&c);
            doc.insert_text(&c, "mid");
            let saved = doc.save();
            assert_eq!(saved, "> - a\n>\n> mid\n>\n> > inner\n>\n> _rest_\n".replace('\n', eol));

            // Editing `a` or `inner` when the nested quote sits inside a tight list item keeps `_rest_`.
            let src = "> - a\n>   > inner\n>\n> _rest_\n".replace('\n', eol);
            let mut doc = Document::open(&src);
            let a_path = TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(0, 0)], cell: None };
            doc.insert_text(&Caret { path: a_path, at: 1 }, "!");
            assert_eq!(doc.save(), "> - a!\n>   > inner\n>\n> _rest_\n".replace('\n', eol));
            let in_path = TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(0, 1), Step::Quote(0)], cell: None };
            doc.insert_text(&Caret { path: in_path, at: 5 }, "!");
            assert_eq!(doc.save(), "> - a!\n>   > inner!\n>\n> _rest_\n".replace('\n', eol));
        }
    }

    #[test]
    fn a_line_ending_stands_where_the_whole_ending_ends() {
        let raw = "> ab\r\n> c\r\n";
        let places = quote_places(raw, "ab\nc\n", 0);
        assert_eq!(places, [2, 3, 5, 8, 10, 11]);
        // The first line with its ending, all of it.
        assert_eq!(quote_range(&places, 0..3), Some(2..6));
        assert_eq!(quote_places(raw, "ab\r\nc\r\n", 0), [2, 3, 4, 5, 8, 9, 10, 11]);
    }
}
