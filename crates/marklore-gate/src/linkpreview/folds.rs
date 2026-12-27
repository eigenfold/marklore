//! What folds in the link preview: its sections, `<details>` and the property
//! card, and the motion of a `<details>` in the card's list.

use gpui::{Context, Window};
use marklore_core::edit::TextPath;

use super::{NotePeek, PreviewLoaded};
use crate::motion::{self, FoldKey};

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
    pub(crate) fn toggle_section(&mut self, s: usize, cx: &mut Context<Self>) {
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
            loaded.list.remeasure();
            cx.notify();
        }
    }

    pub(crate) fn toggle_details(&mut self, path: &TextPath, default_folded: bool, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            let next = !loaded.details_folds.get(path).copied().unwrap_or(default_folded);
            loaded.details_folds.insert(path.clone(), next);
            loaded.row_changed(path.block);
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
}
