//! Editable `<details>` folds (`Block::Details`, `marklore_core::details`)
//! in the gate (`DESIGN.md` §15.5): a borderless body block whose `12 px`
//! disclosure arrow sits on the text column (`24×24` hit box from the text
//! start), followed by the summary text and open body indented by the same
//! `DETAILS_INSET` (`24 px`), with a faint guide line under the arrow. A click
//! on the marker folds or unfolds; a folded body is not drawn and arrows pass
//! over it; Down from the summary goes into the body, opening it; the caret
//! coming into a folded body opens it.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, ElementId, Entity, Hsla, IntoElement, MouseButton, Pixels, Point, SharedString, Window, canvas, div, px, svg};
use marklore_core::Block;
use marklore_core::details::Fold;
use marklore_core::edit::{Caret, Flat, Step, TextPath};

use crate::editor::Editor;
use crate::textblock::TextBlock;

fn in_fold(p: &TextPath) -> bool {
    p.steps.iter().any(|s| matches!(s, Step::Details(_)))
}

#[allow(dead_code)]
pub(crate) fn details_shadow(amount: f32) -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: gpui::black().opacity(amount * 10.0 / 255.0),
        offset: gpui::point(px(0.0), px(2.0 * amount)),
        blur_radius: px(9.0 * amount),
        spread_radius: px(0.0),
        inset: false,
    }]
}

thread_local! {
    static DETAILS_CLIP_BUDGET: Cell<Option<f32>> = const { Cell::new(None) };
}

pub(crate) fn with_clip_budget<R>(budget_px: f32, f: impl FnOnce() -> R) -> R {
    let prev = DETAILS_CLIP_BUDGET.with(|c| c.replace(Some(budget_px)));
    let out = f();
    DETAILS_CLIP_BUDGET.with(|c| c.set(prev));
    out
}

pub(crate) const DETAILS_HIT: f32 = 24.0;
pub(crate) const DETAILS_HALF_HIT: f32 = DETAILS_HIT / 2.0;
/// Left indent for both `<details>` summary text and open body (matches the
/// `24×24` marker hit box starting at the text start).
pub(crate) const DETAILS_INSET: f32 = DETAILS_HIT;
/// Horizontal centre of the disclosure triangle and open-body guide line
/// inside the fold's own box (relative to the enclosing text start).
pub(crate) const DETAILS_AXIS: f32 = DETAILS_HALF_HIT;
pub(crate) const DETAILS_MARK: f32 = 12.0;
pub(crate) const DETAILS_GUIDE_GAP: f32 = 12.0;
pub(crate) const DETAILS_GUIDE_W: f32 = 1.0;
pub(crate) const DETAILS_TRI_RIGHT: &[u8] =
    br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path fill="black" d="M4 2.5 10 6 4 9.5Z"/></svg>"#;
pub(crate) const DETAILS_TRI_DOWN: &[u8] =
    br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path fill="black" d="M9.5 4 6 10 2.5 4Z"/></svg>"#;

pub(crate) fn details_guide_ink(p: &crate::theme::Palette, active: bool) -> Hsla {
    p.reading_ink.opacity(if active { 0.28 } else { 0.12 })
}

pub(crate) fn caret_in_details(caret: &TextPath, fold_path: &TextPath) -> bool {
    caret.block == fold_path.block
        && caret.steps.len() > fold_path.steps.len()
        && caret.steps.starts_with(&fold_path.steps)
}

pub(crate) fn details_guide_rect(line_px: f32) -> (f32, f32) {
    (DETAILS_AXIS - DETAILS_GUIDE_W * 0.5, line_px * 0.5 + DETAILS_GUIDE_GAP)
}

fn details_guide_el(line: Pixels, ink: Hsla) -> AnyElement {
    let (left, top) = details_guide_rect(f32::from(line));
    div()
        .absolute()
        .left(px(left))
        .top(px(top))
        .bottom_0()
        .w(px(DETAILS_GUIDE_W))
        .bg(ink)
        .into_any_element()
}

pub(crate) fn details_body_gap(n: f32) -> f32 {
    match crate::settings::current().reading_style {
        crate::settings::ReadingStyle::Compact => 0.95 * n,
        crate::settings::ReadingStyle::Relaxed => 1.15 * n,
        _ => n,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_static_details(
    marker_id: ElementId,
    group_name: SharedString,
    folded: bool,
    line: Pixels,
    muted: Hsla,
    accent: Hsla,
    on_toggle: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    fold_hits: Option<(std::rc::Rc<std::cell::RefCell<Vec<(TextPath, gpui::Bounds<Pixels>)>>>, TextPath)>,
    summary_el: Option<AnyElement>,
    body: Vec<AnyElement>,
    gap_px: f32,
) -> AnyElement {
    render_static_details_active(
        marker_id,
        group_name,
        folded,
        false,
        line,
        muted,
        accent,
        on_toggle,
        fold_hits,
        summary_el,
        body,
        gap_px,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_static_details_active(
    marker_id: ElementId,
    group_name: SharedString,
    folded: bool,
    active: bool,
    line: Pixels,
    muted: Hsla,
    accent: Hsla,
    on_toggle: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    fold_hits: Option<(std::rc::Rc<std::cell::RefCell<Vec<(TextPath, gpui::Bounds<Pixels>)>>>, TextPath)>,
    summary_el: Option<AnyElement>,
    body: Vec<AnyElement>,
    gap_px: f32,
) -> AnyElement {
    let tri = if folded { DETAILS_TRI_RIGHT } else { DETAILS_TRI_DOWN };
    let group_hover_id = group_name.clone();
    let mut marker = div()
        .id(marker_id)
        .group(group_name)
        .absolute()
        .left(px(0.0))
        .top(px(f32::from(line) * 0.5 - DETAILS_HALF_HIT))
        .size(px(DETAILS_HIT))
        .child(
            div()
                .absolute()
                .left(px(DETAILS_HALF_HIT - DETAILS_MARK * 0.5))
                .top(px(DETAILS_HALF_HIT - DETAILS_MARK * 0.5))
                .size(px(DETAILS_MARK))
                .child(
                    svg()
                        .data(tri)
                        .size(px(DETAILS_MARK))
                        .text_color(muted)
                        .group_hover(group_hover_id, move |s| s.text_color(accent)),
                ),
        );
    if let Some(toggle) = on_toggle {
        marker = marker.cursor_pointer().on_mouse_down(
            MouseButton::Left,
            move |_, window, cx| {
                cx.stop_propagation();
                toggle(window, cx);
            },
        );
    }
    if let Some((hits, hit_path)) = fold_hits {
        marker = marker.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    hits.borrow_mut().push((hit_path.clone(), bounds));
                },
            )
            .absolute()
            .inset_0(),
        );
    }
    let summary = div()
        .relative()
        .w_full()
        .pl(px(DETAILS_INSET))
        .min_h(line)
        .children(summary_el)
        .child(marker);
    let has_body = !folded && !body.is_empty();
    let mut out = div().relative().w_full().flex().flex_col().child(summary);
    if has_body {
        let mut body_col = div().w_full().pl(px(DETAILS_INSET)).flex().flex_col();
        for child in body {
            body_col = body_col.child(div().pt(px(gap_px)).child(child));
        }
        let ink = details_guide_ink(&crate::theme::palette(), active);
        out = out.child(body_col).child(details_guide_el(line, ink));
    }
    out.into_any_element()
}

impl Editor {
    /// A borderless prose fold (`DESIGN.md` §15.5): `12×12` disclosure arrow
    /// centred inside a `24×24` hit box starting at the text start, summary
    /// text and open body both indented by `DETAILS_INSET` (`24 px`), and a
    /// faint guide line under the arrow.
    pub(crate) fn render_details_block(
        &self,
        this: &Entity<Editor>,
        fold: &Fold,
        children: &[Block],
        path: &TextPath,
        max_width: Pixels,
        window: &mut Window,
    ) -> AnyElement {
        let n = f32::from(self.style.size);
        let inner_w = (max_width - px(DETAILS_INSET)).max(px(40.0));
        let summary_style = self.style.clone();
        let mut summary_path = path.clone();
        summary_path.steps.push(Step::Details(0));
        let line = px(n * self.style.line_height);
        let p_colors = crate::theme::palette();

        let ed = this.clone();
        let fold_path = path.clone();
        let marker_path = path.clone();
        let paint_rev = self.doc_rev();
        let fold_hits = self.fold_hits.clone();
        let chrome_key = format!("details:{}:{path:?}", this.entity_id());
        let marker_id: ElementId = SharedString::from(format!("{chrome_key}:btn")).into();
        let arrow_id: ElementId = SharedString::from(format!("{chrome_key}:arrow")).into();
        let group_name: SharedString = chrome_key.into();
        let group_hover = group_name.clone();
        let marker_color = self.style.muted;
        let accent = p_colors.accent;
        let marker = div()
            .id(marker_id)
            .group(group_name)
            .absolute()
            .left(px(0.0))
            .top(px(f32::from(line) * 0.5 - DETAILS_HALF_HIT))
            .size(px(DETAILS_HIT))
            .cursor(gpui::CursorStyle::PointingHand)
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                ed.update(cx, |e, cx| {
                    if !e.preview_hit_is_stale(paint_rev) {
                        e.toggle_fold(&fold_path, cx);
                    }
                });
            })
            .child(
                div()
                    .absolute()
                    .left(px(DETAILS_HALF_HIT - DETAILS_MARK * 0.5))
                    .top(px(DETAILS_HALF_HIT - DETAILS_MARK * 0.5))
                    .size(px(DETAILS_MARK))
                    .child(crate::motion::disclosure(arrow_id, !fold.folded, move |_| {
                        gpui::svg()
                            .data(DETAILS_TRI_RIGHT)
                            .size(px(DETAILS_MARK))
                            .text_color(marker_color)
                            .group_hover(group_hover, move |s| s.text_color(accent))
                    })),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        fold_hits.borrow_mut().push((marker_path.clone(), bounds));
                    },
                )
                .absolute()
                .inset_0(),
            );
        let summary = div()
            .relative()
            .w_full()
            .pl(px(DETAILS_INSET))
            .min_h(line)
            .when(!self.editable, |d| d.cursor(gpui::CursorStyle::PointingHand))
            .child(TextBlock::new(this.clone(), summary_path, summary_style).aligned(crate::rawdraw::html::wrap_text_align()))
            .child(marker);
        let owner_id = this.entity_id();
        let fold_key = crate::motion::FoldKey::Details(path.clone());
        let fold_anim = crate::motion::fold_state(owner_id, &fold_key).and_then(|frame| {
            if frame.target_expanded != !fold.folded {
                crate::motion::fold_cancel(owner_id, &fold_key);
                None
            } else {
                Some(frame)
            }
        });
        let gap = details_body_gap(n);
        let eff_w = f32::from(inner_w).max(120.0);
        let build_body = |this: &Entity<Editor>, window: &mut Window, budget_h: Option<f32>| {
            let mut out = Vec::new();
            let mut est_h = 0.0f32;
            let body_wraps = if children.len() > 1 {
                marklore_core::rawview::block_wrapper_aligns(&children[1..], crate::rawdraw::html::wrap_align())
            } else {
                Vec::new()
            };
            for (i, child) in children.iter().enumerate().skip(1) {
                if let Some(limit) = budget_h
                    && !out.is_empty()
                    && est_h >= limit
                {
                    break;
                }
                let mut p = path.clone();
                p.steps.push(Step::Details(i));
                let el = crate::rawdraw::html::with_wrap_align(body_wraps[i - 1], || {
                    self.render_block_node(this, child, &p, inner_w, window)
                });
                out.push(
                    div()
                        .pt(px(gap))
                        .child(el)
                        .into_any_element(),
                );
                let ed_id = this.entity_id();
                est_h += gap + crate::sections::block_height_hint_for(
                    child,
                    p,
                    n,
                    self.style.line_height,
                    eff_w,
                    &|cp, src| crate::rawdraw::codetoolbar::code_drawn_height_cap(self, ed_id, cp, src, n),
                );
            }
            out
        };
        let caret_inside = self.editable && caret_in_details(&self.caret.path, path);
        let has_body = children.len() > 1;
        let guide = if !has_body {
            None
        } else if let Some(frame) = fold_anim {
            (frame.cur_h > 0.5).then(|| {
                details_guide_el(line, details_guide_ink(p_colors, caret_inside))
            })
        } else if !fold.folded {
            Some(details_guide_el(line, details_guide_ink(p_colors, caret_inside)))
        } else {
            None
        };
        let inherited_budget = DETAILS_CLIP_BUDGET.with(Cell::get);
        let vp_h = self.viewport_h.max(crate::motion::FOLD_SHORT_PX);
        let body = if let Some(frame) = fold_anim {
            let need_children = frame.need_measure || frame.cur_h > 0.5;
            let inner = if need_children {
                let own_budget = (!frame.need_measure)
                    .then(|| (frame.cur_h + 48.0).min(vp_h + 40.0));
                let cap = match (own_budget, inherited_budget) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                div().w_full().pl(px(DETAILS_INSET)).flex().flex_col().children(build_body(this, window, cap))
            } else {
                div().w_full().pl(px(DETAILS_INSET))
            };
            Some(crate::motion::FoldClip::new(owner_id, fold_key, frame, inner.into_any_element()).into_any_element())
        } else if !fold.folded {
            let record_key = fold_key;
            let record_rev = self.doc_rev();
            let drop_rows = (path.cell.is_none()
                && path.steps.iter().all(|step| matches!(step, Step::Details(_)))
                && self.image_editing())
            .then(|| (self.img_edit.hits.clone(), path.clone()));
            let body_col = div()
                .relative()
                .w_full()
                .pl(px(DETAILS_INSET))
                .flex()
                .flex_col()
                .children(build_body(this, window, inherited_budget))
                .child(
                    canvas(
                        move |b, _, _| {
                            crate::motion::fold_record_open_height(
                                owner_id,
                                record_rev,
                                record_key.clone(),
                                f32::from(b.size.height),
                            );
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .when_some(drop_rows, |body, (sink, fold)| {
                    body.on_children_prepainted(move |boxes, _, _| {
                        // The last box is the canvas that records the height.
                        if let Some((_, rows)) = boxes.split_last() {
                            sink.record_fold(fold.clone(), rows);
                        }
                    })
                });
            Some(body_col.into_any_element())
        } else {
            None
        };
        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .child(summary)
            .children(body)
            .children(guide)
            .into_any_element()
    }

    pub(crate) fn render_columns_block(
        &self,
        this: &Entity<Editor>,
        cols: &[marklore_core::model::ColumnBlock],
        path: &TextPath,
        max_width: Pixels,
        window: &mut Window,
    ) -> AnyElement {
        let sz = f32::from(self.style.size);
        let room = f32::from(max_width);
        let top_level = path.steps.is_empty() && path.cell.is_none() && self.image_editing();
        let mut shares: Vec<Option<f32>> = cols.iter().map(|c| c.width_share()).collect();
        if top_level
            && let Some((left, pair)) = self.img_edit.hits.column_preview(path.block)
            && left + 1 < shares.len()
        {
            shares[left..left + 2].copy_from_slice(&pair.map(Some));
        }
        let (widths, stacked) = marklore_core::columns::widths(&shares, room);
        let total_share: f32 = shares.iter().map(|s| s.unwrap_or(50.0).max(0.0)).sum();
        let row = div().w_full().flex().items_start();
        let mut row = if stacked { row.flex_col() } else { row.flex_row().gap_x(px(room * 0.04)) };
        for (col_ix, (col_blk, w)) in cols.iter().zip(widths).enumerate() {
            let width = px(w);
            let grow = if total_share > 0.0 { shares[col_ix].unwrap_or(50.0).max(0.0) } else { 1.0 };
            let mut col = if stacked { div().w_full() } else { div().flex_grow(grow).flex_shrink_1().flex_basis(px(0.0)) }
                .min_w(px(0.0))
                .flex()
                .flex_col();
            let last = col_blk.blocks.len().saturating_sub(1);
            let col_wraps = marklore_core::rawview::block_wrapper_aligns(&col_blk.blocks, crate::rawdraw::html::wrap_align());
            let mut below = 0.0f32;
            for (i, b) in col_blk.blocks.iter().enumerate() {
                let mut cp = path.clone();
                cp.steps.push(Step::Column(col_ix, i));
                let image = matches!(b, Block::Paragraph(inl) if marklore_core::images::is_image_line(inl))
                    || matches!(b, Block::Raw { kind: marklore_core::RawKind::Html, source } if marklore_core::imglayout::is_html_image_line(source));
                let (mt, mb) = if image {
                    (crate::images::IMG_GAP_Y, crate::images::IMG_GAP_Y)
                } else {
                    (0.0, sz)
                };
                let top = if i == 0 { 0.0 } else { mt.max(below) };
                let el = crate::rawdraw::html::with_wrap_align(col_wraps[i], || {
                    self.render_block_node(this, b, &cp, width, window)
                });
                col = col.child(div().w_full().mt(px(top)).child(el));
                below = if i == last && !image { 0.0 } else { mb };
            }
            if below > 0.0 {
                col = col.child(div().w_full().h(px(below)));
            }
            row = row.child(col);
        }
        if top_level {
            let block_ix = path.block;
            let sink = self.img_edit.hits.clone();
            row = row.on_children_prepainted(move |boxes, _, _| {
                sink.record_columns(block_ix, boxes, !stacked);
            });
        }
        row.into_any_element()
    }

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
        if next_folded
            && fold_hides_focus(
                &self.doc,
                [
                    Some(&self.caret.path),
                    self.anchor.as_ref().map(|a| &a.path),
                    self.node_selected(),
                    self.raw_block_open.as_ref(),
                    self.math_edit.open.as_ref(),
                    self.drag_state().diagram_open.as_ref(),
                    self.cells.sel.as_ref().map(|s| &s.table),
                    self.block_gap.as_ref().map(|(p, _)| p),
                ],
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
        self.modes.folds.set_owner_id(owner);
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
        self.list.remeasure_items(fold_path.block..fold_path.block + 1);
        cx.notify();
    }

    /// The caret in a folded body opens the fold (each frame, as Electron's
    /// plugin does on each transaction: keys, clicks, find, undo).
    pub(crate) fn reveal_caret_fold(&mut self) {
        let p = self.caret.path.clone();
        if in_fold(&p) && self.doc.reveal_folds(&p) {
            if let Some(owner) = self.modes.folds.owner_id() {
                for (i, s) in p.steps.iter().enumerate() {
                    if matches!(s, Step::Details(_)) {
                        let anc = TextPath { block: p.block, steps: p.steps[..i].to_vec(), cell: None };
                        crate::motion::fold_cancel(owner, &crate::motion::FoldKey::Details(anc));
                    }
                }
            }
            self.remeasure_block_keeping_reading_line(p.block);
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
        let Some(rule) = marklore_core::rules::enter_details(&mut self.doc, &self.caret) else {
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
        if self.doc.toggle_details_open(&fold_path) {
            self.push_undo(snap);
            self.edited(fold_path.block, cx);
        }
    }

    /// The caret's places in top-level block `block`, without those in a
    /// folded body (the browser's caret passes over what is not shown).
    pub(crate) fn shown_places_in(&self, block: usize) -> Vec<TextPath> {
        let mut v = self.doc.places_in(block);
        if let Some(open) = &self.raw_block_open
            && open.block == block
            && !v.contains(open)
        {
            v.push(open.clone());
        }
        if v.iter().any(in_fold) {
            v.retain(|p| !self.doc.is_folded_away(p));
        }
        v
    }

    /// The text blocks of top-level block `block` that are shown.
    pub(crate) fn shown_text_paths_in(&self, block: usize) -> Vec<TextPath> {
        let mut v = self.doc.text_paths_in(block);
        if let Some(open) = &self.raw_block_open
            && open.block == block
            && !v.contains(open)
        {
            v.push(open.clone());
        }
        if v.iter().any(in_fold) {
            v.retain(|p| !self.doc.is_folded_away(p));
        }
        v
    }

    pub(crate) fn set_raw_block_open(&mut self, path: Option<TextPath>) {
        if let Some(old) = self.raw_block_open.take() && old.block < self.list.item_count() {
            self.list.remeasure_items(old.block..old.block + 1);
        }
        self.raw_block_open = path.clone();
        self.doc.set_open_raw_block(path);
    }

    pub(crate) fn clear_raw_block_open(&mut self) {
        self.set_raw_block_open(None);
    }

    pub(crate) fn open_raw_block(&mut self, path: TextPath, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable || !self.doc.is_local_raw_block(&path) {
            return;
        }
        if self.raw_block_open.as_ref() != Some(&path) {
            self.close_raw_block_quiet();
        }
        self.set_raw_block_open(Some(path.clone()));
        let at = self.doc.flat(&path).map_or(0, |f| f.text.len());
        self.stored_marks = None;
        self.anchor = None;
        self.caret = Caret { path: path.clone(), at };
        self.active = None;
        self.upstream = false;
        window.focus(&self.focus, cx);
        if path.block < self.list.item_count() {
            self.list.remeasure_items(path.block..path.block + 1);
        }
        self.request_reveal();
        cx.notify();
    }

    /// The source of the footnote at `path` closes: what was typed below its
    /// first paragraph is indented, outside history as the redrawing of an
    /// inline formula, so that it reads back as part of the footnote.
    fn close_footnote_source(&mut self, path: &TextPath) {
        if !self.doc.close_footnote_def(path) {
            return;
        }
        self.caret = crate::editor::sanitize_caret(&self.doc, self.caret.clone());
        self.anchor = self.anchor.take().map(|a| crate::editor::sanitize_caret(&self.doc, a));
        self.active = None;
        self.bump_rev_keep_redo();
        self.undo.sync_block(&self.doc, path.block, self.doc_rev());
    }

    /// Closes the open source of a raw block that stays the block it is.
    pub(crate) fn leave_raw_block(&mut self) {
        if let Some(open) = self.raw_block_open.clone() {
            self.clear_raw_block_open();
            self.close_footnote_source(&open);
        }
    }

    /// The note's text as it is once the footnote whose source is open has
    /// closed; `None` when that changes nothing.
    pub(crate) fn pending_footnote_note_text(&self) -> Option<String> {
        let open = self.raw_block_open.as_ref()?;
        // Asked at every change: the note is copied only when it matters.
        if !self.doc.footnote_def_changes_on_close(open) {
            return None;
        }
        let mut closed = self.doc.clone();
        closed.close_footnote_def(open).then(|| closed.save())
    }

    /// Closes any open raw-block buffer and reclassifies it if syntax edits
    /// changed its kind (e.g. a broken footnote definition becomes a paragraph).
    pub(crate) fn close_raw_block_quiet(&mut self) -> bool {
        let Some(old) = self.raw_block_open.take() else {
            return false;
        };
        self.doc.set_open_raw_block(None);
        if old.block < self.list.item_count() {
            self.list.remeasure_items(old.block..old.block + 1);
        }
        let Some((lo, old_hi, delta)) = self.doc.reclassify_raw_block(&old) else {
            self.close_footnote_source(&old);
            return false;
        };
        let adjust = |c: &mut Caret| {
            if c.path.steps.is_empty() && c.path.block == old.block {
                c.path = TextPath::top(lo.min(self.doc.blocks.len().saturating_sub(1)));
            } else if c.path.block > old.block {
                c.path.block = (c.path.block as isize + delta).max(0) as usize;
            }
        };
        adjust(&mut self.caret);
        self.caret = crate::editor::sanitize_caret(&self.doc, self.caret.clone());
        if let Some(a) = &mut self.anchor {
            adjust(a);
            *a = crate::editor::sanitize_caret(&self.doc, a.clone());
        }
        if delta != 0 {
            let new_span = (old_hi as isize - lo as isize + delta).max(0) as usize;
            self.list.splice(lo..old_hi.min(self.list.item_count()), new_span);
        } else if lo < self.list.item_count() {
            self.list.remeasure_items(lo..lo + 1);
        }
        self.active = None;
        self.bump_rev();
        self.footnotes = std::sync::Arc::new(marklore_core::footnotes::FootnoteIndex::build(&self.doc));
        self.footnotes_rev = self.doc_rev();
        self.invalidate_places_cache();
        self.refresh_dirty(&self.doc.save());
        true
    }

    pub(crate) fn exit_raw_block(&mut self, insert_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.raw_block_open.clone() else {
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
                self.caret = self.doc.insert_paragraph_beside_block(&old, true);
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

    pub(crate) fn render_footnote_def_block(
        &self,
        this: &Entity<Editor>,
        path: &TextPath,
        source: &str,
    ) -> AnyElement {
        if self.raw_block_open.as_ref() == Some(path) {
            return self.render_open_raw_block(this, path, source);
        }
        let s = &self.style;
        let p = crate::theme::palette();
        let ed = this.clone();
        let click_path = path.clone();
        let paint_rev = self.doc_rev();
        let size = s.size * 0.85;
        let mut col = div()
            .w_full()
            .rounded(px(4.0))
            .bg(p.reading_ink.opacity(0.04))
            .px(px(10.0))
            .py(px(6.0))
            .font(s.mono.clone())
            .text_size(size)
            .line_height(px(f32::from(size) * 1.6))
            .text_color(s.muted)
            .when(self.editable, |d| d.cursor_pointer())
            .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                cx.stop_propagation();
                ed.update(cx, |e, cx| {
                    if !e.preview_hit_is_stale(paint_rev) {
                        e.press_atom_block(&click_path, ev, window, cx);
                    }
                });
            });
        for line in source.lines() {
            col = col.child(div().child(if line.is_empty() { " ".to_string() } else { line.to_string() }));
        }
        col.into_any_element()
    }

    pub(crate) fn touches_raw_html_slot(&self) -> bool {
        self.doc.raw_html_slot(&self.caret.path).is_some()
            || self.anchor.as_ref().is_some_and(|a| self.doc.raw_html_slot(&a.path).is_some())
    }

    pub(crate) fn html_select_ctx(&self, this: &Entity<Editor>, path: &TextPath) -> Option<crate::rawdraw::html::HtmlSelectCtx> {
        if self.raw_block_open.as_ref() == Some(path) {
            return None;
        }
        let slots = self.doc.raw_html_slots(path)?;
        if slots.is_empty() {
            return None;
        }
        let active_details = if self.editable {
            self.doc
                .raw_html_slot_info(&self.caret.path)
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
        Some(crate::rawdraw::html::HtmlSelectCtx {
            editor: this.clone(),
            raw_path: path.clone(),
            paint_rev: self.doc_rev(),
            slots,
            open_overrides: Rc::new(self.doc.html_details_overrides(path)),
            active_details: Rc::new(active_details),
            fold_hits: self.fold_hits.clone(),
        })
    }

    pub(crate) fn toggle_html_details(&mut self, raw_path: &TextPath, detail_index: usize, default_open: bool, cx: &mut Context<Self>) {
        let now_open = self.doc.toggle_html_details(raw_path, detail_index, default_open);
        if !now_open && (self.doc.is_folded_away(&self.caret.path) || self.anchor.as_ref().is_some_and(|a| self.doc.is_folded_away(&a.path))) {
            let summary = self
                .doc
                .raw_html_slots(raw_path)
                .and_then(|slots| slots.iter().position(|s| s.details_summary.is_some_and(|(ix, _)| ix == detail_index)))
                .map(|slot| marklore_core::doc::Document::raw_html_path(raw_path, slot))
                .unwrap_or_else(|| raw_path.clone());
            self.anchor = None;
            self.caret = Caret { path: summary, at: 0 };
            self.active = None;
        }
        if raw_path.block < self.list.item_count() {
            self.list.remeasure_items(raw_path.block..raw_path.block + 1);
        }
        cx.notify();
    }

    pub(crate) fn wrap_clickable_raw_html(
        &self,
        this: &Entity<Editor>,
        path: &TextPath,
        el: AnyElement,
    ) -> AnyElement {
        if !self.doc.is_raw_html_block(path) {
            return el;
        }
        let has_slots = self.doc.raw_html_has_text_slots(path);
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
pub(crate) fn marker_point(ed: &Editor, needle: &str) -> Result<Point<Pixels>, String> {
    let target = ed
        .doc
        .text_paths()
        .into_iter()
        .find(|p| {
            matches!(p.steps.last(), Some(Step::Details(0)))
                && ed.doc.flat(p).is_some_and(|f| f.text.contains(needle))
        })
        .filter(|p| ed.painted.contains_key(p))
        .map(|p| TextPath { block: p.block, steps: p.steps[..p.steps.len() - 1].to_vec(), cell: None })
        .or_else(|| {
            let mut keys: Vec<TextPath> = ed
                .painted
                .keys()
                .filter(|p| {
                    ed.doc
                        .raw_html_slot_info(p)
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

fn fold_hides_focus<'a>(
    doc: &marklore_core::Document,
    paths: impl IntoIterator<Item = Option<&'a TextPath>>,
) -> bool {
    paths.into_iter().flatten().any(|p| doc.is_folded_away(p))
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
    use crate::theme::{Theme, palette_for};

    #[test]
    fn guide_ink_and_geometry_match_section_rails() {
        for theme in [Theme::Light, Theme::Dark] {
            let p = palette_for(theme);
            let rest = details_guide_ink(&p, false);
            let active = details_guide_ink(&p, true);
            assert!((rest.a - 0.12).abs() < 0.001);
            assert!(active.a > rest.a);
        }
        assert_eq!(DETAILS_INSET, DETAILS_HIT);
        assert_eq!(DETAILS_AXIS, DETAILS_HALF_HIT);
        assert_eq!(details_guide_rect(27.2), (11.5, 25.6));
    }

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
            Editor::from_text("footnote.md".into(), source.to_string(), None, style, "test", 100, Default::default(), cx)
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
}
