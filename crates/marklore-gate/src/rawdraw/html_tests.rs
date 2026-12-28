//! The texts of raw blocks in a window: an HTML table, code in HTML and folds
//! take a selection, a click and a found text as the note's own blocks do.

use std::path::PathBuf;

use gpui::{Entity, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px, size};
use marklore_core::RawKind;
use marklore_core::doc::Document;
use marklore_core::edit::TextPath;
use marklore_core::rawview;

use super::HtmlSelectCtx;
use crate::editor::Editor;
use crate::editor::state_tests::test_style;
use crate::modes::Mode;
use crate::rawdraw::codetoolbar::shot_toolbar;
use crate::textblock::shared_cache;

fn open<'a>(cx: &'a mut TestAppContext, mode: Mode, text: &str) -> (Entity<Editor>, &'a mut VisualTestContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let text = text.to_string();
    let (ed, vcx) = cx.add_window_view(|_, cx| {
        Editor::from_text(PathBuf::from("Note.md"), text, None, test_style(), "test", 18, PathBuf::new(), cx)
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

/// Finds `query`, which the note has once, steps to it and draws until the view rests.
fn step_to(vcx: &mut VisualTestContext, ed: &Entity<Editor>, query: &str) {
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.open_find(w, cx);
            e.find_input.update(cx, |input, cx| input.set_text(query, cx));
            e.refresh_find(true, cx);
            assert_eq!(e.find.as_ref().expect("find is open").matches.len(), 1);
            e.step_find(true, w, cx);
        });
    });
    for _ in 0..12 {
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
    }
    vcx.run_until_parked();
}

fn assert_in_view(vcx: &mut VisualTestContext, ed: &Entity<Editor>, path: &TextPath, words: &str) {
    let at = point_at(vcx, ed, path, words, false);
    vcx.update(|_, cx| {
        let view = ed.read(cx).list.viewport_bounds();
        assert!(view.contains(&at), "{words:?} is drawn at {at:?}, the view is {view:?}");
    });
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
    vcx.update(|_, cx| {
        let (_, layout) = ed.read(cx).painted.get(&link).expect("the link is painted");
        assert_eq!(layout.links[0].1.dest, "https://example.com/");
    });
}

#[test]
fn a_step_to_a_text_in_a_closed_fold_of_long_html_brings_it_into_view() {
    let lines = |word: &str| (1..=60).map(|i| format!("<p>{word} {i}</p>\n")).collect::<String>();
    let note = format!(
        "Intro.\n\n<div>\n{}<details><summary>Fold</summary>\n{}<p>the needle</p>\n{}</details>\n</div>\n\nAfter.\n",
        lines("Shown"), lines("Hidden"), lines("Below"),
    );
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    let path = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let path = text_path(e, &TextPath::top(1), "the needle");
        assert!(e.doc.is_folded_away(&path));
        path
    });
    step_to(vcx, &ed, "needle");
    vcx.update(|_, cx| assert!(!ed.read(cx).doc.is_folded_away(&path)));
    assert_in_view(vcx, &ed, &path, "needle");
}

#[test]
fn long_code_in_html_takes_a_selection_and_opens_for_a_hit_behind_its_fold() {
    let code: String = (1..=40).map(|i| format!("let value_{i:02} = {i};\n")).collect();
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(
        &mut cx,
        Mode::Edit,
        &format!("Intro.\n\n<div>\n<p>Before</p>\n<pre><code>{code}let needle = 0;</code></pre>\n</div>\n\nAfter.\n"),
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

    step_to(vcx, &ed, "needle");
    vcx.update(|_, cx| assert!(ed.read(cx).is_code_open(&path)));
    assert_in_view(vcx, &ed, &path, "needle");
}

/// A quote nested too deep to be edited is kept as its source, and no selection takes its texts.
#[test]
fn a_fold_in_a_quote_kept_as_its_source_opens_for_a_hit_and_by_its_arrow() {
    let quote = "> ".repeat(marklore_core::quote::MAX_QUOTE_DEPTH + 1);
    let note = format!("{quote}<details>\n{quote}<summary>Fold</summary>\n{quote}<p>the needle</p>\n{quote}</details>\n\nAfter.\n");
    let mut cx = TestAppContext::single();
    let (ed, vcx) = open(&mut cx, Mode::Read, &note);
    step_to(vcx, &ed, "needle");
    let (path, arrow) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let path = e.find.as_ref().expect("find is open").matches[0].text_path(&e.doc);
        let (raw, _, _) = e.doc.raw_text_at(&path).expect("a text of the quote");
        assert!(matches!(e.doc.node(&raw), Some(marklore_core::Block::Raw { kind: RawKind::Quote, .. })));
        assert!(!e.doc.is_folded_away(&path), "the step opened the fold");
        let fold = text_path(e, &raw, "Fold");
        let hits = e.fold_hits.borrow();
        let arrow = hits.iter().find(|(at, _)| *at == fold).expect("the arrow is painted").1.center();
        (path, arrow)
    });
    for closed in [true, false] {
        vcx.simulate_click(arrow, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| assert_eq!(ed.read(cx).doc.is_folded_away(&path), closed));
    }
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
        let select = HtmlSelectCtx { editor: ed.clone(), raw_path: TextPath::top(0), paint_rev: 0 };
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
}
