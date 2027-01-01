//! The rows of an index page drawn in a window: their size, their place and what they list.
#[cfg(test)]
mod suite {
    use std::path::{Path, PathBuf};

    use gpui::{
        App, Context, Entity, Focusable as _, IntoElement, ListOffset, Modifiers, MouseButton, ParentElement as _, Pixels,
        Point, ScrollDelta, ScrollEvent, Styled as _, TestAppContext, VisualTestContext, Window, div, point, px, size,
    };

    use crate::editor::Editor;
    use crate::editor::state_tests::test_editor;
    use crate::modes::Mode;
    use crate::settings::IndexExcerptMode;
    use crate::shell::{AfterClose, Choice, Shell};

    use super::super::{
        ClickedRowTarget, EntryRowData, FolderChild, FolderInfo, IndexSlot, IndexViewState, LAYOUT_READS, LoadStatus,
        NewEntryKind, TitleHandIn,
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
                assert!(!e.list.is_item_measured(290));
                assert_eq!(e.list.idle_unmeasured(), 0);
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

    /// Neither a held thumb nor a glide pulls the page back from the row the keys went to.
    #[test]
    fn a_row_reached_by_a_key_ends_the_scroll_under_way() {
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_pages(&mut cx, 300, Mode::Read);
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(ListOffset { item_ix: 150, offset_in_item: px(0.0) });
                e.scrollbar.hold_for_test(&e.list, &e.smooth_scroll);
                let glide = e.smooth_scroll.generation();
                super::super::slots::handle_index_home_end(e, false, cx);
                assert!(!e.scrollbar.is_held());
                assert_ne!(e.smooth_scroll.generation(), glide);
            });
        });
        vcx.run_until_parked();
        let top = ed.read_with(vcx, |e, _| e.list.logical_scroll_top());
        assert!(top.item_ix < 5, "{top:?}");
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

    /// A title typed on is another text of the note, also before the note takes it.
    #[test]
    fn a_title_typed_on_changes_the_text_key() {
        use gpui::EntityInputHandler as _;
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_pages(&mut cx, 3, Mode::Edit);
        let input = vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let id = entry(e, "Note001").ix_id.clone();
                e.index_view.as_mut().unwrap().focused_ix_id = Some(id);
                super::super::actions::start_focused_title_edit(e, window, cx);
                e.title_edit().expect("a title being typed").input().clone()
            })
        });
        let mut keys = vec![vcx.update(|_, cx| ed.read(cx).text_key(cx))];
        for text in ["A", "b"] {
            vcx.update(|window, cx| input.update(cx, |inp, cx| inp.replace_text_in_range(None, text, window, cx)));
            vcx.run_until_parked();
            keys.push(vcx.update(|_, cx| ed.read(cx).text_key(cx)));
        }
        assert!(keys[0] != keys[1] && keys[1] != keys[2]);
        vcx.update(|_, cx| assert!(ed.read(cx).text_key(cx) == keys[2], "nothing typed since"));
    }

    /// Types `text` over the title of the first row named `title`: a click on the row, F2, the keys.
    fn type_title_text(vcx: &mut VisualTestContext, ed: &Entity<Editor>, title: &str, text: &str) {
        vcx.run_until_parked();
        let row = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let bounds = e.index_view.as_ref().unwrap().shot_bounds.borrow();
            *bounds.rows.get(&entry(e, title).ix_id).expect("the row is painted")
        });
        vcx.simulate_click(row.center(), Modifiers::default());
        vcx.simulate_keystrokes("f2");
        assert!(vcx.update(|_, cx| ed.read(cx).title_edit().is_some()), "F2 opens the title of `{title}`");
        vcx.simulate_input(text);
        vcx.run_until_parked();
    }

    /// `type_title_text` within one update, for what must happen while something else still waits.
    fn type_title_text_in_update(
        ed: &Entity<Editor>,
        title: &str,
        text: &str,
        w: &mut Window,
        cx: &mut App,
    ) {
        use gpui::EntityInputHandler as _;
        let input = ed.update(cx, |e, cx| {
            let id = entry(e, title).ix_id.clone();
            e.index_view.as_mut().unwrap().focused_ix_id = Some(id);
            super::super::actions::start_focused_title_edit(e, w, cx);
            e.title_edit().expect("a title being typed").input().clone()
        });
        input.update(cx, |inp, cx| inp.replace_text_in_range(None, text, w, cx));
    }

    /// Types `Typed` over the title of the first row named `title` before anything else goes on.
    fn type_title(vcx: &mut VisualTestContext, ed: &Entity<Editor>, title: &str) {
        vcx.update(|w, cx| type_title_text_in_update(ed, title, "Typed", w, cx));
        vcx.run_until_parked();
    }

    /// Clicks into the split source pane and presses `keys` there.
    fn press_in_source(vcx: &mut VisualTestContext, ed: &Entity<Editor>, keys: &str) {
        use gpui::EntityInputHandler as _;
        vcx.run_until_parked();
        let caret = vcx.update(|w, cx| {
            let src = ed.read(cx).modes.source.clone().expect("split source pane");
            src.update(cx, |s, cx| s.bounds_for_range(0..0, Default::default(), w, cx))
        }).expect("the line of the caret is painted");
        vcx.simulate_click(caret.center(), Modifiers::default());
        vcx.update(|w, cx| {
            let focus = ed.read(cx).modes.source_focus.clone().expect("source focus");
            assert!(focus.is_focused(w));
        });
        vcx.simulate_keystrokes(keys);
        vcx.run_until_parked();
    }

    /// Opens a real `Shell` on a temporary folder holding `files` (including `_目录.md`).
    fn open_index_shell<'a>(
        cx: &'a mut TestAppContext,
        name: &str,
        files: &[(&str, &str)],
        with_root: bool,
    ) -> (PathBuf, Entity<Shell>, Entity<Editor>, &'a mut VisualTestContext) {
        let folder = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-ix-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        for (rel, body) in files {
            let p = folder.join(rel);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&p, body).unwrap();
        }
        let root = marklore_core::paths::strip_verbatim_path(&folder.canonicalize().unwrap()).into_owned();
        let file = root.join("_目录.md");
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::find::bind_keys(cx);
            super::super::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let (page, settings) = (file, root.join("settings.cfg"));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            Shell::new(Some(page), Default::default(), style, "test-index-title", 18, settings, window, cx)
        });
        if with_root {
            let r = root.clone();
            vcx.update(|_, cx| {
                shell.update(cx, |s, cx| {
                    let mut lib_roots = crate::settings::LibraryRoots::default();
                    lib_roots.add(r);
                    let mut tree = crate::tree::Tree::new(lib_roots, cx);
                    tree.refresh_all(cx);
                    s.tree = Some(tree);
                    s.sync_library_services(cx);
                });
            });
            vcx.run_until_parked();
        }
        vcx.simulate_resize(size(px(1280.0), px(900.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("the index page is open"));
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                if with_root {
                    e.set_library_root(Some(root.clone()), cx);
                }
                e.set_mode(Mode::Edit, window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        vcx.run_until_parked();
        (root, shell, ed, vcx)
    }

    /// Writes `text` to `file`, refreshes from disk, and clicks "加载磁盘版本" in the conflict dialog.
    fn reload_via_conflict_bar(
        vcx: &mut VisualTestContext,
        shell: &Entity<Shell>,
        ed: &Entity<Editor>,
        file: &Path,
        text: &str,
    ) {
        std::fs::write(file, text).unwrap();
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.refresh_active_disk(window, cx)));
        vcx.run_until_parked();
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.conflict_load(window, cx)));
        vcx.run_until_parked();
        let on_press = vcx.update(|_, cx| {
            let dlg = ed.read(cx).modal_dialog.as_ref().expect("conflict-load dialog");
            dlg.buttons
                .iter()
                .find(|b| b.id.as_ref() == "conflict-load")
                .expect("conflict-load button")
                .on_press
                .clone()
        });
        vcx.update(|window, cx| on_press(window, cx));
        vcx.run_until_parked();
    }

    /// Types into the title of `Note001` in the page of `open_pages` and replaces the
    /// page's text, as an edit from elsewhere does. `then` runs before the page reads
    /// the new text.
    fn type_title_then_replace(
        vcx: &mut VisualTestContext,
        ed: &Entity<Editor>,
        text: &str,
        then: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>),
    ) {
        type_title(vcx, ed, "Note001");
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                super::super::actions::apply_index_text_direct(e, text.to_string(), None, cx);
                let pending = super::super::actions::pending_index_title_note_text(e);
                let typed = ["[Note001]", "[Other]"]
                    .into_iter()
                    .find(|label| text.contains(&format!("- {label}(n001.md)")))
                    .map(|label| text.replace(label, "[Typed]"));
                assert_eq!(pending, typed);
                then(e, window, cx);
            })
        });
    }

    fn take_title(e: &mut Editor, quiet: bool, window: &mut Window, cx: &mut Context<Editor>) -> TitleHandIn {
        let window = if quiet { None } else { Some(window) };
        super::super::actions::hand_in_index_title(e, !quiet, window, cx)
    }

    /// The words in the open field and whether their entry is in the list.
    fn typed_title(e: &Editor) -> Option<(String, bool)> {
        let te = e.title_edit()?;
        Some((te.text(), te.listed()))
    }

    /// Whether the open field was drawn in the list, not above it.
    fn field_among_rows(e: &Editor, cx: &App) -> bool {
        let te = e.title_edit().unwrap();
        let field = te.input().read(cx).bounds_for_script().expect("the field is drawn");
        e.list.viewport_bounds().contains(&field.center())
    }

    /// Another entry came above it, or its own line has another label meanwhile.
    #[test]
    fn a_typed_title_goes_to_its_own_entry() {
        for (label, text) in [
            ("Note001", "- [New](new.md)\n- [Note000](n000.md)\n- [Note001](n001.md)\n- [Note002](n002.md)\n"),
            ("Other", "- [Note000](n000.md)\n- [Other](n001.md)\n- [Note002](n002.md)\n"),
        ] {
            let take = |e: &mut Editor, quiet: bool, window: &mut Window, cx: &mut Context<Editor>| {
                take_title(e, quiet, window, cx);
                assert_eq!(e.note_text(), text.replace(&format!("[{label}]"), "[Typed]"), "{label} {quiet}");
                assert!(e.title_edit().is_none());
            };
            for quiet in [false, true] {
                for read_first in [false, true] {
                    let mut cx = TestAppContext::single();
                    let (ed, vcx) = open_pages(&mut cx, 3, Mode::Edit);
                    if !read_first {
                        type_title_then_replace(vcx, &ed, text, |e, window, cx| take(e, quiet, window, cx));
                        continue;
                    }
                    type_title_then_replace(vcx, &ed, text, |_, _, _| {});
                    vcx.run_until_parked();
                    vcx.update(|window, cx| {
                        ed.update(cx, |e, cx| {
                            // The row has the title that is written, not the one being typed.
                            let row = entry(e, label).ix_id.clone();
                            let te = e.title_edit().expect("still being typed");
                            assert!(te.is_in_row(&row));
                            assert_eq!(te.text(), "Typed");
                            take(e, quiet, window, cx);
                        })
                    });
                }
            }
        }
    }

    /// The entry is gone meanwhile: nothing is written, the words stay in the open field and
    /// go to the entry when it comes back.
    #[test]
    fn a_typed_title_waits_until_its_entry_is_back() {
        let text = "- [Note000](n000.md)\n- [Note002](n002.md)\n";
        for quiet in [false, true] {
            let mut cx = TestAppContext::single();
            let (ed, vcx) = open_pages(&mut cx, 3, Mode::Edit);
            let before = vcx.update(|_, cx| ed.read(cx).written_text());
            type_title_then_replace(vcx, &ed, text, |e, window, cx| {
                assert_eq!(take_title(e, quiet, window, cx), TitleHandIn::Held);
                assert_eq!(e.note_text(), text);
                assert!(e.img_insert.toast.is_some());
                let te = e.title_edit().expect("the words stay");
                assert_eq!(te.input().read(cx).text, "Typed");
            });
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                ed.update(cx, |e, cx| {
                    assert_eq!(typed_title(e), Some(("Typed".to_string(), false)));
                    assert!(!field_among_rows(e, cx), "the field stands above the list");
                    assert_eq!(take_title(e, quiet, window, cx), TitleHandIn::Held);
                    assert_eq!(e.note_text(), text);
                    super::super::actions::apply_index_text_direct(e, before.clone(), None, cx);
                })
            });
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                ed.update(cx, |e, cx| {
                    assert_eq!(typed_title(e), Some(("Typed".to_string(), true)));
                    assert!(field_among_rows(e, cx));
                    assert_eq!(take_title(e, quiet, window, cx), TitleHandIn::Written);
                    assert_eq!(e.note_text(), before.replace("[Note001]", "[Typed]"));
                    assert_eq!(typed_title(e), None);
                })
            });
        }
    }

    /// A change of the page's list does not take the title being typed with it, and each
    /// of the two is one step back.
    #[test]
    fn a_change_of_the_page_and_a_title_being_typed_are_two_steps() {
        use gpui::EntityInputHandler as _;
        const INITIAL: &str = "- [Note000](n000.md)\n- [Note001](n001.md)\n- [Note002](n002.md)\n";
        for background_create in [false, true] {
            for hand_in in [true, false] {
                let name = format!("two-steps-{background_create}-{hand_in}");
                let mut cx = TestAppContext::single();
                let (root, _shell, ed, vcx) =
                    open_index_shell(&mut cx, &name, &[("_目录.md", INITIAL)], background_create);
                let before = vcx.update(|_, cx| ed.read(cx).written_text());
                if !background_create {
                    type_title(vcx, &ed, "Note001");
                    vcx.update(|_, cx| {
                        ed.update(cx, |e, cx| {
                            super::super::actions::add_unlisted_to_index(e, "new.md", false, "New", cx);
                        });
                    });
                } else {
                    // Queue a real background page creation, close its input, then open the title field
                    // before the queued write lands.
                    vcx.update(|window, cx| {
                        ed.update(cx, |e, cx| {
                            super::super::create::start_index_new_entry(
                                e,
                                NewEntryKind::Page,
                                0,
                                None,
                                window,
                                cx,
                            );
                            let inp = e
                                .index_view
                                .as_ref()
                                .unwrap()
                                .new_page
                                .as_ref()
                                .expect("new page input")
                                .input
                                .clone();
                            inp.update(cx, |i, cx| i.replace_text_in_range(None, "New", window, cx));
                            super::super::create::commit_index_new_page(e, window, cx);
                            super::super::create::cancel_index_new_page(e, false, window, cx);
                        });
                    });
                    type_title(vcx, &ed, "Note001");
                }
                vcx.run_until_parked();
                let added = vcx.update(|_, cx| ed.read(cx).written_text());
                let href = if background_create { "(New.md)" } else { "(new.md)" };
                assert!(added.contains(href) && added.contains("[Note001]"), "{added}");
                if background_create {
                    assert!(root.join("New.md").exists());
                }
                let titled = added.replace("[Note001]", "[Typed]");
                vcx.update(|window, cx| {
                    ed.update(cx, |e, cx| {
                        assert_eq!(typed_title(e), Some(("Typed".to_string(), true)));
                        assert_eq!((e.written_text(), e.note_text()), (added.clone(), titled.clone()));
                        if hand_in {
                            assert_eq!(take_title(e, false, window, cx), TitleHandIn::Written);
                            assert_eq!(e.written_text(), titled);
                        }
                    })
                });
                vcx.run_until_parked();
                let undo = |vcx: &mut VisualTestContext| {
                    vcx.update(|window, cx| ed.update(cx, |e, cx| e.undo(&crate::editor::Undo, window, cx)));
                    vcx.run_until_parked();
                    vcx.update(|_, cx| ed.read(cx).written_text())
                };
                if hand_in {
                    assert_eq!(undo(vcx), added);
                }
                assert_eq!(undo(vcx), before);
                let still_typed = (!hand_in).then_some(("Typed".to_string(), true));
                vcx.update(|_, cx| assert_eq!(typed_title(ed.read(cx)), still_typed));
                let _ = std::fs::remove_dir_all(&root);
            }
        }
    }

    /// Nothing takes the place of a title that cannot be written: not another title, a new
    /// page or another mode. It counts as unsaved until it is given up.
    #[test]
    fn a_title_without_its_entry_keeps_its_field_and_the_page_as_it_is() {
        const GONE: &str = "- [Note000](n000.md)\n- [Note002](n002.md)\n";
        type Attempt = fn(&mut Editor, &mut Window, &mut Context<Editor>);
        let attempts: [Attempt; 4] = [
            |e, window, cx| {
                let row = entry(e, "Note002").clone();
                let kind = super::super::render::entry_row_kind(&row);
                let target = ClickedRowTarget {
                    ix_id: row.ix_id,
                    entry_index: row.entry_index.unwrap(),
                    line: row.line.unwrap(),
                    line_start: row.line_start,
                    href: row.href,
                    doc_rev: e.doc_rev(),
                };
                super::super::actions::start_index_title_edit(e, target, kind, window, cx);
            },
            |e, window, cx| super::super::create::start_index_new_entry(e, NewEntryKind::Page, 0, None, window, cx),
            |e, window, cx| e.set_mode(Mode::Read, window, cx),
            |e, window, cx| e.set_mode(Mode::Source, window, cx),
        ];
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_pages(&mut cx, 3, Mode::Edit);
        type_title_then_replace(vcx, &ed, GONE, |_, _, _| {});
        vcx.run_until_parked();
        for (n, attempt) in attempts.into_iter().enumerate() {
            vcx.update(|window, cx| {
                ed.update(cx, |e, cx| {
                    window.focus(&e.focus.clone(), cx);
                    attempt(e, window, cx);
                    assert_eq!(typed_title(e), Some(("Typed".to_string(), false)), "{n}");
                    let ix = e.index_view.as_ref().unwrap();
                    assert!(ix.new_page.is_none(), "{n}");
                    let field = e.title_edit().unwrap().input().read(cx).focus_handle(cx);
                    assert!(field.is_focused(window), "{n}");
                    assert!(e.modes.mode == Mode::Edit, "{n}");
                    assert_eq!(e.note_text(), GONE, "{n}");
                })
            });
            vcx.run_until_parked();
        }
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                e.mark_saved_external(GONE.to_string());
                assert!(e.has_changes(), "the words are not in the file");
                super::super::actions::cancel_index_title_edit(e, true, window, cx);
                assert!(!e.has_changes());
                assert_eq!((typed_title(e), e.note_text()), (None, GONE.to_string()));
            })
        });
    }

    /// Two entries with one address whose parents or headings change places: the title goes to
    /// the entry under its own parent and heading, and to none when they cannot be told apart.
    #[test]
    fn a_typed_title_never_goes_to_the_other_entry_with_its_address() {
        let own = |group: &str, other: &str| {
            format!("- [{group}]({group}.md)\n  - [Same](x.md)\n  - [{other}]({other}.md)\n")
        };
        let cases = [
            ("parents-distinct", "Same", own("P", "A"), own("Q", "B"), true),
            ("parents-same", "Same", own("P", "A"), own("P", "B"), false),
            (
                "sections-distinct",
                "X",
                "## 甲\n- [X](https://x) 甲的说明\n\n".to_string(),
                "## 乙\n- [X](https://x) 乙的说明\n\n".to_string(),
                true,
            ),
            (
                "sections-same",
                "X",
                "## 节\n- [X](https://x) 甲的说明\n\n".to_string(),
                "## 节\n- [X](https://x) 乙的说明\n\n".to_string(),
                false,
            ),
        ];
        for (name, target, first, second, found) in cases {
            let text = format!("{first}{second}");
            let mut cx = TestAppContext::single();
            let (root, shell, ed, vcx) =
                open_index_shell(&mut cx, name, &[("_目录.md", &text)], false);
            let file = root.join("_目录.md");
            type_title(vcx, &ed, target);
            let swapped = format!("{second}{first}");
            reload_via_conflict_bar(vcx, &shell, &ed, &file, &swapped);
            let typed = first.replace(&format!("[{target}]"), "[Typed]");
            vcx.update(|window, cx| {
                ed.update(cx, |e, cx| {
                    assert_eq!(typed_title(e), Some(("Typed".to_string(), found)), "{name}");
                    let (answer, now) = if found {
                        (TitleHandIn::Written, format!("{second}{typed}"))
                    } else {
                        (TitleHandIn::Held, swapped.clone())
                    };
                    assert_eq!(take_title(e, false, window, cx), answer, "{name}");
                    assert_eq!(e.note_text(), now, "{name}");
                })
            });
            if !found {
                reload_via_conflict_bar(vcx, &shell, &ed, &file, &text);
                vcx.update(|window, cx| {
                    ed.update(cx, |e, cx| {
                        assert_eq!(typed_title(e), Some(("Typed".to_string(), true)), "{name}");
                        assert_eq!(take_title(e, false, window, cx), TitleHandIn::Written, "{name}");
                        assert_eq!(e.note_text(), format!("{typed}{second}"), "{name}");
                    })
                });
            }
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// Closing the tab or the window asks about a title that cannot be written, and saving
    /// writes the page without it and leaves the tab open.
    #[test]
    fn a_title_without_its_entry_is_asked_about_before_anything_closes() {
        const INITIAL: &str = "- [Note000](n000.md)\n- [Note001](n001.md)\n";
        const GONE: &str = "- [Note000](n000.md)\n";
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) =
            open_index_shell(&mut cx, "title-close", &[("_目录.md", INITIAL)], false);
        let file = root.join("_目录.md");
        type_title(vcx, &ed, "Note001");
        reload_via_conflict_bar(vcx, &shell, &ed, &file, GONE);
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                super::super::actions::add_unlisted_to_index(e, "Extra.md", false, "Extra", cx);
            });
        });
        let edited = vcx.update(|_, cx| ed.read(cx).written_text());
        assert!(edited != GONE && edited.contains("(Extra.md)"), "{edited}");
        let stays = |vcx: &mut VisualTestContext| {
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                assert_eq!(shell.read(cx).tabs.len(), 1);
                assert_eq!(typed_title(ed.read(cx)), Some(("Typed".to_string(), false)));
            });
        };
        for (closes_window, choice) in [
            (true, Choice::Cancel),
            (false, Choice::Cancel),
            (false, Choice::Save),
        ] {
            vcx.update(|window, cx| {
                shell.update(cx, |s, cx| {
                    if closes_window {
                        assert!(!s.request_window_close(window, cx));
                    } else {
                        s.close(0, window, cx);
                    }
                    let asked = s.pending.as_ref().expect("a question about the title");
                    assert_eq!(matches!(asked.after, AfterClose::Window), closes_window);
                });
            });
            stays(vcx);
            vcx.update(|window, cx| shell.update(cx, |s, cx| s.answer(choice, window, cx)));
            stays(vcx);
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), edited);
        // Window close -> Save also writes written text without the held title and stays open.
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                super::super::actions::add_unlisted_to_index(e, "Extra2.md", false, "Extra2", cx);
            });
        });
        let edited2 = vcx.update(|_, cx| ed.read(cx).written_text());
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                assert!(!s.request_window_close(window, cx));
                assert!(matches!(s.pending.as_ref().expect("window close confirm").after, AfterClose::Window));
            });
        });
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.answer(Choice::Save, window, cx)));
        stays(vcx);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), edited2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn queued_rename_survives_close_cancel_and_disk_failure() {
        use gpui::EntityInputHandler as _;
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(
            &mut cx,
            "queued-rename",
            &[
                ("_目录.md", "- [Alpha](Alpha.md)\n"),
                ("Alpha.md", "# Alpha\n"),
                ("Linker.md", "[Alpha](Alpha.md)\n"),
            ],
            true,
        );
        // Dirty the index page before starting the rename.
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                super::super::actions::add_unlisted_to_index(e, "Extra.md", false, "Extra", cx);
            });
        });
        vcx.run_until_parked();
        let dirty = vcx.update(|_, cx| ed.read(cx).written_text());
        assert!(dirty.contains("(Extra.md)"));
        type_title_text(vcx, &ed, "Alpha", "Beta");
        // Closing the tab starts the rename and must not open the close confirm dialog.
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.close(0, window, cx);
                assert!(s.pending.is_none());
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(matches!(
                shell.read(cx).tree_dialog,
                Some(crate::treedialogs::TreeDialog::AskLinks {
                    kind: crate::treedialogs::AskLinksKind::Rename,
                    ..
                })
            ));
            let te = ed.read(cx).title_edit().expect("field stays open while asking");
            assert!(te.renaming());
            assert_eq!(te.text(), "Beta");
            let input = te.input().clone();
            input.update(cx, |inp, cx| inp.replace_text_in_range(None, "X", window, cx));
            assert_eq!(input.read(cx).text, "Beta", "read-only while queued");
            // Conflict load must also refuse while the rename is queued.
            shell.update(cx, |s, cx| {
                s.disk.conflicts.insert(
                    ed.entity_id(),
                    crate::extsync::Conflict { disk: "other\n".into(), hidden: false },
                );
                s.conflict_load(window, cx);
                assert!(ed.read(cx).modal_dialog.is_none());
                assert!(
                    s.toast
                        .as_ref()
                        .is_some_and(|t| t.message.contains(marklore_core::i18n::t("正在改名，暂未加载磁盘版本")))
                );
                s.disk.conflicts.remove(&ed.entity_id());
                // Tab and window close are refused while AskLinks is open.
                s.close(0, window, cx);
                assert!(!s.request_window_close(window, cx));
                assert!(s.tree_dialog.is_some());
                // Cancelling AskLinks restores the editable field with its text.
                s.close_tree_dialog(window, cx);
                assert!(
                    s.toast
                        .as_ref()
                        .is_some_and(|t| t.message.contains(marklore_core::i18n::t("已取消改名")))
                );
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let te = e.title_edit().expect("field restored after cancel");
                assert!(!te.renaming());
                assert_eq!(te.text(), "Beta");
                assert!(te.input().read(cx).focus_handle(cx).is_focused(window));
            });
        });
        // A disk failure also restores the field and explains why: the name is taken while
        // the link question is open. (Taken before that, the plan picks the next free name.)
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                assert_eq!(take_title(e, false, window, cx), TitleHandIn::Queued);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| assert!(matches!(
            &shell.read(cx).tree_dialog,
            Some(crate::treedialogs::TreeDialog::AskLinks {
                pending: crate::treedialogs::PendingLinkOp::Rename(plan, _), ..
            }) if plan.new_name == "Beta.md"
        )));
        std::fs::write(root.join("Beta.md"), "# Existing\n").unwrap();
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.submit_tree_dialog(window, cx)));
        vcx.run_until_parked();
        assert_eq!(std::fs::read_to_string(root.join("Beta.md")).unwrap(), "# Existing\n");
        assert!(root.join("Alpha.md").exists());
        assert_eq!(std::fs::read_to_string(root.join("Alpha.md")).unwrap(), "# Alpha\n");
        assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), "- [Alpha](Alpha.md)\n");
        vcx.update(|window, cx| {
            assert_eq!(ed.read(cx).written_text(), dirty);
            let te = ed.read(cx).title_edit().expect("field restored after failure");
            assert_eq!(te.input().read(cx).text, "Beta");
            assert!(!te.renaming());
            assert_eq!(te.text(), "Beta");
            assert!(te.input().read(cx).focus_handle(cx).is_focused(window));
            assert!(shell.read(cx).toast.is_some());
        });
        // Once the conflict is gone, handing in and confirming AskLinks completes the rename.
        std::fs::remove_file(root.join("Beta.md")).unwrap();
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                assert_eq!(take_title(e, false, window, cx), TitleHandIn::Queued);
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.submit_tree_dialog(window, cx)));
        vcx.run_until_parked();
        assert!(root.join("Beta.md").exists());
        assert!(!root.join("Alpha.md").exists());
        assert!(std::fs::read_to_string(root.join("Linker.md")).unwrap().contains("Beta.md"));
        assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), "- [Alpha](Alpha.md)\n");
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.title_edit().is_none());
            assert_eq!(e.written_text(), dirty.replace("Alpha", "Beta"));
            assert!(e.has_changes());
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    fn draw_title_frame(vcx: &mut VisualTestContext) {
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            w.simulate_next_frame(cx);
        });
        vcx.run_until_parked();
    }

    struct RemoveDirOnDrop(PathBuf);

    impl Drop for RemoveDirOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_blur_renames_on_disk_and_only_the_requested_change_ends_the_field() {
        use gpui::EntityInputHandler as _;
        let _guard = crate::treedialogs::tree_write_test_guard();
        let rows = include_str!("../../../marklore-core/tests/fixtures/rules/title-renames.tsv");
        for row in rows.lines().skip(1) {
            let fields: Vec<_> = row.split('\t').collect();
            let [case, source, heading, index_label, typed, index_state, blocked, file, title, applied] = fields[..] else { panic!("{row}") };
            let mut cx = TestAppContext::single();
            let page = format!("- [{index_label}]({source})\n");
            let note = if heading == "-" { "text\n".to_string() } else { format!("# {heading}\n") };
            let link = format!("[link]({source})\n");
            let (root, shell, ed, vcx) = open_index_shell(&mut cx, case, &[
                ("_目录.md", &page), (source, &note), ("Linker.md", &link),
            ], true);
            let _cleanup_root = RemoveDirOnDrop(root.clone());
            let mut obstruction = (blocked != "-").then(|| {
                let path = root.join(blocked);
                let before = std::fs::read(&path).unwrap_or_else(|_| note.clone().into_bytes());
                let at = marklore_core::backups::backup_path(&crate::backups_dir(), &path, &before);
                std::fs::create_dir_all(&at).unwrap();
                RemoveDirOnDrop(at)
            });
            let is_draft = matches!(index_state, "draft-ok" | "draft-conflict");
            let prev_settings = crate::settings::current();
            let _restore_settings = (index_state == "draft-conflict").then(|| {
                struct Restore(crate::settings::Settings);
                impl Drop for Restore {
                    fn drop(&mut self) {
                        crate::settings::set(self.0.clone());
                    }
                }
                let mut split = prev_settings.clone();
                split.edit_split = true;
                crate::settings::set(split);
                vcx.update(|w, cx| ed.update(cx, |e, cx| e.apply_edit_split_settings(w, cx)));
                Restore(prev_settings)
            });
            if is_draft {
                vcx.update(|_, cx| ed.update(cx, |e, cx| {
                    super::super::actions::add_unlisted_to_index(e, "Extra.md", false, "Extra", cx);
                }));
                draw_title_frame(vcx);
            } else if index_state == "invalid-utf8" {
                std::fs::write(root.join("_目录.md"), b"\xff\xfe").unwrap();
            } else if index_state == "missing" {
                std::fs::remove_file(root.join("_目录.md")).unwrap();
            }
            let row_label = if heading == "-" { index_label } else { heading };
            vcx.update(|w, _| w.set_script_active(true));
            if index_state == "draft-conflict" {
                press_in_source(vcx, &ed, if source == file { "ctrl-end" } else { "ctrl-a" });
            }
            type_title_text(vcx, &ed, row_label, typed);
            draw_title_frame(vcx);
            vcx.update(|w, cx| {
                let e = ed.read(cx);
                assert!(field_among_rows(e, cx), "{case}");
                assert!(e.has_changes(), "{case}");
                assert_eq!(shell.read(cx).collect_open_drafts(cx).is_empty(), !is_draft, "{case}");
                let focus = e.focus.clone();
                w.focus(&focus, cx);
            });
            if index_state == "draft-conflict" && source == file {
                vcx.update(|w, cx| {
                    use gpui::EntityInputHandler as _;
                    let src = ed.read(cx).modes.source.clone().expect("split source pane");
                    src.update(cx, |s, cx| {
                        s.replace_and_mark_text_in_range(None, "ni", None, w, cx);
                        assert!(s.marked.is_some(), "{case}");
                    });
                });
            }
            draw_title_frame(vcx);
            // What was typed in the source pane stays; an address in it follows its file.
            let conflict_written = if source == file {
                format!("- [Old]({source})\n- [Extra](Extra.md)\nni")
            } else {
                format!("- [Changed]({file})\n- [Extra](Extra.md)\n")
            };
            if source != file {
                vcx.update(|w, cx| shell.update(cx, |s, cx| {
                    assert!(matches!(s.tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. })), "{case}");
                    s.submit_tree_dialog(w, cx);
                }));
                if index_state == "draft-conflict" {
                    let conflict_text = format!("- [Changed]({source})\n- [Extra](Extra.md)\n");
                    vcx.update(|w, cx| {
                        use gpui::EntityInputHandler as _;
                        let src = ed.read(cx).modes.source.clone().expect("split source pane");
                        src.update(cx, |s, cx| s.replace_text_in_range(None, &conflict_text, w, cx));
                    });
                }
                draw_title_frame(vcx);
            }
            if index_state == "draft-conflict" && source == file {
                vcx.update(|w, cx| {
                    use gpui::EntityInputHandler as _;
                    let src = ed.read(cx).modes.source.clone().expect("split source pane");
                    src.update(cx, |s, cx| s.unmark_text(w, cx));
                });
            }
            let want_note = if title == "-" { "text\n".to_string() } else { format!("# {title}\n") };
            assert_eq!(std::fs::read_to_string(root.join(file)).unwrap(), want_note, "{case}");
            if source != file { assert!(!root.join(source).exists(), "{case}"); }
            let target = if blocked == "Linker.md" { source } else { file };
            assert_eq!(std::fs::read_to_string(root.join("Linker.md")).unwrap(), format!("[link]({target})\n"), "{case}");
            let expected_disk_index = if blocked == "_目录.md" {
                page.clone()
            } else if is_draft {
                page.clone()
            } else {
                format!("- [{typed}]({file})\n")
            };
            if !matches!(index_state, "invalid-utf8" | "missing") {
                assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), expected_disk_index, "{case}");
            }
            vcx.update(|w, cx| {
                let e = ed.read(cx);
                if index_state == "disk" {
                    assert_eq!(e.written_text(), expected_disk_index, "{case}");
                    assert_eq!(e.saved_text(), &expected_disk_index, "{case}");
                } else if index_state == "draft-ok" {
                    assert_eq!(e.written_text(), format!("- [{typed}]({file})\n- [Extra](Extra.md)\n"), "{case}");
                } else if index_state == "draft-conflict" {
                    assert_eq!(e.written_text(), conflict_written, "{case}: conflict must keep exact live text");
                    assert!(e.unfinished_index_title().is_some(), "{case}: title still pending");
                }
                assert_eq!(e.title_edit().is_none(), applied == "yes", "{case}");
                if index_state == "disk" {
                    assert_eq!(e.has_changes(), applied != "yes", "{case}");
                    assert!(!e.is_dirty(), "{case}");
                }
                if blocked != "-" {
                    let told = &shell.read(cx).toast.as_ref().unwrap().message;
                    assert!(told.contains(blocked), "{case}: {told}");
                    let half = marklore_core::i18n::tf!("文件已改名，标题未改为“{to_display}”", to_display => typed);
                    let heading_failed = source != file && title != typed;
                    assert_eq!(told.contains(&half), heading_failed, "{case}: {told}");
                }
                if applied == "no" {
                    let field = e.title_edit().unwrap();
                    assert_eq!(field.text(), typed, "{case}");
                    assert!(!field.renaming(), "{case}");
                    let input = field.input().clone();
                    assert!(input.read(cx).is_focused(w), "{case}");
                    if index_state == "disk" {
                        assert!(field_among_rows(e, cx), "{case}: field stayed in its row");
                        assert!(e.render_unlisted_title(cx).is_none(), "{case}");
                    }
                    input.update(cx, |i, cx| {
                        i.replace_text_in_range(None, "!", w, cx);
                        assert_eq!(i.text, format!("{typed}!"), "{case}");
                        i.select_all_text(cx);
                        i.replace_text_in_range(None, typed, w, cx);
                        assert_eq!(i.text, typed, "{case}");
                    });
                }
            });
            if matches!(case, "title-backup" | "moved-title-backup" | "entry-only-backup" | "index-backup") {
                drop(obstruction.take());
                draw_title_frame(vcx);
                vcx.update(|w, cx| {
                    assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx), "{case}");
                });
                draw_title_frame(vcx);
                if vcx.update(|_, cx| matches!(shell.read(cx).tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. }))) {
                    vcx.update(|w, cx| shell.update(cx, |s, cx| s.submit_tree_dialog(w, cx)));
                    draw_title_frame(vcx);
                }
                let retried_note = if heading == "-" { "text\n".to_string() } else { format!("# {typed}\n") };
                assert_eq!(std::fs::read_to_string(root.join(file)).unwrap(), retried_note, "{case} retry");
                assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), format!("- [{typed}]({file})\n"), "{case} retry");
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    assert!(e.title_edit().is_none(), "{case} retry");
                    assert!(!e.has_changes(), "{case} retry");
                });
                if matches!(case, "moved-title-backup" | "index-backup") {
                    vcx.update(|w, cx| {
                        let f = ed.read(cx).focus.clone();
                        w.focus(&f, cx);
                    });
                    vcx.dispatch_action(crate::editor::Undo);
                    draw_title_frame(vcx);
                    assert_eq!(std::fs::read_to_string(root.join(source)).unwrap(), note, "{case} undo note");
                    assert!(!root.join(file).exists(), "{case} undo removed new file");
                    assert_eq!(std::fs::read_to_string(root.join("Linker.md")).unwrap(), link, "{case} undo link");
                    assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), page, "{case} undo index");
                }
            }
            drop(obstruction);
        }
    }

    #[test]
    fn a_title_given_up_ends_its_composition() {
        use gpui::EntityInputHandler as _;
        // External link blur (`Submission::Label`).
        let mut cx = TestAppContext::single();
        let (root, _shell, ed, vcx) = open_index_shell(&mut cx, "title-comp-blur", &[
            ("_目录.md", "- [Alpha](https://a.example)\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root);
        // Only a window in front tells a field that the keyboard left it.
        vcx.update(|w, _| w.activate_window());
        type_title_text(vcx, &ed, "Alpha", "Beta");
        draw_title_frame(vcx);
        let input = vcx.update(|w, cx| {
            let input = ed.read(cx).title_edit().unwrap().input().clone();
            input.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "ni", None, w, cx);
                assert!(field.marked_text_range(w, cx).is_some());
            });
            let page = ed.read(cx).focus.clone();
            w.focus(&page, cx);
            input
        });
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(ed.read(cx).title_edit().is_none());
            assert!(ed.read(cx).written_text().contains("Betani"));
            assert!(input.update(cx, |field, cx| field.marked_text_range(w, cx)).is_none());
        });

        // Escape on an open title field ends its composition.
        let mut cx = TestAppContext::single();
        let (root, _shell, ed, vcx) = open_index_shell(&mut cx, "title-comp-esc", &[
            ("_目录.md", "- [Alpha](Alpha.md)\n"), ("Alpha.md", "# Alpha\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root);
        type_title_text(vcx, &ed, "Alpha", "Beta");
        draw_title_frame(vcx);
        let input = vcx.update(|w, cx| {
            let input = ed.read(cx).title_edit().unwrap().input().clone();
            input.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "ni", None, w, cx);
                assert!(field.marked_text_range(w, cx).is_some());
            });
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx));
            assert!(input.update(cx, |field, cx| field.marked_text_range(w, cx)).is_none());
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx));
            input
        });
        vcx.update(|w, cx| {
            assert!(ed.read(cx).title_edit().is_none());
            assert!(input.update(cx, |field, cx| field.marked_text_range(w, cx)).is_none());
        });

        // External reload removing an untouched entry ends its composition.
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "title-comp-reload", &[
            ("_目录.md", "- [Alpha](Alpha.md)\n- [Other](Other.md)\n"),
            ("Alpha.md", "# Alpha\n"),
            ("Other.md", "# Other\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        let input = vcx.update(|w, cx| {
            let input = ed.update(cx, |e, cx| {
                let id = entry(e, "Alpha").ix_id.clone();
                e.index_view.as_mut().unwrap().focused_ix_id = Some(id);
                super::super::actions::start_focused_title_edit(e, w, cx);
                e.title_edit().unwrap().input().clone()
            });
            input.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "Alpha", None, w, cx);
                assert!(field.marked_text_range(w, cx).is_some());
            });
            input
        });
        std::fs::write(root.join("_目录.md"), "- [Other](Other.md)\n").unwrap();
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.refresh_active_disk(w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(ed.read(cx).title_edit().is_none());
            assert!(input.update(cx, |field, cx| field.marked_text_range(w, cx)).is_none());
        });
    }

    #[test]
    fn save_as_gives_the_title_only_a_keyboard_nobody_has() {
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "title-focus-taken", &[
            ("_目录.md", "- [Alpha](Alpha.md)\n"), ("Alpha.md", "# Alpha\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        let copy = root.join("Copy.md");
        vcx.update(|w, _| w.set_script_active(true));
        type_title_text(vcx, &ed, "Alpha", "Beta");
        draw_title_frame(vcx);
        // Keep the folder loading during cases 1-4 so blur holds the field open instead of submitting a rename.
        vcx.update(|_, cx| ed.update(cx, |e, _| {
            e.index_view.as_mut().unwrap().folder.as_mut().unwrap().status = LoadStatus::Loading;
        }));

        // 1. Blurred window (native picker took focus): returns to title input.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.save_as_dialog(0, None, w, cx));
            w.blur(cx);
        });
        vcx.simulate_new_path_selection(|_| Some(copy.clone()));
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            let field = ed.read(cx).title_edit().unwrap().input().clone();
            assert!(field.read(cx).is_focused(w));
        });

        // 2. Find opened BEFORE a frame draws (`!is_rendered`): Find keeps focus.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.save_as_dialog(0, None, w, cx));
            ed.update(cx, |e, cx| e.open_find(w, cx));
            let now = w.focused(cx).expect("find input focused");
            assert!(!now.is_rendered(w), "find bar has not drawn yet");
        });
        vcx.simulate_new_path_selection(|_| Some(copy.clone()));
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.find_input.read(cx).is_focused(w), "Save As must not steal focus from Find");
            assert!(!e.title_edit().unwrap().input().read(cx).is_focused(w));
        });
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_find(w, cx)));
        draw_title_frame(vcx);

        // 3. Toolbar form open: not L3 modal, yet Save As must not steal focus.
        vcx.update(|w, cx| {
            let field = ed.read(cx).title_edit().unwrap().input().read(cx).focus_handle(cx);
            w.focus(&field, cx);
            shell.update(cx, |s, cx| s.save_as_dialog(0, None, w, cx));
            ed.update(cx, |e, cx| e.open_table_form(w, cx));
            assert!(!shell.read(cx).has_l3_modal(cx));
            w.blur(cx);
        });
        vcx.simulate_new_path_selection(|_| Some(copy.clone()));
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.toolbar.form.is_some());
            assert!(!e.title_edit().unwrap().input().read(cx).is_focused(w));
        });
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_editing_tools(w, cx)));
        draw_title_frame(vcx);

        // 4. Settings modal open: Save As must not steal focus.
        vcx.update(|w, cx| {
            let field = ed.read(cx).title_edit().unwrap().input().read(cx).focus_handle(cx);
            w.focus(&field, cx);
            shell.update(cx, |s, cx| {
                s.save_as_dialog(0, None, w, cx);
                s.open_settings(None, w, cx);
                assert!(s.has_l3_modal(cx));
            });
            w.blur(cx);
        });
        vcx.simulate_new_path_selection(|_| Some(copy.clone()));
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(!ed.read(cx).title_edit().unwrap().input().read(cx).is_focused(w));
        });
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_settings(w, cx)));
        draw_title_frame(vcx);

        // 5. Title submitted into read-only `Renaming`: Save As must not focus it.
        vcx.update(|w, cx| {
            ed.update(cx, |e, _| {
                e.index_view.as_mut().unwrap().folder.as_mut().unwrap().status = LoadStatus::Ready;
            });
            let field = ed.read(cx).title_edit().unwrap().input().read(cx).focus_handle(cx);
            w.focus(&field, cx);
            shell.update(cx, |s, cx| s.save_as_dialog(0, None, w, cx));
            let rename = super::super::Rename {
                path: root.join("Alpha.md"),
                file_id: None,
                shown: "Alpha".to_string(),
                next: "Beta".to_string(),
                undo_move_id: None,
            };
            assert!(ed.update(cx, |e, cx| e.title_edit_mut().unwrap().submit(&rename, cx)).is_some());
            w.blur(cx);
        });
        vcx.simulate_new_path_selection(|_| Some(copy.clone()));
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            let field = ed.read(cx).title_edit().unwrap().input().clone();
            assert!(!field.read(cx).is_focused(w));
        });
    }

    #[test]
    fn dirty_tracks_written_text_only_across_save_as_and_async_save() {
        // Case 1: clean index page, edit external link title half-way, Save As to same path.
        let mut cx = TestAppContext::single();
        let initial = "- [Ext](https://a.example)\n";
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "dirty-save-as", &[
            ("_目录.md", initial),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        let original = root.join("_目录.md");
        vcx.update(|w, _| w.set_script_active(true));
        type_title_text(vcx, &ed, "Ext", "Ext2");
        draw_title_frame(vcx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.save_as_dialog(0, None, w, cx)));
        vcx.simulate_new_path_selection(|_| Some(original.clone()));
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(!e.is_dirty());
            assert!(e.has_changes());
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx));
        });
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.title_edit().is_none());
            assert!(!e.is_dirty());
            assert!(!e.has_changes());
            assert!(!crate::extsync::editor_dirty_for_sync(e, cx));
        });

        // Case 2: async save of B completes while written text is C and title field makes note_text == B.
        let mut cx = TestAppContext::single();
        let text_b = "- [Ext2](https://a.example)\n";
        let text_c = "- [Ext](https://a.example)\n";
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "dirty-async-save", &[
            ("_目录.md", "- [Start](https://s.example)\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root);
        vcx.update(|w, _| w.set_script_active(true));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                super::super::actions::apply_index_text_direct(e, text_b.to_string(), None, cx);
            });
            let id = ed.entity_id();
            shell.update(cx, |s, cx| {
                s.enqueue_save_editor(id, false, crate::treedialogs::SaveAfter::None, w, cx);
            });
            ed.update(cx, |e, cx| {
                super::super::actions::apply_index_text_direct(e, text_c.to_string(), None, cx);
                super::super::load::sync_index_view(e, cx);
            });
            type_title_text_in_update(&ed, "Ext", "Ext2", w, cx);
            let e = ed.read(cx);
            assert_eq!(e.written_text(), text_c);
            assert_eq!(e.note_text(), text_b);
        });
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert_eq!(e.saved_text(), text_b);
            assert_eq!(e.written_text(), text_c);
            assert_eq!(e.note_text(), text_b);
            assert!(e.is_dirty(), "written text C still differs from saved B");
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx));
        });
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.title_edit().is_none());
            assert_eq!(e.written_text(), text_c);
            assert!(e.is_dirty());
            assert!(e.has_changes());
            shell.update(cx, |s, cx| {
                s.close(0, w, cx);
                assert!(s.pending.is_some(), "closing must ask before dropping C");
            });
        });
    }

    #[test]
    fn queued_link_repair_reloads_clean_page_while_title_waits_for_rename() {
        let _guard = crate::treedialogs::tree_write_test_guard();
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "repair-while-renaming", &[
            ("_目录.md", "- [Alpha](Alpha.md)\n\nSee [Broken](old.md)\n"),
            ("Alpha.md", "# Alpha\n"),
            ("Linker.md", "[link](Alpha.md)\n"),
            ("new.md", "# New\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        let new_path = root.join("new.md");
        vcx.update(|w, _| w.set_script_active(true));
        type_title_text(vcx, &ed, "Alpha", "Beta");
        vcx.update(|w, cx| {
            let id = ed.entity_id();
            // The repair dialog names the note by the page's own path.
            let index_path = ed.read(cx).file.clone();
            shell.update(cx, |s, cx| {
                s.enqueue_tree_op(
                    crate::treedialogs::TreeOpJob::BacklinkRepair {
                        editor_id: id,
                        note_path: index_path,
                        href: "old.md".into(),
                        target: new_path.clone(),
                        action: marklore_core::backlinks::RepairAction::Relocate { to: new_path },
                        message: "repaired".into(),
                    },
                    w,
                    cx,
                );
            });
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
        });
        // Repair completes first; AskLinks pauses before the rename commits.
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert_eq!(e.written_text(), "- [Alpha](Alpha.md)\n\nSee [Broken](new.md)\n");
            assert_eq!(e.saved_text(), "- [Alpha](Alpha.md)\n\nSee [Broken](new.md)\n");
            assert!(!e.is_dirty());
            let toast = shell.read(cx).toast.as_ref().unwrap().message.clone();
            assert!(!toast.contains("冲突"), "{toast}");
            shell.update(cx, |s, cx| {
                assert!(matches!(s.tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. })));
                s.submit_tree_dialog(w, cx);
            });
        });
        draw_title_frame(vcx);
        assert!(root.join("Beta.md").exists());
        assert!(!root.join("Alpha.md").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("_目录.md")).unwrap(),
            "- [Beta](Beta.md)\n\nSee [Broken](new.md)\n"
        );
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.title_edit().is_none());
            assert!(!e.has_changes());
            assert_eq!(e.written_text(), "- [Beta](Beta.md)\n\nSee [Broken](new.md)\n");
            let toast = &shell.read(cx).toast.as_ref().unwrap().message;
            assert!(!toast.contains("冲突"), "{toast}");
        });
    }

    #[test]
    fn index_backup_retry_finishes_original_request_when_old_path_is_reoccupied() {
        let _guard = crate::treedialogs::tree_write_test_guard();
        let mut cx = TestAppContext::single();
        let page = "- [Alpha](Alpha.md)\n- [Keep](Alpha.md)\n";
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "index-backup-reocc", &[
            ("_目录.md", page),
            ("Alpha.md", "# Alpha\n"),
            ("Linker.md", "[link](Alpha.md)\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        let idx_path = root.join("_目录.md");
        let block = marklore_core::backups::backup_path(&crate::backups_dir(), &idx_path, page.as_bytes());
        std::fs::create_dir_all(&block).unwrap();
        let obstruction = RemoveDirOnDrop(block);
        vcx.update(|w, _| w.set_script_active(true));
        type_title_text(vcx, &ed, "Alpha", "Beta");
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
        });
        draw_title_frame(vcx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            assert!(matches!(s.tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. })));
            s.submit_tree_dialog(w, cx);
        }));
        draw_title_frame(vcx);
        assert!(root.join("Beta.md").exists());
        assert_eq!(std::fs::read_to_string(&idx_path).unwrap(), page);
        // Unblock backup and place a brand new file at `Alpha.md`.
        drop(obstruction);
        std::fs::write(root.join("Alpha.md"), "# Intruder\n").unwrap();
        vcx.update(|_, cx| ed.update(cx, |e, _| {
            if let Some(ix) = &mut e.index_view {
                ix.invalidate_folder();
            }
        }));
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
        });
        draw_title_frame(vcx);
        if vcx.update(|_, cx| matches!(shell.read(cx).tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. }))) {
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.submit_tree_dialog(w, cx)));
            draw_title_frame(vcx);
        }
        assert_eq!(std::fs::read_to_string(&idx_path).unwrap(), "- [Beta](Beta.md)\n- [Keep](Alpha.md)\n");
        assert_eq!(std::fs::read_to_string(root.join("Alpha.md")).unwrap(), "# Intruder\n");
        assert_eq!(std::fs::read_to_string(root.join("Beta.md")).unwrap(), "# Beta\n");
        vcx.update(|_, cx| {
            assert!(ed.read(cx).title_edit().is_none());
            assert!(!ed.read(cx).has_changes());
        });
    }

    #[test]
    fn renaming_from_summary_beside_default_index_checks_summary() {
        let _guard = crate::treedialogs::tree_write_test_guard();
        let mut cx = TestAppContext::single();
        let page = "- [Alpha](Alpha.md)\n";
        let (root, shell, _default_ed, vcx) = open_index_shell(&mut cx, "summary-beside-default", &[
            ("_目录.md", page),
            ("SUMMARY.md", page),
            ("Alpha.md", "# Alpha\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        let summary_path = root.join("SUMMARY.md");
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_paths(vec![summary_path.clone()], w, cx)));
        draw_title_frame(vcx);
        let summary_ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().unwrap());
        vcx.update(|w, cx| summary_ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
        draw_title_frame(vcx);
        let block = marklore_core::backups::backup_path(&crate::backups_dir(), &summary_path, page.as_bytes());
        std::fs::create_dir_all(&block).unwrap();
        let obstruction = RemoveDirOnDrop(block);
        vcx.update(|w, _| w.set_script_active(true));
        type_title_text(vcx, &summary_ed, "Alpha", "Beta");
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
        });
        draw_title_frame(vcx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            assert!(matches!(s.tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. })));
            s.submit_tree_dialog(w, cx);
        }));
        draw_title_frame(vcx);
        vcx.update(|_, cx| {
            assert!(summary_ed.read(cx).title_edit().is_some(), "SUMMARY.md failed so field must stay open");
        });
        // `_目录.md` is a normal note in scope when renaming from `SUMMARY.md`: href updates, label stays.
        assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), "- [Alpha](Beta.md)\n");
        assert_eq!(std::fs::read_to_string(&summary_path).unwrap(), page);
        drop(obstruction);
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
        });
        draw_title_frame(vcx);
        if vcx.update(|_, cx| matches!(shell.read(cx).tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. }))) {
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.submit_tree_dialog(w, cx)));
            draw_title_frame(vcx);
        }
        assert_eq!(std::fs::read_to_string(&summary_path).unwrap(), "- [Beta](Beta.md)\n");
        assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), "- [Alpha](Beta.md)\n");
        vcx.update(|_, cx| assert!(summary_ed.read(cx).title_edit().is_none()));

        // Same-filename rename (`New.md` `# Old` -> `New`) from `SUMMARY.md` leaves `_目录.md` untouched.
        let mut cx2 = TestAppContext::single();
        let new_page = "- [Old](New.md)\n";
        let (root2, shell2, _def2, vcx2) = open_index_shell(&mut cx2, "summary-same-file", &[
            ("_目录.md", new_page),
            ("SUMMARY.md", new_page),
            ("New.md", "# Old\n"),
        ], true);
        let _cleanup2 = RemoveDirOnDrop(root2.clone());
        let sum2 = root2.join("SUMMARY.md");
        vcx2.update(|w, cx| shell2.update(cx, |s, cx| s.open_paths(vec![sum2.clone()], w, cx)));
        draw_title_frame(vcx2);
        let sum_ed2 = vcx2.update(|_, cx| shell2.read(cx).editor().cloned().unwrap());
        vcx2.update(|w, cx| sum_ed2.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
        draw_title_frame(vcx2);
        vcx2.update(|w, _| w.set_script_active(true));
        type_title_text(vcx2, &sum_ed2, "Old", "New");
        draw_title_frame(vcx2);
        vcx2.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
        });
        draw_title_frame(vcx2);
        assert_eq!(std::fs::read_to_string(&sum2).unwrap(), "- [New](New.md)\n");
        assert_eq!(std::fs::read_to_string(root2.join("_目录.md")).unwrap(), new_page);
        vcx2.update(|_, cx| assert!(sum_ed2.read(cx).title_edit().is_none()));
    }

    #[test]
    fn rare1_reload_drops_untouched_label_after_child_vanishes() {
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "rare1-reload", &[
            ("_目录.md", "- [OldLabel](Alpha.md)\n- [Other](Other.md)\n"),
            ("Alpha.md", "# RealHeading\n"),
            ("Other.md", "# Other\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        type_title_text(vcx, &ed, "RealHeading", "OldLabel");
        std::fs::remove_file(root.join("Alpha.md")).unwrap();
        vcx.update(|_, cx| ed.update(cx, |e, _| {
            if let Some(ix) = &mut e.index_view {
                ix.invalidate_folder();
            }
        }));
        draw_title_frame(vcx);
        std::fs::write(root.join("_目录.md"), "- [Other](Other.md)\n").unwrap();
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.refresh_active_disk(w, cx)));
        draw_title_frame(vcx);
        vcx.update(|_, cx| assert!(ed.read(cx).title_edit().is_none()));
    }

    #[test]
    fn rare2_disk_done_checks_live_draft_changed_during_commit() {
        let _guard = crate::treedialogs::tree_write_test_guard();
        struct RestoreSettingsOnDrop(crate::settings::Settings);
        impl Drop for RestoreSettingsOnDrop {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let prev = crate::settings::current();
        let _restore = RestoreSettingsOnDrop(prev.clone());
        let mut split = prev;
        split.edit_split = true;
        crate::settings::set(split);
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "rare2-live-draft", &[
            ("_目录.md", "- [Alpha](Alpha.md)\n"),
            ("Alpha.md", "# Alpha\n"),
            ("Linker.md", "[link](Alpha.md)\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        vcx.update(|w, _| w.set_script_active(true));
        press_in_source(vcx, &ed, "ctrl-end");
        type_title_text(vcx, &ed, "Alpha", "Beta");
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
        });
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                assert!(matches!(s.tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. })));
                s.submit_tree_dialog(w, cx);
            });
            // While CommitRename runs with empty drafts, start IME composition on the split source
            // so applying the disk rewrite skips reloading `_目录.md`.
            use gpui::EntityInputHandler as _;
            let src = ed.read(cx).modes.source.clone().expect("split source pane");
            src.update(cx, |s, cx| {
                s.replace_and_mark_text_in_range(None, "ni", None, w, cx);
                assert!(s.marked.is_some());
            });
        });
        draw_title_frame(vcx);
        assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), "- [Beta](Beta.md)\n");
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.title_edit().is_some(), "live draft still lacks Beta so field must stay open");
        });
    }

    #[test]
    fn before2_rename_does_not_steal_focus_from_find() {
        let _guard = crate::treedialogs::tree_write_test_guard();
        // Success path: Find keeps focus.
        let mut cx = TestAppContext::single();
        let (root, _shell, ed, vcx) = open_index_shell(&mut cx, "before2-find-ok", &[
            ("_目录.md", "- [Alpha](Alpha.md)\n"),
            ("Alpha.md", "# Alpha\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        vcx.update(|w, _| w.set_script_active(true));
        type_title_text(vcx, &ed, "Alpha", "Beta");
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
            ed.update(cx, |e, cx| e.open_find(w, cx));
        });
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.title_edit().is_none());
            assert!(e.find_input.read(cx).is_focused(w), "rename success must not steal focus from Find");
        });

        // Failure path: blocked backup must still let Find keep focus.
        let mut cx2 = TestAppContext::single();
        let page = "- [Alpha](Alpha.md)\n";
        let (root2, _shell2, ed2, vcx2) = open_index_shell(&mut cx2, "before2-find-fail", &[
            ("_目录.md", page),
            ("Alpha.md", "# Alpha\n"),
        ], true);
        let _cleanup2 = RemoveDirOnDrop(root2.clone());
        let idx2 = root2.join("_目录.md");
        let block = marklore_core::backups::backup_path(&crate::backups_dir(), &idx2, page.as_bytes());
        std::fs::create_dir_all(&block).unwrap();
        let _obs = RemoveDirOnDrop(block);
        vcx2.update(|w, _| w.set_script_active(true));
        type_title_text(vcx2, &ed2, "Alpha", "Beta");
        draw_title_frame(vcx2);
        vcx2.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
            ed2.update(cx, |e, cx| e.open_find(w, cx));
        });
        draw_title_frame(vcx2);
        vcx2.update(|w, cx| {
            let e = ed2.read(cx);
            assert!(e.title_edit().is_some());
            assert!(e.find_input.read(cx).is_focused(w), "rename failure must not steal focus from Find");
        });
    }

    #[test]
    fn before3_split_source_undo_undoes_index_rename_and_blocks_redo() {
        let _guard = crate::treedialogs::tree_write_test_guard();
        struct RestoreSettingsOnDrop(crate::settings::Settings);
        impl Drop for RestoreSettingsOnDrop {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let prev = crate::settings::current();
        let _restore = RestoreSettingsOnDrop(prev.clone());
        let mut split = prev;
        split.edit_split = true;
        crate::settings::set(split);
        let mut cx = TestAppContext::single();
        let page = "- [Alpha](Alpha.md)\n";
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "before3-split-undo", &[
            ("_目录.md", page),
            ("Alpha.md", "# Alpha\n"),
            ("Linker.md", "[link](Alpha.md)\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        vcx.update(|w, _| w.set_script_active(true));
        type_title_text(vcx, &ed, "Alpha", "Beta");
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx));
        });
        draw_title_frame(vcx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.submit_tree_dialog(w, cx)));
        draw_title_frame(vcx);
        assert!(root.join("Beta.md").exists());
        vcx.update(|w, cx| {
            let sf = ed.read(cx).modes.source_focus.clone().expect("source focus");
            w.focus(&sf, cx);
        });
        vcx.dispatch_action(crate::editor::Undo);
        draw_title_frame(vcx);
        assert_eq!(std::fs::read_to_string(root.join("Alpha.md")).unwrap(), "# Alpha\n");
        assert!(!root.join("Beta.md").exists());
        assert_eq!(std::fs::read_to_string(root.join("Linker.md")).unwrap(), "[link](Alpha.md)\n");
        assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), page);
        vcx.update(|w, cx| {
            let sf = ed.read(cx).modes.source_focus.clone().expect("source focus");
            w.focus(&sf, cx);
        });
        vcx.dispatch_action(crate::editor::Redo);
        draw_title_frame(vcx);
        vcx.update(|_, cx| {
            assert_eq!(
                ed.read(cx).img_insert.toast.as_deref(),
                Some(marklore_core::i18n::t("改名无法重做"))
            );
        });
        assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), page);
        assert!(!root.join("Beta.md").exists());
    }

    /// Shows `file` of the library in front, ready to be written in.
    fn show_note(vcx: &mut VisualTestContext, shell: &Entity<Shell>, file: &Path) -> Entity<Editor> {
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_paths(vec![file.to_path_buf()], w, cx)));
        draw_title_frame(vcx);
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("the note is open"));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
        draw_title_frame(vcx);
        ed
    }

    fn sequence_state(at: &str, shell: &Entity<Shell>, ed: &Entity<Editor>, w: &Window, cx: &App) -> String {
        let s = shell.read(cx);
        let e = ed.read(cx);
        let field = e.title_edit();
        let phase = match field {
            None => "closed",
            Some(f) if f.renaming() => "Renaming",
            Some(_) => "Editing",
        };
        let focus = if w.focused(cx).is_none() {
            "none"
        } else if field.is_some_and(|f| f.input().read(cx).is_focused(w)) {
            "title"
        } else if s.tree_input.read(cx).is_focused(w) {
            "tree input"
        } else if s.tree_dialog_focus.handle.is_focused(w) {
            "tree dialog"
        } else if s.tree.as_ref().is_some_and(|t| t.focus.is_focused(w)) {
            "tree"
        } else if s.focus.is_focused(w) {
            "shell"
        } else if let Some(active) = s.editor() {
            let note = active.read(cx);
            if note.focus.is_focused(w) {
                "page"
            } else if note.modes.source_focus.as_ref().is_some_and(|f| f.is_focused(w)) {
                "source"
            } else if note.find_bar_focused(w, cx) {
                "find"
            } else {
                "other"
            }
        } else {
            "other"
        };
        format!(
            "{at}: page={:?} listed={} line={:?} phase={phase} title={:?} focus={focus}/{:?} active={:?} modal={:?} page_toast={:?} window_toast={:?} asked={:?} busy={} source_pending={}",
            e.written_text(), field.is_some_and(|f| f.listed()), field.and_then(|f| f.line()),
            field.map(|f| f.text()), w.focused(cx), s.active_path().and_then(|p| p.file_name()),
            s.top_l3_modal(cx), e.img_insert.toast, s.toast.as_ref().map(|t| &t.message),
            field.map(|f| f.asked_for_test()), s.tree_ops_busy(), e.modes.source_pending(),
        )
    }

    /// Answers the question about links, if it is asked; `typed` goes into the source pane of `ed`
    /// while the files are being written.
    fn answer_links(vcx: &mut VisualTestContext, shell: &Entity<Shell>, ed: &Entity<Editor>, typed: Option<&str>, at: &str) {
        use gpui::EntityInputHandler as _;
        draw_title_frame(vcx);
        let asked = vcx.update(|_, cx| {
            matches!(shell.read(cx).tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. }))
        });
        assert!(asked || typed.is_none(), "{}: expected link question",
            vcx.update(|w, cx| sequence_state(at, shell, ed, w, cx)));
        if !asked {
            return;
        }
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.submit_tree_dialog(w, cx));
            if let Some(typed) = typed {
                let src = ed.read(cx).modes.source.clone().unwrap_or_else(|| {
                    panic!("{}: missing split source pane", sequence_state(at, shell, ed, w, cx))
                });
                src.update(cx, |s, cx| s.replace_text_in_range(None, typed, w, cx));
            }
        });
        draw_title_frame(vcx);
    }

    /// Clicks into the title being typed on `ed`. Its page is brought to the front only when
    /// another note is there: opening it again takes the keyboard out of the field, which hands
    /// the title in.
    fn click_title(vcx: &mut VisualTestContext, shell: &Entity<Shell>, ed: &Entity<Editor>, case: &str) {
        let in_front = vcx.update(|_, cx| shell.read(cx).editor() == Some(ed));
        if !in_front {
            let page = vcx.update(|_, cx| ed.read(cx).file.clone());
            show_note(vcx, shell, &page);
        }
        let field = vcx.update(|w, cx| {
            ed.read(cx).title_edit().and_then(|te| te.input().read(cx).bounds_for_script())
                .unwrap_or_else(|| panic!("{}: no painted title", sequence_state(case, shell, ed, w, cx)))
        });
        vcx.simulate_click(field.center(), Modifiers::default());
        vcx.update(|w, cx| {
            let input = ed.read(cx).title_edit().map(|te| te.input().read(cx));
            assert!(
                input.is_some_and(|i| i.is_focused(w)),
                "{}: click at {:?} missed title, field {:?}",
                sequence_state(case, shell, ed, w, cx), field.center(), input.and_then(|i| i.bounds_for_script()),
            );
        });
    }

    /// The rows of `title-rename-sequences.tsv` in real windows, the source pane beside the page.
    /// The core runs the same rows on its own.
    #[test]
    fn a_title_sequence_in_a_window_leaves_every_text_as_written_by_hand() {
        let _guard = crate::treedialogs::tree_write_test_guard();
        let two_cases = {
            let dir = marklore_core::paths::canonical_temp_dir()
                .join(format!("marklore-title-letter-case-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let _cleanup = RemoveDirOnDrop(dir.clone());
            std::fs::write(dir.join("New.md"), "").unwrap();
            !dir.join("new.md").exists()
        };
        let rows = include_str!("../../../marklore-core/tests/fixtures/rules/title-rename-sequences.tsv");
        let mut cases: Vec<(&str, Vec<[&str; 5]>)> = Vec::new();
        for row in rows.lines().skip(1) {
            let cells: Vec<&str> = row.split('\t').collect();
            let [case, action, on, with, field, after] = cells[..] else { panic!("{row}") };
            if cases.last().is_none_or(|(name, _)| *name != case) {
                cases.push((case, Vec::new()));
            }
            cases.last_mut().unwrap().1.push([action, on, with, field, after]);
        }
        // What a window keeps per thread goes by numbers that begin anew in every test app.
        let failed: Vec<String> = cases
            .iter()
            .filter_map(|(case, rows)| {
                if *case == "letter-case" && !two_cases {
                    eprintln!("{case}: not run, `New.md` and `new.md` are one file here");
                    return None;
                }
                // Keep the state before the step even if a helper panics or a failed
                // identity check clears the request before the assertion runs.
                let mut before = format!("{case}: files");
                let result = std::thread::scope(|s| {
                    s.spawn(|| {
                        let mut split = crate::settings::current();
                        split.edit_split = true;
                        crate::settings::set(split);
                        run_title_sequence(case, rows, &mut before);
                    })
                    .join()
                });
                result.err().map(|error| {
                    let why = error.downcast_ref::<String>().map(String::as_str)
                        .or_else(|| error.downcast_ref::<&str>().copied()).unwrap_or("panic");
                    format!("{before}, failure={why}")
                })
            })
            .collect();
        assert!(failed.is_empty(), "{failed:?}");
    }

    fn run_title_sequence(case: &str, rows: &[[&str; 5]], before_step: &mut String) {
        /// Each file's name, its text, and whether that text is still unsaved in an open note.
        fn wanted(after: &str) -> Vec<(&str, String, bool)> {
            after
                .split('|')
                .map(|file| {
                    let (name, text) = file.split_once('=').unwrap();
                    (name.trim_start_matches('*'), text.replace("\\n", "\n"), name.starts_with('*'))
                })
                .collect()
        }
        let ([_, _, _, _, files], rows) = rows.split_first().expect("the files of the case");
        let mut want = wanted(files);
        let files: Vec<(&str, &str)> = want.iter().map(|(name, text, _)| (*name, text.as_str())).collect();
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, &format!("sequence-{case}"), &files, true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        let mut previous = vcx.update(|w, cx| {
            w.set_script_active(true);
            sequence_state("before", &shell, &ed, w, cx)
        });
        let page = root.join("_目录.md");
        let mut blocked = None;
        let mut during: Option<&str> = None;
        for &[action, on, with, field, after] in rows {
            let at = format!("{case}: {action} {on} {with}");
            *before_step = format!("{at}: {previous}");
            match action {
                "block" => {
                    let path = root.join(on);
                    let before = std::fs::read(&path).unwrap();
                    let copy = marklore_core::backups::backup_path(&crate::backups_dir(), &path, &before);
                    std::fs::create_dir_all(&copy).unwrap();
                    blocked = Some(RemoveDirOnDrop(copy));
                }
                "unblock" => drop(blocked.take().expect("a blocked copy")),
                "type" => {
                    let note = show_note(vcx, &shell, &root.join(on));
                    press_in_source(vcx, &note, "ctrl-end left");
                    vcx.simulate_input(with);
                    // The page beside it takes the text over once typing has stopped.
                    vcx.executor().advance_clock(crate::source::SYNC_DELAY);
                    draw_title_frame(vcx);
                }
                "save" => {
                    show_note(vcx, &shell, &root.join(on));
                    vcx.update(|w, cx| shell.update(cx, |s, cx| s.save_active(w, cx)));
                    draw_title_frame(vcx);
                }
                "during" => {
                    let (old, new) = with.split_once("=>").unwrap();
                    let note = show_note(vcx, &shell, &root.join(on));
                    let text = vcx.update(|_, cx| note.read(cx).written_text());
                    let start = text[..text.find(old).unwrap()].chars().count();
                    press_in_source(vcx, &note, "ctrl-home");
                    for _ in 0..start {
                        vcx.simulate_keystrokes("right");
                    }
                    for _ in old.chars() {
                        vcx.simulate_keystrokes("shift-right");
                    }
                    during = Some(new);
                }
                "rename" => {
                    show_note(vcx, &shell, &page);
                    type_title_text(vcx, &ed, on, with);
                    vcx.simulate_keystrokes("enter");
                    answer_links(vcx, &shell, &ed, during.take(), &at);
                }
                "retry" => {
                    click_title(vcx, &shell, &ed, &at);
                    vcx.simulate_keystrokes("ctrl-a");
                    vcx.simulate_input(with);
                    vcx.simulate_keystrokes("enter");
                    answer_links(vcx, &shell, &ed, None, &at);
                }
                "tree-rename" => {
                    vcx.update(|w, cx| {
                        shell.update(cx, |s, cx| {
                            let kind = crate::treedialogs::NamePromptKind::Rename { old_name: on.to_string(), is_dir: false };
                            s.open_name_prompt(kind, root.clone(), on, w, cx);
                            s.tree_input.clone().update(cx, |f, cx| f.set_text(with, cx));
                            s.submit_tree_dialog(w, cx);
                        });
                    });
                    answer_links(vcx, &shell, &ed, None, &at);
                }
                "escape" => {
                    click_title(vcx, &shell, &ed, &at);
                    vcx.simulate_keystrokes("escape");
                    draw_title_frame(vcx);
                }
                "undo" if on == "tree" => {
                    assert!(vcx.update(|w, cx| shell.update(cx, |s, cx| s.perform_undo_move(w, cx))),
                        "{}: undo refused", vcx.update(|w, cx| sequence_state(&at, &shell, &ed, w, cx)));
                    draw_title_frame(vcx);
                }
                "undo" | "undo-text" => {
                    show_note(vcx, &shell, &page);
                    vcx.update(|w, cx| {
                        let e = ed.read(cx);
                        let source = on == "source";
                        let focus = if source { e.modes.source_focus.clone().expect("source focus") } else { e.focus.clone() };
                        w.focus(&focus, cx);
                    });
                    vcx.dispatch_action(crate::editor::Undo);
                    draw_title_frame(vcx);
                }
                _ => panic!("{}: unknown action", vcx.update(|w, cx| sequence_state(&at, &shell, &ed, w, cx))),
            }
            if after != "=" {
                want = wanted(after);
            }
            let mut names: Vec<String> = std::fs::read_dir(&root)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|name| name.ends_with(".md"))
                .collect();
            names.sort();
            let mut listed: Vec<&str> = want.iter().map(|(name, ..)| *name).collect();
            listed.sort();
            previous = vcx.update(|w, cx| {
                let state = || sequence_state(&at, &shell, &ed, w, cx);
                assert!(names == listed, "{}: files {names:?}, expected {listed:?}", state());
                if field != "-" {
                    assert!(ed.read(cx).title_edit().is_some() == (field == "open"), "{}: expected {field}", state());
                }
                let s = shell.read(cx);
                for (name, text, unsaved) in &want {
                    let open = s
                        .tabs
                        .iter()
                        .filter_map(|t| t.editor())
                        .find(|e| e.read(cx).file.file_name().is_some_and(|n| n == *name));
                    assert!(open.is_some() || !*unsaved, "{}: no tab for {name}", state());
                    if let Some(open) = open {
                        let actual = open.read(cx).written_text();
                        assert!(actual == *text, "{}: {name} in tab {actual:?}, expected {text:?}", state());
                    }
                    if !*unsaved {
                        let actual = std::fs::read_to_string(root.join(name))
                            .unwrap_or_else(|err| panic!("{}: reading {name}: {err:?}", state()));
                        assert!(actual == *text, "{}: {name} on disk {actual:?}, expected {text:?}", state());
                    }
                }
                sequence_state("before", &shell, &ed, w, cx)
            });
        }
        assert!(during.is_none(), "{}: nothing was typed during a rename",
            vcx.update(|w, cx| sequence_state(&format!("{case}: end"), &shell, &ed, w, cx)));
    }

    #[test]
    fn rare7_closing_tab_waits_for_inflight_save() {
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "rare7-inflight-save", &[
            ("_目录.md", "- [Alpha](Alpha.md)\n"),
            ("Alpha.md", "# Alpha\n\nbody\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root.clone());
        let note = root.join("Alpha.md");
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_paths(vec![note.clone()], w, cx)));
        draw_title_frame(vcx);
        let note_ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().unwrap());
        vcx.update(|w, cx| {
            note_ed.update(cx, |e, cx| {
                e.set_mode(Mode::Edit, w, cx);
                e.move_to(marklore_core::edit::Caret { path: marklore_core::edit::TextPath::top(1), at: 4 }, false, cx);
                e.paste_text(" edited", cx);
            });
            let _ = ed;
            shell.update(cx, |s, cx| {
                s.save_active(w, cx);
                note_ed.update(cx, |e, cx| e.undo(&crate::editor::Undo, w, cx));
                assert!(!note_ed.read(cx).has_changes(), "undo returned to old baseline before save finished");
                let ix = s.index_of(note_ed.entity_id()).unwrap();
                s.close(ix, w, cx);
                assert!(s.index_of(note_ed.entity_id()).is_some(), "tab must wait for in-flight save");
                assert!(
                    s.toast.as_ref().is_some_and(|t| t.message.contains(marklore_core::i18n::t("文件正在保存，请完成后再关闭")))
                );
            });
        });
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(note_ed.read(cx).is_dirty(), "undone text differs from just-saved text");
            shell.update(cx, |s, cx| {
                let ix = s.index_of(note_ed.entity_id()).unwrap();
                s.close(ix, w, cx);
                assert!(s.pending.is_some(), "closing now asks about the unsaved undo");
            });
        });
    }

    #[test]
    fn title_matching_existing_label_after_child_vanishes_is_nothing_and_closes() {
        for close_tab in [false, true] {
            let mut cx = TestAppContext::single();
            let (root, shell, ed, vcx) = open_index_shell(&mut cx, &format!("nothing-close-{close_tab}"), &[
                ("_目录.md", "- [OldLabel](Alpha.md)\n"),
                ("Alpha.md", "# RealHeading\n"),
            ], true);
            let _cleanup = RemoveDirOnDrop(root.clone());
            type_title_text(vcx, &ed, "RealHeading", "OldLabel");
            std::fs::remove_file(root.join("Alpha.md")).unwrap();
            vcx.update(|_, cx| ed.update(cx, |e, _| {
                if let Some(ix) = &mut e.index_view {
                    ix.invalidate_folder();
                }
            }));
            draw_title_frame(vcx);
            vcx.update(|w, cx| {
                let e = ed.read(cx);
                assert_eq!(e.unfinished_index_title(), None);
                assert!(!e.has_unfinished_index_title());
                assert!(!e.has_changes());
                let id = ed.entity_id();
                shell.update(cx, |s, cx| {
                    if close_tab {
                        s.close(0, w, cx);
                    } else {
                        s.enqueue_save_editor(id, false, crate::treedialogs::SaveAfter::None, w, cx);
                    }
                });
            });
            draw_title_frame(vcx);
            vcx.update(|_, cx| {
                assert!(ed.read(cx).title_edit().is_none());
                if close_tab {
                    assert!(shell.read(cx).index_of(ed.entity_id()).is_none());
                }
            });
        }
    }

    #[test]
    fn escape_gives_up_unlisted_title_from_non_index_body_and_source_mode() {
        // Non-index page body after external rename.
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "esc-non-index", &[
            ("_目录.md", "- [Note000](n000.md)\n- [Note001](n001.md)\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root);
        let file = vcx.update(|_, cx| shell.read(cx).tabs[0].path.clone());
        let renamed = file.with_file_name("notes.md");
        type_title(vcx, &ed, "Note001");
        std::fs::rename(&file, &renamed).unwrap();
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            s.on_disk_batch(
                crate::watch::Batch { renames: vec![(file.clone(), renamed.clone())], ..Default::default() },
                w,
                cx,
            );
        }));
        vcx.executor().advance_clock(crate::extsync::RENAME_HOLD);
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            assert!(!ed.read(cx).is_index_view());
            let page = ed.read(cx).focus.clone();
            w.focus(&page, cx);
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx));
        });
        vcx.update(|_, cx| assert!(ed.read(cx).title_edit().is_none()));

        // Split-mode Source pane with an unlisted typed title.
        struct RestoreSettingsOnDrop(crate::settings::Settings);
        impl Drop for RestoreSettingsOnDrop {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let prev = crate::settings::current();
        let _restore_settings = RestoreSettingsOnDrop(prev.clone());
        let mut split = prev;
        split.edit_split = true;
        crate::settings::set(split);
        let mut cx = TestAppContext::single();
        let (root, _shell, ed, vcx) = open_index_shell(&mut cx, "esc-split-source", &[
            ("_目录.md", "- [Note000](n000.md)\n- [Note001](n001.md)\n"),
        ], true);
        let _cleanup = RemoveDirOnDrop(root);
        type_title(vcx, &ed, "Note001");
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            super::super::actions::apply_index_text_direct(e, "- [Note000](n000.md)\n".into(), None, cx);
        }));
        draw_title_frame(vcx);
        vcx.update(|w, cx| {
            let src = ed.read(cx).modes.source_focus.clone().expect("source focus");
            w.focus(&src, cx);
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx));
            assert!(ed.read(cx).title_edit().is_none());
            assert!(src.is_focused(w));
        });
    }

    #[test]
    fn save_as_returns_to_the_same_real_note_title_after_a_frame() {
        let mut cx = TestAppContext::single();
        let page = "- [Alpha](Alpha.md)\n";
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "title-focus", &[
            ("_目录.md", page), ("Alpha.md", "# Alpha\n"), ("Taken.md", "keep\n"),
        ], true);
        vcx.update(|w, _| w.set_script_active(true));
        type_title_text(vcx, &ed, "Alpha", "Beta");
        draw_title_frame(vcx);
        let field = vcx.update(|_, cx| ed.read(cx).title_edit().unwrap().input().entity_id());
        let copy = root.join("Copy.md");
        let original = root.join("_目录.md");
        for choice in [Some(copy.clone()), None, Some(root.join("Taken.md")), Some(original.clone())] {
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.save_as_dialog(0, None, w, cx)));
            vcx.simulate_new_path_selection(|_| choice.clone());
            draw_title_frame(vcx);
            vcx.update(|w, cx| {
                let e = ed.read(cx);
                let f = e.title_edit().expect("still editing the original title");
                assert_eq!(f.input().entity_id(), field);
                assert!(f.input().read(cx).is_focused(w));
                assert_eq!(f.text(), "Beta");
                assert!(!f.renaming());
                assert_eq!(e.written_text(), page);
                assert!(!shell.read(cx).tree_ops_busy());
                if choice.as_deref() == Some(root.join("Taken.md").as_path()) {
                    let why = marklore_core::i18n::tf!("“{name}”已存在，未保存", name => "Taken.md");
                    assert_eq!(shell.read(cx).toast.as_ref().unwrap().message, marklore_core::i18n::tf!("保存失败：{}", why));
                }
            });
            assert_eq!(std::fs::read_to_string(&copy).unwrap(), page);
            assert_eq!(std::fs::read_to_string(&original).unwrap(), page);
            assert_eq!(std::fs::read_to_string(root.join("Taken.md")).unwrap(), "keep\n");
            assert_eq!(std::fs::read_to_string(root.join("Alpha.md")).unwrap(), "# Alpha\n");
            assert!(!root.join("Beta.md").exists());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_title_and_a_move_wait_for_their_own_link_answers() {
        use crate::treedialogs::{AskLinksKind, TreeDialog, TreeOpJob};
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(&mut cx, "two-answers", &[
            ("_目录.md", "- [Alpha](Alpha.md)\n"), ("Alpha.md", "# Alpha\n"),
            ("Move.md", "# Move\n"), ("Dest/Page.md", "# Page\n"),
            ("Link.md", "[one](Alpha.md)\n[two](Move.md)\n"),
        ], true);
        // The library in the spelling the app gives every folder it opens.
        let library = root.canonicalize().unwrap();
        vcx.update(|_, cx| shell.update(cx, |s, _| {
            let tree = s.tree.as_mut().unwrap();
            tree.roots = tree.roots.clone().canonicalized();
        }));
        type_title_text(vcx, &ed, "Alpha", "Beta");
        vcx.update(|w, cx| {
            let id = ed.entity_id();
            shell.update(cx, |s, cx| {
                // The first worker cannot apply until this update and both deferred
                // requests have run. Verify the rename was already waiting then.
                s.enqueue_tree_op(TreeOpJob::AiWrite {
                    write: Box::new(move |_| Box::new(move |s, _, _| assert!(s.tree_queue.needs_editor(id)))),
                }, w, cx);
            });
            ed.update(cx, |e, cx| assert_eq!(take_title(e, false, w, cx), TitleHandIn::Queued));
            let shell = shell.clone();
            let from = library.join("Move.md");
            let to = library.join("Dest");
            w.defer(cx, move |w, cx| shell.update(cx, |s, cx| s.confirm_move(&from, &to, w, cx)));
        });
        for expected in [AskLinksKind::Rename, AskLinksKind::Move] {
            draw_title_frame(vcx);
            vcx.update(|w, cx| shell.update(cx, |s, cx| {
                assert!(s.tree_ops_busy());
                assert!(matches!(&s.tree_dialog, Some(TreeDialog::AskLinks { kind, .. }) if *kind == expected));
                if expected == AskLinksKind::Move {
                    assert!(ed.read(cx).title_edit().is_none());
                    assert!(root.join("Beta.md").exists());
                }
                s.submit_tree_dialog(w, cx);
            }));
        }
        draw_title_frame(vcx);
        assert!(root.join("Dest/Move.md").exists());
        assert!(!root.join("Move.md").exists());
        assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), "- [Beta](Beta.md)\n");
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            assert!(!s.tree_ops_busy() && s.tree_dialog.is_none());
            s.close(0, w, cx);
            assert!(s.index_of(ed.entity_id()).is_none());
        }));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_as_and_external_rename_keep_the_typed_title() {
        const INITIAL: &str = "- [Note000](n000.md)\n- [Note001](n001.md)\n";
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) =
            open_index_shell(&mut cx, "save-as-ext-rename", &[("_目录.md", INITIAL)], true);
        // Paths in the spelling the tab holds.
        let file = vcx.update(|_, cx| shell.read(cx).tabs[0].path.clone());
        let copy = file.with_file_name("copy.md");
        let renamed = file.with_file_name("notes.md");

        // Save As while a listed title is open writes the written text to copy.md and keeps the original tab.
        type_title(vcx, &ed, "Note001");
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.enqueue_save_as_to(0, &copy, None, None, window, cx)));
        vcx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), INITIAL);
        vcx.update(|_, cx| {
            assert_eq!(shell.read(cx).tabs[0].path, file);
            assert_eq!(typed_title(ed.read(cx)), Some(("Typed".to_string(), true)));
        });

        // Save As while an unlisted title is open also leaves the tab and draft intact.
        let copy2 = file.with_file_name("copy2.md");
        reload_via_conflict_bar(vcx, &shell, &ed, &file, "- [Note000](n000.md)\n");
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.enqueue_save_as_to(0, &copy2, None, None, window, cx)));
        vcx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&copy2).unwrap(), "- [Note000](n000.md)\n");
        vcx.update(|_, cx| {
            assert_eq!(shell.read(cx).tabs[0].path, file);
            assert_eq!(typed_title(ed.read(cx)), Some(("Typed".to_string(), false)));
        });

        // An external rename to a non-index file drops index_view but keeps the typed title within reach.
        std::fs::rename(&file, &renamed).unwrap();
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.on_disk_batch(
                    crate::watch::Batch { renames: vec![(file.clone(), renamed.clone())], ..Default::default() },
                    window,
                    cx,
                );
            });
        });
        vcx.executor().advance_clock(crate::extsync::RENAME_HOLD);
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                assert_eq!(e.file, renamed);
                assert!(e.index_view.is_none());
                assert_eq!(typed_title(e), Some(("Typed".to_string(), false)));
                assert!(e.render_unlisted_title(cx).is_some());
                assert!(e.has_changes());
                super::super::actions::cancel_index_title_edit(e, true, window, cx);
                assert!(e.title_edit().is_none());
            });
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn opening_and_leaving_with_equivalent_whitespace_changes_nothing() {
        const TEXT: &str = "- [ A ](https://x)\n- [A B](https://y)\n";
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) =
            open_index_shell(&mut cx, "no-change-ws", &[("_目录.md", TEXT)], false);
        let file = root.join("_目录.md");
        vcx.update(|_, cx| assert_eq!(entry(ed.read(cx), "A").title, "A"));
        // Opening "[ A ]" and leaving without typing changes nothing and holds nothing.
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let id = entry(e, "A").ix_id.clone();
                e.index_view.as_mut().unwrap().focused_ix_id = Some(id);
                super::super::actions::start_focused_title_edit(e, window, cx);
                assert_eq!(take_title(e, false, window, cx), TitleHandIn::Nothing);
                assert_eq!(e.written_text(), TEXT);
                assert!(!e.has_changes());
            });
        });
        // Even if the entry disappears while untouched, nothing is held.
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let id = entry(e, "A").ix_id.clone();
                e.index_view.as_mut().unwrap().focused_ix_id = Some(id);
                super::super::actions::start_focused_title_edit(e, window, cx);
            });
        });
        std::fs::write(&file, "- [A B](https://y)\n").unwrap();
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.refresh_active_disk(window, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(!shell.read(cx).disk.conflicts.contains_key(&ed.entity_id()));
            assert!(ed.read(cx).modal_dialog.is_none());
            assert_eq!(ed.read(cx).written_text(), "- [A B](https://y)\n");
            assert!(ed.read(cx).title_edit().is_none());
            assert!(!ed.read(cx).has_changes());
        });
        // Typing "A  B" for "A B" folds to the same writable title: no change, not held.
        type_title_text(vcx, &ed, "A B", "A  B");
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                assert!(!e.has_changes());
                assert_eq!(take_title(e, false, window, cx), TitleHandIn::Nothing);
                assert_eq!(e.written_text(), "- [A B](https://y)\n");
            });
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn background_tab_whose_folder_finishes_loading_blocks_window_close() {
        let mut cx = TestAppContext::single();
        let (root, shell, ed, vcx) = open_index_shell(
            &mut cx,
            "bg-tab-load",
            &[
                ("_目录.md", "- [Alpha](Alpha.md)\n"),
                ("Alpha.md", "# Alpha\n"),
                ("other.md", "# Other\n"),
            ],
            true,
        );
        // Simulate the folder still refreshing while the user types "Beta" on Alpha.
        vcx.update(|_, cx| {
            ed.update(cx, |e, _| {
                if let Some(f) = e.index_view.as_mut().and_then(|ix| ix.folder.as_mut()) {
                    f.status = LoadStatus::Loading;
                }
            });
        });
        // In one update: a frame in between would read the folder again.
        vcx.update(|w, cx| type_title_text_in_update(&ed, "Alpha", "Beta", w, cx));
        vcx.run_until_parked();
        // Open other.md in a second tab and switch to it; the title stays held on tab 0.
        let other = root.join("other.md");
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                let ed2 = s.make_editor(other.clone(), "# Other\n".into(), Some(root.clone()), cx);
                let ix = s.insert_tab(other, ed2, false, cx);
                s.activate(ix, window, cx);
            });
        });
        vcx.run_until_parked();
        // An invalidation can leave the background tab idle until its next draw.
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.index_view.as_mut().unwrap().folder.as_mut().unwrap().status = LoadStatus::Idle;
            assert_eq!(take_title(e, false, window, cx), TitleHandIn::Held);
            assert_eq!(e.note_text(), "- [Alpha](Alpha.md)\n");
        }));
        // Now tab 0's folder finishes loading with Alpha.md ready.
        vcx.update(|_, cx| {
            ed.update(cx, |e, _| {
                if let Some(f) = e.index_view.as_mut().and_then(|ix| ix.folder.as_mut()) {
                    f.status = LoadStatus::Ready;
                }
                assert!(e.has_changes());
                assert_eq!(
                    e.unfinished_index_title(),
                    Some(super::super::UnfinishedTitle::WillRename)
                );
            });
        });
        // Closing the window must see tab 0's background title and queue its rename instead of closing.
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                assert!(!s.request_window_close(window, cx));
                assert!(
                    s.toast
                        .as_ref()
                        .is_some_and(|t| t.message.contains(marklore_core::i18n::t("文件正在保存，请完成后再关闭")))
                );
            });
        });
        vcx.run_until_parked();
        assert!(root.join("Beta.md").exists());
        assert_eq!(std::fs::read_to_string(root.join("_目录.md")).unwrap(), "- [Beta](Beta.md)\n");
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.title_edit().is_none());
            assert_eq!(e.written_text(), "- [Beta](Beta.md)\n");
            assert!(!e.has_changes());
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn program_edit_follows_one_of_two_identical_entries_by_change() {
        use gpui::EntityInputHandler as _;
        const TEXT: &str = "- [Same](x.md)\n- [Same](x.md)\n";
        let mut cx = TestAppContext::single();
        let (root, _shell, ed, vcx) =
            open_index_shell(&mut cx, "identical-program-edit", &[("_目录.md", TEXT)], false);
        let input = vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let id = {
                    let row = entries(e)[1];
                    assert_eq!(row.entry_index, Some(1));
                    row.ix_id.clone()
                };
                e.index_view.as_mut().unwrap().focused_ix_id = Some(id);
                super::super::actions::start_focused_title_edit(e, window, cx);
                e.title_edit().expect("a title being typed").input().clone()
            })
        });
        vcx.update(|window, cx| input.update(cx, |inp, cx| inp.replace_text_in_range(None, "Typed", window, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                let text = e.written_text();
                let edit = marklore_core::index_list::insert_entry(
                    &text,
                    "Extra",
                    "Extra.md",
                    Some(0),
                    marklore_core::index_list::Place::Before,
                )
                .expect("insert above first entry");
                let focus_line = edit.line;
                assert!(super::super::actions::apply_index_edit(e, edit, focus_line, None, cx));
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                assert_eq!(typed_title(e), Some(("Typed".to_string(), true)));
                assert_eq!(e.title_edit().unwrap().current_entry(), Some(2));
                assert!(e.title_edit().unwrap().is_in_row(&entries(e)[2].ix_id));
                assert_eq!(take_title(e, false, window, cx), TitleHandIn::Written);
                assert_eq!(
                    e.written_text(),
                    "- [Extra](Extra.md)\n- [Same](x.md)\n- [Typed](x.md)\n"
                );
            });
        });
        let _ = std::fs::remove_dir_all(&root);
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
                let input = e.title_edit().expect("a title being typed").input().clone();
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
                let input = e.title_edit().expect("still being typed").input();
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

    /// The index page of a library whose `Outer` holds `Leaf` and `Inner`, and
    /// `Inner` more pages than the window shows.
    fn open_nested<'a>(cx: &'a mut TestAppContext, name: &str, mode: Mode) -> (TempDir, Entity<Editor>, &'a mut VisualTestContext) {
        let mut text = String::from("- [Outer](Outer.md)\n  - [Leaf](Leaf.md)\n  - [Inner](Inner.md)\n");
        for n in 0..40 {
            text.push_str(&format!("    - [Deep{n:02}](Deep{n:02}.md)\n"));
        }
        text.push_str("- [After](After.md)\n");
        let dir = library(name, &[("_目录.md", text.as_str())]);
        let (ed, vcx) = open_index(cx, dir.0.join("_目录.md"), text, IndexViewState::new(), mode);
        vcx.simulate_resize(size(px(900.0), px(700.0)));
        // Past the threshold every folder starts closed: open `Outer`, then `Inner`.
        fold(&ed, vcx, "Outer", false);
        fold(&ed, vcx, "Inner", false);
        (dir, ed, vcx)
    }

    /// The band's own button turns with the only open folder; the rows between them stay.
    #[test]
    fn folding_the_only_open_folder_keeps_the_scroll_place() {
        let pages = |from: usize| -> String { (from..from + 40).map(|n| format!("- [P{n:02}](P{n:02}.md)\n")).collect() };
        let children: String = (0..8).map(|n| format!("  - [C{n}](C{n}.md)\n")).collect();
        let text = format!("{}- [Group](Group.md)\n{children}{}", pages(0), pages(40));
        let dir = library("fold-scroll-place", &[("_目录.md", text.as_str())]);
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_library(&mut cx, &dir);
        fold(&ed, vcx, "Group", true);
        let any_open = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let slots = &ed.read(cx).index_view.as_ref().unwrap().slots;
                slots.iter().any(|s| matches!(s, IndexSlot::RunHeader { any_open: true, .. }))
            })
        };
        let place = ListOffset { item_ix: 35, offset_in_item: px(5.0) };
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(place);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        for closed in [false, true] {
            fold(&ed, vcx, "Group", closed);
            assert_eq!(any_open(vcx), !closed);
            let top = vcx.update(|_, cx| ed.read(cx).list.logical_scroll_top());
            assert_eq!((top.item_ix, top.offset_in_item), (place.item_ix, place.offset_in_item), "closed: {closed}");
        }
    }

    /// The middle of the line of the folder `title`, and the middle of the row `row`.
    fn on_line(ed: &Entity<Editor>, vcx: &mut VisualTestContext, title: &str, row: &str) -> Point<Pixels> {
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let bounds = e.index_view.as_ref().unwrap().shot_bounds.borrow();
            let line = bounds.rails.get(&entry(e, title).fold_key).expect("the line is painted");
            let row = bounds.rows.get(&entry(e, row).ix_id).expect("the row is painted");
            point(line.center().x, row.center().y)
        })
    }

    /// The folder whose line is lit once the pointer is at `at`.
    fn lit_at(ed: &Entity<Editor>, vcx: &mut VisualTestContext, at: Point<Pixels>) -> Option<String> {
        vcx.simulate_mouse_move(at, None, Modifiers::default());
        vcx.run_until_parked();
        lit(ed, vcx)
    }

    fn lit(ed: &Entity<Editor>, vcx: &mut VisualTestContext) -> Option<String> {
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let key = e.index_view.as_ref().unwrap().guides.drawn_key()?;
            Some(entries(e).into_iter().find(|row| row.fold_key == key).expect("a row of the page").title.clone())
        })
    }

    #[test]
    fn a_line_stays_lit_along_its_rows_through_a_key_and_the_wheel() {
        let mut cx = TestAppContext::single();
        let (_dir, ed, vcx) = open_nested(&mut cx, "guide-along", Mode::Read);
        let from = on_line(&ed, vcx, "Outer", "Leaf");
        let to = on_line(&ed, vcx, "Outer", "Deep05");
        let mut at = from;
        while at.y < to.y {
            assert_eq!(lit_at(&ed, vcx, at).as_deref(), Some("Outer"), "{at:?}, from {from:?} to {to:?}");
            if at.y > from.y + (to.y - from.y) / 2.0 {
                vcx.simulate_keystrokes("ctrl-f9");
                assert_eq!(lit(&ed, vcx).as_deref(), Some("Outer"), "after a key at {at:?}");
            }
            at.y += px(5.0);
        }
        let top = |vcx: &mut VisualTestContext| vcx.update(|_, cx| ed.read(cx).list.logical_scroll_top().item_ix);
        let before = top(vcx);
        vcx.simulate_event(ScrollEvent {
            position: at,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-300.0))),
            ..Default::default()
        });
        vcx.run_until_parked();
        assert!(top(vcx) > before, "the wheel scrolls the page");
        assert_eq!(lit(&ed, vcx).as_deref(), Some("Outer"), "after the wheel");
        at.x -= px(30.0);
        assert_eq!(lit_at(&ed, vcx, at), None);
    }

    #[test]
    fn a_line_answers_the_pointer_as_wide_as_one_in_a_note() {
        let mut cx = TestAppContext::single();
        let (_dir, ed, vcx) = open_nested(&mut cx, "guide-width", Mode::Read);
        let beside = |at: Point<Pixels>, dx: f32| point(at.x + px(dx), at.y);
        let outer = on_line(&ed, vcx, "Outer", "Leaf");
        let inner = on_line(&ed, vcx, "Inner", "Deep02");
        assert_eq!(lit_at(&ed, vcx, beside(outer, -10.0)).as_deref(), Some("Outer"));
        assert_eq!(lit_at(&ed, vcx, beside(outer, -13.0)), None);
        assert_eq!(lit_at(&ed, vcx, beside(outer, 10.0)).as_deref(), Some("Outer"));
        assert_eq!(lit_at(&ed, vcx, beside(outer, 13.0)), None);
        assert_eq!(lit_at(&ed, vcx, beside(inner, 10.0)).as_deref(), Some("Inner"));
        assert_eq!(lit_at(&ed, vcx, beside(inner, 13.0)), None);

        // Both lines reach the points between them: the inner one has them.
        let outer = on_line(&ed, vcx, "Outer", "Deep02");
        assert!(inner.x - outer.x < px(crate::foldguide::HALF_HIT * 2.0));
        assert_eq!(lit_at(&ed, vcx, beside(inner, -10.0)).as_deref(), Some("Inner"));
        assert_eq!(lit_at(&ed, vcx, outer).as_deref(), Some("Outer"));
    }

    #[test]
    fn a_press_on_a_line_folds_its_folder_and_one_on_a_triangle_its_own() {
        let mut cx = TestAppContext::single();
        let (_dir, ed, vcx) = open_nested(&mut cx, "guide-press", Mode::Edit);
        let titles = |vcx: &mut VisualTestContext| {
            rows(&ed, vcx).into_iter().map(|(title, _)| title).filter(|t| !t.starts_with("Deep")).collect::<Vec<_>>()
        };
        let closed = |vcx: &mut VisualTestContext, title: &str| vcx.update(|_, cx| entry(ed.read(cx), title).closed);

        // The triangle of `Inner` stands within reach of the line of `Outer`.
        let triangle = vcx.update(|_, cx| {
            let e = ed.read(cx);
            e.index_view.as_ref().unwrap().shot_bounds.borrow().twisties[&entry(e, "Inner").ix_id]
        });
        let line = on_line(&ed, vcx, "Outer", "Inner");
        let at = point(triangle.left() + px(2.0), triangle.center().y);
        assert!(at.x - line.x < px(crate::foldguide::HALF_HIT));
        assert_eq!(lit_at(&ed, vcx, at).as_deref(), Some("Inner"));
        vcx.simulate_click(at, Modifiers::default());
        vcx.run_until_parked();
        assert!(closed(vcx, "Inner") && !closed(vcx, "Outer"));
        fold(&ed, vcx, "Inner", false);

        let at = on_line(&ed, vcx, "Outer", "Deep02");
        lit_at(&ed, vcx, at);
        vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert_eq!(titles(vcx), ["Outer", "After"], "folded before the button comes up");
        assert!(closed(vcx, "Outer"));
        assert!(vcx.update(|_, cx| ed.read(cx).index_view.as_ref().unwrap().drag.is_none()));
        vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert_eq!(titles(vcx), ["Outer", "After"]);
        assert_eq!(lit(&ed, vcx), None, "the line is gone");
    }

    /// While a fold moves the rows no line answers the pointer: none is drawn
    /// lit, and a press where the line of `Outer` was folds nothing. Once the
    /// rows are still, it is drawn lit again beside each of its rows.
    #[test]
    fn a_line_answers_nothing_while_a_fold_moves_the_rows() {
        let mut cx = TestAppContext::single();
        let (_dir, ed, vcx) = open_nested(&mut cx, "guide-moving", Mode::Read);
        // Whether the line of `Outer` is drawn beside each of `rows`, and its triangle too.
        let drawn_beside = |vcx: &mut VisualTestContext, at: Point<Pixels>, rows: &[&str]| {
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let ix = e.index_view.as_ref().unwrap();
                let (drawn, bounds) = (ix.guides.drawn(), ix.shot_bounds.borrow());
                let outer = &entry(e, "Outer").fold_key;
                assert!(drawn.iter().any(|(key, _, triangle)| *triangle && key == outer), "the triangle of Outer");
                for title in rows {
                    let row = bounds.rows.get(&entry(e, title).ix_id).expect("the row is painted");
                    let y = row.center().y;
                    assert!(
                        drawn.iter().any(|(key, line, triangle)| {
                            !triangle && key == outer && line.top() <= y && line.bottom() >= y && line.left() <= at.x && line.right() >= at.x
                        }),
                        "the line of Outer beside {title}"
                    );
                }
            })
        };
        let at = on_line(&ed, vcx, "Outer", "Leaf");
        assert_eq!(lit_at(&ed, vcx, at).as_deref(), Some("Outer"));
        drawn_beside(vcx, at, &["Leaf", "Inner", "Deep00"]);

        vcx.update(|_, cx| cx.set_reduce_motion(false));
        fold(&ed, vcx, "Inner", true);
        let moving = |vcx: &mut VisualTestContext| vcx.update(|_, _| crate::motion::fold_has_active(ed.entity_id()));
        assert!(moving(vcx), "the fold moves");
        assert_eq!(lit(&ed, vcx), None);
        vcx.update(|w, cx| {
            w.simulate_next_frame(cx);
            w.refresh();
        });
        vcx.run_until_parked();
        assert!(moving(vcx), "the fold moves on");
        assert_eq!(lit_at(&ed, vcx, at), None);
        vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| entry(ed.read(cx), "Outer").closed), "a press where the line was");
        vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();

        let mut frames = 0;
        while moving(vcx) {
            assert!(frames < 400, "the fold did not end");
            frames += 1;
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.refresh();
            });
            vcx.run_until_parked();
        }
        assert!(vcx.update(|_, cx| entry(ed.read(cx), "Inner").closed && !entry(ed.read(cx), "Outer").closed));
        let at = on_line(&ed, vcx, "Outer", "Inner");
        assert_eq!(lit_at(&ed, vcx, at).as_deref(), Some("Outer"));
        drawn_beside(vcx, at, &["Leaf", "Inner"]);
    }

    #[test]
    fn edited_index_outlines_in_the_window() {
        use marklore_core::index_list::{self, Place};
        let table = include_str!("../../../marklore-core/tests/fixtures/rules/index-edits.tsv");
        for row in table.lines().skip(1) {
            let [before, name, action, after, parents] = row.split('\t').collect::<Vec<_>>()[..] else { panic!("{row}") };
            for eol in ["\n", "\r\n"] {
                for last in ["", eol] {
                    let page = |s: &str| s.replace('␊', eol).replace('␉', "\t") + last;
                    let text = page(before);
                    let scan = index_list::scan_index(&text);
                    let edit_names = index_list::FolderNames::new(["a.md", "b.md", "c.md", "d.md", "new.md"]);
                    let at = |n| edit_names.entry_of(&scan.entries, n).unwrap();
                    let i = at(name);
                    let edit = match action {
                        "title" => index_list::retitle_entry(&text, i, "New"),
                        "address" => index_list::relink_entry(&text, i, "new.md"),
                        "remove" => index_list::remove_entry(&text, i),
                        "insert" => index_list::insert_entry(&text, "New", "new.md", Some(i), Place::Into),
                        "in" => index_list::indent_entry(&text, i),
                        "out" => index_list::outdent_entry(&text, i),
                        "after-a" => index_list::move_entry(&text, i, at("a.md"), Place::After),
                        _ => panic!("{row}"),
                    }.unwrap();
                    let mut cx = TestAppContext::single();
                    let folder = PathBuf::from("TableFolder");
                    let (ed, vcx) = open_index(&mut cx, folder.join("SUMMARY.md"), text, view_of(&folder, Vec::new()), Mode::Edit);
                    vcx.update(|_, cx| ed.update(cx, |e, cx| {
                        assert!(super::super::actions::apply_index_edit(e, edit, None, None, cx));
                        super::super::load::sync_index_view(e, cx);
                    }));
                    vcx.run_until_parked();
                    vcx.update(|_, cx| {
                        let e = ed.read(cx);
                        assert_eq!(e.written_text(), page(after), "{row}");
                        let mut levels = vec!["-"];
                        let mut got = Vec::new();
                        for r in entries(e) {
                            levels.truncate(r.level);
                            got.push(format!("{}:{}", r.title, levels[r.level - 1]));
                            levels.push(&r.title);
                        }
                        assert_eq!(got.join(" "), parents, "{row}");
                    });
                }
            }
        }
    }

    #[test]
    fn body_rows_stand_between_the_entries_that_own_them() {
        let mut cx = TestAppContext::single();
        let folder = PathBuf::from("BodyFolder");
        let text = "- [A](a.md) tail\n  note\n  ![img](pic.png)\n  ~~~\n  cmd\n  ~~~\n  - [B](b.md)\n- [C](c.md)";
        let (ed, vcx) = open_index(&mut cx, folder.join("SUMMARY.md"), text.into(), view_of(&folder, Vec::new()), Mode::Read);
        let shown = vcx.update(|_, cx| {
            ed.read(cx).index_view.as_ref().unwrap().slots.iter().filter_map(|s| match s {
                IndexSlot::Entry(r) => Some(r.title.clone()),
                IndexSlot::Body { text, .. } => Some(text.clone()),
                _ => None,
            }).collect::<Vec<_>>()
        });
        assert_eq!(shown, ["A", " tail", "  note", "  ![img](pic.png)", "  ~~~", "  cmd", "  ~~~", "B", "C"]);
    }

    #[test]
    fn index_entries_table_round_trips_and_builds_expected_rows() {
        let table = include_str!("../../../marklore-core/tests/fixtures/rules/index-entries.tsv");
        for row in table.lines().skip(1) {
            let [what, text, entries_spec, _, _] = row.split('\t').collect::<Vec<_>>()[..] else {
                panic!("{row}");
            };
            let text = text.replace('␊', "\n").replace('␍', "\r").replace('␉', "\t").replace("<BOM>", "\u{feff}");
            let (doc, ok) = marklore_core::Document::open_index_checked(&text);
            assert!(ok, "{what}");
            assert_eq!(doc.save(), text, "{what}");
            let want: Vec<(usize, String)> = entries_spec
                .split(" | ")
                .map(|entry| {
                    let [depth, _, title] = entry.splitn(3, ':').collect::<Vec<_>>()[..] else {
                        panic!("{entry}");
                    };
                    (depth.parse::<usize>().unwrap() + 1, title.to_string())
                })
                .collect();
            let mut cx = TestAppContext::single();
            let folder = PathBuf::from("TableFolder");
            let (ed, vcx) = open_index(&mut cx, folder.join("_目录.md"), text, view_of(&folder, Vec::new()), Mode::Read);
            loop {
                let closed_rows: Vec<(String, bool, Option<PathBuf>)> = vcx.update(|_, cx| {
                    entries(ed.read(cx))
                        .into_iter()
                        .filter(|r| r.closed && r.expandable)
                        .map(|r| (r.fold_key.clone(), r.default_closed, r.child_path.clone()))
                        .collect()
                });
                if closed_rows.is_empty() {
                    break;
                }
                vcx.update(|_, cx| {
                    ed.update(cx, |e, cx| {
                        for (key, by_default, path) in closed_rows {
                            super::super::actions::set_index_fold(e, &key, by_default, false, path, cx);
                        }
                    });
                });
                vcx.run_until_parked();
            }
            let got: Vec<(usize, String)> = vcx.update(|_, cx| {
                entries(ed.read(cx)).into_iter().map(|r| (r.level, r.title.clone())).collect()
            });
            assert_eq!(got, want, "{what}");
        }
    }

    // Replacing TextPath::top(*block_ix) in slots.rs with top(0) loses the open code key.
    #[cfg(feature = "shot")]
    #[test]
    fn resizing_an_index_keeps_the_height_of_open_code_offscreen() {
        use crate::sections::tests::height_estimates::{draw_frames, offscreen_estimate, scroll_to_row};
        use marklore_core::edit::TextPath;

        let folder = PathBuf::from("Folder");
        let mut text = format!("# Index\n\n```rust\n{}```\n\n", "x\n".repeat(80));
        for n in 0..400 {
            text.push_str(&format!("- [Note{n}](n{n}.md)\n"));
        }
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_index(&mut cx, folder.join("_目录.md"), text, view_of(&folder, Vec::new()), Mode::Read);
        let path = TextPath::top(1);
        let row = vcx.update(|w, cx| {
            w.activate_window();
            ed.update(cx, |e, cx| {
                // open_index sets the mode directly. Match the Read pane's editability too.
                e.editable = e.rich_active();
                cx.notify();
                assert!(e.list.item_count() > 256);
                e.block_to_list_item(path.block).unwrap()
            })
        });
        draw_frames(vcx, 2);
        let toolbar = || crate::rawdraw::codetoolbar::shot_toolbar(Some(ed.entity_id()), &path).unwrap();
        assert!(toolbar().collapsed);
        let at = toolbar().fold_bounds.unwrap().center();
        vcx.simulate_mouse_move(at, None, Modifiers::default());
        vcx.simulate_click(at, Modifiers::default());
        draw_frames(vcx, 2);
        assert!(!toolbar().collapsed);
        scroll_to_row(vcx, &ed, 200);
        draw_frames(vcx, 2);
        vcx.simulate_resize(size(px(760.0), px(400.0)));
        draw_frames(vcx, 2);
        let hint = offscreen_estimate(vcx, &ed, row);
        scroll_to_row(vcx, &ed, row);
        draw_frames(vcx, 2);
        let drawn = vcx.update(|_, cx| f32::from(ed.read(cx).list.bounds_for_item(row).unwrap().size.height));
        assert!(!toolbar().collapsed);
        assert!((hint - drawn).abs() <= 24.0, "open index code: hint={hint} drawn={drawn}");
    }

    // With the note's hidden_footnotes in sync_index_heights the row counts nothing.
    #[cfg(feature = "shot")]
    #[test]
    fn resizing_an_index_keeps_the_height_of_a_long_footnote_offscreen() {
        use crate::sections::tests::height_estimates::{draw_frames, offscreen_estimate, scroll_to_row};

        let folder = PathBuf::from("Folder");
        let mut text = String::from("# Index\n\nText[^1].\n\n");
        for n in 0..400 {
            text.push_str(&format!("- [Note{n}](n{n}.md)\n"));
        }
        text.push_str(&format!("\n[^1]: {}\n", "word ".repeat(600).trim_end()));
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_index(&mut cx, folder.join("_目录.md"), text, view_of(&folder, Vec::new()), Mode::Read);
        let row = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.list.item_count() > 256);
            e.block_to_list_item(e.doc.blocks.len() - 1).unwrap()
        });
        draw_frames(vcx, 2);
        scroll_to_row(vcx, &ed, 200);
        draw_frames(vcx, 2);
        vcx.simulate_resize(size(px(760.0), px(400.0)));
        draw_frames(vcx, 2);
        let hint = offscreen_estimate(vcx, &ed, row);
        assert!(hint > 200.0, "long footnote: hint={hint}");
    }

    #[test]
    fn excerpt_height_estimate_agrees_with_drawn_row_in_window() {
        struct RestoreSettings(crate::settings::Settings);
        impl Drop for RestoreSettings {
            fn drop(&mut self) {
                crate::settings::set(self.0.clone());
            }
        }
        let prev = crate::settings::current();
        let _restore = RestoreSettings(prev.clone());
        let mut settings = prev;
        settings.index_excerpt = IndexExcerptMode::Below;
        settings.ui_size = 12;
        settings.column_width = crate::settings::ColumnWidth::Fixed;
        settings.wide = false;
        crate::settings::set(settings);

        let folder = PathBuf::from("Folder");
        let children: Vec<FolderChild> = ["link.md", "twelve.md", "tail.md"]
            .into_iter()
            .map(|name| FolderChild {
                name: name.into(),
                path: folder.join(name),
                directory: false,
                title: None,
                heading: None,
                excerpt: None,
                page_count: None,
            })
            .collect();
        let link_url = format!("https://example.com/{}note.md", "segment/".repeat(45));
        let twelve = "abcde文".repeat(190);
        let missing_rest = "abcde文".repeat(60);
        let text = format!(
            "# Index\n\n\
             - [LinkNote](link.md) [短标题]({link_url})\n\
             - [Twelve](twelve.md) {twelve}\n\
             - [Gone](missing.md) {missing_rest}\n\
             - [Tail](tail.md)\n"
        );
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_index(
            &mut cx,
            folder.join("_目录.md"),
            text,
            view_of(&folder, children),
            Mode::Read,
        );
        vcx.simulate_resize(size(px(1000.0), px(900.0)));
        vcx.run_until_parked();
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let ix = e.index_view.as_ref().unwrap();
            let layout = e.index_layout();
            let estimates = e.with_height_view(|view| {
                super::super::slots::estimate_slot_heights(
                    &ix.slots,
                    Some((&e.doc, view)),
                    layout.note_px,
                    crate::settings::current().prose_line_height(),
                    layout.ui,
                    layout.col_w,
                    layout.excerpt_mode,
                    ix.folder.as_ref().map(|f| &f.excerpts),
                )
            });
            for (title, expect_missing) in [
                ("LinkNote", false),
                ("Twelve", false),
                ("Gone", true),
            ] {
                let (slot_ix, row) = ix
                    .slots
                    .iter()
                    .enumerate()
                    .find_map(|(i, s)| match s {
                        IndexSlot::Entry(r) if r.title == title => Some((i, r.as_ref())),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("no row {title}"));
                assert_eq!(row.missing, expect_missing, "{title}");
                let est = f32::from(estimates[slot_ix]);
                let drawn = f32::from(
                    e.list
                        .bounds_for_item(slot_ix)
                        .unwrap_or_else(|| panic!("{title} not drawn"))
                        .size
                        .height,
                );
                assert!(
                    (est - drawn).abs() <= layout.ui.md.line_height,
                    "{title}: est={est}, drawn={drawn}, line_h={}",
                    layout.ui.md.line_height,
                );
                match title {
                    "LinkNote" => {
                        let max_one = crate::shell_style::space::S2
                            + crate::indexrow::row_height(1.0, layout.ui)
                            + 0.5;
                        assert!(est <= max_one && drawn <= max_one, "LinkNote: est={est}, drawn={drawn}");
                    }
                    "Twelve" => {
                        let eight = crate::indexrow::row_height(8.0, layout.ui);
                        assert!(est > eight && drawn > eight, "Twelve: est={est}, drawn={drawn}, eight={eight}");
                    }
                    "Gone" => {
                        assert!((est - layout.ui.row_h).abs() <= 0.5, "Gone est={est}");
                        assert!((drawn - layout.ui.row_h).abs() <= 0.5, "Gone drawn={drawn}");
                    }
                    _ => unreachable!(),
                }
            }
        });
    }

    #[test]
    fn ambiguous_entry_shows_hint_and_does_not_open() {
        let folder = PathBuf::from("AmbigFolder");
        let children: Vec<FolderChild> = ["Dup.md", "dup.md"]
            .into_iter()
            .map(|name| FolderChild {
                name: name.into(),
                path: folder.join(name),
                directory: false,
                title: None,
                heading: None,
                excerpt: None,
                page_count: None,
            })
            .collect();
        let view = view_of(&folder, children);
        let deep_key = super::super::load::status_check_key(&folder, "Sub/DUP.md");
        let text = "- [Ambig](DUP.md)\n- [Deep](Sub/DUP.md)\n- [Exact](Dup.md)\n".to_string();
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::<crate::editor::OpenTarget>::new()));
        let opened_sub = opened.clone();
        let mut cx = TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, vcx) = cx.add_window_view(move |_, cx| {
            let ed = test_editor(folder.join("_目录.md"), &text, cx);
            ed.update(cx, |e, cx| {
                e.modes.mode = Mode::Read;
                e.index_view = Some(view);
                super::super::load::sync_index_view(e, cx);
            });
            cx.subscribe(&ed, move |_, _, ev, _| {
                if let crate::editor::EditorEvent::Open { target, .. } = ev {
                    opened_sub.borrow_mut().push(target.clone());
                }
            })
            .detach();
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(900.0), px(400.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());

        // The page has asked the disk, which has no such folder. Now the disk answers with two files.
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                let ix = e.index_view.as_mut().unwrap();
                let info = ix.folder.as_mut().unwrap();
                info.version += 1;
                super::super::load::apply_status_check_outcomes(
                    info,
                    vec![super::super::load::StatusCheckOutcome {
                        key: deep_key,
                        probe: super::super::TargetProbe::Ambiguous,
                        via_link: false,
                        linked: None,
                    }],
                    None,
                );
                ix.mark_dirty();
                super::super::load::sync_index_view(e, cx);
                cx.notify();
            })
        });
        vcx.run_until_parked();

        let (ambig_id, deep_id, exact_id) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let ambig = entry(e, "Ambig");
            assert!(ambig.ambiguous && !ambig.missing);
            assert!(ambig.child_path.is_none());
            assert_eq!(
                super::super::render::entry_display_title(ambig),
                crate::indexrow::ambiguous_row_title("Ambig")
            );
            let deep = entry(e, "Deep");
            assert!(deep.ambiguous && !deep.missing);
            assert!(deep.child_path.is_none());
            assert_eq!(
                super::super::render::entry_display_title(deep),
                crate::indexrow::ambiguous_row_title("Deep")
            );
            let exact = entry(e, "Exact");
            assert!(!exact.ambiguous && !exact.missing);
            assert_eq!(exact.child_path.as_ref(), Some(&PathBuf::from("AmbigFolder").join("Dup.md")));
            (ambig.ix_id.clone(), deep.ix_id.clone(), exact.ix_id.clone())
        });

        for (id, want_opens) in [(ambig_id, 0), (deep_id, 0), (exact_id, 1)] {
            vcx.update(|window, cx| {
                ed.update(cx, |e, cx| {
                    let ix = e.index_view.as_mut().unwrap();
                    ix.focused_ix_id = Some(id.clone());
                    ix.focused_action = None;
                    super::super::slots::handle_index_activate(
                        e,
                        false,
                        crate::editor::OpenDisposition::Default,
                        window,
                        cx,
                    );
                });
            });
            vcx.run_until_parked();
            assert_eq!(opened.borrow().len(), want_opens, "row {id}");
        }
    }

    #[test]
    fn explicit_ambiguous_index_entry_never_follows_or_opens_folder() {
        let mut cx = TestAppContext::single();
        let folder = PathBuf::from("ExplicitAmbigFolder");
        let text = "- [SubIdx](Sub/SuMmArY.md)\n".to_string();
        let sub_dir = FolderChild {
            name: "Sub".into(),
            directory: true,
            title: Some("Sub".into()),
            heading: None,
            excerpt: None,
            path: folder.join("Sub"),
            page_count: Some(1),
        };
        let deep_key = super::super::load::status_check_key(&folder, "Sub/SuMmArY.md");
        let (ed, vcx) = open_index(&mut cx, folder.join("_目录.md"), text, view_of(&folder, vec![sub_dir]), Mode::Read);
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let opened_sub = opened.clone();
        vcx.update(|_, cx| {
            cx.subscribe(&ed, move |_, ev, _| {
                if let crate::editor::EditorEvent::Open { target, .. } = ev {
                    opened_sub.borrow_mut().push(target.clone());
                }
            })
            .detach();
            ed.update(cx, |e, cx| {
                let ix = e.index_view.as_mut().unwrap();
                let info = ix.folder.as_mut().unwrap();
                info.version += 1;
                super::super::load::apply_status_check_outcomes(
                    info,
                    vec![super::super::load::StatusCheckOutcome {
                        key: deep_key,
                        probe: super::super::TargetProbe::Ambiguous,
                        via_link: false,
                        linked: None,
                    }],
                    None,
                );
                ix.mark_dirty();
                super::super::load::sync_index_view(e, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let id = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let row = entry(e, "SubIdx");
            assert!(row.ambiguous && !row.missing);
            assert!(row.child_path.is_none());
            assert!(row.child_name.is_none());
            assert!(!row.expandable);
            assert!(e.index_view.as_ref().unwrap().subfolders.is_empty());
            row.ix_id.clone()
        });
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let ix = e.index_view.as_mut().unwrap();
                ix.focused_ix_id = Some(id);
                ix.focused_action = None;
                super::super::slots::handle_index_activate(
                    e,
                    false,
                    crate::editor::OpenDisposition::Default,
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert!(opened.borrow().is_empty());
    }
}
