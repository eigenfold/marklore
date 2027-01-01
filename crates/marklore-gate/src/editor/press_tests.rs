//! Drive capture, card commitment and the text handler in the same window.
use gpui::{
    Entity, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    PlatformInput, TestAppContext, VisualTestContext, point, px, size,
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
    crate::smooth_scroll::forget_glides_for_test();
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
    unchanged_formula(ed, vcx, TextPath::top(0), display);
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

fn first_click_and_draw(ed: &Entity<Editor>, vcx: &mut VisualTestContext, pos: Point<Pixels>) {
    press(vcx, pos, false, 1);
    release(vcx, pos, false, 1);
    vcx.update(|_, cx| ed.update(cx, |_, cx| cx.notify()));
    vcx.update(|w, cx| w.draw(cx).clear(cx));
    assert!(vcx.update(|_, cx| ed.read(cx).drawn_layout_valid()));
}

fn double(split: bool) {
    note(split, PROPS, |ed, vcx| {
        property(ed, vcx);
        let pos = position(ed, vcx, &caret(4, 8));
        first_click_and_draw(ed, vcx, pos);
        vcx.update(|_, cx| assert_eq!(ed.read(cx).caret, caret(4, 8)));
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
fn clicking_either_half_follows_it_back_into_the_restored_paragraph() {
    for (split, block, at) in [(false, 2, 8), (true, 2, 8), (false, 0, 2), (true, 0, 2)] {
        note(split, "alpha beta\n\nbeta\n", |ed, vcx| {
            vcx.simulate_resize(size(px(2000.0), px(920.0)));
            vcx.run_until_parked();
            vcx.update(|_, cx| ed.update(cx, |e, cx| {
                e.move_to(caret(0, 6), false, cx);
                e.apply_inline_math(cx);
                assert!(e.upgrade_math_pop_to_display(cx));
            }));
            vcx.run_until_parked();
            // Without the visible display anchor check in step_pending_reveal,
            // each completed paint immediately invalidates itself for another retry.
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert!(e.math_pop.as_ref().unwrap().window_anchor.get().is_some());
                assert!(e.drawn_layout_valid() && !e.has_pending_reveal());
            });
            // Without the suffix offset in PaintedPress::after_commit, the press
            // stays at 6 or selects the other "beta" after the restored paragraph.
            let pos = position(ed, vcx, &caret(block, 2));
            press(vcx, pos, false, 1);
            release(vcx, pos, false, 1);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert!(e.math_pop.is_none());
                assert_eq!(e.doc.save(), "alpha beta\n\nbeta\n");
                assert_eq!(e.caret, caret(0, at));
                assert!(e.sel().is_none());
            });
        });
    }
}

const WIDE: &str = "$a+b+c+d+e+f$ alpha beta gamma delta epsilon zeta eta theta\n";

// Removing next_click's use of the accepted hit selects the word now under the pointer.
#[test]
fn double_click_follows_the_word_across_inline_removal() {
    for split in [false, true] {
        note(split, WIDE, |ed, vcx| {
            formula(ed, vcx, false, true);
            let pos = position(ed, vcx, &caret(0, ATOM.len_utf8() + 9));
            first_click_and_draw(ed, vcx, pos);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.caret, caret(0, 9));
                let (b, lay) = &e.painted[&e.caret.path];
                let now = lay.hit_for(pos - b.origin).0;
                assert_ne!(crate::words::word_at(&lay.flat.text, now), 7..11);
            });
            press(vcx, pos, false, 2);
            release(vcx, pos, false, 2);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.sel(), Some((caret(0, 7), caret(0, 11))));
                if split {
                    let buf = &e.modes.source.as_ref().unwrap().read(cx).buf;
                    assert_eq!(&buf.text[buf.sel()], "beta");
                }
            });
        });
    }
}

// Ignoring note_drag_position's return in drag_move or release_at extends past beta.
#[test]
fn a_pixel_of_motion_on_double_click_keeps_the_original_word() {
    for split in [false, true] {
        for move_first in [false, true] {
            note(split, WIDE, |ed, vcx| {
                formula(ed, vcx, false, true);
                let pos = position(ed, vcx, &caret(0, ATOM.len_utf8() + 9));
                first_click_and_draw(ed, vcx, pos);
                press(vcx, pos, false, 2);
                let beside = pos + point(px(1.0), px(0.0));
                let word = || Some((caret(0, 7), caret(0, 11)));
                vcx.update(|_, cx| assert_eq!(ed.read(cx).sel(), word()));
                if move_first {
                    vcx.simulate_mouse_move(beside, MouseButton::Left, Modifiers::default());
                    vcx.update(|_, cx| assert_eq!(ed.read(cx).sel(), word()));
                }
                release(vcx, beside, false, 2);
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    assert_eq!(e.sel(), word());
                    if split {
                        let buf = &e.modes.source.as_ref().unwrap().read(cx).buf;
                        assert_eq!(&buf.text[buf.sel()], "beta");
                    }
                });
                vcx.simulate_keystrokes("z");
                vcx.update(|_, cx| assert!(ed.read(cx).doc.save().contains("alpha z gamma delta")));
            });
        }
    }
}

// With next_click only for the second click the third takes the long paragraph.
#[test]
fn a_triple_click_keeps_the_paragraph_first_pressed() {
    let text = format!(
        "$$\nx\n$$\n\none\n\ntwo\n\nthree\n\nfour\n\nfive\n\nalpha beta gamma\n\n{}\n",
        "word ".repeat(400).trim_end()
    );
    for split in [false, true] {
        note(split, &text, |ed, vcx| {
            formula(ed, vcx, true, true);
            let pos = position(ed, vcx, &caret(6, 8));
            first_click_and_draw(ed, vcx, pos);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.caret, caret(5, 8));
                assert!(e.painted[&TextPath::top(6)].0.contains(&pos), "another paragraph under the pointer");
            });
            press(vcx, pos, false, 2);
            release(vcx, pos, false, 2);
            vcx.update(|_, cx| assert_eq!(ed.read(cx).sel(), Some((caret(5, 6), caret(5, 10)))));
            press(vcx, pos, false, 3);
            release(vcx, pos + point(px(1.0), px(0.0)), false, 3);
            vcx.update(|_, cx| assert_eq!(ed.read(cx).sel(), Some((caret(5, 0), caret(5, 16)))));
            vcx.simulate_keystrokes("z");
            vcx.update(|_, cx| assert!(ed.read(cx).doc.save().contains("five\n\nz\n\nword")));
        });
    }
}

// Without after_commit's return of the first hit, or its transfer to self.text
// on a change, the second press selects the prose now under the pointer.
#[test]
fn a_second_card_keeps_the_formula_the_first_click_opened() {
    let text = "$a+b+c+d+e+f$ alpha $x$ beta gamma delta epsilon zeta eta theta\n";
    for split in [false, true] {
        for keys in ["", "ctrl-a y", "ctrl-a backspace"] {
            note(split, text, |ed, vcx| {
                formula(ed, vcx, false, true);
                let at = " alpha ".len();
                let old = ATOM.len_utf8() + at;
                let pos = vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    let (b, lay) = &e.painted[&TextPath::top(0)];
                    let local = lay.rects(old..old + ATOM.len_utf8())[0].center();
                    assert_eq!(lay.formula_at(local), Some(old));
                    b.origin + local
                });
                first_click_and_draw(ed, vcx, pos);
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    assert!(e.on_math_pop_formula(&TextPath::top(0), at));
                    assert!(!e.math_pop_formula_contains(pos) && !e.preview_overlay_contains(pos, cx));
                });
                if !keys.is_empty() {
                    vcx.simulate_keystrokes(keys);
                }
                press(vcx, pos, false, 2);
                release(vcx, pos + point(px(1.0), px(0.0)), false, 2);
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    assert!(e.math_pop.is_none());
                    if keys == "ctrl-a backspace" {
                        assert!(e.sel().is_none());
                        assert_eq!(e.caret, caret(0, at));
                    } else {
                        assert_eq!(e.formula_selected(), Some(caret(0, at)));
                        if split {
                            let buf = &e.modes.source.as_ref().unwrap().read(cx).buf;
                            assert_eq!(&buf.text[buf.sel()], if keys.is_empty() { "$x$" } else { "$y$" });
                        }
                    }
                });
            });
        }
    }
}

// Without next_click clearing an unmappable hit, the new text takes the double click.
#[test]
fn typing_between_clicks_cancels_the_repeated_press() {
    for split in [false, true] {
        note(split, WIDE, |ed, vcx| {
            formula(ed, vcx, false, true);
            let pos = position(ed, vcx, &caret(0, ATOM.len_utf8() + 9));
            first_click_and_draw(ed, vcx, pos);
            vcx.simulate_keystrokes("z");
            let before = vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert!(e.doc.save().contains("bezta") && e.sel().is_none());
                e.caret.clone()
            });
            press(vcx, pos, false, 2);
            release(vcx, pos + point(px(1.0), px(0.0)), false, 2);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.caret, before);
                assert!(e.sel().is_none());
            });
        });
    }
}

// Without CardHit::drag_target the release uses the three extra bytes of the atom.
#[test]
fn drag_and_release_before_paint_use_the_same_inline_change() {
    for split in [false, true] {
        note(split, WIDE, |ed, vcx| {
            formula(ed, vcx, false, true);
            let [down, middle, up] = [2, 6, 10].map(|at| position(ed, vcx, &caret(0, ATOM.len_utf8() + at)));
            vcx.simulate_mouse_move(down, None, Modifiers::default());
            vcx.update(|w, cx| {
                w.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position: down, modifiers: Default::default(),
                    click_count: 1, first_mouse: false,
                }), cx);
                assert_eq!(ed.read(cx).caret, caret(0, 2));
                w.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent {
                    position: middle, pressed_button: Some(MouseButton::Left), modifiers: Default::default(),
                }), cx);
                w.dispatch_event(PlatformInput::MouseUp(MouseUpEvent {
                    position: up, button: MouseButton::Left, modifiers: Default::default(), click_count: 1,
                }), cx);
                assert_eq!(ed.read(cx).sel(), Some((caret(0, 2), caret(0, 10))));
            });
        });
    }
}

fn unchanged_formula(ed: &Entity<Editor>, vcx: &mut VisualTestContext, path: TextPath, display: bool) {
    vcx.update(|_, cx| ed.update(cx, |e, cx| {
        assert!(if display {
            e.open_math_display(path, None, cx)
        } else {
            e.open_math_inline(path, 0, None, cx)
        });
    }));
    vcx.run_until_parked();
}

const ABOVE: &str = "$x$ here\n\none\n\ntwo\n\nthree\n\nfour\n\nfive\n\n";

// Without clip: *clip in Place the release reaches a hidden column or line.
#[test]
fn a_drag_before_repaint_stops_at_the_painted_code_frame() {
    use crate::quoteedit::CodeClip;
    use crate::rawdraw::codetoolbar::shot_toolbar;

    for split in [false, true] {
        for folded in [false, true] {
            // HTML code can fold even while the surrounding note is editable.
            let body = if folded {
                // Without other text in it the whole HTML block is taken below its frame.
                format!("<div>\n<p>Before</p>\n<pre><code>{}</code></pre>\n</div>\n", "let value = 123;\n".repeat(40))
            } else {
                format!("~~~\n{}\n~~~\n", "x".repeat(400))
            };
            note(split, &format!("{ABOVE}{body}"), |ed, vcx| {
                let raw = TextPath::top(6);
                let path = if folded {
                    vcx.update(|_, cx| {
                        let texts = ed.read(cx).doc.raw_texts(&raw).unwrap();
                        let slot = texts.in_order().find(|(_, t)| t.flat.text.contains("value")).unwrap().0;
                        marklore_core::Document::raw_html_path(&raw, slot)
                    })
                } else {
                    let button = shot_toolbar(Some(ed.entity_id()), &raw).unwrap().wrap_bounds.unwrap().center();
                    vcx.simulate_mouse_move(button, None, Modifiers::default());
                    vcx.simulate_click(button, Modifiers::default());
                    vcx.run_until_parked();
                    raw
                };
                formula(ed, vcx, false, false);
                let start = Caret { path: path.clone(), at: 2 };
                let down = position(ed, vcx, &start);
                vcx.simulate_mouse_move(down, None, Modifiers::default());
                vcx.update(|w, cx| {
                    let e = ed.read(cx);
                    let (b, lay) = &e.painted[&path];
                    let clip = e.code_clip(&path).unwrap();
                    let (edge, outside) = match clip {
                        CodeClip::Scroll(f) if !folded => (
                            point(f.right(), down.y), point(f.right() + px(32.0), down.y),
                        ),
                        CodeClip::Folded(f) if folded => (
                            point(down.x, f.bottom() - px(1.0)), point(down.x, f.bottom() + px(40.0)),
                        ),
                        _ => panic!("unexpected code frame {clip:?}"),
                    };
                    let up = outside + point(px(1.0), px(0.0));
                    let edge = if folded { edge + point(px(1.0), px(0.0)) } else { edge };
                    let at = lay.hit_for(edge - b.origin).0;
                    assert!(start.at < at && at < lay.hit_for(up - b.origin).0);
                    let end = Caret { path: path.clone(), at };
                    let rev = e.doc_rev();
                    w.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left, position: down, modifiers: Default::default(),
                        click_count: 1, first_mouse: false,
                    }), cx);
                    let e = ed.read(cx);
                    assert_ne!(e.doc_rev(), rev);
                    assert_eq!(e.caret, start);
                    assert_eq!(e.code_clip(&path), Some(clip));
                    w.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent {
                        position: outside, pressed_button: Some(MouseButton::Left), modifiers: Default::default(),
                    }), cx);
                    w.dispatch_event(PlatformInput::MouseUp(MouseUpEvent {
                        position: up, button: MouseButton::Left, modifiers: Default::default(), click_count: 1,
                    }), cx);
                    assert_eq!(ed.read(cx).sel(), Some((start, end)));
                });
                vcx.run_until_parked();
                vcx.update(|_, cx| assert!(ed.read(cx).card_drag().is_none()));
            });
        }
    }
}

// Without the padding hit in PaintedPress::capture neither wrapper finds a caret.
#[test]
fn closing_an_unchanged_formula_keeps_table_and_code_padding() {
    for split in [false, true] {
        for (body, cell) in [("| Name |\n| --- |\n| alpha |\n", Some((1, 0))), ("~~~\nalpha\n~~~\n", None)] {
            note(split, &format!("{ABOVE}{body}"), |ed, vcx| {
                unchanged_formula(ed, vcx, TextPath::top(0), false);
                let path = TextPath { cell, ..TextPath::top(6) };
                let pos = vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    let b = e.painted[&path].0;
                    let pos = point(b.left() - px(2.0), b.center().y);
                    if let Some((r, c)) = cell {
                        assert_eq!(e.table_hits.cell_at(pos), Some((TextPath::top(6), r, c)));
                    } else {
                        assert_eq!(e.code_body_at(pos), Some(path.clone()));
                    }
                    pos
                });
                press(vcx, pos, false, 1);
                release(vcx, pos, false, 1);
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    assert!(e.math_pop.is_none());
                    assert_eq!(e.caret, Caret { path, at: 0 });
                });
            });
        }
    }
}

// Without press_atom_path the release never opens the footnote source.
#[test]
fn closing_a_formula_keeps_the_footnote_press() {
    for split in [false, true] {
        note(split, &format!("{ABOVE}[^abc]: definition\n"), |ed, vcx| {
            unchanged_formula(ed, vcx, TextPath::top(0), false);
            let path = TextPath::top(6);
            let pos = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let hits = e.math_edit.atom_hits.borrow();
                hits.iter().find(|(p, _)| *p == path).expect("definition pill").1.center()
            });
            press(vcx, pos, false, 1);
            release(vcx, pos, false, 1);
            vcx.update(|_, cx| assert!(ed.read(cx).is_raw_block_open(&path)));
        });
    }
}

// Without keeping the raw leaf's slot, the press is lost inside this same quote.
#[test]
fn display_and_selectable_html_in_one_quote() {
    let text = "> $$x$$\n>\n> one\n>\n> two\n>\n> three\n>\n> four\n>\n> five\n>\n> <div>alpha beta</div>\n";
    for split in [false, true] {
        for erase in [false, true] {
            note(split, text, |ed, vcx| {
                let child = |ix| TextPath { steps: vec![marklore_core::edit::Step::Quote(ix)], ..TextPath::top(0) };
                unchanged_formula(ed, vcx, child(0), true);
                if erase {
                    vcx.simulate_keystrokes("ctrl-a backspace");
                }
                let slot = |ix| marklore_core::Document::raw_html_path(&child(ix), 0);
                let pos = position(ed, vcx, &Caret { path: slot(6), at: 7 });
                press(vcx, pos, false, 1);
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    assert!(e.math_pop.is_none());
                    assert_eq!(e.caret, Caret { path: slot(if erase { 5 } else { 6 }), at: 7 });
                });
                release(vcx, pos, false, 1);
            });
        }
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
            let immediate = vcx.update(|w, cx| {
                assert!(w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx));
                let e = ed.read(cx);
                let top = e.list.logical_scroll_top();
                (top.item_ix, f32::from(top.offset_in_item))
            });
            vcx.update(|w, cx| w.draw(cx).clear(cx));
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
                assert!(scroll_after(immediate, before), "scroll must begin before paint");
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
            let target = vcx.update(|w, cx| {
                assert!(w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx));
                ed.read(cx).smooth_scroll.caret_remaining()
            });
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            if vcx.update(|_, cx| ed.read(cx).smooth_scroll.following_caret()) {
                assert!(target.is_some_and(|d| d > 0.0), "missing pre-paint target");
                started_on_first_paint = true;
                break;
            }
        }
        assert!(started_on_first_paint, "first frame after `down` at lower edge must have glide under way");
    });
}

// Restoring forget_paint on a vertical shift loses the new paragraph's
// layout between dispatches, before GPUI can draw for the second key.
#[test]
fn reduced_motion_keeps_the_next_line_after_entering_a_paragraph() {
    let text = "first line  \nsecond line\n\n".repeat(40);
    note(false, &text, |ed, vcx| {
        vcx.simulate_resize(size(px(1000.0), px(360.0)));
        vcx.run_until_parked();
        for _ in 0..30 {
            let crossed = vcx.update(|w, cx| {
                let before = ed.read(cx).list.logical_scroll_top();
                let block = ed.read(cx).caret.path.block;
                assert!(w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx));
                let e = ed.read(cx);
                if e.caret.path.block == block || e.list.logical_scroll_top() == before {
                    return false;
                }
                let (_, lay) = e.active_layout().expect("line layout after the vertical scroll");
                // The hard break itself belongs to the second line's range.
                let second = lay.flat.text.find("second").unwrap();
                assert_eq!(e.caret, caret(block + 1, 0));
                assert!(w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx));
                assert_eq!(ed.read(cx).caret, caret(block + 1, second));
                true
            });
            if crossed {
                return;
            }
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        }
        panic!("no down key scrolled into a painted paragraph");
    });
}

// Without the on_editor_action step there is no new destination before
// paint. Losing a tick or jumping to the destination breaks the step ratio.
#[test]
fn repeated_down_reaims_and_moves_each_frame() {
    crate::smooth_scroll::with_refresh_period_ms(16.0, || {
        let text = "line  \n".repeat(60);
        note(false, &text, |ed, vcx| {
            vcx.update(|_, cx| cx.set_reduce_motion(false));
            vcx.simulate_resize(size(px(1000.0), px(360.0)));
            vcx.run_until_parked();
            let mut steps = 0;
            let mut previous = 0.0;
            for _ in 0..40 {
                let (offset, distance) = vcx.update(|w, cx| {
                    assert!(w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx));
                    let e = ed.read(cx);
                    let (bounds, lay) = &e.painted[&e.caret.path];
                    let bottom = bounds.top() + lay.caret_rect(e.caret.at, e.upstream).bottom();
                    let beyond = bottom + e.style.size * 0.75 - e.list.viewport_bounds().bottom();
                    let distance = e.smooth_scroll.caret_remaining();
                    if beyond > px(0.0) {
                        let left = distance.expect("down must re-aim before paint");
                        assert!((left - f64::from(f32::from(beyond))).abs() < 0.1);
                    }
                    (e.list.estimated_scroll_metrics().0, distance)
                });
                vcx.update(|w, cx| w.draw(cx).clear(cx));
                let Some(left) = distance else {
                    assert_eq!(steps, 0, "glide interrupted");
                    continue;
                };
                vcx.executor().advance_clock(std::time::Duration::from_millis(16));
                vcx.update(|w, cx| { w.simulate_next_frame(cx); });
                vcx.update(|w, cx| w.draw(cx).clear(cx));
                let after = vcx.update(|_, cx| ed.read(cx).list.estimated_scroll_metrics().0);
                let step = f64::from(f32::from(after - offset));
                assert!(step > 0.0 && step < left, "frame {steps}: step={step}, remaining={left}");
                let ratio = step / left;
                if steps > 0 {
                    assert!((ratio - previous).abs() < 0.01, "frame {steps}: {previous} -> {ratio}");
                }
                previous = ratio;
                steps += 1;
                if steps == 8 {
                    return;
                }
            }
            panic!("expected eight consecutive scrolling frames, got {steps}");
        });
    });
}

#[test]
fn caret_glide_reverses_next_frame_and_stops_when_back_in_view() {
    let tall: String = (0..48).map(|i| format!("Tall line {i}  \n")).collect();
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

        // Keys alone do not run frame callbacks. Enter the paragraph on a
        // settled page and measure that its first line really is above the toolbar.
        for _ in 0..12 {
            vcx.simulate_keystrokes("down");
            settle_glide(vcx);
        }
        vcx.update(|_, cx| assert_eq!(ed.read(cx).caret, caret(12, 0)));
        for _ in 0..30 {
            vcx.simulate_keystrokes("down");
            settle_glide(vcx);
            if vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.caret.path.block, 12);
                let (b, lay) = &e.painted[&e.caret.path];
                b.top() + lay.caret_rect(0, false).bottom() < e.list.viewport_bounds().top() + e.toolbar_cover()
            }) {
                break;
            }
        }

        let step_down_into_glide = |vcx: &mut VisualTestContext| {
            for _ in 0..25 {
                let gliding = vcx.update(|w, cx| {
                    assert!(w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx));
                    ed.read(cx).smooth_scroll.caret_remaining().is_some_and(|d| d > 0.0)
                });
                vcx.update(|w, cx| w.draw(cx).clear(cx));
                if gliding {
                    vcx.executor().advance_clock(crate::motion::refresh_period());
                    vcx.update(|w, cx| { w.simulate_next_frame(cx); });
                    vcx.update(|w, cx| w.draw(cx).clear(cx));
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
            let e = ed.read(cx);
            assert_eq!(e.caret.path.block, 12);
            let (b, lay) = &e.painted[&e.caret.path];
            let first = b.top() + lay.caret_rect(0, false).bottom();
            let edge = e.list.viewport_bounds().top() + e.toolbar_cover();
            assert!(first < edge, "first line bottom={first:?} visible top={edge:?}");
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("ctrl-up").unwrap(), cx));
            assert_eq!(ed.read(cx).caret, caret(12, 0));
            assert!(ed.read(cx).smooth_scroll.caret_remaining().is_some_and(|d| d < 0.0));
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        assert!(vcx.update(|_, cx| ed.read(cx).smooth_scroll.following_caret()));
        vcx.executor().advance_clock(crate::motion::refresh_period());
        vcx.update(|w, cx| { w.simulate_next_frame(cx); });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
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
            settle_glide(vcx);
        }
        step_down_into_glide(vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("up").unwrap(), cx));
            assert_eq!(ed.read(cx).smooth_scroll.caret_remaining(), None, "stop on the first up");
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|_, cx| {
            assert!(!ed.read(cx).smooth_scroll.following_caret(), "caret inside viewport must cancel caret glide");
        });
        let stopped = scroll_pos(ed, vcx);
        vcx.executor().advance_clock(crate::motion::refresh_period());
        vcx.update(|w, cx| { w.simulate_next_frame(cx); });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        assert_eq!(scroll_pos(ed, vcx), stopped, "cancelled caret glide must not drift on next frame");
    });
}
