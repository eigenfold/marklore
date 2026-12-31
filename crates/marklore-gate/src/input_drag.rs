//! Drag selection for text fields. Window capture keeps seeing the pointer
//! outside the hitbox. Only a held pointer with more text to reveal needs frames.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Bounds, Context, Entity, Focusable, LineLayout, MouseButton, MouseMoveEvent, MouseUpEvent,
    ElementInputHandler, EntityInputHandler, IntoElement, Pixels, Point, ScrollHandle, Styled,
    Subscription, Window, canvas, px,
};

use crate::smooth_scroll::is_capture;
use crate::source::wrapgeom::{PaintedLine, painted_index_at};
use crate::sourcebuf::Buffer;

pub(crate) enum Field<'a> {
    Single(Pixels),
    Wrapped(Option<&'a ScrollHandle>),
}

#[derive(Default)]
pub(crate) struct Drag {
    held: Option<[Subscription; 3]>,
    outside: Option<Point<Pixels>>,
    // Only the queued callback clears this, even if the pointer re-enters first.
    pending: bool,
    // Keep sub-glyph progress even when the nearest caret hasn't changed.
    target_x: Option<(bool, Pixels)>,
}

pub(crate) trait DragInput: Focusable + EntityInputHandler {
    fn drag(&mut self) -> &mut Drag;
    /// Extend to the pointer or the advancing edge. Return whether to keep scrolling.
    fn extend(&mut self, pos: Point<Pixels>, seconds: f32, cx: &mut Context<Self>) -> bool;
}

/// Runs `leave` once the keys have gone from `field` to another place in this
/// window. Another window in front leaves the field as it is; it may then lose
/// the keys only to the click that comes back, which is no blur.
pub(crate) fn on_leave<V: 'static>(
    field: &gpui::FocusHandle,
    window: &mut Window,
    cx: &mut Context<V>,
    leave: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> [Subscription; 2] {
    let (leave, away) = (Rc::new(leave), Rc::new(Cell::new(false)));
    let blur = cx.on_blur(field, window, {
        let (field, leave, away) = (field.clone(), leave.clone(), away.clone());
        move |v, w, cx| {
            away.set(field.is_focused(w) && !w.is_window_active());
            if !away.get() {
                leave(v, w, cx);
            }
        }
    });
    let field = field.clone();
    let back = cx.observe_window_activation(window, move |_, w, cx| {
        if w.is_window_active() && away.get() {
            let (field, leave, away) = (field.clone(), leave.clone(), away.clone());
            cx.on_next_frame(w, move |v, w, cx| {
                if !field.is_focused(w) && away.take() {
                    leave(v, w, cx);
                }
            });
        }
    });
    [blur, back]
}

/// Single owner for ending a selection drag on blur, window deactivation, or
/// unmodified Escape. Uses `cx.intercept_keystrokes` so an active drag takes
/// Escape before any parent key binding (such as `DismissMarks` or `CloseFind`).
pub(crate) fn watch_drag_end<V: 'static>(
    focus: &gpui::FocusHandle,
    window: &mut Window,
    cx: &mut Context<V>,
    stop: impl Fn(&mut V, &mut Window, &mut Context<V>) -> bool + 'static,
) -> [Subscription; 3] {
    let stop: Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>) -> bool> = Rc::new(stop);
    let blur = {
        let stop = stop.clone();
        cx.on_blur(focus, window, move |v, w, cx| {
            let _ = stop(v, w, cx);
        })
    };
    let activation = {
        let stop = stop.clone();
        cx.observe_window_activation(window, move |v, w, cx| {
            if !w.is_window_active() {
                let _ = stop(v, w, cx);
            }
        })
    };
    let escape = {
        let focus = focus.clone();
        let win = window.window_handle();
        let weak = cx.weak_entity();
        cx.intercept_keystrokes(move |ev, w, cx| {
            if w.window_handle() != win
                || ev.keystroke.key != "escape"
                || ev.keystroke.modifiers.modified()
                || !focus.is_focused(w)
            {
                return;
            }
            if weak.update(cx, |v, cx| stop(v, w, cx)).unwrap_or(false) {
                cx.stop_propagation();
            }
        })
    };
    [blur, activation, escape]
}

impl Drag {
    pub(crate) fn start<T: DragInput>(&mut self, focus: &gpui::FocusHandle, window: &mut Window, cx: &mut Context<T>) {
        self.held = Some(watch_drag_end(focus, window, cx, |v: &mut T, _, _| v.drag().stop()));
    }

    pub(crate) fn stop(&mut self) -> bool {
        let was = self.held.is_some() || self.outside.is_some() || self.target_x.is_some();
        self.held = None;
        self.outside = None;
        self.target_x = None;
        was
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn is_held(&self) -> bool {
        self.held.is_some()
    }

    /// The existing IME canvas also installs the drag listeners during paint.
    pub(crate) fn handlers<T: DragInput>(input: Entity<T>) -> impl IntoElement {
        canvas(|_, _, _| (), move |bounds, _, window, cx| {
            let focus = input.focus_handle(cx);
            window.handle_input(&focus, ElementInputHandler::new(bounds, input.clone()), cx);
            let mover = input.downgrade();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if !is_capture(phase) || !focus.is_focused(window) {
                    return;
                }
                let _ = mover.update(cx, |v, cx| {
                    if v.drag().held.is_none() {
                        return;
                    }
                    if ev.pressed_button != Some(MouseButton::Left) {
                        v.drag().stop();
                    } else {
                        Self::track(v, ev.position, 0.0, window, cx);
                    }
                });
            });
            let release = input.downgrade();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if is_capture(phase) && ev.button == MouseButton::Left {
                    let _ = release.update(cx, |v, _| v.drag().stop());
                }
            });
        })
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn track<T: DragInput>(v: &mut T, pos: Point<Pixels>, seconds: f32, window: &mut Window, cx: &mut Context<T>) {
        if !v.focus_handle(cx).is_focused(window) {
            v.drag().stop();
            return;
        }
        let more = v.extend(pos, seconds, cx);
        let drag = v.drag();
        drag.outside = more.then_some(pos);
        if !more || drag.pending {
            return;
        }
        drag.pending = true;
        let view = cx.weak_entity();
        let now = cx.background_executor().now();
        window.on_next_frame(move |window, cx| {
            let _ = view.update(cx, |v, cx| {
                v.drag().pending = false;
                if let Some(pos) = v.drag().outside {
                    let dt = (cx.background_executor().now() - now).as_secs_f32();
                    Self::track(v, pos, dt, window, cx);
                }
            });
        });
    }

    pub(crate) fn buffer<T: DragInput>(
        &mut self, buf: &mut Buffer, painted: &[PaintedLine], line_h: Pixels, field: Field<'_>,
        mut pos: Point<Pixels>, seconds: f32, cx: &mut Context<T>,
    ) -> bool {
        let (at, more) = match field {
            Field::Single(sx) => {
                let Some(Some((bounds, line))) = painted.first() else { return false };
                let mut view = *bounds;
                view.origin.x += sx;
                self.horizontal(view, &line.unwrapped_layout, sx, pos.x, seconds)
            }
            Field::Wrapped(handle) => {
                let mut more = false;
                let mut end = None;
                if let Some(scroll) = handle {
                    let view = scroll.bounds();
                    if let Some(out) = edge_overshoot(pos.y, view.top(), view.bottom()) {
                        let up = out < px(0.0);
                        let edge = if up { view.top() } else { view.bottom() };
                        let offset = scroll.offset();
                        let max = scroll.max_offset().y;
                        let delta = step(out, seconds);
                        let top = (-offset.y + delta).clamp(px(0.0), max);
                        more = if up { top > px(0.0) } else { top < max };
                        if !more {
                            end = Some(if up { 0 } else { buf.text.len() });
                        }
                        // Hit-test against the last paint, before the new offset is drawn.
                        pos.y = edge + (top + offset.y);
                        if top != -offset.y {
                            scroll.set_offset(gpui::point(offset.x, -top));
                            cx.notify();
                        }
                    }
                }
                let Some(at) = end.or_else(|| painted_index_at(buf, line_h, painted, pos)) else { return false };
                (at, more)
            }
        };
        if at != buf.head {
            buf.move_to(at, true);
            cx.notify();
        }
        more
    }

    pub(crate) fn horizontal(
        &mut self, bounds: Bounds<Pixels>, line: &LineLayout, sx: Pixels, x: Pixels, seconds: f32,
    ) -> (usize, bool) {
        let Some(out) = edge_overshoot(x, bounds.left(), bounds.right()) else {
            self.target_x = None;
            return (line.closest_index_for_x(x - bounds.left() + sx), false);
        };
        let left = out < px(0.0);
        let start = if left { sx } else { sx + bounds.size.width };
        let prev = self.target_x.filter(|(dir, _)| *dir == left).map_or(start, |(_, x)| x);
        let target = (prev + step(out, seconds)).clamp(px(0.0), line.width);
        self.target_x = Some((left, target));
        if left && target <= px(0.0) {
            return (0, false);
        }
        if !left && target >= line.width {
            return (line.len, false);
        }
        let at = line.closest_index_for_x(target);
        (at, if left { at > 0 } else { at < line.len })
    }
}

/// Distance inside a viewport edge at which drag autoscroll begins everywhere
/// (note body, source pane, and text fields).
pub(crate) const EDGE_INSET: Pixels = px(1.0);

/// Outcome of checking or stepping a `ListState` during a held edge drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EdgeStep {
    /// Pointer is inside the inner viewport region (not within `EDGE_INSET` of either edge).
    Inside,
    /// Pointer is at or past an edge, but the list is already at that end.
    AtEnd,
    /// Pointer is at or past an edge and the list can scroll; waiting for the next frame (`seconds == 0.0`).
    Wait,
    /// The list scrolled; `more` is `true` while further scrolling remains.
    Scrolled { more: bool },
}

/// How far past `[min, max]` a pointer coordinate `at` lies, starting
/// `EDGE_INSET` inside each edge. Returns `None` if `max <= min` or `at` lies
/// in `[min + EDGE_INSET, max - EDGE_INSET)`.
pub(crate) fn edge_overshoot(at: Pixels, min: Pixels, max: Pixels) -> Option<Pixels> {
    if max <= min {
        return None;
    }
    if at < min + EDGE_INSET {
        Some((at - min).min(-EDGE_INSET))
    } else if at >= max - EDGE_INSET {
        Some((at - max).max(EDGE_INSET))
    } else {
        None
    }
}

/// Tracks the last laid-out list position across frames so `step_list_edge`
/// recognises both `PendingScroll::Above` (unmeasured blocks above) and the
/// true bottom of a long list with unmeasured blocks. Also remembers a drag
/// parked at an end, which goes on once a layout leaves room that way.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub(crate) struct ListEdgeTrack {
    prev: Option<(bool, gpui::ListOffset, Pixels)>,
    /// Where the pointer is held, and the heights of the content and the view
    /// when the list last had no way to go.
    parked: Option<(Point<Pixels>, (Pixels, Pixels))>,
}

impl ListEdgeTrack {
    pub(crate) fn reset(&mut self) {
        self.prev = None;
        self.parked = None;
    }

    pub(crate) fn is_parked(&self) -> bool {
        self.parked.is_some()
    }

    pub(crate) fn park_at_end(&mut self, list: &gpui::ListState, pos: Point<Pixels>) {
        self.prev = None;
        self.parked = Some((pos, list_heights(list)));
    }

    /// Asked after a layout: where to go on from, if the list has room that way
    /// again. The heights tell a layout that changed something from one that did
    /// not: at an end the estimate does not know of, asking again moves nothing.
    pub(crate) fn resume_if_room(
        &mut self,
        list: &gpui::ListState,
        view: Bounds<Pixels>,
    ) -> Option<Point<Pixels>> {
        let (pos, seen) = self.parked?;
        let Some(out) = edge_overshoot(pos.y, view.top(), view.bottom()) else {
            self.parked = None;
            return None;
        };
        let now = list_heights(list);
        if now == seen {
            return None;
        }
        if list_at_end(list, out < px(0.0)) {
            self.parked = Some((pos, now));
            return None;
        }
        self.parked = None;
        self.prev = None;
        Some(pos)
    }
}

/// Checks or steps a `ListState` for a held drag at `pos_y` against `view`.
/// Uses cross-frame laid-out positions (like `smooth_scroll.rs`) instead of
/// comparing `logical_scroll_top()` before and after `scroll_by` synchronously.
/// Calls `before_scroll` right before scrolling when `seconds > 0.0`.
pub(crate) fn step_list_edge(
    list: &gpui::ListState,
    view: Bounds<Pixels>,
    pos_y: Pixels,
    seconds: f32,
    track: &mut ListEdgeTrack,
    before_scroll: impl FnOnce(),
) -> EdgeStep {
    let Some(out) = edge_overshoot(pos_y, view.top(), view.bottom()) else {
        track.reset();
        return EdgeStep::Inside;
    };
    let up = out < px(0.0);
    if list_at_end(list, up) {
        track.reset();
        return EdgeStep::AtEnd;
    }
    let here_top = list.logical_scroll_top();
    let here_est = list.estimated_scroll_metrics().0;
    if seconds <= 0.0 {
        if track.prev.is_some_and(|(was_up, ..)| was_up != up) {
            track.reset();
        }
        return EdgeStep::Wait;
    }
    if let Some((was_up, prev_top, prev_est)) = track.prev
        && was_up == up
        && prev_top == here_top
        && prev_est == here_est
    {
        track.reset();
        return EdgeStep::AtEnd;
    }
    let delta = step(out, seconds);
    if delta == px(0.0) {
        return EdgeStep::Wait;
    }
    track.prev = Some((up, here_top, here_est));
    before_scroll();
    list.scroll_by(delta);
    let more = !list_at_end(list, up);
    if !more {
        track.reset();
    }
    EdgeStep::Scrolled { more }
}

fn list_heights(list: &gpui::ListState) -> (Pixels, Pixels) {
    let (_, content, shown) = list.estimated_scroll_metrics();
    (content, shown)
}

fn list_at_end(list: &gpui::ListState, up: bool) -> bool {
    let top = list.logical_scroll_top();
    if up {
        top.item_ix == 0 && top.offset_in_item <= px(0.0)
    } else {
        let (_, content, shown) = list.estimated_scroll_metrics();
        content <= shown
            || list.is_scrolled_to_end() == Some(true)
            || top.item_ix >= list.item_count()
    }
}

/// Drag autoscroll travel for `out` pixels past an edge over `seconds`,
/// using the `out / 3` (clamped to `2..=60` px per 16 ms) curve and the
/// shared frame time cap (`smooth_scroll::MAX_FRAME_DT_MS`).
pub(crate) fn step(out: Pixels, seconds: f32) -> Pixels {
    let out = f32::from(out);
    if out == 0.0 || !seconds.is_finite() || seconds <= 0.0 {
        return px(0.0);
    }
    let seconds = seconds.min((crate::smooth_scroll::MAX_FRAME_DT_MS / 1000.0) as f32);
    px(out.signum() * (out.abs() / 3.0).clamp(2.0, 60.0) * (seconds / 0.016))
}

/// Keep the single-line caret visible and return the shifted text bounds.
pub(crate) fn reveal(mut bounds: Bounds<Pixels>, line: &LineLayout, caret: usize, sx: &Cell<Pixels>) -> Bounds<Pixels> {
    let width = (bounds.size.width - px(2.0)).max(px(0.0));
    let x = line.x_for_index(caret);
    let offset = sx.get().clamp(x - width, x).clamp(px(0.0), (line.width - width).max(px(0.0)));
    sx.set(offset);
    bounds.origin.x -= offset;
    bounds
}

#[cfg(test)]
mod rule_tests {
    use super::{edge_overshoot, step};
    use gpui::px;

    #[test]
    fn drag_edge_scroll_rule_table() {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/drag-edge-scroll.tsv");
        for line in table.lines().skip(1) {
            let cols: Vec<&str> = line.split('\t').collect();
            let [case, min, max, pos, dt_ms, want_out, want_step] = cols[..] else {
                panic!("bad row: {line}");
            };
            let min: f32 = min.parse().unwrap();
            let max: f32 = max.parse().unwrap();
            let pos: f32 = pos.parse().unwrap();
            let dt_s: f32 = dt_ms.parse::<f32>().unwrap() / 1000.0;
            let got_out = edge_overshoot(px(pos), px(min), px(max));
            if want_out == "none" {
                assert_eq!(got_out, None, "{case}");
                continue;
            }
            let want_out: f32 = want_out.parse().unwrap();
            let want_step: f32 = want_step.parse().unwrap();
            let out = got_out.unwrap_or_else(|| panic!("{case}: expected overshoot {want_out}"));
            assert!((f32::from(out) - want_out).abs() < 1e-4, "{case}: out={out:?} want={want_out}");
            let got_step = f32::from(step(out, dt_s));
            assert!((got_step - want_step).abs() < 1e-4, "{case}: step={got_step} want={want_step}");
        }
    }
}

#[cfg(feature = "shot")]
#[cfg(test)]
mod tests {
    use crate::find::FindInput;
    use crate::mathpop::MathInput;
    use crate::settings_ui::TemplateInput;
    use gpui::prelude::*;
    use gpui::{
        Context, Entity, Modifiers, MouseButton::Left, Pixels, Point, TestAppContext,
        VisualTestContext, WeakEntity, Window, div, font, point, px, size,
    };
    use std::time::Duration;

    struct Host(Option<Entity<FindInput>>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // Never wider than the window, so a test can leave the field no width at all.
            div().size_full().child(div().flex().w(px(160.0)).max_w_full().children(self.0.clone()))
        }
    }

    fn open_note<'a>(
        app: &'a mut TestAppContext,
        text: String,
        mode: crate::modes::Mode,
    ) -> (Entity<crate::editor::Editor>, &'a mut VisualTestContext) {
        app.update(|cx| cx.set_reduce_motion(true));
        let (ed, cx) = app.add_window_view(move |w, cx| {
            // A scroll layer would measure rows beyond the view.
            w.set_scroll_layers(false);
            let mut style = crate::editor::state_tests::test_style();
            style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
            crate::editor::Editor::from_text(
                "drag.md".into(),
                text,
                None,
                style,
                "test-drag",
                crate::settings::BODY_SIZE_DEFAULT,
                Default::default(),
                cx,
            )
        });
        cx.simulate_resize(size(px(1000.0), px(700.0)));
        cx.update(|w, cx| {
            // A window in the back is told nothing about its focus.
            w.activate_window();
            ed.update(cx, |e, cx| {
                e.set_mode(mode, w, cx);
                e.clear_reading_pin();
            });
        });
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));
        cx.run_until_parked();
        (ed, cx)
    }

    fn pane_list(
        cx: &mut VisualTestContext,
        ed: &Entity<crate::editor::Editor>,
        mode: crate::modes::Mode,
    ) -> gpui::ListState {
        ed.read_with(cx, |e, cx| match mode {
            crate::modes::Mode::Source => e.modes.source.as_ref().unwrap().read(cx).list.clone(),
            _ => e.list.clone(),
        })
    }

    /// Whether a drag is on, and whether it scrolls the page.
    fn pane_drag(
        cx: &mut VisualTestContext,
        ed: &Entity<crate::editor::Editor>,
        mode: crate::modes::Mode,
    ) -> (bool, bool) {
        ed.read_with(cx, |e, cx| match mode {
            crate::modes::Mode::Source => {
                let s = e.modes.source.as_ref().unwrap().read(cx);
                (s.is_dragging(), s.has_edge_drag())
            }
            _ => (e.dragging, e.autoscroll.is_some()),
        })
    }

    fn field(app: &mut TestAppContext) -> (Entity<Host>, Entity<FindInput>, &mut VisualTestContext) {
        let (host, cx) = app.add_window_view(|_, cx| {
            Host(Some(cx.new(|cx| FindInput::new_inner("drag".into(), "FindInput", "".into(), false, None, None, cx))))
        });
        let input = cx.update(|w, cx| {
            w.set_script_active(true);
            let input = host.read(cx).0.clone().unwrap();
            input.update(cx, |v, cx| {
                v.set_text(&"abcdef中".repeat(100), cx);
                v.select_range(0..0, cx);
            });
            input
        });
        cx.run_until_parked();
        (host, input, cx)
    }

    fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
        let m = Modifiers::default();
        cx.simulate_mouse_move(from, None, m);
        cx.simulate_mouse_down(from, Left, m);
        cx.simulate_mouse_move(to, Left, m);
    }

    fn frame(cx: &mut VisualTestContext, ms: u64) -> usize {
        cx.executor().advance_clock(Duration::from_millis(ms));
        let ran = cx.update(|w, cx| w.simulate_next_frame(cx));
        cx.run_until_parked();
        ran
    }

    fn finish(cx: &mut VisualTestContext) {
        for _ in 0..200 {
            if frame(cx, 32) == 0 {
                return;
            }
        }
        panic!("drag kept requesting frames at the text boundary");
    }

    fn state(cx: &mut VisualTestContext, input: &Entity<FindInput>) -> (usize, Pixels) {
        cx.update(|_, cx| {
            let v = input.read(cx);
            (v.cursor(), v.scroll_x.get())
        })
    }

    #[test]
    fn held_pointer_reaches_both_ends_without_another_move() {
        let mut app = TestAppContext::single();
        let (_, input, cx) = field(&mut app);
        let len = cx.update(|_, cx| input.read(cx).text.len());
        drag(cx, point(px(40.0), px(8.0)), point(px(320.0), px(8.0)));
        let first = state(cx, &input);
        assert!(first.0 < len);
        frame(cx, 32);
        let next = state(cx, &input);
        assert!(next.0 > first.0 && next.1 > first.1 && next.0 < len);
        finish(cx);
        let anchor = cx.update(|_, cx| {
            let v = input.read(cx);
            assert_eq!(v.sel.end, len);
            assert!(v.sel.start > 0);
            v.sel.start
        });
        cx.simulate_mouse_move(point(px(-160.0), px(8.0)), Left, Modifiers::default());
        assert!(state(cx, &input).0 > 0);
        finish(cx);
        assert_eq!(state(cx, &input), (0, px(0.0)));
        cx.update(|_, cx| assert_eq!(input.read(cx).sel, 0..anchor));
    }

    #[test]
    fn release_blur_removal_and_replacement_cancel_a_moving_drag() {
        for stop in ["release", "blur", "remove", "replace", "deactivate"] {
            let mut app = TestAppContext::single();
            let (host, input, cx) = field(&mut app);
            if stop == "deactivate" {
                // Only the test platform's simulated window is activated.
                cx.update(|w, _| w.activate_window());
                cx.run_until_parked();
                assert!(cx.update(|w, _| w.is_window_active()));
            }
            let outside = point(px(4000.0), px(8.0));
            drag(cx, point(px(32.0), px(8.0)), outside);
            let before = state(cx, &input);
            frame(cx, 16);
            assert!(state(cx, &input).0 > before.0);
            match stop {
                "release" => cx.simulate_mouse_up(outside, Left, Modifiers::default()),
                "blur" => cx.update(|w, cx| w.blur(cx)),
                "remove" => cx.update(|_, cx| host.update(cx, |h, cx| {
                    h.0 = None;
                    cx.notify();
                })),
                "replace" => cx.update(|_, cx| input.update(cx, |v, cx| {
                    v.set_text(&"replacement".repeat(100), cx);
                    v.select_range(0..0, cx);
                })),
                _ => cx.deactivate_window(),
            }
            cx.run_until_parked();
            let stopped = state(cx, &input);
            frame(cx, 32);
            assert_eq!(frame(cx, 32), 0, "{stop}");
            assert_eq!(state(cx, &input), stopped, "{stop}");
        }
    }

    #[test]
    fn inside_drag_and_reentry_select_under_pointer_without_scrolling() {
        let mut app = TestAppContext::single();
        let (_, input, cx) = field(&mut app);
        let a = point(px(20.0), px(8.0));
        let b = point(px(108.0), px(8.0));
        let outside = point(px(300.0), px(8.0));
        drag(cx, outside, b);
        assert_eq!(state(cx, &input), (0, px(0.0)));
        cx.simulate_mouse_up(b, Left, Modifiers::default());
        drag(cx, a, b);
        let expected = cx.update(|_, cx| {
            let v = input.read(cx);
            let range = v.index_for(a)..v.index_for(b);
            assert!(!range.is_empty());
            assert_eq!(v.sel, range);
            range
        });
        assert_eq!(frame(cx, 16), 0);
        assert_eq!(state(cx, &input), (expected.end, px(0.0)));
        cx.simulate_mouse_move(outside, Left, Modifiers::default());
        frame(cx, 32);
        let sx = state(cx, &input).1;
        assert!(sx > px(0.0));
        cx.simulate_mouse_move(b, Left, Modifiers::default());
        frame(cx, 32);
        assert_eq!(frame(cx, 32), 0);
        cx.update(|_, cx| {
            let v = input.read(cx);
            assert_eq!(v.sel, expected.start..v.index_for(b));
            assert_eq!(v.scroll_x.get(), sx);
            assert_eq!(v.text, "abcdef中".repeat(100));
        });
    }

    #[test]
    fn equal_elapsed_time_gives_equal_travel_and_distance_changes_speed() {
        fn travel(frames: u64, ms: u64, outside: f32) -> usize {
            let mut app = TestAppContext::single();
            let (_, input, cx) = field(&mut app);
            drag(cx, point(px(40.0), px(8.0)), point(px(160.0 + outside), px(8.0)));
            let start = state(cx, &input).0;
            for _ in 0..frames {
                frame(cx, ms);
            }
            state(cx, &input).0 - start
        }
        let fast = travel(8, 16, 96.0);
        let slow = travel(32, 4, 4.0);
        assert!(slow > 0 && slow < fast);
        assert_eq!(fast, travel(32, 4, 96.0));
    }

    #[test]
    fn a_drag_selects_to_the_start_of_a_formula_and_scrolls_a_reason() {
        let mut app = TestAppContext::single();
        let text = "x+1".repeat(180);
        let (math, cx) = app.add_window_view(|_, cx| MathInput::new(
            WeakEntity::new_invalid(), text.clone(), false, font("sans"), px(16.0), Default::default(), cx,
        ));
        let from = point(px(80.0), px(12.0));
        let left = point(px(-160.0), px(12.0));
        cx.simulate_resize(size(px(180.0), px(240.0)));
        cx.run_until_parked();
        drag(cx, from, left);
        // The formula wraps, so all of it is in view.
        assert_eq!(frame(cx, 16), 0);
        cx.simulate_mouse_move(point(px(-160.0), px(-20.0)), Left, Modifiers::default());
        cx.update(|_, cx| {
            let buf = &math.read(cx).buf;
            assert!(buf.anchor > 0 && buf.head == 0);
        });

        let (reason, cx) = app.add_window_view(|_, cx| TemplateInput::for_proposal_reason(
            WeakEntity::new_invalid(), text, "", marklore_ai::review::MAX_REASON_UTF16, font("sans"), cx,
        ));
        cx.simulate_resize(size(px(180.0), px(240.0)));
        cx.run_until_parked();
        drag(cx, from, left);
        assert!(cx.update(|_, cx| reason.read(cx).buf.head > 0));
        finish(cx);
        cx.update(|_, cx| {
            let buf = &reason.read(cx).buf;
            assert!(buf.anchor > 0 && buf.head == 0);
        });
    }

    #[test]
    fn template_scrolls_to_bottom_then_top() {
        let mut app = TestAppContext::single();
        let (input, cx) = app.add_window_view(|_, cx| TemplateInput::new(
            WeakEntity::new_invalid(), "row\n".repeat(80), font("sans"), cx,
        ));
        cx.simulate_resize(size(px(180.0), px(240.0)));
        cx.run_until_parked();
        drag(cx, point(px(16.0), px(24.0)), point(px(16.0), px(320.0)));
        let first = cx.update(|_, cx| input.read(cx).buf.head);
        frame(cx, 32);
        assert!(cx.update(|_, cx| input.read(cx).buf.head > first));
        finish(cx);
        cx.update(|_, cx| {
            let buf = &input.read(cx).buf;
            assert_eq!(buf.head, buf.text.len());
        });
        cx.simulate_mouse_move(point(px(16.0), px(-160.0)), Left, Modifiers::default());
        finish(cx);
        cx.update(|_, cx| assert_eq!(input.read(cx).buf.head, 0));
    }

    #[test]
    fn drag_past_bottom_moves_same_distance_across_editor_source_and_field() {
        use crate::editor::Editor;
        use crate::modes::Mode;

        struct SettingsGuard(crate::settings::Settings);
        impl Drop for SettingsGuard {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn draw_frame(cx: &mut VisualTestContext, ms: u64) -> usize {
            let ran = frame(cx, ms);
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();
            ran
        }

        #[derive(Clone, Copy)]
        struct DragRuleRow {
            case: &'static str,
            min: f32,
            max: f32,
            pos: f32,
            dt_ms: u64,
            want_out: Option<f32>,
            want_step: f32,
        }

        fn map_rule_pos(row: DragRuleRow, min: Pixels, max: Pixels) -> Pixels {
            if row.pos < row.min {
                min - px(row.min - row.pos)
            } else if row.pos > row.max {
                max + px(row.pos - row.max)
            } else {
                let half = (max - min) * 0.5;
                let d_lo = px(row.pos - row.min);
                let d_hi = px(row.max - row.pos);
                if d_lo <= d_hi {
                    min + d_lo.min(half)
                } else {
                    max - d_hi.min(half)
                }
            }
        }

        let table = include_str!("../../marklore-core/tests/fixtures/rules/drag-edge-scroll.tsv");
        let rows: Vec<DragRuleRow> = table
            .lines()
            .skip(1)
            .map(|line| {
                let cols: Vec<&str> = line.split('\t').collect();
                let [case, min, max, pos, dt_ms, want_out, want_step] = cols[..] else {
                    panic!("bad row: {line}");
                };
                DragRuleRow {
                    case,
                    min: min.parse().unwrap(),
                    max: max.parse().unwrap(),
                    pos: pos.parse().unwrap(),
                    dt_ms: dt_ms.parse().unwrap(),
                    want_out: (want_out != "none").then(|| want_out.parse().unwrap()),
                    want_step: want_step.parse().unwrap(),
                }
            })
            .collect();

        fn editor_row(
            text: &str,
            item_ix: usize,
            is_table: bool,
            row: DragRuleRow,
        ) -> Pixels {
            let mut app = TestAppContext::single();
            app.update(|cx| cx.set_reduce_motion(true));
            let text = text.to_string();
            let (ed, cx) = app.add_window_view(move |_, cx| {
                let mut style = crate::editor::state_tests::test_style();
                style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
                Editor::from_text(
                    "edge.md".into(),
                    text,
                    None,
                    style,
                    "test",
                    crate::settings::BODY_SIZE_DEFAULT,
                    Default::default(),
                    cx,
                )
            });
            cx.simulate_resize(size(px(1000.0), px(700.0)));
            cx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(Mode::Edit, w, cx);
                    if !is_table {
                        e.clear_reading_pin();
                        e.list.scroll_to(gpui::ListOffset { item_ix: 60, offset_in_item: px(0.0) });
                        cx.notify();
                    } else {
                        e.clear_reading_pin();
                        e.list.scroll_to(gpui::ListOffset { item_ix: 0, offset_in_item: px(400.0) });
                        cx.notify();
                    }
                });
            });
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();

            let (from, view, target_item, start_row) = cx.update(|_, cx| {
                let e = ed.read(cx);
                let view = e.effective_drag_viewport();
                let (block, table_row, from) = middle_text(e, is_table);
                if is_table {
                    assert_eq!(block, item_ix, "the table is on screen");
                }
                (from, view, block, table_row)
            });
            assert!(view.size.height > px(0.0));
            let target_y = map_rule_pos(row, view.top(), view.bottom());
            let out = point(from.x, target_y);
            let m = Modifiers::default();
            cx.simulate_mouse_move(from, None, m);
            cx.simulate_mouse_down(from, Left, m);
            cx.run_until_parked();
            assert!(ed.read_with(cx, |e, _| e.dragging), "editor {}: the press begins a drag", row.case);
            let anchor_head = cx.update(|_, cx| {
                if is_table { start_row } else { ed.read(cx).caret.path.block }
            });
            cx.simulate_mouse_move(out, Left, m);
            cx.run_until_parked();
            let pre_scroll_head = cx.update(|_, cx| {
                let e = ed.read(cx);
                if is_table {
                    e.cells.sel.as_ref().map_or(start_row, |sel| sel.head.0)
                } else {
                    e.caret.path.block
                }
            });

            let item_top = |cx: &mut VisualTestContext| {
                cx.update(|_, cx| {
                    ed.read(cx).list.bounds_for_item(target_item).expect("editor item visible").top()
                })
            };
            let before = item_top(cx);
            let want_frame = row.want_out.is_some();
            if want_frame {
                assert!(draw_frame(cx, row.dt_ms) > 0, "editor {}: should step on next frame", row.case);
            } else {
                draw_frame(cx, row.dt_ms);
            }
            let after = item_top(cx);
            let moved = before - after;
            let mut last_top = after;
            if row.want_step != 0.0 {
                // Keep stepping while held so even small upward/downward steps bring new lines into view.
                let mut total = moved.abs();
                for _ in 0..30 {
                    if total >= px(80.0) {
                        break;
                    }
                    let ran = draw_frame(cx, 32);
                    if ran == 0 {
                        break;
                    }
                    let cur = item_top(cx);
                    total += (last_top - cur).abs();
                    last_top = cur;
                }
                cx.update(|_, cx| {
                    let e = ed.read(cx);
                    let end_head = if is_table {
                        e.cells.sel.as_ref().expect("table cell drag selection").head.0
                    } else {
                        e.caret.path.block
                    };
                    if row.want_step > 0.0 {
                        assert!(
                            end_head > pre_scroll_head && end_head > anchor_head,
                            "{} {}: selection head {end_head} should pass pre_scroll={pre_scroll_head} (anchor={anchor_head})",
                            if is_table { "table" } else { "editor" },
                            row.case
                        );
                    } else {
                        assert!(
                            end_head < pre_scroll_head && end_head < anchor_head,
                            "{} {}: selection head {end_head} should move above pre_scroll={pre_scroll_head} (anchor={anchor_head})",
                            if is_table { "table" } else { "editor" },
                            row.case
                        );
                    }
                });
            }
            cx.simulate_mouse_up(out, Left, Modifiers::default());
            cx.run_until_parked();
            let settled = (0..10).any(|_| {
                let ran = draw_frame(cx, 32);
                assert_eq!(item_top(cx), last_top, "editor {}: no scroll after mouse up", row.case);
                ran == 0
            });
            assert!(settled, "editor {}: frames go on after mouse up", row.case);
            moved
        }

        fn split_source_row(
            split_note: &std::path::Path,
            settings_path: &std::path::Path,
            row: DragRuleRow,
        ) -> Pixels {
            let mut app = TestAppContext::single();
            app.update(|cx| cx.set_reduce_motion(true));
            let s_style = crate::initial_text_style(&crate::settings::current());
            let default_size = crate::settings::BODY_SIZE_DEFAULT;
            let open = split_note.to_path_buf();
            let sp = settings_path.to_path_buf();
            let (shell, cx) = app.add_window_view(move |w, cx| {
                w.set_scroll_layers(false);
                crate::shell::Shell::new(Some(open), Default::default(), s_style, "test-split-drag", default_size, sp, w, cx)
            });
            cx.simulate_resize(size(px(1280.0), px(800.0)));
            cx.run_until_parked();
            let ed = cx.update(|_, cx| shell.read(cx).editor().cloned().expect("split editor"));
            cx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(Mode::Edit, w, cx);
                    e.apply_edit_split_settings(w, cx);
                    e.modes.source.as_ref().expect("split source pane").update(cx, |s, cx| {
                        s.list.scroll_to(gpui::ListOffset { item_ix: 120, offset_in_item: px(0.0) });
                        cx.notify();
                    });
                });
            });
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();
            let src = ed.read_with(cx, |e, _| e.modes.source.clone().expect("split source pane"));
            let (from, view, target_item) = cx.update(|_, cx| {
                let s = src.read(cx);
                let view = s.drag_viewport();
                let (vis_ix, b) = s
                    .list
                    .laid_out_item_range()
                    .filter_map(|ix| s.list.bounds_for_item(ix).map(|b| (ix, b)))
                    // In the middle: it stays on screen whichever way the row scrolls.
                    .find(|(_, b)| b.bottom() >= view.center().y)
                    .expect("split source item visible");
                (point(view.left() + px(120.0), b.center().y), view, vis_ix)
            });
            assert!(view.size.height > px(0.0));
            let target_y = map_rule_pos(row, view.top(), view.bottom());
            let out = point(from.x, target_y);
            let m = Modifiers::default();
            cx.simulate_mouse_move(from, None, m);
            cx.simulate_mouse_down(from, Left, m);
            cx.run_until_parked();
            assert!(src.read_with(cx, |s, _| s.is_dragging()), "split source {}: the press begins a drag", row.case);
            let anchor_head = cx.update(|_, cx| src.read(cx).buf.head);
            cx.simulate_mouse_move(out, Left, m);
            cx.run_until_parked();
            let pre_scroll_head = cx.update(|_, cx| src.read(cx).buf.head);

            let item_top = |cx: &mut VisualTestContext| {
                cx.update(|_, cx| src.read(cx).list.bounds_for_item(target_item).expect("split source item visible").top())
            };
            let before = item_top(cx);
            if row.want_out.is_some() {
                assert!(draw_frame(cx, row.dt_ms) > 0, "split source {}: should step on next frame", row.case);
            } else {
                draw_frame(cx, row.dt_ms);
            }
            let after = item_top(cx);
            let moved = before - after;
            let mut last_top = after;
            if row.want_step != 0.0 {
                let mut total = moved.abs();
                for _ in 0..30 {
                    if total >= px(80.0) {
                        break;
                    }
                    let ran = draw_frame(cx, 32);
                    if ran == 0 {
                        break;
                    }
                    let cur = item_top(cx);
                    total += (last_top - cur).abs();
                    last_top = cur;
                }
                let end_head = cx.update(|_, cx| src.read(cx).buf.head);
                if row.want_step > 0.0 {
                    assert!(
                        end_head > pre_scroll_head && end_head > anchor_head,
                        "split source {}: selection head {end_head} should pass pre_scroll={pre_scroll_head} (anchor={anchor_head})",
                        row.case
                    );
                } else {
                    assert!(
                        end_head < pre_scroll_head && end_head < anchor_head,
                        "split source {}: selection head {end_head} should move above pre_scroll={pre_scroll_head} (anchor={anchor_head})",
                        row.case
                    );
                }
            }
            cx.simulate_mouse_up(out, Left, Modifiers::default());
            cx.run_until_parked();
            let settled = (0..10).any(|_| {
                let ran = draw_frame(cx, 32);
                assert_eq!(item_top(cx), last_top, "split source {}: no scroll after mouse up", row.case);
                ran == 0
            });
            assert!(settled, "split source {}: frames go on after mouse up", row.case);
            moved
        }

        fn field_row(row: DragRuleRow) -> Pixels {
            let mut app = TestAppContext::single();
            let (input, cx) = app.add_window_view(|_, cx| {
                TemplateInput::new(WeakEntity::new_invalid(), "row\n".repeat(120), font("sans"), cx)
            });
            cx.simulate_resize(size(px(180.0), px(240.0)));
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();
            cx.update(|w, cx| {
                input.update(cx, |v, cx| {
                    v.scroll_handle().set_offset(point(px(0.0), px(-600.0)));
                    cx.notify();
                });
                w.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            let view = cx.update(|_, cx| input.read(cx).scroll_handle().bounds());
            assert!(view.size.height > px(0.0));
            let from = point(view.left() + px(16.0), view.top() + view.size.height * 0.5);
            let target_y = map_rule_pos(row, view.top(), view.bottom());
            let out = point(from.x, target_y);
            let m = Modifiers::default();
            cx.simulate_mouse_move(from, None, m);
            cx.simulate_mouse_down(from, Left, m);
            cx.run_until_parked();
            let anchor_head = cx.update(|_, cx| input.read(cx).buf.head);
            cx.simulate_mouse_move(out, Left, m);
            cx.run_until_parked();
            let pre_scroll_head = cx.update(|_, cx| input.read(cx).buf.head);
            let before = cx.update(|_, cx| -input.read(cx).scroll_handle().offset().y);
            if row.want_out.is_some() {
                assert!(frame(cx, row.dt_ms) > 0, "TemplateInput {}: should step on next frame", row.case);
            } else {
                assert_eq!(frame(cx, row.dt_ms), 0, "TemplateInput {}: should not request frame", row.case);
            }
            let after = cx.update(|_, cx| -input.read(cx).scroll_handle().offset().y);
            if row.want_step != 0.0 {
                let mut total = (after - before).abs();
                let mut cur = after;
                for _ in 0..30 {
                    if total >= px(80.0) {
                        break;
                    }
                    if frame(cx, 32) == 0 {
                        break;
                    }
                    let next = cx.update(|_, cx| -input.read(cx).scroll_handle().offset().y);
                    total += (next - cur).abs();
                    cur = next;
                }
                let end_head = cx.update(|_, cx| input.read(cx).buf.head);
                if row.want_step > 0.0 {
                    assert!(
                        end_head > pre_scroll_head && end_head > anchor_head,
                        "TemplateInput {}: selection head {end_head} should pass pre_scroll={pre_scroll_head} (anchor={anchor_head})",
                        row.case
                    );
                } else {
                    assert!(
                        end_head < pre_scroll_head && end_head < anchor_head,
                        "TemplateInput {}: selection head {end_head} should move above pre_scroll={pre_scroll_head} (anchor={anchor_head})",
                        row.case
                    );
                }
            }
            let last_y = cx.update(|_, cx| -input.read(cx).scroll_handle().offset().y);
            cx.simulate_mouse_up(out, Left, Modifiers::default());
            cx.run_until_parked();
            frame(cx, 32);
            assert_eq!(cx.update(|_, cx| -input.read(cx).scroll_handle().offset().y), last_y, "TemplateInput {}: no scroll after mouse up", row.case);
            assert_eq!(frame(cx, 32), 0, "TemplateInput {}: no further frame after mouse up", row.case);
            after - before
        }

        fn empty_view_window_check() {
            // Zero-height Editor and SourceView window entries never request edge frames or scrolls.
            for mode in [Mode::Edit, Mode::Source] {
                let mut app = TestAppContext::single();
                app.update(|cx| cx.set_reduce_motion(true));
                let text: String = (0..40).map(|i| format!("paragraph {i}\n\n")).collect();
                let (ed, cx) = app.add_window_view(move |_, cx| {
                    let mut style = crate::editor::state_tests::test_style();
                    style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
                    Editor::from_text("empty.md".into(), text, None, style, "test-empty", crate::settings::BODY_SIZE_DEFAULT, Default::default(), cx)
                });
                cx.simulate_resize(size(px(600.0), px(0.0)));
                cx.update(|w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(mode, w, cx);
                        e.clear_reading_pin();
                    })
                });
                cx.run_until_parked();
                cx.update(|w, cx| w.draw(cx).clear(cx));
                let (top0, vh) = cx.update(|_, cx| {
                    let e = ed.read(cx);
                    match mode {
                        Mode::Source => {
                            let s = e.modes.source.as_ref().unwrap().read(cx);
                            (s.list.logical_scroll_top(), s.list.viewport_bounds().size.height)
                        }
                        _ => (e.list.logical_scroll_top(), e.list.viewport_bounds().size.height),
                    }
                });
                assert_eq!(vh, px(0.0), "empty-view {mode:?} viewport height is 0");
                drag(cx, point(px(40.0), px(0.0)), point(px(40.0), px(40.0)));
                // Other work may ask for frames here, so look at the held edge itself.
                let edge_held = |cx: &mut VisualTestContext| {
                    cx.update(|_, cx| {
                        let e = ed.read(cx);
                        match mode {
                            Mode::Source => e.modes.source.as_ref().unwrap().read(cx).has_edge_drag(),
                            _ => e.autoscroll.is_some(),
                        }
                    })
                };
                assert!(!edge_held(cx), "empty-view {mode:?}: no edge scroll");
                frame(cx, 16);
                assert!(!edge_held(cx), "empty-view {mode:?}: no edge scroll after a frame");
                let top_after = cx.update(|_, cx| {
                    let e = ed.read(cx);
                    match mode {
                        Mode::Source => e.modes.source.as_ref().unwrap().read(cx).list.logical_scroll_top(),
                        _ => e.list.logical_scroll_top(),
                    }
                });
                assert_eq!(top_after, top0, "empty-view {mode:?}: scroll unchanged");
            }
        }

        /// The drag is on and scrolls the page when the view loses its last pixel: it ends there.
        fn held_while_the_view_shrinks_to_nothing() {
            for mode in [Mode::Edit, Mode::Source] {
                let mut app = TestAppContext::single();
                let text: String = (0..200).map(|i| format!("paragraph {i}\n\n")).collect();
                let (ed, cx) = open_note(&mut app, text, mode);
                let list = pane_list(cx, &ed, mode);
                let view = list.viewport_bounds();
                let from = point(view.left() + px(120.0), view.center().y);
                drag(cx, from, point(from.x, view.bottom() + px(40.0)));
                assert_eq!(pane_drag(cx, &ed, mode), (true, true), "{mode:?}: held past the bottom edge");
                assert!(draw_frame(cx, 16) > 0, "{mode:?}: the page scrolls");
                assert_eq!(pane_drag(cx, &ed, mode), (true, true), "{mode:?}: and goes on");
                cx.simulate_resize(size(px(1000.0), px(0.0)));
                cx.run_until_parked();
                cx.update(|w, cx| w.draw(cx).clear(cx));
                assert_eq!(list.viewport_bounds().size.height, px(0.0), "{mode:?}: no view is left");
                assert!(pane_drag(cx, &ed, mode).0, "{mode:?}: the button is still down");
                let top = list.logical_scroll_top();
                draw_frame(cx, 16);
                assert!(!pane_drag(cx, &ed, mode).1, "{mode:?}: a view without height has no edge");
                draw_frame(cx, 16);
                assert_eq!(list.logical_scroll_top(), top, "{mode:?}: nothing scrolls");
            }
            // A one-line field without width. The template field cannot get there: it keeps a least height.
            let mut app = TestAppContext::single();
            let (_, input, cx) = field(&mut app);
            drag(cx, point(px(80.0), px(8.0)), point(px(300.0), px(8.0)));
            let before = state(cx, &input);
            assert!(frame(cx, 32) > 0, "FindInput: held past the right edge");
            assert!(state(cx, &input).0 > before.0, "FindInput: the text scrolls");
            cx.simulate_resize(size(px(0.0), px(100.0)));
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            let width = input.read_with(cx, |v, _| v.bounds_for_script().expect("FindInput bounds").size.width);
            assert_eq!(width, px(0.0), "FindInput: no width is left");
            assert!(cx.update(|_, cx| input.update(cx, |v, _| super::DragInput::drag(v).is_held())), "FindInput: still held");
            frame(cx, 32);
            assert_eq!(frame(cx, 32), 0, "FindInput: a field without width has no edge");
        }

        fn find_row(row: DragRuleRow) {
            let mut app = TestAppContext::single();
            let (_, input, cx) = field(&mut app);
            cx.update(|w, cx| {
                input.update(cx, |v, cx| {
                    v.select_range(350..350, cx);
                    cx.notify();
                });
                w.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            let view = cx.update(|_, cx| input.read(cx).bounds_for_script().expect("FindInput bounds"));
            let from = view.center();
            let target_x = map_rule_pos(row, view.left(), view.right());
            let out = point(target_x, from.y);
            drag(cx, from, out);
            cx.run_until_parked();
            let before = state(cx, &input);
            let before_target = cx.update(|_, cx| {
                input.update(cx, |v, _| super::DragInput::drag(v).target_x.map(|(_, x)| x))
            });
            if row.want_out.is_some() {
                let ran = frame(cx, row.dt_ms);
                assert!(ran > 0, "FindInput {}: should step on next frame", row.case);
            } else {
                assert_eq!(frame(cx, row.dt_ms), 0, "FindInput {}: inside should not request frame", row.case);
            }
            let after = state(cx, &input);
            let after_target = cx.update(|_, cx| {
                input.update(cx, |v, _| super::DragInput::drag(v).target_x.map(|(_, x)| x))
            });
            if row.want_out.is_some() {
                let (b, a) = (
                    before_target.unwrap_or_else(|| panic!("FindInput {}: missing target_x before step", row.case)),
                    after_target.unwrap_or_else(|| panic!("FindInput {}: missing target_x after step", row.case)),
                );
                let delta = a - b;
                assert!(
                    (delta - px(row.want_step)).abs() <= px(0.5),
                    "FindInput {}: target_x delta={delta:?} want={:?}",
                    row.case,
                    px(row.want_step)
                );
            }
            if row.want_step >= 20.0 {
                assert!(after.0 > before.0, "FindInput {}: cursor should advance right ({before:?} -> {after:?})", row.case);
            } else if row.want_step <= -20.0 {
                assert!(after.0 < before.0, "FindInput {}: cursor should move left ({before:?} -> {after:?})", row.case);
            } else if row.want_step == 0.0 {
                assert_eq!(after.1, before.1, "FindInput {}: scroll unchanged", row.case);
            }
            cx.simulate_mouse_up(out, Left, Modifiers::default());
            cx.run_until_parked();
            frame(cx, 32);
            assert_eq!(state(cx, &input), after, "FindInput {}: no scroll after mouse up", row.case);
            assert_eq!(frame(cx, 32), 0, "FindInput {}: no further frame after mouse up", row.case);
        }

        let dir = TempDir(std::env::temp_dir().join(format!("marklore-edge-split-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let settings_path = dir.0.join("settings.cfg");
        let split_note = dir.0.join("split.md");
        let src_note: String = (0..400).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&split_note, &src_note).unwrap();
        let _guard = SettingsGuard(crate::settings::current());
        let mut split_settings = crate::settings::current();
        split_settings.rich_edit = true;
        split_settings.edit_split = true;
        crate::settings::set(split_settings);

        let note: String = (0..200).map(|i| format!("paragraph line {i}\n\n")).collect();
        let mut table = String::from("| Col A | Col B |\n| --- | --- |\n");
        for r in 0..100 {
            table.push_str(&format!("| row {r} | val {r} |\n"));
        }

        for row in rows {
            if row.max <= row.min {
                assert_eq!(super::edge_overshoot(px(row.pos), px(row.min), px(row.max)), None, "{}", row.case);
                empty_view_window_check();
                held_while_the_view_shrinks_to_nothing();
                continue;
            }
            let want = px(row.want_step);
            let ed_d = editor_row(&note, 0, false, row);
            let tbl_d = editor_row(&table, 0, true, row);
            let src_d = split_source_row(&split_note, &settings_path, row);
            let fld_d = field_row(row);
            find_row(row);
            assert!((ed_d - want).abs() <= px(0.5), "{}: editor={ed_d:?} want={want:?}", row.case);
            assert!((tbl_d - want).abs() <= px(0.5), "{}: table={tbl_d:?} want={want:?}", row.case);
            assert!((src_d - want).abs() <= px(0.5), "{}: split_source={src_d:?} want={want:?}", row.case);
            assert!((fld_d - want).abs() <= px(0.5), "{}: field={fld_d:?} want={want:?}", row.case);
            assert!((ed_d - src_d).abs() <= px(0.5), "{}: editor={ed_d:?} vs split_source={src_d:?}", row.case);
            assert!((ed_d - fld_d).abs() <= px(0.5), "{}: editor={ed_d:?} vs field={fld_d:?}", row.case);
            assert!((src_d - fld_d).abs() <= px(0.5), "{}: split_source={src_d:?} vs field={fld_d:?}", row.case);
        }

        // Wrapped MathInput shows all its text: past its top or bottom the first or last row is
        // selected to the column under the pointer, with no trailing frames.
        {
            let mut app = TestAppContext::single();
            let text = "x+1 ".repeat(120);
            let len = text.len();
            let (math, cx) = app.add_window_view(|_, cx| {
                MathInput::new(WeakEntity::new_invalid(), text, true, font("sans"), px(16.0), Default::default(), cx)
            });
            cx.simulate_resize(size(px(180.0), px(240.0)));
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            drag(cx, point(px(80.0), px(100.0)), point(px(80.0), px(-40.0)));
            assert_eq!(frame(cx, 16), 0, "MathInput grows with content: no edge frame upward");
            // Every glyph is 9.6 px wide here: 80 px is the ninth.
            assert_eq!(cx.update(|_, cx| math.read(cx).buf.head), 8, "MathInput drag above top keeps the column");
            cx.simulate_mouse_move(point(px(-40.0), px(-40.0)), Some(Left), Modifiers::default());
            assert_eq!(cx.update(|_, cx| math.read(cx).buf.head), 0, "MathInput drag past the top left corner selects to start");
            cx.simulate_mouse_up(point(px(-40.0), px(-40.0)), Left, Modifiers::default());
            drag(cx, point(px(80.0), px(100.0)), point(px(900.0), px(900.0)));
            assert_eq!(frame(cx, 16), 0, "MathInput grows with content: no edge frame downward");
            assert_eq!(cx.update(|_, cx| math.read(cx).buf.head), len, "MathInput drag past the bottom right corner selects to end");
            cx.simulate_mouse_up(point(px(900.0), px(900.0)), Left, Modifiers::default());
        }
    }

    /// The paragraph closest to the middle of the view, or the first cell of the
    /// table row there: its block, that row, and its centre. What is painted
    /// lies in a hash table, whose first match is another one in every run and
    /// may leave the screen while the page scrolls.
    fn middle_text(e: &crate::editor::Editor, in_table: bool) -> (usize, usize, Point<Pixels>) {
        let middle = e.effective_drag_viewport().center().y;
        e.painted
            .iter()
            .filter(|(p, _)| match p.cell {
                Some((r, c)) => in_table && r >= 1 && c == 0,
                None => !in_table,
            })
            .map(|(p, (b, _))| (p.block, p.cell.map_or(0, |(r, _)| r), b.center()))
            .min_by_key(|(block, row, at)| ((at.y - middle).abs(), *block, *row))
            .expect("text in the middle of the view")
    }

    #[test]
    fn edge_drag_handles_unmeasured_blocks_above_and_stops_at_bottom() {
        use crate::editor::Editor;
        use crate::modes::Mode;

        fn draw_frame(cx: &mut VisualTestContext, ms: u64) -> usize {
            let ran = frame(cx, ms);
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();
            ran
        }

        for mode in [Mode::Edit, Mode::Source] {
            let text: String = if mode == Mode::Source {
                (0..300).map(|i| format!("line {i}\n")).collect()
            } else {
                (0..300).map(|i| format!("paragraph number {i} with several words.\n\n")).collect()
            };
            let mut app = TestAppContext::single();
            app.update(|cx| cx.set_reduce_motion(true));
            let (ed, cx) = app.add_window_view(move |_, cx| {
                let mut style = crate::editor::state_tests::test_style();
                style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
                Editor::from_text(
                    "long.md".into(),
                    text,
                    None,
                    style,
                    "test-unmeasured",
                    crate::settings::BODY_SIZE_DEFAULT,
                    Default::default(),
                    cx,
                )
            });
            cx.simulate_resize(size(px(1000.0), px(700.0)));
            cx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(mode, w, cx);
                    match mode {
                        Mode::Source => {
                            e.modes.source.as_ref().unwrap().update(cx, |s, cx| {
                                s.list.scroll_to(gpui::ListOffset { item_ix: 200, offset_in_item: px(0.0) });
                                cx.notify();
                            });
                        }
                        _ => {
                            e.clear_reading_pin();
                            e.list.scroll_to(gpui::ListOffset { item_ix: 200, offset_in_item: px(0.0) });
                            cx.notify();
                        }
                    }
                });
            });
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();

            // Nothing is laid out beyond the view and nothing measured in idle frames,
            // and what was measured is forgotten: each row that comes in at the top is
            // met without a height, as after a jump into a long note.
            let list = pane_list(cx, &ed, mode);
            cx.update(|w, cx| {
                w.set_scroll_layers(false);
                list.pause_idle_measure(true);
                list.set_overdraw(px(0.0));
                crate::scrollbar::forget_heights(&list);
                list.scroll_to(gpui::ListOffset { item_ix: 200, offset_in_item: px(0.0) });
                ed.update(cx, |e, cx| {
                    e.clear_reading_pin();
                    if let Some(src) = &e.modes.source {
                        src.update(cx, |_, cx| cx.notify());
                    }
                    cx.notify();
                });
                w.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            let (from, view) = cx.update(|_, cx| {
                let e = ed.read(cx);
                match mode {
                    Mode::Source => {
                        let s = e.modes.source.as_ref().unwrap().read(cx);
                        let view = s.list.viewport_bounds();
                        (point(view.left() + px(100.0), view.top() + px(120.0)), view)
                    }
                    _ => (middle_text(e, false).2, e.effective_drag_viewport()),
                }
            });
            let top0 = list.logical_scroll_top();
            assert_eq!((top0.item_ix, top0.offset_in_item), (200, px(0.0)), "{mode:?}: setup scrolled to middle");
            assert!(list.item_span(199).is_none(), "{mode:?}: the row above the view has no height yet");
            drag(cx, from, point(from.x, view.top() - px(200.0)));
            assert!(
                cx.update(|_, cx| {
                    let e = ed.read(cx);
                    match mode {
                        Mode::Source => e.modes.source.as_ref().unwrap().read(cx).is_dragging(),
                        _ => e.dragging,
                    }
                }),
                "{mode:?}: upward setup dragging"
            );
            // Frames that went into a row without a height; the first one starts right below it.
            let mut unmeasured_met = 0usize;
            for i in 0..25 {
                let top = list.logical_scroll_top().item_ix;
                let unmeasured = top > 0 && list.item_span(top - 1).is_none();
                draw_frame(cx, 16);
                let went_up = list.logical_scroll_top().item_ix < top;
                if i == 0 {
                    assert!(unmeasured && went_up, "{mode:?}: the first step goes into the row without a height");
                }
                unmeasured_met += usize::from(unmeasured && went_up);
            }
            assert!(
                unmeasured_met >= 5,
                "{mode:?}: upward drag must keep moving through rows without a height (met {unmeasured_met}, top={:?})",
                list.logical_scroll_top()
            );
            cx.simulate_mouse_up(point(from.x, view.top() - px(200.0)), Left, Modifiers::default());
            cx.run_until_parked();
            list.set_overdraw(px(crate::scrollbar::OVERDRAW));
            list.pause_idle_measure(false);

            // Jump near bottom with last item still off-screen, drag past bottom -> reaches last line and settles.
            cx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    match mode {
                        Mode::Source => {
                            e.modes.source.as_ref().unwrap().update(cx, |s, cx| {
                                s.list.scroll_to(gpui::ListOffset { item_ix: 240, offset_in_item: px(0.0) });
                                cx.notify();
                            });
                        }
                        _ => {
                            e.clear_reading_pin();
                            e.list.scroll_to(gpui::ListOffset { item_ix: 240, offset_in_item: px(0.0) });
                            cx.notify();
                        }
                    }
                });
                w.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            let (from2, last_ix, last_hidden_before) = cx.update(|_, cx| {
                let e = ed.read(cx);
                match mode {
                    Mode::Source => {
                        let s = e.modes.source.as_ref().unwrap().read(cx);
                        let v = s.list.viewport_bounds();
                        let last = s.list.item_count() - 1;
                        let hidden = s.list.bounds_for_item(last).is_none_or(|b| b.bottom() > v.bottom() + px(1.0));
                        (point(v.left() + px(100.0), v.top() + px(120.0)), last, hidden)
                    }
                    _ => {
                        let v = e.effective_drag_viewport();
                        let last = e.list.item_count() - 1;
                        let hidden = e.list.bounds_for_item(last).is_none_or(|b| b.bottom() > v.bottom() + px(1.0));
                        (middle_text(e, false).2, last, hidden)
                    }
                }
            });
            assert!(last_hidden_before, "{mode:?}: setup must start with last item {last_ix} off-screen");
            drag(cx, from2, point(from2.x, view.bottom() + px(200.0)));
            assert!(
                cx.update(|_, cx| {
                    let e = ed.read(cx);
                    match mode {
                        Mode::Source => e.modes.source.as_ref().unwrap().read(cx).is_dragging(),
                        _ => e.dragging,
                    }
                }),
                "{mode:?}: bottom setup dragging"
            );
            // What is left to scroll: the rows from item 240 on, all as tall as the next one,
            // and at most a view of room below the last. Twice the frames the rule's step
            // needs for that is the bound.
            let row_h = list.bounds_for_item(241).expect("the row after the first one shown").size.height;
            let left = row_h * (last_ix + 1 - 240) as f32 + view.size.height;
            let frames = (left / super::step(px(200.0), 0.032)).ceil() as usize;
            let mut settled = false;
            for _ in 0..frames * 2 {
                let ran = draw_frame(cx, 32);
                let edge_active = cx.update(|_, cx| {
                    let e = ed.read(cx);
                    match mode {
                        Mode::Source => e.modes.source.as_ref().unwrap().read(cx).has_edge_drag(),
                        _ => e.autoscroll.is_some(),
                    }
                });
                if !edge_active && ran == 0 {
                    settled = true;
                    break;
                }
            }
            assert!(settled, "{mode:?}: bottom edge drag still asks for frames after {} of them", frames * 2);
            let reached_last = cx.update(|_, cx| {
                let e = ed.read(cx);
                match mode {
                    Mode::Source => {
                        let s = e.modes.source.as_ref().unwrap().read(cx);
                        let v = s.list.viewport_bounds();
                        s.list.bounds_for_item(last_ix).is_some_and(|b| b.bottom() <= v.bottom() + px(1.0))
                    }
                    _ => {
                        let v = e.effective_drag_viewport();
                        e.list.bounds_for_item(last_ix).is_some_and(|b| b.bottom() <= v.bottom() + px(1.0))
                    }
                }
            });
            assert!(reached_last, "{mode:?}: bottom drag settled before reaching last item {last_ix}");
        }
    }

    #[test]
    fn drag_ends_on_all_six_triggers_in_editor_source_and_fields() {
        use crate::editor::Editor;
        use crate::modes::Mode;

        for trigger in ["mouse_up", "move_no_button", "blur", "deactivate", "replace", "escape"] {
            for mode in [Mode::Edit, Mode::Source] {
                let text: String = if mode == Mode::Source {
                    (0..200).map(|i| format!("line {i}\n")).collect()
                } else {
                    (0..200).map(|i| format!("paragraph {i} body text\n\n")).collect()
                };
                let mut app = TestAppContext::single();
                app.update(|cx| {
                    cx.set_reduce_motion(true);
                    crate::editor::bind_keys(cx);
                    crate::find::bind_keys(cx);
                });
                let (ed, cx) = app.add_window_view(move |_, cx| {
                    let mut style = crate::editor::state_tests::test_style();
                    style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
                    Editor::from_text(
                        "end.md".into(),
                        text,
                        None,
                        style,
                        "test-end",
                        crate::settings::BODY_SIZE_DEFAULT,
                        Default::default(),
                        cx,
                    )
                });
                cx.simulate_resize(size(px(1000.0), px(700.0)));
                cx.update(|w, cx| {
                    // A window in the back is told nothing about its focus.
                    w.activate_window();
                    ed.update(cx, |e, cx| {
                        e.set_mode(mode, w, cx);
                        if trigger == "escape" {
                            e.open_find(w, cx);
                            if mode == Mode::Source {
                                let pane = e.modes.source.as_ref().unwrap().read(cx).focus.clone();
                                w.focus(&pane, cx);
                            } else {
                                w.focus(&e.focus, cx);
                            }
                        }
                    });
                });
                cx.run_until_parked();
                cx.update(|w, cx| w.draw(cx).clear(cx));
                cx.run_until_parked();

                let (from, out) = cx.update(|_, cx| {
                    let e = ed.read(cx);
                    match mode {
                        Mode::Source => {
                            let s = e.modes.source.as_ref().unwrap().read(cx);
                            let v = s.list.viewport_bounds();
                            let from = point(v.left() + px(100.0), v.top() + px(120.0));
                            (from, point(from.x, v.bottom() + px(80.0)))
                        }
                        _ => {
                            let v = e.effective_drag_viewport();
                            let from = middle_text(e, false).2;
                            (from, point(from.x, v.bottom() + px(80.0)))
                        }
                    }
                });
                drag(cx, from, out);
                frame(cx, 16);
                cx.update(|w, cx| w.draw(cx).clear(cx));
                assert!(
                    cx.update(|_, cx| {
                        let e = ed.read(cx);
                        match mode {
                            Mode::Source => e.modes.source.as_ref().unwrap().read(cx).is_dragging(),
                            _ => e.dragging,
                        }
                    }),
                    "{mode:?}/{trigger}: setup dragging (from={from:?} out={out:?})"
                );
                match trigger {
                    "mouse_up" => cx.simulate_mouse_up(out, Left, Modifiers::default()),
                    "move_no_button" => cx.simulate_mouse_move(out, None, Modifiers::default()),
                    "blur" => cx.update(|w, cx| w.blur(cx)),
                    "deactivate" => cx.deactivate_window(),
                    "replace" => cx.update(|_, cx| {
                        ed.update(cx, |e, cx| {
                            if mode == Mode::Source {
                                e.modes.source.as_ref().unwrap().update(cx, |s, cx| s.set_text("replaced\n".repeat(200), cx));
                            } else {
                                e.replace_whole_document_text(&"replaced paragraph\n\n".repeat(200), cx);
                            }
                        });
                    }),
                    _ => cx.simulate_keystrokes("escape"),
                }
                cx.run_until_parked();
                cx.update(|w, cx| w.draw(cx).clear(cx));
                cx.run_until_parked();
                let stopped = cx.update(|_, cx| {
                    let e = ed.read(cx);
                    match mode {
                        Mode::Source => {
                            let s = e.modes.source.as_ref().unwrap().read(cx);
                            (!s.is_dragging(), !s.has_edge_drag(), e.find.is_some())
                        }
                        _ => (!e.dragging, e.autoscroll.is_none(), e.find.is_some()),
                    }
                });
                assert!(stopped.0 && stopped.1, "{mode:?}/{trigger}: drag not cleared ({stopped:?})");
                if trigger == "escape" {
                    assert!(stopped.2, "{mode:?}/escape: Esc that ended drag must leave find bar open");
                }
            }
        }

        // Escape on FindInput stops drag without emitting Cancel.
        {
            let mut app = TestAppContext::single();
            app.update(|cx| crate::find::bind_keys(cx));
            let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
            let c_flag = cancelled.clone();
            let (host, cx) = app.add_window_view(move |_, cx| {
                Host(Some(cx.new(|cx| {
                    let c_flag = c_flag.clone();
                    crate::find::FindInput::new_standalone(
                        "esc-drag",
                        "FindInput",
                        "",
                        crate::editor::state_tests::test_style(),
                        std::rc::Rc::new(move |ev, _, _| {
                            if matches!(ev, crate::find::FindInputEvent::Cancel) {
                                c_flag.set(true);
                            }
                        }),
                        cx,
                    )
                })))
            });
            let input = cx.update(|w, cx| {
                w.set_script_active(true);
                let input = host.read(cx).0.clone().unwrap();
                input.update(cx, |v, cx| {
                    v.set_text(&"abcdef".repeat(80), cx);
                    v.select_range(0..0, cx);
                });
                input
            });
            cx.run_until_parked();
            drag(cx, point(px(32.0), px(8.0)), point(px(320.0), px(8.0)));
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(!cancelled.get(), "FindInput: Esc ending drag must not emit Cancel");
            let stopped = state(cx, &input);
            frame(cx, 32);
            assert_eq!(state(cx, &input), stopped, "FindInput: Esc ending drag stops scrolling");
            assert_eq!(frame(cx, 32), 0, "FindInput: Esc ending drag stops frames");
            let _ = input;
        }

        // Escape and move_no_button on MathInput stop drag without closing the input.
        {
            let mut app = TestAppContext::single();
            app.update(|cx| crate::mathpop::bind_keys(cx));
            let text = "x+1".repeat(120);
            let (math, cx) = app.add_window_view(|_, cx| {
                MathInput::new(WeakEntity::new_invalid(), text, false, font("sans"), px(16.0), Default::default(), cx)
            });
            cx.simulate_resize(size(px(180.0), px(240.0)));
            cx.run_until_parked();
            drag(cx, point(px(80.0), px(12.0)), point(px(-160.0), px(12.0)));
            assert!(cx.update(|_, cx| math.update(cx, |v, _| super::DragInput::drag(v).held.is_some())));
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.update(|_, cx| math.update(cx, |v, _| super::DragInput::drag(v).held.is_none())), "MathInput: Esc stopped drag");
            drag(cx, point(px(80.0), px(12.0)), point(px(-160.0), px(12.0)));
            assert!(cx.update(|_, cx| math.update(cx, |v, _| super::DragInput::drag(v).held.is_some())));
            cx.simulate_mouse_move(point(px(-160.0), px(12.0)), None, Modifiers::default());
            cx.run_until_parked();
            assert!(cx.update(|_, cx| math.update(cx, |v, _| super::DragInput::drag(v).held.is_none())), "MathInput: move_no_button stopped drag");
        }

        // Escape and set_text (replace) on TemplateInput stop drag and frames.
        {
            let mut app = TestAppContext::single();
            let (input, cx) = app.add_window_view(|_, cx| {
                TemplateInput::new(WeakEntity::new_invalid(), "row\n".repeat(80), font("sans"), cx)
            });
            cx.simulate_resize(size(px(180.0), px(240.0)));
            cx.run_until_parked();
            drag(cx, point(px(16.0), px(24.0)), point(px(16.0), px(320.0)));
            assert!(cx.update(|_, cx| input.update(cx, |v, _| super::DragInput::drag(v).held.is_some())));
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.update(|_, cx| input.update(cx, |v, _| super::DragInput::drag(v).held.is_none())), "TemplateInput: Esc stopped drag");
            let stopped_y = cx.update(|_, cx| input.read(cx).scroll_handle().offset().y);
            frame(cx, 32);
            assert_eq!(cx.update(|_, cx| input.read(cx).scroll_handle().offset().y), stopped_y, "TemplateInput: Esc stops scrolling");
            assert_eq!(frame(cx, 32), 0, "TemplateInput: Esc stops frames");
            drag(cx, point(px(16.0), px(24.0)), point(px(16.0), px(320.0)));
            assert!(cx.update(|_, cx| input.update(cx, |v, _| super::DragInput::drag(v).held.is_some())));
            cx.update(|_, cx| input.update(cx, |v, cx| v.set_text("row\n".repeat(80), cx)));
            cx.run_until_parked();
            assert!(cx.update(|_, cx| input.update(cx, |v, _| super::DragInput::drag(v).held.is_none())), "TemplateInput: set_text stopped drag even with identical text");
            let replaced_y = cx.update(|_, cx| input.read(cx).scroll_handle().offset().y);
            frame(cx, 32);
            assert_eq!(cx.update(|_, cx| input.read(cx).scroll_handle().offset().y), replaced_y, "TemplateInput: set_text stops scrolling");
            assert_eq!(frame(cx, 32), 0, "TemplateInput: set_text stops frames");
        }
    }

    #[test]
    fn source_typing_and_ime_end_edge_drag_completely() {
        use crate::editor::Editor;
        use crate::modes::Mode;
        use gpui::EntityInputHandler;

        for kind in ["replace_text", "replace_and_mark"] {
            let text: String = (0..200).map(|i| format!("line {i} content\n")).collect();
            let mut app = TestAppContext::single();
            app.update(|cx| {
                cx.set_reduce_motion(true);
                crate::editor::bind_keys(cx);
                crate::find::bind_keys(cx);
            });
            let (ed, cx) = app.add_window_view(move |_, cx| {
                let mut style = crate::editor::state_tests::test_style();
                style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
                Editor::from_text("src-ime.md".into(), text, None, style, "test-src-ime", crate::settings::BODY_SIZE_DEFAULT, Default::default(), cx)
            });
            cx.simulate_resize(size(px(1000.0), px(700.0)));
            cx.update(|w, cx| {
                w.activate_window();
                ed.update(cx, |e, cx| {
                    e.set_mode(Mode::Source, w, cx);
                    e.open_find(w, cx);
                    let f = e.modes.source.as_ref().unwrap().read(cx).focus.clone();
                    w.focus(&f, cx);
                });
            });
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            let (from, out) = cx.update(|_, cx| {
                let s = ed.read(cx).modes.source.as_ref().unwrap().read(cx);
                let v = s.list.viewport_bounds();
                let from = point(v.left() + px(100.0), v.top() + px(120.0));
                (from, point(from.x, v.bottom() + px(80.0)))
            });
            drag(cx, from, out);
            frame(cx, 16);
            assert!(cx.update(|_, cx| {
                let s = ed.read(cx).modes.source.as_ref().unwrap().read(cx);
                s.is_dragging() && s.has_edge_drag()
            }), "{kind}: setup edge drag active");
            cx.update(|w, cx| {
                let src = ed.read(cx).modes.source.clone().unwrap();
                src.update(cx, |s, cx| {
                    if kind == "replace_text" {
                        EntityInputHandler::replace_text_in_range(s, None, "x", w, cx);
                    } else {
                        EntityInputHandler::replace_and_mark_text_in_range(s, None, "p", None, w, cx);
                    }
                });
            });
            cx.run_until_parked();
            assert!(cx.update(|_, cx| {
                let s = ed.read(cx).modes.source.as_ref().unwrap().read(cx);
                !s.is_dragging() && !s.has_edge_drag()
            }), "{kind}: typing/IME cleared both dragging and edge_drag");
            if kind == "replace_text" {
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                assert!(cx.update(|_, cx| ed.read(cx).find.is_none()), "replace_text: subsequent Escape closes find bar");
            }
        }
    }

    #[test]
    fn source_press_reveal_cancelled_when_drag_starts() {
        use crate::editor::Editor;
        use crate::modes::Mode;

        let text: String = (0..200).map(|i| format!("source line {i} text\n")).collect();
        let mut app = TestAppContext::single();
        app.update(|cx| cx.set_reduce_motion(true));
        let (ed, cx) = app.add_window_view(move |_, cx| {
            let mut style = crate::editor::state_tests::test_style();
            style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
            Editor::from_text("src-reveal.md".into(), text, None, style, "test-src-reveal", crate::settings::BODY_SIZE_DEFAULT, Default::default(), cx)
        });
        cx.simulate_resize(size(px(1000.0), px(700.0)));
        cx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(Mode::Source, w, cx);
                e.modes.source.as_ref().unwrap().update(cx, |s, cx| {
                    s.list.scroll_to(gpui::ListOffset { item_ix: 80, offset_in_item: px(0.0) });
                    cx.notify();
                });
            });
        });
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));
        let (view, top0) = cx.update(|_, cx| {
            let s = ed.read(cx).modes.source.as_ref().unwrap().read(cx);
            (s.drag_viewport(), s.list.logical_scroll_top())
        });
        // Press near the bottom margin (sets reveal=true), then drag up before drawing.
        let near_bottom = point(view.left() + px(100.0), view.bottom() - px(8.0));
        let higher = point(view.left() + px(100.0), view.top() + px(120.0));
        let m = Modifiers::default();
        cx.simulate_mouse_move(near_bottom, None, m);
        // Both in one update: the window draws again as soon as an update ends.
        cx.update(|w, cx| {
            w.dispatch_event(
                gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button: Left,
                    position: near_bottom,
                    modifiers: m,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            w.dispatch_event(
                gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position: higher,
                    pressed_button: Some(Left),
                    modifiers: m,
                }),
                cx,
            );
        });
        // The selection follows the pointer once a frame.
        frame(cx, 16);
        cx.update(|w, cx| w.draw(cx).clear(cx));
        cx.run_until_parked();
        let src = cx.update(|_, cx| ed.read(cx).modes.source.clone().unwrap());
        let (dragging, selected, top_after) =
            src.read_with(cx, |s, _| (s.is_dragging(), s.buf.has_sel(), s.list.logical_scroll_top()));
        assert!(dragging && selected, "the press and the move began a drag");
        assert_eq!(top_after, top0, "press reveal must be cancelled once drag starts");
        cx.simulate_mouse_up(higher, Left, m);
        cx.run_until_parked();

        // The same press without a drag does bring its line in from the margin.
        cx.update(|w, cx| {
            src.update(cx, |s, cx| {
                s.list.scroll_to(top0);
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        assert_eq!(src.read_with(cx, |s, _| s.list.logical_scroll_top()), top0);
        cx.simulate_mouse_move(near_bottom, None, m);
        cx.simulate_mouse_down(near_bottom, Left, m);
        cx.update(|w, cx| w.draw(cx).clear(cx));
        cx.run_until_parked();
        assert_ne!(
            src.read_with(cx, |s, _| s.list.logical_scroll_top()),
            top0,
            "a press alone brings its line in from the margin"
        );
        cx.simulate_mouse_up(near_bottom, Left, m);
    }

    /// Where the selection's end is: block and offset, or the offset in the source.
    fn head(cx: &mut VisualTestContext, ed: &Entity<crate::editor::Editor>, mode: crate::modes::Mode) -> (usize, usize) {
        ed.read_with(cx, |e, cx| match mode {
            crate::modes::Mode::Source => (0, e.modes.source.as_ref().unwrap().read(cx).buf.head),
            _ => (e.caret.path.block, e.caret.at),
        })
    }

    /// Rare 2: a move the window has not drawn yet belongs to the drag that ends there.
    #[test]
    fn a_move_not_drawn_yet_counts_when_escape_ends_the_drag() {
        use crate::modes::Mode;

        fn dragged(mode: Mode, drawn: bool) -> ((usize, usize), (usize, usize)) {
            let mut app = TestAppContext::single();
            let text: String = (0..60).map(|i| format!("paragraph number {i} with several words.\n\n")).collect();
            let (ed, cx) = open_note(&mut app, text, mode);
            let view = pane_list(cx, &ed, mode).viewport_bounds();
            let from = match mode {
                Mode::Source => point(view.left() + px(120.0), view.center().y),
                _ => ed.read_with(cx, |e, _| middle_text(e, false).2),
            };
            let to = point(from.x, view.top() + px(120.0));
            let m = Modifiers::default();
            cx.simulate_mouse_move(from, None, m);
            cx.simulate_mouse_down(from, Left, m);
            cx.run_until_parked();
            assert!(pane_drag(cx, &ed, mode).0, "{mode:?}: the press begins a drag");
            let pressed = head(cx, &ed, mode);
            let moved = gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                position: to,
                pressed_button: Some(Left),
                modifiers: m,
            });
            let escape = gpui::Keystroke::parse("escape").unwrap();
            if drawn {
                cx.update(|w, cx| {
                    w.dispatch_event(moved, cx);
                });
                // The selection follows the pointer once a frame.
                frame(cx, 16);
                cx.update(|w, cx| w.draw(cx).clear(cx));
                assert!(head(cx, &ed, mode) < pressed, "{mode:?}: drawn move applied before Esc");
                cx.update(|w, cx| {
                    w.dispatch_keystroke(escape, cx);
                });
            } else {
                // Both in one update: the window draws again as soon as an update ends.
                cx.update(|w, cx| {
                    w.dispatch_event(moved, cx);
                    w.dispatch_keystroke(escape, cx);
                });
            }
            cx.run_until_parked();
            assert!(!pane_drag(cx, &ed, mode).0, "{mode:?}: Esc ends the drag");
            (pressed, head(cx, &ed, mode))
        }

        for mode in [Mode::Edit, Mode::Source] {
            let (pressed, end) = dragged(mode, true);
            assert!(end < pressed, "{mode:?}: the drag selects upwards ({pressed:?} -> {end:?})");
            assert_eq!(dragged(mode, false), (pressed, end), "{mode:?}: the last move counts, drawn or not");
        }

        // Point 2: first step over the edge ended before the next frame still counts.
        for via_esc in [true, false] {
            let mut app = TestAppContext::single();
            let text: String = (0..60).map(|i| format!("paragraph number {i} with several words.\n\n")).collect();
            let (ed, cx) = open_note(&mut app, text, Mode::Edit);
            let view = pane_list(cx, &ed, Mode::Edit).viewport_bounds();
            let from = ed.read_with(cx, |e, _| middle_text(e, false).2);
            let over_top = point(from.x, view.top() - px(40.0));
            let m = Modifiers::default();
            cx.simulate_mouse_move(from, None, m);
            cx.simulate_mouse_down(from, Left, m);
            cx.run_until_parked();
            let pressed = head(cx, &ed, Mode::Edit);
            let escape = gpui::Keystroke::parse("escape").unwrap();
            cx.update(|w, cx| {
                w.dispatch_event(gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position: over_top, pressed_button: Some(Left), modifiers: m,
                }), cx);
                if via_esc {
                    w.dispatch_keystroke(escape, cx);
                } else {
                    w.dispatch_event(gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                        position: over_top, pressed_button: None, modifiers: m,
                    }), cx);
                }
            });
            cx.run_until_parked();
            assert!(!pane_drag(cx, &ed, Mode::Edit).0, "edge drag ended (via_esc={via_esc})");
            let end = head(cx, &ed, Mode::Edit);
            assert!(end < pressed, "first step over edge counted (via_esc={via_esc}): {pressed:?} -> {end:?}");
        }
    }

    #[test]
    fn source_right_click_and_mode_tab_text_changes_finish_pending_drag() {
        use crate::modes::Mode;
        use gpui::MouseButton::{Left, Right};
        let text: String = (0..60).map(|i| format!("paragraph number {i} with several words.\n\n")).collect();
        let m = Modifiers::default();

        // Rare 1: right-click or opening Source ctx menu while a Source drag has an undrawn move
        // must not re-enter Editor::update.
        for direct_menu in [false, true] {
            let mut app = TestAppContext::single();
            let (ed, cx) = open_note(&mut app, text.clone(), Mode::Source);
            let view = pane_list(cx, &ed, Mode::Source).viewport_bounds();
            let from = point(view.left() + px(120.0), view.center().y);
            let to = point(from.x, view.top() + px(120.0));
            cx.simulate_mouse_move(from, None, m);
            cx.simulate_mouse_down(from, Left, m);
            cx.run_until_parked();
            let pressed = head(cx, &ed, Mode::Source);
            cx.update(|w, cx| {
                w.dispatch_event(gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position: to, pressed_button: Some(Left), modifiers: m,
                }), cx);
                if direct_menu {
                    ed.update(cx, |e, cx| e.open_source_ctx_menu(to, w, cx));
                } else {
                    w.dispatch_event(gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                        button: Right, position: to, modifiers: m, click_count: 1, first_mouse: false,
                    }), cx);
                }
            });
            cx.run_until_parked();
            assert!(!pane_drag(cx, &ed, Mode::Source).0, "Rare 1: Source drag ended (direct={direct_menu})");
            assert!(head(cx, &ed, Mode::Source) < pressed, "Rare 1: pending move kept (direct={direct_menu})");
        }

        // Point 4: Read->Edit mode switch, leave_tab, and apply_document_text finish pending drag.
        for case in 0..3 {
            let mut app = TestAppContext::single();
            let start_mode = if case == 0 { Mode::Read } else { Mode::Edit };
            let (ed, cx) = open_note(&mut app, text.clone(), start_mode);
            let view = pane_list(cx, &ed, start_mode).viewport_bounds();
            let from = ed.read_with(cx, |e, _| middle_text(e, false).2);
            let to = point(from.x, view.top() + px(120.0));
            cx.simulate_mouse_move(from, None, m);
            cx.simulate_mouse_down(from, Left, m);
            cx.run_until_parked();
            let pressed = head(cx, &ed, start_mode);
            let reload = text.clone();
            cx.update(|w, cx| {
                w.dispatch_event(gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position: to, pressed_button: Some(Left), modifiers: m,
                }), cx);
                ed.update(cx, |e, cx| match case {
                    0 => e.set_mode(Mode::Edit, w, cx),
                    1 => e.leave_tab(w, cx),
                    _ => e.apply_document_text(reload, false, cx),
                });
            });
            cx.run_until_parked();
            assert!(!pane_drag(cx, &ed, Mode::Edit).0, "Point 4 case {case}: drag ended");
            assert!(head(cx, &ed, Mode::Edit) < pressed, "Point 4 case {case}: pending move applied");
        }
    }

    #[test]
    fn editor_edge_drag_samples_latest_x_before_paint_and_resumes_when_page_grows() {
        use crate::editor::Editor;
        use crate::modes::Mode;

        // Rare 4: moving horizontally while outside the bottom edge before paint samples the latest X.
        {
            // One paragraph of many lines: the edge never falls into a gap between blocks.
            let text = "alpha beta gamma delta epsilon zeta ".repeat(400);
            let mut app = TestAppContext::single();
            app.update(|cx| cx.set_reduce_motion(true));
            let (ed, cx) = app.add_window_view(move |_, cx| {
                let mut style = crate::editor::state_tests::test_style();
                style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
                Editor::from_text("rare4.md".into(), text, None, style, "test-rare4", crate::settings::BODY_SIZE_DEFAULT, Default::default(), cx)
            });
            cx.simulate_resize(size(px(1000.0), px(700.0)));
            cx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(Mode::Edit, w, cx);
                    e.clear_reading_pin();
                    e.list.scroll_to(gpui::ListOffset { item_ix: 0, offset_in_item: px(600.0) });
                    cx.notify();
                });
            });
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            let view = cx.update(|_, cx| ed.read(cx).effective_drag_viewport());
            let from = view.center();
            let left_out = point(view.left() + px(24.0), view.bottom() + px(80.0));
            let right_out = point(view.left() + px(260.0), view.bottom() + px(80.0));
            // Control: step and draw at left_out.
            drag(cx, from, left_out);
            frame(cx, 16);
            cx.update(|w, cx| w.draw(cx).clear(cx));
            let left_at = cx.update(|_, cx| ed.read(cx).caret.at);
            cx.simulate_mouse_up(left_out, Left, Modifiers::default());
            cx.run_until_parked();
            // Test: drag at left_out, step frame (queues pending_drag_sample), move to right_out BEFORE draw.
            cx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.clear_reading_pin();
                    e.anchor = None;
                    e.list.scroll_to(gpui::ListOffset { item_ix: 0, offset_in_item: px(600.0) });
                    cx.notify();
                });
                w.draw(cx).clear(cx);
            });
            drag(cx, from, left_out);
            cx.executor().advance_clock(Duration::from_millis(16));
            // Both in one update: the window draws again as soon as an update ends.
            cx.update(|w, cx| {
                w.simulate_next_frame(cx);
                assert!(ed.read(cx).drag_state().pending_drag_sample.is_some(), "Rare 4: a sample waits for the draw");
                w.dispatch_event(
                    gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                        position: right_out,
                        pressed_button: Some(Left),
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
            });
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();
            let right_at = cx.update(|_, cx| ed.read(cx).caret.at);
            assert!(right_at > left_at, "Rare 4: pending sample used latest X ({left_at} -> {right_at})");
            cx.simulate_mouse_up(right_out, Left, Modifiers::default());
        }

        // Rare 5: a drag parked at the end goes on once there is room again.
        {
            let text: String = (0..60).map(|i| format!("paragraph number {i} for growth test.\n\n")).collect();
            let mut app = TestAppContext::single();
            let (ed, cx) = open_note(&mut app, text, Mode::Edit);
            cx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.list.scroll_to(gpui::ListOffset { item_ix: 50, offset_in_item: px(0.0) });
                    cx.notify();
                });
                w.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            let (from, view) = ed.read_with(cx, |e, _| (middle_text(e, false).2, e.effective_drag_viewport()));
            let out = point(from.x, view.bottom() + px(80.0));

            /// Runs frames until the drag has no way to go and asks for none: where the
            /// selection ends then.
            fn park(cx: &mut VisualTestContext, ed: &Entity<Editor>, what: &str) -> usize {
                for _ in 0..80 {
                    let ran = frame(cx, 32);
                    cx.update(|w, cx| w.draw(cx).clear(cx));
                    if ran == 0 && ed.read_with(cx, |e, _| e.autoscroll.is_none()) {
                        return ed.read_with(cx, |e, _| {
                            assert!(e.dragging && e.drag_state().edge_track.is_parked(), "{what}: held at the end");
                            e.caret.path.block
                        });
                    }
                }
                panic!("{what}: the drag still asks for frames");
            }

            /// The page is laid out anew already. One frame then moves it by no more than the
            /// rule's step, takes the selection's end off the last block, and the drag goes on to
            /// the end and stops there.
            fn goes_on(cx: &mut VisualTestContext, ed: &Entity<Editor>, out: Point<Pixels>, last: usize, what: &str) {
                cx.run_until_parked();
                let (row, y0, step) = ed.read_with(cx, |e, _| {
                    let view = e.effective_drag_viewport();
                    let row = e.list.logical_scroll_top().item_ix + 3;
                    let past = super::edge_overshoot(out.y, view.top(), view.bottom()).expect("held past the edge");
                    let y = e.list.bounds_for_item(row).expect("a row on screen").top();
                    (row, y, super::step(past, 0.032))
                });
                assert!(frame(cx, 32) > 0, "{what}: a frame is asked for");
                cx.update(|w, cx| w.draw(cx).clear(cx));
                let (y1, head) = ed.read_with(cx, |e, _| {
                    (e.list.bounds_for_item(row).expect("the row still on screen").top(), e.caret.path.block)
                });
                let moved = y0 - y1;
                assert!(moved > px(1.0) && moved <= step + px(1.0), "{what}: one step of {step:?}, not {moved:?}");
                assert!(head < last, "{what}: the selection ends at the edge of the view ({head} of {last})");
                assert_eq!(park(cx, ed, what), last, "{what}: and at the end of the note at last");
                let top = ed.read_with(cx, |e, _| e.list.logical_scroll_top());
                assert_eq!(frame(cx, 32), 0, "{what}: nothing more is asked for");
                assert_eq!(ed.read_with(cx, |e, _| e.list.logical_scroll_top()), top, "{what}: nothing moves");
            }

            fn letters(cx: &mut VisualTestContext, ed: &Entity<Editor>, size: u16) {
                cx.update(|w, cx| {
                    ed.update(cx, |e, cx| e.take_body_size(size, cx));
                    w.draw(cx).clear(cx);
                });
            }

            drag(cx, from, out);
            let last = park(cx, &ed, "first");
            let small = ed.read_with(cx, |e, _| e.body_size);
            let large = crate::settings::BODY_SIZE_MAX;
            letters(cx, &ed, large);
            goes_on(cx, &ed, out, last, "the page grew");
            // Rare 1: smaller and then as high as it was when the drag stopped.
            letters(cx, &ed, small);
            assert_eq!(park(cx, &ed, "the page shrank"), last);
            letters(cx, &ed, large);
            goes_on(cx, &ed, out, last, "the page grew back");
            // Rare 1: as much page as before in less of a view.
            cx.simulate_resize(size(px(1000.0), px(200.0)));
            cx.update(|w, cx| w.draw(cx).clear(cx));
            goes_on(cx, &ed, out, last, "the view shrank");
            cx.simulate_mouse_up(out, Left, Modifiers::default());
        }
    }
}
