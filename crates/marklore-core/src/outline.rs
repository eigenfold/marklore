//! Document outline extraction and heading ancestry matching Electron's
//! `src/outline.js`, `src/markdown.js` (`markTitle`); heading ids come from [`crate::slug`].

use std::collections::HashMap;

use crate::doc::Document;
use crate::edit::{Step, TextPath};
use crate::footnotes::is_footnote_def_source;
use crate::htmltarget::is_only_link_targets;
use crate::model::{Block, Inline, Marks, RawKind};
use crate::slug::{HeadingTable, heading_text};

/// How explicit anchors (`<a id="..."></a>`) appear in the outline (`outlineAnchors`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorOutlineMode {
    Off,
    Referenced,
    All,
}

/// One entry in the document outline (a heading or a `◇` anchored block).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineItem {
    /// Editable path to this block in [`Document`].
    pub path: TextPath,
    /// Markdown heading level (`1..=6`), or `7` for explicit anchors.
    pub level: u8,
    /// Indentation depth (`level - min_level_shown`, `0` for shallowest).
    pub depth: usize,
    /// Display label with inline formatting/HTML tags stripped.
    pub label: String,
    /// Deduplicated anchor slug matching Electron `desktop/slug.mjs`, or anchor id.
    pub id: String,
    /// 0-based index among all headings in document order (including omitted title).
    pub heading_index: usize,
    /// `true` when nested inside a `<details>` fold (`Step::Details`).
    pub in_fold: bool,
    /// `true` when this row is a `◇` explicit anchor entry rather than a heading.
    pub is_anchor: bool,
    /// The heading drawn with its formatting (`rich_label`), when it has any.
    pub rich: Option<Vec<Inline>>,
    /// Display-math TeX source when an anchor points to a `Block::MathDisplay`,
    /// resolved into rendered text by the UI layer (`marklore-math`).
    pub anchor_math: Option<String>,
    /// Incoming backlink count for this section/block (0 when hidden or unreferenced).
    pub count: usize,
    /// `true` when this row is a level-1 folder index entry (`outline-entry`).
    pub is_index_entry: bool,
}

/// One level-1 entry from a folder index view to interleave into the outline
/// (`src/outline.js::outlineItems`, `src/folder-index-view.js::outlineEntries`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexOutlineEntry {
    pub label: String,
    pub from: usize,
    pub key: String,
    pub slot_ix: usize,
    pub depth: usize,
}

/// Whether `block` holds nothing but empty `<a>` elements that are jump targets
/// (Electron `src/markdown.js::isAnchorParagraphTokens`).
pub fn is_anchor_only(block: &Block) -> bool {
    match block {
        Block::Raw { source, kind: RawKind::Html | RawKind::Other, .. } => is_only_link_targets(source),
        Block::Paragraph(inlines) => {
            let mut html = String::new();
            for i in inlines {
                match i {
                    Inline::Raw { source } => html.push_str(source),
                    Inline::Text { text, .. } if text.trim().is_empty() => {}
                    Inline::SoftBreak => {}
                    _ => return false,
                }
            }
            is_only_link_targets(&html)
        }
        _ => false,
    }
}

/// What a top-level block is to the search for the note's title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleRole {
    /// None of the note's text: front matter, jump targets, link and footnote
    /// definitions.
    Aside,
    Heading(u8),
    Text,
}

impl TitleRole {
    pub fn of(block: &Block) -> Self {
        match block {
            Block::Heading { level, .. } => Self::Heading(*level),
            Block::Raw { kind: RawKind::FrontMatter, .. } => Self::Aside,
            Block::Raw { source, kind: RawKind::Other, .. } if is_footnote_def_source(source) => Self::Aside,
            b if is_anchor_only(b) => Self::Aside,
            _ => Self::Text,
        }
    }
}

/// The `#` heading a note's text begins with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeadingH1 {
    pub block: usize,
    /// No other top-level `#` heading stands in the note: it is the note's title.
    pub only: bool,
}

/// The `#` heading the text begins with, among a note's top-level blocks
/// (Electron `src/markdown.js::markTitle`).
pub fn leading_h1(roles: impl IntoIterator<Item = TitleRole>) -> Option<LeadingH1> {
    let mut roles = roles.into_iter().enumerate();
    let (block, first) = roles.find(|(_, role)| *role != TitleRole::Aside)?;
    (first == TitleRole::Heading(1))
        .then(|| LeadingH1 { block, only: !roles.any(|(_, role)| role == TitleRole::Heading(1)) })
}

/// [`leading_h1`] of an open note.
pub fn doc_leading_h1(doc: &Document) -> Option<LeadingH1> {
    leading_h1(doc.blocks.iter().map(|e| TitleRole::of(&e.block)))
}

/// The top-level block that is the note's title: its only `#` heading, when the
/// text begins with it. The outline leaves it out.
pub fn title_block_index(doc: &Document) -> Option<usize> {
    doc_leading_h1(doc).filter(|h| h.only).map(|h| h.block)
}

fn image_alt(raw: &str) -> Option<&str> {
    let rest = raw.strip_prefix("![")?;
    let end = rest.find("](")?;
    Some(&rest[..end])
}

/// Extracts display label text from heading inlines (matching Electron `outlineParser`:
/// strips inline HTML tags, keeps image alt text, code, math, and formatted text).
pub fn heading_display_label(inlines: &[Inline]) -> String {
    fn push_inlines(inlines: &[Inline], out: &mut String) {
        for i in inlines {
            match i {
                Inline::Text { text, .. } | Inline::Code { text, .. } => out.push_str(text),
                Inline::Math { tex, .. } => {
                    out.push('$');
                    out.push_str(tex);
                    out.push('$');
                }
                Inline::Link { children, .. } | Inline::Html { children, .. } => {
                    push_inlines(children, out);
                }
                Inline::Raw { source } => {
                    if let Some(alt) = image_alt(source) {
                        out.push_str(alt);
                    } else if !source.trim_start().starts_with('<') {
                        out.push_str(source);
                    }
                }
                Inline::SoftBreak | Inline::HardBreak => out.push(' '),
            }
        }
    }
    let mut out = String::new();
    push_inlines(inlines, &mut out);
    out
}

/// A heading's inline content as the outline draws it (Electron
/// `renderHeadingLabel`): links as their text, images as their alt text,
/// inline HTML left out; `None` when nothing in it is formatted, code or a
/// formula (the row then shows `label`).
fn rich_label(inlines: &[Inline]) -> Option<Vec<Inline>> {
    fn push(inlines: &[Inline], out: &mut Vec<Inline>) {
        for i in inlines {
            match i {
                Inline::Link { children, .. } | Inline::Html { children, .. } => push(children, out),
                Inline::Raw { source } if source.trim_start().starts_with('<') => {}
                Inline::Raw { source } => out.push(Inline::Text {
                    text: image_alt(source).unwrap_or(source).to_string(),
                    marks: Marks::default(),
                }),
                other => out.push(other.clone()),
            }
        }
    }
    let mut out = Vec::new();
    push(inlines, &mut out);
    out.iter()
        .any(|i| match i {
            Inline::Text { marks, .. } => *marks != Marks::default(),
            Inline::Code { .. } | Inline::Math { .. } => true,
            _ => false,
        })
        .then_some(out)
}

struct CollectedAnchor {
    id: String,
    path: TextPath,
    label: String,
    anchor_math: Option<String>,
    in_fold: bool,
}

fn anchor_label_and_math(block: &Block, id: &str) -> (String, Option<String>) {
    if let Some(tex) = crate::ctxanchor::block_display_math(block) {
        return (id.to_string(), Some(tex.to_string()));
    }
    let lbl = crate::ctxanchor::block_display_label(block);
    let label = if lbl.is_empty() { id.to_string() } else { lbl };
    (label, None)
}

fn collect_anchors_in_slice(
    items: Vec<(TextPath, &Block)>,
    in_fold: bool,
    out: &mut Vec<CollectedAnchor>,
) {
    for k in 0..items.len() {
        let (ref path, block) = items[k];
        if is_anchor_only(block) {
            if let Some(id) = crate::ctxanchor::anchor_only_block_id(block) {
                if let Some((target_path, target_block)) = items[k + 1..].iter().find(|(_, b)| !is_anchor_only(b)) {
                    if !matches!(target_block, Block::Heading { .. }) {
                        let (label, anchor_math) = anchor_label_and_math(target_block, &id);
                        out.push(CollectedAnchor {
                            id: id.clone(),
                            path: target_path.clone(),
                            label,
                            anchor_math,
                            in_fold,
                        });
                    }
                }
            }
            continue;
        }
        if !matches!(
            block,
            Block::Heading { .. }
                | Block::Raw {
                    kind: RawKind::FrontMatter | RawKind::Rule,
                    ..
                }
        ) {
            if let Some(id) = crate::ctxanchor::block_explicit_anchor(block) {
                // Only count as an inline anchor on this block when it isn't a container whose first child carries it.
                let from_child = match block {
                    Block::Quote(children) => children.first().and_then(crate::ctxanchor::block_explicit_anchor).is_some(),
                    _ => false,
                };
                if !from_child {
                    let (label, anchor_math) = anchor_label_and_math(block, &id);
                    out.push(CollectedAnchor {
                        id: id.clone(),
                        path: path.clone(),
                        label,
                        anchor_math,
                        in_fold,
                    });
                }
            }
        }
        match block {
            Block::Quote(children) => {
                collect_anchors_in_slice(
                    children
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            let mut p = path.clone();
                            p.steps.push(Step::Quote(i));
                            (p, c)
                        })
                        .collect(),
                    in_fold,
                    out,
                );
            }
            Block::Details { children, .. } => {
                collect_anchors_in_slice(
                    children
                        .iter()
                        .enumerate()
                        .skip(1)
                        .map(|(i, c)| {
                            let mut p = path.clone();
                            p.steps.push(Step::Details(i));
                            (p, c)
                        })
                        .collect(),
                    true,
                    out,
                );
            }
            Block::List { items, .. } => {
                for (i, item) in items.iter().enumerate() {
                    collect_anchors_in_slice(
                        item.blocks
                            .iter()
                            .enumerate()
                            .map(|(c, child)| {
                                let mut p = path.clone();
                                p.steps.push(Step::List(i, c));
                                (p, child)
                            })
                            .collect(),
                        in_fold,
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

/// Extracts outline items from `doc` in document order, omitting the sole leading H1 title
/// and normalizing `depth` relative to the shallowest heading level shown.
pub fn extract_outline(doc: &Document) -> Vec<OutlineItem> {
    extract_outline_with_anchors(doc, AnchorOutlineMode::Off, &HashMap::new())
}

/// The headings that get a section fold: top-level outline headings, outside
/// `<details>` folds and table cells, as `(block, level, id)` in order. A
/// section fold is named by its position here (`ExportOptions::folded_headings`).
pub fn section_headings(doc: &Document) -> Vec<(usize, u8, String)> {
    extract_outline(doc)
        .into_iter()
        .filter(|i| i.path.steps.is_empty() && i.path.cell.is_none() && !i.in_fold)
        .map(|i| (i.path.block, i.level, i.id))
        .collect()
}

/// The byte spans in `src` of the [`section_headings`] of `src` opened as a
/// note, or `None` when the note does not save back to `src` byte for byte.
pub fn section_heading_spans(src: &str) -> Option<Vec<std::ops::Range<usize>>> {
    let doc = Document::open(src);
    section_heading_spans_from_doc(&doc, src)
}

/// [`section_heading_spans`] reusing an already-opened [`Document`].
pub(crate) fn section_heading_spans_from_doc(
    doc: &Document,
    src: &str,
) -> Option<Vec<std::ops::Range<usize>>> {
    let (saved, ranges) = doc.save_with_ranges();
    (saved == src)
        .then(|| section_headings(doc).into_iter().filter_map(|(b, _, _)| ranges.get(b).cloned()).collect())
}

/// Extracts outline items including heading backlink counts and `◇` anchored blocks
/// according to `mode` (`src/backlinks.js::decorateOutline`).
pub fn extract_outline_with_anchors(
    doc: &Document,
    mode: AnchorOutlineMode,
    block_counts: &HashMap<usize, usize>,
) -> Vec<OutlineItem> {
    let title_ix = title_block_index(doc);
    let table = HeadingTable::from_doc(doc);
    let mut items = Vec::new();
    for (idx, h) in table.headings().iter().enumerate() {
        if h.path.steps.is_empty() && title_ix == Some(h.path.block) {
            continue;
        }
        let Some(Block::Heading { content, .. }) = doc.node(&h.path) else {
            continue;
        };
        items.push(OutlineItem {
            path: h.path.clone(),
            level: h.level,
            depth: 0,
            label: heading_display_label(content),
            id: h.id.clone(),
            heading_index: idx,
            in_fold: h.in_fold,
            is_anchor: false,
            rich: rich_label(content),
            anchor_math: None,
            count: 0,
            is_index_entry: false,
        });
    }
    if let Some(top) = items.iter().map(|item| item.level).min() {
        for item in &mut items {
            item.depth = (item.level - top) as usize;
        }
    }
    if mode == AnchorOutlineMode::Off {
        return items;
    }

    for item in &mut items {
        if item.path.steps.is_empty() {
            item.count = block_counts.get(&item.path.block).copied().unwrap_or(0);
        }
    }

    let mut anchors = Vec::new();
    collect_anchors_in_slice(
        doc.blocks
            .iter()
            .enumerate()
            .map(|(ix, e)| (TextPath::top(ix), &e.block))
            .collect(),
        false,
        &mut anchors,
    );
    if anchors.is_empty() {
        return items;
    }

    // Group anchors by their preceding heading index (`None` => above first listed heading).
    let heading_paths: Vec<(usize, TextPath, usize)> = items
        .iter()
        .enumerate()
        .map(|(ix, h)| (ix, h.path.clone(), h.depth))
        .collect();
    let mut top_anchors: Vec<OutlineItem> = Vec::new();
    let mut under_heading: Vec<Vec<OutlineItem>> = vec![Vec::new(); heading_paths.len()];
    for a in anchors {
        let count = if a.path.steps.is_empty() {
            block_counts.get(&a.path.block).copied().unwrap_or(0)
        } else {
            // Top-level backlink targets resolve anchors inside blocks to the top-level block index.
            block_counts.get(&a.path.block).copied().unwrap_or(0)
        };
        if mode == AnchorOutlineMode::Referenced && count == 0 {
            continue;
        }
        let parent = heading_paths
            .iter()
            .rfind(|(_, hp, _)| *hp <= a.path)
            .map(|(ix, _, d)| (*ix, *d));
        let depth = parent.map_or(0, |(_, d)| d + 1);
        let entry = OutlineItem {
            path: a.path,
            level: 7,
            depth,
            label: a.label,
            id: a.id,
            heading_index: 0,
            in_fold: a.in_fold,
            is_anchor: true,
            rich: None,
            anchor_math: a.anchor_math,
            count,
            is_index_entry: false,
        };
        match parent {
            Some((h_ix, _)) => under_heading[h_ix].push(entry),
            None => top_anchors.push(entry),
        }
    }

    let mut combined = Vec::with_capacity(items.len() + top_anchors.len());
    combined.extend(top_anchors);
    for (h_ix, h) in items.into_iter().enumerate() {
        combined.push(h);
        combined.append(&mut under_heading[h_ix]);
    }
    combined
}

/// Interleaves a folder index page's level-1 entries with its headings
/// (`src/outline.js::outlineItems`), setting each entry's level one step below
/// the preceding heading (or level 1 if before any heading) and normalizing `depth`.
pub fn merge_index_entries(
    headings: Vec<(usize, OutlineItem)>,
    entries: &[IndexOutlineEntry],
) -> Vec<OutlineItem> {
    let mut combined: Vec<(usize, u8, OutlineItem)> =
        Vec::with_capacity(headings.len() + entries.len());
    for (from, item) in headings {
        combined.push((from, 0, item));
    }
    if !entries.is_empty() {
        for entry in entries {
            combined.push((
                entry.from,
                1,
                OutlineItem {
                    path: TextPath::top(entry.slot_ix),
                    level: 1,
                    depth: entry.depth,
                    label: entry.label.clone(),
                    id: entry.key.clone(),
                    heading_index: 0,
                    in_fold: false,
                    is_anchor: false,
                    rich: None,
                    anchor_math: None,
                    count: 0,
                    is_index_entry: true,
                },
            ));
        }
        combined.sort_by_key(|(from, kind, _)| (*from, *kind));
        let mut base: u8 = 1;
        for (_, _, item) in &mut combined {
            if !item.is_index_entry {
                base = item.level;
            } else {
                item.level = base.saturating_add(1).saturating_add(item.depth as u8);
            }
        }
    }
    let mut items: Vec<OutlineItem> = combined.into_iter().map(|(_, _, item)| item).collect();
    if let Some(top) = items.iter().map(|item| item.level).min() {
        for item in &mut items {
            item.depth = item.level.saturating_sub(top) as usize;
        }
    }
    items
}

fn block_node_is_opaque_for_outline(block: &Block) -> bool {
    matches!(block, Block::Raw { kind: RawKind::FrontMatter, .. })
        || is_anchor_only(block)
        || crate::ctxanchor::block_explicit_anchor(block).is_some()
}

/// Whether a top-level block can change the outline when it changes: it holds
/// a heading (at any depth), or it is front matter, an anchor-only paragraph,
/// or a block carrying an explicit anchor.
pub fn block_affects_outline(block: &Block) -> bool {
    crate::slug::walk_block(block, 0, |_, b, _| {
        (matches!(b, Block::Heading { .. }) || block_node_is_opaque_for_outline(b)).then_some(())
    })
    .is_some()
}

/// What a single top-level block contributes to the outline, so an in-place
/// edit inside a container (columns, fold, list, quote) can keep the cached
/// outline when none of that block's headings changed path or text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockOutlineSig {
    /// `true` for top-level headings, front matter, anchor-only blocks, or any
    /// block carrying/containing an explicit anchor (always rebuild on edit).
    pub opaque: bool,
    /// Headings nested inside a container block (`!steps.is_empty()`), as
    /// `(steps, level, in_fold, heading_text, display_label, rich_label)`.
    pub headings: Vec<(Vec<Step>, u8, bool, String, String, Option<Vec<Inline>>)>,
}

impl BlockOutlineSig {
    /// Whether this block contributes anything to the outline.
    pub fn affects_outline(&self) -> bool {
        self.opaque || !self.headings.is_empty()
    }
}

/// Computes the outline contribution of a single top-level block.
pub fn block_outline_sig(block: &Block) -> BlockOutlineSig {
    if matches!(block, Block::Heading { .. }) {
        return BlockOutlineSig { opaque: true, headings: Vec::new() };
    }
    let mut headings = Vec::new();
    let opaque = crate::slug::walk_block(block, 0, |path, b, in_fold| {
        if block_node_is_opaque_for_outline(b) {
            return Some(());
        }
        if let Block::Heading { level, content } = b {
            headings.push((
                path.steps.clone(),
                *level,
                in_fold,
                heading_text(content),
                heading_display_label(content),
                rich_label(content),
            ));
        }
        None
    })
    .is_some();
    if opaque {
        headings.clear();
    }
    BlockOutlineSig { opaque, headings }
}

/// Returns the indices in `items` forming the heading ancestry chain ending at `current_ix`
/// (each ancestor having strictly smaller `level` than the next).
pub fn heading_ancestors(items: &[OutlineItem], current_ix: Option<usize>) -> Vec<usize> {
    let Some(start) = current_ix.filter(|&i| i < items.len()) else {
        return Vec::new();
    };
    let ix = if items[start].is_anchor {
        match (0..start).rev().find(|&i| !items[i].is_anchor) {
            Some(h) => h,
            None => return Vec::new(),
        }
    } else {
        start
    };
    let mut chain = vec![ix];
    let mut level = items[ix].level;
    for i in (0..ix).rev() {
        if !items[i].is_anchor && items[i].level < level {
            chain.push(i);
            level = items[i].level;
            if level <= 1 {
                break;
            }
        }
    }
    chain.reverse();
    chain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_headings_carry_their_rich_label() {
        let doc = Document::open("# T\n\n## **Area** $x^2$ and `code` [link](a.md) ![Plot](p.png) <b>x</b>\n\n## Plain [link](a.md)\n");
        let items = extract_outline(&doc);
        let rich = items[0].rich.as_ref().expect("formatted heading");
        assert!(matches!(&rich[0], Inline::Text { text, marks } if text == "Area" && marks.strong));
        assert!(rich.iter().any(|i| matches!(i, Inline::Math { tex, .. } if tex == "x^2")));
        assert!(rich.iter().any(|i| matches!(i, Inline::Code { text, .. } if text == "code")));
        assert!(!rich.iter().any(|i| matches!(i, Inline::Link { .. } | Inline::Raw { .. })));
        let text: String = rich.iter().filter_map(|i| match i {
            Inline::Text { text, .. } => Some(text.as_str()),
            _ => None,
        }).collect();
        assert!(text.contains("link") && text.contains("Plot") && !text.contains('<'));
        assert_eq!(items[1].rich, None);
    }

    #[test]
    fn an_anchor_may_have_spaces_around_the_equals_sign() {
        for (line, anchor) in [
            ("<a id = \"x\"></a>", true),
            ("<A Name =\"x\"></A>", true),
            ("<a id = \"x\"></a> text", false),
            ("<a></a>", false),
            ("<a href=\"b.md\"></a>", false),
            ("<abbr id=\"x\"></abbr>", false),
            ("<a grid=\"x\"></a>", false),
        ] {
            let doc = Document::open(&format!("a\n\n{line}\n\nb\n"));
            assert_eq!(is_anchor_only(&doc.blocks[1].block), anchor, "{line}");
        }
    }

    #[test]
    fn sole_leading_h1_is_omitted_as_title_after_frontmatter_and_anchors() {
        let src = "---\ntitle: Note\n---\n\n<a id=\"top\"></a>\n\n# Note Title\n\n## Sec A\n\n### Sub A\n";
        let doc = Document::open(src);
        let items = extract_outline(&doc);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "Sec A");
        assert_eq!(items[0].level, 2);
        assert_eq!(items[0].depth, 0);
        assert_eq!(items[0].heading_index, 1);
        assert_eq!(items[1].label, "Sub A");
        assert_eq!(items[1].level, 3);
        assert_eq!(items[1].depth, 1);
    }

    #[test]
    fn multiple_top_level_h1_headings_are_all_kept() {
        let src = "# First\n\n## Child\n\n# Second\n";
        let doc = Document::open(src);
        let items = extract_outline(&doc);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].label, "First");
        assert_eq!(items[0].depth, 0);
        assert_eq!(items[1].label, "Child");
        assert_eq!(items[1].depth, 1);
        assert_eq!(items[2].label, "Second");
        assert_eq!(items[2].depth, 0);
    }

    #[test]
    fn six_levels_plus_headings_in_quotes_folds_and_lists() {
        let src = "\
# Title

## L2

### L3

#### L4

##### L5

###### L6

> ### Quoted Heading

<details>
<summary>Folded section</summary>

#### Folded Heading

</details>

- ##### List Heading
";
        let doc = Document::open(src);
        let items = extract_outline(&doc);
        let labels: Vec<(&str, u8, usize, bool)> = items
            .iter()
            .map(|i| (i.label.as_str(), i.level, i.depth, i.in_fold))
            .collect();
        assert_eq!(
            labels,
            vec![
                ("L2", 2, 0, false),
                ("L3", 3, 1, false),
                ("L4", 4, 2, false),
                ("L5", 5, 3, false),
                ("L6", 6, 4, false),
                ("Quoted Heading", 3, 1, false),
                ("Folded Heading", 4, 2, true),
                ("List Heading", 5, 3, false),
            ]
        );
        assert!(matches!(items[5].path.steps.as_slice(), [Step::Quote(0)]));
        assert!(matches!(items[6].path.steps.as_slice(), [Step::Details(1)]));
        assert!(matches!(items[7].path.steps.as_slice(), [Step::List(0, 0)]));
    }

    #[test]
    fn duplicate_slugs_and_inline_formatting_match_electron() {
        let src = "# Title\n\n## A\n\n## **A-1**\n\n## `A` <span>tag</span> $x^2$\n";
        let doc = Document::open(src);
        let items = extract_outline(&doc);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id, "a");
        assert_eq!(items[1].id, "a-1");
        assert_eq!(items[2].label, "A tag $x^2$");
        assert_eq!(items[2].id, "a-tag-x2");

        let src2 = "## A\n\n## A-1\n\n## A\n";
        let items2 = extract_outline(&Document::open(src2));
        assert_eq!(
            items2.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "a-1", "a-2"]
        );
    }

    #[test]
    fn heading_ancestors_builds_strictly_ascending_chain() {
        let src = "## Top\n\n### Mid\n\n##### Deep\n\n### Sibling\n";
        let items = extract_outline(&Document::open(src));
        assert_eq!(heading_ancestors(&items, Some(0)), vec![0]);
        assert_eq!(heading_ancestors(&items, Some(2)), vec![0, 1, 2]);
        assert_eq!(heading_ancestors(&items, Some(3)), vec![0, 3]);
        assert_eq!(heading_ancestors(&items, None), Vec::<usize>::new());
    }

    #[test]
    fn blocks_that_can_change_the_outline() {
        let src = "---\na: 1\n---\n\nPlain text.\n\n> quoted\n\n> ## Quoted\n\n- item\n\nText.\n\n- ### In list\n\n<a id=\"x\"></a>\n\n## H\n";
        let doc = Document::open(src);
        let flags: Vec<bool> = doc.blocks.iter().map(|e| block_affects_outline(&e.block)).collect();
        assert_eq!(flags, vec![true, false, false, true, false, false, true, true, true]);
    }

    #[test]
    fn empty_or_title_only_note_has_empty_outline() {
        assert!(extract_outline(&Document::open("")).is_empty());
        assert!(extract_outline(&Document::open("# Only Title\n\nBody text.\n")).is_empty());
    }

    #[test]
    fn outline_anchors_respect_off_referenced_and_all_modes() {
        let src = concat!(
            "# Title\n\n",
            "<a id=\"top-def\"></a>\n\n",
            "**定义（顶层）。** Top paragraph.\n\n",
            "## Section A\n\n",
            "<a id=\"heading-anchor\"></a>\n\n",
            "### Sub Heading\n\n",
            "<a id=\"def-erm\"></a>\n\n",
            "**定义（ERM）：** Empirical risk minimization.\n\n",
            "<a id=\"thm-unref\"></a>\n\n",
            "**定理（未引用）：** A very long theorem statement that exceeds forty characters in total length here.\n",
        );
        let doc = Document::open(src);
        let top_def_bix = 2usize; // 0:Title, 1:anchor, 2:Top para
        let sec_a_bix = 3usize;
        let erm_bix = 7usize;
        let counts = HashMap::from([(top_def_bix, 2usize), (sec_a_bix, 3usize), (erm_bix, 1usize)]);

        // Off mode: headings only, no counts, no anchors.
        let off = extract_outline_with_anchors(&doc, AnchorOutlineMode::Off, &counts);
        assert_eq!(off.len(), 2);
        assert!(off.iter().all(|i| !i.is_anchor && i.count == 0));

        // Referenced mode: counts on headings, referenced anchors only (heading-anchor skipped).
        let ref_items = extract_outline_with_anchors(&doc, AnchorOutlineMode::Referenced, &counts);
        let summary: Vec<(&str, bool, usize, usize)> = ref_items
            .iter()
            .map(|i| (i.label.as_str(), i.is_anchor, i.depth, i.count))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("定义（顶层）", true, 0, 2),
                ("Section A", false, 0, 3),
                ("Sub Heading", false, 1, 0),
                ("定义（ERM）", true, 2, 1),
            ]
        );

        // All mode: includes unreferenced anchor with 40-char truncation and count 0.
        let all_items = extract_outline_with_anchors(&doc, AnchorOutlineMode::All, &counts);
        assert_eq!(all_items.len(), 5);
        assert_eq!(all_items[4].id, "thm-unref");
        assert!(all_items[4].is_anchor);
        assert_eq!(all_items[4].depth, 2);
        assert_eq!(all_items[4].count, 0);
        assert_eq!(all_items[4].label, "定理（未引用）");
    }

    #[test]
    fn math_anchors_defer_tex_instead_of_raw_tex_label() {
        let src = "# Title\n\n<a id=\"eq-ft\"></a>\n\n$$\n\\hat{f}(\\omega) = \\int_{-\\infty}^{\\infty} f(t) e^{-i \\omega t} \\, dt \\tag{1}\n$$\n";
        let doc = Document::open(src);
        let items = extract_outline_with_anchors(&doc, AnchorOutlineMode::All, &HashMap::new());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "eq-ft");
        assert_eq!(items[0].label, "eq-ft");
        assert!(!items[0].label.contains("\\hat"));
        assert!(items[0].anchor_math.as_deref().is_some_and(|t| t.contains("\\hat{f}")));
    }

    #[test]
    fn index_entries_interleave_with_headings_like_electron() {
        // Headings + entries before/after ## and ### headings.
        let doc = Document::open("# Folder Title\n\n## Section A\n\n### Sub A\n\n## Section B\n");
        let raw_headings = extract_outline(&doc);
        let headings = vec![
            (16, raw_headings[0].clone()),
            (30, raw_headings[1].clone()),
            (41, raw_headings[2].clone()),
        ];
        let entries = vec![
            IndexOutlineEntry {
                label: "Intro".into(),
                from: 15,
                key: "own:2".into(),
                slot_ix: 1,
                depth: 0,
            },
            IndexOutlineEntry {
                label: "Alpha".into(),
                from: 29,
                key: "own:4".into(),
                slot_ix: 3,
                depth: 0,
            },
            IndexOutlineEntry {
                label: "Deep".into(),
                from: 40,
                key: "own:6".into(),
                slot_ix: 5,
                depth: 0,
            },
            IndexOutlineEntry {
                label: "Beta".into(),
                from: 55,
                key: "own:8".into(),
                slot_ix: 7,
                depth: 0,
            },
        ];
        let merged = merge_index_entries(headings, &entries);
        let summary: Vec<(&str, bool, u8, usize, usize)> = merged
            .iter()
            .map(|i| (i.label.as_str(), i.is_index_entry, i.level, i.depth, i.path.block))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("Intro", true, 2, 0, 1),
                ("Section A", false, 2, 0, 1),
                ("Alpha", true, 3, 1, 3),
                ("Sub A", false, 3, 1, 2),
                ("Deep", true, 4, 2, 5),
                ("Section B", false, 2, 0, 3),
                ("Beta", true, 3, 1, 7),
            ]
        );

        // No subheadings (sole H1 title omitted) -> entries all depth 0.
        let no_sub = Document::open("# Plain Index\n");
        assert!(extract_outline(&no_sub).is_empty());
        let plain_entries = vec![
            IndexOutlineEntry { label: "One".into(), from: 15, key: "own:2".into(), slot_ix: 1, depth: 0 },
            IndexOutlineEntry { label: "Two".into(), from: 30, key: "own:3".into(), slot_ix: 2, depth: 0 },
        ];
        let plain_merged = merge_index_entries(Vec::new(), &plain_entries);
        assert_eq!(
            plain_merged.iter().map(|i| (i.label.as_str(), i.level, i.depth, i.is_index_entry)).collect::<Vec<_>>(),
            vec![("One", 2, 0, true), ("Two", 2, 0, true)]
        );

        // Generated folder page (no headings) -> entries all depth 0.
        let gen_entries = vec![
            IndexOutlineEntry { label: "a".into(), from: 15, key: "gen:a.md".into(), slot_ix: 1, depth: 0 },
            IndexOutlineEntry { label: "b".into(), from: 16, key: "gen:b.md".into(), slot_ix: 2, depth: 0 },
        ];
        let gen_merged = merge_index_entries(Vec::new(), &gen_entries);
        assert_eq!(
            gen_merged.iter().map(|i| (i.label.as_str(), i.depth, i.is_index_entry)).collect::<Vec<_>>(),
            vec![("a", 0, true), ("b", 0, true)]
        );
    }
}
