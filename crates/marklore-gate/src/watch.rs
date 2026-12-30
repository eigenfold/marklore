//! Following folders on disk, as Electron's `desktop/library-watch.mjs` and
//! the open notes' `watchFile` (`desktop/main.mjs`) do: notes and folders
//! that other programs write, create, rename or delete reach the window
//! without a manual refresh.
//!
//! One thread per watched folder blocks in `ReadDirectoryChangesW` (the
//! library recursively, the folder of a note opened outside it alone); a
//! collector thread gathers what they report until the disk has been quiet
//! for a moment and hands the batch to the window. Nothing runs while
//! nothing changes. Where a folder cannot be watched (another system, a
//! share without change notifications) its entries' times and sizes are
//! compared every 2.5 s instead, as the backlinks index used to do for the
//! whole library.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Poll, Waker};
use std::time::{Duration, Instant, SystemTime};

use marklore_core::treeops::CaseTwins;

/// Electron waits 180 ms for an open note and 400 ms for the tree after the
/// last event; one window between them, capped so a program that keeps
/// writing still shows its changes.
const QUIET_MS: u64 = 200;
const MAX_WAIT_MS: u64 = 1000;
const POLL_MS: u64 = 2500;
pub const QUIET: Duration = Duration::from_millis(QUIET_MS);
pub const MAX_WAIT: Duration = Duration::from_millis(MAX_WAIT_MS);
/// How often a folder that cannot be watched is looked at.
pub const POLL: Duration = Duration::from_millis(POLL_MS);
/// More changes than this in one batch: look at everything again.
const MAX_CHANGES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Added,
    Removed,
    Modified,
    #[cfg_attr(
        not(any(windows, test)),
        expect(dead_code, reason = "only the Windows watcher reports the two halves of a rename")
    )]
    RenamedFrom,
    RenamedTo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub action: Action,
}

/// What the window gets: the changes in the order they happened, per-watcher
/// paired renames with what stands beside their old places, and whether some
/// were lost (the system's buffer overflowed): then everything is looked at again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub changes: Vec<Change>,
    pub renames: Vec<(PathBuf, PathBuf)>,
    pub twins: CaseTwins,
    pub rescan: bool,
}

impl Default for Batch {
    fn default() -> Self {
        Self { changes: Vec::new(), renames: Vec::new(), twins: CaseTwins::read::<&Path>([]), rescan: false }
    }
}

impl Batch {
    pub(crate) fn extend(&mut self, other: Batch) {
        self.changes.extend(other.changes);
        self.renames.extend(other.renames);
        self.twins.extend(&other.twins);
        self.rescan |= other.rescan;
    }
}

/// Whether `batch` reports a rename whose source is one of the `open` notes.
pub(crate) fn has_open_note_rename(batch: &Batch, open: &[PathBuf]) -> bool {
    batch.renames.iter().any(|(from, to)| {
        !marklore_core::backlinks::same_path(from, to)
            && open.iter().any(|p| !p.as_os_str().is_empty() && marklore_core::backlinks::same_path(p, from))
    })
}

enum Raw {
    Change(Change),
    #[cfg(windows)]
    Events(Vec<Change>, Vec<(PathBuf, PathBuf)>),
    // The system lost changes.
    #[cfg(windows)]
    Rescan,
    // A folder was armed too late to have seen them all; what the others saw still holds.
    Recheck,
}

/// Pairs `RenamedFrom`/`RenamedTo` records within a single watcher stream so
/// concurrent watchers cannot cross-pair renames after merging (#T368).
#[cfg(any(windows, test))]
pub fn pair_watcher_renames(
    changes: Vec<Change>,
    pending_from: &mut Option<PathBuf>,
) -> (Vec<Change>, Vec<(PathBuf, PathBuf)>) {
    let mut renames = Vec::new();
    for c in &changes {
        match c.action {
            Action::RenamedFrom => *pending_from = Some(c.path.clone()),
            Action::RenamedTo => {
                if let Some(from) = pending_from.take() {
                    renames.push((from, c.path.clone()));
                }
            }
            _ => {}
        }
    }
    (changes, renames)
}

/// Gathers changes until the disk has been quiet for `quiet`, or `max`
/// after the first one.
pub struct Coalescer {
    batch: Batch,
    /// Changes were lost, so the ones gathered tell only part of the story.
    lost: bool,
    first: Option<Instant>,
    last: Option<Instant>,
    quiet: Duration,
    max: Duration,
}

impl Coalescer {
    pub fn new(quiet: Duration, max: Duration) -> Self {
        Coalescer { batch: Batch::default(), lost: false, first: None, last: None, quiet, max }
    }

    fn touch(&mut self, now: Instant) {
        self.first.get_or_insert(now);
        self.last = Some(now);
    }

    pub fn push_change(&mut self, c: Change, now: Instant) {
        self.touch(now);
        if self.lost {
            return;
        }
        // A save reports the same file several times (size, time, data).
        if self.batch.changes.last() == Some(&c) {
            return;
        }
        if self.batch.changes.len() >= MAX_CHANGES {
            self.push_rescan(now);
            return;
        }
        self.batch.changes.push(c);
    }

    #[cfg(any(windows, test))]
    pub fn push_events(&mut self, changes: Vec<Change>, renames: Vec<(PathBuf, PathBuf)>, now: Instant) {
        if changes.is_empty() && renames.is_empty() {
            return;
        }
        for c in changes {
            self.push_change(c, now);
        }
        if self.lost {
            return;
        }
        for pair in renames {
            if self.batch.renames.last() != Some(&pair) {
                self.batch.renames.push(pair);
            }
        }
    }

    pub fn push_rescan(&mut self, now: Instant) {
        self.push_recheck(now);
        self.lost = true;
        self.batch.changes.clear();
        self.batch.renames.clear();
    }

    /// Looks at everything again without dropping the changes seen, so that open notes still
    /// follow a rename reported by another folder in the same batch.
    fn push_recheck(&mut self, now: Instant) {
        self.touch(now);
        self.batch.rescan = true;
    }

    /// When the gathered batch is due, if anything was gathered.
    pub fn deadline(&self) -> Option<Instant> {
        Some((self.last? + self.quiet).min(self.first? + self.max))
    }

    /// The gathered batch. The folders of its renames are read here, off the
    /// window's thread.
    pub fn take(&mut self) -> Option<Batch> {
        self.first.take()?;
        self.last = None;
        self.lost = false;
        let mut batch = std::mem::take(&mut self.batch);
        batch.twins = CaseTwins::read(batch.renames.iter().map(|(from, _)| from));
        Some(batch)
    }
}

/// Drops the renames with which another program saves a note: it moves `a.md`
/// to a backup, puts a new file at `a.md` and deletes the backup. The note is
/// still at `a.md`, so nothing may follow the backup. Judged by the order of
/// the events alone, so a real rename before or after the save is kept, and a
/// folder that cannot be reached holds nothing up. Except that a file which
/// is one of the `open` notes is no save's new file: it was really renamed.
#[cfg(test)]
pub(crate) fn drop_replace_save_renames(batch: &mut Batch, open: &[PathBuf]) {
    let _ = filter_replace_save_renames(batch, open);
}

fn move_path_under(p: &Path, from: &Path, to: &Path) -> PathBuf {
    if marklore_core::backlinks::same_path(p, from) {
        return to.to_path_buf();
    }
    let depth = p.components().count().saturating_sub(from.components().count());
    let parts: Vec<_> = p.components().collect();
    parts[parts.len() - depth..].iter().fold(to.to_path_buf(), |acc, c| acc.join(c))
}

/// Drops replace-save renames from `batch` and returns indices into `open`
/// whose final location cannot be determined with certainty from the batch.
pub(crate) fn filter_replace_save_renames(batch: &mut Batch, open: &[PathBuf]) -> BTreeSet<usize> {
    use marklore_core::backlinks::{is_within, path_key, same_path};
    if batch.renames.is_empty() {
        return BTreeSet::new();
    }
    let ends: Vec<(String, String)> = batch.renames.iter().map(|(f, t)| (path_key(f), path_key(t))).collect();
    let mut arriving: HashMap<&str, VecDeque<usize>> = HashMap::new();
    for (ix, (_, to)) in ends.iter().enumerate() {
        arriving.entry(to).or_default().push_back(ix);
    }
    // The renames, with their times, that brought the single live file at a path.
    // Earlier overwritten chains are kept separate so unrelated histories never merge.
    type Past = Vec<(usize, usize)>;
    let mut active: HashMap<String, Past> = HashMap::new();
    let mut overwritten: HashMap<String, Vec<Past>> = HashMap::new();
    let mut fresh: HashSet<String> = HashSet::new();
    let mut fresh_rename: Vec<bool> = vec![false; ends.len()];
    // When something new came to a path, and by which rename.
    let mut fills: HashMap<String, Vec<(usize, Option<usize>)>> = HashMap::new();
    // When something left a path by rename, and which rename took it away.
    let mut left_at: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
    let mut gone: Vec<Past> = Vec::new();
    // The renames, up to each one, of the file it moved.
    let mut moved: Vec<Past> = vec![Past::new(); ends.len()];
    for (when, c) in batch.changes.iter().enumerate() {
        let key = path_key(&c.path);
        match c.action {
            Action::Modified | Action::RenamedFrom => {}
            Action::Added => {
                fills.entry(key.clone()).or_default().push((when, None));
                fresh.insert(key.clone());
                if let Some(old) = active.remove(&key) {
                    overwritten.entry(key).or_default().push(old);
                }
            }
            Action::Removed => {
                fresh.remove(&key);
                // A file moved over another is reported as this one's removal first.
                let replaced = batch.changes[when + 1..]
                    .iter()
                    .find(|n| !matches!(n.action, Action::Modified | Action::RenamedFrom))
                    .is_some_and(|n| n.action != Action::Removed && path_key(&n.path) == key);
                if !replaced {
                    if let Some(past) = active.remove(&key) {
                        gone.push(past);
                    }
                    if let Some(olds) = overwritten.remove(&key) {
                        for old in olds {
                            gone.push(old);
                        }
                    }
                }
            }
            Action::RenamedTo => {
                let ix = arriving.get_mut(key.as_str()).and_then(VecDeque::pop_front);
                if let Some(ix) = ix {
                    let from = &ends[ix].0;
                    if *from == key {
                        continue;
                    }
                    left_at.entry(from.clone()).or_default().push((when, ix));
                    let was_fresh = fresh.remove(from);
                    fresh_rename[ix] = was_fresh;
                    if was_fresh {
                        fresh.insert(key.clone());
                    } else {
                        fresh.remove(&key);
                    }
                    let mut past = active.remove(from).unwrap_or_default();
                    past.push((when, ix));
                    moved[ix] = past.clone();
                    if let Some(old) = active.insert(key.clone(), past) {
                        overwritten.entry(key.clone()).or_default().push(old);
                    }
                }
                fills.entry(key).or_default().push((when, ix));
            }
        }
    }
    let in_gone_ix: HashSet<usize> = gone.iter().flat_map(|past| past.iter().map(|&(_, ix)| ix)).collect();
    let mut dropped = vec![false; ends.len()];
    let mut used_fill = vec![false; ends.len()];
    for past in &gone {
        // The last place it was moved from that got a new file since is where the note is.
        for (step, &(when, ix)) in past.iter().enumerate().rev() {
            if dropped[ix] {
                continue;
            }
            let src = &ends[ix].0;
            let fill = fills.get(src).and_then(|f| {
                f.iter().find(|(at, by)| {
                    *at > when
                        && !past.iter().any(|(_, own)| Some(*own) == *by)
                        && by.is_none_or(|b| !used_fill[b] && !dropped[b])
                })
            });
            let Some(&(fill_when, by)) = fill else { continue };
            // Notes that changed places are no save: from the one that came here, each to
            // the one that took a place it left, the way leads back to this one.
            let swapped = by.is_some_and(|by| {
                let (mut seen, mut next) = (vec![false; ends.len()], vec![by]);
                while let Some(file) = next.pop() {
                    if past.iter().any(|(_, own)| *own == file) {
                        return true;
                    }
                    if std::mem::replace(&mut seen[file], true) {
                        continue;
                    }
                    for (left, ix) in &moved[file] {
                        let came = fills.get(&ends[*ix].0).into_iter().flatten();
                        next.extend(came.filter(|(at, _)| at > left).filter_map(|(_, by)| *by));
                    }
                }
                false
            });
            let was_open = by.and_then(|by| moved[by].first()).is_some_and(|(_, first)| {
                let from = &batch.renames[*first].0;
                open.iter().any(|p| !p.as_os_str().is_empty() && (same_path(p, from) || is_within(from, p)))
            });
            let non_fresh_ambiguous = by.is_some_and(|by_ix| {
                if fresh_rename[by_ix] {
                    return false;
                }
                let Some(leaves) = left_at.get(src) else {
                    return false;
                };
                if leaves.iter().any(|(lw, lix)| *lw > fill_when && !in_gone_ix.contains(lix)) {
                    return true;
                }
                step + 1 < past.len()
                    && leaves.iter().any(|(lw, _)| *lw > fill_when && *lw < past[step + 1].0)
            });
            if swapped || was_open || non_fresh_ambiguous {
                continue;
            }
            for (_, ix) in &past[step..] {
                dropped[*ix] = true;
            }
            if let Some(by) = by {
                dropped[by] = true;
                used_fill[by] = true;
            }
            break;
        }
    }

    // Chronological certainty trace for each open note.
    let mut cur: Vec<Option<PathBuf>> = open
        .iter()
        .map(|p| (!p.as_os_str().is_empty()).then(|| p.clone()))
        .collect();
    let mut was_moved = vec![false; cur.len()];
    let mut uncertain: BTreeSet<usize> = BTreeSet::new();
    if batch.changes.is_empty() {
        for (ix, (from, to)) in batch.renames.iter().enumerate() {
            if dropped[ix] {
                continue;
            }
            let same_place = ends[ix].0 == ends[ix].1;
            if same_place {
                for slot in &mut cur {
                    let next = slot
                        .as_ref()
                        .filter(|p| same_path(p, from) || is_within(from, p))
                        .map(|p| move_path_under(p, from, to));
                    if let Some(next) = next {
                        *slot = Some(next);
                    }
                }
                continue;
            }
            for (j, slot) in cur.iter_mut().enumerate() {
                if slot.as_ref().is_some_and(|p| same_path(p, to) || is_within(to, p)) {
                    *slot = None;
                    uncertain.insert(j);
                }
            }
            for (i, slot) in cur.iter_mut().enumerate() {
                let next = slot
                    .as_ref()
                    .filter(|p| same_path(p, from) || is_within(from, p))
                    .map(|p| move_path_under(p, from, to));
                if let Some(next) = next {
                    *slot = Some(next);
                    was_moved[i] = true;
                }
            }
        }
    } else {
        let mut arriving2: HashMap<&str, VecDeque<usize>> = HashMap::new();
        for (ix, (_, to)) in ends.iter().enumerate() {
            arriving2.entry(to).or_default().push_back(ix);
        }
        let mut live_fresh: HashSet<String> = HashSet::new();
        let mut vacated_by_save: HashSet<String> = HashSet::new();
        for (when, c) in batch.changes.iter().enumerate() {
            let key = path_key(&c.path);
            match c.action {
                Action::Modified | Action::RenamedFrom => {}
                Action::Added => {
                    vacated_by_save.remove(&key);
                    live_fresh.insert(key);
                }
                Action::Removed => {
                    let clean_replace = batch.changes[when + 1..]
                        .iter()
                        .find(|n| !matches!(n.action, Action::Modified | Action::RenamedFrom))
                        .is_some_and(|n| {
                            if n.action != Action::RenamedTo || path_key(&n.path) != key {
                                return false;
                            }
                            arriving2.get(key.as_str()).and_then(VecDeque::front).is_some_and(|&next_ix| {
                                dropped[next_ix] || {
                                    let from_key = &ends[next_ix].0;
                                    let from_path = &batch.renames[next_ix].0;
                                    live_fresh.contains(from_key)
                                        && !cur.iter().flatten().any(|p| same_path(p, from_path) || is_within(from_path, p))
                                }
                            })
                        });
                    live_fresh.remove(&key);
                    if !clean_replace {
                        for (i, slot) in cur.iter_mut().enumerate() {
                            if let Some(p) = slot.as_ref().cloned() {
                                if same_path(p.as_path(), &c.path) || is_within(&c.path, p.as_path()) {
                                    *slot = None;
                                    let touched_by_rename = batch.renames.iter().enumerate().any(|(rix, (f, t))| {
                                        !dropped[rix]
                                            && (same_path(&p, f)
                                                || is_within(f, &p)
                                                || same_path(&p, t)
                                                || is_within(t, &p))
                                    });
                                    if was_moved[i] || touched_by_rename {
                                        uncertain.insert(i);
                                    }
                                }
                            }
                        }
                    }
                }
                Action::RenamedTo => {
                    let Some(ix) = arriving2.get_mut(key.as_str()).and_then(VecDeque::pop_front) else {
                        continue;
                    };
                    let (from_path, to_path) = &batch.renames[ix];
                    let from = &ends[ix].0;
                    if *from == key {
                        for slot in &mut cur {
                            let next = slot
                                .as_ref()
                                .filter(|p| same_path(p, from_path) || is_within(from_path, p))
                                .map(|p| move_path_under(p, from_path, to_path));
                            if let Some(next) = next {
                                *slot = Some(next);
                            }
                        }
                        continue;
                    }
                    if dropped[ix] {
                        if cur.iter().flatten().any(|p| same_path(p, from_path)) {
                            vacated_by_save.insert(from.clone());
                        }
                        if vacated_by_save.remove(&key) && !fresh_rename[ix] {
                            for (i, slot) in cur.iter_mut().enumerate() {
                                if was_moved[i] && slot.as_ref().is_some_and(|p| same_path(p, to_path)) {
                                    *slot = None;
                                    uncertain.insert(i);
                                }
                            }
                        }
                        live_fresh.remove(from);
                        continue;
                    }
                    let fresh_temp = live_fresh.contains(from)
                        && !cur.iter().flatten().any(|p| same_path(p, from_path) || is_within(from_path, p));
                    if fresh_temp {
                        live_fresh.remove(from);
                    } else {
                        for (j, slot) in cur.iter_mut().enumerate() {
                            if slot.as_ref().is_some_and(|p| same_path(p, to_path) || is_within(to_path, p)) {
                                *slot = None;
                                uncertain.insert(j);
                            }
                        }
                        for (i, slot) in cur.iter_mut().enumerate() {
                            let next = slot
                                .as_ref()
                                .filter(|p| same_path(p, from_path) || is_within(from_path, p))
                                .map(|p| move_path_under(p, from_path, to_path));
                            if let Some(next) = next {
                                *slot = Some(next);
                                was_moved[i] = true;
                            }
                        }
                        if live_fresh.remove(from) {
                            live_fresh.insert(key);
                        } else {
                            live_fresh.remove(&key);
                        }
                    }
                }
            }
        }
    }

    let mut dropped_iter = dropped.into_iter();
    batch.renames.retain(|_| !dropped_iter.next().unwrap_or(false));
    uncertain
}

#[derive(Default)]
struct InboxState {
    queue: VecDeque<Batch>,
    waker: Option<Waker>,
    closed: bool,
}

/// Batches waiting for the window, awaited on its thread.
#[derive(Clone, Default)]
pub struct Inbox(Arc<Mutex<InboxState>>);

impl Inbox {
    fn push(&self, b: Batch) {
        let waker = {
            let mut s = self.0.lock().unwrap();
            s.queue.push_back(b);
            s.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    fn close(&self) {
        let waker = {
            let mut s = self.0.lock().unwrap();
            s.closed = true;
            s.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// The next batch; `None` once the watcher is gone.
    pub async fn next(&self) -> Option<Batch> {
        std::future::poll_fn(|cx| {
            let mut s = self.0.lock().unwrap();
            if let Some(b) = s.queue.pop_front() {
                return Poll::Ready(Some(b));
            }
            if s.closed {
                return Poll::Ready(None);
            }
            s.waker = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

/// The folders watched, and the threads watching them.
pub struct Watcher {
    tx: Option<mpsc::Sender<Raw>>,
    dirs: Vec<DirWatch>,
    targets: Option<TargetPoll>,
}

/// Distinct paths looked at per polling round because no watched folder reports
/// them (#T358). When more targets are registered, rounds take turns across all
/// of them without growing the work of one round.
pub const MAX_TARGETS: usize = 256;

static NEXT_OBS_GEN: AtomicU64 = AtomicU64::new(1);

/// Monotonic generation stamped onto each badge or index-link observation so
/// a fresh check reconciles even when the combined expectation stays unchanged (#T368).
pub fn next_obs_gen() -> u64 {
    NEXT_OBS_GEN.fetch_add(1, Ordering::Relaxed)
}

/// Rule under which a caller checked a polled path, reusing each owner's exact
/// on-disk status check (#T358, #T368).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TargetRule {
    /// Tree badge (`marklore_core::library::index_link_present`).
    Badge,
    /// Index-page link (`crate::indexview::probe_index_link_target_in`).
    IndexLink { library_root: Option<PathBuf>, file_only: bool },
}

/// Sampled state of a polled target under a `TargetRule`: `(presence, is_dir)`. None indicates ambiguity.
pub type TargetSample = (Option<bool>, bool);

/// Evaluates `path` under `rule` using the owner's authoritative status check.
#[cfg(test)]
pub fn sample_target(path: &Path, rule: &TargetRule) -> TargetSample {
    sample_target_in(&mut marklore_core::treeops::Listings::default(), path, rule, false)
}

fn sample_target_in(
    folders: &mut marklore_core::treeops::Listings,
    path: &Path,
    rule: &TargetRule,
    seen_ambiguous: bool,
) -> TargetSample {
    use crate::indexview::TargetProbe;
    let allow_fast = !seen_ambiguous;
    match rule {
        TargetRule::Badge => (marklore_core::library::badge_presence_with(folders, path, allow_fast), false),
        TargetRule::IndexLink { library_root, file_only } => {
            match crate::indexview::probe_index_link_target_with(
                folders,
                library_root.as_deref(),
                path,
                *file_only,
                allow_fast,
            ) {
                TargetProbe::Found { is_dir, .. } => (Some(true), is_dir),
                TargetProbe::Missing => (Some(false), false),
                TargetProbe::Ambiguous | TargetProbe::Unreadable => (None, false),
            }
        }
    }
}

/// Newest observation generations seen for a `(path, rule)` pair, split by
/// observed outcome so disagreeing or fresher observations trigger a one-shot
/// reconciliation without spurious repeats (#T368).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TargetExpect {
    pub true_gen: u64,
    pub false_gen: u64,
    pub ambiguous_gen: u64,
}

impl TargetExpect {
    pub fn observe(&mut self, exists: Option<bool>, obs_gen: u64) {
        let slot = match exists {
            Some(true) => &mut self.true_gen,
            Some(false) => &mut self.false_gen,
            None => &mut self.ambiguous_gen,
        };
        *slot = (*slot).max(obs_gen.max(1));
    }

    fn disagreeing_generation(self, now: Option<bool>) -> u64 {
        match now {
            Some(true) => self.false_gen.max(self.ambiguous_gen),
            Some(false) => self.true_gen.max(self.ambiguous_gen),
            None => self.true_gen.max(self.false_gen),
        }
    }

    #[cfg(test)]
    pub fn from_obs(exists: bool, obs_gen: u64) -> Self {
        let mut out = Self::default();
        out.observe(Some(exists), obs_gen);
        out
    }
}

/// Shared target set and keys removed since the worker's last tick so the
/// poller forgets dropped baselines without cloning the full map each round.
struct TargetPollState {
    wanted: BTreeMap<(PathBuf, TargetRule), TargetExpect>,
    removed: HashSet<(PathBuf, TargetRule)>,
}

/// The paths no watched folder reports, keyed by `(path, rule)` with their
/// callers' latest observation generations; a thread polls up to `MAX_TARGETS`
/// distinct paths per round every `POLL`, rotating through all of them.
struct TargetPoll {
    state: Arc<Mutex<TargetPollState>>,
    stop: Arc<Stop>,
}

impl Drop for TargetPoll {
    fn drop(&mut self) {
        self.stop.signal();
    }
}

struct DirWatch {
    key: (PathBuf, bool),
    stop: Arc<Stop>,
    start: Arc<WatchStart>,
}

/// A thread existing does not mean that it has armed its first read.
/// Bound the overlap with target polling even on a hung network share.
pub(crate) struct WatchStart {
    ready: Mutex<bool>,
    changed: std::sync::Condvar,
    deadline: Instant,
    /// The folder is compared with its last look, which skips hidden folders.
    compared: AtomicBool,
}

impl WatchStart {
    fn new() -> Self {
        Self {
            ready: Mutex::new(false),
            changed: std::sync::Condvar::new(),
            deadline: Instant::now() + POLL * 2,
            compared: AtomicBool::new(false),
        }
    }

    /// True the first time when it comes after the deadline: target polling has stopped by then, so
    /// a change made since went unseen and the caller asks for a rescan.
    fn signal(&self) -> bool {
        let first = !std::mem::replace(&mut *self.ready.lock().unwrap(), true);
        self.changed.notify_all();
        first && Instant::now() >= self.deadline
    }

    pub(crate) fn wait(&self) {
        let ready = self.ready.lock().unwrap();
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        drop(self.changed.wait_timeout_while(ready, remaining, |done| !*done).unwrap());
    }
}

impl Drop for DirWatch {
    fn drop(&mut self) {
        self.stop.signal();
        self.start.signal();
    }
}

impl Watcher {
    pub fn new() -> (Watcher, Inbox) {
        let (tx, rx) = mpsc::channel();
        let inbox = Inbox::default();
        let out = inbox.clone();
        let _ = std::thread::Builder::new().name("marklore-watch".into()).spawn(move || collect(rx, out));
        (Watcher { tx: Some(tx), dirs: Vec::new(), targets: None }, inbox)
    }

    /// Looks every `POLL` at these paths, which no watched folder reports
    /// (link targets outside them, or in hidden/symlinked folders a watched
    /// folder skips), using each caller's exact status rule: one that comes,
    /// goes, changes file/folder kind, or disagrees with a fresh check is
    /// reported (#T358, #T368). All registered targets are kept; each round
    /// polls at most `MAX_TARGETS` distinct paths in rotation.
    /// Returns deduplicated paths that were previously polled and dropped from `wanted`.
    pub fn poll_targets(&mut self, wanted: BTreeMap<(PathBuf, TargetRule), TargetExpect>) -> Vec<PathBuf> {
        if let Some(poll) = &self.targets {
            let mut state = poll.state.lock().unwrap();
            let mut dropped = Vec::new();
            let mut removed = Vec::new();
            for k in state.wanted.keys() {
                if !wanted.contains_key(k) {
                    if dropped.last() != Some(&k.0) {
                        dropped.push(k.0.clone());
                    }
                    removed.push(k.clone());
                }
            }
            if wanted.is_empty() {
                drop(state);
                self.targets = None;
            } else {
                state.removed.retain(|k| !wanted.contains_key(k));
                state.removed.extend(removed);
                state.wanted = wanted;
            }
            return dropped;
        }
        if wanted.is_empty() {
            return Vec::new();
        }
        let Some(tx) = self.tx.clone() else { return Vec::new() };
        let shared = Arc::new(Mutex::new(TargetPollState { wanted, removed: HashSet::new() }));
        let stop = Stop::new();
        let (thread_state, thread_stop) = (shared.clone(), stop.clone());
        let spawned = std::thread::Builder::new()
            .name("marklore-watch-targets".into())
            .spawn(move || poll_targets(&thread_state, &tx, &thread_stop));
        if spawned.is_ok() {
            self.targets = Some(TargetPoll { state: shared, stop });
        }
        Vec::new()
    }

    #[cfg(test)]
    pub(crate) fn polled_targets(&self) -> Vec<PathBuf> {
        let Some(t) = self.targets.as_ref() else { return Vec::new() };
        let mut out = Vec::new();
        for (p, _) in t.state.lock().unwrap().wanted.keys() {
            if out.last() != Some(p) {
                out.push(p.clone());
            }
        }
        out
    }

    /// Watches exactly these folders (`true`: with everything below them);
    /// folders no longer wanted are let go.
    pub fn follow(&mut self, wanted: &BTreeSet<(PathBuf, bool)>) {
        self.dirs.retain(|d| wanted.contains(&d.key));
        let Some(tx) = self.tx.clone() else { return };
        for key in wanted {
            if self.dirs.iter().any(|d| &d.key == key) {
                continue;
            }
            let stop = Stop::new();
            let (dir, recursive) = key.clone();
            let (tx, thread_stop) = (tx.clone(), stop.clone());
            let start = Arc::new(WatchStart::new());
            let thread_start = start.clone();
            let spawned = std::thread::Builder::new()
                .name("marklore-watch-dir".into())
                .spawn(move || watch_dir(dir, recursive, tx, thread_stop, &thread_start));
            if spawned.is_ok() {
                self.dirs.push(DirWatch { key: key.clone(), stop, start });
            }
        }
    }

    pub(crate) fn poll_coverage(&self) -> (BTreeSet<(PathBuf, bool)>, Vec<Arc<WatchStart>>) {
        let mut covered = BTreeSet::new();
        let mut pending = Vec::new();
        for dir in &self.dirs {
            if *dir.start.ready.lock().unwrap() || Instant::now() >= dir.start.deadline {
                covered.insert(dir.key.clone());
            } else {
                pending.push(dir.start.clone());
            }
        }
        (covered, pending)
    }

    /// Whether every watched folder also reports what changes in hidden and
    /// software folders: only the system's own reports do, not a comparison
    /// with the last look (some shares, a folder that went away).
    pub(crate) fn reports_hidden(&self) -> bool {
        cfg!(windows) && !self.dirs.iter().any(|d| d.start.compared.load(Ordering::Relaxed))
    }

    #[cfg(any(feature = "shot", test))]
    pub fn watched(&self) -> Vec<(PathBuf, bool)> {
        self.dirs.iter().map(|d| d.key.clone()).collect()
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.dirs.clear();
        self.targets = None;
        self.tx = None;
    }
}

fn poll_targets(shared: &Mutex<TargetPollState>, tx: &mpsc::Sender<Raw>, stop: &Stop) {
    let mut known = HashMap::new();
    let mut cursor = None;
    while !stop.wait(POLL) {
        let (round, removed) = {
            let mut state = shared.lock().unwrap();
            let removed = std::mem::take(&mut state.removed);
            let round = next_target_round(&state.wanted, &mut cursor, MAX_TARGETS);
            (round, removed)
        };
        for key in removed {
            known.remove(&key);
        }
        let mut folders = marklore_core::treeops::Listings::default();
        for c in sample_target_entries(&mut known, round.iter().map(|(k, e)| (k, *e)), |p, rule, seen_ambiguous| {
            sample_target_in(&mut folders, p, rule, seen_ambiguous)
        }) {
            if tx.send(Raw::Change(c)).is_err() {
                return;
            }
        }
    }
}

/// Selects up to `limit` distinct paths from `wanted` starting strictly after
/// `cursor` (wrapping around to the start if fewer than `limit` paths remain),
/// keeping every `TargetRule` attached to each selected path. Advances `cursor`
/// to the last selected path so repeated calls visit every target in turn.
pub fn next_target_round(
    wanted: &BTreeMap<(PathBuf, TargetRule), TargetExpect>,
    cursor: &mut Option<PathBuf>,
    limit: usize,
) -> Vec<((PathBuf, TargetRule), TargetExpect)> {
    if wanted.is_empty() || limit == 0 {
        if wanted.is_empty() {
            *cursor = None;
        }
        return Vec::new();
    }
    let mut out: Vec<((PathBuf, TargetRule), TargetExpect)> = Vec::new();
    let mut paths_taken = 0usize;
    let prev = cursor.take();
    let after = prev.iter().flat_map(|p| {
        wanted.range((p.clone(), TargetRule::Badge)..).skip_while(move |(k, _)| k.0 == *p)
    });
    let from_start = wanted.iter().take_while(|(k, _)| prev.as_ref().is_none_or(|p| k.0 <= *p));
    for (k, v) in after.chain(from_start) {
        if out.last().is_none_or(|(last, _)| last.0 != k.0) {
            if paths_taken == limit {
                break;
            }
            paths_taken += 1;
        }
        out.push((k.clone(), *v));
    }
    *cursor = out.last().map(|(k, _)| k.0.clone());
    out
}

fn sample_target_entries<'a>(
    known: &mut HashMap<(PathBuf, TargetRule), (TargetSample, u64)>,
    entries: impl IntoIterator<Item = (&'a (PathBuf, TargetRule), TargetExpect)>,
    mut sample: impl FnMut(&Path, &TargetRule, bool) -> TargetSample,
) -> Vec<Change> {
    let mut out: Vec<Change> = Vec::new();
    for (key, expect) in entries {
        let seen_ambiguous = expect.ambiguous_gen > 0 || known.get(key).is_some_and(|(prev, _)| prev.0.is_none());
        let now = sample(&key.0, &key.1, seen_ambiguous);
        let stale_gen = expect.disagreeing_generation(now.0);
        let changed = match known.get_mut(key) {
            None => {
                known.insert(key.clone(), (now, stale_gen));
                stale_gen != 0
            }
            Some((prev_now, reconciled_gen)) => {
                if now != *prev_now {
                    *prev_now = now;
                    *reconciled_gen = stale_gen;
                    true
                } else if stale_gen > *reconciled_gen {
                    *reconciled_gen = stale_gen;
                    true
                } else {
                    false
                }
            }
        };
        if changed {
            let change = Change {
                path: key.0.clone(),
                action: if now.0 == Some(true) { Action::Added } else { Action::Removed },
            };
            if out.last() != Some(&change) {
                out.push(change);
            }
        }
    }
    out
}

/// What changed among the polled paths: each `(path, rule)` is compared with
/// its last sampled `(exists, is_dir)` and reconciled against any newer
/// disagreeing observation generation so a change before the first look, a
/// file/directory/link replacement, or a fresh check (even with an unchanged
/// combined expectation) is reported once (#T358, #T368). Entries no longer
/// wanted are forgotten.
#[cfg(test)]
pub fn target_changes(
    known: &mut HashMap<(PathBuf, TargetRule), (TargetSample, u64)>,
    wanted: &BTreeMap<(PathBuf, TargetRule), TargetExpect>,
    sample: impl Fn(&Path, &TargetRule) -> TargetSample,
) -> Vec<Change> {
    known.retain(|k, _| wanted.contains_key(k));
    sample_target_entries(known, wanted.iter().map(|(k, &e)| (k, e)), |p, r, _| sample(p, r))
}

/// Polls one bounded round of up to `limit` distinct paths from `wanted`,
/// advancing `cursor` so repeated calls visit every target in turn.
#[cfg(test)]
pub fn target_changes_round(
    known: &mut HashMap<(PathBuf, TargetRule), (TargetSample, u64)>,
    wanted: &BTreeMap<(PathBuf, TargetRule), TargetExpect>,
    cursor: &mut Option<PathBuf>,
    limit: usize,
    sample: impl Fn(&Path, &TargetRule) -> TargetSample,
) -> Vec<Change> {
    let round = next_target_round(wanted, cursor, limit);
    sample_target_entries(known, round.iter().map(|(k, e)| (k, *e)), |p, r, _| sample(p, r))
}

fn collect(rx: mpsc::Receiver<Raw>, inbox: Inbox) {
    let mut co = Coalescer::new(QUIET, MAX_WAIT);
    loop {
        let msg = match co.deadline() {
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
            Some(due) => {
                let now = Instant::now();
                if due <= now {
                    None
                } else {
                    match rx.recv_timeout(due - now) {
                        Ok(m) => Some(m),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            }
        };
        match msg {
            Some(Raw::Change(c)) => co.push_change(c, Instant::now()),
            #[cfg(windows)]
            Some(Raw::Events(cs, rs)) => co.push_events(cs, rs, Instant::now()),
            #[cfg(windows)]
            Some(Raw::Rescan) => co.push_rescan(Instant::now()),
            Some(Raw::Recheck) => co.push_recheck(Instant::now()),
            None => {
                if let Some(b) = co.take() {
                    inbox.push(b);
                }
            }
        }
    }
    if let Some(b) = co.take() {
        inbox.push(b);
    }
    inbox.close();
}

fn watch_dir(dir: PathBuf, recursive: bool, tx: mpsc::Sender<Raw>, stop: Arc<Stop>, start: &WatchStart) {
    #[cfg(windows)]
    if win::watch(&dir, recursive, &tx, &stop, start) {
        return;
    }
    #[cfg(windows)]
    crate::log(&format!("watch: {} is polled every {} ms", dir.display(), POLL.as_millis()));
    poll_dir(&dir, recursive, &tx, &stop, start);
}

/// Every `POLL`, the folder's entries compared with the last look.
fn poll_dir(dir: &Path, recursive: bool, tx: &mpsc::Sender<Raw>, stop: &Stop, start: &WatchStart) {
    start.compared.store(true, Ordering::Relaxed);
    // Watched by the system until now: the window took hidden folders as reported.
    let took_over = *start.ready.lock().unwrap() && !stop.wait(Duration::ZERO);
    let mut before = snapshot(dir, recursive);
    if start.signal() || took_over {
        let _ = tx.send(Raw::Recheck);
    }
    while !stop.wait(POLL) {
        let now = snapshot(dir, recursive);
        for c in diff(&before, &now) {
            if tx.send(Raw::Change(c)).is_err() {
                return;
            }
        }
        before = now;
    }
}

/// An entry's modified time, size and whether it is a folder.
pub type Stamp = (Option<SystemTime>, u64, bool);

/// The entries in `dir` (and below it), skipping what the library walk
/// skips (hidden folders, `node_modules`, environments' caches).
pub fn snapshot(dir: &Path, recursive: bool) -> HashMap<PathBuf, Stamp> {
    let mut out = HashMap::new();
    let mut queue = VecDeque::from([dir.to_path_buf()]);
    while let Some(folder) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&folder) else { continue };
        for e in rd.flatten() {
            if out.len() >= 50_000 {
                return out;
            }
            let name = e.file_name();
            if marklore_core::backlinks::skipped_name(&name.to_string_lossy()) {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            let path = e.path();
            let is_dir = meta.is_dir();
            if is_dir && recursive && !meta.file_type().is_symlink() {
                queue.push_back(path.clone());
            }
            out.insert(path, (meta.modified().ok(), if is_dir { 0 } else { meta.len() }, is_dir));
        }
    }
    out
}

/// What changed between two looks at a folder.
pub fn diff(before: &HashMap<PathBuf, Stamp>, now: &HashMap<PathBuf, Stamp>) -> Vec<Change> {
    let mut out = Vec::new();
    let mut gone: Vec<&PathBuf> = before.keys().filter(|p| !now.contains_key(*p)).collect();
    gone.sort();
    out.extend(gone.into_iter().map(|p| Change { path: p.clone(), action: Action::Removed }));
    let mut seen: Vec<(&PathBuf, &Stamp)> = now.iter().collect();
    seen.sort_by(|a, b| a.0.cmp(b.0));
    for (p, s) in seen {
        match before.get(p) {
            None => out.push(Change { path: p.clone(), action: Action::Added }),
            // A folder's own time changes with its entries: those are reported.
            Some(old) if old != s && !s.2 => out.push(Change { path: p.clone(), action: Action::Modified }),
            _ => {}
        }
    }
    out
}

/// A stop signal a watching thread waits on. Polling threads wait on the
/// condition variable on every platform so a failed Windows event never causes
/// a spin loop (#T368); `ReadDirectoryChangesW` also wakes from `event`.
struct Stop {
    flag: (Mutex<bool>, std::sync::Condvar),
    #[cfg(windows)]
    event: win::Handle,
}

impl Stop {
    fn new() -> Arc<Stop> {
        Arc::new(Stop {
            flag: (Mutex::new(false), std::sync::Condvar::new()),
            #[cfg(windows)]
            event: win::event(),
        })
    }

    fn signal(&self) {
        *self.flag.0.lock().unwrap() = true;
        self.flag.1.notify_all();
        #[cfg(windows)]
        if self.event != 0 {
            win::set(self.event);
        }
    }

    /// Waits up to `d`; whether the stop came.
    fn wait(&self, d: Duration) -> bool {
        let g = self.flag.0.lock().unwrap();
        let (g, _) = self.flag.1.wait_timeout_while(g, d, |stopped| !*stopped).unwrap();
        *g
    }
}

#[cfg(windows)]
impl Drop for Stop {
    fn drop(&mut self) {
        win::close(self.event);
    }
}

/// `ReadDirectoryChangesW` with overlapped I/O, so a stop can end the wait.
#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;
    use std::sync::mpsc;

    use super::{Action, Change, Raw, Stop};

    pub type Handle = isize;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: Handle,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(name: *const u16, access: u32, share: u32, security: *const c_void, disposition: u32, flags: u32, template: Handle) -> Handle;
        fn ReadDirectoryChangesW(dir: Handle, buffer: *mut c_void, length: u32, subtree: i32, filter: u32, returned: *mut u32, overlapped: *mut Overlapped, routine: *const c_void) -> i32;
        fn GetOverlappedResult(file: Handle, overlapped: *const Overlapped, transferred: *mut u32, wait: i32) -> i32;
        fn CancelIoEx(file: Handle, overlapped: *const Overlapped) -> i32;
        fn CreateEventW(security: *const c_void, manual: i32, initial: i32, name: *const u16) -> Handle;
        fn SetEvent(event: Handle) -> i32;
        fn WaitForMultipleObjects(count: u32, handles: *const Handle, all: i32, ms: u32) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetLastError() -> u32;
    }

    const FILE_LIST_DIRECTORY: u32 = 1;
    const SHARE_ALL: u32 = 1 | 2 | 4;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const INVALID: Handle = -1;
    // File and folder names, sizes and write times.
    const FILTER: u32 = 0x1 | 0x2 | 0x8 | 0x10;
    const WAIT_OBJECT_0: u32 = 0;
    const INFINITE: u32 = u32::MAX;
    const ERROR_NOTIFY_ENUM_DIR: u32 = 1022;
    const BUFFER: usize = 64 * 1024;

    pub fn event() -> Handle {
        // SAFETY: Null security and name pointers create an unnamed manual-reset event, returning a handle or 0.
        unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) }
    }

    pub fn set(h: Handle) {
        // SAFETY: Called only with a live event handle from `event()` before `Stop::drop` closes it.
        unsafe { SetEvent(h) };
    }

    pub fn close(h: Handle) {
        if h != 0 && h != INVALID {
            // SAFETY: `h` is a non-null, non-`INVALID` handle owned by the caller and not used after.
            unsafe { CloseHandle(h) };
        }
    }

    /// Watches until stopped (`true`), or `false` when the folder cannot be
    /// watched this way (the caller then polls it).
    pub fn watch(dir: &Path, recursive: bool, tx: &mpsc::Sender<Raw>, stop: &Stop, start: &super::WatchStart) -> bool {
        if stop.event == 0 {
            return false;
        }
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string outliving the call; security pointer is null.
        let h = unsafe {
            CreateFileW(wide.as_ptr(), FILE_LIST_DIRECTORY, SHARE_ALL, std::ptr::null(), OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED, 0)
        };
        if h == INVALID || h == 0 {
            return false;
        }
        let ev = event();
        if ev == 0 {
            // SAFETY: `h` is an open directory handle from `CreateFileW`, closed once on this error path.
            unsafe { CloseHandle(h) };
            return false;
        }
        // u32s: the records are 4-byte aligned.
        let mut buf = vec![0u32; BUFFER / 4];
        let mut stopped = false;
        let mut pending_from = None;
        let mut first = true;
        loop {
            let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: ev };
            // SAFETY: `h` is an open overlapped directory handle; `buf` is 4-byte aligned (`Vec<u32>`)
            // of `BUFFER` bytes; `ov` and `buf` outlive the I/O because every exit awaits or cancels it.
            let ok = unsafe {
                ReadDirectoryChangesW(h, buf.as_mut_ptr().cast(), BUFFER as u32, recursive as i32, FILTER,
                    std::ptr::null_mut(), &mut ov, std::ptr::null())
            };
            if ok == 0 {
                break;
            }
            if first {
                if start.signal() {
                    let _ = tx.send(Raw::Recheck);
                }
                first = false;
            }
            let handles = [ev, stop.event];
            // SAFETY: `handles` holds two live event handles (`ev` and `stop.event`) valid for the wait.
            let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
            let mut n: u32 = 0;
            if r != WAIT_OBJECT_0 {
                // SAFETY: Cancels pending I/O on `h` and blocks until the kernel finishes with `buf` and `ov`.
                unsafe {
                    CancelIoEx(h, &ov);
                    GetOverlappedResult(h, &ov, &mut n, 1);
                }
                stopped = true;
                break;
            }
            // SAFETY: `ev` was signaled by `WaitForMultipleObjects`, so I/O on `h`/`ov` is complete; `&mut n` is valid.
            if unsafe { GetOverlappedResult(h, &ov, &mut n, 0) } == 0 {
                // SAFETY: Called immediately after `GetOverlappedResult` returned 0 with no intervening call or `Drop`.
                let e = unsafe { GetLastError() };
                pending_from = None;
                if e == ERROR_NOTIFY_ENUM_DIR {
                    let _ = tx.send(Raw::Rescan);
                    continue;
                }
                // The folder itself went away or became unreadable.
                let _ = tx.send(Raw::Rescan);
                break;
            }
            if n == 0 {
                pending_from = None;
                // Too many changes for the buffer: they are lost.
                if tx.send(Raw::Rescan).is_err() {
                    break;
                }
                continue;
            }
            // SAFETY: `GetOverlappedResult` succeeded and wrote `n <= BUFFER` (`buf.len() * 4`) bytes into `buf`;
            // `buf` stays live and unmutated while `bytes` is borrowed.
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
            let (changes, renames) = super::pair_watcher_renames(parse(dir, bytes), &mut pending_from);
            if tx.send(Raw::Events(changes, renames)).is_err() {
                stopped = true;
                break;
            }
        }
        close(ev);
        // SAFETY: All overlapped I/O on `h` has finished or been cancelled and awaited; closed once before return.
        unsafe { CloseHandle(h) };
        // A folder that cannot be watched (some shares), or went away, is
        // polled from now on.
        stopped
    }

    /// `FILE_NOTIFY_INFORMATION` records.
    fn parse(dir: &Path, bytes: &[u8]) -> Vec<Change> {
        let mut out = Vec::new();
        let mut off = 0usize;
        while off + 12 <= bytes.len() {
            let word = |at: usize| u32::from_ne_bytes(bytes[off + at..off + at + 4].try_into().unwrap());
            let (next, action, len) = (word(0) as usize, word(4), word(8) as usize);
            let end = (off + 12 + len).min(bytes.len());
            let name: Vec<u16> = bytes[off + 12..end].chunks_exact(2).map(|c| u16::from_ne_bytes([c[0], c[1]])).collect();
            let action = match action {
                1 => Some(Action::Added),
                2 => Some(Action::Removed),
                3 => Some(Action::Modified),
                4 => Some(Action::RenamedFrom),
                5 => Some(Action::RenamedTo),
                _ => None,
            };
            if let Some(action) = action {
                out.push(Change { path: dir.join(std::ffi::OsString::from_wide(&name)), action });
            }
            if next == 0 {
                break;
            }
            off += next;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(p: &str, action: Action) -> Change {
        Change { path: PathBuf::from(p), action }
    }

    #[test]
    fn coalescer_waits_for_quiet_and_caps_the_wait() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut co = Coalescer::new(ms(200), ms(1000));
        assert_eq!(co.deadline(), None);
        assert_eq!(co.take(), None);
        co.push_change(ch("a.md", Action::Modified), t0);
        assert_eq!(co.deadline(), Some(t0 + ms(200)));
        // Each change pushes the batch back, up to the cap.
        co.push_change(ch("b.md", Action::Added), t0 + ms(150));
        assert_eq!(co.deadline(), Some(t0 + ms(350)));
        co.push_change(ch("c.md", Action::Added), t0 + ms(900));
        assert_eq!(co.deadline(), Some(t0 + ms(1000)));
        let b = co.take().unwrap();
        assert_eq!(b.changes.len(), 3);
        assert!(!b.rescan);
        assert_eq!(co.deadline(), None);
    }

    #[test]
    fn a_late_folder_keeps_the_renames_of_the_others() {
        let t0 = Instant::now();
        let mut co = Coalescer::new(QUIET, MAX_WAIT);
        let pair = |n: &str| (PathBuf::from(format!("{n}.md")), PathBuf::from(format!("{n}2.md")));
        co.push_events(vec![ch("a.md", Action::RenamedFrom)], vec![pair("a")], t0);
        co.push_recheck(t0);
        co.push_events(vec![ch("b.md", Action::RenamedFrom)], vec![pair("b")], t0);
        let b = co.take().unwrap();
        assert!(b.rescan);
        assert_eq!(b.renames, [pair("a"), pair("b")]);
        assert_eq!(b.changes.len(), 2);
        // Lost changes still drop the partial story.
        co.push_events(vec![ch("a.md", Action::RenamedFrom)], vec![pair("a")], t0);
        co.push_recheck(t0);
        co.push_rescan(t0);
        co.push_events(vec![ch("b.md", Action::RenamedFrom)], vec![pair("b")], t0);
        let b = co.take().unwrap();
        assert!(b.rescan && b.renames.is_empty() && b.changes.is_empty());
    }

    #[test]
    fn coalescer_drops_repeats_and_overflows_to_a_rescan() {
        let t0 = Instant::now();
        let mut co = Coalescer::new(QUIET, MAX_WAIT);
        for _ in 0..3 {
            co.push_change(ch("a.md", Action::Modified), t0);
        }
        co.push_change(ch("a.md", Action::Removed), t0);
        co.push_change(ch("a.md", Action::Modified), t0);
        assert_eq!(co.take().unwrap().changes.len(), 3);
        for i in 0..MAX_CHANGES + 1 {
            co.push_change(ch(&format!("{i}.md"), Action::Added), t0);
        }
        let b = co.take().unwrap();
        assert!(b.rescan && b.changes.is_empty());
        co.push_rescan(t0);
        co.push_change(ch("x.md", Action::Added), t0);
        let b = co.take().unwrap();
        assert!(b.rescan && b.changes.is_empty());
    }

    #[test]
    fn diff_reports_added_removed_and_modified_files() {
        let t = SystemTime::UNIX_EPOCH;
        let later = t + Duration::from_secs(5);
        let before = HashMap::from([
            (PathBuf::from("/l/a.md"), (Some(t), 10, false)),
            (PathBuf::from("/l/gone.md"), (Some(t), 3, false)),
            (PathBuf::from("/l/sub"), (Some(t), 0, true)),
        ]);
        let now = HashMap::from([
            (PathBuf::from("/l/a.md"), (Some(later), 12, false)),
            (PathBuf::from("/l/new.md"), (Some(t), 1, false)),
            (PathBuf::from("/l/sub"), (Some(later), 0, true)),
        ]);
        assert_eq!(
            diff(&before, &now),
            vec![ch("/l/gone.md", Action::Removed), ch("/l/a.md", Action::Modified), ch("/l/new.md", Action::Added)]
        );
        assert!(diff(&now, &now).is_empty());
    }

    #[test]
    fn polling_snapshot_skips_hidden_and_software_folders() {
        let dir = std::env::temp_dir().join(format!("marklore-watch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        std::fs::write(dir.join("a.md"), "a").unwrap();
        std::fs::write(dir.join("sub/b.md"), "b").unwrap();
        std::fs::write(dir.join(".git/c"), "c").unwrap();
        std::fs::write(dir.join(".marklore-1-1.tmp"), "t").unwrap();
        let deep = snapshot(&dir, true);
        assert!(deep.contains_key(&dir.join("a.md")) && deep.contains_key(&dir.join("sub").join("b.md")));
        assert_eq!(deep.len(), 3, "{deep:?}");
        let flat = snapshot(&dir, false);
        assert_eq!(flat.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn target_polling_overlaps_watch_start_until_ready_or_timeout() {
        let key = (PathBuf::from("outside"), false);
        let target = key.0.join("note.md");
        let start = Arc::new(WatchStart::new());
        let (mut watcher, _inbox) = Watcher::new();
        let update = |w: &mut Watcher| {
            let (covered, _) = w.poll_coverage();
            w.poll_targets(crate::extsync::uncovered_targets(
                &covered, true, std::iter::once((target.as_path(), TargetRule::Badge, Some(false), 1, false)),
            ))
        };
        assert!(update(&mut watcher).is_empty());
        watcher.dirs.push(DirWatch { key, stop: Stop::new(), start: start.clone() });
        assert!(update(&mut watcher).is_empty());
        assert_eq!(watcher.polled_targets(), vec![target.clone()]);
        let wanted = watcher.targets.as_ref().unwrap().state.lock().unwrap().wanted.clone();
        let changes = target_changes(&mut HashMap::new(), &wanted, |_, _| (Some(true), false));
        assert_eq!(changes, vec![Change { path: target.clone(), action: Action::Added }]);
        start.signal();
        assert_eq!(update(&mut watcher), vec![target.clone()]);
        assert!(watcher.polled_targets().is_empty());
        watcher.dirs[0].start = Arc::new(WatchStart { deadline: Instant::now(), ..WatchStart::new() });
        assert!(watcher.poll_coverage().1.is_empty());
        assert!(update(&mut watcher).is_empty());
        assert!(watcher.polled_targets().is_empty());
    }

    #[test]
    fn a_folder_armed_after_the_deadline_asks_for_a_rescan_once() {
        let on_time = WatchStart::new();
        assert!(!on_time.signal());
        let late = WatchStart { deadline: Instant::now(), ..WatchStart::new() };
        assert!(late.signal());
        assert!(!late.signal());

        let (tx, rx) = mpsc::channel();
        let stop = Stop::new();
        stop.signal();
        let late = WatchStart { deadline: Instant::now(), ..WatchStart::new() };
        poll_dir(Path::new("no-such-folder"), false, &tx, &stop, &late);
        assert!(matches!(rx.try_recv(), Ok(Raw::Recheck)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_folder_that_falls_back_to_comparing_no_longer_reports_hidden_entries() {
        let (mut watcher, _inbox) = Watcher::new();
        let start = Arc::new(WatchStart::new());
        let stop = Stop::new();
        watcher.dirs.push(DirWatch {
            key: (PathBuf::from("no-such-folder"), true),
            stop: stop.clone(),
            start: start.clone(),
        });
        assert!(!start.signal());
        assert_eq!(watcher.reports_hidden(), cfg!(windows));
        let (tx, rx) = mpsc::channel();
        let comparing = {
            let (start, stop) = (start.clone(), stop.clone());
            std::thread::spawn(move || poll_dir(Path::new("no-such-folder"), true, &tx, &stop, &start))
        };
        // The window is asked to work out again what it has to look at itself.
        assert!(matches!(rx.recv_timeout(Duration::from_secs(10)), Ok(Raw::Recheck)));
        assert!(!watcher.reports_hidden());
        stop.signal();
        comparing.join().unwrap();
    }

    #[test]
    fn a_watched_folder_reports_a_write_in_one_batch() {
        let dir = std::env::temp_dir().join(format!("marklore-watch-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (mut w, inbox) = Watcher::new();
        w.follow(&BTreeSet::from([(dir.clone(), true)]));
        assert_eq!(w.watched(), vec![(dir.clone(), true)]);
        // Polling (other systems) needs one look before a change counts.
        std::thread::sleep(if cfg!(windows) { Duration::from_millis(100) } else { POLL / 2 });
        std::fs::write(dir.join("n.md"), "x").unwrap();
        let start = Instant::now();
        let got = loop {
            if let Some(b) = inbox.0.lock().unwrap().queue.pop_front() {
                break Some(b);
            }
            if start.elapsed() > POLL * 3 {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let b = got.expect("no batch");
        assert!(b.rescan || b.changes.iter().any(|c| c.path == dir.join("n.md")), "{b:?}");
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_polled_target_reports_coming_and_going() {
        // Review folders6 #3 (#T358): a link target no watched folder
        // reports. One created between its check and the first look is
        // reported too.
        let dir = std::env::temp_dir().join(format!("marklore-watch-targets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".drafts")).unwrap();
        let (a, b) = (dir.join(".drafts").join("a.md"), dir.join("b.md"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let mut known = HashMap::new();
        let wanted = BTreeMap::from([
            ((a.clone(), TargetRule::Badge), TargetExpect::from_obs(false, 1)),
            ((b.clone(), TargetRule::Badge), TargetExpect::from_obs(true, 1)),
        ]);
        assert_eq!(target_changes(&mut known, &wanted, sample_target), vec![ch(a.to_str().unwrap(), Action::Added)]);
        assert!(target_changes(&mut known, &wanted, sample_target).is_empty());
        std::fs::remove_file(&b).unwrap();
        // Still asked for as it was checked: compared with the last look.
        assert_eq!(target_changes(&mut known, &wanted, sample_target), vec![ch(b.to_str().unwrap(), Action::Removed)]);
        let only_a = BTreeMap::from([((a.clone(), TargetRule::Badge), TargetExpect::from_obs(true, 2))]);
        assert!(target_changes(&mut known, &only_a, sample_target).is_empty());
        assert_eq!(known.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polled_targets_are_bounded_and_reach_the_window() {
        let dir = std::env::temp_dir().join(format!("marklore-watch-poll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (mut w, inbox) = Watcher::new();
        let many: BTreeMap<(PathBuf, TargetRule), TargetExpect> = (0..MAX_TARGETS + 10)
            .map(|i| ((dir.join(format!("m{i:04}.md")), TargetRule::Badge), TargetExpect::from_obs(false, 1)))
            .collect();
        w.poll_targets(many);
        assert_eq!(w.polled_targets().len(), MAX_TARGETS + 10);
        let mut cursor = None;
        let round = next_target_round(&w.targets.as_ref().unwrap().state.lock().unwrap().wanted, &mut cursor, MAX_TARGETS);
        assert_eq!(round.len(), MAX_TARGETS);
        let x = dir.join("x.md");
        w.poll_targets(BTreeMap::from([((x.clone(), TargetRule::Badge), TargetExpect::from_obs(false, 1))]));
        assert_eq!(w.polled_targets(), vec![x.clone()]);
        std::fs::write(&x, "x").unwrap();
        let start = Instant::now();
        let got = loop {
            if let Some(b) = inbox.0.lock().unwrap().queue.pop_front() {
                break Some(b);
            }
            if start.elapsed() > POLL * 3 {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let b = got.expect("no batch");
        assert!(b.changes.contains(&Change { path: x.clone(), action: Action::Added }), "{b:?}");
        let stop_weak = Arc::downgrade(&w.targets.as_ref().unwrap().stop);
        w.poll_targets(BTreeMap::new());
        assert!(w.polled_targets().is_empty());
        let wait_stop = Instant::now();
        while stop_weak.strong_count() > 0 && wait_stop.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(stop_weak.strong_count(), 0, "target poll worker thread should exit after empty registration");
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_badge_and_index_targets_each_use_one_poll_slot() {
        let mut wanted = BTreeMap::new();
        let index_rule = TargetRule::IndexLink { library_root: None, file_only: true };
        for i in 0..130 {
            let path = PathBuf::from(format!("target-{i:03}.md"));
            wanted.insert((path.clone(), TargetRule::Badge), TargetExpect::from_obs(false, 1));
            wanted.insert((path, index_rule.clone()), TargetExpect::from_obs(false, 2));
        }

        let (mut w, _inbox) = Watcher::new();
        w.poll_targets(wanted.clone());
        assert_eq!(w.polled_targets().len(), 130);
        assert_eq!(w.targets.as_ref().unwrap().state.lock().unwrap().wanted, wanted);

        // Over the cap: all distinct paths stay registered, and each round polls MAX_TARGETS distinct paths with every rule of each.
        let mut over_cap = BTreeMap::new();
        for i in 0..MAX_TARGETS + 5 {
            let path = PathBuf::from(format!("over-{i:04}.md"));
            over_cap.insert((path.clone(), TargetRule::Badge), TargetExpect::from_obs(false, 1));
            over_cap.insert((path, index_rule.clone()), TargetExpect::from_obs(false, 2));
        }
        w.poll_targets(over_cap);
        assert_eq!(w.polled_targets().len(), MAX_TARGETS + 5);
        assert_eq!(w.targets.as_ref().unwrap().state.lock().unwrap().wanted.len(), (MAX_TARGETS + 5) * 2);
        let mut cursor = None;
        let round = next_target_round(&w.targets.as_ref().unwrap().state.lock().unwrap().wanted, &mut cursor, MAX_TARGETS);
        assert_eq!(round.len(), MAX_TARGETS * 2);
    }

    #[test]
    fn ambiguous_observations_watch_both_possible_resolutions() {
        let path = PathBuf::from("/outside/DUP.md");
        for rule in [TargetRule::Badge, TargetRule::IndexLink { library_root: None, file_only: false }] {
            let mut expect = TargetExpect::default();
            expect.observe(None, next_obs_gen());
            let wanted = BTreeMap::from([((path.clone(), rule), expect)]);
            for (resolved, action) in [(true, Action::Added), (false, Action::Removed)] {
                let mut known = HashMap::new();
                assert!(target_changes(&mut known, &wanted, |_, _| (None, false)).is_empty());
                let sample = |_: &Path, _: &TargetRule| (Some(resolved), false);
                assert_eq!(target_changes(&mut known, &wanted, sample), [Change { path: path.clone(), action }]);
                assert!(target_changes(&mut known, &wanted, sample).is_empty());
            }
        }
    }

    #[test]
    fn fresh_check_reconciles_against_known_baseline() {
        // Review folders7 #2 & folders8 #7 (#T368): poller last saw target present,
        // a second index page checked it during a brief absence, then it returned
        // before the next poll. Fresh missing observations reconcile once even
        // when an inactive tab keeps the same missing expectation.
        let p = PathBuf::from("/outside/x.md");
        let rule = TargetRule::IndexLink { library_root: None, file_only: false };
        let mut known = HashMap::new();
        let present = BTreeMap::from([((p.clone(), rule.clone()), TargetExpect::from_obs(true, 1))]);
        assert!(target_changes(&mut known, &present, |_, _| (Some(true), false)).is_empty());
        let missing1 = BTreeMap::from([((p.clone(), rule.clone()), TargetExpect::from_obs(false, 2))]);
        assert_eq!(
            target_changes(&mut known, &missing1, |_, _| (Some(true), false)),
            vec![Change { path: p.clone(), action: Action::Added }]
        );
        // No spurious repeat once reconciled under the same observation.
        assert!(target_changes(&mut known, &missing1, |_, _| (Some(true), false)).is_empty());
        // Review folders8 #7: an inactive tab retains `(false, gen=2)`, then a
        // second tab observes `(false, gen=3)` during a brief absence while the
        // file returns before the next poll — combined expectation is still
        // `false`-only, yet the newer gen triggers one reconciliation.
        let mut missing_newer = TargetExpect::from_obs(false, 2);
        missing_newer.observe(Some(false), 3);
        let newer_map = BTreeMap::from([((p.clone(), rule.clone()), missing_newer)]);
        assert_eq!(
            target_changes(&mut known, &newer_map, |_, _| (Some(true), false)),
            vec![Change { path: p.clone(), action: Action::Added }]
        );
        // After tab 2 resolves to `(true, gen=4)` while inactive tab 1 keeps
        // `(false, gen=2)`, already-reconciled gen 2 must not re-fire.
        let mut mixed = TargetExpect::from_obs(false, 2);
        mixed.observe(Some(true), 4);
        let mixed_map = BTreeMap::from([((p.clone(), rule), mixed)]);
        assert!(target_changes(&mut known, &mixed_map, |_, _| (Some(true), false)).is_empty());
    }

    #[test]
    fn index_link_outside_library_root_produces_no_synthetic_arrival() {
        // Review folders8 #3 (#T368): an existing file outside a library root
        // legitimately fails `resolve_library_path`, so polling with the shared
        // index-link rule must not emit a synthetic arrival even alongside a
        // tree badge that counts the same path as present.
        let dir = std::env::temp_dir().join(format!("marklore-watch-lib-scope-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let target = outside.join("real.md");
        std::fs::write(&target, "# Real\n").unwrap();

        let probe = crate::indexview::probe_index_link_target_in(
            &mut marklore_core::treeops::Listings::default(),
            Some(&lib),
            &target,
            false,
        );
        assert_eq!(probe, crate::indexview::TargetProbe::Missing, "file outside library root must be rejected by index link check");

        let mut known = HashMap::new();
        let wanted = BTreeMap::from([
            (
                (target.clone(), TargetRule::IndexLink { library_root: Some(lib.clone()), file_only: false }),
                TargetExpect::from_obs(false, 1),
            ),
            ((target.clone(), TargetRule::Badge), TargetExpect::from_obs(true, 1)),
        ]);
        assert!(
            target_changes(&mut known, &wanted, sample_target).is_empty(),
            "rejected out-of-library target must not produce a synthetic arrival"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replacing_a_polled_file_with_a_directory_triggers_a_change() {
        // Review folders7 #5 (#T368): replacing an uncovered SUMMARY.md file
        // with a same-name directory (or symlink) keeps symlink_metadata Ok,
        // but must trigger a recheck via the shared index-link rule.
        let dir = std::env::temp_dir().join(format!("marklore-watch-replace-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("SUMMARY.md");
        std::fs::write(&target, "# Index\n").unwrap();
        let file_rule = TargetRule::IndexLink { library_root: None, file_only: true };
        let mut known = HashMap::new();
        let wanted_file = BTreeMap::from([((target.clone(), file_rule.clone()), TargetExpect::from_obs(true, 1))]);
        assert!(target_changes(&mut known, &wanted_file, sample_target).is_empty());
        std::fs::remove_file(&target).unwrap();
        std::fs::create_dir(&target).unwrap();
        assert_eq!(
            target_changes(&mut known, &wanted_file, sample_target),
            vec![Change { path: target.clone(), action: Action::Removed }]
        );
        // First poll when already replaced by a directory before the first look:
        let mut fresh_known = HashMap::new();
        assert_eq!(
            target_changes(&mut fresh_known, &wanted_file, sample_target),
            vec![Change { path: target.clone(), action: Action::Removed }]
        );
        // Non-file-only link replaced from dir -> symlink also triggers.
        #[cfg(unix)]
        {
            let any_rule = TargetRule::IndexLink { library_root: None, file_only: false };
            let mut any_known = HashMap::new();
            let wanted_any = BTreeMap::from([((target.clone(), any_rule), TargetExpect::from_obs(true, 1))]);
            assert!(target_changes(&mut any_known, &wanted_any, sample_target).is_empty());
            let real = dir.join("real.md");
            std::fs::write(&real, "# Real\n").unwrap();
            std::fs::remove_dir(&target).unwrap();
            std::os::unix::fs::symlink(&real, &target).unwrap();
            assert_eq!(
                target_changes(&mut any_known, &wanted_any, sample_target),
                vec![Change { path: target.clone(), action: Action::Removed }]
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_watchers_pair_renames_within_each_watcher_only() {
        // Review folders8 #1 (#T368): interleaved rename records from two
        // watchers must never cross-pair B.md -> A-new.md.
        let mut pending_a = None;
        let mut pending_b = None;
        let (c1, r1) = pair_watcher_renames(vec![ch("/lib/a.md", Action::RenamedFrom)], &mut pending_a);
        let (c2, r2) = pair_watcher_renames(vec![ch("/lib/b.md", Action::RenamedFrom)], &mut pending_b);
        let (c3, r3) = pair_watcher_renames(vec![ch("/lib/a-new.md", Action::RenamedTo)], &mut pending_a);
        let (c4, r4) = pair_watcher_renames(vec![ch("/lib/b-new.md", Action::RenamedTo)], &mut pending_b);
        let t0 = Instant::now();
        let mut co = Coalescer::new(QUIET, MAX_WAIT);
        for (cs, rs) in [(c1, r1), (c2, r2), (c3, r3), (c4, r4)] {
            co.push_events(cs, rs, t0);
        }
        let batch = co.take().unwrap();
        assert_eq!(
            batch.renames,
            vec![
                (PathBuf::from("/lib/a.md"), PathBuf::from("/lib/a-new.md")),
                (PathBuf::from("/lib/b.md"), PathBuf::from("/lib/b-new.md")),
            ]
        );
    }

    #[test]
    fn stop_wait_blocks_until_signaled_without_spinning() {
        // Review folders7 #8 (#T368): `Stop::wait` uses a condition variable
        // (even if Windows event creation returns null) so polling threads
        // block cleanly and exit promptly on signal.
        let stop = Arc::new(Stop {
            flag: (Mutex::new(false), std::sync::Condvar::new()),
            #[cfg(windows)]
            event: 0,
        });
        let waiter = stop.clone();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let stopped = waiter.wait(Duration::from_secs(60));
            let _ = tx.send(stopped);
        });
        // Must not spin/return early before signal.
        assert_eq!(rx.recv_timeout(Duration::from_millis(50)), Err(mpsc::RecvTimeoutError::Timeout));
        stop.signal();
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(true));
        handle.join().unwrap();
    }

    #[test]
    fn more_than_256_targets_all_polled_in_bounded_rounds() {
        let total = 1000usize;
        let wanted: BTreeMap<(PathBuf, TargetRule), TargetExpect> = (0..total)
            .map(|i| ((PathBuf::from(format!("/out/t{i:04}.md")), TargetRule::Badge), TargetExpect::from_obs(false, 1)))
            .collect();
        let last = PathBuf::from(format!("/out/t{:04}.md", total - 1));
        let mut known = HashMap::new();
        let mut cursor = None;
        let mut seen_first_pass = HashSet::new();
        let mut seen_second_pass = HashSet::new();
        let mut last_change_round = None;

        for round_ix in 1..=8usize {
            let sampled = std::cell::RefCell::new(Vec::new());
            let changes = target_changes_round(&mut known, &wanted, &mut cursor, MAX_TARGETS, |p, _| {
                sampled.borrow_mut().push(p.to_path_buf());
                (Some(p == last), false)
            });
            let paths = sampled.into_inner();
            assert!(paths.len() <= MAX_TARGETS, "round {round_ix} exceeded MAX_TARGETS: {}", paths.len());
            assert_eq!(paths.len(), MAX_TARGETS);
            let unique: HashSet<_> = paths.iter().cloned().collect();
            assert_eq!(unique.len(), paths.len(), "round {round_ix} repeated a path");
            if changes.iter().any(|c| c.path == last && c.action == Action::Added) {
                last_change_round = Some(round_ix);
            }
            if round_ix <= 4 {
                seen_first_pass.extend(unique);
            } else {
                seen_second_pass.extend(unique);
            }
        }
        assert_eq!(seen_first_pass.len(), total);
        assert_eq!(last_change_round, Some(4));
        assert_eq!(seen_second_pass.len(), total);
    }

    /// The events of one watcher for these steps: `a>b` renames, `+a` adds, `-a` removes.
    fn steps(steps: &[&str]) -> Batch {
        let path = |name: &str| PathBuf::from("/lib").join(name);
        let mut changes = Vec::new();
        for step in steps {
            if let Some((from, to)) = step.split_once('>') {
                changes.push(Change { path: path(from), action: Action::RenamedFrom });
                changes.push(Change { path: path(to), action: Action::RenamedTo });
            } else {
                let action = if step.starts_with('+') { Action::Added } else { Action::Removed };
                changes.push(Change { path: path(&step[1..]), action });
            }
        }
        let (changes, renames) = pair_watcher_renames(changes, &mut None);
        let mut co = Coalescer::new(QUIET, MAX_WAIT);
        co.push_events(changes, renames, Instant::now());
        co.take().unwrap()
    }

    /// The renames left of these steps, spelled the same way.
    fn followed(names: &[&str]) -> Vec<String> {
        followed_with(names, &["a"])
    }

    /// The same while these notes are open.
    fn followed_with(names: &[&str], open: &[&str]) -> Vec<String> {
        let mut batch = steps(names);
        let changes = batch.changes.clone();
        let open: Vec<PathBuf> = open.iter().map(|name| PathBuf::from("/lib").join(name)).collect();
        drop_replace_save_renames(&mut batch, &open);
        assert_eq!(batch.changes, changes, "the note is still read again");
        let name = |p: &Path| p.strip_prefix("/lib").unwrap().to_string_lossy().replace('\\', "/");
        batch.renames.iter().map(|(f, t)| format!("{}>{}", name(f), name(t))).collect()
    }

    #[test]
    fn a_save_through_a_backup_moves_nothing() {
        let none: [&str; 0] = [];
        assert_eq!(followed(&["a>bak", "+tmp", "tmp>a", "-bak"]), none);
        assert_eq!(followed(&["+tmp", "a>bak", "tmp>a", "-bak"]), none);
        assert_eq!(followed(&["a>bak", "+a", "-bak"]), none);
        assert_eq!(followed(&["a>bak", "-bak", "tmp>a"]), none);
        // Two backups in a row, two saves, and two saves over one backup.
        assert_eq!(followed(&["a>b1", "b1>b2", "tmp>a", "-b2"]), none);
        assert_eq!(followed(&["a>bak", "tmp>a", "-bak", "a>bak", "tmp>a", "-bak"]), none);
        assert_eq!(followed(&["a>bak", "tmp>a", "-bak", "a>bak", "tmp>a", "-bak", "+x"]), none);
        assert_eq!(followed(&["a>bak", "+a", "-bak", "a>bak", "+a", "-bak"]), none);
        // The new file's earlier name is used again, by a file that has nothing to do with it.
        let staged = ["stage>ready", "a>bak", "ready>a", "-bak", "next>stage"];
        assert_eq!(followed(&staged), ["stage>ready", "next>stage"]);
    }

    #[test]
    fn real_renames_around_a_save_are_kept() {
        let save = |name: &str| [format!("{name}>bak"), "+tmp".into(), format!("tmp>{name}"), "-bak".into()];
        let with = |before: &[&str], name: &str, after: &[&str]| {
            let save = save(name);
            let all: Vec<&str> =
                before.iter().copied().chain(save.iter().map(String::as_str)).chain(after.iter().copied()).collect();
            followed(&all)
        };
        assert_eq!(with(&["a>b"], "b", &[]), ["a>b"]);
        assert_eq!(with(&["one/a>two/a"], "two/a", &[]), ["one/a>two/a"]);
        assert_eq!(with(&[], "a", &["a>b"]), ["a>b"]);
        let swap = ["a>t", "b>a", "t>b"];
        assert_eq!(with(&swap, "b", &[]), swap);
        assert_eq!(with(&swap, "a", &[]), swap);
        assert_eq!(with(&[], "a", &swap), swap);
    }

    #[test]
    fn renames_that_are_no_save_are_kept() {
        for real in [
            &["a>b"][..],
            &["a>b", "b>c", "d>b"],
            &["a>t", "b>a", "t>b"],
            &["a>t", "b>a", "t>b", "-b"],
            &["a>t", "b>a", "t>b", "-a"],
            &["a>t", "b>a", "c>b", "t>c", "-a"],
            // The old note is still there under its new name.
            &["a>b", "c>a"],
            // A backup that is kept, and a note deleted after its rename.
            &["a>b", "+a"],
            &["a>b", "-b"],
            // Marklore's own save of a note that was just renamed.
            &["b>a", "+b", "+tmp", "-a", "tmp>a"],
        ] {
            let all: Vec<&str> = real.iter().copied().filter(|s| s.contains('>')).collect();
            assert_eq!(followed(real), all, "{real:?}");
        }
    }

    #[test]
    fn an_open_note_renamed_over_a_deleted_one_is_no_save() {
        let real = ["a>old", "b>a", "c>b", "-old"];
        assert_eq!(followed_with(&real, &["a", "b"]), &real[..3]);
        let stepwise = ["b>t", "a>old", "t>a", "-old"];
        assert_eq!(followed_with(&stepwise, &["b"]), &stepwise[..3]);
        assert_eq!(followed_with(&stepwise, &["a"]), ["b>t"]);
    }

    #[test]
    fn chained_renames_and_saves_mark_ambiguous_open_tabs_uncertain() {
        let trace = |names: &[&str], open: &[&str]| {
            let mut batch = steps(names);
            let open: Vec<PathBuf> = open.iter().map(|name| PathBuf::from("/lib").join(name)).collect();
            let uncertain = filter_replace_save_renames(&mut batch, &open);
            let name = |p: &Path| p.strip_prefix("/lib").unwrap().to_string_lossy().replace('\\', "/");
            let kept: Vec<String> =
                batch.renames.iter().map(|(f, t)| format!("{}>{}", name(f), name(t))).collect();
            (kept, uncertain)
        };

        let (_, u1) = trace(&["a>b", "c>a", "a>bak", "tmp>a", "-bak", "a>d", "-b"], &["a"]);
        assert_eq!(u1, BTreeSet::from([0]));

        let (_, u2) = trace(&["a>b", "c>a", "a>bak", "tmp>a", "-bak", "b>bak2", "-bak2"], &["a"]);
        assert_eq!(u2, BTreeSet::from([0]));

        let (k3, u3) = trace(&["x>t", "-t", "o>t", "t>d", "a>bak", "d>a", "-bak"], &["a", "x"]);
        assert_eq!(k3, ["x>t", "o>t", "t>d"]);
        assert_eq!(u3, BTreeSet::from([1]));

        let (_, u4) = trace(&["a>t", "b>a", "t>b", "b>old", "c>b", "-old"], &["a"]);
        assert_eq!(u4, BTreeSet::from([0]));

        let (_, u5) = trace(&["a>b", "-b", "c>b", "b>d"], &["a"]);
        assert_eq!(u5, BTreeSet::from([0]));

        let (_, u6) = trace(&["-a", "b>a", "a>c"], &["a"]);
        assert_eq!(u6, BTreeSet::from([0]));

        // Legitimate atomic replace save and direct rename remain certain.
        let (ok_save, ok_u) = trace(&["a>bak", "+tmp", "tmp>a", "-bak"], &["a"]);
        assert!(ok_save.is_empty());
        assert!(ok_u.is_empty());
        let (ok_move, ok_mu) = trace(&["a>b"], &["a"]);
        assert_eq!(ok_move, ["a>b"]);
        assert!(ok_mu.is_empty());
    }

    #[test]
    fn a_change_of_case_is_no_place_change() {
        if marklore_core::backlinks::path_key(Path::new("/lib/a")) != marklore_core::backlinks::path_key(Path::new("/lib/A")) {
            return;
        }
        assert_eq!(followed(&["a>A"]), ["a>A"]);
        assert_eq!(followed(&["a>A", "A>bak", "tmp>A", "-bak"]), ["a>A"]);
    }

    #[test]
    fn poller_skips_folder_listing_for_exact_targets_and_lists_for_missing_or_ambiguous() {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-watch-poll-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let sub = lib.join("Sub");
        std::fs::create_dir_all(&sub).unwrap();
        let a = lib.join("A.md");
        let c = sub.join("C.md");
        std::fs::write(&a, "# A\n").unwrap();
        std::fs::write(&c, "# C\n").unwrap();

        let badge = TargetRule::Badge;
        let idx_link = TargetRule::IndexLink { library_root: Some(lib.clone()), file_only: false };
        let mut known = HashMap::new();
        let _ = marklore_core::treeops::take_folder_reads();

        // Round 1: exact existing targets need no folder listing.
        let round1 = BTreeMap::from([
            ((a.clone(), badge.clone()), TargetExpect::from_obs(true, 1)),
            ((c.clone(), idx_link.clone()), TargetExpect::from_obs(true, 1)),
        ]);
        let mut folders = marklore_core::treeops::Listings::default();
        assert!(sample_target_entries(&mut known, round1.iter().map(|(k, &e)| (k, e)), |p, r, amb| {
            sample_target_in(&mut folders, p, r, amb)
        }).is_empty());
        assert_eq!(marklore_core::treeops::take_folder_reads(), 0);

        // Round 2: missing targets in the same folder list that folder once.
        let missing1 = lib.join("Missing1.md");
        let missing2 = lib.join("Missing2.md");
        let round2 = BTreeMap::from([
            ((missing1, badge.clone()), TargetExpect::from_obs(false, 2)),
            ((missing2, badge.clone()), TargetExpect::from_obs(false, 2)),
        ]);
        let mut folders = marklore_core::treeops::Listings::default();
        let _ = sample_target_entries(&mut known, round2.iter().map(|(k, &e)| (k, e)), |p, r, amb| {
            sample_target_in(&mut folders, p, r, amb)
        });
        assert_eq!(marklore_core::treeops::take_folder_reads(), 1);

        // Round 3: a target previously seen as ambiguous forces listing even if its exact name exists.
        let mut amb_expect = TargetExpect::default();
        amb_expect.observe(None, next_obs_gen());
        let round3 = BTreeMap::from([((a, badge), amb_expect)]);
        let mut folders = marklore_core::treeops::Listings::default();
        let _ = sample_target_entries(&mut known, round3.iter().map(|(k, &e)| (k, e)), |p, r, amb| {
            sample_target_in(&mut folders, p, r, amb)
        });
        assert_eq!(marklore_core::treeops::take_folder_reads(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poller_matches_owner_check_on_hidden_folder_case_variant() {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-watch-hidden-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let hidden_dir = lib.join("node_modules");
        std::fs::create_dir_all(&hidden_dir).unwrap();
        std::fs::write(hidden_dir.join("x.md"), "# X\n").unwrap();

        let spelled = lib.join("NODE_MODULES").join("x.md");
        let rule = TargetRule::IndexLink { library_root: Some(lib.clone()), file_only: false };
        let probed = crate::indexview::probe_index_link_target_in(
            &mut marklore_core::treeops::Listings::default(),
            Some(&lib),
            &spelled,
            false,
        );
        let sampled = sample_target(&spelled, &rule);
        let expected = match probed {
            crate::indexview::TargetProbe::Found { is_dir, .. } => (Some(true), is_dir),
            crate::indexview::TargetProbe::Missing => (Some(false), false),
            crate::indexview::TargetProbe::Ambiguous | crate::indexview::TargetProbe::Unreadable => {
                (None, false)
            }
        };
        assert_eq!(sampled, expected);
        assert_eq!(sampled.0, Some(false));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
