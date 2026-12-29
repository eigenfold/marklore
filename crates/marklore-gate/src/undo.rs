//! Undo and redo of one note's edits (Ctrl+Z, Ctrl+Y), as ProseMirror's
//! `history` keeps them: the note before each step; an edit joins the step
//! before it when it comes within 500 ms and starts where that one ended
//! (`isAdjacentTo`), a composition being one step; redo steps last until the
//! note changes by another edit (an edit that changes nothing keeps them).

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::{Duration, Instant};

use marklore_core::cell::CellRect;
use marklore_core::doc::{BlockMoves, Document};
use marklore_core::edit::{Caret, TextPath};

/// One block in an undo snapshot, sharing untouched blocks from the opened
/// document's slots and `Arc`-sharing edited blocks so snapshots are O(N)
/// shallow copies instead of deep-cloning every block tree on each undo group.
#[derive(Clone)]
pub(crate) enum SavedBlock {
    Origin(usize),
    Owned(Arc<marklore_core::Entry>),
}

impl SavedBlock {
    fn from_entry(entry: &marklore_core::Entry, doc: &Document) -> Self {
        if let Some(ix) = entry.origin
            && doc.slot_node(ix).is_some_and(|b| *b == entry.block)
        {
            return Self::Origin(ix);
        }
        Self::Owned(Arc::new(entry.clone()))
    }

    pub(crate) fn to_entry(&self, doc: &Document) -> marklore_core::Entry {
        match self {
            Self::Origin(ix) => marklore_core::Entry {
                block: doc.slot_node(*ix).cloned().unwrap_or_else(marklore_core::Block::empty_paragraph),
                origin: Some(*ix),
            },
            Self::Owned(entry) => (**entry).clone(),
        }
    }

    fn block<'a>(&'a self, doc: &'a Document) -> Option<&'a marklore_core::Block> {
        match self {
            Self::Origin(ix) => doc.slot_node(*ix),
            Self::Owned(entry) => Some(&entry.block),
        }
    }

    pub(crate) fn same_ptr(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Origin(a), Self::Origin(b)) => a == b,
            (Self::Owned(a), Self::Owned(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub(crate) fn eq_entry(&self, entry: &marklore_core::Entry, doc: &Document) -> bool {
        match self {
            Self::Origin(ix) => entry.origin == Some(*ix) && doc.slot_node(*ix).is_some_and(|b| *b == entry.block),
            Self::Owned(e) => e.origin == entry.origin && e.block == entry.block,
        }
    }

    pub(crate) fn origin_of(&self) -> Option<usize> {
        match self {
            Self::Origin(ix) => Some(*ix),
            Self::Owned(e) => e.origin,
        }
    }

    pub(crate) fn make_owned_mut(&mut self, doc: &Document) -> &mut marklore_core::Entry {
        if let Self::Origin(ix) = *self {
            let entry = marklore_core::Entry {
                block: doc.slot_node(ix).cloned().unwrap_or_else(marklore_core::Block::empty_paragraph),
                origin: Some(ix),
            };
            *self = Self::Owned(Arc::new(entry));
        }
        match self {
            Self::Owned(arc) => Arc::make_mut(arc),
            Self::Origin(_) => unreachable!(),
        }
    }
}

/// The note at one point of its history.
pub(crate) struct Snapshot {
    pub(crate) blocks: Vec<SavedBlock>,
    pub(crate) caret: Caret,
    pub(crate) anchor: Option<Caret>,
    pub(crate) node_sel: Option<Option<TextPath>>,
    pub(crate) inline_source: Option<Caret>,
    pub(crate) block_gap: Option<(TextPath, bool)>,
    pub(crate) quote_gap: Option<(usize, bool)>,
    pub(crate) sel_edge: crate::quoteedit::SelEdge,
    /// The cells selected (`tablecell.rs`).
    pub(crate) cells: Option<CellRect>,
    pub(crate) raw_text: Option<String>,
    pub(crate) source_sel: Option<(usize, usize)>,
    pub(crate) index_line: Option<usize>,
    pub(crate) index_page_op: Option<crate::indexview::CreatedPageEffect>,
}

/// What an edit was (a composition groups only with typing).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Typing,
    Deleting,
    Other,
}

const DEPTH: usize = 200;
const GROUP: Duration = Duration::from_millis(500);
const SOURCE_GROUP: Duration = Duration::from_millis(1000);

#[derive(Clone, Copy)]
struct SourceGroup {
    kind: crate::sourcebuf::Kind,
    at: usize,
    new_len: usize,
    when: Instant,
}

pub(crate) struct UndoLog {
    pub(crate) past: Vec<Snapshot>,
    pub(crate) future: Vec<Snapshot>,
    /// The note revision the redo steps start from.
    future_rev: u64,
    at: Instant,
    /// Where the last edit of the open group left the caret (`None`: no group open).
    end: Option<Caret>,
    /// An edit of the open group is under way: `ended` records where it ends.
    pending: bool,
    source_group: Cell<Option<SourceGroup>>,
    /// Structural-sharing shadow of the live `Document::blocks` at `shadow_rev`.
    shadow: RefCell<(Option<u64>, Vec<SavedBlock>)>,
}

impl Default for UndoLog {
    fn default() -> Self {
        Self {
            past: Vec::new(),
            future: Vec::new(),
            future_rev: 0,
            at: Instant::now(),
            end: None,
            pending: false,
            source_group: Cell::new(None),
            shadow: RefCell::new((None, Vec::new())),
        }
    }
}

impl UndoLog {
    pub(crate) fn with_fresh_doc(doc: &Document, fresh: bool, doc_rev: u64) -> Self {
        let log = Self::default();
        log.init_shadow(doc, fresh, doc_rev);
        log
    }

    pub(crate) fn init_shadow(&self, doc: &Document, fresh: bool, doc_rev: u64) {
        let mut st = self.shadow.borrow_mut();
        if fresh && doc.slot_count() == doc.blocks.len() {
            st.1 = (0..doc.blocks.len()).map(SavedBlock::Origin).collect();
        } else {
            st.1 = doc.blocks.iter().map(|e| SavedBlock::from_entry(e, doc)).collect();
        }
        st.0 = Some(doc_rev);
    }

    /// Blocks `lo..old_hi` of the note became `lo..new_hi`. Gives where each block stands now.
    pub(crate) fn sync_span(&self, doc: &Document, lo: usize, old_hi: usize, new_hi: usize, doc_rev: u64) -> BlockMoves {
        let mut st = self.shadow.borrow_mut();
        let len_ok = lo <= old_hi
            && old_hi <= st.1.len()
            && new_hi >= lo
            && st.1.len() - (old_hi - lo) + (new_hi - lo) == doc.blocks.len()
            && new_hi <= doc.blocks.len();
        let new = doc.blocks.get(lo..new_hi).unwrap_or_default();
        if st.0.is_some() && len_ok {
            let old: Vec<_> = st.1[lo..old_hi]
                .iter()
                .map(|b| b.block(doc).map(|blk| (blk, b.origin_of())))
                .collect();
            let refs = doc.ref_defs_arc().clone();
            let moves = BlockMoves::between(lo, &old, new).with_ref_defs(refs.clone(), refs);
            st.1.splice(lo..old_hi, new.iter().map(|entry| SavedBlock::Owned(Arc::new(entry.clone()))));
            st.0 = Some(doc_rev);
            moves
        } else {
            st.0 = None;
            st.1.clear();
            BlockMoves::between(lo, &vec![None; old_hi.saturating_sub(lo)], new)
        }
    }

    pub(crate) fn sync_block(&self, doc: &Document, k: usize, doc_rev: u64) {
        let mut st = self.shadow.borrow_mut();
        if st.0.is_some() && st.1.len() == doc.blocks.len() && k < st.1.len() {
            st.1[k] = SavedBlock::Owned(Arc::new(doc.blocks[k].clone()));
            st.0 = Some(doc_rev);
        } else {
            st.0 = None;
            st.1.clear();
        }
    }

    pub(crate) fn follow_shadow_rev(&self, from: u64, to: u64) {
        let mut st = self.shadow.borrow_mut();
        if st.0 == Some(from) {
            st.0 = Some(to);
        }
    }

    pub(crate) fn shadow_len(&self) -> usize {
        self.shadow.borrow().1.len()
    }

    fn ensure_shadow<'a>(
        st: &'a mut (Option<u64>, Vec<SavedBlock>),
        doc: &Document,
        doc_rev: u64,
    ) -> &'a Vec<SavedBlock> {
        if st.0 != Some(doc_rev) || st.1.len() != doc.blocks.len() {
            st.1 = doc.blocks.iter().map(|e| SavedBlock::from_entry(e, doc)).collect();
            st.0 = Some(doc_rev);
        }
        &st.1
    }

    pub(crate) fn snapshot_blocks(&self, doc: &Document, doc_rev: u64) -> Vec<SavedBlock> {
        let mut st = self.shadow.borrow_mut();
        Self::ensure_shadow(&mut st, doc, doc_rev).clone()
    }

    /// Materializes `Origin` entries against `old_doc` before `self.doc` is replaced.
    #[cfg(test)]
    pub(crate) fn detach_origins(&mut self, old_doc: &Document) {
        for snap in self.past.iter_mut().chain(self.future.iter_mut()) {
            for sb in &mut snap.blocks {
                if let SavedBlock::Origin(ix) = *sb {
                    *sb = SavedBlock::Owned(Arc::new(SavedBlock::Origin(ix).to_entry(old_doc)));
                }
            }
        }
        let mut st = self.shadow.borrow_mut();
        st.0 = None;
        st.1.clear();
    }

    /// Materializes block snapshots into raw Markdown text against `old_doc`
    /// before `self.doc` is replaced (e.g. when syncing from Source mode).
    pub(crate) fn materialize_raw_text(&mut self, old_doc: &mut Document) {
        for snap in self.past.iter_mut().chain(self.future.iter_mut()) {
            if snap.raw_text.is_none() && !snap.blocks.is_empty() {
                old_doc.blocks = snap.blocks.iter().map(|sb| sb.to_entry(old_doc)).collect();
                snap.raw_text = Some(old_doc.save());
                snap.blocks.clear();
            }
        }
        let mut st = self.shadow.borrow_mut();
        st.0 = None;
        st.1.clear();
    }

    pub(crate) fn snapshot_text(&self, snap: &Snapshot, doc: &mut Document) -> String {
        if let Some(raw) = &snap.raw_text {
            return raw.clone();
        }
        let entries: Vec<marklore_core::Entry> = snap.blocks.iter().map(|sb| sb.to_entry(doc)).collect();
        let saved = std::mem::replace(&mut doc.blocks, entries);
        let text = doc.save();
        doc.blocks = saved;
        text
    }

    pub(crate) fn same_blocks(&self, saved: &[SavedBlock], doc: &Document, doc_rev: u64) -> bool {
        if saved.len() != doc.blocks.len() {
            return false;
        }
        let mut st = self.shadow.borrow_mut();
        let cur = Self::ensure_shadow(&mut st, doc, doc_rev);
        for (i, (s, c)) in saved.iter().zip(cur.iter()).enumerate() {
            if !s.same_ptr(c) && !s.eq_entry(&doc.blocks[i], doc) {
                return false;
            }
        }
        true
    }

    pub(crate) fn same_blocks_live(&self, saved: &[SavedBlock], doc: &Document) -> bool {
        saved.len() == doc.blocks.len()
            && saved
                .iter()
                .zip(doc.blocks.iter())
                .all(|(s, e)| s.eq_entry(e, doc))
    }

    pub(crate) fn first_diff_live(&self, saved: &[SavedBlock], doc: &Document) -> usize {
        saved
            .iter()
            .zip(doc.blocks.iter())
            .position(|(s, e)| !s.eq_entry(e, doc))
            .unwrap_or_else(|| saved.len().min(doc.blocks.len()))
    }

    /// Restores `doc.blocks` to `target`, materializing only the differing middle
    /// span and returning the exact half-open ranges `(lo, old_hi, new_hi)`.
    pub(crate) fn apply_restore(
        &self,
        doc: &mut Document,
        target: Vec<SavedBlock>,
        doc_rev: u64,
    ) -> (usize, usize, usize) {
        self.apply_restore_inner(doc, target, doc_rev, true)
    }

    /// Variant for callers rolling back an in-place mutation made after `doc_rev`
    /// where `shadow` still holds pre-mutation entries.
    pub(crate) fn apply_restore_live(
        &self,
        doc: &mut Document,
        target: Vec<SavedBlock>,
        doc_rev: u64,
    ) -> (usize, usize, usize) {
        self.apply_restore_inner(doc, target, doc_rev, false)
    }

    fn apply_restore_inner(
        &self,
        doc: &mut Document,
        target: Vec<SavedBlock>,
        doc_rev: u64,
        trust_shadow: bool,
    ) -> (usize, usize, usize) {
        let old_len = doc.blocks.len();
        let st = self.shadow.borrow();
        let cur_len_ok = trust_shadow && st.0 == Some(doc_rev) && st.1.len() == old_len;
        let lo = if cur_len_ok {
            st.1.iter()
                .zip(target.iter())
                .enumerate()
                .take_while(|(i, (c, t))| c.same_ptr(t) || t.eq_entry(&doc.blocks[*i], doc))
                .count()
        } else {
            doc.blocks
                .iter()
                .zip(target.iter())
                .take_while(|(e, t)| t.eq_entry(e, doc))
                .count()
        };
        let room = old_len.min(target.len()) - lo;
        let tail = if cur_len_ok {
            (0..room)
                .take_while(|&k| {
                    let oi = old_len - 1 - k;
                    let ti = target.len() - 1 - k;
                    st.1[oi].same_ptr(&target[ti]) || target[ti].eq_entry(&doc.blocks[oi], doc)
                })
                .count()
        } else {
            (0..room)
                .take_while(|&k| {
                    let oi = old_len - 1 - k;
                    let ti = target.len() - 1 - k;
                    target[ti].eq_entry(&doc.blocks[oi], doc)
                })
                .count()
        };
        let old_hi = old_len - tail;
        let new_hi = target.len() - tail;
        let replacement: Vec<marklore_core::Entry> = target[lo..new_hi]
            .iter()
            .map(|sb| sb.to_entry(doc))
            .collect();
        doc.blocks.splice(lo..old_hi, replacement);
        (lo, old_hi, new_hi)
    }

    /// Before an edit of `kind` at `caret`: whether it joins the open step
    /// (else the caller records the note as a new one).
    pub(crate) fn join(&mut self, kind: Kind, caret: &Caret, composing: bool) -> bool {
        self.source_group.set(None);
        let joins = (composing && kind == Kind::Typing) || (self.end.as_ref() == Some(caret) && self.at.elapsed() < GROUP);
        self.at = Instant::now();
        self.pending = true;
        joins
    }

    /// Read-only fast path for Source typing/deleting: tries to extend the open
    /// Source undo group without mutating `UndoLog` via `&mut self`.
    pub(crate) fn try_join_source_read(
        &self,
        kind: crate::sourcebuf::Kind,
        at: usize,
        old_len: usize,
        new_len: usize,
        now: Instant,
    ) -> bool {
        use crate::sourcebuf::Kind as SKind;
        if !self.future.is_empty() || self.end.is_some() || self.pending {
            return false;
        }
        if let Some(mut g) = self.source_group.get()
            && now.duration_since(g.when) < SOURCE_GROUP
            && kind == g.kind
        {
            if kind == SKind::Typing && old_len == 0 && at == g.at + g.new_len {
                g.new_len += new_len;
                g.when = now;
                self.source_group.set(Some(g));
                return true;
            }
            if kind == SKind::Deleting && new_len == 0 && g.new_len == 0 {
                if at + old_len == g.at {
                    g.at = at;
                    g.when = now;
                    self.source_group.set(Some(g));
                    return true;
                }
                if at == g.at {
                    g.when = now;
                    self.source_group.set(Some(g));
                    return true;
                }
            }
        }
        false
    }

    /// Before a Source edit at `at` replacing `old_len` bytes with `new_len`:
    /// whether it joins the open Source step (else the caller pushes a snapshot).
    pub(crate) fn join_source(
        &mut self,
        kind: crate::sourcebuf::Kind,
        at: usize,
        old_len: usize,
        new_len: usize,
        now: Instant,
    ) -> bool {
        use crate::sourcebuf::Kind as SKind;
        self.future.clear();
        self.end = None;
        self.pending = false;
        if self.try_join_source_read(kind, at, old_len, new_len, now) {
            return true;
        }
        self.source_group.set(match kind {
            SKind::Typing | SKind::Deleting => Some(SourceGroup { kind, at, new_len, when: now }),
            SKind::Other => None,
        });
        false
    }

    pub(crate) fn close_source_group(&mut self) {
        self.source_group.set(None);
    }

    /// After an edit: where the caret is, for the next one to join.
    pub(crate) fn ended(&mut self, caret: &Caret) {
        if std::mem::take(&mut self.pending) {
            self.end = Some(caret.clone());
        }
    }

    /// The next edit starts a step of its own.
    pub(crate) fn close(&mut self) {
        self.end = None;
        self.pending = false;
        self.source_group.set(None);
    }

    /// The last edit ended in `path` just now (a display formula's source).
    pub(crate) fn recent_in(&self, path: &TextPath) -> bool {
        self.end.as_ref().is_some_and(|c| c.path == *path) && self.at.elapsed() < GROUP
    }

    pub(crate) fn push(&mut self, snap: Snapshot) {
        self.past.push(snap);
        if self.past.len() > DEPTH {
            self.past.remove(0);
        }
    }

    /// A step of its own.
    pub(crate) fn isolated(&mut self, snap: Snapshot) {
        self.close();
        self.at = Instant::now();
        self.push(snap);
    }

    /// The redo steps, dropped first if the note changed since they were made.
    pub(crate) fn redo_steps(&mut self, rev: u64) -> &mut Vec<Snapshot> {
        if self.future_rev != rev {
            self.future.clear();
        }
        &mut self.future
    }

    /// After undo or redo put the note at `rev`: the redo steps hold for it.
    pub(crate) fn moved_to(&mut self, rev: u64) {
        self.future_rev = rev;
        self.close();
    }

    /// Keeps redo valid across a non-edit revision bump (e.g. save-time timestamp).
    pub(crate) fn follow_rev(&mut self, from: u64, to: u64) {
        if self.future_rev == from {
            self.future_rev = to;
        }
    }

    pub(crate) fn can_redo(&self, rev: u64) -> bool {
        self.future_rev == rev && !self.future.is_empty()
    }

    pub(crate) fn update_frontmatter_snapshots(&mut self, doc: &Document, old_fm: &str, new_fm: &str) {
        use marklore_core::model::{Block, RawKind};
        for snap in self.past.iter_mut().chain(self.future.iter_mut()) {
            let Some(sb) = snap.blocks.first_mut() else { continue };
            let matches_old = match sb {
                SavedBlock::Origin(ix) => matches!(
                    doc.slot_node(*ix),
                    Some(Block::Raw { source, kind: RawKind::FrontMatter }) if source == old_fm
                ),
                SavedBlock::Owned(e) => matches!(
                    &e.block,
                    Block::Raw { source, kind: RawKind::FrontMatter } if source == old_fm
                ),
            };
            if matches_old {
                let entry = sb.make_owned_mut(doc);
                if let Block::Raw { source, .. } = &mut entry.block {
                    *source = new_fm.to_string();
                }
            }
        }
    }

    /// Drops the last steps at which the front matter was already emptied and
    /// everything below it as in `doc`: they lead back only to a card without
    /// properties.
    pub(crate) fn drop_emptied_frontmatter_steps(&mut self, doc: &Document) {
        use marklore_core::model::{Block, RawKind};
        let emptied = |b: &SavedBlock| {
            matches!(b, SavedBlock::Owned(e) if matches!(
                &e.block,
                Block::Raw { source, kind: RawKind::FrontMatter }
                    if marklore_core::properties::frontmatter_is_blank(source)
            ))
        };
        while self.past.last().is_some_and(|s| {
            s.raw_text.is_none()
                && s.blocks.len() == doc.blocks.len()
                && s.blocks.first().is_some_and(emptied)
                && s.blocks.iter().zip(&doc.blocks).skip(1).all(|(b, e)| b.eq_entry(e, doc))
        }) {
            self.past.pop();
        }
    }

    /// The note stopped being the index page its steps were made in: undo and
    /// redo travel its text, but no longer recycle or restore pages created from it.
    pub(crate) fn forget_index_effects(&mut self) {
        for snap in self.past.iter_mut().chain(self.future.iter_mut()) {
            snap.index_line = None;
            snap.index_page_op = None;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.past.clear();
        self.future.clear();
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(block: usize, at: usize) -> Caret {
        Caret { path: TextPath::top(block), at }
    }

    #[test]
    fn an_edit_joins_only_where_the_last_one_ended() {
        // Review item 10: typing at the start, then at the end, is two steps.
        let mut log = UndoLog::default();
        assert!(!log.join(Kind::Typing, &at(0, 0), false));
        log.ended(&at(0, 1));
        assert!(log.join(Kind::Typing, &at(0, 1), false));
        log.ended(&at(0, 2));
        assert!(!log.join(Kind::Typing, &at(0, 7), false));
        log.close();
        assert!(!log.join(Kind::Typing, &at(0, 7), false));
    }

    #[test]
    fn redo_steps_last_until_the_note_changes() {
        // Review item 10: an edit that changes nothing keeps them.
        let mut log = UndoLog::default();
        log.future.push(Snapshot {
            blocks: Vec::new(),
            caret: at(0, 0),
            anchor: None,
            node_sel: Some(Some(TextPath::top(2))),
            inline_source: None,
            block_gap: None,
            quote_gap: None,
            sel_edge: Default::default(),
            cells: None,
            raw_text: None,
            source_sel: None,
            index_line: None,
            index_page_op: None,
        });
        log.moved_to(3);
        assert!(log.can_redo(3));
        assert_eq!(log.redo_steps(3).len(), 1);
        assert_eq!(log.redo_steps(3)[0].node_sel, Some(Some(TextPath::top(2))));
        log.follow_rev(3, 4);
        assert!(log.can_redo(4));
        assert!(!log.can_redo(5));
        assert!(log.redo_steps(5).is_empty());
    }

    #[test]
    fn structural_snapshots_share_untouched_blocks_and_restore_roundtrip() {
        let src = "# Title\n\nFirst para.\n\nSecond para.\n\nThird para.\n";
        let mut doc = Document::open(src);
        let log = UndoLog::with_fresh_doc(&doc, true, 1);
        let snap0 = log.snapshot_blocks(&doc, 1);
        assert!(matches!(snap0[0], SavedBlock::Origin(0)));
        assert!(log.same_blocks(&snap0, &doc, 1));

        // Edit block 1 (single-block edit).
        doc.insert_text(&at(1, 5), " edited");
        log.sync_span(&doc, 1, 2, 2, 2);
        assert!(!log.same_blocks(&snap0, &doc, 2));
        let snap1 = log.snapshot_blocks(&doc, 2);
        assert!(matches!(snap1[0], SavedBlock::Origin(0)));
        assert!(matches!(snap1[1], SavedBlock::Owned(_)));
        assert!(matches!(snap1[2], SavedBlock::Origin(2)));

        // Split block 2 (simulating Enter / multi-block paste).
        doc.blocks.splice(2..3, [
            marklore_core::Entry { block: marklore_core::Block::empty_paragraph(), origin: None },
            marklore_core::Entry { block: marklore_core::Block::empty_paragraph(), origin: None },
        ]);
        log.sync_span(&doc, 2, 3, 4, 3);
        assert_eq!(log.snapshot_blocks(&doc, 3).len(), doc.blocks.len());

        // Restore back to snap0 and verify byte-for-byte save.
        let (lo, old_hi, new_hi) = log.apply_restore(&mut doc, snap0, 3);
        assert_eq!(lo, 1);
        assert_eq!(old_hi, 4);
        assert_eq!(new_hi, 3);
        assert_eq!(doc.save(), src);

        // Out-of-sync fallback rebuilds safely when doc_rev doesn't match shadow.
        doc.insert_text(&at(3, 0), "X");
        let pre_mut = log.snapshot_blocks(&doc, 99);
        assert_eq!(pre_mut.len(), doc.blocks.len());
        assert!(log.same_blocks_live(&pre_mut, &doc));
        doc.insert_text(&at(3, 0), "Y");
        assert!(!log.same_blocks_live(&pre_mut, &doc));
        assert_eq!(log.first_diff_live(&pre_mut, &doc), 3);
        let (rlo, _, _) = log.apply_restore_live(&mut doc, pre_mut, 99);
        assert_eq!(rlo, 3);
        assert!(log.same_blocks_live(&log.snapshot_blocks(&doc, 99), &doc));
    }

    #[test]
    fn detach_origins_survives_document_replacement() {
        let src1 = "Old A.\n\nOld B.\n";
        let doc1 = Document::open(src1);
        let mut log = UndoLog::with_fresh_doc(&doc1, true, 1);
        log.push(Snapshot {
            blocks: log.snapshot_blocks(&doc1, 1),
            caret: at(0, 0),
            anchor: None,
            inline_source: None,
            block_gap: None,
            quote_gap: None,
            sel_edge: Default::default(),
            cells: None,
            raw_text: None,
            source_sel: None,
            index_line: None,
            index_page_op: None,
            node_sel: None,
        });
        log.detach_origins(&doc1);
        let mut doc2 = Document::open("New only.\n");
        log.init_shadow(&doc2, true, 2);
        let saved = log.past.pop().unwrap().blocks;
        log.apply_restore(&mut doc2, saved, 2);
        assert_eq!(doc2.blocks.len(), 2);
        assert_eq!(doc2.blocks[0].origin, Some(0));
    }

    #[test]
    fn restore_distinguishes_equal_edited_formulas_by_origin() {
        let src = "A\n\n$$a$$\n\n$$\nb\n$$\n";
        let mut doc = Document::open(src);
        let log = UndoLog::with_fresh_doc(&doc, true, 1);
        doc.set_math_display_tex(&TextPath::top(1), "x");
        log.sync_block(&doc, 1, 2);
        doc.set_math_display_tex(&TextPath::top(2), "x");
        log.sync_block(&doc, 2, 3);
        let snap = log.snapshot_blocks(&doc, 3);

        doc.blocks.remove(1);
        log.sync_span(&doc, 1, 2, 1, 4);
        assert!(!log.same_blocks(&snap, &doc, 4));
        log.apply_restore(&mut doc, snap, 4);
        assert_eq!(doc.blocks[1].origin, Some(1));
        assert_eq!(doc.blocks[2].origin, Some(2));
        assert_eq!(doc.save(), "A\n\n$$x$$\n\n$$\nx\n$$\n");
    }

    #[test]
    fn source_edits_coalesce_and_materialize_across_doc_replacement() {
        use crate::sourcebuf::Kind as SKind;
        let t0 = Instant::now();
        let mut log = UndoLog::default();
        let doc1 = Document::open("# Title\n\nFirst\n\nSecond\n\nThird\n");
        log.init_shadow(&doc1, true, 1);
        log.push(Snapshot {
            blocks: log.snapshot_blocks(&doc1, 1),
            caret: at(1, 0),
            anchor: None,
            node_sel: None,
            inline_source: None,
            block_gap: None,
            quote_gap: None,
            sel_edge: Default::default(),
            cells: None,
            raw_text: None,
            source_sel: None,
            index_line: None,
            index_page_op: None,
        });
        log.future.push(Snapshot {
            blocks: Vec::new(),
            caret: at(0, 0),
            anchor: None,
            node_sel: None,
            inline_source: None,
            block_gap: None,
            quote_gap: None,
            sel_edge: Default::default(),
            cells: None,
            raw_text: Some("stale".into()),
            source_sel: None,
            index_line: None,
            index_page_op: None,
        });

        assert!(!log.join_source(SKind::Typing, 10, 0, 1, t0));
        assert!(log.future.is_empty());
        assert!(log.try_join_source_read(SKind::Typing, 11, 0, 1, t0 + Duration::from_millis(50)));
        assert!(log.join_source(SKind::Typing, 12, 0, 1, t0 + Duration::from_millis(100)));
        assert!(!log.try_join_source_read(SKind::Typing, 20, 0, 1, t0 + Duration::from_millis(120)));
        assert!(!log.join_source(SKind::Typing, 20, 0, 1, t0 + Duration::from_millis(150)));
        log.close_source_group();
        assert!(!log.try_join_source_read(SKind::Deleting, 15, 1, 0, t0 + Duration::from_millis(180)));
        assert!(!log.join_source(SKind::Deleting, 15, 1, 0, t0 + Duration::from_millis(200)));
        assert!(log.try_join_source_read(SKind::Deleting, 14, 1, 0, t0 + Duration::from_millis(250)));
        assert!(log.join_source(SKind::Deleting, 13, 1, 0, t0 + Duration::from_millis(300)));

        let mut old_doc = doc1;
        log.materialize_raw_text(&mut old_doc);
        assert_eq!(log.past[0].raw_text.as_deref(), Some("# Title\n\nFirst\n\nSecond\n\nThird\n"));
        assert!(log.past[0].blocks.is_empty());

        let mut short_doc = Document::open("Only\n");
        let saved = log.snapshot_text(&log.past[0], &mut short_doc);
        assert_eq!(saved, "# Title\n\nFirst\n\nSecond\n\nThird\n");
    }

    #[test]
    fn clear_drops_undo_redo_and_open_groups_on_reload() {
        let mut log = UndoLog::default();
        let t0 = Instant::now();
        assert!(!log.join(Kind::Typing, &at(0, 0), false));
        log.ended(&at(0, 1));
        assert!(!log.join_source(crate::sourcebuf::Kind::Typing, 0, 0, 1, t0));
        log.past.push(Snapshot {
            blocks: Vec::new(),
            caret: at(0, 0),
            anchor: None,
            node_sel: None,
            inline_source: None,
            block_gap: None,
            quote_gap: None,
            sel_edge: Default::default(),
            cells: None,
            raw_text: Some("pre-reload".into()),
            source_sel: None,
            index_line: None,
            index_page_op: None,
        });
        log.future.push(Snapshot {
            blocks: Vec::new(),
            caret: at(0, 1),
            anchor: None,
            node_sel: None,
            inline_source: None,
            block_gap: None,
            quote_gap: None,
            sel_edge: Default::default(),
            cells: None,
            raw_text: Some("redo".into()),
            source_sel: None,
            index_line: None,
            index_page_op: None,
        });
        log.moved_to(4);
        assert!(log.can_redo(4));

        log.clear();

        assert!(log.past.is_empty());
        assert!(log.future.is_empty());
        assert!(!log.can_redo(4));
        assert!(!log.join(Kind::Typing, &at(0, 1), false));
        assert!(!log.try_join_source_read(crate::sourcebuf::Kind::Typing, 1, 0, 1, t0 + Duration::from_millis(20)));
    }
}
