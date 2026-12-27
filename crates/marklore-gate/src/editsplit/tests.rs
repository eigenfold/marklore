#[cfg(test)]
mod suite {
    use super::super::*;
    use marklore_core::RawKind;

    /// Maps a byte offset in `text` to `(block_ix, fraction_within_block)`.
    pub fn source_to_block(doc: &Document, text: &str, byte: usize) -> (usize, f32) {
        let ranges = block_source_ranges(doc, text);
        if ranges.is_empty() {
            return (0, 0.0);
        }
        let byte = byte.min(text.len());
        let ix = ranges
            .iter()
            .rposition(|r| r.start <= byte)
            .unwrap_or(0);
        let r = &ranges[ix];
        let span = r.end.saturating_sub(r.start);
        let frac = if span == 0 {
            0.0
        } else {
            ((byte.saturating_sub(r.start)) as f32 / span as f32).clamp(0.0, 1.0)
        };
        (ix, frac)
    }

    /// Maps `(block_ix, fraction_within_block)` back to a UTF-8 byte boundary in `text`.
    pub fn block_to_source(doc: &Document, text: &str, block_ix: usize, fraction: f32) -> usize {
        let ranges = block_source_ranges(doc, text);
        if ranges.is_empty() {
            return 0;
        }
        let ix = block_ix.min(ranges.len() - 1);
        let r = &ranges[ix];
        let span = r.end.saturating_sub(r.start);
        let f = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let raw = r.start + ((span as f32) * f).round() as usize;
        floor_char_boundary(text, raw.clamp(r.start, r.end))
    }

    /// Maps a source byte range in `source_text` to a preview location.
    pub fn source_range_to_preview_location(
        doc: &Document,
        source_text: &str,
        src_range: Range<usize>,
    ) -> Option<PreviewLocation> {
        let ranges = block_source_ranges(doc, source_text);
        source_range_to_preview_location_with_ranges(doc, source_text, &ranges, src_range)
    }

    /// Maps a preview `(path, flat_range)` back to a byte range in `source_text`.
    pub fn preview_path_range_to_source_range(
        doc: &Document,
        source_text: &str,
        path: &TextPath,
        flat_range: Range<usize>,
    ) -> Option<Range<usize>> {
        let ranges = block_source_ranges(doc, source_text);
        preview_path_range_to_source_range_with_ranges(doc, source_text, &ranges, path, flat_range)
    }

    #[test]
    fn mode_pane_decision_table() {
        for is_diff in [false, true] {
            for mode in Mode::ALL {
                for rich_edit in [false, true] {
                    for edit_split in [false, true] {
                        for rich_ok in [false, true] {
                            let d = decide(mode, rich_edit, edit_split, rich_ok, is_diff);
                            if is_diff || mode != Mode::Edit {
                                assert!(!d.rich_active);
                                assert!(!d.source_pane_shown);
                                assert!(!d.blocked_toast);
                                assert!(!is_rich_target(d, ActivePane::Preview));
                                assert!(!is_rich_target(d, ActivePane::Source));
                            } else {
                                assert_eq!(d.rich_active, rich_edit && rich_ok);
                                assert_eq!(
                                    d.source_pane_shown,
                                    edit_split || !rich_edit || !rich_ok
                                );
                                assert_eq!(d.blocked_toast, rich_edit && !rich_ok);
                                let expected_preview = d.rich_active;
                                let expected_source = d.rich_active && !d.source_pane_shown;
                                assert_eq!(is_rich_target(d, ActivePane::Preview), expected_preview);
                                assert_eq!(is_rich_target(d, ActivePane::Source), expected_source);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn split_limits_pointer_and_step() {
        assert_eq!(clamp_split(0), SPLIT_MIN);
        assert_eq!(clamp_split(25), 25);
        assert_eq!(clamp_split(50), 50);
        assert_eq!(clamp_split(75), 75);
        assert_eq!(clamp_split(99), SPLIT_MAX);

        assert_eq!(split_from_pointer(100.0, 0.0, 0.0), SPLIT_DEFAULT);
        assert_eq!(split_from_pointer(10.0, 0.0, 1000.0), 25);
        assert_eq!(split_from_pointer(500.0, 0.0, 1000.0), 50);
        assert_eq!(split_from_pointer(624.0, 100.0, 800.0), 66);
        assert_eq!(split_from_pointer(950.0, 0.0, 1000.0), 75);

        assert_eq!(step_split(50, -5), 45);
        assert_eq!(step_split(25, -5), 25);
        assert_eq!(step_split(75, 5), 75);

        let f_mid = split_from_pointer_f32(503.0, 0.0, 1000.0);
        assert!((f_mid - 50.3).abs() < 1e-4);
        assert_eq!(split_from_pointer_f32(10.0, 0.0, 1000.0), 25.0);
        assert_eq!(split_from_pointer_f32(950.0, 0.0, 1000.0), 75.0);
        assert_eq!(split_from_pointer_f32(f32::NAN, 0.0, 1000.0), SPLIT_DEFAULT as f32);
        assert_eq!(clamp_split(f_mid.round() as i32), 50);
        assert_eq!(clamp_split(50.6_f32.round() as i32), 51);
    }

    #[test]
    fn sync_mapping_round_trips_blocks_of_every_kind() {
        let text = concat!(
            "# Heading One\n\n",
            "A paragraph with **bold** and $x^2$.\n\n",
            "## Table Section\n\n",
            "| Col A | Col B |\n",
            "| --- | --- |\n",
            "| 1 | 2 |\n\n",
            "```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n",
            "$$\n\\int_0^1 x\\,dx\n$$\n",
        );
        let doc = Document::open(text);
        let ranges = block_source_ranges(&doc, text);
        assert_eq!(ranges.len(), doc.blocks.len());
        assert!(ranges.len() >= 6);

        for (ix, r) in ranges.iter().enumerate() {
            let start_byte = block_to_source(&doc, text, ix, 0.0);
            assert_eq!(start_byte, r.start, "block {ix} start");
            let (mapped_ix, frac) = source_to_block(&doc, text, start_byte);
            assert_eq!(mapped_ix, ix, "block {ix} from start");
            assert!(frac <= 0.01);

            let mid_byte = block_to_source(&doc, text, ix, 0.5);
            assert!(mid_byte >= r.start && mid_byte <= r.end);
            let (mid_ix, _) = source_to_block(&doc, text, mid_byte);
            assert_eq!(mid_ix, ix, "block {ix} mid");
        }

        let tbl_byte = text.find("| 1 | 2 |").unwrap();
        let (tbl_ix, _) = source_to_block(&doc, text, tbl_byte);
        let code_byte = text.find("println!").unwrap();
        let (code_ix, _) = source_to_block(&doc, text, code_byte);
        let math_byte = text.find("\\int_0^1").unwrap();
        let (math_ix, _) = source_to_block(&doc, text, math_byte);
        assert!(tbl_ix < code_ix && code_ix < math_ix);

        let p_bold = text.find("bold").unwrap();
        let loc_bold = source_range_to_preview_location(&doc, text, p_bold..p_bold + 4).unwrap();
        assert_eq!(
            loc_bold,
            PreviewLocation::Text {
                path: TextPath::top(1),
                range: "A paragraph with ".len().."A paragraph with bold".len()
            }
        );
        assert_eq!(
            preview_path_range_to_source_range(
                &doc,
                text,
                &TextPath::top(1),
                "A paragraph with ".len().."A paragraph with bold".len()
            ),
            Some(p_bold..p_bold + 4)
        );
    }

    #[test]
    fn source_preview_mapping_covers_list_table_formula_and_folded_details() {
        let text = concat!(
            "# Top Section\n\n",
            "- First item with **alpha** word\n",
            "- Second item with $x^2$ inline\n\n",
            "| Col A | Col B |\n",
            "| --- | --- |\n",
            "| cell_one | cell_two |\n\n",
            "$$\n\\frac{1}{2}\n$$\n\n",
            "<details><summary>Sum</summary>\n\nHidden body word\n\n</details>\n",
        );
        let mut doc = Document::open(text);

        // List item text round-trip
        let alpha = text.find("alpha").unwrap();
        let loc_alpha = source_range_to_preview_location(&doc, text, alpha..alpha + 5).unwrap();
        match &loc_alpha {
            PreviewLocation::Text { path, range } => {
                assert_eq!(path.block, 1);
                assert_eq!(path.steps, vec![Step::List(0, 0)]);
                let flat = doc.flat(path).unwrap();
                assert_eq!(&flat.text[range.clone()], "alpha");
                assert_eq!(
                    preview_path_range_to_source_range(&doc, text, path, range.clone()),
                    Some(alpha..alpha + 5)
                );
            }
            other => panic!("expected text location for list item, got {other:?}"),
        }

        // Inline formula atom in list item
        let math_inline = text.find("x^2").unwrap();
        let loc_inline_math =
            source_range_to_preview_location(&doc, text, math_inline..math_inline + 3).unwrap();
        match &loc_inline_math {
            PreviewLocation::Text { path, range } => {
                assert_eq!(path.block, 1);
                assert_eq!(path.steps, vec![Step::List(1, 0)]);
                let flat = doc.flat(path).unwrap();
                assert_eq!(flat.text[range.clone()].chars().next(), Some(ATOM));
            }
            other => panic!("expected inline math atom location, got {other:?}"),
        }

        // Table cell text round-trip and cell fallback on pipe padding
        let cell_two = text.find("cell_two").unwrap();
        let loc_cell = source_range_to_preview_location(&doc, text, cell_two..cell_two + 8).unwrap();
        match &loc_cell {
            PreviewLocation::Text { path, range } => {
                assert_eq!(path.cell, Some((1, 1)));
                let flat = doc.flat(path).unwrap();
                assert_eq!(&flat.text[range.clone()], "cell_two");
                assert_eq!(
                    preview_path_range_to_source_range(&doc, text, path, range.clone()),
                    Some(cell_two..cell_two + 8)
                );
            }
            other => panic!("expected text location in table cell, got {other:?}"),
        }
        let cell_pad = cell_two - 1;
        let loc_cell_pad = source_range_to_preview_location(&doc, text, cell_pad..cell_pad).unwrap();
        assert_eq!(
            loc_cell_pad,
            PreviewLocation::Block {
                path: TextPath {
                    block: 2,
                    steps: Vec::new(),
                    cell: Some((1, 1)),
                },
                kind: LocatedBlockKind::TableCell(1, 1),
            }
        );

        // Display formula
        let disp = text.find("\\frac{1}{2}").unwrap();
        let loc_disp = source_range_to_preview_location(&doc, text, disp..disp + 5).unwrap();
        assert_eq!(
            loc_disp,
            PreviewLocation::Block {
                path: TextPath::top(3),
                kind: LocatedBlockKind::Formula,
            }
        );

        // Folded <details> body maps even while folded and reveals on unfold
        let hidden = text.find("Hidden").unwrap();
        let loc_hidden = source_range_to_preview_location(&doc, text, hidden..hidden + 6).unwrap();
        match &loc_hidden {
            PreviewLocation::Text { path, range } => {
                assert_eq!(path.block, 4);
                assert_eq!(path.steps, vec![Step::Details(1)]);
                assert!(doc.is_folded_away(path));
                assert!(doc.reveal_folds(path));
                assert!(!doc.is_folded_away(path));
                let flat = doc.flat(path).unwrap();
                assert_eq!(&flat.text[range.clone()], "Hidden");
                assert_eq!(
                    preview_path_range_to_source_range(&doc, text, path, range.clone()),
                    Some(hidden..hidden + 6)
                );
            }
            other => panic!("expected text location in details body, got {other:?}"),
        }
    }

    #[test]
    fn a_caret_in_a_text_without_glyphs_stands_after_its_own_mark_in_the_source() {
        let columns = "<div class=\"columns\">\n<div class=\"column\">\n\nleft\n\n</div>\n<div class=\"column\">\n\nright\n\n</div>\n</div>\n";
        for (text, steps, at, want) in [
            ("- a\n- \n", vec![Step::List(1, 0)], 0, "- a\n- ".len()),
            ("- \n- _b_\n", vec![Step::List(0, 0)], 0, "- ".len()),
            ("- a\n\n  - \n", vec![Step::List(0, 1), Step::List(0, 0)], 0, "- a\n\n  - ".len()),
            ("> - \n> - _b_\n", vec![Step::Quote(0), Step::List(0, 0)], 0, "> - ".len()),
            // In a column, whose text is mapped on its own.
            (columns, vec![Step::Column(1, 0)], 2, columns.find("right").unwrap() + 2),
        ] {
            for eol in ["\n", "\r\n"] {
                let want = text[..want].replace('\n', eol).len();
                let text = text.replace('\n', eol);
                let doc = Document::open(&text);
                let caret = Caret { path: TextPath { block: 0, steps: steps.clone(), cell: None }, at };
                assert!(doc.flat(&caret.path).is_some(), "{text:?}");
                let ranges = block_source_ranges(&doc, &text);
                assert_eq!(caret_source_offset(&doc, &text, &ranges, &caret), Some(want), "{text:?}");
            }
        }
        // A quote line just added, which the note is written without, has no place.
        let mut doc = Document::open("> a\n");
        let caret = doc.enter(&Caret { path: TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None }, at: 1 });
        assert_eq!(doc.flat(&caret.path).unwrap().text, "");
        let (text, ranges) = doc.save_with_ranges();
        assert_eq!(caret_source_offset(&doc, &text, &ranges, &caret), None, "{text:?}");
        // An empty paragraph of the note itself starts where its block does.
        let mut doc = Document::open("a\n");
        let caret = doc.enter(&Caret { path: TextPath::top(0), at: 1 });
        assert_eq!(caret.path, TextPath::top(1));
        let (text, ranges) = doc.save_with_ranges();
        assert_eq!(caret_source_offset(&doc, &text, &ranges, &caret), Some(ranges[1].start));
    }

    #[test]
    fn location_highlight_lifetime_and_fade() {
        assert_eq!(location_highlight_alpha(0, false), 1.0);
        assert_eq!(location_highlight_alpha(600, false), 1.0);
        assert_eq!(location_highlight_alpha(LOCATE_HOLD_MS, false), 1.0);
        let mid = location_highlight_alpha(LOCATE_HOLD_MS + LOCATE_FADE_MS / 2, false);
        assert!((mid - 0.5).abs() < 1e-4);
        assert_eq!(location_highlight_alpha(LOCATE_TOTAL_MS, false), 0.0);
        assert_eq!(location_highlight_alpha(LOCATE_TOTAL_MS + 500, false), 0.0);

        assert_eq!(location_highlight_alpha(LOCATE_HOLD_MS + 300, true), 1.0);
        assert_eq!(location_highlight_alpha(LOCATE_TOTAL_MS, true), 0.0);
    }

    #[test]
    fn cjk_mapping_never_panics_on_rich_edit_or_pending_source() {
        // S2: open "你好\n\nsecond\n", rich-edit second paragraph, map first CJK block.
        let mut doc = Document::open("你好\n\nsecond\n");
        let second_end = doc.flat(&TextPath::top(1)).unwrap().text.len();
        doc.insert_text(&marklore_core::edit::Caret { path: TextPath::top(1), at: second_end }, "a");
        let saved = doc.save();
        assert_eq!(saved, "你好\n\nseconda\n");
        assert_eq!(
            preview_path_range_to_source_range(&doc, &saved, &TextPath::top(0), 0..6),
            Some(0..6)
        );
        assert_eq!(
            source_range_to_preview_location(&doc, &saved, 0..6),
            Some(PreviewLocation::Text {
                path: TextPath::top(0),
                range: 0..6,
            })
        );

        // Even with mismatched text passed directly, block_source_ranges clamps to char boundaries.
        let orig = "# A\n\n中文\n";
        let pending_after = "# A\n\n中文a\n";
        let doc_e6 = Document::open(orig);
        let mapped = preview_path_range_to_source_range(&doc_e6, orig, &TextPath::top(1), 0..6).unwrap();
        assert_eq!(mapped, 5..11);
        let mismatched = block_source_ranges(&doc_e6, pending_after);
        assert_eq!(mismatched.len(), 2);
        assert!(pending_after.is_char_boundary(mismatched[1].start));
        assert!(pending_after.is_char_boundary(mismatched[1].end));
    }

    #[test]
    fn formula_pipe_table_cell_and_fence_label_and_nested_blocks_map_accurately() {
        // S3: formula pipe in cell 0 must not shift cell 1 ("target").
        let tbl = "| Col A | Col B |\n| --- | --- |\n| $a|b$ | target |\n";
        let doc_t = Document::open(tbl);
        let target_at = tbl.find("target").unwrap();
        let loc_t = source_range_to_preview_location(&doc_t, tbl, target_at..target_at + 6).unwrap();
        match &loc_t {
            PreviewLocation::Text { path, range } => {
                assert_eq!(path.cell, Some((1, 1)));
                let flat = doc_t.flat(path).unwrap();
                assert_eq!(&flat.text[range.clone()], "target");
                assert_eq!(
                    preview_path_range_to_source_range(&doc_t, tbl, path, range.clone()),
                    Some(target_at..target_at + 6)
                );
            }
            other => panic!("expected table cell text for target, got {other:?}"),
        }

        // S4: fenced code body "js" must not match opening fence label "js".
        let code = "```js\njs\n```\n";
        let doc_c = Document::open(code);
        let body_js = code.rfind("js").unwrap();
        assert_eq!(
            preview_path_range_to_source_range(&doc_c, code, &TextPath::top(0), 0..2),
            Some(body_js..body_js + 2)
        );
        assert_eq!(
            source_range_to_preview_location(&doc_c, code, body_js..body_js + 2),
            Some(PreviewLocation::Text {
                path: TextPath::top(0),
                range: 0..2,
            })
        );

        // E8: nested list items and quoted lists resolve their full TextPath.
        let nested = "- first\n- second\n\n> - quoted\n";
        let doc_n = Document::open(nested);
        let sec = nested.find("second").unwrap();
        let sec_path = TextPath {
            block: 0,
            steps: vec![Step::List(1, 0)],
            cell: None,
        };
        assert_eq!(
            preview_path_range_to_source_range(&doc_n, nested, &sec_path, 0..6),
            Some(sec..sec + 6)
        );
        let q = nested.find("quoted").unwrap();
        let q_path = TextPath {
            block: 1,
            steps: vec![Step::Quote(0), Step::List(0, 0)],
            cell: None,
        };
        assert_eq!(
            preview_path_range_to_source_range(&doc_n, nested, &q_path, 0..6),
            Some(q..q + 6)
        );
    }

    #[test]
    fn sort_button_hit_bounds_matches_rendered_box() {
        let b = sort_button_hit_bounds(px(200.0), px(10.0), px(42.0));
        // 24px box inset 2px from col_right=200 => x in [174, 198], y centered in 10..42 => [14, 38].
        assert!(b.contains(&point(px(174.0), px(26.0))));
        assert!(b.contains(&point(px(197.5), px(26.0))));
        assert!(!b.contains(&point(px(173.5), px(26.0))));
        assert!(!b.contains(&point(px(198.5), px(26.0))));
        assert!(!b.contains(&point(px(180.0), px(13.5))));
        assert!(!b.contains(&point(px(180.0), px(38.5))));
    }

    #[test]
    fn large_doc_block_ranges_and_lookup_scale_linearly() {
        use std::fmt::Write as _;
        let mut big = String::with_capacity(320_000);
        for i in 0..20_000 {
            let _ = writeln!(big, "Paragraph {i} alpha beta.\n");
        }
        let doc = Document::open(&big);
        let t0 = Instant::now();
        let ranges = block_source_ranges(&doc, &big);
        assert_eq!(ranges.len(), 20_000);
        let mid = big.find("Paragraph 15000").unwrap();
        for _ in 0..20 {
            let loc = source_range_to_preview_location_with_ranges(
                &doc,
                &big,
                &ranges,
                mid + 16..mid + 21,
            )
            .unwrap();
            match loc {
                PreviewLocation::Text { path, range } => {
                    assert_eq!(path.block, 15_000);
                    assert_eq!(
                        preview_path_range_to_source_range_with_ranges(
                            &doc,
                            &big,
                            &ranges,
                            &path,
                            range
                        ),
                        Some(mid + 16..mid + 21)
                    );
                }
                other => panic!("expected text loc, got {other:?}"),
            }
        }
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn quote_code_block_mapping_strips_prefixes_with_exact_offsets() {
        for note in [
            "> ```rust\n> target\n> ````\n",
            "> ```rust\r\n> target\r\n> ````\r\n",
            "> > ```rust\n> > target\n> > ````\n",
            "> intro\n>\n> ```rust\n> target\n> ````\n",
        ] {
            let doc = Document::open(note);
            let mut code_path = TextPath::top(0);
            let mut cur = &doc.blocks[0].block;
            while let Block::Quote(children) = cur {
                let (ix, b) = children
                    .iter()
                    .enumerate()
                    .find(|(_, b)| matches!(b, Block::Quote(_) | Block::Raw { kind: RawKind::Code, .. }))
                    .unwrap();
                code_path.steps.push(Step::Quote(ix));
                cur = b;
            }
            let expected_start = note.find("target").unwrap();
            let expected = expected_start..expected_start + "target".len();
            assert_eq!(
                preview_path_range_to_source_range(&doc, note, &code_path, 0..6),
                Some(expected.clone()),
                "preview->source failed for {note:?}"
            );
            assert_eq!(
                source_range_to_preview_location(&doc, note, expected),
                Some(PreviewLocation::Text {
                    path: code_path,
                    range: 0..6,
                }),
                "source->preview failed for {note:?}"
            );
        }
    }

    #[test]
    fn quote_code_inside_indented_list_items_maps_exact_offsets() {
        for note in [
            "123. > ```rust\n     > target\n     > ```\n",
            "123. > ```rust\r\n     > target\r\n     > ```\r\n",
            "123. first\n     - > ```rust\n       > target\n       > ```\n",
            "123. > > ```rust\n     > > target\n     > > ```\n",
            "123. intro\n\n     > ```rust\n     > target\n     > ```\n",
        ] {
            let doc = Document::open(note);
            assert_eq!(doc.save(), note, "round-trip changed for {note:?}");
            fn find_code_path(b: &Block, p: TextPath) -> Option<TextPath> {
                match b {
                    Block::Raw { kind: RawKind::Code, .. } => Some(p),
                    Block::Quote(children) => children.iter().enumerate().find_map(|(i, c)| {
                        let mut q = p.clone();
                        q.steps.push(Step::Quote(i));
                        find_code_path(c, q)
                    }),
                    Block::List { items, .. } => items.iter().enumerate().find_map(|(i, it)| {
                        it.blocks.iter().enumerate().find_map(|(c, b2)| {
                            let mut q = p.clone();
                            q.steps.push(Step::List(i, c));
                            find_code_path(b2, q)
                        })
                    }),
                    _ => None,
                }
            }
            let code_path = find_code_path(&doc.blocks[0].block, TextPath::top(0)).unwrap();
            let expected_start = note.find("target").unwrap();
            let expected = expected_start..expected_start + "target".len();
            assert_eq!(
                preview_path_range_to_source_range(&doc, note, &code_path, 0..6),
                Some(expected.clone()),
                "preview->source failed for {note:?}"
            );
            assert_eq!(
                source_range_to_preview_location(&doc, note, expected),
                Some(PreviewLocation::Text {
                    path: code_path,
                    range: 0..6,
                }),
                "source->preview failed for {note:?}"
            );
        }
    }

    #[test]
    fn fallback_block_at_point_only_probes_laid_out_item_range() {
        let ranges: Vec<Range<usize>> = (0..20_000).map(|i| i * 2..i * 2 + 1).collect();
        let mut probed = 0usize;
        let hit = fallback_block_at_point(
            0..1,
            &ranges,
            point(px(10.0), px(250.0)),
            |ix| {
                probed += 1;
                assert_eq!(ix, 0);
                Some(Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(500.0))))
            },
            Some,
        );
        assert_eq!(hit, Some(0..0));
        assert_eq!(probed, 1);

        let mut miss_probed = 0usize;
        let miss = fallback_block_at_point(
            0..1,
            &ranges,
            point(px(10.0), px(600.0)),
            |_| {
                miss_probed += 1;
                None
            },
            Some,
        );
        assert_eq!(miss, None);
        assert_eq!(miss_probed, 1);
    }

    #[test]
    fn fallback_block_at_point_maps_expanded_index_items_past_block_count() {
        let ranges = vec![0..10, 11..40, 41..55];
        // List items 1..=5 correspond to expanded IndexRun block 1; item 6 is block 2.
        let item_blocks = [Some(0), Some(1), Some(1), Some(1), Some(1), Some(1), Some(2)];
        let hit = fallback_block_at_point(
            0..7,
            &ranges,
            point(px(10.0), px(620.0)),
            |ix| Some(Bounds::new(point(px(0.0), px(ix as f32 * 100.0)), size(px(300.0), px(50.0)))),
            |ix| item_blocks.get(ix).copied().flatten(),
        );
        assert_eq!(hit, Some(41..41));
    }

    #[test]
    fn preview_pane_press_action_drops_stale_presses_outside_overlays() {
        assert_eq!(
            preview_pane_press_action(true, true, false, true),
            PreviewPanePressAction::Ignore
        );
        assert_eq!(
            preview_pane_press_action(false, true, false, true),
            PreviewPanePressAction::DropStale
        );
        assert_eq!(
            preview_pane_press_action(false, true, false, false),
            PreviewPanePressAction::DropStale
        );
        assert_eq!(
            preview_pane_press_action(false, true, true, true),
            PreviewPanePressAction::HandleFresh
        );
        assert_eq!(
            preview_pane_press_action(false, false, false, true),
            PreviewPanePressAction::HandleFresh
        );
        assert_eq!(
            preview_pane_press_action(false, false, false, false),
            PreviewPanePressAction::Ignore
        );
    }

    #[test]
    fn location_highlight_alpha_curve() {
        assert_eq!(location_highlight_alpha(0, false), 1.0);
        assert_eq!(location_highlight_alpha(LOCATE_HOLD_MS - 1, false), 1.0);
        assert_eq!(location_highlight_alpha(LOCATE_HOLD_MS, false), 1.0);
        let mid = location_highlight_alpha(LOCATE_HOLD_MS + LOCATE_FADE_MS / 2, false);
        assert!((mid - 0.5).abs() < 0.01);
        assert_eq!(location_highlight_alpha(LOCATE_TOTAL_MS, false), 0.0);
        assert_eq!(location_highlight_alpha(LOCATE_HOLD_MS + 100, true), 1.0);
        assert_eq!(location_highlight_alpha(LOCATE_TOTAL_MS, true), 0.0);
    }

    #[test]
    fn resolve_split_panes_width_prefers_live_editor_w_over_measured_bounds() {
        assert_eq!(resolve_split_panes_width(800.0, Some(1200.0), 1000.0), 800.0);
        assert_eq!(resolve_split_panes_width(0.0, Some(1200.0), 1000.0), 1200.0);
        assert_eq!(resolve_split_panes_width(0.0, Some(0.0), 1000.0), 1000.0);
        assert_eq!(resolve_split_panes_width(0.0, None, 1000.0), 1000.0);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn split_resize_updates_both_pane_widths_on_the_first_frame() {
        use gpui::size;

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-split-resize-first-frame-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let note = dir.0.join("split.md");
        std::fs::write(&note, "# Split\n\nParagraph text for width check.\n").unwrap();
        let settings_path = dir.0.join("settings.cfg");

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            let mut s = Shell::new(
                Some(note),
                Default::default(),
                style,
                "test-split-resize",
                18,
                settings_path,
                window,
                cx,
            );
            s.sidebar_visible = false;
            s.outline_visible = false;
            s.split_drag.live_split = Some(50.0);
            s
        });
        vcx.simulate_resize(size(px(1200.0), px(600.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("editor"));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.modes.rich_ok = false;
                e.modes.rich_blocked = true;
                e.set_mode(Mode::Edit, w, cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(ed.read(cx).is_split_shown(), "split panes must be shown");
        });

        let divider = layout::SPLIT_DIVIDER_W;
        let check_widths = |vcx: &mut gpui::VisualTestContext, expected_total: f32, label: &str| {
            vcx.update(|_, cx| {
                let s = shell.read(cx);
                let panes = s.split_drag.panes_bounds.get().expect("panes_bounds");
                let src = s.split_drag.source_bounds.get().expect("source_bounds");
                let prev = s.split_drag.preview_bounds.get().expect("preview_bounds");
                let e = ed.read(cx);
                let expected_left = (expected_total * 0.5).min((expected_total - divider).max(0.0)).max(0.0);
                let expected_right = (expected_total - expected_left - divider).max(0.0);
                assert!(
                    (f32::from(panes.size.width) - expected_total).abs() <= 1.0,
                    "{label}: panes={:?} expected={expected_total}",
                    panes.size.width
                );
                assert!(
                    (f32::from(src.size.width) - expected_left).abs() <= 1.0,
                    "{label}: source={:?} expected={expected_left}",
                    src.size.width
                );
                assert!(
                    (f32::from(prev.size.width) - expected_right).abs() <= 1.0,
                    "{label}: preview={:?} expected={expected_right}",
                    prev.size.width
                );
                assert!(
                    (e.chrome_insets.get().preview_w - expected_right).abs() <= 1.0,
                    "{label}: chrome_insets.preview_w={} expected={expected_right}",
                    e.chrome_insets.get().preview_w
                );
                assert!(
                    (e.live_list_width(None) - expected_right).abs() <= 1.0,
                    "{label}: live_list_width={} expected={expected_right}",
                    e.live_list_width(None)
                );
            });
        };

        check_widths(vcx, 1200.0, "initial 1200");

        // Shrink window and inspect the VERY FIRST frame drawn after the resize.
        vcx.simulate_resize(size(px(800.0), px(600.0)));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        check_widths(vcx, 800.0, "first frame after 1200->800");

        // Grow back to 1200 and inspect the very first frame.
        vcx.simulate_resize(size(px(1200.0), px(600.0)));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        check_widths(vcx, 1200.0, "first frame after 800->1200");

        // Open the docked right outline (1200 > OVERLAY_MAX_RIGHT 900) and inspect the very first frame.
        assert_ne!(
            crate::settings::current().outline_placement,
            crate::settings::OutlinePlacement::Hidden,
            "default outline placement must not be Hidden"
        );
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.outline_visible = true;
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        let expected_after_dock = vcx.update(|_, cx| ed.read(cx).chrome_insets.get().editor_w);
        assert!(
            expected_after_dock < 1100.0,
            "docked outline should narrow editor_w: {expected_after_dock}"
        );
        check_widths(vcx, expected_after_dock, "first frame after opening docked outline");
    }
}
