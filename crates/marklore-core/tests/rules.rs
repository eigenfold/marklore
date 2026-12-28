//! Rules that several parts of the app ask about, each as one table in
//! `fixtures/rules/` that goes through every way in of this crate. The tests of
//! the index, the AI library and the app read the same tables.
use std::fs;
use std::path::{Path, PathBuf};

use marklore_core::{backlinks, breadcrumb, export_multi, library, treeops};

fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

/// The rows of a table, without its line of column names.
fn rows(table: &str) -> impl Iterator<Item = Vec<&str>> {
    table.lines().skip(1).map(|line| line.split('\t').collect())
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

#[test]
fn note_names() {
    let table = include_str!("fixtures/rules/note-names.tsv");
    let dir = fresh("rule-note-names");
    let folder = dir.join("notes");
    fs::create_dir(&folder).unwrap();
    let mut notes = Vec::new();
    for (i, row) in rows(table).enumerate() {
        let [name, note, walked, title] = row[..] else { panic!("{row:?}") };
        let (note, walked) = (note == "yes", walked == "yes");
        assert_eq!(treeops::is_markdown_path(name), note, "{name}");
        assert_eq!(treeops::is_note_file(name), walked, "{name}");
        assert_eq!(treeops::base_name(name), title, "{name}");
        fs::write(folder.join(name), "x\n").unwrap();
        if note {
            notes.push(name.to_string());
        }
        // Links and backlinks.
        let href = format!("notes/{name}");
        assert_eq!(backlinks::resolve_note_link(&dir.join("from.md"), &href).is_some(), note, "{name}");
        assert_eq!(
            backlinks::is_admitted_note_path(std::slice::from_ref(&folder), &[], &folder.join(name)),
            walked,
            "{name}"
        );
        // A folder to export into that already holds notes.
        let single = dir.join(format!("export{i}"));
        fs::create_dir(&single).unwrap();
        fs::write(single.join(name), "x\n").unwrap();
        assert_eq!(export_multi::dir_contains_markdown_notes(&single).unwrap(), walked, "{name}");
    }
    let notes = sorted(notes);
    // The folder tree.
    let listing = library::list_with_diffs_and_extras(&folder, &folder, false).unwrap();
    let tree = listing.entries.into_iter().chain(listing.extra_notes).map(|e| e.name).collect();
    assert_eq!(sorted(tree), notes);
    // What the index list says is missing from it.
    let unlisted = treeops::unlisted_notes(&folder, "");
    let unlisted = unlisted.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(sorted(unlisted), notes);
}

/// Where the links of `/lib/notes/main.md` point; a row without a target
/// points out of the library or to no file.
#[test]
fn link_targets() {
    let table = include_str!("fixtures/rules/link-targets.tsv");
    let note = Path::new("/lib/notes/main.md");
    for row in rows(table) {
        let [href, target, anchor] = row[..] else { panic!("{row:?}") };
        let want = (!target.is_empty()).then(|| PathBuf::from(format!("/lib/notes/{target}")));
        // Backlinks and the broken-link mark.
        let found = want.clone().map(|file| (file, anchor.to_string()));
        assert_eq!(backlinks::resolve_note_link(note, href), found, "{href}");
        // Repair of a link and of an index.
        let other = want.filter(|_| !href.starts_with('#'));
        assert_eq!(backlinks::repair_link_target(note, href), other, "{href}");
        let entries = treeops::checkable_entries(&format!("- [x]({href})\n"), "/lib/notes/_目录.md");
        let entry = entries.first().map(|e| PathBuf::from(&e.target));
        assert_eq!(entry, other, "{href}");
        // The note moves up a folder: its link still points to the same file.
        let moved = treeops::rewrite_links(&format!("[x]({href})"), "/lib/main.md", "/lib/notes/main.md", &[], &[]);
        assert_eq!(moved.count, usize::from(other.is_some()), "{href}: {}", moved.text);
        if other.is_some() {
            let written = moved.text.strip_prefix("[x](").and_then(|s| s.strip_suffix(')')).unwrap();
            assert_eq!(backlinks::resolve_note_link(Path::new("/lib/main.md"), written), found, "{written}");
        }
    }
}

#[test]
fn a_renamed_heading_is_found_behind_a_query() {
    let anchor = treeops::AnchorMove { file: "/lib/a.md".into(), from: "old".into(), to: "new".into() };
    let done = treeops::rewrite_links("[x](a.md?v=1#Old)", "/lib/main.md", "/lib/main.md", &[], &[anchor]);
    assert_eq!(done.text, "[x](a.md?v=1#new)");
}

/// Which file or folder of an index's own folder an entry stands for.
#[test]
fn index_children() {
    let table = include_str!("fixtures/rules/index-children.tsv");
    let dir = fresh("rule-index-children");
    let children = ["100%.md", "a.md", "m 1.md", "sub"];
    for folder in ["aa", "sub"] {
        fs::create_dir(dir.join(folder)).unwrap();
        fs::write(dir.join(folder).join("x.md"), "x\n").unwrap();
    }
    for name in &children[..3] {
        fs::write(dir.join(name), "x\n").unwrap();
    }
    for row in rows(table) {
        let [href, child] = row[..] else { panic!("{row:?}") };
        let index = format!("- [x]({href})\n");
        fs::write(dir.join("_目录.md"), &index).unwrap();
        // Moving an entry with what is under it, and removing it.
        for name in children {
            assert_eq!(treeops::remove_entry(&index, name, false).is_some(), name == child, "{href}: {name}");
            assert_eq!(!treeops::subtree_of(&index, name).is_empty(), name == child, "{href}: {name}");
        }
        // The child an entry names comes first; else the folder `aa` does.
        let first = if child.is_empty() { "aa" } else { child };
        let listed = library::list(&dir, &dir).unwrap();
        assert_eq!(listed[1].name, first, "{href}");
        let trail = breadcrumb::resolve_folder_breadcrumb(&dir, &dir.join("aa")).unwrap();
        let sibling = trail.segments.last().unwrap().siblings[0].path.clone().unwrap();
        assert_eq!(sibling.file_name().unwrap(), first, "{href}");
    }
}
