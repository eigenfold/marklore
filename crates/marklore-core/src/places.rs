//! Source byte ranges and line starts recorded once while reading Markdown.
//!
//! Containers (quotes, columns, folds, lists) translate child ranges in one
//! place through [`PlaceNode::map_ranges`], and callers read heading spans,
//! fold tags, footnote reference locations, and HTML jump targets from the
//! same tree instead of walking or re-scanning the source separately.

use std::collections::HashMap;
use std::ops::Range;

use crate::edit::{Step, TextPath};
use crate::htmltarget::HtmlTarget;
use crate::model::RawKind;

/// Byte offset of each line start in a note, shared by heading, footnote,
/// jump-target, and export line lookups (1-based line numbers).
#[derive(Debug, Clone, Default)]
pub struct LineStarts {
    starts: Vec<usize>,
}

impl LineStarts {
    pub fn of(src: &str) -> Self {
        Self {
            starts: crate::properties::line_ranges(src).map(|(r, _)| r.start).collect(),
        }
    }

    pub fn line_of(&self, byte: usize) -> u32 {
        self.starts.partition_point(|&s| s <= byte).max(1) as u32
    }

    pub fn lines_of(&self, range: &Range<usize>) -> (u32, u32) {
        let start = self.line_of(range.start);
        let end_byte = if range.end > range.start { range.end - 1 } else { range.start };
        (start, self.line_of(end_byte).max(start))
    }
}

/// Kind of block carrying footnote references for `(line, kind)` lookup in export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BlockRefKind {
    Paragraph,
    Heading,
    Table,
    DetailsSummary,
    RawHtml,
}

/// Whose folds a reading notes the opening tags of.
#[derive(Clone, Copy)]
pub(crate) enum FoldReader {
    /// The note's: every raw block in it is a block of its own.
    Note,
    /// Those of a raw block drawn this deep (`rawview::raw_depth`).
    Raw(usize),
}

impl FoldReader {
    /// The opening tags in a raw block standing behind `quotes` quotes: those
    /// of the folds its drawing shows, so none where it is shown as source.
    pub(crate) fn raw_tags(self, kind: RawKind, source: &str, quotes: usize) -> Vec<Range<usize>> {
        match self {
            Self::Note => crate::rawview::raw_texts_cached(kind, source).fold_tags().to_vec(),
            Self::Raw(depth) => crate::rawview::raw_depth(kind, depth + quotes)
                .map(|depth| crate::rawview::raw_texts(kind, source, depth).inner_spans)
                .unwrap_or_else(|| vec![0..source.len()]),
        }
    }

    /// For the columns standing behind `quotes` quotes, whose own quotes are
    /// counted anew.
    pub(crate) fn in_columns(self, quotes: usize) -> Self {
        match self {
            Self::Note => Self::Note,
            Self::Raw(depth) => Self::Raw(depth + quotes),
        }
    }
}

/// Which place information a parse should record. Normal editing passes `None`
/// and pays no allocation cost.
#[derive(Clone, Copy, Default)]
pub(crate) struct PlaceNeed {
    pub(crate) headings: bool,
    pub(crate) locs: bool,
    pub(crate) targets: bool,
    pub(crate) folds: Option<FoldReader>,
}

impl PlaceNeed {
    pub(crate) const HEADINGS: Self = Self {
        headings: true,
        locs: false,
        targets: false,
        folds: None,
    };

    pub(crate) const LOCS: Self = Self {
        headings: false,
        locs: true,
        targets: false,
        folds: None,
    };

    pub(crate) const TARGETS: Self = Self {
        headings: false,
        locs: false,
        targets: true,
        folds: None,
    };

    pub(crate) const fn folds(reader: FoldReader) -> Self {
        Self {
            headings: false,
            locs: false,
            targets: false,
            folds: Some(reader),
        }
    }

    pub(crate) fn in_columns(self, quotes: usize) -> Self {
        Self {
            folds: self.folds.map(|reader| reader.in_columns(quotes)),
            ..self
        }
    }
}

/// An HTML jump target paired with the exact source byte range of its open tag.
#[derive(Debug, Clone)]
pub(crate) struct TargetSpan {
    pub(crate) range: Range<usize>,
    pub(crate) target: HtmlTarget,
}

/// A tag, or the byte map for a footnote body. Only the footnote index
/// decides which bodies exist. Inline references also need their source
/// and cell to identify the occurrence within the containing block.
#[derive(Debug, Clone)]
pub(crate) enum TargetSlot {
    Html(TargetSpan),
    Footnote {
        inline: Option<String>,
        cell: Option<(usize, usize)>,
        places: Vec<usize>,
    },
}

impl TargetSlot {
    pub(crate) fn map_range(
        mut self,
        map: impl Fn(Range<usize>) -> Option<Range<usize>>,
    ) -> Option<Self> {
        match &mut self {
            Self::Html(ts) => ts.range = map(ts.range.clone())?,
            Self::Footnote { places, .. } => {
                for at in places {
                    *at = map(*at..*at)?.start;
                }
            }
        }
        Some(self)
    }
}

/// Opener information for an HTML block matching `<details>...<summary>...</summary>`,
/// retained until `details::fold_blocks_with_places` pairs it with `</details>`.
#[derive(Debug, Clone)]
pub(crate) struct DetailsOpenPlace {
    pub(crate) open_tag: Option<Range<usize>>,
    pub(crate) head_targets: Vec<TargetSlot>,
    pub(crate) summary_targets: Vec<TargetSlot>,
}

/// Place information for a folded `Block::Details`.
#[derive(Debug)]
pub(crate) struct DetailsPlace {
    pub(crate) open_tag: Option<Range<usize>>,
    pub(crate) head_targets: Vec<TargetSlot>,
    pub(crate) children: Vec<PlaceNode>,
}

/// Place information for a `Block::Raw`.
#[derive(Debug, Clone, Default)]
pub(crate) struct RawPlace {
    pub(crate) ref_loc: Option<(usize, BlockRefKind)>,
    pub(crate) raw_tags: Vec<Range<usize>>,
    pub(crate) targets: Vec<TargetSlot>,
    pub(crate) details_open: Option<DetailsOpenPlace>,
}

impl RawPlace {
    pub(crate) fn is_empty(&self) -> bool {
        self.ref_loc.is_none()
            && self.raw_tags.is_empty()
            && self.targets.is_empty()
            && self.details_open.is_none()
    }
}

/// Tree mirroring parsed [`crate::model::Block`]s that stores source byte
/// ranges for headings, folds, footnote reference blocks, and HTML jump
/// targets. All traversals and `Drop` are iterative so deeply nested notes
/// never overflow the call stack.
#[derive(Debug)]
pub(crate) enum PlaceNode {
    None,
    Paragraph {
        start: Option<usize>,
        targets: Vec<TargetSlot>,
    },
    Heading {
        range: Option<Range<usize>>,
        targets: Vec<TargetSlot>,
    },
    Details(Box<DetailsPlace>),
    Quote(Vec<PlaceNode>),
    List(Vec<Vec<PlaceNode>>),
    Columns(Vec<Vec<PlaceNode>>),
    Raw(Box<RawPlace>),
}

impl Drop for PlaceNode {
    fn drop(&mut self) {
        let mut stack = Vec::new();
        let take_children = |node: &mut PlaceNode, stack: &mut Vec<PlaceNode>| match node {
            PlaceNode::Details(d) => stack.append(&mut d.children),
            PlaceNode::Quote(cs) => stack.append(cs),
            PlaceNode::List(groups) | PlaceNode::Columns(groups) => {
                for mut g in std::mem::take(groups) {
                    stack.append(&mut g);
                }
            }
            PlaceNode::None
            | PlaceNode::Paragraph { .. }
            | PlaceNode::Heading { .. }
            | PlaceNode::Raw(_) => {}
        };
        take_children(self, &mut stack);
        while let Some(mut node) = stack.pop() {
            take_children(&mut node, &mut stack);
        }
    }
}

impl PlaceNode {
    /// Translates every byte range and offset stored in `nodes` through `map`.
    /// Entries whose range cannot be mapped (`None`) become absent or are dropped
    /// rather than collapsing to `0..0`.
    pub(crate) fn map_ranges(
        nodes: &mut [PlaceNode],
        map: impl Fn(Range<usize>) -> Option<Range<usize>>,
    ) {
        let map_slots = |slots: &mut Vec<TargetSlot>,
                         map: &dyn Fn(Range<usize>) -> Option<Range<usize>>| {
            *slots = std::mem::take(slots)
                .into_iter()
                .filter_map(|s| s.map_range(map))
                .collect();
        };
        let mut stack: Vec<&mut PlaceNode> = nodes.iter_mut().collect();
        while let Some(node) = stack.pop() {
            match node {
                PlaceNode::None => {}
                PlaceNode::Paragraph { start, targets } => {
                    *start = start.and_then(|off| map(off..off).map(|r| r.start));
                    map_slots(targets, &map);
                }
                PlaceNode::Heading { range, targets } => {
                    *range = range.take().and_then(&map);
                    map_slots(targets, &map);
                }
                PlaceNode::Details(d) => {
                    d.open_tag = d.open_tag.take().and_then(&map);
                    map_slots(&mut d.head_targets, &map);
                    stack.extend(d.children.iter_mut());
                }
                PlaceNode::Quote(cs) => {
                    stack.extend(cs.iter_mut());
                }
                PlaceNode::List(groups) | PlaceNode::Columns(groups) => {
                    for g in groups.iter_mut() {
                        stack.extend(g.iter_mut());
                    }
                }
                PlaceNode::Raw(r) => {
                    r.ref_loc = r
                        .ref_loc
                        .and_then(|(off, kind)| map(off..off).map(|mr| (mr.start, kind)));
                    r.raw_tags = r.raw_tags.drain(..).filter_map(&map).collect();
                    map_slots(&mut r.targets, &map);
                    if let Some(open) = &mut r.details_open {
                        open.open_tag = open.open_tag.take().and_then(&map);
                        map_slots(&mut open.head_targets, &map);
                        map_slots(&mut open.summary_targets, &map);
                    }
                }
            }
        }
    }

    /// Collects heading source spans in `slug::for_each_heading` pre-order.
    pub(crate) fn collect_heading_spans(nodes: &[PlaceNode], out: &mut Vec<Option<Range<usize>>>) {
        let mut stack: Vec<&PlaceNode> = nodes.iter().rev().collect();
        while let Some(node) = stack.pop() {
            match node {
                PlaceNode::Heading { range, .. } => out.push(range.clone()),
                PlaceNode::Details(d) => stack.extend(d.children.iter().rev()),
                PlaceNode::Quote(cs) => stack.extend(cs.iter().rev()),
                PlaceNode::List(groups) | PlaceNode::Columns(groups) => {
                    for g in groups.iter().rev() {
                        stack.extend(g.iter().rev());
                    }
                }
                PlaceNode::None | PlaceNode::Paragraph { .. } | PlaceNode::Raw(_) => {}
            }
        }
    }

    /// Collects fold opening tags and raw code spans in drawing order.
    pub(crate) fn collect_fold_tags(nodes: &[PlaceNode], out: &mut Vec<Range<usize>>) {
        let mut stack: Vec<&PlaceNode> = nodes.iter().rev().collect();
        while let Some(node) = stack.pop() {
            match node {
                PlaceNode::Details(d) => {
                    if let Some(tag) = &d.open_tag {
                        out.push(tag.clone());
                    }
                    stack.extend(d.children.iter().rev());
                }
                PlaceNode::Quote(cs) => stack.extend(cs.iter().rev()),
                PlaceNode::List(groups) | PlaceNode::Columns(groups) => {
                    for g in groups.iter().rev() {
                        stack.extend(g.iter().rev());
                    }
                }
                PlaceNode::Raw(r) => out.extend(r.raw_tags.iter().cloned()),
                PlaceNode::None | PlaceNode::Paragraph { .. } | PlaceNode::Heading { .. } => {}
            }
        }
    }

    /// Maps every `<details>` opening tag inside a block by `(steps, raw_fold_index)`.
    pub(crate) fn collect_fold_tags_by_path(
        nodes: &[PlaceNode],
        out: &mut HashMap<(Vec<Step>, Option<usize>), Range<usize>>,
    ) {
        let mut stack: Vec<(Vec<Step>, &PlaceNode)> =
            nodes.iter().rev().map(|n| (Vec::new(), n)).collect();
        while let Some((steps, node)) = stack.pop() {
            match node {
                PlaceNode::Details(d) => {
                    if let Some(tag) = &d.open_tag {
                        out.insert((steps.clone(), None), tag.clone());
                    }
                    for (i, c) in d.children.iter().enumerate().rev() {
                        let mut next = steps.clone();
                        next.push(Step::Details(i));
                        stack.push((next, c));
                    }
                }
                PlaceNode::Quote(cs) => {
                    for (i, c) in cs.iter().enumerate().rev() {
                        let mut next = steps.clone();
                        next.push(Step::Quote(i));
                        stack.push((next, c));
                    }
                }
                PlaceNode::List(items) => {
                    for (ii, item) in items.iter().enumerate().rev() {
                        for (bi, c) in item.iter().enumerate().rev() {
                            let mut next = steps.clone();
                            next.push(Step::List(ii, bi));
                            stack.push((next, c));
                        }
                    }
                }
                PlaceNode::Columns(cols) => {
                    for (ci, col) in cols.iter().enumerate().rev() {
                        for (bi, c) in col.iter().enumerate().rev() {
                            let mut next = steps.clone();
                            next.push(Step::Column(ci, bi));
                            stack.push((next, c));
                        }
                    }
                }
                PlaceNode::Raw(r) => {
                    for (k, tag) in r.raw_tags.iter().enumerate() {
                        out.insert((steps.clone(), Some(k)), tag.clone());
                    }
                }
                PlaceNode::None | PlaceNode::Paragraph { .. } | PlaceNode::Heading { .. } => {}
            }
        }
    }

    /// Collects `(line, BlockRefKind) -> TextPath` mappings for export footnote lookup.
    pub(crate) fn collect_ref_locs(
        nodes: &[PlaceNode],
        base_block: usize,
        line_starts: &LineStarts,
        out: &mut HashMap<(u32, BlockRefKind), TextPath>,
    ) {
        let mut stack: Vec<(TextPath, &PlaceNode)> = nodes
            .iter()
            .enumerate()
            .rev()
            .map(|(i, n)| (TextPath::top(base_block + i), n))
            .collect();
        while let Some((path, node)) = stack.pop() {
            match node {
                PlaceNode::None => {}
                PlaceNode::Paragraph { start, .. } => {
                    if let Some(off) = start {
                        out.entry((line_starts.line_of(*off), BlockRefKind::Paragraph))
                            .or_insert(path);
                    }
                }
                PlaceNode::Heading { range, .. } => {
                    if let Some(range) = range {
                        out.entry((line_starts.line_of(range.start), BlockRefKind::Heading))
                            .or_insert(path);
                    }
                }
                PlaceNode::Details(d) => {
                    if let Some(tag) = &d.open_tag {
                        let mut sum = path.clone();
                        sum.steps.push(Step::Details(0));
                        out.entry((line_starts.line_of(tag.start), BlockRefKind::DetailsSummary))
                            .or_insert(sum);
                    }
                    for (i, c) in d.children.iter().enumerate().rev() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::Details(i));
                        stack.push((cp, c));
                    }
                }
                PlaceNode::Quote(cs) => {
                    for (i, c) in cs.iter().enumerate().rev() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::Quote(i));
                        stack.push((cp, c));
                    }
                }
                PlaceNode::List(items) => {
                    for (ii, item) in items.iter().enumerate().rev() {
                        for (bi, c) in item.iter().enumerate().rev() {
                            let mut cp = path.clone();
                            cp.steps.push(Step::List(ii, bi));
                            stack.push((cp, c));
                        }
                    }
                }
                PlaceNode::Columns(cols) => {
                    for (ci, col) in cols.iter().enumerate().rev() {
                        for (bi, c) in col.iter().enumerate().rev() {
                            let mut cp = path.clone();
                            cp.steps.push(Step::Column(ci, bi));
                            stack.push((cp, c));
                        }
                    }
                }
                PlaceNode::Raw(r) => {
                    if let Some((off, kind)) = r.ref_loc {
                        out.entry((line_starts.line_of(off), kind)).or_insert(path);
                    }
                }
            }
        }
    }

    /// Collect targets and footnote bodies in document reading order.
    pub(crate) fn collect_targets(
        nodes: &[PlaceNode],
        base_block: usize,
        out: &mut Vec<(TextPath, TargetSlot)>,
    ) {
        let mut push_slots = |path: &TextPath, slots: &[TargetSlot]| {
            out.extend(slots.iter().cloned().map(|slot| (path.clone(), slot)));
        };
        let mut stack: Vec<(TextPath, &PlaceNode)> = nodes
            .iter()
            .enumerate()
            .rev()
            .map(|(i, n)| (TextPath::top(base_block + i), n))
            .collect();
        while let Some((path, node)) = stack.pop() {
            match node {
                PlaceNode::None => {}
                PlaceNode::Paragraph { targets, .. } | PlaceNode::Heading { targets, .. } => {
                    push_slots(&path, targets);
                }
                PlaceNode::Details(d) => {
                    push_slots(&path, &d.head_targets);
                    for (i, c) in d.children.iter().enumerate().rev() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::Details(i));
                        stack.push((cp, c));
                    }
                }
                PlaceNode::Quote(cs) => {
                    for (i, c) in cs.iter().enumerate().rev() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::Quote(i));
                        stack.push((cp, c));
                    }
                }
                PlaceNode::List(items) => {
                    for (ii, item) in items.iter().enumerate().rev() {
                        for (bi, c) in item.iter().enumerate().rev() {
                            let mut cp = path.clone();
                            cp.steps.push(Step::List(ii, bi));
                            stack.push((cp, c));
                        }
                    }
                }
                PlaceNode::Columns(cols) => {
                    for (ci, col) in cols.iter().enumerate().rev() {
                        for (bi, c) in col.iter().enumerate().rev() {
                            let mut cp = path.clone();
                            cp.steps.push(Step::Column(ci, bi));
                            stack.push((cp, c));
                        }
                    }
                }
                PlaceNode::Raw(r) => {
                    push_slots(&path, &r.targets);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmappable_ranges_become_absent_not_zero() {
        let tgt = || {
            let mut found = Vec::new();
            let _ = crate::htmltarget::visit_html_targets("<a id=\"k\"></a>", |r, target| {
                found.push(TargetSlot::Html(TargetSpan {
                    range: r,
                    target,
                }));
                false
            });
            found
        };
        let mut nodes = vec![
            PlaceNode::Paragraph {
                start: Some(5),
                targets: tgt(),
            },
            PlaceNode::Heading {
                range: Some(10..15),
                targets: tgt(),
            },
            PlaceNode::Details(Box::new(DetailsPlace {
                open_tag: Some(2..9),
                head_targets: tgt(),
                children: Vec::new(),
            })),
            PlaceNode::Raw(Box::new(RawPlace {
                ref_loc: Some((4, BlockRefKind::Table)),
                raw_tags: vec![1..3],
                targets: tgt(),
                details_open: Some(DetailsOpenPlace {
                    open_tag: Some(2..8),
                    head_targets: tgt(),
                    summary_targets: tgt(),
                }),
            })),
        ];
        PlaceNode::map_ranges(&mut nodes, |_| None);

        let ls = LineStarts::of("a\nb\nc\n");
        let mut headings = Vec::new();
        PlaceNode::collect_heading_spans(&nodes, &mut headings);
        assert_eq!(headings, vec![None]);

        let mut folds = Vec::new();
        PlaceNode::collect_fold_tags(&nodes, &mut folds);
        assert!(folds.is_empty());

        let mut by_path = HashMap::new();
        PlaceNode::collect_fold_tags_by_path(&nodes, &mut by_path);
        assert!(by_path.is_empty());

        let mut locs = HashMap::new();
        PlaceNode::collect_ref_locs(&nodes, 0, &ls, &mut locs);
        assert!(locs.is_empty());

        let mut targets = Vec::new();
        PlaceNode::collect_targets(&nodes, 0, &mut targets);
        assert!(targets.is_empty());

        assert!(matches!(&nodes[0], PlaceNode::Paragraph { start: None, targets } if targets.is_empty()));
        assert!(matches!(&nodes[1], PlaceNode::Heading { range: None, targets } if targets.is_empty()));
        assert!(matches!(&nodes[2], PlaceNode::Details(d) if d.open_tag.is_none() && d.head_targets.is_empty()));
        assert!(matches!(&nodes[3], PlaceNode::Raw(r)
            if r.ref_loc.is_none() && r.raw_tags.is_empty() && r.targets.is_empty()
                && r.details_open.as_ref().is_some_and(|d| d.open_tag.is_none()
                    && d.head_targets.is_empty() && d.summary_targets.is_empty())));
    }
}
