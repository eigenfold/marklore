//! Drive capture, card commitment and the text handler in the same window.
use gpui::{
    Entity, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    TestAppContext, VisualTestContext, point, px, size,
};
use marklore_core::edit::{ATOM, Caret, TextPath};
use super::Editor;
use crate::propcard::PropFocusTarget;
use crate::settings::{self, Settings};

struct Restore(Settings);
impl Drop for Restore {
    fn drop(&mut self) {
        settings::set(self.0.clone());
    }
}

fn note(split: bool, text: &str, check: impl FnOnce(&Entity<Editor>, &mut VisualTestContext)) {
    let _restore = Restore(settings::current());
    let mut cfg = settings::current();
    cfg.rich_edit = true;
    cfg.edit_split = split;
    cfg.formula_edit = settings::FormulaEditMode::Popover;
    settings::set(cfg);
    let mut app = TestAppContext::single();
    app.update(|cx| {
        cx.set_reduce_motion(true);
        super::bind_keys(cx);
        crate::mathpop::bind_keys(cx);
        crate::find::bind_keys(cx);
        crate::shell::bind_keys(cx);
    });
    let (shell, vcx) = app.add_window_view(|w, cx| {
        w.activate_window();
        let mut shell = crate::shell::Shell::new(
            None, Default::default(), super::state_tests::test_style(), "test", 18,
            Default::default(), w, cx,
        );
        shell.sidebar_visible = false;
        shell.outline_visible = false;
        shell
    });
    vcx.simulate_resize(size(px(1400.0), px(920.0)));
    let ed = vcx.update(|w, cx| {
        let ed = shell.update(cx, |s, cx| {
            s.new_note(w, cx);
            s.editor().unwrap().clone()
        });
        ed.update(cx, |e, cx| e.apply_document_text(text.to_owned(), false, cx));
        ed
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert!(ed.read(cx).editable);
        assert_eq!(ed.read(cx).is_split_shown(), split);
    });
    check(&ed, vcx);
}

fn caret(block: usize, at: usize) -> Caret {
    Caret { path: TextPath::top(block), at }
}

fn position(ed: &Entity<Editor>, vcx: &mut VisualTestContext, c: &Caret) -> Point<Pixels> {
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(e.drawn_layout_valid());
        let (bounds, lay) = e.painted.get(&c.path).expect("text on screen");
        let line = lay.caret_rect(c.at, false);
        let pos = bounds.origin + line.origin + point(px(1.0), line.size.height * 0.5);
        assert!(e.list.viewport_bounds().contains(&pos) && !e.preview_overlay_contains(pos, cx));
        assert_eq!(lay.hit_for(pos - bounds.origin).0, c.at);
        pos
    })
}

fn press(vcx: &mut VisualTestContext, pos: Point<Pixels>, shift: bool, count: usize) {
    let modifiers = Modifiers { shift, ..Default::default() };
    vcx.simulate_mouse_move(pos, None, modifiers);
    vcx.simulate_event(MouseDownEvent {
        position: pos, button: MouseButton::Left, modifiers, click_count: count, first_mouse: false,
    });
}

fn release(vcx: &mut VisualTestContext, pos: Point<Pixels>, shift: bool, count: usize) {
    vcx.simulate_event(MouseUpEvent {
        position: pos, button: MouseButton::Left,
        modifiers: Modifiers { shift, ..Default::default() }, click_count: count,
    });
}

fn formula(ed: &Entity<Editor>, vcx: &mut VisualTestContext, display: bool, erase: bool) {
    vcx.update(|_, cx| ed.update(cx, |e, cx| {
        let path = TextPath::top(0);
        assert!(if display {
            e.open_math_display(path, None, cx)
        } else {
            e.open_math_inline(path, 0, None, cx)
        });
    }));
    vcx.run_until_parked();
    vcx.simulate_keystrokes(if erase { "ctrl-a backspace" } else { "ctrl-a y" });
    vcx.update(|_, cx| {
        let pop = ed.read(cx).math_pop.as_ref().unwrap();
        assert_eq!(pop.input.read(cx).buf.text, if erase { "" } else { "y" });
    });
}

const BODY: &str = "$x$ here\n\none\n\ntwo\n\nthree\n\nfour\n\nfive\n\nalpha beta gamma\n";
const PROPS: &str = "---\ncolor: red\n---\n\none\n\ntwo\n\nthree\n\nalpha beta gamma\n";

fn property(ed: &Entity<Editor>, vcx: &mut VisualTestContext) {
    vcx.update(|w, cx| ed.update(cx, |e, cx| {
        e.prop_card.unfolded = true;
        let value = PropFocusTarget::Value("color".into());
        assert_eq!(e.focus_prop_card(Some(value.clone()), w, cx), Some(value));
        e.activate_prop_focus(w, cx);
    }));
    vcx.run_until_parked();
    vcx.simulate_keystrokes("b l u e");
}

fn single(split: bool) {
    note(split, BODY, |ed, vcx| {
        formula(ed, vcx, false, false);
        let target = caret(6, 8);
        let pos = position(ed, vcx, &target);
        press(vcx, pos, false, 1);
        release(vcx, pos, false, 1);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.math_pop.is_none() && e.doc.save().contains("$y$"));
            assert_eq!(e.caret, target);
            assert!(e.sel().is_none());
        });
    });
}

fn drag(split: bool) {
    note(split, PROPS, |ed, vcx| {
        property(ed, vcx);
        let start = caret(4, 2);
        let end = caret(4, 12);
        let pos = position(ed, vcx, &start);
        press(vcx, pos, false, 1);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.prop_card.editing.is_none() && e.doc.save().contains("blue"));
            assert!(e.dragging && e.caret == start);
        });
        let to = position(ed, vcx, &end);
        vcx.simulate_event(MouseMoveEvent {
            position: to, pressed_button: Some(MouseButton::Left), modifiers: Default::default(),
        });
        release(vcx, to, false, 1);
        vcx.update(|_, cx| assert_eq!(ed.read(cx).sel(), Some((start, end))));
    });
}

fn extend(split: bool) {
    note(split, BODY, |ed, vcx| {
        formula(ed, vcx, false, false);
        let end = caret(6, 8);
        let pos = position(ed, vcx, &end);
        press(vcx, pos, true, 1);
        release(vcx, pos, true, 1);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.math_pop.is_none() && e.doc.save().contains("$y$"));
            assert_eq!(e.sel(), Some((caret(0, ATOM.len_utf8()), end)));
        });
    });
}

fn double(split: bool) {
    note(split, PROPS, |ed, vcx| {
        property(ed, vcx);
        let pos = position(ed, vcx, &caret(4, 8));
        press(vcx, pos, false, 2);
        release(vcx, pos, false, 2);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.prop_card.editing.is_none() && e.doc.save().contains("blue"));
            assert_eq!(e.sel(), Some((caret(4, 6), caret(4, 10))));
            if split {
                let buf = &e.modes.source.as_ref().unwrap().read(cx).buf;
                assert_eq!(&buf.text[buf.sel()], "beta");
            }
        });
    });
}

#[test]
fn formula_click() { single(false); }
#[test]
fn formula_click_in_split() { single(true); }
#[test]
fn property_drag() { drag(false); }
#[test]
fn property_drag_in_split() { drag(true); }
#[test]
fn formula_shift_click() { extend(false); }
#[test]
fn formula_shift_click_in_split() { extend(true); }
#[test]
fn property_double_click() { double(false); }
#[test]
fn property_double_click_in_split() { double(true); }

#[test]
fn removing_display_follows_the_first_of_two_identical_paragraphs() {
    let text = "$$\nx\n$$\n\none\n\ntwo\n\nthree\n\nfour\n\nfive\n\nRepeat\n\nRepeat\n";
    note(true, text, |ed, vcx| {
        formula(ed, vcx, true, true);
        let pos = position(ed, vcx, &caret(6, 3));
        press(vcx, pos, false, 1);
        release(vcx, pos, false, 1);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(!e.doc.save().contains("$$"));
            assert_eq!(e.caret, caret(5, 3));
        });
    });
}

#[test]
fn first_property_moves_the_pressed_paragraph_down() {
    note(false, "one\n\ntwo\n\nRepeat\n\nRepeat\n", |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.ask_property(w, cx)));
        vcx.run_until_parked();
        vcx.simulate_keystrokes("k");
        let pos = position(ed, vcx, &caret(3, 4));
        press(vcx, pos, false, 1);
        release(vcx, pos, false, 1);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.doc.has_frontmatter());
            assert_eq!(e.caret, caret(4, 4));
        });
    });
}

#[test]
fn removing_inline_keeps_the_pressed_byte_in_the_suffix() {
    note(false, "$x$ alpha beta gamma\n", |ed, vcx| {
        formula(ed, vcx, false, true);
        let pos = position(ed, vcx, &caret(0, ATOM.len_utf8() + 9));
        press(vcx, pos, false, 1);
        release(vcx, pos, false, 1);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(!e.doc.save().contains("$x$"));
            assert_eq!(e.caret, caret(0, 9));
        });
    });
}

#[test]
fn clicking_text_removed_by_card_commit_only_closes_card() {
    for split in [false, true] {
        note(split, "alpha beta\n\nbeta\n", |ed, vcx| {
            vcx.update(|_, cx| ed.update(cx, |e, cx| {
                e.move_to(caret(0, 6), false, cx);
                e.apply_inline_math(cx);
                assert!(e.upgrade_math_pop_to_display(cx));
            }));
            vcx.run_until_parked();
            // Block 2 is the temporary split suffix `"beta"`, which vanishes when the
            // empty upgraded display popover restores `made`; block 3 is another `"beta"`.
            let pos = position(ed, vcx, &caret(2, 2));
            press(vcx, pos, false, 1);
            release(vcx, pos, false, 1);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert!(e.math_pop.is_none());
                assert_eq!(e.doc.save(), "alpha beta\n\nbeta\n");
                assert_eq!(e.caret, caret(0, 6));
                assert!(e.sel().is_none());
            });
        });
    }
}

fn scroll_pos(ed: &Entity<Editor>, vcx: &mut VisualTestContext) -> (usize, f32) {
    vcx.update(|_, cx| {
        let top = ed.read(cx).list.logical_scroll_top();
        (top.item_ix, f32::from(top.offset_in_item))
    })
}

fn scroll_after(a: (usize, f32), b: (usize, f32)) -> bool {
    a.0 > b.0 || (a.0 == b.0 && a.1 > b.1 + 0.05)
}

#[test]
fn down_at_lower_edge_reveals_caret_on_first_painted_frame() {
    let text: String = (0..50).map(|i| format!("Paragraph {i} line.\n\n")).collect();
    // 1. Reduced motion: the very first painted frame after `down` already places the caret in view.
    note(false, &text, |ed, vcx| {
        vcx.simulate_resize(size(px(1000.0), px(360.0)));
        vcx.run_until_parked();
        let mut scrolled_on_first_paint = false;
        for _ in 0..30 {
            let before = scroll_pos(ed, vcx);
            vcx.update(|w, cx| {
                assert!(w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx));
                w.draw(cx).clear(cx);
            });
            let after = scroll_pos(ed, vcx);
            let in_view = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let view = e.list.viewport_bounds();
                let visible_top = (view.top() + e.toolbar_cover()).min(view.bottom());
                let (bounds, lay) = e.painted.get(&e.caret.path).expect("caret block painted on frame 1");
                let c = lay.caret_rect(e.caret.at, e.upstream);
                let top = bounds.origin.y + c.origin.y;
                let bottom = top + c.size.height;
                top >= visible_top && bottom <= view.bottom()
            });
            assert!(in_view, "first painted frame after `down` must already keep caret inside viewport");
            if scroll_after(after, before) {
                scrolled_on_first_paint = true;
                break;
            }
        }
        assert!(scrolled_on_first_paint, "expected `down` keys to cross the lower viewport edge");
    });

    // 2. Smooth motion: the very first painted frame after `down` past the lower edge starts the glide.
    note(false, &text, |ed, vcx| {
        vcx.update(|_, cx| cx.set_reduce_motion(false));
        vcx.simulate_resize(size(px(1000.0), px(360.0)));
        vcx.run_until_parked();
        let mut started_on_first_paint = false;
        for _ in 0..30 {
            let was_outside = vcx.update(|w, cx| {
                assert!(w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx));
                w.draw(cx).clear(cx);
                ed.read(cx).smooth_scroll.following_caret()
            });
            if was_outside {
                started_on_first_paint = true;
                break;
            }
        }
        assert!(started_on_first_paint, "first frame after `down` at lower edge must have glide under way");
    });
}

#[test]
fn caret_glide_reverses_next_frame_and_stops_when_back_in_view() {
    let tall: String = (0..18).map(|i| format!("Tall line {i}  \n")).collect();
    let mut text: String = (0..12).map(|i| format!("Lead {i}.\n\n")).collect();
    text.push_str(&tall);
    text.push_str("\n\n");
    for i in 0..20 {
        text.push_str(&format!("Tail {i}.\n\n"));
    }
    note(false, &text, |ed, vcx| {
        vcx.update(|_, cx| cx.set_reduce_motion(false));
        vcx.simulate_resize(size(px(1000.0), px(260.0)));
        vcx.run_until_parked();
        let settle_glide = |vcx: &mut VisualTestContext| {
            for _ in 0..120 {
                vcx.executor().advance_clock(crate::motion::refresh_period());
                let ran = vcx.update(|w, cx| w.simulate_next_frame(cx));
                vcx.run_until_parked();
                if ran == 0 && !vcx.update(|_, cx| ed.read(cx).smooth_scroll.is_animating()) {
                    return;
                }
            }
            panic!("caret glide never settled");
        };

        // Enter the tall block and let its top scroll above the 260px viewport while still painted.
        for _ in 0..22 {
            vcx.simulate_keystrokes("down");
        }
        settle_glide(vcx);

        let step_down_into_glide = |vcx: &mut VisualTestContext| {
            for _ in 0..25 {
                let gliding = vcx.update(|w, cx| {
                    assert!(w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx));
                    w.draw(cx).clear(cx);
                    ed.read(cx).smooth_scroll.following_caret()
                });
                if gliding {
                    vcx.executor().advance_clock(crate::motion::refresh_period());
                    vcx.update(|w, cx| {
                        w.simulate_next_frame(cx);
                        w.draw(cx).clear(cx);
                    });
                    return;
                }
            }
            panic!("expected downward caret glide to start");
        };

        // 1. One `ctrl-up` jumps to byte 0 of the tall painted block (above the top edge)
        //    while the downward caret glide is still active, reversing direction next frame.
        step_down_into_glide(vcx);
        assert!(vcx.update(|_, cx| ed.read(cx).smooth_scroll.following_caret()));
        let mid = scroll_pos(ed, vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("ctrl-up").unwrap(), cx));
            w.draw(cx).clear(cx);
        });
        assert!(vcx.update(|_, cx| ed.read(cx).smooth_scroll.following_caret()));
        vcx.executor().advance_clock(crate::motion::refresh_period());
        vcx.update(|w, cx| {
            w.simulate_next_frame(cx);
            w.draw(cx).clear(cx);
        });
        let next = scroll_pos(ed, vcx);
        assert!(
            scroll_after(mid, next),
            "reversing past upper edge must move upward on the very next frame: before={mid:?} next={next:?}",
        );
        settle_glide(vcx);

        // 2. Scroll back down into the tall block, start a downward glide, then press `up`
        //    back inside the viewport: the downward glide cancels immediately without drifting.
        for _ in 0..14 {
            vcx.simulate_keystrokes("down");
        }
        settle_glide(vcx);
        step_down_into_glide(vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("up").unwrap(), cx));
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("up").unwrap(), cx));
            w.draw(cx).clear(cx);
        });
        vcx.update(|_, cx| {
            assert!(!ed.read(cx).smooth_scroll.following_caret(), "caret inside viewport must cancel caret glide");
        });
        let stopped = scroll_pos(ed, vcx);
        vcx.executor().advance_clock(crate::motion::refresh_period());
        vcx.update(|w, cx| {
            w.simulate_next_frame(cx);
            w.draw(cx).clear(cx);
        });
        assert_eq!(scroll_pos(ed, vcx), stopped, "cancelled caret glide must not drift on next frame");
    });
}
