#[cfg(feature = "shot")]
use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, FontWeight, MouseButton, Pixels,
    SharedString, Window, canvas, deferred, div, point, px,
};
use marklore_core::index_list::{self, Place as IndexPlace};

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::editor::Editor;
use crate::find::{HitSpan, current_match_bg, match_bg};
use crate::floating::{FloatSpec, Side, place_floating, record_bounds};
use crate::icons::{self, Icon};
use crate::indexrow;
use crate::linkpreview::ContentsRow;
use crate::motion;
use crate::settings::IndexExcerptMode;
use crate::shell_style::{elevation, focus, index_page as ix_css, radius, space, typography, ui_font};
use crate::theme::{self, Palette};
use super::*;

/// The shared `focus::ring` of a focused index control of `kind`, drawn only
/// after keyboard input (`DESIGN.md` §10), so a mouse click never shows it.
fn focus_ring(this_ed: &Editor, kind: focus::Kind) -> Option<gpui::Div> {
    this_ed
        .index_view
        .as_ref()
        .is_some_and(|ix| ix.kb_focus.get())
        .then(|| focus::ring(radius::SM, kind))
}

fn record_focused_row_bounds<E: ParentElement>(el: E, focused: bool, ix_id: &str, ix: &IndexViewState) -> E {
    if !focused {
        return el;
    }
    let (store, rev) = (ix.focused_row_bounds.clone(), ix.doc_rev);
    let id = ix_id.to_string();
    el.child(
        canvas(
            |_, _, _| (),
            move |bounds, _, _, _| {
                store.record(rev, |row| *row = Some((id.clone(), bounds)));
            },
        )
        .absolute()
        .inset_0(),
    )
}

/// The preview of row `key` for the note at `path`, and whether its card is open.
fn peek_row(this_ed: &Editor, this: &Entity<Editor>, key: &str, path: &Path, cx: &App) -> (Option<ContentsRow>, bool) {
    let root = this_ed.library_root.clone();
    let row = this_ed.note_peek().and_then(|peek| ContentsRow::new(peek, this.entity_id(), key, path, root, cx));
    (row, this_ed.prose_peek.is_contents_source(key))
}

/// The pointer came onto `row` or left it. A row met during a drag counts too:
/// no hover follows when the button goes up, and until then the page allows no preview.
fn hover_peek_row(this: &Entity<Editor>, row: &ContentsRow, on: bool, window: &Window, cx: &mut App) {
    if on {
        this.update(cx, |e, cx| e.watch_peek(cx));
    }
    row.hovered(on, window, cx);
}

pub(super) fn row_modality_flags(is_touch: bool, focused: bool, relocate_open: bool) -> (bool, bool) {
    let repair_visible_at_rest = is_touch || focused || relocate_open;
    let allow_hover_excerpt = !is_touch;
    (repair_visible_at_rest, allow_hover_excerpt)
}

pub(super) fn should_show_row_excerpt(mode: IndexExcerptMode, has_excerpt: bool, is_touch: bool) -> bool {
    has_excerpt && (mode == IndexExcerptMode::Below || !is_touch)
}

/// How a hover-mode excerpt is drawn in its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HoverExcerptLook {
    /// Drawn in place (keyboard focus).
    Visible,
    /// Invisible in place; the hover overlay reveals it from the recorded bounds.
    Overlay,
    /// Invisible and not recorded: a copy inside a moving fold clip, where hover is suppressed.
    Hidden,
}

pub(super) fn hover_excerpt_look(focused: bool, in_fold_clip: bool) -> HoverExcerptLook {
    if focused {
        HoverExcerptLook::Visible
    } else if in_fold_clip {
        HoverExcerptLook::Hidden
    } else {
        HoverExcerptLook::Overlay
    }
}

/// Height of the run header's line box (`目录 · N 项` plus its icon buttons). It holds a
/// compact icon box whether or not any button is shown, so Read and Edit match.
pub(super) fn run_header_line_h(zoom: f32) -> f32 {
    icons::COMPACT_BOX.max(typography::CHROME_XS.line_height) * zoom
}

pub(super) fn index_zoom(this_ed: &Editor) -> f32 {
    (this_ed.zoom_pct as f32 / 100.0).max(0.5)
}

pub(super) use indexrow::RowLook;

pub(super) fn row_look(level: usize, missing: bool, zoom: f32, p: &Palette) -> RowLook {
    indexrow::row_look(level, missing, false, zoom, p)
}

fn render_slot_inner(
    this_ed: &Editor,
    this: &Entity<Editor>,
    ix: &IndexViewState,
    slot_ix: usize,
    slot: &IndexSlot,
    col_w: Pixels,
    in_fold_clip: bool,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    ix.kb_focus.set(focus::visible(window));
    match slot {
        IndexSlot::Loading => {
            let p = theme::palette();
            let z = render::index_zoom(this_ed);
            let sm = typography::CHROME_SM;
            #[cfg_attr(not(feature = "shot"), allow(unused_mut))]
            let mut el = div()
                .w_full()
                .max_w(col_w)
                .py(px(space::S5 * z))
                .font(ui_font(cx))
                .text_size(px(sm.size * z))
                .line_height(px(sm.line_height * z))
                .text_color(p.muted)
                .child(marklore_core::i18n::t("正在加载目录…"));
            #[cfg(feature = "shot")]
            {
                let map = ix.shot_bounds.clone();
                el = el.relative().child(
                    canvas(|_, _, _| (), move |b, _, _, _| map.borrow_mut().loading.push(b))
                        .absolute()
                        .inset_0(),
                );
            }
            el.into_any_element()
        }
        IndexSlot::Empty(msg) => {
            let p = theme::palette();
            let z = render::index_zoom(this_ed);
            let md = typography::CHROME_MD;
            div()
                .w_full()
                .max_w(col_w)
                .py(px(space::S4 * z))
                .font(ui_font(cx))
                .text_size(px(md.size * z))
                .line_height(px(md.line_height * z))
                .text_color(p.muted)
                .child(marklore_core::i18n::t(*msg))
                .into_any_element()
        }
        IndexSlot::Prose { block_ix, .. } => {
            let b_ix = *block_ix;
            let el = this_ed.render_block(this, b_ix, window, cx);
            #[cfg(feature = "shot")]
            let el = {
                let map = ix.shot_bounds.clone();
                div()
                    .w_full()
                    .relative()
                    .child(el)
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, _, _| {
                                map.borrow_mut().prose.insert(b_ix, bounds);
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .into_any_element()
            };
            el
        }
        IndexSlot::RunHeader {
            run_idx,
            count,
            expandable,
            any_open,
            show_add,
            ..
        } => render::render_run_header(
            this_ed,
            this,
            ix,
            *run_idx,
            *count,
            *expandable,
            *any_open,
            *show_add,
            col_w,
            cx,
        ),
        IndexSlot::Entry(row) => render::render_index_entry_row(
            this_ed,
            this,
            ix,
            slot_ix,
            row,
            col_w,
            window.last_input_was_touch(),
            in_fold_clip,
            cx,
        ),
        IndexSlot::NewPageRow {
            level,
            ancestor_rails,
            ..
        } => render::render_new_page_input_row(
            this_ed,
            ix,
            slot_ix,
            *level,
            ancestor_rails,
            col_w,
            in_fold_clip,
        ),
        IndexSlot::RunFooter { run_idx, .. } => render::render_run_footer(this_ed, ix, *run_idx, col_w),
        IndexSlot::UnlistedHeader { count, open } => {
            render::render_unlisted_header(this_ed, this, ix, *count, *open, col_w, cx)
        }
        IndexSlot::UnlistedItem {
            child,
            display,
            can_unify,
        } => render::render_unlisted_item(this_ed, this, ix, child, display, *can_unify, col_w, cx),
    }
}

pub(super) fn render_clip_non_prose_slot(
    this_ed: &Editor,
    this: &Entity<Editor>,
    ix: &IndexViewState,
    slot: &IndexSlot,
    col_w: Pixels,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    render_slot_inner(this_ed, this, ix, 0, slot, col_w, true, window, cx)
}

pub(super) fn slot_bottom_pad(viewport_h: f32, slot_ix: usize, count: usize) -> Pixels {
    if slot_ix + 1 == count {
        px((viewport_h * 0.25).clamp(80.0, 200.0))
    } else {
        px(0.0)
    }
}

pub(super) fn render_index_slot(this_ed: &Editor,
    this: &Entity<Editor>,
    slot_ix: usize,
    _is_read: bool,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let Some(ix) = &this_ed.index_view else {
        return div().into_any_element();
    };
    let Some(slot) = ix.slots.get(slot_ix) else {
        return div().into_any_element();
    };
    let n = f32::from(this_ed.style.size);
    let col_w = px(crate::settings::current().column_width_px(n));
    let bc_bar = (slot_ix == 0)
        .then(|| this_ed.render_breadcrumb_bar(this, window, cx))
        .flatten();
    let mut gen_cta = (slot_ix == 0 && ix.generated_folder.is_some()).then(|| {
        let p = theme::palette();
        let z = render::index_zoom(this_ed);
        let sm = typography::CHROME_SM;
        let ed_cta = this.clone();
        #[cfg_attr(not(feature = "shot"), allow(unused_mut))]
        let mut btn = div()
            .id("ix-create-index")
            .relative()
            .flex_none()
            .px(px(space::S2 * z))
            .py(px(space::INSET_HAIR * z))
            .rounded(px(radius::SM))
            .border_1()
            .border_color(p.line)
            .font(ui_font(cx))
            .text_size(px(sm.size * z))
            .line_height(px(sm.line_height * z))
            .text_color(p.muted)
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover).border_color(p.accent).text_color(p.accent))
            .active(move |s| s.bg(p.pressed))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                ed_cta.update(cx, |e, cx| e.request_create_index_for_generated(window, cx));
            })
            .child(marklore_core::i18n::t("建立 _目录.md"));
        #[cfg(feature = "shot")]
        {
            let map = ix.shot_bounds.clone();
            btn = btn.child(
                canvas(
                    |_, _, _| (),
                    move |b, _, _, _| {
                        map.borrow_mut().create_index_cta = Some(b);
                    },
                )
                .absolute()
                .inset_0(),
            );
        }
        div()
            .w_full()
            .max_w(col_w)
            .pt(px(space::S1 * z))
            .pb(px(space::S3 * z))
            .flex()
            .items_center()
            .gap(px(space::S2 * z))
            .child(
                div()
                    .font(ui_font(cx))
                    .text_size(px(sm.size * z))
                    .line_height(px(sm.line_height * z))
                    .text_color(p.muted)
                    .child(marklore_core::i18n::t("自动目录 · 按名称排列")),
            )
            .child(btn)
    });
    let cta_after_inner = matches!(slot, IndexSlot::Prose { .. });

    let inner = render_slot_inner(this_ed, this, ix, slot_ix, slot, col_w, false, window, cx);
    let owner = this.entity_id();
    let fold_key = match slot {
        IndexSlot::Entry(row) => Some(crate::motion::FoldKey::IndexGroup(row.fold_key.clone())),
        IndexSlot::UnlistedHeader { .. } => Some(crate::motion::FoldKey::IndexUnlisted),
        _ => None,
    };
    let fold_clip = fold_key.and_then(|key| {
        let children = ix.fold_clips.get(&key)?;
        let vp_h = this_ed.viewport_h.max(crate::motion::FOLD_SHORT_PX);
        let min_step =
            ix_css::UNLISTED_ROW_H.min(ix_css::ROW_MIN_H) * render::index_zoom(this_ed);
        indexrow::render_fold_clip(
            owner,
            key,
            children.len(),
            vp_h,
            |_| min_step,
            |i| render_slot_inner(this_ed, this, ix, slot_ix, &children[i], col_w, true, window, cx),
        )
    });

    let bottom_pad = slot_bottom_pad(this_ed.viewport_h, slot_ix, ix.slots.len());

    div()
        .w_full()
        .when(bottom_pad > px(0.0), |d| d.pb(bottom_pad))
        .flex()
        .flex_col()
        .items_center()
        .when_some(bc_bar, |d, bc| {
            d.child(div().w_full().max_w(col_w).child(bc))
        })
        .when(!cta_after_inner, |d| d.children(gen_cta.take()))
        .child(inner)
        .when(cta_after_inner, |d| d.children(gen_cta.take()))
        .children(fold_clip)
        .into_any_element()
}

fn push_hover_rail_recorder(
    rails: &mut Vec<AnyElement>,
    ix: &IndexViewState,
    slot_ix: usize,
    row_id: &str,
    ancestor_rails: &[(usize, String)],
    in_fold_clip: bool,
    zoom: f32,
) {
    if !in_fold_clip && !ancestor_rails.is_empty() {
        let (hover_rec, anc_rec, id_rec) = (ix.hover.clone(), ancestor_rails.to_vec(), row_id.to_string());
        rails.push(
            canvas(|_, _, _| (), move |bounds, _, _, _| {
                hover_rec.borrow_mut().record_row_rails(slot_ix, &id_rec, &anc_rec, bounds, zoom);
            })
            .absolute()
            .inset_0()
            .into_any_element(),
        );
    }
}

pub(super) fn render_new_page_input_row(this_ed: &Editor,
    ix: &IndexViewState,
    slot_ix: usize,
    level: usize,
    ancestor_rails: &[(usize, String)],
    col_w: Pixels,
    in_fold_clip: bool,
) -> AnyElement {
    let Some(np) = &ix.new_page else {
        return div().into_any_element();
    };
    let p = theme::palette();
    let z = render::index_zoom(this_ed);
    let left_indent = indexrow::left_indent_px(level, z) + (ix_css::TWISTY_W + ix_css::ROW_GAP) * z;
    let mut rails: Vec<AnyElement> = ancestor_rails
        .iter()
        .map(|(anc_depth, _)| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(indexrow::rail_axis_x_px(*anc_depth, z)))
                .w(px(ix_css::GUIDE_W))
                .bg(p.line)
                .into_any_element()
        })
        .collect();
    push_hover_rail_recorder(&mut rails, ix, slot_ix, "new", ancestor_rails, in_fold_clip, z);
    div()
        .w_full()
        .flex()
        .justify_center()
        .child(
            div()
                .relative()
                .w_full()
                .max_w(col_w)
                .min_h(px(ix_css::ROW_MIN_H * z))
                .pl(px(left_indent))
                .pr(px(ix_css::ROW_PAD_R * z))
                .py(px(ix_css::ROW_PAD_Y * z))
                .flex()
                .items_center()
                .child(
                    div()
                        .id("ix-new-page-input-wrap")
                        .flex_1()
                        .min_w_0()
                        .px(px(space::S2 * z))
                        .py(px(ix_css::ROW_PAD_Y * z))
                        .rounded(px(radius::SM))
                        .border_1()
                        .border_color(p.accent)
                        .bg(p.bg)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(np.input.clone()),
                )
                .children(rails),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_run_header(
    this_ed: &Editor,
    this: &Entity<Editor>,
    ix: &IndexViewState,
    run_idx: usize,
    count: usize,
    expandable: bool,
    any_open: bool,
    show_add: bool,
    col_w: Pixels,
    cx: &App,
) -> AnyElement {
    let p = theme::palette();
    let z = render::index_zoom(this_ed);
    let xs = typography::CHROME_XS;
    let line_h = run_header_line_h(z);
    let label = marklore_core::i18n::tf!("目录 · {count} 项", count => count);
    let mut tools = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::S1 * z));
    if show_add {
        // Edit mode: new page / new folder, keyboard focus id `header:{run_idx}`
        // (action 0 or none = page, 1 = folder, as `slots::row_actions_for_slot`).
        let header_id = slots::run_header_focus_id(run_idx);
        let focused = ix.focused_ix_id.as_deref() == Some(header_id.as_str());
        let page_focused = focused && ix.focused_action != Some(1);
        let folder_focused = focused && ix.focused_action == Some(1);
        for (kind, icon, tip, btn_focused) in [
            (NewEntryKind::Page, Icon::Plus, marklore_core::i18n::t("新建页面"), page_focused),
            (NewEntryKind::Folder, Icon::Folder, marklore_core::i18n::t("新建文件夹"), folder_focused),
        ] {
            let ed_add = this.clone();
            let (id, _shot_key) = match kind {
                NewEntryKind::Page => (format!("ix-run-hdr-add:{run_idx}"), format!("run-add:{run_idx}")),
                NewEntryKind::Folder => (
                    format!("ix-run-hdr-add-folder:{run_idx}"),
                    format!("run-add-folder:{run_idx}"),
                ),
            };
            let btn = render::render_ix_tool_icon_btn(
                this_ed,
                id,
                icon,
                icons::COMPACT_GLYPH * z,
                tip,
                false,
                btn_focused,
                p,
                move |_, window, cx| {
                    ed_add.update(cx, |e, cx| {
                        actions::start_index_new_entry(e, kind, run_idx, None, window, cx);
                    });
                },
                #[cfg(feature = "shot")]
                Some((ix.shot_bounds.clone(), _shot_key)),
            );
            let wrap = div().relative().flex_none().child(btn);
            tools = tools.child(record_focused_row_bounds(
                wrap,
                btn_focused,
                &header_id,
                ix,
            ));
        }
    }
    if expandable {
        let ed_fold = this.clone();
        let icon = if any_open {
            Icon::FoldCollapse
        } else {
            Icon::FoldExpand
        };
        let tip = if any_open {
            marklore_core::i18n::t("折叠全部")
        } else {
            marklore_core::i18n::t("展开全部")
        };
        tools = tools.child(render::render_ix_tool_icon_btn(
            this_ed,
            format!("ix-run-hdr-fold:{run_idx}"),
            icon,
            icons::COMPACT_GLYPH * z,
            tip,
            false,
            false,
            p,
            move |_, _, cx| {
                ed_fold.update(cx, |e, cx| {
                    slots::toggle_run_expand_all(e, run_idx, !any_open, cx);
                });
            },
            #[cfg(feature = "shot")]
            Some((ix.shot_bounds.clone(), format!("run-fold:{run_idx}"))),
        ));
    }
    #[cfg_attr(not(feature = "shot"), allow(unused_mut))]
    let mut bar = div()
        .relative()
        .w_full()
        .max_w(col_w)
        .mt(px(space::S4 * z))
        .pb(px(space::S2 * z))
        .border_b_1()
        .border_color(p.line)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .h(px(line_h))
                .flex()
                .items_center()
                .font(ui_font(cx))
                .text_size(px(xs.size * z))
                .line_height(px(xs.line_height * z))
                .font_features(crate::shell_style::tabular_nums())
                .text_color(p.muted)
                .child(label),
        )
        .child(tools.h(px(line_h)));
    #[cfg(feature = "shot")]
    {
        let bounds_map = ix.shot_bounds.clone();
        bar = bar.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    bounds_map.borrow_mut().run_headers.insert(run_idx, bounds);
                },
            )
            .absolute()
            .inset_0(),
        );
    }
    div()
        .w_full()
        .flex()
        .justify_center()
        .child(bar)
        .into_any_element()
}

/// Closing hairline of a list band; the same in Read and Edit (the new page / new
/// folder actions live in the run header).
pub(super) fn render_run_footer(
    this_ed: &Editor,
    #[cfg_attr(not(feature = "shot"), allow(unused_variables))] ix: &IndexViewState,
    #[cfg_attr(not(feature = "shot"), allow(unused_variables))] run_idx: usize,
    col_w: Pixels,
) -> AnyElement {
    let p = theme::palette();
    let z = render::index_zoom(this_ed);
    #[cfg_attr(not(feature = "shot"), allow(unused_mut))]
    let mut bar = div()
        .relative()
        .w_full()
        .max_w(col_w)
        .pt(px(space::S2 * z))
        .border_b_1()
        .border_color(p.line)
        .mb(px(space::S3 * z));
    #[cfg(feature = "shot")]
    {
        let bounds_map = ix.shot_bounds.clone();
        bar = bar.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    bounds_map.borrow_mut().run_footers.insert(run_idx, bounds);
                },
            )
            .absolute()
            .inset_0(),
        );
    }
    div()
        .w_full()
        .flex()
        .justify_center()
        .child(bar)
        .into_any_element()
}

pub(super) fn render_index_entry_row(this_ed: &Editor,
    this: &Entity<Editor>,
    ix: &IndexViewState,
    slot_ix: usize,
    row: &EntryRowData,
    col_w: Pixels,
    is_touch: bool,
    in_fold_clip: bool,
    cx: &App,
) -> AnyElement {
    let p = theme::palette();
    let z = render::index_zoom(this_ed);
    let look = row_look(row.level, row.missing, z, p);
    let excerpt_mode = crate::settings::current().index_excerpt;
    let is_below_mode = excerpt_mode == IndexExcerptMode::Below;
    let focused = ix.focused_ix_id.as_deref() == Some(row.ix_id.as_str());
    let act_idx = focused.then_some(ix.focused_action).flatten();
    let relocate_open = ix
        .relocate
        .as_ref()
        .is_some_and(|m| {
            m.doc_rev == ix.doc_rev
                && row.line.is_some_and(|ln| m.entry_line == ln)
                && m.orig_href == row.href
        });
    let (repair_visible_at_rest, allow_hover_excerpt) =
        row_modality_flags(is_touch, focused, relocate_open);
    let top_pad = if row.level == 1 && row.first_top_in_run {
        space::S2 * z
    } else {
        space::S0
    };
    let row_id = SharedString::from(format!("ix-row:{}", row.ix_id));
    let group_name = SharedString::from(format!("ix-grp:{}", row.ix_id));

    // 1. Twisty (22x22) or spacer
    let fk = row.fold_key.clone();
    let fk_h = row.fold_key.clone();
    let def_closed = row.default_closed;
    let child_folder = row.child_path.clone();
    let ed_click = this.clone();
    let ed_tw_h = this.clone();
    let hover_tw = ix.hover.clone();
    #[cfg(feature = "shot")]
    let twisty_bounds: Option<Box<dyn Fn(Bounds<Pixels>)>> = {
        let bounds_map = ix.shot_bounds.clone();
        let key = row.ix_id.clone();
        Some(Box::new(move |bounds| {
            bounds_map.borrow_mut().twisties.insert(key.clone(), bounds);
        }))
    };
    let twisty_raw = indexrow::render_twisty(
        SharedString::from(format!("ix-twisty:{}", row.ix_id)),
        SharedString::from(format!("ix-arrow:{}", row.ix_id)),
        SharedString::from(format!("ix-twg:{}", row.ix_id)),
        row.expandable,
        row.closed,
        false,
        look.line_height,
        is_below_mode,
        z,
        p,
        move |on, window, cx| {
            let under = on && {
                let e = ed_tw_h.read(cx);
                motion::pointer_under_toolbar_cover(
                    window.mouse_position(),
                    e.list.viewport_bounds(),
                    e.toolbar_cover(),
                )
            };
            hover::IndexHoverState::set_fold_hover(&hover_tw, &fk_h, on && !under, false, cx);
        },
        move |window, cx| {
            ed_click.update(cx, |e, cx| {
                window.focus(&e.focus, cx);
                actions::toggle_index_fold(e, &fk, def_closed, child_folder.clone(), cx);
            });
        },
        #[cfg(feature = "shot")]
        twisty_bounds,
    );
    let twisty = if row.expandable && !in_fold_clip {
        let hover_rec = ix.hover.clone();
        let fk_rec = row.fold_key.clone();
        let closed_rec = row.closed;
        div()
            .relative()
            .flex_none()
            .child(twisty_raw)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        hover_rec.borrow_mut().record_twisty(
                            slot_ix,
                            fk_rec.clone(),
                            bounds,
                            closed_rec,
                            z,
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    } else {
        twisty_raw
    };

    // 2. Folder icon on the title axis (14px muted)
    let folder_icon_el = row
        .is_folder
        .then(|| indexrow::render_folder_icon(look.line_height, z, p));

    // 3. Title (or inline title editor) + tooltip
    let is_editing_title = ix
        .title_edit
        .as_ref()
        .is_some_and(|t| t.ix_id == row.ix_id);
    let note = row.child_path.as_deref().filter(|_| !row.is_folder && !row.missing && !is_editing_title);
    let (peek, peek_open) = note.map_or((None, false), |path| peek_row(this_ed, this, &row.ix_id, path, cx));
    let tip_text = if row.written.is_empty() {
        row.title.clone()
    } else if row.own_folder && !row.missing && ix.mode_is_edit {
        marklore_core::i18n::tf!("{}（Ctrl+单击打开，双击改标题）\n{}", row.title, row.written)
    } else {
        format!("{}\n{}", row.title, row.written)
    };
    let title_slot: AnyElement = if let Some(te) = ix
        .title_edit
        .as_ref()
        .filter(|t| t.ix_id == row.ix_id)
    {
        div()
            .id("ix-title-edit-wrap")
            .flex_1()
            .min_w_0()
            .px(px(space::S2 * z))
            .py(px(ix_css::ROW_PAD_Y * z))
            .rounded(px(radius::SM))
            .border_1()
            .border_color(p.accent)
            .bg(p.bg)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(te.input.clone())
            .into_any_element()
    } else {
        let allow_link_hover = !row.missing && !ix.mode_is_edit;
        let find_hits = row
            .block_ix
            .zip(row.run_entry_ord)
            .and_then(|(bi, ord)| {
                this_ed
                    .find_raw_hits(&marklore_core::edit::TextPath::top(bi))
                    .and_then(|m| m.get(&ord))
            })
            .filter(|h| !h.is_empty());
        if let Some(hits) = find_hits {
            render_entry_title_highlighted(
                SharedString::from(format!("ix-title:{}", row.ix_id)),
                &row.title,
                hits,
                &look,
                allow_link_hover,
                (!peek_open).then_some(tip_text),
                p,
                cx,
            )
        } else {
            indexrow::render_title(
                SharedString::from(format!("ix-title:{}", row.ix_id)),
                row.title.clone(),
                &look,
                allow_link_hover,
                (!peek_open).then_some(tip_text),
                p,
                cx,
            )
        }
    };

    // 4. Excerpt text (cleaned of raw Markdown / inline math)
    let excerpt_text = if row.missing || row.is_folder {
        String::new()
    } else if !row.rest.trim().is_empty() {
        index_list::plain_excerpt_text(row.rest.trim())
    } else if let Some(ek) = &row.excerpt_key {
        ix.folder
            .as_ref()
            .and_then(|f| f.excerpts.get(ek))
            .cloned()
            .unwrap_or_default()
    } else {
        String::new()
    };

    // 5. Missing tag
    let missing_tag_el = row
        .missing
        .then(|| indexrow::render_missing_tag(z, p, cx));

    // 6. Hover/focus right-side actions: open-folder + Edit-mode `.ix-tools` (incl. unify)
    let mut tool_btns: Vec<AnyElement> = Vec::new();
    if row.is_folder && !row.missing && row.child_path.is_some() && !is_editing_title {
        let cp = row.child_path.clone();
        let owner_f = row.owner_folder.clone();
        let href = row.href.clone();
        let t = row.title.clone();
        let ed_of = this.clone();
        tool_btns.push(render::render_ix_tool_icon_btn(this_ed, 
            format!("ix-open-folder:{}", row.ix_id),
            Icon::Open,
            icons::COMPACT_GLYPH * z,
            marklore_core::i18n::t("打开此目录"),
            false,
            false,
            p,
            move |_, window, cx| {
                ed_of.update(cx, |e, cx| {
                    actions::open_index_target(e, cp.clone(), Some(owner_f.clone()), &href, true, &t, window, cx);
                });
            },
            #[cfg(feature = "shot")]
            Some((ix.shot_bounds.clone(), format!("open-folder:{}", row.ix_id))),
        ));
    }
    if ix.mode_is_edit && row.own_folder && !row.missing && !is_editing_title {
        if row.can_unify {
            let child_name = row.child_name.clone().unwrap_or_default();
            let child_path = row.child_path.clone();
            let shell_weak = this_ed.ai_marks.shell.clone();
            tool_btns.push(render::render_ix_tool_icon_btn(this_ed, 
                format!("ix-unify:{}", row.ix_id),
                Icon::Refresh,
                icons::COMPACT_GLYPH * z,
                marklore_core::i18n::tf!("文件名“{child_name}”与标题不同，点击统一名字", child_name => child_name),
                false,
                false,
                p,
                move |_, window, cx| {
                    if let (Some(sh), Some(cp)) = (&shell_weak, &child_path) {
                        let cp = cp.clone();
                        let _ = sh.update(cx, |s, cx| s.start_unify_note(&cp, window, cx));
                    }
                },
                #[cfg(feature = "shot")]
                Some((ix.shot_bounds.clone(), format!("unify:{}", row.ix_id))),
            ));
        }
        if let (Some(ei), Some(ln)) = (row.entry_index, row.line) {
            let ri = row.run_idx.unwrap_or(0);
            let id_np = row.ix_id.clone();
            let ls_np = row.line_start;
            let href_np = row.href.clone();
            let rev_np = ix.doc_rev;
            let fk_np = row.fold_key.clone();
            let def_np = row.default_closed;
            let cp_np = row.child_path.clone();
            let ed_np = this.clone();
            tool_btns.push(render::render_ix_tool_icon_btn(this_ed, 
                format!("ix-tool-plus:{}", row.ix_id),
                Icon::Plus,
                icons::COMPACT_GLYPH * z,
                marklore_core::i18n::t("新建子页"),
                false,
                false,
                p,
                move |_, window, cx| {
                    let parent = NewPageParent {
                        row: ClickedRowTarget {
                            ix_id: id_np.clone(),
                            entry_index: ei,
                            line: ln,
                            line_start: ls_np,
                            href: href_np.clone(),
                            doc_rev: rev_np,
                        },
                        fold_key: fk_np.clone(),
                        default_closed: def_np,
                        child_path: cp_np.clone(),
                    };
                    ed_np.update(cx, |e, cx| {
                        actions::start_index_new_entry(
                            e,
                            NewEntryKind::Page,
                            ri,
                            Some(parent),
                            window,
                            cx,
                        );
                    });
                },
                #[cfg(feature = "shot")]
                Some((ix.shot_bounds.clone(), format!("tool-plus:{}", row.ix_id))),
            ));

            let id_rn = row.ix_id.clone();
            let ls_rn = row.line_start;
            let href_rn = row.href.clone();
            let rev_rn = ix.doc_rev;
            let ed_rn = this.clone();
            let w_rn = look.weight;
            let size_rn = look.size;
            tool_btns.push(render::render_ix_tool_icon_btn(this_ed, 
                format!("ix-tool-rename:{}", row.ix_id),
                Icon::Pencil,
                icons::COMPACT_GLYPH * z,
                marklore_core::i18n::t("改标题"),
                false,
                false,
                p,
                move |_, window, cx| {
                    let target = ClickedRowTarget {
                        ix_id: id_rn.clone(),
                        entry_index: ei,
                        line: ln,
                        line_start: ls_rn,
                        href: href_rn.clone(),
                        doc_rev: rev_rn,
                    };
                    ed_rn.update(cx, |e, cx| {
                        actions::start_index_title_edit(e, target, size_rn, w_rn, window, cx);
                    });
                },
                #[cfg(feature = "shot")]
                Some((ix.shot_bounds.clone(), format!("tool-rename:{}", row.ix_id))),
            ));

            let id_rm = row.ix_id.clone();
            let ls_rm = row.line_start;
            let href_rm = row.href.clone();
            let rev_rm = ix.doc_rev;
            let ed_rm = this.clone();
            tool_btns.push(render::render_ix_tool_icon_btn(this_ed, 
                format!("ix-tool-remove:{}", row.ix_id),
                Icon::Close,
                icons::COMPACT_GLYPH * z,
                marklore_core::i18n::t("移出目录（不删除文件）"),
                true,
                false,
                p,
                move |_, window, cx| {
                    let target = ClickedRowTarget {
                        ix_id: id_rm.clone(),
                        entry_index: ei,
                        line: ln,
                        line_start: ls_rm,
                        href: href_rm.clone(),
                        doc_rev: rev_rm,
                    };
                    ed_rm.update(cx, |e, cx| {
                        actions::remove_clicked_entry(e, target, window, cx);
                    });
                },
                #[cfg(feature = "shot")]
                Some((ix.shot_bounds.clone(), format!("tool-remove:{}", row.ix_id))),
            ));
        }
    }
    let has_tools = !tool_btns.is_empty();
    let tools_top = if is_below_mode {
        ix_css::ROW_PAD_Y_BELOW * z
    } else {
        space::S1 * z
    };
    let tools_cluster = has_tools.then(|| {
        div()
            .absolute()
            .top(px(tools_top))
            .right(px(ix_css::ROW_PAD_R * z))
            .rounded(px(radius::SM))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::INSET_HAIR * z))
            .opacity(0.0)
            .group_hover(group_name.clone(), move |s| s.bg(p.hover).opacity(1.0))
            .when(focused, |d| d.bg(p.hover).opacity(1.0))
            .children(tool_btns)
    });

    // 7. Folded count (right-aligned, tabular-nums, hidden when open)
    let count_el = (!row.missing && row.expandable && row.closed && row.total_count > 0).then(|| {
        indexrow::render_count(
            row.total_count,
            look.line_height,
            is_below_mode,
            has_tools.then(|| (group_name.clone(), focused)),
            z,
            p,
            cx,
        )
    });

    // 8. Missing repair actions (hidden at rest on pointer, always visible on touch/focus)
    let repair_el = (row.missing && row.own_folder).then(|| {
        let mut repair = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::INSET_HAIR * z))
            .when(!repair_visible_at_rest, |d| {
                d.opacity(0.0)
                    .group_hover(group_name.clone(), |s| s.opacity(1.0))
            })
            .when(repair_visible_at_rest, |d| d.opacity(1.0));
        let mut repair_ord = 0usize;
        if row.can_create_missing {
            if let (Some(ei), Some(ln)) = (row.entry_index, row.line) {
                let ed_c = this.clone();
                let id_c = row.ix_id.clone();
                let ls_c = row.line_start;
                let href_c = row.href.clone();
                let rev_c = ix.doc_rev;
                let title_c = row.title.clone();
                let btn_focused = act_idx == Some(repair_ord);
                repair_ord += 1;
                repair = repair.child(render::render_ix_text_button(this_ed, 
                    format!("ix-create:{}", row.ix_id),
                    marklore_core::i18n::t("创建"),
                    false,
                    btn_focused,
                    p,
                    cx,
                    move |_, window, cx| {
                        let target = ClickedRowTarget {
                            ix_id: id_c.clone(),
                            entry_index: ei,
                            line: ln,
                            line_start: ls_c,
                            href: href_c.clone(),
                            doc_rev: rev_c,
                        };
                        ed_c.update(cx, |e, cx| {
                            actions::create_missing_entry(e, target, &title_c, window, cx);
                        });
                    },
                    #[cfg(feature = "shot")]
                    Some((ix.shot_bounds.clone(), format!("create:{}", row.ix_id))),
                ));
            }
        }
        if let (Some(ei), Some(ln)) = (row.entry_index, row.line) {
            let ed_rel = this.clone();
            let id_rel = row.ix_id.clone();
            let ls_rel = row.line_start;
            let href_rel = row.href.clone();
            let rev_rel = ix.doc_rev;
            let btn_bounds = Rc::new(std::cell::Cell::new(None));
            let bb_read = btn_bounds.clone();
            let rel_focused = act_idx == Some(repair_ord);
            repair_ord += 1;
            let mut rel_btn = render::render_ix_text_button(this_ed, 
                format!("ix-relocate:{}", row.ix_id),
                marklore_core::i18n::t("改为指向…"),
                false,
                rel_focused,
                p,
                cx,
                move |_, window, cx| {
                    let target = ClickedRowTarget {
                        ix_id: id_rel.clone(),
                        entry_index: ei,
                        line: ln,
                        line_start: ls_rel,
                        href: href_rel.clone(),
                        doc_rev: rev_rel,
                    };
                    ed_rel.update(cx, |e, cx| {
                        actions::open_relocate_menu(e, target, bb_read.get(), window, cx);
                    });
                },
                #[cfg(feature = "shot")]
                Some((ix.shot_bounds.clone(), format!("relocate:{}", row.ix_id))),
            );
            rel_btn = rel_btn.child(record_bounds(btn_bounds, None));
            repair = repair.child(rel_btn);

            let ed_rem = this.clone();
            let id_rem = row.ix_id.clone();
            let ls_rem = row.line_start;
            let href_rem = row.href.clone();
            let rev_rem = ix.doc_rev;
            let rem_focused = act_idx == Some(repair_ord);
            repair = repair.child(render::render_ix_text_button(this_ed, 
                format!("ix-remove-missing:{}", row.ix_id),
                marklore_core::i18n::t("移出目录"),
                true,
                rem_focused,
                p,
                cx,
                move |_, window, cx| {
                    let target = ClickedRowTarget {
                        ix_id: id_rem.clone(),
                        entry_index: ei,
                        line: ln,
                        line_start: ls_rem,
                        href: href_rem.clone(),
                        doc_rev: rev_rem,
                    };
                    ed_rem.update(cx, |e, cx| {
                        actions::remove_clicked_entry(e, target, window, cx);
                    });
                },
                #[cfg(feature = "shot")]
                Some((ix.shot_bounds.clone(), format!("remove:{}", row.ix_id))),
            ));
        }
        if is_below_mode {
            div()
                .flex_none()
                .ml_auto()
                .h(px(look.line_height))
                .flex()
                .items_center()
                .child(repair)
                .into_any_element()
        } else {
            div()
                .flex_none()
                .ml_auto()
                .child(repair)
                .into_any_element()
        }
    });

    // 9. Title + Excerpt body layout (Below vs Hover)
    let center_slot: AnyElement = if is_editing_title {
        title_slot
    } else if is_below_mode {
        let line1 = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S2))
            .child(title_slot)
            .children(missing_tag_el);
        let mut col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(line1);
        if should_show_row_excerpt(IndexExcerptMode::Below, !excerpt_text.is_empty(), is_touch) {
            col = col.child(
                div()
                    .min_w_0()
                    .mt(px(ix_css::EXCERPT_BELOW_MT * z))
                    .font(ui_font(cx))
                    .text_size(px(ix_css::EXCERPT_BELOW_SIZE * z))
                    .line_height(px(ix_css::EXCERPT_BELOW_LH * z))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(p.muted)
                    .child(excerpt_text),
            );
        }
        col.into_any_element()
    } else {
        let mut line = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_baseline()
            .gap(px(ix_css::EXCERPT_HOVER_GAP * z))
            .child(title_slot)
            .children(missing_tag_el);
        if should_show_row_excerpt(IndexExcerptMode::Below, !excerpt_text.is_empty(), is_touch) {
            let ex_el = div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font(ui_font(cx))
                .text_size(px(ix_css::EXCERPT_HOVER_SIZE * z))
                .line_height(px(ix_css::EXCERPT_HOVER_LH * z))
                .font_weight(FontWeight::NORMAL)
                .text_color(p.muted)
                .child(excerpt_text.clone());
            let ex_wrapped = match hover_excerpt_look(focused, in_fold_clip) {
                HoverExcerptLook::Visible => ex_el.into_any_element(),
                HoverExcerptLook::Hidden => ex_el.opacity(0.0).into_any_element(),
                HoverExcerptLook::Overlay => {
                    let hover_ex = ix.hover.clone();
                    let ix_id_ex = row.ix_id.clone();
                    let ex_text_rec = excerpt_text;
                    ex_el
                        .opacity(0.0)
                        .relative()
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, _, _| {
                                    hover_ex.borrow_mut().record_excerpt(
                                        slot_ix,
                                        ix_id_ex.clone(),
                                        bounds,
                                        ex_text_rec.clone(),
                                        z,
                                    );
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .into_any_element()
                }
            };
            line = line.child(ex_wrapped);
        }
        line.into_any_element()
    };

    let ed_row_down = this.clone();
    let ed_row_click = this.clone();
    let hover_row = ix.hover.clone();
    let row_path = row.child_path.clone();
    let row_owner_folder = row.owner_folder.clone();
    let row_href = row.href.clone();
    let row_href_down = row.href.clone();
    let row_folder = row.is_folder;
    let row_missing = row.missing;
    let row_title = row.title.clone();
    let row_ix_id = row.ix_id.clone();
    let row_ix_id_down = row.ix_id.clone();
    let row_ix_id_hover = row.ix_id.clone();
    let row_entry_index = row.entry_index;
    let row_line = row.line;
    let row_line_start = row.line_start;
    let row_doc_rev = ix.doc_rev;
    let row_own = row.own_folder;
    let row_weight = look.weight;
    let row_size = look.size;
    let edit_own = ix.mode_is_edit && row.own_folder;
    let is_drag_source = ix.drag.as_ref().is_some_and(|d| {
        d.active
            && matches!(&d.source, IxDragSource::Entry { ix_id, .. } if ix_id == &row.ix_id)
    });
    let drop_place = ix
        .drag
        .as_ref()
        .filter(|d| d.active)
        .and_then(|d| d.drop.as_ref())
        .filter(|t| t.ix_id == row.ix_id)
        .map(|t| t.place);
    let row_pad_y = if is_below_mode {
        ix_css::ROW_PAD_Y_BELOW * z
    } else {
        ix_css::ROW_PAD_Y * z
    };

    let border_col = if drop_place == Some(IndexPlace::Into) || (focused && act_idx.is_none()) {
        p.accent
    } else {
        gpui::transparent_black()
    };
    let bg_col = if drop_place == Some(IndexPlace::Into) {
        Some(p.accent_soft)
    } else if focused || peek_open {
        Some(p.hover)
    } else {
        None
    };
    let hover_excerpt = !is_below_mode && allow_hover_excerpt;
    let (peek_track, ed_peek) = (peek.clone(), this.clone());

    let mut row_div = indexrow::row_shell(
        row_id,
        group_name,
        is_below_mode,
        row_pad_y,
        border_col,
        bg_col,
        !row.missing,
        z,
        p,
    )
    .when(is_drag_source, |d| d.opacity(DRAG_SOURCE_OPACITY))
    .when(hover_excerpt || peek.is_some(), |d| {
        d.on_hover(move |on, window, cx| {
            let under = *on && {
                let e = ed_peek.read(cx);
                motion::pointer_under_toolbar_cover(
                    window.mouse_position(),
                    e.list.viewport_bounds(),
                    e.toolbar_cover(),
                )
            };
            if let Some(row) = &peek {
                hover_peek_row(&ed_peek, row, *on && !under, window, cx);
            }
            if hover_excerpt && !window.last_input_was_touch() {
                hover::IndexHoverState::set_row_pointer_hover(
                    &hover_row,
                    &row_ix_id_hover,
                    *on,
                    under,
                    cx,
                );
            }
        })
    })
    .when_some(peek_track, |d, row| row.track(d))
    .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation();
            if edit_own {
                ed_row_down.update(cx, |e, cx| {
                    let inline_open = actions::index_has_inline_edit(e);
                    if !inline_open {
                        window.focus(&e.focus, cx);
                    }
                    e.active = None;
                    e.anchor = None;
                    if let Some(ix) = &mut e.index_view {
                        ix.focused_ix_id = Some(row_ix_id_down.clone());
                        ix.focused_action = None;
                        ix.close_relocate();
                        if !row_missing && !inline_open {
                            if let (Some(ei), Some(ln)) = (row_entry_index, row_line) {
                                ix.drag = Some(IxDragState {
                                    source: IxDragSource::Entry {
                                        ix_id: row_ix_id_down.clone(),
                                        entry_index: ei,
                                        line: ln,
                                        href: row_href_down.clone(),
                                        doc_rev: row_doc_rev,
                                    },
                                    start_pos: ev.position,
                                    active: false,
                                    drop: None,
                                });
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .on_click(move |ev: &ClickEvent, window, cx| {
            // A moved row let go over its old place: the page ends the move.
            if ed_row_click.read(cx).is_moving_index_row() {
                return;
            }
            cx.stop_propagation();
            ed_row_click.update(cx, |e, cx| {
                window.focus(&e.focus, cx);
                if let Some(ix) = &mut e.index_view {
                    ix.focused_ix_id = Some(row_ix_id.clone());
                    ix.focused_action = None;
                }
                let edit_now =
                    e.modes.mode == crate::modes::Mode::Edit && !e.is_diff() && row_own;
                if edit_now {
                    if !row_missing
                        && (ev.modifiers().control || ev.modifiers().platform)
                    {
                        actions::open_index_target(e, 
                            row_path.clone(),
                            Some(row_owner_folder.clone()),
                            &row_href,
                            row_folder,
                            &row_title,
                            window,
                            cx,
                        );
                    } else if ev.click_count() >= 2 {
                        if let (Some(ei), Some(ln)) = (row_entry_index, row_line) {
                            let target = ClickedRowTarget {
                                ix_id: row_ix_id.clone(),
                                entry_index: ei,
                                line: ln,
                                line_start: row_line_start,
                                href: row_href.clone(),
                                doc_rev: row_doc_rev,
                            };
                            actions::start_index_title_edit(e, 
                                target,
                                row_size,
                                row_weight,
                                window,
                                cx,
                            );
                        }
                    } else {
                        cx.notify();
                    }
                } else if !row_missing {
                    actions::open_index_target(e, 
                        row_path.clone(),
                        Some(row_owner_folder.clone()),
                        &row_href,
                        row_folder,
                        &row_title,
                        window,
                        cx,
                    );
                } else {
                    cx.notify();
                }
            });
        })
        .child(twisty)
        .children(folder_icon_el)
        .child(center_slot)
        .when(!is_editing_title, |d| {
            d.children(count_el)
                .children(repair_el)
                .children(tools_cluster)
        })
        .when(
            matches!(drop_place, Some(IndexPlace::Before | IndexPlace::After)),
            |d| {
                let is_before = drop_place == Some(IndexPlace::Before);
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .h(px(DROP_BAR_H))
                        .when(is_before, |b| b.top_0())
                        .when(!is_before, |b| b.bottom_0())
                        .bg(p.accent),
                )
            },
        );

    if edit_own {
        if let (Some(ei), Some(ln)) = (row.entry_index, row.line) {
            let bounds_map = ix.row_bounds.clone();
            let key = row.ix_id.clone();
            let bound_href = row.href.clone();
            let bound_rev = ix.doc_rev;
            row_div = row_div.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        let href = bound_href.clone();
                        bounds_map.record(bound_rev, |rows| {
                            rows.insert(key.clone(), PaintedRowBound { entry_index: ei, line: ln, href, bounds });
                        });
                    },
                )
                .absolute()
                .inset_0(),
            );
        }
    }
    row_div = render::record_focused_row_bounds(row_div, focused, &row.ix_id, ix);

    #[cfg(feature = "shot")]
    {
        let bounds_map = ix.shot_bounds.clone();
        let key = row.ix_id.clone();
        row_div = row_div.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    bounds_map.borrow_mut().rows.insert(key.clone(), bounds);
                },
            )
            .absolute()
            .inset_0(),
        );
    }

    // 10. Continuous vertical guide rails for all open ancestors (to the left of row_div)
    let ed_r = this.clone();
    let ed_r_h = this.clone();
    let hover_r = ix.hover.clone();
    #[cfg(feature = "shot")]
    let rail_bounds: Option<Rc<dyn Fn(String, Bounds<Pixels>)>> = {
        let bounds_map = ix.shot_bounds.clone();
        Some(Rc::new(move |rkey, bounds| {
            bounds_map.borrow_mut().rails.entry(rkey).or_insert(bounds);
        }))
    };
    let mut rails = indexrow::render_ancestor_rails(
        "ix-rail",
        &row.ix_id,
        &row.ancestor_rails,
        None,
        z,
        p,
        move |fk_h, on, window, cx| {
            let under = on && {
                let e = ed_r_h.read(cx);
                motion::pointer_under_toolbar_cover(
                    window.mouse_position(),
                    e.list.viewport_bounds(),
                    e.toolbar_cover(),
                )
            };
            hover::IndexHoverState::set_fold_hover(&hover_r, &fk_h, on && !under, true, cx);
        },
        move |fk, window, cx| {
            ed_r.update(cx, |e, cx| {
                window.focus(&e.focus, cx);
                render::toggle_index_fold_by_key(e, &fk, cx);
            });
        },
        #[cfg(feature = "shot")]
        rail_bounds,
    );
    push_hover_rail_recorder(&mut rails, ix, slot_ix, &row.ix_id, &row.ancestor_rails, in_fold_clip, z);

    div()
        .w_full()
        .flex()
        .justify_center()
        .child(indexrow::wrap_row_with_rails(
            row_div.into_any_element(),
            rails,
            row.level,
            top_pad,
            Some(col_w),
            z,
        ))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_ix_tool_icon_btn(this_ed: &Editor,
    id: String,
    icon: Icon,
    icon_size: f32,
    tip: impl Into<SharedString>,
    danger: bool,
    focused: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    #[cfg(feature = "shot")] shot_target: Option<(Rc<RefCell<IndexShotBounds>>, String)>,
) -> AnyElement {
    let z = render::index_zoom(this_ed);
    let hover_bg = if danger { p.danger_soft } else { p.paper };
    let hover_fg = if danger { p.danger } else { p.accent };
    let btn_grp = SharedString::from(format!("{id}-grp"));
    #[cfg_attr(not(feature = "shot"), allow(unused_mut))]
    let mut el = div()
        .id(SharedString::from(id))
        .group(btn_grp.clone())
        .relative()
        .flex_none()
        .size(px(icons::COMPACT_BOX * z))
        .rounded(px(radius::SM))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(if focused { hover_fg } else { p.muted })
        .when(focused, |d| d.bg(hover_bg).children(focus_ring(this_ed, focus::Kind::Button)))
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .tooltip(crate::tooltip::Tooltip::text(tip.into()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_click(ev, window, cx);
        })
        .child(
            icons::icon(icon, icon_size, if focused { hover_fg } else { p.muted })
                .group_hover(btn_grp, move |s| s.text_color(hover_fg)),
        );
    #[cfg(feature = "shot")]
    if let Some((map, key)) = shot_target {
        el = el.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    map.borrow_mut().actions.insert(key.clone(), bounds);
                },
            )
            .absolute()
            .inset_0(),
        );
    }
    el.into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_ix_text_button(this_ed: &Editor,
    id: String,
    label: &'static str,
    danger: bool,
    focused: bool,
    p: &Palette,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    #[cfg(feature = "shot")] shot_target: Option<(Rc<RefCell<IndexShotBounds>>, String)>,
) -> gpui::Stateful<gpui::Div> {
    let z = render::index_zoom(this_ed);
    let sm = typography::CHROME_SM;
    let hover_bg = if danger { p.danger_soft } else { p.paper };
    let hover_fg = if danger { p.danger } else { p.accent };
    let btn = div()
        .id(SharedString::from(id))
        .relative()
        .flex_none()
        .px(px(space::S2 * z))
        .py(px(space::INSET_HAIR * z))
        .rounded(px(radius::SM))
        .font(ui_font(cx))
        .text_size(px(sm.size * z))
        .line_height(px(sm.line_height * z))
        .text_color(if focused { hover_fg } else { p.muted })
        .when(focused, |d| d.bg(hover_bg).children(focus_ring(this_ed, focus::Kind::Button)))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_click(ev, window, cx);
        })
        .child(label);
    #[cfg(feature = "shot")]
    let btn = if let Some((bounds_map, key)) = shot_target {
        btn.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    bounds_map.borrow_mut().actions.insert(key.clone(), bounds);
                },
            )
            .absolute()
            .inset_0(),
        )
    } else {
        btn
    };
    btn
}

pub(super) fn render_unlisted_header(this_ed: &Editor,
    this: &Entity<Editor>,
    #[cfg_attr(not(feature = "shot"), allow(unused_variables))] ix: &IndexViewState,
    count: usize,
    open: bool,
    col_w: Pixels,
    cx: &App,
) -> AnyElement {
    let p = theme::palette();
    let z = render::index_zoom(this_ed);
    let sm = typography::CHROME_SM;
    let ed_t = this.clone();
    let label = marklore_core::i18n::tf!("未列入目录 · {count}", count => count);
    let focused = ix.focused_ix_id.as_deref() == Some("unlisted:header");

    let mut btn = div()
        .id("ix-unlisted-toggle")
        .group("ix-unlisted-hdr-grp")
        .relative()
        .w_full()
        .min_h(px(ix_css::UNLISTED_TOGGLE_H * z))
        .rounded(px(radius::SM))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::S2 * z))
        .cursor_pointer()
        .text_color(if focused { p.ink } else { p.muted })
        .when(focused, |d| d.bg(p.hover).children(focus_ring(this_ed, focus::Kind::Row)))
        .hover(move |s| s.text_color(p.ink))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            ed_t.update(cx, |e, cx| {
                window.focus(&e.focus, cx);
                if let Some(ix) = &mut e.index_view {
                    ix.focused_ix_id = Some("unlisted:header".to_string());
                    ix.focused_action = None;
                }
                actions::toggle_unlisted_tray(e, cx);
            });
        })
        .child(
            div()
                .flex_none()
                .size(px(ix_css::TWISTY_W * z))
                .flex()
                .items_center()
                .justify_center()
                .child(motion::disclosure(
                    "ix-unlisted-arrow",
                    open,
                    move |_| {
                        icons::icon(Icon::ChevronRight, icons::COMPACT_GLYPH * z, p.muted)
                            .group_hover("ix-unlisted-hdr-grp", move |s| s.text_color(p.ink))
                    },
                )),
        )
        .child(
            div()
                .flex_none()
                .font(ui_font(cx))
                .text_size(px(sm.size * z))
                .line_height(px(sm.line_height * z))
                .font_weight(FontWeight::SEMIBOLD)
                .font_features(crate::shell_style::tabular_nums())
                .child(label),
        )
        .child(div().flex_1().h(px(ix_css::GUIDE_W)).bg(p.line));

    btn = render::record_focused_row_bounds(btn, focused, "unlisted:header", ix);

    #[cfg(feature = "shot")]
    {
        let bounds_map = ix.shot_bounds.clone();
        btn = btn.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    bounds_map.borrow_mut().unlisted_toggle = Some(bounds);
                },
            )
            .absolute()
            .inset_0(),
        );
    }

    div()
        .w_full()
        .flex()
        .justify_center()
        .child(
            div()
                .w_full()
                .max_w(col_w)
                .mt(px(space::S2 * z))
                .child(btn),
        )
        .into_any_element()
}

pub(super) fn render_unlisted_item(this_ed: &Editor,
    this: &Entity<Editor>,
    #[cfg_attr(not(feature = "shot"), allow(unused_variables))] ix: &IndexViewState,
    child: &FolderChild,
    display: &str,
    can_unify: bool,
    col_w: Pixels,
    cx: &App,
) -> AnyElement {
    let p = theme::palette();
    let z = render::index_zoom(this_ed);
    let md = typography::CHROME_MD;
    let tip = if let Some(t) = &child.title {
        format!("{t}\n{}", child.name)
    } else {
        child.name.clone()
    };
    let ed_o = this.clone();
    let cp = child.path.clone();
    let href = index_list::href_for(&child.name, child.directory);
    let is_dir = child.directory;
    let cname = child.name.clone();
    let uid = format!("unlisted:{}", child.name.to_lowercase());
    let (peek, peek_open) =
        if is_dir { (None, false) } else { peek_row(this_ed, this, &uid, &child.path, cx) };

    let mut title_el = div()
        .id(SharedString::from(format!("ix-unlisted-link:{}", child.name)))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(ix_css::ROW_GAP * z))
        .min_w_0()
        .flex_shrink(1.0)
        .cursor_pointer()
        .when(!peek_open, |d| d.tooltip(crate::tooltip::Tooltip::text(tip)));
    if is_dir {
        title_el = title_el.child(
            div()
                .flex_none()
                .child(icons::icon(Icon::Folder, ix_css::FOLDER_ICON * z, p.muted)),
        );
    }
    let allow_link_hover = !ix.mode_is_edit;
    title_el = title_el.child(
        div()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .font(ui_font(cx))
            .text_size(px(md.size * z))
            .line_height(px(md.line_height * z))
            .text_color(p.muted)
            .when(allow_link_hover, |d| {
                d.hover(move |s| s.text_color(p.accent).underline())
            })
            .child(display.to_string()),
    );

    let row_focused = ix.focused_ix_id.as_deref() == Some(uid.as_str());
    let act_idx = row_focused.then_some(ix.focused_action).flatten();
    let group_name = SharedString::from(format!("ix-unlisted-grp:{}", child.name));
    let edit_actions = ix.mode_is_edit.then(|| {
        let mut cluster = div()
            .flex_none()
            .ml_auto()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::INSET_HAIR * z))
            .when(!row_focused, |d| {
                d.opacity(0.0)
                    .group_hover(group_name.clone(), |s| s.opacity(1.0))
            })
            .when(row_focused, |d| d.opacity(1.0));
        if can_unify {
            let child_name = child.name.clone();
            let child_path = child.path.clone();
            let shell_weak = this_ed.ai_marks.shell.clone();
            cluster = cluster.child(render::render_ix_tool_icon_btn(this_ed, 
                format!("ix-unlisted-unify:{child_name}"),
                Icon::Refresh,
                icons::COMPACT_GLYPH * z,
                marklore_core::i18n::tf!("文件名“{child_name}”与标题不同，点击统一名字", child_name => child_name),
                false,
                act_idx == Some(0),
                p,
                move |_, window, cx| {
                    if let Some(sh) = &shell_weak {
                        let cp = child_path.clone();
                        let _ = sh.update(cx, |s, cx| s.start_unify_note(&cp, window, cx));
                    }
                },
                #[cfg(feature = "shot")]
                None,
            ));
        }
        let ed_add = this.clone();
        let cn = child.name.clone();
        let dir_flag = is_dir;
        let disp = display.to_string();
        let btn = render::render_ix_text_button(this_ed, 
            format!("ix-unlisted-add:{}", child.name),
            marklore_core::i18n::t("加入目录"),
            false,
            act_idx == Some(usize::from(can_unify)),
            p,
            cx,
            move |_, _, cx| {
                ed_add.update(cx, |e, cx| {
                    actions::add_unlisted_to_index(e, &cn, dir_flag, &disp, cx);
                });
            },
            #[cfg(feature = "shot")]
            Some((ix.shot_bounds.clone(), format!("unlisted-add:{}", child.name))),
        );
        cluster.child(btn)
    });

    let ed_down = this.clone();
    let ed_peek = this.clone();
    let child_drag = child.clone();
    let disp_drag = display.to_string();
    let drag_rev = ix.doc_rev;
    let edit_mode = ix.mode_is_edit;
    let is_drag_source = ix.drag.as_ref().is_some_and(|d| {
        d.active && matches!(&d.source, IxDragSource::Unlisted { child: c, .. } if c.name == child.name)
    });

    let mut row = div()
        .id(SharedString::from(format!("ix-unlisted-item:{}", child.name)))
        .group(group_name)
        .relative()
        .w_full()
        .min_h(px(ix_css::UNLISTED_ROW_H * z))
        .pl(px((ix_css::TWISTY_W + ix_css::ROW_GAP) * z))
        .pr(px(ix_css::ROW_PAD_R * z))
        .py(px(ix_css::ROW_PAD_Y * z))
        .rounded(px(radius::SM))
        .when(is_drag_source, |d| d.opacity(DRAG_SOURCE_OPACITY))
        .when(row_focused || peek_open, |d| d.bg(p.hover))
        .when_some(peek, |d, row| {
            row.track(d).on_hover(move |on, window, cx| hover_peek_row(&ed_peek, &row, *on, window, cx))
        })
        .when(row_focused && act_idx.is_none(), |d| d.children(focus_ring(this_ed, focus::Kind::Row)))
        .hover(move |s| s.bg(p.hover))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(ix_css::ROW_GAP * z))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation();
            if edit_mode {
                let cd = child_drag.clone();
                let dd = disp_drag.clone();
                ed_down.update(cx, |e, cx| {
                    if !actions::index_has_inline_edit(e) {
                        window.focus(&e.focus, cx);
                        if let Some(ix) = &mut e.index_view {
                            ix.drag = Some(IxDragState {
                                source: IxDragSource::Unlisted {
                                    child: cd,
                                    display: dd,
                                    doc_rev: drag_rev,
                                },
                                start_pos: ev.position,
                                active: false,
                                drop: None,
                            });
                        }
                    }
                });
            }
        })
        .on_click(move |_, window, cx| {
            if ed_o.read(cx).is_moving_index_row() {
                return;
            }
            cx.stop_propagation();
            ed_o.update(cx, |e, cx| {
                actions::open_index_target(e, 
                    Some(cp.clone()),
                    cp.parent().map(Path::to_path_buf),
                    &href,
                    is_dir,
                    &cname,
                    window,
                    cx,
                );
            });
        })
        .child(title_el)
        .children(edit_actions);

    row = render::record_focused_row_bounds(row, row_focused, &uid, ix);

    #[cfg(feature = "shot")]
    {
        let bounds_map = ix.shot_bounds.clone();
        let key = child.name.clone();
        row = row.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    bounds_map.borrow_mut().unlisted_rows.insert(key.clone(), bounds);
                },
            )
            .absolute()
            .inset_0(),
        );
    }

    div()
        .w_full()
        .flex()
        .justify_center()
        .child(div().w_full().max_w(col_w).child(row))
        .into_any_element()
}

pub(super) fn place_relocate_popover(anchor: Option<Bounds<Pixels>>, pane: Bounds<Pixels>) -> Point<Pixels> {
    let fallback = || {
        Bounds::new(
            pane.origin + point(px(space::S6), px(space::S6)),
            gpui::size(px(icons::COMPACT_BOX), px(icons::COMPACT_BOX)),
        )
    };
    let size = gpui::size(px(ix_css::POPOVER_W), px(ix_css::POPOVER_MAX_H));
    place_floating(FloatSpec {
        gap: space::S1,
        clamp_x: (true, false),
        keep: Some(Side::Below),
        ..FloatSpec::new(anchor.unwrap_or_else(fallback), size, pane, Side::Below)
    })
    .origin - pane.origin
}

pub(super) fn step_relocate_choice(loading: bool, len: usize, cur: usize, delta: Option<isize>, end: bool) -> Option<usize> {
    let step = delta.map_or(ListStep::Edge(end), ListStep::By);
    (!loading).then(|| step_list_cursor(Some(cur), step, len, |_| true, ListEdge::Clamp)).flatten()
}

pub(super) fn render_relocate_popover(this_ed: &Editor, this: &Entity<Editor>, cx: &App) -> Option<AnyElement> {
    let ix = this_ed.index_view.as_ref()?;
    let menu = ix.relocate.as_ref()?;
    let p = theme::palette();
    let current_theme = theme::current();
    let origin = place_relocate_popover(menu.bounds, this_ed.list.viewport_bounds());
    let sm = typography::CHROME_SM;

    let mut list_col = div()
        .id("ix-relocate-list")
        .w(px(ix_css::POPOVER_W))
        .max_h(px(ix_css::POPOVER_MAX_H))
        .overflow_y_scroll()
        .p(px(space::S1))
        .flex()
        .flex_col()
        .gap(px(ix_css::DROP_GAP_PX));

    if menu.loading && menu.choices.is_empty() {
        list_col = list_col.child(
            div()
                .w_full()
                .min_h(px(ix_css::UNLISTED_ROW_H))
                .px(px(space::S2))
                .flex()
                .items_center()
                .font(ui_font(cx))
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .text_color(p.muted)
                .child(marklore_core::i18n::t("正在查找…")),
        );
    } else {
        for (ci, choice) in menu.choices.iter().enumerate() {
            let ed_pick = this.clone();
            let selected = ci == menu.selected;
            list_col = list_col.child(
                div()
                    .id(SharedString::from(format!("ix-rel-choice:{ci}")))
                    .w_full()
                    .min_h(px(ix_css::UNLISTED_ROW_H))
                    .px(px(space::S2))
                    .rounded(px(radius::SM))
                    .flex()
                    .items_center()
                    .font(ui_font(cx))
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(if selected { p.accent } else { p.ink })
                    .when(selected, |d| d.bg(p.hover))
                    .hover(move |s| s.bg(p.hover))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        ed_pick.update(cx, |e, cx| {
                            actions::apply_relocate_choice(e, ci, cx);
                        });
                    })
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(choice.label.clone()),
                    ),
            );
        }
    }

    let card = elevation::apply_depth(
        div()
            .occlude()
            .rounded(px(radius::MD))
            .bg(p.paper)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(crate::smooth_scroll::smooth_div("ix-relocate-smooth", list_col)),
        elevation::Elevation::L2,
        current_theme,
    );

    Some(
        deferred(div().absolute().top(origin.y).left(origin.x).child(card))
            .with_priority(elevation::z::FLOAT_MENU)
            .into_any_element(),
    )
}

pub(super) fn toggle_index_fold_by_key(this_ed: &mut Editor, fold_key: &str, cx: &mut Context<Editor>) {
    let found = this_ed.index_view.as_ref().and_then(|ix| {
        ix.slots.iter().find_map(|s| match s {
            IndexSlot::Entry(r) if r.fold_key == fold_key => {
                Some((r.default_closed, r.child_path.clone()))
            }
            _ => None,
        })
    });
    if let Some((def_closed, child_path)) = found {
        actions::toggle_index_fold(this_ed, fold_key, def_closed, child_path, cx);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_entry_title_highlighted(
    id: SharedString,
    title: &str,
    hits: &[(Vec<HitSpan>, bool)],
    look: &RowLook,
    allow_link_hover: bool,
    tip: Option<String>,
    p: &Palette,
    cx: &App,
) -> AnyElement {
    let mut ranges: Vec<(usize, usize, bool)> = Vec::new();
    for (spans, is_cur) in hits {
        for sp in spans {
            if let HitSpan::Flat(r) = sp
                && r.start < r.end
                && r.end <= title.len()
                && title.is_char_boundary(r.start)
                && title.is_char_boundary(r.end)
            {
                ranges.push((r.start, r.end, *is_cur));
            }
        }
    }
    if ranges.is_empty() {
        return indexrow::render_title(
            id,
            title.to_string(),
            look,
            allow_link_hover,
            tip,
            p,
            cx,
        );
    }
    ranges.sort_by_key(|&(s, e, c)| (s, std::cmp::Reverse(c), e));
    let accent = p.accent;
    let mut pos = 0usize;
    let mut row_el = div()
        .id(id)
        .min_w_0()
        .flex_shrink(1.0)
        .overflow_hidden()
        .whitespace_nowrap()
        .flex()
        .flex_row()
        .font(ui_font(cx))
        .text_size(px(look.size))
        .line_height(px(look.line_height))
        .font_weight(look.weight)
        .text_color(look.ink)
        .when(allow_link_hover, |d| {
            d.cursor_pointer()
                .hover(move |s| s.text_color(accent).underline())
        })
        .when_some(tip, |d, tip| d.tooltip(crate::tooltip::Tooltip::text(tip)));
    for (s, e, is_cur) in ranges {
        if s < pos {
            continue;
        }
        if pos < s {
            row_el = row_el.child(title[pos..s].to_string());
        }
        let bg = if is_cur { current_match_bg() } else { match_bg() };
        row_el = row_el.child(
            div()
                .rounded(px(radius::SM))
                .bg(bg)
                .child(title[s..e].to_string()),
        );
        pos = e;
    }
    if pos < title.len() {
        row_el = row_el.child(title[pos..].to_string());
    }
    row_el.into_any_element()
}
