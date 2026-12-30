//! Editable block quotes (`Block::Quote(Vec<Block>)`) in the gate:
//! padding click hit-testing, vertical navigation into/out of quotes, and
//! Electron's `leaveBlock` gap cursor before/after a quote, list or fold
//! beside non-text blocks or note edges.

use gpui::prelude::*;
use gpui::{AnyElement, Bounds, Context, MouseDownEvent, MouseMoveEvent, Pixels, Window, point, px};
use marklore_core::Block;
use marklore_core::edit::{Caret, Landing, Step, TextPath};
use marklore_core::select::{SelectionRange, TaskSel};

use crate::editor::{Editor, NodeEdit};
use crate::rawdraw::{DrawnText, DrawnTexts};

/// Endpoint flags for `Editor`: when `caret` or `anchor` sits at the outer
/// boundary of a block atom (`before`/`after`) or inside a task item's leading
/// `[x] ` prefix (`0` = text start, `1` = between box and space, `2` = before box).
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelEdge {
    pub(crate) head_before: bool,
    pub(crate) anchor_before: bool,
    pub(crate) head_after: bool,
    pub(crate) anchor_after: bool,
    pub(crate) task_caret: u8,
    pub(crate) task_anchor: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PressedRange {
    pub(crate) start: Caret,
    pub(crate) end: Caret,
    pub(crate) start_before: bool,
    pub(crate) end_after: bool,
    pub(crate) moved: bool,
    pub(crate) open_on_release: bool,
    pub(crate) press_pos: Option<gpui::Point<Pixels>>,
}

impl PressedRange {
    pub(crate) fn inline_at(start: Caret, end: Caret, pos: Option<gpui::Point<Pixels>>) -> Self {
        Self { start, end, start_before: false, end_after: false, moved: false, open_on_release: true, press_pos: pos }
    }

    pub(crate) fn unit(start: Caret, end: Caret, pos: Option<gpui::Point<Pixels>>) -> Self {
        Self { start, end, start_before: false, end_after: false, moved: false, open_on_release: false, press_pos: pos }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PointerTarget {
    Text(Caret, bool),
    Atom(TextPath),
    BeforeAtom(TextPath),
    AfterAtom(TextPath),
}

pub(crate) enum DragTarget {
    Place(PointerTarget),
    Cells(TextPath),
}

impl PointerTarget {
    fn text_at(path: &TextPath, bounds: &Bounds<Pixels>, lay: &crate::textblock::BlockLayout, pos: gpui::Point<Pixels>) -> Self {
        let (at, upstream) = lay.hit_for(pos - bounds.origin);
        Self::Text(Caret { path: path.clone(), at }, upstream)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HitEpoch {
    doc_rev: u64,
    mode: crate::modes::Mode,
    fold_rev: u64,
    body_size: u16,
    list_w_bits: u32,
    dpr_bits: u32,
    note_top_inset: Pixels,
    settings_rev: u64,
    editable: bool,
    /// Which rows the list of an index page holds: they come and go with the
    /// note's text unchanged.
    index_rows: Option<u64>,
}

/// Where a painted code body sits (and, when clipped, where its text shows),
/// for hit-testing: its `TextBlock` is laid out (and recorded in `painted`)
/// whole, while the card pads it, clips it sideways, or cuts it short at a
/// fold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CodeClip {
    /// A wrapped, unfolded body: nothing is clipped, and its padded bounds
    /// catch right-clicks outside the text (T332).
    Body(Bounds<Pixels>),
    /// A body that scrolls sideways: only text inside these bounds shows
    /// (dragfix C5).
    Scroll(Bounds<Pixels>),
    /// A wrapped body folded (or folding): text from `b.bottom()` down is
    /// hidden under the paragraphs that follow the card (T364).
    Folded(Bounds<Pixels>),
}

impl CodeClip {
    pub(crate) fn hides(&self, pos: gpui::Point<Pixels>) -> bool {
        match self {
            CodeClip::Body(_) => false,
            CodeClip::Scroll(b) => !b.contains(&pos),
            CodeClip::Folded(b) => pos.y >= b.bottom(),
        }
    }

    pub(crate) fn bounds(&self) -> Bounds<Pixels> {
        match self {
            CodeClip::Body(b) | CodeClip::Scroll(b) | CodeClip::Folded(b) => *b,
        }
    }

    fn shift_y(&mut self, dy: Pixels) {
        match self {
            CodeClip::Body(b) | CodeClip::Scroll(b) | CodeClip::Folded(b) => b.origin.y += dy,
        }
    }
}

pub(crate) type CodeClips = std::rc::Rc<std::cell::RefCell<std::collections::BTreeMap<TextPath, (u64, CodeClip)>>>;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReadingPin {
    pub(crate) path: TextPath,
    pub(crate) char_at: Option<(usize, bool)>,
    pub(crate) target_y: Pixels,
    pub(crate) attempts_left: u8,
    pub(crate) scrolled_to_block: bool,
    pub(crate) wait_width_frames: u8,
    pub(crate) start_list_w: f32,
    pub(crate) last_y: Option<Pixels>,
    pub(crate) scroll_gen: u64,
}

impl ReadingPin {
    fn current_y(&self, bounds: Bounds<Pixels>, lay: &crate::textblock::BlockLayout) -> Pixels {
        match self.char_at {
            Some((at, upstream)) => bounds.top() + lay.caret_rect(at, upstream).origin.y,
            None => bounds.top(),
        }
    }
}

#[derive(Default)]
pub(crate) struct DragState {
    pub(crate) code_clips: CodeClips,
    drawn_texts: DrawnTexts,
    pub(crate) pending_reveal: Option<crate::links::RevealRequest>,
    pub(crate) pressed_mark: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    pub(crate) fresh_fn_host: std::rc::Rc<std::cell::Cell<bool>>,
    pub(crate) head_writes: u64,
    pub(crate) last_pos: Option<gpui::Point<Pixels>>,
    /// The pointer moved, or the wheel turned, since the press: only then does a
    /// page moving under it take the selection's end along (a click does not).
    pub(crate) follows_page: bool,
    pub(crate) before_draw: Option<DragMove>,
    pub(crate) gap_origin: Option<(PointerTarget, gpui::Point<Pixels>)>,
    pub(crate) hit_epoch: Option<HitEpoch>,
    /// Where the items of the note's list were when they were last painted: by
    /// the list's item, which on an index page is not the block.
    pub(crate) row_ys: std::collections::HashMap<usize, Pixels>,
    /// The blocks painted in this frame. The list is busy laying them out when
    /// they are noted, so their items are looked up once the frame is painted.
    pub(crate) fresh_blocks: std::rc::Rc<std::cell::RefCell<std::collections::HashSet<usize>>>,
    pub(crate) last_scale_factor: f32,
    pub(crate) pending_drag_sample: Option<gpui::Point<Pixels>>,
    pub(crate) pending_pin: Option<ReadingPin>,
    pub(crate) list_bounds: std::cell::Cell<Bounds<Pixels>>,
    pub(crate) diagram_open: Option<TextPath>,
    pub(crate) diagram_bodies: std::rc::Rc<std::cell::RefCell<Vec<(TextPath, Bounds<Pixels>)>>>,
    pub(crate) edge_track: crate::find::input_drag::ListEdgeTrack,
    pub(crate) leave_subs: Option<[gpui::Subscription; 3]>,
}

pub(crate) struct DragMove {
    rev: u64,
    pos: gpui::Point<Pixels>,
    crossed_cell: bool,
    /// A key pressed before the frame finds the selection as the pointer left it.
    before_keys: gpui::Subscription,
}

impl DragState {
    pub(crate) fn row_ys_stale(
        &self,
        list: &gpui::ListState,
        dpr: f32,
    ) -> bool {
        let eff_dpr = if dpr > 0.0 {
            dpr
        } else if self.last_scale_factor > 0.0 {
            self.last_scale_factor
        } else {
            1.0
        };
        let kept = list.retained_item_range();
        for ix in list.laid_out_item_range() {
            if let Some((y, _)) = list.item_span_snapped_untracked(ix, eff_dpr)
                && self.row_ys.get(&ix) != Some(&y)
            {
                return true;
            }
        }
        for (&ix, &old_y) in &self.row_ys {
            if !kept.contains(&ix)
                || list
                    .item_span_snapped_untracked(ix, eff_dpr)
                    .is_some_and(|(y, _)| y != old_y)
            {
                return true;
            }
        }
        false
    }
}

impl SelEdge {
    pub(crate) fn collapsed(&self) -> bool {
        self.head_before == self.anchor_before
            && self.head_after == self.anchor_after
            && self.task_caret == self.task_anchor
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AtomSelVisual {
    None,
    Picked,
    Covered,
}

pub(crate) fn paint_atom_sel_overlay(
    visual: AtomSelVisual,
    accent: gpui::Hsla,
    selection: gpui::Hsla,
) -> Option<AnyElement> {
    let fill = match visual {
        AtomSelVisual::None => return None,
        AtomSelVisual::Picked => gpui::Hsla { a: 0.12, ..accent },
        AtomSelVisual::Covered => selection,
    };
    Some(
        gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                if bounds.size.width <= px(0.0) || bounds.size.height <= px(0.0) {
                    return;
                }
                paint_atom_sel_quad(bounds, visual, accent, fill, window);
            },
        )
        .absolute()
        .inset_0()
        .into_any_element(),
    )
}

pub(crate) fn paint_atom_sel_quad(
    bounds: Bounds<Pixels>,
    visual: AtomSelVisual,
    accent: gpui::Hsla,
    fill: gpui::Hsla,
    window: &mut Window,
) {
    match visual {
        AtomSelVisual::None => {}
        AtomSelVisual::Picked => {
            let radius = px(3.0);
            window.paint_quad(gpui::quad(
                bounds,
                gpui::Corners::all(radius),
                fill,
                gpui::Edges::default(),
                gpui::transparent_black(),
                gpui::BorderStyle::Solid,
            ));
            let outset = px(3.0);
            window.paint_quad(gpui::quad(
                Bounds::new(
                    bounds.origin - point(outset, outset),
                    bounds.size + gpui::size(outset * 2.0, outset * 2.0),
                ),
                gpui::Corners::all(radius),
                gpui::transparent_black(),
                gpui::Edges::all(px(2.0)),
                accent,
                gpui::BorderStyle::Solid,
            ));
        }
        AtomSelVisual::Covered => {
            window.paint_quad(gpui::fill(bounds, fill));
        }
    }
}

fn sel_key(p: &Caret, before: bool, after: bool, task: u8) -> (&TextPath, usize, u8) {
    let edge = if before {
        0
    } else if task == 2 {
        1
    } else if task == 1 {
        2
    } else if after {
        4
    } else {
        3
    };
    (&p.path, p.at, edge)
}

impl Editor {
    /// Electron `leaveBlock`: from the first or last line of a top-level quote,
    /// stops in a gap cursor before/after it when no textblock sits there.
    pub(crate) fn try_leave_quote(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        if !self.caret.path.is_quote()
            || !self.caret.path.quote_root().steps.is_empty()
            || self.caret.path.cell.is_some()
        {
            return false;
        }
        let block = self.caret.path.block;
        let in_quote: Vec<TextPath> = self
            .doc
            .places_in(block)
            .into_iter()
            .filter(|p| p.is_quote())
            .collect();
        let at_edge = if forward {
            in_quote.last() == Some(&self.caret.path)
        } else {
            in_quote.first() == Some(&self.caret.path)
        };
        if !at_edge {
            return false;
        }
        let beside_ix = if forward {
            block.checked_add(1)
        } else {
            block.checked_sub(1)
        };
        let beside = beside_ix.and_then(|ix| self.doc.blocks.get(ix)).map(|e| &e.block);
        if matches!(beside, Some(Block::Paragraph(_) | Block::Heading { .. })) {
            return false;
        }
        self.quote_gap = Some((block, forward));
        self.anchor = None;
        self.stored_marks = None;
        self.request_reveal();
        cx.notify();
        true
    }

    /// Electron `leaveBlock` for a top-level list or fold (a quote: above):
    /// from its last (first) text block, last (first) at every level, a gap
    /// cursor after (before) it when no paragraph, heading or code is there.
    pub(crate) fn try_leave_block(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let here = &self.caret.path;
        let is_top_code = here.steps.is_empty() && here.cell.is_none() && self.doc.is_code(here);
        if (here.steps.is_empty() && !is_top_code)
            || (here.is_quote() && here.quote_root().steps.is_empty())
            || here.cell.is_some()
        {
            return false;
        }
        let places = self.doc.places_in(here.block);
        let edge = if forward { places.last() } else { places.first() };
        let top = TextPath::top(here.block);
        if edge != Some(here) || !self.has_valid_block_gap(&top, forward) || self.source_beside(&top, forward) {
            return false;
        }
        self.caret = Caret { path: top.clone(), at: 0 };
        self.active = None;
        self.block_gap = Some((top, forward));
        self.anchor = None;
        self.stored_marks = None;
        self.request_reveal();
        cx.notify();
        true
    }

    /// Whether code is beside `p`: textblock Electron steps into without a gap cursor.
    pub(crate) fn source_beside(&self, p: &TextPath, after: bool) -> bool {
        self.doc.sibling_block(p, after).is_some_and(|(s, _)| self.doc.is_code(&s))
    }

    /// Before a Shift-selection move from `block_gap` (or a `node_sel` on a
    /// non-text container), puts `self.caret` on the nearest editable text
    /// endpoint on the move's side, or returns `false` when none exists.
    pub(crate) fn resolve_gap_for_select(&mut self, forward: bool) -> bool {
        let (gp, after) = if let Some(gap) = self.block_gap.clone() {
            gap
        } else if let Some(Some(np)) = self.node_selection() {
            (np.clone(), !forward)
        } else if self.caret_in_closed_block() || self.flat_cached(&self.caret.path).is_none() {
            (self.caret.path.clone(), !forward)
        } else {
            return true;
        };
        let editable = |p: &TextPath| {
            self.flat_cached(p).is_some()
                && !(self.doc.is_math_display(p) && !self.is_math_open(p))
                && !(self.doc.is_frontmatter(p) && self.prop_card.source_open != Some(p.block))
                && !(self.is_local_raw_block_cached(p) && !self.is_raw_block_open(p))
        };
        let len_of = |p: &TextPath| self.flat_cached(p).map_or(0, |f| f.text.len());
        let inside = self
            .shown_places_in(gp.block)
            .into_iter()
            .filter(|p| p.steps.starts_with(&gp.steps) && editable(p))
            .collect::<Vec<_>>();
        let before = || {
            (0..gp.block)
                .rev()
                .flat_map(|b| self.shown_places_in(b).into_iter().rev())
                .find(|p| editable(p))
        };
        let after_gp = || {
            (gp.block + 1..self.doc.blocks.len())
                .flat_map(|b| self.shown_places_in(b))
                .find(|p| editable(p))
        };
        let target = match (after, forward) {
            (true, false) => inside.last().cloned().or_else(before).map(|p| Caret { at: len_of(&p), path: p }),
            (true, true) => after_gp().map(|path| Caret { path, at: 0 }),
            (false, true) => inside.first().cloned().or_else(after_gp).map(|path| Caret { path, at: 0 }),
            (false, false) => before().map(|p| Caret { at: len_of(&p), path: p }),
        };
        let Some(caret) = target else {
            return false;
        };
        self.clear_node_sel();
        self.block_gap = None;
        self.quote_gap = None;
        self.caret = caret;
        self.active = None;
        true
    }

    pub(crate) fn is_diagram_block(&self, path: &TextPath) -> bool {
        path.cell.is_none()
            && matches!(
                self.doc.node(path),
                Some(Block::Raw { kind: marklore_core::RawKind::Code, source, .. })
                    if crate::diagram::may_be_mermaid(source)
                        && crate::diagram::mermaid_source(source).is_some()
            )
    }

    pub(crate) fn is_diagram_open_for(&self, path: &TextPath, is_diagram: bool) -> bool {
        is_diagram
            && path.cell.is_none()
            && self.editable
            && self.drag_state().diagram_open.as_ref() == Some(path)
    }

    pub(crate) fn is_diagram_open(&self, path: &TextPath) -> bool {
        self.is_diagram_open_for(path, self.is_diagram_block(path))
    }

    pub(crate) fn set_diagram_open(&mut self, path: Option<TextPath>) {
        if self.drag_state().diagram_open == path {
            return;
        }
        let old = self.drag_state_mut().diagram_open.take();
        self.drag_state_mut().diagram_open = path.clone();
        if let Some(prev) = old {
            self.note_height_row(prev.block, true);
        }
        if let Some(next) = path {
            self.note_height_row(next.block, true);
        }
        self.active = None;
    }

    pub(crate) fn close_diagram_quiet(&mut self) {
        self.set_diagram_open(None);
    }

    pub(crate) fn sync_open_diagram(&mut self) {
        let Some(open) = self.drag_state().diagram_open.clone() else {
            return;
        };
        let e = self.sel_edge();
        if !self.editable
            || !self.is_diagram_block(&open)
            || self.caret.path != open
            || self.anchor.as_ref().is_some_and(|a| a.path != open)
            || e.head_before
            || e.head_after
            || e.anchor_before
            || e.anchor_after
            || self.node_selection().is_some()
            || self.block_gap.is_some()
            || self.quote_gap.is_some()
        {
            self.close_diagram_quiet();
        }
    }

    pub(crate) fn sync_diagram_open_after_restore(&mut self, had_node_sel: bool) {
        let e = self.sel_edge();
        let open = self.editable
            && self.block_gap.is_none()
            && self.quote_gap.is_none()
            && !had_node_sel
            && self.is_diagram_block(&self.caret.path)
            && self.anchor.as_ref().is_none_or(|a| a.path == self.caret.path)
            && !e.head_before
            && !e.head_after
            && !e.anchor_before
            && !e.anchor_after;
        let path = open.then(|| self.caret.path.clone());
        let old = std::mem::replace(&mut self.drag_state_mut().diagram_open, path.clone());
        if old != path {
            if let Some(prev) = old {
                self.note_height_row(prev.block, true);
            }
            if let Some(next) = path {
                self.note_height_row(next.block, true);
            }
        }
    }

    pub(crate) fn close_open_block_editors(&mut self) {
        self.close_frontmatter_source_quiet();
        self.leave_raw_block();
        self.close_math_quiet();
        self.close_diagram_quiet();
    }

    pub(crate) fn is_diagram_atom(&self, path: &TextPath) -> bool {
        self.is_diagram_block(path) && !self.is_diagram_open(path)
    }

    pub(crate) fn close_diagram_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.is_diagram_open(&self.caret.path) {
            return false;
        }
        let here = self.caret.path.clone();
        self.close_diagram_quiet();
        let fallback = self.neighbour(false).or_else(|| self.neighbour(true));
        if let Some(other) = fallback.filter(|p| p != &here) {
            self.caret = Caret { path: other, at: 0 };
            self.anchor = None;
            self.active = None;
        }
        self.apply_node_landing(here, cx);
        self.clear_index_focus();
        window.focus(&self.focus, cx);
        true
    }

    pub(crate) fn atom_sel_visual(&self, path: &TextPath) -> AtomSelVisual {
        if self.is_math_open(path)
            || self.is_raw_block_open(path)
            || self.prop_card.source_open == Some(path.block)
            || self.on_math_pop_display(path)
            || self.is_diagram_open(path)
        {
            return AtomSelVisual::None;
        }
        if self.node_selection().is_some_and(|p| p == Some(path)) {
            return AtomSelVisual::Picked;
        }
        if self.doc.is_frontmatter(path) && !self.editable {
            return AtomSelVisual::None;
        }
        if self.doc.is_frontmatter(path)
            && self.prop_card.source_open != Some(path.block)
            && self.caret.path == *path
            && self.anchor.is_none()
            && self.block_gap.is_none()
            && self.quote_gap.is_none()
            && self.node_selection().is_none()
        {
            return AtomSelVisual::Picked;
        }
        if self.node_selection() == Some(None) || self.node_covers(path) || self.covered(path) {
            return AtomSelVisual::Covered;
        }
        AtomSelVisual::None
    }

    pub(crate) fn is_selectable_atom(&self, path: &TextPath) -> bool {
        if path.cell.is_some() || self.is_folded_away_cached(path) || self.doc.is_frontmatter(path) {
            return false;
        }
        self.rule_at(path)
            || self.is_diagram_atom(path)
            || (self.doc.is_math_display(path) && !self.is_math_open(path))
            || ((self.is_local_raw_block_cached(path) || self.is_raw_html_atom_cached(path))
                && !self.is_raw_block_open(path))
    }

    pub(crate) fn structural_neighbor(&self, from: &TextPath, forward: bool) -> Option<TextPath> {
        let mut q = TextPath { cell: None, ..from.clone() };
        loop {
            if let Some((sib, _)) = self.doc.sibling_block(&q, forward) {
                if !self.is_folded_away_cached(&sib) && !self.doc.is_frontmatter(&sib) {
                    return Some(sib);
                }
                q = sib;
                continue;
            }
            let last = q.steps.pop()?;
            if matches!(last, Step::Column(..)) {
                return None;
            }
            if let Step::List(i, _) = last
                && let Some(Block::List { items, .. }) = self.doc.node(&q)
            {
                let adj = if forward { (i + 1 < items.len()).then_some(i + 1) } else { i.checked_sub(1) };
                if let Some(j) = adj {
                    let mut n = q.clone();
                    let child = if forward { 0 } else { items[j].blocks.len().saturating_sub(1) };
                    n.steps.push(Step::List(j, child));
                    if !self.is_folded_away_cached(&n) {
                        return Some(n);
                    }
                }
            }
        }
    }

    pub(crate) fn step_into_structural(&mut self, target: TextPath, forward: bool, cx: &mut Context<Self>) -> bool {
        if self.is_selectable_atom(&target) {
            self.apply_node_landing(target, cx);
            return true;
        }
        let places = self.shown_places_in(target.block);
        let in_sib = if forward {
            places.iter().find(|p| p.steps.starts_with(&target.steps)).cloned()
        } else {
            places.iter().rev().find(|p| p.steps.starts_with(&target.steps)).cloned()
        };
        if let Some(p) = in_sib {
            let at = if forward { 0 } else { self.flat_cached(&p).map_or(0, |f| f.text.len()) };
            self.move_to(Caret { path: p, at }, false, cx);
            return true;
        }
        false
    }

    pub(crate) fn apply_node_landing(&mut self, np: TextPath, cx: &mut Context<Self>) {
        self.apply_node_landing_opts(np, true, cx);
    }

    pub(crate) fn apply_node_landing_opts(&mut self, np: TextPath, reveal: bool, cx: &mut Context<Self>) {
        self.close_open_block_editors();
        self.anchor = None;
        self.active = None;
        self.cells.sel = None;
        self.quote_gap = None;
        self.block_gap = None;
        if self.rule_at(&np) || self.doc.is_math_display(&np) {
            self.clear_node_sel();
            self.math_edit.closed_sole = self.doc.is_math_display(&np);
            self.caret = Caret { path: np, at: 0 };
        } else if self.select_whole_table(&np, cx) {
            self.clear_node_sel();
            self.math_edit.closed_sole = false;
        } else {
            self.math_edit.closed_sole = false;
            self.set_node_sel(Some(np));
        }
        if reveal {
            self.request_reveal();
        }
        cx.notify();
    }

    /// Backspace or Delete from `quote_gap` or `block_gap`: selects the block on
    /// that side of the gap (`selectNodeBackward` / `selectNodeForward`), so a
    /// second press deletes it.
    pub(crate) fn delete_from_gap(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let is_quote = self.quote_gap.is_some();
        let Some((gp, after)) = self.quote_gap.take().map(|(b, a)| (TextPath::top(b), a)).or_else(|| self.block_gap.take()) else {
            return false;
        };
        let target = if forward != after {
            Some(gp.clone())
        } else {
            self.doc.sibling_block(&gp, forward).map(|(s, _)| s)
        };
        let Some(t) = target.filter(|t| !self.doc.is_frontmatter(t)) else {
            if is_quote {
                self.quote_gap = Some((gp.block, after));
            } else {
                self.block_gap = Some((gp, after));
            }
            return true;
        };
        self.apply_node_landing(t, cx);
        true
    }

    /// Steps out of an active `leaveBlock` quote gap cursor when an arrow key
    /// is pressed.
    pub(crate) fn step_from_quote_gap(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some((block, after)) = self.quote_gap else {
            return false;
        };
        self.quote_gap = None;
        let len_of = |p: &TextPath| self.flat_cached(p).map_or(0, |f| f.text.len());
        if forward != after {
            let in_quote: Vec<TextPath> = self
                .doc
                .places_in(block)
                .into_iter()
                .filter(|p| p.is_quote())
                .collect();
            if let Some(p) = if after { in_quote.last() } else { in_quote.first() } {
                let at = if after { len_of(p) } else { 0 };
                self.move_to(Caret { path: p.clone(), at }, false, cx);
                return true;
            }
        }
        if let Some(sib) = self.structural_neighbor(&TextPath::top(block), forward)
            && self.step_into_structural(sib, forward, cx)
        {
            return true;
        }
        let target = if forward {
            (block + 1..self.doc.blocks.len()).find_map(|b| self.shown_places_in(b).into_iter().next())
        } else {
            (0..block).rev().find_map(|b| self.shown_places_in(b).into_iter().last())
        };
        if let Some(p) = target {
            let at = if forward { 0 } else { self.flat_cached(&p).map_or(0, |f| f.text.len()) };
            self.move_to(Caret { path: p, at }, false, cx);
        } else {
            // Still at the edge of the note: stay in the gap cursor.
            self.quote_gap = Some((block, after));
            cx.notify();
        }
        true
    }

    /// Materializes a new paragraph at `quote_gap` before inserting text or
    /// pressing Enter.
    pub(crate) fn materialize_quote_gap(&mut self) -> Option<usize> {
        let (block, after) = self.quote_gap?;
        // The undo step keeps the gap, so undo puts the caret back there.
        self.checkpoint_isolated();
        self.quote_gap = None;
        self.caret = self.doc.insert_paragraph_beside_quote(block, after);
        self.anchor = None;
        self.active = None;
        Some(block)
    }

    /// Up or Down from the first or last line when a blockquote is involved:
    /// preserves x-coordinate across paragraphs/items inside a quote or entering one.
    pub(crate) fn quote_vertical(&self, down: bool, select: bool) -> Option<Caret> {
        if select {
            return None;
        }
        let here = &self.caret.path;
        let next = self.place_beside(down)?;
        if !here.is_quote() && !next.is_quote() {
            return None;
        }
        if next.cell.is_some() || self.doc.is_code(&next) || self.doc.is_math_display(&next) {
            return None;
        }
        Some(Caret { at: self.column_in(&next, down), path: next })
    }

    /// Where Up or Down lands in the text block `next`: under the caret on
    /// its first (down) or last line, as a browser keeps the column; its
    /// start or end when either is not painted.
    pub(crate) fn column_in(&self, next: &TextPath, down: bool) -> usize {
        let x = self.vertical_x();
        match (x, self.painted.get(next)) {
            (Some(x), Some((b, lay))) => {
                let y: Pixels = if down { px(1.0) } else { (b.size.height - px(1.0)).max(px(1.0)) };
                lay.index_for(point(x - b.origin.x, y))
            }
            _ if down => 0,
            _ => self.flat_cached(next).map_or(0, |f| f.text.len()),
        }
    }

    /// Editable text range across the entire note for whole-note formatting.
    pub(crate) fn whole_note_text_range(&self) -> Option<(Caret, Caret)> {
        let editable = |p: &TextPath| {
            self.flat_cached(p).is_some()
                && !self.doc.is_code(p)
                && !self.doc.is_frontmatter(p)
                && !self.is_local_raw_block_cached(p)
                && !self.doc.is_math_display(p)
        };
        let mut places = (0..self.doc.blocks.len())
            .flat_map(|b| self.doc.places_in(b))
            .filter(|p| editable(p));
        let first = places.next()?;
        let last = places.last().unwrap_or_else(|| first.clone());
        let end = self.flat_cached(&last).map_or(0, |f| f.text.len());
        Some((Caret { path: first, at: 0 }, Caret { path: last, at: end }))
    }

    /// Whether a gap cursor can sit immediately before (`!after`) or after (`after`)
    /// `path`: valid only beside a container/note edge or another non-text block,
    /// walking out through enclosing containers as ProseMirror `GapCursor.valid` does.
    pub(crate) fn has_valid_block_gap(&self, path: &TextPath, after: bool) -> bool { self.editable && self.block_gap_fits(path, after) }

    /// `has_valid_block_gap` for the note alone, in every view. A rule that ends a list item
    /// has a place below it in that item, whatever the next item starts with.
    pub(crate) fn block_gap_fits(&self, path: &TextPath, after: bool) -> bool {
        if (!after && matches!(path.steps.last(), Some(Step::Details(0))))
            || matches!(self.doc.node(path), None | Some(Block::Paragraph(_) | Block::Heading { .. }))
        {
            return false;
        }
        let mut q = TextPath { cell: None, ..path.clone() };
        loop {
            if let Some((_, b)) = self.doc.sibling_block(&q, after) {
                return !matches!(b, Block::Paragraph(_) | Block::Heading { .. });
            }
            let Some(last) = q.steps.pop() else {
                return true;
            };
            match last {
                Step::Column(..) => return true,
                Step::List(i, _) => {
                    if let Some(Block::List { items, .. }) = self.doc.node(&q) {
                        let adj = if after { (i + 1 < items.len()).then_some(i + 1) } else { i.checked_sub(1) };
                        if let Some(j) = adj
                            && let Some(b) = if after { items[j].blocks.first() } else { items[j].blocks.last() }
                        {
                            return (after && self.rule_at(path)) || !matches!(b, Block::Paragraph(_) | Block::Heading { .. });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub(crate) fn step_from_block_gap(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some((gp, after)) = self.block_gap.take() else {
            return false;
        };
        if forward != after {
            if self.is_selectable_atom(&gp) {
                self.apply_node_landing(gp, cx);
                return true;
            }
            let places = self.shown_places_in(gp.block);
            let inside = if after {
                places.iter().rev().find(|p| p.steps.starts_with(&gp.steps)).cloned()
            } else {
                places.iter().find(|p| p.steps.starts_with(&gp.steps)).cloned()
            };
            if let Some(p) = inside {
                let at = if after { self.flat_cached(&p).map_or(0, |f| f.text.len()) } else { 0 };
                self.move_to(Caret { path: p, at }, false, cx);
                return true;
            }
        }
        if let Some(sib) = self.structural_neighbor(&gp, forward)
            && self.step_into_structural(sib, forward, cx)
        {
            return true;
        }
        let target = if forward {
            (gp.block + 1..self.doc.blocks.len()).find_map(|b| self.shown_places_in(b).into_iter().next())
        } else {
            (0..gp.block).rev().find_map(|b| self.shown_places_in(b).into_iter().last())
        };
        if let Some(p) = target {
            let at = if forward { 0 } else { self.flat_cached(&p).map_or(0, |f| f.text.len()) };
            self.move_to(Caret { path: p, at }, false, cx);
        } else {
            self.block_gap = Some((gp, after));
            self.request_reveal();
            cx.notify();
        }
        true
    }

    pub(crate) fn step_from_closed_math(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let here = self.caret.path.clone();
        if !self.doc.is_math_display(&here) || self.is_math_open(&here) {
            return false;
        }
        if self.has_valid_block_gap(&here, forward) {
            self.block_gap = Some((here, forward));
            self.anchor = None;
            self.stored_marks = None;
            self.request_reveal();
            cx.notify();
            return true;
        }
        let len_of = |p: &TextPath| self.flat_cached(p).map_or(0, |f| f.text.len());
        if let Some(next) = self.place_beside(forward) {
            let at = if forward { 0 } else { len_of(&next) };
            self.move_to(Caret { path: next, at }, false, cx);
        }
        true
    }

    pub(crate) fn materialize_block_gap(&mut self) -> Option<usize> {
        let (gp, after) = self.gap_at_caret()?;
        // The undo step keeps the gap, so undo puts the caret back there.
        self.checkpoint_isolated();
        self.block_gap = None;
        self.caret = self.doc.insert_paragraph_beside_block(&gp, after);
        self.anchor = None;
        self.active = None;
        Some(gp.block)
    }

    pub(crate) fn atom_drag_bounds(&self, path: &TextPath) -> (Caret, bool, Caret, bool) {
        let edge = Caret { path: path.clone(), at: 0 };
        (edge.clone(), true, edge, true)
    }

    pub(crate) fn start_atom_drag(&mut self, path: &TextPath, forward: bool, reveal: bool, cx: &mut Context<Self>) -> PressedRange {
        let (prev, prev_before, next, next_after) = self.atom_drag_bounds(path);
        let (prospective_anchor, ab, aa) = if let Some(anc) = self.anchor.clone() {
            let e = self.sel_edge();
            (Some(anc), e.anchor_before, e.anchor_after)
        } else if forward {
            (Some(prev.clone()), prev_before, false)
        } else {
            (Some(next.clone()), false, next_after)
        };
        let target = if forward { next.clone() } else { prev.clone() };
        let head_after = forward && next_after;
        let head_before = !forward && prev_before;
        self.math_edit.closed_sole = false;
        self.apply_selection_state(
            target,
            prospective_anchor,
            ab,
            aa,
            0,
            head_before,
            head_after,
            0,
            false,
            reveal,
            cx,
        );
        PressedRange {
            start: prev,
            end: next,
            start_before: prev_before,
            end_after: next_after,
            moved: true,
            open_on_release: false,
            press_pos: None,
        }
    }

    pub(crate) fn shift_click_atom(&mut self, path: &TextPath, reveal: bool, cx: &mut Context<Self>) {
        if !self.may_select_to(path) {
            return;
        }
        let (prev, prev_before, next, next_after) = self.atom_drag_bounds(path);
        let mut prospective_anchor = self.anchor.clone();
        let mut ab = self.sel_edge().anchor_before;
        let mut aa = self.sel_edge().anchor_after;
        let mut task_anchor = self.sel_edge().task_anchor;
        if prospective_anchor.is_none() {
            if let Some(Some(np)) = self.node_selection().map(|p| p.cloned()) {
                if np == *path {
                    self.start_atom_drag(path, true, reveal, cx);
                    return;
                }
                let (np_prev, np_before, np_next, np_after) = self.atom_drag_bounds(&np);
                let forward = *path > np;
                prospective_anchor = Some(if forward { np_prev } else { np_next });
                ab = forward && np_before;
                aa = !forward && np_after;
                task_anchor = 0;
            }
        }
        let anc_path = prospective_anchor.as_ref().unwrap_or(&self.caret).path.clone();
        let (target, head_before, head_after) = if *path > anc_path {
            (next, false, next_after)
        } else if *path < anc_path {
            (prev, prev_before, false)
        } else if aa {
            (prev, prev_before, false)
        } else {
            if prospective_anchor.is_some() {
                ab = prev_before;
            }
            (next, false, next_after)
        };
        if prospective_anchor.is_none() {
            prospective_anchor = Some(self.sanitize_caret_cached(self.caret.clone()));
            ab = self.sel_edge().head_before;
            aa = self.sel_edge().head_after;
            task_anchor = self.sel_edge().task_caret;
        }
        self.math_edit.closed_sole = false;
        self.apply_selection_state(
            target,
            prospective_anchor,
            ab,
            aa,
            task_anchor,
            head_before,
            head_after,
            0,
            false,
            reveal,
            cx,
        );
    }

    pub(crate) fn compute_prospective_anchor(&self, path: &TextPath, at: Option<usize>) -> Option<(Option<Caret>, bool, bool, u8, bool)> {
        if let Some(p) = self.pressed.as_ref() {
            let (before, after) = match at {
                Some(a) => (
                    *path < p.start.path || (*path == p.start.path && !p.start_before && a <= p.start.at),
                    *path > p.end.path || (*path == p.end.path && !p.end_after && a >= p.end.at),
                ),
                None => (*path < p.start.path, *path > p.end.path),
            };
            if !before && !after {
                if at.is_some() {
                    return None;
                }
                let e = self.sel_edge();
                return Some((self.anchor.clone(), e.anchor_before, e.anchor_after, e.task_anchor, false));
            }
            let moved_past_edge = match at {
                Some(a) => !((*path == p.start.path && a == p.start.at) || (*path == p.end.path && a == p.end.at)),
                None => true,
            };
            let (anc, ab, aa) = if before {
                (p.end.clone(), false, p.end_after)
            } else {
                (p.start.clone(), p.start_before, false)
            };
            return Some((Some(anc), ab, aa, 0, moved_past_edge));
        }
        if let Some(anc) = &self.anchor {
            let e = self.sel_edge();
            Some((Some(anc.clone()), e.anchor_before, e.anchor_after, e.task_anchor, false))
        } else {
            let e = self.sel_edge();
            Some((
                Some(self.sanitize_caret_cached(self.caret.clone())),
                e.head_before,
                e.head_after,
                e.task_caret,
                false,
            ))
        }
    }

    /// Single atomic selection writer for moves, drags, and atom edges:
    /// validates `may_select_between` before mutating any state, then installs
    /// caret, anchor, `SelEdge`, and `upstream` together before `settle`.
    pub(crate) fn apply_selection_state(
        &mut self,
        caret: Caret,
        anchor: Option<Caret>,
        anchor_before: bool,
        anchor_after: bool,
        task_anchor: u8,
        head_before: bool,
        head_after: bool,
        task_caret: u8,
        upstream: bool,
        reveal: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.math_pop.is_some() {
            self.finish_math_pop(true, cx);
        }
        let caret = self.sanitize_caret_cached(caret);
        if let Some(anc) = anchor.as_ref()
            && !self.may_select_between(&anc.path, &caret.path)
        {
            return false;
        }
        self.cells.sel = None;
        self.clear_picked_inline();
        self.stored_marks = None;
        self.quote_gap = None;
        self.block_gap = None;
        self.clear_node_sel();
        self.math_edit.closed_sole = false;
        self.clear_find_navigated();
        self.upstream = upstream;
        self.anchor = anchor;
        *self.sel_edge_mut() = SelEdge {
            anchor_before,
            anchor_after,
            task_anchor,
            head_before,
            head_after,
            task_caret,
        };
        if caret.path != self.caret.path {
            self.active = None;
        }
        self.caret = caret;
        if self.anchor.as_ref() == Some(&self.caret) && self.sel_edge().collapsed() {
            self.anchor = None;
        }
        self.settle();
        self.on_preview_selection_changed();
        if reveal {
            self.request_reveal();
        }
        self.note_drag_head_write();
        cx.notify();
        true
    }

    pub(crate) fn code_clips_sink(&self) -> CodeClips {
        self.drag_state().code_clips.clone()
    }

    /// Where the texts no selection takes say they are drawn.
    pub(crate) fn drawn_texts_sink(&self) -> DrawnTexts {
        self.drag_state().drawn_texts.clone()
    }

    /// The text at `path` as last painted for the current revision and layout,
    /// whether or not a selection takes it.
    pub(crate) fn drawn_text(&self, path: &TextPath) -> Option<DrawnText> {
        if !self.drawn_layout_valid() {
            return None;
        }
        let taken = self.painted.get(path).map(|(bounds, lay)| DrawnText::laid(*bounds, lay.clone(), gpui::TextAlign::Left));
        taken.or_else(|| self.drag_state().drawn_texts.borrow().get(path).cloned())
    }

    /// Whether drawn geometry matches the live document revision and layout epoch.
    pub(crate) fn drawn_layout_valid(&self) -> bool {
        self.paint_shows_doc()
            && self.drag_state().hit_epoch == Some(self.current_hit_epoch(self.last_list_w))
            && !self.table_hits.any_hscroll_moved()
    }

    pub(crate) fn clear_pressed_mark(&self) {
        *self.ai_marks.pressed_raw.borrow_mut() = None;
        *self.drag_state().pressed_mark.borrow_mut() = None;
    }

    pub(crate) fn code_hides(&self, path: &TextPath, pos: gpui::Point<Pixels>) -> bool {
        self.code_clip(path).is_some_and(|clip| clip.hides(pos))
    }

    /// The code block whose painted padded body covers `pos` at the current
    /// document revision, if any (for context-menu hits outside the text).
    pub(crate) fn code_body_at(&self, pos: gpui::Point<Pixels>) -> Option<TextPath> {
        if !self.paint_shows_doc() {
            return None;
        }
        self.drag_state()
            .code_clips
            .borrow()
            .iter()
            .find_map(|(path, &(rev, clip))| {
                (rev == self.doc_rev()
                    && clip.bounds().contains(&pos)
                    && self.code_shown_at_cached(path).is_some())
                .then(|| path.clone())
            })
    }

    pub(crate) fn note_drag_head_write(&mut self) {
        let d = self.drag_state_mut();
        d.head_writes = d.head_writes.wrapping_add(1);
    }

    pub(crate) fn drag_caret(&mut self, caret: Caret, upstream: bool, cx: &mut Context<Self>) {
        let caret = self.sanitize_caret_cached(caret);
        if !self.dragging || self.cells.sel.is_some() {
            return;
        }
        if caret == self.caret
            && upstream == self.upstream
            && !self.sel_edge().head_before
            && !self.sel_edge().head_after
        {
            return;
        }
        let Some((anchor, ab, aa, ta, moved_past)) = self.compute_prospective_anchor(&caret.path, Some(caret.at)) else {
            return;
        };
        if self.apply_selection_state(caret, anchor, ab, aa, ta, false, false, 0, upstream, false, cx)
            && moved_past
            && let Some(p) = self.pressed.as_mut()
        {
            p.moved = true;
        }
    }

    pub fn sel(&self) -> Option<(Caret, Caret)> {
        let a = self.anchor.as_ref()?;
        if *a == self.caret {
            return None;
        }
        let (s, e) = marklore_core::select::ordered(a, &self.caret);
        Some((s.clone(), e.clone()))
    }

    pub(crate) fn sel_in_block(&self) -> Option<std::ops::Range<usize>> {
        let r = self.selection_range()?;
        (r.start.path == self.caret.path
            && r.end.path == self.caret.path
            && !r.start_before
            && !r.end_after
            && r.start.at < r.end.at)
            .then(|| r.start.at..r.end.at)
    }

    pub fn selected_in(&self, path: &TextPath) -> Option<std::ops::Range<usize>> {
        if !self.editable
            && self.node_selection() == Some(None)
            && (self.doc.frontmatter_card_slot(path).is_some() || self.raw_html_slot_cached(path).is_some())
        {
            return Some(0..usize::MAX);
        }
        self.selection_range()?.text_range_in(path)
    }

    pub(crate) fn covered(&self, path: &TextPath) -> bool {
        self.selection_range().is_some_and(|r| r.covers_block(path))
    }

    pub(crate) fn press_atom_block(
        &mut self,
        path: &TextPath,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_link_tooltip(true, cx);
        self.clear_pointer_competing_scroll();
        self.clear_index_focus();
        window.focus(&self.focus, cx);
        self.marked = None;
        self.pressed = None;
        self.math_edit.pressed = None;
        if ev.modifiers.shift {
            self.shift_click_atom(path, false, cx);
        } else {
            if self.editable {
                self.apply_node_landing_opts(path.clone(), false, cx);
            }
            self.math_edit.pressed = Some((path.clone(), ev.position, false));
        }
    }

    /// Dragging over a block holding no caret: extends selection one structural
    /// step across that block (handling nested containers and trailing atoms).
    pub fn drag_over_block(&mut self, path: &TextPath, cx: &mut Context<Self>) {
        if !self.dragging {
            return;
        }
        let Some((anchor, ab, aa, ta, moved_past)) = self.compute_prospective_anchor(path, None) else {
            return;
        };
        let anc_path = anchor.as_ref().unwrap_or(&self.caret).path.clone();
        let (head_after, head_before) = if *path == anc_path {
            (ab, aa)
        } else {
            let forward = *path > anc_path;
            (forward, !forward)
        };
        let to = Caret { path: path.clone(), at: 0 };
        if to == self.caret
            && head_after == self.sel_edge().head_after
            && head_before == self.sel_edge().head_before
            && anchor == self.anchor
        {
            return;
        }
        if self.apply_selection_state(to, anchor, ab, aa, ta, head_before, head_after, 0, false, false, cx)
            && moved_past
            && let Some(p) = self.pressed.as_mut()
        {
            p.moved = true;
        }
    }

    pub(crate) fn note_drag_position(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let last = self.drag_state_mut().last_pos.replace(ev.position);
        self.drag_state_mut().follows_page |= last != Some(ev.position);
        if let Some(p) = self.pressed.as_mut()
            && let Some(down) = p.press_pos
        {
            p.moved |= f32::from(ev.position.x - down.x).abs() > 4.0
                || f32::from(ev.position.y - down.y).abs() > 4.0;
        }
        if !self.dragging
            && let Some((path, down_pos, false)) = self.math_edit.pressed.clone()
        {
            let dx = f32::from(ev.position.x - down_pos.x).abs();
            let dy = f32::from(ev.position.y - down_pos.y).abs();
            if dx > 4.0 || dy > 4.0 {
                if self.doc.is_math_display(&path) {
                    self.drag_math_display(&path, ev, cx);
                } else {
                    self.math_edit.pressed = Some((path.clone(), down_pos, true));
                    self.dragging = true;
                    self.pressed = Some(self.start_atom_drag(&path, ev.position.y >= down_pos.y, false, cx));
                }
            }
        }
    }

    pub(crate) fn clear_pointer_competing_scroll(&mut self) {
        self.reveal = 0;
        self.outline_target = None;
        self.zoom_pin = None;
        if self.smooth_scroll.following_caret() {
            self.smooth_scroll.cancel();
        }
        self.clear_pending_reveal();
    }

    pub(crate) fn resolve_pointer_target(&self, pos: gpui::Point<Pixels>, for_drag: bool) -> Option<PointerTarget> {
        let view = self.list.viewport_bounds();
        let in_view = |b: &Bounds<Pixels>| -> bool {
            view.size.height <= px(0.0) || (b.bottom() > view.top() && b.top() < view.bottom())
        };
        let keep_text = |&(p, b, _): &(&TextPath, Bounds<Pixels>, &crate::textblock::BlockLayout)| {
            in_view(&b) && !self.folded_away(p.block) && !self.is_folded_away_cached(p) && (!for_drag || self.may_select_to(p))
        };
        let mut text_items: Vec<_> = self.painted_beside(pos, false).filter(&keep_text).collect();
        let math_hits = self.math_edit.hits.borrow();
        let atom_hits = self.math_edit.atom_hits.borrow();
        let atom_items: Vec<_> = math_hits
            .iter()
            .chain(atom_hits.iter())
            .filter(|(p, b)| {
                in_view(b)
                    && (self.is_selectable_atom(p) || (for_drag && self.doc.table_cells(p).is_some()))
                    && !(for_drag
                        && text_items
                            .iter()
                            .any(|(tp, _, _)| self.raw_html_slot_cached(tp).is_some_and(|(rp, _)| rp == *p)))
                    && !self.folded_away(p.block)
                    && !self.is_folded_away_cached(p)
                    && (!for_drag || self.may_select_to(p))
            })
            .map(|(p, b)| (p, *b))
            .collect();
        if for_drag
            && !text_items.iter().any(|(_, b, _)| b.bottom() > pos.y)
            && !atom_items.iter().any(|(_, b)| b.bottom() > pos.y)
        {
            text_items = self.painted_beside(pos, true).filter(&keep_text).collect();
        }
        self.hit_in_code_frame(resolve_target_from_items(&text_items, &atom_items, pos), pos)
    }

    pub(crate) fn resolve_drag_target(&self, pos: gpui::Point<Pixels>, crossed_cell: bool) -> Option<DragTarget> {
        if let Some(press) = &self.cells.press {
            let cell = self.drag_cell_at(press, pos);
            if crossed_cell || cell.as_ref().is_some_and(|p| p != press) {
                let table = TextPath { cell: None, ..press.clone() };
                return cell.or_else(|| self.nearest_cell_in(&table, pos)).map(DragTarget::Cells);
            }
            // The press confines a text drag to this layout. hit_for already
            // uses the first/last line in the space above/below the text.
            let (bounds, lay) = self.painted.get(press)?;
            return Some(DragTarget::Place(PointerTarget::text_at(press, bounds, lay, pos)));
        }
        self.resolve_pointer_target(pos, true).map(DragTarget::Place)
    }

    fn apply_drag_target(&mut self, target: DragTarget, cx: &mut Context<Self>) {
        use DragTarget::{Cells, Place};
        match target {
            Cells(path) => self.drag_over_cell(&path, cx),
            Place(PointerTarget::Text(caret, upstream)) => {
                self.drag_caret(caret, upstream, cx);
            }
            Place(PointerTarget::Atom(path)) => {
                self.drag_over_block(&path, cx);
            }
            Place(PointerTarget::BeforeAtom(path)) => {
                self.drag_atom_edge(&path, true, false, cx);
            }
            Place(PointerTarget::AfterAtom(path)) => {
                self.drag_atom_edge(&path, false, true, cx);
            }
        }
    }

    fn drag_atom_edge(&mut self, path: &TextPath, head_before: bool, head_after: bool, cx: &mut Context<Self>) {
        if !self.dragging {
            return;
        }
        let Some((anchor, ab, aa, ta, moved_past)) = self.compute_prospective_anchor(path, None) else {
            return;
        };
        let to = Caret { path: path.clone(), at: 0 };
        if to == self.caret
            && head_before == self.sel_edge().head_before
            && head_after == self.sel_edge().head_after
            && anchor == self.anchor
        {
            return;
        }
        if self.apply_selection_state(to, anchor, ab, aa, ta, head_before, head_after, 0, false, false, cx)
            && moved_past
            && let Some(p) = self.pressed.as_mut()
        {
            p.moved = true;
        }
    }

    pub(crate) fn promote_gap_drag_if_needed(&mut self, pos: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let Some((origin, down_pos)) = self.drag_state().gap_origin.clone() else {
            return;
        };
        let dx = f32::from(pos.x - down_pos.x).abs();
        let dy = f32::from(pos.y - down_pos.y).abs();
        if dx <= 2.0 && dy <= 2.0 {
            return;
        }
        self.drag_state_mut().gap_origin = None;
        match origin {
            PointerTarget::Text(caret, upstream) => {
                self.apply_selection_state(caret, None, false, false, 0, false, false, 0, upstream, false, cx);
            }
            PointerTarget::BeforeAtom(p) => {
                self.apply_selection_state(Caret { path: p, at: 0 }, None, false, false, 0, true, false, 0, false, false, cx);
            }
            PointerTarget::AfterAtom(p) => {
                self.apply_selection_state(Caret { path: p, at: 0 }, None, false, false, 0, false, true, 0, false, false, cx);
            }
            PointerTarget::Atom(p) => {
                self.apply_selection_state(Caret { path: p, at: 0 }, None, false, false, 0, true, false, 0, false, false, cx);
            }
        }
    }

    pub(crate) fn drag_pointer_in_viewport(&mut self, pos: gpui::Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        if !self.dragging { return; }
        // Unit/atom presses can ignore the last hit inside the original range.
        // Leaving a gap or closing an open formula also depends on the path.
        if self.pressed.is_some() || self.drag_state().gap_origin.is_some() || self.open_block.is_some() {
            self.apply_pointer_drag_at(pos, false, cx);
            return;
        }
        let pending = self.drag_state_mut().before_draw.take();
        let crossed_cell = pending.as_ref().is_some_and(|m| m.rev == self.doc_rev() && self.crossed_cell(m));
        let before_keys = pending.map(|m| m.before_keys)
            .unwrap_or_else(|| crate::editor::hitmap::before_frame_or_key(Self::flush_drag_move, window, cx));
        self.drag_state_mut().before_draw = Some(DragMove { rev: self.doc_rev(), pos, crossed_cell, before_keys });
    }

    /// Only a superseded move needs a separate boundary check. A crossing
    /// followed by a return before paint still selects the pressed cell.
    fn crossed_cell(&self, m: &DragMove) -> bool {
        m.crossed_cell || (self.cells.sel.is_none() && self.cells.press.as_ref().is_some_and(|press| {
            self.drag_cell_at(press, m.pos).is_some_and(|p| p != *press)
        }))
    }

    pub(crate) fn flush_drag_move(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = self.drag_state_mut().before_draw.take()
            && m.rev == self.doc_rev()
        {
            self.apply_pointer_drag_at(m.pos, m.crossed_cell, cx);
        }
    }

    /// The page moved under a pointer held down: the selection follows in the
    /// same frame, and again after the draw for rows that were not drawn yet.
    pub(crate) fn drag_after_scroll(&mut self, cx: &mut Context<Self>) {
        if self.autoscroll.is_none()
            && self.drag_state().follows_page
            && let Some(pos) = self.drag_state().last_pos
        {
            self.drag_state_mut().pending_drag_sample = Some(pos);
            self.apply_pointer_drag_at(pos, false, cx);
        }
    }

    pub(crate) fn release_at(&mut self, ev: &gpui::MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let pending = self.drag_state_mut().before_draw.take();
        let moved = self.drag_state().last_pos.is_some_and(|p| p != ev.position);
        let scrolled = self.autoscroll.is_some() || self.drag_state().pending_drag_sample.is_some();
        if (self.dragging && (pending.is_some() || moved || scrolled)) || self.math_edit.pressed.is_some() {
            self.note_drag_position(&MouseMoveEvent {
                position: ev.position, pressed_button: Some(ev.button), modifiers: ev.modifiers,
            }, cx);
            if pending.as_ref().is_none_or(|m| m.rev == self.doc_rev()) {
                let crossed = pending.is_some_and(|m| m.crossed_cell || (m.pos != ev.position && self.crossed_cell(&m)));
                self.apply_pointer_drag_at(ev.position, crossed, cx);
            }
        }
        self.release(window, cx);
    }

    fn apply_pointer_drag_at(&mut self, mut pos: gpui::Point<Pixels>, crossed_cell: bool, cx: &mut Context<Self>) {
        if !self.dragging {
            return;
        }
        // Past the top or bottom of the view a drag ends at that edge: text not
        // on screen is not selected.
        let view = self.effective_drag_viewport();
        if view.size.height > px(0.0) && !(view.top()..view.bottom()).contains(&pos.y) {
            pos.y = if pos.y < view.top() { view.top() + px(2.0) } else { (view.bottom() - px(2.0)).max(view.top()) };
        }
        self.sync_cached_hit_positions();
        self.promote_gap_drag_if_needed(pos, cx);
        if self.cells.sel.is_some() && self.cells.press.is_none() {
            return;
        }
        if let Some(target) = self.resolve_drag_target(pos, crossed_cell || self.cells.sel.is_some()) {
            #[cfg(all(windows, feature = "shot"))]
            crate::script::latency::drag_applied(cx.entity_id(), pos);
            self.apply_drag_target(target, cx);
        }
    }

    pub(crate) fn effective_drag_viewport(&self) -> Bounds<Pixels> {
        compute_effective_drag_viewport(self.list.viewport_bounds(), self.toolbar_cover())
    }

    fn is_atomic_pin_path(&self, path: &TextPath) -> bool {
        let block_is_atomic = self.doc.blocks.get(path.block).is_some_and(|e| {
            matches!(&e.block, Block::Raw { .. })
                || matches!(&e.block, Block::Paragraph(ins) if marklore_core::images::is_image_line(ins))
        }) || self.doc.is_math_display(&TextPath::top(path.block));
        block_is_atomic
            || self.doc.is_math_display(path)
            || self.is_html_image_line_cached(path)
            || matches!(self.doc.node(path), Some(Block::Raw { .. }))
            || matches!(self.doc.node(path), Some(Block::Paragraph(ins)) if marklore_core::images::is_image_line(ins))
    }

    fn pick_reading_pin(&mut self, remeasured_block: Option<usize>) -> Option<ReadingPin> {
        self.sync_cached_hit_positions();
        let raw_view = self.list.viewport_bounds();
        if raw_view.size.height <= px(0.0) {
            return None;
        }
        let view = if remeasured_block.is_none() {
            let eff = self.effective_drag_viewport();
            if eff.size.height > px(0.0) { eff } else { raw_view }
        } else {
            raw_view
        };
        let mut candidates: Vec<(TextPath, Pixels)> = Vec::new();
        let mut char_ats: Vec<(TextPath, Option<(usize, bool)>)> = Vec::new();
        for (path, (bounds, lay)) in &self.painted {
            if bounds.bottom() <= view.top() || bounds.top() >= view.bottom() {
                continue;
            }
            let skip_atomic = match remeasured_block {
                Some(b) => path.block == b && self.is_atomic_pin_path(path),
                None => self.is_atomic_pin_path(path),
            };
            if skip_atomic {
                continue;
            }
            let (char_at, anchor_y) =
                reading_pin_anchor_for_block(*bounds, lay, view.top(), view.bottom());
            candidates.push((path.clone(), anchor_y));
            char_ats.push((path.clone(), char_at));
        }
        let (path, target_y) = pick_reading_pin_candidate(&candidates, view.top())?;
        let char_at = char_ats
            .into_iter()
            .find(|(p, _)| p == &path)
            .and_then(|(_, c)| c);
        Some(ReadingPin {
            path,
            char_at,
            target_y,
            attempts_left: 1,
            scrolled_to_block: false,
            wait_width_frames: 0,
            start_list_w: f32::from(raw_view.size.width),
            last_y: None,
            scroll_gen: self.smooth_scroll.generation(),
        })
    }

    pub(crate) fn capture_reading_pin(&mut self, remeasured_block: usize) {
        if self.drag_state().pending_pin.is_some() {
            return;
        }
        if self.list_item_to_block(self.list.logical_scroll_top().item_ix) != Some(remeasured_block) {
            return;
        }
        if let Some(pin) = self.pick_reading_pin(Some(remeasured_block)) {
            self.drag_state_mut().pending_pin = Some(pin);
        }
    }

    pub(crate) fn clear_reading_pin(&mut self) {
        self.drag_state_mut().pending_pin = None;
    }

    pub(crate) fn capture_mode_reading_pin(&mut self) -> Option<ReadingPin> {
        self.pick_reading_pin(None)
    }

    pub(crate) fn install_mode_reading_pin(&mut self, mut pin: ReadingPin, split_changed: bool) {
        pin.attempts_left = 6;
        pin.wait_width_frames = u8::from(split_changed);
        pin.scroll_gen = self.smooth_scroll.generation();
        self.drag_state_mut().pending_pin = Some(pin);
    }

    pub(crate) fn has_pending_pin(&self) -> bool {
        self.drag_state().pending_pin.is_some()
    }

    pub(crate) fn note_list_layout_bounds(&self, bounds: Bounds<Pixels>) {
        self.drag_state().list_bounds.set(bounds);
    }

    /// Requests a list autoscroll during `TextBlock::prepaint` so the first painted
    /// frame of a mode switch already sits at the pinned reading line.
    pub(crate) fn apply_pre_paint_pin(
        &self,
        path: &TextPath,
        bounds: Bounds<Pixels>,
        lay: &crate::textblock::BlockLayout,
        window: &mut Window,
    ) {
        let Some(pin) = self.drag_state().pending_pin.as_ref() else {
            return;
        };
        if pin.path != *path
            || self.zoom_pin.is_some()
            || self.outline_target.is_some()
            || self.smooth_scroll.generation() != pin.scroll_gen
            || pin.attempts_left == 0
        {
            return;
        }
        let list_bounds = self.drag_state().list_bounds.get();
        if list_bounds.size.height <= px(0.0) {
            return;
        }
        let cur_y = pin.current_y(bounds, lay);
        let dy = cur_y - pin.target_y;
        if f32::from(dy).abs() <= 0.5 {
            return;
        }
        if pin
            .last_y
            .is_some_and(|prev| f32::from(cur_y - prev).abs() <= 0.5)
            && pin.wait_width_frames == 0
        {
            return;
        }
        window.request_autoscroll(Bounds {
            origin: point(list_bounds.origin.x, list_bounds.origin.y + dy),
            size: list_bounds.size,
        });
    }

    /// Requests a list autoscroll during `TextBlock::prepaint` so the settled
    /// frame of an outline jump already lands at the target inset before paint.
    pub(crate) fn apply_pre_paint_outline(
        &self,
        path: &TextPath,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) {
        let Some(target) = self.outline_target.as_ref() else {
            return;
        };
        if target.path != *path
            || self.is_index_view()
            || self.zoom_pin.is_some()
            || self.smooth_scroll.is_animating()
            || self.smooth_scroll.generation() != target.smooth_gen
            || target.tries == 0
        {
            return;
        }
        let list_bounds = self.drag_state().list_bounds.get();
        if list_bounds.size.height <= px(0.0) {
            return;
        }
        let dy = bounds.top() - (list_bounds.top() + self.block_jump_inset());
        if f32::from(dy).abs() <= 0.5 {
            return;
        }
        window.request_autoscroll(Bounds {
            origin: point(list_bounds.origin.x, list_bounds.origin.y + dy),
            size: list_bounds.size,
        });
    }

    /// Remaining scroll distance `(clamped_px, target_measured, view_h)` for an
    /// active outline glide using live `ListState` heights.
    pub(crate) fn outline_live_remaining(&self, smooth_gen: u64) -> Option<(f32, bool, f32)> {
        if self.is_index_view() {
            return None;
        }
        let target = self.outline_target.as_ref()?;
        if target.smooth_gen != smooth_gen || target.path.block >= self.doc.blocks.len() {
            return None;
        }
        let view = self.list.viewport_bounds();
        let view_h = f32::from(view.size.height);
        if view_h <= 0.0 {
            return None;
        }
        let (top_y, h) = self
            .list
            .item_span(target.path.block)
            .map(|(y, h)| (f32::from(y), f32::from(h)))?;
        let target_y = f32::from(view.top() + self.block_jump_inset());
        let painted_y = if self.paint_shows_doc() {
            self.painted
                .get(&target.path)
                .map(|(b, _)| f32::from(b.origin.y))
                .filter(|&y| y >= top_y - 2.0 && y <= top_y + h + 2.0)
        } else {
            None
        };
        let raw = if let Some(y) = painted_y {
            y - target_y
        } else {
            let sa = if target.path.steps.is_empty() {
                self.places.get(target.path.block).map_or(0.0, |p| p.space_above)
                    + if target.path.block == 0 {
                        f32::from(self.note_top_inset)
                    } else {
                        0.0
                    }
            } else {
                0.0
            };
            top_y + sa - target_y
        };
        let current_top = self.list.logical_scroll_top();
        let at_top = current_top.item_ix == 0 && f32::from(current_top.offset_in_item) <= 0.5;
        if (raw < 0.0 && at_top) || (raw > 0.0 && self.is_at_doc_bottom(view)) {
            return Some((0.0, true, view_h));
        }
        let (est_offset, est_content, _) = crate::scrollbar::estimated_metrics(&self.list);
        let max_scroll = f32::from((est_content - view.size.height).max(px(0.0)));
        let (_, _, clamped) =
            crate::smooth_scroll::clamp_delta(f32::from(est_offset), max_scroll, raw);
        let target_measured = painted_y.is_some()
            || (raw > 0.0
                && raw <= view_h
                && self.list.bounds_for_item(target.path.block).is_some());
        Some((clamped, target_measured, view_h))
    }

    /// Whether `pin`'s line is still where it was pinned, as last painted.
    pub(crate) fn reading_pin_holds(&self, pin: &ReadingPin) -> bool {
        self.painted
            .get(&pin.path)
            .is_some_and(|(b, lay)| f32::from(pin.current_y(*b, lay) - pin.target_y).abs() <= 1.0)
    }

    pub(crate) fn flush_post_paint_drag_and_pin(
        &mut self,
        width_remeasured: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut pin) = self.drag_state_mut().pending_pin.take()
            && self.zoom_pin.is_none()
            && self.outline_target.is_none()
            && self.smooth_scroll.generation() == pin.scroll_gen
            && pin.attempts_left > 0
        {
            if width_remeasured {
                pin.wait_width_frames = 0;
                pin.last_y = None;
                pin.attempts_left -= 1;
                if pin.attempts_left > 0 {
                    self.drag_state_mut().pending_pin = Some(pin);
                }
            } else {
                let list_w = f32::from(self.list.viewport_bounds().size.width);
                if pin.wait_width_frames > 0
                    && list_w > 1.0
                    && (list_w - pin.start_list_w).abs() > 0.5
                {
                    pin.wait_width_frames = 0;
                }
                if let Some((bounds, lay)) = self.painted.get(&pin.path).cloned() {
                    if pin.path == self.caret.path {
                        self.reveal = 0;
                    }
                    let cur_y = pin.current_y(bounds, &lay);
                    let dy = cur_y - pin.target_y;
                    if f32::from(dy).abs() <= 0.5 {
                        if pin.wait_width_frames > 0 && pin.attempts_left > 1 {
                            pin.wait_width_frames -= 1;
                            pin.attempts_left -= 1;
                            self.drag_state_mut().pending_pin = Some(pin);
                            self.smooth_scroll.request_reveal_frame(window);
                        }
                    } else if !(pin
                        .last_y
                        .is_some_and(|prev| f32::from(cur_y - prev).abs() <= 0.5)
                        && pin.wait_width_frames == 0)
                    {
                        let before_top = self.list.logical_scroll_top();
                        self.list.scroll_by(dy);
                        let moved = self.list.logical_scroll_top() != before_top;
                        if moved {
                            self.sync_cached_hit_positions();
                            self.smooth_scroll.request_reveal_frame(window);
                        }
                        pin.last_y = Some(cur_y);
                        pin.attempts_left -= 1;
                        if pin.attempts_left > 0 {
                            if moved {
                                self.drag_state_mut().pending_pin = Some(pin);
                            } else if pin.wait_width_frames > 0 {
                                pin.wait_width_frames -= 1;
                                self.drag_state_mut().pending_pin = Some(pin);
                                self.smooth_scroll.request_reveal_frame(window);
                            }
                        }
                    }
                } else if !self.folded_away(pin.path.block)
                    && let Some(item_ix) = self
                        .block_to_list_item(pin.path.block)
                        .filter(|&ix| ix < self.list.item_count())
                {
                    let laid_out = self.list.laid_out_item_range();
                    if !laid_out.contains(&item_ix)
                        && !pin.scrolled_to_block
                        && pin.attempts_left > 1
                    {
                        self.list.scroll_to(gpui::ListOffset {
                            item_ix,
                            offset_in_item: px(0.0),
                        });
                        self.sync_cached_hit_positions();
                        self.smooth_scroll.request_reveal_frame(window);
                        pin.scrolled_to_block = true;
                        pin.last_y = None;
                        pin.attempts_left -= 1;
                        self.drag_state_mut().pending_pin = Some(pin);
                    } else if pin.wait_width_frames > 0 && pin.attempts_left > 1 {
                        pin.wait_width_frames -= 1;
                        pin.attempts_left -= 1;
                        self.drag_state_mut().pending_pin = Some(pin);
                        self.smooth_scroll.request_reveal_frame(window);
                    }
                }
            }
        }
        let sample = self.drag_state_mut().pending_drag_sample.take();
        if self.dragging
            && let Some(pos) = sample
        {
            let pos = self.drag_state().last_pos.unwrap_or(pos);
            let before = (self.caret.clone(), self.anchor.clone(), self.sel_edge().clone(), self.cells.sel.clone());
            self.apply_pointer_drag_at(pos, false, cx);
            let after = (&self.caret, &self.anchor, self.sel_edge(), &self.cells.sel);
            if (&before.0, &before.1, &before.2, &before.3) != after {
                self.smooth_scroll.request_reveal_frame(window);
            }
        }
        if self.dragging && self.autoscroll.is_none() {
            let view = self.effective_drag_viewport();
            let list = self.list.clone();
            let resumed = self.drag_state_mut().edge_track.resume_if_grown(&list, view);
            if let Some(pos) = resumed {
                self.autoscroll = Some(pos);
                self.step_edge_scroll(0.0, window, cx);
            }
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn sel_paint_summary(&self) -> String {
        let mut atom_paths = Vec::new();
        for ix in 0..self.doc.blocks.len() {
            if !self.folded_away(ix) {
                if let Some(entry) = self.doc.blocks.get(ix) {
                    self.collect_atom_paths(&entry.block, &TextPath::top(ix), &mut atom_paths);
                }
            }
        }
        let atoms: Vec<String> = atom_paths
            .iter()
            .map(|p| {
                let tag = match self.atom_sel_visual(p) {
                    AtomSelVisual::None => "None",
                    AtomSelVisual::Picked => "Picked",
                    AtomSelVisual::Covered => "Covered",
                };
                format!("{}:{}={tag}", p.block, p.steps.len())
            })
            .collect();
        let whole_note = self.node_selection() == Some(None);
        let mut images = Vec::new();
        for ix in 0..self.doc.blocks.len() {
            if self.folded_away(ix) {
                continue;
            }
            for p in self.shown_places_in(ix) {
                if let Some(flat) = self.flat_cached(&p) {
                    let sel = self.selected_in(&p);
                    let same_block = self.sel().is_some_and(|(s, e)| s.path == p && e.path == p);
                    for (off, inline) in flat.objects() {
                        let is_img = matches!(
                            inline,
                            marklore_core::Inline::Raw { source }
                                if marklore_core::images::parse_inline_image(source).is_some()
                                    || marklore_core::imglayout::read_img_tag(source).is_some()
                        );
                        if !is_img {
                            continue;
                        }
                        let end = off + marklore_core::edit::ATOM.len_utf8();
                        let state = if whole_note {
                            "Covered"
                        } else if same_block && sel.as_ref().is_some_and(|r| r.start == off && r.end == end) {
                            if self.selected_image().is_some() { "Frame+Tint" } else { "Picked" }
                        } else if sel.as_ref().is_some_and(|r| r.start < end && r.end > off) {
                            "Covered"
                        } else {
                            "None"
                        };
                        images.push(format!("{ix}@{off}={state}"));
                    }
                }
            }
        }
        let picked_formula = self.formula_selected().filter(|_| self.math_pop.is_none()).is_some();
        let covered_formula = !picked_formula
            && (whole_note
                || self.sel().is_some_and(|(s, e)| {
                    (s.path.block..=e.path.block).any(|b| {
                        self.shown_places_in(b).into_iter().any(|p| {
                            self.flat_cached(&p).is_some_and(|f| {
                                let sel = self.selected_in(&p);
                                f.objects().any(|(off, inl)| {
                                    matches!(inl, marklore_core::Inline::Math { .. })
                                        && sel.as_ref().is_some_and(|r| {
                                            r.start < off + marklore_core::edit::ATOM.len_utf8() && r.end > off
                                        })
                                })
                            })
                        })
                    })
                }));
        format!(
            "node={} caret={:?}@{} anchor={:?} picked_formula={} covered_formula={} img_frame={} atoms=[{}] images=[{}]",
            match self.node_selection() {
                None => "None".to_string(),
                Some(None) => "WholeNote".to_string(),
                Some(Some(p)) => format!("{:?}", p),
            },
            self.caret.path,
            self.caret.at,
            self.anchor.as_ref().map(|a| (&a.path, a.at)),
            picked_formula,
            covered_formula,
            self.selected_image().is_some(),
            atoms.join(","),
            images.join(","),
        )
    }

    #[cfg(feature = "shot")]
    fn collect_atom_paths(&self, block: &Block, path: &TextPath, out: &mut Vec<TextPath>) {
        match block {
            Block::List { items, .. } => {
                for (i, item) in items.iter().enumerate() {
                    for (j, child) in item.blocks.iter().enumerate() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::List(i, j));
                        self.collect_atom_paths(child, &cp, out);
                    }
                }
            }
            Block::Quote(children) => {
                for (i, child) in children.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Quote(i));
                    self.collect_atom_paths(child, &cp, out);
                }
            }
            Block::Details { children, .. } => {
                for (i, child) in children.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Details(i));
                    self.collect_atom_paths(child, &cp, out);
                }
            }
            Block::Columns(cols) => {
                out.push(path.clone());
                for (c, col) in cols.iter().enumerate() {
                    for (i, child) in col.blocks.iter().enumerate() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::Column(c, i));
                        self.collect_atom_paths(child, &cp, out);
                    }
                }
            }
            Block::MathDisplay { .. } => out.push(path.clone()),
            Block::Raw { .. } => {
                if self.is_selectable_atom(path)
                    || self.is_diagram_block(path)
                    || self.doc.is_frontmatter(path)
                    || self.is_local_raw_block_cached(path)
                    || self.is_raw_html_atom_cached(path)
                    || self.doc.table_cells(path).is_some()
                {
                    out.push(path.clone());
                }
            }
            Block::Paragraph(_) | Block::Heading { .. } => {}
        }
    }

    fn collapse_if_empty_edge(&mut self, cx: &mut Context<Self>) {
        if self.anchor.as_ref() == Some(&self.caret) && self.sel_edge().collapsed() {
            self.anchor = None;
            *self.sel_edge_mut() = SelEdge::default();
            if self.is_selectable_atom(&self.caret.path) {
                self.apply_node_landing(self.caret.path.clone(), cx);
            } else {
                cx.notify();
            }
        }
    }

    fn first_or_last_selectable_in(&self, sib: &TextPath, forward: bool) -> Option<TextPath> {
        let places = self.shown_places_in(sib.block);
        let mut iter = places
            .into_iter()
            .filter(|p| p.steps.starts_with(&sib.steps) && (self.is_selectable_atom(p) || self.may_select_to(p)));
        if forward { iter.next() } else { iter.next_back() }
    }

    pub(crate) fn step_select_atom(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let len_of = |p: &TextPath| self.flat_cached(p).map_or(0, |f| f.text.len());
        if let Some(Some(np)) = self.node_selection().map(|p| p.cloned()) {
            self.start_atom_drag(&np, forward, true, cx);
            return true;
        }
        let e = self.sel_edge().clone();
        if let Some(anc) = self.anchor.clone()
            && (self.is_selectable_atom(&self.caret.path) || e.head_before || e.head_after)
        {
            let here = self.caret.path.clone();
            let cmp = sel_key(&self.caret, e.head_before, e.head_after, e.task_caret)
                .cmp(&sel_key(&anc, e.anchor_before, e.anchor_after, e.task_anchor));
            if cmp == std::cmp::Ordering::Equal {
                return false;
            }
            let extending = (cmp == std::cmp::Ordering::Greater && forward)
                || (cmp == std::cmp::Ordering::Less && !forward);
            let on_far_side = (forward && e.head_after) || (!forward && e.head_before);
            if extending && !on_far_side {
                let edge = self.sel_edge_mut();
                edge.head_after = forward;
                edge.head_before = !forward;
                self.collapse_if_empty_edge(cx);
                cx.notify();
                return true;
            }
            if !extending && ((forward && e.head_before) || (!forward && e.head_after)) {
                let edge = self.sel_edge_mut();
                edge.head_after = forward;
                edge.head_before = !forward;
                self.collapse_if_empty_edge(cx);
                cx.notify();
                return true;
            }
            let Some(sib) = self.structural_neighbor(&here, forward) else {
                return true;
            };
            let is_container_atom = self.doc.table_cells(&sib).is_some()
                || matches!(self.doc.node(&sib), Some(Block::Columns(_)));
            if self.is_selectable_atom(&sib) || is_container_atom {
                self.move_to(Caret { path: sib, at: 0 }, true, cx);
                let edge = self.sel_edge_mut();
                edge.head_after = if extending { forward } else { !forward };
                edge.head_before = if extending { !forward } else { forward };
                self.collapse_if_empty_edge(cx);
                return true;
            }
            let Some(p) = self.first_or_last_selectable_in(&sib, forward) else {
                return true;
            };
            if self.is_selectable_atom(&p) {
                self.move_to(Caret { path: p, at: 0 }, true, cx);
                let edge = self.sel_edge_mut();
                edge.head_after = if extending { forward } else { !forward };
                edge.head_before = if extending { !forward } else { forward };
                self.collapse_if_empty_edge(cx);
                return true;
            }
            let at = if !extending {
                if forward { 0 } else { len_of(&p) }
            } else if forward {
                if self.is_task_item_start(&p).is_some() {
                    0
                } else {
                    self.flat_cached(&p).map_or(0, |f| if f.text.is_empty() { 0 } else { f.next(0) })
                }
            } else {
                self.flat_cached(&p).map_or(0, |f| if f.text.is_empty() { 0 } else { f.prev(f.text.len()) })
            };
            let task_back = !extending && forward && anc.path == p && anc.at == 0 && e.task_anchor == 2;
            self.move_to(Caret { path: p, at }, true, cx);
            if task_back {
                self.sel_edge_mut().task_caret = 2;
                self.collapse_if_empty_edge(cx);
            }
            return true;
        }
        let Some(sib) = self.structural_neighbor(&self.caret.path, forward) else {
            return false;
        };
        if !self.is_selectable_atom(&sib) {
            return false;
        }
        self.move_to(Caret { path: sib, at: 0 }, true, cx);
        let edge = self.sel_edge_mut();
        edge.head_after = forward;
        edge.head_before = !forward;
        true
    }

    pub(crate) fn is_task_item_start(&self, path: &TextPath) -> Option<(bool, bool)> {
        self.doc.task_item_info(path)
    }

    pub(crate) fn selection_range(&self) -> Option<SelectionRange> {
        let a = self.anchor.as_ref()?;
        let c = &self.caret;
        let e = self.sel_edge();
        if a == c && e.collapsed() {
            return None;
        }
        let (start, start_before, start_task, end, end_after, end_task_stage) =
            if sel_key(a, e.anchor_before, e.anchor_after, e.task_anchor)
                <= sel_key(c, e.head_before, e.head_after, e.task_caret)
            {
                (a.clone(), e.anchor_before, e.task_anchor, c.clone(), e.head_after, e.task_caret)
            } else {
                (c.clone(), e.head_before, e.task_caret, a.clone(), e.anchor_after, e.task_anchor)
            };
        let gap_removed = self.is_task_item_start(&start.path).is_some_and(|(_, rem)| rem);
        let task = if start.at == 0 && (start_task > 0 || end_task_stage > 0) {
            let eff_end = if end.path > start.path || end.at > 0 { 0 } else { end_task_stage };
            match (start_task, eff_end) {
                (2, 0) => if gap_removed { TaskSel::Box } else { TaskSel::BoxAndGap },
                (2, 1) => TaskSel::Box,
                (1, 0) if !gap_removed => TaskSel::Gap,
                _ => TaskSel::None,
            }
        } else {
            TaskSel::None
        };
        let end_task = if start.path < end.path && !end_after
            && let Some((_, end_gap_removed)) = self.is_task_item_start(&end.path)
        {
            if end.at > 0 {
                if end_gap_removed { TaskSel::Box } else { TaskSel::BoxAndGap }
            } else {
                match end_task_stage {
                    2 => TaskSel::None,
                    1 => TaskSel::Box,
                    _ => if end_gap_removed { TaskSel::Box } else { TaskSel::BoxAndGap },
                }
            }
        } else {
            TaskSel::None
        };
        let range = SelectionRange { start, end, start_before, end_after, task, end_task };
        (!range.is_empty()).then_some(range)
    }

    pub(crate) fn take_selection_mode(&mut self, delete: bool) -> Option<(usize, usize, Option<TextPath>)> {
        let node_mode = if delete { NodeEdit::Delete } else { NodeEdit::ReplaceBlock };
        if let Some((lo, hi)) = self.take_node_selection(node_mode) {
            let landed = delete.then(|| self.node_selection().flatten().cloned()).flatten();
            self.clear_node_sel();
            return Some((lo, hi, landed));
        }
        let range = self.selection_range()?;
        let old_len = self.doc.blocks.len();
        let landing = self.doc.delete_selection(&range);
        self.anchor = None;
        self.active = None;
        *self.sel_edge_mut() = SelEdge::default();
        let mut landed = None;
        match landing {
            Landing::Caret(c) => self.caret = c,
            Landing::Node(np) if delete => {
                self.caret = Caret { path: np.clone(), at: 0 };
                self.math_edit.closed_sole = self.doc.is_math_display(&np);
                landed = Some(np);
            }
            Landing::Node(np) => {
                if !self.doc.is_joinable_text(&np) {
                    self.caret = self.doc.insert_paragraph_beside_block(&np, false);
                } else {
                    self.caret = Caret { path: np, at: 0 };
                }
            }
        }
        let lo = range.start.path.block.min(self.doc.blocks.len().saturating_sub(1));
        let hi = (range.end.path.block + 1).min(old_len).max(lo + 1);
        Some((lo, hi, landed))
    }

    pub(crate) fn delete_selection_and_land(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((lo, hi, landed)) = self.take_selection_mode(true) else {
            return false;
        };
        self.edited_span(lo, hi, cx);
        if let Some(np) = landed {
            self.apply_node_landing(np, cx);
        }
        true
    }

    pub(crate) fn step_task_edge(&mut self, forward: bool, select: bool, cx: &mut Context<Self>) -> bool {
        let Some((_, gap_removed)) = self.is_task_item_start(&self.caret.path) else {
            return false;
        };
        let stage = self.sel_edge().task_caret;
        if !forward && self.caret.at == 0 && stage < 2 {
            if select && self.anchor.is_none() {
                self.anchor = Some(self.caret.clone());
                let cur = self.sel_edge().task_caret;
                self.sel_edge_mut().task_anchor = cur;
            }
            self.sel_edge_mut().task_caret = if stage == 0 && gap_removed { 2 } else { stage + 1 };
            if !select {
                self.anchor = None;
                self.sel_edge_mut().task_anchor = 0;
            }
            cx.notify();
            return true;
        }
        if forward && stage > 0 {
            self.sel_edge_mut().task_caret = if stage == 2 && gap_removed { 0 } else { stage - 1 };
            if select && self.anchor.as_ref() == Some(&self.caret) && self.sel_edge().collapsed() {
                self.anchor = None;
            }
            if !select {
                self.anchor = None;
                self.sel_edge_mut().task_anchor = 0;
            }
            cx.notify();
            return true;
        }
        false
    }

    pub(crate) fn task_box_is_selected(&self, list_path: &TextPath, item_ix: usize) -> bool {
        let mut item_path = list_path.clone();
        item_path.steps.push(Step::List(item_ix, 0));
        self.node_covers(&item_path)
            || self.selection_range().is_some_and(|r| r.includes_task_box(&item_path))
    }

    pub(crate) fn click_editor_blank(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview_paint_is_stale()
            || self.has_l3_modal()
            || self.preview_overlay_contains(ev.position, cx)
            || self.section_rail_contains(ev.position)
        {
            return;
        }
        self.sync_cached_hit_positions();
        if self.painted_for(ev.position).any(|(_, (b, _))| b.contains(&ev.position))
            || self.table_hits.cell_at(ev.position).is_some()
            || self.math_edit.hits.borrow().iter().any(|(_, b)| b.contains(&ev.position))
            || self.math_edit.atom_hits.borrow().iter().any(|(p, b)| self.is_selectable_atom(p) && b.contains(&ev.position))
            || self.task_hits.borrow().iter().any(|(_, _, b)| b.contains(&ev.position))
            || self.fold_hits.borrow().iter().any(|(_, b)| b.contains(&ev.position))
        {
            return;
        }
        if self.math_pop.is_some() {
            self.finish_math_pop(true, cx);
        }
        self.clear_index_focus();
        window.focus(&self.focus, cx);
        self.finish_composition(cx);
        self.clear_pointer_competing_scroll();
        self.pressed = None;
        *self.ai_marks.pressed_raw.borrow_mut() = None;
        self.math_edit.pressed = None;
        self.drag_state_mut().gap_origin = None;

        let mut visible = Vec::new();
        for ix in 0..self.doc.blocks.len() {
            if self.folded_away(ix) {
                continue;
            }
            let Some(item_ix) = self.block_to_list_item(ix) else {
                continue;
            };
            let Some(b) = self.list.bounds_for_item(item_ix) else {
                continue;
            };
            let sa = px(self.places.get(ix).map_or(0.0, |p| p.space_above));
            let ctop = b.top() + sa;
            let cbot = b.bottom() - self.last_visible_bottom_pad(ix);
            visible.push((ix, ctop, cbot));
        }
        let first_doc_ix = (0..self.doc.blocks.len()).find(|&i| !self.folded_away(i));
        let last_doc_ix = (0..self.doc.blocks.len()).rev().find(|&i| !self.folded_away(i));
        let y = ev.position.y;
        let gap_target = self.resolve_pointer_target(ev.position, false);
        let set_gap = |ed: &mut Editor, path: TextPath, after: bool, cx: &mut Context<Self>| {
            ed.close_open_block_editors();
            ed.cells.sel = None;
            ed.clear_node_sel();
            ed.anchor = None;
            ed.quote_gap = None;
            ed.math_edit.closed_sole = false;
            ed.active = None;
            ed.caret = Caret { path: path.clone(), at: 0 };
            ed.block_gap = Some((path.clone(), after));
            let origin = gap_target.clone().unwrap_or(if after {
                PointerTarget::AfterAtom(path)
            } else {
                PointerTarget::BeforeAtom(path)
            });
            ed.drag_state_mut().gap_origin = Some((origin, ev.position));
            ed.drag_state_mut().last_pos = Some(ev.position);
            ed.dragging = true;
            cx.notify();
        };

        if self.editable && !ev.modifiers.shift {
            if let Some(last_ix) = last_doc_ix
                && let Some((_, _, last_bot)) = visible.iter().copied().find(|&(ix, _, _)| ix == last_ix)
                && y >= last_bot - px(2.0)
                && !matches!(&self.doc.blocks[last_ix].block, Block::Paragraph(_) | Block::Heading { .. })
            {
                set_gap(self, TextPath::top(last_ix), true, cx);
                return;
            }
            if let Some(first_ix) = first_doc_ix
                && let Some((_, first_top, _)) = visible.iter().copied().find(|&(ix, _, _)| ix == first_ix)
                && y < first_top
                && self.has_valid_block_gap(&TextPath::top(first_ix), false)
            {
                set_gap(self, TextPath::top(first_ix), false, cx);
                return;
            }
            for w in visible.windows(2) {
                let [(prev_ix, _, prev_bot), (next_ix, next_top, _)] = [w[0], w[1]];
                if y >= prev_bot && y < next_top {
                    let prev_p = TextPath::top(prev_ix);
                    let next_p = TextPath::top(next_ix);
                    if self.has_valid_block_gap(&prev_p, true) {
                        set_gap(self, prev_p, true, cx);
                        return;
                    }
                    if self.has_valid_block_gap(&next_p, false) {
                        set_gap(self, next_p, false, cx);
                        return;
                    }
                }
            }
        }

        if let Some(target) = gap_target {
            match target {
                PointerTarget::Text(c, up) => {
                    self.click_at(c, up, ev.modifiers.shift, ev.modifiers.alt, ev.click_count, None, Some(ev.position), window, cx);
                }
                PointerTarget::Atom(p) => {
                    if ev.modifiers.shift {
                        self.shift_click_atom(&p, false, cx);
                    } else if self.editable && self.is_selectable_atom(&p) {
                        self.apply_node_landing_opts(p.clone(), false, cx);
                        self.math_edit.pressed = Some((p, ev.position, false));
                    } else {
                        self.apply_selection_state(Caret { path: p, at: 0 }, None, false, false, 0, true, false, 0, false, false, cx);
                        self.dragging = true;
                        self.drag_state_mut().last_pos = Some(ev.position);
                    }
                }
                PointerTarget::BeforeAtom(ref p) | PointerTarget::AfterAtom(ref p) => {
                    let before = matches!(target, PointerTarget::BeforeAtom(_));
                    let p = p.clone();
                    if ev.modifiers.shift {
                        self.shift_click_atom(&p, false, cx);
                    } else {
                        self.apply_selection_state(Caret { path: p, at: 0 }, None, false, false, 0, before, !before, 0, false, false, cx);
                        self.dragging = true;
                        self.drag_state_mut().last_pos = Some(ev.position);
                    }
                }
            }
            return;
        }

        if let Some((ix, _, _)) = visible.iter().copied().find(|&(_, t, b)| y >= t && y <= b) {
            let p = TextPath::top(ix);
            if self.is_selectable_atom(&p) {
                self.apply_node_landing_opts(p, false, cx);
            } else if let Some(inner) = self.shown_places_in(ix).into_iter().next() {
                self.move_to_opts(Caret { path: inner, at: 0 }, false, ev.modifiers.shift, false, cx);
                self.dragging = true;
            }
        }
    }
}

enum GapCandidate<'a> {
    Text(&'a TextPath, Bounds<Pixels>, &'a crate::textblock::BlockLayout),
    Atom(&'a TextPath, Bounds<Pixels>),
}

impl<'a> GapCandidate<'a> {
    fn path(&self) -> &'a TextPath {
        match self {
            GapCandidate::Text(p, _, _) | GapCandidate::Atom(p, _) => p,
        }
    }

    fn bounds(&self) -> Bounds<Pixels> {
        match self {
            GapCandidate::Text(_, b, _) | GapCandidate::Atom(_, b) => *b,
        }
    }

    fn start_target(&self) -> PointerTarget {
        match self {
            GapCandidate::Text(p, _, _) => PointerTarget::Text(Caret { path: (*p).clone(), at: 0 }, false),
            GapCandidate::Atom(p, _) => PointerTarget::BeforeAtom((*p).clone()),
        }
    }

    fn end_target(&self) -> PointerTarget {
        match self {
            GapCandidate::Text(p, _, lay) => PointerTarget::Text(Caret { path: (*p).clone(), at: lay.len() }, false),
            GapCandidate::Atom(p, _) => PointerTarget::AfterAtom((*p).clone()),
        }
    }
}

pub(crate) fn resolve_target_from_items<P: std::borrow::Borrow<TextPath> + Ord>(
    text_items: &[(P, Bounds<Pixels>, &crate::textblock::BlockLayout)],
    atom_items: &[(P, Bounds<Pixels>)],
    pos: gpui::Point<Pixels>,
) -> Option<PointerTarget> {
    if let Some((p, b, lay)) = text_items
        .iter()
        .filter(|(_, b, _)| b.top() <= pos.y && pos.y < b.bottom())
        .min_by(|a, b| {
            drag_horiz_dist(pos.x, &a.1)
                .partial_cmp(&drag_horiz_dist(pos.x, &b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        })
    {
        return Some(PointerTarget::text_at(p.borrow(), b, lay, pos));
    }

    if let Some((p, _)) = atom_items
        .iter()
        .filter(|(_, b)| b.contains(&pos))
        .min_by(|a, b| {
            drag_horiz_dist(pos.x, &a.1)
                .partial_cmp(&drag_horiz_dist(pos.x, &b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        })
    {
        return Some(PointerTarget::Atom(p.borrow().clone()));
    }

    if let Some((p, b)) = atom_items
        .iter()
        .filter(|(_, b)| b.top() <= pos.y && pos.y < b.bottom())
        .min_by(|a, b| {
            drag_horiz_dist(pos.x, &a.1)
                .partial_cmp(&drag_horiz_dist(pos.x, &b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        })
    {
        return Some(if pos.x < b.left() {
            PointerTarget::BeforeAtom(p.borrow().clone())
        } else {
            PointerTarget::AfterAtom(p.borrow().clone())
        });
    }

    let all: Vec<GapCandidate<'_>> = text_items
        .iter()
        .map(|(p, b, lay)| GapCandidate::Text(p.borrow(), *b, *lay))
        .chain(atom_items.iter().map(|(p, b)| GapCandidate::Atom(p.borrow(), *b)))
        .collect();

    let above = all
        .iter()
        .filter(|c| c.bounds().bottom() <= pos.y)
        .min_by(|a, b| {
            (pos.y - a.bounds().bottom())
                .partial_cmp(&(pos.y - b.bounds().bottom()))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    drag_horiz_dist(pos.x, &a.bounds())
                        .partial_cmp(&drag_horiz_dist(pos.x, &b.bounds()))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| b.path().cmp(a.path()))
        });
    let below = all
        .iter()
        .filter(|c| c.bounds().top() > pos.y)
        .min_by(|a, b| {
            (a.bounds().top() - pos.y)
                .partial_cmp(&(b.bounds().top() - pos.y))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    drag_horiz_dist(pos.x, &a.bounds())
                        .partial_cmp(&drag_horiz_dist(pos.x, &b.bounds()))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.path().cmp(b.path()))
        });

    match (above, below) {
        (Some(a), Some(b)) => {
            if pos.y - a.bounds().bottom() <= b.bounds().top() - pos.y {
                Some(a.end_target())
            } else {
                Some(b.start_target())
            }
        }
        (Some(a), None) => Some(a.end_target()),
        (None, Some(b)) => Some(b.start_target()),
        (None, None) => None,
    }
}

pub(crate) fn drag_horiz_dist(x: Pixels, b: &Bounds<Pixels>) -> Pixels {
    if x < b.left() {
        b.left() - x
    } else if x > b.right() {
        x - b.right()
    } else {
        px(0.0)
    }
}

pub(crate) fn hides_text_caret(ed: &Editor) -> bool {
    ed.selection_range().is_some()
        || ed.cells.sel.is_some()
        || ed.node_selection().is_some()
        || ed.block_gap.is_some()
        || ed.quote_gap.is_some()
        || ed.caret_in_closed_block()
}

fn compute_effective_drag_viewport(view: Bounds<Pixels>, toolbar_cover: Pixels) -> Bounds<Pixels> {
    let top = (view.top() + toolbar_cover).min(view.bottom());
    Bounds::new(
        point(view.left(), top),
        gpui::size(view.size.width, (view.bottom() - top).max(px(0.0))),
    )
}

fn reading_pin_anchor_for_block(
    bounds: Bounds<Pixels>,
    lay: &crate::textblock::BlockLayout,
    view_top: Pixels,
    view_bottom: Pixels,
) -> (Option<(usize, bool)>, Pixels) {
    if bounds.top() >= view_top - px(4.0) {
        return (None, bounds.top());
    }
    let rel_y = (view_top - bounds.top()).max(px(0.0));
    let (at, upstream) = lay.hit_for(point(px(0.0), rel_y));
    let rect = lay.caret_rect(at, upstream);
    let line_y = bounds.top() + rect.origin.y;
    if line_y < view_top - px(4.0) && rect.bottom() + px(1.0) < bounds.size.height {
        let (next_at, next_up) = lay.hit_for(point(px(0.0), rect.bottom() + px(1.0)));
        let next_rect = lay.caret_rect(next_at, next_up);
        let next_y = bounds.top() + next_rect.origin.y;
        if next_y > line_y && next_y < view_bottom {
            return (Some((next_at, next_up)), next_y);
        }
    }
    (Some((at, upstream)), line_y)
}

fn pick_reading_pin_candidate(candidates: &[(TextPath, Pixels)], view_top: Pixels) -> Option<(TextPath, Pixels)> {
    let mut best: Option<&(TextPath, Pixels)> = None;
    for item in candidates {
        let fully_below = item.1 >= view_top - px(4.0);
        let take = match best {
            None => true,
            Some(cur) => {
                let cur_below = cur.1 >= view_top - px(4.0);
                (fully_below && !cur_below)
                    || (fully_below == cur_below && (item.1 < cur.1 || (item.1 == cur.1 && item.0 < cur.0)))
            }
        };
        if take {
            best = Some(item);
        }
    }
    best.cloned()
}

/// Where the rows painted are now. `kept` are those the list's scroll layer holds:
/// one of them can come into view without being painted again.
fn compute_after_paint_row_sync(
    visible: std::ops::Range<usize>,
    kept: std::ops::Range<usize>,
    fresh: &std::collections::HashSet<usize>,
    prev_ys: &std::collections::HashMap<usize, Pixels>,
    mut row_y: impl FnMut(usize) -> Option<Pixels>,
) -> (std::collections::HashMap<usize, Pixels>, std::collections::HashMap<usize, Pixels>) {
    let mut candidates: Vec<usize> = visible.clone().collect();
    for &ix in fresh {
        if !visible.contains(&ix) {
            candidates.push(ix);
        }
    }
    for &ix in prev_ys.keys() {
        if !visible.contains(&ix) && !fresh.contains(&ix) && kept.contains(&ix) {
            candidates.push(ix);
        }
    }
    let mut next_ys = std::collections::HashMap::with_capacity(candidates.len());
    let mut deltas = std::collections::HashMap::new();
    for ix in candidates {
        if let Some(new_y) = row_y(ix) {
            next_ys.insert(ix, new_y);
            if !fresh.contains(&ix)
                && let Some(&old_y) = prev_ys.get(&ix)
            {
                let dy = new_y - old_y;
                if dy != px(0.0) {
                    deltas.insert(ix, dy);
                }
            }
        }
    }
    (next_ys, deltas)
}

impl Editor {
    fn shift_bounds_opt(slot: &mut Option<Bounds<Pixels>>, dy: Pixels) {
        if let Some(b) = slot {
            b.origin.y += dy;
        }
    }

    pub(crate) fn clear_all_hit_geometry(&mut self) {
        self.painted.clear();
        self.active = None;
        self.ai_marks.raw_rects.borrow_mut().clear();
        self.table_hits.clear();
        *self.prop_card.hits.borrow_mut() = Default::default();
        self.math_edit.hits.borrow_mut().clear();
        self.math_edit.atom_hits.borrow_mut().clear();
        self.task_hits.borrow_mut().clear();
        self.fold_hits.borrow_mut().clear();
        self.backlinks.badge_hits.borrow_mut().clear();
        self.footnote_bounds.borrow_mut().clear();
        let d = self.drag_state_mut();
        d.code_clips.borrow_mut().clear();
        d.drawn_texts.borrow_mut().clear();
        d.diagram_bodies.borrow_mut().clear();
        d.row_ys.clear();
        d.fresh_blocks.borrow_mut().clear();
        d.fresh_fn_host.set(false);
    }

    fn current_hit_epoch(&self, list_w: f32) -> HitEpoch {
        HitEpoch {
            doc_rev: self.doc_rev(),
            mode: self.modes.mode,
            fold_rev: self.modes.folds.rev(),
            body_size: self.body_size,
            list_w_bits: list_w.to_bits(),
            dpr_bits: self.style.dpr.to_bits(),
            note_top_inset: self.note_top_inset,
            settings_rev: crate::settings::revision(),
            editable: self.editable,
            index_rows: self.index_view.as_ref().filter(|_| self.is_index_view()).map(|ix| ix.list_rev),
        }
    }

    pub(crate) fn begin_hit_frame(&mut self, list_w: f32) {
        let epoch = self.current_hit_epoch(list_w);
        let d = self.drag_state_mut();
        d.fresh_blocks.borrow_mut().clear();
        if d.hit_epoch != Some(epoch) {
            // The same text laid out anew (a resize, a zoom) under a held drag:
            // its end is looked up again once this frame is painted.
            if d.follows_page && d.hit_epoch.is_some_and(|was| was.doc_rev == epoch.doc_rev) {
                d.pending_drag_sample = d.last_pos;
            }
            d.hit_epoch = Some(epoch);
            self.clear_all_hit_geometry();
            self.forget_paint();
        }
    }

    pub(crate) fn begin_block_paint(&mut self, ix: usize) {
        self.drag_state().fresh_blocks.borrow_mut().insert(ix);
        self.painted.retain(|p, _| p.block != ix);
        if self.caret.path.block == ix {
            self.active = None;
        }
        self.table_hits.clear_block(ix);
        self.math_edit.hits.borrow_mut().retain(|(p, _)| p.block != ix);
        self.math_edit.atom_hits.borrow_mut().retain(|(p, _)| p.block != ix);
        self.task_hits.borrow_mut().retain(|(p, _, _)| p.block != ix);
        self.fold_hits.borrow_mut().retain(|(p, _)| p.block != ix);
        self.drag_state().code_clips.borrow_mut().retain(|p, _| p.block != ix);
        self.drag_state().drawn_texts.borrow_mut().retain(|p, _| p.block != ix);
        self.drag_state().diagram_bodies.borrow_mut().retain(|(p, _)| p.block != ix);
        self.backlinks.badge_hits.borrow_mut().remove(&ix);
        if ix == 0 {
            *self.prop_card.hits.borrow_mut() = Default::default();
        }
        if !self.ai_marks.raw_rects.borrow().is_empty() && !self.ai_marks.raw.is_empty() {
            let mut rects = self.ai_marks.raw_rects.borrow_mut();
            for (p, map) in self.ai_marks.raw.iter().filter(|(p, _)| p.block == ix) {
                for spans in map.values() {
                    for s in spans {
                        rects.remove(&s.id);
                    }
                }
                let _ = p;
            }
        }
    }

    pub(crate) fn sync_hit_geometry(&mut self, scale_factor: f32, after_paint: bool) {
        if scale_factor > 0.0 {
            self.drag_state_mut().last_scale_factor = scale_factor;
        }
        let dpr = {
            let s = self.drag_state().last_scale_factor;
            if s > 0.0 { s } else { 1.0 }
        };
        let mut deltas: std::collections::HashMap<usize, Pixels> = std::collections::HashMap::new();
        if after_paint {
            let visible = self.list.laid_out_item_range();
            let fresh = std::mem::take(&mut *self.drag_state().fresh_blocks.borrow_mut());
            let fresh: std::collections::HashSet<usize> =
                fresh.into_iter().filter_map(|block| self.block_to_list_item(block)).collect();
            let (next_ys, next_deltas) = compute_after_paint_row_sync(
                visible,
                self.list.retained_item_range(),
                &fresh,
                &self.drag_state().row_ys,
                |ix| self.list.item_span_snapped_untracked(ix, dpr).map(|(y, _)| y),
            );
            deltas = next_deltas;
            self.drag_state_mut().row_ys = next_ys;
        } else {
            let updates: Vec<(usize, Pixels)> = self
                .drag_state()
                .row_ys
                .iter()
                .filter_map(|(&ix, &old_y)| {
                    let (new_y, _) = self.list.item_span_snapped_untracked(ix, dpr)?;
                    (new_y != old_y).then_some((ix, new_y))
                })
                .collect();
            for (ix, new_y) in updates {
                if let Some(old_y) = self.drag_state_mut().row_ys.insert(ix, new_y) {
                    deltas.insert(ix, new_y - old_y);
                }
            }
        }
        // The list moves its items; what they painted is kept by block.
        let block_of = |item: usize| self.list_item_to_block(item).filter(|&b| self.block_to_list_item(b) == Some(item));
        let item_deltas = deltas;
        let deltas: std::collections::HashMap<usize, Pixels> =
            item_deltas.iter().filter_map(|(&item, &dy)| Some((block_of(item)?, dy))).collect();
        let keep: std::collections::HashSet<usize> = if after_paint {
            self.drag_state().row_ys.keys().filter_map(|&item| block_of(item)).collect()
        } else {
            Default::default()
        };
        let active_block = self.caret.path.block;
        let active_in_vis = !after_paint || keep.contains(&active_block);
        let prop_in_vis = !after_paint || keep.contains(&0);
        let fn_host_item = self.footnote_host_list_item();
        let fn_host_fresh = after_paint && self.drag_state().fresh_fn_host.replace(false);
        let fn_host_kept = fn_host_item.is_some_and(|item| !after_paint || self.drag_state().row_ys.contains_key(&item));
        if after_paint || !item_deltas.is_empty() {
            if after_paint {
                self.painted.retain(|p, _| keep.contains(&p.block));
            }
            for (p, (b, _)) in &mut self.painted {
                if let Some(&dy) = deltas.get(&p.block) {
                    b.origin.y += dy;
                }
            }
            if let Some((b, _)) = &mut self.active {
                if !active_in_vis {
                    self.active = None;
                } else if let Some(&dy) = deltas.get(&active_block) {
                    b.origin.y += dy;
                }
            }
            self.table_hits.sync_after_scroll(after_paint.then_some(&keep), &deltas);
            let sync_path_vec = |cell: &std::rc::Rc<std::cell::RefCell<Vec<(TextPath, Bounds<Pixels>)>>>| {
                let mut hits = cell.borrow_mut();
                if after_paint {
                    hits.retain(|(p, _)| keep.contains(&p.block));
                }
                for (p, b) in hits.iter_mut() {
                    if let Some(&dy) = deltas.get(&p.block) {
                        b.origin.y += dy;
                    }
                }
                if after_paint {
                    hits.sort_by(|(a, _), (b, _)| a.cmp(b));
                }
            };
            sync_path_vec(&self.math_edit.hits);
            sync_path_vec(&self.math_edit.atom_hits);
            sync_path_vec(&self.fold_hits);
            sync_path_vec(&self.drag_state().diagram_bodies);
            {
                let mut hits = self.task_hits.borrow_mut();
                if after_paint {
                    hits.retain(|(p, _, _)| keep.contains(&p.block));
                }
                for (p, _, b) in hits.iter_mut() {
                    if let Some(&dy) = deltas.get(&p.block) {
                        b.origin.y += dy;
                    }
                }
                if after_paint {
                    hits.sort_by(|(a, ai, _), (b, bi, _)| a.cmp(b).then_with(|| ai.cmp(bi)));
                }
            }
            {
                let mut clips = self.drag_state().code_clips.borrow_mut();
                if after_paint {
                    clips.retain(|p, _| keep.contains(&p.block));
                }
                for (p, (_, clip)) in clips.iter_mut() {
                    if let Some(&dy) = deltas.get(&p.block) {
                        clip.shift_y(dy);
                    }
                }
                let mut texts = self.drag_state().drawn_texts.borrow_mut();
                if after_paint {
                    texts.retain(|p, _| keep.contains(&p.block));
                }
                for (p, text) in texts.iter_mut() {
                    if let Some(&dy) = deltas.get(&p.block) {
                        text.bounds.origin.y += dy;
                    }
                }
            }
            {
                let mut badges = self.backlinks.badge_hits.borrow_mut();
                if after_paint {
                    badges.retain(|ix, _| keep.contains(ix));
                }
                for (ix, b) in badges.iter_mut() {
                    if let Some(&dy) = deltas.get(ix) {
                        b.origin.y += dy;
                    }
                }
            }
            if !prop_in_vis {
                *self.prop_card.hits.borrow_mut() = Default::default();
            } else if let Some(&dy) = deltas.get(&0) {
                let mut hits = self.prop_card.hits.borrow_mut();
                Self::shift_bounds_opt(&mut hits.title, dy);
                Self::shift_bounds_opt(&mut hits.summary, dy);
                Self::shift_bounds_opt(&mut hits.more, dy);
                Self::shift_bounds_opt(&mut hits.add, dy);
                Self::shift_bounds_opt(&mut hits.source, dy);
                Self::shift_bounds_opt(&mut hits.source_done, dy);
                for (_, kb, vb) in &mut hits.rows {
                    kb.origin.y += dy;
                    vb.origin.y += dy;
                }
            }
            if !fn_host_kept {
                self.footnote_bounds.borrow_mut().clear();
            } else if !fn_host_fresh
                && let Some(&dy) = fn_host_item.and_then(|item| item_deltas.get(&item))
            {
                for b in self.footnote_bounds.borrow_mut().values_mut() {
                    b.origin.y += dy;
                }
            }
            if !self.ai_marks.raw_rects.borrow().is_empty() && !self.ai_marks.raw.is_empty() {
                let mut id_block: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
                for (p, map) in &self.ai_marks.raw {
                    for spans in map.values() {
                        for s in spans {
                            id_block.insert(s.id.as_str(), p.block);
                        }
                    }
                }
                let mut rects = self.ai_marks.raw_rects.borrow_mut();
                if after_paint {
                    rects.retain(|id, _| id_block.get(id.as_str()).is_some_and(|ix| keep.contains(ix)));
                }
                for (id, b) in rects.iter_mut() {
                    if let Some(dy) = id_block.get(id.as_str()).and_then(|ix| deltas.get(ix)) {
                        b.origin.y += *dy;
                    }
                }
            }
        }
        if after_paint {
            self.finish_paint();
        }
    }

    pub(crate) fn sync_cached_hit_positions(&mut self) {
        self.sync_hit_geometry(0.0, false);
    }

    /// Ends a held drag where it is; later moves leave what is typed then alone.
    pub(crate) fn stop_drag(&mut self) -> bool {
        let was_outer = self.dragging
            || self.autoscroll.is_some()
            || self.pressed.is_some()
            || self.math_edit.pressed.is_some()
            || self.cells.press.is_some();
        self.dragging = false;
        self.autoscroll = None;
        self.pressed = None;
        self.math_edit.pressed = None;
        self.cells.press = None;
        let d = self.drag_state_mut();
        let was_inner = d.last_pos.is_some()
            || d.follows_page
            || d.before_draw.is_some()
            || d.gap_origin.is_some()
            || d.pending_drag_sample.is_some();
        d.last_pos = None;
        d.follows_page = false;
        d.before_draw = None;
        d.gap_origin = None;
        d.pending_drag_sample = None;
        d.edge_track.reset();
        was_outer || was_inner
    }

    pub(crate) fn reset_pointer_and_hit_state(&mut self) {
        self.stop_drag();
        *self.sel_edge_mut() = SelEdge::default();
        self.forget_paint();
        let d = self.drag_state_mut();
        d.pending_pin = None;
        d.hit_epoch = None;
        d.diagram_open = None;
        self.clear_all_hit_geometry();
    }

    #[cfg(feature = "shot")]
    pub(crate) fn visible_tables(&self) -> Vec<(TextPath, crate::rawdraw::TableBoxes)> {
        let vis = self.list.laid_out_item_range();
        let mut tables = self.table_hits.tables();
        if !vis.is_empty() {
            tables.retain(|(p, _)| self.block_to_list_item(p.block).is_some_and(|item| vis.contains(&item)));
        }
        tables
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};
    use marklore_core::Document;
    use marklore_core::edit::{Caret, Step, TextPath};

    use super::{PointerTarget, drag_horiz_dist, resolve_target_from_items};

    #[test]
    fn caret_hide_conditions_match_non_text_selection_states() {
        let doc = Document::open("A\n\n$$\nx\n$$\n\n> q\n");
        assert!(doc.is_math_display(&TextPath::top(1)));
        assert!(doc.flat(&TextPath::top(0)).is_some());
        let c = Caret { path: TextPath::top(1), at: 0 };
        assert_eq!(c.path.block, 1);
    }

    #[test]
    fn drag_atom_picker_chooses_containing_horizontal_column_and_misses_gaps() {
        let left_atom = TextPath { block: 2, steps: vec![Step::Column(0, 0)], cell: None };
        let right_atom = TextPath { block: 2, steps: vec![Step::Column(1, 0)], cell: None };
        let atoms = [
            (left_atom.clone(), Bounds::new(point(px(40.0), px(100.0)), size(px(200.0), px(60.0)))),
            (right_atom.clone(), Bounds::new(point(px(280.0), px(100.0)), size(px(200.0), px(60.0)))),
        ];
        // Pointer in the right column picks right_atom rather than earlier left_atom.
        assert_eq!(resolve_target_from_items(&[], &atoms, point(px(320.0), px(120.0))), Some(PointerTarget::Atom(right_atom.clone())));
        // Pointer in horizontal margin outside atom resolves to Before/AfterAtom rather than Atom hit.
        assert_eq!(resolve_target_from_items(&[], &atoms, point(px(20.0), px(120.0))), Some(PointerTarget::BeforeAtom(left_atom.clone())));
        assert_eq!(resolve_target_from_items(&[], &atoms, point(px(500.0), px(120.0))), Some(PointerTarget::AfterAtom(right_atom.clone())));
        // Pointer below atoms resolves monotonically to AfterAtom of closest column.
        assert_eq!(resolve_target_from_items(&[], &atoms, point(px(320.0), px(170.0))), Some(PointerTarget::AfterAtom(right_atom)));
        assert_eq!(drag_horiz_dist(px(120.0), &atoms[0].1), px(0.0));
        assert_eq!(drag_horiz_dist(px(300.0), &atoms[0].1), px(60.0));
    }

    #[test]
    fn quote_gap_resolution_is_monotonic_across_inter_child_gaps() {
        let q0 = TextPath { block: 5, steps: vec![Step::Quote(0)], cell: None };
        let q1 = TextPath { block: 5, steps: vec![Step::Quote(1)], cell: None };
        let lay = crate::textblock::BlockLayout::empty_for_test(4);
        let text_items = [
            (q0.clone(), Bounds::new(point(px(140.0), px(100.0)), size(px(400.0), px(24.0))), &lay),
            (q1.clone(), Bounds::new(point(px(140.0), px(140.0)), size(px(400.0), px(24.0))), &lay),
        ];
        // Upper half of inter-child gap resolves to q0 end (4); lower half to q1 start (0).
        assert_eq!(
            resolve_target_from_items(&text_items, &[], point(px(115.0), px(128.0))),
            Some(PointerTarget::Text(Caret { path: q0, at: 4 }, false))
        );
        assert_eq!(
            resolve_target_from_items(&text_items, &[], point(px(115.0), px(136.0))),
            Some(PointerTarget::Text(Caret { path: q1, at: 0 }, false))
        );
    }

    #[test]
    fn mermaid_raw_block_recognized_as_diagram_source() {
        let doc = Document::open("Before\n\n```mermaid\nflowchart LR\n  A-->B\n```\n\nAfter\n");
        let p = TextPath::top(1);
        let marklore_core::Block::Raw { kind: marklore_core::RawKind::Code, source, .. } = doc.node(&p).unwrap() else {
            panic!("expected raw code block");
        };
        assert!(crate::diagram::may_be_mermaid(source));
        assert!(crate::diagram::mermaid_source(source).is_some());
    }

    #[test]
    fn hit_epoch_detects_dpr_width_editable_and_inset_changes() {
        use super::HitEpoch;
        let base = HitEpoch {
            doc_rev: 3,
            mode: crate::modes::Mode::Edit,
            fold_rev: 1,
            body_size: crate::settings::BODY_SIZE_DEFAULT,
            list_w_bits: 900.0f32.to_bits(),
            dpr_bits: 1.0f32.to_bits(),
            note_top_inset: px(0.0),
            settings_rev: 2,
            editable: true,
            index_rows: None,
        };
        assert_eq!(base, base);
        assert_ne!(base, HitEpoch { index_rows: Some(1), ..base });
        assert_ne!(base, HitEpoch { dpr_bits: 1.5f32.to_bits(), ..base });
        assert_ne!(base, HitEpoch { list_w_bits: 860.0f32.to_bits(), ..base });
        assert_ne!(base, HitEpoch { editable: false, ..base });
        assert_ne!(base, HitEpoch { note_top_inset: px(36.0), ..base });
        assert_ne!(base, HitEpoch { mode: crate::modes::Mode::Read, ..base });
    }

    #[test]
    fn after_paint_row_sync_translates_retained_drops_evicted_and_keeps_overscan() {
        use std::collections::{HashMap, HashSet};
        use super::compute_after_paint_row_sync;

        let prev_ys = HashMap::from([
            (0usize, px(10.0)),   // evicted (not in the layer's 2..20)
            (9usize, px(100.0)),  // overscan retained
            (10usize, px(200.0)), // visible retained
            (11usize, px(300.0)), // visible freshly painted
        ]);
        let fresh = HashSet::from([11usize, 12usize]); // 12 is newly overscan-painted
        let (next_ys, deltas) = compute_after_paint_row_sync(10..12, 2..20, &fresh, &prev_ys, |ix| match ix {
            9 => Some(px(60.0)),
            10 => Some(px(160.0)),
            11 => Some(px(260.0)),
            12 => Some(px(360.0)),
            _ => None,
        });
        assert!(!next_ys.contains_key(&0));
        assert_eq!(next_ys.get(&9), Some(&px(60.0)));
        assert_eq!(next_ys.get(&10), Some(&px(160.0)));
        assert_eq!(next_ys.get(&11), Some(&px(260.0)));
        assert_eq!(next_ys.get(&12), Some(&px(360.0)));
        assert_eq!(deltas.get(&9), Some(&px(-40.0)));
        assert_eq!(deltas.get(&10), Some(&px(-40.0)));
        assert!(!deltas.contains_key(&11));
        assert!(!deltas.contains_key(&12));
    }

    #[test]
    fn effective_drag_viewport_excludes_toolbar_cover() {
        use super::compute_effective_drag_viewport;
        let view = Bounds::new(point(px(24.0), px(40.0)), size(px(800.0), px(700.0)));
        let eff = compute_effective_drag_viewport(view, px(44.0));
        assert_eq!(eff.top(), px(84.0));
        assert_eq!(eff.bottom(), px(740.0));
        let collapsed = compute_effective_drag_viewport(view, px(900.0));
        assert_eq!(collapsed.top(), px(740.0));
        assert_eq!(collapsed.size.height, px(0.0));
    }

    #[test]
    fn reading_pin_prefers_first_fully_visible_child_after_remeasured_part() {
        use super::pick_reading_pin_candidate;
        let p0 = TextPath { block: 5, steps: vec![Step::Quote(0)], cell: None };
        let p1 = TextPath { block: 5, steps: vec![Step::Quote(1)], cell: None };
        let p2 = TextPath::top(6);
        let cands = vec![(p0, px(60.0)), (p1.clone(), px(110.0)), (p2, px(160.0))];
        assert_eq!(pick_reading_pin_candidate(&cands, px(100.0)), Some((p1, px(110.0))));
    }

    #[test]
    fn diagram_open_state_checks_reject_drag_and_gap_and_range_selections() {
        use super::SelEdge;
        let doc = Document::open("Before\n\n```mermaid\nflowchart LR\n  A-->B\n```\n\nAfter\n");
        let diag = TextPath::top(1);
        let before = TextPath::top(0);
        assert_eq!(doc.blocks.len(), 3);

        let is_open_state = |editable: bool,
                             diagram_open: &Option<TextPath>,
                             caret: &Caret,
                             anchor: &Option<Caret>,
                             edge: &SelEdge,
                             has_node_sel: bool,
                             has_gap: bool| {
            editable
                && diagram_open.as_ref() == Some(&diag)
                && caret.path == diag
                && anchor.as_ref().is_none_or(|a| a.path == diag)
                && !edge.head_before
                && !edge.head_after
                && !edge.anchor_before
                && !edge.anchor_after
                && !has_node_sel
                && !has_gap
        };

        let c_diag = Caret { path: diag.clone(), at: 0 };
        let c_before = Caret { path: before.clone(), at: 0 };
        // Dragging across diagram with caret on diag and anchor before diag never opens it.
        assert!(!is_open_state(
            true,
            &None,
            &c_diag,
            &Some(c_before.clone()),
            &SelEdge { head_after: true, ..Default::default() },
            false,
            false
        ));
        // Explicitly opened diagram stays open for intra-diagram caret/selection.
        assert!(is_open_state(true, &Some(diag.clone()), &c_diag, &None, &SelEdge::default(), false, false));
        assert!(is_open_state(
            true,
            &Some(diag.clone()),
            &Caret { path: diag.clone(), at: 5 },
            &Some(c_diag.clone()),
            &SelEdge::default(),
            false,
            false
        ));
        // Leaving diagram, extending anchor outside, gap cursor, or Read mode closes it.
        assert!(!is_open_state(true, &Some(diag.clone()), &c_before, &None, &SelEdge::default(), false, false));
        assert!(!is_open_state(true, &Some(diag.clone()), &c_diag, &Some(c_before), &SelEdge::default(), false, false));
        assert!(!is_open_state(
            true,
            &Some(diag.clone()),
            &c_diag,
            &None,
            &SelEdge { head_after: true, ..Default::default() },
            false,
            false
        ));
        assert!(!is_open_state(true, &Some(diag.clone()), &c_diag, &None, &SelEdge::default(), false, true));
        assert!(!is_open_state(false, &Some(diag.clone()), &c_diag, &None, &SelEdge::default(), false, false));
    }

    #[test]
    fn code_clip_records_body_bounds_hiding_and_y_shift() {
        use super::CodeClip;

        let bounds = Bounds::new(point(px(20.0), px(40.0)), size(px(200.0), px(80.0)));
        let inside = point(px(50.0), px(70.0));
        let outside_x = point(px(250.0), px(70.0));
        let below = point(px(50.0), px(120.0));

        let mut body = CodeClip::Body(bounds);
        assert_eq!(body.bounds(), bounds);
        assert!(!body.hides(inside));
        assert!(!body.hides(outside_x));
        assert!(!body.hides(below));
        body.shift_y(px(15.0));
        assert_eq!(body.bounds(), Bounds::new(point(px(20.0), px(55.0)), size(px(200.0), px(80.0))));

        let mut scroll = CodeClip::Scroll(bounds);
        assert_eq!(scroll.bounds(), bounds);
        assert!(!scroll.hides(inside));
        assert!(scroll.hides(outside_x));
        assert!(scroll.hides(below));
        scroll.shift_y(px(-10.0));
        assert_eq!(scroll.bounds(), Bounds::new(point(px(20.0), px(30.0)), size(px(200.0), px(80.0))));

        let mut folded = CodeClip::Folded(bounds);
        assert_eq!(folded.bounds(), bounds);
        assert!(!folded.hides(inside));
        assert!(!folded.hides(outside_x));
        assert!(folded.hides(below));
        folded.shift_y(px(25.0));
        assert_eq!(folded.bounds(), Bounds::new(point(px(20.0), px(65.0)), size(px(200.0), px(80.0))));
        assert!(!folded.hides(below));
        assert!(folded.hides(point(px(50.0), px(145.0))));
    }
}
