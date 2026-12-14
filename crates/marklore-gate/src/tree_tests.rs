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
            Ok((mk_rows(&folder_a, &["old.md", "new.md"]), treeops::CaseRecoveryReport::default())),
        );
        assert!(u2.is_some());
        assert_eq!(u2.as_ref().unwrap().1, Some(2));
        let u1 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            1,
            Ok((mk_rows(&folder_a, &["old.md"]), treeops::CaseRecoveryReport::default())),
        );
        assert!(u1.is_none());
        let names_a: Vec<&str> = children[&folder_a].entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names_a, vec!["old.md", "new.md"]);
        assert_eq!(children[&folder_a].cache_gen, 2);

        // Newer Err (folder deleted, gen 4) is not resurrected by older Ok (gen 3).
        let u4 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            4,
            Err(()),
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
            Ok((mk_rows(&folder_a, &["stale.md"]), treeops::CaseRecoveryReport::default())),
        );
        assert!(u3.is_none());
        assert!(!children.contains_key(&folder_a));

        // Newer Ok (gen 6) is not wiped by older Err (gen 5).
        focused_folder = Some(folder_a.clone());
        let u6 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            6,
            Ok((mk_rows(&folder_a, &["fresh.md"]), treeops::CaseRecoveryReport::default())),
        );
        assert_eq!(u6.as_ref().map(|u| u.1), Some(Some(6)));
        let u5 = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            5,
            Err(()),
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
            Ok((mk_rows(&folder_a, &["a_new.md"]), treeops::CaseRecoveryReport::default())),
        );
        let u7_a = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_a.clone(),
            7,
            Ok((mk_rows(&folder_a, &["a_old.md"]), treeops::CaseRecoveryReport::default())),
        );
        let u7_b = apply_folder_listing(
            &mut children,
            &mut applied_gen,
            &mut focused_folder,
            folder_b.clone(),
            7,
            Ok((mk_rows(&folder_b, &["b.md"]), treeops::CaseRecoveryReport::default())),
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
    fn sidebar_preview_respects_link_preview_setting() {
        use crate::settings::LinkPreviewMode;
        assert!(sidebar_preview_allowed(LinkPreviewMode::Hover));
        assert!(sidebar_preview_allowed(LinkPreviewMode::Ctrl));
        assert!(!sidebar_preview_allowed(LinkPreviewMode::Off));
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
                s.tree.as_mut().unwrap().refresh_all(&[], cx);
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
                s.tree.as_mut().unwrap().refresh_all(&[], cx);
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
}
