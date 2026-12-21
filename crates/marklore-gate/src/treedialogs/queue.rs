use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{Context, Focusable, Window};
use marklore_core::i18n::{t, t_plural, tf};
use marklore_core::treeops::{self, FolderOption, LinkScope, MovePlan, RenamePlan};

use crate::shell::Shell;

use super::*;

pub(crate) struct TreeWriteQueue {
    queue: std::collections::VecDeque<TreeOpJob>,
    active: Option<gpui::Task<()>>,
    active_save_close: bool,
    last_move: Option<treeops::UndoBatch>,
    last_move_id: u64,
}

impl TreeWriteQueue {
    // Live once shell.rs replaces its 5 queue fields with `tree_queue: TreeWriteQueue`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(last_move: Option<treeops::UndoBatch>) -> Self {
        Self {
            queue: std::collections::VecDeque::new(),
            active: None,
            active_save_close: false,
            last_move,
            last_move_id: 0,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_busy(&self) -> bool {
        self.active.is_some() || !self.queue.is_empty()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_save_close(&self) -> bool {
        self.active_save_close || self.queue.iter().any(TreeOpJob::is_save_close)
    }

    pub(crate) fn set_active_save_close(&mut self, closing: bool) {
        self.active_save_close = closing;
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn last_move(&self) -> Option<&treeops::UndoBatch> {
        self.last_move.as_ref()
    }

    pub(crate) fn last_move_mut(&mut self) -> Option<&mut treeops::UndoBatch> {
        self.last_move.as_mut()
    }

    pub(crate) fn last_move_id(&self) -> u64 {
        self.last_move_id
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn last_move_token(&self) -> Option<u64> {
        self.last_move.is_some().then_some(self.last_move_id)
    }

    pub(crate) fn has_last_move(&self) -> bool {
        self.last_move.is_some()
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

    pub(crate) fn set_active(&mut self, task: gpui::Task<()>) {
        self.active = Some(task);
    }

    pub(crate) fn clear_active(&mut self, clear_save_close: bool) {
        self.active = None;
        if clear_save_close {
            self.active_save_close = false;
        }
    }

    pub(crate) fn record_move(&mut self, batch: treeops::UndoBatch) -> u64 {
        self.last_move = Some(batch);
        self.last_move_id = self.last_move_id.wrapping_add(1);
        self.last_move_id
    }

    pub(crate) fn take_last_move(&mut self) -> Option<treeops::UndoBatch> {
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
}

/// Temporary adapter while `shell.rs` still holds the 5 raw queue fields
/// (frozen for a parallel branch). Once `shell.rs` replaces them with
/// `pub(crate) tree_queue: TreeWriteQueue`, this collapses to `&mut shell.tree_queue`.
impl TreeWriteQueue {
    /// A confirmed move was applied: queued image inserts now copy for the
    /// note where it moved (their tab follows the same move), and queued
    /// index page writes find their paths where it left them.
    pub(crate) fn remap_queued_paths(&mut self, moves: &[(String, String)], twins: &treeops::CaseTwins) {
        for job in self.queue.iter_mut() {
            match job {
                TreeOpJob::ImportAssets { note, .. } => {
                    *note = PathBuf::from(twins.moved_path(&note.to_string_lossy(), moves));
                }
                TreeOpJob::IndexPageEffect { moved, .. } => moved.push(moves, twins),
                _ => {}
            }
        }
    }

    /// An entry went to the recycle bin: queued index page writes refuse
    /// anything they were asked to write inside it, even where a replacement
    /// now has the same path.
    pub(crate) fn mark_trashed_in_queue(&mut self, path: &Path, twins: &treeops::CaseTwins) {
        for job in self.queue.iter_mut() {
            if let TreeOpJob::IndexPageEffect { moved, .. } = job {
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
    with_tree_queue(shell, |q| q.remap_queued_paths(moves, twins));
    for ed in shell.tabs.iter().filter_map(|t| t.editor()) {
        ed.update(cx, |ed, _| ed.remap_image_jobs(moves));
    }
}

/// Where the tree stands for a queued index page write in its turn: the
/// confirmed moves and recycle-bin trashes applied while it waited (oldest
/// first) and the library roots when it starts. The write reads the paths
/// it was asked for through `path`, refuses those `trashed` names, and
/// checks its target against `root_for`.
#[derive(Default, Clone, Debug)]
pub(crate) struct MovedSince {
    changes: Vec<TreeChange>,
    roots: Option<Vec<PathBuf>>,
}

#[derive(Clone, Debug)]
enum TreeChange {
    Moved(Vec<(String, String)>, treeops::CaseTwins),
    Trashed(PathBuf, treeops::CaseTwins),
}

impl MovedSince {
    pub(crate) fn push(&mut self, moves: &[(String, String)], twins: &treeops::CaseTwins) {
        if !moves.is_empty() {
            self.changes.push(TreeChange::Moved(moves.to_vec(), twins.clone()));
        }
    }

    pub(crate) fn push_trashed(&mut self, path: &Path, twins: &treeops::CaseTwins) {
        self.changes.push(TreeChange::Trashed(path.to_path_buf(), twins.clone()));
    }

    /// The library roots when the job starts (the queue sets them).
    pub(crate) fn set_roots(&mut self, roots: Vec<PathBuf>) {
        self.roots = Some(roots);
    }

    pub(crate) fn path(&self, p: &Path) -> PathBuf {
        if self.changes.is_empty() {
            return p.to_path_buf();
        }
        let mut s = p.to_string_lossy().into_owned();
        for change in &self.changes {
            if let TreeChange::Moved(moves, twins) = change {
                s = twins.moved_path(&s, moves);
            }
        }
        PathBuf::from(s)
    }

    /// Whether `p` (as asked) was inside an entry trashed while the write
    /// waited, following the moves made before that trash.
    pub(crate) fn trashed(&self, p: &Path) -> bool {
        let mut s = p.to_string_lossy().into_owned();
        for change in &self.changes {
            match change {
                TreeChange::Moved(moves, twins) => s = twins.moved_path(&s, moves),
                TreeChange::Trashed(t, twins) => {
                    if twins.under(&s, &t.to_string_lossy()) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// The library root holding `p` (where it is now) when the write starts:
    /// the innermost current root, none once no library holds it. Without
    /// roots from the queue (an editor with no Shell) it is `asked`.
    pub(crate) fn root_for(&self, asked: &Path, p: &Path) -> Option<PathBuf> {
        match &self.roots {
            None => Some(asked.to_path_buf()),
            Some(roots) => crate::aimarks::root_for_dest(roots, p),
        }
    }
}

pub(super) fn with_tree_queue<R>(shell: &mut Shell, f: impl FnOnce(&mut TreeWriteQueue) -> R) -> R {
    let mut q = TreeWriteQueue {
        queue: std::mem::take(&mut shell.tree_op_queue),
        active: shell.tree_op_active.take(),
        active_save_close: shell.active_save_close,
        last_move: shell.last_move.take(),
        last_move_id: shell.last_move_id,
    };
    let out = f(&mut q);
    shell.tree_op_queue = q.queue;
    shell.tree_op_active = q.active;
    shell.active_save_close = q.active_save_close;
    shell.last_move = q.last_move;
    shell.last_move_id = q.last_move_id;
    out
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

pub(super) fn outcome_move_paths(outcome: &treeops::OpOutcome) -> Vec<(String, String)> {
    outcome.moves.iter()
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
    let moves = outcome_move_paths(outcome);
    editors.into_iter().filter_map(|(id, original)| {
        let old = original.to_string_lossy();
        let next = outcome.case_twins.moved_path(&old, &moves);
        if rewritten.contains(&treeops::path_key(&next)) {
            return None;
        }
        let path = if next == old.as_ref() { original } else { PathBuf::from(next) };
        let text = std::fs::read_to_string(&path).ok()?;
        Some((id, (path, text)))
    }).collect()
}

pub(super) fn reload_clean_editor(
    ed: &mut crate::editor::Editor,
    expected_path: &Path,
    expected_text: Option<&str>,
    text: &str,
    cx: &mut Context<crate::editor::Editor>,
) -> bool {
    if ed.file.as_path() != expected_path || ed.has_changes() || crate::extsync::editor_dirty_for_sync(ed, cx)
        || expected_text.is_some_and(|expected| ed.file_text() != expected)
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
    if ed.has_active_input(cx) || !ed.has_changes() {
        return (false, 1);
    }
    let patch = treeops::DraftPatch::from_texts(path.to_path_buf(), before, text.to_owned());
    let applied = ed.apply_draft_patch(&patch, cx);
    ed.mark_saved_external(text.to_owned());
    (true, applied.skipped_conflicts)
}

/// The text a repair started from, if the file read back after it (`disk`) holds just that repair.
/// Another program may have written in between; undoing the repair would then take its text away too.
pub(super) fn repair_base(before: Option<String>, repaired: Option<&str>, disk: Option<&str>) -> Option<String> {
    let disk = disk?.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    before.filter(|_| repaired == Some(disk.as_str()))
}

/// 1 when an open note did not take a rewrite of its file, so that the reader is told: neither a
/// draft patch (which counts for itself) nor a reload (`saved` is the new text already) brought it in.
pub(super) fn rewrite_left_out(was_patched: bool, saved: &str, after: Option<&str>) -> usize {
    usize::from(!was_patched && after != Some(saved))
}

/// Rereads a rewrite with no returned text, using the editor's text at dispatch as the baseline.
pub(super) fn reread_rewritten_editor(
    id: gpui::EntityId,
    path: PathBuf,
    expected_text: String,
    cx: &mut Context<Shell>,
) {
    let read_path = path.clone();
    let read = cx.background_executor().spawn(async move { std::fs::read_to_string(read_path).ok() });
    cx.spawn(async move |shell, cx| {
        let Some(text) = read.await else { return };
        let _ = shell.update(cx, |shell, cx| {
            if let Some(ix) = shell.index_of(id)
                && shell.tabs[ix].path == path
                && let Some(ed) = shell.tabs[ix].editor()
                && ed.update(cx, |ed, cx| reload_clean_editor(ed, &path, Some(&expected_text), &text, cx))
            {
                shell.disk.conflicts.remove(&id);
                cx.notify();
            }
        });
    }).detach();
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
    roots: &[PathBuf],
) -> Option<String> {
    if moves.is_empty() {
        return None;
    }
    store.move_notes_with_roots(moves, roots).err().map(|e| {
        crate::log(&format!("ai store move failed: {e}"));
        tf!("同步 AI 标记失败：{}", e)
    })
}

pub(super) fn sync_ai_trash(store: &marklore_ai::store::Store, target: &Path) -> Option<String> {
    store.trash_notes(&[target.to_path_buf()]).err().map(|e| {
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

fn with_ai_err(mut msg: String, ai_err: Option<&str>) -> String {
    if let Some(err) = ai_err {
        msg.push_str(t("；"));
        msg.push_str(err);
    }
    msg
}

fn show_rename_toast(
    shell: &mut Shell,
    msg: Option<String>,
    recovery_msg: Option<String>,
    ai_err: Option<String>,
    can_undo: bool,
    cx: &mut Context<Shell>,
) {
    if let Some(mut full) = msg {
        if let Some(rec) = recovery_msg {
            full.push_str(t("；"));
            full.push_str(&rec);
        }
        shell.show_toast(with_ai_err(full, ai_err.as_deref()), can_undo, cx);
    } else if let Some(err) = recovery_msg.map(|r| with_ai_err(r, ai_err.as_deref())).or(ai_err) {
        shell.show_toast(err, false, cx);
    }
}

pub(crate) struct PendingDraftUndoUpdate {
    pub path: PathBuf,
    pub live_before: String,
    pub applied: treeops::AppliedDraftPatch,
}

pub(super) type DeferredUndo = (treeops::UndoBatch, u64, Vec<PendingDraftUndoUpdate>);

pub(crate) struct AppliedOutcome {
    pub patched_count: usize,
    pub skipped_conflicts: usize,
    pub deferred_undo: Option<DeferredUndo>,
}

async fn finish_deferred_undo(
    this: &gpui::WeakEntity<Shell>,
    deferred: Option<DeferredUndo>,
    close_window: bool,
    backups: PathBuf,
    last_move_path: PathBuf,
    cx: &mut gpui::AsyncWindowContext,
) {
    if let Some((mut undo, move_id, updates)) = deferred {
        let updated = cx
            .background_executor()
            .spawn(async move {
                let updates: Vec<_> = updates
                    .into_iter()
                    .map(|u| (u.path, u.live_before, u.applied))
                    .collect();
                if let Err(e) = undo.apply_draft_updates_and_save(&updates, &backups, &last_move_path) {
                    crate::log(&format!("last move not kept: {e}"));
                }
                undo
            })
            .await;
        let _ = this.update_in(cx, |shell, window, cx| {
            with_tree_queue(shell, |q| q.update_last_move_if_matching(move_id, updated));
            finish_tree_op(shell, true, close_window, window, cx);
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

#[derive(Clone, Copy)]
pub(crate) enum SaveAfter {
    None,
    ConfirmClose(crate::shell::AfterClose),
    SaveAsClose(Option<crate::shell::AfterClose>),
}

impl SaveAfter {
    pub(crate) fn is_closing(self) -> bool {
        matches!(self, Self::ConfirmClose(_) | Self::SaveAsClose(Some(_)))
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
        target: PathBuf,
        folder: PathBuf,
        root: Option<PathBuf>,
        text: String,
        overwrite_id: Option<treeops::FileIdentity>,
        after: Option<crate::shell::AfterClose>,
    },
    PlanRename {
        root: PathBuf,
        folder: PathBuf,
        old_name: String,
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
        tree_drop: bool,
    },
    CommitMove {
        root: PathBuf,
        plan: MovePlan,
        with_children: bool,
        update_links: bool,
        tree_drop: bool,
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
    /// An accepted AI new-note proposal: access check, note write and the
    /// review decision, then the toast and tab changes (aimarks.rs).
    AiNewNote {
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
/// The same for a Shell-side write: the apply runs on Shell before the queue
/// moves on.
pub(crate) type ShellWrite = Box<dyn FnOnce() -> ShellApply + Send>;
pub(crate) type ShellApply = Box<dyn FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + Send>;
/// An accepted AI edit: the background check, then the apply on Shell that
/// applies the edit and returns the report its save must make, or None when
/// it refused (it shows why) or saves nothing.
pub(crate) type AiEditWrite = Box<dyn FnOnce() -> AiEditApply + Send>;
pub(crate) type AiEditApply =
    Box<dyn FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) -> Option<SaveReport> + Send>;
/// Gets whether a `SaveNote` wrote the note (its own result: a refusal, a
/// failed write or a closed or untitled tab before the write is false).
pub(crate) type SaveReport = Box<dyn FnOnce(bool, &mut Window, &mut Context<Shell>)>;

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
        let pending = with_tree_queue(this_shell, |q| q.unqueued_recovery_folders(folders));
        if pending.is_empty() {
            return;
        }
        enqueue_tree_op_deferred(
            cx.entity().downgrade(),
            move |s| {
                let pending = with_tree_queue(s, |q| q.unqueued_recovery_folders(pending));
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
    } else if let Some(head) = marklore_core::export_multi::read_note_head_utf8(&idx_path, TREE_MENU_READ_CAP) {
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
        marklore_core::export_multi::read_note_head_utf8(&target.path, TREE_MENU_READ_CAP)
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
                marklore_core::export_multi::read_note_head_utf8(idx_p, TREE_MENU_READ_CAP)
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

fn set_active_task(shell: &mut Shell, task: gpui::Task<()>) {
    with_tree_queue(shell, |q| q.set_active(task));
}

/// A sidebar create or trash that rewrote its folder's index on disk: notes
/// open on that index forget their saved identity before the watcher reload.
fn forget_rewritten_index(shell: &mut Shell, change: &treeops::ParentIndexChange, cx: &mut Context<Shell>) {
    if let Some(idx) = &change.rewritten {
        shell.forget_saved_identity_of(idx, &change.twins, cx);
    }
}

fn clear_active_task(shell: &mut Shell, clear_save_close: bool) {
    with_tree_queue(shell, |q| q.clear_active(clear_save_close));
}

pub(super) fn enqueue_tree_op(this_shell: &mut Shell,
    job: TreeOpJob,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    with_tree_queue(this_shell, |q| q.push_back(job));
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
    let index_writes = outcome
        .undo
        .as_ref()
        .map_or(0, |u| u.writes.len())
        .saturating_sub(outcome.rewritten_paths.len());
    let moved = !outcome.moves.is_empty();
    let failed = outcome.failed.clone();
    let move_id_before = with_tree_queue(this_shell, |q| q.last_move_id());
    let applied = this_shell.apply_outcome_with_reloads(outcome, reloads, window, cx);
    let (patched, conflicts) = (applied.patched_count, applied.skipped_conflicts);
    let recovery_msg = crate::indexview::format_case_recovery_toast(&plan.case_recovery);

    match kind {
        RenameSuccessKind::TreeOrIndex { affected_len, update_links } => {
            if let Some(tree) = &mut this_shell.tree {
                tree.reveal(&target_path, cx);
            }
            if let Some(orig) = origin {
                let folder_canon = orig
                    .folder
                    .canonicalize()
                    .unwrap_or_else(|_| orig.folder.clone());
                let is_active = this_shell.editor().is_some_and(|a| a.entity_id() == orig.editor_id);
                let (recorded_move, move_id) = with_tree_queue(this_shell, |q| {
                    (q.has_last_move() && q.last_move_id() != move_id_before, q.last_move_id())
                });
                if let Some(ed) = this_shell.tabs.iter().find(|t| t.editor_id() == Some(orig.editor_id)).and_then(|t| t.editor().cloned()) {
                    ed.update(cx, |e, cx| {
                        let same_folder = e.is_index_view()
                            && e.file.parent().is_some_and(|p| {
                                p.canonicalize().unwrap_or_else(|_| p.to_path_buf()) == folder_canon
                            });
                        if same_folder {
                            let now_text = e.note_text();
                            let doc_rev = e.doc_rev;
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
                            if is_active {
                                window.focus(&e.focus, cx);
                            }
                            cx.notify();
                        }
                    });
                }
            }
            let to_display = if plan.directory {
                plan.new_name.clone()
            } else {
                treeops::plain_title(&plan.title)
            };
            let total = count + patched;
            let msg = if update_links && total > 0 {
                Some(tf!("已改名，{total} 篇笔记中的链接已更新", total => total))
            } else if !update_links && affected_len > 0 {
                Some(tf!("已重命名。{affected_len} 篇笔记中的链接仍指向旧名称", affected_len => affected_len))
            } else if moved || total > 0 {
                Some(tf!("已改名为“{to_display}”", to_display => to_display))
            } else if !failed.is_empty() {
                Some(tf!("未改名为“{to_display}”", to_display => to_display))
            } else {
                None
            };
            let full = msg.map(|m| Shell::with_conflicts(Shell::with_failed(m, &failed), conflicts));
            show_rename_toast(this_shell, full, recovery_msg, ai_err, true, cx);
        }
        RenameSuccessKind::SavedHeading { editor_id } => {
            if let (Some(ed), Some(anchor)) = (
                this_shell.tabs.iter().find(|t| t.editor_id() == Some(editor_id)).and_then(|t| t.editor().cloned()),
                anchor,
            ) {
                ed.update(cx, |e, cx| e.restore_nav_anchor_preserving_folds(&anchor, window, cx));
            }
            this_shell.follow_disk(cx);
            let total = count + index_writes + patched;
            let full = (moved || total > 0).then(|| {
                Shell::with_conflicts(
                    Shell::with_failed(t_plural(total, "已更新 {n} 篇笔记", "{n} note updated", "{n} notes updated"), &failed),
                    conflicts,
                )
            });
            show_rename_toast(this_shell, full, recovery_msg, ai_err, true, cx);
        }
    }
    applied.deferred_undo
}

pub(super) fn pump_tree_op_queue(this_shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) {
    let Some(job) = with_tree_queue(this_shell, |q| {
        if q.is_active() {
            None
        } else {
            q.pop_front()
        }
    }) else {
        return;
    };

    let drafts = this_shell.collect_open_drafts(cx);
    let backups = crate::backups_dir();
    let last_move_path = crate::last_move_path();
    let excluded = crate::settings::current().search_exclude.clone();
    let ai_store = this_shell.ai_marks.store().clone();
    let ai_roots = this_shell.roots();

    match job {
        TreeOpJob::SaveNote { editor_id, rename_heading, after, report } => {
            let tab_ed = this_shell
                .index_of(editor_id)
                .filter(|&ix| !this_shell.tabs[ix].untitled)
                .and_then(|ix| Some((ix, this_shell.tabs[ix].editor().cloned()?)));
            let Some((ix, ed)) = tab_ed else {
                if let Some(report) = report {
                    report(false, window, cx);
                }
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let Some((root, path, baseline, text, anchor)) = ed.update(cx, |e, cx| {
                e.commit_prop_edit(false, window, cx);
                e.prepare_for_save(cx)
            }) else {
                let err = "read-only".to_string();
                ed.update(cx, |e, cx| e.apply_save_error(&err, cx));
                match after {
                    SaveAfter::None => {
                        this_shell.show_toast(tf!("保存失败：{}", err), false, cx);
                    }
                    SaveAfter::ConfirmClose(ac) => {
                        this_shell.message = Some(err);
                        this_shell.pending = Some(crate::shell::Confirmation { ix, after: ac });
                        cx.notify();
                    }
                    SaveAfter::SaveAsClose(_) => {
                        this_shell.disk.closing = false;
                        this_shell.disk.quit_after_close = false;
                        this_shell.tab_ext.pending_batch_close.clear();
                        this_shell.show_toast(tf!("保存失败：{}", err), false, cx);
                        this_shell.restore_focus(window, cx);
                    }
                }
                if let Some(report) = report {
                    report(false, window, cx);
                }
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let (matching_undo, last_move_id_snap) =
                with_tree_queue(this_shell, |q| q.matching_draft_undo(&path));
            let closing = after.is_closing();
            with_tree_queue(this_shell, |q| q.set_active_save_close(closing));
            let task = cx.spawn_in(window, async move |this, cx| {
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
                    clear_active_task(shell, true);
                    // The write's own result, told whether or not the tab
                    // is still open.
                    if let Some(report) = report {
                        report(res.is_ok(), window, cx);
                    }
                    match res {
                        Ok((path, baseline, text, saved_opt, updated_undo)) => {
                            let wrote_disk = saved_opt.is_some();
                            let saved_id = saved_opt.and_then(|(_, id)| id);
                            if let Some(ed) = shell.tabs.iter().find(|t| t.editor_id() == Some(editor_id)).and_then(|t| t.editor().cloned()) {
                                ed.update(cx, |e, cx| {
                                    if closing {
                                        e.commit_pending_edits(window, cx);
                                    }
                                    e.apply_save_result(
                                        &text,
                                        wrote_disk.then_some(saved_id.clone()),
                                        cx,
                                    );
                                });
                                shell.disk.conflicts.remove(&editor_id);
                            }
                            if matches!(after, SaveAfter::ConfirmClose(crate::shell::AfterClose::Window)) {
                                shell.clear_closing_draft(&path, false);
                            }
                            let cur_ix = shell.index_of(editor_id);
                            let draft_unchanged = cur_ix
                                .is_none_or(|ix| shell.tabs[ix].editor().is_some_and(|e| e.read(cx).file_text() == text));
                            if let Some(updated_batch) = updated_undo {
                                with_tree_queue(shell, |q| {
                                    q.update_last_move_if_matching(last_move_id_snap, updated_batch)
                                });
                            }
                            let heading_change = rename_heading
                                .then(|| treeops::saved_heading_change(&baseline, &text))
                                .flatten();
                            let defer_window_close = matches!(
                                after,
                                SaveAfter::ConfirmClose(crate::shell::AfterClose::Window)
                            ) && draft_unchanged
                                && heading_change.is_some();
                            if !matches!(after, SaveAfter::SaveAsClose(_))
                                && let Some((heading, previous)) = heading_change
                            {
                                with_tree_queue(shell, |q| {
                                    q.push_front(TreeOpJob::SavedHeadingRename {
                                        editor_id,
                                        fallback_path: path,
                                        expected_source_id: saved_id,
                                        heading,
                                        previous,
                                        anchor,
                                        after_close: defer_window_close.then_some(crate::shell::AfterClose::Window),
                                    });
                                });
                            }
                            match after {
                                SaveAfter::None => {}
                                SaveAfter::ConfirmClose(ac) => {
                                    shell.dialog_focus.sync(false, &shell.focus, window, cx);
                                    if let Some(editor) = shell.editor() {
                                        editor.update(cx, |e, cx| e.set_shell_modal_open(false, cx));
                                    }
                                    finish_after_close(shell, cur_ix, Some(ac), draft_unchanged, defer_window_close, window, cx);
                                }
                                SaveAfter::SaveAsClose(ac) if cur_ix.is_some() => {
                                    finish_after_close(shell, cur_ix, ac, draft_unchanged, false, window, cx);
                                }
                                SaveAfter::SaveAsClose(_) => {}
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
                                            ix: cur_ix,
                                            after: ac,
                                        });
                                        cx.notify();
                                    }
                                    SaveAfter::SaveAsClose(_) => {
                                        shell.disk.closing = false;
                                        shell.disk.quit_after_close = false;
                                        shell.tab_ext.pending_batch_close.clear();
                                        shell.show_toast(
                                            tf!("保存失败：{}", err),
                                            false,
                                            cx,
                                        );
                                        shell.restore_focus(window, cx);
                                    }
                                }
                            } else {
                                shell.disk.closing = false;
                                shell.disk.quit_after_close = false;
                                shell.tab_ext.pending_batch_close.clear();
                                shell.show_toast(tf!("保存失败：{}", err), false, cx);
                            }
                        }
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::SaveAsOther { editor_id, target, folder, root, text, overwrite_id, after } => {
            let (matching_undo, last_move_id_snap) =
                with_tree_queue(this_shell, |q| q.matching_draft_undo(&target));
            with_tree_queue(this_shell, |q| q.set_active_save_close(after.is_some()));
            let task = cx.spawn_in(window, async move |this, cx| {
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
                    clear_active_task(shell, true);
                    match res {
                        Ok((target, folder, root, text, wrote_disk, saved_id, updated_undo)) => {
                            if let Some(updated_batch) = updated_undo {
                                with_tree_queue(shell, |q| {
                                    q.update_last_move_if_matching(last_move_id_snap, updated_batch)
                                });
                            }
                            if let Some(cur_ix) = shell.index_of(editor_id) && let Some(ed) = shell.tabs[cur_ix].editor().cloned() {
                                let old_path = shell.tabs[cur_ix].path.clone();
                                let was_untitled = shell.tabs[cur_ix].untitled;
                                if matches!(after, Some(crate::shell::AfterClose::Window)) {
                                    shell.clear_closing_draft(&old_path, was_untitled);
                                }
                                shell.tabs[cur_ix].path = target.clone();
                                shell.tabs[cur_ix].untitled = false;
                                let switched_diff = ed.update(cx, |e, cx| {
                                    if after.is_some() {
                                        e.commit_pending_edits(window, cx);
                                    }
                                    let was_diff = e.is_diff();
                                    e.set_file_path_with_root(target.clone(), root.clone(), cx);
                                    if target != old_path {
                                        // A copy of an index page: the pages stay the index's own.
                                        e.undo.forget_index_effects();
                                    }
                                    let switched = was_diff != e.is_diff();
                                    e.apply_save_result(
                                        &text,
                                        wrote_disk.then_some(saved_id.clone()),
                                        cx,
                                    );
                                    switched
                                });
                                shell.attach_missing_library_index(&ed, cx);
                                if switched_diff && after.is_none() {
                                    shell.restore_focus(window, cx);
                                }
                                shell.disk.conflicts.remove(&editor_id);
                                if let Some(lib) = shell
                                    .library_index
                                    .clone()
                                    .filter(|_| root.is_some() && super::should_index_saved_file(&target))
                                {
                                    lib.update(cx, |l, cx| {
                                        l.on_file_created(&target, &text, cx)
                                    });
                                }
                                shell.follow_active_tree(cx);
                                if let Some(tree) = shell.tree.as_mut() {
                                    tree.relist(Some(vec![folder]), cx);
                                    tree.reveal(&target, cx);
                                }
                                shell.follow_disk(cx);
                                shell.recent_add(&target);
                                let draft_unchanged = ed.read(cx).file_text() == text;
                                finish_after_close(shell, Some(cur_ix), after, draft_unchanged, false, window, cx);
                            }
                            cx.notify();
                        }
                        Err(err) => {
                            shell.disk.closing = false;
                            shell.disk.quit_after_close = false;
                            shell.tab_ext.pending_batch_close.clear();
                            shell.show_toast(tf!("保存失败：{}", err), false, cx);
                            shell.restore_focus(window, cx);
                        }
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::PlanRename { root, folder, old_name, typed, shown, origin } => {
            let roots = this_shell.link_roots(&root);
            let editors = open_editor_paths(this_shell);
            let task = cx.spawn_in(window, async move |this, cx| {
                enum PlanOrCommit {
                    Ask(RenamePlan),
                    Committed(RenamePlan, treeops::OpOutcome, OutcomeReloads, Option<String>),
                    LinksChanged(RenamePlan),
                }
                let (backups_bg, lmp_bg) = (backups.clone(), last_move_path.clone());
                let res: Result<PlanOrCommit, String> = cx
                    .background_executor()
                    .spawn(async move {
                        let scope = LinkScope { roots: &roots, excluded: &excluded };
                        let plan = treeops::plan_library_rename(
                            &root, &folder, &old_name, &typed, &drafts, scope,
                        )?;
                        if !plan.affected.is_empty() {
                            return Ok(PlanOrCommit::Ask(plan));
                        }
                        match treeops::execute_library_rename(
                            &root,
                            scope,
                            &plan,
                            true,
                            &drafts,
                            &backups_bg,
                            Some(&lmp_bg),
                        )? {
                            treeops::CommitRenameOutcome::Committed(outcome) => {
                                let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &ai_roots);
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
                            }
                        }
                        Ok(PlanOrCommit::LinksChanged(fresh)) => {
                            if !shell.tree_dialog.is_some() && !fresh.affected.is_empty() {
                                shell.show_toast(t("引用链接已变化，请重新确认"), false, cx);
                                shell.open_rename_ask_links(fresh, shown, origin, window, cx);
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
                        Err(msg) => {
                            shell.show_toast(msg, false, cx);
                            cx.notify();
                        }
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, false, false, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, false, backups, last_move_path, cx).await;
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::CommitRename { plan, update_links, origin, shown } => {
            let Some(root) = this_shell.tree_root_for(&plan.source).map(Path::to_owned) else {
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let roots = this_shell.link_roots(&root);
            let affected_len = plan.affected.len();
            let editors = open_editor_paths(this_shell);
            let task = cx.spawn_in(window, async move |this, cx| {
                let (backups_bg, lmp_bg) = (backups.clone(), last_move_path.clone());
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let scope = LinkScope { roots: &roots, excluded: &excluded };
                        let out = treeops::execute_library_rename(
                            &root,
                            scope,
                            &plan,
                            update_links,
                            &drafts,
                            &backups_bg,
                            Some(&lmp_bg),
                        )?;
                        let (reloads, ai_err) = if let treeops::CommitRenameOutcome::Committed(ref outcome) = out {
                            let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &ai_roots);
                            (read_outcome_reloads(outcome, editors, true), ai_err)
                        } else {
                            (OutcomeReloads::new(), None)
                        };
                        Ok::<_, String>((plan, out, reloads, ai_err))
                    })
                    .await;
                let mut deferred_undo = None;
                let _ = this.update_in(cx, |shell, window, cx| {
                    match res {
                        Ok((_plan, treeops::CommitRenameOutcome::LinksChanged(fresh), _, _)) => {
                            shell.show_toast(t("引用链接已变化，请重新确认"), false, cx);
                            if !fresh.affected.is_empty() {
                                shell.open_rename_ask_links(fresh, shown, origin, window, cx);
                            } else {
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
                            shell.show_toast(e, false, cx);
                            cx.notify();
                        }
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, false, false, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, false, backups, last_move_path, cx).await;
            });
            set_active_task(this_shell, task);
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
            let close_window = matches!(after_close, Some(crate::shell::AfterClose::Window));
            let Some(root) = this_shell
                .library_root_for(&path)
                .or_else(|| path.parent())
                .map(Path::to_owned)
            else {
                finish_tree_op(this_shell, false, close_window, window, cx);
                return;
            };
            let roots = this_shell.roots();
            with_tree_queue(this_shell, |q| q.set_active_save_close(after_close.is_some()));
            let editors = open_editor_paths(this_shell);
            let task = cx.spawn_in(window, async move |this, cx| {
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
                            let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &ai_roots);
                            let reloads = read_outcome_reloads(&outcome, editors, false);
                            (plan, outcome, reloads, ai_err)
                        });
                        Ok::<_, String>(out)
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
                        Err(e) => {
                            shell.show_toast(e, false, cx);
                            cx.notify();
                        }
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, true, close_window, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, close_window, backups, last_move_path, cx).await;
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::CreateEntry { root, folder, typed, is_folder, under } => {
            let cfg = crate::settings::current();
            let template_str = cfg.new_note_properties.then(|| cfg.property_template.clone());
            let template_now = cfg.new_note_properties.then(crate::ctxprops::current_now);
            let task = cx.spawn_in(window, async move |this, cx| {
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
                            if let Some(patch) = &change.draft {
                                shell.apply_draft_patch(patch, cx);
                            }
                            forget_rewritten_index(shell, &change, cx);
                            // A note open where the create put the new entry (one deleted
                            // outside, its tab kept) saved against what is gone.
                            shell.forget_saved_identity_of(&created_path, &twins, cx);
                            shell.tree_dialog_focus.sync(false, &shell.focus, window, cx);
                            shell.sync_dialog_modal_flag(false, window, cx);
                            if let Some(tree) = &mut shell.tree {
                                tree.refresh_all(&[], cx);
                                if is_folder {
                                    tree.reveal(&created_path, cx);
                                }
                            }
                            if let Some(lib) = shell.library_index.clone() {
                                lib.update(cx, |l, cx| l.on_folders_changed(Some(vec![folder]), cx));
                            }
                            if !is_folder {
                                shell.open(&created_path, window, cx);
                            }
                        }
                        Err(msg) => shell.show_toast(msg, false, cx),
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::CreateIndex { root, folder, after } => {
            let task = cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        treeops::create_index(&root, &folder).and_then(|index_path| {
                            let text = marklore_core::library::read_text_capped(&index_path)
                                .map_err(|e| format!("{}: {e}", index_path.display()))?;
                            Ok((folder, index_path, text))
                        })
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok((folder, index_path, text)) => {
                            if !matches!(after, CreateIndexAfter::IndexEdit(_)) {
                                if let Some(tree) = &mut shell.tree {
                                    tree.refresh_all(&[], cx);
                                }
                                if let Some(lib) = shell.library_index.clone() {
                                    let f = folder.clone();
                                    lib.update(cx, |l, cx| l.on_folders_changed(Some(vec![f]), cx));
                                }
                            }
                            match after {
                                CreateIndexAfter::Open => {
                                    shell.open_paths_inner(vec![index_path], false, window, cx);
                                }
                                CreateIndexAfter::ChildPage(under_name) => {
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::OpenPickFolder { target } => {
            let roots = this_shell.roots();
            let src_dir_key = treeops::path_key(&target.folder.to_string_lossy());
            let src_path_str = target.path.to_string_lossy().into_owned();
            let is_dir = target.is_dir;
            let task = cx.spawn_in(window, async move |this, cx| {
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
                        shell.tree_dialog = Some(TreeDialog::PickFolder {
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::PlanMove { bounds, source_root, source, dest, tree_drop } => {
            let roots = this_shell.link_roots(&source_root);
            let task = cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        if tree_drop {
                            treeops::plan_tree_move(&bounds, &source, &dest, &drafts)
                        } else {
                            let scope = LinkScope { roots: &roots, excluded: &excluded };
                            treeops::plan_library_move(&bounds, &source, &dest, &drafts, scope)
                        }
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok(plan) => {
                            let auto = if tree_drop {
                                plan.children.is_empty() && plan.children_error.is_none()
                            } else {
                                plan.affected_alone.is_empty()
                                    && plan.children.is_empty()
                                    && plan.children_error.is_none()
                            };
                            if auto {
                                if tree_drop {
                                    shell.finish_tree_drop_move(plan, false, window, cx);
                                } else {
                                    shell.finish_move(plan, false, true, window, cx);
                                }
                            } else {
                                let to = plan
                                    .to_dir
                                    .file_name()
                                    .unwrap_or(plan.to_dir.as_os_str())
                                    .to_string_lossy();
                                shell.tree_dialog = Some(TreeDialog::AskLinks {
                                    kind: AskLinksKind::Move,
                                    title: tf!("把“{name}”移到“{to}”", name => plan.name, to => to),
                                    children: plan.children.clone(),
                                    children_checked: !plan.children.is_empty(),
                                    children_error: plan.children_error.clone(),
                                    affected: if tree_drop {
                                        Vec::new()
                                    } else {
                                        plan.affected_alone.clone()
                                    },
                                    affected_with: if tree_drop {
                                        Vec::new()
                                    } else {
                                        plan.affected_with.clone().unwrap_or_default()
                                    },
                                    pending: if tree_drop {
                                        PendingLinkOp::TreeDrop(plan)
                                    } else {
                                        PendingLinkOp::Move(plan)
                                    },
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::CommitMove { root, plan, with_children, update_links, tree_drop } => {
            let roots = this_shell.link_roots(&root);
            let editors = open_editor_paths(this_shell);
            let to_name = plan
                .to_dir
                .file_name()
                .unwrap_or(plan.to_dir.as_os_str())
                .to_string_lossy()
                .into_owned();
            let task = cx.spawn_in(window, async move |this, cx| {
                let (backups_bg, lmp_bg) = (backups.clone(), last_move_path.clone());
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let outcome = if tree_drop {
                            treeops::execute_tree_move(
                                &root,
                                &plan,
                                with_children,
                                &drafts,
                                &backups_bg,
                                Some(&lmp_bg),
                            )?
                        } else {
                            let scope = LinkScope { roots: &roots, excluded: &excluded };
                            treeops::execute_library_move_with_undo(
                                scope,
                                &plan,
                                with_children,
                                update_links,
                                &drafts,
                                &backups_bg,
                                Some(&lmp_bg),
                            )?
                        };
                        let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &ai_roots);
                        let reloads = read_outcome_reloads(&outcome, editors, !tree_drop);
                        Ok::<_, String>((outcome, reloads, ai_err))
                    })
                    .await;
                let mut deferred_undo = None;
                let _ = this.update_in(cx, |shell, window, cx| {
                    match res {
                        Ok((outcome, reloads, ai_err)) => {
                            let count = outcome.rewritten_count;
                            let failed = outcome.failed.clone();
                            let applied = shell.apply_outcome_with_reloads(
                                outcome,
                                reloads,
                                window,
                                cx,
                            );
                            deferred_undo = applied.deferred_undo;
                            let total = count + applied.patched_count;
                            let msg = if !tree_drop && update_links && total > 0 {
                                tf!("已移到“{to_name}”，{total} 篇笔记中的链接已更新", to_name => to_name, total => total)
                            } else {
                                tf!("已移到“{to_name}”", to_name => to_name)
                            };
                            shell.show_toast(
                                with_ai_err(
                                    Shell::with_conflicts(
                                        Shell::with_failed(msg, &failed),
                                        applied.skipped_conflicts,
                                    ),
                                    ai_err.as_deref(),
                                ),
                                true,
                                cx,
                            );
                        }
                        Err(e) => shell.show_toast(e, false, cx),
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, false, false, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, false, backups, last_move_path, cx).await;
            });
            set_active_task(this_shell, task);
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
            let task = cx.spawn_in(window, async move |this, cx| {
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
                            // The rewrite replaced the file: every open copy's saved
                            // identity is stale, edited or not; only clean ones reload.
                            shell.forget_saved_identity_of(&index, &twins, cx);
                            let index_str = index.to_string_lossy();
                            for tab in &shell.tabs {
                                if let Some((before, text)) = &text
                                    && twins.under(&tab.path.to_string_lossy(), &index_str)
                                    && let Some(ed) = tab.editor()
                                {
                                    ed.update(cx, |ed, cx| reload_clean_editor(ed, &tab.path, Some(before), text, cx));
                                }
                            }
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::TrashEntry { root, target_path } => {
            let task = cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let patch = treeops::trash_entry(&root, &target_path, &drafts, &backups)?;
                        // Read before the queue moves on, while nothing replaced it yet.
                        let twins = treeops::CaseTwins::read([&target_path]);
                        let ai_err = sync_ai_trash(&ai_store, &target_path);
                        Ok::<_, String>((target_path, patch, twins, ai_err))
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    match res {
                        Ok((target_path, patch, twins, ai_err)) => {
                            if let Some(p) = &patch.draft {
                                shell.apply_draft_patch(p, cx);
                            }
                            forget_rewritten_index(shell, &patch, cx);
                            // Before the queue moves on: nothing queued writes into a
                            // replacement at the trashed path.
                            with_tree_queue(shell, |q| q.mark_trashed_in_queue(&target_path, &twins));
                            shell.recent_trashed(&target_path);
                            shell.close_trashed_tabs(&target_path, window, cx);
                            shell.refresh_ai_marks(window, cx);
                            if let Some(tree) = &mut shell.tree {
                                tree.refresh_all(&[], cx);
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::OpenUnify { root, folder, only, note_title } => {
            let task = cx.spawn_in(window, async move |this, cx| {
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
                                shell.tree_dialog = Some(TreeDialog::AskUnify {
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::ToggleUnifyDeep { root, folder, next_deep } => {
            let task = cx.spawn_in(window, async move |this, cx| {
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::ExecuteUnify { root, folder, deep, only, expect_key } => {
            let editors = open_editor_paths(this_shell);
            let task = cx.spawn_in(window, async move |this, cx| {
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
                        let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &ai_roots);
                        let reloads = read_outcome_reloads(&outcome, editors, true);
                        Ok::<_, String>((outcome, reloads, changed, ai_err))
                    })
                    .await;
                let mut deferred_undo = None;
                let _ = this.update_in(cx, |shell, window, cx| {
                    match res {
                        Ok((outcome, reloads, changed, ai_err)) => {
                            let failed = outcome.failed.clone();
                            let count = outcome.rewritten_count;
                            let applied =
                                shell.apply_outcome_with_reloads(outcome, reloads, window, cx);
                            deferred_undo = applied.deferred_undo;
                            let total = count + applied.patched_count;
                            let msg = with_ai_err(
                                Shell::with_conflicts(
                                    Shell::with_failed(
                                        tf!("已统一 {changed} 篇笔记的名字，更新了 {total} 个文件", changed => changed, total => total),
                                        &failed,
                                    ),
                                    applied.skipped_conflicts,
                                ),
                                ai_err.as_deref(),
                            );
                            shell.show_toast(msg, true, cx);
                        }
                        Err(e) => shell.show_toast(e, false, cx),
                    }
                    if deferred_undo.is_none() {
                        finish_tree_op(shell, false, false, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, false, backups, last_move_path, cx).await;
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::StartRepairIndex { folder } => {
            let task = cx.spawn_in(window, async move |this, cx| {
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
                            None => treeops::read_tree_text(&index_file)?,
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
                            shell.tree_dialog = Some(TreeDialog::PickIndexIssue {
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::OpenIndexRepairEntry { own_root, index_file, index_text, entry } => {
            let mut roots = this_shell.roots();
            if !roots.iter().any(|p| p == &own_root) {
                roots.push(own_root);
            }
            let task = cx.spawn_in(window, async move |this, cx| {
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
                    shell.tree_dialog = Some(TreeDialog::AskIndexRepair {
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::IndexRepair { roots, index_file, href, action } => {
            let is_create = matches!(action, treeops::IndexRepairAction::Create);
            let editors = open_editor_paths(this_shell);
            let task = cx.spawn_in(window, async move |this, cx| {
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
                        let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &ai_roots);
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
                                        Shell::with_conflicts(message, applied.skipped_conflicts),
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
                        finish_tree_op(shell, false, false, window, cx);
                    }
                });
                finish_deferred_undo(&this, deferred_undo, false, backups, last_move_path, cx).await;
            });
            set_active_task(this_shell, task);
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
            let task = cx.spawn_in(window, async move |this, cx| {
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
                        let mut repaired = None;
                        let written = treeops::rewrite_note(&note_path, &backups, |text| {
                            marklore_core::backlinks::repair_apply_text(
                                text, &note_path, &href, &action,
                            )
                            .map_err(|e| refused = Some(e))
                            .ok()
                            .filter(|rw| rw.count > 0)
                            .map(|rw| rw.text)
                            .inspect(|text| repaired = Some(text.clone()))
                        })?;
                        let Some(write) = written else {
                            return refused.map_or(Ok(BacklinkRepairOutcome::Unchanged), Err);
                        };
                        let disk_text = std::fs::read_to_string(&note_path).ok();
                        let before_text = repair_base(
                            std::fs::read_to_string(&write.backup).ok(),
                            repaired.as_deref(),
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
                            let mut conflicts = 0usize;
                            if let Some(ed) = shell.tabs.iter().find(|t| t.editor_id() == Some(editor_id)).and_then(|t| t.editor().cloned()) {
                                let msg = message.clone();
                                let np = np.clone();
                                ed.update(cx, |e, cx| {
                                    if let Some(text) = disk_text {
                                        let (taken, skipped) = take_repaired_text(e, &np, before_text, &text, cx);
                                        conflicts += skipped;
                                        if taken {
                                            e.notify_index_saved(&text, cx);
                                            shell.disk.conflicts.remove(&editor_id);
                                        }
                                    }
                                    e.status = msg;
                                    cx.notify();
                                });
                            }
                            with_tree_queue(shell, |q| q.record_move(batch));
                            shell.show_toast(Shell::with_conflicts(message, conflicts), true, cx);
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
                            with_tree_queue(shell, |q| q.record_move(batch));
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::UndoLastMove { index_origin } => {
            let mismatch = index_origin.as_ref().is_some_and(|(_, pending)| {
                with_tree_queue(this_shell, |q| {
                    !q.has_last_move() || q.last_move_id() != pending.move_id
                })
            });
            if mismatch {
                pump_tree_op_queue(this_shell, window, cx);
                return;
            }
            let Some(mut batch) = with_tree_queue(this_shell, |q| q.take_last_move()) else {
                this_shell.show_toast(t("没有可撤销的改名或移动"), false, cx);
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let editors = open_editor_paths(this_shell);
            let task = cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        match treeops::undo_last_move_recoverable(&mut batch, &drafts, &backups) {
                            Ok((outcome, skipped)) => {
                                let ai_err = sync_ai_moves(&ai_store, &outcome.moves, &ai_roots);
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
                            let notices = outcome.notices.clone();
                            with_tree_queue(shell, |q| q.bump_move_id());
                            let applied =
                                shell.apply_outcome_with_reloads(outcome, reloads, window, cx);
                            let conflicts = applied.skipped_conflicts;
                            if let Some((ed_id, pending)) = index_origin
                                && let Some(ed) =
                                    shell.tabs.iter().find(|t| t.editor_id() == Some(ed_id)).and_then(|t| t.editor().cloned())
                            {
                                let is_active =
                                    shell.editor().is_some_and(|a| a.entity_id() == ed_id);
                                ed.update(cx, |e, cx| {
                                    let now_rev = e.doc_rev;
                                    let now_text = e.note_text();
                                    if let Some(ix) = &mut e.index_view {
                                        ix.just_undid_rename =
                                            Some(crate::indexview::JustUndidIndexRename {
                                                doc_rev: now_rev,
                                                text: now_text,
                                            });
                                        ix.focus_line_after = Some(pending.line);
                                        ix.mark_dirty();
                                    }
                                    if is_active {
                                        window.focus(&e.focus, cx);
                                    }
                                    cx.notify();
                                });
                            }
                            let mut msg = if skipped.is_empty() {
                                t("已撤销上次改名/移动").to_string()
                            } else {
                                tf!(
                                    "已撤销上次改名/移动；{} 个文件之后又有修改，未还原：{}",
                                    skipped.len(),
                                    skipped.join(", ")
                                )
                            };
                            if !notices.is_empty() {
                                msg.push_str(t("；"));
                                msg.push_str(&notices.join(t("；")));
                            }
                            shell.show_toast(
                                with_ai_err(
                                    Shell::with_conflicts(msg, conflicts),
                                    ai_err.as_deref(),
                                ),
                                false,
                                cx,
                            );
                        }
                        Err((batch, e)) => {
                            with_tree_queue(shell, |q| q.restore_last_move(batch));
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
                            shell.show_toast(e, false, cx);
                        }
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::RecoverCaseTemps { folders } => {
            let task = cx.spawn_in(window, async move |this, cx| {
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
                        let changes = [crate::backlinks::LibraryChange::Folders(
                            restored_folders.clone(),
                        )];
                        for tab in &shell.tabs {
                            if let Some(ed) = tab.editor().cloned() {
                                ed.update(cx, |e, cx| {
                                    e.invalidate_index_from_changes(&changes, cx);
                                });
                            }
                        }
                    }
                    if let Some(msg) = crate::indexview::format_case_recovery_toast(&report) {
                        shell.show_toast(msg, false, cx);
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::IndexPageEffect { editor, mut moved, write } => {
            moved.set_roots(ai_roots);
            let task = cx.spawn_in(window, async move |this, cx| {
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
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::ImportAssets { editor, note, start } => {
            let open = this_shell.index_of(editor.entity_id()).is_some();
            let Some(write) = editor.upgrade().map(|ed| start(ed.read(cx), note, open)) else {
                // Its editor is gone: nothing to copy for.
                pump_tree_op_queue(this_shell, window, cx);
                return;
            };
            let task = cx.spawn_in(window, async move |this, cx| {
                let apply = cx.background_executor().spawn(async move { write() }).await;
                let _ = editor.update(cx, |e, cx| apply(e, cx));
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    pump_tree_op_queue(shell, window, cx);
                });
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::AiAcceptEdit { editor_id, write } => {
            let task = cx.spawn_in(window, async move |this, cx| {
                let apply = cx.background_executor().spawn(async move { write() }).await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    if let Some(report) = apply(shell, window, cx) {
                        // Pumped below in this same update: the save reads
                        // the editor before anything else can change it, and
                        // reports its own result to the review decision.
                        with_tree_queue(shell, |q| {
                            q.push_front(TreeOpJob::SaveNote {
                                editor_id,
                                rename_heading: false,
                                after: SaveAfter::None,
                                report: Some(report),
                            });
                        });
                    }
                    pump_tree_op_queue(shell, window, cx);
                });
            });
            set_active_task(this_shell, task);
        }
        TreeOpJob::AiNewNote { write } => {
            let task = cx.spawn_in(window, async move |this, cx| {
                let apply = cx.background_executor().spawn(async move { write() }).await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    clear_active_task(shell, false);
                    apply(shell, window, cx);
                    pump_tree_op_queue(shell, window, cx);
                });
            });
            set_active_task(this_shell, task);
        }
    }
}

pub(super) fn finish_tree_op(this_shell: &mut Shell,
    clear_save_close: bool,
    close_window: bool,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    clear_active_task(this_shell, clear_save_close);
    if close_window && this_shell.request_window_close(window, cx) {
        this_shell.finish_window_close(window, cx);
    }
    pump_tree_op_queue(this_shell, window, cx);
}

pub(super) fn finish_after_close(this_shell: &mut Shell,
    cur_ix: Option<usize>,
    after: Option<crate::shell::AfterClose>,
    draft_unchanged: bool,
    defer_window_close: bool,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    if after.is_some() && !draft_unchanged {
        this_shell.disk.closing = false;
        this_shell.disk.quit_after_close = false;
        this_shell.tab_ext.pending_batch_close.clear();
        this_shell.restore_focus(window, cx);
        return;
    }
    match after {
        Some(crate::shell::AfterClose::Tab) => {
            if let Some(ix) = cur_ix {
                this_shell.remove(ix, window, cx);
            }
            this_shell.continue_batch_close(window, cx);
        }
        Some(crate::shell::AfterClose::Window) => {
            if let Some(ix) = cur_ix {
                this_shell.remove(ix, window, cx);
            }
            if !defer_window_close && this_shell.request_window_close(window, cx) {
                this_shell.finish_window_close(window, cx);
            }
        }
        None => this_shell.restore_focus(window, cx),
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
            Err(e) => this_shell.show_toast(format!("{}: {e}", existing.display()), false, cx),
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
    this_shell.tree_dialog = Some(TreeDialog::AskCreateIndex {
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
        this_shell.tabs[cur_ix].path = index_path.clone();
        this_shell.tabs[cur_ix].dirty = false;
        this_shell.tabs[cur_ix].untitled = false;
        ed.update(cx, |e, cx| {
            e.upgrade_generated_to_index_file(
                index_path.clone(),
                text.clone(),
                lib_root.clone(),
                window,
                cx,
            );
        });
        if let Some(lib) = this_shell.library_index.clone().filter(|_| lib_root.is_some()) {
            lib.update(cx, |l, cx| l.on_file_created(&index_path, &text, cx));
        }
        this_shell.follow_active_tree(cx);
        if let Some(tree) = this_shell.tree.as_mut() {
            tree.reveal(&index_path, cx);
        }
        this_shell.follow_disk(cx);
        this_shell.recent_add(&index_path);
        this_shell.schedule_session_save(cx);
        if this_shell.active == Some(cur_ix) {
            let focus = ed.read(cx).focus.clone();
            window.focus(&focus, cx);
        }
        cx.notify();
        return;
    }
    this_shell.open_paths_inner(vec![index_path.clone()], false, window, cx);
    if let Some(ed) = this_shell.editor().cloned()
        && ed.read(cx).file == index_path
    {
        ed.update(cx, |e, cx| {
            e.set_mode(crate::modes::Mode::Edit, window, cx);
        });
    }
}
