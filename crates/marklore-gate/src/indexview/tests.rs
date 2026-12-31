#[cfg(test)]
mod suite {
    use gpui::{ListOffset, point, px};
    use marklore_core::Block;

    use crate::settings::IndexExcerptMode;
    use super::super::*;
    use super::super::{actions::*, load::*, render::*, slots::*};
    fn should_recycle_created_page(
        open_draft: Option<(&str, bool)>,
        disk_text: Option<&str>,
        initial_text: &str,
        expected_id: Option<&treeops::FileIdentity>,
        actual_id: Option<&treeops::FileIdentity>,
    ) -> bool {
        if open_draft.is_some_and(|(live, dirty)| dirty || live != initial_text) {
            return false;
        }
        let Some(exp) = expected_id else {
            return false;
        };
        actual_id == Some(exp) && disk_text == Some(initial_text)
    }


    #[test]
    fn created_page_recycle_respects_open_drafts_disk_and_identity() {
        let init = "# Page\n";
        let id_a = treeops::FileIdentity {
            volume_or_dev: 1,
            file_id: 100,
            size: init.len() as u64,
            modified: None,
            born: None,
        };
        let id_b = treeops::FileIdentity {
            volume_or_dev: 1,
            file_id: 101,
            size: init.len() as u64,
            modified: None,
            born: None,
        };
        assert!(should_recycle_created_page(None, Some(init), init, Some(&id_a), Some(&id_a)));
        assert!(should_recycle_created_page(Some((init, false)), Some(init), init, Some(&id_a), Some(&id_a)));
        assert!(!should_recycle_created_page(None, Some(init), init, None, Some(&id_a)));
        assert!(!should_recycle_created_page(None, Some(init), init, Some(&id_a), Some(&id_b)));
        assert!(!should_recycle_created_page(None, Some(init), init, Some(&id_a), None));
        assert!(!should_recycle_created_page(Some((init, true)), Some(init), init, Some(&id_a), Some(&id_a)));
        assert!(!should_recycle_created_page(Some(("# Page\n\nEdit\n", true)), Some(init), init, Some(&id_a), Some(&id_a)));
        assert!(!should_recycle_created_page(Some(("# Page\n\nEdit\n", false)), Some(init), init, Some(&id_a), Some(&id_a)));
        assert!(!should_recycle_created_page(None, Some("# Edited on disk\n"), init, Some(&id_a), Some(&id_a)));
        assert!(!should_recycle_created_page(None, None, init, Some(&id_a), None));
    }

    #[test]
    fn remap_entry_after_prose_commit_targets_clicked_row_not_shifted_neighbor() {
        let before = "# Index\n\nProse line\n\n- [Row A](A.md)\n- [Row B](B.md)\n";
        let after = "# Index\n\nProse line\nAdded prose line\n\n- [Row A](A.md)\n- [Row B](B.md)\n";
        let before_scan = index_list::scan_index(before);
        let after_scan = index_list::scan_index(after);
        let row_b_before = &before_scan.entries[1];
        assert_eq!(row_b_before.line, 5);
        let orig_b_start = before_scan.lines[row_b_before.line].start;

        // Before the edit, A occupied line 4 and B occupied line 5.
        // After inserting a line above, A moves onto line 5 and B onto line 6.
        // Remapping B must yield (1, 6), never A at line 5.
        assert_eq!(
            remap_entry_after_edit(before, &after_scan, orig_b_start, "B.md"),
            Some((1, 6))
        );
        assert_eq!(
            remap_entry_after_edit(before, &after_scan, orig_b_start, "A.md"),
            None
        );

        // If the edit deleted or replaced row B itself, remapping returns None.
        let replaced = "# Index\n\nProse line\n\n- [Row A](A.md)\n- [Row C](C.md)\n";
        let replaced_scan = index_list::scan_index(replaced);
        assert_eq!(
            remap_entry_after_edit(before, &replaced_scan, orig_b_start, "B.md"),
            None
        );

        // Pure insertion right at Row A's start (no blank line between prose and Row A)
        // must shift Row A forward rather than staying at the inserted line.
        let tight_before = "Prose\n- [Row A](A.md)\n";
        let tight_after = "Prose\nExtra\n- [Row A](A.md)\n";
        let tight_b_scan = index_list::scan_index(tight_before);
        let tight_a_scan = index_list::scan_index(tight_after);
        let orig_a_start = tight_b_scan.lines[tight_b_scan.entries[0].line].start;
        assert_eq!(
            remap_entry_after_edit(tight_before, &tight_a_scan, orig_a_start, "A.md"),
            Some((0, 2))
        );
    }

    #[test]
    fn classify_index_title_edit_routes_resolved_children_and_unresolved_links() {
        let folder = PathBuf::from("/kb/sub");
        let note_child = FolderChild {
            name: "Topic.md".into(),
            path: folder.join("Topic.md"),
            directory: false,
            title: Some("Topic Heading".into()),
            heading: Some("Topic Heading".into()),
            excerpt: None,
            page_count: None,
        };
        let dir_child = FolderChild {
            name: "ChildDir".into(),
            path: folder.join("ChildDir"),
            directory: true,
            title: None,
            heading: None,
            excerpt: None,
            page_count: None,
        };
        assert_eq!(
            classify_index_title_edit(
                Some("Topic.md"),
                Some(LoadStatus::Ready),
                Some(&folder),
                Some(&note_child),
                "Custom Label",
                true,
                true,
            ),
            RenameAction::RenameNote {
                folder: folder.clone(),
                old_name: "Topic.md".into(),
                shown: "Topic Heading".into(),
            }
        );
        assert_eq!(
            classify_index_title_edit(
                Some("ChildDir"),
                Some(LoadStatus::Ready),
                Some(&folder),
                Some(&dir_child),
                "ChildDir Label",
                true,
                true,
            ),
            RenameAction::RenameNote {
                folder: folder.clone(),
                old_name: "ChildDir".into(),
                shown: "ChildDir Label".into(),
            }
        );
        assert_eq!(
            classify_index_title_edit(
                Some("Missing.md"),
                Some(LoadStatus::Ready),
                Some(&folder),
                None,
                "Missing",
                true,
                true,
            ),
            RenameAction::EditLabel
        );
        assert_eq!(
            classify_index_title_edit(
                None,
                Some(LoadStatus::Ready),
                Some(&folder),
                None,
                "External",
                true,
                true,
            ),
            RenameAction::EditLabel
        );
        assert_eq!(
            classify_index_title_edit(
                Some("Topic.md"),
                Some(LoadStatus::Ready),
                Some(&folder),
                Some(&note_child),
                "Topic",
                false,
                true,
            ),
            RenameAction::EditLabel
        );
        assert_eq!(
            classify_index_title_edit(
                Some("Topic.md"),
                Some(LoadStatus::Loading),
                Some(&folder),
                None,
                "Topic",
                true,
                true,
            ),
            RenameAction::WaitFolderLoading
        );
    }

    #[test]
    fn extract_href_anchor_preserves_and_decodes_fragments() {
        assert_eq!(extract_href_anchor("Topic.md#details").as_deref(), Some("details"));
        assert_eq!(
            extract_href_anchor("Topic.md#%E8%AF%A6%E6%83%85").as_deref(),
            Some("详情")
        );
        assert_eq!(
            extract_href_anchor("Topic.md#sec \"Title\"").as_deref(),
            Some("sec")
        );
        assert_eq!(
            extract_href_anchor("<My Topic.md#sec one>").as_deref(),
            Some("sec one")
        );
        assert_eq!(extract_href_anchor("Topic.md"), None);
        assert_eq!(extract_href_anchor("Topic.md#"), None);
    }

    #[test]
    fn hit_test_index_drop_requires_both_axes_in_viewport_and_row() {
        let scan = index_list::scan_index("- [A](A.md)\n  - [A1](A1.md)\n- [B](B.md)\n");
        let viewport = Bounds::new(point(px(240.0), px(100.0)), gpui::size(px(800.0), px(400.0)));
        let row_bounds = HitMap::<HashMap<String, PaintedRowBound>>::default();
        let mut rows = row_bounds.begin(1);
        rows.insert(
            "own:0".to_string(),
            PaintedRowBound {
                entry_index: 0,
                line: 0,
                href: "A.md".into(),
                bounds: Bounds::new(point(px(260.0), px(120.0)), gpui::size(px(760.0), px(28.0))),
            },
        );
        rows.insert(
            "own:1".to_string(),
            PaintedRowBound {
                entry_index: 1,
                line: 1,
                href: "A1.md".into(),
                bounds: Bounds::new(point(px(260.0), px(148.0)), gpui::size(px(760.0), px(28.0))),
            },
        );
        rows.insert(
            "own:2".to_string(),
            PaintedRowBound {
                entry_index: 2,
                line: 2,
                href: "B.md".into(),
                bounds: Bounds::new(point(px(260.0), px(176.0)), gpui::size(px(760.0), px(28.0))),
            },
        );
        drop(rows);
        let src = IxDragSource::Entry {
            ix_id: "own:0".into(),
            entry_index: 0,
            line: 0,
            href: "A.md".into(),
            doc_rev: 1,
        };

        // Inside viewport and row B.
        let hit = hit_test_index_drop(point(px(400.0), px(190.0)), viewport, &row_bounds, &src, &scan, 1);
        assert_eq!(
            hit,
            Some(IxDropTarget {
                ix_id: "own:2".into(),
                entry_index: 2,
                place: IndexPlace::Into,
            })
        );
        // Same y as row B, but x over library sidebar (left of viewport).
        assert_eq!(
            hit_test_index_drop(point(px(120.0), px(190.0)), viewport, &row_bounds, &src, &scan, 1),
            None
        );
        // Right of row/viewport.
        assert_eq!(
            hit_test_index_drop(point(px(1080.0), px(190.0)), viewport, &row_bounds, &src, &scan, 1),
            None
        );
        // Above/below viewport.
        assert_eq!(
            hit_test_index_drop(point(px(400.0), px(90.0)), viewport, &row_bounds, &src, &scan, 1),
            None
        );
        // Dropping onto self or descendant is rejected.
        assert_eq!(
            hit_test_index_drop(point(px(400.0), px(134.0)), viewport, &row_bounds, &src, &scan, 1),
            None
        );
        assert_eq!(
            hit_test_index_drop(point(px(400.0), px(162.0)), viewport, &row_bounds, &src, &scan, 1),
            None
        );

        // Stale drop targets (older doc_rev or reordered entries) must be cancelled for both Entry and Unlisted drags.
        let unlisted_src_stale = IxDragSource::Unlisted {
            child: FolderChild {
                name: "C.md".into(),
                path: PathBuf::from("/kb/C.md"),
                directory: false,
                title: Some("C".into()),
                heading: Some("C".into()),
                excerpt: None,
                page_count: None,
            },
            display: "C".into(),
            doc_rev: 1,
        };
        let reordered_scan = index_list::scan_index("- [B](B.md)\n- [A](A.md)\n");
        assert_eq!(
            hit_test_index_drop(
                point(px(400.0), px(190.0)),
                viewport,
                &row_bounds,
                &unlisted_src_stale,
                &reordered_scan,
                2
            ),
            None
        );
        // Even if drag started at rev 2, stale painted bounds from rev 1 or mismatched href/line cancel the drop.
        let unlisted_src_cur = IxDragSource::Unlisted {
            child: FolderChild {
                name: "C.md".into(),
                path: PathBuf::from("/kb/C.md"),
                directory: false,
                title: Some("C".into()),
                heading: Some("C".into()),
                excerpt: None,
                page_count: None,
            },
            display: "C".into(),
            doc_rev: 2,
        };
        assert_eq!(
            hit_test_index_drop(
                point(px(400.0), px(190.0)),
                viewport,
                &row_bounds,
                &unlisted_src_cur,
                &reordered_scan,
                2
            ),
            None
        );
        // Touch modality suppresses hover excerpts only, never Below excerpts.
        assert!(should_show_row_excerpt(IndexExcerptMode::Below, true, true));
        assert!(!should_show_row_excerpt(IndexExcerptMode::Hover, true, true));
        assert!(should_show_row_excerpt(IndexExcerptMode::Hover, true, false));
    }

    #[test]
    fn a_painted_row_moves_with_its_slot_until_the_slots_change() {
        let at = |y: f32| Bounds::new(point(px(0.0), px(y)), gpui::size(px(100.0), px(20.0)));
        let live = point(px(0.0), px(38.0));
        let mut st = super::super::hover::IndexHoverState::default();
        st.sync_geometry_sig((3, 0, 2), |_| None);
        st.record_slot_origin(1, point(px(0.0), px(8.0)));
        st.record_row(1, at(10.0));
        assert_eq!(st.row_at((3, 0, 2), 1, live), Some(at(40.0)));
        // The page can be drawn again without its rows, which only moved.
        st.sync_geometry_sig((3, 0, 2), |_| None);
        assert_eq!(st.row_at((3, 0, 2), 1, live), Some(at(40.0)));
        assert_eq!(st.row_at((3, 0, 2), 0, live), None, "not painted");
        assert_eq!(st.row_at((4, 0, 2), 1, live), None, "changed since the paint");
        st.sync_geometry_sig((4, 0, 2), |_| None);
        assert_eq!(st.row_at((4, 0, 2), 1, live), None);
    }

    #[test]
    fn library_changes_invalidate_affected_folder_and_excerpts_only() {
        let dir = PathBuf::from("/kb/ch");
        let idx_file = dir.join("_目录.md");
        let sib = dir.join("Sec1.md");
        let other_dir = PathBuf::from("/kb/other");
        let other_note = other_dir.join("Note.md");
        let sub_dir = dir.join("Sub");
        let sub_note = sub_dir.join("Deep.md");

        let mut ix = IndexViewState::new();
        let mut info = FolderInfo::new(dir.clone());
        info.status = LoadStatus::Ready;
        info.excerpts.insert("own:sec1.md".into(), "old sib".into());
        info.asked.insert("own:sec1.md".into());
        info.excerpts.insert(path_lower(&other_note), "old other".into());
        info.asked.insert(path_lower(&other_note));
        info.excerpts.insert(path_lower(&sub_note), "old deep".into());
        info.asked.insert(path_lower(&sub_note));
        ix.folder = Some(info);
        let mut sub_info = SubfolderInfo::new(sub_dir.clone());
        sub_info.status = LoadStatus::Ready;
        let sub_key = marklore_core::backlinks::path_key(&sub_dir);
        ix.subfolders.insert(sub_key.clone(), sub_info);

        // Saving the index itself does not invalidate sibling/other caches.
        assert!(!ix.apply_library_changes(&idx_file, &[LibraryChange::Notes(vec![idx_file.clone()])]));
        assert!(!ix.folder.as_ref().unwrap().stale);
        assert!(ix.folder.as_ref().unwrap().excerpts.contains_key("own:sec1.md"));

        // Saving a sibling invalidates that sibling's excerpt and marks folder stale (keeping Ready status).
        assert!(ix.apply_library_changes(&idx_file, &[LibraryChange::Notes(vec![sib])]));
        let f = ix.folder.as_ref().unwrap();
        assert_eq!(f.status, LoadStatus::Ready);
        assert!(f.stale);
        assert!(!f.excerpts.contains_key("own:sec1.md"));
        assert!(!f.asked.contains("own:sec1.md"));
        assert!(f.excerpts.contains_key(&path_lower(&other_note)));
        assert!(!ix.subfolders.get(&sub_key).unwrap().stale);

        // Saving a subfolder note invalidates its excerpt and subfolder cache.
        ix.folder.as_mut().unwrap().stale = false;
        assert!(ix.apply_library_changes(&idx_file, &[LibraryChange::Notes(vec![sub_note.clone()])]));
        assert!(!ix.folder.as_ref().unwrap().excerpts.contains_key(&path_lower(&sub_note)));
        assert!(ix.subfolders.get(&sub_key).unwrap().stale);

        // Folder change on a sibling folder marks subfolder stale when matching, and full All clears all.
        ix.subfolders.get_mut(&sub_key).unwrap().stale = false;
        assert!(ix.apply_library_changes(&idx_file, &[LibraryChange::Folders(vec![sub_dir.clone()])]));
        assert!(ix.subfolders.get(&sub_key).unwrap().stale);
        assert!(ix.apply_library_changes(&idx_file, &[LibraryChange::All]));
        assert!(ix.folder.as_ref().unwrap().excerpts.is_empty());
        assert!(ix.folder.as_ref().unwrap().asked.is_empty());
    }

    #[test]
    fn excerpt_queue_preserves_batches_and_handles_mid_flight_invalidation() {
        let dir = PathBuf::from("/kb");
        let mut info = FolderInfo::new(dir.clone());
        info.status = LoadStatus::Ready;
        let mut queue = VecDeque::new();

        let batch1 = vec![ExcerptRequest {
            excerpt_key: "own:a.md".into(),
            path: dir.join("A.md"),
            title: "A".into(),
        }];
        let batch2 = vec![ExcerptRequest {
            excerpt_key: "own:b.md".into(),
            path: dir.join("B.md"),
            title: "B".into(),
        }];
        assert!(!enqueue_excerpt_requests(&mut info, &mut queue, batch1, |_| None));
        let in_flight: Vec<ExcerptRequest> = queue.drain(..).collect();
        assert_eq!(in_flight.len(), 1);
        // Second batch arrives while first is in flight: both keys stay queued and asked.
        assert!(!enqueue_excerpt_requests(&mut info, &mut queue, batch2, |_| None));
        assert_eq!(queue.len(), 1);
        assert!(info.asked.contains("own:a.md"));
        assert!(info.asked.contains("own:b.md"));

        // Mid-flight invalidation of A prevents stale result and unasks A so it can reload.
        let mut stale = HashSet::new();
        stale.insert("own:a.md".into());
        let (any_ok, any_stale, changed_stale) = apply_excerpt_batch_results(
            &mut info,
            &stale,
            vec![("own:a.md".into(), "stale A".into())],
        );
        assert!(!any_ok);
        assert!(any_stale);
        assert!(changed_stale.is_empty());
        assert!(!info.asked.contains("own:a.md"));
        assert!(!info.excerpts.contains_key("own:a.md"));

        // Second batch completes normally.
        let batch2_drained: Vec<ExcerptRequest> = queue.drain(..).collect();
        assert_eq!(batch2_drained[0].excerpt_key, "own:b.md");
        let (any_ok, any_stale, changed_ok) = apply_excerpt_batch_results(
            &mut info,
            &HashSet::new(),
            vec![("own:b.md".into(), "fresh B".into())],
        );
        assert!(any_ok);
        assert!(!any_stale);
        assert!(changed_ok.contains("own:b.md"));
        assert_eq!(info.excerpts.get("own:b.md").map(String::as_str), Some("fresh B"));
    }

    #[test]
    fn relocate_publish_checks_request_id_line_rev_and_link() {
        let text = "- [Missing](Missing.md)\n";
        let scan = index_list::scan_index(text);
        let menu = RelocateMenu {
            entry_line: 0,
            doc_rev: 3,
            orig_href: "Missing.md".into(),
            choices: Vec::new(),
            selected: 0,
            bounds: None,
            loading: true,
            request_id: 7,
        };
        assert!(should_publish_relocate(Some(&menu), 7, 0, 3, 3, "Missing.md", &scan));
        assert!(!should_publish_relocate(Some(&menu), 6, 0, 3, 3, "Missing.md", &scan));
        assert!(!should_publish_relocate(Some(&menu), 7, 1, 3, 3, "Missing.md", &scan));
        assert!(!should_publish_relocate(Some(&menu), 7, 0, 3, 4, "Missing.md", &scan));
        assert!(!should_publish_relocate(Some(&menu), 7, 0, 3, 3, "Other.md", &scan));
        let shifted = index_list::scan_index("- [Other](Other.md)\n");
        assert!(!should_publish_relocate(Some(&menu), 7, 0, 3, 3, "Missing.md", &shifted));
        assert!(!should_publish_relocate(None, 7, 0, 3, 3, "Missing.md", &scan));
    }

    #[test]
    fn default_fold_depends_on_entry_count() {
        // Subfolders always start collapsed; in-folder sub-pages <= 12 open at level 1, collapse at level 2+ or nested.
        assert!(!entry_default_closed(5, 1, false, false));
        assert!(entry_default_closed(5, 1, false, true));
        assert!(entry_default_closed(5, 2, false, false));
        assert!(entry_default_closed(5, 2, false, true));
        assert!(entry_default_closed(5, 1, true, false));
        assert!(!entry_default_closed(12, 1, false, false));
        assert!(entry_default_closed(12, 1, false, true));

        // > 12 entries: every group starts collapsed on first open.
        assert!(entry_default_closed(13, 1, false, false));
        assert!(entry_default_closed(13, 1, false, true));
        assert!(entry_default_closed(40, 1, false, false));
        assert!(entry_default_closed(40, 2, false, false));

        // User overrides win over default_closed (e.g., opening a level-1 folder in a 5-entry index).
        let mut folded = HashSet::new();
        let def_small_folder = entry_default_closed(5, 1, false, true);
        assert!(is_entry_closed(&folded, "ix:sub/", def_small_folder));
        set_entry_closed(&mut folded, "ix:sub/", def_small_folder, false);
        assert!(!is_entry_closed(&folded, "ix:sub/", def_small_folder));

        let def = entry_default_closed(40, 1, false, false);
        assert!(is_entry_closed(&folded, "ix:ch1.md", def));
        set_entry_closed(&mut folded, "ix:ch1.md", def, false);
        assert!(!is_entry_closed(&folded, "ix:ch1.md", def));
        set_entry_closed(&mut folded, "ix:ch1.md", def, true);
        assert!(is_entry_closed(&folded, "ix:ch1.md", def));
    }

    #[test]
    fn read_note_meta_reads_title_and_excerpt_under_4kb() {
        let dir = std::env::temp_dir().join(format!("marklore-ixmeta-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("Note.md");
        let filler = "x".repeat(5000);
        let content = format!(
            "---\ntitle: Front Title\n---\n# Real Title\n\n**Bold** and $x^2$ excerpt!\n\n{filler}\n"
        );
        std::fs::write(&note, content).unwrap();

        let (title, heading, excerpt) = read_note_meta(&note, true);
        assert_eq!(title.as_deref(), Some("Real Title"));
        assert_eq!(heading.as_deref(), Some("Real Title"));
        assert_eq!(excerpt.as_deref(), Some("Bold and x² excerpt!"));

        let (_, _, skipped_excerpt) = read_note_meta(&note, false);
        assert_eq!(skipped_excerpt, None);

        // A YAML title alone names no row: the row falls back to the file name.
        let yaml = dir.join("area.md");
        std::fs::write(&yaml, "---\ntitle: \"**Area**\"\n---\n\nBody.\n").unwrap();
        assert_eq!(read_note_meta(&yaml, false).0, None);

        // Text beyond 4 KB is never read.
        let late_note = dir.join("Late.md");
        let pad = " ".repeat(4500);
        std::fs::write(&late_note, format!("# Head\n\n{pad}\nLate body beyond 4KB.\n")).unwrap();
        let (t2, _, ex2) = read_note_meta(&late_note, true);
        assert_eq!(t2.as_deref(), Some("Head"));
        assert_eq!(ex2.as_deref(), Some(""));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn should_rebuild_list_state_preserves_when_count_and_layout_match() {
        let sig_below = (IndexExcerptMode::Below as u8, 16.0f32.to_bits(), 680.0f32.to_bits());
        let sig_hover = (IndexExcerptMode::Hover as u8, 16.0f32.to_bits(), 680.0f32.to_bits());
        assert!(should_rebuild_list_state(false, 10, 10, sig_below, sig_below));
        assert!(!should_rebuild_list_state(true, 10, 10, sig_below, sig_below));
        assert!(should_rebuild_list_state(true, 10, 12, sig_below, sig_below));
        assert!(should_rebuild_list_state(true, 10, 10, sig_below, sig_hover));
    }

    #[test]
    fn parse_missing_create_target_validates_decoded_destination() {
        assert_eq!(parse_missing_create_target("%2FTopic.md"), None);
        assert_eq!(parse_missing_create_target("%5CTopic.md"), None);
        assert_eq!(parse_missing_create_target("..%2FTopic.md"), None);
        assert_eq!(parse_missing_create_target("C%3ATopic.md"), None);
        assert_eq!(parse_missing_create_target("Sub%2FTopic.md"), None);
        assert_eq!(parse_missing_create_target("Sub//SUMMARY.md"), None);
        assert_eq!(parse_missing_create_target("image.png"), None);
        assert_eq!(
            parse_missing_create_target("./Topic%20A.md"),
            Some(MissingCreateTarget::Note {
                name: "Topic A.md".into()
            })
        );
        assert_eq!(
            parse_missing_create_target("Sub/"),
            Some(MissingCreateTarget::Folder { name: "Sub".into() })
        );
        assert_eq!(
            parse_missing_create_target("Sub/SUMMARY.md#details"),
            Some(MissingCreateTarget::FolderWithIndex {
                folder_name: "Sub".into(),
                index_name: "SUMMARY.md".into()
            })
        );
    }

    #[test]
    fn resolve_folder_index_target_preserves_explicit_filename_and_fragment() {
        let sub = std::env::temp_dir().join(format!("marklore-folder-index-target-{}", std::process::id()));
        let _ = fs::remove_dir_all(&sub);
        fs::create_dir_all(&sub).unwrap();
        let zh = sub.join("_目录.md");
        let en = sub.join("SUMMARY.md");
        fs::write(&zh, "").unwrap();
        fs::write(&en, "").unwrap();
        let (path, anchor) = resolve_folder_index_target(&sub, "Sub/SUMMARY.md#details");
        assert_eq!(path.as_ref(), Some(&en));
        assert_eq!(anchor.as_deref(), Some("details"));
        fs::remove_file(&en).unwrap();

        // Explicit SUMMARY.md missing when only _目录.md exists -> must return None (no fallback).
        let (missing, anchor_missing) = resolve_folder_index_target(&sub, "Sub/SUMMARY.md#details");
        assert_eq!(missing, None);
        assert_eq!(anchor_missing.as_deref(), Some("details"));
        assert_eq!(explicit_folder_index_name("Sub/SUMMARY.md#details").as_deref(), Some("SUMMARY.md"));
        assert_eq!(explicit_folder_index_name("Sub/#intro"), None);

        let (fallback, anchor2) = resolve_folder_index_target(&sub, "Sub/#intro");
        assert_eq!(fallback, Some(zh));
        assert_eq!(anchor2.as_deref(), Some("intro"));
        let _ = fs::remove_dir_all(&sub);
    }

    #[test]
    fn resolve_clicked_row_remaps_when_inserted_prose_shares_row_prefix() {
        let before = "# Index\n\nIntro\n\n- [A](A.md)\n";
        let from = 9usize; // "Intro"
        let to = 14usize;
        let insert = "- plain list item".to_string();
        let after = format!("{}{}{}", &before[..from], insert, &before[to..]);
        let before_scan = index_list::scan_index(before);
        let a_entry = &before_scan.entries[0];
        let a_start = before_scan.lines[a_entry.line].start;

        let mut ix = IndexViewState::new();
        ix.scan = Arc::new(index_list::scan_index(&after));
        ix.last_edit_delta = Some((
            1,
            2,
            index_list::TextChange { from, to, insert },
        ));
        ix.slots.push(IndexSlot::Entry(Box::new(EntryRowData {
            ix_id: "own:4".into(),
            level: 1,
            line: Some(ix.scan.entries[0].line),
            line_start: Some(ix.scan.lines[ix.scan.entries[0].line].start),
            entry_index: Some(0),
            href: "A.md".into(),
            title: "A".into(),
            folder_name: None,
            written: "A.md".into(),
            rest: String::new(),
            excerpt_key: None,
            is_folder: false,
            missing: false,
            ambiguous: false,
            unreadable: false,
            can_create_missing: false,
            can_unify: false,
            expandable: false,
            closed: false,
            default_closed: false,
            fold_key: String::new(),
            total_count: 0,
            own_folder: true,
            child_path: None,
            child_name: None,
            owner_folder: PathBuf::from("/kb"),
            first_top_in_run: true,
            ancestor_rails: Vec::new(),
            block_ix: None,
            run_idx: Some(0),
            run_entry_ord: None,
        })));

        let mut target = ClickedRowTarget {
            ix_id: "own:4".into(),
            entry_index: 0,
            line: a_entry.line,
            line_start: Some(a_start),
            href: "A.md".into(),
            doc_rev: 1,
        };
        let resolved = resolve_clicked_row_after_edit(&ix, &mut target, 2, Some(before), true);
        assert!(resolved.is_some(), "expected row A.md to remap cleanly despite shared '- ' prefix");
        assert_eq!(resolved.unwrap().href, "A.md");
    }

    #[test]
    fn pending_rename_eligibility_checks_rev_text_and_move_id() {
        let pending = PendingIndexRename {
            move_id: 5,
            doc_rev: 10,
            text: "- [Renamed](Renamed.md)\n".into(),
            line: 0,
        };
        assert!(is_pending_rename_eligible(
            &pending,
            10,
            "- [Renamed](Renamed.md)\n",
            Some(5),
        ));
        assert!(!is_pending_rename_eligible(
            &pending,
            11,
            "- [Renamed](Renamed.md)\n",
            Some(5),
        ));
        assert!(!is_pending_rename_eligible(
            &pending,
            10,
            "- [Edited](Renamed.md)\n",
            Some(5),
        ));
        assert!(!is_pending_rename_eligible(
            &pending,
            10,
            "- [Renamed](Renamed.md)\n",
            None,
        ));
        assert!(!is_pending_rename_eligible(
            &pending,
            10,
            "- [Renamed](Renamed.md)\n",
            Some(6),
        ));
    }

    #[test]
    fn case_recovery_toast_formats_restored_and_stranded_items() {
        assert_eq!(format_case_recovery_toast(&treeops::CaseRecoveryReport::default()), None);
        let report = treeops::CaseRecoveryReport {
            restored: vec![(PathBuf::from("/kb/.marklore-case-1-0"), PathBuf::from("/kb/A.md"))],
            stranded: vec![(PathBuf::from("/kb/.marklore-case-2-0"), Some("B.md".into()))],
        };
        let msg = format_case_recovery_toast(&report).unwrap();
        assert!(msg.contains("A.md"), "missing restored name: {msg}");
        assert!(msg.contains(".marklore-case-2-0") && msg.contains("B.md"), "missing stranded info: {msg}");
    }

    #[test]
    fn explicit_index_ignores_external_urls_and_resolves_relative_to_owner_folder() {
        assert_eq!(explicit_folder_index_name("https://example.com/SUMMARY.md"), None);
        assert_eq!(explicit_folder_index_name("http://example.com/a/_目录.md#h"), None);
        assert_eq!(explicit_folder_index_name("A/B/SUMMARY.md").as_deref(), Some("SUMMARY.md"));

        let base = std::env::temp_dir().join(format!("marklore-ix-explicit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let parent = root.join("Parent");
        let ab = parent.join("A").join("B");
        let sub = parent.join("Sub");
        fs::create_dir_all(&ab).unwrap();
        fs::create_dir_all(&sub).unwrap();
        fs::write(root.join("_目录.md"), "# Root\n").unwrap();
        fs::write(ab.join("_目录.md"), "# AB fallback\n").unwrap();
        fs::write(sub.join("_目录.md"), "# Sub fallback\n").unwrap();

        let (idx_ab, ab_target) = resolve_explicit_index_file(
            None,
            Some(&parent),
            &root.join("_目录.md"),
            "A/B/SUMMARY.md",
        )
        .unwrap();
        assert_eq!(idx_ab, "SUMMARY.md");
        assert_eq!(ab_target.as_ref(), Some(&ab.join("SUMMARY.md")));
        assert!(!ab_target.as_ref().unwrap().exists(), "must not fall back to A/B/_目录.md");

        fs::write(ab.join("SUMMARY.md"), "# Exact AB\n").unwrap();
        assert!(ab_target.as_ref().unwrap().is_file());

        let (idx_sub, sub_target) = resolve_explicit_index_file(
            Some(&sub),
            Some(&parent),
            &root.join("_目录.md"),
            "Sub/SUMMARY.md",
        )
        .unwrap();
        assert_eq!(idx_sub, "SUMMARY.md");
        assert_eq!(sub_target.as_ref(), Some(&sub.join("SUMMARY.md")));
        assert!(!sub_target.as_ref().unwrap().exists(), "must not fall back to Sub/_目录.md");

        assert_ne!(
            status_check_key(&root, "Sub/SUMMARY.md"),
            status_check_key(&parent, "Sub/SUMMARY.md")
        );

        let child_dir = parent.join("Child");
        let other_dir = parent.join("Other");
        fs::create_dir_all(&child_dir).unwrap();
        fs::create_dir_all(&other_dir).unwrap();
        fs::write(child_dir.join("_目录.md"), "- [Other](../Other/SUMMARY.md)\n").unwrap();
        fs::write(other_dir.join("_目录.md"), "# Other fallback\n").unwrap();

        let (idx_sib, sib_target) = resolve_explicit_index_file(
            None,
            Some(&child_dir),
            &child_dir.join("_目录.md"),
            "../Other/SUMMARY.md",
        )
        .unwrap();
        assert_eq!(idx_sib, "SUMMARY.md");
        assert_eq!(sib_target.as_ref(), Some(&other_dir.join("SUMMARY.md")));

        let scan_sib = index_list::scan_index(&fs::read_to_string(child_dir.join("_目录.md")).unwrap());
        let mut info_sib = FolderInfo::new(child_dir.clone());
        seed_visible_status_checks_sync(Some(&base), &scan_sib, &mut info_sib);
        assert_eq!(
            info_sib.present(&status_check_key(&child_dir, "../Other/SUMMARY.md")),
            Some(false),
            "must check exact Other/SUMMARY.md, not Other/_目录.md"
        );

        fs::write(other_dir.join("SUMMARY.md"), "# Other Summary\n").unwrap();
        let mut info_sib2 = FolderInfo::new(child_dir.clone());
        seed_visible_status_checks_sync(Some(&base), &scan_sib, &mut info_sib2);
        assert_eq!(
            info_sib2.present(&status_check_key(&child_dir, "../Other/SUMMARY.md")),
            Some(true),
            "explicit sibling folder index link must resolve and report present"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn stale_row_action_cancels_after_uncommitted_source_insert() {
        let before = "# Index\n\n- [A](A.md)\n- [B](B.md)\n";
        let after = "# Index\n\n- [New](New.md)\n- [A](A.md)\n- [B](B.md)\n";
        let before_scan = index_list::scan_index(before);
        let b_entry = &before_scan.entries[1];
        let b_start = before_scan.lines[b_entry.line].start;

        let mut ix = IndexViewState::new();
        ix.doc_rev = 2;
        ix.scan = Arc::new(index_list::scan_index(after));
        for e in &ix.scan.entries {
            ix.slots.push(IndexSlot::Entry(Box::new(EntryRowData {
                ix_id: format!("own:{}", e.line),
                level: 1,
                line: Some(e.line),
                line_start: Some(ix.scan.lines[e.line].start),
                entry_index: Some(e.index),
                href: e.href.clone(),
                title: e.title.clone(),
                folder_name: None,
                written: e.href.clone(),
                rest: String::new(),
                excerpt_key: None,
                is_folder: false,
                missing: false,
                ambiguous: false,
                unreadable: false,
                can_create_missing: false,
                can_unify: false,
                expandable: false,
                closed: false,
                default_closed: false,
                fold_key: String::new(),
                total_count: 0,
                own_folder: true,
                child_path: None,
                child_name: None,
                owner_folder: PathBuf::from("/kb"),
                first_top_in_run: e.index == 0,
                ancestor_rails: Vec::new(),
                block_ix: None,
                run_idx: Some(0),
                run_entry_ord: None,
            })));
        }

        // Source-pane edit committed without `last_edit_delta` or inline-edit commit:
        // stale click target for B (old entry_index=1, old line=3, doc_rev=1) must be cancelled.
        let mut stale_b = ClickedRowTarget {
            ix_id: format!("own:{}", b_entry.line),
            entry_index: b_entry.index,
            line: b_entry.line,
            line_start: Some(b_start),
            href: "B.md".into(),
            doc_rev: 1,
        };
        assert!(
            resolve_clicked_row_after_edit(&ix, &mut stale_b, 2, None, false).is_none(),
            "stale click from rev 1 must be cancelled instead of hitting A or New"
        );

        // Fresh click from rev 2 resolves B cleanly, while mismatched href at same rev is rejected.
        let b_cur = &ix.scan.entries[2];
        let mut fresh_b = ClickedRowTarget {
            ix_id: format!("own:{}", b_cur.line),
            entry_index: b_cur.index,
            line: b_cur.line,
            line_start: Some(ix.scan.lines[b_cur.line].start),
            href: "B.md".into(),
            doc_rev: 2,
        };
        let resolved = resolve_clicked_row_after_edit(&ix, &mut fresh_b, 2, None, false);
        assert_eq!(resolved.map(|r| r.href), Some("B.md".into()));

        let mut wrong_href = ClickedRowTarget {
            ix_id: format!("own:{}", b_cur.line),
            entry_index: b_cur.index,
            line: b_cur.line,
            line_start: Some(ix.scan.lines[b_cur.line].start),
            href: "Other.md".into(),
            doc_rev: 2,
        };
        assert!(resolve_clicked_row_after_edit(&ix, &mut wrong_href, 2, None, false).is_none());
    }

    #[test]
    fn list_folder_sync_skips_unlisted_meta_when_filtered_and_seeds_status_checks() {
        let dir = std::env::temp_dir().join(format!("marklore-ix-cold-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Sub")).unwrap();
        fs::write(dir.join("_目录.md"), "- [Sub](Sub/SUMMARY.md)\n- [A](A.md)\n").unwrap();
        fs::write(dir.join("Sub").join("SUMMARY.md"), "# Sub\n").unwrap();
        fs::write(dir.join("A.md"), "# A\n\nFirst line.\n").unwrap();
        fs::write(dir.join("Unlisted.md"), "# Unlisted Title\n\nUnlisted body.\n").unwrap();

        let scan = index_list::scan_index(&fs::read_to_string(dir.join("_目录.md")).unwrap());
        let listed: HashSet<String> = scan
            .entries
            .iter()
            .filter_map(|e| e.name.as_ref().map(|n| n.to_lowercase()))
            .collect();
        let ex_targets = visible_own_excerpt_targets_cold(&scan, &HashSet::new(), &dir, Some(&dir));
        let res = list_folder_sync(Some(&dir), &dir, false, Some(&ex_targets), Some(&listed), None).unwrap();
        assert!(!res.all_meta_loaded);
        let a = res.items.iter().find(|c| c.name == "A.md").unwrap();
        assert_eq!(a.title.as_deref(), Some("A"));
        assert_eq!(a.excerpt.as_deref(), Some("First line."));
        let u = res.items.iter().find(|c| c.name == "Unlisted.md").unwrap();
        assert_eq!(u.title, None);

        let mut info = FolderInfo::new(dir.clone());
        seed_visible_status_checks_sync(Some(&dir), &scan, &mut info);
        assert_eq!(
            info.present(&status_check_key(&dir, "Sub/SUMMARY.md")),
            Some(true)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_cache_generation_update_invalidates_only_older_seeded_snapshots() {
        let dir = PathBuf::from("/kb/ch");
        let mut ix = IndexViewState::new();
        let mut info = FolderInfo::new(dir.clone());
        info.status = LoadStatus::Ready;
        info.seeded_tree_gen = Some(7);
        info.excerpts.insert("own:a.md".into(), "old".into());
        ix.folder = Some(info);

        assert!(!ix.invalidate_if_tree_cache_stale(&dir, Some(7)));
        assert!(!ix.folder.as_ref().unwrap().stale);

        assert!(ix.invalidate_if_tree_cache_stale(&dir, Some(8)));
        let f = ix.folder.as_ref().unwrap();
        assert!(f.stale);
        assert!(f.excerpts.is_empty());

        // Direct disk loads (`seeded_tree_gen == None`) ignore cache-gen updates.
        ix.folder.as_mut().unwrap().stale = false;
        ix.folder.as_mut().unwrap().seeded_tree_gen = None;
        assert!(!ix.invalidate_if_tree_cache_stale(&dir, Some(9)));
        assert!(!ix.folder.as_ref().unwrap().stale);
    }

    #[test]
    fn closed_folder_uses_cached_page_count_and_touch_modality_shows_repairs_without_hover_excerpt() {
        let dir_with_pages = FolderChild {
            name: "Sub".into(),
            path: PathBuf::from("/kb/Sub"),
            directory: true,
            title: None,
            heading: None,
            excerpt: None,
            page_count: Some(3),
        };
        let none = HashSet::new();
        assert_eq!(subfolder_count_and_empty(0, None, false, Some(&dir_with_pages), &none), (3, false));

        let empty_dir = FolderChild {
            page_count: Some(0),
            ..dir_with_pages
        };
        assert_eq!(subfolder_count_and_empty(0, None, false, Some(&empty_dir), &none), (0, false));
        assert_eq!(subfolder_count_and_empty(0, Some(0), false, Some(&empty_dir), &none), (0, true));
        assert_eq!(subfolder_count_and_empty(0, Some(0), true, Some(&empty_dir), &none), (0, false));
        let fresh_dir = FolderChild {
            page_count: Some(3),
            ..empty_dir
        };
        assert_eq!(subfolder_count_and_empty(0, Some(2), true, Some(&fresh_dir), &none), (3, false));

        // Subfolder cache uses case-insensitive path keys.
        let mut ix = IndexViewState::new();
        let upper = PathBuf::from("/kb/Sub");
        let lower_dir = PathBuf::from("/kb/sub");
        let mut sub_info = SubfolderInfo::new(upper.clone());
        sub_info.status = LoadStatus::Ready;
        ix.subfolders.insert(marklore_core::backlinks::path_key(&upper), sub_info);
        assert!(ix.subfolders.contains_key(&marklore_core::backlinks::path_key(&lower_dir)));
        assert_eq!(ix.subfolders.len(), 1);
        assert!(ix.apply_library_changes(
            &PathBuf::from("/kb/_目录.md"),
            &[LibraryChange::Folders(vec![lower_dir.clone()])],
        ));
        assert!(ix.subfolders[&marklore_core::backlinks::path_key(&upper)].stale);

        assert_eq!(row_modality_flags(true, false, false), (true, false));
        assert_eq!(row_modality_flags(false, false, false), (false, true));
        assert_eq!(row_modality_flags(false, true, false), (true, true));
    }

    #[test]
    fn self_link_excerpt_resolves_without_external_reader() {
        let self_path = PathBuf::from("/kb/sub/_目录.md");
        let self_text = "# Overview\n\nSelf excerpt body.\n";
        let mut info = FolderInfo::new(PathBuf::from("/kb/sub"));
        info.status = LoadStatus::Ready;
        let mut queue = VecDeque::new();
        let reqs = vec![ExcerptRequest {
            excerpt_key: "own:_目录.md".into(),
            path: self_path.clone(),
            title: "Overview".into(),
        }];
        let updated = enqueue_excerpt_requests(&mut info, &mut queue, reqs, |p| {
            assert!(
                marklore_core::backlinks::same_path(p, &self_path),
                "expected self path match"
            );
            Some(self_text.to_string())
        });
        assert!(updated);
        assert!(queue.is_empty());
        assert_eq!(
            info.excerpts.get("own:_目录.md").map(String::as_str),
            Some("Self excerpt body.")
        );
    }

    #[test]
    fn background_prep_is_read_only_rejects_links_and_checks_presentation_revision() {
        let base = std::env::temp_dir().join(format!("marklore-ix-prep-{}", std::process::id()));
        let lib = base.join("lib");
        let outside = base.join("outside");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(lib.join("Sub")).unwrap();
        fs::create_dir_all(&outside).unwrap();

        fs::write(lib.join("_目录.md"), "- [Sub](Sub/)\n- [A](A.md)\n").unwrap();
        fs::write(lib.join("A.md"), "# Page A\n\nAlpha body.\n").unwrap();
        fs::write(lib.join("Sub").join("S1.md"), "# Sub 1\n\nSub body.\n").unwrap();

        // Case-rename temp + journal inside library must stay untouched by read-only listing.
        let tmp_payload = lib.join(".marklore-case-999999-1");
        let tmp_meta = lib.join(".marklore-case-999999-1.meta");
        fs::write(&tmp_payload, "# Unrecovered\n").unwrap();
        fs::write(&tmp_meta, "marklore-case-rename 1\nRecovered.md\nrecovered.md\n").unwrap();

        let outside_note = outside.join("Secret.md");
        fs::write(&outside_note, "# Secret\n").unwrap();

        let scan_root = Arc::new(index_list::scan_index(&fs::read_to_string(lib.join("_目录.md")).unwrap()));
        let snap = prepare_index_snapshot_bg(PreparedIndexInput {
            library_root: Some(lib.clone()),
            watch_roots: vec![lib.clone()],
            folder_path: lib.clone(),
            is_generated: false,
            scan_root,
            folded: HashSet::from(["+ix:sub".to_string()]),
            cached_root: None,
            cached_subfolders: HashMap::new(),
            open_note_prefixes: HashMap::new(),
            open_index_texts: HashMap::new(),
        });
        assert_eq!(snap.info.status, LoadStatus::Ready);
        assert!(tmp_payload.exists(), "read-only prep must not run case-rename recovery");
        assert!(tmp_meta.exists(), "read-only prep must not delete case-rename journal");
        assert!(!lib.join("Recovered.md").exists());
        assert_eq!(
            snap.info.excerpts.get("own:a.md").map(String::as_str),
            Some("Alpha body.")
        );
        assert!(snap.subfolders.contains_key(&marklore_core::backlinks::path_key(&lib.join("Sub"))));

        // Outside paths must be rejected by resolve_library_path.
        assert!(resolve_library_path(Some(&lib), &outside_note).is_none());
        assert!(resolve_library_path(Some(&lib), &lib.join("A.md")).is_some());

        // Symlinked folder inside library must be rejected.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, lib.join("Linked")).unwrap();
            assert!(resolve_child_in_library(Some(&lib), &lib, "Linked").is_none());
            assert!(marklore_core::library::folder_page_count(&lib.join("Linked")).is_none());
        }

        // Presentation revision guard checks prep_gen, doc_rev, fold_rev, and folder_path.
        assert!(should_present_prepared_snapshot(
            3, 3, 10, 10, (5, false), (5, false), &lib, &lib
        ));
        assert!(!should_present_prepared_snapshot(
            4, 3, 10, 10, (5, false), (5, false), &lib, &lib
        ));
        assert!(!should_present_prepared_snapshot(
            3, 3, 11, 10, (5, false), (5, false), &lib, &lib
        ));
        assert!(!should_present_prepared_snapshot(
            3, 3, 10, 10, (6, false), (5, false), &lib, &lib
        ));
        assert!(!should_present_prepared_snapshot(
            3, 3, 10, 10, (5, false), (5, false), &outside, &lib
        ));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn subfolder_cache_gen_child_index_invalidation_and_unindexed_cached_excerpts() {
        let base = std::env::temp_dir().join(format!("marklore-ix-cache345-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let sub_dir = base.join("Sub");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(base.join("_目录.md"), "- [Sub](Sub/)\n").unwrap();
        fs::write(sub_dir.join("A.md"), "# Note A\n\nSubfolder A excerpt.\n").unwrap();
        fs::write(sub_dir.join("B.md"), "# Note B\n\nSubfolder B excerpt.\n").unwrap();

        // F5: cached subfolder without its own index must preload Below excerpts during preparation.
        let scan_root = Arc::new(index_list::scan_index("- [Sub](Sub/)\n"));
        let cached_sub_children = vec![
            FolderChild {
                name: "A.md".into(),
                path: sub_dir.join("A.md"),
                directory: false,
                title: Some("Note A".into()),
                heading: Some("Note A".into()),
                excerpt: None,
                page_count: None,
            },
            FolderChild {
                name: "B.md".into(),
                path: sub_dir.join("B.md"),
                directory: false,
                title: Some("Note B".into()),
                heading: Some("Note B".into()),
                excerpt: None,
                page_count: None,
            },
        ];
        let mut cached_subs = HashMap::new();
        cached_subs.insert(path_lower(&sub_dir), (cached_sub_children, 42, true));
        let snap = prepare_index_snapshot_bg(PreparedIndexInput {
            library_root: Some(base.clone()),
            watch_roots: vec![base.clone()],
            folder_path: base.clone(),
            is_generated: false,
            scan_root,
            folded: HashSet::from(["+ix:sub".to_string()]),
            cached_root: Some((
                vec![FolderChild {
                    name: "Sub".into(),
                    path: sub_dir.clone(),
                    directory: true,
                    title: None,
                    heading: None,
                    excerpt: None,
                    page_count: Some(2),
                }],
                10,
                false,
            )),
            cached_subfolders: cached_subs,
            open_note_prefixes: HashMap::new(),
            open_index_texts: HashMap::new(),
        });
        let sub_key = marklore_core::backlinks::path_key(&sub_dir);
        let sub_prepped = snap.subfolders.get(&sub_key).unwrap();
        assert_eq!(sub_prepped.seeded_tree_gen, Some(42));
        assert!(sub_prepped.stale, "refreshing flag must mark seeded subfolder stale");
        assert_eq!(
            snap.info.excerpts.get(&path_lower(&sub_dir.join("A.md"))).map(String::as_str),
            Some("Subfolder A excerpt.")
        );
        assert_eq!(
            snap.info.excerpts.get(&path_lower(&sub_dir.join("B.md"))).map(String::as_str),
            Some("Subfolder B excerpt.")
        );

        // F3 & F4: generation mismatch invalidates prepared subfolder, and child index change clears parent page_count.
        let mut ix = IndexViewState::new();
        ix.folder = Some(snap.info);
        ix.subfolders = snap.subfolders;
        ix.subfolders.get_mut(&sub_key).unwrap().stale = false;
        assert!(!ix.invalidate_if_tree_cache_stale(&sub_dir, Some(42)));
        assert!(!ix.subfolders.get(&sub_key).unwrap().stale);
        assert!(ix.invalidate_if_tree_cache_stale(&sub_dir, Some(43)));
        assert!(ix.subfolders.get(&sub_key).unwrap().stale);
        assert!(ix.folder.as_ref().unwrap().children[0].page_count.is_none());

        ix.folder.as_mut().unwrap().stale = false;
        ix.folder.as_mut().unwrap().children[0].page_count = Some(0);
        ix.subfolders.get_mut(&sub_key).unwrap().stale = false;
        assert!(ix.apply_library_changes(
            &base.join("_目录.md"),
            &[LibraryChange::Notes(vec![sub_dir.join("SUMMARY.md")])]
        ));
        assert!(ix.folder.as_ref().unwrap().stale);
        assert!(ix.folder.as_ref().unwrap().children[0].page_count.is_none());
        assert!(ix.subfolders.get(&sub_key).unwrap().stale);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn strip_library_prefix_compares_components_for_multibyte_siblings_and_chinese_tree() {
        let base = std::env::temp_dir().join(format!("marklore-ix-cjk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root_a = base.join("A");
        let sibling_cjk = base.join("中文");
        let sub_cjk = sibling_cjk.join("子目录");
        fs::create_dir_all(&root_a).unwrap();
        fs::create_dir_all(&sub_cjk).unwrap();

        fs::write(root_a.join("SUMMARY.md"), "- [Other](../中文/Other.md)\n").unwrap();
        fs::write(sibling_cjk.join("Other.md"), "# Other\n\nSibling note.\n").unwrap();
        fs::write(
            sibling_cjk.join("_目录.md"),
            "- [子目录](子目录/)\n- [中文笔记](中文笔记.md)\n",
        )
        .unwrap();
        fs::write(sibling_cjk.join("中文笔记.md"), "# 中文笔记\n\n正文摘要。\n").unwrap();
        fs::write(sub_cjk.join("深层笔记.md"), "# 深层笔记\n\n子目录正文。\n").unwrap();

        // Previously panicked when byte offset after `A` fell inside UTF-8 `中`.
        assert_eq!(
            strip_library_prefix(&root_a, &sibling_cjk.join("Other.md")),
            None
        );
        assert_eq!(
            strip_library_prefix(&base.join("中"), &sibling_cjk.join("Other.md")),
            None
        );
        assert_eq!(
            strip_library_prefix(&sibling_cjk, &sub_cjk.join("深层笔记.md")),
            Some(PathBuf::from("子目录").join("深层笔记.md"))
        );
        assert_eq!(
            strip_library_prefix(&sibling_cjk, &sibling_cjk),
            Some(PathBuf::new())
        );

        let resolved = resolve_relative_local_path(&root_a, "../中文/Other.md").unwrap();
        assert_eq!(resolve_library_path(Some(&root_a), &resolved), None);

        let scan_a = index_list::scan_index(&fs::read_to_string(root_a.join("SUMMARY.md")).unwrap());
        let mut info_a = FolderInfo::new(root_a.clone());
        seed_visible_status_checks_sync(Some(&root_a), &scan_a, &mut info_a);
        let key = status_check_key(&root_a, "../中文/Other.md");
        assert_eq!(info_a.present(&key), Some(false));

        // Chinese library open + subfolder prep succeeds.
        let scan_cjk =
            Arc::new(index_list::scan_index(&fs::read_to_string(sibling_cjk.join("_目录.md")).unwrap()));
        let snap = prepare_index_snapshot_bg(PreparedIndexInput {
            library_root: Some(sibling_cjk.clone()),
            watch_roots: vec![sibling_cjk.clone()],
            folder_path: sibling_cjk.clone(),
            is_generated: false,
            scan_root: scan_cjk,
            folded: HashSet::from(["+ix:子目录".to_string()]),
            cached_root: None,
            cached_subfolders: HashMap::new(),
            open_note_prefixes: HashMap::new(),
            open_index_texts: HashMap::new(),
        });
        assert_eq!(snap.info.status, LoadStatus::Ready);
        assert_eq!(
            snap.info.excerpts.get("own:中文笔记.md").map(String::as_str),
            Some("正文摘要。")
        );
        assert!(snap.subfolders.contains_key(&marklore_core::backlinks::path_key(&sub_cjk)));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn clear_rejected_cold_prep_clears_only_matching_unpresented_loading() {
        let mut ix = IndexViewState::new();
        ix.prep_gen = 5;
        let mut loading = FolderInfo::new(PathBuf::from("/kb"));
        loading.status = LoadStatus::Loading;
        loading.has_presented = false;
        ix.folder = Some(loading);

        // Mismatched prep_gen must not clear newer loading state.
        assert!(!ix.clear_rejected_cold_prep(4));
        assert!(ix.folder.is_some());

        // Matching prep_gen clears unpresented loading state so sync_index_view prepares again.
        let prev_rev = ix.slots_rev;
        assert!(ix.clear_rejected_cold_prep(5));
        assert!(ix.folder.is_none());
        assert_ne!(ix.slots_rev, prev_rev);

        // Already-presented folder is preserved.
        let mut presented = FolderInfo::new(PathBuf::from("/kb"));
        presented.status = LoadStatus::Loading;
        presented.has_presented = true;
        ix.folder = Some(presented);
        assert!(!ix.clear_rejected_cold_prep(5));
        assert!(ix.folder.is_some());
    }

    #[test]
    fn descendant_listing_change_during_cold_prep_marks_the_pending_snapshot_stale() {
        let mut ix = IndexViewState::new();
        let mut loading = FolderInfo::new(PathBuf::from("/kb"));
        loading.status = LoadStatus::Loading;
        loading.has_presented = false;
        ix.folder = Some(loading);
        // The placeholder lists no children yet, so no child row can carry the change.
        ix.apply_library_changes(
            Path::new("/kb/_目录.md"),
            &[LibraryChange::Folders(vec![PathBuf::from("/kb/Sub")])],
        );
        assert!(ix.folder.as_ref().unwrap().stale);
    }

    /// The names of `marklore-core`'s table of notes, as the index page's listing takes them.
    #[test]
    fn note_names() {
        let table = include_str!("../../../marklore-core/tests/fixtures/rules/note-names.tsv");
        let base = std::env::temp_dir().join(format!("mlix_names_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let mut notes = Vec::new();
        for row in table.lines().skip(1) {
            let row: Vec<&str> = row.split('\t').collect();
            fs::write(base.join(row[0]), "x\n").unwrap();
            if row[1] == "yes" {
                notes.push(row[0].to_string());
            }
        }
        let listed = list_folder_sync(Some(&base), &base, false, None, None, None).unwrap();
        let mut listed: Vec<String> = listed.items.into_iter().map(|c| c.name).collect();
        listed.sort();
        notes.sort();
        assert_eq!(listed, notes);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cold_listing_accepts_existing_long_and_spaced_filenames_without_write_rules() {
        let base = std::env::temp_dir().join(format!("mlix3_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let long_name = format!("{}.md", "a".repeat(207));
        let spaced_name = " spaced.md";
        assert!(treeops::validate_single_child_name(&long_name).is_err());
        assert!(treeops::validate_single_child_name(spaced_name).is_err());

        fs::write(base.join(&long_name), "# Long Title\n\nLong file body.\n").unwrap();
        fs::write(base.join(spaced_name), "# Spaced Title\n\nSpaced body.\n").unwrap();
        let idx = format!("- [Long]({long_name})\n- [Spaced](%20spaced.md)\n");
        fs::write(base.join("_目录.md"), &idx).unwrap();

        let listed = list_folder_sync(Some(&base), &base, false, None, None, None).unwrap();
        assert!(listed.items.iter().any(|c| c.name == long_name));
        assert!(listed.items.iter().any(|c| c.name == spaced_name));

        let scan = Arc::new(index_list::scan_index(&idx));
        let snap = prepare_index_snapshot_bg(PreparedIndexInput {
            library_root: Some(base.clone()),
            watch_roots: vec![base.clone()],
            folder_path: base.clone(),
            is_generated: false,
            scan_root: scan,
            folded: HashSet::new(),
            cached_root: None,
            cached_subfolders: HashMap::new(),
            open_note_prefixes: HashMap::new(),
            open_index_texts: HashMap::new(),
        });
        assert_eq!(snap.info.status, LoadStatus::Ready);
        assert_eq!(
            snap.info.excerpts.get(&format!("own:{}", long_name.to_lowercase())).map(String::as_str),
            Some("Long file body.")
        );
        assert_eq!(
            snap.info.excerpts.get("own: spaced.md").map(String::as_str),
            Some("Spaced body.")
        );

        assert!(resolve_child_in_library(Some(&base), &base, "..").is_none());
        assert!(resolve_child_in_library(Some(&base), &base, ".").is_none());
        assert!(resolve_child_in_library(Some(&base), &base, "Sub/A.md").is_none());
        assert!(resolve_child_in_library(Some(&base), &base, "").is_none());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn prep_open_tab_scope_filters_unrelated_and_folded_notes() {
        let root = PathBuf::from("/kb");
        let scan = index_list::scan_index(
            "- [A](A.md)\n- [OpenSub](OpenSub/)\n- [ClosedSub](ClosedSub/)\n",
        );
        let mut folded = HashSet::new();
        folded.insert("+ix:opensub".into());
        folded.insert("ix:closedsub".into());
        folded.insert("+ix:opensub/unfolded".into());
        let scope = PrepOpenTabScope::from_scan(&scan, &folded, None, &HashSet::new());

        assert_eq!(scope.classify(&root, &root.join("A.md"), &folded), (true, false));
        assert_eq!(scope.classify(&root, &root.join("Unlisted.md"), &folded), (false, false));
        assert_eq!(scope.classify(&root, &root.join("_目录.md"), &folded), (false, false));

        // Open subfolder reads index text (and its child note prefixes), while folded/unrelated skips both.
        assert_eq!(
            scope.classify(&root, &root.join("OpenSub").join("SUMMARY.md"), &folded),
            (false, true)
        );
        assert_eq!(
            scope.classify(&root, &root.join("OpenSub").join("Child.md"), &folded),
            (true, false)
        );
        assert_eq!(
            scope.classify(&root, &root.join("ClosedSub").join("_目录.md"), &folded),
            (false, false)
        );
        assert_eq!(
            scope.classify(&root, &root.join("Unrelated").join("Deep").join("_目录.md"), &folded),
            (false, false)
        );
        // Nested subfolder inside OpenSub defaults closed unless explicitly unfolded.
        assert_eq!(
            scope.classify(&root, &root.join("OpenSub").join("Nested").join("_目录.md"), &folded),
            (false, false)
        );
        assert_eq!(
            scope.classify(&root, &root.join("OpenSub").join("Unfolded").join("_目录.md"), &folded),
            (false, true)
        );

        let sub = root.join("OpenSub");
        assert!(is_direct_index_child(&sub, &sub.join("_目录.md")));
        assert!(is_direct_index_child(&sub, &sub.join("SUMMARY.md")));
        assert!(!is_direct_index_child(&sub, &sub.join("Child.md")));
        assert!(!is_direct_index_child(&sub, &sub.join("Nested").join("_目录.md")));
    }

    #[test]
    fn uncached_dot_folder_uses_open_descendant_index_tab_while_respecting_fold() {
        let root = PathBuf::from("/kb");
        let scan = index_list::scan_index(
            "- [Archive](Archive.v2)\n- [Spec](Spec.pdf)\n",
        );
        let tab_root_idx = root.join("SUMMARY.md");
        let tab_archive_idx = root.join("Archive.v2").join("SUMMARY.md");
        let tab_archive_deep_idx = root.join("Archive.v2").join("Sub").join("SUMMARY.md");
        let tab_archive_note = root.join("Archive.v2").join("B.md");
        let tab_other = root.join("Spec.pdf");

        let open_dirs = open_descendant_index_dirs(
            &root,
            [tab_root_idx.as_path(), tab_archive_idx.as_path(), tab_other.as_path()],
        );
        assert_eq!(open_dirs, HashSet::from(["archive.v2".to_string()]));
        assert_eq!(
            open_descendant_index_dirs(&root, [tab_archive_deep_idx.as_path()]),
            HashSet::from(["archive.v2".to_string()])
        );

        let open_folded = HashSet::from(["+ix:archive.v2".to_string()]);
        let scope = PrepOpenTabScope::from_scan(&scan, &open_folded, None, &open_dirs);
        assert_eq!(scope.classify(&root, &tab_archive_idx, &open_folded), (false, true));
        assert_eq!(scope.classify(&root, &tab_archive_note, &open_folded), (true, false));

        // Default-closed or explicitly folded dot-named folder skips live child index capture.
        let folded = HashSet::new();
        let scope_folded = PrepOpenTabScope::from_scan(&scan, &folded, None, &open_dirs);
        assert_eq!(scope_folded.classify(&root, &tab_archive_idx, &folded), (false, false));
        assert_eq!(scope_folded.classify(&root, &tab_archive_note, &folded), (false, false));

        // Attachment-like link without an open descendant index tab is still excluded.
        let spec_idx = root.join("Spec.pdf").join("SUMMARY.md");
        assert_eq!(scope.classify(&root, &spec_idx, &open_folded), (false, false));
    }

    #[test]
    fn cold_loading_placeholder_preserves_frontmatter_heading_and_prose_slots() {
        let md = "---\ntitle: 测试目录\n---\n\n# 项目总览\n\n导言段落。\n\n- [A](A.md)\n- [B](B.md)\n\n尾注段落。\n\n- [C](C.md)\n";
        let doc = Document::open_index(md);
        assert_eq!(doc.blocks.len(), 6);
        assert!(matches!(doc.blocks[0].block, Block::Raw { kind: RawKind::FrontMatter, .. }));
        assert!(matches!(doc.blocks[1].block, Block::Heading { .. }));
        assert!(matches!(doc.blocks[2].block, Block::Paragraph(_)));
        assert!(matches!(doc.blocks[3].block, Block::Raw { kind: RawKind::IndexRun, .. }));
        assert!(matches!(doc.blocks[4].block, Block::Paragraph(_)));
        assert!(matches!(doc.blocks[5].block, Block::Raw { kind: RawKind::IndexRun, .. }));

        // Zero-run prose-only index note also parses all prose blocks cleanly.
        let prose_only = "# Empty Index\n\nIntro only.\n";
        let doc0 = Document::open_index(prose_only);
        assert_eq!(doc0.blocks.len(), 2);
        assert!(matches!(doc0.blocks[0].block, Block::Heading { .. }));
        assert!(matches!(doc0.blocks[1].block, Block::Paragraph(_)));
    }

    #[test]
    fn remap_scroll_top_preserves_prose_identity_when_placeholder_expands() {
        let prose = |block_ix: usize| IndexSlot::Prose {
            block_ix,
            space_above: 0.0,
        };
        let entry = || IndexSlot::NewPageRow {
            level: 1,
            ancestor_rails: Vec::new(),
            block_ix: None,
        };
        let old_slots = vec![prose(0), IndexSlot::Loading, prose(1)];
        let mut new_slots = vec![prose(0)];
        new_slots.extend((0..30).map(|_| entry()));
        new_slots.push(prose(1));

        // Scrolled to prose(1) below Loading: must move from slot 2 -> 31, keeping offset.
        let top_prose = ListOffset {
            item_ix: 2,
            offset_in_item: px(14.5),
        };
        assert_eq!(
            remap_scroll_top_after_placeholder(&old_slots, &new_slots, top_prose),
            ListOffset {
                item_ix: 31,
                offset_in_item: px(14.5),
            }
        );

        // Scrolled to prose(0) above Loading: stays at slot 0, keeping offset.
        let top_above = ListOffset {
            item_ix: 0,
            offset_in_item: px(12.0),
        };
        assert_eq!(
            remap_scroll_top_after_placeholder(&old_slots, &new_slots, top_above),
            top_above
        );

        // Top slot was Loading or missing block falls back cleanly to clamped index.
        let top_loading = ListOffset {
            item_ix: 1,
            offset_in_item: px(4.0),
        };
        assert_eq!(
            remap_scroll_top_after_placeholder(&old_slots, &new_slots, top_loading),
            top_loading
        );
        let removed_slots = vec![prose(0)];
        assert_eq!(
            remap_scroll_top_after_placeholder(&old_slots, &removed_slots, top_prose),
            ListOffset {
                item_ix: 0,
                offset_in_item: px(14.5),
            }
        );
    }

    #[test]
    fn index_rows_keep_tree_sizes_across_reading_sizes_and_widths() {
        use crate::indexrow::{RowKind, excerpt_size, row_look};
        use crate::settings::{self, Typeface};

        let p = crate::theme::palette();
        let slots = vec![
            IndexSlot::Loading,
            IndexSlot::Empty(""),
            IndexSlot::RunHeader {
                run_idx: 0,
                count: 2,
                expandable: true,
                any_open: false,
                show_add: false,
                block_ix: None,
            },
            IndexSlot::NewPageRow {
                level: 1,
                ancestor_rails: Vec::new(),
                block_ix: None,
            },
            IndexSlot::RunFooter {
                run_idx: 0,
                is_edit: true,
                block_ix: None,
            },
            IndexSlot::UnlistedHeader {
                count: 2,
                open: false,
            },
        ];
        // The body still scales. Interface slots keep the space their controls use.
        let mut s = settings::current();
        for nav in [10, 12, 14, 16] {
            s.ui_size = nav;
            let ui = crate::shell_style::ui_scale_for(nav);
            for (body_size, face) in [
                (9, Typeface::Serif),
                (14, Typeface::Balanced),
                (18, Typeface::Balanced),
                (27, Typeface::Balanced),
                (36, Typeface::Serif),
            ] {
                s.body_size = body_size;
                s.typeface = face;
                settings::set(s.clone());
                let layout = IndexLayout::read(body_size as f32);
                let folder = row_look(RowKind::Folder, false, layout.ui, p);
                let note = row_look(RowKind::Note, false, layout.ui, p);
                let tree = s.ui_size as f32;
                assert_eq!((folder.size, folder.line_height), (tree, ui.md.line_height));
                assert_eq!((note.size, note.line_height), (tree, ui.md.line_height));
                assert_eq!(excerpt_size(layout.nav_size), tree - 1.0);
                let heights = estimate_slot_heights(
                    &slots, None, layout.note_px, 1.7, layout.ui, layout.col_w, IndexExcerptMode::Hover, None,
                );
                let rh = ui.row_h;
                assert_eq!(
                    heights,
                    [ui.sm.line_height + 40.0, ui.md.line_height + 32.0, 49.0, rh, 21.0, rh + 8.0].map(px)
                );
            }
        }
    }

    #[test]
    fn generated_folder_prep_loads_children_excerpts_and_subfolders_without_writing_index() {
        let base = std::env::temp_dir().join(format!("marklore-ix-gen-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let plain = base.join("Plain");
        let sub = plain.join("Sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(plain.join("a.md"), "# Alpha\n\nAlpha excerpt.\n").unwrap();
        fs::write(sub.join("b.md"), "# Beta\n\nBeta excerpt.\n").unwrap();

        let snap = prepare_index_snapshot_bg(PreparedIndexInput {
            library_root: Some(base.clone()),
            watch_roots: vec![base.clone()],
            folder_path: plain.clone(),
            is_generated: true,
            scan_root: Arc::new(index_list::scan_index("")),
            folded: HashSet::from(["+ix:sub".to_string()]),
            cached_root: None,
            cached_subfolders: HashMap::new(),
            open_note_prefixes: HashMap::new(),
            open_index_texts: HashMap::new(),
        });
        assert_eq!(snap.info.status, LoadStatus::Ready);
        assert_eq!(
            snap.info.children.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            vec!["Sub", "a.md"]
        );
        assert_eq!(
            snap.info.excerpts.get(&path_lower(&plain.join("a.md"))).map(String::as_str),
            Some("Alpha excerpt.")
        );
        assert!(snap.subfolders.contains_key(&marklore_core::backlinks::path_key(&sub)));
        assert_eq!(
            snap.info.excerpts.get(&path_lower(&sub.join("b.md"))).map(String::as_str),
            Some("Beta excerpt.")
        );
        assert!(marklore_core::treeops::find_index_file(&plain).is_none());
        assert!(marklore_core::treeops::find_index_file(&sub).is_none());
        assert_eq!(
            normalize_legacy_generated_folds(&[
                "+folder:d:\\lib\\plain\\sub".into(),
                "folder:other".into(),
                "+ix:keep".into(),
            ]),
            vec!["+ix:sub", "ix:other", "+ix:keep"]
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn build_index_menu_entries_matches_electron() {
        use crate::ctxmenu::{CtxAction, MenuEntry};
        use crate::ctxprops::AnchorCtx;
        use marklore_core::ctxanchor::AnchorSpot;

        let summary = |items: Vec<MenuEntry>| -> Vec<(&'static str, bool)> {
            items
                .into_iter()
                .map(|e| match e {
                    MenuEntry::Item { label, disabled, .. } => (label, disabled),
                    MenuEntry::Separator => ("---", false),
                    MenuEntry::Submenu { label, disabled, .. } => (label, disabled),
                })
                .collect()
        };

        // No front matter, no anchor: both 添加属性 and 添加默认属性 enabled.
        assert_eq!(
            summary(build_index_menu_entries(None, false, true, false, false, false)),
            vec![("添加属性", false), ("添加默认属性", false)]
        );

        // Front matter already present, defaults still missing: only 添加默认属性 enabled.
        assert_eq!(
            summary(build_index_menu_entries(None, true, true, false, false, false)),
            vec![("添加默认属性", false)]
        );

        // Front matter already present, defaults already satisfied: 添加默认属性 disabled.
        assert_eq!(
            summary(build_index_menu_entries(None, true, false, false, false, false)),
            vec![("添加默认属性", true)]
        );

        // Heading anchor + no front matter: 复制指向这里的链接, ---, 添加属性, 添加默认属性.
        let anchor = AnchorCtx {
            spot: AnchorSpot {
                id: Some("section-a".into()),
                label: "Section A".into(),
                insert: None,
            },
            has_file: true,
        };
        let with_anchor = build_index_menu_entries(Some(&anchor), false, true, false, false, false);
        assert!(matches!(
            with_anchor.first(),
            Some(MenuEntry::Item { action: CtxAction::CopyAnchorLink, disabled: false, .. })
        ));
        assert_eq!(
            summary(with_anchor),
            vec![
                ("复制指向这里的链接", false),
                ("---", false),
                ("添加属性", false),
                ("添加默认属性", false),
            ]
        );

        // Generated folder page / diff: no property items.
        assert!(build_index_menu_entries(None, false, true, false, true, false).is_empty());
        assert!(build_index_menu_entries(None, false, true, true, false, false).is_empty());
    }

    fn test_entry_slot(id: &str, missing: bool, can_create: bool, line: usize) -> IndexSlot {
        IndexSlot::Entry(Box::new(EntryRowData {
            ix_id: id.into(),
            level: 1,
            line: Some(line),
            line_start: Some(0),
            entry_index: Some(0),
            href: format!("{id}.md"),
            title: id.into(),
            folder_name: None,
            written: format!("{id}.md"),
            rest: String::new(),
            excerpt_key: None,
            is_folder: false,
            missing,
            ambiguous: false,
            unreadable: false,
            can_create_missing: can_create,
            can_unify: false,
            expandable: false,
            closed: false,
            default_closed: false,
            fold_key: format!("ix:{id}"),
            total_count: 0,
            own_folder: true,
            child_path: None,
            child_name: None,
            owner_folder: PathBuf::from("/kb"),
            first_top_in_run: false,
            ancestor_rails: Vec::new(),
            block_ix: None,
            run_idx: Some(0),
            run_entry_ord: None,
        }))
    }

    #[test]
    fn keyboard_nav_visits_header_entries_and_unlisted() {
        let slots = vec![
            IndexSlot::Loading,
            IndexSlot::Prose {
                block_ix: 0,
                space_above: 0.0,
            },
            IndexSlot::Prose {
                block_ix: 1,
                space_above: 8.0,
            },
            IndexSlot::RunHeader {
                run_idx: 0,
                count: 2,
                expandable: true,
                any_open: false,
                show_add: true,
                block_ix: Some(2),
            },
            test_entry_slot("own:10", false, false, 10),
            test_entry_slot("own:11", true, true, 11),
            IndexSlot::RunFooter {
                run_idx: 0,
                is_edit: true,
                block_ix: Some(2),
            },
            IndexSlot::UnlistedHeader { count: 1, open: true },
            IndexSlot::UnlistedItem {
                child: FolderChild {
                    name: "Extra.md".into(),
                    path: PathBuf::from("/kb/Extra.md"),
                    directory: false,
                    title: Some("Extra Title".into()),
                    heading: Some("Extra Title".into()),
                    excerpt: None,
                    page_count: None,
                },
                display: "Extra Title".into(),
                can_unify: true,
            },
        ];

        let nav = navigable_slots(&slots, false);
        assert_eq!(
            nav,
            vec![
                (3, "header:0".to_string()),
                (4, "own:10".to_string()),
                (5, "own:11".to_string()),
                (7, "unlisted:header".to_string()),
                (8, "unlisted:Extra.md".to_string()),
            ]
        );
        assert_eq!(edge_nav_focus(&nav, false), Some((3, "header:0".to_string())));
        assert_eq!(edge_nav_focus(&nav, true), Some((8, "unlisted:Extra.md".to_string())));
        assert_eq!(step_nav_focus(&nav, None, 1), Some((3, "header:0".to_string())));
        assert_eq!(step_nav_focus(&nav, None, -1), Some((8, "unlisted:Extra.md".to_string())));
        assert_eq!(step_nav_focus(&nav, Some("own:10"), -1), Some((3, "header:0".to_string())));
        assert_eq!(step_nav_focus(&nav, Some("own:11"), 1), Some((7, "unlisted:header".to_string())));
        // The header's buttons are the run's new page / new folder actions, in Edit only.
        assert_eq!(
            row_actions_for_slot(&slots[3], true),
            vec![IxRowAction::NewPage, IxRowAction::NewFolder]
        );
        assert!(row_actions_for_slot(&slots[3], false).is_empty());
        // The footer is a plain hairline in both modes: never a focus target, no actions.
        for is_edit in [false, true] {
            let footer = IndexSlot::RunFooter {
                run_idx: 0,
                is_edit,
                block_ix: Some(2),
            };
            assert_eq!(slot_focus_id(&footer, false), None);
            assert!(row_actions_for_slot(&footer, true).is_empty());
        }
        // A Read-mode header (no buttons) is not a focus target.
        assert_eq!(
            slot_focus_id(
                &IndexSlot::RunHeader {
                    run_idx: 0,
                    count: 0,
                    expandable: false,
                    any_open: false,
                    show_add: false,
                    block_ix: None,
                },
                false
            ),
            None
        );
    }

    #[test]
    fn d1_index_runs_sig_and_search_cover_prose_and_entries() {
        let md = "---\ntitle: Hub\n---\n\n# Overview\n\nIntro paragraph.\n\n> quoted note\n\n```rust\nlet x = 1;\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n<details>\n<summary>Fold</summary>\n\nBody.\n\n</details>\n\n<!-- hidden -->\n\n- [Alpha Guide](Alpha.md)\n  - [Beta Child](Beta.md)\n\nClosing remark.\n";
        let (doc, ok) = Document::open_index_checked(md);
        assert!(ok);
        assert_eq!(doc.save(), md);
        let sig1 = index_runs_sig(&doc);

        // Editing prose does not alter index_runs_sig.
        let mut doc_edited = doc.clone();
        doc_edited.insert_text(
            &marklore_core::edit::Caret {
                path: marklore_core::edit::TextPath::top(2),
                at: 0,
            },
            "Prefix ",
        );
        assert_eq!(index_runs_sig(&doc_edited), sig1);

        // Find searches both prose and RawKind::IndexRun entry titles.
        let mut fi = crate::find_replace::FindIndex::new(1, doc.blocks.len());
        let (hits, capped) = crate::find_replace::search_document(&doc, 1, &mut fi, "Guide", false);
        assert!(!capped);
        assert_eq!(hits.len(), 1);
        assert!(matches!(hits[0].loc, crate::find_replace::MatchLocation::Raw { slot: 0, .. }));
        let (hits_both, _) = crate::find_replace::search_document(&doc, 1, &mut fi, "e", false);
        assert!(hits_both.iter().any(|m| matches!(m.loc, crate::find_replace::MatchLocation::Text { .. })));
        assert!(hits_both.iter().any(|m| matches!(m.loc, crate::find_replace::MatchLocation::Raw { .. })));
    }

    #[test]
    fn row_actions_cover_missing_and_unlisted_slots() {
        let missing_with_create = test_entry_slot("own:11", true, true, 11);
        assert_eq!(
            row_actions_for_slot(&missing_with_create, true),
            vec![
                IxRowAction::CreateMissing,
                IxRowAction::RelocateMissing,
                IxRowAction::RemoveMissing,
            ]
        );
        let missing_no_create = test_entry_slot("own:12", true, false, 12);
        assert_eq!(
            row_actions_for_slot(&missing_no_create, false),
            vec![IxRowAction::RelocateMissing, IxRowAction::RemoveMissing]
        );

        let unlisted_unify = IndexSlot::UnlistedItem {
            child: FolderChild {
                name: "Extra.md".into(),
                path: PathBuf::from("/kb/Extra.md"),
                directory: false,
                title: Some("Extra".into()),
                heading: Some("Extra".into()),
                excerpt: None,
                page_count: None,
            },
            display: "Extra".into(),
            can_unify: true,
        };
        assert_eq!(row_actions_for_slot(&unlisted_unify, false), Vec::new());
        assert_eq!(
            row_actions_for_slot(&unlisted_unify, true),
            vec![IxRowAction::UnifyUnlisted, IxRowAction::AddUnlisted]
        );
    }

    #[test]
    fn create_index_on_unindexed_root_and_subfolder_parses_as_editable_index_doc() {
        let dir = std::env::temp_dir().join(format!("marklore-ix-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("root-lib");
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("alpha.md"), "# Alpha\n").unwrap();
        std::fs::write(sub.join("beta.md"), "# Beta\n").unwrap();

        let ix_root = marklore_core::treeops::create_index(&root, &root).unwrap();
        let text_root = marklore_core::library::read_text_capped(&ix_root).unwrap();
        let doc_root = Document::open_index(&text_root);
        assert!(doc_root.editable());
        assert_eq!(doc_root.save(), text_root);

        let ix_sub = marklore_core::treeops::create_index(&root, &sub).unwrap();
        let text_sub = marklore_core::library::read_text_capped(&ix_sub).unwrap();
        let doc_sub = Document::open_index(&text_sub);
        assert!(doc_sub.editable());
        assert_eq!(doc_sub.save(), text_sub);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_entry_allowed_in_read_and_edit_modes() {
        use crate::modes::Mode;
        assert!(actions::can_remove_entry_in_mode(Mode::Read, false, false));
        assert!(actions::can_remove_entry_in_mode(Mode::Edit, false, false));
        assert!(!actions::can_remove_entry_in_mode(Mode::Source, false, false));
        assert!(!actions::can_remove_entry_in_mode(Mode::Read, true, false));
        assert!(!actions::can_remove_entry_in_mode(Mode::Read, false, true));
    }

    #[test]
    fn line_byte_range_maps_entry_lines_with_lf_and_crlf() {
        for (text, rows) in [
            ("# Title\n\n- [Alpha](alpha.md)\n- [Beta](beta.md)\n", 2),
            ("# Title\r\n\r\n- [Alpha](alpha.md)\r\n- [Beta](beta.md)", 2),
            ("# Title\r\r- [Alpha](alpha.md)\r- [Beta](beta.md)\r", 2),
            ("- [Alpha](alpha.md)\n", 1),
        ] {
            let entries = marklore_core::index_list::scan_index(text).entries;
            assert_eq!(entries.len(), rows);
            for (entry, own) in entries.iter().zip(["- [Alpha](alpha.md)", "- [Beta](beta.md)"]) {
                assert_eq!(
                    marklore_core::properties::line_byte_range(text, entry.line).map(|r| &text[r]),
                    Some(own)
                );
            }
            assert_eq!(marklore_core::properties::line_byte_range(text, 9), None);
        }
    }

    #[test]
    fn index_row_menu_anchor_prefers_focused_row_bounds_with_fallbacks() {
        use gpui::{Bounds, point, px, size};
        let vp = Bounds::new(point(px(100.0), px(50.0)), size(px(800.0), px(600.0)));
        let row = Bounds::new(point(px(220.0), px(180.0)), size(px(560.0), px(28.0)));
        let slot = Bounds::new(point(px(140.0), px(176.0)), size(px(640.0), px(36.0)));
        let zero = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(0.0)));

        assert_eq!(
            actions::index_row_menu_anchor(Some(row), Some(slot), vp),
            crate::ctxmenu::anchor_point_for_bounds(row)
        );
        assert_eq!(
            actions::index_row_menu_anchor(Some(zero), Some(slot), vp),
            crate::ctxmenu::anchor_point_for_bounds(slot)
        );
        assert_eq!(
            actions::index_row_menu_anchor(None, None, vp),
            point(px(124.0), px(74.0))
        );
    }

    #[test]
    fn index_hover_state_shifts_with_its_slot_and_clears_quietly() {
        let mut st = super::super::hover::IndexHoverState::default();
        let bounds = gpui::Bounds::new(point(px(10.0), px(20.0)), gpui::size(px(300.0), px(28.0)));
        st.sync_geometry_sig((1, 0, 2), |_| None);
        st.record_slot_origin(0, point(px(0.0), px(100.0)));
        let shifted = super::super::hover::shift_bounds(
            bounds,
            point(px(0.0), px(100.0)),
            point(px(0.0), px(60.0)),
        );
        assert_eq!(shifted.origin, point(px(10.0), px(-20.0)));
        assert_eq!(shifted.size, bounds.size);
        st.sync_geometry_sig((2, 0, 2), |_| None);
        st.hover_row_ix_id = Some("ix-1".to_string());
        st.hover_excerpt_ix_id = Some("ix-1".to_string());
        st.clear_row_hover_quiet();
        assert_eq!(st.hover_row_ix_id, None);
        assert_eq!(st.hover_excerpt_ix_id, None);
    }

    #[test]
    fn lazy_subfolder_load_detects_case_rename_temp_and_queue_recovery_restores_it() {
        let base = std::env::temp_dir().join(format!("marklore-ix-caserec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("kb");
        let sub = root.join("Sub");
        fs::create_dir_all(&sub).unwrap();
        let idx_path = root.join("_目录.md");
        fs::write(&idx_path, "# Root\n\n- [Sub](Sub/)\n").unwrap();
        let sub_idx = sub.join("_目录.md");
        fs::write(&sub_idx, "# Sub\n\n- [Alpha](alpha.md)\n- [Keep](Keep.md)\n").unwrap();
        let keep_path = sub.join("Keep.md");
        let keep_bytes = b"# Keep\r\n\r\nUninvolved note stays exact.\r\n";
        fs::write(&keep_path, keep_bytes).unwrap();

        // Simulate a crash mid two-hop case-only rename (`alpha.md` -> `Alpha.md`) from a dead PID.
        let alpha_bytes = b"# Alpha\n\nRecovered content.\n";
        let tmp = sub.join(".marklore-case-999999-0");
        let meta = sub.join(".marklore-case-999999-0.meta");
        fs::write(&tmp, alpha_bytes).unwrap();
        fs::write(&meta, "marklore-case-rename 1\nalpha.md\nAlpha.md\n").unwrap();

        // 1. Lazy subfolder load detects the leftover case-rename temp without writing to disk.
        let listed = list_folder_sync(Some(&root), &sub, true, None, None, None).unwrap();
        assert!(listed.has_case_temps, "lazy subfolder load must detect leftover case temp");
        assert!(listed.items.iter().all(|c| c.name != "alpha.md"));
        assert!(tmp.exists());

        // 2. Tree-write queue deduplicates folders and runs the shared recovery batch.
        let mut queue = std::collections::VecDeque::new();
        let first = crate::treedialogs::TreeOpJob::collect_unqueued_recovery_folders(
            &queue,
            vec![sub.clone(), sub.clone()],
        );
        assert_eq!(first, vec![sub.clone()]);
        queue.push_back(crate::treedialogs::TreeOpJob::RecoverCaseTemps { folders: first });
        let dup = crate::treedialogs::TreeOpJob::collect_unqueued_recovery_folders(
            &queue,
            vec![sub.clone()],
        );
        assert!(dup.is_empty(), "already-queued folder must not be enqueued twice");

        let (report, restored_folders) =
            crate::treedialogs::TreeOpJob::recover_case_temps_batch(&[sub.clone()]);
        assert_eq!(restored_folders, vec![sub.clone()]);
        assert_eq!(report.restored.len(), 1);
        assert!(report.stranded.is_empty());
        assert!(!tmp.exists());
        assert!(!meta.exists());
        assert_eq!(fs::read(sub.join("alpha.md")).unwrap(), alpha_bytes);
        assert_eq!(fs::read(&keep_path).unwrap(), keep_bytes);

        // 3. Invalidating the index view marks the subfolder stale, and reloading shows alpha.md cleanly.
        let mut ix = IndexViewState::new();
        let mut sub_info = SubfolderInfo::new(sub.clone());
        sub_info.status = LoadStatus::Ready;
        let sub_key = marklore_core::backlinks::path_key(&sub);
        ix.subfolders.insert(sub_key.clone(), sub_info);
        assert!(ix.apply_library_changes(
            &idx_path,
            &[crate::backlinks::LibraryChange::Folders(restored_folders)],
        ));
        assert!(ix.subfolders[&sub_key].stale);

        let reloaded = list_folder_sync(Some(&root), &sub, true, None, None, None).unwrap();
        assert!(!reloaded.has_case_temps);
        assert!(reloaded.items.iter().any(|c| c.name == "alpha.md"));
        assert_eq!(fs::read(&keep_path).unwrap(), keep_bytes);

        // 4. Stranded temp (destination already exists) reports stranded without requesting a reload loop.
        let stranded_tmp = sub.join(".marklore-case-999999-1");
        let stranded_meta = sub.join(".marklore-case-999999-1.meta");
        fs::write(&stranded_tmp, b"# Stranded\n").unwrap();
        fs::write(&stranded_meta, "marklore-case-rename 1\nalpha.md\nAlpha.md\n").unwrap();
        let (stranded_rep, stranded_reload) =
            crate::treedialogs::TreeOpJob::recover_case_temps_batch(&[sub.clone()]);
        assert!(stranded_reload.is_empty(), "stranded temp must not trigger reload loop");
        assert_eq!(stranded_rep.stranded.len(), 1);
        assert_eq!(fs::read(sub.join("alpha.md")).unwrap(), alpha_bytes);
        assert_eq!(fs::read(&keep_path).unwrap(), keep_bytes);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn build_relocate_choices_encodes_cross_root_and_cross_drive_candidates() {
        let cands = vec![
            treeops::IndexRepairCandidate {
                path: PathBuf::from(r"C:\Lib1\sub\note 1.md"),
                name: "note 1.md".into(),
                rel: "sub/note 1.md".into(),
                reason: treeops::IndexRepairReason::SameName,
            },
            treeops::IndexRepairCandidate {
                path: PathBuf::from(r"C:\Lib2\deep\note 1.md"),
                name: "note 1.md".into(),
                rel: "../../Lib2/deep/note 1.md".into(),
                reason: treeops::IndexRepairReason::SameName,
            },
            treeops::IndexRepairCandidate {
                path: PathBuf::from(r"E:\Other Drive\note 1.md"),
                name: "note 1.md".into(),
                rel: "file:///E:/Other Drive/note 1.md".into(),
                reason: treeops::IndexRepairReason::SameName,
            },
        ];
        let choices = actions::build_relocate_choices(cands, &[], &HashSet::new());
        assert_eq!(
            choices.iter().map(|c| c.href.as_str()).collect::<Vec<_>>(),
            vec![
                "sub/note%201.md",
                "../../Lib2/deep/note%201.md",
                "file:///E:/Other%20Drive/note%201.md",
            ]
        );
        let relinked = index_list::relink_entry(
            "- [缺失](missing.md)\n- [保留](keep.md)\n",
            0,
            &choices[2].href,
        )
        .unwrap();
        assert_eq!(
            relinked.text,
            "- [缺失](file:///E:/Other%20Drive/note%201.md)\n- [保留](keep.md)\n"
        );
        let link = LinkTarget::read(&choices[2].href);
        assert_eq!(link.path, "E:/Other Drive/note 1.md");
        assert_eq!(link.anchor, None);
    }

    fn make_entry_slot(
        ix_id: &str,
        level: usize,
        is_folder: bool,
        missing: bool,
        rest: &str,
        excerpt_key: Option<&str>,
    ) -> IndexSlot {
        IndexSlot::Entry(Box::new(EntryRowData {
            ix_id: ix_id.into(),
            level,
            line: Some(1),
            line_start: Some(0),
            entry_index: Some(0),
            href: format!("{ix_id}.md"),
            title: ix_id.into(),
            folder_name: None,
            written: ix_id.into(),
            rest: rest.into(),
            excerpt_key: excerpt_key.map(String::from),
            is_folder,
            missing,
            ambiguous: false,
            unreadable: false,
            can_create_missing: false,
            can_unify: false,
            expandable: is_folder,
            closed: false,
            default_closed: false,
            fold_key: format!("ix:{ix_id}"),
            total_count: 0,
            own_folder: true,
            child_path: None,
            child_name: None,
            owner_folder: PathBuf::from("."),
            first_top_in_run: false,
            ancestor_rails: Vec::new(),
            block_ix: None,
            run_idx: Some(0),
            run_entry_ord: None,
        }))
    }

    #[test]
    fn outline_names_a_folder_by_its_own_heading_not_the_entry_text() {
        // `[Entry Text](sub/)` above, `# Own Heading` in sub's index: the row
        // keeps the written text, the outline takes the folder's display name.
        let display = folder_display_name("sub", Some("# Own Heading\n\n- [A](a.md)\n"), None);
        assert_eq!(display, "Own Heading");
        assert_eq!(folder_entry_row_title("Entry Text", &display, Some(&display)), "Entry Text");
        assert_eq!(folder_entry_row_title("", &display, Some(&display)), "Own Heading");
        assert_eq!(folder_display_name("sub", Some("- [A](a.md)\n"), None), "sub");

        let mut folder = make_entry_slot("sub", 1, true, false, "", None);
        if let IndexSlot::Entry(row) = &mut folder {
            row.title = "Entry Text".into();
            row.folder_name = Some(display.clone());
        }
        let mut note = make_entry_slot("a", 1, false, false, "", None);
        if let IndexSlot::Entry(row) = &mut note {
            row.title = "Page A".into();
            row.line_start = Some(20);
        }
        let nested = make_entry_slot("deep", 2, true, false, "", None);
        let labels: Vec<String> = index_outline_entries(&[folder, note, nested], 100)
            .into_iter()
            .map(|e| e.label)
            .collect();
        assert_eq!(labels, vec!["Own Heading".to_string(), "Page A".to_string()]);
    }

    #[test]
    fn outline_fold_steps_move_each_changed_group_but_not_those_inside_one() {
        // a (open) > b (open, inside a); c (closed); d (open, a plain page row).
        let group = |id: &str, level: usize, closed: bool, rails: &[&str]| {
            let mut slot = make_entry_slot(id, level, true, false, "", None);
            if let IndexSlot::Entry(r) = &mut slot {
                r.closed = closed;
                r.ancestor_rails = rails.iter().enumerate().map(|(i, k)| (i + 1, format!("ix:{k}"))).collect();
            }
            slot
        };
        let slots = vec![
            group("a", 1, false, &[]),
            group("b", 2, false, &["a"]),
            make_entry_slot("p", 3, false, false, "", None),
            group("c", 1, true, &[]),
            make_entry_slot("d", 1, false, false, "", None),
        ];
        let keys = |ids: &[&str]| ids.iter().map(|id| (format!("ix:{id}"), false)).collect::<Vec<_>>();
        // Fold a level: the deepest open groups.
        assert_eq!(level_fold_moving(&slots, &keys(&["b"]), true), (vec!["ix:b".to_string()], 1));
        // Fold all: b goes inside a's clip; c is already closed, so 2 groups changed.
        assert_eq!(level_fold_moving(&slots, &keys(&["a", "b", "c"]), true), (vec!["ix:a".to_string()], 2));
        // Unfold a level: the shallowest closed groups, each with its own motion.
        assert_eq!(level_fold_moving(&slots, &keys(&["c"]), false), (vec!["ix:c".to_string()], 1));
        assert_eq!(level_fold_moving(&slots, &keys(&["a"]), false), (Vec::new(), 0));
        // One open parent with FOLD_BULK_LIMIT open child groups counts every changed group.
        let mut bulk_slots = vec![group("p", 1, false, &[])];
        let mut bulk_ids = vec!["p".to_string()];
        for k in 0..crate::motion::FOLD_BULK_LIMIT {
            let id = format!("c{k}");
            bulk_slots.push(group(&id, 2, false, &["p"]));
            bulk_ids.push(id);
        }
        let bulk_targets: Vec<(String, bool)> = bulk_ids.iter().map(|id| (format!("ix:{id}"), false)).collect();
        let (bulk_moving, bulk_count) = level_fold_moving(&bulk_slots, &bulk_targets, true);
        assert_eq!(bulk_moving, vec!["ix:p".to_string()]);
        assert_eq!(bulk_count, crate::motion::FOLD_BULK_LIMIT + 1);
        assert!(crate::motion::fold_is_bulk(bulk_count));
        // More than eight groups at once is a bulk fold, shown at once.
        assert!(!crate::motion::fold_is_bulk(crate::motion::FOLD_BULK_LIMIT));
        assert!(crate::motion::fold_is_bulk(crate::motion::FOLD_BULK_LIMIT + 1));
    }

    #[test]
    fn status_checks_name_a_folder_linked_deeper_by_its_own_heading() {
        // `[Alias](a/b/_目录.md)` on a top-level row: the status check loads the
        // folder's own heading (else disk name); a missing folder has none.
        let dir = std::env::temp_dir().join(format!("marklore-ix-deep-folder-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a").join("b")).unwrap();
        fs::create_dir_all(dir.join("a").join("c")).unwrap();
        fs::write(dir.join("a").join("b").join("_目录.md"), "# Own Heading\n\n- [P](p.md)\n").unwrap();
        let index = "- [Alias](a/b/_目录.md)\n- [Plain](a/c/)\n- [Gone](a/gone/_目录.md)\n- [Note](a/n.md)\n";
        fs::write(dir.join("_目录.md"), index).unwrap();
        fs::write(dir.join("a").join("n.md"), "# N\n").unwrap();

        let scan = index_list::scan_index(index);
        let mut info = FolderInfo::new(dir.clone());
        seed_visible_status_checks_sync(Some(&dir), &scan, &mut info);
        let name = |target: &str| info.linked(&status_check_key(&dir, target)).map(|f| f.name.clone());
        assert_eq!(name("a/b/_目录.md").as_deref(), Some("Own Heading"));
        assert_eq!(name("a/c/").as_deref(), Some("c"));
        assert_eq!(name("a/gone/_目录.md"), None);
        assert_eq!(name("a/n.md"), None);
        let pages = |target: &str| info.linked(&status_check_key(&dir, target)).unwrap().page_count;
        assert_eq!((pages("a/b/_目录.md"), pages("a/c/")), (Some(1), None));
        assert_eq!(info.present(&status_check_key(&dir, "a/gone/_目录.md")), Some(false));

        // The same name from the background check, and the outline takes it.
        let b_index = dir.join("a").join("b").join("_目录.md");
        let linked = |name: &str, page_count| Some(LinkedFolder { name: name.into(), page_count });
        let key = status_check_key(&dir, "a/b/_目录.md");
        assert_eq!(checked_folder(&key, &b_index, true), linked("Own Heading", Some(1)));
        assert_eq!(checked_folder(&key, &dir.join("a").join("c"), false), linked("c", None));
        assert_eq!(checked_folder(&key, &dir.join("a").join("n.md"), false), None);
        // The listing of the folder above counts the pages, and a large index is not read whole.
        let above = status_check_key(&dir.join("a"), "b/_目录.md");
        assert_eq!(checked_folder(&above, &b_index, true), linked("Own Heading", None));
        let roundabout = status_check_key(&dir.join("a"), "../a/b/_目录.md");
        assert_eq!(checked_folder(&roundabout, &b_index, true), linked("Own Heading", Some(1)));
        let large = format!("# Own Heading\n\n{}", "- [P](p.md)\n".repeat(6000));
        fs::write(&b_index, large).unwrap();
        assert_eq!(checked_folder(&key, &b_index, true), linked("Own Heading", None));
        // A small second index does not get the large first one read.
        let second = dir.join("a").join("b").join("SUMMARY.md");
        fs::write(&second, "# Second\n\n- [P](p.md)\n").unwrap();
        assert_eq!(checked_folder(&key, &second, true), linked("Own Heading", None));
        let mut row = make_entry_slot("alias", 1, true, false, "", None);
        if let IndexSlot::Entry(r) = &mut row {
            r.title = "Alias".into();
            r.folder_name = name("a/b/_目录.md");
        }
        let labels: Vec<String> = index_outline_entries(&[row], 100).into_iter().map(|e| e.label).collect();
        assert_eq!(labels, vec!["Own Heading".to_string()]);

        // A save of that index has its link checked again, one of a note does not.
        let mut ix = IndexViewState::new();
        ix.folder = Some(info);
        let mut asks = |path: PathBuf| {
            ix.apply_library_changes(&dir.join("_目录.md"), &[LibraryChange::Notes(vec![path])]);
            !ix.folder.as_ref().unwrap().checking.contains(&key)
        };
        assert!(!asks(dir.join("a").join("b").join("p.md")));
        assert!(asks(b_index));

        // Re-invalidating the view forgets the names; they reload with the checks.
        ix.invalidate_folder();
        assert!(ix.folder.as_ref().unwrap().statuses.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sum_measured_slot_heights_requires_every_child_measured() {
        assert_eq!(sum_measured_slot_heights(0, 4, |_| Some(32.0)), None);
        assert_eq!(
            sum_measured_slot_heights(3, 10, |ix| match ix {
                10 => Some(70.0),
                11 => Some(70.0),
                12 => Some(32.0),
                _ => None,
            }),
            Some(172.0)
        );
        // Any unmeasured child must return None (never a 1-line fallback).
        assert_eq!(
            sum_measured_slot_heights(3, 10, |ix| match ix {
                10 => Some(70.0),
                11 => None,
                12 => Some(32.0),
                _ => None,
            }),
            None
        );
        // Zero / sub-pixel height is treated as unmeasured.
        assert_eq!(
            sum_measured_slot_heights(2, 5, |ix| if ix == 5 { Some(70.0) } else { Some(0.0) }),
            None
        );
    }

    #[test]
    fn a_row_is_estimated_from_the_parts_it_is_drawn_from() {
        let note = |rest: &str| make_entry_slot("a", 2, false, false, rest, None);
        let folder = make_entry_slot("sub", 2, true, false, "", None);
        let slots = [note(""), folder, note("short")];
        let heights = |body: f32, nav: u16, mode: IndexExcerptMode| -> Vec<f32> {
            let ui = crate::shell_style::ui_scale_for(nav);
            estimate_slot_heights(&slots, None, body, 1.7, ui, 680.0, mode, None)
                .into_iter()
                .map(f32::from)
                .collect()
        };
        for (body, nav, hover_h, below_h) in [
            (8.0, 10u16, 24.0, 41.0),
            (16.0, 12u16, 28.0, 49.0),
            (24.0, 14u16, 30.0, 53.0),
            (32.0, 12u16, 28.0, 49.0),
        ] {
            let ui = crate::shell_style::ui_scale_for(nav);
            assert_eq!(ui.row_h, hover_h);
            assert_eq!(crate::indexrow::row_height(1.0, ui), below_h);
            // Only a visible excerpt adds its gap and line to the tree row.
            assert_eq!(heights(body, nav, IndexExcerptMode::Hover), [hover_h, hover_h, hover_h]);
            assert_eq!(heights(body, nav, IndexExcerptMode::Below), [hover_h, hover_h, below_h]);
        }

        // At depth one, 142 px leaves 100 px for the excerpt. Ten full-width
        // characters fit on one line at 9 px, but take two at 11 or 13 px.
        let rows = [note("一二三四五六七八九十")];
        for (nav, height) in [(10u16, 41.0), (12u16, 69.0), (14u16, 75.0)] {
            let ui = crate::shell_style::ui_scale_for(nav);
            let hint = estimate_slot_heights(&rows, None, 16.0, 1.7, ui, 142.0, IndexExcerptMode::Below, None);
            assert_eq!(hint, [px(height)]);
        }
    }

    #[test]
    fn a_link_to_a_folder_or_its_index_is_the_folder() {
        let scan = marklore_core::index_list::scan_index(
            "- [A](Sub/_目录.md)\n- [B](Sub/)\n- [C](Sub/Deep/_目录.md)\n- [D](Sub/Page.md)\n- [E](https://example.com/)\n",
        );
        let owner = Path::new("/kb");
        let target = |i: usize| entry_target(owner, &scan.entries[i], None, None);
        let at = |rel: &str| Some(marklore_core::library::exact_path_key(&owner.join(rel)));
        assert_eq!(target(0), at("Sub"));
        assert_eq!(target(1), at("Sub"));
        assert_eq!(target(2), at("Sub/Deep"));
        assert_eq!(target(3), at("Sub/Page.md"));
        assert_eq!(target(4), None);
    }

    #[test]
    fn case_different_deep_link_resolves_to_disk_spelling_across_status_and_menu() {
        let dir = std::env::temp_dir().join(format!("marklore-ix-case-deep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sub = dir.join("Sub");
        fs::create_dir_all(&sub).unwrap();
        let disk_note = sub.join("D.md");
        fs::write(&disk_note, "# D\n").unwrap();
        let index_text = "- [d](Sub/d.md)\n";
        fs::write(dir.join("_目录.md"), index_text).unwrap();

        let scan = index_list::scan_index(index_text);
        let mut info = FolderInfo::new(dir.clone());
        info.status = LoadStatus::Ready;
        seed_visible_status_checks_sync(Some(&dir), &scan, &mut info);
        let key = status_check_key(&dir, "Sub/d.md");
        assert_eq!(info.present(&key), Some(true));
        assert_eq!(info.resolved(&key), Some(&disk_note));

        let mut ix = IndexViewState::new();
        ix.folder = Some(info);
        let mut row = make_entry_slot("d", 1, false, false, "", None);
        if let IndexSlot::Entry(r) = &mut row {
            r.href = "Sub/d.md".into();
            r.owner_folder = dir.clone();
            r.child_path = Some(disk_note.clone());
        }
        ix.slots.push(row);
        assert_eq!(menu_path(&ix, 0), Some((disk_note.clone(), false)));

        let data = crate::startcontents::folder_data(&dir).unwrap();
        assert!(
            matches!(&data.rows[0].kind, crate::startcontents::Kind::Note(p) if p == &disk_note),
            "{:?}",
            data.rows[0]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn listing_many_files_and_status_checks_read_each_folder_once() {
        let dir = std::env::temp_dir().join(format!("marklore-ix-once-list-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sub = dir.join("Sub");
        fs::create_dir_all(&sub).unwrap();
        let mut index = String::new();
        for i in 0..40 {
            let name = format!("note-{i:02}.md");
            fs::write(dir.join(&name), format!("# N{i}\n")).unwrap();
            fs::write(sub.join(&name), format!("# S{i}\n")).unwrap();
            index.push_str(&format!("- [n{i}]({name})\n- [s{i}](Sub/{name})\n"));
        }
        fs::write(dir.join("_目录.md"), &index).unwrap();

        let _ = treeops::take_folder_reads();
        let _ = treeops::take_folder_paths();
        let snap = prepare_index_snapshot_bg(PreparedIndexInput {
            library_root: Some(dir.clone()),
            watch_roots: vec![dir.clone()],
            folder_path: dir.clone(),
            is_generated: false,
            scan_root: Arc::new(index_list::scan_index(&index)),
            folded: HashSet::new(),
            cached_root: None,
            cached_subfolders: HashMap::new(),
            open_note_prefixes: HashMap::new(),
            open_index_texts: HashMap::new(),
        });
        assert_eq!(snap.info.children.len(), 42);
        assert_eq!(snap.info.statuses.len(), 40);
        assert_eq!(treeops::take_folder_reads(), 2);
        assert_eq!(treeops::take_folder_paths(), [dir.clone(), sub.clone()]);
        // Also exercise the listing that selects and reads its own index.
        let listed = list_folder_sync(Some(&dir), &dir, true, None, None, None).unwrap();
        assert_eq!(listed.items.len(), 42);
        let scan = listed.index_scan.unwrap();
        assert_eq!(scan.entries.len(), 80);
        assert_eq!(treeops::take_folder_reads(), 2);
        assert_eq!(treeops::take_folder_paths(), [dir.clone(), sub.clone()]);

        let mut info = FolderInfo::new(dir.clone());
        info.status = LoadStatus::Ready;
        seed_visible_status_checks_sync(Some(&dir), &scan, &mut info);
        assert_eq!(info.statuses.len(), 40);
        assert_eq!(treeops::take_folder_reads(), 2);
        assert_eq!(treeops::take_folder_paths(), [dir.clone(), sub.clone()]);

        // `TargetProbe::Ambiguous` never marks an entry as missing.
        let mut amb_info = FolderInfo::new(dir.clone());
        amb_info.status = LoadStatus::Ready;
        let amb_key = status_check_key(&dir, "Sub/d.md");
        amb_info.statuses.insert(amb_key.clone(), StatusCheckOutcome {
            key: amb_key.clone(), probe: TargetProbe::Missing, via_link: false, linked: None,
        });
        let (changed, _) = apply_status_check_outcomes(
            &mut amb_info,
            vec![StatusCheckOutcome {
                key: amb_key.clone(),
                probe: TargetProbe::Ambiguous,
                via_link: false,
                linked: None,
            }],
            Some(crate::watch::next_obs_gen()),
        );
        assert!(changed);
        assert_eq!(amb_info.present(&amb_key), None);
        assert_eq!(amb_info.statuses[&amb_key].probe, TargetProbe::Ambiguous);
        assert_eq!(amb_info.resolved(&amb_key), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_sensitive_sub_items_are_not_deduped_by_lowercase() {
        let sub_dir = Path::new("/kb/sub");
        let a_upper = sub_dir.join("A.md");
        let a_lower = sub_dir.join("a.md");
        let mut sub_info = SubfolderInfo::new(sub_dir.to_path_buf());
        sub_info.status = LoadStatus::Ready;
        sub_info.set_items(vec![
            FolderChild {
                name: "A.md".into(),
                path: a_upper.clone(),
                directory: false,
                title: None,
                heading: None,
                excerpt: None,
                page_count: None,
            },
            FolderChild {
                name: "a.md".into(),
                path: a_lower.clone(),
                directory: false,
                title: None,
                heading: None,
                excerpt: None,
                page_count: None,
            },
        ]);
        let mut resolved = resolve_subfolder(&sub_info).unwrap();
        let listed = HashSet::from([marklore_core::library::exact_path_key(&a_upper)]);
        let left = resolved.leave_out(sub_dir, Some(&sub_info), None, &listed);
        assert_eq!(left, 1);
        assert_eq!(resolved.items.unwrap()[0].path, a_lower);
    }

    #[test]
    fn estimate_slot_heights_wraps_excerpts_and_prose_by_column_width() {
        let doc = Document::open_index(
            "# 标题\n\n\
             这是一段包含很多中文字符的较长段落，在窄列下应当换行成多行，在宽列下则占用更少的行数，用来验证索引页估算高度会随列宽变化。\n\n\
             - 第一条列表项说明文字，同样足够长以验证列表高度估算。\n\
             - 第二条列表项说明文字，包含更多内容。\n",
        );
        let long_excerpt = "这是一段用于测试索引页下方摘要换行的中文摘要文本，在较窄列宽时会折成多行，而在较宽列宽时行数更少，从而保持长列表滚动条稳定。";
        let mut excerpts = HashMap::new();
        excerpts.insert("own:a.md".to_string(), long_excerpt.to_string());
        excerpts.insert("own:short.md".to_string(), "简短摘要".to_string());

        let slots = vec![
            IndexSlot::Prose { block_ix: 1, space_above: 12.0 },
            IndexSlot::Prose { block_ix: 2, space_above: 12.0 },
            make_entry_slot("a", 2, false, false, "", Some("own:a.md")),
            make_entry_slot("short", 2, false, false, "", Some("own:short.md")),
        ];

        let narrow = estimate_slot_heights(
            &slots,
            Some(&doc),
            16.0,
            1.7,
            crate::shell_style::ui_scale_for(12),
            320.0,
            IndexExcerptMode::Below,
            Some(&excerpts),
        );
        let wide = estimate_slot_heights(
            &slots,
            Some(&doc),
            16.0,
            1.7,
            crate::shell_style::ui_scale_for(12),
            760.0,
            IndexExcerptMode::Below,
            Some(&excerpts),
        );
        let hover = estimate_slot_heights(
            &slots,
            Some(&doc),
            16.0,
            1.7,
            crate::shell_style::ui_scale_for(12),
            320.0,
            IndexExcerptMode::Hover,
            Some(&excerpts),
        );

        // Wrapped prose paragraph and list estimate taller than 1 line and grow on narrower column.
        let one_line = 12.0 + 16.0 * 1.7;
        assert!(f32::from(narrow[0]) > f32::from(wide[0]), "narrow={} wide={}", f32::from(narrow[0]), f32::from(wide[0]));
        assert!(f32::from(wide[0]) > one_line, "wide prose={} one_line={}", f32::from(wide[0]), one_line);
        assert!(f32::from(narrow[1]) > f32::from(wide[1]), "narrow list={} wide={}", f32::from(narrow[1]), f32::from(wide[1]));
        assert!(f32::from(wide[1]) > one_line * 1.5, "wide list={}", f32::from(wide[1]));

        // Wrapped excerpt in Below mode grows on narrower column and exceeds single-line excerpt.
        assert!(f32::from(narrow[2]) > f32::from(wide[2]), "narrow ex={} wide={}", f32::from(narrow[2]), f32::from(wide[2]));
        assert!(f32::from(narrow[2]) > f32::from(narrow[3]), "long ex={} short={}", f32::from(narrow[2]), f32::from(narrow[3]));
        // Hover mode keeps compact single-line row height regardless of excerpt length.
        assert_eq!(hover[2], hover[3]);
    }

    #[test]
    fn affected_excerpt_slot_indices_targets_only_changed_below_entries() {
        let mut info = FolderInfo::new(PathBuf::from("."));
        info.excerpts.insert("own:same.md".into(), "unchanged".into());
        info.excerpts.insert("own:stale.md".into(), "old".into());
        let mut stale = HashSet::new();
        stale.insert("own:stale.md".into());
        let (any_non_empty, any_stale, changed) = apply_excerpt_batch_results(
            &mut info,
            &stale,
            vec![
                ("own:new.md".into(), "loaded excerpt".into()),
                ("own:same.md".into(), "unchanged".into()),
                ("own:empty.md".into(), String::new()),
                ("own:stale.md".into(), "ignored".into()),
            ],
        );
        assert!(any_non_empty);
        assert!(any_stale);
        assert!(changed.contains("own:new.md"));
        assert!(changed.contains("own:stale.md"));
        assert!(!changed.contains("own:same.md"));
        assert!(!changed.contains("own:empty.md"));

        let slots = vec![
            IndexSlot::Prose { block_ix: 0, space_above: 0.0 },
            make_entry_slot("new", 1, false, false, "", Some("own:new.md")),
            make_entry_slot("with-rest", 1, false, false, "inline rest", Some("own:new.md")),
            make_entry_slot("folder", 1, true, false, "", Some("own:new.md")),
            make_entry_slot("missing", 1, false, true, "", Some("own:new.md")),
            make_entry_slot("same", 1, false, false, "", Some("own:same.md")),
            make_entry_slot("stale", 2, false, false, "", Some("own:stale.md")),
        ];
        assert_eq!(affected_excerpt_slot_indices(&slots, &changed), vec![1, 6]);
    }

    #[test]
    fn hovered_excerpt_survives_slot_changes_of_its_own_fold() {
        let mut st = super::super::hover::IndexHoverState::default();
        let bounds = gpui::Bounds::new(point(px(10.0), px(20.0)), gpui::size(px(300.0), px(28.0)));
        st.sync_geometry_sig((1, 0, 5), |_| None);
        st.record_slot_origin(3, point(px(0.0), px(90.0)));
        st.record_slot_origin(4, point(px(0.0), px(120.0)));
        st.record_excerpt(3, "ix-g1".into(), bounds, "EXCERPT".into(), gpui::Font::default());
        st.record_excerpt(4, "ix-g2".into(), bounds, "EXCERPT 2".into(), gpui::Font::default());
        st.hover_row_ix_id = Some("ix-g1".into());
        st.hover_excerpt_ix_id = Some("ix-g1".into());

        // The row's children leave or join the slots: the hovered excerpt
        // stays, at the row's new slot, and nothing else does.
        st.sync_geometry_sig((1, 1, 3), |id| (id == "ix-g1").then_some(2));
        assert_eq!(st.excerpt_slot("ix-g1"), Some((2, Some(point(px(0.0), px(90.0))), 1)));
        assert_eq!(st.excerpt_slot("ix-g2"), None);

        // Row gone from the slots, or pointer gone: the excerpt goes too.
        st.sync_geometry_sig((1, 2, 3), |_| None);
        assert_eq!(st.excerpt_slot("ix-g1"), None);
        st.record_slot_origin(2, point(px(0.0), px(90.0)));
        st.record_excerpt(2, "ix-g1".into(), bounds, "EXCERPT".into(), gpui::Font::default());
        st.clear_row_hover_quiet();
        st.sync_geometry_sig((1, 3, 3), |_| Some(2));
        assert_eq!(st.excerpt_slot("ix-g1"), None);
    }

    #[test]
    fn next_focusable_from_prose_skips_read_header_and_footers() {
        let slots = vec![
            IndexSlot::Prose { block_ix: 0, space_above: 0.0 },
            IndexSlot::RunHeader {
                run_idx: 0,
                count: 1,
                expandable: false,
                any_open: false,
                show_add: false,
                block_ix: Some(1),
            },
            make_entry_slot("alpha", 1, false, false, "", None),
            IndexSlot::RunFooter { run_idx: 0, is_edit: false, block_ix: Some(1) },
            IndexSlot::Prose { block_ix: 2, space_above: 20.0 },
            IndexSlot::RunHeader {
                run_idx: 1,
                count: 1,
                expandable: false,
                any_open: false,
                show_add: true,
                block_ix: Some(3),
            },
            make_entry_slot("beta", 1, false, false, "", None),
            IndexSlot::RunFooter { run_idx: 1, is_edit: true, block_ix: Some(3) },
            IndexSlot::Prose { block_ix: 4, space_above: 20.0 },
        ];
        // Down from prose 0 skips Read-mode RunHeader 0 -> enters alpha (slot 2).
        assert_eq!(
            super::super::slots::next_focusable_from_prose(&slots, 0, true, false),
            Some((2, "alpha".to_string()))
        );
        // Up from prose 2 skips RunFooter 0 -> enters alpha (slot 2).
        assert_eq!(
            super::super::slots::next_focusable_from_prose(&slots, 4, false, false),
            Some((2, "alpha".to_string()))
        );
        // Down from prose 2 stops on Edit-mode RunHeader 1's buttons (slot 5).
        assert_eq!(
            super::super::slots::next_focusable_from_prose(&slots, 4, true, false),
            Some((5, "header:1".to_string()))
        );
        // Up from prose 4 skips Edit-mode RunFooter 1 -> enters beta (slot 6).
        assert_eq!(
            super::super::slots::next_focusable_from_prose(&slots, 8, false, false),
            Some((6, "beta".to_string()))
        );
    }

    #[test]
    fn hover_excerpt_stays_hidden_inside_a_moving_fold_clip() {
        // Keyboard focus shows the excerpt in place, in a fold clip too.
        assert_eq!(hover_excerpt_look(true, false), HoverExcerptLook::Visible);
        assert_eq!(hover_excerpt_look(true, true), HoverExcerptLook::Visible);
        // A resting row keeps it invisible and leaves it to the hover overlay.
        assert_eq!(hover_excerpt_look(false, false), HoverExcerptLook::Overlay);
        // A row copied into an expanding / collapsing fold never flashes its excerpt.
        assert_eq!(hover_excerpt_look(false, true), HoverExcerptLook::Hidden);
    }

    #[test]
    fn run_header_height_is_the_same_in_read_and_edit() {
        let header = |show_add: bool, expandable: bool| IndexSlot::RunHeader {
            run_idx: 0,
            count: 3,
            expandable,
            any_open: false,
            show_add,
            block_ix: None,
        };
        let footer = |is_edit: bool| IndexSlot::RunFooter {
            run_idx: 0,
            is_edit,
            block_ix: None,
        };
        for (body, nav) in [(12.8, 10u16), (16.0, 12u16), (24.0, 14u16)] {
            let ui = crate::shell_style::ui_scale_for(nav);
            // The line holds a compact icon button in both modes, at every size.
            let line = run_header_line_h();
            assert!(line >= crate::icons::COMPACT_BOX);
            assert!(line >= ui.xs.line_height);
            let est = |slots: &[IndexSlot]| {
                estimate_slot_heights(
                    slots,
                    None,
                    body,
                    1.7,
                    ui,
                    42.0 * body,
                    IndexExcerptMode::Hover,
                    None,
                )
                .into_iter()
                .map(f32::from)
                .collect::<Vec<_>>()
            };
            let read = est(&[header(false, false), header(false, true), footer(false)]);
            let edit = est(&[header(true, false), header(true, true), footer(true)]);
            assert_eq!(read, edit, "navigation size {nav}");
            assert_eq!(read[0], read[1], "navigation size {nav}");
            use crate::shell_style::space;
            assert_eq!(read[0], line + space::S4 + space::S2 + 1.0);
            assert_eq!(read[2], space::S2 + space::S3 + 1.0);
        }
    }

    fn page_op(path: &str, add_on_restore: bool, file_id: Option<treeops::FileIdentity>) -> CreatedPageEffect {
        CreatedPageEffect {
            folder: std::path::PathBuf::from("lib"),
            path: std::path::PathBuf::from(path),
            title: "T".into(),
            initial_text: "# T\n".into(),
            file_id,
            add_on_restore,
            is_folder: false,
            starter_index_name: None,
            created: None,
            recycled: None,
        }
    }

    fn file_id(n: u64) -> treeops::FileIdentity {
        treeops::FileIdentity { volume_or_dev: 1, file_id: n, size: 4, modified: None, born: None }
    }

    /// Undo/redo of an index create queues its write and records a pending
    /// step; the write's result settles that step and no other.
    #[test]
    fn queued_index_page_effect_settles_only_its_pending_undo_step() {
        let pending = page_op("lib/a.md", false, None);
        let settled = page_op("lib/a.md", false, Some(file_id(7)));
        let mut slots = vec![
            Some(page_op("lib/a.md", true, None)),
            Some(page_op("lib/b.md", false, None)),
            Some(page_op("lib/a.md", false, Some(file_id(3)))),
            None,
            Some(pending.clone()),
        ];
        assert!(super::super::create::settle_pending_page_op(
            slots.iter_mut().rev(),
            &pending,
            Some(settled.clone()),
        ));
        assert_eq!(slots[4].as_ref().and_then(|o| o.file_id.clone()), Some(file_id(7)));
        assert!(slots[0].as_ref().is_some_and(|o| o.add_on_restore && o.file_id.is_none()));
        assert!(slots[1].as_ref().is_some_and(|o| o.file_id.is_none()));
        assert_eq!(slots[2].as_ref().and_then(|o| o.file_id.clone()), Some(file_id(3)));
        // Settled steps carry an identity and are no longer pending.
        assert!(!super::super::create::settle_pending_page_op(slots.iter_mut().rev(), &pending, None));

        // A failed recycle drops its pending step (redo has nothing to restore).
        let recycle = page_op("lib/a.md", true, None);
        let mut slots = vec![Some(recycle.clone())];
        assert!(super::super::create::settle_pending_page_op(slots.iter_mut(), &recycle, None));
        assert!(slots[0].is_none());
    }

    /// A page created after its index tab closed (the create was queued
    /// behind another tree write) is never linked by writing the index file:
    /// `IndexWritten` carries only its name, reported as created but not
    /// linked. An open tab gets the entry through its apply instead, and
    /// writes that add no entry report nothing.
    #[test]
    fn closed_index_tab_reports_the_page_as_not_linked() {
        use crate::treedialogs::{not_linked_notice, IndexWritten};
        let apply: crate::treedialogs::EditorApply = Box::new(|_, _| {});
        let written = IndexWritten { apply, unlinked: Some("B".to_string()), changed: None };
        assert_eq!(
            not_linked_notice(false, written.unlinked),
            Some(marklore_core::i18n::tf!("“{name}”已创建，但未加入目录", name => "B"))
        );
        assert_eq!(not_linked_notice(true, Some("B".to_string())), None);
        let apply: crate::treedialogs::EditorApply = Box::new(|_, _| {});
        assert_eq!(not_linked_notice(false, IndexWritten::from(apply).unlinked), None);
    }

    /// A re-create still waiting in the queue has no identity yet; undoing
    /// it again queues the recycle anyway, which reads the identity the
    /// re-create's write recorded (none when that write failed).
    #[test]
    fn pending_recreate_hands_its_identity_to_the_recycle_behind_it() {
        let cell = std::sync::Arc::new(std::sync::OnceLock::new());
        let pending = CreatedPageEffect { created: Some(cell.clone()), ..page_op("lib/a.md", false, None) };
        assert!(pending.waits_for_create());
        assert_eq!(pending.expected_id(), None);
        let _ = cell.set(file_id(9));
        assert_eq!(pending.expected_id(), Some(file_id(9)));
        // The inverted step carries the same cell; a settled one needs none.
        assert_eq!(pending.inverted().expected_id(), Some(file_id(9)));
        let settled = page_op("lib/a.md", false, Some(file_id(3)));
        assert!(!settled.waits_for_create());
        assert_eq!(settled.expected_id(), Some(file_id(3)));
        assert!(!page_op("lib/a.md", false, None).waits_for_create());
    }

    /// A redo queued behind an unsettled recycle reads that recycle's own
    /// result: it puts nothing back unless the recycle ran and succeeded.
    #[test]
    fn redo_behind_a_failed_recycle_writes_nothing() {
        let recycled = std::sync::Arc::new(std::sync::OnceLock::new());
        let redo = CreatedPageEffect { recycled: Some(recycled.clone()), ..page_op("lib/a.md", true, None) };
        assert!(redo.recycle_failed(), "a recycle that has not run undid nothing");
        let _ = recycled.set(false);
        assert!(redo.recycle_failed());
        assert!(redo.inverted().recycle_failed(), "the inverted step carries the same result");

        let ok = std::sync::Arc::new(std::sync::OnceLock::new());
        let _ = ok.set(true);
        let redo = CreatedPageEffect { recycled: Some(ok), ..page_op("lib/a.md", true, None) };
        assert!(!redo.recycle_failed());
        // A settled step (no recycle waiting) redoes as before.
        assert!(!page_op("lib/a.md", true, Some(file_id(3))).recycle_failed());
    }

    /// A queued create refused in its turn names what was typed, as its
    /// input has closed by then.
    #[test]
    fn queued_create_refusal_names_the_typed_name() {
        let msg = super::super::create::named_refusal("Chapter", "无效路径");
        assert_eq!(msg, marklore_core::i18n::tf!("{name}：{e}", name => "Chapter", e => "无效路径"));
        assert!(msg.contains("Chapter"));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_move_cannot_replace_the_index_while_a_new_page_name_is_being_typed() {
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, "settings.json".into(), None, false);
        shell.update(&mut cx, |_, window, cx| {
            let path = PathBuf::from("Folder/SUMMARY.md");
            let ed = crate::editor::state_tests::test_editor(path, "- [A](a.md)\n", cx);
            ed.update(cx, |e, cx| {
                e.modes.mode = crate::modes::Mode::Edit;
                sync_index_view(e, cx);
                create::start_index_new_entry(e, NewEntryKind::Page, 0, None, window, cx);
                let input = e.index_view.as_ref().unwrap().new_page.as_ref().unwrap().input.clone();
                input.update(cx, |field, cx| field.set_text("Half typed", cx));
                e.set_file_path(PathBuf::from("Moved/SUMMARY.md"), cx);
                assert!(e.has_active_input(cx));
                assert!(!e.reload_external_text("- [B](b.md)\n- [A](a.md)\n", cx));
                sync_index_view(e, cx);
                let page = e.index_view.as_ref().unwrap().new_page.as_ref().unwrap();
                assert_eq!(page.input.read(cx).committed_text(), "Half typed");
            });
        }).unwrap();
    }

    /// Submitting the new-entry input while the folder listing refreshes
    /// keeps the typed name; only an empty name closes the input.
    #[test]
    fn new_entry_submit_keeps_a_name_while_the_folder_refreshes() {
        use super::super::create::{NewEntrySubmit, new_entry_submit};
        let folder = std::path::PathBuf::from("/lib/Chapter");
        assert_eq!(new_entry_submit("", None), NewEntrySubmit::Close);
        assert_eq!(new_entry_submit("", Some(folder.clone())), NewEntrySubmit::Close);
        assert_eq!(new_entry_submit("Page", None), NewEntrySubmit::Wait);
        assert_eq!(new_entry_submit("Page", Some(folder.clone())), NewEntrySubmit::Create(folder));
    }

    #[test]
    fn new_page_checks_the_folder_and_disk_collision_in_its_queue_turn() {
        use super::super::create::{NewPageError, lexical_child_path, new_page_write};
        use crate::treedialogs::MovedSince;

        let dir = std::env::temp_dir().join(format!("marklore-index-create-checks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let folder = dir.join("Chapter");
        let index = folder.join("SUMMARY.md");
        let dest = folder.join("Page.md");
        assert_eq!(lexical_child_path(&folder, "Page.md").unwrap(), dest);
        let moved = MovedSince::default();
        let write = || new_page_write(Some(dir.clone()), &index, &folder, "Page.md", "# New\n", &moved).2;
        assert!(matches!(write(), Err(NewPageError::Invalid(_))));

        fs::create_dir_all(&folder).unwrap();
        fs::write(&dest, "# Existing\n").unwrap();
        assert_eq!(lexical_child_path(&folder, "Page.md").unwrap(), dest);
        assert!(matches!(write(), Err(NewPageError::Exists)));
        assert_eq!(fs::read_to_string(&dest).unwrap(), "# Existing\n");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn characterize_relocate_popover_placement_and_stepping() {
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), gpui::size(px(w), px(h)));
        let pane = b(224.0, 40.0, 800.0, 700.0);

        // Missing trigger bounds falls back to (24, 24) inside the pane (24 + 24 + 4 = 52).
        assert_eq!(place_relocate_popover(None, pane), point(px(24.0), px(52.0)));

        // Room below: pane-local X (324 - 224 = 100) and 4 px gap below trigger (164 - 40 + 4 = 128).
        assert_eq!(
            place_relocate_popover(Some(b(324.0, 140.0, 24.0, 24.0)), pane),
            point(px(100.0), px(128.0))
        );

        // No room below (near bottom of pane at y=724): stays below with no edge flip (724 - 40 + 4 = 688).
        assert_eq!(
            place_relocate_popover(Some(b(324.0, 700.0, 24.0, 24.0)), pane),
            point(px(100.0), px(688.0))
        );

        // Near left pane edge (226 - 224 = 2 < 8): clamped to 8 px; near right pane edge: keeps raw pane-local X.
        assert_eq!(
            place_relocate_popover(Some(b(226.0, 140.0, 24.0, 24.0)), pane),
            point(px(8.0), px(128.0))
        );
        assert_eq!(
            place_relocate_popover(Some(b(960.0, 140.0, 24.0, 24.0)), pane),
            point(px(736.0), px(128.0))
        );

        // Trigger partially scrolled above pane top (40 - 40 + 4 = 4 < 8): clamped to 8 px top minimum.
        assert_eq!(
            place_relocate_popover(Some(b(324.0, 16.0, 24.0, 24.0)), pane),
            point(px(100.0), px(8.0))
        );

        // Clamped Up/Down stepping, Home/End jumps, long 20-choice list, and loading/empty no-ops.
        assert_eq!(step_relocate_choice(true, 3, 1, Some(1), false), None);
        assert_eq!(step_relocate_choice(false, 0, 0, Some(1), false), None);
        assert_eq!(step_relocate_choice(false, 3, 0, Some(-1), false), Some(0));
        assert_eq!(step_relocate_choice(false, 3, 0, Some(1), false), Some(1));
        assert_eq!(step_relocate_choice(false, 3, 2, Some(1), false), Some(2));
        assert_eq!(step_relocate_choice(false, 20, 14, None, false), Some(0));
        assert_eq!(step_relocate_choice(false, 20, 3, None, true), Some(19));
        assert_eq!(step_relocate_choice(false, 20, 19, Some(1), false), Some(19));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_relocate_popover_editor_keys() {
        use gpui::prelude::*;

        struct Host(Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                gpui::div().size_full().child(self.0.clone())
            }
        }

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            super::super::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let folder = PathBuf::from("Folder");
            let ed = crate::editor::state_tests::test_editor(
                folder.join("_目录.md"),
                "- [Missing](missing.md)\n- [Other](other.md)\n",
                cx,
            );
            ed.update(cx, |e, cx| {
                let mut info = FolderInfo::new(folder);
                info.status = LoadStatus::Ready;
                info.has_presented = true;
                info.unlisted_meta_loaded = true;
                let mut ix = IndexViewState::new();
                ix.folder = Some(info);
                e.index_view = Some(ix);
                sync_index_view(e, cx);
                let first_id = e
                    .index_view
                    .as_ref()
                    .and_then(|ix| ix.slots.iter().find_map(|s| match s {
                        IndexSlot::Entry(r) => Some(r.ix_id.clone()),
                        _ => None,
                    }))
                    .expect("entry row");
                let doc_rev = e.doc_rev();
                let ix = e.index_view.as_mut().unwrap();
                ix.focused_ix_id = Some(first_id);
                ix.relocate = Some(RelocateMenu {
                    entry_line: 0,
                    doc_rev,
                    orig_href: "missing.md".into(),
                    choices: (0..4)
                        .map(|i| RelocateChoice {
                            href: format!("cand{i}.md"),
                            label: format!("Candidate {i}"),
                        })
                        .collect(),
                    selected: 0,
                    bounds: Some(Bounds::new(point(px(140.0), px(100.0)), gpui::size(px(24.0), px(24.0)))),
                    loading: false,
                    request_id: 1,
                });
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| ed.update(cx, |e, cx| w.focus(&e.focus, cx)));

        let sel = |vcx: &mut gpui::VisualTestContext, ed: &Entity<Editor>| -> Option<usize> {
            vcx.update(|_, cx| ed.read(cx).index_view.as_ref()?.relocate.as_ref().map(|m| m.selected))
        };

        // Clamped Up/Down arrows and Home/End.
        vcx.simulate_keystrokes("up");
        assert_eq!(sel(vcx, &ed), Some(0));
        vcx.simulate_keystrokes("down down down down");
        assert_eq!(sel(vcx, &ed), Some(3));
        vcx.simulate_keystrokes("home");
        assert_eq!(sel(vcx, &ed), Some(0));
        vcx.simulate_keystrokes("end");
        assert_eq!(sel(vcx, &ed), Some(3));

        // Tab and Shift-Tab are trapped (no-op) while relocate popover is open.
        let focus_before = vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().unwrap();
            (ix.focused_ix_id.clone(), ix.focused_action)
        });
        vcx.simulate_keystrokes("tab");
        vcx.simulate_keystrokes("shift-tab");
        assert_eq!(sel(vcx, &ed), Some(3));
        assert_eq!(
            vcx.update(|_, cx| {
                let ix = ed.read(cx).index_view.as_ref().unwrap();
                (ix.focused_ix_id.clone(), ix.focused_action)
            }),
            focus_before
        );

        // Escape closes relocate popover and leaves focus on the index row.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert_eq!(sel(vcx, &ed), None);
        assert_eq!(
            vcx.update(|_, cx| ed.read(cx).index_view.as_ref().unwrap().focused_ix_id.clone()),
            focus_before.0
        );
    }

    #[test]
    fn pin_index_clamped_nav_and_prose_entry_boundaries() {
        let slots = vec![
            IndexSlot::Prose { block_ix: 0, space_above: 0.0 },
            IndexSlot::RunHeader {
                run_idx: 0,
                count: 2,
                expandable: false,
                any_open: false,
                show_add: false,
                block_ix: Some(1),
            },
            test_entry_slot("own:1", false, false, 1),
            test_entry_slot("own:2", false, false, 2),
            IndexSlot::RunFooter { run_idx: 0, is_edit: false, block_ix: Some(1) },
            IndexSlot::Prose { block_ix: 2, space_above: 8.0 },
        ];
        let nav = navigable_slots(&slots, false);
        assert_eq!(
            nav,
            vec![(2, "own:1".to_string()), (3, "own:2".to_string())]
        );
        // Clamps at top and bottom (never wraps).
        assert_eq!(step_nav_focus(&nav, Some("own:1"), -1), Some((2, "own:1".to_string())));
        assert_eq!(step_nav_focus(&nav, Some("own:2"), 1), Some((3, "own:2".to_string())));
        assert_eq!(step_nav_focus(&nav, Some("own:1"), 99), Some((3, "own:2".to_string())));
        assert_eq!(step_nav_focus(&nav, Some("own:2"), -99), Some((2, "own:1".to_string())));
        assert_eq!(step_nav_focus(&[], None, 1), None);
        assert_eq!(edge_nav_focus(&[], false), None);
        assert_eq!(edge_nav_focus(&[], true), None);

        // Entering from prose skips non-focusable Read header and footer, and stops at another prose block.
        assert_eq!(
            next_focusable_from_prose(&slots, 0, true, false),
            Some((2, "own:1".to_string()))
        );
        assert_eq!(
            next_focusable_from_prose(&slots, 5, false, false),
            Some((3, "own:2".to_string()))
        );
        let two_prose = vec![
            IndexSlot::Prose { block_ix: 0, space_above: 0.0 },
            IndexSlot::Prose { block_ix: 1, space_above: 8.0 },
        ];
        assert_eq!(next_focusable_from_prose(&two_prose, 0, true, false), None);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_index_live_order_visibility_keys_reveal_fold_anchor_and_indent() {
        use gpui::prelude::*;
        use gpui::size;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        struct Host(Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                gpui::div().size_full().child(self.0.clone())
            }
        }

        let dir = TempDir(
            std::env::temp_dir().join(format!("marklore-ix-live-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        let folder = dir.0.join("Folder");
        std::fs::create_dir_all(folder.join("Sub")).unwrap();

        let mut text = String::from(
            "Intro paragraph\n\n- [GroupA](a.md)\n  - [Child1](a1.md)\n    - [Leaf1](a1_sub.md)\n  - [Child2](a2.md)\n  - [Child3](a3.md)\n- [SubDir](Sub/)\n",
        );
        for (name, title) in [
            ("a.md", "GroupA"),
            ("a1.md", "Child1"),
            ("a1_sub.md", "Leaf1"),
            ("a2.md", "Child2"),
            ("a3.md", "Child3"),
            ("extra.md", "Extra Note"),
        ] {
            std::fs::write(folder.join(name), format!("# {title}\n")).unwrap();
        }
        std::fs::write(folder.join("Sub").join("s1.md"), "# SubOne\n").unwrap();
        std::fs::write(folder.join("Sub").join("s2.md"), "# SubTwo\n").unwrap();
        for n in 1..=15usize {
            text.push_str(&format!("- [Note{n:02}](n{n:02}.md)\n"));
            std::fs::write(folder.join(format!("n{n:02}.md")), format!("# Note{n:02}\n")).unwrap();
        }
        text.push_str("\nOutro paragraph\n");
        let index_path = folder.join("_目录.md");
        std::fs::write(&index_path, &text).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            super::super::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(move |_, cx| {
            let ed = crate::editor::state_tests::test_editor(index_path, &text, cx);
            ed.update(cx, |e, cx| {
                e.index_view = Some(IndexViewState::new());
                sync_index_view(e, cx);
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(900.0), px(260.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| ed.update(cx, |e, cx| w.focus(&e.focus, cx)));
        vcx.run_until_parked();

        // 1. Row order & default fold visibility (>12 root entries: GroupA and SubDir both start closed, unlisted tray closed).
        let (group_a_id, group_a_fk, subdir_id) = vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().unwrap();
            assert!(matches!(ix.slots.first(), Some(IndexSlot::Prose { block_ix: 0, .. })));
            assert!(matches!(ix.slots.get(1), Some(IndexSlot::RunHeader { count: 21, .. })));
            assert!(matches!(ix.slots.last(), Some(IndexSlot::Prose { .. })));
            let entries: Vec<(&str, usize, bool)> = ix
                .slots
                .iter()
                .filter_map(|s| match s {
                    IndexSlot::Entry(r) => Some((r.title.as_str(), r.level, r.closed)),
                    _ => None,
                })
                .collect();
            assert_eq!(entries.len(), 17);
            assert_eq!(entries[0], ("GroupA", 1, true));
            assert_eq!(entries[1], ("SubDir", 1, true));
            assert_eq!(entries[2], ("Note01", 1, false));
            assert_eq!(entries[16], ("Note15", 1, false));
            assert!(ix.slots.iter().any(|s| matches!(s, IndexSlot::UnlistedHeader { count: 1, open: false })));
            assert!(!ix.slots.iter().any(|s| matches!(s, IndexSlot::UnlistedItem { .. })));

            let ga = ix.slots.iter().find_map(|s| match s {
                IndexSlot::Entry(r) if r.title == "GroupA" => Some((r.ix_id.clone(), r.fold_key.clone())),
                _ => None,
            }).unwrap();
            let sd = ix.slots.iter().find_map(|s| match s {
                IndexSlot::Entry(r) if r.title == "SubDir" => Some(r.ix_id.clone()),
                _ => None,
            }).unwrap();
            (ga.0, ga.1, sd)
        });

        let focused = |vcx: &mut gpui::VisualTestContext, ed: &Entity<Editor>| -> Option<String> {
            vcx.update(|_, cx| ed.read(cx).index_view.as_ref()?.focused_ix_id.clone())
        };

        // 2. Prose -> Index crossing, Right/Left expand & parent/child traversal, and painted indentation per depth.
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some(group_a_id.clone()));

        // Expand GroupA -> enter Child1 -> expand Child1 -> enter Leaf1.
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        let child1_id = focused(vcx, &ed).expect("Child1 focused");
        assert_ne!(child1_id, group_a_id);
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        let leaf1_id = focused(vcx, &ed).expect("Leaf1 focused");
        assert_ne!(leaf1_id, child1_id);

        vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().unwrap();
            let child1_fk = ix.slots.iter().find_map(|s| match s {
                IndexSlot::Entry(r) if r.ix_id == child1_id => Some(r.fold_key.clone()),
                _ => None,
            }).unwrap();
            let b = ix.shot_bounds.borrow();
            let x1 = f32::from(b.rows.get(&group_a_id).expect("L1 row painted").origin.x);
            let x2 = f32::from(b.rows.get(&child1_id).expect("L2 row painted").origin.x);
            let x3 = f32::from(b.rows.get(&leaf1_id).expect("L3 row painted").origin.x);
            let step = crate::indexrow::indent_px(1);
            assert!(((x2 - x1) - step).abs() < 0.5);
            assert!(((x3 - x2) - step).abs() < 0.5);

            let tw1 = f32::from(b.twisties.get(&group_a_id).expect("L1 twisty painted").center().x);
            let tw2 = f32::from(b.twisties.get(&child1_id).expect("L2 twisty painted").center().x);
            // The guide stands clear of the next twisty.
            let rail = b.rails.get(&group_a_fk).expect("rail 0 painted");
            assert_eq!(rail.size.width, px(crate::shell_style::sidebar::GUIDE));
            assert!(rail.right() <= b.twisties[&child1_id].left());
            assert_eq!(b.twisties[&child1_id].size, gpui::size(px(21.0), px(26.0)));
            let half_guide = crate::shell_style::sidebar::GUIDE * 0.5;
            let r0 = f32::from(rail.right()) - half_guide;
            let r1 = f32::from(b.rails.get(&child1_fk).expect("rail 1 painted").right()) - half_guide;
            assert!((r0 - tw1).abs() <= 1.0, "rail 0 ({r0}) aligns under L1 twisty ({tw1})");
            assert!((r1 - tw2).abs() <= 1.0, "rail 1 ({r1}) aligns under L2 twisty ({tw2})");
            assert!(((r1 - r0) - step).abs() < 0.5);
        });

        // Left walks back: Leaf1 -> Child1 -> collapse Child1 -> GroupA -> collapse GroupA -> leading Prose.
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some(child1_id.clone()));
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some(child1_id));
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some(group_a_id.clone()));
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some(group_a_id.clone()));
        assert!(vcx.update(|_, cx| {
            !ed.read(cx).index_view.as_ref().unwrap().slots.iter().any(|s| matches!(s, IndexSlot::Entry(r) if r.level > 1))
        }));
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), None, "Left from closed top-level row lands in leading prose");

        // Subfolder expand/collapse visibility: re-enter GroupA -> Down to Sub -> Right loads & reveals SubOne/SubTwo -> Left collapses.
        vcx.simulate_keystrokes("down down");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some(subdir_id.clone()));
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().unwrap();
            ix.slots.iter().any(|s| matches!(s, IndexSlot::Entry(r) if r.title == "SubOne" && r.level == 2))
                && ix.slots.iter().any(|s| matches!(s, IndexSlot::Entry(r) if r.title == "SubTwo" && r.level == 2))
        }));
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| {
            !ed.read(cx).index_view.as_ref().unwrap().slots.iter().any(|s| matches!(s, IndexSlot::Entry(r) if r.title == "SubOne"))
        }));

        // 3. Off-screen reveal-into-view, End/Home, Unlisted tray expand, and trailing Prose crossing.
        vcx.simulate_keystrokes("end");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some("unlisted:header".to_string()));
        assert!(vcx.update(|_, cx| ed.read(cx).list.logical_scroll_top().item_ix > 5));

        // Open unlisted tray, step into unlisted item, cross into trailing prose, then Up back into unlisted item.
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some("unlisted:extra.md".to_string()));
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), None, "Down past last unlisted item lands in trailing prose");
        vcx.simulate_keystrokes("up");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some("unlisted:extra.md".to_string()));
        // Collapse unlisted tray again via Left -> header -> Left.
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some("unlisted:header".to_string()));
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();

        // Home reveals top entry; stepping Down to Note15 reveals Note15 inside the viewport.
        vcx.simulate_keystrokes("home");
        vcx.run_until_parked();
        assert_eq!(focused(vcx, &ed), Some(group_a_id));
        assert!(vcx.update(|_, cx| ed.read(cx).list.logical_scroll_top().item_ix <= 2));
        for _ in 0..16 {
            vcx.simulate_keystrokes("down");
        }
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let ix = e.index_view.as_ref().unwrap();
            let fid = ix.focused_ix_id.as_ref().expect("Note15 focused");
            let vp = e.list.viewport_bounds();
            let rb = ix.shot_bounds.borrow().rows.get(fid).copied().expect("Note15 painted in viewport");
            assert!(e.list.logical_scroll_top().item_ix > 5);
            assert!(rb.top() >= vp.top() - px(1.0) && rb.bottom() <= vp.bottom() + px(1.0));
        });

        // 4. Scroll anchoring when a fold opens above the viewport: scroll to Note10, then open GroupA above it.
        let (note10_slot, note10_id) = vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                let ix = e.index_view.as_ref().unwrap();
                let (slot_ix, id) = ix
                    .slots
                    .iter()
                    .enumerate()
                    .find_map(|(i, s)| match s {
                        IndexSlot::Entry(r) if r.title == "Note10" => Some((i, r.ix_id.clone())),
                        _ => None,
                    })
                    .unwrap();
                e.list.scroll_to(ListOffset { item_ix: slot_ix, offset_in_item: px(0.0) });
                cx.notify();
                (slot_ix, id)
            })
        });
        vcx.run_until_parked();
        let y_before = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.list.logical_scroll_top().item_ix, note10_slot);
            f32::from(
                e.index_view
                    .as_ref()
                    .unwrap()
                    .shot_bounds
                    .borrow()
                    .rows
                    .get(&note10_id)
                    .expect("Note10 painted at viewport top")
                    .origin.y,
            )
        });

        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                toggle_index_fold(e, &group_a_fk, true, None, cx);
                sync_index_view(e, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            // GroupA opened 3 direct children (Child1..Child3; Leaf1 stays closed inside Child1).
            let top = e.list.logical_scroll_top();
            assert_eq!(top.item_ix, note10_slot + 3);
            let ix = e.index_view.as_ref().unwrap();
            assert!(matches!(&ix.slots[top.item_ix], IndexSlot::Entry(r) if r.ix_id == note10_id));
            let y_after = f32::from(
                ix.shot_bounds
                    .borrow()
                    .rows
                    .get(&note10_id)
                    .expect("Note10 still painted")
                    .origin.y,
            );
            assert!(
                (y_after - y_before).abs() < 1.0,
                "Note10 y drifted when fold opened above viewport: before={y_before} after={y_after}"
            );
        });

        // 5. Edit-mode Tab crossing across RunHeader action cluster into first entry row, and clamping at top when no prose precedes.
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.modes.mode = crate::modes::Mode::Edit;
                sync_index_view(e, cx);
                let ix = e.index_view.as_mut().unwrap();
                ix.focused_ix_id = Some("header:0".to_string());
                ix.focused_action = None;
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| {
                let ix = ed.read(cx).index_view.as_ref().unwrap();
                (ix.focused_ix_id.clone(), ix.focused_action)
            }),
            (Some("header:0".to_string()), Some(1))
        );
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| {
                let ix = ed.read(cx).index_view.as_ref().unwrap();
                (ix.focused_ix_id.as_deref() == Some("own:2"), ix.focused_action)
            }),
            (true, None)
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn hover_excerpt_appears_on_cold_opened_index_without_clicking() {
        use gpui::prelude::*;
        use gpui::size;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        struct RestoreExcerpt(IndexExcerptMode);
        impl Drop for RestoreExcerpt {
            fn drop(&mut self) {
                let mut s = crate::settings::current();
                s.index_excerpt = self.0;
                crate::settings::set(s);
            }
        }
        struct Host(Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                gpui::div().size_full().child(self.0.clone())
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-ix-hover-cold-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        let folder = dir.0.join("LibraryRoot");
        std::fs::create_dir_all(&folder).unwrap();
        let text = "# LibraryRoot\n\n- [Alpha](Alpha.md)\n- [Beta](Beta.md)\n";
        std::fs::write(folder.join("Alpha.md"), "# Alpha\n\nAlpha note excerpt text.\n").unwrap();
        std::fs::write(folder.join("Beta.md"), "# Beta\n\nBeta note excerpt text.\n").unwrap();
        let index_path = folder.join("_目录.md");
        std::fs::write(&index_path, text).unwrap();

        let prev_mode = crate::settings::current().index_excerpt;
        let _restore = RestoreExcerpt(prev_mode);
        let mut cfg = crate::settings::current();
        cfg.index_excerpt = IndexExcerptMode::Hover;
        crate::settings::set(cfg);

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            super::super::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(move |_, cx| {
            let ed = crate::editor::state_tests::test_editor(index_path, text, cx);
            ed.update(cx, |e, cx| {
                e.index_view = Some(IndexViewState::new());
                sync_index_view(e, cx);
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(900.0), px(400.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());

        let (alpha_id, alpha_center) = vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().expect("index view");
            assert!(ix.list_gen >= 2, "cold load rebuilt list");
            let id = ix
                .slots
                .iter()
                .find_map(|s| match s {
                    IndexSlot::Entry(r) if r.title == "Alpha" => Some(r.ix_id.clone()),
                    _ => None,
                })
                .expect("Alpha row");
            let bounds = ix
                .shot_bounds
                .borrow()
                .rows
                .get(&id)
                .copied()
                .expect("Alpha row painted");
            (id, bounds.center())
        });

        assert!(
            vcx.debug_bounds("ix-hover-excerpt").is_none(),
            "no hover excerpt before moving pointer"
        );
        vcx.simulate_mouse_move(alpha_center, None, gpui::Modifiers::default());
        vcx.executor().advance_clock(
            crate::shell_style::motion::INDEX_EXCERPT_HOVER
                + crate::shell_style::motion::FAST,
        );
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().expect("index view");
            assert_eq!(
                ix.hover.borrow().hover_excerpt_ix_id.as_deref(),
                Some(alpha_id.as_str()),
                "hover timer armed excerpt for Alpha"
            );
        });
        assert!(
            vcx.debug_bounds("ix-hover-excerpt").is_some(),
            "hover excerpt overlay must paint on first hover without clicking"
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn row_half_under_toolbar_is_not_hovered_above_cover_and_clips_overlay_below_it() {
        use gpui::prelude::*;
        use gpui::{Modifiers, size};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        struct RestoreExcerpt(IndexExcerptMode);
        impl Drop for RestoreExcerpt {
            fn drop(&mut self) {
                let mut s = crate::settings::current();
                s.index_excerpt = self.0;
                crate::settings::set(s);
            }
        }
        struct Host(Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                gpui::div().size_full().child(self.0.clone())
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-ix-hover-cover-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        let folder = dir.0.join("LibraryRoot");
        std::fs::create_dir_all(&folder).unwrap();
        let mut text = String::from("# LibraryRoot\n\n");
        for i in 0..20 {
            let name = format!("N{i:02}");
            std::fs::write(
                folder.join(format!("{name}.md")),
                format!("# {name}\n\nExcerpt text for note {name}.\n"),
            )
            .unwrap();
            text.push_str(&format!("- [{name}]({name}.md)\n"));
        }
        let index_path = folder.join("_目录.md");
        std::fs::write(&index_path, &text).unwrap();

        let prev_mode = crate::settings::current().index_excerpt;
        let _restore = RestoreExcerpt(prev_mode);
        let mut cfg = crate::settings::current();
        cfg.index_excerpt = IndexExcerptMode::Hover;
        crate::settings::set(cfg);

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            super::super::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(move |_, cx| {
            let ed = crate::editor::state_tests::test_editor(index_path, &text, cx);
            ed.update(cx, |e, cx| {
                e.index_view = Some(IndexViewState::new());
                sync_index_view(e, cx);
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(1100.0), px(400.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx));
        });
        vcx.run_until_parked();

        // Scroll so row N02 straddles the bottom edge of toolbar_cover().
        let (target_id, row_bounds, raw_vp, cover) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let cover = e.toolbar_cover();
            assert!(cover > px(0.0), "edit mode toolbar_cover must be positive");
            let ix = e.index_view.as_ref().expect("index view");
            let id = ix
                .slots
                .iter()
                .find_map(|s| match s {
                    IndexSlot::Entry(r) if r.title == "N02" => Some(r.ix_id.clone()),
                    _ => None,
                })
                .expect("N02 row");
            let bounds = ix.shot_bounds.borrow().rows.get(&id).copied().expect("N02 painted");
            (id, bounds, e.list.viewport_bounds(), cover)
        });
        let uncovered_top = raw_vp.top() + cover;
        let shift = row_bounds.center().y - uncovered_top;
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_by(shift);
                cx.notify();
            });
            w.refresh();
        });
        vcx.run_until_parked();

        let (row_bounds, raw_vp, cover) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let ix = e.index_view.as_ref().expect("index view");
            let bounds = ix
                .shot_bounds
                .borrow()
                .rows
                .get(&target_id)
                .copied()
                .expect("N02 painted after scroll");
            (bounds, e.list.viewport_bounds(), e.toolbar_cover())
        });
        let uncovered_top = raw_vp.top() + cover;
        assert!(
            row_bounds.top() < uncovered_top && row_bounds.bottom() > uncovered_top,
            "expected N02 straddling toolbar cover: row={row_bounds:?} uncovered_top={uncovered_top:?}"
        );

        // Pointer in the covered top half (near the left edge, beside the centered toolbar pill).
        let covered_pt = point(row_bounds.left() + px(4.0), (row_bounds.top() + uncovered_top) * 0.5);
        vcx.simulate_mouse_move(covered_pt, None, Modifiers::default());
        vcx.executor().advance_clock(
            crate::shell_style::motion::INDEX_EXCERPT_HOVER + crate::shell_style::motion::FAST,
        );
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().expect("index view");
            assert_eq!(ix.hover.borrow().hover_row_ix_id, None, "covered half must not hover row");
            assert_eq!(
                ix.hover.borrow().hover_excerpt_ix_id,
                None,
                "covered half must not arm excerpt"
            );
        });
        assert!(
            vcx.debug_bounds("ix-hover-excerpt").is_none(),
            "covered half must not paint excerpt"
        );

        // Pointer in the visible bottom half below the toolbar cover.
        let visible_pt = point(row_bounds.left() + px(4.0), (uncovered_top + row_bounds.bottom()) * 0.5);
        vcx.simulate_mouse_move(visible_pt, None, Modifiers::default());
        vcx.executor().advance_clock(
            crate::shell_style::motion::INDEX_EXCERPT_HOVER + crate::shell_style::motion::FAST,
        );
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().expect("index view");
            assert_eq!(
                ix.hover.borrow().hover_excerpt_ix_id.as_deref(),
                Some(target_id.as_str()),
                "visible half must arm excerpt"
            );
        });
        assert!(
            vcx.debug_bounds("ix-hover-excerpt").is_some(),
            "visible half must paint excerpt"
        );
        let clip_bounds = vcx
            .debug_bounds("ix-hover-clip")
            .expect("index hover overlay clip bounds");
        assert!(
            f32::from(clip_bounds.top() - uncovered_top).abs() <= 1.0,
            "index hover clip top must exclude toolbar cover: clip={clip_bounds:?} uncovered_top={uncovered_top:?}"
        );

        // Moving back up into the covered half of the same row clears hover and excerpt.
        vcx.simulate_mouse_move(covered_pt, None, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().expect("index view");
            assert_eq!(ix.hover.borrow().hover_row_ix_id, None, "re-entering cover clears hover");
            assert_eq!(
                ix.hover.borrow().hover_excerpt_ix_id,
                None,
                "re-entering cover clears excerpt"
            );
        });
        assert!(
            vcx.debug_bounds("ix-hover-excerpt").is_none(),
            "excerpt must disappear when pointer moves under toolbar cover"
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn other_mouse_buttons_end_index_row_drag_without_dropping() {
        use gpui::prelude::*;
        use gpui::{Modifiers, MouseButton, size};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        struct Host(Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                gpui::div().size_full().child(self.0.clone())
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-ix-drag-cancel-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        let folder = dir.0.join("LibraryRoot");
        std::fs::create_dir_all(&folder).unwrap();
        let text = "# LibraryRoot\n\n- [Alpha](Alpha.md)\n- [Beta](Beta.md)\n";
        std::fs::write(folder.join("Alpha.md"), "# Alpha\n").unwrap();
        std::fs::write(folder.join("Beta.md"), "# Beta\n").unwrap();
        let index_path = folder.join("_目录.md");
        std::fs::write(&index_path, text).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            super::super::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(move |w, cx| {
            let ed = crate::editor::state_tests::test_editor(index_path, text, cx);
            ed.update(cx, |e, cx| {
                e.index_view = Some(IndexViewState::new());
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                sync_index_view(e, cx);
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(900.0), px(400.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());

        let row_bounds = |vcx: &mut gpui::VisualTestContext, title: &str| {
            vcx.update(|_, cx| {
                let ix = ed.read(cx).index_view.as_ref().expect("index view");
                let id = ix
                    .slots
                    .iter()
                    .find_map(|s| match s {
                        IndexSlot::Entry(r) if r.title == title => Some(r.ix_id.clone()),
                        _ => None,
                    })
                    .expect("row slot");
                ix.shot_bounds
                    .borrow()
                    .rows
                    .get(&id)
                    .copied()
                    .expect("row painted")
            })
        };
        let alpha_center = row_bounds(vcx, "Alpha").center();
        let beta_bounds = row_bounds(vcx, "Beta");
        let beta_drop = point(beta_bounds.center().x, beta_bounds.bottom() - px(2.0));

        // 1. Right click during a left drag ends the drag, opens the menu, and a left release drops nothing.
        vcx.simulate_mouse_down(alpha_center, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(beta_drop, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.is_moving_index_row());
            assert!(e.index_view.as_ref().and_then(|ix| ix.drag.as_ref()).and_then(|d| d.drop.as_ref()).is_some());
        });
        vcx.simulate_mouse_down(beta_drop, MouseButton::Right, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.index_view.as_ref().is_some_and(|ix| ix.drag.is_none()));
            assert!(e.ctx_menu.is_some());
            assert_eq!(e.note_text(), text);
        });
        vcx.simulate_mouse_up(beta_drop, MouseButton::Right, Modifiers::default());
        vcx.simulate_mouse_up(beta_drop, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                assert_eq!(e.note_text(), text);
                e.close_ctx_menu(false, w, cx);
            });
        });
        vcx.run_until_parked();

        // 2. Middle click during a left drag ends the drag without opening a menu or dropping.
        vcx.simulate_mouse_down(alpha_center, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(beta_drop, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| assert!(ed.read(cx).is_moving_index_row()));
        vcx.simulate_mouse_down(beta_drop, MouseButton::Middle, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.index_view.as_ref().is_some_and(|ix| ix.drag.is_none()));
            assert!(e.ctx_menu.is_none());
            assert_eq!(e.note_text(), text);
        });
        vcx.simulate_mouse_up(beta_drop, MouseButton::Middle, Modifiers::default());
        vcx.simulate_mouse_up(beta_drop, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| assert_eq!(ed.read(cx).note_text(), text));

        // 3. Control: an uninterrupted left drag drops Alpha after Beta.
        vcx.simulate_mouse_down(alpha_center, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(beta_drop, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(beta_drop, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert_ne!(ed.read(cx).note_text(), text);
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_replaced_index_document_keeps_its_rows_and_the_place_read() {
        use gpui::{Context, Entity, IntoElement, ListOffset, ParentElement as _, Styled as _, Window, px, size};
        use crate::editor::Editor;

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        struct Host(Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                gpui::div().size_full().child(self.0.clone())
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!("marklore-ix-replaced-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        let folder = dir.0.join("LibraryRoot");
        std::fs::create_dir_all(&folder).unwrap();
        let mut text = String::from("# LibraryRoot\n\n");
        for n in 0..60 {
            text.push_str(&format!("- [Note{n:02}](n{n:02}.md)\n"));
            std::fs::write(folder.join(format!("n{n:02}.md")), "text\n").unwrap();
        }
        let index_path = folder.join("_目录.md");
        std::fs::write(&index_path, &text).unwrap();
        let next = text.replace("[Note41]", "[Renamed]");

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, vcx) = cx.add_window_view(move |_, cx| {
            let ed = crate::editor::state_tests::test_editor(index_path, &text, cx);
            ed.update(cx, |e, cx| {
                e.index_view = Some(IndexViewState::new());
                sync_index_view(e, cx);
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(900.0), px(400.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());

        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(ListOffset { item_ix: 40, offset_in_item: px(0.0) });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                assert_eq!(e.list.logical_scroll_top().item_ix, 40);
                let anchor = e.nav_anchor(None);
                e.apply_document_text(next, false, cx);
                e.restore_nav_anchor_preserving_folds(&anchor, window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let ix = e.index_view.as_ref().unwrap();
            assert_eq!(e.list.item_count(), ix.slots.len());
            assert_eq!(e.list.logical_scroll_top().item_ix, 40);
            let renamed = ix
                .slots
                .iter()
                .find_map(|s| match s {
                    IndexSlot::Entry(r) if r.title == "Renamed" => Some(r.ix_id.clone()),
                    _ => None,
                })
                .expect("a row for the renamed entry");
            assert!(ix.shot_bounds.borrow().rows.contains_key(&renamed), "the row is drawn");
        });
    }
}
