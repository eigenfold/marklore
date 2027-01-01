use std::borrow::Cow;
use std::sync::Arc;

use gpui::{Div, TextAlign};
use marklore_core::codeblock::CodeBlock;
use marklore_core::details::Fold;
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::images::ImageAlign;

use super::*;
use crate::blockdraw::{BlockHost, DetailsFrame, DrawCtx, FoldOwner, RawParts};
use crate::linkpreview::PreviewHost;
use crate::rawdraw::codetoolbar::CodeLook;

/// The editor as a view of `blockdraw`: its texts take the caret, its folds and
/// boxes change the note, and what is open or selected is drawn so.
#[derive(Clone, Copy)]
pub(crate) struct EditorHost<'a> {
    pub(crate) ed: &'a Editor,
    pub(crate) this: &'a Entity<Editor>,
}

impl EditorHost<'_> {
    /// A press on a block that is no text.
    fn press_atom(&self, path: &TextPath) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + use<> {
        let (editor, path, paint_rev) = (self.this.clone(), path.clone(), self.ed.doc_rev);
        move |ev, window, cx| {
            cx.stop_propagation();
            editor.update(cx, |e, cx| {
                if let Some(target) = e.press_atom_path(paint_rev, &path) {
                    e.press_atom_block(&target, ev, window, cx);
                }
            });
        }
    }

    /// Whether the columns or images at `path` can be moved and resized.
    fn arranges_images(&self, path: &TextPath) -> bool {
        path.steps.is_empty() && path.cell.is_none() && self.ed.image_editing()
    }
}

impl BlockHost for EditorHost<'_> {
    fn doc(&self) -> &Document {
        &self.ed.doc
    }

    fn formulas(&self) -> &Formulas {
        &self.ed.formulas
    }

    fn footnotes(&self) -> Option<&Arc<FootnoteIndex>> {
        Some(&self.ed.footnotes)
    }

    fn raw_texts(&self, path: &TextPath, kind: RawKind, source: &str) -> Rc<marklore_core::rawview::RawTexts> {
        self.ed.raw_texts_any(path, kind, source)
    }

    fn is_read(&self) -> bool {
        self.ed.modes.is_read()
    }

    fn text(&self, path: &TextPath, style: TextStyle, align: TextAlign, image_align: Option<ImageAlign>) -> AnyElement {
        let text = TextBlock::new(self.this.clone(), path.clone(), style).aligned(align).with_image_align(image_align);
        let el = self.ed.with_inline_pop(path, text.into_any_element());
        // A click on the summary of a fold opens it where nothing is edited.
        if !self.ed.editable && path.steps.last() == Some(&Step::Details(0)) {
            return div().w_full().cursor_pointer().child(el).into_any_element();
        }
        el
    }

    fn task_box(&self, list_path: &TextPath, item_ix: usize, done: bool, face: Div, window: &mut Window) -> AnyElement {
        self.ed.wrap_task_box(self.this, list_path, item_ix, done, face, window)
    }

    fn details<'a>(&self, path: &TextPath, fold: &Fold, style: &'a TextStyle) -> DetailsFrame<'a> {
        let Self { ed, this } = *self;
        let paint_rev = ed.doc_rev;
        let images_in_reach = path.cell.is_none()
            && path.steps.iter().all(|step| matches!(step, Step::Details(_)))
            && ed.image_editing();
        let on_rows = images_in_reach.then(|| {
            let (sink, fold) = (ed.img_edit.hits.clone(), path.clone());
            Box::new(move |rows: &[Bounds<Pixels>]| sink.record_fold(fold.clone(), rows)) as Box<dyn Fn(&[Bounds<Pixels>])>
        });
        let (editor, fold_path) = (this.clone(), path.clone());
        DetailsFrame {
            key: format!("details:{}:{path:?}", this.entity_id()),
            style,
            folded: fold.folded,
            active: ed.editable && crate::detailsedit::caret_in_details(&ed.caret.path, path),
            on_toggle: Some(Rc::new(move |_, cx| {
                editor.update(cx, |e, cx| {
                    if !e.preview_hit_is_stale(paint_rev) {
                        e.toggle_fold(&fold_path, cx);
                    }
                });
            })),
            marker_hits: Some((ed.fold_hits.clone(), path.clone())),
            motion: Some((FoldOwner { owner: this.entity_id(), doc_rev: paint_rev }, path.clone())),
            on_rows,
        }
    }

    fn code_look(
        &self,
        path: &TextPath,
        block: &CodeBlock,
        id: Option<marklore_core::BlockId>,
        _style: &TextStyle,
    ) -> CodeLook {
        self.ed.code_look(path, block, id)
    }

    fn raw_code_look(&self, path: &TextPath, block: &CodeBlock, _style: &TextStyle) -> CodeLook {
        self.ed.raw_code_look(path, block)
    }

    fn dragged_column_shares(&self, path: &TextPath) -> Option<(usize, [f32; 2])> {
        if !self.arranges_images(path) {
            return None;
        }
        self.ed.img_edit.hits.column_preview(path.block)
    }

    fn wrap_columns(&self, path: &TextPath, side_by_side: bool, row: Div) -> Div {
        if !self.arranges_images(path) {
            return row;
        }
        let (sink, block) = (self.ed.img_edit.hits.clone(), path.block);
        row.on_children_prepainted(move |boxes, _, _| sink.record_columns(block, boxes, side_by_side))
    }

    fn open_source(&self, block: &Block, path: &TextPath, style: &TextStyle) -> Option<AnyElement> {
        let Self { ed, this } = *self;
        match block {
            Block::MathDisplay { tex } => ed.render_edited_math(this, path, tex),
            Block::Raw { kind: RawKind::FrontMatter, source, .. } if ed.prop_card.source_open == Some(path.block) => {
                Some(ed.render_frontmatter_source(this, path, source, style))
            }
            Block::Raw { source, .. } if ed.is_raw_block_open(path) => {
                Some(ed.render_open_raw_block(this, path, source))
            }
            _ => None,
        }
    }

    fn typed_math(&self, path: &TextPath) -> Option<&str> {
        self.ed.display_preview(path)
    }

    fn math_id(&self, path: &TextPath) -> String {
        format!("math:{}:{path:?}", self.ed.table_hits.scope_id())
    }

    fn wrap_math(&self, path: &TextPath, frame: Div) -> AnyElement {
        self.ed.wrap_math_display(self.this, path, frame)
    }

    fn frontmatter(&self, path: &TextPath, source: &str, style: &TextStyle, _window: &Window) -> AnyElement {
        crate::propcard::PropCardRoot {
            ed: self.this.clone(),
            block_ix: path.block,
            source: source.to_string(),
            style: style.clone(),
        }
        .into_any_element()
    }

    fn wrap_footnote_def(&self, path: &TextPath, pill: Div) -> AnyElement {
        pill.when(self.ed.editable, |d| d.cursor_pointer())
            .on_mouse_down(MouseButton::Left, self.press_atom(path))
            .into_any_element()
    }

    fn diagram(
        &self,
        path: &TextPath,
        kind: RawKind,
        source: &str,
        ctx: DrawCtx<'_>,
        window: &mut Window,
    ) -> Result<AnyElement, Option<String>> {
        self.ed.render_diagram(self.this, path, kind, source, ctx.max_width, window)
    }

    fn raw_parts(&self, path: &TextPath, _kind: RawKind, _style: &TextStyle) -> RawParts<'_> {
        let Self { ed, this } = *self;
        let mut images = ed.image_context(path.block);
        if self.arranges_images(path) {
            images.layout = Some(marklore_core::imglayout::ImagePlace {
                line: marklore_core::imglayout::ImageLine::top(path.block),
                index: 0,
            });
        }
        RawParts {
            images: Some(Cow::Owned(images)),
            hits: ed.find_raw_hits(path),
            marks: ed.ai_marks.raw.get(path).map(|spans| crate::rawdraw::RawMarksCtx {
                raw_path: path.clone(),
                spans,
                editor: this.clone(),
                popup: ed.ai_marks.popup.clone(),
                rects: ed.ai_marks.raw_rects.clone(),
                pressed: ed.ai_marks.pressed_raw.clone(),
                has_dialog: ed.has_l3_modal(),
            }),
            table_hits: Some(&ed.table_hits),
            raw_version: Some(ed.raw_version()),
            note: ed.note_table(path),
            cells: ed.cell_renderer(this, path),
            code: ed.code_renderer(this, path),
            editor: ed.raw_editor(this, path),
        }
    }

    fn table_pins(&self, path: &TextPath) -> crate::rawdraw::TablePins {
        self.ed.table_pins_for(path)
    }

    fn wrap_raw(&self, path: &TextPath, el: AnyElement) -> AnyElement {
        self.ed.wrap_clickable_raw_html(self.this, path, el)
    }

    /// The selection over the block, and the caret beside it.
    fn wrap_node(&self, block: &Block, path: &TextPath, style: &TextStyle, el: AnyElement) -> AnyElement {
        use crate::quoteedit::{AtomSelVisual, paint_atom_sel_overlay};
        let ed = self.ed;
        let accent = crate::theme::palette().accent;
        let el = match ed.quote_gap {
            Some((ix, after)) if matches!(block, Block::Quote(_)) && path.steps.is_empty() && ix == path.block => {
                let bar = div().w_full().h(px(2.0)).bg(accent);
                let col = div().w_full().flex().flex_col().gap(px(4.0));
                let col = if after { col.child(el).child(bar) } else { col.child(bar).child(el) };
                col.into_any_element()
            }
            _ => el,
        };
        let columns = matches!(block, Block::Columns(_));
        let is_text_shell = matches!(block, Block::Paragraph(_) | Block::Heading { .. } | Block::List { .. } | Block::Quote(_) | Block::Details { .. })
            || ed.is_html_image_line_cached(path);
        let core = if ((is_text_shell || columns) && !ed.node_covers(path))
            || ed.is_math_open(path)
            || ed.is_raw_block_open(path)
            || ed.prop_card.source_open == Some(path.block)
            || ed.is_diagram_open(path)
        {
            el
        } else if is_text_shell {
            div().relative().bg(style.selection).child(el).into_any_element()
        } else {
            let visual = ed.atom_sel_visual(path);
            if columns {
                div().relative().child(el).children(paint_atom_sel_overlay(visual, accent, style.selection)).into_any_element()
            } else if ed.doc.is_code(path) && !ed.is_diagram_block(path) {
                div().relative().when(visual != AtomSelVisual::None, |d| d.bg(style.selection)).child(el).into_any_element()
            } else {
                let mut wrap = div().relative();
                if matches!(block, Block::Raw { kind: RawKind::Rule, .. }) {
                    wrap = wrap.on_mouse_down(MouseButton::Left, self.press_atom(path));
                }
                if !ed.doc.is_math_display(path)
                    && (ed.is_selectable_atom(path) || ed.note_table(path).is_some_and(|table| table.cells.is_some()))
                {
                    let (hits, hit_path) = (ed.math_edit.atom_hits.clone(), path.clone());
                    wrap = wrap.child(crate::mathedit::bounds_recorder(move |b| hits.borrow_mut().push((hit_path.clone(), b))));
                }
                let overlay = if visual == AtomSelVisual::Covered && ed.raw_html_has_text_slots_cached(path) {
                    AtomSelVisual::None
                } else {
                    visual
                };
                wrap.child(el).children(paint_atom_sel_overlay(overlay, accent, style.selection)).into_any_element()
            }
        };
        match &ed.block_gap {
            Some((gap_path, after)) if ed.editable && gap_path == path => div()
                .relative()
                .w_full()
                .child(core)
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .h(px(2.0))
                        .bg(style.caret)
                        .when(!after, |d| d.top(px(-3.0)))
                        .when(*after, |d| d.bottom(px(-3.0))),
                )
                .into_any_element(),
            _ => core,
        }
    }
}

impl Editor {
    pub(crate) fn sync_footnotes_with(&mut self, touch: Option<crate::sections::EditTouch>) {
        if self.footnotes_rev == self.doc_rev {
            return;
        }
        let step = self.footnotes_rev.wrapping_add(1) == self.doc_rev;
        let spared = step
            && touch.is_some_and(|t| {
                t.rev == self.doc_rev
                    && t.old_hi == t.new_hi
                    && self.footnotes.edit_spares_index(&self.doc, t.lo, t.new_hi)
            });
        let shifted = spared
            || (step
                && touch.is_some_and(|t| {
                    t.rev == self.doc_rev
                        && std::sync::Arc::make_mut(&mut self.footnotes)
                            .shift_after_edit(&self.doc, t.lo, t.old_hi, t.new_hi)
                }));
        if !shifted {
            self.footnotes = std::sync::Arc::new(marklore_core::footnotes::FootnoteIndex::build(&self.doc));
        }
        self.footnotes_rev = self.doc_rev;
    }

    pub(crate) fn sync_footnotes(&mut self) {
        let touch = self.outline_touch;
        self.sync_footnotes_with(touch);
    }

    fn visible_doc_tail(&self) -> (Option<usize>, Option<usize>) {
        let is_read = self.modes.is_read();
        let blocks_len = self.doc.blocks.len();
        let fold_rev = self.modes.folds.rev();
        let has_hidden = is_read && self.modes.folds.has_hidden_for(self.doc_rev(), fold_rev);
        let has_footnotes = is_read && !self.footnotes.is_empty();
        let doc_rev = self.doc_rev();
        let places_rev = self.places_rev;
        let places_len = self.places.len();
        let footnotes_rev = self.footnotes_rev;
        if let Some(c) = self.modes.folds.visible_tail()
            && c.doc_rev == doc_rev
            && c.blocks_len == blocks_len
            && c.is_read == is_read
            && c.fold_rev == fold_rev
            && c.has_hidden == has_hidden
            && c.places_rev == places_rev
            && c.places_len == places_len
            && c.footnotes_rev == footnotes_rev
            && c.has_footnotes == has_footnotes
        {
            return (c.last_visible, c.fn_host);
        }
        #[cfg(all(test, feature = "shot"))]
        crate::sectionfold::VISIBLE_TAIL_SCANS.with(|n| n.set(n.get() + 1));
        let last_visible = if has_hidden {
            crate::sections::last_visible_row(blocks_len, |j| self.folded_away(j))
        } else {
            blocks_len.checked_sub(1)
        };
        let fn_host = if !has_footnotes {
            None
        } else {
            crate::sections::last_visible_row(last_visible.map_or(0, |lv| lv + 1), |j| {
                self.folded_away(j) || self.places.get(j).is_some_and(|p| p.anchor)
            })
        };
        self.modes.folds.set_visible_tail(crate::sectionfold::VisibleTailCache {
            doc_rev,
            blocks_len,
            is_read,
            fold_rev,
            has_hidden,
            places_rev,
            places_len,
            footnotes_rev,
            has_footnotes,
            last_visible,
            fn_host,
        });
        (last_visible, fn_host)
    }

    pub(crate) fn last_visible_doc_block(&self) -> Option<usize> {
        self.visible_doc_tail().0
    }

    pub(crate) fn last_visible_row(&self) -> Option<usize> {
        if self.is_index_view() {
            self.list.item_count().checked_sub(1)
        } else {
            self.visible_doc_tail().0
        }
    }

    pub(crate) fn footnote_host_list_item(&self) -> Option<usize> {
        if !self.modes.is_read() || self.footnotes.is_empty() {
            return None;
        }
        if let Some(ix) = self.index_view.as_ref().filter(|_| self.is_index_view()) {
            return ix.slots.len().checked_sub(1);
        }
        self.visible_doc_tail().1
    }

    pub(crate) fn column_width_for_list(&self, list_w: f32) -> f32 {
        let font_px = f32::from(self.style.size);
        let wide_px = if list_w > 1.0 {
            crate::settings::wide_column_in(list_w)
        } else {
            0.0
        };
        crate::settings::with_current(|s| s.column_width_in(font_px, wide_px))
    }

    pub(crate) fn effective_column_width(&self, list_w: f32, col_w: f32) -> f32 {
        let pane_w = list_w - crate::shell_style::layout::NOTE_PAD_X * 2.0;
        if pane_w > crate::shell_style::layout::NOTE_MIN_COL_W {
            col_w.min(pane_w)
        } else {
            col_w
        }
    }

    pub(crate) fn column_layout_for(&self, list_w: f32) -> crate::modes::ColumnLayout {
        let col_w = self.column_width_for_list(list_w);
        let eff_col_w = self.effective_column_width(list_w, col_w);
        let narrow_badge = list_w > 1.0
            && ((list_w - eff_col_w) * 0.5).max(0.0)
                < crate::shell_style::layout::BACKLINK_BADGE_MARGIN_MIN;
        crate::modes::ColumnLayout { list_w, eff_col_w, narrow_badge }
    }

    pub(crate) fn block_width_and_badge_slot(
        &self,
        ix: usize,
        list_w: f32,
        eff_col_w: f32,
        indent: f32,
    ) -> (f32, f32, crate::backlinks::BadgeSlot) {
        let badge_slot = if list_w > 1.0 {
            crate::backlinks::badge_slot(list_w, eff_col_w, &self.doc, ix)
        } else {
            crate::backlinks::BadgeSlot::None
        };
        let reserve_right = match badge_slot {
            crate::backlinks::BadgeSlot::ReservedRight { width } => width,
            _ => 0.0,
        };
        let body_w = (eff_col_w - indent - reserve_right).max(crate::shell_style::layout::NOTE_MIN_COL_W);
        (body_w, reserve_right, badge_slot)
    }

    pub(crate) fn wrap_block_container(
        &self,
        mut body: AnyElement,
        indent: f32,
        reserve_right: f32,
        badge: Option<(AnyElement, f32, f32, crate::backlinks::BadgeSlot)>,
        first_prompt: Option<AnyElement>,
    ) -> AnyElement {
        if reserve_right > 0.0 || badge.is_some() {
            let mut wrap = div().w_full().relative();
            if reserve_right > 0.0 {
                wrap = wrap.pr(px(reserve_right));
            }
            wrap = wrap.child(body);
            if let Some((b, badge_top, margin_left, badge_slot)) = badge {
                let pos = match badge_slot {
                    crate::backlinks::BadgeSlot::RightMargin { gap } => {
                        div().absolute().left(px(margin_left + gap)).top(px(badge_top)).child(b)
                    }
                    crate::backlinks::BadgeSlot::ReservedRight { .. }
                    | crate::backlinks::BadgeSlot::None => {
                        div().absolute().right(px(0.0)).top(px(badge_top)).child(b)
                    }
                };
                wrap = wrap.child(pos);
            }
            body = wrap.into_any_element();
        }
        div()
            .w_full()
            .when(first_prompt.is_some(), |d| d.flex().flex_col())
            .pl(px(indent))
            .children(first_prompt)
            .child(body)
            .into_any_element()
    }

    /// Notes that every row's height estimate must be recomputed before the next layout.
    /// What is noted here also makes the drawn coordinates stale: no caller says so again.
    pub(crate) fn note_heights_all(&mut self) {
        self.invalidate_drawn_layout();
        self.modes.height_dirty.mark_all();
    }

    /// Notes that only viewport-height-dependent rows (diagrams, last row) need renewing.
    pub(crate) fn note_heights_viewport_h(&mut self) {
        self.invalidate_drawn_layout();
        self.modes.height_dirty.mark_viewport_h();
    }

    /// Notes that row `ix`'s height estimate must be recomputed before the next layout.
    pub(crate) fn note_height_row(&mut self, ix: usize, keep_reading_line: bool) {
        self.note_height_rows([ix], keep_reading_line);
    }

    /// Notes that rows in `range` need recomputed height estimates before the next layout.
    pub(crate) fn note_height_range(&mut self, range: std::ops::Range<usize>, keep_reading_line: bool) {
        if range.is_empty() {
            return;
        }
        self.invalidate_drawn_layout();
        let keep_gen = keep_reading_line.then(|| self.smooth_scroll.generation());
        self.modes.height_dirty.mark_range(
            crate::modes::DocBlock(range.start)..crate::modes::DocBlock(range.end),
            keep_gen,
        );
    }

    /// Notes that each row in `rows` needs a recomputed height estimate before the next layout.
    pub(crate) fn note_height_rows(
        &mut self,
        rows: impl IntoIterator<Item = usize>,
        keep_reading_line: bool,
    ) {
        let mut rows = rows.into_iter().peekable();
        if rows.peek().is_none() {
            return;
        }
        self.invalidate_drawn_layout();
        let keep_gen = keep_reading_line.then(|| self.smooth_scroll.generation());
        self.modes
            .height_dirty
            .mark_rows(rows.map(crate::modes::DocBlock), keep_gen);
    }

    /// Notes that list rows in `range` (already converted to list coordinates) need remeasuring.
    pub(crate) fn note_list_row_range(&mut self, range: std::ops::Range<crate::motion::ListRow>) {
        if range.start >= range.end {
            return;
        }
        self.invalidate_drawn_layout();
        if self.is_index_view() {
            self.modes.height_dirty.mark_list_range(range);
        } else {
            self.modes.height_dirty.mark_range(
                crate::modes::DocBlock(range.start.0)..crate::modes::DocBlock(range.end.0),
                None,
            );
        }
    }

    /// The new note has no row or reading position in common with the old one.
    pub(crate) fn reset_document_heights(&mut self) {
        self.clear_reading_pin();
        self.modes.height_dirty.reset();
        self.modes.height_dirty.set_announced_ref_hash(self.doc.ref_defs().hash());
        self.note_heights_all();
    }

    fn height_rows_ready(&self) -> bool {
        let count = if let Some(ix) = self.index_view.as_ref().filter(|_| self.is_index_view()) {
            ix.slots.len()
        } else {
            self.doc.blocks.len()
        };
        self.list.item_count() == count
    }

    /// Notes rows touched by an edit or restore that replaced `lo..old_hi` with `lo..new_hi`.
    pub(crate) fn note_edited_heights(&mut self, lo: usize, old_hi: usize, new_hi: usize) {
        self.modes.height_dirty.remap_edit(lo, old_hi, new_hi, &mut self.drag.pending_pin);
        self.note_height_range(lo..new_hi, false);
        if old_hi != new_hi {
            if lo > 0 {
                self.note_height_row(lo - 1, false);
            }
            if new_hi < self.doc.blocks.len() {
                self.note_height_row(new_hi, false);
            }
        }
    }

    /// Invalidates all block heights whenever the document's link reference
    /// definitions differ from the version last announced to the height system.
    pub(crate) fn sync_heights_for_ref_defs(&mut self) {
        if !self.modes.height_dirty.take_ref_hash_change(self.doc.ref_defs().hash()) {
            return;
        }
        if self.is_index_view() {
            self.note_height_range(0..self.doc.blocks.len(), false);
        } else {
            self.note_heights_all();
        }
    }

    /// What an edit of blocks `lo..old_hi` replaced: `lo..old_hi` as they were
    /// became `lo..new_hi` (either range may be empty).
    pub(crate) fn span_after_edit(&self, lo: usize, old_hi: usize) -> (usize, usize, usize) {
        let (old, new) = (
            if self.is_index_view() { self.undo.shadow_len() } else { self.list.item_count() },
            self.doc.blocks.len(),
        );
        let lo = lo.min(old).min(new);
        let old_hi = old_hi.max(lo + old.saturating_sub(new)).clamp(lo, old);
        let new_hi = (old_hi + new - old).clamp(lo, new);
        (lo, old_hi, new_hi)
    }

    pub(crate) fn has_pending_height_updates(&self) -> bool {
        self.modes.height_dirty.is_dirty()
            || (!self.modes.window_live_resize.get() && self.modes.height_dirty.has_live_resized())
    }

    /// Computes and applies all noted height-estimate updates in one pass, after
    /// folds, hidden rows, and texts are up to date. Returns `true` when all rows
    /// were replaced (including measured heights).
    pub(crate) fn flush_height_updates(&mut self, list_w: f32, viewport_h: f32) -> bool {
        if !self.height_rows_ready() {
            return false;
        }
        let live = self.modes.window_live_resize.get();
        if !live {
            self.modes.height_dirty.requeue_live_resized();
        }
        if self.modes.is_read() && !self.is_index_view() {
            let _ = self.hidden_blocks();
        }
        let (last_visible, fn_host) = if self.is_index_view() {
            // Index slots own their tail padding. Never store a slot as a DocBlock.
            (None, None)
        } else {
            self.visible_doc_tail()
        };
        let prev_last_visible = self.modes.height_dirty.set_last_visible(last_visible);
        if prev_last_visible != last_visible {
            if let Some(prev) = prev_last_visible {
                self.modes.height_dirty.mark_row(crate::modes::DocBlock(prev), None);
            }
            if let Some(cur) = last_visible {
                self.modes.height_dirty.mark_row(crate::modes::DocBlock(cur), None);
            }
        }
        let prev_fn_host = self.modes.height_dirty.set_last_fn_host(fn_host);
        if prev_fn_host != fn_host {
            if let Some(prev) = prev_fn_host {
                self.modes.height_dirty.mark_row(crate::modes::DocBlock(prev), None);
            }
            if let Some(cur) = fn_host {
                self.modes.height_dirty.mark_row(crate::modes::DocBlock(cur), None);
            }
        }
        self.flush_height_updates_inner(list_w, viewport_h, live, last_visible, fn_host)
    }

    pub(crate) fn with_height_view<T>(&self, estimate: impl FnOnce(&crate::sections::EstimateView<'_>) -> T) -> T {
        let footnotes = crate::linkpreview::footnotes_now(self);
        let is_read = self.modes.is_read();
        let hidden_footnotes = is_read.then_some(footnotes.as_ref());
        let code_look = |path: &TextPath, block: &CodeBlock, id: Option<marklore_core::BlockId>| {
            self.code_look(path, block, id)
        };
        let view = crate::sections::EstimateView {
            code_look: &code_look,
            details_folded: &crate::sections::default_details_folded,
            hidden_footnotes,
        };
        estimate(&view)
    }

    pub(super) fn estimate_doc_rows(
        &self,
        list_w: f32,
        viewport_h: f32,
        rows: impl IntoIterator<Item = usize>,
        last_visible: Option<usize>,
        fn_host: Option<usize>,
    ) -> Vec<Pixels> {
        let font_px = f32::from(self.style.size);
        let est = crate::sections::EstimateStyle::current(font_px, self.style.line_height);
        let layout = self.column_layout_for(list_w);
        let top_inset = f32::from(self.note_top_inset).max(Self::breadcrumb_bar_height());
        let bottom_pad_px = f32::from(Self::bottom_pad_for_viewport(viewport_h));
        self.with_height_view(|view| {
            crate::sections::estimate_block_heights_by_index(
                |ix| &self.doc.blocks[ix].block,
                &self.places,
                rows,
                &est,
                |ix, indent| self.block_width_and_badge_slot(ix, list_w, layout.eff_col_w, indent).0,
                top_inset,
                |ix| if last_visible == Some(ix) { bottom_pad_px } else { 0.0 },
                |ix, anchor| {
                    let drawn_at_end = view.hidden_footnotes.is_some_and(|f| f.is_def_block(ix));
                    let carries = fn_host == Some(ix);
                    crate::sections::undrawn_row_height(anchor, self.folded_away(ix), drawn_at_end, carries)
                },
                view,
            )
        })
    }

    fn flush_height_updates_inner(
        &mut self,
        list_w: f32,
        viewport_h: f32,
        live: bool,
        last_visible: Option<usize>,
        fn_host: Option<usize>,
    ) -> bool {
        let index = self.is_index_view();
        if !index && !self.modes.height_dirty.is_dirty() {
            return false;
        }
        let (all, vp_h_dirty, doc_rows, doc_ranges, list_ranges) = self.modes.height_dirty.take();
        let item_width = px(list_w - 2.0 * crate::shell_style::layout::NOTE_PAD_X);
        if index {
            if self.sync_index_heights(item_width, all) {
                return true;
            }
            let count = self.list.item_count();
            let mut items: Vec<usize> = Vec::new();
            for b in doc_rows {
                if let Some(item_ix) = self.block_to_list_item(b.0)
                    && item_ix < count
                {
                    items.push(item_ix);
                }
            }
            for r in doc_ranges {
                for b in r.start.0..r.end.0 {
                    if let Some(item_ix) = self.block_to_list_item(b)
                        && item_ix < count
                    {
                        items.push(item_ix);
                    }
                }
            }
            for r in list_ranges {
                let lo = r.start.0.min(count);
                let hi = r.end.0.min(count);
                items.extend(lo..hi);
            }
            items.sort_unstable();
            items.dedup();
            for item_ix in items {
                self.list.remeasure_items(item_ix..item_ix + 1);
            }
            return false;
        }
        let len = self.doc.blocks.len();
        if len == 0 {
            return false;
        }
        if all {
            if live {
                self.modes.height_dirty.record_live_all();
            }
            let layout = self.column_layout_for(list_w);
            let hints = self.estimate_doc_rows(list_w, viewport_h, 0..len, last_visible, fn_host);
            if !live {
                self.modes.estimated_layout = (list_w > 1.0).then_some(layout);
                self.modes.estimated_page_h = viewport_h;
            }
            crate::scrollbar::replace_item_height_hints(
                &self.list,
                (list_w > 1.0).then_some(item_width),
                hints,
            );
            return true;
        }
        let mut rows: Vec<usize> = doc_rows.into_iter().map(|b| b.0).collect();
        for r in doc_ranges {
            rows.extend(r.start.0..r.end.0);
        }
        for r in list_ranges {
            rows.extend(r.start.0..r.end.0);
        }
        if vp_h_dirty {
            if live {
                self.modes.height_dirty.record_live_vp_h();
            } else {
                self.modes.estimated_page_h = viewport_h;
            }
            if let Some(lv) = last_visible {
                rows.push(lv);
            }
            if let Some(fh) = fn_host {
                rows.push(fh);
            }
            for ix in 0..len {
                if crate::sections::block_has_diagram(&self.doc.blocks[ix].block) {
                    rows.push(ix);
                }
            }
        }
        rows.retain(|&ix| ix < len);
        rows.sort_unstable();
        rows.dedup();
        if rows.is_empty() {
            return false;
        }
        if live {
            self.modes.height_dirty.record_live_rows(&rows);
        }
        let heights = self.estimate_doc_rows(list_w, viewport_h, rows.iter().copied(), last_visible, fn_host);
        for (ix, height) in rows.into_iter().zip(heights) {
            self.list.remeasure_item_as(ix, height);
        }
        false
    }

    /// Invalidates cached section places, diagram host widths, and queues a full
    /// height-estimate pass before the next layout.
    pub(super) fn invalidate_places_and_heights(&mut self) {
        self.places_cache.invalidate();
        self.places_rev = 0;
        if let Some(owner_id) = self.modes.folds.owner_id() {
            crate::diagram_view::clear_editor_host_widths(owner_id);
        }
        self.note_heights_all();
    }

    /// The places of the blocks and the text size they are for, unless the text
    /// or a setting changed since they were laid out.
    pub(crate) fn places_now(&self) -> Option<(f32, Vec<crate::sections::Place>)> {
        let font_px = f32::from(self.style.size);
        (self.places_rev == self.doc_rev
            && self.places_cache.matches(font_px, crate::settings::revision(), self.doc.blocks.len()))
        .then(|| (font_px, self.places.clone()))
    }

    pub(crate) fn render_footnotes_section(
        &self,
        this: &Entity<Editor>,
        host_ix: usize,
        max_width: Pixels,
        window: &mut Window,
    ) -> AnyElement {
        let ed_weak = this.downgrade();
        let images = self.image_context(host_ix);
        let host = PreviewHost {
            viewport_h: images.viewport_h,
            footnote_drawn: Some(&self.drag_state().footnote_drawn),
            ..PreviewHost::new(&self.doc, &self.formulas, &self.file, &ed_weak, Some(&images), Some(&self.footnotes))
        };
        let bounds = self.footnote_bounds.clone();
        let fn_drawn = self.drag_state().footnote_drawn.clone();
        let fresh = self.drag_state().fresh_fn_host.clone();
        let section = crate::blockdraw::render_footnotes_section(&host, max_width, &self.style, Some(&self.footnote_bounds), window);
        div()
            .w_full()
            .relative()
            .child(
                canvas(
                    move |_, _, _| {
                        bounds.borrow_mut().clear();
                        fn_drawn.borrow_mut().clear();
                        fresh.set(true);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            )
            .child(section)
            .into_any_element()
    }

    /// Whether top-level block `ix` is a footnote definition hidden from its
    /// inline position in Read mode.
    fn is_read_footnote_def(&self, ix: usize) -> bool {
        self.modes.is_read() && self.footnotes.is_def_block(ix)
    }

    /// Whether top-level block `ix` takes no height of its own in the list
    /// (a footnote definition hidden in Read mode, or an anchor-only block
    /// drawn at height 0 by `render_block`).
    pub(crate) fn block_has_no_row_height(&self, ix: usize) -> bool {
        self.is_read_footnote_def(ix) || self.places.get(ix).is_some_and(|p| p.anchor)
    }

    pub(crate) fn render_block(&self, this: &Entity<Editor>, ix: usize, window: &mut Window, cx: &App) -> AnyElement {
        #[cfg(feature = "shot")]
        {
            crate::diagram_view::begin_row_render(this.entity_id(), self.doc_rev, ix);
            crate::rawdraw::codetoolbar::clear_block_shot_toolbars(this.entity_id(), ix);
        }
        let Some(e) = self.doc.blocks.get(ix) else { return div().into_any_element() };
        let is_read_fn_def = self.is_read_footnote_def(ix);
        let show_footnotes = !self.is_index_view() && self.footnote_host_list_item() == Some(ix);
        if crate::sections::undrawn_row_height(false, self.folded_away(ix), is_read_fn_def, show_footnotes).is_some() {
            return div().into_any_element();
        }
        let place = self.places.get(ix).copied().unwrap_or_default();
        let bottom_pad = self.last_visible_bottom_pad(ix);
        let list_w = self.live_list_width(Some(window));
        let col_w_f = self.column_width_for_list(list_w);
        let col_w = px(col_w_f);
        let eff_col_w = px(self.effective_column_width(list_w, col_w_f));
        let (body_w, reserve_right, badge_slot) =
            self.block_width_and_badge_slot(ix, list_w, f32::from(eff_col_w), place.indent);
        let body_w = px(body_w);
        if is_read_fn_def && show_footnotes {
            let fn_el = self.render_footnotes_section(this, ix, eff_col_w, window);
            return div()
                .w_full()
                .when(bottom_pad > px(0.0), |d| d.pb(bottom_pad))
                .flex()
                .justify_center()
                .child(div().w_full().max_w(col_w).child(fn_el))
                .into_any_element();
        }
        let bc_bar = (ix == 0 && !self.is_index_view()).then(|| self.render_breadcrumb_bar(this, window, cx)).flatten();
        if place.anchor {
            // As `p.anchor-only .raw-inline[data-kind="anchor"]`: 0.75 em,
            // muted at 60 %, 1.4 of its em left of the column (Edit only: the
            // page draws nothing for an empty anchor).
            let fs = 0.75 * f32::from(self.style.size);
            let anchor_row = div()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div().w_full().max_w(col_w).h(px(0.0)).relative().child(
                        div()
                            .absolute()
                            .left(px(-1.4 * fs))
                            .top(px(0.0))
                            .px(px(0.3 * fs))
                            .py(px(0.08 * fs))
                            .font(self.style.font.clone())
                            .text_size(px(fs))
                            .line_height(px(1.3 * fs))
                            .text_color(self.style.muted)
                            .opacity(0.6)
                            .when(!self.modes.is_read(), |d| d.child("#")),
                    ),
                );
            if let Some(bc) = bc_bar {
                return div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(div().w_full().max_w(col_w).child(bc))
                    .child(anchor_row)
                    .into_any_element();
            }
            return anchor_row.into_any_element();
        }
        let first_prompt = (ix == 0).then(|| self.render_first_property_prompt()).flatten();
        let (decor, join) = self.section_decor(this, ix, place, window, cx);
        let badge = self.render_backlink_badge(ix, this);
        let mut body = {
            crate::rawdraw::RULE_JOIN.with(|j| j.set(join));
            let host = EditorHost { ed: self, this };
            let ctx = DrawCtx { style: &self.style, max_width: body_w, wrap: place.wrap_align, room: None };
            let block_el = crate::blockdraw::render_block(&host, &e.block, &TextPath::top(ix), ctx, window);
            crate::rawdraw::RULE_JOIN.with(|j| j.set(None));
            block_el
        };
        if let Some(folded) = self.section_heading_folded(ix) {
            body = crate::sectionfold::section_heading(ix, body, folded);
        }
        let badge_info = badge.map(|b| {
            let badge_top = crate::backlinks::badge_first_line_top(&e.block, &self.style);
            let margin_left = f32::from((eff_col_w - px(place.indent)).max(px(120.0)));
            (b, badge_top, margin_left, badge_slot)
        });
        let wrapped_body = self.wrap_block_container(body, place.indent, reserve_right, badge_info, first_prompt);
        // The note's column: 680 px by default, centred (Electron's `--note-column`).
        div()
            .w_full()
            .when(bottom_pad > px(0.0), |d| d.pb(bottom_pad))
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(col_w)
                    .child({
                        let ed = this.clone();
                        canvas(
                            move |_, _, cx| ed.update(cx, |e, _| e.begin_block_paint(ix)),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_0()
                    })
                    .when(bc_bar.is_some(), |d| d.flex().flex_col())
                    .children(bc_bar)
                    .child(
                        div()
                            .w_full()
                            .relative()
                            .pt(px(place.space_above))
                            .children(decor)
                            .child(wrapped_body)
                            .children(self.section_summary(this, ix)),
                    )
                    .when(show_footnotes, |d| d.child(self.render_footnotes_section(this, ix, eff_col_w, window))),
            )
            .into_any_element()
    }

    /// The width the note's list is drawn at. Code that runs while the list
    /// lays out its rows passes the window: the list's own state is borrowed then.
    pub(crate) fn live_list_width(&self, window: Option<&Window>) -> f32 {
        // Measured in the same frame, before the rows; the shell's width can
        // be one layout ahead of it or behind it.
        let preview_w = self.chrome_insets.get().preview_w;
        if self.last_list_w > 1.0 {
            self.last_list_w
        } else if preview_w > 1.0 {
            preview_w
        } else if let Some(window) = window {
            f32::from(window.viewport_size().width)
        } else {
            f32::from(self.list.viewport_bounds().size.width)
        }
    }

    /// The rows of `table` drawn wherever they are, and what the row whose
    /// cell shows something still being typed depends on beside its cells.
    pub(super) fn table_pins_for(&self, table: &TextPath) -> crate::rawdraw::TablePins {
        use std::hash::{Hash, Hasher};
        let mut pins = crate::rawdraw::TablePins::default();
        let same_table = |p: &TextPath| p.block == table.block && p.steps == table.steps;
        // Its cell in this table, a text of a raw block's too.
        let cell_of = |p: &TextPath| self.cell_path_cached(p).filter(same_table).and_then(|cell| cell.cell);
        let mut pin = |row: Option<usize>| {
            if let Some(r) = row
                && !pins.rows.contains(&r)
            {
                pins.rows.push(r);
            }
        };
        let row_of = |p: &TextPath| cell_of(p).map(|(r, _)| r);
        pin(row_of(&self.caret.path));
        if let Some((r, c)) = cell_of(&self.caret.path)
            && self.marked.is_some()
        {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            c.hash(&mut h);
            self.marked.hash(&mut h);
            pins.preview_row = Some((r, h.finish()));
        }
        if let Some(f) = &self.find
            && let Some(m) = f.current.and_then(|i| f.matches.get(i))
        {
            pin(row_of(&m.text_path(&self.doc)));
        }
        if let Some(path) = self.drag.reveal.pinned_path() {
            pin(row_of(path));
        }
        if let Some(locate) = &self.locate {
            match &locate.loc {
                crate::editsplit::PreviewLocation::Text { path, .. } => pin(row_of(path)),
                crate::editsplit::PreviewLocation::Block {
                    path,
                    kind: marklore_core::srcmap::LocatedBlockKind::TableCell(r, _),
                } => pin(Some(*r).filter(|_| same_table(path))),
                _ => {}
            }
        }
        if let Some(pop) = &self.math_pop {
            let p = pop.target.path();
            pin(row_of(p));
            if let Some((r, c)) = cell_of(p) {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                pins.preview_row.hash(&mut h);
                c.hash(&mut h);
                if let crate::mathpop::PopTarget::Inline { at, .. } = &pop.target {
                    at.hash(&mut h);
                }
                pop.preview.hash(&mut h);
                pins.preview_row = Some((r, h.finish()));
            }
        }
        pins
    }

    pub(crate) fn prepare_table_viewport(
        &self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
    ) -> Vec<gpui::Entity<u64>> {
        let dpr = if scale_factor > 0.0 { scale_factor } else { 1.0 };
        let overdraw = if self.list.is_scrollbar_dragging() {
            px(0.0)
        } else {
            px(crate::scrollbar::OVERDRAW)
        };
        self.table_hits.prepare_viewport(bounds.top(), bounds.bottom(), overdraw, |block| {
            let item = self.block_to_list_item(block)?;
            let &old_y = self.drag.row_ys.get(&item)?;
            let (cur_y, _) = self.list.item_span_snapped_untracked(item, dpr)?;
            Some(cur_y - old_y)
        })
    }

    fn needs_post_paint_core(&self, window: &Window) -> bool {
        if !self.paint_shows_doc()
            || !self.drag.fresh_blocks.borrow().is_empty()
            || self.drag.fresh_fn_host.get()
            || self.img_edit.hits.has_pending()
            || self.has_pending_pin()
            || self.drag.pending_drag_sample.is_some()
            || (self.dragging && self.drag.edge_track.is_parked())
            || self.math_pop.is_some()
            || self.last_post_img_state != (self.image_editing(), crate::settings::revision())
        {
            return true;
        }
        let dpr = window.scale_factor();
        (dpr > 0.0 && (dpr - self.drag.last_scale_factor).abs() > 0.001)
            || self.drag.row_ys_stale(&self.list, dpr)
    }

    pub(crate) fn image_context(&self, block_ix: usize) -> crate::images::ImageContext {
        crate::images::ImageContext {
            store: self.images.clone(),
            note_path: self.file.clone(),
            library_root: self.library_root.clone(),
            block_ix,
            viewport_h: self.viewport_h,
            hits: self.image_editing().then(|| self.img_edit.hits.clone()),
            layout: None,
        }
    }

    pub(crate) fn bottom_pad_for_viewport(viewport_h: f32) -> Pixels {
        px((viewport_h * 0.25).clamp(80.0, 200.0))
    }

    pub(crate) fn last_visible_bottom_pad(&self, ix: usize) -> Pixels {
        if !self.is_index_view() && self.last_visible_row() == Some(ix) {
            Self::bottom_pad_for_viewport(self.viewport_height(None))
        } else {
            px(0.0)
        }
    }

    /// Keeps the shell's focus origin current when focus moves between the
    /// note's own panes (rich and source in split view). Focus changes no
    /// longer render the shell, so the origin is captured from focus events.
    fn sync_focus_origin_subs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handles = crate::breadcrumb::note_focus_handles(self, cx);
        if self.focus_origin_subs.as_ref().is_some_and(|(old, _)| *old == handles) {
            return;
        }
        let subs = handles
            .iter()
            .map(|h| {
                cx.on_focus(h, window, |ed, window, cx| {
                    if let Some(shell) = ed.ai_marks.shell.clone() {
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |s, cx| s.capture_focus_origin(window, cx));
                        });
                    }
                })
            })
            .collect();
        self.focus_origin_subs = Some((handles, subs));
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn has_autoscroll_task(&self) -> bool {
        self.autoscroll.is_some() && self.autoscroll_frame
    }

    pub(crate) fn has_composition_before(&self) -> bool {
        self.composition_before.is_some()
    }
    /// Ends every older jump, waiting or already gliding, before a hand moves
    /// the page. The wheel and the scroll bar come here through
    /// [`crate::smooth_scroll::SmoothScroller::end_jumps`].
    pub(crate) fn end_navigation_before_scroll(&mut self) -> bool {
        let had_pending = self.pending_index_scroll.take().is_some();
        self.zoom_pin = None;
        self.clear_reading_pin();
        self.cancel_reveal() || had_pending
    }

    pub(crate) fn top_own_l3_modal(&self) -> Option<EditorL3Modal> {
        if self.modal_dialog.is_some() {
            Some(EditorL3Modal::Dialog)
        } else if self.diagram_viewer.is_some() {
            Some(EditorL3Modal::DiagramViewer)
        } else if self.backlinks.repair_dialog.is_some() {
            Some(EditorL3Modal::Repair)
        } else {
            None
        }
    }

    pub(crate) fn has_own_l3_modal(&self) -> bool {
        self.top_own_l3_modal().is_some()
    }

    pub(crate) fn has_l3_modal(&self) -> bool {
        self.shell_modal_open || self.has_own_l3_modal()
    }

    pub(crate) fn open_dialog(&mut self, dlg: crate::dialog::ModalDialog, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_pressed_mark();
        self.stop_drag();
        self.cancel_index_drag(cx);
        self.stop_source_scrolling(cx);
        self.leave_image_box(cx);
        self.modal_dialog = Some(dlg);
        if !self.shell_modal_open {
            self.dialog_focus.sync(true, &self.focus, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_dialog.take().is_some() {
            let prev = self.dialog_focus.close_taking_prev();
            self.restore_focus_after_own_modal(prev, window, cx);
            cx.notify();
        }
    }

    pub(crate) fn render_own_l3_modals(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(el) = self.render_repair_dialog(window, cx) {
            out.push(el);
        }
        if let Some(el) = self.render_diagram_viewer(window, cx) {
            out.push(el);
        }
        if let Some(el) = self.modal_dialog.as_ref().map(|d| d.render(&self.dialog_focus)) {
            out.push(el);
        }
        out
    }

    pub(crate) fn focus_own_l3_modal(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.top_own_l3_modal() {
            Some(crate::editor::EditorL3Modal::Dialog) => {
                window.focus(&self.dialog_focus.handle, cx);
                true
            }
            Some(crate::editor::EditorL3Modal::DiagramViewer) => {
                if let Some(fh) = self.diagram_viewer_focus_handle() {
                    window.focus(&fh, cx);
                    true
                } else {
                    false
                }
            }
            Some(crate::editor::EditorL3Modal::Repair) => {
                window.focus(&self.backlinks.repair_focus.handle, cx);
                true
            }
            None => false,
        }
    }

    pub(crate) fn restore_focus_after_own_modal(
        &mut self,
        prev: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shell_modal_open || self.focus_own_l3_modal(window, cx) {
            return;
        }
        let valid = prev.filter(|p| {
            if *p == self.dialog_focus.handle || *p == self.backlinks.repair_focus.handle {
                return false;
            }
            if let Some(te) = self.title_edit() {
                let tfh = gpui::Focusable::focus_handle(te.input().read(cx), cx);
                if tfh == *p {
                    return !te.renaming();
                }
            }
            if gpui::Focusable::focus_handle(self.find_input.read(cx), cx) == *p {
                return self.find.is_some() && p.is_rendered(window);
            }
            if let Some(f) = &self.find
                && gpui::Focusable::focus_handle(f.replace_input.read(cx), cx) == *p
            {
                return f.replace_open && p.is_rendered(window);
            }
            if *p == self.focus {
                return !self.modes.is_source();
            }
            if self.modes.source_focus.as_ref() == Some(p) {
                return self.modes.source.is_some() && (self.modes.is_source() || self.is_split_shown());
            }
            p.is_rendered(window)
        });
        if let Some(fh) = valid {
            window.focus(&fh, cx);
        } else {
            let fallback = crate::breadcrumb::note_focus_handles(self, cx)
                .into_iter()
                .next()
                .unwrap_or_else(|| self.focus.clone());
            window.focus(&fallback, cx);
        }
    }

    /// Closes every transient editor float after the page under them actually
    /// scrolled or changed size (text zoom or inline diagram zoom).
    pub(crate) fn dismiss_floating_on_viewport_change(
        &mut self,
        kind: ViewportChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            ViewportChange::PageScroll => {}
            ViewportChange::PageLayout => {
                crate::smooth_scroll::note_view_scroll(cx.entity_id(), cx);
            }
            ViewportChange::SharedTextSize => {
                crate::smooth_scroll::note_view_scroll(cx.entity_id(), cx);
                if let Some(src) = self.modes.source.as_ref().map(|s| s.entity_id()) {
                    crate::smooth_scroll::note_view_scroll(src, cx);
                }
            }
        }
        if self.has_peek_wait() {
            self.stop_peek_waits(cx);
        }
        if let Some(pk) = self.note_peek().cloned() {
            let page = cx.entity_id();
            pk.update(cx, |p, cx| p.close_contents(Some(page), cx));
        }
        if self.link_hover.is_pointer_active()
            || self.is_preview_visible(cx)
            || self.backlinks.card.as_ref().is_some_and(|c| !c.pinned)
        {
            self.dismiss_link_tooltip(false, cx);
            self.dismiss_link_preview(false, cx);
            if self.backlinks.card.as_ref().is_some_and(|c| !c.pinned) {
                self.close_backlinks_card(cx);
            }
        }
        match kind {
            ViewportChange::SharedTextSize => {
                if self.ctx_menu.is_some() {
                    self.close_ctx_menu(true, window, cx);
                }
            }
            ViewportChange::PageScroll | ViewportChange::PageLayout => {
                self.close_page_ctx_menu(true, window, cx);
            }
        }
        if self.breadcrumb.has_open_menu() {
            self.close_breadcrumb_menu(cx);
        }
        if self.link_box.is_some() {
            self.close_link_box(true, window, cx);
        }
        if self.color_picker.open.is_some() {
            self.close_color_picker(true, window, cx);
        }
        if self.bubble.is_shown() {
            if self.bubble.focus.is_focused(window) {
                window.focus(&self.focus, cx);
            }
            self.bubble.clear_shown();
            cx.notify();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditorL3Modal {
    Dialog,
    Repair,
    DiagramViewer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewportChange {
    /// Page scrolled via `SmoothScroller` (already emitted `note_view_scroll`).
    PageScroll,
    /// Page layout changed without `SmoothScroller` (e.g. inline diagram zoom).
    PageLayout,
    /// Shared body text size changed (affects both rich page and split source pane).
    SharedTextSize,
}

fn on_editor_action<A: gpui::Action>(
    d: gpui::Div,
    cx: &mut Context<Editor>,
    f: impl Fn(&mut Editor, &A, &mut Window, &mut Context<Editor>) + 'static,
) -> gpui::Div {
    d.on_action(cx.listener(move |e, a: &A, w, cx| {
        if !e.has_l3_modal() {
            f(e, a, w, cx);
            e.step_new_caret_reveal(w, cx);
        }
    }))
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _editor_lease = enter_editor_lease();
        self.gap_at_caret();
        if self.editable {
            self.reveal_caret_fold();
        }
        if self.ctx_menu.as_ref().is_some_and(|m| !m.focus.is_focused(window)) {
            self.ctx_menu = None;
        }
        if !self.shell_modal_open {
            if self.modal_dialog.is_some() {
                self.dialog_focus.sync(true, &self.focus, window, cx);
            } else {
                self.dialog_focus.close();
            }
        }
        if self.has_own_l3_modal() {
            self.stop_drag();
            self.cancel_index_drag(cx);
        }
        self.sync_math_pop_focus(window, cx);
        self.reconcile_breadcrumb_focus(window, cx);
        self.sync_focus_origin_subs(window, cx);
        if self.drag.leave_subs.is_none() {
            let focus = self.focus.clone();
            self.drag.leave_subs = Some(crate::find::input_drag::watch_drag_end(
                &focus,
                window,
                cx,
                |e, _, cx| {
                    let stopped = e.finish_drag(cx);
                    if stopped {
                        cx.notify();
                    }
                    stopped
                },
            ));
        }
        if !self.doc.blocks.is_empty() {
            self.smooth_scroll.warm_ahead_if_idle(window);
        }
        let t_render = crate::trace::begin();
        self.table_hits.begin_paint();
        self.snapshot_images();
        self.follow_note_with_drop_line();
        if self.prop_card.source_emptied {
            // Changing the note while it is drawn would tell no one.
            cx.defer_in(window, |e, _, cx| {
                if e.prop_card.source_emptied {
                    e.take_away_emptied_frontmatter(cx);
                }
            });
        }
        self.modes.end_preview_press();
        if self.card_drag().is_some() {
            self.flush_drag_move(cx);
        }
        #[cfg(feature = "shot")]
        crate::diagram_view::prune_invisible_paint_state(cx.entity_id(), self.doc_rev);
        let touch = self.outline_touch.take();
        self.sync_footnotes_with(touch);
        self.sync_backlinks_if_needed(cx);
        self.sync_prop_card_leading_h1();
        let cur_anchor_mode = crate::settings::current().outline_anchors;
        if self.outline_anchors_mode != cur_anchor_mode {
            self.outline_anchors_mode = cur_anchor_mode;
            self.outline_dirty = true;
        }
        let after_anchor = cur_anchor_mode != crate::settings::OutlineAnchorsMode::Off
            && touch.is_some_and(|t| {
                t.lo > 0 && self.places.get(t.lo - 1).is_some_and(|p| p.anchor)
            });
        let count_changed = touch.is_some_and(|t| t.old_hi != t.new_hi);
        let in_index_view = self.is_index_view();
        if !in_index_view
            && self.index_view.as_mut().is_some_and(|ix| {
                std::mem::replace(&mut ix.outline_slots_rev, u64::MAX) != u64::MAX
            })
        {
            self.outline_dirty = true;
        }
        let outline_stale = !in_index_view
            && (self.outline_dirty
                || (self.outline_rev != self.doc_rev
                    && (after_anchor
                        || !crate::outline::splice_if_spared(
                            &self.doc,
                            &mut self.outline_flags,
                            &mut self.outline_items,
                            touch,
                            self.doc_rev,
                        ))));
        if !in_index_view {
            self.outline_rev = self.doc_rev;
            self.outline_dirty = false;
        }
        if outline_stale {
            let t_ol = crate::trace::begin();
            let block_counts: std::collections::HashMap<usize, usize> = self
                .backlinks
                .targets
                .iter()
                .map(|t| (t.block_ix, t.own_count))
                .collect();
            self.outline_items = Rc::new(marklore_core::outline::extract_outline_with_anchors(
                &self.doc,
                cur_anchor_mode.to_core(),
                &block_counts,
            ));
            self.outline_flags = crate::outline::outline_flags(&self.doc);
            crate::trace::end(t_ol, "outline", "extract");
            self.refresh_breadcrumb_title();
            self.last_spy_sent = None;
            self.emit_event(EditorEvent::OutlineItems(self.outline_items.clone()), cx);
        } else if !in_index_view && count_changed {
            self.last_spy_sent = None;
            self.emit_event(EditorEvent::OutlineItems(self.outline_items.clone()), cx);
        }
        if self.prepare_folds(window, cx) {
            // The outline's buttons may be drawn already, and a refresh asked for
            // while drawing is dropped: draw all again in the next one.
            window.on_next_frame(|window, _| window.refresh());
        }
        if let Some(src) = self.modes.source.as_ref().filter(|_| self.modes.is_source())
            && let Some(list) = self.modes.source_list.as_ref()
        {
            let id = src.entity_id();
            if self.source_list.as_ref().is_none_or(|(prev, _)| *prev != id) {
                self.source_list = Some((id, list.clone()));
            }
        } else {
            self.source_list = None;
        }
        self.sync_scale_factor(window.scale_factor());
        if let Some(el) = self.render_source(window, cx) {
            crate::trace::end(t_render, "render", "");
            return el;
        }
        if self.prop_card.editing.is_some() {
            if self.prop_input_focused(window, cx) {
                self.prop_card.edit_saw_focus = true;
            } else if self.prop_card.edit_saw_focus {
                let commit_ed = cx.entity();
                window.defer(cx, move |window, cx| {
                    commit_ed.update(cx, |e, cx| e.commit_prop_edit_only(false, window, cx));
                });
            }
        }
        self.viewport_h = f32::from(self.list.viewport_bounds().size.height);
        let previous_w = self.last_list_w;
        let live = self.modes.window_live_resize.get();
        let correcting = std::mem::take(&mut self.modes.width_follow_up);
        let preview_w = self.chrome_insets.get().preview_w;
        // Seed the first frame and keep tracking the shell during live resize.
        // Otherwise keep the measured width until the pane has been laid out.
        if (live || previous_w <= 1.0) && preview_w > 1.0 && (preview_w - previous_w).abs() > 0.5 {
            self.last_list_w = preview_w;
        }
        let inset = px(self.toolbar_note_top(window).max(Self::breadcrumb_bar_height()));
        let prev_inset = self.note_top_inset;
        crate::smooth_scroll::set_first_item_inset(&self.list, &mut self.note_top_inset, inset);
        if (f32::from(self.note_top_inset) - f32::from(prev_inset)).abs() > 0.5 {
            self.note_height_row(0, false);
        }
        // Recompute section places only when document content or zoom size changes.
        let font_px = f32::from(self.style.size);
        let settings_rev = crate::settings::revision();
        if self.places_rev != self.doc_rev
            || !self.places_cache.matches(font_px, settings_rev, self.doc.blocks.len())
        {
            let t_places = crate::trace::begin();
            let changed = self.places_cache.sync(
                &self.doc.blocks,
                font_px,
                settings_rev,
                touch,
                self.places_rev,
                self.doc_rev,
                &mut self.places,
            );
            self.note_height_rows(changed, false);
            self.places_rev = self.doc_rev;
            crate::trace::end(t_places, "places", "");
        }
        if self.prepare_index_view_render(window, cx)
            && let Some((anchor, expand)) = self.pending_index_scroll.take()
        {
            self.restore_nav_anchor_opts(&anchor, expand, window, cx);
        }
        // The list has this frame's rows now: what was painted is carried on
        // to them, or forgotten when it belongs to others.
        if self.has_l3_modal() {
            self.clear_pressed_mark();
        }
        if self.height_rows_ready()
            && let Some((pin_blocks, scroll_gen)) = self.modes.height_dirty.take_keep_reading_line()
        {
            self.capture_reading_pin(&pin_blocks, scroll_gen);
        }
        self.sync_cached_hit_positions();
        self.step_new_caret_reveal(window, cx);
        self.begin_hit_frame(self.last_list_w);
        self.snapshot_bubble_anchor();
        let this = cx.entity();
        crate::motion::register_note_hover_owner(this.entity_id(), self.list.clone(), self.toolbar_cover());
        let name = self.file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let zoom_badge = if self.body_size != crate::settings::BODY_SIZE_DEFAULT { format!("{} px · ", self.body_size) } else { String::new() };
        let header = format!(
            "{}{} · {}{} · {} · Ctrl+S saves",
            if self.dirty { "● " } else { "" },
            name,
            zoom_badge,
            self.status,
            self.backend
        );
        let show_debug = debug_bar_enabled();
        let banner = if show_debug {
            Some((self.style.muted, header))
        } else if (!self.editable && self.modes.mode == crate::modes::Mode::Edit) || self.modes.save_failed {
            let color = if self.modes.save_failed {
                crate::theme::palette().danger
            } else {
                self.style.muted
            };
            Some((color, self.status.clone()))
        } else {
            None
        };
        let unlisted_title = self.render_unlisted_title(cx);
        let items = this.clone();
        let key_ctx = if self.is_index_view() && self.index_row_focused() {
            "Editor IndexView"
        } else {
            "Editor"
        };
        let out = div()
            .key_context(key_ctx)
            .track_focus(&self.focus)
            .map(|d| crate::modes::editor_actions(d, cx))
            .map(|d| Self::bind_index_extra_actions(d, cx))
            .on_action(cx.listener(|e, _: &crate::ctxmenu::OpenContextMenu, w, cx| {
                if !e.index_row_focused() && !e.has_l3_modal() && e.focus.is_focused(w) {
                    e.open_ctx_menu_at_caret(w, cx);
                } else {
                    cx.propagate();
                }
            }))
            .map(|d| on_editor_action(d, cx, Self::backspace))
            .map(|d| on_editor_action(d, cx, Self::delete))
            .map(|d| on_editor_action(d, cx, Self::enter))
            .map(|d| on_editor_action(d, cx, Self::shift_enter))
            .map(|d| on_editor_action(d, cx, Self::mod_enter))
            .map(|d| on_editor_action(d, cx, Self::tab))
            .map(|d| on_editor_action(d, cx, Self::shift_tab))
            .map(|d| on_editor_action(d, cx, Self::left))
            .map(|d| on_editor_action(d, cx, Self::right))
            .map(|d| on_editor_action(d, cx, Self::select_left))
            .map(|d| on_editor_action(d, cx, Self::select_right))
            .map(|d| on_editor_action(d, cx, Self::up))
            .map(|d| on_editor_action(d, cx, Self::down))
            .map(|d| on_editor_action(d, cx, Self::home))
            .map(|d| on_editor_action(d, cx, Self::end))
            .map(|d| on_editor_action(d, cx, Self::page_up))
            .map(|d| on_editor_action(d, cx, Self::page_down))
            .map(|d| on_editor_action(d, cx, Self::select_up))
            .map(|d| on_editor_action(d, cx, Self::select_down))
            .map(|d| on_editor_action(d, cx, Self::select_home))
            .map(|d| on_editor_action(d, cx, Self::select_end))
            .map(|d| on_editor_action(d, cx, Self::doc_start))
            .map(|d| on_editor_action(d, cx, Self::doc_end))
            .map(|d| on_editor_action(d, cx, Self::select_doc_start))
            .map(|d| on_editor_action(d, cx, Self::select_doc_end))
            .map(|d| on_editor_action(d, cx, Self::para_up))
            .map(|d| on_editor_action(d, cx, Self::para_down))
            .map(|d| on_editor_action(d, cx, Self::select_para_up))
            .map(|d| on_editor_action(d, cx, Self::select_para_down))
            .map(|d| on_editor_action(d, cx, Self::save))
            .map(|d| on_editor_action(d, cx, Self::undo))
            .map(|d| on_editor_action(d, cx, Self::redo))
            .map(|d| on_editor_action(d, cx, Self::zoom_in))
            .map(|d| on_editor_action(d, cx, Self::zoom_out))
            .map(|d| on_editor_action(d, cx, Self::zoom_reset))
            .map(|d| on_editor_action(d, cx, Self::select_all))
            .map(|d| on_editor_action(d, cx, Self::copy))
            .map(|d| on_editor_action(d, cx, Self::cut))
            .map(|d| on_editor_action(d, cx, Self::paste))
            .map(|d| on_editor_action(d, cx, Self::word_left))
            .map(|d| on_editor_action(d, cx, Self::word_right))
            .map(|d| on_editor_action(d, cx, Self::select_word_left))
            .map(|d| on_editor_action(d, cx, Self::select_word_right))
            .map(|d| on_editor_action(d, cx, Self::delete_word_left))
            .map(|d| on_editor_action(d, cx, Self::delete_word_right))
            .map(|d| on_editor_action(d, cx, |e, _: &OpenFind, window, cx| e.open_find(window, cx)))
            .map(|d| on_editor_action(d, cx, |e, _: &FindNext, window, cx| {
                if e.find.is_some() {
                    e.step_find(true, window, cx);
                }
            }))
            .map(|d| on_editor_action(d, cx, |e, _: &FindPrev, window, cx| {
                if e.find.is_some() {
                    e.step_find(false, window, cx);
                }
            }))
            .map(|d| on_editor_action(d, cx, |e, _: &CloseFind, window, cx| {
                if e.cancel_image_gesture(cx) {
                    return;
                }
                if e.breadcrumb.has_open_menu() {
                    e.close_breadcrumb_menu(cx);
                } else if e.is_preview_visible(cx) && !e.is_preview_pinned(cx) {
                    e.dismiss_link_preview(true, cx);
                } else if e.backlinks.card.is_some() {
                    e.close_backlinks_card(cx);
                } else if e.try_index_escape(window, cx) {
                } else if e.find.is_some() {
                    e.close_find(window, cx);
                } else if e.prop_card.source_open.is_some() {
                    e.exit_frontmatter_source(window, cx);
                } else if e.raw_block_open().is_some() {
                    e.exit_raw_block(false, window, cx);
                } else if e.close_diagram_escape(window, cx) {
                } else if e.math_pop.is_some() {
                    e.finish_math_pop(false, cx);
                    window.focus(&e.focus, cx);
                } else if e.math_edit.open.is_some() {
                    e.close_math_escape(window, cx);
                }
            }))
            .map(|d| on_editor_action(d, cx, |e, _: &EditLink, window, cx| {
                if e.toolbar_source().is_some() {
                    e.open_source_link_form(window, cx);
                } else {
                    e.open_link_box(window, cx);
                }
            }))
            .map(|d| on_editor_action(d, cx, |e, _: &ToggleBold, _, cx| {
                e.toggle_format(marklore_core::rules::FormatMark::Strong, cx);
            }))
            .map(|d| on_editor_action(d, cx, |e, _: &ToggleItalic, _, cx| {
                e.toggle_format(marklore_core::rules::FormatMark::Em, cx);
            }))
            .map(|el| toolbar::bind_editor_actions(el, cx))
            .map(|d| on_editor_action(d, cx, |e, _: &crate::bubble::FocusBubble, window, cx| {
                e.focus_bubble(window, cx);
            }))
            // Before the click of a listed row, which keeps the event from the page.
            .capture_any_mouse_up(cx.listener(|e, ev: &gpui::MouseUpEvent, _, _| {
                if ev.button == MouseButton::Left { e.end_index_press(); }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|e, ev: &gpui::MouseUpEvent, window, cx| {
                if !e.handle_index_drag_up(ev.position, cx) { e.release_at(ev, window, cx); }
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|e, ev: &gpui::MouseUpEvent, window, cx| {
                if !e.handle_index_drag_up(ev.position, cx) { e.release_at(ev, window, cx); }
            }))
            // A drag past the window's edge: the window holds the mouse, but
            // no element is under the pointer there, so this listens to every
            // move rather than to moves over the editor. A shell dialog owns
            // the whole window, including these capture-phase handlers.
            .when(!self.shell_modal_open, |d| d.child({
                let mover = this.clone();
                let zoomer = this.clone();
                let ctx_mouse = this.clone();
                canvas(
                    |area, window, _| window.insert_hitbox(area, gpui::HitboxBehavior::Normal),
                    move |_, editor_hit, window, cx| {
                        ctx_mouse.read(cx).modes.note_page_hit(editor_hit.clone());
                        let ctx_mouse = ctx_mouse.clone();
                        let up_mouse = ctx_mouse.clone();
                        let hit = editor_hit.clone();
                        window.on_mouse_event(move |ev: &gpui::MouseUpEvent, phase, _window, cx| {
                            if ev.button != MouseButton::Left {
                                return;
                            }
                            if phase == DispatchPhase::Capture {
                                let end = up_mouse.clone();
                                cx.defer(move |cx| end.read(cx).clear_pressed_mark());
                            } else if phase == DispatchPhase::Bubble {
                                up_mouse.read(cx).clear_pressed_mark();
                            }
                        });
                        window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble {
                                if ctx_mouse.read(cx).modes.has_active_preview_press() {
                                    ctx_mouse.update(cx, |e, _| e.modes.end_preview_press());
                                }
                                return;
                            }
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            ctx_mouse.read(cx).clear_pressed_mark();
                            // A press is no rest: what was waiting for one does not open.
                            if ctx_mouse.read(cx).has_peek_wait() {
                                ctx_mouse.update(cx, |e, cx| e.stop_peek_waits(cx));
                            }
                            if ctx_mouse.read(cx).link_hover.is_pointer_active() {
                                ctx_mouse.update(cx, |e, cx| e.dismiss_link_tooltip(true, cx));
                            }
                            if ev.button != MouseButton::Left
                                && ctx_mouse.read(cx).index_view.as_ref().is_some_and(|ix| ix.drag.is_some())
                            {
                                ctx_mouse.update(cx, |e, cx| {
                                    e.cancel_index_drag(cx);
                                });
                                // The middle button ends the move and opens nothing.
                                if ev.button == MouseButton::Middle {
                                    cx.stop_propagation();
                                }
                            }
                            let (ctx_hit, bar_bounds, link_hit, in_card, bubble_hit, picker_hit, view_bounds, has_menu, has_float, has_dialog) = {
                                let e = ctx_mouse.read(cx);
                                (
                                    e.ctx_menu_contains(ev.position),
                                    e.find_bar_bounds(),
                                    e.link_box.is_some() && e.link_box_bounds().is_some_and(|b| b.contains(&ev.position)),
                                    e.backlinks.card_bounds().is_some_and(|b| b.contains(&ev.position))
                                        || e.preview_contains(ev.position, cx),
                                    e.bubble_bounds().is_some_and(|b| b.contains(&ev.position)),
                                    e.color_picker.open.is_some() && e.color_picker_bounds().is_some_and(|b| b.contains(&ev.position)),
                                    e.list.viewport_bounds(),
                                    e.ctx_menu.is_some(),
                                    e.has_dismissible_float(cx),
                                    e.has_l3_modal(),
                                )
                            };
                            if has_dialog {
                                return;
                            }
                            let in_view = view_bounds.contains(&ev.position) && hit.is_hovered(window);
                            let (in_preview, need_press_update) = {
                                let e = ctx_mouse.read(cx);
                                let in_preview = in_view
                                    && !e.preview_overlay_contains(ev.position, cx)
                                    && matches!(ev.button, MouseButton::Left | MouseButton::Right);
                                (in_preview, in_preview || e.modes.has_preview_press_state())
                            };
                            let fresh_press = if need_press_update {
                                ctx_mouse.update(cx, |e, _| {
                                    if in_preview {
                                        e.modes
                                            .begin_preview_press(
                                                e.painted_doc_rev,
                                                e.doc_rev,
                                                ev.button,
                                                ev.click_count,
                                                true,
                                            )
                                            .is_some()
                                    } else {
                                        e.modes.clear_non_preview_press(ev.button, ev.click_count);
                                        false
                                    }
                                })
                            } else {
                                false
                            };
                            if fresh_press {
                                let end_mouse = ctx_mouse.clone();
                                cx.defer(move |cx| {
                                    if end_mouse.read(cx).modes.has_active_preview_press() {
                                        end_mouse.update(cx, |e, _| e.modes.end_preview_press());
                                    }
                                });
                            }
                            if has_float {
                                let restore_focus = ev.button != MouseButton::Right && in_view;
                                ctx_mouse.update(cx, |e, cx| {
                                    let press = if fresh_press && ev.button == MouseButton::Left {
                                        e.painted_card_press(ev.position)
                                    } else {
                                        None
                                    };
                                    e.dismiss_floats(
                                        crate::ctxmenu::FloatDismiss::ForPress {
                                            pos: ev.position,
                                            in_view,
                                            restore_focus,
                                        },
                                        window,
                                        cx,
                                    );
                                    if let Some(hit) = press.and_then(|press| press.after_commit(e)) {
                                        e.modes.card_hit = Some(hit);
                                    }
                                });
                            }
                            if ev.button == MouseButton::Left && in_preview {
                                ctx_mouse.update(cx, |e, cx| {
                                    if !e.paint_is_stale(e.doc_rev()) || e.card_hit().is_some() {
                                        e.end_navigation_before_scroll();
                                        e.note_manual_scroll(cx);
                                    }
                                    if !e.is_split_shown() && e.use_card_text(None, ev, window, cx) {
                                        cx.stop_propagation();
                                    }
                                });
                            }
                            if ev.button == MouseButton::Right {
                                if ctx_hit || link_hit || bubble_hit || picker_hit {
                                    // Let overlay buttons handle right-click without opening ctx_menu.
                                    if !bubble_hit {
                                        cx.stop_propagation();
                                    }
                                } else if in_view
                                    && !in_card
                                    && !bar_bounds.is_some_and(|b| b.contains(&ev.position))
                                {
                                    cx.stop_propagation();
                                    ctx_mouse.update(cx, |e, cx| {
                                        if !e.try_open_index_ctx_menu(ev.position, window, cx) {
                                            e.open_ctx_menu(ev.position, window, cx);
                                        }
                                    });
                                } else if has_menu {
                                    ctx_mouse.update(cx, |e, cx| e.close_ctx_menu(false, window, cx));
                                }
                            } else if has_menu && !ctx_hit {
                                ctx_mouse.update(cx, |e, cx| e.close_ctx_menu(in_view, window, cx));
                            }
                        });
                        let mover = mover.clone();
                        let hit = editor_hit.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                if mover.read(cx).index_view.as_ref().is_some_and(|ix| ix.drag.is_some()) {
                                    mover.update(cx, |e, cx| {
                                        e.handle_index_drag_move(ev.position, ev.pressed_button == Some(MouseButton::Left), cx);
                                    });
                                }
                            } else if phase == DispatchPhase::Bubble {
                                crate::links::dispatch_editor_pointer_move(&mover, ev, hit.is_hovered(window), window, cx);
                            }
                        });
                        let zoomer = zoomer.clone();
                        window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
                            // The diagram viewer takes the wheel itself (zoom).
                            if zoomer.read(cx).diagram_viewer.is_some() {
                                return;
                            }
                            if zoomer.read(cx).preview_contains(ev.position, cx) {
                                return;
                            }
                            if zoomer.read(cx).backlinks.repair_dialog.as_ref().is_some_and(|dlg| {
                                dlg.bounds.get().is_some_and(|b| b.contains(&ev.position))
                                    || dlg.scroll.bounds().contains(&ev.position)
                            }) {
                                return;
                            }
                            if zoomer.read(cx).has_l3_modal() {
                                if crate::smooth_scroll::is_capture(phase) {
                                    cx.stop_propagation();
                                }
                                return;
                            }
                            if zoomer.read(cx).backlinks.card_bounds().is_some_and(|b| b.contains(&ev.position))
                                || zoomer.read(cx).link_picker_bounds().is_some_and(|b| b.contains(&ev.position))
                                || zoomer.read(cx).toolbar_form_bounds().is_some_and(|b| b.contains(&ev.position))
                                || zoomer.read(cx).math_pop_bounds().is_some_and(|b| b.contains(&ev.position))
                                || zoomer.read(cx).breadcrumb.menu_bounds.get().is_some_and(|b| b.contains(&ev.position))
                            {
                                return;
                            }
                            if crate::smooth_scroll::is_capture(phase) {
                                let wheel = crate::smooth_scroll::ctrl_wheel_action_at(
                                    ev,
                                    cx.background_executor().now(),
                                );
                                if wheel != crate::smooth_scroll::CtrlWheel::Pass
                                    && zoomer.update(cx, |e, _| {
                                        e.sync_cached_hit_positions();
                                        let bodies = e.drag_state().diagram_bodies.borrow();
                                        crate::diagram_view::diagram_takes_scroll(&bodies, ev.position, true)
                                    })
                                {
                                    return;
                                }
                                match wheel {
                                    crate::smooth_scroll::CtrlWheel::Swallow => {
                                        // The narrow library overlays this editor. Its wheel must reach the tree.
                                        if editor_hit.should_handle_scroll(window) {
                                            cx.stop_propagation();
                                        }
                                    }
                                    crate::smooth_scroll::CtrlWheel::Zoom(step) => {
                                        if !editor_hit.should_handle_scroll(window) {
                                            return;
                                        }
                                        cx.stop_propagation();
                                        zoomer.update(cx, |e, cx| {
                                            let before = e.body_size;
                                            e.step_body_size(step, cx);
                                            if e.body_size != before {
                                                e.dismiss_floating_on_viewport_change(ViewportChange::SharedTextSize, window, cx);
                                            }
                                        });
                                    }
                                    crate::smooth_scroll::CtrlWheel::Pass => {
                                        // Let an inner wide box decide first in Bubble; if it moves sideways,
                                        // dismiss floats after the event finishes.
                                        if editor_hit.should_handle_scroll(window)
                                            && zoomer.read(cx).list.viewport_bounds().contains(&ev.position)
                                        {
                                            let page = zoomer.downgrade();
                                            crate::smooth_scroll::after_own_move(zoomer.entity_id(), window, cx, move |window, cx| {
                                                let _ = page.update(cx, |e, cx| {
                                                    e.dismiss_floating_on_viewport_change(ViewportChange::PageScroll, window, cx);
                                                });
                                            });
                                        }
                                    }
                                }
                                return;
                            }
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            if crate::smooth_scroll::ctrl_wheel_action_at(
                                ev,
                                cx.background_executor().now(),
                            ) != crate::smooth_scroll::CtrlWheel::Pass
                            {
                                return;
                            }
                            // The narrow library overlays this editor. Its wheel must reach the tree.
                            if !editor_hit.should_handle_scroll(window) {
                                return;
                            }
                            let view = zoomer.read(cx).list.viewport_bounds();
                            if !view.contains(&ev.position) {
                                return;
                            }
                            // Wheel notches glide on the spring; touchpad
                            // input is smoothed to an even pace per frame
                            // (Electron's setting 触控板、滚轮与滚动条).
                            let smooth = zoomer.read(cx).smooth_scroll.clone();
                            if let Some(outcome) = smooth.wheel(ev, view.size, window, cx) {
                                if outcome.used {
                                    cx.stop_propagation();
                                }
                                if outcome.moved {
                                    zoomer.update(cx, |e, cx| {
                                        e.note_manual_scroll(cx);
                                        e.dismiss_floating_on_viewport_change(ViewportChange::PageScroll, window, cx);
                                    });
                                }
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(crate::theme::palette().reading_paper)
            .text_color(self.style.color)
            .font(crate::shell_style::ui_font(cx))
            .text_size(self.style.size)
            .when(cfg!(feature = "shot"), |d| {
                #[cfg(feature = "shot")]
                {
                    d.child(crate::chromefont::probe("editor-root"))
                }
                #[cfg(not(feature = "shot"))]
                d
            })
            .when_some(banner, |d, (color, text)| {
                let sm = crate::shell_style::ui_scale().sm;
                d.child(
                    div()
                        .px(px(crate::shell_style::space::S6))
                        .py(px(crate::shell_style::space::S2))
                        .font(crate::shell_style::ui_font(cx))
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(color)
                        .child(text),
                )
            })
            .children(unlisted_title)
            .child(
                div()
                    .id("editor-drop-zone")
                    .relative()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .cursor(gpui::CursorStyle::IBeam)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::click_editor_blank))
                    .on_drag_move::<gpui::ExternalPaths>(cx.listener(|e, ev, _, cx| {
                        e.on_file_drag_move(ev, cx);
                    }))
                    .on_file_drop_exit(cx.listener(|e, _, _, cx| {
                        e.on_file_drag_exit(cx);
                    }))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child({
                                let (list_h, pre) = (self.list_layout_h.clone(), this.clone());
                                // This sibling fills the same pane just before the list measures
                                // its rows. Use the actual width even if it changed again on
                                // the follow-up frame. Invalidate before measuring, not after.
                                canvas(
                                    move |bounds, window, cx| {
                                        list_h.set(f32::from(bounds.size.height));
                                        let width = f32::from(bounds.size.width);
                                        pre.update(cx, |e, _| {
                                            let live = e.modes.window_live_resize.get();
                                            let flush_h = e.viewport_height(Some(window));
                                            if live {
                                                if e.is_index_view() || e.has_pending_height_updates() {
                                                    let fallback_w = if width > 1.0 {
                                                        width
                                                    } else {
                                                        e.live_list_width(Some(window))
                                                    };
                                                    e.flush_height_updates(fallback_w, flush_h);
                                                    e.begin_hit_frame(e.last_list_w);
                                                }
                                                return;
                                            }
                                            let is_index = e.is_index_view();
                                            if width > 1.0 {
                                                let layout_changed = !is_index && {
                                                    let next = e.column_layout_for(width);
                                                    e.modes.estimated_layout.is_none_or(|prev| prev.differs(next))
                                                };
                                                let est_h_changed = !is_index
                                                    && (flush_h - e.modes.estimated_page_h).abs() > 0.5;
                                                e.last_list_w = width;
                                                if layout_changed {
                                                    crate::diagram_view::clear_editor_host_widths(pre.entity_id());
                                                    e.note_heights_all();
                                                } else if est_h_changed {
                                                    e.note_heights_viewport_h();
                                                }
                                                e.flush_height_updates(width, flush_h);
                                                // The heights noted since the render began
                                                // belong to the frame painted now.
                                                e.begin_hit_frame(e.last_list_w);
                                            } else if e.has_pending_height_updates() {
                                                let fallback_w = e.live_list_width(Some(window));
                                                e.flush_height_updates(fallback_w, flush_h);
                                                e.begin_hit_frame(e.last_list_w);
                                            }
                                        });
                                        let bands_to_bump = {
                                            let ed = pre.read(cx);
                                            ed.note_list_layout_bounds(bounds);
                                            ed.begin_media_paint_frame(window, cx);
                                            ed.prepare_table_viewport(bounds, window.scale_factor())
                                        };
                                        for band in bands_to_bump {
                                            band.update(cx, |g, _| *g = g.wrapping_add(1));
                                        }
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .size_full()
                            })
                            .child(
                                list(self.list.clone(), move |ix, window, cx| {
                                    let t_rb = crate::trace::begin();
                                    let el = items.read(cx).render_list_item(&items, ix, window, cx);
                                    crate::trace::end(t_rb, "render_blocks", "");
                                    el
                                })
                                .when(correcting, |list| list.pause_idle_on_width_change())
                                .size_full()
                                // Keep text inset inside the list clip in both Read and Edit so
                                // margin fold/section controls can paint and receive input.
                                .px(px(crate::shell_style::layout::NOTE_PAD_X)),
                            )
                            .children(self.render_location_highlight(&this))
                            .child(crate::textblock::linkhover::overlay(self, &this))
                            .children(self.render_section_rails(&this))
                            // Electron's #reader scrollbar sits on the pane's own edge.
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .right(px(0.0))
                                    .w(px(crate::shell_style::space::S6))
                                    .child(self.scrollbar.render(
                                        self.list.clone(),
                                        self.style.color,
                                        self.smooth_scroll.clone(),
                                    )),
                            ),
                    )
                    .children(self.render_find_bar(window, cx))
                    .children(self.render_image_overlay(&this))
                    .children(self.render_editing_toolbar(window, cx))
                    .when(!self.has_l3_modal(), |d| {
                        d.children(self.render_bubble(window, cx))
                            .children(self.render_color_picker(window, cx))
                            .children(self.render_link_box(window, cx))
                            .children(self.render_link_picker(window, cx))
                            .children(self.render_ctx_menu(window, cx))
                            .children(self.render_index_overlays(&this, cx))
                            .children(self.render_breadcrumb_menu(&this, window, cx))
                            .children(self.render_link_tooltip(window, cx))
                            .children(self.render_backlinks_card(window, cx))
                    })
                    .children(self.render_toast(cx)),
            )
            .children(self.render_own_l3_modals(window, cx))
            .children(self.render_toolbar_form(window, cx))
            // Runs after the list paints. A redraw requested here must survive paint.
            .child({
                let post = this.clone();
                canvas(
                    |_, _, _| {},
                    move |_, _, window, cx| {
                        // The text input handler (IME, typing) is registered here,
                        // outside the list: content holding one is kept off
                        // gpui-fast's scroll layer, and every scroll frame would
                        // then render and paint all rows again.
                        let (focus, editable, area) = {
                            let e = post.read(cx);
                            #[cfg(feature = "shot")]
                            crate::diagram_view::sync_paint_state(post.entity_id(), e.doc_rev, &e.list);
                            (e.focus.clone(), e.editable && !e.index_row_focused(), e.list.viewport_bounds())
                        };
                        if editable && focus.is_focused(window) {
                            window.handle_input(&focus, gpui::ElementInputHandler::new(area, post.clone()), cx);
                        }
                        {
                            let (images, doc_rev, list) = {
                                let e = post.read(cx);
                                (e.images.clone(), e.doc_rev, e.list.clone())
                            };
                            crate::images::finish_media_paint_frame_from(
                                &images,
                                doc_rev,
                                &list,
                                post.entity_id(),
                                cx,
                            );
                        }
                        let e = post.read(cx);
                        let list_w = f32::from(area.size.width);
                        let width_changed = !correcting
                            && !live
                            && list_w > 1.0
                            && previous_w > 1.0
                            && (list_w - previous_w).abs() > 0.5;
                        if width_changed || e.needs_post_paint_core(window) {
                            post.update(cx, |e, ecx| {
                                e.finish_paint();
                                if width_changed {
                                    e.modes.width_follow_up = true;
                                    window.request_animation_frame();
                                }
                                e.sync_hit_geometry(window.scale_factor(), true);
                                #[cfg(feature = "shot")]
                                crate::rawdraw::codetoolbar::retain_shot_toolbars(post.entity_id(), |block| {
                                    e.block_to_list_item(block)
                                        .is_some_and(|item| e.drag_state().row_ys.contains_key(&item))
                                });
                                e.sync_math_pop_anchor(window, ecx);
                                e.snapshot_images();
                                if e.follow_note_with_drop_line() {
                                    window.request_animation_frame();
                                }
                                e.last_post_img_state = (e.image_editing(), crate::settings::revision());
                                #[cfg(all(test, feature = "shot"))]
                                crate::modes::note_painted_frame(post.entity_id(), e);
                                e.flush_post_paint_drag_and_pin(width_changed, window, ecx);
                            });
                        } else {
                            #[cfg(all(test, feature = "shot"))]
                            crate::modes::note_painted_frame(post.entity_id(), post.read(cx));
                        }
                        if post.read(cx).needs_post_paint(window) {
                            post.update(cx, |e, ecx| {
                                let scroll_top = |e: &Editor| {
                                    e.list.scroll_delta_from_untracked(gpui::ListOffset::default(), u64::MAX).1
                                };
                                let top = scroll_top(e);
                                e.sync_bubble_after_paint(window, ecx);
                                e.step_outline_spy(ecx);
                                e.step_pending_reveal(window, ecx);
                                if e.zoom_pin.is_some() {
                                    e.scroll_block_to_reveal(e.caret.path.block);
                                    e.zoom_pin_tries += 1;
                                    if e.zoom_pin_tries < 6 {
                                        e.smooth_scroll.request_reveal_frame(window);
                                    } else {
                                        e.zoom_pin = None;
                                    }
                                }
                                // The rows are painted already, and a refresh asked for
                                // while drawing is dropped: draw the new place next.
                                if scroll_top(e) != top {
                                    e.smooth_scroll.request_reveal_frame(window);
                                }
                            });
                        }
                    },
                )
                .absolute()
                .size_0()
            });
        crate::trace::end(t_render, "render", "");
        out.into_any_element()
    }
}
