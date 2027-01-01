use std::cell::Cell;
#[cfg(feature = "shot")]
use std::{cell::RefCell, collections::HashMap};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, Entity, ListState, MouseButton, MouseMoveEvent,
    Pixels, Point, SharedString, WeakEntity, Window, canvas, div, linear_color_stop,
    linear_gradient, list, point, px, size,
};
use marklore_core::edit::TextPath;

use crate::blockdraw::{DrawCtx, render_block, render_footnotes_section};
use crate::editor::{OpenDisposition, on_open_click};
use crate::floating::{mount_fading_in_window, mount_in_window, mount_with_margin, record_bounds};
use crate::icons::{self, Icon};
use crate::shell_style::{
    elevation, layout, motion, radius, space, tabular_nums, ui_font,
};

use super::float_win::ResizeEdge;
use super::interact;
use super::render::{PreviewCard, PreviewHost, wrap_preview_target};
use super::{
    NotePeek, PreviewBack, PreviewClose, PreviewCopy, PreviewForward, PreviewInsertLink,
    PreviewMoveDown, PreviewMoveLeft, PreviewMoveRight, PreviewMoveUp, PreviewOpenNewTab, PreviewOpenNote,
    PreviewPageDown, PreviewPageUp, PreviewResetWindow, PreviewScrollDir, PreviewScrollDown,
    PreviewScrollEnd, PreviewScrollHome, PreviewScrollUp, PreviewSelectAll, PreviewTogglePin,
    PreviewZoomIn, PreviewZoomOut, PreviewZoomReset, ZOOM_IN_TIP, ZOOM_OUT_TIP,
};

enum PreviewSizeBtnFace {
    Icon(Icon),
    Text(String),
}

fn preview_zoom_btn(
    id: &'static str,
    face: PreviewSizeBtnFace,
    delta: i16,
    disabled: bool,
    tabular: bool,
    tip: impl Into<SharedString>,
    ui: crate::shell_style::UiScale,
    p: &crate::theme::Palette,
    #[cfg(feature = "shot")] zoom_btns: Rc<
        RefCell<Vec<(&'static str, String, String, bool, Option<Bounds<Pixels>>)>>,
    >,
    peek: &WeakEntity<NotePeek>,
) -> AnyElement {
    let tip: SharedString = tip.into();
    let xs = ui.xs;
    let color = if disabled { p.muted.opacity(0.45) } else { p.ink };
    let mut b = div()
        .id(id)
        .relative()
        .h(px(icons::COMPACT_BOX))
        .min_w(px(icons::COMPACT_BOX))
        .px(px(space::S1))
        .rounded(px(radius::SM))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(xs.size))
        .line_height(px(xs.line_height))
        .when(tabular, |d| d.font_features(tabular_nums()))
        .text_color(color)
        .tooltip(crate::tooltip::Tooltip::text(tip.clone()));
    if !disabled {
        let pk = peek.clone();
        b = b
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed))
            .on_click(move |_, _, cx| {
                let _ = pk.update(cx, |pk, cx| pk.step_preview_size(delta, cx));
            });
    }
    #[cfg(feature = "shot")]
    let shot_label = match &face {
        PreviewSizeBtnFace::Icon(Icon::Minus) => "-".to_string(),
        PreviewSizeBtnFace::Icon(Icon::Plus) => "+".to_string(),
        PreviewSizeBtnFace::Icon(_) => String::new(),
        PreviewSizeBtnFace::Text(s) => s.clone(),
    };
    let b = match face {
        PreviewSizeBtnFace::Icon(ic) => b.child(icons::icon(ic, icons::COMPACT_GLYPH, color)),
        PreviewSizeBtnFace::Text(label) => b.child(label),
    };
    #[cfg(feature = "shot")]
    let b = {
        let idx = {
            let mut v = zoom_btns.borrow_mut();
            let idx = v.len();
            v.push((id, shot_label, tip.to_string(), disabled, None));
            idx
        };
        b.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    if let Some(slot) = zoom_btns.borrow_mut().get_mut(idx) {
                        slot.4 = Some(bounds);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
    };
    b.into_any_element()
}

#[derive(Clone)]
pub(super) struct PeekCtxMenu {
    pub(super) pos: Point<Pixels>,
    pub(super) selected: Option<usize>,
    pub(super) bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl PeekCtxMenu {
    pub(super) fn new(pos: Point<Pixels>) -> Self {
        Self {
            pos,
            selected: None,
            bounds: Rc::new(Cell::new(None)),
        }
    }
}

/// Frames a drag is followed after the last move of the pointer or the card:
/// one for rows drawn only then, the others so that a wheel turned as a glide
/// ends is not missed.
const DRAG_FRAMES: u8 = 3;

impl super::PreviewLoaded {
    fn list_top(&self) -> gpui::ListOffset {
        self.list.scroll_delta_from_untracked(gpui::ListOffset::default(), u64::MAX).1
    }

    /// Moves the texts and the target recorded to where the list has them now.
    pub(super) fn sync_flats(&self) {
        let (was, generation) = self.flats_top.get();
        let (dy, top, now) = self.list.scroll_delta_from_untracked(was, generation);
        self.flats_top.set((top, now));
        let held = self.list.retained_item_range();
        let target = dy.zip(self.target_bounds.get()).filter(|_| self.target_row().is_some_and(|row| held.contains(&row)));
        self.target_bounds.set(target.map(|(dy, b)| Bounds { origin: point(b.origin.x, b.origin.y - dy), ..b }));
        self.painted_flats.borrow_mut().moved(dy, held);
    }

    fn text_at(&self, pos: Point<Pixels>) -> Option<(TextPath, usize, Option<String>)> {
        self.sync_flats();
        interact::hit_painted_flat(&self.painted_flats.borrow().rows, pos)
    }

    /// The link pressed, when it is let go at `pos`, where it was: its note and target.
    fn released_link(&self, pos: Point<Pixels>) -> Option<(std::path::PathBuf, String)> {
        let (dest, at) = self.pending_link_click.borrow_mut().take()?;
        let moved = f32::from(pos.x - at.x).hypot(f32::from(pos.y - at.y));
        (moved <= motion::LINK_PREVIEW_REST_SLOP_PX).then(|| (self.note_path.clone(), dest))
    }

    pub(super) fn drag_selection_to(&self, pos: Point<Pixels>) -> bool {
        let mut selection = self.selection.borrow_mut();
        let Some(s) = selection.as_mut().filter(|s| s.dragging) else { return false };
        let Some((path, at, _)) = self.text_at(pos) else { return false };
        let head = interact::PreviewPoint { path, at };
        if s.head == head { return false; }
        s.head = head;
        true
    }
}

/// Puts the selection's end at the pointer before each of the next frames.
fn start_drag_follow(peek: WeakEntity<NotePeek>, loaded: &super::PreviewLoaded, window: &Window) {
    if loaded.drag_frames.replace(DRAG_FRAMES) == 0 {
        follow_drag(peek, loaded.list_top(), window);
    }
}

/// Runs before a frame is drawn. Deferred, so that it comes after the step of a
/// glide whichever of the two was asked for first. The notify has every row
/// painted again, which records where each one is.
fn follow_drag(peek: WeakEntity<NotePeek>, seen: gpui::ListOffset, window: &Window) {
    window.on_next_frame(move |window, cx| window.defer(cx, move |window, cx| {
        let Some(ent) = peek.upgrade() else { return };
        let pk = ent.read(cx);
        let Some(loaded) = &pk.loaded else { return };
        let left = loaded.drag_frames.get();
        if left == 0 {
            return;
        }
        let top = loaded.list_top();
        let glides = seen != top;
        loaded.drag_frames.set(if glides { DRAG_FRAMES } else { left - 1 });
        if left > 1 || glides {
            follow_drag(peek, top, window);
        }
        if loaded.drag_selection_to(loaded.drag_pos.get()) || glides {
            let id = pk.card_view_id();
            cx.notify(id);
        }
    }));
}

/// Watches the window for the end of a drag over the card's text: the button is
/// let go, wherever the pointer is, or a move finds it up.
fn watch_drag_release(peek: WeakEntity<NotePeek>, window: &mut Window) {
    let end = |peek: &WeakEntity<NotePeek>, released: Option<Point<Pixels>>, cx: &mut App| {
        let _ = peek.update(cx, |pk, cx| {
            if pk.end_selection_drag(released) {
                pk.notify_card_view(cx);
            }
        });
    };
    let moved = peek.clone();
    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
        if crate::smooth_scroll::is_capture(phase) && ev.pressed_button != Some(MouseButton::Left) {
            end(&moved, None, cx);
        }
    });
    window.on_mouse_event(move |ev: &gpui::MouseUpEvent, phase, _, cx| {
        if crate::smooth_scroll::is_capture(phase) && ev.button == MouseButton::Left {
            end(&peek, Some(ev.position), cx);
        }
    });
}

fn peek_listener<E>(
    peek: &WeakEntity<NotePeek>,
    f: impl Fn(&mut NotePeek, &E, &mut Window, &mut Context<NotePeek>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let peek = peek.clone();
    move |ev, window, cx| {
        let _ = peek.update(cx, |pk, cx| f(pk, ev, window, cx));
    }
}

fn peek_entity_listener<E>(
    peek: &WeakEntity<NotePeek>,
    f: impl Fn(&Entity<NotePeek>, &E, &mut Window, &mut App) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let peek = peek.clone();
    move |ev, window, cx| {
        if let Some(ent) = peek.upgrade() {
            f(&ent, ev, window, cx);
        }
    }
}

impl NotePeek {
    pub(super) fn render_card_body_part(
        &self,
        peek: &Entity<Self>,
        window: &mut Window,
        cx: &App,
    ) -> Option<(f32, f32, f32, f32, u16, Option<ListState>, AnyElement)> {
        if !self.visible {
            return None;
        }
        #[cfg(feature = "shot")]
        if self.loaded.is_some()
            && self.last_first_frame_ms.get().is_none()
            && let Some(t0) = self.request_started_at.take()
        {
            self.last_first_frame_ms.set(Some(t0.elapsed().as_secs_f64() * 1000.0));
        }
        let theme = crate::theme::current();
        let p = crate::theme::palette_for(theme);
        let vp = window.viewport_size();
        let rect = self.resolved_rect(vp, cx);
        let (left, top, card_w, card_h) = (rect.left, rect.top, rect.width, rect.height);

        let preview_size = self.preview_size;
        #[cfg(feature = "shot")]
        {
            self.zoom_buttons.borrow_mut().clear();
            self.header_buttons.borrow_mut().clear();
        }
        let body_h = super::folds::card_body_height(card_h);
        self.card_viewport_h.set(body_h);

        let card_focused = self.card_focus.is_focused(window);
        let mut base_style = self.style.clone();
        if base_style.color != p.ink {
            crate::theme::apply_to_text_style(&mut base_style, p);
        }
        if !card_focused {
            base_style.selection = base_style.selection.opacity(0.6);
        }
        base_style.size = px(preview_size as f32);
        let peek_weak = peek.downgrade();

        let (hover_list, raw_body) = if let Some(loaded) = &self.loaded {
            let doc = loaded.doc.clone();
            let places = loaded.places.clone();
            let footnotes = loaded.footnotes.clone();
            let sections = loaded.sections.clone();
            let folded_sections = loaded.folded_sections.clone();
            let details_folds = loaded.details_folds.clone();
            let code_open = loaded.code_open.clone();
            let code_unwrapped = loaded.code_unwrapped.clone();
            let prop_unfolded = loaded.prop_unfolded;
            let prop_more_open = loaded.prop_more_open;
            let formulas = self.formulas.clone();
            let target_path = loaded.target_path.clone();
            let target_bounds = loaded.target_bounds.clone();
            let align_pending = loaded.align_pending.clone();
            let selection = loaded.selection.clone();
            let painted_flats = loaded.painted_flats.clone();
            let p_style = base_style.clone();
            let note_path = loaded.note_path.clone();
            let img_store = self.images.clone();
            let lib_root = self.library_root.clone();
            let pad_x = space::S6;
            let inner_w = px(super::folds::card_inner_width(card_w));
            let is_resizing_drag = matches!(
                self.drag.as_ref().map(|d| d.kind),
                Some(super::float_win::DragKind::Resize(_))
            );
            let flush_due = !is_resizing_drag || self.resize_flush_due.replace(false);
            if !flush_due {
                loaded.note_all_dirty();
            }
            let is_footnote_preview = loaded.is_footnote_preview;
            let footnote_preview_num = loaded.footnote_preview_num;
            let show_footnotes = !is_footnote_preview && !footnotes.is_empty();
            let last_visible = loaded.last_visible;
            let preview_list = loaded.list.clone();
            let peek_scroll = peek_weak.clone();
            let peek_flats = peek_weak.clone();
            let peek_flush = peek_weak.clone();
            let metrics = Rc::new(Cell::new((inner_w, body_h)));
            let laid_out = metrics.clone();
            let on_scroll_preview: crate::smooth_scroll::OnScrollHook = std::rc::Rc::new(move |window, cx| {
                if let Some(ent) = peek_scroll.upgrade() {
                    ent.update(cx, |pk, _| {
                        if let Some(loaded) = &pk.loaded {
                            loaded.user_scrolled.set(true);
                            loaded.align_pending.set(false);
                            let dragging = loaded.selection.borrow().as_ref().is_some_and(|s| s.dragging);
                            if dragging {
                                start_drag_follow(peek_scroll.clone(), loaded, window);
                            }
                        }
                    });
                }
            });
            let invalid_ed = WeakEntity::new_invalid();
            let folds = crate::blockdraw::FoldOwner { owner: peek.entity_id(), doc_rev: self.doc_rev };
            let raw_body = div()
                .relative()
                .size_full()
                .text_size(base_style.size)
                .child(
                    canvas(
                        move |bounds, _, cx| {
                            if flush_due
                                && let Some(ent) = peek_flush.upgrade()
                            {
                                let list_w = f32::from(bounds.size.width);
                                let actual_inner_w = super::folds::card_inner_width(list_w);
                                let actual_body_h = if f32::from(bounds.size.height) > 1.0 {
                                    f32::from(bounds.size.height)
                                } else {
                                    body_h
                                };
                                laid_out.set((px(actual_inner_w), actual_body_h));
                                ent.read(cx).flush_loaded_heights(list_w, actual_inner_w, actual_body_h);
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(
                    list(loaded.list.clone(), move |ix, window, _cx| {
                        let (inner_w, body_h) = metrics.get();
                        #[cfg(test)]
                        super::arrival::worked::ROWS.with(|n| n.set(n.get() + 1));
                        let Some(entry) = doc.blocks.get(ix) else {
                            return div().into_any_element();
                        };
                        let place = places.get(ix).copied().unwrap_or_default();
                        if let Some(h) = crate::sections::undrawn_row_height(
                            place.anchor,
                            sections.hidden(ix, &folded_sections),
                            !is_footnote_preview && footnotes.is_def_block(ix),
                            false,
                        ) {
                            return div().h(h).into_any_element();
                        }
                        let is_target = target_path
                            .as_ref()
                            .is_some_and(|tp| tp.steps.is_empty() && tp.block == ix);
                        let is_last = Some(ix) == last_visible;
                        let block_w = (inner_w - px(place.indent)).max(px(120.0));
                        let img_ctx = img_store.as_ref().map(|store| {
                            crate::images::ImageContext::for_note(
                                store.clone(),
                                note_path.clone(),
                                lib_root.clone(),
                                ix,
                                body_h,
                            )
                        });
                        let top_pad = if ix == 0 { space::S4 } else { place.space_above };
                        let sec_peek = peek_weak.clone();
                        let on_sec_toggle: std::rc::Rc<dyn Fn(usize, &mut App)> =
                            std::rc::Rc::new(move |sec_ix, cx| {
                                let _ = sec_peek.update(cx, |pk, cx| pk.toggle_section(sec_ix, cx));
                            });
                        let (decor, rule_join, summary_el) = crate::sectionfold::render_preview_section_decor(
                            &sections,
                            &places,
                            &folded_sections,
                            ix,
                            place,
                            top_pad,
                            pad_x,
                            &p_style,
                            on_sec_toggle,
                        );
                        let host = PreviewHost {
                            doc: &doc,
                            formulas: &formulas,
                            note_path: &note_path,
                            ed_weak: &invalid_ed,
                            images: img_ctx.as_ref(),
                            footnotes: Some(&footnotes),
                            in_footnote: footnote_preview_num,
                            footnote_drawn: None,
                            details_folds: Some(&details_folds),
                            code_open: Some(&code_open),
                            code_unwrapped: Some(&code_unwrapped),
                            prop_unfolded,
                            prop_more_open,
                            folds: Some(folds),
                            viewport_h: body_h,
                            target_path: target_path.as_ref(),
                            target_bounds: Some(&target_bounds),
                            align_pending: Some(&align_pending),
                            card: Some(PreviewCard {
                                selection: &selection,
                                painted_flats: &painted_flats,
                                peek: &peek_weak,
                            }),
                        };
                        crate::rawdraw::RULE_JOIN.with(|j| j.set(rule_join));
                        let block_el = render_block(
                            &host,
                            &entry.block,
                            &TextPath::top(ix),
                            DrawCtx { style: &p_style, max_width: block_w, wrap: place.wrap_align, room: None },
                            window,
                        );
                        crate::rawdraw::RULE_JOIN.with(|j| j.set(None));
                        let mut content_el = if let Some(summary_badge) = summary_el {
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_baseline()
                                .gap(px(space::S2))
                                .child(div().flex_1().min_w_0().child(block_el))
                                .child(summary_badge)
                                .into_any_element()
                        } else {
                            block_el
                        };
                        if is_target {
                            content_el = wrap_preview_target(
                                content_el,
                                Some(&align_pending),
                                Some(&target_bounds),
                                Some(peek_weak.clone()),
                            );
                        }
                        let row = div()
                            .w_full()
                            .relative()
                            .pt(px(top_pad))
                            .pb(px(if is_last && !show_footnotes {
                                space::S4
                            } else {
                                0.0
                            }))
                            .pl(px(pad_x + place.indent))
                            .pr(px(pad_x))
                            .children(decor)
                            .child(content_el);
                        if is_last && (show_footnotes || target_path.is_some()) {
                            let mut tail = div().w_full().flex().flex_col().child(row);
                            if show_footnotes {
                                tail = tail.child(
                                    div()
                                        .w_full()
                                        .px(px(pad_x))
                                        .pb(px(space::S4))
                                        .child(render_footnotes_section(&host, inner_w, &p_style, None, window)),
                                );
                            }
                            if target_path.is_some() {
                                tail = tail.child(div().h(px((body_h + space::S6).max(space::S4))));
                            }
                            return tail.into_any_element();
                        }
                        row.into_any_element()
                    })
                    .size_full(),
                )
                // Laid out by now, not painted yet: the rows about to be painted
                // are recorded beside the others where the list has them.
                .child(canvas(
                    move |_, _, cx| {
                        if let Some(ent) = peek_flats.upgrade()
                            && let Some(loaded) = &ent.read(cx).loaded
                        {
                            loaded.sync_flats();
                        }
                    },
                    |_, _, _, _| {},
                ).absolute().size_0())
                .child(crate::motion::fold_input_guard_element(peek.clone(), Self::finish_fold_motions))
                .child(
                    crate::smooth_scroll::wheel_for_list(
                        "link-preview-smooth",
                        preview_list.clone(),
                        Some(on_scroll_preview),
                    )
                    .for_content(self.generation),
                )
                .into_any_element();
            (Some(preview_list), raw_body)
        } else {
            self.body_bounds.set(None);
            crate::motion::clear_preview_hover_overlay(peek.entity_id());
            (None, div().flex_1().into_any_element())
        };
        Some((left, top, card_w, card_h, preview_size, hover_list, raw_body))
    }

    pub(super) fn render_card_panel(
        &self,
        peek: &Entity<Self>,
        left: f32,
        top: f32,
        card_w: f32,
        card_h: f32,
        preview_size: u16,
        body_el: AnyElement,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let theme = crate::theme::current();
        let p = crate::theme::palette_for(theme);
        let peek_weak = peek.downgrade();

        let card_focus = self.card_focus.clone();
        let card_focused = card_focus.is_focused(window);
        self.card_focused_flag.set(card_focused);
        let bounds_cell = self.card_bounds.clone();
        let outer_bounds_cell = self.outer_bounds.clone();
        let body_bounds_cell = self.body_bounds.clone();
        let peek_drag = peek_weak.clone();
        let font = ui_font(cx);
        let ui = crate::shell_style::ui_scale();
        let md = ui.md;
        let sm = ui.sm;
        let xs = ui.xs;
        let pre_peek = peek.downgrade();
        let post_peek = peek.downgrade();
        let pinned = self.pinned;
        let source_deleted = self.source_deleted;
        let chrome_bg = if pinned { p.panel } else { p.paper };
        let header_cursor = if self.is_drag_active() {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        };
        let show_path = !self.path_label.is_empty() && card_w >= layout::PEEK_WIN_HIDE_PATH_W;
        let show_hint = !pinned || card_w >= layout::PEEK_WIN_HIDE_HINT_W;
        let show_back = self.can_go_back();

        let mut panel = elevation::apply_depth(
            div()
                .id("link-preview")
                .occlude()
                .relative()
                .w(px(card_w))
                .h(px(card_h))
                .flex()
                .flex_col()
                .rounded(px(radius::MD))
                .bg(p.paper)
                .text_color(p.ink)
                .font(font.clone())
                .overflow_hidden(),
            elevation::Elevation::L2,
            theme,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("link-preview"))
            }
            #[cfg(not(feature = "shot"))]
            d
        })
        .child({
            let (zoom_peek, menu_peek) = (peek_weak.clone(), peek_weak.clone());
            let card_view = self.card_view_id();
            canvas(
                move |bounds, window, cx| {
                    if let Some(pk) = pre_peek.upgrade() {
                        pk.read(cx).begin_paint_frame(window, cx);
                    }
                    window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal)
                },
                move |_, hit, window, _| {
                    let zoom_peek = zoom_peek.clone();
                    crate::smooth_scroll::on_ctrl_wheel_zoom(window, hit, move |step, _, cx| {
                        let _ = zoom_peek.update(cx, |pk, cx| pk.step_preview_size(step, cx));
                    });
                    // Up and down as well as a wide table or code block sideways.
                    let menu_peek = menu_peek.clone();
                    window.on_mouse_event(move |_: &gpui::ScrollEvent, phase, window, cx| {
                        if crate::smooth_scroll::is_capture(phase) {
                            let menu_peek = menu_peek.clone();
                            crate::smooth_scroll::after_own_move(card_view, window, cx, move |_, cx| {
                                let _ = menu_peek.update(cx, |pk, cx| pk.close_ctx_menu(cx));
                            });
                        }
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        })
        .child(
            div()
                .id("preview-header")
                .flex_none()
                .h(px(ui.card_header_h))
                .pl(px(space::S3))
                .pr(px(space::S2))
                .bg(chrome_bg)
                .border_b_1()
                .border_color(p.line)
                .cursor(header_cursor)
                .on_mouse_down(
                    MouseButton::Left,
                    peek_listener(&peek_weak, |pk, ev: &gpui::MouseDownEvent, w, cx| {
                        cx.stop_propagation();
                        pk.start_header_drag(ev.position, ev.click_count, w, cx);
                    }),
                )
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space::S1))
                .when(show_back, |d| {
                    let back_btn = icons::compact_icon_box("preview-back", Icon::ChevronLeft, p.muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover).text_color(p.ink))
                        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t(
                            "返回上一篇预览 (Alt+←)",
                        )))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(peek_listener(&peek_weak, |pk, _, _, cx| {
                            pk.go_history_back(cx);
                        }));
                    #[cfg(feature = "shot")]
                    let back_btn = wrap_header_btn(
                        back_btn.into_any_element(),
                        "preview-back",
                        self.header_buttons.clone(),
                    );
                    d.child(back_btn)
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_baseline()
                        .gap(px(space::S2))
                        .child(
                            div()
                                .flex_initial()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(md.size))
                                .line_height(px(md.line_height))
                                .font_weight(md.weight_strong)
                                .text_color(p.ink)
                                .child(self.title.clone()),
                        )
                        .when(show_path, |d| {
                            d.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(xs.size))
                                    .line_height(px(xs.line_height))
                                    .text_color(p.muted)
                                    .child(self.path_label.clone()),
                            )
                        }),
                )
                .when(!pinned, |d| {
                    d.when_some(self.step.as_ref(), |d, step| {
                        let prev_disabled = step.index == 0;
                        let next_disabled = step.index + 1 >= step.total;
                        let prev_btn = icons::compact_icon_box(
                            "preview-prev",
                            Icon::ChevronUp,
                            if prev_disabled { p.muted.opacity(0.45) } else { p.muted },
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when(!prev_disabled, |b| {
                            b.cursor_pointer()
                                .hover(move |s| s.bg(p.hover).text_color(p.ink))
                                .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("上一条")))
                                .on_click(peek_listener(&peek_weak, |pk, _, window, cx| {
                                    pk.step_item(-1, window, cx);
                                }))
                        });
                        let next_btn = icons::compact_icon_box(
                            "preview-next",
                            Icon::ChevronDown,
                            if next_disabled { p.muted.opacity(0.45) } else { p.muted },
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when(!next_disabled, |b| {
                            b.cursor_pointer()
                                .hover(move |s| s.bg(p.hover).text_color(p.ink))
                                .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("下一条")))
                                .on_click(peek_listener(&peek_weak, |pk, _, window, cx| {
                                    pk.step_item(1, window, cx);
                                }))
                        });
                        #[cfg(feature = "shot")]
                        let (prev_btn, next_btn) = (
                            wrap_header_btn(prev_btn.into_any_element(), "preview-prev", self.header_buttons.clone()),
                            wrap_header_btn(next_btn.into_any_element(), "preview-next", self.header_buttons.clone()),
                        );
                        d.child(prev_btn)
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(space::INSET_HAIR))
                                    .text_size(px(xs.size))
                                    .line_height(px(xs.line_height))
                                    .font_features(tabular_nums())
                                    .text_color(p.muted)
                                    .child(format!("{}/{}", step.index + 1, step.total)),
                            )
                            .child(next_btn)
                    })
                })
                .child({
                    let pin_btn = icons::standard_icon_box(
                        "preview-pin",
                        Icon::Pin,
                        if pinned { p.accent } else { p.muted },
                    )
                    .when(pinned, |b| b.bg(p.accent_soft))
                    .cursor_pointer()
                    .hover(move |s| {
                        s.bg(if pinned { p.accent_soft } else { p.hover })
                            .text_color(if pinned { p.accent } else { p.ink })
                    })
                    .tooltip(crate::tooltip::Tooltip::text(if pinned {
                        marklore_core::i18n::t("取消固定")
                    } else {
                        marklore_core::i18n::t("固定预览")
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(peek_listener(&peek_weak, |pk, _, window, cx| {
                        pk.toggle_pin(Some(window), cx);
                    }));
                    #[cfg(feature = "shot")]
                    let pin_btn = wrap_header_btn(pin_btn.into_any_element(), "preview-pin", self.header_buttons.clone());
                    pin_btn
                })
                .child({
                    let open_btn = icons::standard_icon_box(
                        "preview-open",
                        Icon::ExternalLink,
                        if source_deleted { p.muted.opacity(0.45) } else { p.muted },
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(source_deleted, |b| b.cursor(CursorStyle::Arrow))
                    .when(!source_deleted, |b| {
                        b.cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.ink))
                            .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("打开 ↗")))
                            .map(|b| {
                                on_open_click(b, peek_listener(&peek_weak, |pk, ev, window, cx| {
                                    pk.open_current(OpenDisposition::of_click(ev), window, cx);
                                }))
                            })
                    });
                    #[cfg(feature = "shot")]
                    let open_btn = wrap_header_btn(open_btn.into_any_element(), "preview-open", self.header_buttons.clone());
                    open_btn
                })
                .child({
                    let close_btn = icons::standard_icon_box("preview-close", Icon::Close, p.muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover).text_color(p.ink))
                        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("关闭链接预览")))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(peek_listener(&peek_weak, |pk, _, window, cx| {
                            pk.dismiss(true, Some(window), cx);
                        }));
                    #[cfg(feature = "shot")]
                    let close_btn = wrap_header_btn(close_btn.into_any_element(), "preview-close", self.header_buttons.clone());
                    close_btn
                }),
        );

        if source_deleted {
            panel = panel.child(
                div()
                    .id("preview-deleted-strip")
                    .flex_none()
                    .px(px(space::S3))
                    .py(px(space::S1))
                    .bg(p.danger_soft)
                    .border_b_1()
                    .border_color(p.line)
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(p.danger)
                    .child(marklore_core::i18n::t("原笔记已删除或移动")),
            );
        } else if !self.status.is_empty() {
            panel = panel.child(
                div()
                    .flex_none()
                    .px(px(space::S3))
                    .py(px(space::S1))
                    .border_b_1()
                    .border_color(p.line.opacity(0.55))
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(p.muted)
                    .child(self.status.clone()),
            );
        }

        let fade_top = linear_gradient(
            180.0,
            linear_color_stop(p.reading_paper, 0.0),
            linear_color_stop(p.reading_paper.opacity(0.0), 1.0),
        );
        let fade_bottom = linear_gradient(
            180.0,
            linear_color_stop(p.reading_paper.opacity(0.0), 0.0),
            linear_color_stop(p.reading_paper, 1.0),
        );

        panel = panel
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .bg(p.reading_paper)
                    .relative()
                    .overflow_hidden()
                    .key_context("LinkPreview")
                    .track_focus(&card_focus)
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewClose, w, cx| {
                        pk.handle_escape(w, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewTogglePin, w, cx| {
                        pk.toggle_pin(Some(w), cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewOpenNote, w, cx| {
                        pk.open_current(OpenDisposition::Default, w, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewOpenNewTab, w, cx| {
                        pk.open_current(OpenDisposition::NewTab, w, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewBack, _, cx| {
                        pk.go_history_back(cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewForward, _, cx| {
                        pk.go_history_forward(cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewInsertLink, w, cx| {
                        pk.insert_link_to_active(w, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewZoomIn, _, cx| {
                        pk.step_preview_size(1, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewZoomOut, _, cx| {
                        pk.step_preview_size(-1, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewZoomReset, _, cx| {
                        pk.step_preview_size(0, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewResetWindow, w, cx| {
                        pk.reset_pinned_rect(w, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewMoveLeft, w, cx| {
                        pk.nudge_pinned(-layout::PEEK_WIN_NUDGE_PX, 0.0, w, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewMoveRight, w, cx| {
                        pk.nudge_pinned(layout::PEEK_WIN_NUDGE_PX, 0.0, w, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewMoveUp, w, cx| {
                        pk.nudge_pinned(0.0, -layout::PEEK_WIN_NUDGE_PX, w, cx);
                    }))
                    .on_action(peek_listener(&peek_weak, |pk, _: &PreviewMoveDown, w, cx| {
                        pk.nudge_pinned(0.0, layout::PEEK_WIN_NUDGE_PX, w, cx);
                    }))
                    .on_action(peek_entity_listener(&peek_weak, |ent, _: &PreviewCopy, _, cx| {
                        let _ = NotePeek::copy_selection(ent, cx);
                    }))
                    .on_action(peek_entity_listener(&peek_weak, |ent, _: &PreviewSelectAll, _, cx| {
                        NotePeek::select_all(ent, cx);
                    }))
                    .on_action(peek_entity_listener(&peek_weak, |ent, _: &PreviewScrollUp, _, cx| {
                        NotePeek::scroll_card(ent, PreviewScrollDir::Up, cx);
                    }))
                    .on_action(peek_entity_listener(&peek_weak, |ent, _: &PreviewScrollDown, _, cx| {
                        NotePeek::scroll_card(ent, PreviewScrollDir::Down, cx);
                    }))
                    .on_action(peek_entity_listener(&peek_weak, |ent, _: &PreviewPageUp, _, cx| {
                        NotePeek::scroll_card(ent, PreviewScrollDir::PageUp, cx);
                    }))
                    .on_action(peek_entity_listener(&peek_weak, |ent, _: &PreviewPageDown, _, cx| {
                        NotePeek::scroll_card(ent, PreviewScrollDir::PageDown, cx);
                    }))
                    .on_action(peek_entity_listener(&peek_weak, |ent, _: &PreviewScrollHome, _, cx| {
                        NotePeek::scroll_card(ent, PreviewScrollDir::Home, cx);
                    }))
                    .on_action(peek_entity_listener(&peek_weak, |ent, _: &PreviewScrollEnd, _, cx| {
                        NotePeek::scroll_card(ent, PreviewScrollDir::End, cx);
                    }))
                    .on_mouse_down(MouseButton::Right, peek_listener(&peek_weak, |pk, ev: &gpui::MouseDownEvent, w, cx| {
                        cx.stop_propagation();
                        pk.card_focused_flag.set(true);
                        let fh = pk.card_focus.clone();
                        w.focus(&fh, cx);
                        pk.open_ctx_menu(ev.position, cx);
                    }))
                    .on_mouse_down(MouseButton::Left, peek_entity_listener(&peek_weak, |ent, ev: &gpui::MouseDownEvent, w, cx| {
                        if ent.read(cx).has_ctx_menu() {
                            ent.update(cx, |pk, cx| pk.close_ctx_menu(cx));
                        }
                        let (card_focus, notify_id) = {
                            let pk = ent.read(cx);
                            let card_focus = pk.card_focus.clone();
                            pk.card_focused_flag.set(true);
                            let notify_id = if let Some(loaded) = &pk.loaded {
                                loaded.user_scrolled.set(true);
                                loaded.align_pending.set(false);
                                loaded.drag_frames.set(0);
                                loaded.drag_pos.set(ev.position);
                                if let Some((path, at, link)) = loaded.text_at(ev.position) {
                                    if ev.click_count >= 3 {
                                        let len = loaded.doc.flat(&path).map_or(0, |f| f.text.len());
                                        *loaded.selection.borrow_mut() = Some(interact::PreviewSelection {
                                            anchor: interact::PreviewPoint { path: path.clone(), at: 0 },
                                            head: interact::PreviewPoint { path, at: len },
                                            dragging: false,
                                        });
                                        *loaded.pending_link_click.borrow_mut() = None;
                                    } else if ev.click_count == 2 {
                                        let r = loaded.doc.flat(&path).map_or(at..at, |f| crate::words::word_at(&f.text, at));
                                        *loaded.selection.borrow_mut() = Some(interact::PreviewSelection {
                                            anchor: interact::PreviewPoint { path: path.clone(), at: r.start },
                                            head: interact::PreviewPoint { path, at: r.end },
                                            dragging: false,
                                        });
                                        *loaded.pending_link_click.borrow_mut() = None;
                                    } else if ev.modifiers.shift {
                                        let mut sel = loaded.selection.borrow_mut();
                                        let pt = interact::PreviewPoint { path, at };
                                        match sel.as_mut() {
                                            Some(s) => {
                                                s.head = pt;
                                                s.dragging = true;
                                            }
                                            None => {
                                                *sel = Some(interact::PreviewSelection { anchor: pt.clone(), head: pt, dragging: true });
                                            }
                                        }
                                        *loaded.pending_link_click.borrow_mut() = None;
                                    } else {
                                        let pt = interact::PreviewPoint { path, at };
                                        *loaded.selection.borrow_mut() = Some(interact::PreviewSelection {
                                            anchor: pt.clone(),
                                            head: pt,
                                            dragging: true,
                                        });
                                        *loaded.pending_link_click.borrow_mut() = link.map(|dest| (dest, ev.position));
                                    }
                                } else {
                                    *loaded.selection.borrow_mut() = None;
                                    *loaded.pending_link_click.borrow_mut() = None;
                                }
                                Some(pk.card_view_id())
                            } else {
                                None
                            };
                            (card_focus, notify_id)
                        };
                        if let Some(id) = notify_id {
                            cx.notify(id);
                        }
                        w.focus(&card_focus, cx);
                    }))
                    .on_mouse_move(peek_entity_listener(&peek_weak, |ent, ev: &MouseMoveEvent, window, cx| {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            return;
                        }
                        let pk = ent.read(cx);
                        let Some(loaded) = &pk.loaded else { return };
                        let dragging = loaded.selection.borrow().as_ref().is_some_and(|s| s.dragging);
                        if !dragging {
                            return;
                        }
                        let moved = loaded.pending_link_click.borrow().as_ref().is_some_and(|(_, p)| {
                            let dx = f32::from(ev.position.x - p.x);
                            let dy = f32::from(ev.position.y - p.y);
                            dx.hypot(dy) > motion::LINK_PREVIEW_REST_SLOP_PX
                        });
                        if moved {
                            *loaded.pending_link_click.borrow_mut() = None;
                        }
                        loaded.drag_pos.set(ev.position);
                        start_drag_follow(ent.downgrade(), loaded, window);
                    }))
                    // The drag itself has ended by now (`watch_drag_release`).
                    .on_mouse_up(MouseButton::Left, peek_listener(&peek_weak, |pk, ev: &gpui::MouseUpEvent, w, cx| {
                        let click = pk.loaded.as_ref().and_then(|loaded| {
                            let is_empty = loaded.selection.borrow().as_ref().is_none_or(interact::PreviewSelection::is_empty);
                            loaded.released_link(ev.position).filter(|_| is_empty)
                        });
                        if let Some((note_path, dest)) = click {
                            pk.open_link_dest(note_path, &dest, OpenDisposition::of(&ev.modifiers), w, cx);
                        }
                    }))
                    .on_mouse_down(MouseButton::Middle, peek_entity_listener(&peek_weak, |ent, ev: &gpui::MouseDownEvent, _, cx| {
                        if let Some(loaded) = &ent.read(cx).loaded {
                            let link = loaded.text_at(ev.position).and_then(|(_, _, link)| link);
                            *loaded.pending_link_click.borrow_mut() = link.map(|dest| (dest, ev.position));
                        }
                    }))
                    .on_mouse_up(MouseButton::Middle, peek_listener(&peek_weak, |pk, ev: &gpui::MouseUpEvent, w, cx| {
                        if let Some((note_path, dest)) = pk.loaded.as_ref().and_then(|loaded| loaded.released_link(ev.position)) {
                            pk.open_link_dest(note_path, &dest, OpenDisposition::NewTab, w, cx);
                        }
                    }))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .child(
                                canvas(
                                    move |bounds, _, _| {
                                        body_bounds_cell.set(Some(bounds));
                                    },
                                    move |_, _, window, _| watch_drag_release(peek_drag, window),
                                )
                                .size_full(),
                            ),
                    )
                    .child(body_el)
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .top_0()
                            .h(px(space::S2))
                            .bg(fade_top),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(px(space::S2))
                            .bg(fade_bottom),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(ui.peek_footer_h))
                    .pl(px(space::S3))
                    .pr(px(space::S2))
                    .bg(chrome_bg)
                    .border_t_1()
                    .border_color(p.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .text_color(p.muted)
                    .child(if show_hint {
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(if !pinned {
                                marklore_core::i18n::t("F2 进入 · Esc 关闭")
                            } else if card_focused {
                                marklore_core::i18n::t("F2 返回 · Esc 关闭")
                            } else {
                                marklore_core::i18n::t("F2 进入 · 拖动标题栏移动")
                            })
                    } else {
                        div().flex_1().min_w_0()
                    })
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::INSET_HAIR))
                            .child(preview_zoom_btn(
                                "preview-zoom-out",
                                PreviewSizeBtnFace::Icon(Icon::Minus),
                                -1,
                                preview_size <= crate::settings::PREVIEW_SIZE_MIN,
                                false,
                                marklore_core::i18n::t(ZOOM_OUT_TIP),
                                ui,
                                p,
                                #[cfg(feature = "shot")]
                                self.zoom_buttons.clone(),
                                &peek_weak,
                            ))
                            .child(preview_zoom_btn(
                                "preview-zoom-reset",
                                PreviewSizeBtnFace::Text(format!("{preview_size} px")),
                                0,
                                false,
                                true,
                                super::zoom_reset_tip(),
                                ui,
                                p,
                                #[cfg(feature = "shot")]
                                self.zoom_buttons.clone(),
                                &peek_weak,
                            ))
                            .child(preview_zoom_btn(
                                "preview-zoom-in",
                                PreviewSizeBtnFace::Icon(Icon::Plus),
                                1,
                                preview_size >= crate::settings::PREVIEW_SIZE_MAX,
                                false,
                                marklore_core::i18n::t(ZOOM_IN_TIP),
                                ui,
                                p,
                                #[cfg(feature = "shot")]
                                self.zoom_buttons.clone(),
                                &peek_weak,
                            ))
                            .when(pinned, |d| {
                                d.child(
                                    div()
                                        .id("preview-resize-cue")
                                        .flex_none()
                                        .ml(px(space::S1))
                                        .size(px(layout::PEEK_WIN_RESIZE_CUE))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor(CursorStyle::ResizeUpLeftDownRight)
                                        .text_color(p.muted.opacity(0.6))
                                        .hover(move |s| s.text_color(p.ink))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            peek_listener(&peek_weak, |pk, ev: &gpui::MouseDownEvent, w, cx| {
                                                cx.stop_propagation();
                                                pk.start_resize_drag(ResizeEdge::Se, ev.position, w, cx);
                                            }),
                                        )
                                        .child(icons::icon(
                                            Icon::ResizeCorner,
                                            layout::PEEK_WIN_RESIZE_CUE,
                                            p.muted.opacity(0.6),
                                        )),
                                )
                            }),
                    ),
            )
            // A large surface shows keyboard focus as a line under its title bar.
            .when(card_focused && crate::shell_style::focus::visible(window), |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(ui.card_header_h))
                        .child(crate::shell_style::focus::ring(0.0, crate::shell_style::focus::Kind::Line)),
                )
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        bounds_cell.set(Some(bounds));
                        if let Some(pk) = post_peek.upgrade() {
                            NotePeek::finish_paint_frame_entity(&pk, cx);
                            let move_pk = pk.downgrade();
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                                let Some(pk) = move_pk.upgrade().filter(|_| phase == gpui::DispatchPhase::Capture) else {
                                    return;
                                };
                                if pk.read(cx).is_dragging() {
                                    let left_down = ev.pressed_button == Some(MouseButton::Left);
                                    pk.update(cx, |p, cx| {
                                        p.update_drag(ev.position, left_down, ev.modifiers.alt, window, cx);
                                    });
                                } else if pk.read(cx).is_contents_active() {
                                    let ctrl = crate::keys::primary_or_ctrl(&ev.modifiers)
                                        && super::list_peek::contents_allows_peek(&pk, window, ev.position, cx);
                                    pk.update(cx, |p, cx| p.on_contents_pointer_move(ev, ctrl, window, cx));
                                }
                            });
                            let up_pk = pk.downgrade();
                            window.on_mouse_event(move |ev: &gpui::MouseUpEvent, phase, _, cx| {
                                if phase == gpui::DispatchPhase::Capture
                                    && ev.button == MouseButton::Left
                                    && let Some(pk) = up_pk.upgrade()
                                    && pk.read(cx).is_dragging()
                                {
                                    pk.update(cx, |p, cx| {
                                        p.finish_drag(cx);
                                    });
                                }
                            });
                        }
                    },
                )
                .absolute()
                .size_full(),
            );

        let priority = self.card_priority();
        let card_el = if pinned {
            let pad = layout::PEEK_WIN_OUTER_PAD;
            let edge_t = layout::PEEK_WIN_EDGE_HIT;
            let corner = layout::PEEK_WIN_CORNER_HIT;
            let wrap_w = card_w + pad * 2.0;
            let wrap_h = card_h + pad * 2.0;
            let horiz_w = (wrap_w - corner * 2.0).max(0.0);
            let vert_h = (wrap_h - corner * 2.0).max(0.0);
            let make_handle = |id: &'static str, edge: ResizeEdge, cursor: CursorStyle| {
                div()
                    .id(id)
                    .occlude()
                    .absolute()
                    .cursor(cursor)
                    .on_mouse_down(
                        MouseButton::Left,
                        peek_listener(&peek_weak, move |pk, ev: &gpui::MouseDownEvent, w, cx| {
                            cx.stop_propagation();
                            pk.start_resize_drag(edge, ev.position, w, cx);
                        }),
                    )
            };
            let wrapper = div()
                .relative()
                .w(px(wrap_w))
                .h(px(wrap_h))
                .p(px(pad))
                .child(panel)
                // 4 edges (8 px thick: 4 px outside + 4 px inside)
                .child(
                    make_handle("preview-resize-n", ResizeEdge::N, CursorStyle::ResizeUpDown)
                        .top_0()
                        .left(px(corner))
                        .w(px(horiz_w))
                        .h(px(edge_t)),
                )
                .child(
                    make_handle("preview-resize-s", ResizeEdge::S, CursorStyle::ResizeUpDown)
                        .bottom_0()
                        .left(px(corner))
                        .w(px(horiz_w))
                        .h(px(edge_t)),
                )
                .child(
                    make_handle("preview-resize-w", ResizeEdge::W, CursorStyle::ResizeLeftRight)
                        .left_0()
                        .top(px(corner))
                        .w(px(edge_t))
                        .h(px(vert_h)),
                )
                .child(
                    make_handle("preview-resize-e", ResizeEdge::E, CursorStyle::ResizeLeftRight)
                        .right_0()
                        .top(px(corner))
                        .w(px(edge_t))
                        .h(px(vert_h)),
                )
                // 4 corners (16x16 px, mounted after edges for priority)
                .child(
                    make_handle("preview-resize-nw", ResizeEdge::Nw, CursorStyle::ResizeUpLeftDownRight)
                        .top_0()
                        .left_0()
                        .size(px(corner)),
                )
                .child(
                    make_handle("preview-resize-ne", ResizeEdge::Ne, CursorStyle::ResizeUpRightDownLeft)
                        .top_0()
                        .right_0()
                        .size(px(corner)),
                )
                .child(
                    make_handle("preview-resize-sw", ResizeEdge::Sw, CursorStyle::ResizeUpRightDownLeft)
                        .bottom_0()
                        .left_0()
                        .size(px(corner)),
                )
                .child(
                    make_handle("preview-resize-se", ResizeEdge::Se, CursorStyle::ResizeUpLeftDownRight)
                        .bottom_0()
                        .right_0()
                        .size(px(corner)),
                )
                .child(record_bounds(outer_bounds_cell, None));
            mount_with_margin(point(px(left - pad), px(top - pad)), layout::PEEK_WIN_DOCK_GAP, priority, wrapper)
        } else {
            outer_bounds_cell.set(None);
            // Every preview card (body link, tree, backlinks, search) fades in.
            let (origin, fade_id) = (point(px(left), px(top)), ("peek-card-in", self.shown_seq as usize));
            mount_fading_in_window(origin, layout::PEEK_WIN_MARGIN, priority, fade_id, motion::LINK_PREVIEW_CARD_IN, panel, cx)
        };

        if let Some(menu) = &self.ctx_menu {
            let menu_el = self.render_ctx_menu(peek, menu, priority + 1, window, cx);
            return div().child(card_el).child(menu_el).into_any_element();
        }
        card_el
    }

    fn render_ctx_menu(
        &self,
        peek: &Entity<Self>,
        menu: &PeekCtxMenu,
        priority: usize,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let peek_weak = peek.downgrade();
        let has_sel = self.has_non_empty_selection();
        let can_insert = self.can_insert_link_now(cx);

        let items: [(&'static str, &'static str, &'static str, bool); 3] = [
            ("peek-ctx-copy", marklore_core::i18n::t("复制"), "Ctrl+C", !has_sel),
            ("peek-ctx-quote", marklore_core::i18n::t("以引用复制"), "", !has_sel),
            (
                "peek-ctx-insert-link",
                marklore_core::i18n::t("插入链接到当前笔记"),
                "Ctrl+Shift+L",
                !can_insert,
            ),
        ];

        let menu_w = if marklore_core::i18n::is_en() { 260.0 } else { 220.0 };
        let menu_h = crate::ctxmenu::PAD * 2.0 + items.len() as f32 * crate::ctxmenu::row_h();
        let origin = crate::ctxmenu::place_menu(
            menu.pos,
            size(px(menu_w), px(menu_h)),
            window.viewport_size(),
        );
        let mut panel = crate::ctxmenu::menu_panel("preview-ctx-menu", cx).w(px(menu_w));

        for (ix, (id, label, shortcut, disabled)) in items.into_iter().enumerate() {
            let is_sel = !disabled && menu.selected == Some(ix);
            let show_kb_ring = is_sel && window.last_input_was_keyboard();
            let hover_pk = peek_weak.clone();
            let click_pk = peek_weak.clone();
            let row = crate::ctxmenu::MenuRow::new(id, label)
                .shortcut(shortcut)
                .selected(is_sel, show_kb_ring)
                .disabled(disabled)
                .on_hover(move |_, cx| {
                    let _ = hover_pk.update(cx, |pk, cx| {
                        if let Some(m) = &mut pk.ctx_menu
                            && m.selected != Some(ix)
                        {
                            m.selected = Some(ix);
                            pk.notify_card_view(cx);
                        }
                    });
                })
                .on_click(move |w, cx| {
                    if let Some(ent) = click_pk.upgrade() {
                        match ix {
                            0 => {
                                let _ = NotePeek::copy_selection(&ent, cx);
                                ent.update(cx, |pk, cx| pk.close_ctx_menu(cx));
                            }
                            1 => {
                                let _ = ent.update(cx, |pk, cx| pk.copy_as_quote(cx));
                            }
                            2 => {
                                let _ = ent.update(cx, |pk, cx| pk.insert_link_to_active(w, cx));
                            }
                            _ => {}
                        }
                    }
                });
            panel = panel.child(row.render());
        }

        panel = panel.child(record_bounds(menu.bounds.clone(), None));
        mount_in_window(origin, priority, panel)
    }
}

#[cfg(feature = "shot")]
fn wrap_header_btn(
    el: AnyElement,
    id: &'static str,
    map: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .child(el)
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    map.borrow_mut().insert(id, bounds);
                },
            )
            .absolute()
            .inset_0(),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "shot")]
    use super::*;

    #[cfg(feature = "shot")]
    struct Host(Entity<super::super::NotePeekCardView>, Option<gpui::FocusHandle>);

    #[cfg(feature = "shot")]
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
                .when_some(self.1.as_ref(), |d, focus| d.track_focus(focus))
                .child(self.0.clone())
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn peek_ctx_menu_paints_and_hovers_enabled_rows() {
        use std::path::PathBuf;

        let inserted = Rc::new(RefCell::new(None::<(String, String)>));
        let inserted_cb = inserted.clone();
        let mut cx = gpui::TestAppContext::single();
        let peek_cell = Rc::new(RefCell::new(None::<Entity<NotePeek>>));
        let peek_cell_init = peek_cell.clone();

        let (_host, vcx) = cx.add_window_view(move |_, cx| {
            let font = gpui::font("sans");
            let style = crate::textblock::TextStyle {
                font: font.clone(),
                mono: font,
                size: px(16.0),
                color: gpui::Hsla::default(),
                muted: gpui::Hsla::default(),
                link: gpui::Hsla::default(),
                code_bg: gpui::Hsla::default(),
                caret: gpui::Hsla::default(),
                selection: gpui::Hsla::default(),
                line_height: 1.7,
                cjk: "".into(),
                dpr: 1.0,
                page_scale: 1.0,
            };
            let host = super::super::NotePeekHost {
                on_open_tab_doc: Rc::new(|_, _, _| None),
                on_open_note: Rc::new(|_, _, _, _, _| {}),
                on_open_link: Rc::new(|_, _, _, _, _| {}),
                on_open_diagram: Rc::new(|_, _, _| {}),
                on_toast: Rc::new(|_, _| {}),
                active_note_info: Rc::new(|_| (Some(PathBuf::from("Active.md")), true, false)),
                on_insert_link: Rc::new(move |href, title, _, _| {
                    *inserted_cb.borrow_mut() = Some((href, title));
                    true
                }),
                on_modal_opened: Rc::new(|_, _, _| {}),
                on_modal_closed: Rc::new(|_, _| {}),
                snap_guides: Rc::new(|_, _| Default::default()),
                settings_path: std::path::PathBuf::new(),
            };
            let peek = cx.new(|cx| {
                let mut pk = NotePeek::new(style, host, cx);
                pk.visible = true;
                pk.title = "Target.md".into();
                pk.path_label = "Target.md".into();
                pk.active_path = Some(PathBuf::from("Target.md"));
                pk.open_ctx_menu(point(px(140.0), px(160.0)), cx);
                pk
            });
            let card_view = peek.read(cx).card_view.clone();
            *peek_cell_init.borrow_mut() = Some(peek);
            Host(card_view, None)
        });
        vcx.run_until_parked();

        let peek = peek_cell.borrow().clone().expect("peek entity");
        let painted = vcx
            .update(|_, cx| peek.read(cx).ctx_menu_bounds())
            .expect("peek context menu painted");
        assert_eq!(painted.origin, point(px(140.0), px(160.0)));
        assert_eq!(
            painted.size,
            size(
                px(220.0),
                px(crate::ctxmenu::PAD * 2.0 + 3.0 * crate::ctxmenu::row_h()),
            )
        );

        // With no selection in peek body, rows 0 and 1 are disabled and row 2 is enabled.
        let row0 = point(
            painted.center().x,
            painted.top() + px(crate::ctxmenu::PAD + crate::ctxmenu::row_h() * 0.5),
        );
        vcx.simulate_mouse_move(row0, None, gpui::Modifiers::default());
        assert_eq!(
            vcx.update(|_, cx| peek.read(cx).ctx_menu.as_ref().unwrap().selected),
            None
        );

        let row2 = point(
            painted.center().x,
            painted.top() + px(crate::ctxmenu::PAD + crate::ctxmenu::row_h() * 2.5),
        );
        vcx.simulate_mouse_move(row2, None, gpui::Modifiers::default());
        assert_eq!(
            vcx.update(|_, cx| peek.read(cx).ctx_menu.as_ref().unwrap().selected),
            Some(2)
        );
        vcx.simulate_click(row2, gpui::Modifiers::default());
        assert!(vcx.update(|_, cx| !peek.read(cx).has_ctx_menu()));
        assert!(inserted.borrow().is_some());
    }

    /// Each frame of a wheel glide moves the card's text under a pointer that is
    /// held down and still: the selection's end is at the pointer in every one.
    #[cfg(feature = "shot")]
    #[test]
    fn wheel_during_a_drag_keeps_the_end_at_the_pointer() {
        use super::super::{NotePeekHost, PeekPlacement, PeekTrigger};
        use gpui::{MouseDownEvent, PlatformInput, ScrollEvent, TouchPhase};
        use std::{path::Path, sync::Arc};

        let mut text = String::from("See[^a].\n\n[^a]: first\n");
        for i in 0..200 {
            text.push_str(&format!("\n    paragraph number {i} here\n"));
        }
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| super::super::bind_keys(cx));
        let peek_cell = Rc::new(RefCell::new(None::<Entity<NotePeek>>));
        let peek_cell_init = peek_cell.clone();
        let (_host, vcx) = cx.add_window_view(move |_, cx| {
            let font = gpui::font("sans");
            let style = crate::textblock::TextStyle {
                font: font.clone(),
                mono: font,
                size: px(16.0),
                color: gpui::Hsla::default(),
                muted: gpui::Hsla::default(),
                link: gpui::Hsla::default(),
                code_bg: gpui::Hsla::default(),
                caret: gpui::Hsla::default(),
                selection: gpui::Hsla::default(),
                line_height: 1.7,
                cjk: "".into(),
                dpr: 1.0,
                page_scale: 1.0,
            };
            let host = NotePeekHost {
                on_open_tab_doc: Rc::new(|_, _, _| None),
                on_open_note: Rc::new(|_, _, _, _, _| {}),
                on_open_link: Rc::new(|_, _, _, _, _| {}),
                on_open_diagram: Rc::new(|_, _, _| {}),
                on_toast: Rc::new(|_, _| {}),
                active_note_info: Rc::new(|_| (None, true, false)),
                on_insert_link: Rc::new(|_, _, _, _| false),
                on_modal_opened: Rc::new(|_, _, _| {}),
                on_modal_closed: Rc::new(|_, _| {}),
                snap_guides: Rc::new(|_, _| Default::default()),
                settings_path: std::path::PathBuf::new(),
            };
            let peek = cx.new(|cx| {
                let mut pk = NotePeek::new(style, host, cx);
                let doc = marklore_core::Document::open(&text);
                let notes = marklore_core::footnotes::FootnoteIndex::build(&doc);
                let link = crate::links::HoveredLink {
                    path: TextPath::top(0),
                    range: 0..1,
                    dest: "#fn1".into(),
                    title: String::new(),
                    anchor_bounds: Bounds::default(),
                };
                let at = PeekPlacement::InlineRect(Bounds::new(point(px(300.0), px(20.0)), size(px(80.0), px(20.0))));
                let owner = cx.entity_id();
                pk.show_prose_link(
                    Path::new("Active.md"), None, &link, at, PeekTrigger::Explicit, owner, None, None,
                    Some((&notes, &Arc::new(Default::default()))), cx,
                );
                pk
            });
            let card_view = peek.read(cx).card_view.clone();
            *peek_cell_init.borrow_mut() = Some(peek);
            Host(card_view, None)
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, _| w.activate_window());
        vcx.run_until_parked();
        let peek = peek_cell.borrow().clone().expect("peek entity");

        // The selection's end, and the row it is in.
        let end = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let loaded = peek.read(cx).loaded.as_ref().expect("the footnote");
                let head = loaded.selection.borrow().as_ref().expect("a selection").head.clone();
                let flats = loaded.painted_flats.borrow();
                let row = flats.rows.iter().find(|(p, ..)| *p == head.path).expect("the end's row is painted").1;
                (head.path, row)
            })
        };
        let near = |row: Bounds<Pixels>, y: Pixels| row.top() - px(30.0) < y && y < row.bottom() + px(30.0);
        let send = |ev: PlatformInput, vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| { w.dispatch_event(ev, cx); });
            vcx.run_until_parked();
        };
        let frame = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| { w.simulate_next_frame(cx); });
            vcx.run_until_parked();
        };
        let top = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| peek.read(cx).loaded.as_ref().unwrap().list.logical_scroll_top())
        };
        let (down, held) = vcx.update(|_, cx| {
            let flats = peek.read(cx).loaded.as_ref().expect("the footnote").painted_flats.borrow();
            let place = |ix: usize| flats.rows[ix].1.origin + point(px(20.0), px(10.0));
            (place(1), place(4))
        });
        send(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left, position: down, modifiers: gpui::Modifiers::default(),
            click_count: 1, first_mouse: false,
        }), vcx);
        send(PlatformInput::MouseMove(MouseMoveEvent {
            position: held, pressed_button: Some(MouseButton::Left), modifiers: gpui::Modifiers::default(),
        }), vcx);
        frame(vcx);
        let (before, row) = end(vcx);
        assert!(near(row, held.y), "the drag starts at the pointer");
        let wheel = |lines: f32| PlatformInput::Scroll(ScrollEvent {
            position: held, delta: gpui::ScrollDelta::Lines(point(0.0, lines)),
            modifiers: gpui::Modifiers::default(), touch_phase: TouchPhase::Moved, source: Default::default(),
        });
        let glide = |vcx: &mut gpui::VisualTestContext| {
            let (mut frames, mut was) = (0, top(vcx));
            loop {
                frame(vcx);
                let (_, row) = end(vcx);
                assert!(near(row, held.y), "frame {frames}: {row:?} is not at {held:?}");
                let now = top(vcx);
                if frames > 0 && now == was { break; }
                was = now;
                frames += 1;
                assert!(frames < 200, "the glide ends");
            }
            assert!(frames > 3, "the card glides");
        };
        send(wheel(-30.0), vcx);
        glide(vcx);
        let first = end(vcx).0.block;
        assert!(first > before.block + 5, "the end moved with the text");
        // Turned again in the very frame in which the first glide came to rest.
        send(wheel(-6.0), vcx);
        glide(vcx);
        let second = end(vcx).0.block;
        assert!(second > first, "the end moved again");

        // A drag begun while the card still glides follows it too.
        let press = |at: Point<Pixels>| PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left, position: at, modifiers: gpui::Modifiers::default(),
            click_count: 1, first_mouse: false,
        });
        let release = |at: Point<Pixels>| PlatformInput::MouseUp(gpui::MouseUpEvent {
            button: MouseButton::Left, position: at, modifiers: gpui::Modifiers::default(), click_count: 1,
        });
        send(release(held), vcx);
        send(wheel(-15.0), vcx);
        frame(vcx);
        frame(vcx);
        send(press(down), vcx);
        // Rows that only moved with the list are found where they are now. The
        // press may fall between two rows and take the nearer one.
        vcx.update(|_, cx| {
            let loaded = peek.read(cx).loaded.as_ref().expect("the footnote");
            let at = loaded.selection.borrow().as_ref().expect("a selection").anchor.path.block;
            let (y, h) = loaded.list.item_span_snapped_untracked(at, 1.0).expect("a row on screen");
            loaded.sync_flats();
            let flats = loaded.painted_flats.borrow();
            let rec = flats.rows.iter().find(|(p, ..)| p.block == at).expect("the row is recorded").1;
            assert!(
                y - px(1.0) <= rec.top() && rec.bottom() <= y + h + px(1.0),
                "row {at} is recorded at {rec:?}, the list has it at {y:?} + {h:?}"
            );
            assert!(near(rec, down.y), "row {at} at {rec:?} is not at {down:?}");
        });
        let drag_to_held = || PlatformInput::MouseMove(MouseMoveEvent {
            position: held, pressed_button: Some(MouseButton::Left), modifiers: gpui::Modifiers::default(),
        });
        send(drag_to_held(), vcx);
        glide(vcx);

        // Let go outside the card in the middle of a glide: the end stays.
        send(wheel(-15.0), vcx);
        frame(vcx);
        frame(vcx);
        let head = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let loaded = peek.read(cx).loaded.as_ref().expect("the footnote");
                loaded.selection.borrow().as_ref().map(|s| (s.dragging, s.head.path.clone(), s.head.at))
            })
        };
        send(release(point(px(990.0), px(690.0))), vcx);
        let left = head(vcx).expect("a selection");
        assert!(!left.0, "the drag is over");
        let was = top(vcx);
        for _ in 0..5 { frame(vcx); }
        assert_ne!(top(vcx), was, "the card glides on");
        send(wheel(10.0), vcx);
        for _ in 0..5 { frame(vcx); }
        assert_eq!(head(vcx), Some(left));

        // Pressed, moved and let go outside before a frame came.
        for _ in 0..200 { frame(vcx); }
        send(press(down), vcx);
        let pressed = head(vcx).expect("a press");
        send(drag_to_held(), vcx);
        assert_eq!(head(vcx).as_ref(), Some(&pressed), "a move waits for the frame");
        send(release(point(px(990.0), px(690.0))), vcx);
        let (_, row) = end(vcx);
        assert!(near(row, held.y) && row.top() > down.y, "{row:?} is not at {held:?}");
        assert!(!head(vcx).expect("a selection").0, "the drag is over");

        // The button came up unheard: the next move, outside the card, ends the drag, and
        // the move no frame has shown yet still counts. So it does when Esc ends it.
        let unheard = PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(990.0), px(690.0)), pressed_button: None, modifiers: gpui::Modifiers::default(),
        });
        for how in [Some(unheard), None] {
            let what = if how.is_some() { "a move without the button" } else { "Esc" };
            send(press(down), vcx);
            let pressed = head(vcx).expect("a press");
            assert!(pressed.0, "{what}: the drag has begun");
            send(drag_to_held(), vcx);
            assert_eq!(head(vcx).as_ref(), Some(&pressed), "{what}: the move waits for the frame");
            match how {
                Some(ev) => send(ev, vcx),
                None => {
                    vcx.simulate_keystrokes("escape");
                    vcx.run_until_parked();
                    assert!(peek.read_with(vcx, |pk, _| pk.visible), "first Esc ends drag without closing card");
                }
            }
            assert!(!head(vcx).expect("a selection").0, "{what}: the drag is over");
            let (_, row) = end(vcx);
            assert!(near(row, held.y) && row.top() > down.y, "{what}: {row:?} is not at {held:?}");
        }

        // What a fold hides is not found where it was.
        let block = end(vcx).0.block;
        let count = |pk: &NotePeek| {
            let flats = pk.loaded.as_ref().expect("the footnote").painted_flats.borrow();
            flats.rows.iter().filter(|(p, ..)| p.block == block).count()
        };
        vcx.update(|_, cx| peek.update(cx, |pk, cx| {
            assert_eq!(count(pk), 1);
            pk.toggle_details(&TextPath::top(block), false, cx);
            assert_eq!(count(pk), 0, "forgotten until it is painted again");
        }));
        frame(vcx);
        vcx.update(|_, cx| assert_eq!(count(peek.read(cx)), 1));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(!peek.read_with(vcx, |pk, _| pk.visible), "second Esc closes the card");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_transient_peek_card_window_mount_and_escape() {
        use super::super::{NotePeekHost, PeekPlacement};
        use std::path::PathBuf;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            super::super::bind_keys(cx);
        });
        let peek_cell = Rc::new(RefCell::new(None::<Entity<NotePeek>>));
        let peek_cell_init = peek_cell.clone();
        let return_cell = Rc::new(RefCell::new(None::<gpui::FocusHandle>));
        let return_cell_init = return_cell.clone();

        let (_host, vcx) = cx.add_window_view(move |window, cx| {
            let return_focus = cx.focus_handle();
            window.focus(&return_focus, cx);
            *return_cell_init.borrow_mut() = Some(return_focus.clone());

            let font = gpui::font("sans");
            let style = crate::textblock::TextStyle {
                font: font.clone(),
                mono: font,
                size: px(16.0),
                color: gpui::Hsla::default(),
                muted: gpui::Hsla::default(),
                link: gpui::Hsla::default(),
                code_bg: gpui::Hsla::default(),
                caret: gpui::Hsla::default(),
                selection: gpui::Hsla::default(),
                line_height: 1.7,
                cjk: "".into(),
                dpr: 1.0,
                page_scale: 1.0,
            };
            let host = NotePeekHost {
                on_open_tab_doc: Rc::new(|_, _, _| None),
                on_open_note: Rc::new(|_, _, _, _, _| {}),
                on_open_link: Rc::new(|_, _, _, _, _| {}),
                on_open_diagram: Rc::new(|_, _, _| {}),
                on_toast: Rc::new(|_, _| {}),
                active_note_info: Rc::new(|_| (Some(PathBuf::from("Active.md")), true, false)),
                on_insert_link: Rc::new(|_, _, _, _| false),
                on_modal_opened: Rc::new(|_, _, _| {}),
                on_modal_closed: Rc::new(|_, _| {}),
                snap_guides: Rc::new(|_, _| Default::default()),
                settings_path: std::path::PathBuf::new(),
            };
            let peek = cx.new(|cx| {
                let mut pk = NotePeek::new(style, host, cx);
                pk.visible = true;
                pk.title = "Target".into();
                pk.path_label = "Target.md".into();
                pk.active_path = Some(PathBuf::from("Target.md"));
                pk.return_focus = Some(return_focus.clone());
                pk.placement = PeekPlacement::InlineRect(Bounds::new(
                    point(px(900.0), px(460.0)),
                    size(px(80.0), px(20.0)),
                ));
                pk
            });
            let card_view = peek.read(cx).card_view.clone();
            *peek_cell_init.borrow_mut() = Some(peek);
            Host(card_view, Some(return_focus))
        });
        vcx.simulate_resize(size(px(1000.0), px(600.0)));
        vcx.run_until_parked();

        let peek = peek_cell.borrow().clone().expect("peek entity");
        let return_focus = return_cell.borrow().clone().expect("return focus");

        // Prose InlineRect near right and bottom edges: 12 px right clamp (1000-560-12=428) and flips above (460-440-8=12).
        // Transient mount leaves return_focus active and outer_bounds empty.
        let painted = vcx.update(|w, cx| {
            assert!(return_focus.is_focused(w));
            assert!(peek.read(cx).outer_bounds.get().is_none());
            peek.read(cx).card_bounds()
        }).expect("transient prose peek painted");
        assert_eq!(painted.origin, point(px(428.0), px(12.0)));
        assert_eq!(painted.size, size(px(560.0), px(440.0)));

        // Pane-side BesidePane placement in 1280x800 viewport lands 8 px right of left sidebar.
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.update(|_, cx| {
            peek.update(cx, |pk, cx| {
                pk.placement = PeekPlacement::BesidePane {
                    row_bounds: Bounds::new(point(px(12.0), px(180.0)), size(px(200.0), px(28.0))),
                    pane_bounds: Bounds::new(point(px(0.0), px(40.0)), size(px(224.0), px(740.0))),
                    prefer_right: true,
                };
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let pane_painted = vcx.update(|_, cx| peek.read(cx).card_bounds()).expect("pane peek painted");
        assert_eq!(pane_painted.origin, point(px(232.0), px(180.0)));
        assert_eq!(pane_painted.size, size(px(560.0), px(440.0)));

        // Entering card focus and pressing Escape closes the transient popup and restores return_focus.
        vcx.update(|w, cx| {
            peek.update(cx, |pk, cx| {
                assert!(pk.focus_card(w, cx));
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(!peek.read(cx).is_visible());
            assert!(return_focus.is_focused(w));
        });

        // Pinning uses the floating-window wrapper (outer_bounds populated).
        vcx.update(|w, cx| {
            peek.update(cx, |pk, cx| {
                pk.visible = true;
                assert!(pk.toggle_pin(Some(w), cx));
            });
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| peek.read(cx).outer_bounds.get().is_some()));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn double_click_in_hover_card_uses_word_at() {
        use super::super::{NotePeekHost, PeekPlacement, PeekTrigger};
        use gpui::{MouseDownEvent, PlatformInput};
        use std::{path::Path, sync::Arc};

        let cjk = "中文和公式混排";
        let text = format!("See[^a].\n\n[^a]: don't {cjk}\n");
        let mut cx = gpui::TestAppContext::single();
        let peek_cell = Rc::new(RefCell::new(None::<Entity<NotePeek>>));
        let peek_cell_init = peek_cell.clone();
        let (_host, vcx) = cx.add_window_view(move |_, cx| {
            let font = gpui::font("sans");
            let style = crate::textblock::TextStyle {
                font: font.clone(),
                mono: font,
                size: px(16.0),
                color: gpui::Hsla::default(),
                muted: gpui::Hsla::default(),
                link: gpui::Hsla::default(),
                code_bg: gpui::Hsla::default(),
                caret: gpui::Hsla::default(),
                selection: gpui::Hsla::default(),
                line_height: 1.7,
                cjk: "".into(),
                dpr: 1.0,
                page_scale: 1.0,
            };
            let host = NotePeekHost {
                on_open_tab_doc: Rc::new(|_, _, _| None),
                on_open_note: Rc::new(|_, _, _, _, _| {}),
                on_open_link: Rc::new(|_, _, _, _, _| {}),
                on_open_diagram: Rc::new(|_, _, _| {}),
                on_toast: Rc::new(|_, _| {}),
                active_note_info: Rc::new(|_| (None, true, false)),
                on_insert_link: Rc::new(|_, _, _, _| false),
                on_modal_opened: Rc::new(|_, _, _| {}),
                on_modal_closed: Rc::new(|_, _| {}),
                snap_guides: Rc::new(|_, _| Default::default()),
                settings_path: std::path::PathBuf::new(),
            };
            let peek = cx.new(|cx| {
                let mut pk = NotePeek::new(style, host, cx);
                let doc = marklore_core::Document::open(&text);
                let notes = marklore_core::footnotes::FootnoteIndex::build(&doc);
                let link = crate::links::HoveredLink {
                    path: TextPath::top(0),
                    range: 0..1,
                    dest: "#fn1".into(),
                    title: String::new(),
                    anchor_bounds: Bounds::default(),
                };
                let at = PeekPlacement::InlineRect(Bounds::new(point(px(300.0), px(20.0)), size(px(80.0), px(20.0))));
                let owner = cx.entity_id();
                pk.show_prose_link(
                    Path::new("Active.md"), None, &link, at, PeekTrigger::Explicit, owner, None, None,
                    Some((&notes, &Arc::new(Default::default()))), cx,
                );
                pk
            });
            let card_view = peek.read(cx).card_view.clone();
            *peek_cell_init.borrow_mut() = Some(peek);
            Host(card_view, None)
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.run_until_parked();
        let peek = peek_cell.borrow().clone().expect("peek entity");

        let (pos_dont, pos_cjk) = vcx.update(|_, cx| {
            let loaded = peek.read(cx).loaded.as_ref().expect("the footnote");
            loaded.sync_flats();
            let flats = loaded.painted_flats.borrow();
            let (path, bounds, lay, _) = flats
                .rows
                .iter()
                .find(|(p, ..)| loaded.doc.flat(p).is_some_and(|f| f.text.contains("don't")))
                .expect("footnote row painted");
            let flat = loaded.doc.flat(path).expect("flat text");
            let don_start = flat.text.find("don't").expect("don't present");
            let r_o = lay.rects(don_start + 1..don_start + 2)[0];
            let pos_dont = bounds.origin + point(r_o.left() + px(1.0), r_o.center().y);
            let cjk_start = flat.text.find(cjk).expect("cjk present");
            let r_cjk = lay.rects(cjk_start..cjk_start + "中".len())[0];
            let pos_cjk = bounds.origin + point(r_cjk.left() + px(1.0), r_cjk.center().y);
            (pos_dont, pos_cjk)
        });

        let dblclick = |position: Point<Pixels>, vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| {
                w.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: gpui::Modifiers::default(),
                        click_count: 2,
                        first_mouse: false,
                    }),
                    cx,
                );
            });
            vcx.run_until_parked();
        };
        let selected = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let loaded = peek.read(cx).loaded.as_ref().expect("the footnote");
                let sel = loaded.selection.borrow();
                let sel = sel.as_ref().expect("selection after double-click");
                interact::extract_selected_text(&loaded.doc, sel, loaded.prop_unfolded, loaded.prop_more_open)
            })
        };

        dblclick(pos_dont, vcx);
        assert_eq!(selected(vcx), "don't", "contraction stays one word via words::word_at");

        dblclick(pos_cjk, vcx);
        let got_cjk = selected(vcx);
        assert!(
            !got_cjk.is_empty() && cjk.starts_with(&got_cjk) && got_cjk.len() < cjk.len(),
            "expected ICU word segment at start of {cjk:?}, got {got_cjk:?}"
        );
    }
}
