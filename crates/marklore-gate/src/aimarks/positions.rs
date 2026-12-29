//! Maps the gate's flat rich-text offsets to the Markdown anchors on disk.

use std::collections::HashMap;
use std::ops::Range;

use marklore_core::edit::{ATOM, Caret, Step, TextPath};
use marklore_core::quote::{MAX_QUOTE_DEPTH, quote_inner, quote_places};
use marklore_core::rawview::{self, HtmlSlotKind, RawView};
use marklore_core::{Block, Document, RawKind};
use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};

pub(super) struct Positions {
    pub text: String,
    pub(super) blocks: Vec<Option<Range<usize>>>,
    mapped: HashMap<usize, Vec<Leaf>>,
    raw_mapped: HashMap<usize, Vec<RawLeaf>>,
}

struct Leaf {
    path: TextPath,
    glyphs: Vec<(Range<usize>, Range<usize>)>,
}

/// A character a reader sees and the source it is written as.
type Glyph = (char, Range<usize>);

/// A block's source as it is read: the running text, and beside it the
/// blocks whose text is shown as written.
#[derive(Default)]
struct Source {
    text: Vec<Glyph>,
    apart: Vec<Apart>,
}

/// Text that is no part of the running text; `at` is its place there.
struct Apart {
    kind: ApartKind,
    at: usize,
    glyphs: Vec<Glyph>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApartKind {
    Code,
    /// Any formula the parser takes for a display formula. One that stands
    /// in a line of text is an atom of the running text as well.
    Formula,
    Summary,
}

impl Source {
    /// Adds what a part of this source was read as, each range `placed`.
    fn append(&mut self, part: Source, placed: impl Fn(Range<usize>) -> Range<usize>) {
        let at = self.text.len();
        self.text.extend(part.text.into_iter().map(|(c, r)| (c, placed(r))));
        for apart in part.apart {
            self.apart.push(Apart {
                kind: apart.kind,
                at: at + apart.at,
                glyphs: apart.glyphs.into_iter().map(|(c, r)| (c, placed(r))).collect(),
            });
        }
    }

    /// The running text with code and summaries where they stand.
    fn in_place(self) -> Vec<Glyph> {
        let mut out = Vec::with_capacity(self.text.len());
        let mut from = 0;
        for apart in self.apart.into_iter().filter(|a| a.kind != ApartKind::Formula) {
            out.extend_from_slice(&self.text[from..apart.at]);
            from = apart.at;
            out.extend(apart.glyphs);
        }
        out.extend_from_slice(&self.text[from..]);
        out
    }
}

/// How the text at `path` stands in the source, when it is not running text.
fn apart_kind(doc: &Document, path: &TextPath) -> Option<ApartKind> {
    if path.cell.is_some() {
        return None;
    }
    match doc.node(path) {
        Some(Block::MathDisplay { .. }) => Some(ApartKind::Formula),
        Some(Block::Raw { kind: RawKind::Code, .. }) => Some(ApartKind::Code),
        _ => marklore_core::details::is_details_summary(doc, path).then_some(ApartKind::Summary),
    }
}

struct RawLeaf {
    path: TextPath,
    slot: usize,
    glyphs: Vec<(Range<usize>, Range<usize>)>,
}

impl Positions {
    pub fn new(doc: &Document) -> Self {
        let text = doc.save();
        // Re-read the saved Markdown for current slot offsets. The original
        // slots are deliberately retained by the editor to preserve bytes.
        let saved = Document::open(&text);
        let starts = crate::modes::slot_offsets(&saved, text.len());
        let blocks = doc.blocks.iter().enumerate().map(|(i, entry)| {
            let slot = saved.blocks.get(i)?.origin?;
            let saved = saved.slots().get(slot)?;
            let start = *starts.get(slot)?;
            let end = start + saved.text.as_ref()?.len();
            (entry.block == saved.node).then_some(start..end)
        }).collect();
        Self { text, blocks, mapped: HashMap::new(), raw_mapped: HashMap::new() }
    }

    fn leaves(&mut self, doc: &Document, block: usize) -> &[Leaf] {
        let Some(span) = self.blocks.get(block).and_then(Clone::clone) else { return &[] };
        let text = &self.text;
        self.mapped.entry(block).or_insert_with(|| {
            let paths = editable_paths_in(doc, block);
            if paths.is_empty() {
                return Vec::new();
            }
            if paths.iter().all(|p| p.cell.is_some()) {
                let cells = table_cell_glyphs(&text[span.clone()]);
                return paths.into_iter().filter_map(|path| {
                    let (r, c) = path.cell?;
                    let flat = doc.flat(&path)?;
                    let cell_glyphs = cells.get(r).and_then(|row| row.get(c))?;
                    let map = match_glyphs(&flat.text, cell_glyphs, span.start, 0).0;
                    Some(Leaf { path, glyphs: map })
                }).collect();
            }
            let source = if matches!(
                doc.blocks.get(block).map(|e| &e.block),
                Some(Block::Columns(_))
            ) {
                read_columns(&text[span.clone()])
            } else {
                read_source(&text[span.clone()], 0)
            };
            let mut next = 0;
            let mut taken = 0;
            paths.into_iter().filter_map(|path| {
                let Some(kind) = apart_kind(doc, &path) else {
                    let flat = doc.flat(&path)?;
                    let (map, advanced) = match_glyphs(&flat.text, &source.text, span.start, next);
                    next = advanced;
                    return Some(Leaf { path, glyphs: map });
                };
                // A formula before `next` was an atom of the text before it.
                taken += source.apart[taken..].iter().position(|a| {
                    a.kind == kind && (kind != ApartKind::Formula || a.at >= next)
                })?;
                let apart = &source.apart[taken];
                taken += 1;
                // The text after it goes on from where it stands.
                next = apart.at + usize::from(kind == ApartKind::Formula);
                let flat = doc.flat(&path)?;
                let map = match_glyphs(&flat.text, &apart.glyphs, span.start, 0).0;
                Some(Leaf { path, glyphs: map })
            }).collect()
        })
    }

    fn raw_leaves(&mut self, doc: &Document, block: usize) -> &[RawLeaf] {
        let Some(span) = self.blocks.get(block).and_then(Clone::clone) else { return &[] };
        let text = &self.text;
        self.raw_mapped.entry(block).or_insert_with(|| {
            let Some(entry) = doc.blocks.get(block) else {
                return Vec::new();
            };
            let root_slice = &text[span.clone()];
            let root_places: Vec<usize> = (span.start..=span.end).collect();
            let mut out = Vec::new();
            walk_raw_with_places(
                doc,
                &entry.block,
                &TextPath::top(block),
                root_slice,
                &root_places,
                &mut |path, kind, source, raw_slice, raw_places| {
                    let glyphs: Vec<Glyph> = raw_block_glyphs(kind, raw_slice)
                        .into_iter()
                        .filter_map(|(c, r)| {
                            let s = raw_places.get(r.start).copied()?;
                            let e_ix = r.end.max(r.start + 1).saturating_sub(1);
                            let e = raw_places.get(e_ix).copied().map_or(s, |p| p + 1).max(s);
                            Some((c, s..e))
                        })
                        .collect();
                    let texts = marklore_core::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
                        rawview::raw_texts_cached(kind, source)
                    });
                    let mut next = 0;
                    for (slot, text) in texts.in_order() {
                        // A formula of its own is drawn as a picture, with no letters to mark.
                        if !text.written || text.flat.text.is_empty() || text.kind == HtmlSlotKind::Math {
                            continue;
                        }
                        let (map, advanced) = align_segment(&text.flat.text, &glyphs, 0, next);
                        next = advanced;
                        if !map.is_empty() {
                            out.push(RawLeaf { path: path.clone(), slot, glyphs: map });
                        }
                    }
                },
            );
            out
        })
    }

    /// Where the items of the list at `block` stand, each from its marker to the next item's, and
    /// the text parts of each: the slices between the starts of the blocks in it at any depth,
    /// with trailing line breaks trimmed so blank lines between them belong to none.
    pub fn list_items(&self, block: usize) -> (Vec<Range<usize>>, Vec<Vec<Range<usize>>>) {
        let Some(span) = self.blocks.get(block).and_then(Clone::clone) else {
            return (Vec::new(), Vec::new());
        };
        let text = &self.text[span.clone()];
        let masked = marklore_core::read::mask_formulas(text);
        let src = masked.as_deref().unwrap_or(text);
        let mut starts = Vec::new();
        let mut cuts = Vec::new();
        let mut depth = 0usize;
        for (event, range) in Parser::new_ext(src, marklore_core::read::options()).into_offset_iter() {
            match event {
                Event::Start(tag) => {
                    if matches!(
                        tag,
                        Tag::Item
                            | Tag::Paragraph
                            | Tag::Heading { .. }
                            | Tag::BlockQuote(_)
                            | Tag::CodeBlock(_)
                            | Tag::HtmlBlock
                            | Tag::Table(_)
                    ) {
                        let abs = span.start + range.start;
                        if depth == 1 {
                            starts.push(abs);
                        }
                        let line_start = self.text[span.start..abs]
                            .rfind('\n')
                            .map_or(span.start, |k| span.start + k + 1);
                        cuts.push(line_start);
                    }
                    depth += 1;
                }
                Event::End(tag) => {
                    depth -= 1;
                    if matches!(tag, TagEnd::Item) {
                        cuts.push((span.start + range.end).min(span.end));
                    }
                }
                _ => {}
            }
        }
        cuts.push(span.end);
        cuts.sort_unstable();
        cuts.dedup();
        let ends: Vec<usize> = starts.iter().skip(1).copied().chain([span.end]).collect();
        let places: Vec<Range<usize>> = starts.into_iter().zip(ends).map(|(start, end)| start..end).collect();
        let parts: Vec<Vec<Range<usize>>> = places
            .iter()
            .map(|place| {
                let mut item_cuts: Vec<usize> = cuts
                    .iter()
                    .copied()
                    .filter(|&c| place.start <= c && c <= place.end)
                    .collect();
                if item_cuts.first() != Some(&place.start) {
                    item_cuts.insert(0, place.start);
                }
                if item_cuts.last() != Some(&place.end) {
                    item_cuts.push(place.end);
                }
                item_cuts
                    .windows(2)
                    .filter_map(|w| {
                        let end = w[0] + self.text[w[0]..w[1]].trim_end_matches('\n').len();
                        (w[0] < end).then_some(w[0]..end)
                    })
                    .collect()
            })
            .collect();
        (places, parts)
    }

    pub fn selected(&mut self, doc: &Document, a: &Caret, b: &Caret) -> Option<Range<usize>> {
        let first = self.leaves(doc, a.path.block).iter().find(|l| l.path == a.path)?;
        let start = first.glyphs.iter().find(|(r, _)| r.start >= a.at)
            .map(|(_, s)| s.start).or_else(|| first.glyphs.last().map(|(_, s)| s.end))?;
        let last = self.leaves(doc, b.path.block).iter().find(|l| l.path == b.path)?;
        let end = last.glyphs.iter().rev().find(|(r, _)| r.end <= b.at)
            .map(|(_, s)| s.end).or_else(|| last.glyphs.first().map(|(_, s)| s.start))?;
        (start < end).then_some(start..end)
    }

    pub fn rich(&mut self, doc: &Document, span: Range<usize>) -> Vec<(TextPath, Range<usize>)> {
        let blocks = self.blocks.iter().enumerate().filter_map(|(i, r)| {
            r.as_ref().filter(|r| r.start < span.end && span.start < r.end).map(|_| i)
        }).collect::<Vec<_>>();
        let mut found = Vec::new();
        for block in blocks {
            for leaf in self.leaves(doc, block) {
                let mut covered = leaf.glyphs.iter().filter(|(_, source)| {
                    source.start < span.end && span.start < source.end
                });
                if let Some((first, _)) = covered.next() {
                    let end = covered.next_back().map_or(first.end, |(last, _)| last.end);
                    found.push((leaf.path.clone(), first.start..end));
                }
            }
        }
        found
    }

    pub fn raw_rich(&mut self, doc: &Document, span: Range<usize>) -> Vec<(TextPath, usize, Range<usize>)> {
        let blocks = self.blocks.iter().enumerate().filter_map(|(i, r)| {
            r.as_ref().filter(|r| r.start < span.end && span.start < r.end).map(|_| i)
        }).collect::<Vec<_>>();
        let mut found = Vec::new();
        for block in blocks {
            for leaf in self.raw_leaves(doc, block) {
                let mut covered = leaf.glyphs.iter().filter(|(_, source)| {
                    source.start < span.end && span.start < source.end
                });
                if let Some((first, _)) = covered.next() {
                    let end = covered.next_back().map_or(first.end, |(last, _)| last.end);
                    found.push((leaf.path.clone(), leaf.slot, first.start..end));
                }
            }
        }
        found
    }
}

fn editable_paths_in(doc: &Document, block: usize) -> Vec<TextPath> {
    let mut out = Vec::new();
    if let Some(entry) = doc.blocks.get(block) {
        collect_editable(doc, &entry.block, &TextPath::top(block), &mut out);
    }
    out
}

fn collect_editable(doc: &Document, block: &Block, base: &TextPath, out: &mut Vec<TextPath>) {
    match block {
        Block::Paragraph(_) | Block::Heading { .. } | Block::MathDisplay { .. }
        | Block::Raw { kind: RawKind::Code, .. } => out.push(base.clone()),
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::List(i, c));
                    collect_editable(doc, child, &p, out);
                }
            }
        }
        Block::Quote(children) => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Quote(i));
                collect_editable(doc, child, &p, out);
            }
        }
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Details(i));
                collect_editable(doc, child, &p, out);
            }
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Column(c, i));
                    collect_editable(doc, child, &p, out);
                }
            }
        }
        Block::Raw { kind: RawKind::Html, source } if marklore_core::imglayout::is_html_image_line(source) => {
            out.push(base.clone());
        }
        Block::Raw { kind: RawKind::Table, .. } => {
            if let Some((rows, cols)) = doc.table_cells(base) {
                for r in 0..rows {
                    for c in 0..cols {
                        out.push(TextPath { cell: Some((r, c)), ..base.clone() });
                    }
                }
            }
        }
        _ => {}
    }
}

fn map_places(outer: &[usize], raw: &str, inner: &str, start: usize) -> Vec<usize> {
    quote_places(raw, inner, start)
        .into_iter()
        .map(|p| outer.get(p).copied().unwrap_or_else(|| outer.last().copied().unwrap_or(0)))
        .collect()
}

fn find_slice_places(slice: &str, places: &[usize], needle: &str, search_from: &mut usize) -> Option<(usize, usize, Vec<usize>)> {
    if let Some(rel) = slice[*search_from..].find(needle) {
        let at = *search_from + rel;
        let end = at + needle.len();
        *search_from = end;
        return Some((at, end, places[at..=end].to_vec()));
    }
    // Line-by-line fallback for blocks whose container indentation was stripped (e.g. list items).
    let first_line = needle.split('\n').next()?.trim_end_matches('\r');
    if first_line.is_empty() {
        return None;
    }
    let rel = slice[*search_from..].find(first_line)?;
    let at = *search_from + rel;
    let lines_wanted = needle.split('\n').count();
    let mut end = at;
    let mut seen = 1usize;
    while seen < lines_wanted {
        if let Some(nl) = slice[end..].find('\n') {
            end += nl + 1;
            seen += 1;
        } else {
            return None;
        }
    }
    if let Some(nl) = slice[end..].find('\n') {
        end += nl;
    } else {
        end = slice.len();
    }
    let outer = &slice[at..end];
    let mapped = map_places(places, outer, needle, at);
    *search_from = end;
    Some((at, end, mapped))
}

fn walk_raw_with_places(
    doc: &Document,
    block: &Block,
    base: &TextPath,
    slice: &str,
    places: &[usize],
    visit: &mut impl FnMut(&TextPath, RawKind, &str, &str, &[usize]),
) {
    let mut search_from = 0usize;
    walk_raw_inner(doc, block, base, slice, places, &mut search_from, visit);
}

fn walk_raw_inner(
    doc: &Document,
    block: &Block,
    base: &TextPath,
    slice: &str,
    places: &[usize],
    search_from: &mut usize,
    visit: &mut impl FnMut(&TextPath, RawKind, &str, &str, &[usize]),
) {
    match block {
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::List(i, c));
                    walk_raw_inner(doc, child, &p, slice, places, search_from, visit);
                }
            }
        }
        Block::Quote(children) => {
            let masked = marklore_core::read::mask_formulas(slice);
            let src = masked.as_deref().unwrap_or(slice);
            let quote_range = Parser::new_ext(src, marklore_core::read::options())
                .into_offset_iter()
                .find_map(|(ev, r)| {
                    (r.start >= *search_from && matches!(ev, Event::Start(Tag::BlockQuote(_))))
                        .then_some(r)
                });
            if let Some(r) = quote_range {
                let start = r.start.min(slice.len());
                let end = r.end.min(slice.len());
                let line_start = slice[..start].rfind('\n').map_or(0, |k| k + 1);
                let raw = &slice[start..end];
                let inner = quote_inner(raw, start - line_start);
                let qplaces = map_places(places, raw, &inner, start);
                let mut inner_from = 0usize;
                for (i, child) in children.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Quote(i));
                    walk_raw_inner(doc, child, &p, &inner, &qplaces, &mut inner_from, visit);
                }
                *search_from = end;
            } else {
                for (i, child) in children.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Quote(i));
                    walk_raw_inner(doc, child, &p, slice, places, search_from, visit);
                }
            }
        }
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Details(i));
                walk_raw_inner(doc, child, &p, slice, places, search_from, visit);
            }
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Column(c, i));
                    walk_raw_inner(doc, child, &p, slice, places, search_from, visit);
                }
            }
        }
        Block::Raw { kind, source } => {
            let skip = *kind == RawKind::FrontMatter
                || (*kind == RawKind::Table && doc.table_cells(base).is_some())
                || (*kind == RawKind::Code && doc.is_code(base))
                || (*kind == RawKind::Html && marklore_core::imglayout::is_html_image_line(source))
                || (*kind == RawKind::Other && doc.is_footnote_def(base));
            if skip {
                return;
            }
            if base.steps.is_empty() || slice == source.as_str() {
                visit(base, *kind, source, slice, places);
                *search_from = slice.len();
            } else if let Some((_, _, mapped)) = find_slice_places(slice, places, source, search_from) {
                visit(base, *kind, source, source, &mapped);
            }
        }
        _ => {}
    }
}

fn char_matches(g: char, c: char) -> bool {
    g == c || (c.is_whitespace() && g.is_whitespace())
}

fn match_glyphs(
    flat_text: &str,
    glyphs: &[(char, Range<usize>)],
    base: usize,
    mut next: usize,
) -> (Vec<(Range<usize>, Range<usize>)>, usize) {
    let mut map = Vec::new();
    for (at, c) in flat_text.char_indices() {
        let matched = glyphs[next..].iter().take(16).position(|(g, _)| char_matches(*g, c));
        if let Some(i) = matched {
            let range = &glyphs[next + i].1;
            map.push((at..at + c.len_utf8(), base + range.start..base + range.end));
            next += i + 1;
        }
    }
    (map, next)
}

fn try_align_exact(
    seg_text: &str,
    glyphs: &[(char, Range<usize>)],
    base: usize,
    start: usize,
) -> Option<(Vec<(Range<usize>, Range<usize>)>, usize)> {
    let mut map = Vec::new();
    let mut next = start;
    for (at, c) in seg_text.char_indices() {
        let i = glyphs[next..].iter().take(16).position(|(g, _)| char_matches(*g, c))?;
        let range = &glyphs[next + i].1;
        map.push((at..at + c.len_utf8(), base + range.start..base + range.end));
        next += i + 1;
    }
    Some((map, next))
}

fn align_segment(
    seg_text: &str,
    glyphs: &[(char, Range<usize>)],
    base: usize,
    next: usize,
) -> (Vec<(Range<usize>, Range<usize>)>, usize) {
    let Some(first) = seg_text.chars().next() else {
        return (Vec::new(), next);
    };
    for start in next..glyphs.len() {
        if char_matches(glyphs[start].0, first)
            && let Some(found) = try_align_exact(seg_text, glyphs, base, start)
        {
            return found;
        }
    }
    match_glyphs(seg_text, glyphs, base, next)
}

/// `original` is `text` before its formulas were masked, byte for byte.
fn push_cmark_event_glyphs(
    text: &str,
    original: &str,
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
                } else if let Some(i) = text[from..range.end].find(c) {
                    let at = from + i;
                    from = at + c.len_utf8();
                    at..from
                } else {
                    range.clone()
                };
                let as_written = text.get(at.clone()).is_some_and(|s| s.len() == c.len_utf8() && s.starts_with(c));
                let c = original.get(at.clone()).filter(|_| as_written).and_then(|s| s.chars().next()).unwrap_or(c);
                out.push((c, at));
            }
        }
        Event::SoftBreak => out.push((' ', range)),
        Event::Start(Tag::Image { .. } | Tag::Link { link_type: LinkType::Autolink | LinkType::Email, .. }) => {
            *atom_end = range.end;
            out.push((ATOM, range));
        }
        Event::HardBreak | Event::InlineMath(_) | Event::DisplayMath(_) |
        Event::FootnoteReference(_) | Event::InlineHtml(_) => out.push((ATOM, range)),
        _ => {}
    }
}

fn source_glyphs(text: &str) -> Vec<Glyph> {
    read_source(text, 0).in_place()
}

/// Reads `text` as the note reader does: formulas in all their forms, a
/// quote by the lines inside it, a fold by its summary and its blocks.
fn read_source(text: &str, quote_depth: usize) -> Source {
    let mut out = Source::default();
    let mut code: Option<Vec<Glyph>> = None;
    let mut atom_end = 0;
    let masked = marklore_core::read::mask_formulas(text);
    let src = masked.as_deref().unwrap_or(text);
    for (event, range) in Parser::new_ext(src, marklore_core::read::options()).into_offset_iter() {
        if range.start < atom_end {
            continue;
        }
        match event {
            Event::Start(Tag::BlockQuote(_)) => {
                atom_end = range.end;
                if quote_depth < MAX_QUOTE_DEPTH {
                    let line_start = text[..range.start].rfind('\n').map_or(0, |k| k + 1);
                    let raw = &text[range.clone()];
                    let inner = quote_inner(raw, range.start - line_start);
                    let places = quote_places(raw, &inner, range.start);
                    out.append(read_source(&inner, quote_depth + 1), |r| {
                        places[r.start]..places[r.end.max(r.start + 1) - 1] + 1
                    });
                }
            }
            Event::Start(Tag::FootnoteDefinition(_)) => atom_end = range.end,
            Event::Start(Tag::HtmlBlock) => {
                let raw = text[range].trim_end_matches(['\r', '\n']);
                if let Some((head, summary, _)) = marklore_core::details::match_open(raw) {
                    let from = raw.as_ptr() as usize - text.as_ptr() as usize + head.len();
                    let glyphs = source_glyphs(&summary).into_iter()
                        .map(|(c, r)| (c, from + r.start..from + r.end)).collect();
                    out.apart.push(Apart { kind: ApartKind::Summary, at: out.text.len(), glyphs });
                }
            }
            Event::Start(Tag::CodeBlock(_)) => code = Some(Vec::new()),
            Event::End(TagEnd::CodeBlock) => {
                if let Some(glyphs) = code.take() {
                    out.apart.push(Apart { kind: ApartKind::Code, at: out.text.len(), glyphs });
                }
            }
            Event::DisplayMath(_) => {
                let glyphs = formula_glyphs(text, range.clone());
                out.apart.push(Apart { kind: ApartKind::Formula, at: out.text.len(), glyphs });
                out.text.push((ATOM, range));
            }
            event => match &mut code {
                Some(glyphs) => glyphs.extend(written_glyphs(text, range)),
                None => push_cmark_event_glyphs(src, text, event, range, &mut atom_end, &mut out.text),
            },
        }
    }
    out
}

/// The text of `range` as it is written, line ends as the editor has them.
fn written_glyphs(text: &str, range: Range<usize>) -> Vec<Glyph> {
    let at = range.start;
    text.get(range).unwrap_or_default().char_indices().filter(|(_, c)| *c != '\r')
        .map(|(i, c)| (c, at + i..at + i + c.len_utf8())).collect()
}

/// The TeX of the formula at `range`, without its delimiters.
fn formula_glyphs(text: &str, range: Range<usize>) -> Vec<Glyph> {
    let raw = &text[range.clone()];
    let delimiter = [("$$", "$$"), ("\\\\[", "\\\\]"), ("\\[", "\\]")].into_iter()
        .find(|&(open, close)| raw.len() >= open.len() + close.len() && raw.starts_with(open) && raw.ends_with(close))
        .map_or(0, |(open, _)| open.len());
    written_glyphs(text, range.start + delimiter..range.end - delimiter)
}

fn table_cell_glyphs(text: &str) -> Vec<Vec<Vec<(char, Range<usize>)>>> {
    let mut rows = Vec::new();
    let mut row: Vec<Vec<(char, Range<usize>)>> = Vec::new();
    let mut cell: Option<Vec<(char, Range<usize>)>> = None;
    let mut atom_end = 0;
    let masked = marklore_core::read::mask_formulas(text);
    let src = masked.as_deref().unwrap_or(text);
    for (event, range) in Parser::new_ext(src, marklore_core::read::options()).into_offset_iter() {
        match event {
            Event::Start(Tag::TableHead | Tag::TableRow) => row.clear(),
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                rows.push(std::mem::take(&mut row));
            }
            Event::Start(Tag::TableCell) => {
                cell = Some(Vec::new());
                atom_end = 0;
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(c) = cell.take() {
                    row.push(c);
                }
            }
            other => {
                if let Some(c) = cell.as_mut() {
                    push_cmark_event_glyphs(src, text, other, range, &mut atom_end, c);
                }
            }
        }
    }
    rows
}

fn quote_raw_glyphs(source: &str) -> Vec<Glyph> {
    let source = source.split('\0').next().unwrap_or(source);
    let inner = quote_inner(source, 0);
    let places = quote_places(source, &inner, 0);
    let mut out = Vec::new();
    let mut atom_end = 0usize;
    let mut in_code = false;
    let mut html_run: Option<Range<usize>> = None;
    let flush_html = |html_run: &mut Option<Range<usize>>, out: &mut Vec<Glyph>| {
        if let Some(hr) = html_run.take()
            && let Some(slice) = inner.get(hr.clone())
        {
            out.extend(html_source_glyphs(slice).into_iter().map(|(c, r)| (c, hr.start + r.start..hr.start + r.end)));
        }
    };
    let masked = marklore_core::read::mask_formulas(&inner);
    let src = masked.as_deref().unwrap_or(&inner);
    for (event, range) in Parser::new_ext(src, marklore_core::read::options()).into_offset_iter() {
        if range.start < atom_end {
            continue;
        }
        match event {
            Event::Start(Tag::BlockQuote(_)) => {
                flush_html(&mut html_run, &mut out);
                atom_end = range.end;
                let raw = &inner[range.clone()];
                out.extend(
                    quote_raw_glyphs(raw)
                        .into_iter()
                        .map(|(c, r)| (c, range.start + r.start..range.start + r.end)),
                );
            }
            Event::Html(_) => {
                match &mut html_run {
                    Some(hr) => hr.end = hr.end.max(range.end),
                    None => html_run = Some(range),
                }
            }
            Event::Start(Tag::CodeBlock(_)) => {
                flush_html(&mut html_run, &mut out);
                in_code = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = false;
            }
            other => {
                flush_html(&mut html_run, &mut out);
                if in_code {
                    out.extend(written_glyphs(&inner, range));
                } else {
                    push_cmark_event_glyphs(src, &inner, other, range, &mut atom_end, &mut out);
                }
            }
        }
    }
    flush_html(&mut html_run, &mut out);
    out.into_iter()
        .filter_map(|(c, r)| {
            let s = places.get(r.start).copied()?;
            let e_ix = r.end.max(r.start + 1).saturating_sub(1);
            let e = places.get(e_ix).copied().map_or(s, |p| p + 1).max(s);
            Some((c, s..e))
        })
        .collect()
}

fn raw_block_glyphs(kind: RawKind, source: &str) -> Vec<(char, Range<usize>)> {
    match rawview::parse(kind, source) {
        RawView::Html(_) => html_source_glyphs(source),
        RawView::Table(_) if kind == RawKind::Html => html_source_glyphs(source),
        RawView::Columns(_) => read_columns(source).in_place(),
        RawView::Quote(_) => quote_raw_glyphs(source),
        RawView::Table(_) => source_glyphs(source),
        RawView::Code { .. } | RawView::Rule | RawView::FrontMatter(_) | RawView::Fallback => {
            source.char_indices().map(|(i, c)| (c, i..i + c.len_utf8())).collect()
        }
    }
}

fn read_columns(source: &str) -> Source {
    let Some(cols) = marklore_core::columns::parse(source) else {
        return read_source(source, 0);
    };
    let mut out = Source::default();
    let mut search = 0usize;
    for col in cols {
        if col.body.is_empty() {
            continue;
        }
        let Some(rel) = source[search..].find(&col.body) else { continue };
        let start = search + rel;
        search = start + col.body.len();
        out.append(read_source(&col.body, 0), |r| start + r.start..start + r.end);
    }
    out
}

fn html_source_glyphs(source: &str) -> Vec<(char, Range<usize>)> {
    let mut out = Vec::new();
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if source[i..].starts_with("<!--")
                && let Some(end) = source[i + 4..].find("-->")
            {
                i += 4 + end + 3;
                continue;
            }
            if let Some(gt) = find_html_tag_end(source, i + 1) {
                let inner = source[i + 1..gt].trim();
                let name_end = inner
                    .bytes()
                    .position(|b| b.is_ascii_whitespace() || b == b'/')
                    .unwrap_or(inner.len());
                let name = inner[..name_end].to_ascii_lowercase();
                if name == "br" {
                    out.push(('\n', i..gt + 1));
                } else if name == "img" {
                    out.push((ATOM, i..gt + 1));
                }
                i = gt + 1;
                continue;
            }
        }
        let next_lt = source[i..].find('<').map_or(bytes.len(), |p| i + p);
        let mut prev_ws = false;
        let mut j = i;
        while j < next_lt {
            if bytes[j].is_ascii_whitespace() {
                let ws_start = j;
                while j < next_lt && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if !prev_ws {
                    out.push((' ', ws_start..j));
                    prev_ws = true;
                }
                continue;
            }
            if bytes[j] == b'&'
                && let Some(semi) = bytes[j + 1..next_lt].iter().position(|&b| b == b';').filter(|&p| p <= 16)
                && let Some(decoded) = decode_html_entity(&source[j + 1..j + 1 + semi])
            {
                let end = j + 1 + semi + 1;
                out.push((decoded, j..end));
                j = end;
                prev_ws = false;
                continue;
            }
            let ch = source[j..next_lt].chars().next().expect("valid utf8 boundary");
            let end = j + ch.len_utf8();
            out.push((ch, j..end));
            j = end;
            prev_ws = false;
        }
        i = next_lt;
    }
    out
}

fn find_html_tag_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn decode_html_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{00A0}'),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            char::from_u32(u32::from_str_radix(&entity[2..], 16).ok()?)
        }
        _ if entity.starts_with('#') => char::from_u32(entity[1..].parse::<u32>().ok()?),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_ranges_skip_markup_and_link_destinations() {
        let md = "# Header\n\n**repeat** [repeat](repeat) &amp; last\n";
        let doc = Document::open(md);
        let mut map = Positions::new(&doc);
        let path = TextPath::top(1);
        let a = Caret { path: path.clone(), at: 7 };
        let b = Caret { path: path.clone(), at: 13 };
        let range = map.selected(&doc, &a, &b).unwrap();
        assert_eq!(&map.text[range.clone()], "repeat");
        assert_eq!(range.start, md.find("[repeat]").unwrap() + 1);
        assert_eq!(map.rich(&doc, range), vec![(path.clone(), 7..13)]);
        let amp = md.find("&amp;").unwrap();
        assert_eq!(map.rich(&doc, amp..amp + 5), vec![(path.clone(), 14..15)]);
        let a = Caret { path: path.clone(), at: 14 };
        let b = Caret { path, at: 15 };
        assert_eq!(map.selected(&doc, &a, &b), Some(amp..amp + 5));
    }

    #[test]
    fn the_items_of_a_list_are_found_with_their_markers() {
        let md = "Before.\n\n- [ ] one\n  - inner\n- [x] two\n\n  more\n- three\n\nAfter.\n";
        let map = Positions::new(&Document::open(md));
        let items: Vec<&str> = map.list_items(1).0.into_iter().map(|r| &md[r]).collect();
        assert_eq!(items, ["- [ ] one\n  - inner\n", "- [x] two\n\n  more\n", "- three"]);
        assert!(map.list_items(0).0.is_empty());
    }

    /// The passage of `md` that selecting `shown` in the block at `path` gives,
    /// after checking that the passage is found there again.
    fn passage(md: &str, path: &TextPath, shown: &str) -> Range<usize> {
        let doc = Document::open(md);
        let mut map = Positions::new(&doc);
        assert_eq!(map.text, md);
        let flat = doc.flat(path).unwrap().text;
        let at = flat.rfind(shown).unwrap_or_else(|| panic!("{shown:?} not in {flat:?}"));
        let a = Caret { path: path.clone(), at };
        let b = Caret { path: path.clone(), at: at + shown.len() };
        let range = map.selected(&doc, &a, &b).unwrap();
        assert_eq!(map.rich(&doc, range.clone()), vec![(path.clone(), at..at + shown.len())]);
        range
    }

    fn inside(steps: Vec<Step>) -> TextPath {
        TextPath { steps, ..TextPath::top(0) }
    }

    #[test]
    fn the_word_shown_for_a_fold_without_a_summary_takes_no_mark() {
        // The first text is the word "Details" that stands for the summary; the body has it too.
        for md in [
            "<details>\n<p>Details of the plan</p>\n</details>\n",
            "<details><summary></summary><p>Details of the plan</p>\n</details>\n",
            "<details>\n<ul><li>Details of the plan</li></ul>\n</details>\n",
            "<details/>\n<p>Details of the plan</p>\n",
        ] {
            let at = md.find("Details of").unwrap();
            let doc = Document::open(md);
            assert_eq!(Positions::new(&doc).raw_rich(&doc, at..at + 7), vec![(TextPath::top(0), 1, 0..7)], "{md}");
        }
    }

    #[test]
    fn text_after_code_in_a_list_quote_or_fold_maps_to_its_own_source() {
        let code = "let total = first + second + third;";
        let list = format!("- before\n\n  ```rust\n  {code}\n  {code}\n  ```\n\n  after it total\n- next total\n");
        let last = list.rfind("total").unwrap();
        let first = list[..last].rfind("total").unwrap();
        assert_eq!(passage(&list, &inside(vec![Step::List(0, 2)]), "total"), first..first + 5);
        assert_eq!(passage(&list, &inside(vec![Step::List(1, 0)]), "total"), last..last + 5);

        for eol in ["\n", "\r\n"] {
            let quote = format!("> before\n>\n> ```rust\n> {code}\n> {code}\n> ```\n>\n> after\n> it total\n").replace('\n', eol);
            let last = quote.rfind("total").unwrap();
            assert_eq!(passage(&quote, &inside(vec![Step::Quote(2)]), "total"), last..last + 5);
        }

        let fold = format!("<details>\n<summary>The total of it</summary>\n\n```rust\n{code}\n{code}\n```\n\nafter it total\n\n</details>\n");
        let last = fold.rfind("total").unwrap();
        assert_eq!(passage(&fold, &inside(vec![Step::Details(2)]), "total"), last..last + 5);
        let summary = fold.find("total").unwrap();
        assert_eq!(passage(&fold, &inside(vec![Step::Details(0)]), "total"), summary..summary + 5);
    }

    #[test]
    fn text_after_a_formula_of_any_length_maps_to_its_own_source() {
        let tex = "a_1 + b_2 + c_3 + d_4 + e_5 + f_6 + g_7";
        let inline = format!("Take \\({tex}\\) and the end\n");
        let end = inline.rfind("end").unwrap();
        assert_eq!(passage(&inline, &TextPath::top(0), "end"), end..end + 3);

        let list = format!("- before\n\n  \\[{tex} + {tex}\\]\n\n  after the end\n");
        let end = list.rfind("end").unwrap();
        assert_eq!(passage(&list, &inside(vec![Step::List(0, 2)]), "end"), end..end + 3);

        for eol in ["\n", "\r\n"] {
            let quote = format!("> before\n>\n> \\[\n> {tex}\n> + {tex}\n> \\]\n>\n> after the end\n").replace('\n', eol);
            let end = quote.rfind("end").unwrap();
            assert_eq!(passage(&quote, &inside(vec![Step::Quote(2)]), "end"), end..end + 3);
        }

        let table = format!("| \\({tex}\\) then end | b |\n| --- | --- |\n| c | d |\n");
        let end = table.find("end").unwrap();
        let cell = TextPath { cell: Some((0, 0)), ..TextPath::top(0) };
        assert_eq!(passage(&table, &cell, "end"), end..end + 3);
    }

    #[test]
    fn code_and_display_formulas_map_to_their_own_text() {
        let md = "- one\n\n  ```rust\n  let a = 1;\n  let b = 2;\n  ```\n\n  \\[x + y\\]\n\n  $$u + v$$\n";
        for (step, shown) in [(1, "let b = 2;"), (2, "x + y"), (3, "u + v")] {
            let at = md.find(shown).unwrap();
            assert_eq!(passage(md, &inside(vec![Step::List(0, step)]), shown), at..at + shown.len());
        }
        let quoted = "> ```\n> let a = 1;\n> let b = 2;\n> ```\n";
        let from = quoted.find("a = 1").unwrap();
        let to = quoted.find(" = 2;").unwrap();
        assert_eq!(passage(quoted, &inside(vec![Step::Quote(0)]), "a = 1;\nlet b"), from..to);
    }

    #[test]
    fn a_selection_may_begin_or_end_in_code_or_a_display_formula() {
        let md = "Some text\n\n```rust\nlet a = 1;\n```\n\nMiddle\n\n\\[x + y\\]\n\nLast words\n";
        let doc = Document::open(md);
        let mut map = Positions::new(&doc);
        let mut passage = |from: (usize, usize), to: (usize, usize)| {
            let a = Caret { path: TextPath::top(from.0), at: from.1 };
            let b = Caret { path: TextPath::top(to.0), at: to.1 };
            map.selected(&doc, &a, &b).map(|r| md[r].to_owned())
        };
        assert_eq!(passage((0, 5), (1, 5)).as_deref(), Some("text\n\n```rust\nlet a"));
        assert_eq!(passage((1, 4), (2, 6)).as_deref(), Some("a = 1;\n```\n\nMiddle"));
        assert_eq!(passage((2, 0), (3, 1)).as_deref(), Some("Middle\n\n\\[x"));
        assert_eq!(passage((3, 4), (4, 4)).as_deref(), Some("y\\]\n\nLast"));
    }

    #[test]
    fn table_cell_selection_and_cross_cell_boundary() {
        let md = "| Left | Center | Right |\n| :--- | :---: | ---: |\n| **Alpha** | `Beta` \\| x | Gamma |\n";
        let doc = Document::open(md);
        let mut map = Positions::new(&doc);
        let c10 = TextPath { cell: Some((1, 0)), ..TextPath::top(0) };
        let c11 = TextPath { cell: Some((1, 1)), ..TextPath::top(0) };
        let c01 = TextPath { cell: Some((0, 1)), ..TextPath::top(0) };

        // Header cell round-trip
        let a = Caret { path: c01.clone(), at: 0 };
        let b = Caret { path: c01.clone(), at: 6 };
        let hrange = map.selected(&doc, &a, &b).unwrap();
        assert_eq!(&map.text[hrange.clone()], "Center");
        assert_eq!(map.rich(&doc, hrange), vec![(c01, 0..6)]);

        // Single body cell with escaped pipe
        let flat11 = doc.flat(&c11).unwrap();
        assert_eq!(flat11.text, "Beta | x");
        let a = Caret { path: c11.clone(), at: 0 };
        let b = Caret { path: c11.clone(), at: flat11.text.len() };
        let range11 = map.selected(&doc, &a, &b).unwrap();
        assert_eq!(&map.text[range11.clone()], "Beta` \\| x");
        assert_eq!(map.rich(&doc, range11), vec![(c11.clone(), 0..flat11.text.len())]);

        // Cross-cell span covers both cells
        let a = Caret { path: c10.clone(), at: 0 };
        let b = Caret { path: c11.clone(), at: 4 };
        let cross = map.selected(&doc, &a, &b).unwrap();
        assert_eq!(&map.text[cross.clone()], "Alpha** | `Beta");
        assert_eq!(map.rich(&doc, cross), vec![(c10, 0..5), (c11, 0..4)]);
    }

    #[test]
    fn raw_html_and_columns_map_to_slots() {
        let md = concat!(
            "<div align=\"center\"><b>Hello</b> &amp; <i>world</i></div>\n\n",
            "<details>\n<summary>Tap</summary>\nHidden body\n</details>\n\n",
            "<p>H<sub>2</sub>O</p>\n\n",
            "<table><thead><tr><th>Col</th></tr></thead><tbody><tr><td>Cell</td></tr></tbody></table>\n\n",
            "<div class=\"columns\">\n<div class=\"column\">\n\nLeft **bold**\n\n</div>\n<div class=\"column\">\n\nRight\n\n</div>\n</div>\n\n",
            "<fieldset>Unsupported raw</fieldset>\n\n",
            "<section>Kept raw</section>\n",
        );
        let doc = Document::open(md);
        let mut map = Positions::new(&doc);

        let w = md.find("<b>Hello</b> &amp; <i>world</i>").unwrap();
        let w_end = w + "<b>Hello</b> &amp; <i>world</i>".len();
        assert_eq!(map.raw_rich(&doc, w..w_end), vec![(TextPath::top(0), 0, 0.."Hello & world".len())]);

        let tap = md.find("Tap").unwrap();
        assert_eq!(map.raw_rich(&doc, tap..tap + 3), vec![(TextPath::top(1), 0, 0..3)]);
        let hidden = md.find("Hidden body").unwrap();
        // The texts of a fold keep their numbers whether it is open or not.
        assert_eq!(map.raw_rich(&doc, hidden..hidden + 11), vec![(TextPath::top(1), 1, 0..11)]);

        let h2o = md.find("H<sub>2</sub>O").unwrap();
        assert_eq!(map.raw_rich(&doc, h2o..h2o + "H<sub>2</sub>O".len()), vec![(TextPath::top(2), 0, 0..3)]);

        let cell = md.find("Cell").unwrap();
        assert_eq!(map.raw_rich(&doc, cell..cell + 4), vec![(TextPath::top(3), 1, 0..4)]);

        let bold = md.find("bold").unwrap();
        assert_eq!(
            map.rich(&doc, bold..bold + 4),
            vec![(TextPath { block: 4, steps: vec![Step::Column(0, 0)], cell: None }, 5..9)]
        );

        let raw_text = md.find("Unsupported raw").unwrap();
        let start = raw_text - "<fieldset>".len();
        assert_eq!(
            map.raw_rich(&doc, raw_text..raw_text + "Unsupported raw".len()),
            vec![(TextPath::top(5), 0, (raw_text - start)..(raw_text - start + "Unsupported raw".len()))]
        );

        // A section the sanitizer keeps reads as its text, not its source.
        let kept = md.find("Kept raw").unwrap();
        let hits = map.raw_rich(&doc, kept..kept + 8);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].0.clone(), hits[0].2.clone()), (TextPath::top(6), 0..8));
    }

    #[test]
    fn mark_spanning_two_lines_in_a_deep_raw_quote_maps_accurately() {
        let deep = "> ".repeat(marklore_core::quote::MAX_QUOTE_DEPTH + 1);
        let md = format!("{deep}first line alpha\n{deep}second line beta\n");
        let doc = Document::open(&md);
        let mut map = Positions::new(&doc);
        let start = md.find("alpha").unwrap();
        let end = md.find("beta").unwrap() + "beta".len();
        let hits = map.raw_rich(&doc, start..end);
        let raw = marklore_core::quote::raw_quote_path(&doc, 0);
        let texts = doc.raw_texts(&raw).expect("raw quote texts");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, raw);
        // Marks index Flat bytes. Only layout displays a soft break as a space.
        let flat = &texts.get(hits[0].1).expect("slot exists").flat.text;
        assert_eq!(hits[0].2.start, "first line ".len());
        assert_eq!(&flat[hits[0].2.clone()], "alpha\nsecond line beta");
    }
}
