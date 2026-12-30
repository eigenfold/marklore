#[cfg(test)]
mod suite {
    use super::super::*;
    use marklore_core::Document;

    #[test]
    fn find_matches_case_insensitive_ascii_unicode_and_cjk() {
        assert_eq!(find_in_str("Hello hello HELLO", "hello", false, 10), vec![0..5, 6..11, 12..17]);
        assert_eq!(find_in_str("Hello hello", "hello", true, 10), vec![6..11]);
        assert_eq!(find_in_str("Äpfel äpfel", "äpfel", false, 10), vec![0..6, 7..13]);
        assert_eq!(find_in_str("中文和公式中文", "中文", false, 10), vec![0..6, 15..21]);
    }

    #[test]
    fn find_preserves_exact_width_and_non_overlapping_and_cap() {
        // Width rules match Electron: fullwidth and halfwidth do not fold together.
        assert!(find_in_str("ａｂｃ １２３", "abc", false, 10).is_empty());
        assert!(find_in_str("ａｂｃ １２３", "123", false, 10).is_empty());
        assert_eq!(find_in_str("Ａｂｃ ａｂｃ", "ａｂ", false, 10), vec![0..6, 10..16]);

        // Non-overlapping.
        assert_eq!(find_in_str("aaa", "aa", false, 10), vec![0..2]);

        // Cap.
        assert_eq!(find_in_str("x".repeat(50).as_str(), "x", false, 7).len(), 7);
    }

    #[test]
    fn find_skips_closed_formula_source_and_matches_code_and_links() {
        let doc = Document::open("See $alpha + beta$, `alpha`, and [alpha link](https://example.com)!\n");
        let mut idx = FindIndex::new(1, doc.blocks.len());
        let (hits, capped) = search_document(&doc, 1, &mut idx, "alpha", false);
        assert!(!capped);
        // Only `alpha` in code and `alpha` in link match; `$alpha + beta$` does not.
        assert_eq!(hits.len(), 2);
        assert!(matches!(&hits[0].loc, MatchLocation::Text { spans, .. } if matches!(spans.as_slice(), [HitSpan::Flat(r)] if r.len() == 5)));
        assert!(matches!(&hits[1].loc, MatchLocation::Text { spans, .. } if matches!(spans.as_slice(), [HitSpan::Flat(_)])));
    }

    #[test]
    fn find_searches_raw_blocks_and_preserves_document_bytes() {
        let src = "---\ntitle: Test\n---\n\n# Heading Alpha\n\nParagraph alpha.\n\n- List alpha\n\n| Col | Val |\n| --- | --- |\n| Alpha cell | 42 |\n\n> Quote alpha\n\n```rust\nlet alpha = 1;\n```\n\n<p>Html <b>alpha</b></p>\n";
        let doc = Document::open(src);
        let mut idx = FindIndex::new(1, doc.blocks.len());
        let (hits, capped) = search_document(&doc, 1, &mut idx, "alpha", false);
        assert!(!capped);
        assert_eq!(hits.len(), 7);
        assert_eq!(doc.save(), src);
    }

    #[test]
    fn search_respects_max_matches_cap() {
        let line = "hit ".repeat(500);
        let src = (0..11).map(|_| line.as_str()).collect::<Vec<_>>().join("\n\n") + "\n";
        let doc = Document::open(&src);
        let mut idx = FindIndex::new(1, doc.blocks.len());
        let (hits, capped) = search_document(&doc, 1, &mut idx, "hit", false);
        assert!(capped);
        assert_eq!(hits.len(), MAX_MATCHES);
    }

    #[test]
    fn placeholder_shifts_after_caret_only_when_focused_and_empty() {
        assert_eq!(placeholder_x_offset(true, true), crate::shell_style::space::S1);
        assert_eq!(placeholder_x_offset(true, false), 0.0);
        assert_eq!(placeholder_x_offset(false, true), 0.0);
        assert_eq!(placeholder_x_offset(false, false), 0.0);
    }

    #[test]
    fn find_bar_layout_clears_toggles_and_overlay_docks() {
        use crate::shell_style::{ChromeInsets, find_bar_chrome_w, left_toggle_clearance, right_toggle_clearance, ui_scale_for};
        use crate::theme::Theme;

        let ui = ui_scale_for(12);
        let plain_chrome_w = find_bar_chrome_w(&ui, false, false, Theme::Light, 52.0, 0.0);
        // At ui=12 Light: pad 8 + 7*4 gaps + 6*28 boxes + 52 count = 256.
        assert_eq!(plain_chrome_w, 256.0);

        // 1000 px docked right outline: sits at 12 px right margin with full 200 px input.
        assert_eq!(
            find_bar_layout_with_chrome(ChromeInsets { editor_w: 624.0, ..Default::default() }, plain_chrome_w),
            (12.0, 200.0)
        );
        // 1000 px hidden right outline (1 button): shifts left of the toggle (48 px).
        assert_eq!(
            find_bar_layout_with_chrome(ChromeInsets {
                right_toggle_clear: right_toggle_clearance(1, ui),
                editor_w: 812.0,
                ..Default::default()
            }, plain_chrome_w),
            (48.0, 200.0)
        );
        // 1000 px both hidden on right (2 buttons): clears both toggles (80 px).
        assert_eq!(
            find_bar_layout_with_chrome(ChromeInsets {
                right_toggle_clear: right_toggle_clearance(2, ui),
                editor_w: 1000.0,
                ..Default::default()
            }, plain_chrome_w),
            (80.0, 200.0)
        );
        // Narrow overlay docks: keeps input >= 64 px and avoids overlapping when editor is wide enough.
        assert_eq!(
            find_bar_layout_with_chrome(ChromeInsets {
                left_overlay_w: 212.0,
                right_overlay_w: 212.0,
                editor_w: 760.0,
                ..Default::default()
            }, plain_chrome_w),
            (220.0, 64.0)
        );
        // A bar too wide to go between the docks reaches under the left one as little as it can.
        assert_eq!(
            find_bar_layout_with_chrome(ChromeInsets {
                left_overlay_w: 212.0,
                right_overlay_w: 212.0,
                editor_w: 760.0,
                ..Default::default()
            }, plain_chrome_w + 28.0),
            (220.0, 64.0)
        );
        // 480 px toggles on both sides (2 left, 1 right): shrinks input to clear left toggles.
        assert_eq!(
            find_bar_layout_with_chrome(ChromeInsets {
                left_toggle_clear: left_toggle_clearance(2, ui),
                right_toggle_clear: right_toggle_clearance(1, ui),
                editor_w: 480.0,
                ..Default::default()
            }, plain_chrome_w),
            (48.0, 100.0)
        );
    }

    #[test]
    fn find_matches_literal_object_char_and_blocks_real_objects() {
        let atom_len = ATOM.len_utf8();

        // Literal U+FFFC in a paragraph matches exact and case-insensitive queries.
        let doc = Document::open(&format!("a{ATOM}b\n"));
        let mut idx = FindIndex::new(1, doc.blocks.len());
        let (hits, _) = search_document(&doc, 1, &mut idx, &format!("a{ATOM}b"), true);
        assert_eq!(hits.len(), 1);
        assert!(matches!(&hits[0].loc, MatchLocation::Text { flat_range, .. } if *flat_range == (0..2 + atom_len)));
        let (hits_ci, _) = search_document(&doc, 1, &mut idx, &format!("A{ATOM}B"), false);
        assert_eq!(hits_ci.len(), 1);
        let (hits_atom, _) = search_document(&doc, 1, &mut idx, &ATOM.to_string(), false);
        assert_eq!(hits_atom.len(), 1);
        assert!(matches!(&hits_atom[0].loc, MatchLocation::Text { flat_range, .. } if *flat_range == (1..1 + atom_len)));

        // Literal U+FFFC in a fenced code block matches too.
        let code_doc = Document::open(&format!("```\na{ATOM}b\n```\n"));
        let mut code_idx = FindIndex::new(1, code_doc.blocks.len());
        let (code_hits, _) = search_document(&code_doc, 1, &mut code_idx, &format!("a{ATOM}b"), false);
        assert_eq!(code_hits.len(), 1);

        // Real objects (formula, image) block matches across them and never match U+FFFC.
        for real_src in ["a$x$b\n", "a![i](p.png)b\n"] {
            let real_doc = Document::open(real_src);
            let mut real_idx = FindIndex::new(1, real_doc.blocks.len());
            for q in ["ab", &format!("a{ATOM}b"), &ATOM.to_string()] {
                assert!(search_document(&real_doc, 1, &mut real_idx, q, false).0.is_empty(), "{real_src:?} q={q:?}");
            }
        }

        // Mixed literal U+FFFC and real formula in the same paragraph.
        let mix_doc = Document::open(&format!("a{ATOM}$x${ATOM}b\n"));
        let mut mix_idx = FindIndex::new(1, mix_doc.blocks.len());
        let (left, _) = search_document(&mix_doc, 1, &mut mix_idx, &format!("a{ATOM}"), false);
        assert!(matches!(left.as_slice(), [FindMatch { loc: MatchLocation::Text { flat_range, .. }, .. }] if *flat_range == (0..1 + atom_len)));
        let (right, _) = search_document(&mix_doc, 1, &mut mix_idx, &format!("{ATOM}b"), false);
        assert!(matches!(right.as_slice(), [FindMatch { loc: MatchLocation::Text { flat_range, .. }, .. }] if *flat_range == (1 + 2 * atom_len..2 + 3 * atom_len)));
        assert!(search_document(&mix_doc, 1, &mut mix_idx, &format!("{ATOM}{ATOM}"), false).0.is_empty());
        assert_eq!(search_document(&mix_doc, 1, &mut mix_idx, &ATOM.to_string(), false).0.len(), 2);

        // Selection seeding preserves literal U+FFFC and drops real objects.
        let p = marklore_core::edit::TextPath::top(0);
        assert_eq!(seed_query_from_flat(&doc.flat(&p).unwrap(), 0, 2 + atom_len), Some(format!("a{ATOM}b")));
        let formula_doc = Document::open("a$x$b\n");
        let ff = formula_doc.flat(&p).unwrap();
        assert_eq!(seed_query_from_flat(&ff, 0, ff.text.len()), Some("ab".to_string()));
        assert_eq!(seed_query_from_flat(&ff, 1, 1 + atom_len), None);
        let both_doc = Document::open(&format!("a$x${ATOM}b\n"));
        let bf = both_doc.flat(&p).unwrap();
        assert_eq!(seed_query_from_flat(&bf, 0, bf.text.len()), Some(format!("a{ATOM}b")));
    }

    #[test]
    fn selection_seeding_covers_code_frontmatter_title_raw_html_and_limits() {
        let src = "---\ntitle: FrontTitleWord\n---\n\n```rust\nlet code_seed = 1;\n```\n\n<details open>\n<summary>HtmlSeedWord</summary>\nBody\n</details>\n";
        let doc = Document::open(src);

        let fm_title = Document::frontmatter_card_path(0, marklore_core::edit::FM_TITLE_SLOT);
        let fm_flat = doc.flat(&fm_title).unwrap();
        assert_eq!(
            seed_query_from_flat_opts(&fm_flat, 0, fm_flat.text.len(), true, 100),
            Some("FrontTitleWord".to_string())
        );

        let code_path = marklore_core::edit::TextPath::top(1);
        assert!(doc.is_code(&code_path));
        let code_flat = doc.flat(&code_path).unwrap();
        let at = code_flat.text.find("code_seed").unwrap();
        assert_eq!(
            seed_query_from_flat_opts(&code_flat, at, at + "code_seed".len(), true, 100),
            Some("code_seed".to_string())
        );

        let html_path = Document::raw_html_path(&marklore_core::edit::TextPath::top(2), 0);
        let html_flat = doc.flat(&html_path).unwrap();
        assert_eq!(
            seed_query_from_flat_opts(&html_flat, 0, html_flat.text.len(), true, 100),
            Some("HtmlSeedWord".to_string())
        );

        // Whitespace trimming, CR rejection, and UTF-16 length limits.
        let ws = Flat::from_code("  hello  ");
        assert_eq!(seed_query_from_flat_opts(&ws, 0, ws.text.len(), true, 100), Some("hello".to_string()));
        assert_eq!(seed_query_from_flat_opts(&ws, 0, ws.text.len(), false, 100), Some("  hello  ".to_string()));
        let cr = Flat::from_code("a\rb");
        assert_eq!(seed_query_from_flat_opts(&cr, 0, cr.text.len(), true, 100), None);
        let emoji = Flat::from_code(&"😀".repeat(51)); // 102 UTF-16 code units
        assert_eq!(seed_query_from_flat_opts(&emoji, 0, emoji.text.len(), true, 100), None);
        assert_eq!(seed_query_from_flat_opts(&emoji, 0, emoji.text.len(), true, 200), Some("😀".repeat(51)));
    }

    #[test]
    fn find_matches_inside_folded_details_and_reveal_folds_opens_enclosing() {
        let src = concat!(
            "<details>\n<summary>TopSum</summary>\n\nTOP_HIT\n\n</details>\n\n",
            "> <details>\n> <summary>QuoteSum</summary>\n>\n> QUOTE_HIT\n>\n> </details>\n\n",
            "- <details>\n  <summary>List1Sum</summary>\n\n  LIST1_HIT\n\n  </details>\n\n",
            "- outer\n  - inner\n\n    <details>\n    <summary>List2Sum</summary>\n\n    LIST2_HIT\n\n    </details>\n\n",
            "<details>\n<summary>OuterSum</summary>\n\n<details>\n<summary>InnerSum</summary>\n\nNESTED_HIT\n\n</details>\n\n</details>\n",
        );
        for query in ["TOP_HIT", "QUOTE_HIT", "LIST1_HIT", "LIST2_HIT", "NESTED_HIT"] {
            let mut doc = Document::open(src);
            let mut idx = FindIndex::new(1, doc.blocks.len());
            let (hits, _) = search_document(&doc, 1, &mut idx, query, false);
            assert_eq!(hits.len(), 1, "query={query}");
            let path = hits[0].path();
            assert!(doc.is_folded_away(path), "expected folded before reveal for {query}");
            assert!(!crate::links::enclosing_details_paths(path).is_empty());
            assert!(doc.reveal_folds(path), "expected reveal_folds=true for {query}");
            assert!(!doc.is_folded_away(path), "expected visible after reveal for {query}");
        }

        // Summary match in a top-level fold leaves it closed; summary match in a nested fold opens only the outer fold.
        let mut doc = Document::open(src);
        let mut idx = FindIndex::new(1, doc.blocks.len());
        let (top_sum, _) = search_document(&doc, 1, &mut idx, "TopSum", false);
        assert!(!doc.reveal_folds(top_sum[0].path()));
        assert!(doc.fold(&marklore_core::edit::TextPath::top(0)).unwrap().folded);

        let (inner_sum, _) = search_document(&doc, 1, &mut idx, "InnerSum", false);
        assert!(doc.reveal_folds(inner_sum[0].path()));
        let outer_block = inner_sum[0].path().block;
        assert!(!doc.fold(&marklore_core::edit::TextPath::top(outer_block)).unwrap().folded);
        assert!(
            doc.fold(&marklore_core::edit::TextPath {
                block: outer_block,
                steps: vec![marklore_core::edit::Step::Details(1)],
                cell: None,
            })
            .unwrap()
            .folded
        );
    }

    #[cfg(all(windows, feature = "shot"))]
    #[test]
    fn moving_the_caret_or_finishing_text_releases_the_windows_preedit() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let field = cx.new(|cx| FindInput::new_inner("field".into(), "FindInput", "".into(), false, None, None, cx));
            field.update(cx, |input, cx| {
                // A headless window has no IME. The empty handle cannot match a live composition.
                for action in ["click", "replace", "unmark", "result"] {
                    input.set_text("ni", cx);
                    input.marked = Some(0..2);
                    input.native_preedit = Some(Default::default());
                    match action {
                        "click" => input.on_down(&MouseDownEvent { click_count: 1, ..Default::default() }, window, cx),
                        "replace" => input.set_text("new", cx),
                        "unmark" => input.unmark_text(window, cx),
                        _ => input.replace_text_in_range(None, "你", window, cx),
                    }
                    assert!(input.marked.is_none() && input.native_preedit.is_none(), "{action}");
                    if action == "click" {
                        assert_eq!(input.committed_text(), "ni");
                    }
                }
            });
        });
        cx.run_until_parked();
    }

    #[test]
    fn find_input_ime_defers_changed_until_commit_clear_or_cancel() {
        let mut text = String::new();
        let mut sel = 0..0;
        let mut reversed = false;
        let mut marked = None;

        // Active pinyin composition suppresses Changed and keeps committed_input_text empty.
        assert!(!ime_replace_and_mark(
            &mut text,
            &mut sel,
            &mut reversed,
            &mut marked,
            None,
            "zh",
            None,
        ));
        assert_eq!(text, "zh");
        assert_eq!(marked, Some(0..2));
        assert_eq!(committed_input_text(&text, &marked), "");

        assert!(!ime_replace_and_mark(
            &mut text,
            &mut sel,
            &mut reversed,
            &mut marked,
            None,
            "zhong",
            None,
        ));
        assert_eq!(text, "zhong");
        assert_eq!(marked, Some(0..5));
        assert_eq!(committed_input_text(&text, &marked), "");

        // Commit replaces marked text, clears marked, and emits Changed.
        assert!(ime_replace_commit(
            &mut text,
            &mut sel,
            &mut reversed,
            &mut marked,
            None,
            "中文",
        ));
        assert_eq!(text, "中文");
        assert_eq!(marked, None);
        assert_eq!(sel, 6..6);
        assert_eq!(committed_input_text(&text, &marked), "中文");

        // Second composition after committed prefix: committed_input_text preserves prefix only.
        assert!(!ime_replace_and_mark(
            &mut text,
            &mut sel,
            &mut reversed,
            &mut marked,
            None,
            "pinyin",
            None,
        ));
        assert_eq!(text, "中文pinyin");
        assert_eq!(marked, Some(6..12));
        assert_eq!(committed_input_text(&text, &marked), "中文");

        // Esc during composition cancels composition only and triggers Changed on remaining text.
        assert_eq!(
            ime_cancel(&mut text, &mut sel, &mut reversed, &mut marked),
            FindInputEvent::Changed
        );
        assert_eq!(text, "中文");
        assert_eq!(marked, None);
        assert_eq!(sel, 6..6);

        // Esc when not composing cancels/closes the bar.
        assert_eq!(
            ime_cancel(&mut text, &mut sel, &mut reversed, &mut marked),
            FindInputEvent::Cancel
        );

        // Clearing composition via empty marked update runs search on remaining text.
        assert!(!ime_replace_and_mark(
            &mut text,
            &mut sel,
            &mut reversed,
            &mut marked,
            None,
            "abc",
            None,
        ));
        assert!(ime_replace_and_mark(
            &mut text,
            &mut sel,
            &mut reversed,
            &mut marked,
            None,
            "",
            None,
        ));
        assert_eq!(text, "中文");
        assert_eq!(marked, None);

        // Unmarking commits existing marked text once.
        assert!(!ime_replace_and_mark(
            &mut text,
            &mut sel,
            &mut reversed,
            &mut marked,
            None,
            "词",
            None,
        ));
        assert!(ime_unmark(&mut marked));
        assert!(!ime_unmark(&mut marked));
        assert_eq!(committed_input_text(&text, &marked), "中文词");

        // Enter / Shift+Enter during active preedit ("nihao") consumes the key without emitting Submit.
        assert!(!ime_replace_and_mark(&mut text, &mut sel, &mut reversed, &mut marked, None, "nihao", None));
        assert!(ime_submit_consumes_key(&marked));
        assert!(ime_replace_commit(&mut text, &mut sel, &mut reversed, &mut marked, None, "你好"));
        assert!(!ime_submit_consumes_key(&marked));
        assert_eq!(text, "中文词你好");
    }

    #[test]
    fn find_bar_stops_and_step_cover_all_controls_in_edit_read_and_diff() {
        use FindBarFocus::*;

        // Edit mode, replace closed: Expand, Query, Case, Word, Regex, Prev, Next, Close.
        let edit_closed = find_bar_stops(false, true, false, true);
        assert_eq!(edit_closed, vec![Expand, Query, Case, Word, Regex, Prev, Next, Close]);
        assert_eq!(step_find_focus(&edit_closed, Some(Query), true), Some(Case));
        assert_eq!(step_find_focus(&edit_closed, Some(Query), false), Some(Expand));
        assert_eq!(step_find_focus(&edit_closed, Some(Close), true), Some(Expand));
        assert_eq!(step_find_focus(&edit_closed, Some(Expand), false), Some(Close));

        // Edit mode, replace open & enabled: adds Replace, ReplaceOne, ReplaceAll.
        let edit_open = find_bar_stops(false, true, true, false);
        assert_eq!(
            edit_open,
            vec![Expand, Query, Case, Word, Regex, Prev, Next, Close, Replace, ReplaceOne, ReplaceAll]
        );
        assert_eq!(step_find_focus(&edit_open, Some(Close), true), Some(Replace));
        assert_eq!(step_find_focus(&edit_open, Some(Replace), true), Some(ReplaceOne));
        assert_eq!(step_find_focus(&edit_open, Some(ReplaceAll), true), Some(Expand));

        // Edit mode, replace open & disabled: stops at Replace (skips disabled ReplaceOne/ReplaceAll).
        let edit_disabled = find_bar_stops(false, true, true, true);
        assert_eq!(
            edit_disabled,
            vec![Expand, Query, Case, Word, Regex, Prev, Next, Close, Replace]
        );
        assert_eq!(step_find_focus(&edit_disabled, Some(Replace), true), Some(Expand));

        // Read mode: Query, Prev, Next, Source, Close (no Case/Word/Regex/Expand/Replace).
        let read_stops = find_bar_stops(true, false, false, true);
        assert_eq!(read_stops, vec![Query, Prev, Next, Source, Close]);
        assert_eq!(step_find_focus(&read_stops, Some(Next), true), Some(Source));
        assert_eq!(step_find_focus(&read_stops, Some(Source), true), Some(Close));
        assert_eq!(step_find_focus(&read_stops, Some(Query), false), Some(Close));

        // Diff mode (!is_read, !can_replace): includes Case/Word/Regex, omits Expand/Source/Replace.
        let diff_stops = find_bar_stops(false, false, false, true);
        assert_eq!(diff_stops, vec![Query, Case, Word, Regex, Prev, Next, Close]);
    }

    #[test]
    fn incremental_visible_scan_matches_subset_and_invalidates_offscreen_in_o1() {
        let doc = Document::open("alpha one\n\nbeta\n\nalpha two\n\nalpha three\n");
        let q = crate::find_replace::CompiledQuery::compile("alpha", Default::default());
        let mut full_idx = FindIndex::new(1, doc.blocks.len());
        let (full_matches, _) = search_document_with(&doc, 1, &mut full_idx, &q, MAX_MATCHES);
        assert_eq!(full_matches.len(), 3);

        // Visible slice only scans blocks 0..2 (misses block 3).
        let mut vis_idx = FindIndex::new(1, doc.blocks.len());
        let (vis_matches, _) = search_blocks_with(&doc, 1, &mut vis_idx, 0..2, &q, MAX_MATCHES);
        assert_eq!(vis_matches.len(), 1);
        assert_eq!(vis_matches[0], full_matches[0]);

        let mut hits = incremental::BlockHitMaps::new();
        let changed = hits.apply_full_matches(&[0, 1], &full_matches, Some(0));
        assert_eq!(changed, vec![0]);
        assert!(!hits.text_hits_for(&TextPath::top(3)).is_empty());

        // Visible-only typing update invalidates off-screen block 3 immediately.
        let changed2 = hits.apply_visible_matches(&[0, 1], &vis_matches, Some(0));
        assert!(changed2.is_empty());
        assert!(hits.text_hits_for(&TextPath::top(3)).is_empty());
        assert_eq!(hits.text_hits_for(&TextPath::top(0)).len(), 1);

        // Settle restores full hits; unchanged visible blocks report empty diff.
        let changed_settle = hits.apply_full_matches(&[0, 1], &full_matches, Some(0));
        assert!(changed_settle.is_empty());
        assert_eq!(hits.text_hits_for(&TextPath::top(3)).len(), 1);
    }

    #[test]
    fn source_visible_window_respects_cjk_char_boundaries() {
        let s = "中文段落".repeat(8000);
        let win = incremental::source_visible_window(&s, 15001);
        assert!(s.is_char_boundary(win.start));
        assert!(s.is_char_boundary(win.end));
        assert!(win.start < 15001 && win.end > 15001);
    }

    /// A new-entry input held read-only while its create waits keeps the name
    /// it submitted: typing, pasting or deleting changes nothing, so a create
    /// that succeeds never closes over text typed after submitting. Once
    /// editable again (after a refusal) edits apply as usual.
    #[test]
    fn read_only_input_keeps_the_submitted_name() {
        let (mut text, mut sel, mut reversed) = ("Page".to_string(), 4..4, false);
        assert!(!input_replace(&mut text, &mut sel, &mut reversed, true, 4..4, "s"));
        assert!(!input_replace(&mut text, &mut sel, &mut reversed, true, 0..4, ""));
        assert_eq!((text.as_str(), sel.clone()), ("Page", 4..4));
        assert!(input_replace(&mut text, &mut sel, &mut reversed, false, 4..4, "s\nx"));
        assert_eq!((text.as_str(), sel), ("Pages x", 7..7));
    }

    #[test]
    fn pin_unicode_and_mixed_case_hit_byte_offsets_and_toggles() {
        use crate::find_replace::{CompiledQuery, FindOptions};

        let md = "# Äpfel & Alpha\n\n中文 ÄPFEL、äpfel_2 与 äpfel 测试，以及 **AlPhA** 链接 [äpfel](https://ex.com)。\n";
        let doc = Document::open(md);
        let f0 = doc.flat(&TextPath::top(0)).unwrap();
        let f1 = doc.flat(&TextPath::top(1)).unwrap();
        assert_eq!(&f0.text[0..6], "Äpfel");
        assert_eq!(&f0.text[9..14], "Alpha");
        assert_eq!(&f1.text[7..13], "ÄPFEL");
        assert_eq!(&f1.text[16..24], "äpfel_2");
        assert_eq!(&f1.text[29..35], "äpfel");
        assert_eq!(&f1.text[36..42], "测试");
        assert_eq!(&f1.text[52..57], "AlPhA");
        assert_eq!(&f1.text[65..71], "äpfel");

        let collect = |query: &str, opts: FindOptions| -> Vec<(usize, Range<usize>)> {
            let compiled = CompiledQuery::compile(query, opts);
            let mut idx = FindIndex::new(1, doc.blocks.len());
            let (hits, capped) = search_document_with(&doc, 1, &mut idx, &compiled, MAX_MATCHES);
            assert!(!capped);
            hits.into_iter()
                .map(|m| match m.loc {
                    MatchLocation::Text { path, flat_range, spans } => {
                        assert_eq!(path, TextPath::top(m.block));
                        assert_eq!(spans, vec![HitSpan::Flat(flat_range.clone())]);
                        (m.block, flat_range)
                    }
                    MatchLocation::Raw { .. } => panic!("unexpected raw match"),
                })
                .collect()
        };

        assert_eq!(
            collect("ÄpFeL", FindOptions::default()),
            vec![(0, 0..6), (1, 7..13), (1, 16..22), (1, 29..35), (1, 65..71)]
        );
        assert_eq!(
            collect("Äpfel", FindOptions { case_sensitive: true, ..Default::default() }),
            vec![(0, 0..6)]
        );
        assert_eq!(
            collect("äpfel", FindOptions { case_sensitive: true, ..Default::default() }),
            vec![(1, 16..22), (1, 29..35), (1, 65..71)]
        );
        assert_eq!(
            collect("ÄpFeL", FindOptions { whole_word: true, ..Default::default() }),
            vec![(0, 0..6), (1, 7..13), (1, 29..35), (1, 65..71)]
        );
        assert_eq!(
            collect("aLpHa", FindOptions::default()),
            vec![(0, 9..14), (1, 52..57)]
        );
        assert_eq!(
            collect("测试", FindOptions::default()),
            vec![(1, 36..42)]
        );
        assert_eq!(
            collect(
                r"(äpfel|alpha)",
                FindOptions { whole_word: true, regex: true, ..Default::default() }
            ),
            vec![(0, 0..6), (0, 9..14), (1, 7..13), (1, 29..35), (1, 52..57), (1, 65..71)]
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_find_bar_live_cycling_toggles_replace_ime_and_escape() {
        use gpui::{EntityInputHandler as _, Focusable as _, size};
        use std::path::PathBuf;

        struct Host(gpui::Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }

        let md = "# Äpfel & Alpha\n\n中文 ÄPFEL、äpfel_2 与 äpfel 测试，以及 **AlPhA** 链接 [äpfel](https://ex.com)。\n";
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::modes::bind_keys(cx);
            crate::source::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let ed = crate::editor::state_tests::test_editor(PathBuf::from("/lib/find.md"), md, cx);
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();

        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                e.anchor = None;
                e.caret = Caret { path: TextPath::top(0), at: 0 };
                e.open_find(w, cx);
                e.find_input.update(cx, |f, cx| f.set_text("", cx));
                e.refresh_find(true, cx);
            });
        });
        vcx.run_until_parked();

        // 1. Mixed-case Unicode query + Enter / Shift+Enter cycling and wrap.
        vcx.update(|w, cx| {
            let inp = ed.read(cx).find_input.clone();
            inp.update(cx, |f, cx| f.replace_text_in_range(None, "ÄpFeL", w, cx));
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let f = e.find.as_ref().unwrap();
            let ranges: Vec<(usize, Range<usize>)> = f
                .matches
                .iter()
                .map(|m| match &m.loc {
                    MatchLocation::Text { flat_range, .. } => (m.block, flat_range.clone()),
                    MatchLocation::Raw { .. } => panic!("unexpected raw match"),
                })
                .collect();
            assert_eq!(ranges, vec![(0, 0..6), (1, 7..13), (1, 16..22), (1, 29..35), (1, 65..71)]);
            assert_eq!(f.current, Some(0));
        });

        for expected in [1, 2, 3, 4, 0] {
            vcx.simulate_keystrokes("enter");
            vcx.run_until_parked();
            assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().current), Some(expected));
        }
        for expected in [4, 3] {
            vcx.simulate_keystrokes("shift-enter");
            vcx.run_until_parked();
            assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().current), Some(expected));
        }

        // 2. Case, whole-word, and regex (valid + invalid) toggles.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.toggle_find_case(w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            let f = e.find.as_ref().unwrap();
            assert!(f.case_sensitive);
            assert_eq!(f.count(), 0);
            assert_eq!(f.current, None);
            assert!(e.find_input.read(cx).is_focused(w));
        });
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.toggle_find_case(w, cx)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.toggle_find_word(w, cx)));
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().count()), 4);

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.toggle_find_regex(w, cx));
            let inp = ed.read(cx).find_input.clone();
            inp.update(cx, |f, cx| {
                f.select_all_text(cx);
                f.replace_text_in_range(None, "[unclosed", w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let f = ed.read(cx).find.as_ref().unwrap();
            assert!(f.regex && f.invalid_regex);
            assert_eq!(f.count(), 0);
        });

        vcx.update(|w, cx| {
            let inp = ed.read(cx).find_input.clone();
            inp.update(cx, |f, cx| {
                f.select_all_text(cx);
                f.replace_text_in_range(None, r"(äpfel)_(\d)", w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let f = ed.read(cx).find.as_ref().unwrap();
            assert!(!f.invalid_regex);
            assert_eq!(f.count(), 1);
        });

        // 3. Replace (Enter in replace field, Shift+Enter backward step) and Replace-All.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.open_find_replace(w, cx));
            let rep = ed.read(cx).find.as_ref().unwrap().replace_input.clone();
            assert!(rep.read(cx).is_focused(w));
            rep.update(cx, |r, cx| r.replace_text_in_range(None, "果-$2", w, cx));
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().count()), 0);

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.toggle_find_regex(w, cx);
                e.toggle_find_word(w, cx);
                e.caret = Caret { path: TextPath::top(0), at: 0 };
            });
            let inp = ed.read(cx).find_input.clone();
            inp.update(cx, |f, cx| {
                f.select_all_text(cx);
                f.replace_text_in_range(None, "ÄpFeL", w, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().count()), 4);

        vcx.update(|w, cx| {
            let rep = ed.read(cx).find.as_ref().unwrap().replace_input.clone();
            let focus = rep.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
            rep.update(cx, |r, cx| {
                r.select_all_text(cx);
                r.replace_text_in_range(None, "苹果", w, cx);
            });
        });
        vcx.run_until_parked();
        // Shift+Enter inside replace_input wraps backward to the link hit (index 3), Enter replaces it.
        vcx.simulate_keystrokes("shift-enter");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().current), Some(3));
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().count()), 3);

        vcx.simulate_keystrokes("ctrl-alt-enter");
        vcx.run_until_parked();
        let expected_after_edit =
            "# 苹果 & Alpha\n\n中文 苹果、果-2 与 苹果 测试，以及 **AlPhA** 链接 [苹果](https://ex.com)。\n";
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.find.as_ref().unwrap().count(), 0);
            assert_eq!(e.doc.save(), expected_after_edit);
        });

        // 4. IME composition (committed vs marked text) in query and replace fields.
        vcx.update(|w, cx| {
            let inp = ed.read(cx).find_input.clone();
            let focus = inp.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
            inp.update(cx, |f, cx| {
                f.select_all_text(cx);
                f.replace_text_in_range(None, "Alpha", w, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().count()), 2);

        vcx.update(|w, cx| {
            let inp = ed.read(cx).find_input.clone();
            inp.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "nihao", None, w, cx));
            ed.update(cx, |e, cx| {
                e.replace_current_find(w, cx);
                e.replace_all_find(w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            let inp = e.find_input.read(cx);
            assert_eq!(inp.text, "Alphanihao");
            assert_eq!(inp.marked, Some(5..10));
            assert_eq!(inp.committed_text(), "Alpha");
            assert_eq!(e.find.as_ref().unwrap().count(), 2);
            assert_eq!(e.doc.save(), expected_after_edit);
            assert!(inp.is_focused(w));
        });
        // Escape during composition cancels only preedit, keeping the bar open and committed query active.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.find.is_some());
            assert_eq!(e.find_input.read(cx).text, "Alpha");
            assert_eq!(e.find_input.read(cx).marked, None);
            assert_eq!(e.find.as_ref().unwrap().count(), 2);
            assert!(e.find_input.read(cx).is_focused(w));
        });

        vcx.update(|w, cx| {
            let rep = ed.read(cx).find.as_ref().unwrap().replace_input.clone();
            let focus = rep.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
            rep.update(cx, |r, cx| r.replace_and_mark_text_in_range(None, "zhong", None, w, cx));
            ed.update(cx, |e, cx| {
                e.replace_current_find(w, cx);
                e.replace_all_find(w, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).doc.save()), expected_after_edit);
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| ed.read(cx).find.is_some()));

        // 5. Escape closes find bar, selects navigated hit, and returns focus to Editor / SourceView.
        vcx.update(|w, cx| {
            let focus = ed.read(cx).find_input.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
        });
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().current), Some(1));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.find.is_none());
            assert!(e.focus.is_focused(w));
            let a = e.anchor.as_ref().unwrap();
            assert_eq!(a.path, TextPath::top(1));
            assert_eq!(&e.doc.flat(&a.path).unwrap().text[a.at..e.caret.at], "AlPhA");
        });

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Source, w, cx);
                if let Some(src) = &e.modes.source {
                    src.update(cx, |s, cx| s.select_range_quiet(0, 0, cx));
                }
                e.open_find_replace(w, cx);
                e.find_input.update(cx, |f, cx| f.set_text("", cx));
                e.refresh_find(true, cx);
            });
            let inp = ed.read(cx).find_input.clone();
            let focus = inp.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
            inp.update(cx, |f, cx| f.replace_text_in_range(None, "aLpHa", w, cx));
        });
        vcx.run_until_parked();
        let src_hit0 = expected_after_edit.find("Alpha").unwrap();
        let src_hit1 = expected_after_edit.find("AlPhA").unwrap();
        vcx.update(|_, cx| {
            let f = ed.read(cx).find.as_ref().unwrap();
            assert_eq!(
                f.source.as_ref().map(|v| v.as_slice()),
                Some([src_hit0..src_hit0 + 5, src_hit1..src_hit1 + 5].as_slice())
            );
            assert_eq!(f.current, Some(0));
        });
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).find.as_ref().unwrap().current), Some(1));

        vcx.update(|w, cx| {
            let rep = ed.read(cx).find.as_ref().unwrap().replace_input.clone();
            let focus = rep.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
            rep.update(cx, |r, cx| {
                r.select_all_text(cx);
                r.replace_text_in_range(None, "Beta", w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.find.as_ref().unwrap().count(), 1);
            assert!(e.modes.source.as_ref().unwrap().read(cx).text().contains("**Beta**"));
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.find.is_none());
            let src = e.modes.source.as_ref().unwrap().read(cx);
            assert!(src.focus.is_focused(w));
            assert_eq!(src.buf.sel(), src_hit0..src_hit0 + 5);
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_find_bar_field_geometry() {
        use crate::shell_style::ChromeInsets;
        use gpui::size;
        use std::path::PathBuf;

        struct Host(gpui::Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::modes::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let ed = crate::editor::state_tests::test_editor(
                PathBuf::from("/lib/geom.md"),
                "# Title\n\nBody paragraph.\n",
                cx,
            );
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();

        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        let settle = |vcx: &mut gpui::VisualTestContext| {
            vcx.run_until_parked();
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        };

        // 1. Edit mode, replace closed: 200×28 field box (182×20 inner input), 36 px bar height.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                e.open_find(w, cx);
            });
        });
        settle(&mut *vcx);
        let (bar_closed, q_closed) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            (
                e.find_bar_bounds().expect("find bar painted"),
                e.find_input.read(cx).bounds_for_script().expect("find input painted"),
            )
        });
        assert_eq!(f32::from(bar_closed.origin.y), 8.0);
        assert_eq!(1000.0 - f32::from(bar_closed.origin.x + bar_closed.size.width), 12.0);
        assert_eq!(f32::from(bar_closed.size.height), 36.0);
        assert_eq!(f32::from(q_closed.size.width), 182.0);
        assert_eq!(f32::from(q_closed.size.height), 20.0);
        assert_eq!(f32::from(q_closed.origin.x - bar_closed.origin.x), 41.0);
        assert_eq!(f32::from(q_closed.origin.y - bar_closed.origin.y), 8.0);

        // 2. Edit mode, replace open: query stays put; replace field aligns at same x, +32 px y.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_find_replace(w, cx)));
        settle(&mut *vcx);
        let (bar_open, q_open, r_open) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            (
                e.find_bar_bounds().unwrap(),
                e.find_input.read(cx).bounds_for_script().unwrap(),
                e.find.as_ref().unwrap().replace_input.read(cx).bounds_for_script().unwrap(),
            )
        });
        assert_eq!(bar_open.origin, bar_closed.origin);
        assert_eq!(bar_open.size.width, bar_closed.size.width);
        assert_eq!(f32::from(bar_open.size.height), 68.0);
        assert_eq!(q_open, q_closed);
        assert_eq!(r_open.origin.x, q_open.origin.x);
        assert_eq!(r_open.size, q_open.size);
        assert_eq!(f32::from(r_open.origin.y - q_open.origin.y), 32.0);

        // 3. Narrow clearance between overlay docks shrinks both fields to 64 px box (46 px inner).
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.chrome_insets.set(ChromeInsets {
                    left_overlay_w: 212.0,
                    right_overlay_w: 212.0,
                    editor_w: 760.0,
                    ..Default::default()
                });
                cx.notify();
            });
        });
        settle(&mut *vcx);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let q = e.find_input.read(cx).bounds_for_script().unwrap();
            let r = e.find.as_ref().unwrap().replace_input.read(cx).bounds_for_script().unwrap();
            assert_eq!(f32::from(q.size.width), 46.0);
            assert_eq!(f32::from(q.size.height), 20.0);
            assert_eq!(r.origin.x, q.origin.x);
            assert_eq!(r.size, q.size);
        });

        // 4. Read mode omits the 24 px expand toggle (+4 px gap), placing query inner at +13 px from the bar's left edge.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.chrome_insets.set(ChromeInsets::default());
                e.set_mode(crate::modes::Mode::Read, w, cx);
                e.open_find(w, cx);
            });
        });
        settle(&mut *vcx);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let bar = e.find_bar_bounds().unwrap();
            let q = e.find_input.read(cx).bounds_for_script().unwrap();
            assert_eq!(f32::from(bar.size.height), 36.0);
            assert_eq!(f32::from(q.size.width), 182.0);
            assert_eq!(f32::from(q.size.height), 20.0);
            assert_eq!(f32::from(q.origin.x - bar.origin.x), 13.0);
        });
    }

    /// Closing the bar selects the match stepped to, unless the caret was moved or
    /// text typed in the source since: then both the caret and the page stay.
    #[cfg(feature = "shot")]
    #[test]
    fn closing_the_bar_leaves_a_caret_moved_in_the_source_where_it_is() {
        use gpui::{EntityInputHandler as _, VisualTestContext};

        let text: String = (0..200).map(|i| format!("line {i} needle\n\n")).collect();
        let far = text.find("line 150 ").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let style = crate::editor::state_tests::test_style();
            Editor::from_text("find.md".into(), text.as_str().into(), None, style, "test", 18, Default::default(), cx)
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Source, w, cx)));
        vcx.run_until_parked();
        let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
        // The caret comes into view over several frames.
        let settle = |vcx: &mut VisualTestContext| {
            for _ in 0..10 {
                vcx.update(|w, _| w.refresh());
                vcx.run_until_parked();
            }
        };
        let place = |vcx: &mut VisualTestContext| src.read_with(vcx, |s, _| (s.buf.sel(), s.top_line()));
        let step = |vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.reveal_find_match_at("needle", None, w, cx);
                    e.step_find(true, w, cx);
                })
            });
            settle(vcx);
        };
        let close = |vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_find(w, cx)));
            settle(vcx);
        };

        step(&mut *vcx);
        close(&mut *vcx);
        let second = text.match_indices("needle").nth(1).unwrap().0;
        assert_eq!(place(&mut *vcx).0, second..second + "needle".len());

        for what in ["moved", "typed", "undone"] {
            step(&mut *vcx);
            vcx.update(|w, cx| {
                src.update(cx, |s, cx| match what {
                    "moved" => s.go(far, false, cx),
                    "typed" => s.replace_text_in_range(None, "new ", w, cx),
                    _ => s.edit_history(false, None, cx),
                })
            });
            settle(&mut *vcx);
            let here = place(&mut *vcx);
            let caret = if what == "typed" { far + "new ".len() } else { far };
            assert_eq!(here.0, caret..caret, "{what}");
            close(&mut *vcx);
            assert_eq!(place(&mut *vcx), here, "{what}");
        }
    }

    /// A step in another note's find bar leaves the page of this one's source
    /// where it is, also while this one's bar is open.
    #[cfg(feature = "shot")]
    #[test]
    fn a_step_in_another_notes_find_bar_leaves_the_source_where_it_is() {
        use gpui::{AppContext as _, VisualTestContext};

        let text: String = (0..200).map(|i| format!("line {i} needle\n\n")).collect();
        let far = text.find("line 150 ").unwrap();
        let note = |cx: &mut gpui::Context<Editor>| {
            let style = crate::editor::state_tests::test_style();
            Editor::from_text("find.md".into(), text.as_str().into(), None, style, "test", 18, Default::default(), cx)
        };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| note(cx));
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        let other = vcx.new(note);
        let step = |ed: &gpui::Entity<Editor>, vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Source, w, cx);
                    e.reveal_find_match_at("needle", None, w, cx);
                    e.step_find(true, w, cx);
                    assert!(e.find.as_ref().is_some_and(|f| f.source.is_some()));
                })
            });
            for _ in 0..10 {
                vcx.update(|w, _| w.refresh());
                vcx.run_until_parked();
            }
        };
        step(&ed, &mut *vcx);
        let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
        src.update(vcx, |s, cx| s.go(far, false, cx));
        for _ in 0..10 {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
        let here = src.read_with(vcx, |s, _| s.top_line());
        assert!(here > 200, "the caret's line is in view: {here}");
        step(&other, &mut *vcx);
        assert_eq!(src.read_with(vcx, |s, _| s.top_line()), here);
    }

    /// The open bar keeps its text and the keyboard when the note changes between
    /// reading, editing and the split, and finds in the view then shown.
    #[cfg(feature = "shot")]
    #[test]
    fn the_open_bar_finds_in_the_view_now_shown() {
        use crate::modes::Mode;
        use gpui::VisualTestContext;

        // "alpha" twice in the text shown (once by case), three times by case in the source.
        let text = "# alpha\n\nsee [note](alpha.md \"alpha\") and Alpha\n";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let style = crate::editor::state_tests::test_style();
            Editor::from_text("find.md".into(), text.into(), None, style, "test", 18, Default::default(), cx)
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        let mode = |want: Mode, vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(want, w, cx)));
            vcx.run_until_parked();
        };
        let split = |on: bool, vcx: &mut VisualTestContext| {
            let mut s = crate::settings::current();
            s.edit_split = on;
            crate::settings::set(s);
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.apply_edit_split_settings(w, cx)));
            vcx.run_until_parked();
        };
        let find_in_source = |vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    let focus = e.modes.source.as_ref().unwrap().read(cx).focus.clone();
                    w.focus(&focus, cx);
                    e.open_find(w, cx);
                })
            });
            vcx.run_until_parked();
        };
        // The bar as `count` matches, in the source or in the text shown.
        let bar = |count: usize, in_source: bool, vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| {
                let e = ed.read(cx);
                let f = e.find.as_ref().unwrap();
                assert_eq!(e.find_input.read(cx).text, "alpha");
                assert!(e.find_input.read(cx).is_focused(w));
                assert_eq!((f.count(), f.source.is_some()), (count, in_source));
                assert_eq!(e.find_text_hits(&TextPath::top(0)).len(), usize::from(!in_source));
                let was = f.current.unwrap();
                ed.update(cx, |e, cx| e.step_find(true, w, cx));
                assert_eq!(ed.read(cx).find.as_ref().unwrap().current, Some((was + 1) % count));
            });
        };

        mode(Mode::Edit, &mut *vcx);
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.reveal_find_match_at("alpha", None, w, cx);
                e.toggle_find_case(w, cx);
            })
        });
        bar(1, false, &mut *vcx);
        // Reading has no switch for case and finds both.
        mode(Mode::Read, &mut *vcx);
        bar(2, false, &mut *vcx);
        mode(Mode::Edit, &mut *vcx);
        bar(1, false, &mut *vcx);

        split(true, &mut *vcx);
        bar(1, false, &mut *vcx);
        find_in_source(&mut *vcx);
        bar(3, true, &mut *vcx);
        mode(Mode::Read, &mut *vcx);
        bar(2, false, &mut *vcx);
        mode(Mode::Edit, &mut *vcx);
        bar(1, false, &mut *vcx);
        find_in_source(&mut *vcx);
        split(false, &mut *vcx);
        bar(1, false, &mut *vcx);
    }

    /// Every field that hands its text to a host (insert form, code language): the host
    /// reads the field, which must not happen while the field handles the key.
    #[cfg(feature = "shot")]
    #[test]
    fn ctrl_s_in_a_hosted_field_hands_over_the_text_and_then_saves() {
        use gpui::prelude::*;
        use gpui::{Context, Entity, Window, div};
        use std::cell::RefCell;
        use std::rc::Rc;

        type Steps = Rc<RefCell<Vec<String>>>;
        struct Host(Entity<FindInput>, Steps);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let steps = self.1.clone();
                div()
                    .size_full()
                    .on_action(move |_: &crate::editor::Save, _, _| steps.borrow_mut().push("save".into()))
                    .child(self.0.clone())
            }
        }

        let mut cx = gpui::TestAppContext::single();
        cx.update(crate::find::bind_keys);
        let steps = Steps::default();
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let handed = steps.clone();
            let input = cx.new(|cx| {
                let field: gpui::WeakEntity<FindInput> = cx.weak_entity();
                let on_event = move |ev: FindInputEvent, _: &mut Window, cx: &mut gpui::App| {
                    if ev == FindInputEvent::Submit {
                        handed.borrow_mut().push(field.upgrade().unwrap().read(cx).text.clone());
                    }
                };
                FindInput::new_inner("hosted".into(), "LinkInput", "".into(), false, None, Some(Rc::new(on_event)), cx)
            });
            Host(input, steps.clone())
        });
        vcx.update(|window, cx| {
            let input = host.read(cx).0.clone();
            input.update(cx, |f, cx| f.set_text("typed", cx));
            window.focus(&input.read(cx).focus_handle(cx), cx);
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("ctrl-s");
        vcx.run_until_parked();
        assert_eq!(*steps.borrow(), ["typed", "save"]);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn focused_find_input_updates_height_live_when_ui_size_changes() {
        use gpui::{Context, Entity, Focusable, Window, div};

        struct Host(Entity<FindInput>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }

        let mut s = crate::settings::current();
        s.ui_size = 12;
        crate::settings::set(s.clone());
        let mut cx = gpui::TestAppContext::single();
        cx.update(crate::find::bind_keys);
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let input = cx.new(|cx| {
                FindInput::new_inner("live-size".into(), "LinkInput", "".into(), false, None, None, cx)
            });
            Host(input)
        });
        vcx.update(|window, cx| {
            let input = host.read(cx).0.clone();
            window.focus(&input.read(cx).focus_handle(cx), cx);
        });
        vcx.run_until_parked();
        let h12 = vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let input = host.read(cx).0.read(cx);
            assert!(input.is_focused(window));
            f32::from(input.bounds_for_script().unwrap().size.height)
        });
        assert_eq!(h12, crate::shell_style::ui_scale_for(12).md.line_height);

        s.ui_size = 16;
        crate::settings::set(s);
        vcx.update(|window, cx| {
            let input = host.read(cx).0.clone();
            input.update(cx, |_, cx| cx.notify());
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let h16 = vcx.update(|window, cx| {
            let input = host.read(cx).0.read(cx);
            assert!(input.is_focused(window));
            f32::from(input.bounds_for_script().unwrap().size.height)
        });
        assert_eq!(h16, crate::shell_style::ui_scale_for(16).md.line_height);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn narrow_find_bar_fits_counts_errors_and_source_button_in_zh_and_en() {
        use crate::shell_style::{
            ChromeInsets, chrome_text_width, find_bar_chrome_w, find_count_w_for, layout,
            left_toggle_clearance, right_toggle_clearance, space, ui_scale_for,
        };
        use marklore_core::i18n::{Lang, lang, set_lang, t};

        let prev_lang = lang();
        let prev_settings = crate::settings::current();
        let text = "needle ".repeat(5010);
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("find-narrow.md".into(), text, None, crate::editor::state_tests::test_style(), "test", 18, Default::default(), cx)
        });
        let settle = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
        };

        for language in [Lang::Zh, Lang::En] {
            set_lang(language);
            for ui_size in [10u16, 12, 16] {
                let mut s = prev_settings.clone();
                s.ui_size = ui_size;
                crate::settings::set(s);
                let ui = ui_scale_for(ui_size);
                let left_clear = left_toggle_clearance(1, ui);
                let right_clear = right_toggle_clearance(1, ui);
                let theme = crate::theme::current();
                for (mode, query, regex, expected_count) in [
                    (crate::modes::Mode::Edit, "needle", false, "1/5000+"),
                    (crate::modes::Mode::Edit, "zzzz_none", false, t("无结果")),
                    (crate::modes::Mode::Edit, "[invalid", true, t("正则有误")),
                    (crate::modes::Mode::Read, "needle", false, "1/5000+"),
                ] {
                    vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
                    vcx.update(|w, cx| {
                        ed.update(cx, |e, cx| {
                            e.chrome_insets.set(ChromeInsets {
                                left_toggle_clear: left_clear,
                                right_toggle_clear: right_clear,
                                editor_w: 1000.0,
                                ..Default::default()
                            });
                            e.set_mode(mode, w, cx);
                            e.open_find(w, cx);
                            if let Some(f) = &mut e.find {
                                f.regex = regex;
                            }
                            e.find_input.update(cx, |inp, cx| inp.set_text(query, cx));
                            e.refresh_find(true, cx);
                        });
                    });
                    settle(vcx);

                    let (count_text, chrome_w) = vcx.update(|w, cx| {
                        let e = ed.read(cx);
                        let ct = crate::find::incremental::find_count_text(e, cx);
                        let is_read_bar = e.modes.is_read();
                        let can_replace = e.find_can_replace();
                        let count_w = find_count_w_for(&ct, &ui, w, cx);
                        let source_text_w = if is_read_bar {
                            chrome_text_width(t("源码"), ui.sm, w, cx)
                        } else {
                            0.0
                        };
                        let cw = find_bar_chrome_w(&ui, is_read_bar, can_replace, theme, count_w, source_text_w);
                        (ct, cw)
                    });
                    assert_eq!(count_text, expected_count, "lang={language:?} ui={ui_size} mode={mode:?} q={query}");

                    let mid_w = (left_clear + right_clear + chrome_w + 120.0).ceil();
                    let crit_w = (left_clear + right_clear + chrome_w + layout::FIND_INPUT_MIN_W).ceil();
                    let narrow_w = crit_w - 40.0;
                    for (case, w_px) in [("shrinking", mid_w), ("critical", crit_w), ("narrower", narrow_w)] {
                        vcx.simulate_resize(gpui::size(px(w_px), px(700.0)));
                        vcx.update(|_, cx| {
                            ed.update(cx, |e, _| {
                                e.chrome_insets.set(ChromeInsets {
                                    left_toggle_clear: left_clear,
                                    right_toggle_clear: right_clear,
                                    editor_w: w_px,
                                    ..Default::default()
                                });
                            });
                        });
                        settle(vcx);
                        let (bar, inp_outer_w) = vcx.update(|_, cx| {
                            let e = ed.read(cx);
                            let bar = e.find_bar_bounds().expect("find bar painted");
                            let inp = e.find_input.read(cx).bounds_for_script().expect("find input painted");
                            // SearchField::floating_bar has S2 horizontal padding on both sides plus 1 px border each side.
                            (bar, f32::from(inp.size.width) + 2.0 * space::S2 + 2.0)
                        });
                        assert!(
                            f32::from(bar.origin.x + bar.size.width) <= w_px - right_clear + 0.5,
                            "{case} lang={language:?} ui={ui_size} mode={mode:?} q={query} w={w_px}: right edge {:?}",
                            bar.origin.x + bar.size.width
                        );
                        match case {
                            "shrinking" => {
                                let expected_in = w_px - left_clear - right_clear - chrome_w;
                                assert!(
                                    f32::from(bar.origin.x) >= left_clear - 0.5,
                                    "{case} left overlap: bar={bar:?} left_clear={left_clear}"
                                );
                                assert!(
                                    inp_outer_w > layout::FIND_INPUT_MIN_W && inp_outer_w < layout::FIND_INPUT_W,
                                    "{case} input width did not shrink: {inp_outer_w}"
                                );
                                assert!(
                                    (inp_outer_w - expected_in).abs() <= 1.5,
                                    "{case} input={inp_outer_w} expected={expected_in}"
                                );
                            }
                            "critical" => {
                                assert!(
                                    f32::from(bar.origin.x) >= left_clear - 0.5,
                                    "{case} left overlap: bar={bar:?} left_clear={left_clear}"
                                );
                                assert!(
                                    (inp_outer_w - layout::FIND_INPUT_MIN_W).abs() <= 1.5,
                                    "{case} input={inp_outer_w} expected={}",
                                    layout::FIND_INPUT_MIN_W
                                );
                            }
                            _ => {
                                assert!(
                                    f32::from(bar.origin.x) < left_clear,
                                    "{case} expected bar to cross left_clear={left_clear}: bar={bar:?}"
                                );
                                assert!(
                                    (inp_outer_w - layout::FIND_INPUT_MIN_W).abs() <= 1.5,
                                    "{case} input={inp_outer_w} expected={}",
                                    layout::FIND_INPUT_MIN_W
                                );
                            }
                        }
                    }
                }
            }
        }
        set_lang(prev_lang);
        crate::settings::set(prev_settings);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn editing_toolbar_clears_find_bar_in_light_and_dark_at_all_ui_sizes() {
        use crate::shell_style::ChromeInsets;
        use crate::theme::Theme;
        let prev_settings = crate::settings::current();
        let prev_theme = crate::theme::current();
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("tb-find.md".into(), "alpha beta\n".into(), None, crate::editor::state_tests::test_style(), "test", 18, Default::default(), cx)
        });
        let settle = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
        };

        for theme in [Theme::Light, Theme::Dark] {
            crate::theme::set(theme);
            for ui_size in [10u16, 12, 16] {
                let mut s = prev_settings.clone();
                s.ui_size = ui_size;
                crate::settings::set(s);
                for replace in [false, true] {
                    for width in [1200.0f32, 520.0] {
                        vcx.simulate_resize(gpui::size(px(width), px(700.0)));
                        vcx.update(|w, cx| {
                            ed.update(cx, |e, cx| {
                                e.chrome_insets.set(ChromeInsets { editor_w: width, ..Default::default() });
                                e.set_mode(crate::modes::Mode::Edit, w, cx);
                                if replace {
                                    e.open_find_replace(w, cx);
                                } else {
                                    e.open_find(w, cx);
                                    if e.find_replace_open() {
                                        e.toggle_find_replace(w, cx);
                                    }
                                }
                            });
                        });
                        settle(vcx);
                        let (bar, tb_top, painted_top) = vcx.update(|w, cx| {
                            let e = ed.read(cx);
                            let ui = crate::shell_style::ui_scale_for(ui_size);
                            let bar = e.find_bar_bounds().expect("find bar painted");
                            let tb_top = f32::from(bar.origin.y) + crate::shell_style::find_bar_height(&ui, replace, theme);
                            assert!(
                                e.toolbar_note_top(w) > tb_top,
                                "theme={theme:?} ui={ui_size} replace={replace} w={width}: note_top={} <= {tb_top}",
                                e.toolbar_note_top(w)
                            );
                            (bar, tb_top, e.toolbar_style_button_top())
                        });
                        assert!(
                            tb_top >= f32::from(bar.bottom()) - 0.5,
                            "theme={theme:?} ui={ui_size} replace={replace} w={width}: tb_top={tb_top} < bar_bottom={:?}",
                            bar.bottom()
                        );
                        let painted_top = painted_top.expect("toolbar style button painted");
                        assert!(
                            painted_top >= f32::from(bar.bottom()),
                            "theme={theme:?} ui={ui_size} replace={replace} w={width}: painted_top={painted_top} < bar_bottom={:?}",
                            bar.bottom()
                        );
                    }
                }
            }
        }
        crate::theme::set(prev_theme);
        crate::settings::set(prev_settings);
    }
}
