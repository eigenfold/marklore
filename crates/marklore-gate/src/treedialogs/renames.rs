//! A rename and the pages it concerns: what the index page it was asked on gives an attempt, what
//! the attempt leaves there, and the step it is among that page's own steps.
use std::path::PathBuf;

use gpui::{Context, Entity, Window};
use marklore_core::i18n::{t, t_plural, tf};
use marklore_core::treeops::{self, RenameParts};

use super::IndexRenameOrigin;
use crate::editor::Editor;
use crate::indexview::{PageEdit, RenameEnd};
use crate::shell::Shell;
use crate::undo::RenameStep;

/// The undo record that an attempt from `origin` goes on with. Once another operation took its
/// place there is none, and the attempt is a rename of its own.
pub(super) fn earlier_step(shell: &Shell, origin: &mut Option<IndexRenameOrigin>) -> Option<treeops::UndoBatch> {
    let orig = origin.as_mut()?;
    orig.undo_move_id = orig.undo_move_id.filter(|id| shell.tree_queue.last_move_token() == Some(*id));
    orig.undo_move_id.and_then(|_| shell.tree_queue.last_move().cloned())
}

/// The entry `orig` was asked for, where it stands now; None once no title waits for the answer.
pub(super) fn entry_meant(
    shell: &Shell,
    orig: &IndexRenameOrigin,
    cx: &mut Context<Shell>,
) -> Option<treeops::IndexOrigin> {
    shell.index_rename_page(orig)?.update(cx, |e, cx| {
        e.reconcile_title_edit_after_replace(PageEdit::Typing, true, cx);
        let (scan, entry) = e.title_edit().filter(|f| f.waiting_for(&orig.request))?.place();
        Some(treeops::IndexOrigin { page: orig.page.clone(), scan: scan.clone(), entry })
    })
}

/// The title goes on with the file `id` alone, in this attempt and the ones after it.
pub(super) fn source_read(
    shell: &Shell,
    orig: &IndexRenameOrigin,
    id: &treeops::FileIdentity,
    cx: &mut Context<Shell>,
) {
    if let Some(ed) = shell.index_rename_page(orig) {
        ed.update(cx, |e, _| {
            if let Some(field) = e.title_edit_mut().filter(|f| f.waiting_for(&orig.request)) {
                field.source_read(id);
            }
        });
    }
}

/// The program saved a note: the titles that wait for that file go on with what it is now.
pub(super) fn follow_save(
    shell: &mut Shell,
    before: &treeops::FileIdentity,
    after: &treeops::FileIdentity,
    cx: &mut Context<Shell>,
) {
    shell.tree_queue.follow_save(before, after);
    for ed in shell.tabs.iter().filter_map(|t| t.editor()) {
        ed.update(cx, |e, _| {
            if let Some(field) = e.title_edit_mut() {
                field.follow_save(before, after);
            }
        });
    }
}

/// The attempt left the undo record `move_id`: a step among those of the page it was asked on.
fn mark(shell: &Shell, orig: &IndexRenameOrigin, move_id: u64, cx: &mut Context<Shell>) {
    if let Some(ed) = shell.index_rename_page(orig) {
        ed.update(cx, |e, _| {
            let line = e.title_edit().map_or(0, |f| {
                let (scan, entry) = f.place();
                scan.entries[entry].line
            });
            e.mark_rename(orig.undo_move_id, RenameStep { move_id, line });
        });
    }
}

/// What an open note that did not take a rewrite of its file has of it (`left` as `rewrite_left_out`).
pub(super) fn untouched_copy(
    left: usize,
    rewrite: Option<(&PathBuf, &str, &str)>,
) -> Option<treeops::OpenCopy> {
    let (path, before, after) = rewrite.filter(|_| left > 0)?;
    Some(treeops::OpenCopy::untouched(path.clone(), before, after))
}

/// The page takes what the attempt did: its step, and the end of the title when all is done.
pub(super) fn settle(
    shell: &mut Shell,
    orig: IndexRenameOrigin,
    parts: RenameParts,
    target_id: Option<&treeops::FileIdentity>,
    name: &str,
    recorded: Option<u64>,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    if let Some(move_id) = recorded {
        mark(shell, &orig, move_id, cx);
    }
    if !parts.achieved() {
        let end = if !parts.in_place {
            RenameEnd::OtherFile
        } else if recorded.is_some() {
            RenameEnd::Partly {
                shown: (parts.moved || parts.heading.written()).then(|| name.to_string()),
                target_id: target_id.cloned(),
                undo_move_id: recorded,
            }
        } else {
            RenameEnd::Failed
        };
        shell.fail_index_rename(orig, None, end, window, cx);
        return;
    }
    let can_focus = shell.can_return_index_rename_focus(orig.editor_id, window, cx);
    let line = shell.clear_queued_index_title(&orig, cx);
    let Some(ed) = shell.index_rename_page(&orig) else { return };
    let folder = marklore_core::paths::strip_verbatim_path(&orig.folder);
    ed.update(cx, |e, cx| {
        let same_folder = e.is_index_view()
            && e.file.parent().is_some_and(|p| marklore_core::paths::strip_verbatim_path(p) == folder);
        if !same_folder {
            return;
        }
        if let Some(ix) = &mut e.index_view {
            ix.focus_line_after = line;
            ix.mark_dirty();
        }
        if can_focus {
            window.focus(&e.focus, cx);
        }
        cx.notify();
    });
}

/// The attempt ended in the error that was just shown. `partly`: a part of it stays, under the
/// undo record that is the last one now.
pub(super) fn settle_error(
    shell: &mut Shell,
    orig: IndexRenameOrigin,
    partly: bool,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    let end = if partly {
        let move_id = shell.tree_queue.last_move_id();
        mark(shell, &orig, move_id, cx);
        RenameEnd::Partly { shown: None, target_id: None, undo_move_id: Some(move_id) }
    } else {
        RenameEnd::Failed
    };
    shell.fail_index_rename(orig, None, end, window, cx);
}

/// What the reader is told of an attempt, by what it did itself.
/// `links`: the notes whose links it changed; `notes`: all it wrote or patched.
pub(super) fn message(
    parts: RenameParts,
    name: &str,
    from_index: bool,
    links: usize,
    left_links: usize,
    notes: usize,
) -> Option<String> {
    let renamed = parts.moved || parts.heading.written();
    Some(if parts.moved && !parts.heading.ok() {
        tf!("文件已改名，标题未改为“{to_display}”", to_display => name)
    } else if from_index && !parts.in_place {
        t("源文件已被修改或替换，请重试").to_string()
    } else if !parts.achieved() && !renamed && !parts.index.written() {
        tf!("未改名为“{to_display}”", to_display => name)
    } else if renamed && links > 0 {
        tf!("已改名，{total} 篇笔记中的链接已更新", total => links)
    } else if renamed && left_links > 0 {
        tf!("已重命名。{affected_len} 篇笔记中的链接仍指向旧名称", affected_len => left_links)
    } else if parts.moved {
        tf!("已改名为“{to_display}”", to_display => name)
    } else if parts.heading.written() {
        tf!("已将标题改为“{to_display}”", to_display => name)
    } else if parts.index.written() {
        t("已更新目录条目").to_string()
    } else if notes > 0 {
        updated(notes)
    } else {
        return None;
    })
}

pub(super) fn updated(n: usize) -> String {
    t_plural(n, "已更新 {n} 篇笔记", "{n} note updated", "{n} notes updated")
}

/// The open pages with the rename `move_id` among their steps, and whether it is their next step.
pub(super) fn pages_with(shell: &Shell, move_id: u64, cx: &Context<Shell>) -> Vec<(Entity<Editor>, RenameStep, bool)> {
    shell.tabs.iter().filter_map(|t| {
        let ed = t.editor()?;
        let (step, next) = ed.read(cx).undo.rename(move_id)?;
        Some((ed.clone(), step, next))
    }).collect()
}

/// The tree undid the rename `move_id`, all of it.
pub(super) fn undone(
    shell: &Shell,
    pages: Vec<(Entity<Editor>, RenameStep, bool)>,
    move_id: u64,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    for (ed, step, next) in pages {
        let can_focus = next && shell.can_return_index_rename_focus(ed.entity_id(), window, cx);
        ed.update(cx, |e, cx| {
            let rev = e.doc_rev();
            e.undo.rename_undone(move_id, rev);
            let titled = e.title_edit_mut().map(|f| f.rename_undone(move_id)).is_some();
            if next && let Some(ix) = &mut e.index_view {
                ix.focus_line_after = Some(step.line);
                ix.mark_dirty();
            }
            if can_focus && !titled {
                window.focus(&e.focus, cx);
            }
            cx.notify();
        });
    }
}

/// The rename `move_id` can no longer be undone: no page offers it again.
pub(super) fn forget(shell: &Shell, move_id: u64, cx: &mut Context<Shell>) {
    for ed in shell.tabs.iter().filter_map(|t| t.editor()) {
        ed.update(cx, |e, _| e.undo.forget_rename(move_id));
    }
}
