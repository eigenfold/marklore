//! A card can change the note during capture. Resolve the press on the
//! painted page and translate its places once, including the places a drag
//! can reach before the next paint. Never look for matching words elsewhere.

use std::collections::HashMap;
use super::{ATOM, Block, Caret, Editor, Pixels, Point, Rc, TextPath, caret_path_kept_with, point, px};
use crate::mathpop::PopTarget;
use crate::quoteedit::{CodeClip, DragTarget, PointerTarget};

#[derive(Clone)]
pub(super) struct TextHit {
    pub(super) caret: Caret,
    pub(super) upstream: bool,
    pub(super) formula: Option<usize>,
    local: Option<Point<Pixels>>,
}

impl TextHit {
    pub(super) fn at(ed: &Editor, path: &TextPath, pos: Point<Pixels>) -> Option<Self> {
        let (bounds, lay) = ed.painted.get(path)?;
        let local = pos - bounds.origin;
        let (at, upstream, formula) = if bounds.contains(&pos) {
            let (at, upstream) = lay.hit_for(local);
            (at, upstream, lay.formula_at(local).or_else(|| lay.footnote_ref_at(local)))
        } else {
            // Padding takes the nearest character, never an inline control.
            let y = local.y.max(px(0.0)).min((bounds.size.height - px(1.0)).max(px(0.0)));
            (lay.index_for(point(local.x, y)), false, None)
        };
        Some(Self {
            caret: Caret { path: path.clone(), at }, upstream, formula,
            local: bounds.contains(&pos).then_some(local),
        })
    }
}

pub(crate) struct PaintedPress {
    text: Option<TextHit>,
    atom: Option<TextPath>,
    edit: Option<PopTarget>,
    len: usize,
    painted: HashMap<TextPath, (marklore_core::BlockId, Option<Rc<crate::textblock::BlockLayout>>, Option<CodeClip>)>,
    leaves: Vec<TextPath>,
}

// Count actual leaves in the edited container, not caret stops. A raw
// HTML slot or a cell travels with its leaf, keeping the rest of its path.
fn leaves(ed: &Editor, block: usize) -> Vec<TextPath> {
    let mut paths = Vec::new();
    if let Some(entry) = ed.doc.blocks.get(block) {
        let _ = marklore_core::slug::walk_block(&entry.block, block, |p, b, _| {
            if !matches!(b, Block::Quote(_) | Block::List { .. } | Block::Details { .. } | Block::Columns(_)) {
                paths.push(p.clone());
            }
            None::<()>
        });
    }
    paths
}

struct Place {
    path: TextPath,
    offset: usize,
    inline: Option<(usize, usize)>,
    clip: Option<CodeClip>,
}

impl Place {
    fn byte(&self, at: usize) -> usize {
        self.offset + self.inline.map_or(at, |(start, len)| {
            marklore_core::formula::map_offset(at, &[(start..start + ATOM.len_utf8(), len)])
        })
    }
}

pub(crate) struct CardHit {
    pub(super) revision: u64,
    pub(super) unchanged: bool,
    pub(crate) original: Option<TextPath>,
    pub(super) text: Option<TextHit>,
    pub(super) local: Option<Point<Pixels>>,
    pub(super) atom: Option<(TextPath, TextPath)>,
    pub(super) accepted: bool,
    pub(super) repeat: bool,
    // Only until a new page has been painted.
    places: Option<HashMap<TextPath, Place>>,
}

impl CardHit {
    pub(crate) fn next_click(&mut self, rev: u64) -> bool {
        self.repeat = self.accepted;
        if self.repeat && self.revision != rev {
            // An intervening edit predates this press's splice. Consume the
            // double click with no target, just like a failed translation.
            self.revision = rev;
            self.unchanged = false;
            self.original = None;
            self.text = None;
            self.local = None;
            self.atom = None;
            self.redrawn();
        }
        self.repeat
    }

    pub(crate) fn redrawn(&mut self) {
        self.places = None;
    }

    pub(crate) fn text_point(&self, path: &TextPath) -> Option<Point<Pixels>> {
        self.local.filter(|_| self.original.as_ref() == Some(path))
    }

    pub(crate) fn live_path(&self, path: &TextPath) -> Option<&TextPath> {
        Some(&self.places.as_ref()?.get(path)?.path)
    }

    pub(crate) fn code_clip(&self, path: &TextPath) -> Option<CodeClip> {
        self.places.as_ref()?.get(path)?.clip
    }

    pub(crate) fn dragging(&self) -> bool {
        self.places.is_some()
    }

    pub(crate) fn drag_target(&self, mut target: DragTarget) -> Option<DragTarget> {
        use PointerTarget::{AfterAtom, Atom, BeforeAtom, Text};
        let places = self.places.as_ref()?;
        match &mut target {
            DragTarget::Place(Text(c, _)) => {
                let place = places.get(&c.path)?;
                c.at = place.byte(c.at);
                c.path = place.path.clone();
            }
            DragTarget::Cells(p) | DragTarget::Place(Atom(p) | BeforeAtom(p) | AfterAtom(p)) => {
                *p = places.get(p)?.path.clone();
            }
        }
        Some(target)
    }
}

impl PaintedPress {
    pub(super) fn capture(ed: &mut Editor, pos: Point<Pixels>) -> Option<Self> {
        if (ed.math_pop.is_none() && ed.prop_card.editing.is_none()) || !ed.drawn_layout_valid() {
            return None;
        }
        ed.sync_cached_hit_positions();
        let math = ed.math_edit.hits.borrow();
        let atoms = ed.math_edit.atom_hits.borrow();
        let atom = math.iter().chain(atoms.iter()).find(|(_, b)| b.contains(&pos)).map(|(p, _)| p.clone());
        let path = ed.painted_for(pos).find(|(_, (b, _))| b.contains(&pos)).map(|(p, _)| p.clone())
            .or_else(|| ed.table_hits.cell_at(pos).map(|(p, r, c)| TextPath { cell: Some((r, c)), ..p }))
            .or_else(|| ed.code_body_at(pos))
            .or_else(|| atom.clone());
        let text = path.and_then(|p| TextHit::at(ed, &p, pos));
        let edit = ed.math_pop.as_ref().map(|pop| pop.target.clone());
        let leaves = match &edit {
            Some(PopTarget::Display(p)) if !p.steps.is_empty() => leaves(ed, p.block),
            _ => Vec::new(),
        };
        let painted = math.iter().chain(atoms.iter()).map(|(p, _)| (p, None))
            .chain(ed.painted.iter().map(|(p, (_, lay))| (p, Some(lay.clone()))))
            .filter_map(|(p, lay)| Some((p.clone(), (ed.doc.blocks.get(p.block)?.id, lay, ed.code_clip(p)))))
            .collect();
        Some(Self { text, atom, edit, len: ed.doc.blocks.len(), painted, leaves })
    }

    pub(crate) fn after_commit(mut self, ed: &mut Editor) -> Option<CardHit> {
        let change = ed.modes.press_change.as_ref()?;
        let unchanged = ed.modes.press_arrival_rev == Some(ed.doc_rev());
        // The first click opened this card. Its accepted hit is already in
        // pre-commit coordinates, even when the next paint moved the text.
        let repeat = if let Some(mut first) = ed.modes.card_hit.take().filter(|hit| hit.repeat) {
            if unchanged {
                first.unchanged = true;
                return Some(first);
            }
            self.text = first.text;
            self.atom = None;
            true
        } else {
            false
        };
        let display = match &self.edit {
            Some(PopTarget::Display(p)) => Some(p),
            _ => None,
        };
        let mut nested = HashMap::new();
        if let Some(p) = display.filter(|p| change.contains(&p.block) && !self.leaves.is_empty()) {
            let live = leaves(ed, p.block);
            for (i, old) in self.leaves.iter().enumerate() {
                let index = if old > p { live.len().checked_sub(self.leaves.len() - i) } else { Some(i) };
                if let Some(new) = index.and_then(|i| live.get(i)) {
                    nested.insert(old.clone(), new.clone());
                }
            }
        }
        let translate = |old: &TextPath| -> Option<Place> {
            let (id, layout, clip) = self.painted.get(old)?;
            let mut path = old.clone();
            let mut offset = 0;
            let mut inline = None;
            if !unchanged && change.contains(&old.block) {
                // A single splice. Anchor each side to its own end even
                // when both sides now share the same restored paragraph.
                if display.is_none_or(|p| old.block > p.block) {
                    path.block = ed.doc.blocks.len().checked_sub(self.len - old.block)?;
                }
                if display.is_some_and(|p| old.block == p.block && !p.steps.is_empty()) {
                    let raw = marklore_core::Document::split_raw_html_path(old);
                    let leaf = TextPath { cell: None, ..old.clone() };
                    path = if let Some(mapped) = nested.get(&leaf) {
                        TextPath { cell: old.cell, ..mapped.clone() }
                    } else {
                        let (outer, slot) = raw?;
                        marklore_core::Document::raw_html_path(nested.get(&outer)?, slot)
                    };
                }
                if ed.doc.blocks.get(path.block)?.id != *id
                    && !(display.is_some() && path == ed.caret.path && layout.is_some())
                {
                    return None;
                }
                if display == Some(old) {
                    return None;
                }
            }
            if !unchanged && let Some(layout) = layout {
                let text = &layout.flat.text;
                let affected = display.is_some() && path == ed.caret.path && change.contains(&old.block)
                    || self.edit.as_ref().is_some_and(|edit| edit.path() == old)
                    || ed.doc.frontmatter_card_slot(&path).is_some();
                if affected {
                    let live = ed.flat_cached(&path)?;
                    if live.text != *text {
                        match &self.edit {
                            Some(PopTarget::Inline { path: edited, at }) if old == edited => {
                                let end = *at + ATOM.len_utf8();
                                let replacement = live.text.strip_prefix(text.get(..*at)?)?.strip_suffix(text.get(end..)?)?;
                                if self.text.as_ref().is_some_and(|t| t.caret.path == *old && t.formula == Some(*at))
                                    && !replacement.starts_with(ATOM)
                                {
                                    return None;
                                }
                                inline = Some((*at, replacement.len()));
                            }
                            Some(PopTarget::Display(p)) if path == ed.caret.path && old != p => {
                                if old > p {
                                    offset = live.text.strip_suffix(text.as_str())?.len();
                                } else {
                                    live.text.strip_prefix(text.as_str())?;
                                }
                            }
                            _ => return None,
                        }
                    }
                } else if !change.contains(&old.block) && self.text.as_ref().is_some_and(|t| t.caret.path == *old)
                    && !caret_path_kept_with(Some(change), old, text, |p| ed.flat_cached(p))
                {
                    return None;
                }
            }
            Some(Place { path, offset, inline, clip: *clip })
        };
        let places: HashMap<_, _> = self.painted.keys()
            .filter_map(|p| Some((p.clone(), translate(p)?))).collect();
        let local = self.text.as_ref().and_then(|t| t.local);
        let original = self.text.as_ref().map(|hit| hit.caret.path.clone());
        let text = self.text.and_then(|mut hit| {
            let place = places.get(&hit.caret.path)?;
            hit.caret = Caret { path: place.path.clone(), at: place.byte(hit.caret.at) };
            hit.formula = hit.formula.map(|at| place.byte(at));
            Some(hit)
        });
        let atom = self.atom.and_then(|p| places.get(&p).map(|place| (p, place.path.clone())));
        Some(CardHit {
            revision: ed.doc_rev(), unchanged, original, text, local, atom,
            accepted: false, repeat, places: Some(places),
        })
    }
}
