//! Backups taken before an ordinary save (Electron's `FileStore.save`) and
//! before a link repair (note-repair.mjs `apply`), and the repair's undo.
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use marklore_core::backlinks::{repair_apply_text, RepairAction};
use marklore_core::backups::{backup_path, sha256_hex};
use marklore_core::library::save_note;
use marklore_core::treeops::{self, UndoBatch, UndoKind};

fn fresh(name: &str) -> (PathBuf, PathBuf) {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&base);
    let root = base.join("lib");
    fs::create_dir_all(&root).unwrap();
    (root.canonicalize().unwrap(), base.join("backups"))
}

#[test]
fn a_repair_changes_only_the_link_and_keeps_mixed_line_endings() {
    let (root, backups) = fresh("repair-eol");
    let note = root.join("Hub.md");
    let moved = root.join("sub").join("gone.md");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::write(&moved, "# Gone\n").unwrap();
    let before = "# Hub\r\n\nSee [Gone](gone.md) here.\n\r\nLF line\nCRLF line\r\n[Two\r\nlines](gone.md#a)\rold line\r\nend";
    for (action, want) in [
        (RepairAction::Relocate { to: moved.clone() }, before.replace("](gone.md", "](sub/gone.md")),
        (RepairAction::Remove, before.replace("[Gone](gone.md)", "Gone").replace("[Two\r\nlines](gone.md#a)", "Two\r\nlines")),
    ] {
        fs::write(&note, before).unwrap();
        treeops::rewrite_note_links(&note, &backups, |t| repair_apply_text(t, &note, "gone.md", &action).ok().map(|rw| rw.text))
            .unwrap()
            .expect("rewritten");
        assert_eq!(String::from_utf8(fs::read(&note).unwrap()).unwrap(), want, "{action:?}");
    }
}

#[test]
fn a_repair_removing_line_breaks_keeps_every_other_byte() {
    let (root, backups) = fresh("repair-eol-lines");
    let note = root.join("Hub.md");
    let before = "# Hub\r\n\nSee [Gone](gone.md \"a\r\ntitle\") now.\n\r\nLF line\nCRLF line\r\n![Two\nlines](gone.md)\rold line\r\nend";
    let want = before.replace("[Gone](gone.md \"a\r\ntitle\")", "Gone").replace("![Two\nlines](gone.md)", "");
    fs::write(&note, before).unwrap();
    treeops::rewrite_note_links(&note, &backups, |t| repair_apply_text(t, &note, "gone.md", &RepairAction::Remove).ok().map(|rw| rw.text))
        .unwrap()
        .expect("rewritten");
    assert_eq!(fs::read(&note).unwrap(), want.as_bytes());
}

/// Links that read alike and lines that differ in their end only: each link
/// is rewritten in its own place.
#[test]
fn a_repair_among_links_alike_keeps_the_line_end_of_each() {
    let (root, backups) = fresh("repair-eol-alike");
    let (note, here) = (root.join("Hub.md"), root.join("here.md"));
    fs::write(&here, "# Here\n").unwrap();
    for (action, after) in [
        (RepairAction::Relocate { to: here.clone() }, "[x](here.md)\r\n[x](here.md)\n[x](here.md)\n"),
        (RepairAction::Remove, "x\r\n[x](here.md)\nx\n"),
    ] {
        fs::write(&note, "[x](gone.md)\r\n[x](here.md)\n[x](gone.md)\n").unwrap();
        treeops::rewrite_note_links(&note, &backups, |t| repair_apply_text(t, &note, "gone.md", &action).ok().map(|rw| rw.text))
            .unwrap()
            .expect("rewritten");
        assert_eq!(fs::read_to_string(&note).unwrap(), after, "{action:?}");
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    out.sort();
    out
}

#[test]
fn each_save_backs_up_the_bytes_it_replaces() {
    let (root, backups) = fresh("save-twice");
    let note = root.join("Note.md");
    fs::write(&note, "# Note\r\n\r\nfirst\r\n").unwrap();

    let one = save_note(Some(&root), &note, "# Note\r\n\r\nfirst\r\n", "# Note\r\n\r\nsecond\r\n", &backups)
        .unwrap()
        .expect("written");
    let two = save_note(None, &note, "# Note\r\n\r\nsecond\r\n", "# Note\r\n\r\nthird\r\n", &backups)
        .unwrap()
        .expect("written");
    assert_eq!(fs::read(&note).unwrap(), b"# Note\r\n\r\nthird\r\n");
    assert_eq!(fs::read(&one).unwrap(), b"# Note\r\n\r\nfirst\r\n");
    assert_eq!(fs::read(&two).unwrap(), b"# Note\r\n\r\nsecond\r\n");
    assert_eq!(one, backup_path(&backups, &note, b"# Note\r\n\r\nfirst\r\n"));
    assert_eq!(names(&backups).len(), 2);
    // No temporary file left beside the note.
    assert_eq!(names(&root), ["Note.md"]);

    // Saving what is already there writes and backs up nothing.
    assert_eq!(save_note(Some(&root), &note, "# Note\r\n\r\nthird\r\n", "# Note\r\n\r\nthird\r\n", &backups), Ok(None));
    assert_eq!(names(&backups).len(), 2);
}

#[test]
fn a_failed_backup_stops_the_save() {
    let (root, backups) = fresh("save-no-backup");
    let note = root.join("Note.md");
    fs::write(&note, "old\n").unwrap();
    fs::create_dir_all(backups.parent().unwrap()).unwrap();
    fs::write(&backups, "a file where the folder should be").unwrap();

    let err = save_note(Some(&root), &note, "old\n", "new\n", &backups).unwrap_err();
    assert!(err.contains("无法备份“Note.md”，未保存"), "{err}");
    assert_eq!(fs::read(&note).unwrap(), b"old\n");
    assert_eq!(names(&root), ["Note.md"]);

    // A folder where this version's copy would go: that copy cannot be made.
    let backups = backups.with_file_name("backups2");
    fs::create_dir_all(backup_path(&backups, &note, b"old\n")).unwrap();
    assert!(save_note(None, &note, "old\n", "new\n", &backups).unwrap_err().contains("备份"));
    assert_eq!(fs::read(&note).unwrap(), b"old\n");
}

#[test]
fn a_note_changed_elsewhere_is_neither_saved_nor_backed_up() {
    let (root, backups) = fresh("save-conflict");
    let note = root.join("Note.md");
    fs::write(&note, "changed elsewhere\n").unwrap();
    let err = save_note(Some(&root), &note, "as read\n", "mine\n", &backups).unwrap_err();
    assert!(err.contains("刚被其他程序修改"), "{err}");
    assert_eq!(fs::read(&note).unwrap(), b"changed elsewhere\n");
    assert!(!backups.exists());
}

#[test]
fn a_repair_is_backed_up_and_undone_after_a_restart() {
    let (root, backups) = fresh("repair-undo");
    let note = root.join("Hub.md");
    let before = b"# Hub\r\n\r\nSee [Gone](gone.md) and [Gone again](gone.md#a).\r\n".to_vec();
    fs::write(&note, &before).unwrap();
    fs::write(root.join("Found.md"), "# Found\n").unwrap();

    let write = treeops::rewrite_note(&note, &backups, |t| {
        assert!(!t.contains('\r'));
        Some(t.replace("gone.md", "Found.md"))
    })
    .unwrap()
    .expect("rewritten");
    let after = fs::read(&note).unwrap();
    assert_eq!(after, b"# Hub\r\n\r\nSee [Gone](Found.md) and [Gone again](Found.md#a).\r\n");
    assert_eq!(fs::read(&write.backup).unwrap(), before);
    assert_eq!((write.before.as_str(), write.after.as_str()), (sha256_hex(&before).as_str(), sha256_hex(&after).as_str()));
    // Nothing to change: nothing written.
    assert_eq!(treeops::rewrite_note(&note, &backups, |_| None), Ok(None));

    let batch = UndoBatch::repair(&note, &root.join("gone.md"), write);
    assert_eq!(batch.kind, UndoKind::Repair { name: "Hub.md".into(), to: "gone.md".into() });
    assert_eq!(batch.detail(), "修复了“Hub.md”中指向“gone.md”的链接");
    let kept = backups.with_file_name("last-move");
    batch.save(&kept).unwrap();
    let batch = UndoBatch::load(&kept).expect("kept");

    let mut batch = batch;
    let (outcome, skipped) = treeops::undo_last_move_recoverable(&mut batch, &HashMap::new(), &backups).unwrap();
    assert!(skipped.is_empty(), "{skipped:?}");
    assert_eq!(outcome.rewritten_paths, [note.clone()]);
    assert_eq!(fs::read(&note).unwrap(), before);
}
