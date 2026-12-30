//! Heading anchors (`#some-heading`). [`HeadingTable`] builds the single
//! table of a note's headings (document path, full source range and lines,
//! level, canonical anchor, legacy forms and display text) and resolves links
//! against it in one fixed order. Port of Electron `desktop/slug.mjs`, whose
//! anchors are the ones already written in notes.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

use crate::doc::Document;
use crate::edit::{Step, TextPath};
use crate::model::{Block, Inline};

/// `desktop/slug.mjs::headingSlug`: JS `toLowerCase()` (a final `Σ` becomes
/// `ς`), keep only letters (`\p{L}`), numbers (`\p{N}`), JS whitespace, `_` and
/// `-`, trim, turn whitespace runs into `-`; `"section"` when nothing is left.
/// Combining marks (Indic vowel signs, Arabic harakat), emoji and punctuation
/// are dropped, as in JS.
pub fn heading_slug(text: &str) -> String {
    let lower = text.to_lowercase();
    let mut slug = String::with_capacity(lower.len());
    let mut gap = false;
    for c in lower.chars() {
        if is_js_space(c) {
            gap = !slug.is_empty();
        } else if c == '_' || c == '-' || is_letter_or_number(c) {
            if gap {
                slug.push('-');
                gap = false;
            }
            slug.push(c);
        }
    }
    if slug.is_empty() { "section".to_string() } else { slug }
}

/// `desktop/slug.mjs::createSlugger`: repeats get `-1`, `-2`... in document
/// order, skipping any slug already given out (`A`, `A-1`, `A` give `a`,
/// `a-1`, `a-2`).
#[derive(Debug, Clone, Default)]
struct Slugger {
    /// Each slug given out, with the last number tried after it.
    seen: HashMap<String, usize>,
}

impl Slugger {
    /// The slug of the next heading, whose text is `text`.
    fn next(&mut self, text: &str) -> String {
        self.next_repeat(text).0
    }

    /// [`Slugger::next`], and whether the heading repeated an earlier slug
    /// (so it got a number).
    fn next_repeat(&mut self, text: &str) -> (String, bool) {
        self.number(heading_slug(text))
    }

    /// Numbers `base`, a slug made some other way ([`legacy_heading_slug`]),
    /// as [`Slugger::next_repeat`] numbers a heading's.
    fn number(&mut self, base: String) -> (String, bool) {
        let mut slug = base.clone();
        let repeat = self.seen.contains_key(&slug);
        if repeat {
            let mut n = self.seen.get(&base).copied().unwrap_or(0);
            loop {
                n += 1;
                slug = format!("{base}-{n}");
                if !self.seen.contains_key(&slug) {
                    break;
                }
            }
            self.seen.insert(base, n);
        }
        self.seen.insert(slug.clone(), 0);
        (slug, repeat)
    }
}

/// A heading's text as its anchor is made from it: text, code and formula
/// source, links as their text, line breaks as spaces; images, footnote
/// references and inline HTML tags left out. Uncollapsed: [`heading_slug`]
/// decides what counts as whitespace (JS `\s`).
pub fn heading_text(inlines: &[Inline]) -> String {
    fn push(inlines: &[Inline], out: &mut String) {
        for i in inlines {
            match i {
                Inline::Text { text, .. } | Inline::Code { text, .. } => out.push_str(text),
                Inline::Math { tex, .. } => out.push_str(tex),
                Inline::Link { children, .. } | Inline::Html { children, .. } => push(children, out),
                Inline::Raw { .. } => {}
                Inline::SoftBreak | Inline::HardBreak => out.push(' '),
            }
        }
    }
    let mut out = String::new();
    push(inlines, &mut out);
    out
}

/// The anchor Marklore's own copies gave a heading before they followed
/// Electron's pattern: Rust's `char` classes, lowercased a character at a
/// time. It differs from [`heading_slug`] where those classes differ from
/// JS `\p{L}\p{N}\s`: U+FEFF dropped rather than a word break, U+0085 a word
/// break, combining marks and circled letters kept, a final capital sigma
/// `σ`. Link resolution still accepts it, so links saved then still land.
pub fn legacy_heading_slug(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() || c.is_whitespace() || c == '_' || c == '-' {
            cleaned.push(c);
        }
    }
    let slug = cleaned.split_whitespace().collect::<Vec<_>>().join("-");
    if slug.is_empty() { "section".to_string() } else { slug }
}

/// Visits `block` and every nested block inside it in document order, each
/// container before what it holds: quote children, list item blocks, a
/// `<details>` fold's summary line and body (`in_fold`), columns' blocks.
/// Stops at the first `Some`.
pub fn walk_block<B>(
    block: &Block,
    block_ix: usize,
    mut f: impl FnMut(&TextPath, &Block, bool) -> Option<B>,
) -> Option<B> {
    /// A container being walked, and the child that comes next. They are kept
    /// in a list, not on the call stack: a note may nest lists hundreds deep.
    struct Open<'a> {
        block: &'a Block,
        in_fold: bool,
        at: (usize, usize),
    }
    impl<'a> Open<'a> {
        fn next_child(&mut self) -> Option<(Step, &'a Block, bool)> {
            loop {
                let (i, c) = self.at;
                let (step, child, in_fold) = match self.block {
                    Block::Quote(children) => {
                        self.at.0 += 1;
                        return Some((Step::Quote(i), children.get(i)?, self.in_fold));
                    }
                    Block::Details { children, .. } => {
                        self.at.0 += 1;
                        return Some((Step::Details(i), children.get(i)?, true));
                    }
                    Block::List { items, .. } => (Step::List(i, c), items.get(i)?.blocks.get(c), self.in_fold),
                    Block::Columns(cols) => (Step::Column(i, c), cols.get(i)?.blocks.get(c), self.in_fold),
                    _ => return None,
                };
                if let Some(child) = child {
                    self.at.1 += 1;
                    return Some((step, child, in_fold));
                }
                self.at = (i + 1, 0);
            }
        }
    }
    let mut path = TextPath::top(block_ix);
    if let Some(found) = f(&path, block, false) {
        return Some(found);
    }
    let mut open = vec![Open { block, in_fold: false, at: (0, 0) }];
    while let Some(last) = open.last_mut() {
        if let Some((step, child, in_fold)) = last.next_child() {
            path.steps.push(step);
            if let Some(found) = f(&path, child, in_fold) {
                return Some(found);
            }
            open.push(Open { block: child, in_fold, at: (0, 0) });
        } else {
            open.pop();
            path.steps.pop();
        }
    }
    None
}

/// Visits every block of `doc` in document order, each container before what
/// it holds: quote children, list item blocks, a `<details>` fold's summary
/// line and body (`in_fold`), columns' blocks. Stops at the first `Some`.
pub fn walk_blocks<B>(doc: &Document, mut f: impl FnMut(&TextPath, &Block, bool) -> Option<B>) -> Option<B> {
    doc.blocks.iter().enumerate().find_map(|(ix, entry)| walk_block(&entry.block, ix, &mut f))
}

/// Visits every heading inside `block` in [`walk_block`] order. Stops at the first `Some`.
pub fn for_each_heading_in_block<B>(
    block: &Block,
    block_ix: usize,
    mut f: impl FnMut(&TextPath, u8, &[Inline], bool) -> Option<B>,
) -> Option<B> {
    walk_block(block, block_ix, |path, b, in_fold| match b {
        Block::Heading { level, content } => f(path, *level, content, in_fold),
        _ => None,
    })
}

/// Visits the headings of `doc` in the order their repeats are numbered
/// (`-1`, `-2`): every heading [`walk_blocks`] reaches, in quotes, lists,
/// folds and columns too, as Electron numbers every heading it renders.
/// `f` gets the path, level, content and whether the heading is in a fold.
/// Stops at the first `Some`.
pub fn for_each_heading<B>(
    doc: &Document,
    mut f: impl FnMut(&TextPath, u8, &[Inline], bool) -> Option<B>,
) -> Option<B> {
    doc.blocks.iter().enumerate().find_map(|(ix, entry)| for_each_heading_in_block(&entry.block, ix, &mut f))
}

/// One heading of a document with its document path, full source range and
/// 1-based line span, level, canonical anchor id, duplicate flag, and
/// display text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadingInfo {
    pub path: TextPath,
    pub range: Range<usize>,
    pub line: u32,
    pub end_line: u32,
    pub level: u8,
    pub in_fold: bool,
    pub id: String,
    pub duplicate: bool,
    pub display: String,
}

/// Statistics recorded when building legacy heading names from a live `Document`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LegacyBuildStats {
    pub reparsed_blocks: usize,
}

/// Single table of all headings in a note, shared by outline, copy-link,
/// export, link index, rename, and the editor window.
#[derive(Debug, Clone, Default)]
pub struct HeadingTable {
    headings: Vec<HeadingInfo>,
    exact: HashMap<String, usize>,
    legacy: OnceLock<HashMap<String, Option<usize>>>,
}

fn block_has_heading(block: &Block) -> bool {
    match block {
        Block::Heading { .. } => true,
        Block::Quote(children) | Block::Details { children, .. } => {
            children.iter().any(block_has_heading)
        }
        Block::List { items, .. } => {
            items.iter().any(|it| it.blocks.iter().any(block_has_heading))
        }
        Block::Columns(cols) => cols.iter().any(|c| c.blocks.iter().any(block_has_heading)),
        _ => false,
    }
}

/// A heading's inline content as the outline draws it: links as their text,
/// images (Markdown inline, reference, and HTML `<img>`) as their alt text,
/// inline HTML left out.
pub fn heading_display_inlines(inlines: &[Inline]) -> Vec<Inline> {
    fn push(inlines: &[Inline], out: &mut Vec<Inline>) {
        for i in inlines {
            match i {
                Inline::Link { children, .. } | Inline::Html { children, .. } => {
                    push(children, out);
                }
                Inline::Raw { source } => {
                    if let Some(spec) = crate::images::parse_inline_image(source) {
                        out.push(Inline::Text {
                            text: spec.alt,
                            marks: crate::model::Marks::default(),
                        });
                    } else if !source.trim_start().starts_with('<') {
                        out.push(Inline::Text {
                            text: source.clone(),
                            marks: crate::model::Marks::default(),
                        });
                    }
                }
                other => out.push(other.clone()),
            }
        }
    }
    let mut out = Vec::new();
    push(inlines, &mut out);
    out
}

pub fn heading_display_text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for i in heading_display_inlines(inlines) {
        match i {
            Inline::Text { text, .. } | Inline::Code { text, .. } => out.push_str(&text),
            Inline::Math { tex, .. } => {
                out.push('$');
                out.push_str(&tex);
                out.push('$');
            }
            Inline::SoftBreak | Inline::HardBreak => out.push(' '),
            _ => {}
        }
    }
    crate::index_list::collapse_whitespace(&out)
}

/// [`heading_text`] with each picture read as its description.
pub(crate) fn heading_text_with_image_alt(inlines: &[Inline]) -> String {
    heading_text_with_alt_of(inlines, |_| true)
}

/// [`heading_text`] with the pictures `takes` accepts read as descriptions.
fn heading_text_with_alt_of(inlines: &[Inline], takes: fn(&str) -> bool) -> String {
    fn push(inlines: &[Inline], takes: fn(&str) -> bool, out: &mut String) {
        for i in inlines {
            match i {
                Inline::Text { text, .. } | Inline::Code { text, .. } => out.push_str(text),
                Inline::Math { tex, .. } => out.push_str(tex),
                Inline::Link { children, .. } | Inline::Html { children, .. } => push(children, takes, out),
                Inline::Raw { source } => {
                    if takes(source)
                        && let Some(spec) = crate::images::parse_inline_image(source)
                    {
                        out.push_str(&spec.alt);
                    }
                }
                Inline::SoftBreak | Inline::HardBreak => out.push(' '),
            }
        }
    }
    let mut out = String::new();
    push(inlines, takes, &mut out);
    out
}

fn build_canonical(
    doc: &Document,
) -> (Vec<HeadingInfo>, HashMap<String, usize>) {
    let mut slugger = Slugger::default();
    let mut headings = Vec::new();
    let mut exact = HashMap::new();
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
        for_each_heading(doc, |path, level, content, in_fold| {
            let (id, duplicate) = slugger.next_repeat(&heading_text(content));
            let display = heading_display_text(content);
            let idx = headings.len();
            exact.entry(id.clone()).or_insert(idx);
            headings.push(HeadingInfo {
                path: path.clone(),
                range: 0..0,
                line: 0,
                end_line: 0,
                level,
                in_fold,
                id,
                duplicate,
                display,
            });
            None::<()>
        });
    });
    (headings, exact)
}

/// Each block's bytes in `src`, the text `doc` was opened from.
pub(crate) fn opened_ranges(doc: &Document, src: &str) -> Vec<Range<usize>> {
    let slots = doc.slots();
    let untouched = doc.editable()
        && slots.len() == doc.blocks.len()
        && doc.blocks.iter().zip(slots).enumerate().all(|(ix, (entry, slot))| {
            entry.origin == Some(ix) && slot.node == entry.block && slot.span.end <= src.len()
        });
    if untouched {
        slots.iter().map(|s| s.span.clone()).collect()
    } else {
        crate::srcmap::block_source_ranges(doc, src)
    }
}

/// Fills in where each heading stands in `src`, whose blocks take `ranges`.
/// Returns how many blocks were parsed again for it.
fn locate_headings(
    doc: &Document,
    src: &str,
    ranges: &[Range<usize>],
    headings: &mut [HeadingInfo],
) -> usize {
    if headings.is_empty() {
        return 0;
    }
    let line_starts = crate::places::LineStarts::of(src);
    let mut reparsed_blocks = 0usize;
    let mut head_ix = 0usize;
    for (ix, (entry, block_range)) in doc.blocks.iter().zip(ranges).enumerate() {
        if !block_has_heading(&entry.block) {
            continue;
        }
        let block_range = block_range.start.min(src.len())..block_range.end.min(src.len());
        let block_text = src.get(block_range.clone()).unwrap_or("");
        let is_top_heading = matches!(entry.block, Block::Heading { .. });
        let spans: Option<Cow<'_, [Option<Range<usize>>]>> = if is_top_heading {
            None
        } else if let Some(cached) = doc.slot_heading_spans_matching(ix, block_text) {
            Some(Cow::Borrowed(cached))
        } else {
            reparsed_blocks += 1;
            Some(doc.block_heading_spans(ix, block_text))
        };
        let mut local_ix = 0usize;
        while head_ix < headings.len() && headings[head_ix].path.block == ix {
            let range = if is_top_heading {
                block_range.clone()
            } else if let Some(Some(span)) = spans.as_deref().and_then(|s| s.get(local_ix)) {
                let a = (block_range.start + span.start).min(src.len());
                let b = (block_range.start + span.end).min(src.len()).max(a);
                a..b
            } else {
                block_range.clone()
            };
            let (line, end_line) = line_starts.lines_of(&range);
            headings[head_ix].range = range;
            headings[head_ix].line = line;
            headings[head_ix].end_line = end_line;
            head_ix += 1;
            local_ix += 1;
        }
    }
    reparsed_blocks
}

fn build_legacy(
    doc: &Document,
    src: &str,
    headings: &[HeadingInfo],
    exact: &HashMap<String, usize>,
) -> HashMap<String, Option<usize>> {
    let mut legacy = HashMap::new();
    let insert = |legacy: &mut HashMap<String, Option<usize>>, key: String, idx: usize| {
        if exact.contains_key(&key) || exact.contains_key(&key.to_lowercase()) {
            return;
        }
        match legacy.get(&key) {
            None => {
                legacy.insert(key, Some(idx));
            }
            Some(Some(prev)) if *prev == idx => {}
            Some(_) => {
                legacy.insert(key, None);
            }
        }
    };
    let mut rust_slugger = Slugger::default();
    let mut export_slugger = Slugger::default();
    let mut k = 0usize;
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
        for_each_heading(doc, |_, _, content, _| {
            if k < headings.len() {
                let old_rust = rust_slugger.number(legacy_heading_slug(&heading_text(content))).0;
                if old_rust != headings[k].id {
                    insert(&mut legacy, old_rust, k);
                }
                // Earlier exports left the pictures written in HTML out of names.
                let old_text = heading_text_with_alt_of(content, |source| source.trim_start().starts_with("!["));
                let old_export = export_slugger.next(&old_text);
                if old_export != headings[k].id {
                    insert(&mut legacy, old_export, k);
                }
            }
            k += 1;
            None::<()>
        });
    });
    for (line, old_raw) in legacy_raw_heading_anchors(src) {
        let pos = headings.partition_point(|h| h.line <= line);
        if let Some(idx) = pos.checked_sub(1)
            && line <= headings[idx].end_line
            && old_raw != headings[idx].id
        {
            insert(&mut legacy, old_raw, idx);
        }
    }
    legacy
}

fn build_legacy_from_doc(
    doc: &Document,
    headings: &[HeadingInfo],
    exact: &HashMap<String, usize>,
) -> (HashMap<String, Option<usize>>, LegacyBuildStats) {
    let (saved, ranges) = doc.save_with_ranges();
    let mut located = headings.to_vec();
    let reparsed_blocks = locate_headings(doc, &saved, &ranges, &mut located);
    (build_legacy(doc, &saved, &located, exact), LegacyBuildStats { reparsed_blocks })
}

/// Shared heading-anchor resolution order used by both [`HeadingTable`] and
/// [`HeadingAnchorSet`]:
/// 1. exact canonical anchor;
/// 2. canonical anchor ignoring case;
/// 3. exact legacy name (an ambiguous legacy name returns `None` immediately);
/// 4. loose comparison (`heading_slug(anchor)` against exact canonical anchors).
fn resolve_heading_anchor<T>(
    anchor: &str,
    exact: impl Fn(&str) -> Option<T>,
    legacy: impl Fn(&str) -> Option<Option<T>>,
) -> Option<T> {
    if anchor.trim().is_empty() {
        return None;
    }
    if let Some(hit) = exact(anchor) {
        return Some(hit);
    }
    if let Some(hit) = exact(&anchor.to_lowercase()) {
        return Some(hit);
    }
    if let Some(hit) = legacy(anchor) {
        return hit;
    }
    exact(&heading_slug(anchor))
}

/// Compact heading-anchor matcher extracted from [`HeadingTable`] for the
/// cross-note index: keeps only canonical slugs and differing legacy names
/// (with ambiguity markers), answering [`Self::contains`] by the same
/// priority order as [`HeadingTable::resolve`].
#[derive(Debug, Clone, Default)]
pub struct HeadingAnchorSet {
    exact: Box<[String]>,
    /// Differing legacy names sorted by key: `true` = unambiguous, `false` = ambiguous.
    legacy: Box<[(String, bool)]>,
}

impl HeadingAnchorSet {
    fn has_exact(&self, anchor: &str) -> bool {
        self.exact.binary_search_by(|k| k.as_str().cmp(anchor)).is_ok()
    }

    pub fn contains(&self, anchor: &str) -> bool {
        resolve_heading_anchor(
            anchor,
            |key| self.has_exact(key).then_some(()),
            |key| {
                self.legacy
                    .binary_search_by(|(k, _)| k.as_str().cmp(key))
                    .ok()
                    .map(|i| self.legacy[i].1.then_some(()))
            },
        )
        .is_some()
    }

    pub fn heap_bytes(&self) -> usize {
        self.exact.len() * std::mem::size_of::<String>()
            + self.exact.iter().map(String::capacity).sum::<usize>()
            + self.legacy.len() * std::mem::size_of::<(String, bool)>()
            + self.legacy.iter().map(|(k, _)| k.capacity()).sum::<usize>()
    }
}

impl HeadingTable {
    /// Builds the canonical heading table for `doc`. Source ranges and legacy
    /// names stay unpopulated until [`Self::resolve_in_doc`] needs them.
    pub fn from_doc(doc: &Document) -> Self {
        let (headings, exact) = build_canonical(doc);
        Self { headings, exact, legacy: OnceLock::new() }
    }

    /// Builds the full heading table (including source ranges, 1-based line
    /// spans, and legacy names) from `doc` and the full note source `src` it
    /// was opened from.
    pub fn from_doc_and_source(doc: &Document, src: &str) -> Self {
        let (mut headings, exact) = build_canonical(doc);
        locate_headings(doc, src, &opened_ranges(doc, src), &mut headings);
        let legacy = OnceLock::from(build_legacy(doc, src, &headings, &exact));
        Self { headings, exact, legacy }
    }

    /// Opens the whole note `src` (exactly as the editor opens it) and builds
    /// its full [`HeadingTable`].
    pub fn from_markdown(src: &str) -> Self {
        let doc = Document::open(src);
        Self::from_doc_and_source(&doc, src)
    }

    /// All headings in document order.
    pub fn headings(&self) -> &[HeadingInfo] {
        &self.headings
    }

    /// The heading starting on 1-based `line`.
    pub fn by_line(&self, line: u32) -> Option<&HeadingInfo> {
        let pos = self.headings.partition_point(|h| h.line < line);
        self.headings.get(pos).filter(|h| h.line == line)
    }

    /// Exact canonical anchor match.
    pub fn resolve_exact(&self, anchor: &str) -> Option<&HeadingInfo> {
        self.exact.get(anchor).map(|&idx| &self.headings[idx])
    }

    /// Consumes this table into a compact [`HeadingAnchorSet`] suitable for
    /// cross-note anchor lookups in the search index.
    pub fn into_anchor_set(self) -> HeadingAnchorSet {
        let mut exact: Vec<String> = self
            .exact
            .into_keys()
            .map(|mut s| {
                s.shrink_to_fit();
                s
            })
            .collect();
        exact.sort();
        let mut legacy: Vec<(String, bool)> = self
            .legacy
            .into_inner()
            .unwrap_or_default()
            .into_iter()
            .map(|(mut k, v)| {
                k.shrink_to_fit();
                (k, v.is_some())
            })
            .collect();
        legacy.sort_by(|a, b| a.0.cmp(&b.0));
        HeadingAnchorSet {
            exact: exact.into_boxed_slice(),
            legacy: legacy.into_boxed_slice(),
        }
    }

    /// Canonical anchor match ignoring case (an anchor is lower case itself).
    pub fn resolve_ci(&self, anchor: &str) -> Option<&HeadingInfo> {
        self.resolve_exact(&anchor.to_lowercase())
    }

    /// Resolves `anchor` using the single shared priority order:
    /// 1. exact new anchor;
    /// 2. new anchor ignoring case;
    /// 3. exact legacy name (an ambiguous legacy name returns `None` immediately);
    /// 4. loose comparison (`heading_slug(anchor)` against exact new anchors).
    ///
    /// A new anchor always wins over an old name, so an old link whose name now
    /// belongs to another heading opens that heading. The input is never turned
    /// into a new slug before legacy names are consulted.
    fn resolve_with_legacy(
        &self,
        anchor: &str,
        legacy: Option<&HashMap<String, Option<usize>>>,
    ) -> Option<&HeadingInfo> {
        resolve_heading_anchor(
            anchor,
            |key| self.resolve_exact(key),
            |key| legacy.and_then(|map| map.get(key)).map(|hit| hit.map(|idx| &self.headings[idx])),
        )
    }

    /// Resolves `anchor` against this table (legacy names are already loaded
    /// when built via [`Self::from_markdown`] or [`Self::from_doc_and_source`]).
    pub fn resolve(&self, anchor: &str) -> Option<&HeadingInfo> {
        self.resolve_with_legacy(anchor, self.legacy.get())
    }

    /// Resolves `anchor` against this table, lazily building legacy names from
    /// `doc` only when exact and case-insensitive canonical matches miss.
    pub fn resolve_in_doc(&self, doc: &Document, anchor: &str) -> Option<&HeadingInfo> {
        self.resolve_in_doc_with_stats(doc, anchor).0
    }

    /// Like [`Self::resolve_in_doc`], also reporting build statistics on the
    /// call that first initializes the legacy map.
    pub fn resolve_in_doc_with_stats(
        &self,
        doc: &Document,
        anchor: &str,
    ) -> (Option<&HeadingInfo>, Option<LegacyBuildStats>) {
        if anchor.trim().is_empty() {
            return (None, None);
        }
        if let Some(h) = self.resolve_exact(anchor).or_else(|| self.resolve_ci(anchor)) {
            return (Some(h), None);
        }
        let mut built = None;
        let legacy = self.legacy.get_or_init(|| {
            let (map, stats) = build_legacy_from_doc(doc, &self.headings, &self.exact);
            built = Some(stats);
            map
        });
        (self.resolve_with_legacy(anchor, Some(legacy)), built)
    }

    /// Whether `anchor` names multiple distinct headings under legacy rules
    /// and is not claimed by any canonical new anchor.
    pub fn is_ambiguous_legacy(&self, anchor: &str) -> bool {
        !self.exact.contains_key(anchor)
            && !self.exact.contains_key(&anchor.to_lowercase())
            && self
                .legacy
                .get()
                .is_some_and(|m| matches!(m.get(anchor), Some(None)))
    }

    /// The canonical anchor and every unambiguous legacy name that resolves to
    /// heading `heading_ix`.
    pub fn unique_names_for(&self, heading_ix: usize) -> Vec<String> {
        let Some(h) = self.headings.get(heading_ix) else {
            return Vec::new();
        };
        let mut out = vec![h.id.clone()];
        if let Some(legacy) = self.legacy.get() {
            let mut old: Vec<String> = legacy
                .iter()
                .filter_map(|(k, v)| (*v == Some(heading_ix)).then(|| k.clone()))
                .collect();
            old.sort();
            out.extend(old);
        }
        out
    }
}

fn heading_text_of_markdown(raw: &str) -> String {
    if !raw.contains(['\\', '`', '*', '_', '~', '[', ']', '<', '&', '$', '^', '#', '\n', '\r']) {
        return raw.to_string();
    }
    if raw.contains(['\n', '\r']) {
        let norm = raw.replace("\r\n", "\n").replace('\r', "\n");
        let setext = format!("{norm}\n====");
        if let [Block::Heading { content, .. }] = crate::read::parse_blocks(&setext).as_slice() {
            return heading_text(content);
        }
        let atx = format!("# {}", norm.replace('\n', " "));
        return match crate::read::parse_blocks(&atx).as_slice() {
            [Block::Heading { content, .. }] => heading_text(content),
            _ => norm,
        };
    }
    let atx = format!("# {raw}");
    match crate::read::parse_blocks(&atx).as_slice() {
        [Block::Heading { content, .. }] => heading_text(content),
        _ => raw.to_string(),
    }
}

/// Finished anchor slug for a standalone heading's inline Markdown source.
pub fn heading_anchor_of_markdown(raw: &str) -> String {
    heading_slug(&heading_text_of_markdown(raw))
}

/// Whether `anchor` is a numbered repeat (`{base}-{digits}`, ASCII case-insensitive)
/// of `content`'s canonical heading slug.
pub fn is_duplicate_heading_anchor(content: &[Inline], anchor: &str) -> bool {
    let base = heading_slug(&heading_text(content));
    anchor.len() > base.len() + 1
        && anchor.as_bytes()[..base.len()].eq_ignore_ascii_case(base.as_bytes())
        && anchor.as_bytes()[base.len()] == b'-'
        && anchor.as_bytes()[base.len() + 1..].iter().all(u8::is_ascii_digit)
}

/// Stateful anchor assigner for line scanners that visit heading lines in order.
#[derive(Debug, Default)]
pub struct HeadingLineAnchor {
    slugger: Slugger,
}

impl HeadingLineAnchor {
    /// Returns the deduplicated anchor for the next heading line's inline
    /// Markdown `raw`, and whether it repeated an earlier slug.
    pub fn next_line(&mut self, raw: &str) -> (String, bool) {
        self.slugger.next_repeat(&heading_text_of_markdown(raw))
    }
}

/// Parses an ATX heading line (0..=3 leading spaces, 1..=6 `#`, empty or
/// space/tab after, optional closing `#` preceded by space/tab).
/// Returns `(level, trimmed_body)`.
pub(crate) fn parse_atx_line(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &trimmed[hashes..];
    if after.is_empty() {
        return Some((hashes as u8, ""));
    }
    if !after.starts_with([' ', '\t']) {
        return None;
    }
    let body = after.trim_matches([' ', '\t']);
    let no_close = body.trim_end_matches('#');
    let text = if no_close.len() < body.len()
        && (no_close.is_empty() || no_close.ends_with([' ', '\t']))
    {
        no_close.trim_end_matches([' ', '\t'])
    } else {
        body
    };
    Some((hashes as u8, text))
}

/// Whether `line` is a Setext heading underline (0..=3 leading spaces,
/// non-empty run of all `=` or all `-`, optional trailing whitespace).
pub(crate) fn is_setext_underline(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let trimmed = trimmed.trim_end();
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    (first == b'=' || first == b'-') && trimmed.bytes().all(|b| b == first)
}

fn legacy_fence_len(line: &str) -> Option<(u8, usize)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let first = *trimmed.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first).count();
    (count >= 3).then_some((first, count))
}

fn legacy_is_listlike(line: &str) -> bool {
    let s = line.trim_start_matches(is_js_space);
    if let Some(r) = s.strip_prefix(['-', '*', '+', '>', '|']) {
        return r.starts_with(is_js_space);
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && s.get(digits..)
            .and_then(|r| r.strip_prefix(['.', ')']))
            .is_some_and(|r| r.starts_with(is_js_space))
}

// Historical JS parity: old raw-line link index trimmed with JS `\s` rather than Rust `trim_end`.
fn legacy_is_setext(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let trimmed = trimmed.trim_end_matches(is_js_space);
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    (first == b'=' || first == b'-') && trimmed.bytes().all(|b| b == first)
}

fn legacy_strip_html_tags(raw: &str) -> Cow<'_, str> {
    let Some(last_gt) = raw.rfind('>') else {
        return Cow::Borrowed(raw);
    };
    let bytes = raw.as_bytes();
    let is_tag_open = |i: usize| {
        bytes[i] == b'<'
            && bytes.get(i + 1).is_some_and(|&n| n.is_ascii_alphabetic() || n == b'/')
            && i + 2 <= last_gt
    };
    if !(0..last_gt).any(is_tag_open) {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while let Some(rel) = raw[i..].find('<') {
        let open = i + rel;
        out.push_str(&raw[i..open]);
        if is_tag_open(open)
            && let Some(close_rel) = raw[open + 1..].find('>')
        {
            i = open + 1 + close_rel + 1;
        } else {
            out.push('<');
            i = open + 1;
        }
    }
    out.push_str(&raw[i..]);
    Cow::Owned(out)
}

fn legacy_raw_heading_anchors(src: &str) -> Vec<(u32, String)> {
    let blanked = crate::properties::front_blanked(src);
    let body = blanked.strip_prefix('\u{feff}').unwrap_or(&blanked);
    let lines = crate::properties::split_lines(body);
    let n = lines.len();
    let mut code = vec![false; n];
    let mut fence: Option<(u8, usize)> = None;
    for i in 0..n {
        let open = legacy_fence_len(lines[i]);
        if let Some((fch, flen)) = fence {
            code[i] = true;
            if let Some((och, olen)) = open
                && och == fch
                && olen >= flen
            {
                fence = None;
            }
            continue;
        }
        if let Some(o) = open {
            fence = Some(o);
            code[i] = true;
        }
    }
    let mut slugger = Slugger::default();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if code[i] {
            i += 1;
            continue;
        }
        let line = lines[i];
        let atx = parse_atx_line(line).map(|(_, t)| t);
        let setext = atx.is_none()
            && i + 1 < n
            && !code[i + 1]
            && !line.trim_matches(is_js_space).is_empty()
            && !legacy_is_listlike(line)
            && legacy_is_setext(lines[i + 1]);
        if let Some(raw) = atx.or_else(|| setext.then(|| line.trim_matches(is_js_space))) {
            let id = slugger.next(&legacy_strip_html_tags(raw));
            out.push((i as u32 + 1, id));
            if setext {
                i += 1;
            }
        }
        i += 1;
    }
    out
}

/// Headings (inline Markdown) and the slugs they must get, in order in one
/// note: the cases where the old copies disagreed. Shared by the tests that
/// check every call site (core, index, gate) gives the same anchor.
#[doc(hidden)]
pub const SLUG_CASES: &[(&str, &str)] = &[
    ("Plain Title", "plain-title"),
    ("中文 标题！", "中文-标题"), // i18n-ignore: test data
    ("常用\u{3000}性质", "常用-性质"), // i18n-ignore: test data
    ("【注意】事项：", "注意事项"), // i18n-ignore: test data
    ("Parseval's identity", "parsevals-identity"),
    ("Lemma B.7 — Hoeffding’s Lemma", "lemma-b7-hoeffdings-lemma"),
    ("ΟΔΟΣ ΚΑΙ ΣΑΣ", "οδος-και-σας"),
    ("हिन्दी", "हनद"),
    ("مَرْحَبًا", "مرحبا"),
    ("Ⓐ circled", "circled"),
    ("Café crème", "café-crème"),
    ("Cafe\u{301}", "cafe"),
    ("🚀 Launch 🎉", "launch"),
    ("x² and ①", "x²-and-①"),
    ("snake_case and kebab-case", "snake_case-and-kebab-case"),
    ("a\u{feff}b", "a-b"),
    ("a\u{85}b", "ab"),
    ("ab", "ab-1"),
    ("a\u{11b60}b", "ab-2"),
    ("Use `fmt::Display`", "use-fmtdisplay"),
    ("Energy $E=mc^2$", "energy-emc2"),
    ("**Bold** and *em*", "bold-and-em"),
    ("A", "a"),
    ("A-1", "a-1"),
    ("A", "a-2"),
    ("!!!", "section"),
    ("???", "section-1"),
];

/// `\p{L}` or `\p{N}`: Rust's alphanumeric (Alphabetic or Numeric) without
/// the Other_Alphabetic characters that are neither (mostly combining marks).
fn is_letter_or_number(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric();
    }
    c.is_alphanumeric()
        && NOT_LETTER_OR_NUMBER
            .binary_search_by(|&(lo, hi)| {
                if (c as u32) < lo {
                    std::cmp::Ordering::Greater
                } else if (c as u32) > hi {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_err()
}

/// JS `\s`: WhiteSpace and LineTerminator (U+FEFF included, U+0085 not).
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// The Unicode version of `char` (`char::UNICODE_VERSION`) that
/// [`NOT_LETTER_OR_NUMBER`] was generated against: it lists what this
/// version's `is_alphanumeric` accepts beyond Electron's `\p{L}\p{N}`.
#[cfg(test)]
const TABLE_STD_UNICODE: (u8, u8, u8) = (18, 0, 0);

/// The Unicode version of Electron's `\p{L}\p{N}` (its ICU, as in
/// `collate_data.rs`) that [`NOT_LETTER_OR_NUMBER`] reproduces.
#[cfg(test)]
const TABLE_JS_UNICODE: (u8, u8, u8) = (17, 0, 0);

/// Characters Rust's `is_alphanumeric` accepts (Unicode
/// [`TABLE_STD_UNICODE`]) that are not `\p{L}` or `\p{N}` in Unicode
/// [`TABLE_JS_UNICODE`], as ranges: Other_Alphabetic marks and symbols, and
/// letters and numbers assigned only after Unicode 17, which Electron drops.
/// Generated from the Unicode 18 general categories with Unicode 17
/// assignment (Script not Unknown); checked against `\p{L}\p{N}` for every
/// character `fancy-regex` knows by `marklore-index`'s `heading_slugs` test.
#[rustfmt::skip]
const NOT_LETTER_OR_NUMBER: &[(u32, u32)] = &[
    (0x345, 0x345), (0x363, 0x36F), (0x558, 0x558), (0x58B, 0x58C), (0x5B0, 0x5BD), (0x5BF, 0x5BF),
    (0x5C1, 0x5C2), (0x5C4, 0x5C5), (0x5C7, 0x5C9), (0x610, 0x61A), (0x64B, 0x657), (0x659, 0x65F),
    (0x670, 0x670), (0x6D6, 0x6DC), (0x6E1, 0x6E4), (0x6E7, 0x6E8), (0x6ED, 0x6ED), (0x711, 0x711),
    (0x730, 0x73F), (0x7A6, 0x7B0), (0x816, 0x817), (0x81B, 0x823), (0x825, 0x827), (0x829, 0x82C),
    (0x897, 0x897), (0x8D4, 0x8DF), (0x8E3, 0x8E9), (0x8F0, 0x903), (0x93A, 0x93B), (0x93E, 0x94C),
    (0x94E, 0x94F), (0x955, 0x957), (0x962, 0x963), (0x981, 0x983), (0x9BE, 0x9C4), (0x9C7, 0x9C8),
    (0x9CB, 0x9CC), (0x9D7, 0x9D7), (0x9E2, 0x9E3), (0xA01, 0xA03), (0xA3E, 0xA42), (0xA47, 0xA48),
    (0xA4B, 0xA4C), (0xA51, 0xA51), (0xA70, 0xA71), (0xA75, 0xA75), (0xA81, 0xA83), (0xABE, 0xAC5),
    (0xAC7, 0xAC9), (0xACB, 0xACC), (0xAE2, 0xAE3), (0xAFA, 0xAFC), (0xB01, 0xB03), (0xB3E, 0xB44),
    (0xB47, 0xB48), (0xB4B, 0xB4C), (0xB56, 0xB57), (0xB62, 0xB63), (0xB82, 0xB82), (0xBBE, 0xBC2),
    (0xBC6, 0xBC8), (0xBCA, 0xBCC), (0xBD7, 0xBD7), (0xC00, 0xC04), (0xC3E, 0xC44), (0xC46, 0xC48),
    (0xC4A, 0xC4C), (0xC55, 0xC56), (0xC62, 0xC63), (0xC81, 0xC83), (0xCBE, 0xCC4), (0xCC6, 0xCC8),
    (0xCCA, 0xCCC), (0xCD5, 0xCD6), (0xCE2, 0xCE3), (0xCF3, 0xCF3), (0xD00, 0xD03), (0xD3E, 0xD44),
    (0xD46, 0xD48), (0xD4A, 0xD4C), (0xD57, 0xD57), (0xD62, 0xD63), (0xD81, 0xD83), (0xDCF, 0xDD4),
    (0xDD6, 0xDD6), (0xDD8, 0xDDF), (0xDF2, 0xDF3), (0xE31, 0xE31), (0xE34, 0xE3A), (0xE4D, 0xE4D),
    (0xEB1, 0xEB1), (0xEB4, 0xEB9), (0xEBB, 0xEBC), (0xECD, 0xECD), (0xF71, 0xF83), (0xF8D, 0xF97),
    (0xF99, 0xFBC), (0x102B, 0x1036), (0x1038, 0x1038), (0x103B, 0x103E), (0x1056, 0x1059),
    (0x105E, 0x1060), (0x1062, 0x1064), (0x1067, 0x106D), (0x1071, 0x1074), (0x1082, 0x108D),
    (0x108F, 0x108F), (0x109A, 0x109D), (0x1712, 0x1713), (0x1732, 0x1733), (0x1752, 0x1753),
    (0x1772, 0x1773), (0x17B6, 0x17C8), (0x1885, 0x1886), (0x18A9, 0x18A9), (0x1920, 0x192B),
    (0x1930, 0x1938), (0x1A17, 0x1A1B), (0x1A55, 0x1A5E), (0x1A61, 0x1A74), (0x1ABF, 0x1AC0),
    (0x1ACC, 0x1ACE), (0x1B00, 0x1B04), (0x1B35, 0x1B43), (0x1B80, 0x1B82), (0x1BA1, 0x1BA9),
    (0x1BAC, 0x1BAD), (0x1BE7, 0x1BF1), (0x1C24, 0x1C36), (0x1DD3, 0x1DF4), (0x208F, 0x208F),
    (0x209D, 0x209F), (0x24B6, 0x24E9), (0x2DE0, 0x2DFF), (0xA674, 0xA67B), (0xA69E, 0xA69F),
    (0xA7DD, 0xA7DD), (0xA7E2, 0xA7E2), (0xA802, 0xA802), (0xA80B, 0xA80B), (0xA823, 0xA827),
    (0xA880, 0xA881), (0xA8B4, 0xA8C3), (0xA8C5, 0xA8C5), (0xA8FF, 0xA8FF), (0xA926, 0xA92A),
    (0xA947, 0xA952), (0xA980, 0xA983), (0xA9B4, 0xA9BF), (0xA9E5, 0xA9E5), (0xAA29, 0xAA36),
    (0xAA43, 0xAA43), (0xAA4C, 0xAA4D), (0xAA7B, 0xAA7D), (0xAAB0, 0xAAB0), (0xAAB2, 0xAAB4),
    (0xAAB7, 0xAAB8), (0xAABE, 0xAABE), (0xAAEB, 0xAAEF), (0xAAF5, 0xAAF5), (0xAB6C, 0xAB6D),
    (0xABE3, 0xABEA), (0xFB1E, 0xFB1E), (0x10376, 0x1037A), (0x107BB, 0x107BF), (0x10A01, 0x10A03),
    (0x10A05, 0x10A06), (0x10A0C, 0x10A0F), (0x10D24, 0x10D27), (0x10D69, 0x10D69),
    (0x10EAB, 0x10EAC), (0x10ECB, 0x10ECD), (0x10ED9, 0x10EEE), (0x10EF3, 0x10EF3),
    (0x10EF5, 0x10EF5), (0x10EF7, 0x10EF8), (0x10EFA, 0x10EFC), (0x11000, 0x11002),
    (0x11038, 0x11045), (0x11073, 0x11074), (0x11080, 0x11082), (0x110B0, 0x110B8),
    (0x110C2, 0x110C2), (0x11100, 0x11102), (0x11127, 0x11132), (0x11145, 0x11146),
    (0x11180, 0x11182), (0x111B3, 0x111BF), (0x111CE, 0x111CF), (0x1122C, 0x11234),
    (0x11237, 0x11237), (0x1123E, 0x1123E), (0x11241, 0x11241), (0x112DF, 0x112E8),
    (0x11300, 0x11303), (0x1133E, 0x11344), (0x11347, 0x11348), (0x1134B, 0x1134C),
    (0x11357, 0x11357), (0x11362, 0x11363), (0x113B8, 0x113C0), (0x113C2, 0x113C2),
    (0x113C5, 0x113C5), (0x113C7, 0x113CA), (0x113CC, 0x113CD), (0x11435, 0x11441),
    (0x11443, 0x11445), (0x114B0, 0x114C1), (0x115AF, 0x115B5), (0x115B8, 0x115BE),
    (0x115DC, 0x115DD), (0x11630, 0x1163E), (0x11640, 0x11640), (0x116AB, 0x116B5),
    (0x1171D, 0x1172A), (0x1182C, 0x11838), (0x11930, 0x11935), (0x11937, 0x11938),
    (0x1193B, 0x1193C), (0x11940, 0x11940), (0x11942, 0x11942), (0x119D1, 0x119D7),
    (0x119DA, 0x119DF), (0x119E4, 0x119E4), (0x11A01, 0x11A0A), (0x11A35, 0x11A39),
    (0x11A3B, 0x11A3E), (0x11A51, 0x11A5B), (0x11A8A, 0x11A97), (0x11B0A, 0x11B0A),
    (0x11B60, 0x11B67), (0x11C2F, 0x11C36), (0x11C38, 0x11C3E), (0x11C92, 0x11CA7),
    (0x11CA9, 0x11CB6), (0x11D31, 0x11D36), (0x11D3A, 0x11D3A), (0x11D3C, 0x11D3D),
    (0x11D3F, 0x11D41), (0x11D43, 0x11D43), (0x11D47, 0x11D47), (0x11D8A, 0x11D8E),
    (0x11D90, 0x11D91), (0x11D93, 0x11D96), (0x11DF0, 0x11DF1), (0x11EF3, 0x11EF6),
    (0x11F00, 0x11F01), (0x11F03, 0x11F03), (0x11F34, 0x11F3A), (0x11F3E, 0x11F40),
    (0x1246F, 0x1246F), (0x12475, 0x1247F), (0x12550, 0x12686), (0x1611E, 0x1612E),
    (0x16F4F, 0x16F4F), (0x16F51, 0x16F87), (0x16F8F, 0x16F92), (0x16FF0, 0x16FF1),
    (0x18CD6, 0x18CDA), (0x18D1F, 0x18D20), (0x18E00, 0x19191), (0x191A0, 0x191D2),
    (0x1B123, 0x1B128), (0x1B168, 0x1B168), (0x1BC9E, 0x1BC9E), (0x1D6A6, 0x1D6A6),
    (0x1DF1F, 0x1DF24), (0x1DF2B, 0x1DF81), (0x1DF90, 0x1DF96), (0x1DFCD, 0x1E006),
    (0x1E008, 0x1E018), (0x1E01B, 0x1E021), (0x1E023, 0x1E024), (0x1E026, 0x1E02A),
    (0x1E08F, 0x1E08F), (0x1E6E3, 0x1E6E3), (0x1E6E6, 0x1E6E6), (0x1E6EE, 0x1E6EF),
    (0x1E6F5, 0x1E6F5), (0x1E947, 0x1E947), (0x1F130, 0x1F149), (0x1F150, 0x1F169),
    (0x1F170, 0x1F189), (0x2B81E, 0x2B81E), (0x3D000, 0x3FC3F),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctxanchor::{anchor_at_block, collect_taken_anchor_ids};
    use crate::doc::Document;
    use crate::edit::{Step, TextPath};
    use crate::export::{ExportOptions, NoopHighlighter, PlainFormulaRenderer, export_html_document};
    use crate::model::Block;
    use crate::outline::extract_outline;
    use crate::preview_scan::{PARTIAL_THRESHOLD_BYTES, ScanResult, slice_for_preview};

    #[test]
    fn a_walk_takes_no_more_stack_the_deeper_the_blocks() {
        let walk = || {
            let deep = 5000;
            let mut block = Block::Paragraph(Vec::new());
            for level in 0..deep {
                let after = Block::Paragraph(Vec::new());
                block = match level % 3 {
                    0 => Block::Quote(vec![block, after]),
                    1 => Block::Columns(vec![crate::model::ColumnBlock { width: None, blocks: vec![block, after] }]),
                    _ => Block::List {
                        start: None,
                        marker: '-',
                        tight: true,
                        items: vec![crate::model::ListItem::new(None, Vec::new()), crate::model::ListItem::new(None, vec![block, after])],
                    },
                };
            }
            let (mut seen, mut deepest, mut last) = (0, 0, 0);
            walk_block(&block, 0, |path, _, _| {
                seen += 1;
                deepest = deepest.max(path.steps.len());
                last = path.steps.len();
                None::<()>
            });
            // Dropping it would go down the call stack.
            std::mem::forget(block);
            (seen, deepest, last)
        };
        let small = std::thread::Builder::new().stack_size(256 * 1024).spawn(walk).unwrap();
        assert_eq!(small.join().unwrap(), (2 * 5000 + 1, 5000, 1));
    }

    fn note() -> String {
        SLUG_CASES.iter().map(|(h, _)| format!("## {h}\n\n")).collect()
    }

    #[test]
    fn slugger_gives_the_table() {
        let mut s = Slugger::default();
        for (h, want) in SLUG_CASES.iter().filter(|(h, _)| !h.contains(['`', '$', '*'])) {
            assert_eq!(s.next(h), *want, "{h:?}");
        }
        assert_eq!(heading_slug("  a \u{3000} b  "), "a-b");
        assert_eq!(heading_slug("ΣΑΣ"), "σας");
        assert_eq!(heading_slug("a\u{85}b"), "ab");
        // JS `toLowerCase()` results, fixed: final sigma only after a cased
        // letter and not before one, `İ` becomes `i` + U+0307 (dropped), `ẞ`
        // becomes `ß` and `ß` stays.
        for (h, want) in [
            ("Σ", "σ"),
            ("ΟΔΟΣ ΣΟΦΟΣ", "οδος-σοφος"),
            ("ΑΣ'", "ας"),
            ("ΑΣΑ", "ασα"),
            ("İstanbul", "istanbul"),
            ("STRAẞE Straße", "straße-straße"),
        ] {
            assert_eq!(heading_slug(h), want, "{h:?}");
        }
        let mut s = Slugger::default();
        assert_eq!(s.next_repeat("x"), ("x".to_string(), false));
        assert_eq!(s.next_repeat("X"), ("x-1".to_string(), true));
    }

    #[test]
    fn table_is_for_this_unicode() {
        assert_eq!(
            char::UNICODE_VERSION,
            TABLE_STD_UNICODE,
            "NOT_LETTER_OR_NUMBER was generated for `char` at Unicode {TABLE_STD_UNICODE:?} \
             (Electron at {TABLE_JS_UNICODE:?}); regenerate it for this toolchain"
        );
        // A mark added in Unicode 17: Other_Alphabetic, not `\p{L}`.
        assert_eq!(heading_slug("a\u{11b60}b"), "ab");
    }

    /// Outline, "copy link to here", the taken-id set, export and the large
    /// note preview scan all give each heading of [`SLUG_CASES`] its slug.
    #[test]
    fn every_core_call_site_gives_the_same_slug() {
        let src = note();
        let want: Vec<&str> = SLUG_CASES.iter().map(|(_, s)| *s).collect();
        let doc = Document::open(&src);

        let outline: Vec<String> = extract_outline(&doc).into_iter().map(|i| i.id).collect();
        assert_eq!(outline, want);

        let heads: Vec<usize> = (0..doc.blocks.len())
            .filter(|&ix| matches!(doc.blocks[ix].block, Block::Heading { .. }))
            .collect();
        let copied: Vec<String> =
            heads.iter().map(|&ix| anchor_at_block(&doc, &TextPath::top(ix)).unwrap().id).collect();
        assert_eq!(copied, want);

        let taken = collect_taken_anchor_ids(&doc);
        for s in &want {
            assert!(taken.contains(*s), "{s}");
        }

        let opts = ExportOptions { name: "n.md".into(), ..Default::default() };
        let html = export_html_document(&src, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
        let ids: Vec<&str> =
            html.split("<h2 id=\"").skip(1).map(|rest| &rest[..rest.find('"').unwrap()]).collect();
        assert_eq!(ids, want);

        let big = format!("{src}{}\n", "filler text ".repeat(PARTIAL_THRESHOLD_BYTES / 12 + 1));
        let mut lines = Vec::new();
        for s in &want {
            match slice_for_preview(&big, Some(s)) {
                ScanResult::Slice(slice) => lines.push(slice.target_line.unwrap_or(0)),
                other => panic!("{s}: {other:?}"),
            }
        }
        let expect: Vec<usize> = (0..want.len()).map(|k| 2 * k + 1).collect();
        assert_eq!(lines, expect);
    }

    /// Headings in columns, quotes, lists and folds take their place in the
    /// numbering of repeats for the outline, "copy link to here" and the
    /// taken ids alike.
    #[test]
    fn nested_headings_number_the_same_everywhere() {
        let src = "<div class=\"columns\">\n<div class=\"column\">\n\n## A\n\n</div>\n<div class=\"column\">\n\nx\n\n</div>\n</div>\n\n\
                   > ## A\n\n- ## A\n\n<details>\n<summary>S</summary>\n\n## A\n\n</details>\n\n## A\n";
        let doc = Document::open(src);
        let want = ["a", "a-1", "a-2", "a-3", "a-4"];
        let at = |block, steps| TextPath { block, steps, cell: None };
        let paths = [
            at(0, vec![Step::Column(0, 0)]),
            at(1, vec![Step::Quote(0)]),
            at(2, vec![Step::List(0, 0)]),
            at(3, vec![Step::Details(1)]),
            at(4, vec![]),
        ];
        for p in &paths {
            let b = crate::edit::block_at(&doc.blocks[p.block].block, &p.steps);
            assert!(matches!(b, Some(Block::Heading { .. })), "{p:?}: {:?}", doc.blocks);
        }
        let outline: Vec<String> = extract_outline(&doc).into_iter().map(|i| i.id).collect();
        assert_eq!(outline, want);
        let copied: Vec<String> = paths.iter().map(|p| anchor_at_block(&doc, p).unwrap().id).collect();
        assert_eq!(copied, want);
        let taken = collect_taken_anchor_ids(&doc);
        assert!(want.iter().all(|s| taken.contains(*s)));
        // The scanner of large notes leaves a fragment it cannot number to
        // the full parse.
        let big = format!("{src}{}\n", "filler text ".repeat(PARTIAL_THRESHOLD_BYTES / 12 + 1));
        assert_eq!(slice_for_preview(&big, Some("a-2")), ScanResult::FallbackFull);
    }

    #[test]
    fn legacy_slugs_are_the_old_ones() {
        assert_eq!(legacy_heading_slug("项目\u{feff}概要"), "项目概要"); // i18n-ignore: test data
        assert_eq!(heading_slug("项目\u{feff}概要"), "项目-概要"); // i18n-ignore: test data
        assert_eq!(legacy_heading_slug("हिंदी"), "हिंदी");
        assert_eq!(legacy_heading_slug("ΟΔΟΣ"), "οδοσ");
        assert_eq!(legacy_heading_slug("a\u{85}b"), "a-b");
        assert_eq!(legacy_heading_slug("!!"), "section");
        let mut s = Slugger::default();
        assert_eq!(s.number(legacy_heading_slug("A B")), ("a-b".to_string(), false));
        assert_eq!(s.number(legacy_heading_slug("a b")), ("a-b-1".to_string(), true));
    }

    #[test]
    fn legacy_strip_html_tags_keeps_bare_lt() {
        assert_eq!(legacy_strip_html_tags("x < 1 and <em>y</em>"), "x < 1 and y");
        let t = HeadingTable::from_markdown("## x < 1 and <em>y</em>\n");
        assert_eq!(t.resolve("x-1-and-y").map(|h| h.id.as_str()), Some("x-1-and-y"));
        assert_eq!(t.resolve("x-y"), None);
        let t2 = HeadingTable::from_markdown("## x < 1 [Foo](bar.md) <em>y</em>\n");
        assert_eq!(t2.resolve("x-1-foo-y").map(|h| h.id.as_str()), Some("x-1-foo-y"));
        assert_eq!(t2.resolve("x-1-foobarmd-y").map(|h| h.id.as_str()), Some("x-1-foo-y"));
        assert_eq!(t2.resolve("x-y"), None);
    }

    #[test]
    fn heading_anchor_set_matches_heading_table_and_counts_bytes() {
        let md = "## P ![Q](x.png)\n\n## ΚΟΣΜΟΣ\n\n## ΚΟΣΜΟ**Σ**\n\n## x < 1 and <em>y</em>\n";
        let table = HeadingTable::from_markdown(md);
        let probes = ["p", "P", "p-q", "p-qxpng", "κοσμος", "κοσμος-1", "κοσμοσ", "x-1-and-y", "x-y", " ", "missing"];
        let want: Vec<bool> = probes.iter().map(|a| table.resolve(a).is_some()).collect();
        let set = table.into_anchor_set();
        let got: Vec<bool> = probes.iter().map(|a| set.contains(a)).collect();
        assert_eq!(got, want);
        assert!(set.heap_bytes() > 0);
    }
}
