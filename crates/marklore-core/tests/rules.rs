//! Rules that several parts of the app ask about, each as one table in
//! `fixtures/rules/` that goes through every way in of this crate. The tests of
//! the index, the AI library and the app read the same tables.
use std::fs;
use std::path::{Path, PathBuf};

use marklore_core::{backlinks, export_multi, library, treeops};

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
