//! Section folds on an index page, driven through the editor (#T327).

use std::path::PathBuf;

use gpui::{ListOffset, px};

use crate::editor::state_tests::test_editor;
use crate::motion::{self, FoldKey};
use crate::sectionfold::Level;

use super::IndexSlot;

const NOTE: &str = "Intro\n\n# A\n\n## A1\n\na1\n\na2\n\n# B\n\n## B1\n\nb1\n\nb2\n\n# C\n\n## C1\n\nc1\n\nc2\n";

/// The list row of each block, as the index page last built it.
fn rows(ed: &crate::editor::Editor) -> Vec<usize> {
    ed.index_view.as_ref().map(|ix| ix.block_to_first_item.clone()).unwrap_or_default()
}

#[test]
fn a_level_of_section_folds_moves_from_the_rebuilt_rows() {
    gpui::TestAppContext::single().update(|cx| {
        let ed = test_editor(PathBuf::from("Folder").join("index.md"), NOTE, cx);
        ed.update(cx, |ed, cx| {
            ed.index_view = Some(super::IndexViewState::new());
            assert!(ed.modes.is_read() && ed.is_index_view());
            ed.hidden_blocks();
            super::load::sync_index_view(ed, cx);
            let before = rows(ed);
            assert!(
                ed.index_view.as_ref().unwrap().slots.iter().take(before.len()).all(|s| matches!(s, IndexSlot::Prose { .. })),
                "every block of the note is a prose row"
            );

            let owner = cx.entity_id();
            let map = ed.sections();
            let moving: Vec<(String, usize)> = map
                .list
                .iter()
                .filter(|s| s.level == 2)
                .map(|s| (s.key.clone(), s.head))
                .collect();
            assert_eq!(moving.len(), 3);
            for (key, _) in &moving {
                motion::fold_record_open_height(owner, ed.doc_rev(), FoldKey::Section(key.clone()), 80.0);
            }
            // The view's top is section B's heading, so B1 is the row it stays put on.
            let b_head = map.list.iter().find(|s| s.level == 1 && s.head > moving[0].1).unwrap().head;
            ed.list.scroll_to(ListOffset { item_ix: before[b_head], offset_in_item: px(0.0) });

            assert!(ed.fold_section_level(Level::Collapse, cx));
            ed.hidden_blocks();
            super::load::sync_index_view(ed, cx);
            let after = rows(ed);

            for (key, head) in &moving {
                let (row, settle, _) = motion::fold_rows(owner, &FoldKey::Section(key.clone())).expect("section is moving");
                assert_eq!(row, after[*head], "{key} moves from its rebuilt row");
                assert_eq!(settle, after[*head]..after[*head] + 1);
            }
            let (_, _, anchor) = motion::fold_rows(owner, &FoldKey::Section(moving[1].0.clone())).unwrap();
            assert_eq!(anchor, Some(after[moving[1].1]), "the view stays put on B1's rebuilt row");
            // The folds above B1 and C1 took rows away: the rows did move.
            assert!(after[moving[1].1] < before[moving[1].1]);
            assert!(after[moving[2].1] < before[moving[2].1]);
            motion::fold_finish_all(owner, false);
        });
    });
}

#[test]
fn an_index_section_with_a_footnote_definition_animates_on_its_first_fold() {
    let font = gpui::font("sans");
    let style = crate::textblock::TextStyle {
        font: font.clone(),
        mono: font,
        size: px(16.0),
        color: gpui::Hsla::default(),
        muted: gpui::Hsla::default(),
        link: gpui::Hsla::default(),
        code_bg: gpui::Hsla::default(),
        caret: gpui::Hsla::default(),
        selection: gpui::Hsla::default(),
        line_height: 1.7,
        cjk: "".into(),
        dpr: 1.0,
        page_scale: 1.0,
    };
    let src = "## Top\n\np\n\n### Sub\n\nq[^a]\n\n[^a]: note\n\n---\n\n## Next\n\nr\n";
    let mut cx = gpui::TestAppContext::single();
    cx.update(|cx| cx.set_reduce_motion(false));
    let (ed, vcx) = cx.add_window_view(|_, cx| {
        let path = PathBuf::from("Folder").join("index.md");
        let mut ed = crate::editor::Editor::from_text(path, src.into(), None, style, "test", 18, Default::default(), cx);
        ed.index_view = Some(super::IndexViewState::new());
        ed
    });
    vcx.simulate_resize(gpui::size(px(1000.0), px(900.0)));
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            assert!(e.is_index_view() && e.footnotes.is_def_block(4));
            let map = e.sections();
            let sub = &map.list[1];
            assert_eq!((sub.key.as_str(), sub.head, sub.end), ("sub", 2, 6));
            let (clip_slots, open_h) = e.collect_section_clip_slots_for(&sub.key, sub.head, sub.end);
            let ready = e.index_view.as_ref().is_some_and(super::index_slots_ready);
            let row_heights: Vec<(usize, usize, Option<f32>, Option<f32>, bool)> = e
                .index_view
                .as_ref()
                .map(|ix| {
                    ix.item_to_block
                        .iter()
                        .enumerate()
                        .filter_map(|(slot_ix, b)| {
                            let b = (*b)?;
                            (b > sub.head && b < sub.end).then(|| {
                                (
                                    slot_ix,
                                    b,
                                    e.list.bounds_for_item(slot_ix).map(|r| f32::from(r.size.height)),
                                    e.list.item_span(slot_ix).map(|(_, h)| f32::from(h)),
                                    e.block_has_no_row_height(b),
                                )
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            assert!(
                open_h.is_some(),
                "expected open height for sub: ready={ready}, clip_slots={}, open_h={open_h:?}, rows(slot,block,bounds_h,span_h,no_h)={row_heights:?}",
                clip_slots.len()
            );
            e.toggle_section(1, cx);
        });
    });
    vcx.run_until_parked();
    assert!(vcx.update(|_, _| {
        motion::fold_has_active(ed.entity_id())
            && motion::fold_animating_sections(ed.entity_id()).contains("sub")
    }));

    let mut frames = 0;
    while vcx.update(|_, _| motion::fold_has_active(ed.entity_id())) {
        assert!(frames < 400, "the fold did not end");
        frames += 1;
        vcx.update(|w, cx| {
            w.simulate_next_frame(cx);
            w.refresh();
        });
        vcx.run_until_parked();
    }
    assert!(frames > 0);
}

#[cfg(feature = "shot")]
#[test]
fn nested_section_fold_keeps_index_row_width_equal_to_rest() {
    let font = gpui::font("sans");
    let style = crate::textblock::TextStyle {
        font: font.clone(),
        mono: font,
        size: px(16.0),
        color: gpui::Hsla::default(),
        muted: gpui::Hsla::default(),
        link: gpui::Hsla::default(),
        code_bg: gpui::Hsla::default(),
        caret: gpui::Hsla::default(),
        selection: gpui::Hsla::default(),
        line_height: 1.7,
        cjk: "".into(),
        dpr: 1.0,
        page_scale: 1.0,
    };
    let folder = PathBuf::from("Folder");
    let src = "## Top\n\n### Sub\n\n- [Page A](a.md)\n\n#### Deep\n\n- [Page B](b.md)\n";
    let mut cx = gpui::TestAppContext::single();
    cx.update(|cx| cx.set_reduce_motion(false));
    let (ed, vcx) = cx.add_window_view(move |_, cx| {
        let mut info = super::FolderInfo::new(folder.clone());
        info.status = super::LoadStatus::Ready;
        info.has_presented = true;
        info.unlisted_meta_loaded = true;
        info.set_children(
            ["a.md", "b.md"]
                .into_iter()
                .map(|name| super::FolderChild {
                    name: name.into(),
                    path: folder.join(name),
                    directory: false,
                    title: None,
                    heading: None,
                    excerpt: None,
                    page_count: None,
                })
                .collect(),
        );
        let mut view = super::IndexViewState::new();
        view.folder = Some(info);
        let mut ed = crate::editor::Editor::from_text(
            folder.join("_目录.md"),
            src.into(),
            None,
            style,
            "test",
            18,
            Default::default(),
            cx,
        );
        ed.index_view = Some(view);
        ed
    });
    vcx.simulate_resize(gpui::size(px(1000.0), px(900.0)));
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
    vcx.run_until_parked();

    let row_id = |ed: &crate::editor::Editor, title: &str| {
        ed.index_view
            .as_ref()
            .unwrap()
            .slots
            .iter()
            .find_map(|s| match s {
                IndexSlot::Entry(row) if row.title == title => Some(row.ix_id.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing index row {title}"))
    };
    let (id_a, id_b, rest_a, rest_b, sub_ix, deep_ix) = vcx.update(|_, cx| {
        ed.update(cx, |e, _| {
            let id_a = row_id(e, "Page A");
            let id_b = row_id(e, "Page B");
            let (rest_a, rest_b) = {
                let b = e.index_view.as_ref().unwrap().shot_bounds.borrow();
                (
                    *b.rows.get(&id_a).expect("Page A resting bounds"),
                    *b.rows.get(&id_b).expect("Page B resting bounds"),
                )
            };
            assert!(rest_a.size.width > px(100.0));
            let map = e.sections();
            let sub_ix = map.list.iter().position(|s| s.key == "sub").unwrap();
            let deep_ix = map.list.iter().position(|s| s.key == "deep").unwrap();
            assert_eq!(e.places[map.list[sub_ix].head].indent, 18.0);
            assert_eq!(e.places[map.list[deep_ix].head].indent, 36.0);
            (id_a, id_b, rest_a, rest_b, sub_ix, deep_ix)
        })
    });

    // Folding `### Sub` (depth 1, 18 px indent) keeps both rows at resting width and x.
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.index_view.as_ref().unwrap().shot_bounds.borrow_mut().rows.clear();
            e.toggle_section(sub_ix, cx);
        });
        w.simulate_next_frame(cx);
        w.refresh();
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert!(motion::fold_has_active(ed.entity_id()));
        let e = ed.read(cx);
        let b = e.index_view.as_ref().unwrap().shot_bounds.borrow();
        let fold_a = *b.rows.get(&id_a).expect("Page A bounds while folding Sub");
        let fold_b = *b.rows.get(&id_b).expect("Page B bounds while folding Sub");
        assert!((f32::from(fold_a.origin.x) - f32::from(rest_a.origin.x)).abs() < 0.5);
        assert!((f32::from(fold_a.size.width) - f32::from(rest_a.size.width)).abs() < 0.5);
        assert!((f32::from(fold_b.origin.x) - f32::from(rest_b.origin.x)).abs() < 0.5);
        assert!((f32::from(fold_b.size.width) - f32::from(rest_b.size.width)).abs() < 0.5);
    });

    // Reset and fold `#### Deep` (depth 2, 36 px indent).
    vcx.update(|_, cx| {
        motion::fold_finish_all(ed.entity_id(), false);
        ed.update(cx, |e, cx| e.toggle_section(sub_ix, cx));
        motion::fold_finish_all(ed.entity_id(), false);
    });
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.index_view.as_ref().unwrap().shot_bounds.borrow_mut().rows.clear();
            e.toggle_section(deep_ix, cx);
        });
        w.simulate_next_frame(cx);
        w.refresh();
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert!(motion::fold_has_active(ed.entity_id()));
        let e = ed.read(cx);
        let b = e.index_view.as_ref().unwrap().shot_bounds.borrow();
        let fold_b = *b.rows.get(&id_b).expect("Page B bounds while folding Deep");
        assert!((f32::from(fold_b.origin.x) - f32::from(rest_b.origin.x)).abs() < 0.5);
        assert!((f32::from(fold_b.size.width) - f32::from(rest_b.size.width)).abs() < 0.5);
        motion::fold_finish_all(ed.entity_id(), false);
    });
}

/// Pages named `names` in the folder `Folder`.
#[cfg(feature = "shot")]
fn pages_in_folder(names: &[String]) -> Vec<super::FolderChild> {
    names
        .iter()
        .map(|name| super::FolderChild {
            name: name.as_str().into(),
            path: PathBuf::from("Folder").join(name),
            directory: false,
            title: None,
            heading: None,
            excerpt: None,
            page_count: None,
        })
        .collect()
}

/// The contents page of `Folder` in a window: a heading, a list of `pages`
/// and, as block 2, a table of `rows` rows.
#[cfg(feature = "shot")]
fn open_pages_and_table<'a>(
    cx: &'a mut gpui::TestAppContext,
    pages: &[String],
    rows: usize,
    mode: crate::modes::Mode,
) -> (gpui::Entity<crate::editor::Editor>, &'a mut gpui::VisualTestContext) {
    let mut body = String::from("| Key | Value |\n| --- | --- |\n");
    for r in 1..=rows {
        body.push_str(&format!("| {r:04} | row-{r:04} |\n"));
    }
    open_pages_with_body(cx, pages, &body, mode)
}

#[cfg(feature = "shot")]
fn open_pages_with_body<'a>(
    cx: &'a mut gpui::TestAppContext,
    pages: &[String],
    body: &str,
    mode: crate::modes::Mode,
) -> (gpui::Entity<crate::editor::Editor>, &'a mut gpui::VisualTestContext) {
    let folder = PathBuf::from("Folder");
    let mut src = String::from("# Folder\n\n");
    for page in pages {
        src.push_str(&format!("- [Page {page}]({page})\n"));
    }
    src.push('\n');
    src.push_str(body);
    let children = pages_in_folder(pages);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (ed, vcx) = cx.add_window_view(move |_, cx| {
        let mut info = super::FolderInfo::new(folder.clone());
        info.status = super::LoadStatus::Ready;
        info.has_presented = true;
        info.unlisted_meta_loaded = true;
        info.set_children(children);
        let mut view = super::IndexViewState::new();
        view.folder = Some(info);
        let style = crate::editor::state_tests::test_style();
        let path = folder.join("_目录.md");
        let mut ed = crate::editor::Editor::from_text(path, src, None, style, "test", 18, Default::default(), cx);
        ed.index_view = Some(view);
        ed
    });
    vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
    vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
    vcx.run_until_parked();
    (ed, vcx)
}

#[cfg(feature = "shot")]
#[test]
fn fold_motion_invalidates_the_list_row_after_the_pages_only_once() {
    let pages: Vec<String> = (1..=100).map(|n| format!("p{n}.md")).collect();
    let body = "<details>\n<summary>More</summary>\n\nFirst.\n\nSecond.\n\nThird.\n\n</details>\n\nTail.\n";
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = open_pages_with_body(&mut cx, &pages, body, crate::modes::Mode::Read);
    let path = marklore_core::edit::TextPath::top(2);
    let (list, row) = vcx.update(|w, cx| {
        w.activate_window();
        cx.set_reduce_motion(false);
        ed.update(cx, |e, cx| {
            let row = e.block_to_list_item(2).unwrap();
            assert!(row > e.doc.blocks.len());
            e.list.pause_idle_measure(true);
            e.list.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.0) });
            cx.notify();
            (e.list.clone(), row)
        })
    });
    vcx.update(|w, cx| w.draw(cx).clear(cx));
    let closed = list.bounds_for_item(row).expect("fold visible").size.height;
    vcx.update(|_, cx| ed.update(cx, |e, cx| e.toggle_fold(&path, cx)));
    vcx.update(|w, cx| w.draw(cx).clear(cx));
    let (moving, settle, _) = motion::fold_rows(ed.entity_id(), &FoldKey::Details(path)).expect("opening");
    assert_eq!((moving, settle), (row, row..row + 1));
    assert!(list.is_item_measured(row) && list.is_item_measured(row - 1));
    // Stop an active animation on the next frame after its original
    // document update has been consumed. Only the settle range is left.
    vcx.update(|w, cx| {
        cx.set_reduce_motion(true);
        ed.update(cx, |e, cx| {
            assert!(!e.has_pending_height_updates());
            e.list.scroll_to(ListOffset::default());
            cx.notify();
        });
        w.simulate_next_frame(cx);
    });
    vcx.update(|w, cx| w.draw(cx).clear(cx));
    assert!(!motion::fold_has_active(ed.entity_id()));
    assert!(!list.laid_out_item_range().contains(&row));
    assert!(!list.is_item_measured(row) && list.is_item_measured(row - 1));
    vcx.update(|_, cx| ed.update(cx, |e, cx| {
        e.list.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.0) });
        cx.notify();
    }));
    vcx.update(|w, cx| w.draw(cx).clear(cx));
    assert!(list.bounds_for_item(row).unwrap().size.height > closed + px(40.0));
}

#[cfg(feature = "shot")]
#[test]
fn prose_edit_waits_for_index_rows_before_remeasurement() {
    let pages: Vec<String> = (1..=3).map(|n| format!("p{n}.md")).collect();
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = open_pages_with_body(&mut cx, &pages, "Short.\n\nTail.\n", crate::modes::Mode::Edit);
    let (list, row, before) = vcx.update(|w, cx| {
        w.activate_window();
        ed.update(cx, |e, cx| {
            let row = e.block_to_list_item(2).unwrap();
            let before = e.list.bounds_for_item(row).unwrap().size.height;
            assert!(row > 2 && e.list.is_item_measured(row - 1));
            let longer = marklore_core::Document::open(&"word ".repeat(120));
            e.doc.mutate(|d| d.blocks[2].block = longer.blocks[0].block.clone());
            e.bump_rev();
            e.blocks_edited(2, 3, 3);
            assert!(e.list.is_item_measured(row), "edit must only queue the range");
            let view = e.list.viewport_bounds();
            e.flush_height_updates(f32::from(view.size.width), f32::from(view.size.height));
            assert!(!e.list.is_item_measured(row) && e.list.is_item_measured(row - 1));
            assert!(!e.has_pending_height_updates());
            cx.notify();
            (e.list.clone(), row, before)
        })
    });
    vcx.update(|w, cx| w.draw(cx).clear(cx));
    assert!(list.bounds_for_item(row).unwrap().size.height > before + px(40.0));
}

#[cfg(feature = "shot")]
#[test]
fn a_list_range_remeasures_only_the_table_after_the_pages() {
    let pages: Vec<String> = (1..=3).map(|n| format!("p{n}.md")).collect();
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = open_pages_and_table(&mut cx, &pages, 100, crate::modes::Mode::Read);
    vcx.update(|w, cx| {
        w.activate_window();
        ed.update(cx, |_, cx| cx.notify());
        w.draw(cx).clear(cx);
        let (row, height) = ed.update(cx, |e, cx| {
            let row = e.block_to_list_item(2).expect("table row after the pages");
            assert!(row > 2 && e.list.is_item_measured(row));
            let height = e.list.bounds_for_item(row).unwrap().size.height;
            assert!(e.list.is_item_measured(row - 1));
            e.note_list_row_range(motion::ListRow(row)..motion::ListRow(row + 1));
            e.flush_height_updates(1000.0, 700.0);
            assert!(!e.list.is_item_measured(row) && e.list.is_item_measured(row - 1));
            cx.notify();
            (row, height)
        });
        w.draw(cx).clear(cx);
        assert_eq!(ed.read(cx).list.bounds_for_item(row).unwrap().size.height, height);
    });
}

#[cfg(feature = "shot")]
#[test]
fn a_table_pushed_down_by_new_entries_takes_a_click_after_a_scroll() {
    use marklore_core::edit::TextPath;

    let table = TextPath::top(2);
    let listed: Vec<String> = (1..=3).map(|n| format!("p{n}.md")).collect();
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = open_pages_and_table(&mut cx, &listed, 100, crate::modes::Mode::Edit);
    vcx.update(|w, cx| {
        let before = ed.read(cx).block_to_list_item(table.block).expect("the table's row");
        ed.update(cx, |e, cx| {
            // Three pages the note does not list: a row each above the table,
            // while the note itself stays as it is.
            let names: Vec<String> = listed.iter().cloned().chain((1..=3).map(|n| format!("new{n}.md"))).collect();
            let ix = e.index_view.as_mut().unwrap();
            ix.folder.as_mut().unwrap().set_children(pages_in_folder(&names));
            ix.tray_open = true;
            ix.mark_dirty();
            cx.notify();
        });
        w.draw(cx).clear(cx);
        ed.update(cx, |e, _| {
            let after = e.block_to_list_item(table.block).expect("the table's row");
            assert!(after >= before + 3, "the new pages are listed above the table: {before} to {after}");
            // The next frame may show what this one painted as it is, so its
            // start leaves that alone.
            e.begin_hit_frame(e.live_list_width(None));
            assert!(e.paint_shows_doc());
            assert!(e.visible_tables().iter().any(|(path, _)| *path == table), "the table's cells are forgotten");
        });
    });
    let (cell, at) = vcx.update(|w, cx| {
        let list = ed.read(cx).list.clone();
        list.scroll_by_as_wheel(px(60.0), ed.entity_id(), w, cx);
        w.draw(cx).clear(cx);
        let e = ed.read(cx);
        let middle = e.list.viewport_bounds().center().y;
        let (_, boxes) = e.visible_tables().into_iter().find(|(path, _)| *path == table).expect("the table is on screen");
        (1..=100)
            .find_map(|row| {
                let at = crate::rawdraw::table_cell_center(&boxes, row, 1).filter(|at| at.y > middle)?;
                Some((TextPath { cell: Some((row, 1)), ..table.clone() }, at))
            })
            .expect("a row below the middle of the page")
    });
    vcx.simulate_click(at, gpui::Modifiers::default());
    vcx.update(|_, cx| assert_eq!(ed.read(cx).caret.path, cell));
}

#[cfg(feature = "shot")]
#[test]
fn a_long_table_after_a_list_of_pages_is_drawn_where_it_is_scrolled_to() {
    let table = marklore_core::edit::TextPath::top(2);
    let pages: Vec<String> = (1..=8).map(|n| format!("p{n}.md")).collect();
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = open_pages_and_table(&mut cx, &pages, 1000, crate::modes::Mode::Read);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert!(e.is_index_view());
        assert!(e.block_to_list_item(2).is_some_and(|item| item > 2), "each page has a row of its own");
    });

    for dy in [400.0, 12000.0] {
        vcx.update(|w, cx| {
            let list = ed.read(cx).list.clone();
            list.scroll_by_as_wheel(px(dy), ed.entity_id(), w, cx);
            // The first frame there already shows the rows, with no gap.
            w.draw(cx).clear(cx);
            let e = ed.read(cx);
            assert!(e.visible_tables().iter().any(|(path, _)| *path == table), "dy={dy}: the table is on screen");
            let view = e.list.viewport_bounds();
            let drawn = e.table_hits.drawn_rows(&table);
            let (Some(first), Some(last)) = (drawn.first(), drawn.last()) else {
                panic!("dy={dy}: no rows drawn");
            };
            assert!(first.0 == 0 || first.1.top() <= view.top(), "dy={dy}: {first:?} leaves the top of {view:?} empty");
            assert!(last.1.bottom() >= view.bottom(), "dy={dy}: {last:?} leaves the bottom of {view:?} empty");
            assert!(drawn.len() < 150, "dy={dy}: {} rows drawn", drawn.len());
            assert!(dy < 1000.0 || first.0 > 200, "dy={dy}: late rows expected, got row {}", first.0);
        });
        vcx.run_until_parked();
    }
}
