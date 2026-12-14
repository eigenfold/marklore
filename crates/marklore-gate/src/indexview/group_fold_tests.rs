//! A level of group folds on an index page, driven through the editor (#T355).

use std::path::PathBuf;

use gpui::{ListOffset, px};

use crate::editor::state_tests::test_editor;
use crate::motion::{self, FoldKey};
use crate::sectionfold::Level;

use super::IndexSlot;

const INDEX: &str = "- [A](a.md)\n  - [A1](a1.md)\n  - [A2](a2.md)\n- [B](b.md)\n  - [B1](b1.md)\n  - [B2](b2.md)\n- [C](c.md)\n  - [C1](c1.md)\n  - [C2](c2.md)\n";

/// Each top-level group's fold key and its row in the index page's list.
fn group_rows(ed: &crate::editor::Editor) -> Vec<(String, usize)> {
    ed.index_view
        .as_ref()
        .map(|ix| {
            ix.slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| match s {
                    IndexSlot::Entry(r) if r.level == 1 && r.expandable => Some((r.fold_key.clone(), i)),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_level_of_group_folds_keeps_the_view_on_the_rebuilt_row() {
    gpui::TestAppContext::single().update(|cx| {
        let folder = PathBuf::from("Folder");
        let ed = test_editor(folder.join("_目录.md"), INDEX, cx);
        ed.update(cx, |ed, cx| {
            // The folder is read: the groups are built at once.
            let mut info = super::FolderInfo::new(folder.clone());
            info.status = super::LoadStatus::Ready;
            info.has_presented = true;
            info.unlisted_meta_loaded = true;
            let mut ix = super::IndexViewState::new();
            ix.folder = Some(info);
            ed.index_view = Some(ix);
            assert!(ed.is_index_view());
            super::load::sync_index_view(ed, cx);
            let before = group_rows(ed);
            assert_eq!(before.len(), 3, "A, B and C are open groups");

            // The view's top is group B, so B is the row it stays put on.
            let owner = cx.entity_id();
            ed.list.scroll_to(ListOffset { item_ix: before[1].1, offset_in_item: px(0.0) });

            assert!(ed.index_fold_level(Level::Collapse, cx));
            super::load::sync_index_view(ed, cx);
            let after = group_rows(ed);
            assert_eq!(after.len(), 3);

            for ((key, _), (_, row)) in before.iter().zip(&after) {
                let (moving_row, settle, _) =
                    motion::fold_rows(owner, &FoldKey::IndexGroup(key.clone())).expect("group is moving");
                assert_eq!(moving_row, *row, "{key} moves from its rebuilt row");
                assert_eq!(settle, *row..*row + 1);
            }
            // Group A's rows above the top are gone from the rebuilt list.
            assert!(after[1].1 < before[1].1, "B's row moved up");
            let (_, _, anchor) = motion::fold_rows(owner, &FoldKey::IndexGroup(before[1].0.clone())).unwrap();
            assert_eq!(anchor, Some(after[1].1), "the view stays put on B's rebuilt row");
            motion::fold_finish_all(owner, false);
        });
    });
}
