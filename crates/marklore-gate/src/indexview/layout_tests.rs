//! The rows of an index page drawn in a window: their size, their place and what they list.
#[cfg(test)]
mod suite {
    use std::path::PathBuf;

    use gpui::{
        Context, Entity, IntoElement, ListOffset, ParentElement as _, Styled as _, TestAppContext, VisualTestContext,
        Window, div, px, size,
    };

    use crate::editor::Editor;
    use crate::editor::state_tests::test_editor;
    use crate::modes::Mode;
    use crate::shell_style::index_page as ix_css;

    use super::super::{EntryRowData, FolderInfo, IndexSlot, IndexViewState, LAYOUT_READS, LoadStatus, NewEntryKind};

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

    /// An index of `count` pages in a folder that is read already.
    fn open_pages(
        cx: &mut TestAppContext,
        count: usize,
        mode: Mode,
    ) -> (Entity<Editor>, &mut VisualTestContext) {
        let folder = PathBuf::from("Folder");
        let mut info = FolderInfo::new(folder.clone());
        info.status = LoadStatus::Ready;
        info.has_presented = true;
        info.unlisted_meta_loaded = true;
        let mut view = IndexViewState::new();
        view.folder = Some(info);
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
    fn a_new_reading_size_gives_unmeasured_rows_new_heights_and_keeps_the_place() {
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
                (e.index_layout(), e.list.logical_scroll_top(), f32::from(far))
            })
        };
        let (small, _, far) = state(vcx);
        assert!((far - small.row_height()).abs() < 0.1, "{far}");

        vcx.simulate_resize(size(px(1920.0), px(400.0)));
        vcx.run_until_parked();
        let (large, top, far) = state(vcx);
        assert!(large.zoom > small.zoom);
        assert!((far - large.row_height()).abs() < 0.1, "{far} at {}", large.zoom);
        assert_eq!(top.item_ix, 100);
        let offset = 20.0 * large.zoom / small.zoom;
        assert!((f32::from(top.offset_in_item) - offset).abs() < 0.5, "{:?}", top.offset_in_item);
    }

    #[test]
    fn a_name_being_typed_follows_the_size_of_the_rows() {
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_pages(&mut cx, 3, Mode::Edit);
        let resize = |vcx: &mut VisualTestContext, width: f32| {
            vcx.simulate_resize(size(px(width), px(400.0)));
            vcx.run_until_parked();
            vcx.update(|_, cx| ed.read(cx).index_layout().zoom)
        };

        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let id = entry(e, "Note001").ix_id.clone();
                e.index_view.as_mut().unwrap().focused_ix_id = Some(id);
                super::super::actions::start_focused_title_edit(e, window, cx);
                let input = e.index_view.as_ref().unwrap().title_edit.as_ref().expect("a title being typed").input.clone();
                input.update(cx, |inp, cx| inp.select_range(1..3, cx));
            });
        });
        vcx.run_until_parked();
        let zoom = resize(vcx, 1920.0);
        assert!(zoom > 1.0);
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                let input = e.index_view.as_ref().unwrap().title_edit.as_ref().expect("still being typed").input.read(cx);
                assert_eq!(input.name_style(), (Some(ix_css::NOTE_SIZE * zoom), false));
                assert_eq!((input.text.as_str(), input.selected_text()), ("Note001", "ot"));
                super::super::actions::cancel_index_title_edit(e, true, window, cx);
                super::super::create::start_index_new_entry(e, NewEntryKind::Folder, 0, None, window, cx);
                let input = e.index_view.as_ref().unwrap().new_page.as_ref().expect("a folder being named").input.clone();
                input.update(cx, |inp, cx| {
                    inp.set_text("Draft", cx);
                    inp.select_range(1..4, cx);
                });
            });
        });
        vcx.run_until_parked();
        let zoom = resize(vcx, 900.0);
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let input = e.index_view.as_ref().unwrap().new_page.as_ref().expect("still being named").input.read(cx);
            assert_eq!(input.name_style(), (Some(ix_css::FOLDER_SIZE * zoom), true));
            assert_eq!((input.text.as_str(), input.selected_text()), ("Draft", "raf"));
        });
    }

    #[test]
    fn the_settings_are_read_for_a_drawing_and_not_for_its_rows() {
        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_pages(&mut cx, 30, Mode::Read);
        vcx.simulate_resize(size(px(900.0), px(800.0)));
        vcx.run_until_parked();
        LAYOUT_READS.with(|n| n.set(0));
        vcx.update(|window, cx| {
            ed.update(cx, |_, cx| cx.notify());
            window.refresh();
        });
        vcx.run_until_parked();
        let drawn = vcx.update(|_, cx| ed.read(cx).list.laid_out_item_range().len());
        let reads = LAYOUT_READS.with(|n| n.get());
        assert!(drawn > 15, "{drawn} rows");
        assert!((1..=3).contains(&reads), "{reads} reads for {drawn} rows");
    }

    #[test]
    fn a_page_listed_by_a_folder_and_its_subfolder_is_shown_and_counted_once() {
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir(std::env::temp_dir().join(format!("marklore-ix-twice-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        let topic = dir.0.join("Topic");
        std::fs::create_dir_all(&topic).unwrap();
        for name in ["Inline", "Under", "Own"] {
            std::fs::write(topic.join(format!("{name}.md")), format!("# {name}\n")).unwrap();
        }
        std::fs::write(
            topic.join("_目录.md"),
            "# Topic\n\n- [Inline](Inline.md)\n  - [Under](Under.md)\n- [Own](Own.md)\n",
        )
        .unwrap();
        let text = "- [Topic](Topic/_目录.md)\n  - [Inline](Topic/Inline.md)\n".to_string();
        let file = dir.0.join("_目录.md");
        std::fs::write(&file, &text).unwrap();

        let mut cx = TestAppContext::single();
        let (ed, vcx) = open_index(&mut cx, file, text, IndexViewState::new(), Mode::Read);
        let fold = |vcx: &mut VisualTestContext, closed: bool| {
            vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    let row = entry(e, "Topic");
                    let (key, by_default, path) = (row.fold_key.clone(), row.default_closed, row.child_path.clone());
                    super::super::actions::set_index_fold(e, &key, by_default, closed, path, cx);
                });
            });
            vcx.run_until_parked();
        };
        vcx.update(|_, cx| {
            let row = entry(ed.read(cx), "Topic");
            // The folder's own three pages may include the one nested here.
            assert!(row.closed);
            assert_eq!(row.total_count, 0);
        });

        fold(vcx, false);
        vcx.update(|_, cx| {
            let rows: Vec<(&str, usize)> = entries(ed.read(cx)).iter().map(|r| (r.title.as_str(), r.level)).collect();
            assert_eq!(rows, [("Topic", 1), ("Inline", 2), ("Under", 2), ("Own", 2)]);
        });

        fold(vcx, true);
        vcx.update(|_, cx| assert_eq!(entry(ed.read(cx), "Topic").total_count, 3));
    }
}
