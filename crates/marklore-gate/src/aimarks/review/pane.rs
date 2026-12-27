//! The pane that shows the changes of an AI proposal: the note with its changes, before and after
//! side by side, or the source lines, with the rail of changes at the right edge.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Entity, HighlightStyle, MouseButton, Pixels, SharedString, StyledText,
    WeakEntity, Window, canvas, div, list, px,
};
use marklore_ai::review::Verdict;
use marklore_core::Document;
use marklore_core::edit::TextPath;
use marklore_core::i18n::{t, tf};
use marklore_core::model::{Block, Inline, Marks};

use super::{CachedBody, Proposals, RowLook};
use super::super::keys::{
    ReviewScrollDir, action_shell, bar_color_for, click_shell, note_pill, pill_size_hint, state_label,
    state_pill,
};
use super::super::{
    ProposalAcceptOne, ProposalActivate, ProposalExit, ProposalNext, ProposalPrev,
    ProposalRejectOne, ProposalScrollBottom, ProposalScrollDown, ProposalScrollPageDown,
    ProposalScrollPageUp, ProposalScrollTop, ProposalScrollUp, ProposalShiftTab, ProposalTab,
};
use super::super::proposals::{ChangeState, ProposalKind};
use super::super::review_doc::{
    ChangeKind, CompareDoc, ReviseDoc, ReviseRow, SourceDoc, SourceItem, SourceRow, Unfolded,
};
use crate::editor::Editor;
use crate::linkpreview::{
    PreviewRenderCtx, render_preview_block_with, render_preview_footnotes_section_standalone,
    render_preview_list_item_with,
};
use crate::sections::{self, Place};
use crate::shell::Shell;
use crate::shell_style::{layout, mono_font, radius, space, tabular_nums, ui_font};
use crate::theme;

const LINE_NO_W: f32 = 40.0;
const SIGN_W: f32 = 16.0;

impl Proposals {
    pub(crate) fn render_review_pane(
        &self,
        proposals_entity: &Entity<Proposals>,
        ed_entity: &Entity<Editor>,
        cx: &App,
    ) -> Option<AnyElement> {
        let ed = ed_entity.read(cx);
        let active = self.active.as_ref().filter(|a| a.tab_id == ed_entity.entity_id())?;
        active.sync_cache(&self.state, RowLook::of(ed));
        let compiles = crate::diagram_view::stats().compiles;
        if compiles != active.last_diagram_compiles.get() {
            active.last_diagram_compiles.set(compiles);
            active.list.remeasure();
        }

        let p = theme::palette();
        let weak = self.shell.clone();
        let weak_list = weak.clone();
        let prop_entity = proposals_entity.clone();
        let ed_weak = ed_entity.downgrade();
        let ed_ent = ed_entity.clone();
        let list_state = active.list.clone();
        let focus = active.focus.clone();
        let rail_height = active.rail_height.clone();

        let (total_rows, change_row, change_kinds) = {
            let guard = active.cache.borrow();
            let cache = guard.as_ref()?;
            (cache.row_count, cache.change_row.clone(), cache.change_kinds.clone())
        };
        let states = self.state.states_for(&active.proposal_id, active.items());
        let shown_at = active.at;
        let is_note = active.kind == ProposalKind::Note;

        let list_state_smooth = list_state.clone();
        let smooth = active.smooth.clone();
        let scrollbar = active.scrollbar.render(active.list.clone(), ed.style.color, smooth.clone());
        let body_list = list(list_state, move |ix, window, cx| {
            let prop_read = prop_entity.read(cx);
            let Some(active) = prop_read.active.as_ref() else {
                return div().into_any_element();
            };
            let guard = active.cache.borrow();
            let Some(cache) = guard.as_ref() else {
                return div().into_any_element();
            };
            let ed = ed_ent.read(cx);
            let style = &ed.style;
            let is_first = ix == 0;
            let is_last = ix + 1 == cache.row_count;
            let mut row = match &cache.body {
                CachedBody::Revise { revise, places, last_visible } => render_revise_row(
                    ix,
                    revise,
                    places,
                    *last_visible,
                    active.at,
                    cache.look,
                    &active.note_path,
                    style,
                    ed,
                    &ed_weak,
                    &weak_list,
                    window,
                    cx,
                ),
                CachedBody::Compare(cmp) => render_compare_row(
                    ix,
                    cmp,
                    active.at,
                    cache.look,
                    &active.note_path,
                    style,
                    ed,
                    &ed_weak,
                    &weak_list,
                    window,
                    cx,
                ),
                CachedBody::Source(src) => render_source_row(
                    ix,
                    src,
                    is_first,
                    is_last,
                    active.at,
                    cache.look,
                    &weak_list,
                    cx,
                ),
            };
            if is_first {
                row = div().w_full().pt(px(space::S5)).child(row).into_any_element();
            }
            if is_last {
                row = div().w_full().pb(px(space::S6)).child(row).into_any_element();
            }
            row
        })
        .size_full()
        // On the list itself: the wheel then turns it over the scrollbar and the marks too.
        .px(px(space::S6));

        let rail = (!is_note && !change_row.is_empty()).then(|| {
            render_change_rail(
                total_rows,
                &change_row,
                &change_kinds,
                &states,
                shown_at,
                rail_height.clone(),
                &weak,
            )
        });

        let prop_click = proposals_entity.clone();
        Some(
            div()
                .id("proposal-review-pane")
                .debug_selector(|| "proposal-review-pane".into())
                .key_context("ProposalReview")
                .track_focus(&focus)
                .relative()
                .size_full()
                .bg(p.reading_paper)
                .on_action(action_shell::<ProposalScrollUp>(&weak, |s, window, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::Up, window, cx);
                }))
                .on_action(action_shell::<ProposalScrollDown>(&weak, |s, window, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::Down, window, cx);
                }))
                .on_action(action_shell::<ProposalScrollPageUp>(&weak, |s, window, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::PageUp, window, cx);
                }))
                .on_action(action_shell::<ProposalScrollPageDown>(&weak, |s, window, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::PageDown, window, cx);
                }))
                .on_action(action_shell::<ProposalScrollTop>(&weak, |s, window, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::Top, window, cx);
                }))
                .on_action(action_shell::<ProposalScrollBottom>(&weak, |s, window, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::Bottom, window, cx);
                }))
                .on_action(action_shell::<ProposalTab>(&weak, |s, _, cx| {
                    s.tab_proposal_review(false, cx);
                }))
                .on_action(action_shell::<ProposalShiftTab>(&weak, |s, _, cx| {
                    s.tab_proposal_review(true, cx);
                }))
                .on_action(action_shell::<ProposalActivate>(&weak, |s, window, cx| {
                    s.activate_proposal_review_focus(window, cx);
                }))
                .on_action(action_shell::<ProposalNext>(&weak, |s, _, cx| {
                    s.go_proposal_change(1, cx);
                }))
                .on_action(action_shell::<ProposalPrev>(&weak, |s, _, cx| {
                    s.go_proposal_change(-1, cx);
                }))
                .on_action(action_shell::<ProposalAcceptOne>(&weak, |s, window, cx| {
                    s.decide_proposal_one(Verdict::Accept, None, false, window, cx);
                }))
                .on_action(action_shell::<ProposalRejectOne>(&weak, |s, window, cx| {
                    s.decide_proposal_one(Verdict::Reject, None, false, window, cx);
                }))
                .on_action(action_shell::<ProposalExit>(&weak, |s, window, cx| {
                    s.escape_proposal_review(window, cx);
                }))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    prop_click.update(cx, |p, cx| p.clear_bar_focus(cx));
                    window.focus(&focus, cx);
                })
                .child(
                    canvas(
                        move |bounds, _, _| {
                            rail_height.set(f32::from(bounds.size.height));
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .size_full(),
                )
                .child(
                    div()
                        .relative()
                        .size_full()
                        .child(body_list)
                        .child(crate::smooth_scroll::wheel_for_scroller(
                            "proposal-review-smooth",
                            list_state_smooth,
                            smooth,
                            None,
                        )),
                )
                .children(rail)
                .child(scrollbar)
                .into_any_element(),
        )
    }
}

impl RowLook {
    /// Whether a pane this wide sets the two sides under each other.
    pub(super) fn stacked(&self) -> bool {
        self.inner_w + space::S6 * 2.0 <= layout::SIDEBAR_BREAK_OVERLAY
    }

    /// The width of a side's text.
    pub(super) fn side_w(&self, stacked: bool) -> f32 {
        if stacked {
            self.col_w - space::S4 * 2.0
        } else {
            (self.col_w - space::S4 * 4.0) * 0.5
        }
    }

    fn deleted_w(&self) -> f32 {
        self.col_w - space::S4
    }
}

/// The room after the text of a source line, more where the pill of an answer lies over it.
fn source_pad(pill: bool) -> f32 {
    if pill { space::S6 * 2.0 + space::S3 } else { space::S2 }
}

/// The heights the rows have until they are measured.
pub(super) fn estimate_rows(body: &CachedBody, look: RowLook) -> Vec<Pixels> {
    (0..body.row_count()).map(|row| estimate_row(body, look, row)).collect()
}

#[cfg(test)]
thread_local! {
    /// How many rows had their height estimated.
    pub(super) static ESTIMATES: Cell<usize> = const { Cell::new(0) };
}

/// The height the row `row` has until it is measured.
pub(super) fn estimate_row(body: &CachedBody, look: RowLook, row: usize) -> Pixels {
    #[cfg(test)]
    ESTIMATES.with(|n| n.set(n.get() + 1));
    let ui = crate::shell_style::ui_scale();
    let text = |block: &Block, w: f32| sections::block_height_hint(block, look.font_px, look.line_height, w);
    // Each block with the gap before it.
    let blocks =
        |doc: &Document, w: f32| doc.blocks.iter().map(|e| space::S2 + text(&e.block, w)).sum::<f32>();
    let sides = |before: &Document, after: &Document, stacked: bool| {
        let w = look.side_w(stacked);
        let [before, after] =
            [before, after].map(|doc| space::S3 * 2.0 + ui.xs.line_height + blocks(doc, w));
        if stacked { before + after } else { before.max(after) }
    };
    // The width and the height of the pills of an answer and a note side by side.
    let pills = |state: Option<ChangeState>, note: Option<&str>| {
        [state.and_then(state_label), note]
            .into_iter()
            .flatten()
            .map(pill_size_hint)
            .reduce(|(w, h), (next_w, next_h)| (w + space::S2 + next_w, h.max(next_h)))
    };
    // What the pills take beside a text, and how tall they make its row.
    let beside = |pills: Option<(f32, f32)>| pills.map_or((0.0, 0.0), |(w, h)| (space::S2 + w, h));
    let line = |row: &SourceRow, pill: bool| {
        let content = Inline::Text { text: row.line.clone(), marks: Marks::default() };
        sections::block_height_hint(
            &Block::Paragraph(vec![content]),
            ui.sm.size,
            ui.md.line_height / ui.sm.size,
            look.col_w - LINE_NO_W * 2.0 - SIGN_W - source_pad(pill),
        )
    };
    let height = match body {
        CachedBody::Revise { revise, places, .. } => match &revise.rows[row] {
            ReviseRow::Block { block_ix, item, kind, badge, note, .. } => {
                let place = places[*block_ix];
                if place.anchor && kind.is_none() {
                    0.0
                } else {
                    let (pills_w, pills_h) = beside(pills(badge.map(|(_, st)| st), note.as_deref()));
                    let w = look.col_w - place.indent - pills_w;
                    let above = if item.is_none_or(|i| i == 0) { place.space_above } else { 0.0 };
                    let content = match (item, &revise.doc.blocks[*block_ix].block) {
                        (Some(i), Block::List { items, .. }) => {
                            sections::list_item_height_hint(items, *i, look.font_px, look.line_height, w)
                        }
                        (_, block) => text(block, w),
                    };
                    above + content.max(pills_h)
                }
            }
            ReviseRow::DeletedBlock { doc, badge, .. } => {
                let (pills_w, pills_h) = beside(pills(badge.map(|(_, st)| st), None));
                space::S1 * 2.0 + space::S2 + blocks(doc, look.deleted_w() - pills_w).max(space::S2 + pills_h)
            }
            ReviseRow::ChangedBlock { before_doc, after_doc, prefer_stack, badge, note, .. } => {
                let head = pills(badge.map(|(_, st)| st), note.as_deref()).map_or(0.0, |(_, h)| space::S2 * 2.0 + h);
                space::S2 * 2.0 + head + sides(before_doc, after_doc, *prefer_stack || look.stacked())
            }
        },
        CachedBody::Compare(cmp) => {
            let card = &cmp.cards[row];
            let (_, pills_h) = beside(pills(Some(card.state), card.note.as_deref()));
            let head = space::S2 * 2.0 + ui.sm.line_height.max(pills_h);
            space::S3 + head + sides(&card.before_doc, &card.after_doc, look.stacked())
        }
        CachedBody::Source(src) => match &src.items[row] {
            SourceItem::Context(row) => line(row, false),
            SourceItem::Gap => space::S1 * 2.0 + ui.md.line_height,
            SourceItem::Hunk { rows, state, .. } => {
                let pill = state.and_then(state_label).is_some();
                rows.iter().enumerate().map(|(i, row)| line(row, pill && i == 0)).sum::<f32>()
            }
        },
    };
    let above = if row == 0 { space::S5 } else { 0.0 };
    let below = if row + 1 == body.row_count() { space::S6 } else { 0.0 };
    px(above + height + below)
}

#[allow(clippy::too_many_arguments)]
fn render_before_after_sides(
    id_tag: &'static str,
    ix: usize,
    before_doc: &Document,
    after_doc: &Document,
    unfolded: Option<&Unfolded>,
    stacked: bool,
    look: RowLook,
    note_path: &Path,
    style: &crate::textblock::TextStyle,
    ed: &Editor,
    ed_weak: &WeakEntity<Editor>,
    rejected: bool,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let p = theme::palette();
    let pp = theme::proposal_palette();
    let xs = crate::shell_style::ui_scale().xs;
    let ui = ui_font(cx);
    let side_w = px(look.side_w(stacked));
    let folded = HashMap::new();

    let render_side = |side_name: &'static str,
                       label: &'static str,
                       title_color: gpui::Hsla,
                       doc: &Document,
                       details_folds: &HashMap<TextPath, bool>,
                       window: &mut Window| {
        let mut col = div()
            .id(SharedString::from(format!("{id_tag}:{ix}:{side_name}")))
            .flex_1()
            .min_w_0()
            .px(px(space::S4))
            .py(px(space::S3))
            .flex()
            .flex_col()
            .gap(px(space::S2))
            .child(
                div()
                    .font(ui.clone())
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .text_color(title_color)
                    .child(label),
            );
        if doc.blocks.is_empty() {
            let sm = crate::shell_style::ui_scale().sm;
            col = col.child(
                div()
                    .font(ui.clone())
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(p.muted)
                    .child(t("（无）")),
            );
        } else {
            let img_ctx = crate::images::ImageContext {
                store: ed.images.clone(),
                note_path: note_path.to_path_buf(),
                library_root: ed.library_root.clone(),
                block_ix: 0,
                viewport_h: 0.0,
                hits: None,
                layout: None,
            };
            let ctx = PreviewRenderCtx {
                doc,
                formulas: &ed.formulas,
                note_path,
                ed_weak,
                images: Some(&img_ctx),
                footnotes: None,
                details_folds,
                prop_unfolded: false,
                prop_more_open: false,
                interactive: false,
                viewport_h: 0.0,
                target_path: None,
                target_bounds: None,
                align_pending: None,
            };
            for (b_ix, entry) in doc.blocks.iter().enumerate() {
                col = col.child(render_preview_block_with(
                    &entry.block,
                    &TextPath::top(b_ix),
                    side_w,
                    style,
                    &ctx,
                    window,
                ));
            }
        }
        col
    };

    let before_folds = unfolded.map_or(&folded, |u| &u.before);
    let before_col = render_side("before", t("原文"), pp.del_bar, before_doc, before_folds, window);
    let after_folds = unfolded.map_or(&folded, |u| &u.after);
    let after_col = render_side("after", t("修改后"), pp.add_bar, after_doc, after_folds, window)
        .when(!stacked, |d| d.border_l_1().border_color(p.line))
        .when(stacked, |d| d.border_t_1().border_color(p.line));

    let mut sides = div()
        .w_full()
        .flex()
        .when(!stacked, |d| d.flex_row())
        .when(stacked, |d| d.flex_col())
        .child(before_col)
        .child(after_col);
    if rejected {
        sides = sides.opacity(0.55);
    }
    sides.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_revise_row(
    ix: usize,
    revise: &ReviseDoc,
    places: &[Place],
    last_visible: Option<usize>,
    shown_at: usize,
    look: RowLook,
    note_path: &Path,
    style: &crate::textblock::TextStyle,
    ed: &Editor,
    ed_weak: &WeakEntity<Editor>,
    weak: &WeakEntity<Shell>,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let p = theme::palette();
    let pp = theme::proposal_palette();
    let col_w = px(look.col_w);
    let empty_folds = HashMap::new();
    let Some(row) = revise.rows.get(ix) else {
        return div().into_any_element();
    };
    match row {
        ReviseRow::DeletedBlock {
            doc,
            change_ix,
            rejected,
            badge,
        } => {
            let is_cur = *change_ix == shown_at;
            let bar_w = if is_cur { space::S1 } else { space::INSET_HAIR };
            let bar_col = bar_color_for(ChangeKind::Del, *rejected, pp, p);
            let ch = *change_ix;
            let pill = badge.and_then(|(_, st)| state_pill(st, cx));
            let inner_w = px(look.deleted_w());
            let img_ctx = crate::images::ImageContext {
                store: ed.images.clone(),
                note_path: note_path.to_path_buf(),
                library_root: ed.library_root.clone(),
                block_ix: 0,
                viewport_h: 0.0,
                hits: None,
                layout: None,
            };
            let ctx = PreviewRenderCtx {
                doc,
                formulas: &ed.formulas,
                note_path,
                ed_weak,
                images: Some(&img_ctx),
                footnotes: None,
                details_folds: &empty_folds,
                prop_unfolded: false,
                prop_more_open: false,
                interactive: false,
                viewport_h: 0.0,
                target_path: None,
                target_bounds: None,
                align_pending: None,
            };
            let mut body_col = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(space::S2));
            for (b_ix, entry) in doc.blocks.iter().enumerate() {
                body_col = body_col.child(render_preview_block_with(
                    &entry.block,
                    &TextPath::top(b_ix),
                    inner_w,
                    style,
                    &ctx,
                    window,
                ));
            }
            let mut inner = div()
                .id(SharedString::from(format!("proposal-del-row:{ix}")))
                .w_full()
                .relative()
                .my(px(space::S1))
                .px(px(space::S3))
                .py(px(space::S2))
                .rounded(px(radius::SM))
                .bg(if *rejected { pp.del_rejected_bg } else { pp.del_bg })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(ch, cx)))
                .child(
                    div()
                        .absolute()
                        .left(px(-space::S3))
                        .top(px(space::INSET_HAIR))
                        .bottom(px(space::INSET_HAIR))
                        .w(px(bar_w))
                        .bg(bar_col),
                )
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(space::S2))
                        .child(body_col)
                        .children(pill),
                );
            if *rejected {
                inner = inner.opacity(0.85);
            }
            div()
                .w_full()
                .flex()
                .justify_center()
                .child(div().w_full().max_w(col_w).child(inner))
                .into_any_element()
        }
        ReviseRow::ChangedBlock {
            before_doc,
            after_doc,
            unfolded,
            prefer_stack,
            kind,
            changes,
            state,
            badge,
            note,
        } => {
            let is_cur = changes.contains(&shown_at);
            let bar_w = if is_cur { space::S1 } else { space::INSET_HAIR };
            let rejected = *state == Some(ChangeState::Rejected);
            let bar_col = bar_color_for(*kind, rejected, pp, p);
            let target = changes.first().copied().unwrap_or(0);
            let sides = render_before_after_sides(
                "revise-side",
                ix,
                before_doc,
                after_doc,
                unfolded.as_ref(),
                *prefer_stack || look.stacked(),
                look,
                note_path,
                style,
                ed,
                ed_weak,
                rejected,
                window,
                cx,
            );
            let pill = badge.and_then(|(_, st)| state_pill(st, cx));
            let note_badge = note.as_deref().map(|n| note_pill(n, cx));
            let sm = crate::shell_style::ui_scale().sm;
            let card = div()
                .id(SharedString::from(format!("proposal-changed-block:{ix}")))
                .w_full()
                .relative()
                .my(px(space::S2))
                .rounded(px(radius::MD))
                .border_1()
                .border_color(if is_cur { p.accent } else { p.line })
                .bg(p.paper)
                .overflow_hidden()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(target, cx)))
                .when(note_badge.is_some() || pill.is_some(), |d| {
                    d.child(
                        div()
                            .w_full()
                            .px(px(space::S3))
                            .py(px(space::S2))
                            .bg(p.panel)
                            .border_b_1()
                            .border_color(p.line)
                            .flex()
                            .items_center()
                            .gap(px(space::S2))
                            .font(ui_font(cx))
                            .text_size(px(sm.size))
                            .line_height(px(sm.line_height))
                            .children(note_badge)
                            .children(pill),
                    )
                })
                .child(sides);
            let box_el = div()
                .w_full()
                .relative()
                .child(card)
                .child(
                    div()
                        .absolute()
                        .left(px(-space::S3))
                        .top(px(space::S2))
                        .bottom(px(space::S2))
                        .w(px(bar_w))
                        .bg(bar_col),
                );
            div()
                .w_full()
                .flex()
                .justify_center()
                .child(div().w_full().max_w(col_w).child(box_el))
                .into_any_element()
        }
        ReviseRow::Block {
            block_ix,
            item,
            kind,
            changes,
            state,
            badge,
            note,
        } => {
            let Some(entry) = revise.doc.blocks.get(*block_ix) else {
                return div().into_any_element();
            };
            let place = places.get(*block_ix).copied().unwrap_or_default();
            if place.anchor && kind.is_none() {
                return div().h(px(0.0)).into_any_element();
            }
            let img_ctx = crate::images::ImageContext {
                store: ed.images.clone(),
                note_path: note_path.to_path_buf(),
                library_root: ed.library_root.clone(),
                block_ix: *block_ix,
                viewport_h: 0.0,
                hits: None,
                layout: None,
            };
            let render_ctx = PreviewRenderCtx {
                doc: &revise.doc,
                formulas: &ed.formulas,
                note_path,
                ed_weak,
                images: Some(&img_ctx),
                footnotes: (!revise.footnotes.is_empty()).then_some(&revise.footnotes),
                details_folds: &empty_folds,
                prop_unfolded: false,
                prop_more_open: false,
                interactive: false,
                viewport_h: 0.0,
                target_path: None,
                target_bounds: None,
                align_pending: None,
            };
            let path = TextPath::top(*block_ix);
            let (block_el, is_first_row, is_last_row) = match (item, &entry.block) {
                (Some(i), Block::List { items, start, .. }) => (
                    render_preview_list_item_with(items, *i, *start, &path, col_w, style, &render_ctx, window),
                    *i == 0,
                    i + 1 == items.len(),
                ),
                (_, block) => {
                    (render_preview_block_with(block, &path, col_w, style, &render_ctx, window), true, true)
                }
            };
            let space_above = if is_first_row { place.space_above } else { 0.0 };
            // The bars of a list's rows join where the same changes go on.
            let goes_on = |other: Option<&ReviseRow>| {
                matches!(other, Some(ReviseRow::Block { block_ix: b, changes: c, .. }) if b == block_ix && c == changes)
            };
            let bar_top = if goes_on(ix.checked_sub(1).and_then(|above| revise.rows.get(above))) {
                0.0
            } else {
                space_above + space::INSET_HAIR
            };
            let bar_bottom = if goes_on(revise.rows.get(ix + 1)) { 0.0 } else { space::INSET_HAIR };
            let pill = badge.and_then(|(_, st)| state_pill(st, cx));
            let note_badge = note.as_deref().map(|n| note_pill(n, cx));
            let content = if pill.is_some() || note_badge.is_some() {
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(px(space::S2))
                    .child(div().flex_1().min_w_0().child(block_el))
                    .children(note_badge)
                    .children(pill)
                    .into_any_element()
            } else {
                block_el
            };

            let mut box_el = div()
                .id(SharedString::from(format!("proposal-revise-block:{ix}")))
                .w_full()
                .relative()
                .pt(px(space_above))
                .pl(px(place.indent))
                .child(content);

            if let Some(kind) = kind {
                let is_cur = changes.contains(&shown_at);
                let bar_w = if is_cur { space::S1 } else { space::INSET_HAIR };
                let rejected = *state == Some(ChangeState::Rejected);
                let bar_col = bar_color_for(*kind, rejected, pp, p);
                let target = changes.first().copied().unwrap_or(0);
                box_el = box_el
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(target, cx)))
                    .child(
                        div()
                            .absolute()
                            .left(px(-space::S3))
                            .top(px(bar_top))
                            .bottom(px(bar_bottom))
                            .w(px(bar_w))
                            .bg(bar_col),
                    );
            }

            let show_fn = is_last_row && last_visible == Some(*block_ix) && !revise.footnotes.is_empty();
            div()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div()
                        .debug_selector(|| format!("proposal-row:{ix}"))
                        .w_full()
                        .max_w(col_w)
                        .flex()
                        .flex_col()
                        .child(box_el)
                        .when(show_fn, |d| {
                            d.child(render_preview_footnotes_section_standalone(
                                &revise.doc,
                                col_w,
                                style,
                                &ed.formulas,
                                note_path,
                                ed_weak,
                                &revise.footnotes,
                                window,
                            ))
                        }),
                )
                .into_any_element()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_compare_row(
    ix: usize,
    cmp: &CompareDoc,
    shown_at: usize,
    look: RowLook,
    note_path: &Path,
    style: &crate::textblock::TextStyle,
    ed: &Editor,
    ed_weak: &WeakEntity<Editor>,
    weak: &WeakEntity<Shell>,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let Some(card) = cmp.cards.get(ix) else {
        return div().into_any_element();
    };
    let p = theme::palette();
    let sm = crate::shell_style::ui_scale().sm;
    let ui = ui_font(cx);
    let is_cur = card.change_ix == shown_at;
    let sides = render_before_after_sides(
        "compare-side",
        ix,
        &card.before_doc,
        &card.after_doc,
        card.unfolded.as_ref(),
        look.stacked(),
        look,
        note_path,
        style,
        ed,
        ed_weak,
        card.state == ChangeState::Rejected,
        window,
        cx,
    );
    let note_badge = card.note.as_deref().map(|n| note_pill(n, cx));

    let ch = card.change_ix;
    let card_el = div()
        .id(SharedString::from(format!("proposal-compare-card:{ch}")))
        .debug_selector(|| format!("proposal-row:{ix}"))
        .w_full()
        .max_w(px(look.col_w))
        .mb(px(space::S3))
        .rounded(px(radius::MD))
        .border_1()
        .border_color(if is_cur { p.accent } else { p.line })
        .bg(p.paper)
        .overflow_hidden()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(ch, cx)))
        .child(
            div()
                .w_full()
                .px(px(space::S3))
                .py(px(space::S2))
                .bg(p.panel)
                .border_b_1()
                .border_color(p.line)
                .flex()
                .items_center()
                .gap(px(space::S2))
                .font(ui)
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .text_color(p.muted)
                .font_features(tabular_nums())
                .child(tf!("第 {} 处", ch + 1))
                .children(note_badge)
                .children(state_pill(card.state, cx)),
        )
        .child(sides);

    div()
        .w_full()
        .flex()
        .justify_center()
        .child(card_el)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_source_row(
    ix: usize,
    src: &SourceDoc,
    is_first: bool,
    is_last: bool,
    shown_at: usize,
    look: RowLook,
    weak: &WeakEntity<Shell>,
    cx: &App,
) -> AnyElement {
    let Some(item) = src.items.get(ix) else {
        return div().into_any_element();
    };
    let p = theme::palette();
    let pp = theme::proposal_palette();
    let mono = mono_font(cx);

    let paint_row = |row: &SourceRow, reserve_pill: bool| {
        let (bg, fg, word_bg) = match row.kind {
            '+' => (Some(pp.src_add_bg), pp.add_ink, pp.src_add_word),
            '-' => (Some(pp.src_del_bg), pp.del_ink, pp.src_del_word),
            _ => (None, p.ink, gpui::transparent_black()),
        };
        let sign = if row.kind == '=' { " " } else if row.kind == '+' { "+" } else { "-" };
        let old_str = row.old_no.map_or_else(String::new, |n| n.to_string());
        let new_str = row.new_no.map_or_else(String::new, |n| n.to_string());
        let text_el: AnyElement = if row.line.is_empty() {
            div().child(" ").into_any_element()
        } else if row.words.is_empty() {
            div().child(row.line.clone()).into_any_element()
        } else {
            let hl: Vec<_> = row
                .words
                .iter()
                .cloned()
                .map(|r| {
                    (
                        r,
                        HighlightStyle {
                            background_color: Some(word_bg),
                            ..Default::default()
                        },
                    )
                })
                .collect();
            StyledText::new(row.line.clone())
                .with_highlights(hl)
                .into_any_element()
        };

        div()
            .w_full()
            .flex()
            .items_start()
            .when_some(bg, |d, c| d.bg(c))
            .font(mono.clone())
            .text_size(px(crate::shell_style::ui_scale().sm.size))
            .line_height(px(crate::shell_style::ui_scale().md.line_height))
            .text_color(fg)
            .child(
                div()
                    .flex_none()
                    .w(px(LINE_NO_W))
                    .pr(px(space::S2))
                    .flex()
                    .justify_end()
                    .text_color(p.muted)
                    .font_features(tabular_nums())
                    .child(old_str),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(LINE_NO_W))
                    .pr(px(space::S2))
                    .flex()
                    .justify_end()
                    .text_color(p.muted)
                    .font_features(tabular_nums())
                    .child(new_str),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(SIGN_W))
                    .text_color(p.muted)
                    .child(sign),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr(px(source_pad(reserve_pill)))
                    .child(text_el),
            )
    };

    let body: AnyElement = match item {
        SourceItem::Context(row) => paint_row(row, false).into_any_element(),
        SourceItem::Gap => div()
            .w_full()
            .py(px(space::S1))
            .pl(px(LINE_NO_W * 2.0 + SIGN_W))
            .bg(p.panel)
            .font(mono)
            .text_size(px(crate::shell_style::ui_scale().sm.size))
            .line_height(px(crate::shell_style::ui_scale().md.line_height))
            .text_color(p.muted)
            .child("⋯")
            .into_any_element(),
        SourceItem::Hunk {
            changes,
            state,
            rows,
            ..
        } => {
            let is_cur = changes.contains(&shown_at);
            let rejected = *state == Some(ChangeState::Rejected);
            let pill = state.and_then(|st| state_pill(st, cx));
            let first_ch = changes.first().copied();
            let mut hunk = div()
                .id(SharedString::from(format!("proposal-src-hunk:{ix}")))
                .w_full()
                .relative()
                .border_l_2()
                .border_color(if is_cur { p.accent } else { gpui::transparent_black() })
                .when_some(first_ch, |d, ch| {
                    d.cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(ch, cx)))
                });
            let mut rows_col = div().w_full().flex().flex_col();
            for (r_ix, row) in rows.iter().enumerate() {
                rows_col = rows_col.child(paint_row(row, pill.is_some() && r_ix == 0));
            }
            if rejected {
                rows_col = rows_col.opacity(0.5);
            }
            hunk = hunk.child(rows_col);
            if let Some(pill) = pill {
                hunk = hunk.child(
                    div()
                        .absolute()
                        .top(px(space::S1))
                        .right(px(space::S2))
                        .child(pill),
                );
            }
            hunk.into_any_element()
        }
    };

    let card_frame = div()
        .debug_selector(|| format!("proposal-row:{ix}"))
        .w_full()
        .max_w(px(look.col_w))
        .bg(p.paper)
        .border_l_1()
        .border_r_1()
        .border_color(p.line)
        .when(is_first, |d| {
            d.border_t_1().rounded_t(px(radius::MD)).pt(px(space::S1))
        })
        .when(is_last, |d| {
            d.border_b_1().rounded_b(px(radius::MD)).pb(px(space::S1))
        })
        .overflow_hidden()
        .child(body);

    div()
        .w_full()
        .flex()
        .justify_center()
        .child(card_frame)
        .into_any_element()
}

fn render_change_rail(
    total_rows: usize,
    change_row: &[usize],
    change_kinds: &[ChangeKind],
    states: &[ChangeState],
    shown_at: usize,
    rail_height: Rc<Cell<f32>>,
    weak: &WeakEntity<Shell>,
) -> AnyElement {
    let p = theme::palette();
    let pp = theme::proposal_palette();
    let height = rail_height.get().max(120.0);
    let denom = total_rows.max(1) as f32;
    let mark_h = (height / denom).clamp(space::S1, space::S5);

    let mut track = div()
        .id("proposal-rail")
        .absolute()
        .top_0()
        .bottom_0()
        // Beside the scrollbar's lane, within the pane's side padding.
        .right(px(crate::scrollbar::HIT_W))
        .w(px(space::S3));

    for (i, &row_ix) in change_row.iter().enumerate() {
        let state = states.get(i).copied().unwrap_or(ChangeState::Pending);
        let kind = change_kinds.get(i).copied().unwrap_or(ChangeKind::Add);
        let is_cur = i == shown_at;
        let top = ((row_ix as f32 / denom) * (height - mark_h)).max(0.0);
        let bar_col = bar_color_for(kind, state == ChangeState::Rejected, pp, p);
        let mut mark = div()
            .id(SharedString::from(format!("proposal-rail-mark:{i}")))
            .debug_selector(|| format!("proposal-rail-mark:{i}"))
            .absolute()
            .top(px(top))
            .right(px(if is_cur { 0.0 } else { space::INSET_HAIR }))
            .w(px(if is_cur { space::S2 } else { space::S1 }))
            .h(px(mark_h))
            .rounded(px(space::INSET_HAIR))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(i, cx)));
        mark = match state {
            ChangeState::Accepted => mark.bg(pp.add_bar.opacity(0.45)),
            ChangeState::Rejected => mark.bg(p.muted.opacity(0.45)),
            ChangeState::Pending => mark.bg(bar_col),
        };
        track = track.child(mark);
    }

    track.into_any_element()
}
