//! Regression tests for `Block::Raw.inner` lifecycle and pairing through real editor entries.

use super::*;
use super::state_tests::in_note;

#[test]
fn source_identity_through_editor_actions() {
    use crate::modes::Mode;
    use crate::tablemenu::{TableAction, TableSpot};
    use gpui::EntityInputHandler as _;

    let rows = include!("../../marklore-core/tests/fixtures/rules/raw-identity.rs");
    let p = TextPath::top(0);
    let cards = |e: &Editor| -> Vec<TextPath> {
        e.doc.raw_texts(&p).unwrap().in_order()
            .filter(|(_, t)| t.kind == marklore_core::rawview::HtmlSlotKind::Code)
            .map(|(i, _)| Document::raw_html_path(&p, i)).collect()
    };
    let check = |e: &Editor, index: Option<usize>, op: &str| {
        let slots = cards(e);
        assert_eq!(e.doc.duplicate_block_id(), None, "{op}");
        assert_eq!(e.doc.html_details_overrides(&p).len(), usize::from(index.is_some()), "{op}");
        if let Some(i) = index {
            assert!(e.doc.html_details_is_open(&p, i, false), "{op}");
            assert!(!e.is_code_wrapped(&slots[i]), "{op}");
            for (j, card) in slots.iter().enumerate() {
                assert_eq!(e.is_code_wrapped(card), i != j, "{op} card {j}");
            }
        } else {
            assert!(slots.is_empty(), "{op}");
        }
    };
    enable_test_clipboard();
    for &(ops, left, cut, right, input, from, to) in rows {
        for op in ops.split_whitespace() {
            let before = format!("{left}{cut}{right}");
            let clean = input.replace("\r\n", "\n").replace('\r', "\n");
            let after = format!("{left}{clean}{right}");
            if matches!(op, "image" | "columns") {
                // The image and divider buttons are exercised in imgedit::tests.
                continue;
            }
            if matches!(op, "quote" | "list" | "code") {
                let note = if op == "code" { format!("```\n{before}\n```\n") } else { before.clone() };
                in_note(&note, Mode::Edit, |ed, vcx| {
                    vcx.update(|w, cx| ed.update(cx, |e, cx| {
                        let item = |i| TextPath { steps: vec![Step::List(i, 1)], ..p.clone() };
                        let a = if op == "list" { item(from) } else { p.clone() };
                        assert!(e.set_code_wrapped(&a, false));
                        let b = if op == "code" {
                            e.move_to(Caret { path: p.clone(), at: left.len() }, false, cx);
                            e.move_to(Caret { path: p.clone(), at: left.len() + cut.len() }, true, cx);
                            e.paste_html_or_text(Some("<b>external</b>"), Some(input), cx);
                            assert_eq!(e.doc.flat(&p).unwrap().text, after);
                            assert_eq!(e.caret.at, left.len() + clean.len());
                            assert!(e.set_code_language(&p, "rust", cx));
                            e.indent_code(false, cx);
                            assert_ne!(e.doc.flat(&p).unwrap().text, after);
                            e.undo(&Undo, w, cx);
                            assert_eq!(e.doc.flat(&p).unwrap().text, after);
                            e.open_find_replace(w, cx);
                            e.find_input.update(cx, |s, cx| s.set_text("中", cx));
                            e.refresh_find(true, cx);
                            let replace = e.find.as_ref().unwrap().replace_input.clone();
                            replace.update(cx, |s, cx| s.set_text("文", cx));
                            e.replace_all_find(w, cx);
                            assert_eq!(e.doc.flat(&p).unwrap().text, after.replace('中', "文"));
                            p.clone()
                        } else {
                            e.apply_document_text(after.clone(), false, cx);
                            if op == "list" { item(to.unwrap()) } else {
                                TextPath { steps: vec![Step::Quote(0)], ..p.clone() }
                            }
                        };
                        assert!(!e.is_code_wrapped(&b), "{op}");
                    }));
                });
                continue;
            }
            in_note(&before, Mode::Edit, |ed, vcx| {
                vcx.update(|w, cx| ed.update(cx, |e, cx| {
                    let card = cards(e)[from].clone();
                    assert!(e.set_code_wrapped(&card, false));
                    e.toggle_html_details(&p, from, false, cx);
                    check(e, Some(from), op);
                    match op {
                        "source" => return e.set_mode(Mode::Source, w, cx),
                        "proposal" => e.apply_proposal_text(after.clone(), cx),
                        "table" => {
                            let spot = TableSpot::Cell { path: TextPath::top(1), row: 1, col: 0 };
                            assert!(e.run_table_action(TableAction::RowBelow, Some(spot), cx));
                            assert_ne!(e.doc.save(), before);
                        }
                        _ => {
                            if matches!(op, "reload" | "external" | "draft" | "memory") {
                                let text = format!("{before}\nTail\n");
                                match op {
                                    "reload" => {
                                        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                                            .join("../marklore-core/tests/fixtures/rules/raw-reload.md");
                                        e.set_file_path_with_root(file, None, cx);
                                        e.reload_from_disk(cx);
                                    }
                                    "external" => assert!(e.reload_external_text(&text, cx)),
                                    "memory" => e.replace_text_in_memory(text.clone(), cx),
                                    "draft" => {
                                        let patch = marklore_core::treeops::DraftPatch::from_texts(
                                            e.file.clone(), before.clone(), text.clone(),
                                        );
                                        assert_eq!(e.apply_draft_patch(&patch, crate::editor::PatchUndo::Page, cx).skipped.len(), 0);
                                    }
                                    _ => unreachable!(),
                                }
                                assert_eq!(e.doc.save(), text, "{op}");
                                check(e, Some(from), op);
                            }
                            e.open_raw_block(p.clone(), w, cx);
                            e.move_to(Caret { path: p.clone(), at: left.len() }, false, cx);
                            if !cut.is_empty() {
                                e.move_to(Caret { path: p.clone(), at: left.len() + cut.len() }, true, cx);
                            }
                            match op {
                                "type" => e.replace_text_in_range(None, input, w, cx),
                                "ime" => {
                                    e.replace_and_mark_text_in_range(None, "z", None, w, cx);
                                    e.replace_text_in_range(None, input, w, cx);
                                }
                                "cut" => e.cut(&Cut, w, cx),
                                "backspace" | "reload" | "external" | "draft" | "memory" => e.delete_back(cx),
                                "delete" => e.delete_forward(cx),
                                "enter" => e.enter(&Enter, w, cx),
                                "plain" => {
                                    Editor::write_clipboard_text(input.to_string(), cx);
                                    e.paste_plain_clipboard(cx);
                                }
                                "rich" | "own" | "insert" => {
                                    let html = if op == "own" {
                                        "<div data-marklore-md=\"1\">own</div>"
                                    } else {
                                        "<p><b>external</b></p>"
                                    };
                                    crate::htmlclip::write_rich_clipboard(html, input, cx);
                                    e.paste_clipboard(w, cx);
                                }
                                _ => panic!("unknown action {op}"),
                            }
                            assert_eq!(e.caret.at, left.len() + clean.len(), "{op}");
                            assert_eq!(e.doc.flat(&p).unwrap().text, after.trim_end_matches('\n'), "{op}");
                            e.close_raw_block_quiet();
                        }
                    }
                    check(e, to, op);
                    e.undo(&Undo, w, cx);
                    check(e, Some(from), op);
                    e.redo(&Redo, w, cx);
                    check(e, to, op);
                }));
                if op == "source" {
                    vcx.run_until_parked();
                    vcx.update(|w, cx| {
                        let source = ed.read(cx).modes.source.clone().unwrap();
                        source.update(cx, |s, cx| {
                            s.select_all_text(cx);
                            s.replace_text_in_range(None, &after, w, cx);
                        });
                        ed.update(cx, |e, cx| {
                            e.commit_pending_source(cx);
                            assert_eq!(e.doc.save(), after);
                            check(e, to, op);
                        });
                        for (redo, expected) in [(false, &before), (true, &after)] {
                            source.update(cx, |s, cx| s.edit_history(redo, cx));
                            assert_eq!(source.read(cx).text(), expected.as_str());
                            check(ed.read(cx), if redo { to } else { Some(from) }, op);
                        }
                    });
                }
            });
        }
    }
}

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

#[test]
fn reload_multi_block_list_split_and_unified_writes_undo_redo() {
    use crate::editor::{Redo, SelectAll, Undo};
    use crate::modes::Mode;
    use gpui::EntityInputHandler as _;
    use marklore_core::edit::{Caret, Step, TextPath};
    use marklore_core::imglayout::{self, Gap, ImagePlace, SideTarget};

    let top = TextPath::top;
    let code_slots = |e: &Editor, raw: &TextPath| -> Vec<TextPath> {
        e.doc
            .raw_texts(raw)
            .expect("raw HTML texts")
            .in_order()
            .filter(|(_, s)| s.kind == marklore_core::rawview::HtmlSlotKind::Code)
            .map(|(ix, _)| marklore_core::Document::raw_html_path(raw, ix))
            .collect()
    };

    enable_test_clipboard();

    // A: Swapped two folds with equal code blocks through reload_from_disk, reload_external_text,
    // replace_text_in_memory, and apply_draft_patch.
    let swap_before = "<div>\n<details><summary>A</summary><pre><code>same</code></pre></details>\n<details><summary>B</summary><pre><code>same</code></pre></details>\n</div>\n";
    let swap_after = "<div>\n<details><summary>B</summary><pre><code>same</code></pre></details>\n<details><summary>A</summary><pre><code>same</code></pre></details>\n</div>\n";
    for way in ["disk", "external", "memory", "draft"] {
        in_note(swap_before, Mode::Edit, |ed, vcx| {
            vcx.update(|_, cx| ed.update(cx, |e, cx| {
                let cs = code_slots(e, &top(0));
                assert_eq!(cs.len(), 2);
                assert!(e.set_code_wrapped(&cs[1], false));
                e.toggle_html_details(&top(0), 1, false, cx);
                match way {
                    "disk" => {
                        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                            .join("../marklore-core/tests/fixtures/rules/raw-reload-swap.md");
                        e.set_file_path_with_root(file, None, cx);
                        e.reload_from_disk(cx);
                    }
                    "external" => assert!(e.reload_external_text(swap_after, cx)),
                    "memory" => e.replace_text_in_memory(swap_after.to_string(), cx),
                    "draft" => {
                        let patch = marklore_core::treeops::DraftPatch::from_texts(
                            e.file.clone(),
                            swap_before.to_string(),
                            swap_after.to_string(),
                        );
                        assert_eq!(e.apply_draft_patch(&patch, crate::editor::PatchUndo::Page, cx).skipped.len(), 0);
                    }
                    _ => unreachable!(),
                }
                assert_eq!(e.doc.duplicate_block_id(), None, "{way}");
                assert_eq!(e.doc.html_details_overrides(&top(0)), HashMap::from([(0, true)]), "{way}");
                let cs2 = code_slots(e, &top(0));
                assert!(!e.is_code_wrapped(&cs2[0]) && e.is_code_wrapped(&cs2[1]), "{way}");
            }));
        });
    }

    // B: One replacement across three tracked inner blocks (two folds + one code) via paste_plain_clipboard + undo/redo.
    let before3 = "<div>\n<details><summary>A</summary><p>a1</p></details><pre><code>c1</code></pre><details><summary>B</summary><p>b1</p></details>\n</div>\n";
    let after3 = "<div>\n<details><summary>A</summary><p>a2</p></details><pre><code>c2</code></pre><details><summary>B</summary><p>b2</p></details>\n</div>\n";
    in_note(before3, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let cs = code_slots(e, &top(0));
            assert!(e.set_code_wrapped(&cs[0], false));
            e.toggle_html_details(&top(0), 0, false, cx);
            e.toggle_html_details(&top(0), 1, false, cx);

            e.open_raw_block(top(0), w, cx);
            e.select_all(&SelectAll, w, cx);
            Editor::write_clipboard_text(after3.to_string(), cx);
            e.paste_plain_clipboard(cx);
            e.close_raw_block_quiet();

            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.html_details_overrides(&top(0)), HashMap::from([(0, true), (1, true)]));
            assert!(!e.is_code_wrapped(&code_slots(e, &top(0))[0]));

            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.html_details_overrides(&top(0)), HashMap::from([(0, true), (1, true)]));
            assert!(!e.is_code_wrapped(&code_slots(e, &top(0))[0]));

            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.html_details_overrides(&top(0)), HashMap::from([(0, true), (1, true)]));
            assert!(!e.is_code_wrapped(&code_slots(e, &top(0))[0]));
        }));
    });

    // E (rare #7): Splitting a list item with two equal code blocks via Source mode + undo/redo.
    let list_before = "- one\n\n  ```\n  X\n  ```\n\n  two\n\n  ```\n  X\n  ```\n";
    let list_after = "- one\n\n  ```\n  X\n  ```\n\n- two\n\n  ```\n  X\n  ```\n";
    in_note(list_before, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let x1 = TextPath { block: 0, steps: vec![Step::List(0, 3)], cell: None };
            assert!(e.set_code_wrapped(&x1, false));
            e.set_mode(Mode::Source, w, cx);
        }));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let source = ed.read(cx).modes.source.clone().unwrap();
            source.update(cx, |s, cx| {
                s.select_all_text(cx);
                s.replace_text_in_range(None, list_after, w, cx);
            });
            ed.update(cx, |e, cx| {
                e.commit_pending_source(cx);
                assert_eq!(e.doc.duplicate_block_id(), None);
                let x0 = TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None };
                let x1 = TextPath { block: 0, steps: vec![Step::List(1, 1)], cell: None };
                assert!(e.is_code_wrapped(&x0) && !e.is_code_wrapped(&x1));
            });
            source.update(cx, |s, cx| s.edit_history(false, cx));
            ed.update(cx, |e, _| {
                assert_eq!(e.doc.duplicate_block_id(), None);
                let x0 = TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None };
                let x1 = TextPath { block: 0, steps: vec![Step::List(0, 3)], cell: None };
                assert!(e.is_code_wrapped(&x0) && !e.is_code_wrapped(&x1));
            });
            source.update(cx, |s, cx| s.edit_history(true, cx));
            ed.update(cx, |e, _| {
                assert_eq!(e.doc.duplicate_block_id(), None);
                let x0 = TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None };
                let x1 = TextPath { block: 0, steps: vec![Step::List(1, 1)], cell: None };
                assert!(e.is_code_wrapped(&x0) && !e.is_code_wrapped(&x1));
            });
        });
    });

    // C (clipboard): pasting a table with ref links (inline_ref_links_in_block) + undo/redo.
    in_note("Para\n", Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let end = e.doc.flat(&top(0)).unwrap().text.len();
            e.move_to(Caret { path: top(0), at: end }, false, cx);
            e.paste_text_with_mode(
                "| Link |\n| --- |\n| [A][r] |\n\n[r]: https://example.com\n",
                true,
                cx,
            );
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert!(e.doc.save().contains("https://example.com"));
            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), "Para\n");
            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert!(e.doc.save().contains("https://example.com"));
        }));
    });

    // C (clipboard + cell): pasting multi-block Markdown (with HTML) into a CRLF table cell (split_table_at / match_block_crlf) + undo/redo.
    let crlf_table = "| H |\r\n| --- |\r\n| cell |\r\n";
    in_note(crlf_table, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let cell = TextPath { block: 0, steps: Vec::new(), cell: Some((1, 0)) };
            e.move_to(Caret { path: cell, at: 2 }, false, cx);
            e.paste_text_with_mode("p1\n\n<div>\n<p>html</p>\n</div>\n\np2", true, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            let after = e.doc.save();
            assert!(after.contains("<div>") && after.contains("\r\n"), "{after:?}");
            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), crlf_table);
            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), after);
        }));
    });

    // C (block_edit): place_new_table inside a CRLF blockquote and after a fenced code block inside a CRLF blockquote + undo/redo.
    let crlf_quote_fence = "> ```rust\r\n> let x = 1;\r\n> ```\r\n";
    in_note(crlf_quote_fence, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let spot = TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None };
            let placed = e.place_new_table("| A |\n| --- |\n| 1 |\n".into(), &spot, cx);
            assert_ne!(placed, spot);
            assert_eq!(e.doc.duplicate_block_id(), None);
            let after = e.doc.save();
            assert!(after.contains("| A |"), "{after:?}");
            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), crlf_quote_fence);
            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), after);
        }));
    });

    // C (imglayout/structure): edit_image_attrs keeps the row's ID; move_beside writes the row as a
    // paragraph, which has none, and undo brings the raw row back under its ID.
    let img_row = "<p align=\"center\"><img src=\"a.png\" width=\"45%\"> <img src=\"b.png\" width=\"45%\"></p>\n";
    in_note(img_row, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let raw_id = e.doc.blocks[0].block.id().unwrap();
            let edit = imglayout::edit_image_attrs(
                &e.doc,
                ImagePlace { line: top(0), index: 0 },
                "c.png",
                "C",
                "",
            );
            assert!(e.apply_image_layout(edit, cx));
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.blocks[0].block.id(), Some(raw_id));
            assert!(e.doc.save().contains("c.png"));

            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), img_row);
            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.blocks[0].block.id(), Some(raw_id));
            assert!(e.doc.save().contains("c.png"));

            let swap = imglayout::move_beside(
                &e.doc,
                ImagePlace { line: top(0), index: 0 },
                SideTarget::Image(ImagePlace { line: top(0), index: 1 }),
                true,
            );
            let before = e.doc.save();
            assert!(e.apply_image_layout(swap, cx));
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.blocks[0].block.id(), None);
            let swapped = e.doc.save();
            assert!(swapped.find("b.png").unwrap() < swapped.find("c.png").unwrap(), "{swapped:?}");
            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), before);
            assert_eq!(e.doc.blocks[0].block.id(), Some(raw_id));
            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), swapped);
            assert_eq!(e.doc.blocks[0].block.id(), None);
        }));
    });

    // C (imglayout/gaps): move_to_gap out of a 3-image HTML row inside a fold keeps remaining row ID + undo/redo.
    let gap_note = "<details open>\n<summary>S</summary>\n\n<p align=\"center\"><img src=\"a.png\" width=\"30%\"> <img src=\"b.png\" width=\"30%\"> <img src=\"c.png\" width=\"30%\"></p>\n\n</details>\n";
    in_note(gap_note, Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let row_path = TextPath { block: 0, steps: vec![Step::Details(1)], cell: None };
            let row_id = e.doc.node(&row_path).unwrap().id().unwrap();
            let edit = imglayout::move_to_gap(
                &e.doc,
                ImagePlace { line: row_path.clone(), index: 0 },
                &Gap::in_note(0),
                |t| marklore_core::Document::open(t),
            );
            assert!(e.apply_image_layout(edit, cx));
            assert_eq!(e.doc.duplicate_block_id(), None);
            let kept = TextPath { block: 1, steps: vec![Step::Details(1)], cell: None };
            assert_eq!(e.doc.node(&kept).unwrap().id(), Some(row_id));
            let after = e.doc.save();
            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), gap_note);
            assert_eq!(e.doc.node(&row_path).unwrap().id(), Some(row_id));
            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), after);
            assert_eq!(e.doc.node(&kept).unwrap().id(), Some(row_id));
        }));
    });

    // C (undo): update_frontmatter_snapshots rewrites history through replace_raw_source + undo/redo.
    let fm_old = "---\ntitle: Old\n---";
    let fm_new = "---\ntitle: New\n---";
    in_note(&format!("{fm_old}\n\nBody\n"), Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let end = e.doc.flat(&top(1)).unwrap().text.len();
            e.move_to(Caret { path: top(1), at: end }, false, cx);
            e.replace_text_in_range(None, "!", w, cx);
            assert!(e.doc.mutate_if(|d| d.set_frontmatter_source(&top(0), fm_new.to_string())));
            e.undo.sync_block(&e.doc, 0, e.doc.edit_rev());
            e.undo.update_frontmatter_snapshots(&e.doc, fm_old, fm_new);
            assert_eq!(e.doc.duplicate_block_id(), None);
            e.undo(&Undo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), format!("{fm_new}\n\nBody\n"));
            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.duplicate_block_id(), None);
            assert_eq!(e.doc.save(), format!("{fm_new}\n\nBody!\n"));
        }));
    });
}

/// Saving in Source mode stamps the date; undoing in the page afterwards must not bring the old one back.
#[test]
fn a_date_stamped_in_source_mode_outlives_undo_and_redo_in_the_page() {
    use crate::editor::{Redo, Undo};
    use crate::modes::Mode;
    use gpui::EntityInputHandler as _;
    use marklore_core::edit::{Caret, TextPath};

    let top = TextPath::top;
    crate::settings::set(crate::settings::Settings { stamp_modified: true, ..crate::settings::current() });
    in_note("---\nmodified: 2001-01-01\n---\n\nBody\n", Mode::Edit, |ed, vcx| {
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let end = e.doc.flat(&top(1)).unwrap().text.len();
            e.move_to(Caret { path: top(1), at: end }, false, cx);
            e.replace_text_in_range(None, "!", w, cx);
            e.set_mode(Mode::Source, w, cx);
        }));
        vcx.run_until_parked();
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.stamp_modified_before_save(cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.set_mode(Mode::Edit, w, cx);
            let stamped = e.doc.save();
            assert!(!stamped.contains("2001-01-01") && stamped.ends_with("\n\nBody!\n"), "{stamped:?}");
            let front = e.doc.frontmatter_source(&top(0)).map(str::to_string);
            let end = e.doc.flat(&top(1)).unwrap().text.len();
            e.move_to(Caret { path: top(1), at: end }, false, cx);
            e.replace_text_in_range(None, "?", w, cx);
            let typed = e.doc.save();
            assert_eq!(typed, stamped.replace("Body!", "Body!?"));
            e.undo(&Undo, w, cx);
            // Whether the two letters are one step is not asked here.
            assert_eq!(e.doc.frontmatter_source(&top(0)).map(str::to_string), front);
            assert_ne!(e.doc.save(), typed);
            e.redo(&Redo, w, cx);
            assert_eq!(e.doc.save(), typed);
        }));
    });
}
