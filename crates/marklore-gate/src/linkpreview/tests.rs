#[cfg(test)]
mod suite {
    use super::super::prep::{
        PeekHitHighlight, advance_past_anchor_only_path, find_inline_hit_ranges,
        initial_target_offset, prepare_preview_payload, preview_name, resolve_preview_location,
        resolve_preview_target,
    };
    use super::super::{
        CTRL_DELAY, DEFAULT_DELAY, FOCUS_DELAY, LEAVE_GRACE, PeekLocation, PeekPlacement,
        SELECTION_QUIET, ZOOM_IN_TIP, ZOOM_OUT_TIP, ZOOM_RESET_TIP,
        place_beside_pane, place_peek_card, preview_grant_dialog_active, preview_path_label,
    };
    use gpui::{Bounds, point, px, size};
    use crate::sections;
    use marklore_core::edit::{Step, TextPath};
    use marklore_core::footnotes::FootnoteIndex;
    use marklore_core::{Block, Document};
    use std::collections::HashSet;
    use std::path::Path;

    #[test]
    fn a_preview_is_for_links_to_notes_and_to_parts() {
        for href in ["#x", "a.md", "a.md#x", "../b/a.markdown", "C:/a.md", "/lib/a.md", "file:///lib/a.md"] {
            assert!(super::super::is_preview_eligible(href), "{href}");
        }
        for href in [
            "", "#", "a.png", "sub/", "//server/a.md", "file://server/share/a.md", "https://x.org/a.md",
            "mailto:a.md", "ftp://x.org/a.md", "obsidian://open/a.md",
        ] {
            assert!(!super::super::is_preview_eligible(href), "{href}");
        }
    }

    /// The table of which paths go along with a move: a pinned preview says
    /// that its note is gone when the deleted entry took it along.
    #[cfg(feature = "shot")]
    #[test]
    fn trashed_paths_and_a_pinned_preview() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-peek-trash-{}", std::process::id()));
        let (moves, twins, rows) = crate::treedialogs::tests::suite::moved_paths(&dir);
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell
            .update(&mut cx, |s, _, cx| {
                s.note_peek().clone().update(cx, |pk, cx| {
                    pk.pinned = true;
                    for (path, after) in rows {
                        pk.active_path = Some(path.clone());
                        pk.source_deleted = false;
                        for (gone, _) in &moves {
                            pk.on_path_deleted(gone, &twins, cx);
                        }
                        assert_eq!(pk.source_deleted, after != path, "{path:?}");
                    }
                });
            })
            .unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_path_label_prefers_library_relative_path() {
        let root = Path::new(r"\\?\D:\notes\library");
        assert_eq!(
            preview_path_label(Path::new(r"\\?\D:\notes\library\sub\gamma.md"), Some(root)),
            "sub/gamma.md"
        );
        assert_eq!(
            preview_path_label(Path::new(r"D:\notes\library\alpha.md"), Some(root)),
            "alpha.md"
        );
        assert_eq!(
            preview_path_label(Path::new(r"\\?\D:\elsewhere\outside.md"), Some(root)),
            r"D:\elsewhere\outside.md"
        );
        assert_eq!(preview_path_label(Path::new(""), Some(root)), "未保存的笔记");
    }

    #[test]
    fn preview_path_label_keeps_verbatim_unc_paths_absolute() {
        let unc_root = Path::new(r"\\srv\share");
        let verbatim_root = Path::new(r"\\?\UNC\srv\share");
        assert_eq!(
            preview_path_label(Path::new(r"\\?\UNC\srv\share\sub\note.md"), None),
            r"\\srv\share\sub\note.md"
        );
        assert_eq!(
            preview_path_label(Path::new(r"\\?\UNC\srv\share\sub\note.md"), Some(unc_root)),
            "sub/note.md"
        );
        assert_eq!(
            preview_path_label(Path::new(r"\\?\unc\srv\share\sub\note.md"), Some(verbatim_root)),
            "sub/note.md"
        );
    }

    #[test]
    fn preview_target_resolves_heading_anchor_and_block_ids() {
        let src = concat!(
            "# Top\n\n",
            "Intro paragraph.\n\n",
            "## Section Target\n\n",
            "<a id=\"^block\"></a>\n\n",
            "**Anchored Block** content.\n\n",
            "Trailing id line ^trail\n",
        );
        let doc = Document::open(src);
        let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = sections::places(&refs, 16.0);

        let (h_ix, h_status) =
            resolve_preview_target(&doc, src, &places, Some("section-target"), false);
        assert_eq!(h_ix, Some(TextPath::top(2)));
        assert!(h_status.is_empty());

        let (b_ix, b_status) = resolve_preview_target(&doc, src, &places, Some("^block"), false);
        assert_eq!(b_ix, Some(TextPath::top(4)));
        assert!(!places[4].anchor);
        assert!(b_status.is_empty());

        let (t_ix, _) = resolve_preview_target(&doc, src, &places, Some("^trail"), true);
        assert_eq!(t_ix, Some(TextPath::top(5)));

        let (m_ix, m_status) = resolve_preview_target(&doc, src, &places, Some("missing"), false);
        assert_eq!(m_ix, None);
        assert!(m_status.contains("missing"));

        assert_eq!(
            advance_past_anchor_only_path(&doc, &places, TextPath::top(3)),
            TextPath::top(4)
        );
    }

    #[test]
    fn preview_footnotes_and_section_fold_hiding() {
        let src = concat!(
            "# Note Title\n\n",
            "Intro paragraph.\n\n",
            "## Section A\n\n",
            "Body with footnote[^n1].\n\n",
            "### Nested Heading\n\n",
            "Nested body.\n\n",
            "[^n1]: Footnote body.\n",
        );
        let doc = Document::open(src);
        let fn_idx = FootnoteIndex::build(&doc);
        assert_eq!(fn_idx.entries.len(), 1);
        assert!(fn_idx.is_def_block(6));
        assert!(!fn_idx.is_def_block(3));

        let sec_heads: Vec<(usize, u8, String)> = marklore_core::outline::extract_outline(&doc)
            .iter()
            .filter(|i| i.path.steps.is_empty() && i.path.cell.is_none() && !i.in_fold)
            .map(|i| (i.path.block, i.level, i.id.clone()))
            .collect();
        let sec_map = crate::sectionfold::Sections::build(&sec_heads, doc.blocks.len(), |_| true);
        let mut folded = HashSet::new();
        folded.insert(sec_map.list[0].key.clone());
        assert!(!sec_map.hidden(0, &folded));
        assert!(!sec_map.hidden(2, &folded));
        assert!(sec_map.hidden(3, &folded));
        assert!(sec_map.hidden(4, &folded));
        assert!(sec_map.hidden(5, &folded));
    }

    #[test]
    fn preview_empty_footnote_index_does_not_resolve_foreign_labels() {
        let host_doc = Document::open("Host[^a].\n\n[^a]: Host definition.\n");
        let host_idx = FootnoteIndex::build(&host_doc);
        assert_eq!(host_idx.number_for("a"), Some(1));

        let target_doc = Document::open("See[^a] without definition.\n");
        let target_idx = FootnoteIndex::build(&target_doc);
        assert!(target_idx.is_empty());
        assert_eq!(
            target_idx.ref_at(&marklore_core::footnotes::RefPlace::Body(TextPath::top(0)), "[^a]", 0),
            None
        );
    }

    #[test]
    fn explicit_caret_id_precedes_heading_slug() {
        let src = concat!(
            "## Budget\n\n",
            "Intro paragraph.\n\n",
            "Actual amount ^budget\n",
        );
        let doc = Document::open(src);
        let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = sections::places(&refs, 16.0);

        let (caret_ix, _) = resolve_preview_target(&doc, src, &places, Some("^budget"), false);
        assert_eq!(caret_ix, Some(TextPath::top(2)));

        let (heading_ix, _) = resolve_preview_target(&doc, src, &places, Some("budget"), false);
        assert_eq!(heading_ix, Some(TextPath::top(0)));

        let fallback_src = "## Only Heading\n";
        let fallback_doc = Document::open(fallback_src);
        let fallback_refs: Vec<&Block> = fallback_doc.blocks.iter().map(|e| &e.block).collect();
        let fallback_places = sections::places(&fallback_refs, 16.0);
        let (fallback_ix, _) =
            resolve_preview_target(&fallback_doc, fallback_src, &fallback_places, Some("^only-heading"), false);
        assert_eq!(fallback_ix, Some(TextPath::top(0)));

        let explicit_src = concat!(
            "## Budget\n\n",
            "<a id=\"^budget\"></a>\n\n",
            "Explicit anchor target.\n\n",
            "Actual amount ^budget\n",
        );
        let explicit_doc = Document::open(explicit_src);
        let explicit_refs: Vec<&Block> = explicit_doc.blocks.iter().map(|e| &e.block).collect();
        let explicit_places = sections::places(&explicit_refs, 16.0);
        let (explicit_ix, _) =
            resolve_preview_target(&explicit_doc, explicit_src, &explicit_places, Some("^budget"), false);
        assert_eq!(explicit_ix, Some(TextPath::top(2)));
    }

    #[test]
    fn nested_anchor_in_closed_details_and_list_opens_folds_and_advances() {
        let src = concat!(
            "# Title\n\n",
            "<details>\n<summary>Hidden</summary>\n\n",
            "<a id=\"^inside\"></a>\n\n",
            "Target inside closed details.\n\n",
            "- First item\n\n  <a id=\"^inlist\"></a>\n\n  Item target\n",
            "</details>\n",
        );
        let doc = Document::open(src);
        let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = sections::places(&refs, 16.0);

        let (inside, status) = resolve_preview_target(&doc, src, &places, Some("^inside"), false);
        assert!(status.is_empty());
        let inside = inside.expect("nested details anchor resolved");
        assert_eq!(inside.block, 1);
        assert_eq!(inside.steps, vec![Step::Details(2)]);
        assert_eq!(crate::links::enclosing_details_paths(&inside), vec![TextPath::top(1)]);

        let (inlist, status) = resolve_preview_target(&doc, src, &places, Some("^inlist"), false);
        assert!(status.is_empty());
        let inlist = inlist.expect("nested list anchor resolved");
        assert_eq!(inlist.block, 1);
        assert_eq!(inlist.steps, vec![Step::Details(3), Step::List(0, 2)]);
        assert_eq!(crate::links::enclosing_details_paths(&inlist), vec![TextPath::top(1)]);
    }

    #[test]
    fn preview_grant_dialog_suspends_leave_only_while_modal_open() {
        assert!(!preview_grant_dialog_active(false, false));
        assert!(!preview_grant_dialog_active(false, true));
        assert!(!preview_grant_dialog_active(true, false));
        assert!(preview_grant_dialog_active(true, true));
    }

    #[test]
    fn initial_target_offset_trims_excess_top_pad_for_top_level_only() {
        let src = concat!(
            "# Top\n\n",
            "Intro paragraph.\n\n",
            "## Target Heading\n\n",
            "<details>\n<summary>Fold</summary>\n\n",
            "Nested target.\n\n",
            "</details>\n",
        );
        let doc = Document::open(src);
        let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = sections::places(&refs, 16.0);

        assert_eq!(initial_target_offset(&places, None), None);

        let top0 = initial_target_offset(&places, Some(&TextPath::top(0))).unwrap();
        assert_eq!(top0.item_ix, 0);
        assert_eq!(top0.offset_in_item, gpui::px(0.0));

        let head = initial_target_offset(&places, Some(&TextPath::top(2))).unwrap();
        assert_eq!(head.item_ix, 2);
        let expected = (places[2].space_above - crate::shell_style::space::S4).max(0.0);
        assert!((f32::from(head.offset_in_item) - expected).abs() < 1e-3);

        let nested = initial_target_offset(
            &places,
            Some(&TextPath {
                block: 3,
                steps: vec![Step::Details(1)],
                cell: None,
            }),
        )
        .unwrap();
        assert_eq!(nested.item_ix, 3);
        assert_eq!(nested.offset_in_item, gpui::px(0.0));
    }

    #[test]
    fn prepare_preview_payload_resolves_targets_hints_and_cache() {
        let src = concat!(
            "# Top\n\n",
            "Intro.\n\n",
            "## Target Heading\n\n",
            "<a id=\"^jump\"></a>\n\n",
            "Body line.\n\n",
            "<details>\n<summary>S</summary>\n\n",
            "<a id=\"^deep\"></a>\n\n",
            "Nested.\n\n",
            "</details>\n\n",
            "[^f1]: Footnote def.\n",
        );
        let path = std::path::PathBuf::from("note.md");
        let first = prepare_preview_payload(
            path.clone(),
            None,
            src.to_string(),
            false,
            &PeekLocation::Anchor("target-heading".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            true,
            None,
        );
        assert_eq!(first.target_path, Some(TextPath::top(2)));
        assert_eq!(first.hints.len(), first.bundle.doc.blocks.len());
        assert_eq!(first.hints.last().copied(), Some(gpui::px(0.0)));
        assert!(first.initial_offset.is_some());

        let hit_anchor = prepare_preview_payload(
            path.clone(),
            None,
            src.to_string(),
            false,
            &PeekLocation::Anchor("^deep".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            Some(first.bundle.clone()),
            0.0,
            true,
            None,
        );
        assert!(std::sync::Arc::ptr_eq(&first.bundle.doc, &hit_anchor.bundle.doc));
        assert_eq!(
            hit_anchor.target_path,
            Some(TextPath {
                block: 5,
                steps: vec![Step::Details(2)],
                cell: None,
            })
        );
        assert_eq!(hit_anchor.details_folds.get(&TextPath::top(5)), Some(&false));

        let linecol = prepare_preview_payload(
            path.clone(),
            None,
            src.to_string(),
            false,
            &PeekLocation::Anchor("L9C1".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            Some(first.bundle.clone()),
            0.0,
            true,
            None,
        );
        assert!(std::sync::Arc::ptr_eq(&first.bundle.doc, &linecol.bundle.doc));
        assert_eq!(linecol.target_path, Some(TextPath::top(4)));

        let missing = prepare_preview_payload(
            path,
            None,
            src.to_string(),
            false,
            &PeekLocation::Anchor("nope".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            Some(first.bundle.clone()),
            0.0,
            true,
            None,
        );
        assert!(std::sync::Arc::ptr_eq(&first.bundle.doc, &missing.bundle.doc));
        assert_eq!(missing.target_path, None);
        assert_eq!(missing.initial_offset, None);
        assert!(missing.status.contains("未找到锚点：nope"));
    }

    #[test]
    fn beside_pane_placement_flips_sides_and_narrow_viewports() {
        let vp = size(px(1280.0), px(800.0));
        let row = Bounds::new(point(px(12.0), px(180.0)), size(px(200.0), px(28.0)));
        let left_pane = Bounds::new(point(px(0.0), px(40.0)), size(px(224.0), px(740.0)));
        let (left, top, w, h) = place_beside_pane(row, left_pane, true, vp);
        assert_eq!((left, top, w, h), (232.0, 180.0, 560.0, 440.0));

        // Right-docked sidebar places the card 8 px to its left.
        let right_pane = Bounds::new(point(px(1056.0), px(40.0)), size(px(224.0), px(740.0)));
        let (rleft, rtop, rw, _) = place_beside_pane(row, right_pane, false, vp);
        assert_eq!((rleft, rtop, rw), (488.0, 180.0, 560.0));

        // Backlinks card on right half of editor flips to left side when right space < 320 px.
        let bl_card = Bounds::new(point(px(800.0), px(120.0)), size(px(420.0), px(300.0)));
        let (bleft, _, bw, _) = place_beside_pane(row, bl_card, true, vp);
        assert_eq!(bw, 560.0);
        assert_eq!(bleft, 800.0 - 8.0 - 560.0);

        // Narrow viewport <= 760 px places below/above the triggering row.
        let narrow = size(px(720.0), px(800.0));
        let (nleft, ntop, _, _) = place_beside_pane(row, left_pane, true, narrow);
        assert_eq!(nleft, 12.0);
        assert_eq!(ntop, f32::from(row.bottom()) + 8.0);

        // Bottom row clamps vertically within 12 px viewport margin.
        let low_row = Bounds::new(point(px(12.0), px(740.0)), size(px(200.0), px(28.0)));
        let (_, ctop, _, _) = place_beside_pane(low_row, left_pane, true, vp);
        assert_eq!(ctop, 800.0 - 440.0 - 12.0);
    }

    #[test]
    fn characterize_peek_card_placement_and_timings() {
        use std::time::Duration;

        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1280.0), px(800.0));

        assert_eq!(DEFAULT_DELAY, Duration::from_millis(700));
        assert_eq!(CTRL_DELAY, Duration::from_millis(250));
        assert_eq!(LEAVE_GRACE, Duration::from_millis(240));
        assert_eq!(FOCUS_DELAY, Duration::from_millis(220));
        assert_eq!(SELECTION_QUIET, Duration::from_millis(1000));
        assert_eq!(crate::shell_style::motion::LINK_PREVIEW_CARD_IN, Duration::from_millis(140));

        // Prose InlineRect: room below (8 px gap), shrunk below (>= 240 px left), and no room below (flips above).
        assert_eq!(
            place_peek_card(PeekPlacement::InlineRect(b(200.0, 180.0, 90.0, 22.0)), vp),
            (200.0, 210.0, 560.0, 440.0)
        );
        assert_eq!(
            place_peek_card(PeekPlacement::InlineRect(b(200.0, 500.0, 90.0, 20.0)), vp),
            (200.0, 528.0, 560.0, 260.0)
        );
        assert_eq!(
            place_peek_card(PeekPlacement::InlineRect(b(200.0, 620.0, 90.0, 20.0)), vp),
            (200.0, 172.0, 560.0, 440.0)
        );

        // Prose InlineRect near left/right edges (12 px margin) and tight vertical window clamping.
        assert_eq!(
            place_peek_card(PeekPlacement::InlineRect(b(4.0, 180.0, 90.0, 22.0)), vp),
            (12.0, 210.0, 560.0, 440.0)
        );
        assert_eq!(
            place_peek_card(PeekPlacement::InlineRect(b(980.0, 180.0, 90.0, 22.0)), vp),
            (708.0, 210.0, 560.0, 440.0)
        );
        assert_eq!(
            place_peek_card(PeekPlacement::InlineRect(b(200.0, 120.0, 90.0, 20.0)), size(px(1000.0), px(260.0))),
            (200.0, 108.0, 560.0, 140.0)
        );

        // Pane-side BesidePane: left/right pane, top/bottom 12 px vertical clamp, narrow flip above, and crowded fallback.
        let left_pane = b(0.0, 40.0, 224.0, 740.0);
        let right_pane = b(1056.0, 40.0, 224.0, 740.0);
        assert_eq!(
            place_peek_card(
                PeekPlacement::BesidePane { row_bounds: b(12.0, 4.0, 200.0, 28.0), pane_bounds: left_pane, prefer_right: true },
                vp,
            ),
            (232.0, 12.0, 560.0, 440.0)
        );
        assert_eq!(
            place_peek_card(
                PeekPlacement::BesidePane { row_bounds: b(1068.0, 740.0, 200.0, 28.0), pane_bounds: right_pane, prefer_right: false },
                vp,
            ),
            (488.0, 348.0, 560.0, 440.0)
        );
        let narrow = size(px(720.0), px(800.0));
        assert_eq!(
            place_peek_card(
                PeekPlacement::BesidePane { row_bounds: b(600.0, 640.0, 100.0, 28.0), pane_bounds: left_pane, prefer_right: true },
                narrow,
            ),
            (148.0, 192.0, 560.0, 440.0)
        );
        let crowded = size(px(800.0), px(800.0));
        assert_eq!(
            place_peek_card(
                PeekPlacement::BesidePane {
                    row_bounds: b(260.0, 620.0, 180.0, 28.0),
                    pane_bounds: b(250.0, 40.0, 300.0, 700.0),
                    prefer_right: true,
                },
                crowded,
            ),
            (228.0, 172.0, 560.0, 440.0)
        );
    }

    #[test]
    fn inline_hit_ranges_handle_terms_atom_and_backlink_ordinal() {
        let doc = Document::open("See [first](a.md) and Alpha α beta [second](b.md).\n");
        let flat = doc.flat(&TextPath::top(0)).expect("flat");
        let ranges = find_inline_hit_ranges(
            &flat,
            &PeekHitHighlight::Terms(vec!["alpha".into(), "ALPHA β".into(), "beta".into()]),
        );
        assert_eq!(ranges.len(), 2);
        assert_eq!(&flat.text[ranges[0].clone()], "Alpha");
        assert_eq!(&flat.text[ranges[1].clone()], "beta");

        let with_atom_doc = Document::open("Alpha $x$ Alpha.\n");
        let with_atom = with_atom_doc.flat(&TextPath::top(0)).expect("flat with math atom");
        let atom_ranges = find_inline_hit_ranges(
            &with_atom,
            &PeekHitHighlight::Terms(vec!["alpha".into()]),
        );
        assert_eq!(atom_ranges.len(), 2);

        let bl_ranges = find_inline_hit_ranges(
            &flat,
            &PeekHitHighlight::Backlink {
                link_text: Some("second".into()),
                link_ordinal: Some(1),
                cell: None,
            },
        );
        assert_eq!(bl_ranges.len(), 1);
        assert_eq!(&flat.text[bl_ranges[0].clone()], "second");
    }

    #[test]
    fn hits_in_a_table_and_in_code_are_found_there() {
        let src = concat!(
            "| a | b |\n|---|---|\n| [x](a.md) | [y](b.md) and [y](c.md) |\n\n",
            "```\nlet needle = 1;\n```\n\n",
            "needle\n",
        );
        let doc = Document::open(src);
        let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = sections::places(&refs, 16.0);
        let col = src.lines().nth(2).unwrap().find("[y](c.md)").unwrap() + 1;
        let location = PeekLocation::LineCol {
            line: 3,
            col,
            terms: Vec::new(),
            link_text: Some("y".into()),
            fallback_heading: None,
        };
        let found = resolve_preview_location(&doc, Some(src), &places, &location, false, None, None);
        assert_eq!(found.path, Some(TextPath::top(0)));
        let hit = found.hit_highlight.expect("the link");
        assert_eq!(
            *hit,
            PeekHitHighlight::Backlink { link_text: Some("y".into()), link_ordinal: Some(1), cell: Some((1, 1)) }
        );
        let flat = doc.flat(&TextPath { cell: Some((1, 1)), ..TextPath::top(0) }).unwrap();
        assert_eq!(find_inline_hit_ranges(&flat, &hit), vec![flat.link_ranges()[1].0.clone()]);

        for (line, word, block) in [(3, "and", 0), (6, "needle", 1), (99, "let", 1)] {
            let location = PeekLocation::LineCol {
                line,
                col: 1,
                terms: vec![word.into()],
                link_text: None,
                fallback_heading: None,
            };
            let found = resolve_preview_location(&doc, Some(src), &places, &location, false, None, None);
            assert_eq!(found.path, Some(TextPath::top(block)), "{word}");
            assert_eq!(found.status.is_empty(), line != 99, "{word}: {}", found.status);
        }
    }

    #[test]
    fn stale_disk_location_falls_back_through_text_heading_and_top() {
        let src = concat!(
            "# Title\n\n",
            "## Methods\n\n",
            "<details>\n<summary>Fold</summary>\n\n",
            "Shifted needle line inside details.\n\n",
            "</details>\n",
        );
        let doc = Document::open(src);
        let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = sections::places(&refs, 16.0);

        // Stale line 99 still finds needle inside closed <details> and unfolds it.
        let r1 = resolve_preview_location(
            &doc,
            Some(src),
            &places,
            &PeekLocation::LineCol {
                line: 99,
                col: 1,
                terms: vec!["needle".into()],
                link_text: None,
                fallback_heading: Some("Methods".into()),
            },
            false,
            None,
            None,
        );
        assert_eq!(
            r1.path,
            Some(TextPath {
                block: 2,
                steps: vec![Step::Details(1)],
                cell: None,
            })
        );
        assert!(r1.status.contains("匹配内容"));

        // Removed needle falls back to fallback_heading.
        let r2 = resolve_preview_location(
            &doc,
            Some(src),
            &places,
            &PeekLocation::LineCol {
                line: 99,
                col: 1,
                terms: vec!["gone-term".into()],
                link_text: None,
                fallback_heading: Some("Methods".into()),
            },
            false,
            None,
            None,
        );
        assert_eq!(r2.path, Some(TextPath::top(1)));
        assert!(r2.status.contains("最近小节"));

        // Missing needle and heading falls back to top with notice.
        let r3 = resolve_preview_location(
            &doc,
            Some(src),
            &places,
            &PeekLocation::LineCol {
                line: 99,
                col: 1,
                terms: vec!["nowhere".into()],
                link_text: None,
                fallback_heading: Some("Missing".into()),
            },
            false,
            None,
            None,
        );
        assert_eq!(r3.path, None);
        assert!(r3.status.contains("显示开头"));
    }

    #[test]
    fn preview_zoom_labels_and_tooltips_show_px_steps() {
        use marklore_core::i18n::{Lang, lang, set_lang};
        let prev = lang();
        assert_eq!(ZOOM_OUT_TIP, "减小预览字号（-1 px）");
        assert_eq!(ZOOM_RESET_TIP, "重置预览字号（{default} px）");
        assert_eq!(ZOOM_IN_TIP, "增大预览字号（+1 px）");
        set_lang(Lang::Zh);
        assert_eq!(
            super::super::zoom_reset_tip(),
            format!("重置预览字号（{} px）", crate::settings::PREVIEW_SIZE_DEFAULT)
        );
        set_lang(Lang::En);
        assert_eq!(
            super::super::zoom_reset_tip(),
            format!("Reset preview text size ({} px)", crate::settings::PREVIEW_SIZE_DEFAULT)
        );
        set_lang(prev);
    }

    /// Runs `run` with the preview of a window of its own, `text` the note open in it.
    #[cfg(feature = "shot")]
    fn with_preview(
        name: &str,
        text: &str,
        reduce_motion: bool,
        run: impl FnOnce(&Path, &gpui::Entity<super::super::NotePeek>, &mut gpui::VisualTestContext),
    ) {
        let dir = std::env::temp_dir().join(format!("marklore-preview-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("here.md");
        std::fs::write(&path, text).unwrap();
        let path = path.canonicalize().unwrap();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(reduce_motion));
        let style = crate::initial_text_style(&crate::settings::current());
        let (shell, vcx) = cx.add_window_view(|w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(path.clone()), Default::default(), style, "test-preview-mark", 18, dir.join("settings.cfg"), w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let peek = vcx.update(|_, cx| shell.read(cx).note_peek().clone());
        run(&path, &peek, vcx);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Frames enough for the card to load, open at its place and paint it there.
    #[cfg(feature = "shot")]
    fn paint_preview(vcx: &mut gpui::VisualTestContext) {
        for _ in 0..4 {
            vcx.run_until_parked();
            vcx.update(|w, cx| w.simulate_next_frame(cx));
        }
        vcx.run_until_parked();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_heading_and_a_backlink_are_marked_the_same_way_and_stand_level_with_the_text() {
        use super::super::arrival::Phase;

        let text = concat!(
            "Before\n\n",
            "## Target place\n\n",
            "words [first](a.md) and [first](b.md) end\n\n",
            "Text beside them\n\n",
            "| a | b |\n|---|---|\n| [x](a.md) | [y](b.md) |\n\n",
            "```\nlet needle = 1;\n```\n",
        );
        let link = |source: &str, name: &str| {
            let (ix, line) = text.lines().enumerate().find(|(_, l)| l.contains(source)).unwrap();
            PeekLocation::LineCol {
                line: ix + 1,
                col: line.find(source).unwrap() + 1,
                terms: Vec::new(),
                link_text: Some(name.into()),
                fallback_heading: None,
            }
        };
        let hit = PeekLocation::LineCol {
            line: 14,
            col: 1,
            terms: vec!["needle".into()],
            link_text: None,
            fallback_heading: None,
        };
        let cell = TextPath { cell: Some((1, 1)), ..TextPath::top(4) };
        with_preview("places", text, true, |path, peek, vcx| {
            for (location, target, words) in [
                (PeekLocation::Anchor("target-place".into()), TextPath::top(1), "Target place"),
                (link("[first](b.md)", "first"), TextPath::top(2), "first"),
                (link("[y](b.md)", "y"), cell, "y"),
                (hit, TextPath::top(5), "needle"),
            ] {
                vcx.update(|_, cx| {
                    let req = row_preview(path, peek.entity_id(), location.clone());
                    peek.update(cx, |pk, cx| pk.request(req, cx));
                });
                paint_preview(vcx);
                vcx.update(|_, cx| {
                    let pk = peek.read(cx);
                    assert_eq!(pk.arrival.phase.get(), Phase::Still, "{location:?}: motion is reduced");
                    let loaded = pk.loaded().expect("preview loaded");
                    loaded.sync_flats();
                    let places = loaded.places_to_mark();
                    assert_eq!(places.len(), 1, "{location:?}: {places:?}");

                    let flats = loaded.painted_flats.borrow();
                    let text_of = |at: &TextPath| flats.rows.iter().find(|(p, ..)| p == at).expect("painted");
                    let (_, bounds, layout, _) = text_of(&target);
                    // Of the two links of one name, the one asked for: the last.
                    let from = loaded.doc.flat(&target).unwrap().text.rfind(words).unwrap();
                    let place = layout.rects(from..from + words.len())[0];
                    assert_eq!(places[0].at.left(), bounds.left() + place.left(), "{location:?}");
                    assert_eq!(places[0].at.size.width, place.size.width, "{location:?}");
                    assert_eq!(places[0].code, target.block == 5, "{location:?}");
                    if matches!(target.block, 1 | 2) {
                        let (_, level, ..) = text_of(&TextPath::top(3));
                        assert_eq!(bounds.left(), level.left(), "{location:?}: no bar moves the text");
                    }
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn words_far_down_a_block_are_brought_in_sight() {
        let rows: String = (0..200).map(|r| format!("| row {r} | {} |\n", if r == 150 { "needle" } else { "x" })).collect();
        let words: String = (0..3000).map(|w| if w == 2500 { "thread " } else { "word " }).collect();
        let text = format!("Before\n\n| a | b |\n|---|---|\n{rows}\n{words}\n\nAfter\n");
        with_preview("far", &text, true, |path, peek, vcx| {
            for (term, block) in [("needle", 1), ("thread", 2), ("row 0", 1)] {
                let line = text.lines().position(|l| l.contains(term)).unwrap() + 1;
                let location = PeekLocation::LineCol {
                    line,
                    col: 1,
                    terms: vec![term.into()],
                    link_text: None,
                    fallback_heading: None,
                };
                vcx.update(|_, cx| {
                    let req = row_preview(path, peek.entity_id(), location);
                    peek.update(cx, |pk, cx| pk.request(req, cx));
                });
                paint_preview(vcx);
                vcx.update(|_, cx| {
                    let loaded = peek.read(cx).loaded().expect("preview loaded");
                    loaded.sync_flats();
                    assert_eq!(loaded.target_block, Some(block), "{term}");
                    let view = loaded.list.viewport_bounds();
                    let places = loaded.places_to_mark();
                    assert_eq!(places.len(), 1, "{term}: {places:?}");
                    let at = places[0].at;
                    assert!(at.top() >= view.top() && at.bottom() <= view.bottom(), "{term}: {at:?} in {view:?}");
                });
            }
        });
    }

    /// The property card of a preview shows the texts the note shows in Read: the title in the
    /// style of a heading, and in the rows each value as a text that can be selected.
    #[cfg(feature = "shot")]
    #[test]
    fn the_property_card_is_made_of_texts_like_the_rest_of_the_note() {
        use super::super::NotePeek;

        let text = "---\ntitle: My note\nsource: https://example.com/a\ntags: [x, y]\nuuid: u-1\n---\n\nBody\n\n# My note\n";
        with_preview("properties", text, true, |path, peek, vcx| {
            vcx.update(|_, cx| {
                let req = row_preview(path, peek.entity_id(), PeekLocation::Top);
                peek.update(cx, |pk, cx| pk.request(req, cx));
            });
            paint_preview(vcx);
            let slots = |pk: &NotePeek| -> Vec<TextPath> {
                let flats = pk.loaded().expect("preview loaded").painted_flats.borrow();
                flats.rows.iter().map(|(p, ..)| p.clone()).filter(|p| p.block == 0).collect()
            };
            let of_card = |upto: usize| -> Vec<TextPath> {
                (0..=upto).map(|slot| marklore_core::Document::frontmatter_card_path(0, slot)).collect()
            };
            vcx.update(|_, cx| {
                let pk = peek.read(cx);
                assert_eq!(slots(pk), of_card(0), "folded: the title alone");
                let flats = pk.loaded().unwrap().painted_flats.borrow();
                let size_of = |at: &TextPath| {
                    let (_, bounds, layout, _) = flats.rows.iter().find(|(p, ..)| p == at).expect("painted");
                    (bounds.size.height, layout.rects(0..layout.len())[0].size)
                };
                assert_eq!(size_of(&of_card(0)[0]), size_of(&TextPath::top(2)), "as the heading of the same words");
            });
            type Change = fn(&mut NotePeek, usize, &mut gpui::Context<NotePeek>);
            for (change, upto, copied) in [
                (NotePeek::toggle_prop_unfolded as Change, 3, "My note\nhttps://example.com/a\nx y\n\nBody\n\nMy note"),
                (NotePeek::toggle_prop_more as Change, 4, "My note\nhttps://example.com/a\nx y\nu-1\n\nBody\n\nMy note"),
                (NotePeek::toggle_prop_unfolded as Change, 0, "My note\n\nBody\n\nMy note"),
            ] {
                vcx.update(|_, cx| peek.update(cx, |pk, cx| {
                    change(pk, 0, cx);
                    assert!(slots(pk).is_empty(), "forgotten until they are painted again");
                }));
                paint_preview(vcx);
                vcx.update(|_, cx| {
                    assert_eq!(slots(peek.read(cx)), of_card(upto));
                    NotePeek::select_all(peek, cx);
                    assert_eq!(peek.read(cx).preview_selection_text(), copied);
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_fold_moves_in_the_card_as_in_the_note() {
        use crate::motion::fold_has_active;

        let text = "Before\n\n<details open>\n<summary>More</summary>\n\nInside\n\n</details>\n\nAfter\n";
        for still in [false, true] {
            with_preview(if still { "fold-still" } else { "fold" }, text, still, |path, peek, vcx| {
                let owner = peek.entity_id();
                vcx.update(|_, cx| {
                    let req = row_preview(path, owner, PeekLocation::Top);
                    peek.update(cx, |pk, cx| pk.request(req, cx));
                });
                paint_preview(vcx);
                let toggle = |vcx: &mut gpui::VisualTestContext| {
                    vcx.update(|_, cx| peek.update(cx, |pk, cx| pk.toggle_details(&TextPath::top(1), false, cx)));
                    vcx.run_until_parked();
                };
                let moving = |vcx: &mut gpui::VisualTestContext| vcx.update(|_, _| fold_has_active(owner));
                // The frames come by themselves: nothing here asks for a redraw.
                let settle = |vcx: &mut gpui::VisualTestContext| {
                    let mut frames = 0;
                    while moving(vcx) {
                        assert!(frames < 400, "the fold did not end");
                        frames += 1;
                        vcx.update(|w, cx| w.simulate_next_frame(cx));
                        vcx.run_until_parked();
                    }
                };
                let texts = |vcx: &mut gpui::VisualTestContext| {
                    vcx.update(|_, cx| {
                        let flats = peek.read(cx).loaded().expect("preview loaded").painted_flats.borrow();
                        flats.rows.iter().filter(|(p, ..)| p.block == 1).map(|(p, ..)| p.steps.clone()).collect::<Vec<_>>()
                    })
                };
                let (summary, body) = (vec![Step::Details(0)], vec![Step::Details(1)]);
                let open = vec![summary.clone(), body];
                let closed = vec![summary];
                assert_eq!(texts(vcx), open);

                toggle(vcx);
                assert_eq!(moving(vcx), !still);
                assert_eq!(texts(vcx), if still { closed.clone() } else { open.clone() }, "the body goes with the motion");
                settle(vcx);
                assert_eq!(texts(vcx), closed);

                toggle(vcx);
                assert_eq!(moving(vcx), !still);
                settle(vcx);
                assert_eq!(texts(vcx), open);

                // A press meets the rows where they come to rest.
                toggle(vcx);
                let beside = vcx.update(|_, cx| {
                    let flats = peek.read(cx).loaded().expect("preview loaded").painted_flats.borrow();
                    flats.rows.iter().find(|(p, ..)| p.block == 0).expect("painted").1.center()
                });
                vcx.simulate_mouse_down(beside, gpui::MouseButton::Left, gpui::Modifiers::default());
                assert!(!moving(vcx));
                assert_eq!(texts(vcx), closed);
                vcx.simulate_mouse_up(beside, gpui::MouseButton::Left, gpui::Modifiers::default());
            });
        }
    }

    /// A card for `term` at `line` and `col`, counted from one.
    #[cfg(feature = "shot")]
    fn term_at(line: usize, col: usize, term: &str) -> PeekLocation {
        PeekLocation::LineCol { line, col, terms: vec![term.into()], link_text: None, fallback_heading: None }
    }

    #[cfg(feature = "shot")]
    fn show(path: &Path, peek: &gpui::Entity<super::super::NotePeek>, vcx: &mut gpui::VisualTestContext, to: PeekLocation) {
        vcx.update(|_, cx| {
            let req = row_preview(path, peek.entity_id(), to);
            peek.update(cx, |pk, cx| pk.request(req, cx));
        });
        paint_preview(vcx);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_frame_of_the_mark_leaves_the_cards_rows_alone() {
        use super::super::arrival::{Phase, worked};
        use std::time::{Duration, Instant};
        with_preview("frames", "# First\n\ntext\n", false, |path, peek, vcx| {
            show(path, peek, vcx, PeekLocation::Anchor("first".into()));
            // The card is in, and no longer painted for its own motion.
            vcx.executor().advance_clock(crate::shell_style::motion::LINK_PREVIEW_CARD_IN * 2);
            paint_preview(vcx);
            let past = Instant::now();
            vcx.update(|_, cx| {
                peek.read(cx).arrival.phase.set(Phase::Playing(past + Duration::from_secs(60)));
                peek.update(cx, |_, cx| cx.notify());
            });
            vcx.run_until_parked();
            let count = || (worked::ROWS.with(|n| n.get()), worked::HITS.with(|n| n.get()));
            let before = count();
            assert!(before.0 > 0 && before.1 > 0, "{before:?}");
            // One frame on the way, which asks for the next, and the last one.
            for phase in [Phase::Playing(past + Duration::from_secs(60)), Phase::Playing(past - Duration::from_secs(2))] {
                vcx.update(|w, cx| {
                    let pk = peek.read(cx);
                    let flats = &pk.loaded().expect("preview loaded").painted_flats;
                    flats.borrow_mut().rows.clear();
                    pk.arrival.phase.set(phase);
                    assert!(w.simulate_next_frame(cx) > 0, "the mark asked for a frame");
                });
                vcx.run_until_parked();
            }
            vcx.update(|_, cx| {
                let pk = peek.read(cx);
                assert_eq!(pk.arrival.phase.get(), Phase::Still, "the mark was painted");
                assert!(pk.loaded().unwrap().painted_flats.borrow().rows.is_empty(), "the rows were not");
            });
            assert_eq!(count(), before, "rows drawn and hits worked out");
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_card_goes_to_the_hit_it_was_opened_for_and_marks_the_others_too() {
        let word = |r: usize| match r {
            3 => "needle",
            150 => "needle or needle",
            _ => "x",
        };
        let rows: String = (0..200).map(|r| format!("| row {r} | {} |\n", word(r))).collect();
        let text = format!("Before\n\n| a | b |\n|---|---|\n{rows}\nAfter\n");
        with_preview("carried", &text, true, |path, peek, vcx| {
            for (row, nth, marked) in [(3, 0, 1), (150, 0, 2), (150, 1, 2)] {
                let (ix, line) = text.lines().enumerate().find(|(_, l)| l.contains(&format!("| row {row} |"))).unwrap();
                let col = line.match_indices("needle").nth(nth).unwrap().0 + 1;
                show(path, peek, vcx, term_at(ix + 1, col, "needle"));
                vcx.update(|_, cx| {
                    let loaded = peek.read(cx).loaded().expect("preview loaded");
                    loaded.sync_flats();
                    let hit = loaded.hit.as_ref().expect("the hit is carried");
                    let cell = TextPath { cell: Some((row + 1, 1)), ..TextPath::top(1) };
                    let from = word(row).match_indices("needle").nth(nth).unwrap().0;
                    assert_eq!((&hit.path, hit.range.clone()), (&cell, from..from + "needle".len()));

                    let view = loaded.list.viewport_bounds();
                    let places = loaded.places_to_mark();
                    assert_eq!(places.len(), marked, "row {row}: {places:?}");
                    for place in places.iter() {
                        assert!(place.at.top() >= view.top() && place.at.bottom() <= view.bottom(), "row {row}: {place:?}");
                    }
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_hit_in_the_folded_part_of_a_code_box_marks_the_box() {
        let lines: String = (0..60)
            .map(|n| match n {
                1 => "let early = 1;\n",
                50 => "let needle = 1;\n",
                _ => "let x = 1;\n",
            })
            .collect();
        let text = format!("Before\n\n```\n{lines}```\n\nAfter\n");
        with_preview("folded", &text, true, |path, peek, vcx| {
            // The largest text: the folded box is taller than the card.
            crate::settings::set(crate::settings::Settings {
                preview_size: crate::settings::PREVIEW_SIZE_MAX,
                ..crate::settings::current()
            });
            for (term, hidden) in [("early", false), ("needle", true)] {
                let line = text.lines().position(|l| l.contains(term)).unwrap() + 1;
                show(path, peek, vcx, term_at(line, 1, term));
                vcx.update(|_, cx| {
                    let loaded = peek.read(cx).loaded().expect("preview loaded");
                    loaded.sync_flats();
                    let view = loaded.list.viewport_bounds();
                    let block = loaded.target_bounds.get().expect("the box is painted");
                    assert!(block.size.height > view.size.height, "{term}: {block:?} in {view:?}");
                    let places = loaded.places_to_mark();
                    assert_eq!(places.len(), 1, "{term}: {places:?}");
                    assert_eq!(places[0].at == block, hidden, "{term}: {places:?}");
                    assert_eq!(places[0].code, !hidden, "{term}");
                    assert!(block.top() >= view.top(), "{term}: the card stands at the top of the box");
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_hit_the_fold_hides_leaves_the_others_in_sight_marked() {
        let lines: String = (0..60).map(|n| if matches!(n, 1 | 50) { "let needle = 1;\n" } else { "let x = 1;\n" }).collect();
        let text = format!("Before\n\n```\n{lines}```\n\nAfter\n");
        with_preview("folded-too", &text, true, |path, peek, vcx| {
            let line = text.lines().count() - text.lines().rev().position(|l| l.contains("needle")).unwrap();
            show(path, peek, vcx, term_at(line, "let ".len() + 1, "needle"));
            vcx.update(|_, cx| {
                let loaded = peek.read(cx).loaded().expect("preview loaded");
                loaded.sync_flats();
                let hit = loaded.hit.as_ref().expect("the hit is carried");
                assert_eq!(Some(hit.range.start), loaded.doc.flat(&hit.path).unwrap().text.rfind("needle"));
                let block = loaded.target_bounds.get().expect("the box is painted");
                let places = loaded.places_to_mark();
                assert_eq!(places.len(), 2, "{places:?}");
                assert!(places.iter().any(|p| p.at == block && !p.code), "the box: {places:?}");
                let seen = places.iter().find(|p| p.code).expect("the hit in sight");
                assert!(block.contains(&seen.at.center()), "{seen:?} in {block:?}");
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_hit_in_a_footnotes_definition_marks_the_footnote_at_the_end() {
        let words: String = (0..60).map(|n| format!("Paragraph {n}\n\n")).collect();
        let text = format!("Word[^a] and[^b] here\n\n[^a]: The needle\n\n[^b]: Another\n\n{words}");
        with_preview("footnote", &text, true, |path, peek, vcx| {
            show(path, peek, vcx, term_at(3, text.lines().nth(2).unwrap().find("needle").unwrap() + 1, "needle"));
            vcx.update(|_, cx| {
                let loaded = peek.read(cx).loaded().expect("preview loaded");
                loaded.sync_flats();
                assert_eq!(loaded.target_block, Some(1));
                let row = loaded.target_row().expect("the footnotes are shown");
                assert_eq!(Some(row), loaded.last_visible);
                let view = loaded.list.viewport_bounds();
                let places = loaded.places_to_mark();
                assert_eq!(places.len(), 1, "{places:?}");
                let at = places[0].at;
                assert_eq!(Some(at), loaded.target_bounds.get());
                let flats = loaded.painted_flats.borrow();
                let (_, last, ..) = flats.rows.iter().find(|(p, ..)| p.block == row).expect("the last paragraph is painted");
                assert!(at.top() >= last.bottom(), "{at:?} below {last:?}");
                assert!(at.top() >= view.top() && at.bottom() <= view.bottom(), "{at:?} in {view:?}");
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_block_with_no_text_laid_out_is_marked_whole() {
        let text = "Before\n\n$$\n\\frac{a}{b}\n$$\n\n```\nlet a = 1;\n```\n\nAfter\n";
        let found = PeekLocation::LineCol {
            line: 4,
            col: 2,
            terms: vec!["frac".into()],
            link_text: None,
            fallback_heading: None,
        };
        with_preview("whole", text, true, |path, peek, vcx| {
            for (location, block) in
                [(found, 1), (PeekLocation::Anchor("L4C1".into()), 1), (PeekLocation::Anchor("L8C1".into()), 2)]
            {
                vcx.update(|_, cx| {
                    let req = row_preview(path, peek.entity_id(), location.clone());
                    peek.update(cx, |pk, cx| pk.request(req, cx));
                });
                paint_preview(vcx);
                vcx.update(|_, cx| {
                    let loaded = peek.read(cx).loaded().expect("preview loaded");
                    loaded.sync_flats();
                    assert_eq!(loaded.target_block, Some(block), "{location:?}");
                    let places = loaded.places_to_mark();
                    assert_eq!(places.len(), 1, "{location:?}: {places:?}");
                    assert_eq!(Some(places[0].at), loaded.target_bounds.get(), "{location:?}");
                    assert!(!places[0].code, "{location:?}: its line is on the page");
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_mark_comes_in_again_only_for_a_place_gone_to() {
        use super::super::NotePeek;
        use super::super::arrival::{Arrival, Phase};
        use gpui::{Context, Entity, VisualTestContext, Window};
        use std::rc::Rc;

        fn after(
            peek: &Entity<NotePeek>,
            vcx: &mut VisualTestContext,
            change: impl FnOnce(&mut NotePeek, &mut Window, &mut Context<NotePeek>),
        ) -> Rc<Arrival> {
            vcx.update(|w, cx| peek.update(cx, |pk, cx| change(pk, w, cx)));
            paint_preview(vcx);
            vcx.update(|_, cx| Rc::clone(&peek.read(cx).arrival))
        }

        let text = "# First\n\ntext\n\n# Next\n\nmore\n";
        with_preview("arrivals", text, false, |path, peek, vcx| {
            let list = peek.entity_id();
            let first = PeekLocation::Anchor("first".into());
            let opened = after(peek, vcx, |pk, _, cx| pk.request(row_preview(path, list, first.clone()), cx));
            assert_ne!(opened.phase.get(), Phase::Still, "a card opened");
            opened.phase.set(Phase::Still);

            let pinned = after(peek, vcx, |pk, w, cx| assert!(pk.toggle_pin(Some(w), cx)));
            assert!(Rc::ptr_eq(&opened, &pinned), "a pin");
            let sized = after(peek, vcx, |pk, _, cx| {
                let (style, size) = (pk.style.clone(), pk.preview_size + 2);
                pk.apply_settings(style, size, cx);
            });
            assert!(Rc::ptr_eq(&opened, &sized), "another text size");
            let read_again = after(peek, vcx, |pk, _, cx| {
                pk.start_load(path.to_owned(), None, first.clone(), pk.generation, cx);
            });
            assert!(Rc::ptr_eq(&opened, &read_again), "the note read again");
            assert_eq!(read_again.phase.get(), Phase::Still);

            let next = PeekLocation::Anchor("next".into());
            let followed = after(peek, vcx, |pk, _, cx| pk.navigate_pinned_in_place(path.to_owned(), next, cx));
            assert_ne!(followed.phase.get(), Phase::Still, "a link in the pinned card");
            let back = after(peek, vcx, |pk, _, cx| assert!(pk.go_history_back(cx)));
            assert_eq!(back.phase.get(), Phase::Still, "back");

            let again = after(peek, vcx, |pk, w, cx| {
                pk.toggle_pin(Some(w), cx);
                pk.request(row_preview(path, list, first), cx);
            });
            assert_ne!(again.phase.get(), Phase::Still, "the next row, or the same one again");
        });
    }

    #[test]
    fn cache_bundle_evicts_older_revision_of_same_note() {
        use super::super::insert_cache_bundle;
        let path = std::path::PathBuf::from("same.md");
        let p1 = prepare_preview_payload(
            path.clone(),
            None,
            "rev 1 ![a](a.png)\n".into(),
            false,
            &PeekLocation::Top,
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            false,
            None,
        );
        let p2 = prepare_preview_payload(
            path,
            None,
            "rev 2 ![b](b.png)\n".into(),
            false,
            &PeekLocation::Top,
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            false,
            None,
        );
        assert_eq!(p1.bundle.note_key, p2.bundle.note_key);
        assert_ne!(p1.bundle.key, p2.bundle.key);

        let mut cache = Vec::new();
        insert_cache_bundle(&mut cache, p1.bundle.clone());
        assert_eq!(cache.len(), 1);
        insert_cache_bundle(&mut cache, p2.bundle.clone());
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0].key, p2.bundle.key);
    }

    #[test]
    fn list_peek_hover_policy_preserves_card_clicks_and_explicit_mode() {
        use super::super::list_peek_hover_blocked;

        // Pressing/dragging inside the preview card never dismisses Explicit or Ctrl-hover previews.
        assert!(!list_peek_hover_blocked(true, false, false, false, true, true));
        assert!(!list_peek_hover_blocked(false, false, false, false, true, true));

        // Pressing outside dismisses hover previews, while Explicit previews rely on click-outside.
        assert!(list_peek_hover_blocked(false, false, false, false, true, false));
        assert!(!list_peek_hover_blocked(true, false, false, false, true, false));

        // `link_preview == Off` dismisses hover previews, never Explicit ones.
        assert!(list_peek_hover_blocked(false, true, false, false, false, false));
        assert!(!list_peek_hover_blocked(true, true, false, false, false, false));

        // Modal/menu or sidebar drag/resize always blocks both.
        assert!(list_peek_hover_blocked(true, false, true, false, false, true));
        assert!(list_peek_hover_blocked(true, false, false, true, false, true));
    }

    #[test]
    fn list_rows_keep_their_hover_while_their_card_is_open() {
        use super::super::{PeekListRow, PeekSourceKind, peek_list_row, row_lit};

        let tree = PeekSourceKind::TreeRow { path: "a.md".into() };
        let search = PeekSourceKind::SearchResult { row: 3 };
        let backlink = PeekSourceKind::BacklinkEntry { block_ix: 2, entry_ix: 1 };
        let prose = PeekSourceKind::ProseLink { href: "a.md".into() };
        // The tree asks for the note's path instead (`NotePeek::tree_row`).
        assert_eq!(peek_list_row(true, Some(&tree)), None);
        assert_eq!(peek_list_row(true, Some(&search)), Some(PeekListRow::Search(3)));
        assert_eq!(peek_list_row(true, Some(&backlink)), Some(PeekListRow::Backlink(2, 1)));
        let contents = PeekSourceKind::ContentsRow { list: gpui::EntityId::from(1u64), key: "a".into() };
        assert_eq!(peek_list_row(true, Some(&contents)), None);
        // Body links mark their source in the text, not as a row; a closed card marks nothing.
        assert_eq!(peek_list_row(true, Some(&prose)), None);
        assert_eq!(peek_list_row(false, Some(&search)), None);
        assert_eq!(peek_list_row(true, None), None);

        // The pointer moved onto the card: the row is no longer hovered but stays lit.
        let open = peek_list_row(true, Some(&search));
        assert!(row_lit(false, open, PeekListRow::Search(3)));
        assert!(!row_lit(false, open, PeekListRow::Search(4)));
        assert!(row_lit(true, None, PeekListRow::Search(4)));
        // The card closed: only the pointer lights a row.
        assert!(!row_lit(false, None, PeekListRow::Search(3)));
    }

    #[cfg(feature = "shot")]
    fn row_preview(path: &Path, list: gpui::EntityId, location: PeekLocation) -> super::super::PeekRequest {
        use super::super::{PeekRequest, PeekSourceKind, PeekTrigger};

        PeekRequest {
            path: path.to_owned(),
            library_root: None,
            location,
            placement: PeekPlacement::InlineRect(Bounds::new(point(px(300.0), px(80.0)), size(px(100.0), px(24.0)))),
            trigger: PeekTrigger::ListCtrlHover,
            source: PeekSourceKind::ContentsRow { list, key: "row".into() },
            return_focus: None,
            step: None,
            on_open: None,
            above_modal: false,
            live_doc: None,
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn clicking_a_web_link_in_a_pinned_or_transient_preview_asks_for_confirmation() {
        let dir = std::env::temp_dir().join(format!("marklore-preview-web-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("here.md");
        std::fs::write(&path, "[Example](https://example.com/docs)\n").unwrap();
        let path = path.canonicalize().unwrap();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&crate::settings::current());
        let (shell, vcx) = cx.add_window_view(|w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(path.clone()), Default::default(), style, "test-preview-web", 18, dir.join("settings.cfg"), w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let (ed, peek) = vcx.update(|_, cx| {
            let s = shell.read(cx);
            (s.editor().unwrap().clone(), s.note_peek().clone())
        });
        for pinned in [false, true] {
            vcx.update(|w, cx| {
                peek.update(cx, |pk, cx| {
                    pk.request(row_preview(&path, ed.entity_id(), PeekLocation::Top), cx);
                    if pinned {
                        assert!(pk.toggle_pin(Some(w), cx));
                    }
                });
            });
            vcx.run_until_parked();
            let pos = vcx.update(|w, cx| {
                w.draw(cx).clear(cx);
                let loaded = peek.read(cx).loaded().expect("preview loaded");
                loaded.sync_flats();
                let flats = loaded.painted_flats.borrow();
                let (_, bounds, layout, _) = &flats.rows[0];
                bounds.origin + layout.rects(layout.links[0].0.clone())[0].center()
            });
            vcx.simulate_mouse_move(pos, None, gpui::Modifiers::default());
            vcx.simulate_click(pos, gpui::Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|w, cx| {
                let dialog = ed.read(cx).modal_dialog.as_ref().expect("external link confirmation");
                assert_eq!(dialog.message.as_ref(), "https://example.com/docs");
                assert_eq!(peek.read(cx).is_visible(), pinned);
                ed.update(cx, |e, cx| e.close_dialog(w, cx));
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn opening_a_row_preview_passes_the_current_note_and_heading_to_the_host() {
        use super::super::{LivePreviewDoc, NotePeek, NotePeekHost};
        use gpui::AppContext;
        use std::{cell::RefCell, rc::Rc};

        let mut cx = gpui::TestAppContext::single();
        let vcx = cx.add_empty_window();
        let opened = Rc::new(RefCell::new(None));
        let record = opened.clone();
        let peek = vcx.update(|_, cx| {
            let doc = crate::editor::state_tests::test_editor("a.md".into(), "# First\n\n# Next\n", cx);
            let host = NotePeekHost {
                on_open_tab_doc: Rc::new(move |_, source, cx| Some(LivePreviewDoc::of(doc.read(cx), source))),
                on_open_note: Rc::new(move |path, anchor, _, _, _| *record.borrow_mut() = Some((path, anchor))),
                on_open_link: Rc::new(|_, _, _, _, _| {}),
                on_open_diagram: Rc::new(|_, _, _| {}),
                on_toast: Rc::new(|_, _| {}),
                active_note_info: Rc::new(|_| (None, false, false)),
                on_insert_link: Rc::new(|_, _, _, _| false),
                on_modal_opened: Rc::new(|_, _, _| {}),
                on_modal_closed: Rc::new(|_, _| {}),
                snap_guides: Rc::new(|_, _| Default::default()),
                settings_path: std::path::PathBuf::new(),
            };
            let style = crate::initial_text_style(&crate::settings::current());
            cx.new(|cx| NotePeek::new(style, host, cx))
        });
        for (path, heading) in [("a.md", "first"), ("b.md", "next")] {
            vcx.update(|w, cx| {
                let req = row_preview(Path::new("a.md"), peek.entity_id(), PeekLocation::Anchor("first".into()));
                peek.update(cx, |pk, cx| {
                    pk.request(req, cx);
                    if path == "b.md" {
                        assert!(pk.toggle_pin(Some(w), cx));
                        pk.navigate_pinned_in_place("b.md".into(), PeekLocation::Anchor("next".into()), cx);
                    }
                    pk.open_current(crate::editor::OpenDisposition::Default, w, cx);
                });
            });
            vcx.run_until_parked();
            assert_eq!(opened.borrow_mut().take(), Some((path.into(), Some(heading.into()))));
        }

        // Both row owners must use the path the pinned card passes to them.
        for search in [false, true] {
            open_moved_row(search);
        }
    }

    #[cfg(feature = "shot")]
    fn open_moved_row(search: bool) {
        use crate::editor::OpenDisposition;
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-moved-row-{search}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("new")).unwrap();
        let hub = dir.join("hub.md");
        let old = dir.join("old.md");
        let moved = dir.join("new/moved.md");
        std::fs::write(&hub, "# Hub\n").unwrap();
        std::fs::write(&old, "# First\n\ntarget [Hub](../hub.md)\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let original = crate::settings::current();
        let mut settings = original.clone();
        settings.open_in_current_tab = true;
        crate::settings::set(settings);
        let style = crate::initial_text_style(&crate::settings::current());
        let (shell, vcx) = cx.add_window_view(|w, cx| {
            crate::shell::Shell::new(None, Default::default(), style, "test-row", 18, dir.join("settings.cfg"), w, cx)
        });
        let (ed, peek) = vcx.update(|w, cx| shell.update(cx, |s, cx| {
            s.stop_disk_watch();
            s.open(&hub, OpenDisposition::Default, w, cx);
            (s.editor().unwrap().clone(), s.note_peek().clone())
        }));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            if search {
                shell.update(cx, |s, cx| {
                    s.search.as_mut().unwrap().show_test_hit(&old);
                    s.peek_library_result(0, false, false, w, cx);
                });
            } else {
                ed.update(cx, |e, cx| {
                    let entry = marklore_core::backlinks::BacklinkEntry {
                        source: old.clone(), name: "old.md".into(), fragment: String::new(),
                        section: String::new(), snippet: "target".into(), line: 3, column: 1,
                    };
                    e.backlinks.targets = vec![crate::backlinks::BacklinkTarget {
                        block_ix: 0, is_title: true, has_missing: false, count: 1, own_count: 1,
                        groups: vec![("Hub".into(), vec![entry])],
                    }];
                    e.open_backlinks_card(0, true, Bounds::default(), cx).unwrap();
                    e.peek_backlink_entry(0, false, w, cx);
                });
            }
            peek.update(cx, |pk, cx| {
                assert!(pk.toggle_pin(Some(w), cx));
                assert!(pk.is_loading());
                assert_eq!(pk.active_path(), Some(old.as_path()));
                std::fs::rename(&old, &moved).unwrap();
                pk.on_paths_moved(&[(old.clone(), moved.clone())], &marklore_core::treeops::CaseTwins::read([&old]), cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| peek.update(cx, |pk, cx| {
            assert_eq!(pk.active_path(), Some(moved.as_path()));
            assert_eq!(pk.loaded().unwrap().note_path, moved);
            assert!(pk.on_open.is_some());
            pk.open_current(OpenDisposition::NewTab, w, cx);
        }));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert_eq!(s.active_path(), Some(moved.as_path()));
            assert_eq!(s.tabs.len(), 2);
            assert_eq!(s.tabs[0].editor_id(), Some(ed.entity_id()));
            if search {
                assert_eq!(s.recent.entries.first(), Some(&crate::appshell::plain_path(&moved)));
            }
        });
        crate::settings::set(original);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn opening_a_link_preview_opens_the_note_it_shows_at_the_link_anchor() {
        use super::super::{NotePeek, NotePeekHost, PeekTrigger};
        use gpui::AppContext;
        use std::{cell::RefCell, rc::Rc};

        let dir = std::env::temp_dir().join(format!("marklore-prose-open-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a").join("sub")).unwrap();
        let host_file = dir.join("a").join("x.md");
        std::fs::write(&host_file, "# Here\n\nSee [y](sub/y.md#part) and [z](../z.md).\n").unwrap();
        std::fs::write(dir.join("a").join("sub").join("y.md"), "# Part\n\nbody\n").unwrap();
        std::fs::write(dir.join("z.md"), "# Z\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let vcx = cx.add_empty_window();
        let notes = Rc::new(RefCell::new(Vec::new()));
        let links = Rc::new(RefCell::new(Vec::new()));
        let (note_log, link_log) = (notes.clone(), links.clone());
        let peek = vcx.update(|_, cx| {
            let host = NotePeekHost {
                on_open_tab_doc: Rc::new(|_, _, _| None),
                on_open_note: Rc::new(move |path, anchor, _, _, _| note_log.borrow_mut().push((path, anchor))),
                on_open_link: Rc::new(move |base, dest, _, _, _| link_log.borrow_mut().push((base, dest))),
                on_open_diagram: Rc::new(|_, _, _| {}),
                on_toast: Rc::new(|_, _| {}),
                active_note_info: Rc::new(|_| (None, false, false)),
                on_insert_link: Rc::new(|_, _, _, _| false),
                on_modal_opened: Rc::new(|_, _, _| {}),
                on_modal_closed: Rc::new(|_, _| {}),
                snap_guides: Rc::new(|_, _| Default::default()),
                settings_path: std::path::PathBuf::new(),
            };
            let style = crate::initial_text_style(&crate::settings::current());
            cx.new(|cx| NotePeek::new(style, host, cx))
        });
        let show_and_open = |vcx: &mut gpui::VisualTestContext, dest: &str, pinned: bool| {
            vcx.update(|w, cx| {
                peek.update(cx, |pk, cx| {
                    let link = crate::links::HoveredLink {
                        path: TextPath::top(0),
                        range: 0..1,
                        dest: dest.into(),
                        title: String::new(),
                        anchor_bounds: Bounds::default(),
                    };
                    let at = PeekPlacement::InlineRect(Bounds::new(point(px(300.0), px(20.0)), size(px(80.0), px(20.0))));
                    let owner = cx.entity_id();
                    pk.show_prose_link(&host_file, None, &link, at, PeekTrigger::Explicit, owner, None, None, None, cx);
                    if pinned {
                        assert!(pk.toggle_pin(Some(w), cx));
                    }
                    pk.open_current(crate::editor::OpenDisposition::Default, w, cx);
                });
            });
            vcx.run_until_parked();
        };
        // Into a folder below and one above, from a card and from a pinned window.
        let y = dir.join("a").join("sub").join("y.md");
        for (dest, pinned, want, anchor) in [
            ("sub/y.md#part", false, y.clone(), Some("part")),
            ("sub/y.md#part", true, y, Some("part")),
            ("../z.md", false, dir.join("z.md"), None),
        ] {
            show_and_open(vcx, dest, pinned);
            assert_eq!(notes.borrow_mut().pop(), Some((want, anchor.map(String::from))), "{dest} pinned={pinned}");
            assert!(links.borrow().is_empty(), "{dest} pinned={pinned}");
        }
        // A heading of the same note still goes to the host's link opener, from the note holding the link.
        show_and_open(vcx, "#here", false);
        assert!(notes.borrow().is_empty());
        assert_eq!(links.borrow_mut().pop(), Some((host_file.clone(), "#here".to_string())));
        // So does a link to a note that does not exist, in a folder below: not resolved again from there.
        for pinned in [false, true] {
            show_and_open(vcx, "sub/missing.md", pinned);
            assert!(notes.borrow().is_empty(), "pinned={pinned}");
            assert_eq!(links.borrow_mut().pop(), Some((host_file.clone(), "sub/missing.md".to_string())), "pinned={pinned}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_press_a_menu_or_a_shortcut_ends_the_normal_link_hover_wait() {
        use gpui::{Modifiers, MouseButton, VisualTestContext};

        let dir = std::env::temp_dir().join(format!("marklore-prose-hover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("here.md");
        std::fs::write(&path, "# Here\n\nSee [this note](here.md).\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::modes::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(path), Default::default(), style, "test-hover", 18, settings, w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().unwrap());
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
        vcx.run_until_parked();
        let pending = |vcx: &mut VisualTestContext| vcx.update(|_, cx| ed.read(cx).prose_peek.has_pending());
        let hover = |vcx: &mut VisualTestContext| {
            vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
            let pos = vcx.update(|w, cx| {
                w.draw(cx).clear(cx);
                let (bounds, layout) = &ed.read(cx).painted[&TextPath::top(1)];
                bounds.origin + layout.rects(layout.links[0].0.clone())[0].center()
            });
            vcx.simulate_mouse_move(pos, None, Modifiers::default());
            assert!(pending(vcx));
            pos
        };
        let stays_closed = |vcx: &mut VisualTestContext| {
            vcx.executor().advance_clock(DEFAULT_DELAY * 2);
            vcx.run_until_parked();
            assert!(!pending(vcx));
            assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()));
        };

        hover(vcx);
        vcx.executor().advance_clock(DEFAULT_DELAY * 2);
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_prose_active()));
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.dismiss_link_preview(false, cx)));

        for button in [MouseButton::Left, MouseButton::Right] {
            let pos = hover(vcx);
            vcx.simulate_mouse_down(pos, button, Modifiers::default());
            assert!(!pending(vcx));
            vcx.simulate_mouse_up(pos, button, Modifiers::default());
            stays_closed(vcx);
        }
        assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_some()));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_ctx_menu(true, w, cx)));
        hover(vcx);
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu(point(px(40.0), px(500.0)), w, cx)));
        stays_closed(vcx);
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_ctx_menu(true, w, cx)));
        hover(vcx);
        vcx.simulate_modifiers_change(Modifiers { control: true, ..Default::default() });
        assert!(pending(vcx));
        vcx.simulate_keystrokes("ctrl-f");
        assert!(!pending(vcx));
        stays_closed(vcx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_size_keys_and_the_preview_size_buttons_step_their_own_size_by_one_px() {
        use gpui::{Modifiers, VisualTestContext};

        let dir = std::env::temp_dir().join(format!("marklore-own-sizes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("here.md");
        std::fs::write(&path, "# Here\n\nSee [this note](here.md).\n").unwrap();
        let mut s = crate::settings::current();
        s.body_size = crate::settings::BODY_SIZE_DEFAULT;
        s.preview_size = crate::settings::PREVIEW_SIZE_DEFAULT;
        crate::settings::set(s);
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::modes::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings = dir.join("settings.cfg");
        let file = settings.clone();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(path), Default::default(), style, "test-sizes", 18, file, w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().unwrap());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx));
            let fh = ed.read(cx).focus.clone();
            w.focus(&fh, cx);
        });
        vcx.run_until_parked();
        let sizes = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                (e.body_size, f32::from(e.style.size), shell.read(cx).note_peek().read(cx).preview_size())
            })
        };
        let saved = |key: &str| {
            let text = std::fs::read_to_string(&settings).unwrap_or_default();
            text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')?.parse::<u16>().ok())
        };

        vcx.simulate_keystrokes("ctrl-=");
        assert_eq!(sizes(vcx), (19, 19.0, 18));
        assert_eq!(saved("body_size"), Some(19));
        vcx.simulate_keystrokes("ctrl--");
        vcx.simulate_keystrokes("ctrl--");
        assert_eq!(sizes(vcx), (17, 17.0, 18));
        vcx.simulate_keystrokes("ctrl-0");
        assert_eq!(sizes(vcx), (18, 18.0, 18));
        assert_eq!(saved("body_size"), Some(18));

        vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
        let pos = vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let (bounds, layout) = &ed.read(cx).painted[&TextPath::top(1)];
            bounds.origin + layout.rects(layout.links[0].0.clone())[0].center()
        });
        vcx.simulate_mouse_move(pos, None, Modifiers::default());
        vcx.executor().advance_clock(DEFAULT_DELAY * 2);
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_prose_active()));
        let press = |vcx: &mut VisualTestContext, id: &str| {
            let at = vcx.update(|w, cx| {
                w.draw(cx).clear(cx);
                let btns = shell.read(cx).note_peek().read(cx).zoom_buttons_snapshot();
                btns.iter().find(|b| b.0 == id).and_then(|b| b.4).map(|r| r.center())
            });
            let at = at.unwrap_or_else(|| panic!("{id} not painted"));
            vcx.simulate_mouse_move(at, None, Modifiers::default());
            vcx.simulate_click(at, Modifiers::default());
            vcx.run_until_parked();
        };
        press(vcx, "preview-zoom-in");
        assert_eq!(sizes(vcx), (18, 18.0, 19));
        assert_eq!(saved("preview_size"), Some(19));
        press(vcx, "preview-zoom-out");
        press(vcx, "preview-zoom-out");
        assert_eq!(sizes(vcx), (18, 18.0, 17));
        press(vcx, "preview-zoom-reset");
        assert_eq!(sizes(vcx), (18, 18.0, 18));
        assert_eq!(saved("preview_size"), Some(18));
        assert_eq!(saved("body_size"), Some(18));

        // While the preview stays open, changing body size leaves preview size and layout unchanged.
        let gaps_before = vcx.update(|_, cx| {
            let pk = shell.read(cx).note_peek().read(cx);
            pk.loaded.as_ref().unwrap().places.iter().map(|p| p.space_above).collect::<Vec<_>>()
        });
        vcx.update(|w, cx| {
            let fh = ed.read(cx).focus.clone();
            w.focus(&fh, cx);
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("ctrl-=");
        vcx.run_until_parked();
        assert_eq!(sizes(vcx), (19, 19.0, 18));
        let gaps_after = vcx.update(|_, cx| {
            let pk = shell.read(cx).note_peek().read(cx);
            pk.loaded.as_ref().unwrap().places.iter().map(|p| p.space_above).collect::<Vec<_>>()
        });
        assert_eq!(gaps_after, gaps_before, "changing body size must not re-lay out the open preview");

        // Focusing the preview card routes Ctrl+= to the preview size alone.
        vcx.update(|w, cx| {
            let peek = shell.read(cx).note_peek().clone();
            peek.update(cx, |pk, cx| {
                let _ = pk.focus_card(w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("ctrl-=");
        vcx.run_until_parked();
        assert_eq!(sizes(vcx), (19, 19.0, 19));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_long_preview_is_laid_out_at_a_size_changed_while_it_loads() {
        use super::super::{NotePeek, NotePeekHost};
        use gpui::AppContext;
        use std::rc::Rc;

        let dir = std::env::temp_dir().join(format!("marklore-size-while-loading-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("long.md");
        std::fs::write(&note, "## Part\n\n- one\n  - two\n\nSome words of a paragraph.\n\n".repeat(1200)).unwrap();
        let mut cx = gpui::TestAppContext::single();
        let vcx = cx.add_empty_window();
        let settings_path = dir.join("settings.cfg");
        let peek = vcx.update(|_, cx| {
            let host = NotePeekHost {
                on_open_tab_doc: Rc::new(|_, _, _| None),
                on_open_note: Rc::new(|_, _, _, _, _| {}),
                on_open_link: Rc::new(|_, _, _, _, _| {}),
                on_open_diagram: Rc::new(|_, _, _| {}),
                on_toast: Rc::new(|_, _| {}),
                active_note_info: Rc::new(|_| (None, false, false)),
                on_insert_link: Rc::new(|_, _, _, _| false),
                on_modal_opened: Rc::new(|_, _, _| {}),
                on_modal_closed: Rc::new(|_, _| {}),
                snap_guides: Rc::new(|_, _| Default::default()),
                settings_path,
            };
            let style = crate::initial_text_style(&crate::settings::current());
            cx.new(|cx| NotePeek::new(style, host, cx))
        });
        let size = vcx.update(|_, cx| {
            let req = row_preview(&note, peek.entity_id(), PeekLocation::Top);
            peek.update(cx, |pk, cx| {
                pk.request(req, cx);
                assert!(pk.loaded.is_none() && pk.load_task.is_some());
                pk.step_preview_size(1, cx);
                pk.preview_size()
            })
        });
        let laid_out_at = |vcx: &mut gpui::VisualTestContext, size: u16| {
            vcx.update(|_, cx| {
                let pk = peek.read(cx);
                let loaded = pk.loaded.as_ref().unwrap();
                let blocks: Vec<&Block> = loaded.doc.blocks.iter().map(|e| &e.block).collect();
                assert_eq!(pk.preview_size(), size);
                let gaps = |places: &[sections::Place]| places.iter().map(|p| p.space_above).collect::<Vec<_>>();
                assert_eq!(gaps(&loaded.places), gaps(&sections::places(&blocks, size as f32)));
                assert_ne!(gaps(&loaded.places), gaps(&sections::places(&blocks, (size - 1) as f32)));
                blocks.len()
            })
        };
        // The first piece is in place, the whole note still being prepared.
        while !vcx.update(|_, cx| peek.read(cx).upgrade_task.is_some()) {
            assert!(vcx.executor().tick(), "the note was never shown in part");
        }
        let part = laid_out_at(vcx, size);
        vcx.update(|_, cx| peek.update(cx, |pk, cx| pk.step_preview_size(1, cx)));
        assert_eq!(laid_out_at(vcx, size + 1), part);
        vcx.run_until_parked();
        assert!(laid_out_at(vcx, size + 1) > part);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_note_not_drawn_since_its_reload_is_previewed_with_its_new_definitions() {
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let mut style = crate::editor::state_tests::test_style();
            style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
            crate::editor::Editor::from_text(
                "Note.md".into(),
                "a\n".into(),
                None,
                style,
                "test",
                crate::settings::BODY_SIZE_DEFAULT,
                Default::default(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |ed, cx| {
                ed.apply_document_text("a[^x]\n\n[^x]: note\n".into(), false, cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            ed.update(cx, |ed, cx| {
                let live = super::super::LivePreviewDoc::of(ed, false);
                assert_eq!((live.doc.blocks.len(), live.doc_rev), (2, ed.doc_rev()));
                assert!(live.footnotes.is_def_block(1), "the definition of the new text is known");
                let (live_px, live_places) = live.places.expect("drawn note must carry places");
                assert_eq!(live_px, f32::from(ed.body_size));
                assert_eq!(live_places.len(), 2);
                let next_size = ed.body_size + 1;
                ed.take_body_size(next_size, cx);
                let resized = super::super::LivePreviewDoc::of(ed, false);
                assert!(resized.places.is_none(), "places of the old size are not handed on");
            });
            w.draw(cx).clear(cx);
            ed.update(cx, |ed, _| {
                let next_size = ed.body_size;
                let resized = super::super::LivePreviewDoc::of(ed, false);
                let blocks: Vec<&Block> = resized.doc.blocks.iter().map(|e| &e.block).collect();
                let (px_after, places_after) = resized.places.expect("the next frame works the places out again");
                assert_eq!(px_after, f32::from(next_size));
                let gaps = |places: &[sections::Place]| places.iter().map(|p| p.space_above).collect::<Vec<_>>();
                assert_eq!(gaps(&places_after), gaps(&sections::places(&blocks, px_after)));
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn preview_size_change_updates_offscreen_heights_and_keeps_anchor() {
        let dir = std::env::temp_dir().join(format!("marklore-preview-offscreen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("long.md");
        std::fs::write(&note, "Paragraph text spanning enough words to make a tall preview note.\n\n".repeat(120)).unwrap();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(note.clone()), Default::default(), style, "test-offscreen", 18, settings_path, w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let target = dir.join("long.md");
        let peek = vcx.update(|_, cx| shell.read(cx).note_peek().clone());
        let req = row_preview(&target, peek.entity_id(), PeekLocation::Top);
        vcx.update(|_, cx| peek.update(cx, |pk, cx| pk.request(req, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let pk = peek.read(cx);
            let loaded = pk.loaded.as_ref().expect("preview loaded");
            loaded.list.scroll_to(gpui::ListOffset { item_ix: 50, offset_in_item: px(0.0) });
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let h0 = vcx.update(|_, cx| {
            f32::from(peek.read(cx).loaded.as_ref().unwrap().list.item_span(50).expect("row 50 height").1)
        });
        assert!(h0 > 0.0);
        vcx.update(|_, cx| {
            let loaded = peek.read(cx).loaded.as_ref().unwrap();
            loaded.list.scroll_to(gpui::ListOffset { item_ix: 50, offset_in_item: px(h0 * 0.5) });
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let (content0, top0, far0) = vcx.update(|_, cx| {
            let pk = peek.read(cx);
            let loaded = pk.loaded.as_ref().unwrap();
            let (_, content, _) = crate::scrollbar::estimated_metrics(&loaded.list);
            let far = loaded.list.item_span(110).expect("far preview row hint").1;
            (f32::from(content), loaded.list.logical_scroll_top(), f32::from(far))
        });
        assert!(top0.offset_in_item > px(0.0));
        vcx.update(|_, cx| peek.update(cx, |pk, cx| pk.step_preview_size(10, cx)));
        vcx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let (content1, top1, h1, far1) = vcx.update(|_, cx| {
            let pk = peek.read(cx);
            let loaded = pk.loaded.as_ref().unwrap();
            let (_, content, _) = crate::scrollbar::estimated_metrics(&loaded.list);
            let h = loaded.list.item_span(50).expect("row 50 height after zoom").1;
            let far = loaded.list.item_span(110).expect("far preview row hint after zoom").1;
            (f32::from(content), loaded.list.logical_scroll_top(), f32::from(h), f32::from(far))
        });
        assert!(content1 > content0, "expected off-screen preview heights to grow: {content0} -> {content1}");
        assert!(far1 > far0, "expected far preview row height to grow: {far0} -> {far1}");
        assert_eq!(top1.item_ix, top0.item_ix, "preview top row anchor must stay put");
        assert!(top1.offset_in_item > px(0.0), "preview offset must stay non-zero");
        let expected_off = f32::from(top0.offset_in_item) * (h1 / h0);
        assert!(
            (f32::from(top1.offset_in_item) - expected_off).abs() < 2.0,
            "offset={:?} expected={expected_off} h0={h0} h1={h1}",
            top1.offset_in_item
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn preview_size_change_keeps_folded_rows_zero() {
        let dir = std::env::temp_dir().join(format!("marklore-preview-folded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut text = String::from("## First\n\n");
        for i in 0..30 {
            text.push_str(&format!("Folded preview paragraph {i} with enough words.\n\n"));
        }
        text.push_str("## Second\n\n");
        for i in 0..30 {
            text.push_str(&format!("Visible preview paragraph {i} with enough words.\n\n"));
        }
        let note = dir.join("folded.md");
        std::fs::write(&note, text).unwrap();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.join("settings.cfg");
        let open = note.clone();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(open), Default::default(), style, "test-preview-folded", 18, settings_path, w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let peek = vcx.update(|_, cx| shell.read(cx).note_peek().clone());
        let req = row_preview(&note, peek.entity_id(), PeekLocation::Top);
        vcx.update(|_, cx| peek.update(cx, |pk, cx| pk.request(req, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            peek.update(cx, |pk, cx| pk.toggle_section(0, cx));
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let second_head = vcx.update(|_, cx| {
            let pk = peek.read(cx);
            let loaded = pk.loaded.as_ref().expect("preview loaded");
            assert!(loaded.sections.hidden(1, &loaded.folded_sections), "first section body should be folded");
            let s2 = (1..loaded.doc.blocks.len())
                .find(|&ix| !loaded.sections.hidden(ix, &loaded.folded_sections))
                .expect("second section head");
            loaded.list.scroll_to(gpui::ListOffset { item_ix: s2 + 15, offset_in_item: px(0.0) });
            s2
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        vcx.update(|_, cx| peek.update(cx, |pk, cx| pk.step_preview_size(10, cx)));
        vcx.update(|_, cx| {
            let pk = peek.read(cx);
            let loaded = pk.loaded.as_ref().unwrap();
            for ix in 1..second_head {
                assert_eq!(
                    loaded.list.item_span(ix).expect("folded preview hint").1,
                    px(0.0),
                    "folded preview row {ix} should remain zero height after size change"
                );
            }
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prepared_preview_at_size_recomputes_hints_when_only_line_height_changes() {
        let text = "Paragraph text spanning enough words to make multiple lines in the preview card.\n\n".repeat(20);
        let prepared = super::super::prep::prepare_preview_payload(
            std::path::PathBuf::from("lh.md"),
            None,
            text,
            false,
            &PeekLocation::Top,
            18.0,
            1.8,
            super::super::prep::PREVIEW_HINT_COL_W,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            false,
            None,
        );
        let sum_before: f32 = prepared.hints.iter().map(|h| f32::from(*h)).sum();
        let updated = prepared.at_size(18.0, 1.7);
        let sum_after: f32 = updated.hints.iter().map(|h| f32::from(*h)).sum();
        assert_eq!(updated.bundle.line_height, 1.7);
        assert!(sum_after < sum_before, "expected shorter hints for tighter line height: {sum_before} -> {sum_after}");
    }

    #[test]
    fn prepared_preview_for_window_applies_card_state_and_cached_width() {
        let many = format!("```rust\n{}```", "a\n".repeat(40));
        let long = format!("```rust\n{}\n```", "x".repeat(200));
        let diag = format!("```mermaid\ngraph TD\n{}```", "A-->B\n".repeat(20));
        let text = format!("{many}\n\n{long}\n\n{diag}\n");
        let prepared = super::super::prep::prepare_preview_payload(
            std::path::PathBuf::from("card.md"),
            None,
            text,
            false,
            &PeekLocation::Top,
            16.0,
            1.7,
            super::super::prep::PREVIEW_HINT_COL_W,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            false,
            None,
        );
        let folded_h = f32::from(prepared.hints[0]);
        let wrapped_h = f32::from(prepared.hints[1]);
        let diag_unbounded_h = f32::from(prepared.hints[2]);
        let mut code_open = HashSet::new();
        code_open.insert(TextPath::top(0));
        let mut code_unwrapped = HashSet::new();
        code_unwrapped.insert(TextPath::top(1));
        let updated = prepared.for_window(16.0, 1.7, 360.0, 200.0, Some(&code_open), Some(&code_unwrapped));
        assert!(f32::from(updated.hints[0]) > folded_h, "opened code block must grow");
        assert!(f32::from(updated.hints[1]) < wrapped_h, "unwrapped long code line must shrink");
        assert!(
            f32::from(updated.hints[2]) < diag_unbounded_h,
            "diagram row must reflect window viewport_h cap: unbounded={diag_unbounded_h} capped={:?}",
            updated.hints[2]
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn ctrl_wheel_over_preview_body_steps_size_without_scrolling() {
        let dir = std::env::temp_dir().join(format!("marklore-preview-wheel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("long.md");
        std::fs::write(&note, "Paragraph text spanning enough words to make a tall preview note.\n\n".repeat(120)).unwrap();
        let mut s = crate::settings::current();
        s.preview_size = crate::settings::PREVIEW_SIZE_DEFAULT;
        crate::settings::set(s);
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.join("settings.cfg");
        let open = note.clone();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(open), Default::default(), style, "test-wheel", 18, settings_path, w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let peek = vcx.update(|_, cx| shell.read(cx).note_peek().clone());
        let req = row_preview(&note, peek.entity_id(), PeekLocation::Top);
        vcx.update(|_, cx| peek.update(cx, |pk, cx| pk.request(req, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let (before_size, before_top, center) = vcx.update(|_, cx| {
            let pk = peek.read(cx);
            let loaded = pk.loaded.as_ref().expect("preview loaded");
            let top = loaded.list.logical_scroll_top();
            let bounds = pk.body_bounds.get().expect("preview body painted");
            (pk.preview_size(), (top.item_ix, f32::from(top.offset_in_item)), bounds.center())
        });
        vcx.simulate_mouse_move(center, None, gpui::Modifiers::default());
        vcx.simulate_event(gpui::ScrollEvent {
            position: center,
            delta: gpui::ScrollDelta::Lines(point(0.0, -1.0)),
            modifiers: gpui::Modifiers { control: true, ..Default::default() },
            touch_phase: gpui::TouchPhase::Moved,
            source: Default::default(),
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let (after_size, after_top) = vcx.update(|_, cx| {
            let pk = peek.read(cx);
            let loaded = pk.loaded.as_ref().unwrap();
            let top = loaded.list.logical_scroll_top();
            (pk.preview_size(), (top.item_ix, f32::from(top.offset_in_item)))
        });
        assert_eq!((after_size, after_top), (before_size - 1, before_top));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn disk_preview_checks_note_bytes() {
        use super::super::prep::prepare_disk_preview_fast;
        let dir = std::env::temp_dir().join(format!("marklore-preview-bytes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let samples = include!("../../../marklore-core/tests/fixtures/rules/note-bytes.rs");
        for (name, bytes, expected) in samples {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            let result = prepare_disk_preview_fast(
                path, None, &PeekLocation::Anchor("plan".into()), 16.0, 1.6, 512.0, false,
                crate::settings::ReadingStyle::Standard, None, true, false,
            );
            assert_eq!(result.is_ok(), expected.is_some(), "{name}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_piece_of_a_long_note_joins_no_break_to_an_inner_section() {
        use super::super::prep::prepare_disk_preview_fast;

        let dir = std::env::temp_dir().join(format!("marklore-partial-break-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let filler = "Paragraph filler line to push the note well past 32 KiB for partial scanning.\n\n".repeat(520);
        let path = dir.join("long.md");
        std::fs::write(&path, format!("## Top\n\n{filler}### Sub\n\nq\n\n---\n\n## Next\n\n{filler}")).unwrap();
        let joined = |allow_partial: bool| {
            let res = prepare_disk_preview_fast(
                path.clone(),
                None,
                &PeekLocation::Anchor("sub".into()),
                16.0,
                1.6,
                512.0,
                false,
                crate::settings::ReadingStyle::Standard,
                None,
                true,
                allow_partial,
            )
            .unwrap();
            assert_eq!(res.pending_upgrade.is_some(), allow_partial);
            let bundle = &res.prepared.bundle;
            let rule = bundle
                .doc
                .blocks
                .iter()
                .position(|e| matches!(e.block, Block::Raw { kind: marklore_core::RawKind::Rule, .. }))
                .expect("the break is in the piece");
            bundle.sections.joined_at(rule).map(str::to_string)
        };
        assert_eq!(joined(true), None, "the piece lacks Top, which ends there too");
        assert_eq!(joined(false).as_deref(), Some("top"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_preview_preserves_scanner_target_over_compatibility_alias() {
        use super::super::prep::prepare_disk_preview_fast;

        let dir = std::env::temp_dir().join(format!(
            "marklore-partial-compat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let filler = "Paragraph filler line to push the note well past 32 KiB for partial scanning.\n\n".repeat(520);

        // Case 1 (review-slug2 #2): `## AX` at start, `## [A](x-1)` before second `## AX`.
        let p1 = dir.join("ax.md");
        std::fs::write(&p1, format!("## AX\n\n{filler}## [A](x-1)\n\n## AX\n")).unwrap();
        let res1 = prepare_disk_preview_fast(
            p1,
            None,
            &PeekLocation::Anchor("ax-1".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            true,
            true,
        )
        .unwrap();
        assert!(res1.pending_upgrade.is_some(), "expected partial slice");
        let tp1 = res1.prepared.target_path.expect("target path");
        let txt1 = res1.prepared.bundle.doc.flat(&tp1).unwrap().text;
        assert_eq!(txt1, "AX", "partial preview picked compatibility alias instead of second AX");

        // Case 2 (review-slug2b #1): two `## Topic` > 32 KiB apart, followed by list with `## [Top](ic-1)`.
        let p2 = dir.join("topic.md");
        std::fs::write(
            &p2,
            format!(
                "## Topic\n\n{filler}## Topic\n\n- ## Intro\n\n  <div>\n  ## Ghost\n  </div>\n\n  ## [Top](ic-1)\n"
            ),
        )
        .unwrap();
        let res2 = prepare_disk_preview_fast(
            p2,
            None,
            &PeekLocation::Anchor("topic-1".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            true,
            true,
        )
        .unwrap();
        assert!(res2.pending_upgrade.is_some(), "expected partial slice");
        let tp2 = res2.prepared.target_path.expect("target path");
        let txt2 = res2.prepared.bundle.doc.flat(&tp2).unwrap().text;
        assert_eq!(txt2, "Topic", "partial preview picked compatibility alias instead of second Topic");

        // Case 3 (review-slug2 #5): quoted Setext heading `> A\n> ===` before a large filler
        // and later `## A` must fall back to full parse and resolve `#a` to the quote (block 0)
        // and `#a-1` to the later heading (last block).
        let p3 = dir.join("quoted-setext.md");
        std::fs::write(&p3, format!("> A\n> ===\n\n{filler}## A\n")).unwrap();
        let res3a = prepare_disk_preview_fast(
            p3.clone(),
            None,
            &PeekLocation::Anchor("a".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            true,
            true,
        )
        .unwrap();
        assert!(res3a.pending_upgrade.is_none(), "expected full parse for quoted Setext");
        let tp3a = res3a.prepared.target_path.expect("target path for #a");
        assert_eq!(tp3a.block, 0, "#a resolved to later heading instead of quoted Setext");
        assert_eq!(res3a.prepared.bundle.doc.flat(&tp3a).unwrap().text, "A");

        let res3b = prepare_disk_preview_fast(
            p3,
            None,
            &PeekLocation::Anchor("a-1".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            true,
            true,
        )
        .unwrap();
        assert!(res3b.pending_upgrade.is_none(), "expected full parse for quoted Setext");
        let tp3b = res3b.prepared.target_path.expect("target path for #a-1");
        assert_eq!(tp3b.block, res3b.prepared.bundle.doc.blocks.len() - 1);
        assert_eq!(res3b.prepared.bundle.doc.flat(&tp3b).unwrap().text, "A");

        // Case 4 (review-links7 #1): inline code `` `<span id="topic">` `` before `## Topic`
        // in the same slice must not hijack `#topic`; full parse resolves to `## Topic`.
        let p4 = dir.join("inline-code-anchor.md");
        std::fs::write(
            &p4,
            format!("{filler}Example `<span id=\"topic\">` in code.\n\n## Topic\n"),
        )
        .unwrap();
        let res4 = prepare_disk_preview_fast(
            p4,
            None,
            &PeekLocation::Anchor("topic".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            true,
            true,
        )
        .unwrap();
        let tp4 = res4.prepared.target_path.expect("target path for #topic");
        assert_eq!(
            res4.prepared.bundle.doc.flat(&tp4).unwrap().text,
            "Topic",
            "preview jumped to fake anchor inside inline code instead of ## Topic"
        );

        // A target inside the first heading comes before the second heading of
        // the same name, in the slice as in the whole note.
        let p5 = dir.join("inline-tag-in-heading.md");
        let long_filler = "A plain paragraph.\n\n".repeat(5_120);
        let whole = format!("## Topic <a title=\"x > y\" id = \"topic-1\"></a>\n\n{long_filler}## Topic\n");
        std::fs::write(&p5, &whole).unwrap();
        let res5 = prepare_disk_preview_fast(
            p5,
            None,
            &PeekLocation::Anchor("topic-1".into()),
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            true,
            true,
        )
        .unwrap();
        assert!(res5.pending_upgrade.is_some(), "the slice holds the target");
        let tp5 = res5.prepared.target_path.expect("target path for #topic-1");
        assert_eq!(tp5.block, 0);
        let in_whole = crate::links::find_anchor_path(&Document::open(&whole), "topic-1");
        assert_eq!(in_whole.map(|(path, _)| path), Some(tp5));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_name_and_prepared_header_use_heading_or_folder_for_index_pages() {
        let dir = std::env::temp_dir().join(format!("marklore-preview-idx-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let guide = dir.join("Guide");
        let titled = dir.join("Titled");
        std::fs::create_dir_all(&guide).unwrap();
        std::fs::create_dir_all(&titled).unwrap();
        let guide_idx = guide.join("_目录.md");
        let titled_idx = titled.join("SUMMARY.md");
        let note = guide.join("note.md");
        std::fs::write(&guide_idx, "- [A](a.md)\n").unwrap();
        std::fs::write(&titled_idx, "# Heading\n\n- [A](a.md)\n").unwrap();
        std::fs::write(&note, "# Note Title\n").unwrap();

        assert_eq!(preview_name(&guide_idx), "Guide");
        assert_eq!(preview_name(&titled_idx), "Titled");
        assert_eq!(preview_name(&note), "note.md");

        let prep_plain = prepare_preview_payload(
            guide_idx.clone(),
            Some(&dir),
            "- [A](a.md)\n".to_string(),
            false,
            &PeekLocation::Top,
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            true,
            None,
        );
        assert_eq!(prep_plain.name, "Guide");

        let prep_live_heading = prepare_preview_payload(
            guide_idx,
            Some(&dir),
            "# Live Guide\n\n- [A](a.md)\n".to_string(),
            true,
            &PeekLocation::Top,
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            true,
            None,
        );
        assert_eq!(prep_live_heading.name, "Live Guide");

        let prep_removed_heading = prepare_preview_payload(
            titled_idx,
            Some(&dir),
            "- [A](a.md)\n".to_string(),
            true,
            &PeekLocation::Top,
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            true,
            None,
        );
        assert_eq!(prep_removed_heading.name, "Titled");

        let prep_note = prepare_preview_payload(
            note,
            Some(&dir),
            "# Note Title\n".to_string(),
            false,
            &PeekLocation::Top,
            16.0,
            1.6,
            512.0,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            true,
            None,
        );
        assert_eq!(prep_note.name, "note.md");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gate_matches_heading_anchors_rule_table() {
        let table = include_str!("../../../marklore-core/tests/fixtures/rules/heading-anchors.tsv");
        let mut parts = Vec::new();
        let mut want = Vec::new();
        let mut legacies: Vec<(usize, String)> = Vec::new();
        let mut shadows: Vec<(String, String)> = Vec::new();
        let mut ambigs: Vec<String> = Vec::new();
        for (k, line) in table.lines().skip(1).enumerate() {
            let cols: Vec<&str> = line.split('\t').collect();
            let md = cols[1].replace("␊", "\n").replace("<BOM>", "\u{feff}");
            parts.push(md);
            want.push(cols[3].to_string());
            for old in [cols[4], cols[5], cols[6]] {
                if let Some(target) = old.strip_prefix("shadow:") {
                    shadows.push((target.to_string(), target.to_string()));
                } else if old != "-" && old != "none" && old != cols[3] {
                    legacies.push((k, old.to_string()));
                }
            }
            if cols[7] != "-" && !ambigs.iter().any(|a| a == cols[7]) {
                ambigs.push(cols[7].to_string());
            }
        }
        let src = format!("{}\n\n[r]: bar.md\n[Logo]: logo.png\n\n[^1]: x\n", parts.join("\n\n"));
        let doc = Document::open(&src);
        let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = sections::places(&refs, 16.0);
        let htable = marklore_core::slug::HeadingTable::from_doc_and_source(&doc, &src);
        let heads = htable.headings();
        assert_eq!(heads.len(), want.len());

        for (k, (head, anchor)) in heads.iter().zip(want.iter()).enumerate() {
            assert_eq!(&head.id, anchor, "row {k}");
            let (found, _) = crate::links::find_anchor_path(&doc, anchor)
                .unwrap_or_else(|| panic!("find_anchor_path missing {anchor}"));
            assert_eq!(found, head.path, "find_anchor_path {anchor}");
            let (preview_path, _) =
                resolve_preview_target(&doc, &src, &places, Some(anchor), false);
            assert_eq!(preview_path.map(|p| p.block), Some(head.path.block), "preview {anchor}");
        }
        for (k, old) in legacies {
            let (found, _) = crate::links::find_anchor_path(&doc, &old)
                .unwrap_or_else(|| panic!("legacy anchor missing: {old}"));
            assert_eq!(found, heads[k].path, "legacy anchor {old}");
        }
        for (old, owner) in shadows {
            let owner_head = heads.iter().find(|h| h.id == owner).unwrap();
            let (found, _) = crate::links::find_anchor_path(&doc, &old)
                .unwrap_or_else(|| panic!("shadow anchor missing: {old}"));
            assert_eq!(found, owner_head.path, "shadow anchor {old} should hit {owner}");
        }
        for amb in ambigs {
            assert_eq!(crate::links::find_anchor_path(&doc, &amb), None, "ambiguous {amb}");
        }
        assert_eq!(crate::links::find_anchor_path(&doc, "x-y"), None, "bare `<` must not eat text before HTML tag");
        let picker = crate::linkpicker::live_self_target(Path::new("n.md"), &src);
        let picker_ids: Vec<&str> = picker
            .anchors
            .iter()
            .filter(|a| a.kind == marklore_core::backlinks::AnchorKind::Heading)
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(picker_ids, want.iter().map(String::as_str).collect::<Vec<_>>());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn ctrl_wheel_entries_agree_and_touchpad_keeps_bubble_open() {
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};
        use marklore_core::edit::Caret;

        fn scroll_ev(position: gpui::Point<gpui::Pixels>, ctrl: bool, delta: ScrollDelta) -> PlatformInput {
            PlatformInput::Scroll(ScrollEvent {
                position,
                delta,
                modifiers: Modifiers {
                    control: ctrl,
                    ..Default::default()
                },
                touch_phase: TouchPhase::Moved,
                source: Default::default(),
            })
        }

        fn send_scroll(
            vcx: &mut gpui::VisualTestContext,
            position: gpui::Point<gpui::Pixels>,
            ctrl: bool,
            delta: ScrollDelta,
        ) {
            vcx.simulate_mouse_move(position, None, Modifiers::default());
            vcx.update(|w, cx| {
                w.dispatch_event(scroll_ev(position, ctrl, delta), cx);
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
        }

        // The bubble learns where its selection stands from the frame after a
        // zoom, and is drawn in the next one.
        fn bubble_shown_again(
            vcx: &mut gpui::VisualTestContext,
            ed: &gpui::Entity<crate::editor::Editor>,
        ) -> bool {
            vcx.update(|w, cx| w.simulate_next_frame(cx));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
            vcx.update(|_, cx| ed.read(cx).bubble.is_shown())
        }

        fn list_top(list: &gpui::ListState) -> (usize, f32) {
            let t = list.logical_scroll_top();
            (t.item_ix, f32::from(t.offset_in_item))
        }

        #[derive(Clone, Copy)]
        struct RuleRow {
            case: &'static str,
            ctrl: bool,
            delta: ScrollDelta,
            want: crate::smooth_scroll::CtrlWheel,
        }

        let table = include_str!("../../../marklore-core/tests/fixtures/rules/ctrl-wheel.tsv");
        let rows: Vec<RuleRow> = table
            .lines()
            .skip(1)
            .map(|line| {
                let cols: Vec<&str> = line.split('\t').collect();
                let [case, ctrl, kind, dx, dy, want] = cols[..] else {
                    panic!("bad ctrl-wheel row: {line}");
                };
                let dx: f32 = dx.parse().unwrap();
                let dy: f32 = dy.parse().unwrap();
                let delta = match kind {
                    "lines" => ScrollDelta::Lines(point(dx, dy)),
                    "pages" => ScrollDelta::Pages(point(dx, dy)),
                    "pixels" => ScrollDelta::Pixels(point(px(dx), px(dy))),
                    other => panic!("{case}: unknown kind {other}"),
                };
                let want = match want {
                    "pass" => crate::smooth_scroll::CtrlWheel::Pass,
                    "swallow" => crate::smooth_scroll::CtrlWheel::Swallow,
                    "zoom:+1" => crate::smooth_scroll::CtrlWheel::Zoom(1),
                    "zoom:-1" => crate::smooth_scroll::CtrlWheel::Zoom(-1),
                    other => panic!("{case}: unknown action {other}"),
                };
                RuleRow {
                    case,
                    ctrl: ctrl == "yes",
                    delta,
                    want,
                }
            })
            .collect();

        let dir = std::env::temp_dir().join(format!("marklore-ctrl-wheel-entries-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("settings.cfg");
        let default_size = crate::settings::BODY_SIZE_DEFAULT;
        let max_size = crate::settings::BODY_SIZE_MAX;
        let touchpad = ScrollDelta::Pixels(point(px(0.0), px(-40.0)));
        let sideways = ScrollDelta::Lines(point(2.0, 0.0));
        let notch_up = ScrollDelta::Lines(point(0.0, 1.0));
        let notch_down = ScrollDelta::Lines(point(0.0, -1.0));

        // 1. Note body: run every ctrl-wheel.tsv row, plus non-scrolling plain wheels,
        // max-size no-op, and touchpad coasting window.
        {
            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let text: String = (0..120).map(|i| format!("Alpha beta gamma delta paragraph {i}.\n\n")).collect();
            let sp = settings_path.clone();
            let (ed, vcx) = cx.add_window_view(move |_, cx| {
                let mut style = crate::editor::state_tests::test_style();
                style.size = px(f32::from(default_size));
                crate::editor::Editor::from_text(
                    "body.md".into(),
                    text,
                    None,
                    style,
                    "test-wheel",
                    default_size,
                    sp,
                    cx,
                )
            });
            vcx.simulate_resize(size(px(1000.0), px(700.0)));
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();

            let open_popups = |vcx: &mut gpui::VisualTestContext, block_ix: usize| {
                vcx.update(|w, cx| {
                    ed.update(cx, |e, cx| {
                        e.anchor = Some(Caret { path: TextPath::top(block_ix), at: 0 });
                        e.caret = Caret { path: TextPath::top(block_ix), at: 5 };
                        let bl_ix = block_ix + 1;
                        e.backlinks.targets = vec![crate::backlinks::BacklinkTarget {
                            block_ix: bl_ix,
                            is_title: false,
                            has_missing: false,
                            count: 1,
                            own_count: 1,
                            groups: vec![("组".into(), vec![marklore_core::backlinks::BacklinkEntry {
                                source: std::path::PathBuf::from("a.md"),
                                name: "a.md".into(),
                                fragment: String::new(),
                                section: String::new(),
                                snippet: "hit".into(),
                                line: 1,
                                column: 1,
                            }])],
                        }];
                        let anchor = Bounds::new(point(px(20.0), px(20.0)), size(px(20.0), px(16.0)));
                        let _ = e.open_backlinks_card(bl_ix, false, anchor, cx);
                        w.focus(&e.focus, cx);
                        cx.notify();
                    })
                });
                vcx.run_until_parked();
                vcx.update(|w, cx| w.simulate_next_frame(cx));
                vcx.run_until_parked();
                vcx.update(|w, cx| w.draw(cx).clear(cx));
                vcx.run_until_parked();
            };

            let scroll_mid = |vcx: &mut gpui::VisualTestContext, top_ix: usize| {
                vcx.update(|w, cx| {
                    ed.update(cx, |e, cx| {
                        e.list.scroll_to(gpui::ListOffset { item_ix: top_ix, offset_in_item: px(0.0) });
                        cx.notify();
                    });
                    w.draw(cx).clear(cx);
                });
                vcx.run_until_parked();
            };

            // Point 1: plain wheels that do not move the page keep floats open.
            open_popups(vcx, 0);
            let (pos, top_start) = vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert!(e.bubble.is_shown(), "body setup: bubble shown");
                assert!(e.backlinks.card.is_some(), "body setup: backlinks card open");
                let view = e.list.viewport_bounds();
                let pos = point(view.center().x, view.bottom() - px(80.0));
                assert!(!e.backlinks.card_bounds().is_some_and(|b| b.contains(&pos)));
                (pos, list_top(&e.list))
            });
            for (label, delta) in [("plain-sideways", sideways), ("plain-up-at-top", notch_up)] {
                crate::smooth_scroll::clear_touchpad_memory_for_test();
                send_scroll(vcx, pos, false, delta);
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    assert_eq!(list_top(&e.list), top_start, "body {label}: scroll unchanged");
                    assert!(e.bubble.is_shown(), "body {label}: bubble stays open");
                    assert!(e.backlinks.card.is_some(), "body {label}: backlinks stays open");
                });
            }

            // Wheel over the backlinks card (without scrolling body) keeps floats open.
            let card_pos = vcx.update(|_, cx| ed.read(cx).backlinks.card_bounds().expect("card bounds").center());
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            send_scroll(vcx, card_pos, false, notch_up);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(list_top(&e.list), top_start, "body over backlinks card: scroll unchanged");
                assert!(e.bubble.is_shown(), "body over backlinks card: bubble stays open");
                assert!(e.backlinks.card.is_some(), "body over backlinks card: backlinks stays open");
            });

            // Every row of ctrl-wheel.tsv on the note body (scrolled to the middle): with the
            // caret's block at the top of the page, and with it near the middle, where an
            // ordinary step leaves it on screen.
            for (row, top_ix) in rows.iter().flat_map(|row| [(row, 40), (row, 35)]) {
                crate::smooth_scroll::forget_glides_for_test();
                vcx.update(|_, cx| ed.update(cx, |e, cx| e.set_body_size(default_size, cx)));
                // The new size holds the caret's line when it is drawn; only then the page goes elsewhere.
                vcx.update(|w, cx| w.draw(cx).clear(cx));
                scroll_mid(vcx, top_ix);
                open_popups(vcx, 40);
                let caret_row = |e: &crate::editor::Editor| {
                    e.list.bounds_for_item(40).expect("the caret's row is on screen").top()
                };
                let (top_before, caret_before) = vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    (list_top(&e.list), caret_row(e))
                });
                assert_eq!(top_before, (top_ix, 0.0), "body {}: setup: the page starts there", row.case);
                send_scroll(vcx, pos, row.ctrl, row.delta);
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    match row.want {
                        crate::smooth_scroll::CtrlWheel::Pass => {
                            assert_eq!(e.body_size, default_size, "body {}: size unchanged", row.case);
                            assert_ne!(list_top(&e.list), top_before, "body {}: scrolled", row.case);
                            assert!(e.backlinks.card.is_none(), "body {}: backlinks closed after real scroll", row.case);
                        }
                        crate::smooth_scroll::CtrlWheel::Swallow => {
                            assert_eq!(e.body_size, default_size, "body {}: size unchanged", row.case);
                            assert_eq!(list_top(&e.list), top_before, "body {}: scroll unchanged", row.case);
                            assert!(e.bubble.is_shown(), "body {}: bubble stays open", row.case);
                            assert!(e.backlinks.card.is_some(), "body {}: backlinks stays open", row.case);
                        }
                        crate::smooth_scroll::CtrlWheel::Zoom(step) => {
                            let want_size = (default_size as i16 + step) as u16;
                            assert_eq!(e.body_size, want_size, "body {}: size stepped", row.case);
                            if top_ix == 40 {
                                assert_eq!(list_top(&e.list), top_before, "body {}: scroll unchanged", row.case);
                            }
                            // The rows above grow or shrink; the line with the caret stays where it is.
                            let caret_after = caret_row(e);
                            assert!(
                                (caret_after - caret_before).abs() < px(3.0),
                                "body {}: the caret's line stays: {caret_before} -> {caret_after}",
                                row.case
                            );
                            assert!(e.backlinks.card.is_none(), "body {}: backlinks closed after zoom", row.case);
                        }
                    }
                });
                // A plain step takes the block out of view when it stood at the top.
                let selection_in_view = match row.want {
                    crate::smooth_scroll::CtrlWheel::Zoom(_) => true,
                    crate::smooth_scroll::CtrlWheel::Pass => top_ix == 35,
                    crate::smooth_scroll::CtrlWheel::Swallow => false,
                };
                if selection_in_view {
                    assert!(bubble_shown_again(vcx, &ed), "body {}: bubble stays with its selection after scroll/zoom", row.case);
                }
            }

            // Max-size no-op keeps floats open.
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            vcx.update(|_, cx| ed.update(cx, |e, cx| e.set_body_size(max_size, cx)));
            vcx.run_until_parked();
            open_popups(vcx, 40);
            let top_max = vcx.update(|_, cx| list_top(&ed.read(cx).list));
            send_scroll(vcx, pos, true, notch_up);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.body_size, max_size, "body max: size clamped");
                assert_eq!(list_top(&e.list), top_max, "body max: scroll unchanged");
                assert!(e.bubble.is_shown(), "body max: bubble stays open");
                assert!(e.backlinks.card.is_some(), "body max: backlinks stays open");
            });

            // Point 4: touchpad coasting window swallows Ctrl+Lines within 80 ms and zooms after.
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            vcx.update(|_, cx| ed.update(cx, |e, cx| e.set_body_size(default_size, cx)));
            vcx.run_until_parked();
            open_popups(vcx, 40);
            send_scroll(vcx, pos, true, touchpad);
            vcx.executor().advance_clock(std::time::Duration::from_millis(40));
            send_scroll(vcx, pos, true, notch_up);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.body_size, default_size, "body coasting 40ms: swallowed");
                assert!(e.bubble.is_shown(), "body coasting 40ms: bubble stays open");
            });
            vcx.executor().advance_clock(std::time::Duration::from_millis(81));
            send_scroll(vcx, pos, true, notch_up);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.body_size, default_size + 1, "body after coasting: zoomed");
                assert!(e.backlinks.card.is_none(), "body after coasting: backlinks closed");
            });
            crate::smooth_scroll::clear_touchpad_memory_for_test();
        }

        // 2. Source pane: every row of ctrl-wheel.tsv + ctx_menu scroll semantics + split zoom closes editor floats.
        {
            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let text: String = (0..200).map(|i| format!("line {i}\n")).collect();
            let sp = settings_path.clone();
            let (ed, vcx) = cx.add_window_view(move |_, cx| {
                let mut style = crate::editor::state_tests::test_style();
                style.size = px(f32::from(default_size));
                crate::editor::Editor::from_text(
                    "src.md".into(),
                    text,
                    None,
                    style,
                    "test-wheel",
                    default_size,
                    sp,
                    cx,
                )
            });
            vcx.simulate_resize(size(px(1000.0), px(700.0)));
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Source, w, cx)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
            let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
            let pos = vcx.update(|_, cx| src.read(cx).list.viewport_bounds().center());

            for row in &rows {
                crate::smooth_scroll::clear_touchpad_memory_for_test();
                vcx.update(|w, cx| {
                    ed.update(cx, |e, cx| e.set_body_size(default_size, cx));
                    src.update(cx, |s, cx| {
                        s.list.scroll_to(gpui::ListOffset { item_ix: 60, offset_in_item: px(0.0) });
                        cx.notify();
                    });
                    w.draw(cx).clear(cx);
                });
                vcx.run_until_parked();
                let top_before = vcx.update(|_, cx| list_top(&src.read(cx).list));
                send_scroll(vcx, pos, row.ctrl, row.delta);
                vcx.update(|_, cx| {
                    let s_top = list_top(&src.read(cx).list);
                    match row.want {
                        crate::smooth_scroll::CtrlWheel::Pass => {
                            assert_eq!(ed.read(cx).body_size, default_size, "source {}: size unchanged", row.case);
                            assert_ne!(s_top, top_before, "source {}: scrolled", row.case);
                        }
                        crate::smooth_scroll::CtrlWheel::Swallow => {
                            assert_eq!(ed.read(cx).body_size, default_size, "source {}: size unchanged", row.case);
                            assert_eq!(s_top, top_before, "source {}: scroll unchanged", row.case);
                        }
                        crate::smooth_scroll::CtrlWheel::Zoom(step) => {
                            let want_size = (default_size as i16 + step) as u16;
                            assert_eq!(ed.read(cx).body_size, want_size, "source {}: size stepped", row.case);
                            assert_eq!(s_top, top_before, "source {}: scroll unchanged", row.case);
                        }
                    }
                });
            }

            // Before #3: source ctx_menu stays open on non-scrolling wheels, closes on real scroll.
            // Open the menu near top-left and scroll near bottom-right so the occluding menu
            // does not intercept the wheel event.
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            let (menu_pos, scroll_pos) = vcx.update(|_, cx| {
                let v = src.read(cx).list.viewport_bounds();
                (
                    point(v.left() + px(20.0), v.top() + px(20.0)),
                    point(v.right() - px(40.0), v.bottom() - px(40.0)),
                )
            });
            vcx.update(|w, cx| {
                src.update(cx, |s, cx| {
                    s.list.scroll_to(gpui::ListOffset::default());
                    cx.notify();
                });
                ed.update(cx, |e, cx| e.open_source_ctx_menu(menu_pos, w, cx));
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();
            for (label, delta) in [("sideways", sideways), ("up-at-top", notch_up)] {
                send_scroll(vcx, scroll_pos, false, delta);
                assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_some()), "source menu {label}: stays open");
            }
            send_scroll(vcx, scroll_pos, false, notch_down);
            assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_none()), "source menu real scroll: closed");

            // Point 1: split-mode source zoom closes shared editor floats (and keeps them at max).
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            let prev_settings = crate::settings::current();
            let mut split_settings = prev_settings.clone();
            split_settings.rich_edit = true;
            split_settings.edit_split = true;
            crate::settings::set(split_settings);
            let split_note = dir.join("split.md");
            std::fs::write(&split_note, (0..80).map(|i| format!("Split paragraph {i}.\n\n")).collect::<String>()).unwrap();
            let mut scx = gpui::TestAppContext::single();
            scx.update(|cx| cx.set_reduce_motion(true));
            let s_style = crate::initial_text_style(&crate::settings::current());
            let sp2 = settings_path.clone();
            let (shell, svcx) = scx.add_window_view(move |w, cx| {
                w.set_scroll_layers(false);
                crate::shell::Shell::new(Some(split_note), Default::default(), s_style, "test-split-wheel", default_size, sp2, w, cx)
            });
            svcx.simulate_resize(size(px(1280.0), px(800.0)));
            svcx.run_until_parked();
            let sed = svcx.update(|_, cx| shell.read(cx).editor().cloned().expect("split editor"));
            svcx.update(|w, cx| {
                sed.update(cx, |e, cx| {
                    e.set_body_size(default_size, cx);
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    e.apply_edit_split_settings(w, cx);
                    w.focus(&e.focus, cx);
                    e.anchor = Some(Caret { path: TextPath::top(0), at: 0 });
                    e.caret = Caret { path: TextPath::top(0), at: 4 };
                    e.backlinks.targets = vec![crate::backlinks::BacklinkTarget {
                        block_ix: 1,
                        is_title: false,
                        has_missing: false,
                        count: 1,
                        own_count: 1,
                        groups: vec![("组".into(), vec![marklore_core::backlinks::BacklinkEntry {
                            source: std::path::PathBuf::from("a.md"),
                            name: "a.md".into(),
                            fragment: String::new(),
                            section: String::new(),
                            snippet: "hit".into(),
                            line: 1,
                            column: 1,
                        }])],
                    }];
                    let anchor = Bounds::new(point(px(20.0), px(20.0)), size(px(20.0), px(16.0)));
                    let _ = e.open_backlinks_card(1, false, anchor, cx);
                    cx.notify();
                });
            });
            svcx.run_until_parked();
            svcx.update(|w, cx| w.simulate_next_frame(cx));
            svcx.run_until_parked();
            svcx.update(|w, cx| w.draw(cx).clear(cx));
            svcx.run_until_parked();
            let split_src = sed.read_with(svcx, |e, _| e.modes.source.clone().expect("split source pane"));
            let split_pos = svcx.update(|_, cx| split_src.read(cx).list.viewport_bounds().center());
            svcx.update(|_, cx| {
                let e = sed.read(cx);
                assert!(e.bubble.is_shown(), "split setup: bubble shown");
                assert!(e.backlinks.card.is_some(), "split setup: backlinks card open");
            });
            // Max-size no-op in split source keeps shared floats open.
            svcx.update(|_, cx| sed.update(cx, |e, cx| e.set_body_size(max_size, cx)));
            svcx.run_until_parked();
            assert!(bubble_shown_again(svcx, &sed), "split source max setup: bubble shown at the new size");
            send_scroll(svcx, split_pos, true, notch_up);
            svcx.update(|_, cx| {
                let e = sed.read(cx);
                assert_eq!(e.body_size, max_size, "split source max: clamped");
                assert!(e.bubble.is_shown(), "split source max: bubble stays open");
                assert!(e.backlinks.card.is_some(), "split source max: backlinks stays open");
            });
            // Real zoom in split source closes shared floats.
            svcx.update(|_, cx| sed.update(cx, |e, cx| e.set_body_size(default_size, cx)));
            svcx.run_until_parked();
            send_scroll(svcx, split_pos, true, notch_down);
            svcx.update(|_, cx| {
                let e = sed.read(cx);
                assert_eq!(e.body_size, default_size - 1, "split source zoom down");
                assert!(e.backlinks.card.is_none(), "split source zoom closes editor backlinks");
            });
            crate::settings::set(prev_settings);
            crate::smooth_scroll::clear_touchpad_memory_for_test();
        }

        // 3. Inline diagram: every row of ctrl-wheel.tsv, float close/no-op at limit,
        // compiling swallow, and capture phase over horizontal scrollbar.
        {
            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let text = format!(
                "p0\n\np1\n\n```mermaid\ngraph TD\nPendingUniqueA-->PendingUniqueB\nPendingUniqueB-->PendingUniqueC\n```\n\n{}",
                "a paragraph\n\n".repeat(80)
            );
            let sp = settings_path.clone();
            let (ed, vcx) = cx.add_window_view(move |_, cx| {
                let mut style = crate::editor::state_tests::test_style();
                style.size = px(f32::from(default_size));
                crate::editor::Editor::from_text(
                    "diag.md".into(),
                    text,
                    None,
                    style,
                    "test-wheel",
                    default_size,
                    sp,
                    cx,
                )
            });
            vcx.simulate_resize(size(px(1000.0), px(700.0)));
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    e.clear_reading_pin();
                    cx.notify();
                });
                // Opening the window has already compiled it once.
                crate::diagram_view::forget_all_for_test();
            });
            // Point 3: first draw creates the compiling placeholder (fit_scale: None) before bg compile finishes.
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            let ed_id = ed.entity_id();
            assert!(crate::diagram_view::is_compiling_for_test(), "diagram must still be compiling on first draw");
            let pspot = vcx
                .update(|_, cx| ed.read(cx).drag_state().diagram_bodies.borrow().first().map(|(_, b)| b.center()))
                .expect("compiling diagram placeholder bounds recorded");
            let (top_p, gen_p, block_id_p) = vcx.update(|_, cx| {
                let e = ed.read(cx);
                (
                    list_top(&e.list),
                    crate::diagram_view::inline_zoom_gen_for_test(),
                    e.doc.node(&TextPath::top(2)).and_then(Block::id).expect("diagram block id"),
                )
            });
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            // Dispatched directly: `simulate_*` would let the compile finish.
            vcx.update(|w, cx| {
                w.dispatch_event(
                    PlatformInput::MouseMove(gpui::MouseMoveEvent {
                        position: pspot,
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                w.dispatch_event(scroll_ev(pspot, true, notch_down), cx);
            });
            vcx.update(|_, cx| {
                assert!(crate::diagram_view::is_compiling_for_test(), "diagram still compiling during Ctrl+wheel down");
                assert_eq!(list_top(&ed.read(cx).list), top_p, "compiling diagram swallows Ctrl+wheel down");
                assert_eq!(ed.read(cx).body_size, default_size, "compiling diagram does not zoom body");
                assert_eq!(crate::diagram_view::inline_zoom(ed_id, block_id_p), None, "compiling diagram has no zoom");
                assert_eq!(crate::diagram_view::inline_zoom_gen_for_test(), gen_p, "compiling diagram zoom gen unchanged");
            });
            // Plain wheel down at the same spot scrolls the page normally.
            vcx.update(|w, cx| w.dispatch_event(scroll_ev(pspot, false, notch_down), cx));
            vcx.update(|_, cx| {
                assert_ne!(list_top(&ed.read(cx).list), top_p, "compiling diagram passes plain wheel down to page");
            });
            for _ in 0..3 {
                vcx.run_until_parked();
                vcx.update(|w, cx| w.draw(cx).clear(cx));
            }
            vcx.run_until_parked();
            let (spot, block_id) = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let b = e.drag_state().diagram_bodies.borrow().first().map(|(_, b)| *b).expect("diagram body");
                let id = e.doc.node(&TextPath::top(2)).and_then(Block::id).expect("diagram block id");
                (b.center(), id)
            });

            let open_diag_floats = |vcx: &mut gpui::VisualTestContext, zoom: f32| {
                vcx.update(|w, cx| {
                    crate::diagram_view::set_inline_zoom(&ed, &TextPath::top(2), Some(zoom), cx);
                    ed.update(cx, |e, cx| {
                        e.clear_reading_pin();
                        e.list.scroll_to(gpui::ListOffset { item_ix: 1, offset_in_item: px(0.0) });
                        w.focus(&e.focus, cx);
                        e.anchor = Some(Caret { path: TextPath::top(1), at: 0 });
                        e.caret = Caret { path: TextPath::top(1), at: 2 };
                        e.backlinks.targets = vec![crate::backlinks::BacklinkTarget {
                            block_ix: 1,
                            is_title: false,
                            has_missing: false,
                            count: 1,
                            own_count: 1,
                            groups: vec![("组".into(), vec![marklore_core::backlinks::BacklinkEntry {
                                source: std::path::PathBuf::from("a.md"),
                                name: "a.md".into(),
                                fragment: String::new(),
                                section: String::new(),
                                snippet: "hit".into(),
                                line: 1,
                                column: 1,
                            }])],
                        }];
                        let anchor = Bounds::new(point(px(20.0), px(20.0)), size(px(20.0), px(16.0)));
                        let _ = e.open_backlinks_card(1, false, anchor, cx);
                        cx.notify();
                    });
                    w.draw(cx).clear(cx);
                });
                vcx.run_until_parked();
                vcx.update(|w, cx| w.simulate_next_frame(cx));
                vcx.run_until_parked();
                vcx.update(|w, cx| w.draw(cx).clear(cx));
                vcx.run_until_parked();
            };

            for row in &rows {
                crate::smooth_scroll::clear_touchpad_memory_for_test();
                open_diag_floats(vcx, 1.0);
                let (cur_spot, top_before, zoom_before, gen_before) = vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    assert!(e.bubble.is_shown(), "diagram {} setup: bubble shown", row.case);
                    assert!(e.backlinks.card.is_some(), "diagram {} setup: backlinks card open", row.case);
                    let b = e.drag_state().diagram_bodies.borrow().first().map(|(_, b)| b.center()).unwrap_or(spot);
                    assert!(!e.backlinks.card_bounds().is_some_and(|cb| cb.contains(&b)), "diagram {}: spot clear of backlinks card", row.case);
                    (
                        b,
                        list_top(&e.list),
                        crate::diagram_view::inline_zoom(ed_id, block_id).unwrap_or(1.0),
                        crate::diagram_view::inline_zoom_gen_for_test(),
                    )
                });
                send_scroll(vcx, cur_spot, row.ctrl, row.delta);
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    let zoom_after = crate::diagram_view::inline_zoom(ed_id, block_id).unwrap_or(1.0);
                    let gen_after = crate::diagram_view::inline_zoom_gen_for_test();
                    match row.want {
                        crate::smooth_scroll::CtrlWheel::Pass => {
                            assert_eq!(zoom_after, zoom_before, "diagram {}: zoom unchanged", row.case);
                            assert_eq!(gen_after, gen_before, "diagram {}: zoom gen unchanged", row.case);
                            assert_eq!(e.body_size, default_size, "diagram {}: body size unchanged", row.case);
                            assert_ne!(list_top(&e.list), top_before, "diagram {}: plain wheel scrolled", row.case);
                            assert!(e.backlinks.card.is_none(), "diagram {}: backlinks closed after real scroll", row.case);
                        }
                        crate::smooth_scroll::CtrlWheel::Swallow => {
                            assert_eq!(zoom_after, zoom_before, "diagram {}: zoom unchanged", row.case);
                            assert_eq!(gen_after, gen_before, "diagram {}: zoom gen unchanged", row.case);
                            assert_eq!(e.body_size, default_size, "diagram {}: body size unchanged", row.case);
                            assert_eq!(list_top(&e.list), top_before, "diagram {}: scroll unchanged", row.case);
                            assert!(e.bubble.is_shown(), "diagram {}: bubble stays open", row.case);
                            assert!(e.backlinks.card.is_some(), "diagram {}: backlinks stays open", row.case);
                        }
                        crate::smooth_scroll::CtrlWheel::Zoom(step) => {
                            if step > 0 {
                                assert!(zoom_after > zoom_before, "diagram {}: zoomed in", row.case);
                            } else {
                                assert!(zoom_after < zoom_before, "diagram {}: zoomed out", row.case);
                            }
                            assert_ne!(gen_after, gen_before, "diagram {}: zoom gen bumped", row.case);
                            assert_eq!(e.body_size, default_size, "diagram {}: body size unchanged", row.case);
                            assert_eq!(list_top(&e.list), top_before, "diagram {}: scroll unchanged", row.case);
                            assert!(e.backlinks.card.is_none(), "diagram {}: backlinks closed after zoom", row.case);
                        }
                    }
                });
                if matches!(row.want, crate::smooth_scroll::CtrlWheel::Zoom(_)) {
                    assert!(bubble_shown_again(vcx, &ed), "diagram {}: bubble stays with its selection after zoom", row.case);
                }
            }

            // At ZOOM_MAX, Ctrl+wheel up does not change zoom/gen and keeps both bubble and backlinks card open.
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            open_diag_floats(vcx, 4.0);
            let (max_spot, gen_max) = vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert!(e.backlinks.card.is_some(), "diagram at max setup: backlinks card open");
                (
                    e.drag_state().diagram_bodies.borrow().first().map(|(_, b)| b.center()).unwrap_or(spot),
                    crate::diagram_view::inline_zoom_gen_for_test(),
                )
            });
            send_scroll(vcx, max_spot, true, notch_up);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(crate::diagram_view::inline_zoom(ed_id, block_id), Some(4.0), "diagram at max: unchanged");
                assert_eq!(crate::diagram_view::inline_zoom_gen_for_test(), gen_max, "diagram at max: zoom gen unchanged");
                assert!(e.bubble.is_shown(), "diagram at max: bubble stays open");
                assert!(e.backlinks.card.is_some(), "diagram at max: backlinks stays open");
            });

            // Point 3: zoomed diagram with horizontal scrollbar swallows Ctrl+sideways in capture phase.
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            let wide_note = format!(
                "before\n\n```mermaid\ngraph LR\nA[Start Node]-->B[Second Node]-->C[Third Node]-->D[Fourth Node]-->E[End Node]\n```\n\n{}",
                "a paragraph\n\n".repeat(40)
            );
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.apply_document_text(wide_note, false, cx);
                    e.clear_reading_pin();
                    e.list.scroll_to(gpui::ListOffset::default());
                });
                w.draw(cx).clear(cx);
            });
            for _ in 0..3 {
                vcx.run_until_parked();
                vcx.update(|w, cx| w.draw(cx).clear(cx));
            }
            vcx.run_until_parked();
            let wide_id = vcx.update(|_, cx| ed.read(cx).doc.node(&TextPath::top(1)).and_then(Block::id).expect("wide diagram id"));
            vcx.update(|w, cx| {
                crate::diagram_view::set_inline_zoom(&ed, &TextPath::top(1), Some(4.0), cx);
                ed.update(cx, |e, _| e.clear_reading_pin());
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            let wide_spot = vcx.update(|_, cx| {
                ed.read(cx).drag_state().diagram_bodies.borrow().first().map(|(_, b)| b.center()).expect("wide diagram body")
            });
            let hx0 = crate::diagram_view::inline_scroll_x(ed_id, wide_id);
            send_scroll(vcx, wide_spot, true, ScrollDelta::Lines(point(-3.0, 0.0)));
            assert_eq!(crate::diagram_view::inline_scroll_x(ed_id, wide_id), hx0, "diagram hscroll: Ctrl+lines sideways swallowed");
            send_scroll(vcx, wide_spot, true, ScrollDelta::Pixels(point(px(-40.0), px(0.0))));
            assert_eq!(crate::diagram_view::inline_scroll_x(ed_id, wide_id), hx0, "diagram hscroll: Ctrl+pixels sideways swallowed");
            crate::smooth_scroll::forget_glides_for_test();
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    let corner = e.list.viewport_bounds().origin + point(px(20.0), px(20.0));
                    e.open_ctx_menu(corner, w, cx);
                });
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();
            let moves = crate::smooth_scroll::view_scroll_epoch(ed_id);
            assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_some()), "diagram hscroll setup: the page's menu is open");
            let page_top = vcx.update(|_, cx| list_top(&ed.read(cx).list));
            send_scroll(vcx, wide_spot, false, ScrollDelta::Lines(point(-3.0, 0.0)));
            assert!(crate::diagram_view::inline_scroll_x(ed_id, wide_id) > hx0, "diagram hscroll: plain sideways scrolls");
            assert_eq!(vcx.update(|_, cx| list_top(&ed.read(cx).list)), page_top, "diagram hscroll: the page stays");
            assert_eq!(crate::smooth_scroll::view_scroll_epoch(ed_id), moves + 1, "diagram hscroll: counted once for the page");
            assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_none()), "diagram hscroll: the page's menu closes");
            crate::diagram_view::clear_editor_diagrams(ed_id);
        }

        // 4. Link preview card: every row of ctrl-wheel.tsv + preview ctx_menu closes only when size changes.
        {
            let note = dir.join("preview.md");
            std::fs::write(&note, "Paragraph text spanning enough words to make a tall preview note.\n\n".repeat(120)).unwrap();
            let mut s = crate::settings::current();
            s.preview_size = crate::settings::PREVIEW_SIZE_DEFAULT;
            crate::settings::set(s);
            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let style = crate::initial_text_style(&crate::settings::current());
            let open = note.clone();
            let sp = settings_path.clone();
            let (shell, vcx) = cx.add_window_view(move |w, cx| {
                w.set_scroll_layers(false);
                crate::shell::Shell::new(Some(open), Default::default(), style, "test-wheel", default_size, sp, w, cx)
            });
            vcx.simulate_resize(size(px(1280.0), px(800.0)));
            vcx.run_until_parked();
            let peek = vcx.update(|_, cx| shell.read(cx).note_peek().clone());
            let req = row_preview(&note, peek.entity_id(), PeekLocation::Top);
            vcx.update(|_, cx| peek.update(cx, |pk, cx| pk.request(req, cx)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
            let (base_size, menu_spot, scroll_spot) = vcx.update(|_, cx| {
                let pk = peek.read(cx);
                let bounds = pk.body_bounds.get().expect("preview body painted");
                (
                    pk.preview_size(),
                    point(bounds.left() + px(12.0), bounds.top() + px(12.0)),
                    point(bounds.right() - px(24.0), bounds.bottom() - px(24.0)),
                )
            });
            for row in &rows {
                crate::smooth_scroll::forget_glides_for_test();
                vcx.update(|w, cx| {
                    peek.update(cx, |pk, cx| {
                        let st = crate::initial_text_style(&crate::settings::current());
                        pk.apply_settings(st, base_size, cx);
                        if let Some(loaded) = &pk.loaded {
                            loaded.list.scroll_to(gpui::ListOffset { item_ix: 30, offset_in_item: px(0.0) });
                        }
                        pk.open_ctx_menu(menu_spot, cx);
                    });
                    w.draw(cx).clear(cx);
                });
                vcx.run_until_parked();
                let top_before = vcx.update(|_, cx| {
                    let pk = peek.read(cx);
                    assert!(
                        !pk.ctx_menu_bounds().is_some_and(|b| b.contains(&scroll_spot)),
                        "preview {}: scroll spot must sit outside ctx menu",
                        row.case
                    );
                    list_top(&pk.loaded.as_ref().unwrap().list)
                });
                send_scroll(vcx, scroll_spot, row.ctrl, row.delta);
                vcx.update(|_, cx| {
                    let pk = peek.read(cx);
                    let p_top = list_top(&pk.loaded.as_ref().unwrap().list);
                    match row.want {
                        crate::smooth_scroll::CtrlWheel::Pass => {
                            assert_eq!(pk.preview_size(), base_size, "preview {}: size unchanged", row.case);
                            assert_ne!(p_top, top_before, "preview {}: scrolled", row.case);
                            assert!(!pk.has_ctx_menu(), "preview {}: ctx_menu closed after real scroll", row.case);
                        }
                        crate::smooth_scroll::CtrlWheel::Swallow => {
                            assert_eq!(pk.preview_size(), base_size, "preview {}: size unchanged", row.case);
                            assert_eq!(p_top, top_before, "preview {}: scroll unchanged", row.case);
                            assert!(pk.has_ctx_menu(), "preview {}: ctx_menu stays open", row.case);
                        }
                        crate::smooth_scroll::CtrlWheel::Zoom(step) => {
                            let want_size = (base_size as i16 + step) as u16;
                            assert_eq!(pk.preview_size(), want_size, "preview {}: size stepped", row.case);
                            assert_eq!(p_top, top_before, "preview {}: scroll unchanged", row.case);
                            assert!(!pk.has_ctx_menu(), "preview {}: ctx_menu closed after zoom", row.case);
                        }
                    }
                });
            }
            // At PREVIEW_SIZE_MAX, Ctrl+wheel up keeps preview ctx_menu open.
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            vcx.update(|w, cx| {
                peek.update(cx, |pk, cx| {
                    let st = crate::initial_text_style(&crate::settings::current());
                    pk.apply_settings(st, crate::settings::PREVIEW_SIZE_MAX, cx);
                    pk.open_ctx_menu(menu_spot, cx);
                });
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();
            send_scroll(vcx, scroll_spot, true, notch_up);
            vcx.update(|_, cx| {
                let pk = peek.read(cx);
                assert_eq!(pk.preview_size(), crate::settings::PREVIEW_SIZE_MAX, "preview max: clamped");
                assert!(pk.has_ctx_menu(), "preview max: ctx_menu stays open");
            });
            crate::smooth_scroll::clear_touchpad_memory_for_test();
        }

        // 5. Point 2: SmoothWheel panel swallows every Ctrl+wheel/touchpad event (never scrolls).
        {
            use gpui::{div, prelude::*};
            struct PanelView(gpui::ScrollHandle);
            impl gpui::Render for PanelView {
                fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
                    div()
                        .id("test-panel")
                        .relative()
                        .w(px(300.0))
                        .h(px(200.0))
                        .overflow_y_scroll()
                        .track_scroll(&self.0)
                        .children((0..40).map(|i| div().h(px(24.0)).child(format!("row {i}"))))
                        .child(crate::smooth_scroll::wheel_for_handle("test-panel-smooth", self.0.clone(), None))
                }
            }

            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let handle = gpui::ScrollHandle::new();
            let h_view = handle.clone();
            let (_, vcx) = cx.add_window_view(move |_, _| PanelView(h_view));
            vcx.simulate_resize(size(px(400.0), px(300.0)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
            let center = point(px(150.0), px(100.0));
            for row in &rows {
                crate::smooth_scroll::clear_touchpad_memory_for_test();
                handle.set_offset(point(px(0.0), px(-200.0)));
                vcx.update(|w, cx| w.draw(cx).clear(cx));
                vcx.run_until_parked();
                let before_y = handle.offset().y;
                send_scroll(vcx, center, row.ctrl, row.delta);
                let after_y = handle.offset().y;
                match row.want {
                    crate::smooth_scroll::CtrlWheel::Pass => {
                        assert_ne!(after_y, before_y, "panel {}: plain wheel scrolls", row.case);
                    }
                    crate::smooth_scroll::CtrlWheel::Swallow
                    | crate::smooth_scroll::CtrlWheel::Zoom(_) => {
                        assert_eq!(after_y, before_y, "panel {}: Ctrl+wheel never scrolls", row.case);
                    }
                }
            }
            crate::smooth_scroll::clear_touchpad_memory_for_test();
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn repair_dialog_list_scrolls_and_tooltip_closes_only_on_real_scroll() {
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};

        let send_scroll = |vcx: &mut gpui::VisualTestContext, pos, ctrl, delta| {
            vcx.simulate_mouse_move(pos, None, Modifiers::default());
            vcx.update(|w, cx| {
                w.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: pos,
                        delta,
                        modifiers: Modifiers { control: ctrl, ..Default::default() },
                        touch_phase: TouchPhase::Moved,
                        source: Default::default(),
                    }),
                    cx,
                );
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
        };

        // Before #4: repair dialog candidate list scrolls while editor body stays still.
        {
            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let text: String = (0..120).map(|i| format!("Body line {i}.\n\n")).collect();
            let (ed, vcx) = cx.add_window_view(move |_, cx| {
                let mut style = crate::editor::state_tests::test_style();
                style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
                crate::editor::Editor::from_text(
                    "repair.md".into(),
                    text,
                    None,
                    style,
                    "test-repair",
                    crate::settings::BODY_SIZE_DEFAULT,
                    Default::default(),
                    cx,
                )
            });
            vcx.simulate_resize(size(px(1000.0), px(700.0)));
            vcx.run_until_parked();
            let candidates: Vec<marklore_core::backlinks::RepairCandidate> = (0..24)
                .map(|i| marklore_core::backlinks::RepairCandidate {
                    path: std::path::PathBuf::from(format!("cand-{i}.md")),
                    rel: format!("cand-{i}.md"),
                    reason: marklore_core::backlinks::CandidateReason::SameName,
                })
                .collect();
            let dlg_scroll = gpui::ScrollHandle::new();
            let ds = dlg_scroll.clone();
            vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    e.backlinks.repair_dialog = Some(crate::backlinks::RepairDialogState {
                        note_path: std::path::PathBuf::from("repair.md"),
                        href: "missing.md".into(),
                        opts: marklore_core::backlinks::RepairOptions {
                            target: std::path::PathBuf::from("missing.md"),
                            name: "missing.md".into(),
                            rel: "missing.md".into(),
                            missing: true,
                            creatable: false,
                            candidates,
                        },
                        selected: Some(0),
                        scroll: ds,
                        searching: false,
                        kb_focus: crate::backlinks::RepairDialogFocus::Relocate,
                        bounds: Default::default(),
                        row_bounds: Default::default(),
                    });
                    cx.notify();
                });
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
            let (body_top0, pos, list_y0) = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let top = e.list.logical_scroll_top();
                let b = e.backlinks.repair_dialog.as_ref().unwrap().scroll.bounds();
                (
                    (top.item_ix, f32::from(top.offset_in_item)),
                    b.center(),
                    dlg_scroll.offset().y,
                )
            });
            assert!(pos.x > px(0.0) && pos.y > px(0.0), "repair list bounds painted");
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            send_scroll(vcx, pos, true, ScrollDelta::Lines(point(0.0, -2.0)));
            assert_eq!(dlg_scroll.offset().y, list_y0, "repair list: Ctrl+wheel swallowed");
            send_scroll(vcx, pos, false, ScrollDelta::Lines(point(0.0, -2.0)));
            assert!(dlg_scroll.offset().y < list_y0, "repair list: plain wheel scrolls list");
            vcx.update(|_, cx| {
                let top = ed.read(cx).list.logical_scroll_top();
                assert_eq!((top.item_ix, f32::from(top.offset_in_item)), body_top0, "repair list: editor body did not scroll");
            });
        }

            // Before #2: tooltip ignores Ctrl+touchpad, upward wheel at top, and sibling view scroll; closes on own real scroll.
        {
            use gpui::{div, prelude::*};
            struct OtherView(gpui::ScrollHandle);
            impl gpui::Render for OtherView {
                fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
                    div()
                        .id("other-scroll")
                        .relative()
                        .w(px(150.0))
                        .h(px(200.0))
                        .overflow_y_scroll()
                        .track_scroll(&self.0)
                        .children((0..40).map(|i| div().h(px(24.0)).child(format!("other {i}"))))
                        .child(crate::smooth_scroll::wheel_for_handle("other-scroll-smooth", self.0.clone(), None))
                }
            }
            struct TipView {
                scroll: gpui::ScrollHandle,
                other: gpui::Entity<OtherView>,
            }
            impl gpui::Render for TipView {
                fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
                    div()
                        .flex()
                        .flex_row()
                        .child(
                            div()
                                .id("tip-scroll")
                                .relative()
                                .w(px(250.0))
                                .h(px(200.0))
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll)
                                .child(crate::tooltip::TooltipTrigger::new(
                                    "tip-trigger",
                                    div().h(px(24.0)).child("hover me"),
                                    |_, _| div().debug_selector(|| "test-tip-body".into()).child("Tip text").into_any_element(),
                                ))
                                .children((0..40).map(|i| div().h(px(24.0)).child(format!("row {i}"))))
                                .child(crate::smooth_scroll::wheel_for_handle("tip-scroll-smooth", self.scroll.clone(), None)),
                        )
                        .child(self.other.clone())
                }
            }
            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let handle = gpui::ScrollHandle::new();
            let other_handle = gpui::ScrollHandle::new();
            let h_view = handle.clone();
            let oh_view = other_handle.clone();
            let (tip_view, vcx) = cx.add_window_view(move |_, cx| {
                let other = cx.new(|_| OtherView(oh_view));
                TipView { scroll: h_view, other }
            });
            let tip_view_id = tip_view.entity_id();
            vcx.simulate_resize(size(px(400.0), px(300.0)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
            let tip_pos = point(px(40.0), px(12.0));
            let other_pos = point(px(320.0), px(80.0));
            vcx.simulate_mouse_move(tip_pos, None, Modifiers::default());
            vcx.executor().advance_clock(std::time::Duration::from_secs(2));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
            assert!(vcx.debug_bounds("test-tip-body").is_some(), "tooltip shown after hover");
            let epoch_before = crate::smooth_scroll::view_scroll_epoch(tip_view_id);
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            send_scroll(vcx, tip_pos, true, ScrollDelta::Pixels(point(px(0.0), px(-20.0))));
            assert_eq!(handle.offset().y, px(0.0), "tooltip host: Ctrl+touchpad did not scroll");
            assert_eq!(crate::smooth_scroll::view_scroll_epoch(tip_view_id), epoch_before, "tooltip host: Ctrl+touchpad did not bump view epoch");
            assert!(vcx.debug_bounds("test-tip-body").is_some(), "tooltip stays visible on Ctrl+touchpad");
            crate::smooth_scroll::clear_touchpad_memory_for_test();
            send_scroll(vcx, tip_pos, false, ScrollDelta::Lines(point(0.0, 1.0)));
            assert_eq!(handle.offset().y, px(0.0), "tooltip host: upward wheel at top did not scroll");
            assert_eq!(crate::smooth_scroll::view_scroll_epoch(tip_view_id), epoch_before, "tooltip host: upward wheel at top did not bump view epoch");
            assert!(vcx.debug_bounds("test-tip-body").is_some(), "tooltip stays visible on upward wheel at top");
            // Scrolling an unrelated sibling view must NOT close this tooltip or bump its view epoch.
            vcx.update(|w, cx| {
                w.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: other_pos,
                        delta: ScrollDelta::Lines(point(0.0, -2.0)),
                        modifiers: Modifiers::default(),
                        touch_phase: TouchPhase::Moved,
                        source: Default::default(),
                    }),
                    cx,
                );
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
            assert!(other_handle.offset().y < px(0.0), "sibling view scrolled");
            assert_eq!(crate::smooth_scroll::view_scroll_epoch(tip_view_id), epoch_before, "sibling scroll did not bump tooltip view epoch");
            assert!(vcx.debug_bounds("test-tip-body").is_some(), "tooltip stays visible when sibling view scrolls");
            send_scroll(vcx, tip_pos, false, ScrollDelta::Lines(point(0.0, -2.0)));
            assert!(handle.offset().y < px(0.0), "tooltip host: downward wheel scrolled");
            assert_ne!(crate::smooth_scroll::view_scroll_epoch(tip_view_id), epoch_before, "tooltip host: real downward scroll bumped view epoch");
            assert!(vcx.debug_bounds("test-tip-body").is_none(), "tooltip closes on real downward scroll");
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn gate_matches_footnote_order_rule_table() {
        use gpui::{Pixels, TestAppContext};
        use std::collections::HashMap;

        fn unfold_all(doc: &mut Document) {
            let mut folds = Vec::new();
            marklore_core::slug::walk_blocks(doc, |path, block, _| {
                if matches!(block, Block::Details { .. }) {
                    folds.push(path.clone());
                }
                None::<()>
            });
            for p in folds {
                doc.set_folded(&p, false);
            }
        }

        let table = include_str!("../../../marklore-core/tests/fixtures/rules/footnote-order.tsv");
        for line in table.lines().skip(1) {
            let cols: Vec<&str> = line.split('\t').collect();
            let what = cols[0];
            let md = cols[1].replace("␊", "\n");
            let order: Vec<&str> = cols[2].split(',').collect();
            let want_body_nums: Vec<String> = cols[3]
                .split(',')
                .map(|n| format!("#fn{n}"))
                .collect();
            let backrefs: Vec<usize> = cols[4].split(',').map(|s| s.parse().unwrap()).collect();
            let expected_ids: Vec<Vec<&str>> = cols[5]
                .split(';')
                .map(|g| g.split(',').collect())
                .collect();

            let mut cx = TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let md_owned = md.clone();
            let (ed, vcx) = cx.add_window_view(|_, cx| {
                let mut e = crate::editor::Editor::from_text(
                    std::path::PathBuf::from("Note.md"),
                    md_owned,
                    None,
                    crate::editor::state_tests::test_style(),
                    "test",
                    18,
                    std::path::PathBuf::new(),
                    cx,
                );
                e.doc.mutate(unfold_all);
                e
            });
            vcx.simulate_resize(gpui::size(px(1000.0), px(2000.0)));
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
            for _ in 0..20 {
                vcx.run_until_parked();
                if vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0 {
                    break;
                }
            }

            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let idx = &e.footnotes;
                assert_eq!(idx.entries.len(), order.len(), "{what}: entry count");
                for (k, ((&marker, &bcount), want_ids)) in order
                    .iter()
                    .zip(backrefs.iter())
                    .zip(expected_ids.iter())
                    .enumerate()
                {
                    let n = k + 1;
                    let src = idx.inline_body(n).or_else(|| idx.def_body(n)).unwrap_or("");
                    assert!(src.contains(marker), "{what}: fn{n} ({src:?}) missing {marker:?}");
                    assert_eq!(idx.entries[k].refs.len(), bcount, "{what}: fn{n} refs");
                    assert_eq!(idx.backref_ids(n), *want_ids, "{what}: fn{n} backref_ids");
                    assert!(
                        e.footnote_bounds.borrow().contains_key(&n),
                        "{what}: fn{n} was not painted in the window"
                    );
                }

                let mut by_path: HashMap<marklore_core::edit::TextPath, (Bounds<Pixels>, Vec<String>)> =
                    HashMap::new();
                for (path, (bounds, lay)) in &e.painted {
                    let links: Vec<String> = lay
                        .links
                        .iter()
                        .filter(|(_, m)| m.dest.starts_with("#fn") && !m.dest.starts_with("#fnref"))
                        .map(|(_, m)| m.dest.clone())
                        .collect();
                    if !links.is_empty() {
                        by_path.insert(path.clone(), (*bounds, links));
                    }
                }
                for (path, drawn) in e.drawn_texts_sink().borrow().iter() {
                    if by_path.contains_key(path) {
                        continue;
                    }
                    if let Some(lay) = drawn.layout() {
                        let links: Vec<String> = lay
                            .links
                            .iter()
                            .filter(|(_, m)| m.dest.starts_with("#fn") && !m.dest.starts_with("#fnref"))
                            .map(|(_, m)| m.dest.clone())
                            .collect();
                        if !links.is_empty() {
                            by_path.insert(path.clone(), (drawn.bounds, links));
                        }
                    }
                }
                let mut rows: Vec<(Bounds<Pixels>, Vec<String>)> = by_path.into_values().collect();
                rows.sort_by(|(a, _), (b, _)| {
                    f32::from(a.origin.y)
                        .total_cmp(&f32::from(b.origin.y))
                        .then_with(|| f32::from(a.origin.x).total_cmp(&f32::from(b.origin.x)))
                });
                let got_body_nums: Vec<String> = rows.into_iter().flat_map(|(_, l)| l).collect();
                assert_eq!(got_body_nums, want_body_nums, "{what}: painted body footnote links");
            });
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn wheel_interrupts_outline_jump_without_cancelling_new_glide() {
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};

        let prev = crate::settings::current();
        struct ResetSettings(crate::settings::Settings);
        impl Drop for ResetSettings {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let _guard = ResetSettings(prev.clone());
        let mut s = prev;
        s.smooth_scroll = crate::settings::SmoothScrollMode::All;
        crate::settings::set(s);

        let mut text = String::new();
        for i in 0..80 {
            text.push_str(&format!("# Heading {i}\n\nParagraph {i} body.\n\n"));
        }
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let (ed, vcx) = cx.add_window_view(move |_, cx| {
            let mut style = crate::editor::state_tests::test_style();
            style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
            crate::editor::Editor::from_text(
                "outline-wheel.md".into(),
                text,
                None,
                style,
                "test-outline-wheel",
                crate::settings::BODY_SIZE_DEFAULT,
                Default::default(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                e.clear_reading_pin();
                e.scroll_to_outline_path(&TextPath::top(120), w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        assert!(vcx.update(|_, cx| ed.read(cx).has_outline_target()), "setup: outline jump pending");

        let (pos, before_est) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            (e.list.viewport_bounds().center(), e.list.estimated_scroll_metrics().0)
        });
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        vcx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta: ScrollDelta::Lines(point(0.0, -3.0)),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
        });
        vcx.run_until_parked();
        let (anim_now, outline_cleared) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            (e.smooth_scroll.is_animating(), !e.has_outline_target())
        });
        assert!(outline_cleared, "manual wheel clears outline_target");
        assert!(anim_now, "manual wheel must keep its newly started glide alive");
        vcx.executor().advance_clock(std::time::Duration::from_millis(20));
        vcx.update(|w, cx| w.simulate_next_frame(cx));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let after_est = vcx.update(|_, cx| ed.read(cx).list.estimated_scroll_metrics().0);
        assert!(after_est > before_est, "new glide actually moved the page ({before_est:?} -> {after_est:?})");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn split_scroll_closes_only_own_ctx_menu_and_shared_zoom_closes_both() {
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};

        struct ResetSettings(crate::settings::Settings);
        impl Drop for ResetSettings {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let prev = crate::settings::current();
        let _guard = ResetSettings(prev.clone());
        let mut split = prev;
        split.rich_edit = true;
        split.edit_split = true;
        crate::settings::set(split);

        let dir = std::env::temp_dir().join(format!("marklore-split-ctx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("split.md");
        std::fs::write(&note, (0..100).map(|i| format!("Split line {i}.\n\n")).collect::<String>()).unwrap();
        let sp = dir.join("settings.cfg");

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&crate::settings::current());
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(note), Default::default(), style, "test-split-ctx", crate::settings::BODY_SIZE_DEFAULT, sp, w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("split editor"));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                e.apply_edit_split_settings(w, cx);
                e.clear_reading_pin();
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let (page_pos, src_pos, menu_page, menu_src) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let pv = e.list.viewport_bounds();
            let sv = e.modes.source.as_ref().unwrap().read(cx).list.viewport_bounds();
            (
                pv.center(),
                sv.center(),
                point(pv.left() + px(20.0), pv.top() + px(20.0)),
                point(sv.left() + px(20.0), sv.top() + px(20.0)),
            )
        });
        let send = |vcx: &mut gpui::VisualTestContext, pos, ctrl, delta| {
            vcx.simulate_mouse_move(pos, None, Modifiers::default());
            vcx.update(|w, cx| {
                w.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: pos,
                        delta,
                        modifiers: Modifiers { control: ctrl, ..Default::default() },
                        touch_phase: TouchPhase::Moved,
                        source: Default::default(),
                    }),
                    cx,
                );
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };

        // Where each pane is and how often it was counted as moved: (page, source).
        type Pane = ((usize, f32), u64);
        let panes = |vcx: &mut gpui::VisualTestContext| -> (Pane, Pane) {
            vcx.update(|_, cx| {
                let of = |list: &gpui::ListState, view: gpui::EntityId| {
                    let top = list.logical_scroll_top();
                    ((top.item_ix, f32::from(top.offset_in_item)), crate::smooth_scroll::view_scroll_epoch(view))
                };
                let e = ed.read(cx);
                let src = e.modes.source.as_ref().unwrap();
                (of(&e.list, ed.entity_id()), of(&src.read(cx).list, src.entity_id()))
            })
        };
        let moved_once = |before: Pane, after: Pane, what: &str| {
            assert!(after.0 > before.0, "{what}: moved down: {before:?} -> {after:?}");
            assert_eq!(after.1, before.1 + 1, "{what}: counted once");
        };
        crate::smooth_scroll::forget_glides_for_test();

        // Page menu stays open when source scrolls, closes when page scrolls.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu(menu_page, w, cx)));
        vcx.run_until_parked();
        let before = panes(vcx);
        send(vcx, src_pos, false, ScrollDelta::Lines(point(0.0, -2.0)));
        let after = panes(vcx);
        moved_once(before.1, after.1, "source under the wheel");
        assert_eq!(after.0, before.0, "the page beside it stays and is not counted");
        assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_some()), "scrolling source keeps page menu open");
        let before = after;
        send(vcx, page_pos, false, ScrollDelta::Lines(point(0.0, -2.0)));
        let after = panes(vcx);
        moved_once(before.0, after.0, "page under the wheel");
        assert_eq!(after.1, before.1, "the source beside it stays and is not counted");
        assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_none()), "scrolling page closes page menu");

        // Source menu stays open when page scrolls, closes when source scrolls.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_source_ctx_menu(menu_src, w, cx)));
        vcx.run_until_parked();
        let before = panes(vcx);
        send(vcx, page_pos, false, ScrollDelta::Lines(point(0.0, -2.0)));
        let after = panes(vcx);
        moved_once(before.0, after.0, "page under the wheel, source menu open");
        assert_eq!(after.1, before.1, "the source with the menu stays and is not counted");
        assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_some()), "scrolling page keeps source menu open");
        let before = after;
        send(vcx, src_pos, false, ScrollDelta::Lines(point(0.0, -2.0)));
        let after = panes(vcx);
        moved_once(before.1, after.1, "source under the wheel, its menu open");
        assert_eq!(after.0, before.0, "the page beside the source menu stays and is not counted");
        assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_none()), "scrolling source closes source menu");

        // Shared text size zoom from page closes source menu; zoom from source closes page menu.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_source_ctx_menu(menu_src, w, cx)));
        vcx.run_until_parked();
        send(vcx, page_pos, true, ScrollDelta::Lines(point(0.0, 1.0)));
        assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_none()), "shared zoom from page closes source menu");
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu(menu_page, w, cx)));
        vcx.run_until_parked();
        send(vcx, src_pos, true, ScrollDelta::Lines(point(0.0, -1.0)));
        assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_none()), "shared zoom from source closes page menu");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn touchpad_glide_past_80ms_swallows_ctrl_wheel_until_finished() {
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};

        struct ResetSettings(crate::settings::Settings);
        impl Drop for ResetSettings {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let prev = crate::settings::current();
        let _guard = ResetSettings(prev.clone());
        let mut s = prev;
        s.smooth_scroll = crate::settings::SmoothScrollMode::All;
        crate::settings::set(s);

        let text: String = (0..120).map(|i| format!("Touchpad glide paragraph {i}.\n\n")).collect();
        let default_size = crate::settings::BODY_SIZE_DEFAULT;
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let (ed, vcx) = cx.add_window_view(move |_, cx| {
            let mut style = crate::editor::state_tests::test_style();
            style.size = px(f32::from(default_size));
            crate::editor::Editor::from_text(
                "tp-glide.md".into(),
                text,
                None,
                style,
                "test-tp-glide",
                default_size,
                Default::default(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                e.clear_reading_pin();
            });
            w.draw(cx).clear(cx);
        });
        let pos = vcx.update(|_, cx| ed.read(cx).list.viewport_bounds().center());
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        vcx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta: ScrollDelta::Pixels(point(px(0.0), px(-300.0))),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
        });
        // Advance past the 80 ms stickiness window while the glide is still running.
        vcx.executor().advance_clock(std::time::Duration::from_millis(120));
        assert!(vcx.update(|_, cx| ed.read(cx).smooth_scroll.is_animating()), "touchpad glide still running past 80 ms");
        vcx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta: ScrollDelta::Lines(point(0.0, 1.0)),
                    modifiers: Modifiers { control: true, ..Default::default() },
                    touch_phase: TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).body_size), default_size, "Ctrl+wheel swallowed while touchpad glide runs past 80 ms");

        // Let the touchpad glide finish, then Ctrl+wheel zooms normally.
        for _ in 0..80 {
            if !vcx.update(|_, cx| ed.read(cx).smooth_scroll.is_animating()) {
                break;
            }
            vcx.executor().advance_clock(std::time::Duration::from_millis(16));
            vcx.update(|w, cx| w.simulate_next_frame(cx));
            vcx.run_until_parked();
        }
        assert!(!vcx.update(|_, cx| ed.read(cx).smooth_scroll.is_animating()), "touchpad glide finished");
        vcx.executor().advance_clock(std::time::Duration::from_millis(100));
        vcx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta: ScrollDelta::Lines(point(0.0, 1.0)),
                    modifiers: Modifiers { control: true, ..Default::default() },
                    touch_phase: TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).body_size), default_size + 1, "Ctrl+wheel zooms once touchpad glide ends");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn opposite_wheels_in_one_frame_do_not_scroll_underlying_list() {
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase, div, prelude::*};

        struct ResetSettings(crate::settings::Settings);
        impl Drop for ResetSettings {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let prev = crate::settings::current();
        let _guard = ResetSettings(prev.clone());
        let mut s = prev;
        s.smooth_scroll = crate::settings::SmoothScrollMode::All;
        crate::settings::set(s);

        struct NestedScroll {
            outer: gpui::ScrollHandle,
            inner: gpui::ScrollHandle,
        }
        impl gpui::Render for NestedScroll {
            fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
                div()
                    .id("outer-scroll")
                    .relative()
                    .w(px(300.0))
                    .h(px(300.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.outer)
                    .child(
                        div()
                            .id("inner-scroll")
                            .relative()
                            .w(px(260.0))
                            .h(px(150.0))
                            .overflow_y_scroll()
                            .track_scroll(&self.inner)
                            .children((0..40).map(|i| div().h(px(24.0)).child(format!("inner {i}"))))
                            .child(crate::smooth_scroll::wheel_for_handle("inner-smooth", self.inner.clone(), None)),
                    )
                    .children((0..40).map(|i| div().h(px(24.0)).child(format!("outer {i}"))))
                    .child(crate::smooth_scroll::wheel_for_handle("outer-smooth", self.outer.clone(), None))
            }
        }

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let outer = gpui::ScrollHandle::new();
        let inner = gpui::ScrollHandle::new();
        let (o, i) = (outer.clone(), inner.clone());
        let (_, vcx) = cx.add_window_view(move |_, _| NestedScroll { outer: o, inner: i });
        vcx.simulate_resize(size(px(320.0), px(320.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        // The outer list has room both ways, so a step let through would show.
        let outer_start = px(-60.0);
        vcx.update(|w, cx| {
            outer.set_offset(point(px(0.0), outer_start));
            w.refresh();
            w.draw(cx).clear(cx);
        });
        assert!(outer.max_offset().y > px(200.0), "setup: the outer list can go on down");
        let pos = point(px(100.0), px(60.0));
        assert!(inner.bounds().contains(&pos), "setup: the pointer is over the inner list");
        vcx.simulate_mouse_move(pos, None, Modifiers::default());
        crate::smooth_scroll::forget_glides_for_test();
        let send = |vcx: &mut gpui::VisualTestContext, lines: f32| {
            vcx.update(|w, cx| {
                w.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: pos,
                        delta: ScrollDelta::Lines(point(0.0, lines)),
                        modifiers: Modifiers::default(),
                        touch_phase: TouchPhase::Moved,
                        source: Default::default(),
                    }),
                    cx,
                );
            });
        };
        let settle = |vcx: &mut gpui::VisualTestContext| {
            for _ in 0..120 {
                vcx.executor().advance_clock(std::time::Duration::from_millis(16));
                vcx.update(|w, cx| w.simulate_next_frame(cx));
                vcx.run_until_parked();
            }
        };
        // Each step alone is the inner list's.
        send(vcx, -3.0);
        settle(vcx);
        let inner_down = inner.offset().y;
        assert!((inner_down + px(100.0)).abs() < px(1.0), "one notch down goes to the inner list: {inner_down}");
        assert_eq!(outer.offset().y, outer_start, "one notch down leaves the outer list");
        send(vcx, 3.0);
        settle(vcx);
        assert!(inner.offset().y.abs() < px(1.0), "one notch up brings the inner list back: {}", inner.offset().y);
        assert_eq!(outer.offset().y, outer_start, "one notch up leaves the outer list");
        vcx.update(|_, cx| {
            inner.set_offset(point(px(0.0), px(0.0)));
            cx.refresh_windows();
        });
        vcx.run_until_parked();
        // Both in one frame.
        vcx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta: ScrollDelta::Lines(point(0.0, -3.0)),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta: ScrollDelta::Lines(point(0.0, 3.0)),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
        });
        vcx.run_until_parked();
        settle(vcx);
        assert_eq!(outer.offset().y, outer_start, "opposite cancelling wheel must be consumed by inner list and never scroll outer list");
        assert_eq!(inner.offset().y, px(0.0), "inner list settled at 0 after opposite wheels");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tab_bar_tree_and_settings_follow_shared_wheel_rule() {
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};

        let dir = std::env::temp_dir().join(format!("marklore-wheel-copies-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        for i in 0..30 {
            std::fs::write(lib.join(format!("note-{i:02}.md")), format!("# Note {i}\n\nBody {i}.\n")).unwrap();
        }
        let sp = dir.join("settings.cfg");
        let first = lib.join("note-00.md");

        let lib_open = lib.clone();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&crate::settings::current());
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(first), Default::default(), style, "test-wheel-copies", crate::settings::BODY_SIZE_DEFAULT, sp, w, cx)
        });
        vcx.simulate_resize(size(px(900.0), px(500.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let _ = s.open_library(lib_open.clone(), w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();

        let send = |vcx: &mut gpui::VisualTestContext, pos, ctrl, delta| {
            vcx.simulate_mouse_move(pos, None, Modifiers::default());
            vcx.update(|w, cx| {
                w.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: pos,
                        delta,
                        modifiers: Modifiers { control: ctrl, ..Default::default() },
                        touch_phase: TouchPhase::Moved,
                        source: Default::default(),
                    }),
                    cx,
                );
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };

        // Before #1: tab bar ignores Ctrl+touchpad and Ctrl+wheel, scrolls on plain wheel.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                for i in 1..12 {
                    let p = dir.join("Notes").join(format!("note-{i:02}.md"));
                    s.follow_link(
                        crate::editor::OpenTarget::Note { path: p, anchor: None },
                        crate::editor::OpenDisposition::NewTab,
                        crate::appshell::Opener::Elsewhere,
                        w,
                        cx,
                    );
                }
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        // The newest tab has been brought into view; back to the first one.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.tab_scroll.set_offset(point(px(0.0), px(0.0)));
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tab_scroll.offset().x), px(0.0), "tab bar: starts at the first tab");
        let tab_pos = vcx.update(|_, cx| shell.read(cx).tab_scroll.bounds().center());
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        send(vcx, tab_pos, true, ScrollDelta::Pixels(point(px(0.0), px(-40.0))));
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tab_scroll.offset().x), px(0.0), "tab bar: Ctrl+touchpad ignored");
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        send(vcx, tab_pos, true, ScrollDelta::Lines(point(0.0, -2.0)));
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tab_scroll.offset().x), px(0.0), "tab bar: Ctrl+wheel ignored");
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        send(vcx, tab_pos, false, ScrollDelta::Lines(point(0.0, -2.0)));
        assert!(vcx.update(|_, cx| shell.read(cx).tab_scroll.offset().x) < px(0.0), "tab bar: plain wheel scrolls sideways");

        // Before #2: tree keeps kb_tip on Ctrl+touchpad and upward wheel at top, clears only after real scroll.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                if let Some(t) = s.tree.as_mut() {
                    // Showing the open note has scrolled it down.
                    t.scroll_to_top_for_test();
                    t.set_kb_tip_for_test(true);
                }
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        let tree_pos = vcx.update(|_, cx| {
            shell.read(cx).tree.as_ref().unwrap().scroll_bounds_for_test().center()
        });
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        send(vcx, tree_pos, true, ScrollDelta::Pixels(point(px(0.0), px(-20.0))));
        assert!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().kb_tip_for_test()), "tree: Ctrl+touchpad keeps kb_tip");
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        send(vcx, tree_pos, false, ScrollDelta::Lines(point(0.0, 1.0)));
        assert!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().kb_tip_for_test()), "tree: upward wheel at top keeps kb_tip");
        send(vcx, tree_pos, false, ScrollDelta::Lines(point(0.0, -2.0)));
        assert!(!vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().kb_tip_for_test()), "tree: real downward scroll clears kb_tip");

        // Before #6: settings info popup stays open on Ctrl+touchpad and upward wheel at top, closes on real scroll.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_settings(Some(crate::settings_ui::PageId::Reading), w, cx);
                if let Some(panel) = s.settings_panel.as_mut() {
                    panel.info_open = Some("smooth-scroll");
                }
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let pane_pos = vcx.update(|_, cx| shell.read(cx).settings_panel.as_ref().unwrap().pane_scroll.bounds().center());
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        send(vcx, pane_pos, true, ScrollDelta::Pixels(point(px(0.0), px(-20.0))));
        assert_eq!(vcx.update(|_, cx| shell.read(cx).settings_panel.as_ref().unwrap().info_open), Some("smooth-scroll"), "settings: Ctrl+touchpad keeps info open");
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        send(vcx, pane_pos, false, ScrollDelta::Lines(point(0.0, 1.0)));
        assert_eq!(vcx.update(|_, cx| shell.read(cx).settings_panel.as_ref().unwrap().info_open), Some("smooth-scroll"), "settings: upward wheel at top keeps info open");
        send(vcx, pane_pos, false, ScrollDelta::Lines(point(0.0, -2.0)));
        assert_eq!(vcx.update(|_, cx| shell.read(cx).settings_panel.as_ref().unwrap().info_open), None, "settings: real scroll closes info");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn first_block_diagram_picture_and_formula_stay_at_top_and_diagram_zoom_keeps_top_edge() {
        use crate::editor::Editor;
        use crate::modes::Mode;
        use gpui::{Entity, TestAppContext, VisualTestContext};
        use std::path::PathBuf;

        fn open_read<'a>(
            cx: &'a mut TestAppContext,
            file: PathBuf,
            text: String,
        ) -> (Entity<Editor>, &'a mut VisualTestContext) {
            cx.update(|cx| cx.set_reduce_motion(true));
            let (ed, vcx) = cx.add_window_view(|_, cx| {
                Editor::from_text(
                    file,
                    text,
                    None,
                    crate::editor::state_tests::test_style(),
                    "test",
                    18,
                    PathBuf::new(),
                    cx,
                )
            });
            vcx.simulate_resize(size(px(1000.0), px(500.0)));
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Read, w, cx)));
            vcx.run_until_parked();
            (ed, vcx)
        }

        fn pump(vcx: &mut VisualTestContext, frames: usize) {
            for _ in 0..frames {
                vcx.run_until_parked();
                vcx.update(|w, cx| {
                    w.simulate_next_frame(cx);
                    w.draw(cx).clear(cx);
                });
            }
            vcx.run_until_parked();
        }

        let tail = "After.\n\n".repeat(60);
        // 1. First-block diagram
        {
            let note = format!("```mermaid\ngraph TD\nTopA-->TopB\nTopB-->TopC\n```\n\n{tail}");
            let mut cx = TestAppContext::single();
            let (ed, vcx) = open_read(&mut cx, PathBuf::from("Note.md"), note);
            pump(vcx, 6);
            vcx.update(|_, cx| {
                let top = ed.read(cx).list.logical_scroll_top();
                assert_eq!(top, gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) }, "diagram first block must stay at top");
            });
            let before_top_y = vcx.update(|_, cx| {
                let e = ed.read(cx);
                e.drag_state().diagram_bodies.borrow().first().map(|(_, b)| b.top())
            });
            vcx.update(|_, cx| {
                crate::diagram_view::set_inline_zoom(&ed, &TextPath::top(0), Some(2.0), cx);
            });
            pump(vcx, 4);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.list.logical_scroll_top(), gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) });
                if let (Some(y0), Some(y1)) = (before_top_y, e.drag_state().diagram_bodies.borrow().first().map(|(_, b)| b.top())) {
                    assert!((f32::from(y1 - y0)).abs() <= 1.0, "diagram zoom moved top edge: {y0:?} -> {y1:?}");
                }
            });
        }
        // 2. First-block display formula
        {
            let note = format!("$$\n\\sum_{{i=1}}^{{n}} i = \\frac{{n(n+1)}}{{2}}\n$$\n\n{tail}");
            let mut cx = TestAppContext::single();
            let (ed, vcx) = open_read(&mut cx, PathBuf::from("Note.md"), note);
            pump(vcx, 4);
            vcx.update(|_, cx| {
                assert_eq!(ed.read(cx).list.logical_scroll_top(), gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) }, "formula first block must stay at top");
            });
        }
        // 3. First-block picture (real PNG so async decode notes row 0's height)
        {
            let dir = std::env::temp_dir().join(format!(
                "marklore-t642q-pic-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            let img = image::RgbaImage::from_fn(600, 480, |x, y| {
                image::Rgba([(x % 255) as u8, (y % 255) as u8, 128, 255])
            });
            let mut png_bytes = Vec::new();
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
                .expect("encode png");
            std::fs::write(dir.join("pic.png"), png_bytes).expect("write png");
            let note_path = dir.join("pic.md");
            let note = format!("![pic](pic.png)\n\n{tail}");
            let mut cx = TestAppContext::single();
            let (ed, vcx) = open_read(&mut cx, note_path, note);
            pump(vcx, 8);
            vcx.update(|_, cx| {
                assert_eq!(ed.read(cx).list.logical_scroll_top(), gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) }, "picture first block must stay at top");
            });
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn for_window_equal_width_updates_cached_diagram_row() {
        let diag = "```mermaid\ngraph TD\nP1-->P2\nP2-->P3\n```";
        let prepared = super::super::prep::prepare_preview_payload(
            std::path::PathBuf::from("diag.md"),
            None,
            format!("Lead paragraph.\n\n{diag}\n"),
            false,
            &PeekLocation::Top,
            16.0,
            1.7,
            super::super::prep::PREVIEW_HINT_COL_W,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            false,
            None,
        );
        let before = f32::from(prepared.hints[1]);
        let font_px = 16.0 * crate::diagram::FONT_SHARE;
        let inner_w = super::super::prep::PREVIEW_HINT_COL_W - 2.0 * (crate::diagram_view::CARD_BORDER + crate::diagram_view::HOST_PAD);
        let key = crate::diagram::CompileKey::new(diag, crate::theme::current(), font_px, inner_w);
        crate::diagram_view::seed_compiled_for_test(key, diag, 200.0, 320.0);
        let updated = prepared.for_window(
            16.0,
            1.7,
            super::super::prep::PREVIEW_HINT_COL_W,
            0.0,
            None,
            None,
        );
        let after = f32::from(updated.hints[1]);
        assert!(after > before, "equal-width for_window must apply cached diagram height: {before} -> {after}");
    }

    #[test]
    fn for_window_reading_style_updates_places_and_code_hint() {
        struct RestoreSettings(crate::settings::Settings);
        impl Drop for RestoreSettings {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let prev = crate::settings::current();
        let _restore = RestoreSettings(prev.clone());
        let mut s = prev;
        s.typeface = crate::settings::Typeface::Serif;
        s.reading_style = crate::settings::ReadingStyle::Standard;
        crate::settings::set(s.clone());

        let text = format!("# Heading\n\nLead paragraph.\n\n```rust\n{}```\n", "y\n".repeat(12));
        let prepared = super::super::prep::prepare_preview_payload(
            std::path::PathBuf::from("style.md"),
            None,
            text,
            false,
            &PeekLocation::Top,
            16.0,
            1.7,
            super::super::prep::PREVIEW_HINT_COL_W,
            false,
            crate::settings::ReadingStyle::Standard,
            None,
            0.0,
            false,
            None,
        );
        let std_gap = prepared.bundle.places[1].space_above;
        let std_code = f32::from(prepared.hints[2]);

        s.reading_style = crate::settings::ReadingStyle::Compact;
        crate::settings::set(s);
        let updated = prepared.for_window(
            16.0,
            1.7,
            super::super::prep::PREVIEW_HINT_COL_W,
            0.0,
            None,
            None,
        );
        let compact_gap = updated.bundle.places[1].space_above;
        let compact_code = f32::from(updated.hints[2]);
        assert!(
            (compact_gap - std_gap).abs() > 0.5,
            "for_window must recompute places on reading style change: {std_gap} -> {compact_gap}"
        );
        assert!(
            compact_code < std_code,
            "for_window must shrink code hint for compact serif style: {std_code} -> {compact_code}"
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn preview_card_reading_style_and_clamped_resize_update_estimates() {
        struct RestoreSettings(crate::settings::Settings);
        impl Drop for RestoreSettings {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let prev = crate::settings::current();
        let _restore = RestoreSettings(prev.clone());
        let mut s = prev;
        s.typeface = crate::settings::Typeface::Serif;
        s.reading_style = crate::settings::ReadingStyle::Standard;
        crate::settings::set(s.clone());

        let dir = std::env::temp_dir().join(format!("marklore-peek-style-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("card.md");
        let mut text = String::new();
        for i in 0..30 {
            text.push_str(&format!("Paragraph {i}.\n\n"));
        }
        let code_row = 30usize;
        text.push_str(&format!("```rust\n{}```\n", "y\n".repeat(12)));
        for i in 0..25 {
            text.push_str(&format!("\nMid spacer {i}.\n"));
        }
        let wrap_row = 56usize;
        text.push_str(&format!("\n```rust\n{}\n```\n", "z".repeat(160)));
        for i in 0..25 {
            text.push_str(&format!("\nTail spacer {i}.\n"));
        }
        let diag_row = 82usize;
        let diag_lines: String = (0..60).map(|i| format!("D{i}-->D{}\n", i + 1)).collect();
        text.push_str(&format!("\n```mermaid\ngraph TD\n{diag_lines}```\n"));
        text.push_str("\nAfter the diagram.\n");
        std::fs::write(&path, text).unwrap();
        let path = path.canonicalize().unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&s);
        let (shell, vcx) = cx.add_window_view(|w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(path.clone()), Default::default(), style, "test-peek-style", s.body_size, dir.join("settings.cfg"), w, cx)
        });
        vcx.update(|w, _| w.activate_window());
        vcx.simulate_resize(size(px(1200.0), px(800.0)));
        vcx.run_until_parked();
        let (ed, peek) = vcx.update(|_, cx| {
            let sh = shell.read(cx);
            (sh.editor().unwrap().clone(), sh.note_peek().clone())
        });
        vcx.update(|w, cx| {
            peek.update(cx, |pk, cx| {
                pk.request(row_preview(&path, ed.entity_id(), PeekLocation::Top), cx);
                assert!(pk.toggle_pin(Some(w), cx));
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        let show_row = |vcx: &mut gpui::VisualTestContext, item_ix| {
            vcx.update(|_, cx| peek.update(cx, |pk, cx| {
                pk.loaded().unwrap().list.scroll_to(gpui::ListOffset { item_ix, offset_in_item: px(0.0) });
                cx.notify();
            }));
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        let std_code = vcx.update(|_, cx| {
            let list = &peek.read(cx).loaded().expect("loaded").list;
            assert!(!list.is_item_measured(code_row));
            f32::from(list.item_span(code_row).expect("code hint").1)
        });
        let mut next = s;
        next.reading_style = crate::settings::ReadingStyle::Compact;
        vcx.update(|w, cx| shell.update(cx, |sh, cx| sh.apply_settings(next, w, cx)));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let compact_code = vcx.update(|_, cx| {
            let list = &peek.read(cx).loaded().expect("loaded").list;
            assert!(!list.is_item_measured(code_row));
            f32::from(list.item_span(code_row).expect("compact code hint").1)
        });
        assert!(compact_code < std_code, "preview card compact style must shrink code height: {std_code} -> {compact_code}");
        show_row(vcx, code_row);
        let code_drawn = vcx.update(|_, cx| {
            f32::from(peek.read(cx).loaded().expect("loaded").list.bounds_for_item(code_row).expect("code drawn").size.height)
        });
        assert!((compact_code - code_drawn).abs() <= 24.0, "compact code: est={compact_code} drawn={code_drawn}");

        // Equal-width height-only card resize: keeps already-measured off-screen non-diagram row and updates off-screen diagram row.
        show_row(vcx, 0);
        let diag_tall = vcx.update(|_, cx| {
            let list = &peek.read(cx).loaded().expect("loaded").list;
            assert!(!list.laid_out_item_range().contains(&code_row) && list.is_item_measured(code_row), "code_row must be off-screen and measured");
            assert!(!list.is_item_measured(diag_row), "diag_row must be off-screen and unmeasured");
            f32::from(list.item_span(diag_row).expect("tall diag hint").1)
        });
        // A status strip consumes real body space even while the hints wait.
        use super::super::float_win::ResizeEdge;
        let bottom = vcx.update(|w, cx| peek.update(cx, |pk, cx| {
            let rect = pk.resolved_rect(w.viewport_size(), cx);
            let start = point(px(rect.left + rect.width * 0.5), px(rect.bottom()));
            pk.status = "Preview status".into();
            pk.start_resize_drag(ResizeEdge::S, start, w, cx);
            assert!(pk.update_drag(start - point(px(0.0), px(80.0)), true, false, w, cx));
            assert!(!pk.resize_flush_due.get());
            start
        }));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|w, cx| peek.update(cx, |pk, cx| {
            let loaded = pk.loaded().unwrap();
            let h = f32::from(loaded.list.viewport_bounds().size.height);
            assert_eq!(pk.card_viewport_h.get(), h);
            assert!(loaded.estimated_viewport_h.get() > h + 80.0);
            assert_eq!(f32::from(loaded.list.item_span(diag_row).unwrap().1), diag_tall);
            assert!(loaded.list.is_item_measured(code_row));
            // The next movement is due for a refresh even at unchanged width.
            pk.last_resize_remeasure = None;
            assert!(pk.update_drag(bottom - point(px(0.0), px(140.0)), true, false, w, cx));
            assert!(pk.resize_flush_due.get());
        }));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|_, cx| peek.update(cx, |pk, cx| {
            let loaded = pk.loaded().unwrap();
            assert_eq!(loaded.estimated_viewport_h.get(), pk.card_viewport_h.get());
            assert!(loaded.list.is_item_measured(code_row));
            assert!(f32::from(loaded.list.item_span(diag_row).unwrap().1) < diag_tall - 40.0);
            pk.status.clear();
            assert!(pk.finish_drag(cx));
        }));
        vcx.simulate_resize(size(px(1200.0), px(360.0)));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let (code_kept, diag_short) = vcx.update(|_, cx| {
            let list = &peek.read(cx).loaded().expect("loaded").list;
            assert!(!list.laid_out_item_range().contains(&code_row) && list.is_item_measured(code_row), "height-only card resize must keep off-screen measured row");
            assert!(!list.is_item_measured(diag_row), "diag_row must remain unmeasured off-screen");
            (
                f32::from(list.item_span(code_row).expect("kept code").1),
                f32::from(list.item_span(diag_row).expect("short diag hint").1),
            )
        });
        assert!((code_kept - code_drawn).abs() < 0.5, "height-only card resize must keep measured row: {code_drawn} vs {code_kept}");
        assert!(diag_short < diag_tall - 40.0, "height-only card resize must shrink off-screen diagram: {diag_tall} -> {diag_short}");
        show_row(vcx, diag_row);
        let diag_drawn = vcx.update(|_, cx| {
            f32::from(peek.read(cx).loaded().expect("loaded").list.bounds_for_item(diag_row).expect("short diag drawn").size.height)
        });
        assert!((diag_short - diag_drawn).abs() <= 24.0, "height-only card diagram: est={diag_short} drawn={diag_drawn}");

        // Widen the pinned card itself first. Its default width and the
        // clamped width can wrap exactly the same number of lines.
        show_row(vcx, 0);
        vcx.update(|w, cx| peek.update(cx, |pk, cx| {
            let rect = pk.resolved_rect(w.viewport_size(), cx);
            let start = point(px(rect.left), px(rect.top + rect.height * 0.5));
            pk.start_resize_drag(ResizeEdge::W, start, w, cx);
            assert!(pk.update_drag(start - point(px(320.0), px(0.0)), true, false, w, cx));
        }));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|_, cx| peek.update(cx, |pk, cx| {
            let loaded = pk.loaded().unwrap();
            assert!(f32::from(loaded.list.viewport_bounds().size.width) > 700.0);
            assert!(loaded.list.item_span(wrap_row).is_some());
            assert!(pk.finish_drag(cx));
        }));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let wide_wrapped_h = vcx.update(|_, cx| {
            let list = &peek.read(cx).loaded().expect("loaded").list;
            assert!(!list.is_item_measured(wrap_row), "wrap_row must be unmeasured off-screen");
            assert!(list.viewport_bounds().size.width > px(700.0));
            f32::from(list.item_span(wrap_row).expect("wide wrapped hint").1)
        });
        vcx.simulate_resize(size(px(420.0), px(500.0)));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let narrow_wrapped_h = vcx.update(|_, cx| {
            let list = &peek.read(cx).loaded().expect("loaded").list;
            assert!(!list.is_item_measured(wrap_row), "narrow wrap_row must remain unmeasured off-screen");
            assert!(list.viewport_bounds().size.width < px(420.0));
            f32::from(list.item_span(wrap_row).expect("narrow wrapped hint").1)
        });
        assert!(
            narrow_wrapped_h > wide_wrapped_h + 15.0,
            "clamped narrow card must wrap long code line taller: wide={wide_wrapped_h} narrow={narrow_wrapped_h}"
        );
        show_row(vcx, wrap_row);
        let narrow_wrapped_drawn = vcx.update(|_, cx| {
            let list = &peek.read(cx).loaded().expect("loaded").list;
            assert!(list.is_item_measured(wrap_row), "narrow wrap_row must be measured after scrolling in");
            f32::from(list.bounds_for_item(wrap_row).expect("narrow wrapped drawn").size.height)
        });
        assert!((narrow_wrapped_h - narrow_wrapped_drawn).abs() <= 24.0, "clamped narrow wrapped card: est={narrow_wrapped_h} drawn={narrow_wrapped_drawn}");
        show_row(vcx, 0);
        vcx.update(|_, cx| {
            peek.update(cx, |pk, cx| {
                pk.set_code_wrapped(&TextPath::top(wrap_row), false, cx);
                // An early pass with the wrong row count must leave the
                // wrap change for the next real card layout.
                let loaded = pk.loaded().unwrap();
                let list = &loaded.list;
                let len = list.item_count();
                list.splice(len..len, 1);
                pk.flush_loaded_heights(
                    f32::from(list.viewport_bounds().size.width),
                    loaded.estimated_inner_w.get(),
                    loaded.estimated_viewport_h.get(),
                );
                list.splice(len..len + 1, 0);
            });
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let unwrapped_h = vcx.update(|_, cx| {
            let list = &peek.read(cx).loaded().unwrap().list;
            assert!(!list.is_item_measured(wrap_row));
            f32::from(list.item_span(wrap_row).expect("unwrapped hint").1)
        });
        assert!(unwrapped_h < narrow_wrapped_h, "unwrapping in clamped card must shrink row: {narrow_wrapped_h} -> {unwrapped_h}");
        show_row(vcx, wrap_row);
        let unwrapped_drawn = vcx.update(|_, cx| {
            f32::from(peek.read(cx).loaded().unwrap().list.bounds_for_item(wrap_row).expect("unwrapped drawn").size.height)
        });
        assert!((unwrapped_h - unwrapped_drawn).abs() <= 24.0, "unwrapped clamped card: est={unwrapped_h} drawn={unwrapped_drawn}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
