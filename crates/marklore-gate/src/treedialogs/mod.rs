//! Library context menu, the name typed in place in the tree (`NamePrompt`,
//! drawn by `tree.rs`), file operation dialogs (`AskCreateIndex`,
//! `PickFolder`, `AskLinks`, `ConfirmTrash`), and toast banner matching
//! Electron's `src/library.js`, `src/tree-dialogs.js`, and `src/menus.js`.
//!
//! Adapted from:
//! - Gate `dialog.rs` (`Dialog`, `DialogFocus`, `scrim`, `ButtonTone`) and
//!   `ctxmenu.rs` (`place_menu`, `row_h`, `SEP_H`, `PAD`, `BORDER`, `EDGE`).
//! - Ely-GPUI-Components `lists/tree/{mod,row}.rs` (MIT): a row's rename
//!   box, taken on Enter or when it loses focus.

mod reports;
mod queue;
mod queued_paths;
pub(crate) use queued_paths::MovedSince;
mod render;
#[cfg(test)]
pub(crate) mod tests;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, Focusable, KeyBinding, Pixels,
    Point, ScrollHandle, Size, Subscription, Window, actions, px, size,
};
use marklore_core::i18n::{t, tf};
use marklore_core::treeops::{
    self, AffectedNote, FolderOption, MovePlan, RenamePlan, UndoBatch,
};

use crate::ctxmenu::{BORDER, ListEdge, ListStep, PAD, SEP_H, step_list_cursor};
use crate::editor::OpenDisposition;
use crate::find::SearchEvent;
use crate::shell::Shell;

pub(crate) use reports::{AppliedOutcome, SaveOutcome, SaveReport, save_report_outcome};
#[cfg(test)]
pub(crate) use tests::suite::tree_write_test_guard;
pub(crate) use queue::{
    AiEditApply, CreateIndexAfter, EditorApply, EditorWrite, IndexWritten,
    PendingDraftUndoUpdate, SaveAfter, ShellApply, TreeOpJob, TreeWriteQueue,
    enqueue_tree_op_deferred, not_linked_notice, open_create_index_for_editor,
    reload_clean_editor, remap_queued_paths, remap_tabs_for_moves, sync_ai_moves,
};

pub(crate) fn should_stamp_save_as_target(target: &Path) -> bool {
    !crate::diffview::is_diff(target)
}

pub(crate) fn should_index_saved_file(target: &Path) -> bool {
    !crate::diffview::is_diff(target)
}

actions!(
    tree_menu,
    [
        TreeMenuUp,
        TreeMenuDown,
        TreeMenuHome,
        TreeMenuEnd,
        TreeMenuConfirm,
        TreeMenuOpenNewTab,
        TreeMenuClose,
        TreeRenameKey,
        TreeTrashKey,
        PickFolderTab,
        PickFolderShiftTab
    ]
);

pub fn bind_keys(cx: &mut App) {
    let mc = Some("TreeContextMenu");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", TreeMenuUp, mc),
        KeyBinding::new("down", TreeMenuDown, mc),
        KeyBinding::new("home", TreeMenuHome, mc),
        KeyBinding::new("end", TreeMenuEnd, mc),
        KeyBinding::new("enter", TreeMenuConfirm, mc),
        KeyBinding::new("ctrl-enter", TreeMenuOpenNewTab, mc),
        KeyBinding::new("space", TreeMenuConfirm, mc),
        KeyBinding::new("escape", TreeMenuClose, mc),
    ]);
    let tc = Some("LibraryTree");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("f2", TreeRenameKey, tc),
        KeyBinding::new("delete", TreeTrashKey, tc),
    ]);
    let pf = Some("PickFolderDialog");
    let pfi = Some("PickFolderDialog > TreeInput");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", crate::find::Up, pfi),
        KeyBinding::new("down", crate::find::Down, pfi),
        KeyBinding::new("shift-tab", PickFolderShiftTab, pfi),
        KeyBinding::new("tab", PickFolderTab, pf),
        KeyBinding::new("shift-tab", PickFolderShiftTab, pf),
    ]);
}

pub(super) const TREE_MENU_W: f32 = 200.0;
pub(super) const TREE_MENU_WIDE_W: f32 = 248.0;

#[derive(Debug, Clone)]
pub struct TreeMenuTarget {
    pub path: PathBuf,
    pub name: String,
    pub folder: PathBuf,
    pub is_dir: bool,
    pub top: Option<TreeTop>,
    pub is_index: bool,
    pub index_path: Option<PathBuf>,
    pub heading: Option<String>,
    pub mismatch: bool,
    pub missing_count: usize,
    pub has_subpages: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeTop {
    Outside,
    Library { at: usize, len: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeMenuAction {
    Open,
    OpenIndex,
    CreateIndex,
    CopyLink,
    CopyIndexLink,
    FocusFolder,
    CreateChildPage,
    CreateNote,
    CreateFolder,
    Rename,
    UnifyNames,
    MoveTo,
    RepairIndex,
    ExportFolder,
    ExportSubpages,
    RevealInExplorer,
    RevealIndexInExplorer,
    AddRoot,
    MoveRoot(isize),
    RemoveRoot,
    ToggleExclude,
    UndoLastMove,
    MoveToTrash,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeMenuEntry {
    Item {
        id: &'static str,
        label: &'static str,
        detail: Option<String>,
        action: TreeMenuAction,
        disabled: bool,
    },
    Separator,
}

pub(super) fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        t("在访达中显示")
    } else {
        t("在资源管理器中显示")
    }
}

fn reveal_index_label() -> &'static str {
    if cfg!(target_os = "macos") {
        t("在访达中显示目录文件")
    } else {
        t("在资源管理器中显示目录文件")
    }
}

pub(super) fn trash_label() -> &'static str {
    if cfg!(target_os = "macos") {
        t("移到废纸篓")
    } else {
        t("移到回收站")
    }
}

pub fn build_tree_menu_entries(
    target: &TreeMenuTarget,
    last_move: Option<&UndoBatch>,
    excluded: &[String],
) -> Vec<TreeMenuEntry> {
    let undo_entry = TreeMenuEntry::Item {
        id: "tree-ctx-undo",
        label: t("撤销上次改名/移动"),
        detail: last_move.map(UndoBatch::detail),
        action: TreeMenuAction::UndoLastMove,
        disabled: last_move.is_none(),
    };

    if !target.is_dir {
        let own = !target.is_index;
        let mut items = vec![
            TreeMenuEntry::Item {
                id: "tree-ctx-open",
                label: t("打开"),
                detail: None,
                action: TreeMenuAction::Open,
                disabled: false,
            },
            TreeMenuEntry::Item {
                id: "tree-ctx-copy-link",
                label: t("复制链接"),
                detail: None,
                action: TreeMenuAction::CopyLink,
                disabled: false,
            },
            TreeMenuEntry::Separator,
            TreeMenuEntry::Item {
                id: "tree-ctx-new-child",
                label: t("新建子页"),
                detail: None,
                action: TreeMenuAction::CreateChildPage,
                disabled: !own,
            },
            TreeMenuEntry::Item {
                id: "tree-ctx-rename",
                label: t("重命名…"),
                detail: None,
                action: TreeMenuAction::Rename,
                disabled: false,
            },
        ];
        if target.mismatch {
            items.push(TreeMenuEntry::Item {
                id: "tree-ctx-unify",
                label: t("统一名字…"),
                detail: None,
                action: TreeMenuAction::UnifyNames,
                disabled: false,
            });
        }
        items.push(TreeMenuEntry::Item {
            id: "tree-ctx-move",
            label: t("移动到…"),
            detail: None,
            action: TreeMenuAction::MoveTo,
            disabled: !own,
        });
        if target.is_index {
            items.push(TreeMenuEntry::Item {
                id: "tree-ctx-repair-index",
                label: t("修复不存在的条目…"),
                detail: None,
                action: TreeMenuAction::RepairIndex,
                disabled: target.missing_count == 0,
            });
        }
        items.push(TreeMenuEntry::Item {
            id: "tree-ctx-reveal",
            label: reveal_label(),
            detail: None,
            action: TreeMenuAction::RevealInExplorer,
            disabled: false,
        });
        if target.has_subpages {
            items.push(TreeMenuEntry::Item {
                id: "tree-ctx-export-subpages",
                label: t("导出此页及子页…"),
                detail: None,
                action: TreeMenuAction::ExportSubpages,
                disabled: false,
            });
        }
        items.extend([
            TreeMenuEntry::Separator,
            undo_entry,
            TreeMenuEntry::Separator,
            TreeMenuEntry::Item {
                id: "tree-ctx-trash",
                label: trash_label(),
                detail: None,
                action: TreeMenuAction::MoveToTrash,
                disabled: false,
            },
        ]);
        return items;
    }

    let focus_folder_entry = TreeMenuEntry::Item {
        id: "tree-ctx-focus-folder",
        label: t("聚焦此文件夹"),
        detail: None,
        action: TreeMenuAction::FocusFolder,
        disabled: false,
    };
    let export_folder_entry = TreeMenuEntry::Item {
        id: "tree-ctx-export-folder",
        label: t("导出文件夹…"),
        detail: None,
        action: TreeMenuAction::ExportFolder,
        disabled: false,
    };
    let unify_folder_entry = TreeMenuEntry::Item {
        id: "tree-ctx-unify",
        label: t("统一名字…"),
        detail: Some(t("文件名、目录条目和标题统一为笔记的标题").to_string()),
        action: TreeMenuAction::UnifyNames,
        disabled: false,
    };

    let mut dir_index_head = Vec::new();
    let mut dir_index_files = Vec::new();
    if target.index_path.is_some() {
        dir_index_head.push(TreeMenuEntry::Item {
            id: "tree-ctx-open-index",
            label: t("打开目录"),
            detail: None,
            action: TreeMenuAction::OpenIndex,
            disabled: false,
        });
        if target.missing_count > 0 {
            dir_index_head.push(TreeMenuEntry::Item {
                id: "tree-ctx-repair-index",
                label: t("修复不存在的条目…"),
                detail: None,
                action: TreeMenuAction::RepairIndex,
                disabled: false,
            });
        }
        dir_index_files.push(TreeMenuEntry::Item {
            id: "tree-ctx-reveal-index",
            label: reveal_index_label(),
            detail: None,
            action: TreeMenuAction::RevealIndexInExplorer,
            disabled: false,
        });
        dir_index_files.push(TreeMenuEntry::Item {
            id: "tree-ctx-copy-index-link",
            label: t("复制目录链接"),
            detail: None,
            action: TreeMenuAction::CopyIndexLink,
            disabled: false,
        });
    } else if !matches!(target.top, Some(TreeTop::Outside)) {
        dir_index_head.push(TreeMenuEntry::Item {
            id: "tree-ctx-create-index",
            label: t("建立 _目录.md"),
            detail: None,
            action: TreeMenuAction::CreateIndex,
            disabled: false,
        });
    }

    if let Some(top) = target.top {
        let mut items = dir_index_head;
        items.extend([
            focus_folder_entry,
            TreeMenuEntry::Item {
                id: "tree-ctx-new-note",
                label: t("新建笔记"),
                detail: None,
                action: TreeMenuAction::CreateNote,
                disabled: false,
            },
            TreeMenuEntry::Item {
                id: "tree-ctx-new-folder",
                label: t("新建文件夹"),
                detail: None,
                action: TreeMenuAction::CreateFolder,
                disabled: false,
            },
            TreeMenuEntry::Separator,
            TreeMenuEntry::Item {
                id: "tree-ctx-reveal",
                label: reveal_label(),
                detail: None,
                action: TreeMenuAction::RevealInExplorer,
                disabled: false,
            },
        ]);
        items.extend(dir_index_files);
        items.push(export_folder_entry);
        let root_item = |id, label, action, disabled, detail| TreeMenuEntry::Item {
            id, label, action, disabled, detail,
        };
        match top {
            TreeTop::Outside => items.push(root_item("tree-ctx-add-root", t("加入笔记库"), TreeMenuAction::AddRoot, false, None)),
            TreeTop::Library { at, len } => items.extend([
                TreeMenuEntry::Separator,
                root_item("tree-ctx-root-up", t("上移"), TreeMenuAction::MoveRoot(-1), at == 0, None),
                root_item("tree-ctx-root-down", t("下移"), TreeMenuAction::MoveRoot(1), at + 1 == len, None),
                root_item("tree-ctx-remove-root", t("移出笔记库"), TreeMenuAction::RemoveRoot, false, Some(t("只是不再列出，文件不会删除").into())),
                TreeMenuEntry::Separator,
                unify_folder_entry,
                undo_entry,
            ]),
        }
        return items;
    }

    let mut items = dir_index_head;
    items.extend([
        focus_folder_entry,
        TreeMenuEntry::Item {
            id: "tree-ctx-new-note",
            label: t("新建笔记"),
            detail: None,
            action: TreeMenuAction::CreateNote,
            disabled: false,
        },
        TreeMenuEntry::Item {
            id: "tree-ctx-new-folder",
            label: t("新建文件夹"),
            detail: None,
            action: TreeMenuAction::CreateFolder,
            disabled: false,
        },
        TreeMenuEntry::Separator,
        TreeMenuEntry::Item {
            id: "tree-ctx-rename",
            label: t("重命名…"),
            detail: None,
            action: TreeMenuAction::Rename,
            disabled: false,
        },
        TreeMenuEntry::Item {
            id: "tree-ctx-move",
            label: t("移动到…"),
            detail: None,
            action: TreeMenuAction::MoveTo,
            disabled: false,
        },
        TreeMenuEntry::Item {
            id: "tree-ctx-reveal",
            label: reveal_label(),
            detail: None,
            action: TreeMenuAction::RevealInExplorer,
            disabled: false,
        },
    ]);
    items.extend(dir_index_files);
    items.push(export_folder_entry);
    items.extend([
        {
            let own = marklore_core::excluded::is_own_excluded(excluded, &target.path);
            let ancestor = !own && marklore_core::excluded::is_excluded_path(excluded, &target.path);
            TreeMenuEntry::Item {
                id: "tree-ctx-exclude",
                label: if own {
                    t("恢复参与搜索和反向链接")
                } else if ancestor {
                    t("上级文件夹已不参与搜索")
                } else {
                    t("不参与搜索和反向链接")
                },
                detail: None,
                action: TreeMenuAction::ToggleExclude,
                disabled: ancestor,
            }
        },
        TreeMenuEntry::Separator,
        unify_folder_entry,
        undo_entry,
        TreeMenuEntry::Separator,
        TreeMenuEntry::Item {
            id: "tree-ctx-trash",
            label: trash_label(),
            detail: None,
            action: TreeMenuAction::MoveToTrash,
            disabled: false,
        },
    ]);
    items
}

pub(super) fn tree_menu_size(entries: &[TreeMenuEntry]) -> (f32, Size<Pixels>) {
    let has_detail = entries
        .iter()
        .any(|e| matches!(e, TreeMenuEntry::Item { detail: Some(_), .. }));
    let w = if has_detail { TREE_MENU_WIDE_W } else { TREE_MENU_W };
    let mut h = 2.0 * (PAD + BORDER);
    for entry in entries {
        h += match entry {
            TreeMenuEntry::Item { detail: Some(_), .. } => crate::ctxmenu::detail_row_h(),
            TreeMenuEntry::Item { detail: None, .. } => crate::ctxmenu::row_h(),
            TreeMenuEntry::Separator => SEP_H,
        };
    }
    (w, size(px(w), px(h)))
}

pub(super) fn is_menu_entry_enabled(entry: &TreeMenuEntry) -> bool {
    matches!(entry, TreeMenuEntry::Item { disabled: false, .. })
}

#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub fn find_tree_menu_entry(entries: &[TreeMenuEntry], name: &str) -> Option<usize> {
    let needle = name.trim();
    let lower = needle.to_ascii_lowercase();
    entries.iter().enumerate().find_map(|(i, e)| {
        let TreeMenuEntry::Item { label, action, disabled: false, .. } = e else {
            return None;
        };
        let matched = *label == needle
            || match action {
                TreeMenuAction::Open => lower == "open",
                TreeMenuAction::OpenIndex => lower == "open-index" || lower == "open index",
                TreeMenuAction::CreateIndex => lower == "create-index" || lower == "create index",
                TreeMenuAction::CopyLink => lower == "copy-link" || lower == "copy link",
                TreeMenuAction::CopyIndexLink => {
                    lower == "copy-index-link" || lower == "copy index link"
                }
                TreeMenuAction::FocusFolder => lower == "focus" || lower == "focus-folder",
                TreeMenuAction::CreateChildPage => {
                    lower == "new-child" || lower == "new child" || lower == "create-child"
                }
                TreeMenuAction::CreateNote => lower == "new-note" || lower == "new note",
                TreeMenuAction::CreateFolder => lower == "new-folder" || lower == "new folder",
                TreeMenuAction::Rename => lower == "rename" || needle == "重命名", // i18n-ignore
                TreeMenuAction::UnifyNames => {
                    lower == "unify" || lower == "unify-names" || needle == "统一名字" // i18n-ignore
                }
                TreeMenuAction::MoveTo => lower == "move" || lower == "move-to" || needle == "移动到", // i18n-ignore
                TreeMenuAction::RepairIndex => {
                    lower == "repair-index"
                        || lower == "repair"
                        || needle == "修复不存在的条目" // i18n-ignore
                }
                TreeMenuAction::ExportFolder => {
                    lower == "export-folder" || needle == "导出文件夹" // i18n-ignore
                }
                TreeMenuAction::ExportSubpages => {
                    lower == "export-subpages" || needle == "导出此页及子页" // i18n-ignore
                }
                TreeMenuAction::RevealInExplorer => lower == "reveal",
                TreeMenuAction::RevealIndexInExplorer => {
                    lower == "reveal-index" || lower == "reveal index"
                }
                TreeMenuAction::AddRoot | TreeMenuAction::MoveRoot(_) | TreeMenuAction::RemoveRoot => false,
                TreeMenuAction::ToggleExclude => {
                    lower == "exclude"
                        || lower == "toggle-exclude"
                        || lower == "restore-exclude"
                        || needle == "不参与搜索和反向链接" // i18n-ignore
                        || needle == "恢复参与搜索和反向链接" // i18n-ignore
                }
                TreeMenuAction::UndoLastMove => lower == "undo" || lower == "undo-move",
                TreeMenuAction::MoveToTrash => {
                    lower == "trash" || lower == "delete" || lower == "move-to-trash"
                }
            };
        matched.then_some(i)
    })
}

pub struct TreeMenuState {
    pub pos: Point<Pixels>,
    pub target: TreeMenuTarget,
    pub items: Vec<TreeMenuEntry>,
    pub selected: Option<usize>,
    pub focus: FocusHandle,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    cancel_focus: Option<FocusHandle>,
    previous_focus: Option<FocusHandle>,
    pub(crate) probe_id: u64,
    pub(crate) probe_pending: bool,
    pub(super) _probe: Option<gpui::Task<()>>,
    pub(super) _subs: Vec<Subscription>,
}

impl TreeMenuState {
    pub(crate) fn select_first(&mut self) {
        self.selected = crate::ctxmenu::edge_menu_index(&self.items, false, is_menu_entry_enabled);
    }
}

/// The target and the draft probe can both read the editor that received the press.
pub(crate) fn defer_library_menu(
    owner: gpui::WeakEntity<Shell>, path: PathBuf, is_dir: bool, pos: Point<Pixels>,
    keyboard: bool, window: &mut Window, cx: &mut App,
) {
    window.defer(cx, move |w, cx| {
        let _ = owner.update(cx, |s, cx| {
            if s.blocks_shell_keys(cx) || s.library_root_for(&path).is_none() {
                return;
            }
            let top = s.tree.as_ref().is_some_and(|t| t.roots.index_of(&path).is_some());
            if let Some(target) = s.menu_target(&path, top, is_dir, cx) {
                if keyboard {
                    s.note_peek().update(cx, |p, cx| p.close_contents(None, cx));
                }
                s.open_path_menu(target, pos, None, w, cx);
                if keyboard && let Some(menu) = &mut s.tree_menu {
                    menu.select_first();
                }
            }
        });
    });
}

static TREE_MENU_PROBE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Debug, Clone)]
pub enum NamePromptKind {
    CreateNote,
    CreateFolder,
    CreateChildPage { under_name: String },
    Rename { old_name: String, is_dir: bool },
}

#[derive(Debug, Clone)]
pub struct IndexRenameOrigin {
    pub editor_id: gpui::EntityId,
    pub(crate) request: crate::indexview::RenameRequest,
    pub folder: PathBuf,
    pub page: PathBuf,
    pub scan: std::sync::Arc<marklore_core::index_list::IndexScan>,
    pub entry: usize,
    pub index_old_name: Option<String>,
    pub file_id: Option<treeops::FileIdentity>,
    pub undo_move_id: Option<u64>,
    pub focus_line: usize,
}

#[derive(Debug, Clone)]
pub enum PendingLinkOp {
    Rename(RenamePlan, Option<IndexRenameOrigin>),
    Move(MovePlan),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskLinksKind {
    Rename,
    Move,
}

pub struct TreeIndexRequest {
    pub source: PathBuf,
    pub edit: treeops::IndexEdit,
    pub keep_focus: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickFolderFocus {
    Input,
    Cancel,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskLinksFocus {
    Children,
    Cancel,
    Only,
    Ok,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskUnifyFocus {
    Deep,
    Cancel,
    Ok,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickIndexIssueFocus {
    Cancel,
    Ok,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskIndexRepairFocus {
    Remove,
    Cancel,
    Create,
    Relocate,
}

use crate::dialog::step_focus_stops;

impl PickFolderFocus {
    pub(crate) fn step(self, backward: bool, has_candidates: bool, footer_only: bool) -> Self {
        let avail = |s| match s {
            Self::Input => !footer_only,
            Self::Cancel => true,
            Self::Move => has_candidates,
        };
        if footer_only && !avail(self) {
            return self;
        }
        step_focus_stops(&[Self::Input, Self::Cancel, Self::Move], self, backward, avail)
    }

    pub(crate) fn clamp(self, has_candidates: bool) -> Self {
        if !has_candidates && self == Self::Move {
            Self::Cancel
        } else {
            self
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Cancel => "cancel",
            Self::Move => "move",
        }
    }
}

impl AskLinksFocus {
    pub(crate) fn step(self, backward: bool, has_children: bool, has_only: bool, footer_only: bool) -> Self {
        let avail = |s| match s {
            Self::Children => !footer_only && has_children,
            Self::Cancel | Self::Ok => true,
            Self::Only => has_only,
        };
        if footer_only && !avail(self) {
            return self;
        }
        step_focus_stops(&[Self::Children, Self::Cancel, Self::Only, Self::Ok], self, backward, avail)
    }

    pub(crate) fn clamp(self, has_children: bool, has_only: bool) -> Self {
        if (self == Self::Children && !has_children) || (self == Self::Only && !has_only) {
            Self::Ok
        } else {
            self
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Children => "children",
            Self::Cancel => "cancel",
            Self::Only => "only",
            Self::Ok => "ok",
        }
    }
}

impl AskUnifyFocus {
    pub(crate) fn initial(has_notes: bool) -> Self {
        if has_notes { Self::Ok } else { Self::Cancel }
    }

    pub(crate) fn step(self, backward: bool, has_deep: bool, has_notes: bool, footer_only: bool) -> Self {
        let avail = |s| match s {
            Self::Deep => !footer_only && has_deep,
            Self::Cancel => true,
            Self::Ok => has_notes,
        };
        if footer_only && !avail(self) {
            return self;
        }
        step_focus_stops(&[Self::Deep, Self::Cancel, Self::Ok], self, backward, avail)
    }

    pub(crate) fn clamp(self, has_deep: bool, has_notes: bool) -> Self {
        if (self == Self::Deep && !has_deep) || (self == Self::Ok && !has_notes) {
            Self::initial(has_notes)
        } else {
            self
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Deep => "deep",
            Self::Cancel => "cancel",
            Self::Ok => "ok",
        }
    }
}

impl PickIndexIssueFocus {
    pub(crate) fn initial(has_issues: bool) -> Self {
        if has_issues { Self::Ok } else { Self::Cancel }
    }

    pub(crate) fn step(self, backward: bool, has_issues: bool) -> Self {
        step_focus_stops(&[Self::Cancel, Self::Ok], self, backward, |s| {
            s == Self::Cancel || has_issues
        })
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Ok => "ok",
        }
    }
}

impl AskIndexRepairFocus {
    pub(crate) fn initial(creatable: bool, has_candidates: bool) -> Self {
        if has_candidates {
            Self::Relocate
        } else if creatable {
            Self::Create
        } else {
            Self::Cancel
        }
    }

    pub(crate) fn step(self, backward: bool, creatable: bool, has_candidates: bool) -> Self {
        step_focus_stops(
            &[Self::Remove, Self::Cancel, Self::Create, Self::Relocate],
            self,
            backward,
            |s| match s {
                Self::Remove | Self::Cancel => true,
                Self::Create => creatable,
                Self::Relocate => has_candidates,
            },
        )
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Remove => "remove",
            Self::Cancel => "cancel",
            Self::Create => "create",
            Self::Relocate => "relocate",
        }
    }
}

pub enum TreeDialog {
    /// A name typed in place in the tree (Electron library.js askName):
    /// Enter or a click elsewhere takes it, Esc cancels; another window leaves it open.
    NamePrompt {
        kind: NamePromptKind,
        folder: PathBuf,
        initial: String,
        _left: [Subscription; 2],
    },
    AskCreateIndex {
        folder: PathBuf,
        folder_name: String,
        under_name: String,
        after: Option<TreeIndexRequest>,
        upgrade_editor: Option<gpui::EntityId>,
    },
    PickFolder {
        source_path: PathBuf,
        source_name: String,
        all_folders: Vec<FolderOption>,
        filtered: Vec<FolderOption>,
        selected_ix: usize,
        scroll: ScrollHandle,
        last_query: String,
        kb_focus: PickFolderFocus,
    },
    AskLinks {
        kind: AskLinksKind,
        title: String,
        children: Vec<String>,
        children_checked: bool,
        children_error: Option<String>,
        affected: Vec<AffectedNote>,
        affected_with: Vec<AffectedNote>,
        pending: PendingLinkOp,
        kb_focus: AskLinksFocus,
    },
    ConfirmTrash {
        target_path: PathBuf,
        name: String,
        is_dir: bool,
    },
    AskUnify {
        folder: PathBuf,
        folder_name: String,
        only: Option<String>,
        note_title: Option<String>,
        deep: bool,
        plan: treeops::UnifyPlan,
        scroll: ScrollHandle,
        kb_focus: AskUnifyFocus,
    },
    PickIndexIssue {
        index_file: PathBuf,
        index_text: String,
        issues: Vec<treeops::MissingIndexEntry>,
        selected_ix: usize,
        scroll: ScrollHandle,
        kb_focus: PickIndexIssueFocus,
    },
    AskIndexRepair {
        index_file: PathBuf,
        entry: treeops::MissingIndexEntry,
        rel: String,
        candidates: Vec<treeops::IndexRepairCandidate>,
        creatable: bool,
        selected_ix: usize,
        scroll: ScrollHandle,
        kb_focus: AskIndexRepairFocus,
    },
}

impl TreeDialog {
    pub(super) fn pick_folder_hierarchy(&self) -> Option<crate::indexrow::HierarchyList> {
        let Self::PickFolder { filtered, scroll, .. } = self else { return None };
        let rows = filtered.iter().map(|f| crate::indexrow::HierarchyRow::flat(f.rel.clone())).collect();
        Some(crate::indexrow::HierarchyList::fixed(scroll.clone(), rows))
    }

    pub(super) fn picker_selection_mut(&mut self) -> Option<(usize, &mut usize, &ScrollHandle)> {
        match self {
            Self::PickFolder { filtered, selected_ix, scroll, .. } => {
                Some((filtered.len(), selected_ix, scroll))
            }
            Self::PickIndexIssue { issues, selected_ix, scroll, .. } => {
                Some((issues.len(), selected_ix, scroll))
            }
            Self::AskIndexRepair { candidates, selected_ix, scroll, .. } => {
                Some((candidates.len(), selected_ix, scroll))
            }
            _ => None,
        }
    }
}

pub struct ShellToast {
    pub message: String,
    pub move_id: Option<u64>,
    pub gen_id: u64,
}

/// Saves the undo record that stays after a rename or move, with what its drafts took (`updates`).
/// None when there is none to keep: the one saved ahead is removed.
fn save_last_move(
    mut undo: Option<UndoBatch>,
    updates: Vec<PendingDraftUndoUpdate>,
    backups: &Path,
    file: &Path,
) -> (Option<UndoBatch>, Option<String>) {
    let updates: Vec<_> = updates.into_iter().map(|u| (u.path, u.live_before, u.applied)).collect();
    let saved = match &mut undo {
        Some(undo) => undo.apply_draft_updates_and_save(&updates, backups, file),
        None => UndoBatch::forget(file)
            .map_err(|e| tf!("之前的撤销记录也未能作废（{e}），请勿用它撤销", e => e)),
    };
    (undo, saved.err())
}

pub(crate) fn save_as_overwrite_id(
    chosen: &Path,
    resolved: &Path,
    picker_overwrite: Option<treeops::FileIdentity>,
) -> Option<treeops::FileIdentity> {
    picker_overwrite.filter(|_| resolved == chosen)
}

pub(crate) fn same_path_save_as_overwrite_id(
    chosen: &Path,
    target: &Path,
    picker_overwrite: Option<treeops::FileIdentity>,
    has_conflict: bool,
    allow_unconfirmed_conflict: bool,
) -> Option<Option<treeops::FileIdentity>> {
    let has_openable_ext = chosen
        .file_name()
        .is_some_and(|n| treeops::openable_extension(&n.to_string_lossy()).is_some());
    if !has_openable_ext {
        return None;
    }
    if let Some(id) = picker_overwrite {
        return Some(Some(id));
    }
    (has_conflict && allow_unconfirmed_conflict).then(|| treeops::path_identity(target))
}

fn copy_note_link_and_toast(shell: &mut Shell, path: &Path, cx: &mut Context<Shell>) {
    let (md_link, label) = treeops::copy_note_link(path);
    crate::editor::copy_text_or_test(&md_link, cx);
    shell.show_toast(tf!("已复制指向“{label}”的链接", label => label), false, cx);
}

fn reveal_path_in_explorer(
    shell: &mut Shell,
    path: &Path,
    is_dir: bool,
    cx: &mut Context<Shell>,
) {
    if let Err(e) = treeops::reveal_in_explorer(path, is_dir, crate::links::is_script_mode()) {
        shell.show_toast(e, false, cx);
    } else if crate::links::is_script_mode() {
        crate::log(&format!("reveal {}", marklore_core::paths::strip_verbatim_prefix(&path.to_string_lossy())));
    }
}

pub(crate) const fn show_toast_duration_ms(can_undo: bool) -> u64 {
    crate::shell::toast_duration_ms(can_undo)
}

impl Shell {
    pub(crate) fn show_toast(
        &mut self,
        message: impl Into<String>,
        can_undo: bool,
        cx: &mut Context<Self>,
    ) {
        self.toast_gen = self.toast_gen.wrapping_add(1);
        let gen_id = self.toast_gen;
        self.toast = Some(ShellToast {
            message: message.into(),
            move_id: self.last_move_token().filter(|_| can_undo),
            gen_id,
        });
        cx.notify();
        let duration_ms = show_toast_duration_ms(can_undo);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(duration_ms))
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.toast.as_ref().is_some_and(|t| t.gen_id == gen_id) {
                    s.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn collect_open_drafts(&self, cx: &gpui::App) -> std::collections::HashMap<String, String> {
        let mut drafts = std::collections::HashMap::new();
        for tab in &self.tabs {
            if let Some(text) = tab.open_draft_text(cx) {
                drafts.insert(treeops::path_key(&tab.path.to_string_lossy()), text);
            }
        }
        drafts
    }

    pub(crate) fn tree_target_for_path(
        &self,
        path: &Path,
        cx: &gpui::App,
    ) -> Option<TreeMenuTarget> {
        let tree = self.tree.as_ref()?;
        let top = tree.outside.as_deref() == Some(path) || tree.roots.index_of(path).is_some();
        self.tree_target_for_row(path, top, cx)
    }

    pub(crate) fn tree_target_for_row(&self, path: &Path, top: bool, cx: &gpui::App) -> Option<TreeMenuTarget> {
        self.menu_target(path, top, top || path.is_dir(), cx)
    }

    fn menu_target(&self, path: &Path, top: bool, is_dir: bool, cx: &App) -> Option<TreeMenuTarget> {
        let tree = self.tree.as_ref()?;
        let top = if top && tree.outside.as_deref() == Some(path) {
            Some(TreeTop::Outside)
        } else if top {
            tree.roots.index_of(path).map(|at| TreeTop::Library { at, len: tree.roots.paths().count() })
        } else {
            None
        };
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let folder = if top.is_some() { path } else { path.parent()? }.to_path_buf();
        let is_index = !is_dir && treeops::is_index_name(&name);
        let heading = if !is_dir && !is_index {
            self.tabs
                .iter()
                .find(|t| !t.untitled && !t.is_start() && t.path == path)
                .and_then(|t| t.in_memory_text(cx))
                .as_deref()
                .and_then(treeops::leading_heading)
                .map(|lh| lh.raw)
        } else {
            None
        };
        let cached_title = (!is_dir && !is_index && heading.is_none())
            .then(|| tree.title_of(path).map(str::to_string))
            .flatten();
        let mismatch = !is_dir
            && !is_index
            && heading
                .as_deref()
                .map(treeops::plain_title)
                .or(cached_title)
                .is_some_and(|title| !title.is_empty() && !treeops::file_matches(&title, &name));
        let index_path = if is_dir {
            tree.index_path_for_folder(path)
        } else {
            None
        };
        let missing_count = if is_index {
            tree.missing_count_for(path)
        } else if is_dir {
            tree.missing_count_for_folder(path)
        } else {
            0
        };
        let has_subpages = if !is_dir && !is_index {
            let wanted = name.to_lowercase();
            let open_index_text = tree.index_path_for_folder(&folder).and_then(|idx_p| {
                self.tabs
                    .iter()
                    .find(|t| !t.untitled && !t.is_start() && t.path == idx_p)
                    .and_then(|t| t.in_memory_text(cx))
            });
            open_index_text.is_some_and(|txt| {
                marklore_core::index_list::scan_index(&txt)
                    .entries
                    .iter()
                    .find(|e| e.name.as_deref().is_some_and(|n| n.to_lowercase() == wanted))
                    .is_some_and(|e| !e.children.is_empty())
            })
        } else {
            false
        };
        Some(TreeMenuTarget {
            path: path.to_path_buf(),
            name,
            folder,
            is_dir,
            top,
            is_index,
            index_path,
            heading,
            mismatch,
            missing_count,
            has_subpages,
        })
    }

    pub(crate) fn open_tree_menu(
        &mut self,
        target: TreeMenuTarget,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cancel_focus = self.tree.as_mut().map(|tree| {
            tree.selected_row = Some(target.path.clone());
            tree.focus.clone()
        });
        self.open_path_menu(target, pos, cancel_focus, window, cx);
    }

    fn open_path_menu(
        &mut self, target: TreeMenuTarget, pos: Point<Pixels>, cancel_focus: Option<FocusHandle>,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        // Gives the keys back to what had them before the tab's menu.
        self.close_tab_menu(true, window, cx);
        let previous_focus = match self.tree_menu.take() {
            Some(menu) if menu.focus.is_focused(window) => menu.previous_focus,
            _ => window.focused(cx),
        };
        self.hide_tab_preview(None, cx);
        let excluded = crate::settings::current().search_exclude;
        let items = build_tree_menu_entries(&target, self.tree_queue.last_move(), &excluded);
        self.capture_focus_origin(window, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);

        let blur_sub = cx.on_blur(&focus, window, |s, w, cx| {
            s.close_tree_menu(false, w, cx);
        });
        let act_sub = cx.observe_window_activation(window, |s, w, cx| {
            if !w.is_window_active() {
                s.close_tree_menu(false, w, cx);
            }
        });

        let need_heading = !target.is_dir && !target.is_index && target.heading.is_none();
        let need_subpages = !target.is_dir && !target.is_index;
        let need_folder_index = target.is_dir
            && self
                .tree
                .as_ref()
                .is_none_or(|t| t.folder_index_info(&target.path).is_none());
        let probe_id = TREE_MENU_PROBE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let probe_task = (need_heading || need_subpages || need_folder_index).then(|| {
            let probe_target = target.clone();
            let drafts = self.collect_open_drafts(cx);
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        queue::probe_tree_menu_target_capped(
                            &probe_target,
                            need_heading,
                            need_subpages,
                            need_folder_index,
                            &drafts,
                        )
                    })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    let excluded = crate::settings::current().search_exclude;
                    let last_move = shell.tree_queue.last_move();
                    let Some(menu) = &mut shell.tree_menu else {
                        return;
                    };
                    if menu.probe_id != probe_id {
                        return;
                    }
                    let selected_action = menu.selected.and_then(|ix| match menu.items.get(ix) {
                        Some(TreeMenuEntry::Item { action, .. }) => Some(*action),
                        _ => None,
                    });
                    menu.target.heading = result.heading;
                    menu.target.mismatch = result.mismatch;
                    menu.target.index_path = result.index_path;
                    menu.target.missing_count = result.missing_count;
                    menu.target.has_subpages = result.has_subpages;
                    menu.items = build_tree_menu_entries(&menu.target, last_move, &excluded);
                    if let Some(act) = selected_action {
                        menu.selected = menu.items.iter().position(|e| {
                            matches!(e, TreeMenuEntry::Item { action, disabled: false, .. } if *action == act)
                        });
                    }
                    menu.probe_pending = false;
                    cx.notify();
                });
            })
        });

        self.tree_menu = Some(TreeMenuState {
            pos,
            target,
            items,
            selected: None,
            focus,
            cancel_focus,
            previous_focus,
            bounds: Rc::new(Cell::new(None)),
            probe_id,
            probe_pending: probe_task.is_some(),
            _probe: probe_task,
            _subs: vec![blur_sub, act_sub],
        });
        cx.notify();
    }

    pub(crate) fn close_tree_menu(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(menu) = self.tree_menu.take() {
            if restore_focus || (menu.cancel_focus.is_none() && menu.focus.is_focused(window)) {
                if let Some(handle) = menu.cancel_focus.or(menu.previous_focus) {
                    window.focus(&handle, cx);
                } else {
                    self.restore_focus(window, cx);
                }
            }
            cx.notify();
        }
    }

    pub(crate) fn activate_tree_menu_entry(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.activate_tree_menu_with(ix, OpenDisposition::Default, window, cx)
    }

    fn activate_tree_menu_with(
        &mut self, ix: usize, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        let Some((action, target)) = self.tree_menu.as_ref().and_then(|m| match m.items.get(ix) {
            Some(TreeMenuEntry::Item { action, disabled: false, .. }) => {
                Some((*action, m.target.clone()))
            }
            _ => None,
        }) else {
            return false;
        };
        if disposition == OpenDisposition::NewTab && !matches!(action, TreeMenuAction::Open | TreeMenuAction::OpenIndex) {
            return false;
        }
        let menu = self.tree_menu.take().unwrap();
        cx.notify();
        self.run_tree_menu_action(action, target, disposition, window, cx);
        // A refused command can leave focus on the menu just as a copy does.
        if menu.focus.is_focused(window) {
            if let Some(handle) = menu.previous_focus {
                window.focus(&handle, cx);
            } else {
                self.restore_focus_origin(window, cx);
            }
        }
        true
    }

    fn run_tree_menu_action(&mut self, action: TreeMenuAction, target: TreeMenuTarget, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            TreeMenuAction::Open => {
                if !target.is_dir {
                    self.open(&target.path, disposition, window, cx);
                }
            }
            TreeMenuAction::OpenIndex => {
                if let Some(index_path) = target.index_path {
                    self.open(&index_path, disposition, window, cx);
                } else {
                    self.open_folder_page(target.path, disposition, window, cx);
                }
            }
            TreeMenuAction::CreateIndex => {
                if let Some(root) = self.tree_root_for(&target.path).map(Path::to_owned) {
                    queue::enqueue_tree_op(
                        self,
                        TreeOpJob::CreateIndex {
                            root,
                            folder: target.path,
                            after: CreateIndexAfter::Open,
                        },
                        window,
                        cx,
                    );
                }
            }
            TreeMenuAction::CopyLink => {
                copy_note_link_and_toast(self, &target.path, cx);
            }
            TreeMenuAction::CopyIndexLink => {
                if let Some(index_path) = target.index_path {
                    copy_note_link_and_toast(self, &index_path, cx);
                }
            }
            TreeMenuAction::FocusFolder => {
                self.show_tree_for_action(window, cx);
                if let Some(tree) = self.tree.as_mut() {
                    tree.focus_folder(target.path, cx);
                    window.focus(&tree.focus, cx);
                }
            }
            TreeMenuAction::CreateChildPage => {
                self.start_create_child_page(target.folder, target.name, window, cx);
            }
            TreeMenuAction::CreateNote => {
                self.open_name_prompt(NamePromptKind::CreateNote, target.path, "", window, cx);
            }
            TreeMenuAction::CreateFolder => {
                self.open_name_prompt(NamePromptKind::CreateFolder, target.path, "", window, cx);
            }
            TreeMenuAction::Rename => {
                let fallback_title = (!target.is_dir && !target.is_index && target.heading.is_none())
                    .then(|| self.tree.as_ref().and_then(|t| t.title_of(&target.path).map(str::to_string)))
                    .flatten();
                let initial = target
                    .heading
                    .or(fallback_title)
                    .unwrap_or_else(|| target.name.clone());
                self.open_name_prompt(
                    NamePromptKind::Rename {
                        old_name: target.name,
                        is_dir: target.is_dir,
                    },
                    target.folder,
                    &initial,
                    window,
                    cx,
                );
            }
            TreeMenuAction::UnifyNames => {
                if target.is_dir {
                    self.open_unify_dialog(&target.path, None, None, window, cx);
                } else {
                    self.start_unify_note(&target.path, window, cx);
                }
            }
            TreeMenuAction::MoveTo => {
                queue::enqueue_tree_op(self, TreeOpJob::OpenPickFolder { target }, window, cx);
            }
            TreeMenuAction::RepairIndex => {
                let folder = if target.is_dir { target.path } else { target.folder };
                queue::enqueue_tree_op(self, TreeOpJob::StartRepairIndex { folder }, window, cx);
            }
            TreeMenuAction::ExportFolder => {
                self.open_multi_export_folder(target.path, target.name, window, cx);
            }
            TreeMenuAction::ExportSubpages => {
                self.open_multi_export_subpages(target.folder, target.path, target.name, window, cx);
            }
            TreeMenuAction::RevealInExplorer => {
                reveal_path_in_explorer(self, &target.path, target.is_dir, cx);
            }
            TreeMenuAction::RevealIndexInExplorer => {
                if let Some(index_path) = target.index_path {
                    reveal_path_in_explorer(self, &index_path, false, cx);
                }
            }
            TreeMenuAction::AddRoot => {
                if let Err(e) = self.open_library(target.path, window, cx) {
                    self.show_toast(e, false, cx);
                }
                self.restore_focus(window, cx);
            }
            TreeMenuAction::MoveRoot(step) => {
                self.move_library_root(&target.path, step, cx);
                if let Some(tree) = &self.tree {
                    window.focus(&tree.focus, cx);
                }
            }
            TreeMenuAction::RemoveRoot => {
                self.remove_library_root(&target.path, cx);
                self.restore_focus(window, cx);
            }
            TreeMenuAction::ToggleExclude => {
                let mut next = crate::settings::current();
                let target_key = marklore_core::excluded::excluded_key(&target.path.to_string_lossy());
                if marklore_core::excluded::is_own_excluded(&next.search_exclude, &target.path) {
                    next.search_exclude
                        .retain(|p| marklore_core::excluded::excluded_key(p) != target_key);
                } else if !marklore_core::excluded::is_excluded_path(&next.search_exclude, &target.path) {
                    let clean = marklore_core::paths::strip_verbatim_prefix(&target.path.to_string_lossy());
                    next.search_exclude.push(clean);
                    next.search_exclude = marklore_core::excluded::normalize_excluded(&next.search_exclude);
                }
                self.apply_settings(next, window, cx);
            }
            TreeMenuAction::UndoLastMove => {
                self.perform_undo_move(window, cx);
            }
            TreeMenuAction::MoveToTrash => {
                self.start_trash(&target.path, &target.name, target.is_dir, window, cx);
            }
        }
    }

    pub(crate) fn trigger_tree_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selected) = self.tree.as_ref().and_then(|t| t.selected_row.clone()) else {
            return;
        };
        let Some(target) = self.tree_target_for_path(&selected, cx) else {
            return;
        };
        if target.top.is_some() {
            return;
        }
        let fallback_title = (!target.is_dir && !target.is_index && target.heading.is_none())
            .then(|| self.tree.as_ref().and_then(|t| t.title_of(&target.path).map(str::to_string)))
            .flatten();
        let initial = target
            .heading
            .or(fallback_title)
            .unwrap_or_else(|| target.name.clone());
        self.open_name_prompt(
            NamePromptKind::Rename { old_name: target.name, is_dir: target.is_dir },
            target.folder,
            &initial,
            window,
            cx,
        );
    }

    pub(crate) fn trigger_tree_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selected) = self.tree.as_ref().and_then(|t| t.selected_row.clone()) else {
            return;
        };
        let Some(target) = self.tree_target_for_path(&selected, cx) else {
            return;
        };
        if target.top.is_some() {
            return;
        }
        self.start_trash(&target.path, &target.name, target.is_dir, window, cx);
    }

    pub(in crate::treedialogs) fn sync_dialog_modal_flag(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if open {
            self.capture_focus_origin(window, cx);
            self.tree_menu = None;
            self.tab_ext.menu = None;
            self.hide_tab_preview(None, cx);
        }
        self.sync_shell_modal_open(open.then_some(window), cx);
    }

    /// A link question owns the queue head and can leave only by an answer
    /// or cancellation. Other dialog requests cannot replace it.
    fn present_tree_dialog(&mut self, dialog: TreeDialog) {
        if matches!(self.tree_dialog, Some(TreeDialog::AskLinks { .. })) {
            return;
        }
        if let TreeDialog::AskLinks { pending, .. } = &dialog {
            let owner = match pending {
                PendingLinkOp::Rename(_, Some(orig)) => Some(orig.editor_id),
                _ => None,
            };
            self.tree_queue.await_answer(owner);
        }
        self.tree_dialog = Some(dialog);
    }

    pub(crate) fn close_tree_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_name_prompt(cx);
        if let Some(dlg) = self.tree_dialog.take() {
            self.tree_dialog_focus.sync(false, &self.focus, window, cx);
            self.sync_dialog_modal_flag(false, window, cx);
            let answering = matches!(dlg, TreeDialog::AskLinks { .. });
            if let TreeDialog::AskLinks { pending: PendingLinkOp::Rename(_, Some(orig)), .. } = dlg {
                self.fail_index_rename(orig, Some(t("已取消改名")), None, window, cx);
            } else {
                self.restore_focus_origin(window, cx);
            }
            if answering {
                self.tree_queue.answered();
                queue::pump_tree_op_queue(self, window, cx);
            }
            cx.notify();
        }
    }

    fn show_tree_for_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_search_results_shown() {
            self.clear_library_search(cx);
        }
        self.show_sidebar(window, cx);
    }

    pub(crate) fn open_name_prompt(
        &mut self,
        kind: NamePromptKind,
        folder: PathBuf,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.tree_dialog, Some(TreeDialog::AskLinks { .. })) { return; }
        self.show_tree_for_action(window, cx);
        // Electron's askName: a box in the tree, no placeholder; the text is
        // selected up to `selectTo` (a file name without its extension).
        let select_to = match &kind {
            NamePromptKind::Rename { old_name, is_dir: false } if initial == old_name => {
                old_name.rfind('.').filter(|&dot| dot > 0).unwrap_or(old_name.len())
            }
            _ => initial.len(),
        };
        let editing = match &kind {
            NamePromptKind::CreateNote | NamePromptKind::CreateFolder => {
                crate::tree::TreeEditing::New { parent: folder.clone(), child: false }
            }
            NamePromptKind::CreateChildPage { under_name } => {
                crate::tree::TreeEditing::New { parent: folder.join(under_name), child: true }
            }
            NamePromptKind::Rename { old_name, .. } => {
                crate::tree::TreeEditing::Rename(folder.join(old_name))
            }
        };
        self.tree_input.update(cx, |f, cx| {
            f.set_placeholder("", cx);
            f.set_text_style(Some(crate::find::InputTextSize::Step(crate::shell_style::typography::ScaleStep::Sm)), false, cx);
            f.set_text(initial, cx);
            f.select_range(0..select_to, cx);
        });
        let fh = self.tree_input.read(cx).focus_handle(cx);
        let left = crate::find::input_drag::on_leave(&fh, window, cx, |s: &mut Self, w, cx| {
            if matches!(s.tree_dialog, Some(TreeDialog::NamePrompt { .. })) {
                s.submit_tree_dialog(w, cx);
            }
        });
        self.present_tree_dialog(TreeDialog::NamePrompt {
            kind,
            folder,
            initial: initial.to_string(),
            _left: left,
        });
        if let Some(tree) = &mut self.tree {
            tree.set_editing(Some(editing), cx);
        }
        self.capture_focus_origin(window, cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(in crate::treedialogs) fn end_name_prompt(&mut self, cx: &mut Context<Self>) {
        if let Some(tree) = &mut self.tree
            && tree.editing.is_some()
        {
            tree.set_editing(None, cx);
        }
    }

    pub(in crate::treedialogs) fn start_create_child_page(
        &mut self,
        folder: PathBuf,
        under_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(idx_path) = treeops::find_index_file(&folder) {
            let dirty = self.tabs.iter().any(|t| {
                treeops::path_key(&t.path.to_string_lossy())
                    == treeops::path_key(&idx_path.to_string_lossy())
                    && t.has_changes(cx)
            });
            if dirty {
                let idx_name = idx_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                self.show_toast(
                    tf!("{idx_name} 有未保存的修改，请先保存，再调整目录", idx_name => idx_name),
                    false,
                    cx,
                );
                return;
            }
            self.open_name_prompt(
                NamePromptKind::CreateChildPage { under_name },
                folder,
                "",
                window,
                cx,
            );
        } else {
            let folder_name = folder
                .file_name()
                .unwrap_or(folder.as_os_str())
                .to_string_lossy()
                .into_owned();
            self.present_tree_dialog(TreeDialog::AskCreateIndex {
                folder,
                folder_name,
                under_name,
                after: None,
                upgrade_editor: None,
            });
            self.sync_dialog_modal_flag(true, window, cx);
            self.tree_dialog_focus.sync(true, &self.focus, window, cx);
            cx.notify();
        }
    }

    pub(crate) fn start_tree_index(
        &mut self,
        request: TreeIndexRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = request.source.parent().map(Path::to_owned) else { return };
        if treeops::find_index_file(&folder).is_some() {
            self.finish_tree_index(request, window, cx);
            return;
        }
        let folder_name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned();
        self.present_tree_dialog(TreeDialog::AskCreateIndex {
            folder,
            folder_name,
            under_name: String::new(),
            after: Some(request),
            upgrade_editor: None,
        });
        self.sync_dialog_modal_flag(true, window, cx);
        self.tree_dialog_focus.sync(true, &self.focus, window, cx);
        cx.notify();
    }

    pub(crate) fn tree_ops_busy(&self) -> bool {
        self.tree_queue.is_busy()
    }

    /// For a script: whether a tree write is still going on by itself.
    #[cfg(feature = "shot")]
    pub(crate) fn tree_ops_running(&self) -> bool {
        self.tree_queue.is_busy() && !self.tree_queue.is_asking()
    }

    pub(crate) fn last_move_token(&self) -> Option<u64> {
        self.tree_queue.last_move_token()
    }

    pub(crate) fn set_save_close_active(&mut self, closing: bool) {
        self.tree_queue.set_active_save_close(closing);
    }

    pub(crate) fn cancel_save_close(&mut self, closing: bool) {
        if closing {
            self.disk.closing = false;
            self.disk.quit_after_close = false;
            self.disk.closing_session = None;
            self.tab_ext.pending_batch_close.clear();
        }
    }

    pub(crate) fn record_marklore_save(
        &mut self,
        path: &Path,
        saved_text: &str,
        id: Option<treeops::FileIdentity>,
    ) {
        if let Some(batch) = self.tree_queue.last_move_mut()
            && let Err(e) = batch.record_saved_draft_and_save(
                path,
                saved_text.as_bytes(),
                id,
                &crate::backups_dir(),
                &crate::last_move_path(),
            )
        {
            crate::log(&format!("last move not updated: {e}"));
        }
    }

    pub(crate) fn enqueue_save_editor(
        &mut self,
        editor_id: gpui::EntityId,
        rename_heading: bool,
        after: SaveAfter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.index_of(editor_id) else {
            self.abort_save_close(matches!(after, SaveAfter::ConfirmClose(_)), after.is_closing(), window, cx);
            return;
        };
        if self.tabs[ix].editor().is_none() {
            self.abort_save_close(matches!(after, SaveAfter::ConfirmClose(_)), after.is_closing(), window, cx);
            return;
        }
        if self.tabs[ix].untitled && matches!(after, SaveAfter::None) {
            self.save_as_dialog(ix, None, window, cx);
            return;
        }
        queue::enqueue_tree_op(self, 
            TreeOpJob::SaveNote { editor_id, rename_heading, after, report: None },
            window,
            cx,
        );
    }

    #[cfg(test)]
    pub(crate) fn enqueue_save_as_to(
        &mut self,
        ix: usize,
        chosen: &Path,
        picker_overwrite: Option<treeops::FileIdentity>,
        after: Option<crate::shell::AfterClose>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self.tabs.get(ix).and_then(|t| t.editor_id())
            .map(|id| crate::appshell::SaveAsFocus::capture(self, id, window, cx))
            .unwrap_or_default();
        self.save_as_picked(ix, chosen, picker_overwrite, after, focus, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn save_as_picked(
        &mut self,
        ix: usize,
        chosen: &Path,
        picker_overwrite: Option<treeops::FileIdentity>,
        after: Option<crate::shell::AfterClose>,
        focus: crate::appshell::SaveAsFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(ix) else {
            self.abort_save_close(false, after.is_some(), window, cx);
            return;
        };
        let Some(ed) = tab.editor().cloned() else {
            self.abort_save_close(false, after.is_some(), window, cx);
            return;
        };
        let ed_id = ed.entity_id();
        let current = (!tab.untitled).then(|| tab.path.clone());
        let others: Vec<PathBuf> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| *i != ix && !t.untitled)
            .map(|(_, t)| t.path.clone())
            .collect();
        let (t, overwrite_id) = match crate::appshell::save_as_target(chosen, current.as_deref(), &others) {
            Ok(crate::appshell::SaveAsTarget::Same) => {
                if let Some(overwrite_id) = same_path_save_as_overwrite_id(
                    chosen,
                    &tab.path,
                    picker_overwrite,
                    self.disk.conflicts.contains_key(&ed_id),
                    crate::appshell::scripted(),
                ) {
                    (tab.path.clone(), overwrite_id)
                } else {
                    self.enqueue_save_editor(ed_id, false, SaveAfter::SaveAsClose(after, focus), window, cx);
                    return;
                }
            }
            Ok(crate::appshell::SaveAsTarget::Other(t)) => {
                let overwrite_id = save_as_overwrite_id(chosen, &t, picker_overwrite);
                (t, overwrite_id)
            }
            Err(e) => {
                self.cancel_save_close(after.is_some());
                self.show_toast(tf!("保存失败：{}", e), false, cx);
                focus.restore(self, ed_id, window, cx);
                return;
            }
        };
        let Some(folder) = t.parent().filter(|p| !p.as_os_str().is_empty()) else {
            self.cancel_save_close(after.is_some());
            self.show_toast(marklore_core::i18n::t("保存失败：无效路径").to_string(), false, cx);
            focus.restore(self, ed_id, window, cx);
            return;
        };
        let folder = match folder.canonicalize() {
            Ok(f) => f,
            Err(e) => {
                self.cancel_save_close(after.is_some());
                self.show_toast(
                    tf!(
                        "保存失败：{}：{}",
                        crate::appshell::plain_path(folder).display(),
                        e
                    ),
                    false,
                    cx,
                );
                focus.restore(self, ed_id, window, cx);
                return;
            }
        };
        let Some(fname) = t.file_name() else {
            self.cancel_save_close(after.is_some());
            self.show_toast(marklore_core::i18n::t("保存失败：无效路径").to_string(), false, cx);
            focus.restore(self, ed_id, window, cx);
            return;
        };
        let target = folder.join(fname);
        let root = self.library_root_for(&target).map(Path::to_owned);
        let stamp = should_stamp_save_as_target(&target);
        let text = ed.update(cx, |e, cx| e.prepare_for_save_as(stamp, window, cx));
        queue::enqueue_tree_op(self,
            TreeOpJob::SaveAsOther {
                editor_id: ed_id,
                focus,
                target,
                folder,
                root,
                text,
                overwrite_id,
                after,
            },
            window,
            cx,
        );
    }

    pub(in crate::treedialogs) fn finish_tree_index(
        &mut self,
        request: TreeIndexRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = request.source.parent() else { return };
        let Some(root) = self.tree_root_for(folder).map(Path::to_owned) else { return };
        queue::enqueue_tree_op(self, TreeOpJob::EditTreeIndex { root, request }, window, cx);
    }

    pub(in crate::treedialogs) fn drop_scope(&self, source: &Path, dest: &Path) -> Option<PathBuf> {
        let from = self.tree_root_for(source)?;
        let to = self.tree_root_for(dest)?;
        if source == from || self.tree.as_ref()?.outside.as_deref() == Some(dest) {
            return None;
        }
        // Core revalidates both paths. The common ancestor is only used for
        // this move and its two indexes, never as a library to scan.
        marklore_core::library::resolve(from, source.strip_prefix(from).ok()?).ok()?;
        marklore_core::library::resolve(to, dest.strip_prefix(to).ok()?).ok()?;
        from.ancestors().find(|p| p.has_root() && to.starts_with(p)).map(Path::to_owned)
    }

    pub(crate) fn link_roots(&self, source_root: &Path) -> Vec<PathBuf> {
        let mut roots = self.roots();
        if self.library_root_for(source_root).is_none() {
            roots.push(source_root.to_owned());
        }
        roots
    }

    pub(in crate::treedialogs) fn start_trash(
        &mut self,
        target_path: &Path,
        name: &str,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Whether a note in other letter case goes too only the disk can
        // tell: `TrashEntry` looks before it moves anything.
        let target = marklore_core::paths::strip_verbatim_path(target_path);
        if self.changes_keep_from_trash(|note| marklore_core::paths::strip_verbatim_path(note).starts_with(&target), cx) {
            return;
        }
        self.present_tree_dialog(TreeDialog::ConfirmTrash {
            target_path: target_path.to_path_buf(),
            name: name.to_string(),
            is_dir,
        });
        self.sync_dialog_modal_flag(true, window, cx);
        self.tree_dialog_focus.sync(true, &self.focus, window, cx);
        cx.notify();
    }

    pub(crate) fn on_tree_input_event(
        &mut self,
        ev: SearchEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            SearchEvent::StepList(down) => {
                if matches!(self.tree_dialog, Some(TreeDialog::PickFolder { .. })) {
                    self.step_tree_picker(if down { 1 } else { -1 }, cx);
                }
            }
            SearchEvent::Query(text) => {
                if let Some(TreeDialog::PickFolder {
                    all_folders,
                    filtered,
                    selected_ix,
                    last_query,
                    kb_focus,
                    ..
                }) = &mut self.tree_dialog
                {
                    if text == *last_query {
                        return;
                    }
                    *last_query = text.clone();
                    let words: Vec<String> = text
                        .trim()
                        .to_lowercase()
                        .split_whitespace()
                        .map(str::to_string)
                        .collect();
                    *filtered = all_folders
                        .iter()
                        .filter(|f| {
                            let low = f.rel.to_lowercase();
                            words.iter().all(|w| low.contains(w))
                        })
                        .take(300)
                        .cloned()
                        .collect();
                    *selected_ix = 0;
                    *kb_focus = kb_focus.clamp(!filtered.is_empty());
                }
                cx.notify();
            }
            SearchEvent::Submit(_) => self.submit_tree_dialog(window, cx),
            SearchEvent::Cancel => self.close_tree_dialog(window, cx),
            SearchEvent::Tab => {
                if matches!(self.tree_dialog, Some(TreeDialog::PickFolder { .. })) {
                    self.step_pick_folder_focus(false, window, cx);
                }
            }
            SearchEvent::Cleared => {}
        }
    }

    pub(crate) fn step_pick_folder_focus(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_pick_folder_focus_with(backward, false, window, cx);
    }

    pub(crate) fn step_pick_folder_focus_lr(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_pick_folder_focus_with(backward, true, window, cx);
    }

    fn step_pick_folder_focus_with(
        &mut self,
        backward: bool,
        footer_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = {
            let Some(TreeDialog::PickFolder {
                filtered,
                kb_focus,
                ..
            }) = &mut self.tree_dialog
            else {
                return;
            };
            if *kb_focus == PickFolderFocus::Input && self.tree_input.read(cx).marked.is_some() {
                return;
            }
            *kb_focus = kb_focus.step(backward, !filtered.is_empty(), footer_only);
            *kb_focus
        };
        if next == PickFolderFocus::Input {
            let fh = self.tree_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        } else {
            window.focus(&self.tree_dialog_focus.handle, cx);
        }
        cx.notify();
    }

    pub(crate) fn step_tree_dialog_focus(
        &mut self,
        backward: bool,
        footer_only: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(dlg) = &mut self.tree_dialog else {
            return;
        };
        match dlg {
            TreeDialog::AskLinks {
                children,
                children_checked,
                affected,
                affected_with,
                kb_focus,
                ..
            } => {
                let shown = if *children_checked { affected_with } else { affected };
                *kb_focus = kb_focus.step(backward, !children.is_empty(), !shown.is_empty(), footer_only);
            }
            TreeDialog::AskUnify {
                only,
                plan,
                kb_focus,
                ..
            } => {
                *kb_focus = kb_focus.step(backward, only.is_none(), !plan.notes.is_empty(), footer_only);
            }
            TreeDialog::PickIndexIssue {
                issues,
                kb_focus,
                ..
            } => {
                *kb_focus = kb_focus.step(backward, !issues.is_empty());
            }
            TreeDialog::AskIndexRepair {
                creatable,
                candidates,
                kb_focus,
                ..
            } => {
                *kb_focus = kb_focus.step(backward, *creatable, !candidates.is_empty());
            }
            _ => return,
        }
        cx.notify();
    }

    pub(crate) fn activate_focused_tree_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        enum Action {
            Close,
            Submit,
            ToggleChildren,
            AskLinksOnly,
            ToggleUnifyDeep,
            Repair(treeops::IndexRepairAction),
        }
        let act = match &self.tree_dialog {
            Some(TreeDialog::PickFolder { kb_focus, filtered, .. }) => match kb_focus {
                PickFolderFocus::Input | PickFolderFocus::Move => {
                    (!filtered.is_empty()).then_some(Action::Submit)
                }
                PickFolderFocus::Cancel => Some(Action::Close),
            },
            Some(TreeDialog::AskLinks { kb_focus, .. }) => match kb_focus {
                AskLinksFocus::Children => Some(Action::ToggleChildren),
                AskLinksFocus::Cancel => Some(Action::Close),
                AskLinksFocus::Only => Some(Action::AskLinksOnly),
                AskLinksFocus::Ok => Some(Action::Submit),
            },
            Some(TreeDialog::AskUnify { kb_focus, plan, .. }) => match kb_focus {
                AskUnifyFocus::Deep => Some(Action::ToggleUnifyDeep),
                AskUnifyFocus::Cancel => Some(Action::Close),
                AskUnifyFocus::Ok => (!plan.notes.is_empty()).then_some(Action::Submit),
            },
            Some(TreeDialog::PickIndexIssue { kb_focus, .. }) => match kb_focus {
                PickIndexIssueFocus::Cancel => Some(Action::Close),
                PickIndexIssueFocus::Ok => Some(Action::Submit),
            },
            Some(TreeDialog::AskIndexRepair { kb_focus, creatable, candidates, .. }) => match kb_focus {
                AskIndexRepairFocus::Remove => Some(Action::Repair(treeops::IndexRepairAction::Remove)),
                AskIndexRepairFocus::Cancel => Some(Action::Close),
                AskIndexRepairFocus::Create => (*creatable).then_some(Action::Repair(treeops::IndexRepairAction::Create)),
                AskIndexRepairFocus::Relocate => (!candidates.is_empty()).then_some(Action::Submit),
            },
            _ => None,
        };
        let Some(act) = act else {
            return;
        };
        match act {
            Action::Close => self.close_tree_dialog(window, cx),
            Action::Submit => self.submit_tree_dialog(window, cx),
            Action::ToggleChildren => self.toggle_ask_links_children(cx),
            Action::AskLinksOnly => self.submit_ask_links_without_rewriting(window, cx),
            Action::ToggleUnifyDeep => self.toggle_unify_deep(window, cx),
            Action::Repair(a) => self.apply_index_repair_action(a, window, cx),
        }
    }

    pub(crate) fn step_tree_picker(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(h_list) = self.tree_dialog.as_ref().and_then(TreeDialog::pick_folder_hierarchy) {
            if let Some(TreeDialog::PickFolder { selected_ix, .. }) = &mut self.tree_dialog
                && let Some(next) = h_list.step_and_reveal(Some(*selected_ix), ListStep::By(delta), ListEdge::Clamp)
                && next != *selected_ix
            {
                *selected_ix = next;
                cx.notify();
            }
            return;
        }
        if let Some(dlg) = &mut self.tree_dialog
            && let Some((len, selected_ix, scroll)) = dlg.picker_selection_mut()
            && let Some(next) = step_list_cursor(Some(*selected_ix), ListStep::By(delta), len, |_| true, ListEdge::Clamp)
            && next != *selected_ix
        {
            *selected_ix = next;
            scroll.scroll_to_item(next);
            cx.notify();
        }
    }

    pub(crate) fn toggle_ask_links_children(&mut self, cx: &mut Context<Self>) {
        if let Some(TreeDialog::AskLinks {
            children,
            children_checked,
            affected,
            affected_with,
            kb_focus,
            ..
        }) = &mut self.tree_dialog
        {
            *children_checked = !*children_checked;
            let shown = if *children_checked { affected_with } else { affected };
            *kb_focus = kb_focus.clamp(!children.is_empty(), !shown.is_empty());
            cx.notify();
        }
    }

    pub(crate) fn start_unify_note(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = path.parent() else { return };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return };
        let note_title = self
            .tree
            .as_ref()
            .and_then(|t| t.title_of(path).map(str::to_string))
            .unwrap_or_else(|| name.to_string());
        self.open_unify_dialog(folder, Some(name.to_string()), Some(note_title), window, cx);
    }

    pub(in crate::treedialogs) fn open_unify_dialog(
        &mut self,
        folder: &Path,
        only: Option<String>,
        note_title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.tree_root_for(folder).map(Path::to_owned) else { return };
        queue::enqueue_tree_op(self, 
            TreeOpJob::OpenUnify {
                root,
                folder: folder.to_path_buf(),
                only,
                note_title,
            },
            window,
            cx,
        );
    }

    pub(crate) fn toggle_unify_deep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TreeDialog::AskUnify { folder, only, deep, .. }) = &self.tree_dialog else { return };
        if only.is_some() {
            return;
        }
        let Some(root) = self.tree_root_for(folder).map(Path::to_owned) else { return };
        let folder = folder.clone();
        let next_deep = !*deep;
        queue::enqueue_tree_op(self, 
            TreeOpJob::ToggleUnifyDeep { root, folder, next_deep },
            window,
            cx,
        );
    }

    pub(in crate::treedialogs) fn open_index_repair_entry(
        &mut self,
        index_file: PathBuf,
        index_text: String,
        entry: treeops::MissingIndexEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(own_root) = self.tree_root_for(&index_file).map(Path::to_owned) else { return };
        queue::enqueue_tree_op(self, 
            TreeOpJob::OpenIndexRepairEntry {
                own_root,
                index_file,
                index_text,
                entry,
            },
            window,
            cx,
        );
    }

    pub(crate) fn apply_index_repair_action(
        &mut self,
        action: treeops::IndexRepairAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.tree_dialog, Some(TreeDialog::AskIndexRepair { .. })) { return; }
        let Some(TreeDialog::AskIndexRepair { index_file, entry, .. }) = self.tree_dialog.take() else {
            return;
        };
        self.finish_index_repair(&index_file, &entry, &action, window, cx);
    }

    pub(in crate::treedialogs) fn finish_index_repair(
        &mut self,
        index_file: &Path,
        entry: &treeops::MissingIndexEntry,
        action: &treeops::IndexRepairAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_dialog_focus.sync(false, &self.focus, window, cx);
        self.sync_dialog_modal_flag(false, window, cx);
        let Some(own_root) = self.tree_root_for(index_file).map(Path::to_owned) else { return };
        let mut roots = self.roots();
        if !roots.iter().any(|r| r == &own_root) {
            roots.push(own_root);
        }
        queue::enqueue_tree_op(self, 
            TreeOpJob::IndexRepair {
                roots,
                index_file: index_file.to_path_buf(),
                href: entry.href.clone(),
                action: action.clone(),
            },
            window,
            cx,
        );
    }

    pub(crate) fn submit_tree_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dlg) = self.tree_dialog.take() else {
            return;
        };
        match dlg {
            TreeDialog::NamePrompt { kind, folder, initial, .. } => {
                let typed = self.tree_input.read(cx).text.trim().to_string();
                self.end_name_prompt(cx);
                // A click elsewhere that ended the name has put the keys at their place.
                if self.tree_input.read(cx).is_focused(window) || window.focused(cx).is_none() {
                    self.restore_focus_origin(window, cx);
                }
                // Nothing typed, or a rename to the same name: nothing done.
                if typed.is_empty()
                    || (matches!(kind, NamePromptKind::Rename { .. }) && typed == initial)
                {
                    cx.notify();
                    return;
                }
                let Some(root) = self.tree_root_for(&folder).map(Path::to_owned) else { return };
                match kind {
                    NamePromptKind::CreateNote
                    | NamePromptKind::CreateFolder
                    | NamePromptKind::CreateChildPage { .. } => {
                        let is_folder = matches!(kind, NamePromptKind::CreateFolder);
                        let under = match &kind {
                            NamePromptKind::CreateChildPage { under_name } => {
                                Some(under_name.clone())
                            }
                            _ => None,
                        };
                        queue::enqueue_tree_op(self, 
                            TreeOpJob::CreateEntry {
                                root,
                                folder,
                                typed,
                                is_folder,
                                under,
                            },
                            window,
                            cx,
                        );
                    }
                    NamePromptKind::Rename { old_name, .. } => {
                        let source_path = folder.join(&old_name);
                        let shown = self
                            .tree_target_for_path(&source_path, cx)
                            .and_then(|t| t.heading.map(|h| treeops::plain_title(&h)))
                            .unwrap_or_else(|| old_name.clone());
                        queue::enqueue_tree_op(self, 
                            TreeOpJob::plan_rename(source_path, typed, shown, None, cx),
                            window,
                            cx,
                        );
                    }
                }
            }
            TreeDialog::AskCreateIndex {
                folder,
                under_name,
                after,
                upgrade_editor,
                ..
            } => {
                let root = self
                    .tree_root_for(&folder)
                    .map(Path::to_owned)
                    .unwrap_or_else(|| folder.clone());
                self.tree_dialog_focus.sync(false, &self.focus, window, cx);
                self.sync_dialog_modal_flag(false, window, cx);
                queue::enqueue_tree_op(
                    self,
                    TreeOpJob::CreateIndex {
                        root,
                        folder,
                        after: match (after, upgrade_editor) {
                            (Some(req), _) => CreateIndexAfter::IndexEdit(req),
                            (None, Some(ed_id)) => CreateIndexAfter::UpgradeEditorToEdit(ed_id),
                            (None, None) => CreateIndexAfter::ChildPage(under_name),
                        },
                    },
                    window,
                    cx,
                );
            }
            TreeDialog::PickFolder {
                source_path,
                source_name,
                all_folders,
                filtered,
                selected_ix,
                scroll,
                last_query,
                kb_focus,
            } => {
                let Some(dest) = filtered.get(selected_ix).cloned() else {
                    self.present_tree_dialog(TreeDialog::PickFolder {
                        source_path,
                        source_name,
                        all_folders,
                        filtered,
                        selected_ix,
                        scroll,
                        last_query,
                        kb_focus,
                    });
                    cx.notify();
                    return;
                };
                self.confirm_move(&source_path, &dest.path, window, cx);
            }
            TreeDialog::AskLinks {
                children_checked,
                pending,
                ..
            } => {
                self.tree_dialog_focus.sync(false, &self.focus, window, cx);
                self.sync_dialog_modal_flag(false, window, cx);
                self.dispatch_pending_link_op(pending, children_checked, true, window, cx);
            }
            TreeDialog::ConfirmTrash { target_path, .. } => {
                self.tree_dialog_focus.sync(false, &self.focus, window, cx);
                self.sync_dialog_modal_flag(false, window, cx);
                self.restore_focus_origin(window, cx);
                let Some(root) = self.tree_root_for(&target_path).map(Path::to_owned) else { return };
                queue::enqueue_tree_op(self, TreeOpJob::TrashEntry { root, target_path }, window, cx);
            }
            TreeDialog::AskUnify {
                folder,
                folder_name,
                only,
                note_title,
                deep,
                plan,
                scroll,
                kb_focus,
            } => {
                if plan.notes.is_empty() {
                    self.present_tree_dialog(TreeDialog::AskUnify {
                        folder,
                        folder_name,
                        only,
                        note_title,
                        deep,
                        plan,
                        scroll,
                        kb_focus,
                    });
                    cx.notify();
                    return;
                }
                self.tree_dialog_focus.sync(false, &self.focus, window, cx);
                self.sync_dialog_modal_flag(false, window, cx);
                let Some(root) = self.tree_root_for(&folder).map(Path::to_owned) else { return };
                let expect_key = treeops::unify_key(&plan.notes);
                queue::enqueue_tree_op(self, 
                    TreeOpJob::ExecuteUnify {
                        root,
                        folder,
                        deep,
                        only,
                        expect_key,
                    },
                    window,
                    cx,
                );
            }
            TreeDialog::PickIndexIssue {
                index_file,
                index_text,
                issues,
                selected_ix,
                ..
            } => {
                if let Some(entry) = issues.get(selected_ix).cloned() {
                    self.open_index_repair_entry(index_file, index_text, entry, window, cx);
                } else {
                    self.tree_dialog_focus.sync(false, &self.focus, window, cx);
                    self.sync_dialog_modal_flag(false, window, cx);
                }
            }
            TreeDialog::AskIndexRepair {
                index_file,
                entry,
                rel,
                candidates,
                creatable,
                selected_ix,
                scroll,
                kb_focus,
            } => {
                let Some(chosen) = candidates.get(selected_ix) else {
                    self.present_tree_dialog(TreeDialog::AskIndexRepair {
                        index_file,
                        entry,
                        rel,
                        candidates,
                        creatable,
                        selected_ix,
                        scroll,
                        kb_focus,
                    });
                    cx.notify();
                    return;
                };
                self.finish_index_repair(
                    &index_file,
                    &entry,
                    &treeops::IndexRepairAction::Relocate(chosen.path.clone()),
                    window,
                    cx,
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn submit_ask_links_without_rewriting(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.tree_dialog, Some(TreeDialog::AskLinks { .. })) { return; }
        let Some(TreeDialog::AskLinks { children_checked, pending, .. }) = self.tree_dialog.take() else {
            return;
        };
        self.tree_dialog_focus.sync(false, &self.focus, window, cx);
        self.sync_dialog_modal_flag(false, window, cx);
        self.dispatch_pending_link_op(pending, children_checked, false, window, cx);
        cx.notify();
    }

    pub(in crate::treedialogs) fn dispatch_pending_link_op(
        &mut self,
        pending: PendingLinkOp,
        children_checked: bool,
        update_links: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_queue.answered();
        match pending {
            PendingLinkOp::Rename(plan, origin) => {
                self.finish_rename(plan, update_links, origin, window, cx)
            }
            PendingLinkOp::Move(plan) => {
                self.finish_move(plan, children_checked, update_links, window, cx);
            }
        }
    }

    pub(in crate::treedialogs) fn apply_draft_patch(&mut self, patch: &treeops::DraftPatch, cx: &mut Context<Self>) -> usize {
        let key = treeops::path_key(&patch.path.to_string_lossy());
        let mut conflicts = 0usize;
        let mut lazy_changed = false;
        for tab in &mut self.tabs {
            if treeops::path_key(&tab.path.to_string_lossy()) != key {
                continue;
            }
            if let Some(ed) = tab.editor().cloned() {
                let applied = ed.update(cx, |ed, cx| ed.apply_draft_patch(patch, cx));
                conflicts += applied.skipped_conflicts;
            } else if let Some((_, applied)) = tab.apply_lazy_draft_patch(patch) {
                conflicts += applied.skipped_conflicts;
                lazy_changed |= !applied.applied_edits.is_empty();
            }
        }
        if lazy_changed {
            self.schedule_session_save(cx);
            cx.notify();
        }
        conflicts
    }

    fn remap_tree_paths(
        &mut self,
        moves: &[(PathBuf, PathBuf)],
        twins: &treeops::CaseTwins,
        rewritten: &std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        let paths = queue::move_paths(moves);
        queue::remap_tabs_for_moves(self, &paths, twins, rewritten, cx);
        if !paths.is_empty() {
            crate::tree::remap_name_prompt(&mut self.tree_dialog, &paths, twins);
            queue::remap_queued_paths(self, &paths, twins, cx);
        }
    }

    fn remap_after_rollback(&mut self, error: &treeops::BatchError, window: &mut Window, cx: &mut Context<Self>) {
        let treeops::BatchError::Incomplete { moves, case_twins, .. } = error else { return };
        if moves.is_empty() {
            return;
        }
        let (store, ai_moves, twins) = (self.ai_marks.store().clone(), moves.clone(), case_twins.clone());
        self.remap_tree_paths(moves, case_twins, &Default::default(), cx);
        self.follow_moved_paths(moves, case_twins, window, cx);
        self.relist_after_moves(moves, case_twins, cx);
        // Next in the queue: an operation already waiting may move the same notes again.
        let write: queue::ShellWrite = Box::new(move |roots| {
            // Logged when it fails: the toast says what became of the operation.
            queue::sync_ai_moves(&store, &ai_moves, &twins, &roots);
            Box::new(|shell, window, cx| shell.refresh_ai_marks(window, cx))
        });
        self.tree_queue.push_front(TreeOpJob::AiWrite { write });
    }

    /// Everything beside the tabs that names a path follows `moves`: recent
    /// notes, the preview, the index, the library folders and the settings.
    fn follow_moved_paths(
        &mut self,
        moves: &[(PathBuf, PathBuf)],
        twins: &treeops::CaseTwins,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recent_moved(moves, twins, cx);
        self.note_peek().clone().update(cx, |pk, cx| pk.on_paths_moved(moves, twins, cx));
        if let Some(lib) = self.library_index.clone() {
            lib.update(cx, |l, _| l.record_renames(moves, twins));
        }
        let roots_moved = self.tree.as_mut().is_some_and(|t| t.roots.follow_moves(moves, twins));
        let mut next = crate::settings::current();
        let (excluded_changed, ai_changed) = next.follow_moves(moves, twins);
        let roots_changed = roots_moved
            && self.tree.as_ref().is_some_and(|t| next.library_roots.as_ref() != Some(&t.roots));
        if roots_changed {
            next.library_roots = self.tree.as_ref().map(|t| t.roots.clone());
        }
        if excluded_changed || ai_changed || roots_changed {
            self.apply_settings(next, window, cx);
        }
        // Also schedules the session save after the tabs have followed the move.
        self.sync_library_services(cx);
    }

    fn relist_after_moves(&mut self, moves: &[(PathBuf, PathBuf)], twins: &treeops::CaseTwins, cx: &mut Context<Self>) {
        let paths: Vec<_> = moves.iter().flat_map(|(a, b)| [a.clone(), b.clone()]).collect();
        self.start_contents.update(cx, |sc, cx| sc.on_disk_changes(paths.is_empty(), &paths, &[], cx));
        if let Some(tree) = &mut self.tree {
            tree.refresh_moved(moves, twins, cx);
        }
        if let Some(lib) = self.library_index.clone() {
            lib.update(cx, |l, cx| l.on_folders_changed(None, cx));
        }
    }

    fn apply_outcome_with_reloads(
        &mut self,
        outcome: treeops::OpOutcome,
        reloads: queue::OutcomeReloads,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AppliedOutcome {
        let rewritten_keys = queue::outcome_rewritten_keys(&outcome);
        self.remap_tree_paths(&outcome.moves, &outcome.case_twins, &rewritten_keys, cx);
        if !outcome.moves.is_empty() {
            self.follow_moved_paths(&outcome.moves, &outcome.case_twins, window, cx);
            self.refresh_ai_marks(window, cx);
        }
        let undo = outcome.undo;
        let (
            patched_count,
            patched_links,
            mut skipped_conflicts,
            patched_keys,
            mut pending_updates,
            mut updated_keys,
            mut lazy_changed,
            mut applied_edits,
        ) = self.apply_outcome_draft_patches(&outcome.draft_patches, undo.is_some(), cx);
        let disk_rewrite_map: std::collections::HashMap<String, (&PathBuf, &str, &str)> = outcome
            .disk_rewrites
            .iter()
            .map(|(p, before, after)| {
                (
                    treeops::path_key(&p.to_string_lossy()),
                    (p, before.as_str(), after.as_str()),
                )
            })
            .collect();
        for (tab, ed_ent, ed_id) in self.tabs.iter().filter_map(|t| t.editor().map(|e| (t, e, e.entity_id()))) {
            let key = treeops::path_key(&tab.path.to_string_lossy());
            let reload = reloads.get(&ed_id).filter(|(path, _)| path == &tab.path);
            if rewritten_keys.contains(&key) && !ed_ent.read(cx).blocks_tree_patch(cx) {
                let rewrite = disk_rewrite_map.get(&key).copied();
                let (has_changes, saved_matches) = {
                    let ed = ed_ent.read(cx);
                    (ed.open_page_draft().is_some(), rewrite.is_some_and(|(_, before_t, _)| ed.saved_text() == before_t))
                };
                match queue::classify_rewritten_open_note(has_changes, patched_keys.contains(&key), saved_matches) {
                    queue::RewrittenOpenNoteAction::ReloadAndClearId => {
                        if let Some((path, before, text)) = rewrite.filter(|(path, _, _)| *path == &tab.path) {
                            if ed_ent.update(cx, |ed, cx| queue::reload_clean_editor(ed, path, Some(before), text, cx)) {
                                self.disk.clear_conflict_and_reread(ed_id);
                            } else if ed_ent.read(cx).saved_text() != text {
                                skipped_conflicts += 1;
                            }
                        } else {
                            let expected = ed_ent.read(cx).written_text();
                            queue::reread_rewritten_editor(&mut self.disk, ed_id, tab.path.clone(), expected, cx);
                        }
                    }
                    queue::RewrittenOpenNoteAction::MarkSavedExternal => {
                        if let Some((_, _, after_t)) = rewrite {
                            ed_ent.update(cx, |ed, cx| {
                                ed.mark_saved_external(after_t.to_string());
                                cx.notify();
                            });
                            self.disk.accept_text(ed_id);
                        }
                    }
                    queue::RewrittenOpenNoteAction::PatchAndMarkSavedExternal => {
                        if let Some((p, before_t, after_t)) = rewrite {
                            let live_before = ed_ent.read(cx).page_text();
                            let patch = treeops::DraftPatch::from_texts(p.clone(), before_t.to_string(), after_t.to_string());
                            let applied = ed_ent.update(cx, |ed, cx| {
                                let applied = ed.apply_draft_patch(&patch, cx);
                                ed.mark_saved_external(after_t.to_string());
                                cx.notify();
                                applied
                            });
                            skipped_conflicts += applied.skipped_conflicts;
                            self.disk.accept_text(ed_id);
                            if !applied.applied_edits.is_empty() {
                                applied_edits.insert(
                                    key.clone(),
                                    (live_before.clone(), applied.applied_edits.clone()),
                                );
                            }
                            if undo.is_some() && !applied.applied_edits.is_empty() && updated_keys.insert(key) {
                                pending_updates.push(PendingDraftUndoUpdate { path: p.clone(), live_before, applied });
                            }
                        }
                    }
                    queue::RewrittenOpenNoteAction::Skip => {
                        let after = rewrite.map(|(_, _, after)| after);
                        skipped_conflicts += queue::rewrite_left_out(patched_keys.contains(&key), ed_ent.read(cx).saved_text(), after);
                    }
                }
            } else if rewritten_keys.contains(&key) {
                // Something is being typed: the note keeps its text and the reader is told.
                let after = disk_rewrite_map.get(&key).map(|(_, _, after)| *after);
                skipped_conflicts += queue::rewrite_left_out(patched_keys.contains(&key), ed_ent.read(cx).saved_text(), after);
            } else if let Some((path, text)) = reload
                && ed_ent.update(cx, |ed, cx| queue::reload_clean_editor(ed, path, None, text, cx))
            {
                self.disk.accept_text(ed_id);
            }
            ed_ent.update(cx, |ed, cx| {
                if let Some(ix) = &mut ed.index_view {
                    ix.invalidate_folder();
                    cx.notify();
                }
            });
        }
        let (lazy_conflicts, lazy_rw) = self.apply_lazy_outcome_rewrites(
            &rewritten_keys,
            &patched_keys,
            &disk_rewrite_map,
            undo.is_some(),
            &mut updated_keys,
            &mut pending_updates,
        );
        skipped_conflicts += lazy_conflicts;
        lazy_changed |= lazy_rw;
        if lazy_changed {
            self.schedule_session_save(cx);
            cx.notify();
        }
        self.relist_after_moves(&outcome.moves, &outcome.case_twins, cx);
        // Only drafts were to change and none did: the record from before stays, and goes back to
        // disk over the one this operation saved.
        let nothing_changed = patched_count == 0
            && undo.as_ref().is_some_and(|u| !u.draft_undos.is_empty() && u.moves.is_empty() && u.writes.is_empty());
        let recorded_move = undo.is_some() && !nothing_changed;
        let deferred_undo = undo.and_then(|undo| {
            if nothing_changed {
                let q = &self.tree_queue;
                return Some((q.last_move().cloned(), q.last_move_id(), Vec::new()));
            }
            let move_id = self.tree_queue.record_move(undo.clone());
            (!pending_updates.is_empty()).then_some((Some(undo), move_id, pending_updates))
        });
        AppliedOutcome {
            patched_count,
            patched_links,
            skipped_conflicts,
            recorded_move,
            deferred_undo,
            applied_edits,
            failed: outcome.failed,
            unchecked: outcome.unchecked,
            notices: outcome.notices,
        }
    }

    pub(in crate::treedialogs) fn open_rename_ask_links(
        &mut self,
        plan: RenamePlan,
        shown: String,
        origin: Option<IndexRenameOrigin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let to = if plan.directory {
            plan.new_name.clone()
        } else {
            treeops::plain_title(&plan.title)
        };
        self.present_tree_dialog(TreeDialog::AskLinks {
            kind: AskLinksKind::Rename,
            title: tf!("把“{shown}”改名为“{to}”", shown => shown, to => to),
            children: Vec::new(),
            children_checked: false,
            children_error: None,
            affected: plan.affected.clone(),
            affected_with: Vec::new(),
            pending: PendingLinkOp::Rename(plan, origin),
            kb_focus: AskLinksFocus::Ok,
        });
        self.sync_dialog_modal_flag(true, window, cx);
        self.tree_dialog_focus.sync(true, &self.focus, window, cx);
        cx.notify();
    }

    pub(in crate::treedialogs) fn finish_rename(
        &mut self,
        plan: RenamePlan,
        update_links: bool,
        origin: Option<IndexRenameOrigin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_dialog_focus.sync(false, &self.focus, window, cx);
        self.sync_dialog_modal_flag(false, window, cx);
        let shown = self
            .tree_target_for_path(&plan.source, cx)
            .and_then(|t| t.heading.map(|h| treeops::plain_title(&h)))
            .unwrap_or_else(|| plan.old_name.clone());
        self.tree_queue.push_front(TreeOpJob::CommitRename { plan, update_links, origin, shown });
        queue::pump_tree_op_queue(self, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rename_from_index(
        &mut self,
        editor_id: gpui::EntityId,
        request: crate::indexview::RenameRequest,
        folder: &Path,
        page: &Path,
        scan: std::sync::Arc<marklore_core::index_list::IndexScan>,
        entry: usize,
        old_name: &str,
        index_old_name: Option<String>,
        file_id: Option<treeops::FileIdentity>,
        undo_move_id: Option<u64>,
        new_title: &str,
        shown: &str,
        focus_line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.tree_root_for(folder).is_none() { return false; }
        let origin = IndexRenameOrigin {
            editor_id,
            request,
            folder: folder.to_path_buf(),
            page: page.to_path_buf(),
            scan,
            entry,
            index_old_name,
            file_id,
            undo_move_id,
            focus_line,
        };
        let job = TreeOpJob::plan_rename(
            folder.join(old_name), new_title.to_string(), shown.to_string(), Some(origin), cx,
        );
        queue::enqueue_tree_op(self, job, window, cx);
        true
    }

    pub(crate) fn confirm_move(&mut self, source: &Path, dest: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some((bounds, from)) = self.drop_scope(source, dest).zip(self.tree_root_for(source)) else {
            self.sync_dialog_modal_flag(false, window, cx);
            self.show_toast(t("不能移动到这个文件夹"), false, cx);
            return;
        };
        let source_root = from.to_path_buf();
        queue::enqueue_tree_op(self, 
            TreeOpJob::PlanMove {
                bounds,
                source_root,
                source: source.to_path_buf(),
                dest: dest.to_path_buf(),
            },
            window,
            cx,
        );
    }

    pub(in crate::treedialogs) fn finish_move(
        &mut self,
        plan: MovePlan,
        with_children: bool,
        update_links: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_dialog_focus.sync(false, &self.focus, window, cx);
        self.sync_dialog_modal_flag(false, window, cx);
        let Some(root) = self
            .tree_root_for(&plan.source)
            .filter(|_| self.drop_scope(&plan.source, &plan.to_dir).is_some())
            .map(Path::to_owned)
        else {
            self.show_toast(t("不能移动到这个文件夹"), false, cx);
            queue::pump_tree_op_queue(self, window, cx);
            return;
        };
        self.tree_queue.push_front(TreeOpJob::CommitMove { root, plan, with_children, update_links });
        queue::pump_tree_op_queue(self, window, cx);
    }

    pub(crate) fn perform_undo_move(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(move_id) = self.last_move_token() else {
            self.show_toast(t("没有可撤销的改名或移动"), false, cx);
            return false;
        };
        self.enqueue_tree_op(TreeOpJob::UndoLastMove { move_id, index_origin: None }, window, cx);
        true
    }

    pub(crate) fn undo_index_rename(
        &mut self,
        ed_id: gpui::EntityId,
        pending: crate::indexview::PendingIndexRename,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.last_move_token() != Some(pending.move_id) {
            return;
        }
        queue::enqueue_tree_op(self, 
            TreeOpJob::UndoLastMove { move_id: pending.move_id, index_origin: Some((ed_id, pending)) },
            window,
            cx,
        );
    }

    /// An index create, recycle or restore changed what is at `path`: notes
    /// open there or below forget their saved identity, as after a move. No
    /// twins are known here, so one in other letter case forgets its own too.
    pub(crate) fn forget_saved_identities_under(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.forget_saved_identity_of(path, &treeops::CaseTwins::read::<&Path>([]), cx);
    }
    /// A tree write replaced or made what is at `path` on disk: every note open
    /// at or under it, edited or not, forgets its saved identity. A tab spelled with other
    /// letter case is that entry unless `twins` (read on the worker with the
    /// write) say that spelling is a different one.
    pub(crate) fn forget_saved_identity_of(&mut self, path: &Path, twins: &treeops::CaseTwins, cx: &mut Context<Self>) {
        let path_str = path.to_string_lossy();
        for tab in &self.tabs {
            if !tab.is_start()
                && twins.under(&tab.path.to_string_lossy(), &path_str)
                && let Some(ed) = tab.editor()
            {
                ed.update(cx, |ed, _| ed.forget_saved_identity());
            }
        }
    }
    pub(crate) fn enqueue_tree_op(
        &mut self,
        job: TreeOpJob,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        queue::enqueue_tree_op(self, job, window, cx);
    }

    pub(crate) fn render_tree_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        render::render_tree_menu(self, window, cx)
    }

    pub(crate) fn render_tree_dialog(&self, cx: &Context<Self>) -> Option<AnyElement> {
        render::render_tree_dialog(self, cx)
    }

    pub(crate) fn render_shell_toast(&self, cx: &Context<Self>) -> Option<AnyElement> {
        render::render_shell_toast(self, cx)
    }
}
