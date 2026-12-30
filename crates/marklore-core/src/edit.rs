//! Editing the tree (ARCHITECTURE.md L1). A text block's inline content is edited as
//! "flat text": its characters, with every inline object (formula,
//! link, raw HTML, hard break) as one U+FFFC character standing for it, and
//! the marks of each run. `Flat` records which characters are objects; any
//! other U+FFFC (typed, pasted or read from a note) is ordinary text. Edits
//! change the flat text and are turned back into inline nodes; structural keys (Enter, Backspace at a block's start, Tab)
//! change the block tree. Nothing here touches Markdown source: saving is
//! `Document::save` (L2).

use crate::doc::{Document, Entry};
use crate::model::{Block, HtmlMark, Inline, LinkRef, ListItem, Marks, RawKind, normalise_inlines};
use crate::refdefs::RefDefs;

/// For tests: how often a raw block's parsed texts or view were looked up by
/// its whole source text.
#[cfg(any(test, feature = "test-support"))]
pub mod raw_source_lookups {
    use std::cell::Cell;

    thread_local! {
        static COUNT: Cell<usize> = const { Cell::new(0) };
    }

    pub fn count() {
        COUNT.set(COUNT.get() + 1);
    }

    /// The lookups on this thread since it was last asked.
    pub fn take() -> usize {
        COUNT.take()
    }
}

/// Virtual `Step::Details` slot index for a front-matter card's page title
/// (`propcard.rs`) when no leading H1 names the note.
pub const FM_TITLE_SLOT: usize = 0;

/// One selectable text run inside a front-matter card in Read view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontMatterSlot {
    pub slot: usize,
    pub text: String,
    pub is_title: bool,
    pub row_break: bool,
}

/// Display text runs for one unfolded property field (matching `PropValues::render` in `propcard.rs`).
/// Empty for checkboxes and empty placeholders, which stay unselectable.
pub fn frontmatter_field_texts(f: &crate::properties::PropertyField) -> Vec<String> {
    match f.kind {
        crate::properties::PropKind::List => f.items.clone(),
        crate::properties::PropKind::Bool => Vec::new(),
        crate::properties::PropKind::Date => vec![crate::properties::format_date(&f.text, false)],
        crate::properties::PropKind::Url => vec![f.text.clone()],
        crate::properties::PropKind::Complex | crate::properties::PropKind::Text => {
            if f.text.is_empty() { Vec::new() } else { vec![f.text.clone()] }
        }
    }
}

/// The character an inline object occupies in flat text.
pub const ATOM: char = '\u{FFFC}';
const ATOM_LEN: usize = ATOM.len_utf8();

/// Destination, optional title, and optional authored reference label for an inline link run in [`Flat`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LinkMeta {
    pub dest: String,
    pub title: String,
    pub ref_label: Option<LinkRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Flat {
    pub text: String,
    /// The objects, in text order.
    pub atoms: Vec<Inline>,
    /// Marks by byte runs covering `text` (lengths sum to `text.len()`).
    pub marks: Vec<(usize, Marks)>,
    /// Link metadata by byte runs covering `text` (lengths sum to `text.len()`).
    pub links: Vec<(usize, Option<LinkMeta>)>,
    /// Paired inline HTML marks (outermost to innermost) by byte runs covering `text`.
    pub html_marks: Vec<(usize, Vec<HtmlMark>)>,
    /// Where the objects are, by byte runs covering `text`: a `true` run holds
    /// one `ATOM` per object. Readers ask `objects`, `is_object`, `atom_index`.
    objects: Vec<(usize, bool)>,
}

fn push_run<T: PartialEq>(runs: &mut Vec<(usize, T)>, len: usize, val: T) {
    if len == 0 {
        return;
    }
    match runs.last_mut() {
        Some((l, last)) if *last == val => *l += len,
        _ => runs.push((len, val)),
    }
}

fn insert_run<T: PartialEq + Clone>(runs: &mut Vec<(usize, T)>, at: usize, insert_len: usize, val: T) {
    let mut next: Vec<(usize, T)> = Vec::with_capacity(runs.len() + 2);
    let mut pos = 0;
    let mut inserted = false;
    for (len, item) in runs.drain(..) {
        if !inserted && at >= pos && at <= pos + len {
            push_run(&mut next, at - pos, item.clone());
            push_run(&mut next, insert_len, val.clone());
            push_run(&mut next, pos + len - at, item);
            inserted = true;
        } else {
            push_run(&mut next, len, item);
        }
        pos += len;
    }
    if !inserted {
        push_run(&mut next, insert_len, val);
    }
    *runs = next;
}

fn delete_run<T: PartialEq>(runs: &mut Vec<(usize, T)>, from: usize, to: usize) {
    let mut next: Vec<(usize, T)> = Vec::with_capacity(runs.len());
    let mut pos = 0;
    for (len, item) in runs.drain(..) {
        let (s, e) = (pos, pos + len);
        let keep = len - (e.min(to).saturating_sub(s.max(from)));
        push_run(&mut next, keep, item);
        pos = e;
    }
    *runs = next;
}

fn set_run<T: PartialEq + Clone>(runs: &mut Vec<(usize, T)>, from: usize, to: usize, val: T) {
    if from >= to {
        return;
    }
    let mut next: Vec<(usize, T)> = Vec::with_capacity(runs.len() + 2);
    let mut pos = 0;
    let mut placed = false;
    for (len, item) in runs.drain(..) {
        let (s, e) = (pos, pos + len);
        if e <= from || s >= to {
            push_run(&mut next, len, item);
        } else {
            if s < from {
                push_run(&mut next, from - s, item.clone());
            }
            if !placed {
                push_run(&mut next, to - from, val.clone());
                placed = true;
            }
            if e > to {
                push_run(&mut next, e - to, item);
            }
        }
        pos = e;
    }
    *runs = next;
}

impl Flat {
    pub fn from_inlines(inlines: &[Inline]) -> Flat {
        let mut f = Flat::default();
        f.push_inlines(inlines, None, None, &[]);
        f
    }

    pub fn from_inlines_with_refs(inlines: &[Inline], defs: &RefDefs) -> Flat {
        let mut f = Flat::default();
        f.push_inlines(inlines, Some(defs), None, &[]);
        f
    }

    /// Plain text flat buffer with no atoms, marks, or links (used for code blocks).
    pub fn from_code(text: &str) -> Flat {
        Flat::text_piece(text, Marks::default(), None, Vec::new())
    }

    /// `text` with one set of marks, link and HTML marks: a piece to `splice` in.
    pub fn text_piece(text: &str, marks: Marks, link: Option<LinkMeta>, html: Vec<HtmlMark>) -> Flat {
        let mut f = Flat::default();
        f.push(text, marks, link.as_ref(), &html, false);
        f
    }

    /// One object inside `link` and `html`: a piece to `splice` in.
    pub fn object_piece(atom: Inline, link: Option<LinkMeta>, html: Vec<HtmlMark>) -> Flat {
        let mut f = Flat::default();
        f.push_object(atom, link.as_ref(), &html);
        f
    }

    fn push_inlines(&mut self, inlines: &[Inline], defs: Option<&RefDefs>, link: Option<&LinkMeta>, html: &[HtmlMark]) {
        for i in inlines {
            match i {
                Inline::Text { text, marks } => self.push(text, *marks, link, html, false),
                Inline::Code { text, marks } => {
                    self.push(text, Marks { code: true, ..*marks }, link, html, false);
                }
                Inline::SoftBreak => self.push("\n", Marks::default(), link, html, false),
                Inline::Link { dest, title, ref_label, children } if !children.is_empty() => {
                    let (resolved_dest, resolved_title) = match ref_label {
                        Some(lr) => {
                            if let Some(defs) = defs {
                                defs.get(lr.label())
                                    .map(|(d, t)| (d.to_string(), t.to_string()))
                                    .unwrap_or_default()
                            } else {
                                crate::read::lookup_active_ref_def(lr.label())
                                    .map(|(d, t)| (d.to_string(), t.to_string()))
                                    .unwrap_or_default()
                            }
                        }
                        None => (dest.clone(), title.clone()),
                    };
                    let meta = LinkMeta {
                        dest: resolved_dest,
                        title: resolved_title,
                        ref_label: ref_label.clone(),
                    };
                    self.push_inlines(children, defs, Some(&meta), html);
                }
                Inline::Html { mark, children } if !children.is_empty() => {
                    let mut next = html.to_vec();
                    if !next.contains(mark) {
                        next.push(mark.clone());
                    }
                    self.push_inlines(children, defs, link, &next);
                }
                Inline::Link { .. } | Inline::Html { .. } => {}
                other => self.push_object(other.clone(), link, html),
            }
        }
    }

    fn push_object(&mut self, atom: Inline, link: Option<&LinkMeta>, html: &[HtmlMark]) {
        self.atoms.push(atom);
        self.push(ATOM.encode_utf8(&mut [0; 4]), Marks::default(), link, html, true);
    }

    fn push(&mut self, s: &str, m: Marks, link: Option<&LinkMeta>, html: &[HtmlMark], object: bool) {
        if s.is_empty() {
            return;
        }
        self.text.push_str(s);
        push_run(&mut self.marks, s.len(), m);
        push_run(&mut self.links, s.len(), link.cloned());
        push_run(&mut self.html_marks, s.len(), html.to_vec());
        push_run(&mut self.objects, s.len(), object);
    }

    pub fn to_inlines(&self) -> Vec<Inline> {
        let wrap = |mut node: Inline, html: &[HtmlMark]| -> Inline {
            for m in html.iter().rev() {
                node = Inline::Html { mark: m.clone(), children: vec![node] };
            }
            node
        };
        let mut out = Vec::new();
        let mut atoms = self.atoms.iter();
        let mut mi = 0usize;
        let mut moff = 0usize;
        let mut hi = 0usize;
        let mut hoff = 0usize;
        let mut oi = 0usize;
        let mut ooff = 0usize;
        let mut pos = 0usize;
        for (span_len, opt_link) in &self.links {
            let end = pos + *span_len;
            let mut children = Vec::new();
            let mut cur = pos;
            while cur < end && mi < self.marks.len() {
                let (mlen, marks) = self.marks[mi];
                let avail_m = mlen - moff;
                let (hlen, html_slice): (usize, &[HtmlMark]) = if hi < self.html_marks.len() {
                    (self.html_marks[hi].0, self.html_marks[hi].1.as_slice())
                } else {
                    (end - cur, &[])
                };
                let avail_h = hlen.saturating_sub(hoff).max(1);
                let (olen, object) = self.objects.get(oi).copied().unwrap_or((usize::MAX, false));
                let take = avail_m.min(avail_h).min(olen - ooff).min(end - cur);
                let run = &self.text[cur..cur + take];
                let text_node = |text| {
                    if marks.code {
                        Inline::Code { text, marks: Marks { code: false, ..marks } }
                    } else {
                        Inline::Text { text, marks }
                    }
                };
                let mut buf = String::new();
                for c in run.chars() {
                    if !object && c != '\n' {
                        buf.push(c);
                        continue;
                    }
                    if !buf.is_empty() {
                        children.push(wrap(text_node(std::mem::take(&mut buf)), html_slice));
                    }
                    let node = if object {
                        atoms.next().cloned().unwrap_or(Inline::Raw { source: String::new() })
                    } else {
                        Inline::SoftBreak
                    };
                    children.push(wrap(node, html_slice));
                }
                if !buf.is_empty() {
                    children.push(wrap(text_node(buf), html_slice));
                }
                cur += take;
                moff += take;
                if moff == mlen {
                    mi += 1;
                    moff = 0;
                }
                if hi < self.html_marks.len() {
                    hoff += take;
                    if hoff == hlen {
                        hi += 1;
                        hoff = 0;
                    }
                }
                ooff += take;
                if ooff == olen {
                    oi += 1;
                    ooff = 0;
                }
            }
            if let Some(meta) = opt_link {
                normalise_inlines(&mut children);
                if !children.is_empty() {
                    let (dest, title) = if meta.ref_label.is_some() {
                        (String::new(), String::new())
                    } else {
                        (meta.dest.clone(), meta.title.clone())
                    };
                    out.push(Inline::Link {
                        dest,
                        title,
                        ref_label: meta.ref_label.clone(),
                        children,
                    });
                }
            } else {
                out.extend(children);
            }
            pos = end;
        }
        normalise_inlines(&mut out);
        out
    }

    /// Marks at byte `at` for typed text: those of the character before it
    /// (or after it at the start).
    pub fn marks_at(&self, at: usize) -> Marks {
        let mut pos = 0;
        let mut found = None;
        for &(len, m) in &self.marks {
            if at > pos && at <= pos + len {
                return m;
            }
            if found.is_none() && at == pos {
                found = Some(m);
            }
            pos += len;
        }
        found.unwrap_or_default()
    }

    /// HTML marks at byte `at` for typed text: those of the character before it
    /// (or after it at the start).
    pub fn html_marks_at(&self, at: usize) -> &[HtmlMark] {
        let mut pos = 0;
        let mut found: Option<&[HtmlMark]> = None;
        for (len, hm) in &self.html_marks {
            if at > pos && at <= pos + *len {
                return hm.as_slice();
            }
            if found.is_none() && at == pos {
                found = Some(hm.as_slice());
            }
            pos += *len;
        }
        found.unwrap_or(&[])
    }

    /// HTML marks covering byte `at` (`pos <= at < pos + len`).
    pub fn html_marks_at_byte(&self, at: usize) -> &[HtmlMark] {
        let mut pos = 0;
        for (len, hm) in &self.html_marks {
            if at >= pos && at < pos + *len {
                return hm.as_slice();
            }
            pos += *len;
        }
        &[]
    }

    /// Updates `html_marks` across `from..to` by splitting runs at `from`/`to`
    /// and mutating each overlapping run's mark list.
    pub fn update_html_marks(&mut self, from: usize, to: usize, mut f: impl FnMut(&mut Vec<HtmlMark>)) {
        let from = from.min(self.text.len());
        let to = to.min(self.text.len());
        if from >= to {
            return;
        }
        let mut next: Vec<(usize, Vec<HtmlMark>)> = Vec::with_capacity(self.html_marks.len() + 2);
        let mut pos = 0usize;
        for (len, marks) in self.html_marks.drain(..) {
            let end = pos + len;
            if end <= from || pos >= to {
                push_run(&mut next, len, marks);
            } else {
                if pos < from {
                    push_run(&mut next, from - pos, marks.clone());
                }
                let mid_from = pos.max(from);
                let mid_to = end.min(to);
                if mid_from < mid_to {
                    let mut updated = marks.clone();
                    f(&mut updated);
                    push_run(&mut next, mid_to - mid_from, updated);
                }
                if end > to {
                    push_run(&mut next, end - to, marks);
                }
            }
            pos = end;
        }
        self.html_marks = next;
    }

    /// Link metadata at byte `at` (covering `pos..pos + len`), if inside a link.
    pub fn link_at_byte(&self, at: usize) -> Option<&LinkMeta> {
        let mut pos = 0;
        for (len, link) in &self.links {
            if at >= pos && at < pos + *len {
                return link.as_ref();
            }
            pos += *len;
        }
        None
    }

    /// Link metadata inherited when typing at `at`: only strictly inside a link
    /// run (both the byte before and the byte at `at` belong to the same link),
    /// matching ProseMirror's `inclusive: false` link mark at edges.
    pub fn link_for_insert(&self, at: usize) -> Option<LinkMeta> {
        if at == 0 || at >= self.text.len() {
            return None;
        }
        let mut before: Option<&LinkMeta> = None;
        let mut after: Option<&LinkMeta> = None;
        let mut pos = 0;
        for (len, link) in &self.links {
            let end = pos + *len;
            if at > pos && at <= end {
                before = link.as_ref();
            }
            if at >= pos && at < end {
                after = link.as_ref();
            }
            pos = end;
        }
        match (before, after) {
            (Some(a), Some(b)) if a == b => Some(a.clone()),
            _ => None,
        }
    }

    /// Byte ranges and metadata of every link in this block's flat text.
    pub fn link_ranges(&self) -> Vec<(std::ops::Range<usize>, LinkMeta)> {
        let mut out = Vec::new();
        let mut pos = 0;
        for (len, link) in &self.links {
            let end = pos + *len;
            if let Some(meta) = link {
                out.push((pos..end, meta.clone()));
            }
            pos = end;
        }
        out
    }

    /// The full byte range and metadata of the link covering `at`, if any.
    /// Matches Electron's `linkAt`: a caret at the exact end of a link is
    /// outside it (`at >= pos && at < end`).
    pub fn link_span_at(&self, at: usize) -> Option<(std::ops::Range<usize>, &LinkMeta)> {
        let mut pos = 0;
        for (len, link) in &self.links {
            let end = pos + *len;
            if at >= pos && at < end {
                return link.as_ref().map(|meta| (pos..end, meta));
            }
            pos = end;
        }
        None
    }

    /// Sets or clears link metadata across `from..to`, preserving marks and atoms.
    pub fn set_link(&mut self, from: usize, to: usize, meta: Option<LinkMeta>) -> bool {
        let from = from.min(self.text.len());
        let to = to.min(self.text.len());
        if from >= to || !self.text.is_char_boundary(from) || !self.text.is_char_boundary(to) {
            return false;
        }
        let before = self.links.clone();
        set_run(&mut self.links, from, to, meta);
        self.links != before
    }

    /// Whether an object starts at byte `at`.
    pub fn is_object(&self, at: usize) -> bool {
        let mut pos = 0;
        for &(len, object) in &self.objects {
            if at < pos + len {
                return object && (at - pos) % ATOM_LEN == 0;
            }
            pos += len;
        }
        false
    }

    /// The objects with their byte offsets, in text order.
    pub fn objects(&self) -> impl Iterator<Item = (usize, &Inline)> + '_ {
        let mut pos = 0;
        let offsets = self.objects.iter().flat_map(move |&(len, object)| {
            let start = pos;
            pos += len;
            (start..if object { start + len } else { start }).step_by(ATOM_LEN)
        });
        offsets.zip(&self.atoms)
    }

    /// The number of objects that start before byte `at`.
    fn objects_before(&self, at: usize) -> usize {
        let mut pos = 0;
        let mut n = 0;
        for &(len, object) in &self.objects {
            if pos >= at {
                break;
            }
            if object {
                n += len.min(at - pos).div_ceil(ATOM_LEN);
            }
            pos += len;
        }
        n
    }

    /// Index into `atoms` of the object at byte `at`, if one starts there.
    pub fn atom_index(&self, at: usize) -> Option<usize> {
        self.is_object(at).then(|| self.objects_before(at))
    }

    /// Inserts `s` as text (a U+FFFC in it stays text).
    pub fn insert(&mut self, at: usize, s: &str) {
        if s.is_empty() {
            return;
        }
        let m = self.marks_at(at);
        let link = self.link_for_insert(at);
        let html = self.html_marks_at(at).to_vec();
        self.text.insert_str(at, s);
        insert_run(&mut self.marks, at, s.len(), m);
        insert_run(&mut self.links, at, s.len(), link);
        insert_run(&mut self.html_marks, at, s.len(), html);
        insert_run(&mut self.objects, at, s.len(), false);
    }

    pub fn delete(&mut self, from: usize, to: usize) {
        if from >= to {
            return;
        }
        let first_atom = self.objects_before(from);
        self.atoms.drain(first_atom..self.objects_before(to));
        self.text.replace_range(from..to, "");
        delete_run(&mut self.marks, from, to);
        delete_run(&mut self.links, from, to);
        delete_run(&mut self.html_marks, from, to);
        delete_run(&mut self.objects, from, to);
    }

    /// Splits at byte `at`: this keeps the part before, the part after is returned.
    pub fn split_off(&mut self, at: usize) -> Flat {
        let mut right = self.clone();
        right.delete(0, at);
        self.delete(at, self.text.len());
        right
    }

    pub fn append(&mut self, other: &Flat) {
        self.text.push_str(&other.text);
        self.atoms.extend(other.atoms.iter().cloned());
        for &(len, m) in &other.marks {
            push_run(&mut self.marks, len, m);
        }
        for (len, link) in &other.links {
            push_run(&mut self.links, *len, link.clone());
        }
        for (len, html) in &other.html_marks {
            push_run(&mut self.html_marks, *len, html.clone());
        }
        for &(len, object) in &other.objects {
            push_run(&mut self.objects, len, object);
        }
    }

    fn clamp_at(&self, at: usize) -> usize {
        let mut at = at.min(self.text.len());
        while at > 0 && !self.text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }

    /// Byte offset before `at` that is a character boundary (an object is one
    /// character).
    pub fn prev(&self, at: usize) -> usize {
        let at = self.clamp_at(at);
        self.text[..at].char_indices().next_back().map(|(i, _)| i).unwrap_or(0)
    }

    pub fn next(&self, at: usize) -> usize {
        let at = self.clamp_at(at);
        self.text[at..].chars().next().map(|c| at + c.len_utf8()).unwrap_or(at)
    }
}

/// One step down from a top-level block into a nested container (`List`, `Quote`, `Details`, `Column`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Step {
    List(usize, usize),
    Quote(usize),
    /// A block of a `<details>` fold: 0 its summary line (`details.rs`).
    Details(usize),
    /// A block inside a column of `<div class="columns">` (`columns.rs`).
    Column(usize, usize),
}

/// The blocks of a quote or a fold.
pub(crate) fn seq_mut(b: &mut Block) -> Option<&mut Vec<Block>> {
    match b {
        Block::Quote(children) | Block::Details { children, .. } => Some(children),
        _ => None,
    }
}

/// Where a text block is: the top-level block, then steps down through
/// lists (`Step::List(item, child)`) and blockquotes (`Step::Quote(child)`),
/// and optionally a cell `(row, column)` of a table (`cell.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextPath {
    pub block: usize,
    pub steps: Vec<Step>,
    /// A cell `(row, column)` of the table at `block` and `steps` (`cell.rs`).
    pub cell: Option<(usize, usize)>,
}

impl TextPath {
    pub fn top(block: usize) -> TextPath {
        TextPath { block, steps: Vec::new(), cell: None }
    }

    pub fn is_quote(&self) -> bool {
        self.steps.iter().any(|s| matches!(s, Step::Quote(_)))
    }

    /// Path to the outermost enclosing blockquote (the prefix before the first
    /// `Step::Quote(_)`), with `cell: None`.
    pub fn quote_root(&self) -> TextPath {
        let end = self
            .steps
            .iter()
            .position(|s| matches!(s, Step::Quote(_)))
            .unwrap_or(self.steps.len());
        TextPath { block: self.block, steps: self.steps[..end].to_vec(), cell: None }
    }
}

/// A caret: a text block and a byte offset in its flat text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caret {
    pub path: TextPath,
    pub at: usize,
}

/// Where the selection is after a boundary edit (`Document::delete_at_boundary`):
/// a caret, or a whole block selected (ProseMirror's `NodeSelection`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Landing {
    Caret(Caret),
    Node(TextPath),
}

pub(crate) fn is_text(b: &Block) -> bool {
    matches!(b, Block::Paragraph(_) | Block::Heading { .. })
}

fn inlines_of(b: &Block) -> Option<&Vec<Inline>> {
    match b {
        Block::Paragraph(i) | Block::Heading { content: i, .. } => Some(i),
        _ => None,
    }
}

fn inlines_of_mut(b: &mut Block) -> Option<&mut Vec<Inline>> {
    match b {
        Block::Paragraph(i) | Block::Heading { content: i, .. } => Some(i),
        _ => None,
    }
}

fn collect(block: &Block, base: &TextPath, out: &mut Vec<TextPath>) {
    if is_text(block) || matches!(block, Block::Raw { kind: RawKind::Html, source, .. } if crate::imglayout::is_html_image_line(source)) {
        out.push(base.clone());
    } else if let Block::List { items, .. } = block {
        for (i, item) in items.iter().enumerate() {
            for (c, child) in item.blocks.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::List(i, c));
                collect(child, &p, out);
            }
        }
    } else if let Block::Quote(children) = block {
        for (i, child) in children.iter().enumerate() {
            let mut p = base.clone();
            p.steps.push(Step::Quote(i));
            collect(child, &p, out);
        }
    } else if let Block::Details { children, .. } = block {
        for (i, child) in children.iter().enumerate() {
            let mut p = base.clone();
            p.steps.push(Step::Details(i));
            collect(child, &p, out);
        }
    } else if let Block::Columns(cols) = block {
        for (c, col) in cols.iter().enumerate() {
            for (i, child) in col.blocks.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Column(c, i));
                collect(child, &p, out);
            }
        }
    }
}

fn first_text_in(block: &Block, base: &TextPath) -> Option<TextPath> {
    if is_text(block) || matches!(block, Block::Raw { kind: RawKind::Html, source, .. } if crate::imglayout::is_html_image_line(source)) {
        return Some(base.clone());
    }
    match block {
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::List(i, c));
                    if let Some(found) = first_text_in(child, &p) {
                        return Some(found);
                    }
                }
            }
            None
        }
        Block::Quote(children) => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Quote(i));
                if let Some(found) = first_text_in(child, &p) {
                    return Some(found);
                }
            }
            None
        }
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Details(i));
                if let Some(found) = first_text_in(child, &p) {
                    return Some(found);
                }
            }
            None
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Column(c, i));
                    if let Some(found) = first_text_in(child, &p) {
                        return Some(found);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// Navigates from `block` along `steps` (lists, quotes, details, and columns).
pub fn block_at<'a>(block: &'a Block, steps: &[Step]) -> Option<&'a Block> {
    let mut b = block;
    for &step in steps {
        match (b, step) {
            (Block::List { items, .. }, Step::List(i, c)) => {
                b = items.get(i)?.blocks.get(c)?;
            }
            (Block::Quote(children), Step::Quote(i)) | (Block::Details { children, .. }, Step::Details(i)) => {
                b = children.get(i)?;
            }
            (Block::Columns(cols), Step::Column(c, i)) => {
                b = cols.get(c)?.blocks.get(i)?;
            }
            _ => return None,
        }
    }
    Some(b)
}

/// Navigates mutably from `block` along `steps` (lists, quotes, details, and columns).
pub(crate) fn block_at_mut<'a>(block: &'a mut Block, steps: &[Step]) -> Option<&'a mut Block> {
    let mut b = block;
    for &step in steps {
        match (b, step) {
            (Block::List { items, .. }, Step::List(i, c)) => {
                b = items.get_mut(i)?.blocks.get_mut(c)?;
            }
            (Block::Quote(children), Step::Quote(i)) | (Block::Details { children, .. }, Step::Details(i)) => {
                b = children.get_mut(i)?;
            }
            (Block::Columns(cols), Step::Column(c, i)) => {
                b = cols.get_mut(c)?.blocks.get_mut(i)?;
            }
            _ => return None,
        }
    }
    Some(b)
}

/// A range is input from the editor (normalise its line breaks); a complete
/// source is already formatted, including any CRLF the writer preserved.
/// Return the caret in the edited buffer. Match against the old source once.
pub(crate) fn replace_source(
    source: &mut String,
    range: Option<std::ops::Range<usize>>,
    replacement: &str,
    tracked: Option<(RawKind, &mut crate::model::RawInner)>,
) -> usize {
    let clean;
    let (range, text) = match range {
        Some(r) => {
            clean = replacement.replace("\r\n", "\n").replace('\r', "\n");
            (crate::utf16::clamp_range(source, r), clean.as_str())
        }
        None => {
            let (before, after) = crate::doc::changed_bytes(source, replacement);
            (before, &replacement[after])
        }
    };
    let at = range.start + text.len();
    if &source[range.clone()] == text {
        return at;
    }
    let prior = tracked.and_then(|(kind, inner)| {
        let ids = inner.take()?;
        Some((kind, inner, ids, source.clone()))
    });
    source.replace_range(range.clone(), text);
    if let Some((kind, inner, ids, old)) = prior {
        *inner = crate::doc::remap_single_raw_inner(kind, &old, &ids, source, &ids.ref_defs, Some(range));
    }
    at
}

impl Document {
    /// Every text block, in reading order.
    pub fn text_paths(&self) -> Vec<TextPath> {
        let mut out = Vec::new();
        for (k, e) in self.blocks.iter().enumerate() {
            collect(&e.block, &TextPath::top(k), &mut out);
        }
        out
    }

    /// The first text block in reading order, if any.
    pub fn first_text_path(&self) -> Option<TextPath> {
        self.blocks
            .iter()
            .enumerate()
            .find_map(|(k, e)| first_text_in(&e.block, &TextPath::top(k)))
    }

    pub fn text_paths_in(&self, block: usize) -> Vec<TextPath> {
        let mut out = Vec::new();
        if let Some(e) = self.blocks.get(block) {
            collect(&e.block, &TextPath::top(block), &mut out);
        }
        out
    }

    pub fn node(&self, p: &TextPath) -> Option<&Block> {
        block_at(&self.blocks.get(p.block)?.block, &p.steps)
    }

    pub(crate) fn node_mut(&mut self, p: &TextPath) -> Option<&mut Block> {
        block_at_mut(&mut self.blocks.get_mut(p.block)?.block, &p.steps)
    }

    /// Reads the parsed texts of a raw block from its source text under `ref_defs`.
    /// Callers with a per-note cache should prefer the `*_with` methods.
    pub fn read_raw_texts_with_refs(
        ref_defs: &std::sync::Arc<crate::refdefs::RefDefs>,
        kind: RawKind,
        source: &str,
    ) -> std::rc::Rc<crate::rawview::RawTexts> {
        #[cfg(any(test, feature = "test-support"))]
        raw_source_lookups::count();
        crate::read::with_ref_defs_arc(ref_defs, || crate::rawview::raw_texts_cached(kind, source))
    }

    pub(crate) fn read_raw_texts(
        &self,
        _path: &TextPath,
        kind: RawKind,
        source: &str,
    ) -> std::rc::Rc<crate::rawview::RawTexts> {
        Self::read_raw_texts_with_refs(self.ref_defs_arc(), kind, source)
    }

    pub fn is_footnote_def_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> bool {
        if !p.steps.is_empty() || p.cell.is_some() {
            return false;
        }
        let Some(Block::Raw { kind: crate::model::RawKind::Other, source, .. }) = self.node(p) else {
            return false;
        };
        self.is_raw_block_open_with(p, read) || crate::footnotes::is_footnote_def_source(source)
    }

    pub fn is_footnote_def(&self, p: &TextPath) -> bool {
        self.is_footnote_def_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    /// Where a footnote definition `entry` is drawn when jumping to it in Edit mode.
    pub fn footnote_def_target(&self, entry: &crate::footnotes::FootnoteEntry) -> TextPath {
        if !entry.label.starts_with('^')
            && entry.def_path.cell.is_none()
            && !self.is_raw_block_open(&entry.def_path)
        {
            Self::raw_html_path(&entry.def_path, 0)
        } else {
            entry.def_path.clone()
        }
    }

    pub fn is_raw_html_atom_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> bool {
        self.raw_html_slots_with(p, read).is_some()
    }

    pub fn is_raw_html_atom(&self, p: &TextPath) -> bool {
        self.is_raw_html_atom_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    pub fn is_raw_html_block_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> bool {
        p.steps.is_empty() && self.is_raw_html_atom_with(p, read)
    }

    pub fn is_raw_html_block(&self, p: &TextPath) -> bool {
        self.is_raw_html_block_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    pub fn is_local_raw_block_with(
        &self,
        p: &TextPath,
        mut read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> bool {
        self.is_footnote_def_with(p, &mut read) || self.is_raw_html_block_with(p, &mut read)
    }

    pub fn is_local_raw_block(&self, p: &TextPath) -> bool {
        self.is_local_raw_block_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    pub fn is_open_raw_block_with(
        &self,
        p: &TextPath,
        mut read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> bool {
        self.is_footnote_def_with(p, &mut read)
            || (self.is_raw_block_open_with(p, &mut read) && self.is_raw_html_block_with(p, &mut read))
    }

    pub fn is_open_raw_block(&self, p: &TextPath) -> bool {
        self.is_open_raw_block_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    /// Reclassifies an open raw block after its local buffer closes (Electron
    /// `math.js:closer`): valid definitions / raw HTML stay intact byte-for-byte,
    /// blank ones are removed (or cleared to an empty paragraph), and changed
    /// syntax is reparsed into editable blocks. Returns `(lo, old_hi, delta)`
    /// if the block tree changed.
    pub fn reclassify_raw_block(&mut self, p: &TextPath) -> Option<(usize, usize, isize)> {
        if !p.steps.is_empty() || p.cell.is_some() {
            return None;
        }
        let (kind, source) = match &self.blocks.get(p.block)?.block {
            Block::Raw { kind: kind @ (RawKind::Other | RawKind::Html), source, .. } => (*kind, source.clone()),
            _ => return None,
        };
        if kind == RawKind::Other && crate::footnotes::is_footnote_def_source(&source) {
            return None;
        }
        if source.trim().is_empty() {
            let delta = if self.blocks.len() == 1 {
                self.blocks[0] = Entry::new(Block::empty_paragraph(), None);
                0
            } else {
                self.blocks.remove(p.block);
                -1
            };
            self.refresh_ref_defs();
            return Some((p.block, p.block + 1, delta));
        }
        let defs = self.ref_defs_arc().clone();
        let mut parsed = crate::read::with_ref_defs_arc(&defs, || crate::read::parse_blocks(&source));
        if kind == RawKind::Html
            && matches!(parsed.as_slice(), [Block::Raw { kind: RawKind::Html, .. }])
        {
            return None;
        }
        if parsed.is_empty() {
            // Link reference definitions etc. yield no blocks from parse_blocks;
            // keep non-footnote text as an editable paragraph rather than dead raw.
            parsed.push(Block::Paragraph(vec![Inline::Text { text: source, marks: Marks::default() }]));
        }
        let delta = parsed.len() as isize - 1;
        let entries = parsed.into_iter().map(|block| Entry::new(block, None));
        self.blocks.splice(p.block..p.block + 1, entries);
        self.refresh_ref_defs();
        Some((p.block, p.block + 1, delta))
    }

    /// The source of the footnote definition at `p` closes: what was typed
    /// below its first paragraph becomes part of it (see
    /// `footnotes::indented_def`). A definition that is as the file holds it
    /// keeps its bytes. `true` if it changed.
    pub fn close_footnote_def(&mut self, p: &TextPath) -> bool {
        let Some(closed) = self.closed_footnote_def(p) else {
            return false;
        };
        if let Some(Block::Raw { source, .. }) = self.node_mut(p) {
            replace_source(source, None, &closed, None);
        }
        self.refresh_ref_defs();
        true
    }

    /// Whether `close_footnote_def` would change the definition at `p`.
    pub fn footnote_def_changes_on_close(&self, p: &TextPath) -> bool {
        self.closed_footnote_def(p).is_some()
    }

    fn closed_footnote_def(&self, p: &TextPath) -> Option<String> {
        if !self.is_footnote_def(p) || self.matching_slot(p.block).is_some() {
            return None;
        }
        let Some(Block::Raw { source, .. }) = self.node(p) else {
            return None;
        };
        crate::footnotes::indented_def(source)
    }

    /// One splice for a local source selection or a code body. The latter
    /// still goes through the code writer to preserve its original fence.
    pub fn replace_raw_range(&mut self, path: &TextPath, from: usize, to: usize, text: &str) -> Caret {
        let mut caret = Caret { path: path.clone(), at: from };
        if self.is_open_raw_block(path) {
            if let Some(Block::Raw { kind, source, inner, .. }) = self.node_mut(path) {
                caret.at = replace_source(source, Some(from..to), text, Some((*kind, inner)));
                self.refresh_ref_defs();
            }
        } else if (self.is_code(path) || self.is_frontmatter(path) || self.is_math_display(path))
            && let Some(mut flat) = self.flat(path)
        {
            caret.at = replace_source(&mut flat.text, Some(from..to), text, None);
            if self.is_code(path) {
                self.set_code_text(path, &flat.text);
            } else {
                self.set_flat(path, &Flat::from_code(&flat.text));
            }
        }
        caret.at = caret.at.min(self.flat(path).map_or(0, |f| f.text.len()));
        caret
    }

    pub fn is_html_image_line_with(
        &self,
        p: &TextPath,
        mut read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> bool {
        match self.node(p) {
            Some(Block::Raw { kind: RawKind::Html, source, .. }) if p.cell.is_none() => {
                read(p, RawKind::Html, source).is_image_line()
            }
            _ => false,
        }
    }

    pub fn is_html_image_line(&self, p: &TextPath) -> bool {
        self.is_html_image_line_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    pub fn frontmatter_card_path(block: usize, slot: usize) -> TextPath {
        TextPath { block, steps: vec![Step::Details(slot)], cell: None }
    }

    /// If `p` addresses a selectable Read-view front-matter card text slot,
    /// returns `(block_ix, slot)`.
    pub fn frontmatter_card_slot(&self, p: &TextPath) -> Option<(usize, usize)> {
        if p.cell.is_some() || p.steps.len() != 1 {
            return None;
        }
        let Step::Details(slot) = p.steps[0] else {
            return None;
        };
        self.frontmatter_source(&TextPath::top(p.block)).map(|_| (p.block, slot))
    }

    /// All selectable text slots in front-matter card `block` in document order.
    pub fn frontmatter_card_slots(
        &self,
        block: usize,
        include_values: bool,
        include_more: bool,
    ) -> Vec<FrontMatterSlot> {
        let Some(src) = self.frontmatter_source(&TextPath::top(block)) else {
            return Vec::new();
        };
        let yaml = crate::properties::split_frontmatter_block(src).yaml;
        let card = crate::properties::card_layout(yaml, !self.frontmatter_has_leading_h1(block));
        let mut out = Vec::new();
        if let Some(title) = card.title {
            out.push(FrontMatterSlot {
                slot: FM_TITLE_SLOT,
                text: title.text,
                is_title: true,
                row_break: true,
            });
        }
        if !include_values {
            return out;
        }
        let more = if include_more { card.technical } else { Vec::new() };
        let mut next_slot = FM_TITLE_SLOT + 1;
        for f in card.shown.iter().chain(&more) {
            for (ix, text) in frontmatter_field_texts(f).into_iter().enumerate() {
                out.push(FrontMatterSlot {
                    slot: next_slot,
                    text,
                    is_title: false,
                    row_break: ix == 0,
                });
                next_slot += 1;
            }
        }
        out
    }

    pub fn frontmatter_card_slot_text(&self, block: usize, slot: usize) -> Option<String> {
        self.frontmatter_card_slots(block, true, true)
            .into_iter()
            .find(|s| s.slot == slot)
            .map(|s| s.text)
    }

    pub fn raw_html_path(raw_path: &TextPath, slot: usize) -> TextPath {
        let mut steps = raw_path.steps.clone();
        steps.push(Step::Details(slot));
        TextPath { block: raw_path.block, steps, cell: None }
    }

    /// The raw block and the number `raw_html_path` would have made `p` of.
    pub fn split_raw_html_path(p: &TextPath) -> Option<(TextPath, usize)> {
        let (&Step::Details(number), prefix) = p.steps.split_last()? else {
            return None;
        };
        p.cell.is_none().then(|| (TextPath { block: p.block, steps: prefix.to_vec(), cell: None }, number))
    }

    /// The block and the number `p` names if that block is raw and not open
    /// as its source (`raw_html_path`).
    fn raw_slot_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<(TextPath, usize)> {
        Self::split_raw_html_path(p).filter(|(raw_path, _)| !self.is_raw_block_open_with(raw_path, read))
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

    /// The texts of the raw block at `raw_path`, whatever its kind (excluding
    /// front matter, index runs, rules, and HTML image lines).
    pub fn raw_texts(&self, raw_path: &TextPath) -> Option<std::rc::Rc<crate::rawview::RawTexts>> {
        self.raw_texts_with(raw_path, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    /// The text of a raw block at `p`, read through `read`, whether a selection
    /// takes it or not: the block, the text's number, and the block's texts.
    pub fn raw_text_at_with(
        &self,
        p: &TextPath,
        mut read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<(TextPath, usize, std::rc::Rc<crate::rawview::RawTexts>)> {
        let (raw_path, number) = self.raw_slot_with(p, &mut read)?;
        let texts = self.raw_texts_with(&raw_path, &mut read)?;
        texts.get(number)?;
        Some((raw_path, number, texts))
    }

    /// The text of a raw block at `p`, whether a selection takes it or not:
    /// the block, the text's number, and the block's texts.
    pub fn raw_text_at(&self, p: &TextPath) -> Option<(TextPath, usize, std::rc::Rc<crate::rawview::RawTexts>)> {
        self.raw_text_at_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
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

    /// The table cell that shows the text at `p`: `p` itself for a cell of
    /// the note, the cell of an HTML table for a text of a raw block.
    pub fn cell_path(&self, p: &TextPath) -> Option<TextPath> {
        self.cell_path_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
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

    /// The texts of the raw HTML block at `raw_path`; a line of images is none.
    pub fn raw_html_slots(&self, raw_path: &TextPath) -> Option<std::rc::Rc<crate::rawview::RawTexts>> {
        self.raw_html_slots_with(raw_path, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    /// If `p` addresses a selectable text slot inside a `RawKind::Html` block,
    /// returns `(raw_block_path, slot_index)`.
    pub fn raw_html_slot_with(
        &self,
        p: &TextPath,
        mut read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<(TextPath, usize)> {
        let (raw_path, slot) = self.raw_slot_with(p, &mut read)?;
        self.raw_html_slots_with(&raw_path, &mut read)?;
        Some((raw_path, slot))
    }

    /// If `p` addresses a selectable text slot inside a `RawKind::Html` block,
    /// returns `(raw_block_path, slot_index)`.
    pub fn raw_html_slot(&self, p: &TextPath) -> Option<(TextPath, usize)> {
        self.raw_html_slot_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    pub fn raw_html_slot_info_with(
        &self,
        p: &TextPath,
        mut read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<(TextPath, usize, crate::rawview::HtmlTextSlot)> {
        let (raw_path, slot) = self.raw_slot_with(p, &mut read)?;
        let texts = self.raw_html_slots_with(&raw_path, &mut read)?;
        texts.slots.get(slot).cloned().map(|info| (raw_path, slot, info))
    }

    pub fn raw_html_slot_info(&self, p: &TextPath) -> Option<(TextPath, usize, crate::rawview::HtmlTextSlot)> {
        self.raw_html_slot_info_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    pub fn raw_html_has_text_slots_with(
        &self,
        raw_path: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> bool {
        self.raw_html_slots_with(raw_path, read).is_some_and(|texts| !texts.slots.is_empty())
    }

    pub fn raw_html_has_text_slots(&self, raw_path: &TextPath) -> bool {
        self.raw_html_has_text_slots_with(raw_path, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    pub fn flat_with(
        &self,
        p: &TextPath,
        mut read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<Flat> {
        if p.cell.is_some() {
            return self.cell_flat(p);
        }
        if self.is_code(p) {
            return self.code_flat(p);
        }
        if let Some((block_ix, slot)) = self.frontmatter_card_slot(p) {
            return self.frontmatter_card_slot_text(block_ix, slot).map(|t| Flat::from_code(&t));
        }
        if let Some((raw_path, slot)) = self.raw_slot_with(p, &mut read)
            && let Some(texts) = self.raw_html_slots_with(&raw_path, &mut read)
        {
            return texts.slots.get(slot).map(|s| Flat::clone(&s.flat));
        }
        if let Some(src) = self.frontmatter_source(p) {
            return Some(Flat::from_code(src));
        }
        if self.is_open_raw_block_with(p, &mut read)
            && let Some(Block::Raw { source, .. }) = self.node(p)
        {
            return Some(Flat::from_code(source));
        }
        if self.is_math_display(p) {
            return self.math_display_flat(p);
        }
        if let Some(Block::Raw { kind: RawKind::Html, source, .. }) = self.node(p)
            && self.is_html_image_line_with(p, &mut read)
            && let Some((inlines, _)) = crate::imglayout::html_image_line_inlines(source)
        {
            return Some(Flat::from_inlines_with_refs(&inlines, self.ref_defs()));
        }
        self.node(p).and_then(inlines_of).map(|i| Flat::from_inlines_with_refs(i, self.ref_defs()))
    }

    pub fn flat(&self, p: &TextPath) -> Option<Flat> {
        self.flat_with(p, |rp, kind, source| self.read_raw_texts(rp, kind, source))
    }

    pub fn set_flat(&mut self, p: &TextPath, f: &Flat) {
        if p.cell.is_some() {
            self.set_cell(p, f.to_inlines());
            return;
        }
        if self.is_code(p) {
            self.set_code_text(p, &f.text);
            return;
        }
        if self.is_frontmatter(p) {
            self.set_frontmatter_source(p, f.text.clone());
            return;
        }
        if self.is_open_raw_block(p) {
            if let Some(Block::Raw { kind, source, inner, .. }) = self.node_mut(p)
                && *source != f.text
            {
                replace_source(source, None, &f.text, Some((*kind, inner)));
                self.refresh_ref_defs();
            }
            return;
        }
        if self.is_math_display(p) {
            self.set_math_display_tex(p, &f.text);
            return;
        }
        if self.is_html_image_line(p) {
            let align = match self.node(p) {
                Some(Block::Raw { kind: RawKind::Html, source, .. }) => {
                    crate::imglayout::html_image_line_inlines(source).and_then(|(_, a)| a)
                }
                _ => None,
            };
            let inlines = f.to_inlines();
            let block = crate::imglayout::html_image_line_from_inlines(&inlines, align)
                .unwrap_or(Block::Paragraph(inlines));
            if let Some(slot) = self.node_mut(p) {
                match (slot, block) {
                    (Block::Raw { source, .. }, Block::Raw { source: next, kind: RawKind::Html, .. }) => {
                        replace_source(source, None, &next, None);
                    }
                    (slot, block) => *slot = block,
                }
            }
            return;
        }
        if let Some(i) = self.node_mut(p).and_then(inlines_of_mut) {
            *i = f.to_inlines();
        }
    }

    /// Toggles the task checkbox of item `item_ix` in the list at `list_path`.
    pub fn toggle_task(&mut self, list_path: &TextPath, item_ix: usize) -> bool {
        let Some(Block::List { items, .. }) = self.node_mut(list_path) else {
            return false;
        };
        let Some(item) = items.get_mut(item_ix) else {
            return false;
        };
        let Some(done) = item.task.as_mut() else {
            return false;
        };
        *done = !*done;
        true
    }

    /// Inserts `blocks` right after the block at `p`, in the same container.
    pub(crate) fn insert_after_block(&mut self, p: &TextPath, blocks: Vec<Block>) {
        self.insert_blocks_at(p, false, blocks);
    }

    /// Inserts `blocks` immediately before or after `p` in its container,
    /// returning the path of the first inserted block.
    pub(crate) fn insert_blocks_at(&mut self, p: &TextPath, before: bool, blocks: Vec<Block>) -> TextPath {
        let mut out = p.clone();
        match p.steps.last() {
            None => {
                let at = if before { p.block } else { p.block + 1 };
                for (k, b) in blocks.into_iter().enumerate() {
                    self.blocks.insert(at + k, Entry::new(b, None));
                }
                out.block = at;
            }
            Some(&Step::List(i, c)) => {
                let at = if before { c } else { c + 1 };
                let parent = &p.steps[..p.steps.len() - 1];
                if let Some(Block::List { items, .. }) = block_at_mut(&mut self.blocks[p.block].block, parent) {
                    items[i].blocks.splice(at..at, blocks);
                }
                if let Some(Step::List(_, lc)) = out.steps.last_mut() {
                    *lc = at;
                }
            }
            Some(&Step::Quote(i) | &Step::Details(i)) => {
                let at = if before { i } else { i + 1 };
                let parent = &p.steps[..p.steps.len() - 1];
                if let Some(children) = block_at_mut(&mut self.blocks[p.block].block, parent).and_then(seq_mut) {
                    children.splice(at..at, blocks);
                }
                if let Some(Step::Quote(qi) | Step::Details(qi)) = out.steps.last_mut() {
                    *qi = at;
                }
            }
            Some(&Step::Column(c, i)) => {
                let at = if before { i } else { i + 1 };
                let parent = &p.steps[..p.steps.len() - 1];
                if let Some(Block::Columns(cols)) = block_at_mut(&mut self.blocks[p.block].block, parent)
                    && let Some(col) = cols.get_mut(c)
                {
                    col.blocks.splice(at..at, blocks);
                }
                if let Some(Step::Column(_, ci)) = out.steps.last_mut() {
                    *ci = at;
                }
            }
        }
        out
    }

    /// Replaces the single block at `p` in its immediate container with `blocks`.
    pub(crate) fn replace_block_with(&mut self, p: &TextPath, blocks: Vec<Block>) {
        match p.steps.last() {
            None => {
                let origin = self.hidden_defs_origin(p.block);
                self.blocks.splice(
                    p.block..=p.block,
                    blocks.into_iter().map(|b| Entry::new(b, origin)),
                );
            }
            Some(&Step::List(i, c)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                if let Some(Block::List { items, .. }) = block_at_mut(&mut self.blocks[p.block].block, parent) {
                    items[i].blocks.splice(c..=c, blocks);
                }
            }
            Some(&Step::Quote(i) | &Step::Details(i)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                if let Some(children) = block_at_mut(&mut self.blocks[p.block].block, parent).and_then(seq_mut) {
                    children.splice(i..=i, blocks);
                }
            }
            Some(&Step::Column(c, i)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                if let Some(Block::Columns(cols)) = block_at_mut(&mut self.blocks[p.block].block, parent)
                    && let Some(col) = cols.get_mut(c)
                {
                    col.blocks.splice(i..=i, blocks);
                }
            }
        }
    }

    /// The path `k` blocks after `p` in its immediate container.
    pub(crate) fn sibling_after(p: &TextPath, k: usize) -> TextPath {
        let mut q = p.clone();
        match q.steps.last_mut() {
            Some(Step::List(_, c)) => *c += k,
            Some(Step::Quote(i) | Step::Details(i)) => *i += k,
            Some(Step::Column(_, i)) => *i += k,
            None => q.block += k,
        }
        q
    }

    /// Adjacent block immediately before (`!after`) or after (`after`) `p` inside
    /// its immediate container (`self.blocks`, `ListItem.blocks`, `Quote`, `Details`, or `Column`).
    pub fn sibling_block(&self, p: &TextPath, after: bool) -> Option<(TextPath, &Block)> {
        let mut q = TextPath { cell: None, ..p.clone() };
        match q.steps.last_mut() {
            None => {
                let ix = if after { p.block.checked_add(1)? } else { p.block.checked_sub(1)? };
                q.block = ix;
                self.blocks.get(ix).map(|e| (q, &e.block))
            }
            Some(Step::List(i, c)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                let root = &self.blocks.get(p.block)?.block;
                let Block::List { items, .. } = block_at(root, parent)? else { return None };
                let blocks = &items.get(*i)?.blocks;
                let ix = if after { (*c).checked_add(1)? } else { (*c).checked_sub(1)? };
                *c = ix;
                blocks.get(ix).map(|b| (q, b))
            }
            Some(Step::Quote(i) | Step::Details(i)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                let root = &self.blocks.get(p.block)?.block;
                let children = match block_at(root, parent)? {
                    Block::Quote(c) | Block::Details { children: c, .. } => c,
                    _ => return None,
                };
                let ix = if after { (*i).checked_add(1)? } else { (*i).checked_sub(1)? };
                *i = ix;
                children.get(ix).map(|b| (q, b))
            }
            Some(Step::Column(c, i)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                let root = &self.blocks.get(p.block)?.block;
                let Block::Columns(cols) = block_at(root, parent)? else { return None };
                let blocks = &cols.get(*c)?.blocks;
                let ix = if after { (*i).checked_add(1)? } else { (*i).checked_sub(1)? };
                *i = ix;
                blocks.get(ix).map(|b| (q, b))
            }
        }
    }

    /// Materializes a new empty paragraph immediately before (`!after`) or
    /// after (`after`) `p`, placing the caret at its start. The block it goes
    /// into keeps its origin, so the blocks around it save as they were written.
    pub fn insert_paragraph_beside_block(&mut self, p: &TextPath, after: bool) -> Caret {
        if !after && matches!(p.steps.last(), Some(Step::Details(0))) {
            let outer = TextPath { block: p.block, steps: p.steps[..p.steps.len() - 1].to_vec(), cell: None };
            let path = self.insert_blocks_at(&outer, true, vec![Block::empty_paragraph()]);
            return Caret { path, at: 0 };
        }
        let base = TextPath { cell: None, ..p.clone() };
        let path = self.insert_blocks_at(&base, !after, vec![Block::empty_paragraph()]);
        Caret { path, at: 0 }
    }

    /// Types `s` at the caret (no line breaks: Enter is `enter`).
    pub fn insert_text(&mut self, caret: &Caret, s: &str) -> Caret {
        let s = s.replace(['\r', '\n'], "");
        if self.is_code(&caret.path) || self.is_open_raw_block(&caret.path) {
            return self.replace_raw_range(&caret.path, caret.at, caret.at, &s);
        }
        let Some(mut f) = self.flat(&caret.path) else { return caret.clone() };
        f.insert(caret.at, &s);
        self.set_flat(&caret.path, &f);
        Caret { path: caret.path.clone(), at: caret.at + s.len() }
    }

    pub fn delete_range(&mut self, path: &TextPath, from: usize, to: usize) -> Caret {
        if self.is_code(path) || self.is_open_raw_block(path) {
            return self.replace_raw_range(path, from, to, "");
        }
        if let Some(mut f) = self.flat(path) {
            f.delete(from, to);
            self.set_flat(path, &f);
        }
        Caret { path: path.clone(), at: from }
    }

    /// Sets or updates a link over `from..to` in the text block at `path`. An
    /// address in angle brackets there stays outside it: it is a link itself,
    /// and Markdown reads no link inside a link.
    pub fn set_link(&mut self, path: &TextPath, from: usize, to: usize, dest: &str, title: &str) -> bool {
        use crate::rawview::{InlineAtom, inline_atom};
        let Some(mut f) = self.flat(path) else { return false };
        let meta = LinkMeta { dest: dest.to_string(), title: title.to_string(), ref_label: None };
        let addresses: Vec<usize> = f
            .objects()
            .filter(|(at, object)| {
                (from..to).contains(at)
                    && matches!(object, Inline::Raw { source }
                        if matches!(inline_atom(source), InlineAtom::Autolink { .. }))
            })
            .map(|(at, _)| at)
            .collect();
        let mut changed = false;
        let mut start = from;
        for end in addresses.into_iter().chain([to]) {
            changed |= f.set_link(start, end, Some(meta.clone()));
            start = end + ATOM_LEN;
        }
        if changed {
            self.set_flat(path, &f);
        }
        changed
    }

    /// Removes the link over `from..to` in the text block at `path`, keeping its text and marks.
    pub fn remove_link(&mut self, path: &TextPath, from: usize, to: usize) -> bool {
        let Some(mut f) = self.flat(path) else { return false };
        if !f.set_link(from, to, None) {
            return false;
        }
        self.set_flat(path, &f);
        true
    }

    pub fn enter_source(&mut self, path: &TextPath, from: usize, to: usize) -> Caret {
        let mut line = String::from("\n");
        if let Some(code) = self.code_at(path) {
            line.push_str(crate::codeblock::leading_blanks(&code.text, from.min(code.text.len())));
        }
        self.replace_raw_range(path, from, to, &line)
    }

    /// Enter at the caret (G1, G2), as the Electron editor's Enter does it
    /// (ProseMirror `splitBlock`, `splitListItem`, then `liftEmptyBlock`).
    pub fn enter(&mut self, caret: &Caret) -> Caret {
        let p = &caret.path;
        // A cell holds one line (Enter in a table is the editor's).
        if p.cell.is_some() {
            return caret.clone();
        }
        if self.is_code(p) || self.is_frontmatter(p) || self.is_open_raw_block(p) || self.is_math_display(p) {
            return self.enter_source(p, caret.at, caret.at);
        }
        if matches!(p.steps.last(), Some(Step::Quote(_))) {
            return self.enter_in_quote(caret);
        }
        if matches!(p.steps.last(), Some(Step::Details(_))) {
            return self.enter_in_details(caret);
        }
        let Some(mut left) = self.flat(p) else { return caret.clone() };
        if self.is_html_image_line(p) {
            let align = match self.node(p) {
                Some(Block::Raw { kind: RawKind::Html, source, .. }) => {
                    crate::imglayout::html_image_line_inlines(source).and_then(|(_, a)| a)
                }
                _ => None,
            };
            if caret.at == 0 && !matches!(p.steps.last(), Some(Step::List(_, 0) | Step::Details(0))) {
                self.insert_blocks_at(p, true, vec![Block::empty_paragraph()]);
                return Caret { path: Self::sibling_after(p, 1), at: 0 };
            }
            if caret.at >= left.text.len() {
                let next = self.insert_blocks_at(p, false, vec![Block::empty_paragraph()]);
                return Caret { path: next, at: 0 };
            }
            let right_inlines = left.split_off(caret.at).to_inlines();
            self.set_flat(p, &left);
            let right_block = crate::imglayout::html_image_line_from_inlines(&right_inlines, align)
                .unwrap_or(Block::Paragraph(right_inlines));
            let next = self.insert_blocks_at(p, false, vec![right_block]);
            return Caret { path: next, at: 0 };
        }
        if p.steps.is_empty() || matches!(p.steps.last(), Some(Step::Column(..))) {
            let at_end = caret.at >= left.text.len();
            let right = left.split_off(caret.at);
            self.set_flat(p, &left);
            // A heading split inside stays two headings; at its end the new
            // block is a paragraph.
            let block = match self.node(p) {
                Some(Block::Heading { level, .. }) if !at_end => Block::Heading { level: *level, content: right.to_inlines() },
                _ => Block::Paragraph(right.to_inlines()),
            };
            let next = self.insert_blocks_at(p, false, vec![block]);
            return Caret { path: next, at: 0 };
        }
        let Some(&Step::List(item_ix, child_ix)) = p.steps.last() else {
            return caret.clone();
        };
        let parent_steps = p.steps[..p.steps.len() - 1].to_vec();
        let top = p.block;
        if left.text.is_empty() {
            // An empty item leaves the list, one level out (dropping any task box).
            if child_ix == 0 {
                if let Some(Block::List { items, .. }) = block_at_mut(&mut self.blocks[top].block, &parent_steps) {
                    if let Some(item) = items.get_mut(item_ix) {
                        item.task = None;
                        item.task_gap_removed = false;
                    }
                }
                return self.outdent(caret).unwrap_or_else(|| caret.clone());
            }
            // An empty last paragraph of an item starts the next item.
            let Some(Block::List { items, .. }) = block_at_mut(&mut self.blocks[top].block, &parent_steps) else {
                return caret.clone();
            };
            if child_ix + 1 == items[item_ix].blocks.len() {
                let b = items[item_ix].blocks.pop().unwrap();
                items.insert(item_ix + 1, ListItem::new(None, vec![b]));
                let mut steps = parent_steps;
                steps.push(Step::List(item_ix + 1, 0));
                return Caret { path: TextPath { block: top, steps, cell: None }, at: 0 };
            }
        }
        let right = left.split_off(caret.at);
        self.set_flat(p, &left);
        let Some(Block::List { items, .. }) = block_at_mut(&mut self.blocks[top].block, &parent_steps) else {
            return caret.clone();
        };
        let item = &mut items[item_ix];
        let moved: Vec<Block> = item.blocks.drain(child_ix + 1..).collect();
        let mut blocks = vec![Block::Paragraph(right.to_inlines())];
        blocks.extend(moved);
        // A task item's box is on its first line: only splitting that line
        // gives the new item an (unchecked) box. Before the first letter the
        // text moves down with its own box and the empty item above it gets
        // the unchecked one.
        let new_item = if child_ix == 0 && caret.at == 0 {
            let moved = ListItem { task: item.task, task_gap_removed: item.task_gap_removed, blocks };
            item.task = item.task.map(|_| false);
            item.task_gap_removed = false;
            moved
        } else {
            let task = if child_ix == 0 { item.task.map(|_| false) } else { None };
            ListItem::new(task, blocks)
        };
        items.insert(item_ix + 1, new_item);
        let mut steps = parent_steps;
        steps.push(Step::List(item_ix + 1, 0));
        Caret { path: TextPath { block: top, steps, cell: None }, at: 0 }
    }

    /// Backspace with the caret at the start of a text block, as the Electron
    /// editor's (ProseMirror `joinBackward`):
    /// - the first item of a list leaves it (a top-level list: a paragraph
    ///   before the rest of the list, which keeps its numbering; a nested
    ///   list: a paragraph of the item holding it);
    /// - another item joins the item before it, as a further paragraph of it
    ///   (a second Backspace then joins the text);
    /// - after a paragraph or heading, the text joins it;
    /// - after a list, the block becomes that list's last item;
    /// - after any other block (code, a table, a formula, HTML) nothing
    ///   happens here: `delete_at_boundary` decides.
    ///
    /// In a task item's first paragraph, Backspace deletes the space after
    /// the checkbox before it can delete the box itself.
    pub fn join_backward(&mut self, caret: &Caret) -> Option<Caret> {
        self.join_backward_inner(caret, true)
    }

    fn join_backward_inner(&mut self, caret: &Caret, allow_task_uncheck: bool) -> Option<Caret> {
        // Cells and code blocks are never joined (ProseMirror: isolating).
        if caret.at != 0
            || caret.path.cell.is_some()
            || self.is_code(&caret.path)
            || self.is_frontmatter(&caret.path)
            || self.is_open_raw_block(&caret.path)
            || self.is_math_display(&caret.path)
        {
            return None;
        }
        let p = caret.path.clone();
        match p.steps.last() {
            Some(&Step::List(item_ix, 0)) => {
                if allow_task_uncheck {
                    let parent = &p.steps[..p.steps.len() - 1];
                    if let Some(Block::List { items, .. }) = block_at_mut(&mut self.blocks[p.block].block, parent) {
                        let item = &mut items[item_ix];
                        if item.task.is_some() {
                            if item.task_gap_removed {
                                item.task = None;
                                item.task_gap_removed = false;
                            } else {
                                item.task_gap_removed = true;
                            }
                            return Some(caret.clone());
                        }
                    }
                }
                if item_ix == 0 {
                    if let Some(c) = self.join_lists(caret) {
                        return Some(c);
                    }
                    return self.lift_first(caret);
                }
                return self.join_items(caret);
            }
            Some(&Step::Quote(0)) => {
                return self.lift_or_merge_first_quote_child(caret);
            }
            // A fold's summary joins nothing (Electron selects the block before).
            Some(&Step::Details(0)) => return None,
            _ => {}
        }
        let prev = sibling_before(&p)?;
        if crate::details::is_details_summary(self, &prev) {
            return None;
        }
        match self.node(&prev)? {
            Block::Paragraph(_) | Block::Heading { .. } => {
                let mut into = self.flat(&prev)?;
                if into.text.is_empty() && !matches!(prev.steps.last(), Some(Step::Details(0))) {
                    let removed_origin = prev.steps.is_empty().then(|| self.hidden_defs_origin(prev.block)).flatten();
                    self.remove_text_block(&prev);
                    let shift = self.rescue_hidden_defs(removed_origin, prev.block);
                    let path = if shift > 0 { TextPath::top(prev.block + shift) } else { prev };
                    return Some(Caret { path, at: 0 });
                }
                let mine = self.flat(&p)?;
                let at = into.text.len();
                into.append(&mine);
                self.set_flat(&prev, &into);
                let removed_origin = p.steps.is_empty().then(|| self.hidden_defs_origin(p.block)).flatten();
                self.remove_text_block(&p);
                let shift = self.rescue_hidden_defs(removed_origin, prev.block);
                let path = if shift > 0 { TextPath::top(prev.block + shift) } else { prev };
                Some(Caret { path, at })
            }
            Block::List { .. } | Block::Quote(_) => {
                self.move_into_container(&p, &prev)
            }
            _ => None,
        }
    }

    fn move_into_container(&mut self, p: &TextPath, prev: &TextPath) -> Option<Caret> {
        let removed_origin = p.steps.is_empty().then(|| self.hidden_defs_origin(p.block)).flatten();
        let step = match self.node(prev)? {
            Block::List { .. } => {
                let b = self.take_block(p)?;
                let Some(Block::List { items, .. }) = self.node_mut(prev) else { return None };
                items.push(ListItem::new(None, vec![b]));
                Step::List(items.len() - 1, 0)
            }
            Block::Quote(_) => {
                let b = self.take_block(p)?;
                let Some(Block::Quote(children)) = self.node_mut(prev) else { return None };
                children.push(b);
                Step::Quote(children.len() - 1)
            }
            _ => return None,
        };
        let mut path = prev.clone();
        path.steps.push(step);
        let shift = self.rescue_hidden_defs(removed_origin, prev.block);
        path.block += shift;
        Some(Caret { path, at: 0 })
    }

    fn find_cut_after(&self, p: &TextPath) -> Option<(TextPath, bool)> {
        let mut q = p.clone();
        loop {
            if let Some((n, _)) = self.sibling_block(&q, true) {
                return Some((n, q == *p));
            }
            let last = q.steps.pop()?;
            if matches!(last, Step::Column(..) | Step::Details(_)) {
                return None;
            }
            if let Step::List(i, _) = last
                && matches!(self.node(&q), Some(Block::List { items, .. }) if i + 1 < items.len())
            {
                let mut n = q;
                n.steps.push(Step::List(i + 1, 0));
                return Some((n, false));
            }
        }
    }

    fn land_in_block(&self, p: &TextPath, from_start: bool) -> Option<Landing> {
        if self.is_folded_away(p) || self.is_frontmatter(p) {
            return None;
        }
        if self.is_code(p) || self.is_html_image_line(p) {
            let at = if from_start { 0 } else { self.flat(p)?.text.len() };
            return Some(Landing::Caret(Caret { path: p.clone(), at }));
        }
        match self.node(p)? {
            Block::Paragraph(_) | Block::Heading { .. } => {
                let at = if from_start { 0 } else { self.flat(p)?.text.len() };
                Some(Landing::Caret(Caret { path: p.clone(), at }))
            }
            Block::MathDisplay { .. } | Block::Columns(_) | Block::Raw { .. } => {
                Some(Landing::Node(p.clone()))
            }
            Block::Quote(children) | Block::Details { children, .. } => {
                let mut indices: Vec<usize> = (0..children.len()).collect();
                if !from_start {
                    indices.reverse();
                }
                for i in indices {
                    let mut child = p.clone();
                    child.steps.push(if matches!(self.node(p), Some(Block::Quote(_))) {
                        Step::Quote(i)
                    } else {
                        Step::Details(i)
                    });
                    if let Some(land) = self.land_in_block(&child, from_start) {
                        return Some(land);
                    }
                }
                None
            }
            Block::List { items, .. } => {
                let mut item_indices: Vec<usize> = (0..items.len()).collect();
                if !from_start {
                    item_indices.reverse();
                }
                for i in item_indices {
                    let mut block_indices: Vec<usize> = (0..items[i].blocks.len()).collect();
                    if !from_start {
                        block_indices.reverse();
                    }
                    for c in block_indices {
                        let mut child = p.clone();
                        child.steps.push(Step::List(i, c));
                        if let Some(land) = self.land_in_block(&child, from_start) {
                            return Some(land);
                        }
                    }
                }
                None
            }
        }
    }

    fn structural_land_around(&self, cut: &TextPath, forward: bool) -> Option<Landing> {
        let mut order: Vec<Option<Landing>> = Vec::new();
        let after_here = self.land_in_block(cut, true);
        let mut q = cut.clone();
        let mut after_ancestor = None;
        while !q.steps.is_empty() && after_ancestor.is_none() {
            if let Some((next, _)) = self.sibling_block(&q, true) {
                after_ancestor = self.land_in_block(&next, true);
                break;
            }
            let last = q.steps.pop().unwrap();
            if let Step::List(i, _) = last
                && let Some(Block::List { items, .. }) = self.node(&q)
                && i + 1 < items.len()
            {
                let mut next = q.clone();
                next.steps.push(Step::List(i + 1, 0));
                after_ancestor = self.land_in_block(&next, true);
                break;
            }
        }
        let after_top = ((cut.block + 1)..self.blocks.len())
            .find_map(|b| self.land_in_block(&TextPath::top(b), true));
        let mut q = cut.clone();
        let mut before_ancestor = None;
        while !q.steps.is_empty() && before_ancestor.is_none() {
            if let Some(prev) = sibling_before(&q)
                && let Some(land) = self.land_in_block(&prev, false)
            {
                before_ancestor = Some(land);
                break;
            }
            let last = q.steps.pop().unwrap();
            if let Step::List(i, _) = last
                && i > 0
                && let Some(Block::List { items, .. }) = self.node(&q)
                && let Some(prev_item) = items.get(i - 1)
                && !prev_item.blocks.is_empty()
            {
                let mut prev = q.clone();
                prev.steps.push(Step::List(i - 1, prev_item.blocks.len() - 1));
                before_ancestor = self.land_in_block(&prev, false);
            }
        }
        let before_top = (0..cut.block.min(self.blocks.len()))
            .rev()
            .find_map(|b| self.land_in_block(&TextPath::top(b), false));
        if forward {
            order.extend([after_here, after_ancestor, after_top, before_ancestor, before_top]);
        } else {
            order.extend([before_ancestor, before_top, after_here, after_ancestor, after_top]);
        }
        order.into_iter().flatten().next()
    }

    pub(crate) fn land_on_remaining(&self, target: TextPath, forward: bool) -> Landing {
        if let Some(land) = self.land_in_block(&target, forward) {
            return land;
        }
        if let Some(land) = self.structural_land_around(&target, forward) {
            return land;
        }
        let fallback = (target.block..self.blocks.len())
            .chain((0..target.block.min(self.blocks.len())).rev())
            .find(|&b| !self.is_frontmatter(&TextPath::top(b)))
            .unwrap_or(0);
        Landing::Node(TextPath::top(fallback))
    }

    fn delete_at_code_boundary(&mut self, caret: &Caret, forward: bool) -> Option<(Landing, bool)> {
        let p = &caret.path;
        let mine = self.flat(p)?;
        let len = mine.text.len();
        if caret.at != if forward { len } else { 0 } {
            return None;
        }
        if !forward {
            if mine.text.is_empty() {
                if matches!(p.steps.last(), Some(Step::List(_, 0))) {
                    return Some((Landing::Caret(self.clear_node(p)), true));
                }
                if let Some(prev) = sibling_before(p) && !self.is_frontmatter(&prev) {
                    self.remove_preserving_defs(p);
                    return Some((self.land_on_remaining(prev, false), true));
                }
                return Some((Landing::Caret(self.clear_node(p)), true));
            }
            return match p.steps.last() {
                Some(&Step::List(item_ix, 0)) => {
                    let c = if item_ix == 0 {
                        self.join_lists(caret).or_else(|| self.lift_first(caret))?
                    } else {
                        self.join_items(caret)?
                    };
                    Some((Landing::Caret(c), true))
                }
                Some(&Step::Quote(0)) => {
                    self.lift_or_merge_first_quote_child(caret).map(|c| (Landing::Caret(c), true))
                }
                _ => None,
            };
        }
        if mine.text.is_empty()
            && !matches!(p.steps.last(), Some(Step::List(_, 0)))
            && self.find_cut_after(p).is_some_and(|(next, own)| own && !self.is_frontmatter(&next))
        {
            return Some((self.remove_landing_after(p), true));
        }
        None
    }

    /// Removes the block at `p` and lands on what follows it.
    fn remove_landing_after(&mut self, p: &TextPath) -> Landing {
        let (_, restored) = self.remove_preserving_defs(p);
        self.land_on_remaining(TextPath { block: p.block + restored, ..p.clone() }, true)
    }

    /// Backspace at the start (`!forward`) or Delete at the end (`forward`)
    /// of the text block at `caret`, against the block immediately beside it
    /// (or beside the container it ends), as the Electron editor's
    /// `joinBackward`/`selectNodeBackward` and `joinForward`/`selectNodeForward`:
    /// - a paragraph, heading, list or quote there joins (`join_backward`);
    /// - an empty paragraph beside code, a table, a formula, a rule or HTML
    ///   goes: the caret lands at the near edge of the block's text, or the
    ///   block is selected when it has none;
    /// - an atom (formula, rule, HTML, footnote definition) beside text goes;
    /// - code, a table or a fold beside text is selected (`delete_node` is
    ///   the second press).
    ///
    /// Gives where the selection lands and whether the note changed.
    pub fn delete_at_boundary(&mut self, caret: &Caret, forward: bool) -> Option<(Landing, bool)> {
        let p = &caret.path;
        if p.cell.is_some() {
            return None;
        }
        if self.is_code(p) {
            return self.delete_at_code_boundary(caret, forward);
        }
        let len = self.flat(p)?.text.len();
        if caret.at != if forward { len } else { 0 } {
            return None;
        }
        if self.is_frontmatter(p) || self.is_open_raw_block(p) || self.is_math_display(p) {
            if len > 0 {
                return None;
            }
            if !forward {
                if let Some(prev) = sibling_before(p) && !self.is_frontmatter(&prev) {
                    self.remove_preserving_defs(p);
                    return Some((self.land_on_remaining(prev, false), true));
                }
                let (cut, restored) = self.remove_preserving_defs(p);
                if self.blocks.is_empty() {
                    self.blocks.push(Entry::new(Block::empty_paragraph(), None));
                }
                let landing = if restored > 0 {
                    self.land_after_cut(cut, restored)
                } else {
                    self.land_on_remaining(TextPath::top(0), true)
                };
                return Some((landing, true));
            }
            if self.sibling_block(p, true).is_some() {
                return Some((self.remove_landing_after(p), true));
            }
            if self.is_frontmatter(p) {
                self.remove_text_block(p);
                if self.blocks.is_empty() {
                    self.blocks.push(Entry::new(Block::empty_paragraph(), None));
                }
                return Some((self.land_on_remaining(TextPath::top(0), true), true));
            }
            return None;
        }
        if crate::details::is_details_summary(self, p) {
            let det = TextPath { block: p.block, steps: p.steps[..p.steps.len() - 1].to_vec(), cell: None };
            let has_body = matches!(self.node(&det), Some(Block::Details { children, .. }) if children.len() > 1);
            if !forward {
                if !has_body && len == 0 {
                    if let Some(prev) = sibling_before(&det) && !self.is_frontmatter(&prev) {
                        self.remove_preserving_defs(&det);
                        return Some((self.land_on_remaining(prev, false), true));
                    }
                    return Some((Landing::Caret(self.clear_node(&det)), true));
                }
                let prev = sibling_before(&det)?;
                if self.is_frontmatter(&prev) {
                    return None;
                }
                return Some((Landing::Node(prev), false));
            }
            if !has_body && len == 0 && self.find_cut_after(&det).is_some_and(|(n, _)| !self.is_frontmatter(&n)) {
                return Some((self.remove_landing_after(&det), true));
            }
            return None;
        }
        // The block beside: for Delete, at the end of a container the cut
        // moves out of it (ProseMirror `findCutAfter`).
        let (next, own) = if forward {
            self.find_cut_after(p)?
        } else {
            match sibling_before(p) {
                Some(b) if !matches!(self.node(&b)?, Block::Paragraph(_) | Block::Heading { .. } | Block::List { .. } | Block::Quote(_)) => (b, true),
                _ => return self.join_backward(caret).map(|c| (Landing::Caret(c), true)),
            }
        };
        let atom = match self.node(&next)? {
            Block::Paragraph(_) | Block::Heading { .. } | Block::List { .. } | Block::Quote(_) => {
                // The first text block at the cut joins the one before it,
                // or lifts a leading atom out of a quote/list container.
                let mut first = next;
                loop {
                    match self.node(&first)? {
                        Block::List { .. } => first.steps.push(Step::List(0, 0)),
                        Block::Quote(_) => first.steps.push(Step::Quote(0)),
                        Block::Paragraph(_) | Block::Heading { .. } => break,
                        Block::MathDisplay { .. } | Block::Raw { .. }
                            if !self.is_frontmatter(&first) && !self.is_code(&first) && !first.steps.is_empty() =>
                        {
                            if matches!(first.steps.last(), Some(Step::Quote(0))) {
                                self.lift_or_merge_first_quote_child(&Caret { path: first, at: 0 })?;
                                return Some((Landing::Caret(caret.clone()), true));
                            }
                            if matches!(first.steps.last(), Some(Step::List(0, 0))) {
                                self.lift_first(&Caret { path: first, at: 0 })?;
                                return Some((Landing::Caret(caret.clone()), true));
                            }
                            return None;
                        }
                        _ => return None,
                    }
                }
                let first_top = first.steps.is_empty();
                let joined = self.join_backward_inner(&Caret { path: first, at: 0 }, false)?;
                let land = if first_top && caret.path.steps.is_empty() {
                    joined
                } else {
                    caret.clone()
                };
                return Some((Landing::Caret(land), true));
            }
            Block::Raw { kind: RawKind::FrontMatter, .. } => return None,
            Block::Raw { kind: RawKind::Table, .. } | Block::Details { .. } | Block::Columns(_) => false,
            Block::Raw { kind: RawKind::Code, .. } => !self.is_code(&next),
            Block::MathDisplay { .. } | Block::Raw { .. } => true,
        };
        let keep_own = matches!(p.steps.last(), Some(Step::List(_, 0) | Step::Details(0)));
        if own && len == 0 && !keep_own {
            // The empty block goes; the caret goes to the near edge of the
            // text beside it, if it holds any, or the block is selected.
            let (cut, _) = self.remove_preserving_defs(p);
            let block = if forward { cut } else { next };
            return Some((self.land_on_remaining(block, forward), true));
        }
        if !atom {
            return Some((Landing::Node(next), false));
        }
        let (_, restored) = self.remove_preserving_defs(&next);
        Some((Landing::Caret(if forward {
            caret.clone()
        } else {
            Caret { path: TextPath { block: next.block + restored, ..next }, at: 0 }
        }), true))
    }

    /// Lands at `cut`; `restored` definition blocks stand right before it.
    pub(crate) fn land_after_cut(&self, cut: TextPath, restored: usize) -> Landing {
        let before = TextPath { block: cut.block.saturating_sub(restored), ..cut.clone() };
        if self.node(&cut).is_none()
            && let Some(b) = sibling_before(&before).and_then(|q| self.land_in_block(&q, false))
        {
            return b;
        }
        self.land_on_remaining(cut, true)
    }

    /// Deletes the selected block at `p` (`Landing::Node`, a selected rule):
    /// lands on the structural neighbor at the cut (preferring the next
    /// sibling, then the previous one, keeping selectable atoms as `Node`).
    /// A first block of a list item leaves an empty paragraph.
    pub fn delete_node(&mut self, p: &TextPath) -> Option<Landing> {
        if matches!(p.steps.last(), Some(Step::List(_, 0))) {
            self.replace_block_with(p, vec![Block::empty_paragraph()]);
            return Some(Landing::Caret(Caret { path: p.clone(), at: 0 }));
        }
        let (cut, restored) = self.remove_preserving_defs(p);
        if self.blocks.is_empty() {
            self.blocks.push(Entry::new(Block::empty_paragraph(), None));
            return Some(Landing::Caret(Caret { path: TextPath::top(0), at: 0 }));
        }
        Some(self.land_after_cut(cut, restored))
    }

    /// Typing or pasting over the block selected whole at `p`: an empty
    /// paragraph takes its place, the caret in it (`replaceSelectionWith`).
    pub fn clear_node(&mut self, p: &TextPath) -> Caret {
        let mut lost = crate::doc::LostDefs::new();
        if p.steps.is_empty() && let Some(entry) = self.blocks.get_mut(p.block) {
            lost.extend(entry.origin.take().map(|k| (k, p.block)));
        }
        self.replace_block_with(p, vec![Block::empty_paragraph()]);
        let restored = self.restore_used_defs(lost, p.block);
        Caret { path: TextPath { block: p.block + restored, ..p.clone() }, at: 0 }
    }

    /// Backspace at the start of a list right after another list: the two
    /// become one, the first keeping its kind, numbers and markers, even
    /// when one is numbered and the other not (ProseMirror joins them).
    fn join_lists(&mut self, caret: &Caret) -> Option<Caret> {
        let p = &caret.path;
        let list_path = TextPath { block: p.block, steps: p.steps[..p.steps.len() - 1].to_vec(), cell: None };
        let before = sibling_before(&list_path)?;
        let Block::List { items: prev_items, .. } = self.node(&before)? else { return None };
        let n = prev_items.len();
        let Block::List { items, .. } = self.node(&list_path)?.clone() else { return None };
        let removed_origin = list_path.steps.is_empty().then(|| self.hidden_defs_origin(list_path.block)).flatten();
        self.remove_text_block(&list_path);
        let Some(Block::List { items: into, .. }) = self.node_mut(&before) else { return None };
        into.extend(items);
        let mut path = before;
        let shift = self.rescue_hidden_defs(removed_origin, path.block);
        path.block += shift;
        path.steps.push(Step::List(n, 0));
        Some(Caret { path, at: 0 })
    }

    /// Backspace at the start of an item other than the first: its blocks
    /// join the item before it, preserving any leading task checkbox as text.
    fn join_items(&mut self, caret: &Caret) -> Option<Caret> {
        let p = &caret.path;
        let Some(&Step::List(item_ix, _)) = p.steps.last() else { return None };
        let parent = p.steps[..p.steps.len() - 1].to_vec();
        let top = p.block;
        let Some(Block::List { items, .. }) = block_at_mut(&mut self.blocks[top].block, &parent) else { return None };
        let mut item = items.remove(item_ix);
        if let Some(done) = item.task {
            let gap = if item.task_gap_removed { "" } else { " " };
            let prefix = format!("{}{gap}", if done { "[x]" } else { "[ ]" });
            if let Some(first_block) = item.blocks.first_mut()
                && let Some(inlines) = inlines_of_mut(first_block)
            {
                inlines.insert(0, Inline::Text { text: prefix, marks: Default::default() });
            }
        }
        let prev = &mut items[item_ix - 1];
        let base = prev.blocks.len();
        prev.blocks.extend(item.blocks);
        let mut steps = parent;
        steps.push(Step::List(item_ix - 1, base));
        Some(Caret { path: TextPath { block: top, steps, cell: None }, at: 0 })
    }

    /// Backspace at the start of a list's first item.
    fn lift_first(&mut self, caret: &Caret) -> Option<Caret> {
        let p = &caret.path;
        let parent = p.steps[..p.steps.len() - 1].to_vec();
        if parent.is_empty() {
            return self.outdent(caret);
        }
        let top = p.block;
        let Some(Block::List { items, start, marker, tight }) = block_at_mut(&mut self.blocks[top].block, &parent) else { return None };
        let (start, marker, tight) = (*start, *marker, *tight);
        let first = items.remove(0);
        let rest: Vec<ListItem> = items.drain(..).collect();
        let grand = parent[..parent.len() - 1].to_vec();
        match *parent.last().unwrap() {
            Step::List(pi, pc) => {
                let Some(Block::List { items: outer, .. }) = block_at_mut(&mut self.blocks[top].block, &grand) else { return None };
                let holder = &mut outer[pi].blocks;
                holder.remove(pc);
                let mut at = pc;
                for b in first.blocks {
                    holder.insert(at, b);
                    at += 1;
                }
                if !rest.is_empty() {
                    holder.insert(at, Block::List { start, marker, tight, items: rest });
                }
                let mut steps = grand;
                steps.push(Step::List(pi, pc));
                Some(Caret { path: TextPath { block: top, steps, cell: None }, at: 0 })
            }
            seq @ (Step::Quote(qi) | Step::Details(qi)) => {
                let Some(children) = block_at_mut(&mut self.blocks[top].block, &grand).and_then(seq_mut) else { return None };
                children.remove(qi);
                let mut at = qi;
                for b in first.blocks {
                    children.insert(at, b);
                    at += 1;
                }
                if !rest.is_empty() {
                    children.insert(at, Block::List { start, marker, tight, items: rest });
                }
                let mut steps = grand;
                steps.push(seq);
                Some(Caret { path: TextPath { block: top, steps, cell: None }, at: 0 })
            }
            Step::Column(c, ci) => {
                let Some(Block::Columns(cols)) = block_at_mut(&mut self.blocks[top].block, &grand) else { return None };
                let col_blocks = &mut cols.get_mut(c)?.blocks;
                col_blocks.remove(ci);
                let mut at = ci;
                for b in first.blocks {
                    col_blocks.insert(at, b);
                    at += 1;
                }
                if !rest.is_empty() {
                    col_blocks.insert(at, Block::List { start, marker, tight, items: rest });
                }
                let mut steps = grand;
                steps.push(Step::Column(c, ci));
                Some(Caret { path: TextPath { block: top, steps, cell: None }, at: 0 })
            }
        }
    }

    /// Takes the block at `p` out of the document (an emptied list item,
    /// list, or quote goes with it).
    pub(crate) fn take_block(&mut self, p: &TextPath) -> Option<Block> {
        let b = self.node(p)?.clone();
        self.remove_text_block(p);
        Some(b)
    }

    /// Removes the block at `p` (a text block or any other); an emptied list
    /// item, list, or quote goes with it, and so on outwards. Returns the
    /// highest pruned cut path in the surviving tree.
    pub(crate) fn remove_text_block(&mut self, p: &TextPath) -> TextPath {
        let mut p = p.clone();
        loop {
            let Some(&last) = p.steps.last() else {
                self.blocks.remove(p.block);
                return p;
            };
            let parent = p.steps[..p.steps.len() - 1].to_vec();
            match last {
                Step::List(item_ix, child_ix) => {
                    let Some(Block::List { items, .. }) = block_at_mut(&mut self.blocks[p.block].block, &parent) else { return p };
                    items[item_ix].blocks.remove(child_ix);
                    if !items[item_ix].blocks.is_empty() {
                        return p;
                    }
                    items.remove(item_ix);
                    if !items.is_empty() {
                        p.steps.pop();
                        p.steps.push(Step::List(item_ix, 0));
                        return p;
                    }
                }
                Step::Quote(child_ix) | Step::Details(child_ix) => {
                    let Some(children) = block_at_mut(&mut self.blocks[p.block].block, &parent).and_then(seq_mut) else { return p };
                    children.remove(child_ix);
                    if !children.is_empty() {
                        return p;
                    }
                }
                Step::Column(col_ix, child_ix) => {
                    let Some(Block::Columns(cols)) = block_at_mut(&mut self.blocks[p.block].block, &parent) else { return p };
                    if let Some(col) = cols.get_mut(col_ix) {
                        col.blocks.remove(child_ix);
                        if col.blocks.is_empty() {
                            col.blocks.push(Block::empty_paragraph());
                        }
                    }
                    return p;
                }
            }
            p = TextPath { block: p.block, steps: parent, cell: None };
        }
    }

    /// The list items a selection from `a` to `b` covers (ProseMirror's
    /// `blockRange` for list items): the steps to their list (the innermost
    /// one holding both ends) and the first and last item.
    fn item_range(&self, a: &TextPath, b: &TextPath) -> Option<(Vec<Step>, usize, usize)> {
        let odd = |p: &TextPath| p.cell.is_some() || self.is_code(p) || self.is_frontmatter(p) || self.is_local_raw_block(p) || self.is_math_display(p);
        if a.block != b.block || odd(a) || odd(b) {
            return None;
        }
        let common = a.steps.iter().zip(&b.steps).take_while(|(x, y)| x == y).count();
        let k = (0..=common).rev().find(|&k| matches!((a.steps.get(k), b.steps.get(k)), (Some(Step::List(..)), Some(Step::List(..)))))?;
        let (&Step::List(i, _), &Step::List(j, _)) = (&a.steps[k], &b.steps[k]) else { return None };
        Some((a.steps[..k].to_vec(), i.min(j), i.max(j)))
    }

    /// Tab in a list item: it becomes the last item of a list inside the
    /// previous item.
    pub fn indent(&mut self, caret: &Caret) -> Option<Caret> {
        self.indent_range(caret, caret).map(|(c, _)| c)
    }

    /// Tab with the items from `a` to `b` selected (ProseMirror
    /// `sinkListItem`): they go into the previous item, joining its last
    /// list when that is of the same kind (bullets or numbers). Both ends
    /// come back where they went.
    pub fn indent_range(&mut self, a: &Caret, b: &Caret) -> Option<(Caret, Caret)> {
        let (parent, lo, hi) = self.item_range(&a.path, &b.path)?;
        if lo == 0 {
            return None;
        }
        let (top, k) = (a.path.block, parent.len());
        let Some(Block::List { items, start, marker: _, tight }) = block_at_mut(&mut self.blocks[top].block, &parent) else { return None };
        let (start, tight) = (*start, *tight);
        let moved: Vec<ListItem> = items.drain(lo..=hi).collect();
        let prev = &mut items[lo - 1];
        let base = match prev.blocks.last_mut() {
            Some(Block::List { items: sub, start: s, .. }) if s.is_some() == start.is_some() => {
                let base = sub.len();
                sub.extend(moved);
                base
            }
            _ => {
                prev.blocks.push(Block::List { start: start.map(|_| 1), marker: if start.is_some() { '.' } else { '-' }, tight, items: moved });
                0
            }
        };
        let child = prev.blocks.len() - 1;
        let map = |c: &Caret| {
            let Step::List(i, ch) = c.path.steps[k] else { unreachable!() };
            let mut steps = parent.clone();
            steps.extend([Step::List(lo - 1, child), Step::List(base + i - lo, ch)]);
            steps.extend_from_slice(&c.path.steps[k + 1..]);
            Caret { path: TextPath { block: top, steps, cell: None }, at: c.at }
        };
        Some((map(a), map(b)))
    }

    /// Shift+Tab (and Enter on an empty item): one level out (ProseMirror
    /// `liftListItem`).
    pub fn outdent(&mut self, caret: &Caret) -> Option<Caret> {
        self.outdent_range(caret, caret).map(|(c, _)| c)
    }

    /// Shift+Tab with the items from `a` to `b` selected. Items in a
    /// top-level list become blocks after the items before them; in a quote
    /// or fold, blocks there; in an outer list, items of the outer list
    /// (the items after them nested in the last). Both ends come back where
    /// they went.
    pub fn outdent_range(&mut self, a: &Caret, b: &Caret) -> Option<(Caret, Caret)> {
        let (parent, lo, hi) = self.item_range(&a.path, &b.path)?;
        let (top, k) = (a.path.block, parent.len());
        let Some(Block::List { items, start, marker, tight }) = block_at_mut(&mut self.blocks[top].block, &parent) else { return None };
        let (start, marker, tight) = (*start, *marker, *tight);
        let after: Vec<ListItem> = items.drain(hi + 1..).collect();
        let mut moved: Vec<ListItem> = items.drain(lo..).collect();
        let list_empty = items.is_empty();
        let item_of = |c: &Caret| match c.path.steps[k] {
            Step::List(i, ch) => (i - lo, ch),
            _ => unreachable!(),
        };
        let grand = parent[..k.saturating_sub(1)].to_vec();
        if let Some(&Step::List(pi, pc)) = parent.last() {
            // Into the parent list, right after the item holding this list.
            if !after.is_empty() {
                moved.last_mut()?.blocks.push(Block::List { start, marker, tight, items: after });
            }
            let Some(Block::List { items: outer, .. }) = block_at_mut(&mut self.blocks[top].block, &grand) else { return None };
            if list_empty {
                outer[pi].blocks.remove(pc);
            }
            outer.splice(pi + 1..pi + 1, moved);
            let map = |c: &Caret| {
                let (i, ch) = item_of(c);
                let mut steps = grand.clone();
                steps.push(Step::List(pi + 1 + i, ch));
                steps.extend_from_slice(&c.path.steps[k + 1..]);
                Caret { path: TextPath { block: top, steps, cell: None }, at: c.at }
            };
            return Some((map(a), map(b)));
        }
        // Out of the list: each item's blocks become blocks of the note,
        // quote or fold holding it, a task's box kept as text.
        let mut blocks = Vec::new();
        let mut firsts = Vec::new();
        for item in moved {
            let (bs, shift) = item.into_blocks_with_box();
            firsts.push((blocks.len(), shift));
            blocks.extend(bs);
        }
        if !after.is_empty() {
            blocks.push(Block::List { start, marker, tight, items: after });
        }
        let seq = parent.last().copied();
        let first = match seq {
            None => {
                let origin = self.hidden_defs_origin(top);
                let at = if list_empty { self.blocks.remove(top); top } else { top + 1 };
                self.blocks.splice(at..at, blocks.into_iter().map(|block| Entry::new(block, origin)));
                at
            }
            Some(Step::Quote(qi) | Step::Details(qi)) => {
                let children = block_at_mut(&mut self.blocks[top].block, &grand).and_then(seq_mut)?;
                let at = if list_empty { children.remove(qi); qi } else { qi + 1 };
                children.splice(at..at, blocks);
                at
            }
            Some(Step::Column(c, ci)) => {
                let Block::Columns(cols) = block_at_mut(&mut self.blocks[top].block, &grand)? else { return None };
                let col_blocks = &mut cols.get_mut(c)?.blocks;
                let at = if list_empty { col_blocks.remove(ci); ci } else { ci + 1 };
                col_blocks.splice(at..at, blocks);
                at
            }
            Some(_) => return None,
        };
        let map = |c: &Caret| {
            let (i, ch) = item_of(c);
            let (off, shift) = firsts[i];
            let rest = &c.path.steps[k + 1..];
            let at = if ch == 0 && rest.is_empty() { c.at + shift } else { c.at };
            let ix = first + off + ch;
            let (block, mut steps) = match seq {
                None => (ix, Vec::new()),
                Some(Step::Details(_)) => (top, [grand.as_slice(), &[Step::Details(ix)]].concat()),
                Some(Step::Column(col, _)) => (top, [grand.as_slice(), &[Step::Column(col, ix)]].concat()),
                Some(_) => (top, [grand.as_slice(), &[Step::Quote(ix)]].concat()),
            };
            steps.extend_from_slice(rest);
            Caret { path: TextPath { block, steps, cell: None }, at }
        };
        Some((map(a), map(b)))
    }
}

impl ListItem {
    /// The item's blocks, its task box kept as `[x]` text before its first
    /// paragraph: what the box is outside a list (Electron's `task_box` node
    /// written in a paragraph), and the length of that text.
    pub(crate) fn into_blocks_with_box(self) -> (Vec<Block>, usize) {
        let mut blocks = self.blocks;
        let mut shift = 0;
        if let (Some(done), Some(Block::Paragraph(inlines))) = (self.task, blocks.first_mut()) {
            let gap = if self.task_gap_removed { "" } else { " " };
            let text = format!("[{}]{gap}", if done { 'x' } else { ' ' });
            shift = text.len();
            inlines.insert(0, Inline::Text { text, marks: Marks::default() });
            normalise_inlines(inlines);
        }
        (blocks, shift)
    }
}

/// The block before `p` in the same container (the note, the item, or the quote).
pub(crate) fn code_text_to_flat(text: &str) -> Flat {
    let mut inlines = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            inlines.push(Inline::HardBreak);
        }
        if !line.is_empty() {
            inlines.push(Inline::Text { text: line.to_string(), marks: Marks::default() });
        }
    }
    Flat::from_inlines(&inlines)
}

pub(crate) fn sibling_before(p: &TextPath) -> Option<TextPath> {
    let mut q = p.clone();
    match q.steps.last_mut() {
        Some(Step::List(_, c)) if *c > 0 => {
            *c -= 1;
            Some(q)
        }
        Some(Step::Quote(i) | Step::Details(i)) if *i > 0 => {
            *i -= 1;
            Some(q)
        }
        Some(Step::Column(_, i)) if *i > 0 => {
            *i -= 1;
            Some(q)
        }
        Some(_) => None,
        None if p.block > 0 => Some(TextPath::top(p.block - 1)),
        None => None,
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;

    fn caret(doc: &Document, nth: usize, at: usize) -> Caret {
        Caret { path: doc.text_paths()[nth].clone(), at }
    }

    #[test]
    fn flat_round_trips_inlines() {
        let doc = Document::open("a *b* $x$ `c` [l](u) <span>h</span> <a id=\"x\"></a>\nnext\n");
        let p = &doc.text_paths()[0];
        let f = doc.flat(p).unwrap();
        // Formula, <a id="x">, </a>. Code, links and styled text remain editable.
        assert_eq!(f.text.matches(ATOM).count(), 3);
        assert!(f.marks_at(f.text.find('c').unwrap() + 1).code);
        assert!(f.text.contains('l'));
        assert!(f.text.contains('h'));
        assert_eq!(f.link_ranges().len(), 1);
        assert_eq!(f.link_ranges()[0].1.dest, "u");
        assert!(f.html_marks.iter().any(|(_, m)| m.iter().any(|h| h.tag == "span")));
        assert_eq!(f.to_inlines(), *inlines_of(doc.node(p).unwrap()).unwrap());
    }

    #[test]
    fn typing_inside_link_extends_it() {
        let mut doc = Document::open("a [foo](u) b\n");
        let p = doc.text_paths()[0].clone();
        let f = doc.flat(&p).unwrap();
        let at = f.text.find("foo").unwrap() + 2;
        let c = doc.insert_text(&Caret { path: p.clone(), at }, "X");
        assert_eq!(c.at, at + 1);
        assert_eq!(doc.save(), "a [foXo](u) b\n");
    }

    #[test]
    fn typing_at_link_edges_stays_outside_link() {
        let mut doc = Document::open("a [foo](u) b\n");
        let p = doc.text_paths()[0].clone();
        let f = doc.flat(&p).unwrap();
        let start = f.text.find("foo").unwrap();
        doc.insert_text(&Caret { path: p.clone(), at: start }, "L");
        let f = doc.flat(&p).unwrap();
        let end = f.text.find("foo").unwrap() + 3;
        doc.insert_text(&Caret { path: p.clone(), at: end }, "R");
        assert_eq!(doc.save(), "a L[foo](u)R b\n");

        // At paragraph start and end edges too.
        let mut edge_doc = Document::open("[bar](v)\n");
        let ep = edge_doc.text_paths()[0].clone();
        edge_doc.insert_text(&Caret { path: ep.clone(), at: 0 }, "L");
        let len = edge_doc.flat(&ep).unwrap().text.len();
        edge_doc.insert_text(&Caret { path: ep.clone(), at: len }, "R");
        assert_eq!(edge_doc.save(), "L[bar](v)R\n");
    }

    #[test]
    fn deleting_all_link_text_removes_link() {
        let mut doc = Document::open("a [foo](u) b\n");
        let p = doc.text_paths()[0].clone();
        let f = doc.flat(&p).unwrap();
        let start = f.text.find("foo").unwrap();
        doc.delete_range(&p, start, start + 3);
        assert_eq!(doc.save(), "a  b\n");
    }

    #[test]
    fn unedited_note_with_links_saves_byte_for_byte() {
        let src = "See [**bold** *em*](sub%20dir/a%20b.md#sec \"Title\") and [x](<with space.md>) and <https://example.com>.\n";
        let doc = Document::open(src);
        assert_eq!(doc.save(), src);
    }

    #[test]
    fn typing_inherits_marks_and_skips_atoms() {
        let mut doc = Document::open("a **bold** $x$ end\n");
        let p = doc.text_paths()[0].clone();
        let f = doc.flat(&p).unwrap();
        let at = f.text.find("bold").unwrap() + 4;
        let c = doc.insert_text(&Caret { path: p.clone(), at }, "er");
        assert_eq!(c.at, at + 2);
        assert_eq!(doc.save(), "a **bolder** $x$ end\n");
    }

    #[test]
    fn deleting_a_formula_removes_its_atom() {
        let mut doc = Document::open("x $\\alpha$ y\n");
        let p = doc.text_paths()[0].clone();
        let f = doc.flat(&p).unwrap();
        let at = f.text.find(ATOM).unwrap();
        doc.delete_range(&p, at, at + ATOM_LEN);
        assert_eq!(doc.save(), "x  y\n");
    }

    #[test]
    fn only_objects_flat_placed_are_objects() {
        assert_eq!(Flat::from_code(&format!("a{ATOM}b")).objects().count(), 0);
        let f = Flat::from_inlines(&[Inline::Text { text: format!("a{ATOM}b"), marks: Marks::default() }, Inline::HardBreak]);
        assert_eq!(f.objects().map(|(at, _)| at).collect::<Vec<_>>(), vec![2 + ATOM_LEN]);
        assert!(!f.is_object(1) && f.atom_index(2 + ATOM_LEN) == Some(0) && f.atom_index(1).is_none());
    }

    #[test]
    fn a_literal_object_character_is_text_when_edited_and_saved() {
        let src = format!("a{ATOM}b $x$\n");
        let mut doc = Document::open(&src);
        let p = doc.text_paths()[0].clone();
        let end = doc.flat(&p).unwrap().text.len();
        doc.insert_text(&Caret { path: p.clone(), at: end }, "!");
        assert_eq!(doc.save(), format!("a{ATOM}b $x$!\n"));
        let c = doc.insert_text(&Caret { path: p.clone(), at: 0 }, &format!("{ATOM}"));
        assert_eq!(c.at, ATOM_LEN);
        assert_eq!(doc.save(), format!("{ATOM}a{ATOM}b $x$!\n"));
        doc.delete_range(&p, 1 + ATOM_LEN, 1 + 2 * ATOM_LEN);
        assert_eq!(doc.save(), format!("{ATOM}ab $x$!\n"));
    }

    #[test]
    fn a_literal_object_character_in_code_deletes_and_pastes_as_text() {
        let src = format!("```\na{ATOM}b\n```\n");
        let mut doc = Document::open(&src);
        let p = TextPath::top(0);
        let before = doc.clone();
        let len = doc.flat(&p).unwrap().text.len();
        doc.delete_range(&p, len - 1, len);
        assert_eq!(doc.save(), format!("```\na{ATOM}\n```\n"));
        doc.delete_range(&p, 1, 1 + ATOM_LEN);
        assert_eq!(doc.save(), "```\na\n```\n");
        doc = before;
        assert_eq!(doc.save(), src);
        doc.paste(&Caret { path: p, at: 1 }, &format!("x{ATOM}\r\ny"));
        assert_eq!(doc.save(), format!("```\nax{ATOM}\ny{ATOM}b\n```\n"));
    }

    #[test]
    fn random_edits_keep_flat_equal_to_its_reparsed_save() {
        // No spaces or letters, which Markdown trims or joins to a formula's `$`.
        let src = format!("{ATOM}.![i](p.png).{ATOM}.$x$.{ATOM}\n");
        let pieces = [".", "·", &ATOM.to_string(), &format!(".{ATOM}.")];
        let paste_pieces = [
            ATOM.to_string(),
            format!(".{ATOM}."),
            format!(".{ATOM}.$y$.{ATOM}."),
            format!(".{ATOM}.![j](q.png).{ATOM}."),
        ];
        let mut seed = 0x2545_f491_u32;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as usize % n
        };
        let mut pasted = 0usize;
        for _round in 0..40 {
            let mut doc = Document::open(&src);
            let p = TextPath::top(0);
            let mut undo: Vec<Document> = Vec::new();
            for _step in 0..12 {
                let f = doc.flat(&p).unwrap();
                let bounds: Vec<usize> = f.text.char_indices().map(|(i, _)| i).chain([f.text.len()]).collect();
                let at = bounds[next(bounds.len())];
                undo.push(doc.clone());
                match next(4) {
                    0 => {
                        doc.insert_text(&Caret { path: p.clone(), at }, pieces[next(pieces.len())]);
                    }
                    1 => {
                        pasted += 1;
                        doc.paste(&Caret { path: p.clone(), at }, &paste_pieces[next(paste_pieces.len())]);
                    }
                    2 if f.text.len() > at => {
                        let to = bounds[(bounds.iter().position(|&b| b == at).unwrap() + 1 + next(2)).min(bounds.len() - 1)];
                        doc.delete_range(&p, at, to);
                    }
                    _ => {
                        undo.pop();
                        if let Some(prev) = undo.pop() {
                            doc = prev;
                        }
                    }
                }
                let f = doc.flat(&p).unwrap();
                if f.text.is_empty() {
                    break;
                }
                let reread = Document::open(&doc.save());
                assert_eq!(reread.flat(&p).unwrap().to_inlines(), f.to_inlines(), "{:?}", doc.save());
            }
        }
        assert!(pasted > 0);
    }

    #[test]
    fn enter_splits_a_paragraph_and_keeps_formulas() {
        let mut doc = Document::open("before $a$ after\n");
        let f = doc.flat(&doc.text_paths()[0]).unwrap();
        let at = f.text.find(" after").unwrap();
        let c = doc.enter(&caret(&doc, 0, at));
        assert_eq!(c.path, TextPath::top(1));
        assert_eq!(doc.save(), "before $a$\n\n after\n");
    }

    #[test]
    fn enter_in_a_list_item_adds_an_item_and_numbers_continue() {
        let mut doc = Document::open("1. one\n2. two\n");
        let c = doc.enter(&caret(&doc, 0, 3));
        assert_eq!(c.path.steps, vec![Step::List(1, 0)]);
        let c = doc.insert_text(&c, "new");
        assert_eq!(c.at, 3);
        assert_eq!(doc.save(), "1. one\n2. new\n3. two\n");
    }

    #[test]
    fn enter_keeps_a_task_box_unchecked() {
        let mut doc = Document::open("- [x] done\n");
        doc.enter(&caret(&doc, 0, 4));
        assert_eq!(doc.save(), "- [x] done\n- [ ] \n");
    }

    #[test]
    fn enter_before_a_finished_task_adds_an_unticked_task_above_it() {
        let mut doc = Document::open("- [x] done\n");
        let c = doc.enter(&caret(&doc, 0, 0));
        assert_eq!(c.path.steps, vec![Step::List(1, 0)]);
        assert_eq!(c.at, 0);
        assert_eq!(doc.save(), "- [ ] \n- [x] done\n");
        // In the middle the text keeps its tick and the new item is unticked.
        let mut doc = Document::open("- [x] done\n");
        doc.enter(&caret(&doc, 0, 2));
        assert_eq!(doc.save(), "- [x] do\n- [ ] ne\n");
    }

    #[test]
    fn enter_on_an_empty_item_leaves_the_list() {
        let mut doc = Document::open("- a\n- b\n");
        let c = doc.enter(&caret(&doc, 1, 1));
        let c = doc.enter(&c);
        assert!(c.path.steps.is_empty());
        let c = doc.insert_text(&c, "para");
        assert_eq!(c.at, 4);
        assert_eq!(doc.save(), "- a\n- b\n\npara\n");
    }

    #[test]
    fn backspace_at_task_text_keeps_the_box_and_removes_its_space() {
        let src = "- [x] checked\n- [ ] next item\n";
        let mut doc = Document::open(src);
        assert_eq!(doc.save(), src);
        let here = caret(&doc, 0, 0);
        assert_eq!(doc.join_backward(&here), Some(here.clone()));
        assert_eq!(doc.flat(&here.path).unwrap().text, "checked");
        let saved = doc.save();
        assert_eq!(saved, "- [x]checked\n- [ ] next item\n");
        assert_eq!(Document::open(&saved).save(), saved);
    }

    #[test]
    fn backspace_at_an_item_start_joins_it_to_the_previous_item() {
        let mut doc = Document::open("- a $x$\n- b\n");
        // First the item joins the one before it, as its second paragraph…
        let c = doc.join_backward(&caret(&doc, 1, 0)).unwrap();
        assert_eq!(c.path.steps, vec![Step::List(0, 1)]);
        // …then the text joins.
        let c = doc.join_backward(&c).unwrap();
        assert_eq!(c.path.steps, vec![Step::List(0, 0)]);
        assert_eq!(doc.save(), "- a $x$b\n");
    }

    #[test]
    fn enter_then_backspaces_at_a_first_item_give_the_list_back() {
        let src = "intro\n\n1.  wide\n2.  second\n";
        let mut doc = Document::open(src);
        let c = doc.enter(&caret(&doc, 1, 0));
        let c = doc.join_backward(&c).unwrap();
        let c = doc.join_backward(&c).unwrap();
        assert_eq!(c.path.steps, vec![Step::List(0, 0)]);
        assert_eq!(doc.save(), src);
    }

    #[test]
    fn backspace_on_a_first_item_keeps_the_numbering_of_the_rest() {
        let mut doc = Document::open("3.  a\n4.  b\n");
        let c = doc.join_backward(&caret(&doc, 0, 0)).unwrap();
        assert!(c.path.steps.is_empty());
        // The rest keeps the list's start number and is written anew, as
        // the Electron editor does.
        assert_eq!(doc.save(), "a\n\n3. b\n");
    }

    #[test]
    fn backspace_on_a_numbered_list_after_bullets_joins_the_bullets() {
        // Electron: the second list's items move into the first, as bullets.
        let mut doc = Document::open("- a\n\n3) b\n4) c\n");
        doc.join_backward(&caret(&doc, 1, 0)).unwrap();
        assert_eq!(doc.save(), "- a\n- b\n- c\n");
    }

    #[test]
    fn backspace_after_a_list_makes_the_paragraph_its_last_item() {
        let mut doc = Document::open("- a\n\nb\n");
        let c = doc.join_backward(&caret(&doc, 1, 0)).unwrap();
        assert_eq!(c.path.steps, vec![Step::List(1, 0)]);
        assert_eq!(doc.save(), "- a\n- b\n");
    }

    #[test]
    fn backspace_after_a_table_does_not_reach_past_it() {
        let src = "a\n\n| x |\n|---|\n| 1 |\n\nb\n";
        let mut doc = Document::open(src);
        assert!(doc.join_backward(&caret(&doc, 1, 0)).is_none());
        assert_eq!(doc.save(), src);
    }

    fn at(block: usize, at: usize) -> Caret {
        Caret { path: TextPath::top(block), at }
    }

    #[test]
    fn an_empty_paragraph_beside_a_formula_goes_first() {
        // Review items 1a, 1b: the empty paragraph goes and the formula is
        // selected; the formula itself stays.
        let src = "A\n\n$$\nx\n$$\n\nB\n";
        let mut doc = Document::open(src);
        doc.insert_paragraph_beside_block(&TextPath::top(1), true);
        assert_eq!(doc.delete_at_boundary(&at(2, 0), false), Some((Landing::Node(TextPath::top(1)), true)));
        assert_eq!(doc.save(), src);
        let c = doc.enter(&at(0, 1));
        assert_eq!(doc.delete_at_boundary(&c, true), Some((Landing::Node(TextPath::top(1)), true)));
        assert_eq!(doc.save(), src);
        // Beside text, the formula (an atom) goes.
        assert_eq!(doc.delete_at_boundary(&at(0, 1), true), Some((Landing::Caret(at(0, 1)), true)));
        assert_eq!(doc.save(), "A\n\nB\n");
    }

    #[test]
    fn delete_before_code_selects_it_and_never_reaches_past_it() {
        // Review item 2: the list after the fence stays a list, and the
        // second press deletes the code with the caret on a real place.
        let src = "abcd\n\n```\nx\n```\n\n- z\n";
        let mut doc = Document::open(src);
        assert_eq!(doc.delete_at_boundary(&at(0, 4), true), Some((Landing::Node(TextPath::top(1)), false)));
        assert_eq!(doc.save(), src);
        let Landing::Caret(c) = doc.delete_node(&TextPath::top(1)).unwrap() else {
            panic!("expected caret after deleting code before list");
        };
        assert_eq!(c, Caret { path: TextPath { block: 1, steps: vec![Step::List(0, 0)], cell: None }, at: 0 });
        assert_eq!(doc.save(), "abcd\n\n- z\n");
        let c = doc.join_backward(&c).unwrap();
        assert!(doc.flat(&c.path).unwrap().text.len() >= c.at);
    }

    #[test]
    fn backspace_after_code_selects_it_or_enters_it_from_an_empty_paragraph() {
        // Review items 8a, 8b.
        let src = "before\n\n```\nx\n```\n\nafter\n";
        let mut doc = Document::open(src);
        assert_eq!(doc.delete_at_boundary(&at(2, 0), false), Some((Landing::Node(TextPath::top(1)), false)));
        assert_eq!(doc.save(), src);
        doc.insert_paragraph_beside_block(&TextPath::top(1), true);
        assert_eq!(doc.delete_at_boundary(&at(2, 0), false), Some((Landing::Caret(at(1, 1)), true)));
        assert_eq!(doc.save(), src);
    }

    #[test]
    fn delete_before_a_table_code_or_fold_selects_it() {
        // Review item 18.
        for mid in ["| H |\n| --- |\n| x |\n", "```\nx\n```\n", "<details>\n<summary>S</summary>\n\nx\n\n</details>\n"] {
            let src = format!("a\n\n{mid}\nb\n");
            let mut doc = Document::open(&src);
            assert_eq!(doc.delete_at_boundary(&at(0, 1), true), Some((Landing::Node(TextPath::top(1)), false)), "{mid}");
            if !mid.starts_with('<') {
                assert_eq!(doc.delete_at_boundary(&at(2, 0), false), Some((Landing::Node(TextPath::top(1)), false)), "{mid}");
            }
            assert_eq!(doc.save(), src);
            doc.delete_node(&TextPath::top(1)).unwrap();
            assert_eq!(doc.save(), "a\n\nb\n", "{mid}");
        }
    }

    #[test]
    fn backspace_joins_paragraphs() {
        let mut doc = Document::open("one\n\ntwo\n");
        let c = doc.join_backward(&caret(&doc, 1, 0)).unwrap();
        assert_eq!(c.at, 3);
        assert_eq!(doc.save(), "onetwo\n");
    }

    #[test]
    fn shift_tab_and_paste_keep_the_task_box() {
        // Review item 5: the box stays, as `[x]` text outside a list.
        let mut doc = Document::open("- [x] done\n");
        let c = doc.outdent(&caret(&doc, 0, 2)).unwrap();
        assert_eq!((doc.flat(&c.path).unwrap().text.as_str(), c.at), ("[x] done", 6));
        let mut doc = Document::open("- a\n");
        doc.paste(&caret(&doc, 0, 1), "- [x] done");
        assert_eq!(doc.flat(&doc.text_paths()[0]).unwrap().text, "a[x] done");
    }

    #[test]
    fn tab_and_shift_tab_nest_and_unnest() {
        let mut doc = Document::open("- a\n- b\n");
        let c = doc.indent(&caret(&doc, 1, 0)).unwrap();
        assert_eq!(doc.save(), "- a\n  - b\n");
        let c = doc.outdent(&c).unwrap();
        assert_eq!(c.path.steps, vec![Step::List(1, 0)]);
        assert_eq!(doc.save(), "- a\n- b\n");
    }

    #[test]
    fn tab_and_shift_tab_move_every_selected_item() {
        // Review item 12: both items move, both ends follow.
        let mut doc = Document::open("- a\n- b\n- c\n");
        let (a, b) = doc.indent_range(&caret(&doc, 1, 0), &caret(&doc, 2, 1)).unwrap();
        assert_eq!(doc.save(), "- a\n  - b\n  - c\n");
        assert_eq!((doc.flat(&a.path).unwrap().text, doc.flat(&b.path).unwrap().text), ("b".into(), "c".into()));
        let (a, b) = doc.outdent_range(&a, &b).unwrap();
        assert_eq!(doc.save(), "- a\n- b\n- c\n");
        assert_eq!((a.path.steps, b.path.steps), (vec![Step::List(1, 0)], vec![Step::List(2, 0)]));
        // Out of a top-level list, from an item's second paragraph too.
        let mut doc = Document::open("- a\n- b\n\n  more\n- c\n");
        let (a, b) = doc.outdent_range(&caret(&doc, 2, 0), &caret(&doc, 1, 0)).unwrap();
        assert_eq!(doc.save(), "- a\n\nb\n\nmore\n\n- c\n");
        assert_eq!((a.path, b.path), (TextPath::top(2), TextPath::top(1)));
    }

    #[test]
    fn tab_nests_a_bullet_in_a_bullet_list_beside_a_numbered_one() {
        // Review item 13.
        let mut doc = Document::open("- parent\n  1. nested\n- sibling\n");
        let c = doc.indent(&caret(&doc, 2, 0)).unwrap();
        assert_eq!(doc.flat(&c.path).unwrap().text, "sibling");
        let saved = doc.save();
        assert!(saved.contains("1. nested") && saved.contains("- sibling") && !saved.contains("2."), "{saved}");
    }

    #[test]
    fn untouched_blocks_survive_structural_edits() {
        let src = include_str!("../tests/fixtures/quiet-traps.md");
        let mut doc = Document::open(src);
        let paths = doc.text_paths();
        let item = paths.iter().position(|p| p.steps.len() == 1 && doc.flat(p).unwrap().text.starts_with("第二项")).unwrap();
        let p = paths[item].clone();
        let c = doc.enter(&Caret { path: p, at: "第二项".len() });
        doc.insert_text(&c, "新加");
        let saved = doc.save();
        for keep in ["<a id=\"anchor-1\"></a>", "| $a|b$ | 管道 |", "3) 第三条", "1.  宽一点的编号", "$$\n\\int_0^1", "$\\alpha$中文紧贴公式$\\beta$"] {
            assert!(saved.contains(keep), "lost {keep:?} in\n{saved}");
        }
    }

    #[test]
    fn set_change_and_remove_link_on_selection_and_across_marks() {
        let mut doc = Document::open("hello **bold** *italic* `code` world\n");
        let p = doc.text_paths()[0].clone();
        let f = doc.flat(&p).unwrap();
        let from = f.text.find("bold").unwrap();
        let to = f.text.find(" world").unwrap();
        assert!(doc.set_link(&p, from, to, "https://example.com", ""));
        assert_eq!(doc.save(), "hello [**bold** *italic* `code`](https://example.com) world\n");

        // Change address while preserving existing title & inner marks.
        let mut titled = Document::open("See [**bold** text](https://old.example \"My Title\") end\n");
        let tp = titled.text_paths()[0].clone();
        let tf = titled.flat(&tp).unwrap();
        let inside = tf.text.find("text").unwrap();
        let (span, meta) = tf.link_span_at(inside).unwrap();
        assert_eq!(meta.dest, "https://old.example");
        assert_eq!(meta.title, "My Title");
        // Caret at exact end of link is outside.
        assert!(tf.link_span_at(span.end).is_none());
        let span = span.clone();
        let title = meta.title.clone();
        assert!(titled.set_link(&tp, span.start, span.end, "https://new.example/a b", &title));
        assert_eq!(
            titled.save(),
            "See [**bold** text](<https://new.example/a b> \"My Title\") end\n"
        );

        // Remove link keeps text and marks.
        let tf2 = titled.flat(&tp).unwrap();
        let (span2, _) = tf2.link_span_at(inside).unwrap();
        let span2 = span2.clone();
        assert!(titled.remove_link(&tp, span2.start, span2.end));
        assert_eq!(titled.save(), "See **bold** text end\n");
    }

    #[test]
    fn a_link_leaves_out_an_address_in_angle_brackets_and_takes_an_a_tag_in() {
        let mut doc = Document::open("see <https://x.org> and <a href=\"b.md\">that</a> now\n");
        let p = TextPath::top(0);
        let len = doc.flat(&p).unwrap().text.len();
        assert!(doc.set_link(&p, 0, len, "c.md", ""));
        let saved = doc.save();
        assert_eq!(saved, "[see ](c.md)<https://x.org>[ and <a href=\"b.md\">that</a> now](c.md)\n");
        let again = Document::open(&saved);
        assert_eq!(again.flat(&p).unwrap().text, doc.flat(&p).unwrap().text);
        assert_eq!(again.flat(&p).unwrap().link_ranges(), doc.flat(&p).unwrap().link_ranges());
        // Nothing to link in the address alone.
        let mut alone = Document::open("<https://x.org>\n");
        assert!(!alone.set_link(&p, 0, ATOM_LEN, "c.md", ""));
        assert_eq!(alone.save(), "<https://x.org>\n");
    }

    #[test]
    fn link_serializer_formats_spaces_parens_and_empty_href() {
        let mut doc = Document::open("plain text\n");
        let p = doc.text_paths()[0].clone();
        assert!(doc.set_link(&p, 0, 5, "my note.md", ""));
        assert_eq!(doc.save(), "[plain](<my note.md>) text\n");

        assert!(doc.set_link(&p, 0, 5, "https://en.wikipedia.org/wiki/Rust_(lang)", ""));
        assert_eq!(
            doc.save(),
            "[plain](<https://en.wikipedia.org/wiki/Rust_(lang)>) text\n"
        );

        assert!(doc.set_link(&p, 0, 5, "Note (2).md", ""));
        assert_eq!(doc.save(), "[plain](<Note (2).md>) text\n");
        let reopened = Document::open(&doc.save());
        assert_eq!(reopened.flat(&p).unwrap().link_ranges()[0].1.dest, "Note (2).md");

        assert!(doc.set_link(&p, 0, 5, "", ""));
        assert_eq!(doc.save(), "[plain](<>) text\n");
    }

    #[test]
    fn sibling_block_and_insert_paragraph_beside_block_work_across_containers() {
        let mut doc = Document::open("intro\n\n$$x^2$$\n\n> $$y$$\n");
        let m0 = TextPath::top(1);
        assert!(matches!(doc.sibling_block(&m0, false), Some((p, Block::Paragraph(_))) if p == TextPath::top(0)));
        assert!(matches!(doc.sibling_block(&m0, true), Some((p, Block::Quote(_))) if p == TextPath::top(2)));
        let qm = TextPath { block: 2, steps: vec![Step::Quote(0)], cell: None };
        assert!(doc.sibling_block(&qm, false).is_none());
        assert!(doc.sibling_block(&qm, true).is_none());

        let c = doc.insert_paragraph_beside_block(&qm, true);
        assert_eq!(c, Caret { path: TextPath { block: 2, steps: vec![Step::Quote(1)], cell: None }, at: 0 });
        doc.insert_text(&c, "after quote math");
        assert_eq!(doc.save(), "intro\n\n$$x^2$$\n\n> $$y$$\n>\n> after quote math\n");
    }

    #[test]
    fn a_paragraph_beside_a_nested_block_keeps_the_text_of_the_blocks_around_it() {
        for (source, steps, want) in [
            (
                "- _one_\n\n- two\n\n  ```\n  x\n  ```\n",
                vec![Step::List(1, 1)],
                "- _one_\n\n- two\n\n  ```\n  x\n  ```\n\n  new\n",
            ),
            ("> _one_\n>\n> ---\n", vec![Step::Quote(1)], "> _one_\n>\n> ---\n>\n> new\n"),
            (
                "<details>\n<summary>S</summary>\n\n_one_\n\n---\n\n</details>\n",
                vec![Step::Details(2)],
                "<details>\n<summary>S</summary>\n\n_one_\n\n---\n\nnew\n\n</details>\n",
            ),
        ] {
            let mut doc = Document::open(source);
            let c = doc.insert_paragraph_beside_block(&TextPath { steps, ..TextPath::top(0) }, true);
            doc.insert_text(&c, "new");
            assert_eq!(doc.save(), want);
        }
    }

    #[test]
    fn code_block_backspace_and_delete_respect_isolating_boundaries_and_empty_cleanup() {
        // Non-empty fenced and indented code never joins across its isolating boundaries.
        let src = "abcd\n\n```js\nx\n```\n\n**bold** [link](https://example.com)\n";
        let mut doc = Document::open(src);
        let code_p = TextPath::top(1);
        assert_eq!(doc.delete_at_boundary(&Caret { path: code_p.clone(), at: 0 }, false), None);
        assert_eq!(doc.delete_at_boundary(&Caret { path: code_p.clone(), at: 1 }, true), None);
        assert_eq!(doc.save(), src);

        // Adjacent fenced blocks also stay separate.
        let adj = "```\na\n```\n\n```\nb\n```\n";
        let mut doc = Document::open(adj);
        assert_eq!(doc.delete_at_boundary(&at(1, 0), false), None);
        assert_eq!(doc.save(), adj);

        // Empty code block removes only its own empty shell cleanly.
        let mut doc = Document::open("abcd\n\n```\nx\n```\n\nefgh\n");
        doc.delete_range(&code_p, 0, 1);
        assert_eq!(doc.delete_at_boundary(&Caret { path: code_p.clone(), at: 0 }, false), Some((Landing::Caret(at(0, 4)), true)));
        assert_eq!(doc.save(), "abcd\n\nefgh\n");

        // Empty indented code at block 0 turns into an empty paragraph instead of staying a code shell.
        let mut doc = Document::open("    x\n");
        doc.delete_range(&TextPath::top(0), 0, 1);
        assert_eq!(doc.delete_at_boundary(&at(0, 0), false), Some((Landing::Caret(at(0, 0)), true)));
        assert!(matches!(doc.blocks[0].block, Block::Paragraph(_)));
    }

    #[test]
    fn forward_delete_preserves_task_checkbox_and_lifts_leading_quote_atom() {
        // Codex 4: forward Delete from "- a" into "- [x] done" joins items while preserving "[x] ".
        let mut doc = Document::open("- a\n- [x] done\n");
        let a = Caret { path: TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None }, at: 1 };
        assert_eq!(doc.delete_at_boundary(&a, true), Some((Landing::Caret(a.clone()), true)));
        assert_eq!(doc.save(), "- a\n\n  \\[x\\] done\n");
        let second = TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None };
        assert_eq!(doc.flat(&second).unwrap().text, "[x] done");
        assert_eq!(doc.delete_at_boundary(&a, true), Some((Landing::Caret(a.clone()), true)));
        assert_eq!(doc.flat(&a.path).unwrap().text, "a[x] done");
        assert_eq!(doc.save(), "- a[x] done\n");

        // Codex 19: forward Delete after A before "> ---" lifts the rule out of the quote.
        let mut doc = Document::open("A\n\n> ---\n");
        assert_eq!(doc.delete_at_boundary(&at(0, 1), true), Some((Landing::Caret(at(0, 1)), true)));
        assert_eq!(doc.save(), "A\n\n---\n");
    }

    #[test]
    fn empty_open_math_footnote_and_frontmatter_delete_cleanly() {
        let mut doc = Document::open("a\n\n$$\nx\n$$\n\nb\n");
        doc.delete_range(&TextPath::top(1), 0, 1);
        assert_eq!(doc.delete_at_boundary(&at(1, 0), false), Some((Landing::Caret(at(0, 1)), true)));
        assert_eq!(doc.save(), "a\n\nb\n");

        let mut doc = Document::open("a\n\n[^n]: note\n\nb\n");
        doc.set_open_footnote_def(Some(1));
        let flen = doc.flat(&TextPath::top(1)).unwrap().text.len();
        doc.delete_range(&TextPath::top(1), 0, flen);
        assert_eq!(doc.delete_at_boundary(&at(1, 0), true), Some((Landing::Caret(at(1, 0)), true)));
        assert_eq!(doc.save(), "a\n\nb\n");

        let mut doc = Document::open("---\na: 1\n---\n\nb\n");
        let ylen = doc.flat(&TextPath::top(0)).unwrap().text.len();
        doc.delete_range(&TextPath::top(0), 0, ylen);
        assert_eq!(doc.delete_at_boundary(&at(0, 0), true), Some((Landing::Caret(at(0, 0)), true)));
        assert_eq!(doc.save(), "b\n");
    }

    #[test]
    fn details_summary_delete_handles_empty_shell_and_body_join() {
        // Empty <details><summary></summary></details> shell is removed on Backspace.
        let mut doc = Document::open("a\n\n<details>\n<summary>S</summary>\n\n</details>\n\nb\n");
        let sum = TextPath { block: 1, steps: vec![Step::Details(0)], cell: None };
        doc.delete_range(&sum, 0, 1);
        assert_eq!(doc.delete_at_boundary(&Caret { path: sum.clone(), at: 0 }, false), Some((Landing::Caret(at(0, 1)), true)));
        assert_eq!(doc.save(), "a\n\nb\n");

        // Summary with body selects previous block on Backspace, and does not merge across the fold edge on Delete.
        let mut doc = Document::open("a\n\n<details>\n<summary>S</summary>\n\nbody\n\n</details>\n");
        assert_eq!(doc.delete_at_boundary(&Caret { path: sum.clone(), at: 0 }, false), Some((Landing::Node(TextPath::top(0)), false)));
        assert_eq!(doc.delete_at_boundary(&Caret { path: sum.clone(), at: 1 }, true), None);
        assert_eq!(doc.save(), "a\n\n<details>\n<summary>S</summary>\n\nbody\n\n</details>\n");
    }

    #[test]
    fn join_maybe_clear_deletes_empty_paragraph_before_heading() {
        let mut doc = Document::open("keep\n\n## Title\n");
        doc.enter(&at(0, 4));
        let empty = TextPath::top(1);
        assert!(doc.flat(&empty).unwrap().text.is_empty());
        assert_eq!(doc.delete_at_boundary(&at(2, 0), false), Some((Landing::Caret(at(1, 0)), true)));
        assert!(matches!(doc.blocks[1].block, Block::Heading { level: 2, .. }));
        assert_eq!(doc.save(), "keep\n\n## Title\n");
    }

    #[test]
    fn reclassify_raw_block_converts_broken_footnote_and_keeps_valid_origin() {
        let mut doc = Document::open("Text[^n].\n\n[^n]: note\n");
        let p = TextPath::top(1);
        doc.set_open_raw_block(Some(p.clone()));
        let c = doc.delete_range(&p, 0, 1);
        assert_eq!(doc.flat(&p).unwrap().text, "^n]: note");
        // Closing while syntax is broken turns it into an editable paragraph.
        doc.set_open_raw_block(None);
        assert_eq!(doc.reclassify_raw_block(&p), Some((1, 2, 0)));
        assert!(matches!(doc.blocks[1].block, Block::Paragraph(_)));
        assert_eq!(doc.flat(&p).unwrap().text, "^n]: note");
        doc.insert_text(&c, "[");
        assert!(doc.flat(&p).unwrap().text.starts_with("[^n]: note"));

        // Repairing `[` before closing keeps the footnote definition intact byte-for-byte.
        let mut doc = Document::open("Text[^n].\n\n[^n]: note\n");
        doc.set_open_raw_block(Some(p.clone()));
        let c = doc.delete_range(&p, 0, 1);
        doc.insert_text(&c, "[");
        doc.set_open_raw_block(None);
        assert_eq!(doc.reclassify_raw_block(&p), None);
        assert!(doc.is_footnote_def(&p));
        assert_eq!(doc.save(), "Text[^n].\n\n[^n]: note\n");
    }

    #[test]
    fn first_text_path_matches_first_of_text_paths() {
        for src in [
            "",
            "---\na: 1\n---\n\n```rust\nfn f() {}\n```\n",
            "---\na: 1\n---\n\n> - nested\n\npara\n",
            "# Head\n\nbody\n",
        ] {
            let doc = Document::open(src);
            assert_eq!(doc.first_text_path(), doc.text_paths().into_iter().next(), "for {src:?}");
        }
    }

    #[test]
    fn html_image_lines_are_editable_and_preserve_alignment() {
        let src = "<img src=\"a.png\" width=\"60%\">\n\n<p align=\"right\"><img src=\"b.png\" alt=\"B\" width=\"40%\"></p>\n";
        let mut doc = Document::open(src);
        assert_eq!(doc.save(), src);
        let paths = doc.text_paths();
        assert_eq!(paths, vec![TextPath::top(0), TextPath::top(1)]);
        assert!(doc.is_html_image_line(&paths[0]));
        assert!(doc.is_html_image_line(&paths[1]));

        // Enter after an aligned image adds a paragraph below while keeping the aligned image intact.
        let end = doc.flat(&paths[1]).unwrap().text.len();
        let next = doc.enter(&Caret { path: paths[1].clone(), at: end });
        assert_eq!(next, Caret { path: TextPath::top(2), at: 0 });
        doc.insert_text(&next, "caption");
        assert_eq!(
            doc.save(),
            "<img src=\"a.png\" width=\"60%\">\n\n<p align=\"right\"><img src=\"b.png\" alt=\"B\" width=\"40%\"></p>\n\ncaption\n"
        );
    }

    #[test]
    fn raw_html_block_opens_edits_and_reclassifies() {
        let mut doc = Document::open("Before\n\n<div>one</div>\n\nAfter\n");
        let p = TextPath::top(1);
        assert!(doc.is_raw_html_block(&p));
        assert!(doc.is_local_raw_block(&p));
        assert!(doc.is_raw_html_atom(&p));

        let nested = Document::open("> A\n>\n> <div>keep</div>\n>\n> B\n");
        let np = TextPath { block: 0, steps: vec![Step::Quote(1)], cell: None };
        assert!(nested.is_raw_html_atom(&np));
        assert!(!nested.is_raw_html_block(&np));
        assert!(doc.flat(&p).is_none());

        doc.set_open_raw_block(Some(p.clone()));
        assert!(doc.is_open_raw_block(&p));
        assert_eq!(doc.flat(&p).unwrap().text, "<div>one</div>");
        doc.insert_text(&Caret { path: p.clone(), at: 5 }, "new ");
        doc.set_open_raw_block(None);
        assert_eq!(doc.reclassify_raw_block(&p), None);
        assert_eq!(doc.save(), "Before\n\n<div>new one</div>\n\nAfter\n");

        // Replacing HTML tags with plain text reclassifies into a paragraph.
        doc.set_open_raw_block(Some(p.clone()));
        let len = doc.flat(&p).unwrap().text.len();
        doc.delete_range(&p, 0, len);
        doc.insert_text(&Caret { path: p.clone(), at: 0 }, "Plain text");
        doc.set_open_raw_block(None);
        assert_eq!(doc.reclassify_raw_block(&p), Some((1, 2, 0)));
        assert!(matches!(doc.blocks[1].block, Block::Paragraph(_)));
        assert_eq!(doc.save(), "Before\n\nPlain text\n\nAfter\n");
    }

    #[test]
    fn delete_node_lands_on_adjacent_atoms_and_columns_select_backward() {
        // C01a: deleting $$ after --- lands on --- as a Node, not back on A.
        let mut doc = Document::open("A\n\n---\n\n$$\nx\n$$\n");
        assert_eq!(doc.delete_node(&TextPath::top(2)), Some(Landing::Node(TextPath::top(1))));
        assert_eq!(doc.save(), "A\n\n---\n");

        // C01b: deleting $$ before --- lands on --- as a Node, not forward on B.
        let mut doc = Document::open("A\n\n$$\nx\n$$\n\n---\n\nB\n");
        assert_eq!(doc.delete_node(&TextPath::top(1)), Some(Landing::Node(TextPath::top(1))));
        assert_eq!(doc.save(), "A\n\n---\n\nB\n");

        // C03a/C03b: bare atom pairs keep surviving atom selectable as Node, then clear to empty paragraph.
        let mut doc = Document::open("[^1]: fn\n\n---\n");
        assert_eq!(doc.delete_node(&TextPath::top(1)), Some(Landing::Node(TextPath::top(0))));
        assert_eq!(doc.delete_node(&TextPath::top(0)), Some(Landing::Caret(at(0, 0))));
        assert_eq!(doc.save(), "\n");

        // Codex 8: Columns boundary selects Columns both forward and backward without deleting columns.
        let col_note = "A\n\n<div class=\"columns\">\n<div class=\"column\">\n\nleft\n\n</div>\n<div class=\"column\">\n\nright\n\n</div>\n</div>\n\nB\n";
        let mut doc = Document::open(col_note);
        assert_eq!(doc.delete_at_boundary(&at(0, 1), true), Some((Landing::Node(TextPath::top(1)), false)));
        assert_eq!(doc.delete_at_boundary(&at(2, 0), false), Some((Landing::Node(TextPath::top(1)), false)));
        assert_eq!(doc.save(), col_note);

        // Finding 5: Deleting formula that empties an inner quote lands on the surviving rule in the outer quote.
        let mut doc = Document::open("A\n\n> ---\n>\n> > $$\n> > x\n> > $$\n");
        let math_in_inner = TextPath { block: 1, steps: vec![Step::Quote(1), Step::Quote(0)], cell: None };
        let rule_in_outer = TextPath { block: 1, steps: vec![Step::Quote(0)], cell: None };
        assert_eq!(doc.delete_node(&math_in_inner), Some(Landing::Node(rule_in_outer.clone())));
        assert_eq!(doc.delete_node(&rule_in_outer), Some(Landing::Caret(at(0, 1))));
        assert_eq!(doc.save(), "A\n");
    }

    #[test]
    fn set_flat_on_html_image_line_keeps_its_block_id() {
        let mut doc = Document::open("<p align=\"center\"><img src=\"a.png\" alt=\"A\"></p>\n");
        let p = TextPath::top(0);
        let before_id = doc.node(&p).and_then(Block::id);
        assert!(before_id.is_some());
        let mut flat = doc.flat(&p).unwrap();
        let at = flat.text.len();
        flat.splice(at, at, &Flat::object_piece(Inline::Raw { source: "![B](b.png)".into() }, None, Vec::new()));
        doc.set_flat(&p, &flat);
        assert_eq!(doc.node(&p).and_then(Block::id), before_id);
        assert_eq!(doc.duplicate_block_id(), None);
    }
}
