//! The one entry for wheel and touchpad, driven through a window: which box
//! takes an event, who moves, and who is told.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    Context, Entity, ListAlignment, ListState, Modifiers, Pixels, PlatformInput, Point, ScrollDelta,
    ScrollEvent, ScrollHandle, TestAppContext, VisualTestContext, Window, WindowVisibility, div, point,
    px, size,
};

use super::{
    CtrlWheel, TOUCHPAD_STICKY_MS, ctrl_wheel_action_at, end_glides_when_hidden, forget_glides_for_test,
    note_view_scroll, scroll_sideways, view_scroll_epoch, wheel_for_handle, wheel_for_list,
    wheel_for_strip,
};
use crate::editor::Editor;
use crate::modes::Mode;
use crate::tabbar_ext::TabStripGlide;

struct ResetSettings(crate::settings::Settings);

impl Drop for ResetSettings {
    fn drop(&mut self) {
        crate::settings::set(self.0.clone());
    }
}

/// Every wheel and touchpad movement glides until the guard is dropped.
fn glide_always(app: &mut TestAppContext) -> ResetSettings {
    app.update(|cx| cx.set_reduce_motion(false));
    let prev = crate::settings::current();
    let mut all = prev.clone();
    all.smooth_scroll = crate::settings::SmoothScrollMode::All;
    crate::settings::set(all);
    ResetSettings(prev)
}

/// One box of each kind: a page with a wide box at its top, a list, a tab strip.
struct Boxes {
    page: ScrollHandle,
    wide: ScrollHandle,
    list: ListState,
    strip: ScrollHandle,
    glide: TabStripGlide,
    strip_told: Rc<Cell<usize>>,
}

const OVER_WIDE: Point<Pixels> = Point { x: px(100.0), y: px(20.0) };
const OVER_PAGE: Point<Pixels> = Point { x: px(100.0), y: px(200.0) };
const OVER_LIST: Point<Pixels> = Point { x: px(400.0), y: px(200.0) };
const OVER_STRIP: Point<Pixels> = Point { x: px(400.0), y: px(20.0) };

impl Render for Boxes {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let told = self.strip_told.clone();
        let wide = scroll_sideways(div().id("wide").w_full().h(px(40.0)).flex().flex_row(), &self.wide)
            .child(div().flex_none().w(px(1500.0)).h(px(32.0)));
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("page")
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(200.0))
                    .h(px(300.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.page)
                    .child(wide)
                    .child(div().w_full().h(px(3000.0)))
                    .child(wheel_for_handle("page-wheel", self.page.clone(), None)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(60.0))
                    .left(px(300.0))
                    .w(px(200.0))
                    .h(px(240.0))
                    .child(gpui::list(self.list.clone(), |_, _, _| div().h(px(32.0)).w_full().into_any_element()).size_full())
                    .child(wheel_for_list("list-wheel", self.list.clone(), None)),
            )
            .child(
                div()
                    .id("strip")
                    .absolute()
                    .top_0()
                    .left(px(300.0))
                    .w(px(200.0))
                    .h(px(40.0))
                    .flex()
                    .flex_row()
                    .overflow_x_scroll()
                    .track_scroll(&self.strip)
                    .child(div().flex_none().w(px(3000.0)).h(px(32.0)))
                    .child(wheel_for_strip(
                        "strip-wheel",
                        self.strip.clone(),
                        self.glide.clone(),
                        Rc::new(move |_, _| told.set(told.get() + 1)),
                    )),
            )
    }
}

impl Boxes {
    /// Where each box stands: page, wide box, list, strip.
    fn places(&self) -> [f32; 4] {
        [
            -f32::from(self.page.offset().y),
            -f32::from(self.wide.offset().x),
            f32::from(crate::scrollbar::estimated_metrics(&self.list).0),
            -f32::from(self.strip.offset().x),
        ]
    }
}

fn open_boxes(app: &mut TestAppContext) -> (Entity<Boxes>, &mut VisualTestContext) {
    forget_glides_for_test();
    let (boxes, vcx) = app.add_window_view(|w, _| {
        end_glides_when_hidden(w);
        Boxes {
            page: ScrollHandle::new(),
            wide: ScrollHandle::new(),
            list: ListState::new(100, ListAlignment::Top, px(100.0)).measure_all(),
            strip: ScrollHandle::new(),
            glide: TabStripGlide::default(),
            strip_told: Rc::default(),
        }
    });
    vcx.simulate_resize(size(px(600.0), px(400.0)));
    draw(vcx);
    draw(vcx);
    assert_eq!(boxes.read_with(vcx, |b, _| b.places()), [0.0; 4], "setup: every box at its start");
    (boxes, vcx)
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|w, cx| w.draw(cx).clear(cx));
    vcx.run_until_parked();
}

fn wheel_event(position: Point<Pixels>, delta: ScrollDelta) -> PlatformInput {
    PlatformInput::Scroll(ScrollEvent { position, delta, ..Default::default() })
}

fn send(vcx: &mut VisualTestContext, position: Point<Pixels>, delta: ScrollDelta) {
    vcx.update(|w, cx| {
        w.dispatch_event(wheel_event(position, delta), cx);
    });
    draw(vcx);
}

fn frame(vcx: &mut VisualTestContext) {
    vcx.update(|w, cx| w.simulate_next_frame(cx));
    draw(vcx);
}

/// What Ctrl with a wheel notch does once the touchpad's last event no longer counts.
fn ctrl_notch_later(vcx: &mut VisualTestContext) -> CtrlWheel {
    vcx.executor().advance_clock(Duration::from_millis(TOUCHPAD_STICKY_MS * 2));
    vcx.update(|_, cx| {
        let notch = ScrollEvent {
            delta: ScrollDelta::Lines(point(0.0, 1.0)),
            modifiers: Modifiers { control: true, ..Default::default() },
            ..Default::default()
        };
        ctrl_wheel_action_at(&notch, cx.background_executor().now())
    })
}

#[test]
fn what_goes_sideways_moves_no_box_that_goes_up_and_down() {
    let mut app = TestAppContext::single();
    app.update(|cx| cx.set_reduce_motion(true));
    let (boxes, vcx) = open_boxes(&mut app);
    let id = boxes.entity_id();
    for delta in [ScrollDelta::Lines(point(-3.0, -1.0)), ScrollDelta::Pixels(point(px(-40.0), px(-12.0)))] {
        for spot in [OVER_PAGE, OVER_LIST] {
            forget_glides_for_test();
            send(vcx, spot, delta);
            assert_eq!(boxes.read_with(vcx, |b, _| b.places()), [0.0; 4], "{delta:?} at {spot:?} moves nothing");
            assert_eq!(view_scroll_epoch(id), 0, "{delta:?} at {spot:?} counts nothing");
        }
    }
    // Both do take what goes down.
    for (n, (spot, ix)) in [(OVER_PAGE, 0), (OVER_LIST, 2)].into_iter().enumerate() {
        forget_glides_for_test();
        send(vcx, spot, ScrollDelta::Lines(point(0.0, -1.0)));
        assert!(boxes.read_with(vcx, |b, _| b.places()[ix]) > 0.0, "a notch down at {spot:?} scrolls");
        assert_eq!(view_scroll_epoch(id), n as u64 + 1, "a notch down at {spot:?} counts once");
    }
}

#[test]
fn a_wide_box_takes_what_goes_sideways_and_leaves_the_rest_to_the_page() {
    let mut app = TestAppContext::single();
    app.update(|cx| cx.set_reduce_motion(true));
    let (boxes, vcx) = open_boxes(&mut app);
    let id = boxes.entity_id();
    send(vcx, OVER_WIDE, ScrollDelta::Lines(point(-1.0, 0.0)));
    let notch = boxes.read_with(vcx, |b, _| b.places());
    assert!(notch[1] > 0.0, "the wide box goes right: {notch:?}");
    assert_eq!(notch[0], 0.0, "the page stays");
    assert_eq!(view_scroll_epoch(id), 1, "counted once for the page");

    forget_glides_for_test();
    send(vcx, OVER_WIDE, ScrollDelta::Lines(point(0.0, -1.0)));
    let after = boxes.read_with(vcx, |b, _| b.places());
    assert_eq!(after[1], notch[1], "the wide box stays");
    assert!(after[0] > 0.0, "the page goes down");
    assert_eq!(view_scroll_epoch(id), 2, "counted once more");
}

#[test]
fn a_touchpad_glide_of_the_tab_strip_counts_until_it_rests() {
    let mut app = TestAppContext::single();
    let _guard = glide_always(&mut app);
    let (boxes, vcx) = open_boxes(&mut app);
    let id = boxes.entity_id();
    assert_eq!(ctrl_notch_later(vcx), CtrlWheel::Zoom(1), "setup: nothing glides");

    send(vcx, OVER_STRIP, ScrollDelta::Pixels(point(px(0.0), px(-200.0))));
    boxes.read_with(vcx, |b, _| {
        assert!(b.glide.is_animating(), "the strip glides");
        assert_eq!(b.strip_told.get(), 1, "whoever has something open over the strip is told once");
    });
    assert_eq!(view_scroll_epoch(id), 1, "counted once");
    assert_eq!(ctrl_notch_later(vcx), CtrlWheel::Swallow, "Ctrl zooms nothing while it glides");

    for _ in 0..400 {
        if !boxes.read_with(vcx, |b, _| b.glide.is_animating()) {
            break;
        }
        frame(vcx);
    }
    let end = boxes.read_with(vcx, |b, _| b.places()[3]);
    assert!((end - 200.0).abs() < 1.0, "the strip rests 200 px on: {end}");
    assert_eq!(ctrl_notch_later(vcx), CtrlWheel::Zoom(1), "at rest Ctrl zooms again");
    assert_eq!(view_scroll_epoch(id), 1, "the frames of the glide are not counted");
}

#[test]
fn hiding_the_window_ends_every_glide() {
    let mut app = TestAppContext::single();
    let _guard = glide_always(&mut app);
    let (boxes, vcx) = open_boxes(&mut app);
    for spot in [OVER_STRIP, OVER_PAGE, OVER_LIST] {
        send(vcx, spot, ScrollDelta::Pixels(point(px(0.0), px(-200.0))));
    }
    frame(vcx);
    let before = boxes.read_with(vcx, |b, _| b.places());
    for ix in [0, 2, 3] {
        assert!(before[ix] > 0.0 && before[ix] < 199.0, "setup: box {ix} is on its way: {before:?}");
    }
    assert_eq!(ctrl_notch_later(vcx), CtrlWheel::Swallow, "setup: touchpad glides are counted");

    vcx.simulate_visibility_change(WindowVisibility::Hidden);
    vcx.run_until_parked();
    assert_eq!(ctrl_notch_later(vcx), CtrlWheel::Zoom(1), "no glide of a hidden window is counted");
    vcx.simulate_visibility_change(WindowVisibility::Visible);
    for _ in 0..5 {
        frame(vcx);
    }
    assert_eq!(boxes.read_with(vcx, |b, _| b.places()), before, "no glide goes on when the window is back");

    forget_glides_for_test();
    send(vcx, OVER_PAGE, ScrollDelta::Lines(point(0.0, -1.0)));
    frame(vcx);
    assert!(boxes.read_with(vcx, |b, _| b.places()[0]) > before[0], "the next wheel starts a glide of its own");
}

#[test]
fn the_count_of_a_view_goes_with_the_view() {
    let app = TestAppContext::single();
    let view = app.update(|cx| cx.new(|_| ()));
    let id = view.entity_id();
    app.update(|cx| {
        note_view_scroll(id, cx);
        note_view_scroll(id, cx);
    });
    assert_eq!(view_scroll_epoch(id), 2);
    app.update(|_| drop(view));
    app.run_until_parked();
    assert_eq!(view_scroll_epoch(id), 0, "nothing is kept of a view that is gone");
}

fn open_long_note(app: &mut TestAppContext, mode: Mode) -> (Entity<Editor>, &mut VisualTestContext) {
    forget_glides_for_test();
    let (ed, vcx) = app.add_window_view(|_, cx| {
        let mut style = crate::editor::state_tests::test_style();
        style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
        let text = (0..200).map(|i| format!("Paragraph {i}.\n\n")).collect::<String>();
        Editor::from_text(
            "wheel.md".into(),
            text,
            None,
            style,
            "test-wheel",
            crate::settings::BODY_SIZE_DEFAULT,
            Default::default(),
            cx,
        )
    });
    vcx.simulate_resize(size(px(1000.0), px(700.0)));
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.set_mode(mode, w, cx);
            e.clear_reading_pin();
        });
    });
    draw(vcx);
    draw(vcx);
    (ed, vcx)
}

#[test]
fn a_wheel_ends_the_jump_the_note_is_gliding_through() {
    let mut app = TestAppContext::single();
    let _guard = glide_always(&mut app);
    let (ed, vcx) = open_long_note(&mut app, Mode::Edit);
    let place = |vcx: &mut VisualTestContext| {
        ed.read_with(vcx, |e, _| f32::from(crate::scrollbar::estimated_metrics(&e.list).0))
    };
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.list.scroll_to(gpui::ListOffset { item_ix: 40, offset_in_item: px(0.0) });
            cx.notify();
        });
    });
    draw(vcx);
    let (smooth, over) = ed.read_with(vcx, |e, _| (e.smooth_scroll.clone(), e.list.viewport_bounds().center()));
    vcx.update(|w, cx| smooth.scroll_by_reveal(600.0, Some(1), w, cx));
    frame(vcx);
    assert!(smooth.is_animating(), "setup: the jump is under way");
    let before = place(vcx);

    send(vcx, over, ScrollDelta::Lines(point(0.0, 3.0)));
    for _ in 0..400 {
        if !smooth.is_animating() {
            break;
        }
        frame(vcx);
    }
    assert!(!smooth.is_animating(), "the page has come to rest");
    let after = place(vcx);
    assert!(after < before - 50.0, "the notch up counts from where the page was: {before} -> {after}");
}

#[test]
fn a_wheel_ends_the_jump_the_source_pane_waits_for() {
    let mut app = TestAppContext::single();
    app.update(|cx| cx.set_reduce_motion(true));
    let (ed, vcx) = open_long_note(&mut app, Mode::Source);
    let source = ed.read_with(vcx, |e, _| e.modes.source.clone().expect("the source pane"));
    let (list, over) = source.read_with(vcx, |s, _| (s.list.clone(), s.list.viewport_bounds().center()));
    // A match far down is asked for; the wheel turns before the pane is drawn.
    let line = 200;
    vcx.update(|w, cx| {
        source.update(cx, |s, cx| {
            let from = s.text().match_indices('\n').nth(line - 1).expect("a line far down").0 + 1;
            s.select_range_and_center(from, from + 4, cx);
        });
        assert_eq!(list.logical_scroll_top().item_ix, line, "setup: the line is put at the top first");
        w.dispatch_event(wheel_event(over, ScrollDelta::Lines(point(0.0, -3.0))), cx);
    });
    let taken = list.logical_scroll_top();
    assert!(taken.item_ix >= line, "the wheel moves on from there");
    for _ in 0..3 {
        frame(vcx);
    }
    // Centring the line would have put it half a window further up.
    assert!(list.logical_scroll_top().item_ix >= line, "the pane is not pulled back to centre the line");
}
