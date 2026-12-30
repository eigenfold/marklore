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
        page_scale: 1.0,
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
            assert_eq!(ed.note_text(), "# Draft\n");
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
                assert_eq!(row.size.width, px(width - 2.0 * crate::shell_style::layout::NOTE_PAD_X));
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

pub(super) fn in_note(
    text: &str, mode: crate::modes::Mode, test: impl FnOnce(&Entity<Editor>, &mut gpui::VisualTestContext),
) {
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = cx.add_window_view(|_, cx| {
        Editor::from_text("Drag.md".into(), text.into(), None, test_style(), "test", 18, PathBuf::new(), cx)
    });
    vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(700.0)));
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
    vcx.run_until_parked();
    test(&ed, vcx);
}

/// Exercise the transfers through the editor, including the source view's
/// input handler and a second paste before a block with no file slot.
#[test]
fn block_state_follows_the_edit() {
    use crate::editor::{Enter, Redo, Undo};
    use crate::modes::Mode;
    use gpui::EntityInputHandler as _;
    use marklore_core::edit::{Caret, Step, TextPath};

    #[derive(Clone, Copy, Debug)]
    enum Op {
        Replace,
        SwapText,
        Paste,
        PasteTwice,
        Split,
        Join,
        Source,
        Reload,
        Proposal,
        Folds,
        TypeEqual,
        TypeCharEqual,
        AutoFormatEqual,
        ToggleTaskEqual,
        MergeLists,
        MergeQuotes,
        Indent,
        Outdent,
        EnterSel,
        PasteSel,
        PasteList,
        TwoEntersOneUndo,
        RefusedTableThenType,
    }
    use Op::*;
    let top = TextPath::top;
    let item = |i, k| TextPath { block: 0, steps: vec![Step::List(i, k)], cell: None };
    let x = "```\nx\n```\n";
    let pair = "```\nx\n```\n\n```\nxx\n```\n";
    let twice = "```\nx\n```\n\n```\nx\n```\n";
    let list = "- ab\n\n  ```\n  x\n  ```\n";
    let split = "- a\n- b\n\n  ```\n  x\n  ```\n";
    let details_table = "<details open>\n<summary>Summary</summary>\n\n123.  Item\n\n      ```text\n      sample\n      ```\n\n      After\n\n      ```\n      x\n      ```\n\n</details>\n";
    let details_table_after = "<details open>\n<summary>Summary</summary>\n\n123.  Item\n\n      ```text\n      sample\n      ```\n\n      After!\n\n      ```\n      x\n      ```\n\n</details>\n";
    let blocks = |order: Vec<usize>| {
        order.into_iter().map(|i| format!("```\n{i}\n```\n")).collect::<Vec<_>>().join("\n")
    };
    let forward = blocks((0..514).collect());
    let reverse = blocks((0..514).rev().collect());
    for (before, op, after, from, to) in [
        (pair, Replace, "```\nxx\n```\n\n```\nxxxx\n```\n", top(1), top(1)),
        ("> ```\n> x\n> ```\n>\n> ```\n> xx\n> ```\n", Replace,
            "> ```\n> xx\n> ```\n>\n> ```\n> xxxx\n> ```\n",
            TextPath { steps: vec![Step::Quote(1)], ..top(0) },
            TextPath { steps: vec![Step::Quote(1)], ..top(0) }),
        ("```\nxy\n```\n\n```\nyx\n```\n", SwapText, "```\nyx\n```\n\n```\nxy\n```\n", top(1), top(1)),
        (x, Paste, twice, top(0), top(1)),
        (x, PasteTwice, twice, top(0), top(1)),
        ("> ```\n> x\n> ```\n", Paste, "> ```\n> x\n> ```\n>\n> ```\n> x\n> ```\n",
            TextPath { steps: vec![Step::Quote(0)], ..top(0) },
            TextPath { steps: vec![Step::Quote(1)], ..top(0) }),
        (list, Split, split, item(0, 1), item(1, 1)),
        (split, Join, "- a\n\n  b\n\n  ```\n  x\n  ```\n", item(1, 1), item(0, 2)),
        (pair, Source, "```\nxx\n```\n\n```\nx\n```\n", top(1), top(0)),
        (twice, Reload, "P\n\n```\nx\n```\n\n```\nx\n```\n", top(1), top(2)),
        ("- ```\n  x\n  ```\n", Proposal, "- Intro\n\n  ```\n  x\n  ```\n", item(0, 0), item(0, 1)),
        ("<div>\n<details><summary>A</summary>a</details>\n<details open><summary>B</summary>b</details>\n</div>\n\n```\nx\n```\n",
            Folds,
            "<div>\n<details open><summary>B</summary>b</details>\n<details><summary>A</summary>a</details>\n</div>\n\n```\nx\n```\n",
            top(1), top(1)),
        ("- A\n\n  ```\n  x\n  ```\n- B\n\n  ```\n  x\n  ```\n", Reload,
            "- B\n\n  ```\n  x\n  ```\n- A\n\n  ```\n  x\n  ```\n", item(0, 1), item(1, 1)),
        (forward.as_str(), Reload, reverse.as_str(), top(7), top(506)),
        ("- ax\n\n  ```\n  x\n  ```\n- a\n\n  ```\n  x\n  ```\n", TypeEqual,
            "- a\n\n  ```\n  x\n  ```\n- a\n\n  ```\n  x\n  ```\n", item(0, 1), item(0, 1)),
        ("- a\n\n  ```\n  x\n  ```\n- ax\n\n  ```\n  x\n  ```\n", TypeCharEqual,
            "- ax\n\n  ```\n  x\n  ```\n- ax\n\n  ```\n  x\n  ```\n", item(0, 1), item(0, 1)),
        ("- a\n\n  ```\n  x\n  ```\n- a\n\n  ```\n  x\n  ```\n", AutoFormatEqual,
            "- a\n\n  ```\n  x\n  ```\n- a **b**\n\n  ```\n  x\n  ```\n", item(1, 1), item(1, 1)),
        ("- [x] a\n\n  ```\n  x\n  ```\n- [ ] a\n\n  ```\n  x\n  ```\n", ToggleTaskEqual,
            "- [ ] a\n\n  ```\n  x\n  ```\n- [ ] a\n\n  ```\n  x\n  ```\n", item(0, 1), item(0, 1)),
        ("- a\n\n* b\n\n  ```\n  x\n  ```\n", MergeLists,
            "- a\n- b\n\n  ```\n  x\n  ```\n",
            TextPath { block: 1, steps: vec![Step::List(0, 1)], cell: None }, item(1, 1)),
        ("> a\n\n> b\n>\n> ```\n> x\n> ```\n", MergeQuotes,
            "> a\n>\n> b\n>\n> ```\n> x\n> ```\n",
            TextPath { block: 1, steps: vec![Step::Quote(1)], cell: None },
            TextPath { block: 0, steps: vec![Step::Quote(2)], cell: None }),
        ("- a\n- b\n\n  ```\n  x\n  ```\n", Indent,
            "- a\n  - b\n\n    ```\n    x\n    ```\n",
            item(1, 1), TextPath { block: 0, steps: vec![Step::List(0, 1), Step::List(0, 1)], cell: None }),
        ("- a\n  - b\n\n    ```\n    x\n    ```\n", Outdent,
            "- a\n- b\n\n  ```\n  x\n  ```\n",
            TextPath { block: 0, steps: vec![Step::List(0, 1), Step::List(0, 1)], cell: None }, item(1, 1)),
        ("- a1\n- b2\n- c3\n- d\n\n  ```\n  x\n  ```\n", EnterSel,
            "- a\n- 3\n- d\n\n  ```\n  x\n  ```\n", item(3, 1), item(2, 1)),
        ("- a1\n- c2\n\n  ```\n  x\n  ```\n- c2\n\n  ```\n  x\n  ```\n", PasteSel,
            "- aZ2\n\n  ```\n  x\n  ```\n- c2\n\n  ```\n  x\n  ```\n", item(1, 1), item(0, 1)),
        ("- a\n\n  ```\n  x\n  ```\n- a\n\n  ```\n  x\n  ```\n", PasteList,
            "- ap1\n\n  ```\n  x\n  ```\n\n  ```\n  x\n  ```\n- p2\n- a\n\n  ```\n  x\n  ```\n", item(0, 1), item(0, 2)),
        ("- abc\n\n  ```\n  x\n  ```\n- bc\n\n  ```\n  x\n  ```\n", TwoEntersOneUndo,
            "- a\n- \n- bc\n\n  ```\n  x\n  ```\n- bc\n\n  ```\n  x\n  ```\n", item(0, 1), item(2, 1)),
        (details_table, RefusedTableThenType, details_table_after,
            TextPath { block: 0, steps: vec![Step::Details(1), Step::List(0, 3)], cell: None },
            TextPath { block: 0, steps: vec![Step::Details(1), Step::List(0, 3)], cell: None }),
    ] {
        let initial = if matches!(op, PasteTwice) { "" } else { before };
        in_note(initial, Mode::Edit, |ed, vcx| {
            let check = |e: &Editor, expected: &str, at: &TextPath| {
                let want = Document::open(expected);
                assert_eq!(e.doc.blocks.len(), want.blocks.len(), "{op:?}");
                let codes = |doc: &Document| {
                    let mut out = Vec::new();
                    let _ = marklore_core::slug::walk_blocks(doc, |p, _, _| {
                        if let Some(code) = doc.code_at(p) {
                            out.push((p.clone(), code.params, code.text));
                        }
                        None::<()>
                    });
                    out
                };
                assert_eq!(codes(&e.doc), codes(&want), "{op:?}");
                for k in 0..want.blocks.len() {
                    let paths = want.text_paths_in(k);
                    assert_eq!(e.doc.text_paths_in(k), paths, "{op:?}");
                    for p in paths {
                        assert_eq!(e.doc.flat(&p).unwrap().text, want.flat(&p).unwrap().text, "{op:?}");
                    }
                }
                assert!(e.doc.is_code(at), "{op:?} {at:?}");
                assert!(e.is_code_open(at) && !e.is_code_wrapped(at), "{op:?} {at:?}");
                assert_eq!(e.modes.folds.code_open.len(), 1, "{op:?}");
                assert_eq!(e.modes.folds.code_unwrapped.len(), 1, "{op:?}");
            };
            vcx.update(|w, cx| ed.update(cx, |e, cx| {
                if matches!(op, PasteTwice) {
                    e.paste_text_with_mode(before, true, cx);
                    assert!(e.doc.blocks[0].origin.is_none());
                }
                e.set_code_open(&from, true);
                e.set_code_wrapped(&from, false);
                check(e, before, &from);
                match op {
                    Replace | SwapText => {
                        e.open_find_replace(w, cx);
                        let (query, value) = if matches!(op, SwapText) {
                            e.toggle_find_regex(w, cx);
                            ("(.)(.)", "$2$1")
                        } else {
                            ("x", "xx")
                        };
                        e.find_input.update(cx, |input, cx| input.set_text(query, cx));
                        e.refresh_find(true, cx);
                        let replace = e.find.as_ref().unwrap().replace_input.clone();
                        replace.update(cx, |input, cx| input.set_text(value, cx));
                        e.replace_all_find(w, cx);
                    }
                    Paste | PasteTwice => {
                        e.caret = Caret { path: from.clone(), at: 0 };
                        e.block_gap = Some((from.clone(), false));
                        e.paste_text_with_mode(x, true, cx);
                    }
                    Split => {
                        e.move_to(Caret { path: item(0, 0), at: 1 }, false, cx);
                        e.enter(&Enter, w, cx);
                    }
                    Join => {
                        e.move_to(Caret { path: item(1, 0), at: 0 }, false, cx);
                        e.delete_back(cx);
                    }
                    Folds => {
                        assert!(e.doc.toggle_html_details(&top(0), 0, false));
                        assert!(!e.doc.toggle_html_details(&top(0), 1, true));
                        e.apply_document_text(after.into(), false, cx);
                        let states = e.doc.html_details_overrides(&top(0));
                        assert_eq!(states.get(&0), Some(&false));
                        assert_eq!(states.get(&1), Some(&true));
                    }
                    Source => e.set_mode(Mode::Source, w, cx),
                    Reload => e.apply_document_text(after.into(), false, cx),
                    Proposal => e.apply_proposal_text(after.into(), cx),
                    TypeEqual => {
                        e.move_to(Caret { path: item(0, 0), at: 2 }, false, cx);
                        e.delete_back(cx);
                    }
                    TypeCharEqual => {
                        e.move_to(Caret { path: item(0, 0), at: 1 }, false, cx);
                        e.replace_text_in_range(None, "x", w, cx);
                    }
                    AutoFormatEqual => {
                        e.move_to(Caret { path: item(1, 0), at: 1 }, false, cx);
                        e.replace_text_in_range(None, " **b**", w, cx);
                        assert!(e.doc.save().contains("**b**"), "expected formatted bold: {}", e.doc.save());
                    }
                    ToggleTaskEqual => {
                        e.toggle_task(&top(0), 0, cx);
                    }
                    MergeLists => {
                        e.move_to(Caret { path: TextPath { block: 1, steps: vec![Step::List(0, 0)], cell: None }, at: 0 }, false, cx);
                        e.delete_back(cx);
                    }
                    MergeQuotes => {
                        e.move_to(Caret { path: TextPath { block: 1, steps: vec![Step::Quote(0)], cell: None }, at: 0 }, false, cx);
                        e.delete_back(cx);
                    }
                    Indent => {
                        e.move_to(Caret { path: item(1, 0), at: 0 }, false, cx);
                        e.handle_tab(false, w, cx);
                    }
                    Outdent => {
                        e.move_to(Caret { path: TextPath { block: 0, steps: vec![Step::List(0, 1), Step::List(0, 0)], cell: None }, at: 0 }, false, cx);
                        e.handle_tab(true, w, cx);
                    }
                    EnterSel => {
                        e.move_to(Caret { path: item(0, 0), at: 1 }, false, cx);
                        e.move_to(Caret { path: item(2, 0), at: 1 }, true, cx);
                        e.enter(&Enter, w, cx);
                    }
                    PasteSel => {
                        e.move_to(Caret { path: item(0, 0), at: 1 }, false, cx);
                        e.move_to(Caret { path: item(1, 0), at: 1 }, true, cx);
                        e.paste_text_with_mode("Z", true, cx);
                    }
                    PasteList => {
                        e.move_to(Caret { path: item(0, 0), at: 1 }, false, cx);
                        e.paste_text_with_mode("- p1\n\n  ```\n  x\n  ```\n- p2", true, cx);
                    }
                    TwoEntersOneUndo => {
                        e.move_to(Caret { path: item(0, 0), at: 1 }, false, cx);
                        e.enter(&Enter, w, cx);
                        e.enter(&Enter, w, cx);
                        assert_eq!(e.undo.past.len(), 1, "two Enters must share one undo group");
                    }
                    RefusedTableThenType => {
                        let before_saved = e.doc.save();
                        let sample_path = TextPath { block: 0, steps: vec![Step::Details(1), Step::List(0, 1)], cell: None };
                        let after_path = TextPath { block: 0, steps: vec![Step::Details(1), Step::List(0, 2)], cell: None };
                        assert!(!e.is_code_open(&sample_path) && e.is_code_wrapped(&sample_path));
                        e.move_to(Caret { path: after_path.clone(), at: 0 }, false, cx);
                        e.insert_shaped_table(
                            crate::editor::toolbar::markdown::TableShape { columns: 2, rows: 2, header: true, row_header: false },
                            cx,
                        );
                        assert_eq!(e.doc.save(), before_saved);
                        check(e, before, &from);
                        assert!(!e.is_code_open(&sample_path) && e.is_code_wrapped(&sample_path));
                        // Cancel an inline formula popover and verify whole content and every code state stay unchanged.
                        e.move_to(Caret { path: after_path.clone(), at: 5 }, false, cx);
                        e.replace_text_in_range(None, "$", w, cx);
                        assert!(e.math_pop.is_some());
                        assert!(e.finish_math_pop(false, cx));
                        assert_eq!(e.doc.save(), before_saved);
                        check(e, before, &from);
                        assert!(!e.is_code_open(&sample_path) && e.is_code_wrapped(&sample_path));
                        e.move_to(Caret { path: after_path, at: 5 }, false, cx);
                        e.replace_text_in_range(None, "!", w, cx);
                        assert_eq!(e.doc.save(), details_table_after);
                        assert!(!e.is_code_open(&sample_path) && e.is_code_wrapped(&sample_path));
                    }
                }
            }));
            if matches!(op, Source) {
                vcx.run_until_parked();
                vcx.update(|w, cx| {
                    let source = ed.read(cx).modes.source.clone().unwrap();
                    source.update(cx, |s, cx| {
                        s.select_all_text(cx);
                        s.replace_text_in_range(None, after, w, cx);
                    });
                });
                vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
            }
            vcx.update(|w, cx| ed.update(cx, |e, cx| {
                check(e, after, &to);
                if matches!(
                    op,
                    Replace
                        | SwapText
                        | Paste
                        | PasteTwice
                        | Split
                        | Join
                        | TypeEqual
                        | TypeCharEqual
                        | AutoFormatEqual
                        | ToggleTaskEqual
                        | MergeLists
                        | MergeQuotes
                        | Indent
                        | Outdent
                        | EnterSel
                        | PasteSel
                        | PasteList
                        | TwoEntersOneUndo
                        | RefusedTableThenType
                ) {
                    e.undo(&Undo, w, cx);
                    check(e, before, &from);
                    e.redo(&Redo, w, cx);
                    check(e, after, &to);
                }
            }));
        });
    }

    // Native Block::Details folds changed AFTER the snapshot survive undo, redo, and reload swap
    // with distinct states so a swap between the two folds cannot pass undetected.
    let details_note = "<details>\n<summary>A</summary>\n\nBody A\n\n</details>\n\n<details>\n<summary>B</summary>\n\nBody B\n\n</details>\n";
    let d_body = |b| TextPath { block: b, steps: vec![Step::Details(1)], cell: None };
    let d_sum = |b| TextPath { block: b, steps: vec![Step::Details(0)], cell: None };
    in_note(details_note, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            assert!(e.doc.is_folded_away(&d_body(0)) && e.doc.is_folded_away(&d_body(1)));
            // Snapshot taken while both folds are closed.
            e.move_to(Caret { path: d_sum(0), at: 1 }, false, cx);
            e.replace_text_in_range(None, "!", w, cx);
            // Toggle ONLY A AFTER the snapshot so A (open) and B (closed) differ.
            e.toggle_fold(&top(0), cx);
            assert!(!e.doc.is_folded_away(&d_body(0)) && e.doc.is_folded_away(&d_body(1)));
            e.undo(&Undo, w, cx);
            assert!(!e.doc.is_folded_away(&d_body(0)) && e.doc.is_folded_away(&d_body(1)));
            e.redo(&Redo, w, cx);
            assert!(!e.doc.is_folded_away(&d_body(0)) && e.doc.is_folded_away(&d_body(1)));
            let swapped = "<details>\n<summary>B</summary>\n\nBody B\n\n</details>\n\n<details>\n<summary>A!</summary>\n\nBody A\n\n</details>\n";
            e.apply_document_text(swapped.into(), false, cx);
            assert!(e.doc.is_folded_away(&d_body(0)) && !e.doc.is_folded_away(&d_body(1)));
        }));
    });
    // Two EQUAL native Block::Details folds with different states keep them across edit, undo, and redo.
    let eq_fold = "<details>\n<summary>Same</summary>\n\nBody\n\n</details>\n";
    in_note(&format!("{eq_fold}\n{eq_fold}"), Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            assert!(e.doc.is_folded_away(&d_body(0)) && e.doc.is_folded_away(&d_body(1)));
            e.toggle_fold(&top(1), cx);
            assert!(e.doc.is_folded_away(&d_body(0)) && !e.doc.is_folded_away(&d_body(1)));
            e.move_to(Caret { path: d_sum(0), at: 4 }, false, cx);
            e.replace_text_in_range(None, "!", w, cx);
            assert!(e.doc.is_folded_away(&d_body(0)) && !e.doc.is_folded_away(&d_body(1)));
            e.undo(&Undo, w, cx);
            assert!(e.doc.is_folded_away(&d_body(0)) && !e.doc.is_folded_away(&d_body(1)));
            e.redo(&Redo, w, cx);
            assert!(e.doc.is_folded_away(&d_body(0)) && !e.doc.is_folded_away(&d_body(1)));
        }));
    });

    // Diagram zoom follows its block across Enter, undo, redo, and reload with an equal twin,
    // read from what is drawn (toolbar label and painted bounds), including changes after snapshot.
    let mer = "```mermaid\ngraph TD\nA-->B\n```\n";
    in_note(&format!("Intro\n\n{mer}\n{mer}"), Mode::Edit, |ed, vcx| {
        let ed_id = ed.entity_id();
        let draw_and_check = |vcx: &mut gpui::VisualTestContext, fitted: usize, zoomed: usize, label: &str| {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let fit_snap = crate::rawdraw::codetoolbar::shot_diagram_copy(Some(ed_id), &top(fitted))
                    .expect("fitted diagram toolbar painted");
                let zoom_snap = crate::rawdraw::codetoolbar::shot_diagram_copy(Some(ed_id), &top(zoomed))
                    .expect("zoomed diagram toolbar painted");
                assert_eq!(zoom_snap.zoom_label, label, "zoomed label at {zoomed}");
                assert_ne!(fit_snap.zoom_label, label, "fitted twin at {fitted} must not take zoom");
                let (_, _, frames) = crate::diagram_view::paint_frame_snapshot(ed_id, e.doc_rev());
                let width_of = |ix: usize| {
                    frames
                        .iter()
                        .find(|(p, painted, _, _)| *p == top(ix) && *painted)
                        .map(|(_, _, _, b)| f32::from(b.size.width))
                        .unwrap_or_else(|| panic!("diagram {ix} not painted in {frames:?}"))
                };
                assert!(
                    width_of(zoomed) > width_of(fitted) + 1.0,
                    "expected zoomed width {} > fitted width {}",
                    width_of(zoomed),
                    width_of(fitted)
                );
            });
        };
        vcx.update(|_, cx| crate::diagram_view::set_inline_zoom(ed, &top(2), Some(1.5), cx));
        draw_and_check(vcx, 1, 2, "150%");
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.move_to(Caret { path: top(0), at: 0 }, false, cx);
            e.enter(&Enter, w, cx);
        }));
        draw_and_check(vcx, 2, 3, "150%");
        // Change zoom AFTER the snapshot before undoing and redoing.
        vcx.update(|_, cx| crate::diagram_view::set_inline_zoom(ed, &top(3), Some(2.0), cx));
        draw_and_check(vcx, 2, 3, "200%");
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.undo(&Undo, w, cx)));
        draw_and_check(vcx, 1, 2, "200%");
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.redo(&Redo, w, cx)));
        draw_and_check(vcx, 2, 3, "200%");
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.apply_document_text(format!("P\n\nIntro\n\n{mer}\n{mer}"), false, cx);
        }));
        draw_and_check(vcx, 2, 3, "200%");
        crate::diagram_view::clear_editor_diagrams(ed_id);
    });

    // Open raw block follows front-matter insert, undo, redo, reload, and closes when replaced.
    in_note("Head\n\n<div>raw</div>\n\n<div>raw</div>\n", Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.open_raw_block(top(1), w, cx);
            assert_eq!(e.raw_block_open(), Some(top(1)));
            e.checkpoint_isolated();
            e.insert_frontmatter_and_open("k: v", cx);
            assert_eq!(e.raw_block_open(), Some(top(2)));
            e.undo(&Undo, w, cx);
            assert_eq!(e.raw_block_open(), Some(top(1)));
            e.redo(&Redo, w, cx);
            assert_eq!(e.raw_block_open(), Some(top(2)));
            e.apply_document_text("New\n\nHead\n\n<div>raw</div>\n\n<div>raw</div>\n".into(), false, cx);
            assert_eq!(e.raw_block_open(), Some(top(2)));
            e.apply_document_text("New\n\nHead\n\nParagraph\n".into(), false, cx);
            assert_eq!(e.raw_block_open(), None);
        }));
    });

    // A sorted table beside an equal table stays sorted when the equal copy is edited or pasted,
    // and loses its sort (including across undo) once its own text changes.
    let tbl = "| N |\n| --- |\n| c |\n| a |\n| b |\n";
    in_note(&format!("{tbl}\n{tbl}"), Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.sort_table(&top(1), 0, cx);
            assert!(e.sorted_order(&top(0)).is_none() && e.sorted_order(&top(1)).is_some());
            e.move_to(Caret { path: TextPath { block: 0, steps: vec![], cell: Some((1, 0)) }, at: 0 }, false, cx);
            e.replace_text_in_range(None, "z", w, cx);
            assert!(e.sorted_order(&top(0)).is_none() && e.sorted_order(&top(1)).is_some());
            e.caret = Caret { path: top(0), at: 0 };
            e.block_gap = Some((top(0), false));
            e.paste_text_with_mode(tbl, true, cx);
            assert_eq!(e.doc.blocks.len(), 3);
            assert!(e.sorted_order(&top(0)).is_none() && e.sorted_order(&top(1)).is_none() && e.sorted_order(&top(2)).is_some());
            e.block_gap = None;
            e.anchor = None;
            e.move_to(Caret { path: TextPath { block: 2, steps: vec![], cell: Some((1, 0)) }, at: 0 }, false, cx);
            e.replace_text_in_range(None, "z", w, cx);
            assert!(e.sorted_order(&top(2)).is_none());
            e.undo(&Undo, w, cx);
            assert!(e.sorted_order(&top(2)).is_none());
        }));
    });
}

/// Regression test for review points 1 & 9: outdenting a code block out of a
/// list item, pasting back an equal copy, editing and undoing must never hand
/// the outer code block's `BlockId` back to the pasted copy.
#[test]
fn undo_after_outdent_and_paste_keeps_distinct_code_ids() {
    use crate::editor::Undo;
    use crate::modes::Mode;
    use gpui::EntityInputHandler as _;
    use marklore_core::edit::{Caret, Step, TextPath};

    let top = TextPath::top;
    let item = |i, k| TextPath { block: 0, steps: vec![Step::List(i, k)], cell: None };
    let note = "- ax\n- b\n\n  ~~~\n  x\n  ~~~\n";
    in_note(note, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            assert!(e.set_code_open(&item(1, 1), true));
            assert!(e.set_code_wrapped(&item(1, 1), false));
            e.move_to(Caret { path: item(1, 0), at: 0 }, false, cx);
            e.handle_tab(true, w, cx);
            assert!(e.is_code_open(&top(2)) && !e.is_code_wrapped(&top(2)));
            e.move_to(Caret { path: item(0, 0), at: 2 }, false, cx);
            e.delete_back(cx);
            e.paste_text_with_mode("- x\n- b\n\n  ~~~\n  x\n  ~~~\n", true, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            e.undo.close();
            e.move_to(Caret { path: item(0, 0), at: 0 }, false, cx);
            e.replace_text_in_range(None, "!", w, cx);
            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert!(e.is_code_open(&top(2)) && !e.is_code_wrapped(&top(2)));
            assert!(!e.is_code_open(&item(1, 1)) && e.is_code_wrapped(&item(1, 1)));
            // Toggling the pasted copy must not affect the outer code block.
            assert!(e.set_code_open(&item(1, 1), true));
            assert!(e.set_code_open(&top(2), false));
            assert!(e.is_code_open(&item(1, 1)) && !e.is_code_open(&top(2)));
        }));
    });
}

/// Regression test for review points 4 & 5: `<details>` and `<pre><code>`
/// state inside raw HTML survives select-all paste (with reordering), typing
/// over a selection, undo, and redo without losing state to the empty middle.
#[test]
fn raw_html_inner_code_and_details_survive_select_all_paste_type_over_and_undo() {
    use crate::editor::{Redo, SelectAll, Undo};
    use crate::modes::Mode;
    use gpui::EntityInputHandler as _;
    use marklore_core::edit::{Caret, TextPath};

    let top = TextPath::top;
    let fold_a = "<details><summary>A</summary><p>alpha</p></details>";
    let fold_b = "<details open><summary>B</summary><p>beta</p></details>";
    let code_a = "<pre><code class=\"language-rust\">fn a() {}</code></pre>";
    let code_b = "<pre><code class=\"language-python\">def b(): pass</code></pre>";
    let initial = format!("<div>\n{fold_a}\n{code_a}\n{fold_b}\n{code_b}\n</div>\n");
    let replaced = format!("<div>\n<p>Added</p>\n{code_b}\n{fold_b}\n{code_a}\n{fold_a}\n</div>\n");
    let slot_of = |e: &Editor, needle: &str| {
        let texts = e.doc.raw_texts(&top(0)).expect("raw HTML texts");
        let slot = texts
            .in_order()
            .find(|(_, s)| s.flat.text.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not found"))
            .0;
        marklore_core::Document::raw_html_path(&top(0), slot)
    };

    in_note(&initial, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let ca = slot_of(e, "fn a()");
            let cb = slot_of(e, "def b()");
            assert!(e.set_code_open(&ca, true));
            assert!(e.set_code_wrapped(&ca, false));
            assert!(e.doc.toggle_html_details(&top(0), 0, false));
            assert!(!e.doc.toggle_html_details(&top(0), 1, true));
            assert!(e.is_code_open(&ca) && !e.is_code_wrapped(&ca));
            assert!(!e.is_code_open(&cb) && e.is_code_wrapped(&cb));

            // 1. Select all inside raw HTML, paste with parts reordered.
            e.open_raw_block(top(0), w, cx);
            e.select_all(&SelectAll, w, cx);
            e.paste_text_with_mode(&replaced, true, cx);
            e.close_raw_block_quiet();
            let ca2 = slot_of(e, "fn a()");
            let cb2 = slot_of(e, "def b()");
            assert!(e.is_code_open(&ca2) && !e.is_code_wrapped(&ca2));
            assert!(!e.is_code_open(&cb2) && e.is_code_wrapped(&cb2));
            assert!(!e.doc.html_details_is_open(&top(0), 0, true));
            assert!(e.doc.html_details_is_open(&top(0), 1, false));

            // Undo & redo of select-all paste.
            e.undo(&Undo, w, cx);
            let ca_u = slot_of(e, "fn a()");
            let cb_u = slot_of(e, "def b()");
            assert!(e.is_code_open(&ca_u) && !e.is_code_wrapped(&ca_u));
            assert!(!e.is_code_open(&cb_u) && e.is_code_wrapped(&cb_u));
            assert!(e.doc.html_details_is_open(&top(0), 0, false));
            assert!(!e.doc.html_details_is_open(&top(0), 1, true));

            e.redo(&Redo, w, cx);
            let ca_r = slot_of(e, "fn a()");
            let cb_r = slot_of(e, "def b()");
            assert!(e.is_code_open(&ca_r) && !e.is_code_wrapped(&ca_r));
            assert!(!e.is_code_open(&cb_r) && e.is_code_wrapped(&cb_r));
            assert!(!e.doc.html_details_is_open(&top(0), 0, true));
            assert!(e.doc.html_details_is_open(&top(0), 1, false));

            // 2. Type over a selection inside the open raw HTML block.
            e.open_raw_block(top(0), w, cx);
            let src = e.doc.flat(&top(0)).unwrap().text;
            let pos = src.find("Added").expect("Added text");
            e.move_to(Caret { path: top(0), at: pos }, false, cx);
            e.move_to(Caret { path: top(0), at: pos + "Added".len() }, true, cx);
            e.replace_text_in_range(None, "Changed", w, cx);
            e.close_raw_block_quiet();
            let ca_t = slot_of(e, "fn a()");
            let cb_t = slot_of(e, "def b()");
            assert!(e.is_code_open(&ca_t) && !e.is_code_wrapped(&ca_t));
            assert!(!e.is_code_open(&cb_t) && e.is_code_wrapped(&cb_t));
            assert!(!e.doc.html_details_is_open(&top(0), 0, true));
            assert!(e.doc.html_details_is_open(&top(0), 1, false));

            e.undo(&Undo, w, cx);
            assert!(e.doc.save().contains("Added"));
            let ca_tu = slot_of(e, "fn a()");
            assert!(e.is_code_open(&ca_tu) && !e.is_code_wrapped(&ca_tu));
            assert!(!e.doc.html_details_is_open(&top(0), 0, true));
            assert!(e.doc.html_details_is_open(&top(0), 1, false));

            e.redo(&Redo, w, cx);
            assert!(e.doc.save().contains("Changed"));
            let ca_tr = slot_of(e, "fn a()");
            assert!(e.is_code_open(&ca_tr) && !e.is_code_wrapped(&ca_tr));
            assert!(!e.doc.html_details_is_open(&top(0), 0, true));
            assert!(e.doc.html_details_is_open(&top(0), 1, false));
        }));
    });
}

mod drag {
    use super::*;
    use crate::modes::Mode;
    use crate::scrollbar::Scrollbar;
    use crate::smooth_scroll::SmoothScroller;
    use gpui::{Modifiers, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point, Window, point, px};
    use marklore_core::edit::{Caret, TextPath};
    use std::rc::Rc;

    fn with_note(text: &str, mode: Mode, test: impl FnOnce(&Entity<Editor>, &mut Window, &mut App)) {
        in_note(text, mode, |ed, vcx| vcx.update(|w, cx| test(ed, w, cx)));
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
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_current_match(w, cx)));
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
        let settings = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-thumb-dialog-{}.cfg", std::process::id()));
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::shell::bind_keys(cx);
        });
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            crate::shell::Shell::new(None, Default::default(), test_style(), "test", 18, settings, w, cx)
        });
        vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(700.0)));
        let ed = vcx.update(|w, cx| {
            let ed = shell.update(cx, |s, cx| {
                s.new_note(w, cx);
                s.editor().cloned().expect("the note is open")
            });
            ed.update(cx, |e, cx| {
                e.apply_document_text(text, false, cx);
                e.set_mode(Mode::Source, w, cx);
            });
            ed
        });
        vcx.run_until_parked();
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
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_settings(None, w, cx)));
        vcx.run_until_parked();
        let page = src.read_with(vcx, |s, _| {
            let (offset, content, view) = crate::scrollbar::estimated_metrics(&s.list);
            offset / (content - view)
        });
        assert!((thumb(vcx) - page).abs() < 0.01, "{} is not at {page}", thumb(vcx));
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
                vcx.executor().advance_clock(HELD_STILL);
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

    /// How long a thumb is held without moving: nothing may move the page then.
    const HELD_STILL: std::time::Duration = std::time::Duration::from_millis(160);

    /// A list of 200 rows `height` high, none of them known before it is drawn.
    struct Rows {
        list: gpui::ListState,
        height: Rc<dyn Fn(usize) -> Pixels>,
        bar: Option<(Rc<Scrollbar>, Rc<SmoothScroller>)>,
    }

    fn row_height(ix: usize) -> Pixels {
        px(20.0 + (ix % 5) as f32 * 10.0)
    }

    impl gpui::Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            use gpui::{ParentElement as _, Styled as _};
            let height = self.height.clone();
            gpui::div()
                .relative()
                .size_full()
                .child(
                    gpui::list(self.list.clone(), move |ix, _, _| {
                        gpui::IntoElement::into_any_element(gpui::div().h(height(ix)).w_full())
                    })
                    .size_full(),
                )
                .children(self.bar.as_ref().map(|(bar, smooth)| bar.render(self.list.clone(), gpui::black(), smooth.clone())))
        }
    }

    fn rows_fn(
        cx: &mut gpui::TestAppContext,
        height: impl Fn(usize) -> Pixels + 'static,
    ) -> (Entity<Rows>, gpui::ListState, &mut gpui::VisualTestContext) {
        let list = gpui::ListState::new(200, gpui::ListAlignment::Top, px(0.0));
        let height: Rc<dyn Fn(usize) -> Pixels> = Rc::new(height);
        let (view, vcx) = cx.add_window_view(|_, _| Rows { list: list.clone(), height, bar: None });
        vcx.simulate_resize(gpui::size(px(400.0), px(300.0)));
        vcx.run_until_parked();
        (view, list, vcx)
    }

    fn rows(
        cx: &mut gpui::TestAppContext,
        height: fn(usize) -> Pixels,
    ) -> (Entity<Rows>, gpui::ListState, &mut gpui::VisualTestContext) {
        rows_fn(cx, height)
    }

    /// Opens the page of `view` at row `ix`, no row above it measured.
    fn open_at(ix: usize, view: &Entity<Rows>, vcx: &mut gpui::VisualTestContext) {
        vcx.update(|_, cx| view.update(cx, |v, cx| {
            v.list.set_overdraw(px(0.0));
            v.list.reset(200);
            v.list.scroll_to(gpui::ListOffset { item_ix: ix, offset_in_item: px(0.0) });
            cx.notify();
        }));
        vcx.run_until_parked();
    }

    /// Gives the page of `view` a scrollbar.
    fn add_bar(view: &Entity<Rows>, vcx: &mut gpui::VisualTestContext) -> Rc<Scrollbar> {
        let bar = Rc::new(Scrollbar::default());
        vcx.update(|_, cx| view.update(cx, |v, cx| {
            let smooth = Rc::new(SmoothScroller::for_view(v.list.clone(), cx.entity_id()));
            v.bar = Some((bar.clone(), smooth));
            cx.notify();
        }));
        vcx.run_until_parked();
        bar
    }

    /// Draws the page of `view` again.
    fn draw_again(view: &Entity<Rows>, vcx: &mut gpui::VisualTestContext) {
        vcx.update(|_, cx| view.update(cx, |_, cx| cx.notify()));
        vcx.run_until_parked();
    }

    /// Runs the callbacks waiting for the next frame and draws; how many there were.
    fn next_frame(vcx: &mut gpui::VisualTestContext) -> usize {
        let asked = vcx.update(|w, cx| w.simulate_next_frame(cx));
        vcx.run_until_parked();
        asked
    }

    /// How far down the page is, counted with the real `height` of every row.
    fn real_offset(list: &gpui::ListState, height: fn(usize) -> Pixels) -> f32 {
        let top = list.logical_scroll_top();
        f32::from((0..top.item_ix).map(height).fold(top.offset_in_item, |sum, row| sum + row))
    }

    /// The last row painted reaches the bottom of the view.
    fn assert_filled(list: &gpui::ListState) {
        let last = list.laid_out_item_range().end - 1;
        let (row, view) = (list.bounds_for_item(last).expect("painted"), list.viewport_bounds());
        assert!(row.bottom() >= view.bottom(), "row {last} ends at {:?} in {view:?}", row.bottom());
    }

    /// After a jump the rows above have no height yet; a scroll up measures
    /// those it passes instead of passing over all of them.
    #[test]
    fn a_scroll_up_past_unmeasured_rows_goes_back_by_its_distance() {
        let mut cx = gpui::TestAppContext::single();
        let (view, list, vcx) = rows(&mut cx, row_height);
        // How far above row 100 the page's top is.
        let above = |top: gpui::ListOffset| {
            f32::from((top.item_ix..100).map(row_height).fold(px(0.0), |a, b| a + b) - top.offset_in_item)
        };
        let draw = |scrolls: &[f32], vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| view.update(cx, |v, cx| {
                scrolls.iter().for_each(|d| v.list.scroll_by(px(*d)));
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
        assert_filled(&list);
    }

    /// Two rows above the page and a scroll up by ten: the frame that reaches
    /// the first row is full down to the bottom of the view.
    #[test]
    fn a_scroll_up_that_ends_at_the_first_row_fills_the_view() {
        let mut cx = gpui::TestAppContext::single();
        let (view, list, vcx) = rows(&mut cx, |_| px(20.0));
        open_at(2, &view, vcx);
        vcx.update(|_, cx| view.update(cx, |v, cx| {
            v.list.scroll_by(px(-200.0));
            cx.notify();
        }));
        vcx.run_until_parked();
        assert_eq!(list.logical_scroll_top(), gpui::ListOffset::default());
        assert_filled(&list);
    }

    /// A row above that has no final height yet holds the page where it is;
    /// the way up is gone once the row has it.
    #[test]
    fn a_scroll_up_waits_for_a_row_that_is_not_ready() {
        let mut cx = gpui::TestAppContext::single();
        let (view, list, vcx) = rows(&mut cx, row_height);
        let ready = Rc::new(std::cell::Cell::new(false));
        list.set_item_measurement_readiness({
            let ready = ready.clone();
            move |ix, _| ix != 99 || ready.get()
        });
        open_at(100, &view, vcx);
        let half = row_height(97) * 0.5;
        list.scroll_by(-(row_height(99) + row_height(98) + half));
        for _ in 0..2 {
            vcx.update(|_, cx| view.update(cx, |_, cx| cx.notify()));
            vcx.run_until_parked();
            assert_eq!(list.logical_scroll_top(), gpui::ListOffset { item_ix: 100, offset_in_item: px(0.0) });
            assert_filled(&list);
        }
        ready.set(true);
        vcx.update(|_, cx| view.update(cx, |_, cx| cx.notify()));
        vcx.run_until_parked();
        assert_eq!(list.logical_scroll_top(), gpui::ListOffset { item_ix: 97, offset_in_item: half });
        assert_filled(&list);
    }

    /// Without animation, two moves of a held thumb before a frame: the page
    /// goes to the place of the second, not by both.
    #[test]
    fn a_held_thumbs_last_place_is_the_one_the_page_goes_to() {
        let mut cx = gpui::TestAppContext::single();
        let (view, list, vcx) = rows(&mut cx, row_height);
        vcx.update(|_, cx| cx.set_reduce_motion(true));
        let smooth = Rc::new(SmoothScroller::for_view(list.clone(), view.entity_id()));
        let start = gpui::ListOffset { item_ix: 100, offset_in_item: px(0.0) };
        let in_the_row_above = |by: f32| gpui::ListOffset { item_ix: 99, offset_in_item: row_height(99) + px(by) };
        for (moves, end) in [([-5.0, -10.0], in_the_row_above(-10.0)), ([-5.0, 0.0], start)] {
            open_at(100, &view, vcx);
            let (offset, content, shown) = crate::scrollbar::estimated_metrics(&list);
            let pressed = offset / (content - shown);
            smooth.hold_thumb(pressed);
            vcx.update(|w, cx| {
                for by in moves {
                    // The thumb's place that is `by` px up from the press.
                    smooth.drag_thumb(pressed * (1.0 + px(by) / offset), w, cx);
                }
            });
            vcx.run_until_parked();
            let at = list.logical_scroll_top();
            let off = f32::from(at.offset_in_item - end.offset_in_item);
            assert!(at.item_ix == end.item_ix && off.abs() < 0.01, "{moves:?} px from the press: {at:?}");
            assert!(end != start || at == start, "back at the press: {at:?}");
        }
    }

    /// Row 100 on top and nothing above it measured: a press on the track above
    /// the thumb, let go at once, takes the page up to the place pressed.
    #[test]
    fn a_press_above_the_thumb_takes_the_page_up_past_unmeasured_rows() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |_| px(20.0);
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(true));
        let bar = add_bar(&view, vcx);
        open_at(100, &view, vcx);
        let (offset, content, shown) = crate::scrollbar::estimated_metrics(&list);
        assert_eq!((offset, content), (px(2_000.0), px(4_000.0)));
        let (top, h, f, x) = bar.snapshot().expect("the page is long");
        let travel = list.viewport_bounds().size.height - h - px(4.0);
        let asked = 120.0;
        let pressed = point(x, top + h * 0.5 + travel * (px(asked) / (content - shown) - f));
        assert!(pressed.y < top, "beside the thumb");
        vcx.simulate_mouse_down(pressed, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(pressed, MouseButton::Left, Modifiers::default());
        draw_again(&view, vcx);
        let at = real_offset(&list, height);
        assert!((at - asked).abs() < 1.0, "{at}");
        assert_filled(&list);
    }

    /// Rows of 100 px on screen and rows of 20 px above, not measured yet. Two
    /// pixels up measure some of them and make the page above much shorter than
    /// it was taken for: the next pixel up still goes up.
    #[test]
    fn a_thumb_dragged_on_upwards_goes_on_upwards() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |ix| px(if ix < 100 { 20.0 } else { 100.0 });
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(true));
        let bar = add_bar(&view, vcx);
        open_at(100, &view, vcx);
        let above = crate::scrollbar::estimated_metrics(&list).0;
        assert_eq!(above, px(10_000.0));
        let (top, h, f, x) = bar.snapshot().expect("the page is long");
        let travel = list.viewport_bounds().size.height - h - px(4.0);
        assert_eq!(travel, px(264.0), "the thumb's way");
        let at = |up: f32| point(x, top + h * 0.5 - px(up));
        let start = real_offset(&list, height);
        vcx.simulate_mouse_down(at(0.0), MouseButton::Left, Modifiers::default());
        let mut go = |up: f32| {
            vcx.simulate_mouse_move(at(up), MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            start - real_offset(&list, height)
        };
        // The share of the thumb's way up to the top, about 149 px.
        let asked = f32::from(above) * 2.0 / (f32::from(travel) * f);
        let first = go(2.0);
        assert!((first - asked).abs() < 1.0, "two pixels up: {first}, asked for {asked}");
        assert!(crate::scrollbar::estimated_metrics(&list).0 < px(5_000.0), "the page above is shorter");
        let second = go(3.0);
        assert!(second > first && second < first + 100.0, "one more: {second}");
    }

    /// Rows put in before the first or after the last row while the thumb is
    /// held at that end: the page stays with the rows it shows until the
    /// pointer moves, and then goes the pointer's way.
    #[test]
    fn rows_added_while_the_thumb_is_held_move_nothing_by_themselves() {
        let height: fn(usize) -> Pixels = |_| px(20.0);
        for at_top in [true, false] {
            let mut cx = gpui::TestAppContext::single();
            let (view, list, vcx) = rows(&mut cx, height);
            vcx.update(|_, cx| cx.set_reduce_motion(true));
            let bar = add_bar(&view, vcx);
            open_at(100, &view, vcx);
            let (top, h, f, x) = bar.snapshot().expect("the page is long");
            let pane = list.viewport_bounds();
            vcx.simulate_mouse_down(point(x, top + h * 0.5), MouseButton::Left, Modifiers::default());
            let edge = if at_top { pane.top() } else { pane.bottom() };
            vcx.simulate_mouse_move(point(x, edge), MouseButton::Left, Modifiers::default());
            draw_again(&view, vcx);
            let before = list.logical_scroll_top();
            let (added, kept) = if at_top {
                (0, gpui::ListOffset { item_ix: 5, ..before })
            } else {
                (200, before)
            };
            list.splice(added..added, 5);
            draw_again(&view, vcx);
            assert_eq!(list.logical_scroll_top(), kept, "at the top: {at_top}");
            vcx.executor().advance_clock(HELD_STILL);
            draw_again(&view, vcx);
            assert_eq!(list.logical_scroll_top(), kept, "at the top: {at_top}, held still");
            assert!(bar.is_held());
            let still = real_offset(&list, height);
            // Back to where the thumb was pressed.
            vcx.simulate_mouse_move(point(x, top + h * 0.5), MouseButton::Left, Modifiers::default());
            draw_again(&view, vcx);
            let moved = real_offset(&list, height);
            assert_eq!(moved > still, at_top, "from {still} to {moved}");
            let (offset, content, shown) = crate::scrollbar::estimated_metrics(&list);
            let page = offset / (content - shown);
            assert!((page - f).abs() < 0.05, "the page is at {page}, the thumb at {f}");
        }
    }

    /// Up, back to the press, down, back and to both ends over rows that get
    /// their height on the way, as estimated or hinted wrongly before: no frame
    /// goes against the pointer, and the top, the press and the end are exact.
    #[test]
    fn a_dragged_page_goes_the_pointers_way_over_rows_it_measures() {
        let short_above: fn(usize) -> Pixels = |ix| px(if ix < 100 { 20.0 } else { 100.0 });
        let tall_above: fn(usize) -> Pixels = |ix| px(if ix < 100 { 100.0 } else { 20.0 });
        let far = 400.0;
        let moves = [
            -2.0, -3.0, -10.0, -60.0, -40.0, -41.0, 0.0, 2.0, 3.0, 10.0, 60.0, 40.0, 41.0, 0.0, -20.0, 20.0,
            -far, -50.0, 0.0, -30.0, far, 50.0, 0.0, far, -far,
        ];
        for (page, (height, hints)) in [
            (short_above, None),
            (tall_above, None),
            (short_above, Some(tall_above)),
            (tall_above, Some(short_above)),
        ].into_iter().enumerate() {
            for reduce in [true, false] {
                let mut cx = gpui::TestAppContext::single();
                let (view, list, vcx) = rows(&mut cx, height);
                vcx.update(|_, cx| cx.set_reduce_motion(reduce));
                let bar = add_bar(&view, vcx);
                open_at(100, &view, vcx);
                if let Some(hints) = hints {
                    crate::scrollbar::set_item_height_hints(&list, (0..200).map(hints));
                    draw_again(&view, vcx);
                }
                let press = list.logical_scroll_top();
                let (top, h, mut thumb, x) = bar.snapshot().expect("the page is long");
                let pane = list.viewport_bounds();
                let at = |dy: f32| point(x, (top + h * 0.5 + px(dy)).clamp(pane.top(), pane.bottom()));
                vcx.simulate_mouse_down(at(0.0), MouseButton::Left, Modifiers::default());
                let mut last = real_offset(&list, height);
                for (step, dy) in moves.into_iter().enumerate() {
                    let what = format!("page {page}, motion off: {reduce}, move {step} to {dy}");
                    let from = (thumb, last);
                    vcx.simulate_mouse_move(at(dy), MouseButton::Left, Modifiers::default());
                    draw_again(&view, vcx);
                    thumb = bar.snapshot().expect("the page is long").2;
                    let mut frames = 0;
                    loop {
                        let now = real_offset(&list, height);
                        let gone = (now - last) * (thumb - from.0).signum();
                        assert!(gone > -0.01, "{what}, frame {frames}: {last} to {now}");
                        last = now;
                        if next_frame(vcx) == 0 {
                            break;
                        }
                        frames += 1;
                        assert!(frames < 200, "{what}: still going");
                    }
                    if (thumb - from.0).abs() > 0.05 {
                        assert!(last != from.1, "{what}: the page did not move");
                    }
                    if dy == 0.0 {
                        assert_eq!(list.logical_scroll_top(), press, "{what}");
                    } else if dy == -far {
                        assert_eq!(list.logical_scroll_top(), gpui::ListOffset::default(), "{what}");
                    } else if dy == far {
                        let end = list.bounds_for_item(199).expect("the last row is in view").bottom();
                        assert_eq!(end, pane.bottom(), "{what}: the last row's end");
                    }
                    assert_filled(&list);
                }
            }
        }
    }

    /// Half a pixel short of the end of a page so long that an offset cannot
    /// tell the small steps of a glide: every glide gets there and ends.
    #[test]
    fn a_glide_ends_when_its_steps_no_longer_move_the_page() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |ix| px(if ix < 199 { 21_000.0 } else { 15_320.0 });
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(false));
        let smooth = Rc::new(SmoothScroller::for_view(list.clone(), view.entity_id()));
        let rest = 0.5;
        let end = height(199) - list.viewport_bounds().size.height;
        for motion in ["a wheel", "the caret", "a thumb"] {
            open_at(199, &view, vcx);
            crate::scrollbar::set_item_height_hints(&list, (0..200).map(height));
            list.scroll_to(gpui::ListOffset { item_ix: 199, offset_in_item: end - px(rest) });
            draw_again(&view, vcx);
            let (offset, content, shown) = crate::scrollbar::estimated_metrics(&list);
            assert_eq!((content, content - shown - offset), (px(4_194_320.0), px(rest)));
            vcx.update(|w, cx| match motion {
                "a wheel" => smooth.scroll_by(rest, w, cx),
                "the caret" => smooth.scroll_by_caret(rest, None, w, cx),
                _ => {
                    smooth.hold_thumb(0.5);
                    smooth.drag_thumb(1.0, w, cx);
                }
            });
            assert!(next_frame(vcx) > 0, "{motion} glides");
            let mut frames = 1;
            while next_frame(vcx) > 0 {
                frames += 1;
                assert!(frames < 20, "{motion} still going");
            }
            assert_eq!(next_frame(vcx), 0, "{motion} asks for no frame any more");
            assert!(!smooth.is_animating(), "{motion}");
            assert_eq!(list.logical_scroll_top(), gpui::ListOffset { item_ix: 199, offset_in_item: end }, "{motion}");
        }
    }

    /// At 240 Hz and a huge offset where the first step is smaller than the
    /// offset's ULP, the step is carried instead of jumping, a second notch
    /// joins smoothly, and the glide finishes.
    #[test]
    fn a_240hz_glide_at_a_huge_offset_carries_small_steps_and_ends() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |ix| px(if ix < 199 { 21_000.0 } else { 20_000.0 });
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(false));
        let smooth = Rc::new(SmoothScroller::for_view(list.clone(), view.entity_id()));
        let start_in_item = 15_320.0;
        open_at(199, &view, vcx);
        crate::scrollbar::set_item_height_hints(&list, (0..200).map(height));
        list.scroll_to(gpui::ListOffset { item_ix: 199, offset_in_item: px(start_in_item) });
        draw_again(&view, vcx);
        let start = crate::scrollbar::estimated_metrics(&list).0;
        assert_eq!(start, px(4_194_320.0));
        crate::smooth_scroll::with_refresh_period_ms(1000.0 / 240.0, || {
            vcx.update(|w, cx| smooth.scroll_by(100.0, w, cx));
            assert!(next_frame(vcx) > 0, "first frame is carried");
            assert_eq!(crate::scrollbar::estimated_metrics(&list).0, start, "no jump on frame 1");
            assert!(smooth.is_animating());
            vcx.update(|w, cx| smooth.scroll_by(100.0, w, cx));
            let mut frames = 1;
            let mut prev = f32::from(start);
            let mut max_step = 0.0f32;
            while next_frame(vcx) > 0 {
                let now = f32::from(crate::scrollbar::estimated_metrics(&list).0);
                max_step = max_step.max(now - prev);
                assert!(now >= prev, "frame {frames}: moved back {prev} -> {now}");
                prev = now;
                frames += 1;
                assert!(frames < 400, "240 Hz glide still going at frame {frames}");
            }
            let moved = prev - f32::from(start);
            assert!(frames > 20, "jumped in {frames} frames");
            assert!(max_step < 20.0, "jumped by {max_step} px in one frame");
            assert!(!smooth.is_animating());
            assert!((moved - 200.0).abs() < 10.0, "moved {moved} px");
        });
    }

    /// Where an offset counts in half pixels, wheel notches still go as far as
    /// they ask in all, up and down: what a step was rounded by, the next has.
    #[test]
    fn notches_at_a_huge_offset_go_as_far_as_they_ask() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |ix| px(if ix < 199 { 21_000.0 } else { 20_000.0 });
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(false));
        let smooth = Rc::new(SmoothScroller::for_view(list.clone(), view.entity_id()));
        open_at(199, &view, vcx);
        crate::scrollbar::set_item_height_hints(&list, (0..200).map(height));
        for notches in [&[5.0][..], &[5.0, 5.0], &[-5.0], &[-5.0, -5.0], &[100.0, 100.0]] {
            list.scroll_to(gpui::ListOffset { item_ix: 199, offset_in_item: px(15_320.0) });
            draw_again(&view, vcx);
            let start = crate::scrollbar::estimated_metrics(&list).0;
            assert_eq!(start, px(4_194_320.0));
            crate::smooth_scroll::with_refresh_period_ms(1000.0 / 240.0, || {
                for &notch in notches {
                    vcx.update(|w, cx| smooth.scroll_by(notch, w, cx));
                    assert!(next_frame(vcx) > 0, "{notches:?} glide");
                }
                let mut frames = 0;
                while next_frame(vcx) > 0 {
                    frames += 1;
                    assert!(frames < 400, "{notches:?} still going");
                }
            });
            assert!(!smooth.is_animating(), "{notches:?}");
            let went = f32::from(crate::scrollbar::estimated_metrics(&list).0 - start);
            let asked: f32 = notches.iter().sum();
            assert!((went - asked).abs() <= 0.5, "{notches:?} went {went} px");
        }
    }

    /// So does a held thumb, however small the steps the page follows it in.
    #[test]
    fn a_thumb_at_a_huge_offset_takes_the_page_as_far_as_it_goes() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |_| px(30_000.0);
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(false));
        let smooth = Rc::new(SmoothScroller::for_view(list.clone(), view.entity_id()));
        open_at(139, &view, vcx);
        crate::scrollbar::set_item_height_hints(&list, (0..200).map(height));
        for step in [5.0, 20.0, -5.0, -20.0] {
            list.scroll_to(gpui::ListOffset { item_ix: 139, offset_in_item: px(24_320.0) });
            draw_again(&view, vcx);
            let (start, content, shown) = crate::scrollbar::estimated_metrics(&list);
            assert_eq!(start, px(4_194_320.0));
            let end = content - shown;
            let (press, to) = (start / end, (start + px(step)) / end);
            smooth.hold_thumb(press);
            vcx.update(|w, cx| smooth.drag_thumb(to, w, cx));
            crate::smooth_scroll::with_refresh_period_ms(1000.0 / 240.0, || {
                let mut frames = 0;
                while next_frame(vcx) > 0 {
                    frames += 1;
                    assert!(frames < 400, "{step}: still going");
                }
            });
            let went = f32::from(crate::scrollbar::estimated_metrics(&list).0 - start);
            let asked = ((f64::from(to) - f64::from(press)) * f64::from(f32::from(end))) as f32;
            assert!((went - asked).abs() <= 0.5, "{step}: went {went} px, not {asked}");
        }
    }

    /// With motion off, dragging to the end and back before the next layout
    /// starts from the maximum scrollable offset, not past the last row.
    #[test]
    fn a_drag_to_the_end_and_back_within_one_frame_starts_from_the_end() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |_| px(20.0);
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(true));
        let smooth = Rc::new(SmoothScroller::for_view(list.clone(), view.entity_id()));
        open_at(100, &view, vcx);
        crate::scrollbar::set_item_height_hints(&list, (0..200).map(height));
        draw_again(&view, vcx);
        let (offset, content, shown) = crate::scrollbar::estimated_metrics(&list);
        let max_scroll = content - shown;
        assert_eq!((offset, max_scroll), (px(2_000.0), px(3_700.0)));
        smooth.hold_thumb(offset / max_scroll);
        vcx.update(|w, cx| {
            smooth.drag_thumb(1.0, w, cx);
            assert_eq!(list.logical_scroll_top().item_ix, 200);
            assert_eq!(crate::scrollbar::estimated_metrics(&list).0, max_scroll);
            smooth.drag_thumb(0.95, w, cx);
        });
        draw_again(&view, vcx);
        assert!((real_offset(&list, height) - 3_515.0).abs() < 0.01, "{}", real_offset(&list, height));

        // Pressing at the end before layout resolves behaves the same.
        list.scroll_to_end();
        assert_eq!(list.logical_scroll_top().item_ix, 200);
        assert_eq!(crate::scrollbar::estimated_metrics(&list).0, max_scroll);
        smooth.hold_thumb(1.0);
        vcx.update(|w, cx| smooth.drag_thumb(0.95, w, cx));
        draw_again(&view, vcx);
        assert!((real_offset(&list, height) - 3_515.0).abs() < 0.01, "{}", real_offset(&list, height));
    }

    /// While the button holds the thumb at the end, a row below that grows
    /// keeps the end in view without pointer movement; once released it does not.
    #[test]
    fn a_row_that_grows_while_the_thumb_is_held_at_the_end_stays_in_view() {
        for reduce in [true, false] {
            let mut cx = gpui::TestAppContext::single();
            let last_h = Rc::new(std::cell::Cell::new(px(20.0)));
            let last_h_read = last_h.clone();
            let (view, list, vcx) = rows_fn(&mut cx, move |ix| {
                if ix == 199 { last_h_read.get() } else { px(20.0) }
            });
            vcx.update(|_, cx| cx.set_reduce_motion(reduce));
            let bar = add_bar(&view, vcx);
            open_at(100, &view, vcx);
            let (top, h, _, x) = bar.snapshot().expect("the page is long");
            let pane = list.viewport_bounds();
            vcx.simulate_mouse_down(point(x, top + h * 0.5), MouseButton::Left, Modifiers::default());
            vcx.simulate_mouse_move(point(x, pane.bottom()), MouseButton::Left, Modifiers::default());
            draw_again(&view, vcx);
            let mut frames = 0;
            while next_frame(vcx) > 0 {
                frames += 1;
                assert!(frames < 100, "motion off {reduce}: initial drag did not settle");
            }
            assert_eq!(list.bounds_for_item(199).expect("last row").bottom(), pane.bottom());

            last_h.set(px(200.0));
            list.remeasure_items(199..200);
            draw_again(&view, vcx);
            assert_eq!(list.bounds_for_item(199).expect("last row").bottom(), pane.bottom(), "motion off {reduce}");
            assert_eq!(next_frame(vcx), 0, "motion off {reduce}: no lingering redraw");

            vcx.simulate_mouse_up(point(x, pane.bottom()), MouseButton::Left, Modifiers::default());
            draw_again(&view, vcx);
            last_h.set(px(320.0));
            list.remeasure_items(199..200);
            draw_again(&view, vcx);
            next_frame(vcx);
            assert!(
                list.bounds_for_item(199).expect("last row").bottom() > pane.bottom(),
                "motion off {reduce}: released thumb should not pull the growing row back",
            );
        }
    }

    /// Held at the end, the last two rows of 200 px become 100 and 300 px high,
    /// the last one as high as the view: the first draw has the end in view.
    #[test]
    fn rows_that_change_while_the_thumb_is_held_at_the_end_keep_it_in_view_at_once() {
        for reduce in [true, false] {
            let mut cx = gpui::TestAppContext::single();
            let last_two = Rc::new(std::cell::Cell::new([px(200.0); 2]));
            let read = last_two.clone();
            let (view, list, vcx) = rows_fn(&mut cx, move |ix| {
                if ix < 198 { px(20.0) } else { read.get()[ix - 198] }
            });
            vcx.update(|_, cx| cx.set_reduce_motion(reduce));
            let bar = add_bar(&view, vcx);
            open_at(100, &view, vcx);
            let (top, h, _, x) = bar.snapshot().expect("the page is long");
            let pane = list.viewport_bounds();
            vcx.simulate_mouse_down(point(x, top + h * 0.5), MouseButton::Left, Modifiers::default());
            vcx.simulate_mouse_move(point(x, pane.bottom()), MouseButton::Left, Modifiers::default());
            draw_again(&view, vcx);
            let mut frames = 0;
            while next_frame(vcx) > 0 {
                frames += 1;
                assert!(frames < 100, "motion off {reduce}: the drag did not settle");
            }
            assert_eq!(list.bounds_for_item(199).expect("last row").bottom(), pane.bottom());

            last_two.set([px(100.0), px(300.0)]);
            list.remeasure_items(198..200);
            draw_again(&view, vcx);
            assert_eq!(list.bounds_for_item(199).expect("last row").bottom(), pane.bottom(), "motion off {reduce}");
            assert_eq!(next_frame(vcx), 0, "motion off {reduce}: a second frame");
        }
    }

    /// A press on the track names its place at the press: the page ends there
    /// with and without motion, though the rows it comes over turn out taller.
    #[test]
    fn a_track_press_ends_at_the_place_it_names_with_and_without_motion() {
        let height: fn(usize) -> Pixels = |ix| px(if ix < 16 { 100.0 } else { 20.0 });
        let [still, gliding] = [true, false].map(|reduce| {
            let mut cx = gpui::TestAppContext::single();
            let (view, list, vcx) = rows(&mut cx, height);
            vcx.update(|_, cx| cx.set_reduce_motion(reduce));
            let bar = add_bar(&view, vcx);
            open_at(16, &view, vcx);
            let (_, content, shown) = crate::scrollbar::estimated_metrics(&list);
            let (top, h, f, x) = bar.snapshot().expect("the page is long");
            let travel = list.viewport_bounds().size.height - h - px(4.0);
            // Half of row 2, at 20 px a row.
            let pressed = point(x, top + h * 0.5 + travel * (px(50.0) / (content - shown) - f));
            assert!(pressed.y < top, "beside the thumb");
            vcx.simulate_mouse_down(pressed, MouseButton::Left, Modifiers::default());
            vcx.simulate_mouse_up(pressed, MouseButton::Left, Modifiers::default());
            draw_again(&view, vcx);
            let mut frames = 0;
            while next_frame(vcx) > 0 {
                frames += 1;
                assert!(frames < 200, "motion off {reduce}: still going");
            }
            assert_filled(&list);
            list.logical_scroll_top()
        });
        assert_eq!(still, gliding);
        assert_eq!(still.item_ix, 2);
        assert!((still.offset_in_item - px(50.0)).abs() < px(0.5), "{still:?}");
    }

    /// A press on the track at the end, whose last row turns out taller: the
    /// page goes the thumb's way, up and down again, and back to the end.
    #[test]
    fn a_track_press_at_the_end_goes_the_thumbs_way_after_the_last_row_grew() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |ix| px(if ix < 199 { 20.0 } else { 1_000.0 });
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(true));
        let bar = add_bar(&view, vcx);
        open_at(100, &view, vcx);
        crate::scrollbar::set_item_height_hints(&list, vec![px(20.0); 200]);
        draw_again(&view, vcx);
        let (_, _, _, x) = bar.snapshot().expect("the page is long");
        let pane = list.viewport_bounds();
        let press = point(x, pane.bottom() - px(4.0));
        vcx.simulate_mouse_down(press, MouseButton::Left, Modifiers::default());
        draw_again(&view, vcx);
        assert_eq!(list.bounds_for_item(199).expect("last row").bottom(), pane.bottom());

        let mut at = |up: f32| {
            vcx.simulate_mouse_move(point(x, press.y - px(up)), MouseButton::Left, Modifiers::default());
            draw_again(&view, vcx);
            crate::scrollbar::estimated_metrics(&list).0
        };
        let [far, near, end] = [60.0, 40.0, 0.0].map(&mut at);
        assert!(far < near && near < end, "{far:?} {near:?} {end:?}");
        assert_eq!(end, px(4_680.0));
    }

    /// A track press 280 px away uses the absolute estimate rather than the
    /// relative scroll path, and both ends land exactly.
    #[test]
    fn a_track_press_280_px_away_uses_the_absolute_estimate() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |ix| px(if ix < 16 { 100.0 } else { 20.0 });
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(true));
        let bar = add_bar(&view, vcx);
        open_at(16, &view, vcx);
        let (offset, content, shown) = crate::scrollbar::estimated_metrics(&list);
        assert_eq!((offset, content), (px(320.0), px(4_000.0)));
        let (top, h, f, x) = bar.snapshot().expect("the page is long");
        let pane = list.viewport_bounds();
        let travel = pane.size.height - h - px(4.0);
        let asked = 40.0;
        let pressed = point(x, top + h * 0.5 + travel * (px(asked) / (content - shown) - f));
        assert!(pressed.y < top, "beside the thumb");
        vcx.simulate_mouse_down(pressed, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(pressed, MouseButton::Left, Modifiers::default());
        draw_again(&view, vcx);
        let at = real_offset(&list, height);
        assert!((at - 200.0).abs() < 1.0, "expected row 2 at 200 px, got {at}");
        assert_filled(&list);

        let top_edge = point(x, pane.top());
        vcx.simulate_mouse_down(top_edge, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(top_edge, MouseButton::Left, Modifiers::default());
        draw_again(&view, vcx);
        assert_eq!(list.logical_scroll_top(), gpui::ListOffset::default());

        let bottom_edge = point(x, pane.bottom() - px(4.0));
        vcx.simulate_mouse_down(bottom_edge, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(bottom_edge, MouseButton::Left, Modifiers::default());
        draw_again(&view, vcx);
        assert_eq!(list.bounds_for_item(199).expect("last row").bottom(), pane.bottom());
    }

    /// A thumb pressed with the page 500 px down row 10, which is 1000 px high
    /// among rows of 20 px, and dragged on to 600 px without animation.
    struct InRowTen {
        view: Entity<Rows>,
        list: gpui::ListState,
        height: Rc<std::cell::Cell<Pixels>>,
        press: gpui::Point<Pixels>,
        /// How far below the press the pointer is.
        down: Pixels,
    }

    impl InRowTen {
        /// The pointer goes to `share` of the way from the press to where it was dragged.
        fn drag_to(&self, share: f32, vcx: &mut gpui::VisualTestContext) {
            let at = point(self.press.x, self.press.y + self.down * share);
            vcx.simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
            draw_again(&self.view, vcx);
        }

        /// Row 10 gets `height`, and the rows in `range` are measured anew.
        fn remeasure(&self, height: f32, range: std::ops::Range<usize>, vcx: &mut gpui::VisualTestContext) {
            self.height.set(px(height));
            self.list.remeasure_items(range);
            draw_again(&self.view, vcx);
        }
    }

    fn drag_in_row_ten(cx: &mut gpui::TestAppContext) -> (InRowTen, &mut gpui::VisualTestContext) {
        let row_h = Rc::new(std::cell::Cell::new(px(1_000.0)));
        let row_h_read = row_h.clone();
        let (view, list, vcx) = rows_fn(cx, move |ix| {
            if ix == 10 { row_h_read.get() } else { px(20.0) }
        });
        vcx.update(|_, cx| cx.set_reduce_motion(true));
        let bar = add_bar(&view, vcx);
        crate::scrollbar::set_item_height_hints(
            &list,
            (0..200).map(|ix| if ix == 10 { px(1_000.0) } else { px(20.0) }),
        );
        list.scroll_to(gpui::ListOffset { item_ix: 10, offset_in_item: px(500.0) });
        draw_again(&view, vcx);
        let (top, h, _, x) = bar.snapshot().expect("the page is long");
        let pane = list.viewport_bounds();
        let press = point(x, top + h * 0.5);
        vcx.simulate_mouse_down(press, MouseButton::Left, Modifiers::default());
        let (_, content, shown) = crate::scrollbar::estimated_metrics(&list);
        let travel = pane.size.height - h - px(4.0);
        let down = travel * (px(100.0) / (content - shown));
        let drag = InRowTen { view, list, height: row_h, press, down };
        drag.drag_to(1.0, vcx);
        let moved = drag.list.logical_scroll_top();
        assert_eq!(moved.item_ix, 10);
        assert!((f32::from(moved.offset_in_item) - 600.0).abs() < 2.0, "{moved:?}");
        (drag, vcx)
    }

    /// When a row shrinks during a drag, the press place follows the row's
    /// fraction so dragging back toward the press moves the pointer's way.
    #[test]
    fn a_row_that_shrinks_during_a_drag_keeps_the_press_proportional() {
        let mut cx = gpui::TestAppContext::single();
        let (drag, vcx) = drag_in_row_ten(&mut cx);
        let list = &drag.list;
        drag.height.set(px(500.0));
        list.remeasure();
        draw_again(&drag.view, vcx);
        let after_shrink = list.logical_scroll_top();
        let press_off = drag.height.get() * 0.5;
        assert_eq!(after_shrink.item_ix, 10);
        assert!((f32::from(after_shrink.offset_in_item) - 300.0).abs() < 2.0, "{after_shrink:?}");

        drag.drag_to(0.5, vcx);
        let mid = list.logical_scroll_top();
        assert!(
            mid.item_ix == 10 && mid.offset_in_item < after_shrink.offset_in_item && mid.offset_in_item > press_off,
            "expected between {press_off:?} and {:?}, got {mid:?}",
            after_shrink.offset_in_item,
        );

        drag.drag_to(0.0, vcx);
        assert_eq!(list.logical_scroll_top(), gpui::ListOffset { item_ix: 10, offset_in_item: press_off });
    }

    /// A row that alone is measured anew keeps the page as many pixels down it,
    /// and so the press: the way back is up, and ends at the press.
    #[test]
    fn a_row_that_grows_during_a_drag_keeps_the_press_where_the_page_was() {
        let mut cx = gpui::TestAppContext::single();
        let (drag, vcx) = drag_in_row_ten(&mut cx);
        let moved = drag.list.logical_scroll_top();
        drag.remeasure(2_000.0, 10..11, vcx);
        assert_eq!(drag.list.logical_scroll_top(), moved);

        let press = gpui::ListOffset { item_ix: 10, offset_in_item: px(500.0) };
        drag.drag_to(0.5, vcx);
        let mid = drag.list.logical_scroll_top();
        assert!(
            mid.item_ix == 10 && mid.offset_in_item < moved.offset_in_item && mid.offset_in_item > press.offset_in_item,
            "expected between {press:?} and {moved:?}, got {mid:?}",
        );
        drag.drag_to(0.0, vcx);
        assert_eq!(drag.list.logical_scroll_top(), press);
    }

    /// A row folded away has no height to tell the place in it by: unfolded
    /// again, it has the press where it was.
    #[test]
    fn a_row_folded_away_and_unfolded_during_a_drag_keeps_the_press() {
        let mut cx = gpui::TestAppContext::single();
        let (drag, vcx) = drag_in_row_ten(&mut cx);
        drag.remeasure(0.0, 0..200, vcx);
        drag.remeasure(1_000.0, 0..200, vcx);
        drag.drag_to(0.0, vcx);
        let press = gpui::ListOffset { item_ix: 10, offset_in_item: px(500.0) };
        assert_eq!(drag.list.logical_scroll_top(), press);
    }

    /// No glide redraws forever at either end, including overestimated list
    /// bounds and outline jumps.
    #[test]
    fn no_glide_redraws_forever_at_either_end_including_outline() {
        let short_top: fn(usize) -> Pixels = |ix| px(if ix < 10 { 20.0 } else { 100.0 });
        let short_end: fn(usize) -> Pixels = |ix| px(if ix < 190 { 100.0 } else { 20.0 });
        for (height, open, delta) in [(short_top, 10, -900.0), (short_end, 180, 900.0)] {
            let mut cx = gpui::TestAppContext::single();
            let (view, list, vcx) = rows(&mut cx, height);
            vcx.update(|_, cx| cx.set_reduce_motion(false));
            let smooth = Rc::new(SmoothScroller::for_view(list.clone(), view.entity_id()));
            open_at(open, &view, vcx);
            vcx.update(|w, cx| smooth.scroll_by(delta, w, cx));
            let mut frames = 0;
            while next_frame(vcx) > 0 {
                frames += 1;
                assert!(frames < 100, "delta {delta}: glide still going");
            }
            assert!(!smooth.is_animating(), "delta {delta}");
            assert_eq!(next_frame(vcx), 0, "delta {delta}: keeps redrawing");
        }

        let mut text = String::from("# First\n\n");
        for i in 0..120 {
            text.push_str(&format!("Paragraph number {i} with enough words to fill the note.\n\n"));
        }
        text.push_str("# Last\n\n");
        in_note(&text, Mode::Edit, |ed, vcx| {
            vcx.update(|_, cx| cx.set_reduce_motion(false));
            for _ in 0..60 {
                vcx.executor().advance_clock(crate::motion::refresh_period());
                if next_frame(vcx) == 0 {
                    break;
                }
            }
            let last_block = ed.read_with(vcx, |e, _| e.doc.blocks.len() - 1);
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.scroll_to_outline_path(&marklore_core::edit::TextPath::top(last_block), w, cx);
                });
            });
            vcx.run_until_parked();
            let mut frames = 0;
            while ed.read_with(vcx, |e, _| e.smooth_scroll.is_animating()) {
                vcx.executor().advance_clock(crate::motion::refresh_period());
                next_frame(vcx);
                frames += 1;
                assert!(frames < 200, "outline jump to end still animating");
            }
            vcx.executor().advance_clock(crate::motion::refresh_period());
            assert_eq!(next_frame(vcx), 0, "outline jump to end keeps redrawing");

            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.scroll_to_outline_path(&marklore_core::edit::TextPath::top(0), w, cx);
                });
            });
            vcx.run_until_parked();
            let mut frames = 0;
            while ed.read_with(vcx, |e, _| e.smooth_scroll.is_animating()) {
                vcx.executor().advance_clock(crate::motion::refresh_period());
                next_frame(vcx);
                frames += 1;
                assert!(frames < 200, "outline jump to top still animating");
            }
            vcx.executor().advance_clock(crate::motion::refresh_period());
            assert_eq!(next_frame(vcx), 0, "outline jump to top keeps redrawing");
            let top = ed.read_with(vcx, |e, _| e.list.logical_scroll_top());
            assert_eq!(top, gpui::ListOffset::default());
        });
    }

    /// Rows measured below while the thumb is held, without moving, make the
    /// page 2.5 times as long: a pixel up still goes up, a pixel down goes
    /// down, and back at the pressed point is back at the pressed place.
    #[test]
    fn a_held_thumb_goes_the_pointers_way_after_rows_are_measured() {
        let mut cx = gpui::TestAppContext::single();
        let height: fn(usize) -> Pixels = |ix| px(if ix < 50 { 20.0 } else { 60.0 });
        let (view, list, vcx) = rows(&mut cx, height);
        vcx.update(|_, cx| cx.set_reduce_motion(true));
        let bar = add_bar(&view, vcx);
        open_at(10, &view, vcx);
        let pressed = list.logical_scroll_top();
        let (top, h, _, x) = bar.snapshot().expect("the page is long");
        let at = |dy: f32| point(x, top + h * 0.5 + px(dy));
        vcx.simulate_mouse_down(at(0.0), MouseButton::Left, Modifiers::default());
        crate::scrollbar::set_item_height_hints(&list, (0..200).map(height));
        vcx.update(|_, cx| view.update(cx, |_, cx| cx.notify()));
        vcx.run_until_parked();
        assert_eq!(list.logical_scroll_top(), pressed, "held, not moved");
        let (start, content, _) = crate::scrollbar::estimated_metrics(&list);
        assert_eq!((start, content), (px(200.0), px(10_000.0)));
        let mut go = |dy: f32| {
            vcx.simulate_mouse_move(at(dy), MouseButton::Left, Modifiers::default());
            crate::scrollbar::estimated_metrics(&list).0
        };
        let up = go(-1.0);
        assert!(up < start && up > px(100.0), "a pixel up: {up:?}");
        let down = go(1.0);
        assert!(down > start && down < px(300.0), "a pixel down: {down:?}");
        go(0.0);
        assert_eq!(list.logical_scroll_top(), pressed, "back where it was pressed");
    }

    /// Ten rows of 30 px above count as 20 px each until they are measured: a
    /// thumb dragged to the top and let go there ends at the first row, and so
    /// does one taken hold of again while the page is on its way.
    #[test]
    fn a_thumb_let_go_at_the_top_ends_at_the_first_row() {
        let mut cx = gpui::TestAppContext::single();
        let (view, list, vcx) = rows(&mut cx, |ix| px(if ix < 10 { 30.0 } else { 20.0 }));
        let bar = add_bar(&view, vcx);
        let frames = |n: usize, vcx: &mut gpui::VisualTestContext| {
            for _ in 0..n {
                vcx.update(|w, cx| w.simulate_next_frame(cx));
                vcx.run_until_parked();
            }
        };
        for (reduce, again) in [(true, false), (false, false), (false, true)] {
            vcx.update(|_, cx| cx.set_reduce_motion(reduce));
            open_at(10, &view, vcx);
            assert_eq!(crate::scrollbar::estimated_metrics(&list).0, px(200.0), "ten rows not measured");
            let drag_to_top = |vcx: &mut gpui::VisualTestContext, before_the_move: &dyn Fn(&mut gpui::VisualTestContext)| {
                let (top, h, _, x) = bar.snapshot().expect("the page is long");
                vcx.simulate_mouse_down(point(x, top + h * 0.5), MouseButton::Left, Modifiers::default());
                before_the_move(vcx);
                let edge = point(x, list.viewport_bounds().top());
                vcx.simulate_mouse_move(edge, MouseButton::Left, Modifiers::default());
                vcx.simulate_mouse_up(edge, MouseButton::Left, Modifiers::default());
            };
            drag_to_top(vcx, &|_| ());
            if again {
                frames(3, vcx);
                drag_to_top(vcx, &|vcx| {
                    let held = list.logical_scroll_top();
                    frames(3, vcx);
                    assert_eq!(list.logical_scroll_top(), held, "held, not moved");
                });
            }
            if !reduce {
                frames(60, vcx);
            }
            assert_eq!(list.logical_scroll_top(), gpui::ListOffset::default(), "motion off: {reduce}, again: {again}");
            assert_filled(&list);
        }
    }

    /// A dialog closed while its page glides: nothing scrolls it any more.
    #[test]
    fn a_glide_ends_with_the_scroller_that_started_it() {
        let mut cx = gpui::TestAppContext::single();
        let (view, list, vcx) = rows(&mut cx, row_height);
        vcx.update(|_, cx| cx.set_reduce_motion(false));
        let smooth = Rc::new(SmoothScroller::for_view(list.clone(), view.entity_id()));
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
                    assert!(e.autoscroll.is_none() && !e.has_autoscroll_task(), "nothing to scroll");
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
    fn a_wrapped_selection_paints_the_last_move_without_shaping_again() {
        const NOTE: &str = include_str!("../../../tests/e2e/fixtures/dragcost/wrapped.md");
        let paragraph = NOTE.split_once("\n\n").unwrap().1;
        for mode in [Mode::Read, Mode::Edit] {
            for (text, cell) in [(NOTE, Some((1, 0))), (paragraph, None)] {
                in_note(text, mode, |ed, vcx| {
                    let path = TextPath { cell, ..TextPath::top(0) };
                    let ink = crate::initial_text_style(&crate::settings::current()).selection;
                    let (press, far) = vcx.update(|w, cx| ed.update(cx, |e, cx| {
                        e.style.selection = ink;
                        let lay = &e.painted.get(&path).unwrap().1;
                        let press = lay.flat.text.char_indices().nth(2).unwrap().0;
                        let far = lay.lines[1].range.start;
                        e.click(Caret { path: path.clone(), at: press }, false, 1, None, w, cx);
                        (press, far)
                    }));
                    vcx.run_until_parked();
                    crate::trace::reset();
                    crate::rawdraw::table_work::take();
                    for last in [far, press, 0, 0, far] {
                        vcx.update(|w, cx| {
                            for at in [far, 0, last] {
                                let pos = position(ed.read(cx), &path, at);
                                w.dispatch_event(gpui::PlatformInput::MouseMove(movement(pos)), cx);
                            }
                            w.simulate_next_frame(cx);
                        });
                        vcx.run_until_parked();
                        vcx.update(|w, cx| {
                            let e = ed.read(cx);
                            assert_eq!(e.caret, Caret { path: path.clone(), at: last });
                            let (bounds, layout) = e.painted.get(&path).unwrap();
                            let area = bounds.scale(w.scale_factor());
                            let nearby: Vec<_> = w.painted_quads().into_iter()
                                .filter(|q| q.bounds.intersects(&area))
                                .map(|q| (q.bounds, q.background.as_solid())).collect();
                            let actual: Vec<_> = nearby.iter()
                                .filter_map(|&(b, color)| (color == Some(ink)).then_some(b)).collect();
                            if last == press {
                                assert!(actual.is_empty(), "back at the press");
                            } else {
                                let rects = layout.rects(press.min(last)..press.max(last));
                                assert!(!rects.is_empty());
                                assert_eq!(actual.len(), rects.len(),
                                    "{mode:?} {path:?} press={press} last={last} area={area:?} ink={ink:?} nearby={nearby:?}");
                                for b in rects {
                                    let start = w.pixel_snap_point(bounds.origin + b.origin);
                                    let end = w.pixel_snap_point(bounds.origin + b.bottom_right());
                                    assert!(actual.contains(&gpui::Bounds::from_corners(start, end).scale(w.scale_factor())));
                                }
                            }
                        });
                    }
                    let work = crate::rawdraw::table_work::take();
                    assert_eq!(crate::trace::miss_counts()[2], 0);
                    assert_eq!(work.rows_measured, 0);
                    if cell.is_some() { assert!(work.rows_drawn > 0); }
                });
            }
        }
    }

    #[test]
    fn release_back_in_the_press_cell_preserves_an_unpainted_crossing() {
        with_note("| left | right |\n| --- | --- |\n| alpha | bravo |\n", Mode::Edit, |ed, w, cx| {
            let cell = |col| TextPath { cell: Some((1, col)), ..TextPath::top(0) };
            ed.update(cx, |e, cx| {
                e.click(Caret { path: cell(0), at: 1 }, false, 1, None, w, cx);
                e.drag_move(&movement(position(e, &cell(1), 1)), w, cx);
                e.release_at(&up(position(e, &cell(0), 1)), w, cx);
                assert_eq!(e.live_cell_sel().unwrap().head, (1, 0));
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
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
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
