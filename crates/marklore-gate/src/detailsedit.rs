//! Editable `<details>` folds (`Block::Details`, `marklore_core::details`) in
//! the gate; how they are drawn is in `blockdraw.rs`. A click on the marker
//! folds or unfolds; a folded body is not drawn and arrows pass over it; Down
//! from the summary goes into the body, opening it; the caret coming into a
//! folded body opens it.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, MouseButton, Window, div, px};
#[cfg(feature = "shot")]
use gpui::{Pixels, Point};
#[cfg(feature = "shot")]
use marklore_core::Block;
use marklore_core::edit::{Caret, Flat, Step, TextPath};

use crate::editor::Editor;
use crate::textblock::TextBlock;

fn in_fold(p: &TextPath) -> bool {
    p.steps.iter().any(|s| matches!(s, Step::Details(_)))
}

pub(crate) fn details_shadow(amount: f32) -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: gpui::black().opacity(amount * 10.0 / 255.0),
        offset: gpui::point(px(0.0), px(2.0 * amount)),
        blur_radius: px(9.0 * amount),
        spread_radius: px(0.0),
        inset: false,
    }]
}

pub(crate) fn caret_in_details(caret: &TextPath, fold_path: &TextPath) -> bool {
    caret.block == fold_path.block
        && caret.steps.len() > fold_path.steps.len()
        && caret.steps.starts_with(&fold_path.steps)
}

fn note_raw_texts_for(
    table_hits: &crate::rawdraw::TableHits,
    version: crate::rawdraw::RawVersion,
    ref_defs: &std::sync::Arc<marklore_core::refdefs::RefDefs>,
    raw_path: &TextPath,
    kind: marklore_core::RawKind,
    source: &str,
) -> Rc<marklore_core::rawview::RawTexts> {
    crate::rawdraw::note_raw_texts(table_hits, raw_path, version, kind, || {
        marklore_core::Document::read_raw_texts_with_refs(ref_defs, kind, source)
    })
}

impl Editor {
    /// A click on a fold's marker (or summary text in Read mode): folded or
    /// unfolded (`details.js` `handleClickOn`). Collapsing while the caret,
    /// anchor, node selection, or an open block editor lies inside the body
    /// moves the caret onto the fold's summary and clears the hidden state.
    pub(crate) fn toggle_fold(&mut self, fold_path: &TextPath, cx: &mut Context<Self>) {
        let Some(was_folded) = self.doc.fold(fold_path).map(|f| f.folded) else { return };
        let next_folded = !was_folded;
        if !self.doc.set_folded(fold_path, next_folded) {
            return;
        }
        self.forget_fold_rows(fold_path.block);
        if next_folded {
            self.clear_folded_image(cx);
        }
        let raw_open = next_folded.then(|| self.raw_block_open()).flatten();
        if next_folded
            && fold_hides_focus_with(
                [
                    Some(&self.caret.path),
                    self.anchor.as_ref().map(|a| &a.path),
                    self.node_selected(),
                    raw_open.as_ref(),
                    self.math_edit.open.as_ref(),
                    self.drag_state().diagram_open.as_ref(),
                    self.cells.sel.as_ref().map(|s| &s.table),
                    self.block_gap.as_ref().map(|(p, _)| p),
                ],
                |p| self.is_folded_away_cached(p),
            )
        {
            let mut summary_path = fold_path.clone();
            summary_path.steps.push(Step::Details(0));
            self.anchor = None;
            self.caret = Caret { path: summary_path, at: 0 };
            self.active = None;
            self.cells.sel = None;
            self.math_edit.closed_sole = false;
            self.quote_gap = None;
            self.block_gap = None;
            self.clear_node_sel();
            self.close_open_block_editors();
        }
        let actual_folded = self.doc.fold(fold_path).is_some_and(|f| f.folded);
        let owner = cx.entity_id();
        if actual_folded != was_folded {
            let viewport_h = self
                .viewport_h
                .max(f32::from(self.list.viewport_bounds().size.height))
                .max(crate::motion::FOLD_SHORT_PX);
            crate::motion::fold_set_anchor(owner, fold_path.block);
            crate::motion::fold_start(
                owner,
                self.doc_rev(),
                self.modes.mode as u8,
                crate::motion::FoldKey::Details(fold_path.clone()),
                !actual_folded,
                fold_path.block,
                fold_path.block..fold_path.block + 1,
                0.0,
                None,
                viewport_h,
                crate::motion::enabled(cx),
            );
        }
        // The fold motion anchors the summary row (fold_set_anchor), so no reading pin here.
        self.note_height_row(fold_path.block, false);
        cx.notify();
    }

    /// The caret in a folded body opens the fold (each frame, as Electron's
    /// plugin does on each transaction: keys, clicks, find, undo).
    pub(crate) fn reveal_caret_fold(&mut self) {
        let p = self.caret.path.clone();
        if in_fold(&p) && self.reveal_folds_cached(&p) {
            self.undo.sync_block(&self.doc, p.block, self.doc.edit_rev());
            if let Some(owner) = self.modes.folds.owner_id() {
                for (i, s) in p.steps.iter().enumerate() {
                    if matches!(s, Step::Details(_)) {
                        let anc = TextPath { block: p.block, steps: p.steps[..i].to_vec(), cell: None };
                        crate::motion::fold_cancel(owner, &crate::motion::FoldKey::Details(anc));
                    }
                }
            }
            self.note_height_row(p.block, true);
        }
    }

    /// Like `try_leave_block`, using shown places so a folded `<details>`
    /// leaves onto a gap cursor at its boundary without entering hidden blocks.
    pub(crate) fn try_leave_details_block(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let here = &self.caret.path;
        if here.cell.is_some()
            || (here.is_quote() && here.quote_root().steps.is_empty())
            || !in_fold(here)
        {
            return false;
        }
        let top = TextPath::top(here.block);
        if !marklore_core::details::is_at_shown_block_edge(&self.doc, here, forward)
            || !self.has_valid_block_gap(&top, forward)
            || self.source_beside(&top, forward)
        {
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

    pub(crate) fn cancel_details_motion_if_summary(&mut self, path: &TextPath) {
        if marklore_core::details::is_details_summary(&self.doc, path)
            && let Some(owner) = self.modes.folds.owner_id()
        {
            let fold_path = TextPath {
                block: path.block,
                steps: path.steps[..path.steps.len() - 1].to_vec(),
                cell: None,
            };
            crate::motion::fold_cancel(owner, &crate::motion::FoldKey::Details(fold_path));
        }
    }

    /// Enter on a paragraph containing only `<details>`: converts into an empty
    /// fold with the caret in its summary.
    pub(crate) fn try_enter_details(&mut self, cx: &mut Context<Self>) -> bool {
        if !marklore_core::rules::is_details_marker(&self.doc, &self.caret) {
            return false;
        }
        self.checkpoint_isolated();
        let caret = self.caret.clone();
        let Some(rule) = self.doc.mutate_opt(|d| marklore_core::rules::enter_details(d, &caret)) else {
            return false;
        };
        self.caret = rule.caret;
        self.edited_span(rule.lo, rule.old_hi, cx);
        true
    }

    /// Toggles the saved `open` attribute on `fold_path` (context menu `默认展开`).
    pub(crate) fn toggle_details_default_open(&mut self, fold_path: TextPath, cx: &mut Context<Self>) {
        if !self.editable || self.marked.is_some() {
            return;
        }
        let snap = self.snapshot();
        if self.doc.mutate_if(|d| d.toggle_details_open(&fold_path)) {
            self.push_undo(snap);
            self.edited(fold_path.block, cx);
        }
    }

    /// The caret's places in top-level block `block`, without those in a
    /// folded body (the browser's caret passes over what is not shown).
    pub(crate) fn shown_places_in(&self, block: usize) -> Vec<TextPath> {
        let mut v = self.doc.places_in(block);
        let top = TextPath::top(block);
        if self.is_raw_block_open(&top) && !v.contains(&top) {
            v.push(top);
        }
        if v.iter().any(in_fold) {
            v.retain(|p| !self.is_folded_away_cached(p));
        }
        v
    }

    /// The text blocks of top-level block `block` that are shown.
    pub(crate) fn shown_text_paths_in(&self, block: usize) -> Vec<TextPath> {
        let mut v = self.doc.text_paths_in(block);
        let top = TextPath::top(block);
        if self.is_raw_block_open(&top) && !v.contains(&top) {
            v.push(top);
        }
        if v.iter().any(in_fold) {
            v.retain(|p| !self.is_folded_away_cached(p));
        }
        v
    }

    pub(crate) fn raw_block_open(&self) -> Option<TextPath> {
        if !self.doc.has_open_raw_block_id() {
            return None;
        }
        if self.is_raw_block_open(&self.caret.path) {
            return Some(self.caret.path.clone());
        }
        self.doc.open_raw_block_with(|rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn is_raw_block_open(&self, path: &TextPath) -> bool {
        self.doc.is_raw_block_open_with(path, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn set_raw_block_open(&mut self, path: Option<TextPath>) {
        if let Some(old) = self.raw_block_open() && old.block < self.list.item_count() {
            self.note_height_row(old.block, false);
        }
        let version = self.raw_version();
        let ref_defs = std::sync::Arc::clone(self.doc.ref_defs_arc());
        let table_hits = &self.table_hits;
        self.doc.set_open_raw_block_with(path, |rp, kind, source| {
            note_raw_texts_for(table_hits, version, &ref_defs, rp, kind, source)
        });
    }

    pub(crate) fn clear_raw_block_open(&mut self) {
        self.set_raw_block_open(None);
    }

    pub(crate) fn open_raw_block(&mut self, path: TextPath, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable || !self.is_local_raw_block_cached(&path) {
            return;
        }
        if !self.is_raw_block_open(&path) {
            self.close_raw_block_quiet();
        }
        self.set_raw_block_open(Some(path.clone()));
        let at = self.flat_cached(&path).map_or(0, |f| f.text.len());
        self.stored_marks = None;
        self.anchor = None;
        self.caret = Caret { path: path.clone(), at };
        self.active = None;
        self.upstream = false;
        window.focus(&self.focus, cx);
        if path.block < self.list.item_count() {
            self.note_height_row(path.block, false);
        }
        self.request_reveal();
        cx.notify();
    }

    /// The source of the footnote at `path` closes: what was typed below its
    /// first paragraph is indented, outside history as the redrawing of an
    /// inline formula, so that it reads back as part of the footnote.
    fn close_footnote_source(&mut self, path: &TextPath) {
        if !self.doc.mutate_if(|d| d.close_footnote_def(path)) {
            return;
        }
        self.bump_rev_keep_redo();
        self.caret = self.sanitize_caret_cached(self.caret.clone());
        self.anchor = self.anchor.take().and_then(|a| self.sanitize_anchor_cached(a));
        self.active = None;
        self.undo.sync_block(&self.doc, path.block, self.doc.edit_rev());
        self.refresh_dirty(&self.written_text());
    }

    pub(crate) fn commit_open_footnote(&mut self) {
        if self.raw_block_open().is_some_and(|p| self.doc.is_footnote_def(&p)) {
            self.close_raw_block_quiet();
        }
    }

    /// Closes the open source of a raw block that stays the block it is.
    pub(crate) fn leave_raw_block(&mut self) {
        let open = self.raw_block_open();
        self.doc.set_open_raw_block(None);
        if let Some(open) = open {
            if open.block < self.list.item_count() {
                self.note_height_row(open.block, false);
            }
            self.close_footnote_source(&open);
        }
    }

    /// The note's text as it is once the footnote whose source is open has
    /// closed; `None` when that changes nothing.
    pub(crate) fn pending_footnote_note_text(&self) -> Option<String> {
        let open = self.raw_block_open()?;
        // Asked at every change: the note is copied only when it matters.
        if !self.doc.footnote_def_changes_on_close(&open) {
            return None;
        }
        let mut closed = self.doc.clone();
        closed.close_footnote_def(&open).then(|| closed.save())
    }

    /// Closes any open raw-block buffer and reclassifies it if syntax edits
    /// changed its kind (e.g. a broken footnote definition becomes a paragraph).
    pub(crate) fn close_raw_block_quiet(&mut self) -> bool {
        let open = self.raw_block_open();
        self.doc.set_open_raw_block(None);
        let Some(old) = open else {
            return false;
        };
        if old.block < self.list.item_count() {
            self.note_height_row(old.block, false);
        }
        let Some((lo, old_hi, delta)) = self.doc.mutate_opt(|d| d.reclassify_raw_block(&old)) else {
            self.close_footnote_source(&old);
            return false;
        };
        self.bump_rev();
        let adjust = |c: &mut Caret| {
            if c.path.steps.is_empty() && c.path.block == old.block {
                c.path = TextPath::top(lo.min(self.doc.blocks.len().saturating_sub(1)));
            } else if c.path.block > old.block {
                c.path.block = (c.path.block as isize + delta).max(0) as usize;
            }
        };
        adjust(&mut self.caret);
        self.caret = self.sanitize_caret_cached(self.caret.clone());
        if let Some(mut a) = self.anchor.take() {
            adjust(&mut a);
            self.anchor = self.sanitize_anchor_cached(a);
        }
        if delta != 0 {
            let new_span = (old_hi as isize - lo as isize + delta).max(0) as usize;
            self.list.splice(lo..old_hi.min(self.list.item_count()), new_span);
        } else if lo < self.list.item_count() {
            self.note_height_row(lo, false);
        }
        self.active = None;
        self.undo.sync_span(&self.doc, lo, old_hi, old_hi.saturating_add_signed(delta), self.doc.edit_rev());
        self.sync_heights_for_ref_defs();
        self.footnotes = std::sync::Arc::new(marklore_core::footnotes::FootnoteIndex::build(&self.doc));
        self.footnotes_rev = self.doc_rev();
        self.invalidate_places_cache();
        self.refresh_dirty(&self.written_text());
        true
    }

    pub(crate) fn exit_raw_block(&mut self, insert_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.raw_block_open() else {
            return;
        };
        let reclassified = self.close_raw_block_quiet();
        self.stored_marks = None;
        self.anchor = None;
        self.active = None;
        self.upstream = false;
        if !reclassified {
            if insert_after {
                self.checkpoint_isolated();
                self.caret = self.doc.mutate(|d| d.insert_paragraph_beside_block(&old, true));
                self.edited(old.block, cx);
                window.focus(&self.focus, cx);
                return;
            }
            if let Some(next) = (old.block + 1..self.doc.blocks.len())
                .find_map(|b| self.doc.text_paths_in(b).into_iter().next())
            {
                self.caret = Caret { path: next, at: 0 };
            } else if self.has_valid_block_gap(&old, true) {
                self.cells.sel = None;
                self.clear_node_sel();
                self.quote_gap = None;
                self.caret = Caret { path: old.clone(), at: 0 };
                self.block_gap = Some((old, true));
            } else {
                self.apply_node_landing(old, cx);
            }
        }
        window.focus(&self.focus, cx);
        self.request_reveal();
        cx.notify();
    }

    pub(crate) fn render_open_raw_block(
        &self,
        this: &Entity<Editor>,
        path: &TextPath,
        source: &str,
    ) -> AnyElement {
        let s = &self.style;
        let p = crate::theme::palette();
        let mut raw_style = s.clone();
        raw_style.font = s.mono.clone();
        raw_style.size = s.size * 0.85;
        raw_style.line_height = 1.6;
        raw_style.color = p.reading_ink;
        let flat = Flat::from_code(source);
        let text = TextBlock::new(this.clone(), path.clone(), raw_style)
            .with_flat(flat)
            .as_code(Rc::new(Vec::new()));
        div()
            .w_full()
            .rounded(px(7.0))
            .border_1()
            .border_color(p.line)
            .bg(p.panel)
            .px(px(12.0))
            .py(px(10.0))
            .child(text)
            .into_any_element()
    }

    pub(crate) fn touches_raw_html_slot(&self) -> bool {
        self.raw_html_slot_cached(&self.caret.path).is_some()
            || self.anchor.as_ref().is_some_and(|a| self.raw_html_slot_cached(&a.path).is_some())
    }

    pub(crate) fn raw_version(&self) -> crate::rawdraw::RawVersion {
        crate::rawdraw::RawVersion::with_edit(self.doc_rev(), self.doc.edit_rev(), &self.doc)
    }

    /// Cached reading of any raw block at `raw_path` (including HTML image lines),
    /// keyed by `(RawVersion, RawKind)` and path without hashing or copying `source`.
    pub(crate) fn raw_texts_any(
        &self,
        raw_path: &TextPath,
        kind: marklore_core::RawKind,
        source: &str,
    ) -> Rc<marklore_core::rawview::RawTexts> {
        note_raw_texts_for(&self.table_hits, self.raw_version(), self.doc.ref_defs_arc(), raw_path, kind, source)
    }

    /// Cached reading of the raw block at `raw_path` (excluding front matter,
    /// index runs, rules, and HTML image lines).
    pub(crate) fn raw_texts_cached(&self, raw_path: &TextPath) -> Option<Rc<marklore_core::rawview::RawTexts>> {
        self.doc.raw_texts_with(raw_path, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn raw_html_slots_cached(&self, raw_path: &TextPath) -> Option<Rc<marklore_core::rawview::RawTexts>> {
        self.doc.raw_html_slots_with(raw_path, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn raw_html_slot_cached(&self, p: &TextPath) -> Option<(TextPath, usize)> {
        self.doc.raw_html_slot_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn raw_html_slot_info_cached(&self, p: &TextPath) -> Option<(TextPath, usize, marklore_core::rawview::HtmlTextSlot)> {
        self.doc.raw_html_slot_info_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn raw_html_has_text_slots_cached(&self, raw_path: &TextPath) -> bool {
        self.doc.raw_html_has_text_slots_with(raw_path, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn is_html_image_line_cached(&self, p: &TextPath) -> bool {
        self.doc.is_html_image_line_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn is_raw_html_atom_cached(&self, p: &TextPath) -> bool {
        self.doc.is_raw_html_atom_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn is_raw_html_block_cached(&self, p: &TextPath) -> bool {
        self.doc.is_raw_html_block_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn is_local_raw_block_cached(&self, p: &TextPath) -> bool {
        self.doc.is_local_raw_block_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn cell_path_cached(&self, p: &TextPath) -> Option<TextPath> {
        self.doc.cell_path_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn code_shown_at_cached(&self, p: &TextPath) -> Option<marklore_core::codeblock::CodeShown> {
        self.doc.code_shown_at_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn is_folded_away_cached(&self, p: &TextPath) -> bool {
        self.doc.is_folded_away_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn reveal_folds_cached(&mut self, p: &TextPath) -> bool {
        let version = self.raw_version();
        let ref_defs = std::sync::Arc::clone(self.doc.ref_defs_arc());
        let table_hits = &self.table_hits;
        self.doc.reveal_folds_with(p, |rp, kind, source| {
            note_raw_texts_for(table_hits, version, &ref_defs, rp, kind, source)
        })
    }

    pub(crate) fn flat_cached(&self, p: &TextPath) -> Option<Flat> {
        self.doc.flat_with(p, |rp, kind, source| self.raw_texts_any(rp, kind, source))
    }

    pub(crate) fn sanitize_caret_cached(&self, caret: Caret) -> Caret {
        crate::editor::sanitize_caret_with(&self.doc, caret, |p| self.flat_cached(p))
    }

    pub(crate) fn sanitize_anchor_cached(&self, mut anchor: Caret) -> Option<Caret> {
        if let Some(f) = self.flat_cached(&anchor.path) {
            anchor.at = f.text.floor_char_boundary(anchor.at);
            return Some(anchor);
        }
        (anchor.path.cell.is_none() && self.doc.node(&anchor.path).is_some())
            .then_some(Caret { path: anchor.path, at: 0 })
    }

    pub(crate) fn raw_editor(&self, this: &Entity<Editor>, path: &TextPath) -> Option<crate::rawdraw::html::RawEditor> {
        if self.is_raw_block_open(path) {
            return None;
        }
        self.raw_texts_cached(path)?;
        let selectable = self.raw_html_has_text_slots_cached(path);
        let active = if self.editable {
            self.raw_html_slot_info_cached(&self.caret.path)
                .filter(|(rp, _, _)| rp == path)
                .map(|(_, _, info)| {
                    let mut ids: Vec<usize> = info.enclosing_details.iter().map(|&(ix, _)| ix).collect();
                    if let Some((ix, _)) = info.details_summary
                        && !ids.contains(&ix)
                    {
                        ids.push(ix);
                    }
                    ids
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Some(crate::rawdraw::html::RawEditor {
            editor: this.clone(),
            raw_path: path.clone(),
            paint_rev: self.doc_rev(),
            selectable,
            active: Rc::new(active),
            fold_hits: self.fold_hits.clone(),
            drawn: self.drawn_texts_sink(),
        })
    }

    pub(crate) fn toggle_html_details(&mut self, raw_path: &TextPath, detail_index: usize, default_open: bool, cx: &mut Context<Self>) {
        let now_open = self.doc.toggle_html_details(raw_path, detail_index, default_open);
        self.undo.sync_block(&self.doc, raw_path.block, self.doc.edit_rev());
        self.modes.folds.changed();
        self.forget_paint();
        if !now_open && (self.is_folded_away_cached(&self.caret.path) || self.anchor.as_ref().is_some_and(|a| self.is_folded_away_cached(&a.path))) {
            let summary = self
                .raw_html_slots_cached(raw_path)
                .and_then(|texts| texts.slots.iter().position(|s| s.details_summary.is_some_and(|(ix, _)| ix == detail_index)))
                .map(|slot| marklore_core::doc::Document::raw_html_path(raw_path, slot))
                .unwrap_or_else(|| raw_path.clone());
            self.anchor = None;
            self.caret = Caret { path: summary, at: 0 };
            self.active = None;
        }
        self.note_height_row(raw_path.block, false);
        cx.notify();
    }

    pub(crate) fn wrap_clickable_raw_html(
        &self,
        this: &Entity<Editor>,
        path: &TextPath,
        el: AnyElement,
    ) -> AnyElement {
        if !self.is_raw_html_block_cached(path) {
            return el;
        }
        let has_slots = self.raw_html_has_text_slots_cached(path);
        let (ed, click_path, paint_rev) = (this.clone(), path.clone(), self.doc_rev());
        div()
            .w_full()
            .when(self.editable && !has_slots, |d| d.cursor(gpui::CursorStyle::PointingHand))
            .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                cx.stop_propagation();
                ed.update(cx, |e, cx| {
                    if e.preview_hit_is_stale(paint_rev) {
                        return;
                    }
                    if has_slots {
                        e.sync_cached_hit_positions();
                        let hits_child = e.painted_for(ev.position).any(|(_, (b, _))| b.contains(&ev.position))
                            || e.fold_hits.borrow().iter().any(|(_, b)| b.contains(&ev.position));
                        if hits_child || !e.editable {
                            return;
                        }
                    }
                    e.press_atom_block(&click_path, ev, window, cx);
                });
            })
            .child(el)
            .into_any_element()
    }
}

/// The middle of the marker of the fold whose summary holds `needle`
/// (`click-fold` in scripts).
#[cfg(feature = "shot")]
pub(crate) fn marker_point(ed: &Editor, needle: &str) -> Result<Point<Pixels>, String> {
    let target = ed
        .doc
        .text_paths()
        .into_iter()
        .find(|p| {
            matches!(p.steps.last(), Some(Step::Details(0)))
                && ed.flat_cached(p).is_some_and(|f| f.text.contains(needle))
        })
        .filter(|p| ed.painted.contains_key(p))
        .map(|p| TextPath { block: p.block, steps: p.steps[..p.steps.len() - 1].to_vec(), cell: None })
        .or_else(|| {
            let mut keys: Vec<TextPath> = ed
                .painted
                .keys()
                .filter(|p| {
                    ed.raw_html_slot_info_cached(p)
                        .is_some_and(|(_, _, info)| info.details_summary.is_some() && info.flat.text.contains(needle))
                })
                .cloned()
                .collect();
            keys.sort();
            keys.into_iter().next()
        })
        .ok_or_else(|| format!("no painted fold's summary holds {needle:?}"))?;
    ed.fold_hits
        .borrow()
        .iter()
        .find(|(p, _)| p == &target)
        .map(|(_, b)| b.center())
        .ok_or_else(|| format!("the marker of fold {}{:?} is not painted", target.block, target.steps))
}

/// Every fold and whether it is folded (`folds` in scripts).
#[cfg(feature = "shot")]
pub(crate) fn folds_state(ed: &Editor) -> String {
    fn walk(b: &Block, p: &TextPath, out: &mut Vec<String>) {
        match b {
            Block::Details { fold, children } => {
                out.push(format!("{}{:?} {}", p.block, p.steps, if fold.folded { "folded" } else { "open" }));
                for (i, c) in children.iter().enumerate() {
                    let mut q = p.clone();
                    q.steps.push(Step::Details(i));
                    walk(c, &q, out);
                }
            }
            Block::Quote(children) => {
                for (i, c) in children.iter().enumerate() {
                    let mut q = p.clone();
                    q.steps.push(Step::Quote(i));
                    walk(c, &q, out);
                }
            }
            Block::List { items, .. } => {
                for (i, it) in items.iter().enumerate() {
                    for (c, b) in it.blocks.iter().enumerate() {
                        let mut q = p.clone();
                        q.steps.push(Step::List(i, c));
                        walk(b, &q, out);
                    }
                }
            }
            Block::Columns(cols) => {
                for (ci, col) in cols.iter().enumerate() {
                    for (bi, b) in col.blocks.iter().enumerate() {
                        let mut q = p.clone();
                        q.steps.push(Step::Column(ci, bi));
                        walk(b, &q, out);
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for (k, e) in ed.doc.blocks.iter().enumerate() {
        walk(&e.block, &TextPath::top(k), &mut out);
    }
    out.join(" | ")
}

pub(crate) fn fold_path_of_summary(path: &TextPath) -> Option<TextPath> {
    if path.cell.is_none() && matches!(path.steps.last(), Some(Step::Details(0))) {
        Some(TextPath {
            block: path.block,
            steps: path.steps[..path.steps.len() - 1].to_vec(),
            cell: None,
        })
    } else {
        None
    }
}

pub(crate) fn details_fold_of_summary(doc: &marklore_core::Document, path: &TextPath) -> Option<TextPath> {
    fold_path_of_summary(path).filter(|fold| doc.fold(fold).is_some())
}

fn fold_hides_focus_with<'a>(
    paths: impl IntoIterator<Item = Option<&'a TextPath>>,
    mut is_folded_away: impl FnMut(&TextPath) -> bool,
) -> bool {
    paths.into_iter().flatten().any(|p| is_folded_away(p))
}

#[cfg(test)]
fn fold_hides_focus<'a>(
    doc: &marklore_core::Document,
    paths: impl IntoIterator<Item = Option<&'a TextPath>>,
) -> bool {
    fold_hides_focus_with(paths, |p| doc.is_folded_away(p))
}

/// Whether pressing Tab / Shift+Tab from the editor should move focus into the
/// frontmatter property card (`true` in Read mode whenever targets exist, and
/// in Edit mode outside table cells, list items, and code/raw blocks).
pub(crate) fn should_tab_enter_prop_card(
    editable: bool,
    in_cell: bool,
    in_list: bool,
    in_raw_or_code: bool,
    has_prop_targets: bool,
) -> bool {
    has_prop_targets && (!editable || (!in_cell && !in_list && !in_raw_or_code))
}

impl Editor {
    /// Moves keyboard focus from the editor body into the frontmatter property
    /// card (`first` target on Tab, `last` target on Shift+Tab).
    pub(crate) fn enter_prop_card_from_editor(
        &mut self,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.prop_card.source_open.is_some() || self.prop_card.editing.is_some() {
            return false;
        }
        let order = self.prop_focus_order(0);
        let target = if back { order.last().cloned() } else { order.first().cloned() };
        let Some(target) = target else {
            return false;
        };
        self.focus_prop_card(Some(target), window, cx).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_in_details_checks_enclosing_folds() {
        let top = TextPath::top(2);
        let sum = TextPath { block: 2, steps: vec![Step::Details(0)], cell: None };
        let body = TextPath { block: 2, steps: vec![Step::Details(1)], cell: None };
        let nested = TextPath { block: 2, steps: vec![Step::Details(2)], cell: None };
        let inner_body = TextPath { block: 2, steps: vec![Step::Details(2), Step::Details(1)], cell: None };
        assert!(caret_in_details(&sum, &top));
        assert!(caret_in_details(&body, &top));
        assert!(caret_in_details(&inner_body, &top));
        assert!(caret_in_details(&inner_body, &nested));
        assert!(!caret_in_details(&top, &top));
        assert!(!caret_in_details(&body, &nested));
        assert_eq!(fold_path_of_summary(&sum), Some(top));
        assert_eq!(fold_path_of_summary(&body), None);
        assert_eq!(fold_path_of_summary(&TextPath { block: 2, steps: vec![Step::Details(0)], cell: Some((0, 0)) }), None);
    }

    #[test]
    fn tab_prop_card_entry_policy() {
        assert!(should_tab_enter_prop_card(false, false, false, false, true));
        assert!(should_tab_enter_prop_card(false, true, true, true, true));
        assert!(should_tab_enter_prop_card(true, false, false, false, true));
        assert!(!should_tab_enter_prop_card(true, true, false, false, true));
        assert!(!should_tab_enter_prop_card(true, false, true, false, true));
        assert!(!should_tab_enter_prop_card(true, false, false, true, true));
        assert!(!should_tab_enter_prop_card(false, false, false, false, false));
        assert!(!should_tab_enter_prop_card(true, false, false, false, false));
    }

    #[test]
    fn fold_hides_focus_catches_node_raw_math_and_cell_selection() {
        let mut doc = marklore_core::Document::open(
            "Before.\n\n<details open>\n<summary>Outer</summary>\n\n<details>\n<summary>Inner</summary>\n\nSecret.\n\n</details>\n\n</details>\n",
        );
        let outside = TextPath::top(0);
        let hidden = TextPath { block: 1, steps: vec![Step::Details(1)], cell: None };
        assert!(!fold_hides_focus(&doc, [Some(&outside), Some(&hidden)]));
        assert!(doc.set_folded(&TextPath::top(1), true));
        assert!(fold_hides_focus(&doc, [Some(&outside), Some(&hidden)]));
        assert!(!fold_hides_focus(&doc, [Some(&outside), None]));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_second_paragraph_typed_in_a_footnote_stays_in_it() {
        let source = "Text[^n].\n\n[^n]: one\n";
        let closed = "Text[^n].\n\n[^n]: one\n\n    two\n";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let style = crate::editor::state_tests::test_style();
            Editor::from_text("footnote.md".into(), source.to_string(), None, style, "test", 18, Default::default(), cx)
        });
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let note = TextPath::top(1);
            e.set_mode(crate::modes::Mode::Edit, w, cx);
            e.open_raw_block(note.clone(), w, cx);
            e.paste_text("\n\ntwo", cx);
            assert_eq!(e.doc.save(), "Text[^n].\n\n[^n]: one\n\ntwo\n", "as typed while it is open");
            assert_eq!(e.note_text(), closed, "saved while it is open");
            e.move_to(Caret { path: TextPath::top(0), at: 0 }, false, cx);
            assert_eq!(e.doc.save(), closed);
            e.undo(&crate::editor::Undo, w, cx);
            assert_eq!(e.doc.save(), source);
            e.redo(&crate::editor::Redo, w, cx);
            assert_eq!(e.doc.save(), closed);

            // Leaving the tab closes it as well.
            e.open_raw_block(note, w, cx);
            e.paste_text("\n\nthree", cx);
            e.leave_tab(w, cx);
            assert_eq!(e.doc.save(), "Text[^n].\n\n[^n]: one\n\n    two\n\n    three\n");
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn footnote_body_edits_track_dirty_across_save_save_as_close_and_leave() {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-footnote-dirty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("fn.md");
        let copy = dir.join("fn-copy.md");
        let source = "Text[^n].\n\n[^n]: one\n";
        let with_two = "Text[^n].\n\n[^n]: one\n\n    two\n";
        let with_three = "Text[^n].\n\n[^n]: one\n\n    two\n\n    three\n";
        let with_four = "Text[^n].\n\n[^n]: one\n\n    two\n\n    three\n\n    four\n";
        std::fs::write(&file, source).unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![dir.clone()]), false);
        let ed = shell.update(&mut cx, |s, w, cx| {
            s.open_paths(vec![file.clone()], w, cx);
            let ed = s.editor().cloned().unwrap();
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                e.open_raw_block(TextPath::top(1), w, cx);
                e.paste_text("\n\ntwo", cx);
                assert!(e.is_dirty(), "typing in footnote body marks dirty at once");
            });
            s.save_active(w, cx);
            ed
        }).unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), with_two);
        shell.update(&mut cx, |s, w, cx| {
            let e = ed.read(cx);
            assert!(!e.is_dirty(), "ordinary save writes indented footnote and clears dirty");
            assert!(!crate::extsync::editor_dirty_for_sync(e, cx));
            // Save As commits and indents footnote body too.
            ed.update(cx, |e, cx| {
                e.open_raw_block(TextPath::top(1), w, cx);
                e.paste_text("\n\nthree", cx);
                assert!(e.is_dirty());
            });
            let ix = s.index_of(ed.entity_id()).unwrap();
            s.enqueue_save_as_to(ix, &copy, None, None, w, cx);
        }).unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), with_three);
        shell.update(&mut cx, |s, w, cx| {
            assert!(!ed.read(cx).is_dirty(), "save as writes indented footnote and clears dirty");
            // Edit back to saved text via footnote close refreshes dirty to false.
            ed.update(cx, |e, cx| {
                e.open_raw_block(TextPath::top(1), w, cx);
                e.select_all(&crate::editor::SelectAll, w, cx);
                e.paste_text("[^n]: one\n\n    two\n\nthree", cx);
                assert!(e.is_dirty(), "unindented edit marks dirty while footnote is open");
                e.leave_raw_block();
                assert_eq!(e.written_text(), with_three);
                assert!(!e.is_dirty(), "leaving footnote refreshes dirty");
            });
            // Closing tab asks and Save writes indented footnote body.
            ed.update(cx, |e, cx| {
                e.open_raw_block(TextPath::top(1), w, cx);
                e.paste_text("\n\nfour", cx);
            });
            let ix = s.index_of(ed.entity_id()).unwrap();
            s.close(ix, w, cx);
            assert!(s.pending.is_some());
            s.answer(crate::shell::Choice::Save, w, cx);
        }).unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), with_four);
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The indent of a footnote's paragraph is put in after the input method's text is taken, not
    /// under it: saving and "save as" go the same way.
    #[cfg(feature = "shot")]
    #[test]
    fn saving_takes_a_composition_in_a_footnote_before_its_indent() {
        fn compose_before(shell: &mut crate::shell::Shell, part: &str, rest: &str, w: &mut Window, cx: &mut Context<crate::shell::Shell>) {
            use gpui::EntityInputHandler as _;
            shell.editor().cloned().unwrap().update(cx, |e, cx| {
                let focus = e.focus.clone();
                w.focus(&focus, cx);
                let note = TextPath::top(1);
                e.open_raw_block(note.clone(), w, cx);
                e.paste_text(&format!("\n\n{rest}"), cx);
                let at = e.caret.at - rest.len();
                e.move_to(Caret { path: note, at }, false, cx);
                e.replace_and_mark_text_in_range(None, part, None, w, cx);
                assert!(e.marked.is_some(), "`{part}` is being composed");
            });
        }
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-footnote-composition-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("fn.md");
        let copy = dir.join("fn-copy.md");
        std::fs::write(&file, "Text[^n].\n\n[^n]: one\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![dir.clone()]), false);
        shell.update(&mut cx, |s, w, cx| {
            s.open_paths(vec![file.clone()], w, cx);
            s.editor().cloned().unwrap().update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx));
            compose_before(s, "你", "好", w, cx);
            s.save_active(w, cx);
        }).unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "Text[^n].\n\n[^n]: one\n\n    你好\n");
        shell.update(&mut cx, |s, w, cx| {
            compose_before(s, "再", "写", w, cx);
            let id = s.editor().unwrap().entity_id();
            let ix = s.index_of(id).unwrap();
            s.enqueue_save_as_to(ix, &copy, None, None, w, cx);
        }).unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "Text[^n].\n\n[^n]: one\n\n    你好\n\n    再写\n");
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
