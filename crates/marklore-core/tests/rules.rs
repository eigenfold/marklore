//! Rules that several parts of the app ask about, each as one table in
//! `fixtures/rules/` that goes through every way in of this crate. The tests of
//! the index, the AI library and the app read the same tables.
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use marklore_core::edit::{Step, TextPath, frontmatter_field_texts};
use marklore_core::linktarget::LinkTarget;
use marklore_core::properties::{PropertyField, card_layout, read_properties};
use marklore_core::treeops::CaseTwins;
use marklore_core::{
    Block, Document, Entry, RawKind, backlinks, breadcrumb, codeblock, export, export_multi,
    footnotes, htmltarget, images, index_list, library, rawview, slug, treeops,
};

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

/// A text as a table writes it, with a sign for each character its rows hide.
fn written(text: &str) -> String {
    [("␊", "\n"), ("␍", "\r"), ("␉", "\t"), ("<BOM>", "\u{feff}")].iter().fold(text.to_string(), |t, (sign, c)| t.replace(sign, c))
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
        // Typed for a new note, a name gets an extension only if it has none.
        let (stem, ext) = treeops::new_note_name(name);
        let created = if note || name == ".md" { name.to_string() } else { format!("{name}.md") };
        assert_eq!(format!("{stem}{ext}"), created);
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

/// Where the links of `/lib/notes/main.md` point; `none` is a network share
/// or no file. A backslash separates folders on Windows only.
#[test]
fn link_targets() {
    let table = include_str!("fixtures/rules/link-targets.tsv");
    let (note, above) = (Path::new("/lib/notes/main.md"), Path::new("/lib/main.md"));
    for row in rows(table) {
        let (href, anchor) = (row[0], row[1]);
        let file = if cfg!(windows) { row.get(3) } else { None }.unwrap_or(&row[2]);
        let want = (*file != "none").then(|| PathBuf::from(file));
        // Backlinks and the broken-link mark.
        let found = want.clone().map(|file| (file, anchor.to_string()));
        assert_eq!(backlinks::resolve_note_link(note, href), found, "{href}");
        // Repair of a link and of an index.
        assert_eq!(backlinks::repair_link_target(note, href), want, "{href}");
        let index = "/lib/notes/_目录.md";
        let entries = treeops::checkable_entries(&format!("- [x]({href})\n"), index);
        let entry = entries.first().map(|e| PathBuf::from(&e.target));
        let own = href.starts_with('#');
        assert_eq!(entry, if own { Some(PathBuf::from(index)) } else { want }, "{href}");
        // The note moves up a folder: its link still points to the same file.
        // `#x` goes along with the note, and an absolute link stays as written.
        let text = format!("[x]({href})");
        let moved = treeops::rewrite_links(&text, "/lib/main.md", "/lib/notes/main.md", &[], &no_twins(), &[]);
        let relative = !own && backlinks::resolve_note_link(above, href) != found;
        assert_eq!(moved.count, usize::from(relative), "{href}: {}", moved.text);
        if !own {
            let written = moved.text.strip_prefix("[x](").and_then(|s| s.strip_suffix(')')).unwrap();
            assert_eq!(backlinks::resolve_note_link(above, written), found, "{written}");
        }
    }
    for own in ["", "#", "?v=1"] {
        assert_eq!(backlinks::resolve_note_link(note, own), Some((note.to_path_buf(), String::new())), "{own}");
    }
}

/// A link from the root or a drive follows a rename and a move like any other
/// and keeps the form it is written in.
#[test]
fn absolute_links_follow_a_move() {
    let steps = [("/lib/A.md", "/lib/Done/B 1.md"), ("C:/lib/Box", "D:/Box")].map(|(f, t)| (f.to_string(), t.to_string()));
    for (href, after) in [
        ("/lib/A.md#x", "/lib/Done/B%201.md#x"),
        ("/lib/sub/../A.md", "/lib/Done/B%201.md"),
        ("file:///lib/A.md", "file:///lib/Done/B%201.md"),
        ("file://localhost/lib/A.md", "file://localhost/lib/Done/B%201.md"),
        ("C:/lib/Box/n.md", "D:/Box/n.md"),
        ("<C:/lib/Box/n.md>", "<D:/Box/n.md>"),
        ("file:///C:/lib/Box/n.md#x", "file:///D:/Box/n.md#x"),
        ("/lib/Boxes.md", "/lib/Boxes.md"),
    ] {
        let note = "/lib/main.md";
        let done = treeops::rewrite_links(&format!("[x]({href})"), note, note, &steps, &no_twins(), &[]);
        assert_eq!(done.text, format!("[x]({after})"));
    }
}

/// Whatever a note is called, a link to it reads back as its path after a
/// rename, in Markdown and in HTML.
#[test]
fn a_rewritten_link_reads_back_as_the_same_path() {
    for name in ["a&b.md", "a&amp;b.md", "a&#35;b.md", "100%25.md", "a#b?.md", "(a) <b>.md", "a'b\".md", "http:a.md", "A&"] {
        let there = format!("/lib/Done/{name}");
        let first = [("/lib/A.md".to_string(), there.clone())];
        let back = [(there, "/lib/A.md".to_string())];
        let note = "/lib/Done/main.md";
        for text in ["[x](../A.md)", "[x](<../A.md>)", "[x]: ../A.md", "<a href=\"../A.md\">x</a>", "<a href='../A.md'>x</a>"] {
            let named = treeops::rewrite_links(text, note, note, &first, &no_twins(), &[]);
            assert_eq!(named.count, 1, "{name}: {text}");
            assert_eq!(treeops::rewrite_links(&named.text, note, note, &back, &no_twins(), &[]).text, text, "{}", named.text);
        }
    }
    // A target that already holds an entity stands for the name it reads as.
    let steps = [("/lib/a&b.md".to_string(), "/lib/c.md".to_string())];
    let note = "/lib/main.md";
    let done = treeops::rewrite_links("[x](a&amp;b.md) <a href=\"a&amp;b.md\">x</a>", note, note, &steps, &no_twins(), &[]);
    assert_eq!(done.text, "[x](c.md) <a href=\"c.md\">x</a>");
}

#[test]
fn a_renamed_heading_is_found_behind_a_query() {
    let anchor = treeops::AnchorMove { file: "/lib/a.md".into(), from: "old".into(), to: "new".into() };
    let done = treeops::rewrite_links("[x](a.md?v=1#Old)", "/lib/main.md", "/lib/main.md", &[], &no_twins(), &[anchor]);
    assert_eq!(done.text, "[x](a.md?v=1#new)");
}

/// The anchor is found where the link reads as having one: behind a `#`
/// written as an entity or an escape, and not at the `#` of another entity.
#[test]
fn a_renamed_heading_changes_its_anchor_alone() {
    let anchor = treeops::AnchorMove { file: "/lib/a.md".into(), from: "old".into(), to: "new".into() };
    for (text, after) in [
        ("[x](a.md&#35;Old)", "[x](a.md&#35;new)"),
        ("[x](a.md?b=&#38;c#Old)", "[x](a.md?b=&#38;c#new)"),
        ("[x](a.md\\#Old)", "[x](a.md\\#new)"),
        ("[x](<a.md&num;Old>)", "[x](<a.md&num;new>)"),
        ("<a href=\"a.md&#35;Old\">x</a>", "<a href=\"a.md&#35;new\">x</a>"),
        ("[x](%61.md%23Old)", "[x](%61.md%23Old)"),
    ] {
        let done = treeops::rewrite_links(text, "/lib/main.md", "/lib/main.md", &[], &no_twins(), &[anchor.clone()]);
        assert_eq!(done.text, after);
    }
}

/// Front matter is data: what looks like a link there is none for a rename,
/// for the removal of a link, and for the repair of one.
#[test]
fn front_matter_holds_no_links() {
    let step = [("/lib/A.md".to_string(), "/lib/B.md".to_string())];
    let note = "/lib/main.md";
    for end in ["\n", "\r\n", "\r"] {
        let text = |body: &str| ["---", "up: \"[x](A.md)\"", "[r]: A.md", "---", "", body, ""].join(end);
        let done = treeops::rewrite_links(&text("See [x](A.md)."), note, note, &step, &no_twins(), &[]);
        assert_eq!((done.text, done.count), (text("See [x](B.md)."), 1));
        let removed = backlinks::unlink_target(&text("See [x](A.md)."), Path::new(note), Path::new("/lib/A.md"), &no_twins());
        let removed = removed.unwrap();
        assert_eq!((removed.text, removed.count), (text("See x."), 1));
    }
    // An unclosed fence is a line of the body.
    let done = treeops::rewrite_links("---\n[x](A.md)\n", note, note, &step, &no_twins(), &[]);
    assert_eq!(done.text, "---\n[x](B.md)\n");
}

/// A space of another script is part of a name: a link written with one is
/// found again by the next rename.
#[test]
fn a_name_with_an_ideographic_space_is_renamed_twice() {
    let note = "/lib/main.md";
    let names = ["A.md", "项目　计划.md", "a\u{a0}b.md", "B.md"].map(|name| format!("/lib/{name}"));
    for (text, last) in [("[x](A.md)", "[x](B.md)"), ("[x]: A.md", "[x]: B.md"), ("![x](A.md \"t\")", "![x](B.md \"t\")")] {
        let mut now = text.to_string();
        for step in names.windows(2) {
            let step = [(step[0].clone(), step[1].clone())];
            let done = treeops::rewrite_links(&now, note, note, &step, &no_twins(), &[]);
            assert_eq!(done.count, 1, "{now}");
            now = done.text;
        }
        assert_eq!(now, last);
    }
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
        let child_names = index_list::FolderNames::new(children.iter().copied());
        for name in children {
            assert_eq!(treeops::remove_entry_in(&index, &child_names, name).is_some(), name == child, "{href}: {name}");
            assert_eq!(!treeops::subtree_in(&index_list::scan_index(&index), &child_names, name).is_empty(), name == child, "{href}: {name}");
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

/// The entry of `places`, all in `/lib`, that the export of all of them with
/// the note `/lib/main.md` leads its link `x` to.
fn exported_link(main: &str, places: &[&str]) -> Option<usize> {
    let note = |path: &str, text: &str| {
        export_multi::PlanItem::Note(export_multi::PlannedNote {
            path: Some(PathBuf::from(format!("/lib/{path}"))),
            title: path.to_string(),
            index_label: None,
            depth: 0,
            listed: true,
            inline_markdown: Some(text.to_string()),
            folded_headings: Default::default(),
            est_bytes: 0,
        })
    };
    let entries = places.iter().map(|&path| note(path, "text\n"));
    let items: Vec<_> = std::iter::once(note("main.md", main)).chain(entries).collect();
    let plan = export_multi::MultiExportPlan { note_count: items.len(), items, ..Default::default() };
    let opts = export_multi::MultiExportOptions {
        title: "x".to_string(),
        page_breaks: false,
        paged: false,
        library_roots: Vec::new(),
        image_grants: Default::default(),
        export: Default::default(),
    };
    let html = export_multi::export_multi_html_document_with_assets(
        &plan,
        &HashMap::new(),
        &opts,
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
        &mut (),
        None,
        |_, _| {},
    )
    .unwrap()
    .html;
    // `main.md` is the note `n1`.
    (0..places.len()).find(|ix| html.contains(&format!("<a href=\"#n{}\" rel=\"noreferrer\">x</a>", ix + 2)))
}

/// What the properties card of a note shows, in the window, in a copy and on an exported page.
#[test]
fn prop_card_order() {
    let keys = |fields: &[PropertyField]| fields.iter().map(|f| f.key.clone()).collect::<Vec<_>>().join(" ");
    for row in rows(include_str!("fixtures/rules/prop-card-order.tsv")) {
        let [yaml, heading, title, shown, technical, when, page_card] = row[..] else { panic!("{row:?}") };
        let yaml = written(yaml);
        let card = card_layout(&yaml, heading == "no");
        assert_eq!(card.title.as_ref().map_or("", |f| &f.text), title, "{row:?}");
        assert_eq!(keys(&card.shown), shown, "{row:?}");
        assert_eq!(keys(&card.technical), technical, "{row:?}");
        assert_eq!(card.when().map_or("", |f| &f.key), when, "{row:?}");

        let body = if heading == "yes" { "# Head" } else { "Text." };
        let note = format!("---\n{yaml}\n---\n\n{body}\n");
        let fields = read_properties(&yaml);
        let texts = |keys: &str| -> Vec<String> {
            let field = |key: &str| fields.iter().find(|f| f.key == key).unwrap();
            keys.split_whitespace().flat_map(|key| frontmatter_field_texts(field(key))).collect()
        };
        let doc = Document::open(&note);
        for (open, more) in [(false, false), (true, false), (true, true)] {
            let mut want: Vec<_> = (!title.is_empty()).then(|| title.to_string()).into_iter().collect();
            want.extend(if open { texts(shown) } else { Vec::new() });
            want.extend(if more { texts(technical) } else { Vec::new() });
            let slots: Vec<_> = doc.frontmatter_card_slots(0, open, more).into_iter().map(|s| s.text).collect();
            assert_eq!(slots, want, "{row:?}");
        }

        let page = export::export_html_document(
            &note,
            &Default::default(),
            &mut export::PlainFormulaRenderer,
            &export::NoopHighlighter,
        )
        .unwrap()
        .html;
        let above = format!(r#"<div class="fm-title" role="heading" aria-level="1">{title}</div>"#);
        assert_eq!(page.contains(&above), !title.is_empty(), "{row:?}");
        let card = page.split_once(r#"<details class="front-matter""#);
        assert_eq!(card.is_some(), page_card == "yes", "{row:?}");
        let Some((_, card)) = card else { continue };
        let drawn = |part: &str| -> Vec<String> {
            let key = |rest: &str| rest.split_once('"').unwrap().0.to_string();
            part.split(r#"<span class="fm-key" title=""#).skip(1).map(key).collect()
        };
        let (first, folded) = card.split_once(r#"<details class="fm-more""#).unwrap_or((card, ""));
        assert_eq!(drawn(first).join(" "), shown, "{row:?}");
        assert_eq!(drawn(folded).join(" "), technical, "{row:?}");
    }
}

include!("fixtures/rules/hold.rs");

/// What an index page lists: each entry with how many stand above it, the name
/// it stands for and its title; those the check for missing notes asks about;
/// and the notes beside the page that it does not list.
#[test]
fn index_entries() {
    let table = include_str!("fixtures/rules/index-entries.tsv");
    for (i, row) in rows(table).enumerate() {
        let [what, text, entries, checked, others] = row[..] else { panic!("{row:?}") };
        let text = &written(text);
        let want: Vec<(usize, &str, &str)> = entries
            .split(" | ")
            .map(|entry| {
                let [depth, name, title] = entry.splitn(3, ':').collect::<Vec<_>>()[..] else { panic!("{entry}") };
                (depth.parse().unwrap(), name, title)
            })
            .collect();
        // The entries above one, the nearest first.
        let above = |i: usize| -> Vec<usize> {
            let mut out = Vec::new();
            for up in (0..i).rev() {
                if want[up].0 < out.last().map_or(want[i].0, |&last: &usize| want[last].0) {
                    out.push(up);
                }
            }
            out
        };
        let named = |i: &usize| !want[*i].1.is_empty();

        // The index page.
        let scan = index_list::scan_index(text);
        let got: Vec<_> =
            scan.entries.iter().map(|e| (e.depth, e.name.as_deref().unwrap_or(""), e.title.as_str())).collect();
        assert_eq!(got, want, "{what}");
        for entry in &scan.entries {
            assert_eq!(entry.parent, above(entry.index).first().copied(), "{what}: {}", entry.title);
        }
        let entry_names: Vec<&str> = want.iter().filter(|e| !e.1.is_empty()).map(|e| e.1).collect();
        let entry_folder = index_list::FolderNames::new(entry_names.iter().copied());
        // Moving an entry with what is under it.
        for i in (0..want.len()).filter(named) {
            let under = (i..want.len()).filter(|&k| k == i || above(k).contains(&i)).filter(named);
            let under: Vec<_> = under
                .map(|k| treeops::SubtreeItem {
                    name: want[k].1.to_string(),
                    title: want[k].2.to_string(),
                    parent: above(k).into_iter().filter(|_| k != i).find(named).map(|up| want[up].1.to_string()),
                })
                .collect();
            assert_eq!(treeops::subtree_in(&scan, &entry_folder, want[i].1), under, "{what}: {}", want[i].2);
        }
        // A new address leaves everything else as it is.
        for i in 0..want.len() {
            let edited = index_list::relink_entry(text, i, "new.md").unwrap().text;
            let seen = |scan: index_list::IndexScan| -> Vec<_> {
                scan.entries.into_iter().map(|e| (e.depth, e.name.unwrap_or_default(), e.title, e.rest)).collect()
            };
            let mut after = seen(index_list::scan_index(text));
            after[i].1 = "new.md".to_string();
            assert_eq!(seen(index_list::scan_index(&edited)), after, "{what}: {edited}");
        }
        // Renaming and removing each unique local note entry works identically.
        for i in 0..want.len() {
            let entry = &scan.entries[i];
            let edit = index_list::remove_entry(text, i).unwrap_or_else(|| panic!("remove {what} [{i}] returned None"));
            let after_scan = index_list::scan_index(&edit.text);
            assert_eq!(edit.entry_map.forward[i], None, "remove map {what} [{i}]");
            assert_eq!(edit.entry_map.after_len, after_scan.entries.len(), "remove map len {what} [{i}]");
            let mut exp_removed = want.clone();
            exp_removed.remove(i);
            let promoted_count = index_list::last_under(&scan, i) - i;
            for item in exp_removed.iter_mut().skip(i).take(promoted_count) {
                item.0 = item.0.saturating_sub(1);
            }
            let got_removed: Vec<_> = after_scan
                .entries
                .iter()
                .map(|e| (e.depth, e.name.as_deref().unwrap_or(""), e.title.as_str()))
                .collect();
            assert_eq!(got_removed, exp_removed, "remove entries {what} [{i}]: {}", edit.text);
            // Every byte outside the removed item's line range stays identical.
            let prefix_bytes: usize = scan.lines[entry.line].start;
            assert_eq!(
                &edit.text[..prefix_bytes],
                &text[..prefix_bytes],
                "remove prefix bytes {what} [{i}]"
            );
            if entry.children.is_empty() {
                let tail = scan.lines.get(entry.end_line + 1).map_or(text.len(), |l| l.start);
                let exp = format!("{}{}", &text[..prefix_bytes], &text[tail..]);
                assert_eq!(edit.text, exp, "remove leaf bytes {what} [{i}]");
            } else {
                let tail_start_line = entry.end_line + 1;
                if tail_start_line < scan.lines.len() {
                    let tail = &text[scan.lines[tail_start_line].start..];
                    assert!(
                        edit.text.ends_with(tail),
                        "remove parent tail bytes {what} [{i}]: expected end {tail:?}, got {:?}",
                        edit.text
                    );
                }
            }
            // Inserting After and Into never splits an item's title from its continuation lines.
            for place in [index_list::Place::After, index_list::Place::Into] {
                let ins = index_list::insert_entry(text, "Ins", "ins.md", Some(i), place)
                    .unwrap_or_else(|| panic!("insert {place:?} {what} [{i}] returned None"));
                let ins_scan = index_list::scan_index(&ins.text);
                assert_eq!(ins_scan.entries.len(), want.len() + 1, "insert {place:?} {what} [{i}]: {}", ins.text);
                let ins_idx = ins_scan.entries.iter().position(|e| e.name.as_deref() == Some("ins.md")).unwrap();
                let want_parent = if place == index_list::Place::Into {
                    ins.entry_map.map(i)
                } else {
                    entry.parent.and_then(|p| ins.entry_map.map(p))
                };
                assert_eq!(ins_scan.entries[ins_idx].parent, want_parent, "insert {place:?} parent {what} [{i}]: {}", ins.text);
                assert!(
                    ins_scan.entries[ins_idx].line > entry.end_line,
                    "insert {place:?} split item {what} [{i}]: {}",
                    ins.text
                );
            }
        }
        for i in (0..want.len()).filter(|&k| want[k].1.ends_with(".md")) {
            let target = want[i].1;
            let twins = want.iter().map(|e| e.1)
                .filter(|&other| other != target && other.to_lowercase() == target.to_lowercase())
                .fold(no_twins(), |twins, other| twins.with(Path::new("/lib"), other));
            let renamed = treeops::rename_in_index(text, Path::new("/lib"), target, "renamed-target.md", &twins, Some("Renamed")).unwrap();
            let r_names: Vec<_> = index_list::scan_index(&renamed)
                .entries
                .into_iter()
                .map(|e| (e.depth, e.name.unwrap_or_default(), e.title))
                .collect();
            let mut exp: Vec<_> = want.iter().map(|&(d, n, t)| (d, n.to_string(), t.to_string())).collect();
            exp[i].1 = "renamed-target.md".to_string();
            exp[i].2 = "Renamed".to_string();
            assert_eq!(r_names, exp, "rename {what}: {renamed}");
            let by_name = treeops::remove_entry_in(text, &entry_folder, target)
                .unwrap_or_else(|| panic!("treeops::remove_entry_in {what} ({target}) returned None"));
            let exact_idx = entry_folder.entry_of(&scan.entries, target).unwrap();
            assert_eq!(
                by_name,
                index_list::remove_entry(text, exact_idx).unwrap().text,
                "treeops::remove_entry_in bytes {what} ({target})"
            );
        }
        // The check for missing notes.
        let got = treeops::checkable_entries(text, "/lib/_目录.md");
        let got: Vec<_> = got.into_iter().map(|e| format!("{}:{}", e.name.unwrap_or_default(), e.title)).collect();
        assert_eq!(got.join(" | "), checked, "{what}");

        // The same page in a folder that holds what it lists and other notes.
        let dir = fresh(&format!("rule-index-entries-{i}"));
        let index = dir.join("_目录.md");
        fs::create_dir_all(dir.join("a").join("b")).unwrap();
        fs::write(&index, text).unwrap();
        let others: Vec<&str> = others.split(" | ").collect();
        let names = want.iter().map(|&(_, name, _)| name).filter(|name| !name.is_empty());
        let apart = hold(&dir, names.chain(others.iter().copied()));
        // Opening an entry.
        for entry in &scan.entries {
            if let Some(name) = &entry.name {
                let file = entry.address.target.file(&index).unwrap();
                assert!(file.starts_with(dir.join(name)), "{what}: {}", file.display());
            }
        }
        // Only what lies further down is missing.
        let missing = treeops::missing_index_entries(&dir, &index, text);
        let missing: Vec<_> = missing.into_iter().map(|e| format!(":{}", e.title)).collect();
        let deeper: Vec<_> = checked.split(" | ").filter(|entry| entry.starts_with(':')).collect();
        assert_eq!(missing, deeper, "{what}");
        if !apart {
            continue;
        }
        // Unifying names and entries.
        let unlisted: Vec<_> = others.iter().map(|name| dir.join(name)).collect();
        assert_eq!(treeops::unlisted_notes(&dir, text), unlisted, "{what}");
        // The folder tree, which shows folders and notes: a level for each
        // entry above that has a row.
        let listed: Vec<_> = (0..want.len())
            .filter(|&i| want[i].1 == "sub" || want[i].1.ends_with(".md"))
            .map(|i| (want[i].1.to_string(), above(i).iter().filter(|&up| named(up)).count()))
            .collect();
        let tree = library::list(&dir, &dir).unwrap().into_iter().skip(1).take(listed.len());
        assert_eq!(tree.map(|e| (e.name, e.depth)).collect::<Vec<_>>(), listed, "{what}");
        // The path line above a note.
        for i in (0..want.len()).filter(|&i| want[i].1.ends_with(".md")) {
            let trail = breadcrumb::resolve_breadcrumb(&dir, &dir.join(want[i].1), None).unwrap().segments;
            let trail: Vec<_> = trail[1..trail.len() - 1].iter().rev().map(|s| s.name.as_str()).collect();
            assert_eq!(trail, above(i).iter().map(|&up| want[up].2).collect::<Vec<_>>(), "{what}: {}", want[i].2);
        }
    }
}

#[test]
fn whole_index_edits() {
    let dir = fresh("index-edits");
    let root = dir.join("lib");
    fs::create_dir(&root).unwrap();
    let edit_files = ["a.md", "b.md", "c.md", "d.md", "new.md"];
    for name in edit_files {
        fs::write(root.join(name), "").unwrap();
    }
    let edit_folder = index_list::FolderNames::new(edit_files.iter().copied());
    for row in rows(include_str!("fixtures/rules/index-edits.tsv")) {
        let [before, name, action, after, outline] = row[..] else { panic!("{row:?}") };
        for eol in ["\n", "\r\n"] {
            for last in ["", eol] {
                let page = |s| written(s).replace('\n', eol) + last;
                let text = page(before);
                let want = page(after);
                let scan = index_list::scan_index(&text);
                let at = |n| edit_folder.entry_of(&scan.entries, n).unwrap();
                let i = at(name);
                use index_list::Place;
                let edit = match action {
                    "title" => index_list::retitle_entry(&text, i, "New"),
                    "address" => index_list::relink_entry(&text, i, "new.md"),
                    "remove" => index_list::remove_entry(&text, i),
                    "insert" => index_list::insert_entry(&text, "New", "new.md", Some(i), Place::Into),
                    "in" => index_list::indent_entry(&text, i),
                    "out" => index_list::outdent_entry(&text, i),
                    "after-a" => index_list::move_entry(&text, i, at("a.md"), Place::After),
                    _ => panic!("{row:?}"),
                }.unwrap();
                assert_eq!(edit.text, want, "{row:?}");
                let entries = index_list::scan_index(&edit.text).entries;
                let got: Vec<_> = entries.iter().map(|e| {
                    format!("{}:{}", e.title, e.parent.map_or("-", |p| entries[p].title.as_str()))
                }).collect();
                assert_eq!(got.join(" "), outline, "{row:?}");
                for e in &scan.entries {
                    if action == "remove" && e.index == i {
                        assert_eq!(edit.entry_map.map(i), None);
                    } else {
                        let new = &entries[edit.entry_map.map(e.index).unwrap()];
                        assert_eq!(new.title, if action == "title" && e.index == i { "New" } else { &e.title });
                    }
                }
                let tree = match action {
                    "title" => treeops::rename_in_index(&text, &root, name, name, &no_twins(), Some("New")),
                    "address" => treeops::rename_in_index(&text, &root, name, "new.md", &no_twins(), Some("A")),
                    "remove" => treeops::remove_entry_in(&text, &edit_folder, name),
                    "insert" => treeops::insert_entry_in(&text, &edit_folder, "new.md", false, Some("New"), Some(name)),
                    _ => {
                        let op = match action {
                            "in" => treeops::IndexEdit::Indent,
                            "out" => treeops::IndexEdit::Outdent,
                            "after-a" => treeops::IndexEdit::Drop { target: "a.md".into(), place: Place::After },
                            _ => unreachable!(),
                        };
                        let path = root.join("SUMMARY.md");
                        fs::write(&path, &text).unwrap();
                        treeops::edit_tree_index(&root, &root, name, &op, &HashMap::new(), &dir.join("backups")).unwrap();
                        Some(fs::read_to_string(path).unwrap())
                    }
                };
                assert_eq!(tree.unwrap(), want, "{row:?}");
            }
        }
    }
}

/// The whole index after one entry moved, on the index page and in the tree.
#[test]
fn index_moves() {
    let table = include_str!("fixtures/rules/index-moves.tsv");
    let dir = fresh("rule-index-moves");
    let (root, backups) = (dir.join("lib"), dir.join("backups"));
    fs::create_dir(&root).unwrap();
    let move_files = ["a.md", "b.md", "c.md", "d.md", "e.md"];
    for name in move_files {
        fs::write(root.join(name), "x\n").unwrap();
    }
    let move_folder = index_list::FolderNames::new(move_files.iter().copied());
    for row in rows(table) {
        let [text, name, how, other, after, outline] = row[..] else { panic!("{row:?}") };
        let (text, after) = (&written(text), written(after));
        let entries = index_list::scan_index(text).entries;
        let at = |name| move_folder.entry_of(&entries, name).unwrap();
        let i = at(name);
        let (page, tree) = match how {
            "up" => (index_list::shift_entry(text, i, -1), treeops::IndexEdit::Shift { up: true }),
            "down" => (index_list::shift_entry(text, i, 1), treeops::IndexEdit::Shift { up: false }),
            "in" => (index_list::indent_entry(text, i), treeops::IndexEdit::Indent),
            "out" => (index_list::outdent_entry(text, i), treeops::IndexEdit::Outdent),
            _ => {
                let place = match how {
                    "before" => index_list::Place::Before,
                    "after" => index_list::Place::After,
                    "into" => index_list::Place::Into,
                    _ => panic!("{how}"),
                };
                let drop = treeops::IndexEdit::Drop { target: other.into(), place };
                (index_list::move_entry(text, i, at(other), place), drop)
            }
        };
        let page_text = match page {
            Some(edit) => {
                let before_scan = index_list::scan_index(text);
                let after_scan = index_list::scan_index(&edit.text);
                assert_eq!(after_scan.entries.len(), before_scan.entries.len(), "move count {row:?}: {}", edit.text);
                assert_eq!(edit.entry_map.after_len, after_scan.entries.len(), "move map len {row:?}");
                let inv = edit.entry_map.invert();
                for (old_idx, e) in before_scan.entries.iter().enumerate() {
                    let new_idx = edit.entry_map.map(old_idx).expect("move maps every entry");
                    assert_eq!(inv.map(new_idx), Some(old_idx), "move invert {row:?}");
                    let moved = &after_scan.entries[new_idx];
                    assert_eq!(moved.title, e.title, "move title {row:?}: {}", edit.text);
                    assert_eq!(moved.name, e.name, "move name {row:?}: {}", edit.text);
                }
                edit.text
            }
            None => text.clone(),
        };
        assert_eq!(page_text, after, "{row:?}");
        let moved = index_list::scan_index(&page_text).entries;
        let parents: Vec<_> = moved.iter().map(|e| {
            format!("{}:{}", e.title, e.parent.map_or("-", |p| moved[p].title.as_str()))
        }).collect();
        assert_eq!(parents.join(" "), outline, "{row:?}");
        let index = root.join("_目录.md");
        fs::write(&index, text).unwrap();
        treeops::edit_tree_index(&root, &root, name, &tree, &HashMap::new(), &backups).unwrap();
        assert_eq!(fs::read_to_string(&index).unwrap(), after, "{row:?}");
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
        let moved = treeops::rewrite_links(&text, note, note, &steps, &twins, &[]).text;
        assert_eq!(moved, format!("[x]({after})"));
        // What reads the link afterwards finds the entry at its new place: a
        // click, a picture and the export of several notes (the index has the
        // same table in its own tests).
        let href = moved.strip_prefix("[x](").and_then(|s| s.strip_suffix(')')).unwrap();
        assert_eq!(LinkTarget::written(href).file(Path::new(note)), Some(PathBuf::from(&new)), "{moved}");
        let picture = images::resolve_editor_image_source(Path::new(note), href);
        assert_eq!(picture, images::ImageSource::Local(PathBuf::from(&new)), "{moved}");
        // The old place comes first, so that a link still leading there shows.
        let places = if new == old { vec![after] } else { vec![path, after] };
        assert_eq!(exported_link(&moved, &places), Some(places.len() - 1), "{moved}");
        // The repair of a broken link to it.
        assert_eq!(renames.lookup(Path::new(&old)), (new != old).then(|| PathBuf::from(&new)), "{path}");
    }
}

/// Of two moves whose sources differ in letter case only, a path goes along
/// with the one spelled like it, whichever comes first.
#[test]
fn a_move_spelled_alike_goes_before_one_in_other_letter_case() {
    let mut steps = [("/lib/A.md", "/lib/one.md"), ("/lib/a.md", "/lib/two.md")].map(|(f, t)| (f.to_string(), t.to_string()));
    for _ in 0..2 {
        assert_eq!(no_twins().moved_path("/lib/A.md", &steps), "/lib/one.md");
        assert_eq!(no_twins().moved_path("/lib/a.md", &steps), "/lib/two.md");
        steps.reverse();
    }
}

/// Two notes whose names differ in letter case only are two files: each gets
/// its own links rewritten.
#[cfg(target_os = "linux")]
#[test]
fn a_move_rewrites_each_of_two_notes_in_other_letter_case() {
    let dir = fresh("rule-two-letter-cases");
    let (root, backups) = (dir.join("lib"), dir.join("backups"));
    fs::create_dir_all(root.join("Box")).unwrap();
    fs::create_dir(root.join("Done")).unwrap();
    fs::write(root.join("T.md"), "# T\n").unwrap();
    fs::write(root.join("Box/A.md"), "one [t](../T.md)\n").unwrap();
    fs::write(root.join("Box/a.md"), "two [t](../T.md)\n").unwrap();
    let roots = [root.clone()];
    let scope = || treeops::LinkScope { roots: &roots, excluded: &[] };
    let none = HashMap::new();
    let plan = treeops::plan_library_move(&root, &root.join("T.md"), &root.join("Done"), &none, scope()).unwrap();
    treeops::execute_library_move_with_undo(scope(), &plan, false, true, &none, &backups, None).unwrap();
    assert_eq!(fs::read_to_string(root.join("Box/A.md")).unwrap(), "one [t](../Done/T.md)\n");
    assert_eq!(fs::read_to_string(root.join("Box/a.md")).unwrap(), "two [t](../Done/T.md)\n");
}

/// Naming two such notes after their headings sends each link to its own note,
/// and the outcome knows the names as they were before.
#[cfg(target_os = "linux")]
#[test]
fn unify_keeps_two_notes_in_other_letter_case_apart() {
    let dir = fresh("rule-unify-letter-cases");
    let (root, backups) = (dir.join("lib"), dir.join("backups"));
    fs::create_dir(&root).unwrap();
    let (upper, lower) = (root.join("A.md"), root.join("a.md"));
    fs::write(&upper, "# One\n").unwrap();
    fs::write(&lower, "# Two\n").unwrap();
    fs::write(root.join("main.md"), "# main\n\n[x](A.md) [y](a.md)\n").unwrap();
    let none = HashMap::new();
    let done = treeops::execute_unify_with_undo(&root, &root, false, None, None, &none, &backups, None);
    let out = done.map_err(|e| e.to_string()).unwrap().0;
    assert_eq!(fs::read_to_string(root.join("main.md")).unwrap(), "# main\n\n[x](One.md) [y](Two.md)\n");
    assert!(!out.case_twins.under(&lower.to_string_lossy(), &upper.to_string_lossy()));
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

#[test]
fn ambiguous_and_unreadable_folder_names_never_match_or_rewrite() {
    let names = index_list::FolderNames::new(["A.md", "a.md", "B.md"]);
    let page = "- [甲](A.md)\n  - [B](B.md)\n- [待定](a.MD)\n";
    let scan = index_list::scan_index(page);
    assert_eq!(names.entry_of(&scan.entries, "A.md"), Some(0));
    assert_eq!(names.entry_of(&scan.entries, "a.md"), None);
    assert_eq!(names.entry_of(&scan.entries, "a.MD"), None);
    assert_eq!(names.entry_of(&scan.entries, "missing.md"), None);
    assert_eq!(
        treeops::subtree_in(&scan, &names, "A.md"),
        vec![
            treeops::SubtreeItem { name: "A.md".into(), title: "甲".into(), parent: None },
            treeops::SubtreeItem { name: "B.md".into(), title: "B".into(), parent: Some("A.md".into()) },
        ]
    );
    let lib = Path::new("/lib");
    let twins = no_twins().with(lib, "a.md");
    let renamed = treeops::rename_in_index(page, lib, "A.md", "C.md", &twins, Some("丙")).unwrap();
    assert_eq!(renamed, "- [丙](C.md)\n  - [B](B.md)\n- [待定](a.MD)\n");
    let steps = [("/lib/A.md".to_string(), "/lib/Sub/A.md".to_string())];
    let rewritten = treeops::rewrite_links("[甲](A.md) [乙](a.md) [待定](a.MD)", "/lib/main.md", "/lib/main.md", &steps, &twins, &[]);
    assert_eq!(rewritten.text, "[甲](Sub/A.md) [乙](a.md) [待定](a.MD)");
    assert_eq!(rewritten.count, 1);

    let unread = index_list::FolderNames::unreadable();
    assert_eq!(unread.entry_of(&scan.entries, "A.md"), None);
    assert_eq!(treeops::insert_entry_in(page, &unread, "New.md", false, None, None), None);
    assert_eq!(treeops::remove_entry_in(page, &unread, "A.md"), None);
    assert!(treeops::subtree_in(&scan, &unread, "A.md").is_empty());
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
                ("_目录.md", index.replace("(A.md)", "(Done/A.md)")),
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
    // Lines that read alike once rewritten are told apart by where they stand.
    let steps = [("/lib/A.md".to_string(), "/lib/a.md".to_string())];
    let mixed = "[x](A.md)\r\n[x](a.md)\n[x](A.md)\n";
    let done = treeops::rewrite_links(mixed, "/lib/Refs.md", "/lib/Refs.md", &steps, &no_twins(), &[]);
    assert_eq!(done.text, "[x](a.md)\r\n[x](a.md)\n[x](a.md)\n");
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

#[test]
fn note_encoding() {
    let dir = fresh("rule-note-encoding");
    let (root, backups) = (dir.join("lib"), dir.join("backups"));
    fs::create_dir(&root).unwrap();
    let samples = include!("fixtures/rules/note-bytes.rs");
    let opts = export_multi::MultiExportOptions {
        title: "x".to_string(),
        page_breaks: false,
        paged: false,
        library_roots: vec![root.clone()],
        image_grants: Default::default(),
        export: Default::default(),
    };
    let mut bad_names = Vec::new();
    for (name, bytes, expected) in samples {
        let p = root.join(name);
        fs::write(&p, bytes).unwrap();
        let capped = library::read_text_capped(&p).ok();
        let note = library::read_note(&root, &p).ok();
        let head = library::read_text_head(&p, 1024).ok();
        let export_plan = export_multi::MultiExportPlan {
            note_count: 1,
            items: vec![export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(p.clone()),
                title: name.to_string(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: None,
                folded_headings: Default::default(),
                est_bytes: bytes.len() as u64,
            })],
            ..Default::default()
        };
        let exported = export_multi::export_multi_html_document_with_assets(
            &export_plan,
            &HashMap::new(),
            &opts,
            &mut export::PlainFormulaRenderer,
            &export::NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        );
        let rewritten = treeops::rewrite_note(&p, &backups, |t| Some(format!("{t}x")));
        match expected {
            Some((want, _, _)) => {
                assert_eq!(capped.as_deref(), Some(*want), "{name} capped");
                assert_eq!(note.as_deref(), Some(*want), "{name} read_note");
                assert_eq!(head.as_deref(), Some(*want), "{name} head");
                assert!(rewritten.is_ok(), "{name} rewrite_note");
                assert!(exported.is_ok(), "{name} export");
            }
            None => {
                bad_names.push((*name).to_string());
                assert!(capped.is_none(), "{name} capped should refuse");
                assert!(note.is_none(), "{name} read_note should refuse");
                assert!(head.is_none(), "{name} head should refuse");
                assert!(rewritten.is_err(), "{name} rewrite_note should refuse");
                assert!(exported.is_err(), "{name} export should refuse");
            }
        }
    }
    // Restore original sample bytes before testing rename unchecked reporting.
    for (name, bytes, _) in samples {
        fs::write(root.join(name), bytes).unwrap();
    }
    fs::write(root.join("Target.md"), "# Target\n").unwrap();
    fs::write(root.join("asset.png"), b"\x89PNG\r\n\x1a\n\0").unwrap();
    let drafts = HashMap::new();
    let roots = [root.clone()];
    let scope = treeops::LinkScope { roots: &roots, excluded: &[] };
    let plan = treeops::plan_library_rename(&root, &root, "Target.md", "Renamed", &drafts, scope).unwrap();
    assert!(plan.affected.is_empty(), "preview stays silent on unreadable files");
    let treeops::CommitRenameOutcome::Committed(out) =
        treeops::execute_library_rename(&root, scope, &plan, true, &drafts, &backups, None).unwrap()
    else {
        panic!("expected committed rename");
    };
    bad_names.sort_by(|a, b| library::name_order(a, b));
    assert_eq!(out.unchecked, bad_names);

    // Every save path refuses NUL text before writing anything or creating a backup.
    let nul_text = "ok\0bad";
    let clean = root.join("Clean.md");
    fs::write(&clean, "original\n").unwrap();
    let save_backups = dir.join("save-backups");
    let want_msg = marklore_core::i18n::t(library::ERR_NOT_UTF8);
    assert_eq!(library::save_note(Some(&root), &clean, "original\n", nul_text, &save_backups).unwrap_err(), want_msg);
    let fresh_note = root.join("Fresh.md");
    assert_eq!(
        library::save_new_or_existing_note_with_identity(Some(&root), &fresh_note, nul_text, &save_backups, None).unwrap_err(),
        want_msg
    );
    let clean_id = treeops::file_identity(&clean).unwrap();
    assert_eq!(
        library::save_new_or_existing_note_with_identity(Some(&root), &clean, nul_text, &save_backups, Some(&clean_id)).unwrap_err(),
        want_msg
    );
    assert_eq!(treeops::create_file_atomic_no_replace(&fresh_note, nul_text.as_bytes()).unwrap_err().to_string(), want_msg);
    assert_eq!(treeops::rewrite_note(&clean, &save_backups, |_| Some(nul_text.to_string())).unwrap_err(), want_msg);
    assert_eq!(fs::read_to_string(&clean).unwrap(), "original\n");
    assert!(!fresh_note.exists());
    assert!(!save_backups.exists());
}

fn extract_heading_ids(html: &str, prefix: &str) -> Vec<String> {
    let art = html
        .split_once("<article>")
        .and_then(|(_, rest)| rest.split_once("</article>"))
        .map_or(html, |(body, _)| body);
    let mut ids = Vec::new();
    let mut rest = art;
    while let Some(pos) = rest.find("<h") {
        let after_h = &rest[pos + 2..];
        if after_h.as_bytes().first().is_some_and(|b| (b'1'..=b'6').contains(b))
            && after_h.as_bytes().get(1) == Some(&b' ')
            && let Some(gt) = after_h.find('>')
        {
            let attrs = &after_h[..gt];
            if let Some(id_pos) = attrs.find("id=\"") {
                let id_rest = &attrs[id_pos + 4..];
                if let Some(end) = id_rest.find('"') {
                    let id = &id_rest[..end];
                    if !id.ends_with(":title") {
                        ids.push(id.strip_prefix(prefix).unwrap_or(id).to_string());
                    }
                }
            }
            rest = &after_h[gt + 1..];
            continue;
        }
        rest = after_h;
    }
    ids
}

fn body_footnote_nums(html: &str, prefix: &str) -> Vec<usize> {
    let art = html
        .split_once("<article>")
        .and_then(|(_, rest)| rest.split_once("</article>"))
        .map_or(html, |(body, _)| body);
    let body = art.split("<hr class=\"footnotes-sep\">").next().unwrap_or(art);
    let needle = format!("<sup class=\"footnote-ref\"><a href=\"#{prefix}fn");
    body.match_indices(&needle)
        .map(|(at, _)| {
            let rest = &body[at + needle.len()..];
            let end = rest.find('"').unwrap();
            rest[..end].parse::<usize>().unwrap()
        })
        .collect()
}

fn footnote_items<'a>(html: &'a str, prefix: &str) -> Vec<&'a str> {
    let Some((_, sec)) = html.split_once("<ol class=\"footnotes-list\">") else {
        return Vec::new();
    };
    let needle = format!("<li id=\"{prefix}fn");
    let starts: Vec<usize> = sec.match_indices(&needle).map(|(at, _)| at).collect();
    starts
        .iter()
        .enumerate()
        .map(|(i, &at)| {
            let end = starts.get(i + 1).copied().unwrap_or_else(|| sec.find("</ol>").unwrap_or(sec.len()));
            &sec[at..end]
        })
        .collect()
}

#[test]
fn heading_anchors() {
    use marklore_core::{ctxanchor, doc::Document, outline, preview_scan, slug};
    let table = include_str!("fixtures/rules/heading-anchors.tsv");
    let mut parts = Vec::new();
    let mut want = Vec::new();
    let mut want_lines: Vec<(u32, u32)> = Vec::new();
    let mut legacy_links: Vec<(String, String)> = Vec::new();
    let mut shadowed_links: Vec<(String, String)> = Vec::new();
    let mut ambiguous_links: Vec<String> = Vec::new();
    let mut row_lines = Vec::new();
    let mut preview_modes = Vec::new();
    let mut line_no = 1usize;
    for row in rows(table) {
        let [what, md_raw, lines_raw, anchor, leg_idx, leg_exp, leg_rust, ambig, preview, standalone] = row[..] else {
            panic!("{row:?}");
        };
        let (want_start, want_end): (u32, u32) = match lines_raw.split_once('-') {
            Some((a, b)) => (a.parse().unwrap(), b.parse().unwrap()),
            None => {
                let n = lines_raw.parse().unwrap();
                (n, n)
            }
        };
        let md = written(md_raw);
        if standalone == "yes" {
            let inner = md.strip_prefix("## ").unwrap_or(&md);
            assert_eq!(treeops::heading_anchor(inner), anchor, "treeops::heading_anchor {what}");
        }
        row_lines.push((what, line_no));
        line_no += md.split('\n').count() + 1;
        parts.push(md);
        want.push(anchor.to_string());
        want_lines.push((want_start, want_end));
        preview_modes.push((what, anchor.to_string(), preview));
        for old in [leg_idx, leg_exp, leg_rust] {
            if let Some(shadow_target) = old.strip_prefix("shadow:") {
                if !shadowed_links.iter().any(|(o, _)| o == shadow_target) {
                    shadowed_links.push((shadow_target.to_string(), shadow_target.to_string()));
                }
            } else if old != "-" && old != "none" && old != anchor {
                if !legacy_links.iter().any(|(o, _)| o == old) {
                    legacy_links.push((old.to_string(), anchor.to_string()));
                }
            }
        }
        if ambig != "-" && !ambiguous_links.iter().any(|a| a == ambig) {
            ambiguous_links.push(ambig.to_string());
        }
    }
    let body = format!("{}\n\n[r]: bar.md\n[Logo]: logo.png\n\n[^1]: x\n", parts.join("\n\n"));
    let doc = Document::open(&body);

    let htable = slug::HeadingTable::from_doc_and_source(&doc, &body);
    let got_ids_lines: Vec<(String, u32, u32)> = htable
        .headings()
        .iter()
        .map(|h| (h.id.clone(), h.line, h.end_line))
        .collect();
    let expected_ids_lines: Vec<(String, u32, u32)> = want
        .iter()
        .zip(want_lines.iter())
        .map(|(id, &(a, b))| (id.clone(), a, b))
        .collect();
    assert_eq!(got_ids_lines, expected_ids_lines, "HeadingTable ids and lines");
    for (old, canon) in &legacy_links {
        assert_eq!(htable.resolve(old).map(|h| h.id.as_str()), Some(canon.as_str()), "resolve {old}");
    }
    for (old, owner) in &shadowed_links {
        assert_eq!(htable.resolve(old).map(|h| h.id.as_str()), Some(owner.as_str()), "shadow {old}");
    }
    for amb in &ambiguous_links {
        assert_eq!(htable.resolve(amb), None, "ambiguous {amb}");
        assert!(htable.is_ambiguous_legacy(amb), "is_ambiguous_legacy {amb}");
    }
    assert_eq!(htable.resolve("x-y"), None, "bare `<` must not eat text before HTML tag");

    let outline_ids: Vec<String> = outline::extract_outline(&doc).into_iter().map(|i| i.id).collect();
    assert_eq!(outline_ids, want, "outline");

    let copied: Vec<String> = htable
        .headings()
        .iter()
        .map(|h| ctxanchor::anchor_at_block(&doc, &h.path).unwrap().id)
        .collect();
    assert_eq!(copied, want, "ctxanchor::anchor_at_block");

    let taken = ctxanchor::collect_taken_anchor_ids(&doc);
    for id in &want {
        assert!(taken.contains(id), "taken missing {id}");
    }

    // Single-note HTML export: Markdown links, raw HTML `<a href>`, real footnote
    // `#fn1` preserved while `#fn-q` rewrites, shadowed and ambiguous links.
    let link_lines: String = legacy_links
        .iter()
        .enumerate()
        .map(|(i, (old, _))| format!("[l{i}](#{old}) <a href=\"#{old}\">h{i}</a>"))
        .collect::<Vec<_>>()
        .join(" ");
    let extra_links: String = std::iter::once("[rfn](#fn1) <a href=\"#fn1\">hfn</a>".to_string())
        .chain(shadowed_links.iter().enumerate().map(|(i, (s, _))| format!("[s{i}](#{s})")))
        .chain(ambiguous_links.iter().enumerate().map(|(i, a)| format!("[a{i}](#{a}) <a href=\"#{a}\">ah{i}</a>")))
        .collect::<Vec<_>>()
        .join(" ");
    let with_own_links = format!("{body}\n{link_lines} {extra_links}\n");
    let opts = export::ExportOptions { name: "main.md".into(), ..Default::default() };
    let single_html =
        export::export_html_document(&with_own_links, &opts, &mut export::PlainFormulaRenderer, &export::NoopHighlighter)
            .unwrap()
            .html;
    assert_eq!(extract_heading_ids(&single_html, ""), want, "export html");
    for (i, (old, canon)) in legacy_links.iter().enumerate() {
        assert!(
            single_html.contains(&format!("<a href=\"#{canon}\" rel=\"noreferrer\">l{i}</a>")),
            "single export md legacy #{old} -> #{canon}: {single_html}"
        );
        assert!(
            single_html.contains(&format!("<a href=\"#{canon}\">h{i}</a>")),
            "single export html legacy #{old} -> #{canon}: {single_html}"
        );
    }
    assert!(single_html.contains("<a href=\"#fn1\" rel=\"noreferrer\">rfn</a>"), "{single_html}");
    assert!(single_html.contains("<a href=\"#fn1\">hfn</a>"), "{single_html}");
    for (i, (s, owner)) in shadowed_links.iter().enumerate() {
        assert!(single_html.contains(&format!("<a href=\"#{owner}\" rel=\"noreferrer\">s{i}</a>")), "shadow {s}");
    }
    for (i, a) in ambiguous_links.iter().enumerate() {
        assert!(single_html.contains(&format!("<a href=\"#{a}\" rel=\"noreferrer\">a{i}</a>")), "ambig md {a}");
        assert!(single_html.contains(&format!("<a href=\"#{a}\">ah{i}</a>")), "ambig html {a}");
    }

    // Multi-note single-file HTML export: heading ids match and cross-note legacy links resolve.
    let cross_links: String = legacy_links
        .iter()
        .enumerate()
        .map(|(i, (old, _))| format!("[c{i}](main.md#{old}) <a href=\"main.md#{old}\">ch{i}</a>"))
        .chain(ambiguous_links.iter().enumerate().map(|(i, a)| format!("[ca{i}](main.md#{a})")))
        .collect::<Vec<_>>()
        .join(" ");
    let plan = export_multi::MultiExportPlan {
        note_count: 2,
        items: vec![
            export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(PathBuf::from("/lib/main.md")),
                title: "main".into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: Some(body.clone()),
                folded_headings: Default::default(),
                est_bytes: 0,
            }),
            export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(PathBuf::from("/lib/links.md")),
                title: "links".into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: Some(cross_links.clone()),
                folded_headings: Default::default(),
                est_bytes: 0,
            }),
        ],
        ..Default::default()
    };
    let mopts = export_multi::MultiExportOptions {
        title: "Book".into(),
        page_breaks: false,
        paged: false,
        library_roots: Vec::new(),
        image_grants: Default::default(),
        export: Default::default(),
    };
    let multi_html = export_multi::export_multi_html_document_with_assets(
        &plan,
        &HashMap::new(),
        &mopts,
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
        &mut (),
        None,
        |_, _| {},
    )
    .unwrap()
    .html;
    assert_eq!(extract_heading_ids(&multi_html, "n1-"), want, "multi export html");
    for (i, (old, canon)) in legacy_links.iter().enumerate() {
        assert!(
            multi_html.contains(&format!("<a href=\"#n1-{canon}\" rel=\"noreferrer\">c{i}</a>")),
            "multi export legacy #{old} -> #n1-{canon}: {multi_html}"
        );
        assert!(
            multi_html.contains(&format!("<a href=\"#n1-{canon}\">ch{i}</a>")),
            "multi export html legacy #{old} -> #n1-{canon}: {multi_html}"
        );
    }
    for (i, a) in ambiguous_links.iter().enumerate() {
        assert!(multi_html.contains(&format!("<a href=\"#n1-{a}\" rel=\"noreferrer\">ca{i}</a>")), "multi ambig {a}");
    }

    // Multi-note folder HTML export: heading ids match, relative legacy links and
    // folder index.html own-page legacy links resolve.
    let dir = fresh("rule-heading-anchors-folder");
    let (src_dir, out_dir) = (dir.join("src"), dir.join("out"));
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("main.md"), &body).unwrap();
    fs::write(src_dir.join("links.md"), &cross_links).unwrap();
    fs::write(
        src_dir.join("_目录.md"),
        "# Book\n\n## Fn ![Q](x.png)\n\n[idx-old](#fn-q) <a href=\"#fn-q\">idx-html</a>\n\n- [main](main.md)\n- [links](links.md)\n",
    )
    .unwrap();
    let folder_plan = export_multi::MultiExportPlan {
        note_count: 2,
        items: vec![
            export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(src_dir.join("main.md")),
                title: "main".into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: None,
                folded_headings: Default::default(),
                est_bytes: 0,
            }),
            export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(src_dir.join("links.md")),
                title: "links".into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: None,
                folded_headings: Default::default(),
                est_bytes: 0,
            }),
        ],
        ..Default::default()
    };
    let fopts = export_multi::MultiExportOptions {
        title: "Book".into(),
        page_breaks: false,
        paged: false,
        library_roots: vec![src_dir.clone()],
        image_grants: Default::default(),
        export: Default::default(),
    };
    export_multi::export_multi_html_folder_with_assets(
        &folder_plan,
        &HashMap::new(),
        &out_dir,
        &fopts,
        Some(&src_dir),
        &[],
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
        &mut (),
        None,
        |_, _| {},
    )
    .unwrap();
    let main_html = fs::read_to_string(out_dir.join("main.html")).unwrap();
    let links_html = fs::read_to_string(out_dir.join("links.html")).unwrap();
    let index_html = fs::read_to_string(out_dir.join("index.html")).unwrap();
    assert_eq!(extract_heading_ids(&main_html, ""), want, "folder export html");
    for (i, (old, canon)) in legacy_links.iter().enumerate() {
        assert!(
            links_html.contains(&format!("<a href=\"main.html#{canon}\" rel=\"noreferrer\">c{i}</a>")),
            "folder export legacy #{old} -> main.html#{canon}: {links_html}"
        );
        assert!(
            links_html.contains(&format!("<a href=\"main.html#{canon}\">ch{i}</a>")),
            "folder export html legacy #{old} -> main.html#{canon}: {links_html}"
        );
    }
    for (i, a) in ambiguous_links.iter().enumerate() {
        assert!(links_html.contains(&format!("<a href=\"main.html#{a}\" rel=\"noreferrer\">ca{i}</a>")), "folder ambig {a}");
    }
    assert!(index_html.contains("<a href=\"#fn\" rel=\"noreferrer\">idx-old</a>"), "index md: {index_html}");
    assert!(index_html.contains("<a href=\"#fn\">idx-html</a>"), "index html: {index_html}");

    // Large-note preview scanner agrees on direct rows and falls back on nested/multiline rows.
    let big = format!("{body}\n{}\n", "filler text ".repeat(preview_scan::PARTIAL_THRESHOLD_BYTES / 12 + 1));
    for ((what, anchor, mode), (_, line)) in preview_modes.iter().zip(row_lines.iter()) {
        match (mode.as_ref(), preview_scan::slice_for_preview(&big, Some(anchor))) {
            ("yes", preview_scan::ScanResult::Slice(s)) => {
                assert_eq!(s.target_line, Some(*line), "preview_scan {what} ({anchor})");
            }
            ("fallback", preview_scan::ScanResult::FallbackFull) => {}
            (m, other) => panic!("preview_scan {what} ({anchor}, expected {m}): {other:?}"),
        }
    }
}

#[test]
fn note_title() {
    use marklore_core::outline;
    for row in rows(include_str!("fixtures/rules/note-title.tsv")) {
        let [what, md, title, begins, export_title] = row[..] else { panic!("{row:?}") };
        let (md, title) = (written(md), title.parse::<usize>().ok());
        let doc = Document::open(&md);
        assert_eq!(outline::title_block_index(&doc), title, "{what}");
        assert_eq!(outline::doc_leading_h1(&doc).is_some(), begins == "yes", "{what}");
        let in_outline = outline::extract_outline(&doc).iter().any(|i| i.path.steps.is_empty() && Some(i.path.block) == title);
        assert!(!in_outline, "{what}: the title stands in the outline");

        let exported = |md: &str| {
            export::export_html_document(
                md,
                &export::ExportOptions { name: "file.md".into(), ..Default::default() },
                &mut export::PlainFormulaRenderer,
                &export::NoopHighlighter,
            )
            .unwrap()
            .html
        };
        let titles = |html: &str| html.matches(" class=\"note-title\"").count();
        assert_eq!(titles(&exported(&md)), title.is_some() as usize, "{what}: single export");
        // The title of the front matter shows only above a text that does not begin with one.
        if !md.starts_with("---") {
            let html = exported(&format!("---\ntitle: Front\n---\n\n{md}\n"));
            assert_eq!(html.contains("class=\"fm-title\""), begins == "no", "{what}: title of the front matter in {html}");
        }

        // In one page with others a note has one title, its own or one made for it.
        let note = export_multi::PlannedNote {
            path: Some(PathBuf::from("file.md")),
            title: "file".into(),
            index_label: None,
            depth: 0,
            listed: true,
            inline_markdown: Some(md.clone()),
            folded_headings: Default::default(),
            est_bytes: 0,
        };
        let plan = export_multi::MultiExportPlan {
            note_count: 1,
            items: vec![export_multi::PlanItem::Note(note)],
            ..Default::default()
        };
        let html = export_multi::export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &export_multi::MultiExportOptions {
                title: "Book".into(),
                page_breaks: false,
                paged: false,
                library_roots: Vec::new(),
                image_grants: Default::default(),
                export: Default::default(),
            },
            &mut export::PlainFormulaRenderer,
            &export::NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap()
        .html;
        assert_eq!(titles(&html), 1, "{what}: one page: {html}");
        let made = html.contains(&format!("id=\"n1:title\" class=\"note-title\">{export_title}<"));
        assert_eq!(made, title.is_none(), "{what}: {export_title} in {html}");
    }
}

#[test]
fn html_anchors() {
    use marklore_core::{ctxanchor, htmltarget, preview_scan};
    let filler = "filler text ".repeat(preview_scan::PARTIAL_THRESHOLD_BYTES / 12 + 1);
    let planned = |name: String, path: PathBuf, text: String| {
        export_multi::PlanItem::Note(export_multi::PlannedNote {
            path: Some(path),
            title: name,
            index_label: None,
            depth: 0,
            listed: true,
            inline_markdown: Some(text),
            folded_headings: Default::default(),
            est_bytes: 0,
        })
    };
    let dir = fresh("rule-html-anchors");
    let (src_dir, out_dir) = (dir.join("src"), dir.join("out"));
    fs::create_dir_all(&src_dir).unwrap();
    let (mut notes, mut links) = (Vec::new(), Vec::new());
    // The note, the name a link uses, the `id` of the exported element.
    let mut targets: Vec<(usize, String, String)> = Vec::new();
    let mut old_targets: Vec<(usize, String, String)> = Vec::new();
    let mut none: Vec<(usize, String)> = Vec::new();
    for (ix, row) in rows(include_str!("fixtures/rules/html-anchors.tsv")).enumerate() {
        let [what, md, line, wanted, no, preview, old] = row[..] else { panic!("{row:?}") };
        let (md, line) = (written(md), line.parse::<usize>().unwrap());
        let wanted: Vec<(&str, &str)> = wanted
            .split(' ')
            .filter(|w| *w != "-")
            .map(|w| w.split_once('>').unwrap_or((w, w)))
            .collect();
        let doc = Document::open(&md);
        let taken = ctxanchor::collect_taken_anchor_ids(&doc);
        let places = htmltarget::HtmlTargets::of(&doc);
        let placed = |name: &str| places.iter().find(|(n, _)| *n == name).map(|(_, place)| place.path.block);
        let block = backlinks::block_for_line_col(&doc, &md, line, 1).unwrap();
        let big = format!("{md}\n\n{filler}\n");
        for (name, id) in &wanted {
            assert!(taken.contains(*name), "{what}: {name} is free");
            assert_eq!(placed(name), Some(block), "{what}: the block of {name}");
            assert!(htmltarget::block_has_target(&doc.blocks[block].block), "{what}: no badge for {name}");
            assert!(preview == "full" || htmltarget::html_has_target(&md, name), "{what}: {name} not read");
            match preview_scan::slice_for_preview(&big, Some(name)) {
                preview_scan::ScanResult::Slice(s) => {
                    assert_eq!((preview, s.target_line), ("yes", Some(line)), "{what}: preview of {name}");
                }
                other => assert_eq!((preview, &other), ("full", &preview_scan::ScanResult::FallbackFull), "{what}: {name}"),
            }
            targets.push((ix, name.to_string(), id.to_string()));
            links.push(format!("[l{}](r{ix}.md#{name})", targets.len() - 1));
        }
        if no != "-" {
            assert!(!taken.contains(no), "{what}: {no} is taken");
            assert_eq!(placed(no), None, "{what}: badge for {no}");
            assert_eq!(
                preview_scan::slice_for_preview(&big, Some(no)),
                preview_scan::ScanResult::FallbackFull,
                "{what}: preview of {no}"
            );
            none.push((ix, no.to_string()));
        }
        if old != "-" {
            let (old_name, want_old_id) = old.split_once('>').unwrap_or((old, old));
            assert!(!taken.contains(old_name), "{what}: old {old_name} is taken");
            assert_eq!(placed(old_name), None, "{what}: old {old_name} listed as primary");
            assert_eq!(
                places.by_old_name(old_name).map(|p| p.id.as_str()),
                Some(want_old_id),
                "{what}: old {old_name} id"
            );
            assert_eq!(
                preview_scan::slice_for_preview(&big, Some(old_name)),
                preview_scan::ScanResult::FallbackFull,
                "{what}: preview of old {old_name}"
            );
            let enc = old_name.replace('&', "%26").replace('#', "%23").replace(';', "%3B");
            old_targets.push((ix, old_name.to_string(), want_old_id.to_string()));
            links.push(format!("[ol{}](r{ix}.md#{enc})", old_targets.len() - 1));
        }
        // A note's own links, in its own page.
        let own: String = wanted.iter().map(|(name, _)| format!(" [to {name}](#{name})")).collect();
        let own_old = if old != "-" {
            let (old_name, _) = old.split_once('>').unwrap_or((old, old));
            let enc = old_name.replace('&', "%26").replace('#', "%23").replace(';', "%3B");
            format!(" [to-old](#{enc})")
        } else {
            String::new()
        };
        let html = export::export_html_document(
            &format!("{md}\n\nlinks{own}{own_old}\n"),
            &export::ExportOptions { name: "main.md".into(), ..Default::default() },
            &mut export::PlainFormulaRenderer,
            &export::NoopHighlighter,
        )
        .unwrap()
        .html;
        for (name, id) in &wanted {
            assert_eq!(html.matches(&format!(" id=\"{id}\"")).count(), 1, "{what}: id {id} in {html}");
            assert!(
                html.contains(&format!("<a href=\"#{id}\" rel=\"noreferrer\">to {name}</a>")),
                "{what}: link to {name} in {html}"
            );
        }
        if old != "-" {
            let (old_name, want_old_id) = old.split_once('>').unwrap_or((old, old));
            assert!(
                html.contains(&format!("<a href=\"#{want_old_id}\" rel=\"noreferrer\">to-old</a>")),
                "{what}: old link {old_name} in {html}"
            );
        }
        let path = src_dir.join(format!("r{ix}.md"));
        fs::write(&path, &md).unwrap();
        notes.push(planned(format!("r{ix}"), path, md));
    }
    let links = links.join(" ");
    fs::write(src_dir.join("links.md"), &links).unwrap();
    notes.push(planned("links".into(), src_dir.join("links.md"), links));
    let plan = export_multi::MultiExportPlan { note_count: notes.len(), items: notes, ..Default::default() };
    let opts = export_multi::MultiExportOptions {
        title: "Book".into(),
        page_breaks: false,
        paged: false,
        library_roots: vec![src_dir.clone()],
        image_grants: Default::default(),
        export: Default::default(),
    };

    // All notes in one page: each `id` has its note's number before it.
    let html = export_multi::export_multi_html_document_with_assets(
        &plan,
        &HashMap::new(),
        &opts,
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
        &mut (),
        None,
        |_, _| {},
    )
    .unwrap()
    .html;
    for (n, (ix, name, id)) in targets.iter().enumerate() {
        let id = format!("n{}-{id}", ix + 1);
        assert_eq!(html.matches(&format!(" id=\"{id}\"")).count(), 1, "one page: id {id} in {html}");
        assert!(html.contains(&format!("<a href=\"#{id}\" rel=\"noreferrer\">l{n}</a>")), "one page: r{ix}#{name} in {html}");
    }
    for (n, (ix, old, id)) in old_targets.iter().enumerate() {
        let id = format!("n{}-{id}", ix + 1);
        assert!(html.contains(&format!("<a href=\"#{id}\" rel=\"noreferrer\">ol{n}</a>")), "one page: r{ix}#{old} in {html}");
    }
    for (ix, no) in &none {
        assert!(!html.contains(&format!(" id=\"n{}-{no}\"", ix + 1)), "one page: r{ix}#{no} in {html}");
    }

    // A page for each note.
    export_multi::export_multi_html_folder_with_assets(
        &plan,
        &HashMap::new(),
        &out_dir,
        &opts,
        Some(&src_dir),
        &[],
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
        &mut (),
        None,
        |_, _| {},
    )
    .unwrap();
    let links_html = fs::read_to_string(out_dir.join("links.html")).unwrap();
    for (n, (ix, name, id)) in targets.iter().enumerate() {
        let page = fs::read_to_string(out_dir.join(format!("r{ix}.html"))).unwrap();
        assert_eq!(page.matches(&format!(" id=\"{id}\"")).count(), 1, "folder: id {id} in {page}");
        assert!(
            links_html.contains(&format!("<a href=\"r{ix}.html#{id}\" rel=\"noreferrer\">l{n}</a>")),
            "folder: r{ix}#{name} in {links_html}"
        );
    }
    for (n, (ix, old, id)) in old_targets.iter().enumerate() {
        assert!(
            links_html.contains(&format!("<a href=\"r{ix}.html#{id}\" rel=\"noreferrer\">ol{n}</a>")),
            "folder: r{ix}#{old} in {links_html}"
        );
    }
}

#[test]
fn html_places_table() {
    let format_path = |p: &marklore_core::edit::TextPath| -> String {
        let mut path = p.block.to_string();
        for step in &p.steps {
            path.push_str(&format!("/{step:?}").replace(' ', ""));
        }
        if let Some((row, col)) = p.cell {
            path.push_str(&format!("/Cell({row},{col})"));
        }
        path
    };
    let check_page = |html: &str, what: &str, id: &str, count: usize, footnote: &str| {
        let attr = format!(" id=\"{id}\"");
        assert_eq!(html.matches(&attr).count(), count, "{what}: {id} in {html}");
        if let Some((number, _)) = footnote.split_once(':') {
            let n = number.parse::<usize>().unwrap();
            let items = footnote_items(html, "");
            let item = items[n - 1];
            assert!(item.contains(&attr), "{what}: missing {id} in {item}");
            assert!(item.contains(&format!("href=\"#fnref{n}\"")), "{what}: {item}");
            assert!(html.contains(&format!(" id=\"fnref{n}\"")), "{what}: {html}");
        }
    };
    let dir = fresh("rule-html-places");
    let (src_dir, out_dir) = (dir.join("src"), dir.join("out"));
    fs::create_dir_all(&src_dir).unwrap();
    let mut notes = Vec::new();
    let mut links = Vec::new();
    let mut expected_folder = Vec::new();
    for (ix, row) in rows(include_str!("fixtures/rules/html-places.tsv")).enumerate() {
        let [what, md_raw, target, want_path, want_fn, want_id, entries_raw] = row[..] else {
            panic!("{row:?}");
        };
        let md = written(md_raw);
        let doc = Document::open(&md);
        let headings = slug::HeadingTable::from_doc(&doc);
        let fn_index = footnotes::FootnoteIndex::build(&doc);
        let places = htmltarget::HtmlTargets::of_with_footnotes(&doc, &fn_index);
        let (found, got_fn, got_id) = match places.spot(&headings, target) {
            Some(htmltarget::Spot::Element(p)) => {
                let fp = match &p.footnote {
                    Some((num, inner)) => format!("{num}:{}", format_path(inner)),
                    None => "-".to_string(),
                };
                (format_path(&p.path), fp, p.id.clone())
            }
            other => panic!("{what}: expected element {target}, got {other:?}"),
        };
        assert_eq!(found, want_path, "{what}: window path");
        assert_eq!(got_fn, want_fn, "{what}: footnote place");
        assert_eq!(got_id, want_id, "{what}: export id");
        assert!(marklore_core::ctxanchor::collect_taken_anchor_ids(&doc).contains(target), "{what}");
        let lines = htmltarget::TargetLines::of_with(&doc, &md, &headings, &fn_index);
        let got: Vec<String> = lines
            .targets
            .iter()
            .flat_map(|t| {
                t.target.names().map(|name| {
                    format!(
                        "{name}@{}|{}|{}",
                        t.line,
                        t.heading.as_deref().unwrap_or(""),
                        t.label
                    )
                })
            })
            .collect();
        let want: Vec<&str> = entries_raw.split(';').collect();
        assert_eq!(got, want, "{what}: target lines");

        // Single-page export keeps the element and resolves the target link.
        let single_html = export::export_html_document(
            &format!("{md}\n\n[go](#{target})\n"),
            &export::ExportOptions { name: "main.md".into(), ..Default::default() },
            &mut export::PlainFormulaRenderer,
            &export::NoopHighlighter,
        )
        .unwrap()
        .html;
        let count = want.iter().filter(|s| s.split_once('@').unwrap().0 == want_id).count();
        assert!(count > 0, "{what}: missing expected id");
        check_page(&single_html, what, want_id, count, want_fn);
        assert!(
            single_html.contains(&format!("<a href=\"#{want_id}\" rel=\"noreferrer\">go</a>")),
            "{what}: single export link to {want_id} in {single_html}"
        );

        let path = src_dir.join(format!("p{ix}.md"));
        fs::write(&path, &md).unwrap();
        notes.push(export_multi::PlanItem::Note(export_multi::PlannedNote {
            path: Some(path),
            title: format!("p{ix}"),
            index_label: None,
            depth: 0,
            listed: true,
            inline_markdown: Some(md),
            folded_headings: Default::default(),
            est_bytes: 0,
        }));
        links.push(format!("[l{ix}](p{ix}.md#{target})"));
        expected_folder.push((ix, what, want_id, count, want_fn));
    }
    let links_md = links.join(" ");
    fs::write(src_dir.join("links.md"), &links_md).unwrap();
    notes.push(export_multi::PlanItem::Note(export_multi::PlannedNote {
        path: Some(src_dir.join("links.md")),
        title: "links".into(),
        index_label: None,
        depth: 0,
        listed: true,
        inline_markdown: Some(links_md),
        folded_headings: Default::default(),
        est_bytes: 0,
    }));
    let plan = export_multi::MultiExportPlan {
        note_count: notes.len(),
        items: notes,
        ..Default::default()
    };
    let opts = export_multi::MultiExportOptions {
        title: "Places".into(),
        page_breaks: false,
        paged: false,
        library_roots: vec![src_dir.clone()],
        image_grants: Default::default(),
        export: Default::default(),
    };
    export_multi::export_multi_html_folder_with_assets(
        &plan,
        &HashMap::new(),
        &out_dir,
        &opts,
        Some(&src_dir),
        &[],
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
        &mut (),
        None,
        |_, _| {},
    )
    .unwrap();
    let links_html = fs::read_to_string(out_dir.join("links.html")).unwrap();
    for (ix, what, want_id, count, want_fn) in expected_folder {
        let page = fs::read_to_string(out_dir.join(format!("p{ix}.html"))).unwrap();
        check_page(&page, what, want_id, count, want_fn);
        assert!(
            links_html.contains(&format!("<a href=\"p{ix}.html#{want_id}\" rel=\"noreferrer\">l{ix}</a>")),
            "{what}: folder link to p{ix}.html#{want_id} in {links_html}"
        );
    }
}

/// A heading and an element may have one name: the first of them has it in
/// the note, its export and the index of links alike. A name as earlier
/// versions copied it still leads to its element.
#[test]
fn the_first_of_one_name_has_it() {
    use marklore_core::{htmltarget::{HtmlTargets, Spot}, slug};
    let element = "<a id=\"new\" name=\"old\"></a>x";
    for (md, wanted) in [
        (format!("## Old\n\n{element}\n"), "old"),
        (format!("{element}\n\n## Old\n"), "new"),
    ] {
        let doc = Document::open(&md);
        let headings = slug::HeadingTable::from_doc(&doc);
        let targets = HtmlTargets::of(&doc);
        let first = match targets.spot(&headings, "old") {
            Some(Spot::Heading(h)) => h.id.clone(),
            Some(Spot::Element(place)) => place.id.clone(),
            None => panic!("{md}"),
        };
        assert_eq!(first, wanted, "{md}");
        let html = exported(&format!("{md}\n[go](#old)\n"));
        assert!(html.contains(&format!("<a href=\"#{wanted}\" rel=\"noreferrer\">go</a>")), "{html}");
    }
    let doc = Document::open("<a id=\"a&amp;b\"></a>x\n");
    let targets = HtmlTargets::of(&doc);
    assert_eq!(targets.by_old_name("a&amp;b").map(|place| place.id.as_str()), Some("a&b"));
    assert_eq!(targets.by_old_name("a&b"), None);
}

fn exported(md: &str) -> String {
    export::export_html_document(
        md,
        &export::ExportOptions { name: "main.md".into(), ..Default::default() },
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
    )
    .unwrap()
    .html
}

fn assert_unique_footnote_targets(html: &str, label: &str) {
    let mut backrefs = 0usize;
    let mut rest = html;
    while let Some(at) = rest.find("class=\"footnote-backref\"") {
        let before = &rest[..at];
        let href_at = before
            .rfind("href=\"#")
            .unwrap_or_else(|| panic!("{label}: backref missing href"));
        let id = &before[href_at + "href=\"#".len()..];
        let end = id.find('"').unwrap();
        let target = &id[..end];
        let needle = format!("id=\"{target}\"");
        assert_eq!(
            html.matches(&needle).count(),
            1,
            "{label}: backref target {needle} not unique"
        );
        backrefs += 1;
        rest = &rest[at + "class=\"footnote-backref\"".len()..];
    }
    let mut refs = 0usize;
    let mut rest = html;
    while let Some(at) = rest.find("<sup class=\"footnote-ref\"><a href=\"#") {
        let after = &rest[at + "<sup class=\"footnote-ref\"><a href=\"#".len()..];
        let end = after.find('"').unwrap();
        let target = &after[..end];
        let needle = format!("<li id=\"{target}\"");
        assert_eq!(
            html.matches(&needle).count(),
            1,
            "{label}: ref target {needle} not unique"
        );
        refs += 1;
        rest = &after[end..];
    }
    assert_eq!(refs, backrefs, "{label}: ref count != backref count");
}

#[test]
fn rename_rewrites_all_unique_heading_names_and_ref_links() {
    let base = fresh("rule-rename-heading-names");
    let root = base.join("lib");
    let backups = base.join("backups");
    fs::create_dir_all(&root).unwrap();
    let scope = treeops::LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };

    // 1. Manual rename of `# A ![B](x.png)` rewrites `#a`, `#a-b`, and `#a-bxpng`.
    fs::write(root.join("Pic.md"), "# A ![B](x.png)\n\nBody.\n").unwrap();
    fs::write(root.join("Ref.md"), "[c](Pic.md#a) [e](Pic.md#a-b) [i](Pic.md#a-bxpng)\n").unwrap();
    let plan = treeops::plan_library_rename(&root, &root, "Pic.md", "New", &HashMap::new(), scope).unwrap();
    let _ = treeops::execute_library_rename(&root, scope, &plan, true, &HashMap::new(), &backups, None).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("Ref.md")).unwrap(),
        "[c](New.md#new) [e](New.md#new) [i](New.md#new)\n"
    );

    // 2. Manual rename of `# See [Foo][r]` with `[r]: bar.md` rewrites `#see-foo` and `#see-foor`.
    fs::write(root.join("LinkNote.md"), "# See [Foo][r]\n\n[r]: bar.md\n").unwrap();
    fs::write(root.join("Ref2.md"), "[c](LinkNote.md#see-foo) [i](LinkNote.md#see-foor)\n").unwrap();
    let plan = treeops::plan_library_rename(&root, &root, "LinkNote.md", "Changed", &HashMap::new(), scope).unwrap();
    let _ = treeops::execute_library_rename(&root, scope, &plan, true, &HashMap::new(), &backups, None).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("Ref2.md")).unwrap(),
        "[c](Changed.md#changed) [i](Changed.md#changed)\n"
    );

    // 3. Saved heading rename with ref link and image alt rewrites all previous unique names.
    let saved_path = root.join("Saved.md");
    fs::write(&saved_path, "# After\n\n[r]: bar.md\n").unwrap();
    fs::write(root.join("Ref3.md"), "[c](Saved.md#see-foo) [i](Saved.md#see-foor)\n").unwrap();
    let id = treeops::file_identity(&saved_path);
    let _ = treeops::execute_saved_heading_rename(
        &root,
        &saved_path,
        "After",
        "See [Foo][r]",
        id.as_ref(),
        scope,
        true,
        &HashMap::new(),
        &backups,
        None,
    )
    .unwrap()
    .expect("saved rename");
    assert_eq!(
        fs::read_to_string(root.join("Ref3.md")).unwrap(),
        "[c](After.md#after) [i](After.md#after)\n"
    );
}

#[test]
fn picture_only_leading_h1_counts_as_note_heading() {
    for (name, md, want_title) in [
        ("alt.md", "# ![Logo](logo.png)\n\nBody\n", "Logo"),
        ("empty.md", "# ![](logo.png)\n\nBody\n", "empty"),
    ] {
        let plan = export_multi::MultiExportPlan {
            note_count: 1,
            items: vec![export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(PathBuf::from(format!("/lib/{name}"))),
                title: name.trim_end_matches(".md").into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: Some(md.into()),
                folded_headings: Default::default(),
                est_bytes: 0,
            })],
            ..Default::default()
        };
        let mopts = export_multi::MultiExportOptions {
            title: "Book".into(),
            page_breaks: false,
            paged: false,
            library_roots: Vec::new(),
            image_grants: Default::default(),
            export: Default::default(),
        };
        let multi = export_multi::export_multi_html_document_with_assets(
            &plan, &HashMap::new(), &mopts, &mut export::PlainFormulaRenderer, &export::NoopHighlighter, &mut (), None, |_, _| {},
        ).unwrap().html;
        assert_eq!(multi.matches("<h1 ").count(), 1, "{name}: {multi}");
        assert!(multi.contains("id=\"n1-section\""), "{name}: {multi}");
        assert!(!multi.contains("id=\"n1:title\""), "{name}: {multi}");
        if name == "alt.md" {
            assert!(multi.contains("Logo"), "{name}: {multi}");
        }

        let dir = fresh(&format!("rule-pic-h1-{name}"));
        let (src_dir, out_dir) = (dir.join("src"), dir.join("out"));
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join(name), md).unwrap();
        let fplan = export_multi::MultiExportPlan {
            note_count: 1,
            items: vec![export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(src_dir.join(name)),
                title: name.trim_end_matches(".md").into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: None,
                folded_headings: Default::default(),
                est_bytes: 0,
            })],
            ..Default::default()
        };
        let fopts = export_multi::MultiExportOptions {
            title: "Book".into(),
            page_breaks: false,
            paged: false,
            library_roots: vec![src_dir.clone()],
            image_grants: Default::default(),
            export: Default::default(),
        };
        export_multi::export_multi_html_folder_with_assets(
            &fplan, &HashMap::new(), &out_dir, &fopts, Some(&src_dir), &[], &mut export::PlainFormulaRenderer, &export::NoopHighlighter, &mut (), None, |_, _| {},
        ).unwrap();
        let page = fs::read_to_string(out_dir.join(name.replace(".md", ".html"))).unwrap();
        assert_eq!(page.matches("<h1 ").count(), 1, "{name}: {page}");
        assert!(page.contains("id=\"section\""), "{name}: {page}");
        assert!(!page.contains("id=\"note:title\""), "{name}: {page}");
        assert!(page.contains(&format!("<title>{want_title}</title>")), "{name}: {page}");
    }
}

#[test]
fn footnote_headings_get_no_id_and_lone_cr_quotes_keep_lines() {
    use marklore_core::slug::HeadingTable;
    let fn_md = "## A\n\nBody[^1].\n\n[^1]: Foot\n\n    ## A\n";
    let html = export::export_html_document(
        fn_md,
        &export::ExportOptions { name: "fn.md".into(), ..Default::default() },
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
    )
    .unwrap()
    .html;
    assert_eq!(html.matches("id=\"a\"").count(), 1, "{html}");
    assert!(html.contains("<h2>A</h2>"), "{html}");

    let cr_md = "> Alpha\r> Beta\r> ---\r\r>     ## Fake\r>\r> ## Target\r";
    let table = HeadingTable::from_markdown(cr_md);
    let got: Vec<(&str, u32, u32)> = table.headings().iter().map(|h| (h.id.as_str(), h.line, h.end_line)).collect();
    assert_eq!(got, vec![("alpha-beta", 1, 3), ("target", 7, 7)]);
    let cr_html = export::export_html_document(
        cr_md,
        &export::ExportOptions { name: "cr.md".into(), ..Default::default() },
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
    )
    .unwrap()
    .html;
    assert!(cr_html.contains("id=\"alpha-beta\""), "{cr_html}");
    assert!(cr_html.contains("id=\"target\""), "{cr_html}");
}

#[test]
fn footnote_order() {
    use marklore_core::{doc::Document, footnotes::FootnoteIndex};
    let table = include_str!("fixtures/rules/footnote-order.tsv");
    for row in rows(table) {
        let [what, md_raw, order_raw, body_raw, backrefs_raw, backref_ids_raw] = row[..] else {
            panic!("{row:?}");
        };
        let md = written(md_raw);
        let order: Vec<&str> = order_raw.split(',').collect();
        let body_nums: Vec<usize> = body_raw.split(',').map(|s| s.parse().unwrap()).collect();
        let backrefs: Vec<usize> = backrefs_raw.split(',').map(|s| s.parse().unwrap()).collect();
        let expected_ids: Vec<Vec<&str>> = backref_ids_raw
            .split(';')
            .map(|group| group.split(',').collect())
            .collect();

        let doc = Document::open(&md);
        let idx = FootnoteIndex::build(&doc);
        assert_eq!(idx.entries.len(), order.len(), "{what}: entry count");
        for (k, ((&marker, &bcount), want_ids)) in order
            .iter()
            .zip(backrefs.iter())
            .zip(expected_ids.iter())
            .enumerate()
        {
            let n = k + 1;
            let src = idx.inline_body(n).or_else(|| idx.def_body(n)).unwrap_or("");
            assert!(src.contains(marker), "{what}: fn{n} ({src:?}) missing {marker:?}");
            assert_eq!(idx.entries[k].refs.len(), bcount, "{what}: fn{n} refs");
            assert_eq!(idx.backref_ids(n), *want_ids, "{what}: fn{n} backref_ids");
        }

        // Single-note HTML export matches FootnoteIndex order, body numbers, and backrefs.
        let opts = export::ExportOptions { name: "fn.md".into(), ..Default::default() };
        let html = export::export_html_document(&md, &opts, &mut export::PlainFormulaRenderer, &export::NoopHighlighter)
            .unwrap()
            .html;
        assert_eq!(body_footnote_nums(&html, ""), body_nums, "{what}: export body nums\n{html}");
        let items = footnote_items(&html, "");
        assert_eq!(items.len(), order.len(), "{what}: export item count\n{html}");
        for (k, (&marker, item)) in order.iter().zip(items.iter()).enumerate() {
            assert!(item.contains(marker), "{what}: export fn{} missing {marker:?}: {item}", k + 1);
            for bid in idx.backref_ids(k + 1) {
                assert!(
                    item.contains(&format!("href=\"#{bid}\"")),
                    "{what}: export fn{} missing backref #{bid}: {item}",
                    k + 1
                );
            }
        }
        assert_unique_footnote_targets(&html, &format!("{what} single"));
        if what == "depth_limit_16" {
            assert!(html.contains("^[d17]"), "{what}: expected literal ^[d17]\n{html}");
        }

        // Multi-note HTML export matches FootnoteIndex order, body numbers, and backrefs.
        let plan = export_multi::MultiExportPlan {
            note_count: 1,
            items: vec![export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(PathBuf::from("/lib/fn.md")),
                title: "fn".into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: Some(md),
                folded_headings: Default::default(),
                est_bytes: 0,
            })],
            ..Default::default()
        };
        let mopts = export_multi::MultiExportOptions {
            title: "Book".into(),
            page_breaks: false,
            paged: false,
            library_roots: Vec::new(),
            image_grants: Default::default(),
            export: Default::default(),
        };
        let mhtml = export_multi::export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &mopts,
            &mut export::PlainFormulaRenderer,
            &export::NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap()
        .html;
        assert_eq!(body_footnote_nums(&mhtml, "n1-"), body_nums, "{what}: multi body nums\n{mhtml}");
        let mitems = footnote_items(&mhtml, "n1-");
        assert_eq!(mitems.len(), order.len(), "{what}: multi item count\n{mhtml}");
        for (k, (&marker, item)) in order.iter().zip(mitems.iter()).enumerate() {
            assert!(item.contains(marker), "{what}: multi fn{} missing {marker:?}: {item}", k + 1);
            for bid in idx.backref_ids(k + 1) {
                assert!(
                    item.contains(&format!("href=\"#n1-{bid}\"")),
                    "{what}: multi fn{} missing backref #n1-{bid}: {item}",
                    k + 1
                );
            }
        }
        assert_unique_footnote_targets(&mhtml, &format!("{what} multi"));
    }
}

#[test]
fn footnote_multi_and_folder_two_notes_same_label() {
    let one = "First[^n] and ^[one-inline].\n\n[^n]: note-one\n";
    let two = "Second[^n] and ^[two-inline].\n\n[^n]: note-two\n";

    // Collected multi-note HTML export.
    let plan = export_multi::MultiExportPlan {
        note_count: 2,
        items: vec![
            export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(PathBuf::from("/lib/one.md")),
                title: "one".into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: Some(one.into()),
                folded_headings: Default::default(),
                est_bytes: 0,
            }),
            export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(PathBuf::from("/lib/two.md")),
                title: "two".into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: Some(two.into()),
                folded_headings: Default::default(),
                est_bytes: 0,
            }),
        ],
        ..Default::default()
    };
    let mopts = export_multi::MultiExportOptions {
        title: "Book".into(),
        page_breaks: false,
        paged: false,
        library_roots: Vec::new(),
        image_grants: Default::default(),
        export: Default::default(),
    };
    let mhtml = export_multi::export_multi_html_document_with_assets(
        &plan,
        &HashMap::new(),
        &mopts,
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
        &mut (),
        None,
        |_, _| {},
    )
    .unwrap()
    .html;
    assert_unique_footnote_targets(&mhtml, "collected two notes");
    assert!(mhtml.contains("id=\"n1-fn1\"") && mhtml.contains("id=\"n2-fn1\""), "{mhtml}");
    assert!(mhtml.contains("id=\"n1-fnref1\"") && mhtml.contains("id=\"n2-fnref1\""), "{mhtml}");

    // Folder HTML export.
    let dir = fresh("rule-footnotes-folder");
    let (src_dir, out_dir) = (dir.join("src"), dir.join("out"));
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("one.md"), one).unwrap();
    fs::write(src_dir.join("two.md"), two).unwrap();
    let folder_plan = export_multi::MultiExportPlan {
        note_count: 2,
        items: vec![
            export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(src_dir.join("one.md")),
                title: "one".into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: None,
                folded_headings: Default::default(),
                est_bytes: 0,
            }),
            export_multi::PlanItem::Note(export_multi::PlannedNote {
                path: Some(src_dir.join("two.md")),
                title: "two".into(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: None,
                folded_headings: Default::default(),
                est_bytes: 0,
            }),
        ],
        ..Default::default()
    };
    let fopts = export_multi::MultiExportOptions {
        title: "Book".into(),
        page_breaks: false,
        paged: false,
        library_roots: vec![src_dir.clone()],
        image_grants: Default::default(),
        export: Default::default(),
    };
    export_multi::export_multi_html_folder_with_assets(
        &folder_plan,
        &HashMap::new(),
        &out_dir,
        &fopts,
        Some(&src_dir),
        &[],
        &mut export::PlainFormulaRenderer,
        &export::NoopHighlighter,
        &mut (),
        None,
        |_, _| {},
    )
    .unwrap();
    for name in ["one.html", "two.html"] {
        let html = fs::read_to_string(out_dir.join(name)).unwrap();
        assert_unique_footnote_targets(&html, name);
    }
}

#[test]
fn utf16_offsets() {
    use marklore_core::{preview_scan, utf16};
    let table = include_str!("fixtures/rules/utf16-offsets.tsv");
    for row in rows(table) {
        let [case, kind, text, in_a, in_b, out_a, out_b] = row[..] else {
            panic!("{row:?}");
        };
        let a: usize = in_a.parse().unwrap();
        let b: usize = in_b.parse().unwrap();
        let wa: usize = out_a.parse().unwrap();
        let wb: usize = out_b.parse().unwrap();
        match kind {
            "to16" => assert_eq!(utf16::byte_to_utf16(text, a), wa, "{case}"),
            "from16" => {
                assert_eq!(utf16::utf16_to_byte(text, a), wa, "{case}");
                assert_eq!(backlinks::line_col_byte(text, 1, a + 1), wa, "{case} backlinks");
                assert_eq!(
                    preview_scan::LineStarts::new(text).line_col_byte(text, 1, a + 1),
                    Some(wa),
                    "{case} preview_scan"
                );
            }
            "rfrom16" => {
                let got = utf16::range_from_utf16(text, a..b);
                assert_eq!(got, wa..wb, "{case}");
                let _ = &text[got];
            }
            "rto16" => assert_eq!(utf16::range_to_utf16(text, a..b), wa..wb, "{case}"),
            other => panic!("unknown kind {other} in {case}"),
        }
    }
}

/// Code block body and language without fences or indent, through both the
/// editing path (`codeblock::parse` / `Document`) and the read-only view (`rawview`).
#[test]
fn code_blocks() {
    let table = include_str!("fixtures/rules/code-blocks.tsv");
    for row in rows(table) {
        let [source, lang, text, what] = row[..] else { panic!("{row:?}") };
        let source = written(source);
        let want_lang = (!lang.is_empty()).then_some(lang);
        let want_text = written(text);

        // Editing way in.
        let mut doc = Document::open("");
        doc.blocks = vec![Entry::new(Block::raw(source.clone(), RawKind::Code), None)];
        let p = TextPath::top(0);
        if source.is_empty() {
            assert!(codeblock::parse(&source).is_none(), "{what}");
            assert!(doc.code_at(&p).is_none(), "{what}");
        } else {
            let cb = doc.code_at(&p).unwrap_or_else(|| panic!("{what}: expected code block"));
            assert_eq!((cb.lang(), cb.text.as_str()), (want_lang, want_text.as_str()), "{what}");
            assert_eq!(doc.flat(&p).unwrap().text, want_text, "{what}");
            let shown = doc.code_shown_at(&p).unwrap_or_else(|| panic!("{what}: expected shown code"));
            assert_eq!((shown.lang(), shown.text()), (want_lang, want_text.as_str()), "{what}");
        }

        // Read-only view way in.
        assert_eq!(
            rawview::parse(RawKind::Code, &source),
            rawview::RawView::Code {
                lang: want_lang.map(str::to_string),
                code: want_text.clone(),
            },
            "{what}",
        );
        let texts = rawview::raw_texts_cached(RawKind::Code, &source);
        let slot = texts.get(0).unwrap_or_else(|| panic!("{what}: expected raw text slot"));
        assert_eq!((slot.lang.as_deref(), slot.flat.text.as_str()), (want_lang, want_text.as_str()), "{what}");
    }
}

/// Raw-block judgement (`image_line`, `raw_html_*`, `local_raw`, `cell_path`,
/// `is_folded_away`, `reveal_folds`, `flat`, `is_raw_block_open`) through both
/// uncached `Document` methods and `*_with` backed by a per-block cache.
#[test]
fn raw_blocks() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    let parse_bool = |s: &str, case: &str| match s {
        "true" => true,
        "false" => false,
        other => panic!("{case}: invalid bool {other:?}"),
    };
    let parse_kind = |s: &str, case: &str| match s {
        "html" => RawKind::Html,
        "other" => RawKind::Other,
        "rule" => RawKind::Rule,
        other => panic!("{case}: invalid kind {other:?}"),
    };
    let parse_cell = |s: &str, base: &TextPath, case: &str| {
        if s == "none" {
            None
        } else {
            let (r, c) = s.split_once(',').unwrap_or_else(|| panic!("{case}: invalid cell {s:?}"));
            Some(TextPath {
                cell: Some((r.parse().unwrap(), c.parse().unwrap())),
                ..base.clone()
            })
        }
    };

    let table = include_str!("fixtures/rules/raw-blocks.tsv");
    for row in rows(table) {
        let [
            case,
            kind_s,
            nested_s,
            source_s,
            image_line_s,
            atom_s,
            block_s,
            local_s,
            has_slots_s,
            slot_idx_s,
            slot_exists_s,
            slot_text_s,
            cell_s,
            folded_s,
            reads_s,
            what,
        ] = row[..]
        else {
            panic!("{row:?}");
        };
        let kind = parse_kind(kind_s, case);
        let nested = parse_bool(nested_s, case);
        let source = written(source_s);
        let want_image = parse_bool(image_line_s, case);
        let want_atom = parse_bool(atom_s, case);
        let want_block = parse_bool(block_s, case);
        let want_local = parse_bool(local_s, case);
        let want_has_slots = parse_bool(has_slots_s, case);
        let slot_idx: usize = slot_idx_s.parse().unwrap();
        let want_slot_exists = parse_bool(slot_exists_s, case);
        let want_slot_text = written(slot_text_s);
        let want_folded = parse_bool(folded_s, case);
        let want_reads: usize = reads_s.parse().unwrap();

        let raw = Block::raw(source.clone(), kind);
        let top = if nested { Block::Quote(vec![raw]) } else { raw };
        let mut doc = Document::open("");
        doc.blocks = vec![Entry::new(top, None)];
        let p = if nested {
            TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None }
        } else {
            TextPath::top(0)
        };
        let sp = Document::raw_html_path(&p, slot_idx);
        let want_cell = parse_cell(cell_s, &p, case);

        let cache: RefCell<HashMap<TextPath, Rc<rawview::RawTexts>>> = RefCell::new(HashMap::new());
        let misses = Cell::new(0usize);
        let read = |rp: &TextPath, k: RawKind, src: &str| {
            if let Some(hit) = cache.borrow().get(rp) {
                return Rc::clone(hit);
            }
            misses.set(misses.get() + 1);
            let parsed = Document::read_raw_texts_with_refs(doc.ref_defs_arc(), k, src);
            cache.borrow_mut().insert(rp.clone(), Rc::clone(&parsed));
            parsed
        };

        assert_eq!(doc.is_html_image_line_with(&p, read), want_image, "{case} ({what}): image_line_with");
        assert_eq!(doc.is_html_image_line(&p), want_image, "{case} ({what}): image_line");
        assert_eq!(doc.is_raw_html_atom_with(&p, read), want_atom, "{case} ({what}): atom_with");
        assert_eq!(doc.is_raw_html_atom(&p), want_atom, "{case} ({what}): atom");
        assert_eq!(doc.is_raw_html_block_with(&p, read), want_block, "{case} ({what}): block_with");
        assert_eq!(doc.is_raw_html_block(&p), want_block, "{case} ({what}): block");
        assert_eq!(doc.is_local_raw_block_with(&p, read), want_local, "{case} ({what}): local_with");
        assert_eq!(doc.is_local_raw_block(&p), want_local, "{case} ({what}): local");
        assert_eq!(doc.raw_html_has_text_slots_with(&p, read), want_has_slots, "{case} ({what}): has_slots_with");
        assert_eq!(doc.raw_html_has_text_slots(&p), want_has_slots, "{case} ({what}): has_slots");
        assert_eq!(doc.raw_html_slot_with(&sp, read).is_some(), want_slot_exists, "{case} ({what}): raw_html_slot_with");
        assert_eq!(doc.raw_html_slot(&sp).is_some(), want_slot_exists, "{case} ({what}): raw_html_slot");
        assert_eq!(doc.cell_path_with(&sp, read), want_cell, "{case} ({what}): cell_path_with");
        assert_eq!(doc.cell_path(&sp), want_cell, "{case} ({what}): cell_path");
        assert_eq!(doc.is_folded_away_with(&sp, read), want_folded, "{case} ({what}): is_folded_away_with");
        assert_eq!(doc.is_folded_away(&sp), want_folded, "{case} ({what}): is_folded_away");

        let info_with = doc.raw_html_slot_info_with(&sp, read);
        let info = doc.raw_html_slot_info(&sp);
        assert_eq!(info_with.is_some(), want_slot_exists, "{case} ({what}): raw_html_slot_info_with");
        assert_eq!(info.is_some(), want_slot_exists, "{case} ({what}): raw_html_slot_info");
        assert_eq!(
            info_with.as_ref().map(|(rp, idx, s)| (rp.clone(), *idx, s.flat.text.clone())),
            info.as_ref().map(|(rp, idx, s)| (rp.clone(), *idx, s.flat.text.clone())),
            "{case} ({what}): raw_html_slot_info",
        );
        if want_slot_exists && !want_slot_text.is_empty() {
            assert_eq!(info.as_ref().map(|(_, _, s)| s.flat.text.as_str()), Some(want_slot_text.as_str()), "{case} ({what}): slot text");
            assert_eq!(doc.flat_with(&sp, read).map(|f| f.text), Some(want_slot_text.clone()), "{case} ({what}): flat_with");
            assert_eq!(doc.flat(&sp).map(|f| f.text), Some(want_slot_text.clone()), "{case} ({what}): flat");
        }
        let text_with = doc.raw_text_at_with(&sp, read);
        let text = doc.raw_text_at(&sp);
        assert_eq!(
            text_with.as_ref().and_then(|(_, i, t)| t.get(*i).map(|s| s.flat.text.clone())),
            text.as_ref().and_then(|(_, i, t)| t.get(*i).map(|s| s.flat.text.clone())),
            "{case} ({what}): raw_text_at",
        );
        if !want_slot_text.is_empty() {
            assert_eq!(
                text.as_ref().and_then(|(_, i, t)| t.get(*i).map(|s| s.flat.text.as_str())),
                Some(want_slot_text.as_str()),
                "{case} ({what}): raw_text_at text",
            );
        }
        assert_eq!(misses.get(), want_reads, "{case} ({what}): cache missed {} times, want {want_reads}", misses.get());

        // Each judgement that depends on parsed HTML must read exactly once on a fresh cache
        // (and zero times on a rule block).
        if matches!(case, "html-para" | "rule") {
            let count_one = |f: &dyn Fn(&mut dyn FnMut(&TextPath, RawKind, &str) -> Rc<rawview::RawTexts>)| {
                let calls = Cell::new(0usize);
                let mut reader = |_: &TextPath, k: RawKind, src: &str| {
                    calls.set(calls.get() + 1);
                    Document::read_raw_texts_with_refs(doc.ref_defs_arc(), k, src)
                };
                f(&mut reader);
                assert_eq!(calls.get(), want_reads, "{case}: expected {want_reads} read(s), got {}", calls.get());
            };
            count_one(&|r| { let _ = doc.is_html_image_line_with(&p, r); });
            count_one(&|r| { let _ = doc.raw_html_has_text_slots_with(&p, r); });
            count_one(&|r| { let _ = doc.raw_html_slot_with(&sp, r); });
            count_one(&|r| { let _ = doc.raw_html_slot_info_with(&sp, r); });
            count_one(&|r| { let _ = doc.flat_with(&sp, r); });
        }

        if want_folded {
            let mut d_cached = doc.clone();
            let refs = std::sync::Arc::clone(d_cached.ref_defs_arc());
            let reveal_read = |rp: &TextPath, k: RawKind, src: &str| {
                if let Some(hit) = cache.borrow().get(rp) {
                    return Rc::clone(hit);
                }
                let parsed = Document::read_raw_texts_with_refs(&refs, k, src);
                cache.borrow_mut().insert(rp.clone(), Rc::clone(&parsed));
                parsed
            };
            assert!(d_cached.reveal_folds_with(&sp, reveal_read), "{case} ({what}): reveal_folds_with");
            assert!(!d_cached.is_folded_away_with(&sp, reveal_read), "{case} ({what}): unhidden after reveal_folds_with");

            let mut d_plain = doc.clone();
            assert!(d_plain.reveal_folds(&sp), "{case} ({what}): reveal_folds");
            assert!(!d_plain.is_folded_away(&sp), "{case} ({what}): unhidden after reveal_folds");
        }

        if !nested {
            let mut d_open = doc.clone();
            d_open.set_open_raw_block(Some(p.clone()));
            let want_open = want_local;
            assert_eq!(d_open.is_raw_block_open(&p), want_open, "{case} ({what}): is_raw_block_open");
            assert_eq!(d_open.is_raw_block_open_with(&p, read), want_open, "{case} ({what}): is_raw_block_open_with");
            if want_open {
                assert_eq!(d_open.raw_html_slot_with(&sp, read), None, "{case} ({what}): open slot hidden");
                assert_eq!(d_open.raw_text_at_with(&sp, read).map(|_| ()), None, "{case} ({what}): open text_at hidden");
                assert_eq!(d_open.flat_with(&p, read).map(|f| f.text), Some(source.clone()), "{case} ({what}): open flat");
                assert_eq!(d_open.flat(&p).map(|f| f.text), Some(source), "{case} ({what}): open flat uncached");
            }
        }
    }
}

/// A bar inside a formula parts no cells of a table, and stays a bar wherever
/// it is no table: the note read into blocks, its places in the text, and the
/// exported page.
#[test]
fn table_math_pipes() {
    let table = include_str!("fixtures/rules/table-math-pipes.tsv");
    let opts = export::ExportOptions { name: "main.md".into(), ..Default::default() };
    for row in rows(table) {
        let [kinds, code, md, what] = row[..] else { panic!("{row:?}") };
        let md = written(md);
        let doc = Document::open(&md);
        let got: Vec<&str> = doc
            .blocks
            .iter()
            .map(|e| match &e.block {
                Block::Raw { kind: RawKind::Table, .. } => "table",
                Block::Raw { kind: RawKind::Code, .. } => "code",
                Block::Paragraph(_) => "text",
                Block::List { .. } => "list",
                Block::Quote(_) => "quote",
                other => panic!("{what}: {other:?}"),
            })
            .collect();
        assert_eq!(got.join(" "), kinds, "{what}");
        assert_eq!(doc.save(), md, "{what}");
        for e in &doc.blocks {
            if let Block::Raw { kind: RawKind::Table, source, .. } = &e.block {
                let rawview::RawView::Table(view) = rawview::parse(RawKind::Table, source) else {
                    panic!("{what}: {source}")
                };
                assert_eq!(view.header.len(), 2, "{what}");
            }
        }

        let html = export::export_html_document(&md, &opts, &mut export::PlainFormulaRenderer, &export::NoopHighlighter)
            .unwrap()
            .html;
        let body = &html[html.find("<article").unwrap()..];
        assert_eq!(body.contains("<table"), kinds.contains("table"), "{what}: {body}");
        assert_eq!(body.matches("<th").count(), if kinds.contains("table") { 3 } else { 0 }, "{what}: {body}");
        if code != "-" {
            assert!(body.contains(&format!("<pre><code>{}</code></pre>", written(code))), "{what}: {body}");
        }
    }
}

#[test]
fn path_keys() {
    use marklore_core::paths::{PathKey, path_is_same_or_under, same_file_path};

    let table = include_str!("fixtures/rules/path-keys.tsv");
    for row in rows(table) {
        let [first, second, kind, same, lies_in] = row[..] else { panic!("{row:?}") };
        let cs = match kind {
            "ordinary" => false,
            "case-sensitive" => true,
            other => panic!("unknown folder_kind: {other}"),
        };
        let a = PathKey::with_folder_case(first, |_| cs);
        let b = PathKey::with_folder_case(second, |_| cs);
        assert_eq!(a == b, same == "yes", "{first} vs {second} ({kind})");
        assert_eq!(a.is_same_or_under(&b), lies_in == "yes", "{first} in {second} ({kind})");
    }

    // One folder of the way may tell capitals apart where the folders above it do not.
    let key = |raw| PathKey::with_folder_case(raw, |dir| dir.to_ascii_lowercase().starts_with("d:/lib/cs"));
    assert_eq!(key(r"\\?\D:\LIB\CS\Docs\Note.md").as_str(), "d:/lib/cs/Docs/Note.md");
    assert_eq!(key("d:/lib/cs/docs/note.md").as_str(), "d:/lib/cs/docs/note.md");
    assert_eq!(key(r"D:\Lib\ci\Docs\Note.md"), key(r"d:\lib\ci\docs\note.md"));

    let dir = fresh("rule-path-keys");
    let sub = dir.join("Sub");
    let other = dir.join("Other");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&other).unwrap();
    let note = sub.join("Übung.html");
    fs::write(&note, "<p>open</p>\n").unwrap();

    let detour_note = other.join("..").join("Sub").join("Übung.html");
    assert!(same_file_path(&detour_note, &note));
    assert!(path_is_same_or_under(&detour_note, &sub));
    assert!(!path_is_same_or_under(&detour_note, &dir.join("SubExtra")));
    assert!(export::ExportDestination::capture(&note, std::slice::from_ref(&detour_note)).is_err());

    let unwritten_open = sub.join("Draft.html");
    let detour_unwritten = other.join("..").join("Sub").join("Draft.html");
    assert!(export::ExportDestination::capture(&unwritten_open, &[detour_unwritten]).is_err());

    #[cfg(windows)]
    {
        let lower_non_ascii = sub.join("übung.html");
        assert!(same_file_path(&note, &lower_non_ascii));
        assert!(path_is_same_or_under(&lower_non_ascii, &dir.join("sub")));
        assert!(export::ExportDestination::capture(&lower_non_ascii, std::slice::from_ref(&note)).is_err());
    }

    #[cfg(target_os = "linux")]
    {
        let upper = sub.join("Note.html");
        let lower = sub.join("note.html");
        fs::write(&upper, "upper\n").unwrap();
        fs::write(&lower, "lower\n").unwrap();
        assert!(!same_file_path(&upper, &lower));
        assert!(export::ExportDestination::capture(&lower, &[upper]).is_ok());
    }
}
