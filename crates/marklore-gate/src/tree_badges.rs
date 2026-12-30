//! Badges of missing index entries kept current when other programs create,
//! delete or rename what an index links to (#T335, #T338, #T352). Each
//! cached badge files the entries it checked, and its own folder, by path:
//! a change finds the badges that counted it, at any distance, with a look
//! at the paths it touched only, and only a badge one of whose entries came
//! or went is read again. An ordinary save that replaces a file reads no
//! index above it. Listings and probes under way when a change arrives are
//! looked at again when they land, against the changes since they started.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::Context;
use marklore_core::backlinks::{is_within, path_key, same_path};
use marklore_core::library::{self, IndexLink};
use marklore_core::treeops::CaseTwins;

use super::{FolderRows, Row, Tree, find_folder_rows_in};
use crate::shell::Shell;

/// When a folder that could not be read is read again.
const RETRY_AFTER: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(10), Duration::from_secs(60)];

/// A listed folder the last read of which failed.
#[derive(Default)]
pub(super) struct Unread {
    /// The newest request that failed: only the answer to a later one counts.
    failed: u64,
    /// The retries made.
    pub(super) made: usize,
    /// When its next retry is due: folders due at one time are read together.
    waiting: Option<Instant>,
    /// The last retry's request: one before it that fails sets no other.
    asked: u64,
}

/// The entries a listed folder's badges checked: its own index's and each
/// closed child's, target keys whose path traverses a symlinked directory
/// under a library root, and pre-sorted child badge folders for bounded outside
/// watch selection (#T368).
#[derive(Default)]
pub(super) struct FolderLinks {
    pub(super) own: Vec<IndexLink>,
    pub(super) children: HashMap<PathBuf, Vec<IndexLink>>,
    pub(super) via_links: HashSet<String>,
    pub(super) child_index_dirs: Vec<PathBuf>,
}

/// Whether `path` lies strictly below `root`, reusing `backlinks::is_within`
/// and `backlinks::same_path` (#T368).
pub(super) fn is_strict_descendant(root: &Path, path: &Path) -> bool {
    !same_path(root, path) && is_within(root, path)
}

/// Whether `folder` is confirmed absent or no longer a real directory on disk.
/// Reserves quiet-refresh removal for confirmed absence, keeping focus on
/// transient or permission errors (#T368).
pub(super) fn folder_confirmed_absent(folder: &Path) -> bool {
    match std::fs::symlink_metadata(folder) {
        Ok(m) => !m.is_dir() || library::link(&m),
        Err(e) => matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory),
    }
}

/// Whether any directory ancestor of `target` strictly below `root` is a
/// symlink or reparse point, which recursive directory watches skip (#T368).
fn has_link_ancestor_under(root: &Path, target: &Path, cache: &mut HashMap<PathBuf, bool>) -> bool {
    let Some(parent) = target.parent() else { return false };
    if !is_strict_descendant(root, parent) {
        return false;
    }
    if let Some(&cached) = cache.get(parent) {
        return cached;
    }
    let is_link = std::fs::symlink_metadata(parent).is_ok_and(|m| library::link(&m))
        || has_link_ancestor_under(root, parent, cache);
    cache.insert(parent.to_path_buf(), is_link);
    is_link
}

/// Whether any directory ancestor of `target` strictly below any root in
/// `roots` is a symlink or reparse point, which recursive watches skip (#T368).
pub(crate) fn path_via_link(
    roots: &[PathBuf],
    target: &Path,
    cache: &mut HashMap<PathBuf, bool>,
) -> bool {
    roots.iter().any(|r| has_link_ancestor_under(r, target, cache))
}

fn collect_via_links_from<'a>(
    roots: &[PathBuf],
    links: impl Iterator<Item = &'a IndexLink>,
) -> HashSet<String> {
    if roots.is_empty() {
        return HashSet::new();
    }
    let mut cache = HashMap::new();
    let mut out = HashSet::new();
    for link in links {
        if path_via_link(roots, &link.target, &mut cache) {
            out.insert(link.key.trim_end_matches('/').to_string());
        }
    }
    out
}

pub(super) fn populate_via_links(roots: &[PathBuf], links: &mut FolderLinks) {
    let all = links.own.iter().chain(links.children.values().flatten());
    links.via_links = collect_via_links_from(roots, all);
}

/// Loads `folder` off the UI thread; on `quiet` refresh returns `None` only
/// when `folder` is confirmed absent, preserving focus on permission/transient
/// errors (#T368). Populates `via_links` against `watch_roots`.
pub(super) fn load_folder_rows(
    root: &Path,
    folder: &Path,
    other_formats: bool,
    quiet: bool,
    watch_roots: &[PathBuf],
) -> Option<std::io::Result<(FolderRows, marklore_core::treeops::CaseRecoveryReport)>> {
    if quiet && folder_confirmed_absent(folder) {
        return None;
    }
    match FolderRows::load(root, folder, other_formats) {
        Ok((mut rows, recovery)) => {
            populate_via_links(watch_roots, &mut rows.links);
            rows.links.child_index_dirs = rows.child_indexes.keys().cloned().collect();
            rows.links.child_index_dirs.sort();
            Some(Ok((rows, recovery)))
        }
        Err(e) if quiet && matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
            None
        }
        Err(e) => Some(Err(e)),
    }
}

/// Folded top folders not listed yet, as probed: their badge, heading and
/// the entries the badge checked, and their probes under way.
#[derive(Default)]
pub(super) struct FoldedProbes {
    pub(super) indexes: HashMap<PathBuf, (String, usize)>,
    pub(super) headings: HashMap<PathBuf, String>,
    links: HashMap<PathBuf, Vec<IndexLink>>,
    via_links: HashMap<PathBuf, HashSet<String>>,
    /// Per folder, by its path key (every spelling of it): the newest probe
    /// asked for and how many are under way.
    pending: HashMap<String, (u64, usize)>,
}

impl FoldedProbes {
    /// Keeps a probe's result unless a newer probe of its folder was asked
    /// for, under any spelling: whether it was kept.
    fn apply(&mut self, (folder, info, heading, via): Probe, generation: u64) -> bool {
        if !self.settle(&folder, generation) {
            return false;
        }
        self.indexes.retain(|p, _| !same_path(p, &folder));
        self.headings.retain(|p, _| !same_path(p, &folder));
        self.links.retain(|p, _| !same_path(p, &folder));
        self.via_links.retain(|p, _| !same_path(p, &folder));
        if let Some(heading) = heading {
            self.headings.insert(folder.clone(), heading);
        }
        if let Some((badge, links)) = info {
            self.indexes.insert(folder.clone(), badge);
            self.links.insert(folder.clone(), links);
            if !via.is_empty() {
                self.via_links.insert(folder, via);
            }
        }
        true
    }

    fn ask(&mut self, folder: &Path, generation: u64) {
        let slot = self.pending.entry(key_of(folder)).or_default();
        *slot = (generation, slot.1 + 1);
    }

    /// A probe of `folder` finished: whether it is the newest asked for
    /// (an older one finishing later is dropped).
    fn settle(&mut self, folder: &Path, generation: u64) -> bool {
        let key = key_of(folder);
        let Some(slot) = self.pending.get_mut(&key) else { return false };
        slot.1 = slot.1.saturating_sub(1);
        let newest = slot.0 == generation;
        if slot.1 == 0 {
            self.pending.remove(&key);
        }
        newest
    }

    fn links_of(&self, folder: &Path) -> &[IndexLink] {
        self.links.iter().find(|(p, _)| same_path(p, folder)).map_or(&[], |(_, l)| l.as_slice())
    }

    fn via_links_of(&self, folder: &Path) -> Option<&HashSet<String>> {
        self.via_links.iter().find(|(p, _)| same_path(p, folder)).map(|(_, v)| v)
    }
}

/// A path as the badge index files it: its path key without a trailing slash.
fn key_of(p: &Path) -> String {
    path_key(p).trim_end_matches('/').to_string()
}

/// Who counted an entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Holder {
    /// A listed folder, as the tree's listings key it.
    Listed(PathBuf),
    /// A folded top folder's probe, by its path key.
    Folded(String),
}

/// A cached badge's tie to a path: one of its entries, or its own folder.
struct Dep {
    holder: Holder,
    /// The folder to list (or probe) again.
    folder: PathBuf,
    /// The closed child whose badge counted the entry (a listed folder's).
    child: Option<PathBuf>,
    /// The entry and whether it was there (None: the folder itself, which
    /// is read again when it is renamed, replaced or deleted).
    link: Option<(PathBuf, Option<bool>)>,
    /// Whether this entry's path goes through a symlinked directory under a
    /// library root (so recursive directory watches skip it, #T368).
    via_link: bool,
    /// Monotonic observation generation stamped when this badge landed (#T368).
    obs_gen: u64,
}

/// Changes kept for listings and probes under way, at most this many.
const JOURNAL_MAX: usize = 4096;

/// The cached badges' entries by path (#T352), and the changes received
/// while listings or probes were under way.
#[derive(Default)]
pub(super) struct BadgeDeps {
    by_key: BTreeMap<String, Vec<Dep>>,
    keys_of: HashMap<Holder, Vec<String>>,
    /// Structural changes received while something was being read, with
    /// the generation they arrived at.
    journal: Vec<(u64, String)>,
    /// A request older than this missed changes dropped from the journal.
    floor: u64,
}

impl BadgeDeps {
    fn add(
        &mut self,
        holder: Holder,
        folder: &Path,
        links: Vec<(Option<&Path>, &IndexLink)>,
        via_links: Option<&HashSet<String>>,
    ) -> bool {
        let had_links = self.remove(&holder);
        let has_links = !links.is_empty();
        let mut keys = Vec::with_capacity(links.len() + 1);
        let mut push = |by_key: &mut BTreeMap<String, Vec<Dep>>, key: String, dep: Dep| {
            by_key.entry(key.clone()).or_default().push(dep);
            keys.push(key);
        };
        let obs_gen = crate::watch::next_obs_gen();
        let own = Dep {
            holder: holder.clone(),
            folder: folder.to_path_buf(),
            child: None,
            link: None,
            via_link: false,
            obs_gen,
        };
        push(&mut self.by_key, key_of(folder), own);
        for (child, link) in links {
            let key = link.key.trim_end_matches('/').to_string();
            let via_link = via_links.is_some_and(|v| v.contains(&key));
            let dep = Dep {
                holder: holder.clone(),
                folder: folder.to_path_buf(),
                child: child.map(Path::to_path_buf),
                link: Some((link.target.clone(), link.present)),
                via_link,
                obs_gen,
            };
            push(&mut self.by_key, key, dep);
        }
        keys.sort_unstable();
        keys.dedup();
        self.keys_of.insert(holder, keys);
        had_links || has_links
    }

    fn remove(&mut self, holder: &Holder) -> bool {
        let Some(keys) = self.keys_of.remove(holder) else { return false };
        let mut had_links = false;
        for key in keys {
            if let Some(deps) = self.by_key.get_mut(&key) {
                deps.retain(|d| {
                    if d.holder == *holder {
                        had_links |= d.link.is_some();
                        false
                    } else {
                        true
                    }
                });
                if deps.is_empty() {
                    self.by_key.remove(&key);
                }
            }
        }
        had_links
    }

    /// Files a listed folder's badges (None: it is no longer listed).
    /// Returns whether any badge link target was added, updated, or removed.
    pub(super) fn listed(&mut self, folder: &Path, links: Option<&FolderLinks>) -> bool {
        let holder = Holder::Listed(folder.to_path_buf());
        match links {
            Some(links) => {
                let all = links
                    .own
                    .iter()
                    .map(|l| (None, l))
                    .chain(links.children.iter().flat_map(|(c, ls)| ls.iter().map(move |l| (Some(c.as_path()), l))))
                    .collect();
                self.add(holder, folder, all, Some(&links.via_links))
            }
            None => self.remove(&holder),
        }
    }

    /// Files a folded top folder's probed badge.
    /// Returns whether any badge link target was added, updated, or removed.
    fn folded(&mut self, folder: &Path, links: &[IndexLink], via_links: Option<&HashSet<String>>) -> bool {
        self.add(Holder::Folded(key_of(folder)), folder, links.iter().map(|l| (None, l)).collect(), via_links)
    }

    /// What is filed at or under `key`.
    fn under<'a>(&'a self, key: &str) -> impl Iterator<Item = &'a Dep> {
        // Keys under `key` start with `key/`: they sort from `key/` up to
        // `key0` ('0' follows '/').
        let (lo, hi) = (format!("{key}/"), format!("{key}0"));
        self.by_key.get(key).into_iter().flatten().chain(self.by_key.range(lo..hi).flat_map(|(_, d)| d))
    }

    /// Keeps `changed`, received at `seq`, for the listings and probes under
    /// way (`busy`); with none under way the journal is emptied.
    pub(super) fn note(&mut self, seq: u64, changed: &[PathBuf], busy: bool) {
        if !busy {
            self.journal.clear();
            return;
        }
        self.journal.extend(changed.iter().map(|p| (seq, key_of(p))));
        if self.journal.len() > JOURNAL_MAX {
            let cut = self.journal.len() - JOURNAL_MAX;
            self.floor = self.floor.max(self.journal[cut - 1].0);
            self.journal.drain(..cut);
        }
    }

    /// The changes received after a request made at `generation` (None:
    /// some were dropped, so any may have been missed).
    fn changed_since(&self, generation: u64) -> Option<HashSet<String>> {
        if generation < self.floor {
            return None;
        }
        Some(self.journal.iter().filter(|(seq, _)| *seq > generation).map(|(_, k)| k.clone()).collect())
    }

    /// A listing or probe of `folder` asked for at `generation` landed with
    /// these entries: what a change received meanwhile asks of it.
    fn recheck<'a>(&self, generation: u64, folder: &Path, links: impl Iterator<Item = &'a IndexLink>) -> Recheck {
        let Some(changed) = self.changed_since(generation) else { return Recheck::Relist };
        if changed.is_empty() {
            return Recheck::Fine;
        }
        if hit(&key_of(folder), &changed) {
            return Recheck::Relist;
        }
        let links: Vec<(PathBuf, Option<bool>)> =
            links.filter(|l| hit(&l.key, &changed)).map(|l| (l.target.clone(), l.present)).collect();
        if links.is_empty() {
            Recheck::Fine
        } else {
            Recheck::Look(BadgeCheck { folder: folder.to_path_buf(), links })
        }
    }
}

/// What a change received while a listing or probe was under way asks of
/// its result (#T352).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Recheck {
    Fine,
    /// The folder itself changed, or changes were missed: read it again.
    Relist,
    /// Some entries it counted changed: look at them, and read it again only
    /// if one came or went since it counted them.
    Look(BadgeCheck),
}

/// A cached badge that checked a path created, deleted or renamed by
/// another program.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BadgeCheck {
    /// The folder to list (or probe) again for that badge.
    pub folder: PathBuf,
    /// The entries at or under the changed paths, and whether each was there.
    links: Vec<(PathBuf, Option<bool>)>,
}

impl BadgeCheck {
    /// Whether one of the entries came or went since the badge was counted:
    /// a look at each path, no index read (off the UI thread).
    pub fn stale(&self) -> bool {
        let mut folders = marklore_core::treeops::Listings::default();
        self.links.iter().any(|(path, was)| library::badge_presence_in(&mut folders, path) != *was)
    }

    #[cfg(test)]
    pub(crate) fn for_test(folder: PathBuf) -> Self {
        Self { folder, links: Vec::new() }
    }
}

/// What a batch's changes ask of the cached badges.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct BadgeWork {
    /// Listed or probed folders that were themselves created, deleted,
    /// renamed or replaced: read again.
    pub relist: Vec<PathBuf>,
    /// Badges one of whose entries changed: looked at first.
    pub looks: Vec<BadgeCheck>,
}

/// Whether `key` is one of `changed` or lies under one.
fn hit(key: &str, changed: &HashSet<String>) -> bool {
    let mut k = key.trim_end_matches('/');
    loop {
        if changed.contains(k) {
            return true;
        }
        match k.rfind('/') {
            Some(i) if i > 0 => k = &k[..i],
            _ => return false,
        }
    }
}

/// The cached badges that checked a path at or under one of `changed`: a
/// listed folder's own, a closed child's (its parent lists again) and a
/// folded top folder's (probed again); and the listed or probed folders at
/// or under one of them. One lookup per changed path.
pub(super) fn badge_checks_in(
    children: &HashMap<PathBuf, FolderRows>,
    deps: &BadgeDeps,
    changed: &[PathBuf],
) -> BadgeWork {
    let mut out = BadgeWork::default();
    let listed = |p: &Path| find_folder_rows_in(children, p).is_some();
    for path in changed {
        for dep in deps.under(&key_of(path)) {
            // A folded folder listed since shows its listing's badge.
            if matches!(dep.holder, Holder::Folded(_)) && listed(&dep.folder) {
                continue;
            }
            let Some(link) = &dep.link else {
                if !out.relist.iter().any(|f| same_path(f, &dep.folder)) {
                    out.relist.push(dep.folder.clone());
                }
                continue;
            };
            // A listed child shows its own listing's badge.
            if dep.child.as_deref().is_some_and(listed) {
                continue;
            }
            match out.looks.iter_mut().find(|c| same_path(&c.folder, &dep.folder)) {
                Some(check) => check.links.push(link.clone()),
                None => out.looks.push(BadgeCheck { folder: dep.folder.clone(), links: vec![link.clone()] }),
            }
        }
    }
    out.looks.retain(|c| !out.relist.iter().any(|f| same_path(f, &c.folder)));
    out
}

/// A folded top folder's badge, heading, checked entries, and symlink-ancestor keys.
type Probe = (PathBuf, Option<((String, usize), Vec<IndexLink>)>, Option<String>, HashSet<String>);

fn probe(folder: PathBuf, roots: &[PathBuf]) -> Probe {
    let (info, heading) = match library::probe_folder_with_heading(&folder) {
        Some((badge, heading, links)) => (Some((badge, links)), heading),
        None => (None, None),
    };
    let via = info
        .as_ref()
        .map(|(_, links)| collect_via_links_from(roots, links.iter()))
        .unwrap_or_default();
    (folder, info, heading, via)
}

/// What landed listings and probes ask for again: folders to read and
/// badges to look at.
#[derive(Default)]
pub(crate) struct Rechecks {
    pub relist: Vec<PathBuf>,
    pub looks: Vec<BadgeCheck>,
    /// Whether the landed listing or probe may change watched folders or polled targets.
    pub follow_disk: bool,
}

impl Rechecks {
    fn push(&mut self, folder: &Path, recheck: Recheck) {
        match recheck {
            Recheck::Fine => {}
            Recheck::Relist => {
                if !self.relist.iter().any(|f| same_path(f, folder)) {
                    self.relist.push(folder.to_path_buf());
                }
            }
            Recheck::Look(check) => self.looks.push(check),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.relist.is_empty() && self.looks.is_empty()
    }
}

/// Where the selected row stood, for when it goes away.
#[derive(Default)]
pub(super) struct SelectedPlace {
    /// The rows when the selected one was last among them.
    rows: Vec<Row>,
    /// A selected row that went away, and the row selected instead.
    replaced: Option<(PathBuf, PathBuf)>,
}

impl Tree {
    /// After the rows were built anew from `before`: when the selected one is
    /// gone from its folder, the row now at its place is selected, the last
    /// one when it was the last. One that is only hidden, or whose folder is
    /// being read again, stays selected.
    pub(super) fn keep_selected_place(&mut self, before: Vec<Row>) {
        let at = |rows: &[Row], path: &Path| {
            rows.iter().position(|r| !r.separator && !r.input && r.entry.path == path)
        };
        // One that is there again, moved back or restored, takes its selection back.
        if let Some((gone, instead)) = self.selected_place.replaced.take()
            && self.selected_row.as_ref() == Some(&instead)
        {
            if self.listed(&gone) == Some(true) && self.gone_from_its_folder(&gone).is_none() {
                self.select_instead(&instead, gone);
            } else {
                self.selected_place.replaced = Some((gone, instead));
            }
        }
        let Some(selected) = self.selected_row.clone().filter(|p| at(&self.rows, p).is_none()) else {
            self.selected_place.rows.clear();
            return;
        };
        if at(&before, &selected).is_some() {
            self.selected_place.rows = before;
        }
        let Some(gone) = self.gone_from_its_folder(&selected) else { return };
        let old = std::mem::take(&mut self.selected_place.rows);
        let Some(from) = at(&old, &gone) else { return };
        let next = old[from + 1..]
            .iter()
            .filter(|r| !r.input && !r.entry.path.starts_with(&gone))
            .find_map(|r| {
                self.rows.iter().position(|n| n.separator == r.separator && n.entry.path == r.entry.path)
            })
            .or_else(|| self.rows.iter().rposition(|r| !r.input));
        let Some(ix) = next else { return };
        self.set_focus_index(ix);
        if let Some(path) = self.selected_row.clone() {
            self.select_instead(&selected, path.clone());
            self.selected_place.replaced = Some((selected, path));
        }
    }

    fn select_instead(&mut self, before: &Path, path: PathBuf) {
        if self.focus_after_relist.as_deref() == Some(before) {
            self.focus_after_relist = Some(path.clone());
        }
        self.selected_row = Some(path);
    }

    /// Whether the listing of its folder has `path`; `None` without a listing.
    fn listed(&self, path: &Path) -> Option<bool> {
        let rows = self.find_folder_rows(path.parent()?)?;
        Some(rows.entries.iter().any(|e| same_path(&e.path, path)))
    }

    /// The topmost part of `path` that is no longer in the listing of its folder.
    fn gone_from_its_folder(&self, path: &Path) -> Option<PathBuf> {
        let root = self.root_for(path)?;
        path.ancestors()
            .take_while(|item| *item != root)
            .filter(|item| self.listed(item) == Some(false))
            .last()
            .map(Path::to_path_buf)
    }

    /// A row that only moved is selected again when `moves` come after the
    /// listing it was missing from.
    pub(super) fn reselect_moved(&mut self, moves: &[(String, String)], twins: &CaseTwins) {
        let moved = self.selected_place.replaced.as_ref().filter(|(gone, instead)| {
            let gone = gone.to_string_lossy().into_owned();
            self.selected_row.as_ref() == Some(instead)
                && twins.moved_path(&gone, moves) != gone
        });
        if let Some(gone) = moved.map(|(gone, _)| gone.clone()) {
            self.selected_row = Some(gone);
        }
    }

    /// The selected row, or the one that takes its place, is scrolled to once
    /// its folder was read again.
    pub(crate) fn keep_selected_in_view(&mut self) {
        self.focus_after_relist = self.selected_row.clone();
    }

    /// Whether a listing or probe is under way.
    fn reading(&self) -> bool {
        !self.loading.is_empty() || self.relisting > 0 || self.probing > 0
    }

    /// The entries the cached badges checked, whether each was there, whether
    /// its path traverses a symlinked directory under a library root, and its
    /// observation generation (#T358, #T368).
    pub(crate) fn badge_targets(&self) -> impl Iterator<Item = (&Path, Option<bool>, bool, u64)> {
        self.badges
            .by_key
            .values()
            .flatten()
            .filter_map(|d| d.link.as_ref().map(|(p, was)| (p.as_path(), *was, d.via_link, d.obs_gen)))
    }

    /// Subfolders under `outside` to watch non-recursively, up to `cap`,
    /// excluding any folder already covered by a recursive library root:
    /// listed/expanded subfolders first, then displayed rows with badges, then
    /// pre-sorted cached child badge folders. Stops as soon as `cap` fills (#T356, #T368).
    pub(crate) fn outside_watched_folders(
        &self,
        outside: &Path,
        cap: usize,
        mut covered: impl FnMut(&Path) -> bool,
    ) -> Vec<PathBuf> {
        if cap == 0 {
            return Vec::new();
        }
        let mut out: Vec<PathBuf> = Vec::new();
        let mut push_unique = |p: &Path| -> bool {
            if !out.iter().any(|existing| same_path(existing, p)) && !covered(p) {
                out.push(p.to_path_buf());
            }
            out.len() >= cap
        };
        let mut cached = self.cached_folders_under(outside);
        cached.sort();
        for p in &cached {
            if push_unique(p) {
                return out;
            }
        }
        for row in &self.rows {
            if !row.separator
                && !row.input
                && row.entry.directory
                && row.index_name.is_some()
                && is_strict_descendant(outside, &row.entry.path)
                && push_unique(&row.entry.path)
            {
                return out;
            }
        }
        for parent in std::iter::once(outside).chain(cached.iter().map(PathBuf::as_path)) {
            let Some(rows) = find_folder_rows_in(&self.children, parent) else { continue };
            for p in &rows.links.child_index_dirs {
                if is_strict_descendant(outside, p) && push_unique(p) {
                    return out;
                }
            }
        }
        out
    }

    /// What created, deleted or renamed paths ask of the cached badges
    /// (#T335, #T352). Kept for the listings and probes under way, which
    /// look at them when they land.
    pub(crate) fn badge_work(&mut self, changed: &[PathBuf]) -> BadgeWork {
        if changed.is_empty() {
            return BadgeWork::default();
        }
        let seq = self.next_cache_gen();
        let busy = self.reading();
        self.badges.note(seq, changed, busy);
        badge_checks_in(&self.children, &self.badges, changed)
    }

    /// A listing of `folder` asked for at `generation` was applied (or found
    /// the folder gone): its badges are filed, and a change received since
    /// the request is looked at (#T352).
    pub(super) fn listing_landed(&mut self, folder: &Path, generation: u64, out: &mut Rechecks) {
        if self.unread.get(folder).is_some_and(|u| u.failed < generation) {
            self.unread.remove(folder);
        }
        // Gone: its parent's listing shows that.
        let Some(rows) = self.children.get(folder) else {
            let links_changed = self.badges.listed(folder, None);
            out.follow_disk |= links_changed || self.outside.as_deref().is_some_and(|o| is_within(o, folder));
            return;
        };
        let links_changed = self.badges.listed(folder, Some(&rows.links));
        out.follow_disk |= links_changed || self.outside.as_deref().is_some_and(|o| is_within(o, folder));
        let children = &self.children;
        let links = rows.links.own.iter().chain(
            rows.links
                .children
                .iter()
                .filter(|(c, _)| find_folder_rows_in(children, c).is_none())
                .flat_map(|(_, l)| l),
        );
        out.push(folder, self.badges.recheck(generation, folder, links));
    }

    /// The request `generation` could not read `folder`, which keeps its old
    /// rows: reads it again after a while, a few times, since nothing may
    /// report that it is back.
    pub(super) fn retry_listing(&mut self, folder: &Path, generation: u64, cx: &mut Context<Shell>) {
        if !self.children.contains_key(folder) || self.applied_cache_gen.get(folder).is_some_and(|&g| g > generation) {
            return;
        }
        let unread = self.unread.entry(folder.to_path_buf()).or_default();
        unread.failed = unread.failed.max(generation);
        if unread.waiting.is_some() || generation < unread.asked {
            return;
        }
        let Some(wait) = RETRY_AFTER.get(unread.made).copied() else { return };
        unread.made += 1;
        // Shares a retry set a moment ago, not one that comes much sooner than this folder's own.
        let latest = cx.background_executor().now() + wait;
        let set = self.unread.values().filter_map(|u| u.waiting).find(|due| *due <= latest && *due + wait / 4 >= latest);
        let due = set.unwrap_or(latest);
        if let Some(unread) = self.unread.get_mut(folder) {
            unread.waiting = Some(due);
        }
        if set.is_some() {
            return;
        }
        let epoch = self.listing_epoch;
        cx.spawn(async move |shell, cx| {
            cx.background_executor().timer(wait).await;
            let _ = shell.update(cx, |shell, cx| {
                let Some(tree) = shell.tree.as_mut().filter(|t| t.listing_epoch == epoch) else { return };
                let waiting = tree.unread.iter().filter(|(_, u)| u.waiting == Some(due));
                let folders: Vec<PathBuf> = waiting.map(|(p, _)| p.clone()).collect();
                if folders.is_empty() {
                    return;
                }
                tree.relist(Some(folders.clone()), cx);
                let asked = tree.cache_gen_seq;
                for folder in &folders {
                    if let Some(unread) = tree.unread.get_mut(folder) {
                        (unread.waiting, unread.asked) = (None, asked);
                    }
                }
            });
        })
        .detach();
    }

    /// Whether a newer request for `folder` than `generation` was answered or
    /// failed: that this one found the folder gone counts no more.
    pub(super) fn asked_again(&self, folder: &Path, generation: u64) -> bool {
        self.unread.get(folder).is_some_and(|u| u.failed > generation)
            || self.applied_cache_gen.get(folder).is_some_and(|&g| g > generation)
    }

    /// The listed folders that still show one of these folders found gone
    /// (landed without a generation), or a folder it was in.
    pub(super) fn showing_gone(&self, landed: &[(PathBuf, Option<u64>)]) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for (gone, _) in landed.iter().filter(|(_, generation)| generation.is_none()) {
            let above = gone.ancestors().skip(1).find_map(|a| Some((a, self.find_folder_rows(a)?)));
            if let Some((above, rows)) = above
                && rows.entries.iter().any(|e| e.directory && is_within(&e.path, gone))
                && !out.iter().any(|p| same_path(p, above))
            {
                out.push(above.to_path_buf());
            }
        }
        out
    }

    /// Lists a folder the user opens, again if its rows may be out of date.
    pub(super) fn fetch_opened(&mut self, folder: PathBuf, cx: &mut Context<Shell>) {
        let again = self.unread.contains_key(&folder);
        self.fetch_listing(folder, false, again, cx);
    }

    /// Opens the folded pages and the group of unlisted entries that a new
    /// listing puts the row being named in, so that the name typed so far stays.
    pub(super) fn show_edited_row(&mut self) {
        let Some(path) = self.editing_target() else { return };
        self.unfold_page_ancestors(&path);
        for item in path.ancestors() {
            if let Some(parent) = item.parent() {
                self.reveal_unlisted_in_folder(parent, item);
            }
        }
    }

    /// A listing of `folder` was dropped from the cache.
    pub(super) fn listing_dropped(&mut self, folder: &Path) {
        self.badges.listed(folder, None);
    }

    /// Reads the badge and heading of folded top folders not listed yet.
    pub(super) fn probe_folded_roots(&mut self, folders: Vec<PathBuf>, cx: &mut Context<Shell>) {
        if folders.is_empty() {
            return;
        }
        self.probing += 1;
        let epoch = self.listing_epoch;
        let generation = self.next_cache_gen();
        for folder in &folders {
            self.folded.ask(folder, generation);
        }
        let watch_roots: Vec<PathBuf> = self.roots.paths().map(Path::to_owned).collect();
        let job = cx
            .background_executor()
            .spawn(async move { folders.into_iter().map(|f| probe(f, &watch_roots)).collect::<Vec<_>>() });
        cx.spawn(async move |shell, cx| {
            let results = job.await;
            let _ = shell.update(cx, |shell, cx| {
                let Some(tree) = shell.tree.as_mut().filter(|t| t.listing_epoch == epoch) else { return };
                tree.probing = tree.probing.saturating_sub(1);
                let mut again = Rechecks::default();
                for result in results {
                    let folder = result.0.clone();
                    if tree.folded.apply(result, generation) {
                        tree.probe_landed(&folder, generation, &mut again);
                    }
                }
                tree.rebuild();
                cx.notify();
                shell.recheck_badges(again, cx);
            });
        })
        .detach();
    }

    fn probe_landed(&mut self, folder: &Path, generation: u64, out: &mut Rechecks) {
        let links = self.folded.links_of(folder);
        let via = self.folded.via_links_of(folder);
        let links_changed = self.badges.folded(folder, links, via);
        out.follow_disk |= links_changed;
        out.push(folder, self.badges.recheck(generation, folder, links.iter()));
    }

    pub(super) fn toggle_unlisted_state(&mut self, folder: &Path) {
        if self.unlisted_open.remove(folder) {
            self.unlisted_closed.retain(|p| !same_path(p, folder));
            self.unlisted_closed.insert(folder.to_path_buf());
        } else {
            self.unlisted_closed.retain(|p| !same_path(p, folder));
            self.unlisted_open.insert(folder.to_path_buf());
        }
    }

    pub(super) fn reveal_unlisted_on_fetch(&mut self, folder: &Path, target: &Path) {
        if !self.unlisted_closed.iter().any(|p| same_path(p, folder)) {
            self.reveal_unlisted_in_folder(folder, target);
        }
    }

    pub(super) fn unlisted_revealed(&mut self, parent: &Path, item: &Path) -> bool {
        let is_listed = self.find_folder_rows(parent).is_some_and(|listing| {
            listing
                .entries
                .iter()
                .any(|e| same_path(&e.path, item) && !listing.is_unlisted(e))
        });
        if !is_listed {
            self.unlisted_closed.retain(|p| !same_path(p, parent));
        }
        self.reveal_unlisted_in_folder(parent, item)
    }

    pub(super) fn remap_unlisted(&mut self, moves_str: &[(String, String)], twins: &CaseTwins) {
        self.unlisted_open = self
            .unlisted_open
            .iter()
            .map(|p| PathBuf::from(twins.moved_path(&p.to_string_lossy(), moves_str)))
            .collect();
        self.unlisted_closed = self
            .unlisted_closed
            .iter()
            .map(|p| PathBuf::from(twins.moved_path(&p.to_string_lossy(), moves_str)))
            .collect();
    }

    pub(super) fn retain_unlisted(&mut self) {
        let roots = &self.roots;
        let outside = self.outside.as_deref();
        let keep = |p: &PathBuf| roots.root_for(p).is_some() || outside.is_some_and(|r| p.starts_with(r));
        self.unlisted_open.retain(keep);
        self.unlisted_closed.retain(keep);
    }
}

fn insert_relative(
    old: &[library::Entry],
    new: &mut Vec<library::Entry>,
    old_ix: usize,
    entry: library::Entry,
) {
    let pos = old[..old_ix]
        .iter()
        .rev()
        .find_map(|prev| {
            new.iter()
                .position(|e| same_path(&e.path, &prev.path))
                .map(|ix| ix + 1)
        })
        .or_else(|| {
            old[old_ix + 1..].iter().find_map(|next| {
                new.iter().position(|e| same_path(&e.path, &next.path))
            })
        })
        .unwrap_or(new.len());
    new.insert(pos, entry);
}

/// Keeps rows from `previous` whose metadata could not be read in `next`,
/// and logs once for each never-seen entry left out.
pub(super) fn keep_previous_unreadable(
    previous: Option<&FolderRows>,
    next: &mut FolderRows,
) -> Vec<library::UnreadableEntry> {
    let unreadable = std::mem::take(&mut next.unreadable);
    if unreadable.is_empty() {
        return Vec::new();
    }
    let mut kept_entries: Vec<(usize, library::Entry)> = Vec::new();
    let mut kept_extras: Vec<(usize, library::Entry)> = Vec::new();
    let mut still_unreadable = Vec::new();
    let mut logged = Vec::new();

    for item in unreadable {
        if let Some(prev) = previous
            && let Some((old_ix, entry)) = prev
                .entries
                .iter()
                .enumerate()
                .find(|(_, e)| same_path(&e.path, &item.path))
        {
            kept_entries.push((old_ix, entry.clone()));
            continue;
        }
        if let Some(prev) = previous
            && let Some((old_ix, entry)) = prev
                .extra_notes
                .iter()
                .enumerate()
                .find(|(_, e)| same_path(&e.path, &item.path))
        {
            kept_extras.push((old_ix, entry.clone()));
            continue;
        }
        let already_logged = previous.is_some_and(|prev| {
            prev.unreadable.iter().any(|old| same_path(&old.path, &item.path))
        });
        if !already_logged {
            crate::log(&format!(
                "tree: skipped unreadable entry {}: {}",
                marklore_core::paths::display_path(&item.path),
                item.error
            ));
            logged.push(item.clone());
        }
        still_unreadable.push(item);
    }

    if let Some(prev) = previous {
        kept_entries.sort_by_key(|(old_ix, _)| *old_ix);
        for (old_ix, entry) in kept_entries {
            if !next.entries.iter().any(|e| same_path(&e.path, &entry.path)) {
                insert_relative(&prev.entries, &mut next.entries, old_ix, entry.clone());
            }
            if entry.directory {
                if let Some((_, info)) = prev
                    .child_indexes
                    .iter()
                    .find(|(p, _)| same_path(p, &entry.path))
                    && !next.child_indexes.keys().any(|p| same_path(p, &entry.path))
                {
                    next.child_indexes.insert(entry.path.clone(), info.clone());
                    if !next.links.child_index_dirs.iter().any(|p| same_path(p, &entry.path)) {
                        next.links.child_index_dirs.push(entry.path.clone());
                        next.links.child_index_dirs.sort();
                    }
                }
                if prev.listed_folders.iter().any(|p| same_path(p, &entry.path))
                    && !next.listed_folders.iter().any(|p| same_path(p, &entry.path))
                {
                    next.listed_folders.insert(entry.path.clone());
                }
                if let Some((_, links)) = prev
                    .links
                    .children
                    .iter()
                    .find(|(p, _)| same_path(p, &entry.path))
                    && !next.links.children.keys().any(|p| same_path(p, &entry.path))
                {
                    for link in links {
                        if prev.links.via_links.contains(&link.key) {
                            next.links.via_links.insert(link.key.clone());
                        }
                    }
                    next.links.children.insert(entry.path.clone(), links.clone());
                }
            }
            if next.index_name.is_none()
                && prev
                    .index_name
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&entry.name))
            {
                next.index_name = prev.index_name.clone();
                next.listed = prev.listed.clone();
                next.index_missing = prev.index_missing;
                next.heading = prev.heading.clone();
                next.links.own = prev.links.own.clone();
            }
        }
        kept_extras.sort_by_key(|(old_ix, _)| *old_ix);
        for (old_ix, entry) in kept_extras {
            if !next.extra_notes.iter().any(|e| same_path(&e.path, &entry.path)) {
                insert_relative(&prev.extra_notes, &mut next.extra_notes, old_ix, entry);
            }
        }
    }
    next.unreadable = still_unreadable;
    logged
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asks for a probe of `folder` as the tree does and reads it.
    fn probed(folded: &mut FoldedProbes, folder: &Path, generation: u64) -> Probe {
        folded.ask(folder, generation);
        probe(folder.to_path_buf(), &[folder.to_path_buf()])
    }

    /// Applies a probe as the tree does: kept, it files its badge.
    fn landed(folded: &mut FoldedProbes, deps: &mut BadgeDeps, result: Probe, generation: u64) -> Recheck {
        let folder = result.0.clone();
        if !folded.apply(result, generation) {
            return Recheck::Fine;
        }
        let links = folded.links_of(&folder);
        let via = folded.via_links_of(&folder);
        deps.folded(&folder, links, via);
        deps.recheck(generation, &folder, links.iter())
    }

    fn list(children: &mut HashMap<PathBuf, FolderRows>, deps: &mut BadgeDeps, root: &Path, folder: &Path) {
        let rows = FolderRows::load(root, folder, false).unwrap().0;
        deps.listed(folder, Some(&rows.links));
        children.insert(folder.to_path_buf(), rows);
    }

    fn changes(deps: &BadgeDeps, children: &HashMap<PathBuf, FolderRows>, path: &Path) -> BadgeWork {
        badge_checks_in(children, deps, &[path.to_path_buf()])
    }

    fn check_of<'a>(work: &'a BadgeWork, folder: &Path) -> &'a BadgeCheck {
        work.looks.iter().find(|c| same_path(&c.folder, folder)).expect("a check of the folder")
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marklore-tree-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Saves `text` over `path` as editors do: a temp file renamed over it.
    fn replace(path: &Path, text: &str) {
        let tmp = path.with_extension("md.tmp~");
        std::fs::write(&tmp, text).unwrap();
        std::fs::rename(&tmp, path).unwrap();
    }

    #[test]
    fn a_folded_top_folder_badge_follows_a_child_index_created_and_deleted() {
        // Review folders4 #2 (#T338): top folder P is folded and never
        // listed; its index links to ../P/child/SUMMARY.md.
        let dir = temp("folded-badge");
        let child = dir.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        std::fs::write(dir.join("SUMMARY.md"), format!("# P\n\n- [Child](../{name}/child/SUMMARY.md)\n")).unwrap();
        let children = HashMap::new();
        let mut folded = FoldedProbes::default();
        let mut deps = BadgeDeps::default();
        let first = probed(&mut folded, &dir, 1);
        assert_eq!(landed(&mut folded, &mut deps, first, 1), Recheck::Fine);
        assert_eq!(folded.indexes[&dir], ("SUMMARY.md".to_string(), 1));
        assert_eq!(folded.headings[&dir], "P");

        // Another program creates the child's index: the folded folder's
        // badge counted that file, so it is probed again.
        let index = child.join("SUMMARY.md");
        std::fs::write(&index, "- [A](a.md)\n").unwrap();
        let work = changes(&deps, &children, &index);
        assert_eq!(work.looks.len(), 1);
        assert!(same_path(&work.looks[0].folder, &dir) && work.looks[0].stale());
        let again = probed(&mut folded, &dir, 2);
        landed(&mut folded, &mut deps, again, 2);
        assert_eq!(folded.indexes[&dir], ("SUMMARY.md".to_string(), 0));
        // A note created beside it was not counted: no badge is looked at.
        assert_eq!(changes(&deps, &children, &child.join("note.md")), BadgeWork::default());
        // Saved again by replacing it: still there, nothing is probed.
        replace(&index, "- [B](b.md)\n");
        assert!(!changes(&deps, &children, &index).looks[0].stale());

        // The older of two probes finishing last does not overwrite the newer.
        let in_flight = probed(&mut folded, &dir, 3);
        std::fs::remove_file(&index).unwrap();
        let newest = probed(&mut folded, &dir, 4);
        landed(&mut folded, &mut deps, newest, 4);
        assert_eq!(landed(&mut folded, &mut deps, in_flight, 3), Recheck::Fine);
        assert_eq!(folded.indexes[&dir], ("SUMMARY.md".to_string(), 1));
        assert!(folded.pending.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_probe_under_way_looks_again_at_a_link_created_before_it_landed() {
        // Review folders5 #1 (#T352): folded root A's first probe counts
        // ../B/x.md as missing; x.md is created before the probe lands. No
        // cached badge counted it yet, so the change finds nothing then; the
        // probe, landing, sees the change received since it was asked for.
        let dir = temp("probe-race");
        let (a, b) = (dir.join("A"), dir.join("B"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("SUMMARY.md"), "# A\n\n- [X](../B/x.md)\n").unwrap();
        let children = HashMap::new();
        let mut folded = FoldedProbes::default();
        let mut deps = BadgeDeps::default();
        // The probe is asked for (generation 1) and reads the disk.
        let in_flight = probed(&mut folded, &a, 1);
        // x.md is created; the batch arrives at generation 2 while it is under way.
        let x = b.join("x.md");
        std::fs::write(&x, "# X\n").unwrap();
        deps.note(2, std::slice::from_ref(&x), true);
        assert_eq!(badge_checks_in(&children, &deps, std::slice::from_ref(&x)), BadgeWork::default());
        // The probe lands with x.md missing: the change since is looked at,
        // and it came, so A is probed again.
        let Recheck::Look(check) = landed(&mut folded, &mut deps, in_flight, 1) else { panic!("a look") };
        assert!(same_path(&check.folder, &a) && check.stale());
        // A listing asked for after the change sees it already.
        assert_eq!(deps.recheck(2, &a, folded.links_of(&a).iter()), Recheck::Fine);
        // A change to the folder itself while it was read: read it again.
        deps.note(3, std::slice::from_ref(&a), true);
        assert_eq!(deps.recheck(2, &a, std::iter::empty()), Recheck::Relist);
        // Nothing under way: the journal is emptied.
        deps.note(4, std::slice::from_ref(&x), false);
        assert_eq!(deps.recheck(1, &a, folded.links_of(&a).iter()), Recheck::Fine);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_journal_reads_older_requests_again() {
        // Review folders6 #7: one change at 5, then a full journal's worth
        // at 6. The change at 5 is evicted; what is kept is the newest
        // JOURNAL_MAX.
        let mut deps = BadgeDeps::default();
        let paths: Vec<PathBuf> = (0..JOURNAL_MAX + 1).map(|i| PathBuf::from(format!("/lib/n{i}.md"))).collect();
        deps.note(5, &paths[..1], true);
        deps.note(6, &paths[1..], true);
        assert_eq!(deps.journal.len(), JOURNAL_MAX);
        assert_eq!(deps.journal[0], (6, key_of(&paths[1])));
        // A request older than the evicted change missed it: read again.
        assert_eq!(deps.recheck(4, Path::new("/lib/P"), std::iter::empty()), Recheck::Relist);
        // A request at the eviction boundary did not need it, and still sees
        // the changes kept after it.
        let n1 = IndexLink { target: paths[1].clone(), key: path_key(&paths[1]), present: Some(false) };
        let n0 = IndexLink { target: paths[0].clone(), key: path_key(&paths[0]), present: Some(false) };
        assert_eq!(deps.recheck(5, Path::new("/lib/P"), std::iter::once(&n0)), Recheck::Fine);
        let Recheck::Look(check) = deps.recheck(5, Path::new("/lib/P"), std::iter::once(&n1)) else { panic!("a look") };
        assert_eq!(check.links, vec![(paths[1].clone(), Some(false))]);
        assert_eq!(deps.recheck(6, Path::new("/lib/P"), std::iter::once(&n1)), Recheck::Fine);
    }

    #[test]
    fn two_spellings_of_a_folded_root_share_one_probe_generation() {
        // Review folders5 #5: an older probe under the configured spelling
        // lands after a newer one under the watcher's spelling.
        let mut folded = FoldedProbes::default();
        let (configured, reported) = (PathBuf::from("/Lib/Notes"), PathBuf::from("/lib/notes"));
        folded.ask(&configured, 1);
        folded.ask(&reported, 2);
        let result = |p: &Path, missing| (p.to_path_buf(), Some((("SUMMARY.md".to_string(), missing), Vec::new())), None, HashSet::new());
        assert!(folded.apply(result(&reported, 0), 2));
        assert!(!folded.apply(result(&configured, 3), 1));
        assert_eq!(folded.indexes.len(), 1);
        assert_eq!(folded.indexes[&reported], ("SUMMARY.md".to_string(), 0));
        assert!(folded.pending.is_empty());
    }

    #[test]
    fn links_across_folders_are_checked_where_the_change_is() {
        // #T335: the top index links into an open grandchild folder and to
        // an index two levels down; review folders4 #1: an atomic save of a
        // counted index changes no badge and reads no index.
        let dir = temp("cross-badge");
        let p = dir.join("P");
        let sub = p.join("sub");
        std::fs::create_dir_all(sub.join("deep")).unwrap();
        std::fs::write(dir.join("SUMMARY.md"), "# Top\n\n- [P](P/)\n- [X](P/sub/x.md)\n- [Deep](P/sub/deep/SUMMARY.md)\n").unwrap();
        std::fs::write(p.join("SUMMARY.md"), "- [Sub](sub/)\n").unwrap();
        std::fs::write(sub.join("SUMMARY.md"), "- [Y](y.md)\n").unwrap();
        let mut children = HashMap::new();
        let mut deps = BadgeDeps::default();
        for folder in [dir.clone(), p.clone(), sub.clone()] {
            list(&mut children, &mut deps, &dir, &folder);
        }
        assert_eq!(children[&dir].index_missing, 2);

        // A note created in the open grandchild: only the top index counted it.
        let x = sub.join("x.md");
        std::fs::write(&x, "# X\n").unwrap();
        let found = changes(&deps, &children, &x);
        assert_eq!(found.looks.len(), 1);
        assert!(same_path(&found.looks[0].folder, &dir) && found.looks[0].stale());
        // The index two levels down created: the same.
        let deep = sub.join("deep").join("SUMMARY.md");
        std::fs::write(&deep, "- [Z](z.md)\n").unwrap();
        assert!(check_of(&changes(&deps, &children, &deep), &dir).stale());
        list(&mut children, &mut deps, &dir, &dir);
        assert_eq!(children[&dir].index_missing, 0);
        // Saved by a temp file renamed over it: counted, still there, so
        // the top folder is not listed again.
        replace(&deep, "- [Z](z.md)\n- [W](w.md)\n");
        let found = changes(&deps, &children, &deep);
        assert!(found.relist.is_empty() && !check_of(&found, &dir).stale());
        // The open folder's own index replaced: no badge counted it.
        replace(&sub.join("SUMMARY.md"), "- [Y](y.md)\n- [V](v.md)\n");
        assert_eq!(changes(&deps, &children, &sub.join("SUMMARY.md")), BadgeWork::default());
        // The folder renamed away: it is read again (gone), and every entry
        // under it is checked in each index above that counted one.
        let found = changes(&deps, &children, &sub);
        assert_eq!(found.relist, vec![sub.clone()]);
        assert_eq!(check_of(&found, &dir).links.len(), 2);
        assert_eq!(check_of(&found, &p).links.len(), 1);
        // Once dropped from the cache, its badges are no longer filed.
        children.remove(&sub);
        deps.listed(&sub, None);
        assert!(changes(&deps, &children, &sub).relist.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_replaced_by_rename_is_read_again() {
        // Review folders5 #4: open folder A links to a missing note in B. A
        // is renamed away and a prepared folder with another index renamed
        // to A; neither name is an entry an index counted.
        let dir = temp("replaced");
        let (a, b, prepared) = (dir.join("A"), dir.join("B"), dir.join("prep"));
        for f in [&a, &b, &prepared] {
            std::fs::create_dir_all(f).unwrap();
        }
        std::fs::write(a.join("SUMMARY.md"), "- [N](../B/n.md)\n").unwrap();
        std::fs::write(prepared.join("SUMMARY.md"), "- [M](m.md)\n- [L](l.md)\n").unwrap();
        let mut children = HashMap::new();
        let mut deps = BadgeDeps::default();
        list(&mut children, &mut deps, &dir, &dir);
        list(&mut children, &mut deps, &dir, &a);
        assert_eq!(children[&a].index_missing, 1);
        let old = dir.join("A-old");
        std::fs::rename(&a, &old).unwrap();
        std::fs::rename(&prepared, &a).unwrap();
        // Both names of both renames, as the watcher reports them.
        let changed = [a.clone(), old.clone(), prepared.clone(), a.clone()];
        let work = badge_checks_in(&children, &deps, &changed);
        assert_eq!(work.relist, vec![a.clone()]);
        // Read again, it shows the new index's badge.
        list(&mut children, &mut deps, &dir, &a);
        assert_eq!(children[&a].index_missing, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_closed_child_badge_lists_its_parent_again() {
        let dir = temp("closed-badge");
        let a = dir.join("A");
        std::fs::create_dir_all(dir.join("B")).unwrap();
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("SUMMARY.md"), "- [Elsewhere](../B/n.md)\n").unwrap();
        let mut children = HashMap::new();
        let mut deps = BadgeDeps::default();
        list(&mut children, &mut deps, &dir, &dir);
        let n = dir.join("B").join("n.md");
        std::fs::write(&n, "# N\n").unwrap();
        let found = changes(&deps, &children, &n);
        assert_eq!(found.looks.len(), 1);
        assert!(same_path(&found.looks[0].folder, &dir) && found.looks[0].stale());
        // Once A is listed, its own listing shows the badge.
        list(&mut children, &mut deps, &dir, &a);
        let found = changes(&deps, &children, &n);
        assert_eq!(found.looks.len(), 1);
        assert!(same_path(&found.looks[0].folder, &a));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_hits_its_own_path_and_what_lies_under_it() {
        let changed = HashSet::from(["d:/lib/p/sub".to_string()]);
        assert!(hit("d:/lib/p/sub", &changed));
        assert!(hit("d:/lib/p/sub/x.md", &changed));
        assert!(!hit("d:/lib/p/subx.md", &changed));
        assert!(!hit("d:/lib/p", &changed));
        // The index finds the same, and only those.
        let mut deps = BadgeDeps::default();
        let link = |p: &str| IndexLink { target: PathBuf::from(p), key: path_key(Path::new(p)), present: Some(false) };
        let links = [link("/lib/p/sub"), link("/lib/p/sub/x.md"), link("/lib/p/subx.md"), link("/lib/p/sub0")];
        deps.folded(Path::new("/lib/q"), &links, None);
        let found: Vec<_> = deps.under("/lib/p/sub").filter_map(|d| d.link.as_ref()).map(|(p, _)| p.clone()).collect();
        assert_eq!(found, vec![PathBuf::from("/lib/p/sub"), PathBuf::from("/lib/p/sub/x.md")]);
    }

    #[test]
    fn folder_confirmed_absent_distinguishes_missing_and_file_from_permission_error() {
        let dir = temp("confirmed-absent");
        let existing = dir.join("sub");
        std::fs::create_dir_all(&existing).unwrap();
        let file = dir.join("file.md");
        std::fs::write(&file, "# File\n").unwrap();
        assert!(!folder_confirmed_absent(&existing));
        assert!(folder_confirmed_absent(&dir.join("missing")));
        assert!(folder_confirmed_absent(&file));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = dir.join("locked");
            let deep = locked.join("deep");
            std::fs::create_dir_all(&deep).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            if std::fs::symlink_metadata(&deep).is_err() {
                assert!(!folder_confirmed_absent(&deep));
            }
            let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_dir_ancestor_is_detected_under_root() {
        let dir = temp("via-link");
        let lib = dir.join("lib");
        let outside = dir.join("outside");
        let normal = lib.join("normal");
        std::fs::create_dir_all(&normal).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, lib.join("shared")).unwrap();
        let mut cache = HashMap::new();
        assert!(has_link_ancestor_under(&lib, &lib.join("shared").join("n.md"), &mut cache));
        assert!(!has_link_ancestor_under(&lib, &normal.join("n.md"), &mut cache));
        assert!(!has_link_ancestor_under(&lib, &outside.join("n.md"), &mut cache));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_seen_entries_keep_their_rows_and_folder_badges() {
        let dir = PathBuf::from("lib");
        let mk_entry = |name: &str, directory: bool| library::Entry {
            path: dir.join(name),
            name: name.into(),
            label: name.into(),
            directory,
            depth: 0,
            excerpt: None,
            page_count: None,
        };
        let sub = dir.join("sub");
        let sub_link = IndexLink {
            target: sub.join("missing.md"),
            key: path_key(&sub.join("missing.md")),
            present: Some(false),
        };
        let prev = FolderRows {
            entries: vec![mk_entry("first.md", false), mk_entry("sub", true), mk_entry("last.md", false)],
            child_indexes: HashMap::from([(sub.clone(), ("SUMMARY.md".into(), 1))]),
            listed_folders: HashSet::from([sub.clone()]),
            links: FolderLinks {
                children: HashMap::from([(sub.clone(), vec![sub_link.clone()])]),
                ..FolderLinks::default()
            },
            ..FolderRows::default()
        };
        let mut next = FolderRows {
            entries: vec![mk_entry("last.md", false)],
            unreadable: vec![library::UnreadableEntry {
                name: "sub".into(),
                path: sub.clone(),
                error: "denied".into(),
            }],
            ..FolderRows::default()
        };

        let logged = keep_previous_unreadable(Some(&prev), &mut next);
        assert!(logged.is_empty());
        let names: Vec<_> = next.entries.iter().map(|e| e.name.as_str()).collect();
        // `first.md` was absent from both `entries` and `unreadable`, so it disappears.
        assert_eq!(names, ["sub", "last.md"]);
        assert_eq!(next.child_indexes.get(&sub), Some(&("SUMMARY.md".into(), 1)));
        assert!(next.listed_folders.contains(&sub));
        assert_eq!(next.links.children.get(&sub), Some(&vec![sub_link]));
        assert!(next.unreadable.is_empty());
    }

    #[test]
    fn unreadable_unseen_entry_is_left_out_and_logged_once() {
        let dir = PathBuf::from("lib");
        let mk_entry = |name: &str| library::Entry {
            path: dir.join(name),
            name: name.into(),
            label: name.into(),
            directory: false,
            depth: 0,
            excerpt: None,
            page_count: None,
        };
        let bad = library::UnreadableEntry {
            name: "bad.md".into(),
            path: dir.join("bad.md"),
            error: "denied".into(),
        };
        let mut first = FolderRows {
            entries: vec![mk_entry("kept.md")],
            unreadable: vec![bad.clone()],
            ..FolderRows::default()
        };
        let logged_first = keep_previous_unreadable(None, &mut first);
        assert_eq!(logged_first, vec![bad.clone()]);
        assert_eq!(first.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["kept.md"]);
        assert_eq!(first.unreadable, vec![bad.clone()]);

        let mut second = FolderRows {
            entries: vec![mk_entry("kept.md")],
            unreadable: vec![bad.clone()],
            ..FolderRows::default()
        };
        let logged_second = keep_previous_unreadable(Some(&first), &mut second);
        assert!(logged_second.is_empty());
        assert_eq!(second.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["kept.md"]);
        assert_eq!(second.unreadable, vec![bad]);
    }
}
