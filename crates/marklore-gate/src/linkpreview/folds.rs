//! What folds in the link preview: its sections, `<details>` and the property
//! card, and the motion of a `<details>` in the card's list.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use gpui::{Context, ListAlignment, ListOffset, ListState, Pixels, Window, px};
use marklore_core::edit::TextPath;

use super::prep::{PREVIEW_HINT_COL_W, PreparedPreview, preview_height_hints_with};
use super::{NotePeek, PreviewLoaded};
use crate::motion::{self, FoldKey};
use crate::shell_style::space;

pub(super) fn card_inner_width(card_w: f32) -> f32 {
    (card_w - space::S6 * 2.0).max(160.0)
}

pub(super) fn card_body_height(card_h: f32) -> f32 {
    let ui = crate::shell_style::ui_scale();
    (card_h - ui.card_header_h - ui.peek_footer_h).max(0.0)
}

impl PreviewLoaded {
    /// Row `block` shows other texts now. Those folded away paint nothing that would replace them.
    pub(super) fn row_changed(&self, block: usize) {
        self.painted_flats.borrow_mut().keep(|b| b != block);
        if self.target_row() == Some(block) {
            self.target_bounds.set(None);
        }
        if block < self.list.item_count() {
            self.list.remeasure_items(block..block + 1);
        }
    }
}

impl NotePeek {
    /// Current card body inner width and viewport height (`(inner_w, body_h)`).
    pub(super) fn preview_card_metrics(&self) -> (f32, f32) {
        let rect = if self.pinned {
            self.session_rect.map(|r| (r.preferred.width, r.preferred.height))
        } else {
            self.unpinned_rect.map(|r| (r.width, r.height))
        };
        let (card_w, body_h) = match rect {
            Some((w, h)) => (w, card_body_height(h)),
            None => (
                self.outer_bounds
                    .get()
                    .map(|b| f32::from(b.size.width))
                    .unwrap_or(PREVIEW_HINT_COL_W + space::S6 * 2.0),
                self.card_viewport_h.get(),
            ),
        };
        (card_inner_width(card_w), body_h)
    }

    fn loaded_heights(&self, loaded: &PreviewLoaded, rows: Range<usize>, inner_w: f32, viewport_h: f32) -> Vec<Pixels> {
        preview_height_hints_with(
            &loaded.doc,
            &loaded.places,
            &loaded.footnotes,
            Some((&loaded.sections, &loaded.folded_sections)),
            Some(&loaded.details_folds),
            Some(&loaded.code_open),
            Some(&loaded.code_unwrapped),
            self.preview_size as f32,
            self.style.line_height,
            inner_w,
            viewport_h,
            loaded.is_footnote_preview,
            rows,
        )
    }

    pub(super) fn reestimate_loaded_for(&self, inner_w: f32, viewport_h: f32) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        let hints = self.loaded_heights(loaded, 0..loaded.doc.blocks.len(), inner_w, viewport_h);
        loaded.estimated_inner_w.set(inner_w);
        loaded.estimated_viewport_h.set(viewport_h);
        crate::scrollbar::replace_item_height_hints(&loaded.list, hints);
    }

    fn reestimate_loaded_row_for(&self, block_ix: usize, inner_w: f32, viewport_h: f32) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        if block_ix < loaded.list.item_count().min(loaded.doc.blocks.len()) {
            for height in self.loaded_heights(loaded, block_ix..block_ix + 1, inner_w, viewport_h) {
                loaded.list.remeasure_item_as(block_ix, height);
            }
        }
    }

    pub(super) fn reestimate_loaded_row(&self, block_ix: usize) {
        let (inner_w, viewport_h) = self.preview_card_metrics();
        self.reestimate_loaded_row_for(block_ix, inner_w, viewport_h);
    }

    pub(super) fn sync_loaded_estimates_for_size(&self, inner_w: f32, body_h: f32) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        if (loaded.estimated_inner_w.get() - inner_w).abs() > 0.5 {
            self.reestimate_loaded_for(inner_w, body_h);
        } else if (loaded.estimated_viewport_h.get() - body_h).abs() > 0.5 {
            loaded.estimated_viewport_h.set(body_h);
            for (ix, entry) in loaded.doc.blocks.iter().enumerate() {
                if crate::sections::block_has_diagram(&entry.block) {
                    self.reestimate_loaded_row_for(ix, inner_w, body_h);
                }
            }
        }
    }

    pub(crate) fn is_code_open(&self, path: &TextPath) -> bool {
        self.loaded.as_ref().is_some_and(|l| l.code_open.contains(path))
    }

    pub(crate) fn is_code_wrapped(&self, path: &TextPath) -> bool {
        !self.loaded.as_ref().is_some_and(|l| l.code_unwrapped.contains(path))
    }

    pub(crate) fn toggle_code_open(&mut self, path: &TextPath, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            if !loaded.code_open.remove(path) {
                loaded.code_open.insert(path.clone());
            }
            loaded.row_changed(path.block);
        }
        self.reestimate_loaded_row(path.block);
        cx.notify();
    }

    pub(crate) fn set_code_wrapped(&mut self, path: &TextPath, wrapped: bool, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            if wrapped {
                loaded.code_unwrapped.remove(path);
            } else {
                loaded.code_unwrapped.insert(path.clone());
            }
            loaded.row_changed(path.block);
        }
        self.reestimate_loaded_row(path.block);
        cx.notify();
    }

    pub(crate) fn toggle_section(&mut self, s: usize, cx: &mut Context<Self>) {
        let mut toggled = false;
        if let Some(loaded) = &mut self.loaded
            && let Some(sec) = loaded.sections.list.get(s)
        {
            let key = sec.key.clone();
            if !loaded.folded_sections.remove(&key) {
                loaded.folded_sections.insert(key);
            }
            loaded.refresh_last_visible();
            loaded.user_scrolled.set(true);
            loaded.align_pending.set(false);
            // Rows folded away paint nothing that would replace their texts.
            loaded.painted_flats.borrow_mut().keep(|_| false);
            loaded.target_bounds.set(None);
            toggled = true;
        }
        if toggled {
            let (inner_w, viewport_h) = self.preview_card_metrics();
            self.reestimate_loaded_for(inner_w, viewport_h);
            cx.notify();
        }
    }

    pub(crate) fn toggle_details(&mut self, path: &TextPath, default_folded: bool, cx: &mut Context<Self>) {
        let next = if let Some(loaded) = &mut self.loaded {
            let next = !loaded.details_folds.get(path).copied().unwrap_or(default_folded);
            loaded.details_folds.insert(path.clone(), next);
            loaded.row_changed(path.block);
            Some(next)
        } else {
            None
        };
        if let Some(next) = next {
            self.reestimate_loaded_row(path.block);
            motion::fold_start(
                cx.entity_id(),
                self.doc_rev,
                0,
                FoldKey::Details(path.clone()),
                !next,
                path.block,
                path.block..path.block + 1,
                0.0,
                None,
                self.card_viewport_h.get(),
                motion::enabled(cx),
            );
            cx.notify();
        }
    }

    /// Before the card is drawn: its moving folds take their height of this frame.
    pub(super) fn step_folds(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(loaded) = &self.loaded else { return };
        let top = loaded.list.logical_scroll_top().item_ix;
        let step = motion::fold_step(cx.entity_id(), self.doc_rev, 0, top, window, cx);
        for block in step.remeasure.into_iter().flatten() {
            loaded.row_changed(block);
        }
    }

    pub(super) fn finish_fold_motions(&mut self, save_for_reversal: bool, cx: &mut Context<Self>) {
        let (ranges, _) = motion::fold_finish_all(cx.entity_id(), save_for_reversal);
        if ranges.is_empty() {
            return;
        }
        if let Some(loaded) = &self.loaded {
            for block in ranges.into_iter().flatten() {
                loaded.row_changed(block);
            }
        }
        cx.notify();
    }

    pub(crate) fn toggle_prop_unfolded(&mut self, block_ix: usize, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            loaded.prop_unfolded = !loaded.prop_unfolded;
            loaded.row_changed(block_ix);
            cx.notify();
        }
    }

    pub(crate) fn toggle_prop_more(&mut self, block_ix: usize, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            loaded.prop_more_open = !loaded.prop_more_open;
            loaded.row_changed(block_ix);
            cx.notify();
        }
    }

    pub(super) fn apply_upgrade(
        &mut self,
        full: PreparedPreview,
        gen_id: u64,
        cx: &mut Context<Self>,
    ) {
        if self.generation == gen_id {
            self.upgrade_task = None;
        }
        self.store_cache_bundle(full.bundle.clone());
        if self.generation != gen_id || !self.visible {
            return;
        }
        let Some(old) = self.loaded.take() else {
            return;
        };
        let shift = match (full.target_block, old.target_block) {
            (Some(new_ix), Some(old_ix)) => new_ix as isize - old_ix as isize,
            _ => 0,
        };
        let remap = |set: HashSet<TextPath>| -> HashSet<TextPath> {
            let len = full.bundle.doc.blocks.len();
            set.into_iter()
                .filter_map(|mut p| {
                    let ix = p.block as isize + shift;
                    (ix >= 0 && (ix as usize) < len).then(|| {
                        p.block = ix as usize;
                        p
                    })
                })
                .collect()
        };
        let code_open = remap(old.code_open);
        let code_unwrapped = remap(old.code_unwrapped);
        let (inner_w, viewport_h) = self.preview_card_metrics();
        let full = full.for_window(
            self.preview_size as f32,
            self.style.line_height,
            inner_w,
            viewport_h,
            Some(&code_open),
            Some(&code_unwrapped),
        );
        let mut details_folds = full.details_folds;
        for (p, v) in old.details_folds {
            if p.block == old.target_block.unwrap_or(usize::MAX) {
                continue;
            }
            details_folds.insert(p, v);
        }
        let mut folded_sections = old.folded_sections;
        if let Some(ix) = full.target_block {
            for s in full.bundle.sections.chain(ix) {
                if let Some(sec) = full.bundle.sections.list.get(s) {
                    folded_sections.remove(&sec.key);
                }
            }
        }
        let hints = if folded_sections.is_empty() && details_folds.is_empty() {
            full.hints
        } else {
            preview_height_hints_with(
                &full.bundle.doc,
                &full.bundle.places,
                &full.bundle.footnotes,
                Some((&full.bundle.sections, &folded_sections)),
                Some(&details_folds),
                Some(&code_open),
                Some(&code_unwrapped),
                self.preview_size as f32,
                self.style.line_height,
                inner_w,
                viewport_h,
                false,
                0..full.bundle.doc.blocks.len(),
            )
        };
        let list = crate::scrollbar::with_item_height_hints(
            ListState::new(full.bundle.doc.blocks.len(), ListAlignment::Top, px(80.0)),
            hints,
        );
        if old.user_scrolled.get() {
            let old_top = old.list.logical_scroll_top();
            let new_ix = (old_top.item_ix as isize + shift)
                .max(0)
                .min(full.bundle.doc.blocks.len().saturating_sub(1) as isize)
                as usize;
            list.scroll_to(ListOffset {
                item_ix: new_ix,
                offset_in_item: old_top.offset_in_item,
            });
        } else if let Some(offset) = full.initial_offset {
            list.scroll_to(offset);
        }
        self.status = full.status;
        let prev_user_scrolled = old.user_scrolled.get();
        let loaded = PreviewLoaded {
            bundle_key: full.bundle.key,
            note_path: full.path,
            doc: full.bundle.doc,
            places: full.bundle.places,
            footnotes: full.bundle.footnotes,
            sections: full.bundle.sections,
            folded_sections,
            details_folds,
            code_open,
            code_unwrapped,
            estimated_inner_w: Cell::new(inner_w),
            estimated_viewport_h: Cell::new(viewport_h),
            prop_unfolded: old.prop_unfolded,
            prop_more_open: old.prop_more_open,
            target_block: full.target_block,
            target_path: full.target_path,
            hit_highlight: full.hit_highlight,
            hit: full.hit,
            hits: full.hits,
            marked: RefCell::default(),
            target_bounds: Rc::new(Cell::new(None)),
            align_pending: Rc::new(Cell::new(!prev_user_scrolled && old.target_path.is_some())),
            last_visible: None,
            list,
            user_scrolled: Cell::new(prev_user_scrolled),
            is_footnote_preview: old.is_footnote_preview,
            footnote_preview_num: old.footnote_preview_num,
            selection: old.selection,
            drag_pos: Cell::default(), drag_frames: Cell::default(), flats_top: Cell::default(),
            painted_flats: Rc::default(),
            pending_link_click: Rc::new(RefCell::new(None)),
        };
        if loaded.target_path.is_some() && !prev_user_scrolled {
            loaded.align_pending.set(true);
        }
        self.show_loaded(loaded, cx);
        cx.notify();
    }
}
