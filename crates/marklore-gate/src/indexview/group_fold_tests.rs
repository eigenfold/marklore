//! An index page driven through the editor: a level of group folds (#T355) and
//! the painted rows' lifetime (#T343).

use std::path::PathBuf;

use gpui::{ListOffset, px};

use crate::editor::state_tests::{test_editor, test_editor_in_window};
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

/// An index view whose folder is read already, so its groups are built at once.
fn read_index_view(folder: PathBuf) -> super::IndexViewState {
    let mut info = super::FolderInfo::new(folder);
    info.status = super::LoadStatus::Ready;
    info.has_presented = true;
    info.unlisted_meta_loaded = true;
    let mut ix = super::IndexViewState::new();
    ix.folder = Some(info);
    ix
}

#[test]
fn a_painted_row_is_found_until_the_index_changes() {
    let mut cx = gpui::TestAppContext::single();
    let folder = PathBuf::from("Folder");
    let ed = test_editor_in_window(folder.join("_目录.md"), INDEX, &mut cx, |ed, _| {
        ed.index_view = Some(read_index_view(folder.clone()));
        ed.modes.mode = crate::modes::Mode::Edit;
    });
    cx.run_until_parked();
    cx.update(|cx| {
        ed.update(cx, |ed, _| {
            let ix = ed.index_view.as_ref().unwrap();
            let id = ix
                .slots
                .iter()
                .find_map(|s| match s {
                    IndexSlot::Entry(r) if r.href == "a.md" => Some(r.ix_id.clone()),
                    _ => None,
                })
                .expect("a row for a.md");
            let row = ix.painted_row(&id, ed.doc_rev()).expect("the row was painted");
            assert_eq!(ed.index_entry_source_range_at(row.center(), INDEX), Some(0.."- [A](a.md)".len()));

            // The index changes and is not painted again yet: the old place finds nothing.
            ed.bump_rev();
            let ix = ed.index_view.as_ref().unwrap();
            assert_eq!(ix.painted_row(&id, ed.doc_rev()), None);
            assert_eq!(ed.index_entry_source_range_at(row.center(), INDEX), None);
        });
    });
}

#[test]
fn a_level_of_group_folds_keeps_the_view_on_the_rebuilt_row() {
    gpui::TestAppContext::single().update(|cx| {
        let folder = PathBuf::from("Folder");
        let ed = test_editor(folder.join("_目录.md"), INDEX, cx);
        ed.update(cx, |ed, cx| {
            ed.index_view = Some(read_index_view(folder.clone()));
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

#[test]
fn fold_all_on_one_parent_with_many_child_groups_is_bulk() {
    let mut index = String::from("- [Parent](p.md)\n");
    for k in 0..motion::FOLD_BULK_LIMIT {
        index.push_str(&format!("  - [Child {k}](c{k}.md)\n    - [Leaf {k}](l{k}.md)\n"));
    }
    gpui::TestAppContext::single().update(|cx| {
        let folder = PathBuf::from("Folder");
        let ed = test_editor(folder.join("_目录.md"), &index, cx);
        ed.update(cx, |ed, cx| {
            ed.index_view = Some(read_index_view(folder.clone()));
            super::load::sync_index_view(ed, cx);
            let owner = cx.entity_id();
            // A page this long starts folded: one step opens the parent, the
            // next its groups.
            cx.set_reduce_motion(true);
            for _ in 0..2 {
                assert!(ed.index_fold_level(Level::Expand, cx));
                super::load::sync_index_view(ed, cx);
            }
            cx.set_reduce_motion(false);
            let open_groups = ed
                .index_view
                .as_ref()
                .unwrap()
                .slots
                .iter()
                .filter(|s| matches!(s, IndexSlot::Entry(r) if r.expandable && !r.closed))
                .count();
            assert_eq!(open_groups, motion::FOLD_BULK_LIMIT + 1);
            assert!(ed.index_fold_level(Level::CollapseAll, cx));
            assert!(!motion::fold_has_active(owner));
            motion::fold_finish_all(owner, false);
        });
    });
}
