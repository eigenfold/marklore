//! Carry just the text hit under a left press across its own card commit.
//! The rest of the old page (including links and controls) stays stale.

use super::{ATOM, Bounds, Caret, Editor, Pixels, Point, Rc, TextPath, caret_path_kept_with};
use crate::mathpop::PopTarget;
use crate::textblock::BlockLayout;

pub(crate) struct PaintedPress {
    path: TextPath,
    block: marklore_core::BlockId,
    bounds: Bounds<Pixels>,
    layout: Rc<BlockLayout>,
    pos: Point<Pixels>,
    inline: Option<usize>,
    // Within the edited container, count from the end unaffected by
    // removing a display formula. Equal neighbouring paragraphs are common.
    nested: Option<(bool, usize)>,
}

pub(crate) struct CardHit {
    painted: PaintedPress,
    revision: u64,
    pub(super) caret: Caret,
    pub(super) formula: Option<usize>,
}

impl CardHit {
    pub(super) fn painted_path(&self) -> &TextPath {
        &self.painted.path
    }

    pub(super) fn matches(&self, pos: Point<Pixels>, doc_rev: u64, source_pending: bool) -> bool {
        self.painted.pos == pos && self.revision == doc_rev && !source_pending
    }

    pub(super) fn press_bounds(
        &self,
        path: &TextPath,
        layout: &Rc<BlockLayout>,
    ) -> Option<Bounds<Pixels>> {
        (self.painted.path == *path && Rc::ptr_eq(layout, &self.painted.layout))
            .then_some(self.painted.bounds)
    }
}

impl PaintedPress {
    pub(super) fn capture(ed: &mut Editor, pos: Point<Pixels>) -> Option<Self> {
        if (ed.math_pop.is_none() && ed.prop_card.editing.is_none()) || !ed.drawn_layout_valid() {
            return None;
        }
        ed.sync_cached_hit_positions();
        let (path, (bounds, layout)) = ed.painted_for(pos).find(|(_, (b, _))| b.contains(&pos))?;
        let mut inline = None;
        let mut nested = None;
        match ed.math_pop.as_ref().map(|pop| &pop.target) {
            Some(PopTarget::Inline { path: edited, at }) if edited == path => inline = Some(*at),
            Some(PopTarget::Display(edited)) if edited.block == path.block => {
                let paths = ed.doc.places_in(path.block);
                let i = paths.iter().position(|p| p == path)?;
                nested = Some(if path > edited { (true, paths.len() - 1 - i) } else { (false, i) });
            }
            _ => {}
        }
        Some(Self {
            path: path.clone(),
            block: ed.doc.blocks.get(path.block)?.id,
            bounds: *bounds,
            layout: layout.clone(),
            pos,
            inline,
            nested,
        })
    }

    pub(crate) fn after_commit(self, ed: &Editor) -> Option<CardHit> {
        let change = ed.modes.press_change.as_ref()?;
        let text = &self.layout.flat.text;
        let local = self.pos - self.bounds.origin;
        let (mut at, _) = self.layout.hit_for(local);
        let mut formula = self.layout.formula_at(local).or_else(|| self.layout.footnote_ref_at(local));
        let mut path = self.path.clone();
        if !caret_path_kept_with(Some(change), &path, text, |p| ed.flat_cached(p)) {
            // Follow identity, never search the note for matching words.
            path.block = ed.doc.blocks.iter().position(|entry| entry.id == self.block)?;
            if let Some((from_end, i)) = self.nested {
                let paths = ed.doc.places_in(path.block);
                let index = if from_end { paths.len().checked_sub(i + 1)? } else { i };
                path = paths.get(index)?.clone();
            }
            let live = ed.flat_cached(&path)?;
            if live.text != *text {
                // An inline atom can disappear or become literal source.
                // Both sides of the replacement must still be the painted text.
                let start = self.inline?;
                let end = start + ATOM.len_utf8();
                let suffix = text.get(end..)?;
                let replacement = live.text.strip_prefix(text.get(..start)?)?.strip_suffix(suffix)?;
                if formula == Some(start) && !replacement.starts_with(ATOM) {
                    return None;
                }
                let change = [(start..end, replacement.len())];
                at = marklore_core::formula::map_offset(at, &change);
                formula = formula.map(|f| marklore_core::formula::map_offset(f, &change));
            }
        }
        Some(CardHit { painted: self, revision: ed.doc_rev(), caret: Caret { path, at }, formula })
    }
}
