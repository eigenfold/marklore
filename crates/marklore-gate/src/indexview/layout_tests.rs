//! The rows of an index page drawn in a window: their size, their place and what they list.
#[cfg(test)]
mod suite {
    use std::path::{Path, PathBuf};

    use gpui::{
        Context, Entity, IntoElement, ListOffset, ParentElement as _, Styled as _, TestAppContext, VisualTestContext,
        Window, div, px, size,
    };

    use crate::editor::Editor;
    use crate::editor::state_tests::test_editor;
    use crate::modes::Mode;
    use crate::settings::IndexExcerptMode;
    use crate::shell_style::sidebar;

    use super::super::{
        EntryRowData, FolderChild, FolderInfo, IndexSlot, IndexViewState, LAYOUT_READS, LoadStatus, NewEntryKind,
    };

    struct Host(Entity<Editor>);

    impl gpui::Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    /// The index page of `file` in a window 900 wide, at the base reading size.
    fn open_index<'a>(
        cx: &'a mut TestAppContext,
        file: PathBuf,
        text: String,
        view: IndexViewState,
        mode: Mode,
    ) -> (Entity<Editor>, &'a mut VisualTestContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, vcx) = cx.add_window_view(move |_, cx| {
            let ed = test_editor(file, &text, cx);
            ed.update(cx, |e, cx| {
                e.modes.mode = mode;
                e.index_view = Some(view);
                super::super::load::sync_index_view(e, cx);
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(900.0), px(400.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        (ed, vcx)
    }

    /// The index page of `folder`, which is read already.
    fn view_of(folder: &Path, children: Vec<FolderChild>) -> IndexViewState {
        let mut info = FolderInfo::new(folder.to_path_buf());
        info.status = LoadStatus::Ready;
        info.has_presented = true;
        info.unlisted_meta_loaded = true;
        info.set_children(children);
        let mut view = IndexViewState::new();
        view.folder = Some(info);
        view
    }

    /// An index of `count` pages in a folder that is read already.
    fn open_pages(
        cx: &mut TestAppContext,
        count: usize,
        mode: Mode,
    ) -> (Entity<Editor>, &mut VisualTestContext) {
        let folder = PathBuf::from("Folder");
        let view = view_of(&folder, Vec::new());
        let text: String = (0..count).map(|n| format!("- [Note{n:03}](n{n:03}.md)\n")).collect();
        open_index(cx, folder.join("_目录.md"), text, view, mode)
    }

    fn entries(ed: &Editor) -> Vec<&EntryRowData> {
        ed.index_view
            .as_ref()
            .unwrap()
            .slots
            .iter()
            .filter_map(|s| match s {
                IndexSlot::Entry(row) => Some(row.as_ref()),
                _ => None,
            })
            .collect()
    }

    fn entry<'a>(ed: &'a Editor, title: &str) -> &'a EntryRowData {
        entries(ed).into_iter().find(|row| row.title == title).unwrap_or_else(|| panic!("no row {title}"))
    }

    #[test]
    fn an_open_index_remeasures_for_navigation_size_and_keeps_the_place() {
        let mut settings = crate::settings::current();
        settings.ui_size = 10;
        crate::settings::set(settings.clone());
        let mut cx = TestAppContext::single();
        // More rows than the list measures while idle: the far ones keep their estimates.
        let (ed, vcx) = open_pages(&mut cx, 300, Mode::Read);
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(ListOffset { item_ix: 100, offset_in_item: px(20.0) });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let state = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let far = e.list.item_span(290).expect("an estimate for every row").1;
                let ix = e.index_view.as_ref().unwrap();
                (ix.list_layout.unwrap(), ix.list_gen, e.list.logical_scroll_top(), f32::from(far))
            })
        };
        let (small, _, _, far) = state(vcx);
        assert_eq!((small.nav_size, far), (10.0, crate::shell_style::ui_scale_for(10).row_h));

        vcx.simulate_resize(size(px(1920.0), px(400.0)));
        vcx.run_until_parked();
        let (wide, generation, top, far) = state(vcx);
        assert_eq!(wide.note_px, small.note_px);
        assert_eq!((wide.nav_size, far), (small.nav_size, crate::shell_style::ui_scale_for(10).row_h));
        assert_eq!(top.item_ix, 100);
        assert!((f32::from(top.offset_in_item) - 20.0).abs() < 0.5);

        // A new ui_size remeasures rows and preserves the scrolled share of the top row.
        settings.ui_size = 14;
        crate::settings::set(settings);
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let (large, next_generation, top, far) = state(vcx);
        let rh10 = crate::shell_style::ui_scale_for(10).row_h;
        let rh14 = crate::shell_style::ui_scale_for(14).row_h;
        assert_ne!(generation, next_generation);
        assert_eq!((large.nav_size, far), (14.0, rh14));
        assert_eq!(top.item_ix, 100);
        let expected_off = 20.0 * rh14 / rh10;
        assert!((f32::from(top.offset_in_item) - expected_off).abs() < 0.5, "{:?}", top.offset_in_item);
    }

    /// The rows that replace the placeholder of a folder being read are a new
    /// list, and a held thumb is let go; a refresh of the same list keeps it.
    #[test]
    fn a_held_thumb_is_let_go_when_the_rows_replace_the_placeholder() {
        let folder = PathBuf::from("Folder");
        let mut view = view_of(&folder, Vec::new());
        let info = view.folder.as_mut().unwrap();
        info.status = LoadStatus::Loading;
        info.has_presented = false;
        let text: String = (0..30).map(|n| format!("- [Note{n:03}](n{n:03}.md)\n")).collect();
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_index(&mut cx, folder.join("_目录.md"), text, view, Mode::Read);
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                let loading = |e: &Editor| {
                    e.index_view.as_ref().unwrap().slots.iter().any(|s| matches!(s, IndexSlot::Loading))
                };
                assert!(loading(e));
                e.scrollbar.hold_for_test(&e.list, &e.smooth_scroll);
                let ix = e.index_view.as_mut().unwrap();
                let info = ix.folder.as_mut().unwrap();
                info.status = LoadStatus::Ready;
                info.has_presented = true;
                ix.mark_dirty();
                super::super::load::sync_index_view(e, cx);
                assert!(!loading(e));
                assert!(!e.scrollbar.is_held(), "the rows it was held among are gone");

                e.scrollbar.hold_for_test(&e.list, &e.smooth_scroll);
                let rows = e.list.item_count();
                let ix = e.index_view.as_mut().unwrap();
                ix.folder.as_mut().unwrap().set_children(vec![FolderChild {
                    name: "new.md".into(),
                    path: folder.join("new.md"),
                    directory: false,
                    title: None,
                    heading: None,
                    excerpt: None,
                    page_count: None,
                }]);
                ix.mark_dirty();
                super::super::load::sync_index_view(e, cx);
                assert!(e.list.item_count() > rows, "the page left out is listed");
                assert!(e.scrollbar.is_held(), "the same list goes on");
            });
        });
    }

    #[test]
    fn a_row_whose_excerpt_takes_fewer_lines_in_a_wider_window_stays_at_the_top() {
        let mut settings = crate::settings::current();
        settings.index_excerpt = IndexExcerptMode::Below;
        crate::settings::set(settings);
        let folder = PathBuf::from("Folder");
        let names: Vec<String> = (0..40).map(|n| format!("n{n:03}.md")).collect();
        let children = names
            .iter()
            .map(|name| FolderChild {
                name: name.clone(),
                path: folder.join(name),
                directory: false,
                title: None,
                heading: None,
                excerpt: None,
                page_count: None,
            })
            .collect();
        // One line in the wide window, two in the narrow one.
        let text: String = names.iter().map(|name| format!("- [{name}]({name}) {}\n", "word ".repeat(16))).collect();
        let view = view_of(&folder, children);
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_index(&mut cx, folder.join("_目录.md"), text, view, Mode::Read);
        let state = |vcx: &mut VisualTestContext| {
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let list = &ed.read(cx).list;
                (list.logical_scroll_top(), f32::from(list.item_span(10).expect("a height for every row").1))
            })
        };
        let scroll = |vcx: &mut VisualTestContext, offset: f32| {
            vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    e.list.scroll_to(ListOffset { item_ix: 10, offset_in_item: px(offset) });
                    cx.notify();
                });
            });
        };
        vcx.simulate_resize(size(px(420.0), px(400.0)));
        vcx.run_until_parked();
        scroll(vcx, 0.0);
        let (_, narrow) = state(vcx);
        // Almost past the row.
        let read = narrow - 4.0;
        scroll(vcx, read);

        vcx.simulate_resize(size(px(1920.0), px(400.0)));
        let (top, wide) = state(vcx);
        assert!(wide < read, "{narrow} to {wide}");
        assert_eq!(top.item_ix, 10);
        let offset = f32::from(top.offset_in_item);
        assert!(offset < wide && (offset - wide * read / narrow).abs() < 0.5, "{offset} of {wide}");
    }

    #[test]
    fn a_name_being_typed_follows_the_size_of_the_rows() {
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_pages(&mut cx, 3, Mode::Edit);
        let resize = |vcx: &mut VisualTestContext, width: f32, nav: u16| {
            let mut settings = crate::settings::current();
            settings.ui_size = nav;
            crate::settings::set(settings);
            vcx.simulate_resize(size(px(width), px(400.0)));
            vcx.run_until_parked();
            assert_eq!(vcx.update(|_, cx| ed.read(cx).index_layout().nav_size), nav as f32);
        };

        let typed = vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let id = entry(e, "Note001").ix_id.clone();
                e.index_view.as_mut().unwrap().focused_ix_id = Some(id);
                super::super::actions::start_focused_title_edit(e, window, cx);
                let input = e.index_view.as_ref().unwrap().title_edit.as_ref().expect("a title being typed").input.clone();
                input.update(cx, |inp, cx| {
                    inp.select_range(1..3, cx);
                    inp.turn_selection();
                });
                input.entity_id()
            })
        });
        vcx.run_until_parked();
        resize(vcx, 1920.0, 14);
        let named = vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let input = &e.index_view.as_ref().unwrap().title_edit.as_ref().expect("still being typed").input;
                assert_eq!(input.entity_id(), typed);
                let input = input.read(cx);
                assert_eq!(input.name_style(), (Some(14.0), false));
                assert_eq!((input.text.as_str(), input.selected_text()), ("Note001", "ot"));
                assert!(input.caret_at_start());
                super::super::actions::cancel_index_title_edit(e, true, window, cx);
                super::super::create::start_index_new_entry(e, NewEntryKind::Folder, 0, None, window, cx);
                let input = e.index_view.as_ref().unwrap().new_page.as_ref().expect("a folder being named").input.clone();
                input.update(cx, |inp, cx| {
                    inp.set_text("Draft", cx);
                    inp.select_range(1..4, cx);
                });
                input.entity_id()
            })
        });
        vcx.run_until_parked();
        resize(vcx, 900.0, 10);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let input = &e.index_view.as_ref().unwrap().new_page.as_ref().expect("still being named").input;
            assert_eq!(input.entity_id(), named);
            let input = input.read(cx);
            assert_eq!(input.name_style(), (Some(10.0), true));
            assert_eq!((input.text.as_str(), input.selected_text()), ("Draft", "raf"));
            assert!(!input.caret_at_start());
        });
    }

    #[test]
    fn a_new_page_name_waits_for_another_window_and_a_click_elsewhere_drops_it() {
        let folder = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-index-name-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let mut cx = TestAppContext::single();
        let view = view_of(&folder, Vec::new());
        let (ed, vcx) = open_index(&mut cx, folder.join("_目录.md"), "- [A](a.md)\n".into(), view, Mode::Edit);
        let settle = |vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
        };
        let start = |vcx: &mut VisualTestContext, name: &str| {
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    super::super::create::start_index_new_entry(e, NewEntryKind::Page, 0, None, w, cx);
                    let input = e.index_view.as_ref().unwrap().new_page.as_ref().expect("a page being named").input.clone();
                    input.update(cx, |field, cx| field.set_text(name, cx));
                });
            });
            settle(vcx);
        };
        let click_in_note = |vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| {
                let note = ed.read(cx).focus.clone();
                w.focus(&note, cx);
            });
            settle(vcx);
        };
        let named = |vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| {
                let page = ed.read(cx).index_view.as_ref().unwrap().new_page.as_ref();
                page.map(|p| (p.input.read(cx).text.to_string(), p.input.read(cx).is_focused(w)))
            })
        };
        vcx.update(|w, _| w.activate_window());
        vcx.run_until_parked();
        assert!(vcx.update(|w, _| w.is_window_active()));

        start(vcx, "Next");
        vcx.deactivate_window();
        settle(vcx);
        assert_eq!(named(vcx), Some(("Next".to_string(), true)));
        vcx.update(|w, _| w.activate_window());
        vcx.run_until_parked();
        vcx.update(|w, cx| w.simulate_next_frame(cx));
        settle(vcx);
        assert_eq!(named(vcx), Some(("Next".to_string(), true)));
        assert!(!folder.join("Next.md").exists());

        click_in_note(vcx);
        assert_eq!(named(vcx), None);

        // The click that comes back from the other window counts as well.
        start(vcx, "Later");
        vcx.deactivate_window();
        settle(vcx);
        click_in_note(vcx);
        assert_eq!(named(vcx), Some(("Later".to_string(), false)));
        vcx.update(|w, _| w.activate_window());
        vcx.run_until_parked();
        vcx.update(|w, cx| w.simulate_next_frame(cx));
        settle(vcx);
        assert_eq!(named(vcx), None);
        assert!(vcx.update(|_, cx| ed.read(cx).note_text() == "- [A](a.md)\n"));
        let made: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|item| item.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != "_目录.md")
            .collect();
        assert!(made.is_empty(), "{made:?}");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_settings_are_read_once_for_a_drawing_and_not_for_its_rows() {
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_pages(&mut cx, 30, Mode::Read);
        vcx.simulate_resize(size(px(900.0), px(800.0)));
        vcx.run_until_parked();
        let (reads, drawn) = vcx.update(|window, cx| {
            window.refresh();
            LAYOUT_READS.with(|n| n.set(0));
            window.draw(cx).clear(cx);
            (LAYOUT_READS.with(|n| n.get()), ed.read(cx).list.laid_out_item_range().len())
        });
        assert!(drawn > 15, "{drawn} rows");
        assert_eq!(reads, 1, "for {drawn} rows");
    }

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A library with these files.
    fn library(name: &str, files: &[(&str, &str)]) -> TempDir {
        let dir = TempDir(std::env::temp_dir().join(format!("marklore-ix-{name}-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        for (path, text) in files {
            let path = dir.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    /// The library's own index page.
    fn open_library<'a>(cx: &'a mut TestAppContext, dir: &TempDir) -> (Entity<Editor>, &'a mut VisualTestContext) {
        let file = dir.0.join("_目录.md");
        let text = std::fs::read_to_string(&file).unwrap();
        open_index(cx, file, text, IndexViewState::new(), Mode::Read)
    }

    fn fold(ed: &Entity<Editor>, vcx: &mut VisualTestContext, title: &str, closed: bool) {
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                let row = entry(e, title);
                let (key, by_default, path) = (row.fold_key.clone(), row.default_closed, row.child_path.clone());
                super::super::actions::set_index_fold(e, &key, by_default, closed, path, cx);
            });
        });
        vcx.run_until_parked();
    }

    /// The title and the level of each row.
    fn rows(ed: &Entity<Editor>, vcx: &mut VisualTestContext) -> Vec<(String, usize)> {
        vcx.update(|_, cx| entries(ed.read(cx)).iter().map(|r| (r.title.clone(), r.level)).collect())
    }

    fn named(rows: &[(&str, usize)]) -> Vec<(String, usize)> {
        rows.iter().map(|&(title, level)| (title.to_string(), level)).collect()
    }

    /// The number the closed row `title` shows.
    fn count(ed: &Entity<Editor>, vcx: &mut VisualTestContext, title: &str) -> usize {
        vcx.update(|_, cx| {
            let row = entry(ed.read(cx), title);
            assert!(row.expandable && row.closed, "{title}");
            row.total_count
        })
    }

    #[test]
    fn a_page_listed_by_a_folder_and_its_subfolder_is_shown_and_counted_once() {
        let dir = library(
            "twice",
            &[
                ("_目录.md", "- [Topic](Topic/_目录.md)\n  - [Inline](Topic/Inline.md)\n"),
                (
                    "Topic/_目录.md",
                    "# Topic\n\n- [Inline](Inline.md)\n  - [Under](Under.md)\n- [Own](Own.md)\n",
                ),
                ("Topic/Inline.md", "# Inline\n"),
                ("Topic/Under.md", "# Under\n"),
                ("Topic/Own.md", "# Own\n"),
            ],
        );
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_library(&mut cx, &dir);
        // The folder's own three pages may include the one nested here.
        assert_eq!(count(&ed, vcx, "Topic"), 0);

        fold(&ed, vcx, "Topic", false);
        assert_eq!(rows(&ed, vcx), named(&[("Topic", 1), ("Inline", 2), ("Under", 2), ("Own", 2)]));

        fold(&ed, vcx, "Topic", true);
        assert_eq!(count(&ed, vcx, "Topic"), 3);
    }

    #[test]
    fn a_deeper_folder_listed_in_place_of_its_parents_entry_opens() {
        let dir = library(
            "deeper",
            &[
                ("_目录.md", "- [A](A/_目录.md)\n  - [B](A/B/_目录.md)\n"),
                ("A/_目录.md", "- [B](B/_目录.md)\n- [Own](Own.md)\n"),
                ("A/Own.md", "# Own\n"),
                ("A/B/_目录.md", "- [Xx](Xx.md)\n- [Yy](Yy.md)\n"),
                ("A/B/Xx.md", "# Xx\n"),
                ("A/B/Yy.md", "# Yy\n"),
            ],
        );
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_library(&mut cx, &dir);
        fold(&ed, vcx, "A", false);
        assert_eq!(rows(&ed, vcx), named(&[("A", 1), ("B", 2), ("Own", 2)]));
        // Not read yet: the number comes with the check of the link.
        assert_eq!(count(&ed, vcx, "B"), 2);

        fold(&ed, vcx, "B", false);
        assert_eq!(rows(&ed, vcx), named(&[("A", 1), ("B", 2), ("Xx", 3), ("Yy", 3), ("Own", 2)]));
        fold(&ed, vcx, "B", true);
        assert_eq!(count(&ed, vcx, "B"), 2);
    }

    #[test]
    fn a_page_moved_up_beside_a_deeper_folder_is_not_listed_in_it_again() {
        let dir = library(
            "moved-up",
            &[
                ("_目录.md", "- [A](A/_目录.md)\n  - [B](A/B/_目录.md)\n"),
                ("A/_目录.md", "- [B](B/_目录.md)\n  - [Yy](B/Yy.md)\n"),
                ("A/B/_目录.md", "- [Xx](Xx.md)\n- [Yy](Yy.md)\n"),
                ("A/B/Xx.md", "# Xx\n"),
                ("A/B/Yy.md", "# Yy\n"),
            ],
        );
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_library(&mut cx, &dir);
        fold(&ed, vcx, "A", false);
        assert_eq!(rows(&ed, vcx), named(&[("A", 1), ("B", 2), ("Yy", 2)]));
        // One of the two pages counted in B stands beside it.
        assert_eq!(count(&ed, vcx, "B"), 0);

        fold(&ed, vcx, "B", false);
        assert_eq!(rows(&ed, vcx), named(&[("A", 1), ("B", 2), ("Xx", 3), ("Yy", 2)]));
        fold(&ed, vcx, "B", true);
        assert_eq!(count(&ed, vcx, "B"), 1);
    }

    #[test]
    fn a_page_listed_levels_above_a_folder_is_left_out_and_not_counted() {
        let dir = library(
            "above",
            &[
                ("_目录.md", "- [A](A/_目录.md)\n  - [Xx](A/B/Xx.md)\n"),
                ("A/_目录.md", "- [B](B/_目录.md)\n"),
                ("A/B/_目录.md", "- [Xx](Xx.md)\n- [Yy](Yy.md)\n"),
                ("A/B/Xx.md", "# Xx\n"),
                ("A/B/Yy.md", "# Yy\n"),
            ],
        );
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_library(&mut cx, &dir);
        fold(&ed, vcx, "A", false);
        assert_eq!(rows(&ed, vcx), named(&[("A", 1), ("Xx", 2), ("B", 2)]));
        // One of the two pages counted in B may be the one listed under A.
        assert_eq!(count(&ed, vcx, "B"), 0);

        fold(&ed, vcx, "B", false);
        assert_eq!(rows(&ed, vcx), named(&[("A", 1), ("Xx", 2), ("B", 2), ("Yy", 3)]));
        fold(&ed, vcx, "B", true);
        assert_eq!(count(&ed, vcx, "B"), 1);
    }

    #[test]
    fn closed_folder_count_updates_after_its_index_changes_outside() {
        let dir = library(
            "stale-count",
            &[
                ("_目录.md", "- [Sub](Sub/_目录.md)\n"),
                ("Sub/_目录.md", "- [A](A.md)\n- [B](B.md)\n"),
                ("Sub/A.md", "# A\n"),
                ("Sub/B.md", "# B\n"),
            ],
        );
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_library(&mut cx, &dir);
        fold(&ed, vcx, "Sub", false);
        assert_eq!(rows(&ed, vcx), named(&[("Sub", 1), ("A", 2), ("B", 2)]));
        fold(&ed, vcx, "Sub", true);
        assert_eq!(count(&ed, vcx, "Sub"), 2);

        let sub = dir.0.join("Sub");
        let sub_idx = sub.join("_目录.md");
        std::fs::write(sub.join("C.md"), "# C\n").unwrap();
        std::fs::write(&sub_idx, "- [A](A.md)\n- [B](B.md)\n- [C](C.md)\n").unwrap();
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.invalidate_index_from_changes(
                    &[
                        crate::backlinks::LibraryChange::Folders(vec![sub]),
                        crate::backlinks::LibraryChange::Notes(vec![sub_idx]),
                    ],
                    cx,
                );
                super::super::load::sync_index_view(e, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(count(&ed, vcx, "Sub"), 3);
    }

    #[test]
    fn a_page_listed_beside_its_folder_is_left_out_of_the_folder_and_count() {
        for (name, root_index, expected_open, expected_order) in [
            (
                "sib-folder-first",
                "- [Topic](Topic/_目录.md)\n- [Solo](Topic/Solo.md)\n",
                vec![("Topic", 1), ("Own", 2), ("Solo", 1)],
                true,
            ),
            (
                "sib-page-first",
                "- [Solo](Topic/Solo.md)\n- [Topic](Topic/_目录.md)\n",
                vec![("Solo", 1), ("Topic", 1), ("Own", 2)],
                false,
            ),
        ] {
            let dir = library(
                name,
                &[
                    ("_目录.md", root_index),
                    ("Topic/_目录.md", "- [Solo](Solo.md)\n- [Own](Own.md)\n"),
                    ("Topic/Solo.md", "# Solo\n"),
                    ("Topic/Own.md", "# Own\n"),
                ],
            );
            let mut cx = TestAppContext::single();
            let (ed, vcx) = open_library(&mut cx, &dir);
            assert_eq!(count(&ed, vcx, "Topic"), 0, "{name} order={expected_order}");
            fold(&ed, vcx, "Topic", false);
            assert_eq!(rows(&ed, vcx), named(&expected_open), "{name}");
            fold(&ed, vcx, "Topic", true);
            assert_eq!(count(&ed, vcx, "Topic"), 1, "{name}");
        }

        // Also inside a subfolder index `A/_目录.md`.
        let dir = library(
            "sib-nested",
            &[
                ("_目录.md", "- [A](A/_目录.md)\n"),
                ("A/_目录.md", "- [B](B/_目录.md)\n- [Xx](B/Xx.md)\n"),
                ("A/B/_目录.md", "- [Xx](Xx.md)\n- [Yy](Yy.md)\n"),
                ("A/B/Xx.md", "# Xx\n"),
                ("A/B/Yy.md", "# Yy\n"),
            ],
        );
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_library(&mut cx, &dir);
        fold(&ed, vcx, "A", false);
        assert_eq!(count(&ed, vcx, "B"), 0);
        fold(&ed, vcx, "B", false);
        assert_eq!(rows(&ed, vcx), named(&[("A", 1), ("B", 2), ("Yy", 3), ("Xx", 2)]));
        fold(&ed, vcx, "B", true);
        assert_eq!(count(&ed, vcx, "B"), 1);
    }

    #[test]
    fn unlisted_item_title_aligns_with_listed_row_title() {
        let dir = library(
            "unlisted-border",
            &[
                ("_目录.md", "- [A](a.md)\n"),
                ("a.md", "# A\n"),
                ("extra.md", "# Extra\n"),
            ],
        );
        let file = dir.0.join("_目录.md");
        let text = std::fs::read_to_string(&file).unwrap();
        let mut view = IndexViewState::new();
        view.tray_open = true;
        let mut cx = TestAppContext::single();
        let (_ed, vcx) = open_index(&mut cx, file, text, view, Mode::Read);
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let listed = vcx
            .debug_bounds("ix-title:own:0")
            .expect("listed title painted");
        let unlisted = vcx
            .debug_bounds("ix-unlisted-link:extra.md")
            .expect("unlisted title painted");
        assert!(
            (f32::from(listed.origin.x) - f32::from(unlisted.origin.x)).abs() < 0.1,
            "listed x={} != unlisted x={}",
            f32::from(listed.origin.x),
            f32::from(unlisted.origin.x)
        );
    }
}
