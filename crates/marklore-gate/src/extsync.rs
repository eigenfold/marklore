//! Notes and folders changed by other programs (Electron's library watcher,
//! `checkDisk` and the conflict bar of `src/document-sync.js`). The folder
//! watcher (`watch.rs`) hands the window a batch of changes; then:
//!
//! - the library tree lists the changed folders again, keeping what is
//!   expanded and selected;
//! - the backlinks index (and the library search that follows it) reads the
//!   changed notes again;
//! - each open note whose file changed is read: unchanged, nothing happens;
//!   a note without unsaved edits takes the new text where it was being
//!   read; a note with unsaved edits keeps them and shows the conflict bar
//!   ("磁盘有新版本，你的未保存内容已保留。"), whose buttons load the disk's
//!   version (after a confirmation), save the edits via Save As, or hide
//!   the bar and keep editing. A note deleted on disk keeps its text in
//!   its text in the tab. A note renamed or moved by another program is
//!   followed to its new name (Electron leaves its tab on the old path).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Entity, EntityId, FocusHandle, KeyBinding, MouseButton, Task, Window, actions, div, px};
use marklore_core::backlinks::{is_index_name, is_note_file, is_within, same_path, skipped_name};
use marklore_core::i18n::{t, tf};

use crate::editor::Editor;
use crate::shell::Shell;
use crate::watch::{Action, Batch, Inbox, TargetExpect, TargetRule, Watcher};

actions!(
    conflict_bar,
    [
        ConflictActivate,
        ConflictNext,
        ConflictPrev,
        ConflictStepLeft,
        ConflictStepRight,
        ConflictEscape
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    let c = Some("ConflictButton");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("enter", ConflictActivate, c),
        KeyBinding::new("space", ConflictActivate, c),
        KeyBinding::new("tab", ConflictNext, c),
        KeyBinding::new("shift-tab", ConflictPrev, c),
        KeyBinding::new("right", ConflictStepRight, c),
        KeyBinding::new("left", ConflictStepLeft, c),
        KeyBinding::new("escape", ConflictEscape, c),
    ]);
}

const FOCUS_CHECK_THROTTLE_MS: u64 = 1000;
pub(crate) const FOCUS_CHECK_THROTTLE: std::time::Duration =
    std::time::Duration::from_millis(FOCUS_CHECK_THROTTLE_MS);
pub(crate) const RENAME_HOLD: std::time::Duration = crate::watch::MAX_WAIT;

/// Keep the raw events for combining with a later batch. The timer can
/// use the filtered batch directly if the paths have not changed.
struct HeldRenames {
    raw: Batch,
    filtered: Batch,
    paths: Vec<PathBuf>,
    uncertain: BTreeSet<usize>,
}

/// What the window keeps about the disk.
#[derive(Default)]
pub struct DiskState {
    watcher: Option<Watcher>,
    handoff: Option<Task<()>>,
    /// Open notes changed on disk while they had unsaved edits.
    pub(crate) conflicts: HashMap<EntityId, Conflict>,
    /// Open notes whose file is gone (reported once).
    missing: HashSet<EntityId>,
    _task: Option<Task<()>>,
    /// Batches handled so far (scripts wait for them).
    pub(crate) batches: u64,
    /// Focus-triggered disk checks completed so far.
    pub(crate) focus_checks: u64,
    focus_check_in_flight: bool,
    last_focus_check: Option<std::time::Instant>,
    /// Whether the session is written as the window changes (never in scripted runs).
    pub(crate) session_on: bool,
    pub(crate) session_written: String,
    /// The window is closing (a save question is open): the session is not
    /// written again, so notes closed on the way out stay in it.
    pub(crate) closing: bool,
    /// Whether completing the current window close must also quit the whole
    /// process (`quit_from_pipe`, `quit_from_tray`, or macOS Quit).
    pub(crate) quit_after_close: bool,
    pub(crate) _session_task: Option<Task<()>>,
    /// Debounced session save after edits/dirty state changes.
    pub(crate) session_debounce: Option<Task<()>>,
    /// Open dirty tabs whose draft exceeded the 64 MB session cap.
    pub(crate) draft_over_cap: HashSet<EntityId>,
    /// Snapshot of the session captured when window close begins, updated as
    /// individual dirty tabs are saved or discarded so resolved drafts do not
    /// reappear on restart.
    pub(crate) closing_session: Option<crate::session::Session>,
    /// The session saved before a window started by opening a file; that
    /// window writes it back with only its drafts changed (`startup_tabs.rs`).
    pub(crate) kept_session: Option<crate::session::Session>,
    /// Unified quit confirmation / session-write-failure dialog (`session.rs`).
    pub(crate) quit_prompt: Option<crate::session::QuitPrompt>,
    conflict_focuses: std::cell::RefCell<Option<[FocusHandle; 3]>>,
    /// Active off-UI `Ctrl+R` / conflict-load disk reads per tab editor.
    manual_refresh_tasks: HashMap<EntityId, Task<()>>,
    /// Active off-UI rereads after a tree rewrite, one replaceable task per tab.
    reread_tasks: HashMap<EntityId, (u64, Task<()>)>,
    reread_seq: u64,
    /// Completed manual disk refreshes (for scripts).
    pub(crate) manual_refreshes: u64,
    /// A batch containing an open-note rename held for the next batch or timer.
    held_batch: Option<HeldRenames>,
    held_rename_timer: Option<Task<()>>,
    #[cfg(test)]
    pub(crate) follow_disk_calls: u64,
    #[cfg(test)]
    pub(crate) disk_checks: u64,
}

impl DiskState {
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn watches_folder(&self, folder: &Path) -> bool {
        self.watcher.as_ref().unwrap().watched().iter().any(|(dir, _)| same_path(dir, folder))
    }

    pub(crate) fn conflict_handles(&self, cx: &App) -> [FocusHandle; 3] {
        let mut slot = self.conflict_focuses.borrow_mut();
        slot.get_or_insert_with(|| {
            [
                cx.focus_handle().tab_stop(true).tab_index(0),
                cx.focus_handle().tab_stop(true).tab_index(0),
                cx.focus_handle().tab_stop(true).tab_index(0),
            ]
        })
        .clone()
    }
    pub(crate) fn begin_focus_check(&mut self, now: std::time::Instant) -> bool {
        if self.focus_check_in_flight {
            return false;
        }
        if let Some(last) = self.last_focus_check
            && now.saturating_duration_since(last) < FOCUS_CHECK_THROTTLE
        {
            return false;
        }
        self.focus_check_in_flight = true;
        self.last_focus_check = Some(now);
        true
    }

    pub(crate) fn end_focus_check(&mut self) {
        self.focus_check_in_flight = false;
    }

    pub(crate) fn accept_text(&mut self, id: EntityId) {
        self.missing.remove(&id);
        self.conflicts.remove(&id);
    }

    pub(crate) fn clear_conflict_and_reread(&mut self, id: EntityId) {
        self.accept_text(id);
        self.reread_tasks.remove(&id);
    }

    /// Whether the note is gone from the disk or has another text there.
    pub(crate) fn differs(&self, id: EntityId) -> bool {
        self.missing.contains(&id) || self.conflicts.contains_key(&id)
    }

    /// The note of the editor `id` is closed.
    pub(crate) fn forget(&mut self, id: EntityId) {
        self.clear_conflict_and_reread(id);
        self.manual_refresh_tasks.remove(&id);
    }

    pub(crate) fn start_reread(&mut self, id: EntityId, build: impl FnOnce(u64) -> Task<()>) -> u64 {
        self.reread_seq = self.reread_seq.wrapping_add(1);
        let seq = self.reread_seq;
        self.reread_tasks.insert(id, (seq, build(seq)));
        seq
    }

    pub(crate) fn finish_reread(&mut self, id: EntityId, seq: u64) -> bool {
        if self.reread_tasks.get(&id).is_some_and(|(cur, _)| *cur == seq) {
            self.reread_tasks.remove(&id);
            true
        } else {
            false
        }
    }
}

/// Replaces any in-flight rewrite reread for `id` with `read` so only the
/// newest read can apply against `expected_text`.
pub(crate) fn reread_rewritten_editor_from(
    disk: &mut DiskState,
    id: EntityId,
    path: PathBuf,
    expected_text: String,
    read: Task<Option<String>>,
    cx: &mut Context<Shell>,
) {
    disk.start_reread(id, |seq| {
        cx.spawn(async move |shell, cx| {
            let text = read.await;
            let _ = shell.update(cx, |shell, cx| {
                if shell.disk.finish_reread(id, seq)
                    && let Some(text) = text
                    && let Some(ix) = shell.index_of(id)
                    && marklore_core::paths::same_file_path(&shell.tabs[ix].path, &path)
                    && let Some(ed) = shell.tabs[ix].editor()
                    && ed.update(cx, |ed, cx| {
                        crate::treedialogs::reload_clean_editor(
                            ed,
                            &path,
                            Some(&expected_text),
                            &text,
                            cx,
                        )
                    })
                {
                    shell.disk.accept_text(id);
                    cx.notify();
                }
            });
        })
    });
}

/// The disk's newer version of a note with unsaved edits.
pub struct Conflict {
    pub disk: String,
    /// "继续编辑" hides the bar until the disk changes again.
    pub hidden: bool,
}

/// What a batch of changes asks of the window.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Folders the tree lists again (`relist_all`: every listed folder).
    pub relist: BTreeSet<PathBuf>,
    pub relist_all: bool,
    /// Notes the backlinks index reads again (`index_rescan`: compare every note).
    pub notes: Vec<PathBuf>,
    pub index_rescan: bool,
    /// Open notes (tab indexes) read again.
    pub check: BTreeSet<usize>,
    /// Open notes renamed or moved by another program: their new paths.
    pub moved: Vec<(usize, PathBuf)>,
    /// The renames that took an open note along, in the order they happened.
    pub followed: Vec<(PathBuf, PathBuf)>,
    /// Non-hidden renames within the library roots, for repair suggestions.
    pub renames: Vec<(PathBuf, PathBuf)>,
    /// Folders whose own index changed, inside a library folder: their
    /// heading is their name in the folder above, which lists again only if
    /// that row changed (#T301).
    pub headings: BTreeSet<PathBuf>,
    /// Entries created, deleted or renamed (both names of a rename), in
    /// hidden folders and outside the library too: the cached badges of
    /// missing index entries that counted one of them, at any distance, are
    /// checked again (#T330, #T335, #T349).
    pub structural: Vec<PathBuf>,
    /// Entries created, deleted or renamed in the library that may be
    /// folders: a look off the UI thread finds whether one is a folder or
    /// held indexed notes, and then the index compares every note (#T352).
    pub unsure: Vec<PathBuf>,
}

/// Whether `p` lies in a hidden or software folder of `root`, or is such an
/// entry (`.git`, `node_modules`, our own `.marklore-*.tmp` saves): those
/// changes are not the library's.
fn hidden(root: &Path, p: &Path) -> bool {
    let depth = p.components().count().saturating_sub(root.components().count());
    let parts: Vec<_> = p.components().collect();
    parts[parts.len() - depth..].iter().any(|c| skipped_name(&c.as_os_str().to_string_lossy()))
}

/// Electron's rules for a batch (`library-watch.mjs`): a created, deleted or
/// renamed entry lists its folder again, and so does an edited folder index
/// (its order); notes are read again for the index, and something that may
/// be a folder renamed or deleted makes the index look at every note: a
/// name without an extension at once, any other after a look off the UI
/// thread (`unsure`).
pub fn plan(batch: &Batch, roots: &[PathBuf], tabs: &[PathBuf]) -> Plan {
    let mut out = Plan::default();
    if batch.rescan {
        out.relist_all = true;
        out.index_rescan = true;
        out.check = (0..tabs.len()).collect();
    }
    for (f, t) in &batch.renames {
        if roots.iter().any(|r| is_within(r, f) && !hidden(r, f))
            && roots.iter().any(|r| is_within(r, t) && !hidden(r, t))
        {
            out.renames.push((f.clone(), t.clone()));
        }
    }
    for c in &batch.changes {
        let name = c.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if c.action != Action::Modified {
            out.structural.push(c.path.clone());
        }
        if let Some(root) = roots.iter().find(|r| is_within(r, &c.path)) {
            if !hidden(root, &c.path) {
                if c.action != Action::Modified || is_index_name(&name) {
                    if let Some(parent) = c.path.parent() {
                        out.relist.insert(parent.to_path_buf());
                        // A folder's index heading is its name in its parent's list.
                        if is_index_name(&name) && parent.parent().is_some_and(|g| is_within(root, g)) {
                            out.headings.insert(parent.to_path_buf());
                        }
                    }
                }
                if c.action != Action::Modified && !is_note_file(&name) && Path::new(&name).extension().is_none() {
                    out.index_rescan = true;
                } else {
                    if c.action != Action::Modified && !out.unsure.contains(&c.path) {
                        out.unsure.push(c.path.clone());
                    }
                    if is_note_file(&name) && !out.notes.contains(&c.path) {
                        out.notes.push(c.path.clone());
                    }
                }
            }
        }
        for (i, t) in tabs.iter().enumerate() {
            if t.as_os_str().is_empty() {
                continue;
            }
            // A folder deleted or renamed takes the notes in it along.
            if same_path(t, &c.path) || (c.action != Action::Modified && is_within(&c.path, t)) {
                out.check.insert(i);
            }
        }
    }
    let mut now = tabs.to_vec();
    for (f, to) in &batch.renames {
        let step = [(f.to_string_lossy().into_owned(), to.to_string_lossy().into_owned())];
        let mut took = false;
        for p in &mut now {
            let old = p.to_string_lossy().into_owned();
            if !old.is_empty() && batch.twins.under(&old, &step[0].0) {
                *p = PathBuf::from(batch.twins.moved_path(&old, &step));
                took = true;
            }
        }
        if took {
            out.followed.push((f.clone(), to.clone()));
        }
    }
    for (i, (p, t)) in now.into_iter().zip(tabs).enumerate() {
        if p != *t {
            out.moved.push((i, p));
            out.check.insert(i);
        }
    }
    out
}

/// Computes folder and note invalidations for open index views directly from
/// watcher events, regardless of library roots or search exclusions.
pub fn index_changes_for_batch(
    batch: &Batch,
    index_folders: &[PathBuf],
) -> Vec<crate::backlinks::LibraryChange> {
    if index_folders.is_empty() {
        return Vec::new();
    }
    if batch.rescan {
        return vec![crate::backlinks::LibraryChange::All];
    }
    let mut dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut notes: Vec<PathBuf> = Vec::new();
    for c in &batch.changes {
        if c.action != Action::Modified
            && index_folders.iter().any(|f| is_within(&c.path, f))
        {
            return vec![crate::backlinks::LibraryChange::All];
        }
        if !index_folders
            .iter()
            .any(|f| is_within(f, &c.path) && !hidden(f, &c.path))
        {
            continue;
        }
        let name = c
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if c.action != Action::Modified || is_index_name(&name) {
            if let Some(parent) = c.path.parent() {
                dirs.insert(parent.to_path_buf());
            }
        }
        if is_note_file(&name) && !notes.contains(&c.path) {
            notes.push(c.path.clone());
        }
    }
    let mut out = Vec::new();
    if !dirs.is_empty() {
        out.push(crate::backlinks::LibraryChange::Folders(
            dirs.into_iter().collect(),
        ));
    }
    if !notes.is_empty() {
        out.push(crate::backlinks::LibraryChange::Notes(notes));
    }
    out
}

/// A note's file as read again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disk {
    Text(String),
    Missing,
    Error(String),
}

pub fn read_disk(path: &Path) -> Disk {
    match marklore_core::library::read_text_capped(path) {
        Ok(t) => Disk::Text(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Disk::Missing,
        Err(e) => Disk::Error(e.to_string()),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// The disk has what the note was opened or saved with.
    Unchanged,
    /// No unsaved edits: the disk's text replaces the note.
    Reload,
    /// Unsaved edits: they stay, and the conflict bar offers the disk's text.
    Conflict,
    /// The file is gone: the tab keeps the text.
    Missing,
    Unreadable(String),
}

/// Pure check for whether an editor has unsaved edits or an uncommitted inline
/// editor / IME composition that external auto-reload must not overwrite.
pub(crate) fn is_sync_dirty(
    dirty: bool,
    ime: bool,
    prop_editing: bool,
    math_pop: bool,
    block_edit: bool,
    source_ime: bool,
    source_pending: bool,
) -> bool {
    dirty || ime || prop_editing || math_pop || block_edit || source_ime || source_pending
}

/// Non-blocking O(1) dirty check used by external disk sync (`apply_disk_inner`)
/// so a big note's AST is never serialized on the UI thread and active inline
/// editors are preserved as conflicts instead of being wiped.
pub(crate) fn editor_dirty_for_sync(e: &Editor, cx: &App) -> bool {
    is_sync_dirty(
        e.is_dirty(),
        e.marked.is_some() || e.has_composition_before(),
        e.prop_card.editing.is_some(),
        e.math_pop.is_some(),
        e.has_pending_index_input(),
        e.modes.source.as_ref().is_some_and(|src| src.read(cx).marked.is_some()),
        e.modes.source_pending(),
    ) || e.image_box_typed(cx)
}

/// Electron's `runCheckDisk`: `base` is the text the note was last read or
/// saved with, `has_changes` whether it has unsaved edits.
pub fn decide(disk: &Disk, base: &str, has_changes: bool) -> Decision {
    match disk {
        Disk::Missing => Decision::Missing,
        Disk::Error(e) => Decision::Unreadable(e.clone()),
        Disk::Text(t) if t == base => Decision::Unchanged,
        Disk::Text(_) if has_changes => Decision::Conflict,
        Disk::Text(_) => Decision::Reload,
    }
}

/// Toast message shown for an explicit `Ctrl+R` or tab-menu refresh (`src/document-sync.js`).
pub fn manual_refresh_toast(decision: &Decision, file_name: &str) -> Option<String> {
    match decision {
        Decision::Unchanged => Some(t("已是磁盘最新版本").into()),
        Decision::Reload => Some(t("已从磁盘刷新").into()),
        Decision::Conflict => None,
        Decision::Missing => Some(tf!("保留当前内容：{file_name} 已不在磁盘上", file_name => file_name)),
        Decision::Unreadable(e) => Some(tf!("保留当前内容：{e}", e => e)),
    }
}

/// Toast message for a disk check (`src/document-sync.js:140-162`).
/// Manual refreshes (`Ctrl+R` and tab menu `"刷新文件"`) show their toast even
/// when the target tab is inactive; background checks toast only on the active tab.
pub fn disk_refresh_toast(
    decision: &Decision,
    file_name: &str,
    manual: bool,
    active: bool,
    first_missing: bool,
) -> Option<String> {
    if manual {
        return manual_refresh_toast(decision, file_name);
    }
    if !active {
        return None;
    }
    match decision {
        Decision::Missing if first_missing => Some(tf!("保留当前内容：{file_name} 已不在磁盘上", file_name => file_name)),
        Decision::Unreadable(e) => Some(tf!("保留当前内容：{e}", e => e)),
        _ => None,
    }
}

/// Computes the set of `(folder, recursive)` watcher entries for the library
/// roots and any open tabs outside those roots (including loaded subfolders of
/// standalone index views).
pub fn desired_disk_watches(
    roots: &[PathBuf],
    tabs: &[(PathBuf, bool, Vec<PathBuf>)],
) -> BTreeSet<(PathBuf, bool)> {
    let mut want: BTreeSet<(PathBuf, bool)> = roots.iter().map(|r| (r.clone(), true)).collect();
    for (path, is_index, subfolders) in tabs {
        if !roots.iter().any(|r| is_within(r, path)) {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                want.insert((parent.to_path_buf(), false));
            }
        }
        if *is_index {
            for sub in subfolders {
                if !sub.as_os_str().is_empty() && !roots.iter().any(|r| is_within(r, sub)) {
                    want.insert((sub.clone(), false));
                }
            }
        }
    }
    want
}

/// Folders listed in the tree outside the library are watched each alone,
/// at most this many, so an edit to a listed subfolder's index reaches its
/// badge (#T356).
const MAX_OUTSIDE_WATCHES: usize = 32;

fn watch_key(path: &Path) -> String {
    marklore_core::backlinks::path_key(path).trim_end_matches('/').to_string()
}

/// Whether a target path key is covered by a watched folder in `watched`:
/// recursive watches skip paths traversing a symlinked directory (`via_link`),
/// and when a folder is compared with its last look instead of reported by the
/// system (`!reports_hidden`, `Watcher::reports_hidden`) hidden/ignored segments;
/// non-recursive watches cover direct children only (and non-hidden ones when
/// `!reports_hidden`) (#T358, #T368).
fn target_covered(
    watched: &[(String, bool)],
    key: &str,
    via_link: bool,
    reports_hidden: bool,
) -> bool {
    watched.iter().any(|(w, recursive)| {
        let Some(rest) = key.strip_prefix(w.as_str()).and_then(|r| r.strip_prefix('/')) else {
            return false;
        };
        if *recursive {
            !via_link && (reports_hidden || !rest.split('/').any(skipped_name))
        } else {
            !rest.contains('/') && (reports_hidden || !skipped_name(rest))
        }
    })
}

/// Whether a library watch covers a directory listed by the tree, which does
/// not follow links when listing directories. Keeps polling-based hidden-folder
/// exclusions so a cached skipped folder retains a direct watch if the library
/// root falls back to polling.
pub(crate) fn library_watch_coverage(roots: &[PathBuf]) -> impl Fn(&Path) -> bool {
    let watched: Vec<_> = roots.iter().map(|root| (watch_key(root), true)).collect();
    move |folder| {
        let key = watch_key(folder);
        watched.iter().any(|(root, _)| root == &key) || target_covered(&watched, &key, false, false)
    }
}

/// The paths of `targets` that no folder of `want` reports, keyed by
/// `(path, rule)` with each caller's newest observation generation per outcome
/// so disagreeing or fresher checks are never overwritten (#T358, #T368).
pub fn uncovered_targets<'a>(
    want: &BTreeSet<(PathBuf, bool)>,
    reports_hidden: bool,
    targets: impl Iterator<Item = (&'a Path, TargetRule, Option<bool>, u64, bool)>,
) -> BTreeMap<(PathBuf, TargetRule), TargetExpect> {
    let watched: Vec<(String, bool)> = want.iter().map(|(w, recursive)| (watch_key(w), *recursive)).collect();
    let mut out: BTreeMap<(PathBuf, TargetRule), TargetExpect> = BTreeMap::new();
    for (path, rule, exists, obs_gen, via_link) in targets {
        let k = watch_key(path);
        if !target_covered(&watched, &k, via_link, reports_hidden) {
            out.entry((path.to_path_buf(), rule)).or_default().observe(exists, obs_gen);
        }
    }
    out
}

/// The folders a batch lists again outside the library, in the folder the
/// tree shows for a note open there (`outside`): an entry's folder when it
/// is created, deleted or renamed, or is that folder's index; and, for an
/// index, the folder above, whose row shows its heading (#T356). Any change
/// right in `outside` lists it again (a note's title is its row).
fn outside_relist(outside: &Path, roots: &[PathBuf], changes: &[crate::watch::Change]) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    for c in changes {
        if same_path(&c.path, outside)
            || !is_within(outside, &c.path)
            || hidden(outside, &c.path)
            || roots.iter().any(|r| is_within(r, &c.path))
        {
            continue;
        }
        let Some(parent) = c.path.parent() else { continue };
        let index = c.path.file_name().is_some_and(|n| is_index_name(&n.to_string_lossy()));
        if same_path(parent, outside) || c.action != Action::Modified || index {
            out.insert(parent.to_path_buf());
        }
        if index && let Some(above) = parent.parent().filter(|a| is_within(outside, a)) {
            out.insert(above.to_path_buf());
        }
    }
    out
}

/// A folder's row in the folder above, as the tree lists it now: an edit
/// of the folder's index lists the folder above again only when this row
/// changes (#T301), not each sibling for every index edit.
struct ParentRow {
    parent: PathBuf,
    folder: PathBuf,
    /// Whether the index above lists the folder: only then its row shows a
    /// page count (#T320).
    listed: bool,
    label: String,
    page_count: Option<usize>,
    /// Its index badge while the folder is closed (None: it is open, and its
    /// own listing shows the badge).
    index: Option<Option<(String, usize)>>,
}

impl ParentRow {
    fn shown(tree: &crate::tree::Tree, folder: &Path, relisted: &BTreeSet<PathBuf>) -> Option<Self> {
        let parent = folder.parent()?;
        if relisted.iter().any(|f| same_path(f, parent)) {
            return None;
        }
        let (entries, ..) = tree.cached_folder_snapshot(parent)?;
        let entry = entries.iter().find(|e| e.directory && same_path(&e.path, folder))?;
        let index = tree
            .cached_folder_snapshot(folder)
            .is_none()
            .then(|| tree.folder_index_info(folder).map(|(name, missing)| (name.to_string(), missing)));
        Some(Self {
            parent: parent.to_path_buf(),
            folder: folder.to_path_buf(),
            listed: tree.folder_listed_in(parent, folder),
            label: entry.label.clone(),
            page_count: entry.page_count,
            index,
        })
    }

    /// Reads the folder's index once (off the UI thread): whether its row
    /// differs, compared as the listing above would show it.
    fn changed(&self) -> bool {
        let now = marklore_core::library::folder_row_meta(&self.folder, self.listed);
        now.label != self.label
            || now.page_count != self.page_count
            || self.index.as_ref().is_some_and(|shown| *shown != now.index)
    }
}

/// What a batch's structural changes ask of the cached badges of missing
/// index entries (#T335): the folders to list again now, which were
/// themselves renamed, replaced or deleted, and the badges to look at first,
/// which list again only if one of their entries came or went. Folders
/// listed again by the batch itself are left out.
fn split_badge_work(
    work: crate::tree::BadgeWork,
    relisted: &BTreeSet<PathBuf>,
) -> (Vec<PathBuf>, Vec<crate::tree::BadgeCheck>) {
    let skip = |f: &Path| relisted.iter().any(|r| same_path(r, f));
    let now = work.relist.into_iter().filter(|f| !skip(f)).collect();
    let look = work.looks.into_iter().filter(|c| !skip(&c.folder)).collect();
    (now, look)
}

/// Whether one of `paths` is a folder, or held notes the index knows (a
/// folder deleted or renamed away): a look at each path and one pass over
/// the index's notes, off the UI thread (#T352). The paths are looked at
/// before the index is locked, so a slow disk never holds up its writers.
fn folder_changed(paths: &[PathBuf], store: &std::sync::RwLock<marklore_index::store::Store>) -> bool {
    if paths.iter().any(|p| p.is_dir()) {
        return true;
    }
    let store = store.read().unwrap_or_else(|e| e.into_inner());
    held_indexed_notes(paths, store.notes.values().map(|n| n.path.as_str()))
}

/// Whether one of `paths` held notes the index knows.
fn held_indexed_notes<'a>(paths: &[PathBuf], notes: impl Iterator<Item = &'a str>) -> bool {
    let keys: HashSet<String> =
        paths.iter().map(|p| marklore_core::backlinks::path_key(p).trim_end_matches('/').to_string()).collect();
    notes.into_iter().any(|note| {
        let key = marklore_core::backlinks::path_key(Path::new(note));
        // Strictly under one of the paths: an ancestor of the note.
        let mut k = key.as_str();
        while let Some(i) = k.rfind('/') {
            k = &k[..i];
            if keys.contains(k) {
                return true;
            }
        }
        false
    })
}

impl Shell {
    /// What listings and probes that landed ask for again (#T352).
    /// The folders listed and the entries counted may have changed: what is
    /// watched and polled follows them (#T356, #T358).
    pub(crate) fn recheck_badges(&mut self, again: crate::tree::Rechecks, cx: &mut Context<Self>) {
        if again.follow_disk {
            self.follow_disk(cx);
        }
        if again.is_empty() {
            return;
        }
        if !again.relist.is_empty()
            && let Some(tree) = self.tree.as_mut()
        {
            tree.relist(Some(again.relist), cx);
        }
        self.refresh_parent_rows(Vec::new(), again.looks, cx);
    }

    /// Looks off the UI thread at entries a batch created, deleted or
    /// renamed that may be folders: if one is, the index compares every
    /// note, and what was cached for the notes in it is read again.
    fn check_unsure(&mut self, unsure: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(lib) = self.library_index.clone() else { return };
        let store = lib.read(cx).store();
        let look = cx.background_executor().spawn(async move { folder_changed(&unsure, &store) });
        cx.spawn(async move |this, cx| {
            if !look.await {
                return;
            }
            let _ = this.update(cx, |shell, cx| {
                if let Some(lib) = shell.library_index.clone() {
                    lib.update(cx, |l, cx| l.disk_changed(None, cx));
                }
                shell.note_peek().clone().update(cx, |pk, cx| pk.on_disk_changed(None, cx));
                crate::breadcrumb::invalidate_breadcrumb_cache(None);
                if let Some(ed) = shell.editor().cloned() {
                    crate::breadcrumb::refresh_active_breadcrumb_if_stale(&ed, shell.roots(), cx);
                }
            });
        })
        .detach();
    }

    /// Lists again the folders above `rows` whose row an index edit changed,
    /// and the folders of `badges` one of whose entries came or went.
    fn refresh_parent_rows(&mut self, rows: Vec<ParentRow>, badges: Vec<crate::tree::BadgeCheck>, cx: &mut Context<Self>) {
        if rows.is_empty() && badges.is_empty() {
            return;
        }
        let read = cx.background_executor().spawn(async move {
            let mut parents: Vec<PathBuf> = Vec::new();
            for row in rows {
                if !parents.iter().any(|p| same_path(p, &row.parent)) && row.changed() {
                    parents.push(row.parent);
                }
            }
            for check in badges {
                if !parents.iter().any(|p| same_path(p, &check.folder)) && check.stale() {
                    parents.push(check.folder);
                }
            }
            parents
        });
        cx.spawn(async move |this, cx| {
            let parents = read.await;
            if parents.is_empty() {
                return;
            }
            let _ = this.update(cx, |shell, cx| {
                if let Some(tree) = shell.tree.as_mut() {
                    tree.relist(Some(parents), cx);
                }
            });
        })
        .detach();
    }
    /// Leaves a test's batches as the only news from the disk.
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn stop_disk_watch(&mut self) {
        self.disk.watcher = None;
        self.disk._task = None;
        self.disk.held_batch = None;
        self.disk.held_rename_timer = None;
    }

    /// Starts following the library and the open notes' folders.
    pub(crate) fn start_disk_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (watcher, inbox): (Watcher, Inbox) = Watcher::new();
        self.disk.watcher = Some(watcher);
        self.follow_disk(cx);
        self.disk._task = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(batch) = inbox.next().await {
                if this.update_in(cx, |shell, window, cx| shell.on_disk_batch(batch, window, cx)).is_err() {
                    break;
                }
            }
        }));
    }

    pub(crate) fn roots(&self) -> Vec<PathBuf> {
        self.tree.iter().flat_map(|tree| tree.roots.paths()).map(Path::to_owned).collect()
    }

    /// The library recursively, and the folder of each note open outside it
    /// plus any loaded subfolders of open standalone index views, and the
    /// folders the tree lists outside the library (#T356). Link targets
    /// that none of these report, which the tree's badges or an index
    /// page's marks checked, are looked at one by one (#T358).
    /// Applies structural changes to cached tree badges (relisting
    /// `extra_folders` plus directly hit badges and probing dependent badges)
    /// and open index views. Shared by `on_disk_batch` and poll-to-watch
    /// handoff (#T335, #T368).
    fn apply_structural_refresh(
        &mut self,
        structural: &[PathBuf],
        extra_folders: BTreeSet<PathBuf>,
        relist_all: bool,
        parent_rows: Vec<ParentRow>,
        ix_changes: &[crate::backlinks::LibraryChange],
        cx: &mut Context<Self>,
    ) {
        let mut badge_looks = Vec::new();
        if let Some(tree) = self.tree.as_mut() {
            if relist_all {
                tree.relist(None, cx);
            } else {
                // Before this batch's listings start: those under way now
                // look at the change when they land.
                let (now, look) = split_badge_work(tree.badge_work(structural), &extra_folders);
                badge_looks = look;
                let folders: Vec<PathBuf> = extra_folders.into_iter().chain(now).collect();
                if !folders.is_empty() {
                    tree.relist(Some(folders), cx);
                }
            }
        }
        self.refresh_parent_rows(parent_rows, badge_looks, cx);
        if !ix_changes.is_empty() || !structural.is_empty() {
            for tab in &self.tabs {
                if !tab.untitled && let Some(ed) = tab.editor() && ed.read(cx).is_index_view() {
                    let ch = ix_changes.to_vec();
                    ed.update(cx, |e, cx| {
                        if !ch.is_empty() {
                            e.invalidate_index_from_changes(&ch, cx);
                        }
                        // A link to a folder elsewhere is checked where the change is.
                        e.recheck_index_link_targets(structural, cx);
                    });
                }
            }
        }
    }

    pub(crate) fn follow_disk(&mut self, cx: &mut Context<Self>) {
        if self.disk.watcher.is_none() {
            return;
        }
        #[cfg(test)]
        {
            self.disk.follow_disk_calls += 1;
        }
        let roots = self.roots();
        let mut tabs: Vec<(PathBuf, bool, Vec<PathBuf>)> = self
            .tabs
            .iter()
            .filter(|t| !t.untitled && !t.is_start())
            .map(|t| {
                if let Some(ed) = t.editor().map(|e| e.read(cx)) {
                    let watch_path = if ed.is_generated_index() {
                        t.path.join("_")
                    } else {
                        t.path.clone()
                    };
                    (watch_path, ed.is_index_view(), ed.loaded_index_subfolders())
                } else {
                    let watch_path = if t.is_generated_folder(cx) {
                        t.path.join("_")
                    } else {
                        t.path.clone()
                    };
                    (watch_path, false, Vec::new())
                }
            })
            .collect();
        tabs.extend(self.nav_history.paths().into_iter().map(|p| (p, false, Vec::new())));
        let mut want = desired_disk_watches(&roots, &tabs);
        let index_targets: Vec<(PathBuf, TargetRule, Option<bool>, u64, bool)> = self
            .tabs
            .iter()
            .filter_map(|t| t.editor())
            .flat_map(|e| e.read(cx).index_link_targets())
            .collect();
        if let Some(tree) = &self.tree
            && let Some(outside) = &tree.outside
        {
            let covered = library_watch_coverage(&roots);
            if !covered(outside) {
                want.insert((outside.clone(), false));
            }
            want.extend(
                tree.outside_watched_folders(outside, MAX_OUTSIDE_WATCHES, covered)
                    .into_iter()
                    .map(|f| (f, false)),
            );
        }
        let all_targets: Vec<(&Path, TargetRule, Option<bool>, u64, bool)> = index_targets
            .iter()
            .map(|(p, rule, was, obs_gen, via)| (p.as_path(), rule.clone(), *was, *obs_gen, *via))
            .chain(
                self.tree
                    .iter()
                    .flat_map(|t| t.badge_targets())
                    .map(|(p, was, via, obs_gen)| (p, TargetRule::Badge, was, obs_gen, via)),
            )
            .collect();
        let mut reports_hidden = false;
        let dropped = if let Some(w) = self.disk.watcher.as_mut() {
            w.follow(&want);
            reports_hidden = w.reports_hidden();
            let (covered, pending) = w.poll_coverage();
            let polled = uncovered_targets(&covered, reports_hidden, all_targets.iter().map(|(p, r, w, g, v)| (*p, r.clone(), *w, *g, *v)));
            if !pending.is_empty() && !polled.is_empty() && self.disk.handoff.is_none() {
                let wait = cx.background_executor().spawn(async move {
                    for start in pending {
                        start.wait();
                    }
                });
                self.disk.handoff = Some(cx.spawn(async move |this, cx| {
                    wait.await;
                    let _ = this.update(cx, |shell, cx| {
                        shell.disk.handoff = None;
                        // Recompute against live tabs and watches, including
                        // the final structural recheck for dropped targets.
                        shell.follow_disk(cx);
                    });
                }));
            }
            w.poll_targets(polled)
        } else {
            Vec::new()
        };
        if dropped.is_empty() {
            return;
        }
        // Targets moving from polling into a watched folder may have changed
        // before the new directory watch took its baseline: recheck once (#T368).
        let watched: Vec<(String, bool)> = want.iter().map(|(w, rec)| (watch_key(w), *rec)).collect();
        let still_covered: HashSet<String> = all_targets
            .iter()
            .filter(|(p, _, _, _, via)| target_covered(&watched, &watch_key(p), *via, reports_hidden))
            .map(|(p, _, _, _, _)| watch_key(p))
            .collect();
        let handoff: Vec<PathBuf> = dropped.into_iter().filter(|p| still_covered.contains(&watch_key(p))).collect();
        if !handoff.is_empty() {
            self.apply_structural_refresh(&handoff, BTreeSet::new(), false, Vec::new(), &[], cx);
        }
    }

    // The first slots retain tab indices. History-only paths take part in
    // replace-save detection and in the very same ordered rename plan.
    fn tab_disk_paths(&self) -> Vec<PathBuf> {
        self.tabs.iter()
            .map(|t| if t.is_start() || t.untitled { PathBuf::new() } else { t.path.clone() })
            .collect()
    }

    fn known_disk_paths(&self) -> Vec<PathBuf> {
        use marklore_core::backlinks::path_key;
        let mut paths = self.tab_disk_paths();
        let mut seen: HashSet<_> = paths.iter().map(|p| path_key(p)).collect();
        paths.extend(self.nav_history.paths().into_iter().filter(|p| seen.insert(path_key(p))));
        paths
    }

    pub(crate) fn on_disk_batch(&mut self, mut batch: Batch, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(HeldRenames { raw: mut held, .. }) = self.disk.held_batch.take() {
            if batch.rescan && batch.changes.is_empty() && batch.renames.is_empty() {
                self.disk.held_rename_timer = None;
                let paths = self.known_disk_paths();
                let lost_open: BTreeSet<usize> = paths
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| {
                        !p.as_os_str().is_empty()
                            && crate::watch::has_open_note_rename(&held, std::slice::from_ref(p))
                    })
                    .map(|(i, _)| i)
                    .collect();
                return self.apply_disk_batch(batch, paths, lost_open, window, cx);
            }
            held.extend(batch);
            batch = held;
        }
        if batch.renames.is_empty() {
            return self.apply_disk_batch(batch, self.tab_disk_paths(), BTreeSet::new(), window, cx);
        }
        let known = self.known_disk_paths();
        let mut filtered = batch.clone();
        let uncertain = crate::watch::filter_replace_save_renames(&mut filtered, &known);
        let waits = known.iter().enumerate().any(|(i, p)| {
            !uncertain.contains(&i) && crate::watch::has_open_note_rename(&filtered, std::slice::from_ref(p))
        });
        if !waits {
            self.disk.held_rename_timer = None;
            return self.apply_disk_batch(filtered, known, uncertain, window, cx);
        }
        self.disk.held_batch = Some(HeldRenames { raw: batch, filtered, paths: known, uncertain });
        // A later batch does not start the time again.
        if self.disk.held_rename_timer.is_none() {
            self.disk.held_rename_timer = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(RENAME_HOLD).await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    shell.disk.held_rename_timer = None;
                    if let Some(held) = shell.disk.held_batch.take() {
                        let paths = shell.known_disk_paths();
                        let (filtered, uncertain) = if paths == held.paths {
                            (held.filtered, held.uncertain)
                        } else {
                            let mut raw = held.raw;
                            let uncertain = crate::watch::filter_replace_save_renames(&mut raw, &paths);
                            (raw, uncertain)
                        };
                        shell.apply_disk_batch(filtered, paths, uncertain, window, cx);
                    }
                });
            }));
        }
    }

    /// Whether a held batch still has to say where the note at `path` went.
    pub(crate) fn rename_held(&self, path: &Path) -> bool {
        self.disk.held_batch.as_ref().is_some_and(|held| {
            held.raw.renames.iter().any(|(from, to)| {
                !same_path(from, to) && is_within(from, path)
            })
        })
    }

    fn apply_disk_batch(
        &mut self,
        batch: Batch,
        paths: Vec<PathBuf>,
        uncertain: BTreeSet<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload_changed_images(&batch, cx);
        let roots = self.roots();
        let certain_paths: Vec<PathBuf> = paths
            .iter()
            .enumerate()
            .map(|(i, p)| if uncertain.contains(&i) { PathBuf::new() } else { p.clone() })
            .collect();
        let mut plan = plan(&batch, &roots, &certain_paths);
        plan.check.retain(|i| *i < self.tabs.len() && !uncertain.contains(i));
        for &i in &uncertain {
            if let Some((id, ed)) = self
                .tabs
                .get(i)
                .filter(|t| !t.is_generated_folder(cx))
                .and_then(|t| Some((t.editor_id()?, t.editor().cloned()?)))
            {
                ed.update(cx, |e, _| e.forget_saved_identity());
                self.apply_disk(id, Disk::Missing, window, cx);
            }
        }
        let mut moved_pairs: Vec<_> = plan.moved.iter().map(|(i, to)| (paths[*i].clone(), to.clone())).collect();
        self.nav_history.follow_moves(|path| {
            let same = |from: &Path| {
                same_path(from, path) && batch.twins.under(&path.to_string_lossy(), &from.to_string_lossy())
            };
            moved_pairs.iter().find(|(from, _)| same(from)).map(|(_, to)| to.clone())
        });
        plan.moved.retain(|(i, _)| *i < self.tabs.len());
        let mut moved_lazy_index_ids = Vec::new();
        let mut root_changed = false;
        for (ix, to) in &plan.moved {
            let next_root = self.library_root_for(to).map(Path::to_owned);
            let tab = &mut self.tabs[*ix];
            if let Some(ed) = tab.editor().cloned() {
                tab.path = to.clone();
                let to = to.clone();
                ed.update(cx, |e, cx| {
                    if e.library_root != next_root {
                        root_changed = true;
                    }
                    e.set_file_path_with_root(to, next_root, cx);
                });
                tab.invalidate_index_heading();
                tab.sync_index_heading(cx);
                self.attach_missing_library_index(&ed, cx);
            } else if tab.is_lazy() {
                let was_index = tab.is_index_page();
                tab.remap_lazy_path(to.clone());
                let is_index = tab.is_index_page();
                if was_index || is_index {
                    if let Some(fd) = tab.lazy_state().and_then(|st| st.file_draft.as_ref()) {
                        tab.index_heading = is_index
                            .then(|| marklore_core::treeops::leading_heading(&fd.text).map(|h| h.title))
                            .flatten();
                    } else if !is_index {
                        tab.index_heading = None;
                    } else {
                        moved_lazy_index_ids.push(tab.id);
                    }
                }
            }
        }
        self.reread_lazy_headings(&batch, &moved_lazy_index_ids, cx);
        // One at a time: a second rename may start where the first one ended.
        for (from, to) in &plan.followed {
            let step = [(from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned())];
            crate::treedialogs::remap_queued_paths(self, &step, &batch.twins, cx);
        }
        for step in &batch.renames {
            self.note_peek().clone().update(cx, |pk, cx| pk.on_paths_moved(std::slice::from_ref(step), &batch.twins, cx));
        }
        if !moved_pairs.is_empty() {
            if root_changed {
                self.sync_library_services(cx);
            }
            self.follow_active_tree(cx);
            self.recent_moved(&moved_pairs, &batch.twins, cx);
            self.follow_disk(cx);
            self.schedule_session_save(cx);
            cx.notify();
        } else if batch.rescan {
            // A folder may now be watched another way than before.
            self.follow_disk(cx);
        }
        let mut extra_folders = BTreeSet::new();
        let mut parent_rows = Vec::new();
        let mut moved_tree_dirs = Vec::new();
        if !batch.renames.is_empty() {
            for (f, t) in &batch.renames {
                let step = [(f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned())];
                crate::tree::remap_name_prompt(&mut self.tree_dialog, &step, &batch.twins);
            }
            if let Some(tree) = self.tree.as_mut() {
                moved_tree_dirs = tree.follow_moves(&batch.renames, &batch.twins);
            }
        }
        if !plan.relist_all && let Some(tree) = self.tree.as_ref() {
            extra_folders = plan.relist.clone();
            extra_folders.extend(moved_tree_dirs);
            if let Some(outside) = &tree.outside {
                extra_folders.extend(outside_relist(outside, &roots, &batch.changes));
            }
            parent_rows = plan
                .headings
                .iter()
                .filter_map(|folder| ParentRow::shown(tree, folder, &extra_folders))
                .collect();
        }
        let index_folders: Vec<PathBuf> = self
            .tabs
            .iter()
            .filter(|t| !t.untitled && t.editor().is_some_and(|e| e.read(cx).is_index_view()))
            .filter_map(|t| {
                if t.is_generated_folder(cx) {
                    Some(t.path.clone())
                } else {
                    t.path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(Path::to_path_buf)
                }
            })
            .collect();
        let ix_changes = index_changes_for_batch(&batch, &index_folders);
        self.apply_structural_refresh(&plan.structural, extra_folders, plan.relist_all, parent_rows, &ix_changes, cx);
        if let Some(lib) = self.library_index.clone() {
            if !plan.renames.is_empty() {
                let renames = plan.renames.clone();
                lib.update(cx, |l, _| l.record_renames(&renames, &batch.twins));
            }
            if plan.index_rescan {
                lib.update(cx, |l, cx| l.disk_changed(None, cx));
            } else {
                if !plan.notes.is_empty() {
                    let notes = plan.notes.clone();
                    lib.update(cx, |l, cx| l.disk_changed(Some(notes), cx));
                }
                if !plan.unsure.is_empty() {
                    self.check_unsure(plan.unsure.clone(), cx);
                }
            }
            if plan.relist_all {
                lib.update(cx, |l, cx| l.on_folders_changed(None, cx));
            } else if !plan.relist.is_empty() {
                let dirs: Vec<PathBuf> = plan.relist.iter().cloned().collect();
                lib.update(cx, |l, cx| l.on_folders_changed(Some(dirs), cx));
            }
        }
        if plan.relist_all || plan.index_rescan {
            self.note_peek().clone().update(cx, |pk, cx| pk.on_disk_changed(None, cx));
        } else if !plan.notes.is_empty() || !plan.relist.is_empty() {
            let mut changed: Vec<PathBuf> = plan.notes.clone();
            changed.extend(plan.relist.iter().cloned());
            self.note_peek().clone().update(cx, |pk, cx| pk.on_disk_changed(Some(&changed), cx));
        }
        let mut bc_changed = false;
        if plan.relist_all || plan.index_rescan {
            crate::breadcrumb::invalidate_breadcrumb_cache(None);
            bc_changed = true;
        } else if !plan.relist.is_empty() || !plan.notes.is_empty() || !moved_pairs.is_empty() {
            let mut paths: Vec<PathBuf> = plan.relist.iter().cloned().collect();
            paths.extend(plan.notes.iter().cloned());
            for (from, to) in &moved_pairs {
                paths.push(from.clone());
                paths.push(to.clone());
            }
            crate::breadcrumb::invalidate_breadcrumb_cache(Some(&paths));
            bc_changed = true;
        }
        if bc_changed && let Some(ed) = self.editor().cloned() {
            crate::breadcrumb::refresh_active_breadcrumb_if_stale(&ed, roots.clone(), cx);
        }
        if plan.relist_all
            || plan.index_rescan
            || !plan.relist.is_empty()
            || !plan.notes.is_empty()
            || !plan.structural.is_empty()
        {
            let mut dirs: Vec<PathBuf> = plan.relist.iter().cloned().collect();
            for p in &plan.structural {
                if let Some(par) = p.parent() {
                    dirs.push(par.to_path_buf());
                }
                dirs.push(p.clone());
            }
            let notes = plan.notes.clone();
            let all = plan.relist_all || plan.index_rescan;
            self.start_contents.update(cx, |sc, cx| sc.on_disk_changes(all, &dirs, &notes, cx));
        }
        let check: Vec<(EntityId, PathBuf, u64)> = plan
            .check
            .iter()
            .filter_map(|&i| self.tabs.get(i))
            .filter(|t| !t.untitled && !t.is_generated_folder(cx))
            .filter_map(|t| Some((t.editor_id()?, t.path.clone(), t.editor()?.read(cx).saved_rev())))
            .collect();
        let had_moves = !plan.moved.is_empty();
        moved_pairs.truncate(plan.moved.len());
        if check.is_empty() && !had_moves {
            self.disk.batches += 1;
            return;
        }
        let ai_store = had_moves.then(|| self.ai_marks.store().clone());
        let twins = batch.twins;
        let read = cx.background_executor().spawn(async move {
            let ai_err = ai_store
                .and_then(|s| crate::treedialogs::sync_ai_moves(&s, &moved_pairs, &twins, &roots));
            let disks = check.into_iter().map(|(id, p, rev)| (id, read_disk(&p), p, rev)).collect::<Vec<_>>();
            (ai_err, disks)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (ai_err, results) = read.await;
            let _ = this.update_in(cx, |shell, window, cx| {
                for (id, disk, path, rev) in results {
                    shell.apply_disk_read(id, path, rev, disk, window, cx);
                }
                if let Some(err) = ai_err {
                    shell.show_toast(err, false, cx);
                }
                if had_moves {
                    shell.refresh_ai_marks(window, cx);
                }
                shell.disk.batches += 1;
                cx.notify();
            });
        })
        .detach();
    }

    /// Loads the images of the open notes again whose files `batch` names, or
    /// all of them when changes were lost.
    fn reload_changed_images(&self, batch: &Batch, cx: &mut Context<Self>) {
        let named: HashSet<String> = batch.changes.iter().map(|c| watch_key(&c.path)).collect();
        // A folder that came, went or was renamed takes its files along.
        let moved: HashSet<String> = batch
            .changes
            .iter()
            .filter(|c| c.action != Action::Modified)
            .map(|c| watch_key(&c.path))
            .collect();
        let changed = |path: &Path| {
            let key = watch_key(path);
            batch.rescan
                || named.contains(&key)
                || key.match_indices('/').any(|(at, _)| moved.contains(&key[..at]))
        };
        let stores: Vec<_> =
            self.tabs.iter().filter_map(|t| t.editor()).map(|e| e.read(cx).images.clone()).collect();
        for store in stores {
            store.update(cx, |s, cx| s.reload_changed_files(&changed, cx));
        }
    }

    /// Reads the headings of the index pages `batch` touched again, off the
    /// UI thread, for tabs that have not loaded their page yet.
    fn reread_lazy_headings(&self, batch: &Batch, moved_ids: &[crate::tabs::TabId], cx: &mut Context<Self>) {
        let touched = |path: &Path| {
            batch.rescan
                || batch.changes.iter().any(|c| {
                    same_path(path, &c.path) || c.action != Action::Modified && is_within(&c.path, path)
                })
        };
        let pages: Vec<_> = self
            .tabs
            .iter()
            .filter(|t| t.is_index_page() && t.lazy_state().is_some_and(|st| st.file_draft.is_none()))
            .filter(|t| moved_ids.contains(&t.id) || touched(&t.path))
            .map(|t| (t.id, t.path.clone(), self.library_root_for(&t.path).map(Path::to_path_buf)))
            .collect();
        if pages.is_empty() {
            return;
        }
        let read = cx.background_executor().spawn(async move {
            pages
                .into_iter()
                .map(|(id, path, root)| {
                    let heading = marklore_core::library::leading_heading_in(root.as_deref(), &path);
                    (id, path, heading)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let headings = read.await;
            let _ = this.update(cx, |shell, cx| {
                for (id, path, heading) in headings {
                    if let Some(tab) = shell.tabs.iter_mut().find(|t| t.id == id && t.is_lazy() && t.path == path)
                        && tab.index_heading != heading
                    {
                        tab.index_heading = heading;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Checks external changes on disk for all open notes when the window gains
    /// focus, throttled by `FOCUS_CHECK_THROTTLE` (`src/app.js:3577`).
    pub(crate) fn check_disk_on_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.tree_ops_busy() {
            return false;
        }
        let check: Vec<(EntityId, PathBuf, u64)> = self
            .tabs
            .iter()
            .filter(|t| !t.untitled && !t.is_generated_folder(cx))
            .filter_map(|t| Some((t.editor_id()?, t.path.clone(), t.editor()?.read(cx).saved_rev())))
            .collect();
        if check.is_empty() || !self.disk.begin_focus_check(std::time::Instant::now()) {
            return false;
        }
        let read = cx.background_executor().spawn(async move {
            check
                .into_iter()
                .map(|(id, p, rev)| {
                    let disk = read_disk(&p);
                    (id, p, rev, disk)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let results = read.await;
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.disk.end_focus_check();
                if shell.tree_ops_busy() {
                    return;
                }
                for (id, path, rev, disk) in results {
                    shell.apply_disk_read(id, path, rev, disk, window, cx);
                }
                shell.disk.focus_checks += 1;
                cx.notify();
            });
        })
        .detach();
        true
    }

    /// Checks external changes on disk for the active note right now (`Ctrl+R`).
    pub(crate) fn refresh_active_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.active else { return };
        self.refresh_tab_disk(ix, window, cx);
    }

    /// Checks external changes on disk for tab `ix` (`Ctrl+R` and tab menu `"刷新文件"`),
    /// reading the file off the UI thread and keeping only the latest request per tab.
    pub(crate) fn refresh_tab_disk(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) {
            return;
        }
        let Some(tab) = self.tabs.get(ix) else { return };
        if tab.untitled {
            return;
        }
        if let Some(ed) = tab.editor().cloned()
            && ed.read(cx).is_generated_index()
        {
            ed.update(cx, |e, cx| e.reload_generated_folder(cx));
            self.show_toast(t("已重新读取目录"), false, cx);
            return;
        }
        let Some(id) = tab.editor_id() else { return };
        let rev = tab.editor().map(|e| e.read(cx).saved_rev());
        let path = tab.path.clone();
        let read = cx.background_executor().spawn(async move { read_disk(&path) });
        let expected_path = tab.path.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let disk = read.await;
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.disk.manual_refresh_tasks.remove(&id);
                let Some(cur) = shell.index_of(id) else { return };
                if !same_path(&shell.tabs[cur].path, &expected_path) {
                    return;
                }
                if shell.tabs[cur].editor().map(|e| e.read(cx).saved_rev()) != rev {
                    // Saved while the file was read: see `apply_disk_read`.
                    return shell.refresh_tab_disk(cur, window, cx);
                }
                shell.disk.manual_refreshes += 1;
                shell.apply_disk_inner(id, disk, true, window, cx);
            });
        });
        self.disk.manual_refresh_tasks.insert(id, task);
    }

    /// Applies what the file at `path` held when it was read off the UI thread. The read started
    /// at `rev` of the note's saved text; after a save or reload since then it may be older than
    /// that text, so the file is read again.
    fn apply_disk_read(
        &mut self,
        id: EntityId,
        path: PathBuf,
        rev: u64,
        disk: Disk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Saved under another name since: this is not its file any more.
        let Some(ix) = self.index_of(id).filter(|&ix| same_path(&self.tabs[ix].path, &path)) else { return };
        let Some(now) = self.tabs[ix].editor().map(|e| e.read(cx).saved_rev()) else { return };
        if now == rev {
            return self.apply_disk(id, disk, window, cx);
        }
        let read = cx.background_executor().spawn(async move { (read_disk(&path), path) });
        cx.spawn_in(window, async move |this, cx| {
            let (disk, path) = read.await;
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.apply_disk_read(id, path, now, disk, window, cx);
            });
        })
        .detach();
    }

    fn apply_disk(&mut self, id: EntityId, disk: Disk, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_disk_inner(id, disk, false, window, cx);
    }

    fn apply_disk_inner(&mut self, id: EntityId, disk: Disk, manual: bool, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.disk.disk_checks += 1;
        }
        let Some(ix) = self.index_of(id) else { return };
        let Some(ed) = self.tabs[ix].editor().cloned() else { return };
        if !manual && matches!(disk, Disk::Missing) && self.rename_held(&self.tabs[ix].path) {
            return;
        }
        let active = self.active == Some(ix);
        let (base, changed) = {
            let e = ed.read(cx);
            (e.saved_text().clone(), editor_dirty_for_sync(e, cx))
        };
        if matches!(disk, Disk::Text(_)) {
            self.disk.missing.remove(&id);
        }
        let decision = decide(&disk, &base, changed);
        let name = crate::tabbar_ext::tab_display_name(&self.tabs[ix]);
        let first_missing = matches!(decision, Decision::Missing) && self.disk.missing.insert(id);
        let toast = disk_refresh_toast(&decision, &name, manual, active, first_missing);
        match decision {
            Decision::Unchanged => {
                self.disk.conflicts.remove(&id);
            }
            Decision::Reload => {
                let Disk::Text(text) = disk else { return };
                reload_keeping_place(&ed, text, window, cx);
                self.tabs[ix].sync_index_heading(cx);
                self.disk.conflicts.remove(&id);
                if active {
                    // The outline follows the note's new headings.
                    let items = ed.read(cx).outline_items.clone();
                    self.outline_view.update(cx, |ov, cx| ov.set_items(items, false, cx));
                }
            }
            Decision::Conflict => {
                let Disk::Text(text) = disk else { return };
                let same = self.disk.conflicts.get(&id).is_some_and(|c| c.disk == text);
                if manual || !same {
                    self.disk.conflicts.insert(id, Conflict { disk: text, hidden: false });
                }
            }
            Decision::Missing | Decision::Unreadable(_) => {}
        }
        self.end_outdated_review(id, window, cx);
        if let Some(msg) = toast {
            self.show_toast(msg, false, cx);
        }
        cx.notify();
    }

    pub(crate) fn active_conflict(&self) -> Option<(EntityId, &Conflict)> {
        let ed = self.editor()?;
        let id = ed.entity_id();
        self.disk.conflicts.get(&id).map(|c| (id, c))
    }

    /// "加载磁盘版本": after a confirmation (it drops the unsaved edits).
    pub(crate) fn conflict_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.editor().cloned() else { return };
        let id = ed.entity_id();
        if !self.disk.conflicts.contains_key(&id) {
            return;
        }
        if ed.read(cx).title_edit().is_some_and(|te| te.renaming()) {
            self.show_toast(t("正在改名，暂未加载磁盘版本"), false, cx);
            return;
        }
        if self.blocks_shell_keys(cx) {
            return;
        }
        let weak = cx.weak_entity();
        let weak_ed = ed.downgrade();
        let cancel_ed = ed.downgrade();
        let dlg = crate::dialog::ModalDialog {
            title: t("加载磁盘版本？").into(),
            message: t("放弃当前未保存修改，加载磁盘版本？建议先另存副本。").into(),
            buttons: vec![
                crate::dialog::DialogButton {
                    id: "conflict-cancel".into(),
                    label: t("取消").into(),
                    tone: crate::dialog::ButtonTone::Secondary,
                    on_press: std::rc::Rc::new(move |window, cx| {
                        let _ = cancel_ed.update(cx, |e, cx| e.close_dialog(window, cx));
                    }),
                },
                crate::dialog::DialogButton {
                    id: "conflict-load".into(),
                    label: t("加载磁盘版本").into(),
                    tone: crate::dialog::ButtonTone::Danger,
                    on_press: std::rc::Rc::new(move |window, cx| {
                        let _ = weak_ed.update(cx, |e, cx| e.close_dialog(window, cx));
                        let _ = weak.update(cx, |shell, cx| shell.load_conflict(id, window, cx));
                    }),
                },
            ],
            default_ix: 0,
            cancel_ix: 0,
        };
        ed.update(cx, |e, cx| e.open_dialog(dlg, window, cx));
    }

    fn load_conflict(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.index_of(id) else { return };
        let path = self.tabs[ix].path.clone();
        let Some(cached) = self.disk.conflicts.get(&id).map(|c| c.disk.clone()) else { return };
        let Some(ed) = self.tabs[ix].editor() else { return };
        // The confirmation covers edits already made, including pending Source text.
        ed.update(cx, |e, cx| e.commit_pending_source(cx));
        let revision = |e: &Editor, cx: &App| {
            let source = e.modes.source.as_ref().map(|src| (src.entity_id(), src.read(cx).edit_revision()));
            (e.doc_rev(), e.saved_rev(), source)
        };
        let confirmed = revision(ed.read(cx), cx);
        // Read off the UI thread; if gone or unreadable, fall back to the
        // cached conflict copy, keeping the conflict until a successful read.
        let expected_path = path.clone();
        let read = cx.background_executor().spawn(async move { read_disk(&path) });
        let task = cx.spawn_in(window, async move |this, cx| {
            let disk = read.await;
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.disk.manual_refresh_tasks.remove(&id);
                let Some(ix) = shell.index_of(id) else { return };
                if !same_path(&shell.tabs[ix].path, &expected_path) {
                    shell.show_toast(t("文件已改名或移动，未加载磁盘版本"), false, cx);
                    return;
                }
                let Some(ed) = shell.tabs[ix].editor().cloned() else { return };
                let (stale_rev, source_pending, blocked_input, renaming) = {
                    let e = ed.read(cx);
                    (
                        revision(e, cx) != confirmed,
                        e.modes.source_pending(),
                        e.has_active_input_blocking_reload(cx),
                        e.title_edit().is_some_and(|te| te.renaming()),
                    )
                };
                if stale_rev || source_pending || blocked_input {
                    let msg = if renaming {
                        t("正在改名，暂未加载磁盘版本")
                    } else {
                        t("内容刚有变动，未加载磁盘版本")
                    };
                    shell.show_toast(msg, false, cx);
                    return;
                }
                if shell.disk.conflicts.get(&id).is_none_or(|c| c.disk != cached) {
                    shell.show_toast(t("磁盘内容又有变化，请重新确认"), false, cx);
                    return;
                }
                let text = match disk {
                    Disk::Text(fresh) => {
                        shell.disk.accept_text(id);
                        fresh
                    }
                    Disk::Missing => {
                        shell.disk.missing.insert(id);
                        cached
                    }
                    Disk::Error(_) => cached,
                };
                reload_keeping_place(&ed, text, window, cx);
                shell.end_outdated_review(id, window, cx);
                shell.restore_focus(window, cx);
                cx.notify();
            });
        });
        self.disk.manual_refresh_tasks.insert(id, task);
    }

    /// "另存我的副本": opens Save As prefilled with the note's folder and name,
    /// as Electron's `save(true, doc)` (`src/document-sync.js:187-189`).
    pub(crate) fn conflict_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) {
            return;
        }
        let Some(ix) = self.active else { return };
        let Some(ed) = self.tabs[ix].editor() else { return };
        if !self.disk.conflicts.contains_key(&ed.entity_id()) {
            return;
        }
        self.save_as_dialog(ix, None, window, cx);
    }

    /// "继续编辑": the bar goes until the disk changes again.
    pub(crate) fn conflict_keep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.editor().map(|ed| ed.entity_id()) else { return };
        if let Some(c) = self.disk.conflicts.get_mut(&id) {
            self.disk.manual_refresh_tasks.remove(&id);
            c.hidden = true;
            self.show_toast(t("保留编辑；原文件仍有冲突，保存时会再次检查。"), false, cx);
            self.restore_focus(window, cx);
        }
    }

    /// The conflict bar above the active note (Electron's `#conflict`), drawn
    /// as docked chrome: a `panel` strip with a `line` under it, the message
    /// and three buttons.
    pub(crate) fn conflict_bar(&self, insets: crate::shell_style::ChromeInsets, cx: &Context<Self>) -> Option<AnyElement> {
        use crate::shell_style::{radius, space};
        let (_, c) = self.active_conflict()?;
        if c.hidden {
            return None;
        }
        let p = crate::theme::palette();
        let sm = crate::shell_style::ui_scale().sm;
        let md = crate::shell_style::ui_scale().md;
        let left_clear = insets.left_toggle_clear.max(space::S3);
        let right_clear = insets.right_toggle_clear.max(space::S3);
        let handles = self.disk.conflict_handles(cx);
        let button = |idx: usize, id: &'static str, label: &'static str, primary: bool, f: fn(&mut Shell, &mut Window, &mut Context<Shell>)| {
            let (bg, border, hover) = if primary { (p.paper, p.line, p.hover) } else { (gpui::transparent_black(), gpui::transparent_black(), p.hover) };
            let handle = handles[idx].clone();
            let prev_handle = handles[(idx + 2) % 3].clone();
            let next_handle = handles[(idx + 1) % 3].clone();
            div()
                .id(gpui::SharedString::from(format!("kb-{id}")))
                .flex_none()
                .key_context("ConflictButton")
                .track_focus(&handle)
                .p(px(space::INSET_HAIR + crate::shell_style::focus::RING_W))
                .rounded(px(radius::SM + crate::shell_style::focus::OUTSET))
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(move |s| s.border_color(p.accent))
                .on_action(cx.listener(move |s, _: &ConflictActivate, w, cx| {
                    cx.stop_propagation();
                    f(s, w, cx);
                }))
                .on_action(cx.listener(|_, _: &ConflictNext, w, cx| {
                    cx.stop_propagation();
                    w.focus_next(cx);
                    cx.notify();
                }))
                .on_action(cx.listener(|_, _: &ConflictPrev, w, cx| {
                    cx.stop_propagation();
                    w.focus_prev(cx);
                    cx.notify();
                }))
                .on_action(cx.listener(move |_, _: &ConflictStepRight, w, cx| {
                    cx.stop_propagation();
                    w.focus(&next_handle, cx);
                    cx.notify();
                }))
                .on_action(cx.listener(move |_, _: &ConflictStepLeft, w, cx| {
                    cx.stop_propagation();
                    w.focus(&prev_handle, cx);
                    cx.notify();
                }))
                .on_action(cx.listener(|s, _: &ConflictEscape, w, cx| {
                    cx.stop_propagation();
                    s.restore_focus(w, cx);
                }))
                .child(
                    div()
                        .id(id)
                        .h(px(crate::shell_style::ui_scale().row_h))
                        .px(px(space::S3))
                        .rounded(px(radius::SM))
                        .bg(bg)
                        .border_1()
                        .border_color(border)
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(if primary { p.ink } else { p.muted })
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover).text_color(p.ink))
                        .active(move |s| s.bg(p.pressed))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            f(s, w, cx);
                        }))
                        .child(label),
                )
        };
        Some(
            div()
                .id("conflict-bar")
                .relative()
                .font(crate::shell_style::ui_font(cx))
                .when(cfg!(feature = "shot"), |d| {
                    #[cfg(feature = "shot")]
                    {
                        d.child(crate::chromefont::probe("conflict-bar"))
                    }
                    #[cfg(not(feature = "shot"))]
                    d
                })
                .flex_none()
                .w_full()
                .min_h(px(crate::shell_style::ui_scale().topbar_h))
                .pl(px(left_clear))
                .pr(px(right_clear))
                .py(px(space::S1))
                .gap(px(space::S2))
                .flex()
                .flex_wrap()
                .items_center()
                .bg(p.panel)
                .border_b_1()
                .border_color(p.line)
                .child(crate::icons::icon(crate::icons::Icon::Refresh, crate::icons::STANDARD_GLYPH, p.danger).flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w(px(space::S6 * 8.0))
                        .text_size(px(md.size))
                        .line_height(px(md.line_height))
                        .text_color(p.ink)
                        .child(t("磁盘有新版本，你的未保存内容已保留。")),
                )
                .child(button(0, "conflict-load", t("加载磁盘版本"), true, Shell::conflict_load))
                .child(button(1, "conflict-copy", t("另存我的副本"), true, Shell::conflict_copy))
                .child(button(2, "conflict-keep", t("继续编辑"), false, Shell::conflict_keep))
                .into_any_element(),
        )
    }
}

/// Applies the already-read disk text into a note without re-reading the file
/// on the UI thread, preserving the reading position (`Electron's loadFromDisk`).
fn reload_keeping_place(ed: &Entity<Editor>, text: String, window: &mut Window, cx: &mut App) {
    ed.update(cx, |e, cx| {
        let anchor = e.nav_anchor(None);
        e.undo.clear();
        if let Some(src) = e.modes.source.clone() {
            src.update(cx, |s, cx| s.set_text(text.clone(), cx));
        }
        e.apply_document_text(text, false, cx);
        if !e.is_index_view() {
            let block_counts: HashMap<usize, usize> = e
                .backlinks
                .targets
                .iter()
                .map(|t| (t.block_ix, t.own_count))
                .collect();
            let mode = crate::settings::current().outline_anchors.to_core();
            e.outline_items = std::rc::Rc::new(marklore_core::outline::extract_outline_with_anchors(
                &e.doc,
                mode,
                &block_counts,
            ));
            e.outline_dirty = true;
        }
        if !e.modes.is_source() {
            e.restore_nav_anchor_preserving_folds(&anchor, window, cx);
        }
    });
}

/// Script steps (`script.rs`): `disk-state`, `conflict load|copy|keep`, `shell-toast`, `focus-check-disk`.
#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut gpui::App,
) -> Option<Result<String, String>> {
    match cmd {
        "disk-state" | "conflict" | "conflict-focus" | "shell-toast" | "focus-check-disk" => {
            Some(script_step(&handle.0, cmd, arg, cx))
        }
        _ => None,
    }
}

#[cfg(feature = "shot")]
fn script_step(shell: &gpui::WindowHandle<Shell>, cmd: &str, arg: &str, cx: &mut gpui::App) -> Result<String, String> {
    match cmd {
        "disk-state" => shell
            .read(cx)
            .map(|s| {
                let Some(ix) = s.active else { return "no active note".to_string() };
                let tab = &s.tabs[ix];
                let Some(ed) = tab.editor() else {
                    return format!("tabs={} active=start", s.tabs.len());
                };
                let e = ed.read(cx);
                let ed_id = ed.entity_id();
                let conflict = match s.disk.conflicts.get(&ed_id) {
                    Some(c) if c.hidden => "hidden",
                    Some(_) => "shown",
                    None => "none",
                };
                let text = e.note_text();
                let head: String = text.chars().take(60).collect::<String>().replace('\n', "⏎");
                let watched = s.disk.watcher.as_ref().map(|w| w.watched().len()).unwrap_or(0);
                format!(
                    "tabs={} active={:?} dirty={} conflict={conflict} missing={} batches={} refreshes={} watched={watched} text={head:?}",
                    s.tabs.len(),
                    tab.path.file_name().unwrap_or_default(),
                    editor_dirty_for_sync(e, cx),
                    s.disk.missing.contains(&ed_id),
                    s.disk.batches,
                    s.disk.manual_refreshes,
                )
            })
            .map_err(|e| e.to_string()),
        "conflict" => shell
            .update(cx, |s, window, cx| match arg.trim() {
                "load" => Ok(s.conflict_load(window, cx)),
                "copy" => Ok(s.conflict_copy(window, cx)),
                "keep" => Ok(s.conflict_keep(window, cx)),
                other => Err(format!("expected load, copy or keep, got {other:?}")),
            })
            .map_err(|e| e.to_string())?
            .map(|()| String::new()),
        "conflict-focus" => shell
            .update(cx, |s, window, cx| {
                if s.active_conflict().is_none_or(|(_, c)| c.hidden) {
                    return Ok("hidden".to_string());
                }
                let handles = s.disk.conflict_handles(cx);
                let arg = arg.trim().to_ascii_lowercase();
                if !arg.is_empty() && arg != "state" {
                    let ix = match arg.as_str() {
                        "load" | "0" => 0,
                        "copy" | "1" => 1,
                        "keep" | "2" => 2,
                        _ => return Err(format!("expected load, copy, keep or state, got {arg:?}")),
                    };
                    window.focus(&handles[ix], cx);
                    cx.notify();
                }
                let cur = handles
                    .iter()
                    .position(|h| h.is_focused(window))
                    .map(|i| ["load", "copy", "keep"][i])
                    .unwrap_or("none");
                Ok(format!("focus={cur} kb={}", window.last_input_was_keyboard()))
            })
            .map_err(|e| e.to_string())?,
        "shell-toast" => shell
            .read(cx)
            .map(|s| s.toast.as_ref().map(|t| t.message.clone()).unwrap_or_else(|| "none".into()))
            .map_err(|e| e.to_string()),
        "focus-check-disk" => shell
            .update(cx, |s, window, cx| {
                let started = s.check_disk_on_focus(window, cx);
                format!(
                    "{} focus_checks={}",
                    if started { "started" } else { "throttled" },
                    s.disk.focus_checks
                )
            })
            .map_err(|e| e.to_string()),
        _ => Err(format!("unknown step {cmd:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::Change;

    fn ch(p: &str, action: Action) -> Change {
        Change { path: PathBuf::from(p), action }
    }

    fn batch(changes: Vec<Change>) -> Batch {
        let mut pending = None;
        let (changes, renames) = crate::watch::pair_watcher_renames(changes, &mut pending);
        Batch { changes, renames, ..Batch::default() }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn conflict_load_waits_for_current_text_before_releasing_the_tab() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-conflict-load", &SEQ);
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("a.md");
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, root.join("settings.json"), Some(vec![root.clone()]), false);
        let id = shell.update(&mut cx, |s, w, cx| {
            let ed = s.make_editor(path.clone(), "base\n".into(), Some(root.clone()), cx);
            let id = ed.entity_id();
            s.insert_tab(path.clone(), ed, false, cx);
            s.disk.conflicts.insert(id, Conflict { disk: "cached\n".into(), hidden: false });
            s.load_conflict(id, w, cx);
            assert!(s.disk.conflicts.contains_key(&id));
            id
        }).unwrap();
        cx.run_until_parked();
        std::fs::write(&path, "fresh\n").unwrap();
        shell.update(&mut cx, |s, w, cx| {
            assert!(s.disk.conflicts.contains_key(&id));
            assert!(s.disk.missing.contains(&id));
            s.load_conflict(id, w, cx);
            assert!(s.disk.differs(id));
        }).unwrap();
        cx.run_until_parked();
        shell.update(&mut cx, |s, _, cx| {
            assert!(!s.disk.differs(id));
            assert_eq!(s.tabs[s.index_of(id).unwrap()].editor().unwrap().read(cx).note_text(), "fresh\n");
        }).unwrap();
    }

    #[test]
    #[cfg(feature = "shot")]
    fn typing_or_keep_while_loading_a_conflict_preserves_source_and_undo() {
        use gpui::EntityInputHandler;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-conflict-type", &SEQ);
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("a.md");
        std::fs::write(&path, "disk\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, root.join("settings.json"), Some(vec![root.clone()]), false);
        let ed = shell.update(&mut cx, |s, w, cx| {
            let ed = s.make_editor(path.clone(), "base\n".into(), Some(root), cx);
            let ix = s.insert_tab(path, ed.clone(), false, cx);
            s.activate(ix, w, cx);
            ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Source, w, cx));
            ed
        }).unwrap();
        let id = ed.entity_id();
        for (keep, typed) in [(true, ""), (true, "X"), (false, "Y")] {
            let expected = shell.update(&mut cx, |s, w, cx| {
                s.disk.conflicts.insert(id, Conflict { disk: "disk\n".into(), hidden: false });
                s.load_conflict(id, w, cx);
                assert!(s.disk.manual_refresh_tasks.contains_key(&id));
                if keep {
                    s.conflict_keep(w, cx);
                    assert!(!s.disk.manual_refresh_tasks.contains_key(&id));
                }
                let rev = ed.read(cx).doc_rev();
                let src = ed.read(cx).modes.source.clone().unwrap();
                if !typed.is_empty() {
                    src.update(cx, |v, cx| v.replace_text_in_range(None, typed, w, cx));
                    assert!(ed.read(cx).modes.source_pending());
                    assert_eq!(ed.read(cx).doc_rev(), rev);
                    assert!(src.read(cx).text().contains(typed));
                }
                src.read(cx).text().to_owned()
            }).unwrap();
            cx.run_until_parked();
            shell.update(&mut cx, |s, _, cx| {
                assert_eq!(s.disk.conflicts[&id].hidden, keep);
                assert_eq!(ed.read(cx).note_text(), expected);
                if !typed.is_empty() {
                    let src = ed.read(cx).modes.source.clone().unwrap();
                    src.update(cx, |v, cx| v.edit_history(false, cx));
                    assert_eq!(ed.read(cx).note_text(), "base\n");
                }
            }).unwrap();
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn disk_reload_preserves_source_selection_and_both_split_scroll_positions() {
        use crate::modes::Mode;
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let text = "one\n\ntwo\n\nthree\n\nfour\n";
            let ed = crate::editor::state_tests::test_editor("a.md".into(), text, cx);
            let src = ed.update(cx, |e, cx| {
                e.modes.mode = Mode::Edit;
                e.modes.rich_blocked = true;
                e.apply_edit_split_settings(window, cx);
                assert!(e.is_split_shown());
                e.list.scroll_to(gpui::ListOffset { item_ix: 2, offset_in_item: px(0.0) });
                e.modes.source.clone().unwrap()
            });
            src.update(cx, |s, _| {
                s.show_offset(5);
                s.buf.move_to(10, false);
                s.buf.move_to(15, true);
            });
            reload_keeping_place(&ed, format!("{text}\nfive\n"), window, cx);
            let s = src.read(cx);
            assert_eq!((s.buf.anchor, s.buf.head), (10, 15));
            assert_eq!(s.top_offset(), 5);
            assert_eq!(ed.read(cx).list.logical_scroll_top().item_ix, 2);
        });
    }

    #[test]
    fn decide_follows_electron_check_disk() {
        let t = |s: &str| Disk::Text(s.into());
        assert_eq!(decide(&t("a"), "a", false), Decision::Unchanged);
        assert_eq!(decide(&t("a"), "a", true), Decision::Unchanged);
        assert_eq!(decide(&t("b"), "a", false), Decision::Reload);
        assert_eq!(decide(&t("b"), "a", true), Decision::Conflict);
        assert_eq!(decide(&Disk::Missing, "a", true), Decision::Missing);
        assert_eq!(decide(&Disk::Missing, "a", false), Decision::Missing);
        assert_eq!(decide(&Disk::Error("x".into()), "a", false), Decision::Unreadable("x".into()));
    }

    #[test]
    fn a_saved_note_lists_its_folder_and_is_read_again() {
        let roots = vec![PathBuf::from("/lib")];
        let tabs = vec![PathBuf::from("/lib/a.md"), PathBuf::from("/lib/sub/b.md")];
        // Another program's save: a temporary file renamed over the note.
        let p = plan(
            &batch(vec![
                ch("/lib/.tmp123", Action::Added),
                ch("/lib/.tmp123", Action::Modified),
                ch("/lib/a.md", Action::Removed),
                ch("/lib/.tmp123", Action::RenamedFrom),
                ch("/lib/a.md", Action::RenamedTo),
            ]),
            &roots,
            &tabs,
        );
        assert_eq!(p.relist, BTreeSet::from([PathBuf::from("/lib")]));
        assert_eq!(p.notes, vec![PathBuf::from("/lib/a.md")]);
        assert_eq!(p.check, BTreeSet::from([0]));
        assert!(p.moved.is_empty() && !p.index_rescan && !p.relist_all);
        // An edit in place leaves the tree alone.
        let p = plan(&batch(vec![ch("/lib/sub/b.md", Action::Modified)]), &roots, &tabs);
        assert!(p.relist.is_empty());
        assert_eq!(p.check, BTreeSet::from([1]));
    }

    #[test]
    fn an_index_edit_lists_the_folder_above_again_only_when_its_row_changed() {
        let dir = std::env::temp_dir().join(format!("marklore-extsync-parent-row-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.md"), "# A\n").unwrap();
        std::fs::write(sub.join("_目录.md"), "# Part One\n\n- [A](a.md)\n").unwrap();
        let listed_row = |listed, label: &str, page_count, index| ParentRow {
            parent: dir.clone(),
            folder: sub.clone(),
            listed,
            label: label.into(),
            page_count,
            index,
        };
        let row = |label: &str, page_count, index| listed_row(true, label, page_count, index);
        let badge = Some(Some(("_目录.md".to_string(), 0)));
        // A folder the index above leaves out shows no count: an edit that
        // keeps its heading and badge leaves the folder above alone (#T320).
        assert!(!listed_row(false, "Part One", None, badge.clone()).changed());
        assert!(listed_row(false, "Part One", Some(1), badge.clone()).changed());
        assert!(listed_row(false, "Old Name", None, None).changed());
        // The edit kept the heading, count and badge: siblings stay as listed.
        assert!(!row("Part One", Some(1), badge.clone()).changed());
        // An open folder's badge comes from its own listing.
        assert!(!row("Part One", Some(1), None).changed());
        assert!(row("Old Name", Some(1), badge.clone()).changed());
        assert!(row("Part One", Some(2), badge.clone()).changed());
        // A new missing entry changes the closed folder's badge.
        std::fs::write(sub.join("_目录.md"), "# Part One\n\n- [A](a.md)\n- [Gone](gone.md)\n").unwrap();
        assert!(row("Part One", Some(2), badge).changed());
        // No heading any more: the disk name.
        std::fs::write(sub.join("_目录.md"), "- [A](a.md)\n").unwrap();
        assert!(!row("sub", Some(1), None).changed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn structural_changes_ask_for_badge_checks_wherever_they_are() {
        // Created, deleted and renamed entries (both names) are checked
        // against the cached badges; an edit in place is not (#T335). An
        // atomic save names the index it replaced: the badges that counted
        // it look at it, and read no index (#T338). Hidden folders and
        // folders outside the library count too: an index may link there
        // (review folders5 #6, #T349).
        let roots = vec![PathBuf::from("/lib")];
        let p = plan(
            &batch(vec![
                ch("/lib/P/sub/x.md", Action::Added),
                ch("/lib/P/old", Action::RenamedFrom),
                ch("/lib/P/new", Action::RenamedTo),
                ch("/lib/P/sub/b.md", Action::Modified),
                ch("/lib/P/sub/.marklore-1.tmp", Action::RenamedFrom),
                ch("/lib/P/sub/SUMMARY.md", Action::RenamedTo),
                ch("/lib/.drafts/x.md", Action::Added),
                ch("/else/y.md", Action::Removed),
            ]),
            &roots,
            &[],
        );
        let want: Vec<PathBuf> = [
            "/lib/P/sub/x.md",
            "/lib/P/old",
            "/lib/P/new",
            "/lib/P/sub/.marklore-1.tmp",
            "/lib/P/sub/SUMMARY.md",
            "/lib/.drafts/x.md",
            "/else/y.md",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(p.structural, want);
        // Neither the hidden nor the outside entry is the library's.
        assert!(!p.relist.contains(&PathBuf::from("/lib/.drafts")) && !p.notes.contains(&PathBuf::from("/else/y.md")));
        let p = plan(&batch(vec![ch("/lib/P/sub/SUMMARY.md", Action::Modified)]), &roots, &[]);
        assert!(p.structural.is_empty() && p.headings.contains(&PathBuf::from("/lib/P/sub")));
        // A badge whose folder this batch lists anyway is left alone; a
        // folder itself renamed lists again now; the rest are looked at first.
        let check = |f: &str| crate::tree::BadgeCheck::for_test(PathBuf::from(f));
        let relisted = BTreeSet::from([PathBuf::from("/lib/P/sub")]);
        let work = crate::tree::BadgeWork {
            relist: vec![PathBuf::from("/lib/P/sub"), PathBuf::from("/lib/Q")],
            looks: vec![check("/lib/P/sub"), check("/lib/P")],
        };
        let (now, look) = split_badge_work(work, &relisted);
        assert_eq!(now, vec![PathBuf::from("/lib/Q")]);
        assert_eq!(look.iter().map(|c| c.folder.clone()).collect::<Vec<_>>(), vec![PathBuf::from("/lib/P")]);
    }

    #[test]
    fn hidden_folders_and_other_files_are_not_the_librarys() {
        let roots = vec![PathBuf::from("/lib")];
        let p = plan(
            &batch(vec![ch("/lib/.git/index", Action::Modified), ch("/lib/node_modules/x/y.md", Action::Added)]),
            &roots,
            &[],
        );
        // Only the cached badges look at it.
        assert_eq!(p, Plan { structural: vec![PathBuf::from("/lib/node_modules/x/y.md")], ..Plan::default() });
        // An index file's edit is its folder's order, and its heading is the
        // folder's name in the folder above; the root's own index stays inside.
        // The folder above lists again only if that row changes (#T301).
        let p = plan(&batch(vec![ch("/lib/sub/_目录.md", Action::Modified)]), &roots, &[]);
        assert_eq!(p.relist, BTreeSet::from([PathBuf::from("/lib/sub")]));
        assert_eq!(p.headings, BTreeSet::from([PathBuf::from("/lib/sub")]));
        let p = plan(&batch(vec![ch("/lib/_目录.md", Action::Modified)]), &roots, &[]);
        assert_eq!(p.relist, BTreeSet::from([PathBuf::from("/lib")]));
        assert!(p.headings.is_empty());
        // An image added: its folder only.
        let p = plan(&batch(vec![ch("/lib/pic.png", Action::Added)]), &roots, &[]);
        assert!(p.notes.is_empty() && !p.index_rescan && p.relist.len() == 1);
        // Outside the library: only open notes count.
        let p = plan(&batch(vec![ch("/else/n.md", Action::Modified)]), &roots, &[PathBuf::from("/else/n.md")]);
        assert!(p.relist.is_empty() && p.notes.is_empty());
        assert_eq!(p.check, BTreeSet::from([0]));
    }

    #[test]
    #[cfg(feature = "shot")]
    fn disk_rename_from_diff_attaches_the_existing_library_index() {
        let dir = std::env::temp_dir().join(format!("marklore-diff-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.canonicalize().unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![root.clone()]), false);
        let to = root.join("b.md");
        let (ed, lib) = shell.update(&mut cx, |s, window, cx| {
            s.sync_library_services(cx);
            let lib = s.library_index.as_ref().unwrap().entity_id();
            let from = root.join("a.diff");
            let ed = s.make_editor(from.clone(), "body".into(), Some(root.clone()), cx);
            s.insert_tab(from.clone(), ed.clone(), false, cx);
            assert!(ed.read(cx).library_index.is_none());
            s.on_disk_batch(Batch { renames: vec![(from, to.clone())], ..Batch::default() }, window, cx);
            (ed, lib)
        }).unwrap();
        cx.executor().advance_clock(RENAME_HOLD);
        cx.run_until_parked();
        shell.update(&mut cx, |_, _, cx| {
            assert_eq!(ed.read(cx).file, to);
            assert_eq!(ed.read(cx).library_index.as_ref().unwrap().entity_id(), lib);
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renames_by_other_programs_move_open_notes() {
        let roots = vec![PathBuf::from("/lib")];
        let tabs = vec![PathBuf::from("/lib/a.md"), PathBuf::from("/lib/d/c.md"), PathBuf::from("/lib/z.md")];
        let p = plan(
            &batch(vec![
                ch("/lib/a.md", Action::RenamedFrom),
                ch("/lib/b.md", Action::RenamedTo),
                ch("/lib/d", Action::RenamedFrom),
                ch("/lib/e", Action::RenamedTo),
                ch("/lib/z.md", Action::Removed),
            ]),
            &roots,
            &tabs,
        );
        assert_eq!(p.moved, vec![(0, PathBuf::from("/lib/b.md")), (1, PathBuf::from("/lib/e/c.md"))]);
        assert_eq!(p.check, BTreeSet::from([0, 1, 2]));
        let pair = |f: &str, t: &str| (PathBuf::from(f), PathBuf::from(t));
        assert_eq!(p.followed, vec![pair("/lib/a.md", "/lib/b.md"), pair("/lib/d", "/lib/e")]);
        // The folder renamed: every note's place is looked at again.
        assert!(p.index_rescan);
        assert_eq!(p.notes, vec![PathBuf::from("/lib/a.md"), PathBuf::from("/lib/b.md"), PathBuf::from("/lib/z.md")]);
    }

    #[test]
    fn a_lost_batch_looks_at_everything() {
        let p = plan(&Batch { rescan: true, ..Batch::default() }, &[PathBuf::from("/lib")], &[PathBuf::from("/x.md"), PathBuf::from("/y.md")]);
        assert!(p.relist_all && p.index_rescan);
        assert_eq!(p.check, BTreeSet::from([0, 1]));
    }

    struct OwnedTempDir(PathBuf);

    impl OwnedTempDir {
        fn create_in(parent: &Path, prefix: &str, start_seq: &std::sync::atomic::AtomicU64) -> Self {
            let pid = std::process::id();
            loop {
                let seq = start_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let dir = parent.join(format!("{prefix}-{pid}-{seq}"));
                match std::fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create temp dir failed: {e}"),
                }
            }
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for OwnedTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn owned_temp_dir_skips_preexisting_directory_without_deleting_it() {
        static PARENT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let parent = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-owned-parent", &PARENT_SEQ);
        let occupied = parent.path().join(format!("slot-{}-0", std::process::id()));
        std::fs::create_dir(&occupied).unwrap();
        let sentinel = occupied.join("keep.txt");
        std::fs::write(&sentinel, "keep").unwrap();

        let child_seq = std::sync::atomic::AtomicU64::new(0);
        let owned = OwnedTempDir::create_in(parent.path(), "slot", &child_seq);
        assert_ne!(owned.path(), occupied);
        assert!(owned.path().is_dir());
        let owned_path = owned.path().to_path_buf();
        drop(owned);

        assert!(!owned_path.exists());
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "keep");
    }

    #[test]
    fn manual_refresh_toast_matches_electron_messages() {
        assert_eq!(manual_refresh_toast(&Decision::Unchanged, "a.md").as_deref(), Some("已是磁盘最新版本"));
        assert_eq!(manual_refresh_toast(&Decision::Reload, "a.md").as_deref(), Some("已从磁盘刷新"));
        assert_eq!(manual_refresh_toast(&Decision::Conflict, "a.md"), None);
        assert_eq!(
            manual_refresh_toast(&Decision::Missing, "a.md").as_deref(),
            Some("保留当前内容：a.md 已不在磁盘上")
        );
        assert_eq!(
            manual_refresh_toast(&Decision::Unreadable("io".into()), "a.md").as_deref(),
            Some("保留当前内容：io")
        );
    }

    #[test]
    fn index_changes_for_batch_covers_standalone_and_excluded_paths() {
        use crate::backlinks::LibraryChange;
        let standalone = PathBuf::from("/standalone");
        let excluded_root = PathBuf::from("/lib");
        let open_folders = vec![standalone.clone(), excluded_root.clone()];

        // Creating a sibling in a standalone folder outside library roots still emits folder + note invalidations.
        let b1 = batch(vec![ch("/standalone/New.md", Action::Added)]);
        assert_eq!(
            index_changes_for_batch(&b1, &open_folders),
            vec![
                LibraryChange::Folders(vec![standalone.clone()]),
                LibraryChange::Notes(vec![PathBuf::from("/standalone/New.md")]),
            ]
        );

        // Editing a sibling note in an excluded subfolder still emits a note invalidation for excerpt refresh.
        let b2 = batch(vec![ch("/lib/excluded/Note.md", Action::Modified)]);
        assert_eq!(
            index_changes_for_batch(&b2, &open_folders),
            vec![LibraryChange::Notes(vec![PathBuf::from("/lib/excluded/Note.md")])]
        );

        // Temp atomic save files and .git changes are ignored.
        let b3 = batch(vec![
            ch("/standalone/.marklore-new-1-0.tmp", Action::Added),
            ch("/lib/.git/index", Action::Modified),
        ]);
        assert!(index_changes_for_batch(&b3, &open_folders).is_empty());
    }

    #[test]
    fn desired_disk_watches_tracks_standalone_index_subfolders_and_releases_on_close() {
        let roots = vec![PathBuf::from("/lib")];
        let sub = PathBuf::from("/standalone/Sub");
        let idx = PathBuf::from("/standalone/_目录.md");
        let note_in_lib = PathBuf::from("/lib/Note.md");

        let with_sub = desired_disk_watches(
            &roots,
            &[
                (idx.clone(), true, vec![sub.clone()]),
                (note_in_lib.clone(), false, Vec::new()),
            ],
        );
        assert!(with_sub.contains(&(PathBuf::from("/lib"), true)));
        assert!(with_sub.contains(&(PathBuf::from("/standalone"), false)));
        assert!(with_sub.contains(&(sub.clone(), false)));

        // When index view leaves rich/edit mode (e.g. Source) or tab closes, subfolder watch is released.
        let left_index = desired_disk_watches(&roots, &[(idx.clone(), false, vec![sub.clone()])]);
        assert!(!left_index.contains(&(sub.clone(), false)));

        let closed = desired_disk_watches(&roots, &[(note_in_lib, false, Vec::new())]);
        assert!(!closed.contains(&(PathBuf::from("/standalone"), false)));
        assert!(!closed.contains(&(sub, false)));
    }

    #[test]
    fn link_targets_no_watched_folder_reports_are_polled() {
        // Review folders6 #3 (#T358).
        let want = BTreeSet::from([(PathBuf::from("/lib"), true), (PathBuf::from("/out"), false)]);
        let targets = [
            ("/LIB/a/n.md", true),
            ("/lib/.drafts/n.md", false),
            ("/lib/a/node_modules", false),
            ("/out/m.md", true),
            ("/out/.m.md", false),
            ("/out/sub/m.md", false),
            ("/library/m.md", true),
            ("/elsewhere/m.md", false),
        ];
        for reports_hidden in [true, false] {
            let polled = uncovered_targets(
                &want, reports_hidden,
                targets.iter().map(|(p, was)| (Path::new(*p), TargetRule::Badge, Some(*was), 1, false)),
            );
            let expected: &[(&str, bool)] = if reports_hidden {
                &[
                    ("/out/sub/m.md", false),
                    ("/library/m.md", true),
                    ("/elsewhere/m.md", false),
                ]
            } else {
                &[
                    ("/lib/.drafts/n.md", false),
                    ("/lib/a/node_modules", false),
                    ("/out/.m.md", false),
                    ("/out/sub/m.md", false),
                    ("/library/m.md", true),
                    ("/elsewhere/m.md", false),
                ]
            };
            let expect: BTreeMap<(PathBuf, TargetRule), TargetExpect> = expected
                .iter()
                .map(|(p, was)| ((PathBuf::from(p), TargetRule::Badge), TargetExpect::from_obs(*was, 1)))
                .collect();
            assert_eq!(polled, expect);
        }
    }

    #[test]
    fn an_index_edited_in_a_listed_folder_outside_the_library_lists_it_and_its_parent() {
        // Review folders6 #4 (#T356).
        let roots = vec![PathBuf::from("/lib")];
        let out = Path::new("/out");
        let c = |p: &str, action| crate::watch::Change { path: PathBuf::from(p), action };
        let set = |ps: &[&str]| ps.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
        // Right in the folder: as before, whatever the change.
        assert_eq!(outside_relist(out, &roots, &[c("/out/n.md", Action::Modified)]), set(&["/out"]));
        // A listed subfolder's own index: the subfolder and the folder above.
        assert_eq!(outside_relist(out, &roots, &[c("/out/sub/SUMMARY.md", Action::Modified)]), set(&["/out", "/out/sub"]));
        assert_eq!(
            outside_relist(out, &roots, &[c("/out/sub/deep/_目录.md", Action::Added)]),
            set(&["/out/sub", "/out/sub/deep"])
        );
        // An entry created deeper: its folder; a note edited there: nothing.
        assert_eq!(outside_relist(out, &roots, &[c("/out/sub/x.md", Action::Added)]), set(&["/out/sub"]));
        assert!(outside_relist(out, &roots, &[c("/out/sub/x.md", Action::Modified)]).is_empty());
        // Hidden, the folder itself, elsewhere, or in the library: not here.
        let none = [
            c("/out/.git/SUMMARY.md", Action::Modified),
            c("/out", Action::Modified),
            c("/other/SUMMARY.md", Action::Modified),
        ];
        assert!(outside_relist(out, &roots, &none).is_empty());
        assert!(outside_relist(Path::new("/"), &roots, &[c("/lib/a/SUMMARY.md", Action::Modified)]).is_empty());
    }

    #[test]
    fn removing_or_renaming_dotted_folder_with_indexed_descendants_rescans() {
        // The batch is planned without a look at the disk: an entry with an
        // extension may be a folder, which is found off the UI thread
        // (review folders5 #3, #T352).
        let roots = vec![PathBuf::from("/lib")];
        let notes = ["/lib/v1.2/doc.md", "/lib/dir.md/inner.md", "/lib/v1.20.md"];
        for (path, action) in [("/lib/v1.2", Action::Removed), ("/lib/v1.2", Action::RenamedFrom), ("/lib/dir.md", Action::Removed)] {
            let p = plan(&batch(vec![ch(path, action)]), &roots, &[]);
            assert!(!p.index_rescan);
            assert_eq!(p.unsure, vec![PathBuf::from(path)]);
            assert!(held_indexed_notes(&p.unsure, notes.into_iter()));
        }
        // A file that held no notes, and an edit in place, are not folders.
        let p = plan(&batch(vec![ch("/lib/pic.png", Action::Removed)]), &roots, &[]);
        assert!(!p.index_rescan && !held_indexed_notes(&p.unsure, notes.into_iter()));
        assert!(!held_indexed_notes(&[PathBuf::from("/lib/v1.20.md")], notes.into_iter()));
        let p = plan(&batch(vec![ch("/lib/v1.20.md", Action::Modified)]), &roots, &[]);
        assert!(p.unsure.is_empty());
        // A folder there now (created or renamed in), looked at on disk.
        let dir = std::env::temp_dir().join(format!("marklore-extsync-unsure-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("v2.0")).unwrap();
        let store = std::sync::RwLock::default();
        assert!(folder_changed(&[dir.join("v2.0")], &store));
        assert!(!folder_changed(&[dir.join("v2.0.md")], &store));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_is_found_without_waiting_for_the_index_lock() {
        // Review folders6 #5: the look at the disk comes before the lock, so
        // a write to the index under way does not wait on the disk, and a
        // folder found needs no lock at all.
        let dir = std::env::temp_dir().join(format!("marklore-extsync-lock-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("v3.0")).unwrap();
        let store = std::sync::Arc::new(std::sync::RwLock::<marklore_index::store::Store>::default());
        let writing = store.write().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (look_store, paths) = (store.clone(), vec![dir.join("v3.0")]);
        let look = std::thread::spawn(move || tx.send(folder_changed(&paths, &look_store)).unwrap());
        let found = rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(writing);
        look.join().unwrap();
        assert_eq!(found, Ok(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn focus_check_throttles_and_deduplicates_in_flight() {
        let mut disk = DiskState::default();
        let t0 = std::time::Instant::now();
        assert!(disk.begin_focus_check(t0));
        // Second call while still in flight is rejected even after throttle window.
        assert!(!disk.begin_focus_check(t0 + FOCUS_CHECK_THROTTLE * 2));
        disk.end_focus_check();
        // Within throttle window after start, still rejected.
        assert!(!disk.begin_focus_check(t0 + FOCUS_CHECK_THROTTLE / 2));
        // Once throttle elapsed and not in flight, allowed again.
        assert!(disk.begin_focus_check(t0 + FOCUS_CHECK_THROTTLE));
    }

    #[test]
    fn plan_records_non_hidden_library_renames_and_ignores_temp_saves() {
        let roots = vec![PathBuf::from("/lib")];
        let p = plan(
            &batch(vec![
                ch("/lib/.tmp123", Action::RenamedFrom),
                ch("/lib/a.md", Action::RenamedTo),
                ch("/lib/old.md", Action::RenamedFrom),
                ch("/lib/sub/new.md", Action::RenamedTo),
                ch("/lib/dir1", Action::RenamedFrom),
                ch("/lib/dir2", Action::RenamedTo),
            ]),
            &roots,
            &[],
        );
        assert_eq!(
            p.renames,
            vec![
                (PathBuf::from("/lib/old.md"), PathBuf::from("/lib/sub/new.md")),
                (PathBuf::from("/lib/dir1"), PathBuf::from("/lib/dir2")),
            ]
        );
    }

    #[test]
    fn disk_refresh_toast_shows_manual_toast_on_inactive_tabs() {
        assert_eq!(
            disk_refresh_toast(&Decision::Unchanged, "a.md", true, false, false).as_deref(),
            Some("已是磁盘最新版本")
        );
        assert_eq!(
            disk_refresh_toast(&Decision::Reload, "a.md", true, false, false).as_deref(),
            Some("已从磁盘刷新")
        );
        assert_eq!(
            disk_refresh_toast(&Decision::Missing, "a.md", true, false, false).as_deref(),
            Some("保留当前内容：a.md 已不在磁盘上")
        );
        assert_eq!(
            disk_refresh_toast(&Decision::Unreadable("io".into()), "a.md", true, false, false).as_deref(),
            Some("保留当前内容：io")
        );
        assert_eq!(
            disk_refresh_toast(&Decision::Conflict, "a.md", true, false, false),
            None
        );

        assert_eq!(disk_refresh_toast(&Decision::Reload, "a.md", false, false, false), None);
        assert_eq!(disk_refresh_toast(&Decision::Missing, "a.md", false, false, true), None);
        assert_eq!(disk_refresh_toast(&Decision::Unreadable("io".into()), "a.md", false, false, false), None);
        assert_eq!(
            disk_refresh_toast(&Decision::Missing, "a.md", false, true, true).as_deref(),
            Some("保留当前内容：a.md 已不在磁盘上")
        );
        assert_eq!(disk_refresh_toast(&Decision::Missing, "a.md", false, true, false), None);
    }

    #[test]
    fn sync_dirty_flags_uncommitted_inline_edits_and_ime() {
        assert!(!is_sync_dirty(false, false, false, false, false, false, false));
        assert!(is_sync_dirty(true, false, false, false, false, false, false));
        assert!(is_sync_dirty(false, true, false, false, false, false, false));
        assert!(is_sync_dirty(false, false, true, false, false, false, false));
        assert!(is_sync_dirty(false, false, false, true, false, false, false));
        assert!(is_sync_dirty(false, false, false, false, true, false, false));
        assert!(is_sync_dirty(false, false, false, false, false, true, false));
        assert!(is_sync_dirty(false, false, false, false, false, false, true));
    }

    #[test]
    fn uncovered_targets_preserves_disagreeing_observations() {
        // Review folders7 #2 (#T368): two observers checking the same uncovered
        // target with opposite results must not let the second overwrite the first.
        let want = BTreeSet::new();
        let p = PathBuf::from("/outside/x.md");
        let polled = uncovered_targets(
            &want, true,
            [
                (p.as_path(), TargetRule::Badge, Some(false), 1, false),
                (p.as_path(), TargetRule::Badge, Some(true), 2, false),
            ]
            .into_iter(),
        );
        let mut known = HashMap::new();
        assert_eq!(
            crate::watch::target_changes(&mut known, &polled, |_, _| (Some(true), false)),
            vec![crate::watch::Change { path: p.clone(), action: Action::Added }]
        );
        let polled_rev = uncovered_targets(
            &want, true,
            [
                (p.as_path(), TargetRule::Badge, Some(true), 1, false),
                (p.as_path(), TargetRule::Badge, Some(false), 2, false),
            ]
            .into_iter(),
        );
        let mut known_rev = HashMap::new();
        assert_eq!(
            crate::watch::target_changes(&mut known_rev, &polled_rev, |_, _| (Some(false), false)),
            vec![crate::watch::Change { path: p, action: Action::Removed }]
        );
    }

    #[test]
    fn plan_uses_per_watcher_renames_so_interleaved_streams_do_not_misroute_tabs() {
        // Review folders8 #1 (#T368): interleaved RenamedFrom/RenamedTo across
        // two watchers must not move a tab for B.md onto A-new.md.
        let mut pa = None;
        let mut pb = None;
        let (c1, r1) = crate::watch::pair_watcher_renames(vec![ch("/lib/a.md", Action::RenamedFrom)], &mut pa);
        let (c2, r2) = crate::watch::pair_watcher_renames(vec![ch("/lib/b.md", Action::RenamedFrom)], &mut pb);
        let (c3, r3) = crate::watch::pair_watcher_renames(vec![ch("/lib/a-new.md", Action::RenamedTo)], &mut pa);
        let mut co = crate::watch::Coalescer::new(crate::watch::QUIET, crate::watch::MAX_WAIT);
        let now = std::time::Instant::now();
        for (cs, rs) in [(c1, r1), (c2, r2), (c3, r3)] {
            co.push_events(cs, rs, now);
        }
        let b = co.take().unwrap();
        let p = plan(&b, &[PathBuf::from("/lib")], &[PathBuf::from("/lib/a.md"), PathBuf::from("/lib/b.md")]);
        assert_eq!(p.moved, vec![(0, PathBuf::from("/lib/a-new.md"))]);
        assert_eq!(p.renames, vec![(PathBuf::from("/lib/a.md"), PathBuf::from("/lib/a-new.md"))]);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn outside_parent_of_folded_library_root_does_not_add_duplicate_nonrecursive_watch() {
        // Review folders8 #1 (#T368): opening a note in the parent of a folded
        // library root with an index must keep only the recursive watch on that
        // library root, never a duplicate non-recursive badge watch.
        let dir = std::env::temp_dir().join(format!("marklore-extsync-f8-1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let parent = dir.join("parent");
        let lib = parent.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("SUMMARY.md"), "# Lib\n\n- [A](a.md)\n").unwrap();
        std::fs::write(lib.join("a.md"), "# A\n").unwrap();
        let note = parent.join("note.md");
        std::fs::write(&note, "# Parent Note\n").unwrap();

        let lib_canon = lib.canonicalize().unwrap_or(lib.clone());
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            dir.join("settings.json"),
            Some(vec![lib_canon.clone()]),
            true,
        );
        shell
            .update(&mut cx, |s, w, cx| {
                s.tree.as_mut().unwrap().toggle_top(&lib_canon, cx);
                s.open_paths(vec![note.clone()], w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        let watched = shell
            .update(&mut cx, |s, _, _| s.disk.watcher.as_ref().unwrap().watched())
            .unwrap();
        assert!(
            watched.iter().any(|(p, rec)| *rec && same_path(p, &lib_canon)),
            "library root should keep its recursive watch: {watched:?}"
        );
        assert!(
            !watched.iter().any(|(p, rec)| !rec && same_path(p, &lib_canon)),
            "library root must not also get a non-recursive badge watch: {watched:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn cached_folder_skipped_by_recursive_polling_keeps_direct_watch() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-extsync-skipped-folder", &SEQ);
        let parent = dir.path().canonicalize().unwrap();
        let lib = parent.join("lib");
        let skipped = lib.join("__pycache__");
        std::fs::create_dir_all(&skipped).unwrap();
        let inside_note = skipped.join("inside.md");
        let outside_note = parent.join("outside.md");
        std::fs::write(&inside_note, "# Inside\n").unwrap();
        std::fs::write(&outside_note, "# Outside\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            parent.join("settings.json"),
            Some(vec![lib.clone()]),
            true,
        );
        // Opening the inside note expands its folder in the tree.
        shell
            .update(&mut cx, |s, w, cx| s.open_paths(vec![inside_note.clone()], w, cx))
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, w, cx| s.open_paths(vec![outside_note.clone()], w, cx))
            .unwrap();
        cx.run_until_parked();

        shell
            .update(&mut cx, |s, _, _| {
                assert_eq!(s.active_path(), Some(outside_note.as_path()));
                assert!(s.tabs.iter().any(|t| same_path(&t.path, &inside_note)));
                let cached = s.tree.as_ref().unwrap().cached_folders_under(&parent);
                assert!(cached.iter().any(|p| same_path(p, &skipped)), "{cached:?}");
                let watched = s.disk.watcher.as_ref().unwrap().watched();
                assert!(
                    watched.iter().any(|(p, recursive)| *recursive && same_path(p, &lib)),
                    "library root should keep its recursive watch: {watched:?}"
                );
                assert!(
                    !watched.iter().any(|(p, recursive)| !recursive && same_path(p, &lib)),
                    "library root must not get a duplicate non-recursive watch: {watched:?}"
                );
                assert!(
                    watched.iter().any(|(p, recursive)| !recursive && same_path(p, &skipped)),
                    "cached folder skipped by recursive polling should keep a direct watch: {watched:?}"
                );
            })
            .unwrap();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn never_expanded_outside_subfolder_with_badge_is_watched() {
        // Review folders7 #1 (#T368): an outside folder lists a collapsed
        // subfolder with SUMMARY.md; that subfolder must be watched so editing
        // its index updates the displayed badge.
        let dir = std::env::temp_dir().join(format!("marklore-extsync-f7-1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("out");
        let sub = out.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let note = out.join("note.md");
        std::fs::write(&note, "# Note\n").unwrap();
        std::fs::write(sub.join("SUMMARY.md"), "# Sub\n\n- [A](a.md)\n").unwrap();
        std::fs::write(sub.join("a.md"), "# A\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(Vec::new()), true);
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![note.clone()], w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        let sub_canon = sub.canonicalize().unwrap_or(sub.clone());
        let watched = shell
            .update(&mut cx, |s, _, _| s.disk.watcher.as_ref().unwrap().watched())
            .unwrap();
        assert!(
            watched.iter().any(|(p, rec)| !rec && same_path(p, &sub_canon)),
            "never-expanded outside subfolder with badge should be watched: {watched:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn poll_to_watch_handoff_rechecks_newly_covered_target() {
        // Review folders7 #3 (#T368): create an uncovered target, then open
        // another note in its folder (in the background so `tree.outside` does
        // not trigger `refresh_all`) before the next poll; the handoff from
        // target polling to a directory watch must recheck the affected badge.
        let dir = std::env::temp_dir().join(format!("marklore-extsync-f7-3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(lib.join("SUMMARY.md"), "# Lib\n\n- [Target](../outside/target.md)\n").unwrap();
        let lib_note = lib.join("note.md");
        std::fs::write(&lib_note, "# Note\n").unwrap();
        let other = outside.join("other.md");
        std::fs::write(&other, "# Other\n").unwrap();

        let lib_canon = lib.canonicalize().unwrap_or(lib.clone());
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![lib_canon.clone()]), true);
        // Open a library note and a Start tab so `open_paths_inner(..., NewTab, ...)`
        // adds `outside/other.md` in the background without resetting the tree.
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![lib_note.clone()], w, cx);
                s.open_start_tab(w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        let (missing_before, polled_before) = shell
            .update(&mut cx, |s, _, _| {
                (
                    s.tree.as_ref().unwrap().missing_count_for_folder(&lib_canon),
                    s.disk.watcher.as_ref().unwrap().polled_targets(),
                )
            })
            .unwrap();
        assert_eq!(missing_before, 1);
        assert!(
            polled_before.iter().any(|p| p.file_name().and_then(|n| n.to_str()) == Some("target.md")),
            "expected target.md to be polled before opening outside/other.md: {polled_before:?}"
        );

        // Create target.md before the next 2.5s poll, then open outside/other.md
        // in the background so `outside` becomes a watched directory and
        // `target.md` leaves polling without a tree-wide refresh.
        std::fs::write(outside.join("target.md"), "# Target\n").unwrap();
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths_inner(vec![other.clone()], crate::editor::OpenDisposition::NewTab, w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        let (missing_after, polled_after) = shell
            .update(&mut cx, |s, _, _| {
                (
                    s.tree.as_ref().unwrap().missing_count_for_folder(&lib_canon),
                    s.disk.watcher.as_ref().unwrap().polled_targets(),
                )
            })
            .unwrap();
        assert!(
            !polled_after.iter().any(|p| p.file_name().and_then(|n| n.to_str()) == Some("target.md")),
            "target.md should leave polling once outside is watched: {polled_after:?}"
        );
        assert_eq!(missing_after, 0, "handoff from polling to dir watch should recheck target.md");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(all(unix, feature = "shot"))]
    #[test]
    fn symlinked_dir_under_recursive_watch_stays_polled() {
        // Review folders7 #4 (#T368): a recursive watch on `lib` does not
        // descend through symlink `lib/shared -> outside`, so a badge target
        // through `shared` must remain in the polled target set.
        let dir = std::env::temp_dir().join(format!("marklore-extsync-f7-4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, lib.join("shared")).unwrap();
        std::fs::write(lib.join("SUMMARY.md"), "# Lib\n\n- [N](shared/n.md)\n").unwrap();

        let lib_canon = lib.canonicalize().unwrap_or(lib.clone());
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![lib_canon.clone()]), true);

        let polled = shell
            .update(&mut cx, |s, _, _| s.disk.watcher.as_ref().unwrap().polled_targets())
            .unwrap();
        assert!(
            polled.iter().any(|p| same_path(p, &lib_canon.join("shared").join("n.md"))),
            "target through symlinked dir under recursive watch should stay polled: {polled:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn closing_last_outside_tab_stops_outside_watches_and_target_polling() {
        // Review folders7 #6 (#T368): with no library roots, closing the last
        // outside tab clears the outside tree and must stop watching and polling
        // its badges.
        let dir = std::env::temp_dir().join(format!("marklore-extsync-f7-6-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let note = out.join("note.md");
        std::fs::write(&note, "# Note\n").unwrap();
        std::fs::write(out.join("SUMMARY.md"), "# Out\n\n- [Missing](../elsewhere/missing.md)\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(Vec::new()), true);
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![note.clone()], w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        let (watched_before, polled_before) = shell
            .update(&mut cx, |s, _, _| {
                let w = s.disk.watcher.as_ref().unwrap();
                (w.watched(), w.polled_targets())
            })
            .unwrap();
        assert!(!watched_before.is_empty(), "outside dir should be watched while tab is open");
        assert!(!polled_before.is_empty(), "uncovered outside badge target should be polled while tab is open");

        shell
            .update(&mut cx, |s, w, cx| {
                s.remove(0, w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        let (watched_after, polled_after) = shell
            .update(&mut cx, |s, _, _| {
                let w = s.disk.watcher.as_ref().unwrap();
                (w.watched(), w.polled_targets())
            })
            .unwrap();
        assert!(watched_after.is_empty(), "outside dir watches should stop after closing last tab: {watched_after:?}");
        assert!(polled_after.is_empty(), "outside badge polling should stop after closing last tab: {polled_after:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn missing_disk_toast_names_index_page_by_its_folder_display_name() {
        let dir = std::env::temp_dir().join(format!("marklore-extsync-index-toast-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("titled");
        std::fs::create_dir_all(&folder).unwrap();
        let idx = folder.join("_目录.md");
        std::fs::write(&idx, "# Own heading\n\n- [A](a.md)\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell
            .update(&mut cx, |s, window, cx| {
                let ed = crate::editor::state_tests::test_editor(idx.clone(), "# Own heading\n\n- [A](a.md)\n", cx);
                let ix = s.insert_tab(idx.clone(), ed.clone(), false, cx);
                s.activate(ix, window, cx);
                s.apply_disk_inner(ed.entity_id(), Disk::Missing, true, window, cx);
                assert_eq!(
                    s.toast.as_ref().map(|t| t.message.as_str()),
                    Some("保留当前内容：Own heading 已不在磁盘上")
                );
            })
            .unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hidden_folder_is_covered_only_when_the_system_reports_it() {
        let watched = vec![("/lib".to_string(), true), ("/out".to_string(), false)];
        assert!(target_covered(&watched, "/lib/.drafts/n.md", false, true));
        assert!(!target_covered(&watched, "/lib/.drafts/n.md", false, false));
        assert!(!target_covered(&watched, "/lib/.drafts/n.md", true, true));
        assert!(target_covered(&watched, "/lib/a/node_modules/x.md", false, true));
        assert!(!target_covered(&watched, "/lib/a/node_modules/x.md", false, false));
        assert!(target_covered(&watched, "/out/.m.md", false, true));
        assert!(!target_covered(&watched, "/out/.m.md", false, false));
        assert!(!target_covered(&watched, "/out/sub/m.md", false, true));
        assert!(!target_covered(&watched, "/elsewhere/m.md", false, true));
    }

    #[test]
    fn index_link_target_via_link_stays_polled_under_recursive_watch() {
        let want = BTreeSet::from([(PathBuf::from("/lib"), true)]);
        let rule = TargetRule::IndexLink { library_root: None, file_only: false };
        let via = PathBuf::from("/lib/shared/n.md");
        let normal = PathBuf::from("/lib/normal/m.md");
        let polled = uncovered_targets(
            &want, true,
            [
                (via.as_path(), rule.clone(), Some(true), 1, true),
                (normal.as_path(), rule.clone(), Some(true), 1, false),
            ]
            .into_iter(),
        );
        assert_eq!(
            polled,
            BTreeMap::from([((via, rule), TargetExpect::from_obs(true, 1))])
        );
    }

    #[cfg(feature = "shot")]
    fn try_link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(target, link).is_ok() {
                return true;
            }
            let target_plain = marklore_core::paths::strip_verbatim_path(target);
            let link_plain = marklore_core::paths::strip_verbatim_path(link);
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link_plain.as_ref())
                .arg(target_plain.as_ref())
                .status()
                .is_ok_and(|s| s.success())
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn recheck_badges_skips_unchanged_watch_sync_while_in_place_edit_reloads_tab() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-extsync-recheck", &SEQ);
        let base = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let lib = base.join("lib");
        let plain = lib.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let note = lib.join("note.md");
        std::fs::write(&note, "# Note\n\nv1\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            true,
        );
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![note.clone()], w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        let (follow_before, checks_before) = shell
            .update(&mut cx, |s, _, _| (s.disk.follow_disk_calls, s.disk.disk_checks))
            .unwrap();
        shell
            .update(&mut cx, |s, _, cx| {
                s.recheck_badges(crate::tree::Rechecks::default(), cx);
                s.tree.as_mut().unwrap().relist(Some(vec![plain.clone()]), cx);
            })
            .unwrap();
        cx.run_until_parked();
        let (follow_unchanged, checks_unchanged) = shell
            .update(&mut cx, |s, _, _| (s.disk.follow_disk_calls, s.disk.disk_checks))
            .unwrap();
        assert_eq!(follow_unchanged, follow_before);
        assert_eq!(checks_unchanged, checks_before);

        std::fs::write(&note, "# Note\n\nv2\n").unwrap();
        shell
            .update(&mut cx, |s, w, cx| {
                s.on_disk_batch(
                    batch(vec![Change { path: note.clone(), action: Action::Modified }]),
                    w,
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();
        let (follow_after_edit, checks_after_edit, text_after_edit) = shell
            .update(&mut cx, |s, _, cx| {
                let text = s.editor().unwrap().read(cx).note_text();
                (s.disk.follow_disk_calls, s.disk.disk_checks, text)
            })
            .unwrap();
        assert_eq!(follow_after_edit, follow_before);
        assert_eq!(checks_after_edit, checks_before + 1);
        assert_eq!(text_after_edit, "# Note\n\nv2\n");

        shell
            .update(&mut cx, |s, _, cx| {
                s.recheck_badges(
                    crate::tree::Rechecks { follow_disk: true, ..Default::default() },
                    cx,
                );
            })
            .unwrap();
        let (follow_flagged, checks_flagged) = shell
            .update(&mut cx, |s, _, _| (s.disk.follow_disk_calls, s.disk.disk_checks))
            .unwrap();
        assert_eq!(follow_flagged, follow_before + 1);
        assert_eq!(checks_flagged, checks_after_edit);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_disk_read_older_than_a_save_is_done_again() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-extsync-old-read", &SEQ);
        let base = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let lib = base.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("note.md");
        let text = |n: u32| format!("# Note\n\nv{n}\n");
        std::fs::write(&note, text(1)).unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            true,
        );
        shell.update(&mut cx, |s, w, cx| s.open_paths(vec![note.clone()], w, cx)).unwrap();
        cx.run_until_parked();

        // The read got the first text, then the second one was saved, and the
        // third one is in the file by the time the read arrives.
        let shown = shell
            .update(&mut cx, |s, w, cx| {
                let ed = s.editor().unwrap().clone();
                let rev = ed.read(cx).saved_rev();
                s.apply_disk(ed.entity_id(), Disk::Text(text(2)), w, cx);
                assert_ne!(ed.read(cx).saved_rev(), rev);
                std::fs::write(&note, text(3)).unwrap();
                s.apply_disk_read(ed.entity_id(), note.clone(), rev, Disk::Text(text(1)), w, cx);
                ed.read(cx).note_text()
            })
            .unwrap();
        assert_eq!(shown, text(2));
        cx.run_until_parked();
        let shown = shell.update(&mut cx, |s, _, cx| s.editor().unwrap().read(cx).note_text()).unwrap();
        assert_eq!(shown, text(3));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_disk_read_that_ends_after_save_as_leaves_the_tab_alone() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-extsync-save-as", &SEQ);
        let base = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let lib = base.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("note.md");
        std::fs::write(&note, "# Note\n\nv1\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            true,
        );
        shell.update(&mut cx, |s, w, cx| s.open_paths(vec![note.clone()], w, cx)).unwrap();
        cx.run_until_parked();

        std::fs::write(&note, "# Note\n\nv2\n").unwrap();
        let checks_before = shell
            .update(&mut cx, |s, w, cx| {
                let changed = vec![Change { path: note.clone(), action: Action::Modified }];
                s.on_disk_batch(batch(changed), w, cx);
                // The tab is saved elsewhere before the read of the old file ends.
                let ix = s.index_of(s.editor().unwrap().entity_id()).unwrap();
                s.tabs[ix].path = lib.join("copy.md");
                s.disk.disk_checks
            })
            .unwrap();
        cx.run_until_parked();
        let (checks_after, text) = shell
            .update(&mut cx, |s, _, cx| (s.disk.disk_checks, s.editor().unwrap().read(cx).note_text()))
            .unwrap();
        assert_eq!(checks_after, checks_before);
        assert_eq!(text, "# Note\n\nv1\n");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn index_target_through_linked_dir_is_detected_and_polled() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-extsync-ix-link", &SEQ);
        let base = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let lib = base.join("lib");
        let normal = lib.join("normal");
        let outside = base.join("outside");
        let standalone = base.join("standalone");
        let shared = lib.join("shared");
        std::fs::create_dir_all(&normal).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&standalone).unwrap();
        if !try_link_dir(&outside, &shared) {
            return;
        }
        let linked_note = shared.join("n.md");
        let normal_note = normal.join("m.md");
        std::fs::write(outside.join("n.md"), "# Linked\n").unwrap();
        std::fs::write(&normal_note, "# Normal\n").unwrap();
        let idx_path = standalone.join("SUMMARY.md");
        std::fs::write(
            &idx_path,
            "# Standalone\n\n- [Linked](../lib/shared/n.md)\n- [Normal](../lib/normal/m.md)\n",
        )
        .unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            true,
        );
        let ed = shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![idx_path.clone()], w, cx);
                s.editor().cloned().expect("the index page is open")
            })
            .unwrap();
        // Preparing the page reads the Shell, so not from within its update.
        // The first time loads the folder, the second checks the links.
        let window: gpui::AnyWindowHandle = shell.into();
        for _ in 0..2 {
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        let _ = e.prepare_index_view_render(w, cx);
                    });
                })
                .unwrap();
            cx.run_until_parked();
        }

        shell
            .update(&mut cx, |s, _, cx| {
                let targets = s.editor().unwrap().read(cx).index_link_targets();
                let linked_entry = targets.iter().find(|(p, ..)| same_path(p, &linked_note));
                let normal_entry = targets.iter().find(|(p, ..)| same_path(p, &normal_note));
                assert_eq!(linked_entry.map(|t| t.4), Some(true), "targets={targets:?}");
                assert_eq!(normal_entry.map(|t| t.4), Some(false), "targets={targets:?}");
                let want = BTreeSet::from([(lib.clone(), true)]);
                let only_ix = uncovered_targets(
                    &want, true,
                    targets
                        .iter()
                        .map(|(p, r, was, g, via)| (p.as_path(), r.clone(), *was, *g, *via)),
                );
                assert!(only_ix.keys().any(|(p, _)| same_path(p, &linked_note)));
                assert!(!only_ix.keys().any(|(p, _)| same_path(p, &normal_note)));
                let polled = s.disk.watcher.as_ref().unwrap().polled_targets();
                assert!(
                    polled.iter().any(|p| same_path(p, &linked_note)),
                    "index target through linked dir should stay polled: {polled:?}"
                );
                assert!(
                    !polled.iter().any(|p| same_path(p, &normal_note)),
                    "normal index target under recursive root should not be polled: {polled:?}"
                );
            })
            .unwrap();
        drop(cx);
        #[cfg(windows)]
        let _ = std::fs::remove_dir(&shared);
        #[cfg(not(windows))]
        let _ = std::fs::remove_file(&shared);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn external_folder_rename_moves_loaded_unloaded_and_draft_tabs_and_missing_draft_keeps_text() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-extsync-lazy-rename", &SEQ);
        let base = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let lib = base.join("lib");
        let old_dir = lib.join("old_dir");
        let new_dir = lib.join("new_dir");
        std::fs::create_dir_all(&old_dir).unwrap();
        let loaded = old_dir.join("loaded.md");
        let clean_lazy = old_dir.join("clean_lazy.md");
        let draft_lazy = old_dir.join("draft_lazy.md");
        std::fs::write(&loaded, "# Loaded\n").unwrap();
        std::fs::write(&clean_lazy, "# Clean\n").unwrap();
        std::fs::write(&draft_lazy, "# Disk\n").unwrap();

        let make_state = |path: PathBuf, file_draft| crate::session::TabState {
            path,
            mode: crate::modes::Mode::Read,
            block: 0,
            offset_y: 0.0,
            caret: None,
            source_top: None,
            folds: Vec::new(),
            details: None,
            generated: false,
            group_id: None,
            draft: None,
            file_draft,
        };

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let (loaded_id, clean_id, draft_id) = shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![loaded.clone()], w, cx);
                let loaded_id = s.tabs.last().unwrap().id;
                let clean_tab = s.make_lazy_tab(clean_lazy.clone(), make_state(clean_lazy.clone(), None), cx);
                let clean_id = clean_tab.id;
                let draft_tab = s.make_lazy_tab(
                    draft_lazy.clone(),
                    make_state(
                        draft_lazy.clone(),
                        Some(crate::session::FileDraftState {
                            text: "# Draft\n\nunsaved\n".into(),
                            base: "# Disk\n".into(),
                        }),
                    ),
                    cx,
                );
                let draft_id = draft_tab.id;
                s.tabs.push(clean_tab);
                s.tabs.push(draft_tab);
                (loaded_id, clean_id, draft_id)
            })
            .unwrap();

        std::fs::rename(&old_dir, &new_dir).unwrap();
        shell
            .update(&mut cx, |s, w, cx| {
                s.on_disk_batch(
                    Batch {
                        renames: vec![(old_dir.clone(), new_dir.clone())],
                        ..Batch::default()
                    },
                    w,
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();

        shell
            .update(&mut cx, |s, w, cx| {
                let l_ix = s.tabs.iter().position(|t| t.id == loaded_id).unwrap();
                let c_ix = s.tabs.iter().position(|t| t.id == clean_id).unwrap();
                let d_ix = s.tabs.iter().position(|t| t.id == draft_id).unwrap();
                assert_eq!(s.tabs[l_ix].path, new_dir.join("loaded.md"));
                assert_eq!(s.tabs[l_ix].editor().unwrap().read(cx).file, new_dir.join("loaded.md"));
                assert!(s.tabs[c_ix].is_lazy());
                assert_eq!(s.tabs[c_ix].path, new_dir.join("clean_lazy.md"));
                assert_eq!(s.tabs[c_ix].lazy_state().unwrap().path, new_dir.join("clean_lazy.md"));
                assert!(s.tabs[d_ix].is_lazy());
                assert_eq!(s.tabs[d_ix].path, new_dir.join("draft_lazy.md"));
                assert_eq!(s.tabs[d_ix].lazy_state().unwrap().path, new_dir.join("draft_lazy.md"));
                assert_eq!(
                    s.tabs[d_ix].lazy_state().unwrap().file_draft.as_ref().unwrap().text,
                    "# Draft\n\nunsaved\n"
                );

                let c_ed = s.hydrate_tab(c_ix, w, cx).unwrap();
                assert_eq!(c_ed.read(cx).note_text(), "# Clean\n");
                let d_ed = s.hydrate_tab(d_ix, w, cx).unwrap();
                assert_eq!(d_ed.read(cx).note_text(), "# Draft\n\nunsaved\n");
                assert!(s.tabs[d_ix].dirty);
                assert!(!s.disk.conflicts.contains_key(&d_ed.entity_id()));

                // Missing file: a lazy draft tab keeps its text; a clean lazy tab is removed.
                let gone_draft = new_dir.join("gone_draft.md");
                let gone_clean = new_dir.join("gone_clean.md");
                let gd_tab = s.make_lazy_tab(
                    gone_draft.clone(),
                    make_state(
                        gone_draft,
                        Some(crate::session::FileDraftState {
                            text: "# Gone Draft\n\nkeep me\n".into(),
                            base: "# Disk\n".into(),
                        }),
                    ),
                    cx,
                );
                let gd_id = gd_tab.id;
                let gc_tab = s.make_lazy_tab(gone_clean.clone(), make_state(gone_clean, None), cx);
                let gc_id = gc_tab.id;
                let gd_ix = s.tabs.len();
                s.tabs.push(gd_tab);
                let gc_ix = s.tabs.len();
                s.tabs.push(gc_tab);

                assert_eq!(s.ensure_tab_hydrated_for_activate(gd_ix, w, cx), Some(gd_ix));
                let gd_pos = s.tabs.iter().position(|t| t.id == gd_id).unwrap();
                assert!(s.tabs[gd_pos].untitled);
                assert!(s.tabs[gd_pos].dirty);
                assert_eq!(
                    s.tabs[gd_pos].editor().unwrap().read(cx).note_text(),
                    "# Gone Draft\n\nkeep me\n"
                );

                s.toast = None;
                let _ = s.ensure_tab_hydrated_for_activate(gc_ix, w, cx);
                assert!(s.tabs.iter().all(|t| t.id != gc_id));
                assert!(s.toast.is_some());
            })
            .unwrap();
        drop(cx);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn external_replace_save_keeps_lazy_and_loaded_tabs_on_original_path() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-extsync-replace-save", &SEQ);
        let base = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let lib = base.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let a = lib.join("a.md");
        let a_bak = lib.join("a.md~");
        let a_tmp = lib.join("a.md.tmp");
        let b = lib.join("b.md");
        let b_bak = lib.join("b.md~");
        let b_tmp = lib.join("b.md.tmp");
        std::fs::write(&a, "# Old A\n").unwrap();
        std::fs::write(&b, "# Old B\n").unwrap();

        let make_state = |path: PathBuf| crate::session::TabState {
            path,
            mode: crate::modes::Mode::Read,
            block: 0,
            offset_y: 0.0,
            caret: None,
            source_top: None,
            folds: Vec::new(),
            details: None,
            generated: false,
            group_id: None,
            draft: None,
            file_draft: None,
        };

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let (a_id, b_id) = shell
            .update(&mut cx, |s, w, cx| {
                let lazy = s.make_lazy_tab(a.clone(), make_state(a.clone()), cx);
                let a_id = lazy.id;
                s.tabs.push(lazy);
                s.open_paths(vec![b.clone()], w, cx);
                let b_id = s.tabs.last().unwrap().id;
                s.stop_disk_watch();
                (a_id, b_id)
            })
            .unwrap();
        cx.run_until_parked();

        std::fs::rename(&a, &a_bak).unwrap();
        std::fs::write(&a_tmp, "# New A\n").unwrap();
        std::fs::rename(&a_tmp, &a).unwrap();
        std::fs::remove_file(&a_bak).unwrap();
        std::fs::rename(&b, &b_bak).unwrap();
        std::fs::write(&b_tmp, "# New B\n").unwrap();
        std::fs::rename(&b_tmp, &b).unwrap();
        std::fs::remove_file(&b_bak).unwrap();

        let mut pending = None;
        let (cs, rs) = crate::watch::pair_watcher_renames(
            vec![
                Change { path: a.clone(), action: Action::RenamedFrom },
                Change { path: a_bak.clone(), action: Action::RenamedTo },
                Change { path: a_tmp.clone(), action: Action::Added },
                Change { path: a_tmp.clone(), action: Action::Modified },
                Change { path: a_tmp.clone(), action: Action::RenamedFrom },
                Change { path: a.clone(), action: Action::RenamedTo },
                Change { path: a_bak.clone(), action: Action::Removed },
                Change { path: b.clone(), action: Action::RenamedFrom },
                Change { path: b_bak.clone(), action: Action::RenamedTo },
                Change { path: b_tmp.clone(), action: Action::Added },
                Change { path: b_tmp.clone(), action: Action::Modified },
                Change { path: b_tmp.clone(), action: Action::RenamedFrom },
                Change { path: b.clone(), action: Action::RenamedTo },
                Change { path: b_bak.clone(), action: Action::Removed },
            ],
            &mut pending,
        );
        let mut co = crate::watch::Coalescer::new(crate::watch::QUIET, crate::watch::MAX_WAIT);
        co.push_events(cs, rs, std::time::Instant::now());
        let batch = co.take().unwrap();

        shell
            .update(&mut cx, |s, w, cx| {
                s.on_disk_batch(batch, w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        shell
            .update(&mut cx, |s, w, cx| {
                let a_ix = s.tabs.iter().position(|t| t.id == a_id).unwrap();
                let b_ix = s.tabs.iter().position(|t| t.id == b_id).unwrap();
                assert!(s.tabs[a_ix].is_lazy());
                assert_eq!(s.tabs[a_ix].path, a);
                assert_eq!(s.tabs[a_ix].lazy_state().unwrap().path, a);
                assert_eq!(s.tabs[b_ix].path, b);
                assert_eq!(s.tabs[b_ix].editor().unwrap().read(cx).file, b);
                assert_eq!(s.tabs[b_ix].editor().unwrap().read(cx).note_text(), "# New B\n");
                let sess = s.capture_session(cx).unwrap();
                let saved_paths: Vec<_> = sess.tabs.iter().map(|t| t.path.clone()).collect();
                assert!(saved_paths.contains(&a) && saved_paths.contains(&b), "{saved_paths:?}");
                assert!(!saved_paths.contains(&a_bak) && !saved_paths.contains(&b_bak), "{saved_paths:?}");
                let a_ed = s.hydrate_tab(a_ix, w, cx).unwrap();
                assert_eq!(a_ed.read(cx).note_text(), "# New A\n");
            })
            .unwrap();
        drop(cx);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn slow_backup_save_across_two_batches_stays_on_note_and_real_rename_still_follows() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-extsync-hold-rename", &SEQ);
        let base = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let lib = base.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let a = lib.join("a.md");
        let a_bak = lib.join("a.md~");
        let a_tmp = lib.join("a.md.tmp");
        let b = lib.join("b.md");
        let b_bak = lib.join("b.md~");
        let c = lib.join("c.md");
        let c_moved = lib.join("c_moved.md");
        let d = lib.join("d.md");
        let d_moved = lib.join("d_moved.md");
        std::fs::write(&a, "# Old A\n").unwrap();
        std::fs::write(&b, "# Old B\n").unwrap();
        std::fs::write(&c, "# C\n").unwrap();
        std::fs::write(&d, "# D\n").unwrap();

        let make_batch = |events: Vec<Change>| {
            let mut pending = None;
            let (cs, rs) = crate::watch::pair_watcher_renames(events, &mut pending);
            let mut co = crate::watch::Coalescer::new(crate::watch::QUIET, crate::watch::MAX_WAIT);
            co.push_events(cs, rs, std::time::Instant::now());
            co.take().unwrap()
        };

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let (a_ed, b_ed, c_ed, d_ed) = shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![a.clone(), b.clone(), c.clone(), d.clone()], w, cx);
                let a_ed = s.tabs[0].editor().cloned().unwrap();
                let b_ed = s.tabs[1].editor().cloned().unwrap();
                let c_ed = s.tabs[2].editor().cloned().unwrap();
                let d_ed = s.tabs[3].editor().cloned().unwrap();
                b_ed.update(cx, |e, cx| e.replace_text_in_memory("# B\n\nunsaved\n".into(), cx));
                d_ed.update(cx, |e, cx| e.replace_text_in_memory("# D\n\nunsaved\n".into(), cx));
                s.stop_disk_watch();
                (a_ed, b_ed, c_ed, d_ed)
            })
            .unwrap();
        cx.run_until_parked();

        // 1. Clean note saved through a backup in two batches stays on a.md and reloads.
        std::fs::rename(&a, &a_bak).unwrap();
        std::fs::write(&a_tmp, "# New A\n").unwrap();
        std::fs::rename(&a_tmp, &a).unwrap();
        std::fs::remove_file(&a_bak).unwrap();
        let a_b1 = make_batch(vec![
            Change { path: a.clone(), action: Action::RenamedFrom },
            Change { path: a_bak.clone(), action: Action::RenamedTo },
        ]);
        let a_b2 = make_batch(vec![
            Change { path: a_tmp.clone(), action: Action::Added },
            Change { path: a_tmp.clone(), action: Action::Modified },
            Change { path: a_tmp.clone(), action: Action::RenamedFrom },
            Change { path: a.clone(), action: Action::RenamedTo },
            Change { path: a_bak.clone(), action: Action::Removed },
        ]);
        shell
            .update(&mut cx, |s, w, cx| {
                s.on_disk_batch(a_b1, w, cx);
                assert!(s.disk.held_batch.is_some());
                assert_eq!(s.tabs[0].path, a);
                s.on_disk_batch(a_b2, w, cx);
                assert!(s.disk.held_batch.is_none());
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, cx| {
                assert_eq!(s.tabs[0].path, a);
                assert_eq!(a_ed.read(cx).file, a);
                assert_eq!(a_ed.read(cx).note_text(), "# New A\n");
            })
            .unwrap();

        // 2. Dirty note saved through a backup in two batches keeps unsaved text and flags a conflict.
        std::fs::rename(&b, &b_bak).unwrap();
        std::fs::write(&b, "# New B\n").unwrap();
        std::fs::remove_file(&b_bak).unwrap();
        let b_b1 = make_batch(vec![
            Change { path: b.clone(), action: Action::RenamedFrom },
            Change { path: b_bak.clone(), action: Action::RenamedTo },
        ]);
        let b_b2 = make_batch(vec![
            Change { path: b.clone(), action: Action::Added },
            Change { path: b_bak.clone(), action: Action::Removed },
        ]);
        shell
            .update(&mut cx, |s, w, cx| {
                s.on_disk_batch(b_b1, w, cx);
                assert!(s.disk.held_batch.is_some());
                s.on_disk_batch(b_b2, w, cx);
                assert!(s.disk.held_batch.is_none());
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, cx| {
                assert_eq!(s.tabs[1].path, b);
                assert_eq!(b_ed.read(cx).file, b);
                assert_eq!(b_ed.read(cx).note_text(), "# B\n\nunsaved\n");
                assert!(s.disk.conflicts.contains_key(&b_ed.entity_id()));
            })
            .unwrap();

        // 3. Real rename of a clean open note waits for RENAME_HOLD and then follows.
        std::fs::rename(&c, &c_moved).unwrap();
        let c_b = make_batch(vec![
            Change { path: c.clone(), action: Action::RenamedFrom },
            Change { path: c_moved.clone(), action: Action::RenamedTo },
        ]);
        shell
            .update(&mut cx, |s, w, cx| {
                s.on_disk_batch(c_b, w, cx);
                assert!(s.disk.held_batch.is_some());
                assert_eq!(s.tabs[2].path, c);
                // Back in the window meanwhile: the note is not reported as gone.
                s.apply_disk(c_ed.entity_id(), Disk::Missing, w, cx);
                assert!(!s.disk.missing.contains(&c_ed.entity_id()));
                // A change of another file does not end the wait.
                let other = lib.join("other.md");
                std::fs::write(&other, "# Other\n").unwrap();
                s.on_disk_batch(make_batch(vec![Change { path: other, action: Action::Added }]), w, cx);
                assert!(s.disk.held_batch.is_some());
                assert_eq!(s.tabs[2].path, c);
            })
            .unwrap();
        cx.executor().advance_clock(RENAME_HOLD);
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, cx| {
                assert!(s.disk.held_batch.is_none());
                assert_eq!(s.tabs[2].path, c_moved);
                assert_eq!(c_ed.read(cx).file, c_moved);
            })
            .unwrap();

        // 4. Real rename of a dirty open note follows after RENAME_HOLD and keeps unsaved text.
        std::fs::rename(&d, &d_moved).unwrap();
        let d_b = make_batch(vec![
            Change { path: d.clone(), action: Action::RenamedFrom },
            Change { path: d_moved.clone(), action: Action::RenamedTo },
        ]);
        shell
            .update(&mut cx, |s, w, cx| {
                s.on_disk_batch(d_b, w, cx);
                assert!(s.disk.held_batch.is_some());
                assert_eq!(s.tabs[3].path, d);
            })
            .unwrap();
        cx.executor().advance_clock(RENAME_HOLD);
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, cx| {
                assert!(s.disk.held_batch.is_none());
                assert_eq!(s.tabs[3].path, d_moved);
                assert_eq!(d_ed.read(cx).file, d_moved);
                assert_eq!(d_ed.read(cx).note_text(), "# D\n\nunsaved\n");
                assert!(!s.disk.conflicts.contains_key(&d_ed.entity_id()));
            })
            .unwrap();
        drop(cx);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn uncertain_chained_rename_and_overflow_keep_tab_path_and_mark_missing() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = OwnedTempDir::create_in(&std::env::temp_dir(), "marklore-extsync-uncertain-chain", &SEQ);
        let base = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let lib = base.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let a = lib.join("a.md");
        let b = lib.join("b.md");
        let c = lib.join("c.md");
        let d = lib.join("d.md");
        let bak = lib.join("bak.md");
        let tmp = lib.join("tmp.md");
        let dirty = lib.join("dirty.md");
        let dirty_d = lib.join("dirty_d.md");
        std::fs::write(&a, "# A\n").unwrap();
        std::fs::write(&c, "# C\n").unwrap();
        std::fs::write(&dirty, "# Dirty\n").unwrap();

        let make_batch = |events: Vec<Change>| {
            let mut pending = None;
            let (cs, rs) = crate::watch::pair_watcher_renames(events, &mut pending);
            let mut co = crate::watch::Coalescer::new(crate::watch::QUIET, crate::watch::MAX_WAIT);
            co.push_events(cs, rs, std::time::Instant::now());
            co.take().unwrap()
        };

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let (a_ed, dirty_ed) = shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![a.clone(), dirty.clone()], w, cx);
                let a_ed = s.tabs[0].editor().cloned().unwrap();
                let dirty_ed = s.tabs[1].editor().cloned().unwrap();
                dirty_ed.update(cx, |e, cx| e.replace_text_in_memory("# Dirty\n\nunsaved\n".into(), cx));
                s.stop_disk_watch();
                (a_ed, dirty_ed)
            })
            .unwrap();
        cx.run_until_parked();

        // Simulate 7-step chained rename+save where `a` ends up at `d` after ambiguous steps.
        std::fs::rename(&a, &b).unwrap();
        std::fs::rename(&c, &a).unwrap();
        std::fs::rename(&a, &bak).unwrap();
        std::fs::write(&tmp, "# Other\n").unwrap();
        std::fs::rename(&tmp, &a).unwrap();
        std::fs::remove_file(&bak).unwrap();
        std::fs::rename(&a, &d).unwrap();
        std::fs::remove_file(&b).unwrap();
        let chain = make_batch(vec![
            Change { path: a.clone(), action: Action::RenamedFrom },
            Change { path: b.clone(), action: Action::RenamedTo },
            Change { path: c.clone(), action: Action::RenamedFrom },
            Change { path: a.clone(), action: Action::RenamedTo },
            Change { path: a.clone(), action: Action::RenamedFrom },
            Change { path: bak.clone(), action: Action::RenamedTo },
            Change { path: tmp.clone(), action: Action::Added },
            Change { path: tmp.clone(), action: Action::RenamedFrom },
            Change { path: a.clone(), action: Action::RenamedTo },
            Change { path: bak.clone(), action: Action::Removed },
            Change { path: a.clone(), action: Action::RenamedFrom },
            Change { path: d.clone(), action: Action::RenamedTo },
            Change { path: b.clone(), action: Action::Removed },
        ]);
        shell
            .update(&mut cx, |s, w, cx| {
                s.on_disk_batch(chain, w, cx);
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, cx| {
                assert_eq!(s.tabs[0].path, a);
                assert_eq!(a_ed.read(cx).file, a);
                assert_eq!(a_ed.read(cx).note_text(), "# A\n");
                assert!(s.disk.missing.contains(&a_ed.entity_id()));
            })
            .unwrap();

        // Held rename for dirty tab followed by overflow rescan drops stale rename and keeps unsaved text.
        std::fs::rename(&dirty, &dirty_d).unwrap();
        let held = make_batch(vec![
            Change { path: dirty.clone(), action: Action::RenamedFrom },
            Change { path: dirty_d.clone(), action: Action::RenamedTo },
        ]);
        shell
            .update(&mut cx, |s, w, cx| {
                s.on_disk_batch(held, w, cx);
                assert!(s.disk.held_batch.is_some());
                s.on_disk_batch(Batch { rescan: true, ..Batch::default() }, w, cx);
                assert!(s.disk.held_batch.is_none());
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, cx| {
                assert_eq!(s.tabs[1].path, dirty);
                assert_eq!(dirty_ed.read(cx).file, dirty);
                assert_eq!(dirty_ed.read(cx).note_text(), "# Dirty\n\nunsaved\n");
                assert!(s.disk.missing.contains(&dirty_ed.entity_id()));
            })
            .unwrap();
        drop(cx);
    }
}
