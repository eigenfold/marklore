#[cfg(test)]
mod suite {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::{Path, PathBuf};

    use crate::backlinks::same_path as same_path_ci;
    use crate::index_list::{retitle_entry, scan_index};
    use crate::{backups, library};
    use super::super::{fs_io::*, index_text::*, link_rewrite::*, move_undo::*, naming::*, rename::*, unify_repair::*};

    /// Nothing moved, so nothing on disk was looked at.
    fn no_twins() -> CaseTwins {
        CaseTwins::read::<&Path>([])
    }

    fn test_plan_rename(
        root: &Path,
        folder: &Path,
        old_name: &str,
        typed: &str,
        drafts: &HashMap<String, String>,
    ) -> Result<RenamePlan, String> {
        let scope = LinkScope { roots: &[root.to_owned()], excluded: &[] };
        plan_library_rename(root, folder, old_name, typed, drafts, scope)
    }

    fn test_exec_rename(
        root: &Path,
        plan: &RenamePlan,
        update_links: bool,
        drafts: &HashMap<String, String>,
        backups: &Path,
    ) -> Result<OpOutcome, String> {
        let scope = LinkScope { roots: &[root.to_owned()], excluded: &[] };
        match execute_library_rename(root, scope, plan, update_links, drafts, backups, None).map_err(|e| e.to_string())? {
            CommitRenameOutcome::Committed(out) => Ok(out),
            CommitRenameOutcome::LinksChanged(_) => {
                Err("引用链接已变化，请重新确认".to_string())
            }
        }
    }

    fn test_undo(
        batch: &UndoBatch,
        drafts: &HashMap<String, String>,
        backups: &Path,
    ) -> Result<(OpOutcome, Vec<String>), String> {
        undo_last_move_recoverable(&mut batch.clone(), drafts, backups).map_err(|e| e.to_string())
    }

    /// Moves `path` to `held`, then has `create` write its replacement. A
    /// file removed instead may give its number to the replacement (ext4
    /// reuses a freed inode at once) within one timestamp tick, so a
    /// replacement of the same bytes would keep the old identity.
    fn replace_keeping_old(path: &Path, held: &Path, create: impl FnOnce(&Path)) {
        fs::rename(path, held).unwrap();
        create(path);
    }

    #[test]
    fn check_name_matches_electron_rules() {
        assert!(check_name("My Note.md").is_ok());
        assert!(check_name("笔记 1.md").is_ok());
        assert!(check_name("").is_err());
        assert!(check_name(" lead").is_err());
        assert!(check_name("trail ").is_err());
        assert!(check_name("trail.").is_err());
        assert!(check_name(".hidden").is_err());
        assert!(check_name("a/b").is_err());
        assert!(check_name("a\\b").is_err());
        assert!(check_name("a:b").is_err());
        assert!(check_name("a*b").is_err());
        assert!(check_name("a?b").is_err());
        assert!(check_name("a\"b").is_err());
        assert!(check_name("a<b").is_err());
        assert!(check_name("a>b").is_err());
        assert!(check_name("a|b").is_err());
        assert!(check_name("a\x01b").is_err());
        assert!(check_name("CON").is_err());
        assert!(check_name("con.md").is_err());
        assert!(check_name("LPT1.txt").is_err());
        assert!(check_name("com9").is_err());
        assert!(check_name(&"a".repeat(201)).is_err());
        assert!(check_name(&"a".repeat(200)).is_ok());
    }

    #[test]
    fn safe_base_and_note_names_match_electron() {
        assert_eq!(safe_base("a/b:c*d?e\"f<g>h|i\\j", 120), "a／b：c＊d？e＂f＜g＞h｜i＼j");
        assert_eq!(safe_base("...hidden.", 120), "．．．hidden");
        assert_eq!(safe_base("CON", 120), "CON_");
        assert_eq!(safe_base("con.txt", 120), "con_.txt");
        assert_eq!(safe_base("  a   b  ", 120), "a b");
        assert_eq!(numbered_name("Note.md", 2), "Note (2).md");
        assert_eq!(heading_text("Hello ##"), "Hello \\#\\#");
        assert_eq!(heading_text("Hello##"), "Hello##");
        assert_eq!(heading_anchor("Hello <b>World</b>"), "hello-world");

        let lh = leading_heading("---\ntitle: Old\n---\n\n# My **Note**\nBody").unwrap();
        assert_eq!(lh.raw, "My **Note**");
        assert_eq!(lh.title, "My Note");
        assert_eq!(lh.line, 4);

        let updated = set_note_name("---\ntitle: Old\n---\n\n# Old\nBody", Some("New Title"), Some("New Title"), false).unwrap();
        assert!(updated.contains("title: New Title"));
        assert!(updated.contains("# New Title"));
    }

    #[test]
    fn plain_title_reads_headings_as_electron_plain_title() {
        for (raw, want) in [
            (r"==Area== \(x^2\)", "Area x^2"),
            ("Area $x^2$", "Area x^2"),
            ("![Plot](plot.png) Area $x^2$", "Area x^2"),
            ("**Area** $x^2$ and `a*b`", "Area x^2 and a*b"),
            ("See [the *Area*](area.md)", "See the Area"),
            ("Tom &amp; Jerry &copy; \\*", "Tom & Jerry © *"),
            ("***Bold _and_ nested*** ~~gone~~", "Bold and nested gone"),
            ("A <b>bold</b> <!--x--> tag", "A bold tag"),
            ("$$y^2$$ and \\( z \\)", "y^2 and z"),
            ("", ""),
        ] {
            assert_eq!(plain_title(raw), want, "{raw}");
        }
        assert_eq!(leading_heading("# ==Area== \\(x^2\\)\n").unwrap().title, "Area x^2");
    }

    #[test]
    fn rewrite_links_matches_electron_behaviors() {
        let note = concat!(
            "[a](sub/Target%20Note.md#sec)\n",
            "![img](<./sub/Target Note.md>)\n",
            "`[code](sub/Target%20Note.md)`\n",
            "<!-- [c](sub/Target%20Note.md) -->\n",
            "```md\n[fence](sub/Target%20Note.md)\n```\n",
            "[ref]: sub/Target%20Note.md\n",
            "<a href=\"sub/Target%20Note.md\">html</a>\n",
        );
        let moves = vec![(
            "C:\\lib\\sub\\Target Note.md".to_string(),
            "C:\\lib\\other\\Renamed Note.md".to_string(),
        )];
        let anchors = vec![AnchorMove {
            file: "C:\\lib\\other\\Renamed Note.md".to_string(),
            from: "sec".to_string(),
            to: "new-sec".to_string(),
        }];
        let res = rewrite_links(
            note,
            "C:\\lib\\Index.md",
            "C:\\lib\\Index.md",
            &moves,
            &no_twins(),
            &anchors,
        );
        assert_eq!(res.count, 4);
        assert!(res.text.contains("[a](other/Renamed%20Note.md#new-sec)"));
        assert!(res.text.contains("![img](<./other/Renamed Note.md>)"));
        assert!(res.text.contains("`[code](sub/Target%20Note.md)`"));
        assert!(res.text.contains("<!-- [c](sub/Target%20Note.md) -->"));
        assert!(res.text.contains("```md\n[fence](sub/Target%20Note.md)\n```"));
        assert!(res.text.contains("[ref]: other/Renamed%20Note.md"));
        assert!(res.text.contains("<a href=\"other/Renamed%20Note.md\">html</a>"));
    }

    #[test]
    fn a_tag_in_an_angle_destination_is_one_address_and_overlapping_edits_are_refused() {
        // CommonMark reads all of `<…>` after `](` as the address: no tag stands in it.
        let note = "[repair](lost.md) and [x](<a href=\"prefix/../lost.md#frag\">)\n";
        let moves = vec![("C:\\lib\\lost.md".to_string(), "C:\\lib\\sub\\lost.md".to_string())];
        let res = rewrite_links(note, "C:\\lib\\hub.md", "C:\\lib\\hub.md", &moves, &no_twins(), &[]);
        let text = "[repair](sub/lost.md) and [x](<sub/lost.md#frag\">)\n".to_string();
        assert_eq!(res, RewriteResult { text, count: 2 });
        assert_eq!(splice_byte_edits("abcdef", vec![(1, 4, "X".into()), (3, 5, "Y".into())]), None);
        assert_eq!(splice_byte_edits("abcdef", vec![(1, 3, "X".into()), (3, 5, "Y".into())]).as_deref(), Some("aXYf"));
    }

    #[test]
    fn folder_index_ops_match_electron() {
        let idx = "# Folder\n\n- [Alpha](Alpha.md)\n  - [Child](Child.md)\n- [Beta](Beta.md)\n";
        let names = crate::index_list::FolderNames::new(["Alpha.md", "Child.md", "Beta.md", "Sub2.md"]);
        let sub = subtree_in(&scan_index(idx), &names, "Alpha.md");
        assert_eq!(sub.len(), 2);
        assert_eq!(sub[0].name, "Alpha.md");
        assert_eq!(sub[0].parent, None);
        assert_eq!(sub[1].name, "Child.md");
        assert_eq!(sub[1].parent.as_deref(), Some("Alpha.md"));

        let ins = insert_entry_in(idx, &names, "Sub2.md", false, None, Some("Alpha.md")).unwrap();
        assert!(ins.contains("  - [Sub2](Sub2.md)"));

        let rem = remove_entry_in(idx, &names, "Alpha.md").unwrap();
        assert!(!rem.contains("Alpha.md"));
        assert!(rem.contains("- [Child](Child.md)"));

        let lib = Path::new("/lib");
        let ren = rename_in_index(idx, lib, "Alpha.md", "Gamma.md", &no_twins(), Some("Gamma Title")).unwrap();
        assert!(ren.contains("- [Gamma Title](Gamma.md)"));
    }

    #[test]
    fn tree_index_moves_match_electron() {
        use DropPlace::{After, Before, Into};
        let index = "# Section\n\n<!-- Order -->\n\n- [Intro](Intro.md)\n  - [Detail](Detail%20one.md)\n    - [Deeper](深入.md)\n- [Topics](Topics/_目录.md)\n- [Last](Last.md)\n";
        let names = crate::index_list::FolderNames::new([
            "Intro.md", "Detail one.md", "深入.md", "Topics", "Last.md", "New page (2).md", "a.md", "b.md",
        ]);
        let drop = |text, name, target: &str, place| {
            edit_index_text(
                text,
                &names,
                name,
                &IndexEdit::Drop { target: target.into(), place },
                |n| n == "Topics",
            )
        };
        assert_eq!(drop(index, "Intro.md", "Last.md", After).unwrap(),
            "# Section\n\n<!-- Order -->\n\n- [Topics](Topics/_目录.md)\n- [Last](Last.md)\n- [Intro](Intro.md)\n  - [Detail](Detail%20one.md)\n    - [Deeper](深入.md)\n");
        assert!(drop(index, "深入.md", "Intro.md", Before).unwrap().contains(
            "- [Deeper](深入.md)\n- [Intro](Intro.md)\n  - [Detail](Detail%20one.md)\n"));
        assert!(drop(index, "Last.md", "Intro.md", Into).unwrap().contains(
            "    - [Deeper](深入.md)\n  - [Last](Last.md)\n"));
        assert_eq!(drop(index, "Intro.md", "深入.md", Into), None);
        assert_eq!(drop(index, "Intro.md", "Intro.md", After), None);
        assert_eq!(drop(index, "Intro.md", "Topics", Before), None);
        assert_eq!(drop(index, "Topics", "Intro.md", Into), None);
        assert_eq!(drop(index, "Intro.md", "Nope.md", Before), None);
        assert_eq!(drop("\u{feff}1. [a](a.md)\r\n2. [b](b.md)\r\n", "New page (2).md", "a.md", After),
            Some("\u{feff}1. [a](a.md)\r\n2. [New page (2)](New%20page%20%282%29.md)\r\n2. [b](b.md)\r\n".into()));
        assert_eq!(drop("1. [a](a.md)\n2. [b](b.md)\n", "b.md", "a.md", Into),
            // Directly under text a list has to begin with 1, or it is no list.
            Some("1. [a](a.md)\n   1. [b](b.md)\n".into()));
    }

    #[test]
    fn tree_keyboard_edits_match_electron() {
        let index = "- [a](a.md)\n  - [a1](a1.md)\n- [b](b.md)\n  - [b1](b1.md)\n- [c](c.md)\n";
        let names = crate::index_list::FolderNames::new(["a.md", "a1.md", "b.md", "b1.md", "c.md", "Sub", "n.md", "Box", "m.md"]);
        let edit = |name, op| edit_index_text(index, &names, name, &op, |_| false);
        assert_eq!(edit("b.md", IndexEdit::Indent).unwrap(),
            "- [a](a.md)\n  - [a1](a1.md)\n  - [b](b.md)\n    - [b1](b1.md)\n- [c](c.md)\n");
        assert_eq!(edit("a1.md", IndexEdit::Outdent).unwrap(),
            "- [a](a.md)\n- [a1](a1.md)\n- [b](b.md)\n  - [b1](b1.md)\n- [c](c.md)\n");
        assert_eq!(edit("b.md", IndexEdit::Shift { up: true }).unwrap(),
            "- [b](b.md)\n  - [b1](b1.md)\n- [a](a.md)\n  - [a1](a1.md)\n- [c](c.md)\n");
        assert_eq!(edit("a.md", IndexEdit::Indent), None);
        assert_eq!(edit("a1.md", IndexEdit::Indent), None);
        assert_eq!(edit("c.md", IndexEdit::Outdent), None);
        assert_eq!(edit("c.md", IndexEdit::Shift { up: false }), None);
        let folders = "- [Sub](Sub/)\n- [n](n.md)\n- [Box](Box)\n- [m](m.md)\n";
        for name in ["n.md", "Box", "m.md"] {
            assert_eq!(edit_index_text(folders, &names, name, &IndexEdit::Indent, |n| n == "Box"), None);
        }
    }

    #[test]
    fn tree_index_edit_returns_the_written_text_for_reload() {
        let dir = temp_dir("tree-index-reload-text");
        let index = dir.join("SUMMARY.md");
        let before = "\u{feff}- [a](a.md)\r\n- [b](b.md)\r\n";
        let after = "\u{feff}- [a](a.md)\r\n  - [b](b.md)\r\n";
        fs::write(&index, before).unwrap();
        fs::write(dir.join("b.md"), "# b\n").unwrap();
        let (path, text) = edit_tree_index(
            &dir, &dir, "b.md", &IndexEdit::Indent, &HashMap::new(), &dir.join("backups"),
        ).unwrap().unwrap();
        assert_eq!(path, index);
        assert_eq!(fs::read_to_string(&index).unwrap(), after);
        fs::remove_file(index).unwrap();
        let (returned_before, returned_after) = text.unwrap();
        assert_eq!(returned_before, before);
        assert_eq!(returned_after, after);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_note_link_matches_electron() {
        let (md, label) = copy_note_link(Path::new("C:\\Notes\\My (Note).md"));
        assert_eq!(label, "My (Note)");
        assert_eq!(md, "[My (Note)](file:///C:/Notes/My%20%28Note%29.md)");
    }

    #[test]
    fn create_entry_with_template_matches_electron() {
        let dir = std::env::temp_dir().join(format!("marklore-treeops-tpl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let backups = dir.join("_backups");
        let drafts = HashMap::new();
        let now = crate::localtime::LocalTime {
            year: 2026,
            month: 3,
            day: 14,
            hour: 9,
            minute: 5,
            second: 0,
            millisecond: 0,
            offset_minutes: 0,
        };

        let (plain_path, _) =
            create_entry_with_template(&dir, &dir, "Plain", false, None, &drafts, &backups, None)
                .unwrap();
        assert_eq!(fs::read_to_string(&plain_path).unwrap(), "# Plain\n");

        let (templated_path, _) = create_entry_with_template(
            &dir,
            &dir,
            "Ideas #1",
            false,
            None,
            &drafts,
            &backups,
            Some(("title: {title}\ntags: []", now)),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&templated_path).unwrap(),
            "---\ntitle: \"Ideas #1\"\ntags: []\n---\n# Ideas #1\n"
        );

        let (folder_path, _) = create_entry_with_template(
            &dir,
            &dir,
            "Drafts",
            true,
            None,
            &drafts,
            &backups,
            Some(("title: {title}\ntags: []", now)),
        )
        .unwrap();
        assert!(folder_path.is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    fn write_tree(root: &Path, files: &[(&str, &str)]) {
        for (rel, content) in files {
            let full = root.join(rel);
            if rel.ends_with('/') {
                fs::create_dir_all(&full).unwrap();
            } else {
                if let Some(p) = full.parent() {
                    fs::create_dir_all(p).unwrap();
                }
                fs::write(&full, content).unwrap();
            }
        }
    }

    /// The rename seams most tests use; the others do nothing.
    fn hooks<A: FnMut(), B: FnMut(), W: FnMut(usize, &Path)>(
        after_validate: A,
        after_backups: B,
        before_write: W,
    ) -> RenameHooks<A, fn(&Path), fn(&Path), B, W> {
        RenameHooks { after_validate, index_found: |_| {}, after_read: |_| {}, after_backups, before_write }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marklore-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn unify_plan_matches_electron_vectors() {
        type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], bool, Option<&'a str>, &'a [(&'a str, &'a str, Option<&'a str>, Option<&'a str>, Option<(&'a str, &'a str)>, Option<(&'a str, &'a str)>)]);
        let cases: &[Case] = &[
            (
                "heading differs from the file name",
                &[("第一章_集合与映射.md", "# 第一章：集合与映射\n")],
                false,
                None,
                &[("第一章_集合与映射.md", "第一章：集合与映射", Some("第一章：集合与映射.md"), None, None, None)],
            ),
            (
                "named after its heading already",
                &[("第二章 极限.md", "# 第二章 极限\n")],
                false,
                None,
                &[],
            ),
            (
                "letter case only is no change",
                &[("plan.md", "# Plan\n")],
                false,
                None,
                &[],
            ),
            (
                "no heading, no index: the file name",
                &[("无标题.md", "只有正文\n")],
                false,
                None,
                &[("无标题.md", "无标题", None, Some("无标题"), None, None)],
            ),
            (
                "no heading, index entry text",
                &[("_目录.md", "- [第一节 \\[草稿\\]](a.md)\n"), ("a.md", "正文\n")],
                false,
                None,
                &[("a.md", "第一节 [草稿]", Some("第一节 [草稿].md"), Some("第一节 [草稿]"), None, None)],
            ),
            (
                "entry text and front title follow the heading",
                &[("_目录.md", "- [旧的条目](n.md)\n"), ("n.md", "---\ntitle: 旧的标题\n---\n# 新名\n")],
                false,
                None,
                &[("n.md", "新名", Some("新名.md"), None, Some(("旧的条目", "新名")), Some(("旧的标题", "新名")))],
            ),
            (
                "two notes with one name",
                &[("a.md", "# Same\n"), ("b.md", "# Same\n")],
                false,
                None,
                &[
                    ("a.md", "Same", Some("Same.md"), None, None, None),
                    ("b.md", "Same", Some("Same (2).md"), None, None, None),
                ],
            ),
            (
                "numbered form is kept",
                &[("Same.md", "# Same\n"), ("Same (2).md", "# Same\n")],
                false,
                None,
                &[],
            ),
            (
                "forbidden characters in the heading",
                &[("x.md", "# A: B / C?\n")],
                false,
                None,
                &[("x.md", "A: B / C?", Some("A： B ／ C？.md"), None, None, None)],
            ),
            (
                "index, hidden and other files are left out",
                &[
                    ("SUMMARY.md", "# Summary\n"),
                    (".hidden.md", "# Hidden\n"),
                    ("notes.txt", "# Text\n"),
                    ("pic.png", ""),
                    ("k.markdown", "# Kept\n"),
                ],
                false,
                None,
                &[("k.markdown", "Kept", Some("Kept.markdown"), None, None, None)],
            ),
            (
                "only one note",
                &[("a.md", "# A1\n"), ("b.md", "# B1\n")],
                false,
                Some("B.MD"),
                &[("b.md", "B1", Some("B1.md"), None, None, None)],
            ),
            (
                "subfolders with deep",
                &[("a.md", "# A1\n"), ("sub/", ""), ("sub/b.md", "# B1\n")],
                true,
                None,
                &[
                    ("a.md", "A1", Some("A1.md"), None, None, None),
                    ("sub/b.md", "B1", Some("B1.md"), None, None, None),
                ],
            ),
            (
                "subfolders without deep",
                &[("a.md", "# A1\n"), ("sub/", ""), ("sub/b.md", "# B1\n")],
                false,
                None,
                &[("a.md", "A1", Some("A1.md"), None, None, None)],
            ),
            (
                "numbers in names sort by value",
                &[("10.md", "# Same\n"), ("9.md", "# Same\n")],
                false,
                None,
                &[
                    ("9.md", "Same", Some("Same.md"), None, None, None),
                    ("10.md", "Same", Some("Same (2).md"), None, None, None),
                ],
            ),
            (
                "windows line endings and bom",
                &[("x.md", "\u{feff}# Title\r\n\r\nBody\r\n")],
                false,
                None,
                &[("x.md", "Title", Some("Title.md"), None, None, None)],
            ),
        ];

        for (ix, (name, files, deep, only, expected)) in cases.iter().enumerate() {
            let dir = temp_dir(&format!("unify-vec-{ix}"));
            let kb = dir.join("kb");
            fs::create_dir_all(&kb).unwrap();
            write_tree(&kb, files);
            let plan = plan_unify(&kb, &kb, *deep, *only, &HashMap::new()).unwrap();
            let got: Vec<_> = plan
                .notes
                .iter()
                .map(|n| {
                    let rel = n.path.strip_prefix(&kb).unwrap().to_string_lossy().replace('\\', "/");
                    (
                        rel,
                        n.title.clone(),
                        n.to.clone(),
                        n.heading.clone(),
                        n.entry.as_ref().map(|e| (e.from.clone(), e.to.clone())),
                        n.front.as_ref().map(|f| (f.from.clone(), f.to.clone())),
                    )
                })
                .collect();
            let exp: Vec<_> = expected
                .iter()
                .map(|(note, title, to, heading, entry, front)| {
                    (
                        (*note).to_string(),
                        (*title).to_string(),
                        to.map(str::to_string),
                        heading.map(str::to_string),
                        entry.map(|(f, t)| (f.to_string(), t.to_string())),
                        front.map(|(f, t)| (f.to_string(), t.to_string())),
                    )
                })
                .collect();
            assert_eq!(got, exp, "case failed: {name}");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn unify_names_batch_links_and_undo_match_electron() {
        let dir = temp_dir("unify-batch");
        let kb = dir.join("kb");
        let backups = dir.join("backups");
        let files = [
            ("_目录.md", "# 课程笔记\r\n\r\n- [第一章：集合与映射](第一章_集合与映射.md)\r\n  - [1.1 集合 （定义）](1.1%20集合%20（定义）.md)\r\n  - [映射](1.2%20映射.md)\r\n- [第二章 极限](第二章%20极限.md)\r\n- [习题](习题/_目录.md)\r\n"),
            ("第一章_集合与映射.md", "# 第一章：集合与映射\n\n见 [映射](1.2%20映射.md#12-映射) 和 [定义](<1.1 集合 （定义）.md#集合>)\n"),
            ("1.1 集合 （定义）.md", "---\ntitle: 1.1 集合 （定义）\n---\n\n# 1.1 集合 （定义）\n\n回到 [第一章](第一章_集合与映射.md)\n"),
            ("1.2 映射.md", "---\ntitle: 1.2 映射\n---\n# 1.2 映射\n\n[本页顶部](#12-映射)\n\n## 定义\n"),
            ("第二章 极限.md", "# 第二章 极限\n\n[第一章](第一章_集合与映射.md#第一章集合与映射) [映射](1.2%20映射.md \"映射\")\n"),
            ("习题/_目录.md", "- [习题一](习题一.md)\n"),
            ("习题/习题一.md", "[映射](../1.2%20映射.md#12-映射) [定义](../1.2%20映射.md#定义) [ch2](../%E7%AC%AC%E4%BA%8C%E7%AB%A0%20%E6%9E%81%E9%99%90.md)\n"),
            ("无标题.md", "只有正文\n"),
        ];
        write_tree(&kb, &files);

        let drafts = HashMap::new();
        let plan = plan_unify(&kb, &kb, true, None, &drafts).unwrap();
        let mut names: Vec<_> = plan.notes.iter().map(|n| n.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["1.2 映射.md", "习题一.md", "无标题.md", "第一章_集合与映射.md"]);

        let shown_key = unify_key(&plan.notes);
        let (outcome, changed) =
            execute_unify_with_undo(&kb, &kb, true, None, Some(&shown_key), &drafts, &backups, None).unwrap();
        assert_eq!(changed, 4);
        assert!(outcome.failed.is_empty());

        let idx = fs::read_to_string(kb.join("_目录.md")).unwrap();
        assert!(idx.contains("- [第一章：集合与映射](第一章：集合与映射.md)\r\n  - [1.1 集合 （定义）](1.1%20集合%20（定义）.md)\r\n  - [1.2 映射](1.2%20映射.md)"));
        assert_eq!(fs::read_to_string(kb.join("无标题.md")).unwrap(), "# 无标题\n\n只有正文\n");
        assert!(fs::read_to_string(kb.join("习题/习题一.md")).unwrap().starts_with("# 习题一\n\n[映射]"));
        assert!(fs::read_to_string(kb.join("第二章 极限.md")).unwrap().contains("(第一章：集合与映射.md#第一章集合与映射)"));
        assert!(fs::read_to_string(kb.join("1.1 集合 （定义）.md")).unwrap().contains("[第一章](第一章：集合与映射.md)"));

        // Run again: nothing left to unify.
        let second = plan_unify(&kb, &kb, true, None, &drafts).unwrap();
        assert!(second.notes.is_empty());

        // Drafts are skipped and named.
        let mut draft_map = HashMap::new();
        draft_map.insert(path_key(&kb.join("无标题.md").to_string_lossy()), "draft".into());
        let skipped = plan_unify(&kb, &kb, false, None, &draft_map).unwrap();
        assert_eq!(skipped.skipped.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["无标题.md"]);

        // Undo in one step restores all original bytes.
        let batch = outcome.undo.unwrap();
        assert_eq!(batch.detail(), "统一了“kb”中的名字");
        assert_eq!(UndoBatch::parse(&batch.serialize()), Some(batch.clone()));
        let (_, skipped_undo) = test_undo(&batch, &drafts, &backups).unwrap();
        assert!(skipped_undo.is_empty());
        for (rel, orig) in &files {
            assert_eq!(fs::read_to_string(kb.join(rel)).unwrap(), *orig, "after undo: {rel}");
        }

        // Expect mismatch error when folder changed after plan.
        let p0 = plan_unify(&kb, &kb, false, None, &drafts).unwrap();
        let k0 = unify_key(&p0.notes);
        fs::write(kb.join("第二章 极限.md"), "# 第二章：极限\n").unwrap();
        let err = execute_unify_with_undo(&kb, &kb, false, None, Some(&k0), &drafts, &backups, None).unwrap_err();
        assert_eq!(err.to_string(), "文件夹在检查后有变化，请重新统一名字");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn checkable_and_remove_entries_match_electron_vectors() {
        let text = "- [a](a.md)\n- [Sub](Sub/)\n- [Box](Box)\n- [pic](pic.png)\n- [deep](deep/x.md)\n- [up](../up.md)\n- [web](https://example.com/a.md)\n- [again](A.md)\n- [deep pic](deep/p.png)\n- [index](T/_目录.md)\n";
        let got = checkable_entries(text, "C:/kb/notes/_目录.md");
        let summary: Vec<_> = got
            .iter()
            .map(|e| (e.line + 1, e.name.as_deref(), e.target.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (1, Some("a.md"), "C:/kb/notes/a.md"),
                (2, Some("Sub"), "C:/kb/notes/Sub"),
                (3, Some("Box"), "C:/kb/notes/Box"),
                (5, None, "C:/kb/notes/deep/x.md"),
                (6, None, "C:/kb/up.md"),
                (8, Some("A.md"), "C:/kb/notes/A.md"),
                (10, Some("T"), "C:/kb/notes/T/_目录.md"),
            ]
        );

        let enc = checkable_entries(
            "- [a](<My page.md>)\n- [b](My%20page.md)\n- [c](%E8%AE%A1%E5%88%92.md#x)\n",
            "C:/kb/_目录.md",
        );
        let enc_sum: Vec<_> = enc
            .iter()
            .map(|e| (e.line + 1, e.name.as_deref(), e.target.as_str()))
            .collect();
        assert_eq!(
            enc_sum,
            vec![
                (1, Some("My page.md"), "C:/kb/My page.md"),
                (3, Some("计划.md"), "C:/kb/计划.md"),
            ]
        );

        assert_eq!(
            remove_entries_to("- [a](a.md)\n  - [b](b.md)\n- [c](c.md)\n", "C:/kb/_目录.md", "c:\\KB\\a.md").as_deref(),
            Some("- [b](b.md)\n- [c](c.md)\n")
        );
        assert_eq!(
            remove_entries_to(
                "- [a](a.md)\n- [x](x.md)\n- [a again](./a.md)\n- [A](./A.md)\n",
                "C:/kb/_目录.md",
                "C:/kb/a.md"
            )
            .as_deref(),
            Some("- [x](x.md)\n- [A](./A.md)\n")
        );
        assert_eq!(
            remove_entries_to("- [a](a.md)\n- [d](deep/d.md)\n", "C:/kb/_目录.md", "C:/kb/deep/d.md").as_deref(),
            Some("- [a](a.md)\n")
        );
        assert_eq!(
            remove_entries_to("- [a](a.md)\n", "C:/kb/_目录.md", "C:/kb/z.md"),
            None
        );
    }

    /// An entry means the file its folder lists, in other letter case only
    /// while no other file differs from it so; one that means none is known by
    /// its own spelling.
    #[test]
    fn a_missing_entry_is_told_from_one_in_other_letter_case() {
        let dir = temp_dir("missing-other-case").canonicalize().unwrap();
        let index = dir.join("_目录.md");
        let missing = |text: &str| -> Vec<(String, PathBuf)> {
            let links = library::index_links(&dir, &index, text);
            let found = missing_index_entries(&dir, &index, text);
            let gone: Vec<_> = links.into_iter().filter(|link| link.present == Some(false)).map(|link| link.target).collect();
            assert_eq!(gone, found.iter().map(|entry| entry.target.clone()).collect::<Vec<_>>());
            found.into_iter().map(|entry| (entry.title, entry.target)).collect()
        };
        fs::write(dir.join("A.md"), "x\n").unwrap();
        fs::create_dir(dir.join("Sub")).unwrap();
        fs::write(dir.join("Sub").join("D.md"), "x\n").unwrap();
        assert!(missing("- [a](a.md)\n- [sub](sub/)\n- [d](Sub/d.md)\n").is_empty());

        let both = "- [b](b.md)\n- [B](B.md)\n- [A](A.md)\n";
        assert_eq!(missing(both), [("b".to_string(), dir.join("b.md")), ("B".to_string(), dir.join("B.md"))]);
        let page = index.to_string_lossy();
        assert_eq!(
            remove_entries_to(both, &page, &dir.join("b.md").to_string_lossy()).as_deref(),
            Some("- [B](B.md)\n- [A](A.md)\n")
        );
        assert_eq!(
            relocate_index_text(both, &index, &dir.join("b.md").to_string_lossy(), &dir.join("A.md")).as_deref(),
            Some("- [A](A.md)\n- [B](B.md)\n- [A](A.md)\n")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unchecked_indexes_are_distinct_across_rename_move_and_unify() {
        let dir = temp_dir("unchecked-indexes");
        let kb = dir.join("kb");
        let backups = dir.join("backups");
        write_tree(&kb, &[
            ("A/SUMMARY.md", "# A\0"),
            ("B/SUMMARY.md", "# B\0"),
            ("Old.md", "# Old\rBody\r"),
            ("Dest/", ""),
        ]);
        let kb = kb.canonicalize().unwrap();
        let drafts = HashMap::new();
        let names = [Path::new("A").join("SUMMARY.md"), Path::new("B").join("SUMMARY.md")]
            .map(|p| p.display().to_string());
        let plan = test_plan_rename(&kb, &kb, "Old.md", "New", &drafts).unwrap();
        let renamed = test_exec_rename(&kb, &plan, true, &drafts, &backups).unwrap();
        assert_eq!(renamed.unchecked, names);
        assert_eq!(fs::read(kb.join("New.md")).unwrap(), b"# New\rBody\r");
        let scope = LinkScope { roots: &[kb.clone()], excluded: &[] };
        let plan = plan_library_move(&kb, &kb.join("New.md"), &kb.join("Dest"), &drafts, scope).unwrap();
        let moved = execute_library_move_with_undo(scope, &plan, false, true, &drafts, &backups, None).unwrap();
        assert_eq!(moved.unchecked, names);
        let unify = || execute_unify_with_undo(&kb, &kb, true, None, None, &drafts, &backups, None).unwrap();
        let (nothing, count) = unify();
        assert_eq!(count, 0);
        assert_eq!(nothing.unchecked, names);
        fs::write(kb.join("Dest/New.md"), "# Next\rBody\r").unwrap();
        let (changed, count) = unify();
        assert_eq!(count, 1);
        assert_eq!(changed.unchecked, names);
        assert_eq!(fs::read(kb.join("Dest/Next.md")).unwrap(), b"# Next\rBody\r");
        fs::write(kb.join("Bad.md"), b"\xff\xfe").unwrap();
        let bad = plan_unify(&kb, &kb, false, Some("Bad.md"), &drafts).unwrap();
        assert!(bad.notes.is_empty());
        assert_eq!(bad.unchecked, [kb.join("Bad.md")]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rename_keeps_the_mark_and_ignores_fenced_links() {
        let dir = temp_dir("marked-links");
        let kb = dir.join("kb");
        write_tree(&kb, &[
            ("Old.md", "# Old\n"),
            ("Ref.md", "\u{feff}[ref]: Old.md\r\n"),
            ("Code.md", "\u{feff}~~~\r[x](Old.md)\r~~~\r[x](Old.md)\r"),
        ]);
        let drafts = HashMap::new();
        let plan = test_plan_rename(&kb, &kb, "Old.md", "New", &drafts).unwrap();
        test_exec_rename(&kb, &plan, true, &drafts, &dir.join("backups")).unwrap();
        assert_eq!(fs::read_to_string(kb.join("Ref.md")).unwrap(), "\u{feff}[ref]: New.md\r\n");
        assert_eq!(fs::read_to_string(kb.join("Code.md")).unwrap(), "\u{feff}~~~\r[x](Old.md)\r~~~\r[x](New.md)\r");
        let index = "---\rtitle: T\r---\r# Here\r- [one](One.md)\r- [two](Two.md)\r";
        assert_eq!(leading_heading(index).unwrap().title, "Here");
        assert_eq!(front_title(index).unwrap().value, "T");
        let scan = scan_index(index);
        assert_eq!(scan.entries.len(), 2);
        assert_eq!(scan.entries[1].line, 5);
        assert_eq!(retitle_entry(index, 1, "next").unwrap().text,
            "---\rtitle: T\r---\r# Here\r- [one](One.md)\r- [next](Two.md)\r");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_rename_text_precedes_all_backups_and_moves() {
        let dir = temp_dir("invalid-rewrite");
        let kb = dir.join("kb");
        let backups = dir.join("backups");
        write_tree(&kb, &[("Old.md", "# Old\n"), ("Ref.md", "[x](Old.md)\n")]);
        let drafts = HashMap::new();
        let plan = test_plan_rename(&kb, &kb, "Old.md", "Ne\0w", &drafts).unwrap();
        assert!(test_exec_rename(&kb, &plan, true, &drafts, &backups).is_err());
        assert!(!backups.exists());
        assert!(!plan.target.exists());
        assert_eq!(fs::read(kb.join("Old.md")).unwrap(), b"# Old\n");
        assert_eq!(fs::read(kb.join("Ref.md")).unwrap(), b"[x](Old.md)\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unify_retitles_only_the_first_entry_and_preserves_utf8_bom_crlf() {
        let dir = temp_dir("unify-retitle-utf8-bom");
        let kb = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir(&kb).unwrap();
        let with_bom = |text: &str| {
            [0xef, 0xbb, 0xbf].into_iter().chain(text.bytes()).collect::<Vec<_>>()
        };
        let utf16 = |text: &str| {
            [0xff, 0xfe].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect::<Vec<_>>()
        };
        let note = kb.join("Élan.md");
        let index = kb.join("_目录.md");
        let legacy = kb.join("Legacy.md");
        let note_before = with_bom("---\r\ntitle: Old\r\n---\r\n\r\n# Élan\r\n\r\nBody  \r\n");
        let index_before = with_bom("- [Old](Élan.md)\r\n- [Duplicate](Élan.md#heading)\r\n");
        let legacy_before = utf16("# Legacy\r\n\r\nSee [Élan](Élan.md)\r\n");
        fs::write(&note, &note_before).unwrap();
        fs::write(&index, &index_before).unwrap();
        fs::write(&legacy, &legacy_before).unwrap();

        let (outcome, changed) =
            execute_unify_with_undo(&kb, &kb, true, Some("élan.md"), None, &HashMap::new(), &backups, None).unwrap();
        assert_eq!(changed, 1);
        assert_eq!(fs::read(&note).unwrap(), with_bom("---\r\ntitle: Élan\r\n---\r\n\r\n# Élan\r\n\r\nBody  \r\n"));
        assert_eq!(fs::read(&index).unwrap(), with_bom("- [Élan](Élan.md)\r\n- [Duplicate](Élan.md#heading)\r\n"));
        assert_eq!(fs::read(&legacy).unwrap(), legacy_before);
        assert!(outcome.unchecked.is_empty());
        test_undo(&outcome.undo.unwrap(), &HashMap::new(), &backups).unwrap();
        assert_eq!(fs::read(&note).unwrap(), note_before);
        assert_eq!(fs::read(&index).unwrap(), index_before);

        // Renaming reports an unreadable UTF-16LE note in `unchecked`, never a non-note or preview.
        fs::write(kb.join("pic.png"), b"\x89PNG\r\n\x1a\n\0").unwrap();
        let plan = test_plan_rename(&kb, &kb, "Élan.md", "NewName", &HashMap::new()).unwrap();
        assert!(!plan.affected.iter().any(|a| a.name == "Legacy.md"));
        let renamed = test_exec_rename(&kb, &plan, true, &HashMap::new(), &backups).unwrap();
        assert_eq!(renamed.unchecked, vec!["Legacy.md"]);
        assert_eq!(fs::read(&legacy).unwrap(), legacy_before);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unlisted_notes_and_index_repair_match_electron() {
        let dir = temp_dir("index-repair");
        let kb = dir.join("kb");
        let backups = dir.join("backups");
        write_tree(
            &kb,
            &[
                ("_目录.md", "- [存在](exist.md)\n- [缺失](missing.md)\n  - [子页](sub.md)\n- [同名](other.md)\n"),
                ("exist.md", "# 存在\n"),
                ("sub.md", "# 子页\n"),
                ("unlisted.md", "# 未列入\n"),
                ("sub/other.md", "# 同名\n"),
            ],
        );
        let idx_path = kb.join("_目录.md");
        let idx_text = fs::read_to_string(&idx_path).unwrap();

        let unlisted = unlisted_notes(&kb, &idx_text);
        assert_eq!(unlisted, vec![kb.join("unlisted.md")]);

        let missing = missing_index_entries(&kb, &idx_path, &idx_text);
        assert_eq!(missing.len(), 2);
        assert_eq!(missing[0].name, "missing.md");
        assert_eq!(missing[1].name, "other.md");

        let cands_missing = index_repair_candidates(&kb, &idx_path, &idx_text, &missing[0].target);
        assert_eq!(cands_missing.len(), 1);
        assert_eq!(cands_missing[0].name, "unlisted.md");
        assert_eq!(cands_missing[0].reason, IndexRepairReason::Unlisted);

        let cands_other = index_repair_candidates(&kb, &idx_path, &idx_text, &missing[1].target);
        assert_eq!(cands_other[0].rel, "sub/other.md");
        assert_eq!(cands_other[0].reason, IndexRepairReason::SameName);

        // Relocate missing.md to unlisted.md (in same folder).
        let (out, msg) = apply_index_repair(
            std::slice::from_ref(&kb),
            &idx_path,
            &missing[0].href,
            &IndexRepairAction::Relocate(kb.join("unlisted.md")),
            &HashMap::new(),
            &backups,
            None,
        )
        .unwrap();
        assert_eq!(msg, "链接已改为指向“unlisted.md”");
        let after_reloc = fs::read_to_string(&idx_path).unwrap();
        assert!(after_reloc.contains("- [缺失](unlisted.md)"));

        // Undo restores original index.
        let batch = out.undo.unwrap();
        assert_eq!(batch.detail(), "修复了“_目录.md”中指向“missing.md”的链接");
        test_undo(&batch, &HashMap::new(), &backups).unwrap();
        assert_eq!(fs::read_to_string(&idx_path).unwrap(), idx_text);

        // Remove missing.md promotes sub.md up a level.
        let (_, msg_rm) = apply_index_repair(
            std::slice::from_ref(&kb),
            &idx_path,
            &missing[0].href,
            &IndexRepairAction::Remove,
            &HashMap::new(),
            &backups,
            None,
        )
        .unwrap();
        assert_eq!(msg_rm, "已移除指向“missing.md”的链接");
        assert_eq!(
            fs::read_to_string(&idx_path).unwrap(),
            "- [存在](exist.md)\n- [子页](sub.md)\n- [同名](other.md)\n"
        );

        // Create missing note.
        let (created, msg_cr) = apply_index_repair(
            std::slice::from_ref(&kb),
            &idx_path,
            "missing.md",
            &IndexRepairAction::Create,
            &HashMap::new(),
            &backups,
            None,
        )
        .unwrap();
        assert_eq!(msg_cr, "已新建“missing.md”");
        let created_path = kb.join("missing.md");
        assert_eq!(fs::read_to_string(&created_path).unwrap(), "# missing\n");
        let undo = UndoBatch::parse(&created.undo.unwrap().serialize()).unwrap();
        fs::write(&created_path, "# edited\n").unwrap();
        let (_, skipped) = test_undo(&undo, &HashMap::new(), &backups).unwrap();
        assert_eq!(skipped, ["missing.md"]);
        assert_eq!(fs::read_to_string(&created_path).unwrap(), "# edited\n");
        let (created2, _) = apply_index_repair(
            std::slice::from_ref(&kb),
            &idx_path,
            "missing2.md",
            &IndexRepairAction::Create,
            &HashMap::new(),
            &backups,
            None,
        )
        .unwrap();
        let created_path2 = kb.join("missing2.md");
        let undo2 = UndoBatch::parse(&created2.undo.unwrap().serialize()).unwrap();
        let (undone2, skipped2) = test_undo(&undo2, &HashMap::new(), &backups).unwrap();
        assert!(skipped2.is_empty());
        assert!(created_path2.exists(), "identity-checked recycle must fail safe and leave file");
        assert!(!undone2.notices.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_single_child_name_and_path_reject_escape_and_drive_relative() {
        for bad in [
            "C:evil.md",
            "c:a.md",
            "..",
            ".",
            "../x.md",
            "a/b.md",
            "a\\b.md",
            ".hidden.md",
            "CON.md",
            "foo.",
            "foo ",
            "",
        ] {
            assert!(validate_single_child_name(bad).is_err(), "expected err for {bad:?}");
        }
        assert!(validate_single_child_name("Note.md").is_ok());
        assert!(validate_single_child_name("笔记 1.md").is_ok());

        let dir = std::env::temp_dir().join(format!("marklore-ixfix-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let sub = root.join("sub");
        let outside = dir.join("outside");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let decoded_drive = crate::images::percent_decode("C%3Aevil.md");
        assert!(validated_child_path(&root, &sub, &decoded_drive).is_err());
        assert!(validated_child_path(&root, &sub, "..").is_err());
        assert!(validated_child_path(&root, &outside, "Note.md").is_err());

        let ok_path = validated_child_path(&root, &sub, "Note.md").unwrap();
        assert_eq!(ok_path.file_name().unwrap(), "Note.md");
        assert!(is_under(
            &ok_path.parent().unwrap().to_string_lossy(),
            &root.canonicalize().unwrap().to_string_lossy()
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_file_atomic_no_replace_never_overwrites_existing() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix-atom-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let dest = dir.join("Topic.md");
        create_file_atomic_no_replace(&dest, b"# Topic\n").unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "# Topic\n");

        let err = create_file_atomic_no_replace(&dest, b"# Overwritten\n").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&dest).unwrap(), "# Topic\n");

        let left_tmp = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!left_tmp);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trash_file_only_rejects_escape_and_never_touches_index_files() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix-trash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let outside = dir.join("outside.md");
        fs::create_dir_all(&root).unwrap();
        fs::write(&outside, "# Outside\n").unwrap();
        let idx_zh = root.join("_目录.md");
        let idx_en = root.join("SUMMARY.md");
        let page = root.join("New.md");
        fs::write(&idx_zh, "- [New](New.md)\n").unwrap();
        fs::write(&idx_en, "- [New](New.md)\n").unwrap();
        fs::write(&page, "# New\n").unwrap();

        let outside_id = file_identity(&outside).unwrap();
        let page_id = file_identity(&page).unwrap();
        assert!(matches!(
            recycle_file_matching_identity(Some(&root), &outside, &outside_id, b"# Outside\n"),
            Err(RecycleCheckedError::Failed(_))
        ));
        assert!(matches!(
            recycle_file_matching_identity(Some(&root), &root, &page_id, b""),
            Err(RecycleCheckedError::Failed(_))
        ));
        let _ = recycle_file_matching_identity(Some(&root), &page, &page_id, b"# New\n");
        assert_eq!(fs::read_to_string(&idx_zh).unwrap(), "- [New](New.md)\n");
        assert_eq!(fs::read_to_string(&idx_en).unwrap(), "- [New](New.md)\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relocate_path_refuses_to_overwrite_existing_file() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix2-noreplace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let src = dir.join("A.md");
        let dst = dir.join("B.md");
        fs::write(&src, "# A\n").unwrap();
        fs::write(&dst, "# Existing B\n").unwrap();

        let err = relocate_path_checked(&src, &dst, None).unwrap_err();
        assert!(err.contains("B.md") && err.contains("未覆盖"), "unexpected err: {err}");
        assert_eq!(fs::read_to_string(&src).unwrap(), "# A\n");
        assert_eq!(fs::read_to_string(&dst).unwrap(), "# Existing B\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_identity_distinguishes_recreated_file() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix2-fid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let path = dir.join("New.md");
        let id1 = create_file_atomic_no_replace_with_id(&path, b"# New\n").unwrap();
        assert_eq!(file_identity(&path), Some(id1.clone()));

        let mut id2 = None;
        replace_keeping_old(&path, &dir.join("held.md"), |p| {
            id2 = Some(create_file_atomic_no_replace_with_id(p, b"# New\n").unwrap());
        });
        assert_ne!(Some(id1), id2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_in_index_and_retitle_preserve_mixed_line_endings() {
        let src = "\u{feff}# Index\r\n\nProse line\n- [A](A.md)\r\n- [B](B.md)\n";
        let lib = Path::new("/lib");
        let renamed = rename_in_index(src, lib, "A.md", "A2.md", &no_twins(), Some("Title Two")).unwrap();
        assert_eq!(
            renamed,
            "\u{feff}# Index\r\n\nProse line\n- [Title Two](A2.md)\r\n- [B](B.md)\n"
        );
        let renamed_default = rename_in_index(src, lib, "A.md", "A2.md", &no_twins(), None).unwrap();
        assert_eq!(
            renamed_default,
            "\u{feff}# Index\r\n\nProse line\n- [A2](A2.md)\r\n- [B](B.md)\n"
        );
        let retitled = retitle_entry(src, 1, "B2").unwrap().text;
        assert_eq!(
            retitled,
            "\u{feff}# Index\r\n\nProse line\n- [A](A.md)\r\n- [B2](B.md)\n"
        );
    }

    #[test]
    fn rename_effect_is_independent_of_backlink_writes() {
        let rows = include_str!("../../tests/fixtures/rules/title-renames.tsv");
        for row in rows.lines().skip(1) {
            let fields: Vec<_> = row.split('\t').collect();
            let [case, source, heading, index_label, typed, index_state, blocked, file, title, applied] = fields[..] else { panic!("{row}") };
            for from in ["page", "tree"] {
                let dir = crate::paths::canonical_temp_dir().join(format!("marklore-rename-effect-{case}-{}", std::process::id()));
                let _ = fs::remove_dir_all(&dir);
                let root = dir.join("kb");
                let copies = dir.join("copies");
                fs::create_dir_all(&root).unwrap();
                let note = if heading == "-" { "text\n".to_string() } else { format!("# {heading}\n") };
                fs::write(root.join(source), &note).unwrap();
                let page = format!("- [{index_label}]({source})\n");
                let index_path = root.join("_目录.md");
                match index_state {
                    "invalid-utf8" => fs::write(&index_path, b"\xff\xfe").unwrap(),
                    "missing" => {}
                    _ => fs::write(&index_path, &page).unwrap(),
                }
                fs::write(root.join("Linker.md"), format!("[link]({source})\n")).unwrap();
                if blocked != "-" {
                    // Backups stand under the name after the move.
                    let path = root.join(blocked);
                    let before = fs::read(&path).unwrap_or_else(|_| fs::read(root.join(source)).unwrap());
                    fs::create_dir_all(backups::backup_path(&copies, &path, &before)).unwrap();
                }
                let mut drafts = HashMap::new();
                let is_draft = matches!(index_state, "draft-ok" | "draft-conflict");
                if is_draft {
                    drafts.insert(path_key(&index_path.to_string_lossy()), format!("{page}- [Extra](Extra.md)\n"));
                }
                let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
                let plan = if from == "tree" {
                    test_plan_rename(&root, &root, source, typed, &drafts).unwrap()
                } else {
                    let origin_text = drafts
                        .get(&path_key(&index_path.to_string_lossy()))
                        .cloned()
                        .unwrap_or_else(|| page.clone());
                    let origin = IndexOrigin {
                        page: index_path.clone(),
                        scan: std::sync::Arc::new(scan_index(&origin_text)),
                        entry: 0,
                    };
                    plan_index_rename(&root, &root, source, typed, &drafts, scope, origin).unwrap()
                };
                let out = test_exec_rename(&root, &plan, true, &drafts, &copies).unwrap();
                let open: Vec<OpenCopy> = out
                    .draft_patches
                    .iter()
                    .map(|patch| {
                        let live = if index_state == "draft-conflict" {
                            // The person changes the label while the files are written.
                            patch.base_text.replacen(&format!("[{index_label}]"), "[Changed]", 1)
                        } else {
                            patch.base_text.clone()
                        };
                        let applied = apply_draft_patch_preserving_edits(&live, patch);
                        let label = if index_state == "draft-conflict" { "Changed" } else { typed };
                        assert_eq!(applied.text, format!("- [{label}]({file})\n- [Extra](Extra.md)\n"), "{case}");
                        OpenCopy::new(patch, &applied)
                    })
                    .collect();
                assert_eq!(open.len(), usize::from(is_draft), "{case}");
                let parts = out.rename.unwrap().parts(&open);
                // Only a rename from the page needs that page.
                let needs_page = from == "page" || case != "moved-missing-index";
                assert_eq!(parts.achieved(), applied == "yes" || !needs_page, "{case} from the {from}: {parts:?}");
                assert_eq!(parts.moved, source != file, "{case}: {parts:?}");
                if heading != "-" {
                    assert_eq!(parts.heading.ok(), title == typed, "{case}: {parts:?}");
                }
                if blocked != "-" {
                    assert_eq!(out.failed, vec![blocked], "{case}");
                } else {
                    assert!(out.failed.is_empty(), "{case}");
                }
                let want_note = if title == "-" { "text\n".to_string() } else { format!("# {title}\n") };
                assert_eq!(fs::read_to_string(root.join(file)).unwrap(), want_note, "{case}");
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    #[test]
    fn index_rename_targets_originating_page_and_entry_and_one_undo_takes_back_a_retry() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-origin-retry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let copies = dir.join("copies");
        fs::create_dir_all(&root).unwrap();

        // 1. Both `_目录.md` and `SUMMARY.md` exist; renaming from `SUMMARY.md` edits and checks `SUMMARY.md`.
        let default_idx = root.join("_目录.md");
        let summary_idx = root.join("SUMMARY.md");
        fs::write(&default_idx, "- [Alpha](Alpha.md)\n").unwrap();
        fs::write(&summary_idx, "- [Alpha](Alpha.md)\n").unwrap();
        fs::write(root.join("Alpha.md"), "# Alpha\n").unwrap();
        let drafts = HashMap::new();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let summary_scan = std::sync::Arc::new(scan_index("- [Alpha](Alpha.md)\n"));
        let origin = IndexOrigin { page: summary_idx.clone(), scan: summary_scan, entry: 0 };
        let plan = plan_index_rename(&root, &root, "Alpha.md", "Beta", &drafts, scope, origin).unwrap();
        let out = test_exec_rename(&root, &plan, true, &drafts, &copies).unwrap();
        let eff = out.rename.unwrap();
        assert_eq!(eff.index_path(), Some(summary_idx.as_path()));
        assert_eq!(fs::read_to_string(&summary_idx).unwrap(), "- [Beta](Beta.md)\n");
        // `_目录.md` is a normal note in scope when renaming from `SUMMARY.md`: href updates, label stays.
        assert_eq!(fs::read_to_string(&default_idx).unwrap(), "- [Alpha](Beta.md)\n");
        assert!(eff.parts(&[]).achieved());
        // A copy that became a draft while the files were written did not take the new name.
        let kept = |path: &Path, left_out| OpenCopy { path: path.to_path_buf(), left_out: vec![left_out] };
        assert!(!eff.parts(&[kept(&summary_idx, 3..8)]).achieved());
        assert!(!eff.parts(&[kept(&root.join("Beta.md"), 2..7)]).achieved());

        // 1b. Same-filename rename from `SUMMARY.md` leaves `_目录.md` completely untouched.
        fs::write(&default_idx, "- [Old](New.md)\n").unwrap();
        fs::write(&summary_idx, "- [Old](New.md)\n").unwrap();
        fs::write(root.join("New.md"), "# Old\n").unwrap();
        let origin_s = IndexOrigin {
            page: summary_idx.clone(),
            scan: std::sync::Arc::new(scan_index("- [Old](New.md)\n")),
            entry: 0,
        };
        let plan_s = plan_index_rename(&root, &root, "New.md", "New", &drafts, scope, origin_s).unwrap();
        let out_s = test_exec_rename(&root, &plan_s, true, &drafts, &copies).unwrap();
        let eff_s = out_s.rename.unwrap();
        assert_eq!(eff_s.index_path(), Some(summary_idx.as_path()));
        assert_eq!(fs::read_to_string(&summary_idx).unwrap(), "- [New](New.md)\n");
        assert_eq!(fs::read_to_string(&default_idx).unwrap(), "- [Old](New.md)\n");
        assert!(eff_s.parts(&[]).achieved());

        // 2. Multiple entries to the same file: entry 1 must match entry 1, not entry 0.
        let multi_before = "- [New](New.md)\n- [Old](New.md)\n";
        fs::write(&summary_idx, multi_before).unwrap();
        fs::write(root.join("New.md"), "plain\n").unwrap();
        let origin1 = IndexOrigin {
            page: summary_idx.clone(),
            scan: std::sync::Arc::new(scan_index(multi_before)),
            entry: 1,
        };
        let plan_m = plan_index_rename(&root, &root, "New.md", "New", &drafts, scope, origin1).unwrap();
        let out_m = test_exec_rename(&root, &plan_m, true, &drafts, &copies).unwrap();
        let eff_m = out_m.rename.unwrap();
        assert_eq!(fs::read_to_string(&summary_idx).unwrap(), "- [New](New.md)\n- [New](New.md)\n");
        assert!(eff_m.parts(&[kept(&summary_idx, 3..6)]).achieved(), "what the other entry kept does not count");
        assert!(!eff_m.parts(&[kept(&summary_idx, 19..22)]).achieved());

        // 3. `index-backup` retry with old path reoccupied by another file updates only the entry.
        let sub = dir.join("reocc");
        fs::create_dir_all(&sub).unwrap();
        let sub_idx = sub.join("_目录.md");
        fs::write(&sub_idx, "- [Alpha](Alpha.md)\n- [Keep](Alpha.md)\n").unwrap();
        fs::write(sub.join("Alpha.md"), "# Alpha\n").unwrap();
        fs::write(sub.join("Linker.md"), "[link](Alpha.md)\n").unwrap();
        let idx_bytes = fs::read(&sub_idx).unwrap();
        let block = backups::backup_path(&copies, &sub_idx, &idx_bytes);
        fs::create_dir_all(&block).unwrap();
        let scope_sub = LinkScope { roots: &[sub.clone()], excluded: &[] };
        let origin_r = IndexOrigin {
            page: sub_idx.clone(),
            scan: std::sync::Arc::new(scan_index("- [Alpha](Alpha.md)\n- [Keep](Alpha.md)\n")),
            entry: 0,
        };
        let plan1 = plan_index_rename(&sub, &sub, "Alpha.md", "Beta", &drafts, scope_sub, origin_r.clone()).unwrap();
        let out1 = test_exec_rename(&sub, &plan1, true, &drafts, &copies).unwrap();
        let undo1 = out1.undo.expect("first undo");
        let _ = fs::remove_dir_all(&block);
        // Reoccupy old path with another note.
        fs::write(sub.join("Alpha.md"), "# Intruder\n").unwrap();
        let plan2 = plan_index_rename(&sub, &sub, "Beta.md", "Beta", &drafts, scope_sub, origin_r).unwrap();
        let CommitRenameOutcome::Committed(out2) = execute_library_rename_continuing(
            &sub, scope_sub, &plan2, true, &drafts, &copies, None, Some(&undo1),
        ).unwrap() else { panic!("expected committed retry") };
        assert!(out2.rename.unwrap().parts(&[]).achieved());
        assert_eq!(fs::read_to_string(&sub_idx).unwrap(), "- [Beta](Beta.md)\n- [Keep](Alpha.md)\n");
        assert_eq!(fs::read_to_string(sub.join("Alpha.md")).unwrap(), "# Intruder\n");
        assert_eq!(fs::read_to_string(sub.join("Beta.md")).unwrap(), "# Beta\n");

        // 4. After a `moved-title-backup` retry one undo reverts everything.
        let mv = dir.join("mv");
        fs::create_dir_all(&mv).unwrap();
        let mv_idx = mv.join("_目录.md");
        fs::write(&mv_idx, "- [Alpha](Alpha.md)\n").unwrap();
        fs::write(mv.join("Alpha.md"), "# Alpha\n").unwrap();
        fs::write(mv.join("Linker.md"), "[link](Alpha.md)\n").unwrap();
        let mv_block = backups::backup_path(&copies, &mv.join("Beta.md"), b"# Alpha\n");
        fs::create_dir_all(&mv_block).unwrap();
        let scope_mv = LinkScope { roots: &[mv.clone()], excluded: &[] };
        let orig_mv = IndexOrigin {
            page: mv_idx.clone(),
            scan: std::sync::Arc::new(scan_index("- [Alpha](Alpha.md)\n")),
            entry: 0,
        };
        let p1 = plan_index_rename(&mv, &mv, "Alpha.md", "Beta", &drafts, scope_mv, orig_mv).unwrap();
        let o1 = test_exec_rename(&mv, &p1, true, &drafts, &copies).unwrap();
        let u1 = o1.undo.expect("first moved undo");
        let _ = fs::remove_dir_all(&mv_block);
        let orig_mv2 = IndexOrigin {
            page: mv_idx.clone(),
            scan: std::sync::Arc::new(scan_index("- [Beta](Beta.md)\n")),
            entry: 0,
        };
        let p2 = plan_index_rename(&mv, &mv, "Beta.md", "Beta", &drafts, scope_mv, orig_mv2).unwrap();
        let CommitRenameOutcome::Committed(o2) = execute_library_rename_continuing(
            &mv, scope_mv, &p2, true, &drafts, &copies, None, Some(&u1),
        ).unwrap() else { panic!("expected committed retry") };
        let mut both = o2.undo.expect("undo of both attempts");
        let (undone, skipped) = undo_last_move_recoverable(&mut both, &drafts, &copies).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        assert!(undone.undo.is_none(), "{:?}", undone.notices);
        assert_eq!(fs::read_to_string(mv.join("Alpha.md")).unwrap(), "# Alpha\n");
        assert!(!mv.join("Beta.md").exists());
        assert_eq!(fs::read_to_string(&mv_idx).unwrap(), "- [Alpha](Alpha.md)\n");
        assert_eq!(fs::read_to_string(mv.join("Linker.md")).unwrap(), "[link](Alpha.md)\n");

        let _ = fs::remove_dir_all(&dir);
    }

    /// The rows of `title-rename-sequences.tsv`, each case run from its first row to its last. The
    /// texts in it are written by hand: `*` marks one still unsaved in an open note.
    #[test]
    fn a_title_sequence_leaves_every_text_as_written_by_hand() {
        let rows = include_str!("../../tests/fixtures/rules/title-rename-sequences.tsv");
        let mut cases: Vec<(&str, Vec<[&str; 5]>)> = Vec::new();
        for row in rows.lines().skip(1) {
            let cells: Vec<&str> = row.split('\t').collect();
            let [case, action, on, with, field, after] = cells[..] else { panic!("{row}") };
            if cases.last().is_none_or(|(name, _)| *name != case) {
                cases.push((case, Vec::new()));
            }
            cases.last_mut().unwrap().1.push([action, on, with, field, after]);
        }
        for (case, rows) in &cases {
            run_title_sequence(case, rows);
        }
    }

    fn run_title_sequence(case: &str, rows: &[[&str; 5]]) {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-title-sequence-{case}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (root, copies) = (dir.join("kb"), dir.join("copies"));
        fs::create_dir_all(&root).unwrap();
        let page = root.join("_目录.md");
        let roots = [root.clone()];
        let scope = LinkScope { roots: &roots, excluded: &[] };
        let key = |path: &Path| path_key(&path.to_string_lossy());
        let mut drafts: HashMap<String, String> = HashMap::new();
        let mut undo: Option<UndoBatch> = None;
        let mut blocked = None;
        let mut during = None;
        // The title being typed: its entry, its file's name now, and whether the last change is its own.
        let (mut entry, mut target, mut own_undo) = (0, String::new(), false);
        let mut want: Vec<(&str, String, bool)> = Vec::new();
        for &[action, on, with, field, after] in rows {
            let at = format!("{case}: {action} {on} {with}");
            if after != "=" {
                want = after
                    .split('|')
                    .map(|file| {
                        let (name, text) = file.split_once('=').unwrap();
                        (name.trim_start_matches('*'), text.replace("\\n", "\n"), name.starts_with('*'))
                    })
                    .collect();
            }
            match action {
                "files" => {
                    for (name, text, _) in &want {
                        let path = root.join(name);
                        if path.exists() {
                            // This disk cannot hold two names that differ only in letter case.
                            let _ = fs::remove_dir_all(&dir);
                            return;
                        }
                        fs::write(path, text).unwrap();
                    }
                }
                "block" => {
                    let path = root.join(on);
                    let copy = backups::backup_path(&copies, &path, &fs::read(&path).unwrap());
                    fs::create_dir_all(&copy).unwrap();
                    blocked = Some(copy);
                }
                "unblock" => fs::remove_dir_all(blocked.take().unwrap()).unwrap(),
                "type" => {
                    let path = root.join(on);
                    let live = drafts.entry(key(&path)).or_insert_with(|| fs::read_to_string(&path).unwrap());
                    live.insert_str(live.trim_end().len(), with);
                }
                // What a page's own history does, with nothing else unsaved in it.
                "undo-text" => assert!(drafts.remove(&key(&root.join(on))).is_some(), "{at}"),
                "save" => {
                    let path = root.join(on);
                    let before = fs::read(&path).unwrap();
                    let text = drafts.remove(&key(&path)).unwrap();
                    fs::write(&path, &text).unwrap();
                    if let Some(undo) = &mut undo {
                        undo.record_saved(&path, Some(&before), text.as_bytes(), path_identity(&path), &copies);
                    }
                }
                "during" => during = Some((root.join(on), with.split_once("=>").unwrap())),
                "rename" | "retry" | "tree-rename" => {
                    let from_page = action != "tree-rename";
                    let planned = if from_page {
                        let text = drafts.get(&key(&page)).cloned().unwrap_or_else(|| fs::read_to_string(&page).unwrap());
                        let scan = scan_index(&text);
                        if action == "rename" {
                            entry = scan.entries.iter().position(|e| e.title == on).unwrap();
                            target = scan.entries[entry].name.clone().unwrap();
                            own_undo = false;
                        }
                        let origin = IndexOrigin { page: page.clone(), scan: std::sync::Arc::new(scan), entry };
                        plan_index_rename(&root, &root, &target, with, &drafts, scope, origin)
                    } else {
                        plan_library_rename(&root, &root, on, with, &drafts, scope)
                    };
                    let plan = planned.unwrap();
                    let earlier = undo.as_ref().filter(|_| from_page && own_undo);
                    let CommitRenameOutcome::Committed(out) =
                        execute_library_rename_continuing(&root, scope, &plan, true, &drafts, &copies, None, earlier).unwrap()
                    else {
                        panic!("{at}: the links changed")
                    };
                    if let Some((path, (old, new))) = during.take() {
                        let live = drafts.get_mut(&key(&path)).unwrap();
                        *live = live.replacen(old, new, 1);
                    }
                    let mut step = out.undo;
                    let mut open = Vec::new();
                    for patch in &out.draft_patches {
                        let live = drafts.get_mut(&key(&patch.path)).unwrap();
                        let applied = apply_draft_patch_preserving_edits(live, patch);
                        if let Some(step) = &mut step {
                            step.record_applied_draft_patch(&patch.path, live, &applied, &copies).unwrap();
                        }
                        open.push(OpenCopy::new(patch, &applied));
                        *live = applied.text;
                    }
                    if step.is_some() {
                        undo = step;
                        own_undo = from_page;
                    }
                    if from_page {
                        let achieved = out.rename.unwrap().parts(&open).achieved();
                        assert_eq!(achieved, field == "closed", "{at}");
                    }
                    if from_page || target == on {
                        target.clone_from(&plan.new_name);
                    }
                }
                "escape" => {}
                "undo" => {
                    // As after a restart: the record goes through its file.
                    let mut steps = UndoBatch::parse(&undo.take().unwrap().serialize()).unwrap();
                    let (undone, skipped) = undo_last_move_recoverable(&mut steps, &drafts, &copies).unwrap();
                    assert!(skipped.is_empty() && undone.undo.is_none(), "{at}: {skipped:?} {:?}", undone.notices);
                    for patch in &undone.draft_patches {
                        let live = drafts.get_mut(&key(&patch.path)).unwrap();
                        *live = apply_draft_patch_preserving_edits(live, patch).text;
                    }
                }
                _ => panic!("{at}"),
            }
            let mut names: Vec<String> =
                fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            let mut wanted: Vec<&str> = want.iter().map(|(name, ..)| *name).collect();
            wanted.sort();
            assert_eq!(names, wanted, "{at}");
            for (name, text, unsaved) in &want {
                let path = root.join(name);
                let live = drafts.get(&key(&path));
                assert_eq!(live.is_some(), *unsaved, "{at}: {name}");
                let now = live.cloned().unwrap_or_else(|| fs::read_to_string(&path).unwrap());
                assert_eq!(now, *text, "{at}: {name}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_page_without_a_heading_is_renamed_when_its_entry_is_written() {
        for blocked in [false, true] {
            let dir = std::env::temp_dir().join(format!("marklore-rename-entry-{blocked}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let root = dir.join("kb");
            let copies = dir.join("copies");
            fs::create_dir_all(root.join("Folder")).unwrap();
            fs::write(root.join("New.md"), "text\n").unwrap();
            fs::write(root.join("Folder/_目录.md"), "").unwrap();
            let index = root.join("_目录.md");
            let drafts = HashMap::new();
            for (source, typed) in [("New.md", "New"), ("Folder", "Folder")] {
                let page = format!("- [Old]({}/)\n", source).replace(".md/", ".md");
                fs::write(&index, &page).unwrap();
                if blocked {
                    fs::create_dir_all(backups::backup_path(&copies, &index, page.as_bytes())).unwrap();
                }
                let plan = test_plan_rename(&root, &root, source, typed, &drafts).unwrap();
                assert_eq!(plan.source, plan.target);
                let out = test_exec_rename(&root, &plan, true, &drafts, &copies).unwrap();
                assert_eq!(out.rename.unwrap().parts(&[]).achieved(), !blocked, "{source}");
                let now = if blocked { page.clone() } else { page.replace("Old", typed) };
                assert_eq!(fs::read_to_string(&index).unwrap(), now);
            }
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn execute_library_rename_preserves_mixed_index_line_endings_on_disk() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix2-mixed-eol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let idx = root.join("_目录.md");
        fs::write(&idx, b"# Index\r\n\nProse line\n\n- [Alpha](A.md)\r\n- [Beta](B.md)\n").unwrap();
        fs::write(root.join("A.md"), b"# Alpha\n").unwrap();
        fs::write(root.join("B.md"), b"# Beta\n").unwrap();

        let plan = test_plan_rename(&root, &root, "A.md", "Alpha2", &HashMap::new()).unwrap();
        test_exec_rename(&root, &plan, false, &HashMap::new(), &backups).unwrap();

        let disk = fs::read(&idx).unwrap();
        assert_eq!(
            disk,
            b"# Index\r\n\nProse line\n\n- [Alpha2](Alpha2.md)\r\n- [Beta](B.md)\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn child_name_rejects_percent_encoded_root_and_drive_paths() {
        assert_eq!(child_name("%2FTopic.md"), None);
        assert_eq!(child_name("%5CTopic.md"), None);
        assert_eq!(child_name("C%3ATopic.md"), None);
        assert_eq!(child_name("..%2FTopic.md"), None);
        assert_eq!(child_name("Topic%ZZ.md").as_deref(), Some("Topic%ZZ.md"));
        assert_eq!(child_name("Topic%20A.md").as_deref(), Some("Topic A.md"));
        assert_eq!(child_name("Sub%2FSUMMARY.md#sec").as_deref(), Some("Sub"));
    }

    #[test]
    fn validate_rename_plan_detects_missing_source_and_destination_collision() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix2-valplan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();
        let src = root.join("A.md");
        fs::write(&src, "# A\n").unwrap();

        let plan = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        assert!(validate_rename_plan(&root, &plan).is_ok());

        // Destination appears before confirm -> collision detected.
        let dst = root.join("B.md");
        fs::write(&dst, "# B\n").unwrap();
        let err = validate_rename_plan(&root, &plan).unwrap_err();
        assert!(err.contains("B.md") && err.contains("未覆盖"), "unexpected err: {err}");
        fs::remove_file(&dst).unwrap();

        // Source disappears -> error detected.
        fs::remove_file(&src).unwrap();
        assert!(validate_rename_plan(&root, &plan).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_and_execute_rename_reject_replaced_source_and_undo_rejects_replaced_target() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix3-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        fs::write(&a, "# A\n").unwrap();

        let plan = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        assert!(plan.source_id.is_some());

        // Replace A.md with a different file before confirming/executing.
        let aside = dir.join("aside.md");
        rename_no_replace(&a, &aside).unwrap();
        fs::write(&a, "# Replacement\n").unwrap();
        let err_val = validate_rename_plan(&root, &plan).unwrap_err();
        assert!(err_val.contains("修改或替换"), "unexpected: {err_val}");
        let err_exec = test_exec_rename(&root, &plan, true, &HashMap::new(), &backups).unwrap_err();
        assert!(err_exec.contains("修改或替换"), "unexpected: {err_exec}");
        assert_eq!(fs::read_to_string(&a).unwrap(), "# Replacement\n");
        assert!(!root.join("B.md").exists());

        // Restore original and perform rename, then replace B.md before undo.
        fs::remove_file(&a).unwrap();
        rename_no_replace(&aside, &a).unwrap();
        let plan2 = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out = test_exec_rename(&root, &plan2, true, &HashMap::new(), &backups).unwrap();
        let batch = out.undo.unwrap();
        let b = root.join("B.md");
        fs::remove_file(&b).unwrap();
        fs::write(&b, "# Replaced B\n").unwrap();
        let undo_err = test_undo(&batch, &HashMap::new(), &backups).unwrap_err();
        assert!(undo_err.contains("修改或替换"), "unexpected: {undo_err}");
        assert!(!a.exists());
        assert_eq!(fs::read_to_string(&b).unwrap(), "# Replaced B\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recycle_file_matching_identity_verifies_and_fails_safe() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix4-recycle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("New.md");
        let id1 = create_file_atomic_no_replace_with_id(&path, b"# New\n").unwrap();

        // Replace file with identical bytes but new identity -> refused as Changed.
        let mut id2 = None;
        replace_keeping_old(&path, &dir.join("held.md"), |p| {
            id2 = Some(create_file_atomic_no_replace_with_id(p, b"# New\n").unwrap());
        });
        let id2 = id2.unwrap();
        assert_ne!(id1, id2);
        let err = recycle_file_matching_identity(Some(&root), &path, &id1, b"# New\n").unwrap_err();
        assert_eq!(err, RecycleCheckedError::Changed);
        assert_eq!(fs::read_to_string(&path).unwrap(), "# New\n");

        // Matching identity fails safe as Unsupported and leaves the file untouched in place.
        let err = recycle_file_matching_identity(Some(&root), &path, &id2, b"# New\n").unwrap_err();
        assert!(matches!(err, RecycleCheckedError::Unsupported(_)), "unexpected: {err:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "# New\n");
        assert_eq!(file_identity(&path), Some(id2));
        let leftover = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".marklore-trash-"));
        assert!(!leftover);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_last_move_reverts_marklore_saved_draft_and_refuses_external_identical_replace() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix4-draftundo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let idx = root.join("_目录.md");
        let other = root.join("Other.md");
        let a = root.join("A.md");
        fs::write(&idx, "# Index\n\n- [A](A.md)\n").unwrap();
        fs::write(&other, "# Other\n\nSee [A](A.md).\n").unwrap();
        fs::write(&a, "# A\n").unwrap();

        let idx_before = "# Index\n\n- Unsaved edit\n- [A](A.md)\n".to_string();
        let mut drafts = HashMap::new();
        drafts.insert(path_key(&idx.to_string_lossy()), idx_before.clone());
        drafts.insert(path_key(&other.to_string_lossy()), "# Other\n\nDraft note [A](A.md).\n".to_string());

        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let out = test_exec_rename(&root, &plan, true, &drafts, &backups).unwrap();
        let mut batch = out.undo.unwrap();
        assert_eq!(batch.draft_undos.len(), 2);

        let idx_patched = out
            .draft_patches
            .iter()
            .find(|p| same_path_ci(&p.path, &idx))
            .unwrap()
            .text
            .clone();
        let other_patched = out
            .draft_patches
            .iter()
            .find(|p| same_path_ci(&p.path, &other))
            .unwrap()
            .text
            .clone();
        assert!(idx_patched.contains("(B.md)"));
        assert!(other_patched.contains("(B.md)"));

        // Save index via Marklore's save_note_with_identity and record the produced FileIdentity.
        let (_, saved_idx_id) = library::save_note_with_identity(
            Some(&root),
            &idx,
            "# Index\n\n- [A](A.md)\n",
            &idx_patched,
            &backups,
        )
        .unwrap()
        .unwrap();
        assert!(batch.record_saved(&idx, Some(b"# Index\n\n- [A](A.md)\n"), idx_patched.as_bytes(), saved_idx_id, &backups));

        // Externally replace index with identical bytes -> undo MUST refuse!
        let aside_idx = dir.join("aside_idx.md");
        rename_no_replace(&idx, &aside_idx).unwrap();
        create_file_atomic_no_replace(&idx, idx_patched.as_bytes()).unwrap();
        let mut clean_other = HashMap::new();
        clean_other.insert(path_key(&other.to_string_lossy()), other_patched.clone());
        let err = test_undo(&batch, &clean_other, &backups).unwrap_err();
        assert!(err.contains("修改或替换"), "unexpected: {err}");
        assert!(root.join("B.md").exists());
        assert!(!a.exists());

        // Restore the Marklore-saved index file; now undo succeeds!
        fs::remove_file(&idx).unwrap();
        rename_no_replace(&aside_idx, &idx).unwrap();

        // If the patched link itself was edited further after rename, undo refuses cleanly and touches nothing.
        let mut modified_drafts = HashMap::new();
        modified_drafts.insert(
            path_key(&other.to_string_lossy()),
            other_patched.replace("(B.md)", "(Custom.md)"),
        );
        let err = test_undo(&batch, &modified_drafts, &backups).unwrap_err();
        assert!(err.contains("未改动任何文件"), "unexpected: {err}");
        assert!(root.join("B.md").exists());
        assert!(!a.exists());
        assert_eq!(fs::read_to_string(&idx).unwrap(), idx_patched);

        // With matching Marklore-saved index + matching dirty Other draft, undo restores both!
        let (undone, skipped) = test_undo(&batch, &clean_other, &backups).unwrap();
        assert!(skipped.is_empty());
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert_eq!(fs::read_to_string(&idx).unwrap(), idx_before);
        assert_eq!(undone.draft_patches.len(), 1);
        assert_eq!(undone.draft_patches[0].text, "# Other\n\nDraft note [A](A.md).\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn library_link_update_preserves_mixed_line_endings_in_other_index_files() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix3-otheridx-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(root.join("Sub")).unwrap();
        fs::write(root.join("A.md"), "# A\n").unwrap();
        let sub_idx = root.join("Sub").join("SUMMARY.md");
        fs::write(
            &sub_idx,
            b"# Sub\r\n\nProse with LF\n- [Up A](../A.md)\r\n- [Keep LF](../A.md)\n",
        )
        .unwrap();

        let plan = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        test_exec_rename(&root, &plan, true, &HashMap::new(), &backups).unwrap();
        assert_eq!(
            fs::read(&sub_idx).unwrap(),
            b"# Sub\r\n\nProse with LF\n- [Up A](../B.md)\r\n- [Keep LF](../B.md)\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_library_rename_detects_changed_links_and_returns_fresh_plan() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix3-prepare-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let ref_note = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&ref_note, "# Ref\n\nNo link yet.\n").unwrap();

        let plan = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        assert!(plan.affected.is_empty());

        let mut new_drafts = HashMap::new();
        new_drafts.insert(
            path_key(&ref_note.to_string_lossy()),
            "# Ref\n\nAdded [A](A.md).\n".to_string(),
        );
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        match execute_library_rename(&root, scope, &plan, true, &new_drafts, &backups, None).unwrap() {
            CommitRenameOutcome::LinksChanged(fresh) => {
                assert_eq!(fresh.affected.len(), 1);
                assert_eq!(fresh.affected[0].name, "Ref.md");
            }
            CommitRenameOutcome::Committed(_) => panic!("expected LinksChanged"),
        }

        // Choosing "只改名" (update_links = false) must NOT trigger LinksChanged even when plan has links.
        let plan_with_links = test_plan_rename(&root, &root, "A.md", "B", &new_drafts).unwrap();
        assert!(!plan_with_links.planned_links.is_empty());
        assert!(matches!(
            execute_library_rename(&root, scope, &plan_with_links, false, &new_drafts, &backups, None).unwrap(),
            CommitRenameOutcome::Committed(_)
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_dir_fallback_refuses_instead_of_replacing() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix3-dirfb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("SrcDir");
        let dst = dir.join("DstDir");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("inside.txt"), "src").unwrap();

        let err = rename_no_replace_fallback(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
        assert!(src.join("inside.txt").exists());
        assert!(dst.is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_only_rename_two_hop_rollback_and_crash_recovery() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix3-case-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("A.md");
        let lower_a = dir.join("a.md");
        fs::write(&a, "# A\n").unwrap();

        // Step 2 fails -> rolls back to A.md cleanly and removes .meta.
        let err = relocate_case_only_two_hop_with(
            &a,
            &lower_a,
            None,
            |f, tmp, id| relocate_single_step(f, tmp, id),
            |tmp, dst| {
                if dst == lower_a {
                    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "race"))
                } else {
                    rename_no_replace(tmp, dst)
                }
            },
        )
        .unwrap_err();
        assert!(err.contains("未覆盖"), "unexpected: {err}");
        assert!(a.exists());
        let leftover = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".marklore-case-"));
        assert!(!leftover);

        // Both Step 2 and rollback fail -> error reports retained temp path and preserves file.
        let err2 = relocate_case_only_two_hop_with(
            &a,
            &lower_a,
            None,
            |f, tmp, id| relocate_single_step(f, tmp, id),
            |_, _| Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "occupied")),
        )
        .unwrap_err();
        assert!(err2.contains(".marklore-case-"), "missing recovery path: {err2}");
        assert!(!a.exists());

        // Simulated crash recovery when A.md is free restores A.md and removes .meta.
        let rec1 = recover_case_rename_temps(&dir);
        assert_eq!(rec1.restored.len(), 1);
        assert!(rec1.stranded.is_empty());
        assert_eq!(fs::read_to_string(&a).unwrap(), "# A\n");

        // Simulated crash recovery when A.md is occupied leaves temp stranded and reports it.
        let stranded_tmp = dir.join(".marklore-case-99999-0");
        let stranded_meta = case_meta_path(&stranded_tmp);
        fs::write(&stranded_tmp, "# Old A\n").unwrap();
        fs::write(&stranded_meta, format!("{CASE_JOURNAL_HEADER}\nA.md\na.md\n")).unwrap();
        // Unrelated .meta and non-journal .meta files must stay untouched.
        let unrelated_meta = dir.join(".marklore-case-research.meta");
        let bad_journal_meta = dir.join(".marklore-case-88888-0.meta");
        fs::write(&unrelated_meta, "user research notes\n").unwrap();
        fs::write(&bad_journal_meta, "not a marklore journal\n").unwrap();
        let rec2 = recover_case_rename_temps(&dir);
        assert!(rec2.restored.is_empty());
        assert_eq!(rec2.stranded.len(), 1);
        assert_eq!(rec2.stranded[0].1.as_deref(), Some("A.md"));
        assert_eq!(fs::read_to_string(&a).unwrap(), "# A\n");
        assert_eq!(fs::read_to_string(&stranded_tmp).unwrap(), "# Old A\n");
        assert_eq!(fs::read_to_string(&unrelated_meta).unwrap(), "user research notes\n");
        assert_eq!(fs::read_to_string(&bad_journal_meta).unwrap(), "not a marklore journal\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_draft_patch_preserving_edits_keeps_intervening_typing() {
        let base = "# Note\n\nSee [A](A.md).\nFooter\n".to_string();
        let patched = "# Note\n\nSee [B](B.md).\nFooter\n".to_string();
        let patch = DraftPatch::from_texts(PathBuf::from("Note.md"), base, patched);

        // User typed before and after the link (including on the same line) while commit ran.
        let live = "# Note\n\nTyped above.\nSee hello [A](A.md). typed after\nFooter\n";
        let applied = apply_draft_patch_preserving_edits(live, &patch);
        assert_eq!(applied.skipped.len(), 0);
        assert_eq!(
            applied.text,
            "# Note\n\nTyped above.\nSee hello [B](B.md). typed after\nFooter\n"
        );

        // Conflicting edit inside the patched link itself is skipped without clobbering user text.
        let conflict_live = "# Note\n\nSee [A](Custom.md).\nFooter\n";
        let conflict = apply_draft_patch_preserving_edits(conflict_live, &patch);
        assert!(!conflict.skipped.is_empty());
        assert!(conflict.text.contains("Custom.md"));
    }

    #[test]
    fn moving_an_item_transfers_its_body_and_only_the_chosen_children() {
        let dir = temp_dir("move-whole-item").canonicalize().unwrap();
        for (case, children, target, left, right) in [
            ("duplicate", true, "- [A](A.md)",
             "- [A](Sub/A.md) tail\n  note\n  ![map](map.png)\n  ~~~\n  \tcmd\n  ~~~\n  - [C](Sub/C.md)\n    child\n- [B](B.md)",
             "- [A](A.md)"),
            ("all", true, "- [D](D.md)", "- [B](B.md)",
             "- [D](D.md)\n- [A](A.md) tail\n  note\n  ![map](../map.png)\n  ~~~\n  \tcmd\n  ~~~\n  - [C](C.md)\n    child"),
            ("alone", false, "- [D](D.md)", "- [C](C.md)\n  child\n- [B](B.md)",
             "- [D](D.md)\n- [A](A.md) tail\n  note\n  ![map](../map.png)\n  ~~~\n  \tcmd\n  ~~~"),
            ("already", true, "- [C](C.md)", "- [C](Sub/C.md)\n  child\n- [B](B.md)",
             "- [C](C.md)\n- [A](A.md) tail\n  note\n  ![map](../map.png)\n  ~~~\n  \tcmd\n  ~~~"),
        ] {
            let root = dir.join(case);
            let before = "- [A](A.md) tail\n  note\n  ![map](map.png)\n  ~~~\n  \tcmd\n  ~~~\n  - [C](C.md)\n    child\n- [B](B.md)";
            let before = before.replace('\n', "\r\n");
            write_tree(&root, &[("A.md", "# A"), ("C.md", "# C"), ("SUMMARY.md", &before), ("Sub/SUMMARY.md", target)]);
            let backups = dir.join("backups");
            let drafts = HashMap::new();
            let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
            let check = |a: &str, b: &str| {
                assert_eq!(fs::read(root.join("SUMMARY.md")).unwrap(), a.as_bytes(), "{case}");
                assert_eq!(fs::read(root.join("Sub/SUMMARY.md")).unwrap(), b.as_bytes(), "{case}");
            };
            let plan = plan_library_move(&root, &root.join("A.md"), &root.join("Sub"), &drafts, scope).unwrap();
            let apply = || execute_library_move_with_undo(scope, &plan, children, false, &drafts, &backups, None).unwrap();
            let moved = apply();
            check(&left.replace('\n', "\r\n"), right);
            let (_, skipped) = test_undo(&moved.undo.unwrap(), &drafts, &backups).unwrap();
            assert!(skipped.is_empty());
            check(&before, target);
            let again = apply();
            assert!(again.failed.is_empty());
            check(&left.replace('\n', "\r\n"), right);
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn moving_to_an_unindexed_folder_keeps_the_body_and_updates_the_listing() {
        let dir = temp_dir("move-unindexed").canonicalize().unwrap();
        let root = dir.join("lib");
        let before = "- [A](A.md)\r\n  note\r\n  ![picture](img.png)";
        write_tree(&root, &[("A.md", "# A"), ("SUMMARY.md", before), ("Sub/", "")]);
        let backups = dir.join("backups");
        let drafts = HashMap::new();
        let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
        let plan = plan_library_move(&root, &root.join("A.md"), &root.join("Sub"), &drafts, scope).unwrap();
        let moved = execute_library_move_with_undo(scope, &plan, false, false, &drafts, &backups, None).unwrap();
        let index = root.join("SUMMARY.md");
        assert_eq!(fs::read_to_string(&index).unwrap(), "- [A](Sub/A.md)\r\n  note\r\n  ![picture](img.png)");
        let (_, skipped) = test_undo(&moved.undo.unwrap(), &drafts, &backups).unwrap();
        assert!(skipped.is_empty());
        assert_eq!(fs::read(&index).unwrap(), before.as_bytes());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn move_counts_rewritten_references_but_not_index_entry_changes() {
        let dir = temp_dir("move-link-count").canonicalize().unwrap();
        for draft_index in ["SUMMARY.md", "Sub/SUMMARY.md"] {
            let root = dir.join(if draft_index == "SUMMARY.md" { "remove" } else { "insert" });
            let from = "# Contents\n\n- [A](A.md)\n";
            let to = "# Sub\n";
            write_tree(&root, &[
                ("A.md", "# A\n"), ("SUMMARY.md", from), ("Sub/SUMMARY.md", to), ("Ref.md", "# Ref\n"),
            ]);
            let index = root.join(draft_index);
            let reference = root.join("Ref.md");
            let drafts = HashMap::from([
                (path_key(&index.to_string_lossy()), format!("Draft\n\n{}", fs::read_to_string(&index).unwrap())),
                (path_key(&reference.to_string_lossy()), "See [A](A.md).\n".to_owned()),
            ]);
            let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
            let plan = plan_library_move(&root, &root.join("A.md"), &root.join("Sub"), &drafts, scope).unwrap();
            let out = execute_library_move_with_undo(scope, &plan, false, true, &drafts, &dir.join("backups"), None).unwrap();
            assert!(out.failed.is_empty());
            assert_eq!(out.draft_patches.len(), 2);
            for patch in &out.draft_patches {
                let applied = apply_draft_patch_preserving_edits(&patch.base_text, patch);
                assert!(!applied.applied_edits.is_empty());
                assert_eq!(patch.applied_links(&patch.base_text, &applied), patch.path == reference);
                if patch.path == reference {
                    assert_eq!(applied.text, "See [A](Sub/A.md).\n");
                    let live = "See [A](Custom.md).\n";
                    let skipped = apply_draft_patch_preserving_edits(live, patch);
                    assert_eq!(skipped.text, live);
                    assert!(!patch.applied_links(live, &skipped));
                } else {
                    assert_eq!(patch.path, index);
                    assert_eq!(applied.text.contains("(A.md)"), draft_index == "Sub/SUMMARY.md");
                }
            }
            assert_eq!(out.disk_rewrites.len(), 1);
            assert_eq!(out.rewritten_count, 0);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_counts_index_references_but_not_the_entry_itself() {
        let dir = temp_dir("rename-index-count").canonicalize().unwrap();
        for draft in [false, true] {
            for reference in [false, true] {
                let root = dir.join(format!("kb-{draft}-{reference}"));
                let mut text = String::from("- [Old](Old.md)\n");
                if reference {
                    text.push_str("\nSee [section](Old.md#old).\n");
                }
                write_tree(&root, &[("Old.md", "# Old\n"), ("SUMMARY.md", &text)]);
                let index = root.join("SUMMARY.md");
                let mut drafts = HashMap::new();
                if draft {
                    drafts.insert(path_key(&index.to_string_lossy()), format!("Draft\n\n{text}"));
                }
                let plan = test_plan_rename(&root, &root, "Old.md", "New", &drafts).unwrap();
                let out = test_exec_rename(&root, &plan, true, &drafts, &dir.join("backups")).unwrap();
                assert!(out.failed.is_empty());
                let after = if draft {
                    assert_eq!(out.draft_patches.len(), 1);
                    let patch = &out.draft_patches[0];
                    let applied = apply_draft_patch_preserving_edits(&patch.base_text, patch);
                    assert_eq!(patch.applied_links(&patch.base_text, &applied), reference);
                    applied.text
                } else {
                    assert_eq!(out.rewritten_count, usize::from(reference));
                    fs::read_to_string(&index).unwrap()
                };
                assert!(after.contains("[New](New.md)"));
                if reference {
                    assert!(after.contains("(New.md#new)"));
                }
            }
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn plain_references_in_the_parent_index_count_once_on_rename_and_move() {
        let dir = temp_dir("plain-index-links").canonicalize().unwrap();
        for rename in [true, false] {
            for draft in [false, true] {
                let root = dir.join(format!("kb-{rename}-{draft}"));
                let text = "- [Old](Old.md)\n\nSee [one](Old.md) and [two](Old.md).\n";
                write_tree(&root, &[("Old.md", "# Old\n"), ("_目录.md", text), ("Sub/", "")]);
                let index = root.join("_目录.md");
                let mut drafts = HashMap::new();
                if draft {
                    drafts.insert(path_key(&index.to_string_lossy()), format!("Draft\n\n{text}"));
                }
                let backups = dir.join("backups");
                let out = if rename {
                    let plan = test_plan_rename(&root, &root, "Old.md", "New", &drafts).unwrap();
                    test_exec_rename(&root, &plan, true, &drafts, &backups).unwrap()
                } else {
                    let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
                    let plan = plan_library_move(&root, &root.join("Old.md"), &root.join("Sub"), &drafts, scope).unwrap();
                    execute_library_move_with_undo(scope, &plan, false, true, &drafts, &backups, None).unwrap()
                };
                assert!(out.failed.is_empty());
                assert_eq!(out.rewritten_count, usize::from(!draft));
                let after = if draft {
                    assert_eq!(out.draft_patches.len(), 1);
                    let patch = &out.draft_patches[0];
                    let applied = apply_draft_patch_preserving_edits(&patch.base_text, patch);
                    assert!(patch.applied_links(&patch.base_text, &applied));
                    if rename {
                        let live = patch.base_text.replace("](Old.md) and [two](Old.md)", "](X.md) and [two](Y.md)");
                        let partial = apply_draft_patch_preserving_edits(&live, patch);
                        assert!(partial.text.contains("[New](New.md)"));
                        assert!(!patch.applied_links(&live, &partial));
                    }
                    applied.text
                } else {
                    fs::read_to_string(&index).unwrap()
                };
                let dest = if rename { "New.md" } else { "Sub/Old.md" };
                assert!(after.contains(&format!("See [one]({dest}) and [two]({dest}).")));
            }
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn draft_rename_counts_only_applied_destination_changes() {
        let before = "# Old\n\nSee [page](#old).\n";
        let patch = DraftPatch::from_texts(
            "New.md".into(), before.into(), "# New\n\nSee [page](#new).\n".into(),
        );
        for (live, expected, changed_link) in [
            ("# Old\n\nSee [page](#custom).\n", "# New\n\nSee [page](#custom).\n", false),
            ("# Custom\n\nSee [page](#old).\n", "# Custom\n\nSee [page](#new).\n", true),
        ] {
            let applied = apply_draft_patch_preserving_edits(live, &patch);
            assert_eq!(applied.text, expected);
            assert_eq!(applied.skipped.len(), 1);
            assert_eq!(patch.applied_links(live, &applied), changed_link);
        }
    }

    #[test]
    fn apply_draft_patch_never_splices_inside_link_destination() {
        let base = "# Note\n\nSee [L](A-mid-A.md) and [R](Keep.md).\n".to_string();
        let patched = "# Note\n\nSee [L](B-mid-B.md) and [R](NewKeep.md).\n".to_string();
        let patch = DraftPatch::from_texts(PathBuf::from("Note.md"), base, patched);

        // User edited first link to X-mid-A.md: entire destination must stay X-mid-A.md (never X-mid-B.md),
        // while the second untouched link still updates cleanly.
        let live_mid = "# Note\n\nSee [L](X-mid-A.md) and [R](Keep.md).\n";
        let applied_mid = apply_draft_patch_preserving_edits(live_mid, &patch);
        assert_eq!(applied_mid.skipped.len(), 1);
        assert_eq!(
            applied_mid.text,
            "# Note\n\nSee [L](X-mid-A.md) and [R](NewKeep.md).\n"
        );

        // Prefix/suffix insertions at destination boundaries also conflict and skip the whole link.
        let live_prefix = "# Note\n\nSee [L](sub/A-mid-A.md) and [R](Keep.md).\n";
        let applied_prefix = apply_draft_patch_preserving_edits(live_prefix, &patch);
        assert_eq!(applied_prefix.skipped.len(), 1);
        assert_eq!(
            applied_prefix.text,
            "# Note\n\nSee [L](sub/A-mid-A.md) and [R](NewKeep.md).\n"
        );

        let live_suffix = "# Note\n\nSee [L](A-mid-A.md#sec) and [R](Keep.md).\n";
        let applied_suffix = apply_draft_patch_preserving_edits(live_suffix, &patch);
        assert_eq!(applied_suffix.skipped.len(), 1);
        assert_eq!(
            applied_suffix.text,
            "# Note\n\nSee [L](A-mid-A.md#sec) and [R](NewKeep.md).\n"
        );
    }

    #[test]
    fn title_only_rename_checks_source_identity_at_write() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix4-titleonly-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        fs::write(&a, "# Different\n").unwrap();

        let plan = test_plan_rename(&root, &root, "A.md", "A", &HashMap::new()).unwrap();
        assert_eq!(plan.source, plan.target);

        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };

        // Replace A.md after planning and before commit.
        fs::remove_file(&a).unwrap();
        fs::write(&a, "# Replacement\n").unwrap();
        let err = execute_library_rename(&root, scope, &plan, true, &HashMap::new(), &backups, None).unwrap_err();
        assert!(err.to_string().contains("修改或替换"), "unexpected: {err}");
        assert_eq!(fs::read_to_string(&a).unwrap(), "# Replacement\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_library_rename_persists_undo_before_disk_change_and_detects_changed_links() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix4-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let ref_note = root.join("Ref.md");
        let idx = root.join("_目录.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&ref_note, "# Ref\n\nSee [A](A.md).\n").unwrap();
        fs::write(&idx, "# Index\n\n- [A](A.md)\n").unwrap();

        let mut drafts = HashMap::new();
        drafts.insert(path_key(&idx.to_string_lossy()), "# Index\n\n- Draft\n- [A](A.md)\n".to_string());
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };

        // If Ref.md changed after planning, execute_library_rename must NOT move A.md and must return LinksChanged.
        fs::write(&ref_note, "# Ref\n\nSee [A](A.md) and [A](A.md).\n").unwrap();
        match execute_library_rename(&root, scope, &plan, true, &drafts, &backups, None).unwrap() {
            CommitRenameOutcome::LinksChanged(fresh) => {
                assert!(a.exists());
                assert!(!root.join("B.md").exists());
                assert_eq!(fresh.affected.len(), 1);
                assert_eq!(fresh.affected[0].links, 2);
            }
            CommitRenameOutcome::Committed(_) => panic!("expected LinksChanged"),
        }

        // Re-plan cleanly, then block last_move_path with a directory so undo persistence fails BEFORE moving A.md.
        let plan2 = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let blocked_lmp = dir.join("blocked-lmp");
        fs::create_dir_all(&blocked_lmp).unwrap();
        let err = execute_library_rename(&root, scope, &plan2, true, &drafts, &backups, Some(&blocked_lmp)).unwrap_err();
        assert!(err.to_string().contains("撤销记录"), "unexpected: {err}");
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert_eq!(fs::read_to_string(&ref_note).unwrap(), "# Ref\n\nSee [A](A.md) and [A](A.md).\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_undo_draft_restore_rolls_back_and_keeps_record_for_retry() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix4-undorb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let idx = root.join("_目录.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&idx, "# Index\n\n- [A](A.md)\n").unwrap();

        let idx_draft = "# Index\n\n- Draft\n- [A](A.md)\n".to_string();
        let mut drafts = HashMap::new();
        drafts.insert(path_key(&idx.to_string_lossy()), idx_draft.clone());

        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let out = test_exec_rename(&root, &plan, true, &drafts, &backups).unwrap();
        let mut batch = out.undo.unwrap();
        let idx_patched = out.draft_patches[0].text.clone();
        let (_, saved_id) = library::save_note_with_identity(
            Some(&root),
            &idx,
            "# Index\n\n- [A](A.md)\n",
            &idx_patched,
            &backups,
        )
        .unwrap()
        .unwrap();
        assert!(batch.record_saved(&idx, Some(b"# Index\n\n- [A](A.md)\n"), idx_patched.as_bytes(), saved_id, &backups));

        // Fail when restoring the saved index draft -> B.md must roll back to B.md and batch must stay retryable.
        let err = undo_last_move_with_replacer(
            &mut batch, &HashMap::new(), &backups,
            |_, _, _, _| Err("sharing violation".to_string()),
            FileIdentity::try_from_file,
        )
        .unwrap_err();
        assert!(err.to_string().contains("已回滚"), "unexpected: {err}");
        assert!(root.join("B.md").exists());
        assert!(!a.exists());
        assert_eq!(fs::read_to_string(&idx).unwrap(), idx_patched);

        // Retry succeeds once the lock is gone.
        let (undone, skipped) = undo_last_move_recoverable(&mut batch, &HashMap::new(), &backups).unwrap();
        assert!(skipped.is_empty());
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert_eq!(fs::read_to_string(&idx).unwrap(), idx_draft);
        assert_eq!(undone.moves.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_renames_and_rewrites_serialize_without_temp_collisions() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix4-conc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let b = root.join("B.md");
        let r1 = root.join("R1.md");
        let r2 = root.join("R2.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&b, "# B\n").unwrap();
        fs::write(&r1, "# R1\n\nSee [A](A.md).\n").unwrap();
        fs::write(&r2, "# R2\n\nSee [B](B.md).\n").unwrap();

        let p1 = test_plan_rename(&root, &root, "A.md", "A2", &HashMap::new()).unwrap();
        let p2 = test_plan_rename(&root, &root, "B.md", "B2", &HashMap::new()).unwrap();
        let r1c = root.clone();
        let b1 = backups.clone();
        let t1 = std::thread::spawn(move || test_exec_rename(&r1c, &p1, true, &HashMap::new(), &b1));
        let r2c = root.clone();
        let b2 = backups.clone();
        let t2 = std::thread::spawn(move || test_exec_rename(&r2c, &p2, true, &HashMap::new(), &b2));
        t1.join().unwrap().unwrap();
        t2.join().unwrap().unwrap();

        assert_eq!(fs::read_to_string(&r1).unwrap(), "# R1\n\nSee [A](A2.md).\n");
        assert_eq!(fs::read_to_string(&r2).unwrap(), "# R2\n\nSee [B](B2.md).\n");
        let leftover_tmps = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".marklore-tmp-"));
        assert!(!leftover_tmps);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_note_serializes_with_tree_rewrites_and_records_handle_identity() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix5-save-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r, "# Ref\n\nSee [A](A.md).\n").unwrap();

        let (_, id1) = library::save_note_with_identity(
            Some(&root),
            &r,
            "# Ref\n\nSee [A](A.md).\n",
            "# Ref\n\nSee [A](A.md) saved.\n",
            &backups,
        )
        .unwrap()
        .unwrap();
        assert_eq!(id1, path_identity(&r));

        let plan = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out = test_exec_rename(&root, &plan, true, &HashMap::new(), &backups).unwrap();
        let ref_rw = out
            .disk_rewrites
            .iter()
            .find(|(p, _, _)| same_path_ci(p, &r))
            .expect("Ref.md rewrite recorded");
        assert_eq!(ref_rw.1, "# Ref\n\nSee [A](A.md) saved.\n");
        assert_eq!(ref_rw.2, "# Ref\n\nSee [A](B.md) saved.\n");

        // Concurrent save + rewrite under lock_tree_writes serializes cleanly without overwriting.
        let r_c = r.clone();
        let root_c = root.clone();
        let b_c = backups.clone();
        let t1 = std::thread::spawn(move || {
            library::save_note_with_identity(
                Some(&root_c),
                &r_c,
                "# Ref\n\nSee [A](B.md) saved.\n",
                "# Ref\n\nSee [A](B.md) saved2.\n",
                &b_c,
            )
        });
        let r_c2 = r.clone();
        let b_c2 = backups.clone();
        let t2 = std::thread::spawn(move || {
            rewrite_note(&r_c2, &b_c2, |t| Some(t.replace("saved2.", "saved2-rw.")))
        });
        let _ = t1.join().unwrap().unwrap();
        let _ = t2.join().unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_saved_rename_checked_rejects_replaced_file_and_missing_identity() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix5-headingid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        fs::write(&a, "# Old\n").unwrap();

        let (_, saved_id) = library::save_note_with_identity(
            Some(&root),
            &a,
            "# Old\n",
            "# NewTitle\n",
            &backups,
        )
        .unwrap()
        .unwrap();

        // Missing identity must fail closed.
        let err_none = plan_saved_rename_checked(&root, &a, "NewTitle", "Old", None).unwrap_err();
        assert!(err_none.contains("身份"), "unexpected: {err_none}");

        // Valid identity succeeds and locks source_id.
        let plan_ok = plan_saved_rename_checked(&root, &a, "NewTitle", "Old", saved_id.as_ref())
            .unwrap()
            .unwrap();
        assert_eq!(plan_ok.source_id, saved_id);

        // Replacing A.md on disk causes plan_saved_rename_checked to reject.
        fs::remove_file(&a).unwrap();
        fs::write(&a, "# Intruder\n").unwrap();
        let err_rep = plan_saved_rename_checked(&root, &a, "NewTitle", "Old", saved_id.as_ref())
            .unwrap_err();
        assert!(err_rep.contains("修改或替换"), "unexpected: {err_rep}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_and_unify_persist_complete_pre_undo_and_recover_partial_commit() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix5-preundo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let sub = root.join("Sub");
        let backups = dir.join("backups");
        let lmp = dir.join("last-move.txt");
        fs::create_dir_all(&sub).unwrap();
        fs::write(root.join("_目录.md"), "# Root\n\n- [A](A.md)\n").unwrap();
        fs::write(sub.join("_目录.md"), "# Sub\n").unwrap();
        let a = root.join("A.md");
        let ref_note = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&ref_note, "# Ref\n\nSee [A](A.md).\n").unwrap();

        let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
        let move_plan = plan_library_move(&root, &a, &sub, &HashMap::new(), scope).unwrap();
        let (_, _) = (
            execute_library_move_with_undo(
                scope,
                &move_plan,
                false,
                true,
                &HashMap::new(),
                &backups,
                Some(&lmp),
            )
            .unwrap(),
            (),
        );
        let saved_move_undo = UndoBatch::load(&lmp).unwrap();
        assert!(saved_move_undo.writes.iter().any(|w| same_path_ci(&w.path, &ref_note)));
        assert!(saved_move_undo.writes.iter().any(|w| same_path_ci(&w.path, &root.join("_目录.md"))));

        // Simulate partial commit where A moved to Sub/A.md and Ref.md was rewritten,
        // while Sub/_目录.md was NOT yet rewritten (still holds pre-move bytes).
        let mut partial = saved_move_undo.clone();
        fs::write(sub.join("_目录.md"), "# Sub\n").unwrap();
        let (_, skipped) = undo_last_move_recoverable(&mut partial, &HashMap::new(), &backups).unwrap();
        assert!(skipped.is_empty(), "AlreadyReverted write must not be reported skipped: {skipped:?}");
        assert!(a.exists());
        assert_eq!(fs::read_to_string(&ref_note).unwrap(), "# Ref\n\nSee [A](A.md).\n");

        // Unify with no file moves (heading update only) also persists non-empty pre_undo.
        let uni_dir = root.join("Uni");
        fs::create_dir_all(&uni_dir).unwrap();
        let u_note = uni_dir.join("Topic.md");
        fs::write(&u_note, "Body without heading.\n").unwrap();
        fs::write(uni_dir.join("_目录.md"), "# Uni\n\n- [Topic](Topic.md)\n").unwrap();
        let (u_out, _) = execute_unify_with_undo(
            &root,
            &uni_dir,
            false,
            None,
            None,
            &HashMap::new(),
            &backups,
            Some(&lmp),
        )
        .unwrap();
        assert!(u_out.moves.is_empty());
        let loaded_u = UndoBatch::load(&lmp).unwrap();
        assert!(!loaded_u.writes.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rollback_undo_skips_externally_modified_files_and_reports_incomplete() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix5-rbcheck-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r1 = root.join("R1.md");
        let idx = root.join("_目录.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r1, "# R1\n\nSee [A](A.md).\n").unwrap();
        fs::write(&idx, "# Index\n\n- [A](A.md)\n").unwrap();

        let idx_draft = "# Index\n\n- Draft\n- [A](A.md)\n".to_string();
        let mut drafts = HashMap::new();
        drafts.insert(path_key(&idx.to_string_lossy()), idx_draft.clone());

        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let out = test_exec_rename(&root, &plan, true, &drafts, &backups).unwrap();
        let mut batch = out.undo.unwrap();
        let idx_patched = out.draft_patches[0].text.clone();
        let (_, saved_id) = library::save_note_with_identity(
            Some(&root),
            &idx,
            "# Index\n\n- [A](A.md)\n",
            &idx_patched,
            &backups,
        )
        .unwrap()
        .unwrap();
        assert!(batch.record_saved(&idx, Some(b"# Index\n\n- [A](A.md)\n"), idx_patched.as_bytes(), saved_id, &backups));

        // During undo, R1.md is restored first, then externally updated before idx restore fails.
        let r1_c = r1.clone();
        let mut did_external_edit = false;
        let err = undo_last_move_with_replacer(
            &mut batch, &HashMap::new(), &backups,
            |_, _, _, _| {
                if !did_external_edit {
                    did_external_edit = true;
                    fs::write(&r1_c, "# R1\n\nExternal sync update!\n").unwrap();
                }
                Err("disk locked".to_string())
            },
            FileIdentity::try_from_file,
        )
        .unwrap_err();
        assert!(err.to_string().contains("未完成"), "unexpected: {err}");
        assert!(err.to_string().contains("R1.md"), "missing skipped file name: {err}");
        assert_eq!(fs::read_to_string(&r1).unwrap(), "# R1\n\nExternal sync update!\n");
        assert!(matches!(err, BatchError::Incomplete { moves, .. } if moves.is_empty()));

        // The retry gets as far as restoring A.md, then its way back is blocked.
        let b = root.join("B.md");
        let err = undo_last_move_with_replacer(
            &mut batch, &HashMap::new(), &backups,
            |_, _, _, _| {
                fs::write(&b, "Taken\n").unwrap();
                Err("disk locked".into())
            },
            FileIdentity::try_from_file,
        ).unwrap_err();
        let BatchError::Incomplete { moves, .. } = err else { panic!("missing undo move") };
        assert_eq!(moves, [(b, a)]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repair_create_undo_checks_identity_and_leaves_replaced_or_unsupported_file() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix5-repcreate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let idx = root.join("_目录.md");
        fs::write(&idx, "# Root\n\n- [Missing](Missing.md)\n").unwrap();

        let (out, _) = apply_index_repair(
            std::slice::from_ref(&root),
            &idx,
            "Missing.md",
            &IndexRepairAction::Create,
            &HashMap::new(),
            &backups,
            None,
        )
        .unwrap();
        let missing = root.join("Missing.md");
        assert!(missing.exists());
        let mut batch = out.undo.unwrap();
        if let UndoKind::RepairCreate { created_id, .. } = &batch.kind {
            assert!(created_id.is_some());
        } else {
            panic!("expected RepairCreate");
        }
        assert_eq!(UndoBatch::parse(&batch.serialize()), Some(batch.clone()));

        // Replace Missing.md with byte-identical file (different FileIdentity) -> undo must leave it in place!
        let bytes = fs::read(&missing).unwrap();
        replace_keeping_old(&missing, &dir.join("held.md"), |p| create_file_atomic_no_replace(p, &bytes).unwrap());
        let (_, skipped) = undo_last_move_recoverable(&mut batch, &HashMap::new(), &backups).unwrap();
        assert!(missing.exists());
        assert_eq!(skipped, vec!["Missing.md".to_string()]);

        // With original handle identity: recycle_file_matching_identity returns Unsupported and leaves file safely in place with notice.
        let (out2, _) = apply_index_repair(
            std::slice::from_ref(&root),
            &root.join("_目录.md"),
            "Fresh2.md",
            &IndexRepairAction::Create,
            &HashMap::new(),
            &backups,
            None,
        )
        .unwrap_or_else(|_| unreachable!());
        let fresh2 = root.join("Fresh2.md");
        let mut batch2 = out2.undo.unwrap();
        let (undone2, skipped2) = undo_last_move_recoverable(&mut batch2, &HashMap::new(), &backups).unwrap();
        assert!(fresh2.exists());
        assert!(skipped2.is_empty());
        assert!(!undone2.notices.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_preserves_concurrent_and_subsequent_unrelated_typing_in_dirty_and_saved_drafts() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix5-drafttyping-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r, "# Ref\n\nSee [A](A.md).\n").unwrap();

        let snap = "# Ref\n\nDraft start.\nSee [A](A.md).\n".to_string();
        let mut drafts = HashMap::new();
        drafts.insert(path_key(&r.to_string_lossy()), snap.clone());

        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let out = test_exec_rename(&root, &plan, true, &drafts, &backups).unwrap();
        let mut batch = out.undo.unwrap();
        let patch = &out.draft_patches[0];

        // Concurrent unrelated typing while commit ran:
        let live_during = "# Ref\n\nDraft start.\nTyped during commit.\nSee [A](A.md).\n";
        let applied = apply_draft_patch_preserving_edits(live_during, patch);
        assert_eq!(applied.skipped.len(), 0);
        assert!(batch.record_applied_draft_patch(&r, live_during, &applied, &backups).unwrap());
        assert_eq!(
            applied.text,
            "# Ref\n\nDraft start.\nTyped during commit.\nSee [A](B.md).\n"
        );

        // Even more unrelated typing after rename:
        let live_after = "# Ref\n\nDraft start.\nTyped during commit.\nSee [A](B.md).\nTyped after.\n";
        let mut live_drafts = HashMap::new();
        live_drafts.insert(path_key(&r.to_string_lossy()), live_after.to_string());

        // Undo succeeds in memory, reverting [A](B.md) -> [A](A.md) while keeping BOTH sentences!
        let mut batch_clone = batch.clone();
        let (undone_mem, skipped_mem) = undo_last_move_recoverable(&mut batch_clone, &live_drafts, &backups).unwrap();
        assert!(skipped_mem.is_empty());
        assert_eq!(undone_mem.draft_patches.len(), 1);
        assert_eq!(
            undone_mem.draft_patches[0].text,
            "# Ref\n\nDraft start.\nTyped during commit.\nSee [A](A.md).\nTyped after.\n"
        );

        // Re-apply a rename on a fresh note and save the merged + post-rename-typed draft, then undo from disk!
        let r2 = root.join("Ref2.md");
        fs::write(&r2, "# Ref2\n\nSee [A](A.md).\n").unwrap();
        let snap2 = "# Ref2\n\nDraft start.\nSee [A](A.md).\n".to_string();
        let mut drafts2 = HashMap::new();
        drafts2.insert(path_key(&r2.to_string_lossy()), snap2.clone());
        let plan2 = test_plan_rename(&root, &root, "A.md", "B", &drafts2).unwrap();
        let out2 = test_exec_rename(&root, &plan2, true, &drafts2, &backups).unwrap();
        let mut batch2 = out2.undo.unwrap();
        let patch2 = &out2.draft_patches[0];
        let live2_during = "# Ref2\n\nDraft start.\nTyped during commit.\nSee [A](A.md).\n";
        let applied2 = apply_draft_patch_preserving_edits(live2_during, patch2);
        assert!(batch2.record_applied_draft_patch(&r2, live2_during, &applied2, &backups).unwrap());
        let live2_after = "# Ref2\n\nDraft start.\nTyped during commit.\nSee [A](B.md).\nTyped after.\n";
        let (_, saved_id) = library::save_note_with_identity(
            Some(&root),
            &r2,
            "# Ref2\n\nSee [A](A.md).\n",
            live2_after,
            &backups,
        )
        .unwrap()
        .unwrap();
        assert!(batch2.record_saved(&r2, Some(b"# Ref2\n\nSee [A](A.md).\n"), live2_after.as_bytes(), saved_id, &backups));
        let (undone_disk, skipped_disk) = undo_last_move_recoverable(&mut batch2, &HashMap::new(), &backups).unwrap();
        assert!(skipped_disk.is_empty());
        assert!(undone_disk.rewritten_paths.iter().any(|p| same_path_ci(p, &r2)));
        assert_eq!(
            fs::read_to_string(&r2).unwrap(),
            "# Ref2\n\nDraft start.\nTyped during commit.\nSee [A](A.md).\nTyped after.\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_post_backup_validation_keeps_the_previous_undo_record() {
        let dir = std::env::temp_dir().join(format!("marklore-renamefix-prevundo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let (backups, lmp) = (dir.join("backups"), dir.join("last-move.txt"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("A.md"), "# A\n").unwrap();
        fs::write(root.join("R.md"), "See [A](A.md).\n").unwrap();
        fs::write(&lmp, "previous undo record").unwrap();
        let plan = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        // The target name is taken before commit: validation fails with an error and keeps the old undo record.
        let taken = root.join("B.md");
        fs::write(&taken, "other").unwrap();
        let out = execute_library_rename(&root, scope, &plan, true, &HashMap::new(), &backups, Some(&lmp));
        assert!(out.is_err());
        assert!(root.join("A.md").exists());
        assert_eq!(fs::read_to_string(&lmp).unwrap(), "previous undo record");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_recovery_skips_active_and_locked_cross_process_journals() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix5-caselock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("Alpha.md");
        let lower_a = dir.join("alpha.md");
        fs::write(&a, "# Alpha\n").unwrap();

        // 1. In-process concurrency: recover_case_rename_temps running alongside two-hop never removes .meta.
        let dir_c = dir.clone();
        let rec_thread = std::thread::spawn(move || {
            let mut reports = Vec::new();
            for _ in 0..5 {
                reports.push(recover_case_rename_temps(&dir_c));
            }
            reports
        });
        relocate_case_only_two_hop_with(
            &a,
            &lower_a,
            None,
            |f, tmp, id| {
                std::thread::sleep(std::time::Duration::from_millis(15));
                relocate_single_step(f, tmp, id)
            },
            rename_no_replace,
        )
        .unwrap();
        for rep in rec_thread.join().unwrap() {
            assert!(rep.is_empty(), "concurrent recovery must not interfere: {rep:?}");
        }

        // 2. Cross-process journal: .marklore-case-<other_pid>-0.meta locked by another process is untouched.
        let other_pid = std::process::id().saturating_add(1_000_000);
        let locked_tmp = dir.join(format!(".marklore-case-{other_pid}-0"));
        let locked_meta = case_meta_path(&locked_tmp);
        fs::write(&locked_tmp, "# Beta\n").unwrap();
        let mut f = File::create_new(&locked_meta).unwrap();
        assert!(try_lock_exclusive(&f));
        f.write_all(format!("{CASE_JOURNAL_HEADER}\nBeta.md\nbeta.md\n").as_bytes()).unwrap();
        f.sync_all().unwrap();

        let rep_locked = recover_case_rename_temps(&dir);
        assert!(rep_locked.is_empty(), "locked live journal must stay untouched: {rep_locked:?}");
        assert!(locked_tmp.exists());
        assert!(locked_meta.exists());

        // Dropping the lock simulates crash: recovery now restores Beta.md and cleans .meta.
        drop(f);
        let rep_after = recover_case_rename_temps(&dir);
        assert_eq!(rep_after.restored.len(), 1);
        assert!(dir.join("Beta.md").exists());
        assert!(!locked_meta.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_journal_parses_through_locked_handle_and_cleans_orphan_meta() {
        let dir = std::env::temp_dir().join(format!("marklore-ixfix6-casehandle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let dead_pid = 999_999u32;
        let payload = dir.join(format!(".marklore-case-{dead_pid}-1"));
        let meta = case_meta_path(&payload);
        fs::write(&payload, "# Gamma\n").unwrap();
        fs::write(&meta, format!("{CASE_JOURNAL_HEADER}\nGamma.md\ngamma.md\n")).unwrap();

        let mut f = fs::OpenOptions::new().read(true).write(true).open(&meta).unwrap();
        assert!(try_lock_exclusive(&f));
        assert_eq!(
            parse_case_journal_file(&mut f),
            Some(("Gamma.md".to_string(), "gamma.md".to_string()))
        );
        drop(f);

        let orphan_meta = dir.join(format!(".marklore-case-{dead_pid}-2.meta"));
        fs::write(&orphan_meta, format!("{CASE_JOURNAL_HEADER}\nDelta.md\ndelta.md\n")).unwrap();

        let rep = recover_case_rename_temps(&dir);
        assert_eq!(rep.restored.len(), 1);
        assert!(rep.stranded.is_empty());
        assert!(dir.join("Gamma.md").exists());
        assert!(!meta.exists());
        assert!(!orphan_meta.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn draft_merge_allows_boundary_title_and_space_but_blocks_destination_change() {
        let base = "# Ref\n\nSee [A](A.md).\n".to_string();
        let patch = DraftPatch::from_texts(
            PathBuf::from("Ref.md"),
            base.clone(),
            "# Ref\n\nSee [A](B.md).\n".to_string(),
        );

        let with_title = apply_draft_patch_preserving_edits("# Ref\n\nSee [A](A.md \"Title\").\n", &patch);
        assert_eq!(with_title.skipped.len(), 0);
        assert_eq!(with_title.text, "# Ref\n\nSee [A](B.md \"Title\").\n");

        let with_space = apply_draft_patch_preserving_edits("# Ref\n\nSee [A]( A.md).\n", &patch);
        assert_eq!(with_space.skipped.len(), 0);
        assert_eq!(with_space.text, "# Ref\n\nSee [A]( B.md).\n");

        for changed in [
            "# Ref\n\nSee [A](A.md2).\n",
            "# Ref\n\nSee [A](A.md#sec).\n",
            "# Ref\n\nSee [A](X/A.md).\n",
            "# Ref\n\nSee [A](<A.md>).\n",
            "# Ref\n\nSee [A](A.md.\n",
        ] {
            let res = apply_draft_patch_preserving_edits(changed, &patch);
            assert_eq!(res.skipped.len(), 1, "expected conflict for {changed:?}");
            assert_eq!(res.text, changed);
        }
    }

    #[test]
    fn newly_dirty_tab_records_inverse_edit_and_undoes_in_memory_saved_or_discarded() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix6-newlydirty-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        let before_disk = "# Ref\n\nSee [A](A.md).\n";
        fs::write(&r, before_disk).unwrap();

        // 1. Dirty while rename runs, merge disk rewrite, then undo while still dirty.
        let plan = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out = test_exec_rename(&root, &plan, true, &HashMap::new(), &backups).unwrap();
        let mut batch = out.undo.unwrap();
        let (_, disk_before, disk_after) = out
            .disk_rewrites
            .iter()
            .find(|(p, _, _)| same_path_ci(p, &r))
            .unwrap();
        let merge_patch = DraftPatch::from_texts(r.clone(), disk_before.clone(), disk_after.clone());
        let live_during = "# Ref\n\nTyped.\nSee [A](A.md).\n";
        let applied = apply_draft_patch_preserving_edits(live_during, &merge_patch);
        assert_eq!(applied.skipped.len(), 0);
        assert!(batch.record_applied_draft_patch(&r, live_during, &applied, &backups).unwrap());

        let mut drafts = HashMap::new();
        drafts.insert(path_key(&r.to_string_lossy()), applied.text.clone());
        let (undone, skipped) = undo_last_move_recoverable(&mut batch.clone(), &drafts, &backups).unwrap();
        assert!(skipped.is_empty());
        assert!(dir.join("kb").join("A.md").exists());
        assert_eq!(fs::read_to_string(&r).unwrap(), before_disk);
        assert_eq!(undone.draft_patches.len(), 1);
        assert_eq!(undone.draft_patches[0].text, live_during);

        // 2. Re-run rename, save the newly-dirty draft, then undo from disk.
        let plan2 = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out2 = test_exec_rename(&root, &plan2, true, &HashMap::new(), &backups).unwrap();
        let mut batch2 = out2.undo.unwrap();
        let (_, d_before2, d_after2) = out2
            .disk_rewrites
            .iter()
            .find(|(p, _, _)| same_path_ci(p, &r))
            .unwrap();
        let patch2 = DraftPatch::from_texts(r.clone(), d_before2.clone(), d_after2.clone());
        let applied2 = apply_draft_patch_preserving_edits(live_during, &patch2);
        assert!(batch2.record_applied_draft_patch(&r, live_during, &applied2, &backups).unwrap());
        let (_, saved_id) = library::save_note_with_identity(
            Some(&root),
            &r,
            d_after2,
            &applied2.text,
            &backups,
        )
        .unwrap()
        .unwrap();
        assert!(batch2.record_saved(&r, Some(d_after2.as_bytes()), applied2.text.as_bytes(), saved_id, &backups));
        let (_, skipped2) = undo_last_move_recoverable(&mut batch2, &HashMap::new(), &backups).unwrap();
        assert!(skipped2.is_empty());
        assert_eq!(fs::read_to_string(&r).unwrap(), live_during);

        // 3. Re-run rename, record draft merge, then discard tab without saving and undo disk.
        fs::write(&r, before_disk).unwrap();
        let plan3 = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out3 = test_exec_rename(&root, &plan3, true, &HashMap::new(), &backups).unwrap();
        let mut batch3 = out3.undo.unwrap();
        let (_, d_before3, d_after3) = out3
            .disk_rewrites
            .iter()
            .find(|(p, _, _)| same_path_ci(p, &r))
            .unwrap();
        let patch3 = DraftPatch::from_texts(r.clone(), d_before3.clone(), d_after3.clone());
        let applied3 = apply_draft_patch_preserving_edits(live_during, &patch3);
        assert!(batch3.record_applied_draft_patch(&r, live_during, &applied3, &backups).unwrap());
        let (_, skipped3) = undo_last_move_recoverable(&mut batch3, &HashMap::new(), &backups).unwrap();
        assert!(skipped3.is_empty());
        assert_eq!(fs::read_to_string(&r).unwrap(), before_disk);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_tab_merged_to_disk_rewrite_skips_extra_draft_undo_and_undoes() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix7-cleanmerge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        let before_disk = "# Ref\n\n[A1](A.md) and [A2](A.md).\n";
        fs::write(&r, before_disk).unwrap();

        let plan = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out = test_exec_rename(&root, &plan, true, &HashMap::new(), &backups).unwrap();
        let mut batch = out.undo.unwrap();
        let (_, disk_before, disk_after) = out
            .disk_rewrites
            .iter()
            .find(|(p, _, _)| same_path_ci(p, &r))
            .unwrap();
        assert_eq!(disk_before, before_disk);
        assert_eq!(disk_after, "# Ref\n\n[A1](B.md) and [A2](B.md).\n");

        // User manually changed the first link while the worker ran; merge updates the second,
        // leaving the draft identical to the checked disk rewrite.
        let live_before = "# Ref\n\n[A1](B.md) and [A2](A.md).\n";
        let patch = DraftPatch::from_texts(r.clone(), disk_before.clone(), disk_after.clone());
        let applied = apply_draft_patch_preserving_edits(live_before, &patch);
        assert_eq!(applied.text, *disk_after);
        assert!(!applied.applied_edits.is_empty());

        let changed = batch
            .record_applied_draft_patch(&r, live_before, &applied, &backups)
            .unwrap();
        assert!(changed);
        assert!(batch.draft_undos.is_empty());
        let rec = batch
            .writes
            .iter()
            .find(|w| same_path_ci(&w.path, &r))
            .unwrap();
        assert_eq!(rec.inverse_edits.len(), 1);
        assert!(rec.after_backup.as_ref().is_some_and(|p| p.is_file()));
        assert_eq!(UndoBatch::parse(&batch.serialize()), Some(batch.clone()));

        // Case 1: tab stays clean -> checked disk restore.
        let mut clean_batch = batch.clone();
        let (clean_out, skipped) =
            undo_last_move_recoverable(&mut clean_batch, &HashMap::new(), &backups).unwrap();
        assert!(skipped.is_empty());
        assert!(clean_out.draft_patches.is_empty());
        assert!(a.exists());
        assert_eq!(fs::read_to_string(&r).unwrap(), before_disk);

        // Re-apply forward rename for Case 2 & Case 3.
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r, before_disk).unwrap();
        let plan2 = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out2 = test_exec_rename(&root, &plan2, true, &HashMap::new(), &backups).unwrap();
        let mut batch2 = out2.undo.unwrap();
        assert!(
            batch2
                .record_applied_draft_patch(&r, live_before, &applied, &backups)
                .unwrap()
        );

        // Case 2: tab becomes dirty after merge with unrelated typing -> restores link while keeping typing.
        let dirty_after = "# Ref\n\n[A1](B.md) and [A2](B.md).\n\nTyped after merge.\n";
        let mut dirty_drafts = HashMap::new();
        dirty_drafts.insert(path_key(&r.to_string_lossy()), dirty_after.to_string());
        let mut dirty_batch = batch2.clone();
        let (dirty_out, skipped_dirty) =
            undo_last_move_recoverable(&mut dirty_batch, &dirty_drafts, &backups).unwrap();
        assert!(skipped_dirty.is_empty());
        assert!(a.exists());
        assert_eq!(fs::read_to_string(&r).unwrap(), before_disk);
        assert_eq!(dirty_out.draft_patches.len(), 1);
        assert_eq!(
            dirty_out.draft_patches[0].text,
            "# Ref\n\n[A1](B.md) and [A2](A.md).\n\nTyped after merge.\n"
        );

        // Case 3: tab edits the merged link itself -> moved note restores and conflicting draft skips safely.
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r, before_disk).unwrap();
        let plan3 = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out3 = test_exec_rename(&root, &plan3, true, &HashMap::new(), &backups).unwrap();
        let mut batch3 = out3.undo.unwrap();
        assert!(
            batch3
                .record_applied_draft_patch(&r, live_before, &applied, &backups)
                .unwrap()
        );
        let conflict_after = "# Ref\n\n[A1](B.md) and [A2](C.md).\n";
        let mut conflict_drafts = HashMap::new();
        conflict_drafts.insert(path_key(&r.to_string_lossy()), conflict_after.to_string());
        let (_, skipped_conflict) =
            undo_last_move_recoverable(&mut batch3, &conflict_drafts, &backups).unwrap();
        assert!(a.exists());
        assert_eq!(skipped_conflict, vec!["Ref.md".to_string()]);
        assert_eq!(fs::read_to_string(&r).unwrap(), *disk_after);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_3000_links_with_unrelated_edit_is_fast_and_exact() {
        let mut base = String::from("# Note\n\n");
        let mut after = String::from("# Note\n\n");
        let mut edits = Vec::with_capacity(3000);
        for i in 0..3000 {
            let line = format!("- [L{i}](A.md)\n");
            let offset = base.len() + format!("- [L{i}](").len();
            base.push_str(&line);
            after.push_str(&format!("- [L{i}](B.md)\n"));
            edits.push(TextPatchEdit {
                start: offset,
                end: offset + "A.md".len(),
                old: "A.md".to_string(),
                new: "B.md".to_string(),
            });
        }
        let live = base.replacen("# Note\n\n", "# Note\n\nTyped.\n", 1);
        let expected = after.replacen("# Note\n\n", "# Note\n\nTyped.\n", 1);

        let single_patch = DraftPatch::from_edits(
            PathBuf::from("Note.md"),
            base.clone(),
            after.clone(),
            vec![TextPatchEdit {
                start: "# Note\n\n".len(),
                end: base.len(),
                old: base["# Note\n\n".len()..].to_string(),
                new: after["# Note\n\n".len()..].to_string(),
            }],
        );
        let t0 = std::time::Instant::now();
        let res_single = apply_draft_patch_preserving_edits(&live, &single_patch);
        let single_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(res_single.skipped.len(), 0);
        assert_eq!(res_single.text, expected);

        let multi_patch = DraftPatch::from_edits(PathBuf::from("Note.md"), base, after, edits);
        let t1 = std::time::Instant::now();
        let res_multi = apply_draft_patch_preserving_edits(&live, &multi_patch);
        let multi_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(res_multi.skipped.len(), 0);
        assert_eq!(res_multi.applied_edits.len(), 3000);
        assert_eq!(res_multi.text, expected);

        eprintln!("MERGE_3000_LINKS: single={single_ms:.2}ms multi={multi_ms:.2}ms");
    }

    #[test]
    fn create_and_remove_folder_handles_initial_file_and_rollback() {
        // A directory of our own, created exclusively: removing it at the end
        // can never take a pre-existing one with it.
        let dir = (0..)
            .map(|n| std::env::temp_dir().join(format!("marklore-treeops-folder-{}-{n}", std::process::id())))
            .find(|d| match fs::create_dir(d) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
                r => r.map(|_| true).unwrap(),
            })
            .unwrap();
        let root = dir.join("kb");
        let outside = dir.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        // While another tree write holds the lock, creation waits for it, then runs.
        let waited = {
            let held = lock_tree_writes();
            let (r, f) = (root.clone(), root.clone());
            let waiter = std::thread::spawn(move || create_folder(&r, &f, "Waited", None));
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(!root.join("Waited").exists());
            drop(held);
            waiter.join().unwrap()
        };
        assert!(waited.unwrap().is_dir());

        // Plain folder creation and duplicate rejection.
        let sub = create_folder_under_lock(&root, &root, "Sub", None).unwrap();
        assert!(sub.is_dir());
        assert!(matches!(
            create_folder_under_lock(&root, &root, "Sub", None),
            Err(FolderCreateError::AlreadyExists(ref s)) if s == "Sub"
        ));
        assert!(matches!(
            create_folder_under_lock(&root, &outside, "Bad", None),
            Err(FolderCreateError::InvalidPath(_))
        ));

        // Rollback removes a newly created folder when initial_file fails validation.
        assert!(matches!(
            create_folder_under_lock(&root, &root, "RolledBack", Some(("../bad.md", b"# x\n"))),
            Err(FolderCreateError::InvalidPath(_))
        ));
        assert!(!root.join("RolledBack").exists());

        // A name the library hides is refused before anything is created.
        assert!(matches!(
            create_folder_under_lock(&root, &root, "node_modules", Some(("_目录.md", b"# x\n"))),
            Err(FolderCreateError::InvalidPath(_))
        ));
        assert!(!root.join("node_modules").exists());

        // Pre-existing folder is reused for initial_file and preserved if initial_file fails.
        let existing_empty = create_folder_under_lock(&root, &root, "PreExisting", None).unwrap();
        assert!(matches!(
            create_folder_under_lock(&root, &root, "PreExisting", Some(("../bad.md", b"# x\n"))),
            Err(FolderCreateError::InvalidPath(_))
        ));
        assert!(existing_empty.is_dir());
        let with_idx = create_folder_under_lock(&root, &root, "PreExisting", Some(("_目录.md", b"# Pre\n"))).unwrap();
        assert_eq!(fs::read_to_string(with_idx.join("_目录.md")).unwrap(), "# Pre\n");
        assert!(matches!(
            create_folder_under_lock(&root, &root, "PreExisting", Some(("_目录.md", b"# Overwrite\n"))),
            Err(FolderCreateError::AlreadyExists(ref s)) if s == "PreExisting/_目录.md"
        ));
        assert_eq!(fs::read_to_string(with_idx.join("_目录.md")).unwrap(), "# Pre\n");

        // Pre-existing file at folder path is rejected without overwriting.
        fs::write(root.join("Occupied"), b"file").unwrap();
        assert!(matches!(
            create_folder_under_lock(&root, &root, "Occupied", Some(("_目录.md", b"# x\n"))),
            Err(FolderCreateError::AlreadyExists(ref s)) if s == "Occupied"
        ));

        // remove_empty_folder removes empty subfolder, rejects non-empty, root, and outside.
        assert!(remove_empty_folder(&root, &root).is_err());
        assert!(remove_empty_folder(&root, &outside).is_err());
        assert!(remove_empty_folder(&root, &with_idx).is_err());
        assert!(with_idx.join("_目录.md").is_file());
        remove_empty_folder(&root, &sub).unwrap();
        assert!(!sub.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_drops_saved_inverse_for_replacement_note() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-ixfix8-invdrop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        let before_disk = "# Ref\n\n[A1](A.md) and [A2](A.md).\n";
        fs::write(&r, before_disk).unwrap();

        let plan = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out = test_exec_rename(&root, &plan, true, &HashMap::new(), &backups).unwrap();
        let mut batch = out.undo.unwrap();
        let (_, disk_before, disk_after) = out
            .disk_rewrites
            .iter()
            .find(|(p, _, _)| same_path_ci(p, &r))
            .unwrap();
        let live_before = "# Ref\n\n[A1](B.md) and [A2](A.md).\n";
        let patch = DraftPatch::from_texts(r.clone(), disk_before.clone(), disk_after.clone());
        let applied = apply_draft_patch_preserving_edits(live_before, &patch);
        assert!(batch
            .record_applied_draft_patch(&r, live_before, &applied, &backups)
            .unwrap());

        // Scenario 1 (review-ixfix8 #2): replacement note with same two links + extra paragraph
        // saved over Ref.md, then dirty draft edits it with another sentence.
        let replacement = "# Ref\n\n[A1](B.md) and [A2](B.md).\n\nReplacement paragraph.\n";
        fs::write(&r, replacement).unwrap();
        let mut drafts = HashMap::new();
        drafts.insert(
            path_key(&r.to_string_lossy()),
            format!("{replacement}\nExtra sentence.\n"),
        );
        let mut batch1 = batch.clone();
        let (undone1, skipped1) =
            undo_last_move_recoverable(&mut batch1, &drafts, &backups).unwrap();
        assert!(a.exists());
        assert_eq!(skipped1, vec!["Ref.md".to_string()]);
        assert!(undone1.draft_patches.is_empty());
        assert_eq!(fs::read_to_string(&r).unwrap(), replacement);

        // Scenario 2: externally recreate Ref.md with identical `after` bytes (new FileIdentity)
        // plus dirty draft -> identity check on destination skips Ref.md and drops draft patch.
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r, before_disk).unwrap();
        let plan2 = test_plan_rename(&root, &root, "A.md", "B", &HashMap::new()).unwrap();
        let out2 = test_exec_rename(&root, &plan2, true, &HashMap::new(), &backups).unwrap();
        let mut batch2 = out2.undo.unwrap();
        assert!(batch2
            .record_applied_draft_patch(&r, live_before, &applied, &backups)
            .unwrap());
        replace_keeping_old(&r, &dir.join("held.md"), |p| create_file_atomic_no_replace(p, disk_after.as_bytes()).unwrap());
        let mut drafts2 = HashMap::new();
        drafts2.insert(
            path_key(&r.to_string_lossy()),
            format!("{disk_after}\nTyped in replacement.\n"),
        );
        let (undone2, skipped2) =
            undo_last_move_recoverable(&mut batch2, &drafts2, &backups).unwrap();
        assert!(a.exists());
        assert_eq!(skipped2, vec!["Ref.md".to_string()]);
        assert!(undone2.draft_patches.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_refuses_draft_inverse_on_replaced_note() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-tw2-draftid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r, "# Ref\n\nOriginal [A](A.md).\n").unwrap();

        let dirty = "# Ref\n\nUnsaved draft [A](A.md).\n".to_string();
        let mut drafts = HashMap::new();
        drafts.insert(path_key(&r.to_string_lossy()), dirty);

        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let out = test_exec_rename(&root, &plan, true, &drafts, &backups).unwrap();
        let mut batch = out.undo.unwrap();
        assert_eq!(out.draft_patches.len(), 1);

        // Close Ref.md without saving, then replace it with a different note holding the same link.
        let replacement = "# Replaced\n\nDifferent [A](B.md).\n";
        fs::remove_file(&r).unwrap();
        fs::write(&r, replacement).unwrap();

        let mut replacement_drafts = HashMap::new();
        replacement_drafts.insert(
            path_key(&r.to_string_lossy()),
            format!("{replacement}\nExtra sentence.\n"),
        );
        let (undone, skipped) =
            undo_last_move_recoverable(&mut batch, &replacement_drafts, &backups).unwrap();
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert_eq!(skipped, vec!["Ref.md".to_string()]);
        assert!(undone.draft_patches.is_empty());
        assert_eq!(fs::read_to_string(&r).unwrap(), replacement);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_and_undo_v1_sidecar_preserves_verifiable_actions_and_refuses_unverified_inverses() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-tw2-v1sidecar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let b = root.join("B.md");
        let clean_ref = root.join("CleanRef.md");
        let dirty_ref = root.join("DirtyRef.md");
        fs::write(&b, "# B\n").unwrap();
        let move_id = path_identity(&b).unwrap();
        let clean_before = "# Clean\n\nSee [A](A.md).\n";
        let clean_after = "# Clean\n\nSee [A](B.md).\n";
        fs::write(&clean_ref, clean_after).unwrap();
        let clean_bk = backups::backup(&backups, &clean_ref, clean_before.as_bytes()).unwrap();
        let clean_ab = backups::backup(&backups, &clean_ref, clean_after.as_bytes()).unwrap();

        let dirty_before = "# Dirty\n\nSee [A](A.md).\n";
        let dirty_after = "# Dirty\n\nSee [A](B.md).\n";
        fs::write(&dirty_ref, dirty_before).unwrap();
        let dirty_bk = backups::backup(&backups, &dirty_ref, dirty_before.as_bytes()).unwrap();
        let dirty_ab = backups::backup(&backups, &dirty_ref, dirty_after.as_bytes()).unwrap();

        let id_cols = |id: &FileIdentity| {
            let (secs, nanos) = match id.modified {
                Some(t) => {
                    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap();
                    (d.as_secs().to_string(), d.subsec_nanos().to_string())
                }
                None => ("-".to_string(), "-".to_string()),
            };
            format!("{}\t{}\t{}\t{secs}\t{nanos}", id.volume_or_dev, id.file_id, id.size)
        };
        let esc = |p: &Path| super::super::undo_escape(&p.to_string_lossy());
        let v1_text = format!(
            "marklore-last-move 1\n\
             kind\trename\tA.md\tB.md\n\
             links\t1\n\
             move\t{}\t{}\n\
             move_id\t0\t{}\n\
             write\t{}\t{}\t{}\t{}\n\
             write_after\t0\t{}\n\
             write_edit\t0\t16\t20\tB.md\tA.md\n\
             draft\t{}\t{}\t{}\t{}\n\
             draft_after\t0\t{}\n\
             draft_edit\t0\t16\t20\tB.md\tA.md\n",
            esc(&a),
            esc(&b),
            id_cols(&move_id),
            esc(&clean_ref),
            backups::sha256_hex(clean_before.as_bytes()),
            backups::sha256_hex(clean_after.as_bytes()),
            esc(&clean_bk),
            esc(&clean_ab),
            esc(&dirty_ref),
            backups::sha256_hex(dirty_before.as_bytes()),
            backups::sha256_hex(dirty_after.as_bytes()),
            esc(&dirty_bk),
            esc(&dirty_ab),
        );
        let mut batch = UndoBatch::parse(&v1_text).expect("v1 sidecar should parse");
        assert_eq!(batch.move_ids, vec![Some(move_id)]);
        assert_eq!(batch.writes.len(), 1);
        assert_eq!(batch.writes[0].inverse_edits.len(), 1);
        assert_eq!(batch.draft_undos.len(), 1);
        assert_eq!(batch.draft_undos[0].inverse_edits.len(), 1);

        let mut drafts = HashMap::new();
        drafts.insert(
            path_key(&dirty_ref.to_string_lossy()),
            format!("{dirty_after}\nExtra.\n"),
        );
        let (undone, skipped) =
            undo_last_move_recoverable(&mut batch, &drafts, &backups).unwrap();
        assert!(a.exists());
        assert!(!b.exists());
        assert_eq!(fs::read_to_string(&clean_ref).unwrap(), clean_before);
        assert_eq!(skipped, vec!["DirtyRef.md".to_string()]);
        assert!(undone.draft_patches.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn title_only_rename_refuses_replaced_source_instead_of_adopting_identity() {
        let dir = std::env::temp_dir().join(format!("marklore-tw2-titleonly-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        fs::write(&a, "# Different\n").unwrap();

        let drafts = HashMap::new();
        let plan = test_plan_rename(&root, &root, "A.md", "A", &drafts).unwrap();
        assert_eq!(plan.source, plan.target);
        assert!(plan.heading.is_some());
        assert!(plan.source_id.is_some());

        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let replacement = "# Different\n\nReplacement.\n";
        let err = execute_library_rename_with_hooks(
            Some(&root),
            scope,
            &plan,
            true,
            &drafts,
            true,
            &backups,
            None,
            hooks(
                || {
                    fs::remove_file(&a).unwrap();
                    fs::write(&a, replacement).unwrap();
                },
                || {},
                |_, _| {},
            ),
        )
        .unwrap_err();
        assert!(err.to_string().contains("修改或替换"), "unexpected: {err}");
        assert_eq!(fs::read_to_string(&a).unwrap(), replacement);

        let _ = fs::remove_dir_all(&dir);
    }

    /// The note replaced by the same bytes while it is rewritten, whether
    /// moved aside or deleted (the rewrite holds it open, so a deleted note's
    /// number cannot pass to its replacement), is left alone.
    #[test]
    fn rewrite_note_refuses_identical_byte_replacement() {
        let dir = std::env::temp_dir().join(format!("marklore-tw2-rewrite-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let note = root.join("Note.md");
        let orig_text = "# Note\n\nSee [Missing](Missing.md).\n";

        for deleted in [false, true] {
            fs::write(&note, orig_text).unwrap();
            let err = rewrite_note(&note, &backups, |t| {
                let recreate = |p: &Path| {
                    create_file_atomic_no_replace_with_id_locked(p, orig_text.as_bytes()).unwrap();
                };
                if deleted {
                    fs::remove_file(&note).unwrap();
                    recreate(&note);
                } else {
                    replace_keeping_old(&note, &dir.join("held.md"), recreate);
                }
                Some(t.replace("Missing.md", "Fixed.md"))
            })
            .unwrap_err();
            assert!(err.contains("修改或替换"), "deleted {deleted}, unexpected: {err}");
            assert_eq!(fs::read_to_string(&note).unwrap(), orig_text);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewrite_note_ends_added_lines_as_the_note_does() {
        let dir = std::env::temp_dir().join(format!("marklore-core3-added-eol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let note = root.join("Note.md");

        // A line added after the last one: an empty range of the note.
        fs::write(&note, "# Note\r\n\r\nSee [A](A.md).\r\n").unwrap();
        rewrite_note(&note, &backups, |t| Some(format!("{t}Also [B](B.md).\n"))).unwrap().expect("rewritten");
        assert_eq!(fs::read_to_string(&note).unwrap(), "# Note\r\n\r\nSee [A](A.md).\r\nAlso [B](B.md).\r\n");

        // A line split in two, and a line added to a last line without a line end.
        fs::write(&note, "a\r\nb [x](x.md) c\r\nlast").unwrap();
        rewrite_note(&note, &backups, |t| Some(t.replace(" c\n", "\nc\n").replace("last", "last\nmore")))
            .unwrap()
            .expect("rewritten");
        assert_eq!(fs::read_to_string(&note).unwrap(), "a\r\nb [x](x.md)\r\nc\r\nlast\r\nmore");

        // Each changed range on its own: the lines around keep their own ends.
        for (raw, updated, expected) in [
            ("a\r\nb\r\n", "a\nnew\nb\n", "a\r\nnew\r\nb\r\n"),
            ("a\nb\r\nc\n", "a\nb\nc\nnew\n", "a\nb\r\nc\nnew\r\n"),
            ("a\rb\r", "a\rb\rnew\n", "a\rb\rnew\n"),
            ("a\nb", "a\nb\nnew", "a\nb\nnew"),
        ] {
            let updated = updated.replace('\r', "\n");
            assert_eq!(change_lines(raw, |_| Some(updated)).as_deref(), Some(expected), "{raw:?}");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_refuses_when_prepared_rewrite_drifts_before_first_change() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-tw2-pre-drift-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let (backups, lmp) = (dir.join("backups"), dir.join("last-move.txt"));
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r, "# Ref\n\nSee [A](A.md).\n").unwrap();
        fs::write(&lmp, "previous-undo").unwrap();

        let drafts = HashMap::new();
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let external = "# Ref\n\nExternal edit [A](A.md).\n";
        let err = execute_library_rename_with_hooks(
            Some(&root),
            scope,
            &plan,
            true,
            &drafts,
            true,
            &backups,
            Some(&lmp),
            hooks(
                || {},
                || fs::write(&r, external).unwrap(),
                |_, _| {},
            ),
        )
        .unwrap_err();
        assert!(err.to_string().contains("刚被修改"), "unexpected: {err}");
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert_eq!(fs::read_to_string(&r).unwrap(), external);
        assert_eq!(fs::read_to_string(&lmp).unwrap(), "previous-undo");

        let _ = fs::remove_dir_all(&dir);
    }

    /// The backups succeed and the replacements fail: on Windows the file is
    /// open in another program, elsewhere its folder is away when they start.
    #[test]
    fn a_batch_that_wrote_nothing_keeps_the_earlier_undo_record() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-wrote-nothing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (root, away) = (dir.join("kb"), dir.join("away"));
        let (backups, lmp) = (dir.join("backups"), dir.join("last-move.txt"));
        write_tree(&root, &[
            ("Earlier.md", "# Earlier\n"), ("Dest/", ""), ("New.md", "# Old\n"),
            ("Names/SUMMARY.md", "- [Wrong](Right.md)\n"), ("Names/Right.md", "# Right\n"),
        ]);
        #[cfg(windows)]
        let open_elsewhere = |file: &Path| {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(file).unwrap()
        };
        #[cfg(not(windows))]
        let open_elsewhere = |file: &Path| File::open(file).unwrap();
        let bring_back = || {
            if cfg!(not(windows)) {
                fs::rename(&away, &root).unwrap();
            }
        };

        let drafts = HashMap::new();
        let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
        let plan = plan_library_move(&root, &root.join("Earlier.md"), &root.join("Dest"), &drafts, scope).unwrap();
        execute_library_move_with_undo(scope, &plan, false, true, &drafts, &backups, Some(&lmp)).unwrap();
        let earlier = UndoBatch::load(&lmp).unwrap();
        let take_away = |_: usize, _: &Path| {
            // The backup was made: this batch's own record is on disk already.
            assert_ne!(UndoBatch::load(&lmp).unwrap(), earlier);
            if cfg!(not(windows)) {
                fs::rename(&root, &away).unwrap();
            }
        };

        let plan = test_plan_rename(&root, &root, "New.md", "New", &drafts).unwrap();
        let held = open_elsewhere(&root.join("New.md"));
        let CommitRenameOutcome::Committed(out) = execute_library_rename_with_hooks(
            Some(&root), scope, &plan, true, &drafts, true, &backups, Some(&lmp),
            hooks(|| {}, || {}, take_away),
        ).unwrap() else { panic!("unchanged plan") };
        drop(held);
        bring_back();
        assert_eq!(out.failed, ["New.md"]);
        assert!(out.undo.is_none());
        assert_eq!(UndoBatch::load(&lmp).as_ref(), Some(&earlier));

        let held = open_elsewhere(&root.join("Names/SUMMARY.md"));
        let (out, _) = execute_unify_with_undo_hook(
            &root, &root.join("Names"), false, None, None, &drafts, &backups, Some(&lmp),
            take_away, || {},
        ).unwrap();
        drop(held);
        bring_back();
        assert_eq!(out.failed, ["SUMMARY.md"]);
        assert!(out.undo.is_none());
        let mut kept = UndoBatch::load(&lmp).unwrap();
        assert_eq!(kept, earlier);

        undo_last_move_recoverable(&mut kept, &drafts, &backups).unwrap();
        assert!(root.join("Earlier.md").exists());
        assert!(!root.join("Dest/Earlier.md").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_rolls_back_move_and_prior_writes_on_late_drift() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-tw2-late-drift-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let (backups, lmp) = (dir.join("backups"), dir.join("last-move.txt"));
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r1 = root.join("Ref1.md");
        let r2 = root.join("Ref2.md");
        fs::write(&a, "# A\n").unwrap();
        let r1_orig = "# Ref1\n\nSee [A](A.md).\n";
        let r2_orig = "# Ref2\n\nSee [A](A.md).\n";
        fs::write(&r1, r1_orig).unwrap();
        fs::write(&r2, r2_orig).unwrap();
        fs::write(&lmp, "previous-undo").unwrap();

        let drafts = HashMap::new();
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let external = "# Drifted\n\nExternal edit [A](A.md).\n";
        let mut drifted: Option<PathBuf> = None;
        let err = execute_library_rename_with_hooks(
            Some(&root),
            scope,
            &plan,
            true,
            &drafts,
            true,
            &backups,
            Some(&lmp),
            hooks(
                || {},
                || {},
                |idx, path| {
                    if idx == 1 {
                        drifted = Some(path.to_path_buf());
                        fs::write(path, external).unwrap();
                    }
                },
            ),
        )
        .unwrap_err();
        assert!(err.to_string().contains("刚被修改"), "unexpected: {err}");
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        let drifted = drifted.expect("second write should run");
        assert_eq!(fs::read_to_string(&drifted).unwrap(), external);
        let (other, other_orig) = if same_path_ci(&drifted, &r2) {
            (&r1, r1_orig)
        } else {
            (&r2, r2_orig)
        };
        assert_eq!(fs::read_to_string(other).unwrap(), other_orig);
        assert_eq!(fs::read_to_string(&lmp).unwrap(), "previous-undo");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_file_atomic_no_replace_waits_while_write_lock_held() {
        let dir = std::env::temp_dir().join(format!("marklore-tw2-trycreate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("Page.md");

        let guard = lock_tree_writes();
        let d = dest.clone();
        let waiter = std::thread::spawn(move || create_file_atomic_no_replace_with_id(&d, b"# Page\n"));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!dest.exists());
        drop(guard);

        let created = waiter.join().unwrap().expect("creation runs once the lock is free");
        assert_eq!(created.size, 7);
        assert_eq!(fs::read_to_string(&dest).unwrap(), "# Page\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_draft_updates_and_save_waits_for_tree_write_lock() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-tw2-deferlock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let (backups, lmp) = (dir.join("backups"), dir.join("last-move.txt"));
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r = root.join("Ref.md");
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r, "# Ref\n\nSee [A](A.md).\n").unwrap();

        let snap = "# Ref\n\nDraft start.\nSee [A](A.md).\n".to_string();
        let mut drafts = HashMap::new();
        drafts.insert(path_key(&r.to_string_lossy()), snap);
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let out = test_exec_rename(&root, &plan, true, &drafts, &backups).unwrap();
        let mut batch = out.undo.unwrap();
        let live_before = "# Ref\n\nDraft start.\nConcurrent.\nSee [A](A.md).\n".to_string();
        let applied = apply_draft_patch_preserving_edits(&live_before, &out.draft_patches[0]);

        let guard = lock_tree_writes();
        let r_c = r.clone();
        let backups_c = backups.clone();
        let lmp_c = lmp.clone();
        let handle = std::thread::spawn(move || {
            batch
                .apply_draft_updates_and_save(&[(r_c, live_before, applied)], &backups_c, &lmp_c)
                .unwrap();
            batch
        });
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(!lmp.exists(), "deferred undo wrote sidecar while write lock was held");
        drop(guard);

        let updated = handle.join().unwrap();
        assert!(lmp.exists());
        assert_eq!(UndoBatch::load(&lmp), Some(updated));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unify_pre_undo_recovers_moved_and_rewritten_note_after_exit_before_final_save() {
        let dir = std::env::temp_dir().join(format!("marklore-treesafe-unify-preundo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let (backups, lmp) = (dir.join("backups"), dir.join("last-move.txt"));
        fs::create_dir_all(&root).unwrap();
        let old_note = root.join("old.md");
        let new_note = root.join("Target Title.md");
        let keep_note = root.join("Keep.md");
        let idx = root.join("_目录.md");
        let old_bytes = b"Body without heading.\n";
        let keep_bytes = b"# Keep\r\n\r\nUninvolved note stays exact.\r\n";
        let idx_bytes = b"# Root\n\n- [Target Title](old.md)\n- [Keep](Keep.md)\n";
        fs::write(&old_note, old_bytes).unwrap();
        fs::write(&keep_note, keep_bytes).unwrap();
        fs::write(&idx, idx_bytes).unwrap();

        let pre_move_id = path_identity(&old_note).unwrap();
        let mut captured_pre_undo = None;
        let (outcome, count) = execute_unify_with_undo_hook(
            &root,
            &root,
            false,
            None,
            None,
            &HashMap::new(),
            &backups,
            Some(&lmp),
            |_, _| {},
            || {
                // Capture pre_undo right after atomic disk rewrites, before final undo save.
                captured_pre_undo = UndoBatch::load(&lmp);
            },
        )
        .unwrap();
        assert_eq!(count, 1);
        assert!(new_note.exists());
        assert!(!old_note.exists());
        assert_eq!(fs::read(&keep_note).unwrap(), keep_bytes);

        let mut pre_undo = captured_pre_undo.expect("pre_undo must be saved before moves");
        assert_eq!(pre_undo.move_ids, vec![Some(pre_move_id.clone())]);
        assert!(pre_undo.writes.iter().any(|w| same_path_ci(&w.path, &new_note) && w.after_id.is_none()));
        assert_ne!(path_identity(&new_note).as_ref(), Some(&pre_move_id));

        // Simulate app restart after crash between atomic rewrite and final undo save.
        let (undone, skipped) =
            undo_last_move_recoverable(&mut pre_undo, &HashMap::new(), &backups).unwrap();
        assert!(skipped.is_empty(), "expected clean undo: {skipped:?}");
        assert_eq!(undone.moves.len(), 1);
        assert!(old_note.exists());
        assert!(!new_note.exists());
        assert_eq!(fs::read(&old_note).unwrap(), old_bytes);
        assert_eq!(fs::read(&idx).unwrap(), idx_bytes);
        assert_eq!(fs::read(&keep_note).unwrap(), keep_bytes);

        // Final saved undo still rejects an external byte-identical replacement after commit.
        let _ = outcome;
        let (out2, _) = execute_unify_with_undo(
            &root,
            &root,
            false,
            None,
            None,
            &HashMap::new(),
            &backups,
            Some(&lmp),
        )
        .unwrap();
        let mut final_undo = out2.undo.expect("final undo");
        let rewritten_bytes = fs::read(&new_note).unwrap();
        fs::remove_file(&new_note).unwrap();
        create_file_atomic_no_replace(&new_note, &rewritten_bytes).unwrap();
        let err = undo_last_move_recoverable(&mut final_undo, &HashMap::new(), &backups).unwrap_err();
        assert!(err.to_string().contains("修改或替换"), "unexpected: {err}");
        assert_eq!(fs::read(&keep_note).unwrap(), keep_bytes);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_refuses_when_external_sync_adds_new_link_during_backup_prep() {
        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-treesafe-extlink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let (backups, lmp) = (dir.join("backups"), dir.join("last-move.txt"));
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let unlinked = root.join("Unlinked.md");
        let keep = root.join("Keep.md");
        let keep_bytes = b"# Keep\r\n\r\nUntouched bytes.\r\n";
        fs::write(&a, "# A\n").unwrap();
        fs::write(&unlinked, "# Unlinked\n\nNo links yet.\n").unwrap();
        fs::write(&keep, keep_bytes).unwrap();
        fs::write(&lmp, "previous-undo").unwrap();

        let drafts = HashMap::new();
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        assert!(plan.affected.is_empty());
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };

        // Case 1: external sync adds a link into an existing previously-unlinked note during backup prep.
        let added_link = "# Unlinked\n\nSynced [A](A.md).\n";
        let err = execute_library_rename_with_hooks(
            Some(&root),
            scope,
            &plan,
            true,
            &drafts,
            true,
            &backups,
            Some(&lmp),
            hooks(
                || {},
                || fs::write(&unlinked, added_link).unwrap(),
                |_, _| {},
            ),
        )
        .unwrap_err();
        assert!(err.to_string().contains("刚被修改"), "unexpected: {err}");
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert_eq!(fs::read_to_string(&unlinked).unwrap(), added_link);
        assert_eq!(fs::read_to_string(&lmp).unwrap(), "previous-undo");
        assert_eq!(fs::read(&keep).unwrap(), keep_bytes);

        // Reset Unlinked.md and test Case 2: external sync creates a brand-new note linking to A.md.
        fs::write(&unlinked, "# Unlinked\n\nNo links yet.\n").unwrap();
        let synced = root.join("Synced.md");
        let synced_text = "# Synced\n\nPoints at [A](A.md).\n";
        let err2 = execute_library_rename_with_hooks(
            Some(&root),
            scope,
            &plan,
            true,
            &drafts,
            true,
            &backups,
            Some(&lmp),
            hooks(
                || {},
                || fs::write(&synced, synced_text).unwrap(),
                |_, _| {},
            ),
        )
        .unwrap_err();
        assert!(err2.to_string().contains("刚被修改"), "unexpected: {err2}");
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert_eq!(fs::read_to_string(&synced).unwrap(), synced_text);
        assert_eq!(fs::read_to_string(&lmp).unwrap(), "previous-undo");
        assert_eq!(fs::read(&keep).unwrap(), keep_bytes);

        // Case 3: external sync adds A.md into an initially-unmodified _目录.md during backup prep.
        fs::remove_file(&synced).unwrap();
        let idx = root.join("_目录.md");
        let idx_orig = "# Root\n\n- [Keep](Keep.md)\n";
        fs::write(&idx, idx_orig).unwrap();
        let plan_with_idx = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let idx_synced = "# Root\n\n- [Keep](Keep.md)\n- [A](A.md)\n";
        let err3 = execute_library_rename_with_hooks(
            Some(&root),
            scope,
            &plan_with_idx,
            true,
            &drafts,
            true,
            &backups,
            Some(&lmp),
            hooks(
                || {},
                || fs::write(&idx, idx_synced).unwrap(),
                |_, _| {},
            ),
        )
        .unwrap_err();
        assert!(err3.to_string().contains("刚被修改"), "unexpected: {err3}");
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert_eq!(fs::read_to_string(&idx).unwrap(), idx_synced);
        assert_eq!(fs::read_to_string(&lmp).unwrap(), "previous-undo");
        assert_eq!(fs::read(&keep).unwrap(), keep_bytes);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_repair_relocate_same_root_other_root_other_drive_and_missing() {
        let dir = std::env::temp_dir().join(format!("marklore-crossroot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root1 = dir.join("root1");
        let root2 = dir.join("root2");
        let outside = dir.join("outside");
        let backups = dir.join("backups");

        let idx_orig = "# 目录\r\n\r\n- [保留](keep.md)\r\n- [同库缺失](same.md)\r\n- [跨库缺失](missing.md)\r\n- [外链缺失](../root2/old.md)\r\n";
        let keep_bytes = b"# Keep\r\nUntouched note.\r\n";
        let same_target_bytes = b"# Same Target\r\nStay untouched.\r\n";
        let other_target_bytes = b"# Other Root Target\r\nNever modified or moved.\r\n";
        let other_sibling_bytes = b"# Found In Root2\r\nUntouched.\r\n";
        let other_keep_bytes = b"# Root2 Untouched\r\nKeep byte-for-byte.\r\n";
        let outside_bytes = b"# Outside\r\nNot in library.\r\n";

        fs::create_dir_all(root1.join("sub")).unwrap();
        fs::create_dir_all(root2.join("sub")).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let idx_path = root1.join("_目录.md");
        let keep_path = root1.join("keep.md");
        let same_target = root1.join("sub").join("same.md");
        let other_target = root2.join("sub").join("target note.md");
        let other_sibling = root2.join("found.md");
        let other_keep = root2.join("untouched.md");
        let outside_note = outside.join("stray.md");

        fs::write(&idx_path, idx_orig.as_bytes()).unwrap();
        fs::write(&keep_path, keep_bytes).unwrap();
        fs::write(&same_target, same_target_bytes).unwrap();
        fs::write(&other_target, other_target_bytes).unwrap();
        fs::write(&other_sibling, other_sibling_bytes).unwrap();
        fs::write(&other_keep, other_keep_bytes).unwrap();
        fs::write(&outside_note, outside_bytes).unwrap();

        let roots = vec![root1.clone(), root2.clone()];

        // 1. Same root: unchanged relative-link behaviour + byte-for-byte undo.
        let (out_same, msg_same) = apply_index_repair(
            &roots,
            &idx_path,
            "same.md",
            &IndexRepairAction::Relocate(same_target.clone()),
            &HashMap::new(),
            &backups,
            None,
        )
        .unwrap();
        assert_eq!(msg_same, "链接已改为指向“same.md”");
        assert_eq!(
            fs::read(&idx_path).unwrap(),
            idx_orig.replace("(same.md)", "(sub/same.md)").as_bytes()
        );
        assert_eq!(fs::read(&same_target).unwrap(), same_target_bytes);
        assert_eq!(fs::read(&keep_path).unwrap(), keep_bytes);
        let batch_same = out_same.undo.unwrap();
        test_undo(&batch_same, &HashMap::new(), &backups).unwrap();
        assert_eq!(fs::read(&idx_path).unwrap(), idx_orig.as_bytes());

        // 2. Other root on the same drive: relative link matching link_picker_rel, target untouched, undo byte-for-byte.
        let cands = index_repair_candidates(&root2, &idx_path, idx_orig, &root1.join("target note.md"));
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].path, other_target);
        assert_eq!(cands[0].rel, "../root2/sub/target note.md");

        let (out_cross, msg_cross) = apply_index_repair(
            &roots,
            &idx_path,
            "missing.md",
            &IndexRepairAction::Relocate(other_target.clone()),
            &HashMap::new(),
            &backups,
            None,
        )
        .unwrap();
        assert_eq!(msg_cross, "链接已改为指向“target note.md”");
        assert!(out_cross.moves.is_empty());
        let expected_rel = crate::backlinks::encode_link_path(
            &crate::backlinks::link_picker_rel(&idx_path, &other_target).unwrap(),
        );
        assert_eq!(expected_rel, "../root2/sub/target%20note.md");
        assert_eq!(
            fs::read(&idx_path).unwrap(),
            idx_orig
                .replace("(missing.md)", &format!("({expected_rel})"))
                .as_bytes()
        );
        assert_eq!(fs::read(&other_target).unwrap(), other_target_bytes);
        assert_eq!(fs::read(&keep_path).unwrap(), keep_bytes);
        assert_eq!(fs::read(&other_keep).unwrap(), other_keep_bytes);

        let batch_cross = out_cross.undo.unwrap();
        test_undo(&batch_cross, &HashMap::new(), &backups).unwrap();
        assert_eq!(fs::read(&idx_path).unwrap(), idx_orig.as_bytes());
        assert_eq!(fs::read(&other_target).unwrap(), other_target_bytes);
        assert_eq!(fs::read(&keep_path).unwrap(), keep_bytes);
        assert_eq!(fs::read(&other_keep).unwrap(), other_keep_bytes);

        // Relocating an entry whose missing target already lives in root2 to another file in root2.
        let (out_cross_sib, _) = apply_index_repair(
            &roots,
            &idx_path,
            "../root2/old.md",
            &IndexRepairAction::Relocate(other_sibling.clone()),
            &HashMap::new(),
            &backups,
            None,
        )
        .unwrap();
        assert_eq!(
            fs::read(&idx_path).unwrap(),
            idx_orig.replace("(../root2/old.md)", "(../root2/found.md)").as_bytes()
        );
        let batch_sib = out_cross_sib.undo.unwrap();
        test_undo(&batch_sib, &HashMap::new(), &backups).unwrap();
        assert_eq!(fs::read(&idx_path).unwrap(), idx_orig.as_bytes());
        assert_eq!(fs::read(&other_sibling).unwrap(), other_sibling_bytes);

        // 3. Target missing (same root or other root) or outside all roots: refused with the same message.
        for bad in [
            root1.join("nonexistent.md"),
            root2.join("nonexistent.md"),
            outside_note.clone(),
        ] {
            let err = apply_index_repair(
                &roots,
                &idx_path,
                "missing.md",
                &IndexRepairAction::Relocate(bad),
                &HashMap::new(),
                &backups,
                None,
            )
            .unwrap_err();
            assert_eq!(err, "目标不在笔记库中，或已不存在");
        }
        assert_eq!(fs::read(&idx_path).unwrap(), idx_orig.as_bytes());
        assert_eq!(fs::read(&outside_note).unwrap(), outside_bytes);
        assert_eq!(fs::read(&keep_path).unwrap(), keep_bytes);
        assert_eq!(fs::read(&other_keep).unwrap(), other_keep_bytes);

        // 4. Other Windows drive (`file:///`) via relocate_index_text and rewrite_links.
        let win_idx = Path::new(r"C:\Lib1\_目录.md");
        let win_to = Path::new(r"E:\Other Drive\target 1.md");
        let win_text = "# 目录\n\n- [保留](keep.md)\n- [缺失](missing.md)\n- [尖括号](<missing.md>)\n- [锚点](missing.md#sec)\n";
        let picker_href = crate::backlinks::encode_link_path(
            &crate::backlinks::link_picker_rel(win_idx, win_to).unwrap(),
        );
        assert_eq!(picker_href, "file:///E:/Other%20Drive/target%201.md");

        let rewritten = relocate_index_text(
            win_text,
            win_idx,
            "C:/Lib1/missing.md",
            win_to,
        )
        .unwrap();
        assert_eq!(
            rewritten,
            "# 目录\n\n- [保留](keep.md)\n- [缺失](file:///E:/Other%20Drive/target%201.md)\n- [尖括号](<file:///E:/Other Drive/target 1.md>)\n- [锚点](file:///E:/Other%20Drive/target%201.md#sec)\n"
        );

        // Verbatim \\?\E:\... and parentheses / CJK across drives; UNC stays untouched.
        let verbatim = relocate_index_text(
            "- [缺失](missing.md)\n",
            win_idx,
            "C:/Lib1/missing.md",
            Path::new(r"\\?\E:\笔记库\note (1).md"),
        )
        .unwrap();
        assert_eq!(verbatim, "- [缺失](file:///E:/笔记库/note%20%281%29.md)\n");

        let unc = relocate_index_text(
            "- [缺失](missing.md)\n",
            win_idx,
            "C:/Lib1/missing.md",
            Path::new(r"\\server\share\net.md"),
        );
        assert_eq!(unc, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_index_page_names_each_folder_by_the_heading_of_its_own_index() {
        let root = temp_dir("new-index-headings");
        let folder = |name: &str, index: Option<(&str, &str)>| {
            fs::create_dir_all(root.join(name)).unwrap();
            if let Some((file, text)) = index {
                fs::write(root.join(name).join(file), text).unwrap();
            }
        };
        folder("01-intro", Some(("_目录.md", "# Notes [draft]\n\n- [A](a.md)\n")));
        folder("02-book", Some(("SUMMARY.md", "- [A](a.md)\n")));
        folder("03-plain", None);
        fs::write(root.join("note.md"), "# Another title\n").unwrap();

        let index = create_index(&root, &root).unwrap();
        let text = fs::read_to_string(&index).unwrap();
        let entries: Vec<&str> = text.lines().filter(|l| l.starts_with("- ")).collect();
        assert_eq!(
            entries,
            [
                r"- [Notes \[draft\]](01-intro/_目录.md)",
                "- [02-book](02-book/SUMMARY.md)",
                "- [03-plain](03-plain/)",
                "- [note](note.md)",
            ]
        );
        let shown: Vec<_> = scan_index(&text).entries.into_iter().map(|e| e.title).collect();
        assert_eq!(shown, ["Notes [draft]", "02-book", "03-plain", "note"]);
        let title = format!("# {}", root.canonicalize().unwrap().file_name().unwrap().to_string_lossy());
        assert_eq!(text.lines().next(), Some(title.as_str()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_new_index_page_handles_markdown_comments_frontmatter_encoded_names_and_unreadable_child() {
        let root = temp_dir("new-index-heading-edges");
        let folder = |name: &str, index: Option<(&str, &str)>| {
            fs::create_dir_all(root.join(name)).unwrap();
            if let Some((file, text)) = index {
                fs::write(root.join(name).join(file), text).unwrap();
            }
        };
        folder(
            "01-rich",
            Some(("_目录.md", "# Notes **bold** `<!--` <span>tag</span>\n\n- [A](a.md)\n")),
        );
        folder(
            "02-frontmatter",
            Some(("_目录.md", "---\ntitle: Meta\n---\n\n# Real Heading\n")),
        );
        folder("03-unreadable", Some(("_目录.md", "# Hidden Heading\n")));
        folder("Part (1) Draft", Some(("_目录.md", "# Own (1)\n")));
        fs::write(root.join("after.md"), "# After\n").unwrap();

        let unreadable_idx = root.join("03-unreadable").join("_目录.md");
        #[cfg(windows)]
        let (blocked, locked) = {
            use std::os::windows::fs::OpenOptionsExt;
            let f = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&unreadable_idx)
                .unwrap();
            (true, Some(f))
        };
        #[cfg(unix)]
        let blocked = {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&unreadable_idx, fs::Permissions::from_mode(0o000)).unwrap();
            File::open(&unreadable_idx).is_err()
        };
        #[cfg(not(any(windows, unix)))]
        let blocked = false;

        let index = create_index(&root, &root).unwrap();
        #[cfg(windows)]
        drop(locked);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&unreadable_idx, fs::Permissions::from_mode(0o644));
        }

        let text = fs::read_to_string(&index).unwrap();
        assert!(!text.contains("<!--"), "generated index must not contain raw comment open:\n{text}");
        let third_title = if blocked { "03-unreadable" } else { "Hidden Heading" };
        let expected_lines = [
            r"- [Notes bold <\!-- tag](01-rich/_目录.md)",
            "- [Real Heading](02-frontmatter/_目录.md)",
            &format!("- [{third_title}](03-unreadable/_目录.md)"),
            "- [Own (1)](Part%20%281%29%20Draft/_目录.md)",
            "- [after](after.md)",
        ];
        let entries: Vec<&str> = text.lines().filter(|l| l.starts_with("- ")).collect();
        assert_eq!(entries, expected_lines);

        let expected_titles = [
            "Notes bold <!-- tag",
            "Real Heading",
            third_title,
            "Own (1)",
            "after",
        ];
        let scan_titles: Vec<_> = scan_index(&text)
            .entries
            .into_iter()
            .map(|e| e.title)
            .collect();
        assert_eq!(scan_titles, expected_titles);

        // CommonMark parse reads all five list items and their link labels cleanly.
        let blocks = crate::read::parse_blocks(&text);
        let list_links: Vec<String> = blocks
            .iter()
            .find_map(|b| match b {
                crate::model::Block::List { items, .. } => Some(items),
                _ => None,
            })
            .expect("generated index has a list")
            .iter()
            .map(|item| match item.blocks.first() {
                Some(crate::model::Block::Paragraph(inlines)) => match inlines.first() {
                    Some(crate::model::Inline::Link { children, .. }) => {
                        crate::model::label_text(children)
                    }
                    other => panic!("expected link inline, got {other:?}"),
                },
                other => panic!("expected paragraph block, got {other:?}"),
            })
            .collect();
        assert_eq!(list_links, expected_titles);

        // An index already written with a literal `<!--` inside a link label is still read whole.
        let existing = "- [Notes <!--](sub/_目录.md)\n- [After](After.md)\n";
        let ex_list: Vec<_> = scan_index(existing)
            .entries
            .into_iter()
            .map(|e| e.title)
            .collect();
        assert_eq!(ex_list, ["Notes <!--", "After"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn collect_new_index_children_reads_each_subfolder_index_heading_once() {
        let root = temp_dir("new-index-single-scan");
        fs::create_dir_all(root.join("b10")).unwrap();
        fs::create_dir_all(root.join("b2")).unwrap();
        fs::create_dir_all(root.join("plain")).unwrap();
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        let b2_idx = root.join("b2").join("_目录.md");
        let b10_idx = root.join("b10").join("SUMMARY.md");
        fs::write(&b2_idx, "# Two\n").unwrap();
        fs::write(&b10_idx, "# Ten\n").unwrap();
        fs::write(root.join("a10.md"), "# Note 10\n").unwrap();
        fs::write(root.join("a2.md"), "# Note 2\n").unwrap();
        fs::write(root.join("extra.txt"), "skip\n").unwrap();
        fs::write(root.join("pic.png"), "skip\n").unwrap();

        let mut reads = Vec::new();
        let children = collect_new_index_children_with(&root, &mut |idx| {
            reads.push(idx.to_path_buf());
            library::file_leading_heading(idx)
        })
        .unwrap();
        assert_eq!(reads, vec![b2_idx.clone(), b10_idx.clone()]);
        let summary: Vec<(&str, bool, Option<&str>, Option<&str>)> = children
            .iter()
            .map(|c| (c.name.as_str(), c.folder, c.index.as_deref(), c.heading.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("b2", true, Some("_目录.md"), Some("Two")),
                ("b10", true, Some("SUMMARY.md"), Some("Ten")),
                ("plain", true, None, None),
                ("a2.md", false, None, None),
                ("a10.md", false, None, None),
            ]
        );

        // When the folder already has an index, no subfolder heading is read.
        fs::write(root.join("_目录.md"), "# Existing\n").unwrap();
        let mut refused_reads = Vec::new();
        let err = collect_new_index_children_with(&root, &mut |idx| {
            refused_reads.push(idx.to_path_buf());
            library::file_leading_heading(idx)
        })
        .err()
        .expect("existing index must refuse");
        assert!(refused_reads.is_empty());
        assert_eq!(err, crate::i18n::t("这个文件夹已有目录文件"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_folder_with_index_and_checked_recycle() {
        assert_eq!(starter_index_name_for(None), "_目录.md");
        assert_eq!(starter_index_name_for(Some("_目录.md")), "_目录.md");
        assert_eq!(starter_index_name_for(Some("SUMMARY.md")), "SUMMARY.md");
        assert_eq!(starter_index_name_for(Some("summary.md")), "SUMMARY.md");

        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-indexband-folder-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();

        // While another tree write holds the lock, create_folder_with_index waits for it, then runs.
        let waited = {
            let held = lock_tree_writes();
            let r = root.clone();
            let waiter = std::thread::spawn(move || {
                create_folder_with_index(Some(&r), &r, "Waited", "_目录.md", b"# W\n")
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(!root.join("Waited").exists());
            drop(held);
            waiter.join().unwrap()
        };
        assert_eq!(fs::read_to_string(waited.unwrap().index_path).unwrap(), "# W\n");

        // Invalid index name fails cleanly without leaving an empty folder behind.
        let bad = {
            let _held = lock_tree_writes();
            create_folder_with_index_under_lock(Some(&root), &root, "BadIdx", "other.md", b"# X\n")
        };
        assert!(matches!(bad, Err(FolderCreateError::InvalidPath(_))));
        assert!(!root.join("BadIdx").exists());

        // Atomic creation with SUMMARY.md starter index.
        let init = b"# Chapter 1\n\n";
        let created = {
            let _held = lock_tree_writes();
            create_folder_with_index_under_lock(
                Some(&root),
                &root,
                "Chapter 1",
                "SUMMARY.md",
                init,
            )
            .unwrap()
        };
        assert_eq!(created.folder_path, root.join("Chapter 1"));
        assert_eq!(created.index_path, root.join("Chapter 1").join("SUMMARY.md"));
        assert_eq!(fs::read(&created.index_path).unwrap(), init);

        // Creating the same folder again refuses with AlreadyExists.
        let dup = {
            let _held = lock_tree_writes();
            create_folder_with_index_under_lock(Some(&root), &root, "Chapter 1", "SUMMARY.md", init)
        };
        assert!(matches!(dup, Err(FolderCreateError::AlreadyExists(_))));

        // Untouched folder passes checks and fails safe as Unsupported.
        let err = recycle_folder_with_index_matching_identity(
            Some(&root),
            &created.folder_path,
            "SUMMARY.md",
            &created.index_file_id,
            init,
        )
        .unwrap_err();
        assert!(matches!(err, RecycleCheckedError::Unsupported(_)), "unexpected: {err:?}");

        // Adding another file inside the folder -> refused as Changed.
        let extra = created.folder_path.join("extra.md");
        fs::write(&extra, b"# Extra\n").unwrap();
        let err = recycle_folder_with_index_matching_identity(
            Some(&root),
            &created.folder_path,
            "SUMMARY.md",
            &created.index_file_id,
            init,
        )
        .unwrap_err();
        assert_eq!(err, RecycleCheckedError::Changed);
        fs::remove_file(&extra).unwrap();

        // Editing starter index bytes -> refused as Changed.
        fs::write(&created.index_path, b"# Chapter 1\n\nEdited\n").unwrap();
        let err = recycle_folder_with_index_matching_identity(
            Some(&root),
            &created.folder_path,
            "SUMMARY.md",
            &created.index_file_id,
            init,
        )
        .unwrap_err();
        assert_eq!(err, RecycleCheckedError::Changed);

        // Replacing starter index with identical bytes (new FileIdentity) -> refused as Changed.
        fs::remove_file(&created.index_path).unwrap();
        let new_id = create_file_atomic_no_replace_with_id(&created.index_path, init).unwrap();
        assert_ne!(new_id, created.index_file_id);
        let err = recycle_folder_with_index_matching_identity(
            Some(&root),
            &created.folder_path,
            "SUMMARY.md",
            &created.index_file_id,
            init,
        )
        .unwrap_err();
        assert_eq!(err, RecycleCheckedError::Changed);

        // Root itself is rejected as Failed.
        let err = recycle_folder_with_index_matching_identity(
            Some(&root),
            &root,
            "SUMMARY.md",
            &new_id,
            init,
        )
        .unwrap_err();
        assert!(matches!(err, RecycleCheckedError::Failed(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    /// A confirmed move applies to a path spelled with other letter case
    /// unless that spelling named a distinct entry when the move was read: in
    /// a case-sensitive folder `chapter` stays a sibling of moved `Chapter`,
    /// and `CHAPTER`, which could mean either, stays too; where case is
    /// ignored, or no such entry was there, it follows.
    #[test]
    fn case_twins_decide_whether_another_spelling_follows_a_move() {
        let from = "/lib/Chapter".to_string();
        let moves = vec![(from.clone(), "/lib/Archive".to_string())];
        let none = no_twins();
        assert_eq!(none.moved_path("/lib/Chapter/S.md", &moves), "/lib/Archive/S.md");
        assert_eq!(none.moved_path("/lib/chapter/S.md", &moves), "/lib/Archive/S.md");
        assert!(none.under("/lib/chapter/S.md", &from));
        let twin = no_twins().with(Path::new("/lib"), "chapter");
        assert_eq!(twin.moved_path("/lib/chapter/S.md", &moves), "/lib/chapter/S.md");
        assert_eq!(twin.moved_path("/lib/Chapter/S.md", &moves), "/lib/Archive/S.md");
        assert_eq!(twin.moved_path("/lib/CHAPTER/S.md", &moves), "/lib/CHAPTER/S.md");
        assert!(!twin.under("/lib/chapter/S.md", &from));
        // A twin of a folder above the moved entry counts too.
        let above = no_twins().with(Path::new("/"), "LIB");
        assert_eq!(above.moved_path("/LIB/Chapter/S.md", &moves), "/LIB/Chapter/S.md");
    }

    /// `CaseTwins::read` finds a distinct case-spelled sibling only where the
    /// filesystem keeps one apart.
    #[test]
    fn case_twins_read_the_filesystem_case_rules() {
        let dir = temp_dir("case-twins");
        fs::create_dir_all(dir.join("Chapter")).unwrap();
        let sensitive = fs::create_dir(dir.join("chapter")).is_ok();
        let twins = CaseTwins::read([dir.join("Chapter")]);
        let other = dir.join("chapter").join("S.md");
        assert_eq!(twins.under(&other.to_string_lossy(), &dir.join("Chapter").to_string_lossy()), !sensitive);
        assert_eq!(twins == no_twins(), !sensitive);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A create in a folder with an index rewrites the index on disk and says
    /// so, so an open copy forgets its saved identity; with the index open as a
    /// draft it returns a patch instead and leaves the file alone.
    #[test]
    fn create_reports_the_rewritten_parent_index() {
        let dir = temp_dir("create-pidx");
        fs::write(dir.join("SUMMARY.md"), "# Index\n\n- [Old](Old.md)\n").unwrap();
        let backups = dir.join("_backups");
        let none = HashMap::new();
        let (created, change) = create_entry_with_template(&dir, &dir, "A", false, None, &none, &backups, None).unwrap();
        // The index as the create resolved its folder.
        let idx = created.with_file_name("SUMMARY.md");
        assert_eq!(change.draft, None);
        assert_eq!(change.rewritten, Some((idx.clone(), CaseTwins::read_present([&idx]))));
        assert!(fs::read_to_string(&idx).unwrap().contains("A.md"));

        let before = fs::read_to_string(&idx).unwrap();
        let drafts = HashMap::from([(path_key(&idx.to_string_lossy()), before.clone())]);
        let (_, change) = create_entry_with_template(&dir, &dir, "B", false, None, &drafts, &backups, None).unwrap();
        assert!(change.draft.is_some());
        assert_eq!(change.rewritten, None);
        assert_eq!(fs::read_to_string(&idx).unwrap(), before);

        let plain = dir.join("Plain");
        fs::create_dir_all(&plain).unwrap();
        let (_, change) = create_entry_with_template(&dir, &plain, "C", false, None, &none, &backups, None).unwrap();
        assert_eq!(change, ParentIndexChange::default());
        let _ = fs::remove_dir_all(&dir);
    }

    /// However many entries of a folder move, it is listed once, for their
    /// spelling and for their twins.
    #[test]
    fn a_folder_is_listed_once_for_all_its_moved_entries() {
        let dir = temp_dir("twins-one-listing");
        let notes = ["A.md", "B.md", "C.md"].map(|name| dir.join(name));
        for note in &notes {
            fs::write(note, "x\n").unwrap();
        }
        let reads = |entries: &[PathBuf]| {
            let before = FOLDER_READS.with(Cell::get);
            CaseTwins::read_present(entries);
            FOLDER_READS.with(Cell::get) - before
        };
        assert_eq!(reads(&notes), reads(&notes[..1]));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Two names in other letter case are told apart by what their folder
    /// lists, and however often that is asked, the folder is listed once.
    #[test]
    fn a_folder_is_listed_once_to_tell_its_entries_apart() {
        let dir = temp_dir("same-entry-one-listing");
        let (upper, lower) = (dir.join("A.md"), dir.join("a.md"));
        fs::write(&upper, "x\n").unwrap();
        let two = create_file_atomic_no_replace(&lower, b"y\n").is_ok();
        let mut folders = Listings::default();
        let before = FOLDER_READS.with(Cell::get);
        assert_eq!(same_entry(&mut folders, &upper, &lower), !two);
        let once = FOLDER_READS.with(Cell::get);
        assert!(once > before);
        for _ in 0..3 {
            assert_eq!(same_entry(&mut folders, &upper, &lower), !two);
            assert_eq!(same_entry(&mut folders, &lower, &upper), !two);
        }
        assert_eq!(FOLDER_READS.with(Cell::get), once);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A move and a rename list each folder once, also when many notes with a
    /// link to change differ in letter case only: the folder of the moved note
    /// and those above it, and the one a note moves to. A rename lists the
    /// first ones again right before it writes, to see changes made meanwhile.
    /// Planning lists them once as well, also to find an index page that has
    /// not the usual name.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_operation_lists_a_folder_once_for_all_its_notes() {
        let none = HashMap::new();
        let reads = |index: &str, notes: &[&str], rename: bool| {
            let dir = temp_dir("operation-one-listing");
            let root = dir.join("lib");
            let backups = dir.join("backups");
            fs::create_dir_all(root.join("Done")).unwrap();
            fs::write(root.join("T.md"), "x\n").unwrap();
            fs::write(root.join(index), "- [T](T.md)\n").unwrap();
            for note in notes {
                fs::write(root.join(note), "[t](T.md)\n").unwrap();
            }
            let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
            let above = |source: &Path| source.ancestors().count() - 1;
            let start = FOLDER_READS.with(Cell::get);
            let (listed, folders, out) = if rename {
                let plan = test_plan_rename(&root, &root, "T.md", "U", &none).unwrap();
                let before = FOLDER_READS.with(Cell::get);
                assert_eq!(before - start, above(&plan.source), "{index}");
                let out = test_exec_rename(&root, &plan, true, &none, &backups).unwrap();
                (FOLDER_READS.with(Cell::get) - before, 2 * above(&plan.source), out)
            } else {
                let plan = plan_library_move(&root, &root.join("T.md"), &root.join("Done"), &none, scope).unwrap();
                let before = FOLDER_READS.with(Cell::get);
                assert_eq!(before - start, above(&plan.source) + 1, "{index}");
                let out = execute_library_move_with_undo(scope, &plan, false, true, &none, &backups, None).unwrap();
                (FOLDER_READS.with(Cell::get) - before, above(&plan.source) + 1, out)
            };
            assert_eq!(out.rewritten_count, notes.len());
            let _ = fs::remove_dir_all(&dir);
            (listed, folders)
        };
        for rename in [false, true] {
            let pairs = ["ab.md", "Ab.md", "aB.md", "AB.md", "cd.md", "Cd.md"];
            for index in ["_目录.md", "SUMMARY.md"] {
                for notes in [&pairs[..1], &pairs[..]] {
                    let (listed, folders) = reads(index, notes, rename);
                    assert_eq!(listed, folders, "rename: {rename}, {index}, {notes:?}");
                }
            }
        }
    }

    /// An index the disk spells `_目录.MD`, reached as `_目录.md` (as
    /// `find_index_file` gives it where case is ignored), is no twin of
    /// itself; a distinct `_目录.md` on a case-sensitive disk still is.
    #[test]
    fn rewritten_index_twins_read_the_disk_spelling() {
        let dir = temp_dir("index-twins-spelling");
        let upper = dir.join("_目录.MD");
        let usual = dir.join("_目录.md");
        fs::write(&upper, "# Index\n\n- [Old](Old.md)\n").unwrap();
        assert_ne!(CaseTwins::read([&usual]), no_twins());
        assert_eq!(disk_spelling(&usual), upper);
        assert_eq!(CaseTwins::read_present([&usual]), no_twins());
        assert_eq!(CaseTwins::read_present([&upper]), no_twins());

        if create_file_atomic_no_replace(&usual, b"# Other\n").is_ok() {
            assert_eq!(disk_spelling(&usual), usual);
            assert_ne!(CaseTwins::read_present([&usual]), no_twins());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// Create and trash, with the index found as `_目录.md` while the disk
    /// spells it `_目录.MD` (a case-insensitive lookup, injected so the test
    /// means the same on any disk): each rewrites the file the disk holds and
    /// reports it so that a tab open on either spelling forgets its saved
    /// identity (the test `forget_saved_identity_of` applies).
    #[test]
    fn create_and_trash_rewrite_an_index_found_in_another_case() {
        let dir = temp_dir("index-other-case");
        let upper = dir.join("_目录.MD");
        let usual = dir.join("_目录.md");
        fs::write(&upper, "# Index\n\n- [Old](Old.md)\n").unwrap();
        let backups = dir.join("_backups");
        let none = HashMap::new();
        let lookup = |folder: &Path| {
            let mut index = find_index_for_rewrite(folder)?;
            index.path = folder.join("_目录.md");
            Some(index)
        };
        let tab_forgets = |change: &ParentIndexChange, tab: &Path| {
            let (rewritten, twins) = change.rewritten.as_ref().expect("index rewritten");
            twins.under(&tab.to_string_lossy(), &rewritten.to_string_lossy())
        };

        let (created, change) =
            create_entry_in(&dir, &dir, "A", false, None, &none, &backups, None, lookup).unwrap();
        let canon_dir = created.parent().unwrap();
        assert_eq!(change.draft, None);
        assert_eq!(change.rewritten, Some((canon_dir.join("_目录.MD"), no_twins())));
        assert!(fs::read_to_string(&upper).unwrap().contains("A.md"));
        assert!(tab_forgets(&change, &canon_dir.join("_目录.md")));
        assert!(tab_forgets(&change, &canon_dir.join("_目录.MD")));

        let recycled = std::cell::RefCell::new(Vec::new());
        let recycle = |p: &Path| {
            fs::remove_file(p).map_err(|e| e.to_string())?;
            recycled.borrow_mut().push(p.to_path_buf());
            Ok(())
        };
        let change = trash_entry_in(&dir, &created, &none, &backups, recycle, lookup).unwrap();
        assert_eq!(recycled.borrow().as_slice(), [created.clone()]);
        assert_eq!(change.draft, None);
        assert_eq!(change.rewritten, Some((canon_dir.join("_目录.MD"), no_twins())));
        assert!(!fs::read_to_string(&upper).unwrap().contains("A.md"));
        assert!(tab_forgets(&change, &canon_dir.join("_目录.md")));
        assert!(!usual.exists() || same_path_ci(&usual, &upper));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_and_trash_leave_a_case_twin_alone_if_the_selected_index_disappears() {
        let dir = temp_dir("index-removed-before-rewrite");
        let upper = dir.join("_目录.MD");
        let usual = dir.join("_目录.md");
        let listing = "# Index\n\n- [Old](Old.md)\n";
        fs::write(&upper, listing).unwrap();
        match create_file_atomic_no_replace(&usual, listing.as_bytes()) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_dir_all(&dir);
                return;
            }
            Err(e) => panic!("could not create a case twin: {e}"),
        }
        let upper_id = path_identity(&upper).unwrap();
        let lookup = |folder: &Path| {
            let index = find_index_for_rewrite(folder).unwrap();
            assert_eq!(index.path.file_name().unwrap(), "_目录.md");
            fs::remove_file(&index.path).unwrap();
            Some(index)
        };
        let backups = dir.join("_backups");
        let drafts = HashMap::new();
        let err = create_entry_in(&dir, &dir, "New", false, None, &drafts, &backups, None, lookup)
            .unwrap_err();
        assert!(err.contains("刚被修改"), "unexpected: {err}");
        assert!(!usual.exists());
        assert_eq!(fs::read_to_string(&upper).unwrap(), listing);
        assert_eq!(path_identity(&upper).as_ref(), Some(&upper_id));

        fs::write(&usual, listing).unwrap();
        let old = dir.join("Old.md");
        fs::write(&old, "# Old\n").unwrap();
        let change = trash_entry_in(
            &dir, &old, &drafts, &backups,
            |p| fs::remove_file(p).map_err(|e| e.to_string()),
            lookup,
        ).unwrap();
        assert_eq!(change, ParentIndexChange::default());
        assert!(!old.exists());
        assert!(!usual.exists());
        assert_eq!(fs::read_to_string(&upper).unwrap(), listing);
        assert_eq!(path_identity(&upper).as_ref(), Some(&upper_id));
        let _ = fs::remove_dir_all(&dir);
    }

    /// On a case-sensitive disk, `_目录.MD` hard-linked to the `_目录.md` the
    /// lookup selected is the same file under another entry: with the
    /// selected entry removed after lookup, create and trash write neither,
    /// not the other spelling that still leads to the file they opened.
    #[test]
    fn create_and_trash_leave_a_hard_linked_case_twin_alone() {
        let dir = temp_dir("index-hard-linked-twin");
        let upper = dir.join("_目录.MD");
        let usual = dir.join("_目录.md");
        let listing = "# Index\n\n- [Old](Old.md)\n";
        fs::write(&usual, listing).unwrap();
        match fs::hard_link(&usual, &upper) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Case is ignored here: there is no second entry to protect.
                let _ = fs::remove_dir_all(&dir);
                return;
            }
            Err(e) => panic!("could not link a case twin: {e}"),
        }
        let lookup = |folder: &Path| {
            let index = find_index_for_rewrite(folder).unwrap();
            assert_eq!(index.path.file_name().unwrap(), "_目录.md");
            fs::remove_file(&index.path).unwrap();
            Some(index)
        };
        let backups = dir.join("_backups");
        let drafts = HashMap::new();
        let err = create_entry_in(&dir, &dir, "New", false, None, &drafts, &backups, None, lookup)
            .unwrap_err();
        assert!(err.contains("刚被修改"), "unexpected: {err}");
        assert!(!usual.exists());
        assert_eq!(fs::read_to_string(&upper).unwrap(), listing);

        fs::hard_link(&upper, &usual).unwrap();
        let old = dir.join("Old.md");
        fs::write(&old, "# Old\n").unwrap();
        let change = trash_entry_in(
            &dir, &old, &drafts, &backups,
            |p| fs::remove_file(p).map_err(|e| e.to_string()),
            lookup,
        ).unwrap();
        assert_eq!(change, ParentIndexChange::default());
        assert!(!old.exists());
        assert!(!usual.exists());
        assert_eq!(fs::read_to_string(&upper).unwrap(), listing);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The index lookup checks the file it selects through the handle that
    /// binds it: a link in the index's place is never selected for a rewrite.
    #[cfg(unix)]
    #[test]
    fn index_selected_for_a_rewrite_is_never_a_link() {
        let dir = temp_dir("index-select-link");
        let elsewhere = dir.join("elsewhere.md");
        fs::write(&elsewhere, "# Elsewhere\n\n- [Old](Old.md)\n").unwrap();
        let usual = dir.join("_目录.md");
        std::os::unix::fs::symlink(&elsewhere, &usual).unwrap();
        let backups = dir.join("_backups");
        let selected = SelectedIndex::open_in(&mut Listings::default(), usual.clone());
        let res = rewrite_selected_index(selected, &backups, |t| Some(format!("{t}- [New](New.md)\n")));
        assert!(res.is_err(), "unexpected: {:?}", res.map(|c| c.map(|c| c.rewritten)));
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "# Elsewhere\n\n- [Old](Old.md)\n");
        assert!(find_index_for_rewrite(&dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A backlink is rewritten from the very read its edit came from: one
    /// replaced right after that read by a file with the same bytes is left
    /// as it is, and nothing moves.
    #[test]
    fn rename_refuses_a_backlink_replaced_after_its_edit_was_computed() {
        let dir = temp_dir("rename-backlink-swap").canonicalize().unwrap();
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let r = root.join("Ref.md");
        let text = "# Ref\n\nSee [A](A.md).\n";
        fs::write(&a, "# A\n").unwrap();
        fs::write(&r, text).unwrap();
        let drafts = HashMap::new();
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let mut swapped = None;
        let err = execute_library_rename_with_hooks(
            Some(&root),
            scope,
            &plan,
            true,
            &drafts,
            true,
            &backups,
            None,
            RenameHooks {
                after_validate: || {},
                index_found: |_: &Path| {},
                after_read: |p: &Path| {
                    if same_path_ci(p, &r) && swapped.is_none() {
                        let other = dir.join("swap.tmp");
                        fs::write(&other, text).unwrap();
                        fs::rename(&other, &r).unwrap();
                        swapped = path_identity(&r);
                    }
                },
                after_backups: || {},
                before_write: |_: usize, _: &Path| {},
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("修改") || err.to_string().contains("替换"), "unexpected: {err}");
        assert!(swapped.is_some());
        assert_eq!(path_identity(&r), swapped);
        assert_eq!(fs::read_to_string(&r).unwrap(), text);
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The folder's index replaced after lookup counts as drift even if the
    /// replacement is a regular file with the same bytes.
    #[cfg(unix)]
    #[test]
    fn rename_refuses_an_own_index_replaced_after_lookup() {
        let dir = temp_dir("rename-index-link");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("A.md");
        let idx = root.join("_目录.md");
        let outside = dir.join("outside.md");
        let replacement = dir.join("replacement.md");
        let listing = "# Index\n\n- [A](A.md)\n";
        fs::write(&a, "# A\n").unwrap();
        fs::write(&outside, listing).unwrap();
        fs::write(&replacement, listing).unwrap();
        let replacement_id = path_identity(&replacement).unwrap();
        let drafts = HashMap::new();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        for replace_with_link in [true, false] {
            fs::write(&idx, listing).unwrap();
            let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
            let mut found = Vec::new();
            let err = execute_library_rename_with_hooks(
                Some(&root),
                scope,
                &plan,
                true,
                &drafts,
                true,
                &backups,
                None,
                RenameHooks {
                    after_validate: || {},
                    index_found: |p: &Path| {
                        found.push(p.to_path_buf());
                        fs::remove_file(p).unwrap();
                        if replace_with_link {
                            std::os::unix::fs::symlink(&outside, p).unwrap();
                        } else {
                            fs::rename(&replacement, p).unwrap();
                        }
                    },
                    after_read: |_: &Path| {},
                    after_backups: || {},
                    before_write: |_: usize, _: &Path| {},
                },
            ).unwrap_err();
            assert!(err.to_string().contains("刚被修改"), "unexpected: {err}");
            assert_eq!(found.len(), 1);
            if replace_with_link {
                assert!(fs::symlink_metadata(&idx).unwrap().file_type().is_symlink());
            } else {
                assert_eq!(path_identity(&idx).as_ref(), Some(&replacement_id));
                assert_eq!(fs::read_to_string(&idx).unwrap(), listing);
            }
            assert_eq!(fs::read_to_string(&outside).unwrap(), listing);
            assert!(a.exists());
            assert!(!root.join("B.md").exists());
            fs::remove_file(&idx).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// One undo covers all 257 backlinks and the heading change on rename.
    /// A rename encountering drift in the next chunk rolls back the first.
    #[cfg(unix)]
    #[test]
    fn rename_and_move_rewrite_more_backlinks_than_one_chunk_can_hold() {
        use std::collections::HashSet;

        let dir = temp_dir("many-backlinks");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let a = root.join("A.md");
        let note_text = "# A\n";
        fs::write(&a, note_text).unwrap();
        let text = "See [A](A.md).\n";
        let refs: Vec<PathBuf> = (0..257).map(|i| root.join(format!("Ref{i}.md"))).collect();
        for r in &refs {
            fs::write(r, text).unwrap();
        }
        let drafts = HashMap::new();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let check_undo = |out: OpOutcome, rewritten: &str, renamed_note: Option<&str>| {
            assert!(!a.exists());
            assert!(out.target_path.exists());
            assert_eq!(
                fs::read_to_string(&out.target_path).unwrap(),
                renamed_note.unwrap_or(note_text),
            );
            assert!(out.failed.is_empty(), "unexpected: {:?}", out.failed);
            assert_eq!(out.rewritten_count, refs.len());
            assert!(refs.iter().all(|r| fs::read_to_string(r).unwrap() == rewritten));
            let undo = out.undo.expect("one undo covers every chunk");
            let expected_writes: HashSet<_> =
                refs.iter().chain(renamed_note.map(|_| &out.target_path)).collect();
            assert_eq!(undo.writes.len(), expected_writes.len());
            assert_eq!(
                undo.writes.iter().map(|w| &w.path).collect::<HashSet<_>>(),
                expected_writes,
            );
            let (restored, skipped) = test_undo(&undo, &drafts, &backups).unwrap();
            assert!(skipped.is_empty(), "unexpected: {skipped:?}");
            let expected_restores: HashSet<_> = refs.iter().chain(renamed_note.map(|_| &a)).collect();
            assert_eq!(restored.rewritten_paths.len(), expected_restores.len());
            assert_eq!(
                restored.rewritten_paths.iter().collect::<HashSet<_>>(),
                expected_restores,
            );
            assert!(a.exists());
            assert!(!out.target_path.exists());
            assert_eq!(fs::read_to_string(&a).unwrap(), note_text);
            assert!(refs.iter().all(|r| fs::read_to_string(r).unwrap() == text));
        };
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let out = test_exec_rename(&root, &plan, true, &drafts, &backups).unwrap();
        check_undo(out, "See [A](B.md).\n", Some("# B\n"));

        let dest = root.join("Dest");
        fs::create_dir(&dest).unwrap();
        let plan = plan_library_move(&root, &a, &dest, &drafts, scope).unwrap();
        let out = execute_library_move_with_undo(scope, &plan, false, true, &drafts, &backups, None)
            .unwrap();
        check_undo(out, "See [A](Dest/A.md).\n", None);

        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let previous_undo = dir.join("last-move.txt");
        fs::write(&previous_undo, "previous-undo").unwrap();
        let external = "Externally changed.\n";
        let mut drifted = None;
        let err = execute_library_rename_with_hooks(
            Some(&root), scope, &plan, true, &drafts, true, &backups, Some(&previous_undo),
            hooks(|| {}, || {}, |idx, path| {
                if idx == HELD_FILES_MAX {
                    drifted = Some(path.to_path_buf());
                    fs::write(path, external).unwrap();
                }
            }),
        ).unwrap_err();
        assert!(err.to_string().contains("刚被修改"), "unexpected: {err}");
        let drifted = drifted.expect("the second chunk should run");
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert_eq!(fs::read_to_string(&a).unwrap(), note_text);
        for r in &refs {
            let expected = if same_path_ci(r, &drifted) { external } else { text };
            assert_eq!(fs::read_to_string(r).unwrap(), expected, "{}", r.display());
        }
        assert_eq!(fs::read_to_string(&previous_undo).unwrap(), "previous-undo");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file another program changes just before its write stops a move:
    /// the writes before it are put back, the note moves back, the change is
    /// kept and the undo record from before the move returns.
    #[test]
    fn move_rolls_back_when_a_file_changes_before_its_write() {
        let dir = temp_dir("move-drift-rollback");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        let dest = root.join("Dest");
        fs::create_dir_all(&dest).unwrap();
        let root = root.canonicalize().unwrap();
        let a = root.join("A.md");
        fs::write(&a, "# A\n").unwrap();
        let text = "See [A](A.md).\n";
        let refs: Vec<PathBuf> = (0..3).map(|i| root.join(format!("Ref{i}.md"))).collect();
        for r in &refs {
            fs::write(r, text).unwrap();
        }
        let previous_undo = dir.join("last-move.txt");
        fs::write(&previous_undo, "previous-undo").unwrap();
        let external = "Externally changed.\n";
        let drafts = HashMap::new();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let plan = plan_library_move(&root, &a, &root.join("Dest"), &drafts, scope).unwrap();
        let mut drifted = None;
        let err = execute_library_move_inner(
            scope, &plan, false, true, &drafts, &backups, Some(&previous_undo),
            |idx, path| {
                if idx == 1 {
                    drifted = Some(path.to_path_buf());
                    fs::write(path, external).unwrap();
                }
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("刚被修改"), "unexpected: {err}");
        let drifted = drifted.expect("the second write should run");
        assert!(a.exists());
        assert!(!root.join("Dest").join("A.md").exists());
        for r in &refs {
            let expected = if same_path_ci(r, &drifted) { external } else { text };
            assert_eq!(fs::read_to_string(r).unwrap(), expected, "{}", r.display());
        }
        assert_eq!(fs::read_to_string(&previous_undo).unwrap(), "previous-undo");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Unify, stopped the same way, renames the note back and puts back the
    /// writes made before the changed file.
    #[test]
    fn unify_rolls_back_when_a_file_changes_before_its_write() {
        let dir = temp_dir("unify-drift-rollback");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let old_note = root.join("old.md");
        let new_note = root.join("Target Title.md");
        let idx = root.join("_目录.md");
        let reference = root.join("Ref.md");
        let old_text = "Body without heading.\n";
        let idx_text = "# Root\n\n- [Target Title](old.md)\n- [Ref](Ref.md)\n";
        let ref_text = "# Ref\n\nSee [old](old.md).\n";
        fs::write(&old_note, old_text).unwrap();
        fs::write(&idx, idx_text).unwrap();
        fs::write(&reference, ref_text).unwrap();
        let previous_undo = dir.join("last-move.txt");
        fs::write(&previous_undo, "previous-undo").unwrap();
        let external = "Externally changed.\n";
        let mut drifted = None;
        let err = execute_unify_with_undo_hook(
            &root, &root, false, None, None, &HashMap::new(), &backups, Some(&previous_undo),
            |i, path| {
                // The renamed note itself is left alone: a change to it
                // keeps it where it is, which is another case.
                if i >= 1 && drifted.is_none() && !same_path_ci(path, &new_note) {
                    drifted = Some(path.to_path_buf());
                    fs::write(path, external).unwrap();
                }
            },
            || {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("刚被修改"), "unexpected: {err}");
        let drifted = drifted.expect("a later write should run");
        assert!(old_note.exists());
        assert!(!new_note.exists());
        assert_eq!(fs::read_to_string(&old_note).unwrap(), old_text);
        for (path, before) in [(&idx, idx_text), (&reference, ref_text)] {
            let expected = if same_path_ci(path, &drifted) { external } else { before };
            assert_eq!(fs::read_to_string(path).unwrap(), expected, "{}", path.display());
        }
        assert_eq!(fs::read_to_string(&previous_undo).unwrap(), "previous-undo");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A rename stopped by drift whose rollback leaves something behind keeps
    /// an undo record of what stays applied, without the open notes' edits:
    /// those are applied only once the rename succeeds, so there is nothing
    /// of theirs to undo.
    #[test]
    fn partial_undo_after_drift_leaves_out_unapplied_draft_edits() {
        let dir = temp_dir("partial-undo-drafts");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let a = root.join("A.md");
        fs::write(&a, "# A\n").unwrap();
        let text = "See [A](A.md).\n";
        let refs: Vec<PathBuf> = (0..4).map(|i| root.join(format!("Ref{i}.md"))).collect();
        for r in &refs {
            fs::write(r, text).unwrap();
        }
        let open_note = root.join("Open.md");
        fs::write(&open_note, text).unwrap();
        let mut drafts = HashMap::new();
        drafts.insert(path_key(&open_note.to_string_lossy()), "See [A](A.md). Unsaved.\n".to_string());
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let previous_undo = dir.join("last-move.txt");
        fs::write(&previous_undo, "previous-undo").unwrap();
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut edited = false;
        let res = execute_library_rename_with_hooks(
            Some(&root), scope, &plan, true, &drafts, true, &backups, Some(&previous_undo),
            hooks(|| {}, || {}, |_, path| {
                let written = seen.iter().find(|s| refs.iter().any(|r| same_path_ci(r, s))).cloned();
                seen.push(path.to_path_buf());
                if !edited
                    && let Some(written) = written
                    && refs.iter().any(|r| same_path_ci(r, path))
                {
                    // Saved again by another program: not rolled back.
                    fs::write(&written, "Saved elsewhere.\n").unwrap();
                    fs::write(path, "Externally changed.\n").unwrap();
                    // The old name is taken again: the note cannot move back.
                    fs::write(&a, "# Taken\n").unwrap();
                    edited = true;
                }
            }),
        );
        let err = res.map(|_| ()).unwrap_err();
        assert!(edited);
        assert!(err.to_string().contains("已保留撤销记录"), "unexpected: {err}");
        let partial = UndoBatch::load(&previous_undo).expect("a partial undo record");
        let BatchError::Incomplete { undo, .. } = err else { panic!("missing rollback state") };
        assert_eq!(undo.as_deref(), Some(&partial));
        assert_eq!(partial.moves.len(), 1);
        assert!(partial.draft_undos.is_empty(), "unexpected: {} draft edits", partial.draft_undos.len());
        assert_eq!(fs::read_to_string(&open_note).unwrap(), text);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A rollback that leaves only what another program saved leaves nothing
    /// of the rename to undo: the undo record from before it stays.
    #[test]
    fn a_rollback_stopped_only_by_outside_edits_keeps_the_earlier_undo() {
        let dir = temp_dir("rollback-outside-edits");
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let a = root.join("A.md");
        fs::write(&a, "# A\n").unwrap();
        let refs = ["Ref0.md", "Ref1.md"].map(|name| root.join(name));
        for r in &refs {
            fs::write(r, "See [A](A.md).\n").unwrap();
        }
        let drafts = HashMap::new();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let lmp = dir.join("last-move.txt");
        let earlier = move_batch(&dir, "Earlier");
        earlier.save(&lmp).unwrap();
        let mut first: Option<PathBuf> = None;
        let mut edited = false;
        let res = execute_library_rename_with_hooks(
            Some(&root), scope, &plan, true, &drafts, true, &dir.join("backups"), Some(&lmp),
            hooks(|| {}, || {}, |_, path| {
                if !refs.iter().any(|r| same_path_ci(r, path)) {
                    return;
                }
                if let Some(first) = &first {
                    fs::write(first, "Saved elsewhere.\n").unwrap();
                    fs::write(path, "Externally changed.\n").unwrap();
                    edited = true;
                } else {
                    first = Some(path.to_path_buf());
                }
            }),
        );
        let err = res.map(|_| ()).unwrap_err();
        assert!(edited);
        let first = first.unwrap();
        // `Failed` keeps the undo record in memory and offers no undo.
        let BatchError::Failed(msg) = err else { panic!("nothing is left to undo") };
        assert!(msg.contains("刚被修改") && msg.contains(&file_label(&first)), "unexpected: {msg}");
        assert!(!msg.contains("已保留撤销记录"), "unexpected: {msg}");
        assert_eq!(UndoBatch::load(&lmp), Some(earlier));
        assert_eq!(fs::read_to_string(&first).unwrap(), "Saved elsewhere.\n");
        assert_eq!(fs::read_to_string(&a).unwrap(), "# A\n");
        assert!(!root.join("B.md").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// When a later move of a batch fails, a file that cannot go back to its
    /// old place stays in the undo record; with all of them back, the record
    /// from before the batch returns.
    #[test]
    fn a_move_that_cannot_go_back_after_a_later_one_failed_can_still_be_undone() {
        for taken in [false, true] {
            let dir = temp_dir("batch-move-back");
            let (a, b) = (dir.join("A.md"), dir.join("Dest").join("A.md"));
            fs::create_dir_all(dir.join("Dest")).unwrap();
            fs::write(&a, "# A\n").unwrap();
            // The second note is gone when its turn comes.
            let missing = dir.join("Missing.md");
            let moves = [(a.clone(), b.clone()), (missing.clone(), dir.join("Dest").join("Missing.md"))];
            let ids = [path_identity(&a), None];
            let lmp = dir.join("last-move.txt");
            let earlier = move_batch(&dir, "Earlier");
            earlier.save(&lmp).unwrap();
            let _guard = lock_tree_writes();
            let ahead = UndoBatch { moves: moves.to_vec(), move_ids: ids.to_vec(), ..move_batch(&dir, "Now") };
            let previous = UndoBatch::save_ahead(Some(&lmp), Some(&ahead)).unwrap();
            let err = relocate_batch_or_rollback(
                &moves, &ids, Some(&lmp), previous,
                |moves, move_ids, writes| UndoBatch { moves, move_ids, writes, ..move_batch(&dir, "Now") },
                |i| {
                    if i == 1 && taken {
                        fs::write(&a, "# Taken\n").unwrap();
                    }
                },
            )
            .unwrap_err();
            drop(_guard);
            if taken {
                assert!(!err.to_string().contains("未改动任何文件"), "unexpected: {err}");
                assert!(err.to_string().contains("1 个移动回滚失败（A.md）"), "unexpected: {err}");
                let BatchError::Incomplete { undo, moves, .. } = err else { panic!("the moved note is lost from undo") };
                assert_eq!(moves, [(a.clone(), b.clone())]);
                let mut undo = *undo.unwrap();
                assert_eq!(undo.moves, [(a.clone(), b.clone())]);
                assert_eq!(UndoBatch::load(&lmp).as_ref(), Some(&undo));
                assert!(b.exists());
                fs::remove_file(&a).unwrap();
                undo_last_move_recoverable(&mut undo, &HashMap::new(), &dir.join("backups")).unwrap();
            } else {
                assert!(matches!(err, BatchError::Failed(_)), "unexpected: {err}");
                assert_eq!(UndoBatch::load(&lmp), Some(earlier));
            }
            assert_eq!(fs::read_to_string(&a).unwrap(), "# A\n");
            assert!(!b.exists());
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_renamed_note_edited_in_place_after_its_heading_changed_stays_moved() {
        let dir = temp_dir("rollback-edited-heading").canonicalize().unwrap();
        let root = dir.join("kb");
        write_tree(&root, &[("A.md", "# A\n"), ("Ref.md", "See [A](A.md).\n")]);
        let drafts = HashMap::new();
        let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let err = execute_library_rename_with_hooks(
            Some(&root), scope, &plan, true, &drafts, true, &dir.join("backups"), None,
            hooks(|| {}, || {}, |_, path| {
                if path == root.join("Ref.md") {
                    fs::write(&plan.target, "Edited in place\n").unwrap();
                    fs::write(path, "Changed before write\n").unwrap();
                }
            }),
        ).unwrap_err();
        let BatchError::Incomplete { moves, .. } = err else { panic!("missing rename") };
        assert_eq!(moves, [(plan.source, plan.target)]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rollback_reports_only_files_still_at_their_destinations() {
        let dir = temp_dir("rollback-destinations");
        write_tree(&dir, &[("Edited.md", "old"), ("Replaced.md", "old"), ("Back.md", "old"), ("Dest/", "")]);
        let planned = ["Edited.md", "Replaced.md", "Back.md", "Missing.md"]
            .map(|name| (dir.join(name), dir.join("Dest").join(name)));
        let ids: Vec<_> = planned.iter().map(|(from, _)| path_identity(from)).collect();
        let _guard = lock_tree_writes();
        let err = relocate_batch_or_rollback(
            &planned, &ids, None, None,
            |moves, move_ids, writes| UndoBatch { moves, move_ids, writes, ..move_batch(&dir, "Now") },
            |i| {
                if i == 3 {
                    fs::write(&planned[0].1, "edited in place").unwrap();
                    replace_keeping_old(&planned[1].1, &dir.join("held.md"), |p| fs::write(p, "old").unwrap());
                }
            },
        ).unwrap_err();
        let BatchError::Incomplete { moves, .. } = err else { panic!("missing rollback paths") };
        assert_eq!(moves, [planned[0].clone()]);
        assert!(planned[2].0.exists());
        let _ = fs::remove_dir_all(dir);
    }

    /// When the record of what stays applied after drift cannot be saved,
    /// the error says so, and the record saved before the rename (writes
    /// never made, no identities for those made) is not left to undo with.
    #[cfg(unix)]
    #[test]
    fn unsaved_partial_undo_is_reported_and_the_preflight_record_dropped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("partial-undo-unsaved");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        let undo_dir = dir.join("undo");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&undo_dir).unwrap();
        let root = root.canonicalize().unwrap();
        fs::write(root.join("A.md"), "# A\n").unwrap();
        let text = "See [A](A.md).\n";
        let refs: Vec<PathBuf> = (0..4).map(|i| root.join(format!("Ref{i}.md"))).collect();
        for r in &refs {
            fs::write(r, text).unwrap();
        }
        let drafts = HashMap::new();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let last_move = undo_dir.join("last-move.txt");
        fs::write(&last_move, "previous-undo").unwrap();
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut edited = false;
        let res = execute_library_rename_with_hooks(
            Some(&root), scope, &plan, true, &drafts, true, &backups, Some(&last_move),
            hooks(|| {}, || {}, |_, path| {
                let written = seen.iter().find(|s| refs.iter().any(|r| same_path_ci(r, s))).cloned();
                seen.push(path.to_path_buf());
                if !edited
                    && let Some(written) = written
                    && refs.iter().any(|r| same_path_ci(r, path))
                {
                    fs::write(&written, "Saved elsewhere.\n").unwrap();
                    fs::write(path, "Externally changed.\n").unwrap();
                    // The old name is taken again: the note cannot move back.
                    fs::write(root.join("A.md"), "# Taken\n").unwrap();
                    // No record can be saved from here on.
                    fs::set_permissions(&undo_dir, fs::Permissions::from_mode(0o555)).unwrap();
                    edited = true;
                }
            }),
        );
        fs::set_permissions(&undo_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let err = res.map(|_| ()).unwrap_err();
        assert!(edited);
        assert!(UndoBatch::load(&last_move).is_none(), "the record saved before the rename is still usable");
        assert!(err.to_string().contains("撤销记录未能保存"), "unexpected: {err}");
        assert!(matches!(&err, BatchError::Incomplete { undo: None, .. }));
        let BatchError::Incomplete { moves, .. } = err else { unreachable!() };
        assert_eq!(moves, [(root.join("A.md"), root.join("B.md"))]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file kept aside by a rollback is reported where it ends up: a
    /// folder moved back takes it along, and the report gives the full path.
    #[test]
    fn rollback_reports_where_a_kept_aside_ends_up() {
        let dir = temp_dir("kept-aside-moves");
        let root = dir.join("kb");
        let orig = root.join("Orig");
        let moved = root.join("Moved");
        fs::create_dir_all(moved.join("sub")).unwrap();
        let aside = moved.join("sub").join(".marklore-old-1-1.tmp");
        fs::write(&aside, "saved\n").unwrap();
        let mut drift = WriteDrift {
            file: "Note.md".to_string(),
            reason: None,
            report: RollbackReport::default(),
            rolled_back_ids: Vec::new(),
            remaining_writes: Vec::new(),
        };
        drift.report.failed_files.push("Note.md: busy".to_string());
        drift.report.kept_asides.push(aside);
        let (left, _) = roll_back_moves(&[(orig.clone(), moved.clone())], &[None], &mut drift);
        assert!(left.is_empty());
        let now = orig.join("sub").join(".marklore-old-1-1.tmp");
        assert_eq!(drift.report.kept_asides, vec![now.clone()]);
        assert_eq!(fs::read_to_string(&now).unwrap(), "saved\n");
        let msg = drift.report.format_undo_error("Note.md", "changed");
        assert!(msg.contains(&now.display().to_string()), "unexpected: {msg}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Removes `path` and creates a file with `bytes` and the old file's
    /// modification time that takes the old file's inode, as ext4 may give a
    /// new file a freed inode at once. False where the disk keeps no birth
    /// time or does not hand the inode out again (the race cannot be shown).
    #[cfg(unix)]
    fn recreate_reusing_inode(path: &Path, bytes: &[u8]) -> bool {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path).unwrap();
        if meta.created().is_err() {
            return false;
        }
        let (ino, size, mtime) = (meta.ino(), meta.len(), meta.modified().unwrap());
        assert_eq!(size, bytes.len() as u64);
        let parking = path.with_extension("parked");
        fs::create_dir_all(&parking).unwrap();
        // A birth time a few clock ticks later than the old file's.
        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::remove_file(path).unwrap();
        let mut found = false;
        for i in 0..4096 {
            let mut f = File::create(path).unwrap();
            if f.metadata().unwrap().ino() == ino {
                f.write_all(bytes).unwrap();
                f.set_modified(mtime).unwrap();
                found = true;
                break;
            }
            drop(f);
            fs::rename(path, parking.join(i.to_string())).unwrap();
        }
        fs::remove_dir_all(&parking).unwrap();
        if !found {
            let _ = fs::remove_file(path);
            fs::write(path, bytes).unwrap();
        }
        found
    }

    /// A backlink beyond the first chunk, replaced between the preview read
    /// and its write by a file with its bytes, modification time and inode,
    /// still differs by its birth time: it is left as it is and the rename
    /// rolls back.
    #[cfg(unix)]
    #[test]
    fn later_chunk_refuses_a_replacement_that_took_the_inode() {
        let dir = temp_dir("chunk-inode-reuse");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let a = root.join("A.md");
        fs::write(&a, "# A\n").unwrap();
        let text = "See [A](A.md).\n";
        let refs: Vec<PathBuf> = (0..HELD_FILES_MAX + 8).map(|i| root.join(format!("Ref{i}.md"))).collect();
        for r in &refs {
            fs::write(r, text).unwrap();
        }
        let drafts = HashMap::new();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut victim = None;
        let mut reused = false;
        let res = execute_library_rename_with_hooks(
            Some(&root), scope, &plan, true, &drafts, true, &backups, None,
            hooks(|| {}, || {}, |idx, path| {
                seen.push(path.to_path_buf());
                if idx == HELD_FILES_MAX - 1 {
                    // The next chunk is read once this write is done.
                    let later = refs.iter().find(|r| !seen.iter().any(|s| same_path_ci(s, r))).unwrap();
                    reused = recreate_reusing_inode(later, text.as_bytes());
                    victim = Some((later.clone(), path_identity(later)));
                }
            }),
        );
        let (victim, victim_id) = victim.expect("the first chunk should be written");
        if !reused {
            eprintln!("skipped: this disk did not reuse the inode or keeps no birth time");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let err = res.map(|_| ()).unwrap_err();
        assert!(err.to_string().contains("刚被修改"), "unexpected: {err}");
        assert_eq!(fs::read_to_string(&victim).unwrap(), text);
        assert_eq!(path_identity(&victim), victim_id);
        assert!(a.exists());
        assert!(!root.join("B.md").exists());
        assert!(refs.iter().all(|r| fs::read_to_string(r).unwrap() == text));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A rollback after drift leaves a written file that another program
    /// saved again with the same bytes, modification time and inode: it
    /// differs by its birth time, so it is not put back over.
    #[cfg(unix)]
    #[test]
    fn rollback_leaves_a_rewrite_replaced_with_its_inode() {
        let dir = temp_dir("rollback-inode-reuse");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let a = root.join("A.md");
        fs::write(&a, "# A\n").unwrap();
        let text = "See [A](A.md).\n";
        let rewritten = "See [A](B.md).\n";
        let refs: Vec<PathBuf> = (0..4).map(|i| root.join(format!("Ref{i}.md"))).collect();
        for r in &refs {
            fs::write(r, text).unwrap();
        }
        let drafts = HashMap::new();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let previous_undo = dir.join("last-move.txt");
        fs::write(&previous_undo, "previous-undo").unwrap();
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut victim = None;
        let mut reused = false;
        let res = execute_library_rename_with_hooks(
            Some(&root), scope, &plan, true, &drafts, true, &backups, Some(&previous_undo),
            hooks(|| {}, || {}, |_, path| {
                let written = seen.iter().find(|s| refs.iter().any(|r| same_path_ci(r, s))).cloned();
                seen.push(path.to_path_buf());
                if victim.is_none()
                    && let Some(written) = written
                    && refs.iter().any(|r| same_path_ci(r, path))
                {
                    reused = recreate_reusing_inode(&written, rewritten.as_bytes());
                    victim = Some((written.clone(), path_identity(&written)));
                    fs::write(path, "Externally changed.\n").unwrap();
                    // The old name is taken again: the note cannot move back.
                    fs::write(&a, "# Taken\n").unwrap();
                }
            }),
        );
        let (victim, victim_id) = victim.expect("a second backlink should be written");
        if !reused {
            eprintln!("skipped: this disk did not reuse the inode or keeps no birth time");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let err = res.map(|_| ()).unwrap_err();
        assert!(err.to_string().contains("已保留撤销记录"), "unexpected: {err}");
        assert_eq!(fs::read_to_string(&victim).unwrap(), rewritten);
        assert_eq!(path_identity(&victim), victim_id);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A write the rollback could not put back, inside a folder it did move
    /// back, is named where it is now in the record of what stays applied:
    /// undoing that record still finds it.
    #[test]
    fn partial_undo_follows_a_write_left_in_a_folder_moved_back() {
        let dir = temp_dir("partial-undo-folder-back");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        let orig = root.join("Orig");
        let moved = root.join("Dest").join("Orig");
        fs::create_dir_all(moved.join("sub")).unwrap();
        fs::create_dir_all(&backups).unwrap();
        let before = "See [A](../../A.md).\n";
        let written = "See [A](../../../A.md).\n";
        let child = moved.join("sub").join("Note.md");
        fs::write(&child, written).unwrap();
        let rec = FileRewriteRecord {
            path: child.clone(),
            before: backups::sha256_hex(before.as_bytes()),
            after: backups::sha256_hex(written.as_bytes()),
            backup: backups::backup(&backups, &child, before.as_bytes()).unwrap(),
            after_backup: None,
            inverse_edits: Vec::new(),
            after_id: path_identity(&child),
        };
        let mut drift = WriteDrift {
            file: "Ref.md".to_string(),
            reason: None,
            report: RollbackReport::default(),
            rolled_back_ids: Vec::new(),
            remaining_writes: vec![rec],
        };
        drift.report.failed_files.push("Note.md: busy".to_string());
        let (left, left_ids) = roll_back_moves(&[(orig.clone(), moved.clone())], &[path_identity(&moved)], &mut drift);
        assert!(left.is_empty());
        let now = orig.join("sub").join("Note.md");
        assert_eq!(drift.remaining_writes[0].path, now);
        let partial = UndoBatch {
            kind: UndoKind::Move { name: "Orig".to_string(), to: "Dest".to_string() },
            moves: left,
            move_ids: left_ids,
            writes: drift.remaining_writes,
            draft_undos: Vec::new(),
            links: true,
            anchors: Vec::new(),
            earlier: None,
        };
        let (_, skipped) = test_undo(&partial, &HashMap::new(), &backups).unwrap();
        assert!(skipped.is_empty(), "unexpected: {skipped:?}");
        assert_eq!(fs::read_to_string(&now).unwrap(), before);
        let _ = fs::remove_dir_all(&dir);
    }

    fn move_batch(dir: &Path, name: &str) -> UndoBatch {
        UndoBatch {
            kind: UndoKind::Move { name: name.to_string(), to: "Dest".to_string() },
            moves: vec![(dir.join(format!("{name}.md")), dir.join("Dest").join(format!("{name}.md")))],
            move_ids: vec![None],
            writes: Vec::new(),
            draft_undos: Vec::new(),
            links: true,
            anchors: Vec::new(),
            earlier: None,
        }
    }

    #[test]
    fn unreadable_previous_undo_stops_rename_before_preflight() {
        let dir = temp_dir("unreadable-previous-undo");
        let root = dir.join("kb");
        write_tree(&root, &[("A.md", "# A\n")]);
        let root = root.canonicalize().unwrap();
        let lmp = dir.join("last-move");
        #[cfg(windows)]
        let locked = {
            use std::os::windows::fs::OpenOptionsExt;
            move_batch(&dir, "Previous").save(&lmp).unwrap();
            // FILE_SHARE_DELETE allows replacement but denies a snapshot read.
            fs::OpenOptions::new().read(true).share_mode(4).open(&lmp).unwrap()
        };
        #[cfg(not(windows))]
        fs::create_dir(&lmp).unwrap();
        let drafts = HashMap::new();
        let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
        let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
        let err = execute_library_rename(&root, scope, &plan, true, &drafts, &dir.join("backups"), Some(&lmp)).unwrap_err();
        assert!(err.to_string().contains("无法读取之前的撤销记录"), "unexpected: {err}");
        #[cfg(windows)]
        {
            drop(locked);
            assert_eq!(UndoBatch::load(&lmp), Some(move_batch(&dir, "Previous")));
        }
        assert!(root.join("A.md").exists() && !root.join("B.md").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_final_save_disables_preflight_but_keeps_completed_undo() {
        let dir = temp_dir("failed-final-undo");
        let root = dir.join("kb");
        write_tree(&root, &[("SUMMARY.md", "- [Wrong](Right.md)\n"), ("Right.md", "# Right\n")]);
        let root = root.canonicalize().unwrap();
        let backups = dir.join("backups");
        let lmp = dir.join("last-move");
        let mark = dir.join("last-move.stale");
        let drafts = HashMap::new();
        let (out, _) = execute_unify_with_undo_hook(
            &root, &root, false, None, None, &drafts, &backups, Some(&lmp),
            |_, _| {}, || {
                assert_eq!(UndoBatch::load(&lmp).unwrap().writes.len(), 1);
                // An unreadable marker prevents the final save on every platform.
                fs::create_dir(&mark).unwrap();
            },
        ).unwrap();
        fs::remove_dir(&mark).unwrap();
        assert!(UndoBatch::load(&lmp).is_none());
        assert!(out.notices.iter().any(|s| s.contains("撤销记录未能保存")));
        assert_eq!(fs::read_to_string(root.join("SUMMARY.md")).unwrap(), "- [Right](Right.md)\n");
        let mut batch = out.undo.unwrap();
        undo_last_move_recoverable(&mut batch, &drafts, &backups).unwrap();
        assert_eq!(fs::read_to_string(root.join("SUMMARY.md")).unwrap(), "- [Wrong](Right.md)\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn failed_restore_marks_the_locked_preflight_stale() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = temp_dir("failed-undo-restore");
        let lmp = dir.join("last-move");
        let _guard = lock_tree_writes();
        move_batch(&dir, "Previous").save_locked(&lmp).unwrap();
        let previous = UndoBatch::save_ahead(Some(&lmp), Some(&move_batch(&dir, "Preflight"))).unwrap();
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&lmp).unwrap();
        let notices = keep_last_move(Some(&lmp), true, None, previous);
        drop(lock);
        assert!(notices.iter().any(|s| s.contains("之前的撤销记录无法恢复")));
        assert!(UndoBatch::load(&lmp).is_none());
        let _ = fs::remove_dir_all(dir);
    }

    /// A record that must never be undone but can be neither removed nor
    /// emptied (a sharing lock holds it) is marked stale beside it: it is
    /// never loaded again, after a restart too, while a record saved later
    /// loads as usual.
    #[test]
    fn a_stale_record_left_on_disk_is_never_loaded() {
        let dir = temp_dir("stale-undo-record");
        let lmp = dir.join("last-move.txt");
        move_batch(&dir, "Preflight").save_locked(&lmp).unwrap();
        let stale = fs::read(&lmp).unwrap();
        UndoBatch::invalidate_locked_with(&lmp, |_| Err(std::io::ErrorKind::PermissionDenied.into())).unwrap();
        assert_eq!(fs::read(&lmp).unwrap(), stale);
        assert!(UndoBatch::load(&lmp).is_none(), "the stale record is still usable");
        move_batch(&dir, "Next").save_locked(&lmp).unwrap();
        assert_eq!(UndoBatch::load(&lmp), Some(move_batch(&dir, "Next")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_preflight_record_locked_against_reads_is_marked_stale() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = temp_dir("stale-undo-no-sharing");
        let root = dir.join("kb");
        let dest = root.join("Dest");
        fs::create_dir_all(&dest).unwrap();
        let root = root.canonicalize().unwrap();
        let dest = root.join("Dest");
        let a = root.join("A.md");
        fs::write(&a, "# A\n").unwrap();
        let before = "See [A](A.md).\n";
        let after = "See [A](Dest/A.md).\n";
        for name in ["Ref1.md", "Ref2.md"] {
            fs::write(root.join(name), before).unwrap();
        }
        let lmp = dir.join("last-move.txt");
        let drafts = HashMap::new();
        let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
        let plan = plan_library_move(&root, &a, &dest, &drafts, scope).unwrap();
        let mut written = None;
        let mut never_written = None;
        let mut preflight = Vec::new();
        let mut locked = None;
        let err = {
            let _guard = lock_tree_writes();
            execute_library_move_inner(
                scope, &plan, false, true, &drafts, &dir.join("backups"), Some(&lmp),
                |idx, path| match idx {
                    0 => written = Some(path.to_path_buf()),
                    1 => {
                        // An unrelated save makes the first write impossible
                        // to roll back, and a new note at the old name the
                        // move. The second file takes the planned bytes from
                        // an editor and is never written by us.
                        fs::write(&a, "# Taken\n").unwrap();
                        let written = written.as_ref().unwrap();
                        assert_eq!(fs::read_to_string(written).unwrap(), after);
                        fs::write(written, "Saved elsewhere.\n").unwrap();
                        fs::write(path, after).unwrap();
                        never_written = Some(path.to_path_buf());
                        preflight = fs::read(&lmp).unwrap();
                        locked = Some(fs::OpenOptions::new().read(true).share_mode(0).open(&lmp).unwrap());
                        assert_eq!(fs::read(&lmp).unwrap_err().raw_os_error(), Some(32));
                    }
                    _ => unreachable!(),
                },
            )
            .unwrap_err()
        };
        drop(locked.take().expect("the preflight record was locked"));
        assert!(err.to_string().contains("撤销记录未能保存"), "unexpected: {err}");
        assert!(!err.to_string().contains("之前的撤销记录也未能作废"), "unexpected: {err}");
        assert_eq!(fs::read(&lmp).unwrap(), preflight);
        let raw = UndoBatch::parse(std::str::from_utf8(&preflight).unwrap()).unwrap();
        let never_written = never_written.unwrap();
        let after_hash = backups::sha256_hex(after.as_bytes());
        assert!(raw.writes.iter().any(|w| w.path == never_written && w.after == after_hash));
        assert!(UndoBatch::load(&lmp).is_none(), "a fresh load can undo a write we never made");
        let mark = lmp.with_file_name("last-move.txt.stale");
        let marker_lock = fs::OpenOptions::new().read(true).share_mode(0).open(&mark).unwrap();
        assert_eq!(fs::read(&mark).unwrap_err().raw_os_error(), Some(32));
        assert_eq!(fs::read(&lmp).unwrap(), preflight);
        assert!(UndoBatch::load(&lmp).is_none(), "a locked stale marker let the preflight record load");
        drop(marker_lock);
        assert_eq!(fs::read_to_string(never_written).unwrap(), after);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_later_operation_does_not_revive_a_stale_undo_snapshot() {
        // Both operations check the raw snapshot against the mark removed at preflight.
        for rename in [false, true] {
            let dir = temp_dir("stale-undo-later-operation");
            let lmp = dir.join("last-move.txt");
            {
                let _guard = lock_tree_writes();
                move_batch(&dir, "Stale").save_locked(&lmp).unwrap();
                UndoBatch::invalidate_locked_with(&lmp, |_| Err(std::io::ErrorKind::PermissionDenied.into())).unwrap();
            }
            let stale_bytes = fs::read(&lmp).unwrap();
            assert!(UndoBatch::load(&lmp).is_none());

            let root = dir.join("kb");
            fs::create_dir_all(root.join("Dest")).unwrap();
            let root = root.canonicalize().unwrap();
            let a = root.join("A.md");
            let reference = root.join("Ref.md");
            fs::write(&a, "# A\n").unwrap();
            fs::write(&reference, "See [A](A.md).\n").unwrap();
            let drafts = HashMap::new();
            let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
            let backups = dir.join("backups");
            let drift = || {
                assert_ne!(fs::read(&lmp).unwrap(), stale_bytes, "the later preflight must replace the record");
                fs::write(&reference, "Saved elsewhere.\n").unwrap();
            };
            let err = if rename {
                let plan = test_plan_rename(&root, &root, "A.md", "B", &drafts).unwrap();
                let _guard = lock_tree_writes();
                execute_library_rename_with_hooks(
                    Some(&root), scope, &plan, true, &drafts, true, &backups, Some(&lmp),
                    hooks(|| {}, drift, |_, _| {}),
                )
                .unwrap_err()
            } else {
                let plan = plan_library_move(&root, &a, &root.join("Dest"), &drafts, scope).unwrap();
                let _guard = lock_tree_writes();
                execute_library_move_inner(
                    scope, &plan, false, true, &drafts, &backups, Some(&lmp), |_, _| drift(),
                )
                .unwrap_err()
            };
            assert!(err.to_string().contains("刚被修改"), "unexpected: {err}");
            assert_eq!(fs::read_to_string(&a).unwrap(), "# A\n");
            assert!(!root.join("Dest").join("A.md").exists());
            assert!(!root.join("B.md").exists());
            assert_eq!(fs::read_to_string(&reference).unwrap(), "Saved elsewhere.\n");
            assert!(UndoBatch::load(&lmp).is_none(), "the failed operation revived a stale record");
            assert_eq!(fs::read(&lmp).unwrap_err().kind(), std::io::ErrorKind::NotFound);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn rename_and_unify_abort_if_stale_undo_marker_is_unreadable() {
        for rename in [true, false] {
            let dir = temp_dir("unreadable-stale-marker");
            let lmp = dir.join("last-move.txt");
            let mark = dir.join("last-move.txt.stale");
            let stale = move_batch(&dir, "Stale");
            {
                let _guard = lock_tree_writes();
                stale.save_locked(&lmp).unwrap();
                UndoBatch::invalidate_locked_with(&lmp, |_| Err(std::io::ErrorKind::PermissionDenied.into())).unwrap();
            }
            let stale_bytes = fs::read(&lmp).unwrap();
            let marker_bytes = fs::read(&mark).unwrap();
            #[cfg(windows)]
            let mut marker_lock = {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_SHARE_DELETE: u32 = 4;
                let lock = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_DELETE).open(&mark).unwrap();
                assert_eq!(fs::read_to_string(&mark).unwrap_err().raw_os_error(), Some(32));
                Some(lock)
            };
            #[cfg(not(windows))]
            let marker_bytes = {
                // A read error with a removable directory entry, even under root.
                let mut bytes = marker_bytes;
                bytes.push(0xff);
                fs::write(&mark, &bytes).unwrap();
                assert_eq!(fs::read_to_string(&mark).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
                bytes
            };
            assert!(UndoBatch::load(&lmp).is_none());

            let root = dir.join("kb");
            fs::create_dir_all(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let note = root.join("old.md");
            let index = root.join("_目录.md");
            let reference = root.join("Ref.md");
            let note_text = "Body without heading.\n";
            let index_text = "# Root\n\n- [Target Title](old.md)\n- [Ref](Ref.md)\n";
            let ref_text = "# Ref\n\nSee [old](old.md).\n";
            fs::write(&note, note_text).unwrap();
            fs::write(&index, index_text).unwrap();
            fs::write(&reference, ref_text).unwrap();
            let drafts = HashMap::new();
            let backups = dir.join("backups");
            let mut ran_past_preflight = false;
            let drift = || {
                // The old preflight could remove the marker, then roll back
                // to its raw snapshot when this external edit stopped it.
                #[cfg(windows)]
                drop(marker_lock.take());
                ran_past_preflight = true;
                fs::write(&reference, "Saved elsewhere.\n").unwrap();
            };
            let err = if rename {
                let scope = LinkScope { roots: &[root.clone()], excluded: &[] };
                let plan = test_plan_rename(&root, &root, "old.md", "Renamed", &drafts).unwrap();
                let _guard = lock_tree_writes();
                execute_library_rename_with_hooks(
                    Some(&root), scope, &plan, true, &drafts, true, &backups, Some(&lmp),
                    hooks(|| {}, drift, |_, _| {}),
                )
                .unwrap_err()
            } else {
                let mut drift = drift;
                execute_unify_with_undo_hook(
                    &root, &root, false, None, None, &drafts, &backups, Some(&lmp),
                    |_, path| {
                        if same_path_ci(path, &reference) {
                            drift();
                        }
                    },
                    || {},
                )
                .unwrap_err()
            };
            #[cfg(windows)]
            drop(marker_lock.take());
            assert_eq!(fs::read(&lmp).unwrap(), stale_bytes);
            assert_eq!(fs::read(&mark).unwrap(), marker_bytes);
            assert!(UndoBatch::load(&lmp).is_none());
            assert!(err.to_string().contains("无法保存撤销记录"), "unexpected: {err}");
            assert!(!ran_past_preflight);
            assert_eq!(fs::read_to_string(&note).unwrap(), note_text);
            assert_eq!(fs::read_to_string(&index).unwrap(), index_text);
            assert_eq!(fs::read_to_string(&reference).unwrap(), ref_text);
            assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// When the record saved before a batch can be neither replaced,
    /// removed, emptied nor marked stale, the error says it must not be
    /// used.
    #[cfg(unix)]
    #[test]
    fn a_preflight_record_that_cannot_be_invalidated_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("stale-undo-unremovable");
        let undo_dir = dir.join("undo");
        fs::create_dir_all(&undo_dir).unwrap();
        let lmp = undo_dir.join("last-move.txt");
        move_batch(&dir, "Preflight").save_locked(&lmp).unwrap();
        fs::set_permissions(&lmp, fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(&undo_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let writable = File::create(undo_dir.join("probe")).is_ok() || fs::OpenOptions::new().write(true).open(&lmp).is_ok();
        let mut drift = WriteDrift {
            file: "Ref.md".to_string(),
            reason: None,
            report: RollbackReport::default(),
            rolled_back_ids: Vec::new(),
            remaining_writes: Vec::new(),
        };
        drift.report.failed_files.push("Note.md: busy".to_string());
        let msg = drift_error(drift, (Vec::new(), Vec::new()), Some(&lmp), None, |moves, move_ids, writes| {
            UndoBatch { moves, move_ids, writes, ..move_batch(&dir, "Partial") }
        });
        fs::set_permissions(&undo_dir, fs::Permissions::from_mode(0o755)).unwrap();
        if writable {
            eprintln!("skipped: running with permission to write any file");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        assert!(msg.to_string().contains("撤销记录未能保存"), "unexpected: {msg}");
        assert!(msg.to_string().contains("之前的撤销记录也未能作废"), "unexpected: {msg}");
        let _ = fs::remove_dir_all(&dir);
    }

    fn legacy_rename_with_two_backlinks(root: &Path, backups: &Path) -> UndoBatch {
        use super::super::undo_io::undo_escape;

        fs::create_dir_all(root).unwrap();
        let old = root.join("A.md");
        let renamed = root.join("B.md");
        fs::write(&renamed, "# A\n").unwrap();
        let mut record = format!(
            "marklore-last-move 1\nkind\trename\tA.md\tB.md\nlinks\t1\nmove\t{}\t{}\n",
            undo_escape(&old.to_string_lossy()),
            undo_escape(&renamed.to_string_lossy()),
        );
        let before = b"See [A](A.md).\n";
        let after = b"See [A](B.md).\n";
        for name in ["Ref1.md", "Ref2.md"] {
            let file = root.join(name);
            fs::write(&file, after).unwrap();
            let backup = backups::backup(backups, &file, before).unwrap();
            record.push_str(&format!(
                "write\t{}\t{}\t{}\t{}\n",
                undo_escape(&file.to_string_lossy()),
                backups::sha256_hex(before),
                backups::sha256_hex(after),
                undo_escape(&backup.to_string_lossy()),
            ));
        }
        let batch = UndoBatch::parse(&record).unwrap();
        assert_eq!(batch.move_ids, vec![None]);
        assert!(batch.writes.iter().all(|write| write.after_id.is_none()));
        batch
    }

    #[test]
    fn undo_v1_rename_skips_deleted_backlink_on_local_disk() {
        let dir = temp_dir("undo-v1-deleted-backlink");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        let mut batch = legacy_rename_with_two_backlinks(&root, &backups);
        let deleted = root.join("Ref2.md");
        fs::remove_file(&deleted).unwrap();

        let (outcome, skipped) =
            undo_last_move_recoverable(&mut batch, &HashMap::new(), &backups).unwrap();
        assert_eq!(outcome.moves, vec![(root.join("B.md"), root.join("A.md"))]);
        assert_eq!(fs::read(root.join("A.md")).unwrap(), b"# A\n");
        assert!(!root.join("B.md").exists());
        assert!(!deleted.exists());
        let restored = root.join("Ref1.md");
        assert_eq!(fs::read(&restored).unwrap(), b"See [A](A.md).\n");
        assert_eq!(outcome.rewritten_paths, vec![restored]);
        assert_eq!(skipped, vec!["Ref2.md".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_v1_rename_skips_edited_backlink_on_identityless_share() {
        let dir = temp_dir("undo-v1-edited-backlink");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        let mut batch = legacy_rename_with_two_backlinks(&root, &backups);
        // Undo visits the writes in reverse order, so Ref2.md is restored first.
        let edited = root.join("Ref1.md");
        let changed = b"See [A](B.md). External edit.\n";
        fs::write(&edited, changed).unwrap();
        let lookups = Cell::new(0);
        let (outcome, skipped) = undo_last_move_with_replacer(
            &mut batch, &HashMap::new(), &backups,
            |_, _, _, _| panic!("no saved draft to restore"),
            |_| {
                lookups.set(lookups.get() + 1);
                Err(std::io::ErrorKind::Unsupported.into())
            },
        )
        .unwrap();

        // Publication queries identity for at least the staged and current files.
        assert!(lookups.get() >= 2);
        assert_eq!(outcome.moves, vec![(root.join("B.md"), root.join("A.md"))]);
        assert_eq!(fs::read(root.join("A.md")).unwrap(), b"# A\n");
        assert!(!root.join("B.md").exists());
        assert_eq!(fs::read(&edited).unwrap(), changed.as_slice());
        let restored = root.join("Ref2.md");
        assert_eq!(fs::read(&restored).unwrap(), b"See [A](A.md).\n");
        assert_eq!(outcome.rewritten_paths, vec![restored]);
        assert_eq!(skipped, vec!["Ref1.md".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_v1_keeps_persisted_record_if_backlink_disappears_before_publish() {
        let dir = temp_dir("undo-v1-backlink-disappears");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        let record = dir.join("last-move.txt");
        legacy_rename_with_two_backlinks(&root, &backups).save(&record).unwrap();
        let mut batch = UndoBatch::load(&record).unwrap();
        let first = root.join("Ref2.md");
        let missing = root.join("Ref1.md");
        let aside = dir.join("sync-hold.md");
        let before = b"See [A](A.md).\n";
        let after = b"See [A](B.md).\n";

        let err = undo_last_move_with_replacer(
            &mut batch, &HashMap::new(), &backups,
            |_, _, _, _| panic!("no saved draft to restore"),
            |file| {
                // The second backlink has been read and staged once the first
                // has been restored and the next identity lookup runs.
                if fs::read(&first).unwrap() == before && !aside.exists() {
                    fs::rename(&missing, &aside).unwrap();
                }
                FileIdentity::try_from_file(file)
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("Ref1.md"), "unexpected: {err}");
        assert!(!root.join("A.md").exists());
        assert_eq!(fs::read(root.join("B.md")).unwrap(), b"# A\n");
        assert_eq!(fs::read(&first).unwrap(), after);
        assert!(!missing.exists());
        assert_eq!(fs::read(&aside).unwrap(), after);
        assert!(UndoBatch::load(&record).is_some());

        // The queue saves the updated record after rollback. It can still
        // be loaded and retried once the sync client moves the note back.
        batch.save(&record).unwrap();
        let mut retained = UndoBatch::load(&record).unwrap();
        fs::rename(&aside, &missing).unwrap();
        let (outcome, skipped) =
            undo_last_move_recoverable(&mut retained, &HashMap::new(), &backups).unwrap();
        assert!(skipped.is_empty());
        assert_eq!(outcome.rewritten_paths, vec![first.clone(), missing.clone()]);
        assert_eq!(fs::read(&first).unwrap(), before);
        assert_eq!(fs::read(&missing).unwrap(), before);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn undo_v1_refuses_symlink_with_matching_hash_without_identity() {
        let dir = temp_dir("undo-v1-matching-symlink");
        let root = dir.join("kb");
        let backups = dir.join("backups");
        let mut batch = legacy_rename_with_two_backlinks(&root, &backups);
        let file = root.join("Ref2.md");
        let target = dir.join("target.md");
        fs::rename(&file, &target).unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert_eq!(backups::sha256_hex(&fs::read(&file).unwrap()), batch.writes[1].after);

        let err = undo_last_move_with_replacer(
            &mut batch, &HashMap::new(), &backups,
            |_, _, _, _| panic!("no saved draft to restore"),
            |_| Err(std::io::ErrorKind::Unsupported.into()),
        )
        .unwrap_err();
        assert!(err.to_string().contains("Ref2.md"), "unexpected: {err}");
        assert_eq!(fs::read_link(&file).unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), b"See [A](B.md).\n");
        assert!(!root.join("A.md").exists());
        assert_eq!(fs::read(root.join("B.md")).unwrap(), b"# A\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_v1_repair_uses_hashes_when_file_identity_is_unsupported() {
        use super::super::undo_io::undo_escape;

        let dir = temp_dir("undo-v1-unsupported-identity");
        let backups = dir.join("backups");
        fs::create_dir_all(&backups).unwrap();
        let file = dir.join("Note.md");
        let before = b"See [A](A.md).\n";
        let written = b"See [A](B.md).\n";
        let changed = b"See [A](C.md).\n";
        let backup = backups::backup(&backups, &file, before).unwrap();
        let mut batch = UndoBatch::parse(&format!(
            "marklore-last-move 1\nkind\trepair\tNote.md\tB.md\nwrite\t{}\t{}\t{}\t{}\n",
            undo_escape(&file.to_string_lossy()),
            backups::sha256_hex(before),
            backups::sha256_hex(written),
            undo_escape(&backup.to_string_lossy()),
        ))
        .unwrap();
        assert!(batch.writes[0].after_id.is_none());
        let record = batch.serialize();
        let undo = |batch: &mut UndoBatch| {
            undo_last_move_with_replacer(
                batch, &HashMap::new(), &backups,
                |_, _, _, _| panic!("no saved draft to restore"),
                |_| Err(std::io::ErrorKind::Unsupported.into()),
            )
        };

        fs::write(&file, changed).unwrap();
        let (outcome, skipped) = undo(&mut batch).unwrap();
        assert!(outcome.rewritten_paths.is_empty());
        assert_eq!(skipped, vec!["Note.md".to_string()]);
        assert_eq!(fs::read(&file).unwrap(), changed.as_slice());
        assert_eq!(batch.serialize(), record);

        fs::write(&file, written).unwrap();
        let (outcome, skipped) = undo(&mut batch).unwrap();
        assert!(skipped.is_empty(), "unexpected: {skipped:?}");
        assert_eq!(outcome.rewritten_paths, vec![file.clone()]);
        assert_eq!(fs::read(&file).unwrap(), before.as_slice());

        fs::write(&file, written).unwrap();
        let result = restore_file_legacy(&file, &batch.writes[0], &backups, |_| {
            Err(std::io::ErrorKind::Unsupported.into())
        });
        assert!(matches!(result, RestoreFileResult::Restored { undo_output_id: None, .. }));
        assert_eq!(fs::read(&file).unwrap(), before.as_slice());

        fs::write(&file, written).unwrap();
        let edit_pending = Cell::new(true);
        let result = restore_file_legacy(&file, &batch.writes[0], &backups, |_| {
            // The staged file's identity is queried before the final byte check.
            if edit_pending.replace(false) {
                fs::write(&file, changed).unwrap();
            }
            Err(std::io::ErrorKind::Unsupported.into())
        });
        assert!(matches!(result, RestoreFileResult::Failed(_)));
        assert_eq!(fs::read(&file).unwrap(), changed.as_slice());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_checks_identity_before_reading_and_bounds_the_read() {
        use std::io::Seek;

        let dir = temp_dir("undo-restore-large-replacement");
        let backups = dir.join("backups");
        fs::create_dir_all(&backups).unwrap();
        let file = dir.join("Note.md");
        let before = b"original\n";
        let after = b"written\n";
        fs::write(&file, after).unwrap();
        let mut rec = FileRewriteRecord {
            path: file.clone(),
            before: backups::sha256_hex(before),
            after: backups::sha256_hex(after),
            backup: backups::backup(&backups, &file, before).unwrap(),
            after_backup: None,
            inverse_edits: Vec::new(),
            after_id: path_identity(&file),
        };
        assert!(rec.after_id.is_some());

        // The same file can grow after its identity was captured.
        let (opened, id) = open_rewrite_file(&file).unwrap();
        assert_eq!(rec.after_id.as_ref(), Some(&id));
        let mut growth_cursor = opened.try_clone().unwrap();
        fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(64).unwrap();
        let res = restore_file_checked(&file, &rec, &backups, Ok((opened, Some(id))));
        assert!(matches!(res, RestoreFileResult::SkippedModified));
        assert_eq!(growth_cursor.stream_position().unwrap(), after.len() as u64 + 1);
        assert_eq!(fs::metadata(&file).unwrap().len(), 64);
        drop(growth_cursor);

        let large_size = 1024 * 1024;
        replace_keeping_old(&file, &dir.join("old.md"), |p| {
            File::create(p).unwrap().set_len(large_size).unwrap();
        });
        let (opened, id) = open_rewrite_file(&file).unwrap();
        assert_ne!(rec.after_id.as_ref(), Some(&id));
        let mut cursor = opened.try_clone().unwrap();
        let res = restore_file_checked(&file, &rec, &backups, Ok((opened, Some(id.clone()))));
        assert!(matches!(res, RestoreFileResult::SkippedModified));
        assert_eq!(cursor.stream_position().unwrap(), 0);
        assert_eq!(path_identity(&file).as_ref(), Some(&id));
        assert_eq!(fs::metadata(&file).unwrap().len(), large_size);

        // Simulate a matching reported size too large for any Vec allocation.
        let (opened, mut id) = open_rewrite_file(&file).unwrap();
        id.size = isize::MAX as u64 + 1;
        rec.after_id = Some(id.clone());
        let mut overflow_cursor = opened.try_clone().unwrap();
        let res = restore_file_checked(&file, &rec, &backups, Ok((opened, Some(id))));
        assert!(matches!(res, RestoreFileResult::SkippedModified));
        assert_eq!(overflow_cursor.stream_position().unwrap(), 0);
        drop((cursor, overflow_cursor));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Undo keeps the file it checked open until it is replaced, as a
    /// forward rewrite does: a file recreated in its place with the same
    /// bytes is left as it is. The new file's identity stands in for the
    /// old one here (ext4 may give it the freed inode within one timestamp
    /// tick): only the handle tells them apart.
    #[cfg(unix)]
    #[test]
    fn undo_restore_refuses_a_recreated_file_that_took_the_identity() {
        let dir = temp_dir("undo-restore-held");
        let backups = dir.join("backups");
        fs::create_dir_all(&backups).unwrap();
        let file = dir.join("Note.md");
        let before = "See [A](A.md).\n";
        let written = "See [A](B.md).\n";
        fs::write(&file, written).unwrap();
        let backup = backups::backup(&backups, &file, before.as_bytes()).unwrap();
        let (bytes, _, held) = read_file_held(&file).unwrap();
        fs::remove_file(&file).unwrap();
        fs::write(&file, written).unwrap();
        let taken_id = path_identity(&file).unwrap();
        let rec = FileRewriteRecord {
            path: file.clone(),
            before: backups::sha256_hex(before.as_bytes()),
            after: backups::sha256_hex(written.as_bytes()),
            backup,
            after_backup: None,
            inverse_edits: Vec::new(),
            after_id: Some(taken_id.clone()),
        };
        let res = restore_file_held(&file, &rec, &backups, (bytes, taken_id.clone(), held));
        assert!(matches!(res, RestoreFileResult::Failed(_)), "the recreated file was restored over");
        assert_eq!(fs::read_to_string(&file).unwrap(), written);
        assert_eq!(path_identity(&file), Some(taken_id));
        // Without the handle the identity alone lets it through.
        let (bytes, id, held) = read_file_held(&file).unwrap();
        held.release();
        let res = restore_file_held(&file, &rec, &backups, (bytes, id, held));
        assert!(matches!(res, RestoreFileResult::Restored { .. }));
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A move or unify whose index is no longer the regular file found
    /// (swapped for a link) stops before changing anything instead of
    /// leaving the index without its edit; an index that is gone has
    /// nothing to edit.
    #[cfg(unix)]
    #[test]
    fn index_edit_refuses_an_index_swapped_for_a_link() {
        let dir = temp_dir("index-swapped-link");
        let idx = dir.join("_目录.md");
        let elsewhere = dir.join("elsewhere.md");
        fs::write(&elsewhere, "- [A](A.md)\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &idx).unwrap();
        let insert = |t: &str| Some(format!("{t}- [B](B.md)\n"));
        let mut writes = Vec::new();
        let err = upsert_prepared_disk_write(&mut writes, &idx, idx.clone(), None, false, &mut Vec::new(), insert).unwrap_err();
        assert!(err.contains("刚被修改"), "unexpected: {err}");
        assert!(writes.is_empty());
        fs::remove_file(&idx).unwrap();
        upsert_prepared_disk_write(&mut writes, &idx, idx.clone(), None, false, &mut Vec::new(), insert).unwrap();
        assert!(writes.is_empty());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "- [A](A.md)\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn move_link_preparation_refuses_an_index_whose_lookup_is_denied() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("index-lookup-denied");
        let folder = dir.join("selected");
        fs::create_dir(&folder).unwrap();
        let idx = folder.join("_目录.md");
        let original = "- [A](A.md)\n";
        fs::write(&idx, original).unwrap();

        let selected = vec![idx.clone()];
        let from = folder.join("A.md").to_string_lossy().into_owned();
        let to = folder.join("B.md").to_string_lossy().into_owned();
        let mut writes = Vec::new();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
        let lookup = fs::symlink_metadata(&idx);
        let result = prepare_move_link_rewrites(
            selected, &[(from, to)], &no_twins(), &HashMap::new(), &mut HashMap::new(), &mut writes, &mut Vec::new(),
        );
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        if lookup.is_ok() {
            eprintln!("skipped: running with permission to look up any file");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let error = lookup.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(result.unwrap_err(), error.to_string());
        assert!(writes.is_empty());
        assert_eq!(fs::read_to_string(&idx).unwrap(), original);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_trash_moves_temp_file_and_cleans_up() {
        let dir = temp_dir("macos-trash");
        let file = dir.join("note.md");
        fs::write(&file, b"trash me").unwrap();
        let trashed = trash_item_macos(&file).unwrap();
        assert!(!file.exists(), "original file should be moved to Trash");
        if let Some(trashed_path) = trashed {
            let _ = fs::remove_file(trashed_path);
        }
        assert!(trash_item_macos(&dir.join("missing.md")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn linux_trash_and_reveal_report_unsupported_outside_script_mode() {
        let dir = temp_dir("linux-trash-reveal");
        let file = dir.join("note.md");
        fs::write(&file, b"keep me").unwrap();
        assert!(send_to_recycle_bin(&file).is_err());
        assert!(file.exists());
        assert!(reveal_in_explorer(&file, false, false).is_err());
        assert!(reveal_in_explorer(&file, false, true).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn reveal_in_finder_passes_r_flag_dash_safe_arg_and_surfaces_failure() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("reveal-finder");
        let log = dir.join("args.txt");
        let open_ok = dir.join("open-ok");
        fs::write(
            &open_ok,
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&open_ok, fs::Permissions::from_mode(0o755)).unwrap();

        reveal_in_finder_with(&open_ok, Path::new("-dash.md")).unwrap();
        let recorded: Vec<String> = fs::read_to_string(&log).unwrap().lines().map(str::to_string).collect();
        assert_eq!(recorded, vec!["-R", "./-dash.md"]);

        reveal_in_finder_with(&open_ok, Path::new("/tmp/-dash.md")).unwrap();
        let recorded_abs: Vec<String> = fs::read_to_string(&log).unwrap().lines().map(str::to_string).collect();
        assert_eq!(recorded_abs, vec!["-R", "/tmp/-dash.md"]);

        let open_fail = dir.join("open-fail");
        fs::write(&open_fail, "#!/bin/sh\necho 'finder denied' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&open_fail, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            reveal_in_finder_with(&open_fail, Path::new("/tmp/note.md")).unwrap_err(),
            "finder denied"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_named_with_md_extension_keeps_its_name_in_index_entries() {
        assert_eq!(title_for("notes.md", true), "notes.md");
        assert_eq!(title_for("notes.md", false), "notes");

        let names = crate::index_list::FolderNames::new(["notes.md"]);
        let inserted_folder = insert_entry_in("# Index\n", &names, "notes.md", true, None, None).unwrap();
        assert!(inserted_folder.contains("- [notes.md](notes.md/)"), "{inserted_folder}");
        let inserted_file = insert_entry_in("# Index\n", &names, "notes.md", false, None, None).unwrap();
        assert!(inserted_file.contains("- [notes](notes.md)"), "{inserted_file}");

        let generated = new_index_text(
            "Root",
            &[
                NewIndexChild {
                    name: "notes.md".into(),
                    folder: true,
                    index: None,
                    heading: None,
                },
                NewIndexChild {
                    name: "page.md".into(),
                    folder: false,
                    index: None,
                    heading: None,
                },
            ],
        );
        assert!(generated.contains("- [notes.md](notes.md/)"), "{generated}");
        assert!(generated.contains("- [page](page.md)"), "{generated}");

        assert_eq!(
            rename_in_index("- [old](old/)\n", Path::new("/lib"), "old", "notes.md", &no_twins(), None).as_deref(),
            Some("- [notes.md](notes.md/)\n")
        );
        assert_eq!(
            rename_in_index("- [notes.md](notes.md/)\n", Path::new("/lib"), "notes.md", "archive.md", &no_twins(), None)
                .as_deref(),
            Some("- [archive.md](archive.md/)\n")
        );
        assert_eq!(
            rename_in_index_for_kind("- [old](old)\n", Path::new("/lib"), "old", "notes.md", &no_twins(), true, None)
                .as_deref(),
            Some("- [notes.md](notes.md)\n")
        );
        // The new title goes to the renamed note, not to its neighbour in
        // other letter case.
        assert_eq!(
            rename_in_index("- [A](A.md)\n- [b](b.md)\n", Path::new("/lib"), "b.md", "a.md", &no_twins(), Some("New"))
                .as_deref(),
            Some("- [A](A.md)\n- [New](a.md)\n")
        );
        // Nor to an entry that had the new name all along.
        assert_eq!(
            rename_in_index("- [x](a.md)\n- [b](b.md)\n", Path::new("/lib"), "b.md", "a.md", &no_twins(), Some("New"))
                .as_deref(),
            Some("- [x](a.md)\n- [New](a.md)\n")
        );
        // Finding 4: fence inside an HTML comment must not block link rewrite or leave only the title changed.
        let comment_fence = "<!--\n~~~\n-->\n- [a](a.md)\n";
        assert_eq!(
            rename_in_index(comment_fence, Path::new("/lib"), "a.md", "b.md", &no_twins(), Some("B")).as_deref(),
            Some("<!--\n~~~\n-->\n- [B](b.md)\n")
        );
        assert_eq!(
            rewrite_links(
                comment_fence,
                "/lib/_目录.md",
                "/lib/_目录.md",
                &[("/lib/a.md".into(), "/lib/b.md".into())],
                &no_twins(),
                &[],
            )
            .text,
            "<!--\n~~~\n-->\n- [a](b.md)\n"
        );
        // Finding 3: code inside list items must not be rewritten or hide later entries.
        let list_fence = "- ~~~\n  - [code](a.md)\n  ~~~\n- [real](a.md)\n";
        assert_eq!(
            rename_in_index(list_fence, Path::new("/lib"), "a.md", "b.md", &no_twins(), Some("Real")).as_deref(),
            Some("- ~~~\n  - [code](a.md)\n  ~~~\n- [Real](b.md)\n")
        );
        let list_indented = "- [parent](p.md)\n\n      - [code](a.md)\n\n- [real](a.md)\n";
        assert_eq!(
            rename_in_index(list_indented, Path::new("/lib"), "a.md", "b.md", &no_twins(), Some("Real")).as_deref(),
            Some("- [parent](p.md)\n\n      - [code](a.md)\n\n- [Real](b.md)\n")
        );
        // Escaped `>` inside angle-bracket destination must be rewritten whole.
        let escaped_gt = "- [A](<x/a\\>b.md>)\n";
        assert_eq!(
            rewrite_links(
                escaped_gt,
                "/lib/_目录.md",
                "/lib/_目录.md",
                &[("/lib/x/a>b.md".into(), "/lib/x/new.md".into())],
                &no_twins(),
                &[],
            )
            .text,
            "- [A](<x/new.md>)\n"
        );
        // Bracketed labels and image labels keep structure intact and avoid overlapping edits.
        assert_eq!(
            rename_in_index("- [Version [1]](a.md)\n", Path::new("/lib"), "a.md", "b.md", &no_twins(), Some("Version [2]")).as_deref(),
            Some("- [Version \\[2\\]](b.md)\n")
        );
        assert_eq!(
            rename_in_index("- [![cover](c.png)](a.md)\n", Path::new("/lib"), "a.md", "b.md", &no_twins(), Some("Book")).as_deref(),
            Some("- [Book](b.md)\n")
        );
        assert_eq!(
            rename_in_index("- [![cover](a.md)](a.md)\n", Path::new("/lib"), "a.md", "b.md", &no_twins(), Some("Book")).as_deref(),
            Some("- [Book](b.md)\n")
        );
    }

    #[test]
    fn missing_entries_dedup_by_parent_identity_and_exact_last_name() {
        let dir = temp_dir("missing-parent-id").canonicalize().unwrap();
        let sub = dir.join("Sub");
        fs::create_dir(&sub).unwrap();
        let index = sub.join("_目录.md");
        let alt_missing = dir.join("sub").join("gone.md");
        let text = format!(
            "- [first](gone.md)\n- [second]({})\n- [upper](Gone.md)\n",
            alt_missing.to_string_lossy().replace('\\', "/")
        );
        // `resolve_path_on_disk_in` resolves `dir/sub` to `dir/Sub` when only
        // `Sub` exists, so `checked_targets_in` and `remove_entries_to` deduplicate
        // `gone.md` while keeping `Gone.md` distinct on both Linux and Windows.
        let targets = checked_targets_in(&mut Listings::default(), &sub, &index, &scan_index(&text));
        assert_eq!(targets.len(), 2, "{targets:?}");
        assert_eq!(
            remove_entries_to(&text, &index.to_string_lossy(), &sub.join("gone.md").to_string_lossy()).as_deref(),
            Some("- [upper](Gone.md)\n")
        );
        // On a case-sensitive disk, two distinct parent dirs (`Sub` and `sub`)
        // keep their missing `gone.md` entries separate.
        match fs::create_dir(dir.join("sub")) {
            Ok(()) => {
                let distinct = checked_targets_in(&mut Listings::default(), &sub, &index, &scan_index(&text));
                assert_eq!(distinct.len(), 3, "{distinct:?}");
                assert_eq!(
                    remove_entries_to(&text, &index.to_string_lossy(), &sub.join("gone.md").to_string_lossy()).as_deref(),
                    Some(
                        format!(
                            "- [second]({})\n- [upper](Gone.md)\n",
                            alt_missing.to_string_lossy().replace('\\', "/")
                        )
                        .as_str()
                    )
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => panic!("create sub dir failed: {e}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rare_cases_cr_front_title_same_line_nested_html_attrs_and_ambiguous_missing() {
        // Rare 1: CR-only front matter title and leading heading.
        let cr_front = "---\rtitle: A\r---\r正文";
        assert_eq!(front_title(cr_front).map(|t| t.value), Some("A".to_string()));
        let cr_head = "---\rtitle: A\r---\r# 首标题\r正文";
        assert_eq!(front_title(cr_head).map(|t| t.value), Some("A".to_string()));
        assert_eq!(leading_heading(cr_head).map(|h| h.title), Some("首标题".to_string()));

        // Point 5: same-line nested list is not an entry; rename changes address only.
        let nested = "- - [说明](a.md)\n- [主](a.md)\n";
        assert_eq!(
            rename_in_index(nested, Path::new("/lib"), "a.md", "b.md", &no_twins(), Some("新")).as_deref(),
            Some("- - [说明](b.md)\n- [新](b.md)\n")
        );
        assert_eq!(index_references(nested), vec!["a.md"]);

        // Rare 4: quoted non-link attribute text is never rewritten as an address.
        let html = "文字 <a title='示例 href=\"a.md\"' href=\"keep.md\">链接</a>";
        let rw = rewrite_links(
            html,
            "/lib/_目录.md",
            "/lib/_目录.md",
            &[("/lib/a.md".into(), "/lib/b.md".into())],
            &no_twins(),
            &[],
        );
        assert_eq!(rw.count, 0);
        assert_eq!(rw.text, html);
        assert_eq!(rename_in_index(html, Path::new("/lib"), "a.md", "b.md", &no_twins(), Some("B")), None);

        // Rare 6: ambiguous case matches are never reported as missing.
        let dir = temp_dir("ambiguous-not-missing").canonicalize().unwrap();
        let upper = dir.join("A.md");
        let lower = dir.join("a.md");
        fs::write(&upper, "# Upper\n").unwrap();
        match fs::write(&lower, "# Lower\n") {
            Ok(()) => {
                let names: Vec<String> = fs::read_dir(&dir)
                    .unwrap()
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                if names.iter().any(|n| n == "A.md") && names.iter().any(|n| n == "a.md") {
                    let index = dir.join("_目录.md");
                    let text = "- [Amb](a.MD)\n- [Gone](missing.md)\n";
                    let missing = missing_index_entries(&dir, &index, text);
                    assert_eq!(missing.len(), 1, "{missing:?}");
                    assert_eq!(missing[0].name, "missing.md");
                    let links = library::index_links(&dir, &index, text);
                    assert_eq!(links.iter().filter(|l| l.present == Some(false)).count(), 1, "{links:?}");
                    assert_eq!(links.len(), 2);
                    assert_eq!(links[0].present, None);
                    assert_eq!(links[0].target, dir.join("a.MD"));
                    fs::remove_file(&upper).unwrap();
                    assert_eq!(library::badge_presence_in(&mut Listings::default(), &links[0].target), Some(true));
                    fs::remove_file(&lower).unwrap();
                    assert_eq!(library::badge_presence_in(&mut Listings::default(), &links[0].target), Some(false));
                }
            }
            Err(e) => panic!("write lower failed: {e}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn treeops_error_messages_strip_verbatim_prefix() {
        let report = RollbackReport {
            kept_asides: vec![PathBuf::from(r"\\?\D:\lib\kept.md")],
            ..Default::default()
        };
        let undo_err = report.format_undo_error("a.md", "locked");
        assert!(undo_err.contains(r"D:\lib\kept.md"), "{undo_err}");
        assert!(!undo_err.contains(r"\\?\"), "{undo_err}");

        let stranded = format_stranded_case_temps(&[
            (PathBuf::from(r"\\?\D:\lib\.marklore-case-1"), Some("Note.md".to_string())),
            (PathBuf::from(r"\\?\D:\lib\.marklore-case-2"), None),
        ]);
        assert!(stranded.contains(r"D:\lib\.marklore-case-1 (原文件名：Note.md)"), "{stranded}");
        assert!(stranded.contains(r"D:\lib\.marklore-case-2"), "{stranded}");
        assert!(!stranded.contains(r"\\?\"), "{stranded}");

        let dir = crate::paths::canonical_temp_dir().join(format!("marklore-treeops-display-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let from = dir.join("old.md");
        let to = dir.join("OLD.md");
        fs::write(&from, "# Old\n").unwrap();
        let err = relocate_case_only_two_hop_with(
            &from,
            &to,
            None,
            |f, t, _| fs::rename(f, t),
            |_, _| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied")),
        )
        .unwrap_err();
        assert!(err.contains("原文件已保留在临时路径："), "{err}");
        assert!(err.contains(".marklore-case-"), "{err}");
        assert!(!err.contains(r"\\?\"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The folder contents, the leading heading, the title and both ways of
    /// renaming agree on where a note's front matter ends.
    #[test]
    fn names_and_contents_leave_front_matter_out_and_rules_in() {
        for (note, end, inner) in crate::properties::front_samples() {
            assert_eq!(scan_index(&note).entries.iter().any(|e| e.title == "In"), inner, "{note:?}");

            let rest = crate::properties::behind_front(&note);
            let headed = rest.trim_start().starts_with("# Body");
            assert_eq!(leading_heading(&note).map(|h| h.title), headed.then(|| "Body".to_string()), "{note:?}");
            assert_eq!(front_title(&note).map(|t| t.value), (end > 0).then(|| "Front".to_string()), "{note:?}");

            let titled = (end > 0).then(|| note.replacen("title: Front", "title: New", 1));
            assert_eq!(set_note_name(&note, None, Some("New"), false), titled, "{note:?}");

            // The new heading goes behind the front matter, or in front of a rule.
            let named = set_note_name(&note, Some("New"), None, true).unwrap();
            let front = &note[..note.len() - rest.len()];
            let kept = rest.replacen("# Body", if headed { "# New" } else { "# Body" }, 1);
            assert!(named.starts_with(front) && named.ends_with(&kept), "{note:?}: {named:?}");
            assert_eq!(leading_heading(&named).map(|h| h.title).as_deref(), Some("New"), "{named:?}");
        }
    }

    #[test]
    fn moving_parent_alone_keeps_blank_lines_between_staying_children() {
        let dir = crate::paths::canonical_temp_dir()
            .join(format!("marklore-move-blank-children-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let backups = dir.join("backups");
        let drafts = HashMap::new();
        for eol in ["\n", "\r\n"] {
            for last in ["", eol] {
                let tag = format!("{}-{}", if eol == "\n" { "lf" } else { "crlf" }, if last.is_empty() { "noeol" } else { "eol" });
                // Case 1: blank line between two staying children stays with them.
                let root = dir.join(format!("between-{tag}"));
                let before = format!("- [A](A.md){eol}  - [B](B.md){eol}{eol}  - [C](C.md){last}");
                // Two lines, so that the page itself says which line end it uses.
                let target = format!("- [E](E.md){eol}- [D](D.md){last}");
                write_tree(&root, &[("A.md", "# A"), ("B.md", "# B"), ("C.md", "# C"), ("SUMMARY.md", &before), ("Sub/SUMMARY.md", &target)]);
                let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
                let plan = plan_library_move(&root, &root.join("A.md"), &root.join("Sub"), &drafts, scope).unwrap();
                let moved = execute_library_move_with_undo(scope, &plan, false, false, &drafts, &backups, None).unwrap();
                let want_left = format!("- [B](B.md){eol}{eol}- [C](C.md){last}");
                let want_right = format!("- [E](E.md){eol}- [D](D.md){eol}- [A](A.md){last}");
                assert_eq!(fs::read(root.join("SUMMARY.md")).unwrap(), want_left.as_bytes(), "between left {tag}");
                assert_eq!(fs::read(root.join("Sub/SUMMARY.md")).unwrap(), want_right.as_bytes(), "between right {tag}");
                let (_, skipped) = test_undo(&moved.undo.unwrap(), &drafts, &backups).unwrap();
                assert!(skipped.is_empty(), "between undo {tag}");
                assert_eq!(fs::read(root.join("SUMMARY.md")).unwrap(), before.as_bytes(), "between restored left {tag}");
                assert_eq!(fs::read(root.join("Sub/SUMMARY.md")).unwrap(), target.as_bytes(), "between restored right {tag}");

                // Case 2: blank line before the first staying child leaves no stray blank on either page.
                let root2 = dir.join(format!("before-first-{tag}"));
                let before2 = format!("- [A](A.md){eol}{eol}  - [B](B.md){last}");
                write_tree(&root2, &[("A.md", "# A"), ("B.md", "# B"), ("SUMMARY.md", &before2), ("Sub/SUMMARY.md", &target)]);
                let scope2 = LinkScope { roots: std::slice::from_ref(&root2), excluded: &[] };
                let plan2 = plan_library_move(&root2, &root2.join("A.md"), &root2.join("Sub"), &drafts, scope2).unwrap();
                let moved2 = execute_library_move_with_undo(scope2, &plan2, false, false, &drafts, &backups, None).unwrap();
                let want_left2 = format!("- [B](B.md){last}");
                assert_eq!(fs::read(root2.join("SUMMARY.md")).unwrap(), want_left2.as_bytes(), "first left {tag}");
                assert_eq!(fs::read(root2.join("Sub/SUMMARY.md")).unwrap(), want_right.as_bytes(), "first right {tag}");
                let (_, skipped2) = test_undo(&moved2.undo.unwrap(), &drafts, &backups).unwrap();
                assert!(skipped2.is_empty(), "first undo {tag}");
                assert_eq!(fs::read(root2.join("SUMMARY.md")).unwrap(), before2.as_bytes(), "first restored left {tag}");
                assert_eq!(fs::read(root2.join("Sub/SUMMARY.md")).unwrap(), target.as_bytes(), "first restored right {tag}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn transfer_entry_distinguishes_case_names_on_both_pages() {
        use crate::index_list::{FolderNames, transfer_entry};
        // Destination page has `a.md` on disk and in its index; moving `A.md` must still transfer.
        let src_text = "- [upper](A.md)\n  - [child](B.md)\n";
        let dest_text = "- [lower](a.md)\n";
        let src = scan_index(src_text);
        let dest = scan_index(dest_text);
        let src_names = FolderNames::new(["A.md", "B.md"]);
        let dest_names = FolderNames::new(["a.md", "A.md"]);
        let moving = HashMap::from([(0usize, "A.md")]);
        let (left, right) = transfer_entry(&src, &dest, 0, &src_names, &moving, &dest_names, &[], |_, _| None)
            .expect("A.md must not be treated as duplicate of a.md");
        assert_eq!(left, "- [child](B.md)\n");
        assert_eq!(right, "- [lower](a.md)\n- [upper](A.md)\n");

        // Source page with ambiguous spelling `a.MD` when both `A.md` and `a.md` exist must not match `A.md`.
        let amb_names = FolderNames::new(["A.md", "a.md"]);
        assert_eq!(amb_names.entry_of(&scan_index("- [ambig](a.MD)\n").entries, "A.md"), None);
    }

    #[test]
    fn moving_with_case_distinct_names_uses_folder_names_on_both_pages() {
        let dir = crate::paths::canonical_temp_dir()
            .join(format!("marklore-move-case-pages-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("probeA.md"), "1").unwrap();
        let case_sensitive = File::create_new(dir.join("probea.md")).is_ok();
        if !case_sensitive {
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let backups = dir.join("backups");
        let drafts = HashMap::new();

        // Page reached: `Sub` has `a.md` listed; moving `A.md` transfers its entry instead of dropping it.
        let r1 = dir.join("dest");
        write_tree(&r1, &[
            ("A.md", "# Upper"),
            ("SUMMARY.md", "- [Upper](A.md)\n- [Keep](K.md)\n"),
            ("K.md", "# K"),
            ("Sub/a.md", "# Lower"),
            ("Sub/SUMMARY.md", "- [Lower](a.md)\n"),
        ]);
        let scope1 = LinkScope { roots: std::slice::from_ref(&r1), excluded: &[] };
        let plan1 = plan_library_move(&r1, &r1.join("A.md"), &r1.join("Sub"), &drafts, scope1).unwrap();
        execute_library_move_with_undo(scope1, &plan1, false, false, &drafts, &backups, None).unwrap();
        assert_eq!(fs::read_to_string(r1.join("SUMMARY.md")).unwrap(), "- [Keep](K.md)\n");
        assert_eq!(fs::read_to_string(r1.join("Sub/SUMMARY.md")).unwrap(), "- [Lower](a.md)\n- [Upper](A.md)\n");

        // Page left: `A.md` and `a.md` both exist and index writes ambiguous `a.MD`.
        let r2 = dir.join("src");
        write_tree(&r2, &[
            ("A.md", "# Upper"),
            ("a.md", "# Lower"),
            ("B.md", "# B"),
            ("SUMMARY.md", "- [Ambig](a.MD)\n  - [B](B.md)\n"),
            ("Sub/SUMMARY.md", "- [D](D.md)\n"),
        ]);
        let scope2 = LinkScope { roots: std::slice::from_ref(&r2), excluded: &[] };
        let plan2 = plan_library_move(&r2, &r2.join("A.md"), &r2.join("Sub"), &drafts, scope2).unwrap();
        assert!(plan2.children.is_empty(), "ambiguous entry must not adopt B.md as child of A.md");
        execute_library_move_with_undo(scope2, &plan2, true, false, &drafts, &backups, None).unwrap();
        assert_eq!(fs::read_to_string(r2.join("SUMMARY.md")).unwrap(), "- [Ambig](a.MD)\n  - [B](B.md)\n");
        assert_eq!(fs::read_to_string(r2.join("Sub/SUMMARY.md")).unwrap(), "- [D](D.md)\n- [A](A.md)\n");

        let _ = fs::remove_dir_all(&dir);
    }

    fn snapshot_dir(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                if path.is_dir() {
                    out.insert(rel, Vec::new());
                    stack.push(path);
                } else {
                    out.insert(rel, fs::read(&path).unwrap());
                }
            }
        }
        out
    }

    #[test]
    fn move_io_error_on_second_index_rolls_back_and_names_both_pages() {
        let dir = crate::paths::canonical_temp_dir()
            .join(format!("marklore-move-second-index-io-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        let from_text = "- [A](A.md)\n- [B](B.md)\n";
        let to_text = "- [D](D.md)\n";
        write_tree(&root, &[
            ("From/A.md", "# A\n"),
            ("From/B.md", "# B\n"),
            ("From/SUMMARY.md", from_text),
            ("To/D.md", "# D\n"),
            ("To/SUMMARY.md", to_text),
        ]);
        let lmp = dir.join("last-move.txt");
        fs::write(&lmp, "previous-undo").unwrap();
        let before_disk = snapshot_dir(&root);
        let drafts = HashMap::new();
        let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
        let plan = plan_library_move(&root, &root.join("From/A.md"), &root.join("To"), &drafts, scope).unwrap();
        let mut calls = 0usize;
        let err = execute_library_move_with_io(
            Listings::default(),
            scope,
            &plan,
            false,
            false,
            &drafts,
            &backups,
            Some(&lmp),
            |_, _| {},
            |p, before, exp, held, after| {
                calls += 1;
                if calls == 2 {
                    return Err(ReplaceCheckedError::Io("disk full".to_string()));
                }
                replace_file_atomic_checked_detailed(p, before, exp, held, after)
            },
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, BatchError::Failed(_)), "expected Failed, got: {msg}");
        assert!(msg.contains("From/SUMMARY.md"), "expected relative index name in error, got: {msg}");
        assert!(msg.contains("disk full"), "expected I/O reason in error, got: {msg}");
        assert!(!msg.contains("刚被修改") && !msg.contains("文件在写入前变化"), "unexpected drift message: {msg}");
        assert_eq!(snapshot_dir(&root), before_disk);
        assert_eq!(fs::read_to_string(&lmp).unwrap(), "previous-undo");

        // Relative labels distinguish two SUMMARY.md pages inside the same batch.
        let p_a = root.join("From/SUMMARY.md");
        let p_b = root.join("To/SUMMARY.md");
        let labels = BatchLabels::new(Some(&root), [p_a.as_path(), p_b.as_path()]);
        assert_eq!(labels.label(&p_a), "From/SUMMARY.md");
        assert_eq!(labels.label(&p_b), "To/SUMMARY.md");

        // Unreadable folder stops before first write and names the folder.
        let mut unreadable = Listings::default();
        unreadable.inject_error(
            &plan.from_dir,
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        );
        let read_err = execute_library_move_with_io(
            unreadable,
            scope,
            &plan,
            false,
            false,
            &drafts,
            &backups,
            Some(&lmp),
            |_, _| panic!("must not write when folder listing fails"),
            replace_file_atomic_checked_detailed,
        )
        .unwrap_err();
        let read_msg = read_err.to_string();
        assert!(read_msg.contains("无法读取文件夹") && read_msg.contains("From"), "got: {read_msg}");
        assert_eq!(snapshot_dir(&root), before_disk);
        assert_eq!(fs::read_to_string(&lmp).unwrap(), "previous-undo");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn moving_parent_alone_keeps_inner_blank_lines_of_own_blocks() {
        let dir = crate::paths::canonical_temp_dir()
            .join(format!("marklore-move-inner-blanks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let backups = dir.join("backups");
        let drafts = HashMap::new();
        for (tag, eol, last) in [
            ("lf-eol", "\n", "\n"),
            ("crlf-eol", "\r\n", "\r\n"),
            ("lf-noeol", "\n", ""),
        ] {
            for (kind, body) in [
                ("fence", format!("  ```{eol}  x{eol}{eol}  y{eol}  ```")),
                ("paras", format!("  p1{eol}{eol}  p2")),
                ("comment", format!("  <!--{eol}  c1{eol}{eol}  c2{eol}  -->")),
            ] {
                let root = dir.join(format!("{kind}-{tag}"));
                let before = format!("- [A](A.md){eol}  - [B](B.md){eol}{eol}{body}{eol}{eol}  - [C](C.md){last}");
                let target = format!("- [E](E.md){eol}- [D](D.md){last}");
                write_tree(&root, &[
                    ("A.md", "# A"),
                    ("B.md", "# B"),
                    ("C.md", "# C"),
                    ("SUMMARY.md", &before),
                    ("Sub/SUMMARY.md", &target),
                ]);
                let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
                let plan = plan_library_move(&root, &root.join("A.md"), &root.join("Sub"), &drafts, scope).unwrap();
                let moved = execute_library_move_with_undo(scope, &plan, false, false, &drafts, &backups, None).unwrap();
                let want_left = format!("- [B](B.md){eol}{eol}- [C](C.md){last}");
                let want_right = format!("- [E](E.md){eol}- [D](D.md){eol}- [A](A.md){eol}{eol}{body}{last}");
                assert_eq!(fs::read_to_string(root.join("SUMMARY.md")).unwrap(), want_left, "{kind}-{tag} left");
                assert_eq!(fs::read_to_string(root.join("Sub/SUMMARY.md")).unwrap(), want_right, "{kind}-{tag} right");
                let (_, skipped) = test_undo(&moved.undo.unwrap(), &drafts, &backups).unwrap();
                assert!(skipped.is_empty(), "{kind}-{tag} undo");
                assert_eq!(fs::read_to_string(root.join("SUMMARY.md")).unwrap(), before, "{kind}-{tag} restored left");
                assert_eq!(fs::read_to_string(root.join("Sub/SUMMARY.md")).unwrap(), target, "{kind}-{tag} restored right");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_and_rename_never_rewrite_ambiguous_case_entry() {
        let src_text = "- [甲](A.md)\n- [待定](a.MD)\n";
        let lib = Path::new("/lib");
        let twins = CaseTwins::read::<&Path>([]).with(lib, "a.md");
        // Rename `A.md` -> `B.md`: only `[甲](A.md)` updates; `[待定](a.MD)` stays untouched.
        assert_eq!(
            rename_in_index(src_text, lib, "A.md", "B.md", &twins, Some("乙")).as_deref(),
            Some("- [乙](B.md)\n- [待定](a.MD)\n")
        );

        let dir = crate::paths::canonical_temp_dir()
            .join(format!("marklore-move-ambig-rewrite-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("probeA.md"), "1").unwrap();
        let case_sensitive = File::create_new(dir.join("probea.md")).is_ok();
        if case_sensitive {
            let backups = dir.join("backups");
            let drafts = HashMap::new();
            for update_links in [false, true] {
                let root = dir.join(format!("ul-{update_links}"));
                write_tree(&root, &[
                    ("A.md", "# Upper"),
                    ("a.md", "# Lower"),
                    ("SUMMARY.md", "- [甲](A.md)\n- [待定](a.MD)\n"),
                    ("Sub/SUMMARY.md", "- [D](D.md)\n"),
                ]);
                let scope = LinkScope { roots: std::slice::from_ref(&root), excluded: &[] };
                let plan = plan_library_move(&root, &root.join("A.md"), &root.join("Sub"), &drafts, scope).unwrap();
                execute_library_move_with_undo(scope, &plan, false, update_links, &drafts, &backups, None).unwrap();
                assert_eq!(
                    fs::read_to_string(root.join("SUMMARY.md")).unwrap(),
                    "- [待定](a.MD)\n",
                    "update_links={update_links}"
                );
                assert_eq!(
                    fs::read_to_string(root.join("Sub/SUMMARY.md")).unwrap(),
                    "- [D](D.md)\n- [甲](A.md)\n",
                    "update_links={update_links}"
                );
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn together_io_error_reports_reason_for_complete_and_incomplete_rollback() {
        let dir = crate::paths::canonical_temp_dir()
            .join(format!("marklore-together-io-reason-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let backups = dir.join("backups");
        let first = dir.join("first.md");
        let second = dir.join("second.md");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&first, "before-1\n").unwrap();
        fs::write(&second, "before-2\n").unwrap();

        let (b1, id1, h1) = read_file_held(&first).unwrap();
        let (b2, id2, h2) = read_file_held(&second).unwrap();
        let writes = vec![
            PreparedDiskWrite {
                orig_path: first.clone(),
                now_path: first.clone(),
                expected_id: Some(id1),
                held: Some(h1),
                before_bytes: b1.clone(),
                after_bytes: b"after-1\n".to_vec(),
                counts_as_link_rewrite: false,
            },
            PreparedDiskWrite {
                orig_path: second.clone(),
                now_path: second.clone(),
                expected_id: Some(id2),
                held: Some(h2),
                before_bytes: b2,
                after_bytes: b"after-2\n".to_vec(),
                counts_as_link_rewrite: false,
            },
        ];
        let bk = backups::backup(&backups, &first, &b1).unwrap();
        let rec = FileRewriteRecord {
            path: first.clone(),
            before: backups::sha256_hex(&b1),
            after: backups::sha256_hex(b"after-1\n"),
            backup: bk.clone(),
            after_backup: None,
            inverse_edits: Vec::new(),
            after_id: None,
        };
        let drift = apply_prepared_disk_writes(
            None,
            &writes,
            vec![Ok((bk, rec)), Err("disk full".to_string())],
            false,
            2,
            |_, _| {},
        )
        .err()
        .expect("second coupled write must fail");
        assert_eq!(fs::read_to_string(&first).unwrap(), "before-1\n");
        assert_eq!(fs::read_to_string(&second).unwrap(), "before-2\n");
        assert_eq!(drift.reason.as_deref(), Some("disk full"));

        let mut incomplete = WriteDrift {
            file: drift.file.clone(),
            reason: drift.reason.clone(),
            report: RollbackReport::default(),
            rolled_back_ids: Vec::new(),
            remaining_writes: Vec::new(),
        };
        incomplete.report.failed_files.push("first.md: busy".to_string());

        let clean_err = drift_error(drift, (Vec::new(), Vec::new()), None, None, |_, _, _| {
            unreachable!("clean rollback builds no partial undo")
        });
        assert!(matches!(clean_err, BatchError::Failed(_)));
        let clean_msg = clean_err.to_string();
        assert!(clean_msg.contains("disk full"), "expected I/O reason, got: {clean_msg}");
        assert!(!clean_msg.contains("刚被修改") && !clean_msg.contains("文件在写入前变化"), "{clean_msg}");

        let inc_err = drift_error(incomplete, (Vec::new(), Vec::new()), None, None, |moves, move_ids, writes| {
            UndoBatch {
                kind: UndoKind::Move { name: "A.md".into(), to: "Sub".into() },
                moves,
                move_ids,
                writes,
                draft_undos: Vec::new(),
                links: false,
                anchors: Vec::new(),
                earlier: None,
            }
        });
        assert!(matches!(inc_err, BatchError::Incomplete { .. }));
        let inc_msg = inc_err.to_string();
        assert!(inc_msg.contains("disk full") && inc_msg.contains("回滚未完成"), "got: {inc_msg}");
        assert!(!inc_msg.contains("文件在写入前变化"), "{inc_msg}");

        let _ = fs::remove_dir_all(&dir);
    }
}
