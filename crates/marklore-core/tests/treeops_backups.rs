//! Backups taken before a rename or move writes over other notes (Electron's
//! `FileStore.backup` / `replace` / `restore`), and the undo that puts them
//! back, also after a restart (Electron's `last-move.json`).
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use marklore_core::backups::{backup_path, sha256_hex};
use marklore_core::treeops::{self, UndoBatch};

fn fresh(name: &str) -> (PathBuf, PathBuf) {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&base);
    let root = base.join("lib");
    fs::create_dir_all(root.join("Sub")).unwrap();
    fs::write(root.join("Target.md"), "# Target\n\nSee [A](A.md).\n").unwrap();
    fs::write(root.join("A.md"), "# A\n\nTo [t](Target.md) and [again](Target.md#target).\n").unwrap();
    fs::write(root.join("B.md"), "# B\r\n\r\nCRLF [t](Target.md).\r\n").unwrap();
    fs::write(root.join("Plain.md"), "No links here.\n").unwrap();
    fs::write(root.join("_目录.md"), "# Lib\n\n- [Target](Target.md)\n- [A](A.md)\n- [Sub](Sub/)\n").unwrap();
    fs::write(root.join("Sub/_目录.md"), "# Sub\n").unwrap();
    let root = root.canonicalize().unwrap();
    (root, base.join("backups"))
}

/// Every file under `root`: relative path → bytes.
fn snapshot(root: &Path) -> HashMap<String, Vec<u8>> {
    let mut out = HashMap::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(dir) = queue.pop() {
        for e in fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                queue.push(p);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    out
}

fn run_rename(
    root: &Path,
    old_name: &str,
    typed: &str,
    update_links: bool,
    drafts: &HashMap<String, String>,
    backups: &Path,
) -> Result<treeops::OpOutcome, String> {
    let roots = [root.to_path_buf()];
    let scope = treeops::LinkScope { roots: &roots, excluded: &[] };
    let plan = treeops::plan_library_rename(root, root, old_name, typed, drafts, scope)?;
    let treeops::CommitRenameOutcome::Committed(out) =
        treeops::execute_library_rename(root, scope, &plan, update_links, drafts, backups, None)
            .map_err(|e| e.to_string())?
    else {
        return Err("links changed".into());
    };
    Ok(out)
}

fn run_move(
    root: &Path,
    src: &Path,
    dest: &Path,
    with_children: bool,
    update_links: bool,
    drafts: &HashMap<String, String>,
    backups: &Path,
) -> Result<treeops::OpOutcome, String> {
    let roots = [root.to_path_buf()];
    let scope = treeops::LinkScope { roots: &roots, excluded: &[] };
    let plan = treeops::plan_library_move(root, src, dest, drafts, scope)?;
    treeops::execute_library_move_with_undo(scope, &plan, with_children, update_links, drafts, backups, None)
        .map_err(|e| e.to_string())
}

fn bak_count(dir: &Path) -> usize {
    fs::read_dir(dir).map(|d| d.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "bak")).count()).unwrap_or(0)
}

#[test]
fn rename_backs_up_each_file_first_and_undo_restores_after_restart() {
    let (root, backups) = fresh("backups-rename");
    let none = HashMap::new();
    let before = snapshot(&root);

    let out = run_rename(&root, "Target.md", "Renamed", true, &none, &backups).unwrap();
    assert!(out.failed.is_empty(), "{:?}", out.failed);
    let batch = out.undo.expect("a batch to undo");
    // The index, the note's own heading and the two notes linking to it.
    let names: Vec<String> = batch.writes.iter().map(|w| w.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
    for n in ["_目录.md", "Renamed.md", "A.md", "B.md"] {
        assert!(names.iter().any(|x| x == n), "{n} not rewritten: {names:?}");
    }
    assert!(!names.iter().any(|x| x == "Plain.md"));

    // Each backup holds the bytes the file had before it was written, under
    // Electron's name, outside the library.
    for (i, w) in batch.writes.iter().enumerate() {
        let kept = fs::read(&w.backup).unwrap();
        assert_eq!(w.backup, backup_path(&backups, &w.path, &kept));
        assert!(w.backup.starts_with(&backups));
        assert_eq!(w.before, sha256_hex(&kept));
        let earlier = batch.writes[..i].iter().rev().find(|x| x.path == w.path);
        match earlier {
            // A file written twice (the renamed note): the second backup is
            // what the first write left.
            Some(first) => assert_eq!(first.after, w.before),
            None => {
                let rel = if w.path.ends_with("Renamed.md") {
                    "Target.md".to_string()
                } else {
                    w.path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/")
                };
                assert_eq!(kept, before[&rel], "backup of {}", w.path.display());
            }
        }
        match batch.writes[i + 1..].iter().find(|x| x.path == w.path) {
            Some(next) => assert_eq!(w.after, next.before),
            None => assert_eq!(w.after, sha256_hex(&fs::read(&w.path).unwrap())),
        }
    }
    assert_eq!(fs::read_to_string(root.join("B.md")).unwrap(), "# B\r\n\r\nCRLF [t](Renamed.md).\r\n");
    // Nothing of the backups lands in the library.
    let after = snapshot(&root);
    assert!(after.keys().all(|k| k.ends_with(".md")), "{:?}", after.keys());

    // Kept on disk and read back, as after a restart.
    let kept = backups.parent().unwrap().join("last-move");
    batch.save(&kept).unwrap();
    let loaded = UndoBatch::load(&kept).expect("batch read back");
    assert_eq!(loaded, batch);
    drop(batch);

    let baks = bak_count(&backups);
    let mut loaded = loaded;
    let (undone, skipped) = treeops::undo_last_move_recoverable(&mut loaded, &none, &backups).unwrap();
    assert!(skipped.is_empty(), "{skipped:?}");
    assert_eq!(undone.moves.len(), 1);
    assert_eq!(snapshot(&root), before);
    // The bytes undo wrote over were backed up too.
    assert!(bak_count(&backups) > baks);
    UndoBatch::forget(&kept).unwrap();
    assert!(UndoBatch::load(&kept).is_none());
    UndoBatch::forget(&kept).unwrap();
}

#[test]
fn backup_folder_unusable_moves_and_writes_nothing() {
    let (root, backups) = fresh("backups-blocked");
    let none = HashMap::new();
    fs::create_dir_all(backups.parent().unwrap()).unwrap();
    fs::write(&backups, "a file where the folder should be").unwrap();
    let before = snapshot(&root);

    let err = run_rename(&root, "Target.md", "Renamed", true, &none, &backups).unwrap_err();
    assert!(err.contains("备份"), "{err}");
    assert!(run_move(&root, &root.join("A.md"), &root.join("Sub"), false, true, &none, &backups).is_err());
    assert!(treeops::create_entry_with_template(&root, &root, "New", false, None, &none, &backups, None).is_err());
    assert_eq!(snapshot(&root), before);
}

#[test]
fn a_file_whose_backup_fails_is_left_as_it_was() {
    let (root, backups) = fresh("backups-one-fails");
    let none = HashMap::new();
    let a = root.join("A.md");
    let a_bytes = fs::read(&a).unwrap();
    // A folder where A's backup would go: that copy cannot be made.
    fs::create_dir_all(backup_path(&backups, &a, &a_bytes)).unwrap();

    let out = run_rename(&root, "Target.md", "Renamed", true, &none, &backups).unwrap();
    assert_eq!(out.failed, ["A.md"]);
    assert_eq!(fs::read(&a).unwrap(), a_bytes);
    assert!(root.join("Renamed.md").exists());
    assert_eq!(fs::read_to_string(root.join("B.md")).unwrap(), "# B\r\n\r\nCRLF [t](Renamed.md).\r\n");
    let batch = out.undo.unwrap();
    assert!(batch.writes.iter().all(|w| w.path != a));

    // The rest is still undone.
    let mut batch = batch;
    let (_, skipped) = treeops::undo_last_move_recoverable(&mut batch, &none, &backups).unwrap();
    assert!(skipped.is_empty(), "{skipped:?}");
    assert!(root.join("Target.md").exists());
    assert_eq!(fs::read_to_string(root.join("B.md")).unwrap(), "# B\r\n\r\nCRLF [t](Target.md).\r\n");
}

#[test]
fn move_undo_keeps_files_changed_since_and_restores_the_rest() {
    let (root, backups) = fresh("backups-move");
    let none = HashMap::new();
    let before = snapshot(&root);

    let out = run_move(&root, &root.join("Target.md"), &root.join("Sub"), false, true, &none, &backups).unwrap();
    assert!(out.failed.is_empty());
    let batch = out.undo.unwrap();
    assert!(batch.writes.len() >= 4, "{:?}", batch.writes);
    for w in &batch.writes {
        assert_eq!(sha256_hex(&fs::read(&w.backup).unwrap()), w.before);
    }
    assert_eq!(fs::read_to_string(root.join("A.md")).unwrap(), "# A\n\nTo [t](Sub/Target.md) and [again](Sub/Target.md#target).\n");

    // Changed after the move: undo leaves it and names it.
    fs::write(root.join("A.md"), "edited since\n").unwrap();
    let mut batch = batch;
    let (_, skipped) = treeops::undo_last_move_recoverable(&mut batch, &none, &backups).unwrap();
    assert_eq!(skipped, ["A.md"]);
    let mut now = snapshot(&root);
    assert_eq!(now.remove("A.md").unwrap(), b"edited since\n");
    let mut want = before.clone();
    want.remove("A.md");
    assert_eq!(now, want);
}

#[test]
fn undo_batch_survives_odd_characters() {
    let batch = UndoBatch {
        kind: treeops::UndoKind::Rename { name: "a\tb\\c.md".into(), to: "line\nbreak.md".into() },
        moves: vec![(PathBuf::from("C:\\lib\\a\tb\\c.md"), PathBuf::from("C:\\lib\\line\nbreak.md"))],
        move_ids: vec![Some(treeops::FileIdentity {
            volume_or_dev: 7,
            file_id: 99,
            size: 12,
            modified: None,
            born: None,
        })],
        writes: vec![treeops::FileRewriteRecord {
            path: PathBuf::from("C:\\lib\\x\r.md"),
            before: sha256_hex(b"1"),
            after: sha256_hex(b"2"),
            backup: PathBuf::from("C:\\data\\backups\\x.bak"),
            after_backup: Some(PathBuf::from("C:\\data\\backups\\x_after.bak")),
            inverse_edits: vec![treeops::TextPatchEdit {
                start: 4,
                end: 8,
                old: "b.md".into(),
                new: "a.md".into(),
            }],
            after_id: None,
        }],
        draft_undos: vec![treeops::DraftUndoRecord {
            path: PathBuf::from("C:\\lib\\_目录.md"),
            before: sha256_hex(b"d1"),
            after: sha256_hex(b"d2"),
            backup: PathBuf::from("C:\\data\\backups\\d.bak"),
            after_backup: Some(PathBuf::from("C:\\data\\backups\\d_after.bak")),
            inverse_edits: vec![treeops::TextPatchEdit {
                start: 10,
                end: 14,
                old: "b.md".into(),
                new: "a.md".into(),
            }],
            saved_id: Some(treeops::FileIdentity {
                volume_or_dev: 9,
                file_id: 123,
                size: 42,
                modified: None,
                born: None,
            }),
            file_id: Some(treeops::FileIdentity {
                volume_or_dev: 9,
                file_id: 124,
                size: 18,
                modified: None,
                born: None,
            }),
        }],
        links: false,
        anchors: vec![treeops::AnchorMove { file: "C:\\lib\\n.md".into(), from: "a".into(), to: "b\\t".into() }],
        earlier: None,
    };
    assert_eq!(UndoBatch::parse(&batch.serialize()), Some(batch));
    assert_eq!(UndoBatch::parse("something else\n"), None);
    assert_eq!(UndoBatch::parse("marklore-last-move 2\nkind\tmove\tx\n"), None);
}
