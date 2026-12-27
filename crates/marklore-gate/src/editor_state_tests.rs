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
    cx.new(|cx| Editor::from_text(path, text.into(), None, style, "test", 18, PathBuf::new(), cx))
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
        let mut ed = Editor::from_text(path, text.into(), None, style, "test", 18, PathBuf::new(), cx);
        init(&mut ed, cx);
        ed
    });
    window.root(cx).unwrap()
}

pub(crate) fn test_style() -> crate::textblock::TextStyle {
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
fn swap_generated_index_document_leaves_a_note_draft_alone() {
    gpui::TestAppContext::single().update(|cx| {
        let ed = test_editor(PathBuf::from("Note.md"), "# Saved\n", cx);
        ed.update(cx, |ed, cx| {
            ed.apply_document_text("# Draft\n".into(), true, cx);
            let rev = ed.doc_rev;
            assert!(ed.has_changes());
            ed.swap_generated_index_document(Document::open("# Folder\n"), "# Folder\n".into());
            assert_eq!(ed.file_text(), "# Draft\n");
            assert_eq!(ed.saved_text().as_str(), "# Saved\n");
            assert!(ed.has_changes());
            assert_eq!(ed.doc_rev, rev);
        });
    });
}

#[test]
fn swap_generated_index_document_retitles_a_generated_folder_index() {
    gpui::TestAppContext::single().update(|cx| {
        let ed = test_editor(PathBuf::new(), "", cx);
        ed.update(cx, |ed, _| {
            ed.index_view = Some(crate::indexview::IndexViewState::new_generated(PathBuf::from("Folder")));
            assert!(ed.is_generated_index());
            let rev = ed.doc_rev;
            ed.swap_generated_index_document(Document::open("# Folder\n"), "# Folder\n".into());
            assert_eq!(ed.doc.save(), "# Folder\n");
            assert_eq!(ed.saved_text().as_str(), "# Folder\n");
            assert_eq!(ed.doc_rev, rev.wrapping_add(1));
        });
    });
}

mod list_width {
    use super::*;
    use crate::modes::{begin_frame_probe, take_frame_probe};
    use gpui::{Context, IntoElement, ParentElement, Render, Styled, VisualTestContext, Window, div, px};
    use marklore_core::edit::TextPath;

    struct Pane {
        editor: Entity<Editor>,
        width: f32,
        alternate: bool,
    }

    impl Render for Pane {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let last = self.editor.read(cx).list.viewport_bounds().size.width;
            let width = if self.alternate && last == px(self.width) { 600.0 } else { self.width };
            div().size_full().child(div().w(px(width)).h_full().child(self.editor.clone()))
        }
    }

    // Test windows have no platform frame loop. Deliver only callbacks the
    // window requested, with a bound so a redraw loop fails the test.
    fn settle(vcx: &mut VisualTestContext) {
        for _ in 0..8 {
            vcx.run_until_parked();
            if vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0 {
                return;
            }
        }
        panic!("the pane kept asking for frames");
    }

    fn measured(editor: &Entity<Editor>, width: f32, vcx: &VisualTestContext) {
        editor.read_with(vcx, |e, _| {
            assert_eq!(e.last_list_w, width);
            assert_eq!(e.list.viewport_bounds().size.width, px(width));
            for ix in 0..2 {
                let row = e.list.bounds_for_item(ix).expect("visible row measured");
                assert_eq!(row.size.width, px(width - 2.0 * crate::shell_style::space::S6));
                assert!(row.size.height > px(0.0));
            }
        });
    }

    fn in_pane(test: impl FnOnce(Entity<Pane>, Entity<Editor>, &mut VisualTestContext)) {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut first = None;
        let (pane, vcx) = cx.add_window_view(|_, cx| {
            let editor = test_editor("Pane.md".into(), "First paragraph.\n\nSecond paragraph.\n", cx);
            // Count only width requests on open, independently of background measurement.
            editor.read(cx).list.pause_idle_measure(true);
            first = Some(begin_frame_probe(editor.entity_id(), TextPath::top(0), None));
            cx.observe(&editor, |_, _, cx| cx.notify()).detach();
            Pane { editor, width: 600.0, alternate: false }
        });
        let editor = pane.read_with(vcx, |pane, _| pane.editor.clone());
        measured(&editor, 600.0, vcx);
        settle(vcx);
        assert_eq!(take_frame_probe().len(), 1, "first layout already knows the pane width");
        drop(first);
        editor.read_with(vcx, |e, _| e.list.pause_idle_measure(false));
        test(pane, editor, vcx);
    }

    #[test]
    fn a_pane_width_change_draws_one_more_frame_and_then_stops() {
        // During a tab drag idle measurement cannot supply a frame for us.
        for paused in [false, true] {
            in_pane(|pane, editor, vcx| {
                editor.read_with(vcx, |e, _| e.list.pause_idle_measure(paused));
                let _probe = begin_frame_probe(editor.entity_id(), TextPath::top(0), None);
                pane.update(vcx, |pane, cx| {
                    pane.width = 420.0;
                    cx.notify();
                });
                settle(vcx);
                assert_eq!(take_frame_probe().len(), 2, "resize and follow-up");
                measured(&editor, 420.0, vcx);

                let _probe = begin_frame_probe(editor.entity_id(), TextPath::top(0), None);
                editor.update(vcx, |_, cx| cx.notify());
                settle(vcx);
                assert_eq!(take_frame_probe().len(), 1, "unchanged width");
                measured(&editor, 420.0, vcx);
            });
        }
    }

    #[test]
    fn a_width_that_reverses_on_the_follow_up_frame_stops_there() {
        in_pane(|pane, editor, vcx| {
            let _probe = begin_frame_probe(editor.entity_id(), TextPath::top(0), None);
            pane.update(vcx, |pane, cx| {
                pane.width = 420.0;
                pane.alternate = true;
                cx.notify();
            });
            measured(&editor, 420.0, vcx);
            settle(vcx);
            assert_eq!(take_frame_probe().len(), 2);
            measured(&editor, 600.0, vcx);
        });
    }

    #[test]
    fn ending_live_resize_takes_the_final_width_without_another_event() {
        in_pane(|pane, editor, vcx| {
            editor.read_with(vcx, |e, cx| e.set_window_live_resize(true, cx));
            let _probe = begin_frame_probe(editor.entity_id(), TextPath::top(0), None);
            pane.update(vcx, |pane, cx| {
                pane.width = 420.0;
                cx.notify();
            });
            settle(vcx);
            assert_eq!(take_frame_probe().len(), 1);
            editor.update(vcx, |e, cx| e.settle_window_resize(true, cx));
            settle(vcx);
            measured(&editor, 420.0, vcx);
        });
    }
}

/// Rows are painted past the note's edges and hear every press in the window:
/// one on the tab bar, or on what lies over the note, is not theirs.
mod outside_presses {
    use super::*;
    use crate::modes::Mode;
    use gpui::{
        Context, InteractiveElement, IntoElement, Modifiers, MouseButton, ParentElement, Pixels, Point, Render, Styled,
        VisualTestContext, Window, div, point, px,
    };
    use marklore_core::edit::{Caret, TextPath};

    const BAR: f32 = 240.0;
    const COVER: f32 = 480.0;
    const HEIGHT: f32 = 700.0;

    /// The note under a bar, with a panel over its lower part.
    struct Pane {
        editor: Entity<Editor>,
    }

    impl Render for Pane {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .child(div().h(px(BAR)).w_full().flex_none())
                .child(div().w_full().h(px(HEIGHT - BAR)).child(self.editor.clone()))
                .child(div().absolute().left_0().top(px(COVER)).w_full().h(px(HEIGHT - COVER)).occlude())
        }
    }

    /// A point in the text of a painted paragraph whose line lies between `top` and `bottom`.
    fn text_between(vcx: &mut VisualTestContext, ed: &Entity<Editor>, top: f32, bottom: f32) -> (usize, Point<Pixels>) {
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let mut found: Vec<_> = e
                .painted
                .iter()
                .filter_map(|(path, (bounds, lay))| {
                    let line = lay.caret_rect(3, false);
                    let at = bounds.origin + line.origin + point(px(1.0), line.size.height * 0.5);
                    (at.y > px(top) && at.y < px(bottom)).then_some((path.block, at))
                })
                .collect();
            found.sort_by_key(|(block, _)| *block);
            *found.first().unwrap_or_else(|| panic!("no paragraph is painted between {top} and {bottom}"))
        })
    }

    fn check(mode: Mode) {
        let text: String = (0..80).map(|i| format!("Paragraph number {i} here.\n\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (pane, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(|cx| {
                Editor::from_text("Bar.md".into(), text, None, test_style(), "test", 18, PathBuf::new(), cx)
            });
            cx.observe(&editor, |_, _, cx| cx.notify()).detach();
            Pane { editor }
        });
        let ed = pane.read_with(vcx, |pane, _| pane.editor.clone());
        vcx.simulate_resize(gpui::size(px(1000.0), px(HEIGHT)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
        vcx.run_until_parked();
        // Rows go on being painted above the note only while it scrolls as by the wheel.
        for _ in 0..6 {
            vcx.update(|w, cx| {
                let list = ed.read(cx).list.clone();
                list.scroll_by_as_wheel(px(200.0), ed.entity_id(), w, cx);
            });
            vcx.run_until_parked();
        }
        ed.update(vcx, |e, _| e.sync_cached_hit_positions());

        let state = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                (e.caret.clone(), e.sel(), e.dragging)
            })
        };
        let press = |vcx: &mut VisualTestContext, at: Point<Pixels>| {
            vcx.simulate_mouse_move(at, None, Modifiers::default());
            vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
        };
        let release = |vcx: &mut VisualTestContext, at: Point<Pixels>| {
            vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
        };

        let before = state(vcx);
        for (top, bottom, place) in [(0.0, BAR - 4.0, "the bar above"), (COVER + 4.0, HEIGHT, "the panel over the note")] {
            let (block, at) = text_between(vcx, &ed, top, bottom);
            press(vcx, at);
            assert_eq!(state(vcx), before, "{mode:?}: a press on {place} reached paragraph {block}");
            release(vcx, at);
            assert_eq!(state(vcx), before, "{mode:?}: a click on {place} reached paragraph {block}");
        }

        let (block, at) = text_between(vcx, &ed, BAR + 80.0, COVER - 4.0);
        press(vcx, at);
        assert_eq!(state(vcx).0, Caret { path: TextPath::top(block), at: 3 }, "{mode:?}: a press on the text still counts");
        release(vcx, at);
    }

    #[test]
    fn a_press_beside_or_over_the_note_leaves_the_caret_in_edit() {
        check(Mode::Edit);
    }

    #[test]
    fn a_press_beside_or_over_the_note_leaves_the_caret_in_read() {
        check(Mode::Read);
    }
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
            Editor::from_text("Drag.md".into(), text.into(), None, test_style(), "test", 18, PathBuf::new(), cx)
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
        vcx.run_until_parked();
        test(&ed, vcx);
    }

    fn position(ed: &Editor, path: &TextPath, at: usize) -> Point<Pixels> {
        let Some((bounds, layout)) = ed.painted.get(path) else {
            let mut placed: Vec<_> = ed.painted.keys().map(|p| p.block).collect();
            placed.sort_unstable();
            panic!(
                "{path:?} has no place; in view {:?}, held {:?}, placed {placed:?}, rows with a place {}",
                ed.list.laid_out_item_range(),
                ed.list.retained_item_range(),
                ed.drag.row_ys.len(),
            );
        };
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

    /// A key, or text from an input method, that comes before the frame finds the
    /// selection as the pointer left it, not as the last frame drew it.
    #[test]
    fn input_before_the_frame_finds_the_dragged_selection() {
        use gpui::{EntityInputHandler, Keystroke, MouseDownEvent, PlatformInput};
        for typed in [false, true] {
            with_note(TEXT, Mode::Source, |ed, w, cx| {
                let src = ed.read(cx).modes.source.clone().unwrap();
                let (start, end) = (2, TEXT.find("second").unwrap() + 3);
                let [down, held] = [start, end].map(|at| src.read(cx).point_for_offset(at).expect("visible source offset"));
                w.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position: down, modifiers: Modifiers::default(),
                    click_count: 1, first_mouse: false,
                }), cx);
                w.dispatch_event(PlatformInput::MouseMove(movement(held)), cx);
                assert_eq!(src.read(cx).buf.sel(), start..start);
                if typed {
                    src.update(cx, |s, cx| s.replace_text_in_range(None, "X", w, cx));
                    assert_eq!(src.read(cx).buf.text, format!("{}X{}", &TEXT[..start], &TEXT[end..]));
                } else {
                    w.dispatch_keystroke(Keystroke::parse("f9").unwrap(), cx);
                    assert_eq!(src.read(cx).buf.sel(), start..end);
                }
            });
            with_note(TEXT, Mode::Edit, |ed, w, cx| {
                let (start, end) = (Caret { path: TextPath::top(0), at: 2 }, Caret { path: TextPath::top(0), at: 9 });
                ed.update(cx, |e, cx| {
                    e.click(start.clone(), false, 1, None, w, cx);
                    e.drag_move(&movement(position(e, &end.path, end.at)), w, cx);
                    assert_eq!(e.caret, start);
                });
                if typed {
                    ed.update(cx, |e, cx| e.replace_text_in_range(None, "X", w, cx));
                    let text = ed.read(cx).doc.flat(&start.path).unwrap().text.to_string();
                    assert_eq!(text, format!("fiX{}", &"first paragraph"[9..]));
                } else {
                    w.dispatch_keystroke(Keystroke::parse("f9").unwrap(), cx);
                    assert_eq!(ed.read(cx).sel(), Some((start, end)));
                }
            });
        }
    }

    /// A press may scroll its line clear of the view's edge: letting go without
    /// having moved selects nothing, whatever line is under the pointer by then.
    #[test]
    fn a_click_on_a_page_that_moves_selects_nothing() {
        use gpui::{MouseDownEvent, PlatformInput};
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        for mode in [Mode::Edit, Mode::Source] {
            in_note(&text, mode, |ed, vcx| {
                let at = text.find("number 5 ").unwrap() + 2;
                let source = ed.read_with(vcx, |e, _| e.modes.source.clone()).filter(|_| mode == Mode::Source);
                let down = vcx.update(|_, cx| match &source {
                    Some(src) => src.read(cx).point_for_offset(at).expect("visible line"),
                    None => position(ed.read(cx), &TextPath::top(5), 12),
                });
                vcx.update(|w, cx| w.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position: down, modifiers: Modifiers::default(),
                    click_count: 1, first_mouse: false,
                }), cx));
                vcx.run_until_parked();
                vcx.update(|_, cx| {
                    match &source {
                        Some(src) => src.update(cx, |s, cx| { s.list.scroll_by(px(96.0)); cx.notify(); }),
                        None => ed.update(cx, |e, cx| { e.list.scroll_by(px(96.0)); cx.notify(); }),
                    }
                });
                vcx.run_until_parked();
                vcx.update(|w, cx| w.dispatch_event(PlatformInput::MouseUp(up(down)), cx));
                vcx.run_until_parked();
                vcx.update(|_, cx| match &source {
                    Some(src) => assert_eq!(src.read(cx).buf.sel(), at..at),
                    None => assert_eq!(ed.read(cx).sel(), None),
                });
            });
        }
    }

    /// A caret shown where the page is leaves a glide of the source alone; one
    /// that the page has to be scrolled to ends it.
    #[test]
    fn only_a_caret_out_of_view_ends_a_glide_of_the_source() {
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        in_note(&text, Mode::Source, |ed, vcx| {
            let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
            let at = |i: usize| text.find(&format!("number {i} ")).unwrap() + 2;
            // Whether showing the caret at `to` started or ended a glide.
            let ends = |to: usize, vcx: &mut gpui::VisualTestContext| {
                let before = src.read_with(vcx, |s, _| s.smooth.generation());
                vcx.update(|_, cx| src.update(cx, |s, cx| s.go(to, false, cx)));
                vcx.run_until_parked();
                src.read_with(vcx, |s, _| s.smooth.generation()) != before
            };
            assert!(!ends(at(5), vcx), "in view");
            // Its line at the very top, without the margin a caret is given.
            vcx.update(|_, cx| src.update(cx, |s, cx| {
                s.list.scroll_to(gpui::ListOffset { item_ix: 20, offset_in_item: px(0.0) });
                cx.notify();
            }));
            vcx.run_until_parked();
            assert!(ends(at(10), vcx), "at the edge");
            assert!(ends(at(250), vcx), "far below");
        });
    }

    /// Stepping to a match in view ends a glide, which would carry it out again.
    #[test]
    fn a_match_in_view_ends_a_glide_of_the_source() {
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        in_note(&text, Mode::Source, |ed, vcx| {
            let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.reveal_find_match_at("number 5 ", None, w, cx)));
            vcx.run_until_parked();
            let before = src.read_with(vcx, |s, _| (s.smooth.generation(), s.top_line()));
            vcx.update(|w, cx| ed.update(cx, |e, _| e.scroll_to_current_match(w)));
            vcx.run_until_parked();
            let after = src.read_with(vcx, |s, _| (s.smooth.generation(), s.top_line()));
            assert_ne!(after.0, before.0);
            assert_eq!(after.1, before.1);
        });
    }

    /// A thumb let go while the page stays where it is, is drawn at the page's place.
    #[test]
    fn a_thumb_let_go_by_a_dialog_is_drawn_again() {
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        in_note(&text, Mode::Source, |ed, vcx| {
            let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
            let thumb = |vcx: &mut gpui::VisualTestContext| {
                src.read_with(vcx, |s, _| s.scrollbar.snapshot().expect("the note is long").2)
            };
            vcx.update(|_, cx| src.update(cx, |s, cx| {
                s.scrollbar.hold_for_test(&s.list, &s.smooth);
                s.list.scroll_by(px(4.0));
                cx.notify();
            }));
            vcx.run_until_parked();
            assert!((thumb(vcx) - 0.5).abs() < 0.01, "the thumb is under the pointer");
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.begin_shell_modal(w, cx)));
            vcx.run_until_parked();
            let page = src.read_with(vcx, |s, _| {
                let (offset, content, view) = crate::scrollbar::estimated_metrics(&s.list);
                offset / (content - view)
            });
            assert!((thumb(vcx) - page).abs() < 0.01, "{} is not at {page}", thumb(vcx));
        });
    }

    /// A press beside the thumb brings its middle to the pointer and the page
    /// to its place, and holds it; a press on the thumb moves nothing.
    #[test]
    fn a_press_on_the_track_takes_the_page_there() {
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        for mode in [Mode::Edit, Mode::Source] {
            in_note(&text, mode, |ed, vcx| {
                vcx.update(|_, cx| cx.set_reduce_motion(true));
                let (list, bar) = ed.read_with(vcx, |e, cx| match e.modes.source.as_ref().filter(|_| mode == Mode::Source) {
                    Some(src) => (src.read(cx).list.clone(), src.read(cx).scrollbar.clone()),
                    None => (e.list.clone(), e.scrollbar.clone()),
                });
                // The thumb's top, height and centre, and how far down the page is, 0 to 1.
                let now = |vcx: &mut gpui::VisualTestContext| {
                    vcx.run_until_parked();
                    let (top, h, _, x) = bar.snapshot().expect("the note is long");
                    let (offset, content, view) = crate::scrollbar::estimated_metrics(&list);
                    (top, h, x, offset / (content - view))
                };
                let pane = list.viewport_bounds();
                let (top, h, x, _) = now(vcx);
                assert!(x < pane.right() && x > pane.right() - px(crate::scrollbar::HIT_W), "{mode:?}: {x:?} in {pane:?}");
                assert!(top >= pane.top() && top + h < pane.center().y, "{mode:?}: {top:?} in {pane:?}");

                let on_thumb = point(x, top + h * 0.25);
                vcx.simulate_mouse_down(on_thumb, MouseButton::Left, Modifiers::default());
                assert_eq!((now(vcx).0, now(vcx).3), (top, 0.0), "{mode:?}: a press on the thumb");
                vcx.simulate_mouse_up(on_thumb, MouseButton::Left, Modifiers::default());

                let middle = point(x, pane.center().y);
                vcx.simulate_mouse_down(middle, MouseButton::Left, Modifiers::default());
                let (top, h, _, page) = now(vcx);
                assert!((top + h * 0.5 - middle.y).abs() < px(1.0), "{mode:?}: {top:?} + {h:?} / 2 at {middle:?}");
                assert!((page - 0.5).abs() < 0.05, "{mode:?}: the page is at {page}");

                let lower = point(x, middle.y + px(100.0));
                vcx.simulate_mouse_move(lower, MouseButton::Left, Modifiers::default());
                let (top, h, _, further) = now(vcx);
                assert!((top + h * 0.5 - lower.y).abs() < px(1.0), "{mode:?}: dragged on to {top:?}");
                assert!(further > page + 0.1, "{mode:?}: {page} to {further}");
                vcx.simulate_mouse_up(lower, MouseButton::Left, Modifiers::default());

                // Taken hold of again, the thumb takes the page along only up
                // and down, from where it is.
                let before = list.logical_scroll_top();
                vcx.simulate_mouse_down(lower, MouseButton::Left, Modifiers::default());
                vcx.simulate_mouse_move(point(x - px(96.0), lower.y), MouseButton::Left, Modifiers::default());
                vcx.executor().advance_clock(crate::scrollbar::REST * 2);
                now(vcx);
                assert_eq!(list.logical_scroll_top(), before, "{mode:?}: moved sideways");
                let row = list.bounds_for_item(before.item_ix).expect("the top row is in view").size.height;
                let up = point(x, lower.y - px(2.0));
                let (_, content, view) = crate::scrollbar::estimated_metrics(&list);
                let step = (content - view) * (px(2.0) / (pane.size.height - h - px(4.0)));
                vcx.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
                now(vcx);
                let back = before.item_ix - list.logical_scroll_top().item_ix;
                // The empty lines between the paragraphs are lower than the text.
                let most = (step / row).ceil() as usize * 2 + 2;
                assert!((1..=most).contains(&back), "{mode:?}: {back} rows back, {most} at most");
                vcx.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());

                // Below the thumb's last place: as far as the track goes.
                let end = point(x, pane.bottom() - px(4.0));
                vcx.simulate_mouse_down(end, MouseButton::Left, Modifiers::default());
                vcx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
                for _ in 0..12 {
                    vcx.update(|w, cx| w.simulate_next_frame(cx));
                    vcx.run_until_parked();
                }
                let last = list.item_count() - 1;
                let bottom = list.bounds_for_item(last).unwrap_or_else(|| panic!("{mode:?}: the last row is in view")).bottom();
                assert!(bottom <= pane.bottom() + px(1.0), "{mode:?}: the last row ends at {bottom:?}");
                assert!(now(vcx).3 > 0.99, "{mode:?}: the page is at {}", now(vcx).3);
            });
        }
    }

    /// A thumb brought back to where the page is, before the page has moved
    /// toward the press beside it, leaves the page there.
    #[test]
    fn a_thumb_brought_back_before_the_page_moves_leaves_it_there() {
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        for mode in [Mode::Edit, Mode::Source] {
            in_note(&text, mode, |ed, vcx| {
                vcx.update(|_, cx| cx.set_reduce_motion(false));
                let (list, bar) = ed.read_with(vcx, |e, cx| match e.modes.source.as_ref().filter(|_| mode == Mode::Source) {
                    Some(src) => (src.read(cx).list.clone(), src.read(cx).scrollbar.clone()),
                    None => (e.list.clone(), e.scrollbar.clone()),
                });
                vcx.run_until_parked();
                let (top, h, _, x) = bar.snapshot().expect("the note is long");
                let pane = list.viewport_bounds();
                let middle = point(x, pane.center().y);
                vcx.simulate_mouse_down(middle, MouseButton::Left, Modifiers::default());
                // The middle of the thumb back where it was: the page's place.
                let back = point(x, top + h * 0.5);
                vcx.simulate_mouse_move(back, MouseButton::Left, Modifiers::default());
                vcx.simulate_mouse_up(back, MouseButton::Left, Modifiers::default());
                for _ in 0..30 {
                    vcx.update(|w, cx| w.simulate_next_frame(cx));
                    vcx.run_until_parked();
                }
                let (offset, _, _) = crate::scrollbar::estimated_metrics(&list);
                assert_eq!(offset, px(0.0), "{mode:?}: the page went on toward the press");
            });
        }
    }

    /// A list of 200 rows of five heights, none of them known before it is drawn.
    struct Rows(gpui::ListState);

    fn row_height(ix: usize) -> Pixels {
        px(20.0 + (ix % 5) as f32 * 10.0)
    }

    impl gpui::Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            use gpui::{ParentElement as _, Styled as _};
            gpui::div().size_full().child(
                gpui::list(self.0.clone(), |ix, _, _| {
                    gpui::IntoElement::into_any_element(gpui::div().h(row_height(ix)).w_full())
                })
                .size_full(),
            )
        }
    }

    fn rows(cx: &mut gpui::TestAppContext) -> (Entity<Rows>, gpui::ListState, &mut gpui::VisualTestContext) {
        let list = gpui::ListState::new(200, gpui::ListAlignment::Top, px(0.0));
        let (view, vcx) = cx.add_window_view(|_, _| Rows(list.clone()));
        vcx.simulate_resize(gpui::size(px(400.0), px(300.0)));
        vcx.run_until_parked();
        (view, list, vcx)
    }

    /// After a jump the rows above have no height yet; a scroll up measures
    /// those it passes instead of passing over all of them.
    #[test]
    fn a_scroll_up_past_unmeasured_rows_goes_back_by_its_distance() {
        let mut cx = gpui::TestAppContext::single();
        let (view, list, vcx) = rows(&mut cx);
        // How far above row 100 the page's top is.
        let above = |top: gpui::ListOffset| {
            f32::from((top.item_ix..100).map(row_height).fold(px(0.0), |a, b| a + b) - top.offset_in_item)
        };
        let draw = |scrolls: &[f32], vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| view.update(cx, |v, cx| {
                scrolls.iter().for_each(|d| v.0.scroll_by(px(*d)));
                cx.notify();
            }));
            vcx.run_until_parked();
            above(list.logical_scroll_top())
        };
        list.scroll_to(gpui::ListOffset { item_ix: 100, offset_in_item: px(0.0) });
        assert_eq!(draw(&[], vcx), 0.0);
        assert_eq!(draw(&[-5.0], vcx), 5.0);
        assert_eq!(draw(&[-130.0], vcx), 135.0);
        assert_eq!(draw(&[-200.0, -90.0], vcx), 425.0, "two before a frame");
        assert_eq!(draw(&[-300.0, 40.0], vcx), 685.0, "back a little before the frame");
        assert_eq!(draw(&[100.0], vcx), 585.0);
        assert_eq!(draw(&[-100_000.0], vcx), above(gpui::ListOffset::default()), "no farther than the top");
    }

    /// A dialog closed while its page glides: nothing scrolls it any more.
    #[test]
    fn a_glide_ends_with_the_scroller_that_started_it() {
        let mut cx = gpui::TestAppContext::single();
        let (view, list, vcx) = rows(&mut cx);
        vcx.update(|_, cx| cx.set_reduce_motion(false));
        let smooth = std::rc::Rc::new(crate::smooth_scroll::SmoothScroller::for_view(list.clone(), view.entity_id()));
        let frame = |vcx: &mut gpui::VisualTestContext| {
            let asked = vcx.update(|w, cx| w.simulate_next_frame(cx));
            vcx.run_until_parked();
            asked
        };
        vcx.update(|w, cx| smooth.scroll_by(900.0, w, cx));
        assert!(frame(vcx) > 0);
        frame(vcx);
        let on_the_way = list.logical_scroll_top();
        assert!(on_the_way.item_ix > 0 || on_the_way.offset_in_item > px(0.0));
        drop(smooth);
        for _ in 0..4 {
            frame(vcx);
        }
        assert_eq!(list.logical_scroll_top(), on_the_way);
        assert_eq!(frame(vcx), 0, "no frame is asked for any more");
    }

    /// Lines recorded at one width are not kept beside those of another.
    #[test]
    fn a_narrower_source_view_records_no_line_twice_over() {
        let text: String = (0..80).map(|i| format!("line {i} {}\n", "of many words ".repeat(12))).collect();
        in_note(&text, Mode::Source, |ed, vcx| {
            for width in [1000.0, 560.0, 900.0] {
                vcx.simulate_resize(gpui::size(px(width), px(700.0)));
                vcx.run_until_parked();
                vcx.update(|_, cx| {
                    let src = ed.read(cx).modes.source.clone().unwrap();
                    let src = src.read(cx);
                    let mut lines: Vec<_> = src.painted.get(src.rev).expect("painted lines")
                        .iter().map(|(ix, (b, _))| (*ix, *b)).collect();
                    lines.sort_by_key(|(ix, _)| *ix);
                    assert!(lines.len() > 3, "width {width}: {} lines", lines.len());
                    for pair in lines.windows(2) {
                        assert!(pair[0].1.bottom() <= pair[1].1.top() + px(1.0), "width {width}: {pair:?}");
                    }
                });
            }
        });
    }

    /// Let go below the view, a drag ends in a line that is on screen.
    #[test]
    fn a_release_below_the_view_ends_at_its_edge() {
        let text = "many words in one long paragraph ".repeat(400);
        with_note(&text, Mode::Edit, |ed, w, cx| {
            ed.update(cx, |e, cx| {
                e.click(Caret { path: TextPath::top(0), at: 1 }, false, 1, None, w, cx);
                let view = e.effective_drag_viewport();
                e.drag_move(&movement(point(view.center().x, view.center().y)), w, cx);
                e.release_at(&up(point(view.center().x, view.bottom() + px(200.0))), w, cx);
                let end = e.sel().expect("a selection").1;
                let (bounds, layout) = &e.painted[&end.path];
                assert!(bounds.bottom() > view.bottom() + px(200.0), "the paragraph goes on below the view");
                let row = layout.caret_rect(end.at, false);
                let top = bounds.top() + row.origin.y;
                assert!(top > view.bottom() - px(60.0) && top < view.bottom(), "{top:?} in {view:?}");
            });
        });
    }

    /// The text laid out anew under a pointer that is held still.
    #[test]
    fn a_resize_during_a_drag_keeps_the_end_at_the_pointer() {
        let text: String = (0..60).map(|i| format!("paragraph {i} {}\n\n", "of many words ".repeat(15))).collect();
        in_note(&text, Mode::Edit, |ed, vcx| {
            let held = vcx.update(|w, cx| ed.update(cx, |e, cx| {
                e.click(Caret { path: TextPath::top(0), at: 1 }, false, 1, None, w, cx);
                let held = position(e, &TextPath::top(3), 12);
                e.drag_move(&movement(held), w, cx);
                held
            }));
            vcx.update(|w, cx| w.simulate_next_frame(cx));
            vcx.run_until_parked();
            let before = ed.read_with(vcx, |e, _| e.sel().expect("a selection").1);
            vcx.simulate_resize(gpui::size(px(560.0), px(700.0)));
            for _ in 0..4 {
                vcx.run_until_parked();
                vcx.update(|w, cx| w.simulate_next_frame(cx));
            }
            vcx.run_until_parked();
            vcx.update(|w, cx| ed.update(cx, |e, cx| {
                e.release_at(&up(held), w, cx);
                e.sync_cached_hit_positions();
                let end = e.sel().expect("a selection").1;
                assert_ne!(end, before, "the text moved under the pointer");
                let at = position(e, &end.path, end.at);
                assert!((at.y - held.y).abs() < px(44.0), "{at:?} is not at {held:?}");
            }));
        });
    }

    /// Rows the scroll layer holds come into view without being painted again:
    /// each one in view still has its place for the pointer, where it is drawn.
    #[test]
    fn rows_scrolled_into_view_keep_their_places() {
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        for mode in [Mode::Edit, Mode::Read] {
            in_note(&text, mode, |ed, vcx| {
                for step in 0..24 {
                    // Down, then back up.
                    let dy = if step < 14 { px(300.0) } else { px(-300.0) };
                    vcx.update(|w, cx| {
                        let list = ed.read(cx).list.clone();
                        list.scroll_by_as_wheel(dy, ed.entity_id(), w, cx);
                    });
                    vcx.run_until_parked();
                    vcx.update(|_, cx| {
                        let e = ed.read(cx);
                        let visible = e.list.laid_out_item_range();
                        assert!(visible.len() > 5, "{mode:?}, step {step}: {visible:?}");
                        assert!(step != 13 || visible.start > 60, "{mode:?}: the page moved to {visible:?}");
                        for ix in visible {
                            let (row, height) = e.list.item_span_snapped_untracked(ix, 1.0).expect("a measured row");
                            let (text, _) = e.painted.get(&TextPath::top(ix)).unwrap_or_else(|| panic!("{mode:?}, step {step}: row {ix} has no place"));
                            assert!(
                                row - px(1.0) <= text.top() && text.bottom() <= row + height + px(1.0),
                                "{mode:?}, step {step}: row {ix} at {row:?} has its text at {text:?}",
                            );
                        }
                    });
                }
            });
        }
    }

    /// Folding a library folder saves it with the settings, and the open note's
    /// rows are not painted again: they keep their places for the pointer.
    #[test]
    fn a_change_of_the_library_keeps_the_places_of_the_rows() {
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        for mode in [Mode::Edit, Mode::Read] {
            in_note(&text, mode, |ed, vcx| {
                let placed = |vcx: &mut gpui::VisualTestContext| {
                    vcx.update(|_, cx| {
                        let e = ed.read(cx);
                        let visible = e.list.laid_out_item_range();
                        assert!(visible.len() > 5, "{mode:?}: {visible:?}");
                        visible.clone().filter(|&ix| !e.painted.contains_key(&TextPath::top(ix))).collect::<Vec<_>>()
                    })
                };
                assert_eq!(placed(vcx), [] as [usize; 0], "{mode:?}");
                let mut next = crate::settings::current();
                next.library_width = Some(if next.library_width == Some(300) { 310 } else { 300 });
                next.library_roots = Some(Default::default());
                crate::settings::set(next.clone());
                assert_eq!(crate::settings::current(), next);
                ed.update(vcx, |_, cx| cx.notify());
                vcx.run_until_parked();
                assert_eq!(placed(vcx), [] as [usize; 0], "{mode:?}: rows without a place");
            });
        }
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
                for (lines, at_rest) in [(-30.0, false), (-12.0, true), (12.0, true)] {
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
                        assert!((at.y - held.y).abs() < px(44.0), "{mode:?}, frame {frames}: {at:?} is not at {held:?}");
                        let now = top(vcx);
                        // The next wheel comes in the very frame the glide stops in, or one later.
                        let glides = vcx.update(|_, cx| {
                            let e = ed.read(cx);
                            if source { e.modes.source.as_ref().unwrap().read(cx).smooth.is_animating() } else { e.smooth_scroll.is_animating() }
                        });
                        if now == was || (!at_rest && !glides) { break; }
                        was = now;
                        assert!(frames < 200, "{mode:?}: the glide ends");
                    }
                    assert!(frames > 3, "{mode:?}: the page glides");
                    let (now, _) = end(vcx);
                    assert!(if lines < 0.0 { now > last } else { now < last }, "{mode:?}: {last} to {now}");
                    last = now;
                }
                // Pressed and moved while the page still glides.
                send(PlatformInput::MouseUp(up(held)), vcx);
                let wheel = PlatformInput::Scroll(ScrollEvent {
                    position: held, delta: ScrollDelta::Lines(point(0.0, -30.0)),
                    modifiers: Modifiers::default(), touch_phase: TouchPhase::Moved, source: Default::default(),
                });
                send(wheel, vcx);
                frame(vcx);
                frame(vcx);
                send(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position: down, modifiers: Modifiers::default(),
                    click_count: 1, first_mouse: false,
                }), vcx);
                send(PlatformInput::MouseMove(movement(held)), vcx);
                let (mut frames, mut was) = (0, top(vcx));
                loop {
                    frame(vcx);
                    frames += 1;
                    let (_, at) = end(vcx);
                    assert!((at.y - held.y).abs() < px(44.0), "{mode:?}, late drag, frame {frames}: {at:?} is not at {held:?}");
                    let now = top(vcx);
                    if now == was { break; }
                    was = now;
                    assert!(frames < 200, "{mode:?}: the glide ends");
                }
                assert!(frames > 3, "{mode:?}: the page glides under the late drag");
                last = end(vcx).0;
                send(PlatformInput::MouseUp(up(held)), vcx);
                assert_eq!(end(vcx).0, last, "{mode:?}: the release keeps the end");
            });
        }
    }

    /// Text that an input method puts in during a held drag replaces what is
    /// selected; moving on leaves it, and its composition, alone.
    #[test]
    fn a_composition_ends_the_drag_it_starts_in() {
        use gpui::{EntityInputHandler, MouseDownEvent, PlatformInput};
        let frame = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| w.simulate_next_frame(cx));
            vcx.run_until_parked();
        };
        let end = TEXT.find("second").unwrap() + 4;
        for commit in [true, false] {
            let expected = if commit { format!("{}\u{4f60}{}", &TEXT[..2], &TEXT[end..]) } else { TEXT.to_string() };
            in_note(TEXT, Mode::Edit, |ed, vcx| {
                let start = Caret { path: TextPath::top(0), at: 2 };
                vcx.update(|w, cx| ed.update(cx, |e, cx| {
                    e.click(start.clone(), false, 1, None, w, cx);
                    e.drag_move(&movement(position(e, &TextPath::top(1), 4)), w, cx);
                }));
                frame(vcx);
                vcx.update(|w, cx| ed.update(cx, |e, cx| {
                    assert_eq!(e.sel(), Some((start, Caret { path: TextPath::top(1), at: 4 })));
                    e.replace_and_mark_text_in_range(None, "ni", None, w, cx);
                }));
                frame(vcx);
                vcx.update(|w, cx| ed.update(cx, |e, cx| e.drag_move(&movement(position(e, &TextPath::top(1), 6)), w, cx)));
                frame(vcx);
                vcx.update(|w, cx| ed.update(cx, |e, cx| {
                    assert_eq!((e.caret.path.block, e.marked.clone()), (0, Some(2..4)));
                    if commit {
                        e.replace_text_in_range(None, "\u{4f60}", w, cx);
                    } else {
                        e.replace_and_mark_text_in_range(None, "", None, w, cx);
                    }
                    assert_eq!(e.doc.save(), expected);
                }));
            });
            in_note(TEXT, Mode::Source, |ed, vcx| {
                let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
                let [down, held, on] = vcx.update(|_, cx| [2, end, 6].map(|at| src.read(cx).point_for_offset(at).expect("visible source offset")));
                vcx.update(|w, cx| w.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position: down, modifiers: Modifiers::default(),
                    click_count: 1, first_mouse: false,
                }), cx));
                vcx.update(|w, cx| w.dispatch_event(PlatformInput::MouseMove(movement(held)), cx));
                frame(vcx);
                vcx.update(|w, cx| src.update(cx, |s, cx| {
                    assert_eq!(s.buf.sel(), 2..end);
                    s.replace_and_mark_text_in_range(None, "ni", None, w, cx);
                }));
                frame(vcx);
                vcx.update(|w, cx| w.dispatch_event(PlatformInput::MouseMove(movement(on)), cx));
                frame(vcx);
                vcx.update(|w, cx| src.update(cx, |s, cx| {
                    assert!(s.marked_text_range(w, cx).is_some(), "still composing");
                    if commit {
                        s.replace_text_in_range(None, "\u{4f60}", w, cx);
                    } else {
                        s.replace_and_mark_text_in_range(None, "", None, w, cx);
                    }
                    assert_eq!(s.buf.text, expected);
                }));
            });
        }
    }

    /// Past the edge of a note that cannot scroll further, a drag still selects
    /// up to that edge.
    #[test]
    fn a_drag_past_the_edge_of_a_short_note_reaches_it() {
        for above in [true, false] {
            in_note(TEXT, Mode::Edit, |ed, vcx| {
                let out = vcx.update(|w, cx| ed.update(cx, |e, cx| {
                    e.click(Caret { path: TextPath::top(1), at: 3 }, false, 1, None, w, cx);
                    let view = e.effective_drag_viewport();
                    let y = if above { view.top() - px(30.0) } else { view.bottom() + px(30.0) };
                    let out = point(view.center().x, y);
                    e.drag_move(&movement(out), w, cx);
                    assert!(!e.autoscroll_step(cx), "nothing to scroll");
                    out
                }));
                vcx.run_until_parked();
                vcx.update(|w, cx| ed.update(cx, |e, cx| {
                    e.release_at(&up(out), w, cx);
                    let (start, end) = e.sel().expect("a selection");
                    assert_eq!((start.path.block, end.path.block), if above { (0, 1) } else { (1, 2) });
                }));
            });
        }
    }

    /// A column that changes its width in a window that does not (the sidebar,
    /// the split) lays the text out anew under a held pointer too.
    #[test]
    fn a_new_column_width_looks_the_end_up_again() {
        with_note(TEXT, Mode::Edit, |ed, w, cx| ed.update(cx, |e, cx| {
            e.click(Caret { path: TextPath::top(0), at: 1 }, false, 1, None, w, cx);
            let held = position(e, &TextPath::top(1), 4);
            e.drag_move(&movement(held), w, cx);
            e.flush_drag_move(cx);
            let wide = e.last_list_w;
            e.begin_hit_frame(wide);
            e.drag.pending_drag_sample = None;
            e.begin_hit_frame(wide);
            assert_eq!(e.drag.pending_drag_sample, None, "nothing changed");
            e.begin_hit_frame(wide - 40.0);
            assert_eq!(e.drag.pending_drag_sample, Some(held));
        }));
    }

    /// Pressed again at once after a drag let go in a glide: that drag's last
    /// step does not take the new caret along.
    #[test]
    fn a_new_press_in_a_glide_is_not_moved_by_the_last_drag() {
        use gpui::{MouseDownEvent, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};
        let text: String = (0..300).map(|i| format!("paragraph number {i} here\n\n")).collect();
        in_note(&text, Mode::Source, |ed, vcx| {
            let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
            let [down, held] = vcx.update(|_, cx| [1, 5].map(|ix| {
                let at = text.find(&format!("number {ix} ")).unwrap() + 2;
                src.read(cx).point_for_offset(at).expect("visible line")
            }));
            let send = |ev: PlatformInput, vcx: &mut gpui::VisualTestContext| {
                vcx.update(|w, cx| { w.dispatch_event(ev, cx); });
                vcx.run_until_parked();
            };
            let frame = |vcx: &mut gpui::VisualTestContext| {
                vcx.update(|w, cx| w.simulate_next_frame(cx));
                vcx.run_until_parked();
            };
            let press = || PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left, position: down, modifiers: Modifiers::default(),
                click_count: 1, first_mouse: false,
            });
            send(press(), vcx);
            send(PlatformInput::MouseMove(movement(held)), vcx);
            frame(vcx);
            send(PlatformInput::Scroll(ScrollEvent {
                position: held, delta: ScrollDelta::Lines(point(0.0, -30.0)),
                modifiers: Modifiers::default(), touch_phase: TouchPhase::Moved, source: Default::default(),
            }), vcx);
            frame(vcx);
            frame(vcx);
            assert!(src.read_with(vcx, |s, _| s.smooth.is_animating()), "the page glides");
            send(PlatformInput::MouseUp(up(held)), vcx);
            send(press(), vcx);
            let caret = src.read_with(vcx, |s, _| s.buf.sel());
            assert!(caret.is_empty());
            for _ in 0..5 { frame(vcx); }
            assert_eq!(src.read_with(vcx, |s, _| s.buf.sel()), caret);
        });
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
    fn a_row_with_an_open_formula_is_told_by_its_column_and_place() {
        with_note("| a | b |\n| --- | --- |\n| $x$ $x$ | $x$ |\n", Mode::Edit, |ed, _, cx| {
            ed.update(cx, |e, cx| {
                let table = TextPath::top(0);
                let mut open = |col: usize, nth: usize| {
                    let cell = TextPath { cell: Some((1, col)), ..table.clone() };
                    let text = e.doc.flat(&cell).expect("the cell").text;
                    let (at, _) = text.match_indices(marklore_core::edit::ATOM).nth(nth).expect("a formula");
                    assert!(e.open_math_inline(cell, at, None, cx));
                    let (row, content) = e.table_pins_for(&table).preview_row.expect("the row of the formula");
                    assert_eq!(row, 1);
                    e.finish_math_pop(false, cx);
                    content
                };
                let (first, second, beside) = (open(0, 0), open(0, 1), open(1, 0));
                assert_ne!(first, second, "two formulas of one cell");
                assert_ne!(first, beside, "one formula in two columns");
                assert_ne!(second, beside);
                assert_eq!(first, open(0, 0));
            });
        });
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

    #[test]
    fn body_size_change_updates_offscreen_heights_and_keeps_anchor() {
        let text = "Paragraph text that spans enough words to make a long scrollable note.\n\n".repeat(160);
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let mut style = test_style();
            style.size = gpui::px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
            Editor::from_text("long.md".into(), text, None, style, "test", crate::settings::BODY_SIZE_DEFAULT, PathBuf::new(), cx)
        });
        vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(600.0)));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            e.list.scroll_to(gpui::ListOffset { item_ix: 80, offset_in_item: gpui::px(0.0) });
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let h0 = vcx.update(|_, cx| f32::from(ed.read(cx).list.item_span(80).expect("row 80 height").1));
        assert!(h0 > 0.0);
        vcx.update(|_, cx| {
            ed.read(cx).list.scroll_to(gpui::ListOffset { item_ix: 80, offset_in_item: gpui::px(h0 * 0.5) });
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let (content0, top0, far0) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let (_, content, _) = crate::scrollbar::estimated_metrics(&e.list);
            let far = e.list.item_span(150).expect("far row hint").1;
            (f32::from(content), e.list.logical_scroll_top(), f32::from(far))
        });
        assert!(top0.offset_in_item > gpui::px(0.0));
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.take_body_size(28, cx)));
        vcx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let (content1, top1, h1, far1) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let (_, content, _) = crate::scrollbar::estimated_metrics(&e.list);
            let h = e.list.item_span(80).expect("row 80 height after zoom").1;
            let far = e.list.item_span(150).expect("far row hint after zoom").1;
            (f32::from(content), e.list.logical_scroll_top(), f32::from(h), f32::from(far))
        });
        assert!(content1 > content0, "expected off-screen estimated height to grow: {content0} -> {content1}");
        assert!(far1 > far0, "expected far row height to grow: {far0} -> {far1}");
        assert_eq!(top1.item_ix, top0.item_ix, "top row anchor must stay put");
        assert!(top1.offset_in_item > gpui::px(0.0), "top offset must stay non-zero");
        let expected_off = f32::from(top0.offset_in_item) * (h1 / h0);
        assert!(
            (f32::from(top1.offset_in_item) - expected_off).abs() < 2.0,
            "offset={:?} expected={expected_off} h0={h0} h1={h1}",
            top1.offset_in_item
        );
    }

    #[test]
    fn body_size_change_keeps_folded_rows_zero_and_trailing_footnote_carrier_nonzero() {
        let mut text = String::from("## First\n\n");
        for i in 0..30 {
            text.push_str(&format!("Folded paragraph {i} with enough words to take vertical space.\n\n"));
        }
        text.push_str("## Second\n\n");
        for i in 0..30 {
            text.push_str(&format!("Visible paragraph {i} with reference [^a] and [^b].\n\n"));
        }
        text.push_str("[^a]: First footnote definition.\n\n[^b]: Trailing footnote definition.\n");
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let mut style = test_style();
            style.size = gpui::px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
            Editor::from_text("folded.md".into(), text, None, style, "test", crate::settings::BODY_SIZE_DEFAULT, PathBuf::new(), cx)
        });
        vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(600.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Read, w, cx);
                e.toggle_section(0, cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let (second_head, last_ix, first_fn_ix) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.folded_away(1), "first section body should be folded");
            let n = e.doc.blocks.len();
            let s2 = (1..n).find(|&ix| !e.folded_away(ix)).expect("second section head");
            (s2, n - 1, n - 2)
        });
        vcx.update(|_, cx| {
            ed.read(cx).list.scroll_to(gpui::ListOffset { item_ix: second_head + 15, offset_in_item: gpui::px(0.0) });
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.take_body_size(28, cx)));
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            for ix in 1..second_head {
                assert_eq!(
                    e.list.item_span(ix).expect("folded hint").1,
                    gpui::px(0.0),
                    "folded row {ix} should remain zero height after size change"
                );
            }
            assert_eq!(
                e.list.item_span(first_fn_ix).expect("non-carrier footnote hint").1,
                gpui::px(0.0),
                "non-carrier deferred footnote row should be zero"
            );
            assert!(
                e.list.item_span(last_ix).expect("carrier footnote hint").1 > gpui::px(0.0),
                "trailing footnote carrier row should keep non-zero height"
            );
        });
    }
}
