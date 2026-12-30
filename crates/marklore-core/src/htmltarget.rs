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
use crate::model::{Block, Inline, RawKind};
use crate::rawview::{self, RawView};
use crate::outline::is_anchor_only;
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
            Inline::Raw { source } => for_each_target(source, f),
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
        Block::Raw { source, kind: RawKind::Html | RawKind::Other | RawKind::IndexRun, .. } => source,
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

/// The targets of a note with the lines (1-based) its elements begin on.
#[derive(Debug, Clone, Default)]
pub struct TargetLines {
    /// In reading order; the lines never go back.
    pub targets: Vec<(u32, HtmlTarget)>,
    /// First and last line of each top-level block that holds targets alone.
    pub alone: Vec<(u32, u32)>,
}

impl TargetLines {
    /// Those of `doc`, which was opened from `src`.
    pub fn of(doc: &Document, src: &str) -> Self {
        let mut out = Self::default();
        if !src.contains('<') {
            return out;
        }
        let starts: Vec<usize> = crate::properties::line_ranges(src).map(|(r, _)| r.start).collect();
        let line_of = |byte: usize| starts.partition_point(|&s| s <= byte).max(1) as u32;
        for (ix, (entry, range)) in doc.blocks.iter().zip(opened_ranges(doc, src)).enumerate() {
            let mut written = Vec::new();
            walk_block(&entry.block, ix, |_, block, _| {
                for_each_block_target(block, &mut |target| written.push(target));
                None::<()>
            });
            if written.is_empty() {
                continue;
            }
            let text = src.get(range.clone()).unwrap_or("");
            if is_anchor_only(&entry.block) {
                let end = range.start + text.trim_end().len().max(1) - 1;
                out.alone.push((line_of(range.start), line_of(end)));
            }
            let places = places_in_source(text);
            let mut rest = &places[..];
            let mut at = 0;
            for target in written {
                // What only looks like an element, in code, is passed over. A tag
                // that a quote mark splits is found nowhere: it takes the place
                // of the one before.
                if let Some(next) = rest.iter().position(|(_, seen)| *seen == target) {
                    at = rest[next].0;
                    rest = &rest[next + 1..];
                }
                out.targets.push((line_of(range.start + at), target));
            }
        }
        out
    }
}

/// Every place in a block's source that reads as a target, in order: those
/// within a line, and the tags over several lines. A `<` in code is no tag, but
/// reads as one that ends with the next element: what holds a place found
/// within a line is not taken for a tag.
fn places_in_source(text: &str) -> Vec<(usize, HtmlTarget)> {
    let mut found = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        visit_html_targets(line, |tag, target| {
            found.push((start + tag.start, target));
            false
        });
        start += line.len();
    }
    let mut over_lines = Vec::new();
    visit_html_targets(text, |tag, target| {
        let next = found.partition_point(|(at, _)| *at < tag.start);
        if found.get(next).is_none_or(|(at, _)| *at >= tag.end) {
            over_lines.push((tag.start, target));
        }
        false
    });
    found.extend(over_lines);
    found.sort_by_key(|(at, _)| *at);
    found
}

/// Where a name of an element leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlPlace {
    /// The block that writes the element.
    pub path: TextPath,
    /// The `id` the element has in an exported page.
    pub id: String,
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
    pub fn of(doc: &Document) -> Self {
        let mut places: HashMap<String, HtmlPlace> = HashMap::new();
        walk_blocks(doc, |path, block, _| {
            for_each_block_target(block, &mut |target| {
                let names: Vec<String> = target.names().map(str::to_string).collect();
                let id = target.into_id();
                for name in names {
                    places.entry(name).or_insert_with(|| HtmlPlace { path: path.clone(), id: id.clone() });
                }
            });
            None::<()>
        });
        Self(places)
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
            TargetLines::of(&doc, src).targets.into_iter().map(|(line, t)| (line, t.into_id())).collect()
        };
        let at = |line: u32, id: &str| (line, id.to_string());
        assert_eq!(lines("x\n\n<a\n  id=\"k\"></a>\n\ny\n"), [at(3, "k")]);
        assert_eq!(lines("- `Vec<T` a\n- b\n- <a id=\"k\"></a>c\n"), [at(3, "k")]);
        assert_eq!(lines("`<a id=\"n\">` b\nc <a id=\"k\"></a>\n"), [at(2, "k")]);
        assert_eq!(lines("<!--\n<a id=\"n\"></a>\n-->\n\n    <a id=\"n\"></a>\n\n<a id=\"k\"></a>\n"), [at(7, "k")]);
        assert_eq!(lines("---\nt: 1\n---\n\n> a\n> <a id=\"k\"></a>\n"), [at(6, "k")]);
        let src = "<a id=\"k\"\n></a>\n\ntext\n";
        assert_eq!(TargetLines::of(&Document::open(src), src).alone, [(1, 2)]);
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
