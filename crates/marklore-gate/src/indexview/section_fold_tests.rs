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
    };
    let src = "## Top\n\np\n\n### Sub\n\nq[^a]\n\n[^a]: note\n\n---\n\n## Next\n\nr\n";
    let mut cx = gpui::TestAppContext::single();
    cx.update(|cx| cx.set_reduce_motion(false));
    let (ed, vcx) = cx.add_window_view(|_, cx| {
        let path = PathBuf::from("Folder").join("index.md");
        let mut ed = crate::editor::Editor::from_text(path, src.into(), None, style, "test", 100, Default::default(), cx);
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
