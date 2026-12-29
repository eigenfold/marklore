//! A note as an editable document (ARCHITECTURE.md L1, L2): blocks of the tree, each
//! remembering which block of the file it came from, and saving that writes
//! untouched blocks byte for byte. Ported from the Electron editor's `load`
//! and `write` (`src/rich/markdown.js`).

use std::borrow::Cow;
use std::collections::HashMap;
use std::mem::discriminant;
use std::ops::Range;
use std::sync::Arc;

use crate::edit::{Step, TextPath};
use crate::merge::merge_with_defs;
use crate::model::{Block, RawKind};
use crate::read::{Span, parse_blocks, parse_blocks_with_heading_spans, split, split_index, with_ref_defs_arc};
use crate::refdefs::RefDefs;
use crate::write::{joins_text_above, write_block};

fn is_index_run(block: &Block) -> bool {
    matches!(block, Block::Raw { kind: RawKind::IndexRun, .. })
}

/// A block as read from the file.
#[derive(Debug, Clone)]
pub struct Slot {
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
    pub block: Block,
    pub origin: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Document {
    lead: String,
    slots: Arc<Vec<Slot>>,
    edit: BlockEdit,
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
    /// HTML), kept addressable by block path through intermediate syntax edits.
    open_raw_block: Option<crate::edit::TextPath>,
    /// Transient open/closed state of `<details>` inside `RawKind::Html` blocks (never saved).
    html_details_open: std::collections::HashMap<(crate::edit::TextPath, usize), bool>,
}

/// What the edit knows about the surviving paths. The editor consumes this
/// together with the block span. Never written to a note.
#[derive(Clone, Debug, Default)]
struct BlockEdit {
    splices: Vec<(usize, usize, usize)>,
    positions: Option<Vec<Option<usize>>>,
    restored: Option<Vec<BlockSnapshot>>,
    folds: Vec<(TextPath, bool)>,
    in_place: bool,
    children: HashMap<usize, Vec<ChildEdit>>,
}

/// Steps relative to their top-level block. An undo reads the same
/// edits backwards, without matching equal siblings a second time.
#[derive(Clone, Debug)]
enum ChildEdit {
    Splice { at: Vec<Step>, removed: usize, added: usize },
    List { parent: Vec<Step>, left: usize, child: usize, offset: usize, split: bool },
}

fn shifted(k: usize, at: usize, removed: usize, added: usize) -> Option<usize> {
    if k < at { Some(k) } else if k < at + removed { None } else { Some(k - removed + added) }
}

impl ChildEdit {
    fn apply(&self, steps: &mut [Step], reverse: bool) -> Option<()> {
        match self {
            Self::Splice { at, removed, added } => {
                let (&start, parent) = at.split_last()?;
                if !steps.starts_with(parent) { return Some(()) }
                let Some(step) = steps.get_mut(parent.len()) else { return Some(()) };
                let (k, at) = match (step, start) {
                    (Step::List(i, k), Step::List(j, at)) | (Step::Column(i, k), Step::Column(j, at)) if *i == j => (k, at),
                    (Step::Quote(k), Step::Quote(at)) | (Step::Details(k), Step::Details(at)) => (k, at),
                    _ => return Some(()),
                };
                let (removed, added) = if reverse { (added, removed) } else { (removed, added) };
                *k = shifted(*k, at, *removed, *added)?;
            }
            Self::List { parent, left, child, offset, split } => {
                if steps.starts_with(parent)
                    && let Some(Step::List(i, k)) = steps.get_mut(parent.len())
                {
                    if *split != reverse {
                        if *i == *left && *k >= *child {
                            *k = *k - *child + *offset;
                            *i += 1;
                        } else if *i > *left {
                            *i += 1;
                        }
                    } else if *i > *left {
                        if *i == *left + 1 {
                            *k = (*k).checked_sub(*offset)? + *child;
                        }
                        *i -= 1;
                    }
                }
            }
        }
        Some(())
    }
}

impl Document {
    pub(crate) fn note_splice(&mut self, at: usize, removed: usize, added: usize) {
        self.edit.splices.push((at, removed, added));
    }

    /// Text/format operations which leave all block paths in place.
    pub fn edited_in_place(&mut self) {
        self.edit.in_place = true;
    }

    pub(crate) fn block_splice(&mut self, at: &TextPath, removed: usize, added: usize) {
        if at.steps.is_empty() {
            self.note_splice(at.block, removed, added);
        } else {
            self.edit.children.entry(at.block).or_default().push(ChildEdit::Splice {
                at: at.steps.clone(), removed, added,
            });
        }
    }

    pub(crate) fn list_break(&mut self, parent: TextPath, left: usize, child: usize, offset: usize, split: bool) {
        self.edit.children.entry(parent.block).or_default().push(ChildEdit::List {
            parent: parent.steps, left, child, offset, split,
        });
    }

    // Native folds live in the tree itself, so capture their view before
    // replacing the tree. Ordinary tree edits already move these with it.
    fn fold_states(&self, range: Range<usize>, overrides_only: bool) -> Vec<(TextPath, bool)> {
        let mut states = Vec::new();
        for k in range {
            let _ = crate::slug::walk_block(&self.blocks[k].block, k, |p, b, _| {
                if let Block::Details { fold, .. } = b
                    && (!overrides_only || fold.folded == fold.open)
                {
                    states.push((p.clone(), fold.folded));
                }
                None::<()>
            });
        }
        states
    }

    pub fn restoring_blocks(&mut self, range: Range<usize>, target: Vec<BlockSnapshot>) {
        let folds = self.fold_states(range, false);
        self.edit = BlockEdit { restored: Some(target), folds, ..Default::default() };
    }

    pub fn clear_block_edit(&mut self) {
        self.edit = BlockEdit::default();
    }
}

/// One entry in the editor's shadow. An original slot is immutable. A new
/// block has no slot, so snapshots share its identity across text edits too.
#[derive(Clone, Debug)]
pub enum BlockSnapshot {
    Origin(usize),
    Owned(Arc<Entry>, BlockIdentity),
}

/// A new block has a birth shared with later versions of it. A separate
/// token changes only on structural edits, so undo of an in-place edit
/// still knows that even identical children stayed at their paths.
#[derive(Clone, Debug, Default)]
pub struct BlockIdentity {
    birth: Option<Arc<()>>,
    structure: Option<Arc<Structure>>,
}

#[derive(Debug)]
struct Structure {
    // Keep no history alive past the undo log.
    previous: Option<std::sync::Weak<Structure>>,
    edits: Vec<ChildEdit>,
}

impl Structure {
    fn follows(&self, other: &BlockSnapshot) -> bool {
        !self.edits.is_empty() && match (&self.previous, other.identity().structure) {
            (None, None) => true,
            (Some(prev), Some(id)) => prev.as_ptr() == Arc::as_ptr(&id),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Slot(usize),
    Added(*const ()),
}

impl BlockSnapshot {
    pub fn from_entry(entry: &Entry, doc: &Document) -> Self {
        if let Some(ix) = entry.origin
            && doc.slot_node(ix).is_some_and(|b| *b == entry.block)
        {
            return Self::Origin(ix);
        }
        Self::owned(entry, None, false, &[])
    }

    pub fn to_entry(&self, doc: &Document) -> Entry {
        match self {
            Self::Origin(ix) => Entry {
                block: doc.slot_node(*ix).cloned().unwrap_or_else(Block::empty_paragraph),
                origin: Some(*ix),
            },
            Self::Owned(entry, _) => (**entry).clone(),
        }
    }

    /// Matching content alone cannot identify an adjacent copy on undo.
    pub fn same_version(&self, other: &Self, doc: &Document) -> bool {
        match (self, other) {
            (Self::Origin(a), Self::Origin(b)) => a == b,
            (Self::Owned(a, _), Self::Owned(b, _)) if Arc::ptr_eq(a, b) => true,
            _ => self.key() == other.key() && self.origin_of() == other.origin_of()
                && self.block(doc) == other.block(doc),
        }
    }

    pub fn eq_entry(&self, entry: &Entry, doc: &Document) -> bool {
        match self {
            Self::Origin(ix) => entry.origin == Some(*ix) && doc.slot_node(*ix).is_some_and(|b| *b == entry.block),
            Self::Owned(e, _) => e.origin == entry.origin && e.block == entry.block,
        }
    }

    pub fn make_owned_mut(&mut self, doc: &Document) -> &mut Entry {
        if let Self::Origin(ix) = *self {
            let entry = Entry {
                block: doc.slot_node(ix).cloned().unwrap_or_else(Block::empty_paragraph),
                origin: Some(ix),
            };
            *self = Self::Owned(Arc::new(entry), BlockIdentity::default());
        }
        match self {
            Self::Owned(arc, _) => Arc::make_mut(arc),
            Self::Origin(_) => unreachable!(),
        }
    }

    pub fn origin_of(&self) -> Option<usize> {
        match self {
            Self::Origin(ix) => Some(*ix),
            Self::Owned(e, _) => e.origin,
        }
    }

    pub fn block<'a>(&'a self, doc: &'a Document) -> Option<&'a Block> {
        match self {
            Self::Origin(ix) => doc.slot_node(*ix),
            Self::Owned(e, _) => Some(&e.block),
        }
    }

    fn identity(&self) -> BlockIdentity {
        match self {
            Self::Origin(_) => BlockIdentity::default(),
            Self::Owned(_, id) => id.clone(),
        }
    }

    fn key(&self) -> Key {
        match self {
            Self::Owned(_, BlockIdentity { birth: Some(id), .. }) => Key::Added(Arc::as_ptr(id)),
            _ => Key::Slot(self.origin_of().expect("original slot")),
        }
    }

    fn same_structure(&self, other: &Self) -> bool {
        match (self.identity().structure, other.identity().structure) {
            (Some(a), Some(b)) => Arc::ptr_eq(&a, &b),
            (None, None) => true,
            _ => false,
        }
    }

    fn owned(entry: &Entry, previous: Option<&Self>, in_place: bool, edits: &[ChildEdit]) -> Self {
        let mut id = previous.map(Self::identity).unwrap_or_default();
        if entry.origin.is_none() && id.birth.is_none() {
            id.birth = Some(Arc::new(()));
        }
        if (!in_place || !edits.is_empty()) && has_children(&entry.block) {
            id.structure = Some(Arc::new(Structure {
                previous: id.structure.as_ref().map(Arc::downgrade),
                edits: edits.to_vec(),
            }));
        }
        Self::Owned(Arc::new(entry.clone()), id)
    }

    pub fn updated(&self, entry: &Entry) -> Self {
        Self::owned(entry, Some(self), true, &[])
    }
}

/// Equal values take the next unused occurrence in reading order. HashMap
/// checks equality even on collisions. Only one compatible change between
/// ordered neighbours is unambiguous without a recorded edit.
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

/// One comparison per requested pair of containers or raw blocks. No
/// document trees or source strings are copied for a move.
#[derive(Debug, Default)]
struct Children {
    steps: HashMap<Step, Step>,
    folds: Vec<Option<usize>>,
}

impl Children {
    fn compare(old: &Block, new: &Block, before: &Arc<RefDefs>, after: &Arc<RefDefs>) -> Self {
        use crate::rawview::HtmlSlotKind;
        let mut result = Self::default();
        let mut children = |a: &[Block], b: &[Block], from: &dyn Fn(usize) -> Step, to: &dyn Fn(usize) -> Step| {
            for (i, target) in by_content(a, b, same_kind).into_iter().enumerate() {
                if let Some(j) = target {
                    result.steps.insert(from(i), to(j));
                }
            }
        };
        match (old, new) {
            (Block::Quote(a), Block::Quote(b)) => children(a, b, &Step::Quote, &Step::Quote),
            (Block::Details { children: a, .. }, Block::Details { children: b, .. }) => {
                if let (Some((_, a)), Some((_, b))) = (a.split_first(), b.split_first()) {
                    let step = |i| Step::Details(i + 1);
                    children(a, b, &step, &step);
                    result.steps.insert(Step::Details(0), Step::Details(0));
                }
            }
            (Block::List { items: a, .. }, Block::List { items: b, .. }) => {
                // Preserve whole items first: identical code in two different
                // items travels with its own item in a reorder. The rest can
                // cross item boundaries in a split or a join.
                let items = by_content(a, b, |_, _| false);
                let mut taken = vec![false; b.len()];
                for (i, &target) in items.iter().enumerate() {
                    if let Some(j) = target {
                        taken[j] = true;
                        for k in 0..a[i].blocks.len() {
                            result.steps.insert(Step::List(i, k), Step::List(j, k));
                        }
                    }
                }
                let (left, av) = list_children(a, |i| items[i].is_none());
                let (right, bv) = list_children(b, |j| !taken[j]);
                for (i, target) in match_seq(&av, &bv, same_kind).into_iter().enumerate() {
                    if let Some(j) = target {
                        result.steps.insert(left[i], right[j]);
                    }
                }
            }
            (Block::Columns(a), Block::Columns(b)) => {
                for (i, target) in by_content(a, b, |_, _| true).into_iter().enumerate() {
                    if let Some(j) = target {
                        children(&a[i].blocks, &b[j].blocks, &|k| Step::Column(i, k), &|k| Step::Column(j, k));
                    }
                }
            }
            (Block::Raw { kind, source: a }, Block::Raw { source: b, .. }) => {
                let a = with_ref_defs_arc(before, || crate::rawview::raw_texts_cached(*kind, a));
                let b = with_ref_defs_arc(after, || crate::rawview::raw_texts_cached(*kind, b));
                result.folds = by_content(&fold_signatures(&a), &fold_signatures(&b), |_, _| true);
                // A paragraph inserted next to a changed code box must not
                // turn it into an ambiguous two-element replacement.
                for code in [true, false] {
                    let slots = |t: &crate::rawview::RawTexts| {
                        t.in_order().filter(|(_, s)| (s.kind == HtmlSlotKind::Code) == code)
                            .map(|(n, _)| n).collect::<Vec<_>>()
                    };
                    let (left, right) = (slots(&a), slots(&b));
                    let av = raw_signatures(&a, &left);
                    let bv = raw_signatures(&b, &right);
                    for (i, target) in by_content(&av, &bv, |x, y| x.0 == y.0).into_iter().enumerate() {
                        if let Some(j) = target {
                            result.steps.insert(Step::Details(left[i]), Step::Details(right[j]));
                        }
                    }
                }
            }
            _ => {}
        }
        result
    }
}

fn list_children(items: &[crate::model::ListItem], keep: impl Fn(usize) -> bool) -> (Vec<Step>, Vec<&Block>) {
    items.iter().enumerate().filter(|(i, _)| keep(*i)).flat_map(|(i, item)| {
        item.blocks.iter().enumerate().map(move |(k, block)| (Step::List(i, k), block))
    }).unzip()
}

fn raw_signatures<'a>(
    texts: &'a crate::rawview::RawTexts,
    numbers: &[usize],
) -> Vec<(crate::rawview::HtmlSlotKind, Option<&'a str>, &'a str)> {
    numbers.iter().map(|&n| {
        let slot = texts.get(n).expect("slot from in_order");
        (slot.kind, slot.lang.as_deref(), slot.flat.text.as_str())
    }).collect()
}

#[derive(Debug)]
struct Side {
    slots: Arc<Vec<Slot>>,
    refs: Arc<RefDefs>,
}

impl Side {
    fn of(doc: &Document) -> Self {
        Self { slots: doc.slots.clone(), refs: doc.ref_defs.clone() }
    }

    fn block<'a>(&'a self, snapshot: &'a BlockSnapshot) -> Option<&'a Block> {
        match snapshot {
            BlockSnapshot::Origin(ix) => self.slots.get(*ix).map(|s| &s.node),
            BlockSnapshot::Owned(entry, _) => Some(&entry.block),
        }
    }
}

#[derive(Debug)]
pub struct BlockMoves {
    lo: usize,
    inside: Vec<Option<usize>>,
    made: usize,
    pairs: HashMap<usize, (BlockSnapshot, BlockSnapshot)>,
    before: Side,
    after: Side,
    children: std::cell::RefCell<HashMap<TextPath, Option<Children>>>,
}

fn has_children(block: &Block) -> bool {
    matches!(block, Block::List { .. } | Block::Quote(_) | Block::Details { .. } | Block::Columns(_)
        | Block::Raw { kind: RawKind::Html | RawKind::Quote, .. })
}

impl BlockMoves {
    /// The new document has just been opened. Its slot numbers index
    /// only that parse. The old side shares the editor's current shadow.
    pub fn between_docs(old: &Document, new: &Document, shadow: &[BlockSnapshot]) -> Self {
        let a: Vec<_> = old.blocks.iter().map(|e| &e.block).collect();
        let b: Vec<_> = new.blocks.iter().map(|e| &e.block).collect();
        let inside = match_seq(&a, &b, same_kind);
        let mut pairs = HashMap::new();
        for (i, &j) in inside.iter().enumerate() {
            if let Some(j) = j && has_children(a[i]) {
                pairs.insert(i, (shadow[i].clone(), BlockSnapshot::Origin(j)));
            }
        }
        Self {
            lo: 0, inside, made: b.len(), pairs, before: Side::of(old), after: Side::of(new),
            children: Default::default(),
        }
    }

    pub fn missing(doc: &Document, lo: usize, removed: usize, made: usize) -> Self {
        Self {
            lo, inside: vec![None; removed], made, pairs: HashMap::new(),
            before: Side::of(doc), after: Side::of(doc), children: Default::default(),
        }
    }

    /// Record the same correspondence in the undo shadow and in the view.
    pub fn for_edit(
        doc: &Document, lo: usize, old: &[BlockSnapshot], new: &[Entry],
    ) -> (Self, Vec<BlockSnapshot>) {
        let edit = &doc.edit;
        let restored = doc.edit.restored.as_ref().filter(|r| r.len() == new.len());
        let mut inside = vec![None; old.len()];
        let spliced = !edit.splices.is_empty()
            && old.len() + edit.splices.iter().map(|s| s.2).sum::<usize>()
                == new.len() + edit.splices.iter().map(|s| s.1).sum::<usize>();
        if let Some(positions) = &edit.positions {
            for (i, target) in inside.iter_mut().enumerate() {
                *target = positions.get(lo + i).copied().flatten().and_then(|k| k.checked_sub(lo));
            }
        } else if spliced {
            for (i, target) in inside.iter_mut().enumerate() {
                *target = edit.splices.iter().try_fold(lo + i, |k, &(at, removed, added)| {
                    shifted(k, at, removed, added)
                }).and_then(|k| k.checked_sub(lo));
            }
        } else if old.len() == new.len() && (edit.in_place || !edit.children.is_empty()) {
            inside = (0..old.len()).map(Some).collect();
        } else {
            let mut counts = HashMap::new();
            for saved in old {
                *counts.entry(saved.key()).or_insert(0usize) += 1;
            }
            let keys: Vec<_> = new.iter().enumerate().map(|(j, entry)| {
                restored.map(|r| r[j].key()).or_else(|| entry.origin.map(Key::Slot))
            }).collect();
            let mut positions = HashMap::new();
            for (j, &key) in keys.iter().enumerate() {
                if let Some(key) = key {
                    positions.entry(key).and_modify(|v| *v = None).or_insert(Some(j));
                }
            }
            let known = |key: Key| {
                (restored.is_some() || matches!(key, Key::Slot(_)))
                    && counts.get(&key).is_none_or(|&n| n == 1)
                    && positions.get(&key) != Some(&None)
            };
            let mut unknown = Vec::new();
            for (i, saved) in old.iter().enumerate() {
                if known(saved.key()) {
                    inside[i] = positions.get(&saved.key()).copied().flatten();
                } else if let Some(block) = saved.block(doc) {
                    unknown.push((i, block));
                }
            }
            if !unknown.is_empty() {
                let free: Vec<_> = (0..new.len()).filter(|&j| !keys[j].is_some_and(known)).collect();
                let a: Vec<_> = unknown.iter().map(|&(_, b)| b).collect();
                let b: Vec<_> = free.iter().map(|&j| &new[j].block).collect();
                for ((i, _), target) in unknown.into_iter().zip(match_seq(&a, &b, same_kind)) {
                    inside[i] = target.map(|j| free[j]);
                }
            }
        }
        for (saved, target) in old.iter().zip(&mut inside) {
            *target = target.filter(|&j| saved.block(doc).zip(new.get(j)).is_some_and(|(b, e)| same_kind(b, &e.block)));
        }
        let mut previous = vec![None; new.len()];
        for (i, &target) in inside.iter().enumerate() {
            if let Some(j) = target { previous[j] = Some(&old[i]); }
        }
        let next = restored.cloned().unwrap_or_else(|| new.iter().zip(previous).enumerate()
            .map(|(j, (e, from))| {
                let edits = edit.children.get(&(lo + j)).map(Vec::as_slice).unwrap_or_default();
                BlockSnapshot::owned(e, from, edit.in_place, edits)
            }).collect());
        let mut pairs = HashMap::new();
        for (i, &target) in inside.iter().enumerate() {
            if let Some(j) = target && has_children(&new[j].block) && !old[i].same_structure(&next[j]) {
                pairs.insert(i, (old[i].clone(), next[j].clone()));
            }
        }
        let moves = Self {
            lo, inside, made: new.len(), pairs, before: Side::of(doc), after: Side::of(doc),
            children: Default::default(),
        };
        (moves, next)
    }

    pub fn block(&self, block: usize) -> Option<usize> {
        let Some(i) = block.checked_sub(self.lo) else { return Some(block) };
        match self.inside.get(i) {
            Some(target) => target.map(|j| self.lo + j),
            None => Some(block - self.inside.len() + self.made),
        }
    }

    fn remap(&self, path: &TextPath, fold: Option<usize>) -> Option<(TextPath, Option<usize>)> {
        let dest = self.block(path.block)?;
        let unchanged = || (TextPath { block: dest, ..path.clone() }, fold);
        if path.steps.is_empty() && fold.is_none() {
            return Some(unchanged());
        }
        let Some((a, b)) = path.block.checked_sub(self.lo).and_then(|i| self.pairs.get(&i)) else {
            return Some(unchanged());
        };
        // A fresh parse cannot be the predecessor of an undo snapshot.
        let same_doc = Arc::ptr_eq(&self.before.slots, &self.after.slots);
        if same_doc && let Some(next) = b.identity().structure.filter(|s| s.follows(a)) {
            let (mut to, fold) = unchanged();
            for edit in &next.edits {
                edit.apply(&mut to.steps, false)?;
            }
            return Some((to, fold));
        }
        if same_doc && let Some(prev) = a.identity().structure.filter(|s| s.follows(b)) {
            let (mut to, fold) = unchanged();
            for edit in prev.edits.iter().rev() {
                edit.apply(&mut to.steps, true)?;
            }
            return Some((to, fold));
        }
        let (old, new) = (self.before.block(a)?, self.after.block(b)?);
        let mut cache = self.children.borrow_mut();
        let mut from = TextPath::top(path.block);
        let mut to = TextPath { block: dest, steps: Vec::new(), cell: path.cell };
        for depth in 0..=path.steps.len() {
            if depth == path.steps.len() && fold.is_none() { return Some((to, None)) }
            let map = cache.entry(from.clone()).or_insert_with(|| {
                let a = crate::edit::block_at(old, &from.steps)?;
                let b = crate::edit::block_at(new, &to.steps)?;
                (a != b).then(|| Children::compare(a, b, &self.before.refs, &self.after.refs))
            });
            let Some(map) = map else {
                to.steps.extend_from_slice(&path.steps[depth..]);
                return Some((to, fold));
            };
            let Some(&step) = path.steps.get(depth) else {
                let index = map.folds.get(fold?).copied().flatten()?;
                return Some((to, Some(index)));
            };
            from.steps.push(step);
            to.steps.push(*map.steps.get(&step)?);
        }
        None
    }

    pub fn path(&self, path: &TextPath) -> Option<TextPath> {
        Some(self.remap(path, None)?.0)
    }

    pub fn html_fold(&self, path: &TextPath, fold: usize) -> Option<(TextPath, usize)> {
        let (to, index) = self.remap(path, Some(fold))?;
        Some((to, index?))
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
                    Some(kind) => (vec![Block::Raw { source: text.to_string(), kind }], Vec::new()),
                    None => {
                        let (b, hspans) = parse_blocks_with_heading_spans(text);
                        if b.is_empty() {
                            (vec![Block::Raw { source: text.to_string(), kind: crate::model::RawKind::Other }], Vec::new())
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
                    slots.push(Slot {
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
            slots.push(Slot {
                node: Block::empty_paragraph(),
                text: Some(String::new()),
                gap: src.to_string(),
                span: bom.len()..bom.len(),
                heading_spans: Vec::new(),
            });
            let blocks = vec![Entry { block: Block::empty_paragraph(), origin: Some(0) }];
            return Document { lead: bom.to_string(), slots: Arc::new(slots), edit: BlockEdit::default(), blocks, tables: Default::default(), cell_trees: Default::default(), table_writes: 0, ref_defs, open_raw_block: None, html_details_open: Default::default() };
        }
        let blocks = slots.iter().enumerate().map(|(i, s)| Entry { block: s.node.clone(), origin: Some(i) }).collect();
        Document { lead, slots: Arc::new(slots), edit: BlockEdit::default(), blocks, tables: Default::default(), cell_trees: Default::default(), table_writes: 0, ref_defs, open_raw_block: None, html_details_open: Default::default() }
    }

    /// Builds a read-only in-memory document directly from parsed blocks (e.g. footnote preview).
    pub fn from_blocks(blocks: Vec<Block>) -> Document {
        Self::from_blocks_with_refs(blocks, Arc::new(RefDefs::default()))
    }

    /// Builds a read-only in-memory document with inherited reference definitions.
    pub fn from_blocks_with_refs(blocks: Vec<Block>, ref_defs: Arc<RefDefs>) -> Document {
        let blocks = blocks
            .into_iter()
            .map(|block| Entry { block, origin: None })
            .collect();
        Document {
            lead: String::new(),
            slots: Arc::default(),
            edit: BlockEdit::default(),
            blocks,
            tables: Default::default(),
            cell_trees: Default::default(),
            table_writes: 0,
            ref_defs,
            open_raw_block: None,
            html_details_open: Default::default(),
        }
    }

    pub fn html_details_is_open(&self, raw_path: &crate::edit::TextPath, detail_index: usize, default_open: bool) -> bool {
        self.html_details_open.get(&(raw_path.clone(), detail_index)).copied().unwrap_or(default_open)
    }

    pub fn toggle_html_details(&mut self, raw_path: &crate::edit::TextPath, detail_index: usize, default_open: bool) -> bool {
        let next = !self.html_details_is_open(raw_path, detail_index, default_open);
        self.html_details_open.insert((raw_path.clone(), detail_index), next);
        next
    }

    /// Whether `p` can stay open as a local raw block source editor.
    fn can_hold_open_raw_block(&self, p: &crate::edit::TextPath) -> bool {
        p.steps.is_empty()
            && p.cell.is_none()
            && matches!(self.node(p), Some(Block::Raw { kind: RawKind::Other | RawKind::Html, .. }))
            && !self.is_html_image_line(p)
    }

    pub fn has_block_state(&self) -> bool {
        self.open_raw_block.is_some() || !self.html_details_open.is_empty()
            || crate::slug::walk_blocks(self, |_, block, _| {
                matches!(block, Block::Details { fold, .. } if fold.folded == fold.open).then_some(())
            }).is_some()
    }

    /// The folds of HTML opened or closed by hand, and any open raw block
    /// source editor, go along with their blocks.
    pub fn move_html_details(&mut self, moves: &BlockMoves) {
        for (path, folded) in std::mem::take(&mut self.edit.folds) {
            if let Some(to) = moves.path(&path) {
                self.set_folded(&to, folded);
            }
        }
        self.clear_block_edit();
        self.html_details_open = std::mem::take(&mut self.html_details_open)
            .into_iter()
            .filter_map(|((path, ix), open)| Some((moves.html_fold(&path, ix)?, open)))
            .collect();
        self.open_raw_block = self
            .open_raw_block
            .take()
            .and_then(|p| moves.path(&p))
            .filter(|p| self.can_hold_open_raw_block(p));
    }

    /// Takes over the folds of HTML opened or closed by hand and any open raw
    /// block source editor from `old`, whose place this note takes; `moves`
    /// says where the blocks of `old` stand in it.
    pub fn adopt_html_details(&mut self, old: &mut Document, moves: &BlockMoves) {
        self.edit.folds = old.fold_states(0..old.blocks.len(), true);
        self.html_details_open = std::mem::take(&mut old.html_details_open);
        self.open_raw_block = old.open_raw_block.take();
        self.move_html_details(moves);
    }

    pub fn html_details_overrides(&self, raw_path: &crate::edit::TextPath) -> std::collections::HashMap<usize, bool> {
        self.html_details_open
            .iter()
            .filter_map(|((p, ix), &open)| (p == raw_path).then_some((*ix, open)))
            .collect()
    }

    pub fn is_html_slot_hidden(&self, raw_path: &crate::edit::TextPath, slot: &crate::rawview::HtmlTextSlot) -> bool {
        slot.enclosing_details
            .iter()
            .any(|&(ix, def)| !self.html_details_is_open(raw_path, ix, def))
    }

    /// Marks `path` as the raw block currently open for local editing, so
    /// temporary syntax edits keep the buffer addressable until it closes.
    pub fn set_open_raw_block(&mut self, path: Option<crate::edit::TextPath>) {
        self.open_raw_block = path;
    }

    pub fn open_raw_block(&self) -> Option<&crate::edit::TextPath> {
        self.open_raw_block.as_ref()
    }

    /// Marks `block` as the footnote definition currently open for editing.
    pub fn set_open_footnote_def(&mut self, block: Option<usize>) {
        self.open_raw_block = block.map(crate::edit::TextPath::top);
    }

    pub fn open_footnote_def(&self) -> Option<usize> {
        self.open_raw_block
            .as_ref()
            .filter(|p| p.steps.is_empty() && p.cell.is_none())
            .map(|p| p.block)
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
                    entry.block = parsed.pop().unwrap();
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
        let parsed = Self::open_index(next_text);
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

        let mut positions = vec![None; self.blocks.len()];
        let mut new_blocks = Vec::with_capacity(parsed.blocks.len());
        if same_non {
            let mut old_start = 0usize;
            let mut new_start = 0usize;
            for (&oi, &ni) in old_non.iter().zip(&new_non) {
                let old_gap = &self.blocks[old_start..oi];
                let new_gap = &parsed.blocks[new_start..ni];
                for (k, nb) in new_gap.iter().enumerate() {
                    let origin = old_gap.get(k).and_then(|ob| ob.origin);
                    new_blocks.push(Entry { block: nb.block.clone(), origin });
                }
                positions[oi] = Some(ni);
                new_blocks.push(self.blocks[oi].clone());
                old_start = oi + 1;
                new_start = ni + 1;
            }
            let old_tail = &self.blocks[old_start..];
            let new_tail = &parsed.blocks[new_start..];
            for (k, nb) in new_tail.iter().enumerate() {
                let origin = old_tail.get(k).and_then(|ob| ob.origin);
                new_blocks.push(Entry { block: nb.block.clone(), origin });
            }
            if new_blocks.is_empty() {
                new_blocks.push(Entry { block: Block::empty_paragraph(), origin: None });
            }
        } else {
            // When the prose itself was reparsed, one old occurrence
            // can supply at most one new entry with its original bytes.
            let old: Vec<_> = self.blocks.iter().map(|e| &e.block).collect();
            let new: Vec<_> = parsed.blocks.iter().map(|e| &e.block).collect();
            positions = match_seq(&old, &new, same_kind);
            let mut origins = vec![None; new.len()];
            for (i, &target) in positions.iter().enumerate() {
                if let Some(j) = target && old[i] == new[j] {
                    origins[j] = self.blocks[i].origin;
                }
            }
            new_blocks = parsed.blocks.into_iter().zip(origins)
                .map(|(e, origin)| Entry { block: e.block, origin }).collect();
        }
        self.edit = BlockEdit { positions: Some(positions), ..Default::default() };

        let lo = self
            .blocks
            .iter()
            .zip(&new_blocks)
            .take_while(|(a, b)| a.block == b.block)
            .count();
        let room = self.blocks.len().min(new_blocks.len()) - lo;
        let tail = self
            .blocks
            .iter()
            .rev()
            .zip(new_blocks.iter().rev())
            .take_while(|(a, b)| a.block == b.block)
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
        self.blocks.insert(at, Entry { block: Block::Raw { source: defs, kind: RawKind::Other }, origin: None });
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
            self.blocks.insert(place, Entry { block: Block::Raw { source, kind: RawKind::Other }, origin: None });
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

    fn moves(lo: usize, old: &Document, new: &Document) -> BlockMoves {
        let shadow: Vec<_> = old.blocks.iter().map(|e| BlockSnapshot::from_entry(e, old)).collect();
        let mut moves = BlockMoves::between_docs(old, new, &shadow);
        moves.lo = lo;
        moves
    }

    #[test]
    fn a_block_keeps_its_place_through_an_edit_unless_it_went() {
        for (old, new, want) in [
            ("a\n\nb\n", "new\n\na\n\nb\n", vec![Some(1), Some(2)]),
            ("gone\n\na\n\nb\n", "a\n\nb\n", vec![None, Some(0), Some(1)]),
            // Changed where it stands, also with another block put in above.
            ("a\n\nb\n\nc\n", "a\n\nb!\n\nc\n", vec![Some(0), Some(1), Some(2)]),
            ("a\n\n```\nx\n```\n\nc\n", "new\n\na\n\n```\ny\n```\n\nc\n", vec![Some(1), Some(2), Some(3)]),
            // Another kind of block is another block.
            ("a\n\nb\n", "a\n\n# b\n", vec![Some(0), None]),
            ("a\n\nb\n", "# c\n", vec![None, None]),
        ] {
            let moves = moves(0, &Document::open(old), &Document::open(new));
            let places: Vec<_> = (0..want.len()).map(|block| moves.block(block)).collect();
            assert_eq!(places, want, "{old:?} -> {new:?}");
        }
        // The blocks above the edit stay, those below go along by what it added.
        let moves = moves(5, &Document::open("a\n\nb\n"), &Document::open("a\n\nnew\n\nb\n"));
        assert_eq!([3, 5, 6, 7].map(|block| moves.block(block)), [3, 5, 7, 8].map(Some));
    }

    #[test]
    fn a_fold_of_html_opened_by_hand_goes_along_with_its_block() {
        let html = "<details><summary>Sum</summary><p>Body</p></details>";
        let (at, below) = (TextPath::top(1), TextPath::top(2));
        let mut old = Document::open(&format!("First.\n\n{html}\n"));
        assert!(old.toggle_html_details(&at, 0, false));

        let mut new = Document::open(&format!("New.\n\nFirst.\n\n{html}\n"));
        let there = moves(0, &old, &new);
        new.adopt_html_details(&mut old, &there);
        assert!(new.html_details_is_open(&below, 0, false) && !new.html_details_is_open(&at, 0, false));

        let mut without = Document::open("New.\n\nFirst.\n");
        let gone = moves(0, &new, &without);
        without.adopt_html_details(&mut new, &gone);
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
        doc.blocks.insert(1, Entry { block: dup.clone(), origin: None });
        doc.blocks.insert(2, Entry { block: dup.clone(), origin: None });
        doc.blocks.insert(3, Entry { block: dup, origin: None });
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
    fn block_moves_handles_swap_duplicate_nested_raw_wrap_and_open_raw_block() {
        use crate::edit::Step;

        // 1. Swap of two code blocks across whole-document replacement.
        let old = Document::open("```rust\nfn a() {}\n```\n\n```python\ndef b(): pass\n```\n");
        let new = Document::open("```python\ndef b(): pass\n```\n\n```rust\nfn a() {}\n```\n");
        let m = moves(0, &old, &new);
        assert_eq!((m.block(0), m.block(1)), (Some(1), Some(0)));

        // 2. Copy put in before its original within the same document: origins distinguish them.
        let mut same = Document::open("Alpha\n\nBeta\n");
        let copy = same.blocks[1].block.clone();
        let old = vec![BlockSnapshot::Origin(0), BlockSnapshot::Origin(1)];
        same.blocks.insert(0, Entry { block: copy, origin: None });
        let (m, _) = BlockMoves::for_edit(&same, 0, &old, &same.blocks);
        assert_eq!((m.block(0), m.block(1)), (Some(1), Some(2)));

        // A copy immediately before its original must not take its place.
        same.blocks.swap(0, 1);
        let (m, _) = BlockMoves::for_edit(&same, 0, &old, &same.blocks);
        assert_eq!((m.block(0), m.block(1)), (Some(0), Some(2)));

        // 3. Text and a fold put in before an opened fold in the same HTML block.
        let mut old_html = Document::open("<div>\n<details><summary>Keep</summary><p>body</p></details>\n</div>\n");
        assert!(old_html.toggle_html_details(&TextPath::top(0), 0, false));
        let new_html = Document::open(
            "<div>\n<p>Added text</p>\n<details><summary>New</summary><p>x</p></details>\n<details><summary>Keep</summary><p>body</p></details>\n</div>\n",
        );
        let m = moves(0, &old_html, &new_html);
        let mut moved = new_html;
        moved.adopt_html_details(&mut old_html, &m);
        assert!(!moved.html_details_is_open(&TextPath::top(0), 0, false));
        assert!(moved.html_details_is_open(&TextPath::top(0), 1, false));

        // 4. Paragraph put in before opened code inside a list item.
        let old_list = Document::open("- ```\n  let x = 1;\n  ```\n");
        let new_list = Document::open("- Intro\n\n  ```\n  let x = 1;\n  ```\n");
        let m = moves(0, &old_list, &new_list);
        let code_path = TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
        assert_eq!(m.path(&code_path), Some(TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None }));

        // 5. Block wrapped into a fold: old top-level path maps to None; sibling keeps its path.
        let old_wrap = Document::open("Target.\n\nSibling.\n");
        let new_wrap = Document::open("<details>\n<summary>Fold</summary>\n\nTarget.\n\n</details>\n\nSibling.\n");
        let m = moves(0, &old_wrap, &new_wrap);
        assert_eq!(m.path(&TextPath::top(0)), None);
        assert_eq!(m.path(&TextPath::top(1)), Some(TextPath::top(1)));

        // 6. open_raw_block follows its block, closes when replaced by another kind or gone.
        let mut open_doc = Document::open("<div>raw</div>\n\nTail.\n");
        open_doc.set_open_raw_block(Some(TextPath::top(0)));
        let inserted = Document::open("Head.\n\n<div>raw</div>\n\nTail.\n");
        let m_ins = moves(0, &open_doc, &inserted);
        let mut next = inserted;
        next.adopt_html_details(&mut open_doc, &m_ins);
        assert_eq!(next.open_raw_block(), Some(&TextPath::top(1)));

        let replaced = Document::open("Head.\n\nParagraph now.\n\nTail.\n");
        let m_rep = moves(0, &next, &replaced);
        let mut after_rep = replaced;
        after_rep.adopt_html_details(&mut next, &m_rep);
        assert_eq!(after_rep.open_raw_block(), None);

        let mut gone_src = Document::open("<div>raw</div>\n\nTail.\n");
        gone_src.set_open_raw_block(Some(TextPath::top(0)));
        let gone_dst = Document::open("Tail.\n");
        let m_gone = moves(0, &gone_src, &gone_dst);
        let mut after_gone = gone_dst;
        after_gone.adopt_html_details(&mut gone_src, &m_gone);
        assert_eq!(after_gone.open_raw_block(), None);
    }
}
