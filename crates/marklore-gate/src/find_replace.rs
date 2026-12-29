//! Query compilation (case, whole-word, regex), match scanning, regex
//! replacement expansion, and mark-preserving `Flat` range replacement for the
//! find/replace bar (`find.rs` and `source.rs`).

use std::ops::Range;

use marklore_core::edit::{ATOM, Flat, TextPath};
use marklore_core::model::plain;
use marklore_core::rawview::{self, HtmlSlotKind};
use marklore_core::{Block, Inline};
use regex::{Regex, RegexBuilder};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Clone, Debug)]
pub enum CompiledQuery {
    Empty,
    InvalidRegex,
    Literal {
        query: String,
        case_sensitive: bool,
        whole_word: bool,
    },
    Regex {
        re: Regex,
        whole_word: bool,
    },
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn has_word_boundaries(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back().is_some_and(is_word_char);
    let after = text[end..].chars().next().is_some_and(is_word_char);
    !before && !after
}

fn next_char_boundary(text: &str, pos: usize) -> usize {
    if pos >= text.len() {
        return text.len();
    }
    text[pos..]
        .chars()
        .next()
        .map_or(text.len(), |c| pos + c.len_utf8())
}

impl CompiledQuery {
    pub fn compile(query: &str, opts: FindOptions) -> Self {
        if query.is_empty() {
            return Self::Empty;
        }
        if opts.regex {
            match RegexBuilder::new(query)
                .case_insensitive(!opts.case_sensitive)
                .multi_line(true)
                .build()
            {
                Ok(re) => Self::Regex {
                    re,
                    whole_word: opts.whole_word,
                },
                Err(_) => Self::InvalidRegex,
            }
        } else {
            Self::Literal {
                query: query.to_string(),
                case_sensitive: opts.case_sensitive,
                whole_word: opts.whole_word,
            }
        }
    }

    pub fn is_invalid(&self) -> bool {
        matches!(self, Self::InvalidRegex)
    }

    pub fn find_in(&self, text: &str, limit: usize) -> Vec<Range<usize>> {
        if limit == 0 || text.is_empty() {
            return Vec::new();
        }
        match self {
            Self::Empty | Self::InvalidRegex => Vec::new(),
            Self::Literal {
                query,
                case_sensitive,
                whole_word,
            } => {
                if !*whole_word {
                    return crate::find::find_in_str(text, query, *case_sensitive, limit);
                }
                let mut out = Vec::new();
                let mut pos = 0usize;
                while pos < text.len() && out.len() < limit {
                    let Some(rel) = crate::find::find_in_str(&text[pos..], query, *case_sensitive, 1)
                        .into_iter()
                        .next()
                    else {
                        break;
                    };
                    let start = pos + rel.start;
                    let end = pos + rel.end;
                    if has_word_boundaries(text, start, end) {
                        out.push(start..end);
                        pos = end.max(next_char_boundary(text, start));
                    } else {
                        pos = next_char_boundary(text, start);
                    }
                }
                out
            }
            Self::Regex { re, whole_word } => {
                let mut out = Vec::new();
                let mut pos = 0usize;
                while pos <= text.len() && out.len() < limit {
                    let Some(m) = re.find_at(text, pos) else {
                        break;
                    };
                    if m.is_empty() {
                        if pos >= text.len() {
                            break;
                        }
                        pos = next_char_boundary(text, m.start().max(pos));
                        continue;
                    }
                    if !*whole_word || has_word_boundaries(text, m.start(), m.end()) {
                        out.push(m.start()..m.end());
                        pos = m.end();
                    } else {
                        pos = next_char_boundary(text, m.start());
                    }
                }
                out
            }
        }
    }

    /// Expands `template` for `matched`, supporting JS-style `$&`, `$$`, `$n`,
    /// and `${name}` capture references when regex mode is active.
    pub fn expand_replacement(&self, matched: &str, template: &str) -> String {
        let Self::Regex { re, .. } = self else {
            return template.to_string();
        };
        let Some(caps) = re.captures(matched) else {
            return template.to_string();
        };
        let Some(m) = caps.get(0) else {
            return template.to_string();
        };
        let _ = m;
        let mut out = String::with_capacity(template.len());
        let bytes = template.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] != b'$' || i + 1 >= bytes.len() {
                let ch = template[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }
            match bytes[i + 1] {
                b'$' => {
                    out.push('$');
                    i += 2;
                }
                b'&' => {
                    if let Some(m) = caps.get(0) {
                        out.push_str(m.as_str());
                    }
                    i += 2;
                }
                b'0'..=b'9' => {
                    let d1 = (bytes[i + 1] - b'0') as usize;
                    let (idx, len) = if i + 2 < bytes.len() && bytes[i + 2].is_ascii_digit() {
                        let d2 = d1 * 10 + (bytes[i + 2] - b'0') as usize;
                        if d2 < caps.len() {
                            (d2, 3)
                        } else {
                            (d1, 2)
                        }
                    } else {
                        (d1, 2)
                    };
                    if idx < caps.len() {
                        if let Some(m) = caps.get(idx) {
                            out.push_str(m.as_str());
                        }
                        i += len;
                    } else {
                        out.push('$');
                        i += 1;
                    }
                }
                b'{' => {
                    if let Some(rel_end) = template[i + 2..].find('}') {
                        let name = &template[i + 2..i + 2 + rel_end];
                        if let Some(m) = caps.name(name) {
                            out.push_str(m.as_str());
                            i = i + 2 + rel_end + 1;
                            continue;
                        }
                    }
                    out.push('$');
                    i += 1;
                }
                _ => {
                    out.push('$');
                    i += 1;
                }
            }
        }
        out
    }
}

/// A highlighted span inside a `Flat` layout (either plain text or an inline
/// `Code` / `Link` atom's rendered string).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitSpan {
    Flat(Range<usize>),
    Atom { flat_at: usize, sub: Range<usize> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchLocation {
    Text {
        path: TextPath,
        flat_range: Range<usize>,
        spans: Vec<HitSpan>,
    },
    Raw {
        path: TextPath,
        slot: usize,
        spans: Vec<HitSpan>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindMatch {
    pub block: usize,
    pub loc: MatchLocation,
}

impl FindMatch {
    /// The text the match is in (`Document::raw_text_at`); in a raw block
    /// without such texts, the block.
    pub(crate) fn text_path(&self, doc: &marklore_core::Document) -> TextPath {
        if let MatchLocation::Raw { path, slot, .. } = &self.loc {
            let text = marklore_core::Document::raw_html_path(path, *slot);
            if doc.raw_text_at(&text).is_some() {
                return text;
            }
        }
        self.path().clone()
    }

    /// The number of its text in the raw block it is in.
    pub(crate) fn raw_slot(&self) -> Option<usize> {
        match &self.loc {
            MatchLocation::Raw { slot, .. } => Some(*slot),
            MatchLocation::Text { .. } => None,
        }
    }

    /// Whether it is in a text of a raw block, known by its number there.
    pub(crate) fn is_raw(&self) -> bool {
        self.raw_slot().is_some()
    }

    pub(crate) fn spans(&self) -> &[HitSpan] {
        match &self.loc {
            MatchLocation::Text { spans, .. } | MatchLocation::Raw { spans, .. } => spans,
        }
    }

    pub(crate) fn path(&self) -> &TextPath {
        match &self.loc {
            MatchLocation::Text { path, .. } | MatchLocation::Raw { path, .. } => path,
        }
    }

    pub(crate) fn sort_offset(&self) -> (usize, usize) {
        match &self.loc {
            MatchLocation::Text { flat_range, .. } => (0, flat_range.start),
            MatchLocation::Raw { slot, spans, .. } => {
                let start = match spans.first() {
                    Some(HitSpan::Flat(r)) => r.start,
                    Some(HitSpan::Atom { flat_at, .. }) => *flat_at,
                    None => 0,
                };
                (*slot, start)
            }
        }
    }
}

fn fold_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn query_is_caseless(query: &str) -> bool {
    query.chars().all(|c| {
        let mut lo = c.to_lowercase();
        let mut up = c.to_uppercase();
        let l0 = lo.next();
        let u0 = up.next();
        l0 == Some(c) && u0 == Some(c) && lo.next().is_none() && up.next().is_none()
    })
}

/// Non-overlapping hits of `query` in `text`, up to `limit`, preserving exact
/// Unicode width (no fullwidth/halfwidth folding).
pub fn find_in_str(text: &str, query: &str, case_sensitive: bool, limit: usize) -> Vec<Range<usize>> {
    if query.is_empty() || limit == 0 || text.is_empty() {
        return Vec::new();
    }
    if case_sensitive || query_is_caseless(query) {
        return text
            .match_indices(query)
            .take(limit)
            .map(|(start, m)| start..start + m.len())
            .collect();
    }
    if query.is_ascii() && text.is_ascii() {
        let hay = text.as_bytes();
        let needle = query.as_bytes();
        let nlen = needle.len();
        if nlen > hay.len() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i + nlen <= hay.len() {
            if hay[i..i + nlen].eq_ignore_ascii_case(needle) {
                out.push(i..i + nlen);
                if out.len() >= limit {
                    break;
                }
                i += nlen;
            } else {
                i += 1;
            }
        }
        return out;
    }

    let q: Vec<char> = query.chars().map(fold_char).collect();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + q.len() <= chars.len() {
        let window = &chars[i..i + q.len()];
        if window.iter().zip(&q).all(|((_, c), k)| fold_char(*c) == *k) {
            let start = chars[i].0;
            let end = chars.get(i + q.len()).map_or(text.len(), |(o, _)| *o);
            out.push(start..end);
            if out.len() >= limit {
                break;
            }
            i += q.len();
            continue;
        }
        i += 1;
    }
    out
}

#[derive(Clone)]
enum FlatSeg {
    Plain { search: Range<usize>, flat_start: usize },
    Atom { search: Range<usize>, flat_at: usize },
}

#[derive(Clone)]
struct SearchableFlat {
    text: String,
    segs: Vec<FlatSeg>,
    /// Contiguous byte ranges in `text` separated by non-searchable objects.
    runs: Vec<Range<usize>>,
}

impl SearchableFlat {
    fn from_code(text: &str) -> Self {
        let segs = if text.is_empty() {
            Vec::new()
        } else {
            vec![FlatSeg::Plain {
                search: 0..text.len(),
                flat_start: 0,
            }]
        };
        let runs = if text.is_empty() {
            Vec::new()
        } else {
            vec![0..text.len()]
        };
        Self {
            text: text.to_string(),
            segs,
            runs,
        }
    }

    fn from_flat(flat: &Flat) -> Self {
        let mut only_images = true;
        let mut any_img = false;
        {
            let mut objs = flat.objects().peekable();
            for (i, c) in flat.text.char_indices() {
                if let Some((_, atom)) = objs.next_if(|&(at, _)| at == i) {
                    if matches!(atom, Inline::Raw { source } if marklore_core::images::parse_inline_image(source).is_some()) {
                        any_img = true;
                    } else {
                        only_images = false;
                        break;
                    }
                } else if c != ' ' && c != '\n' {
                    only_images = false;
                    break;
                }
            }
        }
        let show_img_captions = only_images && any_img;

        let mut text = String::with_capacity(flat.text.len());
        let mut segs: Vec<FlatSeg> = Vec::new();
        let mut runs: Vec<Range<usize>> = Vec::new();
        let mut objects = flat.objects().peekable();
        let mut plain_search_start: Option<usize> = None;
        let mut plain_flat_start = 0usize;
        let mut run_start = 0usize;

        let flush_plain = |text: &str,
                           segs: &mut Vec<FlatSeg>,
                           s_start: &mut Option<usize>,
                           f_start: usize| {
            if let Some(start) = s_start.take() {
                if start < text.len() {
                    segs.push(FlatSeg::Plain {
                        search: start..text.len(),
                        flat_start: f_start,
                    });
                }
            }
        };
        let flush_run = |text: &str, runs: &mut Vec<Range<usize>>, r_start: &mut usize| {
            if *r_start < text.len() {
                runs.push(*r_start..text.len());
            }
            *r_start = text.len();
        };

        for (i, c) in flat.text.char_indices() {
            if let Some((_, atom)) = objects.next_if(|&(at, _)| at == i) {
                flush_plain(&text, &mut segs, &mut plain_search_start, plain_flat_start);
                match atom {
                    Inline::Code { text: code, .. } => {
                        let clean = code.replace('\n', " ");
                        if !clean.is_empty() {
                            let s0 = text.len();
                            text.push_str(&clean);
                            segs.push(FlatSeg::Atom {
                                search: s0..text.len(),
                                flat_at: i,
                            });
                        } else {
                            flush_run(&text, &mut runs, &mut run_start);
                        }
                    }
                    Inline::Link { children, .. } => {
                        let clean = plain(children).replace('\n', " ");
                        if !clean.is_empty() {
                            let s0 = text.len();
                            text.push_str(&clean);
                            segs.push(FlatSeg::Atom {
                                search: s0..text.len(),
                                flat_at: i,
                            });
                        } else {
                            flush_run(&text, &mut runs, &mut run_start);
                        }
                    }
                    Inline::Raw { source } if show_img_captions => {
                        if let Some(cap) = marklore_core::images::parse_inline_image(source)
                            .and_then(|s| crate::images::caption::normalize_caption(s.title.as_deref()))
                        {
                            let s0 = text.len();
                            text.push_str(&cap);
                            segs.push(FlatSeg::Atom {
                                search: s0..text.len(),
                                flat_at: i,
                            });
                        } else {
                            flush_run(&text, &mut runs, &mut run_start);
                        }
                    }
                    _ => {
                        flush_run(&text, &mut runs, &mut run_start);
                    }
                }
            } else {
                if plain_search_start.is_none() {
                    plain_search_start = Some(text.len());
                    plain_flat_start = i;
                }
                text.push(if c == '\n' { ' ' } else { c });
            }
        }
        flush_plain(&text, &mut segs, &mut plain_search_start, plain_flat_start);
        flush_run(&text, &mut runs, &mut run_start);
        Self { text, segs, runs }
    }

    fn find_hits(&self, query: &CompiledQuery, limit: usize) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        for run in &self.runs {
            let remaining = limit.saturating_sub(out.len());
            if remaining == 0 {
                break;
            }
            for hit in query.find_in(&self.text[run.clone()], remaining) {
                out.push((run.start + hit.start)..(run.start + hit.end));
            }
        }
        out
    }

    fn map_hit(&self, hit: Range<usize>) -> Option<(Range<usize>, Vec<HitSpan>)> {
        let mut spans = Vec::new();
        let mut min_flat = usize::MAX;
        let mut max_flat = 0usize;

        for seg in &self.segs {
            match seg {
                FlatSeg::Plain { search, flat_start } => {
                    let a = hit.start.max(search.start);
                    let b = hit.end.min(search.end);
                    if a < b {
                        let fa = *flat_start + (a - search.start);
                        let fb = *flat_start + (b - search.start);
                        min_flat = min_flat.min(fa);
                        max_flat = max_flat.max(fb);
                        spans.push(HitSpan::Flat(fa..fb));
                    }
                }
                FlatSeg::Atom { search, flat_at } => {
                    let a = hit.start.max(search.start);
                    let b = hit.end.min(search.end);
                    if a < b {
                        min_flat = min_flat.min(*flat_at);
                        max_flat = max_flat.max(*flat_at + ATOM.len_utf8());
                        spans.push(HitSpan::Atom {
                            flat_at: *flat_at,
                            sub: (a - search.start)..(b - search.start),
                        });
                    }
                }
            }
        }
        if spans.is_empty() {
            None
        } else {
            Some((min_flat..max_flat, spans))
        }
    }
}

enum IndexedUnit {
    Text {
        path: TextPath,
        searchable: SearchableFlat,
    },
    /// The title of an entry of an index list.
    IndexTitle {
        path: TextPath,
        slot: usize,
        text: String,
    },
    /// A text of a raw block, by its number there (`rawview::RawTexts`).
    RawText {
        path: TextPath,
        slot: usize,
        searchable: SearchableFlat,
    },
}

pub(crate) struct FindIndex {
    doc_rev: u64,
    blocks: Vec<Option<Vec<IndexedUnit>>>,
}

impl FindIndex {
    pub(crate) fn new(doc_rev: u64, num_blocks: usize) -> Self {
        Self {
            doc_rev,
            blocks: (0..num_blocks).map(|_| None).collect(),
        }
    }

    fn sync(&mut self, doc_rev: u64, num_blocks: usize) {
        if self.doc_rev != doc_rev || self.blocks.len() != num_blocks {
            self.doc_rev = doc_rev;
            self.blocks = (0..num_blocks).map(|_| None).collect();
        }
    }

    fn get_or_build(&mut self, doc: &marklore_core::Document, block_ix: usize) -> &[IndexedUnit] {
        if self.blocks[block_ix].is_none() {
            let mut out = Vec::new();
            if let Some(entry) = doc.blocks.get(block_ix) {
                marklore_core::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
                    collect_block_units(&entry.block, &TextPath::top(block_ix), &mut out);
                });
            }
            self.blocks[block_ix] = Some(out);
        }
        self.blocks[block_ix].as_deref().unwrap_or(&[])
    }
}

fn collect_block_units(block: &Block, path: &TextPath, out: &mut Vec<IndexedUnit>) {
    match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
            let flat = Flat::from_inlines(inlines);
            out.push(IndexedUnit::Text {
                path: path.clone(),
                searchable: SearchableFlat::from_flat(&flat),
            });
        }
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut p = path.clone();
                    p.steps.push(marklore_core::edit::Step::List(i, c));
                    collect_block_units(child, &p, out);
                }
            }
        }
        Block::Quote(children) => {
            for (i, child) in children.iter().enumerate() {
                let mut p = path.clone();
                p.steps.push(marklore_core::edit::Step::Quote(i));
                collect_block_units(child, &p, out);
            }
        }
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut p = path.clone();
                p.steps.push(marklore_core::edit::Step::Details(i));
                collect_block_units(child, &p, out);
            }
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = path.clone();
                    p.steps.push(marklore_core::edit::Step::Column(c, i));
                    collect_block_units(child, &p, out);
                }
            }
        }
        Block::MathDisplay { .. } => {}
        Block::Raw { kind: marklore_core::RawKind::Code, source, .. }
            if marklore_core::codeblock::parse(source).is_some() =>
        {
            let cb = marklore_core::codeblock::parse(source).unwrap();
            out.push(IndexedUnit::Text {
                path: path.clone(),
                searchable: SearchableFlat::from_code(&cb.text),
            });
        }
        Block::Raw { kind: marklore_core::RawKind::Table, source, .. }
            if marklore_core::cell::grid(source).is_some_and(|g| g.editable) =>
        {
            let grid = marklore_core::cell::grid(source).unwrap();
            for (r, row) in grid.cells.iter().enumerate() {
                for (c, inlines) in row.iter().enumerate() {
                    out.push(IndexedUnit::Text {
                        path: TextPath { cell: Some((r, c)), ..path.clone() },
                        searchable: SearchableFlat::from_flat(&Flat::from_inlines(inlines)),
                    });
                }
            }
        }
        Block::Raw { kind: marklore_core::RawKind::IndexRun, source, .. } => {
            fn walk_entries(
                scan: &marklore_core::index_list::IndexScan,
                ei: usize,
                path: &TextPath,
                ord: &mut usize,
                out: &mut Vec<IndexedUnit>,
            ) {
                let entry = &scan.entries[ei];
                out.push(IndexedUnit::IndexTitle {
                    path: path.clone(),
                    slot: *ord,
                    text: entry.title.clone(),
                });
                *ord += 1;
                for &ch in &entry.children {
                    walk_entries(scan, ch, path, ord, out);
                }
            }
            let scan = marklore_core::index_list::scan_index(source);
            let mut ord = 0usize;
            for run in &scan.runs {
                for &r in &run.roots {
                    walk_entries(&scan, r, path, &mut ord, out);
                }
            }
        }
        Block::Raw { kind, source, .. } => {
            // A line of images is a text of the note, written as HTML or not.
            if *kind == marklore_core::RawKind::Html
                && let Some((images, _)) = marklore_core::imglayout::html_image_line_inlines(source)
            {
                out.push(IndexedUnit::Text { path: path.clone(), searchable: SearchableFlat::from_flat(&Flat::from_inlines(&images)) });
                return;
            }
            let texts = rawview::raw_texts_cached(*kind, source);
            // A formula of its own is drawn as a picture, with no letters to show a hit on.
            out.extend(texts.in_order().filter(|(_, text)| text.kind != HtmlSlotKind::Math).map(|(slot, text)| {
                let searchable = match text.kind {
                    HtmlSlotKind::Code => SearchableFlat::from_code(&text.flat.text),
                    _ => SearchableFlat::from_flat(&text.flat),
                };
                IndexedUnit::RawText { path: path.clone(), slot, searchable }
            }));
        }
    }
}

/// Searches `doc` using `index`, returning `(matches, capped)`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn search_document(
    doc: &marklore_core::Document,
    doc_rev: u64,
    index: &mut FindIndex,
    query: &str,
    case_sensitive: bool,
) -> (Vec<FindMatch>, bool) {
    let compiled = CompiledQuery::compile(
        query,
        FindOptions {
            case_sensitive,
            whole_word: false,
            regex: false,
        },
    );
    search_document_with(doc, doc_rev, index, &compiled, crate::find::MAX_MATCHES)
}

pub(crate) fn search_document_with(
    doc: &marklore_core::Document,
    doc_rev: u64,
    index: &mut FindIndex,
    query: &CompiledQuery,
    max_matches: usize,
) -> (Vec<FindMatch>, bool) {
    search_blocks_with(doc, doc_rev, index, 0..doc.blocks.len(), query, max_matches)
}

pub(crate) fn search_blocks_with(
    doc: &marklore_core::Document,
    doc_rev: u64,
    index: &mut FindIndex,
    blocks: impl IntoIterator<Item = usize>,
    query: &CompiledQuery,
    max_matches: usize,
) -> (Vec<FindMatch>, bool) {
    index.sync(doc_rev, doc.blocks.len());
    if matches!(query, CompiledQuery::Empty | CompiledQuery::InvalidRegex) {
        return (Vec::new(), false);
    }
    let mut matches = Vec::new();
    let mut capped = false;
    'outer: for block_ix in blocks {
        if block_ix >= doc.blocks.len() {
            continue;
        }
        let units = index.get_or_build(doc, block_ix);
        for unit in units {
            let remaining = max_matches.saturating_add(1).saturating_sub(matches.len());
            if remaining == 0 {
                capped = true;
                break 'outer;
            }
            match unit {
                IndexedUnit::Text { path, searchable } => {
                    for hit in searchable.find_hits(query, remaining) {
                        if let Some((flat_range, spans)) = searchable.map_hit(hit) {
                            matches.push(FindMatch {
                                block: block_ix,
                                loc: MatchLocation::Text {
                                    path: path.clone(),
                                    flat_range,
                                    spans,
                                },
                            });
                            if matches.len() > max_matches {
                                capped = true;
                                break 'outer;
                            }
                        }
                    }
                }
                IndexedUnit::IndexTitle { path, slot, text } => {
                    for hit in query.find_in(text, remaining) {
                        matches.push(FindMatch {
                            block: block_ix,
                            loc: MatchLocation::Raw {
                                path: path.clone(),
                                slot: *slot,
                                spans: vec![HitSpan::Flat(hit)],
                            },
                        });
                        if matches.len() > max_matches {
                            capped = true;
                            break 'outer;
                        }
                    }
                }
                IndexedUnit::RawText { path, slot, searchable } => {
                    for hit in searchable.find_hits(query, remaining) {
                        if let Some((_, spans)) = searchable.map_hit(hit) {
                            matches.push(FindMatch {
                                block: block_ix,
                                loc: MatchLocation::Raw {
                                    path: path.clone(),
                                    slot: *slot,
                                    spans,
                                },
                            });
                            if matches.len() > max_matches {
                                capped = true;
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
    }
    if matches.len() > max_matches {
        matches.truncate(max_matches);
        capped = true;
    }
    (matches, capped)
}

/// Replaces `from..to` in `flat` with `replacement`, preserving the inline marks,
/// link metadata, and HTML marks of the replaced span. Returns `false` if the
/// range is invalid or contains an atomic inline object (`ATOM`).
pub fn replace_flat_range(flat: &mut Flat, from: usize, to: usize, replacement: &str) -> bool {
    if from >= to
        || to > flat.text.len()
        || !flat.text.is_char_boundary(from)
        || !flat.text.is_char_boundary(to)
    {
        return false;
    }
    if flat.objects().any(|(at, _)| at >= from && at < to) {
        return false;
    }
    let clean = replacement.replace(['\r', '\n'], " ");
    let probe = flat.next(from).min(to);
    let marks = flat.marks_at(probe);
    let link = flat.link_at_byte(from).cloned();
    let html = flat.html_marks_at_byte(from).to_vec();

    let tail = flat.split_off(to);
    flat.delete(from, to);
    if !clean.is_empty() {
        let piece = Flat::text_piece(&clean, marks, link, html);
        flat.append(&piece);
    }
    flat.append(&tail);
    let _ = ATOM;
    true
}

/// Builds a single contiguous replacement `(span, replacement_text, new_caret)`
/// for Replace All in Source mode so the whole operation is one undo step.
pub fn build_source_replace_all(
    text: &str,
    hits: &[Range<usize>],
    query: &CompiledQuery,
    template: &str,
    eol: &str,
) -> Option<(Range<usize>, String, usize)> {
    let first = hits.first()?;
    let last = hits.last()?;
    let span = first.start..last.end;
    let mut out = String::with_capacity(span.len());
    let mut cursor = span.start;
    for hit in hits {
        if hit.start < cursor || hit.end > span.end {
            continue;
        }
        out.push_str(&text[cursor..hit.start]);
        let expanded = query.expand_replacement(&text[hit.clone()], template);
        let normalized = if expanded.contains(['\n', '\r']) {
            let u = expanded.replace("\r\n", "\n").replace('\r', "\n");
            if eol == "\n" { u } else { u.replace('\n', eol) }
        } else {
            expanded
        };
        out.push_str(&normalized);
        cursor = hit.end;
    }
    let caret = span.start + out.len();
    Some((span, out, caret))
}

#[cfg(test)]
mod tests {
    use super::*;
    use marklore_core::edit::Flat;
    use marklore_core::{Document, Inline, Marks};

    #[test]
    fn whole_word_matches_boundaries_across_ascii_unicode_and_cjk() {
        let q = CompiledQuery::compile(
            "cat",
            FindOptions {
                case_sensitive: false,
                whole_word: true,
                regex: false,
            },
        );
        let hay = "scat cat catalog cat_2 Cat! 中文cat中文";
        assert_eq!(q.find_in(hay, 10), vec![5..8, 23..26]);

        let q_cjk = CompiledQuery::compile(
            "测试",
            FindOptions {
                case_sensitive: false,
                whole_word: true,
                regex: false,
            },
        );
        assert_eq!(q_cjk.find_in("测试 测试员 (测试)", 10), vec![0..6, 18..24]);
    }

    #[test]
    fn regex_search_multiline_empty_match_guard_and_invalid_pattern() {
        let bad = CompiledQuery::compile(
            "[unclosed",
            FindOptions {
                case_sensitive: false,
                whole_word: false,
                regex: true,
            },
        );
        assert!(bad.is_invalid());
        assert!(bad.find_in("abc", 10).is_empty());

        let q = CompiledQuery::compile(
            r"^Item\s+(\d+)$",
            FindOptions {
                case_sensitive: false,
                whole_word: false,
                regex: true,
            },
        );
        assert_eq!(q.find_in("item 1\nother\nITEM 22", 10), vec![0..6, 13..20]);

        // Zero-length matches advance instead of looping forever.
        let empty = CompiledQuery::compile(
            "a*",
            FindOptions {
                case_sensitive: false,
                whole_word: false,
                regex: true,
            },
        );
        assert_eq!(empty.find_in("baab", 10), vec![1..3]);

        // Preserves fullwidth vs halfwidth distinction.
        let width = CompiledQuery::compile(
            "abc",
            FindOptions {
                case_sensitive: false,
                whole_word: false,
                regex: true,
            },
        );
        assert!(width.find_in("ａｂｃ", 10).is_empty());
    }

    #[test]
    fn regex_whole_word_skips_partial_tokens() {
        let q = CompiledQuery::compile(
            r"f[a-z]+",
            FindOptions {
                case_sensitive: false,
                whole_word: true,
                regex: true,
            },
        );
        assert_eq!(q.find_in("afoo foo foo_1 foo!", 10), vec![5..8, 15..18]);
    }

    #[test]
    fn expand_replacement_supports_js_captures_and_literal_escape() {
        let re = CompiledQuery::compile(
            r"(\w+)-(\d+)",
            FindOptions {
                case_sensitive: true,
                whole_word: false,
                regex: true,
            },
        );
        assert_eq!(re.expand_replacement("item-42", "$2:$1 ($&) $$"), "42:item (item-42) $");

        let lit = CompiledQuery::compile("item-42", FindOptions::default());
        assert_eq!(lit.expand_replacement("item-42", "$1"), "$1");
    }

    #[test]
    fn replace_flat_range_preserves_marks_and_links() {
        let mut doc = Document::open("See **bold hit** and [link hit](https://example.com)!\n");
        let p = marklore_core::edit::TextPath::top(0);
        let mut flat = doc.flat(&p).unwrap();
        // Bold "hit" is at 9..12; link "hit" is at 22..25.
        assert!(replace_flat_range(&mut flat, 22, 25, "REPL"));
        assert!(replace_flat_range(&mut flat, 9, 12, "MATCH"));
        doc.set_flat(&p, &flat);
        assert_eq!(
            doc.save(),
            "See **bold MATCH** and [link REPL](https://example.com)!\n"
        );
        // Verify bold mark survived on replaced slice.
        let flat2 = Flat::from_inlines(&match &doc.blocks[0].block {
            marklore_core::Block::Paragraph(inlines) => inlines.clone(),
            _ => unreachable!(),
        });
        assert_eq!(
            flat2.marks_at(10),
            Marks {
                strong: true,
                ..Marks::default()
            }
        );
        let _ = Inline::SoftBreak;
    }

    #[test]
    fn build_source_replace_all_produces_one_contiguous_splice() {
        let src = "foo 1\r\nfoo 2\r\nbar\r\n";
        let q = CompiledQuery::compile(
            r"foo (\d+)",
            FindOptions {
                case_sensitive: true,
                whole_word: false,
                regex: true,
            },
        );
        let hits = q.find_in(src, 100);
        let (span, repl, caret) = build_source_replace_all(src, &hits, &q, "[$1]", "\r\n").unwrap();
        let mut edited = src.to_string();
        edited.replace_range(span, &repl);
        assert_eq!(edited, "[1]\r\n[2]\r\nbar\r\n");
        assert_eq!(caret, "[1]\r\n[2]".len());
    }

    #[test]
    fn find_matches_block_and_html_image_captions_only() {
        let md = concat!(
            "![alt](a.png \"孤独图注\")\n\n",
            "<p align=\"right\"><img src=\"a.png\" title=\"右对齐说明\"></p>\n\n",
            "![R][r]\n\n",
            "| Col |\n| --- |\n| ![C](a.png \"单元格图注\") |\n\n",
            "文字 ![icon](x.svg \"行内提示\") 结束。\n\n",
            "[r]: a.png \"引用图注\"\n",
        );
        let doc = Document::open(md);
        let mut idx = FindIndex::new(1, doc.blocks.len());
        for (q, want_block) in [("孤独图注", 0), ("右对齐说明", 1), ("引用图注", 2), ("单元格图注", 3)] {
            let (hits, _) = search_document(&doc, 1, &mut idx, q, false);
            assert!(
                hits.iter().any(|h| h.path().block == want_block),
                "expected hit in block {want_block} for {q:?}, got {} hits",
                hits.len()
            );
        }
        let (inline_hits, _) = search_document(&doc, 1, &mut idx, "行内提示", false);
        assert!(inline_hits.is_empty(), "inline icon title must not be indexed");
    }
}
