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
    held: Option<[Subscription; 2]>,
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

impl Drag {
    pub(crate) fn start<T: DragInput>(&mut self, focus: &gpui::FocusHandle, window: &mut Window, cx: &mut Context<T>) {
        self.held = Some([
            cx.on_blur(focus, window, |v, _, _| v.drag().stop()),
            cx.observe_window_activation(window, |v, w, _| {
                if !w.is_window_active() {
                    v.drag().stop();
                }
            }),
        ]);
    }

    pub(crate) fn stop(&mut self) {
        self.held = None;
        self.outside = None;
        self.target_x = None;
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

/// Checks or steps a `ListState` for a held drag at `pos_y` against `view`.
/// Calls `before_scroll` right before scrolling when `seconds > 0.0`.
pub(crate) fn step_list_edge(
    list: &gpui::ListState,
    view: Bounds<Pixels>,
    pos_y: Pixels,
    seconds: f32,
    before_scroll: impl FnOnce(),
) -> EdgeStep {
    let Some(out) = edge_overshoot(pos_y, view.top(), view.bottom()) else {
        return EdgeStep::Inside;
    };
    let up = out < px(0.0);
    if list_at_end(list, up) {
        return EdgeStep::AtEnd;
    }
    let delta = step(out, seconds);
    if delta == px(0.0) {
        return EdgeStep::Wait;
    }
    let before = list.logical_scroll_top();
    before_scroll();
    list.scroll_by(delta);
    let after = list.logical_scroll_top();
    let more = after != before && !list_at_end(list, up);
    EdgeStep::Scrolled { more }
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
/// using the `out / 3` (clamped to `2..=60` px per 16 ms) curve.
pub(crate) fn step(out: Pixels, seconds: f32) -> Pixels {
    let out = f32::from(out);
    if out == 0.0 || seconds <= 0.0 {
        return px(0.0);
    }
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
            div().size_full().child(div().flex().w(px(160.0)).children(self.0.clone()))
        }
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

        fn draw_frame(cx: &mut VisualTestContext, ms: u64) -> usize {
            let ran = frame(cx, ms);
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();
            ran
        }

        fn editor_step(text: &str, mode: Mode, item_ix: usize, is_table: bool, overshoot: Pixels, ms: u64) -> Pixels {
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
            cx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();

            let (from, view) = cx.update(|_, cx| {
                let e = ed.read(cx);
                match mode {
                    Mode::Source => {
                        let s = e.modes.source.as_ref().expect("source view").read(cx);
                        let view = s.list.viewport_bounds();
                        (point(view.left() + px(120.0), view.top() + px(200.0)), view)
                    }
                    _ => {
                        let view = e.effective_drag_viewport();
                        let from = e
                            .painted
                            .iter()
                            .find(|(p, _)| {
                                if is_table {
                                    p.block == item_ix && p.cell == Some((1, 0))
                                } else {
                                    p.block == item_ix && p.cell.is_none()
                                }
                            })
                            .map(|(_, (b, _))| b.center())
                            .expect("drag start painted");
                        (from, view)
                    }
                }
            });
            assert!(view.size.height > px(0.0));
            let out = point(from.x, view.bottom() + overshoot);
            drag(cx, from, out);
            cx.run_until_parked();

            let item_top = |cx: &mut VisualTestContext| {
                cx.update(|_, cx| {
                    let e = ed.read(cx);
                    match mode {
                        Mode::Source => e
                            .modes
                            .source
                            .as_ref()
                            .unwrap()
                            .read(cx)
                            .list
                            .bounds_for_item(item_ix)
                            .expect("source item visible")
                            .top(),
                        _ => e
                            .list
                            .bounds_for_item(item_ix)
                            .expect("editor item visible")
                            .top(),
                    }
                })
            };
            let before = item_top(cx);
            assert!(draw_frame(cx, ms) > 0, "{mode:?} should step on next frame");
            let after = item_top(cx);
            if is_table {
                cx.update(|_, cx| {
                    let sel = ed.read(cx).cells.sel.clone().expect("table cell drag selection");
                    assert!(sel.head.0 >= 1, "table selection kept valid: {sel:?}");
                });
            }
            cx.simulate_mouse_up(out, Left, Modifiers::default());
            cx.run_until_parked();
            // Other parts may still ask for a frame of their own (reading ahead does
            // once), but the frames end and none of them scrolls.
            let settled = (0..10).any(|_| {
                let ran = draw_frame(cx, 32);
                assert_eq!(item_top(cx), after, "{mode:?}: no scroll after mouse up");
                ran == 0
            });
            assert!(settled, "{mode:?}: frames go on after mouse up");
            before - after
        }

        fn field_step(overshoot: Pixels, ms: u64) -> Pixels {
            let mut app = TestAppContext::single();
            let (input, cx) = app.add_window_view(|_, cx| {
                TemplateInput::new(WeakEntity::new_invalid(), "row\n".repeat(80), font("sans"), cx)
            });
            cx.simulate_resize(size(px(180.0), px(240.0)));
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
            cx.run_until_parked();
            let view = cx.update(|_, cx| input.read(cx).scroll_handle().bounds());
            assert!(view.size.height > px(0.0));
            let from = point(view.left() + px(16.0), view.top() + px(24.0));
            let out = point(from.x, view.bottom() + overshoot);
            drag(cx, from, out);
            cx.run_until_parked();
            let before = cx.update(|_, cx| -input.read(cx).scroll_handle().offset().y);
            assert!(frame(cx, ms) > 0, "TemplateInput should step on next frame");
            let after = cx.update(|_, cx| -input.read(cx).scroll_handle().offset().y);
            cx.simulate_mouse_up(out, Left, Modifiers::default());
            cx.run_until_parked();
            frame(cx, 32);
            assert_eq!(cx.update(|_, cx| -input.read(cx).scroll_handle().offset().y), after, "TemplateInput: no scroll after mouse up");
            assert_eq!(frame(cx, 32), 0, "TemplateInput: no further frame after mouse up");
            after - before
        }

        let note: String = (0..200).map(|i| format!("paragraph line {i}\n\n")).collect();
        let src_note: String = (0..400).map(|i| format!("line {i}\n")).collect();
        let mut table = String::from("| Col A | Col B |\n| --- | --- |\n");
        for r in 0..80 {
            table.push_str(&format!("| row {r} | val {r} |\n"));
        }

        for (overshoot, ms, want) in [
            (px(30.0), 32, px(20.0)),
            (px(30.0), 8, px(5.0)),
            (px(-0.5), 16, px(2.0)),
        ] {
            let ed_d = editor_step(&note, Mode::Edit, 5, false, overshoot, ms);
            let tbl_d = editor_step(&table, Mode::Edit, 0, true, overshoot, ms);
            let src_d = editor_step(&src_note, Mode::Source, 5, false, overshoot, ms);
            let fld_d = field_step(overshoot, ms);
            assert!((ed_d - want).abs() <= px(0.5), "out={overshoot:?} ms={ms}: editor={ed_d:?} want={want:?}");
            assert!((tbl_d - want).abs() <= px(0.5), "out={overshoot:?} ms={ms}: table={tbl_d:?} want={want:?}");
            assert!((src_d - want).abs() <= px(0.5), "out={overshoot:?} ms={ms}: source={src_d:?} want={want:?}");
            assert!((fld_d - want).abs() <= px(0.5), "out={overshoot:?} ms={ms}: field={fld_d:?} want={want:?}");
            assert!((ed_d - src_d).abs() <= px(0.5), "out={overshoot:?} ms={ms}: editor={ed_d:?} vs source={src_d:?}");
            assert!((ed_d - fld_d).abs() <= px(0.5), "out={overshoot:?} ms={ms}: editor={ed_d:?} vs field={fld_d:?}");
        }
    }
}
