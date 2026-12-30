//! `<details>` folds as the Electron editor reads, edits and writes them
//! (`src/rich/markdown.js`: `foldDetails`, the `details` node and its
//! writer; `src/rich/details.js`): a `<details>` line with its
//! `<summary>…</summary>` (one HTML block), Markdown blocks, then a
//! `</details>` line at the same level become one container block, its
//! summary line editable as a paragraph (`children[0]`) and its blocks
//! through the usual editors (`Step::Details`). The tags are kept as
//! written (`head`, `tail`, `close`). Whether a fold is folded is the
//! editor's view, never written: folded when read unless written
//! `<details open>`.

use crate::doc::Document;
use crate::edit::{Caret, Step, TextPath, block_at_mut, is_text};
use crate::model::{Block, Inline, RawKind};
use crate::read::Span;
use std::ops::Range;

/// A fold's tags as written, and whether it is folded in the editor (not
/// part of the note: two folds differing only in it are equal).
#[derive(Debug, Clone, Eq)]
pub struct Fold {
    /// Process-unique identity of this fold block (never written or compared in `PartialEq`/`Hash`).
    pub id: crate::model::BlockId,
    /// `<details …>` up to and including `<summary …>`.
    pub head: String,
    /// `</summary>` and the spaces after it.
    pub tail: String,
    /// The `</details>` line.
    pub close: String,
    /// Written `<details open>`.
    pub open: bool,
    /// Folded in the editor now.
    pub folded: bool,
}

impl Fold {
    /// Default tags for a newly inserted or wrapped `<details>` block (`<details open>` unset, unfolded in view).
    pub fn new_default() -> Self {
        Self {
            id: crate::model::BlockId::new(),
            head: "<details>\n<summary>".into(),
            tail: "</summary>".into(),
            close: "</details>".into(),
            open: false,
            folded: false,
        }
    }

    /// Sets or removes the saved `open` attribute on `<details ...>` in `self.head`.
    pub fn set_open_attr(&mut self, open: bool) -> bool {
        if self.open == open {
            return false;
        }
        let Some(gt) = self.head.find('>') else {
            return false;
        };
        if open {
            if !written_open(&self.head) {
                self.head.insert_str(gt, " open");
            }
        } else {
            let tag = &self.head[..gt];
            let lower = tag.to_ascii_lowercase();
            let mut from = "<details".len().min(gt);
            let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            let mut remove_range = None;
            while let Some(k) = lower[from..].find("open") {
                let k = from + k;
                if !word(lower[..k].chars().next_back()) && !word(lower[k + 4..].chars().next()) {
                    let ws_start = tag[..k]
                        .char_indices()
                        .rev()
                        .take_while(|(_, c)| c.is_whitespace())
                        .last()
                        .map_or(k, |(i, _)| i);
                    let mut end = k + 4;
                    let after = &tag[end..];
                    let trimmed = after.trim_start_matches(char::is_whitespace);
                    if let Some(rest) = trimmed.strip_prefix('=') {
                        let val_ws = rest.len() - rest.trim_start_matches(char::is_whitespace).len();
                        let val = &rest[val_ws..];
                        let val_len = if let Some(q) = val.chars().next().filter(|&c| c == '"' || c == '\'') {
                            val[1..].find(q).map_or(val.len(), |i| i + 2)
                        } else {
                            val.find(char::is_whitespace).unwrap_or(val.len())
                        };
                        end = gt - trimmed.len() + 1 + val_ws + val_len;
                    }
                    remove_range = Some(ws_start..end);
                    break;
                }
                from = k + 1;
            }
            if let Some(r) = remove_range {
                self.head.replace_range(r, "");
            }
        }
        self.open = open;
        true
    }
}

impl PartialEq for Fold {
    fn eq(&self, o: &Fold) -> bool {
        self.head == o.head && self.tail == o.tail && self.close == o.close && self.open == o.open
    }
}

fn starts_ci(s: &str, pat: &str) -> bool {
    s.len() >= pat.len() && s.as_bytes()[..pat.len()].eq_ignore_ascii_case(pat.as_bytes())
}

/// `<details(?:\s[^>]*)?>` at the start of `s`, case-insensitively: its length.
pub(crate) fn open_tag_len(s: &str) -> Option<usize> {
    open_tag(s, "details")
}

/// `<name(?:\s[^>]*)?>` at the start of `s`, case-insensitively: its length.
fn open_tag(s: &str, name: &str) -> Option<usize> {
    let tag = format!("<{name}");
    if !starts_ci(s, &tag) {
        return None;
    }
    let rest = &s[tag.len()..];
    let c = rest.chars().next()?;
    if c == '>' {
        return Some(tag.len() + 1);
    }
    if !c.is_whitespace() {
        return None;
    }
    let gt = rest.find('>')?;
    Some(tag.len() + gt + 1)
}

#[cfg(test)]
thread_local! {
    /// Bytes inspected by `match_open` on this thread, for linear-time tests.
    static MATCH_OPEN_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_match_open_bytes() -> usize {
    MATCH_OPEN_BYTES.replace(0)
}

#[cfg(test)]
fn count_match_open_bytes(n: usize) {
    MATCH_OPEN_BYTES.set(MATCH_OPEN_BYTES.get() + n);
}

/// Electron's `DETAILS_OPEN` on an HTML block's text: the head (`<details>`
/// to `<summary>`), the summary's Markdown and the tail (`</summary>`).
pub fn match_open(text: &str) -> Option<(String, String, String)> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let at = summary_head_len(text)?;
    #[cfg(test)]
    count_match_open_bytes(at);
    let head = &text[..at];
    let rest = &text[at..];
    let nl = rest.find('\n');
    #[cfg(test)]
    count_match_open_bytes(nl.map_or(rest.len(), |p| p + 1));
    if nl.is_some() {
        return None;
    }
    // `([^\n]*?)(<\/summary>[ \t]*)$`: the first `</summary>` with only
    // spaces after it, so the one the line ends with (read once, from the end).
    const CLOSE: &[u8] = b"</summary>";
    let trimmed_len = rest.trim_end_matches(line_end_space).len();
    #[cfg(test)]
    count_match_open_bytes((rest.len() - trimmed_len) + CLOSE.len().min(trimmed_len));
    let k = trimmed_len.checked_sub(CLOSE.len())?;
    rest.as_bytes()[k..k + CLOSE.len()]
        .eq_ignore_ascii_case(CLOSE)
        .then(|| (head.to_string(), rest[..k].to_string(), rest[k..].to_string()))
}

/// The length of `match_open`'s head on a line-end-stripped text:
/// `<details …>`, spaces, at most one line end, spaces, `<summary …>`.
pub(crate) fn summary_head_len(text: &str) -> Option<usize> {
    let mut at = open_tag(text, "details")?;
    let skip = |s: &str, at: usize| at + s[at..].len() - s[at..].trim_start_matches([' ', '\t']).len();
    at = skip(text, at);
    // A CRLF note keeps its `\r` in the head, so saving writes it back.
    if text[at..].starts_with("\r\n") {
        at += 2;
    } else if text[at..].starts_with('\n') {
        at += 1;
    }
    at = skip(text, at);
    Some(at + open_tag(&text[at..], "summary")?)
}

/// Electron's `DETAILS_CLOSE`: `</details>` alone on its line.
pub fn is_close(text: &str) -> bool {
    let text = text.strip_suffix('\n').unwrap_or(text);
    starts_ci(text, "</details>") && text["</details>".len()..].chars().all(line_end_space)
}

/// Spaces and tabs at the end of a line, and the `\r` of a CRLF line end
/// (kept in the fold's strings, so a CRLF note saves as CRLF).
fn line_end_space(c: char) -> bool {
    c == ' ' || c == '\t' || c == '\r'
}

/// `/<details\s[^>]*\bopen\b/i` on the head.
fn written_open(head: &str) -> bool {
    let Some(gt) = head.find('>') else { return false };
    let attrs = &head["<details".len().min(gt)..gt];
    if !attrs.chars().next().is_some_and(char::is_whitespace) {
        return false;
    }
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let lower = attrs.to_ascii_lowercase();
    let mut from = 1;
    while let Some(k) = lower[from..].find("open") {
        let k = from + k;
        if !word(lower[..k].chars().next_back()) && !word(lower[k + 4..].chars().next()) {
            return true;
        }
        from = k + 1;
    }
    false
}

/// The summary's Markdown as inline content (`md.parseInline`).
fn summary_inlines(src: &str) -> Vec<Inline> {
    // As `md.parseInline` reads it: a leading `#` or `1.` is text, not a block.
    crate::rawview::parse_cell_inlines(src)
}

fn html_text(b: &Block) -> Option<&str> {
    match b {
        Block::Raw { source, kind: RawKind::Html, .. } => Some(source),
        _ => None,
    }
}

/// Pairs of an opening and a closing fold among sibling texts, as
/// `foldDetails` pairs them: a close goes with the last opening still open.
fn pairs<'a>(texts: impl Iterator<Item = Option<&'a str>>) -> Vec<(usize, usize)> {
    let mut stack = Vec::new();
    let mut out = Vec::new();
    for (i, t) in texts.enumerate() {
        let Some(t) = t else { continue };
        if match_open(t).is_some() {
            stack.push(i);
        } else if is_close(t) {
            if let Some(o) = stack.pop() {
                out.push((o, i));
            }
        }
    }
    out
}

/// Sibling blocks with every paired `<details>`…`</details>` made a fold.
pub fn fold_blocks(blocks: Vec<Block>) -> Vec<Block> {
    fold_blocks_with_folds(blocks, None, None).0
}

pub(crate) fn fold_blocks_with_folds(
    blocks: Vec<Block>,
    folds: Option<Vec<crate::read::FoldNode>>,
    locs: Option<Vec<crate::read::LocNode>>,
) -> (Vec<Block>, Vec<crate::read::FoldNode>, Vec<crate::read::LocNode>) {
    let found = pairs(blocks.iter().map(html_text));
    if found.is_empty() {
        return (blocks, folds.unwrap_or_default(), locs.unwrap_or_default());
    }
    let close_of: std::collections::HashMap<usize, usize> = found.into_iter().collect();
    let mut slots: Vec<Option<Block>> = blocks.into_iter().map(Some).collect();
    let mut fold_slots: Vec<Option<crate::read::FoldNode>> = match folds {
        Some(mut f) => {
            f.resize_with(slots.len(), || crate::read::FoldNode::None);
            f.into_iter().map(Some).collect()
        }
        None => Vec::new(),
    };
    let mut loc_slots: Vec<Option<crate::read::LocNode>> = match locs {
        Some(mut l) => {
            l.resize_with(slots.len(), || crate::read::LocNode::None);
            l.into_iter().map(Some).collect()
        }
        None => Vec::new(),
    };
    fn build(
        slots: &mut [Option<Block>],
        fold_slots: &mut [Option<crate::read::FoldNode>],
        loc_slots: &mut [Option<crate::read::LocNode>],
        base: usize,
        close_of: &std::collections::HashMap<usize, usize>,
        out_folds: Option<&mut Vec<crate::read::FoldNode>>,
        out_locs: Option<&mut Vec<crate::read::LocNode>>,
    ) -> Vec<Block> {
        let mut out = Vec::new();
        let mut out_folds = out_folds;
        let mut out_locs = out_locs;
        let mut i = 0;
        while i < slots.len() {
            if let Some(&j) = close_of.get(&(base + i)) {
                let j = j - base;
                let open = slots[i].take().unwrap();
                let close = slots[j].take().unwrap();
                let (head, summary, tail) = match_open(html_text(&open).unwrap()).unwrap();
                let open_attr = written_open(&head);
                let mut children = vec![Block::Paragraph(summary_inlines(&summary))];
                let mut inner_folds = Vec::new();
                let mut inner_locs = Vec::new();
                let inner_out = if out_folds.is_some() {
                    Some(&mut inner_folds)
                } else {
                    None
                };
                let inner_loc_out = if out_locs.is_some() {
                    Some(&mut inner_locs)
                } else {
                    None
                };
                children.extend(build(
                    &mut slots[i + 1..j],
                    fold_slots,
                    loc_slots,
                    base + i + 1,
                    close_of,
                    inner_out,
                    inner_loc_out,
                ));
                if let Some(of) = out_folds.as_deref_mut() {
                    let open_tag = fold_slots
                        .get_mut(base + i)
                        .and_then(Option::take)
                        .and_then(|n| match n {
                            crate::read::FoldNode::HtmlOpen { open_tag, .. } => Some(open_tag),
                            _ => None,
                        })
                        .unwrap_or(0..0);
                    if let Some(c) = fold_slots.get_mut(base + j) {
                        c.take();
                    }
                    let mut all_children = Vec::with_capacity(inner_folds.len() + 1);
                    all_children.push(crate::read::FoldNode::None);
                    all_children.extend(inner_folds);
                    of.push(crate::read::FoldNode::Details(open_tag, all_children));
                }
                if let Some(ol) = out_locs.as_deref_mut() {
                    let open_start = loc_slots
                        .get_mut(base + i)
                        .and_then(Option::take)
                        .and_then(|n| match n {
                            crate::read::LocNode::Leaf(off, _) => Some(off),
                            _ => None,
                        })
                        .unwrap_or(0);
                    if let Some(c) = loc_slots.get_mut(base + j) {
                        c.take();
                    }
                    let mut all_locs = Vec::with_capacity(inner_locs.len() + 1);
                    all_locs.push(crate::read::LocNode::None);
                    all_locs.extend(inner_locs);
                    ol.push(crate::read::LocNode::Details(open_start, all_locs));
                }
                let close = html_text(&close).unwrap().to_string();
                out.push(Block::Details { fold: Fold { id: crate::model::BlockId::new(), head, tail, close, open: open_attr, folded: !open_attr }, children });
                i = j + 1;
            } else {
                out.extend(slots[i].take());
                if let Some(of) = out_folds.as_deref_mut() {
                    let node = fold_slots
                        .get_mut(base + i)
                        .and_then(Option::take)
                        .unwrap_or(crate::read::FoldNode::None);
                    of.push(node);
                }
                if let Some(ol) = out_locs.as_deref_mut() {
                    let node = loc_slots
                        .get_mut(base + i)
                        .and_then(Option::take)
                        .unwrap_or(crate::read::LocNode::None);
                    ol.push(node);
                }
                i += 1;
            }
        }
        out
    }
    let want_folds = !fold_slots.is_empty();
    let want_locs = !loc_slots.is_empty();
    let mut out_folds = Vec::new();
    let mut out_locs = Vec::new();
    let out = build(
        &mut slots,
        &mut fold_slots,
        &mut loc_slots,
        0,
        &close_of,
        want_folds.then_some(&mut out_folds),
        want_locs.then_some(&mut out_locs),
    );
    (out, out_folds, out_locs)
}

/// Top-level spans with each outermost fold made one span (read as one
/// block), as Electron's `load` takes a fold's lines as one block.
pub(crate) fn group_spans(src: &str, spans: Vec<Span>) -> Vec<Span> {
    let found = pairs(spans.iter().map(|s| (s.raw == Some(RawKind::Html)).then(|| &src[s.from..s.to])));
    if found.is_empty() {
        return spans;
    }
    let outer: Vec<(usize, usize)> =
        found.iter().copied().filter(|&(i, j)| !found.iter().any(|&(a, b)| a < i && j < b)).collect();
    let mut out = Vec::new();
    let mut k = 0;
    while k < spans.len() {
        if let Some(&(_, j)) = outer.iter().find(|&&(i, _)| i == k) {
            out.push(Span { from: spans[k].from, to: spans[j].to, raw: None });
            k = j + 1;
        } else {
            out.push(spans[k].clone());
            k += 1;
        }
    }
    out
}

/// A fold's summary inlines and its blocks.
pub fn parts(children: &[Block]) -> (&[Inline], &[Block]) {
    match children.split_first() {
        Some((Block::Paragraph(i) | Block::Heading { content: i, .. }, rest)) => (i, rest),
        _ => (&[], children),
    }
}

impl crate::quote::PmWriter {
    /// Electron's `details` writer: the head, the summary, the tail, then
    /// the blocks, then the close tag, each a block of its own.
    pub(crate) fn render_details(&mut self, fold: &Fold, children: &[Block], escaping: bool) {
        let (summary, body) = parts(children);
        self.write(&fold.head);
        let md = crate::write::write_inlines(summary, escaping);
        self.write("");
        self.out.push_str(&md);
        self.write(&fold.tail);
        self.closed = crate::quote::Closed::Other;
        for b in body {
            self.render_child(b, escaping);
        }
        self.write(&fold.close);
        self.closed = crate::quote::Closed::Other;
    }
}

/// A fold as Markdown, unindented (`serializeNodes`).
pub fn serialize(fold: &Fold, children: &[Block], escaping: bool) -> String {
    let mut w = crate::quote::PmWriter::new();
    w.render_details(fold, children, escaping);
    w.out.trim_end_matches('\n').to_string()
}

/// Whether the caret at `p` is out of sight: inside the body of a folded fold.
fn hidden_at(block: &Block, steps: &[Step]) -> bool {
    let mut b = block;
    for &s in steps {
        if let (Block::Details { fold, .. }, Step::Details(i)) = (b, s) {
            if i > 0 && fold.folded {
                return true;
            }
        }
        match crate::edit::block_at(b, &[s]) {
            Some(next) => b = next,
            None => return false,
        }
    }
    false
}

impl Document {
    /// The fold at `p`, if one is there.
    pub fn fold(&self, p: &TextPath) -> Option<&Fold> {
        match self.node(p) {
            Some(Block::Details { fold, .. }) => Some(fold),
            _ => None,
        }
    }

    /// Folds or unfolds the fold at `p` (the editor's view: the note is unchanged).
    pub fn set_folded(&mut self, p: &TextPath, folded: bool) -> bool {
        match self.node_mut(p) {
            Some(Block::Details { fold, .. }) if fold.folded != folded => {
                fold.folded = folded;
                true
            }
            _ => false,
        }
    }

    /// The texts of the raw block at `raw_path`, read through `read` (excluding
    /// front matter, index runs, rules, and HTML image lines).
    pub fn raw_texts_with(
        &self,
        raw_path: &TextPath,
        mut read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<std::rc::Rc<crate::rawview::RawTexts>> {
        match self.node(raw_path) {
            Some(Block::Raw { kind, source, .. })
                if raw_path.cell.is_none()
                    && !matches!(kind, RawKind::FrontMatter | RawKind::IndexRun | RawKind::Rule) =>
            {
                let texts = read(raw_path, *kind, source);
                (*kind != RawKind::Html || !texts.is_image_line()).then_some(texts)
            }
            _ => None,
        }
    }

    /// The text of a raw block at `p`, read through `read`, whether a selection
    /// takes it or not: the block, the text's number, and the block's texts.
    pub fn raw_text_at_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<(TextPath, usize, std::rc::Rc<crate::rawview::RawTexts>)> {
        let (raw_path, number) = Self::split_raw_html_path(p)
            .filter(|(raw_path, _)| !self.is_raw_block_open(raw_path))?;
        let texts = self.raw_texts_with(&raw_path, read)?;
        texts.get(number)?;
        Some((raw_path, number, texts))
    }

    /// The texts of the raw HTML block at `raw_path`, read through `read`; a line of images is none.
    pub fn raw_html_slots_with(
        &self,
        raw_path: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<std::rc::Rc<crate::rawview::RawTexts>> {
        match self.node(raw_path) {
            Some(Block::Raw { kind: RawKind::Html, .. }) => self.raw_texts_with(raw_path, read),
            _ => None,
        }
    }

    /// If `p` addresses a selectable text slot inside a `RawKind::Html` block,
    /// returns `(raw_block_path, slot_index)`.
    pub fn raw_html_slot_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<(TextPath, usize)> {
        let (raw_path, slot) = Self::split_raw_html_path(p)
            .filter(|(raw_path, _)| !self.is_raw_block_open(raw_path))?;
        self.raw_html_slots_with(&raw_path, read)?;
        Some((raw_path, slot))
    }

    pub fn raw_html_slot_info_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<(TextPath, usize, crate::rawview::HtmlTextSlot)> {
        let (raw_path, slot) = Self::split_raw_html_path(p)
            .filter(|(raw_path, _)| !self.is_raw_block_open(raw_path))?;
        let texts = self.raw_html_slots_with(&raw_path, read)?;
        texts.slots.get(slot).cloned().map(|info| (raw_path, slot, info))
    }

    /// The table cell that shows the text at `p`, read through `read`: `p` itself
    /// for a cell of the note, the cell of an HTML table for a text of a raw block.
    pub fn cell_path_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<TextPath> {
        if p.cell.is_some() {
            return Some(p.clone());
        }
        let (raw_path, number, texts) = self.raw_text_at_with(p, read)?;
        texts.get(number).map(|text| text.drawn_at(&raw_path)).filter(|at| at.cell.is_some())
    }

    /// Whether the text block at `p` lies in the body of a folded fold, read through `read`.
    pub fn is_folded_away_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> bool {
        if self.blocks.get(p.block).is_some_and(|e| hidden_at(&e.block, &p.steps)) {
            return true;
        }
        self.raw_text_at_with(p, read).is_some_and(|(raw_path, number, texts)| {
            texts.get(number).is_some_and(|text| self.is_html_slot_hidden(&raw_path, text))
        })
    }

    /// Whether the text block at `p` lies in the body of a folded fold.
    pub fn is_folded_away(&self, p: &TextPath) -> bool {
        self.is_folded_away_with(p, |_, kind, source| {
            crate::read::with_ref_defs_arc(self.ref_defs_arc(), || crate::rawview::raw_texts_cached(kind, source))
        })
    }

    /// The caret in a folded body opens the fold (every fold holding it,
    /// except one whose summary it is in): `details.js`. Whether any opened.
    pub fn reveal_folds(&mut self, p: &TextPath) -> bool {
        let mut changed = false;
        for k in 0..p.steps.len() {
            if let Step::Details(i) = p.steps[k] {
                let direct_summary = i == 0 && k + 1 == p.steps.len();
                if direct_summary {
                    continue;
                }
                let at = TextPath { block: p.block, steps: p.steps[..k].to_vec(), cell: None };
                changed |= self.set_folded(&at, false);
            }
        }
        if let Some((raw_path, number, texts)) = self.raw_text_at(p)
            && let Some(text) = texts.get(number)
        {
            for &(fold, open) in &text.enclosing_details {
                if !self.html_details_is_open(&raw_path, fold, open) {
                    self.toggle_html_details(&raw_path, fold, open);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Pre-order 0-based indices of open `<details>` blocks (`src/app.js:947`).
    /// Returns `None` when the document has no `<details>` blocks.
    pub fn open_details_indices(&self) -> Option<Vec<usize>> {
        fn walk(blocks: &[Block], ix: &mut usize, open: &mut Vec<usize>) {
            for b in blocks {
                match b {
                    Block::Details { fold, children } => {
                        let cur = *ix;
                        *ix += 1;
                        if !fold.folded {
                            open.push(cur);
                        }
                        walk(children, ix, open);
                    }
                    Block::Quote(children) => walk(children, ix, open),
                    Block::List { items, .. } => {
                        for it in items {
                            walk(&it.blocks, ix, open);
                        }
                    }
                    Block::Columns(cols) => {
                        for c in cols {
                            walk(&c.blocks, ix, open);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut ix = 0;
        let mut open = Vec::new();
        for e in &self.blocks {
            match &e.block {
                Block::Details { .. }
                | Block::Quote(_)
                | Block::List { .. }
                | Block::Columns(_) => walk(std::slice::from_ref(&e.block), &mut ix, &mut open),
                _ => {}
            }
        }
        (ix > 0).then_some(open)
    }

    /// Restores `<details>` fold states from pre-order open indices
    /// (`src/app.js:1329`). Returns whether any fold changed.
    pub fn apply_open_details(&mut self, open: &[usize]) -> bool {
        fn walk(blocks: &mut [Block], ix: &mut usize, open: &[usize], changed: &mut bool) {
            for b in blocks {
                match b {
                    Block::Details { fold, children } => {
                        let cur = *ix;
                        *ix += 1;
                        let want_folded = !open.contains(&cur);
                        if fold.folded != want_folded {
                            fold.folded = want_folded;
                            *changed = true;
                        }
                        walk(children, ix, open, changed);
                    }
                    Block::Quote(children) => walk(children, ix, open, changed),
                    Block::List { items, .. } => {
                        for it in items {
                            walk(&mut it.blocks, ix, open, changed);
                        }
                    }
                    Block::Columns(cols) => {
                        for c in cols {
                            walk(&mut c.blocks, ix, open, changed);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut ix = 0;
        let mut changed = false;
        for e in &mut self.blocks {
            match &mut e.block {
                Block::Details { .. }
                | Block::Quote(_)
                | Block::List { .. }
                | Block::Columns(_) => walk(std::slice::from_mut(&mut e.block), &mut ix, open, &mut changed),
                _ => {}
            }
        }
        changed
    }

    /// Enter in a fold's summary or in a text block of its body, as Electron's
    /// chain (`splitBlock`, `liftEmptyBlock`): the summary splits into the
    /// summary and a first paragraph of the body; an empty last block of the
    /// body leaves the fold (after it); any other block splits.
    pub(crate) fn enter_in_details(&mut self, caret: &Caret) -> Caret {
        let p = &caret.path;
        let Some(&Step::Details(i)) = p.steps.last() else { return caret.clone() };
        let Some(mut left) = self.flat(p) else { return caret.clone() };
        let parent = p.steps[..p.steps.len() - 1].to_vec();
        let fold_path = TextPath { block: p.block, steps: parent.clone(), cell: None };
        let Some(Block::Details { fold, children }) = block_at_mut(&mut self.blocks[p.block].block, &parent) else {
            return caret.clone();
        };
        if i > 0 && left.text.is_empty() && i + 1 == children.len() && is_text(&children[i]) {
            let lifted = children.remove(i);
            let at = self.insert_blocks_at(&fold_path, false, vec![lifted]);
            return Caret { path: at, at: 0 };
        }
        if i == 0 {
            // Opening by Enter reveals the new body paragraph instead of creating it hidden.
            fold.folded = false;
        }
        let at_end = caret.at >= left.text.len();
        let right = left.split_off(caret.at);
        let next = match &mut children[i] {
            Block::Heading { level, content } if !at_end && i > 0 => {
                *content = left.to_inlines();
                Block::Heading { level: *level, content: right.to_inlines() }
            }
            Block::Paragraph(inl) | Block::Heading { content: inl, .. } => {
                *inl = left.to_inlines();
                Block::Paragraph(right.to_inlines())
            }
            _ => return caret.clone(),
        };
        children.insert(i + 1, next);
        let mut steps = parent;
        steps.push(Step::Details(i + 1));
        Caret { path: TextPath { block: p.block, steps, cell: None }, at: 0 }
    }

    /// Innermost enclosing `Block::Details` path for `p`, if any.
    pub fn enclosing_details(&self, p: &TextPath) -> Option<TextPath> {
        (0..p.steps.len()).rev().find_map(|k| {
            if !matches!(p.steps[k], Step::Details(_)) {
                return None;
            }
            let fold = TextPath { block: p.block, steps: p.steps[..k].to_vec(), cell: None };
            matches!(self.node(&fold), Some(Block::Details { .. })).then_some(fold)
        })
    }

    /// Toggles the saved `open` attribute on the `Block::Details` at `fold_path`.
    pub fn toggle_details_open(&mut self, fold_path: &TextPath) -> bool {
        match self.node_mut(fold_path) {
            Some(Block::Details { fold, .. }) => {
                let next = !fold.open;
                let changed = fold.set_open_attr(next);
                if changed && next {
                    fold.folded = false;
                }
                changed
            }
            _ => false,
        }
    }

    /// Whether `wrap_or_lift_details` lifts a fold around `a..b`.
    pub fn lifts_details(&self, a: &Caret, b: &Caret) -> bool {
        a.path.cell.is_none()
            && b.path.cell.is_none()
            && common_enclosing_details(&a.path, &b.path)
                .is_some_and(|fold| matches!(self.node(&fold), Some(Block::Details { .. })))
    }

    /// Wraps the selected blocks (or caret's block) in a `<details>` fold with the
    /// caret in its empty `<summary>`, or lifts an enclosing `<details>` when
    /// invoked inside one. Returns `(new_caret, lo, old_hi)` for `edited_span`.
    pub fn wrap_or_lift_details(&mut self, a: &Caret, b: &Caret) -> Option<(Caret, usize, usize)> {
        let (a, b) = crate::select::ordered(a, b);
        if a.path.cell.is_some() || b.path.cell.is_some() {
            return None;
        }
        if a.path.block == b.path.block
            && let Some(fold_path) = common_enclosing_details(&a.path, &b.path)
        {
            let depth = fold_path.steps.len();
            let a_step = a.path.steps.get(depth).copied();
            let a_sub = a.path.steps.get(depth + 1..).unwrap_or(&[]).to_vec();
            let Some(Block::Details { children, .. }) = self.node_mut(&fold_path) else {
                return None;
            };
            let mut taken = std::mem::take(children);
            let summary_empty = matches!(taken.first(), Some(Block::Paragraph(inl)) if inl.is_empty());
            let mut summary_dropped = false;
            let replacement = if summary_empty {
                let body = taken.split_off(1);
                summary_dropped = true;
                if body.is_empty() { vec![Block::empty_paragraph()] } else { body }
            } else {
                taken
            };
            let block_ix = fold_path.block;
            let base_steps = fold_path.steps.clone();
            let first_leaf = |blk: &Block, mut steps: Vec<Step>| -> TextPath {
                fn descend(b: &Block, steps: &mut Vec<Step>) -> bool {
                    match b {
                        Block::Paragraph(_) | Block::Heading { .. } => true,
                        Block::Quote(ch) => ch.first().is_some_and(|c| { steps.push(Step::Quote(0)); descend(c, steps) }),
                        Block::Details { children, .. } => children.first().is_some_and(|c| { steps.push(Step::Details(0)); descend(c, steps) }),
                        Block::List { items, .. } => items.first().and_then(|it| it.blocks.first()).is_some_and(|c| { steps.push(Step::List(0, 0)); descend(c, steps) }),
                        Block::Columns(cols) => cols.first().and_then(|c| c.blocks.first()).is_some_and(|c| { steps.push(Step::Column(0, 0)); descend(c, steps) }),
                        _ => false,
                    }
                }
                descend(blk, &mut steps);
                TextPath { block: block_ix, steps, cell: None }
            };
            let new_caret = match a_step {
                Some(Step::Details(0)) => {
                    if summary_dropped {
                        Caret { path: first_leaf(&replacement[0], base_steps), at: 0 }
                    } else {
                        Caret { path: first_leaf(&replacement[0], base_steps), at: a.at }
                    }
                }
                Some(Step::Details(i)) if i > 0 => {
                    let shift = if summary_dropped { i - 1 } else { i };
                    let target_blk = &replacement[shift];
                    let mut steps = base_steps;
                    if let Some(last) = steps.last_mut() {
                        let offset_at_level = match last {
                            Step::Quote(k) => { *k += shift; true }
                            Step::Details(k) => { *k += shift; true }
                            Step::List(_, c) => { *c += shift; true }
                            Step::Column(_, k) => { *k += shift; true }
                        };
                        let _ = offset_at_level;
                        let path = if a_sub.is_empty() && !is_text(target_blk) {
                            first_leaf(target_blk, steps)
                        } else {
                            steps.extend_from_slice(&a_sub);
                            TextPath { block: block_ix, steps, cell: None }
                        };
                        Caret { path, at: a.at }
                    } else {
                        let new_block = block_ix + shift;
                        let mut p = TextPath { block: new_block, steps: a_sub, cell: None };
                        if p.steps.is_empty() && !is_text(target_blk) {
                            p = first_leaf(target_blk, Vec::new());
                            p.block = new_block;
                        }
                        Caret { path: p, at: a.at }
                    }
                }
                _ => Caret { path: first_leaf(&replacement[0], base_steps), at: 0 },
            };
            self.replace_block_with(&fold_path, replacement);
            return Some((new_caret, block_ix, block_ix + 1));
        }

        let lo = a.path.block;
        let hi = b.path.block + 1;
        let can_wrap = |blk: &Block| {
            !matches!(blk, Block::Raw { kind: RawKind::FrontMatter, .. })
        };
        let make_details = |body: Vec<Block>| Block::Details {
            fold: Fold::new_default(),
            children: std::iter::once(Block::empty_paragraph()).chain(body).collect(),
        };
        if lo != b.path.block || a.path.steps.is_empty() {
            if self.blocks[lo..hi].iter().any(|e| !can_wrap(&e.block)) {
                return None;
            }
            let mut origins: Vec<usize> = Vec::new();
            for i in lo..hi {
                if let Some(k) = self.hidden_defs_origin(i) && !origins.contains(&k) {
                    origins.push(k);
                }
            }
            let body: Vec<Block> = self.blocks.drain(lo..hi).map(|e| e.block).collect();
            let origin = (lo + 1 == hi && origins.len() == 1).then(|| origins[0]);
            self.blocks.insert(lo, crate::doc::Entry::new(make_details(body), origin));
            let mut shift = 0;
            if origin.is_none() {
                for orig in origins.into_iter().rev() {
                    shift += self.rescue_hidden_defs(Some(orig), lo);
                }
            }
            let caret = Caret {
                path: TextPath { block: lo + shift, steps: vec![Step::Details(0)], cell: None },
                at: 0,
            };
            return Some((caret, lo, hi));
        }
        let common = a.path.steps.iter().zip(&b.path.steps).take_while(|(x, y)| x == y).count();
        let depth = common.min(a.path.steps.len() - 1).min(b.path.steps.len().checked_sub(1)?);
        let parent = TextPath { block: lo, steps: a.path.steps[..depth].to_vec(), cell: None };
        let first = a.path.steps[depth];
        let last = b.path.steps[depth];
        let (children, range) = match (self.node_mut(&parent)?, first, last) {
            (Block::Quote(ch), Step::Quote(i), Step::Quote(j)) => (ch, i..j + 1),
            (Block::Details { children, .. }, Step::Details(i), Step::Details(j)) if i > 0 => (children, i..j + 1),
            (Block::List { items, .. }, Step::List(i, c), Step::List(j, d)) if i == j && c > 0 => (&mut items[i].blocks, c..d + 1),
            (Block::Columns(cols), Step::Column(c, i), Step::Column(d, j)) if c == d => (&mut cols[c].blocks, i..j + 1),
            _ => return None,
        };
        if children[range.clone()].iter().any(|blk| !can_wrap(blk)) {
            return None;
        }
        let at = range.start;
        let body: Vec<Block> = children.drain(range).collect();
        children.insert(at, make_details(body));
        let mut steps = parent.steps;
        let step = match first {
            Step::Quote(_) => Step::Quote(at),
            Step::Details(_) => Step::Details(at),
            Step::List(i, _) => Step::List(i, at),
            Step::Column(c, _) => Step::Column(c, at),
        };
        steps.push(step);
        steps.push(Step::Details(0));
        Some((Caret { path: TextPath { block: lo, steps, cell: None }, at: 0 }, lo, hi))
    }
}

fn common_enclosing_details(a: &TextPath, b: &TextPath) -> Option<TextPath> {
    if a.block != b.block {
        return None;
    }
    let common = a.steps.iter().zip(&b.steps).take_while(|(x, y)| x == y).count();
    let k = a.steps[..common].iter().rposition(|s| matches!(s, Step::Details(_)))?;
    Some(TextPath { block: a.block, steps: a.steps[..k].to_vec(), cell: None })
}

/// Whether `p` points at a Markdown `<details>` fold's `<summary>` (`Step::Details(0)`),
/// excluding raw HTML inline-slot indices that reuse `Step::Details(0)`.
pub fn is_details_summary(doc: &Document, p: &TextPath) -> bool {
    matches!(p.steps.last(), Some(Step::Details(0)))
        && doc.fold(&TextPath {
            block: p.block,
            steps: p.steps[..p.steps.len() - 1].to_vec(),
            cell: None,
        }).is_some()
}

/// Shown caret places in top-level `block` (excluding bodies inside folded folds).
pub fn shown_block_places(doc: &Document, block: usize) -> Vec<TextPath> {
    let mut v = doc.places_in(block);
    v.retain(|p| !doc.is_folded_away(p));
    v
}

/// Whether `here` is the first (`!forward`) or last (`forward`) shown caret place in `here.block`.
pub fn is_at_shown_block_edge(doc: &Document, here: &TextPath, forward: bool) -> bool {
    let shown = shown_block_places(doc, here.block);
    let edge = if forward { shown.last() } else { shown.first() };
    edge == Some(here)
}

/// Next (`forward`) or previous (`!forward`) shown caret place across the document,
/// skipping hidden bodies of folded `<details>` blocks.
pub fn next_shown_text_path(doc: &Document, here: &TextPath, forward: bool) -> Option<TextPath> {
    let in_block = shown_block_places(doc, here.block);
    let pos = in_block.iter().position(|p| p == here)?;
    if forward {
        in_block.get(pos + 1).cloned().or_else(|| {
            (here.block + 1..doc.blocks.len()).find_map(|b| shown_block_places(doc, b).into_iter().next())
        })
    } else {
        pos.checked_sub(1)
            .and_then(|i| in_block.get(i).cloned())
            .or_else(|| (0..here.block).rev().find_map(|b| shown_block_places(doc, b).into_iter().last()))
    }
}

/// Where a fold's parts stand in its text: the end of its label's line, its blocks, and the start
/// of its closing line.
pub(crate) struct FoldText {
    label: usize,
    pub(crate) blocks: Vec<Range<usize>>,
    close: usize,
}

/// `None` where the blocks of the body (`children` after the label) are not found one by one.
/// Link definitions between them have no block.
pub(crate) fn fold_text(source: &str, children: &[Block]) -> Option<FoldText> {
    let head = summary_head_len(source)?;
    let label = head + source[head..].find('\n')?;
    let label = label - usize::from(source[..label].ends_with('\r'));
    let close = source.trim_end().rfind('\n')? + 1;
    if close <= label || match_open(&source[..label]).is_none() || !is_close(&source[close..]) {
        return None;
    }
    let body = &source[label..close];
    let mut rest = children.get(1..)?.iter();
    let mut blocks = Vec::new();
    for span in crate::read::split(body) {
        let text = &body[span.from..span.to];
        if crate::refdefs::is_link_ref_def_source(text) {
            continue;
        }
        if !crate::write::reads_as(text, rest.next()?) {
            return None;
        }
        blocks.push(label + span.from..label + span.to);
    }
    rest.next().is_none().then_some(FoldText { label, blocks, close })
}

/// Takes the empty paragraphs out of a fold's body: they are lines to type on and never written.
pub(crate) fn drop_empty_lines(block: &mut Block) {
    let Block::Details { children, .. } = block else { return };
    let mut label = true;
    children.retain(|child| std::mem::take(&mut label) || *child != Block::empty_paragraph());
    children.iter_mut().for_each(drop_empty_lines);
}

/// The edited fold's text: the edit carried over by one splice, or block by block where one
/// splice would write again what no edit touched.
pub(crate) fn merge_details(
    source: &str,
    origin: &Block,
    node: &Block,
    pairing: Option<&crate::merge::ListPairing<'_>>,
) -> String {
    let mut node = node.clone();
    drop_empty_lines(&mut node);
    let spliced = crate::merge::splice_regular(source, origin, &node, pairing);
    let lost = spliced.as_deref().is_none_or(|text| {
        source.contains("]:") && !crate::refdefs::same_definitions(source, text)
    });
    if let (Block::Details { children: was, .. }, Block::Details { children: now, .. }) = (origin, &node)
        && changed_apart(was, now, lost)
        && let Some(kept) = merge_by_blocks(source, origin, &node)
    {
        return kept;
    }
    spliced.unwrap_or_else(|| crate::match_crlf(source, &crate::write::write_block(&node)))
}

/// How many blocks two bodies share at their start and at their end.
fn same_ends(was: &[Block], now: &[Block]) -> (usize, usize) {
    let head = was.iter().zip(now).take_while(|(a, b)| a == b).count();
    let tail = was[head..].iter().rev().zip(now[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    (head, tail)
}

fn is_image_line(block: &Block) -> bool {
    crate::imglayout::line_of(block).is_some()
}

/// Whether some line of images in `from` is not in `to`, not even within another block's text.
fn image_went(from: &[Block], to: &[Block]) -> bool {
    let mut written: Option<Vec<String>> = None;
    from.iter().filter(|block| is_image_line(block) && !to.contains(block)).any(|image| {
        let written = written.get_or_insert_with(|| to.iter().map(crate::write::write_block).collect());
        let image = crate::write::write_block(image);
        !written.iter().any(|text| text.contains(image.trim()))
    })
}

/// Whether a fold changed in several places with something between them or in a line of images
/// beside other blocks, or in any way at all when the splice `lost` a link definition or failed.
/// Text split or joined around an image is one change: both halves are in the splice.
fn changed_apart(was: &[Block], now: &[Block], lost: bool) -> bool {
    let ([label, was @ ..], [label_now, now @ ..]) = (was, now) else { return false };
    let (head, tail) = same_ends(was, now);
    let (was, now) = (&was[head..was.len() - tail], &now[head..now.len() - tail]);
    let has_fold = |blocks: &[Block]| blocks.iter().any(|b| matches!(b, Block::Details { .. }));
    let others = |blocks: &[Block]| blocks.iter().filter(|b| !is_image_line(b)).count();
    match (was, now) {
        ([], []) => false,
        _ if label != label_now || lost => true,
        ([], _) | (_, []) => false,
        ([Block::Details { children: was, .. }], [Block::Details { children: now, .. }]) => {
            changed_apart(was, now, lost)
        }
        ([_], [_]) => false,
        _ => {
            now.iter().any(|b| was.contains(b))
                || (has_fold(was) && has_fold(now))
                || (others(was) == others(now) && (image_went(was, now) || image_went(now, was)))
        }
    }
}

/// For each block of `now`, the block of `was` it comes from, and whether that one keeps its
/// place among the others. An image counts as moved rather than the text it passed.
fn pair_blocks(was: &[Block], now: &[Block]) -> Vec<(Option<usize>, bool)> {
    let (head, tail) = same_ends(was, now);
    let (was_end, now_end) = (was.len() - tail, now.len() - tail);
    let mut pairs: Vec<(Option<usize>, bool)> = vec![(None, false); now.len()];
    for (j, pair) in pairs.iter_mut().enumerate() {
        if j < head {
            *pair = (Some(j), true);
        } else if j >= now_end {
            *pair = (Some(was_end + (j - now_end)), true);
        }
    }
    // The same block, then a changed one of its kind in its place, then any other of its kind;
    // text and a line of images are the same kind only when nothing else is left.
    let mut free: Vec<usize> = (head..was_end).collect();
    for pass in 0..4 {
        for j in head..now_end {
            if pairs[j].0.is_some() {
                continue;
            }
            let found = free.iter().position(|&i| {
                if pass == 0 {
                    return was[i] == now[j];
                }
                let images = (is_image_line(&was[i]), is_image_line(&now[j]));
                let same_type = std::mem::discriminant(&was[i]) == std::mem::discriminant(&now[j]);
                (images == (true, true) || (same_type && (pass == 3 || images == (false, false))))
                    && (pass == 2
                        || pairs.iter().enumerate().all(|(l, p)| p.0.is_none_or(|k| (l < j) == (k < i))))
            });
            if let Some(at) = found {
                pairs[j].0 = Some(free.remove(at));
            }
        }
    }
    // The heaviest run of blocks still in their old order stays.
    let weight = |i: usize| if is_image_line(&was[i]) { 1 } else { was.len() + 1 };
    let found: Vec<(usize, usize)> = (head..now_end).filter_map(|j| Some((j, pairs[j].0?))).collect();
    let mut best: Vec<(usize, Option<usize>)> = Vec::with_capacity(found.len());
    for (k, &(_, i)) in found.iter().enumerate() {
        let before = (0..k).filter(|&l| found[l].1 < i).max_by_key(|&l| best[l].0);
        let total = weight(i) + before.map_or(0, |l| best[l].0);
        best.push((total, before));
    }
    let mut last = (0..found.len()).max_by_key(|&k| best[k].0);
    while let Some(k) = last {
        pairs[found[k].0].1 = true;
        last = best[k].1;
    }
    pairs
}

/// The label's text `written` with the edit from `was` to `now` carried over, or written anew. It
/// is inline text: a `#` or `1.` at its start opens no block and needs no escape.
fn merge_label(written: &str, was: &[Inline], now: &[Inline]) -> String {
    use crate::write::write_inlines;
    let now_block = [Block::Paragraph(now.to_vec())];
    let reads_back = |text: &String| {
        crate::write::same_blocks(&now_block, &[Block::Paragraph(summary_inlines(text))])
    };
    for escaping in [false, true] {
        let after = write_inlines(now, escaping);
        let spliced = crate::merge::splices(written, &write_inlines(was, escaping), &after);
        if let Some(text) = spliced.into_iter().chain([after]).find(reads_back) {
            return text;
        }
    }
    write_inlines(now, true)
}

/// The fold with every block that is still there in its own text, and what stood between two
/// blocks (blank lines, link definitions) left where it was.
fn merge_by_blocks(source: &str, origin: &Block, node: &Block) -> Option<String> {
    let (Block::Details { fold, children: was }, Block::Details { fold: fold_now, children: now }) = (origin, node)
    else {
        return None;
    };
    if fold != fold_now {
        return None;
    }
    let text = fold_text(source, was)?;
    let (was_all, now_all) = (was.as_slice(), now.as_slice());
    let ([label, was @ ..], [label_now, now @ ..]) = (was_all, now_all) else { return None };
    let mut out = if label == label_now {
        source[..text.label].to_owned()
    } else {
        let (head, written, tail) = match_open(&source[..text.label])?;
        format!("{head}{}{tail}", merge_label(&written, parts(was_all).0, parts(now_all).0))
    };
    let gap = |k: usize| {
        let from = k.checked_sub(1).map_or(text.label, |k| text.blocks[k].end);
        &source[from..text.blocks.get(k).map_or(text.close, |r| r.start)]
    };
    let is_blank = |s: &str| s.trim().is_empty();
    let has_blank = crate::doc::has_blank_line;
    const LINE_BREAKS: [char; 2] = ['\r', '\n'];
    let starts_blank = |s: &str| has_blank(&s[..s.len() - s.trim_start().len()]);
    let ends_blank = |s: &str| has_blank(&s[s.trim_end().len()..]);
    // The gaps `from..=to`, once the blocks between them are gone.
    let between = |from: usize, to: usize| {
        (from + 1..=to).fold(gap(from).to_owned(), |before, k| {
            let after = gap(k);
            match (is_blank(&before), is_blank(after)) {
                (true, true) if has_blank(&before) || !has_blank(after) => before,
                (_, false) if ends_blank(&before) && !starts_blank(after) => {
                    before + after.trim_start_matches(LINE_BREAKS)
                }
                (true, _) => after.to_owned(),
                (false, true) if ends_blank(&before) || !has_blank(after) => before,
                (false, _) => before.trim_end_matches(LINE_BREAKS).to_owned() + after,
            }
        })
    };
    let blank = crate::match_crlf(source, "\n\n");
    let (mut next, mut after_new) = (0, false);
    let keep_gaps = |out: &mut String, next: usize, to: usize, after_new: bool| {
        let mut gaps = between(next, to);
        if after_new && !starts_blank(&gaps) {
            // What stands there, a link definition, stays below the new block.
            gaps = if is_blank(&gaps) { blank.clone() } else { blank.clone() + gaps.trim_start_matches(LINE_BREAKS) };
        }
        out.push_str(&gaps);
    };
    for (block, (from, stays)) in now.iter().zip(pair_blocks(was, now)) {
        if let Some(k) = from.filter(|_| stays) {
            keep_gaps(&mut out, next, k, after_new);
            next = k + 1;
        } else {
            out.push_str(&blank);
        }
        after_new = !stays;
        match from {
            Some(k) if was[k] == *block => out.push_str(&source[text.blocks[k].clone()]),
            Some(k) => {
                let merged = crate::merge::merge(&source[text.blocks[k].clone()], &was[k], block);
                out.push_str(&crate::match_crlf(source, &merged));
            }
            None => out.push_str(&crate::match_crlf(source, &crate::write::write_block(block))),
        }
    }
    keep_gaps(&mut out, next, was.len(), after_new);
    out.push_str(&source[text.close..]);
    (crate::write::reads_as(&out, node) && crate::refdefs::same_definitions(source, &out)).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dpath(block: usize, steps: &[Step]) -> TextPath {
        TextPath { block, steps: steps.to_vec(), cell: None }
    }

    const F: &str = "Para before.\n\n<details>\n<summary>Sum text</summary>\n\nBody one.\n\nBody two.\n\n</details>\n\nAfter.\n";

    #[test]
    fn a_fold_in_a_quote_kept_as_its_source_opens_for_the_text_in_it() {
        let quote = "> ".repeat(crate::quote::MAX_QUOTE_DEPTH + 1);
        let mut doc = Document::open(&format!(
            "{quote}<details>\n{quote}<summary>Sum</summary>\n{quote}<p>Body</p>\n{quote}</details>\n"
        ));
        let raw = crate::quote::raw_quote_path(&doc, 0);
        assert!(matches!(doc.node(&raw), Some(Block::Raw { kind: crate::model::RawKind::Quote, .. })));
        let texts = doc.raw_texts(&raw).expect("its texts");
        let path_of = |text: &str| {
            let (number, _) = texts.in_order().find(|(_, t)| t.flat.text == text).expect("a text of it");
            Document::raw_html_path(&raw, number)
        };
        let (summary, body) = (path_of("Sum"), path_of("Body"));
        assert!(!doc.is_folded_away(&summary) && doc.is_folded_away(&body));
        assert!(doc.reveal_folds(&body));
        assert!(!doc.is_folded_away(&body));
        assert!(!doc.reveal_folds(&body));
        // A selection does not take its texts.
        assert_eq!(doc.raw_html_slot(&body), None);
    }

    #[test]
    fn open_and_close_lines_as_electron_matches_them() {
        assert_eq!(
            match_open("<details>\n<summary>Sum</summary>"),
            Some(("<details>\n<summary>".into(), "Sum".into(), "</summary>".into()))
        );
        assert_eq!(
            match_open("<DETAILS open class=\"x\"><Summary id=a>A </summary></summary> \t"),
            Some(("<DETAILS open class=\"x\"><Summary id=a>".into(), "A </summary>".into(), "</summary> \t".into()))
        );
        assert!(match_open("<details>\n<summary>Sum</summary>\nmore").is_none());
        assert!(match_open("<detailsx>\n<summary>Sum</summary>").is_none());
        assert!(match_open("<details>\n\n<summary>Sum</summary>").is_none());
        assert!(written_open("<details open>\n<summary>"));
        assert!(written_open("<details class=a open=\"\">"));
        assert!(!written_open("<details opened>"));
        assert!(!written_open("<details>"));
        assert!(is_close("</details>"));
        assert!(is_close("</Details>  "));
        assert!(!is_close("</details> x"));
    }

    #[test]
    fn match_open_reads_a_long_summary_line_once() {
        // The former scan, one lowercased rest of the line per `</summary>`.
        fn per_close(text: &str) -> Option<(String, String, String)> {
            let text = text.strip_suffix('\n').unwrap_or(text);
            let at = summary_head_len(text)?;
            let rest = &text[at..];
            if rest.contains('\n') {
                return None;
            }
            let mut from = 0;
            while let Some(k) = rest[from..].to_ascii_lowercase().find("</summary>") {
                let k = from + k;
                if rest[k + "</summary>".len()..].chars().all(line_end_space) {
                    return Some((text[..at].to_string(), rest[..k].to_string(), rest[k..].to_string()));
                }
                from = k + 1;
            }
            None
        }
        for text in [
            "<details>\n<summary>Sum</summary>",
            "<details>\n<summary>Sum</summary>\n",
            "<details open>\r\n<summary>Sum</SUMMARY> \t\r\n",
            "<details>\n<summary>a</summary>b</summary>",
            "<details>\n<summary>a</summary>b</summary>x",
            "<details>\n<summary></summary>",
            "<details>\n<summary></summary></summary>",
            "<details>\n<summary></summary",
            "<details>\n<summary>",
            "<details><summary>",
            "<details>\n<summary>é</summary>",
            "<details>\n<summary>a\nb</summary>",
        ] {
            assert_eq!(match_open(text), per_close(text), "{text:?}");
        }
        // A summary line of 250 000 `</summary>`: hours by the former scan.
        let many = "</summary>".repeat(250_000);
        let t0 = std::time::Instant::now();
        let (head, label, tail) = match_open(&format!("<details>\n<summary>{many} \r\n")).unwrap();
        assert_eq!((head.as_str(), label.len(), tail.as_str()), ("<details>\n<summary>", many.len() - 10, "</summary> \r"));
        assert!(match_open(&format!("<details>\n<summary>{many}x")).is_none());
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "{:?}", t0.elapsed());
    }

    #[test]
    fn summaries_read_as_inline_markdown() {
        let src = "<details>
<summary># **Area** 1. x</summary>

Body.

</details>
";
        let doc = Document::open(src);
        let Block::Details { children, .. } = &doc.blocks[0].block else { panic!("{:?}", doc.blocks[0].block) };
        let Block::Paragraph(inl) = &children[0] else { panic!("{:?}", children[0]) };
        assert!(matches!(&inl[0], Inline::Text { text, .. } if text == "# "));
        assert!(matches!(&inl[1], Inline::Text { text, marks } if text == "Area" && marks.strong));
        assert_eq!(doc.save(), src);
    }

    #[test]
    fn folds_read_as_containers_and_round_trip() {
        let doc = Document::open(F);
        assert!(doc.editable());
        let Block::Details { fold, children } = &doc.blocks[1].block else { panic!("{:?}", doc.blocks[1].block) };
        assert!(fold.folded && !fold.open);
        assert_eq!(children.len(), 3);
        assert_eq!(doc.save(), F);
        for src in [
            "<details open>\n<summary>A *b* $x$</summary>\n\n- one\n- two\n\n```js\nlet a = 1;\n```\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n$$\nE\n$$\n\n</details>\n",
            "<details>\n<summary>Outer</summary>\n\nOuter body.\n\n<details>\n<summary>Inner</summary>\n\nInner body.\n\n</details>\n\n</details>\n",
            "> Intro.\n>\n> <details>\n> <summary>Q sum</summary>\n>\n> Q body.\n>\n> </details>\n",
            "<details>\n<summary>Unclosed</summary>\n\nText.\n",
            "</details>\n\n<details><summary>S</summary>\n\nx\n\n</details>\n",
        ] {
            assert_eq!(Document::open(src).save(), src, "{src:?}");
        }
        let doc = Document::open("<details>\n<summary>Outer</summary>\n\nOuter body.\n\n<details>\n<summary>Inner</summary>\n\nInner body.\n\n</details>\n\n</details>\n");
        let Block::Details { children, .. } = &doc.blocks[0].block else { panic!() };
        assert!(matches!(children[2], Block::Details { .. }));
        let doc = Document::open("> Intro.\n>\n> <details>\n> <summary>Q sum</summary>\n>\n> Q body.\n>\n> </details>\n");
        let Block::Quote(q) = &doc.blocks[0].block else { panic!() };
        assert!(matches!(q[1], Block::Details { .. }));
    }

    /// A note saved with Windows line ends folds like the same note with LF
    /// ends, and saves back byte for byte (CRLF stays CRLF).
    #[test]
    fn crlf_folds_match_lf() {
        let lf = "# Review\n\n<details>\n<summary><span style=\"color:#c00\">Problem 1</span></summary>\n\nOuter body.\n\n<details>\n<summary>Plot</summary>\n\n![fig](<img dir/a b.png>)\nCaption line.\n\n</details>\n\n- item\n\n</details>\n\n<details open>\n<summary>Open one</summary>\n\nText.\n\n</details>\n\nAfter.\n";
        let crlf = lf.replace('\n', "\r\n");
        let a = Document::open(lf);
        let b = Document::open(&crlf);
        assert_eq!(b.save(), crlf);
        let shape = |d: &Document| {
            let v: Vec<_> = d.blocks.iter().map(|s| s.block.clone()).collect();
            // The numbers of the folds are never the same in two notes.
            let text = format!("{v:?}").replace("\\r", "");
            let mut parts = text.split("BlockId(");
            let first = parts.next().unwrap_or_default().to_string();
            parts.fold(first, |out, part| out + part.trim_start_matches(|c: char| c.is_ascii_digit()))
        };
        assert_eq!(shape(&a), shape(&b));
        let Block::Details { fold, children } = &b.blocks[1].block else {
            panic!("{:?}", b.blocks[1].block)
        };
        assert_eq!(fold.head, "<details>\r\n<summary>");
        assert!(children.iter().any(|c| matches!(c, Block::Details { .. })));
        assert!(matches!(b.blocks[2].block, Block::Details { .. }));
    }

    // Expected texts below are Electron's (`details-scratch/explore.mjs`: its
    // schema, `baseKeymap` Enter and Backspace chains and `write`).
    #[test]
    fn enter_and_backspace_match_electron() {
        let sum = dpath(1, &[Step::Details(0)]);
        let mut d = Document::open(F);
        let c = d.enter(&Caret { path: sum.clone(), at: 8 });
        assert_eq!(c, Caret { path: dpath(1, &[Step::Details(1)]), at: 0 });
        assert_eq!(d.save(), F);
        assert!(d.join_backward(&c).is_none());
        assert_eq!(d.save(), F);

        let mut d = Document::open(F);
        d.enter(&Caret { path: sum.clone(), at: 4 });
        assert_eq!(d.save(), "Para before.\n\n<details>\n<summary>Sum </summary>\n\ntext\n\nBody one.\n\nBody two.\n\n</details>\n\nAfter.\n");

        let mut d = Document::open(F);
        d.enter(&Caret { path: sum.clone(), at: 0 });
        assert_eq!(d.save(), "Para before.\n\n<details>\n<summary></summary>\n\nSum text\n\nBody one.\n\nBody two.\n\n</details>\n\nAfter.\n");

        let mut d = Document::open(F);
        assert!(d.join_backward(&Caret { path: sum.clone(), at: 0 }).is_none());
        assert_eq!(d.save(), F);

        let mut d = Document::open(F);
        assert!(d.join_backward(&Caret { path: dpath(1, &[Step::Details(1)]), at: 0 }).is_none());
        assert_eq!(d.save(), F);

        let mut d = Document::open(F);
        assert!(d.join_backward(&Caret { path: TextPath::top(2), at: 0 }).is_none());
        assert_eq!(d.save(), F);

        let mut d = Document::open(F);
        let c = d.enter(&Caret { path: dpath(1, &[Step::Details(2)]), at: 9 });
        let c = d.enter(&c);
        assert_eq!(c, Caret { path: TextPath::top(2), at: 0 });
        assert_eq!(d.save(), "Para before.\n\n<details>\n<summary>Sum text</summary>\n\nBody one.\n\nBody two.\n\n</details>\n\n\n\nAfter.\n");

        let mut d = Document::open(F);
        let c = d.enter(&Caret { path: dpath(1, &[Step::Details(1)]), at: 9 });
        let c = d.enter(&c);
        assert_eq!(c, Caret { path: dpath(1, &[Step::Details(3)]), at: 0 });
        assert_eq!(d.save(), F);

        let mut d = Document::open("<details>\n<summary>Sum</summary>\n\n- a\n- b\n\n</details>\n");
        let c = d.enter(&Caret { path: dpath(0, &[Step::Details(1), Step::List(1, 0)]), at: 1 });
        let c = d.enter(&c);
        assert_eq!(c.path, dpath(0, &[Step::Details(2)]));
        let c = d.enter(&c);
        assert_eq!(c.path, TextPath::top(1));
        assert_eq!(d.save(), "<details>\n<summary>Sum</summary>\n\n- a\n- b\n\n</details>\n\n\n");
    }

    #[test]
    fn typing_in_folds_matches_electron() {
        let q = "> Intro.\n>\n> <details>\n> <summary>Q sum</summary>\n>\n> Q body.\n>\n> </details>\n";
        let mut d = Document::open(q);
        d.insert_text(&Caret { path: dpath(0, &[Step::Quote(1), Step::Details(1)]), at: 7 }, " More");
        assert_eq!(d.save(), "> Intro.\n>\n> <details>\n> <summary>Q sum</summary>\n>\n> Q body. More\n>\n> </details>\n");
        let mut d = Document::open(q);
        d.insert_text(&Caret { path: dpath(0, &[Step::Quote(1), Step::Details(0)]), at: 5 }, "!");
        assert_eq!(d.save(), "> Intro.\n>\n> <details>\n> <summary>Q sum!</summary>\n>\n> Q body.\n>\n> </details>\n");

        let n = "<details>\n<summary>Outer</summary>\n\nOuter body.\n\n<details>\n<summary>Inner</summary>\n\nInner body.\n\n</details>\n\n</details>\n";
        let mut d = Document::open(n);
        let inner = dpath(0, &[Step::Details(2), Step::Details(1)]);
        let c = d.insert_text(&Caret { path: inner.clone(), at: 11 }, " x");
        assert_eq!(d.save(), "<details>\n<summary>Outer</summary>\n\nOuter body.\n\n<details>\n<summary>Inner</summary>\n\nInner body. x\n\n</details>\n\n</details>\n");
        let mut d = Document::open(n);
        let c2 = d.enter(&Caret { path: inner, at: 11 });
        let c2 = d.enter(&c2);
        assert_eq!(c2.path, dpath(0, &[Step::Details(3)]));
        assert_eq!(d.save(), n);
        let _ = c;
    }

    #[test]
    fn folding_is_the_editors_view() {
        let mut d = Document::open(F);
        let fold = TextPath::top(1);
        let body = dpath(1, &[Step::Details(2)]);
        assert!(d.is_folded_away(&body));
        assert!(!d.is_folded_away(&dpath(1, &[Step::Details(0)])));
        assert!(d.reveal_folds(&body));
        assert!(!d.fold(&fold).unwrap().folded);
        assert!(d.set_folded(&fold, true));
        assert!(!d.reveal_folds(&dpath(1, &[Step::Details(0)])));
        assert_eq!(d.save(), F);
        let mut open = Document::open("<details open>\n<summary>S</summary>\n\nx\n\n</details>\n");
        assert!(!open.fold(&TextPath::top(0)).unwrap().folded);
        open.set_folded(&TextPath::top(0), true);
        assert_eq!(open.save(), "<details open>\n<summary>S</summary>\n\nx\n\n</details>\n");
    }

    // `read.rs`'s `folio_math_tables` port: Electron reads this as a table
    // whose header holds the formula `a|b` (explore.mjs).
    #[test]
    fn a_formula_pipe_in_a_header_row_keeps_the_table() {
        let src = "| $a|b$ | c |\n| --- | --- |\n| 1 | 2 |\n";
        let doc = Document::open(src);
        assert!(matches!(doc.blocks[0].block, Block::Raw { kind: RawKind::Table, .. }));
        assert_eq!(doc.save(), src);
        assert_eq!(doc.flat(&TextPath { cell: Some((0, 0)), ..TextPath::top(0) }).unwrap().atoms, vec![Inline::math("a|b")]);
        let p = Document::open("x $a|b$ y | z\n\n```\n| $a|b$ |\n```\n");
        assert_eq!(p.save(), "x $a|b$ y | z\n\n```\n| $a|b$ |\n```\n");
        let Block::Paragraph(inl) = &p.blocks[0].block else { panic!() };
        assert_eq!(inl[1], Inline::math("a|b"));
    }

    #[test]
    fn a_new_fold_is_written_as_electron() {
        let fold = Fold { id: crate::model::BlockId::new(), head: "<details>\n<summary>".into(), tail: "</summary>".into(), close: "</details>".into(), open: false, folded: true };
        let b = Block::Details {
            fold,
            children: vec![
                Block::Paragraph(vec![Inline::Text { text: "S".into(), marks: Default::default() }]),
                Block::Paragraph(vec![Inline::Text { text: "a *b*".into(), marks: Default::default() }]),
                Block::List { start: None, marker: '-', tight: true, items: vec![crate::ListItem::new(None, vec![Block::Paragraph(vec![Inline::Text { text: "i".into(), marks: Default::default() }])])] },
            ],
        };
        assert_eq!(crate::write::write_block(&b), "<details>\n<summary>S</summary>\n\na \\*b\\*\n\n- i\n\n</details>");
    }

    #[test]
    fn open_details_indices_capture_and_apply_across_containers() {
        let plain = Document::open("just a paragraph\n");
        assert_eq!(plain.open_details_indices(), None);

        let src = concat!(
            "<details>\n<summary>First</summary>\n\n",
            "<details open>\n<summary>Nested</summary>\n\nin nested\n\n</details>\n\n",
            "</details>\n\n",
            "> <details open>\n> <summary>Quoted</summary>\n>\n> in quote\n>\n> </details>\n",
        );
        let mut doc = Document::open(src);
        assert_eq!(doc.open_details_indices(), Some(vec![1, 2]));

        assert!(doc.apply_open_details(&[0]));
        assert_eq!(doc.open_details_indices(), Some(vec![0]));
        assert!(!doc.apply_open_details(&[0]));

        assert!(doc.apply_open_details(&[]));
        assert_eq!(doc.open_details_indices(), Some(vec![]));
        assert_eq!(doc.save(), src);
    }

    #[test]
    fn folds_inside_list_items_read_edit_and_round_trip() {
        let cases = [
            // Bullet list (after intro and at item start)
            "- intro\n\n  <details>\n  <summary>Sum</summary>\n\n  Body.\n\n  </details>\n",
            "- <details>\n  <summary>Direct</summary>\n\n  Body.\n\n  </details>\n",
            // Ordered list (single and double digit)
            "1. intro\n\n   <details>\n   <summary>Ord</summary>\n\n   Body.\n\n   </details>\n",
            "10. intro\n\n    <details>\n    <summary>Ten</summary>\n\n    Body.\n\n    </details>\n",
            // Task list
            "- [ ] task\n\n  <details>\n  <summary>Todo</summary>\n\n  Body.\n\n  </details>\n",
            "- [x] done\n\n  <details open>\n  <summary>Done</summary>\n\n  Body.\n\n  </details>\n",
            // Two levels deep (bullet + ordered)
            "- a\n  - b\n\n    <details>\n    <summary>Deep bullet</summary>\n\n    Nested.\n\n    </details>\n",
            "1. a\n   1. b\n\n      <details>\n      <summary>Deep ord</summary>\n\n      Nested.\n\n      </details>\n",
            // Nested details + list inside details inside list + formulas/CJK
            "- outer\n\n  <details>\n  <summary>Outer $a|b$ \\(x^2\\)</summary>\n\n  - sub\n\n  <details>\n  <summary>Inner</summary>\n\n  Deep.\n\n  </details>\n\n  </details>\n",
        ];
        for src in cases {
            let doc = Document::open(src);
            assert!(doc.editable(), "not editable for {src:?}");
            assert_eq!(doc.save(), src, "round-trip failed for {src:?}");
            let Block::List { items, .. } = &doc.blocks[0].block else {
                panic!("expected list for {src:?}, got {:?}", doc.blocks[0].block);
            };
            assert!(!items.is_empty());
        }

        // Verify exact tree structure & editing in bullet, task, and 2-level nested lists.
        let bullet = "- intro\n\n  <details>\n  <summary>Sum</summary>\n\n  Body.\n\n  </details>\n";
        let mut d = Document::open(bullet);
        let fold_path = dpath(0, &[Step::List(0, 1)]);
        let fold = d.fold(&fold_path).expect("details in list item");
        assert_eq!(fold.head, "<details>\n<summary>");
        assert_eq!(fold.tail, "</summary>");
        assert_eq!(fold.close, "</details>");
        assert!(fold.folded && !fold.open);
        assert_eq!(d.open_details_indices(), Some(vec![]));
        assert!(d.set_folded(&fold_path, false));
        assert_eq!(d.open_details_indices(), Some(vec![0]));
        assert_eq!(d.save(), bullet);

        d.insert_text(&Caret { path: dpath(0, &[Step::List(0, 1), Step::Details(0)]), at: 3 }, "!");
        d.insert_text(&Caret { path: dpath(0, &[Step::List(0, 1), Step::Details(1)]), at: 4 }, " more");
        let edited = "- intro\n\n  <details>\n  <summary>Sum!</summary>\n\n  Body more.\n\n  </details>\n";
        assert_eq!(d.save(), edited);
        assert_eq!(Document::open(&edited).save(), edited);

        // Two levels deep edit + Enter in body + round-trip.
        let deep = "- a\n  - b\n\n    <details>\n    <summary>Deep</summary>\n\n    One.\n\n    </details>\n";
        let mut d2 = Document::open(deep);
        let body_p = dpath(0, &[Step::List(0, 1), Step::List(0, 1), Step::Details(1)]);
        assert!(d2.is_folded_away(&body_p));
        assert!(d2.reveal_folds(&body_p));
        let c = d2.enter(&Caret { path: body_p, at: 4 });
        d2.insert_text(&c, "Two.");
        let expected = "- a\n  - b\n\n    <details>\n    <summary>Deep</summary>\n\n    One.\n\n    Two.\n\n    </details>\n";
        assert_eq!(d2.save(), expected);
        assert_eq!(Document::open(&expected).save(), expected);

        // Verify task list item edit round-trip.
        let task = "- [ ] todo\n\n  <details>\n  <summary>TaskSum</summary>\n\n  Inside.\n\n  </details>\n";
        let mut dt = Document::open(task);
        dt.insert_text(&Caret { path: dpath(0, &[Step::List(0, 1), Step::Details(1)]), at: 7 }, " Done");
        let expected_task = "- [ ] todo\n\n  <details>\n  <summary>TaskSum</summary>\n\n  Inside. Done\n\n  </details>\n";
        assert_eq!(dt.save(), expected_task);
    }

    /// `edit` made to a note with LF and to the same note with CRLF.
    fn check_edit(src: &str, edit: impl Fn(&mut Document), expected: &str) {
        for eol in ["\n", "\r\n"] {
            let (src, expected) = (src.replace('\n', eol), expected.replace('\n', eol));
            let mut doc = Document::open(&src);
            assert_eq!(doc.save(), src);
            edit(&mut doc);
            assert_eq!(doc.save(), expected);
            assert_eq!(Document::open(&expected).save(), expected);
        }
    }

    fn body_of(doc: &mut Document) -> &mut Vec<Block> {
        let Some(Block::Details { children, .. }) = doc.node_mut(&TextPath::top(0)) else { panic!("a fold") };
        children
    }

    fn type_at(doc: &mut Document, child: usize, at: usize, text: &str) {
        doc.insert_text(&Caret { path: dpath(0, &[Step::Details(child)]), at }, text);
    }

    #[test]
    fn an_edit_beside_an_image_that_goes_or_comes_leaves_the_other_text_alone() {
        let fold = |body: &str| format!("<details open>\n<summary>S</summary>\n\n{body}\n\n</details>\n");
        check_edit(&fold("_One_\n\n![A](a.png)\n\n__Two__"), |doc| {
            type_at(doc, 3, 1, "-");
            body_of(doc).remove(2);
        }, &fold("_One_\n\n__T-wo__"));
        check_edit(&fold("![A](a.png)\n\n_Two_ ok"), |doc| {
            type_at(doc, 2, 6, "!");
            body_of(doc).remove(1);
        }, &fold("_Two_ ok!"));
        check_edit(&fold("_One_\n\n_Two_ ok"), |doc| {
            type_at(doc, 2, 6, "!");
            let image = crate::read::parse_blocks("![A](a.png)").remove(0);
            body_of(doc).insert(2, image);
        }, &fold("_One_\n\n![A](a.png)\n\n_Two_ ok!"));
    }

    #[test]
    fn text_split_or_joined_around_an_image_keeps_its_spelling() {
        let fold = |body: &str| format!("<details open>\n<summary>S</summary>\n\n{body}\n\n</details>\n");
        check_edit(&fold("One,two __three__ end"), |doc| {
            let image = crate::imginsert::ImportedImage { url: "a.png".into(), label: "A".into() };
            doc.insert_images(&Caret { path: dpath(0, &[Step::Details(1)]), at: 4 }, &[image]);
        }, &fold("One,\n\n![A](a.png)\n\ntwo __three__ end"));
        check_edit(&fold("One\n\n![A](a.png)\n\nTwo __three__ end"), |doc| {
            let place = |child: usize, at: usize| Caret { path: dpath(0, &[Step::Details(child)]), at };
            doc.delete_between(&place(1, 3), &place(3, 0));
        }, &fold("OneTwo __three__ end"));
    }

    #[test]
    fn an_image_joined_with_the_text_after_it_did_not_go() {
        let blocks = |text: &str| crate::read::parse_blocks(text);
        let was = blocks("S\n\n![A](a.png)\n\n_Two_ ok");
        assert!(!changed_apart(&was, &blocks("S\n\n![A](a.png)_Two_ ok"), false));
        assert!(changed_apart(&was, &blocks("S\n\n_Two_ ok!"), false));
        assert!(changed_apart(&was, &blocks("S\n\n![A](a.png)_Two_ ok"), true));
    }

    #[test]
    fn a_label_edited_with_the_body_is_not_escaped_like_a_block() {
        for label in ["# Title", "- Title", "1. Title", "__Title__ x"] {
            let fold = |mark: &str| format!("<details open>\n<summary>{label}{mark}</summary>\n\n_One_ x\n\nEnd{mark}\n\n</details>\n");
            check_edit(&fold(""), |doc| {
                let end = doc.flat(&dpath(0, &[Step::Details(0)])).unwrap().text.len();
                type_at(doc, 0, end, "!");
                type_at(doc, 2, 3, "!");
            }, &fold("!"));
        }
    }

    #[test]
    fn a_line_break_in_a_fold_has_the_line_end_of_the_note() {
        check_edit("<details open>\n<summary>S</summary>\n\nOne\n\n</details>\n", |doc| {
            type_at(doc, 0, 1, "!");
            let end = Caret { path: dpath(0, &[Step::Details(1)]), at: 3 };
            let next = crate::rules::insert_hard_break(doc, &end).expect("a line break");
            doc.insert_text(&next, "Two");
        }, "<details open>\n<summary>S!</summary>\n\nOne\\\nTwo\n\n</details>\n");
    }

    #[test]
    fn a_definition_right_beside_a_block_that_goes_stays_a_definition() {
        let fold = |label: &str, body: &str| format!("<details open>\n<summary>{label}</summary>\n\n{body}\n\n</details>\n\n[y][r]\n");
        let without_the_heading = |doc: &mut Document| {
            type_at(doc, 0, 1, "!");
            body_of(doc).retain(|block| !matches!(block, Block::Heading { .. }));
        };
        check_edit(&fold("S", "_One_\n\n# H\n[r]: /u\n\n[x][r]"), without_the_heading, &fold("S!", "_One_\n\n[r]: /u\n\n[x][r]"));
        check_edit(&fold("S", "_One_\n\n[r]: /u\n# H\n\n__Two__"), without_the_heading, &fold("S!", "_One_\n\n[r]: /u\n\n__Two__"));
    }

    #[test]
    fn wrap_lift_and_default_open_attribute() {
        let mut doc = Document::open("One\n\nTwo\n");
        let a = Caret { path: TextPath::top(0), at: 0 };
        let b = Caret { path: TextPath::top(1), at: 3 };
        assert!(!doc.lifts_details(&a, &b));
        let (caret, lo, hi) = doc.wrap_or_lift_details(&a, &b).unwrap();
        assert_eq!((lo, hi), (0, 2));
        assert_eq!(caret, Caret { path: dpath(0, &[Step::Details(0)]), at: 0 });
        assert_eq!(doc.save(), "<details>\n<summary></summary>\n\nOne\n\nTwo\n\n</details>\n");
        assert!(doc.lifts_details(&caret, &caret));

        // Toggling default open inserts and removes `open` while preserving tags.
        assert!(doc.toggle_details_open(&TextPath::top(0)));
        assert_eq!(doc.save(), "<details open>\n<summary></summary>\n\nOne\n\nTwo\n\n</details>\n");
        assert!(doc.toggle_details_open(&TextPath::top(0)));
        assert_eq!(doc.save(), "<details>\n<summary></summary>\n\nOne\n\nTwo\n\n</details>\n");

        // Lifting with an empty summary restores the original paragraphs byte-for-byte.
        let (lifted_caret, lo, hi) = doc.wrap_or_lift_details(&caret, &caret).unwrap();
        assert_eq!((lo, hi), (0, 1));
        assert_eq!(lifted_caret, Caret { path: TextPath::top(0), at: 0 });
        assert_eq!(doc.save(), "One\n\nTwo\n");

        // Lifting with a non-empty summary preserves the summary as the first paragraph.
        let mut d2 = Document::open("<details>\n<summary>Title</summary>\n\nBody.\n\n</details>\n");
        let body_c = Caret { path: dpath(0, &[Step::Details(1)]), at: 2 };
        let (c2, _, _) = d2.wrap_or_lift_details(&body_c, &body_c).unwrap();
        assert_eq!(c2, Caret { path: TextPath::top(1), at: 2 });
        assert_eq!(d2.save(), "Title\n\nBody.\n");
    }

    #[test]
    fn fold_navigation_and_edge_guards() {
        let md = concat!(
            "Above.\n\n",
            "<details>\n<summary>Closed</summary>\n\nHidden.\n\n</details>\n\n",
            "<details open>\n<summary>Outer</summary>\n\nBody.\n\n",
            "<details>\n<summary>Inner closed</summary>\n\nInner hidden.\n\n</details>\n\n",
            "</details>\n\n",
            "After.\n\n",
            "<details><summary>Raw</summary><p>Raw body</p></details>\n",
        );
        let mut doc = Document::open(md);
        let closed_sum = dpath(1, &[Step::Details(0)]);
        let outer_sum = dpath(2, &[Step::Details(0)]);
        let outer_body = dpath(2, &[Step::Details(1)]);
        let inner_closed = dpath(2, &[Step::Details(2), Step::Details(0)]);
        let raw_sum = dpath(4, &[Step::Details(0)]);

        // Markdown summary detection ignores raw HTML slot 0.
        assert!(is_details_summary(&doc, &closed_sum));
        assert!(is_details_summary(&doc, &inner_closed));
        assert!(!is_details_summary(&doc, &raw_sum));

        // Shown navigation skips hidden body lines both forward and backward.
        assert_eq!(next_shown_text_path(&doc, &TextPath::top(0), true), Some(closed_sum.clone()));
        assert_eq!(next_shown_text_path(&doc, &closed_sum, true), Some(outer_sum.clone()));
        assert_eq!(next_shown_text_path(&doc, &outer_sum, false), Some(closed_sum.clone()));
        assert_eq!(next_shown_text_path(&doc, &inner_closed, true), Some(TextPath::top(3)));
        assert_eq!(next_shown_text_path(&doc, &TextPath::top(3), false), Some(inner_closed.clone()));
        assert!(is_at_shown_block_edge(&doc, &closed_sum, true));
        assert!(is_at_shown_block_edge(&doc, &closed_sum, false));
        assert!(!is_at_shown_block_edge(&doc, &outer_sum, true));
        assert!(is_at_shown_block_edge(&doc, &inner_closed, true));

        // Delete at end of folded/open summary and Backspace at start of first body line do not merge.
        let closed_len = doc.flat(&closed_sum).unwrap().text.len();
        assert!(doc.delete_at_boundary(&Caret { path: closed_sum.clone(), at: closed_len }, true).is_none());
        let open_len = doc.flat(&outer_sum).unwrap().text.len();
        assert!(doc.delete_at_boundary(&Caret { path: outer_sum.clone(), at: open_len }, true).is_none());
        assert!(doc.delete_at_boundary(&Caret { path: outer_body.clone(), at: 0 }, false).is_none());
        assert_eq!(doc.save(), md);

        // Enter at end of folded summary opens the fold and moves caret to Details(1).
        let after_enter = doc.enter(&Caret { path: closed_sum.clone(), at: closed_len });
        assert_eq!(after_enter, Caret { path: dpath(1, &[Step::Details(1)]), at: 0 });
        assert!(!doc.fold(&TextPath::top(1)).unwrap().folded);
        assert_eq!(doc.save(), md);
    }

    #[test]
    fn no_merge_across_details_closing_edge() {
        use crate::edit::Landing;
        for open_attr in ["", " open"] {
            let md = format!(
                "<details{open_attr}>\n<summary>Sum</summary>\n\nBody one.\n\nBody two.\n\n</details>\n\nAfter.\n"
            );

            // Backspace at start of block after fold selects the fold and does not merge across </details>.
            let mut d = Document::open(&md);
            assert_eq!(
                d.delete_at_boundary(&Caret { path: TextPath::top(1), at: 0 }, false),
                Some((Landing::Node(TextPath::top(0)), false))
            );
            assert_eq!(d.save(), md);

            let mut d_join = Document::open(&md);
            assert!(d_join.join_backward(&Caret { path: TextPath::top(1), at: 0 }).is_none());
            assert_eq!(d_join.save(), md);

            // Delete at end of last body block inside fold never pulls the outside block across </details>.
            let last_body = dpath(0, &[Step::Details(2)]);
            let end = d.flat(&last_body).unwrap().text.len();
            assert!(d.delete_at_boundary(&Caret { path: last_body, at: end }, true).is_none());
            assert_eq!(d.save(), md);

            // Delete at end of first body block still joins Body two. inside the same fold.
            let first_body = dpath(0, &[Step::Details(1)]);
            let first_end = d.flat(&first_body).unwrap().text.len();
            assert!(d.delete_at_boundary(&Caret { path: first_body, at: first_end }, true).is_some());
            assert_eq!(
                d.save(),
                format!("<details{open_attr}>\n<summary>Sum</summary>\n\nBody one.Body two.\n\n</details>\n\nAfter.\n")
            );
        }

        // Delete at end of last body block before a rule outside </details> also stops at </details>.
        let with_rule = "<details open>\n<summary>Sum</summary>\n\nBody.\n\n</details>\n\n---\n";
        let mut dr = Document::open(with_rule);
        let body = dpath(0, &[Step::Details(1)]);
        let end = dr.flat(&body).unwrap().text.len();
        assert!(dr.delete_at_boundary(&Caret { path: body, at: end }, true).is_none());
        assert_eq!(dr.save(), with_rule);
    }
}
