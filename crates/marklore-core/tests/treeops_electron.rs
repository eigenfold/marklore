//! Renames and a move on a small library, with the links in other notes
//! following, checked against what Electron's own main-process code
//! (desktop/files.mjs, note-moves.mjs, link-rewrite.mjs) writes for the same
//! steps on the same notes.
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use marklore_core::treeops;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap()
}

fn library() -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("treeops-electron");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    write(&root, "Index.md", "# Index\n\n- [Target](Target%20Note.md)\n- [Target heading](<Target Note.md#target-note>)\n- [Sec](Target%20Note.md#section-a)\n- [Folder](Docs/)\n- [Deep](Docs/Deep%20Page.md#deep)\n- [Plain](NoHead.md)\n- `[code](Target%20Note.md)`\n\n[ref]: Target%20Note.md\n\n<a href=\"Target%20Note.md\">html</a>\n");
    write(&root, "Target Note.md", "# Target Note\n\nBack to [Index](Index.md) and [Deep](Docs/Deep%20Page.md).\n\nSelf [top](#target-note).\n\n## Section A\n\nText.\n");
    write(&root, "Docs/Deep Page.md", "# Deep\n\nUp: [Target](../Target%20Note.md#target-note) and [Index](../Index.md).\n");
    write(&root, "Docs/Other.md", "Plain text, link [t](../Target%20Note.md).\n");
    write(&root, "NoHead.md", "Just text without heading.\n");
    root.canonicalize().unwrap()
}

fn affected(list: &[treeops::AffectedNote]) -> Vec<(String, usize)> {
    list.iter().map(|a| (a.name.clone(), a.links)).collect()
}

#[test]
fn renames_and_move_rewrite_links_as_electron() {
    let root = library();
    let none = HashMap::new();
    let pair = |n: &str, c| (n.to_string(), c);
    // Backups are kept outside the library, so its files are only the notes.
    let backups = Path::new(env!("CARGO_TARGET_TMPDIR")).join("treeops-electron-backups");
    let _ = fs::remove_dir_all(&backups);

    let scope = treeops::LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
    let exec_rename = |plan: &treeops::RenamePlan, update_links: bool| {
        let treeops::CommitRenameOutcome::Committed(_) =
            treeops::execute_library_rename(&root, scope, plan, update_links, &none, &backups, None).unwrap()
        else { panic!("unexpected LinksChanged") };
    };

    // A note renamed by its heading: file name made from it, its anchor too.
    let plan = treeops::plan_library_rename(&root, &root, "Target Note.md", "Target: New?", &none, scope).unwrap();
    assert_eq!(plan.new_name, "Target： New？.md");
    assert_eq!(
        affected(&plan.affected),
        [pair("Deep Page.md", 1), pair("Index.md", 5), pair("Other.md", 1), pair("Target Note.md", 1)]
    );
    exec_rename(&plan, true);

    // Renamed without updating links ("只改名").
    let plan = treeops::plan_library_rename(&root, &root, "NoHead.md", "Plain.md", &none, scope).unwrap();
    assert_eq!(plan.new_name, "Plain.md");
    assert_eq!(affected(&plan.affected), [pair("Index.md", 1)]);
    exec_rename(&plan, false);

    // A folder renamed.
    let plan = treeops::plan_library_rename(&root, &root, "Docs", "Docs 2", &none, scope).unwrap();
    assert_eq!(affected(&plan.affected), [pair("Index.md", 2), pair("Target： New？.md", 1)]);
    exec_rename(&plan, true);

    // A note moved into a folder.
    let plan = treeops::plan_library_move(&root, &root.join("Index.md"), &root.join("Docs 2"), &none, scope).unwrap();
    assert_eq!(
        affected(&plan.affected_alone),
        [pair("Deep Page.md", 1), pair("Index.md", 8), pair("Target： New？.md", 1)]
    );
    treeops::execute_library_move_with_undo(scope, &plan, false, true, &none, &backups, None).unwrap();

    assert_eq!(read(&root, "Target： New？.md"), "# Target: New?\n\nBack to [Index](Docs%202/Index.md) and [Deep](Docs%202/Deep%20Page.md).\n\nSelf [top](#target-new).\n\n## Section A\n\nText.\n");
    assert_eq!(read(&root, "Docs 2/Deep Page.md"), "# Deep\n\nUp: [Target](../Target：%20New？.md#target-new) and [Index](Index.md).\n");
    assert_eq!(read(&root, "Docs 2/Index.md"), "# Index\n\n- [Target](../Target：%20New？.md)\n- [Target heading](<../Target： New？.md#target-new>)\n- [Sec](../Target：%20New？.md#section-a)\n- [Folder](./)\n- [Deep](Deep%20Page.md#deep)\n- [Plain](../NoHead.md)\n- `[code](Target%20Note.md)`\n\n[ref]: ../Target：%20New？.md\n\n<a href=\"../Target：%20New？.md\">html</a>\n");
    assert_eq!(read(&root, "Docs 2/Other.md"), "Plain text, link [t](../Target：%20New？.md).\n");
    assert_eq!(read(&root, "Plain.md"), "Just text without heading.\n");

    // Names Electron's tree makes for new entries (CON is a device name).
    let (note, _) = treeops::create_entry_with_template(&root, &root, "CON", false, None, &none, &backups, None).unwrap();
    assert_eq!(note.file_name().unwrap(), "CON_.md");
    assert_eq!(read(&root, "CON_.md"), "# CON\n");
    let (dir, _) = treeops::create_entry_with_template(&root, &root, "a/b", true, None, &none, &backups, None).unwrap();
    assert_eq!(dir.file_name().unwrap(), "a／b");
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&backups);
}
