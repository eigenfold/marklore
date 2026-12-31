//! Jump targets written in HTML: which names of an element a link can lead to.
//!
//! The `id` of any element is one, and so is the `name` of an `<a>`. Values are
//! read with their character references decoded and without blanks at their
//! ends; an empty one is none. The window, the previews, the backlink index and
//! the exported pages all ask here.

use std::collections::HashMap;
use std::ops::Range;

use crate::doc::Document;
use crate::edit::{Step, TextPath};
use crate::footnotes::{FootnoteEntry, FootnoteIndex, RefPlace};
use crate::model::{Block, Inline, RawKind};
use crate::outline::is_anchor_only;
use crate::places::{LineStarts, PlaceNeed, PlaceNode, TargetSlot};
use crate::rawview::{self, RawView};
use crate::slug::{HeadingInfo, HeadingTable, opened_ranges, walk_block, walk_blocks};

/// The names one element can be jumped to by: at least one is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlTarget {
    id: Option<String>,
    /// The `name` of an `<a>`, when it is not the `id` again.
    name: Option<String>,
}

impl HtmlTarget {
    /// Those of an open tag, from its name and what is written after it.
    pub(crate) fn of_tag(tag: &str, attrs: &str) -> Option<Self> {
        let link = tag.eq_ignore_ascii_case("a");
        let (mut id, mut name) = (None, None);
        let _ = rawview::visit_attrs(attrs, |attr, value| {
            let slot = if attr.eq_ignore_ascii_case("id") {
                &mut id
            } else if link && attr.eq_ignore_ascii_case("name") {
                &mut name
            } else {
                return false;
            };
            if slot.is_none() {
                *slot = value
                    .map(|v| rawview::decode_entities(v).trim().to_string())
                    .filter(|v| !v.is_empty());
            }
            false
        });
        let name = name.filter(|n| id.as_ref() != Some(n));
        (id.is_some() || name.is_some()).then_some(Self { id, name })
    }

    /// Its `id`, else its `name`: what a new link is written with, and the only
    /// one of the two an exported page keeps.
    pub fn into_id(self) -> String {
        self.id.or(self.name).unwrap_or_default()
    }

    /// Every name it answers to.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.id.as_deref().into_iter().chain(self.name.as_deref())
    }
}

/// Calls `f` with the place of each open tag of `html` that is a target, until
/// it returns `true`. One pass, also over tags that never close; what stands in
/// a comment is no element. Returns `false` when `html` ends inside a tag or a
/// comment.
pub fn visit_html_targets(html: &str, mut f: impl FnMut(Range<usize>, HtmlTarget) -> bool) -> bool {
    let mut i = 0;
    while let Some(rel) = html[i..].find('<') {
        let lt = i + rel;
        if html[lt..].starts_with("<!--") {
            let Some(end) = html[lt + 4..].find("-->") else { return false };
            i = lt + 4 + end + 3;
            continue;
        }
        if !rawview::starts_open_tag(html.as_bytes(), lt) {
            i = lt + 1;
            continue;
        }
        let Some((gt, tag, attrs)) = rawview::read_open_tag_header(html, lt) else { return false };
        i = gt + 1;
        if let Some(target) = HtmlTarget::of_tag(tag, attrs)
            && f(lt..i, target)
        {
            return true;
        }
    }
    true
}

/// Whether a link to `anchor` leads to an element of `html`.
pub fn html_has_target(html: &str, anchor: &str) -> bool {
    let mut found = false;
    visit_html_targets(html, |_, target| {
        found = target.names().any(|n| n == anchor);
        found
    });
    found
}

/// The first `<a>` of `html`, when it is a target: where it ends, and it.
fn leading_link(html: &str) -> Option<(usize, HtmlTarget)> {
    if !html.starts_with('<') || !rawview::starts_open_tag(html.as_bytes(), 0) {
        return None;
    }
    let (gt, tag, attrs) = rawview::read_open_tag_header(html, 0)?;
    let target = tag.eq_ignore_ascii_case("a").then(|| HtmlTarget::of_tag(tag, attrs))??;
    Some((gt + 1, target))
}

/// Whether the open tag that `html` begins with is an `<a>` that can only be
/// jumped to: a page shows nothing for it.
pub fn is_bare_target(html: &str) -> bool {
    leading_link(html).is_some_and(|(end, _)| {
        let mut link = false;
        let _ = rawview::visit_attrs(&html[2..end - 1], |attr, _| {
            link = attr.eq_ignore_ascii_case("href");
            link
        });
        !link
    })
}

/// The target `html` is when it holds one `<a>` alone: its open tag, or the
/// whole element with nothing in it.
pub fn lone_link_target(html: &str) -> Option<HtmlTarget> {
    let html = html.trim();
    let (end, target) = leading_link(html)?;
    let rest = html[end..].trim();
    (rest.is_empty() || rest.eq_ignore_ascii_case("</a>")).then_some(target)
}

/// Whether `html` holds empty `<a>` elements and nothing else, each a target.
pub fn is_only_link_targets(html: &str) -> bool {
    let mut rest = html.trim();
    let mut any = false;
    while let Some((end, _)) = leading_link(rest) {
        let body = rest[end..].trim_start();
        if !body.get(..4).is_some_and(|close| close.eq_ignore_ascii_case("</a>")) {
            return false;
        }
        rest = body[4..].trim_start();
        any = true;
    }
    any && rest.is_empty()
}

fn for_each_target(html: &str, f: &mut dyn FnMut(HtmlTarget)) {
    visit_html_targets(html, |_, target| {
        f(target);
        false
    });
}

/// The inlines still to be read are kept in a list, not on the call stack: a
/// note may nest elements hundreds deep.
fn for_each_inline_target(inlines: &[Inline], f: &mut dyn FnMut(HtmlTarget)) {
    let mut open = vec![inlines.iter()];
    while let Some(row) = open.last_mut() {
        let Some(inline) = row.next() else {
            open.pop();
            continue;
        };
        match inline {
            Inline::Raw { source } => {
                // Only raw HTML tags emit elements; Markdown images `![...]`,
                // inline footnotes `^[...]`, and footnote refs `[^...]` do not.
                // Inline footnotes are walked from `FootnoteIndex::entries` so
                // their own blocks and depth limits apply.
                if source.starts_with('<') {
                    for_each_target(source, f);
                }
            }
            Inline::Html { mark, children } => {
                for_each_target(&mark.open, f);
                open.push(children.iter());
            }
            Inline::Link { children, .. } => open.push(children.iter()),
            _ => {}
        }
    }
}

/// Calls `f` with each target `block` itself writes, in reading order. The
/// blocks it holds ([`walk_block`] gives them) answer for their own.
pub fn for_each_block_target(block: &Block, f: &mut dyn FnMut(HtmlTarget)) {
    block_targets(block, 0, f);
}

/// Whether `block`, or a block it holds, writes a target.
pub fn block_has_target(block: &Block) -> bool {
    walk_block(block, 0, |_, inner, _| {
        let mut any = false;
        for_each_block_target(inner, &mut |_| any = true);
        any.then_some(())
    })
    .is_some()
}

/// `depth` says how deep `block` stands inside a quote kept as source: what
/// the drawing shows as source there (`rawview::raw_depth`) holds no element.
fn block_targets(block: &Block, depth: usize, f: &mut dyn FnMut(HtmlTarget)) {
    if matches!(block, Block::Raw { kind, .. } if rawview::raw_depth(*kind, depth).is_none()) {
        return;
    }
    let source = match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
            return for_each_inline_target(inlines, f);
        }
        Block::Details { fold, .. } => &fold.head,
        Block::Raw { source, kind: RawKind::Other, .. } => {
            if crate::footnotes::is_footnote_def_source(source)
                || crate::refdefs::is_link_ref_def_source(source)
            {
                return;
            }
            source
        }
        Block::Raw { source, kind: RawKind::IndexRun, .. } => source,
        Block::Raw { source, kind: RawKind::Html, .. } => {
            if crate::columns::parse(source).is_some()
                && let RawView::Columns(cols) = rawview::parse(RawKind::Html, source)
            {
                for (_, blocks) in &cols {
                    for block in blocks {
                        walk_block(block, 0, |path, inner, _| {
                            let quotes = path.steps.iter().filter(|s| matches!(s, Step::Quote(_))).count();
                            block_targets(inner, quotes, f);
                            None::<()>
                        });
                    }
                }
                return;
            }
            source
        }
        Block::Raw { source, kind: kind @ (RawKind::Table | RawKind::Quote), .. } if source.contains('<') => {
            match rawview::parse(*kind, source) {
                RawView::Table(table) => {
                    for cell in table.header.iter().chain(table.rows.iter().flatten()) {
                        for_each_inline_target(cell, f);
                    }
                }
                RawView::Quote(blocks) => {
                    for block in &blocks {
                        walk_block(block, 0, |path, inner, _| {
                            let quotes = path.steps.iter().filter(|s| matches!(s, Step::Quote(_))).count();
                            block_targets(inner, depth + 1 + quotes, f);
                            None::<()>
                        });
                    }
                }
                _ => {}
            }
            return;
        }
        _ => return,
    };
    for_each_target(source, f);
}

/// One HTML jump target with the 1-based line its open tag starts on and the
/// heading or block label resolved by core rules for the link index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedTarget {
    pub line: u32,
    pub target: HtmlTarget,
    pub heading: Option<String>,
    pub label: String,
}

/// The targets of a note with the lines (1-based) its elements begin on.
#[derive(Debug, Clone, Default)]
pub struct TargetLines {
    /// In reading order; the lines never go back.
    pub targets: Vec<IndexedTarget>,
}

impl TargetLines {
    /// Those of `doc`, which was opened from `src`, using pre-built `headings`
    /// and `fn_index`.
    pub fn of_with(
        doc: &Document,
        src: &str,
        headings: &HeadingTable,
        fn_index: &FootnoteIndex,
    ) -> Self {
        let mut out = Self::default();
        if !src.contains('<') {
            return out;
        }
        let line_starts = LineStarts::of(src);
        let ranges = opened_ranges(doc, src);
        let n = doc.blocks.len().min(ranges.len());
        let mut heading_by_path: HashMap<&TextPath, &str> = HashMap::new();
        for h in headings.headings() {
            heading_by_path.insert(&h.path, h.id.as_str());
        }
        crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            let mut found = Vec::new();
            let mut first = 0usize;
            while first < n {
                let start = ranges[first].start;
                let mut after = first + 1;
                while after < n && ranges[after].start <= start {
                    after += 1;
                }
                let from = start.min(src.len());
                let to = ranges[after - 1].end.min(src.len()).max(from);
                if after == first + 1
                    && matches!(
                        &doc.blocks[first].block,
                        Block::Raw {
                            kind: RawKind::FrontMatter | RawKind::Code | RawKind::Rule,
                            ..
                        }
                    )
                {
                    first = after;
                    continue;
                }
                if let Some(slice) = src.get(from..to)
                    && slice.contains('<')
                {
                    let (_, mut nodes) = crate::read::parse_blocks_depth_with_places(
                        slice,
                        0,
                        PlaceNeed::TARGETS,
                    );
                    PlaceNode::map_ranges(&mut nodes, |r| Some(from + r.start..from + r.end));
                    PlaceNode::collect_targets(&nodes, first, &mut found);
                }
                first = after;
            }
            // Only follow bodies the footnote index actually rendered. A definition
            // inside a body is inert, even if its label names a real definition.
            // Keep the source order even when two elements share a name or line.
            let mut work: Vec<_> = found.into_iter().rev()
                .map(|(path, slot)| (None::<&FootnoteEntry>, path, slot))
                .collect();
            let mut occurrences = HashMap::new();
            // Precompute the next non-anchor-only top-level block for lone anchor blocks.
            let mut next_content: Vec<Option<usize>> = vec![None; doc.blocks.len()];
            let mut next = None;
            for ix in (0..doc.blocks.len()).rev() {
                if !is_anchor_only(&doc.blocks[ix].block) {
                    next = Some(ix);
                }
                next_content[ix] = next;
            }
            while let Some((owner, mut path, slot)) = work.pop() {
                let ts = match slot {
                    TargetSlot::Html(ts) => ts,
                    TargetSlot::Footnote { inline, cell, places } => {
                        let (entry, body) = if let Some(raw) = inline {
                            path.cell = cell;
                            let key = RefPlace::at(owner.map(|e| e.num), path);
                            let occ = occurrences.entry((key.clone(), raw.clone())).or_insert(0);
                            let hit = fn_index.ref_at(&key, &raw, *occ);
                            *occ += 1;
                            let Some(hit) = hit else { continue };
                            let Some(entry) = fn_index.entry_by_num(hit.num) else { continue };
                            let Some(body) = fn_index.inline_body(hit.num) else { continue };
                            (entry, body.trim())
                        } else {
                            if owner.is_some() {
                                continue;
                            }
                            let Some(entry) = fn_index.entry_by_def_path(&path) else { continue };
                            let Some(body) = fn_index.def_body(entry.num) else { continue };
                            (entry, body)
                        };
                        if places.len() != body.len() + 1 {
                            continue;
                        }
                        let (_, mut nodes) = crate::read::parse_blocks_depth_with_places(
                            body, 0, PlaceNeed::TARGETS,
                        );
                        PlaceNode::map_ranges(&mut nodes, |r| crate::quote::quote_range(&places, r));
                        let mut children = Vec::new();
                        PlaceNode::collect_targets(&nodes, 0, &mut children);
                        work.extend(children.into_iter().rev().map(|(p, s)| (Some(entry), p, s)));
                        continue;
                    }
                };
                let line = line_starts.line_of(ts.range.start);
                if let Some(entry) = owner {
                    let place = HtmlPlace::in_footnote(entry, path, ts.target.clone().into_id());
                    let label = place.block(doc, fn_index)
                        .map(crate::ctxanchor::block_display_label)
                        .unwrap_or_default();
                    out.targets.push(IndexedTarget {
                        line,
                        target: ts.target,
                        heading: None,
                        label,
                    });
                    continue;
                }
                let block = doc.node(&path);
                if let Some(&hid) = heading_by_path.get(&path) {
                    out.targets.push(IndexedTarget {
                        line,
                        target: ts.target,
                        heading: Some(hid.to_string()),
                        label: String::new(),
                    });
                    continue;
                }
                let (heading, label) = if block.is_some_and(is_anchor_only) && path.steps.is_empty() {
                    match next_content.get(path.block).copied().flatten() {
                        Some(target_ix) => {
                            let target_path = TextPath::top(target_ix);
                            if let Some(&hid) = heading_by_path.get(&target_path) {
                                (Some(hid.to_string()), String::new())
                            } else {
                                (None, crate::ctxanchor::block_display_label(&doc.blocks[target_ix].block))
                            }
                        }
                        None => (None, String::new()),
                    }
                } else {
                    let label = block
                        .map(crate::ctxanchor::block_display_label)
                        .unwrap_or_default();
                    (None, label)
                };
                out.targets.push(IndexedTarget {
                    line,
                    target: ts.target,
                    heading,
                    label,
                });
            }
        });
        out.targets.sort_by_key(|t| t.line);
        out
    }

    /// Those of `doc`, which was opened from `src`.
    pub fn of(doc: &Document, src: &str) -> Self {
        if !src.contains('<') {
            return Self::default();
        }
        let headings = HeadingTable::from_doc(doc);
        let fn_index = FootnoteIndex::build(doc);
        Self::of_with(doc, src, &headings, &fn_index)
    }
}

/// Compact set of HTML jump target names for O(log N) lookup in the index.
#[derive(Debug, Clone, Default)]
pub struct HtmlAnchorSet {
    names: Box<[String]>,
}

impl HtmlAnchorSet {
    pub fn from_names(names: impl IntoIterator<Item = String>) -> Self {
        let mut sorted: Vec<String> = names
            .into_iter()
            .map(|mut s| {
                s.shrink_to_fit();
                s
            })
            .collect();
        sorted.sort();
        sorted.dedup();
        Self {
            names: sorted.into_boxed_slice(),
        }
    }

    pub fn contains_exact(&self, anchor: &str) -> bool {
        self.names.binary_search_by(|k| k.as_str().cmp(anchor)).is_ok()
    }

    pub fn heap_bytes(&self) -> usize {
        self.names.len() * std::mem::size_of::<String>()
            + self.names.iter().map(String::capacity).sum::<usize>()
    }
}

/// Where a name of an element leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlPlace {
    /// The block that writes the element.
    pub path: TextPath,
    /// The `id` the element has in an exported page.
    pub id: String,
    /// `(footnote_num, inner_path)` when the element lives inside a rendered
    /// footnote body (`FootnoteEntry::blocks`) rather than directly in `doc`.
    pub footnote: Option<(usize, TextPath)>,
}

impl HtmlPlace {
    fn in_footnote(entry: &FootnoteEntry, inner: TextPath, id: String) -> Self {
        Self { path: entry.def_path.clone(), id, footnote: Some((entry.num, inner)) }
    }

    /// The block that owns this target: inside `FootnoteEntry::blocks` when
    /// the element lives in a rendered footnote body, else in `doc`.
    pub fn block<'a>(&self, doc: &'a Document, fn_index: &'a FootnoteIndex) -> Option<&'a Block> {
        if let Some((num, ref inner)) = self.footnote {
            let entry = fn_index.entry_by_num(num)?;
            let root = entry.blocks.get(inner.block)?;
            crate::edit::block_at(root, &inner.steps)
        } else {
            doc.node(&self.path)
        }
    }
}

/// What a name written in a link leads to.
#[derive(Debug, Clone, Copy)]
pub enum Spot<'a> {
    Heading(&'a HeadingInfo),
    Element(&'a HtmlPlace),
}

/// The names of all elements of a note, each with the first element that has it.
#[derive(Debug, Clone, Default)]
pub struct HtmlTargets(HashMap<String, HtmlPlace>);

impl HtmlTargets {
    pub fn of_with_footnotes(doc: &Document, fn_index: &FootnoteIndex) -> Self {
        let mut places: HashMap<String, HtmlPlace> = HashMap::new();
        walk_blocks(doc, |path, block, _| {
            let quotes = path.steps.iter().filter(|s| matches!(s, Step::Quote(_))).count();
            block_targets(block, quotes, &mut |target| {
                let names: Vec<String> = target.names().map(str::to_string).collect();
                let id = target.into_id();
                for name in names {
                    places.entry(name).or_insert_with(|| HtmlPlace {
                        path: path.clone(),
                        id: id.clone(),
                        footnote: None,
                    });
                }
            });
            None::<()>
        });
        for entry in &fn_index.entries {
            for (bix, block) in entry.blocks.iter().enumerate() {
                walk_block(block, bix, |sub, inner, _| {
                    let quotes = sub.steps.iter().filter(|s| matches!(s, Step::Quote(_))).count();
                    block_targets(inner, quotes, &mut |target| {
                        let names: Vec<String> = target.names().map(str::to_string).collect();
                        let id = target.into_id();
                        for name in names {
                            places.entry(name).or_insert_with(|| {
                                HtmlPlace::in_footnote(entry, sub.clone(), id.clone())
                            });
                        }
                    });
                    None::<()>
                });
            }
        }
        Self(places)
    }

    pub fn of(doc: &Document) -> Self {
        let fn_index = FootnoteIndex::build(doc);
        Self::of_with_footnotes(doc, &fn_index)
    }

    /// Every name with its place, in no order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &HtmlPlace)> {
        self.0.iter().map(|(name, place)| (name.as_str(), place))
    }

    /// Where `anchor`, written exactly as the name, leads: of a heading and an
    /// element with one name, to the one that comes first. `headings` are those
    /// of the same document.
    pub fn spot<'a>(&'a self, headings: &'a HeadingTable, anchor: &str) -> Option<Spot<'a>> {
        match (headings.resolve_exact(anchor), self.0.get(anchor)) {
            (Some(h), Some(place)) if place.path < h.path => Some(Spot::Element(place)),
            (Some(h), _) => Some(Spot::Heading(h)),
            (None, place) => place.map(Spot::Element),
        }
    }

    /// Where a link leads that nothing else answers to: see [`old_name`].
    pub fn by_old_name(&self, anchor: &str) -> Option<&HtmlPlace> {
        self.0.get(&old_name(anchor)?)
    }
}

/// The name meant by a link that has its character references as they stand in
/// the note's HTML. Earlier versions copied such links (`a&amp;b` for the name
/// `a&b`); none is written now.
pub fn old_name(anchor: &str) -> Option<String> {
    let name = rawview::decode_entities(anchor);
    let name = name.trim();
    (name != anchor && !name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_stands_on_the_line_its_tag_begins() {
        let lines = |src: &str| -> Vec<(u32, String)> {
            let doc = Document::open(src);
            TargetLines::of(&doc, src)
                .targets
                .into_iter()
                .map(|item| (item.line, item.target.into_id()))
                .collect()
        };
        let at = |line: u32, id: &str| (line, id.to_string());
        assert_eq!(lines("x\n\n<a\n  id=\"k\"></a>\n\ny\n"), [at(3, "k")]);
        assert_eq!(lines("- `Vec<T` a\n- b\n- <a id=\"k\"></a>c\n"), [at(3, "k")]);
        assert_eq!(lines("`<a id=\"k\"></a>` b\nc <a id=\"k\"></a>\n"), [at(2, "k")]);
        assert_eq!(lines("<!--\n<a id=\"n\"></a>\n-->\n\n    <a id=\"n\"></a>\n\n<a id=\"k\"></a>\n"), [at(7, "k")]);
        assert_eq!(lines("---\nt: 1\n---\n\n> a\n> <a id=\"k\"></a>\n"), [at(6, "k")]);
        let src = "<a\nid=\"k\"></a>\n\ntext\n";
        let got = TargetLines::of(&Document::open(src), src).targets;
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].line, got[0].heading.as_deref(), got[0].label.as_str()), (1, None, "text"));
        let (_, places) = crate::read::parse_blocks_depth_with_places(src, 0, PlaceNeed::TARGETS);
        let mut raw_spans = Vec::new();
        PlaceNode::collect_targets(&places, 0, &mut raw_spans);
        assert_eq!(raw_spans.len(), 1);
        let TargetSlot::Html(span) = &raw_spans[0].1 else { panic!("expected tag") };
        assert_eq!(LineStarts::of(src).lines_of(&span.range), (1, 2));
        assert_eq!(&src[span.range.clone()], "<a\nid=\"k\">");
    }

    #[test]
    fn deep_named_and_inline_footnote_chains_do_not_overflow_stack() {
        let levels = 20_000usize;
        let run = move || {
            let named = {
                let mut s = String::with_capacity(levels * 10 + 32);
                for i in 0..levels {
                    s.push_str(&format!("[^f{i}]: "));
                }
                s.push_str("<a id=\"k\"></a>\n");
                s
            };
            for src in [named.clone(), format!("A[^f0]\n\n{named}")] {
                let doc = Document::open(&src);
                let headings = HeadingTable::from_doc(&doc);
                let fn_index = FootnoteIndex::build(&doc);
                let targets = HtmlTargets::of_with_footnotes(&doc, &fn_index);
                assert!(targets.0.get("k").is_none(), "nested footnote def must not expose k");
                let lines = TargetLines::of_with(&doc, &src, &headings, &fn_index);
                assert!(lines.targets.is_empty(), "nested footnote def must not expose k");
            }
            let mut inline_src = String::with_capacity(levels * 5 + 32);
            inline_src.push('A');
            for _ in 0..levels {
                inline_src.push_str("^[a ");
            }
            inline_src.push_str("<a id=\"k\"></a>");
            for _ in 0..levels {
                inline_src.push(']');
            }
            inline_src.push('\n');
            let doc = Document::open(&inline_src);
            let headings = HeadingTable::from_doc(&doc);
            let fn_index = FootnoteIndex::build(&doc);
            let targets = HtmlTargets::of_with_footnotes(&doc, &fn_index);
            assert!(targets.0.get("k").is_none(), "deep inline footnote must stop at depth limit");
            let lines = TargetLines::of_with(&doc, &inline_src, &headings, &fn_index);
            assert!(lines.targets.is_empty(), "deep inline footnote must stop at depth limit");
        };
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(run)
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn html_inside_image_alt_is_not_a_target() {
        for src in [
            "![<a id=\"ghost\"></a>](p.png)\n",
            "![<a id=\"ghost\"></a>][p]\n\n[p]: p.png\n",
            "| ![<a id=\"ghost\"></a>](p.png) |\n| --- |\n| x |\n",
        ] {
            let doc = Document::open(src);
            let targets = HtmlTargets::of(&doc);
            assert!(!targets.0.contains_key("ghost"), "{src:?}");
            let lines = TargetLines::of(&doc, src);
            assert!(lines.targets.is_empty(), "{src:?}: {:?}", lines.targets);
            let taken = crate::ctxanchor::collect_taken_anchor_ids(&doc);
            assert!(!taken.contains("ghost"), "{src:?}");
        }
    }

    #[test]
    fn elements_nested_hundreds_deep_are_read() {
        let deep = 20_000;
        let mut inlines = vec![Inline::Raw { source: "<a id=\"k\">".into() }];
        for _ in 0..deep {
            inlines = vec![Inline::Html {
                mark: crate::htmlmark::HtmlMark { tag: "u".into(), open: "<u>".into(), close: "</u>".into() },
                children: inlines,
            }];
        }
        let mut names = Vec::new();
        for_each_inline_target(&inlines, &mut |t| names.push(t.into_id()));
        assert_eq!(names, ["k"]);
        // Taken apart by hand: dropping such a tree would nest as deep.
        while let Some(Inline::Html { children, .. }) = inlines.pop() {
            inlines = children;
        }
    }

    #[test]
    fn a_bare_target_is_a_link_that_leads_nowhere() {
        for bare in ["<a id=\"k\">", "<A NAME = k>", "<a id=\"k\"></a>", "<a id=\"k\" title=\"href\">", "<a id=\"href\">"] {
            assert!(is_bare_target(bare), "{bare}");
        }
        for other in ["<a>", "<a id=\"\">", "<a id=\"k\" HREF=\"x\">", "<abbr id=\"k\">", "<a data-id=\"k\">", "<a id=k", "</a>", ""] {
            assert!(!is_bare_target(other), "{other}");
        }
    }
}
