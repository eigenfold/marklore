//! The texts of raw blocks in a window: an HTML table, code in HTML and folds
//! take a selection, a click and a found text as the note's own blocks do.

use std::path::{Path, PathBuf};

use gpui::{Bounds, Entity, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px, size};
use marklore_core::RawKind;
use marklore_core::doc::Document;
use marklore_core::edit::{Caret, TextPath};
use marklore_core::rawview;

use crate::editor::{Editor, Redo, Undo};
use crate::editor::state_tests::test_style;
use crate::modes::Mode;
use crate::rawdraw::codetoolbar::shot_toolbar;
use crate::rawdraw::html::RawEditor;
use crate::textblock::shared_cache;

fn open<'a>(cx: &'a mut TestAppContext, mode: Mode, text: &str) -> (Entity<Editor>, &'a mut VisualTestContext) {
    open_file(cx, Path::new("Note.md"), mode, text, |_| {})
}

fn open_file<'a>(
    cx: &'a mut TestAppContext,
    file: &Path,
    mode: Mode,
    text: &str,
    init: impl FnOnce(&mut Editor),
) -> (Entity<Editor>, &'a mut VisualTestContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (file, text) = (file.to_path_buf(), text.to_string());
    let (ed, vcx) = cx.add_window_view(|_, cx| {
        let mut e = Editor::from_text(file, text, None, test_style(), "test", 18, PathBuf::new(), cx);
        init(&mut e);
        e
    });
    vcx.simulate_resize(size(px(1000.0), px(700.0)));
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
    vcx.run_until_parked();
    (ed, vcx)
}

/// The path of the text `text` of the raw block at `raw`, whatever numbers it.
fn text_path(e: &Editor, raw: &TextPath, text: &str) -> TextPath {
    let texts = e.doc.raw_texts(raw).expect("a raw block");
    let number = texts.in_order().find(|(_, t)| t.flat.text.contains(text)).expect("the text is in the block").0;
    Document::raw_html_path(raw, number)
}

/// The window point where `needle` of the painted text at `path` begins, or ends.
fn point_at(vcx: &mut VisualTestContext, ed: &Entity<Editor>, path: &TextPath, needle: &str, after: bool) -> Point<Pixels> {
    vcx.update(|_, cx| {
        let (bounds, layout) = ed.read(cx).painted.get(path).cloned().expect("the text is painted");
        let at = layout.flat.text.find(needle).expect("the words are in the text") + if after { needle.len() } else { 0 };
        let caret = layout.caret_rect(at, false);
        bounds.origin + caret.origin + point(px(1.0), caret.size.height / 2.0)
    })
}

/// Drags over `words` of the text at `path`, and what is selected then.
fn drag_over(vcx: &mut VisualTestContext, ed: &Entity<Editor>, path: &TextPath, words: &str) -> String {
    let (from, to) = (point_at(vcx, ed, path, words, false), point_at(vcx, ed, path, words, true));
    vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let (a, b) = e.sel().expect("a selection");
        assert_eq!((&a.path, &b.path), (path, path));
        e.doc.flat(path).expect("a text").text[a.at..b.at].to_string()
    })
}

/// Opens the search for `query`, which the note has `count` times; the first of them is the current one.
fn search(vcx: &mut VisualTestContext, ed: &Entity<Editor>, query: &str, count: usize) {
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.open_find(w, cx);
            e.find_input.update(cx, |input, cx| input.set_text(query, cx));
            e.refresh_find(true, cx);
            let find = e.find.as_ref().expect("find is open");
            assert_eq!((find.matches.len(), find.current), (count, Some(0)));
        });
    });
}

/// Steps to the next match, or the one before, and draws the frames asked for
/// until the view rests: all of the match is then inside the view, and nothing
/// that folds, cuts or scrolls its text hides it. Returns the path of its text.
fn step(vcx: &mut VisualTestContext, ed: &Entity<Editor>, forward: bool) -> TextPath {
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.step_find(forward, w, cx)));
    settle(vcx);
    let shown = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let find = e.find.as_ref().expect("find is open");
            let found = &find.matches[find.current.expect("the search is at a match")];
            let path = found.text_path(&e.doc);
            assert!(!e.doc.is_folded_away(&path), "a closed fold hides {path:?}");
            let text = e.drawn_text(&path).unwrap_or_else(|| panic!("{path:?} is not drawn"));
            let rects: Vec<Bounds<Pixels>> = found.spans().iter().flat_map(|span| text.rects(span)).collect();
            assert!(!rects.is_empty(), "the match in {path:?} is not drawn");
            let view = e.list.viewport_bounds();
            for at in &rects {
                assert!(at.is_contained_within(&view), "the match is drawn at {at:?}, the view is {view:?}");
                let hidden = e.table_hides(&path, at.center()) || e.code_hides(&path, at.center());
                assert!(!hidden, "the box around {path:?} hides the match at {at:?}");
            }
            (path, rects, e.list.logical_scroll_top())
        })
    };
    let first = shown(vcx);
    for _ in 0..3 {
        vcx.update(|w, _| w.refresh());
        settle(vcx);
    }
    assert_eq!(shown(vcx), first, "the view goes on after the step");
    first.0
}

/// Draws the frames the window asks for, which end.
fn settle(vcx: &mut VisualTestContext) {
    for _ in 0..40 {
        vcx.run_until_parked();
        if vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0 {
            return;
        }
    }
    panic!("the view keeps asking for frames");
}

/// Lines of HTML, as many as fill the view more than twice.
fn long_html(word: &str) -> String {
    (1..=60).map(|i| format!("<p>{word} {i}</p>\n")).collect()
}

/// Code long enough to be cut at a fold.
fn long_code() -> String {
    (1..=40).map(|i| format!("let value_{i:02} = {i};\n")).collect()
}

/// `text` in a quote nested too deep to be edited: it is kept as its source,
/// and no selection takes its texts.
fn raw_quote(text: &str) -> String {
    let quote = "> ".repeat(marklore_core::quote::MAX_QUOTE_DEPTH + 1);
    text.lines().map(|line| format!("{quote}{line}\n")).collect()
}

#[test]
fn a_table_written_as_html_takes_a_selection_and_shows_its_links() {
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(
        &mut cx,
        Mode::Read,
        "Intro.\n\n<table>\n<tr><th>Head</th></tr>\n<tr><td>some words here</td></tr>\n<tr><td><a href=\"https://example.com/\">a link</a></td></tr>\n</table>\n\nAfter.\n",
    );
    let raw = TextPath::top(1);
    let (words, link) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        // Its rows and columns are still known, and which cell shows a text.
        assert!(e.visible_tables().iter().any(|(path, _)| *path == raw));
        let words = text_path(e, &raw, "words");
        assert_eq!(e.doc.cell_path(&words), Some(TextPath { cell: Some((1, 0)), ..raw.clone() }));
        (words, text_path(e, &raw, "a link"))
    });
    assert_eq!(drag_over(vcx, &ed, &words, "words"), "words");
    let link = point_at(vcx, &ed, &link, "a link", false) + point(px(4.0), px(0.0));
    vcx.simulate_click(link, Modifiers::default());
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let asked = ed.read(cx).modal_dialog.as_ref().expect("a click on the link asks before it opens");
        assert_eq!(asked.message.as_ref(), "https://example.com/");
    });
}

/// A step goes to the row the words are in, whether or not the table has a header.
#[test]
fn a_step_to_a_far_row_of_a_table_written_as_html_shows_it_and_the_way_back_too() {
    for header in ["<tr><th>Head</th><th>More</th></tr>\n", ""] {
        let row = |i: usize| match i {
            4 | 150 => format!("<tr><td>{i}</td><td>needle {i}</td></tr>\n"),
            _ => format!("<tr><td>{i}</td><td>row</td></tr>\n"),
        };
        let rows: String = (1..=200).map(row).collect();
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open(&mut cx, Mode::Read, &format!("Intro.\n\n<table>\n{header}{rows}</table>\n\nAfter.\n"));
        let raw = TextPath::top(1);
        search(vcx, &ed, "needle", 2);
        for (forward, words) in [(true, "needle 150"), (false, "needle 4"), (true, "needle 150"), (true, "needle 4")] {
            let path = step(vcx, &ed, forward);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(path, text_path(e, &raw, words));
                let (row, _) = e.doc.cell_path(&path).and_then(|p| p.cell).expect("a cell");
                let at = e.drawn_text(&path).expect("the words are drawn").bounds.center();
                let drawn = e.table_hits.drawn_rows(&raw);
                assert!(drawn.iter().any(|(shown, b)| *shown == row && b.contains(&at)), "row {row} is not at {at:?}");
            });
        }
    }
}

#[test]
fn a_step_to_a_text_in_a_closed_fold_of_long_html_brings_it_into_view() {
    let note = format!(
        "Intro.\n\n<div>\n<p>a needle above</p>\n{}<details><summary>Fold</summary>\n{}<p>the needle</p>\n{}</details>\n</div>\n\nAfter.\n",
        long_html("Shown"), long_html("Hidden"), long_html("Below"),
    );
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    let (above, inside) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let raw = marklore_core::quote::raw_quote_path(&e.doc, 1);
        let inside = text_path(e, &raw, "the needle");
        assert!(e.doc.is_folded_away(&inside));
        (text_path(e, &raw, "a needle above"), inside)
    });
    search(vcx, &ed, "needle", 2);
    assert_eq!(step(vcx, &ed, true), inside);
    assert_eq!(step(vcx, &ed, false), above);
    assert_eq!(step(vcx, &ed, true), inside);
}

#[test]
fn long_code_in_html_takes_a_selection_and_opens_for_a_hit_behind_its_fold() {
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(
        &mut cx,
        Mode::Edit,
        &format!("Intro.\n\n<div>\n<p>Before</p>\n<pre><code>{}let needle = 0;</code></pre>\n</div>\n", long_code()),
    );
    let path = vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(e.editable);
        let path = text_path(e, &TextPath::top(1), "needle");
        let card = shot_toolbar(Some(ed.entity_id()), &path).expect("the card of the code knows its editor");
        assert!(card.foldable && card.collapsed, "long code of raw HTML is cut in every mode");
        path
    });
    // The selection knows the box of the code.
    let first = point_at(vcx, &ed, &path, "value_01", false);
    vcx.update(|_, cx| assert_eq!(ed.read(cx).code_body_at(first), Some(path.clone())));
    assert_eq!(drag_over(vcx, &ed, &path, "value_01"), "value_01");

    // Dragged below the edge the code is cut at, it ends on the last line that shows.
    let cut = vcx.update(|_, cx| ed.read(cx).code_clip(&path).expect("the box of the code").bounds().bottom());
    let from = point_at(vcx, &ed, &path, "value_03", false);
    let below = point(from.x + px(60.0), cut + px(20.0));
    vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_move(below, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_up(below, MouseButton::Left, Modifiers::default());
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let (a, b) = e.sel().expect("a selection");
        assert_eq!((&a.path, &b.path), (&path, &path));
        let (bounds, layout) = e.painted.get(&path).expect("the code is painted");
        let (start, to) = (layout.caret_rect(a.at, false), layout.caret_rect(b.at, false));
        assert!(to.top() > start.bottom(), "the selection goes down several lines");
        let line = bounds.top() + to.top();
        assert!(line < cut && line + to.size.height * 2.0 > cut, "it ends at {line:?}, the code is cut at {cut:?}");
    });

    search(vcx, &ed, "needle", 1);
    assert_eq!(step(vcx, &ed, true), path);
    vcx.update(|_, cx| assert!(ed.read(cx).is_code_open(&path)));
}

/// The box of unwrapped code scrolls to a match far to the right and back,
/// where a selection takes the code and where none does.
#[test]
fn a_step_along_a_long_line_of_unwrapped_code_scrolls_its_box_both_ways() {
    let line = format!("needle_first = {} needle_last", "word ".repeat(200));
    for note in [
        format!("Intro.\n\n<div>\n<pre><code>{line}</code></pre>\n</div>\n\nAfter.\n"),
        format!("Intro.\n\n{}\nAfter.\n", raw_quote(&format!("```\n{line}\n```"))),
    ] {
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open(&mut cx, Mode::Read, &note);
        let path = vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                let raw = if matches!(e.doc.node(&TextPath::top(1)), Some(marklore_core::Block::Quote(_))) {
                    marklore_core::quote::raw_quote_path(&e.doc, 1)
                } else {
                    TextPath::top(1)
                };
                let path = text_path(e, &raw, "needle_last");
                e.set_code_wrapped(&path, false);
                cx.notify();
                path
            })
        });
        vcx.run_until_parked();
        search(vcx, &ed, "needle", 2);
        for (forward, at_end) in [(true, true), (false, false), (true, true), (true, false)] {
            assert_eq!(step(vcx, &ed, forward), path);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let card = shot_toolbar(Some(ed.entity_id()), &path).expect("the card of the code");
                assert!(!card.wrap);
                let box_bounds = e.table_hits.scroll_box_bounds(&path).expect("the scroll box is drawn");
                let find = e.find.as_ref().expect("find is open");
                let text = e.drawn_text(&path).expect("the code is drawn");
                let hits: Vec<_> = find.matches.iter().map(|m| text.rects(&m.spans()[0])[0]).collect();
                let (first, last) = (hits[0], hits[1]);
                if at_end {
                    assert!(
                        box_bounds.contains(&last.center())
                            && last.right() <= box_bounds.right()
                            && first.right() < box_bounds.left(),
                        "{hits:?} in {box_bounds:?}"
                    );
                } else {
                    assert!(
                        box_bounds.contains(&first.center())
                            && first.right() <= box_bounds.right()
                            && last.left() > box_bounds.right(),
                        "{hits:?} in {box_bounds:?}"
                    );
                }
            });
        }
    }
}

#[test]
fn a_fold_in_a_quote_kept_as_its_source_opens_for_a_hit_and_by_its_arrow() {
    let fold = raw_quote("<details>\n<summary>Fold</summary>\n<p>the needle</p>\n</details>");
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &format!("{fold}\nAfter.\n"));
    search(vcx, &ed, "needle", 1);
    let path = step(vcx, &ed, true);
    let arrow = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let (raw, _, _) = e.doc.raw_text_at(&path).expect("a text of the quote");
        assert!(matches!(e.doc.node(&raw), Some(marklore_core::Block::Raw { kind: RawKind::Quote, .. })));
        let fold = text_path(e, &raw, "Fold");
        let hits = e.fold_hits.borrow();
        hits.iter().find(|(at, _)| *at == fold).expect("the arrow is painted").1.center()
    });
    for closed in [true, false] {
        vcx.simulate_click(arrow, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| assert_eq!(ed.read(cx).doc.is_folded_away(&path), closed));
    }
}

#[test]
fn a_step_into_a_fold_far_down_a_quote_kept_as_its_source_brings_it_into_view() {
    let quote = raw_quote(&format!(
        "<p>a needle above</p>\n{}<details><summary>Fold</summary>\n{}<p>the needle</p>\n{}</details>",
        long_html("Shown"), long_html("Hidden"), long_html("Below"),
    ));
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &format!("Intro.\n\n{quote}\nAfter.\n"));
    let (above, inside) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let raw = marklore_core::quote::raw_quote_path(&e.doc, 1);
        let inside = text_path(e, &raw, "the needle");
        assert!(e.doc.is_folded_away(&inside));
        (text_path(e, &raw, "a needle above"), inside)
    });
    search(vcx, &ed, "needle", 2);
    assert_eq!(step(vcx, &ed, true), inside);
    assert_eq!(step(vcx, &ed, false), above);
    assert_eq!(step(vcx, &ed, true), inside);
}

/// The rows of an index page are not its blocks: folds and cut code of its HTML open there too.
#[test]
fn a_step_on_an_index_page_opens_the_fold_and_the_code_a_match_is_in() {
    let note = format!(
        "Intro.\n\n- [One](one.md)\n- [Two](two.md)\n\n<div>\n{}<details><summary>Fold</summary>\n{}<p>the needle</p>\n</details>\n</div>\n\n<div>\n<pre><code>{}let needle = 0;</code></pre>\n</div>\n\nAfter.\n",
        long_html("Shown"), long_html("Hidden"), long_code(),
    );
    let mut cx = TestAppContext::single();
    let page = PathBuf::from("Folder").join("_目录.md");
    let (ed, vcx) = open_file(&mut cx, &page, Mode::Read, &note, |e| {
        e.index_view = Some(crate::indexview::IndexViewState::new());
    });
    let (folded, code) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(e.is_index_view());
        let raws: Vec<TextPath> = (0..e.doc.blocks.len()).map(TextPath::top).filter(|p| e.doc.is_raw_html_block(p)).collect();
        assert_eq!(raws.len(), 2);
        let (folded, code) = (text_path(e, &raws[0], "the needle"), text_path(e, &raws[1], "needle"));
        assert!(e.doc.is_folded_away(&folded) && !e.is_code_open(&code));
        (folded, code)
    });
    search(vcx, &ed, "needle", 2);
    assert_eq!(step(vcx, &ed, true), code);
    vcx.update(|_, cx| assert!(ed.read(cx).is_code_open(&code)));
    assert_eq!(step(vcx, &ed, false), folded);
    assert_eq!(step(vcx, &ed, true), code);
}

/// What is open in a note stays open where its block goes: a paragraph put in
/// above it, taken out again, both undone, and the whole text replaced.
#[test]
fn opened_code_and_an_opened_fold_of_html_keep_open_as_blocks_above_come_and_go() {
    let note = format!(
        "Intro.\n\nSecond.\n\n<div>\n<pre><code>{}</code></pre>\n</div>\n\n<div>\n<details><summary>Fold</summary>\n<p>inside</p>\n</details>\n</div>\n\nAfter.\n",
        long_code(),
    );
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &note);
    let (arrow, button) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let fold = text_path(e, &TextPath::top(3), "Fold");
        let hits = e.fold_hits.borrow();
        let arrow = hits.iter().find(|(at, _)| *at == fold).expect("the arrow is painted").1.center();
        let card = shot_toolbar(Some(ed.entity_id()), &text_path(e, &TextPath::top(2), "value_01")).expect("the card");
        (arrow, card.fold_bounds.expect("the button of the fold").center())
    });
    // The fold is below the code, which grows when it opens.
    vcx.simulate_click(arrow, Modifiers::default());
    vcx.run_until_parked();
    vcx.simulate_click(button, Modifiers::default());
    vcx.run_until_parked();

    let assert_open = |vcx: &mut VisualTestContext, code: usize, blocks: usize, when: &str| {
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.doc.blocks.len(), blocks, "block count {when}");
            assert_eq!(e.list.item_count(), blocks, "list item count {when}");
            assert!(e.is_code_open(&text_path(e, &TextPath::top(code), "value_01")), "the code is cut {when}");
            assert!(!e.doc.is_folded_away(&text_path(e, &TextPath::top(code + 1), "inside")), "the fold is closed {when}");
        });
    };
    assert_open(vcx, 2, 5, "at first");
    let caret = |block: usize, at: usize| Caret { path: TextPath::top(block), at };
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.move_to(caret(0, "Intro.".len()), false, cx);
            e.enter(&crate::editor::Enter, w, cx);
        });
    });
    assert_open(vcx, 3, 6, "with a paragraph split in");
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.undo(&Undo, w, cx)));
    assert_open(vcx, 2, 5, "with it undone");
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.redo(&Redo, w, cx)));
    assert_open(vcx, 3, 6, "with it done again");
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.move_to(caret(1, 0), false, cx);
            e.paste_text("New.", cx);
            assert_eq!(e.doc.flat(&TextPath::top(1)).unwrap().text, "New.");
        });
    });
    assert_open(vcx, 3, 6, "with text pasted into the new paragraph");
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.move_to(caret(0, "Intro.".len()), false, cx);
            e.move_to(caret(1, "New.".len()), true, cx);
            e.checkpoint_isolated();
            assert!(e.delete_selection_and_land(cx));
        });
    });
    assert_open(vcx, 2, 5, "with the paragraph taken out");
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.undo(&Undo, w, cx)));
    assert_open(vcx, 3, 6, "with that undone");
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            let text = format!("Top.\n\n{}", e.note_text());
            e.replace_whole_document_text(&text, cx);
        });
    });
    assert_open(vcx, 4, 7, "with another text of the note");
}

/// The same inline footnote in two columns of a raw block has two numbers; and what is laid out
/// is the text the block was read into, not a copy.
#[test]
fn the_texts_of_raw_html_share_what_was_read_and_number_their_own_footnotes() {
    const COLUMNS: &str = "<div class=\"columns\">\n<div class=\"column\">\n\nOne.^[same]\n\n</div>\n<div class=\"column\">\n\nTwo.^[same]\n\n</div>\n</div>";
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, COLUMNS);
    vcx.update(|window, cx| {
        let texts = rawview::raw_texts_cached(RawKind::Html, COLUMNS);
        // A note reads this source as columns of its own, so the raw block is made here.
        let select = {
            let e = ed.read(cx);
            RawEditor {
                editor: ed.clone(),
                raw_path: TextPath::top(0),
                paint_rev: e.doc_rev(),
                selectable: true,
                active: Default::default(),
                fold_hits: e.fold_hits.clone(),
                drawn: e.drawn_texts_sink(),
            }
        };
        for (number, slot) in texts.slots.iter().enumerate() {
            let text = select.text(&texts, number, &test_style(), gpui::TextAlign::Left).expect("a text a selection takes");
            let (given, layout) = shared_cache::given(&text, window, cx);
            let given = given.expect("the text is given");
            assert!(std::rc::Rc::ptr_eq(&given, &slot.flat));
            let path = Document::raw_html_path(&select.raw_path, number);
            assert!(std::rc::Rc::ptr_eq(&given, &ed.read(cx).preview_flat(&path, std::rc::Rc::clone(&given))));
            assert_eq!(layout.links[0].1.dest, format!("#fn{}", number + 1));
        }
        assert_eq!(texts.slots.len(), 2);
    });

    // The card of a code box on the page holds the code that was read, too.
    const CODE: &str = "<div>\n<pre><code>let x = 1;</code></pre>\n</div>";
    let texts = rawview::raw_texts_cached(RawKind::Html, CODE);
    let undrawn = std::rc::Rc::strong_count(&texts.slots[0].flat);
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, CODE);
    vcx.update(|_, cx| {
        let path = Document::raw_html_path(&TextPath::top(0), 0);
        assert!(shot_toolbar(Some(ed.entity_id()), &path).is_some(), "the code is drawn as a card");
        assert!(ed.read(cx).doc.raw_texts(&TextPath::top(0)).is_some_and(|read| std::rc::Rc::ptr_eq(&read, &texts)));
    });
    assert!(std::rc::Rc::strong_count(&texts.slots[0].flat) > undrawn, "the card holds a copy of the code");
}

#[test]
fn undo_and_redo_of_frontmatter_and_paragraph_inserted_at_start_keep_open_states() {
    let note = format!(
        "Intro.\n\n<div>\n<pre><code>{}</code></pre>\n</div>\n\n<div>\n<details><summary>Fold</summary>\n<p>inside</p>\n</details>\n</div>\n",
        long_code(),
    );
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &note);
    let (arrow, button) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let fold = text_path(e, &TextPath::top(2), "Fold");
        let hits = e.fold_hits.borrow();
        let arrow = hits.iter().find(|(at, _)| *at == fold).expect("the arrow is painted").1.center();
        let card = shot_toolbar(Some(ed.entity_id()), &text_path(e, &TextPath::top(1), "value_01")).expect("the card");
        (arrow, card.fold_bounds.expect("the button of the fold").center())
    });
    vcx.simulate_click(arrow, Modifiers::default());
    vcx.run_until_parked();
    vcx.simulate_click(button, Modifiers::default());
    vcx.run_until_parked();

    let assert_state = |vcx: &mut VisualTestContext, code: usize, blocks: usize, when: &str| {
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.doc.blocks.len(), blocks, "blocks {when}");
            assert_eq!(e.list.item_count(), blocks, "list items {when}");
            assert!(e.is_code_open(&text_path(e, &TextPath::top(code), "value_01")), "code open {when}");
            assert!(!e.doc.is_folded_away(&text_path(e, &TextPath::top(code + 1), "inside")), "fold open {when}");
        });
    };
    assert_state(vcx, 1, 3, "initially");

    // Insert frontmatter at the start, undo, redo, then undo back.
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.checkpoint_isolated();
            e.insert_frontmatter_and_open("title: Test", cx);
        });
    });
    assert_state(vcx, 2, 4, "after frontmatter insert");
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.undo(&Undo, w, cx)));
    assert_state(vcx, 1, 3, "after frontmatter undo");
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.redo(&Redo, w, cx)));
    assert_state(vcx, 2, 4, "after frontmatter redo");
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.undo(&Undo, w, cx)));
    assert_state(vcx, 1, 3, "after reverting frontmatter");

    // Insert a paragraph at the start, undo, redo.
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.move_to(Caret { path: TextPath::top(0), at: 0 }, false, cx);
            e.enter(&crate::editor::Enter, w, cx);
        });
    });
    assert_state(vcx, 2, 4, "after paragraph insert at start");
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.undo(&Undo, w, cx)));
    assert_state(vcx, 1, 3, "after paragraph undo");
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.redo(&Redo, w, cx)));
    assert_state(vcx, 2, 4, "after paragraph redo");
}

#[test]
fn swapping_two_code_blocks_from_source_pane_keeps_open_and_wrap_states() {
    let first = format!("```rust\n{}\n```", long_code().trim_end());
    let second = format!("```python\n{}\n```", (1..=40).map(|i| format!("item_{i:02} = {i}\n")).collect::<String>().trim_end());
    let note = format!("{first}\n\n{second}\n");
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &note);
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.set_code_open(&TextPath::top(0), true);
            e.set_code_wrapped(&TextPath::top(1), false);
            cx.notify();
        });
    });
    vcx.run_until_parked();

    let swapped = format!("{second}\n\n{first}\n");
    vcx.update(|_, cx| ed.update(cx, |e, cx| e.replace_whole_document_text_from_source(&swapped, cx)));
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(!e.is_code_open(&TextPath::top(0)), "python moved to 0 and stays closed");
        assert!(!e.is_code_wrapped(&TextPath::top(0)), "python moved to 0 and stays unwrapped");
        assert!(e.is_code_open(&TextPath::top(1)), "rust moved to 1 and stays open");
        assert!(e.is_code_wrapped(&TextPath::top(1)), "rust moved to 1 and stays wrapped");
    });
}

#[test]
fn replacing_a_match_with_long_text_reveals_the_next_match() {
    let note = "first needle here\n\nsecond needle target\n".to_string();
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &note);
    let long_replacement = (1..=60).map(|i| format!("expanded line {i} filling viewport")).collect::<Vec<_>>().join(" ");
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.open_find_replace(w, cx);
            e.find_input.update(cx, |input, cx| input.set_text("needle", cx));
            e.refresh_find(true, cx);
            let replace_input = e.find.as_ref().expect("find is open").replace_input.clone();
            replace_input.update(cx, |input, cx| input.set_text(&long_replacement, cx));
            e.replace_current_find(w, cx);
        });
    });
    settle(vcx);
    vcx.update(|w, _| w.refresh());
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let first = e.doc.flat(&TextPath::top(0)).expect("block 0 text").text;
        assert!(first.contains(&long_replacement), "first match was not replaced");
        assert!(!first.contains("needle"), "old needle still present in block 0");
        let find = e.find.as_ref().expect("find is open");
        assert_eq!(find.matches.len(), 1, "only the second match should remain");
        let cur = find.current.expect("next match is selected");
        let found = &find.matches[cur];
        let path = found.text_path(&e.doc);
        assert_eq!(path, TextPath::top(1), "current match should be in block 1");
        let text = e.drawn_text(&path).expect("next match is drawn");
        let rects: Vec<Bounds<Pixels>> = found.spans().iter().flat_map(|span| text.rects(span)).collect();
        let view = e.list.viewport_bounds();
        assert!(!rects.is_empty(), "next match has drawn rects");
        for at in &rects {
            assert!(at.is_contained_within(&view), "next match at {at:?} outside {view:?}");
        }
    });
}

#[test]
fn two_sideways_steps_without_settling_bring_the_third_match_into_view() {
    let gap = "word ".repeat(180);
    let line = format!("hit_one = {gap} hit_two = {gap} hit_three = {gap} tail_end");
    let note = format!("Intro.\n\n<div>\n<pre><code>{line}</code></pre>\n</div>\n\nAfter.\n");
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    let path = vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            let path = text_path(e, &TextPath::top(1), "hit_three");
            e.set_code_wrapped(&path, false);
            cx.notify();
            path
        })
    });
    vcx.run_until_parked();
    search(vcx, &ed, "hit_", 3);
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.step_find(true, w, cx);
            e.step_find(true, w, cx);
        });
    });
    settle(vcx);
    vcx.update(|w, _| w.refresh());
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let find = e.find.as_ref().expect("find is open");
        assert_eq!(find.current, Some(2));
        let found = &find.matches[2];
        let text = e.drawn_text(&path).expect("code is drawn");
        let rects = text.rects(&found.spans()[0]);
        let box_bounds = e.table_hits.scroll_box_bounds(&path).expect("scroll box is drawn");
        let hkey = shot_toolbar(Some(ed.entity_id()), &path).expect("card").hscroll_key;
        let snap = crate::rawdraw::hscroll::snapshot(&hkey).expect("hscroll snapshot");
        assert!(snap.shown && snap.offset_x < snap.max_x - 10.0, "third match should not rely on end clamp: {snap:?}");
        assert!(!rects.is_empty());
        assert!(
            rects.iter().all(|r| box_bounds.contains(&r.center()) && r.right() <= box_bounds.right()),
            "third match {rects:?} not inside {box_bounds:?}"
        );
    });
}

#[test]
fn a_match_spanning_two_lines_at_the_lower_edge_is_brought_completely_into_view() {
    let lead: String = (1..=40).map(|i| format!("Spacer paragraph {i}.\n\n")).collect();
    let phrase = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon";
    let note = format!("{lead}{phrase}\n");
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    vcx.simulate_resize(size(px(420.0), px(500.0)));
    vcx.run_until_parked();
    search(vcx, &ed, phrase, 1);
    vcx.update(|w, cx| {
        ed.update(cx, |e, _| {
            e.clear_pending_reveal();
            e.list.scroll_to_reveal_item(40);
            w.refresh();
        });
    });
    settle(vcx);
    vcx.update(|_, cx| {
        ed.update(cx, |e, _| {
            let find = e.find.as_ref().expect("find is open");
            let found = &find.matches[0];
            let path = found.text_path(&e.doc);
            let text = e.drawn_text(&path).expect("match text is drawn");
            let rects: Vec<Bounds<Pixels>> = found.spans().iter().flat_map(|span| text.rects(span)).collect();
            let view = e.list.viewport_bounds();
            assert!(rects.len() >= 2, "expected match to wrap across at least two lines, got {rects:?}");
            // Place the last line slightly below the viewport bottom while keeping the first visible.
            let target_last_bottom = view.bottom() + rects.last().unwrap().size.height * 0.6;
            e.list.scroll_by(rects.last().unwrap().bottom() - target_last_bottom);
            e.forget_paint();
        });
    });
    vcx.update(|w, _| w.refresh());
    settle(vcx);
    let mut last_top = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let find = e.find.as_ref().expect("find is open");
        let found = &find.matches[0];
        let path = found.text_path(&e.doc);
        let text = e.drawn_text(&path).expect("match text is drawn");
        let rects: Vec<Bounds<Pixels>> = found.spans().iter().flat_map(|span| text.rects(span)).collect();
        let view = e.list.viewport_bounds();
        assert!(rects[0].top() >= view.top() && rects[0].bottom() <= view.bottom(), "first line should start visible: {rects:?} in {view:?}");
        assert!(rects.last().unwrap().bottom() > view.bottom(), "last line should overhang bottom: {rects:?} in {view:?}");
        e.list.logical_scroll_top()
    });
    let mut scroll_changes = 0usize;
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.step_find(true, w, cx)));
    for _ in 0..20 {
        vcx.run_until_parked();
        let now_top = vcx.update(|_, cx| ed.read(cx).list.logical_scroll_top());
        if now_top != last_top {
            scroll_changes += 1;
            last_top = now_top;
        }
        if vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0 {
            break;
        }
    }
    assert_eq!(scroll_changes, 1, "expected exactly one scroll adjustment, saw {scroll_changes}");
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let find = e.find.as_ref().expect("find is open");
        let found = &find.matches[find.current.expect("current match")];
        let path = found.text_path(&e.doc);
        let text = e.drawn_text(&path).expect("match text is drawn");
        let rects: Vec<Bounds<Pixels>> = found.spans().iter().flat_map(|span| text.rects(span)).collect();
        let view = e.list.viewport_bounds();
        assert!(rects.len() >= 2, "expected match to wrap across at least two lines, got {rects:?}");
        for at in &rects {
            assert!(at.is_contained_within(&view), "line rect {at:?} outside viewport {view:?}");
        }
    });
}

#[test]
fn typing_past_the_right_edge_of_unwrapped_code_and_a_wide_table_follows_the_caret_sideways() {
    // 1. Unwrapped code block
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, "```rust\nlet x = 1;\n```\n");
    vcx.simulate_resize(size(px(600.0), px(500.0)));
    vcx.run_until_parked();
    let code = TextPath::top(0);
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.set_code_wrapped(&code, false);
            e.move_to(Caret { path: code.clone(), at: "let x = 1;".len() }, false, cx);
            cx.notify();
        });
    });
    settle(vcx);
    for _ in 0..15 {
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                gpui::EntityInputHandler::replace_text_in_range(e, None, "_long_ident", w, cx);
            });
        });
    }
    settle(vcx);
    let code_offset_1 = vcx.update(|_, _| {
        let key = shot_toolbar(Some(ed.entity_id()), &code).expect("code card").hscroll_key;
        let snap = crate::rawdraw::hscroll::snapshot(&key).expect("code hscroll snapshot 1");
        assert!(snap.shown && snap.offset_x > 0.0, "expected code box to scroll right after typing: {snap:?}");
        snap.offset_x
    });
    for _ in 0..5 {
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                gpui::EntityInputHandler::replace_text_in_range(e, None, "_long_ident", w, cx);
            });
        });
    }
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let key = shot_toolbar(Some(ed.entity_id()), &code).expect("code card").hscroll_key;
        let snap = crate::rawdraw::hscroll::snapshot(&key).expect("code hscroll snapshot");
        assert!(
            snap.shown && snap.offset_x > code_offset_1,
            "expected code box to keep following caret sideways ({code_offset_1} -> {}): {snap:?}",
            snap.offset_x
        );
        let box_bounds = e.table_hits.scroll_box_bounds(&code).expect("code scroll box bounds");
        let (bounds, layout) = e.painted.get(&code).expect("code painted");
        let caret = layout.caret_rect(e.caret.at, e.upstream);
        let caret_x = bounds.origin.x + caret.origin.x;
        assert!(
            caret_x >= box_bounds.left() && caret_x <= box_bounds.right(),
            "code caret x={caret_x:?} outside {box_bounds:?}"
        );
    });

    // 2. Wide table cell
    let mut cx = TestAppContext::single();
    let md = "| C0 | C1 | C2 | C3 | C4 | C5 |\n| --- | --- | --- | --- | --- | --- |\n| start | b | c | d | e | f |\n";
    let (ed, vcx) = open(&mut cx, Mode::Edit, md);
    vcx.simulate_resize(size(px(600.0), px(500.0)));
    vcx.run_until_parked();
    let table = TextPath::top(0);
    let cell = TextPath { cell: Some((1, 0)), ..table.clone() };
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.move_to(Caret { path: cell.clone(), at: "start".len() }, false, cx);
            cx.notify();
        });
    });
    settle(vcx);
    for _ in 0..15 {
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                gpui::EntityInputHandler::replace_text_in_range(e, None, "_widechunk", w, cx);
            });
        });
    }
    settle(vcx);
    let table_offset_1 = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let key = format!("table:{}:{table:?}", e.table_hits.scope_id());
        let snap = crate::rawdraw::hscroll::snapshot(&key).expect("table hscroll snapshot 1");
        assert!(snap.shown && snap.offset_x > 0.0, "expected table box to scroll right after typing: {snap:?}");
        snap.offset_x
    });
    for _ in 0..5 {
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                gpui::EntityInputHandler::replace_text_in_range(e, None, "_widechunk", w, cx);
            });
        });
    }
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let key = format!("table:{}:{table:?}", e.table_hits.scope_id());
        let snap = crate::rawdraw::hscroll::snapshot(&key).expect("table hscroll snapshot");
        assert!(
            snap.shown && snap.offset_x > table_offset_1,
            "expected table box to keep following caret sideways ({table_offset_1} -> {}): {snap:?}",
            snap.offset_x
        );
        let box_bounds = e.table_hits.scroll_box_bounds(&table).expect("table scroll box bounds");
        let (bounds, layout) = e.painted.get(&cell).expect("cell painted");
        let caret = layout.caret_rect(e.caret.at, e.upstream);
        let caret_x = bounds.origin.x + caret.origin.x;
        assert!(
            caret_x >= box_bounds.left() && caret_x <= box_bounds.right(),
            "table caret x={caret_x:?} outside {box_bounds:?}"
        );
    });
}

#[test]
fn reveal_request_cancellation_ai_mark_survival_and_hscroll_invalidation() {
    let lead: String = (1..=50).map(|i| format!("Spacer {i}.\n\n")).collect();
    let line = format!("start {} end", "word ".repeat(200));
    let note = format!("```rust\n{line}\n```\n\n{lead}far_needle\n");
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &note);
    let code = TextPath::top(0);
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.set_code_wrapped(&code, false);
            cx.notify();
        });
    });
    settle(vcx);
    // Manual hscroll invalidates drawn_layout_valid immediately.
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            assert!(e.drawn_layout_valid());
            e.table_hits.scroll_box_sideways(&code, px(40.0));
            assert!(!e.drawn_layout_valid(), "manual hscroll should invalidate drawn geometry");
            cx.notify();
        });
    });
    settle(vcx);
    // Wrap switch invalidates drawn_layout_valid immediately.
    vcx.update(|_, cx| {
        ed.update(cx, |e, _| {
            assert!(e.drawn_layout_valid());
            assert!(e.set_code_wrapped(&code, true));
            assert!(!e.drawn_layout_valid(), "wrap switch should invalidate drawn geometry");
        });
    });
    settle(vcx);

        // Closing, emptying, or invalid regex cancels queued find reveal without scrolling.
    for action in ["close", "empty", "invalid"] {
        let top_before = vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) });
                w.refresh();
                let before = e.list.logical_scroll_top();
                // With the places on screen out of date a request waits for a frame. The find bar
                // opens with the last query and asks for its match too.
                e.invalidate_drawn_layout();
                e.open_find(w, cx);
                e.find_input.update(cx, |inp, cx| inp.set_text("far_needle", cx));
                e.refresh_find(true, cx);
                e.scroll_to_current_match(w, cx);
                assert!(e.has_pending_reveal(), "{action}: expected queued find reveal");
                match action {
                    "close" => e.close_find(w, cx),
                    "empty" => {
                        e.find_input.update(cx, |inp, cx| inp.set_text("", cx));
                        e.on_find_event(crate::find::FindInputEvent::Changed, w, cx);
                    }
                    "invalid" => {
                        e.toggle_find_regex(w, cx);
                        e.find_input.update(cx, |inp, cx| inp.set_text("[unclosed", cx));
                        e.on_find_event(crate::find::FindInputEvent::Changed, w, cx);
                        assert!(e.find.as_ref().is_some_and(|f| f.invalid_regex), "expected invalid regex state");
                    }
                    _ => unreachable!(),
                }
                assert!(!e.has_pending_reveal(), "{action}: find reveal should be cancelled");
                before
            })
        });
        settle(vcx);
        vcx.update(|_, cx| {
            assert_eq!(ed.read(cx).list.logical_scroll_top(), top_before, "{action}: view should not jump");
        });
    }

    // refresh_find must not cancel a queued AI mark reveal, and it finishes in view.
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            // Opening the search goes to its current hit, so the mark is asked for after that.
            e.open_find(w, cx);
            e.invalidate_drawn_layout();
            let far = TextPath::top(51);
            e.ai_marks.spans.insert(far.clone(), vec![crate::aimarks::Span {
                id: "m-keep".into(),
                range: 0..10,
                taken: false,
            }]);
            e.reveal_ai_mark_by_id("m-keep".into(), far, 0..10, false, w, cx);
            assert!(e.has_pending_reveal());
            e.find_input.update(cx, |inp, cx| inp.set_text("Spacer", cx));
            e.refresh_find(true, cx);
            assert!(e.has_pending_reveal(), "refresh_find must keep pending AI mark reveal");
        });
    });
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let view = e.list.viewport_bounds();
        let shown = e.drawn_text(&TextPath::top(51)).expect("AI mark block drawn");
        let rect = shown.rects(&crate::find::HitSpan::Flat(0..10))[0];
        assert!(rect.bottom() > view.top() && rect.top() < view.bottom(), "AI mark {rect:?} outside {view:?}");
    });
}

#[test]
fn nested_footnote_defs_jump_back_and_forth_and_hide_in_read() {
    let lead: String = (1..=40).map(|i| format!("Spacer paragraph {i}.\n\n")).collect();
    let note = format!(
        "Intro [^q] and [^l1] and [^l2].\n\n{lead}> Quoted text.\n>\n> [^q]: quote_foot_body\n\n- List item.\n\n  [^l1]: list_one_body\n\n  [^l2]: list_two_body\n"
    );

    // Read mode: nested definitions are hidden where written and shown once in the list at the end.
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    let (q_path, l1_path, l2_path) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!(e.footnotes.entries.len(), 3);
        let q = e.footnotes.entry_by_num(1).unwrap().def_path.clone();
        let l1 = e.footnotes.entry_by_num(2).unwrap().def_path.clone();
        let l2 = e.footnotes.entry_by_num(3).unwrap().def_path.clone();
        assert!(!q.steps.is_empty());
        assert_eq!(l1.block, l2.block);
        assert_ne!(l1, l2);
        assert!(e.footnotes.is_def_path(&q));
        assert!(e.footnotes.is_def_path(&l1));
        assert!(e.footnotes.is_def_path(&l2));
        (q, l1, l2)
    });
    for n in [1, 2, 3] {
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading(&format!("fn{n}"), w, cx)));
        settle(vcx);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let view = e.list.viewport_bounds();
            let b = *e.footnote_bounds.borrow().get(&n).expect("footnote bounds recorded");
            assert!(b.is_contained_within(&view), "fn{n} bounds {b:?} outside {view:?}");
            for p in [&q_path, &l1_path, &l2_path] {
                assert!(
                    e.drawn_text(&Document::raw_html_path(p, 0)).is_none(),
                    "nested def {p:?} must stay hidden in Read mode"
                );
            }
        });
    }
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading("fnref3", w, cx)));
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!(e.list.logical_scroll_top().item_ix, 0, "backref must scroll back to block 0");
    });

    // Edit mode: jumping to #fn1, #fn2, #fn3 lands on each distinct definition pill.
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &note);
    for (n, target_path) in [(1usize, q_path), (2, l1_path), (3, l2_path)] {
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading(&format!("fn{n}"), w, cx)));
        settle(vcx);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let view = e.list.viewport_bounds();
            let drawn = e
                .drawn_text(&Document::raw_html_path(&target_path, 0))
                .unwrap_or_else(|| panic!("fn{n} pill at {target_path:?} not drawn in Edit mode"));
            assert!(drawn.bounds.is_contained_within(&view), "fn{n} pill {:?} outside {view:?}", drawn.bounds);
        });
    }
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading("fnref2", w, cx)));
    settle(vcx);
    vcx.update(|_, cx| {
        assert_eq!(ed.read(cx).caret.path, TextPath::top(0));
    });
}

#[test]
fn compact_details_summary_footnotes_match_index_in_window() {
    use marklore_core::edit::Step;
    use marklore_core::footnotes::RefPlace;

    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(
        &mut cx,
        Mode::Read,
        "<details><summary>S^[one]</summary>Body</details>\n\nAfter^[two]\n",
    );
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!(e.footnotes.entries.len(), 2);
        let raw_path = TextPath::top(0);
        let sum_path = TextPath { block: 0, steps: vec![Step::Quote(0), Step::Details(0)], cell: None };
        let texts = e.doc.raw_texts(&raw_path).expect("raw html texts");
        let slot = texts.slots.first().expect("summary slot");
        let (path, _) = slot.notes_in(&raw_path);
        assert_eq!(path.as_ref(), Some(&sum_path));
        assert_eq!(e.footnotes.ref_at(&RefPlace::Body(sum_path), "^[one]", 0).map(|r| r.num), Some(1));
        assert_eq!(e.footnotes.ref_at(&RefPlace::Body(TextPath::top(1)), "^[two]", 0).map(|r| r.num), Some(2));
    });
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading("fn1", w, cx)));
    settle(vcx);
    vcx.update(|_, cx| {
        assert!(ed.read(cx).footnote_bounds.borrow().contains_key(&1));
    });
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading("fnref1", w, cx)));
    settle(vcx);

    // When a compact summary contains an HTML tag, it stays plain text and does not shift body numbering.
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(
        &mut cx,
        Mode::Read,
        "<details><summary>S^[one]<sup>x</sup></summary>Body</details>\n\nAfter^[two]\n",
    );
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!(e.footnotes.entries.len(), 1);
        let raw_path = TextPath::top(0);
        let texts = e.doc.raw_texts(&raw_path).expect("raw html texts");
        let slot = texts.slots.first().expect("summary slot");
        assert!(slot.flat.text.contains("^[one]"), "expected plain summary text: {:?}", slot.flat.text);
        assert_eq!(e.footnotes.ref_at(&RefPlace::Body(TextPath::top(1)), "^[two]", 0).map(|r| r.num), Some(1));
    });
}

#[test]
fn footnote_definition_find_index_page_and_missing_footnote_end_cleanly() {
    let lead: String = (1..=40).map(|i| format!("Spacer paragraph {i}.\n\n")).collect();
    let note = format!("Intro.\n\nText[^1].\n\n{lead}[^1]: unique_foot_term\n");
    for mode in [Mode::Edit, Mode::Read] {
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open(&mut cx, mode, &note);
        search(vcx, &ed, "unique_foot_term", 1);
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_current_match(w, cx)));
        settle(vcx);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let view = e.list.viewport_bounds();
            if mode == Mode::Read {
                let b = *e.footnote_bounds.borrow().get(&1).expect("footnote bounds recorded");
                assert!(b.is_contained_within(&view), "footnote def {b:?} outside {view:?}");
            } else {
                let def_path = e.footnotes.entry_by_num(1).expect("footnote 1").def_path.clone();
                let path = Document::raw_html_path(&def_path, 0);
                let text = e.drawn_text(&path).expect("footnote def drawn text in Edit mode");
                assert!(text.bounds.is_contained_within(&view), "edit footnote def {:?} outside {view:?}", text.bounds);
            }
        });
    }

    // Index page ending with an IndexRun still renders footnotes at the end and scrolls to #fn1.
    let index_note = format!("# Index\n\nText[^1].\n\n[^1]: index_foot_body\n\n{lead}- [One](one.md)\n");
    let mut cx = TestAppContext::single();
    let page = PathBuf::from("Folder").join("_目录.md");
    let (ed, vcx) = open_file(&mut cx, &page, Mode::Read, &index_note, |e| {
        e.index_view = Some(crate::indexview::IndexViewState::new());
    });
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading("fn1", w, cx)));
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(e.is_index_view());
        let b = *e.footnote_bounds.borrow().get(&1).expect("index footnote bounds recorded");
        let view = e.list.viewport_bounds();
        assert!(b.is_contained_within(&view), "index footnote {b:?} outside {view:?}");
    });

    // Requesting a non-existent footnote ends cleanly without looping frames.
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.queue_reveal(
                crate::links::RevealRequest::new(
                    crate::links::RevealAsker::FootnoteLink { num: 99 },
                    e.doc_rev(),
                    crate::links::RevealTarget::FootnoteDef { num: 99, inner: None, align_top: true },
                    crate::find::MAX_REVEAL_TRIES,
                ),
                w,
                cx,
            );
        });
    });
    settle(vcx);
    vcx.update(|_, cx| assert!(!ed.read(cx).has_pending_reveal()));
}

#[test]
fn footnote_table_inline_footnote_gets_own_number_in_window() {
    crate::blockdraw::painted::take();
    crate::rawdraw::table::clear_cache();
    let note = concat!(
        "Body^[same] and ref[^a].\n\n",
        "[^a]: Footnote intro.\n\n",
        "    | Col |\n",
        "    | --- |\n",
        "    | Cell^[same] |\n",
    );
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, note);
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!(e.footnotes.entries.len(), 3);
        let body_links: Vec<&str> = e
            .painted
            .get(&TextPath::top(0))
            .expect("body paragraph painted")
            .1
            .links
            .iter()
            .map(|(_, m)| m.dest.as_str())
            .collect();
        assert_eq!(body_links, vec!["#fn1", "#fn2"]);
        let table_nums = crate::rawdraw::table::cached_footnote_numbers(Some(2));
        assert!(
            table_nums.iter().any(|(row, nums)| *row == 1 && nums == &[Some(3)]),
            "expected footnote 2 table row 1 to show fn 3: {table_nums:?}"
        );
        let painted = crate::blockdraw::painted::take();
        let cell = painted.values().find(|t| t.lay.flat.text.starts_with("Cell")).expect("the cell is painted");
        let cell_links: Vec<&str> = cell.lay.links.iter().map(|(_, m)| m.dest.as_str()).collect();
        assert_eq!(cell_links, vec!["#fn3"]);
    });
}

#[test]
fn plain_typing_spares_footnote_arc_and_pre_render_jump_syncs_footnotes() {
    use std::sync::Arc;

    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, "Plain paragraph.\n\nWith ref^[one].\n");
    let held = vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!(e.footnotes.entries.len(), 1);
        Arc::clone(&e.footnotes)
    });
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.caret = Caret { path: TextPath::top(0), at: 5 };
            gpui::EntityInputHandler::replace_text_in_range(e, None, "X", w, cx);
        });
    });
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(
            Arc::ptr_eq(&held, &e.footnotes),
            "plain paragraph typing must not clone or rebuild FootnoteIndex"
        );
    });

    // Mutate without rendering, then jump immediately to the newly added footnote.
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.apply_document_text("Plain paragraph.\n\nWith ref^[one] and^[two].\n".into(), false, cx);
            let status = e.status.clone();
            e.scroll_to_heading("fn2", w, cx);
            assert_eq!(e.footnotes_rev, e.doc_rev());
            assert_eq!(e.footnotes.entries.len(), 2);
            assert_eq!(e.status, status, "a jump that finds nothing says so in the status line");
        });
    });

    // Split-pane Edit mode with pending source edit commits before footnote lookup.
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, "Plain paragraph.\n\nWith ref^[one].\n");
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            *e.modes.source_text.borrow_mut() = "Plain paragraph.\n\nWith ref^[one] and^[two].\n".into();
            e.modes.mark_source_pending();
            let status = e.status.clone();
            e.scroll_to_heading("fn2", w, cx);
            assert!(!e.modes.source_pending());
            assert_eq!(e.footnotes_rev, e.doc_rev());
            assert_eq!(e.footnotes.entries.len(), 2);
            assert_eq!(e.status, status);
        });
    });
}

#[test]
fn compact_details_summary_named_footnote_shows_number_in_window() {
    let note = "<details><summary>S[^a]</summary>Body</details>\n\n[^a]: note\n";
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, note);
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!(e.footnotes.entries.len(), 1);
        let sum = e.painted.values().find(|t| t.1.flat.text.starts_with('S')).expect("summary painted");
        let links: Vec<&str> = sum.1.links.iter().map(|(_, m)| m.dest.as_str()).collect();
        assert_eq!(links, vec!["#fn1"]);
    });
}

#[test]
fn long_html_block_does_not_look_up_by_source_after_first_frame() {
    use crate::quoteedit::PointerTarget;
    use marklore_core::edit::raw_source_lookups;

    let note = format!(
        "<div>\n<details open><summary>Fold summary</summary>\n<p>Caret line here</p>\n</details>\n{}</div>\n",
        long_html("Shown"),
    );

    // Edit mode: redraws, pointer moves with hit checks, caret inside, and drag selection.
    let mut cx = TestAppContext::single();
    raw_source_lookups::take();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &note);
    vcx.update(|w, _| w.activate_window());
    settle(vcx);
    let first_frame = raw_source_lookups::take();
    assert!(first_frame > 0, "expected initial frame to read raw HTML block from source");

    let slot_path = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let texts = e.raw_texts_cached(&TextPath::top(0)).expect("raw HTML texts");
        let num = texts.in_order().find(|(_, t)| t.flat.text.contains("Caret line here")).expect("caret slot").0;
        Document::raw_html_path(&TextPath::top(0), num)
    });
    let pt_start = point_at(vcx, &ed, &slot_path, "Caret line here", false);
    let pt_mid = point_at(vcx, &ed, &slot_path, "line", false);
    let pt_end = point_at(vcx, &ed, &slot_path, "Caret line here", true);

    raw_source_lookups::take();
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.move_to(Caret { path: slot_path.clone(), at: 4 }, false, cx);
            cx.notify();
        });
    });
    settle(vcx);
    for pos in [pt_start, pt_mid, pt_end] {
        vcx.simulate_mouse_move(pos, None, Modifiers::default());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                assert!(
                    matches!(e.resolve_pointer_target(pos, false), Some(PointerTarget::Text(Caret { ref path, .. }, _)) if *path == slot_path),
                    "expected pointer hit in edit HTML slot",
                );
                assert!(
                    matches!(e.resolve_pointer_target(pos, true), Some(PointerTarget::Text(Caret { ref path, .. }, _)) if *path == slot_path),
                    "expected drag pointer hit in edit HTML slot",
                );
                assert_eq!(e.caret.path, slot_path, "caret must stay inside HTML slot");
                cx.notify();
            });
            w.refresh();
        });
        settle(vcx);
    }
    let (drag_from, drag_to) = (point_at(vcx, &ed, &slot_path, "line", false), point_at(vcx, &ed, &slot_path, "line", true));
    vcx.simulate_mouse_down(drag_from, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_move(drag_to, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_up(drag_to, MouseButton::Left, Modifiers::default());
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let (a, b) = e.sel().expect("drag selection inside edit HTML slot");
        assert_eq!((&a.path, &b.path), (&slot_path, &slot_path));
        assert_eq!(&e.flat_cached(&slot_path).unwrap().text[a.at..b.at], "line");
    });
    assert_eq!(raw_source_lookups::take(), 0, "edit frames/pointer/caret/drag must not look up raw HTML by source");

    // Read mode: redraws, pointer moves with hit checks, and drag selection.
    let mut cx = TestAppContext::single();
    raw_source_lookups::take();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    vcx.update(|w, _| w.activate_window());
    settle(vcx);
    assert!(raw_source_lookups::take() > 0, "expected initial read frame to read raw HTML block");

    let slot_path = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let texts = e.raw_texts_cached(&TextPath::top(0)).expect("raw HTML texts");
        let num = texts.in_order().find(|(_, t)| t.flat.text.contains("Caret line here")).expect("caret slot").0;
        Document::raw_html_path(&TextPath::top(0), num)
    });
    let pt_start = point_at(vcx, &ed, &slot_path, "Caret line here", false);
    let pt_mid = point_at(vcx, &ed, &slot_path, "line", false);
    let pt_end = point_at(vcx, &ed, &slot_path, "Caret line here", true);

    raw_source_lookups::take();
    for pos in [pt_start, pt_mid, pt_end] {
        vcx.simulate_mouse_move(pos, None, Modifiers::default());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                assert!(
                    matches!(e.resolve_pointer_target(pos, false), Some(PointerTarget::Text(Caret { ref path, .. }, _)) if *path == slot_path),
                    "expected pointer hit in read HTML slot",
                );
                assert!(
                    matches!(e.resolve_pointer_target(pos, true), Some(PointerTarget::Text(Caret { ref path, .. }, _)) if *path == slot_path),
                    "expected drag pointer hit in read HTML slot",
                );
                cx.notify();
            });
            w.refresh();
        });
        settle(vcx);
    }
    let (drag_from, drag_to) = (point_at(vcx, &ed, &slot_path, "line", false), point_at(vcx, &ed, &slot_path, "line", true));
    vcx.simulate_mouse_down(drag_from, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_move(drag_to, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_up(drag_to, MouseButton::Left, Modifiers::default());
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let (a, b) = e.sel().expect("drag selection inside read HTML slot");
        assert_eq!((&a.path, &b.path), (&slot_path, &slot_path));
        assert_eq!(&e.flat_cached(&slot_path).unwrap().text[a.at..b.at], "line");
    });
    assert_eq!(raw_source_lookups::take(), 0, "read frames/pointer/drag must not look up raw HTML by source");
}

#[test]
fn long_html_block_open_type_jump_and_picture_stay_cached() {
    use gpui::EntityInputHandler as _;
    use marklore_core::edit::{Step, raw_source_lookups};
    use marklore_core::imglayout::ImagePlace;

    // 1. Opening source and typing inside a top-level long HTML block.
    let top_note = format!("<div>\n<p>Open me</p>\n{}</div>\n", long_html("Shown"));
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &top_note);
    vcx.update(|w, _| w.activate_window());
    settle(vcx);
    raw_source_lookups::take();
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.open_raw_block(TextPath::top(0), w, cx);
            assert!(e.is_raw_block_open(&TextPath::top(0)));
            assert_eq!(e.caret.path, TextPath::top(0));
            cx.notify();
        });
    });
    settle(vcx);
    assert_eq!(raw_source_lookups::take(), 0, "opening raw HTML source must not look up by source");

    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.replace_text_in_range(None, "!", w, cx);
            assert!(e.flat_cached(&TextPath::top(0)).unwrap().text.ends_with('!'));
            cx.notify();
        });
    });
    settle(vcx);
    raw_source_lookups::take();
    vcx.update(|w, cx| {
        ed.update(cx, |_, cx| cx.notify());
        w.refresh();
    });
    settle(vcx);
    assert_eq!(raw_source_lookups::take(), 0, "redraw after typing in open raw block must not look up by source");

    // 2. Jumping to a nested anchor and to an unpainted caret inside a long HTML block,
    //    and selecting an HTML image line.
    let mut quoted = String::from("> <div>\n> <a id=\"inner-anchor\"></a>\n");
    for i in 1..=60 {
        quoted.push_str(&format!("> <p>Quoted {i}</p>\n"));
    }
    quoted.push_str("> </div>\n");
    let mut jump_note = format!("<p align=\"center\"><img src=\"pic.png\" width=\"200\"></p>\n\n{quoted}\n");
    for i in 0..40 {
        jump_note.push_str(&format!("Filler {i}.\n\n"));
    }
    let img_block = 0usize;
    let nested_raw = TextPath { block: 1, steps: vec![Step::Quote(0)], cell: None };

    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &jump_note);
    vcx.update(|w, _| w.activate_window());
    settle(vcx);

    // Frame 1 paints and warms block 0 (picture line) and block 1 (nested raw block);
    // scroll far away so nested_raw leaves `painted`.
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.clear_reading_pin();
            e.list.scroll_to(gpui::ListOffset { item_ix: 40, offset_in_item: px(0.0) });
            cx.notify();
        });
        w.refresh();
    });
    settle(vcx);

    raw_source_lookups::take();
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            assert!(e.painted.get(&nested_raw).is_none());
            e.scroll_to_heading("inner-anchor", w, cx);
        });
    });
    settle(vcx);
    vcx.update(|_, cx| {
        let top = ed.read(cx).list.logical_scroll_top().item_ix;
        assert!(top <= 2, "expected heading jump back to nested raw block, got item {top}");
    });
    assert_eq!(raw_source_lookups::take(), 0, "heading jump retry frames must not look up by source");

    // Scroll away again and jump caret to the unpainted nested raw block.
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.clear_reading_pin();
            e.list.scroll_to(gpui::ListOffset { item_ix: 40, offset_in_item: px(0.0) });
            cx.notify();
        });
        w.refresh();
    });
    settle(vcx);
    raw_source_lookups::take();
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.caret = Caret { path: nested_raw.clone(), at: 0 };
            e.apply_node_landing(nested_raw.clone(), cx);
            assert_eq!(e.node_selection(), Some(Some(&nested_raw)));
            cx.notify();
        });
    });
    settle(vcx);
    vcx.update(|_, cx| {
        let top = ed.read(cx).list.logical_scroll_top().item_ix;
        assert!(top <= 2, "expected the caret reveal to bring back the nested raw block, got item {top}");
    });
    assert_eq!(raw_source_lookups::take(), 0, "caret reveal retry frames must not look up by source");

    // Select the HTML image line without looking up by source.
    let img_place = ImagePlace { line: TextPath::top(img_block), index: 0 };
    raw_source_lookups::take();
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.select_image(img_place.clone(), cx);
            assert_eq!(e.current_image(), Some(&img_place));
            assert!(e.sel().is_some(), "expected image atom selection");
        });
    });
    assert_eq!(raw_source_lookups::take(), 0, "selecting HTML image line must not look up by source");
}

#[test]
fn stale_raw_html_slot_in_anchor_does_not_refuse_typing() {
    use gpui::EntityInputHandler as _;
    use marklore_core::edit::raw_source_lookups;

    let note = "Alpha\n\n<!-- note -->\n\n<p>One</p>\n";
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, note);
    vcx.update(|w, _| w.activate_window());
    settle(vcx);
    raw_source_lookups::take();
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.caret = Caret { path: TextPath::top(0), at: 5 };
            // Slot 0 of a comment-only HTML block does not exist.
            e.anchor = Some(Caret { path: Document::raw_html_path(&TextPath::top(1), 0), at: 0 });
            assert!(!e.touches_raw_html_slot());
            assert!(!e.caret_in_closed_block());
            // Out-of-range slot 5 of `<p>One</p>` does not exist.
            e.anchor = Some(Caret { path: Document::raw_html_path(&TextPath::top(2), 5), at: 0 });
            assert!(!e.touches_raw_html_slot());
            assert!(!e.caret_in_closed_block());
            // Slot 0 of a comment-only HTML block in `caret` also does not exist.
            e.anchor = None;
            e.caret = Caret { path: Document::raw_html_path(&TextPath::top(1), 0), at: 0 };
            assert!(!e.touches_raw_html_slot());
            assert!(!e.caret_in_closed_block());
            // A real existing slot IS rejected and refuses typing.
            e.caret = Caret { path: Document::raw_html_path(&TextPath::top(2), 0), at: 0 };
            assert!(e.touches_raw_html_slot());
            assert!(e.caret_in_closed_block());
            assert_eq!(raw_source_lookups::take(), 0, "slot checks after Frame 1 must not look up by source");
            e.replace_text_in_range(None, "X", w, cx);
            assert_eq!(e.flat_cached(&Document::raw_html_path(&TextPath::top(2), 0)).unwrap().text, "One");
            // Restoring caret to block 0 without anchor allows typing again.
            e.caret = Caret { path: TextPath::top(0), at: 5 };
            e.anchor = None;
            e.replace_text_in_range(None, "!", w, cx);
            assert_eq!(e.flat_cached(&TextPath::top(0)).unwrap().text, "Alpha!");
        });
    });
}

#[test]
fn long_html_block_with_many_rules_keeps_parent_cached() {
    use crate::quoteedit::PointerTarget;
    use marklore_core::edit::raw_source_lookups;

    let mut html = String::from("<div>\n<p>Head text</p>\n");
    for _ in 0..150 {
        html.push_str("<hr>\n");
    }
    html.push_str("</div>\n");

    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &html);
    vcx.update(|w, _| w.activate_window());
    settle(vcx);
    let head_path = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let texts = e.raw_texts_cached(&TextPath::top(0)).expect("raw HTML texts");
        let num = texts.in_order().find(|(_, t)| t.flat.text.contains("Head text")).expect("head slot").0;
        Document::raw_html_path(&TextPath::top(0), num)
    });
    let pt = point_at(vcx, &ed, &head_path, "Head text", false);

    raw_source_lookups::take();
    for _ in 0..3 {
        vcx.simulate_mouse_move(pt, None, Modifiers::default());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                assert!(
                    matches!(e.resolve_pointer_target(pt, false), Some(PointerTarget::Text(Caret { ref path, .. }, _)) if *path == head_path),
                    "expected hit on Head text",
                );
                cx.notify();
            });
            w.refresh();
        });
        settle(vcx);
    }
    assert_eq!(raw_source_lookups::take(), 0, "many child <hr> nodes must not evict parent cache");
}

#[test]
fn undo_and_redo_of_link_definition_restore_resolved_links() {
    use gpui::EntityInputHandler as _;

    let src = "See [link][ref].\n\n| Head |\n| --- |\n| [link][ref] |\n\n[ref]: https://old.example\n";
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, src);
    settle(vcx);
    let dest = |e: &Editor, p: &TextPath| {
        e.flat_cached(p).unwrap().link_ranges().into_iter().next().unwrap().1.dest
    };
    let para = TextPath::top(0);
    let cell = TextPath { cell: Some((1, 0)), ..TextPath::top(1) };
    let def = TextPath::top(2);

    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            assert_eq!(dest(e, &para), "https://old.example");
            assert_eq!(dest(e, &cell), "https://old.example");
            e.open_raw_block(def.clone(), w, cx);
            let len = e.flat_cached(&def).unwrap().text.len();
            e.move_to(Caret { path: def.clone(), at: 0 }, false, cx);
            e.move_to(Caret { path: def.clone(), at: len }, true, cx);
            e.replace_text_in_range(None, "[ref]: https://new.example", w, cx);
            assert_eq!(e.doc.ref_defs().get("ref").map(|(d, _)| d), Some("https://new.example"));
            assert_eq!(dest(e, &para), "https://new.example");
            assert_eq!(dest(e, &cell), "https://new.example");

            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.save(), src);
            assert_eq!(e.doc.ref_defs().get("ref").map(|(d, _)| d), Some("https://old.example"));
            assert_eq!(dest(e, &para), "https://old.example");
            assert_eq!(dest(e, &cell), "https://old.example");

            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.ref_defs().get("ref").map(|(d, _)| d), Some("https://new.example"));
            assert_eq!(dest(e, &para), "https://new.example");
            assert_eq!(dest(e, &cell), "https://new.example");
        });
    });
}

#[test]
fn raw_block_rule_table_matches_cached_editor_queries() {
    use marklore_core::edit::{Step, raw_source_lookups};
    use marklore_core::{Block, Entry};

    let parse_bool = |s: &str, case: &str| match s {
        "true" => true,
        "false" => false,
        other => panic!("{case}: invalid bool {other:?}"),
    };
    let parse_kind = |s: &str, case: &str| match s {
        "html" => RawKind::Html,
        "other" => RawKind::Other,
        "rule" => RawKind::Rule,
        other => panic!("{case}: invalid kind {other:?}"),
    };
    let written = |text: &str| {
        [("␊", "\n"), ("␍", "\r"), ("␉", "\t"), ("<BOM>", "\u{feff}")]
            .iter()
            .fold(text.to_string(), |t, (sign, c)| t.replace(sign, c))
    };

    let table = include_str!("../../../marklore-core/tests/fixtures/rules/raw-blocks.tsv");
    for line in table.lines().skip(1) {
        let row: Vec<&str> = line.split('\t').collect();
        let [
            case,
            kind_s,
            nested_s,
            source_s,
            image_line_s,
            atom_s,
            block_s,
            local_s,
            has_slots_s,
            slot_idx_s,
            slot_exists_s,
            slot_text_s,
            cell_s,
            folded_s,
            reads_s,
            what,
        ] = row[..]
        else {
            panic!("{row:?}");
        };
        let kind = parse_kind(kind_s, case);
        let nested = parse_bool(nested_s, case);
        let source = written(source_s);
        let want_image = parse_bool(image_line_s, case);
        let want_atom = parse_bool(atom_s, case);
        let want_block = parse_bool(block_s, case);
        let want_local = parse_bool(local_s, case);
        let want_has_slots = parse_bool(has_slots_s, case);
        let slot_idx: usize = slot_idx_s.parse().unwrap();
        let want_slot_exists = parse_bool(slot_exists_s, case);
        let want_slot_text = written(slot_text_s);
        let want_folded = parse_bool(folded_s, case);
        let want_reads: usize = reads_s.parse().unwrap();

        let p = if nested {
            TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None }
        } else {
            TextPath::top(0)
        };
        let sp = Document::raw_html_path(&p, slot_idx);
        let want_cell = if cell_s == "none" {
            None
        } else {
            let (r, c) = cell_s.split_once(',').unwrap();
            Some(TextPath { cell: Some((r.parse().unwrap(), c.parse().unwrap())), ..p.clone() })
        };

        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_file(&mut cx, Path::new("Rule.md"), Mode::Edit, "", |e| {
            let raw = Block::raw(source.clone(), kind);
            let top = if nested { Block::Quote(vec![raw]) } else { raw };
            e.doc.mutate(|d| d.blocks = vec![Entry::new(top, None)]);
            e.bump_rev();
        });
        vcx.update(|_, cx| {
            // Drawing has read this version already: a new one is not read yet.
            ed.update(cx, |e, _| e.bump_rev());
            let e = ed.read(cx);
            // Warm the per-version cache once.
            raw_source_lookups::take();
            let _ = e.is_html_image_line_cached(&p);
            let _ = e.raw_texts_cached(&p);
            let _ = e.is_raw_block_open(&p);
            let _ = e.raw_block_open();
            let warmed = raw_source_lookups::take();
            if want_reads == 0 {
                assert_eq!(warmed, 0, "{case} ({what}): rule must not read source");
            } else {
                assert!(warmed > 0, "{case} ({what}): expected warming to read source");
            }

            assert_eq!(e.is_html_image_line_cached(&p), want_image, "{case} ({what})");
            assert_eq!(e.is_raw_html_atom_cached(&p), want_atom, "{case} ({what})");
            assert_eq!(e.is_raw_html_block_cached(&p), want_block, "{case} ({what})");
            assert_eq!(e.is_local_raw_block_cached(&p), want_local, "{case} ({what})");
            assert_eq!(e.raw_html_slots_cached(&p).is_some(), want_atom, "{case} ({what})");
            assert_eq!(e.raw_html_has_text_slots_cached(&p), want_has_slots, "{case} ({what})");
            assert_eq!(e.raw_html_slot_cached(&sp).is_some(), want_slot_exists, "{case} ({what})");
            assert_eq!(e.raw_html_slot_info_cached(&sp).is_some(), want_slot_exists, "{case} ({what})");
            assert_eq!(e.cell_path_cached(&sp), want_cell, "{case} ({what})");
            assert_eq!(e.is_folded_away_cached(&sp), want_folded, "{case} ({what})");
            assert!(!e.is_raw_block_open(&p), "{case} ({what})");
            assert_eq!(e.raw_block_open(), None, "{case} ({what})");
            if want_slot_exists && !want_slot_text.is_empty() {
                assert_eq!(
                    e.raw_html_slot_info_cached(&sp).map(|(_, _, info)| info.flat.text.clone()),
                    Some(want_slot_text.clone()),
                    "{case} ({what})",
                );
                assert_eq!(e.flat_cached(&sp).map(|f| f.text), Some(want_slot_text.clone()), "{case} ({what})");
            }
            assert_eq!(
                raw_source_lookups::take(),
                0,
                "{case} ({what}): cached editor queries must not look up by source",
            );

            // Agree with uncached Document methods.
            assert_eq!(e.is_html_image_line_cached(&p), e.doc.is_html_image_line(&p), "{case}");
            assert_eq!(e.is_raw_html_atom_cached(&p), e.doc.is_raw_html_atom(&p), "{case}");
            assert_eq!(e.is_raw_html_block_cached(&p), e.doc.is_raw_html_block(&p), "{case}");
            assert_eq!(e.is_local_raw_block_cached(&p), e.doc.is_local_raw_block(&p), "{case}");
            assert_eq!(e.raw_html_has_text_slots_cached(&p), e.doc.raw_html_has_text_slots(&p), "{case}");
            assert_eq!(e.raw_html_slot_cached(&sp).is_some(), e.doc.raw_html_slot(&sp).is_some(), "{case}");
            assert_eq!(e.cell_path_cached(&sp), e.doc.cell_path(&sp), "{case}");
            assert_eq!(e.is_folded_away_cached(&sp), e.doc.is_folded_away(&sp), "{case}");
            assert_eq!(e.flat_cached(&sp).map(|f| f.text), e.doc.flat(&sp).map(|f| f.text), "{case}");
        });
    }
}

/// The versioned raw-block cache follows `RawVersion` (document revision,
/// inner revision, emphasis setting, and link definitions), never string address.
#[test]
fn raw_texts_cache_follows_raw_version_on_edit() {
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, "<div>Before</div>\n");
    settle(vcx);
    vcx.update(|_, cx| {
        ed.update(cx, |e, _| {
            let at = TextPath::top(0);
            let first = |e: &Editor| e.raw_texts_cached(&at).and_then(|t| t.slots.first().map(|s| s.flat.text.clone()));
            assert_eq!(first(e).as_deref(), Some("Before"));
            let v_before = e.raw_version();
            e.doc.mutate(|d| d.blocks[0] = marklore_core::Entry::new(marklore_core::Block::raw("<div>Behind</div>".to_string(), RawKind::Html), None));
            e.bump_rev();
            assert_ne!(e.raw_version(), v_before);
            assert_eq!(first(e).as_deref(), Some("Behind"));
        });
    });
}

#[test]
fn caret_glide_yields_to_manual_wheel_and_stays_put() {
    let text: String = (0..80).map(|i| format!("Line {i} of text.\n\n")).collect();
    let mut cx = TestAppContext::single();
    cx.update(|cx| cx.set_reduce_motion(false));
    let (ed, vcx) = cx.add_window_view(|_, cx| {
        Editor::from_text("caret-wheel.md".into(), text, None, test_style(), "test", 18, PathBuf::new(), cx)
    });
    vcx.simulate_resize(size(px(1000.0), px(400.0)));
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
    settle(vcx);
    let come_to_rest = |vcx: &mut VisualTestContext| {
        for _ in 0..120 {
            vcx.executor().advance_clock(crate::motion::refresh_period());
            let ran = vcx.update(|w, cx| w.simulate_next_frame(cx));
            vcx.run_until_parked();
            if ran == 0 && !vcx.update(|_, cx| ed.read(cx).smooth_scroll.is_animating()) {
                return;
            }
        }
        panic!("the page never comes to rest");
    };
    // Away from the top of the note, so the wheel has room to turn back.
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| e.move_to(Caret { path: TextPath::top(40), at: 0 }, false, cx));
    });
    come_to_rest(vcx);
    // Step the caret down until it leaves the view and the page follows it.
    let row = (41..80)
        .find(|&b| {
            vcx.update(|_, cx| {
                ed.update(cx, |e, cx| e.move_to(Caret { path: TextPath::top(b), at: 0 }, false, cx));
            });
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.draw(cx).clear(cx);
            });
            vcx.update(|_, cx| ed.read(cx).smooth_scroll.following_caret())
        })
        .expect("the page follows the caret");
    // A row in the middle of the view, which stays drawn while the page moves.
    let row_top = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let ix = e.block_to_list_item(row - 4).expect("a row");
            f32::from(e.list.bounds_for_item(ix).expect("the row is drawn").top())
        })
    };
    let before = row_top(vcx);
    let view = vcx.update(|_, cx| ed.read(cx).list.viewport_bounds());
    let turned = gpui::ScrollDelta::Lines(point(0.0, 3.0));
    let (way, _) = crate::smooth_scroll::wheel_dy(turned, view.size).expect("the wheel turns");
    // Turn the wheel upward in the middle of the caret follow.
    vcx.update(|w, cx| {
        w.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: view.center(),
                delta: turned,
                modifiers: Modifiers::default(),
                touch_phase: gpui::TouchPhase::Moved,
                source: Default::default(),
            }),
            cx,
        );
    });
    come_to_rest(vcx);
    // The way the wheel asked for, from where the page was: nothing of the
    // glide it cut short, and no way back to the caret.
    let after = row_top(vcx);
    assert!((after - before + way).abs() <= 2.0, "row at {before}, then {after}; the wheel asked for {way}");
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(!e.has_pending_reveal());
        assert!(!e.smooth_scroll.is_animating());
    });
}

#[test]
fn typing_carries_on_the_glide_that_follows_the_caret() {
    use gpui::EntityInputHandler as _;
    let text: String = (0..80).map(|i| format!("Line {i} of text.\n\n")).collect();
    let mut cx = TestAppContext::single();
    cx.update(|cx| cx.set_reduce_motion(false));
    let (ed, vcx) = cx.add_window_view(|_, cx| {
        Editor::from_text("caret-typing.md".into(), text, None, test_style(), "test", 18, PathBuf::new(), cx)
    });
    vcx.simulate_resize(size(px(1000.0), px(400.0)));
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
    settle(vcx);
    // Step the caret down until it leaves the view and the page follows it.
    let row = (4..40)
        .find(|&b| {
            vcx.update(|_, cx| {
                ed.update(cx, |e, cx| e.move_to(Caret { path: TextPath::top(b), at: 0 }, false, cx));
            });
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.draw(cx).clear(cx);
            });
            vcx.update(|_, cx| ed.read(cx).smooth_scroll.following_caret())
        })
        .expect("the page follows the caret");
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.replace_text_in_range(None, "x", w, cx);
            assert!(e.smooth_scroll.following_caret(), "typing leaves the glide going");
        });
    });
    for _ in 0..120 {
        vcx.executor().advance_clock(crate::motion::refresh_period());
        let ran = vcx.update(|w, cx| w.simulate_next_frame(cx));
        vcx.run_until_parked();
        if ran == 0 && !vcx.update(|_, cx| ed.read(cx).smooth_scroll.is_animating()) {
            break;
        }
    }
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(!e.has_pending_reveal() && !e.smooth_scroll.is_animating());
        assert!(e.doc.flat(&TextPath::top(row)).is_some_and(|f| f.text.starts_with('x')));
        let view = e.list.viewport_bounds();
        let ix = e.block_to_list_item(row).expect("a row");
        let shown = e.list.bounds_for_item(ix).expect("the typed line is drawn");
        assert!(shown.top() >= view.top() && shown.bottom() <= view.bottom(), "{shown:?} in {view:?}");
    });
}

#[test]
fn slow_find_then_ai_mark_updates_hits_without_stealing_scroll() {
    let lead: String = (1..=60).map(|i| format!("Filler {i}.\n\n")).collect();
    let note = format!("Top.\n\n{lead}slow_needle here.\n\nMid.\n\n{lead}mark_target words.\n");
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    settle(vcx);
    let mark_block = vcx.update(|_, cx| {
        let e = ed.read(cx);
        (0..e.doc.blocks.len())
            .find(|&b| e.doc.flat(&TextPath::top(b)).is_some_and(|f| f.text.contains("mark_target")))
            .expect("mark block")
    });
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.open_find(w, cx);
            e.find_input.update(cx, |inp, cx| inp.set_text("slow_needle", cx));
            e.on_find_event(crate::find::FindInputEvent::Changed, w, cx);
            let mark_path = TextPath::top(mark_block);
            e.ai_marks.spans.insert(mark_path.clone(), vec![crate::aimarks::Span {
                id: "m-slow".into(),
                range: 0..11,
                taken: false,
            }]);
            e.reveal_ai_mark_by_id("m-slow".into(), mark_path, 0..11, false, w, cx);
        });
    });
    vcx.executor().advance_clock(std::time::Duration::from_millis(500));
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!(e.find.as_ref().map(|f| f.matches.len()), Some(1), "late find must still update hits");
        let view = e.list.viewport_bounds();
        let shown = e.drawn_text(&TextPath::top(mark_block)).expect("AI mark drawn");
        let rect = shown.rects(&crate::find::HitSpan::Flat(0..11))[0];
        assert!(rect.bottom() > view.top() && rect.top() < view.bottom(), "AI mark {rect:?} must stay in view {view:?}");
    });
}

#[test]
fn outline_click_then_immediate_back_stays_at_origin() {
    let lead: String = (1..=80).map(|i| format!("Body {i}.\n\n")).collect();
    let note = format!("# Start\n\n{lead}## Far\n\nEnd.\n");
    let mut cx = TestAppContext::single();
    cx.update(|cx| cx.set_reduce_motion(false));
    let (ed, vcx) = cx.add_window_view(|_, cx| {
        Editor::from_text("outline-back.md".into(), note, None, test_style(), "test", 18, PathBuf::new(), cx)
    });
    vcx.simulate_resize(size(px(1000.0), px(500.0)));
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Read, w, cx)));
    settle(vcx);
    let (origin, far_path) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let far = e.outline_items.iter().find(|i| i.label == "Far").expect("Far heading").path.clone();
        (e.nav_anchor(None), far)
    });
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.scroll_to_outline_path(&far_path, w, cx);
            e.restore_nav_anchor(&origin, w, cx);
        });
    });
    for _ in 0..40 {
        vcx.executor().advance_clock(crate::motion::refresh_period());
        let ran = vcx.update(|w, cx| w.simulate_next_frame(cx));
        vcx.run_until_parked();
        if ran == 0 && !vcx.update(|_, cx| ed.read(cx).smooth_scroll.is_animating()) {
            break;
        }
    }
    vcx.update(|_, cx| {
        assert_eq!(ed.read(cx).list.logical_scroll_top().item_ix, 0, "Back must cancel outline jump");
    });
}

#[test]
fn sort_table_and_fold_details_invalidate_layout_before_find() {
    let lead: String = (1..=30).map(|i| format!("Row filler {i}.\n\n")).collect();
    let note = format!(
        "| K | V |\n| --- | --- |\n| b | beta_hit |\n| a | alpha_hit |\n\n<details open>\n<summary>Fold</summary>\n\n{}\n</details>\n\n{lead}after_fold_hit\n",
        "Inside line.\n\n".repeat(20)
    );
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, &note);
    settle(vcx);
    // Table sort invalidates drawn layout immediately.
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            assert!(e.drawn_layout_valid());
            e.sort_table(&TextPath::top(0), 0, cx);
            assert!(!e.drawn_layout_valid(), "sort_table must invalidate drawn layout");
            e.open_find(w, cx);
            e.find_input.update(cx, |inp, cx| inp.set_text("alpha_hit", cx));
            e.refresh_find(true, cx);
            e.scroll_to_current_match(w, cx);
        });
    });
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(e.drawn_layout_valid());
        let f = e.find.as_ref().unwrap();
        let req = crate::links::RevealRequest::new(
            crate::links::RevealAsker::Find { scan_gen: f.scan_gen, match_index: f.current.unwrap() },
            e.doc_rev(),
            e.resolve_find_match_target(&f.matches[f.current.unwrap()]).unwrap(),
            1,
        );
        let rect = e.drawn_rects(&req).expect("sorted hit drawn")[0];
        let view = e.list.viewport_bounds();
        assert!(rect.bottom() > view.top() && rect.top() < view.bottom());
    });
    // Details fold invalidates drawn layout immediately, then find jumps to new place.
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            assert!(e.drawn_layout_valid());
            e.toggle_fold(&TextPath::top(1), cx);
            assert!(!e.drawn_layout_valid(), "toggle_fold must invalidate drawn layout");
            e.find_input.update(cx, |inp, cx| inp.set_text("after_fold_hit", cx));
            e.refresh_find(true, cx);
            e.scroll_to_current_match(w, cx);
        });
    });
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let view = e.list.viewport_bounds();
        let block = (0..e.doc.blocks.len())
            .find(|&b| e.doc.flat(&TextPath::top(b)).is_some_and(|f| f.text.contains("after_fold_hit")))
            .expect("after fold block");
        let drawn = e.drawn_text(&TextPath::top(block)).expect("after_fold_hit drawn");
        assert!(drawn.bounds.bottom() > view.top() && drawn.bounds.top() < view.bottom());
    });
}

#[test]
fn long_footnote_find_next_prev_hits_tail_and_link_goes_to_top() {
    let mut fn_body = String::from("[^long]: head_hit paragraph.\n");
    for i in 0..80 {
        fn_body.push_str(&format!("\n    Middle footnote line {i} filling more than one viewport height.\n"));
    }
    fn_body.push_str("\n    Tail footnote tail_first_hit.\n\n    Final footnote tail_second_hit.\n");
    let note = format!("Ref[^long].\n\n{fn_body}");
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    settle(vcx);
    // Find head_hit, tail_first_hit, tail_second_hit via shared substring "_hit".
    search(vcx, &ed, "_hit", 3);
    let mut rect_ys = Vec::new();
    for step in 0..3 {
        if step > 0 {
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.step_find(true, w, cx)));
        } else {
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_current_match(w, cx)));
        }
        settle(vcx);
        let y = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let f = e.find.as_ref().unwrap();
            let req = crate::links::RevealRequest::new(
                crate::links::RevealAsker::Find { scan_gen: f.scan_gen, match_index: f.current.unwrap() },
                e.doc_rev(),
                e.resolve_find_match_target(&f.matches[f.current.unwrap()]).unwrap(),
                1,
            );
            let rect = e.drawn_rects(&req).expect("footnote inner hit rect")[0];
            let view = e.list.viewport_bounds();
            assert!(rect.bottom() > view.top() && rect.top() < view.bottom(), "hit {step} rect {rect:?} outside {view:?}");
            f32::from(rect.top())
        });
        rect_ys.push(y);
    }
    assert!(rect_ys[0] != rect_ys[2] || vcx.update(|_, cx| ed.read(cx).list.logical_scroll_top().offset_in_item > px(0.0)));
    // Prev returns to tail_first_hit inside the footnote.
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.step_find(false, w, cx)));
    settle(vcx);
    vcx.update(|_, cx| {
        assert_eq!(ed.read(cx).find.as_ref().and_then(|f| f.current), Some(1));
    });
    // Clicking the footnote link still aligns the top of the footnote.
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading("fn1", w, cx)));
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let view = e.list.viewport_bounds();
        let b = *e.footnote_bounds.borrow().get(&1).expect("footnote bounds");
        assert!((f32::from(b.top() - view.top()) - 32.0).abs() < 40.0, "fn1 top={:?} view={:?}", b.top(), view.top());
    });
}

#[test]
fn index_page_footnote_backref_maps_doc_block_to_list_item() {
    let lead: String = (1..=40).map(|i| format!("Spacer {i}.\n\n")).collect();
    let index_note = format!(
        "# Index\n\n- [Alpha](alpha.md)\n- [Beta](beta.md)\n- [Gamma](gamma.md)\n\nProse with ref[^1].\n\n[^1]: index_backref_body\n\n{lead}"
    );
    let mut cx = TestAppContext::single();
    let page = PathBuf::from("Folder").join("_目录.md");
    let (ed, vcx) = open_file(&mut cx, &page, Mode::Read, &index_note, |e| {
        e.index_view = Some(crate::indexview::IndexViewState::new());
    });
    settle(vcx);
    let (ref_block, ref_item) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let rb = e.footnotes.ref_target_by_anchor("fnref1").expect("fnref1").block;
        let ri = e.block_to_list_item(rb).expect("ref list item");
        assert_ne!(ri, rb, "unfolded index lines above must shift list item != doc block");
        (rb, ri)
    });
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading("fn1", w, cx)));
    settle(vcx);
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_heading("fnref1", w, cx)));
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let view = e.list.viewport_bounds();
        let b = e.list.bounds_for_item(ref_item).expect("ref item drawn");
        assert!(b.bottom() > view.top() && b.top() < view.bottom(), "ref block {ref_block} item {ref_item} not in view");
    });
}

#[test]
fn find_in_read_footnote_leaves_source_section_folded() {
    let lead: String = (1..=30).map(|i| format!("Top filler {i}.\n\n")).collect();
    let note = format!("Intro[^1].\n\n# HiddenDef\n\n[^1]: folded_section_foot_needle\n\n{lead}");
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    settle(vcx);
    let (sec_key, def_block) = vcx.update(|_, cx| {
        ed.update(cx, |e, _| {
            let head = (0..e.doc.blocks.len())
                .find(|&b| matches!(&e.doc.blocks[b].block, marklore_core::Block::Heading { .. }))
                .expect("heading");
            let def = (0..e.doc.blocks.len())
                .find(|&b| matches!(&e.doc.blocks[b].block, marklore_core::Block::Raw { source, .. } if source.contains("folded_section_foot_needle")))
                .expect("def block");
            let key = e.sections().list.iter().find(|s| s.head == head).expect("section").key.clone();
            (key, def)
        })
    });
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            assert!(e.fold_section_level(crate::sectionfold::Level::Collapse, cx));
        });
    });
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(e.modes.folds.folded.contains(&sec_key), "section should be folded before find");
        assert!(e.folded_away(def_block), "def block should be hidden before find");
    });
    search(vcx, &ed, "folded_section_foot_needle", 1);
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.scroll_to_current_match(w, cx)));
    settle(vcx);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(e.modes.folds.folded.contains(&sec_key), "source section must stay folded in Read mode");
        assert!(e.folded_away(def_block), "def block must stay folded in Read mode");
        let b = *e.footnote_bounds.borrow().get(&1).expect("footnote rendered at end");
        let view = e.list.viewport_bounds();
        assert!(b.bottom() > view.top() && b.top() < view.bottom());
    });
}

#[test]
fn undrawn_reveal_target_stops_after_max_tries() {
    let note = format!("$$x^2$$\n\n{}", "Filler.\n\n".repeat(40));
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    settle(vcx);
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.queue_reveal(
                crate::links::RevealRequest::new(
                    crate::links::RevealAsker::HeadingLink,
                    e.doc_rev(),
                    crate::links::RevealTarget::TextRange {
                        path: TextPath::top(0),
                        spans: Vec::new(),
                        index_slot: None,
                        block_fallback: false,
                        align_top: false,
                    },
                    3,
                ),
                w,
                cx,
            );
        });
    });
    for _ in 0..10 {
        vcx.update(|w, cx| {
            w.simulate_next_frame(cx);
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
    }
    vcx.update(|_, cx| {
        assert!(!ed.read(cx).has_pending_reveal(), "target never drawn must stop after max tries");
    });
}

#[test]
fn stale_selection_endpoints_never_touch_neighbours_or_swallow_input() {
    use gpui::EntityInputHandler as _;
    use marklore_core::edit::Step;
    use marklore_core::imginsert::ImportedImage;
    use marklore_core::rules::FormatMark;
    use crate::editor::{Backspace, Cut, Delete, Enter};

    fn parse_end(spec: &str) -> Option<Caret> {
        if spec == "-" {
            return None;
        }
        let parts: Vec<&str> = spec.split(':').collect();
        let num = |i: usize| parts[i].parse::<usize>().unwrap();
        Some(match parts[0] {
            "top" => Caret { path: TextPath::top(num(1)), at: num(2) },
            "raw" => Caret { path: Document::raw_html_path(&TextPath::top(num(1)), num(2)), at: num(3) },
            "cell" => Caret {
                path: TextPath { cell: Some((num(2), num(3))), ..TextPath::top(num(1)) },
                at: num(4),
            },
            "list" => Caret {
                path: TextPath { block: num(1), steps: vec![Step::List(num(2), num(3))], cell: None },
                at: num(4),
            },
            other => panic!("unknown endpoint spec: {other}"),
        })
    }

    let table = include_str!("../../../marklore-core/tests/fixtures/rules/stale-selection.tsv");
    let mut ran = 0usize;
    for line in table.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 6, "bad row: {line:?}");
        let case = cols[0];
        let before = cols[1].replace("\\n", "\n");
        let anchor = parse_end(cols[2]);
        let caret = parse_end(cols[3]).expect("caret");
        let action = cols[4];
        let want_after = cols[5].replace("\\n", "\n");

        let mut cx = TestAppContext::single();
        let (ed, vcx) = open(&mut cx, Mode::Edit, &before);
        settle(vcx);
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                w.focus(&e.focus, cx);
                e.anchor = anchor;
                e.caret = caret;
                if let Some(arg) = action.strip_prefix("type:") {
                    e.replace_text_in_range(None, arg, w, cx);
                } else if let Some(arg) = action.strip_prefix("ime:") {
                    e.replace_and_mark_text_in_range(None, arg, None, w, cx);
                    e.unmark_text(w, cx);
                } else if action == "backspace" {
                    e.backspace(&Backspace, w, cx);
                } else if action == "delete" {
                    e.delete(&Delete, w, cx);
                } else if action == "enter" {
                    e.enter(&Enter, w, cx);
                } else if let Some(arg) = action.strip_prefix("paste:") {
                    e.paste_html_or_text(None, Some(arg), cx);
                } else if action == "cut" {
                    e.cut(&Cut, w, cx);
                } else if let Some(url) = action.strip_prefix("drop:") {
                    let imgs = [ImportedImage { url: url.to_string(), label: "pic".to_string() }];
                    e.commit_inserted_images_at(&imgs, None, cx);
                } else if let Some(arg) = action.strip_prefix("bold:") {
                    e.toggle_format(FormatMark::Strong, cx);
                    e.replace_text_in_range(None, arg, w, cx);
                } else if let Some(lvl) = action.strip_prefix("heading:") {
                    e.set_toolbar_heading(lvl.parse::<u8>().unwrap(), w, cx);
                } else {
                    panic!("unknown action {action:?} in {case}");
                }
                assert_eq!(e.doc.save(), want_after, "{case}: after");
                if want_after != before {
                    e.undo(&Undo, w, cx);
                    assert_eq!(e.doc.save(), before, "{case}: undo");
                }
            });
        });
        ran += 1;
    }
    assert_eq!(ran, 12);
}

/// A dialog that opens during a composition does not leave it open: what is typed afterwards goes after its text.
#[test]
fn a_composition_ends_under_a_dialog_and_later_typing_keeps_its_text() {
    use gpui::EntityInputHandler as _;
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, "Hello\n");
    settle(vcx);
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            w.focus(&e.focus, cx);
            e.move_to(Caret { path: TextPath::top(0), at: 5 }, false, cx);
            e.replace_and_mark_text_in_range(None, "中", None, w, cx);
            e.sync_shell_modal(true, cx);
            e.unmark_text(w, cx);
            assert!(e.marked.is_none());
            e.sync_shell_modal(false, cx);
            e.replace_text_in_range(None, "x", w, cx);
            assert_eq!(e.doc.save(), "Hello中x\n");
        });
    });
}

/// "Insert link" of the preview card says whether it put the link in.
#[test]
fn a_link_from_the_preview_card_reports_what_it_did() {
    use gpui::EntityInputHandler as _;
    let mut cfg = crate::settings::current();
    cfg.reading_format = true;
    crate::settings::set(cfg);
    for mode in [Mode::Edit, Mode::Read] {
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open(&mut cx, mode, "Hello\n");
        settle(vcx);
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                w.focus(&e.focus, cx);
                e.caret = Caret { path: TextPath::top(0), at: 5 };
                assert!(e.insert_link_at_caret("a", "https://a.example", cx));
                assert_eq!(e.doc.save(), "Hello[a](https://a.example)\n");
                if e.editable {
                    e.replace_and_mark_text_in_range(None, "中", None, w, cx);
                    let before = e.doc.save();
                    assert!(!e.insert_link_at_caret("b", "https://b.example", cx));
                    assert_eq!(e.doc.save(), before);
                }
            });
        });
    }
}

/// A snapshot in the middle of an edit leaves the count of blocks from before the edit.
#[test]
fn a_snapshot_inside_an_edit_keeps_the_count_of_blocks_from_before_it() {
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, "One\n\nTwo\n\nThree\n");
    settle(vcx);
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            e.doc.mutate(|d| d.blocks.remove(1));
            let _ = e.snapshot();
            assert_eq!(e.undo.shadow_len(), 3);
            e.edited_span(1, 2, cx);
            assert_eq!(e.undo.shadow_len(), 2);
        });
    });
}

#[test]
fn first_doc_change_invalidates_cached_reads_and_preserves_space_on_math_cancel() {
    use gpui::EntityInputHandler as _;

    // 1. Typing Space after `$$` and cancelling the quick formula popover keeps `"$$ "`.
    for (initial, sel) in [("$$\n", None), ("$$x\n", Some((2usize, 3usize)))] {
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open(&mut cx, Mode::Edit, initial);
        settle(vcx);
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                w.focus(&e.focus, cx);
                let p = TextPath::top(0);
                if let Some((a, b)) = sel {
                    e.move_to(Caret { path: p.clone(), at: a }, false, cx);
                    e.move_to(Caret { path: p.clone(), at: b }, true, cx);
                } else {
                    e.move_to(Caret { path: p.clone(), at: 2 }, false, cx);
                }
                e.replace_text_in_range(None, " ", w, cx);
                assert!(e.math_pop.is_some(), "quick formula popover expected for {initial:?}");
                assert!(e.finish_math_pop(false, cx));
                assert_eq!(e.doc.flat(&TextPath::top(0)).map(|f| f.text), Some("$$ ".to_string()), "{initial:?}");
                // Text, not the start of a formula block: written escaped.
                assert_eq!(e.doc.save(), "\\$\\$ \n", "{initial:?}");
            });
        });
    }

    // 2. The very first mutation invalidates flat_cached, raw_texts_cached, and snapshot shadow before bump_rev.
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, "Hello\n\n<div>Before</div>\n");
    settle(vcx);
    vcx.update(|_, cx| {
        ed.update(cx, |e, _| {
            let p0 = TextPath::top(0);
            let p1 = TextPath::top(1);
            assert_eq!(e.flat_cached(&p0).map(|f| f.text), Some("Hello".to_string()));
            assert_eq!(
                e.raw_texts_cached(&p1).and_then(|t| t.slots.first().map(|s| s.flat.text.clone())),
                Some("Before".to_string()),
            );
            let snap0 = e.snapshot();
            assert_eq!(e.undo.snapshot_text(&snap0, &e.doc), "Hello\n\n<div>Before</div>\n");

            e.doc.mutate(|d| {
                d.insert_text(&Caret { path: p0.clone(), at: 5 }, "!");
                d.blocks[1] = marklore_core::Entry::new(
                    marklore_core::Block::raw("<div>After</div>".to_string(), RawKind::Html),
                    None,
                );
            });

            assert_eq!(e.flat_cached(&p0).map(|f| f.text), Some("Hello!".to_string()));
            assert_eq!(
                e.raw_texts_cached(&p1).and_then(|t| t.slots.first().map(|s| s.flat.text.clone())),
                Some("After".to_string()),
            );
            let snap1 = e.snapshot();
            assert_eq!(e.undo.snapshot_text(&snap1, &e.doc), "Hello!\n\n<div>After</div>\n");
        });
    });

    // 3. `replace_text_in_range(Some(..))` after a block-gap / node-selection pre-mutation sees the new paragraph.
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, "---\n\nTail\n");
    settle(vcx);
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            w.focus(&e.focus, cx);
            e.caret = Caret { path: TextPath::top(0), at: 0 };
            e.anchor = None;
            e.block_gap = None;
            e.replace_text_in_range(Some(0..0), "Z", w, cx);
            assert_eq!(e.doc.save(), "Z\n\nTail\n");
        });
    });
}

#[test]
fn rapid_link_def_changes_invalidate_heights_across_edits_undo_redo_and_index() {
    use gpui::EntityInputHandler as _;

    // 1. Normal note: two consecutive characters in one coalesced undo group + undo/redo.
    let note = "See [jump][r].\n\n[r]: https://a.example\n";
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Edit, note);
    settle(vcx);
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            w.focus(&e.focus, cx);
            let def = TextPath::top(1);
            e.open_raw_block(def.clone(), w, cx);
            let _ = e.flush_height_updates(600.0, 400.0);
            let end = e.doc.flat(&def).unwrap().text.len();
            e.move_to(Caret { path: def.clone(), at: end }, false, cx);

            e.replace_text_in_range(None, "1", w, cx);
            assert!(e.flush_height_updates(600.0, 400.0), "first link-def char must invalidate all heights");

            e.replace_text_in_range(None, "2", w, cx);
            assert_eq!(e.undo.past.len(), 1, "second char must coalesce into the open undo group");
            assert!(e.flush_height_updates(600.0, 400.0), "second coalesced link-def char must also invalidate all heights");

            e.replace_text_in_range(None, "3", w, cx);
            e.replace_text_in_range(None, "4", w, cx);
            assert!(e.flush_height_updates(600.0, 400.0), "back-to-back link-def chars before next frame must invalidate all heights");

            e.undo(&Undo, w, cx);
            assert!(e.flush_height_updates(600.0, 400.0), "undoing link-def change must invalidate all heights");
            assert_eq!(e.doc.save(), note);

            e.redo(&Redo, w, cx);
            assert!(e.flush_height_updates(600.0, 400.0), "redoing link-def change must invalidate all heights");
        });
    });

    // 2. Index page: link-def edits and undo/redo invalidate layout and update referencing prose blocks.
    let index_note = "See [jump][r].\n\n- [Alpha](alpha.md)\n\n[r]: https://a.example\n";
    let mut cx = TestAppContext::single();
    let page = PathBuf::from("Folder").join("_目录.md");
    let (ed, vcx) = open_file(&mut cx, &page, Mode::Edit, index_note, |e| {
        e.index_view = Some(crate::indexview::IndexViewState::new());
    });
    settle(vcx);
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            w.focus(&e.focus, cx);
            let def = TextPath::top(2);
            e.open_raw_block(def.clone(), w, cx);
        });
    });
    settle(vcx);
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            let def = TextPath::top(2);
            let end = e.doc.flat(&def).unwrap().text.len();
            e.move_to(Caret { path: def, at: end }, false, cx);
            e.replace_text_in_range(None, "1", w, cx);
        });
    });
    settle(vcx);
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            assert!(e.drawn_layout_valid());
            e.replace_text_in_range(None, "2", w, cx);
            assert!(!e.drawn_layout_valid(), "second coalesced link-def char on index page must invalidate drawn layout");
            let dest = e.flat_cached(&TextPath::top(0)).unwrap().link_ranges()[0].1.dest.clone();
            assert_eq!(dest, "https://a.example12");
        });
    });
    settle(vcx);
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            assert!(e.drawn_layout_valid());
            e.undo(&Undo, w, cx);
            assert!(!e.drawn_layout_valid(), "undoing link-def change on index page must invalidate drawn layout");
            let dest = e.flat_cached(&TextPath::top(0)).unwrap().link_ranges()[0].1.dest.clone();
            assert_eq!(dest, "https://a.example");
            e.redo(&Redo, w, cx);
            let dest_redo = e.flat_cached(&TextPath::top(0)).unwrap().link_ranges()[0].1.dest.clone();
            assert_eq!(dest_redo, "https://a.example12");
        });
    });
}
