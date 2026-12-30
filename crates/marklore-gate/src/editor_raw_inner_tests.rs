//! Regression tests for `Block::Raw.inner` lifecycle and pairing through real editor entries.

use super::*;
use super::state_tests::in_note;

/// Regression tests for review points 2, 3, 4, 5, 7, and 8 through real editor entries.
#[test]
fn raw_html_inner_delete_undo_ime_exchange_cost_and_drop() {
    use crate::editor::{Redo, SelectAll, Undo};
    use crate::modes::Mode;
    use gpui::EntityInputHandler as _;
    use marklore_core::edit::{Caret, Step, TextPath};

    let top = TextPath::top;
    let slot_of = |e: &Editor, raw: &TextPath, needle: &str| {
        let texts = e.doc.raw_texts(raw).expect("raw HTML texts");
        let slot = texts
            .in_order()
            .find(|(_, s)| s.flat.text.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not found"))
            .0;
        marklore_core::Document::raw_html_path(raw, slot)
    };
    let code_slots = |e: &Editor, raw: &TextPath| -> Vec<TextPath> {
        e.doc
            .raw_texts(raw)
            .expect("raw HTML texts")
            .in_order()
            .filter(|(_, s)| s.kind == marklore_core::rawview::HtmlSlotKind::Code)
            .map(|(ix, _)| marklore_core::Document::raw_html_path(raw, ix))
            .collect()
    };

    // Point 2: delete the changed fold and code box inside <div>, undo, redo; then IME cancel.
    let fold = "<details><summary>F</summary><p>fb</p></details>\n";
    let code = "<pre><code>let x = 1;</code></pre>\n";
    let initial = format!("<div>\n<p>keep</p>\n{fold}{code}</div>\n");
    in_note(&initial, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let c_path = slot_of(e, &top(0), "let x = 1;");
            assert!(e.set_code_open(&c_path, true));
            assert!(e.set_code_wrapped(&c_path, false));
            e.toggle_html_details(&top(0), 0, false, cx);
            assert!(e.doc.html_details_is_open(&top(0), 0, false));
            assert!(e.is_code_open(&c_path) && !e.is_code_wrapped(&c_path));

            // Delete fold + code box, keeping <p>keep</p>.
            e.open_raw_block(top(0), w, cx);
            let src = e.doc.flat(&top(0)).unwrap().text;
            let from = src.find(fold).unwrap();
            let to = src.find("</div>").unwrap();
            e.move_to(Caret { path: top(0), at: from }, false, cx);
            e.move_to(Caret { path: top(0), at: to }, true, cx);
            e.delete_back(cx);
            e.close_raw_block_quiet();
            assert!(e.doc.html_details_overrides(&top(0)).is_empty());
            assert!(code_slots(e, &top(0)).is_empty());

            e.undo(&Undo, w, cx);
            let c_u = slot_of(e, &top(0), "let x = 1;");
            assert!(e.doc.html_details_is_open(&top(0), 0, false));
            assert!(e.is_code_open(&c_u) && !e.is_code_wrapped(&c_u));

            e.redo(&Redo, w, cx);
            assert!(e.doc.html_details_overrides(&top(0)).is_empty());
            assert!(code_slots(e, &top(0)).is_empty());

            e.undo(&Undo, w, cx);
            let c_u2 = slot_of(e, &top(0), "let x = 1;");
            assert!(e.doc.html_details_is_open(&top(0), 0, false));
            assert!(e.is_code_open(&c_u2) && !e.is_code_wrapped(&c_u2));

            // IME composition over the fold + code box, then cancel.
            e.open_raw_block(top(0), w, cx);
            let src = e.doc.flat(&top(0)).unwrap().text;
            let from = src.find(fold).unwrap();
            let to = src.find("</div>").unwrap();
            e.move_to(Caret { path: top(0), at: from }, false, cx);
            e.move_to(Caret { path: top(0), at: to }, true, cx);
            e.replace_and_mark_text_in_range(None, "x", None, w, cx);
            e.replace_and_mark_text_in_range(None, "", None, w, cx);
            e.close_raw_block_quiet();
            let c_ime = slot_of(e, &top(0), "let x = 1;");
            assert!(e.doc.html_details_is_open(&top(0), 0, false));
            assert!(e.is_code_open(&c_ime) && !e.is_code_wrapped(&c_ime));
        }));
    });

    // Point 3: two folds with different titles and equal code, wrap off in the second, exchanged.
    let same_code = "<pre><code>same</code></pre>";
    let fa = format!("<details><summary>A</summary>{same_code}</details>");
    let fb = format!("<details><summary>B</summary>{same_code}</details>");
    in_note(&format!("<div>\n{fa}\n{fb}\n</div>\n"), Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let cs = code_slots(e, &top(0));
            assert_eq!(cs.len(), 2);
            assert!(e.set_code_wrapped(&cs[1], false));
            assert!(e.is_code_wrapped(&cs[0]) && !e.is_code_wrapped(&cs[1]));

            e.open_raw_block(top(0), w, cx);
            e.select_all(&SelectAll, w, cx);
            e.paste_text_with_mode(&format!("<div>\n{fb}\n{fa}\n</div>\n"), true, cx);
            e.close_raw_block_quiet();
            let cs2 = code_slots(e, &top(0));
            assert_eq!(cs2.len(), 2);
            assert!(!e.is_code_wrapped(&cs2[0]) && e.is_code_wrapped(&cs2[1]));

            e.undo(&Undo, w, cx);
            let cs_u = code_slots(e, &top(0));
            assert!(e.is_code_wrapped(&cs_u[0]) && !e.is_code_wrapped(&cs_u[1]));
            e.redo(&Redo, w, cx);
            let cs_r = code_slots(e, &top(0));
            assert!(!e.is_code_wrapped(&cs_r[0]) && e.is_code_wrapped(&cs_r[1]));
        }));
    });

    // Point 4: 200 key presses in a far paragraph visit zero HTML blocks.
    let mut far_note = format!("<div>\n{fold}{code}</div>\n");
    for i in 0..20 {
        far_note.push_str(&format!("\nParagraph {i}\n"));
    }
    in_note(&far_note, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let c_path = slot_of(e, &top(0), "let x = 1;");
            assert!(e.set_code_wrapped(&c_path, false));
            e.toggle_html_details(&top(0), 0, false, cx);

            marklore_core::doc::reset_raw_inner_visits();
            let far = top(20);
            let len = e.doc.flat(&far).unwrap().text.len();
            e.move_to(Caret { path: far, at: len }, false, cx);
            for _ in 0..200 {
                e.replace_text_in_range(None, "a", w, cx);
            }
            assert_eq!(marklore_core::doc::raw_inner_visits(), 0);

            // Editing the <div>'s own local source remaps only that block.
            e.open_raw_block(top(0), w, cx);
            let src = e.doc.flat(&top(0)).unwrap().text;
            let pos = src.find("</div>").unwrap();
            e.move_to(Caret { path: top(0), at: pos }, false, cx);
            e.replace_text_in_range(None, " ", w, cx);
            assert!(marklore_core::doc::raw_inner_visits() > 0);
        }));
    });

    // Point 5: deleting the whole <div> and dropping history releases its RawInnerIds.
    in_note(&format!("<div>\n{fold}{code}</div>\n\nAfter\n"), Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.toggle_html_details(&top(0), 0, false, cx);
            let probe = e.doc.raw_inner_probe(&top(0)).expect("RawInner probe");
            assert!(probe.is_alive());
            e.move_to(Caret { path: top(1), at: 0 }, false, cx);
            e.select_all(&SelectAll, w, cx);
            e.delete_back(cx);
            assert!(!e.doc.save().contains("<div>"), "whole raw HTML block deleted");
            assert!(probe.is_alive(), "undo history still holds the deleted block");
            e.undo.past.clear();
            e.undo.future.clear();
            assert!(!probe.is_alive(), "nothing holds RawInnerIds after history drop");
        }));
    });

    // Point 7: unique code block moved into a quote keeps state over a replacement in its old slot.
    in_note("```rust\nfn a() {}\n```\n\nPara\n", Mode::Edit, |ed, vcx| {
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            assert!(e.set_code_open(&top(0), true));
            assert!(e.set_code_wrapped(&top(0), false));
            e.apply_document_text(
                "```rust\nfn b() {}\n```\n\nPara\n\n> ```rust\n> fn a() {}\n> ```\n".into(),
                false,
                cx,
            );
            let moved = TextPath { block: 2, steps: vec![Step::Quote(0)], cell: None };
            assert!(!e.is_code_open(&top(0)) && e.is_code_wrapped(&top(0)));
            assert!(e.is_code_open(&moved) && !e.is_code_wrapped(&moved));
        }));
    });

    // Point 8: unique code box and fold moved from one <div> to another keep their states.
    let move_fold = "<details><summary>Moved</summary><p>m</p></details>";
    let move_code = "<pre><code class=\"language-rust\">fn moved() {}</code></pre>";
    in_note(
        &format!("<div>\n<p>One</p>\n{move_fold}\n{move_code}\n</div>\n\nMid\n\n<div>\n<p>Two</p>\n</div>\n"),
        Mode::Edit,
        |ed, vcx| {
            vcx.update(|_, cx| ed.update(cx, |e, cx| {
                let mc = slot_of(e, &top(0), "moved");
                assert!(e.set_code_open(&mc, true));
                assert!(e.set_code_wrapped(&mc, false));
                e.toggle_html_details(&top(0), 0, false, cx);
                e.apply_document_text(
                    format!("<div>\n<p>One</p>\n<details><summary>Other</summary><p>o</p></details>\n<pre><code>other</code></pre>\n</div>\n\nMid\n\n<div>\n<p>Two</p>\n{move_fold}\n{move_code}\n</div>\n"),
                    false,
                    cx,
                );
                assert!(!e.doc.html_details_is_open(&top(0), 0, false));
                assert!(e.doc.html_details_is_open(&top(2), 0, false));
                let mc2 = slot_of(e, &top(2), "moved");
                assert!(e.is_code_open(&mc2) && !e.is_code_wrapped(&mc2));
            }));
        },
    );
}
