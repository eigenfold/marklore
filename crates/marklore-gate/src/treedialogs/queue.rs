use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{Context, Focusable, Window};
use marklore_core::i18n::{t, t_plural, tf};
use marklore_core::treeops::{self, FolderOption, LinkScope, MovePlan, RenamePlan};

use crate::shell::Shell;

use super::*;
use super::reports::{show_rename_toast, with_ai_err, with_conflicts};

enum Active {
    Running { owner: Option<gpui::EntityId>, _task: gpui::Task<()> },
    Asking { owner: Option<gpui::EntityId> },
}

/// The window's tree writes: the one running, those waiting for their turn,
/// and the last move that can be undone.
pub(crate) struct TreeWriteQueue {
    #[cfg(all(test, feature = "shot"))]
    pub(crate) note_writes: usize,
    queue: std::collections::VecDeque<TreeOpJob>,
    active: Option<Active>,
    picking: HashSet<gpui::EntityId>,
    active_save_close: bool,
    last_move: Option<treeops::UndoBatch>,
    last_move_id: u64,
}

impl TreeWriteQueue {
    pub(crate) fn new(last_move: Option<treeops::UndoBatch>) -> Self {
        Self {
            #[cfg(all(test, feature = "shot"))]
            note_writes: 0,
            queue: std::collections::VecDeque::new(),
            active: None,
            picking: HashSet::new(),
            active_save_close: false,
            last_move,
            last_move_id: 0,
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.active.is_some() || !self.queue.is_empty()
    }

    /// For a script: whether the queue waits for the person, who has to
    /// answer the open dialog before anything goes on.
    #[cfg(feature = "shot")]
    pub(crate) fn is_asking(&self) -> bool {
        matches!(self.active, Some(Active::Asking { .. }))
    }

    pub(crate) fn begin_pick(&mut self, id: gpui::EntityId) -> bool {
        self.picking.insert(id)
    }

    pub(crate) fn end_pick(&mut self, id: gpui::EntityId) {
        self.picking.remove(&id);
    }

    pub(crate) fn needs_editor(&self, id: gpui::EntityId) -> bool {
        self.picking.contains(&id) || self.has_write_of(id)
    }

    /// Whether a write of the editor `id` is running or queued. The open dialog
    /// for its copy's name is none: closing the tab gives that copy up.
    pub(crate) fn has_write_of(&self, id: gpui::EntityId) -> bool {
        matches!(&self.active,
            Some(Active::Running { owner, .. } | Active::Asking { owner }) if *owner == Some(id))
            || self.queue.iter().any(|job| job.editor_id() == Some(id))
    }

    pub(crate) fn is_save_close(&self) -> bool {
        self.active_save_close || self.queue.iter().any(TreeOpJob::is_save_close)
    }

    pub(crate) fn set_active_save_close(&mut self, closing: bool) {
        self.active_save_close = closing;
    }

    /// An ordinary save can run while a close waits for its path dialog.
    pub(super) fn begin_save(&mut self, closing: bool) {
        self.active_save_close |= closing;
    }

    pub(crate) fn last_move(&self) -> Option<&treeops::UndoBatch> {
        self.last_move.as_ref()
    }

    pub(crate) fn last_move_mut(&mut self) -> Option<&mut treeops::UndoBatch> {
        self.last_move.as_mut()
    }

    pub(crate) fn last_move_id(&self) -> u64 {
        self.last_move_id
    }

    pub(crate) fn last_move_token(&self) -> Option<u64> {
        self.last_move.is_some().then_some(self.last_move_id)
    }

    pub(crate) fn push_back(&mut self, job: TreeOpJob) {
        self.queue.push_back(job);
    }

    pub(crate) fn push_front(&mut self, job: TreeOpJob) {
        self.queue.push_front(job);
    }

    pub(crate) fn pop_front(&mut self) -> Option<TreeOpJob> {
        self.queue.pop_front()
    }

    pub(super) fn await_answer(&mut self, owner: Option<gpui::EntityId>) {
        self.active = Some(Active::Asking { owner });
    }

    pub(super) fn answered(&mut self) {
        self.active.take_if(|a| matches!(a, Active::Asking { .. }));
    }

    pub(crate) fn clear_active(&mut self, clear_save_close: bool) {
        self.active.take_if(|a| matches!(a, Active::Running { .. }));
        if clear_save_close {
            self.active_save_close = false;
        }
    }

    pub(crate) fn record_move(&mut self, batch: treeops::UndoBatch) -> u64 {
        self.last_move = Some(batch);
        self.last_move_id = self.last_move_id.wrapping_add(1);
        self.last_move_id
    }

    pub(super) fn apply_batch_error(&mut self, error: treeops::BatchError) -> (String, bool) {
        match error {
            treeops::BatchError::Failed(message) => (message, false),
            treeops::BatchError::Incomplete { message, undo, .. } => {
                self.last_move = undo.map(|batch| *batch);
                self.bump_move_id();
                (message, self.last_move.is_some())
            }
        }
    }

    pub(crate) fn take_last_move(&mut self, move_id: u64) -> Option<treeops::UndoBatch> {
        if self.last_move_token() != Some(move_id) {
            return None;
        }
        self.last_move.take()
    }

    pub(crate) fn restore_last_move(&mut self, batch: treeops::UndoBatch) {
        self.last_move = Some(batch);
    }

    pub(crate) fn update_last_move_if_matching(
        &mut self,
        expected_id: u64,
        batch: treeops::UndoBatch,
    ) {
        if self.last_move_id == expected_id {
            self.last_move = Some(batch);
        }
    }

    pub(crate) fn bump_move_id(&mut self) {
        self.last_move_id = self.last_move_id.wrapping_add(1);
    }

    pub(crate) fn matching_draft_undo(&self, path: &Path) -> (Option<treeops::UndoBatch>, u64) {
        let matching = self
            .last_move
            .as_ref()
            .filter(|b| b.has_draft_undo_for(path))
            .cloned();
        (matching, self.last_move_id)
    }

    pub(crate) fn unqueued_recovery_folders(&self, folders: Vec<PathBuf>) -> Vec<PathBuf> {
        TreeOpJob::collect_unqueued_recovery_folders(&self.queue, folders)
    }

    /// A confirmed move was applied: queued image inserts now copy for the
    /// note where it moved (their tab follows the same move), and queued
    /// index page writes find their paths where it left them.
    pub(crate) fn remap_queued_paths(&mut self, moves: &[(String, String)], twins: &treeops::CaseTwins) {
        for job in self.queue.iter_mut() {
            match job {
                TreeOpJob::ImportAssets { note, .. } => {
                    *note = PathBuf::from(twins.moved_path(&note.to_string_lossy(), moves));
                }
                TreeOpJob::IndexPageEffect { moved, .. }
                | TreeOpJob::PlanRename { moved, .. } => moved.push(moves, twins),
                _ => {}
            }
        }
    }

    /// An entry went to the recycle bin: queued index page writes refuse
    /// anything they were asked to write inside it, even where a replacement
    /// now has the same path.
    pub(crate) fn mark_trashed_in_queue(&mut self, path: &Path, twins: &treeops::CaseTwins) {
        for job in self.queue.iter_mut() {
            if let TreeOpJob::IndexPageEffect { moved, .. }
                | TreeOpJob::PlanRename { moved, .. } = job
            {
                moved.push_trashed(path, twins);
            }
        }
    }
}

/// Everything still waiting for its turn follows `moves`: index page writes and
/// image inserts in the queue, and the inserts each editor keeps behind them.
pub(crate) fn remap_queued_paths(
    shell: &mut Shell,
    moves: &[(String, String)],
    twins: &treeops::CaseTwins,
    cx: &mut Context<Shell>,
) {
    shell.tree_queue.remap_queued_paths(moves, twins);
    for ed in shell.tabs.iter().filter_map(|t| t.editor()) {
        ed.update(cx, |ed, _| ed.remap_image_jobs(moves, twins));
    }
}

pub(crate) fn remap_tabs_for_moves(
    shell: &mut Shell,
    moves_str: &[(String, String)],
    case_twins: &treeops::CaseTwins,
    rewritten_keys: &std::collections::HashSet<String>,
    cx: &mut Context<Shell>,
) {
    let mut moved = false;
    for tab in &mut shell.tabs {
        if tab.is_start() || tab.untitled {
            continue;
        }
        let old_str = tab.path.to_string_lossy().into_owned();
        // Matched without touching the disk: the case twins came from the worker.
        let next_str = case_twins.moved_path(&old_str, moves_str);
        let forget_id = open_note_identity_changed(&old_str, &next_str, rewritten_keys);
        if next_str != old_str {
            let root = shell.tree.as_ref().and_then(|tree| tree.roots.root_for(&PathBuf::from(&next_str)));
            tab.apply_tree_move(PathBuf::from(&next_str), root, cx);
            moved = true;
        }
        if forget_id && let Some(ed) = tab.editor() {
            ed.update(cx, |ed, _| ed.forget_saved_identity());
        }
    }
    shell.nav_history.follow_moves(|path| {
        let old = path.to_string_lossy();
        let next = case_twins.moved_path(&old, moves_str);
        (next != old).then(|| PathBuf::from(next))
    });
    if moved { cx.notify(); }
}

/// Whether a confirmed tree rewrite changed the file an open note saved
/// against: the note or a folder above it moved or was renamed (`now`, where
/// the moves left `tab_path`), or the rewrite wrote the note itself
/// (`rewritten_keys`, by `path_key` of where the note is now). Such a note
/// forgets its saved identity (`Editor::forget_saved_identity`) whatever its
/// baseline does, so a later save never compares against a stale one.
pub(super) fn open_note_identity_changed(
    tab_path: &str,
    now: &str,
    rewritten_keys: &std::collections::HashSet<String>,
) -> bool {
    now != tab_path || rewritten_keys.contains(&treeops::path_key(now))
}

pub(super) fn move_paths(moves: &[(PathBuf, PathBuf)]) -> Vec<(String, String)> {
    moves.iter()
        .map(|(from, to)| (from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned()))
        .collect()
}

pub(super) fn outcome_rewritten_keys(outcome: &treeops::OpOutcome) -> HashSet<String> {
    outcome.rewritten_paths.iter()
        .chain(outcome.undo.iter().flat_map(|u| u.writes.iter().map(|w| &w.path)))
        .map(|p| treeops::path_key(&p.to_string_lossy()))
        .collect()
}

type OpenEditorPaths = Vec<(gpui::EntityId, PathBuf)>;
pub(super) type OutcomeReloads = HashMap<gpui::EntityId, (PathBuf, String)>;

fn open_editor_paths(shell: &Shell) -> OpenEditorPaths {
    shell.tabs.iter().filter_map(|tab| Some((tab.editor_id()?, tab.path.clone()))).collect()
}

/// Collects text for open notes whose files the move did not rewrite.
fn read_outcome_reloads(
    outcome: &treeops::OpOutcome,
    editors: OpenEditorPaths,
    reload_moved: bool,
) -> OutcomeReloads {
    if !reload_moved || outcome.moves.is_empty() {
        return HashMap::new();
    }
    let rewritten = outcome_rewritten_keys(outcome);
    let moves = move_paths(&outcome.moves);
    editors.into_iter().filter_map(|(id, original)| {
        let old = original.to_string_lossy();
        let next = outcome.case_twins.moved_path(&old, &moves);
        if rewritten.contains(&treeops::path_key(&next)) {
            return None;
        }
        let path = if next == old.as_ref() { original } else { PathBuf::from(next) };
        let text = marklore_core::library::read_text_capped(&path).ok()?;
        Some((id, (path, text)))
    }).collect()
}

pub(crate) fn reload_clean_editor(
    ed: &mut crate::editor::Editor,
    expected_path: &Path,
    expected_text: Option<&str>,
    text: &str,
    cx: &mut Context<crate::editor::Editor>,
) -> bool {
    if ed.file.as_path() != expected_path
        || !ed.may_replace_from_outside(cx)
        || expected_text.is_some_and(|expected| ed.written_text() != expected)
    {
        return false;
    }
    // A move can reread the very same bytes after changing the reader.
    if ed.saved_text() == text {
        return true;
    }
    ed.undo.clear();
    ed.apply_document_text(text.to_owned(), false, cx);
    true
}

/// Gives an open note the text a backlink repair wrote. The repair is an undo step only when the note
/// was read from the very text the repair started with (`before`): undoing it over a file another
/// program had changed meanwhile would put the stale text back. Returns whether the note now follows
/// the file, and how many edits were left out because of what is being typed.
pub(super) fn take_repaired_text(
    ed: &mut crate::editor::Editor,
    path: &Path,
    before: Option<String>,
    text: &str,
    cx: &mut Context<crate::editor::Editor>,
) -> (bool, usize) {
    if ed.file.as_path() == path && ed.saved_text() == text {
        return (true, 0);
    }
    let before = before.filter(|before| ed.file.as_path() == path && ed.saved_text() == before);
    let Some(before) = before else {
        let taken = reload_clean_editor(ed, path, None, text, cx);
        if taken {
            ed.forget_saved_identity();
        }
        return (taken, usize::from(!taken));
    };
    if ed.reload_external_text(text, cx) {
        return (true, 0);
    }
    if ed.blocks_tree_patch(cx) || ed.open_page_draft().is_none() {
        return (false, 1);
    }
    let patch = treeops::DraftPatch::from_texts(path.to_path_buf(), before, text.to_owned());
    let applied = ed.apply_draft_patch(&patch, cx);
    ed.mark_saved_external(text.to_owned());
    (true, applied.skipped_conflicts)
}

/// The text a repair started from, if the file read back after it (`disk`) holds just that repair.
/// Another program may have written in between; undoing the repair would then take its text away too.
pub(super) fn repair_base(before: Option<String>, after: &str, disk: Option<&str>) -> Option<String> {
    let disk = disk?;
    before.filter(|_| marklore_core::backups::sha256_hex(disk.as_bytes()) == after)
}

pub(super) fn apply_backlink_rewrite(
    shell: &mut Shell,
    editor_id: gpui::EntityId,
    path: &Path,
    batch: treeops::UndoBatch,
    disk_text: Option<String>,
    before_text: Option<String>,
    message: String,
    cx: &mut Context<Shell>,
) {
    shell.tree_queue.record_move(batch);
    let message = if disk_text.is_some() {
        message
    } else {
        t("链接已修复，但无法重新读取文件，编辑器未更新").to_string()
    };
    let mut conflicts = 0;
    if let Some(ed) = shell.tabs.iter().find(|t| t.editor_id() == Some(editor_id)).and_then(|t| t.editor().cloned()) {
        ed.update(cx, |e, cx| {
            if let Some(text) = disk_text {
                let (taken, skipped) = take_repaired_text(e, path, before_text, &text, cx);
                conflicts = skipped;
                if taken {
                    e.notify_index_saved(&text, cx);
                    shell.disk.accept_text(editor_id);
                }
            }
            e.status = message.clone();
            cx.notify();
        });
    }
    shell.show_toast(with_conflicts(message, conflicts), true, cx);
}

/// 1 when an open note did not take a rewrite of its file, so that the reader is told: neither a
/// draft patch (which counts for itself) nor a reload (`saved` is the new text already) brought it in.
pub(super) fn rewrite_left_out(was_patched: bool, saved: &str, after: Option<&str>) -> usize {
    usize::from(!was_patched && after != Some(saved))
}

pub(super) fn apply_tree_index_rewrite(
    shell: &mut Shell,
    index: &Path,
    text: Option<(String, String)>,
    twins: &treeops::CaseTwins,
    cx: &mut Context<Shell>,
) {
    shell.forget_saved_identity_of(index, twins, cx);
    let index_str = index.to_string_lossy();
    let mut lazy_heading = false;
    for tab in shell.tabs.iter_mut().filter(|tab| twins.under(&tab.path.to_string_lossy(), &index_str)) {
        if tab.is_lazy() { lazy_heading |= tab.sync_lazy_index_text(text.as_ref()); continue; }
        let Some(ed) = tab.editor() else { continue };
        let id = ed.entity_id();
        if let Some((before, after)) = &text
            && ed.update(cx, |e, cx| reload_clean_editor(e, &tab.path, Some(before), after, cx))
        {
            shell.disk.clear_conflict_and_reread(id);
            continue;
        }
        // The watcher may be behind or ahead of this edit. Only a fresh
        // read can tell which text a still-clean tab should take.
        let e = ed.read(cx);
        if e.may_replace_from_outside(cx) {
            reread_rewritten_editor(&mut shell.disk, id, tab.path.clone(), e.written_text(), cx);
        }
    }
    if lazy_heading { cx.notify(); }
}

/// Rereads a rewrite using the editor's text at dispatch as the baseline.
pub(super) fn reread_rewritten_editor(
    disk: &mut crate::extsync::DiskState,
    id: gpui::EntityId,
    path: PathBuf,
    expected_text: String,
    cx: &mut Context<Shell>,
) {
    let read_path = path.clone();
    let read = cx.background_executor().spawn(async move {
        marklore_core::library::read_text_capped(&read_path).ok()
    });
    crate::extsync::reread_rewritten_editor_from(disk, id, path, expected_text, read, cx);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RewrittenOpenNoteAction {
    ReloadAndClearId,
    MarkSavedExternal,
    PatchAndMarkSavedExternal,
    Skip,
}

/// How an open editor whose file was rewritten by a tree rename/move updates
/// its baseline and file identity (matches backlink repair: always clears
/// `last_saved_id` when rebasing after an external rewrite).
pub(super) fn classify_rewritten_open_note(
    has_changes: bool,
    was_patched: bool,
    saved_matches_before: bool,
) -> RewrittenOpenNoteAction {
    if !has_changes {
        RewrittenOpenNoteAction::ReloadAndClearId
    } else if was_patched {
        if saved_matches_before {
            RewrittenOpenNoteAction::MarkSavedExternal
        } else {
            RewrittenOpenNoteAction::Skip
        }
    } else if saved_matches_before {
        RewrittenOpenNoteAction::PatchAndMarkSavedExternal
    } else {
        RewrittenOpenNoteAction::Skip
    }
}

pub(crate) fn sync_ai_moves(
    store: &marklore_ai::store::Store,
    moves: &[(PathBuf, PathBuf)],
    twins: &treeops::CaseTwins,
    roots: &[PathBuf],
) -> Option<String> {
    if moves.is_empty() {
        return None;
    }
    store.move_notes_with_roots(moves, twins, roots).err().map(|e| {
        crate::log(&format!("ai store move failed: {e}"));
        tf!("同步 AI 标记失败：{}", e)
    })
}

pub(super) fn sync_ai_trash(
    store: &marklore_ai::store::Store,
    target: &Path,
    twins: &treeops::CaseTwins,
) -> Option<String> {
    store.trash_notes(&[target.to_path_buf()], twins).err().map(|e| {
        crate::log(&format!("ai store trash failed: {e}"));
        tf!("同步 AI 标记失败：{}", e)
    })
}

pub(super) fn update_saved_draft_undo(
    matching_undo: Option<treeops::UndoBatch>,
    path: &Path,
    text: &str,
    saved_id: Option<treeops::FileIdentity>,
    backups: &Path,
    last_move_path: &Path,
) -> Option<treeops::UndoBatch> {
    let mut batch = matching_undo?;
    match batch.record_saved_draft_and_save(path, text.as_bytes(), saved_id, backups, last_move_path) {
        Ok(true) => Some(batch),
        Ok(false) => None,
        Err(e) => {
            crate::log(&format!("last move not updated: {e}"));
            Some(batch)
        }
    }
}

pub(super) fn write_save_as_other_and_update_undo(
    root: Option<&Path>,
    target: &Path,
    text: &str,
    backups: &Path,
    overwrite_id: Option<&treeops::FileIdentity>,
    matching_undo: Option<treeops::UndoBatch>,
    last_move_path: &Path,
) -> Result<(bool, Option<treeops::FileIdentity>, Option<treeops::UndoBatch>), String> {
    let (bk, id) = marklore_core::library::save_new_or_existing_note_with_identity(
        root,
        target,
        text,
        backups,
        overwrite_id,
    )?;
    let wrote_disk = bk.is_some() || id.is_some();
    let updated_undo = wrote_disk.then(|| {
        update_saved_draft_undo(matching_undo, target, text, id.clone(), backups, last_move_path)
    }).flatten();
    Ok((wrote_disk, id, updated_undo))
}

pub(super) fn show_batch_error(shell: &mut Shell, error: treeops::BatchError, window: &mut Window, cx: &mut Context<Shell>) {
    shell.remap_after_rollback(&error, window, cx);
    let (message, can_undo) = shell.tree_queue.apply_batch_error(error);
    shell.show_toast(message, can_undo, cx);
}

pub(crate) struct PendingDraftUndoUpdate {
    pub path: PathBuf,
    pub live_before: String,
    pub applied: treeops::AppliedDraftPatch,
}

/// What `save_last_move` keeps, and the id of the record it belongs to.
pub(super) type DeferredUndo = (Option<treeops::UndoBatch>, u64, Vec<PendingDraftUndoUpdate>);

pub(super) async fn finish_deferred_undo(
    this: &gpui::WeakEntity<Shell>,
    deferred: Option<DeferredUndo>,
    after_close: Option<crate::shell::AfterClose>,
    backups: PathBuf,
    last_move_path: PathBuf,
    cx: &mut gpui::AsyncWindowContext,
) {
    if let Some((undo, move_id, updates)) = deferred {
        let (kept, warning) = cx
            .background_executor()
            .spawn(async move { save_last_move(undo, updates, &backups, &last_move_path) })
            .await;
        let _ = this.update_in(cx, |shell, window, cx| {
            if let Some(kept) = kept {
                shell.tree_queue.update_last_move_if_matching(move_id, kept);
            }
            if let Some(warning) = warning {
                // Beside what the notice says: conflicts and failed files are told nowhere else.
                if let Some(toast) = &mut shell.toast {
                    toast.message.push_str(t("；"));
                    toast.message.push_str(&warning);
                    cx.notify();
                } else {
                    shell.show_toast(warning, false, cx);
                }
            }
            finish_tree_op(shell, after_close, window, cx);
        });
    }
}

pub(super) enum RenameSuccessKind {
    TreeOrIndex {
        affected_len: usize,
        update_links: bool,
    },
    SavedHeading {
        editor_id: gpui::EntityId,
    },
}

pub(crate) enum SaveAfter {
    None,
    ConfirmClose(crate::shell::AfterClose),
    SaveAsClose(Option<crate::shell::AfterClose>, crate::appshell::SaveAsFocus),
}

impl SaveAfter {
    pub(crate) fn is_closing(&self) -> bool {
        matches!(self, Self::ConfirmClose(_) | Self::SaveAsClose(Some(_), _))
    }
}

pub(crate) enum CreateIndexAfter {
    Open,
    ChildPage(String),
    IndexEdit(TreeIndexRequest),
    UpgradeEditorToEdit(gpui::EntityId),
}

pub(crate) enum TreeOpJob {
    SaveNote {
        editor_id: gpui::EntityId,
        rename_heading: bool,
        after: SaveAfter,
        /// Told whether this save wrote the note (an accepted AI edit's
        /// review decision), whatever became of the tab.
        report: Option<SaveReport>,
    },
    SaveAsOther {
        editor_id: gpui::EntityId,
        focus: crate::appshell::SaveAsFocus,
        target: PathBuf,
        folder: PathBuf,
        root: Option<PathBuf>,
        text: String,
        overwrite_id: Option<treeops::FileIdentity>,
        after: Option<crate::shell::AfterClose>,
    },
    PlanRename {
        source: PathBuf,
        identity: gpui::Task<Option<treeops::FileIdentity>>,
        moved: MovedSince,
        typed: String,
        shown: String,
        origin: Option<IndexRenameOrigin>,
    },
    CommitRename {
        plan: RenamePlan,
        update_links: bool,
        origin: Option<IndexRenameOrigin>,
        shown: String,
    },
    SavedHeadingRename {
        editor_id: gpui::EntityId,
        fallback_path: PathBuf,
        expected_source_id: Option<treeops::FileIdentity>,
        heading: String,
        previous: String,
        anchor: crate::history::NavAnchor,
        after_close: Option<crate::shell::AfterClose>,
    },
    CreateEntry {
        root: PathBuf,
        folder: PathBuf,
        typed: String,
        is_folder: bool,
        under: Option<String>,
    },
    CreateIndex {
        root: PathBuf,
        folder: PathBuf,
        after: CreateIndexAfter,
    },
    OpenPickFolder {
        target: TreeMenuTarget,
    },
    PlanMove {
        bounds: PathBuf,
        source_root: PathBuf,
        source: PathBuf,
        dest: PathBuf,
    },
    CommitMove {
        root: PathBuf,
        plan: MovePlan,
        with_children: bool,
        update_links: bool,
    },
    EditTreeIndex {
        root: PathBuf,
        request: TreeIndexRequest,
    },
    TrashEntry {
        root: PathBuf,
        target_path: PathBuf,
    },
    OpenUnify {
        root: PathBuf,
        folder: PathBuf,
        only: Option<String>,
        note_title: Option<String>,
    },
    ToggleUnifyDeep {
        root: PathBuf,
        folder: PathBuf,
        next_deep: bool,
    },
    ExecuteUnify {
        root: PathBuf,
        folder: PathBuf,
        deep: bool,
        only: Option<String>,
        expect_key: String,
    },
    StartRepairIndex {
        folder: PathBuf,
    },
    OpenIndexRepairEntry {
        own_root: PathBuf,
        index_file: PathBuf,
        index_text: String,
        entry: treeops::MissingIndexEntry,
    },
    IndexRepair {
        roots: Vec<PathBuf>,
        index_file: PathBuf,
        href: String,
        action: treeops::IndexRepairAction,
    },
    BacklinkRepair {
        editor_id: gpui::EntityId,
        note_path: PathBuf,
        href: String,
        target: PathBuf,
        action: marklore_core::backlinks::RepairAction,
        message: String,
    },
    UndoLastMove {
        move_id: u64,
        index_origin: Option<(gpui::EntityId, crate::indexview::PendingIndexRename)>,
    },
    RecoverCaseTemps {
        folders: Vec<PathBuf>,
    },
    /// An index view's page or folder create/recycle: new page/folder, a
    /// missing entry, and undo/redo of either (indexview/create.rs). It
    /// waits its turn like any other write; confirmed moves applied
    /// meanwhile collect in `moved`, through which `write` reads its paths.
    IndexPageEffect {
        editor: gpui::WeakEntity<crate::editor::Editor>,
        moved: MovedSince,
        write: IndexWrite,
    },
    /// One image insert's copy into its note's assets folder (imginsert.rs).
    /// It never refused while busy, so it simply waits its turn. `note` is
    /// the note it was inserted into; a confirmed move applied while it
    /// waits remaps it (`remap_queued_paths`). In its turn `start`
    /// gets the editor and that note, and refuses unless the tab still
    /// shows it.
    ImportAssets {
        editor: gpui::WeakEntity<crate::editor::Editor>,
        note: PathBuf,
        start: EditorStart,
    },
    /// A write to the AI store or for it: an accepted new-note proposal
    /// (aimarks.rs), or marks following the moves a rollback left behind.
    AiWrite {
        write: ShellWrite,
    },
    /// An accepted AI edit proposal (aimarks.rs). In its turn `write`
    /// re-checks the proposal's access and current note on the background
    /// executor; its apply re-checks the editor and applies the edit, and the
    /// save then runs at once as a `SaveNote` whose `report` records the
    /// review decision with that save's own result, so nothing reaches the
    /// editor between edit and save.
    AiAcceptEdit {
        editor_id: gpui::EntityId,
        write: AiEditWrite,
    },
}

/// The disk half of an editor's queued write. It runs on the background
/// executor and returns what to apply to that editor on the UI thread; the
/// apply is dropped when the editor has closed (the write itself stands).
pub(crate) type EditorWrite = Box<dyn FnOnce() -> EditorApply + Send>;
pub(crate) type EditorApply =
    Box<dyn FnOnce(&mut crate::editor::Editor, &mut Context<crate::editor::Editor>) + Send>;
/// Reads an editor when its job's turn comes (with the note the job is for,
/// as moves applied meanwhile left it, and whether its tab is still open)
/// and gives the write to run.
pub(crate) type EditorStart = Box<dyn FnOnce(&crate::editor::Editor, PathBuf, bool) -> EditorWrite>;
/// What an index page/folder write leaves: the apply for its editor;
/// for a create that adds an entry to the index text, the name it created;
/// and the path the write created or recycled (`changed`). When that
/// editor's tab has closed meanwhile the index file is never touched; the
/// name is reported as created but not linked. Either way Shell has notes
/// open at or under `changed` forget their saved identity before the queue
/// moves on.
pub(crate) struct IndexWritten {
    pub apply: EditorApply,
    pub unlinked: Option<String>,
    pub changed: Option<PathBuf>,
}
impl From<EditorApply> for IndexWritten {
    fn from(apply: EditorApply) -> Self {
        Self { apply, unlinked: None, changed: None }
    }
}

/// The toast for a created page or folder its index never got: `unlinked`
/// when the index tab is gone.
pub(crate) fn not_linked_notice(open: bool, unlinked: Option<String>) -> Option<String> {
    unlinked.filter(|_| !open).map(|name| tf!("“{name}”已创建，但未加入目录", name => name))
}
pub(crate) type IndexWrite = Box<dyn FnOnce(&MovedSince) -> IndexWritten + Send>;
/// It gets the library roots current at the start of its turn.
pub(crate) type ShellWrite = Box<dyn FnOnce(Vec<PathBuf>) -> ShellApply + Send>;
pub(crate) type ShellApply = Box<dyn FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + Send>;
/// An accepted AI edit: the background check, then the apply on Shell that
/// applies the edit and returns the report its save must make, or None when
/// it refused (it shows why) or saves nothing.
pub(crate) type AiEditWrite = Box<dyn FnOnce() -> AiEditApply + Send>;
pub(crate) type AiEditApply =
    Box<dyn FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) -> Option<SaveReport> + Send>;
/// Enqueues the job `make` returns once the caller's leases have ended. An
/// editor asking for a write cannot update Shell from its own update, and the
/// pump reads every open editor when it starts a job.
pub(crate) fn enqueue_tree_op_deferred(
    shell: gpui::WeakEntity<Shell>,
    make: impl FnOnce(&mut Shell) -> Option<TreeOpJob> + 'static,
    cx: &mut gpui::App,
) {
    let shell_id = shell.entity_id();
    cx.defer(move |cx| {
        let Some(handle) = cx
            .windows()
            .into_iter()
            .find(|h| h.read::<Shell, _, _>(cx, |e, _| e.entity_id()).ok() == Some(shell_id))
            .or_else(|| cx.windows().into_iter().next())
        else {
            return;
        };
        let _ = cx.update_window(handle, |_, window, cx| {
            let _ = shell.update(cx, |s, cx| {
                if let Some(job) = make(s) {
                    enqueue_tree_op(s, job, window, cx);
                }
            });
        });
    });
}

impl TreeOpJob {
    /// Start the identity read at submission, independently of the queue's
    /// current writer. Never learn the identity from the eventual plan.
    pub(super) fn plan_rename(
        source: PathBuf,
        typed: String,
        shown: String,
        origin: Option<IndexRenameOrigin>,
        cx: &gpui::App,
    ) -> Self {
        let identity = if let Some(id) = origin.as_ref().and_then(|o| o.file_id.clone()) {
            gpui::Task::ready(Some(id))
        } else {
            let path = source.clone();
            cx.background_executor().spawn(async move { treeops::path_identity(&path) })
        };
        Self::PlanRename { source, identity, moved: MovedSince::default(), typed, shown, origin }
    }

    fn editor_id(&self) -> Option<gpui::EntityId> {
        match self {
            Self::SaveNote { editor_id, .. }
            | Self::SaveAsOther { editor_id, .. }
            | Self::SavedHeadingRename { editor_id, .. }
            | Self::BacklinkRepair { editor_id, .. }
            | Self::AiAcceptEdit { editor_id, .. }
            | Self::CreateIndex { after: CreateIndexAfter::UpgradeEditorToEdit(editor_id), .. }
            | Self::UndoLastMove { index_origin: Some((editor_id, _)), .. } => Some(*editor_id),
            Self::PlanRename { origin, .. } | Self::CommitRename { origin, .. } =>
                origin.as_ref().map(|o| o.editor_id),
            Self::IndexPageEffect { editor, .. } | Self::ImportAssets { editor, .. } => Some(editor.entity_id()),
            _ => None,
        }
    }

    pub(crate) fn is_save_close(&self) -> bool {
        match self {
            Self::SaveNote { after, .. } => after.is_closing(),
            Self::SaveAsOther { after: Some(_), .. }
            | Self::SavedHeadingRename { after_close: Some(_), .. } => true,
            _ => false,
        }
    }

    pub(crate) fn collect_unqueued_recovery_folders(
        queue: &std::collections::VecDeque<TreeOpJob>,
        folders: Vec<PathBuf>,
    ) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for folder in folders {
            let already_queued = queue.iter().any(|job| match job {
                TreeOpJob::RecoverCaseTemps { folders } => folders
                    .iter()
                    .any(|p| marklore_core::backlinks::same_path(p, &folder)),
                _ => false,
            });
            if !already_queued
                && !out
                    .iter()
                    .any(|p| marklore_core::backlinks::same_path(p, &folder))
            {
                out.push(folder);
            }
        }
        out
    }

    pub(crate) fn recover_case_temps_batch(
        folders: &[PathBuf],
    ) -> (treeops::CaseRecoveryReport, Vec<PathBuf>) {
        let mut merged = treeops::CaseRecoveryReport::default();
        let mut restored_folders: Vec<PathBuf> = Vec::new();
        let mut seen: Vec<&Path> = Vec::new();
        for folder in folders {
            if seen
                .iter()
                .any(|p| marklore_core::backlinks::same_path(p, folder))
            {
                continue;
            }
            seen.push(folder.as_path());
            let rep = treeops::recover_case_rename_temps(folder);
            if !rep.restored.is_empty() {
                restored_folders.push(folder.clone());
            }
            merged.restored.extend(rep.restored);
            merged.stranded.extend(rep.stranded);
        }
        (merged, restored_folders)
    }

    pub(crate) fn enqueue_case_temp_recovery(
        this_shell: &mut Shell,
        folders: Vec<PathBuf>,
        cx: &mut Context<Shell>,
    ) {
        let pending = this_shell.tree_queue.unqueued_recovery_folders(folders);
        if pending.is_empty() {
            return;
        }
        enqueue_tree_op_deferred(
            cx.entity().downgrade(),
            move |s| {
                let pending = s.tree_queue.unqueued_recovery_folders(pending);
                (!pending.is_empty()).then_some(TreeOpJob::RecoverCaseTemps { folders: pending })
            },
            cx,
        );
    }
}

pub(crate) const TREE_MENU_READ_CAP: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TreeMenuProbeResult {
    pub heading: Option<String>,
    pub mismatch: bool,
    pub index_path: Option<PathBuf>,
    pub missing_count: usize,
    pub has_subpages: bool,
}

pub(crate) fn note_has_subpages_capped(
    folder: &Path,
    note_name: &str,
    open_drafts: &std::collections::HashMap<String, String>,
) -> bool {
    let Some(idx_path) = treeops::find_index_file(folder) else {
        return false;
    };
    let key = treeops::path_key(&idx_path.to_string_lossy());
    let text = if let Some(draft) = open_drafts.get(&key) {
        draft.clone()
    } else if let Some(head) = marklore_core::library::read_text_head(&idx_path, TREE_MENU_READ_CAP).ok() {
        head
    } else {
        return false;
    };
    let scan = marklore_core::index_list::scan_index(&text);
    let wanted = note_name.to_lowercase();
    scan.entries
        .iter()
        .find(|e| e.name.as_deref().is_some_and(|n| n.to_lowercase() == wanted))
        .is_some_and(|e| !e.children.is_empty())
}

pub(crate) fn probe_tree_menu_target_capped(
    target: &TreeMenuTarget,
    need_heading: bool,
    need_subpages: bool,
    need_folder_index: bool,
    open_drafts: &std::collections::HashMap<String, String>,
) -> TreeMenuProbeResult {
    let heading = if !target.is_dir && !target.is_index && need_heading {
        marklore_core::library::read_text_head(&target.path, TREE_MENU_READ_CAP).ok()
            .as_deref()
            .and_then(treeops::leading_heading)
            .map(|lh| lh.raw)
    } else {
        target.heading.clone()
    };
    let mismatch = if !target.is_dir && !target.is_index {
        heading.as_deref().map_or(target.mismatch, |raw| {
            let title = treeops::plain_title(raw);
            !title.is_empty() && !treeops::file_matches(&title, &target.name)
        })
    } else {
        false
    };
    let (index_path, missing_count) = if target.is_dir && need_folder_index {
        let found = treeops::find_index_file(&target.path);
        let missing = if let Some(ref idx_p) = found {
            let key = treeops::path_key(&idx_p.to_string_lossy());
            let idx_text = if let Some(draft) = open_drafts.get(&key) {
                Some(draft.clone())
            } else {
                marklore_core::library::read_text_head(idx_p, TREE_MENU_READ_CAP).ok()
            };
            idx_text.map_or(0, |t| treeops::missing_index_entries(&target.path, idx_p, &t).len())
        } else {
            0
        };
        (found, missing)
    } else {
        (target.index_path.clone(), target.missing_count)
    };
    let has_subpages = if !target.is_dir && !target.is_index && need_subpages {
        note_has_subpages_capped(&target.folder, &target.name, open_drafts)
    } else {
        target.has_subpages
    };
    TreeMenuProbeResult {
        heading,
        mismatch,
        index_path,
        missing_count,
        has_subpages,
    }
}

pub(super) fn read_conflict_disk_on_save_error(
    path: &Path,
    baseline: &str,
    err: &marklore_core::library::SaveNoteError,
) -> Option<String> {
    if !err.is_external_change() {
        return None;
    }
    marklore_core::library::read_text_capped(path)
        .ok()
        .filter(|disk| disk != baseline)
}

fn refresh_folder_contents(shell: &mut Shell, folders: Vec<PathBuf>, cx: &mut Context<Shell>) {
    shell.start_contents.update(cx, |sc, cx| sc.on_disk_changes(false, &folders, &[], cx));
    let changes = [crate::backlinks::LibraryChange::Folders(folders)];
    for tab in &shell.tabs {
        if let Some(ed) = tab.editor() {
            ed.update(cx, |e, cx| e.invalidate_index_from_changes(&changes, cx));
        }
    }
}

/// A create or trash can patch a draft or rewrite a saved index. The latter
/// needs a fresh read even if the watcher has not reported the write yet.
fn apply_parent_index_change(shell: &mut Shell, change: &treeops::ParentIndexChange, cx: &mut Context<Shell>) {
    if let Some(patch) = &change.draft {
        shell.apply_draft_patch(patch, cx);
    }
    if let Some((idx, twins)) = &change.rewritten {
        apply_tree_index_rewrite(shell, idx, None, twins, cx);
    }
}

fn clear_active_task(shell: &mut Shell, clear_save_close: bool) {
    shell.tree_queue.clear_active(clear_save_close);
}

pub(super) fn enqueue_tree_op(this_shell: &mut Shell,
    job: TreeOpJob,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    this_shell.tree_queue.push_back(job);
    pump_tree_op_queue(this_shell, window, cx);
}

pub(super) fn apply_rename_committed(this_shell: &mut Shell,
    plan: &RenamePlan,
    outcome: treeops::OpOutcome,
    reloads: OutcomeReloads,
    origin: Option<IndexRenameOrigin>,
    kind: RenameSuccessKind,
    anchor: Option<crate::history::NavAnchor>,
    ai_err: Option<String>,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> Option<DeferredUndo> {
    let target_path = outcome.target_path.clone();
    let count = outcome.rewritten_count;
    let writes = outcome.undo.as_ref().map_or(&[][..], |u| u.writes.as_slice());
    let written = writes.len();
    let effect = outcome.rename.clone().expect("rename outcome");
    let applied = this_shell.apply_outcome_with_reloads(outcome, reloads, window, cx);
    let live_for = |path: Option<&Path>| {
        let key = treeops::path_key(&path?.to_string_lossy());
        this_shell.tabs.iter().find(|t| treeops::path_key(&t.path.to_string_lossy()) == key)
            .and_then(|t| t.in_memory_text(cx))
    };
    let live_note = live_for(Some(effect.note_path()));
    let live_index = live_for(effect.index_path());
    let applied_index_edits = effect.index_path().and_then(|p| {
        let key = treeops::path_key(&p.to_string_lossy());
        applied.applied_edits.get(&key).map(|(b, e)| (b.as_str(), e.as_slice()))
    });
    let parts = effect.resolve(live_note.as_deref(), live_index.as_deref(), applied_index_edits, origin.is_some());
    let achieved = parts.achieved();
    let recorded_move = applied.recorded_move;
    let move_id = this_shell.tree_queue.last_move_id();
    let (patched, conflicts) = (applied.patched_count, applied.skipped_conflicts);
    let recovery_msg = crate::indexview::format_case_recovery_toast(&plan.case_recovery);

    let updated = |n| t_plural(n, "已更新 {n} 篇笔记", "{n} note updated", "{n} notes updated");
    let msg = match kind {
        RenameSuccessKind::TreeOrIndex { affected_len, update_links } => {
            if let Some(tree) = &mut this_shell.tree {
                tree.reveal(&target_path, cx);
            }
            let to_display = if plan.directory {
                plan.new_name.clone()
            } else {
                treeops::plain_title(&plan.title)
            };
            if let Some(orig) = origin.as_ref().filter(|_| !achieved) {
                let follow = crate::indexview::RenameFollow {
                    old_name: &plan.old_name,
                    new_name: &plan.new_name,
                    entry_title: plan.entry_title.as_deref(),
                    shown: &to_display,
                    target_id: effect.target_id(),
                    index_written: parts.index.ok(),
                    confirmed_entry: effect.confirmed_index_entry(live_index.as_deref(), applied_index_edits),
                    undo_move_id: recorded_move.then_some(move_id),
                };
                this_shell.fail_index_rename(orig.clone(), None, Some(follow), window, cx);
            }
            if let Some(orig) = origin.filter(|_| achieved) {
                let can_focus = this_shell.can_return_index_rename_focus(orig.editor_id, window, cx);
                this_shell.clear_queued_index_title(&orig, cx);
                let folder = marklore_core::paths::strip_verbatim_path(&orig.folder);
                if let Some(ed) = this_shell.tabs.iter().find(|t| t.editor_id() == Some(orig.editor_id)).and_then(|t| t.editor().cloned()) {
                    ed.update(cx, |e, cx| {
                        let same_folder = e.is_index_view()
                            && e.file.parent().is_some_and(|p| {
                                marklore_core::paths::strip_verbatim_path(p) == folder
                            });
                        if same_folder {
                            let now_text = e.written_text();
                            let doc_rev = e.doc_rev();
                            if let Some(ix) = &mut e.index_view {
                                ix.just_undid_rename = None;
                                ix.pending_rename = recorded_move.then_some(
                                    crate::indexview::PendingIndexRename {
                                        move_id,
                                        doc_rev,
                                        text: now_text,
                                        line: orig.focus_line,
                                    },
                                );
                                ix.focus_line_after = Some(orig.focus_line);
                                ix.mark_dirty();
                            }
                            if can_focus {
                                window.focus(&e.focus, cx);
                            }
                            cx.notify();
                        }
                    });
                }
            }
            let total = count + applied.patched_links;
            if parts.moved && !parts.heading.ok() {
                Some(tf!("文件已改名，标题未改为“{to_display}”", to_display => to_display))
            } else if !achieved && !parts.moved && !parts.heading.written() && !parts.index.written() {
                Some(tf!("未改名为“{to_display}”", to_display => to_display))
            } else if update_links && total > 0 {
                Some(tf!("已改名，{total} 篇笔记中的链接已更新", total => total))
            } else if !update_links && affected_len > 0 && recorded_move {
                Some(tf!("已重命名。{affected_len} 篇笔记中的链接仍指向旧名称", affected_len => affected_len))
            } else if parts.moved || patched > 0 {
                Some(tf!("已改名为“{to_display}”", to_display => to_display))
            } else if parts.heading.written() {
                Some(tf!("已将标题改为“{to_display}”", to_display => to_display))
            } else if parts.index.written() || written > 0 {
                Some(t("已更新目录条目").to_string())
            } else {
                None
            }
        }
        RenameSuccessKind::SavedHeading { editor_id } => {
            if let (Some(ed), Some(anchor)) = (
                this_shell.tabs.iter().find(|t| t.editor_id() == Some(editor_id)).and_then(|t| t.editor().cloned()),
                anchor,
            ) {
                ed.update(cx, |e, cx| e.restore_nav_anchor_preserving_folds(&anchor, window, cx));
            }
            this_shell.follow_disk(cx);
            let total = written + patched;
            (parts.moved || total > 0).then(|| updated(total))
        }
    }
    .or_else(|| {
        (conflicts > 0 || !applied.failed.is_empty() || !applied.unchecked.is_empty() || !applied.notices.is_empty())
            .then(|| updated(0))
    });
    let full = msg.map(|m| applied.report(m));
    show_rename_toast(this_shell, full, recovery_msg, ai_err, recorded_move, cx);
    applied.deferred_undo
}

pub(super) fn pump_tree_op_queue(this_shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) {
    if this_shell.tree_queue.active.is_some() {
        return;
    }
    let Some(job) = this_shell.tree_queue.pop_front() else {
        return;
    };

    let drafts = this_shell.collect_open_drafts(cx);
    let backups = crate::backups_dir();
    let last_move_path = crate::last_move_path();
    let excluded = crate::settings::current().search_exclude.clone();
    let ai_store = this_shell.ai_marks.store().clone();
    let ai_roots = this_shell.roots();

    let owner = job.editor_id();
    let task = match job {
        TreeOpJob::SaveNote { editor_id, rename_heading, after, report } => {
            let tab_ed = this_shell
                .index_of(editor_id)
                .filter(|&ix| !this_shell.tabs[ix].untitled)
                .and_then(|ix| Some((ix, this_shell.tabs[ix].editor().cloned()?)));
            let Some((ix, ed)) = tab_ed else {
                this_shell.abort_save_close(matches!(after, SaveAfter::ConfirmClose(_)), after.is_closing(), window, cx);
                if let Some(report) = report {
                    report(SaveOutcome::Failed, window, cx);
                }
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let Some((root, path, baseline, text, anchor)) = ed.update(cx, |e, cx| {
                if matches!(after, SaveAfter::SaveAsClose(..)) {
                    if !e.can_save() { return None; }
                    let text = e.prepare_for_save_as(should_stamp_save_as_target(&e.file), window, cx);
                    Some((e.library_root.clone(), e.file.clone(), e.saved_text().clone(), text, e.nav_anchor(None)))
                } else {
                    e.commit_prop_edit(false, window, cx);
                    e.prepare_for_save(cx)
                }
            }) else {
                let err = "read-only".to_string();
                ed.update(cx, |e, cx| e.apply_save_error(&err, cx));
                match after {
                    SaveAfter::None => {
                        this_shell.show_toast(tf!("保存失败：{}", err), false, cx);
                    }
                    SaveAfter::ConfirmClose(ac) => {
                        this_shell.message = Some(err);
                        this_shell.pending = Some(crate::shell::Confirmation {
                            id: this_shell.tabs[ix].id,
                            after: ac,
                        });
                        cx.notify();
                    }
                    SaveAfter::SaveAsClose(ac, focus) => {
                        this_shell.cancel_save_close(ac.is_some());
                        this_shell.show_toast(tf!("保存失败：{}", err), false, cx);
                        focus.restore(this_shell, editor_id, window, cx);
                    }
                }
                if let Some(report) = report {
                    report(SaveOutcome::Failed, window, cx);
                }
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let (matching_undo, last_move_id_snap) =
                this_shell.tree_queue.matching_draft_undo(&path);
            let closing = after.is_closing();
            this_shell.tree_queue.begin_save(closing);
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let saved = match marklore_core::library::save_note_with_identity_typed(
                            root.as_deref(),
                            &path,
                            &baseline,
                            &text,
                            &backups,
                        ) {
                            Ok(s) => s,
                            Err(err) => {
                                let conflict_disk =
                                    read_conflict_disk_on_save_error(&path, &baseline, &err);
                                return Err((baseline, err.into_message(), conflict_disk));
                            }
                        };
                        let updated_undo = saved.as_ref().and_then(|(_, id)| {
                            update_saved_draft_undo(
                                matching_undo,
                                &path,
                                &text,
                                id.clone(),
                                &backups,
                                &last_move_path,
                            )
                        });
                        Ok((path, baseline, text, saved, updated_undo))
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    #[cfg(all(test, feature = "shot"))]
                    if matches!(&res, Ok((_, _, _, Some(_), _))) {
                        shell.tree_queue.note_writes += 1;
                    }
                    clear_active_task(shell, closing);
                    // The write's own result, told whether or not the tab
                    // is still open.
                    if let Some(report) = report {
                        report(save_report_outcome(&res.as_ref().map(|(_, _, _, s, _)| s.as_ref())), window, cx);
                    }
                    match res {
                        Ok((path, baseline, text, saved_opt, updated_undo)) => {
                            let wrote_disk = saved_opt.is_some();
                            let saved_id = saved_opt.and_then(|(_, id)| id);
                            if let Some(ed) = shell.tabs.iter().find(|t| t.editor_id() == Some(editor_id)).and_then(|t| t.editor().cloned()) {
                                ed.update(cx, |e, cx| {
                                    if matches!(after, SaveAfter::ConfirmClose(_)) {
                                        e.commit_pending_edits(window, cx);
                                    }
                                    e.apply_save_result(
                                        &text,
                                        wrote_disk.then_some(saved_id.clone()),
                                        cx,
                                    );
                                });
                                shell.disk.accept_text(editor_id);
                            }
                            if matches!(after, SaveAfter::ConfirmClose(crate::shell::AfterClose::Window)) {
                                shell.clear_closing_draft(&path, false);
                            }
                            let cur_ix = shell.index_of(editor_id);
                            let draft_unchanged = cur_ix
                                .is_none_or(|ix| shell.tabs[ix].editor().is_some_and(|e| e.read(cx).is_all_in(&text)));
                            if let Some(updated_batch) = updated_undo {
                                shell.tree_queue.update_last_move_if_matching(last_move_id_snap, updated_batch);
                            }
                            let heading_change = rename_heading
                                .then(|| treeops::saved_heading_change(&baseline, &text))
                                .flatten();
                            let defer_window_close = matches!(
                                after,
                                SaveAfter::ConfirmClose(crate::shell::AfterClose::Window)
                            ) && draft_unchanged
                                && heading_change.is_some();
                            if !matches!(after, SaveAfter::SaveAsClose(..))
                                && let Some((heading, previous)) = heading_change
                            {
                                shell.tree_queue.push_front(TreeOpJob::SavedHeadingRename {
                                    editor_id,
                                    fallback_path: path,
                                    expected_source_id: saved_id,
                                    heading,
                                    previous,
                                    anchor,
                                    after_close: defer_window_close.then_some(crate::shell::AfterClose::Window),
                                });
                            }
                            match after {
                                SaveAfter::None => {}
                                SaveAfter::ConfirmClose(ac) => {
                                    shell.dialog_focus.sync(false, &shell.focus, window, cx);
                                    shell.sync_shell_modal_open(None, cx);
                                    finish_after_close(shell, cur_ix, Some(ac), draft_unchanged, defer_window_close, window, cx);
                                }
                                SaveAfter::SaveAsClose(ac, focus) if cur_ix.is_some() => {
                                    finish_save_as(shell, editor_id, focus, cur_ix, ac, draft_unchanged, window, cx);
                                }
                                SaveAfter::SaveAsClose(ac, _) => {
                                    shell.abort_save_close(false, ac.is_some(), window, cx);
                                }
                            }
                        }
                        Err((baseline, err, conflict_disk)) => {
                            if let Some(cur_ix) = shell.index_of(editor_id) && let Some(ed) = shell.tabs[cur_ix].editor().cloned() {
                                let same_baseline = *ed.read(cx).saved_text() == baseline;
                                ed.update(cx, |e, cx| e.apply_save_error(&err, cx));
                                if same_baseline && let Some(disk) = conflict_disk {
                                    shell.disk.conflicts.insert(
                                        editor_id,
                                        crate::extsync::Conflict { disk, hidden: false },
                                    );
                                }
                                match after {
                                    SaveAfter::None => {
                                        shell.show_toast(tf!("保存失败：{}", err), false, cx);
                                        cx.notify();
                                    }
                                    SaveAfter::ConfirmClose(ac) => {
                                        shell.message = Some(err);
                                        shell.pending = Some(crate::shell::Confirmation {
                                            id: shell.tabs[cur_ix].id,
                                            after: ac,
                                        });
                                        shell.sync_shell_modal_open(Some(window), cx);
                                        cx.notify();
                                    }
                                    SaveAfter::SaveAsClose(_, focus) => {
                                        shell.cancel_save_close(closing);
                                        shell.show_toast(
                                            tf!("保存失败：{}", err),
                                            false,
                                            cx,
                                        );
                                        focus.restore(shell, editor_id, window, cx);
                                    }
                                }
                            } else {
                                shell.abort_save_close(matches!(after, SaveAfter::ConfirmClose(_)), closing, window, cx);
                                shell.show_toast(tf!("保存失败：{}", err), false, cx);
                            }
                        }
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::SaveAsOther { editor_id, focus, target, folder, root, text, overwrite_id, after } => {
            let (matching_undo, last_move_id_snap) =
                this_shell.tree_queue.matching_draft_undo(&target);
            let closing = after.is_some();
            this_shell.tree_queue.begin_save(closing);
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let (wrote_disk, saved_id, updated_undo) =
                            write_save_as_other_and_update_undo(
                                root.as_deref(),
                                &target,
                                &text,
                                &backups,
                                overwrite_id.as_ref(),
                                matching_undo,
                                &last_move_path,
                            )?;
                        Ok::<_, String>((target, folder, root, text, wrote_disk, saved_id, updated_undo))
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, closing);
                    match res {
                        Ok((target, folder, root, text, wrote_disk, saved_id, updated_undo)) => {
                            if let Some(updated_batch) = updated_undo {
                                shell.tree_queue.update_last_move_if_matching(last_move_id_snap, updated_batch);
                            }
                            if let Some((cur_ix, draft_unchanged)) = shell.finish_save_as_other(
                                editor_id,
                                target,
                                folder,
                                root,
                                text,
                                wrote_disk,
                                saved_id,
                                after,
                                cx,
                            ) {
                                finish_save_as(shell, editor_id, focus, Some(cur_ix), after, draft_unchanged, window, cx);
                            } else if closing {
                                shell.abort_save_close(false, true, window, cx);
                            }
                            cx.notify();
                        }
                        Err(err) => {
                            shell.cancel_save_close(closing);
                            shell.show_toast(tf!("保存失败：{}", err), false, cx);
                            focus.restore(shell, editor_id, window, cx);
                        }
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::PlanRename { source, identity, moved, typed, shown, mut origin } => {
            let current = moved.path(&source);
            let Some(root) = this_shell.tree_root_for(&current).map(Path::to_owned)
                .filter(|_| !moved.trashed(&source)) else {
                let why = t("未能确认文件所在笔记库，未改名");
                if let Some(orig) = origin {
                    this_shell.fail_index_rename(orig, Some(why), None, window, cx);
                } else {
                    this_shell.show_toast(why, false, cx);
                }
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            if let Some(orig) = &mut origin {
                orig.folder = moved.path(&orig.folder);
                orig.page = moved.path(&orig.page);
            }
            let continue_undo = origin
                .as_ref()
                .and_then(|o| o.undo_move_id)
                .filter(|id| this_shell.tree_queue.last_move_token() == Some(*id))
                .and_then(|_| this_shell.tree_queue.last_move().cloned());
            let plan_origin = origin.as_ref().map(|o| {
                (
                    treeops::IndexOrigin {
                        page: o.page.clone(),
                        scan: o.scan.clone(),
                        entry: o.entry,
                    },
                    o.index_old_name.clone(),
                )
            });
            let roots = this_shell.link_roots(&root);
            let editors = open_editor_paths(this_shell);
            cx.spawn_in(window, async move |this, cx| {
                enum PlanOrCommit {
                    Ask(RenamePlan),
                    Committed(RenamePlan, treeops::OpOutcome, OutcomeReloads, Option<String>),
                    LinksChanged(RenamePlan),
                }
                let (backups_bg, lmp_bg) = (backups.clone(), last_move_path.clone());
                let expected = identity.await;
                let res: Result<PlanOrCommit, treeops::BatchError> = cx
                    .background_executor()
                    .spawn(async move {
                        let scope = LinkScope { roots: &roots, excluded: &excluded };
                        let expected = expected.ok_or_else(|| t("源文件已被修改或替换，请重试"))?;
                        let folder = current.parent().ok_or_else(|| t("无效路径"))?;
                        let name = current.file_name().and_then(|n| n.to_str()).ok_or_else(|| t("无效路径"))?;
                        let plan = match plan_origin {
                            Some((idx_orig, idx_old)) => treeops::plan_index_rename(
                                &root, folder, name, &typed, &drafts, scope, idx_orig, idx_old,
                            )?,
                            None => treeops::plan_library_rename(&root, folder, name, &typed, &drafts, scope)?,
                        };
                        if plan.source_id.as_ref() != Some(&expected) {
                            return Err(t("源文件已被修改或替换，请重试").into());
                        }
                        if !plan.affected.is_empty() {
                            return Ok(PlanOrCommit::Ask(plan));
                        }
                        match treeops::execute_library_rename_continuing(
                            &root,
                            scope,
                            &plan,
                            true,
                            &drafts,
                            &backups_bg,
                            Some(&lmp_bg),
                            continue_undo.as_ref(),
                        )? {
                            treeops::CommitRenameOutcome::Committed(outcome) => {
                                let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &outcome.case_twins, &ai_roots);
                                let reloads = read_outcome_reloads(&outcome, editors, true);
                                Ok(PlanOrCommit::Committed(plan, outcome, reloads, ai_err))
                            }
                            treeops::CommitRenameOutcome::LinksChanged(fresh) => Ok(PlanOrCommit::LinksChanged(fresh)),
                        }
                    })
                    .await;
                let mut deferred_undo = None;
                let _ = this.update_in(cx, |shell, window, cx| {
                    match res {
                        Ok(PlanOrCommit::Ask(plan)) => {
                            if !shell.tree_dialog.is_some() && (origin.is_none() || shell.accepting_input()) {
                                if let Some(msg) = crate::indexview::format_case_recovery_toast(&plan.case_recovery) {
                                    shell.show_toast(msg, false, cx);
                                }
                                shell.open_rename_ask_links(plan, shown, origin, window, cx);
                            } else if let Some(orig) = origin {
                                shell.fail_index_rename(orig, Some(t("当前有其他弹窗，未能确认改名")), None, window, cx);
                            }
                        }
                        Ok(PlanOrCommit::LinksChanged(fresh)) => {
                            if !shell.tree_dialog.is_some() && !fresh.affected.is_empty() && (origin.is_none() || shell.accepting_input()) {
                                shell.show_toast(t("引用链接已变化，请重新确认"), false, cx);
                                shell.open_rename_ask_links(fresh, shown, origin, window, cx);
                            } else if let Some(orig) = origin {
                                shell.fail_index_rename(orig, Some(t("引用链接已变化，未能完成改名")), None, window, cx);
                            }
                        }
                        Ok(PlanOrCommit::Committed(plan, outcome, reloads, ai_err)) => {
                            deferred_undo = apply_rename_committed(shell, 
                                &plan,
                                outcome,
                                reloads,
                                origin,
                                RenameSuccessKind::TreeOrIndex {
                                    affected_len: 0,
                                    update_links: true,
                                },
                                None,
                                ai_err,
                                window,
                                cx,
                            );
                        }
                        Err(e) => {
                            show_batch_error(shell, e, window, cx);
                            if let Some(orig) = origin {
                                shell.fail_index_rename(orig, None, None, window, cx);
                            }
                        }
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, None, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, None, backups, last_move_path, cx).await;
            })
        }
        TreeOpJob::CommitRename { plan, update_links, origin, shown } => {
            let Some(root) = this_shell.tree_root_for(&plan.source).map(Path::to_owned) else {
                if let Some(orig) = origin {
                    this_shell.fail_index_rename(orig, Some(t("未能确认文件所在笔记库，未改名")), None, window, cx);
                }
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let continue_undo = origin
                .as_ref()
                .and_then(|o| o.undo_move_id)
                .filter(|id| this_shell.tree_queue.last_move_token() == Some(*id))
                .and_then(|_| this_shell.tree_queue.last_move().cloned());
            let roots = this_shell.link_roots(&root);
            let affected_len = plan.affected.len();
            let editors = open_editor_paths(this_shell);
            cx.spawn_in(window, async move |this, cx| {
                let (backups_bg, lmp_bg) = (backups.clone(), last_move_path.clone());
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let scope = LinkScope { roots: &roots, excluded: &excluded };
                        let out = treeops::execute_library_rename_continuing(
                            &root,
                            scope,
                            &plan,
                            update_links,
                            &drafts,
                            &backups_bg,
                            Some(&lmp_bg),
                            continue_undo.as_ref(),
                        )?;
                        let (reloads, ai_err) = if let treeops::CommitRenameOutcome::Committed(ref outcome) = out {
                            let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &outcome.case_twins, &ai_roots);
                            (read_outcome_reloads(outcome, editors, true), ai_err)
                        } else {
                            (OutcomeReloads::new(), None)
                        };
                        Ok::<_, treeops::BatchError>((plan, out, reloads, ai_err))
                    })
                    .await;
                let mut deferred_undo = None;
                let _ = this.update_in(cx, |shell, window, cx| {
                    match res {
                        Ok((_plan, treeops::CommitRenameOutcome::LinksChanged(fresh), _, _)) => {
                            if !shell.tree_dialog.is_some() && !fresh.affected.is_empty() && (origin.is_none() || shell.accepting_input()) {
                                shell.show_toast(t("引用链接已变化，请重新确认"), false, cx);
                                shell.open_rename_ask_links(fresh, shown, origin, window, cx);
                            } else if let Some(orig) = origin {
                                shell.fail_index_rename(orig, Some(t("引用链接已变化，未能完成改名")), None, window, cx);
                            } else {
                                shell.show_toast(t("引用链接已变化，请重新确认"), false, cx);
                                cx.notify();
                            }
                        }
                        Ok((plan, treeops::CommitRenameOutcome::Committed(outcome), reloads, ai_err)) => {
                            deferred_undo = apply_rename_committed(shell, 
                                &plan,
                                outcome,
                                reloads,
                                origin,
                                RenameSuccessKind::TreeOrIndex {
                                    affected_len,
                                    update_links,
                                },
                                None,
                                ai_err,
                                window,
                                cx,
                            );
                        }
                        Err(e) => {
                            show_batch_error(shell, e, window, cx);
                            if let Some(orig) = origin {
                                shell.fail_index_rename(orig, None, None, window, cx);
                            }
                        }
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, None, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, None, backups, last_move_path, cx).await;
            })
        }
        TreeOpJob::SavedHeadingRename {
            editor_id,
            fallback_path,
            expected_source_id,
            heading,
            previous,
            anchor,
            after_close,
        } => {
            let path = this_shell
                .tabs
                .iter()
                .find(|t| !t.untitled && t.editor_id() == Some(editor_id))
                .map(|t| t.path.clone())
                .unwrap_or(fallback_path);
            let Some(root) = this_shell
                .library_root_for(&path)
                .or_else(|| path.parent())
                .map(Path::to_owned)
            else {
                finish_tree_op(this_shell, after_close, window, cx);
                return;
            };
            let roots = this_shell.roots();
            this_shell.tree_queue.begin_save(after_close.is_some());
            let editors = open_editor_paths(this_shell);
            cx.spawn_in(window, async move |this, cx| {
                let (backups_bg, lmp_bg) = (backups.clone(), last_move_path.clone());
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let scope = LinkScope { roots: &roots, excluded: &excluded };
                        let out = treeops::execute_saved_heading_rename(
                            &root,
                            &path,
                            &heading,
                            &previous,
                            expected_source_id.as_ref(),
                            scope,
                            !roots.is_empty(),
                            &drafts,
                            &backups_bg,
                            Some(&lmp_bg),
                        )?;
                        let out = out.map(|(plan, outcome)| {
                            let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &outcome.case_twins, &ai_roots);
                            let reloads = read_outcome_reloads(&outcome, editors, false);
                            (plan, outcome, reloads, ai_err)
                        });
                        Ok::<_, treeops::BatchError>(out)
                    })
                    .await;
                let mut deferred_undo = None;
                let _ = this.update_in(cx, |shell, window, cx| {
                    match res {
                        Ok(Some((plan, outcome, reloads, ai_err))) => {
                            deferred_undo = apply_rename_committed(shell, 
                                &plan,
                                outcome,
                                reloads,
                                None,
                                RenameSuccessKind::SavedHeading { editor_id },
                                Some(anchor),
                                ai_err,
                                window,
                                cx,
                            );
                        }
                        Ok(None) => {}
                        Err(e) => show_batch_error(shell, e, window, cx),
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, after_close, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, after_close, backups, last_move_path, cx).await;
            })
        }
        TreeOpJob::CreateEntry { root, folder, typed, is_folder, under } => {
            let cfg = crate::settings::current();
            let template_str = cfg.new_note_properties.then(|| cfg.property_template.clone());
            let template_now = cfg.new_note_properties.then(crate::ctxprops::current_now);
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let tpl = template_str
                            .as_deref()
                            .zip(template_now);
                        treeops::create_entry_with_template(
                            &root,
                            &folder,
                            &typed,
                            is_folder,
                            under.as_deref(),
                            &drafts,
                            &backups,
                            tpl,
                        )
                        .map(|(p, change)| {
                            let twins = treeops::CaseTwins::read([&p]);
                            (folder, p, change, twins)
                        })
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok((folder, created_path, change, twins)) => {
                            apply_parent_index_change(shell, &change, cx);
                            refresh_folder_contents(shell, vec![folder.clone()], cx);
                            // A note open where the create put the new entry (one deleted
                            // outside, its tab kept) saved against what is gone.
                            shell.forget_saved_identity_of(&created_path, &twins, cx);
                            shell.tree_dialog_focus.sync(false, &shell.focus, window, cx);
                            shell.sync_dialog_modal_flag(false, window, cx);
                            if let Some(tree) = &mut shell.tree {
                                tree.refresh_all(cx);
                                if is_folder {
                                    tree.reveal(&created_path, cx);
                                }
                            }
                            if let Some(lib) = shell.library_index.clone() {
                                lib.update(cx, |l, cx| l.on_folders_changed(Some(vec![folder]), cx));
                            }
                            if !is_folder {
                                shell.open(&created_path, crate::editor::OpenDisposition::Default, window, cx);
                            }
                        }
                        Err(msg) => shell.show_toast(msg, false, cx),
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::CreateIndex { root, folder, after } => {
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        treeops::create_index(&root, &folder).and_then(|index_path| {
                            let text = marklore_core::library::read_text_capped(&index_path)
                                .map_err(|e| format!("{}: {e}", marklore_core::paths::display_path(&index_path)))?;
                            Ok((folder, index_path, text))
                        })
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok((folder, index_path, text)) => {
                            refresh_folder_contents(shell, vec![folder.clone()], cx);
                            if !matches!(after, CreateIndexAfter::IndexEdit(_)) {
                                if let Some(tree) = &mut shell.tree {
                                    tree.refresh_all(cx);
                                }
                                if let Some(lib) = shell.library_index.clone() {
                                    let f = folder.clone();
                                    lib.update(cx, |l, cx| l.on_folders_changed(Some(vec![f]), cx));
                                }
                            }
                            match after {
                                CreateIndexAfter::Open => {
                                    shell.open_paths(vec![index_path], window, cx);
                                }
                                CreateIndexAfter::ChildPage(under_name) => {
                                    // A generated page has no hierarchy of its own. Let the
                                    // new index show the parent and the child in that tab.
                                    let generated = shell.tabs.iter().find(|tab| {
                                        tab.is_generated_folder(cx) && marklore_core::backlinks::same_path(&tab.path, &folder)
                                    }).and_then(|tab| tab.editor_id());
                                    if let Some(id) = generated {
                                        upgrade_generated_editor_tab(shell, id, index_path, text, window, cx);
                                    }
                                    shell.open_name_prompt(
                                        NamePromptKind::CreateChildPage { under_name },
                                        folder,
                                        "",
                                        window,
                                        cx,
                                    );
                                }
                                CreateIndexAfter::IndexEdit(request) => {
                                    shell.finish_tree_index(request, window, cx);
                                }
                                CreateIndexAfter::UpgradeEditorToEdit(ed_id) => {
                                    upgrade_generated_editor_tab(
                                        shell,
                                        ed_id,
                                        index_path,
                                        text,
                                        window,
                                        cx,
                                    );
                                }
                            }
                        }
                        Err(e) => shell.show_toast(e, false, cx),
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::OpenPickFolder { target } => {
            let roots = this_shell.roots();
            let src_dir_key = treeops::path_key(&target.folder.to_string_lossy());
            let src_path_str = target.path.to_string_lossy().into_owned();
            let is_dir = target.is_dir;
            cx.spawn_in(window, async move |this, cx| {
                let choices = cx
                    .background_executor()
                    .spawn(async move {
                        let folders = treeops::list_library_folders(&roots, &excluded);
                        folders
                            .into_iter()
                            .filter(|f| {
                                let fk = treeops::path_key(&f.path.to_string_lossy());
                                if fk == src_dir_key {
                                    return false;
                                }
                                if is_dir
                                    && treeops::is_under(&f.path.to_string_lossy(), &src_path_str)
                                {
                                    return false;
                                }
                                true
                            })
                            .collect::<Vec<FolderOption>>()
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    if shell.tree_dialog.is_none() {
                        shell.tree_input.update(cx, |f, cx| {
                            f.set_placeholder(t("筛选文件夹"), cx);
                            f.set_text("", cx);
                        });
                        shell.present_tree_dialog(TreeDialog::PickFolder {
                            source_path: target.path,
                            source_name: target.name,
                            filtered: choices.clone(),
                            all_folders: choices,
                            selected_ix: 0,
                            scroll: ScrollHandle::new(),
                            last_query: String::new(),
                            kb_focus: PickFolderFocus::Input,
                        });
                        shell.sync_dialog_modal_flag(true, window, cx);
                        shell.tree_dialog_focus.sync(true, &shell.focus, window, cx);
                        let fh = shell.tree_input.read(cx).focus_handle(cx);
                        window.focus(&fh, cx);
                        cx.notify();
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::PlanMove { bounds, source_root, source, dest } => {
            let roots = this_shell.link_roots(&source_root);
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let scope = LinkScope { roots: &roots, excluded: &excluded };
                        treeops::plan_library_move(&bounds, &source, &dest, &drafts, scope)
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok(plan) => {
                            let auto = plan.affected_alone.is_empty()
                                && plan.children.is_empty()
                                && plan.children_error.is_none();
                            if auto {
                                shell.finish_move(plan, false, true, window, cx);
                            } else {
                                let to = plan
                                    .to_dir
                                    .file_name()
                                    .unwrap_or(plan.to_dir.as_os_str())
                                    .to_string_lossy();
                                shell.present_tree_dialog(TreeDialog::AskLinks {
                                    kind: AskLinksKind::Move,
                                    title: tf!("把“{name}”移到“{to}”", name => plan.name, to => to),
                                    children: plan.children.clone(),
                                    children_checked: !plan.children.is_empty(),
                                    children_error: plan.children_error.clone(),
                                    affected: plan.affected_alone.clone(),
                                    affected_with: plan.affected_with.clone().unwrap_or_default(),
                                    pending: PendingLinkOp::Move(plan),
                                    kb_focus: AskLinksFocus::Ok,
                                });
                                shell.sync_dialog_modal_flag(true, window, cx);
                                shell.tree_dialog_focus.sync(true, &shell.focus, window, cx);
                                cx.notify();
                            }
                        }
                        Err(e) => {
                            shell.sync_dialog_modal_flag(false, window, cx);
                            shell.show_toast(e, false, cx);
                        }
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::CommitMove { root, plan, with_children, update_links } => {
            let roots = this_shell.link_roots(&root);
            let editors = open_editor_paths(this_shell);
            let to_name = plan
                .to_dir
                .file_name()
                .unwrap_or(plan.to_dir.as_os_str())
                .to_string_lossy()
                .into_owned();
            cx.spawn_in(window, async move |this, cx| {
                let (backups_bg, lmp_bg) = (backups.clone(), last_move_path.clone());
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let scope = LinkScope { roots: &roots, excluded: &excluded };
                        let outcome = treeops::execute_library_move_with_undo(
                            scope,
                            &plan,
                            with_children,
                            update_links,
                            &drafts,
                            &backups_bg,
                            Some(&lmp_bg),
                        )?;
                        let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &outcome.case_twins, &ai_roots);
                        let reloads = read_outcome_reloads(&outcome, editors, true);
                        Ok::<_, treeops::BatchError>((outcome, reloads, ai_err))
                    })
                    .await;
                let mut deferred_undo = None;
                let _ = this.update_in(cx, |shell, window, cx| {
                    match res {
                        Ok((outcome, reloads, ai_err)) => {
                            let count = outcome.rewritten_count;
                            let applied = shell.apply_outcome_with_reloads(
                                outcome,
                                reloads,
                                window,
                                cx,
                            );
                            let total = count + applied.patched_links;
                            let msg = if update_links && total > 0 {
                                tf!("已移到“{to_name}”，{total} 篇笔记中的链接已更新", to_name => to_name, total => total)
                            } else {
                                tf!("已移到“{to_name}”", to_name => to_name)
                            };
                            shell.show_toast(with_ai_err(applied.report(msg), ai_err.as_deref()), true, cx);
                            deferred_undo = applied.deferred_undo;
                        }
                        Err(e) => show_batch_error(shell, e, window, cx),
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, None, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, None, backups, last_move_path, cx).await;
            })
        }
        TreeOpJob::EditTreeIndex { root, request } => {
            let (Some(folder), Some(name)) = (
                request.source.parent().map(Path::to_path_buf),
                request.source.file_name().map(|n| n.to_string_lossy().into_owned()),
            ) else {
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let edit = request.edit.clone();
            let source = request.source.clone();
            let keep_focus = request.keep_focus;
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        treeops::edit_tree_index(&root, &folder, &name, &edit, &drafts, &backups)
                            .map(|idx| {
                                let twins = treeops::CaseTwins::read(idx.iter().map(|(path, _)| path));
                                (folder, idx, twins)
                            })
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok((folder, Some((index, text)), twins)) => {
                            apply_tree_index_rewrite(shell, &index, text, &twins, cx);
                            if let Some(tree) = &mut shell.tree {
                                if keep_focus {
                                    tree.focus_after_index_edit(source, window, cx);
                                }
                                tree.relist(Some(vec![folder]), cx);
                            }
                        }
                        Ok((folder, None, _)) => {
                            let message = match request.edit {
                                treeops::IndexEdit::Indent => Some(t("上面没有可作为上级的笔记")),
                                treeops::IndexEdit::Outdent => Some(t("已在最上一层")),
                                _ => None,
                            };
                            if let Some(message) = message {
                                shell.show_toast(message, false, cx);
                            }
                            if let Some(tree) = &mut shell.tree {
                                if keep_focus {
                                    tree.focus_after_index_edit(source, window, cx);
                                }
                                tree.relist(Some(vec![folder]), cx);
                            }
                        }
                        Err(e) => shell.show_toast(e, false, cx),
                    }
                    cx.notify();
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::TrashEntry { root, target_path } => {
            cx.spawn_in(window, async move |this, cx| {
                let (target_path, twins) = cx
                    .background_executor()
                    .spawn(async move {
                        let twins = treeops::CaseTwins::read_present([&target_path]);
                        (target_path, twins)
                    })
                    .await;
                let moving = this.update_in(cx, |shell, window, cx| {
                    let target = target_path.to_string_lossy();
                    // Typed since the question was answered.
                    let kept = shell.changes_keep_from_trash(|note| twins.under(&note.to_string_lossy(), &target), cx);
                    if kept {
                        clear_active_task(shell, false);
                        pump_tree_op_queue(shell, window, cx);
                    }
                    !kept
                });
                if !moving.unwrap_or(false) {
                    return;
                }
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let patch = treeops::trash_entry(&root, &target_path, &drafts, &backups)?;
                        let ai_err = sync_ai_trash(&ai_store, &target_path, &twins);
                        Ok::<_, String>((target_path, patch, twins, ai_err))
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok((target_path, patch, twins, ai_err)) => {
                            apply_parent_index_change(shell, &patch, cx);
                            if let Some(folder) = target_path.parent() {
                                refresh_folder_contents(shell, vec![folder.to_owned()], cx);
                            }
                            // Before the queue moves on: nothing queued writes into a
                            // replacement at the trashed path.
                            shell.tree_queue.mark_trashed_in_queue(&target_path, &twins);
                            shell.recent_trashed(&target_path, &twins, cx);
                            shell.close_trashed_tabs(&target_path, &twins, window, cx);
                            shell.refresh_ai_marks(window, cx);
                            if let Some(tree) = &mut shell.tree {
                                tree.relist(None, cx);
                            }
                            if let Some(lib) = shell.library_index.clone()
                                && let Some(parent) = target_path.parent()
                            {
                                let p = parent.to_path_buf();
                                lib.update(cx, |l, cx| {
                                    l.on_entry_removed(&target_path, cx);
                                    l.on_folders_changed(Some(vec![p]), cx);
                                });
                            }
                            if let Some(err) = ai_err {
                                shell.show_toast(err, false, cx);
                            }
                        }
                        Err(e) => shell.show_toast(e, false, cx),
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::OpenUnify { root, folder, only, note_title } => {
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        treeops::plan_unify(&root, &folder, false, only.as_deref(), &drafts)
                            .map(|plan| (folder, only, plan))
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok((folder, only, plan)) => {
                            if shell.tree_dialog.is_none() {
                                let folder_name = folder
                                    .file_name()
                                    .unwrap_or(folder.as_os_str())
                                    .to_string_lossy()
                                    .into_owned();
                                let kb_focus = AskUnifyFocus::initial(!plan.notes.is_empty());
                                shell.present_tree_dialog(TreeDialog::AskUnify {
                                    folder,
                                    folder_name,
                                    only,
                                    note_title,
                                    deep: false,
                                    plan,
                                    scroll: ScrollHandle::new(),
                                    kb_focus,
                                });
                                shell.sync_dialog_modal_flag(true, window, cx);
                                shell.tree_dialog_focus.sync(true, &shell.focus, window, cx);
                                cx.notify();
                            }
                        }
                        Err(e) => shell.show_toast(e, false, cx),
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::ToggleUnifyDeep { root, folder, next_deep } => {
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { treeops::plan_unify(&root, &folder, next_deep, None, &drafts) })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok(next_plan) => {
                            if let Some(TreeDialog::AskUnify {
                                only,
                                deep,
                                plan,
                                kb_focus,
                                ..
                            }) = &mut shell.tree_dialog
                                && only.is_none()
                            {
                                *deep = next_deep;
                                *plan = next_plan;
                                *kb_focus = kb_focus.clamp(true, !plan.notes.is_empty());
                                cx.notify();
                            }
                        }
                        Err(e) => shell.show_toast(e, false, cx),
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::ExecuteUnify { root, folder, deep, only, expect_key } => {
            let editors = open_editor_paths(this_shell);
            cx.spawn_in(window, async move |this, cx| {
                let (backups_bg, lmp_bg) = (backups.clone(), last_move_path.clone());
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let (outcome, changed) = treeops::execute_unify_with_undo(
                            &root,
                            &folder,
                            deep,
                            only.as_deref(),
                            Some(&expect_key),
                            &drafts,
                            &backups_bg,
                            Some(&lmp_bg),
                        )?;
                        let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &outcome.case_twins, &ai_roots);
                        let reloads = read_outcome_reloads(&outcome, editors, true);
                        Ok::<_, treeops::BatchError>((outcome, reloads, changed, ai_err))
                    })
                    .await;
                let mut deferred_undo = None;
                let _ = this.update_in(cx, |shell, window, cx| {
                    match res {
                        Ok((outcome, reloads, changed, ai_err)) => {
                            let count = outcome.rewritten_count;
                            let moved = outcome.moves.len();
                            let applied =
                                shell.apply_outcome_with_reloads(outcome, reloads, window, cx);
                            let msg = applied.unify_report(changed, moved, count);
                            shell.show_toast(with_ai_err(msg, ai_err.as_deref()), applied.recorded_move, cx);
                            deferred_undo = applied.deferred_undo;
                        }
                        Err(e) => show_batch_error(shell, e, window, cx),
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, None, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, None, backups, last_move_path, cx).await;
            })
        }
        TreeOpJob::StartRepairIndex { folder } => {
            cx.spawn_in(window, async move |this, cx| {
                enum StartRepairOut {
                    NoIndex,
                    Clean,
                    One(PathBuf, String, treeops::MissingIndexEntry),
                    Many(PathBuf, String, Vec<treeops::MissingIndexEntry>),
                }
                let res: Result<StartRepairOut, String> = cx
                    .background_executor()
                    .spawn(async move {
                        let Some(index_file) = treeops::find_index_file(&folder) else {
                            return Ok(StartRepairOut::NoIndex);
                        };
                        let idx_key = treeops::path_key(&index_file.to_string_lossy());
                        let index_text = match drafts.get(&idx_key).cloned() {
                            Some(t) => t,
                            None => marklore_core::library::read_text_capped(&index_file).map_err(|e| e.to_string())?,
                        };
                        let issues =
                            treeops::missing_index_entries(&folder, &index_file, &index_text);
                        if issues.is_empty() {
                            Ok(StartRepairOut::Clean)
                        } else if issues.len() == 1 {
                            let entry = issues.into_iter().next().unwrap();
                            Ok(StartRepairOut::One(index_file, index_text, entry))
                        } else {
                            Ok(StartRepairOut::Many(index_file, index_text, issues))
                        }
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok(StartRepairOut::NoIndex) => {
                            shell.show_toast(t("这个文件夹没有目录文件"), false, cx);
                        }
                        Ok(StartRepairOut::Clean) => {
                            shell.show_toast(t("目录中的条目都存在"), false, cx);
                        }
                        Ok(StartRepairOut::One(index_file, index_text, entry)) => {
                            shell.open_index_repair_entry(
                                index_file,
                                index_text,
                                entry,
                                window,
                                cx,
                            );
                        }
                        Ok(StartRepairOut::Many(index_file, index_text, issues)) => {
                            let kb_focus = PickIndexIssueFocus::initial(!issues.is_empty());
                            shell.present_tree_dialog(TreeDialog::PickIndexIssue {
                                index_file,
                                index_text,
                                issues,
                                selected_ix: 0,
                                scroll: ScrollHandle::new(),
                                kb_focus,
                            });
                            shell.sync_dialog_modal_flag(true, window, cx);
                            shell.tree_dialog_focus.sync(true, &shell.focus, window, cx);
                            cx.notify();
                        }
                        Err(e) => shell.show_toast(e, false, cx),
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::OpenIndexRepairEntry { own_root, index_file, index_text, entry } => {
            let mut roots = this_shell.roots();
            if !roots.iter().any(|p| p == &own_root) {
                roots.push(own_root);
            }
            cx.spawn_in(window, async move |this, cx| {
                let (candidates, parent_dir_missing_target) = cx
                    .background_executor()
                    .spawn(async move {
                        let mut seen = std::collections::HashSet::new();
                        let candidates = roots
                            .iter()
                            .flat_map(|root| {
                                treeops::index_repair_candidates(
                                    root,
                                    &index_file,
                                    &index_text,
                                    &entry.target,
                                )
                            })
                            .filter(|c| {
                                !marklore_core::excluded::is_excluded_path(&excluded, &c.path)
                                    && seen.insert(marklore_core::backlinks::path_key(&c.path))
                            })
                            .take(30)
                            .collect::<Vec<_>>();
                        let ok_parent = entry.target.parent().is_some_and(|p| p.is_dir())
                            && std::fs::symlink_metadata(&entry.target).is_err();
                        (candidates, (index_file, entry, ok_parent))
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    let (index_file, entry, ok_parent) = parent_dir_missing_target;
                    let rel = entry
                        .href
                        .split(['#', '?'])
                        .next()
                        .unwrap_or(&entry.href)
                        .to_string();
                    let creatable = treeops::is_markdown_path(&entry.name)
                        && ok_parent
                        && entry
                            .target
                            .parent()
                            .is_some_and(|p| shell.tree_root_for(p).is_some());
                    let kb_focus = AskIndexRepairFocus::initial(creatable, !candidates.is_empty());
                    shell.present_tree_dialog(TreeDialog::AskIndexRepair {
                        index_file,
                        entry,
                        rel,
                        candidates,
                        creatable,
                        selected_ix: 0,
                        scroll: ScrollHandle::new(),
                        kb_focus,
                    });
                    shell.sync_dialog_modal_flag(true, window, cx);
                    shell.tree_dialog_focus.sync(true, &shell.focus, window, cx);
                    cx.notify();
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::IndexRepair { roots, index_file, href, action } => {
            let is_create = matches!(action, treeops::IndexRepairAction::Create);
            let editors = open_editor_paths(this_shell);
            cx.spawn_in(window, async move |this, cx| {
                let (backups_bg, lmp_bg) = (backups.clone(), last_move_path.clone());
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let (outcome, message) = treeops::apply_index_repair(
                            &roots,
                            &index_file,
                            &href,
                            &action,
                            &drafts,
                            &backups_bg,
                            Some(&lmp_bg),
                        )?;
                        let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &outcome.case_twins, &ai_roots);
                        let reloads = read_outcome_reloads(&outcome, editors, true);
                        Ok::<_, String>((outcome, reloads, message, ai_err))
                    })
                    .await;
                let mut deferred_undo = None;
                let _ = this.update_in(cx, |shell, window, cx| {
                    match res {
                        Ok((outcome, reloads, message, ai_err)) => {
                            let has_undo = outcome.undo.is_some();
                            let had_changes = is_create
                                || outcome.rewritten_count > 0
                                || !outcome.draft_patches.is_empty();
                            let applied =
                                shell.apply_outcome_with_reloads(outcome, reloads, window, cx);
                            deferred_undo = applied.deferred_undo;
                            if had_changes {
                                shell.show_toast(
                                    with_ai_err(
                                        with_conflicts(message, applied.skipped_conflicts),
                                        ai_err.as_deref(),
                                    ),
                                    has_undo,
                                    cx,
                                );
                            } else if let Some(err) = ai_err {
                                shell.show_toast(err, false, cx);
                            }
                        }
                        Err(e) => shell.show_toast(e, false, cx),
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, None, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, None, backups, last_move_path, cx).await;
            })
        }
        TreeOpJob::BacklinkRepair {
            editor_id,
            note_path,
            href,
            target,
            action,
            message,
        } => {
            enum BacklinkRepairOutcome {
                Rewritten {
                    batch: treeops::UndoBatch,
                    disk_text: Option<String>,
                    before_text: Option<String>,
                },
                Created {
                    batch: treeops::UndoBatch,
                    target: PathBuf,
                    body: String,
                },
                Unchanged,
            }
            let roots = this_shell.roots();
            cx.spawn_in(window, async move |this, cx| {
                let np = note_path.clone();
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        if matches!(action, marklore_core::backlinks::RepairAction::Create) {
                            let (body, batch) = marklore_core::backlinks::repair_create_note_with_undo(
                                &note_path,
                                &target,
                                &roots,
                            )?;
                            let _ = batch.save(&last_move_path);
                            return Ok::<_, String>(BacklinkRepairOutcome::Created {
                                batch,
                                target,
                                body,
                            });
                        }
                        let mut refused = None;
                        let written = treeops::rewrite_note_links(&note_path, &backups, |text| {
                            marklore_core::backlinks::repair_apply_text(
                                text, &note_path, &href, &action,
                            )
                            .map_err(|e| refused = Some(e))
                            .ok()
                            .filter(|rw| rw.count > 0)
                            .map(|rw| rw.text)
                        })?;
                        let Some(write) = written else {
                            return refused.map_or(Ok(BacklinkRepairOutcome::Unchanged), Err);
                        };
                        let disk_text = marklore_core::library::read_text_capped(&note_path).ok();
                        let before_text = repair_base(
                            marklore_core::library::read_text_capped(&write.backup).ok(),
                            &write.after,
                            disk_text.as_deref(),
                        );
                        let batch = treeops::UndoBatch::repair(&note_path, &target, write);
                        let _ = batch.save(&last_move_path);
                        Ok::<_, String>(BacklinkRepairOutcome::Rewritten {
                            batch,
                            disk_text,
                            before_text,
                        })
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok(BacklinkRepairOutcome::Rewritten { batch, disk_text, before_text }) => {
                            apply_backlink_rewrite(shell, editor_id, &np, batch, disk_text, before_text, message, cx);
                        }
                        Ok(BacklinkRepairOutcome::Created { batch, target, body }) => {
                            if let Some(lib) = &shell.library_index {
                                lib.update(cx, |l, cx| l.on_file_created(&target, &body, cx));
                            }
                            if let Some(tree) = shell.tree.as_mut() {
                                tree.refresh_parent(&target, cx);
                            }
                            if let Some(ed) = shell.tabs.iter().find(|t| t.editor_id() == Some(editor_id)).and_then(|t| t.editor().cloned()) {
                                let msg = message.clone();
                                ed.update(cx, |e, cx| {
                                    e.invalidate_backlinks();
                                    e.status = msg;
                                    cx.notify();
                                });
                            }
                            shell.tree_queue.record_move(batch);
                            shell.show_toast(message, true, cx);
                        }
                        Ok(BacklinkRepairOutcome::Unchanged) => {}
                        Err(e) => {
                            let err_msg = e.clone();
                            if let Some(ed) = shell.tabs.iter().find(|t| t.editor_id() == Some(editor_id)).and_then(|t| t.editor()) {
                                ed.update(cx, |ed, cx| {
                                    ed.status = err_msg;
                                    cx.notify();
                                });
                            }
                            shell.show_toast(e, false, cx);
                        }
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::UndoLastMove { move_id, index_origin } => {
            let Some(mut batch) = this_shell.tree_queue.take_last_move(move_id) else {
                this_shell.show_toast(t("这次操作已无法撤销"), false, cx);
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let editors = open_editor_paths(this_shell);
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        match treeops::undo_last_move_recoverable(&mut batch, &drafts, &backups) {
                            Ok((outcome, skipped)) => {
                                let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &outcome.case_twins, &ai_roots);
                                if let Err(e) = treeops::UndoBatch::forget(&last_move_path) {
                                    crate::log(&format!("undone move still kept: {e}"));
                                }
                                let reloads = read_outcome_reloads(&outcome, editors, true);
                                Ok((outcome, reloads, skipped, ai_err))
                            }
                            Err(e) => {
                                if let Err(save_err) = batch.save(&last_move_path) {
                                    crate::log(&format!("last move not kept: {save_err}"));
                                }
                                Err((batch, e))
                            }
                        }
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok((outcome, reloads, skipped, ai_err)) => {
                            shell.tree_queue.bump_move_id();
                            let applied =
                                shell.apply_outcome_with_reloads(outcome, reloads, window, cx);
                            if let Some((ed_id, pending)) = index_origin
                                && let Some(ed) =
                                    shell.tabs.iter().find(|t| t.editor_id() == Some(ed_id)).and_then(|t| t.editor().cloned())
                            {
                                let can_focus = shell.can_return_index_rename_focus(ed_id, window, cx);
                                ed.update(cx, |e, cx| {
                                    let now_rev = e.doc_rev();
                                    let now_text = e.written_text();
                                    if let Some(ix) = &mut e.index_view {
                                        ix.just_undid_rename =
                                            Some(crate::indexview::JustUndidIndexRename {
                                                doc_rev: now_rev,
                                                text: now_text,
                                            });
                                        ix.focus_line_after = Some(pending.line);
                                        ix.mark_dirty();
                                    }
                                    if can_focus {
                                        window.focus(&e.focus, cx);
                                    }
                                    cx.notify();
                                });
                            }
                            let msg = if skipped.is_empty() {
                                t("已撤销上次改名/移动").to_string()
                            } else {
                                tf!(
                                    "已撤销上次改名/移动；{} 个文件之后又有修改，未还原：{}",
                                    skipped.len(),
                                    skipped.join(", ")
                                )
                            };
                            shell.show_toast(with_ai_err(applied.report(msg), ai_err.as_deref()), false, cx);
                        }
                        Err((batch, e)) => {
                            shell.remap_after_rollback(&e, window, cx);
                            shell.tree_queue.restore_last_move(batch);
                            if let Some((ed_id, pending)) = index_origin
                                && let Some(ed) =
                                    shell.tabs.iter().find(|t| t.editor_id() == Some(ed_id)).and_then(|t| t.editor())
                            {
                                ed.update(cx, |e, _| {
                                    if let Some(ix) = &mut e.index_view
                                        && ix.pending_rename.is_none()
                                    {
                                        ix.pending_rename = Some(pending);
                                    }
                                });
                            }
                            shell.show_toast(e.to_string(), false, cx);
                        }
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::RecoverCaseTemps { folders } => {
            cx.spawn_in(window, async move |this, cx| {
                let (report, restored_folders) = cx
                    .background_executor()
                    .spawn(async move { TreeOpJob::recover_case_temps_batch(&folders) })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    if !restored_folders.is_empty() {
                        if let Some(tree) = &mut shell.tree {
                            tree.relist(Some(restored_folders.clone()), cx);
                        }
                        if let Some(lib) = shell.library_index.clone() {
                            lib.update(cx, |l, cx| {
                                l.on_folders_changed(Some(restored_folders.clone()), cx);
                            });
                        }
                        refresh_folder_contents(shell, restored_folders, cx);
                    }
                    if let Some(msg) = crate::indexview::format_case_recovery_toast(&report) {
                        shell.show_toast(msg, false, cx);
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::IndexPageEffect { editor, mut moved, write } => {
            moved.set_roots(ai_roots);
            cx.spawn_in(window, async move |this, cx| {
                let IndexWritten { apply, unlinked, changed } =
                    cx.background_executor().spawn(async move { write(&moved) }).await;
                let editor_id = editor.entity_id();
                let open = this
                    .read_with(cx, |shell, _| shell.index_of(editor_id).is_some())
                    .unwrap_or(false);
                if open {
                    // Outside Shell's lease: the apply may call the editor's
                    // Shell callbacks (`on_library_created`).
                    let _ = editor.update(cx, |e, cx| apply(e, cx));
                }
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    // Whether or not the editor was still open to hear of it.
                    if let Some(path) = &changed {
                        shell.forget_saved_identities_under(path, cx);
                    }
                    if let Some(msg) = not_linked_notice(open, unlinked) {
                        shell.show_toast(msg, false, cx);
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::ImportAssets { editor, note, start } => {
            let open = this_shell.index_of(editor.entity_id()).is_some();
            let Some(write) = editor.upgrade().map(|ed| start(ed.read(cx), note, open)) else {
                // Its editor is gone: nothing to copy for.
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            cx.spawn_in(window, async move |this, cx| {
                let apply = cx.background_executor().spawn(async move { write() }).await;
                let _ = editor.update(cx, |e, cx| apply(e, cx));
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::AiAcceptEdit { editor_id, write } => {
            cx.spawn_in(window, async move |this, cx| {
                let apply = cx.background_executor().spawn(async move { write() }).await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    if let Some(report) = apply(shell, window, cx) {
                        // Pumped below in this same update: the save reads
                        // the editor before anything else can change it, and
                        // reports its own result to the review decision.
                        shell.tree_queue.push_front(TreeOpJob::SaveNote {
                            editor_id,
                            rename_heading: false,
                            after: SaveAfter::None,
                            report: Some(report),
                        });
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
        TreeOpJob::AiWrite { write } => {
            cx.spawn_in(window, async move |this, cx| {
                let apply = cx.background_executor().spawn(async move { write(ai_roots) }).await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    apply(shell, window, cx);
                    pump_tree_op_queue(shell, window, cx);
                });
            })
        }
    };
    this_shell.tree_queue.active = Some(Active::Running { owner, _task: task });
}

pub(super) fn finish_tree_op(this_shell: &mut Shell,
    after_close: Option<crate::shell::AfterClose>,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    clear_active_task(this_shell, after_close.is_some());
    if matches!(after_close, Some(crate::shell::AfterClose::Window)) {
        this_shell.finish_close_window(window, cx);
    }
    pump_tree_op_queue(this_shell, window, cx);
}

fn finish_save_as(
    shell: &mut Shell,
    id: gpui::EntityId,
    focus: crate::appshell::SaveAsFocus,
    ix: Option<usize>,
    after: Option<crate::shell::AfterClose>,
    unchanged: bool,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    if after.is_some() && unchanged {
        finish_after_close(shell, ix, after, true, false, window, cx);
    } else {
        shell.cancel_save_close(after.is_some());
        focus.restore(shell, id, window, cx);
    }
}

pub(super) fn finish_after_close(this_shell: &mut Shell,
    cur_ix: Option<usize>,
    after: Option<crate::shell::AfterClose>,
    draft_unchanged: bool,
    defer_window_close: bool,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    let Some(after) = after else { return this_shell.restore_focus(window, cx) };
    if !draft_unchanged {
        this_shell.cancel_save_close(true);
        return this_shell.restore_focus(window, cx);
    }
    if let Some(ix) = cur_ix {
        this_shell.remove(ix, window, cx);
    }
    match after {
        crate::shell::AfterClose::Tab => this_shell.continue_batch_close(window, cx),
        crate::shell::AfterClose::Window => {
            if !defer_window_close { this_shell.finish_close_window(window, cx); }
        }
    }
}

pub(crate) fn open_create_index_for_editor(
    this_shell: &mut Shell,
    folder: PathBuf,
    editor_id: gpui::EntityId,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    if let Some(existing) = treeops::find_index_file(&folder) {
        match marklore_core::library::read_text_capped(&existing) {
            Ok(text) => {
                upgrade_generated_editor_tab(this_shell, editor_id, existing, text, window, cx);
            }
            Err(e) => this_shell.show_toast(format!("{}: {e}", marklore_core::paths::display_path(&existing)), false, cx),
        }
        return;
    }
    if this_shell.tree_dialog.is_some() {
        return;
    }
    let folder_name = folder
        .file_name()
        .unwrap_or(folder.as_os_str())
        .to_string_lossy()
        .into_owned();
    this_shell.present_tree_dialog(TreeDialog::AskCreateIndex {
        folder,
        folder_name,
        under_name: String::new(),
        after: None,
        upgrade_editor: Some(editor_id),
    });
    this_shell.sync_dialog_modal_flag(true, window, cx);
    this_shell.tree_dialog_focus.sync(true, &this_shell.focus, window, cx);
    cx.notify();
}

pub(crate) fn upgrade_generated_editor_tab(
    this_shell: &mut Shell,
    editor_id: gpui::EntityId,
    index_path: PathBuf,
    text: String,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    if let Some(cur_ix) = this_shell.index_of(editor_id)
        && let Some(ed) = this_shell.tabs[cur_ix].editor().cloned()
    {
        let lib_root = this_shell
            .library_root_for(&index_path)
            .map(Path::to_owned)
            .or_else(|| this_shell.tree_root_for(&index_path).map(Path::to_owned));
        let was_shown = this_shell.tabs[cur_ix].nav_target(cx);
        this_shell.tabs[cur_ix].path = index_path.clone();
        this_shell.tabs[cur_ix].dirty = false;
        this_shell.tabs[cur_ix].untitled = false;
        this_shell.tabs[cur_ix].invalidate_index_heading();
        ed.update(cx, |e, cx| {
            e.upgrade_generated_to_index_file(
                index_path.clone(),
                text.clone(),
                lib_root.clone(),
                window,
                cx,
            );
        });
        this_shell.follow_new_target(cur_ix, was_shown, cx);
        this_shell.tabs[cur_ix].sync_index_heading(cx);
        if let Some(lib) = this_shell.library_index.clone().filter(|_| lib_root.is_some()) {
            lib.update(cx, |l, cx| l.on_file_created(&index_path, &text, cx));
        }
        this_shell.follow_active_tree(cx);
        if let Some(tree) = this_shell.tree.as_mut() {
            tree.reveal(&index_path, cx);
        }
        this_shell.follow_disk(cx);
        this_shell.recent_add(&index_path, cx);
        this_shell.schedule_session_save(cx);
        if this_shell.active == Some(cur_ix) {
            let focus = ed.read(cx).focus.clone();
            window.focus(&focus, cx);
        }
        cx.notify();
        return;
    }
    this_shell.open_paths(vec![index_path.clone()], window, cx);
    if let Some(ed) = this_shell.editor().cloned()
        && ed.read(cx).file == index_path
    {
        ed.update(cx, |e, cx| {
            e.set_mode(crate::modes::Mode::Edit, window, cx);
        });
    }
}
