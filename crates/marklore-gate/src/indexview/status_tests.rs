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
        assert_eq!(info.statuses.get(&key), Some(&false));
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
        assert_eq!(info.statuses.get(&key), Some(&false));
        seed(ix.folder.as_mut().unwrap(), &scan);
        assert_eq!(ix.folder.as_ref().unwrap().statuses.get(&key), Some(&true));

        // A change elsewhere, or beside the target, leaves the marks alone.
        assert!(!ix.recheck_link_targets(&[other.join("z.md"), dir.join("other2")]));
        // The folder above the target renamed away: the link is checked again.
        let moved = dir.join("moved");
        fs::rename(&other, &moved).unwrap();
        assert!(ix.recheck_link_targets(&[other.clone(), moved]));
        seed(ix.folder.as_mut().unwrap(), &scan);
        assert_eq!(ix.folder.as_ref().unwrap().statuses.get(&key), Some(&false));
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
        assert_eq!(prepared.statuses.get(&n_key), Some(&false));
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
}
