use std::rc::Rc;

use gpui::prelude::*;
use gpui::{Context, Focusable, Window};
use marklore_core::index_list::{self, Place as IndexPlace};
use marklore_core::treeops;

use crate::editor::Editor;
use crate::find::{FindInput, FindInputEvent};
use crate::shell_style::ui_font;
use super::*;

use crate::treedialogs::{EditorApply, IndexWritten, MovedSince, TreeOpJob};

fn finish_folder_create_err(
    this_ed: &mut Editor,
    folder_name: &str,
    err: treeops::FolderCreateError,
    io_fallback: &'static str,
    cx: &mut Context<Editor>,
) {
    match err {
        treeops::FolderCreateError::AlreadyExists(_) => {
            if let Some(ix) = &mut this_ed.index_view
                && let Some(info) = &mut ix.folder
            {
                info.status = LoadStatus::Idle;
                ix.mark_dirty();
            }
            this_ed.show_toast(marklore_core::i18n::tf!("“{}”已存在，未覆盖", folder_name), cx);
        }
        treeops::FolderCreateError::InvalidPath(msg) => this_ed.show_toast(msg, cx),
        treeops::FolderCreateError::Io(_) => this_ed.show_toast(io_fallback, cx),
    }
}

/// Runs an index page or folder write as Shell's `IndexPageEffect` job: the
/// disk write on the background executor in queue order (behind any write
/// already running or waiting), then `apply` on this editor. The write gets
/// the confirmed moves applied while it waited, so it reads its paths where
/// they are in its turn. Either way `apply` runs after the caller returns,
/// so an undo step the caller records is there to settle. An editor without
/// a Shell uses the background executor directly. For a create, the write
/// also gives the name reported should its tab close and the path it made or
/// recycled (`IndexWritten`).
pub(super) fn queue_index_write(
    this_ed: &mut Editor,
    write: impl FnOnce(&MovedSince) -> IndexWritten + Send + 'static,
    cx: &mut Context<Editor>,
) {
    let editor = cx.weak_entity();
    let Some(shell) = this_ed.ai_marks.shell.clone() else {
        cx.spawn(async move |_, cx| {
            let written = cx.background_executor()
                .spawn(async move { write(&MovedSince::default()) })
                .await;
            let apply = written.apply;
            let _ = editor.update(cx, |e, cx| apply(e, cx));
        }).detach();
        return;
    };
    crate::treedialogs::enqueue_tree_op_deferred(
        shell,
        move |_| {
            Some(TreeOpJob::IndexPageEffect { editor, moved: MovedSince::default(), write: Box::new(write) })
        },
        cx,
    );
}

/// Checks the submitted name and join without accessing the filesystem.
pub(super) fn lexical_child_path(folder: &std::path::Path, name: &str) -> Result<std::path::PathBuf, String> {
    treeops::validate_single_child_name(name).map_err(|e| e.to_string())?;
    let p = folder.join(name);
    if p.parent() != Some(folder) {
        return Err(marklore_core::i18n::t("无效路径").to_string());
    }
    Ok(p)
}

/// Resolves the destination in the worker's queue turn.
fn new_child_path(root: Option<&std::path::Path>, folder: &std::path::Path, name: &str) -> Result<std::path::PathBuf, String> {
    match root {
        Some(root) => treeops::validated_child_path(root, folder, name),
        None => lexical_child_path(folder, name),
    }
}

/// The disk half of a new page created from an index (`commit_index_new_page`),
/// with the paths as asked: in its turn it finds the index and its folder
/// where confirmed moves left them, checks the target (refused inside
/// an entry trashed meanwhile, and under the library holding it then), and creates the
/// page without replacing anything. Gives the result and the index file it
/// was for (where it is now).
pub(crate) fn new_page_write(
    root: Option<std::path::PathBuf>,
    index_file: &std::path::Path,
    folder: &std::path::Path,
    file_name: &str,
    initial_text: &str,
    moved: &MovedSince,
) -> (std::path::PathBuf, std::path::PathBuf, Result<(std::path::PathBuf, treeops::FileIdentity), NewPageError>) {
    let index_file = moved.path(index_file);
    let r = queued_target(root.as_deref(), folder, moved)
        .and_then(|(folder, root)| new_child_path(root.as_deref(), &folder, file_name))
        .map_err(NewPageError::Invalid)
        .and_then(|dest| {
            treeops::create_file_atomic_no_replace_with_id(&dest, initial_text.as_bytes())
                .map(|id| (dest, id))
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        NewPageError::Exists
                    } else {
                        NewPageError::Failed
                    }
                })
        });
    (index_file, moved.path(folder), r)
}

/// The file a page write made, for `IndexWritten::changed`: a note open
/// there (one deleted outside and now replaced) forgets its saved identity.
pub(crate) fn created_dest(
    r: &Result<(std::path::PathBuf, treeops::FileIdentity), NewPageError>,
) -> Option<std::path::PathBuf> {
    r.as_ref().ok().map(|(dest, _)| dest.clone())
}

/// A queued write's target in its turn: where confirmed moves left it, and
/// the library root holding it now (none for an index outside any
/// library). Refused when it was inside an entry trashed meanwhile (a
/// folder there now is a replacement) or no library holds it any more.
pub(crate) fn queued_target(
    root: Option<&std::path::Path>,
    target: &std::path::Path,
    moved: &MovedSince,
) -> Result<(std::path::PathBuf, Option<std::path::PathBuf>), String> {
    if moved.trashed(target) {
        return Err(marklore_core::i18n::t("所在的文件夹不存在").to_string());
    }
    let now = moved.path(target);
    let root = match root {
        None => None,
        Some(asked) => Some(
            moved
                .root_for(asked, &now)
                .ok_or_else(|| marklore_core::i18n::t("仅支持在笔记库内创建页面").to_string())?,
        ),
    };
    Ok((now, root))
}

/// Why a queued new page was not created.
#[derive(Debug)]
pub(crate) enum NewPageError {
    Invalid(String),
    Exists,
    Failed,
}

/// Whether a create's apply may still add its entry: the tab shows the
/// index it was submitted from. A tab now on another note (opened or saved
/// as) leaves both alone and reports the new page or folder as not linked.
fn still_on_index(ed: &mut Editor, index_file: &std::path::Path, title: &str, cx: &mut Context<Editor>) -> bool {
    if ed.file == index_file {
        return true;
    }
    if let Some(msg) = crate::treedialogs::not_linked_notice(false, Some(title.to_string())) {
        ed.show_toast(msg, cx);
    }
    cx.notify();
    false
}

/// The undo step an undo/redo file effect returns before its queued write
/// has run: it names the same path with no identity yet.
fn is_pending_page_op(op: &CreatedPageEffect, pending: &CreatedPageEffect) -> bool {
    op.file_id.is_none()
        && pending.file_id.is_none()
        && op.add_on_restore == pending.add_on_restore
        && op.is_folder == pending.is_folder
        && op.path == pending.path
        && op.initial_text == pending.initial_text
}

/// Replaces the first pending step among `slots` (most recent first) with
/// what the queued write produced: the created identity, or `None` when it
/// failed. Returns whether a step was found.
pub(super) fn settle_pending_page_op<'a>(
    slots: impl Iterator<Item = &'a mut Option<CreatedPageEffect>>,
    pending: &CreatedPageEffect,
    settled: Option<CreatedPageEffect>,
) -> bool {
    for slot in slots {
        if slot.as_ref().is_some_and(|op| is_pending_page_op(op, pending)) {
            *slot = settled;
            return true;
        }
    }
    false
}

fn settle_undo_page_op(this_ed: &mut Editor, pending: &CreatedPageEffect, settled: Option<CreatedPageEffect>) {
    let undo = &mut this_ed.undo;
    let slots = undo
        .past
        .iter_mut()
        .rev()
        .chain(undo.future.iter_mut().rev())
        .map(|s| &mut s.index_page_op);
    settle_pending_page_op(slots, pending, settled);
}

fn add_created_child(this_ed: &mut Editor, folder: &std::path::Path, child: FolderChild) {
    if let Some(ix) = &mut this_ed.index_view
        && let Some(info) = &mut ix.folder
        && info.folder_path == folder
    {
        info.add_child(child);
        info.version += 1;
        ix.mark_dirty();
    }
}

fn remove_recycled_child(this_ed: &mut Editor, folder: &std::path::Path, path: &std::path::Path, name: &str) {
    if let Some(ix) = &mut this_ed.index_view
        && let Some(info) = &mut ix.folder
        && info.folder_path == folder
    {
        let lower = name.to_lowercase();
        info.children.retain(|c| c.name.to_lowercase() != lower);
        info.by_name.clear();
        for (i, c) in info.children.iter().enumerate() {
            info.by_name.entry(c.name.to_lowercase()).or_insert(i);
        }
        let own_key = format!("own:{lower}");
        let path_key = path_lower(path);
        info.excerpts.remove(&own_key);
        info.excerpts.remove(&path_key);
        info.asked.remove(&own_key);
        info.asked.remove(&path_key);
        info.version += 1;
        ix.mark_dirty();
    }
}

fn notify_library_created(this_ed: &Editor, path: std::path::PathBuf, cx: &mut Context<Editor>) {
    if let Some(cb) = this_ed.on_library_created.clone() {
        cb(path, cx);
    }
}

fn mark_folder_stale(this_ed: &mut Editor) {
    if let Some(ix) = &mut this_ed.index_view
        && let Some(info) = &mut ix.folder
    {
        info.status = LoadStatus::Idle;
        ix.mark_dirty();
    }
}

/// Undo/redo of an index page or folder create. The disk write goes through
/// the tree write queue; the returned step is the pending one, settled when
/// the write finishes (its identity, or dropped when the write failed). A
/// re-create's pending step carries the cell its write records the new
/// identity in, so undoing it again before it settles still recycles
/// exactly what it made (the queue runs that recycle after it).
pub(super) fn apply_created_page_effect(
    this_ed: &mut Editor,
    op: CreatedPageEffect,
    cx: &mut Context<Editor>,
) -> Option<CreatedPageEffect> {
    let name = op
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let root = this_ed.library_root.clone();
    if op.is_folder {
        let starter = op
            .starter_index_name
            .clone()
            .unwrap_or_else(|| treeops::INDEX_NAMES[0].to_string());
        if op.add_on_restore {
            let cell = std::sync::Arc::new(std::sync::OnceLock::new());
            let pending = CreatedPageEffect {
                file_id: None,
                add_on_restore: false,
                created: Some(cell.clone()),
                recycled: None,
                ..op.clone()
            };
            let key = pending.clone();
            queue_index_write(
                this_ed,
                move |moved| {
                    let folder = moved.path(&op.folder);
                    // A redo behind a failed undo has nothing to put back.
                    let r = (!op.recycle_failed()).then(|| {
                        queued_target(root.as_deref(), &op.folder, moved)
                            .map_err(|msg| {
                                treeops::FolderCreateError::InvalidPath(named_refusal(&name, &msg))
                            })
                            .and_then(|(folder, root)| {
                                treeops::create_folder_with_index(
                                    root.as_deref(),
                                    &folder,
                                    &name,
                                    &starter,
                                    op.initial_text.as_bytes(),
                                )
                            })
                    });
                    let mut changed = None;
                    if let Some(Ok(created)) = &r {
                        let _ = cell.set(created.index_file_id.clone());
                        changed = Some(created.folder_path.clone());
                    }
                    let apply = Box::new(move |ed: &mut Editor, cx: &mut Context<Editor>| {
                        let Some(r) = r else {
                            settle_undo_page_op(ed, &key, None);
                            return;
                        };
                        let settled = match r {
                            Ok(created) => {
                                add_created_child(
                                    ed,
                                    &folder,
                                    FolderChild {
                                        name,
                                        path: created.folder_path.clone(),
                                        directory: true,
                                        title: Some(op.title.clone()),
                                        heading: Some(op.title.clone()),
                                        excerpt: None,
                                        page_count: Some(0),
                                    },
                                );
                                notify_library_created(ed, created.folder_path.clone(), cx);
                                Some(CreatedPageEffect {
                                    folder,
                                    path: created.folder_path,
                                    file_id: Some(created.index_file_id),
                                    add_on_restore: false,
                                    created: None,
                                    recycled: None,
                                    ..op
                                })
                            }
                            Err(e) => {
                                finish_folder_create_err(
                                    ed,
                                    &name,
                                    e,
                                    marklore_core::i18n::t("重新创建文件夹失败"),
                                    cx,
                                );
                                None
                            }
                        };
                        settle_undo_page_op(ed, &key, settled);
                        cx.notify();
                    }) as EditorApply;
                    IndexWritten { apply, unlinked: None, changed }
                },
                cx,
            );
            return Some(pending);
        }
        let waits = op.waits_for_create();
        let open_draft = load::read_open_note_full(this_ed, &op.path.join(&starter), cx);
        let changed_msg = marklore_core::i18n::tf!(
            "“{}”已有修改或已被替换，未移入回收站",
            if op.title.is_empty() { &name } else { &op.title }
        );
        if (op.file_id.is_none() && !waits)
            || open_draft.as_ref().is_some_and(|(live, dirty)| *dirty || live != &op.initial_text)
        {
            this_ed.show_toast(changed_msg, cx);
            return None;
        }
        let recycled = std::sync::Arc::new(std::sync::OnceLock::new());
        let pending = CreatedPageEffect {
            file_id: None,
            add_on_restore: true,
            recycled: Some(recycled.clone()),
            ..op.clone()
        };
        let key = pending.clone();
        queue_index_write(
            this_ed,
            move |moved| {
                let (folder, path) = (moved.path(&op.folder), moved.path(&op.path));
                // A previously created folder may be gone; a re-create may have failed.
                let r = op.expected_id().filter(|_| waits || path.is_dir()).map(|expected_id| {
                    let (path, root) = queued_target(root.as_deref(), &op.path, moved).map_err(|msg| {
                        treeops::RecycleCheckedError::Failed(named_refusal(&name, &msg))
                    })?;
                    treeops::recycle_folder_with_index_matching_identity(
                        root.as_deref(),
                        &path,
                        &starter,
                        &expected_id,
                        op.initial_text.as_bytes(),
                    )
                });
                let recycled_now = matches!(r, Some(Ok(())));
                let _ = recycled.set(recycled_now);
                let changed = recycled_now.then(|| path.clone());
                let apply = Box::new(move |ed: &mut Editor, cx: &mut Context<Editor>| {
                    finish_recycle(ed, r, &key, &folder, &path, &name, changed_msg, cx);
                }) as EditorApply;
                IndexWritten { apply, unlinked: None, changed }
            },
            cx,
        );
        return Some(pending);
    }
    if op.add_on_restore {
        if let Err(msg) = lexical_child_path(&op.folder, &name) {
            this_ed.show_toast(msg, cx);
            return None;
        }
        let cell = std::sync::Arc::new(std::sync::OnceLock::new());
        let pending = CreatedPageEffect {
            file_id: None,
            add_on_restore: false,
            is_folder: false,
            starter_index_name: None,
            created: Some(cell.clone()),
            recycled: None,
            ..op.clone()
        };
        let key = pending.clone();
        queue_index_write(
            this_ed,
            move |moved| {
                let folder = moved.path(&op.folder);
                // A redo behind a failed undo has nothing to put back.
                let r = (!op.recycle_failed()).then(|| {
                    queued_target(root.as_deref(), &op.folder, moved)
                        .and_then(|(folder, root)| new_child_path(root.as_deref(), &folder, &name))
                        .map_err(NewPageError::Invalid)
                        .and_then(|dest| {
                            match treeops::create_file_atomic_no_replace_with_id(&dest, op.initial_text.as_bytes()) {
                                Ok(id) => Ok((dest, id)),
                                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(NewPageError::Exists),
                                Err(_) => Err(NewPageError::Failed),
                            }
                        })
                });
                let mut changed = None;
                if let Some(Ok((dest, id))) = &r {
                    let _ = cell.set(id.clone());
                    changed = Some(dest.clone());
                }
                let apply = Box::new(move |ed: &mut Editor, cx: &mut Context<Editor>| {
                    let Some(r) = r else {
                        settle_undo_page_op(ed, &key, None);
                        return;
                    };
                    let settled = match r {
                        Ok((dest_path, new_id)) => {
                            add_created_child(
                                ed,
                                &folder,
                                FolderChild {
                                    name,
                                    path: dest_path.clone(),
                                    directory: false,
                                    title: Some(op.title.clone()),
                                    heading: Some(op.title.clone()),
                                    excerpt: None,
                                    page_count: None,
                                },
                            );
                            notify_library_created(ed, dest_path.clone(), cx);
                            Some(CreatedPageEffect {
                                folder,
                                path: dest_path,
                                title: op.title,
                                initial_text: op.initial_text,
                                file_id: Some(new_id),
                                add_on_restore: false,
                                is_folder: false,
                                starter_index_name: None,
                                created: None,
                                recycled: None,
                            })
                        }
                        Err(NewPageError::Exists) => {
                            mark_folder_stale(ed);
                            ed.show_toast(marklore_core::i18n::tf!("“{}”已存在，未覆盖", name), cx);
                            None
                        }
                        Err(NewPageError::Invalid(msg)) => {
                            ed.show_toast(named_refusal(&name, &msg), cx);
                            None
                        }
                        Err(NewPageError::Failed) => {
                            ed.show_toast(marklore_core::i18n::t("重新创建文件失败"), cx);
                            None
                        }
                    };
                    settle_undo_page_op(ed, &key, settled);
                    cx.notify();
                }) as EditorApply;
                IndexWritten { apply, unlinked: None, changed }
            },
            cx,
        );
        return Some(pending);
    }
    let waits = op.waits_for_create();
    let open_draft = load::read_open_note_full(this_ed, &op.path, cx);
    let changed_msg = marklore_core::i18n::tf!(
        "“{}”已有修改或已被替换，未移入回收站",
        if op.title.is_empty() { &name } else { &op.title }
    );
    if (op.file_id.is_none() && !waits)
        || open_draft.as_ref().is_some_and(|(live, dirty)| *dirty || live != &op.initial_text)
    {
        this_ed.show_toast(changed_msg, cx);
        return None;
    }
    let recycled = std::sync::Arc::new(std::sync::OnceLock::new());
    let pending = CreatedPageEffect {
        file_id: None,
        add_on_restore: true,
        is_folder: false,
        starter_index_name: None,
        recycled: Some(recycled.clone()),
        ..op.clone()
    };
    let key = pending.clone();
    queue_index_write(
        this_ed,
        move |moved| {
            let (folder, path) = (moved.path(&op.folder), moved.path(&op.path));
            // A previously created file may be gone; a re-create may have failed.
            let r = op.expected_id().filter(|_| waits || path.is_file()).map(|expected_id| {
                let (path, root) = queued_target(root.as_deref(), &op.path, moved)
                    .map_err(|msg| treeops::RecycleCheckedError::Failed(named_refusal(&name, &msg)))?;
                treeops::recycle_file_matching_identity(
                    root.as_deref(),
                    &path,
                    &expected_id,
                    op.initial_text.as_bytes(),
                )
            });
            let recycled_now = matches!(r, Some(Ok(())));
            let _ = recycled.set(recycled_now);
            let changed = recycled_now.then(|| path.clone());
            let apply = Box::new(move |ed: &mut Editor, cx: &mut Context<Editor>| {
                finish_recycle(ed, r, &key, &folder, &path, &name, changed_msg, cx);
            }) as EditorApply;
            IndexWritten { apply, unlinked: None, changed }
        },
        cx,
    );
    Some(pending)
}

/// Applies a queued undo/redo recycle: `None` when the re-create it
/// followed did not make anything (that failure was already shown).
#[allow(clippy::too_many_arguments)]
fn finish_recycle(
    ed: &mut Editor,
    r: Option<Result<(), treeops::RecycleCheckedError>>,
    key: &CreatedPageEffect,
    folder: &std::path::Path,
    path: &std::path::Path,
    name: &str,
    changed_msg: String,
    cx: &mut Context<Editor>,
) {
    match r {
        Some(Ok(())) => {
            remove_recycled_child(ed, folder, path, name);
            notify_library_created(ed, path.to_path_buf(), cx);
        }
        None => settle_undo_page_op(ed, key, None),
        Some(Err(treeops::RecycleCheckedError::Changed)) => {
            ed.show_toast(changed_msg, cx);
            settle_undo_page_op(ed, key, None);
        }
        Some(Err(
            treeops::RecycleCheckedError::Unsupported(msg) | treeops::RecycleCheckedError::Failed(msg),
        )) => {
            ed.show_toast(msg, cx);
            settle_undo_page_op(ed, key, None);
        }
    }
    cx.notify();
}

pub(super) fn start_index_new_entry(
    this_ed: &mut Editor,
    kind: NewEntryKind,
    run_idx: usize,
    mut parent: Option<NewPageParent>,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if this_ed.modes.mode != crate::modes::Mode::Edit
        || this_ed.is_diff()
        || this_ed.is_generated_index()
    {
        return;
    }
    if let Some(p) = &mut parent {
        let Some(verified) = actions::resolve_row_action_target(this_ed, &mut p.row, Some(window), cx)
        else {
            return;
        };
        p.fold_key = verified.fold_key;
        p.default_closed = verified.default_closed;
        p.child_path = verified.child_path;
    } else {
        this_ed.commit_pending_source(cx);
        actions::commit_active_inline_edits(this_ed, window, cx);
        if this_ed
            .index_view
            .as_ref()
            .is_some_and(|ix| ix.doc_rev != this_ed.doc_rev())
        {
            load::sync_index_view(this_ed, cx);
        }
    }
    if let Some(ref p) = parent {
        actions::set_index_fold(this_ed, &p.fold_key, p.default_closed, false, p.child_path.clone(), cx);
    }
    let placeholder = match kind {
        NewEntryKind::Page => marklore_core::i18n::t("新页面名称"),
        NewEntryKind::Folder => marklore_core::i18n::t("新文件夹名称"),
    };
    let weak = cx.weak_entity();
    let mut style = this_ed.style.clone();
    style.font = ui_font(cx);
    let input = cx.new(|cx| {
        FindInput::new_single_line(
            "ix-new-page",
            "TreeInput",
            placeholder,
            false,
            style,
            weak.clone(),
            Rc::new(move |ev, window, cx| {
                if let Some(ed) = weak.upgrade() {
                    match ev {
                        FindInputEvent::Submit | FindInputEvent::ShiftSubmit => {
                            ed.update(cx, |e, cx| commit_index_new_page(e, window, cx));
                        }
                        FindInputEvent::Cancel => {
                            ed.update(cx, |e, cx| cancel_index_new_page(e, true, window, cx));
                        }
                        _ => {}
                    }
                }
            }),
            cx,
        )
    });
    let z = render::index_zoom(this_ed);
    input.update(cx, |inp, cx| {
        let new_kind = match kind {
            NewEntryKind::Folder => crate::indexrow::RowKind::Folder,
            NewEntryKind::Page => crate::indexrow::RowKind::Note,
        };
        let look = crate::indexrow::row_look(new_kind, z, crate::theme::palette());
        inp.set_text_style(Some(look.size), look.weight == gpui::FontWeight::SEMIBOLD, cx);
    });
    let fh = input.read(cx).focus_handle(cx);
    window.focus(&fh, cx);
    let blur_sub = cx.on_blur(&fh, window, |e, w, cx| {
        cancel_index_new_page(e, false, w, cx);
    });
    let (parent_ix_id, parent_entry_index) = match parent {
        Some(p) => (Some(p.row.ix_id), Some(p.row.entry_index)),
        None => (None, None),
    };
    if let Some(ix) = &mut this_ed.index_view {
        ix.new_page = Some(NewPageState {
            kind,
            run_idx,
            parent_ix_id,
            parent_entry_index,
            input,
            queued: false,
            _blur_sub: blur_sub,
        });
        ix.mark_dirty();
    }
    cx.notify();
}

/// Adds the new page's or folder's entry to the index text as one undo step
/// (with `page_op` to undo the create), at the run or under the parent row
/// the input row was opened for.
fn insert_new_entry(
    this_ed: &mut Editor,
    title: &str,
    href: &str,
    run_idx: usize,
    parent_entry_index: Option<usize>,
    page_op: Option<CreatedPageEffect>,
    cx: &mut Context<Editor>,
) {
    let text = this_ed.note_text();
    let edit = if parent_entry_index.is_some() {
        index_list::insert_entry(&text, title, href, parent_entry_index, IndexPlace::Into)
    } else {
        index_list::insert_entry_in_run(&text, title, href, run_idx)
    };
    if let Some(edit) = edit {
        actions::apply_index_edit(this_ed, edit.text, edit.line, page_op, cx);
    } else {
        cx.notify();
    }
}

/// What submitting the new-entry input does: an empty name closes it; a name
/// typed while the folder listing refreshes (no Ready folder) stays in the
/// input for another try; otherwise it is created in the listed folder.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NewEntrySubmit {
    Close,
    Wait,
    Create(std::path::PathBuf),
}

pub(crate) fn new_entry_submit(typed: &str, ready_folder: Option<std::path::PathBuf>) -> NewEntrySubmit {
    match ready_folder {
        _ if typed.is_empty() => NewEntrySubmit::Close,
        None => NewEntrySubmit::Wait,
        Some(folder) => NewEntrySubmit::Create(folder),
    }
}

pub(super) fn commit_index_new_page(
    this_ed: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some((typed, is_folder, run_idx, parent_entry_index)) = this_ed
        .index_view
        .as_ref()
        .and_then(|ix| ix.new_page.as_ref())
        // A name already waiting for its write is not submitted again.
        .filter(|np| !np.queued)
        .map(|np| {
            (
                np.input.read(cx).text.trim().to_string(),
                np.kind == NewEntryKind::Folder,
                np.run_idx,
                np.parent_entry_index,
            )
        })
    else {
        return;
    };
    let folder_path = this_ed
        .index_view
        .as_ref()
        .and_then(|ix| ix.folder.as_ref())
        .filter(|f| f.status == LoadStatus::Ready)
        .map(|f| f.folder_path.clone());
    let folder_path = match new_entry_submit(&typed, folder_path) {
        NewEntrySubmit::Close => {
            close_new_entry_input(this_ed, window, cx);
            cx.notify();
            return;
        }
        NewEntrySubmit::Wait => {
            this_ed.show_toast(marklore_core::i18n::t("目录正在更新，请稍后再试。"), cx);
            cx.notify();
            return;
        }
        NewEntrySubmit::Create(folder_path) => folder_path,
    };
    let root = this_ed.library_root.clone();
    // A name refused here, or by its write, leaves the input open with what
    // was typed.
    let refuse = |this_ed: &mut Editor, msg: String, cx: &mut Context<Editor>| {
        this_ed.show_toast(msg, cx);
        cx.notify();
    };

    if is_folder {
        let title = typed.clone();
        let folder_name = treeops::safe_file_name(&title, "", MAX_PAGE_NAME_UTF16);
        if folder_name.is_empty() {
            return refuse(this_ed, marklore_core::i18n::t("名称不能为空").to_string(), cx);
        }
        let starter_name = treeops::starter_index_name_for(
            this_ed.file.file_name().and_then(|n| n.to_str()),
        );
        let existing = this_ed
            .index_view
            .as_ref()
            .and_then(|ix| ix.folder.as_ref())
            .and_then(|f| f.child(Some(&folder_name)))
            .cloned();
        let use_explicit_index = this_ed.index_view.as_ref().is_some_and(|ix| {
            ix.scan
                .entries
                .iter()
                .any(|e| explicit_folder_index_name(&e.href).is_some())
        });
        let href_for = move |name: &str, is_dir: bool| {
            if is_dir && use_explicit_index {
                format!(
                    "{}{}",
                    index_list::href_for(name, true),
                    index_list::href_for(starter_name, false)
                )
            } else {
                index_list::href_for(name, is_dir)
            }
        };
        if let Some(ex) = existing {
            close_new_entry_input(this_ed, window, cx);
            let href = href_for(&ex.name, ex.directory);
            insert_new_entry(this_ed, &title, &href, run_idx, None, None, cx);
            return;
        }
        if let Err(msg) = lexical_child_path(&folder_path, &folder_name) {
            return refuse(this_ed, msg, cx);
        }
        let held = hold_new_entry_input(this_ed, window, cx);
        let initial_text = format!("# {title}\n\n");
        let index_file = this_ed.file.clone();
        queue_index_write(
            this_ed,
            move |moved| {
                // In its turn: the index and its folder where moves left them,
                // checked under the library holding them then.
                let index_file = moved.path(&index_file);
                let r = queued_target(root.as_deref(), &folder_path, moved)
                    .map_err(treeops::FolderCreateError::InvalidPath)
                    .and_then(|(folder, root)| {
                        treeops::create_folder_with_index(
                            root.as_deref(),
                            &folder,
                            &folder_name,
                            starter_name,
                            initial_text.as_bytes(),
                        )
                    });
                let folder_path = moved.path(&folder_path);
                let unlinked = r.is_ok().then(|| title.clone());
                let changed = r.as_ref().ok().map(|c| c.folder_path.clone());
                let apply = Box::new(move |ed: &mut Editor, cx: &mut Context<Editor>| {
                    release_new_entry_input(ed, held, r.is_ok(), cx);
                    let created = match r {
                        Ok(c) => c,
                        Err(e) => {
                            let e = match e {
                                treeops::FolderCreateError::InvalidPath(msg) => {
                                    treeops::FolderCreateError::InvalidPath(named_refusal(&title, &msg))
                                }
                                e => e,
                            };
                            finish_folder_create_err(
                                ed,
                                &folder_name,
                                e,
                                marklore_core::i18n::t("创建文件夹失败"),
                                cx,
                            );
                            cx.notify();
                            return;
                        }
                    };
                    if !still_on_index(ed, &index_file, &title, cx) {
                        return;
                    }
                    add_created_child(
                        ed,
                        &folder_path,
                        FolderChild {
                            name: folder_name.clone(),
                            path: created.folder_path.clone(),
                            directory: true,
                            title: Some(title.clone()),
                            heading: Some(title.clone()),
                            excerpt: None,
                            page_count: Some(0),
                        },
                    );
                    notify_library_created(ed, created.folder_path.clone(), cx);
                    let op = CreatedPageEffect {
                        folder: folder_path,
                        path: created.folder_path,
                        title: title.clone(),
                        initial_text,
                        file_id: Some(created.index_file_id),
                        add_on_restore: true,
                        is_folder: true,
                        starter_index_name: Some(starter_name.to_string()),
                        created: None,
                        recycled: None,
                    };
                    let href = href_for(&folder_name, true);
                    insert_new_entry(ed, &title, &href, run_idx, None, Some(op), cx);
                }) as EditorApply;
                IndexWritten { apply, unlinked, changed }
            },
            cx,
        );
        return;
    }

    let ext = actions::note_ext_for(&typed).unwrap_or(".md");
    let title = if actions::note_ext_for(&typed).is_some() {
        index_list::title_for(&typed).trim().to_string()
    } else {
        typed.clone()
    };
    let file_name = treeops::safe_file_name(&title, ext, MAX_PAGE_NAME_UTF16);
    if title.is_empty() || file_name.is_empty() {
        return refuse(this_ed, marklore_core::i18n::t("名称不能为空").to_string(), cx);
    }

    let existing = this_ed
        .index_view
        .as_ref()
        .and_then(|ix| ix.folder.as_ref())
        .and_then(|f| f.child(Some(&file_name)))
        .cloned();
    if let Some(ex) = existing {
        close_new_entry_input(this_ed, window, cx);
        let href = index_list::href_for(&ex.name, ex.directory);
        insert_new_entry(this_ed, &title, &href, run_idx, parent_entry_index, None, cx);
        return;
    }
    if let Err(msg) = lexical_child_path(&folder_path, &file_name) {
        return refuse(this_ed, msg, cx);
    }
    let held = hold_new_entry_input(this_ed, window, cx);
    let initial_text = treeops::set_note_name("", Some(&title), Some(&title), true)
        .unwrap_or_else(|| format!("# {title}\n"));
    let index_file = this_ed.file.clone();
    queue_index_write(
        this_ed,
        move |moved| {
            let (index_file, folder_path, r) =
                new_page_write(root, &index_file, &folder_path, &file_name, &initial_text, moved);
            let unlinked = r.is_ok().then(|| title.clone());
            let changed = created_dest(&r);
            let apply = Box::new(move |ed: &mut Editor, cx: &mut Context<Editor>| {
                release_new_entry_input(ed, held, r.is_ok(), cx);
                let (dest_path, file_id) = match r {
                    Ok(created) => created,
                    Err(NewPageError::Exists) => {
                        mark_folder_stale(ed);
                        ed.show_toast(marklore_core::i18n::tf!("“{}”已存在，未覆盖", file_name), cx);
                        cx.notify();
                        return;
                    }
                    Err(NewPageError::Invalid(msg)) => {
                        ed.show_toast(named_refusal(&title, &msg), cx);
                        cx.notify();
                        return;
                    }
                    Err(NewPageError::Failed) => {
                        ed.show_toast(marklore_core::i18n::t("创建文件失败"), cx);
                        cx.notify();
                        return;
                    }
                };
                if !still_on_index(ed, &index_file, &title, cx) {
                    return;
                }
                add_created_child(
                    ed,
                    &folder_path,
                    FolderChild {
                        name: file_name.clone(),
                        path: dest_path.clone(),
                        directory: false,
                        title: Some(title.clone()),
                        heading: Some(title.clone()),
                        excerpt: None,
                        page_count: None,
                    },
                );
                notify_library_created(ed, dest_path.clone(), cx);
                let op = CreatedPageEffect {
                    folder: folder_path,
                    path: dest_path,
                    title: title.clone(),
                    initial_text,
                    file_id: Some(file_id),
                    add_on_restore: true,
                    is_folder: false,
                    starter_index_name: None,
                    created: None,
                    recycled: None,
                };
                let href = index_list::href_for(&file_name, false);
                insert_new_entry(ed, &title, &href, run_idx, parent_entry_index, Some(op), cx);
            }) as EditorApply;
            IndexWritten { apply, unlinked, changed }
        },
        cx,
    );
}

/// Closes the new-entry input once its name is taken (or it was empty).
fn close_new_entry_input(this_ed: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    if let Some(ix) = &mut this_ed.index_view {
        ix.new_page = None;
        ix.mark_dirty();
    }
    window.focus(&this_ed.focus, cx);
}

/// The new-entry input a queued create was submitted from.
#[derive(Clone, Copy)]
struct HeldInput {
    input: gpui::EntityId,
    window: gpui::AnyWindowHandle,
}

/// Keeps the input open with what was typed, read-only, while its create
/// waits in the queue (submitting it again does nothing meanwhile), so a
/// create that succeeds never closes over text typed after submitting.
fn hold_new_entry_input(this_ed: &mut Editor, window: &Window, cx: &mut Context<Editor>) -> Option<HeldInput> {
    let np = this_ed.index_view.as_mut()?.new_page.as_mut()?;
    np.queued = true;
    np.input.update(cx, |input, cx| input.set_read_only(true, cx));
    Some(HeldInput { input: np.input.entity_id(), window: window.window_handle() })
}

/// Settles a held input once its write ran: closed after a create (focus
/// back on the editor if it was still in the input), editable again with the
/// typed name after a refusal, so it can be corrected. An input closed or
/// replaced meanwhile is left alone.
fn release_new_entry_input(ed: &mut Editor, held: Option<HeldInput>, created: bool, cx: &mut Context<Editor>) {
    let Some(held) = held else { return };
    let Some(ix) = &mut ed.index_view else { return };
    if ix.new_page.as_ref().is_none_or(|np| np.input.entity_id() != held.input) {
        return;
    }
    if !created {
        if let Some(np) = &mut ix.new_page {
            np.queued = false;
            np.input.update(cx, |input, cx| input.set_read_only(false, cx));
        }
        return;
    }
    let Some(np) = ix.new_page.take() else { return };
    ix.mark_dirty();
    let input_focus = np.input.read(cx).focus_handle(cx);
    let focus = ed.focus.clone();
    cx.defer(move |cx| {
        let _ = cx.update_window(held.window, |_, window, cx| {
            if input_focus.is_focused(window) {
                window.focus(&focus, cx);
            }
        });
    });
}

/// A queued create refused in its turn names what was typed (its input
/// may have closed by then).
pub(super) fn named_refusal(name: &str, msg: &str) -> String {
    marklore_core::i18n::tf!("{name}：{e}", name => name, e => msg)
}

pub(super) fn cancel_index_new_page(
    this_ed: &mut Editor,
    refocus: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if this_ed
        .index_view
        .as_mut()
        .and_then(|ix| ix.new_page.take())
        .is_some()
    {
        if let Some(ix) = &mut this_ed.index_view {
            ix.mark_dirty();
        }
        if refocus {
            window.focus(&this_ed.focus, cx);
        }
        cx.notify();
    }
}
