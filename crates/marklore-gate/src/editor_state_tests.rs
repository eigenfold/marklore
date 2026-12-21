//! Editor state owners driven through `Editor` itself: the save baseline,
//! `dirty`/`doc_rev` and the Source sync state change only through their
//! methods, and those methods keep their invariants.

#![cfg(feature = "shot")]

use std::path::PathBuf;

use gpui::{App, AppContext, Entity};
use marklore_core::Document;

use super::Editor;

/// A file-backed editor on `text`, as a tab opens it (no window).
pub(crate) fn test_editor(path: PathBuf, text: &str, cx: &mut App) -> Entity<Editor> {
    let style = test_style();
    cx.new(|cx| Editor::from_text(path, text.into(), None, style, "test", 100, PathBuf::new(), cx))
}

/// `test_editor` as the root of a window, which draws it whenever it is notified
/// (its render path runs); `init` runs on it before the first draw.
pub(crate) fn test_editor_in_window(
    path: PathBuf,
    text: &str,
    cx: &mut gpui::TestAppContext,
    init: impl FnOnce(&mut Editor, &mut gpui::Context<Editor>),
) -> Entity<Editor> {
    let style = test_style();
    let text = text.to_string();
    let window = cx.add_window(|_, cx| {
        let mut ed = Editor::from_text(path, text.into(), None, style, "test", 100, PathBuf::new(), cx);
        init(&mut ed, cx);
        ed
    });
    window.root(cx).unwrap()
}

fn test_style() -> crate::textblock::TextStyle {
    let font = gpui::font("sans");
    crate::textblock::TextStyle {
        font: font.clone(),
        mono: font,
        size: gpui::px(16.0),
        color: gpui::Hsla::default(),
        muted: gpui::Hsla::default(),
        link: gpui::Hsla::default(),
        code_bg: gpui::Hsla::default(),
        caret: gpui::Hsla::default(),
        selection: gpui::Hsla::default(),
        line_height: 1.7,
        cjk: "".into(),
        dpr: 1.0,
    }
}

#[test]
fn swap_document_leaves_a_note_draft_alone() {
    gpui::TestAppContext::single().update(|cx| {
        let ed = test_editor(PathBuf::from("Note.md"), "# Saved\n", cx);
        ed.update(cx, |ed, cx| {
            ed.apply_document_text("# Draft\n".into(), true, cx);
            let rev = ed.doc_rev;
            assert!(ed.has_changes());
            ed.swap_document(Document::open("# Folder\n"), "# Folder\n".into());
            assert_eq!(ed.file_text(), "# Draft\n");
            assert_eq!(ed.saved_text().as_str(), "# Saved\n");
            assert!(ed.has_changes());
            assert_eq!(ed.doc_rev, rev);
        });
    });
}

#[test]
fn swap_document_retitles_a_generated_folder_index() {
    gpui::TestAppContext::single().update(|cx| {
        let ed = test_editor(PathBuf::new(), "", cx);
        ed.update(cx, |ed, _| {
            ed.index_view = Some(crate::indexview::IndexViewState::new_generated(PathBuf::from("Folder")));
            assert!(ed.is_generated_index());
            let rev = ed.doc_rev;
            ed.swap_document(Document::open("# Folder\n"), "# Folder\n".into());
            assert_eq!(ed.doc.save(), "# Folder\n");
            assert_eq!(ed.saved_text().as_str(), "# Folder\n");
            assert_eq!(ed.doc_rev, rev.wrapping_add(1));
        });
    });
}

mod drag {
    use super::*;
    use crate::modes::Mode;
    use gpui::{Modifiers, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point, Window, point, px};
    use marklore_core::edit::{Caret, TextPath};

    fn with_note(text: &str, mode: Mode, test: impl FnOnce(&Entity<Editor>, &mut Window, &mut App)) {
        in_note(text, mode, |ed, vcx| vcx.update(|w, cx| test(ed, w, cx)));
    }

    fn in_note(text: &str, mode: Mode, test: impl FnOnce(&Entity<Editor>, &mut gpui::VisualTestContext)) {
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("Drag.md".into(), text.into(), None, test_style(), "test", 100, PathBuf::new(), cx)
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
        vcx.run_until_parked();
        test(&ed, vcx);
    }

    fn position(ed: &Editor, path: &TextPath, at: usize) -> Point<Pixels> {
        let (bounds, layout) = &ed.painted[path];
        let r = layout.caret_rect(at, false);
        let pos = bounds.origin + r.origin + point(px(1.0), r.size.height * 0.5);
        assert!(ed.effective_drag_viewport().contains(&pos));
        pos
    }

    fn movement(position: Point<Pixels>) -> MouseMoveEvent {
        MouseMoveEvent { position, pressed_button: Some(MouseButton::Left), modifiers: Modifiers::default() }
    }

    fn up(position: Point<Pixels>) -> MouseUpEvent {
        MouseUpEvent { position, button: MouseButton::Left, modifiers: Modifiers::default(), click_count: 1 }
    }

    const TEXT: &str = "first paragraph\n\nsecond paragraph\n\nthird paragraph\n";

    #[test]
    fn source_release_replaces_queued_moves_through_window_dispatch() {
        use gpui::{MouseDownEvent, PlatformInput};
        with_note(TEXT, Mode::Source, |ed, w, cx| {
            let src = ed.read(cx).modes.source.clone().unwrap();
            let start = TEXT.find("second").unwrap() + 1;
            let end = TEXT.find("third").unwrap() + 3;
            let [down, middle, last, release] = [start, start + 3, end - 2, end]
                .map(|at| src.read(cx).point_for_offset(at).expect("visible source offset"));
            w.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left, position: down, modifiers: Modifiers::default(),
                click_count: 1, first_mouse: false,
            }), cx);
            for point in [middle, last] {
                w.dispatch_event(PlatformInput::MouseMove(movement(point)), cx);
            }
            assert_eq!(src.read(cx).buf.sel(), start..start);
            w.dispatch_event(PlatformInput::MouseUp(up(release)), cx);
            assert_eq!(src.read(cx).buf.sel(), start..end);
            w.simulate_next_frame(cx);
            assert_eq!(src.read(cx).buf.sel(), start..end);
        });
    }

    /// Each frame of a wheel glide moves the page under a pointer that is held
    /// down and still: the selection's end is at the pointer in every one.
    #[test]
    fn wheel_during_a_drag_keeps_the_end_at_the_pointer() {
        use gpui::{MouseDownEvent, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        for mode in [Mode::Edit, Mode::Read, Mode::Source] {
            in_note(&text, mode, |ed, vcx| {
                let source = mode == Mode::Source;
                // Where byte 12 of paragraph `ix` is.
                let place = |ix: usize, cx: &App| {
                    let e = ed.read(cx);
                    if source {
                        let at = text.find(&format!("number {ix} ")).unwrap() + 2;
                        e.modes.source.as_ref().unwrap().read(cx).point_for_offset(at).expect("visible line")
                    } else {
                        position(e, &TextPath::top(ix), 12)
                    }
                };
                let end = |vcx: &mut gpui::VisualTestContext| {
                    vcx.update(|_, cx| {
                        if source {
                            let src = ed.read(cx).modes.source.clone().unwrap();
                            let at = src.read(cx).buf.head;
                            (at, src.read(cx).point_for_offset(at).expect("the end's line is painted"))
                        } else {
                            ed.update(cx, |e, _| {
                                e.sync_cached_hit_positions();
                                let end = e.sel().expect("a selection").1;
                                (end.path.block, position(e, &end.path, end.at))
                            })
                        }
                    })
                };
                let top = |vcx: &mut gpui::VisualTestContext| {
                    vcx.update(|_, cx| {
                        let e = ed.read(cx);
                        if source { e.modes.source.as_ref().unwrap().read(cx).list.logical_scroll_top() } else { e.list.logical_scroll_top() }
                    })
                };
                let (down, held) = vcx.update(|_, cx| (place(1, cx), place(5, cx)));
                let send = |ev: PlatformInput, vcx: &mut gpui::VisualTestContext| {
                    vcx.update(|w, cx| { w.dispatch_event(ev, cx); });
                    vcx.run_until_parked();
                };
                let frame = |vcx: &mut gpui::VisualTestContext| {
                    vcx.update(|w, cx| { w.simulate_next_frame(cx); });
                    vcx.run_until_parked();
                };
                send(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position: down, modifiers: Modifiers::default(),
                    click_count: 1, first_mouse: false,
                }), vcx);
                send(PlatformInput::MouseMove(movement(held)), vcx);
                frame(vcx);
                let (before, at) = end(vcx);
                assert!((at.y - held.y).abs() < px(2.0), "{mode:?}: the drag starts at the pointer");
                let mut last = before;
                for lines in [-30.0, 12.0] {
                    send(PlatformInput::Scroll(ScrollEvent {
                        position: held, delta: ScrollDelta::Lines(point(0.0, lines)),
                        modifiers: Modifiers::default(), touch_phase: TouchPhase::Moved,
                        source: Default::default(),
                    }), vcx);
                    let (mut frames, mut was) = (0, top(vcx));
                    loop {
                        frame(vcx);
                        frames += 1;
                        let (_, at) = end(vcx);
                        assert!((at.y - held.y).abs() < px(45.0), "{mode:?}, frame {frames}: {at:?} is not at {held:?}");
                        let now = top(vcx);
                        if now == was { break; }
                        was = now;
                        assert!(frames < 200, "{mode:?}: the glide ends");
                    }
                    assert!(frames > 3, "{mode:?}: the page glides");
                    let (now, _) = end(vcx);
                    assert!(if lines < 0.0 { now > last } else { now < last }, "{mode:?}: {last} to {now}");
                    last = now;
                }
                send(PlatformInput::MouseUp(up(held)), vcx);
                assert_eq!(end(vcx).0, last, "{mode:?}: the release keeps the end");
            });
        }
    }

    #[test]
    fn mouse_up_supersedes_a_move_before_the_frame() {
        with_note(TEXT, Mode::Edit, |ed, w, cx| {
            let start = Caret { path: TextPath::top(0), at: 1 };
            let end = Caret { path: TextPath::top(2), at: 5 };
            ed.update(cx, |e, cx| {
                e.click(start.clone(), false, 1, None, w, cx);
                e.drag_move(&movement(position(e, &TextPath::top(1), 3)), w, cx);
                assert_eq!(e.caret, start);
                e.release_at(&up(position(e, &end.path, end.at)), w, cx);
                assert!(!e.dragging);
                assert_eq!(e.sel(), Some((start.clone(), end.clone())));
            });
            w.simulate_next_frame(cx);
            assert_eq!(ed.read(cx).sel(), Some((start, end)));
        });
    }

    #[test]
    fn one_write_matches_every_move_across_blocks_in_both_modes() {
        for mode in [Mode::Edit, Mode::Read] {
            with_note(TEXT, mode, |ed, w, cx| {
                let start = Caret { path: TextPath::top(0), at: 2 };
                let moves = [(0, 6), (2, 4), (1, 3), (2, 7)]
                    .map(|(ix, at)| movement(position(ed.read(cx), &TextPath::top(ix), at)));
                let run = |every: bool, w: &mut Window, cx: &mut App| {
                    ed.update(cx, |e, cx| e.click(start.clone(), false, 1, None, w, cx));
                    let before = ed.read(cx).drag_state().head_writes;
                    for ev in &moves {
                        ed.update(cx, |e, cx| e.drag_move(ev, w, cx));
                        if every { w.simulate_next_frame(cx); }
                    }
                    if !every {
                        assert_eq!(ed.read(cx).drag_state().head_writes, before);
                        w.simulate_next_frame(cx);
                        assert_eq!(ed.read(cx).drag_state().head_writes, before + 1);
                    }
                    ed.update(cx, |e, cx| {
                        e.release(w, cx);
                        (e.sel(), e.sel_edge().clone(), e.upstream)
                    })
                };
                let reference = run(true, w, cx);
                assert_eq!(reference.0, Some((start.clone(), Caret { path: TextPath::top(2), at: 7 })));
                assert_eq!(run(false, w, cx), reference);
            });
        }
    }

    #[test]
    fn crossing_a_cell_and_returning_before_draw_still_selects_cells() {
        with_note("| left | right |\n| --- | --- |\n| alpha | bravo |\n", Mode::Edit, |ed, w, cx| {
            let cell = |col| TextPath { cell: Some((1, col)), ..TextPath::top(0) };
            let run = |every: bool, w: &mut Window, cx: &mut App| {
                ed.update(cx, |e, cx| e.click(Caret { path: cell(0), at: 1 }, false, 1, None, w, cx));
                let before = ed.read(cx).drag_state().head_writes;
                for col in [1, 0] {
                    let ev = movement(position(ed.read(cx), &cell(col), 2));
                    ed.update(cx, |e, cx| e.drag_move(&ev, w, cx));
                    if every { w.simulate_next_frame(cx); }
                }
                w.simulate_next_frame(cx);
                ed.update(cx, |e, cx| {
                    if !every { assert_eq!(e.drag_state().head_writes, before + 1); }
                    e.release(w, cx);
                    e.cells.sel.clone().expect("a rectangle, not text")
                })
            };
            let reference = run(true, w, cx);
            assert_eq!((reference.anchor, reference.head), ((1, 0), (1, 0)));
            assert_eq!(run(false, w, cx), reference);
        });
    }
}
