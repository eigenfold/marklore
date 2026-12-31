//! Horizontal scrollbar (`8 px` lane, `2 px` inset -> `4 px` pill thumb)
//! matching Electron's `style.css` / `tables.css` for wide tables, wide
//! display formulas and unwrapped code blocks.

use std::cell::Cell;
use std::rc::Rc;
#[cfg(feature = "shot")]
use std::{cell::RefCell, collections::HashMap};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, DispatchPhase, ElementId, HitboxBehavior, Hsla, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, RenderOnce, ScrollHandle,
    Window, canvas, div, fill, point, px, size,
};
use marklore_core::edit::TextPath;

use super::{DrawnText, TableHits};
use crate::editor::Editor;

/// A box that scrolls what it holds sideways; lives with the drawn block record in `TableHits`.
#[derive(Clone)]
pub(super) struct ScrollBox {
    pub(super) handle: ScrollHandle,
    /// How wide a table is before the handle has measured it.
    pub(super) inner_w: Option<Pixels>,
    pub(super) view: Option<Bounds<Pixels>>,
    /// The handle's horizontal offset when this box was prepainted.
    pub(super) painted_x: Pixels,
}

/// Computes the new horizontal `ScrollHandle` x-offset (`<= 0`) needed to bring
/// `[target_l, target_r]` inside `[view_l, view_r]` with `margin`, or `None` if already visible.
pub(crate) fn reveal_x_offset(
    target_l: f32,
    target_r: f32,
    view_l: f32,
    view_r: f32,
    cur_offset_x: f32,
    max_x: f32,
    margin: f32,
) -> Option<f32> {
    let view_w = view_r - view_l;
    if max_x <= 0.5 || view_w <= 1.0 {
        return None;
    }
    let eff_margin = margin.min((view_w * 0.25).max(0.0));
    let first = view_l + eff_margin;
    let last = view_r - eff_margin;
    let delta_x = if target_l < first {
        first - target_l
    } else if target_r > last {
        (last - target_r).max(first - target_l)
    } else {
        return None;
    };
    let next_x = (cur_offset_x + delta_x).clamp(-max_x, 0.0);
    ((next_x - cur_offset_x).abs() >= 0.5).then_some(next_x)
}

/// Scrolls the boxes around the text at `path` sideways, the inner one first,
/// until its caret or match from `caret_l` to `caret_r` shows, with the
/// selection `sel` around it where there is room.
fn reveal_x(
    ed: &Editor,
    path: &TextPath,
    mut caret: (Pixels, Pixels),
    mut sel: Option<(Pixels, Pixels)>,
    margin: Pixels,
) -> bool {
    if !ed.drawn_layout_valid() {
        return false;
    }
    let code = ed.code_shown_at_cached(path).map(|_| path.clone());
    let table = ed.cell_path_cached(path).map(|cell| TextPath { cell: None, ..cell });
    let mut scrolled = false;
    for around in code.into_iter().chain(table) {
        let Some(entry) = ed.table_hits.scroll_box(&around) else {
            continue;
        };
        let view = entry.view.unwrap_or_else(|| entry.handle.bounds());
        if view.size.width <= px(1.0) {
            continue;
        }
        let handle_max = entry.handle.max_offset().x;
        let max_x = match entry.inner_w {
            Some(inner_w) if handle_max <= px(0.5) => (inner_w - view.size.width).max(px(0.0)),
            _ => handle_max,
        };
        let eff_margin = f32::from(margin).min((f32::from(view.size.width) * 0.25).max(0.0));
        let (tl, tr) = match sel {
            Some((sl, sr)) if f32::from(sr - sl) <= f32::from(view.size.width) - 2.0 * eff_margin => {
                (sl.min(caret.0), sr.max(caret.1))
            }
            _ => caret,
        };
        let mut off = entry.handle.offset();
        let Some(next_x) = reveal_x_offset(
            f32::from(tl),
            f32::from(tr),
            f32::from(view.left()),
            f32::from(view.right()),
            f32::from(off.x),
            f32::from(max_x),
            f32::from(margin),
        ) else {
            continue;
        };
        let by = px(next_x) - off.x;
        off.x = px(next_x);
        entry.handle.set_offset(off);
        caret = (caret.0 + by, caret.1 + by);
        sel = sel.map(|(l, r)| (l + by, r + by));
        scrolled = true;
    }
    scrolled
}

pub(crate) fn reveal_caret(
    ed: &Editor,
    path: &TextPath,
    origin_x: Pixels,
    caret: &Bounds<Pixels>,
    selected: Option<&std::ops::Range<usize>>,
    layout: &crate::textblock::BlockLayout,
) -> bool {
    let cl = origin_x + caret.origin.x;
    let cr = cl + caret.size.width.max(px(2.0));
    let sel_band = selected
        .filter(|r| r.start < r.end.min(layout.len()))
        .and_then(|r| {
            layout.rects(r.start..r.end.min(layout.len())).into_iter().fold(
                None::<(Pixels, Pixels)>,
                |acc, b| {
                    let l = origin_x + b.origin.x;
                    let r = l + b.size.width;
                    Some(acc.map_or((l, r), |(al, ar)| (al.min(l), ar.max(r))))
                },
            )
        });
    reveal_x(ed, path, (cl, cr), sel_band, px(24.0))
}

/// Scrolls sideways to the already-computed `rects` of a match at `path`.
pub(crate) fn reveal_match_rects(ed: &Editor, path: &TextPath, rects: &[Bounds<Pixels>]) -> bool {
    let Some(first) = rects.first() else {
        return false;
    };
    let all = rects.iter().copied().reduce(|acc, at| acc.union(&at)).unwrap_or(*first);
    reveal_x(ed, path, (first.left(), first.right()), Some((all.left(), all.right())), px(24.0))
}

/// Scrolls sideways to the match `spans` of the text at `path`, drawn as `text`.
pub(crate) fn reveal_match(ed: &Editor, path: &TextPath, text: &DrawnText, spans: &[crate::find::HitSpan]) -> bool {
    if spans.is_empty() {
        return reveal_match_rects(ed, path, &[text.bounds]);
    }
    let rects: Vec<Bounds<Pixels>> = spans.iter().flat_map(|span| text.rects(span)).collect();
    reveal_match_rects(ed, path, &rects)
}

const LANE_H: f32 = 8.0;
const THUMB_H: f32 = 4.0;
const INSET: f32 = 2.0;
const MIN_THUMB_W: f32 = 32.0;
const ALPHA_REST: f32 = 0.22;
const ALPHA_ACTIVE: f32 = 0.35;
const PAGE_FRACTION: f32 = 0.875;

/// The sizes of a horizontal scrollbar, in pixels.
#[derive(Clone, Copy)]
pub(crate) struct BarSizes {
    pub lane: f32,
    thumb_h: f32,
    inset: f32,
    min_thumb_w: f32,
}

/// The sizes on a page drawn at `page_scale` (`TextStyle::page_scale`).
pub(crate) fn bar_sizes(page_scale: f32) -> BarSizes {
    BarSizes {
        lane: LANE_H * page_scale,
        thumb_h: THUMB_H * page_scale,
        inset: INSET * page_scale,
        min_thumb_w: MIN_THUMB_W * page_scale,
    }
}

#[derive(Clone, Copy)]
struct HScrollDrag {
    /// Pointer offset from thumb left edge (`dx`) and thumb width at grab.
    grab: Option<(Pixels, Pixels)>,
    hot: bool,
}

impl Default for HScrollDrag {
    fn default() -> Self {
        Self { grab: None, hot: false }
    }
}

#[cfg(feature = "shot")]
#[derive(Clone, Debug)]
pub(crate) struct HScrollSnapshot {
    pub shown: bool,
    pub offset_x: f32,
    pub max_x: f32,
    pub thumb: Option<Bounds<Pixels>>,
}

#[cfg(feature = "shot")]
thread_local! {
    static SHOT_HSCROLL: RefCell<HashMap<String, HScrollSnapshot>> = RefCell::new(HashMap::new());
}

#[cfg(feature = "shot")]
pub(crate) fn snapshot(key: &str) -> Option<HScrollSnapshot> {
    SHOT_HSCROLL.with(|m| m.borrow().get(key).cloned())
}

/// The bar of the first element whose key begins with `prefix`.
#[cfg(all(test, feature = "shot"))]
pub(crate) fn snapshot_with_prefix(prefix: &str) -> Option<HScrollSnapshot> {
    SHOT_HSCROLL.with(|m| m.borrow().iter().find(|(k, _)| k.starts_with(prefix)).map(|(_, s)| s.clone()))
}

#[cfg(feature = "shot")]
fn record_snapshot(key: Option<&str>, snap: HScrollSnapshot) {
    if let Some(k) = key {
        SHOT_HSCROLL.with(|m| {
            m.borrow_mut().insert(k.to_string(), snap);
        });
    }
}

/// Computes `(thumb_x, thumb_w)` within `track` for horizontal scroll `scrolled`
/// in `[0, max_x]` with viewport width `view`, no narrower than `min_w`.
/// Returns `None` when content fits.
pub(crate) fn h_thumb_metrics(
    scrolled: Pixels,
    max_x: Pixels,
    view: Pixels,
    track: Pixels,
    min_w: Pixels,
) -> Option<(Pixels, Pixels)> {
    if max_x <= px(0.5) || track <= px(1.0) {
        return None;
    }
    let content = view + max_x;
    let thumb_w = (track * (view / content)).max(min_w).min(track);
    let travel = (track - thumb_w).max(px(0.0));
    let f = (f32::from(scrolled) / f32::from(max_x)).clamp(0.0, 1.0);
    Some((travel * f, thumb_w))
}

/// The bar puts its box at `left`; that `page` moved is told as after a wheel.
fn drag_sideways(handle: &ScrollHandle, left: Pixels, page: gpui::EntityId, cx: &mut App) {
    if crate::smooth_scroll::place_sideways(handle, f32::from(left)) {
        crate::smooth_scroll::note_view_scroll(page, cx);
    }
}

#[derive(IntoElement)]
pub(crate) struct HScrollbar {
    pub id: ElementId,
    pub handle: ScrollHandle,
    pub ink: Hsla,
    pub sizes: BarSizes,
    pub content_w_hint: Option<Pixels>,
    pub shot_key: Option<String>,
}

impl RenderOnce for HScrollbar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, handle, ink, sizes, content_w_hint, shot_key } = self;
        let state = window.use_keyed_state((id, "drag"), cx, |_, _| {
            Rc::new(Cell::new(HScrollDrag::default()))
        });
        let drag = state.read(cx).clone();
        let drag_paint = drag.clone();
        let h_prepaint = handle.clone();
        let h_paint = handle;
        #[cfg(feature = "shot")]
        let shot_key_prepaint = shot_key;
        #[cfg(not(feature = "shot"))]
        let _ = shot_key;

        canvas(
            move |bounds, window, _| {
                let handle_view = h_prepaint.bounds().size.width;
                let view = if handle_view > px(1.0) { handle_view } else { bounds.size.width };
                let handle_max = h_prepaint.max_offset().x;
                let max_x = if handle_max > px(0.5) {
                    handle_max
                } else {
                    content_w_hint.map_or(px(0.0), |c| (c - view).max(px(0.0)))
                };
                let track = (bounds.size.width - px(sizes.inset * 2.0)).max(px(1.0));
                let scrolled = (-h_prepaint.offset().x).clamp(px(0.0), max_x);
                let min_w = px(sizes.min_thumb_w);
                let Some((rel_x, thumb_w)) = h_thumb_metrics(scrolled, max_x, view, track, min_w) else {
                    let mut st = drag.get();
                    if st.grab.is_some() || st.hot {
                        st.grab = None;
                        st.hot = false;
                        drag.set(st);
                    }
                    #[cfg(feature = "shot")]
                    record_snapshot(
                        shot_key_prepaint.as_deref(),
                        HScrollSnapshot {
                            shown: false,
                            offset_x: 0.0,
                            max_x: 0.0,
                            thumb: None,
                        },
                    );
                    return None;
                };
                let thumb_x = bounds.left() + px(sizes.inset) + rel_x;
                let thumb_y = bounds.bottom() - px(sizes.inset + sizes.thumb_h);
                let thumb_rect = Bounds::new(point(thumb_x, thumb_y), size(thumb_w, px(sizes.thumb_h)));
                #[cfg(feature = "shot")]
                record_snapshot(
                    shot_key_prepaint.as_deref(),
                    HScrollSnapshot {
                        shown: true,
                        offset_x: f32::from(scrolled),
                        max_x: f32::from(max_x),
                        thumb: Some(thumb_rect),
                    },
                );
                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::BlockMouseExceptScroll);
                Some((thumb_rect, max_x, view, hitbox))
            },
            move |bounds, prepaint, window, _cx| {
                let drag = drag_paint;
                let Some((thumb_rect, max_x, view, hitbox)) = prepaint else {
                    return;
                };
                let page = window.current_view();
                window.set_cursor_style(gpui::CursorStyle::Arrow, &hitbox);
                let st = drag.get();
                let hovered = hitbox.is_hovered(window) && {
                    let m = window.mouse_position();
                    m.x >= thumb_rect.left() && m.x <= thumb_rect.right()
                };
                if hovered != st.hot {
                    drag.set(HScrollDrag { hot: hovered, ..st });
                }
                let active = st.grab.is_some() || hovered;
                let alpha = if active { ALPHA_ACTIVE } else { ALPHA_REST };
                let color = Hsla { a: ink.a * alpha, ..ink };
                window.paint_quad(fill(thumb_rect, color).corner_radii(px(sizes.thumb_h * 0.5)));

                window.on_mouse_event({
                    let (drag, hitbox, handle) = (drag.clone(), hitbox.clone(), h_paint.clone());
                    move |ev: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble
                            || ev.button != MouseButton::Left
                            || !hitbox.is_hovered(window)
                        {
                            return;
                        }
                        cx.stop_propagation();
                        if ev.position.x >= thumb_rect.left() && ev.position.x <= thumb_rect.right() {
                            let cur = drag.get();
                            drag.set(HScrollDrag {
                                grab: Some((ev.position.x - thumb_rect.left(), thumb_rect.size.width)),
                                ..cur
                            });
                            window.refresh();
                        } else {
                            let step = view * PAGE_FRACTION;
                            let left = -handle.offset().x;
                            let next = if ev.position.x < thumb_rect.left() {
                                left - step
                            } else {
                                left + step
                            };
                            drag_sideways(&handle, next.clamp(px(0.0), max_x), page, cx);
                            window.refresh();
                        }
                    }
                });

                window.on_mouse_event({
                    let (drag, hitbox, handle) = (drag.clone(), hitbox.clone(), h_paint.clone());
                    move |ev: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        let st = drag.get();
                        if let Some((dx, thumb_w)) = st.grab {
                            if ev.pressed_button == Some(MouseButton::Left) {
                                cx.stop_propagation();
                                let travel =
                                    (bounds.size.width - px(sizes.inset * 2.0) - thumb_w).max(px(1.0));
                                let f = ((ev.position.x - dx - bounds.left() - px(sizes.inset)) / travel)
                                    .clamp(0.0, 1.0);
                                drag_sideways(&handle, max_x * f, page, cx);
                                window.refresh();
                            } else {
                                drag.set(HScrollDrag { grab: None, ..st });
                                window.refresh();
                            }
                        } else {
                            let now_hot = hitbox.is_hovered(window)
                                && ev.position.x >= thumb_rect.left()
                                && ev.position.x <= thumb_rect.right();
                            if now_hot != st.hot {
                                drag.set(HScrollDrag { hot: now_hot, ..st });
                                window.refresh();
                            }
                        }
                    }
                });

                window.on_mouse_event({
                    let drag = drag.clone();
                    move |ev: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                            let st = drag.get();
                            if st.grab.is_some() {
                                drag.set(HScrollDrag { grab: None, ..st });
                                cx.stop_propagation();
                                window.refresh();
                            }
                        }
                    }
                });
            },
        )
        .w_full()
        .h(px(sizes.lane))
    }
}

/// Wraps a wide table's inner rows (or a wide display formula, which has no
/// `clip`) with a persistent horizontal `ScrollHandle`
/// and an `8 px` `HScrollbar` directly underneath, preserving `TableHits::clip`
/// on the table viewport bounds (excluding the scrollbar lane).
#[derive(IntoElement)]
pub(crate) struct TableScrollFrame {
    pub scroll_id: ElementId,
    pub shot_key: String,
    pub inner_w: Pixels,
    pub inner: AnyElement,
    pub ink: Hsla,
    /// `TextStyle::page_scale` of the page it is on.
    pub page_scale: f32,
    pub clip: Option<(TableHits, TextPath)>,
}

impl RenderOnce for TableScrollFrame {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { scroll_id, shot_key, inner_w, inner, ink, page_scale, clip } = self;
        let handle = window
            .use_keyed_state((scroll_id.clone(), "handle"), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();

        let viewport = div().id(scroll_id.clone()).w_full().flex().flex_col();
        let viewport = crate::smooth_scroll::scroll_sideways(viewport, &handle).child(inner);

        let bar = HScrollbar {
            id: (scroll_id, "hscroll").into(),
            handle: handle.clone(),
            ink,
            sizes: bar_sizes(page_scale),
            content_w_hint: Some(inner_w),
            shot_key: Some(shot_key),
        };

        let mut wrap = div().w_full().flex().flex_col();
        if let Some((sink, path)) = clip {
            wrap = wrap.on_children_prepainted(move |view, _, _| {
                let vb = view.first().copied();
                let painted_x = handle.offset().x;
                sink.clip(&path, vb);
                sink.register_scroll_box(path.clone(), ScrollBox {
                    handle: handle.clone(),
                    inner_w: Some(inner_w),
                    view: vb,
                    painted_x,
                });
            });
        }
        wrap.child(viewport).child(bar)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h_thumb_metrics_handles_fit_min_width_and_positions() {
        assert_eq!(h_thumb_metrics(px(0.0), px(0.0), px(400.0), px(396.0), px(MIN_THUMB_W)), None);
        assert_eq!(h_thumb_metrics(px(0.0), px(0.4), px(400.0), px(396.0), px(MIN_THUMB_W)), None);

        let (x0, w0) = h_thumb_metrics(px(0.0), px(400.0), px(400.0), px(396.0), px(MIN_THUMB_W)).unwrap();
        assert_eq!(x0, px(0.0));
        assert!((f32::from(w0) - 198.0).abs() < 0.01);

        let (x_mid, w_mid) = h_thumb_metrics(px(200.0), px(400.0), px(400.0), px(396.0), px(MIN_THUMB_W)).unwrap();
        assert_eq!(w_mid, w0);
        assert!((f32::from(x_mid) - 99.0).abs() < 0.01);

        let (x_end, _) = h_thumb_metrics(px(400.0), px(400.0), px(400.0), px(396.0), px(MIN_THUMB_W)).unwrap();
        assert!((f32::from(x_end + w0) - 396.0).abs() < 0.01);

        // Very wide content clamps thumb width to MIN_THUMB_W (32 px).
        let (x_huge_end, w_huge) =
            h_thumb_metrics(px(20_000.0), px(20_000.0), px(400.0), px(396.0), px(MIN_THUMB_W)).unwrap();
        assert_eq!(w_huge, px(MIN_THUMB_W));
        assert!((f32::from(x_huge_end + w_huge) - 396.0).abs() < 0.01);
    }

    #[test]
    fn reveal_x_offset_scrolls_to_last_column_and_back_without_oscillating() {
        // Viewport [100, 600], max_x = 800, margin = 24 -> safe band [124, 576].
        assert_eq!(reveal_x_offset(200.0, 220.0, 100.0, 600.0, 0.0, 800.0, 24.0), None);

        // Last column caret at [1340, 1342] while scrolled at 0: scrolls left to -766.
        let off = reveal_x_offset(1340.0, 1342.0, 100.0, 600.0, 0.0, 800.0, 24.0).unwrap();
        assert!((off - (-766.0)).abs() < 0.01, "{off}");

        // Far-right end [1390, 1392] clamps to -max_x (-800); re-running at -800 returns None.
        assert_eq!(reveal_x_offset(1390.0, 1392.0, 100.0, 600.0, 0.0, 800.0, 24.0), Some(-800.0));
        assert_eq!(reveal_x_offset(590.0, 592.0, 100.0, 600.0, -800.0, 800.0, 24.0), None);

        // Jumping back to column 1 (now at -680 left of view_l=100) reveals from left.
        let back = reveal_x_offset(-680.0, -640.0, 100.0, 600.0, -800.0, 800.0, 24.0).unwrap();
        assert!((back - 0.0).abs() < 0.01, "{back}");

        // Wide target exceeding view width pins left edge at `first` instead of pushing it off-screen.
        let wide = reveal_x_offset(100.0, 700.0, 100.0, 600.0, 0.0, 800.0, 24.0);
        assert_eq!(wide, None);
        let wide_shift = reveal_x_offset(150.0, 700.0, 100.0, 600.0, -100.0, 800.0, 24.0).unwrap();
        assert!((wide_shift - (-126.0)).abs() < 0.01, "{wide_shift}");
        assert_eq!(reveal_x_offset(124.0, 674.0, 100.0, 600.0, -126.0, 800.0, 24.0), None);
    }
}
