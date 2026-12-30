//! Jump targets written in HTML: which names of an element a link can lead to.
//!
//! The `id` of any element is one, and so is the `name` of an `<a>`. Values are
//! read with their character references decoded and without blanks at their
//! ends; an empty one is none. The window, the previews, the backlink index and
//! the exported pages all ask here.

use std::collections::HashMap;
use std::ops::Range;

use crate::doc::Document;
use crate::edit::Step;
use crate::model::{Block, Inline, RawKind};
use crate::quote::MAX_QUOTE_DEPTH;
use crate::rawview::{self, RawView};
use crate::slug::{walk_block, walk_blocks};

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
/// a comment is no element.
pub fn visit_html_targets(html: &str, mut f: impl FnMut(Range<usize>, HtmlTarget) -> bool) {
    let mut i = 0;
    while let Some(rel) = html[i..].find('<') {
        let lt = i + rel;
        if html[lt..].starts_with("<!--") {
            let Some(end) = html[lt + 4..].find("-->") else { return };
            i = lt + 4 + end + 3;
            continue;
        }
        if !rawview::starts_open_tag(html.as_bytes(), lt) {
            i = lt + 1;
            continue;
        }
        let Some((gt, tag, attrs)) = rawview::read_open_tag_header(html, lt) else { return };
        i = gt + 1;
        if let Some(target) = HtmlTarget::of_tag(tag, attrs)
            && f(lt..i, target)
        {
            return;
        }
    }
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
pub(crate) fn lone_link_target(html: &str) -> Option<HtmlTarget> {
    let html = html.trim();
    let (end, target) = leading_link(html)?;
    let rest = html[end..].trim();
    (rest.is_empty() || rest.eq_ignore_ascii_case("</a>")).then_some(target)
}

/// Whether `html` holds empty `<a>` elements and nothing else, each a target.
pub(crate) fn is_only_link_targets(html: &str) -> bool {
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

fn for_each_inline_target(inlines: &[Inline], f: &mut dyn FnMut(HtmlTarget)) {
    for inline in inlines {
        match inline {
            Inline::Raw { source } => for_each_target(source, f),
            Inline::Html { mark, children } => {
                for_each_target(&mark.open, f);
                for_each_inline_target(children, f);
            }
            Inline::Link { children, .. } => for_each_inline_target(children, f),
            _ => {}
        }
    }
}

/// Calls `f` with each target `block` itself writes, in reading order. The
/// blocks it holds ([`walk_block`] gives them) answer for their own.
pub fn for_each_block_target(block: &Block, f: &mut dyn FnMut(HtmlTarget)) {
    block_targets(block, 0, f);
}

/// `depth` counts the quotes around `block` inside a quote kept as source: at
/// [`MAX_QUOTE_DEPTH`] a further quote or HTML block is shown as source, as
/// the drawing does (`rawview`), and holds no element.
fn block_targets(block: &Block, depth: usize, f: &mut dyn FnMut(HtmlTarget)) {
    if depth >= MAX_QUOTE_DEPTH && matches!(block, Block::Raw { kind: RawKind::Quote | RawKind::Html, .. }) {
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

/// The targets of a note's HTML with the `id` each has in an exported page.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExportedTargets(HashMap<String, String>);

impl ExportedTargets {
    pub(crate) fn of(doc: &Document) -> Self {
        let mut ids = HashMap::new();
        walk_blocks(doc, |_, block, _| {
            for_each_block_target(block, &mut |target| {
                let names: Vec<String> = target.names().map(str::to_string).collect();
                let id = target.into_id();
                for name in names {
                    ids.entry(name).or_insert_with(|| id.clone());
                }
            });
            None::<()>
        });
        Self(ids)
    }

    pub(crate) fn id(&self, anchor: &str) -> Option<&str> {
        self.0.get(anchor).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
