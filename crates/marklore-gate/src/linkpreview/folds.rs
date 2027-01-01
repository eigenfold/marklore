//! What folds in the link preview: its sections, `<details>` and the property
//! card, and the motion of a `<details>` in the card's list.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use gpui::{Context, ListAlignment, ListOffset, ListState, Pixels, Window, px};
use marklore_core::edit::TextPath;

use super::prep::{PreparedPreview, preview_height_hints_for_rows, preview_last_visible};
use super::{NotePeek, PreviewLoaded};
use crate::motion::{self, FoldKey};
use crate::shell_style::space;

#[cfg(all(test, feature = "shot"))]
thread_local! {
    static REMEASURE_IN_RENDER: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn card_inner_width(card_w: f32) -> f32 {
    (card_w - space::S6 * 2.0).max(160.0)
}

/// Pending height-estimate updates collected for a preview card and flushed
/// once per draw with the card's actual laid-out dimensions.
#[derive(Default)]
pub(super) struct PreviewHeightDirty {
    all: bool,
    // A loaded document is immutable. Build this index once, on the first height change.
    diagrams: Option<Vec<usize>>,
    rows: Vec<usize>,
}

impl PreviewLoaded {
    /// Marks every row of the card for height re-estimation on the next draw.
    pub(super) fn note_all_dirty(&self) {
        self.height_dirty.borrow_mut().all = true;
    }

    /// Row `block` shows other texts or display state now; flushed once on the next draw.
    pub(super) fn row_changed(&self, block: usize) {
        self.painted_flats.borrow_mut().keep(|b| b != block);
        if self.target_row() == Some(block) {
            self.target_bounds.set(None);
        }
        self.height_dirty.borrow_mut().rows.push(block);
    }
}

impl NotePeek {
    /// Initial sizing hint before the card's first laid-out frame.
    pub(super) fn preview_initial_metrics(&self) -> (f32, f32) {
        let card_w = self.outer_bounds.get().map_or(
            super::prep::PREVIEW_HINT_COL_W + space::S6 * 2.0,
            |b| f32::from(b.size.width),
        );
        (card_inner_width(card_w), self.card_viewport_h.get())
    }

    fn loaded_heights(
        &self,
        loaded: &PreviewLoaded,
        rows: impl IntoIterator<Item = usize>,
        inner_w: f32,
        viewport_h: f32,
    ) -> Vec<Pixels> {
        preview_height_hints_for_rows(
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
            loaded.last_visible,
            rows,
        )
    }

    /// Flushes all pending row-height updates for the card in one pass using its
    /// actual laid-out `(list_w, inner_w, body_h)`.
    pub(super) fn flush_loaded_heights(&self, list_w: f32, inner_w: f32, body_h: f32) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        let len = loaded.doc.blocks.len();
        if loaded.list.item_count() != len {
            return;
        }
        let (all, mut rows) = {
            let mut dirty = loaded.height_dirty.borrow_mut();
            (std::mem::take(&mut dirty.all), std::mem::take(&mut dirty.rows))
        };
        let prev_lv = loaded.last_estimated_visible.replace(loaded.last_visible);
        if prev_lv != loaded.last_visible {
            if let Some(prev) = prev_lv {
                rows.push(prev);
            }
            if let Some(cur) = loaded.last_visible {
                rows.push(cur);
            }
        }
        if len == 0 {
            return;
        }
        let refresh = all || loaded.estimated_inner_w.get() != inner_w;
        if loaded.list.sync_item_height_hints(px(list_w), refresh, || {
            self.loaded_heights(loaded, 0..len, inner_w, body_h)
        }) {
            loaded.estimated_inner_w.set(inner_w);
            loaded.estimated_viewport_h.set(body_h);
            return;
        }
        if (loaded.estimated_viewport_h.get() - body_h).abs() > 0.5 {
            loaded.estimated_viewport_h.set(body_h);
            if let Some(lv) = loaded.last_visible {
                rows.push(lv);
            }
            let mut dirty = loaded.height_dirty.borrow_mut();
            let diagrams = dirty.diagrams.get_or_insert_with(|| {
                loaded.doc.blocks.iter().enumerate().filter_map(|(ix, entry)| {
                    crate::sections::block_has_diagram(&entry.block).then_some(ix)
                }).collect()
            });
            rows.extend_from_slice(diagrams);
        }
        rows.retain(|&ix| ix < len);
        rows.sort_unstable();
        rows.dedup();
        if rows.is_empty() {
            return;
        }
        let heights = self.loaded_heights(loaded, rows.iter().copied(), inner_w, body_h);
        for (ix, height) in rows.into_iter().zip(heights) {
            loaded.list.remeasure_item_as(ix, height);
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
            loaded.note_all_dirty();
            toggled = true;
        }
        if toggled {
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
        #[cfg(all(test, feature = "shot"))]
        if REMEASURE_IN_RENDER.take() {
            let row = loaded.list.bounds_for_item(0).expect("the card's first row is drawn");
            loaded.list.remeasure_item_as(0, row.size.height);
        }
        let top = loaded.list.logical_scroll_top().item_ix;
        let step = motion::fold_step(cx.entity_id(), self.doc_rev, 0, top, window, cx);
        for r in step.remeasure {
            for block in r.start.0..r.end.0 {
                loaded.row_changed(block);
            }
        }
    }

    /// Draws the card again on the next frame and changes its list while the card renders, once:
    /// a copied `ArrivalView` has then read a version of the list that is no longer the current one.
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn change_list_in_next_render(&self, cx: &mut Context<Self>) {
        REMEASURE_IN_RENDER.set(true);
        self.card_view.update(cx, |_, cx| cx.notify());
    }

    pub(super) fn finish_fold_motions(&mut self, save_for_reversal: bool, cx: &mut Context<Self>) {
        let (ranges, _) = motion::fold_finish_all(cx.entity_id(), save_for_reversal);
        if ranges.is_empty() {
            return;
        }
        if let Some(loaded) = &self.loaded {
            for r in ranges {
                for block in r.start.0..r.end.0 {
                    loaded.row_changed(block);
                }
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
        let (inner_w, viewport_h) = self.preview_initial_metrics();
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
        let last_visible = preview_last_visible(
            &full.bundle.doc,
            &full.bundle.places,
            &full.bundle.footnotes,
            Some((&full.bundle.sections, &folded_sections)),
            false,
        );
        let hints = if folded_sections.is_empty() && details_folds.is_empty() {
            full.hints
        } else {
            preview_height_hints_for_rows(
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
                last_visible,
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
            last_estimated_visible: Cell::new(last_visible),
            height_dirty: RefCell::default(),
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
