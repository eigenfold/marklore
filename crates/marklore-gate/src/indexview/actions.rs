use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{Bounds, Context, Entity, Focusable, FontWeight, Pixels, Point, Window, point, px};
use marklore_core::index_list::{self, IndexScan, Place as IndexPlace};
use marklore_core::treeops;

use crate::editor::{Editor, EditorEvent, OpenDisposition, OpenTarget};
use crate::find::{FindInput, FindInputEvent};
use crate::indexrow::RowKind;
use crate::shell_style::{space, ui_font};
use crate::theme;
use super::*;

pub(super) fn apply_index_edit(this_ed: &mut Editor,
    next_text: String,
    focus_line: Option<usize>,
    page_op: Option<CreatedPageEffect>,
    cx: &mut Context<Editor>,
) -> bool {
    actions::apply_index_edit_with_change(this_ed, next_text, focus_line, page_op, None, cx)
}

pub(super) fn apply_index_edit_with_change(this_ed: &mut Editor,
    next_text: String,
    focus_line: Option<usize>,
    page_op: Option<CreatedPageEffect>,
    explicit_change: Option<index_list::TextChange>,
    cx: &mut Context<Editor>,
) -> bool {
    let before_text = this_ed.note_text();
    if this_ed.is_diff() || this_ed.is_generated_index() || next_text == before_text {
        return false;
    }
    let before_rev = this_ed.doc_rev();
    let diff = explicit_change.or_else(|| index_list::difference(&before_text, &next_text));
    let mut snap = this_ed.snapshot();
    snap.index_line = this_ed.index_focused_entry_line();
    snap.index_page_op = page_op.as_ref().map(|p| p.inverted());
    this_ed.push_undo(snap);

    actions::apply_index_text_direct(this_ed, next_text, focus_line, cx);
    let after_rev = this_ed.doc_rev();
    if let Some(ix) = &mut this_ed.index_view {
        ix.last_edit_delta = diff.map(|d| (before_rev, after_rev, d));
        ix.pending_rename = None;
        ix.just_undid_rename = None;
    }
    true
}

pub(super) fn apply_index_text_direct(this_ed: &mut Editor,
    next_text: String,
    focus_line: Option<usize>,
    cx: &mut Context<Editor>,
) {
    let before_len = this_ed.undo.shadow_len();
    let (lo, old_hi) = this_ed.doc.sync_index_runs_from_text(&next_text);
    this_ed.modes_text_applied(&next_text, cx);
    this_ed.bump_rev();
    let new_len = this_ed.doc.blocks.len();
    let lo = lo.min(before_len).min(new_len);
    let old_hi = old_hi.clamp(lo, before_len);
    if let Some(new_hi) = (old_hi + new_len).checked_sub(before_len).filter(|&nh| nh >= lo && nh <= new_len) {
        this_ed.follow_blocks(lo, old_hi, new_hi);
        this_ed.note_outline_touch(lo, old_hi, new_hi);
    } else {
        this_ed.follow_blocks(0, before_len, new_len);
        this_ed.undo.init_shadow(&this_ed.doc, false, this_ed.doc_rev());
        this_ed.note_outline_touch(0, before_len, new_len);
    }
    this_ed.refresh_dirty(&next_text);
    this_ed.active = None;
    this_ed.places.clear();
    this_ed.places_rev = 0;
    if let Some(ix) = &mut this_ed.index_view {
        ix.focus_line_after = focus_line;
        ix.close_relocate();
        ix.last_edit_delta = None;
        ix.pending_rename = None;
        ix.just_undid_rename = None;
        ix.mark_dirty();
    }
    this_ed.on_find_doc_edited(cx);
    cx.notify();
}

pub(super) fn try_undo_index_rename(this_ed: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> bool {
    let Some(pending) = this_ed
        .index_view
        .as_mut()
        .and_then(|ix| ix.pending_rename.take())
    else {
        return false;
    };
    let Some(shell_weak) = this_ed.ai_marks.shell.clone() else {
        return false;
    };
    let Some(shell) = shell_weak.upgrade() else {
        return false;
    };
    let cur_text = this_ed.note_text();
    let eligible = {
        let s = shell.read(cx);
        is_pending_rename_eligible(
            &pending,
            this_ed.doc_rev(),
            &cur_text,
            s.last_move_token(),
        )
    };
    if !eligible {
        return false;
    }
    let ed_id = cx.entity_id();
    window.defer(cx, move |window, cx| {
        let _ = shell.update(cx, |s, cx| {
            s.undo_index_rename(ed_id, pending, window, cx);
        });
    });
    true
}

pub(super) fn try_redo_index_rename_guard(this_ed: &mut Editor, cx: &mut Context<Editor>) -> bool {
    let Some(snap) = this_ed
        .index_view
        .as_ref()
        .and_then(|ix| ix.just_undid_rename.as_ref())
        .cloned()
    else {
        return false;
    };
    if this_ed.doc_rev() == snap.doc_rev && this_ed.note_text() == snap.text {
        this_ed.show_toast(marklore_core::i18n::t("改名无法重做"), cx);
        return true;
    }
    if let Some(ix) = &mut this_ed.index_view {
        ix.just_undid_rename = None;
    }
    false
}

pub(super) use super::create::{
    apply_created_page_effect, cancel_index_new_page, start_index_new_entry,
};

pub(super) fn restore_index_snapshot(this_ed: &mut Editor,
    raw_text: String,
    index_line: Option<usize>,
    page_op: Option<CreatedPageEffect>,
    cx: &mut Context<Editor>,
) -> Option<CreatedPageEffect> {
    let reverse_op = page_op.and_then(|op| actions::apply_created_page_effect(this_ed, op, cx));
    actions::apply_index_text_direct(this_ed, raw_text, index_line, cx);
    reverse_op
}

pub(super) fn collect_group_clip_slots(slots: &[IndexSlot], fold_key: &str) -> Option<(usize, Vec<IndexSlot>)> {
    let (a, r) = slots::clip_range(slots, &crate::motion::FoldKey::IndexGroup(fold_key.to_string()))?;
    Some((a, slots[r].to_vec()))
}

pub(super) fn collect_unlisted_clip_slots(slots: &[IndexSlot]) -> Option<(usize, Vec<IndexSlot>)> {
    let (a, r) = slots::clip_range(slots, &crate::motion::FoldKey::IndexUnlisted)?;
    Some((a, slots[r].to_vec()))
}

fn fold_ctx(this_ed: &Editor, owner: gpui::EntityId, animate: bool) -> crate::indexrow::FoldMotionCtx {
    crate::indexrow::FoldMotionCtx {
        owner,
        rev: this_ed.doc_rev(),
        mode: this_ed.modes.mode as u8,
        viewport_h: this_ed
            .viewport_h
            .max(f32::from(this_ed.list.viewport_bounds().size.height))
            .max(crate::motion::FOLD_SHORT_PX),
        animate,
    }
}

pub(super) fn begin_slot_fold_motion(
    this_ed: &mut Editor,
    key: crate::motion::FoldKey,
    anchor_ix: usize,
    desc: Vec<IndexSlot>,
    open_h: Option<f32>,
    target_expanded: bool,
    animate: bool,
    owner: gpui::EntityId,
) {
    let fctx = fold_ctx(this_ed, owner, animate);
    if let Some(ix) = &mut this_ed.index_view {
        fctx.start(&mut ix.fold_clips, key, anchor_ix, desc, open_h, target_expanded);
    } else {
        crate::motion::fold_cancel(owner, &key);
    }
}

/// The view stays put on the first moving group at or below its top, as a
/// level of section folds does.
pub(super) fn set_level_fold_anchor(this_ed: &Editor, owner: gpui::EntityId, anchors: &[usize]) -> Option<usize> {
    let top = this_ed.list.logical_scroll_top().item_ix;
    let first = anchors.iter().copied().filter(|&a| a >= top).min();
    let anchor = first.or_else(|| anchors.iter().copied().min())?;
    crate::motion::fold_set_anchor(owner, anchor);
    Some(anchor)
}

/// The groups an outline +/- step moves (#T318): of the `targets` it folds
/// (`closed`) or unfolds, those whose state changes, less any inside another
/// such group (that group's clip carries them), in row order, together with
/// the total number of changed groups including inner ones.
pub(super) fn level_fold_moving(slots: &[IndexSlot], targets: &[(String, bool)], closed: bool) -> (Vec<String>, usize) {
    let h = slots::project_index_hierarchy(slots);
    let wanted: HashSet<&str> = targets.iter().map(|(k, _)| k.as_str()).collect();
    let changing: Vec<(usize, &EntryRowData)> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| match s {
            IndexSlot::Entry(r) if r.expandable && r.closed != closed && wanted.contains(r.fold_key.as_str()) => {
                Some((i, &**r))
            }
            _ => None,
        })
        .collect();
    let changed_count = changing.len();
    let keys: HashSet<&str> = changing.iter().map(|(_, r)| r.fold_key.as_str()).collect();
    let moving = changing
        .into_iter()
        .filter(|(i, _)| !h.has_ancestor_fold_key(*i, &keys))
        .map(|(_, r)| r.fold_key.clone())
        .collect();
    (moving, changed_count)
}

/// Folds (`closed`) or unfolds the `moving` groups of an outline +/- step
/// with a single group's motion (#T318); `change` sets the folds. A bulk
/// level (`changed_count` over the limit, inner groups included), reduced
/// motion and scripts show the final state at once.
pub(super) fn fold_index_level(
    this_ed: &mut Editor,
    moving: &[String],
    changed_count: usize,
    closed: bool,
    change: impl FnOnce(&mut Editor),
    cx: &mut Context<Editor>,
) {
    let owner = cx.entity_id();
    let animate = crate::motion::enabled(cx) && !crate::motion::fold_is_bulk(changed_count);
    let key_of = |fk: &str| crate::motion::FoldKey::IndexGroup(fk.to_string());
    let mut reversing = Vec::new();
    let mut snaps = Vec::new();
    if animate && let Some(ix) = &this_ed.index_view {
        for fk in moving {
            if ix.fold_clips.contains_key(&key_of(fk)) {
                reversing.push(fk.clone());
            } else if closed && let Some((anchor_ix, desc)) = collect_group_clip_slots(&ix.slots, fk) {
                snaps.push((fk.clone(), anchor_ix, desc));
            }
        }
    }
    let snaps: Vec<_> = snaps
        .into_iter()
        .map(|(fk, anchor_ix, desc)| {
            let open_h = slots::measure_slot_heights(this_ed, &desc, anchor_ix + 1);
            (fk, anchor_ix, desc, open_h)
        })
        .collect();

    change(this_ed);
    this_ed.modes.folds.changed();
    if let Some(ix) = &mut this_ed.index_view {
        ix.too_large_sig = None;
        ix.pending_expand_folds.retain(|k| !moving.contains(k));
        if animate && !closed {
            ix.pending_expand_folds.extend(moving.iter().filter(|k| !reversing.contains(k)).cloned());
        }
        ix.mark_dirty();
    }
    if !animate {
        for fk in moving {
            let key = key_of(fk);
            if let Some(ix) = &mut this_ed.index_view {
                crate::indexrow::cancel_fold_clip(&mut ix.fold_clips, owner, &key);
            } else {
                crate::motion::fold_cancel(owner, &key);
            }
        }
        return;
    }
    let fctx = fold_ctx(this_ed, owner, true);
    let mut anchors = Vec::new();
    for fk in reversing {
        let key = key_of(&fk);
        let anchor_ix = this_ed
            .index_view
            .as_ref()
            .and_then(|ix| slots::live_hierarchy(ix).descendant_range_by_fold_key(&fk).map(|(i, _)| i))
            .unwrap_or(0);
        if let Some(ix) = &mut this_ed.index_view && fctx.reverse(&mut ix.fold_clips, key, anchor_ix, !closed) {
            anchors.push((fk, anchor_ix));
        }
    }
    for (fk, anchor_ix, desc, open_h) in snaps {
        begin_slot_fold_motion(this_ed, key_of(&fk), anchor_ix, desc, open_h, false, true, owner);
        anchors.push((fk, anchor_ix));
    }
    // These rows are the list's before the rebuild, which drops the rows of
    // the groups that fold: the anchor moves to its group's rebuilt row then.
    let rows: Vec<usize> = anchors.iter().map(|(_, a)| *a).collect();
    let kept = set_level_fold_anchor(this_ed, owner, &rows)
        .and_then(|row| anchors.into_iter().find(|(_, a)| *a == row))
        .map(|(fk, _)| fk);
    if let Some(ix) = &mut this_ed.index_view {
        ix.group_fold_anchor = kept;
    }
}

fn toggle_slot_fold(
    this_ed: &mut Editor,
    anim_key: crate::motion::FoldKey,
    pending_key: &str,
    next_closed: bool,
    cx: &mut Context<Editor>,
    mutate: impl FnOnce(&mut Editor),
) {
    let animate = crate::motion::enabled(cx);
    let owner = cx.entity_id();
    let already_animating = this_ed
        .index_view
        .as_ref()
        .is_some_and(|ix| ix.fold_clips.contains_key(&anim_key));
    let collapse_snap = (!already_animating && next_closed && animate)
        .then(|| {
            let ix = this_ed.index_view.as_ref()?;
            let (a, r) = slots::clip_range(&ix.slots, &anim_key)?;
            let desc = ix.slots[r].to_vec();
            let open_h = slots::measure_slot_heights(this_ed, &desc, a + 1);
            Some((a, desc, open_h))
        })
        .flatten();
    mutate(this_ed);
    let anchor_ix = already_animating
        .then(|| this_ed.index_view.as_ref().and_then(|ix| slots::clip_range(&ix.slots, &anim_key).map(|(a, _)| a)))
        .flatten()
        .unwrap_or(0);
    let fctx = fold_ctx(this_ed, owner, animate);
    if let Some(ix) = &mut this_ed.index_view {
        ix.pending_expand_folds.retain(|k| k != pending_key);
        if !already_animating && !next_closed && animate {
            ix.pending_expand_folds.push(pending_key.to_string());
        }
        ix.mark_dirty();
        fctx.finish_toggle(&mut ix.fold_clips, anim_key, already_animating, anchor_ix, collapse_snap, next_closed);
    } else if !animate {
        crate::motion::fold_cancel(owner, &anim_key);
    }
}

pub(super) fn toggle_index_fold(this_ed: &mut Editor, fold_key: &str, default_closed: bool, child_folder: Option<PathBuf>, cx: &mut Context<Editor>) {
    let next_closed = !is_entry_closed(&this_ed.modes.folds.folded, fold_key, default_closed);
    toggle_slot_fold(
        this_ed,
        crate::motion::FoldKey::IndexGroup(fold_key.to_string()),
        fold_key,
        next_closed,
        cx,
        |ed| {
            set_entry_closed(&mut ed.modes.folds.folded, fold_key, default_closed, next_closed);
            ed.modes.folds.changed();
            if let Some(ix) = &mut ed.index_view {
                ix.too_large_sig = None;
            }
        },
    );
    if !next_closed
        && let Some(dir) = child_folder
        && this_ed
            .index_view
            .as_ref()
            .and_then(|ix| ix.subfolders.get(&marklore_core::backlinks::path_key(&dir)))
            .is_none_or(|s| s.stale)
    {
        load::start_subfolder_load(this_ed, dir, cx);
    }
    cx.notify();
}

pub(super) fn set_index_fold(this_ed: &mut Editor, fold_key: &str, default_closed: bool, closed: bool, child_folder: Option<PathBuf>, cx: &mut Context<Editor>) {
    let cur = is_entry_closed(&this_ed.modes.folds.folded, fold_key, default_closed);
    if cur != closed {
        actions::toggle_index_fold(this_ed, fold_key, default_closed, child_folder, cx);
    }
}

pub(super) fn open_index_target(this_ed: &mut Editor,
    path: Option<PathBuf>,
    owner_folder: Option<PathBuf>,
    href: &str,
    is_folder: bool,
    name_for_msg: &str,
    disposition: OpenDisposition,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let ed_dir = this_ed.index_folder_path();
    let base_dir = owner_folder.as_deref().or(ed_dir.as_deref());
    if let Some((idx_name, target_opt)) =
        resolve_explicit_index_file(path.as_deref(), owner_folder.as_deref(), &this_ed.file, href)
    {
        if let Some(target) = target_opt
            && fs::symlink_metadata(&target)
                .is_ok_and(|m| !marklore_core::library::link(&m) && m.is_file())
        {
            let anchor = extract_href_anchor(href);
            let display = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| name_for_msg.to_string());
            this_ed.open_resolved_link(
                crate::links::ResolvedLink::Note {
                    path: target,
                    display,
                    anchor,
                },
                disposition,
                window,
                cx,
            );
        } else {
            this_ed.show_toast(marklore_core::i18n::tf!("找不到“{idx_name}”", idx_name => idx_name), cx);
        }
        return;
    }
    if is_folder {
        let folder_path = path.or_else(|| base_dir.and_then(|p| resolve_relative_local_path(p, href)));
        if let Some(fp) = folder_path {
            let (idx_opt, anchor) = resolve_folder_index_target(&fp, href, |p| p.is_file());
            if let Some(idx) = idx_opt {
                let display = idx
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| name_for_msg.to_string());
                this_ed.open_resolved_link(
                    crate::links::ResolvedLink::Note {
                        path: idx,
                        display,
                        anchor,
                    },
                    disposition,
                    window,
                    cx,
                );
                return;
            }
            if fp.is_dir() {
                this_ed.emit_event(EditorEvent::Open { target: OpenTarget::Folder(fp), disposition }, cx);
                return;
            }
        }
        this_ed.show_toast(marklore_core::i18n::tf!("文件夹“{name_for_msg}”里没有目录文件", name_for_msg => name_for_msg), cx);
        return;
    }
    let anchor = extract_href_anchor(href);
    if let Some(p) = path {
        let display = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| name_for_msg.to_string());
        this_ed.open_resolved_link(
            crate::links::ResolvedLink::Note {
                path: p,
                display,
                anchor,
            },
            disposition,
            window,
            cx,
        );
        return;
    }
    let target = index_list::link_target(href);
    if index_list::is_local_href(&target)
        && let Some(resolved) = owner_folder.as_deref().and_then(|b| resolve_relative_local_path(b, &target))
        && fs::symlink_metadata(&resolved)
            .is_ok_and(|m| !marklore_core::library::link(&m) && m.is_file())
        && resolved
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(index_list::is_note_name)
    {
        let display = resolved
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| name_for_msg.to_string());
        this_ed.open_resolved_link(
            crate::links::ResolvedLink::Note {
                path: resolved,
                display,
                anchor,
            },
            disposition,
            window,
            cx,
        );
        return;
    }
    this_ed.open_link(&target, disposition, window, cx);
}


/// What creating a missing index entry's page or folder came to: on success
/// the entry's path and what was new on disk (the entry itself, or only the
/// index file added to a folder that was already there).
#[derive(Debug)]
pub(crate) enum MissingCreated {
    Done { path: PathBuf, created: PathBuf },
    Exists(String),
    Invalid(String),
    Failed,
}

/// What a missing index entry is made as: a note with its text, or a
/// folder, with an index file (name, text) when the link names one.
pub(crate) enum MissingMake {
    Note(String),
    Folder(Option<(String, String)>),
}

/// The disk half of a queued missing-entry create. In its turn it finds the
/// target where confirmed moves left it (a renamed folder keeps getting its
/// index), checks it under the library holding it then, and creates
/// it there without replacing anything. `label` names the entry in a
/// refusal.
pub(crate) fn missing_entry_write(
    root: &Path,
    target: &Path,
    label: &str,
    make: MissingMake,
    moved: &crate::treedialogs::MovedSince,
) -> MissingCreated {
    let refused = |msg: &str| MissingCreated::Invalid(super::create::named_refusal(label, msg));
    let (target, root) = match super::create::queued_target(Some(root), target, moved) {
        Ok((target, Some(root))) => (target, root),
        Ok((_, None)) => return MissingCreated::Failed,
        Err(msg) => return refused(&msg),
    };
    let (Some(parent), Some(name)) = (target.parent(), target.file_name().and_then(|n| n.to_str())) else {
        return refused(marklore_core::i18n::t("路径无效，不能创建"));
    };
    match make {
        MissingMake::Note(content) => {
            let dest_path = match treeops::validated_child_path(&root, parent, name) {
                Ok(p) => p,
                Err(msg) => return refused(&msg),
            };
            match treeops::create_file_atomic_no_replace_with_id(&dest_path, content.as_bytes()) {
                Ok(_) => MissingCreated::Done { created: dest_path.clone(), path: dest_path },
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => MissingCreated::Exists(name.to_string()),
                Err(_) => MissingCreated::Failed,
            }
        }
        MissingMake::Folder(initial) => {
            let existed = target.is_dir();
            match treeops::create_folder(
                &root,
                parent,
                name,
                initial.as_ref().map(|(n, c)| (n.as_str(), c.as_bytes())),
            ) {
                Ok(dest_path) => {
                    let created = match &initial {
                        Some((index_name, _)) if existed => dest_path.join(index_name),
                        _ => dest_path.clone(),
                    };
                    MissingCreated::Done { path: dest_path, created }
                }
                Err(treeops::FolderCreateError::InvalidPath(msg)) => refused(&msg),
                Err(treeops::FolderCreateError::AlreadyExists(label)) => MissingCreated::Exists(label),
                Err(treeops::FolderCreateError::Io(_)) => MissingCreated::Failed,
            }
        }
    }
}

pub(super) fn create_missing_entry(this_ed: &mut Editor,
    mut target: ClickedRowTarget,
    title: &str,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(root) = this_ed.library_root.clone() else {
        this_ed.show_toast(marklore_core::i18n::t("仅支持在笔记库内创建页面"), cx);
        return;
    };
    if actions::resolve_row_action_target(this_ed, &mut target, Some(window), cx)
        .is_none()
    {
        return;
    }
    let entry_index = target.entry_index;
    let entry_line = target.line;
    let href = target.href.as_str();
    let Some(folder_path) = this_ed
        .index_view
        .as_ref()
        .and_then(|ix| ix.folder.as_ref())
        .filter(|f| f.status == LoadStatus::Ready)
        .map(|f| f.folder_path.clone())
    else {
        return;
    };
    let Some(entry_href) = this_ed
        .index_view
        .as_ref()
        .and_then(|ix| ix.scan.entries.get(entry_index))
        .filter(|e| e.line == entry_line && e.href == href)
        .map(|e| e.href.clone())
    else {
        return;
    };
    let Some(target) = parse_missing_create_target(&entry_href) else {
        this_ed.show_toast(marklore_core::i18n::t("路径无效，不能创建"), cx);
        return;
    };
    // The write gets the full target as asked and finds it where confirmed
    // moves left it by its turn.
    let (entry_name, is_folder, make) = match target {
        MissingCreateTarget::Note { name } => {
            let content = treeops::set_note_name("", Some(title), Some(title), true)
                .unwrap_or_else(|| format!("# {title}\n"));
            (name, false, MissingMake::Note(content))
        }
        MissingCreateTarget::Folder { name } => (name, true, MissingMake::Folder(None)),
        MissingCreateTarget::FolderWithIndex { folder_name, index_name } => {
            let content = treeops::set_note_name("", Some(title), Some(title), true)
                .unwrap_or_else(|| format!("# {title}\n"));
            (folder_name, true, MissingMake::Folder(Some((index_name, content))))
        }
    };
    let target_path = folder_path.join(&entry_name);
    let title = title.to_string();
    super::create::queue_index_write(
        this_ed,
        move |moved| {
            let made = missing_entry_write(&root, &target_path, &entry_name, make, moved);
            let folder_path = moved.path(&folder_path);
            // The entry's name where it is now (a rename keeps it listed).
            let entry_name = moved
                .path(&target_path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(entry_name);
            let changed = match &made {
                MissingCreated::Done { created, .. } => Some(created.clone()),
                _ => None,
            };
            let apply = Box::new(move |ed: &mut Editor, cx: &mut Context<Editor>| {
                finish_missing_entry(ed, made, &folder_path, entry_name, is_folder, &title, &entry_href, entry_line, cx);
            }) as crate::treedialogs::EditorApply;
            crate::treedialogs::IndexWritten { apply, unlinked: None, changed }
        },
        cx,
    );
}

#[allow(clippy::too_many_arguments)]
fn finish_missing_entry(
    this_ed: &mut Editor,
    made: MissingCreated,
    folder_path: &Path,
    entry_name: String,
    is_folder: bool,
    title: &str,
    entry_href: &str,
    entry_line: usize,
    cx: &mut Context<Editor>,
) {
    let (dest_path, created) = match made {
        MissingCreated::Done { path, created } => (path, created),
        MissingCreated::Exists(label) => {
            if let Some(ix) = &mut this_ed.index_view {
                if let Some(info) = &mut ix.folder {
                    info.status = LoadStatus::Idle;
                    ix.mark_dirty();
                }
            }
            this_ed.show_toast(marklore_core::i18n::tf!("“{}”已存在，未覆盖", label), cx);
            cx.notify();
            return;
        }
        MissingCreated::Invalid(msg) => {
            this_ed.show_toast(msg, cx);
            return;
        }
        MissingCreated::Failed => {
            this_ed.show_toast(marklore_core::i18n::t("创建文件失败"), cx);
            return;
        }
    };
    if let Some(ix) = &mut this_ed.index_view {
        if let Some(info) = &mut ix.folder
            && info.folder_path == folder_path
        {
            if info.child(Some(&entry_name)).is_none() {
                info.add_child(FolderChild {
                    name: entry_name,
                    path: dest_path.clone(),
                    directory: is_folder,
                    title: (!is_folder).then(|| title.to_string()),
                    heading: (!is_folder).then(|| title.to_string()),
                    excerpt: None,
                    page_count: None,
                });
            }
            let s_key = status_check_key(&info.folder_path, &index_list::link_target(entry_href));
            info.statuses.insert(s_key.clone(), true);
            info.checking.insert(s_key);
            info.version += 1;
            ix.focus_line_after = Some(entry_line);
            ix.mark_dirty();
        }
    }
    // Only what is new: an index added to an existing folder leaves the
    // notes already in it alone.
    if let Some(cb) = this_ed.on_library_created.clone() {
        cb(created, cx);
    }
    cx.notify();
}


pub(super) fn open_relocate_menu(this_ed: &mut Editor,
    mut target: ClickedRowTarget,
    bounds: Option<Bounds<Pixels>>,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if actions::resolve_row_action_target(this_ed, &mut target, Some(window), cx)
        .is_none()
    {
        return;
    }
    let entry_line = target.line;
    let doc_rev = this_ed.doc_rev();
    let orig_href = target.href.clone();
    let (folder_path, folder_children, listed, req_id) = {
        let Some(ix) = &mut this_ed.index_view else { return };
        let Some(info) = &ix.folder else { return };
        if info.status != LoadStatus::Ready {
            return;
        }
        if !ix
            .scan
            .entries
            .iter()
            .any(|e| e.line == entry_line && e.href == orig_href)
        {
            return;
        }
        let folder_path = info.folder_path.clone();
        let children = info.children.clone();
        let listed: HashSet<String> = ix
            .scan
            .entries
            .iter()
            .filter_map(|e| e.name.as_ref().map(|n| n.to_lowercase()))
            .collect();
        ix.relocate_seq = ix.relocate_seq.wrapping_add(1);
        let req_id = ix.relocate_seq;
        ix.relocate_task = None;
        (folder_path, children, listed, req_id)
    };

    let Some(own_root) = this_ed.library_root.clone() else {
        let choices = build_relocate_choices(Vec::new(), &folder_children, &listed);
        if choices.is_empty() {
            this_ed.show_toast(marklore_core::i18n::t("这个文件夹里没有可指向的笔记"), cx);
            return;
        }
        if let Some(ix) = &mut this_ed.index_view {
            ix.relocate = Some(RelocateMenu {
                entry_line,
                doc_rev,
                orig_href,
                choices,
                selected: 0,
                bounds,
                loading: false,
                request_id: req_id,
            });
        }
        cx.notify();
        return;
    };
    let mut roots = this_ed
        .library_index
        .as_ref()
        .map(|lib| lib.read(cx).roots.clone())
        .unwrap_or_default();
    if !roots.iter().any(|r| r == &own_root) {
        roots.push(own_root);
    }

    if let Some(ix) = &mut this_ed.index_view {
        ix.relocate = Some(RelocateMenu {
            entry_line,
            doc_rev,
            orig_href: orig_href.clone(),
            choices: Vec::new(),
            selected: 0,
            bounds,
            loading: true,
            request_id: req_id,
        });
    }
    let self_file = this_ed.file.clone();
    let note_text = this_ed.note_text();
    let missing_target = resolve_relative_local_path(&folder_path, &orig_href)
        .unwrap_or_else(|| folder_path.join("missing.md"));
    let orig_href_bg = orig_href.clone();
    let task = cx.spawn(async move |this, cx| {
        let choices = cx
            .background_executor()
            .spawn(async move {
                let mut seen = HashSet::new();
                let cands = roots
                    .iter()
                    .flat_map(|root| {
                        treeops::index_repair_candidates(
                            root,
                            &self_file,
                            &note_text,
                            &missing_target,
                        )
                    })
                    .filter(|c| seen.insert(marklore_core::backlinks::path_key(&c.path)))
                    .take(30)
                    .collect::<Vec<_>>();
                build_relocate_choices(cands, &folder_children, &listed)
            })
            .await;
        let _ = this.update(cx, |ed, cx| {
            let cur_rev = ed.doc_rev();
            let Some(ix) = &mut ed.index_view else { return };
            ix.relocate_task = None;
            if !should_publish_relocate(
                ix.relocate.as_ref(),
                req_id,
                entry_line,
                doc_rev,
                cur_rev,
                &orig_href_bg,
                &ix.scan,
            ) {
                if ix.relocate.as_ref().is_some_and(|m| m.request_id == req_id) {
                    ix.close_relocate();
                    cx.notify();
                }
                return;
            }
            if choices.is_empty() {
                ix.close_relocate();
                ed.show_toast(marklore_core::i18n::t("这个文件夹里没有可指向的笔记"), cx);
                cx.notify();
                return;
            }
            if let Some(menu) = &mut ix.relocate {
                menu.choices = choices;
                menu.loading = false;
                menu.selected = 0;
            }
            cx.notify();
        });
    });
    if let Some(ix) = &mut this_ed.index_view {
        ix.relocate_task = Some(task);
    }
    cx.notify();
}

pub(super) fn apply_relocate_choice(this_ed: &mut Editor, choice_ix: usize, cx: &mut Context<Editor>) -> bool {
    let Some(menu) = this_ed.index_view.as_mut().and_then(|ix| {
        ix.relocate_task = None;
        ix.relocate.take()
    }) else {
        return false;
    };
    if this_ed.doc_rev() != menu.doc_rev {
        cx.notify();
        return false;
    }
    let Some(choice) = menu.choices.get(choice_ix) else {
        cx.notify();
        return false;
    };
    let text = this_ed.note_text();
    let scan = index_list::scan_index(&text);
    let Some(idx) = scan
        .entries
        .iter()
        .position(|e| e.line == menu.entry_line && e.href == menu.orig_href)
    else {
        cx.notify();
        return false;
    };
    let Some(edit) = index_list::relink_entry(&text, idx, &choice.href) else {
        cx.notify();
        return false;
    };
    actions::apply_index_edit(this_ed, edit.text, edit.line, None, cx)
}

pub(super) fn resolve_row_action_target(this_ed: &mut Editor,
    target: &mut ClickedRowTarget,
    window: Option<&mut Window>,
    cx: &mut Context<Editor>,
) -> Option<EntryRowData> {
    this_ed.commit_pending_source(cx);
    let pre_text = (this_ed.doc_rev() == target.doc_rev).then(|| this_ed.doc.save());
    let committed_now = match window {
        Some(w) => actions::commit_active_inline_edits(this_ed, w, cx),
        None => false,
    };
    if this_ed.doc_rev() != target.doc_rev
        || this_ed
            .index_view
            .as_ref()
            .is_some_and(|ix| ix.doc_rev != this_ed.doc_rev())
    {
        load::sync_index_view(this_ed, cx);
    }
    let cur_rev = this_ed.doc_rev();
    let resolved = this_ed.index_view.as_ref().and_then(|ix| {
        resolve_clicked_row_after_edit(
            ix,
            target,
            cur_rev,
            pre_text.as_deref(),
            committed_now,
        )
    });
    if resolved.is_none() {
        cx.notify();
    }
    resolved
}

pub(super) fn can_remove_entry_in_mode(
    mode: crate::modes::Mode,
    is_diff: bool,
    is_generated: bool,
) -> bool {
    !is_diff && !is_generated && mode != crate::modes::Mode::Source
}

pub(super) fn remove_clicked_entry(this_ed: &mut Editor,
    mut target: ClickedRowTarget,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> bool {
    if !can_remove_entry_in_mode(this_ed.modes.mode, this_ed.is_diff(), this_ed.is_generated_index()) {
        return false;
    }
    if actions::resolve_row_action_target(this_ed, &mut target, Some(window), cx)
        .is_none()
    {
        return false;
    }
    let text = this_ed.note_text();
    let scan = index_list::scan_index(&text);
    let Some(idx) = scan
        .entries
        .get(target.entry_index)
        .filter(|e| e.line == target.line && e.href == target.href)
        .map(|_| target.entry_index)
    else {
        cx.notify();
        return false;
    };
    let Some(edit) = index_list::remove_entry(&text, idx) else {
        return false;
    };
    let fallback = edit.line.or(Some(target.line));
    actions::apply_index_edit(this_ed, edit.text, fallback, None, cx)
}

pub(super) fn toggle_unlisted_tray(this_ed: &mut Editor, cx: &mut Context<Editor>) {
    let want_collapse = this_ed.index_view.as_ref().is_some_and(|ix| ix.tray_open);
    let mut reload_dir = None;
    toggle_slot_fold(
        this_ed,
        crate::motion::FoldKey::IndexUnlisted,
        UNLISTED_PENDING_KEY,
        want_collapse,
        cx,
        |ed| {
            if let Some(ix) = &mut ed.index_view {
                ix.tray_open = !ix.tray_open;
                if ix.tray_open && ix.folder_task.is_none() {
                    reload_dir = ix
                        .folder
                        .as_ref()
                        .filter(|f| !f.unlisted_meta_loaded && !f.stale)
                        .map(|f| f.folder_path.clone());
                }
            }
        },
    );
    if let Some(dir) = reload_dir {
        load::start_folder_load(this_ed, dir, cx);
    }
    cx.notify();
}

pub(super) fn focused_entry_row(this_ed: &Editor) -> Option<&EntryRowData> {
    let ix = this_ed.index_view.as_ref()?;
    match ix.slots.get(slots::live_hierarchy(ix).index_of_id(ix.focused_ix_id.as_deref()?)?)? {
        IndexSlot::Entry(r) => Some(r.as_ref()),
        _ => None,
    }
}

impl IndexViewState {
    pub(crate) fn has_inline_edit(&self) -> bool {
        self.title_edit.is_some() || self.new_page.is_some()
    }
}

pub(super) fn index_has_inline_edit(this_ed: &Editor) -> bool {
    this_ed.index_view.as_ref().is_some_and(IndexViewState::has_inline_edit)
}

pub(super) fn cancel_index_inline_edits(this_ed: &mut Editor,
    refocus: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> bool {
    let mut changed = false;
    if let Some(ix) = &mut this_ed.index_view {
        if ix.title_edit.take().is_some() {
            changed = true;
        }
        if ix.new_page.take().is_some() {
            changed = true;
        }
        if changed {
            ix.mark_dirty();
        }
    }
    if changed {
        if refocus {
            window.focus(&this_ed.focus, cx);
        }
        cx.notify();
    }
    changed
}

pub(super) fn commit_active_inline_edits(this_ed: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) -> bool {
    let before_rev = this_ed.doc_rev();
    if this_ed.index_view.as_ref().is_some_and(|ix| ix.title_edit.is_some()) {
        actions::commit_index_title_edit(this_ed, false, window, cx);
    }
    if this_ed.index_view.as_ref().is_some_and(|ix| ix.new_page.is_some()) {
        actions::cancel_index_new_page(this_ed, false, window, cx);
    }
    this_ed.doc_rev() != before_rev
}

pub(super) fn index_edit_focused(this_ed: &mut Editor, op: IndexOp, cx: &mut Context<Editor>) {
    if actions::index_has_inline_edit(this_ed) {
        cx.propagate();
        return;
    }
    if this_ed.modes.mode != crate::modes::Mode::Edit
        || this_ed.is_diff()
        || this_ed.is_generated_index()
    {
        return;
    }
    if this_ed.commit_pending_source(cx) {
        load::sync_index_view(this_ed, cx);
        cx.notify();
        return;
    }
    let Some(row) = actions::focused_entry_row(this_ed).cloned() else {
        return;
    };
    if !row.own_folder {
        return;
    }
    let Some(ei) = row.entry_index else {
        return;
    };
    let text = this_ed.note_text();
    let edit = match op {
        IndexOp::Indent => index_list::indent_entry(&text, ei),
        IndexOp::Outdent => index_list::outdent_entry(&text, ei),
        IndexOp::Shift(step) => index_list::shift_entry(&text, ei, step),
        IndexOp::Remove => index_list::remove_entry(&text, ei),
    };
    if let Some(edit) = edit {
        let focus_line = edit.line.or(row.line);
        actions::apply_index_edit(this_ed, edit.text, focus_line, None, cx);
    }
}

pub(super) fn start_focused_title_edit(this_ed: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    if this_ed.modes.mode != crate::modes::Mode::Edit
        || this_ed.is_diff()
        || this_ed.is_generated_index()
        || actions::index_has_inline_edit(this_ed)
    {
        return;
    }
    let Some(row) = actions::focused_entry_row(this_ed).cloned() else {
        return;
    };
    if !row.own_folder {
        return;
    }
    let (Some(ei), Some(ln)) = (row.entry_index, row.line) else {
        return;
    };
    let kind = render::entry_row_kind(&row);
    let target = ClickedRowTarget {
        ix_id: row.ix_id,
        entry_index: ei,
        line: ln,
        line_start: row.line_start,
        href: row.href,
        doc_rev: this_ed.doc_rev(),
    };
    actions::start_index_title_edit(this_ed, target, kind, window, cx);
}

/// Gives a name being typed the size step and weight its row draws names in.
pub(super) fn size_name_input(input: &Entity<FindInput>, kind: RowKind, ui: crate::shell_style::UiScale, cx: &mut Context<Editor>) {
    let look = crate::indexrow::row_look(kind, false, ui, theme::palette());
    let bold = look.weight >= FontWeight::SEMIBOLD;
    let step = if kind == RowKind::UnlistedGroup {
        crate::shell_style::typography::ScaleStep::Xs
    } else {
        crate::shell_style::typography::ScaleStep::Sm
    };
    input.update(cx, |inp, cx| inp.set_text_style(Some(crate::find::InputTextSize::Step(step)), bold, cx));
}

pub(super) fn size_name_inputs(ix: &IndexViewState, ui: crate::shell_style::UiScale, cx: &mut Context<Editor>) {
    if let Some(te) = &ix.title_edit {
        actions::size_name_input(&te.input, te.kind, ui, cx);
    }
    if let Some(np) = &ix.new_page {
        actions::size_name_input(&np.input, np.kind.row_kind(), ui, cx);
    }
}

/// `kind`: the row the title is in.
pub(super) fn start_index_title_edit(this_ed: &mut Editor,
    mut target: ClickedRowTarget,
    kind: RowKind,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if this_ed.modes.mode != crate::modes::Mode::Edit
        || this_ed.is_diff()
        || this_ed.is_generated_index()
    {
        return;
    }
    let Some(verified) = actions::resolve_row_action_target(this_ed, &mut target, Some(window), cx) else {
        return;
    };
    let orig_title = verified.title;
    let ix_id = target.ix_id;
    let entry_index = target.entry_index;
    let line = target.line;
    let start_text = {
        let ix = this_ed.index_view.as_ref();
        let entry_name = ix
            .and_then(|ix| ix.scan.entries.get(entry_index))
            .and_then(|e| e.name.as_deref());
        ix.and_then(|ix| ix.folder.as_ref())
            .and_then(|f| f.child(entry_name))
            .and_then(|c| c.heading.clone())
            .unwrap_or_else(|| orig_title.clone())
    };
    let weak = cx.weak_entity();
    let mut style = this_ed.style.clone();
    style.font = ui_font(cx);
    let input = cx.new(|cx| {
        FindInput::new_single_line(
            "ix-title-edit",
            "TreeInput",
            "",
            false,
            style,
            weak.clone(),
            Rc::new(move |ev, window, cx| {
                if let Some(ed) = weak.upgrade() {
                    match ev {
                        FindInputEvent::Changed => {
                            ed.update(cx, |e, cx| {
                                if let Some(ix) = &mut e.index_view
                                    && let Some(te) = &mut ix.title_edit
                                {
                                    te.draft = te.input.read(cx).text.clone();
                                }
                            });
                        }
                        FindInputEvent::Submit | FindInputEvent::ShiftSubmit => {
                            ed.update(cx, |e, cx| actions::commit_index_title_edit(e, true, window, cx));
                        }
                        FindInputEvent::Cancel => {
                            ed.update(cx, |e, cx| actions::cancel_index_title_edit(e, true, window, cx));
                        }
                        _ => {}
                    }
                }
            }),
            cx,
        )
    });
    actions::size_name_input(&input, kind, this_ed.index_layout().ui, cx);
    input.update(cx, |inp, cx| {
        inp.set_text(&start_text, cx);
        inp.select_all_text(cx);
    });
    let fh = input.read(cx).focus_handle(cx);
    window.focus(&fh, cx);
    let left_subs = crate::find::input_drag::on_leave(&fh, window, cx, |e, w, cx| {
        actions::commit_index_title_edit(e, false, w, cx);
    });
    if let Some(ix) = &mut this_ed.index_view {
        ix.focused_ix_id = Some(ix_id.clone());
        ix.title_edit = Some(TitleEditState {
            ix_id,
            entry_index,
            line,
            orig_title: start_text.clone(),
            draft: start_text,
            kind,
            input,
            _left_subs: left_subs,
        });
        ix.mark_dirty();
    }
    cx.notify();
}

pub(super) fn commit_index_title_edit(this_ed: &mut Editor,
    refocus: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(te) = this_ed.index_view.as_mut().and_then(|ix| ix.title_edit.take()) else {
        return;
    };
    let next = te.input.read(cx).text.trim().to_string();
    if let Some(ix) = &mut this_ed.index_view {
        ix.mark_dirty();
    }
    if refocus {
        window.focus(&this_ed.focus, cx);
    }
    if !next.is_empty() && next != te.orig_title {
        let action = {
            let ix = this_ed.index_view.as_ref();
            let entry = ix.and_then(|ix| {
                ix.scan
                    .entries
                    .get(te.entry_index)
                    .filter(|e| e.line == te.line)
                    .or_else(|| ix.scan.entries.iter().find(|e| e.line == te.line))
            });
            let entry_name = entry.and_then(|e| e.name.as_deref());
            let entry_title = entry.map_or(te.orig_title.as_str(), |e| e.title.as_str());
            let folder = ix.and_then(|ix| ix.folder.as_ref());
            let child = folder.and_then(|f| f.child(entry_name));
            classify_index_title_edit(
                entry_name,
                folder.map(|f| f.status),
                folder.map(|f| f.folder_path.as_path()),
                child,
                entry_title,
                this_ed.library_root.is_some(),
                this_ed.ai_marks.shell.is_some(),
            )
        };
        match action {
            RenameAction::WaitFolderLoading => {
                this_ed.show_toast(marklore_core::i18n::t("目录正在更新，请稍后再试。"), cx);
            }
            RenameAction::RenameNote {
                folder,
                old_name,
                shown,
            } => {
                if let Some(shell) = this_ed.ai_marks.shell.clone() {
                    let focus_line = te.line;
                    let ed_id = cx.entity_id();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |s, cx| {
                            s.rename_from_index(
                                ed_id,
                                &folder,
                                &old_name,
                                &next,
                                &shown,
                                focus_line,
                                window,
                                cx,
                            );
                        });
                    });
                }
            }
            RenameAction::EditLabel => {
                let text = this_ed.note_text();
                if let Some(edit) = index_list::retitle_entry(&text, te.entry_index, &next) {
                    let focus_line = edit.line.or(Some(te.line));
                    actions::apply_index_edit(this_ed, edit.text, focus_line, None, cx);
                    return;
                }
            }
        }
    }
    cx.notify();
}

pub(super) fn pending_index_title_note_text(this_ed: &Editor) -> Option<String> {
    let ix = this_ed.index_view.as_ref()?;
    let te = ix.title_edit.as_ref()?;
    let next = te.draft.trim();
    if next.is_empty() || next == te.orig_title {
        return None;
    }
    let entry = ix
        .scan
        .entries
        .get(te.entry_index)
        .filter(|e| e.line == te.line)
        .or_else(|| ix.scan.entries.iter().find(|e| e.line == te.line));
    let entry_name = entry.and_then(|e| e.name.as_deref());
    let entry_title = entry.map_or(te.orig_title.as_str(), |e| e.title.as_str());
    let folder = ix.folder.as_ref();
    let child = folder.and_then(|f| f.child(entry_name));
    let action = classify_index_title_edit(
        entry_name,
        folder.map(|f| f.status),
        folder.map(|f| f.folder_path.as_path()),
        child,
        entry_title,
        this_ed.library_root.is_some(),
        this_ed.ai_marks.shell.is_some(),
    );
    if matches!(action, RenameAction::EditLabel) {
        return index_list::retitle_entry(&this_ed.doc.save(), te.entry_index, next)
            .map(|edit| edit.text);
    }
    None
}

pub(super) fn commit_index_title_edit_quiet(this_ed: &mut Editor, cx: &mut Context<Editor>) {
    let Some(ix) = this_ed.index_view.as_ref() else {
        return;
    };
    let Some(te) = ix.title_edit.as_ref() else {
        return;
    };
    let next = te.input.read(cx).text.trim().to_string();
    let entry_index = te.entry_index;
    let line = te.line;
    let orig_title = te.orig_title.clone();
    let action = {
        let entry = ix
            .scan
            .entries
            .get(entry_index)
            .filter(|e| e.line == line)
            .or_else(|| ix.scan.entries.iter().find(|e| e.line == line));
        let entry_name = entry.and_then(|e| e.name.as_deref());
        let entry_title = entry.map_or(orig_title.as_str(), |e| e.title.as_str());
        let folder = ix.folder.as_ref();
        let child = folder.and_then(|f| f.child(entry_name));
        classify_index_title_edit(
            entry_name,
            folder.map(|f| f.status),
            folder.map(|f| f.folder_path.as_path()),
            child,
            entry_title,
            this_ed.library_root.is_some(),
            this_ed.ai_marks.shell.is_some(),
        )
    };
    if !matches!(action, RenameAction::EditLabel) {
        return;
    }
    if let Some(ix_mut) = &mut this_ed.index_view {
        ix_mut.title_edit = None;
        ix_mut.mark_dirty();
    }
    if !next.is_empty() && next != orig_title {
        let text = this_ed.doc.save();
        if let Some(edit) = index_list::retitle_entry(&text, entry_index, &next) {
            let focus_line = edit.line.or(Some(line));
            actions::apply_index_edit(this_ed, edit.text, focus_line, None, cx);
            return;
        }
    }
    cx.notify();
}

pub(super) fn cancel_index_title_edit(this_ed: &mut Editor,
    refocus: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if this_ed
        .index_view
        .as_mut()
        .and_then(|ix| ix.title_edit.take())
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

pub(super) fn add_unlisted_to_index(this_ed: &mut Editor,
    child_name: &str,
    is_dir: bool,
    display: &str,
    cx: &mut Context<Editor>,
) {
    if this_ed.modes.mode != crate::modes::Mode::Edit
        || this_ed.is_diff()
        || this_ed.is_generated_index()
    {
        return;
    }
    let href = index_list::href_for(child_name, is_dir);
    let text = this_ed.note_text();
    if let Some(edit) =
        index_list::insert_entry(&text, display, &href, None, IndexPlace::After)
    {
        actions::apply_index_edit(this_ed, edit.text, edit.line, None, cx);
    }
}

pub(super) fn index_drag_move(this_ed: &mut Editor, pos: Point<Pixels>, cx: &mut Context<Editor>) {
    let viewport = this_ed.list.viewport_bounds();
    let Some(ix) = &mut this_ed.index_view else {
        return;
    };
    let Some(drag) = &mut ix.drag else {
        return;
    };
    let dx = f32::from(pos.x - drag.start_pos.x);
    let dy = f32::from(pos.y - drag.start_pos.y);
    let was_active = drag.active;
    let prev_drop = drag.drop.clone();
    if !drag.active {
        if (dx * dx + dy * dy).sqrt() < DRAG_THRESHOLD_PX {
            return;
        }
        drag.active = true;
    }
    let next_drop = hit_test_index_drop(
        pos,
        viewport,
        &ix.row_bounds,
        &drag.source,
        &ix.scan,
        ix.doc_rev,
    );
    drag.drop = next_drop;
    if !was_active || drag.drop != prev_drop {
        cx.notify();
    }
}

pub(super) fn index_drag_end(this_ed: &mut Editor, pos: Point<Pixels>, cx: &mut Context<Editor>) {
    if this_ed.is_generated_index() || this_ed.ctx_menu.is_some() {
        if let Some(ix) = &mut this_ed.index_view
            && ix.drag.take().is_some()
        {
            cx.notify();
        }
        return;
    }
    this_ed.commit_pending_source(cx);
    if this_ed
        .index_view
        .as_ref()
        .is_some_and(|ix| ix.doc_rev != this_ed.doc_rev())
    {
        load::sync_index_view(this_ed, cx);
    }
    let viewport = this_ed.list.viewport_bounds();
    let cur_rev = this_ed.doc_rev();
    let (source, drop) = {
        let Some(ix) = &mut this_ed.index_view else {
            return;
        };
        let Some(drag) = ix.drag.take() else {
            return;
        };
        if !drag.active {
            return;
        }
        let drag_rev = match &drag.source {
            IxDragSource::Entry { doc_rev, .. } | IxDragSource::Unlisted { doc_rev, .. } => {
                *doc_rev
            }
        };
        if cur_rev != drag_rev {
            cx.notify();
            return;
        }
        if let IxDragSource::Entry {
            entry_index,
            line,
            href,
            ..
        } = &drag.source
        {
            if ix
                .scan
                .entries
                .get(*entry_index)
                .is_none_or(|e| e.line != *line || &e.href != href)
            {
                cx.notify();
                return;
            }
        }
        let drop = hit_test_index_drop(
            pos,
            viewport,
            &ix.row_bounds,
            &drag.source,
            &ix.scan,
            cur_rev,
        );
        (drag.source, drop)
    };
    if let Some(drop) = drop {
        let text = this_ed.note_text();
        let edit = match source {
            IxDragSource::Entry { entry_index, .. } => {
                index_list::move_entry(&text, entry_index, drop.entry_index, drop.place)
            }
            IxDragSource::Unlisted { child, display, .. } => {
                let href = index_list::href_for(&child.name, child.directory);
                index_list::insert_entry(
                    &text,
                    &display,
                    &href,
                    Some(drop.entry_index),
                    drop.place,
                )
            }
        };
        if let Some(edit) = edit {
            if actions::apply_index_edit(this_ed, edit.text, edit.line, None, cx) {
                return;
            }
        }
    }
    cx.notify();
}

pub(super) fn note_ext_for(typed: &str) -> Option<&'static str> {
    let lower = typed.trim().to_lowercase();
    [".md", ".markdown", ".mdown", ".mkd", ".txt"]
        .into_iter()
        .find(|ext| lower.ends_with(ext))
}


pub(super) fn remap_byte_offset(offset: usize, change: &index_list::TextChange) -> Option<usize> {
    if offset < change.from {
        Some(offset)
    } else if offset >= change.to {
        Some(offset - change.to + change.from + change.insert.len())
    } else {
        None
    }
}

pub(super) fn remap_entry_with_change(
    change: &index_list::TextChange,
    after_scan: &IndexScan,
    orig_line_start: usize,
    orig_href: &str,
) -> Option<(usize, usize)> {
    let mapped_start = remap_byte_offset(orig_line_start, change)?;
    after_scan
        .entries
        .iter()
        .find(|e| {
            after_scan
                .lines
                .get(e.line)
                .is_some_and(|l| l.start == mapped_start)
                && e.href == orig_href
        })
        .map(|e| (e.index, e.line))
}

pub(super) fn remap_entry_after_edit(
    before_text: &str,
    after_scan: &IndexScan,
    orig_line_start: usize,
    orig_href: &str,
) -> Option<(usize, usize)> {
    let mapped_start = match index_list::difference(before_text, &after_scan.source) {
        Some(change) => remap_byte_offset(orig_line_start, &change)?,
        None => orig_line_start,
    };
    after_scan
        .entries
        .iter()
        .find(|e| {
            after_scan
                .lines
                .get(e.line)
                .is_some_and(|l| l.start == mapped_start)
                && e.href == orig_href
        })
        .map(|e| (e.index, e.line))
}

pub(super) fn resolve_clicked_row_after_edit(
    ix: &IndexViewState,
    target: &mut ClickedRowTarget,
    current_doc_rev: u64,
    pre_text: Option<&str>,
    committed_now: bool,
) -> Option<EntryRowData> {
    if current_doc_rev == target.doc_rev {
        let valid = ix
            .scan
            .entries
            .get(target.entry_index)
            .is_some_and(|e| e.line == target.line && e.href == target.href);
        if !valid {
            return None;
        }
        return ix.slots.iter().find_map(|s| match s {
            IndexSlot::Entry(r)
                if r.entry_index == Some(target.entry_index)
                    && r.line == Some(target.line)
                    && r.href == target.href =>
            {
                Some((**r).clone())
            }
            _ => None,
        });
    }
    let orig_start = target.line_start?;
    let remapped = if let Some((from_rev, to_rev, change)) = &ix.last_edit_delta
        && *from_rev == target.doc_rev
        && *to_rev == current_doc_rev
    {
        remap_entry_with_change(change, &ix.scan, orig_start, &target.href)
    } else if committed_now {
        let before = pre_text?;
        remap_entry_after_edit(before, &ix.scan, orig_start, &target.href)
    } else {
        None
    }?;
    let (new_ei, new_line) = remapped;
    let row = ix.slots.iter().find_map(|s| match s {
        IndexSlot::Entry(r)
            if r.entry_index == Some(new_ei)
                && r.line == Some(new_line)
                && r.href == target.href =>
        {
            Some((**r).clone())
        }
        _ => None,
    })?;
    target.ix_id = row.ix_id.clone();
    target.entry_index = new_ei;
    target.line = new_line;
    target.line_start = row.line_start;
    target.doc_rev = current_doc_rev;
    Some(row)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RenameAction {
    WaitFolderLoading,
    RenameNote {
        folder: PathBuf,
        old_name: String,
        shown: String,
    },
    EditLabel,
}

pub(super) fn classify_index_title_edit(
    entry_name: Option<&str>,
    folder_status: Option<LoadStatus>,
    folder_path: Option<&Path>,
    child: Option<&FolderChild>,
    entry_title: &str,
    has_library_root: bool,
    has_shell: bool,
) -> RenameAction {
    if entry_name.is_some() && folder_status == Some(LoadStatus::Loading) {
        return RenameAction::WaitFolderLoading;
    }
    if has_library_root && has_shell {
        if let (Some(folder), Some(c)) = (folder_path, child) {
            let shown = c
                .title
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| entry_title.to_string());
            return RenameAction::RenameNote {
                folder: folder.to_path_buf(),
                old_name: c.name.clone(),
                shown,
            };
        }
    }
    RenameAction::EditLabel
}

pub(super) fn extract_href_anchor(href: &str) -> Option<String> {
    let target = index_list::link_target(href);
    crate::links::split_link(&target).1
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MissingCreateTarget {
    Note {
        name: String,
    },
    Folder {
        name: String,
    },
    FolderWithIndex {
        folder_name: String,
        index_name: String,
    },
}

pub(super) fn parse_missing_create_target(href: &str) -> Option<MissingCreateTarget> {
    let trimmed = href.trim();
    let raw = if let Some(rest) = trimmed.strip_prefix('<') {
        let end = rest.find('>')?;
        rest[..end].trim()
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    };
    let target = raw.split(['#', '?']).next().unwrap_or("");
    if target.is_empty()
        || !index_list::is_local_href(target)
        || target.starts_with(['/', '\\'])
    {
        return None;
    }
    let decoded = treeops::percent_decode(target)?;
    if decoded.is_empty()
        || !index_list::is_local_href(&decoded)
        || decoded.starts_with(['/', '\\'])
        || decoded.contains('\\')
    {
        return None;
    }
    let rel = decoded.strip_prefix("./").unwrap_or(&decoded);
    if rel.is_empty() || rel.starts_with('/') {
        return None;
    }
    if let Some(folder) = rel.strip_suffix('/') {
        if folder.contains('/') || treeops::validate_single_child_name(folder).is_err() {
            return None;
        }
        return Some(MissingCreateTarget::Folder {
            name: folder.to_string(),
        });
    }
    let mut parts = rel.split('/');
    let first = parts.next()?;
    match (parts.next(), parts.next()) {
        (None, None) => {
            treeops::validate_single_child_name(first).ok()?;
            if index_list::is_note_name(first) {
                Some(MissingCreateTarget::Note {
                    name: first.to_string(),
                })
            } else if !index_list::has_short_extension(first) {
                Some(MissingCreateTarget::Folder {
                    name: first.to_string(),
                })
            } else {
                None
            }
        }
        (Some(second), None) => {
            if !treeops::is_index_name(second) {
                return None;
            }
            treeops::validate_single_child_name(first).ok()?;
            treeops::validate_single_child_name(second).ok()?;
            Some(MissingCreateTarget::FolderWithIndex {
                folder_name: first.to_string(),
                index_name: second.to_string(),
            })
        }
        _ => None,
    }
}


pub(super) fn explicit_folder_index_name(href: &str) -> Option<String> {
    let raw_target = index_list::link_target(href);
    if !index_list::is_local_href(&raw_target) {
        return None;
    }
    let raw_path = raw_target.split(['#', '?']).next().unwrap_or("");
    let decoded = treeops::percent_decode(raw_path).unwrap_or_else(|| raw_path.to_string());
    decoded
        .rsplit(['/', '\\'])
        .find(|p| !p.is_empty())
        .filter(|seg| {
            treeops::is_index_name(seg) && treeops::validate_single_child_name(seg).is_ok()
        })
        .map(str::to_string)
}

pub(super) fn resolve_explicit_index_file(
    path: Option<&Path>,
    owner_folder: Option<&Path>,
    self_file: &Path,
    href: &str,
) -> Option<(String, Option<PathBuf>)> {
    let idx_name = explicit_folder_index_name(href)?;
    let base_dir = owner_folder.or_else(|| self_file.parent());
    let target = path
        .map(|fp| {
            if fp.is_file() {
                fp.to_path_buf()
            } else {
                fp.join(&idx_name)
            }
        })
        .or_else(|| base_dir.and_then(|b| resolve_relative_local_path(b, href)));
    Some((idx_name, target))
}

pub(super) fn resolve_folder_index_target(
    folder_path: &Path,
    href: &str,
    is_file: impl Fn(&Path) -> bool,
) -> (Option<PathBuf>, Option<String>) {
    let anchor = extract_href_anchor(href);
    if is_file(folder_path) {
        return (Some(folder_path.to_path_buf()), anchor);
    }
    if let Some(idx_name) = explicit_folder_index_name(href) {
        let explicit = folder_path.join(&idx_name);
        return (is_file(&explicit).then_some(explicit), anchor);
    }
    let found = treeops::INDEX_NAMES
        .iter()
        .map(|name| folder_path.join(name))
        .find(|p| is_file(p));
    (found, anchor)
}

pub(super) fn hit_test_index_drop(
    pos: Point<Pixels>,
    viewport: Bounds<Pixels>,
    row_bounds: &HitMap<HashMap<String, PaintedRowBound>>,
    source: &IxDragSource,
    scan: &IndexScan,
    cur_doc_rev: u64,
) -> Option<IxDropTarget> {
    if viewport.size.width <= px(0.0)
        || viewport.size.height <= px(0.0)
        || pos.x < viewport.left()
        || pos.x > viewport.right()
        || pos.y < viewport.top()
        || pos.y > viewport.bottom()
    {
        return None;
    }
    let src_rev = match source {
        IxDragSource::Entry { doc_rev, .. } | IxDragSource::Unlisted { doc_rev, .. } => *doc_rev,
    };
    if src_rev != cur_doc_rev {
        return None;
    }
    let rows = row_bounds.get(cur_doc_rev)?;
    for (target_ix_id, rb) in rows.iter() {
        let b = rb.bounds;
        if pos.x < b.left() || pos.x > b.right() || pos.y < b.top() || pos.y > b.bottom() {
            continue;
        }
        let Some(cur_entry) = scan.entries.get(rb.entry_index) else {
            continue;
        };
        if cur_entry.line != rb.line || cur_entry.href != rb.href {
            continue;
        }
        let h = f32::from(b.size.height).max(1.0);
        let ratio = (f32::from(pos.y - b.top()) / h).clamp(0.0, 1.0);
        let place = if ratio < DROP_BEFORE_RATIO {
            IndexPlace::Before
        } else if ratio > DROP_AFTER_RATIO {
            IndexPlace::After
        } else {
            IndexPlace::Into
        };
        if let IxDragSource::Entry {
            entry_index: src_ei,
            ..
        } = source
        {
            let mut cur = Some(rb.entry_index);
            let mut bad = false;
            while let Some(k) = cur {
                if k == *src_ei {
                    bad = true;
                    break;
                }
                cur = scan.entries.get(k).and_then(|e| e.parent);
            }
            if bad {
                return None;
            }
        }
        return Some(IxDropTarget {
            ix_id: target_ix_id.clone(),
            entry_index: rb.entry_index,
            place,
        });
    }
    None
}


pub(super) fn build_relocate_choices(
    cands: Vec<treeops::IndexRepairCandidate>,
    children: &[FolderChild],
    listed: &HashSet<String>,
) -> Vec<RelocateChoice> {
    let mut choices: Vec<RelocateChoice> = Vec::new();
    let mut seen_hrefs: HashSet<String> = HashSet::new();
    for c in cands {
        let encoded = c
            .rel
            .split('/')
            .map(|part| index_list::href_for(part, false))
            .collect::<Vec<_>>()
            .join("/");
        if seen_hrefs.insert(encoded.to_lowercase()) {
            let reason = match c.reason {
                treeops::IndexRepairReason::SameName => marklore_core::i18n::t("同名的文件"),
                treeops::IndexRepairReason::Unlisted => marklore_core::i18n::t("这个文件夹中未列入目录的笔记"),
            };
            choices.push(RelocateChoice {
                href: encoded,
                label: marklore_core::i18n::tf!("{rel}（{reason}）", rel => c.rel, reason => reason),
            });
        }
    }
    let mut folder_items: Vec<&FolderChild> = children
        .iter()
        .filter(|c| !treeops::is_index_name(&c.name))
        .collect();
    folder_items.sort_by_key(|c| listed.contains(&c.name.to_lowercase()) as u8);
    for c in folder_items {
        let h = index_list::href_for(&c.name, c.directory);
        if seen_hrefs.insert(h.to_lowercase()) {
            let lbl = if c.directory {
                format!("{}/", c.name)
            } else {
                c.name.clone()
            };
            choices.push(RelocateChoice { href: h, label: lbl });
        }
    }
    choices
}

pub(super) fn is_pending_rename_eligible(
    pending: &PendingIndexRename,
    doc_rev: u64,
    text: &str,
    last_move_token: Option<u64>,
) -> bool {
    last_move_token == Some(pending.move_id)
        && doc_rev == pending.doc_rev
        && text == pending.text
}

pub(super) fn should_publish_relocate(
    menu: Option<&RelocateMenu>,
    request_id: u64,
    entry_line: usize,
    expected_doc_rev: u64,
    current_doc_rev: u64,
    orig_href: &str,
    scan: &IndexScan,
) -> bool {
    current_doc_rev == expected_doc_rev
        && menu.is_some_and(|m| {
            m.request_id == request_id
                && m.entry_line == entry_line
                && m.doc_rev == expected_doc_rev
                && m.orig_href == orig_href
        })
        && scan
            .entries
            .iter()
            .any(|e| e.line == entry_line && e.href == orig_href)
}

fn index_slot_top_pad(ed: &Editor, slot_ix: usize) -> f32 {
    let top_inset = if slot_ix == 0 {
        f32::from(ed.note_top_inset)
    } else {
        0.0
    };
    let pad = match ed.index_view.as_ref().and_then(|ix| ix.slots.get(slot_ix)) {
        Some(IndexSlot::Prose { space_above, .. }) => *space_above,
        Some(IndexSlot::Entry(r)) if r.level == 1 && r.first_top_in_run => {
            crate::shell_style::space::S2
        }
        _ => 0.0,
    };
    top_inset + pad
}

pub(super) fn scroll_to_index_outline(
    this_ed: &mut Editor,
    path: &marklore_core::edit::TextPath,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let slot_ix = path.block;
    let (slots_len, split_off) = {
        let Some(ix) = &this_ed.index_view else {
            return;
        };
        if slot_ix >= ix.slots.len() {
            return;
        }
        let off = this_ed.is_split_shown().then(|| match &ix.slots[slot_ix] {
            IndexSlot::Prose { block_ix, .. } => {
                Some(this_ed.source_offset_for_block(*block_ix, ix.scan.source.len()))
            }
            IndexSlot::Entry(r) => r.line_start,
            _ => None,
        }).flatten();
        (ix.slots.len(), off)
    };
    if let Some(cb) = this_ed.on_heading_jump.clone() {
        let origin = this_ed.nav_anchor(None);
        let dest = crate::history::NavAnchor {
            block: slot_ix,
            in_source: false,
            offset_y: 0.0,
            caret_path: None,
            caret_at: 0,
            target_id: None,
        };
        window.defer(cx, move |w, cx| cb(origin, dest, w, cx));
    }
    if let (Some(src), Some(off)) = (this_ed.modes.source.clone(), split_off) {
        cx.defer(move |cx| {
            src.update(cx, |s, cx| s.go(off, false, cx));
        });
    }
    this_ed.reveal = 0;
    this_ed.zoom_pin = None;
    this_ed.smooth_scroll.cancel();
    let view = this_ed.list.viewport_bounds();
    if view.size.height <= px(0.0) {
        this_ed.outline_target = Some(crate::editor::OutlineJump::new(
            path.clone(),
            this_ed.smooth_scroll.generation(),
        ));
        this_ed.smooth_scroll.request_reveal_frame(window);
        return;
    }
    let span = this_ed
        .list
        .item_span(slot_ix)
        .map(|(y, h)| (f32::from(y), f32::from(h)));
    let sa = index_slot_top_pad(this_ed, slot_ix);
    let painted_y = this_ed
        .list
        .bounds_for_item(slot_ix)
        .map(|b| f32::from(b.origin.y) + sa);
    let (est_offset, est_content, _) = crate::scrollbar::estimated_metrics(&this_ed.list);
    let (delta, exact_now) = crate::editor::outline_initial_delta(
        false,
        true,
        painted_y,
        span,
        sa,
        f32::from(view.top() + this_ed.block_jump_inset()) - crate::editor::OUTLINE_TOP_OFFSET,
        f32::from(est_offset),
        f32::from(est_content),
        slot_ix,
        slots_len,
    );
    let short_limit = (f32::from(view.size.height) * 2.0).max(1200.0);
    let is_short = delta.abs() <= short_limit && exact_now;
    if delta.abs() > 1.0 {
        this_ed
            .smooth_scroll
            .clone()
            .scroll_for_outline(delta, !is_short, window, cx);
    }
    this_ed.outline_target = Some(crate::editor::OutlineJump::new(
        path.clone(),
        this_ed.smooth_scroll.generation(),
    ));
    if !this_ed.smooth_scroll.is_animating() {
        cx.notify();
        this_ed.smooth_scroll.request_reveal_frame(window);
    }
}

pub(super) fn step_index_outline_target(
    this_ed: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(mut target) = this_ed.outline_target.clone() else {
        return;
    };
    let smooth_gen = this_ed.smooth_scroll.generation();
    let slots_len = this_ed.index_view.as_ref().map_or(0, |ix| ix.slots.len());
    if smooth_gen != target.smooth_gen || target.path.block >= slots_len {
        this_ed.outline_target = None;
        return;
    }
    if this_ed.smooth_scroll.is_animating() {
        return;
    }
    let view = this_ed.list.viewport_bounds();
    if view.size.height <= px(0.0) {
        return;
    }
    let slot_ix = target.path.block;
    let sa = index_slot_top_pad(this_ed, slot_ix);
    let painted_y = this_ed
        .list
        .bounds_for_item(slot_ix)
        .map(|b| f32::from(b.origin.y) + sa);
    let block_overlaps_view = this_ed
        .list
        .bounds_for_item(slot_ix)
        .is_some_and(|b| b.bottom() > view.top() && b.top() < view.bottom());
    let current_top = this_ed.list.logical_scroll_top();
    let at_bottom = slots_len.checked_sub(1).is_none_or(|last| {
        this_ed
            .list
            .bounds_for_item(last)
            .is_some_and(|b| b.bottom() <= view.bottom() + px(1.0))
    });
    match crate::editor::decide_outline_step(
        &target,
        smooth_gen,
        false,
        painted_y,
        block_overlaps_view,
        f32::from(view.top() + this_ed.block_jump_inset()) - crate::editor::OUTLINE_TOP_OFFSET,
        current_top,
        at_bottom,
    ) {
        crate::editor::OutlineStep::Wait => {}
        crate::editor::OutlineStep::Done => {
            this_ed.outline_target = None;
        }
        crate::editor::OutlineStep::Adjust(delta) => {
            target.tries -= 1;
            target.last_adjust_top = Some(current_top);
            target.repainted_once = false;
            this_ed.outline_target = Some(target);
            if delta > 0.0 {
                this_ed.list.scroll_by(px(delta));
            } else {
                let next = crate::editor::walk_back_offset(current_top, px(-delta), |ix| {
                    this_ed.list.item_span(ix).map(|(_, h)| h)
                });
                this_ed.list.scroll_to(next);
            }
            cx.notify();
            this_ed.smooth_scroll.request_reveal_frame(window);
        }
        crate::editor::OutlineStep::Repaint => {
            target.tries -= 1;
            target.repainted_once = true;
            target.last_adjust_top = None;
            this_ed.outline_target = Some(target);
            cx.notify();
            this_ed.smooth_scroll.request_reveal_frame(window);
        }
        crate::editor::OutlineStep::ScrollToBlock => {
            target.tries -= 1;
            target.last_adjust_top = None;
            target.repainted_once = false;
            let offset = (px(sa) - this_ed.block_jump_inset()).max(px(0.0));
            this_ed.outline_target = Some(target);
            this_ed.list.scroll_to(gpui::ListOffset {
                item_ix: slot_ix,
                offset_in_item: offset,
            });
            cx.notify();
            this_ed.smooth_scroll.request_reveal_frame(window);
        }
    }
}

fn empty_front_close_end(body: &str) -> Option<usize> {
    let after_open = body.strip_prefix("---")?;
    let nl = after_open.find('\n')?;
    if !after_open[..nl]
        .trim_end_matches('\r')
        .bytes()
        .all(|b| b == b' ' || b == b'\t')
    {
        return None;
    }
    let open_end = 3 + nl + 1;
    let rest = &body[open_end..];
    let close_line = rest.split('\n').next()?;
    let trimmed = close_line
        .trim_end_matches('\r')
        .trim_end_matches([' ', '\t']);
    if trimmed == "---" || trimmed == "..." {
        Some(open_end + close_line.trim_end_matches('\r').len())
    } else {
        None
    }
}

/// Inserts or replaces leading YAML front matter matching Electron `src/properties.js::withFront`.
#[cfg(test)]
pub(super) fn with_front_text(text: &str, yaml: &str) -> String {
    let (bom, body) = text
        .strip_prefix('\u{feff}')
        .map_or(("", text), |rest| ("\u{feff}", rest));
    if let Some(front) = marklore_core::properties::split_front(body) {
        let probe_end = (front.to + 2).min(body.len());
        let eol = if body[..probe_end].contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let yaml_norm = yaml.replace("\r\n", "\n").replace('\n', eol);
        return format!("{bom}{}{yaml_norm}{}", &body[..front.from], &body[front.to..]);
    }
    if let Some(close_end) = empty_front_close_end(body) {
        let eol = if body[..close_end].contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let yaml_norm = yaml.replace("\r\n", "\n").replace('\n', eol);
        return format!("{bom}---{eol}{yaml_norm}{eol}---{}", &body[close_end..]);
    }
    let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let yaml_norm = yaml.replace("\r\n", "\n").replace('\n', eol);
    let head = format!("---{eol}{yaml_norm}{eol}---{eol}");
    if body.is_empty() {
        format!("{bom}{head}")
    } else {
        format!("{bom}{head}{eol}{body}")
    }
}

#[cfg(test)]
pub(super) fn leading_front_range(text: &str) -> Option<(usize, usize)> {
    let (bom_len, body) = text
        .strip_prefix('\u{feff}')
        .map_or((0, text), |rest| (3, rest));
    if let Some(front) = marklore_core::properties::split_front(body) {
        Some((bom_len, bom_len + front.close_end))
    } else {
        empty_front_close_end(body).map(|close_end| (bom_len, bom_len + close_end))
    }
}

pub(crate) fn build_index_menu_entries(
    anchor: Option<&crate::ctxprops::AnchorCtx>,
    has_front: bool,
    can_add_defaults: bool,
    is_diff: bool,
    is_generated_index: bool,
    composing: bool,
) -> Vec<crate::ctxmenu::MenuEntry> {
    use crate::ctxmenu::{CtxAction, MenuEntry};
    let mut items = Vec::new();
    if let Some(ctx) = anchor {
        items.push(MenuEntry::Item {
            id: "ctx-copy-anchor",
            label: marklore_core::i18n::t("复制指向这里的链接"),
            shortcut: "",
            action: CtxAction::CopyAnchorLink,
            disabled: !ctx.has_file,
        });
    }
    if !is_diff && !is_generated_index {
        if !items.is_empty() {
            items.push(MenuEntry::Separator);
        }
        if !has_front {
            items.push(MenuEntry::Item {
                id: "ctx-add-property",
                label: marklore_core::i18n::t("添加属性"),
                shortcut: "",
                action: CtxAction::AddProperty,
                disabled: composing,
            });
        }
        items.push(MenuEntry::Item {
            id: "ctx-add-default-properties",
            label: marklore_core::i18n::t("添加默认属性"),
            shortcut: "",
            action: CtxAction::AddDefaultProperties,
            disabled: !can_add_defaults || composing,
        });
    }
    items
}

pub(super) fn index_row_menu_anchor(
    focused_bounds: Option<Bounds<Pixels>>,
    fallback_slot_bounds: Option<Bounds<Pixels>>,
    viewport: Bounds<Pixels>,
) -> Point<Pixels> {
    let valid = |b: Bounds<Pixels>| f32::from(b.size.width) > 0.0 && f32::from(b.size.height) > 0.0;
    if let Some(b) = focused_bounds.filter(|&b| valid(b)).or_else(|| fallback_slot_bounds.filter(|&b| valid(b))) {
        crate::ctxmenu::anchor_point_for_bounds(b)
    } else {
        point(viewport.left() + px(space::S6), viewport.top() + px(space::S6))
    }
}

fn menu_path(ix: &IndexViewState, slot: usize) -> Option<(PathBuf, bool)> {
    let (path, is_dir) = match ix.slots.get(slot)? {
        IndexSlot::UnlistedItem { child, .. } => (&child.path, child.directory),
        IndexSlot::Entry(row) if !row.missing => {
            let raw = index_list::link_target(&row.href);
            if !index_list::is_local_href(&raw) {
                return None;
            }
            // A direct child comes from the listing. For a deeper link or an
            // explicit index, wait for the check of the link itself as well.
            if let Some(child) = &row.child_path && explicit_folder_index_name(&row.href).is_none() {
                (child, row.is_folder)
            } else {
                let key = status_check_key(&row.owner_folder, &raw);
                let info = ix.folder.as_ref()?;
                let (_, path, index_file, _, via_link) = info.status_targets.get(&key)?;
                if *via_link || info.statuses.get(&key) != Some(&true) {
                    return None;
                }
                if *index_file {
                    return Some((path.parent()?.to_owned(), true));
                }
                (path, info.linked_folders.contains_key(&key))
            }
        }
        _ => return None,
    };
    (is_dir || index_list::is_note_name(path.file_name()?.to_str()?)).then(|| (path.clone(), is_dir))
}

fn open_row_menu(
    ed: &mut Editor, slot: Option<usize>, pos: Point<Pixels>, keyboard: bool,
    window: &mut Window, cx: &mut Context<Editor>,
) -> bool {
    let Some(ix) = ed.index_view.as_ref() else { return false };
    if ix.doc_rev != ed.doc_rev() || ix.slots_rev != ix.list_rev || ix.has_inline_edit() || ed.has_l3_modal() {
        return false;
    }
    let Some((path, is_dir)) = slot.and_then(|i| menu_path(ix, i)) else { return false };
    let Some(shell) = ed.ai_marks.shell.clone() else { return false };
    if !shell.upgrade().is_some_and(|s| s.read(cx).library_root_for(&path).is_some()) {
        return false;
    }
    if let Some(ix) = &mut ed.index_view {
        ix.close_relocate();
    }
    ed.close_ctx_menu(true, window, cx);
    crate::treedialogs::defer_library_menu(shell, path, is_dir, pos, keyboard, window, cx);
    true
}

fn slot_at(ed: &Editor, ix: &IndexViewState, pos: Point<Pixels>) -> Option<usize> {
    if !ed.list.viewport_bounds().contains(&pos) {
        return None;
    }
    (0..ix.slots.len()).find(|&i| ed.list.bounds_for_item(i).is_some_and(|b| b.contains(&pos)))
}

pub(super) fn open_index_ctx_menu(
    this_ed: &mut Editor,
    pos: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let slot = this_ed.index_view.as_ref().and_then(|ix| {
        let slot = slot_at(this_ed, ix, pos)?;
        this_ed.index_row_bounds(slot).filter(|b| b.contains(&pos)).map(|_| slot)
    });
    if !open_row_menu(this_ed, slot, pos, false, window, cx) {
        open_index_ctx_menu_inner(this_ed, pos, true, window, cx);
    }
}

pub(super) fn open_index_ctx_menu_by_keyboard(
    this_ed: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> bool {
    if !this_ed.is_index_view()
        || !this_ed.index_row_focused()
        || !this_ed.focus.is_focused(window)
        || this_ed.has_l3_modal()
        || this_ed.is_diff()
        || actions::index_has_inline_edit(this_ed)
    {
        return false;
    }
    let Some(slot_ix) = this_ed.index_view.as_ref().and_then(|ix| {
        let id = ix.focused_ix_id.as_deref()?;
        Some(slots::live_hierarchy(ix).index_of_id(id))
    }) else {
        return false;
    };
    let viewport = this_ed.list.viewport_bounds();
    let in_view = |i| this_ed.list.bounds_for_item(i).filter(|b| b.intersects(&viewport));
    let mut slot_bounds = slot_ix.and_then(in_view);
    if slot_bounds.is_none() && let Some(i) = slot_ix {
        this_ed.stop_scrolling();
        this_ed.list.scroll_to_reveal_item(i);
        slot_bounds = in_view(i);
    }
    let focused_bounds = slot_bounds.and_then(|_| this_ed.index_row_bounds(slot_ix?));
    let pos = index_row_menu_anchor(focused_bounds, slot_bounds, viewport);
    if open_row_menu(this_ed, slot_ix, pos, true, window, cx) {
        return true;
    }
    open_index_ctx_menu_inner(this_ed, pos, false, window, cx);
    let Some(menu) = &this_ed.ctx_menu else {
        return false;
    };
    let first = crate::ctxmenu::edge_menu_index(&menu.items, false, |e| {
        matches!(
            e,
            crate::ctxmenu::MenuEntry::Item { disabled: false, .. }
                | crate::ctxmenu::MenuEntry::Submenu { disabled: false, .. }
        )
    });
    let view = menu.view.clone();
    view.update(cx, |v, cx| v.set_selected(first, cx));
    cx.notify();
    true
}

fn open_index_ctx_menu_inner(
    this_ed: &mut Editor,
    pos: Point<Pixels>,
    allow_prose_anchor: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if this_ed.is_diff() || this_ed.is_generated_index() || actions::index_has_inline_edit(this_ed)
    {
        return;
    }
    let anchor_ctx = allow_prose_anchor.then(|| {
        this_ed.index_view.as_ref().and_then(|ix| {
            let IndexSlot::Prose { block_ix, .. } = ix.slots.get(slot_at(this_ed, ix, pos)?)? else {
                return None;
            };
            let spot = marklore_core::ctxanchor::anchor_spot_at_block(
                &this_ed.doc,
                &marklore_core::edit::TextPath::top(*block_ix),
            )
            .filter(|s| s.id.is_some())?;
            let has_file = !this_ed.file.as_os_str().is_empty() && this_ed.file.is_file();
            Some(crate::ctxprops::AnchorCtx { spot, has_file })
        })
    }).flatten();

    let text = this_ed.note_text();
    let body = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let front = marklore_core::properties::split_front(body);
    let has_front = front.is_some() || empty_front_close_end(body).is_some();
    let cur_yaml = front.map(|f| f.yaml).unwrap_or("");
    let tpl = crate::settings::current().property_template;
    let can_add_defaults = marklore_core::ctxanchor::template_has_additions(cur_yaml, &tpl);
    let items = build_index_menu_entries(
        anchor_ctx.as_ref(),
        has_front,
        can_add_defaults,
        this_ed.is_diff(),
        this_ed.is_generated_index(),
        this_ed.marked.is_some(),
    );
    if items.is_empty() {
        return;
    }
    if let Some(ix) = &mut this_ed.index_view {
        ix.close_relocate();
    }
    this_ed.open_custom_ctx_menu(pos, items, anchor_ctx.map(|a| a.spot), window, cx);
}
