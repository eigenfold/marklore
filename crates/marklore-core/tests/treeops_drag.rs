//! Library drag-and-drop against Electron's FileStore.moveEntry index rules.
use std::collections::HashMap;
use std::fs;
use std::path::Path;

use marklore_core::treeops;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap()
}

#[test]
fn tree_drop_updates_only_the_source_and_destination_indexes() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("treeops-drop");
    let _ = fs::remove_dir_all(&base);
    let root = base.join("library");
    let backups = base.join("backups");
    let original = "\u{feff}# Root\r\n\r\n- [Title from index](Parent.md)\r\n  - [Child](Child.md)\r\n- [Box](Box/)\r\n- [Destination](Destination/)\r\n";
    let note = "\u{feff}# Parent\r\n\r\n[Child](Child.md)  \r\n";
    write(&root, "_目录.md", original);
    write(&root, "Parent.md", note);
    write(&root, "Child.md", "# Child\n");
    write(&root, "Box/Deep/Note.md", "# Note\r\n");
    write(&root, "Destination/SUMMARY.md", "# Destination\n\n<!-- keep -->\n");
    let root = root.canonicalize().unwrap();
    let dest = root.join("Destination");
    let source = root.join("Parent.md");
    let none = HashMap::new();
    assert!(treeops::plan_tree_move(&root, &source, &root, &none).is_err());
    assert!(treeops::plan_tree_move(&root, &root.join("Box"), &root.join("Box"), &none).is_err());
    assert!(treeops::plan_tree_move(&root, &root.join("Box"), &root.join("Box/Deep"), &none).is_err());
    write(&root, "Destination/Parent.md", "collision\n");
    assert!(treeops::plan_tree_move(&root, &source, &dest, &none).is_err());
    fs::remove_file(dest.join("Parent.md")).unwrap();
    let drafts = HashMap::from([(treeops::path_key(&dest.join("SUMMARY.md").to_string_lossy()), "dirty".into())]);
    let plan = treeops::plan_tree_move(&root, &source, &dest, &none).unwrap();
    assert!(treeops::execute_tree_move(&root, &plan, true, &drafts, &backups, None).is_err());
    assert_eq!(read(&root, "_目录.md"), original);
    assert_eq!(plan.children, ["Child.md"]);
    let moved = treeops::execute_tree_move(&root, &plan, true, &none, &backups, None).unwrap();
    assert_eq!(moved.moves.len(), 2);
    assert_eq!(moved.rewritten_paths.len(), 2);
    assert_eq!(read(&root, "Destination/Parent.md"), note);
    assert_eq!(read(&root, "Destination/Child.md"), "# Child\n");
    assert_eq!(read(&root, "_目录.md"), "\u{feff}# Root\r\n\r\n- [Box](Box/)\r\n- [Destination](Destination/)\r\n");
    assert_eq!(read(&root, "Destination/SUMMARY.md"), "# Destination\n\n<!-- keep -->\n\n- [Title from index](Parent.md)\n  - [Child](Child.md)\n");

    let plan = treeops::plan_tree_move(&root, &root.join("Box"), &dest, &none).unwrap();
    treeops::execute_tree_move(&root, &plan, false, &none, &backups, None).unwrap();
    assert_eq!(read(&root, "Destination/Box/Deep/Note.md"), "# Note\r\n");
    assert_eq!(read(&root, "Destination/SUMMARY.md"), "# Destination\n\n<!-- keep -->\n\n- [Title from index](Parent.md)\n  - [Child](Child.md)\n- [Box](Box/)\n");
    fs::remove_dir_all(&base).unwrap();
}
