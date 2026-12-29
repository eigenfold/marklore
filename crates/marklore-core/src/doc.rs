//! A note as an editable document (ARCHITECTURE.md L1, L2): blocks of the tree, each
//! remembering which block of the file it came from, and saving that writes
//! untouched blocks byte for byte. Ported from the Electron editor's `load`
//! and `write` (`src/rich/markdown.js`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::mem::discriminant;
use std::ops::Range;
use std::sync::Arc;

use crate::edit::TextPath;
use crate::merge::merge_with_defs;
use crate::model::{Block, BlockId, RawKind};
use crate::read::{Span, parse_blocks, parse_blocks_with_heading_spans, split, split_index, with_ref_defs_arc};
use crate::refdefs::RefDefs;
use crate::write::{joins_text_above, write_block};

fn is_index_run(block: &Block) -> bool {
    matches!(block, Block::Raw { kind: RawKind::IndexRun, .. })
}

/// A block as read from the file.
#[derive(Debug, Clone)]
pub struct Slot {
    pub id: BlockId,
    pub node: Block,
    /// Its own text, when the text read as this one block.
    pub text: Option<String>,
    /// What followed it up to the next block (blank lines, line breaks).
    pub gap: String,
    /// Byte span of this block's text in the opened source string.
    pub span: Range<usize>,
    /// For a container block read as one slot, the source byte span in `text`
    /// of each nested `Block::Heading` in `for_each_heading` order (`None` for
    /// headings inside reparsed containers such as quotes or columns).
    pub(crate) heading_spans: Vec<Option<Range<usize>>>,
}

/// A block as it will be written: its text, the slot it came from, whether it is still that
/// slot's kind of block, and whether the text is the slot's own.
type Resolved<'a> = (Cow<'a, str>, Option<usize>, bool, bool);

/// The slot of each top-level block a deletion took, and where it stood.
pub(crate) type LostDefs = Vec<(usize, usize)>;

/// A block of the document now, and the slot it came from (kept through
/// edits of that block; `None` for a new block).
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: BlockId,
    pub block: Block,
    pub origin: Option<usize>,
}

impl Entry {
    pub fn new(block: Block, origin: Option<usize>) -> Self {
        Self { id: BlockId::new(), block, origin }
    }

    pub fn with_id(id: BlockId, block: Block, origin: Option<usize>) -> Self {
        Self { id, block, origin }
    }

    pub fn clone_fresh(&self) -> Self {
        Self { id: BlockId::new(), block: self.block.clone_fresh(), origin: None }
    }
}

#[derive(Debug, Clone)]
pub struct Document {
    lead: String,
    slots: Arc<Vec<Slot>>,
    pub blocks: Vec<Entry>,
    /// Tables as Electron's tree holds them after a table edit, by the text
    /// written for them (a cell's alignment or kind the text cannot show).
    pub(crate) tables: std::collections::HashMap<String, crate::table::Table>,
    /// Table cells as Electron's tree holds them where their text reads
    /// otherwise (a formula open for editing, a pasted line break), by the
    /// text written for the table (`cell.rs`).
    pub(crate) cell_trees: crate::cell::CellTrees,
    /// Counts the writings of a table by its cells (`table_writes`).
    pub(crate) table_writes: u64,
    /// Document-wide link/image reference definitions (`[id]: url "title"`).
    ref_defs: Arc<RefDefs>,
    /// Raw block currently open for local editing (footnote definition or raw
    /// HTML), kept by its block ID across edits.
    open_raw_block: Option<BlockId>,
    /// Transient open/closed state of `<details>` inside `RawKind::Html` blocks (never saved).
    html_details_open: HashMap<(BlockId, usize), bool>,
}

/// One entry in the editor's shadow. An original slot is immutable.
#[derive(Clone, Debug)]
pub enum BlockSnapshot {
    Origin(usize),
    Owned(Arc<Entry>),
}

impl BlockSnapshot {
    pub fn from_entry(entry: &Entry, doc: &Document) -> Self {
        if let Some(ix) = entry.origin
            && doc.slots.get(ix).is_some_and(|s| s.id == entry.id && s.node == entry.block)
        {
            return Self::Origin(ix);
        }
        Self::Owned(Arc::new(entry.clone()))
    }

    pub fn to_entry(&self, doc: &Document) -> Entry {
        match self {
            Self::Origin(ix) => match doc.slots.get(*ix) {
                Some(s) => Entry::with_id(s.id, s.node.clone(), Some(*ix)),
                None => Entry::new(Block::empty_paragraph(), Some(*ix)),
            },
            Self::Owned(entry) => (**entry).clone(),
        }
    }

    pub fn id(&self, doc: &Document) -> Option<BlockId> {
        match self {
            Self::Origin(ix) => doc.slots.get(*ix).map(|s| s.id),
            Self::Owned(entry) => Some(entry.id),
        }
    }

    /// Two snapshots are the same version when their block ID, origin, and content agree.
    pub fn same_version(&self, other: &Self, doc: &Document) -> bool {
        match (self, other) {
            (Self::Origin(a), Self::Origin(b)) => a == b,
            (Self::Owned(a), Self::Owned(b)) if Arc::ptr_eq(a, b) => true,
            _ => self.id(doc) == other.id(doc)
                && self.origin_of() == other.origin_of()
                && self.block(doc) == other.block(doc),
        }
    }

    pub fn eq_entry(&self, entry: &Entry, doc: &Document) -> bool {
        match self {
            Self::Origin(ix) => entry.origin == Some(*ix)
                && doc.slots.get(*ix).is_some_and(|s| s.id == entry.id && s.node == entry.block),
            Self::Owned(e) => e.id == entry.id && e.origin == entry.origin && e.block == entry.block,
        }
    }

    pub fn make_owned_mut(&mut self, doc: &Document) -> &mut Entry {
        if matches!(self, Self::Origin(_)) {
            let entry = self.to_entry(doc);
            *self = Self::Owned(Arc::new(entry));
        }
        match self {
            Self::Owned(arc) => Arc::make_mut(arc),
            Self::Origin(_) => unreachable!(),
        }
    }

    pub fn origin_of(&self) -> Option<usize> {
        match self {
            Self::Origin(ix) => Some(*ix),
            Self::Owned(e) => e.origin,
        }
    }

    pub fn block<'a>(&'a self, doc: &'a Document) -> Option<&'a Block> {
        match self {
            Self::Origin(ix) => doc.slot_node(*ix),
            Self::Owned(e) => Some(&e.block),
        }
    }
}

/// Equal values take the next unused occurrence in reading order. HashMap
/// checks equality even on collisions. Only one compatible change between
/// ordered neighbours is unambiguous when matching a fresh parse.
fn match_seq<T: Eq + std::hash::Hash>(
    old: &[&T],
    new: &[&T],
    compatible: impl Fn(&T, &T) -> bool,
) -> Vec<Option<usize>> {
    if let ([a], [b]) = (old, new) && compatible(*a, *b) {
        return vec![Some(0)];
    }
    let mut positions: HashMap<&T, Vec<usize>> = HashMap::new();
    for (i, &value) in new.iter().enumerate().rev() {
        positions.entry(value).or_default().push(i);
    }
    let mut matched: Vec<_> = old.iter()
        .map(|&v| positions.get_mut(v).and_then(Vec::pop))
        .collect();
    let mut used = vec![false; new.len()];
    for &j in matched.iter().flatten() {
        used[j] = true;
    }
    // A crossing cannot delimit a gap. An ordered boundary has just
    // as many matches on either side of it in both sequences.
    let mut ranks = vec![0; new.len()];
    let mut rank = 0;
    for (j, &taken) in used.iter().enumerate() {
        ranks[j] = rank;
        rank += usize::from(taken);
    }
    let (mut from, mut to, mut seen, mut right) = (0, 0, 0, 0);
    for i in 0..=old.len() {
        let j = if i == old.len() {
            new.len()
        } else if let Some(j) = matched[i] {
            let ordered = right <= j && ranks[j] == seen;
            right = right.max(j + 1);
            seen += 1;
            if !ordered { continue }
            j
        } else {
            continue;
        };
        let mut a = (from..i).filter(|&k| matched[k].is_none());
        let mut b = (to..j).filter(|&k| !used[k]);
        if let (Some(x), None, Some(y), None) = (a.next(), a.next(), b.next(), b.next())
            && compatible(old[x], new[y])
        {
            matched[x] = Some(y);
        }
        from = i + 1;
        to = j + 1;
    }
    matched
}

fn by_content<T: Eq + std::hash::Hash>(old: &[T], new: &[T], compatible: impl Fn(&T, &T) -> bool) -> Vec<Option<usize>> {
    match_seq(&old.iter().collect::<Vec<_>>(), &new.iter().collect::<Vec<_>>(), compatible)
}

type FoldSig<'a> = (Option<(bool, &'a str)>, Vec<(crate::rawview::HtmlSlotKind, &'a str)>);

fn fold_signatures(texts: &crate::rawview::RawTexts) -> Vec<FoldSig<'_>> {
    let n = texts.fold_count();
    let mut out: Vec<FoldSig<'_>> = (0..n).map(|_| (None, Vec::new())).collect();
    for (_, slot) in texts.in_order() {
        if let Some((ix, _)) = slot.details_summary
            && let Some(entry) = out.get_mut(ix)
        {
            entry.0 = Some((slot.written, slot.flat.text.as_str()));
        }
        for &(ix, _) in &slot.enclosing_details {
            if let Some(entry) = out.get_mut(ix) {
                entry.1.push((slot.kind, slot.flat.text.as_str()));
            }
        }
    }
    out
}

fn remap_raw_folds(
    id: BlockId,
    kind: RawKind,
    old_src: &str,
    new_src: &str,
    before: &Arc<RefDefs>,
    after: &Arc<RefDefs>,
    html_details_open: &mut HashMap<(BlockId, usize), bool>,
) {
    if old_src == new_src || !matches!(kind, RawKind::Html | RawKind::Quote) {
        return;
    }
    if !html_details_open.keys().any(|&(k, _)| k == id) {
        return;
    }
    let a = with_ref_defs_arc(before, || crate::rawview::raw_texts_cached(kind, old_src));
    let b = with_ref_defs_arc(after, || crate::rawview::raw_texts_cached(kind, new_src));
    let fold_map = by_content(&fold_signatures(&a), &fold_signatures(&b), |_, _| true);
    let mut moved = Vec::new();
    html_details_open.retain(|&(k, ix), &mut open| {
        if k == id {
            if let Some(Some(new_ix)) = fold_map.get(ix) {
                moved.push(((id, *new_ix), open));
            }
            false
        } else {
            true
        }
    });
    for (key, open) in moved {
        html_details_open.insert(key, open);
    }
}

fn adopt_block(
    old: &Block,
    new: &mut Block,
    before: &Arc<RefDefs>,
    after: &Arc<RefDefs>,
    html_details_open: &mut HashMap<(BlockId, usize), bool>,
) {
    match (old, new) {
        (Block::Raw { id: old_id, kind, source: old_src }, Block::Raw { id: new_id, kind: new_kind, source: new_src }) if kind == new_kind => {
            *new_id = *old_id;
            remap_raw_folds(old_id.get(), *kind, old_src, new_src, before, after, html_details_open);
        }
        (Block::Details { fold: old_fold, children: a }, Block::Details { fold: new_fold, children: b }) => {
            new_fold.id = old_fold.id;
            if old_fold.folded == old_fold.open {
                new_fold.folded = old_fold.folded;
            }
            if let (Some((_, a)), Some((_, b))) = (a.split_first(), b.split_first_mut()) {
                adopt_block_slice(a, b, before, after, html_details_open);
            }
        }
        (Block::Quote(a), Block::Quote(b)) => {
            adopt_block_slice(a, b, before, after, html_details_open);
        }
        (Block::List { items: a, .. }, Block::List { items: b, .. }) => {
            if a == b {
                for (ia, ib) in a.iter().zip(b.iter_mut()) {
                    for (ba, bb) in ia.blocks.iter().zip(ib.blocks.iter_mut()) {
                        adopt_block(ba, bb, before, after, html_details_open);
                    }
                }
                return;
            }
            let items = by_content(a, b, |_, _| false);
            let mut taken = vec![false; b.len()];
            for (i, &target) in items.iter().enumerate() {
                if let Some(j) = target {
                    taken[j] = true;
                    for (ba, bb) in a[i].blocks.iter().zip(b[j].blocks.iter_mut()) {
                        adopt_block(ba, bb, before, after, html_details_open);
                    }
                }
            }
            let av: Vec<&Block> = a.iter().enumerate()
                .filter(|(i, _)| items[*i].is_none())
                .flat_map(|(_, item)| item.blocks.iter())
                .collect();
            let mut b_pos = Vec::new();
            let mut bv = Vec::new();
            for (j, item) in b.iter().enumerate() {
                if !taken[j] {
                    for (k, blk) in item.blocks.iter().enumerate() {
                        b_pos.push((j, k));
                        bv.push(blk);
                    }
                }
            }
            let matched = match_seq(&av, &bv, same_kind);
            for (i, target) in matched.into_iter().enumerate() {
                if let Some(idx) = target {
                    let (j, k) = b_pos[idx];
                    adopt_block(av[i], &mut b[j].blocks[k], before, after, html_details_open);
                }
            }
        }
        (Block::Columns(a), Block::Columns(b)) => {
            for (i, target) in by_content(a, b, |_, _| true).into_iter().enumerate() {
                if let Some(j) = target {
                    adopt_block_slice(&a[i].blocks, &mut b[j].blocks, before, after, html_details_open);
                }
            }
        }
        _ => {}
    }
}

fn adopt_block_slice(
    old: &[Block],
    new: &mut [Block],
    before: &Arc<RefDefs>,
    after: &Arc<RefDefs>,
    html_details_open: &mut HashMap<(BlockId, usize), bool>,
) {
    if old == new {
        for (a, b) in old.iter().zip(new.iter_mut()) {
            adopt_block(a, b, before, after, html_details_open);
        }
        return;
    }
    let matched = by_content(old, new, same_kind);
    for (i, target) in matched.into_iter().enumerate() {
        if let Some(j) = target {
            adopt_block(&old[i], &mut new[j], before, after, html_details_open);
        }
    }
}

fn copy_block_ids(from: &Block, to: &mut Block) {
    match (from, to) {
        (Block::Raw { id: a, .. }, Block::Raw { id: b, .. }) => *b = *a,
        (Block::Details { fold: fa, children: a }, Block::Details { fold: fb, children: b }) => {
            fb.id = fa.id;
            for (ca, cb) in a.iter().zip(b.iter_mut()) {
                copy_block_ids(ca, cb);
            }
        }
        (Block::Quote(a), Block::Quote(b)) => {
            for (ca, cb) in a.iter().zip(b.iter_mut()) {
                copy_block_ids(ca, cb);
            }
        }
        (Block::List { items: a, .. }, Block::List { items: b, .. }) => {
            for (ia, ib) in a.iter().zip(b.iter_mut()) {
                for (ca, cb) in ia.blocks.iter().zip(ib.blocks.iter_mut()) {
                    copy_block_ids(ca, cb);
                }
            }
        }
        (Block::Columns(a), Block::Columns(b)) => {
            for (ca, cb) in a.iter().zip(b.iter_mut()) {
                for (ba, bb) in ca.blocks.iter().zip(cb.blocks.iter_mut()) {
                    copy_block_ids(ba, bb);
                }
            }
        }
        _ => {}
    }
}

/// What the reader folded in some blocks, and the text the places of folds in
/// `html_details_open` belong to.
#[derive(Default)]
struct LiveFolds<'a> {
    folded: HashMap<BlockId, bool>,
    raw: HashMap<BlockId, (RawKind, &'a str)>,
}

fn collect_live_folds<'a>(block: &'a Block, out: &mut LiveFolds<'a>) {
    match block {
        Block::Details { fold, children } => {
            out.folded.insert(fold.id, fold.folded);
            for child in children {
                collect_live_folds(child, out);
            }
        }
        Block::Quote(children) => {
            for child in children {
                collect_live_folds(child, out);
            }
        }
        Block::List { items, .. } => {
            for item in items {
                for child in &item.blocks {
                    collect_live_folds(child, out);
                }
            }
        }
        Block::Columns(cols) => {
            for col in cols {
                for child in &col.blocks {
                    collect_live_folds(child, out);
                }
            }
        }
        Block::Raw { id, kind, source } => {
            out.raw.insert(id.get(), (*kind, source.as_str()));
        }
        Block::Paragraph(_) | Block::Heading { .. } | Block::MathDisplay { .. } => {}
    }
}

fn apply_live_folds(
    block: &mut Block,
    live: &LiveFolds,
    refs: &Arc<RefDefs>,
    html_details_open: &mut HashMap<(BlockId, usize), bool>,
) {
    match block {
        Block::Details { fold, children } => {
            if let Some(&folded) = live.folded.get(&fold.id) {
                fold.folded = folded;
            }
            for child in children {
                apply_live_folds(child, live, refs, html_details_open);
            }
        }
        Block::Quote(children) => {
            for child in children {
                apply_live_folds(child, live, refs, html_details_open);
            }
        }
        Block::List { items, .. } => {
            for item in items {
                for child in &mut item.blocks {
                    apply_live_folds(child, live, refs, html_details_open);
                }
            }
        }
        Block::Columns(cols) => {
            for col in cols {
                for child in &mut col.blocks {
                    apply_live_folds(child, live, refs, html_details_open);
                }
            }
        }
        Block::Raw { id, kind, source } => {
            if let Some((_, was)) = live.raw.get(&id.get()).filter(|(k, _)| *k == *kind) {
                remap_raw_folds(id.get(), *kind, was, source, refs, refs, html_details_open);
            }
        }
        Block::Paragraph(_) | Block::Heading { .. } | Block::MathDisplay { .. } => {}
    }
}

fn check_dup_block(block: &Block, seen: &mut HashSet<BlockId>) -> Option<BlockId> {
    if let Some(id) = block.id() && !seen.insert(id) {
        return Some(id);
    }
    match block {
        Block::Details { children, .. } | Block::Quote(children) => {
            children.iter().find_map(|c| check_dup_block(c, seen))
        }
        Block::List { items, .. } => {
            items.iter().flat_map(|it| &it.blocks).find_map(|c| check_dup_block(c, seen))
        }
        Block::Columns(cols) => {
            cols.iter().flat_map(|col| &col.blocks).find_map(|c| check_dup_block(c, seen))
        }
        Block::Paragraph(_) | Block::Heading { .. } | Block::MathDisplay { .. } | Block::Raw { .. } => None,
    }
}

fn same_kind(a: &Block, b: &Block) -> bool {
    match (a, b) {
        (Block::Raw { kind: a, .. }, Block::Raw { kind: b, .. }) => a == b,
        _ => discriminant(a) == discriminant(b),
    }
}

pub(crate) fn has_blank_line(gap: &str) -> bool {
    let mut seen_break = false;
    for c in gap.chars() {
        match c {
            '\n' if seen_break => return true,
            '\n' => seen_break = true,
            ' ' | '\t' | '\r' => {}
            _ => seen_break = false,
        }
    }
    false
}

impl Document {
    pub fn open(src: &str) -> Document {
        Self::open_with_spans(src, split)
    }

    /// Opens a folder index file (`_目录.md`, `SUMMARY.md`), parsing prose and
    /// other blocks normally while keeping top-level index link runs verbatim
    /// as `Block::Raw { kind: RawKind::IndexRun }`.
    pub fn open_index(src: &str) -> Document {
        Self::open_with_spans(src, split_index)
    }

    fn open_with_spans(src: &str, split_fn: fn(&str) -> Vec<Span>) -> Document {
        // A byte-order mark stays where it is, outside every block (else front
        // matter after it would not read as front matter).
        let (bom, src) = match src.strip_prefix('\u{feff}') {
            Some(rest) => ("\u{feff}", rest),
            None => ("", src),
        };
        let ref_defs = Arc::new(crate::refdefs::extract(src));
        // The gap between blocks read from one span: the note's main line end.
        let crlf_count = src.matches("\r\n").count();
        let lf_count = src.matches('\n').count().saturating_sub(crlf_count);
        let default_gap = if crlf_count > lf_count { "\r\n\r\n" } else { "\n\n" };
        let (spans, slots) = with_ref_defs_arc(&ref_defs, || {
            let spans = split_fn(src);
            let mut slots = Vec::new();
            for (i, s) in spans.iter().enumerate() {
                let text = &src[s.from..s.to];
                let next = spans.get(i + 1).map(|n| n.from).unwrap_or(src.len());
                let gap = &src[s.to..next];
                let (made, spans_for_slot) = match s.raw {
                    Some(kind) => (vec![Block::raw(text, kind)], Vec::new()),
                    None => {
                        let (b, hspans) = parse_blocks_with_heading_spans(text);
                        if b.is_empty() {
                            (vec![Block::raw(text, crate::model::RawKind::Other)], Vec::new())
                        } else {
                            (b, hspans)
                        }
                    }
                };
                let one = made.len() == 1;
                let keep_spans = one && !matches!(made[0], Block::Heading { .. }) && !spans_for_slot.is_empty();
                let mut spans_slot = keep_spans.then_some(spans_for_slot);
                let count = made.len();
                for (k, node) in made.into_iter().enumerate() {
                    let id = BlockId::new();
                    slots.push(Slot {
                        id,
                        node,
                        text: one.then(|| text.to_string()),
                        gap: if k + 1 < count { default_gap.to_string() } else { gap.to_string() },
                        span: bom.len() + s.from..bom.len() + s.to,
                        heading_spans: spans_slot.take().unwrap_or_default(),
                    });
                }
            }
            (spans, slots)
        });
        let mut slots = slots;
        let lead = format!("{bom}{}", &src[..spans.first().map(|s| s.from).unwrap_or(src.len())]);
        if slots.is_empty() {
            // A blank note: one empty paragraph standing for nothing.
            let id = BlockId::new();
            slots.push(Slot {
                id,
                node: Block::empty_paragraph(),
                text: Some(String::new()),
                gap: src.to_string(),
                span: bom.len()..bom.len(),
                heading_spans: Vec::new(),
            });
            let blocks = vec![Entry::with_id(id, Block::empty_paragraph(), Some(0))];
            return Document { lead: bom.to_string(), slots: Arc::new(slots), blocks, tables: Default::default(), cell_trees: Default::default(), table_writes: 0, ref_defs, open_raw_block: None, html_details_open: Default::default() };
        }
        let blocks = slots.iter().enumerate().map(|(i, s)| Entry::with_id(s.id, s.node.clone(), Some(i))).collect();
        Document { lead, slots: Arc::new(slots), blocks, tables: Default::default(), cell_trees: Default::default(), table_writes: 0, ref_defs, open_raw_block: None, html_details_open: Default::default() }
    }

    /// Builds a read-only in-memory document directly from parsed blocks (e.g. footnote preview).
    pub fn from_blocks(blocks: Vec<Block>) -> Document {
        Self::from_blocks_with_refs(blocks, Arc::new(RefDefs::default()))
    }

    /// Builds a read-only in-memory document with inherited reference definitions.
    pub fn from_blocks_with_refs(blocks: Vec<Block>, ref_defs: Arc<RefDefs>) -> Document {
        let blocks = blocks
            .into_iter()
            .map(|block| Entry::new(block, None))
            .collect();
        Document {
            lead: String::new(),
            slots: Arc::default(),
            blocks,
            tables: Default::default(),
            cell_trees: Default::default(),
            table_writes: 0,
            ref_defs,
            open_raw_block: None,
            html_details_open: Default::default(),
        }
    }

    /// Top-level index of the block with `id`, if present.
    pub fn block_index(&self, id: BlockId) -> Option<usize> {
        self.blocks.iter().position(|e| e.id == id)
    }

    /// Stable key for per-code-block view state (open/unwrapped): the raw code
    /// block's own ID, or for a code box inside a raw HTML/quote block, the
    /// enclosing raw block's ID and slot number.
    pub fn code_key(&self, path: &TextPath) -> Option<(BlockId, Option<usize>)> {
        let p = TextPath { cell: None, ..path.clone() };
        if let Some(id) = self.node(&p).and_then(Block::id) {
            return Some((id, None));
        }
        let (raw_path, slot) = Self::split_raw_html_path(&p)?;
        let id = self.node(&raw_path).and_then(Block::id)?;
        Some((id, Some(slot)))
    }

    /// Returns the first `BlockId` appearing more than once in this document (for test invariants).
    pub fn duplicate_block_id(&self) -> Option<BlockId> {
        let mut seen = HashSet::new();
        for entry in &self.blocks {
            if !seen.insert(entry.id) {
                return Some(entry.id);
            }
            if let Some(dup) = check_dup_block(&entry.block, &mut seen) {
                return Some(dup);
            }
        }
        None
    }

    /// Puts `older`, a former state of the blocks `span`, in their place. What
    /// the reader folded stays as it is now.
    pub fn restore_blocks(&mut self, span: std::ops::Range<usize>, mut older: Vec<Entry>) {
        let mut live = LiveFolds::default();
        for entry in &self.blocks[span.clone()] {
            collect_live_folds(&entry.block, &mut live);
        }
        for entry in &mut older {
            apply_live_folds(&mut entry.block, &live, &self.ref_defs, &mut self.html_details_open);
        }
        self.blocks.splice(span, older);
    }

    /// Remaps open/closed HTML `<details>` fold indices for raw block `id` when
    /// its source changes in place, using `match_seq` over that block's folds.
    pub(crate) fn remap_html_details_for_block(
        &mut self,
        id: BlockId,
        kind: RawKind,
        old_src: &str,
        new_src: &str,
    ) {
        let refs = Arc::clone(&self.ref_defs);
        remap_raw_folds(id, kind, old_src, new_src, &refs, &refs, &mut self.html_details_open);
    }

    pub fn html_details_is_open(&self, raw_path: &TextPath, detail_index: usize, default_open: bool) -> bool {
        let Some(id) = self.node(raw_path).and_then(Block::id) else {
            return default_open;
        };
        self.html_details_open.get(&(id, detail_index)).copied().unwrap_or(default_open)
    }

    pub fn toggle_html_details(&mut self, raw_path: &TextPath, detail_index: usize, default_open: bool) -> bool {
        let Some(id) = self.node(raw_path).and_then(Block::id) else {
            return default_open;
        };
        let next = !self.html_details_open.get(&(id, detail_index)).copied().unwrap_or(default_open);
        self.html_details_open.insert((id, detail_index), next);
        next
    }

    /// Whether `p` can stay open as a local raw block source editor.
    fn can_hold_open_raw_block(&self, p: &TextPath) -> bool {
        p.steps.is_empty()
            && p.cell.is_none()
            && matches!(self.node(p), Some(Block::Raw { kind: RawKind::Other | RawKind::Html, .. }))
            && !self.is_html_image_line(p)
    }

    /// Hands `old`'s `BlockId`s (and transient view state: HTML folds, native
    /// fold overrides, and the open raw block editor) to this freshly parsed
    /// document, using `match_seq` and syncing `self.slots` to match.
    pub fn adopt_from(&mut self, old: &mut Document) {
        self.html_details_open = std::mem::take(&mut old.html_details_open);
        self.open_raw_block = old.open_raw_block.take();
        let a: Vec<&Block> = old.blocks.iter().map(|e| &e.block).collect();
        let b: Vec<&Block> = self.blocks.iter().map(|e| &e.block).collect();
        let matched = match_seq(&a, &b, same_kind);
        for (i, target) in matched.into_iter().enumerate() {
            if let Some(j) = target {
                self.blocks[j].id = old.blocks[i].id;
                adopt_block(
                    &old.blocks[i].block,
                    &mut self.blocks[j].block,
                    &old.ref_defs,
                    &self.ref_defs,
                    &mut self.html_details_open,
                );
            }
        }
        if !self.slots.is_empty() {
            let slots = Arc::make_mut(&mut self.slots);
            for entry in &self.blocks {
                if let Some(k) = entry.origin
                    && let Some(slot) = slots.get_mut(k)
                {
                    slot.id = entry.id;
                    copy_block_ids(&entry.block, &mut slot.node);
                }
            }
        }
        if self.open_raw_block().is_none() {
            self.open_raw_block = None;
        }
    }

    pub fn html_details_overrides(&self, raw_path: &TextPath) -> HashMap<usize, bool> {
        let Some(id) = self.node(raw_path).and_then(Block::id) else {
            return HashMap::new();
        };
        self.html_details_open
            .iter()
            .filter_map(|(&(k, ix), &open)| (k == id).then_some((ix, open)))
            .collect()
    }

    pub fn is_html_slot_hidden(&self, raw_path: &TextPath, slot: &crate::rawview::HtmlTextSlot) -> bool {
        slot.enclosing_details
            .iter()
            .any(|&(ix, def)| !self.html_details_is_open(raw_path, ix, def))
    }

    /// Marks `path` as the raw block currently open for local editing.
    pub fn set_open_raw_block(&mut self, path: Option<TextPath>) {
        self.open_raw_block = path
            .filter(|p| self.can_hold_open_raw_block(p))
            .and_then(|p| self.node(&p)?.id());
    }

    pub fn open_raw_block(&self) -> Option<TextPath> {
        let id = self.open_raw_block?;
        let ix = self.blocks.iter().position(|e| e.block.id() == Some(id))?;
        let p = TextPath::top(ix);
        self.can_hold_open_raw_block(&p).then_some(p)
    }

    pub fn is_raw_block_open(&self, p: &TextPath) -> bool {
        self.open_raw_block.is_some_and(|id| {
            self.can_hold_open_raw_block(p) && self.node(p).and_then(Block::id) == Some(id)
        })
    }

    pub fn has_open_raw_block_id(&self) -> bool {
        self.open_raw_block.is_some()
    }

    /// Marks `block` as the footnote definition currently open for editing.
    pub fn set_open_footnote_def(&mut self, block: Option<usize>) {
        self.set_open_raw_block(block.map(TextPath::top));
    }

    pub fn open_footnote_def(&self) -> Option<usize> {
        self.open_raw_block().map(|p| p.block)
    }

    pub fn ref_defs(&self) -> &RefDefs {
        &self.ref_defs
    }

    pub fn ref_defs_arc(&self) -> &Arc<RefDefs> {
        &self.ref_defs
    }

    /// Another number after each writing of a table by its cells: opening or
    /// closing a formula in a cell is one too, though no edit of the note.
    pub fn table_writes(&self) -> u64 {
        self.table_writes
    }

    pub(crate) fn refresh_ref_defs(&mut self) {
        let next = Arc::new(crate::refdefs::extract(&self.save()));
        if next.hash() == self.ref_defs.hash() && *next == *self.ref_defs {
            return;
        }
        let old_refs = Arc::clone(&self.ref_defs);
        self.ref_defs = Arc::clone(&next);
        with_ref_defs_arc(&next, || {
            for entry in &mut self.blocks {
                if matches!(entry.block, Block::Raw { .. } | Block::MathDisplay { .. }) {
                    continue;
                }
                let src = match entry.origin.and_then(|k| self.slots.get(k)) {
                    Some(slot) if slot.node == entry.block => {
                        slot.text.clone().unwrap_or_else(|| write_block(&entry.block))
                    }
                    _ => write_block(&entry.block),
                };
                if !src.contains('[') {
                    continue;
                }
                let mut parsed = parse_blocks(&src);
                if parsed.len() == 1 {
                    let mut next_block = parsed.pop().unwrap();
                    adopt_block(&entry.block, &mut next_block, &old_refs, &next, &mut self.html_details_open);
                    entry.block = next_block;
                }
            }
        });
    }

    /// Whether every block of the file reads as exactly one block, so saving
    /// can keep all of them (a note that does not is opened read-only: L2).
    pub fn editable(&self) -> bool {
        self.slots.iter().all(|s| s.text.is_some())
    }

    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    pub fn slot_node(&self, ix: usize) -> Option<&Block> {
        self.slots.get(ix).map(|s| &s.node)
    }

    /// For an untouched container block parsed from its opening slot, returns
    /// the cached source byte spans (relative to that block's text) of each
    /// nested `Block::Heading` in `for_each_heading` order without reparsing.
    pub fn slot_heading_spans(&self, block_ix: usize) -> Option<&[Option<Range<usize>>]> {
        let entry = self.blocks.get(block_ix)?;
        let slot = self.slots.get(entry.origin?)?;
        (slot.text.is_some() && !slot.heading_spans.is_empty() && slot.node == entry.block)
            .then_some(slot.heading_spans.as_slice())
    }

    /// For an untouched container block parsed from its opening slot whose
    /// source matches `block_text`, returns the cached source byte spans of
    /// each nested `Block::Heading` in `for_each_heading` order without reparsing.
    pub fn slot_heading_spans_matching(
        &self,
        block_ix: usize,
        block_text: &str,
    ) -> Option<&[Option<Range<usize>>]> {
        let entry = self.blocks.get(block_ix)?;
        let slot = self.slots.get(entry.origin?)?;
        (slot.text.as_deref() == Some(block_text)
            && !slot.heading_spans.is_empty()
            && slot.node == entry.block)
            .then_some(slot.heading_spans.as_slice())
    }

    /// Source byte spans (relative to `block_text`) of every `Block::Heading`
    /// inside `self.blocks[block_ix]` in `for_each_heading` order. Reuses the
    /// opening parse's mapping when the block is untouched and matches
    /// `block_text`, parsing `block_text` once only otherwise.
    pub fn block_heading_spans(&self, block_ix: usize, block_text: &str) -> Cow<'_, [Option<Range<usize>>]> {
        if let Some(spans) = self.slot_heading_spans_matching(block_ix, block_text) {
            return Cow::Borrowed(spans);
        }
        let (_, spans) = with_ref_defs_arc(&self.ref_defs, || parse_blocks_with_heading_spans(block_text));
        Cow::Owned(spans)
    }

    /// Opens `src` and reports whether the document is editable and saves back
    /// byte-for-byte without reallocating the serialized note.
    pub fn open_checked(src: &str) -> (Document, bool) {
        let doc = Self::open(src);
        let ok = doc.open_saves_as(src);
        (doc, ok)
    }

    /// Opens an index file `src` and reports whether it is editable and saves
    /// back byte-for-byte.
    pub fn open_index_checked(src: &str) -> (Document, bool) {
        let doc = Self::open_index(src);
        let ok = doc.open_saves_as(src);
        (doc, ok)
    }

    /// Updates `self.blocks` from `next_text` after an index-entry edit while
    /// preserving `origin` slots of untouched prose/other blocks and leaving
    /// `self.slots` immutable so existing `UndoLog` origins stay valid.
    pub fn sync_index_runs_from_text(&mut self, next_text: &str) -> (usize, usize) {
        let mut parsed = Self::open_index(next_text);
        let old_non: Vec<usize> = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, e)| (!is_index_run(&e.block)).then_some(i))
            .collect();
        let new_non: Vec<usize> = parsed
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, e)| (!is_index_run(&e.block)).then_some(i))
            .collect();
        let same_non = old_non.len() == new_non.len()
            && old_non
                .iter()
                .zip(&new_non)
                .all(|(&oi, &ni)| self.blocks[oi].block == parsed.blocks[ni].block);

        parsed.adopt_from(self);
        let mut new_blocks = parsed.blocks;
        if same_non {
            let mut old_start = 0usize;
            let mut new_start = 0usize;
            for (&oi, &ni) in old_non.iter().zip(&new_non) {
                let old_gap = &self.blocks[old_start..oi];
                for (k, nb) in new_blocks[new_start..ni].iter_mut().enumerate() {
                    nb.origin = old_gap.get(k).and_then(|ob| ob.origin);
                }
                new_blocks[ni].origin = self.blocks[oi].origin;
                old_start = oi + 1;
                new_start = ni + 1;
            }
            let old_tail = &self.blocks[old_start..];
            for (k, nb) in new_blocks[new_start..].iter_mut().enumerate() {
                nb.origin = old_tail.get(k).and_then(|ob| ob.origin);
            }
            if new_blocks.is_empty() {
                new_blocks.push(Entry::new(Block::empty_paragraph(), None));
            }
        } else {
            let old_by_id: HashMap<BlockId, usize> = self
                .blocks
                .iter()
                .enumerate()
                .map(|(i, e)| (e.id, i))
                .collect();
            for nb in &mut new_blocks {
                nb.origin = old_by_id
                    .get(&nb.id)
                    .filter(|&&oi| self.blocks[oi].block == nb.block)
                    .and_then(|&oi| self.blocks[oi].origin);
            }
        }
        self.html_details_open = parsed.html_details_open;
        self.open_raw_block = parsed.open_raw_block;

        let same_entry = |a: &Entry, b: &Entry| a.id == b.id && a.origin == b.origin && a.block == b.block;
        let lo = self
            .blocks
            .iter()
            .zip(&new_blocks)
            .take_while(|(a, b)| same_entry(a, b))
            .count();
        let room = self.blocks.len().min(new_blocks.len()) - lo;
        let tail = self
            .blocks
            .iter()
            .rev()
            .zip(new_blocks.iter().rev())
            .take_while(|(a, b)| same_entry(a, b))
            .count()
            .min(room);
        let old_hi = (self.blocks.len() - tail).max(lo + 1).min(self.blocks.len().max(1));
        let lo_ret = lo.min(old_hi.saturating_sub(1));
        self.blocks = new_blocks;
        (lo_ret, old_hi)
    }

    fn default_blank_gap(&self) -> &'static str {
        let crlf = self.slots.iter().filter(|s| s.gap.contains("\r\n")).count()
            + usize::from(self.lead.contains("\r\n"));
        let lf = self
            .slots
            .iter()
            .filter(|s| s.gap.contains('\n') && !s.gap.contains("\r\n"))
            .count();
        if crlf > lf {
            "\r\n\r\n"
        } else {
            "\n\n"
        }
    }

    fn open_saves_as(&self, expected: &str) -> bool {
        if !self.editable() || self.slots.len() != self.blocks.len() {
            return false;
        }
        let Some(mut rest) = expected.strip_prefix(&self.lead) else {
            return false;
        };
        let n = self.slots.len();
        let default_gap = self.default_blank_gap();
        let end_gap = self.slots.last().map(|s| s.gap.as_str()).unwrap_or("\n");
        for (i, slot) in self.slots.iter().enumerate() {
            let Some(text) = slot.text.as_deref() else {
                return false;
            };
            let Some(after_text) = rest.strip_prefix(text) else {
                return false;
            };
            let gap = if i + 1 == n {
                end_gap
            } else if slot.gap.is_empty() {
                default_gap
            } else {
                slot.gap.as_str()
            };
            let Some(after_gap) = after_text.strip_prefix(gap) else {
                return false;
            };
            rest = after_gap;
        }
        rest.is_empty()
    }

    /// Ordered source-slot match used by the writer for `e`, advancing `next`.
    fn match_slot(&self, e: &Entry, next: &mut usize) -> Option<usize> {
        let own = e.origin.filter(|&k| {
            k < self.slots.len() && self.slots[k].text.is_some() && self.slots[k].node == e.block
        });
        let hit = own.or_else(|| {
            // A list can hold link definitions no block shows: one that now equals
            // another still has to be written from its own text.
            let source = e.origin.and_then(|k| self.slots.get(k)?.text.as_deref());
            if source.is_some_and(|text| text.contains("]:")) {
                return None;
            }
            (*next..self.slots.len())
                .find(|&k| self.slots[k].text.is_some() && self.slots[k].node == e.block)
        })?;
        *next = (*next).max(hit + 1);
        Some(hit)
    }

    /// The source slot the writer will reuse verbatim for `self.blocks[block]`.
    pub(crate) fn matching_slot(&self, block: usize) -> Option<&Slot> {
        let mut next = 0;
        let hit = self.blocks.get(..=block)?.iter().map(|e| self.match_slot(e, &mut next)).last().flatten()?;
        self.slots.get(hit)
    }

    pub(crate) fn slot_has_hidden_defs(&self, origin: Option<usize>) -> bool {
        let Some(k) = origin else { return false };
        let Some(slot) = self.slots.get(k) else { return false };
        let Some(text) = slot.text.as_deref() else { return false };
        crate::refdefs::has_hidden_defs(text, &slot.node)
    }

    pub(crate) fn hidden_defs_origin(&self, block: usize) -> Option<usize> {
        let origin = self.blocks.get(block)?.origin;
        self.slot_has_hidden_defs(origin).then_some(origin).flatten()
    }

    fn hidden_defs_of(&self, origin: usize) -> Option<String> {
        let slot = self.slots.get(origin)?;
        crate::refdefs::hidden_defs_block(slot.text.as_deref()?, &slot.node)
    }

    /// Inserts standalone definitions for `origin` at `insert_at` when no
    /// remaining entry in `self.blocks` carries that origin anymore. Returns
    /// the number of blocks inserted (`0` or `1`).
    pub(crate) fn rescue_hidden_defs(&mut self, origin: Option<usize>, insert_at: usize) -> usize {
        let Some(k) = origin else { return 0 };
        if self.blocks.iter().any(|e| e.origin == Some(k)) {
            return 0;
        }
        let Some(defs) = self.hidden_defs_of(k) else { return 0 };
        let at = insert_at.min(self.blocks.len());
        self.blocks.insert(at, Entry::new(Block::raw(defs, RawKind::Other), None));
        1
    }

    /// Makes the top-level block at `p` a new one, its hidden definitions
    /// right after it; a nested path changes nothing.
    pub(crate) fn drop_origin(&mut self, p: &crate::edit::TextPath) {
        if p.steps.is_empty()
            && let Some(entry) = self.blocks.get_mut(p.block)
        {
            let origin = entry.origin.take();
            self.rescue_hidden_defs(origin, p.block + 1);
        }
    }

    /// Removes the block at `p` as `remove_text_block` does. When that takes
    /// a whole top-level block, its slot and place go into `lost`, which stays
    /// in the order the blocks had.
    pub(crate) fn remove_noting_defs(&mut self, p: &crate::edit::TextPath, lost: &mut LostDefs) -> crate::edit::TextPath {
        let origin = self.blocks[p.block].origin;
        let before = self.blocks.len();
        let cut = self.remove_text_block(p);
        if self.blocks.len() < before {
            // Those at `p.block` or before it stood before this one.
            let next = lost.partition_point(|&(_, at)| at <= p.block);
            for (_, at) in &mut lost[next..] {
                *at -= 1;
            }
            if let Some(k) = origin {
                lost.insert(next, (k, p.block));
            }
        }
        cut
    }

    /// Puts the hidden definitions of the deleted blocks in `lost` back where
    /// those blocks stood, as far as a remaining link or image still means
    /// them. Returns how many blocks went in at `cut` or before it.
    pub(crate) fn restore_used_defs(&mut self, mut lost: LostDefs, cut: usize) -> usize {
        let mut seen = std::collections::HashSet::new();
        lost.retain(|&(k, _)| seen.insert(k) && self.blocks.iter().all(|e| e.origin != Some(k)));
        let found: Vec<(usize, String)> =
            lost.into_iter().filter_map(|(k, at)| Some((at, self.hidden_defs_of(k)?))).collect();
        if found.is_empty() {
            return 0;
        }
        // Definitions go before `rest`, where front matter or a byte-order
        // mark would read as text.
        let (saved, ranges) = self.save_with_ranges();
        let front = if self.is_frontmatter(&crate::edit::TextPath::top(0)) { ranges[0].end } else { 0 };
        let mut rest = saved[front..].trim_start_matches('\u{feff}').to_owned();
        let mut added = 0;
        let mut before_cut = 0;
        for (at, defs) in found {
            let Some(source) = crate::refdefs::defs_in_use(
                &defs,
                &rest,
                self.blocks.iter().map(|e| &e.block),
                &self.ref_defs,
            ) else { continue };
            // Seen by the next one: a definition goes back only once.
            rest = format!("{source}\n\n{rest}");
            let place = (at + added).min(self.blocks.len());
            self.blocks.insert(place, Entry::new(Block::raw(source, RawKind::Other), None));
            added += 1;
            before_cut += usize::from(at <= cut);
        }
        before_cut
    }

    /// Deletes the block at `p`, keeping the hidden definitions still in use.
    /// Gives the cut, after any put back there, and how many blocks those are.
    pub(crate) fn remove_preserving_defs(&mut self, p: &crate::edit::TextPath) -> (crate::edit::TextPath, usize) {
        let mut lost = LostDefs::new();
        let mut cut = self.remove_noting_defs(p, &mut lost);
        let restored = self.restore_used_defs(lost, cut.block);
        cut.block += restored;
        (cut, restored)
    }

    fn resolve_block_unmatched(&self, e: &Entry, origin: Option<usize>, keep_defs: bool) -> Resolved<'_> {
        let text = match origin {
            Some(k) => with_ref_defs_arc(&self.ref_defs, || {
                let slot = &self.slots[k];
                let source = slot.text.as_deref().unwrap();
                let merged = merge_with_defs(source, &slot.node, &e.block, keep_defs);
                // A one-line slot has no line ending of its own, so match the note's.
                if !source.contains('\n') && merged.contains('\n') {
                    let gap = if slot.gap.contains('\n') { slot.gap.as_str() } else { self.default_blank_gap() };
                    crate::match_crlf(gap, &merged)
                } else {
                    merged
                }
            }),
            None => write_block(&e.block),
        };
        let same = origin.is_some_and(|k| discriminant(&self.slots[k].node) == discriminant(&e.block));
        (Cow::Owned(text), origin, same, false)
    }

    fn resolve_block_at(
        &self,
        idx: usize,
        next: &mut usize,
        shared: &mut HashMap<usize, HashMap<usize, String>>,
    ) -> Resolved<'_> {
        let e = &self.blocks[idx];
        if let Some(k) = self.match_slot(e, next) {
            return (Cow::Borrowed(self.slots[k].text.as_deref().unwrap()), Some(k), true, true);
        }
        let origin = e.origin.filter(|&k| self.slots[k].text.is_some());
        let Some(k) = origin else {
            return self.resolve_block_unmatched(e, None, true);
        };
        let slot_text = self.slots[k].text.as_deref().unwrap();
        let is_shared = slot_text.contains("]:")
            && self
                .blocks
                .iter()
                .enumerate()
                .any(|(j, other)| j != idx && other.origin == Some(k));
        if !is_shared {
            return self.resolve_block_unmatched(e, origin, true);
        }
        if !shared.contains_key(&k) {
            let slot = &self.slots[k];
            let members: Vec<usize> = self
                .blocks
                .iter()
                .enumerate()
                .filter_map(|(j, other)| (other.origin == Some(k)).then_some(j))
                .collect();
            let parts: Vec<&Block> = members.iter().map(|&j| &self.blocks[j].block).collect();
            let ranges = crate::merge::split_ranges(&slot.node, &parts);
            let mut texts = vec![String::new(); members.len()];
            let mut unplaced = Vec::new();
            for (i, range) in ranges.into_iter().enumerate() {
                let part = if slot.node == *parts[i] {
                    Some(slot_text.to_owned())
                } else {
                    range.and_then(|range| with_ref_defs_arc(&self.ref_defs, || {
                        crate::merge::merge_split_part(slot_text, &slot.node, parts[i], range)
                    }))
                };
                match part {
                    Some(part) => texts[i] = part,
                    None => unplaced.push(i),
                }
            }
            // Merged with the whole source, a part can come with a definition another one holds.
            for i in unplaced {
                texts[i] = self.resolve_block_unmatched(&self.blocks[members[i]], Some(k), false).0.into_owned();
                if texts[i].contains("]:") && crate::refdefs::repeats_definitions(slot_text, &texts) {
                    texts[i] = crate::match_crlf(slot_text, &write_block(parts[i]));
                }
            }
            let target_pos = members
                .iter()
                .position(|&j| discriminant(&self.blocks[j].block) != discriminant(&slot.node))
                .unwrap_or(0);
            let prefer_before =
                discriminant(&self.blocks[members[target_pos]].block) != discriminant(&slot.node);
            crate::refdefs::keep_first_targets(slot_text, &slot.node, &mut texts, target_pos);
            let mut target = std::mem::take(&mut texts[target_pos]);
            crate::refdefs::keep_missing_with(
                slot_text,
                &slot.node,
                &mut target,
                Some(&texts),
                prefer_before,
            );
            texts[target_pos] = target;
            let map = members.into_iter().zip(texts).collect();
            shared.insert(k, map);
        }
        let text = shared[&k][&idx].clone();
        let same = discriminant(&self.slots[k].node) == discriminant(&e.block);
        (Cow::Owned(text), origin, same, false)
    }

    /// What follows block `i`, written as `cur`, when the block after it is written as `next`.
    fn gap_after(
        &self, i: usize, cur: &Resolved<'_>, next: Option<&Resolved<'_>>, default_gap: &'static str,
    ) -> &str {
        let Some((next_text, next_slot, next_same, next_kept)) = next else {
            return self.slots.last().map_or("\n", |s| s.gap.as_str());
        };
        let (text, Some(k), same, kept) = cur else { return default_gap };
        if *next_slot == Some(*k) {
            return default_gap;
        }
        let gap = self.slots[*k].gap.as_str();
        if k + 1 == self.slots.len() || gap.is_empty() {
            return default_gap;
        }
        if has_blank_line(gap) {
            return gap;
        }
        let (block, after) = (&self.blocks[i].block, &self.blocks[i + 1].block);
        let tight = *next_slot == Some(k + 1)
            && ((*same && *next_same && (*kept || !text.starts_with('<')))
                || is_index_run(block)
                || is_index_run(after))
            && ((*kept && *next_kept) || !matches!(block, Block::Paragraph(_)) || !joins_text_above(after, next_text));
        if tight { gap } else { default_gap }
    }

    /// Whether `self.save() == expected`, checked in a single pass without
    /// allocating the full output string.
    pub fn saves_as(&self, expected: &str) -> bool {
        let Some(mut rest) = expected.strip_prefix(&self.lead) else {
            return false;
        };
        let n = self.blocks.len();
        let mut next = 0usize;
        let mut shared = HashMap::new();
        let default_gap = self.default_blank_gap();
        let mut cur = (0..n).next().map(|_| self.resolve_block_at(0, &mut next, &mut shared));
        for i in 0..n {
            let written = cur.take().unwrap();
            let text: &str = &written.0;
            let Some(after_text) = rest.strip_prefix(text) else {
                return false;
            };
            let next_res = (i + 1 < n).then(|| self.resolve_block_at(i + 1, &mut next, &mut shared));
            let gap = self.gap_after(i, &written, next_res.as_ref(), default_gap);
            let Some(after_gap) = after_text.strip_prefix(gap) else {
                return false;
            };
            rest = after_gap;
            cur = next_res;
        }
        rest.is_empty()
    }

    /// The note as Markdown (Electron's `write`).
    pub fn save(&self) -> String {
        self.write_into(None)
    }

    /// Serializes only enough leading blocks to produce at most `max_bytes`
    /// UTF-8 bytes of the note, matching a prefix of `save()`.
    pub fn save_prefix(&self, max_bytes: usize) -> String {
        let mut out = self.lead.clone();
        if out.len() >= max_bytes {
            return truncate_utf8_prefix(out, max_bytes);
        }
        let n = self.blocks.len();
        let mut next = 0usize;
        let mut shared = HashMap::new();
        let default_gap = self.default_blank_gap();
        let mut cur = (0..n).next().map(|_| self.resolve_block_at(0, &mut next, &mut shared));
        for i in 0..n {
            let written = cur.take().unwrap();
            let text: &str = &written.0;
            // Only the part of the block that fits, and the next block only once it is needed.
            let room = max_bytes - out.len();
            if text.len() >= room {
                out.push_str(&text[..text.floor_char_boundary(room)]);
                return out;
            }
            out.push_str(text);
            let next_res = (i + 1 < n).then(|| self.resolve_block_at(i + 1, &mut next, &mut shared));
            let gap = self.gap_after(i, &written, next_res.as_ref(), default_gap);
            out.push_str(gap);
            if out.len() >= max_bytes {
                return truncate_utf8_prefix(out, max_bytes);
            }
            cur = next_res;
        }
        out
    }

    /// The note as Markdown paired with the byte span of each top-level block
    /// in the returned string.
    pub fn save_with_ranges(&self) -> (String, Vec<Range<usize>>) {
        let mut ranges = Vec::with_capacity(self.blocks.len());
        let out = self.write_into(Some(&mut ranges));
        (out, ranges)
    }

    fn write_into(&self, mut ranges: Option<&mut Vec<Range<usize>>>) -> String {
        let mut next = 0;
        let mut shared = HashMap::new();
        let written: Vec<_> = (0..self.blocks.len())
            .map(|i| self.resolve_block_at(i, &mut next, &mut shared))
            .collect();
        let default_gap = self.default_blank_gap();
        let mut out = self.lead.clone();
        let n = written.len();
        for i in 0..n {
            let start = out.len();
            out.push_str(&written[i].0);
            let end = out.len();
            if let Some(r) = ranges.as_deref_mut() {
                r.push(start..end);
            }
            out.push_str(self.gap_after(i, &written[i], written.get(i + 1), default_gap));
        }
        out
    }
}

/// Whether opening and saving `src` without edits gives `src` back.
pub fn round_trips(src: &str) -> bool {
    Document::open(src).save() == src
}

fn truncate_utf8_prefix(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{Caret, TextPath};

    #[test]
    fn blocks_differing_only_in_id_are_equal_hash_equally_and_save_identically() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let hash_of = |b: &Block| {
            let mut h = DefaultHasher::new();
            b.hash(&mut h);
            h.finish()
        };
        let samples = [
            (Block::raw("a: 1", RawKind::FrontMatter), Block::raw("a: 1", RawKind::FrontMatter)),
            (Block::raw("<div>hi</div>", RawKind::Html), Block::raw("<div>hi</div>", RawKind::Html)),
            (Block::raw("```\nx\n```", RawKind::Code), Block::raw("```\nx\n```", RawKind::Code)),
            (Block::raw("| A |\n| - |", RawKind::Table), Block::raw("| A |\n| - |", RawKind::Table)),
            (Block::raw("> q", RawKind::Quote), Block::raw("> q", RawKind::Quote)),
            (Block::raw("---", RawKind::Rule), Block::raw("---", RawKind::Rule)),
            (Block::raw("- [A](a.md)", RawKind::IndexRun), Block::raw("- [A](a.md)", RawKind::IndexRun)),
            (Block::raw("[^1]: n", RawKind::Other), Block::raw("[^1]: n", RawKind::Other)),
            (
                Block::Details { fold: crate::details::Fold::new_default(), children: vec![Block::empty_paragraph(), Block::raw("```\nx\n```", RawKind::Code)] },
                Block::Details { fold: crate::details::Fold::new_default(), children: vec![Block::empty_paragraph(), Block::raw("```\nx\n```", RawKind::Code)] },
            ),
            (
                Block::Quote(vec![Block::raw("```\nx\n```", RawKind::Code)]),
                Block::Quote(vec![Block::raw("```\nx\n```", RawKind::Code)]),
            ),
        ];
        for (a, b) in samples {
            // A quote has no number of its own, what stands in it has.
            let own = |b: &Block| match b {
                Block::Quote(children) => children[0].id(),
                b => b.id(),
            };
            assert!(own(&a).is_some());
            assert_ne!(own(&a), own(&b));
            assert_eq!(a, b);
            assert_eq!(hash_of(&a), hash_of(&b));
            assert_eq!(write_block(&a), write_block(&b));
        }
    }

    #[test]
    fn adopt_from_hands_ids_to_entries_and_slots() {
        for (old_src, new_src, want) in [
            ("a\n\nb\n", "new\n\na\n\nb\n", vec![Some(1), Some(2)]),
            ("gone\n\na\n\nb\n", "a\n\nb\n", vec![None, Some(0), Some(1)]),
            ("a\n\nb\n\nc\n", "a\n\nb!\n\nc\n", vec![Some(0), Some(1), Some(2)]),
            ("a\n\n```\nx\n```\n\nc\n", "new\n\na\n\n```\ny\n```\n\nc\n", vec![Some(1), Some(2), Some(3)]),
            ("a\n\nb\n", "a\n\n# b\n", vec![Some(0), None]),
            ("a\n\nb\n", "# c\n", vec![None, None]),
        ] {
            let mut old = Document::open(old_src);
            let old_ids: Vec<_> = old.blocks.iter().map(|e| e.id).collect();
            let mut new = Document::open(new_src);
            new.adopt_from(&mut old);
            assert_eq!(new.duplicate_block_id(), None, "{old_src:?} -> {new_src:?}");
            let got: Vec<_> = old_ids.iter().map(|&id| new.block_index(id)).collect();
            assert_eq!(got, want, "{old_src:?} -> {new_src:?}");
            for entry in &new.blocks {
                if let Some(k) = entry.origin {
                    assert_eq!(new.slots[k].id, entry.id, "slot id synced");
                    assert_eq!(new.slots[k].node.id(), entry.block.id(), "slot node id synced");
                }
            }
        }
    }

    #[test]
    fn a_fold_of_html_opened_by_hand_goes_along_with_its_block() {
        let html = "<details><summary>Sum</summary><p>Body</p></details>";
        let (at, below) = (TextPath::top(1), TextPath::top(2));
        let mut old = Document::open(&format!("First.\n\n{html}\n"));
        assert!(old.toggle_html_details(&at, 0, false));

        let mut new = Document::open(&format!("New.\n\nFirst.\n\n{html}\n"));
        new.adopt_from(&mut old);
        assert!(new.html_details_is_open(&below, 0, false) && !new.html_details_is_open(&at, 0, false));

        let mut without = Document::open("New.\n\nFirst.\n");
        without.adopt_from(&mut new);
        assert!((0..4).all(|block| without.html_details_overrides(&TextPath::top(block)).is_empty()));
    }

    #[test]
    fn save_with_ranges_matches_save_and_utf8_boundaries_after_edit() {
        let src = "\u{feff}你好\n\nsecond\n";
        let mut doc = Document::open(src);
        let (saved, ranges) = doc.save_with_ranges();
        assert_eq!(saved, src);
        assert_eq!(ranges.len(), 2);
        assert_eq!(&saved[ranges[0].clone()], "你好");
        assert_eq!(&saved[ranges[1].clone()], "second");

        let end = doc.flat(&TextPath::top(1)).unwrap().text.len();
        doc.insert_text(&Caret { path: TextPath::top(1), at: end }, "a");
        let (edited, edited_ranges) = doc.save_with_ranges();
        assert_eq!(edited, doc.save());
        assert_eq!(&edited[edited_ranges[0].clone()], "你好");
        assert_eq!(&edited[edited_ranges[1].clone()], "seconda");
    }

    #[test]
    fn save_prefix_matches_full_save_prefix_on_large_and_edited_docs() {
        let mut src = String::from("# 标题\n\n第一段包含中文内容。\n\n");
        for i in 0..2000 {
            src.push_str(&format!("Paragraph {i} trailing body text.\n\n"));
        }
        let mut doc = Document::open(&src);
        let full = doc.save();
        for cap in [0usize, 7, 15, 64, 256] {
            let pref = doc.save_prefix(cap);
            assert!(pref.len() <= cap);
            assert!(full.starts_with(&pref));
            assert_eq!(pref, truncate_utf8_prefix(full.clone(), cap));
        }

        let end = doc.flat(&TextPath::top(1)).unwrap().text.len();
        doc.insert_text(&Caret { path: TextPath::top(1), at: end }, "更新");
        let full_edited = doc.save();
        let pref_edited = doc.save_prefix(128);
        assert!(pref_edited.len() <= 128);
        assert_eq!(pref_edited, truncate_utf8_prefix(full_edited, 128));
    }

    #[test]
    fn save_prefix_does_not_serialize_blocks_past_the_budget() {
        let mut doc = Document::open("first\n\nsecond\n");
        doc.insert_text(&Caret { path: TextPath::top(1), at: 0 }, "edited ");
        // An origin no slot has: serializing the edited second block now panics.
        doc.blocks[1].origin = Some(usize::MAX);
        assert_eq!(doc.save_prefix(3), "fir");
        assert_eq!(doc.save_prefix(5), "first");
    }

    #[test]
    fn editing_ref_def_and_unrelated_prose_preserves_authored_ref_links() {
        let src = "See [A][id], [Col][], [Short], and ![Plot][p] here.\n\n[id]: old.md\n[col]: c.md\n[short]: s.md\n[p]: old.png\n";
        let mut doc = Document::open(src);
        let def_path = TextPath::top(1);
        let def_flat = doc.flat(&def_path).unwrap();
        let new_def = def_flat.text.replace("old.md", "new.md").replace("old.png", "new.png");
        doc.set_flat(&def_path, &crate::edit::Flat::from_code(&new_def));

        let f0 = doc.flat(&TextPath::top(0)).unwrap();
        assert_eq!(f0.link_ranges()[0].1.dest, "new.md");
        let img = crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            crate::images::parse_inline_image("![Plot][p]").unwrap()
        });
        assert_eq!(&*img.src, "new.png");

        // Edit unrelated word "here" -> "now" in block 0.
        let p0 = TextPath::top(0);
        let here_pos = doc.flat(&p0).unwrap().text.find("here").unwrap();
        doc.delete_range(&p0, here_pos, here_pos + 4);
        doc.insert_text(&Caret { path: p0, at: here_pos }, "now");
        let saved = doc.save();
        assert_eq!(
            saved,
            "See [A][id], [Col][], [Short], and ![Plot][p] now.\n\n[id]: new.md\n[col]: c.md\n[short]: s.md\n[p]: new.png\n"
        );

        // Even removing the definition preserves `[A][id]` on unrelated prose edits.
        doc.set_flat(&def_path, &crate::edit::Flat::from_code("[col]: c.md\n[short]: s.md"));
        let p0 = TextPath::top(0);
        let end = doc.flat(&p0).unwrap().text.len();
        doc.insert_text(&Caret { path: p0, at: end }, "!");
        assert!(doc.save().starts_with("See [A][id], [Col][], [Short], and ![Plot][p] now.!"));
    }

    #[test]
    fn escaped_parens_in_link_dest_survive_unrelated_edit_roundtrip() {
        let src = "Open [Draft](folder\\(draft\\).md) and [Area \\(x^2\\)](folder\\(draft\\).md \"Title \\(t\\)\") word.\n";
        let mut doc = Document::open(src);
        assert_eq!(doc.save(), src);
        let p0 = TextPath::top(0);
        let f0 = doc.flat(&p0).unwrap();
        let links = f0.link_ranges();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].1.dest, "folder(draft).md");
        assert_eq!(links[1].1.dest, "folder(draft).md");
        assert_eq!(links[1].1.title, "Title (t)");

        let pos = f0.text.find("word").unwrap();
        doc.delete_range(&p0, pos, pos + 4);
        doc.insert_text(&Caret { path: p0, at: pos }, "edit");
        assert_eq!(
            doc.save(),
            "Open [Draft](folder\\(draft\\).md) and [Area \\(x^2\\)](folder\\(draft\\).md \"Title \\(t\\)\") edit.\n"
        );
    }

    #[test]
    fn combined_fixture_with_columns_and_ref_links_roundtrips_after_edit() {
        let src = concat!(
            "See [Area][id], [Col][], [Short], [Draft](folder\\(draft\\).md), Area^[Proof]^[Same], and mark1.\n\n",
            "- \\[x^2\\]\n",
            "- item mark2\n\n",
            "<div class=\"columns\">\n<div class=\"column\">\n\nCol1^[Same]\n\n</div>\n<div class=\"column\">\n\nCol2^[Same]\n\n</div>\n</div>\n\n",
            "[id]: target.md\n[col]: col.md\n[short]: short.md",
        );
        let mut doc = Document::open(src);
        assert_eq!(doc.save(), src);
        let p0 = TextPath::top(0);
        let end = doc.flat(&p0).unwrap().text.len();
        doc.insert_text(&Caret { path: p0, at: end }, " edited");
        let saved = doc.save();
        assert_eq!(
            saved,
            src.replacen("mark1.", "mark1. edited", 1),
            "unexpected diff in saved:\n{saved}"
        );
    }

    #[test]
    fn open_checked_and_saves_as_match_save_across_note_shapes() {
        let cases = [
            "",
            "\n\n   \n",
            "\u{feff}---\ntitle: Test\n---\n\n# Heading\n\nBody.\n",
            "First.\n\n- item 1\n- item 2\n\n| A | B |\n| - | - |\n| 1 | 2 |\n",
            "- a\n  - b\nparagraph immediately after list\n",
        ];
        for src in cases {
            let (doc, ok) = Document::open_checked(src);
            let expected = doc.editable() && doc.save() == src;
            assert_eq!(ok, expected, "open_checked mismatch for {src:?}");
            assert_eq!(doc.saves_as(src), doc.save() == src, "saves_as mismatch for {src:?}");
            assert!(!doc.saves_as(&format!("{src}EXTRA")));
            if !src.is_empty() {
                assert!(!doc.saves_as("different"));
            }
        }

        let mut edited = Document::open("Hello\n\nWorld\n");
        let p0 = TextPath::top(0);
        let end = edited.flat(&p0).unwrap().text.len();
        edited.insert_text(&Caret { path: p0, at: end }, "!");
        let saved = edited.save();
        assert!(edited.saves_as(&saved));
        assert!(!edited.saves_as("Hello\n\nWorld\n"));
    }

    #[test]
    fn open_index_roundtrips_and_edits_prose_and_runs_independently() {
        let src = concat!(
            "\u{feff}---\ntitle: Index\n---\n\n",
            "# 目录\n\n",
            "Intro **prose**.\n\n",
            "- [First](first.md)\n",
            "  - [Child](child.md)\n\n",
            "> Quoted note\n\n",
            "---\n\n",
            "<!-- hidden comment -->\n\n",
            "```rust\nlet x = 1;\n```\n\n",
            "| A | B |\n| - | - |\n| 1 | 2 |\n\n",
            "<details>\n<summary>More</summary>\n\nInside\n\n</details>\n\n",
            "- [Second](second.md)\n",
        );
        let (mut doc, ok) = Document::open_index_checked(src);
        assert!(ok, "open_index_checked should round-trip");
        assert_eq!(doc.save(), src);
        // Rule after an IndexRun must be Rule, not FrontMatter.
        assert!(doc.blocks.iter().any(|e| matches!(e.block, Block::Raw { kind: RawKind::Rule, .. })));
        assert_eq!(
            doc.blocks.iter().filter(|e| matches!(e.block, Block::Raw { kind: RawKind::FrontMatter, .. })).count(),
            1
        );
        assert_eq!(
            doc.blocks.iter().filter(|e| matches!(e.block, Block::Raw { kind: RawKind::IndexRun, .. })).count(),
            2
        );

        // Editing intro prose keeps both IndexRuns byte-identical.
        let intro_ix = doc
            .blocks
            .iter()
            .position(|e| matches!(e.block, Block::Paragraph(_)))
            .unwrap();
        let p_intro = TextPath::top(intro_ix);
        let end = doc.flat(&p_intro).unwrap().text.len();
        doc.insert_text(&Caret { path: p_intro, at: end }, " Edited");
        let after_prose = doc.save();
        assert_eq!(after_prose, src.replacen("Intro **prose**.", "Intro **prose**. Edited", 1));

        // Updating IndexRun via sync_index_runs_from_text keeps edited prose and other IndexRun intact.
        let renamed = crate::index_list::retitle_entry(&after_prose, 0, "Renamed").unwrap().text;
        let (lo, old_hi) = doc.sync_index_runs_from_text(&renamed);
        assert!(lo < old_hi);
        assert_eq!(doc.save(), renamed);

        // Removing the second run's sole entry keeps prose and first run intact.
        let removed_second = crate::index_list::remove_entry(&renamed, 2).unwrap().text;
        doc.sync_index_runs_from_text(&removed_second);
        assert_eq!(doc.save(), removed_second.trim_end_matches('\n').to_string() + "\n");
    }

    #[test]
    fn open_index_preserves_tight_heading_before_index_run() {
        let tight = "# 目录\n- [A](a.md)\n";
        let (doc, ok) = Document::open_index_checked(tight);
        assert!(ok);
        assert_eq!(doc.save(), tight);
        assert!(doc.saves_as(tight));
    }

    #[test]
    fn matching_slot_matches_writer_order_across_duplicates_and_edits() {
        let mut doc = Document::open("Alpha _one_\n\nBeta *two*\n\nBeta _two_\n");
        let end = doc.flat(&TextPath::top(0)).unwrap().text.len();
        doc.insert_text(&Caret { path: TextPath::top(0), at: end }, "!");
        assert!(doc.matching_slot(0).is_none());
        assert_eq!(doc.matching_slot(1).and_then(|s| s.text.as_deref()), Some("Beta *two*"));
        assert_eq!(doc.matching_slot(2).and_then(|s| s.text.as_deref()), Some("Beta _two_"));

        let dup = doc.blocks[1].block.clone();
        doc.blocks.insert(1, Entry::new(dup.clone_fresh(), None));
        doc.blocks.insert(2, Entry::new(dup.clone_fresh(), None));
        doc.blocks.insert(3, Entry::new(dup.clone_fresh(), None));
        let (saved, ranges) = doc.save_with_ranges();
        assert_eq!(doc.matching_slot(1).and_then(|s| s.text.as_deref()), Some("Beta *two*"));
        assert_eq!(doc.matching_slot(2).and_then(|s| s.text.as_deref()), Some("Beta _two_"));
        assert!(doc.matching_slot(3).is_none());
        assert_eq!(doc.matching_slot(4).and_then(|s| s.text.as_deref()), Some("Beta *two*"));
        assert_eq!(doc.matching_slot(5).and_then(|s| s.text.as_deref()), Some("Beta _two_"));
        assert_eq!(&saved[ranges[1].clone()], "Beta *two*");
        assert_eq!(&saved[ranges[2].clone()], "Beta _two_");
        assert_eq!(&saved[ranges[4].clone()], "Beta *two*");
        assert_eq!(&saved[ranges[5].clone()], "Beta _two_");
        assert!(doc.saves_as(&saved));
    }

    #[test]
    fn restored_html_keeps_the_folds_the_reader_set() {
        let a = "<details><summary>A</summary>a</details>\n";
        let b = "<details open><summary>B</summary>b</details>\n";
        let mut doc = Document::open(&format!("<div>\n{a}{b}</div>\n"));
        let p = TextPath::top(0);
        assert!(!doc.toggle_html_details(&p, 1, true));
        let older = doc.blocks.clone();

        // A fold before it goes out of the source, and comes back with the older block.
        doc.set_open_raw_block(Some(p.clone()));
        let at = doc.flat(&p).unwrap().text.find(a).unwrap();
        doc.delete_range(&p, at, at + a.len());
        assert_eq!(doc.html_details_overrides(&p), HashMap::from([(0, false)]));
        doc.restore_blocks(0..1, older);
        assert_eq!(doc.html_details_overrides(&p), HashMap::from([(1, false)]));
    }

    #[test]
    fn origin_first_slot_matching_guards_move_duplicate_and_edited_origin() {
        // Cut-and-paste move before an untouched block keeps every untouched block's spelling.
        let src = "First _a_\n\nSecond _b_\n\nThird _c_\n";
        let mut cut_move = Document::open(src);
        let moved = cut_move.copy_node(Some(&TextPath::top(2)));
        cut_move.delete_node(&TextPath::top(2));
        let end = cut_move.flat(&TextPath::top(0)).unwrap().text.len();
        let blank = cut_move.enter(&Caret { path: TextPath::top(0), at: end });
        cut_move.paste(&blank, &moved);
        let saved = cut_move.save();
        assert_eq!(saved, "First _a_\n\nThird _c_\n\nSecond _b_\n");
        assert!(cut_move.saves_as(&saved));
        assert_eq!(cut_move.save_prefix(20), truncate_utf8_prefix(saved, 20));

        // Direct block reorder preserving origins keeps every original slot's bytes.
        let mut swapped = Document::open(src);
        swapped.blocks.swap(0, 2);
        let saved = swapped.save();
        assert_eq!(saved, "Third _c_\n\nSecond _b_\n\nFirst _a_\n");
        assert!(swapped.saves_as(&saved));
        assert_eq!(swapped.save_prefix(20), truncate_utf8_prefix(saved, 20));

        // Duplicating a block via copy-and-paste preserves untouched duplicates' spellings.
        let mut dup = Document::open("Intro\n\nBeta *two*\n\nBeta _two_\n");
        let copied = dup.copy_node(Some(&TextPath::top(1)));
        let end = dup.flat(&TextPath::top(0)).unwrap().text.len();
        let before = dup.enter(&Caret { path: TextPath::top(0), at: end });
        dup.paste(&before, &copied);
        let saved = dup.save();
        assert_eq!(saved, "Intro\n\nBeta *two*\n\nBeta *two*\n\nBeta _two_\n");
        assert!(dup.saves_as(&saved));
        let last_end = dup.flat(&TextPath::top(3)).unwrap().text.len();
        let after = dup.enter(&Caret { path: TextPath::top(3), at: last_end });
        dup.paste(&after, &copied);
        let saved = dup.save();
        assert_eq!(saved, "Intro\n\nBeta *two*\n\nBeta *two*\n\nBeta _two_\n\nBeta *two*\n");
        assert!(dup.saves_as(&saved));
        assert_eq!(dup.save_prefix(28), truncate_utf8_prefix(saved, 28));

        // An edited block whose origin slot no longer renders to it never reuses old bytes.
        let mut edited = Document::open("Alpha _one_.\n\nBeta _two_\n");
        let end = edited.flat(&TextPath::top(0)).unwrap().text.len();
        edited.insert_text(&Caret { path: TextPath::top(0), at: end }, "!");
        assert_eq!(edited.blocks[0].origin, Some(0));
        assert!(edited.matching_slot(0).is_none());
        let saved = edited.save();
        assert_eq!(saved, "Alpha _one_.!\n\nBeta _two_\n");
        assert!(edited.saves_as(&saved));

        assert!(edited.set_heading(&TextPath::top(0), &TextPath::top(0), 2));
        assert_eq!(edited.blocks[0].origin, Some(0));
        assert!(edited.matching_slot(0).is_none());
        let saved = edited.save();
        assert!(saved.starts_with("## ") && saved.ends_with("\n\nBeta _two_\n"), "{saved:?}");
        assert_ne!(saved, "Alpha _one_.\n\nBeta _two_\n");
        assert!(edited.saves_as(&saved));
        assert_eq!(edited.save_prefix(16), truncate_utf8_prefix(saved, 16));
    }

    #[test]
    fn adopt_from_handles_swap_nested_html_folds_list_wrap_and_open_raw_block() {
        use crate::edit::Step;

        // 1. Swap of two code blocks across whole-document replacement.
        let mut old = Document::open("```rust\nfn a() {}\n```\n\n```python\ndef b(): pass\n```\n");
        let (id0, id1) = (old.blocks[0].id, old.blocks[1].id);
        let mut new = Document::open("```python\ndef b(): pass\n```\n\n```rust\nfn a() {}\n```\n");
        new.adopt_from(&mut old);
        assert_eq!((new.block_index(id0), new.block_index(id1)), (Some(1), Some(0)));

        // 2. Text and a fold put in before an opened fold in the same HTML block.
        let mut old_html = Document::open("<div>\n<details><summary>Keep</summary><p>body</p></details>\n</div>\n");
        assert!(old_html.toggle_html_details(&TextPath::top(0), 0, false));
        let mut moved = Document::open(
            "<div>\n<p>Added text</p>\n<details><summary>New</summary><p>x</p></details>\n<details><summary>Keep</summary><p>body</p></details>\n</div>\n",
        );
        moved.adopt_from(&mut old_html);
        assert!(!moved.html_details_is_open(&TextPath::top(0), 0, false));
        assert!(moved.html_details_is_open(&TextPath::top(0), 1, false));

        // 3. Paragraph put in before opened code inside a list item.
        let mut old_list = Document::open("- ```\n  let x = 1;\n  ```\n");
        let code_id = old_list.node(&TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None }).unwrap().id();
        let mut new_list = Document::open("- Intro\n\n  ```\n  let x = 1;\n  ```\n");
        new_list.adopt_from(&mut old_list);
        assert_eq!(new_list.node(&TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None }).unwrap().id(), code_id);

        // 4. Block wrapped into a fold: sibling keeps its ID; old top-level ID is gone.
        let mut old_wrap = Document::open("Target.\n\nSibling.\n");
        let (target_id, sibling_id) = (old_wrap.blocks[0].id, old_wrap.blocks[1].id);
        let mut new_wrap = Document::open("<details>\n<summary>Fold</summary>\n\nTarget.\n\n</details>\n\nSibling.\n");
        new_wrap.adopt_from(&mut old_wrap);
        assert_eq!(new_wrap.block_index(target_id), None);
        assert_eq!(new_wrap.block_index(sibling_id), Some(1));

        // 5. open_raw_block follows its block, closes when replaced by another kind or gone.
        let mut open_doc = Document::open("<div>raw</div>\n\nTail.\n");
        open_doc.set_open_raw_block(Some(TextPath::top(0)));
        let mut next = Document::open("Head.\n\n<div>raw</div>\n\nTail.\n");
        next.adopt_from(&mut open_doc);
        assert_eq!(next.open_raw_block(), Some(TextPath::top(1)));

        let mut after_rep = Document::open("Head.\n\nParagraph now.\n\nTail.\n");
        after_rep.adopt_from(&mut next);
        assert_eq!(after_rep.open_raw_block(), None);

        let mut gone_src = Document::open("<div>raw</div>\n\nTail.\n");
        gone_src.set_open_raw_block(Some(TextPath::top(0)));
        let mut after_gone = Document::open("Tail.\n");
        after_gone.adopt_from(&mut gone_src);
        assert_eq!(after_gone.open_raw_block(), None);
    }
}
