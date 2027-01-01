//! Library-wide backlinks index (built off the UI thread), per-block
//! backlink badges and floating card (`src/backlinks.js`, `src/backlinks.css`),
//! broken-link detection, and `修复链接…` repair dialog (`desktop/note-repair.mjs`,
//! `src/tree-dialogs.js`). Hover/linger timer pattern adapted from
//! Ely-GPUI-Components (`crates/ely-core/src/overlays/hover.rs`) and list
//! keyboard selection from `crates/ely-core/src/lists/select.rs`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Poll, Waker};
use std::time::{Duration, Instant, UNIX_EPOCH};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, KeyBinding, MouseButton, Pixels, Point,
    ScrollHandle, Size, Task, Window, actions, canvas, div, point, px, size,
};
use marklore_core::backlinks::{
    AnchorInfo, AnchorKind, BacklinkEntry, CandidateReason, LinkPickerNote, LinkStatus, MAX_BYTES,
    RepairAction, RepairOptions, SessionRenames, append_repair_candidates,
    find_same_name_non_markdown, is_admitted_note_path, is_index_name, is_markdown_path,
    is_within, link_picker_rel, note_stem, repair_apply_text, repair_create_note, repair_options,
    repair_options_with_renames_opts, scan_library_bfs_excluding, tidy_snippet,
};
use marklore_core::edit::{Flat, TextPath};
use marklore_core::htmltarget::{Spot, block_has_target};
use marklore_core::model::RawKind;
use marklore_core::treeops::CaseTwins;
use marklore_core::{Block, Document, Inline};
use marklore_index::paths::path_key as index_path_key;
use marklore_index::store::{Loaded, Note, Store, load_notes};

use crate::dialog::DialogFocus;
#[path = "repair_dialog.rs"]
mod repair_dialog;
#[path = "backlinks_status.rs"]
mod status;
pub use repair_dialog::{RepairDialogFocus, RepairDialogState};
pub(crate) use status::BrokenMarks;
#[cfg(test)]
pub(crate) use status::store_link_status;
use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::editor::{Editor, EditorEvent, OpenDisposition, OpenTarget, on_open_click};
use crate::floating::{Align, FloatSpec, Side, mount_in_window, place_floating, record_bounds};
use crate::icons::{self, Icon};
use crate::linkpreview::{
    ListPeek, PeekLocation, PeekPlacement, PeekRequest, PeekSourceKind, PeekStepControl, PeekTrigger,
    wait_to_peek,
};
use crate::links::AnchorLookup;
use crate::shell_style::{elevation, layout, motion, space};
use crate::textblock::{Formulas, TextStyle};

actions!(backlinks_card, [BacklinkUp, BacklinkDown, BacklinkOpen, BacklinkOpenNewTab, BacklinkPeek, BacklinkClose]);

/// The link itself in the note that holds it.
fn link_place(path: PathBuf, line: usize, column: usize, name: &str) -> OpenTarget {
    let anchor = format!("L{line}C{column}");
    if crate::links::is_script_mode() {
        crate::log(&format!("followed backlink {name}#{anchor}"));
    }
    OpenTarget::Note { path, anchor: Some(anchor) }
}

pub fn bind_keys(cx: &mut App) {
    repair_dialog::bind_keys(cx);
    let ctx = Some("BacklinksCard");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", BacklinkUp, ctx),
        KeyBinding::new("down", BacklinkDown, ctx),
        KeyBinding::new("enter", BacklinkOpen, ctx),
        KeyBinding::new("ctrl-enter", BacklinkOpenNewTab, ctx),
        KeyBinding::new("space", BacklinkPeek, ctx),
        KeyBinding::new("escape", BacklinkClose, ctx),
    ]);
}

const CARD_OPEN_DELAY: Duration = Duration::from_millis(crate::shell_style::motion::BACKLINKS_OPEN_MS);
const CARD_CLOSE_GRACE: Duration = Duration::from_millis(crate::shell_style::motion::BACKLINKS_LEAVE_GRACE_MS);
/// Quiet time after typing before the note's own links and anchors are
/// checked again.
const SYNC_PAUSE: Duration = Duration::from_millis(crate::shell_style::motion::INFO_TOOLTIP_HOVER_MS);

// ---------------------------------------------------------------------------
// Store Query Adapters & Single Scan Channel
// ---------------------------------------------------------------------------

pub(crate) fn anchor_from_index(a: &marklore_index::parse::Anchor) -> AnchorInfo {
    AnchorInfo {
        id: a.id.clone(),
        kind: if a.heading_kind { AnchorKind::Heading } else { AnchorKind::Explicit },
        level: if a.heading_kind { a.level as u8 } else { 3 },
        label: String::from_utf16_lossy(&a.label),
        heading: a.heading.clone(),
    }
}

fn store_read(store: &RwLock<Store>) -> std::sync::RwLockReadGuard<'_, Store> {
    store.read().unwrap_or_else(|e| e.into_inner())
}

fn store_write(store: &RwLock<Store>) -> std::sync::RwLockWriteGuard<'_, Store> {
    store.write().unwrap_or_else(|e| e.into_inner())
}

/// Backlinks from other notes (excluding `_目录.md`/`SUMMARY.md`), matching `desktop/main.mjs::backlinks`.
pub(crate) fn store_backlinks(store: &Store, file: &Path) -> Vec<BacklinkEntry> {
    let mut out: Vec<BacklinkEntry> = store
        .backlinks(&file.to_string_lossy())
        .into_iter()
        .filter(|(note, _)| !is_index_name(&note.name))
        .map(|(note, link)| BacklinkEntry {
            source: PathBuf::from(&note.path),
            name: note.name.clone(),
            fragment: link.fragment.clone(),
            section: link.section.clone(),
            snippet: String::from_utf16_lossy(&link.snippet),
            line: link.line as usize,
            column: link.column as usize,
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.line.cmp(&b.line)).then(a.column.cmp(&b.column)));
    out
}

/// Link picker notes & anchors relative to `from` (`desktop/main.mjs::linkTargets`).
pub(crate) fn store_link_targets(store: &Store, from: &Path) -> Vec<LinkPickerNote> {
    if from.as_os_str().is_empty() {
        return Vec::new();
    }
    store
        .notes
        .values()
        .map(|note| {
            let path = Path::new(&note.path);
            match link_picker_rel(from, path) {
                Some(rel) => {
                    let anchors = note
                        .anchors
                        .iter()
                        .filter(|a| a.heading.is_none())
                        .take(300)
                        .map(anchor_from_index)
                        .collect();
                    LinkPickerNote { name: note.name.clone(), rel, anchors, unavailable: false }
                }
                None => LinkPickerNote { name: note.name.clone(), rel: String::new(), anchors: Vec::new(), unavailable: true },
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn store_repair_options_with_renames(
    store: &Store,
    roots: &[PathBuf],
    excluded: &[String],
    renames: Option<&SessionRenames>,
    note: &Path,
    href: &str,
) -> Option<RepairOptions> {
    marklore_core::backlinks::repair_options_with_renames(
        store.notes.values().map(|n| Path::new(&n.path)),
        roots,
        excluded,
        renames,
        note,
        href,
    )
}

enum DoneKind {
    Full { keep: Vec<String> },
    Diff { removed: Vec<String>, is_full: bool },
}

enum ScanEvent {
    Batch { scan_gen: u64, job_seq: u64, loaded: Vec<Loaded> },
    Done { scan_gen: u64, job_seq: u64, kind: DoneKind, ms: f64 },
}

struct ScanQueue {
    events: VecDeque<ScanEvent>,
    waker: Option<Waker>,
    closed: bool,
}

#[derive(Clone)]
struct ScanSender(Arc<Mutex<ScanQueue>>);

impl ScanSender {
    fn send(&self, ev: ScanEvent) -> bool {
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if q.closed {
            return false;
        }
        q.events.push_back(ev);
        if let Some(w) = q.waker.take() {
            w.wake();
        }
        true
    }
}

struct ScanReceiver(Arc<Mutex<ScanQueue>>);

impl ScanReceiver {
    async fn drain(&self) -> Option<Vec<ScanEvent>> {
        std::future::poll_fn(|cx| {
            let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if !q.events.is_empty() {
                return Poll::Ready(Some(q.events.drain(..).collect()));
            }
            if q.closed {
                return Poll::Ready(None);
            }
            q.waker = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

impl Drop for ScanReceiver {
    fn drop(&mut self) {
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        q.closed = true;
        q.waker = None;
    }
}

fn scan_channel() -> (ScanSender, ScanReceiver) {
    let inner = Arc::new(Mutex::new(ScanQueue {
        events: VecDeque::new(),
        waker: None,
        closed: false,
    }));
    (ScanSender(Arc::clone(&inner)), ScanReceiver(inner))
}

enum ScanJob {
    Full,
    Diff(Option<Vec<PathBuf>>),
}

// ---------------------------------------------------------------------------
// Background Library Index Entity
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryChange {
    Notes(Vec<PathBuf>),
    Folders(Vec<PathBuf>),
    All,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryChanges {
    None,
    Events(u64, Vec<LibraryChange>),
    Full(u64),
}

const MAX_LIB_CHANGES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpsertOutcome {
    Updated,
    Ignored,
    Stale,
}

fn system_time_ms(t: Option<std::time::SystemTime>) -> f64 {
    t.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

struct IndexCore {
    store: Arc<RwLock<Store>>,
    write_seq: u64,
    key_seq: HashMap<String, u64>,
}

impl IndexCore {
    fn new() -> Self {
        Self {
            store: Arc::new(RwLock::new(Store::default())),
            write_seq: 0,
            key_seq: HashMap::new(),
        }
    }

    fn start_job_seq(&self) -> u64 {
        self.write_seq
    }

    fn finish_job(&mut self) {
        self.key_seq.clear();
    }

    fn record_write(&mut self, key: String) {
        self.write_seq = self.write_seq.wrapping_add(1);
        self.key_seq.insert(key, self.write_seq);
    }

    fn is_superseded(&self, key: &str, job_seq: u64) -> bool {
        self.key_seq.get(key).is_some_and(|&seq| seq > job_seq)
    }

    fn upsert_written(
        &mut self,
        roots: &[PathBuf],
        excluded: &[String],
        path: &Path,
        text: &str,
        saved_id: Option<&marklore_core::treeops::FileIdentity>,
    ) -> UpsertOutcome {
        if !is_admitted_note_path(roots, excluded, path) {
            return UpsertOutcome::Ignored;
        }
        let path_str = path.to_string_lossy();
        let key = index_path_key(&path_str);
        if text.len() as u64 > MAX_BYTES {
            let removed = store_write(&self.store).notes.shift_remove(&key).is_some();
            self.record_write(key);
            return if removed { UpsertOutcome::Updated } else { UpsertOutcome::Ignored };
        }
        let (mtime, size) = if let Some(id) = saved_id {
            if marklore_core::treeops::file_identity(path).as_ref() != Some(id) {
                return UpsertOutcome::Stale;
            }
            (system_time_ms(id.modified), id.size)
        } else {
            let expected_size = text.len() as u64;
            let Ok(info) = std::fs::symlink_metadata(path) else {
                return UpsertOutcome::Stale;
            };
            if marklore_core::backlinks::is_reparse_or_symlink(&info)
                || !info.is_file()
                || info.len() != expected_size
            {
                return UpsertOutcome::Stale;
            }
            (system_time_ms(info.modified().ok()), expected_size)
        };
        let mut note = Note::from_disk_text(&path_str, mtime, text.strip_prefix('\u{feff}').unwrap_or(text));
        note.size = size;
        self.record_write(key.clone());
        store_write(&self.store).notes.insert(key, Arc::new(note));
        UpsertOutcome::Updated
    }

    fn apply_full_batch(&mut self, job_seq: u64, loaded: Vec<Loaded>) -> bool {
        let filtered: Vec<Loaded> = loaded
            .into_iter()
            .filter(|l| match l {
                Loaded::Put(key, _) | Loaded::Remove(key) => !self.is_superseded(key, job_seq),
                Loaded::Keep => false,
            })
            .collect();
        if filtered.is_empty() {
            return false;
        }
        store_write(&self.store).apply(filtered);
        true
    }

    fn apply_full_done(&mut self, job_seq: u64, keep: &[String]) {
        let keep_set: HashSet<String> = keep.iter().map(|p| index_path_key(p)).collect();
        let key_seq = &self.key_seq;
        store_write(&self.store)
            .notes
            .retain(|k, _| keep_set.contains(k) || key_seq.get(k).is_some_and(|&s| s > job_seq));
    }

    fn apply_diff_batch(
        &mut self,
        job_seq: u64,
        loaded: Vec<Loaded>,
        diff_notes: &mut Vec<PathBuf>,
        diff_folders: &mut Vec<PathBuf>,
    ) {
        let mut st = store_write(&self.store);
        for l in loaded {
            match l {
                Loaded::Put(key, note) => {
                    if self.is_superseded(&key, job_seq) {
                        continue;
                    }
                    let same_content = st
                        .notes
                        .get(&key)
                        .is_some_and(|old| {
                            old.content_hash == note.content_hash
                                && old.size == note.size
                                && old.path == note.path
                        });
                    if !same_content {
                        if !st.notes.contains_key(&key)
                            && let Some(parent) = Path::new(&note.path).parent()
                        {
                            diff_folders.push(parent.to_path_buf());
                        }
                        diff_notes.push(PathBuf::from(&note.path));
                    }
                    st.notes.insert(key, note);
                }
                Loaded::Remove(key) => {
                    if self.is_superseded(&key, job_seq) {
                        continue;
                    }
                    if let Some(old) = st.notes.shift_remove(&key) {
                        diff_notes.push(PathBuf::from(&old.path));
                        if let Some(parent) = Path::new(&old.path).parent() {
                            diff_folders.push(parent.to_path_buf());
                        }
                    }
                }
                Loaded::Keep => {}
            }
        }
    }

    fn apply_diff_removed(
        &mut self,
        job_seq: u64,
        removed: Vec<String>,
        diff_notes: &mut Vec<PathBuf>,
        diff_folders: &mut Vec<PathBuf>,
    ) {
        if removed.is_empty() {
            return;
        }
        let mut st = store_write(&self.store);
        for key in removed {
            if self.is_superseded(&key, job_seq) {
                continue;
            }
            if let Some(old) = st.notes.shift_remove(&key) {
                diff_notes.push(PathBuf::from(&old.path));
                if let Some(parent) = Path::new(&old.path).parent() {
                    diff_folders.push(parent.to_path_buf());
                }
            }
        }
    }

    #[cfg(test)]
    fn has_indexed_descendant(&self, dir: &Path) -> bool {
        use marklore_core::backlinks::path_key;
        let base = path_key(dir);
        let prefix = if base.ends_with('/') { base } else { format!("{base}/") };
        store_read(&self.store)
            .notes
            .values()
            .any(|n| path_key(Path::new(&n.path)).starts_with(&prefix))
    }

    fn remove_subtree(&mut self, target: &Path) -> Vec<PathBuf> {
        let keys: Vec<(String, PathBuf)> = {
            let st = store_read(&self.store);
            st.notes
                .iter()
                .filter(|(_, note)| is_within(target, Path::new(&note.path)))
                .map(|(k, note)| (k.clone(), PathBuf::from(&note.path)))
                .collect()
        };
        if keys.is_empty() {
            return Vec::new();
        }
        let mut removed = Vec::with_capacity(keys.len());
        {
            let mut st = store_write(&self.store);
            for (key, path) in &keys {
                if st.notes.shift_remove(key).is_some() {
                    removed.push(path.clone());
                }
            }
        }
        for (key, _) in keys {
            self.record_write(key);
        }
        removed
    }
}

fn load_diff_job(
    roots: &[PathBuf],
    excluded: &[String],
    tracked: &HashMap<String, (f64, u64)>,
    diff_job: Option<&[PathBuf]>,
) -> (Vec<Loaded>, Vec<String>) {
    let raw_files = match diff_job {
        None => scan_library_bfs_excluding(roots, excluded, |_| true),
        Some(list) => list
            .iter()
            .filter(|p| is_admitted_note_path(roots, excluded, p) && p.is_file())
            .cloned()
            .collect(),
    };
    let mut keep = HashSet::new();
    let mut files = Vec::new();
    for f in raw_files {
        let s = f.to_string_lossy().into_owned();
        if keep.insert(index_path_key(&s)) {
            files.push(s);
        }
    }
    let force_read = diff_job.is_some();
    let loaded: Vec<Loaded> =
        load_notes(&files, |p| tracked.get(&index_path_key(p)).copied(), force_read, true)
            .into_iter()
            .filter(|l| !matches!(l, Loaded::Keep))
            .collect();
    let removed: Vec<String> = tracked.keys().filter(|k| !keep.contains(*k)).cloned().collect();
    (loaded, removed)
}

pub struct LibraryIndex {
    pub roots: Vec<PathBuf>,
    excluded: Vec<String>,
    core: IndexCore,
    renames: SessionRenames,
    /// Editors resync when it moves (throttled while a full scan runs).
    rev: u64,
    /// Moves with every store change: a link check that read an older store publishes nothing.
    store_rev: u64,
    change_seq: u64,
    changes: VecDeque<(u64, LibraryChange)>,
    indexing: bool,
    scan_gen: u64,
    last_scan_ms: Option<f64>,
    scan_task: Option<Task<()>>,
    /// Disk changes waiting (`disk_changed`) while a scan is running.
    queued: Option<Option<Vec<PathBuf>>>,
}

impl LibraryIndex {
    pub fn new(roots: Vec<PathBuf>, excluded: Vec<String>, cx: &mut Context<Self>) -> Self {
        let mut s = Self {
            roots,
            excluded,
            core: IndexCore::new(),
            renames: SessionRenames::default(),
            rev: 0,
            store_rev: 0,
            change_seq: 0,
            changes: VecDeque::new(),
            indexing: false,
            scan_gen: 0,
            last_scan_ms: None,
            scan_task: None,
            queued: None,
        };
        s.start_scan(cx);
        s
    }

    pub(crate) fn store(&self) -> Arc<RwLock<Store>> {
        Arc::clone(&self.core.store)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn mem_stats(&self) -> marklore_index::store::StoreMemStats {
        store_read(&self.core.store).mem_stats()
    }

    fn push_change(&mut self, change: LibraryChange) {
        self.change_seq = self.change_seq.wrapping_add(1);
        self.changes.push_back((self.change_seq, change));
        while self.changes.len() > MAX_LIB_CHANGES {
            self.changes.pop_front();
        }
    }

    pub fn change_seq(&self) -> u64 {
        self.change_seq
    }

    pub fn changes_since(&self, since: u64) -> LibraryChanges {
        if since == self.change_seq {
            return LibraryChanges::None;
        }
        let Some(&(first_seq, _)) = self.changes.front() else {
            return LibraryChanges::Full(self.change_seq);
        };
        if since < first_seq.saturating_sub(1) || since > self.change_seq {
            return LibraryChanges::Full(self.change_seq);
        }
        let events = self
            .changes
            .iter()
            .filter(|(seq, _)| *seq > since)
            .map(|(_, c)| c.clone())
            .collect();
        LibraryChanges::Events(self.change_seq, events)
    }

    pub fn on_folders_changed(&mut self, folders: Option<Vec<PathBuf>>, cx: &mut Context<Self>) {
        match folders {
            None => self.push_change(LibraryChange::All),
            Some(dirs) if !dirs.is_empty() => self.push_change(LibraryChange::Folders(dirs)),
            Some(_) => return,
        }
        cx.notify();
    }

    pub fn set_roots(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.roots = roots;
        store_write(&self.core.store).notes.retain(|_, note| {
            let p = Path::new(&note.path);
            self.roots.iter().any(|root| is_within(root, p))
        });
        self.advance_rev();
        self.push_change(LibraryChange::All);
        self.start_scan(cx);
        cx.notify();
    }

    pub fn set_excluded(&mut self, excluded: Vec<String>, cx: &mut Context<Self>) {
        if self.excluded == excluded {
            return;
        }
        self.excluded = excluded;
        store_write(&self.core.store)
            .notes
            .retain(|_, note| !marklore_core::excluded::is_excluded_path(&self.excluded, Path::new(&note.path)));
        self.store_rev = self.store_rev.wrapping_add(1);
        self.start_scan(cx);
    }

    pub fn size(&self) -> usize {
        store_read(&self.core.store).notes.len()
    }

    pub fn is_indexing(&self) -> bool {
        self.indexing
    }

    #[cfg(feature = "shot")]
    pub fn is_idle(&self) -> bool {
        !self.indexing && self.scan_task.is_none() && self.queued.is_none()
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub(crate) fn store_rev(&self) -> u64 {
        self.store_rev
    }

    fn advance_rev(&mut self) {
        self.rev = self.rev.wrapping_add(1);
        self.store_rev = self.store_rev.wrapping_add(1);
    }

    #[cfg(feature = "shot")]
    pub fn last_scan_ms(&self) -> u64 {
        self.last_scan_ms.map_or(0, |ms| ms.round() as u64)
    }

    #[cfg(feature = "shot")]
    pub fn last_scan_ms_f64(&self) -> Option<f64> {
        self.last_scan_ms
    }

    pub fn start_scan(&mut self, cx: &mut Context<Self>) {
        self.scan_gen = self.scan_gen.wrapping_add(1);
        self.core.finish_job();
        self.indexing = true;
        self.spawn_scan(ScanJob::Full, cx);
    }

    /// Notes changed on disk, from the window's folder watcher (`watch.rs`):
    /// `Some`: these paths are read again (or dropped when gone); `None`
    /// (folders renamed or moved, changes lost): every note's time and size
    /// is compared with the index, as the 2.5 s poll used to do.
    pub fn disk_changed(&mut self, notes: Option<Vec<PathBuf>>, cx: &mut Context<Self>) {
        self.queued = match (self.queued.take(), notes) {
            (None, n) => Some(n),
            (Some(None), _) | (Some(Some(_)), None) => Some(None),
            (Some(Some(mut a)), Some(b)) => {
                a.extend(b);
                Some(Some(a))
            }
        };
        self.drain_queued(cx);
    }

    fn drain_queued(&mut self, cx: &mut Context<Self>) {
        if self.indexing || self.scan_task.is_some() {
            return;
        }
        let Some(job) = self.queued.take() else { return };
        self.spawn_scan(ScanJob::Diff(job), cx);
    }

    fn spawn_scan(&mut self, job: ScanJob, cx: &mut Context<Self>) {
        let gen_id = self.scan_gen;
        let job_seq = self.core.start_job_seq();
        let roots = self.roots.clone();
        let excluded = self.excluded.clone();
        let tracked: HashMap<String, (f64, u64)> = match &job {
            ScanJob::Full => HashMap::new(),
            ScanJob::Diff(filter) => {
                let wanted: Option<HashSet<String>> = filter
                    .as_ref()
                    .map(|list| list.iter().map(|p| index_path_key(&p.to_string_lossy())).collect());
                store_read(&self.core.store)
                    .notes
                    .iter()
                    .filter(|(k, _)| wanted.as_ref().is_none_or(|w| w.contains(*k)))
                    .map(|(k, n)| (k.clone(), (n.mtime, n.size)))
                    .collect()
            }
        };
        let (tx, rx) = scan_channel();

        cx.background_executor()
            .spawn(async move {
                let _mem = crate::memprof::scope(crate::memprof::TAG_INDEX);
                let t0 = Instant::now();
                match job {
                    ScanJob::Full => {
                        let files = scan_library_bfs_excluding(&roots, &excluded, |batch| {
                            let paths: Vec<String> =
                                batch.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                            let loaded = load_notes(&paths, |_| None, true, true);
                            tx.send(ScanEvent::Batch { scan_gen: gen_id, job_seq, loaded })
                        });
                        let keep: Vec<String> =
                            files.into_iter().map(|p| p.to_string_lossy().into_owned()).collect();
                        let ms = t0.elapsed().as_secs_f64() * 1000.0;
                        let _ = tx.send(ScanEvent::Done {
                            scan_gen: gen_id,
                            job_seq,
                            kind: DoneKind::Full { keep },
                            ms,
                        });
                    }
                    ScanJob::Diff(diff_job) => {
                        let (loaded, removed) =
                            load_diff_job(&roots, &excluded, &tracked, diff_job.as_deref());
                        if !loaded.is_empty()
                            && !tx.send(ScanEvent::Batch { scan_gen: gen_id, job_seq, loaded })
                        {
                            return;
                        }
                        let ms = t0.elapsed().as_secs_f64() * 1000.0;
                        let _ = tx.send(ScanEvent::Done {
                            scan_gen: gen_id,
                            job_seq,
                            kind: DoneKind::Diff { removed, is_full: diff_job.is_none() },
                            ms,
                        });
                    }
                }
            })
            .detach();

        self.scan_task = Some(cx.spawn(async move |this, cx| {
            let mut last_notify = Instant::now();
            let mut diff_notes: Vec<PathBuf> = Vec::new();
            let mut diff_folders: Vec<PathBuf> = Vec::new();
            while let Some(events) = rx.drain().await {
                let cont = this
                    .update(cx, |lib, cx| {
                        lib.apply_scan_events(
                            gen_id,
                            events,
                            &mut diff_notes,
                            &mut diff_folders,
                            &mut last_notify,
                            cx,
                        )
                    })
                    .unwrap_or(false);
                if !cont {
                    break;
                }
            }
        }));
    }

    fn apply_scan_events(
        &mut self,
        gen_id: u64,
        events: Vec<ScanEvent>,
        diff_notes: &mut Vec<PathBuf>,
        diff_folders: &mut Vec<PathBuf>,
        last_notify: &mut Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.scan_gen != gen_id {
            return false;
        }
        let mut full_changed = false;
        let mut diff_changed = false;
        let mut done: Option<(u64, DoneKind, f64)> = None;
        for ev in events {
            if ev_gen(&ev) != gen_id {
                continue;
            }
            match ev {
                ScanEvent::Batch { job_seq, loaded, .. } => {
                    if self.indexing {
                        full_changed |= self.core.apply_full_batch(job_seq, loaded);
                    } else {
                        let before = diff_notes.len();
                        self.core.apply_diff_batch(job_seq, loaded, diff_notes, diff_folders);
                        diff_changed |= diff_notes.len() > before;
                    }
                }
                ScanEvent::Done { job_seq, kind, ms, .. } => {
                    done = Some((job_seq, kind, ms));
                }
            }
        }
        // Checks that read the store before these batches are stale; the next `rev` checks again.
        if full_changed || diff_changed {
            self.store_rev = self.store_rev.wrapping_add(1);
        }
        if let Some((job_seq, kind, ms)) = done {
            match kind {
                DoneKind::Full { keep } => {
                    self.core.apply_full_done(job_seq, &keep);
                    self.core.finish_job();
                    self.indexing = false;
                    self.last_scan_ms = Some(ms);
                    self.advance_rev();
                    self.push_change(LibraryChange::All);
                    self.scan_task = None;
                    cx.notify();
                    self.drain_queued(cx);
                }
                DoneKind::Diff { removed, is_full } => {
                    self.core.apply_diff_removed(job_seq, removed, diff_notes, diff_folders);
                    self.core.finish_job();
                    self.scan_task = None;
                    if !diff_notes.is_empty() || !diff_folders.is_empty() {
                        self.advance_rev();
                        if is_full {
                            self.push_change(LibraryChange::All);
                        } else {
                            if !diff_notes.is_empty() {
                                self.push_change(LibraryChange::Notes(std::mem::take(diff_notes)));
                            }
                            if !diff_folders.is_empty() {
                                self.push_change(LibraryChange::Folders(std::mem::take(diff_folders)));
                            }
                        }
                        cx.notify();
                    }
                    self.drain_queued(cx);
                }
            }
            return false;
        }
        if full_changed && last_notify.elapsed() >= Duration::from_millis(450) {
            *last_notify = Instant::now();
            self.advance_rev();
            cx.notify();
        }
        true
    }

    pub fn on_note_saved(
        &mut self,
        path: &Path,
        text: &str,
        saved_id: Option<&marklore_core::treeops::FileIdentity>,
        cx: &mut Context<Self>,
    ) {
        if crate::diffview::is_diff(path) {
            return;
        }
        match self.core.upsert_written(&self.roots, &self.excluded, path, text, saved_id) {
            UpsertOutcome::Updated => {
                self.advance_rev();
                self.push_change(LibraryChange::Notes(vec![path.to_path_buf()]));
                cx.notify();
            }
            UpsertOutcome::Stale => {
                self.disk_changed(Some(vec![path.to_path_buf()]), cx);
            }
            UpsertOutcome::Ignored => {}
        }
    }

    pub fn on_file_created(&mut self, path: &Path, text: &str, cx: &mut Context<Self>) {
        if crate::diffview::is_diff(path) {
            return;
        }
        match self.core.upsert_written(&self.roots, &self.excluded, path, text, None) {
            UpsertOutcome::Updated => {
                self.advance_rev();
                self.push_change(LibraryChange::Notes(vec![path.to_path_buf()]));
                if let Some(parent) = path.parent() {
                    self.push_change(LibraryChange::Folders(vec![parent.to_path_buf()]));
                }
                cx.notify();
            }
            UpsertOutcome::Stale => {
                if let Some(parent) = path.parent() {
                    self.push_change(LibraryChange::Folders(vec![parent.to_path_buf()]));
                }
                self.disk_changed(Some(vec![path.to_path_buf()]), cx);
                cx.notify();
            }
            UpsertOutcome::Ignored => {}
        }
    }

    pub fn on_entry_removed(&mut self, target: &Path, cx: &mut Context<Self>) {
        let removed = self.core.remove_subtree(target);
        if removed.is_empty() {
            return;
        }
        self.advance_rev();
        self.push_change(LibraryChange::Notes(removed));
        cx.notify();
    }

    pub fn backlinks_for(&self, file: &Path) -> Vec<BacklinkEntry> {
        store_backlinks(&store_read(&self.core.store), file)
    }

    /// UI thread, memory only: reads the index; the returned job probes the disk
    /// and runs on the background executor (`backlinks_status.rs`).
    #[cfg(feature = "shot")]
    pub(crate) fn link_status_job(&self, from: &Path, href: &str) -> impl FnOnce() -> LinkStatus + Send + use<> {
        status::link_status_job(&self.core.store, from, href)
    }

    pub fn link_targets(&self, from: &Path) -> Vec<LinkPickerNote> {
        store_link_targets(&store_read(&self.core.store), from)
    }

    pub fn record_renames(&mut self, moves: &[(PathBuf, PathBuf)], twins: &CaseTwins) {
        self.renames.record(moves, twins);
    }

    pub(crate) fn repair_options_for_dialog(
        &self,
        note: &Path,
        href: &str,
    ) -> (Option<RepairOptions>, Vec<PathBuf>, Vec<String>) {
        let store = store_read(&self.core.store);
        let opts = repair_options_with_renames_opts(
            store.notes.values().map(|n| Path::new(&n.path)),
            &self.roots,
            &self.excluded,
            Some(&self.renames),
            note,
            href,
            false,
        );
        (opts, self.roots.clone(), self.excluded.clone())
    }
}

fn ev_gen(ev: &ScanEvent) -> u64 {
    match ev {
        ScanEvent::Batch { scan_gen, .. } | ScanEvent::Done { scan_gen, .. } => *scan_gen,
    }
}

// ---------------------------------------------------------------------------
// Per-Editor Backlinks & Repair State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BacklinkTarget {
    pub block_ix: usize,
    pub is_title: bool,
    pub has_missing: bool,
    pub count: usize,
    /// Incoming count targeting this specific block (excluding child-anchor rollup on the title).
    pub own_count: usize,
    pub groups: Vec<(String, Vec<BacklinkEntry>)>,
}

pub struct BacklinkCardOpen {
    pub block_ix: usize,
    pub pinned: bool,
    pub anchor_bounds: Bounds<Pixels>,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub scroll: ScrollHandle,
    /// Entries drawn (`SHOW_STEP` at first, more with 「显示更多」).
    pub shown: usize,
    pub focus: FocusHandle,
    pub selected: Option<usize>,
    pub row_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pub row_child_ix: Rc<RefCell<HashMap<usize, usize>>>,
    /// The wait for the preview of an entry.
    pub(crate) peek: ListPeek,
    #[cfg(feature = "shot")]
    pub peek_btn_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
}

/// Entries the backlinks card draws at first, and how many more each
/// 「显示更多」 adds: a note linked from hundreds of places opens its card
/// without laying out every snippet.
pub(crate) const SHOW_STEP: usize = 50;

/// How many of `total` entries to draw after 「显示更多」.
fn show_more(shown: usize, total: usize) -> usize {
    shown.saturating_add(SHOW_STEP).min(total)
}

/// Entries of `total` not drawn yet.
fn hidden_count(shown: usize, total: usize) -> usize {
    total.saturating_sub(shown)
}

/// The first `shown` entries of `groups`, in order, as (group index, label,
/// entries); empty groups and groups with nothing shown are left out.
fn capped_groups<T>(groups: &[(String, Vec<T>)], shown: usize) -> Vec<(usize, &str, &[T])> {
    let mut left = shown;
    let mut out = Vec::new();
    for (g_ix, (label, entries)) in groups.iter().enumerate() {
        if left == 0 {
            break;
        }
        if entries.is_empty() {
            continue;
        }
        let take = entries.len().min(left);
        left -= take;
        out.push((g_ix, label.as_str(), &entries[..take]));
    }
    out
}

/// Extracts the highlighted citing link text from a backlink snippet.
pub(crate) fn extract_citing_link_text(raw_snippet: &str) -> Option<String> {
    let (flat, range) = snippet_parts(raw_snippet);
    let r = range?;
    let trimmed = flat.text.get(r)?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(crate) fn flat_backlink_entry(target: &BacklinkTarget, ix: usize) -> Option<&BacklinkEntry> {
    target.groups.iter().flat_map(|(_, entries)| entries.iter()).nth(ix)
}

pub(crate) fn next_backlink_selection(current: Option<usize>, down: bool, total: usize) -> Option<usize> {
    step_list_cursor(current, ListStep::By(if down { 1 } else { -1 }), total, |_| true, ListEdge::Clamp)
}

pub(crate) fn place_backlinks_card(anchor: Bounds<Pixels>, count: usize, vp: Size<Pixels>) -> (Point<Pixels>, f32, f32) {
    let card_w = (f32::from(vp.width) - space::S6).clamp(240.0, 420.0);
    let max_h = (f32::from(vp.height) * 0.6).min(520.0).max(160.0);
    let est_h = (crate::shell_style::ui_scale().card_header_h + count as f32 * 60.0).min(max_h);
    let placed = place_floating(FloatSpec {
        gap: space::S1,
        align: Align::End,
        inside: false,
        flip_on_overflow: true,
        ..FloatSpec::in_window(anchor, size(px(card_w), px(est_h)), vp, Side::Below)
    });
    let y = if placed.side == Side::Above { placed.origin.y.max(px(layout::POPUP_CLAMP_MARGIN)) } else { placed.origin.y };
    (point(placed.origin.x, y), card_w, max_h)
}

pub(crate) fn ensure_backlink_shown(shown: usize, ix: usize, total: usize) -> usize {
    let mut s = shown.min(total);
    while s <= ix && s < total {
        s = show_more(s, total);
    }
    s
}

/// Where a block's backlink badge sits without ever changing layout when badges arrive.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BadgeSlot {
    /// Hang outside the text column in the right margin (`gap` past `col_right`).
    RightMargin { gap: f32 },
    /// Narrow viewport: reserve `width` px on the right of badgeable blocks from
    /// frame 0 and pin the badge flush-right inside that reserved slot.
    ReservedRight { width: f32 },
    /// Narrow viewport on a block that cannot carry a badge: full column width.
    None,
}

/// Whether `block_ix` can ever receive a backlink badge (`resolve_backlink_targets`),
/// known synchronously from `doc` alone before any library scan completes.
pub(crate) fn block_can_have_backlink_badge(doc: &Document, block_ix: usize) -> bool {
    let Some(entry) = doc.blocks.get(block_ix) else {
        return false;
    };
    if matches!(entry.block, Block::Heading { .. }) {
        return true;
    }
    if first_text_block(doc) == Some(block_ix) && title_block_of(doc) == Some(block_ix) {
        return true;
    }
    if block_has_target(&entry.block) {
        return true;
    }
    let mut prev = block_ix;
    while prev > 0 {
        prev -= 1;
        if !crate::sections::is_anchor(&doc.blocks[prev].block) {
            break;
        }
        if block_has_target(&doc.blocks[prev].block) {
            return true;
        }
    }
    false
}

pub(crate) fn badge_slot(list_w: f32, eff_col_w: f32, doc: &Document, block_ix: usize) -> BadgeSlot {
    let right_gutter = ((list_w - eff_col_w) * 0.5).max(0.0);
    if right_gutter >= crate::shell_style::layout::BACKLINK_BADGE_MARGIN_MIN {
        BadgeSlot::RightMargin { gap: crate::shell_style::space::S2 }
    } else if block_can_have_backlink_badge(doc, block_ix) {
        BadgeSlot::ReservedRight { width: crate::shell_style::layout::BACKLINK_BADGE_SLOT_W }
    } else {
        BadgeSlot::None
    }
}

/// Top offset inside a block's body wrapper that vertically centres the badge
/// on the block's first line.
pub(crate) fn badge_first_line_top(block: &Block, style: &TextStyle) -> f32 {
    let first_line_h = match block {
        Block::Heading { level, .. } => {
            let hs = style.heading(*level);
            f32::from(hs.size) * hs.line_height
        }
        _ => f32::from(style.size) * style.line_height,
    };
    ((first_line_h - crate::shell_style::ui_scale().badge_h) * 0.5).max(0.0)
}

/// Whether leaving the backlinks badge/list/preview should arm `CARD_CLOSE_GRACE`.
/// An explicitly pinned backlinks card or one with an explicit preview stays open
/// until the user closes it.
pub(crate) fn should_arm_backlinks_close_timer(
    card_pinned: bool,
    explicit_peek: bool,
    has_close_timer: bool,
) -> bool {
    !card_pinned && !explicit_peek && !has_close_timer
}

/// The quiet 「显示更多（还有 N 处）」 under a capped list.
fn show_more_button(
    id: &'static str,
    hidden: usize,
    p: &'static crate::theme::Palette,
) -> gpui::Stateful<gpui::Div> {
    let sm = crate::shell_style::ui_scale().sm;
    div()
        .id(id)
        .flex_none()
        .self_start()
        .px(px(crate::shell_style::space::S2))
        .py(px(crate::shell_style::space::S1))
        .rounded(px(crate::shell_style::radius::SM))
        .text_size(px(sm.size))
        .line_height(px(sm.line_height))
        .text_color(p.muted)
        .cursor_pointer()
        .hover(move |s| s.bg(p.hover).text_color(p.ink))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(marklore_core::i18n::tf!("显示更多（还有 {hidden} 处）", hidden => hidden))
}

pub struct BacklinksState {
    pub targets: Vec<BacklinkTarget>,
    pub badge_hits: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pub card: Option<BacklinkCardOpen>,
    pub hovered_badge: Option<usize>,
    open_timer: Option<Task<()>>,
    close_timer: Option<Task<()>>,
    pub broken_links: HashMap<String, LinkStatus>,
    pub broken_dests: Rc<HashSet<String>>,
    /// Hash of `broken_dests` (sorted): what text layouts are keyed by.
    broken_key: u64,
    pub broken_rev: u64,
    last_doc_rev: u64,
    last_index_rev: u64,
    last_block_count: usize,
    sync_task: Option<Task<()>>,
    /// The off-thread check of links that leave the note; replacing or dropping it stops it.
    status_task: Option<status::CheckHandle>,
    /// The note path and library the marks were last computed for (a move or library switch resyncs).
    last_source: (PathBuf, Option<gpui::EntityId>),
    pub repair_dialog: Option<RepairDialogState>,
    pub repair_focus: DialogFocus,
    repair_task: Option<Task<()>>,
    repair_gen: u64,
    pub(crate) snippet_formulas: Formulas,
}

impl BacklinksState {
    pub fn new(cx: &mut App) -> Self {
        Self {
            targets: Vec::new(),
            badge_hits: Rc::new(RefCell::new(HashMap::new())),
            card: None,
            hovered_badge: None,
            open_timer: None,
            close_timer: None,
            broken_links: HashMap::new(),
            broken_dests: Rc::new(HashSet::new()),
            broken_key: 0,
            broken_rev: 0,
            last_doc_rev: 0,
            last_index_rev: u64::MAX,
            last_block_count: 0,
            sync_task: None,
            status_task: None,
            last_source: (PathBuf::new(), None),
            repair_dialog: None,
            repair_focus: DialogFocus::new(cx),
            repair_task: None,
            repair_gen: 0,
            snippet_formulas: Formulas::default(),
        }
    }

    pub(crate) fn is_pointer_active(&self) -> bool {
        self.card.is_some() || self.hovered_badge.is_some() || self.open_timer.is_some()
    }

    pub(crate) fn has_close_timer(&self) -> bool {
        self.close_timer.is_some()
    }

    pub fn target_for_block(&self, block_ix: usize) -> Option<&BacklinkTarget> {
        self.targets.iter().find(|t| t.block_ix == block_ix)
    }

    /// The note's links that are not `Ok`; true when that changed (a repaint is due).
    fn set_broken_links(&mut self, next: HashMap<String, LinkStatus>) -> bool {
        if next == self.broken_links {
            return false;
        }
        self.broken_dests = Rc::new(next.keys().cloned().collect());
        self.broken_key = BrokenMarks::key_of(&self.broken_dests);
        self.broken_links = next;
        self.broken_rev = self.broken_rev.wrapping_add(1);
        true
    }

    pub fn card_bounds(&self) -> Option<Bounds<Pixels>> {
        self.card.as_ref().and_then(|c| c.bounds.get())
    }
}

/// The first block that shows text; properties, rules and lone anchors show none.
fn first_text_block(doc: &Document) -> Option<usize> {
    doc.blocks.iter().position(|e| match &e.block {
        // Asked for each block drawn: a long table or listing is not read for it.
        Block::Raw { kind: RawKind::Code | RawKind::Table, .. } => true,
        block => !marklore_core::ctxanchor::block_display_label(block).is_empty(),
    })
}

/// Where the links to the whole note are counted: its first `#` heading, else its first
/// heading, else its first text.
fn title_block_of(doc: &Document) -> Option<usize> {
    let mut first_heading = None;
    for (ix, entry) in doc.blocks.iter().enumerate() {
        if let Block::Heading { level, .. } = entry.block {
            if level == 1 {
                return Some(ix);
            }
            if first_heading.is_none() {
                first_heading = Some(ix);
            }
        }
    }
    first_heading.or_else(|| first_text_block(doc))
}

/// Electron's `blockLabel` (`ctxanchor::block_display_label`), resolving
/// standalone display math to rendered text, else the fragment.
fn block_label_of(block: &Block, fallback_name: &str) -> String {
    if let Some(tex) = marklore_core::ctxanchor::block_display_math(block) {
        return crate::outline::math_block_display_label(tex, fallback_name);
    }
    let lbl = marklore_core::ctxanchor::block_display_label(block);
    if lbl.is_empty() {
        fallback_name.to_string()
    } else {
        lbl
    }
}

fn block_display_label(doc: &Document, block_ix: usize, fallback_name: &str) -> String {
    let Some(block) = doc.blocks.get(block_ix).map(|e| &e.block) else {
        return fallback_name.to_string();
    };
    block_label_of(block, fallback_name)
}

pub(crate) fn resolve_backlink_targets(anchors: &AnchorLookup, incoming: &[BacklinkEntry]) -> Vec<BacklinkTarget> {
    if incoming.is_empty() {
        return Vec::new();
    }
    let doc = anchors.doc();
    let title_ix = title_block_of(doc);

    // An anchor on a line of its own marks the block after it (Electron's
    // `markedBlock`): its count and label go there.
    let marked = |bix: usize| anchors.marked_block(bix);
    let footnote_label = |place: &marklore_core::htmltarget::HtmlPlace, frag: &str| {
        place.footnote.as_ref()?;
        place
            .block(doc, anchors.footnotes())
            .map(|b| block_label_of(b, frag))
    };
    // The block a fragment names, with a text for it when the block's own
    // label does not say what was named.
    let resolve = |frag: &str| match anchors.spot(frag) {
        Some(Spot::Element(place)) => Some((marked(place.path.block), footnote_label(place, frag))),
        Some(Spot::Heading(h)) if h.path.steps.is_empty() => Some((h.path.block, None)),
        _ => anchors.resolve(frag).map(|hit| {
            let label = hit
                .place
                .and_then(|p| footnote_label(p, frag))
                .unwrap_or(hit.label);
            (marked(hit.path.block), Some(label))
        }),
    };

    let mut groups: HashMap<usize, Vec<BacklinkEntry>> = HashMap::new();
    let mut has_missing = false;

    for entry in incoming {
        if entry.fragment.is_empty() {
            if let Some(tix) = title_ix {
                groups.entry(tix).or_default().push(entry.clone());
            }
            continue;
        }
        match resolve(&entry.fragment) {
            Some((bix, _)) => groups.entry(bix).or_default().push(entry.clone()),
            None => has_missing = true,
        }
    }

    let mut targets: Vec<BacklinkTarget> = Vec::new();
    let mut seen_blocks: Vec<usize> = groups.keys().copied().collect();
    if let Some(tix) = title_ix {
        if !seen_blocks.contains(&tix) {
            seen_blocks.push(tix);
        }
    }
    seen_blocks.sort_unstable();

    for bix in seen_blocks {
        let is_title = title_ix == Some(bix);
        if is_title {
            let own_count = groups.get(&bix).map_or(0, Vec::len);
            // Group all incoming links by their fragment for the title card
            let mut by_frag: Vec<(String, Vec<BacklinkEntry>)> = Vec::new();
            let mut frag_pos: HashMap<String, usize> = HashMap::new();
            for entry in incoming {
                let key = entry.fragment.clone();
                if let Some(&pos) = frag_pos.get(&key) {
                    by_frag[pos].1.push(entry.clone());
                } else {
                    frag_pos.insert(key.clone(), by_frag.len());
                    by_frag.push((key, vec![entry.clone()]));
                }
            }
            let labeled_groups: Vec<(String, Vec<BacklinkEntry>)> = by_frag
                .into_iter()
                .map(|(frag, list)| {
                    let lbl = if frag.is_empty() {
                        marklore_core::i18n::t("整篇笔记").to_string()
                    } else {
                        match resolve(&frag) {
                            Some((fbix, None)) => block_display_label(doc, fbix, &frag),
                            Some((_, Some(h))) => h,
                            None => marklore_core::i18n::tf!("不存在的位置 #{frag}", frag => frag),
                        }
                    };
                    (lbl, list)
                })
                .collect();
            targets.push(BacklinkTarget {
                block_ix: bix,
                is_title: true,
                has_missing,
                count: incoming.len(),
                own_count,
                groups: labeled_groups,
            });
        } else if let Some(entries) = groups.remove(&bix) {
            let count = entries.len();
            targets.push(BacklinkTarget {
                block_ix: bix,
                is_title: false,
                has_missing: false,
                count,
                own_count: count,
                groups: vec![(String::new(), entries)],
            });
        }
    }
    targets
}

impl Editor {
    /// Called from render: compares revisions and reads the index in memory; link checks that
    /// need the disk go to the background executor (`backlinks_status.rs`).
    pub(crate) fn sync_backlinks_if_needed(&mut self, cx: &mut Context<Self>) {
        let lib_rev = self.library_index.as_ref().map(|l| l.read(cx).rev()).unwrap_or(0);
        let doc_changed = self.backlinks.last_doc_rev != self.doc_rev();
        let source = (self.file.clone(), self.library_index.as_ref().map(|l| l.entity_id()));
        let lib_changed = self.backlinks.last_index_rev != lib_rev || self.backlinks.last_source != source;
        if doc_changed {
            self.backlinks.last_doc_rev = self.doc_rev();
            // Typing inside blocks: the note's links and anchors are looked at
            // again after a pause, not on every key (Electron refreshes only
            // when an edit changed an anchor or a link). Blocks added or
            // removed move the counts at once.
            if !lib_changed
                && (self.doc.blocks.len() == self.backlinks.last_block_count
                    || self.backlinks.targets.is_empty())
            {
                self.backlinks.last_block_count = self.doc.blocks.len();
                self.backlinks.status_task = None;
                self.backlinks.sync_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SYNC_PAUSE).await;
                    let _ = this.update(cx, |e, cx| {
                        e.backlinks.last_index_rev = u64::MAX;
                        cx.notify();
                    });
                }));
                return;
            }
        } else if !lib_changed {
            return;
        }
        let t_sync = crate::trace::begin();
        self.backlinks.sync_task = None;
        self.backlinks.last_index_rev = lib_rev;
        self.backlinks.last_source = source;
        self.backlinks.last_block_count = self.doc.blocks.len();

        // 1. Incoming backlinks
        let incoming = if let Some(lib) = &self.library_index {
            if !self.file.as_os_str().is_empty() {
                lib.read(cx).backlinks_for(&self.file)
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let prev_counts: Vec<(usize, usize)> = self
            .backlinks
            .targets
            .iter()
            .map(|t| (t.block_ix, t.own_count))
            .collect();
        // An entry can change even when the badge counts stay the same.
        self.stop_backlinks_wait();
        self.sync_footnotes();
        let anchors = AnchorLookup::from_cached(&self.doc, self.anchor_table());
        self.backlinks.targets = resolve_backlink_targets(&anchors, &incoming);
        let next_counts: Vec<(usize, usize)> = self
            .backlinks
            .targets
            .iter()
            .map(|t| (t.block_ix, t.own_count))
            .collect();
        if prev_counts != next_counts {
            self.outline_dirty = true;
        }
        let close_card = self
            .backlinks
            .card
            .as_ref()
            .is_some_and(|open| self.backlinks.target_for_block(open.block_ix).is_none());
        if close_card {
            self.backlinks.card = None;
            if let Some(pk) = self.note_peek().cloned() {
                // Later: this runs while the window is drawn.
                cx.defer(move |cx| {
                    pk.update(cx, |p, cx| p.is_backlink_active() && p.dismiss(false, None, cx));
                });
            }
        }

        // 2. Outgoing broken links: anchors in the note here, the rest (index and disk) off the UI thread.
        let mut broken: HashMap<String, LinkStatus> = HashMap::new();
        let mut leaving = Vec::new();
        for href in status::collect_note_hrefs(&self.doc) {
            match status::anchor_status(&anchors, Some(&*self.footnotes), &href) {
                Some(LinkStatus::Ok) => {}
                Some(st) => {
                    broken.insert(href, st);
                }
                None => leaving.push(href),
            }
        }
        let store = self.library_index.as_ref().map(|l| l.read(cx).core.store.clone());
        if leaving.is_empty() || (store.is_none() && self.file.as_os_str().is_empty()) {
            self.backlinks.status_task = None;
            self.backlinks.set_broken_links(broken);
        } else {
            // In-note anchors at once; file links keep their last marks until the check lands.
            let mut now = broken.clone();
            now.extend(leaving.iter().filter_map(|h| self.backlinks.broken_links.get_key_value(h)).map(|(h, s)| (h.clone(), *s)));
            self.backlinks.set_broken_links(now);
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let check = status::FileLinkCheck { from: self.file.clone(), store, hrefs: leaving, cancel: cancel.clone() };
            let stamp = self.link_check_stamp(cx);
            let found = cx.background_executor().spawn(async move { check.run() });
            let task = cx.spawn(async move |this, cx| {
                let found = found.await;
                let _ = this.update(cx, |e, cx| {
                    // An edit, a move or another library since the check began: a newer sync decides.
                    if e.link_check_stamp(cx) != stamp {
                        return;
                    }
                    broken.extend(found);
                    if e.backlinks.set_broken_links(broken) {
                        cx.notify();
                    }
                });
            });
            self.backlinks.status_task = Some(status::CheckHandle::new(cancel, task));
        }
        crate::trace::end(t_sync, "backlinks_sync", &format!("{} incoming", incoming.len()));
    }

    /// What a link check's result depends on: document revision, note path, library and the
    /// store's revision (every store change, scan batches included).
    fn link_check_stamp(&self, cx: &App) -> (u64, PathBuf, Option<(gpui::EntityId, u64)>) {
        let lib = self.library_index.as_ref().map(|l| (l.entity_id(), l.read(cx).store_rev()));
        (self.doc_rev(), self.file.clone(), lib)
    }

    /// The destinations marked broken, for text layout: the marks are keyed by the
    /// destinations themselves, as two tabs can show the same paragraph with different marks.
    pub(crate) fn broken_link_dests(&self) -> BrokenMarks {
        BrokenMarks::new(&self.backlinks.broken_dests, self.backlinks.broken_key)
    }

    pub(crate) fn invalidate_backlinks(&mut self) {
        self.backlinks.last_index_rev = u64::MAX;
    }

    pub(crate) fn is_broken_missing_file(&self, href: &str) -> bool {
        !self.file.as_os_str().is_empty()
            && self.backlinks.broken_links.get(href) == Some(&LinkStatus::MissingFile)
    }

    pub(crate) fn notify_index_saved(&self, text: &str, cx: &mut Context<Self>) {
        if let Some(lib) = &self.library_index {
            let path = self.file.clone();
            let text = text.to_string();
            let saved_id = self.last_saved_id().cloned();
            lib.update(cx, |l, cx| l.on_note_saved(&path, &text, saved_id.as_ref(), cx));
        }
    }

    pub(crate) fn render_backlink_badge(
        &self,
        block_ix: usize,
        this: &Entity<Editor>,
    ) -> Option<AnyElement> {
        let target = self.backlinks.target_for_block(block_ix)?;
        let p = crate::theme::palette();
        let hits = self.backlinks.badge_hits.clone();
        let ed = this.clone();
        let paint_rev = self.doc_rev();
        let badge_bounds = Rc::new(Cell::new(None));
        let bb = badge_bounds.clone();

        let xs = crate::shell_style::ui_scale().xs;
        let mut pill = div()
            .id(("backlink-badge", block_ix))
            .flex_none()
            .h(px(crate::shell_style::ui_scale().badge_h))
            .px(px(crate::shell_style::space::S2))
            .rounded(px(crate::shell_style::radius::PILL))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(crate::shell_style::space::S1))
            .bg(p.backlink_badge_bg)
            .text_color(p.backlink_badge_fg)
            .text_size(px(xs.size))
            .line_height(px(xs.line_height))
            .font_weight(xs.weight)
            .font_features(crate::shell_style::tabular_nums())
            .cursor_pointer()
            .hover(move |s| s.bg(p.backlink_badge_hover_bg).text_color(p.accent));

        if target.has_missing {
            pill = pill.border_1().border_color(p.backlink_badge_missing_border);
        } else {
            pill = pill.border_1().border_color(p.backlink_badge_bg.opacity(0.0));
        }

        pill = pill
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                let b = bb.get().unwrap_or_default();
                let focus_to = ed.update(cx, |e, cx| {
                    if e.preview_hit_is_stale(paint_rev) {
                        return None;
                    }
                    if e.backlinks.card.as_ref().is_some_and(|c| c.block_ix == block_ix && c.pinned) {
                        e.close_backlinks_card(cx);
                        None
                    } else {
                        e.open_backlinks_card(block_ix, true, b, cx)
                    }
                });
                if let Some(fh) = focus_to {
                    window.focus(&fh, cx);
                }
            })
            .child(icons::icon(Icon::Backlink, crate::icons::COMPACT_GLYPH, p.backlink_badge_fg))
            .child(target.count.to_string())
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        badge_bounds.set(Some(bounds));
                        hits.borrow_mut().insert(block_ix, bounds);
                        #[cfg(feature = "shot")]
                        crate::chromefont::record(
                            "backlink-badge",
                            window.text_style().font_family.as_ref(),
                            false,
                        );
                        #[cfg(not(feature = "shot"))]
                        let _ = window;
                    },
                )
                .absolute()
                .inset_0(),
            );

        Some(pill.into_any_element())
    }

    pub(crate) fn open_backlinks_card(
        &mut self,
        block_ix: usize,
        pinned: bool,
        anchor_bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<FocusHandle> {
        self.watch_peek(cx);
        self.backlinks.open_timer = None;
        self.backlinks.close_timer = None;
        if self.backlinks.target_for_block(block_ix).is_none() {
            return None;
        }
        // Pinning the card a hover opened keeps what was revealed; another
        // target starts again from the first entries.
        let shown = self
            .backlinks
            .card
            .as_ref()
            .filter(|c| c.block_ix == block_ix)
            .map_or(SHOW_STEP, |c| c.shown);
        let focus = self
            .backlinks
            .card
            .as_ref()
            .filter(|c| c.block_ix == block_ix)
            .map_or_else(|| cx.focus_handle(), |c| c.focus.clone());
        let selected = self
            .backlinks
            .card
            .as_ref()
            .filter(|c| c.block_ix == block_ix)
            .and_then(|c| c.selected);
        self.backlinks.card = Some(BacklinkCardOpen {
            block_ix,
            pinned,
            anchor_bounds,
            bounds: Rc::new(Cell::new(None)),
            scroll: ScrollHandle::new(),
            shown,
            focus: focus.clone(),
            selected,
            row_bounds: Rc::new(RefCell::new(HashMap::new())),
            row_child_ix: Rc::new(RefCell::new(HashMap::new())),
            peek: ListPeek::default(),
            #[cfg(feature = "shot")]
            peek_btn_bounds: Rc::new(RefCell::new(HashMap::new())),
        });
        cx.notify();
        pinned.then_some(focus)
    }

    /// 「显示更多」 in the card: the next `SHOW_STEP` entries.
    pub(crate) fn show_more_backlinks(&mut self, cx: &mut Context<Self>) {
        let bl = &mut self.backlinks;
        let Some(open) = bl.card.as_mut() else { return };
        let Some(target) = bl.targets.iter().find(|t| t.block_ix == open.block_ix) else { return };
        // A target's count is the number of its entries, over all groups.
        open.shown = show_more(open.shown, target.count);
        cx.notify();
    }

    pub(crate) fn close_backlinks_card(&mut self, cx: &mut Context<Self>) {
        self.backlinks.open_timer = None;
        self.backlinks.close_timer = None;
        if self.backlinks.card.take().is_some() {
            if let Some(pk) = self.note_peek().cloned() {
                pk.update(cx, |p, cx| {
                    if p.is_backlink_active() {
                        p.dismiss(false, None, cx);
                    }
                });
            }
            cx.notify();
        }
    }

    fn build_backlink_peek_request(
        &self,
        block_ix: usize,
        entry_ix: usize,
        trigger: PeekTrigger,
        return_focus: Option<FocusHandle>,
        cx: &mut Context<Self>,
    ) -> Option<PeekRequest> {
        let open = self.backlinks.card.as_ref().filter(|c| c.block_ix == block_ix)?;
        let target = self.backlinks.target_for_block(block_ix)?;
        let entry = flat_backlink_entry(target, entry_ix)?.clone();
        let row_bounds = open
            .row_bounds
            .borrow()
            .get(&entry_ix)
            .copied()
            .or_else(|| open.bounds.get())
            .unwrap_or(open.anchor_bounds);
        let pane_bounds = open.bounds.get().unwrap_or(open.anchor_bounds);
        let location = PeekLocation::LineCol {
            line: entry.line,
            col: entry.column,
            terms: Vec::new(),
            link_text: extract_citing_link_text(&entry.snippet),
            fallback_heading: (!entry.section.is_empty()).then(|| entry.section.clone()),
        };
        let weak_step = cx.weak_entity();
        let step = (target.count > 0).then(|| PeekStepControl {
            index: entry_ix,
            total: target.count,
            on_step: Rc::new(move |delta, _, cx| {
                let next_req = weak_step
                    .update(cx, |ed, cx| {
                        let (next_ix, focus) = {
                            let total = ed.backlinks.target_for_block(block_ix)?.count;
                            let next = step_list_cursor(Some(entry_ix), ListStep::By(delta), total, |_| true, ListEdge::Clamp)?;
                            let open = ed.backlinks.card.as_mut()?;
                            if open.block_ix != block_ix {
                                return None;
                            }
                            open.shown = ensure_backlink_shown(open.shown, next, total);
                            open.selected = Some(next);
                            let cix = open.row_child_ix.borrow().get(&next).copied().unwrap_or(next);
                            open.scroll.scroll_to_item(cix);
                            (next, open.focus.clone())
                        };
                        cx.notify();
                        let req = ed.build_backlink_peek_request(
                            block_ix,
                            next_ix,
                            PeekTrigger::Explicit,
                            Some(focus),
                            cx,
                        )?;
                        let pk = ed.note_peek()?.clone();
                        Some((pk, req))
                    })
                    .ok()
                    .flatten();
                if let Some((pk, req)) = next_req {
                    pk.update(cx, |p, cx| p.request(req, cx));
                }
            }),
        });
        let weak_open = cx.weak_entity();
        let shell = self.ai_marks.shell.clone();
        let (line, column, name) = (entry.line, entry.column, entry.name.clone());
        // A pinned preview outlives the note it was shown for.
        let on_open: Rc<dyn Fn(PathBuf, OpenDisposition, &mut Window, &mut App)> = Rc::new(move |path, disposition, window, cx| {
            let _ = weak_open.update(cx, |ed, cx| ed.close_backlinks_card(cx));
            if let Some(shell) = shell.as_ref().and_then(|shell| shell.upgrade()) {
                shell.update(cx, |s, cx| s.follow_link(link_place(path, line, column, &name), disposition, s.front_opener(), window, cx));
            }
        });
        // An explicit preview can run inside this editor's update. Supply
        // the live source for line and column lookup without reading it again.
        let live_doc = marklore_core::backlinks::same_path(&entry.source, &self.file)
            .then(|| Some(crate::linkpreview::LivePreviewDoc::of(self, true)));
        Some(PeekRequest {
            path: entry.source,
            library_root: self.library_root.clone(),
            location,
            placement: PeekPlacement::BesidePane {
                row_bounds,
                pane_bounds,
                prefer_right: true,
            },
            trigger,
            source: PeekSourceKind::BacklinkEntry { block_ix, entry_ix },
            return_focus,
            step,
            on_open: Some(on_open),
            above_modal: false,
            live_doc,
        })
    }

    pub(crate) fn step_backlink_selection(
        &mut self,
        down: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (block_ix, next_ix, focus) = {
            let Some(open) = self.backlinks.card.as_mut() else { return };
            let Some(target) = self.backlinks.targets.iter().find(|t| t.block_ix == open.block_ix) else {
                return;
            };
            let Some(next) = next_backlink_selection(open.selected, down, target.count) else {
                return;
            };
            open.shown = ensure_backlink_shown(open.shown, next, target.count);
            open.selected = Some(next);
            let cix = open.row_child_ix.borrow().get(&next).copied().unwrap_or(next);
            open.scroll.scroll_to_item(cix);
            (open.block_ix, next, open.focus.clone())
        };
        window.focus(&focus, cx);
        if self.note_peek().is_some_and(|pk| pk.read(cx).is_backlink_active())
            && let Some(req) = self.build_backlink_peek_request(
                block_ix,
                next_ix,
                PeekTrigger::Explicit,
                Some(focus),
                cx,
            )
            && let Some(pk) = self.note_peek().cloned()
        {
            pk.update(cx, |p, cx| p.retarget_if_open(req, motion::PEEK_RETARGET_KEY, cx));
        }
        cx.notify();
    }

    pub(crate) fn peek_backlink_entry(
        &mut self,
        ix: usize,
        select_row: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.backlinks.close_timer = None;
        let (block_ix, focus) = {
            let Some(open) = self.backlinks.card.as_mut() else { return };
            let Some(target) = self.backlinks.targets.iter().find(|t| t.block_ix == open.block_ix) else {
                return;
            };
            if ix >= target.count {
                return;
            }
            // Opening a preview from the backlinks list (eye / Space) pins the
            // list so moving across empty space to the card and back never closes either.
            open.pinned = true;
            if select_row {
                open.shown = ensure_backlink_shown(open.shown, ix, target.count);
                open.selected = Some(ix);
                let cix = open.row_child_ix.borrow().get(&ix).copied().unwrap_or(ix);
                open.scroll.scroll_to_item(cix);
                window.focus(&open.focus, cx);
            }
            (open.block_ix, open.focus.clone())
        };
        let Some(req) =
            self.build_backlink_peek_request(block_ix, ix, PeekTrigger::Explicit, Some(focus), cx)
        else {
            return;
        };
        if let Some(pk) = self.note_peek().cloned() {
            pk.update(cx, |p, cx| p.toggle(req, window, cx));
        }
        cx.notify();
    }

    /// Follows the pointer over the backlinks card as the sidebar does over
    /// its rows: with Ctrl held, the entry it rests on opens in a preview.
    /// Whether `pos` is on the backlinks card or on the preview.
    fn hover_backlink_row(
        &mut self,
        pos: Point<Pixels>,
        ctrl: bool,
        pressed: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let over_preview = self.preview_bounds(cx).is_some_and(|b| b.contains(&pos));
        let over_card = self.backlinks.card_bounds().is_some_and(|b| b.contains(&pos));
        let inside = over_card || over_preview;
        if inside {
            self.backlinks.close_timer = None;
        }
        let Some(pk) = self.note_peek().cloned() else { return inside };
        if pk.read(cx).is_backlink_active() {
            pk.update(cx, |p, cx| if inside { p.cancel_leave() } else { p.schedule_leave(cx) });
        }
        let shown = pk.read(cx).source().cloned();
        let Some(open) = self.backlinks.card.as_mut() else { return inside };
        let block_ix = open.block_ix;
        let entry = (over_card && !over_preview && !pressed)
            .then(|| open.row_bounds.borrow().iter().find_map(|(&ix, b)| b.contains(&pos).then_some(ix)))
            .flatten();
        let row = entry.map(|entry_ix| PeekSourceKind::BacklinkEntry { block_ix, entry_ix });
        let Some(row) = open.peek.hover(row, ctrl, shown.as_ref()) else { return inside };
        let return_focus = open.focus.is_focused(window).then(|| open.focus.clone());
        let rested = row.clone();
        let task = wait_to_peek(&pk, &row, window, cx, move |ed: &mut Self, pointer, cx| {
            let covered = ed.blocks_hover_peek();
            let open = ed.backlinks.card.as_mut()?;
            if !open.peek.finish_wait(&rested) || covered {
                return None;
            }
            let PeekSourceKind::BacklinkEntry { block_ix, entry_ix } = rested else { return None };
            let pos = pointer?;
            let on_entry = open.bounds.get().is_some_and(|b| b.contains(&pos))
                && open.row_bounds.borrow().get(&entry_ix).is_some_and(|b| b.contains(&pos));
            if !on_entry || ed.preview_contains(pos, cx) {
                return None;
            }
            ed.build_backlink_peek_request(block_ix, entry_ix, PeekTrigger::ListCtrlHover, return_focus, cx)
        });
        if let Some(open) = self.backlinks.card.as_mut() {
            open.peek.wait(row, task);
        }
        inside
    }

    /// Ctrl went down or up with the pointer resting at `pointer`.
    pub(crate) fn on_backlinks_ctrl_changed(
        &mut self,
        ctrl: bool,
        pointer: Option<Point<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !ctrl {
            self.stop_backlinks_wait();
        } else if let Some(pos) = pointer
            && self.backlinks.card.is_some()
            && !self.blocks_hover_peek()
        {
            self.hover_backlink_row(pos, ctrl, false, window, cx);
        }
    }

    pub(crate) fn stop_backlinks_wait(&mut self) {
        if let Some(open) = self.backlinks.card.as_mut() {
            open.peek.stop_waiting();
        }
    }

    /// The list really moved: the card of the row that was under the pointer
    /// goes, unless it is pinned.
    fn on_backlinks_scrolled(&mut self, cx: &mut Context<Self>) {
        self.stop_backlinks_wait();
        if let Some(pk) = self.note_peek().cloned() {
            pk.update(cx, |p, cx| p.is_backlink_active() && p.dismiss(false, None, cx));
        }
    }

    pub(crate) fn on_backlinks_pointer_move(
        &mut self,
        pos: Point<Pixels>,
        ctrl: bool,
        pressed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.blocks_hover_peek() || self.hover_backlink_row(pos, ctrl, pressed, window, cx) {
            return;
        }
        let explicit_peek = self.note_peek().is_some_and(|pk| {
            let p = pk.read(cx);
            p.is_backlink_active() && p.is_explicit()
        });
        let hit_badge = self
            .backlinks
            .badge_hits
            .borrow()
            .iter()
            .find(|(_, b)| b.contains(&pos))
            .map(|(ix, b)| (*ix, *b));

        if let Some((block_ix, anchor)) = hit_badge {
            self.backlinks.close_timer = None;
            self.backlinks.hovered_badge = Some(block_ix);
            if self.backlinks.card.as_ref().is_some_and(|c| c.block_ix == block_ix) {
                return;
            }
            self.backlinks.open_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CARD_OPEN_DELAY).await;
                let _ = this.update(cx, |ed, cx| {
                    if ed.backlinks.hovered_badge == Some(block_ix) {
                        ed.open_backlinks_card(block_ix, false, anchor, cx);
                    }
                });
            }));
        } else {
            self.backlinks.hovered_badge = None;
            self.backlinks.open_timer = None;
            if let Some(card) = &self.backlinks.card {
                if should_arm_backlinks_close_timer(
                    card.pinned,
                    explicit_peek,
                    self.backlinks.close_timer.is_some(),
                ) {
                    self.backlinks.close_timer = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(CARD_CLOSE_GRACE).await;
                        let _ = this.update(cx, |ed, cx| {
                            let still_explicit = ed.note_peek().is_some_and(|pk| {
                                let p = pk.read(cx);
                                p.is_backlink_active() && p.is_explicit()
                            });
                            if ed.backlinks.card.as_ref().is_some_and(|c| !c.pinned)
                                && !still_explicit
                                && ed.backlinks.hovered_badge.is_none()
                            {
                                ed.close_backlinks_card(cx);
                            }
                        });
                    }));
                }
            }
        }
    }

    fn open_selected_backlink(&mut self, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self.backlinks.card.as_ref()
            && let Some(ix) = open.selected
            && let Some(target) = self.backlinks.target_for_block(open.block_ix)
            && let Some(entry) = flat_backlink_entry(target, ix).cloned()
        {
            self.follow_backlink_entry(&entry, disposition, window, cx);
        }
    }

    pub(crate) fn follow_backlink_entry(
        &mut self,
        entry: &BacklinkEntry,
        disposition: OpenDisposition,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_backlinks_card(cx);
        self.emit_event(EditorEvent::Open { target: link_place(entry.source.clone(), entry.line, entry.column, &entry.name), disposition }, cx);
    }

    /// Puts the caret on the `ordinal`-th link of top-level block `block_ix`
    /// (or at the block's start), as Electron's `#L…C…` jump selects the
    /// source position. Scrolling is left to the caller.
    pub(crate) fn put_caret_on_link(&mut self, block_ix: usize, ordinal: usize) {
        let paths: Vec<TextPath> = self
            .doc
            .text_paths()
            .into_iter()
            .filter(|p| p.block == block_ix)
            .collect();
        let Some(first) = paths.first().cloned() else {
            return;
        };
        let mut caret = marklore_core::edit::Caret { path: first, at: 0 };
        let mut seen = 0usize;
        'find: for path in paths {
            let Some(flat) = self.doc.flat(&path) else {
                continue;
            };
            for (range, _) in flat.link_ranges() {
                if seen == ordinal {
                    caret = marklore_core::edit::Caret { path, at: range.start };
                    break 'find;
                }
                seen += 1;
            }
        }
        if caret.path != self.caret.path {
            self.active = None;
        }
        self.caret = caret;
        self.anchor = None;
        self.block_gap = None;
        self.quote_gap = None;
        self.upstream = false;
        self.settle();
    }

    pub(crate) fn render_backlinks_card(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self.backlinks.card.as_ref()?;
        let target = self.backlinks.target_for_block(open.block_ix)?;
        let p = crate::theme::palette();

        let (origin, card_w, max_h) = place_backlinks_card(open.anchor_bounds, target.count, window.viewport_size());

        let heading_text = if target.is_title {
            marklore_core::i18n::tf!("链接到本笔记（{}）", target.count)
        } else {
            marklore_core::i18n::tf!("引用了这里（{}）", target.count)
        };

        let sm = crate::shell_style::ui_scale().sm;
        let xs = crate::shell_style::ui_scale().xs;
        let mut list = div()
            .id("backlinks-list")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&open.scroll)
            .p(px(crate::shell_style::space::S1))
            .flex()
            .flex_col()
            .gap(px(crate::shell_style::space::S1));

        let show_groups = target.is_title && target.groups.len() > 1;
        open.row_bounds.borrow_mut().clear();
        open.row_child_ix.borrow_mut().clear();
        #[cfg(feature = "shot")]
        open.peek_btn_bounds.borrow_mut().clear();
        let row_bounds = open.row_bounds.clone();
        let row_child_ix = open.row_child_ix.clone();
        #[cfg(feature = "shot")]
        let peek_btn_bounds = open.peek_btn_bounds.clone();
        let card_focused = open.focus.is_focused(window);
        let selected_ix = open.selected;
        let mut entry_ix = 0usize;
        let mut list_child_ix = 0usize;
        let build_entry_card = |ix: usize, child_ix: usize, entry: &BacklinkEntry, cx: &mut Context<Self>| {
            let source_stem = note_stem(&entry.name);
            let section_name = entry.section.clone();
            let snippet_el = render_snippet_element(
                &entry.snippet,
                &self.style,
                &self.backlinks.snippet_formulas,
                p,
                cx,
            );
            row_child_ix.borrow_mut().insert(ix, child_ix);
            let focused = card_focused && selected_ix == Some(ix);
            let row_group = format!("backlink-row-{ix}");
            let rb = row_bounds.clone();
            let empty_sec = section_name.is_empty();
            let peek_btn = {
                let btn = icons::compact_icon_box(("backlink-peek-btn", ix), Icon::Eye, p.muted)
                    .when(!focused, |d| d.opacity(0.0).group_hover(row_group.clone(), |st| st.opacity(1.0)))
                    .cursor_pointer()
                    .hover(move |st| st.bg(p.hover).text_color(p.ink))
                    .active(move |st| st.bg(p.pressed))
                    .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("预览笔记（Space）")))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |e, _, window, cx| {
                        cx.stop_propagation();
                        e.peek_backlink_entry(ix, true, window, cx);
                    }));
                #[cfg(feature = "shot")]
                {
                    let map = peek_btn_bounds.clone();
                    div()
                        .relative()
                        .flex_none()
                        .child(btn)
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, _, _| {
                                    map.borrow_mut().insert(ix, bounds);
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .into_any_element()
                }
                #[cfg(not(feature = "shot"))]
                btn.into_any_element()
            };
            let ent = entry.clone();
            div()
                .id(("backlink-entry", ix))
                .group(row_group)
                .relative()
                .w_full()
                .flex_none()
                .px(px(space::S2))
                .py(px(space::S1 + space::INSET_HAIR))
                .rounded(px(crate::shell_style::radius::SM))
                .when(focused, |d| d.bg(p.hover).child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Row)))
                .when(self.prose_peek.is_backlink_source(open.block_ix, ix), |d| d.bg(p.hover))
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .map(|d| {
                    on_open_click(d, cx.listener(move |e, ev, window, cx| {
                        e.follow_backlink_entry(&ent, OpenDisposition::of_click(ev), window, cx);
                    }))
                })
                .flex()
                .flex_col()
                .gap(px(space::INSET_HAIR))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(space::S1))
                        .child(
                            div()
                                .text_size(px(sm.size))
                                .line_height(px(sm.line_height))
                                .font_weight(sm.weight_strong)
                                .text_color(p.ink)
                                .child(source_stem),
                        )
                        .when(!empty_sec, |d| {
                            d.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::INSET_HAIR))
                                    .text_size(px(sm.size))
                                    .line_height(px(sm.line_height))
                                    .text_color(p.muted)
                                    .child(icons::icon(
                                        Icon::ChevronRight,
                                        crate::icons::COMPACT_GLYPH,
                                        p.muted,
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(section_name),
                                    ),
                            )
                        })
                        .when(empty_sec, |d| d.child(div().flex_1()))
                        .child(peek_btn),
                )
                .child(snippet_el)
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, _, _| {
                            rb.borrow_mut().insert(ix, bounds);
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
        };

        for (g_ix, group_label, entries) in capped_groups(&target.groups, open.shown) {
            if show_groups && !group_label.is_empty() {
                let ix = entry_ix;
                entry_ix += 1;
                let header = div()
                    .flex_none()
                    .px(px(space::S2))
                    .mt(px(if g_ix == 0 {
                        space::S1
                    } else {
                        space::S2
                    }))
                    .mb(px(space::INSET_HAIR))
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .font_weight(xs.weight_strong)
                    .text_color(p.muted)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(group_label.to_string());
                let first_card = build_entry_card(ix, list_child_ix, &entries[0], cx);
                list = list.child(
                    div()
                        .flex_none()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(space::INSET_HAIR))
                        .child(header)
                        .child(first_card),
                );
                list_child_ix += 1;
                for entry in &entries[1..] {
                    let ix = entry_ix;
                    entry_ix += 1;
                    list = list.child(build_entry_card(ix, list_child_ix, entry, cx));
                    list_child_ix += 1;
                }
            } else {
                for entry in entries {
                    let ix = entry_ix;
                    entry_ix += 1;
                    list = list.child(build_entry_card(ix, list_child_ix, entry, cx));
                    list_child_ix += 1;
                }
            }
        }
        let hidden = hidden_count(open.shown, target.count);
        if hidden > 0 {
            list = list.child(
                show_more_button("backlinks-more", hidden, p)
                    .on_click(cx.listener(|e, _, _, cx| e.show_more_backlinks(cx))),
            );
        }
        let bl_wait_ed = cx.weak_entity();
        let on_bl_scroll: crate::smooth_scroll::OnScrollHook = std::rc::Rc::new(move |_, cx| {
            let _ = bl_wait_ed.update(cx, |e, cx| e.on_backlinks_scrolled(cx));
        });
        list = list.child(crate::smooth_scroll::wheel_for_handle(
            "backlinks-list-smooth",
            open.scroll.clone(),
            Some(on_bl_scroll),
        ));

        let card_focus = open.focus.clone();
        let panel = crate::shell_style::elevation::apply_depth(
            div()
                .id("backlinks-card")
                .occlude()
                .track_focus(&card_focus)
                .key_context("BacklinksCard")
                .on_action(cx.listener(|e, _: &BacklinkDown, w, cx| {
                    e.step_backlink_selection(true, w, cx);
                }))
                .on_action(cx.listener(|e, _: &BacklinkUp, w, cx| {
                    e.step_backlink_selection(false, w, cx);
                }))
                .on_action(cx.listener(|e, _: &BacklinkOpen, w, cx| {
                    e.open_selected_backlink(OpenDisposition::Default, w, cx);
                }))
                .on_action(cx.listener(|e, _: &BacklinkOpenNewTab, w, cx| {
                    e.open_selected_backlink(OpenDisposition::NewTab, w, cx);
                }))
                .on_action(cx.listener(|e, _: &BacklinkPeek, w, cx| {
                    if let Some(ix) = e.backlinks.card.as_ref().and_then(|c| c.selected) {
                        e.peek_backlink_entry(ix, true, w, cx);
                    }
                }))
                .on_action(cx.listener(|e, _: &BacklinkClose, w, cx| {
                    let focus = e.focus.clone();
                    e.close_backlinks_card(cx);
                    w.focus(&focus, cx);
                }))
                .w(px(card_w))
                .max_h(px(max_h))
                .flex()
                .flex_col()
                .rounded(px(crate::shell_style::radius::MD))
                .bg(p.paper)
                .text_color(p.ink)
                .font(crate::shell_style::ui_font(cx)),
            crate::shell_style::elevation::Elevation::L2,
            crate::theme::current(),
        )
        .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_none()
                    .h(px(crate::shell_style::ui_scale().card_header_h))
                    .px(px(crate::shell_style::space::S3))
                    .border_b_1()
                    .border_color(p.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(crate::shell_style::space::S2))
                    .child(icons::icon(Icon::Backlink, crate::icons::COMPACT_GLYPH, p.muted))
                    .child(
                        div()
                            .text_size(px(sm.size))
                            .line_height(px(sm.line_height))
                            .font_weight(sm.weight_strong)
                            .font_features(crate::shell_style::tabular_nums())
                            .text_color(p.ink)
                            .child(heading_text),
                    ),
            )
            .child(list)
            .child(record_bounds(open.bounds.clone(), Some("backlinks-card")));

        Some(mount_in_window(origin, elevation::z::FLOAT_CARD, panel))
    }

    // -----------------------------------------------------------------------
    // Repair Broken Link Dialog (`修复链接…`)
    // -----------------------------------------------------------------------

    fn report_repair_feedback(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let msg = msg.into();
        self.status = msg.clone();
        self.show_toast(msg, cx);
        cx.notify();
    }

    pub(crate) fn open_repair_dialog(
        &mut self,
        href: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file.as_os_str().is_empty() {
            self.report_repair_feedback(marklore_core::i18n::t("请先保存当前笔记"), cx);
            return;
        }
        self.stop_drag();
        self.cancel_index_drag(cx);
        self.stop_source_scrolling(cx);
        self.backlinks.repair_task = None;
        self.backlinks.repair_gen = self.backlinks.repair_gen.wrapping_add(1);
        let (opts, roots, excluded) = if let Some(lib) = &self.library_index {
            lib.read(cx).repair_options_for_dialog(&self.file, &href)
        } else {
            (repair_options(std::iter::empty(), &[], &self.file, &href), Vec::new(), Vec::new())
        };
        let Some(opts) = opts else {
            self.report_repair_feedback(marklore_core::i18n::t("无效链接"), cx);
            return;
        };
        if !opts.missing {
            self.report_repair_feedback(marklore_core::i18n::t("链接的目标存在，不需要修复"), cx);
            return;
        }
        let needs_walk = !is_markdown_path(&opts.name) && !opts.name.is_empty() && !roots.is_empty();
        let selected = (!opts.candidates.is_empty()).then_some(0);
        let kb_focus = RepairDialogFocus::initial(opts.creatable, !opts.candidates.is_empty());
        let lower_name = opts.name.to_lowercase();
        let note_path = self.file.clone();
        self.dismiss_link_preview(false, cx);
        self.clear_pressed_mark();
        self.backlinks.repair_dialog = Some(RepairDialogState {
            note_path: note_path.clone(),
            href,
            opts,
            selected,
            scroll: ScrollHandle::new(),
            searching: needs_walk,
            kb_focus,
            bounds: crate::floating::BoundsCell::default(),
            #[cfg(feature = "shot")]
            row_bounds: Rc::new(RefCell::new(Vec::new())),
        });
        if !self.shell_modal_open() {
            self.backlinks.repair_focus.sync(true, &self.focus, window, cx);
        }
        if needs_walk {
            let repair_gen = self.backlinks.repair_gen;
            self.backlinks.repair_task = Some(cx.spawn(async move |this, cx| {
                let found = cx
                    .background_executor()
                    .spawn(async move { find_same_name_non_markdown(&roots, &excluded, &lower_name, 20) })
                    .await;
                let _ = this.update(cx, |ed, cx| {
                    if ed.backlinks.repair_gen != repair_gen {
                        return;
                    }
                    ed.backlinks.repair_task = None;
                    let Some(dlg) = &mut ed.backlinks.repair_dialog else {
                        return;
                    };
                    dlg.searching = false;
                    append_repair_candidates(
                        &note_path,
                        &dlg.opts.target,
                        &mut dlg.opts.candidates,
                        found,
                        CandidateReason::SameName,
                    );
                    if dlg.selected.is_none() && !dlg.opts.candidates.is_empty() {
                        dlg.selected = Some(0);
                    }
                    dlg.kb_focus = dlg
                        .kb_focus
                        .normalize(dlg.opts.creatable, !dlg.opts.candidates.is_empty());
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    pub(crate) fn close_repair_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.backlinks.repair_task = None;
        self.backlinks.repair_gen = self.backlinks.repair_gen.wrapping_add(1);
        self.close_contents_peek(crate::linkpreview::ContentsSurface::RepairDialog, cx);
        if self.backlinks.repair_dialog.take().is_some() {
            let prev = self.backlinks.repair_focus.close_taking_prev();
            self.restore_focus_after_own_modal(prev, window, cx);
            cx.notify();
        }
    }

    pub(crate) fn step_repair_candidate(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(dlg) = &mut self.backlinks.repair_dialog else {
            return;
        };
        let n = dlg.opts.candidates.len();
        if n == 0 {
            return;
        }
        let cur = dlg.selected.unwrap_or(0);
        // Clamped at the ends, as Electron's `mark`.
        let next = if down { (cur + 1).min(n - 1) } else { cur.saturating_sub(1) };
        self.select_repair_candidate(next, cx);
    }

    /// Selects candidate `ix` and scrolls it into view.
    pub(crate) fn select_repair_candidate(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(dlg) = &mut self.backlinks.repair_dialog else {
            return;
        };
        dlg.selected = Some(ix);
        dlg.scroll.scroll_to_item(ix);
        cx.notify();
    }

    pub(crate) fn apply_repair_action(
        &mut self,
        action: RepairAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.backlinks.repair_task = None;
        self.backlinks.repair_gen = self.backlinks.repair_gen.wrapping_add(1);
        self.close_contents_peek(crate::linkpreview::ContentsSurface::RepairDialog, cx);
        let Some(dlg) = self.backlinks.repair_dialog.take() else {
            return;
        };
        let prev = self.backlinks.repair_focus.close_taking_prev();
        self.restore_focus_after_own_modal(prev, window, cx);

        let _editor_lease = crate::editor::enter_editor_lease();
        match &action {
            RepairAction::Create => {
                if self.has_shell_host() {
                    let note_path = dlg.note_path.clone();
                    let href = dlg.href.clone();
                    let target = dlg.opts.target.clone();
                    let message = marklore_core::i18n::tf!("已新建“{}”", dlg.opts.name);
                    cx.notify();
                    self.emit_event(
                        crate::editor::EditorEvent::RepairRequest { note_path, href, target, action, message },
                        cx,
                    );
                    return;
                }
                match repair_create_note(&dlg.opts.target) {
                    Ok(body) => {
                        if let Some(lib) = &self.library_index {
                            let target = dlg.opts.target.clone();
                            lib.update(cx, |l, cx| l.on_file_created(&target, &body, cx));
                        }
                        self.emit_event(
                            crate::editor::EditorEvent::LibraryCreated(dlg.opts.target.clone()),
                            cx,
                        );
                        self.backlinks.last_index_rev = u64::MAX;
                        self.report_repair_feedback(marklore_core::i18n::tf!("已新建“{}”", dlg.opts.name), cx);
                    }
                    Err(e) => {
                        self.report_repair_feedback(marklore_core::i18n::tf!("无法新建：{}", e), cx);
                    }
                }
            }
            RepairAction::Relocate { .. } | RepairAction::Remove => {
                cx.notify();
                self.repair_links(dlg, action, cx);
            }
        }
    }

    /// Changes or takes out the links the dialog was opened for. Electron
    /// patches an open draft (Ctrl+Z takes it back); a note with no unsaved
    /// changes is rewritten on disk through the shell's queue, backed up, and
    /// remembered for 撤销上次改名/移动 (note-repair.mjs `apply`).
    /// `note_path` and `target` are those of the place the note had when the
    /// dialog was opened: a note that moved since has other links.
    fn repair_links(&mut self, dlg: RepairDialogState, action: RepairAction, cx: &mut Context<Self>) {
        self.commit_pending_source(cx);
        if !marklore_core::paths::same_file_path(&self.file, &dlg.note_path) {
            self.report_repair_feedback(marklore_core::i18n::t("无效链接"), cx);
            return;
        }
        let message = if let RepairAction::Relocate { to } = &action {
            let name = to
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            marklore_core::i18n::tf!("链接已改为指向“{name}”", name => name)
        } else {
            marklore_core::i18n::tf!("已移除指向“{}”的链接", dlg.opts.name)
        };
        if !self.is_dirty() {
            if self.has_shell_host() {
                let RepairDialogState { note_path, href, opts: RepairOptions { target, .. }, .. } = dlg;
                self.emit_event(
                    crate::editor::EditorEvent::RepairRequest { note_path, href, target, action, message },
                    cx,
                );
            }
            return;
        }
        // The rewriting lists the target's folder, so it runs off the UI
        // thread; a draft typed in or moved meanwhile is asked about anew.
        let doc_rev = self.doc_rev();
        let draft = self.doc.save();
        let (note_path, href, asked) = (dlg.note_path.clone(), dlg.href.clone(), action.clone());
        let repair = cx.background_executor().spawn(async move {
            repair_apply_text(&draft, &note_path, &href, &asked).map(|rw| (rw.text != draft).then_some(rw.text))
        });
        cx.spawn(async move |this, cx| {
            let repaired = repair.await;
            let _ = this.update(cx, |ed, cx| {
                ed.commit_pending_source(cx);
                if !marklore_core::paths::same_file_path(&ed.file, &dlg.note_path) || ed.doc_rev() != doc_rev {
                    ed.repair_links(dlg, action, cx);
                    return;
                }
                match repaired {
                    Ok(Some(text)) => {
                        ed.replace_whole_document_text(&text, cx);
                        ed.report_repair_feedback(message, cx);
                    }
                    Ok(None) => {}
                    Err(e) => ed.report_repair_feedback(e, cx),
                }
            });
        })
        .detach();
    }

    pub(crate) fn step_repair_dialog_focus(&mut self, backward: bool, cx: &mut Context<Self>) {
        let Some(dlg) = &mut self.backlinks.repair_dialog else {
            return;
        };
        let has_candidates = !dlg.opts.candidates.is_empty();
        dlg.kb_focus = dlg.kb_focus.step(backward, dlg.opts.creatable, has_candidates);
        cx.notify();
    }

    pub(crate) fn activate_repair_dialog_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dlg) = &self.backlinks.repair_dialog else {
            return;
        };
        let action = match dlg.kb_focus {
            RepairDialogFocus::Remove => Some(RepairAction::Remove),
            RepairDialogFocus::Cancel => {
                self.close_repair_dialog(window, cx);
                return;
            }
            RepairDialogFocus::Create => dlg.opts.creatable.then_some(RepairAction::Create),
            RepairDialogFocus::Relocate => dlg
                .selected
                .and_then(|ix| dlg.opts.candidates.get(ix))
                .map(|c| RepairAction::Relocate { to: c.path.clone() }),
        };
        if let Some(action) = action {
            self.apply_repair_action(action, window, cx);
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn repair_dialog_focus_debug(&self, window: &Window, cx: &App) -> String {
        let ed_focused = self.focus.is_focused(window);
        let dlg_focused = self.backlinks.repair_focus.handle.contains_focused(window, cx);
        match &self.backlinks.repair_dialog {
            Some(d) => format!(
                "open focus={} dialog_focused={dlg_focused} editor_focused={ed_focused} selected={:?} candidates={} creatable={}",
                d.kb_focus.label(),
                d.selected,
                d.opts.candidates.len(),
                d.opts.creatable
            ),
            None => format!("closed dialog_focused={dlg_focused} editor_focused={ed_focused}"),
        }
    }

    pub(crate) fn render_repair_dialog(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dlg = self.backlinks.repair_dialog.as_ref()?;
        let weak = cx.weak_entity();
        let on_win = |f: fn(&mut Editor, &mut Window, &mut Context<Editor>)| -> Rc<dyn Fn(&mut Window, &mut App)> {
            let ed = weak.clone();
            Rc::new(move |window, cx| {
                let _ = ed.update(cx, |e, cx| f(e, window, cx));
            })
        };
        let ed_row = weak.clone();
        let ed_cand = weak.clone();
        let ed_step = weak.clone();
        let ed_reloc = weak.clone();
        let list_id = cx.entity_id();
        let peek_entity = self.note_peek();
        let candidate_peeks = dlg
            .opts
            .candidates
            .iter()
            .enumerate()
            .map(|(ix, cand)| {
                let pk = peek_entity?;
                let key = format!("repair:{ix}:{}", cand.rel);
                let root = self.library_root_for_path(&cand.path, cx);
                let row = crate::linkpreview::ContentsRow::new(pk, list_id, &key, &cand.path, root, cx)?
                    .in_popup(
                        crate::linkpreview::ContentsSurface::RepairDialog,
                        dlg.bounds.clone(),
                        None,
                        true,
                    );
                Some((row, self.prose_peek.is_contents_source(&key)))
            })
            .collect();
        let ed_watch = weak.clone();
        let actions = repair_dialog::RepairDialogActions {
            on_select_or_relocate: Rc::new(move |ix, double_click, window, cx| {
                let _ = ed_row.update(cx, |e, cx| {
                    if double_click {
                        if let Some(to) = e
                            .backlinks
                            .repair_dialog
                            .as_ref()
                            .and_then(|d| d.opts.candidates.get(ix))
                            .map(|c| c.path.clone())
                        {
                            e.apply_repair_action(RepairAction::Relocate { to }, window, cx);
                        }
                    } else if let Some(d) = &mut e.backlinks.repair_dialog {
                        d.selected = Some(ix);
                        cx.notify();
                    }
                });
            }),
            on_step_candidate: Rc::new(move |down, cx| {
                let _ = ed_cand.update(cx, |e, cx| e.step_repair_candidate(down, cx));
            }),
            on_step_focus: Rc::new(move |backward, cx| {
                let _ = ed_step.update(cx, |e, cx| e.step_repair_dialog_focus(backward, cx));
            }),
            on_activate: on_win(Editor::activate_repair_dialog_focus),
            on_remove: Rc::new({
                let ed = weak.clone();
                move |window, cx| {
                    let _ = ed.update(cx, |e, cx| e.apply_repair_action(RepairAction::Remove, window, cx));
                }
            }),
            on_cancel: on_win(Editor::close_repair_dialog),
            on_create: Rc::new({
                let ed = weak.clone();
                move |window, cx| {
                    let _ = ed.update(cx, |e, cx| e.apply_repair_action(RepairAction::Create, window, cx));
                }
            }),
            on_relocate: Rc::new(move |to, window, cx| {
                let _ = ed_reloc.update(cx, |e, cx| e.apply_repair_action(RepairAction::Relocate { to: to.clone() }, window, cx));
            }),
            candidate_peeks,
            on_watch_peek: Rc::new(move |cx| {
                let _ = ed_watch.update(cx, |e, cx| e.watch_peek(cx));
            }),
        };
        Some(repair_dialog::render_repair_dialog_card(
            dlg,
            &self.backlinks.repair_focus,
            actions,
        ))
    }
}

// ---------------------------------------------------------------------------
// Snippets: Electron renders each as Markdown (formulas typeset) with the
// linking words in `<mark class="backlink-hit">`; here the gate's own inline
// layout draws it, the hit on an accent tint, at most three lines.
// ---------------------------------------------------------------------------

const OPEN_MARK: &str = "<mark class=\"backlink-hit\">";
const CLOSE_MARK: &str = "</mark>";

fn snippet_flat(markdown: &str) -> Flat {
    match marklore_core::read::parse_blocks(markdown).into_iter().find_map(snippet_inlines) {
        Some(inlines) => Flat::from_inlines(&inlines),
        None => Flat::from_inlines(&[Inline::Text {
            text: markdown.to_string(),
            marks: Default::default(),
        }]),
    }
}

/// What a snippet's line shows once rendered (Electron `renderMarkdown`): its
/// inline content, or an HTML line's text without its tags.
fn snippet_inlines(block: Block) -> Option<Vec<Inline>> {
    use marklore_core::rawview::{HtmlBlock, HtmlInline, RawView, html_flow_to_inlines_rich, missing_summary};
    fn html(blocks: Vec<HtmlBlock>, out: &mut Vec<Inline>) {
        for b in blocks {
            match b {
                HtmlBlock::Flow(runs) => out.extend(runs.into_iter().filter_map(|r| match r {
                    HtmlInline::Text { text, marks, .. } => Some(Inline::Text { text, marks }),
                    HtmlInline::Break => Some(Inline::HardBreak),
                    HtmlInline::Img { .. } => None,
                })),
                HtmlBlock::Aligned { blocks, .. } => html(blocks, out),
                HtmlBlock::Details { summary, .. } => match missing_summary(&Flat::from_inlines(&html_flow_to_inlines_rich(&summary))) {
                    Some(word) => out.push(Inline::Text { text: word.to_string(), marks: Default::default() }),
                    None => html(vec![HtmlBlock::Flow(summary)], out),
                },
                HtmlBlock::Blocks(inner) => out.extend(inner.into_iter().filter_map(snippet_inlines).flatten()),
                HtmlBlock::CommentOnly => {}
            }
        }
    }
    match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => Some(inlines),
        Block::Details { children, .. } => {
            let (summary, _) = marklore_core::details::parts(&children);
            match missing_summary(&Flat::from_inlines(summary)) {
                Some(word) => Some(vec![Inline::Text { text: word.to_string(), marks: Default::default() }]),
                None => Some(summary.to_vec()),
            }
        }
        Block::Raw { kind, source, .. } => match marklore_core::rawview::parse(kind, &source) {
            RawView::Html(blocks) => {
                let mut out = Vec::new();
                html(blocks, &mut out);
                Some(out)
            }
            _ => None,
        },
        _ => None,
    }
}

/// The snippet's inline content and the byte range of the hit in it.
pub(crate) fn snippet_parts(raw_snippet: &str) -> (Flat, Option<Range<usize>>) {
    let tidied = tidy_snippet(raw_snippet);
    let Some(open) = tidied.find(OPEN_MARK) else {
        return (snippet_flat(&tidied), None);
    };
    let before = &tidied[..open];
    let rest = &tidied[open + OPEN_MARK.len()..];
    let (hit, after) = match rest.find(CLOSE_MARK) {
        Some(close) => (&rest[..close], &rest[close + CLOSE_MARK.len()..]),
        None => (rest, ""),
    };
    let flat = snippet_flat(&format!("{before}{hit}{after}"));
    let len = flat.text.len();
    // Where a stand-in character lands at the hit's start (and end), read
    // with the whole snippet so its block parses as it does without it.
    const PIN: char = '\u{e000}';
    let pin_at = |md: String| {
        let f = snippet_flat(&md);
        f.text.find(PIN).unwrap_or(f.text.len())
    };
    let start = pin_at(format!("{before}{PIN}{hit}{after}")).min(len);
    let end = pin_at(format!("{before}{hit}{PIN}{after}")).clamp(start, len);
    let ok = |i: usize| flat.text.is_char_boundary(i);
    let range = (start < end && ok(start) && ok(end)).then_some(start..end);
    (flat, range)
}

fn render_snippet_element(
    raw_snippet: &str,
    style: &TextStyle,
    formulas: &Formulas,
    p: &crate::theme::Palette,
    cx: &App,
) -> AnyElement {
    let (flat, hit) = snippet_parts(raw_snippet);
    if flat.text.is_empty() {
        return div().into_any_element();
    }
    let sm = crate::shell_style::ui_scale().sm;
    let mut st = style.clone();
    st.font = crate::shell_style::ui_font(cx);
    #[cfg(feature = "shot")]
    crate::chromefont::record("backlink-snippet", st.font.family.as_ref(), false);
    st.size = px(sm.size);
    st.line_height = 1.5;
    div()
        .w_full()
        .mt(px(1.0))
        .max_h(px(sm.size * 1.5 * 3.0))
        .text_color(p.backlink_snippet_fg)
        .overflow_hidden()
        .child(crate::textblock::InlineLabel {
            flat,
            hits: hit.into_iter().collect(),
            hit_bg: p.backlink_hit_bg,
            style: st,
            formulas: formulas.clone(),
            wrap: true,
        })
        .into_any_element()
}

#[cfg(test)]
#[path = "backlinks_tests.rs"]
mod tests;
