#[cfg(test)]
mod suite {
    use super::super::{
        BadgeSlot, DoneKind, IndexCore, SHOW_STEP, ScanEvent, UpsertOutcome, anchor_from_index,
        badge_first_line_top, badge_slot, block_can_have_backlink_badge, capped_groups,
        ensure_backlink_shown, ev_gen, extract_citing_link_text, hidden_count, index_path_key,
        load_diff_job, next_backlink_selection, scan_channel, should_arm_backlinks_close_timer,
        show_more, snippet_parts,
        store_backlinks, store_link_status, store_link_targets, store_read,
        store_repair_options_with_renames, system_time_ms,
    };
    use marklore_core::backlinks::{
        AnchorKind, CandidateReason, RepairAction, SessionRenames, path_key, repair_apply_text,
    };
    use marklore_core::treeops::CaseTwins;
    use marklore_index::store::{Loaded, Note, Store, read_note};
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn parses_headings_slugs_explicit_anchors_and_links() {
        let dir = PathBuf::from(if cfg!(windows) { r"C:\lib\notes" } else { "/lib/notes" });
        let file = dir.join("hub.md");
        let src = concat!(
            "\u{feff}# Title\n\n",
            "## Repeat\n\n",
            "## Repeat\n\n",
            "<a id=\"def-erm\"></a>\n\n",
            "**ERM Definition**: see [Alpha](alpha%201.md#sec) and ![img](pic.png).\n\n",
            "```md\n",
            "[ignored](other.md)\n",
            "```\n\n",
            "Inline `[ignored2](other.md)` and [Self](#title) and [Web](https://example.com).\n"
        );
        let note = Note::new(&file.to_string_lossy(), 0.0, src.to_string());
        let anchors: Vec<_> = note.anchors.iter().map(anchor_from_index).collect();
        assert_eq!(anchors.len(), 4);
        assert_eq!(anchors[0].id, "title");
        assert_eq!(anchors[1].id, "repeat");
        assert_eq!(anchors[2].id, "repeat-1");
        assert_eq!(anchors[3].id, "def-erm");
        assert_eq!(anchors[3].kind, AnchorKind::Explicit);
        assert_eq!(anchors[3].label, "ERM Definition");

        assert_eq!(note.links.len(), 2);
        assert_eq!(path_key(&PathBuf::from(&note.links[0].target)), path_key(&dir.join("alpha 1.md")));
        assert_eq!(note.links[0].fragment, "sec");
        assert_eq!(note.links[0].section, "Repeat");
        assert_eq!(note.links[0].line, 9);
        assert_eq!(note.links[0].column, 25);
        assert_eq!(
            String::from_utf16_lossy(&note.links[0].snippet),
            "**ERM Definition**: see <mark class=\"backlink-hit\">Alpha</mark> and ."
        );
        assert_eq!(path_key(&PathBuf::from(&note.links[1].target)), path_key(&file));
        assert_eq!(note.links[1].fragment, "title");
        assert_eq!(note.links[1].line, 15);
        assert_eq!(note.links[1].column, 35);
        assert_eq!(
            String::from_utf16_lossy(&note.links[1].snippet),
            "Inline `ignored2` and <mark class=\"backlink-hit\">Self</mark> and Web."
        );
    }

    #[test]
    fn index_backlinks_exclude_self_and_summary_and_track_status() {
        let tmp = std::env::temp_dir().join(format!("marklore-backlinks-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sub")).unwrap();
        let hub = tmp.join("hub.md");
        let alpha = tmp.join("alpha.md");
        let summary = tmp.join("_目录.md");
        let moved = tmp.join("sub").join("moved.md");
        fs::write(&hub, "# Hub\n\n## One\n\nSee [Alpha](alpha.md#ok) and [Miss](alpha.md#missing) and [Gone](moved.md).\n").unwrap();
        fs::write(&alpha, "# Alpha\n\n## ok\n\nBack to [Hub](hub.md#one) and [Self](alpha.md#ok).\n").unwrap();
        fs::write(&summary, "- [Hub](hub.md)\n").unwrap();
        fs::write(&moved, "# Moved\n").unwrap();

        let mut store = Store::default();
        let loaded = [&hub, &alpha, &summary, &moved]
            .into_iter()
            .map(|f| read_note(&f.to_string_lossy(), true, None))
            .collect();
        store.apply(loaded);

        let bl = store_backlinks(&store, &hub);
        assert_eq!(bl.len(), 1);
        assert_eq!(bl[0].name, "alpha.md");
        assert_eq!(bl[0].fragment, "one");
        assert_eq!(bl[0].line, 5);

        assert_eq!(store_link_status(&store, &hub, "alpha.md#ok"), LinkStatus::Ok);
        assert_eq!(store_link_status(&store, &hub, "alpha.md#missing"), LinkStatus::MissingAnchor);
        assert_eq!(store_link_status(&store, &hub, "moved.md"), LinkStatus::MissingFile);
        assert_eq!(store_link_status(&store, &hub, "alpha.md#L12C3"), LinkStatus::Ok);
        assert_eq!(store_link_status(&store, &hub, "https://example.com"), LinkStatus::Ok);

        let opts = store_repair_options_with_renames(&store, std::slice::from_ref(&tmp), &[], None, &hub, "moved.md").unwrap();
        assert!(opts.missing);
        assert!(opts.creatable);
        assert_eq!(opts.candidates.len(), 1);
        assert_eq!(opts.candidates[0].rel, "sub/moved.md");
        assert_eq!(opts.candidates[0].reason, CandidateReason::SameName);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scratch_library_matches_electron_index_and_repair() {
        let tmp = std::env::temp_dir().join(format!("marklore-backlinks-lib-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sub")).unwrap();
        let hub_text = "\u{feff}# Hub Note\n\n## Section One\n\nSee [Alpha note](alpha.md), [Beta section](beta.md#sec-two), [Broken link](moved.md), and [Missing anchor](alpha.md#nope).\n\n<a id=\"def-erm\"></a>\n\n**ERM Definition**: Empirical risk minimization minimizes average loss over the sample.";
        let files = [
            ("hub.md", hub_text),
            ("alpha.md", "\u{feff}# Alpha Note\n\nIntro links back to [Hub Overview](hub.md) and [Section One](hub.md#section-one).\n\nAlso see the anchored [ERM definition](hub.md#def-erm) with formula $R_n(h)$ here."),
            ("beta.md", "\u{feff}# Beta Note\n\nFrom Beta we link to [Hub One](hub.md#section-one) in a list item:\n- [x] First check [Hub](hub.md)\n\n## Sec Two\n\n| Item | Value |\n| :--- | ---: |\n| Energy | $E = mc^2$ |\n| Speed | `c` |\n\n```rust\nfn hello() { println!(\"hi\"); }\n```"),
            ("sub/moved.md", "\u{feff}# Moved Note\n\nThis note moved into a subfolder."),
        ];
        let mut store = Store::default();
        for (name, text) in files {
            fs::write(tmp.join(name), text).unwrap();
        }
        let loaded = files
            .iter()
            .map(|(name, _)| read_note(&tmp.join(name).to_string_lossy(), true, None))
            .collect();
        store.apply(loaded);
        let hub = tmp.join("hub.md");
        let got: Vec<(String, String, String, usize, usize, String)> = store_backlinks(&store, &hub)
            .into_iter()
            .map(|b| (b.name, b.fragment, b.section, b.line, b.column, b.snippet))
            .collect();
        let hit = |s: &str| format!("<mark class=\"backlink-hit\">{s}</mark>");
        let want = vec![
            ("alpha.md".to_string(), String::new(), "Alpha Note".to_string(), 3, 21, format!("Intro links back to {} and Section One.", hit("Hub Overview"))),
            ("alpha.md".into(), "section-one".into(), "Alpha Note".into(), 3, 48, format!("Intro links back to Hub Overview and {}.", hit("Section One"))),
            ("alpha.md".into(), "def-erm".into(), "Alpha Note".into(), 5, 23, format!("Also see the anchored {} with formula $R_n(h)$ here.", hit("ERM definition"))),
            ("beta.md".into(), "section-one".into(), "Beta Note".into(), 3, 22, format!("From Beta we link to {} in a list item: - [x] First check Hub", hit("Hub One"))),
            ("beta.md".into(), String::new(), "Beta Note".into(), 4, 19, format!("From Beta we link to Hub One in a list item: - [x] First check {}", hit("Hub"))),
        ];
        assert_eq!(got, want);

        let relocate = repair_apply_text(hub_text, &hub, "moved.md", &RepairAction::Relocate { to: tmp.join("sub").join("moved.md") }).unwrap();
        assert_eq!(relocate.text, hub_text.replace("](moved.md)", "](sub/moved.md)"));
        let remove = repair_apply_text(hub_text, &hub, "moved.md", &RepairAction::Remove).unwrap();
        assert_eq!(remove.text, hub_text.replace("[Broken link](moved.md)", "Broken link"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_channel_delivers_in_order_and_stops_when_receiver_drops() {
        let (tx, rx) = scan_channel();
        assert!(tx.send(ScanEvent::Batch { scan_gen: 1, job_seq: 0, loaded: Vec::new() }));
        assert!(tx.send(ScanEvent::Done {
            scan_gen: 1,
            job_seq: 0,
            kind: DoneKind::Full { keep: Vec::new() },
            ms: 1.0,
        }));
        {
            let q = rx.0.lock().unwrap();
            assert_eq!(q.events.len(), 2);
            assert_eq!(ev_gen(&q.events[0]), 1);
            assert_eq!(ev_gen(&q.events[1]), 1);
        }
        drop(rx);
        assert!(!tx.send(ScanEvent::Batch { scan_gen: 2, job_seq: 0, loaded: Vec::new() }));
    }

    #[test]
    fn store_link_targets_preserves_insertion_order_and_marks_self() {
        let dir = PathBuf::from(if cfg!(windows) { r"C:\lib" } else { "/lib" });
        let a = dir.join("alpha.md");
        let b = dir.join("sub").join("beta.md");
        let mut store = Store::default();
        for (p, txt) in [(&a, "# Alpha\n\n## Sec\n"), (&b, "# Beta\n\n<a id=\"pt\"></a>\n\nBody\n")] {
            let n = Note::new(&p.to_string_lossy(), 0.0, txt.to_string());
            store.notes.insert(n.key.clone(), std::sync::Arc::new(n));
        }
        let targets = store_link_targets(&store, &a);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].name, "alpha.md");
        assert_eq!(targets[0].rel, "");
        assert_eq!(targets[0].anchors.len(), 2);
        assert_eq!(targets[1].name, "beta.md");
        assert_eq!(targets[1].rel, "sub/beta.md");
        assert_eq!(targets[1].anchors.len(), 2);
        assert_eq!(targets[1].anchors[1].kind, AnchorKind::Explicit);
        assert_eq!(targets[1].anchors[1].level, 3);
    }

    #[test]
    fn store_link_targets_handles_sibling_other_root_other_drive_unc_and_untitled() {
        let from = PathBuf::from(if cfg!(windows) { r"C:\Lib1\sub\hub.md" } else { "/lib1/sub/hub.md" });
        let same_dir = PathBuf::from(if cfg!(windows) { r"C:\Lib1\sub\same.md" } else { "/lib1/sub/same.md" });
        let sib_dir = PathBuf::from(if cfg!(windows) { r"C:\Lib1\other\sib.md" } else { "/lib1/other/sib.md" });
        let other_root = PathBuf::from(if cfg!(windows) { r"C:\Lib2\r2.md" } else { "/lib2/r2.md" });
        let mut store = Store::default();
        for p in [&from, &same_dir, &sib_dir, &other_root] {
            let n = Note::new(&p.to_string_lossy(), 0.0, "# H1\n".into());
            store.notes.insert(n.key.clone(), std::sync::Arc::new(n));
        }
        let cross_drive = PathBuf::from(r"E:\Drive2\other.md");
        let unc = PathBuf::from(r"\\server\share\net.md");
        for p in [&cross_drive, &unc] {
            let n = Note::new(&p.to_string_lossy(), 0.0, "# H1\n".into());
            store.notes.insert(n.key.clone(), std::sync::Arc::new(n));
        }

        let targets = store_link_targets(&store, &from);
        let find = |name: &str| {
            targets
                .iter()
                .find(|t| t.name.rsplit(['/', '\\']).next() == Some(name))
                .unwrap()
        };
        assert_eq!(find("hub.md").rel, "");
        assert!(!find("hub.md").unavailable);
        assert_eq!(find("same.md").rel, "same.md");
        assert_eq!(find("sib.md").rel, "../other/sib.md");
        assert_eq!(
            find("r2.md").rel,
            if cfg!(windows) { "../../Lib2/r2.md" } else { "../../lib2/r2.md" }
        );
        assert_eq!(find("other.md").rel, "file:///E:/Drive2/other.md");
        assert!(!find("other.md").unavailable);
        assert!(find("net.md").unavailable);
        assert_eq!(find("net.md").rel, "");
        assert!(find("net.md").anchors.is_empty());

        assert!(store_link_targets(&store, std::path::Path::new("")).is_empty());
    }

    use super::super::LinkStatus;
    #[test]
    fn snippet_hit_lands_on_the_linking_words() {
        let (flat, hit) = snippet_parts(
            "Also see the **anchored** <mark class=\"backlink-hit\">ERM definition</mark> with $R_n(h)$ here.",
        );
        let hit = hit.expect("a hit");
        assert_eq!(&flat.text[hit], "ERM definition");
        let (flat, hit) = snippet_parts("- [x] First check <mark class=\"backlink-hit\">Hub</mark>");
        assert_eq!(&flat.text[hit.unwrap()], "Hub");
        assert!(flat.text.starts_with("First check"));
        let (_, hit) = snippet_parts("no hit at all");
        assert!(hit.is_none());
        // An HTML line reads as its rendered text, not its tags.
        let (flat, hit) =
            snippet_parts("<p>See <b>it</b> in <mark class=\"backlink-hit\">[Area](area.md)</mark> now</p>");
        assert_eq!(flat.text, "See it in [Area](area.md) now");
        assert_eq!(&flat.text[hit.unwrap()], "[Area](area.md)");
        // A fold without summary inside `HtmlBlock::Blocks` uses the shared fallback name.
        let (flat, hit) = snippet_parts("<div><ul><li>x</li></ul><details><p>Body</p></details></div>");
        assert_eq!(flat.text, "Details");
        assert!(hit.is_none());
    }

    #[test]
    fn show_more_adds_a_step_and_stops_at_the_end() {
        assert_eq!(show_more(SHOW_STEP, 600), 100);
        assert_eq!(show_more(550, 600), 600);
        assert_eq!(show_more(600, 600), 600);
        assert_eq!(show_more(SHOW_STEP, 30), 30);
        assert_eq!(hidden_count(SHOW_STEP, 600), 550);
        assert_eq!(hidden_count(SHOW_STEP, 30), 0);
        assert_eq!(hidden_count(600, 600), 0);
    }

    #[test]
    fn capped_groups_keep_order_and_drop_what_is_not_shown() {
        let groups: Vec<(String, Vec<u32>)> = vec![
            ("whole".into(), (0..30).collect()),
            ("empty".into(), vec![]),
            ("alpha".into(), (30..60).collect()),
            ("beta".into(), (60..90).collect()),
        ];
        let got = capped_groups(&groups, 50);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].0, got[0].1, got[0].2.len()), (0, "whole", 30));
        assert_eq!((got[1].0, got[1].1, got[1].2.len()), (2, "alpha", 20));
        assert_eq!(got[1].2.first(), Some(&30));
        assert_eq!(got[1].2.last(), Some(&49));
        let flat: Vec<u32> = capped_groups(&groups, 1000).iter().flat_map(|g| g.2.iter().copied()).collect();
        assert_eq!(flat, (0..90).collect::<Vec<_>>());
        assert!(capped_groups(&groups, 0).is_empty());
        // Exactly at a group's end: the next group is not started.
        assert_eq!(capped_groups(&groups, 30).len(), 1);
    }

    #[test]
    fn upsert_written_rejects_txt_and_skipped_paths() {
        let tmp = std::env::temp_dir().join(format!("marklore-upsert-admit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".hidden")).unwrap();
        let memo = tmp.join("Memo.txt");
        let hidden = tmp.join(".hidden/note.md");
        let kept = tmp.join("Note.md");
        fs::write(&memo, "secret txt").unwrap();
        fs::write(&hidden, "secret hidden").unwrap();
        fs::write(&kept, "kept md").unwrap();

        let mut core = IndexCore::new();
        let roots = std::slice::from_ref(&tmp);
        assert_eq!(core.upsert_written(roots, &[], &memo, "secret txt", None), UpsertOutcome::Ignored);
        assert_eq!(core.upsert_written(roots, &[], &hidden, "secret hidden", None), UpsertOutcome::Ignored);
        assert_eq!(core.upsert_written(roots, &[], &kept, "kept md", None), UpsertOutcome::Updated);

        let st = store_read(&core.store);
        assert_eq!(st.notes.len(), 1);
        assert!(st.get(&memo.to_string_lossy()).is_none());
        assert!(st.get(&hidden.to_string_lossy()).is_none());
        assert_eq!(st.get(&kept.to_string_lossy()).unwrap().content_hash, marklore_index::store::text_hash("kept md"));
        drop(st);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn upsert_written_skips_stale_save_when_disk_changed() {
        let tmp = std::env::temp_dir().join(format!("marklore-upsert-stale-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let note = tmp.join("note.md");
        fs::write(&note, "old\n").unwrap();
        let old_id = marklore_core::treeops::file_identity(&note).unwrap();

        // Sync client replaces the file with different-length content before callback runs.
        fs::write(&note, "newer longer content\n").unwrap();

        let mut core = IndexCore::new();
        let roots = std::slice::from_ref(&tmp);
        assert_eq!(
            core.upsert_written(roots, &[], &note, "old\n", Some(&old_id)),
            UpsertOutcome::Stale
        );
        assert_eq!(
            core.upsert_written(roots, &[], &note, "old\n", None),
            UpsertOutcome::Stale
        );
        assert!(store_read(&core.store).notes.is_empty());

        let loaded = marklore_index::store::read_note_with(&note.to_string_lossy(), false, None, true);
        assert!(matches!(
            loaded,
            Loaded::Put(_, ref n)
                if n.load_text_and_lower().is_some_and(|(t, _)| t == "newer longer content\n")
        ));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_results_do_not_overwrite_newer_save() {
        let tmp = std::env::temp_dir().join(format!("marklore-write-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let note_a = tmp.join("a.md");
        let note_b = tmp.join("b.md");
        fs::write(&note_a, "v1\n").unwrap();

        let mut core = IndexCore::new();
        let roots = std::slice::from_ref(&tmp);
        // Seed initial version and start a background scan job.
        assert_eq!(core.upsert_written(roots, &[], &note_a, "v1\n", None), UpsertOutcome::Updated);
        core.finish_job();
        let job_seq = core.start_job_seq();

        // User saves v2 on note_a and creates note_b while the scan job is running.
        fs::write(&note_a, "v2 newer\n").unwrap();
        fs::write(&note_b, "created\n").unwrap();
        assert_eq!(core.upsert_written(roots, &[], &note_a, "v2 newer\n", None), UpsertOutcome::Updated);
        assert_eq!(core.upsert_written(roots, &[], &note_b, "created\n", None), UpsertOutcome::Updated);

        // Stale scan batch tries to Put v1 for note_a and Remove note_b.
        let key_a = index_path_key(&note_a.to_string_lossy());
        let key_b = index_path_key(&note_b.to_string_lossy());
        let stale_a = Arc::new(Note::new(&note_a.to_string_lossy(), 0.0, "v1\n".to_string()));
        let mut diff_notes = Vec::new();
        let mut diff_folders = Vec::new();
        core.apply_diff_batch(
            job_seq,
            vec![Loaded::Put(key_a.clone(), stale_a.clone()), Loaded::Remove(key_b.clone())],
            &mut diff_notes,
            &mut diff_folders,
        );
        core.apply_diff_removed(job_seq, vec![key_b.clone()], &mut diff_notes, &mut diff_folders);
        assert!(diff_notes.is_empty());

        // Stale full scan batch & retain also must not overwrite v2 or drop created note_b.
        assert!(!core.apply_full_batch(job_seq, vec![Loaded::Put(key_a, stale_a)]));
        core.apply_full_done(job_seq, &[]);

        let st = store_read(&core.store);
        assert_eq!(st.get(&note_a.to_string_lossy()).unwrap().content_hash, marklore_index::store::text_hash("v2 newer\n"));
        assert_eq!(st.get(&note_b.to_string_lossy()).unwrap().content_hash, marklore_index::store::text_hash("created\n"));
        drop(st);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn diff_load_forces_reread_for_named_path_with_same_mtime_and_size() {
        let tmp = std::env::temp_dir().join(format!("marklore-same-meta-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let note = tmp.join("note.md");
        fs::write(&note, "aaaa\n").unwrap();
        let orig_mtime = fs::metadata(&note).unwrap().modified().unwrap();
        let mtime_ms = system_time_ms(Some(orig_mtime));

        let mut tracked = HashMap::new();
        tracked.insert(index_path_key(&note.to_string_lossy()), (mtime_ms, 5u64));

        // Overwrite with same length and restore original mtime.
        let file = fs::OpenOptions::new().write(true).truncate(true).open(&note).unwrap();
        use std::io::Write;
        (&file).write_all(b"bbbb\n").unwrap();
        file.set_modified(orig_mtime).unwrap();
        drop(file);

        // Broad rescan keeps the cached shortcut when (mtime, size) match.
        let (broad_loaded, _) = load_diff_job(std::slice::from_ref(&tmp), &[], &tracked, None);
        assert!(broad_loaded.is_empty());

        // Named watcher path forces a reread and picks up "bbbb\n".
        let (named_loaded, _) =
            load_diff_job(std::slice::from_ref(&tmp), &[], &tracked, Some(std::slice::from_ref(&note)));
        assert_eq!(named_loaded.len(), 1);
        assert!(matches!(
            &named_loaded[0],
            Loaded::Put(_, n) if n.load_text_and_lower().is_some_and(|(t, _)| t == "bbbb\n")
        ));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remove_subtree_drops_dotted_folder_from_store_and_search_without_prefix_collision() {
        let tmp = std::env::temp_dir().join(format!("marklore-dotted-trash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("v1.2")).unwrap();
        fs::create_dir_all(tmp.join("v1.20")).unwrap();
        let trashed_dir = tmp.join("v1.2");
        let drop_note = trashed_dir.join("doc.md");
        let keep_note = tmp.join("v1.20/keep.md");
        fs::write(&drop_note, "needle inside dotted\n").unwrap();
        fs::write(&keep_note, "needle sibling folder\n").unwrap();

        let mut core = IndexCore::new();
        let roots = std::slice::from_ref(&tmp);
        assert_eq!(core.upsert_written(roots, &[], &drop_note, "needle inside dotted\n", None), UpsertOutcome::Updated);
        assert_eq!(core.upsert_written(roots, &[], &keep_note, "needle sibling folder\n", None), UpsertOutcome::Updated);
        assert!(core.has_indexed_descendant(&trashed_dir));

        let removed = core.remove_subtree(&trashed_dir);
        assert_eq!(removed.len(), 1);
        assert!(!core.has_indexed_descendant(&trashed_dir));

        let st = store_read(&core.store);
        let found = marklore_index::query::search_notes(&st, "needle", 10, 4, |a, b| a.cmp(b));
        assert_eq!(found.total, 1);
        assert_eq!(found.results[0].name, "keep.md");
        drop(st);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn store_repair_options_with_renames_prioritizes_renamed_and_finds_images() {
        let tmp = std::env::temp_dir().join(format!("marklore-store-repair-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sub")).unwrap();
        fs::create_dir_all(tmp.join("assets")).unwrap();
        let hub = tmp.join("hub.md");
        let moved = tmp.join("sub/moved.md");
        let renamed = tmp.join("sub/fresh.md");
        let img = tmp.join("assets/pic.png");
        fs::write(&hub, "# Hub\n").unwrap();
        fs::write(&moved, "# Same Name\n").unwrap();
        fs::write(&renamed, "# Renamed\n").unwrap();
        fs::write(&img, b"png").unwrap();

        let mut store = Store::default();
        store.apply(
            [&hub, &moved, &renamed]
                .into_iter()
                .map(|f| read_note(&f.to_string_lossy(), true, None))
                .collect(),
        );
        let mut renames = SessionRenames::default();
        let moved_from = tmp.join("moved.md");
        renames.record(&[(moved_from.clone(), renamed.clone())], &CaseTwins::read([moved_from]));

        let opts = store_repair_options_with_renames(
            &store,
            std::slice::from_ref(&tmp),
            &[],
            Some(&renames),
            &hub,
            "moved.md",
        )
        .unwrap();
        assert_eq!(opts.candidates.len(), 2);
        assert_eq!(opts.candidates[0].reason, CandidateReason::Renamed);
        assert_eq!(opts.candidates[0].rel, "sub/fresh.md");
        assert_eq!(opts.candidates[1].reason, CandidateReason::SameName);
        assert_eq!(opts.candidates[1].rel, "sub/moved.md");

        let img_opts = store_repair_options_with_renames(
            &store,
            std::slice::from_ref(&tmp),
            &[],
            Some(&renames),
            &hub,
            "pic.png",
        )
        .unwrap();
        assert_eq!(img_opts.candidates.len(), 1);
        assert_eq!(img_opts.candidates[0].rel, "assets/pic.png");
        assert!(!img_opts.creatable);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn store_repair_options_respects_excluded() {
        let tmp = std::env::temp_dir().join(format!("marklore-store-repair-excl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("keep")).unwrap();
        fs::create_dir_all(tmp.join("skip/sub")).unwrap();
        let hub = tmp.join("hub.md");
        let keep_img = tmp.join("keep/pic.png");
        let skip_img = tmp.join("skip/sub/pic.png");
        let skip_md = tmp.join("skip/renamed.md");
        fs::write(&hub, "# Hub\n").unwrap();
        fs::write(&keep_img, b"png").unwrap();
        fs::write(&skip_img, b"png").unwrap();
        fs::write(&skip_md, "# Renamed\n").unwrap();

        let store = Store::default();
        let excluded = vec![tmp.join("skip").to_string_lossy().into_owned()];
        let mut renames = SessionRenames::default();
        renames.record(&[(tmp.join("old.md"), skip_md)], &CaseTwins::read([tmp.join("old.md")]));

        let img_opts = store_repair_options_with_renames(
            &store,
            std::slice::from_ref(&tmp),
            &excluded,
            Some(&renames),
            &hub,
            "missing/pic.png",
        )
        .unwrap();
        assert_eq!(img_opts.candidates.len(), 1);
        assert_eq!(img_opts.candidates[0].rel, "keep/pic.png");

        let md_opts = store_repair_options_with_renames(
            &store,
            std::slice::from_ref(&tmp),
            &excluded,
            Some(&renames),
            &hub,
            "old.md",
        )
        .unwrap();
        assert!(md_opts.candidates.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn citing_link_text_and_backlink_selection_helpers() {
        assert_eq!(
            extract_citing_link_text("See <mark class=\"backlink-hit\">Hub Note</mark> here"),
            Some("Hub Note".to_string())
        );
        assert_eq!(
            extract_citing_link_text(
                "<p>See <b>it</b> in <mark class=\"backlink-hit\">[Area](area.md)</mark> now</p>"
            ),
            Some("[Area](area.md)".to_string())
        );
        assert_eq!(extract_citing_link_text("no mark at all"), None);
        assert_eq!(extract_citing_link_text("<mark class=\"backlink-hit\">   </mark>"), None);

        assert_eq!(next_backlink_selection(None, true, 0), None);
        assert_eq!(next_backlink_selection(None, true, 5), Some(0));
        assert_eq!(next_backlink_selection(None, false, 5), Some(4));
        assert_eq!(next_backlink_selection(Some(0), false, 5), Some(0));
        assert_eq!(next_backlink_selection(Some(4), true, 5), Some(4));
        assert_eq!(next_backlink_selection(Some(1), true, 5), Some(2));

        assert_eq!(ensure_backlink_shown(SHOW_STEP, 10, 120), SHOW_STEP);
        assert_eq!(ensure_backlink_shown(SHOW_STEP, 50, 120), SHOW_STEP * 2);
        assert_eq!(ensure_backlink_shown(SHOW_STEP, 119, 120), 120);
    }

    #[test]
    fn upsert_written_ignores_diff_and_patch_files_in_library() {
        let tmp = std::env::temp_dir().join(format!("marklore-upsert-diff-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let diff_file = tmp.join("change.diff");
        let patch_file = tmp.join("fix.PATCH");
        let note_file = tmp.join("note.md");
        fs::write(&diff_file, "--- a/x\n+++ b/x\n").unwrap();
        fs::write(&patch_file, "--- a/y\n+++ b/y\n").unwrap();
        fs::write(&note_file, "# Kept\n").unwrap();

        let mut core = IndexCore::new();
        let roots = std::slice::from_ref(&tmp);
        assert_eq!(core.upsert_written(roots, &[], &diff_file, "--- a/x\n+++ b/x\n", None), UpsertOutcome::Ignored);
        assert_eq!(core.upsert_written(roots, &[], &patch_file, "--- a/y\n+++ b/y\n", None), UpsertOutcome::Ignored);
        assert_eq!(core.upsert_written(roots, &[], &note_file, "# Kept\n", None), UpsertOutcome::Updated);

        let st = store_read(&core.store);
        assert_eq!(st.notes.len(), 1);
        assert!(st.get(&diff_file.to_string_lossy()).is_none());
        assert!(st.get(&patch_file.to_string_lossy()).is_none());
        drop(st);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn backlinks_close_timer_does_not_arm_when_pinned_or_explicit_peek_is_open() {
        assert!(should_arm_backlinks_close_timer(false, false, false));
        assert!(!should_arm_backlinks_close_timer(true, false, false));
        assert!(!should_arm_backlinks_close_timer(false, true, false));
        assert!(!should_arm_backlinks_close_timer(true, true, false));
        assert!(!should_arm_backlinks_close_timer(false, false, true));
    }

    #[test]
    fn badge_slot_uses_right_margin_when_wide_and_pre_reserves_only_badgeable_blocks_when_narrow() {
        let src = concat!(
            "# Title\n\n",
            "Ordinary paragraph without anchors.\n\n",
            "<a id=\"thm-1\"></a>\n\n",
            "Anchored paragraph following an explicit anchor.\n\n",
            "Inline <a id=\"in-2\"></a> anchored paragraph.\n\n",
            "## Section Heading\n\n",
            "Trailing ordinary paragraph.\n"
        );
        let doc = marklore_core::Document::open(src);
        let find_ix = |needle: &str| {
            doc.blocks
                .iter()
                .position(|e| {
                    let s = marklore_core::ctxanchor::block_display_label(&e.block);
                    s.contains(needle)
                })
                .expect(needle)
        };
        let title_ix = find_ix("Title");
        let plain_ix = find_ix("Ordinary paragraph");
        let anchored_ix = find_ix("Anchored paragraph");
        let inline_ix = find_ix("Inline");
        let heading_ix = find_ix("Section Heading");
        let trailing_ix = find_ix("Trailing ordinary");

        assert!(block_can_have_backlink_badge(&doc, title_ix));
        assert!(!block_can_have_backlink_badge(&doc, plain_ix));
        assert!(block_can_have_backlink_badge(&doc, anchored_ix));
        assert!(block_can_have_backlink_badge(&doc, inline_ix));
        assert!(block_can_have_backlink_badge(&doc, heading_ix));
        assert!(!block_can_have_backlink_badge(&doc, trailing_ix));

        // 1280x800 with both 224px sidebars open: list_w=832, col=680 -> right_gutter=76 >= 64
        assert_eq!(
            badge_slot(832.0, 680.0, &doc, anchored_ix),
            BadgeSlot::RightMargin { gap: crate::shell_style::space::S2 }
        );
        // 720x700 narrow window: list_w=720, eff_col=672 -> right_gutter=24 < 64
        assert_eq!(
            badge_slot(720.0, 672.0, &doc, title_ix),
            BadgeSlot::ReservedRight { width: crate::shell_style::layout::BACKLINK_BADGE_SLOT_W }
        );
        assert_eq!(
            badge_slot(720.0, 672.0, &doc, anchored_ix),
            BadgeSlot::ReservedRight { width: crate::shell_style::layout::BACKLINK_BADGE_SLOT_W }
        );
        assert_eq!(badge_slot(720.0, 672.0, &doc, plain_ix), BadgeSlot::None);
        assert_eq!(badge_slot(720.0, 672.0, &doc, trailing_ix), BadgeSlot::None);
    }

    #[test]
    fn badge_first_line_top_centres_badge_on_heading_and_body_first_line() {
        let f = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: f.clone(),
            mono: f,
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
        let para = marklore_core::Block::Paragraph(Vec::new());
        let h1 = marklore_core::Block::Heading { level: 1, content: Vec::new() };
        let para_top = badge_first_line_top(&para, &style);
        let h1_top = badge_first_line_top(&h1, &style);
        assert!((para_top - 3.6).abs() < 0.05, "para_top={para_top}");
        assert!(h1_top > para_top, "h1_top={h1_top} should be deeper than para_top={para_top}");
    }

    #[test]
    fn characterize_backlinks_card_placement_timings_and_stepping() {
        use gpui::{Bounds, point, px, size};
        use std::time::Duration;

        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1000.0), px(800.0));

        assert_eq!(super::super::CARD_OPEN_DELAY, Duration::from_millis(250));
        assert_eq!(super::super::CARD_CLOSE_GRACE, Duration::from_millis(240));

        // Room below: right-aligned to anchor.right() - 420, 4 px below anchor.bottom().
        assert_eq!(
            super::super::place_backlinks_card(b(700.0, 120.0, 48.0, 20.0), 3, vp),
            (point(px(328.0), px(144.0)), 420.0, 800.0 * 0.6)
        );

        // No room below (644 + 216 = 860 >= 792): flips 4 px above anchor.top() - est_h (216).
        assert_eq!(
            super::super::place_backlinks_card(b(700.0, 620.0, 48.0, 20.0), 3, vp),
            (point(px(328.0), px(400.0)), 420.0, 800.0 * 0.6)
        );

        // Tight 1000x400 window where neither Below (204 + 240 >= 392) nor Above (180 - 244 < 8) fits: clamps top at 8 px.
        assert_eq!(
            super::super::place_backlinks_card(b(700.0, 180.0, 48.0, 20.0), 5, size(px(1000.0), px(400.0))),
            (point(px(328.0), px(8.0)), 420.0, 400.0 * 0.6)
        );

        // Near left edge (88 - 420 = -332 < 8) and near right edge (1018 - 420 = 598 > 572): clamped within 8 px inset.
        assert_eq!(
            super::super::place_backlinks_card(b(40.0, 120.0, 48.0, 20.0), 2, vp).0,
            point(px(8.0), px(144.0))
        );
        assert_eq!(
            super::super::place_backlinks_card(b(970.0, 120.0, 48.0, 20.0), 2, vp).0,
            point(px(572.0), px(144.0))
        );

        // Narrow 300x500 viewport shrinks card_w to 276 px (vw - 24 clamped to 240..=420).
        assert_eq!(
            super::super::place_backlinks_card(b(280.0, 100.0, 20.0, 20.0), 1, size(px(300.0), px(500.0))),
            (point(px(16.0), px(124.0)), 276.0, 500.0 * 0.6)
        );

        // Clamped row stepping: None enters at 0 on Down and last on Up; ends clamp without wrapping.
        assert_eq!(next_backlink_selection(None, true, 0), None);
        assert_eq!(next_backlink_selection(None, false, 0), None);
        assert_eq!(next_backlink_selection(None, true, 3), Some(0));
        assert_eq!(next_backlink_selection(None, false, 3), Some(2));
        assert_eq!(next_backlink_selection(Some(0), false, 3), Some(0));
        assert_eq!(next_backlink_selection(Some(0), true, 3), Some(1));
        assert_eq!(next_backlink_selection(Some(2), true, 3), Some(2));
    }

    #[test]
    fn cross_note_dead_link_check_uses_shared_heading_rules() {
        let dir = std::env::temp_dir().join(format!("marklore-cross-note-anchors-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target_md = concat!(
            "## See [Foo](bar.md)\n\n",
            "## P ![Q](x.png)\n\n",
            "## [S](x) ![Logo]\n\n",
            "## हनद\n\n",
            "## हिन्दी\n\n",
            "## ΚΟΣΜΟΣ\n\n",
            "## ΚΟΣΜΟ**Σ**\n\n",
            "[Logo]: logo.png\n",
        );
        let from_path = dir.join("from.md");
        let target_path = dir.join("target.md");
        fs::write(&from_path, "# From\n").unwrap();
        fs::write(&target_path, target_md).unwrap();

        let mut store = Store::default();
        let loaded = read_note(&target_path.to_string_lossy(), true, None);
        store.apply(vec![loaded]);

        let empty = Store::default();
        for st in [&store, &empty] {
            for ok_frag in ["see-foobarmd", "p-q", "s-logo", "हिनदी"] {
                let href = format!("target.md#{ok_frag}");
                assert_eq!(
                    store_link_status(st, &from_path, &href),
                    LinkStatus::Ok,
                    "expected Ok for {href}"
                );
            }
            for bad_frag in ["κοσμοσ", "missing", "fn-missing", "fn2"] {
                let href = format!("target.md#{bad_frag}");
                assert_eq!(
                    store_link_status(st, &from_path, &href),
                    LinkStatus::MissingAnchor,
                    "expected MissingAnchor for {href}"
                );
            }
        }
        // Existing footnote anchors resolve while missing ones are reported missing.
        let fn_path = dir.join("fn.md");
        fs::write(&fn_path, "# Fn\n\nBody^[one].\n").unwrap();
        let mut fn_store = Store::default();
        fn_store.apply(vec![read_note(&fn_path.to_string_lossy(), true, None)]);
        for st in [&fn_store, &empty] {
            for ok_frag in ["fn1", "fnref1"] {
                let href = format!("fn.md#{ok_frag}");
                assert_eq!(store_link_status(st, &from_path, &href), LinkStatus::Ok, "expected Ok for {href}");
            }
            for bad_frag in ["fn2", "fn-missing", "fnref2"] {
                let href = format!("fn.md#{bad_frag}");
                assert_eq!(
                    store_link_status(st, &from_path, &href),
                    LinkStatus::MissingAnchor,
                    "expected MissingAnchor for {href}"
                );
            }
        }
        // Completion offers canonical new anchors only.
        let targets = store_link_targets(&store, &from_path);
        let target_note = targets.iter().find(|t| t.name == "target.md").unwrap();
        let picker_ids: Vec<&str> = target_note.anchors.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(picker_ids, vec!["see-foo", "p", "s", "हनद", "हनद-1", "κοσμος", "κοσμος-1"]);
        let _ = fs::remove_dir_all(dir);
    }
}

/// Render does no disk I/O: the backlinks sync render calls checks links to
/// other files on the background executor, with the same result as before.
#[cfg(test)]
#[cfg(feature = "shot")]
mod render_io {
    use marklore_core::backlinks::LinkStatus;
    use std::path::PathBuf;

    fn broken(e: &crate::editor::Editor) -> Vec<(String, LinkStatus)> {
        let mut v: Vec<_> = e.backlinks.broken_links.iter().map(|(h, s)| (h.clone(), *s)).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    #[test]
    fn links_to_other_files_are_checked_off_the_render_path() {
        let dir = std::env::temp_dir().join(format!("marklore-link-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("there.md"), "# There\n\n## Part\n").unwrap();
        let text = "# Note\n\n[a](there.md) [b](there.md#part) [c](there.md#gone) [d](missing.md) [e](#note) [f](#nowhere)\n";
        let cx = gpui::TestAppContext::single();
        let ed = cx.update(|cx| crate::editor::state_tests::test_editor(dir.join("note.md"), text, cx));
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                e.sync_backlinks_if_needed(cx);
                // The render path read no file: only in-note anchors are marked until the check lands.
                assert_eq!(broken(e), vec![("#nowhere".to_string(), LinkStatus::MissingAnchor)]);
            })
        });
        let rev = cx.read(|cx| ed.read(cx).backlinks.broken_rev);
        cx.run_until_parked();
        cx.read(|cx| {
            let e = ed.read(cx);
            assert_eq!(
                broken(e),
                vec![
                    ("#nowhere".to_string(), LinkStatus::MissingAnchor),
                    ("missing.md".to_string(), LinkStatus::MissingFile),
                    ("there.md#gone".to_string(), LinkStatus::MissingAnchor),
                ]
            );
            assert!(e.backlinks.broken_dests.contains("missing.md"));
            assert_eq!(e.backlinks.broken_rev, rev.wrapping_add(1));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marklore-link-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A check that finishes after the note moved, or after an edit, publishes nothing;
    /// the move itself starts a new check against the new folder.
    #[test]
    fn a_stale_check_publishes_nothing_and_a_move_rechecks() {
        let a = temp_dir("stale-a");
        let b = temp_dir("stale-b");
        std::fs::write(a.join("there.md"), "# There\n").unwrap();
        let text = "# Note\n\n[a](there.md) [d](missing.md)\n";
        let cx = gpui::TestAppContext::single();
        let ed = cx.update(|cx| crate::editor::state_tests::test_editor(a.join("note.md"), text, cx));
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                e.sync_backlinks_if_needed(cx);
                e.file = b.join("note.md");
            })
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| broken(ed.read(cx))), vec![]);
        cx.update(|cx| ed.update(cx, |e, cx| e.sync_backlinks_if_needed(cx)));
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| broken(ed.read(cx))),
            vec![("missing.md".to_string(), LinkStatus::MissingFile), ("there.md".to_string(), LinkStatus::MissingFile)]
        );
        // An edit while a check runs: its result is for the old text.
        std::fs::write(b.join("there.md"), "# There\n").unwrap();
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                e.file = a.join("note.md");
                e.sync_backlinks_if_needed(cx);
                e.bump_rev();
            })
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| broken(ed.read(cx))).len(), 2);
        let _ = std::fs::remove_dir_all(a);
        let _ = std::fs::remove_dir_all(b);
    }

    fn missing(hrefs: &[(&str, LinkStatus)]) -> Vec<(String, LinkStatus)> {
        hrefs.iter().map(|(h, s)| (h.to_string(), *s)).collect()
    }

    /// The link texts a layout marks broken.
    fn marked(lay: &crate::textblock::BlockLayout) -> Vec<&str> {
        lay.broken_ranges.iter().map(|r| &lay.flat.text[r.clone()]).collect()
    }

    /// Two tabs show the same paragraph with opposite links missing, and both publish once:
    /// the layouts cached for one tab must not carry its marks into the other. Both are laid
    /// out through the cache every tab shares, with their own keys and then with one key
    /// forced on both, where the cached entry's marks must turn the other tab away.
    #[test]
    fn two_tabs_with_the_same_paragraph_keep_their_own_marks() {
        use crate::textblock::shared_cache;
        let a = temp_dir("tabs-a");
        let b = temp_dir("tabs-b");
        std::fs::write(a.join("y.md"), "# Y\n").unwrap();
        std::fs::write(b.join("x.md"), "# X\n").unwrap();
        let text = "# Note\n\n[x](x.md) [y](y.md)\n";
        let mut cx = gpui::TestAppContext::single();
        let ea = cx.update(|cx| crate::editor::state_tests::test_editor(a.join("note.md"), text, cx));
        let eb = cx.update(|cx| crate::editor::state_tests::test_editor(b.join("note.md"), text, cx));
        cx.update(|cx| {
            ea.update(cx, |e, cx| e.sync_backlinks_if_needed(cx));
            eb.update(cx, |e, cx| e.sync_backlinks_if_needed(cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let (ea, eb) = (ea.read(cx), eb.read(cx));
            assert_eq!(broken(ea), missing(&[("x.md", LinkStatus::MissingFile)]));
            assert_eq!(broken(eb), missing(&[("y.md", LinkStatus::MissingFile)]));
            assert_eq!(ea.backlinks.broken_rev, eb.backlinks.broken_rev);
            let (ma, mb) = (ea.broken_link_dests(), eb.broken_link_dests());
            assert!(!ma.same(&mb), "one tab's marked layout would serve the other");
            assert_ne!(ma.key(), mb.key());
            // The same marks in another tab still share the layout.
            let x: std::rc::Rc<std::collections::HashSet<String>> = std::rc::Rc::new(["x.md".to_string()].into());
            assert!(ma.same(&super::super::BrokenMarks::new(&x, super::super::BrokenMarks::key_of(&x))));
        });
        let vcx = cx.add_empty_window();
        vcx.update(|window, cx| {
            shared_cache::clear();
            let la = shared_cache::layout(&ea, 1, window, cx);
            let lb = shared_cache::layout(&eb, 1, window, cx);
            assert_eq!(marked(&la), vec!["x"]);
            assert_eq!(marked(&lb), vec!["y"]);
            // Laid out again, each tab gets its own layout back from the cache.
            assert!(std::rc::Rc::ptr_eq(&la, &shared_cache::layout(&ea, 1, window, cx)));
            assert!(std::rc::Rc::ptr_eq(&lb, &shared_cache::layout(&eb, 1, window, cx)));
            // One key for both, and the same BrokenMarks hash: the entry left by one
            // tab is refused to the other and evicted from the shared cache.
            ea.update(cx, |e, _| e.backlinks.broken_key = 7);
            eb.update(cx, |e, _| e.backlinks.broken_key = 7);
            assert_eq!(ea.read(cx).broken_link_dests().key(), eb.read(cx).broken_link_dests().key());
            assert!(!ea.read(cx).broken_link_dests().same(&eb.read(cx).broken_link_dests()));
            shared_cache::clear();
            shared_cache::force_key(Some(7));
            let la = shared_cache::layout(&ea, 1, window, cx);
            let lb = shared_cache::layout(&eb, 1, window, cx);
            let la2 = shared_cache::layout(&ea, 1, window, cx);
            shared_cache::force_key(None);
            assert_eq!(marked(&la), vec!["x"]);
            assert_eq!(marked(&lb), vec!["y"], "tab b was served tab a's marked layout");
            assert_eq!(marked(&la2), vec!["x"], "tab a was served tab b's marked layout");
            assert!(!std::rc::Rc::ptr_eq(&la, &lb));
            assert!(!std::rc::Rc::ptr_eq(&la, &la2), "tab b did not evict tab a's layout");
        });
        let _ = std::fs::remove_dir_all(a);
        let _ = std::fs::remove_dir_all(b);
    }

    /// A scan batch changes the store before its scan is done: a check that read the store
    /// before it publishes nothing, and the revision that follows checks again: the scan's
    /// end notifies the library, the editor (in a window) is drawn and its render syncs.
    #[test]
    fn a_check_that_read_the_store_before_a_scan_batch_publishes_nothing() {
        use super::super::{DoneKind, LibraryIndex, ScanEvent, load_diff_job};
        let dir = temp_dir("batch");
        let target = dir.join("target.md");
        let mut cx = gpui::TestAppContext::single();
        let lib = cx.update(|cx| gpui::AppContext::new(cx, |cx| LibraryIndex::new(vec![dir.clone()], Vec::new(), cx)));
        cx.run_until_parked();
        let probes = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = probes.clone();
        let _hook = super::super::status::probe_hook::set(move |_| {
            seen.set(seen.get() + 1);
            None
        });
        let attach = lib.clone();
        let ed = crate::editor::state_tests::test_editor_in_window(dir.join("note.md"), "# Note\n\n[t](target.md#part)\n", &mut cx, |e, cx| {
            e.attach_library_index(attach, cx)
        });
        // Run the check alone: target.md is missing, so it probes the disk for MissingFile.
        while probes.get() == 0 {
            assert!(cx.executor().tick(), "the check never ran");
        }
        // Before its result lands, the scan adds target.md without `#part`.
        std::fs::write(&target, "# Target\n").unwrap();
        let (mut notes, mut folders) = (Vec::new(), Vec::new());
        cx.update(|cx| {
            lib.update(cx, |l, cx| {
                let (gen_id, job_seq) = (l.scan_gen, l.core.start_job_seq());
                let (loaded, _) = load_diff_job(&l.roots, &[], &Default::default(), Some(std::slice::from_ref(&target)));
                let batch = ScanEvent::Batch { scan_gen: gen_id, job_seq, loaded };
                l.apply_scan_events(gen_id, vec![batch], &mut notes, &mut folders, &mut std::time::Instant::now(), cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| broken(ed.read(cx))), vec![], "a result read from the old index was published");
        assert_eq!(probes.get(), 1, "a batch alone checked again");
        // The scan's end: no direct sync, the library's notification redraws the editor,
        // and the retry publishes `MissingAnchor` (not discarded, and no longer `MissingFile`).
        cx.update(|cx| {
            lib.update(cx, |l, cx| {
                let (gen_id, job_seq) = (l.scan_gen, l.core.start_job_seq());
                let kind = DoneKind::Diff { removed: Vec::new(), is_full: false };
                let done = ScanEvent::Done { scan_gen: gen_id, job_seq, kind, ms: 0.0 };
                l.apply_scan_events(gen_id, vec![done], &mut notes, &mut folders, &mut std::time::Instant::now(), cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(probes.get(), 2, "the scan's end did not check the links again");
        assert_eq!(
            cx.read(|cx| broken(ed.read(cx))),
            missing(&[("target.md#part", LinkStatus::MissingAnchor)]),
            "the scan retry did not publish MissingAnchor"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Fixing an in-note heading shows at once, while a file link's check is still pending.
    #[test]
    fn in_note_anchor_marks_do_not_wait_for_the_file_check() {
        let dir = temp_dir("local");
        let cx = gpui::TestAppContext::single();
        let ed = cx.update(|cx| {
            crate::editor::state_tests::test_editor(dir.join("note.md"), "# Note\n\n[a](#later) [f](missing.md)\n", cx)
        });
        cx.update(|cx| ed.update(cx, |e, cx| e.sync_backlinks_if_needed(cx)));
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| broken(ed.read(cx))),
            missing(&[("#later", LinkStatus::MissingAnchor), ("missing.md", LinkStatus::MissingFile)])
        );
        let probes = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = probes.clone();
        let _hook = super::super::status::probe_hook::set(move |_| {
            seen.set(seen.get() + 1);
            None
        });
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                e.apply_document_text("# Note\n\n[a](#later) [f](missing.md)\n\n## Later\n".into(), true, cx);
                e.invalidate_backlinks();
                e.sync_backlinks_if_needed(cx);
            })
        });
        // The file probe has not run: the heading's mark is gone, the file link keeps its last result.
        assert_eq!(probes.get(), 0);
        assert_eq!(cx.read(|cx| broken(ed.read(cx))), missing(&[("missing.md", LinkStatus::MissingFile)]));
        cx.run_until_parked();
        assert_eq!(probes.get(), 1);
        assert_eq!(cx.read(|cx| broken(ed.read(cx))), missing(&[("missing.md", LinkStatus::MissingFile)]));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `<#draft>`, as the link editor stores an in-note anchor, is decided from the note
    /// being edited: with `## Draft` added and not saved, the link is fine at once, and no
    /// file check (which reads the saved note, without the heading) ever looks at it.
    #[test]
    fn an_angle_wrapped_in_note_anchor_follows_the_unsaved_note() {
        use marklore_core::edit::TextPath;
        let dir = temp_dir("angle");
        std::fs::write(dir.join("note.md"), "# Note\n\nd\n").unwrap();
        let probes = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = probes.clone();
        let _hook = super::super::status::probe_hook::set(move |_| {
            seen.set(seen.get() + 1);
            None
        });
        let cx = gpui::TestAppContext::single();
        // The link box sets `<#draft>` over "d", then the links are checked.
        let linked = |text: &str| {
            let ed = cx.update(|cx| crate::editor::state_tests::test_editor(dir.join("note.md"), text, cx));
            cx.update(|cx| {
                ed.update(cx, |e, cx| {
                    assert!(e.doc.mutate_if(|d| d.set_link(&TextPath::top(1), 0, 1, "<#draft>", "")));
                    e.bump_rev();
                    e.invalidate_backlinks();
                    e.sync_backlinks_if_needed(cx);
                })
            });
            ed
        };
        let saved = linked("# Note\n\nd\n");
        assert_eq!(cx.read(|cx| broken(saved.read(cx))), missing(&[("<#draft>", LinkStatus::MissingAnchor)]));
        let unsaved = linked("# Note\n\nd\n\n## Draft\n");
        assert_eq!(cx.read(|cx| broken(unsaved.read(cx))), vec![]);
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| broken(saved.read(cx))), missing(&[("<#draft>", LinkStatus::MissingAnchor)]));
        assert_eq!(cx.read(|cx| broken(unsaved.read(cx))), vec![], "the saved note's anchors decided");
        assert_eq!(probes.get(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An explicit HTML anchor with whitespace around `=` (`<div id = "spot">`)
    /// is recognized by live in-note lookup for both `<#spot>` (as written by the
    /// link editor) and `#spot`.
    #[test]
    fn explicit_html_anchor_with_spaces_around_equals_is_not_marked_missing() {
        use marklore_core::edit::TextPath;
        let dir = temp_dir("spaced-id");
        let text = "# Note\n\na [b](#spot)\n\n<div id = \"spot\">Target</div>\n";
        let cx = gpui::TestAppContext::single();
        let ed = cx.update(|cx| crate::editor::state_tests::test_editor(dir.join("note.md"), text, cx));
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                assert!(e.doc.mutate_if(|d| d.set_link(&TextPath::top(1), 0, 1, "<#spot>", "")));
                e.bump_rev();
                e.invalidate_backlinks();
                e.sync_backlinks_if_needed(cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| broken(ed.read(cx))), vec![]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Backlink sync on a note made of one list with a same-note compatibility
    /// link reuses the document parse's heading spans without reparsing the list.
    #[test]
    fn single_list_backlink_sync_reuses_document_heading_spans() {
        let dir = temp_dir("list-sync");
        std::fs::write(dir.join("x.md"), "# X\n").unwrap();
        let text = "- [jump](#targetxmd)\n\n    ## Other\n\n  ## [Target](x.md)\n";
        let cx = gpui::TestAppContext::single();
        let ed = cx.update(|cx| crate::editor::state_tests::test_editor(dir.join("note.md"), text, cx));
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                let (saved, ranges) = e.doc.save_with_ranges();
                assert!(matches!(
                    e.doc.block_heading_spans(0, &saved[ranges[0].clone()]),
                    std::borrow::Cow::Borrowed(_)
                ));
                e.sync_backlinks_if_needed(cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| broken(ed.read(cx))), vec![]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// However many in-note links are broken or written in an older form, one sync reads the
    /// note's heading lines once, for backlinks and marks together; after an edit the next
    /// sync reads the new text.
    #[test]
    fn a_sync_reads_the_note_once_for_all_its_in_note_links() {
        use crate::links::{AnchorLookup, HEADING_READS};
        use marklore_core::backlinks::BacklinkEntry;
        use marklore_core::edit::{Step, TextPath};
        let text = "# Note\n\n[a](#gone) [b](#lost) [c](#nowhere) [d](#see-foobarmd) [e](#claimxmd) \
                    [f](#targetxmd) [g](#otherymd) [h](#note)\n\n## See [Foo](bar.md)\n\n## [Claim](x.md)\n\n\
                    - item\n\n  ## [Target](x.md)\n\n  ## [Other](y.md)\n";
        let cx = gpui::TestAppContext::single();
        let ed = cx.update(|cx| crate::editor::state_tests::test_editor(PathBuf::new(), text, cx));
        let gone = LinkStatus::MissingAnchor;
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                let before = HEADING_READS.get();
                e.sync_backlinks_if_needed(cx);
                assert_eq!(HEADING_READS.get(), (before.0 + 1, before.1));
                assert_eq!(broken(e), missing(&[("#gone", gone), ("#lost", gone), ("#nowhere", gone)]));

                // Edit the list, so its headings are read again, and the heading `#claimxmd` names.
                let item = TextPath { block: 4, steps: vec![Step::List(0, 0)], cell: None };
                for path in [item, TextPath::top(3)] {
                    let mut flat = e.doc.flat(&path).unwrap();
                    flat.insert(flat.text.len(), " edited");
                    e.doc.mutate(|d| d.set_flat(&path, &flat));
                }
                e.bump_rev();
                e.invalidate_backlinks();
                let before = HEADING_READS.get();
                e.sync_backlinks_if_needed(cx);
                assert_eq!(HEADING_READS.get(), (before.0 + 1, before.1 + 1));
                assert_eq!(
                    broken(e),
                    missing(&[("#claimxmd", gone), ("#gone", gone), ("#lost", gone), ("#nowhere", gone)])
                );

                // Links from other notes share the read as well.
                let incoming: Vec<_> = ["gone", "see-foobarmd", "targetxmd", "gone"]
                    .iter()
                    .map(|fragment| BacklinkEntry {
                        source: PathBuf::from("other.md"),
                        name: "other".into(),
                        fragment: fragment.to_string(),
                        section: String::new(),
                        snippet: String::new(),
                        line: 1,
                        column: 1,
                    })
                    .collect();
                let before = HEADING_READS.get();
                let targets = super::super::resolve_backlink_targets(&AnchorLookup::new(&e.doc), &incoming);
                assert_eq!(HEADING_READS.get(), (before.0 + 1, before.1 + 1));
                let own: Vec<_> = targets.iter().map(|t| (t.block_ix, t.own_count, t.has_missing)).collect();
                assert_eq!(own, vec![(0, 0, true), (2, 1, false), (4, 1, false)]);
            })
        });
    }

    /// Without a heading the links to the whole note are counted at its first text, and a
    /// narrow window keeps the room for the count there.
    #[test]
    fn a_note_without_a_heading_counts_its_links_at_its_first_text() {
        use crate::links::AnchorLookup;
        use marklore_core::backlinks::BacklinkEntry;
        let entry = BacklinkEntry {
            source: PathBuf::from("other.md"),
            name: "other".into(),
            fragment: String::new(),
            section: String::new(),
            snippet: String::new(),
            line: 1,
            column: 1,
        };
        for (text, at) in [
            ("---\ntags: a\n---\n\n<a id=\"x\"></a>\n\nFirst text.\n\nMore.\n", 2),
            ("First text.\n\n## Part\n\nMore.\n\n# Title\n", 3),
            ("First text.\n\n## Part\n\nMore.\n", 1),
        ] {
            let doc = marklore_core::Document::open(text);
            let targets = super::super::resolve_backlink_targets(&AnchorLookup::new(&doc), &[entry.clone()]);
            let found: Vec<_> = targets.iter().map(|t| (t.block_ix, t.is_title, t.count)).collect();
            assert_eq!(found, vec![(at, true, 1)], "{text}");
            let room: Vec<_> = (0..doc.blocks.len())
                .filter(|&ix| super::super::block_can_have_backlink_badge(&doc, ix))
                .collect();
            assert!(room.contains(&at), "{text}");
            assert_eq!(room.contains(&0), at == 0, "{text}");
        }
    }

    /// The disk is read by the background check, not by sync or the UI executor:
    /// a target created after sync returns is probed while polling only background
    /// tasks, and marks publish once the UI executor drains.
    #[test]
    fn a_target_created_after_sync_returns_is_found() {
        let dir = temp_dir("after-sync");
        let cx = gpui::TestAppContext::single();
        let probes = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = probes.clone();
        let _hook = super::super::status::probe_hook::set(move |_| {
            seen.set(seen.get() + 1);
            None
        });
        let ed = cx.update(|cx| {
            crate::editor::state_tests::test_editor(dir.join("note.md"), "# Note\n\n[l](later.md) [m](missing.md)\n", cx)
        });
        cx.update(|cx| ed.update(cx, |e, cx| e.sync_backlinks_if_needed(cx)));
        assert_eq!(probes.get(), 0, "sync read the disk");
        std::fs::write(dir.join("later.md"), "# Later\n").unwrap();
        while cx.dispatcher.tick(true) {}
        assert_eq!(probes.get(), 2, "the file check did not run on the background executor");
        assert_eq!(cx.read(|cx| broken(ed.read(cx))), vec![], "marks published before UI executor drained");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| broken(ed.read(cx))),
            missing(&[("missing.md", LinkStatus::MissingFile)]),
            "missing target mark was not published after UI drain"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Dropping the check's handle while a probe runs stops it before the next link and
    /// publishes nothing; after an edit's pause the replacement check publishes.
    #[test]
    fn a_check_dropped_during_a_probe_stops_and_the_next_one_publishes() {
        let dir = temp_dir("drop");
        let cx = gpui::TestAppContext::single();
        let ed = cx.update(|cx| {
            crate::editor::state_tests::test_editor(dir.join("note.md"), "# Note\n\n[x](x.md) [y](y.md)\n", cx)
        });
        let slot: std::rc::Rc<std::cell::RefCell<Option<super::super::status::CheckHandle>>> = Default::default();
        let probed: std::rc::Rc<std::cell::RefCell<Vec<String>>> = Default::default();
        let (handle, seen) = (slot.clone(), probed.clone());
        let _hook = super::super::status::probe_hook::set(move |p| {
            seen.borrow_mut().push(p.href().to_string());
            drop(handle.borrow_mut().take());
            Some(LinkStatus::MissingFile)
        });
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                e.sync_backlinks_if_needed(cx);
                *slot.borrow_mut() = e.backlinks.status_task.take();
            })
        });
        assert!(slot.borrow().is_some());
        cx.run_until_parked();
        assert_eq!(*probed.borrow(), vec!["x.md"]);
        assert_eq!(cx.read(|cx| broken(ed.read(cx))), vec![]);
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                e.apply_document_text("# Note\n\n[x](x.md) [y](y.md) again\n".into(), true, cx);
                e.sync_backlinks_if_needed(cx);
                assert!(e.backlinks.sync_task.is_some(), "an edit inside a block waits for the pause");
            })
        });
        cx.executor().advance_clock(super::super::SYNC_PAUSE);
        cx.run_until_parked();
        cx.update(|cx| ed.update(cx, |e, cx| e.sync_backlinks_if_needed(cx)));
        cx.run_until_parked();
        assert_eq!(*probed.borrow(), vec!["x.md", "x.md", "y.md"]);
        assert_eq!(
            cx.read(|cx| broken(ed.read(cx))),
            missing(&[("x.md", LinkStatus::MissingFile), ("y.md", LinkStatus::MissingFile)])
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The dialog of the link to `gone.md` in the note `hub.md` of `dir`.
    fn repair_of_gone(dir: &std::path::Path) -> crate::backlinks::RepairDialogState {
        use crate::backlinks::{RepairDialogFocus, RepairDialogState};
        use marklore_core::backlinks::RepairOptions;

        RepairDialogState {
            note_path: dir.join("hub.md"),
            href: "gone.md".into(),
            opts: RepairOptions {
                target: dir.join("gone.md"),
                name: "gone.md".into(),
                rel: "gone.md".into(),
                missing: true,
                candidates: Vec::new(),
                creatable: true,
            },
            selected: None,
            scroll: gpui::ScrollHandle::new(),
            searching: false,
            kb_focus: RepairDialogFocus::initial(true, false),
            bounds: Default::default(),
            row_bounds: Default::default(),
        }
    }

    /// The folder is listed in the background: a note that moved meanwhile has
    /// other links, and none of them changes.
    #[test]
    fn a_repair_of_a_note_that_moved_meanwhile_writes_nothing() {
        use marklore_core::backlinks::RepairAction;

        let dir = temp_dir("repair-moved");
        std::fs::create_dir(dir.join("sub")).unwrap();
        let to = dir.join("there.md");
        std::fs::write(&to, "# There\n").unwrap();
        let cx = gpui::TestAppContext::single();
        let ed = cx.update(|cx| {
            crate::editor::state_tests::test_editor(dir.join("hub.md"), "[x](gone.md)\n", cx)
        });
        for action in [RepairAction::Relocate { to }, RepairAction::Remove] {
            cx.update(|cx| {
                ed.update(cx, |e, cx| {
                    e.file = dir.join("hub.md");
                    e.replace_whole_document_text("[x](gone.md) draft\n", cx);
                    assert!(e.is_dirty());
                    e.status.clear();
                    e.repair_links(repair_of_gone(&dir), action, cx);
                    e.file = dir.join("sub").join("hub.md");
                })
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let e = ed.read(cx);
                assert_eq!(e.doc.save(), "[x](gone.md) draft\n");
                assert_eq!(e.status, marklore_core::i18n::t("无效链接"));
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Repairing a link in a draft lists the target's folder in the
    /// background; what is typed meanwhile stays, and the link still changes.
    #[test]
    fn a_repair_in_a_draft_keeps_what_is_typed_meanwhile() {
        use marklore_core::backlinks::RepairAction;

        let dir = temp_dir("repair-draft");
        let to = dir.join("there.md");
        std::fs::write(&to, "# There\n").unwrap();
        let cx = gpui::TestAppContext::single();
        let ed = cx.update(|cx| {
            crate::editor::state_tests::test_editor(dir.join("hub.md"), "[x](gone.md)\n", cx)
        });
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                e.replace_whole_document_text("[x](gone.md) draft\n", cx);
                assert!(e.is_dirty());
                e.repair_links(repair_of_gone(&dir), RepairAction::Relocate { to }, cx);
                assert_eq!(e.doc.save(), "[x](gone.md) draft\n", "no folder is listed on the interface thread");
                e.replace_whole_document_text("[x](gone.md) draft, longer\n", cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| ed.read(cx).doc.save()), "[x](there.md) draft, longer\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn characterize_backlinks_card_window_keys_and_focus() {
        use crate::backlinks::BacklinkTarget;
        use crate::editor::{Editor, EditorEvent};
        use crate::linkpreview::{NotePeek, NotePeekHost};
        use gpui::{Bounds, Entity, Window, div, point, prelude::*, px, size};
        use marklore_core::backlinks::BacklinkEntry;
        use std::cell::RefCell;
        use std::rc::Rc;

        struct Host(Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }

        let dir = temp_dir("bl-card-keys");
        let hub = dir.join("hub.md");
        let a_path = dir.join("alpha.md");
        let b_path = dir.join("beta.md");
        std::fs::write(&hub, "# Hub\n\nBody.\n").unwrap();
        std::fs::write(&a_path, "# Alpha\n\nSee [Hub](hub.md).\n").unwrap();
        std::fs::write(&b_path, "# Beta\n\nAlso [Hub](hub.md).\n").unwrap();

        let opened = Rc::new(RefCell::new(Vec::<(PathBuf, Option<String>)>::new()));
        let opened_sub = opened.clone();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            super::super::bind_keys(cx);
            crate::linkpreview::bind_keys(cx);
        });

        let peek_cell = Rc::new(RefCell::new(None::<Entity<NotePeek>>));
        let peek_init = peek_cell.clone();
        let (host, vcx) = cx.add_window_view({
            let hub = hub.clone();
            let dir = dir.clone();
            move |_, cx| {
                let ed = crate::editor::state_tests::test_editor(hub, "# Hub\n\nBody.\n", cx);
                let style = ed.read(cx).style.clone();
                let tab = ed.downgrade();
                let tab_path = ed.read(cx).file.clone();
                let peek_host = NotePeekHost {
                    on_open_tab_doc: Rc::new(move |path, need_source, cx| {
                        if !marklore_core::backlinks::same_path(path, &tab_path) {
                            return None;
                        }
                        Some(crate::linkpreview::LivePreviewDoc::of(tab.upgrade()?.read(cx), need_source))
                    }),
                    on_open_note: Rc::new(|_, _, _, _, _| {}),
                    on_open_link: Rc::new(|_, _, _, _, _| {}),
                    on_open_diagram: Rc::new(|_, _, _| {}),
                    on_toast: Rc::new(|_, _| {}),
                    active_note_info: Rc::new(|_| (None, false, false)),
                    on_insert_link: Rc::new(|_, _, _, _| false),
                    on_modal_opened: Rc::new(|_, _, _| {}),
                    on_modal_closed: Rc::new(|_, _| {}),
                    snap_guides: Rc::new(|_, _| Default::default()),
                    settings_path: PathBuf::new(),
                };
                let peek = cx.new(|cx| NotePeek::new(style, peek_host, cx));
                ed.update(cx, |e, _| {
                    e.library_root = Some(dir);
                    e.set_note_peek(peek.clone());
                });
                cx.subscribe(&ed, move |_, _, ev, _| {
                    if let EditorEvent::Open { target: crate::editor::OpenTarget::Note { path, anchor }, .. } = ev {
                        opened_sub.borrow_mut().push((path.clone(), anchor.clone()));
                    }
                })
                .detach();
                cx.observe(&ed, |_, _, cx| cx.notify()).detach();
                *peek_init.borrow_mut() = Some(peek);
                Host(ed)
            }
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();

        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        let peek = peek_cell.borrow().clone().expect("peek entity");
        let entries = vec![
            BacklinkEntry {
                source: a_path.clone(),
                name: "alpha.md".into(),
                fragment: String::new(),
                section: String::new(),
                snippet: "See <mark class=\"backlink-hit\">Hub</mark>.".into(),
                line: 3,
                column: 5,
            },
            BacklinkEntry {
                source: b_path.clone(),
                name: "beta.md".into(),
                fragment: String::new(),
                section: String::new(),
                snippet: "Also <mark class=\"backlink-hit\">Hub</mark>.".into(),
                line: 3,
                column: 6,
            },
        ];
        let anchor_top = Bounds::new(point(px(700.0), px(120.0)), size(px(48.0), px(20.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.sync_backlinks_if_needed(cx);
                e.backlinks.targets = vec![BacklinkTarget {
                    block_ix: 0,
                    is_title: true,
                    has_missing: false,
                    count: 2,
                    own_count: 2,
                    groups: vec![("整篇笔记".into(), entries)],
                }];
                let fh = e.open_backlinks_card(0, true, anchor_top, cx).expect("pinned focus");
                w.focus(&fh, cx);
            });
        });
        vcx.run_until_parked();

        // Direct presentation (no invisible measurement frame): painted immediately on frame 1.
        let painted = vcx.update(|_, cx| ed.read(cx).backlinks.card_bounds()).expect("card painted");
        assert_eq!(painted.origin, point(px(328.0), px(144.0)));
        assert_eq!(painted.size.width, px(420.0));

        // Up/Down step with clamping at both ends.
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).backlinks.card.as_ref().unwrap().selected), Some(0));
        vcx.simulate_keystrokes("up");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).backlinks.card.as_ref().unwrap().selected), Some(0));
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).backlinks.card.as_ref().unwrap().selected), Some(1));
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).backlinks.card.as_ref().unwrap().selected), Some(1));

        // Space peeks the selected backlink entry via NotePeek while keeping the card open and focused.
        vcx.simulate_keystrokes("space");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| peek.read(cx).is_backlink_active()));
        assert!(vcx.update(|w, cx| ed.read(cx).backlinks.card.as_ref().unwrap().focus.is_focused(w)));

        // Enter follows the selected backlink entry and closes the card.
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| ed.read(cx).backlinks.card.is_none()));
        assert_eq!(opened.borrow().as_slice(), &[(b_path, Some("L3C6".to_string()))]);

        // Reopen near bottom edge (flips above) and verify Escape closes and restores editor focus.
        let anchor_low = Bounds::new(point(px(700.0), px(680.0)), size(px(48.0), px(20.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                let fh = e.open_backlinks_card(0, true, anchor_low, cx).expect("pinned focus");
                w.focus(&fh, cx);
            });
        });
        vcx.run_until_parked();
        let flipped = vcx.update(|_, cx| ed.read(cx).backlinks.card_bounds()).expect("flipped painted");
        assert_eq!(flipped.origin, point(px(328.0), px(520.0)));

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| ed.read(cx).backlinks.card.is_none()));
        assert!(vcx.update(|w, cx| ed.read(cx).focus.is_focused(w)));

        // A card entry naming this very tab must not read the tab from
        // inside its own update. The index normally filters self links.
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.backlinks.targets[0].groups[0].1[0].source = hub.clone();
            e.open_backlinks_card(0, true, anchor_top, cx).unwrap();
            e.peek_backlink_entry(0, true, w, cx);
        }));
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| peek.read(cx).is_backlink_active()));
        assert_eq!(vcx.update(|_, cx| peek.read(cx).active_path().map(PathBuf::from)), Some(hub));
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.close_backlinks_card(cx)));

        // A wheel that moves the list closes the preview of the row that was under
        // the pointer; one that goes sideways moves nothing and leaves it open.
        crate::smooth_scroll::forget_glides_for_test();
        let few = vcx.update(|_, cx| ed.update(cx, |e, cx| {
            let target = &mut e.backlinks.targets[0];
            let few = target.groups.clone();
            let mut entry = few[0].1[0].clone();
            entry.source = a_path.clone();
            target.groups[0].1 = vec![entry; 40];
            (target.count, target.own_count) = (40, 40);
            e.open_backlinks_card(0, true, anchor_top, cx).unwrap();
            few
        }));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            ed.update(cx, |e, cx| e.peek_backlink_entry(0, false, w, cx));
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| peek.read(cx).is_backlink_active()), "setup: a row's preview is open");
        // The preview leaves the row it belongs to uncovered.
        let (scroll, over_row) = vcx.update(|_, cx| {
            let open = ed.read(cx).backlinks.card.as_ref().unwrap();
            let row = open.row_bounds.borrow().get(&0).expect("setup: the first row is drawn").center();
            (open.scroll.clone(), row)
        });
        let wheel = |vcx: &mut gpui::VisualTestContext, delta: gpui::Point<f32>| {
            vcx.update(|w, cx| {
                w.dispatch_event(
                    gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                        position: over_row,
                        delta: gpui::ScrollDelta::Lines(delta),
                        ..Default::default()
                    }),
                    cx,
                );
            });
            vcx.run_until_parked();
            scroll.offset().y
        };
        assert_eq!(wheel(vcx, point(-3.0, -1.0)), px(0.0), "sideways moves no list");
        assert!(vcx.update(|_, cx| peek.read(cx).is_backlink_active()), "sideways leaves the preview open");
        assert!(wheel(vcx, point(0.0, -2.0)) < px(0.0), "the list scrolls");
        assert!(!vcx.update(|_, cx| peek.read(cx).is_backlink_active()), "the preview closes with its row gone");
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.close_backlinks_card(cx);
            let target = &mut e.backlinks.targets[0];
            target.groups = few;
            (target.count, target.own_count) = (2, 2);
        }));

        let lib = vcx.update(|_, cx| cx.new(|cx| crate::backlinks::LibraryIndex::new(vec![dir.clone()], vec![], cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.open_backlinks_card(0, true, anchor_top, cx).unwrap();
        }));
        vcx.run_until_parked();
        let waiting = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| ed.read(cx).backlinks.card.as_ref().unwrap().peek.is_waiting())
        };
        let hover_first = |vcx: &mut gpui::VisualTestContext| {
            let pos = vcx.update(|w, cx| {
                w.draw(cx).clear(cx);
                ed.read(cx).backlinks.card.as_ref().unwrap().row_bounds.borrow()[&0].center()
            });
            vcx.simulate_mouse_move(pos, None, gpui::Modifiers { control: true, ..Default::default() });
            assert!(waiting(vcx));
            pos
        };
        let stays_closed = |vcx: &mut gpui::VisualTestContext| {
            vcx.executor().advance_clock(crate::shell_style::motion::LINK_PREVIEW_CTRL * 2);
            vcx.run_until_parked();
            assert!(!waiting(vcx));
            assert!(!vcx.update(|_, cx| peek.read(cx).is_backlink_active()));
        };

        // Two incoming links before and after, but a different first entry.
        hover_first(vcx);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.attach_library_index(lib, cx);
            assert_eq!(e.backlinks.targets[0].own_count, 2);
            assert_eq!(e.backlinks.targets[0].groups[0].1[0].name, "alpha.md");
        }));
        assert!(!waiting(vcx));
        stays_closed(vcx);

        hover_first(vcx);
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.open_dialog(
                crate::dialog::ModalDialog {
                    title: "Test".into(),
                    message: "Modal".into(),
                    buttons: Vec::new(),
                    default_ix: 0,
                    cancel_ix: 0,
                },
                w,
                cx,
            );
        }));
        stays_closed(vcx);
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.close_dialog(w, cx);
            let target = &mut e.backlinks.targets[0];
            let entries = &mut target.groups[0].1;
            let entry = entries[0].clone();
            entries.resize(24, entry);
            target.count = entries.len();
            target.own_count = target.count;
            cx.notify();
        }));
        vcx.run_until_parked();

        // A layout scroll can move the row without a wheel or pointer event.
        let pos = hover_first(vcx);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.backlinks.card.as_ref().unwrap().scroll.scroll_to_item(20);
            cx.notify();
        }));
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| {
            let open = ed.read(cx).backlinks.card.as_ref().unwrap();
            !open.row_bounds.borrow().get(&0).is_some_and(|b| b.contains(&pos))
        }));
        stays_closed(vcx);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.backlinks.card.as_ref().unwrap().scroll.scroll_to_item(0);
            cx.notify();
        }));
        vcx.run_until_parked();

        // A wheel event inside the card cancels even before layout changes.
        let position = hover_first(vcx);
        vcx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Lines(point(0.0, -2.0)),
            modifiers: gpui::Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: Default::default(),
        });
        assert!(!waiting(vcx));
        stays_closed(vcx);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn settings_modal_blocks_backlinks_hover_preview() {
        use gpui::{point, px, size};
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-backlinks-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a_path = dir.join("a.md");
        std::fs::write(&a_path, "# A\n\nBody.\n").unwrap();
        let settings_path = dir.join("settings.cfg");
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::bind_all(cx);
        });
        let style = crate::editor::state_tests::test_style();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(None, Default::default(), style, "test-bl-settings", 18, settings_path, w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.update(|w, cx| {
            w.activate_window();
            shell.update(cx, |s, cx| {
                s.open_paths(vec![a_path], w, cx);
                assert!(!s.is_peek_blocked(cx));
                s.open_settings(None, w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            let center = point(px(640.0), px(400.0));
            assert!(s.is_peek_blocked(cx));
            assert!(!s.allows_page_peek(center, cx));
            assert!(!s.allows_contents_peek(crate::linkpreview::ContentsSurface::Page, center, cx));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
