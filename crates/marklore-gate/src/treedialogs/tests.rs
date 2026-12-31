#[cfg(test)]
pub(crate) mod suite {
    use super::super::*;
    use super::super::queue::*;
    #[cfg(feature = "shot")]
    use marklore_core::i18n::t_plural;

    fn no_twins() -> treeops::CaseTwins {
        treeops::CaseTwins::read::<&Path>([])
    }

    type Moves = Vec<(PathBuf, PathBuf)>;

    /// The table `moved-paths.tsv` in the folder `lib`: the moves, the names
    /// in other letter case they leave behind, and each path with where it is
    /// afterwards.
    pub(crate) fn moved_paths(lib: &Path) -> (Moves, treeops::CaseTwins, Moves) {
        let at = |rel: &str| rel.split('/').fold(lib.to_path_buf(), |path, name| path.join(name));
        let moves = ["A.md", "Box", "Long.md"].map(|name| (at(name), at("Done").join(name))).to_vec();
        let rows = include_str!("../../../marklore-core/tests/fixtures/rules/moved-paths.tsv")
            .lines()
            .skip(1)
            .map(|row| {
                let (path, after) = row.split_once('\t').unwrap();
                (at(path), at(after))
            })
            .collect();
        (moves, no_twins().with(lib, "a.md").with(lib, "box"), rows)
    }

    /// The table through everything that keeps a path and follows a move.
    #[test]
    fn moved_paths_through_all_that_keep_one() {
        use crate::linkpreview::PeekLocation;
        use crate::linkpreview::float_win::{PeekHistory, PeekHistoryEntry};
        use crate::tree::TreeEditing;
        let lib = marklore_core::paths::canonical_temp_dir().join("marklore-moved-paths");
        let (moves, twins, rows) = moved_paths(&lib);
        let steps = move_paths(&moves);
        for (path, after) in rows {
            // The write queue: an image insert and an index page write.
            let mut queue = TreeWriteQueue::new(None);
            queue.push_back(TreeOpJob::ImportAssets {
                editor: gpui::WeakEntity::new_invalid(),
                note: path.clone(),
                start: Box::new(|_, _, _| unreachable!("only its note is looked at")),
            });
            queue.push_back(TreeOpJob::IndexPageEffect {
                editor: gpui::WeakEntity::new_invalid(),
                moved: MovedSince::default(),
                write: Box::new(|_: &MovedSince| unreachable!("only its paths are looked at")),
            });
            queue.remap_queued_paths(&steps, &twins);
            assert!(matches!(queue.pop_front(), Some(TreeOpJob::ImportAssets { note, .. }) if note == after), "{path:?}");
            assert!(
                matches!(queue.pop_front(), Some(TreeOpJob::IndexPageEffect { moved, .. }) if moved.path(&path) == after),
                "{path:?}"
            );
            // The renames another program made, as the open notes follow them.
            let batch = crate::watch::Batch { renames: moves.clone(), twins: twins.clone(), ..Default::default() };
            let plan = crate::extsync::plan(&batch, std::slice::from_ref(&lib), std::slice::from_ref(&path));
            let followed = plan.moved.into_iter().next().map(|(_, to)| to);
            assert_eq!(followed, (after != path).then(|| after.clone()), "{path:?}");
            // The settings and the library folders, without the `\\?\` that
            // the folder of the test has: so they are saved.
            let plain = crate::appshell::plain_path;
            let text = |path: &Path| plain(path).to_string_lossy().into_owned();
            let mut settings = crate::settings::Settings::default();
            settings.search_exclude = vec![text(&path)];
            settings.ai_libraries = vec![text(&path)];
            settings.follow_moves(&moves, &twins);
            assert_eq!(settings.search_exclude, [text(&after)]);
            assert_eq!(settings.ai_libraries, [text(&after)]);
            let mut roots = crate::settings::LibraryRoots::default();
            roots.add(path.clone());
            roots.follow_moves(&moves, &twins);
            assert_eq!(roots.paths().next().map(plain), Some(plain(&after)));
            // The recent notes; from the Recycle Bin's side, what goes along
            // with a move goes with the moved entry when that is deleted.
            let mut recent = crate::appshell::Recent { entries: vec![plain(&path)] };
            recent.rename(&moves, &twins);
            assert_eq!(recent.entries, [plain(&after)]);
            let mut recent = crate::appshell::Recent { entries: vec![plain(&path)] };
            for (gone, _) in &moves {
                recent.remove_under(gone, &twins);
            }
            assert_eq!(recent.entries.is_empty(), after != path, "{path:?}");
            // The way back in the floating window.
            let entry = |path: &Path| PeekHistoryEntry {
                path: path.to_path_buf(),
                location: PeekLocation::Top,
                scroll_item: 0,
                scroll_offset: 0.0,
            };
            let mut history = PeekHistory::default();
            history.push(entry(&path));
            history.follow_moves(&steps, &twins);
            assert_eq!(history.go_back(entry(&lib)), Some(entry(&after)));
            // The row being renamed in the tree.
            let mut editing = TreeEditing::Rename(path.clone());
            editing.remap(&steps, &twins);
            assert_eq!(editing, TreeEditing::Rename(after));
        }
    }

    /// The table through a window: what an operation left behind moves its
    /// tabs, its recent notes and the image inserts that wait.
    #[cfg(feature = "shot")]
    #[test]
    fn moved_paths_through_the_window() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-moved-window-{}", std::process::id()));
        let (moves, case_twins, rows) = moved_paths(&dir);
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, window, cx| {
            let notes: Moves = rows.into_iter().filter(|(path, _)| path.extension().is_some()).collect();
            let plain = |path: &PathBuf| crate::appshell::plain_path(path);
            s.recent.entries = notes.iter().map(|(path, _)| plain(path)).collect();
            let editors: Vec<_> = notes.iter().map(|(path, _)| {
                let ed = reload_test_editor(path.clone(), "draft\n", cx);
                s.insert_tab(path.clone(), ed.clone(), false, cx);
                s.tree_queue.push_back(TreeOpJob::ImportAssets {
                    editor: ed.downgrade(),
                    note: path.clone(),
                    start: Box::new(|_, _, _| unreachable!("only its note is looked at")),
                });
                ed
            }).collect();
            show_batch_error(s, treeops::BatchError::Incomplete {
                message: "rollback".into(),
                undo: None,
                moves,
                case_twins,
            }, window, cx);
            // The recent list names a path once, whatever its letter case.
            let mut listed = std::collections::HashSet::new();
            let recent: Vec<_> = notes.iter().map(|(_, after)| plain(after))
                .filter(|after| listed.insert(after.to_string_lossy().to_lowercase()))
                .collect();
            assert_eq!(s.recent.entries, recent);
            assert!(matches!(s.tree_queue.pop_front(), Some(TreeOpJob::AiWrite { .. })));
            for (ed, (_, after)) in editors.iter().zip(&notes) {
                assert_eq!(s.tabs[s.index_of(ed.entity_id()).unwrap()].path, *after);
                assert_eq!(ed.read(cx).file, *after);
                assert!(matches!(s.tree_queue.pop_front(), Some(TreeOpJob::ImportAssets { note, .. }) if note == *after));
            }
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The same table for the Recycle Bin: the open and the recent notes that
    /// go with a deleted entry are those that would go along with its move.
    #[cfg(feature = "shot")]
    #[test]
    fn trashed_paths_through_the_window() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-trashed-window-{}", std::process::id()));
        let (moves, twins, rows) = moved_paths(&dir);
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, window, cx| {
            let notes: Moves = rows.into_iter().filter(|(path, _)| path.extension().is_some()).collect();
            let plain = |path: &PathBuf| crate::appshell::plain_path(path);
            s.recent.entries = notes.iter().map(|(path, _)| plain(path)).collect();
            for (path, _) in &notes {
                let ed = reload_test_editor(path.clone(), "saved\n", cx);
                s.insert_tab(path.clone(), ed, false, cx);
            }
            s.activate(0, window, cx);
            for (gone, _) in &moves {
                s.recent_trashed(gone, &twins, cx);
                s.close_trashed_tabs(gone, &twins, window, cx);
            }
            let stay: Vec<_> = notes.iter().filter(|(path, after)| path == after).map(|(path, _)| path.clone()).collect();
            let open: Vec<_> = s.tabs.iter().filter(|tab| !tab.is_start()).map(|tab| tab.path.clone()).collect();
            assert_eq!(open.len(), stay.len());
            assert!(stay.iter().all(|path| open.contains(path)), "{open:?}");
            assert_eq!(s.recent.entries, stay.iter().map(plain).collect::<Vec<_>>());
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Unsaved changes in `a.md` do not keep `A.md` beside it from the Recycle
    /// Bin: the job gets as far as the system, which has none here.
    #[cfg(all(feature = "shot", target_os = "linux"))]
    #[test]
    fn changes_in_a_note_in_other_letter_case_do_not_keep_one_from_the_recycle_bin() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-trash-twin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let (upper, lower) = (lib.join("A.md"), lib.join("a.md"));
        std::fs::write(&upper, "upper\n").unwrap();
        std::fs::write(&lower, "lower\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell =
            crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![lib.clone()]), false);
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![lower.clone()], w, cx);
                let ed = s.editor().cloned().unwrap();
                ed.update(cx, |e, cx| e.replace_text_in_memory("edited\n".into(), cx));
            })
            .unwrap();
        for (target, kept) in [(&upper, false), (&lower, true)] {
            shell
                .update(&mut cx, |s, w, cx| {
                    s.toast = None;
                    enqueue_tree_op(s, TreeOpJob::TrashEntry { root: lib.clone(), target_path: target.clone() }, w, cx);
                })
                .unwrap();
            cx.run_until_parked();
            shell
                .update(&mut cx, |s, _, _| {
                    assert!(!s.tree_ops_busy());
                    assert_eq!(s.toast.as_ref().unwrap().message.contains("a.md"), kept, "{target:?}");
                })
                .unwrap();
        }
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_menu_entries_match_electron_for_note_root_and_subfolder() {
        let note = TreeMenuTarget {
            path: PathBuf::from("lib/a.md"),
            name: "a.md".into(),
            folder: PathBuf::from("lib"),
            is_dir: false,
            top: None,
            is_index: false,
            index_path: None,
            heading: None,
            mismatch: false,
            missing_count: 0,
            has_subpages: false,
        };
        let labels: Vec<&str> = build_tree_menu_entries(&note, None, &[])
            .iter()
            .filter_map(|e| match e {
                TreeMenuEntry::Item { label, .. } => Some(*label),
                TreeMenuEntry::Separator => None,
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                "打开",
                "复制链接",
                "新建子页",
                "重命名…",
                "移动到…",
                reveal_label(),
                "撤销上次改名/移动",
                trash_label(),
            ]
        );

        let mismatched = TreeMenuTarget { mismatch: true, ..note.clone() };
        let mismatched_entries = build_tree_menu_entries(&mismatched, None, &[]);
        assert!(find_tree_menu_entry(&mismatched_entries, "unify").is_some());
        assert!(find_tree_menu_entry(&mismatched_entries, "export-subpages").is_none());
        let parent_note = TreeMenuTarget { has_subpages: true, ..note.clone() };
        let parent_entries = build_tree_menu_entries(&parent_note, None, &[]);
        assert!(find_tree_menu_entry(&parent_entries, "export-subpages").is_some());
        assert!(mismatched_entries.iter().any(|e| matches!(
            e,
            TreeMenuEntry::Item { label: "统一名字…", action: TreeMenuAction::UnifyNames, disabled: false, .. }
        )));

        let idx = TreeMenuTarget { is_index: true, ..note.clone() };
        let idx_entries = build_tree_menu_entries(&idx, None, &[]);
        assert!(matches!(
            idx_entries.iter().find(|e| matches!(e, TreeMenuEntry::Item { action: TreeMenuAction::CreateChildPage, .. })),
            Some(TreeMenuEntry::Item { disabled: true, .. })
        ));
        assert!(matches!(
            idx_entries.iter().find(|e| matches!(e, TreeMenuEntry::Item { action: TreeMenuAction::MoveTo, .. })),
            Some(TreeMenuEntry::Item { disabled: true, .. })
        ));
        assert!(matches!(
            idx_entries.iter().find(|e| matches!(e, TreeMenuEntry::Item { action: TreeMenuAction::RepairIndex, .. })),
            Some(TreeMenuEntry::Item { label: "修复不存在的条目…", disabled: true, .. })
        ));

        let idx_broken = TreeMenuTarget { is_index: true, missing_count: 2, ..note };
        let idx_broken_entries = build_tree_menu_entries(&idx_broken, None, &[]);
        assert!(find_tree_menu_entry(&idx_broken_entries, "repair-index").is_some());

        let root = TreeMenuTarget {
            path: PathBuf::from("lib"),
            name: "lib".into(),
            folder: PathBuf::from("lib"),
            is_dir: true,
            top: Some(TreeTop::Library { at: 0, len: 1 }),
            is_index: false,
            index_path: None,
            heading: None,
            mismatch: false,
            missing_count: 0,
            has_subpages: false,
        };
        let root_labels: Vec<&str> = build_tree_menu_entries(&root, None, &[])
            .iter()
            .filter_map(|e| match e {
                TreeMenuEntry::Item { label, .. } => Some(*label),
                TreeMenuEntry::Separator => None,
            })
            .collect();
        assert_eq!(
            root_labels,
            vec!["建立 _目录.md", "聚焦此文件夹", "新建笔记", "新建文件夹", reveal_label(), "导出文件夹…", "上移", "下移", "移出笔记库", "统一名字…", "撤销上次改名/移动"]
        );

        let root_indexed = TreeMenuTarget {
            index_path: Some(PathBuf::from("lib/_目录.md")),
            missing_count: 1,
            ..root.clone()
        };
        let root_indexed_entries = build_tree_menu_entries(&root_indexed, None, &[]);
        assert!(find_tree_menu_entry(&root_indexed_entries, "open-index").is_some());
        assert!(find_tree_menu_entry(&root_indexed_entries, "repair-index").is_some());
        assert!(find_tree_menu_entry(&root_indexed_entries, "reveal-index").is_some());
        assert!(find_tree_menu_entry(&root_indexed_entries, "copy-index-link").is_some());
        assert!(find_tree_menu_entry(&root_indexed_entries, "create-index").is_none());

        let outside_unindexed = TreeMenuTarget {
            top: Some(TreeTop::Outside),
            ..root
        };
        let outside_entries = build_tree_menu_entries(&outside_unindexed, None, &[]);
        assert!(find_tree_menu_entry(&outside_entries, "create-index").is_none());
        assert!(find_tree_menu_entry(&outside_entries, "export-folder").is_some());

        let sub = TreeMenuTarget {
            path: PathBuf::from(r"D:\lib\outputs"),
            name: "outputs".into(),
            folder: PathBuf::from(r"D:\lib"),
            is_dir: true,
            top: None,
            is_index: false,
            index_path: None,
            heading: None,
            mismatch: false,
            missing_count: 0,
            has_subpages: false,
        };
        let sub_normal = build_tree_menu_entries(&sub, None, &[]);
        assert!(find_tree_menu_entry(&sub_normal, "export-folder").is_some());
        assert!(matches!(
            sub_normal.iter().find(|e| matches!(e, TreeMenuEntry::Item { action: TreeMenuAction::ToggleExclude, .. })),
            Some(TreeMenuEntry::Item { label: "不参与搜索和反向链接", disabled: false, .. })
        ));
        assert!(matches!(
            sub_normal.iter().find(|e| matches!(e, TreeMenuEntry::Item { action: TreeMenuAction::UnifyNames, .. })),
            Some(TreeMenuEntry::Item {
                label: "统一名字…",
                detail: Some(d),
                disabled: false,
                ..
            }) if d == "文件名、目录条目和标题统一为笔记的标题"
        ));
        let excl = vec![r"D:\lib\outputs".to_string()];
        let sub_excl = build_tree_menu_entries(&sub, None, &excl);
        assert!(matches!(
            sub_excl.iter().find(|e| matches!(e, TreeMenuEntry::Item { action: TreeMenuAction::ToggleExclude, .. })),
            Some(TreeMenuEntry::Item { label: "恢复参与搜索和反向链接", disabled: false, .. })
        ));
        let child = TreeMenuTarget {
            path: PathBuf::from(r"D:\lib\outputs\run1"),
            name: "run1".into(),
            folder: PathBuf::from(r"D:\lib\outputs"),
            ..sub.clone()
        };
        let child_excl = build_tree_menu_entries(&child, None, &excl);
        assert!(matches!(
            child_excl.iter().find(|e| matches!(e, TreeMenuEntry::Item { action: TreeMenuAction::ToggleExclude, .. })),
            Some(TreeMenuEntry::Item { label: "上级文件夹已不参与搜索", disabled: true, .. })
        ));
        assert!(find_tree_menu_entry(&sub_normal, "create-index").is_some());
        assert!(find_tree_menu_entry(&sub_normal, "open-index").is_none());
        assert!(find_tree_menu_entry(&sub_normal, "repair-index").is_none());
        assert!(find_tree_menu_entry(&sub_normal, "reveal-index").is_none());
        assert!(find_tree_menu_entry(&sub_normal, "copy-index-link").is_none());

        let sub_indexed = TreeMenuTarget {
            index_path: Some(PathBuf::from(r"D:\lib\outputs\SUMMARY.md")),
            missing_count: 2,
            ..sub
        };
        let sub_indexed_entries = build_tree_menu_entries(&sub_indexed, None, &[]);
        assert!(find_tree_menu_entry(&sub_indexed_entries, "open-index").is_some());
        assert!(find_tree_menu_entry(&sub_indexed_entries, "repair-index").is_some());
        assert!(find_tree_menu_entry(&sub_indexed_entries, "reveal-index").is_some());
        assert!(find_tree_menu_entry(&sub_indexed_entries, "copy-index-link").is_some());
        assert!(find_tree_menu_entry(&sub_indexed_entries, "create-index").is_none());
    }

    #[test]
    fn tree_op_job_is_save_close_matches_closing_variants_only() {
        let ed_id = gpui::EntityId::from(1u64);
        let anchor = crate::history::NavAnchor {
            block: 0,
            in_source: false,
            offset_y: 0.0,
            caret_path: None,
            caret_at: 0,
            target_id: None,
        };
        assert!(!TreeOpJob::SaveNote {
            editor_id: ed_id,
            rename_heading: true,
            after: SaveAfter::None,
            report: None,
        }
        .is_save_close());
        assert!(TreeOpJob::SaveNote {
            editor_id: ed_id,
            rename_heading: true,
            after: SaveAfter::ConfirmClose(crate::shell::AfterClose::Tab),
            report: None,
        }
        .is_save_close());
        assert!(!TreeOpJob::SaveNote {
            editor_id: ed_id,
            rename_heading: false,
            after: SaveAfter::SaveAsClose(None, Default::default()),
            report: None,
        }
        .is_save_close());
        assert!(TreeOpJob::SaveNote {
            editor_id: ed_id,
            rename_heading: false,
            after: SaveAfter::SaveAsClose(Some(crate::shell::AfterClose::Window), Default::default()),
            report: None,
        }
        .is_save_close());
        assert!(!TreeOpJob::SaveAsOther {
            editor_id: ed_id,
            focus: Default::default(),
            target: PathBuf::from("a.md"),
            folder: PathBuf::from("."),
            root: None,
            text: String::new(),
            overwrite_id: None,
            after: None,
        }
        .is_save_close());
        assert!(TreeOpJob::SaveAsOther {
            editor_id: ed_id,
            focus: Default::default(),
            target: PathBuf::from("a.md"),
            folder: PathBuf::from("."),
            root: None,
            text: String::new(),
            overwrite_id: None,
            after: Some(crate::shell::AfterClose::Tab),
        }
        .is_save_close());
        assert!(!TreeOpJob::SavedHeadingRename {
            editor_id: ed_id,
            fallback_path: PathBuf::from("a.md"),
            expected_source_id: None,
            heading: "H".into(),
            previous: "P".into(),
            anchor: anchor.clone(),
            after_close: None,
        }
        .is_save_close());
        assert!(TreeOpJob::SavedHeadingRename {
            editor_id: ed_id,
            fallback_path: PathBuf::from("a.md"),
            expected_source_id: None,
            heading: "H".into(),
            previous: "P".into(),
            anchor,
            after_close: Some(crate::shell::AfterClose::Window),
        }
        .is_save_close());
    }

    #[test]
    fn save_as_target_matches_picker_extension_for_overwrite_decision() {
        let dir = PathBuf::from(r"D:\notes");
        let existing = dir.join("Target.v2.md");
        let fake_id = treeops::FileIdentity {
            volume_or_dev: 1,
            file_id: 2,
            size: 3,
            modified: None,
            born: None,
        };
        let picked_with_ext = crate::appshell::save_as_target(&existing, None, &[]).unwrap();
        assert_eq!(picked_with_ext, crate::appshell::SaveAsTarget::Other(existing.clone()));
        let crate::appshell::SaveAsTarget::Other(resolved) = picked_with_ext else { unreachable!() };
        assert_eq!(resolved, existing);
        assert_eq!(
            save_as_overwrite_id(&existing, &resolved, Some(fake_id.clone())),
            Some(fake_id.clone())
        );
        assert_eq!(save_as_overwrite_id(&existing, &resolved, None), None);

        let typed_without_ext = dir.join("Target.v2");
        let appended = crate::appshell::save_as_target(&typed_without_ext, None, &[]).unwrap();
        assert_eq!(appended, crate::appshell::SaveAsTarget::Other(existing));
        let crate::appshell::SaveAsTarget::Other(resolved) = appended else { unreachable!() };
        assert_ne!(resolved, typed_without_ext);
        assert_eq!(save_as_overwrite_id(&typed_without_ext, &resolved, Some(fake_id)), None);
    }

    #[test]
    fn same_path_save_as_with_conflict_or_picker_overwrite_returns_overwrite_id() {
        let dir = std::env::temp_dir().join(format!("marklore-same-saveas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("note.md");
        std::fs::write(&target, "disk\n").unwrap();
        let disk_id = treeops::path_identity(&target).unwrap();
        let picker_id = treeops::FileIdentity {
            volume_or_dev: 9,
            file_id: 99,
            size: 5,
            modified: None,
            born: None,
        };

        // Normal same-path Save As without picker overwrite or conflict uses SaveNote.
        assert_eq!(same_path_save_as_overwrite_id(&target, &target, None, false, false), None);

        // Picker overwrite uses picker identity when chosen has an openable extension.
        assert_eq!(
            same_path_save_as_overwrite_id(&target, &target, Some(picker_id.clone()), false, false),
            Some(Some(picker_id.clone()))
        );

        // Scripted active conflict falls back to current disk identity without picker overwrite.
        assert_eq!(
            same_path_save_as_overwrite_id(&target, &target, None, true, true),
            Some(Some(disk_id))
        );

        let typed_without_ext = dir.join("note");
        assert_eq!(
            same_path_save_as_overwrite_id(&typed_without_ext, &target, Some(picker_id), false, false),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn conflict_save_as_without_extension_does_not_overwrite_unconfirmed() {
        let dir = std::env::temp_dir().join(format!("marklore-conflict-saveas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("note.md");
        std::fs::write(&target, "disk\n").unwrap();
        let picker_id = treeops::FileIdentity {
            volume_or_dev: 9,
            file_id: 99,
            size: 5,
            modified: None,
            born: None,
        };

        let typed_without_ext = dir.join("note");
        assert_eq!(
            same_path_save_as_overwrite_id(&typed_without_ext, &target, None, true, false),
            None
        );
        assert_eq!(
            same_path_save_as_overwrite_id(&typed_without_ext, &target, None, true, true),
            None
        );
        assert_eq!(
            same_path_save_as_overwrite_id(&target, &target, None, true, false),
            None
        );
        assert_eq!(
            same_path_save_as_overwrite_id(&target, &target, Some(picker_id.clone()), true, false),
            Some(Some(picker_id))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_as_other_updates_last_move_draft_undo() {
        let dir = std::env::temp_dir().join(format!("marklore-saveas-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("note.md");
        std::fs::write(&target, "external disk\n").unwrap();
        let disk_id = treeops::file_identity(&target);
        let backups = dir.join("backups");
        let last_move_path = dir.join("last-move");
        let backup = backups.join("draft.bak");
        std::fs::create_dir_all(&backups).unwrap();
        std::fs::write(&backup, b"before\n").unwrap();

        let saved_text = "saved via save as\n";
        let batch = treeops::UndoBatch {
            kind: treeops::UndoKind::Rename {
                name: "old.md".into(),
                to: "note.md".into(),
            },
            moves: Vec::new(),
            move_ids: Vec::new(),
            writes: Vec::new(),
            draft_undos: vec![treeops::DraftUndoRecord {
                path: target.clone(),
                before: marklore_core::backups::sha256_hex(b"before\n"),
                after: marklore_core::backups::sha256_hex(saved_text.as_bytes()),
                backup,
                after_backup: None,
                inverse_edits: Vec::new(),
                saved_id: None,
                file_id: None,
            }],
            links: false,
            anchors: Vec::new(),
            earlier: None,
        };

        let (wrote, saved_id, updated) = write_save_as_other_and_update_undo(
            None,
            &target,
            saved_text,
            &backups,
            disk_id.as_ref(),
            Some(batch),
            &last_move_path,
        )
        .unwrap();

        assert!(wrote);
        assert!(saved_id.is_some());
        let updated = updated.expect("expected updated UndoBatch");
        assert_eq!(updated.draft_undos[0].saved_id, saved_id);
        let loaded = treeops::UndoBatch::load(&last_move_path).expect("persisted last_move");
        assert_eq!(loaded.draft_undos[0].saved_id, saved_id);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_after_is_closing_matches_closing_save_paths() {
        assert!(!SaveAfter::None.is_closing());
        assert!(!SaveAfter::SaveAsClose(None, Default::default()).is_closing());
        assert!(SaveAfter::ConfirmClose(crate::shell::AfterClose::Tab).is_closing());
        assert!(SaveAfter::ConfirmClose(crate::shell::AfterClose::Window).is_closing());
        assert!(SaveAfter::SaveAsClose(Some(crate::shell::AfterClose::Tab), Default::default()).is_closing());
        assert!(SaveAfter::SaveAsClose(Some(crate::shell::AfterClose::Window), Default::default()).is_closing());
    }

    #[test]
    fn sync_ai_moves_and_trash_update_store_and_report_store_errors() {
        let tmp = marklore_core::paths::canonical_temp_dir().join(format!("marklore-treedialogs-ai-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = marklore_ai::store::Store::new(tmp.join("ai"));
        let note_a = tmp.join("Notes").join("A.md");
        let note_b = tmp.join("Notes").join("B.md");
        store
            .change_marks(&note_a, |m| {
                m.push(serde_json::json!({"id": "m1", "quote": "q", "text": "t"}));
                Ok(())
            })
            .unwrap();
        assert_eq!(sync_ai_moves(&store, &[(note_a.clone(), note_b.clone())], &no_twins(), &[]), None);
        assert!(store.marks_of(&note_a).unwrap()["marks"].as_array().unwrap().is_empty());
        assert_eq!(store.marks_of(&note_b).unwrap()["marks"][0]["id"], "m1");

        assert_eq!(sync_ai_trash(&store, &note_b, &no_twins()), None);
        assert!(store.marks_of(&note_b).unwrap()["marks"].as_array().unwrap().is_empty());
        let trashed_dir = tmp.join("ai").join("marks").join("trashed");
        assert!(std::fs::read_dir(&trashed_dir).unwrap().next().is_some());

        // Broken store (a file where its marks folder belongs) logs and returns
        // user-facing error text. A store folder that is itself a file would
        // read as an empty store on Windows, which reports the missing parent
        // as not found.
        let broken_path = tmp.join("broken");
        std::fs::create_dir_all(&broken_path).unwrap();
        std::fs::write(broken_path.join("marks"), b"x").unwrap();
        let broken = marklore_ai::store::Store::new(broken_path);
        let move_err = sync_ai_moves(&broken, &[(note_a, note_b.clone())], &no_twins(), &[]).unwrap();
        assert!(move_err.contains("同步 AI 标记失败"), "unexpected move err: {move_err}");
        let trash_err = sync_ai_trash(&broken, &note_b, &no_twins()).unwrap();
        assert!(trash_err.contains("同步 AI 标记失败"), "unexpected trash err: {trash_err}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn undo_toast_uses_nine_second_duration_and_plain_uses_five() {
        assert_eq!(show_toast_duration_ms(true), 9000);
        assert_eq!(show_toast_duration_ms(false), 5000);
    }

    #[test]
    fn save_error_conflict_helper_reads_diverged_disk_only_for_external_change() {
        let dir = std::env::temp_dir().join(format!("marklore-save-err-conflict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.md");
        std::fs::write(&file, "external disk\n").unwrap();

        let backups = dir.join("backups");
        let ext_en = marklore_core::library::SaveNoteError::ExternalChange(
            "“note.md” was just changed by another program; not saved".to_string(),
        );
        let ext_zh = marklore_core::library::SaveNoteError::ExternalChange(
            "“note.md”刚被其他程序修改，未保存".to_string(),
        );
        let other = marklore_core::library::SaveNoteError::Other(
            "“note.md”刚被其他程序修改，未保存".to_string(),
        );

        assert!(ext_en.is_external_change());
        assert!(ext_zh.is_external_change());
        assert!(!other.is_external_change());

        assert_eq!(
            read_conflict_disk_on_save_error(&file, "old baseline\n", &ext_en),
            Some("external disk\n".to_string())
        );
        assert_eq!(
            read_conflict_disk_on_save_error(&file, "external disk\n", &ext_en),
            None
        );
        assert_eq!(
            read_conflict_disk_on_save_error(&file, "old baseline\n", &other),
            None
        );

        let typed_err = marklore_core::library::save_note_with_identity_typed(
            None,
            &file,
            "old baseline\n",
            "local edit\n",
            &backups,
        )
        .unwrap_err();
        assert!(typed_err.is_external_change());
        assert_eq!(
            read_conflict_disk_on_save_error(&file, "old baseline\n", &typed_err),
            Some("external disk\n".to_string())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_dialog_focus_orders_and_clamps_correctly() {
        // PickFolderFocus: Input -> Cancel -> Move -> Input when candidates exist; skips Move when empty.
        let mut f = PickFolderFocus::Input;
        f = f.step(false, true, false);
        assert_eq!(f, PickFolderFocus::Cancel);
        f = f.step(false, true, false);
        assert_eq!(f, PickFolderFocus::Move);
        f = f.step(false, true, false);
        assert_eq!(f, PickFolderFocus::Input);
        f = f.step(true, true, false);
        assert_eq!(f, PickFolderFocus::Move);
        assert_eq!(PickFolderFocus::Move.clamp(false), PickFolderFocus::Cancel);
        assert_eq!(PickFolderFocus::Cancel.step(false, false, false), PickFolderFocus::Input);

        // AskLinksFocus: Children -> Cancel -> Only -> Ok -> Children (footer_only keeps Children untouched).
        let mut l = AskLinksFocus::Ok;
        l = l.step(false, true, true, false);
        assert_eq!(l, AskLinksFocus::Children);
        assert_eq!(l.step(false, true, true, true), AskLinksFocus::Children);
        l = l.step(false, true, true, false);
        assert_eq!(l, AskLinksFocus::Cancel);
        l = l.step(false, true, true, false);
        assert_eq!(l, AskLinksFocus::Only);
        l = l.step(false, true, true, false);
        assert_eq!(l, AskLinksFocus::Ok);
        assert_eq!(AskLinksFocus::Only.clamp(true, false), AskLinksFocus::Ok);

        // AskUnifyFocus: disabled Ok when 0 notes starts on Cancel and skips Ok.
        assert_eq!(AskUnifyFocus::initial(false), AskUnifyFocus::Cancel);
        assert_eq!(AskUnifyFocus::initial(true), AskUnifyFocus::Ok);
        assert_eq!(AskUnifyFocus::Ok.clamp(true, false), AskUnifyFocus::Cancel);
        assert_eq!(AskUnifyFocus::Cancel.step(false, true, false, false), AskUnifyFocus::Deep);

        // PickIndexIssueFocus
        assert_eq!(PickIndexIssueFocus::initial(true), PickIndexIssueFocus::Ok);
        assert_eq!(PickIndexIssueFocus::initial(false), PickIndexIssueFocus::Cancel);
        assert_eq!(PickIndexIssueFocus::Ok.step(false, true), PickIndexIssueFocus::Cancel);

        // AskIndexRepairFocus: Relocate -> Create -> Cancel fallback order; Tab visits Remove, Cancel, Create, Relocate.
        assert_eq!(AskIndexRepairFocus::initial(true, true), AskIndexRepairFocus::Relocate);
        assert_eq!(AskIndexRepairFocus::initial(true, false), AskIndexRepairFocus::Create);
        assert_eq!(AskIndexRepairFocus::initial(false, false), AskIndexRepairFocus::Cancel);
        let mut r = AskIndexRepairFocus::Remove;
        r = r.step(false, true, true);
        assert_eq!(r, AskIndexRepairFocus::Cancel);
        r = r.step(false, true, true);
        assert_eq!(r, AskIndexRepairFocus::Create);
        r = r.step(false, true, true);
        assert_eq!(r, AskIndexRepairFocus::Relocate);
        r = r.step(false, true, true);
        assert_eq!(r, AskIndexRepairFocus::Remove);
    }

    #[test]
    fn characterize_tree_dialog_typed_focus_stepping() {
        // PickFolderFocus: backward wrap, footer_only single-button [Cancel], and missing Move.
        assert_eq!(PickFolderFocus::Input.step(true, false, false), PickFolderFocus::Cancel);
        assert_eq!(PickFolderFocus::Cancel.step(true, false, false), PickFolderFocus::Input);
        assert_eq!(PickFolderFocus::Move.step(false, false, false), PickFolderFocus::Cancel);
        assert_eq!(PickFolderFocus::Input.step(false, true, true), PickFolderFocus::Input);
        assert_eq!(PickFolderFocus::Cancel.step(false, true, true), PickFolderFocus::Move);
        assert_eq!(PickFolderFocus::Move.step(false, true, true), PickFolderFocus::Cancel);
        assert_eq!(PickFolderFocus::Cancel.step(false, false, true), PickFolderFocus::Cancel);
        assert_eq!(PickFolderFocus::Cancel.step(true, false, true), PickFolderFocus::Cancel);

        // AskLinksFocus: backward wrap, skipped Children/Only, footer_only, and missing Only.
        assert_eq!(AskLinksFocus::Cancel.step(true, false, false, false), AskLinksFocus::Ok);
        assert_eq!(AskLinksFocus::Ok.step(false, false, false, false), AskLinksFocus::Cancel);
        assert_eq!(AskLinksFocus::Only.step(false, true, false, false), AskLinksFocus::Cancel);
        assert_eq!(AskLinksFocus::Cancel.step(false, true, true, true), AskLinksFocus::Only);
        assert_eq!(AskLinksFocus::Ok.step(false, true, true, true), AskLinksFocus::Cancel);

        // AskUnifyFocus: single stop [Cancel] when !has_deep && !has_notes, backward wrap, footer_only.
        assert_eq!(AskUnifyFocus::Cancel.step(false, false, false, false), AskUnifyFocus::Cancel);
        assert_eq!(AskUnifyFocus::Cancel.step(true, false, false, false), AskUnifyFocus::Cancel);
        assert_eq!(AskUnifyFocus::Ok.step(false, false, false, false), AskUnifyFocus::Cancel);
        assert_eq!(AskUnifyFocus::Deep.step(false, true, true, true), AskUnifyFocus::Deep);
        assert_eq!(AskUnifyFocus::Deep.step(true, true, true, false), AskUnifyFocus::Ok);

        // PickIndexIssueFocus: single stop [Cancel] when !has_issues, wrap when has_issues.
        assert_eq!(PickIndexIssueFocus::Cancel.step(false, false), PickIndexIssueFocus::Cancel);
        assert_eq!(PickIndexIssueFocus::Cancel.step(true, false), PickIndexIssueFocus::Cancel);
        assert_eq!(PickIndexIssueFocus::Ok.step(false, false), PickIndexIssueFocus::Cancel);
        assert_eq!(PickIndexIssueFocus::Cancel.step(true, true), PickIndexIssueFocus::Ok);

        // AskIndexRepairFocus: backward wrap and skipped Create / Relocate.
        assert_eq!(AskIndexRepairFocus::Remove.step(true, true, true), AskIndexRepairFocus::Relocate);
        assert_eq!(AskIndexRepairFocus::Cancel.step(false, false, true), AskIndexRepairFocus::Relocate);
        assert_eq!(AskIndexRepairFocus::Relocate.step(true, false, true), AskIndexRepairFocus::Cancel);
        assert_eq!(AskIndexRepairFocus::Create.step(false, false, true), AskIndexRepairFocus::Cancel);
        assert_eq!(AskIndexRepairFocus::Create.step(false, true, false), AskIndexRepairFocus::Remove);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_tree_picker_candidate_arrows_clamp() {
        // Tree candidate picker arrows clamp at 0 and len - 1 (and no-op on empty / single).
        let mut cx = gpui::TestAppContext::single();
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test-picker-clamp",
                18,
                PathBuf::from("test-settings.cfg"),
                window,
                cx,
            )
        });
        let make_opts = |n: usize| -> Vec<FolderOption> {
            (0..n)
                .map(|i| FolderOption {
                    path: PathBuf::from(format!("f{i}")),
                    name: format!("f{i}"),
                    rel: format!("f{i}"),
                })
                .collect()
        };
        let selected = |vcx: &mut gpui::VisualTestContext, shell: &gpui::Entity<Shell>| {
            vcx.update(|_, cx| match &shell.read(cx).tree_dialog {
                Some(TreeDialog::PickFolder { selected_ix, .. }) => *selected_ix,
                _ => panic!("expected PickFolder"),
            })
        };

        // Empty list: stays 0.
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.tree_dialog = Some(TreeDialog::PickFolder {
                    source_path: PathBuf::from("a.md"),
                    source_name: "a.md".into(),
                    all_folders: Vec::new(),
                    filtered: Vec::new(),
                    selected_ix: 0,
                    scroll: ScrollHandle::new(),
                    last_query: String::new(),
                    kb_focus: PickFolderFocus::Input,
                });
                s.step_tree_picker(1, cx);
                s.step_tree_picker(-1, cx);
            });
        });
        assert_eq!(selected(vcx, &shell), 0);

        // Single item: stays 0 in both directions.
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                if let Some(TreeDialog::PickFolder { filtered, .. }) = &mut s.tree_dialog {
                    *filtered = make_opts(1);
                }
                s.step_tree_picker(1, cx);
            });
        });
        assert_eq!(selected(vcx, &shell), 0);
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.step_tree_picker(-1, cx)));
        assert_eq!(selected(vcx, &shell), 0);

        // Multi-item (3): clamps at top (0) and bottom (2).
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                if let Some(TreeDialog::PickFolder { filtered, selected_ix, .. }) = &mut s.tree_dialog {
                    *filtered = make_opts(3);
                    *selected_ix = 0;
                }
                s.step_tree_picker(-1, cx);
            });
        });
        assert_eq!(selected(vcx, &shell), 0);
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.step_tree_picker(1, cx)));
        assert_eq!(selected(vcx, &shell), 1);
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.step_tree_picker(1, cx)));
        assert_eq!(selected(vcx, &shell), 2);
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.step_tree_picker(1, cx)));
        assert_eq!(selected(vcx, &shell), 2);
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.step_tree_picker(-1, cx)));
        assert_eq!(selected(vcx, &shell), 1);
    }

    #[test]
    fn tree_menu_probe_reads_the_head_of_a_note_and_a_whole_index_page() {
        let dir = std::env::temp_dir().join(format!("marklore-tree-probe-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // > 64 KiB note: heading at top is found, content after 64 KiB is never read.
        let note_path = dir.join("old-name.md");
        let mut note_bytes = String::from("# 新标题\n\n");
        while note_bytes.len() < 128 * 1024 {
            note_bytes.push_str("padding line for bounded tree menu probe\n");
        }
        std::fs::write(&note_path, &note_bytes).unwrap();

        // An index page longer than that is read to its end.
        let folder = dir.join("closed");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("filler.md"), "# Filler\n").unwrap();
        let idx_path = folder.join("_目录.md");
        let mut idx_bytes = String::from("- [Missing Early](missing-early.md)\n");
        while idx_bytes.len() < (TREE_MENU_HEADING_CAP as usize) + 1024 {
            idx_bytes.push_str("  - [Filler](filler.md)\n");
        }
        idx_bytes.push_str("- [Missing Late](missing-late.md)\n- [Late](late.md)\n  - [Filler](filler.md)\n");
        std::fs::write(&idx_path, &idx_bytes).unwrap();
        std::fs::write(folder.join("late.md"), "# Late\n").unwrap();

        let note_target = TreeMenuTarget {
            path: note_path,
            name: "old-name.md".into(),
            folder: dir.clone(),
            is_dir: false,
            top: None,
            is_index: false,
            index_path: None,
            heading: None,
            mismatch: false,
            missing_count: 0,
            has_subpages: false,
        };
        let drafts = std::collections::HashMap::new();
        let note_probe = probe_tree_menu_target(&note_target, true, true, false, &drafts);
        assert_eq!(note_probe.heading.as_deref(), Some("新标题"));
        assert!(note_probe.mismatch);
        assert!(!note_probe.has_subpages);
        let late = TreeMenuTarget {
            path: folder.join("late.md"),
            name: "late.md".into(),
            folder: folder.clone(),
            ..note_target.clone()
        };
        assert!(probe_tree_menu_target(&late, true, true, false, &drafts).has_subpages);

        let dir_target = TreeMenuTarget {
            path: folder.clone(),
            name: "closed".into(),
            folder: dir.clone(),
            is_dir: true,
            top: None,
            is_index: false,
            index_path: None,
            heading: None,
            mismatch: false,
            missing_count: 0,
            has_subpages: false,
        };
        let dir_probe = probe_tree_menu_target(&dir_target, false, false, true, &drafts);
        assert_eq!(dir_probe.index_path.as_deref(), Some(idx_path.as_path()));
        assert_eq!(dir_probe.missing_count, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_as_stamp_and_index_guards_reject_diff_and_patch_targets() {
        for note in ["a.md", "b.markdown", "c.txt"] {
            assert!(should_stamp_save_as_target(Path::new(note)), "{note}");
            assert!(should_index_saved_file(Path::new(note)), "{note}");
        }
        for diff in ["a.diff", "b.patch", "C.DIFF", "D.PATCH"] {
            assert!(!should_stamp_save_as_target(Path::new(diff)), "{diff}");
            assert!(!should_index_saved_file(Path::new(diff)), "{diff}");
        }
    }

    #[test]
    fn default_names_follow_language_and_english_suffix_numbering_matches_zh() {
        assert_eq!(t(crate::appshell::UNTITLED), "未命名.md");
        assert_eq!(
            crate::appshell::untitled_path_named(1, "").file_name().and_then(|n| n.to_str()),
            Some("未命名.md")
        );
        let en_untitled = marklore_core::i18n::lookup_en(crate::appshell::UNTITLED).expect("en untitled");
        assert_eq!(en_untitled, "Untitled.md");
        assert_eq!(
            crate::appshell::untitled_path_named(1, en_untitled).file_name().and_then(|n| n.to_str()),
            Some("Untitled.md")
        );
        assert_eq!(marklore_core::i18n::lookup_en("新建文件夹"), Some("New folder"));
        assert_eq!(marklore_core::i18n::lookup_en("新页面名称"), Some("New page name"));
        assert_eq!(marklore_core::i18n::lookup_en("新文件夹名称"), Some("New folder name"));

        let dir = std::env::temp_dir().join(format!("marklore-default-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // English default note name gets "(2)" suffix on second creation in the same folder.
        assert_eq!(treeops::free_name(&dir, en_untitled, None).unwrap(), "Untitled.md");
        std::fs::write(dir.join("Untitled.md"), "# Untitled\n").unwrap();
        assert_eq!(treeops::free_name(&dir, en_untitled, None).unwrap(), "Untitled (2).md");
        std::fs::write(dir.join("Untitled (2).md"), "# Untitled (2)\n").unwrap();
        assert_eq!(treeops::free_name(&dir, en_untitled, None).unwrap(), "Untitled (3).md");

        // Chinese default note name keeps identical numbering behavior.
        assert_eq!(treeops::free_name(&dir, crate::appshell::UNTITLED, None).unwrap(), "未命名.md");
        std::fs::write(dir.join("未命名.md"), "# 未命名\n").unwrap();
        assert_eq!(treeops::free_name(&dir, crate::appshell::UNTITLED, None).unwrap(), "未命名 (2).md");

        // Folder uniqueness numbering works identically in English and Chinese.
        let en_folder = marklore_core::i18n::lookup_en("新建文件夹").unwrap();
        assert_eq!(treeops::free_name(&dir, en_folder, None).unwrap(), "New folder");
        std::fs::create_dir(dir.join("New folder")).unwrap();
        assert_eq!(treeops::free_name(&dir, en_folder, None).unwrap(), "New folder (2)");

        // User-typed names passed to create_entry_with_template are never translated.
        let backups = dir.join(".backups");
        let drafts = std::collections::HashMap::new();
        let (created_zh, _) = treeops::create_entry_with_template(
            &dir,
            &dir,
            "我的笔记",
            false,
            None,
            &drafts,
            &backups,
            None,
        )
        .unwrap();
        assert_eq!(created_zh.file_name().and_then(|n| n.to_str()), Some("我的笔记.md"));
        let (created_en, _) = treeops::create_entry_with_template(
            &dir,
            &dir,
            "Meeting Notes",
            false,
            None,
            &drafts,
            &backups,
            None,
        )
        .unwrap();
        assert_eq!(created_en.file_name().and_then(|n| n.to_str()), Some("Meeting Notes.md"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    pub(crate) fn tree_write_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(feature = "shot")]
    fn reload_test_editor(path: PathBuf, text: &str, cx: &mut App) -> gpui::Entity<crate::editor::Editor> {
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: gpui::px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        cx.new(|cx| crate::editor::Editor::from_text(path, text.into(), None, style, "test", 18, PathBuf::new(), cx))
    }

    #[cfg(feature = "shot")]
    #[test]
    fn cancelling_an_ordinary_save_as_keeps_the_pending_close() {
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, "settings.json".into(), None, false);
        shell.update(&mut cx, |s, window, cx| {
            let path = PathBuf::from("note.md");
            let ed = reload_test_editor(path.clone(), "text\n", cx);
            let ix = s.insert_tab(path, ed, false, cx);
            s.save_as_dialog(ix, None, window, cx);
            s.set_save_close_active(true);
            s.disk.quit_after_close = true;
        }).unwrap();
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        shell.update(&mut cx, |s, _, _| {
            assert!(s.has_pending_save_close());
            assert!(s.disk.quit_after_close);
        }).unwrap();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn save_as_resolves_breadcrumb_with_the_destination_root() {
        let _guard = tree_write_test_guard();
        let dir = std::env::temp_dir().join(format!("marklore-save-as-root-{}", std::process::id()));
        let lib = dir.join("library");
        std::fs::create_dir_all(&lib).unwrap();
        let root = lib.canonicalize().unwrap();
        let target = root.join("saved.md");
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![root.clone()]), false);
        let ed = shell.update(&mut cx, |s, window, cx| {
            let path = dir.join("outside.diff");
            let ed = reload_test_editor(path.clone(), "body\n", cx);
            let ix = s.insert_tab(path, ed.clone(), false, cx);
            s.enqueue_save_as_to(ix, &target, None, None, window, cx);
            ed
        }).unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let e = ed.read(cx);
            assert_eq!(e.file, target);
            assert_eq!(e.library_root.as_ref(), Some(&root));
            assert!(e.breadcrumb.active_roots().contains(&root));
        });
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn save_as_another_index_forgets_the_original_rename_and_redo_guard() {
        let _guard = tree_write_test_guard();
        for undone in [false, true] {
            let dir = std::env::temp_dir().join(format!("marklore-index-copy-{}-{undone}", std::process::id()));
            std::fs::create_dir_all(dir.join("copy")).unwrap();
            let root = dir.canonicalize().unwrap();
            let target = root.join("copy").join("SUMMARY.md");
            let mut cx = gpui::TestAppContext::single();
            let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![root.clone()]), false);
            let ed = shell.update(&mut cx, |s, window, cx| {
                let path = root.join("SUMMARY.md");
                let ed = reload_test_editor(path.clone(), "- [Page](Page.md)\n", cx);
                let tab = s.insert_tab(path, ed.clone(), false, cx);
                ed.update(cx, |e, _| {
                    e.mark_rename(None, crate::undo::RenameStep { move_id: 1, line: 0 });
                    assert!(e.undo.rename(1).is_some());
                    if undone {
                        let rev = e.doc_rev();
                        e.undo.rename_undone(1, rev);
                        assert!(e.undo.future.last().unwrap().rename.is_some());
                    }
                });
                s.enqueue_save_as_to(tab, &target, None, None, window, cx);
                ed
            }).unwrap();
            cx.run_until_parked();
            cx.update(|cx| ed.update(cx, |e, cx| {
                assert_eq!(e.file, target);
                assert!(e.undo.rename(1).is_none());
                assert!(!e.travel_rename(false, cx) && !e.travel_rename(true, cx));
            }));
            drop(cx);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn save_as_to_and_from_index_page_updates_tab_display_name() {
        let _guard = tree_write_test_guard();
        let dir = std::env::temp_dir().join(format!("marklore-save-as-index-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let root = dir.canonicalize().unwrap();
        let src = root.join("a.md");
        let idx_target = root.join("sub").join("_目录.md");
        let copy_target = root.join("sub").join("copy.md");
        std::fs::write(&src, "# Saved Guide\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![root.clone()]), false);
        let ix = shell
            .update(&mut cx, |s, window, cx| {
                let ed = reload_test_editor(src.clone(), "# Saved Guide\n", cx);
                let ix = s.insert_tab(src.clone(), ed, false, cx);
                s.enqueue_save_as_to(ix, &idx_target, None, None, window, cx);
                ix
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, window, cx| {
                assert!(s.tabs[ix].is_index_page());
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[ix]), "Saved Guide");
                s.enqueue_save_as_to(ix, &copy_target, None, None, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, _| {
                assert!(!s.tabs[ix].is_index_page());
                assert!(s.tabs[ix].index_heading.is_none());
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[ix]), "copy.md");
            })
            .unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn upgrade_generated_folder_tab_switches_display_name_to_index_heading() {
        let dir = std::env::temp_dir().join(format!("marklore-upgrade-gen-tab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("gen-dir");
        std::fs::create_dir_all(&folder).unwrap();
        let root = dir.canonicalize().unwrap();
        let folder = root.join("gen-dir");
        let index_path = folder.join("_目录.md");
        let text = "# Upgraded Title\n\n- [A](a.md)\n".to_string();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![root]), false);
        shell
            .update(&mut cx, |s, window, cx| {
                let (tab, ed) = s.make_generated_folder_tab(folder.clone(), cx);
                let ed_id = ed.entity_id();
                s.tabs.push(tab);
                let ix = s.tabs.len() - 1;
                s.activate(ix, window, cx);
                assert!(s.tabs[ix].is_generated_folder(cx));
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[ix]), "gen-dir");

                upgrade_generated_editor_tab(s, ed_id, index_path.clone(), text.clone(), window, cx);
                assert!(!s.tabs[ix].is_generated_folder(cx));
                assert!(s.tabs[ix].is_index_page());
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[ix]), "Upgraded Title");
            })
            .unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn indent_rereads_an_index_when_the_watcher_has_not_loaded_the_external_edit() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-indent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SUMMARY.md");
        let stale = "- [A](a.md)\n- [B](b.md)\n";
        let external = "- [Edited](a.md)\n- [B](b.md)\n";
        std::fs::write(&path, external).unwrap();
        std::fs::write(dir.join("a.md"), "a\n").unwrap();
        std::fs::write(dir.join("b.md"), "b\n").unwrap();
        let (index, text) = treeops::edit_tree_index(
            &dir, &dir, "b.md", &treeops::IndexEdit::Indent, &Default::default(), &dir.join("backups"),
        ).unwrap().unwrap();
        let twins = treeops::CaseTwins::read([&index]);
        let written = std::fs::read_to_string(&path).unwrap();
        assert_ne!(written, external);
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        let ed = shell.update(&mut cx, |s, _, cx| {
            let ed = reload_test_editor(path.clone(), stale, cx);
            s.insert_tab(path, ed.clone(), false, cx);
            apply_tree_index_rewrite(s, &index, text, &twins, cx);
            assert_eq!(ed.read(cx).note_text(), stale);
            ed
        }).unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(ed.read(cx).note_text(), written);
            assert_eq!(ed.read(cx).saved_text(), &written);
        });
        drop(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn two_tree_edits_on_an_outdated_tab_keep_the_latest_reread_and_respect_user_edits() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-two-rereads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SUMMARY.md");
        let stale = "- [A](a.md)\n- [B](b.md)\n- [C](c.md)\n";
        let external = "- [Edited](a.md)\n- [B](b.md)\n- [C](c.md)\n";
        std::fs::write(&path, external).unwrap();
        std::fs::write(dir.join("a.md"), "a\n").unwrap();
        std::fs::write(dir.join("b.md"), "b\n").unwrap();
        std::fs::write(dir.join("c.md"), "c\n").unwrap();
        treeops::edit_tree_index(
            &dir, &dir, "b.md", &treeops::IndexEdit::Indent, &Default::default(), &dir.join("backups"),
        ).unwrap().unwrap();
        let written1 = std::fs::read_to_string(&path).unwrap();
        treeops::edit_tree_index(
            &dir, &dir, "c.md", &treeops::IndexEdit::Indent, &Default::default(), &dir.join("backups"),
        ).unwrap().unwrap();
        let written2 = std::fs::read_to_string(&path).unwrap();
        assert_ne!(written1, external);
        assert_ne!(written2, written1);

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        let ed = shell.update(&mut cx, |s, _, cx| {
            let ed = reload_test_editor(path.clone(), stale, cx);
            let id = ed.entity_id();
            s.insert_tab(path.clone(), ed.clone(), false, cx);

            let read1 = gpui::Task::ready(Some(written1.clone()));
            crate::extsync::reread_rewritten_editor_from(&mut s.disk, id, path.clone(), stale.to_string(), read1, cx);
            let timer = cx.background_executor().timer(crate::shell_style::motion::FAST);
            let w2 = written2.clone();
            let read2 = cx.background_executor().spawn(async move {
                timer.await;
                Some(w2)
            });
            crate::extsync::reread_rewritten_editor_from(&mut s.disk, id, path.clone(), stale.to_string(), read2, cx);
            ed
        }).unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(crate::shell_style::motion::FAST);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(ed.read(cx).note_text(), written2);
            assert_eq!(ed.read(cx).saved_text(), &written2);
        });

        let user_edit = "- [User](a.md)\n- [B](b.md)\n- [C](c.md)\n";
        shell.update(&mut cx, |s, _, cx| {
            let id = ed.entity_id();
            let timer = cx.background_executor().timer(crate::shell_style::motion::FAST);
            let w1 = written1.clone();
            let read3 = cx.background_executor().spawn(async move {
                timer.await;
                Some(w1)
            });
            crate::extsync::reread_rewritten_editor_from(&mut s.disk, id, path.clone(), written2.clone(), read3, cx);
            ed.update(cx, |e, cx| {
                e.apply_document_text(user_edit.to_string(), true, cx);
            });
        }).unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(crate::shell_style::motion::FAST);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(ed.read(cx).note_text(), user_edit);
            assert!(ed.read(cx).has_changes());
        });
        drop(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn immediate_tree_index_reload_clears_conflict_notice() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-clear-conflict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SUMMARY.md");
        let before = "- [A](a.md)\n- [B](b.md)\n";
        std::fs::write(&path, before).unwrap();
        std::fs::write(dir.join("a.md"), "a\n").unwrap();
        std::fs::write(dir.join("b.md"), "b\n").unwrap();
        let (index, text) = treeops::edit_tree_index(
            &dir, &dir, "b.md", &treeops::IndexEdit::Indent, &Default::default(), &dir.join("backups"),
        ).unwrap().unwrap();
        let twins = treeops::CaseTwins::read([&index]);
        let written = std::fs::read_to_string(&path).unwrap();
        assert_ne!(written, before);

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, _, cx| {
            let ed = reload_test_editor(path.clone(), before, cx);
            let id = ed.entity_id();
            s.insert_tab(path, ed.clone(), false, cx);
            s.disk.conflicts.insert(
                id,
                crate::extsync::Conflict { disk: before.to_string(), hidden: false },
            );
            apply_tree_index_rewrite(s, &index, text, &twins, cx);
            assert_eq!(ed.read(cx).note_text(), written);
            assert!(!s.disk.conflicts.contains_key(&id));
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn index_edit_completion_keeps_a_newer_clean_reload() {
        gpui::TestAppContext::single().update(|cx| {
            let path = PathBuf::from("SUMMARY.md");
            let before = "- [A](a.md)\n- [B](b.md)\n";
            let written = "- [A](a.md)\n  - [B](b.md)\n";
            let newer = "- [Newer](newer.md)\n";
            let ed = reload_test_editor(path.clone(), before, cx);
            ed.update(cx, |ed, cx| {
                ed.apply_document_text(newer.to_owned(), false, cx);
                assert!(!ed.has_changes());
                assert!(!reload_clean_editor(ed, &path, Some(before), written, cx));
                assert_eq!(ed.note_text(), newer);
                assert_eq!(ed.saved_text().as_str(), newer);
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn backlink_repair_does_not_replace_an_active_composition() {
        gpui::TestAppContext::single().update(|cx| {
            let before = "a [T](old.md)\n";
            let ed = reload_test_editor("Note.md".into(), before, cx);
            ed.update(cx, |ed, cx| {
                ed.marked = Some(0..1);
                assert!(!ed.has_changes());
                ed.reload_external_text("a [T](new.md)\n", cx);
                assert_eq!(ed.marked, Some(0..1));
                assert_eq!(ed.saved_text().as_str(), before);
                assert_eq!(ed.note_text(), before);
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_repair_is_undoable_only_over_the_text_the_note_was_read_from() {
        gpui::TestAppContext::single().update(|cx| {
            let path = PathBuf::from("Note.md");
            let (before, repaired) = ("a [T](old.md)\n", "a [T](new.md)\n");
            let ed = reload_test_editor(path.clone(), before, cx);
            ed.update(cx, |ed, cx| {
                assert_eq!(take_repaired_text(ed, &path, Some(before.into()), repaired, cx), (true, 0));
                assert_eq!((ed.saved_text().as_str(), ed.note_text().as_str()), (repaired, repaired));
                assert_eq!(ed.undo.past.len(), 1);
            });

            // Another program had added a line that this note never read.
            let (other, repaired) = ("a [T](old.md)\nadded\n", "a [T](new.md)\nadded\n");
            let ed = reload_test_editor(path.clone(), before, cx);
            ed.update(cx, |ed, cx| {
                assert_eq!(take_repaired_text(ed, &path, Some(other.into()), repaired, cx), (true, 0));
                assert_eq!((ed.saved_text().as_str(), ed.note_text().as_str()), (repaired, repaired));
                assert!(ed.undo.past.is_empty(), "undo must not bring back text without the added line");
                assert!(!ed.has_changes());
            });
        });
    }

    #[test]
    fn a_write_right_after_a_repair_makes_it_no_undo_step() {
        let after = marklore_core::backups::sha256_hex(b"new\n");
        let base = |disk| repair_base(Some("old\n".into()), &after, disk);
        assert_eq!(base(Some("new\n")).as_deref(), Some("old\n"));
        assert_eq!(base(Some("\u{feff}new\r\n")), None);
        assert_eq!(base(Some("new\nadded\n")), None);
        assert_eq!(base(None), None);
    }

    #[test]
    fn repair_undo_distinguishes_original_formatting_from_a_later_change() {
        let plain = marklore_core::backups::sha256_hex(b"new\n");
        for disk in ["new\r\n", "\u{feff}new\n", "\u{feff}new\r\n"] {
            let original = marklore_core::backups::sha256_hex(disk.as_bytes());
            let before = Some(disk.replace("new", "old"));
            assert_eq!(repair_base(Some("old\n".into()), &plain, Some(disk)), None);
            assert_eq!(repair_base(before.clone(), &original, Some(disk)), before);
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn failed_repair_readback_keeps_disk_undo_and_warns_the_editor() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-repair-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Note.md");
        let before = "[T](old.md)\n";
        std::fs::write(&path, before).unwrap();
        let write = treeops::rewrite_note(&path, &dir.join(".backups"), |_| Some("[T](new.md)\n".into())).unwrap().unwrap();
        let batch = treeops::UndoBatch::repair(&path, &dir.join("new.md"), write);
        std::fs::remove_file(&path).unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, _, cx| {
            let ed = reload_test_editor(path.clone(), before, cx);
            s.insert_tab(path.clone(), ed.clone(), false, cx);
            apply_backlink_rewrite(s, ed.entity_id(), &path, batch.clone(), std::fs::read_to_string(&path).ok(), None, "success".into(), cx);
            assert_eq!(s.tree_queue.last_move(), Some(&batch));
            let warning = t("链接已修复，但无法重新读取文件，编辑器未更新");
            let toast = s.toast.as_ref().unwrap();
            assert_eq!(toast.move_id, Some(s.tree_queue.last_move_id()));
            assert_eq!(toast.message, warning);
            assert_eq!(ed.read(cx).status, warning);
            assert_eq!(ed.read(cx).note_text(), before);
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rewrite_an_open_note_did_not_take_is_told_once() {
        assert_eq!(rewrite_left_out(false, "old", Some("new")), 1);
        assert_eq!(rewrite_left_out(false, "old", None), 1);
        assert_eq!(rewrite_left_out(false, "new", Some("new")), 0, "the watcher had loaded it");
        assert_eq!(rewrite_left_out(true, "old", Some("new")), 0, "the draft patch counted itself");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_repair_left_out_while_typing_is_counted() {
        gpui::TestAppContext::single().update(|cx| {
            let path = PathBuf::from("Note.md");
            let (before, repaired) = ("a [T](old.md)\n", "a [T](new.md)\n");
            for read_from in [before, "another text\n"] {
                let ed = reload_test_editor(path.clone(), before, cx);
                ed.update(cx, |ed, cx| {
                    ed.marked = Some(0..1);
                    assert_eq!(take_repaired_text(ed, &path, Some(read_from.into()), repaired, cx), (false, 1));
                    assert_eq!(ed.marked, Some(0..1));
                    assert_eq!((ed.saved_text().as_str(), ed.note_text().as_str()), (before, before));
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn failed_rename_and_saved_heading_report_files_without_offering_undo_of_an_earlier_move() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-rename-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let backups = dir.join(".backups");
        let drafts = std::collections::HashMap::new();
        let scope = treeops::LinkScope { roots: std::slice::from_ref(&dir), excluded: &[] };
        let earlier = dir.join("Earlier.md");
        std::fs::write(&earlier, "# Earlier\n").unwrap();
        let plan = treeops::plan_library_move(&dir, &earlier, &dest, &drafts, scope).unwrap();
        let moved = treeops::execute_library_move_with_undo(scope, &plan, false, true, &drafts, &backups, None).unwrap();

        // A directory at the backup file path makes just this write fail on every platform.
        let note = dir.join("New.md");
        let old = b"# Old\n";
        std::fs::write(&note, old).unwrap();
        std::fs::create_dir_all(marklore_core::backups::backup_path(&backups, &note, old)).unwrap();
        let plan = treeops::plan_library_rename(&dir, &dir, "New.md", "New", &drafts, scope).unwrap();
        let treeops::CommitRenameOutcome::Committed(outcome) = treeops::execute_library_rename(
            &dir, scope, &plan, true, &drafts, &backups, None,
        ).unwrap() else { panic!("unchanged plan") };
        assert!(!outcome.rename.as_ref().unwrap().parts(&[]).achieved());
        assert_eq!(outcome.failed, ["New.md"]);
        assert!(outcome.undo.is_none());

        // Saving the heading succeeds, but its only backlink is on disk and cannot be updated.
        let other = dir.join("Other.md");
        let link = b"See [page](New.md#old)\n";
        std::fs::write(&note, "# New\n").unwrap();
        std::fs::write(&other, link).unwrap();
        std::fs::create_dir_all(marklore_core::backups::backup_path(&backups, &other, link)).unwrap();
        let (saved_plan, saved) = treeops::execute_saved_heading_rename(
            &dir, &note, "New", "Old", treeops::path_identity(&note).as_ref(),
            scope, true, &drafts, &backups, None,
        ).unwrap().unwrap();
        assert_eq!(saved.failed, ["Other.md"]);
        assert!(saved.undo.is_none() && saved.draft_patches.is_empty());

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, window, cx| {
            let previous = s.tree_queue.record_move(moved.undo.unwrap());
            let not_renamed = tf!("未改名为“{to_display}”", to_display => "New") + t("；")
                + &tf!("{count} 个文件未能更新：{names}", count => 1, names => "New.md");
            for (affected_len, update_links) in [(plan.affected.len(), true), (1, false)] {
                let _ = apply_rename_committed(s, &plan, outcome.clone(), OutcomeReloads::new(), None,
                    RenameSuccessKind::TreeOrIndex { affected_len, update_links },
                    None, None, window, cx);
                let toast = s.toast.as_ref().unwrap();
                assert_eq!(toast.message, not_renamed);
                assert!(toast.message.contains("New.md"));
                assert!(toast.move_id.is_none());
                assert_eq!(s.last_move_token(), Some(previous));
            }

            let ed = reload_test_editor(note.clone(), "# New\n", cx);
            s.insert_tab(note, ed.clone(), false, cx);
            let zero = t_plural(0, "已更新 {n} 篇笔记", "{n} note updated", "{n} notes updated");
            let expected = zero + t("；")
                + &tf!("{count} 个文件未能更新：{names}", count => 1, names => "Other.md");
            let _ = apply_rename_committed(s, &saved_plan, saved, OutcomeReloads::new(), None,
                RenameSuccessKind::SavedHeading { editor_id: ed.entity_id() }, None, None, window, cx);
            let toast = s.toast.as_ref().unwrap();
            assert_eq!(toast.message, expected);
            assert!(toast.message.contains("Other.md"));
            assert!(toast.move_id.is_none());
            assert_eq!(s.last_move_token(), Some(previous));
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn skipped_anchor_patch_alone_still_reports_the_conflict() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-anchor-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let (backups, last_move) = (dir.join(".backups"), dir.join("last-move"));
        let scope = treeops::LinkScope { roots: std::slice::from_ref(&dir), excluded: &[] };
        let moved = dir.join("Earlier.md");
        std::fs::write(&moved, "# Earlier\n").unwrap();
        let none = std::collections::HashMap::new();
        let plan = treeops::plan_library_move(&dir, &moved, &dest, &none, scope).unwrap();
        treeops::execute_library_move_with_undo(scope, &plan, false, true, &none, &backups, Some(&last_move)).unwrap();
        let earlier = treeops::UndoBatch::load(&last_move).unwrap();
        let note = dir.join("New.md");
        let other = dir.join("Other.md");
        let draft = "See [page](New.md#old)\n";
        std::fs::write(&note, "# New\n").unwrap();
        std::fs::write(&other, "See\n").unwrap();
        let drafts = std::collections::HashMap::from([(treeops::path_key(&other.to_string_lossy()), draft.to_owned())]);
        let (plan, outcome) = treeops::execute_saved_heading_rename(
            &dir, &note, "New", "Old", treeops::path_identity(&note).as_ref(),
            scope, true, &drafts, &backups, Some(&last_move),
        ).unwrap().unwrap();
        assert!(outcome.moves.is_empty() && outcome.disk_rewrites.is_empty());
        assert_eq!(outcome.draft_patches.len(), 1);
        let conflicts = outcome.draft_patches[0].edits.len();
        assert!(conflicts > 0);

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, window, cx| {
            let saved = reload_test_editor(note.clone(), "# New\n", cx);
            s.insert_tab(note, saved.clone(), false, cx);
            let ed = reload_test_editor(other.clone(), draft, cx);
            s.insert_tab(other, ed.clone(), false, cx);
            ed.update(cx, |e, _| e.marked = Some(0..1));
            let previous = s.tree_queue.record_move(earlier.clone());
            for kind in [
                RenameSuccessKind::SavedHeading { editor_id: saved.entity_id() },
                RenameSuccessKind::TreeOrIndex { affected_len: 1, update_links: true },
            ] {
                let generation = s.toast_gen;
                outcome.undo.as_ref().unwrap().save(&last_move).unwrap();
                assert_ne!(treeops::UndoBatch::load(&last_move).as_ref(), Some(&earlier));
                let deferred = apply_rename_committed(s, &plan, outcome.clone(), OutcomeReloads::new(),
                    None, kind, None, None, window, cx);
                assert_eq!(ed.read(cx).note_text(), draft);
                assert!(s.toast_gen > generation);
                let zero = t_plural(0, "已更新 {n} 篇笔记", "{n} note updated", "{n} notes updated");
                let conflict = t_plural(
                    conflicts,
                    "{n} 处与正在输入的内容冲突，已保留你的输入",
                    "{n} edit conflicted with your typing and kept your input",
                    "{n} edits conflicted with your typing and kept your input",
                );
                assert_eq!(s.toast.as_ref().unwrap().message, zero + t("；") + &conflict);

                // Nothing changed: the move before it is still the one to undo.
                assert!(s.toast.as_ref().unwrap().move_id.is_none());
                assert_eq!(s.last_move_token(), Some(previous));
                assert_eq!(s.tree_queue.last_move(), Some(&earlier));
                let (undo, id, updates) = deferred.unwrap();
                assert_eq!(id, previous);
                let (kept, warning) = save_last_move(undo, updates, &backups, &last_move);
                assert!(warning.is_none());
                assert_eq!(kept.as_ref(), Some(&earlier));
                assert_eq!(treeops::UndoBatch::load(&last_move).as_ref(), Some(&earlier));
            }
        }).unwrap();
        drop(cx);
        let mut kept = treeops::UndoBatch::load(&last_move).unwrap();
        treeops::undo_last_move_recoverable(&mut kept, &drafts, &backups).unwrap();
        assert!(moved.exists() && !dest.join("Earlier.md").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_move_is_undone_when_a_draft_being_typed_in_kept_its_old_link() {
        undo_a_move_a_draft_did_not_follow(true);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_move_is_undone_when_a_draft_was_closed_while_it_ran() {
        undo_a_move_a_draft_did_not_follow(false);
    }

    #[cfg(feature = "shot")]
    fn undo_a_move_a_draft_did_not_follow(open: bool) {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-move-skip-{open}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let (backups, last_move) = (dir.join(".backups"), dir.join("last-move"));
        let (target, other) = (dir.join("Target.md"), dir.join("Other.md"));
        let draft = "See [T](Target.md)\n";
        std::fs::write(&target, "# Target\n").unwrap();
        std::fs::write(&other, "See\n").unwrap();
        let drafts = std::collections::HashMap::from([(treeops::path_key(&other.to_string_lossy()), draft.to_owned())]);
        let scope = treeops::LinkScope { roots: std::slice::from_ref(&dir), excluded: &[] };
        let plan = treeops::plan_library_move(&dir, &target, &dest, &drafts, scope).unwrap();
        let outcome =
            treeops::execute_library_move_with_undo(scope, &plan, false, true, &drafts, &backups, Some(&last_move)).unwrap();
        assert_eq!(outcome.draft_patches.len(), 1);
        let drafts = if open { drafts } else { Default::default() };

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, window, cx| {
            let ed = open.then(|| {
                let ed = reload_test_editor(other.clone(), draft, cx);
                s.insert_tab(other, ed.clone(), false, cx);
                ed.update(cx, |e, _| e.marked = Some(0..1));
                ed
            });
            // No open tab moves. The snapshot is unchanged, and the draft size
            // check must wait for the scheduled save too.
            s.disk.session_written = s.capture_session(cx).unwrap_or_default().encode();
            s.disk.session_on = true;
            if let Some(ed) = &ed {
                s.disk.draft_over_cap.insert(ed.entity_id());
            }
            let applied = s.apply_outcome_with_reloads(outcome, OutcomeReloads::new(), window, cx);
            assert!(s.disk.session_debounce.take().is_some());
            assert!(applied.recorded_move);
            assert_eq!(applied.skipped_conflicts > 0, open);
            if let Some(ed) = ed {
                assert!(s.disk.draft_over_cap.contains(&ed.entity_id()));
                assert_eq!(ed.read(cx).note_text(), draft);
            }
            let batch = match applied.deferred_undo {
                Some((undo, _, updates)) => {
                    let (kept, warning) = save_last_move(undo, updates, &backups, &last_move);
                    assert!(warning.is_none());
                    kept
                }
                None => s.tree_queue.last_move().cloned(),
            };
            let mut batch = batch.unwrap();
            assert_eq!(treeops::UndoBatch::load(&last_move).as_ref(), Some(&batch));
            let (undone, skipped) = treeops::undo_last_move_recoverable(&mut batch, &drafts, &backups).unwrap();
            assert!(undone.draft_patches.is_empty() && skipped.is_empty());
            s.apply_outcome_with_reloads(undone, OutcomeReloads::new(), window, cx);
            assert!(s.disk.session_debounce.take().is_some());
            assert_eq!(s.disk.draft_over_cap.is_empty(), !open);
        }).unwrap();
        drop(cx);
        assert!(target.exists() && !dest.join("Target.md").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(any(windows, feature = "shot"))]
    fn saved_ahead_record(file: &Path) -> treeops::UndoBatch {
        let batch = treeops::UndoBatch {
            kind: treeops::UndoKind::Rename { name: "a.md".into(), to: "b.md".into() },
            moves: Vec::new(),
            move_ids: Vec::new(),
            writes: Vec::new(),
            draft_undos: Vec::new(),
            links: false,
            anchors: Vec::new(),
            earlier: None,
        };
        batch.save(file).unwrap();
        assert_eq!(treeops::UndoBatch::load(file).as_ref(), Some(&batch));
        batch
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_undo_record_that_cannot_be_saved_is_dropped_and_told_beside_the_result() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-undo-unsaved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let last_move = dir.join("last-move");
        let ahead = saved_ahead_record(&last_move);
        // An unreadable marker prevents a save on every platform.
        let mark = dir.join("last-move.stale");
        std::fs::create_dir(&mark).unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, window, cx| {
            // The operation only skipped drafts: its notice has no undo, the earlier move stays.
            let mut earlier = ahead.clone();
            earlier.links = true;
            let id = s.tree_queue.record_move(earlier.clone());
            s.set_save_close_active(true);
            s.show_toast("kept your input", false, cx);
            let (backups, last_move) = (dir.join("backups"), last_move.clone());
            cx.spawn_in(window, async move |this, cx| {
                finish_deferred_undo(&this, Some((Some(earlier), id, Vec::new())), None, backups, last_move, cx).await;
            }).detach();
        }).unwrap();
        cx.run_until_parked();
        std::fs::remove_dir(&mark).unwrap();
        assert!(treeops::UndoBatch::load(&last_move).is_none(), "the record saved ahead is still usable");
        shell.update(&mut cx, |s, _, _| {
            let message = &s.toast.as_ref().unwrap().message;
            assert!(message.starts_with("kept your input"), "{message}");
            assert!(message.len() > "kept your input".len(), "the failed save is not told");
            assert!(s.tree_queue.last_move().unwrap().links, "the earlier move can still be undone");
            assert!(s.has_pending_save_close(), "the unrelated save dialog still owns the close");
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_record_saved_ahead_that_cannot_be_removed_is_never_loaded() {
        use std::os::windows::fs::OpenOptionsExt;

        let _guard = tree_write_test_guard();
        let dir = std::env::temp_dir().join(format!("marklore-undo-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let last_move = dir.join("last-move");
        saved_ahead_record(&last_move);
        // FILE_SHARE_READ: the record can be neither removed nor emptied.
        let lock = std::fs::OpenOptions::new().read(true).share_mode(1).open(&last_move).unwrap();
        let (kept, warning) = save_last_move(None, Vec::new(), &dir.join("backups"), &last_move);
        drop(lock);
        assert!(kept.is_none() && warning.is_none(), "{warning:?}");
        assert!(last_move.exists() && treeops::UndoBatch::load(&last_move).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unify_reports_completed_files_when_some_or_all_writes_failed() {
        let mut applied = AppliedOutcome {
            patched_count: 0,
            patched_links: 0,
            skipped_conflicts: 0,
            recorded_move: false,
            deferred_undo: None,
            open_copies: Vec::new(),
            failed: vec!["SUMMARY.md".into()],
            unchecked: Vec::new(),
            notices: Vec::new(),
        };
        let failure = tf!("{count} 个文件未能更新：{names}", count => 1, names => "SUMMARY.md");
        let failed = t("未能统一名字").to_string() + t("；") + &failure;
        assert_eq!(applied.unify_report(1, 0, 0), failed);
        applied.recorded_move = true;
        applied.patched_count = 1;
        let partial = tf!("已重命名 {moved} 个文件，更新了 {total} 个文件的内容", moved => 1, total => 2);
        let summary = partial + t("；") + &failure;
        assert_eq!(applied.unify_report(3, 1, 1), summary);
        let warning = tf!("撤销记录未能保存：{e}", e => "busy");
        applied.notices.push(warning.clone());
        assert_eq!(applied.unify_report(3, 1, 1), summary.clone() + t("；") + &warning);
        applied.unchecked = vec!["A/SUMMARY.md".into(), "B/SUMMARY.md".into()];
        let unread = tf!("{count} 个文件无法读取，未检查也未更新：{names}",
            count => 2, names => "A/SUMMARY.md, B/SUMMARY.md");
        let expected = summary + t("；") + &unread + t("；") + &warning;
        assert_eq!(applied.unify_report(3, 1, 1), expected);
        applied.notices.clear();
        applied.failed.clear();
        assert_eq!(applied.unify_report(0, 0, 0), unread);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_written_heading_offers_undo_even_if_the_index_failed() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-heading-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let drafts = std::collections::HashMap::new();
        for fail_index in [false, true] {
            let root = dir.join(format!("kb-{fail_index}"));
            std::fs::create_dir_all(&root).unwrap();
            let backups = dir.join("backups");
            let note = root.join("New.md");
            std::fs::write(&note, "# Old\n").unwrap();
            if fail_index {
                let index = root.join("SUMMARY.md");
                let text = b"- [Old](New.md)\n";
                std::fs::write(&index, text).unwrap();
                std::fs::create_dir_all(marklore_core::backups::backup_path(&backups, &index, text)).unwrap();
            }
            let scope = treeops::LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
            let plan = treeops::plan_library_rename(&root, &root, "New.md", "New", &drafts, scope).unwrap();
            let treeops::CommitRenameOutcome::Committed(outcome) = treeops::execute_library_rename(
                &root, scope, &plan, true, &drafts, &backups, None,
            ).unwrap() else { panic!("unchanged plan") };
            assert_eq!(std::fs::read_to_string(&note).unwrap(), "# New\n");
            assert!(outcome.moves.is_empty() && outcome.rewritten_count == 0);
            assert_eq!(outcome.failed.len(), usize::from(fail_index));
            let mut expected = tf!("已将标题改为“{to_display}”", to_display => "New");
            if fail_index {
                expected = expected + t("；")
                    + &tf!("{count} 个文件未能更新：{names}", count => 1, names => "SUMMARY.md");
            }
            let mut cx = gpui::TestAppContext::single();
            let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
            shell.update(&mut cx, |s, window, cx| {
                let _ = apply_rename_committed(s, &plan, outcome, OutcomeReloads::new(), None,
                    RenameSuccessKind::TreeOrIndex { affected_len: 0, update_links: true },
                    None, None, window, cx);
                let toast = s.toast.as_ref().unwrap();
                assert_eq!(toast.message, expected);
                assert_eq!(toast.message.contains("SUMMARY.md"), fail_index);
                assert_eq!(toast.move_id, Some(s.last_move_token().unwrap()));
            }).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn renaming_a_draft_heading_counts_only_links_that_were_applied() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-heading-count-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("New.md");
        std::fs::write(&path, "# Old\n").unwrap();
        let scope = treeops::LinkScope { roots: std::slice::from_ref(&dir), excluded: &[] };
        for (body, live_body, expected_body, links) in [
            ("draft", "draft", "draft", 0),
            ("[here](#old)", "[here](#old)", "[here](#new)", 1),
            ("[here](#old)", "[here](#other)", "[here](#other)", 0),
        ] {
            let draft = format!("# Old\n\n{body}\n");
            let drafts = std::collections::HashMap::from([(treeops::path_key(&path.to_string_lossy()), draft)]);
            let plan = treeops::plan_library_rename(&dir, &dir, "New.md", "New", &drafts, scope).unwrap();
            let treeops::CommitRenameOutcome::Committed(outcome) = treeops::execute_library_rename(
                &dir, scope, &plan, true, &drafts, &dir.join(".backups"), None,
            ).unwrap() else { panic!("unchanged plan") };
            let mut cx = gpui::TestAppContext::single();
            let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
            shell.update(&mut cx, |s, window, cx| {
                let ed = reload_test_editor(path.clone(), &format!("# Old\n\n{live_body}\n"), cx);
                s.insert_tab(path.clone(), ed.clone(), false, cx);
                let _ = apply_rename_committed(s, &plan, outcome, OutcomeReloads::new(), None,
                    RenameSuccessKind::TreeOrIndex { affected_len: plan.affected.len(), update_links: true },
                    None, None, window, cx);
                assert_eq!(ed.read(cx).note_text(), format!("# New\n\n{expected_body}\n"));
                let expected = if links == 0 {
                    tf!("已将标题改为“{to_display}”", to_display => "New")
                } else {
                    tf!("已改名，{total} 篇笔记中的链接已更新", total => links)
                };
                let expected = if body == live_body {
                    expected
                } else {
                    expected + t("；") + &t_plural(
                        1,
                        "{n} 处与正在输入的内容冲突，已保留你的输入",
                        "{n} edit conflicted with your typing and kept your input",
                        "{n} edits conflicted with your typing and kept your input",
                    )
                };
                assert_eq!(s.toast.as_ref().unwrap().message, expected);
                assert_eq!(s.toast.as_ref().unwrap().move_id, Some(s.tree_queue.last_move_id()));
            }).unwrap();
            drop(cx);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn draft_link_patch_cannot_drop_an_active_composition() {
        gpui::TestAppContext::single().update(|cx| {
            let before = "a [T](old.md)\n";
            let patch = treeops::DraftPatch::from_texts("Note.md".into(), before.into(), "a [T](new.md)\n".into());
            let ed = reload_test_editor(patch.path.clone(), before, cx);
            ed.update(cx, |ed, cx| {
                ed.marked = Some(0..1);
                let applied = ed.apply_draft_patch(&patch, crate::editor::PatchUndo::Tree, cx);
                assert_eq!((applied.skipped.len(), applied.applied_edits.len()), (patch.edits.len(), 0));
                assert_eq!(ed.marked, Some(0..1));
                assert_eq!(ed.note_text(), before);
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn completion_reload_keeps_an_inline_edit_in_progress() {
        gpui::TestAppContext::single().update(|cx| {
            let path = PathBuf::from("Note.md");
            let before = "# Note\n\n[T](../T.md)\n";
            let written = "# Note\n\n[T](../../T.md)\n";
            let ed = reload_test_editor(path.clone(), before, cx);
            ed.update(cx, |ed, cx| {
                // Document text unchanged, but an open property editor holds
                // typed input that a reload would drop.
                ed.prop_card.editing = Some(crate::propcard::PropEdit::First);
                assert!(!ed.has_changes());
                assert_eq!(ed.note_text(), before);
                assert!(!reload_clean_editor(ed, &path, Some(before), written, cx));
                assert_eq!(ed.saved_text().as_str(), before);
                assert_eq!(ed.note_text(), before);
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn unchanged_move_reread_keeps_saved_history() {
        gpui::TestAppContext::single().update(|cx| {
            let path = PathBuf::from("a.diff");
            let ed = reload_test_editor("a.md".into(), "before\n", cx);
            ed.update(cx, |ed, cx| {
                ed.replace_whole_document_text("after\n", cx);
                ed.apply_save_result("after\n", None, cx);
                ed.set_file_path(path.clone(), cx);
                assert!(reload_clean_editor(ed, &path, None, "after\n", cx));
                let (text, _) = ed.travel_from_source(false, "after\n", (0, 0), cx).unwrap();
                assert_eq!(text, "before\n");
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn move_rewrite_updates_a_clean_editor_opened_after_the_pump() {
        let dir = std::env::temp_dir().join(format!("marklore-late-move-editor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Area")).unwrap();
        std::fs::create_dir(dir.join("Archive")).unwrap();
        let root = dir.canonicalize().unwrap();
        let area = root.join("Area");
        let archive = root.join("Archive");
        let old_path = area.join("Note.md");
        let old_text = "# Note\n\n[Target](../Target.md)\n";
        std::fs::write(&old_path, old_text).unwrap();
        std::fs::write(root.join("Target.md"), "# Target\n").unwrap();
        let drafts = std::collections::HashMap::new();
        let roots = [root.clone()];
        let scope = marklore_core::treeops::LinkScope { roots: &roots, excluded: &[] };
        let plan = treeops::plan_library_move(&root, &area, &archive, &drafts, scope).unwrap();

        gpui::TestAppContext::single().update(|cx| {
            let old_path_str = old_path.to_string_lossy().into_owned();
            let ed = reload_test_editor(old_path, old_text, cx);
            let outcome = treeops::execute_library_move_with_undo(
                scope, &plan, false, true, &drafts, &root.join("backups"), None,
            ).unwrap();
            let new_path = PathBuf::from(outcome.case_twins.moved_path(&old_path_str, &move_paths(&outcome.moves)));
            assert_eq!(new_path, archive.join("Area").join("Note.md"));
            let (path, before, after) = outcome.disk_rewrites.iter()
                .find(|(path, _, _)| path == &new_path).unwrap();
            ed.update(cx, |ed, cx| {
                ed.set_file_path(new_path, cx);
                assert!(reload_clean_editor(ed, path, Some(before), after, cx));
                assert_eq!(ed.note_text(), "# Note\n\n[Target](../../Target.md)\n");
                assert!(!ed.has_changes());
            });
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn characterization_index_new_page_folder_and_undo_redo_outcomes() {
        let _guard = tree_write_test_guard();
        let dir = std::env::temp_dir().join(format!(
            "marklore-t75h-char-ix-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1) New page from index + undo/redo outcomes.
        let page = dir.join("PageA.md");
        let initial_page = "# PageA\n";
        let page_id = treeops::create_file_atomic_no_replace_with_id(&page, initial_page.as_bytes())
            .expect("create new index page");
        assert_eq!(std::fs::read_to_string(&page).unwrap(), initial_page);

        // Creating the same page again refuses with AlreadyExists without overwriting.
        let dup_err = treeops::create_file_atomic_no_replace_with_id(&page, b"# Overwrite\n").unwrap_err();
        assert_eq!(dup_err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&page).unwrap(), initial_page);

        // Undo of untouched created page fails safe with Unsupported and leaves the file intact.
        match treeops::recycle_file_matching_identity(
            Some(&dir),
            &page,
            &page_id,
            initial_page.as_bytes(),
        ) {
            Err(treeops::RecycleCheckedError::Unsupported(msg)) => {
                assert!(msg.contains("PageA.md"), "unexpected unsupported msg: {msg}");
            }
            other => panic!("expected Unsupported on untouched page recycle, got {other:?}"),
        }
        assert!(page.is_file());

        // Undo after user edits the page returns Changed.
        std::fs::write(&page, "# PageA\n\nedited\n").unwrap();
        assert!(matches!(
            treeops::recycle_file_matching_identity(
                Some(&dir),
                &page,
                &page_id,
                initial_page.as_bytes(),
            ),
            Err(treeops::RecycleCheckedError::Changed)
        ));

        // Redo (restore) after the file is gone re-creates it with a fresh identity.
        std::fs::remove_file(&page).unwrap();
        let restored_id = treeops::create_file_atomic_no_replace_with_id(&page, initial_page.as_bytes())
            .expect("redo restore page");
        assert_eq!(std::fs::read_to_string(&page).unwrap(), initial_page);
        assert_eq!(restored_id.size, initial_page.len() as u64);

        // 2) New folder with starter index + undo/redo outcomes.
        let starter = treeops::starter_index_name_for(None);
        let initial_folder = "# FolderA\n\n";
        let created_folder =
            treeops::create_folder_with_index(Some(&dir), &dir, "FolderA", starter, initial_folder.as_bytes())
                .expect("create new index folder");
        assert!(created_folder.folder_path.is_dir());
        assert_eq!(
            std::fs::read_to_string(&created_folder.index_path).unwrap(),
            initial_folder
        );

        // Duplicate folder fails with AlreadyExists.
        assert!(matches!(
            treeops::create_folder_with_index(
                Some(&dir),
                &dir,
                "FolderA",
                starter,
                initial_folder.as_bytes(),
            ),
            Err(treeops::FolderCreateError::AlreadyExists(_))
        ));

        // Undo of untouched created folder fails safe with Unsupported.
        assert!(matches!(
            treeops::recycle_folder_with_index_matching_identity(
                Some(&dir),
                &created_folder.folder_path,
                starter,
                &created_folder.index_file_id,
                initial_folder.as_bytes(),
            ),
            Err(treeops::RecycleCheckedError::Unsupported(_))
        ));

        // Adding another file inside the folder causes recycle to return Changed.
        std::fs::write(created_folder.folder_path.join("extra.md"), "# Extra\n").unwrap();
        assert!(matches!(
            treeops::recycle_folder_with_index_matching_identity(
                Some(&dir),
                &created_folder.folder_path,
                starter,
                &created_folder.index_file_id,
                initial_folder.as_bytes(),
            ),
            Err(treeops::RecycleCheckedError::Changed)
        ));

        // 3) Missing folder creation from index entry (`create_folder`).
        let missing_dir =
            treeops::create_folder(&dir, &dir, "MissingFolder", Some((starter, b"# MissingFolder\n")))
                .expect("create missing folder");
        assert!(missing_dir.join(starter).is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn characterization_creates_wait_and_queued_move_while_write_holds_lock() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!(
            "marklore-t75h-char-lock-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hold_file = dir.join("hold.md");
        let src_note = dir.join("MoveMe.md");
        let ref_note = dir.join("Ref.md");
        let dest_dir = dir.join("Sub");
        let backups = dir.join(".backups");
        std::fs::create_dir_all(&dest_dir).unwrap();
        std::fs::write(&hold_file, "# Hold\n").unwrap();
        std::fs::write(&src_note, "# MoveMe\n").unwrap();
        std::fs::write(&ref_note, "# Ref\n\n[MoveMe](MoveMe.md)\n").unwrap();

        let roots = vec![dir.clone()];
        let drafts = std::collections::HashMap::new();
        let plan = treeops::plan_library_move(
            &dir,
            &src_note,
            &dest_dir,
            &drafts,
            treeops::LinkScope { roots: &roots, excluded: &[] },
        )
        .expect("plan move");

        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let hold_path = hold_file.clone();
        let holder = std::thread::spawn(move || {
            let _ = treeops::rewrite_note(&hold_path, &hold_path, |_| {
                let _ = locked_tx.send(());
                let _ = release_rx.recv();
                None
            });
        });
        locked_rx.recv().expect("holder acquired tree write lock");

        // While another write holds the tree write lock, index creates wait
        // for it (no Busy refusal) and complete once it is released.
        let creates = {
            let d = dir.clone();
            std::thread::spawn(move || {
                let page = treeops::create_file_atomic_no_replace_with_id(&d.join("Waited.md"), b"# Waited\n");
                let folder = treeops::create_folder_with_index(
                    Some(&d),
                    &d,
                    "WaitedDir",
                    treeops::starter_index_name_for(None),
                    b"# WaitedDir\n",
                );
                let missing = treeops::create_folder(&d, &d, "WaitedMissingDir", None);
                (page.is_ok(), folder.is_ok(), missing.is_ok())
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!dir.join("Waited.md").exists());
        assert!(!dir.join("WaitedDir").exists());
        assert!(!dir.join("WaitedMissingDir").exists());

        // A queued move started while the lock is held waits for release and then commits cleanly.
        let (move_started_tx, move_started_rx) = std::sync::mpsc::channel();
        let move_roots = roots.clone();
        let move_backups = backups.clone();
        let mover = std::thread::spawn(move || {
            let _ = move_started_tx.send(());
            treeops::execute_library_move_with_undo(
                treeops::LinkScope { roots: &move_roots, excluded: &[] },
                &plan,
                false,
                true,
                &std::collections::HashMap::new(),
                &move_backups,
                None,
            )
        });
        move_started_rx.recv().unwrap();
        let _ = release_tx.send(());
        holder.join().unwrap();

        let outcome = mover.join().unwrap().expect("queued move commits after lock release");
        assert!(!src_note.exists());
        assert!(dest_dir.join("MoveMe.md").is_file());
        assert_eq!(outcome.rewritten_count, 1);
        assert!(
            std::fs::read_to_string(&ref_note)
                .unwrap()
                .contains("Sub/MoveMe.md")
        );
        assert_eq!(creates.join().unwrap(), (true, true, true), "the waiting creates ran after release");
        assert_eq!(std::fs::read_to_string(dir.join("Waited.md")).unwrap(), "# Waited\n");
        assert!(dir.join("WaitedDir").join(treeops::starter_index_name_for(None)).is_file());
        assert!(dir.join("WaitedMissingDir").is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An index create asked for while a move runs waits behind it in the
    /// queue. The move's confirmed paths reach the waiting job, and in its
    /// turn the write finds the index's folder where the move left it and
    /// creates the page there.
    #[test]
    fn index_create_requested_during_a_move_completes_after_it() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-t75l-create-after-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let chapter = dir.join("Chapter");
        let part = dir.join("Part");
        std::fs::create_dir_all(&chapter).unwrap();
        std::fs::create_dir_all(&part).unwrap();
        let index = chapter.join(treeops::starter_index_name_for(None));
        std::fs::write(&index, "# Chapter\n").unwrap();
        let roots = vec![dir.clone()];
        let drafts = std::collections::HashMap::new();
        let plan = treeops::plan_library_move(&dir, &chapter, &part, &drafts, treeops::LinkScope { roots: &roots, excluded: &[] })
            .expect("plan move");

        // The move is the running write; the create asked for meanwhile
        // waits in the queue with the paths as they were then.
        let mut q = TreeWriteQueue::new(None);
        let (tx, rx) = std::sync::mpsc::channel();
        let (root, index_file, folder) = (dir.clone(), index.clone(), chapter.clone());
        q.push_back(TreeOpJob::IndexPageEffect {
            editor: gpui::WeakEntity::new_invalid(),
            moved: MovedSince::default(),
            write: Box::new(move |moved: &MovedSince| {
                let (index_now, folder_now, made) =
                    crate::indexview::new_page_write(Some(root), &index_file, &folder, "Page.md", "# Page\n", moved);
                let _ = tx.send((index_now, folder_now, made.is_ok()));
                let apply: EditorApply = Box::new(|_, _| {});
                IndexWritten::from(apply)
            }),
        });
        let outcome = treeops::execute_library_move_with_undo(
            treeops::LinkScope { roots: &roots, excluded: &[] },
            &plan,
            false,
            true,
            &std::collections::HashMap::new(),
            &dir.join(".backups"),
            None,
        )
        .expect("move commits");
        // Applying the move's outcome remaps what waits in the queue.
        let moves: Vec<(String, String)> = outcome
            .moves
            .iter()
            .map(|(f, t)| (f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned()))
            .collect();
        q.remap_queued_paths(&moves, &outcome.case_twins);

        // Its turn: the create runs after the move, in the moved folder.
        let Some(TreeOpJob::IndexPageEffect { moved, write, .. }) = q.pop_front() else {
            panic!("the create waits in the queue");
        };
        let _ = write(&moved);
        let (index_now, folder_now, made) = rx.recv().unwrap();
        let moved_chapter = part.join("Chapter");
        assert!(made, "the queued create completes after the move");
        assert_eq!(folder_now, moved_chapter);
        assert_eq!(index_now, moved_chapter.join(treeops::starter_index_name_for(None)));
        assert_eq!(std::fs::read_to_string(moved_chapter.join("Page.md")).unwrap(), "# Page\n");
        assert!(!chapter.exists(), "nothing was recreated where the folder used to be");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn moves_of(from: &std::path::Path, to: &std::path::Path) -> Vec<(String, String)> {
        vec![(from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned())]
    }

    /// A missing folder index created while its folder is renamed: the
    /// queued write remaps the whole target, so the index goes into the
    /// renamed folder and no second folder appears under the old name.
    #[test]
    fn queued_missing_index_follows_a_rename_of_its_folder() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-t75l-missing-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (sub, renamed) = (dir.join("A").join("Sub"), dir.join("A").join("Renamed"));
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("Note.md"), "# Note\n").unwrap();
        let index_name = treeops::starter_index_name_for(None);

        let mut moved = MovedSince::default();
        std::fs::rename(&sub, &renamed).unwrap();
        moved.push(&moves_of(&sub, &renamed), &no_twins());
        let make = crate::indexview::MissingMake::Folder(Some((index_name.to_string(), "# Sub\n".to_string())));
        let made = crate::indexview::missing_entry_write(&dir, &sub, "Sub", make, &moved);
        let crate::indexview::MissingCreated::Done { path, created } = made else {
            panic!("the index is created: {made:?}");
        };
        assert_eq!(path, renamed);
        // Only the index is new: notes already in the folder are untouched.
        assert_eq!(created, renamed.join(index_name));
        assert_eq!(std::fs::read_to_string(renamed.join(index_name)).unwrap(), "# Sub\n");
        assert!(!sub.exists(), "no second folder under the old name");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Trash succeeds while index page writes wait: those inside the trashed
    /// folder refuse, even though a replacement folder now has its path;
    /// one for its parent still runs.
    #[test]
    fn queued_index_writes_refuse_a_replacement_of_a_trashed_folder() {
        let _guard = tree_write_test_guard();
        let dir = std::env::temp_dir().join(format!("marklore-t75l-trash-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let chapter = dir.join("Chapter");
        std::fs::create_dir_all(&chapter).unwrap();
        let index = chapter.join(treeops::starter_index_name_for(None));
        std::fs::write(&index, "# Chapter\n").unwrap();

        let mut q = TreeWriteQueue::new(None);
        let (tx, rx) = std::sync::mpsc::channel();
        for (folder, index_file) in [(chapter.clone(), index.clone()), (dir.clone(), dir.join(treeops::starter_index_name_for(None)))] {
            let (root, tx) = (dir.clone(), tx.clone());
            q.push_back(TreeOpJob::IndexPageEffect {
                editor: gpui::WeakEntity::new_invalid(),
                moved: MovedSince::default(),
                write: Box::new(move |moved: &MovedSince| {
                    let (_, _, made) =
                        crate::indexview::new_page_write(Some(root), &index_file, &folder, "Page.md", "# Page\n", moved);
                    let _ = tx.send(made);
                    let apply: EditorApply = Box::new(|_, _| {});
                    IndexWritten::from(apply)
                }),
            });
        }
        // The trash ran, and a queued New Folder made a replacement.
        std::fs::remove_dir_all(&chapter).unwrap();
        let twins = treeops::CaseTwins::read([&chapter]);
        std::fs::create_dir_all(&chapter).unwrap();
        q.mark_trashed_in_queue(&chapter, &twins);

        for _ in 0..2 {
            let Some(TreeOpJob::IndexPageEffect { moved, write, .. }) = q.pop_front() else {
                panic!("the creates wait in the queue");
            };
            let _ = write(&moved);
        }
        let inside = rx.recv().unwrap();
        assert!(
            matches!(&inside, Err(crate::indexview::NewPageError::Invalid(msg)) if msg == marklore_core::i18n::t("所在的文件夹不存在")),
            "{inside:?}"
        );
        assert!(!chapter.join("Page.md").exists(), "nothing is written into the replacement");
        assert!(rx.recv().unwrap().is_ok(), "a write outside the trashed folder runs");
        assert!(dir.join("Page.md").is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A queued create checks its target under the library holding it when
    /// the job starts: after a move to another library it creates there, and
    /// once no library holds it, it refuses.
    #[test]
    fn queued_create_resolves_the_library_root_in_its_turn() {
        let _guard = tree_write_test_guard();
        let dir = std::env::temp_dir().join(format!("marklore-t75l-root-turn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (lib_a, lib_b) = (dir.join("LibA"), dir.join("LibB"));
        let (chapter, moved_chapter) = (lib_a.join("Chapter"), lib_b.join("Chapter"));
        std::fs::create_dir_all(&chapter).unwrap();
        std::fs::create_dir_all(&lib_b).unwrap();
        let index_name = treeops::starter_index_name_for(None);
        std::fs::write(chapter.join(index_name), "# Chapter\n").unwrap();

        // Chapter moved from library A to B while the create waited.
        std::fs::rename(&chapter, &moved_chapter).unwrap();
        let mut moved = MovedSince::default();
        moved.push(&moves_of(&chapter, &moved_chapter), &no_twins());
        moved.set_roots(vec![lib_a.clone(), lib_b.clone()]);
        let (index_now, folder_now, made) = crate::indexview::new_page_write(
            Some(lib_a.clone()),
            &chapter.join(index_name),
            &chapter,
            "Page.md",
            "# Page\n",
            &moved,
        );
        assert!(made.is_ok(), "{made:?}");
        assert_eq!(folder_now, moved_chapter);
        assert_eq!(index_now, moved_chapter.join(index_name));
        assert!(moved_chapter.join("Page.md").is_file());

        // Library B removed from the list before the job's turn.
        let mut gone = MovedSince::default();
        gone.set_roots(vec![lib_a.clone()]);
        let refused = |r: &Result<_, crate::indexview::NewPageError>| {
            matches!(r, Err(crate::indexview::NewPageError::Invalid(msg)) if msg == marklore_core::i18n::t("仅支持在笔记库内创建页面"))
        };
        let (_, _, made) =
            crate::indexview::new_page_write(Some(lib_b.clone()), &moved_chapter.join(index_name), &moved_chapter, "Other.md", "# Other\n", &gone);
        assert!(refused(&made), "{made:?}");
        assert!(!moved_chapter.join("Other.md").exists());
        let make = crate::indexview::MissingMake::Note("# Other\n".to_string());
        let missing = crate::indexview::missing_entry_write(&lib_b, &moved_chapter.join("Other.md"), "Other.md", make, &gone);
        assert!(matches!(missing, crate::indexview::MissingCreated::Invalid(_)), "{missing:?}");
        assert!(!moved_chapter.join("Other.md").exists(), "nothing is written under a removed library");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A confirmed tree rewrite makes an open note forget its saved identity
    /// when it changed the note's file: the note or a folder above it moved
    /// or was renamed, or the rewrite wrote the note. Others keep theirs.
    #[test]
    fn open_note_forgets_saved_identity_when_a_tree_rewrite_changes_its_file() {
        let changed = |p: &str, moves: &[(String, String)], keys: &std::collections::HashSet<String>| {
            open_note_identity_changed(p, &no_twins().moved_path(p, moves), keys)
        };
        let moves = vec![("/lib/A".to_string(), "/lib/B/A".to_string())];
        let rewritten: std::collections::HashSet<String> =
            [treeops::path_key("/lib/Ref.md")].into_iter().collect();
        assert!(changed("/lib/A/x.md", &moves, &rewritten));
        assert!(changed("/lib/A", &moves, &rewritten));
        assert!(changed("/lib/Ref.md", &moves, &rewritten));
        assert!(!changed("/lib/Other.md", &moves, &rewritten));
        assert!(!changed("/lib/AB.md", &moves, &rewritten));
        assert!(!changed("/lib/A/x.md", &[], &std::collections::HashSet::new()));
    }

    /// AI proposal writes wait their turn: an accepted edit's save carries
    /// the review decision as its report (told that save's own result), an
    /// accepted new note is a queued write, and neither counts as a
    /// save-before-close.
    #[test]
    fn ai_proposal_jobs_queue_behind_the_save_and_are_not_save_close() {
        let mut q = TreeWriteQueue::new(None);
        let ed = gpui::EntityId::from(7u64);
        q.push_back(TreeOpJob::SaveNote {
            editor_id: ed,
            rename_heading: false,
            after: SaveAfter::None,
            report: Some(Box::new(|_: SaveOutcome, _: &mut gpui::Window, _: &mut gpui::Context<crate::shell::Shell>| {})),
        });
        q.push_back(TreeOpJob::AiWrite {
            write: Box::new(|_| {
                Box::new(|_: &mut crate::shell::Shell, _: &mut gpui::Window, _: &mut gpui::Context<crate::shell::Shell>| {})
                    as crate::treedialogs::ShellApply
            }),
        });
        assert!(q.is_busy());
        assert!(!q.is_save_close());
        let save = q.pop_front();
        assert!(matches!(save, Some(TreeOpJob::SaveNote { editor_id, report: Some(_), .. }) if editor_id == ed));
        assert!(!save.unwrap().is_save_close());
        assert!(matches!(q.pop_front(), Some(TreeOpJob::AiWrite { .. })));
        assert!(!q.is_busy());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn queued_ai_note_uses_the_nested_library_added_before_its_turn() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-ai-roots-{}", std::process::id()));
        let outer = dir.join("Library");
        let inner = outer.join("Nested");
        std::fs::create_dir_all(&inner).unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![outer.clone()]), false);
        let (send, recv) = std::sync::mpsc::channel();
        shell.update(&mut cx, |s, window, cx| {
            let dest = inner.join("New.md");
            assert_eq!(crate::aimarks::root_for_dest(&s.roots(), &dest), Some(outer));
            s.tree_queue.push_back(TreeOpJob::AiWrite {
                write: Box::new(move |roots| {
                    send.send(crate::aimarks::root_for_dest(&roots, &dest)).unwrap();
                    Box::new(|_: &mut Shell, _: &mut Window, _: &mut Context<Shell>| {}) as ShellApply
                }),
            });
            assert!(s.tree.as_mut().unwrap().roots.add(inner.clone()));
            pump_tree_op_queue(s, window, cx);
        }).unwrap();
        cx.run_until_parked();
        assert_eq!(recv.try_recv().unwrap(), Some(inner));
        drop(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Image import copies into `assets` without the tree write lock: only
    /// the queue (`ImportAssets`) keeps it from running in the middle of a
    /// move or rename of that folder.
    #[test]
    fn characterization_image_import_ignores_the_tree_lock() {
        let _guard = tree_write_test_guard();
        let dir = std::env::temp_dir().join(format!("marklore-img-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("Note.md");
        std::fs::write(&note, "# Note\n").unwrap();
        let hold_file = dir.join("hold.md");
        std::fs::write(&hold_file, "# Hold\n").unwrap();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _ = treeops::rewrite_note(&hold_file, &hold_file, |_| {
                let _ = locked_tx.send(());
                let _ = release_rx.recv();
                None
            });
        });
        locked_rx.recv().expect("holder acquired tree write lock");
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];
        let imported = marklore_core::imginsert::import_image_bytes(&note, &png, ".png", "image");
        let assets_written = dir.join("assets").is_dir();
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(imported.is_ok(), "{:?}", imported.as_ref().err());
        assert!(assets_written, "the copy finished while the tree lock was held");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The AI new-note write itself waits for the tree write lock, so inside
    /// the queue it runs after any tree write already holding it.
    #[test]
    fn characterization_ai_new_note_write_waits_for_the_tree_lock() {
        let _guard = tree_write_test_guard();
        let dir = std::env::temp_dir().join(format!("marklore-ai-newnote-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("New.md");
        let backups = dir.join("backups");
        let hold_file = dir.join("hold.md");
        std::fs::write(&hold_file, "# Hold\n").unwrap();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _ = treeops::rewrite_note(&hold_file, &hold_file, |_| {
                let _ = locked_tx.send(());
                let _ = release_rx.recv();
                None
            });
        });
        locked_rx.recv().expect("holder acquired tree write lock");
        let (root, d, b) = (dir.clone(), dest.clone(), backups.clone());
        let writer = std::thread::spawn(move || {
            marklore_core::library::save_new_or_existing_note_with_identity(Some(&root), &d, "# New\n", &b, None)
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!dest.exists(), "the note write waits while another tree write holds the lock");
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(writer.join().unwrap().is_ok());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "# New\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_write_queue_owner_tracks_save_close_busy_and_last_move_token() {
        let mut q = TreeWriteQueue::new(None);
        assert!(!q.is_busy());
        assert!(!q.is_save_close());
        assert_eq!(q.last_move_token(), None);
        assert!(q.last_move().is_none());

        q.set_active_save_close(true);
        assert!(q.is_save_close());
        q.begin_save(false);
        q.clear_active(false);
        assert!(q.is_save_close());
        q.set_active_save_close(false);
        assert!(!q.is_save_close());
        q.begin_save(true);
        assert!(q.is_save_close());
        q.clear_active(true);
        assert!(!q.is_save_close());

        let dummy_id = gpui::EntityId::from(1u64);
        q.push_back(TreeOpJob::SaveNote {
            editor_id: dummy_id,
            rename_heading: false,
            after: SaveAfter::None,
            report: None,
        });
        assert!(q.is_busy());
        assert!(q.needs_editor(dummy_id));
        assert!(!q.needs_editor(gpui::EntityId::from(2u64)));
        assert!(!q.is_save_close());

        q.push_back(TreeOpJob::SaveNote {
            editor_id: dummy_id,
            rename_heading: false,
            after: SaveAfter::ConfirmClose(crate::shell::AfterClose::Tab),
            report: None,
        });
        assert!(q.is_save_close());

        assert!(q.pop_front().is_some());
        assert!(q.is_save_close());
        assert!(q.pop_front().is_some());
        assert!(!q.is_busy());
        assert!(!q.is_save_close());

        // Move token increments on record_move and returns None after take_last_move.
        let batch = treeops::UndoBatch {
            kind: treeops::UndoKind::Rename { name: "a.md".into(), to: "b.md".into() },
            moves: Vec::new(),
            move_ids: Vec::new(),
            writes: Vec::new(),
            draft_undos: Vec::new(),
            links: false,
            anchors: Vec::new(),
            earlier: None,
        };
        let id1 = q.record_move(batch.clone());
        assert_eq!(q.last_move_token(), Some(id1));
        assert!(q.last_move().is_some());

        // Mismatched id update is ignored; matching id update replaces the batch.
        let mut batch2 = batch.clone();
        batch2.links = true;
        q.update_last_move_if_matching(id1.wrapping_add(99), batch2.clone());
        assert!(!q.last_move().unwrap().links);
        q.update_last_move_if_matching(id1, batch2);
        assert!(q.last_move().unwrap().links);

        let taken = q.take_last_move(id1).expect("take last move");
        assert!(taken.links);
        assert_eq!(q.last_move_token(), None);
        q.restore_last_move(taken);
        assert_eq!(q.last_move_token(), Some(id1));
        q.bump_move_id();
        assert_eq!(q.last_move_token(), Some(id1.wrapping_add(1)));

        // A toast's undo queued behind a second operation must leave that operation intact.
        let toast_id = q.last_move_token().unwrap();
        q.push_back(TreeOpJob::UndoLastMove { move_id: toast_id });
        let next = q.record_move(batch.clone());
        let Some(TreeOpJob::UndoLastMove { move_id, .. }) = q.pop_front() else { panic!("missing undo") };
        assert!(q.take_last_move(move_id).is_none());
        assert_eq!(q.take_last_move(next), Some(batch.clone()));

        let previous = q.record_move(batch.clone());
        assert!(!q.apply_batch_error(treeops::BatchError::Failed("validation".into())).1);
        assert_eq!(q.last_move_token(), Some(previous));
        let mut remaining = batch;
        remaining.links = true;
        let incomplete = |undo| treeops::BatchError::Incomplete {
            message: "rollback".into(), undo, moves: Vec::new(), case_twins: no_twins(),
        };
        assert!(q.apply_batch_error(incomplete(Some(Box::new(remaining.clone())))).1);
        assert_eq!(q.last_move(), Some(&remaining));
        assert_eq!(q.last_move_token(), Some(previous + 1));
        assert!(q.take_last_move(previous).is_none());
        assert!(!q.apply_batch_error(incomplete(None)).1);
        assert_eq!(q.last_move_token(), None);
        assert_eq!(q.last_move_id(), previous + 2);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tabs_follow_only_moves_left_after_rollback_even_without_an_undo_record() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-tab-rollback-{}", std::process::id()));
        let from = dir.join("Folder");
        let to = dir.join("Moved");
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, window, cx| {
            let tabs = [
                (from.join("A.md"), to.join("A.md")),
                (dir.join("folder/B.md"), dir.join("folder/B.md")),
                (dir.join("Restored.md"), dir.join("Restored.md")),
            ].map(|(path, expected)| {
                let ed = reload_test_editor(path.clone(), "draft\n", cx);
                s.insert_tab(path, ed.clone(), false, cx);
                (ed, expected)
            });
            let recent = |path: PathBuf| crate::appshell::plain_path(&path);
            s.recent.entries = vec![recent(from.join("A.md")), recent(dir.join("Restored.md"))];
            s.tree_queue.push_back(TreeOpJob::UndoLastMove { move_id: 0 });
            show_batch_error(s, treeops::BatchError::Incomplete {
                message: "rollback".into(),
                undo: None,
                moves: vec![(from, to.clone())],
                case_twins: no_twins().with(&dir, "folder"),
            }, window, cx);
            assert_eq!(s.recent.entries, [recent(to.join("A.md")), recent(dir.join("Restored.md"))]);
            for (ed, expected) in tabs {
                assert_eq!(s.tabs[s.index_of(ed.entity_id()).unwrap()].path, expected);
                assert_eq!(ed.read(cx).file, expected);
            }
            assert!(s.tree_queue.last_move().is_none());
            // The marks follow before an operation that was already waiting.
            assert!(matches!(s.tree_queue.pop_front(), Some(TreeOpJob::AiWrite { .. })));
            assert!(matches!(s.tree_queue.pop_front(), Some(TreeOpJob::UndoLastMove { .. })));
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tree_rewrite_open_note_classification_clears_saved_id_on_every_applied_branch() {
        // Clean open note: reload from disk and clear saved file identity.
        assert_eq!(
            classify_rewritten_open_note(false, false, false),
            RewrittenOpenNoteAction::ReloadAndClearId
        );
        assert_eq!(
            classify_rewritten_open_note(false, true, true),
            RewrittenOpenNoteAction::ReloadAndClearId
        );
        // Dirty open note already patched via draft_patches whose baseline matches: mark_saved_external (clears saved_id).
        assert_eq!(
            classify_rewritten_open_note(true, true, true),
            RewrittenOpenNoteAction::MarkSavedExternal
        );
        assert_eq!(
            classify_rewritten_open_note(true, true, false),
            RewrittenOpenNoteAction::Skip
        );
        // Dirty open note rewritten on disk (not yet patched) whose baseline matches: patch + mark_saved_external (clears saved_id).
        assert_eq!(
            classify_rewritten_open_note(true, false, true),
            RewrittenOpenNoteAction::PatchAndMarkSavedExternal
        );
        assert_eq!(
            classify_rewritten_open_note(true, false, false),
            RewrittenOpenNoteAction::Skip
        );
    }

    /// In a case-sensitive folder, `chapter/SUMMARY.md` open beside a sibling
    /// `Chapter` stays where it is when `Chapter` moves: neither a queued
    /// write's target nor the open tab follows. Where the filesystem ignores
    /// case the two spellings are one folder and both follow. The match uses
    /// what the move read on the worker (`OpOutcome::case_twins`), so applying
    /// it never touches the disk.
    #[test]
    fn move_of_a_case_sibling_leaves_queued_targets_and_tabs_alone() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-t75l-case-sibling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (upper, part) = (dir.join("Chapter"), dir.join("Part"));
        std::fs::create_dir_all(&upper).unwrap();
        std::fs::create_dir_all(&part).unwrap();
        std::fs::write(upper.join("SUMMARY.md"), "# Chapter\n").unwrap();
        let sensitive = std::fs::create_dir(dir.join("chapter")).is_ok();
        let open = dir.join("chapter").join("SUMMARY.md");
        if sensitive {
            std::fs::write(&open, "# chapter\n").unwrap();
        }
        let roots = vec![dir.clone()];
        let scope = || treeops::LinkScope { roots: &roots, excluded: &[] };
        let none = std::collections::HashMap::new();
        let plan = treeops::plan_library_move(&dir, &upper, &part, &none, scope()).expect("plan move");
        let outcome =
            treeops::execute_library_move_with_undo(scope(), &plan, false, true, &none, &dir.join(".backups"), None)
                .expect("move commits");
        let moves: Vec<(String, String)> = outcome
            .moves
            .iter()
            .map(|(f, t)| (f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned()))
            .collect();
        let twins = &outcome.case_twins;
        let mut moved = MovedSince::default();
        moved.push(&moves, twins);
        let open_str = open.to_string_lossy().into_owned();
        let now = twins.moved_path(&open_str, &moves);
        let rewritten = std::collections::HashSet::new();
        if sensitive {
            assert_eq!(moved.path(&open), open);
            assert_eq!(now, open_str);
            assert!(!open_note_identity_changed(&open_str, &now, &rewritten));
            let mut trashed = MovedSince::default();
            trashed.push_trashed(&upper, &treeops::CaseTwins::read([&upper]));
            assert!(!trashed.trashed(&open), "a trashed `Chapter` leaves writes into `chapter` alone");
        } else {
            let followed = part.join("Chapter").join("SUMMARY.md");
            assert_eq!(moved.path(&open), followed);
            assert!(open_note_identity_changed(&open_str, &now, &rewritten));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A missing-entry create queued for `chapter/SUMMARY.md` while `Chapter`
    /// is trashed and a New Folder `Chapter` made in its place refuses in its
    /// turn: its folder was the trashed one (no distinct `chapter` was there
    /// when the trash ran), and nothing is written into the replacement.
    #[test]
    fn queued_missing_entry_refuses_a_case_spelled_replacement_of_a_trashed_folder() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-t75l-case-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let upper = dir.join("Chapter");
        std::fs::create_dir_all(&upper).unwrap();
        let target = dir.join("chapter").join("SUMMARY.md");

        let mut q = TreeWriteQueue::new(None);
        let (tx, rx) = std::sync::mpsc::channel();
        let (root, asked) = (dir.clone(), target.clone());
        q.push_back(TreeOpJob::IndexPageEffect {
            editor: gpui::WeakEntity::new_invalid(),
            moved: MovedSince::default(),
            write: Box::new(move |moved: &MovedSince| {
                let make = crate::indexview::MissingMake::Note("# Summary\n".to_string());
                let _ = tx.send(crate::indexview::missing_entry_write(&root, &asked, "SUMMARY.md", make, moved));
                let apply: EditorApply = Box::new(|_, _| {});
                IndexWritten::from(apply)
            }),
        });
        // The trash runs and reads its twins on the worker; then the
        // replacement is made before the create's turn.
        std::fs::remove_dir_all(&upper).unwrap();
        let twins = treeops::CaseTwins::read([&upper]);
        q.mark_trashed_in_queue(&upper, &twins);
        std::fs::create_dir_all(&upper).unwrap();

        let Some(TreeOpJob::IndexPageEffect { moved, write, .. }) = q.pop_front() else {
            panic!("the create waits in the queue");
        };
        let _ = write(&moved);
        let made = rx.recv().unwrap();
        assert!(matches!(made, crate::indexview::MissingCreated::Invalid(_)), "{made:?}");
        assert!(!upper.join("SUMMARY.md").exists(), "nothing is written into the replacement");
        // No separate `chapter` folder was made. (Where case is ignored,
        // `dir/chapter` names the replacement `Chapter`, so list the names.)
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(!names.iter().any(|n| n == "chapter"), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Save Page.md, delete it outside, keep its tab, and let a queued New
    /// Page make a replacement after the index tab closed: the write still
    /// reports the path it made, which Shell has the open note forget its
    /// saved identity for. A refused write reports nothing.
    #[test]
    fn queued_new_page_reports_the_replacement_it_made() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-t75l-replace-page-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let index = dir.join(treeops::starter_index_name_for(None));
        std::fs::write(&index, "# Index\n").unwrap();
        let page = dir.join("Page.md");
        std::fs::write(&page, "# Page\n").unwrap();
        std::fs::remove_file(&page).unwrap();

        let none = MovedSince::default();
        let (_, _, made) = crate::indexview::new_page_write(Some(dir.clone()), &index, &dir, "Page.md", "# Page\n", &none);
        let changed = crate::indexview::created_dest(&made).expect("the replacement is reported");
        assert_eq!(treeops::path_key(&changed.to_string_lossy()), treeops::path_key(&page.to_string_lossy()));
        let (_, _, again) = crate::indexview::new_page_write(Some(dir.clone()), &index, &dir, "Page.md", "# Page\n", &none);
        assert!(matches!(again, Err(crate::indexview::NewPageError::Exists)));
        assert_eq!(crate::indexview::created_dest(&again), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_menu_stepping_uses_shared_stepper_and_skips_disabled_and_separators() {
        let items = vec![
            TreeMenuEntry::Item {
                id: "off0",
                label: "Off0",
                detail: None,
                action: TreeMenuAction::CreateChildPage,
                disabled: true,
            },
            TreeMenuEntry::Item {
                id: "on1",
                label: "On1",
                detail: None,
                action: TreeMenuAction::Open,
                disabled: false,
            },
            TreeMenuEntry::Separator,
            TreeMenuEntry::Item {
                id: "off3",
                label: "Off3",
                detail: None,
                action: TreeMenuAction::MoveTo,
                disabled: true,
            },
            TreeMenuEntry::Item {
                id: "on4",
                label: "On4",
                detail: None,
                action: TreeMenuAction::MoveToTrash,
                disabled: false,
            },
        ];
        assert_eq!(
            crate::ctxmenu::edge_menu_index(&items, false, is_menu_entry_enabled),
            Some(1)
        );
        assert_eq!(
            crate::ctxmenu::edge_menu_index(&items, true, is_menu_entry_enabled),
            Some(4)
        );
        assert_eq!(
            crate::ctxmenu::step_menu_index(&items, None, true, is_menu_entry_enabled),
            Some(1)
        );
        assert_eq!(
            crate::ctxmenu::step_menu_index(&items, Some(1), true, is_menu_entry_enabled),
            Some(4)
        );
        assert_eq!(
            crate::ctxmenu::step_menu_index(&items, Some(4), true, is_menu_entry_enabled),
            Some(1)
        );
        assert_eq!(
            crate::ctxmenu::step_menu_index(&items, Some(1), false, is_menu_entry_enabled),
            Some(4)
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tree_menu_paints_and_steps_enabled_rows() {
        use gpui::{point, px};

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            crate::treedialogs::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                18,
                PathBuf::from("test-settings.cfg"),
                window,
                cx,
            )
        });
        let idx_note = TreeMenuTarget {
            path: PathBuf::from("lib/SUMMARY.md"),
            name: "SUMMARY.md".into(),
            folder: PathBuf::from("lib"),
            is_dir: false,
            top: None,
            is_index: true,
            index_path: None,
            heading: None,
            mismatch: false,
            missing_count: 0,
            has_subpages: false,
        };
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.open_tree_menu(idx_note, point(px(120.0), px(140.0)), w, cx));
        });
        vcx.run_until_parked();

        let (expected_sz, enabled) = vcx.update(|_, cx| {
            let s = shell.read(cx);
            let m = s.tree_menu.as_ref().expect("tree menu open");
            let (_, sz) = tree_menu_size(&m.items);
            let b = m.bounds.get().expect("tree menu painted");
            assert_eq!(b.origin, point(px(120.0), px(140.0)));
            assert_eq!(b.size.width, px(TREE_MENU_W));
            let en: Vec<usize> = m
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, e)| {
                    matches!(e, TreeMenuEntry::Item { disabled: false, .. }).then_some(i)
                })
                .collect();
            (sz, en)
        });
        assert!(enabled.len() >= 4);
        let _ = expected_sz;

        vcx.simulate_keystrokes("down");
        vcx.update(|_, cx| {
            assert_eq!(shell.read(cx).tree_menu.as_ref().unwrap().selected, Some(enabled[0]));
        });
        vcx.simulate_keystrokes("up");
        vcx.update(|_, cx| {
            assert_eq!(
                shell.read(cx).tree_menu.as_ref().unwrap().selected,
                enabled.last().copied()
            );
        });
        vcx.simulate_keystrokes("home");
        vcx.update(|_, cx| {
            assert_eq!(shell.read(cx).tree_menu.as_ref().unwrap().selected, Some(enabled[0]));
        });
        vcx.simulate_keystrokes("end");
        vcx.update(|_, cx| {
            assert_eq!(
                shell.read(cx).tree_menu.as_ref().unwrap().selected,
                enabled.last().copied()
            );
        });
        vcx.simulate_keystrokes("escape");
        vcx.update(|_, cx| {
            assert!(shell.read(cx).tree_menu.is_none());
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_pick_folder_filter_order_unicode_mixed_case_ime_escape_and_keys() {
        use gpui::{EntityInputHandler as _, Focusable as _, size};

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::treedialogs::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-pickfolder-pin-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test-pickfolder-pin",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));

        let folder_opt = |rel: &str| FolderOption {
            path: PathBuf::from(rel),
            name: rel.rsplit('/').next().unwrap_or(rel).to_string(),
            rel: rel.to_string(),
        };
        let mut all = vec![
            folder_opt("Docs/Alpha"),
            folder_opt("Docs/Äpfel Archive"),
            folder_opt("笔记/归档/2026"),
            folder_opt("笔记/草稿"),
            folder_opt("笔记/专题"),
        ];
        for i in 0..305 {
            all.push(folder_opt(&format!("Bulk/Sub-{i:03}")));
        }

        let init_all = all.clone();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.tree_input.update(cx, |f, cx| {
                    f.set_placeholder("搜索文件夹…", cx);
                    f.set_text("", cx);
                });
                s.tree_dialog = Some(TreeDialog::PickFolder {
                    source_path: PathBuf::from("note.md"),
                    source_name: "note.md".into(),
                    filtered: init_all.iter().take(300).cloned().collect(),
                    all_folders: init_all,
                    selected_ix: 0,
                    scroll: ScrollHandle::new(),
                    last_query: String::new(),
                    kb_focus: PickFolderFocus::Input,
                });
                let fh = s.tree_input.read(cx).focus_handle(cx);
                w.focus(&fh, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();

        let filtered_rels = |vcx: &mut gpui::VisualTestContext, shell: &gpui::Entity<Shell>| -> Vec<String> {
            vcx.update(|_, cx| match &shell.read(cx).tree_dialog {
                Some(TreeDialog::PickFolder { filtered, .. }) => {
                    filtered.iter().map(|f| f.rel.clone()).collect()
                }
                _ => panic!("expected PickFolder"),
            })
        };

        // 1. Cap at 300 items on bulk query ("Bulk" matches 305 folders -> capped at 300 in order).
        vcx.update(|w, cx| {
            let inp = shell.read(cx).tree_input.clone();
            inp.update(cx, |f, cx| f.replace_text_in_range(None, "bUlK", w, cx));
        });
        vcx.run_until_parked();
        let bulk = filtered_rels(vcx, &shell);
        assert_eq!(bulk.len(), 300);
        assert_eq!(bulk[0], "Bulk/Sub-000");
        assert_eq!(bulk[299], "Bulk/Sub-299");

        // Mixed-case multi-word + Unicode multi-word queries preserve all_folders order.
        vcx.update(|w, cx| {
            let inp = shell.read(cx).tree_input.clone();
            inp.update(cx, |f, cx| {
                f.select_all_text(cx);
                f.replace_text_in_range(None, "dOcS äPfEl", w, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(filtered_rels(vcx, &shell), vec!["Docs/Äpfel Archive".to_string()]);

        vcx.update(|w, cx| {
            let inp = shell.read(cx).tree_input.clone();
            inp.update(cx, |f, cx| {
                f.select_all_text(cx);
                f.replace_text_in_range(None, "笔记 归档", w, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(filtered_rels(vcx, &shell), vec!["笔记/归档/2026".to_string()]);

        vcx.update(|w, cx| {
            let inp = shell.read(cx).tree_input.clone();
            inp.update(cx, |f, cx| {
                f.select_all_text(cx);
                f.replace_text_in_range(None, "笔记", w, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            filtered_rels(vcx, &shell),
            vec!["笔记/归档/2026", "笔记/草稿", "笔记/专题"]
        );

        // 2. IME composition: marked preedit leaves filtered list unchanged, blocks Up/Down/Tab,
        // and Escape cancels preedit only without closing PickFolder.
        vcx.update(|w, cx| {
            let inp = shell.read(cx).tree_input.clone();
            inp.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "xyz", None, w, cx));
        });
        vcx.run_until_parked();
        assert_eq!(
            filtered_rels(vcx, &shell),
            vec!["笔记/归档/2026", "笔记/草稿", "笔记/专题"]
        );
        vcx.simulate_keystrokes("down tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree_input.read(cx).is_focused(w));
            match &s.tree_dialog {
                Some(TreeDialog::PickFolder { selected_ix, kb_focus, .. }) => {
                    assert_eq!(*selected_ix, 0);
                    assert_eq!(*kb_focus, PickFolderFocus::Input);
                }
                _ => panic!("expected PickFolder"),
            }
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree_dialog.is_some());
            assert_eq!(s.tree_input.read(cx).text, "笔记");
            assert!(s.tree_input.read(cx).marked.is_none());
            assert!(s.tree_input.read(cx).is_focused(w));
        });

        // 3. Keys moving result cursor and dialog focus: Down/Up clamp selected_ix while input keeps focus;
        // Tab cycles Input -> Cancel -> Move -> Input.
        vcx.simulate_keystrokes("down down down");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree_input.read(cx).is_focused(w));
            match &s.tree_dialog {
                Some(TreeDialog::PickFolder { selected_ix, .. }) => assert_eq!(*selected_ix, 2),
                _ => panic!("expected PickFolder"),
            }
        });
        vcx.simulate_keystrokes("up");
        vcx.run_until_parked();
        vcx.update(|_, cx| match &shell.read(cx).tree_dialog {
            Some(TreeDialog::PickFolder { selected_ix, .. }) => assert_eq!(*selected_ix, 1),
            _ => panic!("expected PickFolder"),
        });

        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree_dialog_focus.handle.is_focused(w));
            assert!(matches!(
                s.tree_dialog,
                Some(TreeDialog::PickFolder { kb_focus: PickFolderFocus::Cancel, .. })
            ));
        });
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(matches!(
                shell.read(cx).tree_dialog,
                Some(TreeDialog::PickFolder { kb_focus: PickFolderFocus::Move, .. })
            ));
        });
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree_input.read(cx).is_focused(w));
            assert!(matches!(
                s.tree_dialog,
                Some(TreeDialog::PickFolder { kb_focus: PickFolderFocus::Input, .. })
            ));
        });

        // 4. Clearing text restores capped full list; Escape when not composing closes PickFolder.
        vcx.simulate_keystrokes("ctrl-a backspace");
        vcx.run_until_parked();
        assert_eq!(filtered_rels(vcx, &shell).len(), 300);

        vcx.update(|w, cx| {
            let inp = shell.read(cx).tree_input.clone();
            inp.update(cx, |f, cx| f.replace_text_in_range(None, "Docs", w, cx));
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).tree_dialog.is_none()));
    }

    #[test]
    fn pin_pick_folder_bfs_order_exclusions_and_3000_cap() {
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let base = TempDir(
            std::env::temp_dir().join(format!("marklore-pickfolder-bfs-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&base.0);
        let root_a = base.0.join("RootA");
        let root_b = base.0.join("RootB");
        for rel in [
            "Alpha/Deep1",
            "Beta/Deep2",
            "Excluded/Child",
            ".git/hooks",
        ] {
            std::fs::create_dir_all(root_a.join(rel)).unwrap();
        }
        std::fs::create_dir_all(root_b.join("Gamma/SubG")).unwrap();

        let excluded = vec![root_a.join("Excluded").to_string_lossy().into_owned()];
        let listed = treeops::list_library_folders(&[root_a, root_b], &excluded);
        let rels: Vec<&str> = listed.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(
            rels,
            vec![
                "RootA",
                "RootB",
                "RootA/Alpha",
                "RootA/Beta",
                "RootB/Gamma",
                "RootA/Alpha/Deep1",
                "RootA/Beta/Deep2",
                "RootB/Gamma/SubG",
            ]
        );

        let cap_dir = TempDir(
            std::env::temp_dir().join(format!("marklore-pickfolder-cap-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&cap_dir.0);
        let cap_root = cap_dir.0.join("CapRoot");
        std::fs::create_dir_all(&cap_root).unwrap();
        for i in 0..3_005usize {
            std::fs::create_dir(cap_root.join(format!("d{i:04}"))).unwrap();
        }
        let capped = treeops::list_library_folders(std::slice::from_ref(&cap_root), &[]);
        assert_eq!(capped.len(), 3_000);
        assert_eq!(capped[0].rel, "CapRoot");
        assert_eq!(capped[1].rel, "CapRoot/d0000");
        assert_eq!(capped[2_999].rel, "CapRoot/d2998");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_pick_folder_flat_indent_focus_regions_and_offscreen_reveal() {
        use gpui::{EntityInputHandler as _, Focusable as _, size};

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::treedialogs::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-pickfolder-reveal-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test-pickfolder-reveal",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));

        let folder_opt = |rel: &str| FolderOption {
            path: PathBuf::from(rel),
            name: rel.rsplit('/').next().unwrap_or(rel).to_string(),
            rel: rel.to_string(),
        };
        let mut opts = vec![
            folder_opt("Root"),
            folder_opt("Root/Alpha"),
            folder_opt("Root/Alpha/Deep"),
        ];
        for i in 3..30usize {
            opts.push(folder_opt(&format!("Root/Sub-{i:02}")));
        }

        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.tree_input.update(cx, |f, cx| {
                    f.set_placeholder("筛选文件夹", cx);
                    f.set_text("", cx);
                });
                s.tree_dialog = Some(TreeDialog::PickFolder {
                    source_path: PathBuf::from("note.md"),
                    source_name: "note.md".into(),
                    filtered: opts.clone(),
                    all_folders: opts,
                    selected_ix: 0,
                    scroll: ScrollHandle::new(),
                    last_query: String::new(),
                    kb_focus: PickFolderFocus::Input,
                });
                let fh = s.tree_input.read(cx).focus_handle(cx);
                w.focus(&fh, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();

        // Flat list across depths: all 30 options are present and share identical left x (zero depth indent).
        vcx.update(|_, cx| {
            let Some(TreeDialog::PickFolder { scroll, filtered, .. }) = &shell.read(cx).tree_dialog else {
                panic!("expected PickFolder");
            };
            assert_eq!(filtered.len(), 30);
            let well = scroll.bounds();
            assert!(well.size.height > px(0.0));
            let b0 = scroll.bounds_for_item(0).expect("row 0 painted");
            let b1 = scroll.bounds_for_item(1).expect("row 1 painted");
            let b2 = scroll.bounds_for_item(2).expect("row 2 painted");
            assert!((f32::from(b0.left()) - f32::from(b1.left())).abs() < 0.5);
            assert!((f32::from(b1.left()) - f32::from(b2.left())).abs() < 0.5);
            assert_eq!(scroll.offset().y, px(0.0));
            let b25 = scroll.bounds_for_item(25).expect("row 25 laid out");
            assert!(b25.bottom() > well.bottom(), "row 25 starts off screen below the 240px well");
        });

        // Stepping Down off screen reveals the selected row inside the scroll well and clamps at the end.
        for _ in 0..25 {
            vcx.simulate_keystrokes("down");
        }
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let Some(TreeDialog::PickFolder { selected_ix, scroll, .. }) = &shell.read(cx).tree_dialog else {
                panic!("expected PickFolder");
            };
            assert_eq!(*selected_ix, 25);
            let off_y = scroll.offset().y;
            assert!(off_y < px(0.0), "scroll well scrolled down to reveal row 25");
            let well = scroll.bounds();
            let b25 = scroll.bounds_for_item(25).unwrap();
            assert!(
                b25.top() + off_y >= well.top() - px(1.0)
                    && b25.bottom() + off_y <= well.bottom() + px(1.0)
            );
        });
        for _ in 0..10 {
            vcx.simulate_keystrokes("down");
        }
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let Some(TreeDialog::PickFolder { selected_ix, scroll, .. }) = &shell.read(cx).tree_dialog else {
                panic!("expected PickFolder");
            };
            assert_eq!(*selected_ix, 29, "clamps at last item");
            let off_y = scroll.offset().y;
            let well = scroll.bounds();
            let b29 = scroll.bounds_for_item(29).unwrap();
            assert!(
                b29.top() + off_y >= well.top() - px(1.0)
                    && b29.bottom() + off_y <= well.bottom() + px(1.0)
            );
        });

        // Tab crosses Input -> Cancel -> Move, Left/Right cycles footer only, and Up/Down still steps list while footer-focused.
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("up");
        vcx.run_until_parked();
        vcx.update(|_, cx| match &shell.read(cx).tree_dialog {
            Some(TreeDialog::PickFolder { selected_ix, kb_focus, .. }) => {
                assert_eq!(*kb_focus, PickFolderFocus::Cancel);
                assert_eq!(*selected_ix, 28);
            }
            _ => panic!("expected PickFolder"),
        });
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(matches!(
                shell.read(cx).tree_dialog,
                Some(TreeDialog::PickFolder { kb_focus: PickFolderFocus::Move, .. })
            ));
        });
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(matches!(
                shell.read(cx).tree_dialog,
                Some(TreeDialog::PickFolder { kb_focus: PickFolderFocus::Cancel, .. })
            ));
        });
        vcx.simulate_keystrokes("shift-tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree_input.read(cx).is_focused(w));
            assert!(matches!(
                s.tree_dialog,
                Some(TreeDialog::PickFolder { kb_focus: PickFolderFocus::Input, .. })
            ));
        });

        // Stepping Up back to item 0 clamps at 0 and reveals the top of the well.
        for _ in 0..35 {
            vcx.simulate_keystrokes("up");
        }
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let Some(TreeDialog::PickFolder { selected_ix, scroll, .. }) = &shell.read(cx).tree_dialog else {
                panic!("expected PickFolder");
            };
            assert_eq!(*selected_ix, 0);
            assert_eq!(scroll.top_item(), 0);
            let off_y = scroll.offset().y;
            let well = scroll.bounds();
            let b0 = scroll.bounds_for_item(0).unwrap();
            assert!(
                b0.top() + off_y >= well.top() - px(1.0)
                    && b0.bottom() + off_y <= well.bottom() + px(1.0)
            );
        });

        // Empty filter result hides all choices, disables Move, and Tab cycles Input <-> Cancel only.
        vcx.update(|w, cx| {
            let inp = shell.read(cx).tree_input.clone();
            inp.update(cx, |f, cx| f.replace_text_in_range(None, "no-such-folder-zzz", w, cx));
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tree_input.read(cx).is_focused(w));
            match &s.tree_dialog {
                Some(TreeDialog::PickFolder { filtered, kb_focus, .. }) => {
                    assert!(filtered.is_empty());
                    assert_eq!(*kb_focus, PickFolderFocus::Input);
                }
                _ => panic!("expected PickFolder"),
            }
        });
    }

    #[cfg(feature = "shot")]
    fn lazy_draft_state(path: PathBuf, text: &str, base: &str) -> crate::session::TabState {
        crate::session::TabState {
            path,
            mode: crate::modes::Mode::Read,
            block: 0,
            offset_y: 0.0,
            caret: None,
            source_top: None,
            folds: Vec::new(),
            details: None,
            generated: false,
            group_id: None,
            draft: None,
            file_draft: Some(crate::session::FileDraftState {
                text: text.to_string(),
                base: base.to_string(),
            }),
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_queued_rename_cannot_take_a_replacement_after_a_link_question() {
        let _guard = tree_write_test_guard();
        let root = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-queued-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dest = root.join("Sub");
        std::fs::create_dir_all(&dest).unwrap();
        let source = root.join("Alpha.md");
        std::fs::write(&source, "# Alpha\n").unwrap();
        std::fs::write(root.join("Move.md"), "# Move\n").unwrap();
        std::fs::write(root.join("Link.md"), "[Move](Move.md)\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx, root.join("settings.json"), Some(vec![root.clone()]), false,
        );
        shell.update(&mut cx, |s, w, cx| s.confirm_move(&root.join("Move.md"), &dest, w, cx)).unwrap();
        cx.run_until_parked();
        shell.update(&mut cx, |s, w, cx| {
            assert!(matches!(s.tree_dialog, Some(TreeDialog::AskLinks { kind: AskLinksKind::Move, .. })));
            let job = TreeOpJob::plan_rename(source.clone(), "Beta".into(), "Alpha".into(), None, cx);
            enqueue_tree_op(s, job, w, cx);
        }).unwrap();
        cx.run_until_parked();
        std::fs::rename(&source, root.join("Held.md")).unwrap();
        std::fs::write(&source, "# Someone else\n").unwrap();
        shell.update(&mut cx, |s, w, cx| s.close_tree_dialog(w, cx)).unwrap();
        cx.run_until_parked();
        shell.update(&mut cx, |s, _, _| {
            assert!(!s.tree_ops_busy() && s.tree_dialog.is_none());
            assert_eq!(s.toast.as_ref().unwrap().message, t("源文件已被修改或替换，请重试"));
        }).unwrap();
        assert_eq!(std::fs::read_to_string(source).unwrap(), "# Someone else\n");
        assert_eq!(std::fs::read_to_string(root.join("Held.md")).unwrap(), "# Alpha\n");
        assert!(!root.join("Beta.md").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn lazy_file_draft_participates_in_rename_move_trash_and_link_rewrite() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-lazy-draft-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let sub = lib.join("sub");
        let dest = lib.join("dest").join("deep");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&dest).unwrap();

        let target = lib.join("target.md");
        let other = lib.join("other.md");
        let inside = sub.join("inside.md");
        let sub_idx = sub.join("_目录.md");
        let target_disk = "# Target\n\nbody\n";
        let other_disk = "# Other\n\nplain\n";
        let inside_disk = "# Inside\n\n[Ref](../other.md)\n";
        let idx_disk = "# Sub\n\n- [Inside](inside.md)\n";
        std::fs::write(&target, target_disk).unwrap();
        std::fs::write(&other, other_disk).unwrap();
        std::fs::write(&inside, inside_disk).unwrap();
        std::fs::write(&sub_idx, idx_disk).unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let (target_tid, other_tid, inside_tid, idx_tid) = shell
            .update(&mut cx, |s, _, cx| {
                let target_tab = s.make_lazy_tab(
                    target.clone(),
                    lazy_draft_state(target.clone(), "# Target\n\nunsaved edit\n", target_disk),
                    cx,
                );
                let other_tab = s.make_lazy_tab(
                    other.clone(),
                    lazy_draft_state(other.clone(), "# Other\n\n[T](target.md)\nunsaved note\n", other_disk),
                    cx,
                );
                let inside_tab = s.make_lazy_tab(
                    inside.clone(),
                    lazy_draft_state(inside.clone(), "# Inside\n\n[Ref](../other.md)\nunsaved move\n", inside_disk),
                    cx,
                );
                let idx_tab = s.make_lazy_tab(
                    sub_idx.clone(),
                    lazy_draft_state(sub_idx.clone(), "# Sub\n\n- [Inside](inside.md)\nunsaved index\n", idx_disk),
                    cx,
                );
                let ids = (target_tab.id, other_tab.id, inside_tab.id, idx_tab.id);
                s.tabs.push(target_tab);
                s.tabs.push(other_tab);
                s.tabs.push(inside_tab);
                s.tabs.push(idx_tab);
                let drafts = s.collect_open_drafts(cx);
                assert_eq!(drafts.get(&treeops::path_key(&target.to_string_lossy())).map(String::as_str), Some("# Target\n\nunsaved edit\n"));
                assert_eq!(drafts.get(&treeops::path_key(&other.to_string_lossy())).map(String::as_str), Some("# Other\n\n[T](target.md)\nunsaved note\n"));
                ids
            })
            .unwrap();

        // 1. Rename target.md while other.md links to it only in its lazy draft.
        shell
            .update(&mut cx, |s, w, cx| {
                enqueue_tree_op(
                    s,
                    TreeOpJob::plan_rename(
                        target.clone(), "Renamed".into(), "Target".into(), None, cx,
                    ),
                    w,
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, w, cx| {
                assert!(
                    matches!(
                        &s.tree_dialog,
                        Some(TreeDialog::AskLinks { affected, .. })
                            if affected.iter().any(|a| marklore_core::backlinks::same_path(&a.path, &other))
                    ),
                    "expected lazy draft linker in AskLinks dialog"
                );
                s.submit_tree_dialog(w, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let renamed_path = shell
            .update(&mut cx, |s, _, _| {
                let t_tab = s.tabs.iter().find(|t| t.id == target_tid).unwrap();
                assert!(t_tab.is_lazy());
                assert_ne!(t_tab.path, target);
                assert_eq!(t_tab.lazy_state().unwrap().path, t_tab.path);
                let t_fd = t_tab.lazy_state().unwrap().file_draft.as_ref().unwrap();
                assert!(t_fd.text.contains("# Renamed"), "{t_fd:?}");
                assert!(t_fd.text.contains("unsaved edit"), "{t_fd:?}");

                let o_tab = s.tabs.iter().find(|t| t.id == other_tid).unwrap();
                assert!(o_tab.is_lazy());
                let new_name = t_tab.path.file_name().unwrap().to_string_lossy().into_owned();
                let o_fd = o_tab.lazy_state().unwrap().file_draft.as_ref().unwrap();
                assert!(!o_fd.text.contains("(target.md)"), "{o_fd:?}");
                assert!(o_fd.text.contains(&new_name), "{o_fd:?}");
                assert!(o_fd.text.contains("unsaved note"), "{o_fd:?}");
                t_tab.path.clone()
            })
            .unwrap();
        assert!(renamed_path.exists());

        // 2. Trash is refused for a lazy tab with unsaved text, and creating a sibling patches the lazy index draft.
        shell
            .update(&mut cx, |s, w, cx| {
                s.toast = None;
                s.start_trash(&inside, "inside.md", false, w, cx);
                assert!(s.tree_dialog.is_none());
                assert!(s.toast.is_some());
                enqueue_tree_op(
                    s,
                    TreeOpJob::CreateEntry {
                        root: lib.clone(),
                        folder: sub.clone(),
                        typed: "Added".into(),
                        is_folder: false,
                        under: None,
                    },
                    w,
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, _| {
                let idx_tab = s.tabs.iter().find(|t| t.id == idx_tid).unwrap();
                assert!(idx_tab.is_lazy());
                let fd = idx_tab.lazy_state().unwrap().file_draft.as_ref().unwrap();
                assert!(fd.text.contains("Added"), "{fd:?}");
                assert!(fd.text.contains("unsaved index"), "{fd:?}");
            })
            .unwrap();

        // 3. Move inside.md deeper into dest/deep so its relative link inside the lazy draft is rewritten.
        shell
            .update(&mut cx, |s, w, cx| {
                enqueue_tree_op(
                    s,
                    TreeOpJob::PlanMove {
                        bounds: lib.clone(),
                        source_root: lib.clone(),
                        source: inside.clone(),
                        dest: dest.clone(),
                    },
                    w,
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, w, cx| {
                if matches!(s.tree_dialog, Some(TreeDialog::AskLinks { .. })) {
                    s.submit_tree_dialog(w, cx);
                }
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, w, cx| {
                let i_ix = s.tabs.iter().position(|t| t.id == inside_tid).unwrap();
                let expected = dest.join("inside.md");
                assert!(s.tabs[i_ix].is_lazy());
                assert_eq!(s.tabs[i_ix].path, expected);
                assert_eq!(s.tabs[i_ix].lazy_state().unwrap().path, expected);
                let fd = s.tabs[i_ix].lazy_state().unwrap().file_draft.as_ref().unwrap();
                assert!(fd.text.contains("../../other.md"), "{fd:?}");
                assert!(fd.text.contains("unsaved move"), "{fd:?}");

                // Hydrating renamed, linker, and moved tabs keeps user text without false conflicts.
                for tid in [target_tid, other_tid, inside_tid] {
                    let ix = s.tabs.iter().position(|t| t.id == tid).unwrap();
                    let ed = s.hydrate_tab(ix, w, cx).unwrap();
                    assert!(!s.disk.conflicts.contains_key(&ed.entity_id()));
                    assert!(s.tabs[ix].dirty);
                }
                let t_ix = s.tabs.iter().position(|t| t.id == target_tid).unwrap();
                let o_ix = s.tabs.iter().position(|t| t.id == other_tid).unwrap();
                let i_ix = s.tabs.iter().position(|t| t.id == inside_tid).unwrap();
                assert!(s.tabs[t_ix].editor().unwrap().read(cx).note_text().contains("unsaved edit"));
                assert!(s.tabs[o_ix].editor().unwrap().read(cx).note_text().contains("unsaved note"));
                assert!(s.tabs[i_ix].editor().unwrap().read(cx).note_text().contains("../../other.md"));
            })
            .unwrap();

        // 4. A disk rewrite against the lazy draft's base advances both text and base without a conflict.
        shell
            .update(&mut cx, |s, _, cx| {
                let p = lib.join("disk_rw.md");
                let mut tab = s.make_lazy_tab(
                    p.clone(),
                    lazy_draft_state(p.clone(), "# Old\n\nuser\n", "# Old\n\norig\n"),
                    cx,
                );
                let out = tab.apply_lazy_disk_rewrite(false, Some((&p, "# Old\n\norig\n", "# New\n\norig\n")));
                assert!(out.changed);
                assert_eq!(out.skipped_conflicts, 0);
                let fd = tab.lazy_state().unwrap().file_draft.as_ref().unwrap();
                assert_eq!(fd.base, "# New\n\norig\n");
                assert_eq!(fd.text, "# New\n\nuser\n");
                assert!(tab.dirty);
            })
            .unwrap();

        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn text_typed_while_a_note_goes_to_the_recycle_bin_is_kept() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-typed-during-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let folder = lib.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let (kept, closed) = (folder.join("kept.md"), folder.join("closed.md"));
        std::fs::write(&kept, "# Kept\n\nbody\n").unwrap();
        std::fs::write(&closed, "# Closed\n\nbody\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let open = |s: &Shell| s.tabs.iter().filter(|t| !t.is_start()).map(|t| t.path.clone()).collect::<Vec<_>>();
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![closed.clone(), kept.clone()], w, cx);
                let ed = s.editor().cloned().unwrap();
                ed.update(cx, |e, cx| e.replace_text_in_memory("# Kept\n\nedited\n".into(), cx));
                // Typed after the question was answered, before the move began: nothing goes.
                enqueue_tree_op(s, TreeOpJob::TrashEntry { root: lib.clone(), target_path: folder.clone() }, w, cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert!(kept.is_file() && closed.is_file());
        shell
            .update(&mut cx, |s, w, cx| {
                assert!(!s.tree_ops_busy());
                assert!(s.toast.as_ref().unwrap().message.contains("kept.md"));
                assert_eq!(open(s), [closed.clone(), kept.clone()]);
                // Typed during the move: the text stays open, the unchanged note closes.
                s.close_trashed_tabs(&folder, &no_twins(), w, cx);
                assert_eq!(open(s), [kept.clone()]);
                assert!(s.editor().unwrap().read(cx).note_text().contains("edited"));
                // The start page before the only note goes with it.
                s.remove(0, w, cx);
                s.open_paths(vec![closed.clone()], w, cx);
                s.open_start_tab(w, cx);
                s.tabs.swap(0, 1);
                assert!(s.tabs[0].is_start() && s.tabs.len() == 2);
                s.close_trashed_tabs(&folder, &no_twins(), w, cx);
                assert!(s.tabs.is_empty() && s.active.is_none());
            })
            .unwrap();

        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn save_before_close_waiting_behind_trash_clears_closing_state() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-save-behind-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("note.md");
        let other = lib.join("other.md");
        std::fs::write(&note, "# Note\n\nbody\n").unwrap();
        std::fs::write(&other, "# Other\n\nbody\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let ed_id = shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![other.clone(), note.clone()], w, cx);
                let ed = s.editor().cloned().unwrap();
                ed.update(cx, |e, cx| {
                    e.replace_text_in_memory("# Note\n\nedited\n".into(), cx);
                });
                let ed_id = ed.entity_id();
                s.disk.closing = true;
                s.disk.quit_after_close = true;
                s.disk.closing_session = Some(crate::session::Session::default());
                let note_bg = note.clone();
                let note_apply = note.clone();
                enqueue_tree_op(
                    s,
                    TreeOpJob::AiWrite {
                        write: Box::new(move |_| {
                            let _ = std::fs::remove_file(&note_bg);
                            Box::new(move |s, w, cx| {
                                let ix = s.tabs.iter().position(|t| t.path == note_apply).unwrap();
                                s.remove(ix, w, cx);
                            })
                        }),
                    },
                    w,
                    cx,
                );
                enqueue_tree_op(
                    s,
                    TreeOpJob::SaveNote {
                        editor_id: ed_id,
                        rename_heading: false,
                        after: SaveAfter::ConfirmClose(crate::shell::AfterClose::Window),
                        report: None,
                    },
                    w,
                    cx,
                );
                ed_id
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, w, cx| {
                assert!(s.index_of(ed_id).is_none());
                assert!(!s.disk.closing);
                assert!(!s.disk.quit_after_close);
                assert!(s.disk.closing_session.is_none());
                assert!(s.tab_ext.pending_batch_close.is_empty());
                assert!(!s.has_pending_save_close());
                assert!(!s.tree_ops_busy());
                assert!(s.request_window_close(w, cx));
            })
            .unwrap();

        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn close_confirm_follows_tab_id_across_removal_and_move() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-close-confirm-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let first = lib.join("first.md");
        let target = lib.join("target.md");
        let keep = lib.join("keep.md");
        std::fs::write(&first, "# First\n").unwrap();
        std::fs::write(&target, "# Target\n").unwrap();
        std::fs::write(&keep, "# Keep\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let paths = |s: &Shell| s.tabs.iter().map(|t| t.path.clone()).collect::<Vec<_>>();
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![first.clone(), target.clone(), keep.clone()], w, cx);
                let target_ed = s.tabs[1].editor().cloned().unwrap();
                let keep_ed = s.tabs[2].editor().cloned().unwrap();
                target_ed.update(cx, |e, cx| e.replace_text_in_memory("# Target\n\ndiscard\n".into(), cx));
                keep_ed.update(cx, |e, cx| e.replace_text_in_memory("# Keep\n\nkeep edited\n".into(), cx));

                // Another tab closes before the question is answered.
                s.close(1, w, cx);
                assert!(s.pending.is_some());
                s.remove(0, w, cx);
                assert!(s.pending.is_some());
                s.answer(crate::shell::Choice::Discard, w, cx);
                assert_eq!(paths(s), [keep.clone()]);
                assert_eq!(s.tabs[0].editor().unwrap().read(cx).note_text(), "# Keep\n\nkeep edited\n");
                assert!(s.accepting_input());

                // Tabs swap positions while the question is open.
                s.open_paths(vec![target.clone()], w, cx);
                assert_eq!(paths(s), [keep.clone(), target.clone()]);
                s.tabs[1].editor().cloned().unwrap().update(cx, |e, cx| {
                    e.replace_text_in_memory("# Target\n\ndiscard 2\n".into(), cx);
                });
                s.close(1, w, cx);
                s.tabs.swap(0, 1);
                s.answer(crate::shell::Choice::Discard, w, cx);
                assert_eq!(paths(s), [keep.clone()]);
                assert_eq!(s.tabs[0].editor().unwrap().read(cx).note_text(), "# Keep\n\nkeep edited\n");
                assert!(s.accepting_input());

                // Removing the confirmed tab itself clears the question.
                s.open_paths(vec![target.clone()], w, cx);
                s.tabs[1].editor().cloned().unwrap().update(cx, |e, cx| {
                    e.replace_text_in_memory("# Target\n\ndiscard 3\n".into(), cx);
                });
                s.close(1, w, cx);
                s.remove(1, w, cx);
                assert!(s.pending.is_none());
                assert!(s.accepting_input());
                assert_eq!(paths(s), [keep.clone()]);
                assert_eq!(s.tabs[0].editor().unwrap().read(cx).note_text(), "# Keep\n\nkeep edited\n");

                // Answering after the confirmed tab is already gone does nothing to other tabs.
                s.open_paths(vec![target.clone()], w, cx);
                s.tabs[1].editor().cloned().unwrap().update(cx, |e, cx| {
                    e.replace_text_in_memory("# Target\n\ndiscard 4\n".into(), cx);
                });
                s.close(1, w, cx);
                s.tabs.swap(0, 1);
                s.tabs.remove(0);
                s.active = Some(0);
                s.answer(crate::shell::Choice::Discard, w, cx);
                assert!(s.pending.is_none());
                assert!(s.accepting_input());
                assert_eq!(paths(s), [keep.clone()]);
                assert_eq!(s.tabs[0].editor().unwrap().read(cx).note_text(), "# Keep\n\nkeep edited\n");
            })
            .unwrap();

        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_report_outcome_distinguishes_written_unchanged_and_failed() {
        assert_eq!(save_report_outcome::<(), &str>(&Ok(Some(()))), SaveOutcome::Written);
        assert_eq!(save_report_outcome::<(), &str>(&Ok(None)), SaveOutcome::Unchanged);
        assert_eq!(save_report_outcome::<(), &str>(&Err("io")), SaveOutcome::Failed);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn save_note_reports_unchanged_when_edits_cancel_out() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-save-unchanged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("note.md");
        std::fs::write(&note, "hello world\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let got = std::rc::Rc::new(std::cell::Cell::new(None));
        let got_cb = got.clone();
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![note.clone()], w, cx);
                let ed = s.editor().cloned().unwrap();
                let ed_id = ed.entity_id();
                ed.update(cx, |e, cx| {
                    e.apply_proposal_text("hello world\n".into(), cx);
                });
                enqueue_tree_op(
                    s,
                    TreeOpJob::SaveNote {
                        editor_id: ed_id,
                        rename_heading: false,
                        after: SaveAfter::None,
                        report: Some(Box::new(move |outcome, _, _| {
                            got_cb.set(Some(outcome));
                        })),
                    },
                    w,
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(got.get(), Some(SaveOutcome::Unchanged));
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "hello world\n");
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_name_or_question_closed_leaves_the_keys_where_it_was_opened_from() {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-keys-after-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("a.md");
        std::fs::write(&note, "# A\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        shell
            .update(&mut cx, |s, w, cx| {
                s.sidebar_visible = true;
                s.open_paths(vec![note.clone()], w, cx);
                let in_note = s.editor().unwrap().read(cx).focus.clone();
                let in_tree = s.tree.as_ref().unwrap().focus.clone();
                let rename = |s: &mut Shell, w: &mut Window, cx: &mut Context<Shell>| {
                    let kind = NamePromptKind::Rename { old_name: "a.md".into(), is_dir: false };
                    s.open_name_prompt(kind, lib.clone(), "a.md", w, cx);
                    assert!(s.tree_input.read(cx).is_focused(w));
                };
                for origin in [&in_tree, &in_note] {
                    w.focus(origin, cx);
                    rename(s, w, cx);
                    s.close_tree_dialog(w, cx);
                    assert!(s.tree_dialog.is_none() && origin.is_focused(w), "a name given up");
                    rename(s, w, cx);
                    s.submit_tree_dialog(w, cx);
                    assert!(s.tree_dialog.is_none() && origin.is_focused(w), "a name finished");
                    s.start_trash(&note, "a.md", false, w, cx);
                    assert!(!origin.is_focused(w));
                    s.close_tree_dialog(w, cx);
                    assert!(s.tree_dialog.is_none() && origin.is_focused(w), "a question answered with no");
                }
                // Ended by a click in the note: the keys stay there.
                w.focus(&in_tree, cx);
                rename(s, w, cx);
                w.focus(&in_note, cx);
                s.submit_tree_dialog(w, cx);
                assert!(s.tree_dialog.is_none() && in_note.is_focused(w));
            })
            .unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_deletion_asked_for_in_the_tree_leaves_the_keys_there() {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-keys-after-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let notes = ["a.md", "b.md", "c.md", "d.md"].map(|name| lib.join(name));
        for note in &notes {
            std::fs::write(note, "text\n").unwrap();
        }
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        shell
            .update(&mut cx, |s, w, cx| {
                s.sidebar_visible = true;
                s.open_paths(notes.to_vec(), w, cx);
                let in_tree = s.tree.as_ref().unwrap().focus.clone();
                let shown = |s: &Shell| s.active_path().unwrap().to_path_buf();
                let open = |s: &Shell| s.tabs.iter().filter(|tab| !tab.is_start()).count();

                // Outside every library nothing is moved: only the question is answered.
                w.focus(&in_tree, cx);
                s.start_trash(&dir.join("elsewhere.md"), "elsewhere.md", false, w, cx);
                s.submit_tree_dialog(w, cx);
                assert!(s.tree_dialog.is_none() && !s.tree_ops_busy());
                assert!(in_tree.is_focused(w));

                s.close_trashed_tabs(&shown(s), &no_twins(), w, cx);
                assert_eq!(open(s), 3);
                assert!(in_tree.is_focused(w));

                // Asked for in the note: the note shown next has them.
                let in_note = s.editor().unwrap().read(cx).focus.clone();
                w.focus(&in_note, cx);
                s.close_trashed_tabs(&shown(s), &no_twins(), w, cx);
                assert_eq!(open(s), 2);
                assert!(s.editor().unwrap().read(cx).focus.is_focused(w));

                // Gone to another field meanwhile: they stay in it.
                let field = s.tree_input.read(cx).focus_handle(cx);
                w.focus(&field, cx);
                s.close_trashed_tabs(&shown(s), &no_twins(), w, cx);
                assert_eq!(open(s), 1);
                assert!(field.is_focused(w));

                // The last note.
                w.focus(&in_tree, cx);
                s.close_trashed_tabs(&shown(s), &no_twins(), w, cx);
                assert!(s.tabs.is_empty());
                assert!(in_tree.is_focused(w));
            })
            .unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_tree_menu_entry_that_opens_nothing_gives_the_keys_back() {
        let mut cx = gpui::TestAppContext::single();
        crate::editor::enable_test_clipboard();
        let shell = crate::showcase::tests::headless_shell(&mut cx, "settings.json".into(), None, false);
        shell
            .update(&mut cx, |s, window, cx| {
                s.new_note(window, cx);
                let ed_focus = s.editor().unwrap().read(cx).focus.clone();
                window.focus(&ed_focus, cx);
                let target = TreeMenuTarget {
                    path: PathBuf::from("lib/a.md"),
                    name: "a.md".into(),
                    folder: PathBuf::from("lib"),
                    is_dir: false,
                    top: None,
                    is_index: false,
                    index_path: None,
                    heading: Some("A".into()),
                    mismatch: false,
                    missing_count: 0,
                    has_subpages: false,
                };
                s.open_tree_menu(target, gpui::point(gpui::px(40.0), gpui::px(40.0)), window, cx);
                assert!(!ed_focus.is_focused(window));
                let copy = s.tree_menu.as_ref().unwrap().items.iter().position(|e| {
                    matches!(e, TreeMenuEntry::Item { action: TreeMenuAction::CopyLink, disabled: false, .. })
                });
                assert!(s.activate_tree_menu_entry(copy.unwrap(), window, cx));
                assert!(s.tree_menu.is_none());
                assert!(ed_focus.is_focused(window));
            })
            .unwrap();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn start_trash_warns_when_open_unsaved_note_inside_folder_is_spelled_differently() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-trash-spelling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("Sub");
        let sibling = dir.join("Other");
        let prefix_dir = dir.join("SubBoxes");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::create_dir_all(&prefix_dir).unwrap();
        let real_note = sub.join("Übung.md");
        std::fs::write(&real_note, "# Old\n").unwrap();

        let alt_note = {
            #[cfg(windows)]
            {
                let plain = marklore_core::paths::strip_verbatim_prefix(&sibling.to_string_lossy());
                let mut chars = plain.chars();
                let flipped_drive = match chars.next() {
                    Some(c) if c.is_ascii_uppercase() => c.to_ascii_lowercase().to_string(),
                    Some(c) => c.to_ascii_uppercase().to_string(),
                    None => String::new(),
                };
                PathBuf::from(format!(
                    "{}{}/../sub/übung.md",
                    flipped_drive,
                    chars.as_str().replace('\\', "/")
                ))
            }
            #[cfg(not(windows))]
            {
                sibling.join("..").join("Sub").join("Übung.md")
            }
        };

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell
            .update(&mut cx, |s, window, cx| {
                let ed = reload_test_editor(alt_note.clone(), "# Old\n", cx);
                ed.update(cx, |e, cx| e.apply_document_text("# Unsaved\n".into(), true, cx));
                s.insert_tab(alt_note, ed, false, cx);

                // Prefix-named sibling folder `SubBoxes` must not be blocked by `Sub/Übung.md`.
                s.start_trash(&prefix_dir, "SubBoxes", true, window, cx);
                assert!(
                    matches!(s.tree_dialog, Some(TreeDialog::ConfirmTrash { .. })),
                    "prefix sibling folder was wrongly blocked"
                );
                s.tree_dialog = None;

                // Deleting `Sub` must warn about the unsaved note despite the different spelling.
                s.start_trash(&sub, "Sub", true, window, cx);
                assert!(
                    s.tree_dialog.is_none(),
                    "expected unsaved warning instead of ConfirmTrash dialog"
                );
                let toast = s.toast.as_ref().map(|t| t.message.as_str()).unwrap_or("");
                assert!(toast.contains("有未保存的修改"), "unexpected toast: {toast:?}");
            })
            .unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn clean_open_page_reloads_after_tree_rewrite_index_edit_and_backlink_repair_across_spellings() {
        let _guard = tree_write_test_guard();
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-reload-spelling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("Sub");
        let sibling = dir.join("Other");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();

        let note_canon = sub.join("Note.md");
        let before = "See [Target](old.md)\n";
        let after = "See [Target](new.md)\n";
        std::fs::write(&note_canon, after).unwrap();

        let alt_spelling = |canon_sub_file: &str| -> PathBuf {
            #[cfg(windows)]
            {
                let plain = marklore_core::paths::strip_verbatim_prefix(&sibling.to_string_lossy());
                let mut chars = plain.chars();
                let flipped_drive = match chars.next() {
                    Some(c) if c.is_ascii_uppercase() => c.to_ascii_lowercase().to_string(),
                    Some(c) => c.to_ascii_uppercase().to_string(),
                    None => String::new(),
                };
                PathBuf::from(format!(
                    "{}{}/../sub/{}",
                    flipped_drive,
                    chars.as_str().replace('\\', "/"),
                    canon_sub_file.to_lowercase()
                ))
            }
            #[cfg(not(windows))]
            {
                sibling.join("..").join("Sub").join(canon_sub_file)
            }
        };

        let note_alt = alt_spelling("Note.md");
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);

        // 1. Tree rename/move/undo outcome reload (`apply_outcome_with_reloads`).
        let ed = shell
            .update(&mut cx, |s, window, cx| {
                let ed = reload_test_editor(note_alt.clone(), before, cx);
                s.insert_tab(note_alt.clone(), ed.clone(), false, cx);
                let outcome = treeops::OpOutcome {
                    rename: None,
                    target_path: note_canon.clone(),
                    moves: Vec::new(),
                    rewritten_paths: vec![note_canon.clone()],
                    rewritten_count: 1,
                    draft_patches: Vec::new(),
                    disk_rewrites: vec![(note_canon.clone(), before.to_string(), after.to_string())],
                    undo: None,
                    notices: Vec::new(),
                    failed: Vec::new(),
                    unchecked: Vec::new(),
                    case_twins: treeops::CaseTwins::read([&note_canon]),
                };
                let applied = s.apply_outcome_with_reloads(outcome, Default::default(), window, cx);
                assert_eq!(applied.skipped_conflicts, 0);
                assert_eq!(ed.read(cx).note_text(), after);
                assert_eq!(ed.read(cx).saved_text(), after);
                ed
            })
            .unwrap();

        // 2. Backlink repair rewrite (`apply_backlink_rewrite` -> `take_repaired_text`).
        let repaired = "See [Target](fixed.md)\n";
        let write = treeops::rewrite_note(&note_canon, &dir.join(".backups"), |_| Some(repaired.into())).unwrap().unwrap();
        shell
            .update(&mut cx, |s, _, cx| {
                let id = ed.entity_id();
                let batch = treeops::UndoBatch::repair(&note_canon, &sub.join("fixed.md"), write);
                queue::apply_backlink_rewrite(
                    s,
                    id,
                    &note_canon,
                    batch,
                    Some(repaired.to_string()),
                    Some(after.to_string()),
                    "ok".into(),
                    cx,
                );
                assert_eq!(ed.read(cx).note_text(), repaired);
                assert_eq!(ed.read(cx).saved_text(), repaired);
            })
            .unwrap();

        // 3. Index page edit reload (`apply_tree_index_rewrite` + `reread_rewritten_editor_from`).
        let idx_canon = sub.join("SUMMARY.md");
        let idx_before = "- [A](a.md)\n- [B](b.md)\n";
        let idx_after = "- [A](a.md)\n  - [B](b.md)\n";
        std::fs::write(&idx_canon, idx_after).unwrap();
        let idx_alt = alt_spelling("SUMMARY.md");
        let twins = treeops::CaseTwins::read([&idx_canon]);
        let idx_ed = shell
            .update(&mut cx, |s, _, cx| {
                let idx_ed = reload_test_editor(idx_alt.clone(), idx_before, cx);
                s.insert_tab(idx_alt, idx_ed.clone(), false, cx);
                apply_tree_index_rewrite(
                    s,
                    &idx_canon,
                    Some((idx_before.to_string(), idx_after.to_string())),
                    &twins,
                    cx,
                );
                assert_eq!(idx_ed.read(cx).note_text(), idx_after);
                idx_ed
            })
            .unwrap();
        let _ = idx_ed;
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
