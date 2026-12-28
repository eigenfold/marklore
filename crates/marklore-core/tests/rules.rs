//! Rules that several parts of the app ask about, each as one table in
//! `fixtures/rules/` that goes through every way in of this crate. The tests of
//! the index, the AI library and the app read the same tables.
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use marklore_core::treeops::CaseTwins;
use marklore_core::{backlinks, breadcrumb, export_multi, library, treeops};

fn no_twins() -> CaseTwins {
    CaseTwins::read::<&Path>([])
}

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
        let text = format!("[x]({href})");
        let moved = treeops::rewrite_links(&text, "/lib/main.md", "/lib/notes/main.md", &[], &no_twins(), &[]);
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
    let done = treeops::rewrite_links("[x](a.md?v=1#Old)", "/lib/main.md", "/lib/main.md", &[], &no_twins(), &[anchor]);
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

/// Where a path is after `A.md`, `Box` and `Long.md` moved into `Done`, out of
/// a folder that also holds `a.md` and `box`.
#[test]
fn moved_paths() {
    let table = include_str!("fixtures/rules/moved-paths.tsv");
    let lib = Path::new("/lib");
    let twins = no_twins().with(lib, "a.md").with(lib, "box");
    let steps = ["A.md", "Box", "Long.md"].map(|name| (format!("/lib/{name}"), format!("/lib/Done/{name}")));
    let mut renames = backlinks::SessionRenames::default();
    renames.record(&steps.clone().map(|(from, to)| (PathBuf::from(from), PathBuf::from(to))), &twins);
    for row in rows(table) {
        let [path, after] = row[..] else { panic!("{row:?}") };
        let (old, new) = (format!("/lib/{path}"), format!("/lib/{after}"));
        assert_eq!(twins.moved_path(&old, &steps), new);
        // A link to it.
        let text = format!("[x]({path})");
        let note = "/lib/main.md";
        assert_eq!(treeops::rewrite_links(&text, note, note, &steps, &twins, &[]).text, format!("[x]({after})"));
        // The repair of a broken link to it.
        assert_eq!(renames.lookup(Path::new(&old)), (new != old).then(|| PathBuf::from(&new)), "{path}");
    }
}

/// A move on disk reads by itself which names it left behind.
#[test]
fn a_move_leaves_the_links_to_a_name_in_other_letter_case() {
    let dir = fresh("rule-moved-paths");
    let done = dir.join("Done");
    fs::create_dir(&done).unwrap();
    fs::write(dir.join("A.md"), "# A\n").unwrap();
    let sensitive = fs::File::create_new(dir.join("a.md")).is_ok();
    let main = dir.join("main.md");
    fs::write(&main, "[one](A.md) [two](a.md)\n").unwrap();
    let roots = [dir.clone()];
    let scope = || treeops::LinkScope { roots: &roots, excluded: &[] };
    let none = HashMap::new();
    let plan = treeops::plan_library_move(&dir, &dir.join("A.md"), &done, &none, scope()).unwrap();
    let backups = dir.join(".backups");
    let moved = treeops::execute_library_move_with_undo(scope(), &plan, false, true, &none, &backups, None);
    assert_eq!(moved.unwrap().moves, [(dir.join("A.md"), done.join("A.md"))]);
    let two = if sensitive { "a.md" } else { "Done/A.md" };
    assert_eq!(fs::read_to_string(&main).unwrap(), format!("[one](Done/A.md) [two]({two})\n"));
}

/// A note that mixes the three line ends, with links to `note`.
fn refs(note: &str) -> String {
    format!("# Refs\r\n\nSee [a]({note}) here.\nLF\r\n[b]({note}) CR\rold\r\nend [c]({note})")
}

fn own(title: &str, heading: &str, me: &str, refs: &str) -> String {
    format!("---\ntitle: {title}\r\n---\n# {heading}\r\n\n[me]({me}) LF\n[r]({refs}) CR\rend\r\n")
}

/// Checks each file of `out` and the draft of `Draft.md`, whose links now name
/// `note`; its undo then gives every byte back.
fn check_line_ends(root: &Path, backups: &Path, out: treeops::OpOutcome, note: &str, want: &[(&str, String)], before: &[(&str, String)]) {
    let read = |file: &str| String::from_utf8(fs::read(root.join(file)).unwrap()).unwrap();
    for (file, text) in want {
        assert_eq!(read(file), *text, "{file}");
    }
    assert_eq!(read("Refs.md"), refs(note));
    let [patch] = &out.draft_patches[..] else { panic!("{:?}", out.draft_patches) };
    assert_eq!(patch.text, refs(note));
    let drafts = HashMap::from([(treeops::path_key(&patch.path.to_string_lossy()), patch.text.clone())]);
    let (undone, skipped) =
        treeops::undo_last_move_recoverable(&mut out.undo.unwrap(), &drafts, backups).map_err(|e| e.to_string()).unwrap();
    assert!(skipped.is_empty(), "{skipped:?}");
    for (file, text) in before {
        assert_eq!(read(file), *text, "{file} after undo");
    }
    assert_eq!(undone.draft_patches[0].text, refs("A.md"));
}

/// A rename or a move changes only links, names and the entry of the index:
/// every line of every file keeps its own line end.
#[test]
fn line_ends() {
    let index = "# Index\n\n- [A](A.md)\r\n- [Refs](Refs.md)\n";
    for way in ["rename", "saved heading", "unify", "move"] {
        let dir = fresh(&format!("rule-line-ends-{}", way.replace(' ', "-")));
        let (root, backups) = (dir.join("lib"), dir.join("backups"));
        fs::create_dir_all(root.join("Done")).unwrap();
        let heading = if way == "saved heading" || way == "unify" { "B" } else { "A" };
        let before = [
            ("A.md", own("A", heading, "A.md", "Refs.md")),
            ("Refs.md", refs("A.md")),
            ("_目录.md", index.to_string()),
            ("Draft.md", "x\n".to_string()),
        ];
        for (file, text) in &before {
            fs::write(root.join(file), text).unwrap();
        }
        let drafts = HashMap::from([(treeops::path_key(&root.join("Draft.md").to_string_lossy()), refs("A.md"))]);
        let roots = [root.clone()];
        let scope = || treeops::LinkScope { roots: &roots, excluded: &[] };
        let note = root.join("A.md");
        let out = match way {
            "rename" => {
                let plan = treeops::plan_library_rename(&root, &root, "A.md", "B", &drafts, scope()).unwrap();
                match treeops::execute_library_rename(&root, scope(), &plan, true, &drafts, &backups, None) {
                    Ok(treeops::CommitRenameOutcome::Committed(out)) => out,
                    _ => panic!("not renamed"),
                }
            }
            "saved heading" => {
                let id = treeops::file_identity(&note);
                let done = treeops::execute_saved_heading_rename(
                    &root, &note, "B", "A", id.as_ref(), scope(), true, &drafts, &backups, None,
                );
                done.map_err(|e| e.to_string()).unwrap().expect("a rename").1
            }
            "unify" => {
                let done = treeops::execute_unify_with_undo(
                    &root, &root, false, Some("A.md"), None, &drafts, &backups, None,
                );
                done.map_err(|e| e.to_string()).unwrap().0
            }
            _ => {
                let plan = treeops::plan_library_move(&root, &note, &root.join("Done"), &drafts, scope()).unwrap();
                let done = treeops::execute_library_move_with_undo(scope(), &plan, false, true, &drafts, &backups, None);
                done.map_err(|e| e.to_string()).unwrap()
            }
        };
        if way == "move" {
            let want = [
                ("Done/A.md", own("A", "A", "A.md", "../Refs.md")),
                ("_目录.md", index.replace("- [A](A.md)\r\n", "")),
            ];
            check_line_ends(&root, &backups, out, "Done/A.md", &want, &before);
        } else {
            let want = [
                ("B.md", own("B", "B", "B.md", "Refs.md")),
                ("_目录.md", index.replace("[A](A.md)", "[B](B.md)")),
            ];
            check_line_ends(&root, &backups, out, "B.md", &want, &before);
        }
    }
}

/// The other writes that go through the same function: links in a text, a
/// note's name, and the entries of an index.
#[test]
fn line_ends_of_single_edits() {
    let steps = [("/lib/A.md".to_string(), "/lib/Done/A.md".to_string())];
    let done = treeops::rewrite_links(&refs("A.md"), "/lib/Refs.md", "/lib/Refs.md", &steps, &no_twins(), &[]);
    assert_eq!((done.text, done.count), (refs("Done/A.md"), 3));
    let named = treeops::set_note_name(&own("A", "A", "a", "b"), Some("B"), Some("B"), false);
    assert_eq!(named, Some(own("B", "B", "a", "b")));

    let dir = fresh("rule-line-ends-index");
    let backups = dir.join("backups");
    let root = dir.join("lib");
    fs::create_dir(&root).unwrap();
    let index = root.join("_目录.md");
    let read = || String::from_utf8(fs::read(&index).unwrap()).unwrap();
    let none = HashMap::new();
    fs::write(&index, "# Index\n\n- [gone](gone.md)\r\n- [a](a.md)\n- [b](b.md)\r\nend\n").unwrap();
    let roots = [root.clone()];
    let remove = treeops::IndexRepairAction::Remove;
    treeops::apply_index_repair(&roots, &index, "gone.md", &remove, &none, &backups, None).unwrap();
    assert_eq!(read(), "# Index\n\n- [a](a.md)\n- [b](b.md)\r\nend\n");
    let after = treeops::IndexEdit::Drop { target: "a.md".into(), place: treeops::DropPlace::After };
    for name in ["a.md", "c.md"] {
        fs::write(root.join(name), "x\n").unwrap();
    }
    treeops::edit_tree_index(&root, &root, "c.md", &after, &none, &backups).unwrap().expect("an entry");
    assert_eq!(read(), "# Index\n\n- [a](a.md)\n- [c](c.md)\r\n- [b](b.md)\r\nend\n");
}
