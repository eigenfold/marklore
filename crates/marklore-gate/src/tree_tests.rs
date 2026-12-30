#[cfg(test)]
mod suite {
    use super::super::*;

    fn mk_entry(folder: &Path, name: &str, label: &str, directory: bool, depth: usize) -> Entry {
        Entry {
            path: folder.join(name),
            name: name.to_string(),
            label: label.to_string(),
            directory,
            depth,
            excerpt: None,
            page_count: None,
        }
    }

    #[test]
    fn clipped_titles_and_their_library_paths() {
        assert!(is_clipped(120.6, 120.0));
        assert!(!is_clipped(120.4, 120.0));
        assert!(!is_clipped(80.0, 120.0));
        let base = std::env::temp_dir().join("marklore-tree-paths");
        let root = base.join("notes").join("课程");
        assert_eq!(library_path(Some(&root), &root.join("线性代数.md")), "课程/线性代数.md");
        assert_eq!(library_path(Some(&root), &root.join("深层").join("a.md")), "课程/深层/a.md");
        assert_eq!(library_path(Some(&root), &root), "课程");
        assert_eq!(library_path(None, &base.join("elsewhere").join("b.md")), "b.md");
    }

    #[test]
    fn badges_can_clip_a_title_that_fits_the_dock_estimate() {
        let mut row = Row::new(mk_entry(Path::new("lib"), "a.md", "a", false, 0), 0);
        assert!(!title_needs_measure(&row, false, 80.0, 120.0));
        row.missing_count = 1;
        assert!(title_needs_measure(&row, false, 80.0, 120.0));
        row.missing_count = 0;
        row.closed_count = Some(12);
        assert!(title_needs_measure(&row, false, 80.0, 120.0));
        row.closed_count = None;
        row.entry.directory = true;
        assert!(title_needs_measure(&row, true, 80.0, 120.0));
        assert!(is_clipped(80.0, 72.0));
    }

    #[test]
    fn dock_width_clamps_and_snaps() {
        // 400 px at most, and 520 px left for reading beside the other dock.
        assert_eq!(width_max(1920.0, 224.0), 400.0);
        assert_eq!(width_max(1280.0, 224.0), 400.0);
        assert_eq!(width_max(1000.0, 188.0), 292.0);
        assert_eq!(width_max(760.0, 188.0), 180.0);
        // While dragging: free, except within 8 px of where the column starts to shrink.
        let snap = 1280.0 - 224.0 - 728.0;
        assert_eq!(snap, 328.0);
        assert_eq!(settle_width(301.0, snap, false, 400.0), 301.0);
        assert_eq!(settle_width(321.0, snap, false, 400.0), snap);
        assert_eq!(settle_width(335.0, snap, true, 400.0), snap);
        // On release: the 4 px grid, inside the bounds.
        assert_eq!(settle_width(301.0, snap, true, 400.0), 300.0);
        assert_eq!(settle_width(302.0, snap, true, 400.0), 304.0);
        assert_eq!(settle_width(120.0, snap, true, 400.0), 180.0);
        assert_eq!(settle_width(520.0, 900.0, true, 400.0), 400.0);
        assert_eq!(settle_width(240.0, 236.0, true, 292.0), 236.0);
    }

    #[test]
    fn folded_root_index_probe_handles_a_missing_parent() {
        let dir = std::env::temp_dir().join(format!("marklore-folded-root-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(probe_folder_index(&dir), None);

        std::fs::create_dir(&dir).unwrap();
        let index = dir.join("SUMMARY.md");
        std::fs::write(&index, "# Index\n\n- [Missing](missing.md)\n").unwrap();
        assert_eq!(probe_folder_index(&dir), Some(("SUMMARY.md".into(), 1)));
        assert_eq!(probe_folder_index(&index), None);
        // A large index is not scanned by the probe: its missing entries wait
        // for the folder's own listing.
        let mut large = String::from("# Index\n\n");
        while (large.len() as u64) <= marklore_core::library::LARGE_INDEX_BYTES {
            large.push_str("- [Missing page](missing-page.md)\n");
        }
        std::fs::write(&index, large).unwrap();
        assert_eq!(probe_folder_index(&dir), Some(("SUMMARY.md".into(), 0)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unlisted_separator_and_key_refusals_match_electron() {
        let dir = std::env::temp_dir().join(format!("marklore-tree-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("_目录.md"), "- [A](a.md)\n- [缺失](missing.md)\n").unwrap();
        std::fs::write(dir.join("a.md"), "# A\n").unwrap();
        std::fs::write(dir.join("unlisted.md"), "# U\n").unwrap();

        let (rows, _) = FolderRows::load(&dir, &dir, false).unwrap();
        assert_eq!(rows.index_missing, 1);
        assert!(rows.is_unlisted(&mk_entry(&dir, "unlisted.md", "U", false, 0)));
        assert!(rows.is_unlisted(&mk_entry(&dir, "sub", "sub", true, 0)));
        assert!(!rows.is_unlisted(&mk_entry(&dir, "a.md", "A", false, 0)));
        assert!(!rows.is_unlisted(&mk_entry(&dir, "_目录.md", "_目录.md", false, 0)));

        let folder_unindexed = FolderRows {
            entries: vec![
                mk_entry(&dir, "sub", "sub", true, 0),
                mk_entry(&dir, "a.md", "A", false, 0),
                mk_entry(&dir, "b.md", "B", false, 0),
            ],
            extra_notes: Vec::new(),
            listed: None,
            index_name: None,
            index_missing: 0,
            heading: None,
            child_indexes: HashMap::new(),
            listed_folders: HashSet::new(),
            links: FolderLinks::default(),
            unreadable: Vec::new(),
            cache_gen: 0,
        };
        let mut children = HashMap::new();
        children.insert(dir.clone(), rows);
        let mut built_closed = Vec::new();
        Tree::visit_folder(
            &dir,
            1,
            &HashSet::from([dir.clone()]),
            &HashSet::new(),
            &HashSet::new(),
            &children,
            &mut built_closed,
        );
        let summary_closed: Vec<(&str, bool, usize, bool)> = built_closed
            .iter()
            .map(|r| {
                (
                    if r.separator { r.entry.label.as_str() } else { r.entry.name.as_str() },
                    r.separator,
                    r.unlisted_count,
                    r.unlisted_open,
                )
            })
            .collect();
        assert_eq!(
            summary_closed,
            vec![
                ("a.md", false, 0, false),
                ("未列入目录", true, 2, false),
            ]
        );

        let mut built = Vec::new();
        Tree::visit_folder(
            &dir,
            1,
            &HashSet::from([dir.clone()]),
            &HashSet::new(),
            &HashSet::from([dir.clone()]),
            &children,
            &mut built,
        );
        let summary: Vec<(&str, bool)> = built
            .iter()
            .map(|r| (if r.separator { r.entry.label.as_str() } else { r.entry.name.as_str() }, r.separator))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("a.md", false),
                ("未列入目录", true),
                ("sub", false),
                ("unlisted.md", false),
            ]
        );
        assert!(built[1].unlisted_open);
        assert_eq!(built[1].unlisted_count, 2);

        let key_check = |selected: PathBuf, key: TreeKey, children_map: &HashMap<PathBuf, FolderRows>| -> Result<Option<TreeIndexRequest>, String> {
            // Exercise key_edit directly without GPUI App context.
            let folder = selected.parent().and_then(|p| children_map.get(p));
            let Some(folder) = folder else { return Ok(None) };
            let Some(at) = folder.entries.iter().position(|e| e.path == selected) else { return Ok(None) };
            let current = &folder.entries[at];
            if treeops::is_index_name(&current.name) || current.directory && !matches!(key, TreeKey::Shift { .. }) {
                return Ok(None);
            }
            if !folder.sortable(current) {
                return Err(format!("“{}”未列入目录，请先把它拖进目录", current.name));
            }
            let indexed = folder.listed.is_some();
            match key {
                TreeKey::Shift { .. } => Ok(None),
                TreeKey::Indent => {
                    let prev = folder.entries[..at].iter().rev().find(|e| e.depth == current.depth && folder.sortable(e));
                    if !indexed && prev.is_none_or(|e| e.directory) {
                        return Err("上面没有可作为上级的笔记".into());
                    }
                    Ok(None)
                }
                TreeKey::Outdent => {
                    if !indexed {
                        return Err("已在最上一层".into());
                    }
                    Ok(None)
                }
            }
        };

        for k in [TreeKey::Shift { up: true }, TreeKey::Shift { up: false }, TreeKey::Indent, TreeKey::Outdent] {
            assert_eq!(
                key_check(dir.join("unlisted.md"), k, &children).err().as_deref(),
                Some("“unlisted.md”未列入目录，请先把它拖进目录")
            );
        }
        assert_eq!(
            key_check(dir.join("sub"), TreeKey::Shift { up: true }, &children).err().as_deref(),
            Some("“sub”未列入目录，请先把它拖进目录")
        );

        let mut unindexed_map = HashMap::new();
        unindexed_map.insert(dir.clone(), folder_unindexed);
        assert_eq!(
            key_check(dir.join("a.md"), TreeKey::Indent, &unindexed_map).err().as_deref(),
            Some("上面没有可作为上级的笔记")
        );
        assert_eq!(
            key_check(dir.join("a.md"), TreeKey::Outdent, &unindexed_map).err().as_deref(),
            Some("已在最上一层")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn focus_folder_shows_children_from_depth_zero() {
        let dir = Path::new("lib/课程");
        let sub = dir.join("深层");
        let mut children = HashMap::new();
        children.insert(
            dir.to_path_buf(),
            FolderRows {
                entries: vec![
                    mk_entry(dir, "a.md", "A", false, 0),
                    mk_entry(dir, "b.md", "B", false, 1),
                    mk_entry(dir, "深层", "深层", true, 0),
                ],
                extra_notes: Vec::new(),
                listed: None,
                index_name: None,
                index_missing: 0,
                heading: None,
                child_indexes: HashMap::new(),
                listed_folders: HashSet::new(),
                links: FolderLinks::default(),
                unreadable: Vec::new(),
                cache_gen: 0,
            },
        );
        children.insert(
            sub.clone(),
            FolderRows {
                entries: vec![mk_entry(&sub, "c.md", "C", false, 0)],
                extra_notes: Vec::new(),
                listed: None,
                index_name: None,
                index_missing: 0,
                heading: None,
                child_indexes: HashMap::new(),
                listed_folders: HashSet::new(),
                links: FolderLinks::default(),
                unreadable: Vec::new(),
                cache_gen: 0,
            },
        );
        let mut rows = Vec::new();
        Tree::visit_folder(
            dir,
            0,
            &HashSet::from([sub]),
            &HashSet::new(),
            &HashSet::new(),
            &children,
            &mut rows,
        );
        let got: Vec<(&str, usize, bool)> = rows
            .iter()
            .map(|r| (r.entry.name.as_str(), r.depth, r.entry.directory))
            .collect();
        assert_eq!(
            got,
            vec![
                ("a.md", 0, false),
                ("b.md", 1, false),
                ("深层", 0, true),
                ("c.md", 1, false),
            ]
        );
    }

    #[test]
    fn keyboard_navigation_moves_expands_collapses_and_opens() {
        let dir = Path::new("lib");
        let mk_row = |name: &str, dir_flag: bool, depth: usize, has_pages: bool, sep: bool| Row {
            entry: mk_entry(dir, name, name, dir_flag, depth),
            depth,
            has_pages,
            sortable: !sep,
            input: false,
            index_name: None,
            missing_count: 0,
            closed_count: None,
            separator: sep,
            unlisted_count: if sep { 1 } else { 0 },
            unlisted_open: false,
        };
        let mut rows = vec![
            mk_row("课程", true, 0, false, false),
            mk_row("线性代数.md", false, 1, true, false),
            mk_row("秩.md", false, 2, false, false),
            mk_row("概率论.md", false, 1, false, false),
            mk_row("未列入目录", false, 1, false, true),
            mk_row("草稿.md", false, 1, false, false),
        ];
        rows[4].unlisted_open = true;
        let expanded_set = HashSet::from([dir.join("课程"), dir.join("线性代数.md")]);
        let is_exp = |r: &Row| {
            if r.separator { r.unlisted_open } else { expanded_set.contains(&r.entry.path) }
        };

        // Up/Down from None and clamping at ends.
        assert_eq!(plan_nav_key(&rows, None, NavKey::Down, is_exp), NavOutcome::MoveTo(0));
        assert_eq!(plan_nav_key(&rows, None, NavKey::Up, is_exp), NavOutcome::MoveTo(5));
        assert_eq!(plan_nav_key(&rows, Some(0), NavKey::Up, is_exp), NavOutcome::None);
        assert_eq!(plan_nav_key(&rows, Some(5), NavKey::Down, is_exp), NavOutcome::None);
        assert_eq!(plan_nav_key(&rows, Some(1), NavKey::Down, is_exp), NavOutcome::MoveTo(2));
        assert_eq!(plan_nav_key(&rows, Some(2), NavKey::Up, is_exp), NavOutcome::MoveTo(1));

        // Right expands closed or moves into first child when open.
        assert_eq!(plan_nav_key(&rows, Some(0), NavKey::Right, is_exp), NavOutcome::MoveTo(1));
        assert_eq!(plan_nav_key(&rows, Some(1), NavKey::Right, is_exp), NavOutcome::MoveTo(2));
        assert_eq!(plan_nav_key(&rows, Some(2), NavKey::Right, is_exp), NavOutcome::None);
        assert_eq!(plan_nav_key(&rows, Some(4), NavKey::Right, is_exp), NavOutcome::MoveTo(5));
        let collapsed_exp = |_: &Row| false;
        assert_eq!(plan_nav_key(&rows, Some(0), NavKey::Right, collapsed_exp), NavOutcome::Expand(0));
        assert_eq!(plan_nav_key(&rows, Some(1), NavKey::Right, collapsed_exp), NavOutcome::Expand(1));

        // Left collapses open or jumps to parent.
        assert_eq!(plan_nav_key(&rows, Some(0), NavKey::Left, is_exp), NavOutcome::Collapse(0));
        assert_eq!(plan_nav_key(&rows, Some(1), NavKey::Left, is_exp), NavOutcome::Collapse(1));
        assert_eq!(plan_nav_key(&rows, Some(2), NavKey::Left, is_exp), NavOutcome::MoveTo(1));
        assert_eq!(plan_nav_key(&rows, Some(3), NavKey::Left, is_exp), NavOutcome::MoveTo(0));
        assert_eq!(plan_nav_key(&rows, Some(4), NavKey::Left, is_exp), NavOutcome::Collapse(4));
        assert_eq!(plan_nav_key(&rows, Some(5), NavKey::Left, is_exp), NavOutcome::MoveTo(0));

        // Enter opens notes and toggles folders / unlisted.
        assert_eq!(plan_nav_key(&rows, Some(0), NavKey::Enter, is_exp), NavOutcome::Toggle(0));
        assert_eq!(plan_nav_key(&rows, Some(4), NavKey::Enter, is_exp), NavOutcome::Toggle(4));
        assert_eq!(plan_nav_key(&rows, Some(2), NavKey::Enter, is_exp), NavOutcome::OpenNote(2));
        assert_eq!(plan_nav_key(&rows, Some(2), NavKey::OpenNewTab, is_exp), NavOutcome::OpenNote(2));
        assert_eq!(plan_nav_key(&rows, Some(0), NavKey::OpenNewTab, is_exp), NavOutcome::None);
    }

    #[test]
    fn closed_counts_respect_cached_state_and_open_state() {
        let dir = Path::new("lib");
        let cached = vec![
            mk_entry(dir, "_目录.md", "目录", false, 0),
            mk_entry(dir, "a.md", "A", false, 0),
            mk_entry(dir, "a1.md", "A1", false, 1),
            mk_entry(dir, "a2.md", "A2", false, 1),
            mk_entry(dir, "b.md", "B", false, 0),
        ];
        // Collapsed folder with cached entries excludes _目录.md.
        assert_eq!(closed_folder_count(false, Some(&cached), Some(99)), Some(4));
        // Collapsed folder without cache uses pre-known page_count.
        assert_eq!(closed_folder_count(false, None, Some(3)), Some(3));
        // Unknown or zero count yields None (no extra disk read).
        assert_eq!(closed_folder_count(false, None, None), None);
        assert_eq!(closed_folder_count(false, None, Some(0)), None);
        assert_eq!(closed_folder_count(false, Some(&cached[..1]), None), None);
        // Open folder always hides count.
        assert_eq!(closed_folder_count(true, Some(&cached), Some(3)), None);

        // Parent note counts nested descendants only when folded.
        assert_eq!(closed_parent_note_count(true, &cached, 1), Some(2));
        assert_eq!(closed_parent_note_count(false, &cached, 1), None);
        assert_eq!(closed_parent_note_count(true, &cached, 4), None);
    }

    #[test]
    fn title_width_cache_reuses_and_invalidates() {
        let mut cache = TitleWidthCache::default();
        let fam_a = gpui::SharedString::from("Segoe UI");
        let fam_b = gpui::SharedString::from("Noto Sans SC");
        let label = gpui::SharedString::from("线性代数笔记");
        let mut calls = 0usize;

        let w1 = cache.width_or_measure(&fam_a, 13.0, 1.0, &label, || {
            calls += 1;
            120.0
        });
        let w2 = cache.width_or_measure(&fam_a, 13.0, 1.0, &label, || {
            calls += 1;
            999.0
        });
        assert_eq!((w1, w2, calls), (120.0, 120.0, 1));
        assert!(is_clipped(w2, 100.0));
        assert!(!is_clipped(w2, 140.0));

        // Font size change invalidates cached widths.
        let w3 = cache.width_or_measure(&fam_a, 15.0, 1.0, &label, || {
            calls += 1;
            138.0
        });
        assert_eq!((w3, calls), (138.0, 2));

        // Scale change invalidates cached widths.
        let w4 = cache.width_or_measure(&fam_a, 15.0, 2.0, &label, || {
            calls += 1;
            139.0
        });
        assert_eq!((w4, calls), (139.0, 3));

        // Font family change invalidates cached widths.
        let w5 = cache.width_or_measure(&fam_b, 15.0, 2.0, &label, || {
            calls += 1;
            142.0
        });
        assert_eq!((w5, calls), (142.0, 4));
    }

    #[test]
    fn out_of_order_relist_keeps_newer_listing() {
        let mk_rows = |folder: &Path, names: &[&str]| FolderRows {
            entries: names.iter().map(|n| mk_entry(folder, n, n, false, 0)).collect(),
            extra_notes: Vec::new(),
            listed: None,
            index_name: None,
            index_missing: 0,
            heading: None,
            child_indexes: HashMap::new(),
            listed_folders: HashSet::new(),
            links: FolderLinks::default(),
            unreadable: Vec::new(),
            cache_gen: 0,
        };
        let folder_a = PathBuf::from("lib/a");
        let folder_b = PathBuf::from("lib/b");
        let mut children = HashMap::new();
        let mut applied_gen = HashMap::new();
        let mut focused_folder = Some(folder_a.clone());

        // Reverse-order Ok completions: newer gen 2 finishes first, older gen 1 finishes second.
        let u2 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            2,
            Some(Ok((mk_rows(&folder_a, &["old.md", "new.md"]), treeops::CaseRecoveryReport::default()))),
        );
        assert!(u2.is_some());
        assert_eq!(u2.as_ref().unwrap().1, Some(2));
        let u1 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            1,
            Some(Ok((mk_rows(&folder_a, &["old.md"]), treeops::CaseRecoveryReport::default()))),
        );
        assert!(u1.is_none());
        let names_a: Vec<&str> = children[&folder_a].entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names_a, vec!["old.md", "new.md"]);
        assert_eq!(children[&folder_a].cache_gen, 2);

        // Newer confirmed absence (folder deleted, gen 4) is not resurrected by older Ok (gen 3).
        let u4 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            4,
            None,
        );
        assert_eq!(u4.as_ref().map(|u| u.1), Some(None));
        assert!(focused_folder.is_none());
        assert!(!children.contains_key(&folder_a));
        let u3 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            3,
            Some(Ok((mk_rows(&folder_a, &["stale.md"]), treeops::CaseRecoveryReport::default()))),
        );
        assert!(u3.is_none());
        assert!(!children.contains_key(&folder_a));

        // Newer Ok (gen 6) is not wiped by older confirmed absence (gen 5).
        focused_folder = Some(folder_a.clone());
        let u6 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            6,
            Some(Ok((mk_rows(&folder_a, &["fresh.md"]), treeops::CaseRecoveryReport::default()))),
        );
        assert_eq!(u6.as_ref().map(|u| u.1), Some(Some(6)));
        let u5 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            5,
            None,
        );
        assert!(u5.is_none());
        assert_eq!(focused_folder.as_ref(), Some(&folder_a));
        assert_eq!(children[&folder_a].cache_gen, 6);

        // Partial overlap across two folders: gen 8 covers [A], gen 7 covers [A, B].
        let u8_a = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            8,
            Some(Ok((mk_rows(&folder_a, &["a_new.md"]), treeops::CaseRecoveryReport::default()))),
        );
        let u7_a = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            7,
            Some(Ok((mk_rows(&folder_a, &["a_old.md"]), treeops::CaseRecoveryReport::default()))),
        );
        let u7_b = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_b.clone(),
            7,
            Some(Ok((mk_rows(&folder_b, &["b.md"]), treeops::CaseRecoveryReport::default()))),
        );
        assert_eq!(u8_a.as_ref().map(|u| u.1), Some(Some(8)));
        assert!(u7_a.is_none());
        assert_eq!(u7_b.as_ref().map(|u| u.1), Some(Some(7)));
        assert_eq!(children[&folder_a].cache_gen, 8);
        assert_eq!(children[&folder_a].entries[0].name, "a_new.md");
        assert_eq!(children[&folder_b].cache_gen, 7);
    }

    #[test]
    fn title_lookup_includes_extra_notes_and_matches_case_insensitively_on_windows() {
        let base = std::env::temp_dir().join("marklore-tree-title-lookup");
        let dir = PathBuf::from(base.join("Notes").join("Lib").to_string_lossy().replace('\\', "/"));
        let mut children = HashMap::new();
        children.insert(
            dir.clone(),
            FolderRows {
                entries: vec![mk_entry(&dir, "plain.md", "Plain Title", false, 0)],
                extra_notes: vec![mk_entry(&dir, "ExtraExt.markdown", "Markdown Extension Title", false, 0)],
                listed: None,
                index_name: None,
                index_missing: 0,
                heading: None,
                child_indexes: HashMap::new(),
                listed_folders: HashSet::new(),
                links: FolderLinks::default(),
                unreadable: Vec::new(),
                cache_gen: 0,
            },
        );
        assert_eq!(
            title_in_children(&children, &dir.join("ExtraExt.markdown")),
            Some("Markdown Extension Title")
        );
        if cfg!(windows) {
            let lower = PathBuf::from(base.to_string_lossy().to_lowercase()).join(r"notes\lib");
            assert_eq!(
                title_in_children(&children, &lower.join("extraext.markdown")),
                Some("Markdown Extension Title")
            );
            assert_eq!(
                title_in_children(&children, &lower.join("PLAIN.MD")),
                Some("Plain Title")
            );
        }
    }

    #[test]
    fn index_files_are_hidden_from_tree_rows() {
        let dir = std::env::temp_dir().join(format!("marklore-tree-hide-idx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nested = dir.join("Nested");
        let book = dir.join("Book");
        let plain = dir.join("Plain");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&book).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(
            dir.join("_目录.md"),
            "- [Intro](Intro.md)\n- [Nested](Nested/_目录.md)\n- [Book](Book/SUMMARY.md)\n- [Plain](Plain/)\n",
        )
        .unwrap();
        std::fs::write(dir.join("Intro.md"), "# Intro\n").unwrap();
        std::fs::write(dir.join("Unlisted.md"), "# Unlisted\n").unwrap();
        std::fs::write(nested.join("_目录.md"), "- [Child](Child.md)\n").unwrap();
        std::fs::write(nested.join("Child.md"), "# Child\n").unwrap();
        std::fs::write(book.join("SUMMARY.md"), "- [Chap1](Chap1.md)\n").unwrap();
        std::fs::write(book.join("Chap1.md"), "# Chap 1\n").unwrap();
        std::fs::write(plain.join("Alpha.md"), "# Alpha\n").unwrap();

        let mut children = HashMap::new();
        for folder in [&dir, &nested, &book, &plain] {
            let (loaded, _) = FolderRows::load(&dir, folder, false).unwrap();
            children.insert(folder.clone(), loaded);
        }
        let expanded = HashSet::from([dir.clone(), nested.clone(), book.clone()]);
        let mut rows = Vec::new();
        Tree::visit_folder(&dir, 1, &expanded, &HashSet::new(), &HashSet::new(), &children, &mut rows);

        let got: Vec<(&str, usize, bool)> = rows
            .iter()
            .map(|r| (if r.separator { r.entry.label.as_str() } else { r.entry.name.as_str() }, r.depth, r.separator))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Intro.md", 1, false),
                ("Nested", 1, false),
                ("Child.md", 2, false),
                ("Book", 1, false),
                ("Chap1.md", 2, false),
                ("Plain", 1, false),
                ("未列入目录", 1, true),
            ]
        );
        assert!(rows.iter().all(|r| !treeops::is_index_name(&r.entry.name)));
        assert_eq!(rows.iter().find(|r| r.entry.name == "Plain").and_then(|r| r.closed_count), Some(1));
        assert_eq!(rows.iter().find(|r| r.separator).map(|r| r.unlisted_count), Some(1));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_rows_show_their_own_index_heading_in_disk_name_order() {
        let dir = std::env::temp_dir().join(format!("marklore-tree-folder-heading-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (name, index) in [
            ("a", Some("# Zebra\n\n- [N](n.md)\n")),
            ("b", Some("---\ntitle: x\n---\n# Aardvark\n")),
            ("c", Some("#\n\n- [N](n.md)\n")),
            ("d", None),
        ] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            if let Some(index) = index {
                std::fs::write(dir.join(name).join("_目录.md"), index).unwrap();
            }
        }
        let rows_of = |dir: &Path| {
            let (loaded, _) = FolderRows::load(dir, dir, false).unwrap();
            let children = HashMap::from([(dir.to_path_buf(), loaded)]);
            let mut rows = Vec::new();
            Tree::visit_folder(dir, 1, &HashSet::new(), &HashSet::new(), &HashSet::new(), &children, &mut rows);
            rows.iter()
                .filter(|r| !r.separator)
                .map(|r| (r.entry.name.clone(), r.entry.label.clone()))
                .collect::<Vec<_>>()
        };
        let pairs = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        // No index above: disk-name order, whatever the headings say.
        assert_eq!(rows_of(&dir), pairs(&[("a", "Zebra"), ("b", "Aardvark"), ("c", "c"), ("d", "d")]));
        // The parent index's entry text names its entry, not the folder.
        std::fs::write(dir.join("_目录.md"), "# Root\n\n- [Entry B](b/)\n- [Entry A](a/_目录.md)\n").unwrap();
        let (loaded, _) = FolderRows::load(&dir, &dir, false).unwrap();
        assert_eq!(loaded.heading.as_deref(), Some("Root"));
        let got = rows_of(&dir);
        assert_eq!(&got[..2], &pairs(&[("b", "Aardvark"), ("a", "Zebra")])[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_missing_count_and_index_name_work_expanded_and_collapsed() {
        let dir = std::env::temp_dir().join(format!("marklore-tree-folder-idx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nested = dir.join("Nested");
        let book = dir.join("Book");
        let plain = dir.join("Plain");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&book).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(dir.join("_目录.md"), "- [GoneRoot](gone.md)\n- [Nested](Nested/)\n- [Book](Book/)\n- [Plain](Plain/)\n").unwrap();
        std::fs::write(nested.join("_目录.md"), "- [Child](Child.md)\n- [Missing1](m1.md)\n- [Missing2](m2.md)\n").unwrap();
        std::fs::write(nested.join("Child.md"), "# Child\n").unwrap();
        std::fs::write(book.join("SUMMARY.md"), "- [Lost](lost.md)\n- [Chap](Chap.md)\n").unwrap();
        std::fs::write(book.join("Chap.md"), "# Chap\n").unwrap();
        std::fs::write(plain.join("Alpha.md"), "# Alpha\n").unwrap();

        let (root_rows, _) = FolderRows::load(&dir, &dir, false).unwrap();
        assert_eq!(root_rows.index_name.as_deref(), Some("_目录.md"));
        assert_eq!(root_rows.index_missing, 1);
        assert_eq!(root_rows.child_indexes.get(&nested), Some(&("_目录.md".to_string(), 2)));
        assert_eq!(root_rows.child_indexes.get(&book), Some(&("SUMMARY.md".to_string(), 1)));
        assert!(!root_rows.child_indexes.contains_key(&plain));
        // The root index lists all three folders; Nested's own index lists none.
        assert_eq!(root_rows.listed_folders, HashSet::from([nested.clone(), book.clone(), plain.clone()]));
        let (nested_rows, _) = FolderRows::load(&dir, &nested, false).unwrap();
        assert!(nested_rows.listed_folders.is_empty());

        // Both collapsed (only root loaded) and expanded preserve folder index metadata.
        let mut children_collapsed = HashMap::new();
        children_collapsed.insert(dir.clone(), root_rows);
        let mut rows_collapsed = Vec::new();
        Tree::visit_folder(&dir, 1, &HashSet::new(), &HashSet::new(), &HashSet::new(), &children_collapsed, &mut rows_collapsed);
        let row_nested = rows_collapsed.iter().find(|r| r.entry.name == "Nested").unwrap();
        assert_eq!(row_nested.index_name.as_deref(), Some("_目录.md"));
        assert_eq!(row_nested.missing_count, 2);
        let row_book = rows_collapsed.iter().find(|r| r.entry.name == "Book").unwrap();
        assert_eq!(row_book.index_name.as_deref(), Some("SUMMARY.md"));
        assert_eq!(row_book.missing_count, 1);
        let row_plain = rows_collapsed.iter().find(|r| r.entry.name == "Plain").unwrap();
        assert_eq!(row_plain.index_name, None);
        assert_eq!(row_plain.missing_count, 0);

        let (nested_rows, _) = FolderRows::load(&dir, &nested, false).unwrap();
        children_collapsed.insert(nested.clone(), nested_rows);
        let mut rows_expanded = Vec::new();
        Tree::visit_folder(&dir, 1, &HashSet::from([nested]), &HashSet::new(), &HashSet::new(), &children_collapsed, &mut rows_expanded);
        let row_nested_exp = rows_expanded.iter().find(|r| r.entry.name == "Nested").unwrap();
        assert_eq!(row_nested_exp.index_name.as_deref(), Some("_目录.md"));
        assert_eq!(row_nested_exp.missing_count, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_row_path_and_index_button_helpers_cover_variants() {
        assert_eq!(tree_row_path(Path::new("lib/Nested/_目录.md")), Path::new("lib/Nested"));
        assert_eq!(tree_row_path(Path::new("lib/Book/SUMMARY.md")), Path::new("lib/Book"));
        assert_eq!(tree_row_path(Path::new("lib/Nested/Child.md")), Path::new("lib/Nested/Child.md"));
        assert_eq!(tree_row_path(Path::new("lib/Nested")), Path::new("lib/Nested"));

        assert_eq!(folder_index_button_label(Some("_目录.md"), true, true, false).as_deref(), Some("打开目录（_目录.md）"));
        assert_eq!(folder_index_button_label(Some("SUMMARY.md"), true, false, false).as_deref(), Some("打开目录（SUMMARY.md）"));
        assert_eq!(folder_index_button_label(None, true, true, false).as_deref(), Some("打开目录"));
        assert_eq!(folder_index_button_label(None, true, true, true), None);
        assert_eq!(folder_index_button_label(None, true, false, false), None);
        assert_eq!(folder_index_button_label(Some("_目录.md"), false, false, false), None);

        let ks = |key: &'static str| gpui::Keystroke::parse(key).unwrap();
        assert_eq!(plan_index_btn_key(false, true, &ks("tab")), IndexBtnKeyAction::FocusBtn);
        assert_eq!(plan_index_btn_key(false, false, &ks("tab")), IndexBtnKeyAction::Pass);
        assert_eq!(plan_index_btn_key(true, true, &ks("tab")), IndexBtnKeyAction::BlurLeave);
        assert_eq!(plan_index_btn_key(true, true, &ks("shift-tab")), IndexBtnKeyAction::UnfocusBtn);
        assert_eq!(plan_index_btn_key(false, true, &ks("shift-tab")), IndexBtnKeyAction::Pass);
        assert_eq!(plan_index_btn_key(true, true, &ks("escape")), IndexBtnKeyAction::UnfocusBtn);
        assert_eq!(plan_index_btn_key(true, true, &ks("enter")), IndexBtnKeyAction::Open);
        assert_eq!(plan_index_btn_key(true, true, &ks("space")), IndexBtnKeyAction::Open);
        assert_eq!(plan_index_btn_key(false, true, &ks("ctrl-enter")), IndexBtnKeyAction::Open);
        assert_eq!(plan_index_btn_key(false, false, &ks("ctrl-enter")), IndexBtnKeyAction::Pass);
    }

    #[test]
    fn tree_click_guard_drops_click_after_root_removed() {
        let base = std::env::temp_dir().join("marklore-tree-click-guard");
        let lib_a = base.join("LibA");
        let lib_b = base.join("LibB");
        let sub_a = lib_a.join("Sub");
        let note_a = sub_a.join("Note.md");
        let note_b = lib_b.join("Other.md");

        assert_eq!(classify_tree_click(None, &note_a, false, false), TreeRowClick::Drop);

        let mut roots = LibraryRoots::default();
        roots.add(lib_a.clone());
        roots.add(lib_b.clone());
        assert_eq!(classify_tree_click(Some((&roots, None)), &lib_a, true, true), TreeRowClick::ToggleTop);
        assert_eq!(classify_tree_click(Some((&roots, None)), &sub_a, false, true), TreeRowClick::ToggleChild);
        assert_eq!(classify_tree_click(Some((&roots, None)), &note_a, false, false), TreeRowClick::OpenNote);

        assert!(roots.remove(&lib_a));
        assert_eq!(classify_tree_click(Some((&roots, None)), &lib_a, true, true), TreeRowClick::Drop);
        assert_eq!(classify_tree_click(Some((&roots, None)), &sub_a, false, true), TreeRowClick::Drop);
        assert_eq!(classify_tree_click(Some((&roots, None)), &note_a, false, false), TreeRowClick::Drop);
        assert_eq!(classify_tree_click(Some((&roots, None)), &note_b, false, false), TreeRowClick::OpenNote);
    }

    #[test]
    fn the_key_for_one_folder_is_known_with_shift_used_up_or_not() {
        for (key, wanted) in [("ctrl-shift-.", true), ("ctrl->", true), ("ctrl-.", false), ("ctrl-alt-shift-.", false)] {
            let mut stroke = gpui::Keystroke::parse(key).unwrap();
            if cfg!(target_os = "macos") {
                std::mem::swap(&mut stroke.modifiers.control, &mut stroke.modifiers.platform);
            }
            assert_eq!(tree_keys::shows_only_folder(&stroke), wanted, "{key}");
        }
        assert!(!tree_keys::shows_only_folder(&gpui::Keystroke::parse(">").unwrap()));
    }

    #[test]
    fn empty_tree_key_plan_routes_tab_and_vertical_arrows() {
        let ks = |key: &'static str| gpui::Keystroke::parse(key).unwrap();
        assert_eq!(tree_keys::plan_empty_tree_key(&ks("tab")), tree_keys::EmptyTreeKeyPlan::FocusFirst);
        assert_eq!(tree_keys::plan_empty_tree_key(&ks("down")), tree_keys::EmptyTreeKeyPlan::FocusFirst);
        assert_eq!(tree_keys::plan_empty_tree_key(&ks("up")), tree_keys::EmptyTreeKeyPlan::FocusLast);
        assert_eq!(tree_keys::plan_empty_tree_key(&ks("shift-tab")), tree_keys::EmptyTreeKeyPlan::PrevStop);
        assert_eq!(tree_keys::plan_empty_tree_key(&ks("ctrl-tab")), tree_keys::EmptyTreeKeyPlan::Pass);
        assert_eq!(tree_keys::plan_empty_tree_key(&ks("enter")), tree_keys::EmptyTreeKeyPlan::Pass);
    }

    #[test]
    fn empty_tree_buttons_ring_only_the_focused_one_after_keyboard_input() {
        assert_eq!(tree_keys::empty_button_rings(true, [true, false]), [true, false]);
        assert_eq!(tree_keys::empty_button_rings(true, [false, true]), [false, true]);
        assert_eq!(tree_keys::empty_button_rings(false, [true, false]), [false, false]);
        assert_eq!(tree_keys::empty_button_rings(true, [false, false]), [false, false]);
        // The buttons draw the shared `focus::ring`, not GPUI's edge fallback.
        // A Windows checkout may turn the source into CRLF.
        let src = include_str!("tree_keys.rs").replace("\r\n", "\n");
        let body = &src[src.find("fn render_empty_placeholder").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        assert!(body.contains("focus::ring(radius::SM, focus::Kind::Button)"));
        assert!(!body.contains(".focus_visible("));
        assert!(!body.contains(".border_1()"));
    }

    #[test]
    fn tree_row_menu_anchor_prefers_row_bounds_and_falls_back_to_list() {
        let list = gpui::Bounds::new(gpui::point(px(12.0), px(48.0)), gpui::size(px(200.0), px(500.0)));
        let row = gpui::Bounds::new(gpui::point(px(20.0), px(120.0)), gpui::size(px(180.0), px(28.0)));
        assert_eq!(
            tree_keys::tree_row_menu_anchor(Some(row), list),
            crate::ctxmenu::anchor_point_for_bounds(row)
        );
        assert_eq!(
            tree_keys::tree_row_menu_anchor(None, list),
            gpui::point(px(20.0), px(56.0))
        );
        let empty_row = gpui::Bounds::new(gpui::point(px(0.0), px(0.0)), gpui::size(px(0.0), px(0.0)));
        assert_eq!(
            tree_keys::tree_row_menu_anchor(Some(empty_row), list),
            gpui::point(px(20.0), px(56.0))
        );
    }

    #[test]
    fn tree_list_snapshot_tracks_row_revision_and_focus_changes() {
        let s0 = tree_view::test_snapshot(1, false, false);
        let s1 = tree_view::test_snapshot(1, false, false);
        let s_rev = tree_view::test_snapshot(2, false, false);
        let s_focus = tree_view::test_snapshot(1, true, false);
        let s_kb = tree_view::test_snapshot(1, false, true);
        assert!(s0 == s1);
        assert!(s0 != s_rev);
        assert!(s0 != s_focus);
        // Switching between mouse and keyboard redraws the cached list, so
        // the focus ring appears and disappears with the input modality.
        assert!(s0 != s_kb);
    }

    #[test]
    fn tree_row_focus_ring_shows_only_after_keyboard_input() {
        // (selected, current, focused, keyboard) -> (1 px accent edge, ring)
        // Keyboard focus: the focus::ring row box, no extra edge.
        assert_eq!(tree_view::row_focus_look(true, false, true, true), (false, true));
        assert_eq!(tree_view::row_focus_look(true, true, true, true), (false, true));
        // A mouse click focuses the tree too, but draws no ring: the selected
        // row keeps its 1 px edge, the open note none.
        assert_eq!(tree_view::row_focus_look(true, false, true, false), (true, false));
        assert_eq!(tree_view::row_focus_look(true, true, true, false), (false, false));
        // Tree not focused: selection edge only.
        assert_eq!(tree_view::row_focus_look(true, false, false, true), (true, false));
        assert_eq!(tree_view::row_focus_look(false, false, false, true), (false, false));
    }

    #[test]
    fn an_index_edit_in_a_folded_top_folder_probes_its_heading_again() {
        // #T302: the root's own index edited, under the spelling the watcher
        // reports. The folded root is probed again (its heading is its
        // label), under the spelling it is configured with.
        use crate::watch::{Action, Batch, Change};
        let (lib, out) = (PathBuf::from("/Lib"), PathBuf::from("/Out"));
        let batch = Batch { changes: vec![Change { path: PathBuf::from("/lib/_目录.md"), action: Action::Modified }], ..Default::default() };
        let plan = crate::extsync::plan(&batch, std::slice::from_ref(&lib), &[]);
        let relist: Vec<PathBuf> = plan.relist.into_iter().collect();
        assert_eq!(relist, vec![PathBuf::from("/lib")]);
        let tops = vec![(lib.clone(), true), (out.clone(), true)];
        let mut children = HashMap::new();
        assert_eq!(relist_targets_in(&children, &HashSet::new(), &tops, Some(relist.clone())), (vec![], vec![lib.clone()]));
        // The folder outside the library too.
        assert_eq!(relist_targets_in(&children, &HashSet::new(), &tops, Some(vec![PathBuf::from("/out")])), (vec![], vec![out.clone()]));
        // Open, not listed and no listing under way: nothing to read again.
        let open = vec![(lib.clone(), false)];
        assert_eq!(relist_targets_in(&children, &HashSet::new(), &open, Some(relist.clone())), (vec![], vec![]));
        // Listed (folded after it was opened): listed again.
        children.insert(lib.clone(), FolderRows::default());
        assert_eq!(relist_targets_in(&children, &HashSet::new(), &tops, Some(relist)), (vec![lib.clone()], vec![]));
        // Everything: the folded top folders not listed are probed.
        assert_eq!(relist_targets_in(&children, &HashSet::new(), &tops, None), (vec![lib], vec![out]));
    }

    #[test]
    fn a_folder_whose_first_listing_is_under_way_is_listed_again() {
        // Review folders6 #2: A's first listing has read A/SUMMARY.md when
        // another program edits it. The edit asks A to be listed again (an
        // index edit lists its own folder), and so does a rescan: the
        // listing under way may hold the old index.
        let (lib, a, b) = (PathBuf::from("/lib"), PathBuf::from("/lib/A"), PathBuf::from("/lib/B"));
        let mut children = HashMap::new();
        children.insert(lib.clone(), FolderRows::default());
        let loading = HashSet::from([a.clone()]);
        let tops = vec![(lib.clone(), false)];
        assert_eq!(relist_targets_in(&children, &loading, &tops, Some(vec![PathBuf::from("/LIB/a")])), (vec![a.clone()], vec![]));
        // A folder neither listed nor being listed lists its parent again.
        assert_eq!(relist_targets_in(&children, &loading, &tops, Some(vec![b])), (vec![lib.clone()], vec![]));
        let (mut listed, folded) = relist_targets_in(&children, &loading, &tops, None);
        listed.sort();
        assert_eq!((listed, folded), (vec![lib, a], vec![]));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn quiet_refresh_drops_missing_focused_folder_without_toast() {
        // #T362: a quiet refresh finds a deleted focused folder off the UI
        // thread, drops focus cleanly, and shows no error toast.
        let dir = std::env::temp_dir().join(format!("marklore-tree-quiet-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let sub = lib.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.md"), "# A\n").unwrap();

        let lib_canon = lib.canonicalize().unwrap_or(lib.clone());
        let sub_canon = sub.canonicalize().unwrap_or(sub.clone());
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![lib_canon]), false);
        shell
            .update(&mut cx, |s, _, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.focused_folder = Some(sub_canon.clone());
                tree.fetch(sub_canon.clone(), cx);
            })
            .unwrap();
        cx.run_until_parked();

        std::fs::remove_dir_all(&sub_canon).unwrap();
        shell
            .update(&mut cx, |s, _, cx| {
                s.toast = None;
                s.tree.as_mut().unwrap().refresh_all(cx);
            })
            .unwrap();
        cx.run_until_parked();

        shell
            .update(&mut cx, |s, _, _| {
                assert_eq!(s.tree.as_ref().unwrap().focused_folder, None);
                assert!(s.toast.is_none(), "quiet refresh should not toast on missing focused folder");
            })
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(all(unix, feature = "shot"))]
    #[test]
    fn quiet_refresh_preserves_focused_folder_on_permission_error() {
        // Review folders7 #7 (#T368): a metadata error other than confirmed
        // absence (e.g. PermissionDenied on an ancestor) must not make quiet
        // refresh silently drop `focused_folder`.
        use std::os::unix::fs::PermissionsExt;
        struct RestorePerms(PathBuf);
        impl Drop for RestorePerms {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let dir = std::env::temp_dir().join(format!("marklore-tree-quiet-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let locked = lib.join("locked");
        let sub = locked.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.md"), "# A\n").unwrap();

        let lib_canon = lib.canonicalize().unwrap_or(lib.clone());
        let locked_canon = locked.canonicalize().unwrap_or(locked.clone());
        let sub_canon = sub.canonicalize().unwrap_or(sub.clone());
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![lib_canon]), false);
        shell
            .update(&mut cx, |s, _, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.focused_folder = Some(sub_canon.clone());
                tree.fetch(sub_canon.clone(), cx);
            })
            .unwrap();
        cx.run_until_parked();

        std::fs::set_permissions(&locked_canon, std::fs::Permissions::from_mode(0o000)).unwrap();
        let _guard = RestorePerms(locked_canon.clone());
        // Verify the OS actually denies metadata traversal (non-root user).
        if std::fs::symlink_metadata(&sub_canon).is_ok() {
            drop(_guard);
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        shell
            .update(&mut cx, |s, _, cx| {
                s.tree.as_mut().unwrap().refresh_all(cx);
            })
            .unwrap();
        cx.run_until_parked();

        let focused = shell
            .update(&mut cx, |s, _, _| s.tree.as_ref().unwrap().focused_folder.clone())
            .unwrap();
        drop(_guard);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(focused, Some(sub_canon), "transient/permission error must not drop focused_folder");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn outside_watched_folders_respects_cap_and_excludes_library_roots() {
        // Review folders8 #1 & #9 (#T368): outside watch selection stops once
        // the cap fills and excludes folders already covered by a library root.
        let dir = std::env::temp_dir().join(format!("marklore-tree-outside-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let parent = dir.join("parent");
        let root_inside = parent.join("libroot");
        std::fs::create_dir_all(&root_inside).unwrap();
        std::fs::write(root_inside.join("SUMMARY.md"), "# Root\n").unwrap();
        for i in 0..6 {
            let sub = parent.join(format!("sub{i}"));
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("SUMMARY.md"), format!("# Sub {i}\n")).unwrap();
        }
        let note = parent.join("note.md");
        std::fs::write(&note, "# Note\n").unwrap();

        let parent_canon = parent.canonicalize().unwrap_or(parent.clone());
        let root_canon = root_inside.canonicalize().unwrap_or(root_inside.clone());
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![root_canon.clone()]),
            false,
        );
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![note.clone()], w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        let (capped, all) = shell
            .update(&mut cx, |s, _, _| {
                let tree = s.tree.as_mut().unwrap();
                let covered = crate::extsync::library_watch_coverage(std::slice::from_ref(&root_canon));
                let capped = tree.outside_watched_folders(&parent_canon, 3, &covered);
                let all = tree.outside_watched_folders(&parent_canon, 32, &covered);
                // Leave only the outside listing so the cap is reached in the fallback scan.
                tree.rows.clear();
                tree.children.retain(|folder, _| marklore_core::backlinks::same_path(folder, &parent_canon));
                let mut visited = 0;
                let fallback = tree.outside_watched_folders(&parent_canon, 3, |p| {
                    visited += 1;
                    covered(p)
                });
                assert_eq!(fallback.len(), 3);
                assert_eq!(visited, 4, "should visit the excluded root and three admitted candidates");
                (capped, all)
            })
            .unwrap();
        assert_eq!(capped.len(), 3, "watch selection must stop at cap: {capped:?}");
        assert!(
            !all.iter().any(|p| marklore_core::backlinks::same_path(p, &root_canon)),
            "library root under outside folder must be excluded from outside watches: {all:?}"
        );
        assert_eq!(all.len(), 6, "all non-root badge subfolders should be included: {all:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pin_tree_row_order_visibility_and_nav_across_depths_and_unlisted() {
        let dir = std::env::temp_dir().join(format!(
            "marklore-tree-pin-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let root_a = dir.join("RootA");
        let root_b = dir.join("RootB");
        let sub = root_a.join("Sub");
        let unl_dir = sub.join("UnlDir");
        std::fs::create_dir_all(&unl_dir).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();

        std::fs::write(
            root_a.join("_目录.md"),
            "- [Parent](parent.md)\n  - [Mid](mid.md)\n    - [Leaf](leaf.md)\n- [Sub](Sub/)\n- [Plain](plain.md)\n",
        )
        .unwrap();
        for (p, body) in [
            (root_a.join("parent.md"), "# Parent\n"),
            (root_a.join("mid.md"), "# Mid\n"),
            (root_a.join("leaf.md"), "# Leaf\n"),
            (root_a.join("plain.md"), "# Plain\n"),
            (root_a.join("draft.md"), "# Draft\n"),
            (sub.join("SUMMARY.md"), "- [SubNote](sub_note.md)\n- [Missing](gone.md)\n"),
            (sub.join("sub_note.md"), "# SubNote\n"),
            (sub.join("sub_unlisted.md"), "# SubUnlisted\n"),
            (unl_dir.join("deep_unl.md"), "# DeepUnl\n"),
            (root_b.join("only.md"), "# Only\n"),
        ] {
            std::fs::write(p, body).unwrap();
        }

        let mut children = HashMap::new();
        for folder in [&root_a, &sub, &unl_dir, &root_b] {
            let root = if folder.starts_with(&root_b) { &root_b } else { &root_a };
            let (loaded, _) = FolderRows::load(root, folder, false).unwrap();
            children.insert(folder.clone(), loaded);
        }

        let build_rows = |fold_a: bool,
                          fold_b: bool,
                          expanded: &HashSet<PathBuf>,
                          folded_pages: &HashSet<PathBuf>,
                          unlisted_open: &HashSet<PathBuf>| {
            let mut out = Vec::new();
            for (top, folded) in [(&root_a, fold_a), (&root_b, fold_b)] {
                let name = top.file_name().unwrap().to_string_lossy().into_owned();
                out.push(Row {
                    entry: mk_entry(top.parent().unwrap(), &name, &name, true, 0),
                    depth: 0,
                    has_pages: false,
                    sortable: false,
                    input: false,
                    index_name: None,
                    missing_count: 0,
                    closed_count: None,
                    separator: false,
                    unlisted_count: 0,
                    unlisted_open: false,
                });
                if !folded {
                    Tree::visit_folder(top, 1, expanded, folded_pages, unlisted_open, &children, &mut out);
                }
            }
            out
        };
        let summarize = |rows: &[Row]| -> Vec<(String, usize, bool, bool, bool)> {
            rows.iter()
                .map(|r| {
                    let name = if r.separator { r.entry.label.clone() } else { r.entry.name.clone() };
                    (name, r.depth, r.entry.directory, r.has_pages, r.separator)
                })
                .collect()
        };

        // 1. Default open RootA, folded RootB: child folder, unlisted group closed; index pages open.
        let rows0 = build_rows(false, true, &HashSet::new(), &HashSet::new(), &HashSet::new());
        assert_eq!(
            summarize(&rows0),
            vec![
                ("RootA".into(), 0, true, false, false),
                ("parent.md".into(), 1, false, true, false),
                ("mid.md".into(), 2, false, true, false),
                ("leaf.md".into(), 3, false, false, false),
                ("Sub".into(), 1, true, false, false),
                ("plain.md".into(), 1, false, false, false),
                ("未列入目录".into(), 1, false, false, true),
                ("RootB".into(), 0, true, false, false),
            ]
        );

        assert_eq!(rows0[4].missing_count, 1);

        // 2. Fold parent note `parent.md`, expand `Sub` + its unlisted group + `UnlDir`, open RootA unlisted + RootB.
        let exp_all = HashSet::from([sub.clone(), unl_dir.clone()]);
        let folded_parent = HashSet::from([root_a.join("parent.md")]);
        let unl_all = HashSet::from([root_a.clone(), sub.clone()]);
        let rows1 = build_rows(false, false, &exp_all, &folded_parent, &unl_all);
        assert_eq!(
            summarize(&rows1),
            vec![
                ("RootA".into(), 0, true, false, false),
                ("parent.md".into(), 1, false, true, false),
                ("Sub".into(), 1, true, false, false),
                ("sub_note.md".into(), 2, false, false, false),
                ("未列入目录".into(), 2, false, false, true),
                ("UnlDir".into(), 2, true, false, false),
                ("deep_unl.md".into(), 3, false, false, false),
                ("sub_unlisted.md".into(), 2, false, false, false),
                ("plain.md".into(), 1, false, false, false),
                ("未列入目录".into(), 1, false, false, true),
                ("draft.md".into(), 1, false, false, false),
                ("RootB".into(), 0, true, false, false),
                ("only.md".into(), 1, false, false, false),
            ]
        );

        assert_eq!(rows1[2].missing_count, 1);
        assert_eq!(rows1[1].closed_count, Some(2));
        assert_eq!(rows1[4].unlisted_count, 2);

        // 3. Fold top folder RootA: hides all descendants under RootA while RootB stays visible.
        let rows_fold_top = build_rows(true, false, &exp_all, &HashSet::new(), &unl_all);
        assert_eq!(
            summarize(&rows_fold_top),
            vec![
                ("RootA".into(), 0, true, false, false),
                ("RootB".into(), 0, true, false, false),
                ("only.md".into(), 1, false, false, false),
            ]
        );

        // Navigation across nested unlisted subfolder, parent note Enter vs Left/Right, and open empty top folder.
        let is_exp1 = |r: &Row| {
            if r.separator {
                r.unlisted_open
            } else if r.depth == 0 {
                true
            } else if r.entry.directory {
                exp_all.contains(&r.entry.path)
            } else {
                !folded_parent.contains(&r.entry.path)
            }
        };
        // Parent note (`parent.md` at ix 1, folded): Right expands, Left jumps to RootA (ix 0), Enter opens the note.
        assert_eq!(plan_nav_key(&rows1, Some(1), NavKey::Right, is_exp1), NavOutcome::Expand(1));
        assert_eq!(plan_nav_key(&rows1, Some(1), NavKey::Left, is_exp1), NavOutcome::MoveTo(0));
        assert_eq!(plan_nav_key(&rows1, Some(1), NavKey::Enter, is_exp1), NavOutcome::OpenNote(1));
        // Nested unlisted hierarchy inside `Sub` (ix 2): sep at ix 4 -> UnlDir at ix 5 -> deep_unl.md at ix 6 -> sub_unlisted.md at ix 7.
        assert_eq!(plan_nav_key(&rows1, Some(4), NavKey::Right, is_exp1), NavOutcome::MoveTo(5));
        assert_eq!(plan_nav_key(&rows1, Some(5), NavKey::Right, is_exp1), NavOutcome::MoveTo(6));
        assert_eq!(plan_nav_key(&rows1, Some(6), NavKey::Left, is_exp1), NavOutcome::MoveTo(5));
        assert_eq!(plan_nav_key(&rows1, Some(7), NavKey::Left, is_exp1), NavOutcome::MoveTo(2));
        assert_eq!(plan_nav_key(&rows1, Some(0), NavKey::Up, is_exp1), NavOutcome::None);
        assert_eq!(plan_nav_key(&rows1, Some(12), NavKey::Down, is_exp1), NavOutcome::None);

        // Open empty top folder at ix 0 followed by sibling top folder at ix 1: Right does not cross into sibling.
        let empty_open_tops = build_rows(true, true, &exp_all, &folded_parent, &unl_all);
        assert_eq!(plan_nav_key(&empty_open_tops, Some(0), NavKey::Right, |_| true), NavOutcome::None);
        assert_eq!(plan_nav_key(&empty_open_tops, Some(0), NavKey::Left, |_| false), NavOutcome::None);

        // An inline name box cannot take selection; Right never steps past it.
        let mut editing = rows1;
        editing[1].input = true;
        assert_eq!(plan_nav_key(&editing, Some(0), NavKey::Right, is_exp1), NavOutcome::None);
        assert_eq!(plan_nav_key(&editing, Some(0), NavKey::Down, is_exp1), NavOutcome::MoveTo(2));
        assert_eq!(plan_nav_key(&editing, Some(2), NavKey::Up, is_exp1), NavOutcome::MoveTo(0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pin_tree_navigation_has_no_range_selection_or_page_keys() {
        let ks = |k: &'static str| gpui::Keystroke::parse(k).unwrap();
        assert_eq!(NavKey::from_keystroke(&ks("up")), Some(NavKey::Up));
        assert_eq!(NavKey::from_keystroke(&ks("down")), Some(NavKey::Down));
        assert_eq!(NavKey::from_keystroke(&ks("left")), Some(NavKey::Left));
        assert_eq!(NavKey::from_keystroke(&ks("right")), Some(NavKey::Right));
        assert_eq!(NavKey::from_keystroke(&ks("enter")), Some(NavKey::Enter));
        #[cfg(not(target_os = "macos"))]
        assert_eq!(NavKey::from_keystroke(&ks("ctrl-enter")), Some(NavKey::OpenNewTab));
        for unhandled in ["home", "end", "pageup", "pagedown", "ctrl-up", "alt-left"] {
            assert_eq!(NavKey::from_keystroke(&ks(unhandled)), None, "{unhandled} must not map to NavKey");
        }
        for key in ["shift-up", "shift-down", "shift-home", "shift-end"] {
            let stroke = ks(key);
            assert_eq!(NavKey::from_keystroke(&stroke), None);
            assert!(TreeKey::from_keystroke(&stroke).is_none());
            assert_eq!(plan_index_btn_key(false, true, &stroke), IndexBtnKeyAction::Pass);
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn ctrl_under_a_resting_pointer_previews_the_row_unless_it_is_a_shortcut() {
        use crate::shell_style::motion;
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase, point, size};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!("marklore-tree-peek-{}", std::process::id())));
        let lib = dir.0.join("Vault");
        std::fs::create_dir_all(&lib).unwrap();
        for name in ["one.md", "two.md"] {
            std::fs::write(lib.join(name), "# Note\n\ntext\n").unwrap();
        }
        // Enough rows below them for the list to scroll.
        for i in 0..60 {
            std::fs::write(lib.join(format!("z-{i:02}.md")), "# Note\n").unwrap();
        }
        let lib = lib.canonicalize().unwrap_or(lib);
        let (one, two) = (lib.join("one.md"), lib.join("two.md"));

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.0.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let mut s = Shell::new(None, Default::default(), style, "test-tree-peek", 18, settings_path, window, cx);
            s.sidebar_visible = true;
            let mut roots = LibraryRoots::default();
            roots.add(lib);
            let mut tree = Tree::new(roots, cx);
            tree.refresh_all(cx);
            window.focus(&tree.focus, cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(size(px(1280.0), px(700.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        let waiting = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().preview.is_waiting())
        };
        let shown = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).tree_row().map(Path::to_owned))
        };
        let rest = |vcx: &mut gpui::VisualTestContext, time| {
            vcx.executor().advance_clock(time);
            vcx.run_until_parked();
        };
        let at = |vcx: &mut gpui::VisualTestContext, path: &Path| {
            vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().row_bounds.borrow()[path].center())
        };
        let ctrl = Modifiers { control: true, ..Default::default() };

        // Resting without Ctrl opens nothing.
        let on_one = at(vcx, &one);
        vcx.simulate_mouse_move(on_one, None, Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL * 4);
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));

        // Ctrl goes down while the pointer rests; released early, nothing opens.
        vcx.simulate_modifiers_change(ctrl);
        assert!(waiting(vcx));
        vcx.simulate_modifiers_change(Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));

        // Ctrl as part of a shortcut.
        vcx.simulate_modifiers_change(ctrl);
        assert!(waiting(vcx));
        vcx.simulate_keystrokes("ctrl-f9");
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));
        vcx.simulate_modifiers_change(Modifiers::default());

        // The sidebar goes away meanwhile.
        vcx.simulate_modifiers_change(ctrl);
        assert!(waiting(vcx));
        vcx.update(|_, cx| shell.update(cx, |s, _| s.sidebar_visible = false));
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.sidebar_visible = true;
                cx.notify();
            });
            w.refresh();
        });
        vcx.run_until_parked();
        vcx.simulate_modifiers_change(Modifiers::default());

        // The settings path cancels the wait immediately, before the next frame.
        vcx.simulate_modifiers_change(ctrl);
        assert!(waiting(vcx));
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.toggle_sidebar(w, cx)));
        assert!(!waiting(vcx));
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!(shown(vcx), None);
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.toggle_sidebar(w, cx)));
        vcx.run_until_parked();
        vcx.simulate_modifiers_change(Modifiers::default());

        // Held long enough: the card opens, and stays when Ctrl goes up.
        vcx.simulate_modifiers_change(ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert_eq!(shown(vcx), Some(one));
        vcx.simulate_modifiers_change(Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert!(shown(vcx).is_some());

        // On to the next row: the card changes over sooner.
        let on_two = at(vcx, &two);
        vcx.simulate_mouse_move(on_two, None, ctrl);
        rest(vcx, motion::PEEK_RETARGET_HOVER);
        assert_eq!(shown(vcx), Some(two));

        // The rows move away under the pointer: the card closes.
        vcx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: on_two,
                    delta: ScrollDelta::Lines(point(0.0, -1.0)),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
        });
        vcx.run_until_parked();
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));

        // In a narrow window both docks cover the page, including the
        // library header above the list. The gap between them stays live.
        vcx.simulate_resize(size(px(640.0), px(700.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let s = shell.read(cx);
            let list = s.sidebar_list_bounds().unwrap();
            let header = point(list.center().x, list.top() - px(8.0));
            assert!(!s.is_over_sidebar_list(header));
            assert!(!s.allows_page_peek(header, cx));
            assert!(!s.allows_page_peek(point(px(620.0), header.y), cx));
            assert!(s.allows_page_peek(point(px(320.0), header.y), cx));
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_tree_live_indent_keys_reveal_collapse_focus_and_rebuilds() {
        use gpui::{px, size};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-tree-pin-live-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        )));
        let lib = dir.0.join("Vault");
        let sub = lib.join("Sub");
        std::fs::create_dir_all(&sub).unwrap();

        let mut root_index = String::from(
            "# Vault\n\n- [Parent](parent.md)\n  - [ChildPage](child_page.md)\n    - [DeepPage](deep_page.md)\n- [Sub](Sub/)\n",
        );
        for i in 1..=14usize {
            let fname = format!("note_{i:02}.md");
            root_index.push_str(&format!("- [Note {i:02}]({fname})\n"));
            std::fs::write(lib.join(&fname), format!("# Note {i:02}\n")).unwrap();
        }
        std::fs::write(lib.join("_目录.md"), root_index).unwrap();
        std::fs::write(lib.join("parent.md"), "# Parent\n").unwrap();
        std::fs::write(lib.join("child_page.md"), "# ChildPage\n").unwrap();
        std::fs::write(lib.join("deep_page.md"), "# DeepPage\n").unwrap();
        std::fs::write(lib.join("root_unlisted.md"), "# RootUnlisted\n").unwrap();
        std::fs::write(sub.join("SUMMARY.md"), "- [SubListed](sub_listed.md)\n").unwrap();
        std::fs::write(sub.join("sub_listed.md"), "# SubListed\n").unwrap();
        std::fs::write(sub.join("sub_unlisted.md"), "# SubUnlisted\n").unwrap();

        let lib = lib.canonicalize().unwrap_or(lib);
        let sub = lib.join("Sub");
        let p_parent = lib.join("parent.md");
        let p_child_page = lib.join("child_page.md");
        let p_deep_page = lib.join("deep_page.md");
        let p_sub_listed = sub.join("sub_listed.md");
        let p_sub_unlisted = sub.join("sub_unlisted.md");
        let p_root_unlisted = lib.join("root_unlisted.md");
        let p_note_01 = lib.join("note_01.md");
        let p_note_14 = lib.join("note_14.md");

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.0.join("settings.cfg");
        let lib_for_view = lib.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let mut s = Shell::new(None, Default::default(), style, "test-tree-pin", 18, settings_path, window, cx);
            s.sidebar_visible = true;
            let mut roots = LibraryRoots::default();
            roots.add(lib_for_view);
            let mut tree = Tree::new(roots, cx);
            tree.refresh_all(cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(size(px(1280.0), px(360.0)));
        vcx.run_until_parked();

        // Expand Sub and open Vault's unlisted group so depths 0, 1, 2, 3 and unlisted rows are visible together.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.toggle_child(sub.clone(), cx);
                tree.toggle_unlisted(&lib, cx);
            });
            w.refresh();
        });
        vcx.run_until_parked();

        // 1. Row order, uniform 28 px row height, rendered row bounds indentation (13 px/depth), and 1 px guide bars.
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let s = shell.read(cx);
            let tree = s.tree.as_ref().unwrap();
            let dbg = tree.debug_rows();
            assert_eq!(
                &dbg[..8],
                &[
                    "dir:.:d=0:Vault",
                    "file:parent.md:d=1:Parent",
                    "file:child_page.md:d=2:ChildPage",
                    "file:deep_page.md:d=3:DeepPage",
                    "dir:Sub:d=1:Sub",
                    "file:Sub/sub_listed.md:d=2:SubListed",
                    "sep:Sub:d=2:未列入目录:count=1:closed",
                    "file:note_01.md:d=1:Note 01",
                ]
            );
            assert_eq!(
                &dbg[dbg.len() - 3..],
                &[
                    "file:note_14.md:d=1:Note 14",
                    "sep:.:d=1:未列入目录:count=1:open",
                    "file:root_unlisted.md:d=1:RootUnlisted",
                ]
            );

            let list_b = tree.scroll.0.borrow().base_handle.bounds();
            assert!(list_b.size.height > px(0.0));
            let contents_h = tree
                .scroll
                .0
                .borrow()
                .last_item_size
                .expect("tree uniform_list measured")
                .contents
                .height;
            assert_eq!(contents_h, px(dbg.len() as f32 * crate::shell_style::ui_scale().row_h));

            assert_eq!((crate::shell_style::ui_scale().row_h, css::STEP, css::GUIDE), (28.0, 12.0, 1.0));
            assert!(!tree.row_bounds.borrow().contains_key(&p_root_unlisted));
            let step_px = crate::indexrow::indent_px(1);
            let rb = tree.row_bounds.borrow();
            let ub = tree.unlisted_bounds.borrow();
            let indent_of = |b: &Bounds<Pixels>| f32::from(b.origin.x - list_b.origin.x);
            assert!((indent_of(&rb[&lib]) - 0.0).abs() < 0.01);
            assert!((indent_of(&rb[&p_parent]) - step_px).abs() < 0.01);
            assert!((indent_of(&rb[&p_child_page]) - 2.0 * step_px).abs() < 0.01);
            assert!((indent_of(&rb[&p_deep_page]) - 3.0 * step_px).abs() < 0.01);
            assert!((indent_of(&rb[&sub]) - step_px).abs() < 0.01);
            assert!((indent_of(&rb[&p_sub_listed]) - 2.0 * step_px).abs() < 0.01);
            assert!((indent_of(&ub[&sub]) - 2.0 * step_px).abs() < 0.01);

            // Verify actual painted 1 px guide bars for deep_page.md (depth 3 -> guides at x = 12, 25, 38).
            let sf = w.scale_factor();
            let line_col = crate::theme::palette().line;
            let deep_b = rb[&p_deep_page];
            let mut guide_xs: Vec<f32> = w
                .painted_quads()
                .into_iter()
                .filter_map(|q| {
                    let qx = q.bounds.origin.x.as_f32() / sf;
                    let qy = q.bounds.origin.y.as_f32() / sf;
                    let qw = q.bounds.size.width.as_f32() / sf;
                    let qh = q.bounds.size.height.as_f32() / sf;
                    (q.background.as_solid() == Some(line_col)
                        && (qw - css::GUIDE).abs() < 0.1
                        && (qh - crate::shell_style::ui_scale().row_h).abs() < 0.5
                        && (qy - f32::from(deep_b.origin.y)).abs() < 0.5)
                        .then_some(qx - f32::from(list_b.origin.x))
                })
                .collect();
            guide_xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
            assert_eq!(guide_xs.len(), 3);
            for (k, gx) in guide_xs.iter().enumerate() {
                assert!((gx - (k as f32 * step_px + css::STEP)).abs() < 0.1, "guide {k} at {gx}");
            }
        });

        // Select the top row. Shift+Down does not extend or move the selection.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.tree.as_mut().unwrap().focus_row(lib.clone(), w, cx);
            });
        });
        vcx.run_until_parked();

        for key in ["up", "shift-down"] {
            vcx.simulate_keystrokes(key);
            vcx.run_until_parked();
            assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().focused_index(None)), Some(0));
        }

        // Exercise the top fold without persisting temporary roots in global settings.
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.tree.as_mut().unwrap().toggle_top(&lib, cx)));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_rows()),
            vec!["dir:.:d=0:Vault"]
        );
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().focused_index(None)), Some(0));
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.tree.as_mut().unwrap().toggle_top(&lib, cx)));
        vcx.run_until_parked();
        // Right on open top folder moves to first child `parent.md`; Right again moves to `child_page.md`.
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_focus()), "parent.md");

        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_focus()), "child_page.md");

        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_focus()), "deep_page.md");

        // Left from leaf `deep_page.md` goes to `child_page.md`; next Left collapses `child_page.md`;
        // next Left jumps to `parent.md`; next Left collapses `parent.md`.
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_focus()), "child_page.md");

        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_focus()), "child_page.md");
        assert!(
            !vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_rows())
                .iter()
                .any(|r| r.contains("deep_page.md"))
        );

        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_focus()), "parent.md");

        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        assert!(
            !vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_rows())
                .iter()
                .any(|r| r.contains("child_page.md"))
        );

        // Right on collapsed `parent.md` re-expands its direct child `child_page.md`; Enter opens `parent.md`.
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        assert!(
            vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_rows())
                .iter()
                .any(|r| r.contains("child_page.md"))
        );
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| shell.read(cx).active_path().map(Path::to_path_buf)),
            Some(p_parent.clone())
        );

        // Refocus tree and step Down to the bottom off-screen row (`root_unlisted.md`), verifying scroll + clamp.
        let total_rows = vcx.update(|w, cx| {
            let fh = shell.read(cx).tree.as_ref().unwrap().focus.clone();
            w.focus(&fh, cx);
            shell.read(cx).tree.as_ref().unwrap().debug_rows().len()
        });
        for _ in 0..(total_rows + 3) {
            vcx.simulate_keystrokes("down");
        }
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let tree = shell.read(cx).tree.as_ref().unwrap();
            assert_eq!(tree.debug_focus(), "root_unlisted.md", "Down clamps at final visible row");
            assert!(tree.row_bounds.borrow().contains_key(&p_root_unlisted));
            assert!(!tree.row_bounds.borrow().contains_key(&lib));
            let sy = tree.scroll_offset_y();
            let list_h = f32::from(tree.scroll.0.borrow().base_handle.bounds().size.height);
            let last_top = (total_rows - 1) as f32 * crate::shell_style::ui_scale().row_h;
            assert!(sy > 0.0, "off-screen row scrolled into view");
            assert!(last_top >= sy - 0.5 && last_top + crate::shell_style::ui_scale().row_h <= sy + list_h + 0.5);
        });

        // Home, End, PageUp, PageDown are unhandled and leave selection and scroll untouched.
        let sy_before = vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().scroll_offset_y());
        for key in ["home", "end", "pageup", "pagedown"] {
            vcx.simulate_keystrokes(key);
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let tree = shell.read(cx).tree.as_ref().unwrap();
                assert_eq!(tree.debug_focus(), "root_unlisted.md", "{key} should not move tree selection");
                assert!((tree.scroll_offset_y() - sy_before).abs() < 0.01);
            });
        }

        // The separator and its first item share a depth. Left from the item skips the separator.
        for (key, focus) in [("up", "sep:."), ("left", "sep:."), ("right", "sep:."), ("right", "root_unlisted.md"), ("left", "")] {
            vcx.simulate_keystrokes(key);
            vcx.run_until_parked();
            assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_focus()), focus);
        }
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().focused_index(None)), Some(0));

        // 3. Focus when a folder collapses under it:
        //    - Keyboard Left+Left from `Sub/sub_listed.md` moves focus to `Sub` and collapses `Sub`.
        //    - Direct collapse of `Sub` while `Sub/sub_listed.md` is selected retains `selected_row` (hidden ->
        //      focused_index is None until re-expanded, or Down restarts from row 0).
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.tree.as_mut().unwrap().focus_row(p_sub_listed.clone(), w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("left");
        vcx.simulate_keystrokes("left");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let tree = shell.read(cx).tree.as_ref().unwrap();
            assert_eq!(tree.debug_focus(), "Sub");
            assert!(!tree.debug_rows().iter().any(|r| r.contains("sub_listed.md")));
        });

        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.toggle_child(sub.clone(), cx);
                tree.focus_row(p_sub_listed.clone(), w, cx);
                tree.toggle_child(sub.clone(), cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let tree = shell.read(cx).tree.as_ref().unwrap();
            assert_eq!(tree.selected_row.as_ref(), Some(&p_sub_listed));
            assert_eq!(tree.focused_index(Some(&p_parent)), None);
        });
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| s.tree.as_mut().unwrap().toggle_child(sub.clone(), cx));
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().focused_index(None)).is_some());

        // Collapse again while `p_sub_listed` is selected; pressing Down enters from top row 0.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.toggle_child(sub.clone(), cx);
                w.focus(&tree.focus, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().selected_row.clone()), Some(lib.clone()));

        // 4. Reveal into view: unfolds folded page ancestors, expands collapsed folder ancestors,
        //    opens the unlisted group when revealing an unlisted note, and scrolls off-screen notes into view.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.toggle_page(&p_parent, cx); // fold parent.md
                tree.toggle_unlisted(&lib, cx); // close root unlisted
                tree.focus_row(lib.clone(), w, cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        // Reveal `deep_page.md` (unfolds `parent.md`) and off-screen `note_14.md` (scrolls down).
        for path in [&p_deep_page, &p_note_14] {
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    s.tree.as_mut().unwrap().reveal(path, cx);
                    cx.notify();
                });
                w.refresh();
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| {
                w.draw(cx).clear(cx);
                let tree = shell.read(cx).tree.as_ref().unwrap();
                assert!(tree.row_bounds.borrow().contains_key(path), "{path:?} must be visible");
            });
        }
        assert!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().scroll_offset_y()) > 0.0);

        // Reveal `Sub/sub_unlisted.md` while `Sub` is collapsed and `Sub`'s unlisted group is closed.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.focus_row(lib.clone(), w, cx);
                tree.reveal(&p_sub_unlisted, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.tree.as_mut().unwrap().reveal(&p_sub_unlisted, cx));
            w.draw(cx).clear(cx);
            let dbg = shell.read(cx).tree.as_ref().unwrap().debug_rows();
            assert!(dbg.iter().any(|r| r == "sep:Sub:d=2:未列入目录:count=1:open"), "{dbg:?}");
            assert!(dbg.iter().any(|r| r == "file:Sub/sub_unlisted.md:d=2:SubUnlisted"), "{dbg:?}");
        });

        // Also reveal `root_unlisted.md` while root's unlisted group is closed.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.tree.as_mut().unwrap().reveal(&p_root_unlisted, cx));
            w.draw(cx).clear(cx);
            let dbg = shell.read(cx).tree.as_ref().unwrap().debug_rows();
            assert!(dbg.iter().any(|r| r == "file:root_unlisted.md:d=1:RootUnlisted"), "{dbg:?}");
        });

        // 5. Focus after rebuilds: rename, move, and delete of the focused row.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.tree.as_mut().unwrap().focus_row(p_note_01.clone(), w, cx));
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().debug_focus()), "note_01.md");

        // Rename `note_01.md` -> `note_01_renamed.md`.
        let p_renamed = lib.join("note_01_renamed.md");
        std::fs::rename(&p_note_01, &p_renamed).unwrap();
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.tree.as_mut().unwrap().refresh_moved(&[(p_note_01.clone(), p_renamed.clone())], &CaseTwins::read([&p_note_01]), cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let tree = shell.read(cx).tree.as_ref().unwrap();
            assert_eq!(tree.debug_focus(), "note_01_renamed.md");
            assert!(tree.focused_index(None).is_some());
        });

        // Move `note_01_renamed.md` -> `Sub/note_01_moved.md`.
        let p_moved = sub.join("note_01_moved.md");
        std::fs::rename(&p_renamed, &p_moved).unwrap();
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.tree.as_mut().unwrap().refresh_moved(&[(p_renamed.clone(), p_moved.clone())], &CaseTwins::read([&p_renamed]), cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let tree = shell.read(cx).tree.as_ref().unwrap();
            assert_eq!(tree.debug_focus(), "Sub/note_01_moved.md");
            assert!(tree.focused_index(None).is_some());
        });

        // Delete `Sub/note_01_moved.md`: the row now at its place is selected and Down goes on from there.
        std::fs::remove_file(&p_moved).unwrap();
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| s.tree.as_mut().unwrap().refresh_all(cx));
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fh = {
                let tree = shell.read(cx).tree.as_ref().unwrap();
                assert!(!tree.debug_rows().iter().any(|r| r.contains("note_01_moved.md")));
                assert_eq!(tree.selected_row.as_ref(), Some(&p_sub_unlisted));
                tree.focus.clone()
            };
            w.focus(&fh, cx);
        });
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().selected_row.clone()),
            Some(lib.join("note_02.md"))
        );
    }

    #[cfg(feature = "shot")]
    struct Library(PathBuf);

    #[cfg(feature = "shot")]
    impl Library {
        /// An empty folder for the test `name`, removed when it ends.
        fn new(name: &str) -> Self {
            let base = marklore_core::paths::canonical_temp_dir()
                .join(format!("marklore-tree-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(base.join("lib")).unwrap();
            Self(base)
        }

        fn path(&self) -> PathBuf {
            self.0.join("lib")
        }

        /// The library in the tree of a drawn window, about ten rows high.
        fn shown<'a>(
            &self,
            cx: &'a mut gpui::TestAppContext,
        ) -> (gpui::Entity<Shell>, &'a mut gpui::VisualTestContext) {
            cx.update(|cx| {
                cx.set_reduce_motion(true);
                crate::editor::bind_keys(cx);
                crate::find::bind_keys(cx);
                crate::shell::bind_keys(cx);
                crate::treedialogs::bind_keys(cx);
                bind_keys(cx);
            });
            let style = crate::initial_text_style(&crate::settings::current());
            let (settings_path, lib) = (self.0.join("settings.cfg"), self.path());
            let (shell, vcx) = cx.add_window_view(move |window, cx| {
                window.set_scroll_layers(false);
                let mut s = Shell::new(None, Default::default(), style, "test-tree-rows", 18, settings_path, window, cx);
                s.sidebar_visible = true;
                let mut roots = LibraryRoots::default();
                roots.add(lib);
                let mut tree = Tree::new(roots, cx);
                tree.refresh_all(cx);
                s.tree = Some(tree);
                s
            });
            vcx.simulate_resize(gpui::size(px(1280.0), px(360.0)));
            vcx.run_until_parked();
            (shell, vcx)
        }
    }

    #[cfg(feature = "shot")]
    impl Drop for Library {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_row_at_the_place_of_a_selected_one_that_went_away_is_selected() {
        let base = Library::new("selected-gone");
        let lib = base.path();
        let note = |n: usize| lib.join(format!("n{n:02}.md"));
        for n in 0..30 {
            std::fs::write(note(n), "text\n").unwrap();
        }
        let sub = lib.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.md"), "text\n").unwrap();
        std::fs::write(sub.join("b.md"), "text\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = base.shown(&mut cx);
        let select = |vcx: &mut gpui::VisualTestContext, path: PathBuf| {
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| s.tree.as_mut().unwrap().focus_row(path, w, cx));
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();
        };
        // As after a change made by another program.
        let relist = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| shell.update(cx, |s, cx| s.tree.as_mut().unwrap().relist(None, cx)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        let selected = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().selected_row.clone())
        };
        let scrolled = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().scroll_offset_y())
        };

        select(vcx, note(20));
        let before = scrolled(vcx);
        assert!(before > 0.0);
        std::fs::remove_file(note(20)).unwrap();
        relist(vcx);
        assert_eq!(selected(vcx), Some(note(21)));
        assert!((scrolled(vcx) - before).abs() < 0.5, "{} from {before}", scrolled(vcx));
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(selected(vcx), Some(note(22)));

        // The last row: the one before it is the last now.
        select(vcx, note(29));
        std::fs::remove_file(note(29)).unwrap();
        relist(vcx);
        assert_eq!(selected(vcx), Some(note(28)));

        // Its folder read again: no rows for a moment.
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.children.remove(&lib);
                tree.rebuild();
                assert_eq!(tree.rows.len(), 1);
                tree.refresh_all(cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(selected(vcx), Some(note(28)));

        // Gone together with its folder; folders stand before the notes.
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.tree.as_mut().unwrap().toggle_child(sub.clone(), cx)));
        vcx.run_until_parked();
        select(vcx, sub.join("a.md"));
        std::fs::remove_dir_all(&sub).unwrap();
        relist(vcx);
        assert_eq!(selected(vcx), Some(note(0)));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_box_for_a_new_name_is_scrolled_into_view() {
        let base = Library::new("name-in-view");
        let folder = |n: usize| base.path().join(format!("f{n:02}"));
        for n in 0..30 {
            std::fs::create_dir_all(folder(n)).unwrap();
            std::fs::write(folder(n).join("a.md"), "text\n").unwrap();
        }
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = base.shown(&mut cx);
        // Scrolled to from above, the folder is the last row in view.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.tree.as_mut().unwrap().focus_row(folder(20), w, cx));
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let in_view = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| {
                w.draw(cx).clear(cx);
                let tree = shell.read(cx).tree.as_ref().unwrap();
                let ix = tree.rows.iter().position(|r| r.input).expect("a box for the name");
                let top = ix as f32 * crate::shell_style::ui_scale().row_h - tree.scroll_offset_y();
                let height = f32::from(tree.scroll.0.borrow().base_handle.bounds().size.height);
                assert!(top >= -0.5 && top + crate::shell_style::ui_scale().row_h <= height + 0.5, "the box at {top} of {height}");
            });
        };
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_name_prompt(crate::treedialogs::NamePromptKind::CreateNote, folder(20), "", w, cx);
            });
        });
        in_view(vcx);
        // The rows of the folder have arrived.
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().children.contains_key(&folder(20))));
        in_view(vcx);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_name_typed_in_the_tree_waits_while_another_window_is_used() {
        let base = Library::new("name-other-window");
        let lib = base.path();
        std::fs::write(lib.join("a.md"), "text\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = base.shown(&mut cx);
        vcx.update(|w, _| w.activate_window());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(w.is_window_active());
            shell.update(cx, |s, cx| {
                s.stop_disk_watch();
                s.open_name_prompt(crate::treedialogs::NamePromptKind::CreateNote, lib.clone(), "", w, cx);
                s.tree_input.clone().update(cx, |f, cx| f.set_text("hello", cx));
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
        };
        let waits = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| {
                let s = shell.read(cx);
                assert!(matches!(s.tree_dialog, Some(crate::treedialogs::TreeDialog::NamePrompt { .. })));
                assert_eq!(s.tree_input.read(cx).text, "hello");
                assert!(s.tree_input.read(cx).is_focused(w));
            });
            assert!(!lib.join("hello.md").exists());
        };

        vcx.deactivate_window();
        draw(vcx);
        waits(vcx);
        vcx.update(|w, _| w.activate_window());
        vcx.run_until_parked();
        vcx.update(|w, cx| w.simulate_next_frame(cx));
        draw(vcx);
        waits(vcx);

        // A click elsewhere in the window takes the name.
        vcx.update(|w, cx| {
            let tree = shell.read(cx).tree.as_ref().unwrap().focus.clone();
            w.focus(&tree, cx);
        });
        draw(vcx);
        assert!(vcx.update(|_, cx| shell.read(cx).tree_dialog.is_none()));
        assert!(lib.join("hello.md").is_file());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tree_refresh_keeps_name_prompt_across_refresh_and_move_and_cancels_when_gone() {
        use gpui::EntityInputHandler as _;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let base = TempDir(
            marklore_core::paths::canonical_temp_dir()
                .join(format!("marklore-tree-editing-refresh-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&base.0);
        let lib = base.0.join("lib");
        let sub = lib.join("sub");
        let sub2 = lib.join("sub2");
        let sub3 = lib.join("sub3");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.md"), "# A\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::treedialogs::bind_keys(cx);
            bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = base.0.join("settings.cfg");
        let lib_for_view = lib.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let mut s = Shell::new(None, Default::default(), style, "test-tree-edit", 18, settings_path, window, cx);
            s.sidebar_visible = true;
            let mut roots = LibraryRoots::default();
            roots.add(lib_for_view);
            let mut tree = Tree::new(roots, cx);
            tree.refresh_all(cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(gpui::size(px(1280.0), px(360.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.tree.as_mut().unwrap().toggle_child(sub.clone(), cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        // Case A: CreateNote box survives refresh_all, follows external folder rename, and cancels when deleted.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_name_prompt(crate::treedialogs::NamePromptKind::CreateNote, sub.clone(), "", w, cx);
                let inp = s.tree_input.clone();
                inp.update(cx, |f, cx| f.replace_text_in_range(None, "hello", w, cx));
                assert!(s.tree_input.read(cx).is_focused(w));
            });
            w.draw(cx).clear(cx);
        });
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.toast = None;
                s.tree.as_mut().unwrap().refresh_all(cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let s = shell.read(cx);
            assert_eq!(
                s.tree.as_ref().unwrap().editing,
                Some(TreeEditing::New { parent: sub.clone(), child: false })
            );
            assert!(matches!(
                &s.tree_dialog,
                Some(crate::treedialogs::TreeDialog::NamePrompt { folder, .. }) if *folder == sub
            ));
            assert_eq!(s.tree_input.read(cx).text, "hello");
            assert!(s.tree_input.read(cx).is_focused(w));
        });

        std::fs::rename(&sub, &sub2).unwrap();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.on_disk_batch(
                    crate::watch::Batch {
                        renames: vec![(sub.clone(), sub2.clone())],
                        ..crate::watch::Batch::default()
                    },
                    w,
                    cx,
                );
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let s = shell.read(cx);
            assert_eq!(
                s.tree.as_ref().unwrap().editing,
                Some(TreeEditing::New { parent: sub2.clone(), child: false })
            );
            assert!(matches!(
                &s.tree_dialog,
                Some(crate::treedialogs::TreeDialog::NamePrompt { folder, .. }) if *folder == sub2
            ));
            assert_eq!(s.tree_input.read(cx).text, "hello");
            assert!(s.tree_input.read(cx).is_focused(w));
        });

        std::fs::remove_dir_all(&sub2).unwrap();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.toast = None;
                s.tree.as_mut().unwrap().refresh_all(cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree.as_ref().unwrap().editing.is_none());
            assert!(s.tree_dialog.is_none());
            assert!(s.toast.is_none());
            assert!(!s.tree_input.read(cx).is_focused(w));
        });

        // Case B: Rename box survives refresh_all, follows folder move in refresh_all, and cancels when deleted.
        std::fs::create_dir_all(&sub).unwrap();
        let note_b = sub.join("b.md");
        std::fs::write(&note_b, "# B\n").unwrap();
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.refresh_all(cx);
                tree.toggle_child(sub.clone(), cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_name_prompt(
                    crate::treedialogs::NamePromptKind::Rename { old_name: "b.md".into(), is_dir: false },
                    sub.clone(),
                    "b.md",
                    w,
                    cx,
                );
                let inp = s.tree_input.clone();
                inp.update(cx, |f, cx| f.set_text("draft-name", cx));
                s.toast = None;
                s.tree.as_mut().unwrap().refresh_all(cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let s = shell.read(cx);
            assert_eq!(s.tree.as_ref().unwrap().editing, Some(TreeEditing::Rename(note_b.clone())));
            assert_eq!(s.tree_input.read(cx).text, "draft-name");
            assert!(s.tree_input.read(cx).is_focused(w));
        });

        std::fs::rename(&sub, &sub3).unwrap();
        let note_b3 = sub3.join("b.md");
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.tree.as_mut().unwrap().refresh_moved(&[(sub.clone(), sub3.clone())], &CaseTwins::read([&sub]), cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let s = shell.read(cx);
            assert_eq!(s.tree.as_ref().unwrap().editing, Some(TreeEditing::Rename(note_b3.clone())));
            assert!(matches!(
                &s.tree_dialog,
                Some(crate::treedialogs::TreeDialog::NamePrompt {
                    kind: crate::treedialogs::NamePromptKind::Rename { old_name, .. },
                    folder,
                    ..
                }) if *folder == sub3 && old_name == "b.md"
            ));
            assert_eq!(s.tree_input.read(cx).text, "draft-name");
            assert!(s.tree_input.read(cx).is_focused(w));
        });

        std::fs::remove_file(&note_b3).unwrap();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.toast = None;
                s.tree.as_mut().unwrap().refresh_all(cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree.as_ref().unwrap().editing.is_none());
            assert!(s.tree_dialog.is_none());
            assert!(s.toast.is_none());
            assert!(!s.tree_input.read(cx).is_focused(w));
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn hovered_row_at_clears_outside_on_name_box_and_during_drag() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = std::env::temp_dir().join("marklore-tree-hovered-row").join("settings.cfg");
        // A tree belongs to a shell, so the shell's own context builds it.
        cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let mut tree = Tree::new(LibraryRoots::default(), cx);
            let root = PathBuf::from("vault");
            let r0 = Row::new(mk_entry(&root, "a.md", "A", false, 1), 1);
            let mut r1 = Row::new(mk_entry(&root, "b.md", "B", false, 1), 1);
            r1.input = true;
            let r2 = Row::new(mk_entry(&root, "c.md", "C", false, 1), 1);
            tree.rows = vec![r0, r1, r2];
            let rh = crate::shell_style::ui_scale().row_h;
            let bounds = gpui::Bounds::new(gpui::point(px(0.0), px(0.0)), gpui::size(px(200.0), px(rh * 4.0)));
            let row_pt = |ix: usize| gpui::point(px(20.0), px((ix as f32 + 0.5) * rh));

            assert_eq!(tree_view::hovered_row_at(&tree, bounds, px(0.0), row_pt(0), false, rh), Some(0));
            assert_eq!(tree_view::hovered_row_at(&tree, bounds, px(0.0), row_pt(1), false, rh), None);
            assert_eq!(tree_view::hovered_row_at(&tree, bounds, px(0.0), row_pt(2), false, rh), Some(2));
            assert_eq!(tree_view::hovered_row_at(&tree, bounds, px(0.0), row_pt(3), false, rh), None);
            assert_eq!(tree_view::hovered_row_at(&tree, bounds, px(-rh), row_pt(0), false, rh), None);
            assert_eq!(tree_view::hovered_row_at(&tree, bounds, px(0.0), gpui::point(px(250.0), row_pt(0).y), false, rh), None);
            assert_eq!(tree_view::hovered_row_at(&tree, bounds, px(0.0), row_pt(0), true, rh), None);

            tree.editing = Some(TreeEditing::Rename(root.join("c.md")));
            assert_eq!(tree_view::hovered_row_at(&tree, bounds, px(0.0), row_pt(2), false, rh), None);
            Shell::new(None, Default::default(), style, "test-tree-hovered-row", 18, settings_path, window, cx)
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn wheel_scroll_and_folder_toggle_recompute_hovered_row_under_resting_pointer() {
        use gpui::{Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase, point, size};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!("marklore-tree-hover-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        let lib = dir.0.join("Vault");
        let alpha = lib.join("Alpha");
        std::fs::create_dir_all(&alpha).unwrap();
        for i in 0..5 {
            std::fs::write(alpha.join(format!("a{i:02}.md")), "# A\n").unwrap();
        }
        for i in 0..20 {
            std::fs::write(lib.join(format!("n{i:02}.md")), "# N\n").unwrap();
        }
        let lib = lib.canonicalize().unwrap_or(lib);

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.0.join("settings.cfg");
        let lib_for_shell = lib.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let mut s = Shell::new(None, Default::default(), style, "test-tree-hover", 18, settings_path, window, cx);
            s.sidebar_visible = true;
            let mut roots = LibraryRoots::default();
            roots.add(lib_for_shell);
            let mut tree = Tree::new(roots, cx);
            tree.refresh_all(cx);
            window.focus(&tree.focus, cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(size(px(1280.0), px(360.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        let hovered = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let tree = shell.read(cx).tree.as_ref().unwrap();
                tree_view::shot_hovered_ix(&tree.list_view, cx)
            })
        };

        let first_note = lib.join("n00.md");
        let (pos, ix0) = vcx.update(|_, cx| {
            let tree = shell.read(cx).tree.as_ref().unwrap();
            let b = tree.row_bounds.borrow()[&first_note];
            let ix = tree.rows.iter().position(|r| r.entry.path == first_note).unwrap();
            (b.center(), ix)
        });
        vcx.simulate_mouse_move(pos, None, Modifiers::default());
        vcx.run_until_parked();
        assert_eq!(hovered(vcx), Some(ix0), "pointer on n00.md lights its row");

        // Wheel scroll down with pointer at rest: hovered row must follow the new row under pos.
        vcx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta: ScrollDelta::Pixels(point(px(0.0), px(-crate::shell_style::ui_scale().row_h * 3.0))),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let (scroll_y, expected_after_scroll) = vcx.update(|_, cx| {
            let s = shell.read(cx);
            let tree = s.tree.as_ref().unwrap();
            let bounds = s.sidebar_list_bounds().expect("sidebar list bounds");
            let sy = tree.scroll.0.borrow().base_handle.offset().y;
            let expected = tree_view::row_ix_at(bounds, sy, pos, tree.rows.len(), crate::shell_style::ui_scale().row_h);
            (sy, expected)
        });
        assert!(scroll_y < px(0.0), "expected wheel scroll to move offset: {scroll_y:?}");
        assert_eq!(hovered(vcx), expected_after_scroll);
        assert_ne!(hovered(vcx), Some(ix0), "old row index must not stay lit after wheel scroll");

        // Scroll back to top, collapse Vault so only row 0 remains below pos -> hover clears.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.scroll.0.borrow().base_handle.set_offset(point(px(0.0), px(0.0)));
                s.toggle_tree_folder(&lib, cx);
            });
            w.refresh();
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        assert_eq!(hovered(vcx), None, "collapsed folder leaves no row under resting pointer");

        // Re-open Vault with pointer still resting at pos -> hover recomputes to the row now there.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.toggle_tree_folder(&lib, cx));
            w.refresh();
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let expected_after_open = vcx.update(|_, cx| {
            let s = shell.read(cx);
            let tree = s.tree.as_ref().unwrap();
            let bounds = s.sidebar_list_bounds().expect("sidebar list bounds");
            let sy = tree.scroll.0.borrow().base_handle.offset().y;
            tree_view::row_ix_at(bounds, sy, pos, tree.rows.len(), crate::shell_style::ui_scale().row_h)
        });
        assert!(expected_after_open.is_some());
        assert_eq!(hovered(vcx), expected_after_open, "opening folder lights the row under resting pointer");

        // Opening the rename name box on the hovered row clears hover.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_mut().unwrap();
                tree.editing = Some(TreeEditing::Rename(first_note.clone()));
                tree.rows_rev = tree.rows_rev.wrapping_add(1);
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        assert_eq!(hovered(vcx), None, "name box under pointer must not stay hovered");
    }

    #[test]
    fn transient_listing_error_keeps_cached_rows_and_focus() {
        let mk_rows = |folder: &Path, names: &[&str]| FolderRows {
            entries: names.iter().map(|n| mk_entry(folder, n, n, false, 0)).collect(),
            extra_notes: Vec::new(),
            listed: None,
            index_name: None,
            index_missing: 0,
            heading: None,
            child_indexes: HashMap::new(),
            listed_folders: HashSet::new(),
            links: FolderLinks::default(),
            unreadable: Vec::new(),
            cache_gen: 0,
        };
        let folder = PathBuf::from("lib/net");
        let mut children = HashMap::new();
        let mut applied_gen = HashMap::new();
        let mut focused_folder = Some(folder.clone());

        let init = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder.clone(),
            1,
            Some(Ok((mk_rows(&folder, &["a.md"]), treeops::CaseRecoveryReport::default()))),
        );
        assert!(init.is_some());

        let err = std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout");
        let timed_out = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder.clone(),
            2,
            Some(Err(err)),
        );
        assert!(timed_out.is_none());
        assert_eq!(children[&folder].entries[0].name, "a.md");
        assert_eq!(focused_folder.as_ref(), Some(&folder));
        assert_eq!(applied_gen[&folder], 1);

        let recovered = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder.clone(),
            3,
            Some(Ok((mk_rows(&folder, &["a.md", "b.md"]), treeops::CaseRecoveryReport::default()))),
        );
        assert_eq!(recovered.as_ref().map(|u| u.1), Some(Some(3)));
        assert_eq!(children[&folder].entries.len(), 2);

        let gone = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder.clone(),
            4,
            None,
        );
        assert_eq!(gone.as_ref().map(|u| u.1), Some(None));
        assert!(!children.contains_key(&folder));
        assert!(focused_folder.is_none());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn chained_external_renames_keep_tab_tree_and_name_prompt_on_final_folder() {
        chained_renames("plain", None);
    }

    /// The library's index still names the old folder, so the new one falls
    /// into the closed group of entries it does not list.
    #[cfg(feature = "shot")]
    #[test]
    fn a_name_box_stays_when_its_renamed_folder_is_no_longer_listed() {
        chained_renames("indexed", Some("- [A](A/)\n- [D](D/)\n"));
    }

    #[cfg(feature = "shot")]
    fn chained_renames(tag: &str, index: Option<&str>) {
        use gpui::EntityInputHandler as _;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let base = TempDir(
            marklore_core::paths::canonical_temp_dir()
                .join(format!("marklore-tree-chained-rename-{tag}-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&base.0);
        let lib = base.0.join("lib");
        let dir_a = lib.join("A");
        let dir_b = lib.join("B");
        let dir_c = lib.join("C");
        let dir_d = lib.join("D");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_d).unwrap();
        let note_a = dir_a.join("note.md");
        std::fs::write(&note_a, "# Note A\n").unwrap();
        std::fs::write(dir_d.join("other.md"), "# Other D\n").unwrap();
        if let Some(index) = index {
            std::fs::write(lib.join("_目录.md"), index).unwrap();
        }

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::treedialogs::bind_keys(cx);
            bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = base.0.join("settings.cfg");
        let lib_for_view = lib.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let mut s = Shell::new(None, Default::default(), style, "test-tree-chain", 18, settings_path, window, cx);
            s.sidebar_visible = true;
            let mut roots = LibraryRoots::default();
            roots.add(lib_for_view);
            let mut tree = Tree::new(roots, cx);
            tree.refresh_all(cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(gpui::size(px(1280.0), px(360.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![note_a.clone()], w, cx);
                let tree = s.tree.as_mut().unwrap();
                tree.toggle_child(dir_a.clone(), cx);
                tree.toggle_child(dir_d.clone(), cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_name_prompt(crate::treedialogs::NamePromptKind::CreateNote, dir_a.clone(), "", w, cx);
                let inp = s.tree_input.clone();
                inp.update(cx, |f, cx| f.replace_text_in_range(None, "new-note", w, cx));
                assert!(s.tree_input.read(cx).is_focused(w));
                assert!(s.tree.as_ref().unwrap().unlisted_open.is_empty());
                s.stop_disk_watch();
            });
            w.draw(cx).clear(cx);
        });

        std::fs::rename(&dir_a, &dir_b).unwrap();
        std::fs::rename(&dir_b, &dir_c).unwrap();
        std::fs::rename(&dir_d, &dir_b).unwrap();
        let batch = crate::watch::Batch {
            changes: vec![
                crate::watch::Change { path: dir_a.clone(), action: crate::watch::Action::RenamedFrom },
                crate::watch::Change { path: dir_b.clone(), action: crate::watch::Action::RenamedTo },
                crate::watch::Change { path: dir_b.clone(), action: crate::watch::Action::RenamedFrom },
                crate::watch::Change { path: dir_c.clone(), action: crate::watch::Action::RenamedTo },
                crate::watch::Change { path: dir_d.clone(), action: crate::watch::Action::RenamedFrom },
                crate::watch::Change { path: dir_b.clone(), action: crate::watch::Action::RenamedTo },
            ],
            renames: vec![
                (dir_a.clone(), dir_b.clone()),
                (dir_b.clone(), dir_c.clone()),
                (dir_d.clone(), dir_b.clone()),
            ],
            ..Default::default()
        };
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.on_disk_batch(batch, w, cx));
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let s = shell.read(cx);
            assert!(s.tabs.iter().any(|t| t.path == dir_c.join("note.md")));
            assert_eq!(s.tree.as_ref().unwrap().unlisted_open.contains(&lib), index.is_some());
            assert_eq!(
                s.tree.as_ref().unwrap().editing,
                Some(TreeEditing::New { parent: dir_c.clone(), child: false })
            );
            assert!(matches!(
                &s.tree_dialog,
                Some(crate::treedialogs::TreeDialog::NamePrompt { folder, .. }) if *folder == dir_c
            ));
            assert_eq!(s.tree_input.read(cx).text, "new-note");
            assert!(s.tree_input.read(cx).is_focused(w));
        });

        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.submit_tree_dialog(w, cx));
        });
        vcx.run_until_parked();
        assert!(dir_c.join("new-note.md").is_file());
        assert!(!dir_b.join("new-note.md").exists());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn transient_relist_timeout_keeps_name_prompt_until_confirmed_absent() {
        use gpui::EntityInputHandler as _;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let base = TempDir(
            marklore_core::paths::canonical_temp_dir()
                .join(format!("marklore-tree-relist-timeout-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&base.0);
        let lib = base.0.join("lib");
        let sub = lib.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.md"), "# A\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::treedialogs::bind_keys(cx);
            bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = base.0.join("settings.cfg");
        let lib_for_view = lib.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let mut s = Shell::new(None, Default::default(), style, "test-tree-timeout", 18, settings_path, window, cx);
            s.stop_disk_watch();
            s.sidebar_visible = true;
            let mut roots = LibraryRoots::default();
            roots.add(lib_for_view);
            let mut tree = Tree::new(roots, cx);
            tree.refresh_all(cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(gpui::size(px(1280.0), px(360.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.tree.as_mut().unwrap().toggle_child(sub.clone(), cx);
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_name_prompt(crate::treedialogs::NamePromptKind::CreateNote, sub.clone(), "", w, cx);
                let inp = s.tree_input.clone();
                inp.update(cx, |f, cx| f.replace_text_in_range(None, "draft", w, cx));
                assert!(s.tree_input.read(cx).is_focused(w));
            });
            w.draw(cx).clear(cx);
        });

        // The answer to a request for a folder: what is read now, that it is gone, or a timeout.
        enum Answer {
            Read,
            Gone,
            Timeout,
        }
        let answer = |s: &mut Shell, folder: &Path, generation: u64, answer: Answer, cx: &mut Context<Shell>| {
            let tree = s.tree.as_mut().unwrap();
            tree.relisting += 1;
            *tree.relisting_folders.entry(folder.to_path_buf()).or_default() += 1;
            let epoch = tree.listing_epoch;
            let other_formats = crate::settings::current().other_formats;
            let result = match answer {
                Answer::Read => tree_badges::load_folder_rows(&lib, folder, other_formats, false, &[]),
                Answer::Gone => None,
                Answer::Timeout => Some(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "network timeout"))),
            };
            s.apply_relist_results(epoch, generation, other_formats, vec![(folder.to_path_buf(), result, false)], cx);
        };
        let retries = |s: &Shell| s.tree.as_ref().unwrap().unread.get(&sub).map(|u| u.made);

        // First relist fails with a transient timeout: cache and name prompt stay.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let [oldest, older, newer, newest] = [(); 4].map(|_| s.tree.as_mut().unwrap().next_cache_gen());
                answer(s, &sub, newer, Answer::Timeout, cx);
                assert_eq!(retries(s), Some(1));
                // A late older answer does not stand for the one that failed, and a retry is
                // set once at a time.
                answer(s, &sub, oldest, Answer::Read, cx);
                assert_eq!(retries(s), Some(1));
                answer(s, &sub, older, Answer::Gone, cx);
                assert_eq!(retries(s), Some(1));
                assert!(s.tree.as_ref().unwrap().children.contains_key(&sub));
                answer(s, &sub, newest, Answer::Timeout, cx);
                assert_eq!(retries(s), Some(1));
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree.as_ref().unwrap().children.contains_key(&sub));
            assert_eq!(
                s.tree.as_ref().unwrap().editing,
                Some(TreeEditing::New { parent: sub.clone(), child: false })
            );
            assert!(matches!(
                &s.tree_dialog,
                Some(crate::treedialogs::TreeDialog::NamePrompt { folder, .. }) if *folder == sub
            ));
            assert_eq!(s.tree_input.read(cx).text, "draft");
            assert!(s.tree_input.read(cx).is_focused(w));
        });

        // The folder is read again by itself: the rows are new, the typed name stays.
        std::fs::write(sub.join("b.md"), "# B\n").unwrap();
        vcx.executor().advance_clock(std::time::Duration::from_secs(2));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let s = shell.read(cx);
            assert!(s.tree.as_ref().unwrap().unread.is_empty());
            assert!(s.tree.as_ref().unwrap().children[&sub].entries.iter().any(|e| e.name == "b.md"));
            assert_eq!(
                s.tree.as_ref().unwrap().editing,
                Some(TreeEditing::New { parent: sub.clone(), child: false })
            );
            assert_eq!(s.tree_input.read(cx).text, "draft");
            assert!(s.tree_input.read(cx).is_focused(w));
        });

        // Once the folder is actually gone, the retry cancels the name prompt and takes the
        // folder's row away.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let generation = s.tree.as_mut().unwrap().next_cache_gen();
                answer(s, &sub, generation, Answer::Timeout, cx);
            });
            w.draw(cx).clear(cx);
        });
        std::fs::remove_dir_all(&sub).unwrap();
        vcx.executor().advance_clock(std::time::Duration::from_secs(2));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(s.tree.as_ref().unwrap().editing.is_none());
            assert!(s.tree_dialog.is_none());
            assert!(!s.tree.as_ref().unwrap().children.contains_key(&sub));
            assert!(s.tree.as_ref().unwrap().find_folder_rows(&lib).unwrap().entries.iter().all(|e| e.name != "sub"));
            assert!(retries(s).is_none());
        });

        // Folders that fail one after the other are read again together, and a folder that
        // went away with all it held leaves the list it was in.
        let top = lib.join("top");
        let inner = [top.join("x"), top.join("y")];
        for folder in &inner {
            std::fs::create_dir_all(folder).unwrap();
        }
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| s.tree.as_mut().unwrap().relist(Some(vec![lib.clone()]), cx));
        });
        vcx.run_until_parked();
        for folder in std::iter::once(&top).chain(&inner) {
            vcx.update(|_, cx| {
                shell.update(cx, |s, cx| s.tree.as_mut().unwrap().toggle_child(folder.clone(), cx));
            });
            vcx.run_until_parked();
        }
        let shows_top = |s: &Shell| {
            s.tree.as_ref().unwrap().find_folder_rows(&lib).unwrap().entries.iter().any(|e| e.name == "top")
        };
        let fail_both = |s: &mut Shell, cx: &mut Context<Shell>| {
            for folder in &inner {
                let generation = s.tree.as_mut().unwrap().next_cache_gen();
                answer(s, folder, generation, Answer::Timeout, cx);
            }
            s.tree.as_ref().unwrap().cache_gen_seq
        };
        let failed = vcx.update(|_, cx| shell.update(cx, |s, cx| fail_both(s, cx)));
        vcx.executor().advance_clock(std::time::Duration::from_secs(2));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            let tree = s.tree.as_ref().unwrap();
            assert!(tree.unread.is_empty());
            assert_eq!(tree.cache_gen_seq, failed + 1, "one request for both");
            assert!(shows_top(s));
        });
        // The retry of a folder that is back meanwhile does not take the other's.
        let fail = |s: &mut Shell, folder: &Path, cx: &mut Context<Shell>| {
            let generation = s.tree.as_mut().unwrap().next_cache_gen();
            answer(s, folder, generation, Answer::Timeout, cx);
        };
        vcx.update(|_, cx| shell.update(cx, |s, cx| fail(s, &inner[0], cx)));
        vcx.executor().advance_clock(std::time::Duration::from_millis(1500));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                let generation = s.tree.as_mut().unwrap().next_cache_gen();
                answer(s, &inner[0], generation, Answer::Read, cx);
                fail(s, &inner[1], cx);
            });
        });
        for left in [1, 0] {
            vcx.executor().advance_clock(std::time::Duration::from_secs(1));
            vcx.run_until_parked();
            vcx.update(|_, cx| assert_eq!(shell.read(cx).tree.as_ref().unwrap().unread.len(), left));
        }
        // Also with no listing kept of the folder between them.
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                fail_both(s, cx);
                s.tree.as_mut().unwrap().children.remove(&top);
            });
        });
        std::fs::remove_dir_all(&top).unwrap();
        vcx.executor().advance_clock(std::time::Duration::from_secs(2));
        vcx.run_until_parked();
        vcx.update(|_, cx| assert!(!shows_top(shell.read(cx))));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_name_box_stays_when_its_note_goes_under_a_folded_page() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = std::env::temp_dir().join("marklore-tree-name-folded").join("settings.cfg");
        // A tree belongs to a shell, so the shell's own context builds it.
        cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let lib = PathBuf::from("vault");
            let mut roots = LibraryRoots::default();
            roots.add(lib.clone());
            let mut tree = Tree::new(roots, cx);
            let (page, note) = (lib.join("a.md"), lib.join("b.md"));
            let listing = |depth: usize| FolderRows {
                entries: vec![mk_entry(&lib, "a.md", "A", false, 0), mk_entry(&lib, "b.md", "B", false, depth)],
                extra_notes: Vec::new(),
                listed: None,
                index_name: None,
                index_missing: 0,
                heading: None,
                child_indexes: HashMap::new(),
                listed_folders: HashSet::new(),
                links: FolderLinks::default(),
                unreadable: Vec::new(),
                cache_gen: 0,
            };
            tree.folded_pages.insert(page.clone());
            tree.children.insert(lib.clone(), listing(0));
            tree.editing = Some(TreeEditing::Rename(note));
            tree.show_edited_row();
            tree.rebuild();
            assert!(tree.editing_target_present());
            assert!(tree.folded_pages.contains(&page));

            tree.children.insert(lib.clone(), listing(1));
            tree.show_edited_row();
            tree.rebuild();
            assert!(tree.editing_target_present());
            assert!(tree.folded_pages.is_empty());
            Shell::new(None, Default::default(), style, "test-tree-name-folded", 18, settings_path, window, cx)
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn closed_unlisted_group_stays_closed_on_reread_until_another_open_or_reveal() {
        let dir = std::env::temp_dir().join(format!("marklore-tree-unlisted-closed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let lib = lib.canonicalize().unwrap();
        let listed = lib.join("listed.md");
        let u1 = lib.join("u1.md");
        let u2 = lib.join("u2.md");
        std::fs::write(lib.join("_目录.md"), "# Lib\n\n- [Listed](listed.md)\n").unwrap();
        std::fs::write(&listed, "# Listed\n").unwrap();
        std::fs::write(&u1, "# U1\n").unwrap();
        std::fs::write(&u2, "# U2\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        cx.run_until_parked();

        shell
            .update(&mut cx, |s, w, cx| {
                s.open(&u1, crate::editor::OpenDisposition::Default, w, cx);
                assert!(s.tree.as_ref().unwrap().unlisted_open.contains(&lib));
                s.tree.as_mut().unwrap().toggle_unlisted(&lib, cx);
                assert!(!s.tree.as_ref().unwrap().unlisted_open.contains(&lib));
                s.tree.as_mut().unwrap().refresh_all(cx);
            })
            .unwrap();
        cx.run_until_parked();

        shell
            .update(&mut cx, |s, w, cx| {
                assert!(!s.tree.as_ref().unwrap().unlisted_open.contains(&lib));
                s.open(&u2, crate::editor::OpenDisposition::Default, w, cx);
                assert!(s.tree.as_ref().unwrap().unlisted_open.contains(&lib));
                s.tree.as_mut().unwrap().toggle_unlisted(&lib, cx);
                assert!(!s.tree.as_ref().unwrap().unlisted_open.contains(&lib));
                s.tree.as_mut().unwrap().refresh_all(cx);
            })
            .unwrap();
        cx.run_until_parked();

        shell
            .update(&mut cx, |s, _, cx| {
                assert!(!s.tree.as_ref().unwrap().unlisted_open.contains(&lib));
                s.tree.as_mut().unwrap().reveal(&u2, cx);
                assert!(s.tree.as_ref().unwrap().unlisted_open.contains(&lib));
            })
            .unwrap();

        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tree_drop_with_affected_links_asks_and_handles_only_move_update_and_undo() {
        let base = Library::new("drop-links");
        let lib = base.path();
        let dest = lib.join("Dest");
        std::fs::create_dir_all(&dest).unwrap();
        let target = lib.join("Target.md");
        let linker = lib.join("Linker.md");
        let root_idx = lib.join("_目录.md");
        let dest_idx = dest.join("_目录.md");
        let root_before = "# Lib\n\n- [Target](Target.md)\n- [Linker](Linker.md)\n- [Dest](Dest/)\n";
        let root_after = "# Lib\n\n- [Linker](Linker.md)\n- [Dest](Dest/)\n";
        let dest_before = "# Dest\n";
        let dest_after = "# Dest\n\n- [Target](Target.md)\n";
        let linker_before = "# Linker\n\nSee [Target](Target.md).\n";
        let linker_after = "# Linker\n\nSee [Target](Dest/Target.md).\n";
        std::fs::write(&target, "# Target\n\nBody.\n").unwrap();
        std::fs::write(&linker, linker_before).unwrap();
        std::fs::write(&root_idx, root_before).unwrap();
        std::fs::write(&dest_idx, dest_before).unwrap();

        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = base.shown(&mut cx);
        let drop_into = |vcx: &mut gpui::VisualTestContext, from: &Path, to: &Path| {
            vcx.update(|w, cx| {
                w.draw(cx).clear(cx);
                shell.update(cx, |s, cx| {
                    let tree = s.tree.as_ref().unwrap();
                    let entry = tree
                        .rows
                        .iter()
                        .find(|r| r.entry.path == from)
                        .unwrap()
                        .entry
                        .clone();
                    let target_pos = tree.row_bounds.borrow()[to].center();
                    s.tree_drag_start(&entry, w, cx);
                    assert!(s.tree_drag_end(Some(target_pos), w, cx));
                });
            });
            vcx.run_until_parked();
        };
        let moved_target = dest.join("Target.md");

        // Drop opens the Move AskLinks dialog naming Linker.md and leaves files untouched.
        drop_into(vcx, &target, &dest);
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let Some(crate::treedialogs::TreeDialog::AskLinks { kind, affected, .. }) = &s.tree_dialog else {
                    panic!("expected move AskLinks dialog");
                };
                assert_eq!(*kind, crate::treedialogs::AskLinksKind::Move);
                assert_eq!(affected.len(), 1);
                assert!(marklore_core::backlinks::same_path(&affected[0].path, &linker));
                assert_eq!(affected[0].name, "Linker.md");
                assert_eq!(affected[0].links, 1);
                assert!(target.exists() && !moved_target.exists());
                s.close_tree_dialog(w, cx);
                assert!(s.tree_dialog.is_none());
            });
        });
        assert!(target.exists() && !moved_target.exists());
        assert_eq!(std::fs::read_to_string(&linker).unwrap(), linker_before);

        // "Only move" moves Target.md and updates indexes while leaving Linker.md unchanged; undo restores all.
        drop_into(vcx, &target, &dest);
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.submit_ask_links_without_rewriting(w, cx)));
        vcx.run_until_parked();
        assert!(!target.exists() && moved_target.exists());
        assert_eq!(std::fs::read_to_string(&linker).unwrap(), linker_before);
        assert_eq!(std::fs::read_to_string(&root_idx).unwrap(), root_after);
        assert_eq!(std::fs::read_to_string(&dest_idx).unwrap(), dest_after);
        vcx.update(|w, cx| {
            assert!(shell.update(cx, |s, cx| s.perform_undo_move(w, cx)));
        });
        vcx.run_until_parked();
        assert!(target.exists() && !moved_target.exists());
        assert_eq!(std::fs::read_to_string(&linker).unwrap(), linker_before);
        assert_eq!(std::fs::read_to_string(&root_idx).unwrap(), root_before);
        assert_eq!(std::fs::read_to_string(&dest_idx).unwrap(), dest_before);

        // "Update links" moves Target.md, rewrites Linker.md, and updates indexes; one undo restores all.
        drop_into(vcx, &target, &dest);
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.submit_tree_dialog(w, cx)));
        vcx.run_until_parked();
        assert!(!target.exists() && moved_target.exists());
        assert_eq!(std::fs::read_to_string(&linker).unwrap(), linker_after);
        assert_eq!(std::fs::read_to_string(&root_idx).unwrap(), root_after);
        assert_eq!(std::fs::read_to_string(&dest_idx).unwrap(), dest_after);
        vcx.update(|w, cx| {
            assert!(shell.update(cx, |s, cx| s.perform_undo_move(w, cx)));
        });
        vcx.run_until_parked();
        assert!(target.exists() && !moved_target.exists());
        assert_eq!(std::fs::read_to_string(&linker).unwrap(), linker_before);
        assert_eq!(std::fs::read_to_string(&root_idx).unwrap(), root_before);
        assert_eq!(std::fs::read_to_string(&dest_idx).unwrap(), dest_before);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tree_drop_without_affected_links_moves_immediately_and_undoes() {
        let base = Library::new("drop-no-links");
        let lib = base.path();
        let dest = lib.join("Dest");
        std::fs::create_dir_all(&dest).unwrap();
        let plain = lib.join("Plain.md");
        let root_idx = lib.join("_目录.md");
        let dest_idx = dest.join("_目录.md");
        let root_before = "# Lib\n\n- [Plain](Plain.md)\n- [Dest](Dest/)\n";
        let root_after = "# Lib\n\n- [Dest](Dest/)\n";
        let dest_before = "# Dest\n";
        let dest_after = "# Dest\n\n- [Plain](Plain.md)\n";
        std::fs::write(&plain, "# Plain\n\nNo links.\n").unwrap();
        std::fs::write(&root_idx, root_before).unwrap();
        std::fs::write(&dest_idx, dest_before).unwrap();

        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = base.shown(&mut cx);
        let moved_plain = dest.join("Plain.md");
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            shell.update(cx, |s, cx| {
                let tree = s.tree.as_ref().unwrap();
                let entry = tree
                    .rows
                    .iter()
                    .find(|r| r.entry.path == plain)
                    .unwrap()
                    .entry
                    .clone();
                let target_pos = tree.row_bounds.borrow()[&dest].center();
                s.tree_drag_start(&entry, w, cx);
                assert!(s.tree_drag_end(Some(target_pos), w, cx));
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(shell.read(cx).tree_dialog.is_none());
        });
        assert!(!plain.exists() && moved_plain.exists());
        assert_eq!(std::fs::read_to_string(&root_idx).unwrap(), root_after);
        assert_eq!(std::fs::read_to_string(&dest_idx).unwrap(), dest_after);

        vcx.update(|w, cx| {
            assert!(shell.update(cx, |s, cx| s.perform_undo_move(w, cx)));
        });
        vcx.run_until_parked();
        assert!(plain.exists() && !moved_plain.exists());
        assert_eq!(std::fs::read_to_string(&root_idx).unwrap(), root_before);
        assert_eq!(std::fs::read_to_string(&dest_idx).unwrap(), dest_before);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tree_scroll_scales_proportionally_when_ui_size_changes() {
        let prev_settings = crate::settings::current();
        let mut s = prev_settings.clone();
        s.ui_size = 12;
        crate::settings::set(s.clone());
        let base = Library::new("tree-ui-scale");
        let lib = base.path();
        for i in 0..220 {
            std::fs::write(lib.join(format!("n{i:03}.md")), "# Note\n").unwrap();
        }
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = base.shown(&mut cx);
        vcx.simulate_resize(gpui::size(px(1200.0), px(600.0)));
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            let tree = s.tree.as_ref().unwrap();
            assert!(tree.rows.len() > 200, "rows={}", tree.rows.len());
            tree.scroll.0.borrow().base_handle.set_offset(gpui::point(px(0.0), px(-2814.0)));
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();

        let rh12 = crate::shell_style::ui_scale_for(12).row_h;
        let rh16 = crate::shell_style::ui_scale_for(16).row_h;
        assert_eq!((rh12, rh16), (28.0, 34.0));
        let top_before = vcx.update(|_, cx| {
            let y = -f32::from(shell.read(cx).tree.as_ref().unwrap().scroll.0.borrow().base_handle.offset().y);
            y / rh12
        });
        assert!((top_before - 100.5).abs() < 0.05, "top_before={top_before}");

        s.ui_size = 16;
        crate::settings::set(s);
        vcx.update(|w, cx| {
            shell.update(cx, |sh, cx| {
                if let Some(tree) = sh.tree.as_mut() {
                    tree.rows_rev = tree.rows_rev.wrapping_add(1);
                }
                cx.notify();
            });
            w.refresh();
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let (y_after, top_after) = vcx.update(|_, cx| {
            let y = -f32::from(shell.read(cx).tree.as_ref().unwrap().scroll.0.borrow().base_handle.offset().y);
            (y, y / rh16)
        });
        assert!((y_after - 3417.0).abs() < 1.0, "expected ~3417.0, got {y_after}");
        assert!((top_after - top_before).abs() < 0.05, "before={top_before} after={top_after}");

        crate::settings::set(prev_settings);
    }
}
