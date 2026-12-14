//! A note saved with a new leading heading is renamed after it (Electron's
//! `syncName` in `src/library.js` and `renameEntry` with `previous` in
//! `desktop/files.mjs`): the file name, its index entry and the links to it
//! follow, links to the old heading's anchor move to the new one, and the
//! heading stays as saved.
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use marklore_core::treeops;

fn fresh(name: &str) -> (PathBuf, PathBuf) {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&base);
    let root = base.join("lib");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("Old.md"), "---\ntitle: Old\n---\n# New  name\n\nBody.\n").unwrap();
    fs::write(root.join("A.md"), "# A\n\n[n](Old.md) and [h](Old.md#old).\n").unwrap();
    fs::write(root.join("Taken.md"), "# Taken\n").unwrap();
    fs::write(root.join("_目录.md"), "# Lib\n\n- [Old](Old.md)\n- [A](A.md)\n").unwrap();
    (root.canonicalize().unwrap(), base.join("backups"))
}

#[test]
fn saved_heading_change_follows_electron_sync_name() {
    assert_eq!(treeops::saved_heading_change("# Old\n", "# New\n"), Some(("New".into(), "Old".into())));
    // A note that had no heading: the previous one is "".
    assert_eq!(treeops::saved_heading_change("text\n", "# New\n"), Some(("New".into(), String::new())));
    // The same heading, no heading now, or a heading of nothing: no rename.
    assert_eq!(treeops::saved_heading_change("# Same\n\nA", "# Same\n\nB"), None);
    assert_eq!(treeops::saved_heading_change("# Old\n", "Old\n"), None);
    assert_eq!(treeops::saved_heading_change("# Old\n", "#\n"), None);
    // Front matter first, then the heading.
    assert_eq!(treeops::saved_heading_change("---\na: 1\n---\n# x\n", "---\na: 1\n---\n# y\n"), Some(("y".into(), "x".into())));
}

#[test]
fn a_saved_heading_renames_the_note_and_leaves_its_heading_as_written() {
    let (root, backups) = fresh("saved-rename");
    let note = root.join("Old.md");
    let note_id = treeops::file_identity(&note);
    let scope = treeops::LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
    let (plan, out) = treeops::execute_saved_heading_rename(
        &root,
        &note,
        "New  name",
        "Old",
        note_id.as_ref(),
        scope,
        true,
        &HashMap::new(),
        &backups,
        None,
    )
    .unwrap()
    .expect("a rename");
    assert_eq!(plan.new_name, "New name.md");
    assert!(plan.keep_heading);
    assert!(plan.affected.is_empty(), "a save asks nothing, so nothing is listed");
    assert_eq!(plan.anchors.len(), 1);
    assert_eq!((plan.anchors[0].from.as_str(), plan.anchors[0].to.as_str()), ("old", "new-name"));
    assert!(out.failed.is_empty(), "{:?}", out.failed);
    assert!(!note.exists());
    let renamed = root.join("New name.md");
    // The heading keeps its two spaces; the front-matter title follows the name.
    assert_eq!(fs::read_to_string(&renamed).unwrap(), "---\ntitle: New name\n---\n# New  name\n\nBody.\n");
    assert_eq!(fs::read_to_string(root.join("A.md")).unwrap(), "# A\n\n[n](New%20name.md) and [h](New%20name.md#new-name).\n");
    let index = fs::read_to_string(root.join("_目录.md")).unwrap();
    assert!(index.contains("[New name](New%20name.md)"), "{index}");
    assert!(out.undo.is_some());
}

#[test]
fn a_taken_name_is_numbered_and_an_index_file_keeps_its_name() {
    let (root, _) = fresh("saved-rename-taken");
    let old_note = root.join("Old.md");
    let old_id = treeops::file_identity(&old_note);
    let plan = treeops::plan_saved_rename_checked(&root, &old_note, "Taken", "Old", old_id.as_ref()).unwrap().unwrap();
    assert_eq!(plan.new_name, "Taken (2).md");
    let idx_note = root.join("_目录.md");
    let idx_id = treeops::file_identity(&idx_note);
    assert_eq!(treeops::plan_saved_rename_checked(&root, &idx_note, "Library", "Lib", idx_id.as_ref()).unwrap().map(|p| p.new_name), None);
    // A note saved with a heading for the first time: no anchor moved.
    let plan = treeops::plan_saved_rename_checked(&root, &old_note, "Fresh", "", old_id.as_ref()).unwrap().unwrap();
    assert!(plan.anchors.is_empty());
}
