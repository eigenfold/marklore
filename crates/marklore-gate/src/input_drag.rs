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
                    let edge = pos.y.clamp(view.top(), view.bottom());
                    if pos.y != edge {
                        let offset = scroll.offset();
                        let max = scroll.max_offset().y;
                        let delta = step(pos.y - edge, seconds);
                        let top = (-offset.y + delta).clamp(px(0.0), max);
                        more = if pos.y < edge { top > px(0.0) } else { top < max };
                        if !more {
                            end = Some(if pos.y < edge { 0 } else { buf.text.len() });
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
        let left = x < bounds.left();
        if !left && x <= bounds.right() {
            self.target_x = None;
            return (line.closest_index_for_x(x - bounds.left() + sx), false);
        }
        let edge = if left { bounds.left() } else { bounds.right() };
        let start = if left { sx } else { sx + bounds.size.width };
        let prev = self.target_x.filter(|(dir, _)| *dir == left).map_or(start, |(_, x)| x);
        let target = (prev + step(x - edge, seconds)).clamp(px(0.0), line.width);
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

/// Editor::autoscroll_step's 16 ms travel, scaled to elapsed time.
pub(crate) fn step(out: Pixels, seconds: f32) -> Pixels {
    let out = f32::from(out);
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
}
