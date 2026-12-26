//! Library moves: index updates, byte preservation, and target guards.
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
fn library_move_updates_indexes_keeps_bytes_and_refuses_invalid_targets() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("treeops-move");
    let _ = fs::remove_dir_all(&base);
    let root = base.join("library");
    let backups = base.join("backups");
    let original = "\u{feff}# Root\r\n\r\n- [Title from index](Parent.md)\r\n  - [Child](Child.md)\r\n- [Box](Box/)\r\n- [Destination](Destination/)\r\n";
    let note = "\u{feff}# Parent\r\n\r\n[Child](Child.md)  \r\n";
    let other = "\u{feff}# Other\r\n\r\nKeep me  \r\n";
    write(&root, "_目录.md", original);
    write(&root, "Parent.md", note);
    write(&root, "Child.md", "# Child\n");
    write(&root, "Other.md", other);
    write(&root, "Box/Deep/Note.md", "# Note\r\n");
    write(&root, "Destination/SUMMARY.md", "# Destination\n\n<!-- keep -->\n");
    let root = root.canonicalize().unwrap();
    let dest = root.join("Destination");
    let source = root.join("Parent.md");
    let none = HashMap::new();
    let scope = treeops::LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };

    assert!(treeops::plan_library_move(&root, &root, &dest, &none, scope).is_err());
    assert!(treeops::plan_library_move(&root, &root.join("_目录.md"), &dest, &none, scope).is_err());
    assert!(treeops::plan_library_move(&root, &source, &root, &none, scope).is_err());
    assert!(treeops::plan_library_move(&root, &root.join("Box"), &root.join("Box"), &none, scope).is_err());
    assert!(treeops::plan_library_move(&root, &root.join("Box"), &root.join("Box/Deep"), &none, scope).is_err());
    write(&root, "Destination/Parent.md", "collision\n");
    assert!(treeops::plan_library_move(&root, &source, &dest, &none, scope).is_err());
    fs::remove_file(dest.join("Parent.md")).unwrap();

    let plan = treeops::plan_library_move(&root, &source, &dest, &none, scope).unwrap();
    assert_eq!(plan.children, ["Child.md"]);
    assert!(plan.affected_with.as_deref().unwrap().is_empty());
    let updated_root_idx = original.replace("  - [Child](Child.md)\r\n", "");
    write(&root, "_目录.md", &updated_root_idx);
    let err = treeops::execute_library_move_with_undo(scope, &plan, true, true, &none, &backups, None).unwrap_err();
    assert!(err.to_string().contains("子页刚被修改"), "unexpected: {err}");
    assert_eq!(read(&root, "_目录.md"), updated_root_idx);
    assert!(source.exists() && root.join("Child.md").exists());
    write(&root, "_目录.md", original);

    let moved = treeops::execute_library_move_with_undo(scope, &plan, true, true, &none, &backups, None).unwrap();
    assert_eq!(moved.moves.len(), 2);
    assert_eq!(moved.undo.as_ref().unwrap().writes.len(), 2);
    assert!(moved.rewritten_paths.is_empty());
    assert_eq!(read(&root, "Destination/Parent.md"), note);
    assert_eq!(read(&root, "Destination/Child.md"), "# Child\n");
    assert_eq!(read(&root, "Other.md"), other);
    assert_eq!(read(&root, "_目录.md"), "\u{feff}# Root\r\n\r\n- [Box](Box/)\r\n- [Destination](Destination/)\r\n");
    assert_eq!(read(&root, "Destination/SUMMARY.md"), "# Destination\n\n<!-- keep -->\n\n- [Title from index](Parent.md)\n  - [Child](Child.md)\n");

    let plan = treeops::plan_library_move(&root, &root.join("Box"), &dest, &none, scope).unwrap();
    treeops::execute_library_move_with_undo(scope, &plan, false, true, &none, &backups, None).unwrap();
    assert_eq!(read(&root, "Destination/Box/Deep/Note.md"), "# Note\r\n");
    assert_eq!(read(&root, "Other.md"), other);
    assert_eq!(read(&root, "Destination/SUMMARY.md"), "# Destination\n\n<!-- keep -->\n\n- [Title from index](Parent.md)\n  - [Child](Child.md)\n- [Box](Box/)\n");
    fs::remove_dir_all(&base).unwrap();
}
