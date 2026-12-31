//! Link status marks of an index page kept current when other programs
//! create, delete or rename what a link reaches outside the page's folder
//! (#T349).
#[cfg(test)]
mod suite {
    use super::super::load::{seed_visible_status_checks_sync, status_check_key};
    use super::super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marklore-ixstatus-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The page's status checks as a rebuild asks for them, run at once.
    fn seed(info: &mut FolderInfo, scan: &IndexScan) {
        seed_visible_status_checks_sync(None, scan, info);
    }

    #[test]
    fn a_link_out_of_the_folder_is_checked_again_when_its_target_changes() {
        let dir = temp("outside");
        let (book, other) = (dir.join("book"), dir.join("other"));
        fs::create_dir_all(&book).unwrap();
        fs::create_dir_all(&other).unwrap();
        let scan = index_list::scan_index("# Book\n\n- [Elsewhere](../other/n.md)\n");
        let key = status_check_key(&book, "../other/n.md");
        let mut ix = IndexViewState::new();
        let mut info = FolderInfo::new(book.clone());
        info.status = LoadStatus::Ready;
        seed(&mut info, &scan);
        assert_eq!(info.present(&key), Some(false));
        ix.folder = Some(info);

        // Another program creates the note. The page's own folder did not
        // change, so the folder changes leave its mark as it was.
        let n = other.join("n.md");
        fs::write(&n, "# N\n").unwrap();
        let batch = crate::watch::Batch {
            changes: vec![crate::watch::Change { path: n.clone(), action: crate::watch::Action::Added }],
            ..Default::default()
        };
        assert!(crate::extsync::index_changes_for_batch(&batch, std::slice::from_ref(&book)).is_empty());
        // The change reaches the link: it is checked again, and its old mark
        // stays until the new check lands.
        let version = ix.folder.as_ref().unwrap().version;
        assert!(ix.recheck_link_targets(std::slice::from_ref(&n)));
        let info = ix.folder.as_mut().unwrap();
        assert!(info.version > version && !info.checking.contains(&key));
        assert_eq!(info.present(&key), Some(false));
        seed(ix.folder.as_mut().unwrap(), &scan);
        assert_eq!(ix.folder.as_ref().unwrap().present(&key), Some(true));

        // A change elsewhere, or beside the target, leaves the marks alone.
        assert!(!ix.recheck_link_targets(&[other.join("z.md"), dir.join("other2")]));
        // The folder above the target renamed away: the link is checked again.
        let moved = dir.join("moved");
        fs::rename(&other, &moved).unwrap();
        assert!(ix.recheck_link_targets(&[other.clone(), moved]));
        seed(ix.folder.as_mut().unwrap(), &scan);
        assert_eq!(ix.folder.as_ref().unwrap().present(&key), Some(false));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_links_whose_target_changed_are_checked_again() {
        // Review folders6 #6 (#T358): the other links keep their checks,
        // and a check queued, not started yet, is not asked for twice.
        let dir = temp("only");
        let (book, other) = (dir.join("book"), dir.join("other"));
        fs::create_dir_all(&book).unwrap();
        fs::create_dir_all(&other).unwrap();
        let scan = index_list::scan_index("# Book\n\n- [N](../other/n.md)\n- [M](../other/m.md)\n- [Q](../other/q.md)\n");
        let [n_key, m_key, q_key] = ["n", "m", "q"].map(|s| status_check_key(&book, &format!("../other/{s}.md")));
        let mut ix = IndexViewState::new();
        let mut info = FolderInfo::new(book.clone());
        info.status = LoadStatus::Ready;
        seed(&mut info, &scan);
        ix.folder = Some(info);
        // q's check is queued (asked for again by an earlier change).
        let q = other.join("q.md");
        ix.status_queue.push_back((q_key.clone(), q.clone(), false));
        let n = other.join("n.md");
        fs::write(&n, "# N\n").unwrap();
        assert!(ix.recheck_link_targets(&[n.clone(), q.clone()]));
        let info = ix.folder.as_ref().unwrap();
        assert!(!info.checking.contains(&n_key));
        assert!(info.checking.contains(&m_key) && info.checking.contains(&q_key));
        assert_eq!(ix.status_queue.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_link_created_while_a_cold_snapshot_is_prepared_is_checked_again() {
        // Review folders6 #1: the snapshot is prepared off the UI thread and
        // seeds n.md as missing; n.md is created, and the change arrives,
        // before the snapshot lands.
        let dir = temp("cold");
        let (book, other) = (dir.join("book"), dir.join("other"));
        fs::create_dir_all(&book).unwrap();
        fs::create_dir_all(&other).unwrap();
        let scan = index_list::scan_index("# Book\n\n- [N](../other/n.md)\n- [M](../other/m.md)\n");
        let (n_key, m_key) = (status_check_key(&book, "../other/n.md"), status_check_key(&book, "../other/m.md"));
        let mut ix = IndexViewState::new();
        let mut loading = FolderInfo::new(book.clone());
        loading.status = LoadStatus::Loading;
        ix.folder = Some(loading);
        let mut prepared = FolderInfo::new(book.clone());
        prepared.status = LoadStatus::Ready;
        seed(&mut prepared, &scan);
        let n = other.join("n.md");
        fs::write(&n, "# N\n").unwrap();
        // Nothing is seeded on the page yet: nothing to check again now.
        assert!(!ix.recheck_link_targets(std::slice::from_ref(&n)));
        // The snapshot lands: its seeded mark for n.md is checked again,
        // and stays until that check lands; m.md keeps its check.
        ix.revalidate_prepared_statuses(&mut prepared);
        assert!(!prepared.checking.contains(&n_key) && prepared.checking.contains(&m_key));
        assert_eq!(prepared.present(&n_key), Some(false));
        assert_eq!(ix.prep_changes, Some(Vec::new()));
        // The next snapshot, prepared after the change, keeps its checks.
        let mut next = FolderInfo::new(book.clone());
        seed(&mut next, &scan);
        ix.revalidate_prepared_statuses(&mut next);
        assert!(next.checking.contains(&n_key));
        // Too many changes to keep: every seeded status is checked again.
        ix.folder.as_mut().unwrap().status = LoadStatus::Loading;
        let many: Vec<PathBuf> = (0..=PREP_CHANGES_MAX).map(|i| dir.join(format!("x{i}.md"))).collect();
        ix.recheck_link_targets(&many);
        assert_eq!(ix.prep_changes, None);
        ix.revalidate_prepared_statuses(&mut next);
        assert!(!next.checking.contains(&n_key) && !next.checking.contains(&m_key));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn queueing_preserves_the_whole_observation_until_publish() {
        use super::super::load::{StatusCheckOutcome, apply_status_check_outcomes, register_target};
        let mut info = FolderInfo::new(PathBuf::from("book"));
        let path = PathBuf::from("book/Sub/x.md");
        let key = status_check_key(&info.folder_path, "Sub/x.md");
        let result = |via_link| StatusCheckOutcome {
            key: key.clone(), probe: TargetProbe::Ambiguous, via_link, linked: None,
        };
        register_target(&mut info, &key, &path, false);
        let seen = crate::watch::next_obs_gen();
        assert!(apply_status_check_outcomes(&mut info, vec![result(true)], Some(seen)).0);
        register_target(&mut info, &key, &path, false);
        assert_eq!(info.status_targets[&key].3, seen);
        assert_eq!(info.statuses[&key], result(true));
        assert!(!apply_status_check_outcomes(&mut info, vec![result(true)], None).0);
        assert!(apply_status_check_outcomes(&mut info, vec![result(false)], None).0);
        assert_eq!(info.statuses[&key], result(false));
    }

    #[test]
    fn applying_resolved_disk_spelling_marks_changed() {
        let dir = temp("resolved-spelling");
        let sub = dir.join("Sub");
        fs::create_dir_all(&sub).unwrap();
        let disk_note = sub.join("D.md");
        fs::write(&disk_note, "# D\n").unwrap();
        let key = status_check_key(&dir, "Sub/d.md");
        let mut info = FolderInfo::new(dir.clone());
        info.status = LoadStatus::Ready;
        info.status_targets.insert(
            key.clone(),
            (
                super::super::path_lower(&dir.join("Sub/d.md")),
                dir.join("Sub/d.md"),
                false,
                0,
            ),
        );
        let (changed, retarget) = super::super::load::apply_status_check_outcomes(
            &mut info,
            vec![super::super::load::StatusCheckOutcome {
                key: key.clone(),
                probe: TargetProbe::Found { path: disk_note.clone(), is_dir: false },
                via_link: false,
                linked: None,
            }],
            Some(crate::watch::next_obs_gen()),
        );
        assert!(changed);
        assert!(retarget);
        assert_eq!(info.present(&key), Some(true));
        assert_eq!(info.resolved(&key), Some(&disk_note));

        // Repeating the identical outcome does not trigger another redraw.
        let (again, _) = super::super::load::apply_status_check_outcomes(
            &mut info,
            vec![super::super::load::StatusCheckOutcome {
                key: key.clone(),
                probe: TargetProbe::Found { path: disk_note.clone(), is_dir: false },
                via_link: false,
                linked: None,
            }],
            None,
        );
        assert!(!again);

        // Changing only the resolved spelling still marks changed.
        let renamed = sub.join("D2.md");
        let (renamed_changed, _) = super::super::load::apply_status_check_outcomes(
            &mut info,
            vec![super::super::load::StatusCheckOutcome {
                key: key.clone(),
                probe: TargetProbe::Found { path: renamed.clone(), is_dir: false },
                via_link: false,
                linked: None,
            }],
            None,
        );
        assert!(renamed_changed);
        assert_eq!(info.resolved(&key), Some(&renamed));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn background_status_check_updates_row_with_disk_spelling_without_other_changes() {
        let dir = temp("bg-spelling");
        let sub = dir.join("Sub");
        fs::create_dir_all(&sub).unwrap();
        let disk_note = sub.join("D.md");
        fs::write(&disk_note, "# D\n").unwrap();
        let index_text = "- [d](Sub/d.md)\n";
        fs::write(dir.join("_目录.md"), index_text).unwrap();

        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window(
            dir.join("_目录.md"),
            index_text,
            &mut cx,
            |ed, _| {
                let mut info = FolderInfo::new(dir.clone());
                info.status = LoadStatus::Ready;
                info.has_presented = true;
                info.unlisted_meta_loaded = true;
                let mut ix = IndexViewState::new();
                ix.folder = Some(info);
                ed.library_root = Some(dir.clone());
                ed.index_view = Some(ix);
            },
        );
        cx.update(|cx| {
            ed.update(cx, |ed, cx| {
                // Initial build sees no status check yet and enqueues `Sub/d.md`.
                super::super::load::sync_index_view(ed, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            ed.update(cx, |ed, _| {
                let ix = ed.index_view.as_ref().unwrap();
                let key = status_check_key(&dir, "Sub/d.md");
                let info = ix.folder.as_ref().unwrap();
                assert_eq!(info.present(&key), Some(true));
                assert_eq!(info.resolved(&key), Some(&disk_note));
                let row = ix
                    .slots
                    .iter()
                    .find_map(|s| match s {
                        IndexSlot::Entry(r) if r.href == "Sub/d.md" => Some(r.as_ref()),
                        _ => None,
                    })
                    .expect("row for Sub/d.md");
                assert!(!row.missing);
                assert_eq!(row.child_path.as_ref(), Some(&disk_note));
            });
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn status_checks_preserve_prior_state_and_publish_via_queue() {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-ixstatus-queue-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sub = dir.join("Sub");
        fs::create_dir_all(&sub).unwrap();
        let target = sub.join("x.md");
        fs::write(&target, "# X\n").unwrap();
        let index_text = "- [x](Sub/x.md)\n";
        fs::write(dir.join("_目录.md"), index_text).unwrap();
        let key = status_check_key(&dir, "Sub/x.md");

        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window(
            dir.join("_目录.md"),
            index_text,
            &mut cx,
            |ed, _| {
                let mut info = FolderInfo::new(dir.clone());
                info.status = LoadStatus::Ready;
                info.has_presented = true;
                info.unlisted_meta_loaded = true;
                let mut ix = IndexViewState::new();
                ix.folder = Some(info);
                ed.library_root = Some(dir.clone());
                ed.index_view = Some(ix);
            },
        );
        cx.update(|cx| {
            ed.update(cx, |ed, cx| {
                super::super::load::start_status_checks(ed, vec![(key.clone(), target.clone(), false)], cx);
            });
        });
        cx.run_until_parked();
        let obs_gen1 = cx.update(|cx| {
            let info = ed.read(cx).index_view.as_ref().unwrap().folder.as_ref().unwrap();
            assert_eq!(info.present(&key), Some(true));
            info.status_targets[&key].3
        });

        // Remove the file and re-queue; prior result and observation generation stay intact while queued.
        fs::remove_file(&target).unwrap();
        cx.update(|cx| {
            ed.update(cx, |ed, cx| {
                let ix = ed.index_view.as_mut().unwrap();
                assert!(ix.recheck_link_targets(std::slice::from_ref(&target)));
                super::super::load::start_status_checks(ed, vec![(key.clone(), target.clone(), false)], cx);
                let info = ed.index_view.as_ref().unwrap().folder.as_ref().unwrap();
                assert_eq!(info.present(&key), Some(true));
                assert_eq!(info.status_targets[&key].3, obs_gen1);
            });
        });
        cx.run_until_parked();
        let obs_gen2 = cx.update(|cx| {
            let info = ed.read(cx).index_view.as_ref().unwrap().folder.as_ref().unwrap();
            assert_eq!(info.present(&key), Some(false));
            assert!(info.status_targets[&key].3 > obs_gen1);
            info.status_targets[&key].3
        });

        // Invalidate the in-flight check AFTER it has actually probed `Found`.
        fs::write(&target, "# X\n").unwrap();
        let (probed_tx, probed_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        cx.update(|cx| {
            ed.update(cx, |ed, cx| {
                let ix = ed.index_view.as_mut().unwrap();
                assert!(ix.recheck_link_targets(std::slice::from_ref(&target)));
                assert!(ix.folder.as_mut().unwrap().checking.insert(key.clone()));
                ix.status_queue.push_back((key.clone(), target.clone(), false));
                super::super::load::pump_status_queue_gated(ed, cx, probed_tx, release_rx);
            });
        });
        let seen = smol_wait_probe(&mut cx, &probed_rx);
        assert_eq!(seen.len(), 1);
        assert!(matches!(seen[0].probe, TargetProbe::Found { .. }), "first probe must see Found: {seen:?}");

        // Now remove the target, invalidate, release the stale Found result, and re-queue.
        fs::remove_file(&target).unwrap();
        cx.update(|cx| {
            ed.update(cx, |ed, cx| {
                let ix = ed.index_view.as_mut().unwrap();
                assert!(ix.recheck_link_targets(std::slice::from_ref(&target)));
                let _ = release_tx.try_send(());
                let _ = cx;
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let info = ed.read(cx).index_view.as_ref().unwrap().folder.as_ref().unwrap();
            assert_eq!(info.present(&key), Some(false), "stale Found result must be dropped");
            assert_eq!(info.status_targets[&key].3, obs_gen2);
        });

        cx.update(|cx| {
            ed.update(cx, |ed, cx| {
                super::super::load::start_status_checks(ed, vec![(key.clone(), target.clone(), false)], cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let info = ed.read(cx).index_view.as_ref().unwrap().folder.as_ref().unwrap();
            assert_eq!(info.present(&key), Some(false));
            assert!(info.status_targets[&key].3 > obs_gen2);
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    fn smol_wait_probe(
        cx: &mut gpui::TestAppContext,
        rx: &async_channel::Receiver<Vec<super::super::load::StatusCheckOutcome>>,
    ) -> Vec<super::super::load::StatusCheckOutcome> {
        for _ in 0..200 {
            if let Ok(res) = rx.try_recv() {
                return res;
            }
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("timed out waiting for background status probe");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn removing_link_prunes_its_status_target_and_watch() {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-ixstatus-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sub = dir.join("Sub");
        fs::create_dir_all(&sub).unwrap();
        let target = sub.join("x.md");
        let keep = sub.join("k.md");
        fs::write(&target, "# X\n").unwrap();
        fs::write(&keep, "# K\n").unwrap();
        let index_text = "- [x](Sub/x.md)\n- [k](Sub/k.md)\n";
        fs::write(dir.join("_目录.md"), index_text).unwrap();
        let x_key = status_check_key(&dir, "Sub/x.md");
        let k_key = status_check_key(&dir, "Sub/k.md");

        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window(
            dir.join("_目录.md"),
            index_text,
            &mut cx,
            |ed, _| {
                let mut info = FolderInfo::new(dir.clone());
                info.status = LoadStatus::Ready;
                info.has_presented = true;
                info.unlisted_meta_loaded = true;
                let mut ix = IndexViewState::new();
                ix.folder = Some(info);
                ed.library_root = Some(dir.clone());
                ed.index_view = Some(ix);
            },
        );
        cx.update(|cx| {
            ed.update(cx, |ed, cx| {
                super::super::load::sync_index_view(ed, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let ed = ed.read(cx);
            let info = ed.index_view.as_ref().unwrap().folder.as_ref().unwrap();
            assert!(info.status_targets.contains_key(&x_key));
            assert!(info.status_targets.contains_key(&k_key));
            assert_eq!(ed.index_link_targets().len(), 2);
        });

        // Remove `Sub/x.md` from the page and sync; it must be pruned immediately.
        cx.update(|cx| {
            ed.update(cx, |ed, cx| {
                super::super::actions::apply_index_text_direct(ed, "- [k](Sub/k.md)\n".to_string(), None, cx);
                super::super::load::sync_index_view(ed, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let ed = ed.read(cx);
            let ix = ed.index_view.as_ref().unwrap();
            let info = ix.folder.as_ref().unwrap();
            assert!(!info.status_targets.contains_key(&x_key));
            assert!(!info.statuses.contains_key(&x_key));
            assert!(!info.checking.contains(&x_key));
            assert!(info.status_targets.contains_key(&k_key));
            assert_eq!(ed.index_link_targets().len(), 1);
            assert_eq!(ed.index_link_targets()[0].0, keep);
        });
        let _ = fs::remove_dir_all(&dir);
    }
}
