//! The start page's table of contents (Electron `src/start-contents.js`):
//! with a library open, each library folder is one row wrapping what the
//! folder's index (`_目录.md`, `SUMMARY.md`) lists, in its order and nesting,
//! drawn with the index view's shared row chrome (`indexrow.rs`). Pages the
//! index leaves out come under "未列入目录"; a folder without an index lists
//! its notes and subfolders. Read-only. Folders are read when first opened,
//! off the UI thread, never all at once; folds are remembered
//! (`marklore-gate.start-folds`, beside the session; not in scripted runs).

use std::borrow::Cow;
#[cfg(feature = "shot")]
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gpui::prelude::*;
#[cfg(feature = "shot")]
use gpui::{Bounds, Pixels, canvas};
use gpui::{
    AnyElement, App, Context, Entity, EntityId, FocusHandle, ListAlignment, ListState, MouseButton,
    SharedString, Subscription, WeakEntity, Window, div, list, px,
};
use marklore_core::index_list::{FolderNames, IndexListEntry};
use marklore_core::library;
use marklore_core::linktarget::LinkTarget;
use marklore_core::treeops;

use crate::editor::OpenDisposition;
use crate::foldguide::{self, RowGuides, SlotGuide};
use crate::indexrow;
use crate::linkpreview::{ContentsRow, NotePeek};
use crate::shell::Shell;
use crate::shell_style::{radius, space, start as css, ui_font};

/// Read again when shown after this long (the library changes on disk).
const FRESH_SECS: u64 = 2;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    /// A folder: read when opened; a click opens its index page.
    Folder(PathBuf),
    /// A note, or a page an index links deeper ("a/b.md").
    Note(PathBuf),
    /// An existing deep link the library cannot manage as a tree entry.
    LinkedNote(PathBuf),
    /// An index entry whose page is not there.
    Missing,
    /// An index entry whose target matches more than one entry in letter case.
    Ambiguous,
    /// An index entry whose folder could not be read.
    Unreadable,
    /// The pages an index leaves out.
    Group,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Node {
    pub kind: Kind,
    pub title: String,
    pub children: Vec<Node>,
    pub page_count: Option<usize>,
}

impl Kind {
    fn menu_target(&self) -> Option<(PathBuf, bool)> {
        match self {
            Self::Folder(p) => Some((p.clone(), true)),
            Self::Note(p) => Some((p.clone(), false)),
            Self::LinkedNote(_) | Self::Missing | Self::Ambiguous | Self::Unreadable | Self::Group => None,
        }
    }
}

impl Node {
    fn key(&self, parent: &str) -> String {
        match &self.kind {
            Kind::Folder(p) => format!("folder:{}", lower(p)),
            Kind::Note(p) | Kind::LinkedNote(p) => format!("note:{}", lower(p)),
            Kind::Missing => format!("missing:{parent}:{}", self.title),
            Kind::Ambiguous => format!("ambiguous:{parent}:{}", self.title),
            Kind::Unreadable => format!("unreadable:{parent}:{}", self.title),
            Kind::Group => format!("group:{parent}"),
        }
    }
}

fn lower(p: &Path) -> String {
    crate::ai_settings::plain(p).replace('\\', "/").to_lowercase()
}

/// The note under `folder` that a link of its index names, as the link spells it;
/// None for a site, an anchor, a folder or a way out.
fn spelled_note(folder: &Path, target: &LinkTarget) -> Option<PathBuf> {
    let parts = target.parts()?;
    treeops::is_markdown_path(parts.last()?).then(|| parts.iter().fold(folder.to_path_buf(), |p, part| p.join(part)))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FolderData {
    pub heading: Option<String>,
    pub rows: Vec<Node>,
}

/// The rows and optional index heading of one folder (Electron `folderRows`).
pub(crate) fn folder_data(folder: &Path) -> std::io::Result<FolderData> {
    let mut folders = treeops::Listings::default();
    let listing = library::list_in(&mut folders, folder, folder, false)?;
    let entries = listing.entries;
    let items: Vec<&library::Entry> = entries
        .iter()
        .filter(|e| !treeops::is_index_name(&e.name) && (e.directory || treeops::is_markdown_path(&e.name)))
        .collect();
    let as_node = |e: &library::Entry, title: Option<&str>| {
        let title = title.filter(|t| !t.trim().is_empty()).map(str::to_string);
        if e.directory {
            // A folder goes by its own index heading (else its disk name),
            // never by the entry text that lists it.
            Node { kind: Kind::Folder(e.path.clone()), title: e.label.clone(), children: Vec::new(), page_count: e.page_count }
        } else {
            let own = if e.label != e.name { e.label.clone() } else { treeops::base_name(&e.name).to_string() };
            Node { kind: Kind::Note(e.path.clone()), title: title.unwrap_or(own), children: Vec::new(), page_count: None }
        }
    };
    let names = FolderNames::new(items.iter().map(|e| e.name.as_str()));
    let mut listed = vec![false; items.len()];
    let mut rows = Vec::new();
    let heading = listing.index.as_ref()
        .and_then(|page| treeops::leading_heading(&page.source))
        .map(|h| h.title)
        .filter(|t| !t.trim().is_empty());
    if let Some(page) = &listing.index {
        let entries = &page.entries;
        fn build(
            folders: &mut treeops::Listings,
            entry: &IndexListEntry, entries: &[IndexListEntry], folder: &Path,
            items: &[&library::Entry], names: &FolderNames, listed: &mut [bool],
            as_node: &dyn Fn(&library::Entry, Option<&str>) -> Node,
        ) -> Node {
            let kids: Vec<Node> = entry.children
                .iter()
                .map(|&c| build(folders, &entries[c], entries, folder, items, names, listed, as_node))
                .collect();
            if let Some(name) = entry.name.as_deref() {
                match names.resolve(name) {
                    marklore_core::index_list::FolderMatch::One(ix) => {
                        if let Some(idx_name) =
                            marklore_core::index_list::explicit_folder_index_name(&entry.href)
                        {
                            match library::resolve_path_on_disk_in(
                                folders,
                                Some(folder),
                                &items[ix].path.join(&idx_name),
                            ) {
                                marklore_core::index_list::FolderMatch::Ambiguous => {
                                    return Node {
                                        kind: Kind::Ambiguous,
                                        title: entry.title.clone(),
                                        children: kids,
                                        page_count: None,
                                    };
                                }
                                marklore_core::index_list::FolderMatch::Unreadable => {
                                    return Node {
                                        kind: Kind::Unreadable,
                                        title: entry.title.clone(),
                                        children: kids,
                                        page_count: None,
                                    };
                                }
                                marklore_core::index_list::FolderMatch::One(_)
                                | marklore_core::index_list::FolderMatch::None => {}
                            }
                        }
                        listed[ix] = true;
                        let mut node = as_node(items[ix], Some(&entry.title));
                        node.children = kids;
                        return node;
                    }
                    marklore_core::index_list::FolderMatch::Ambiguous => {
                        return Node { kind: Kind::Ambiguous, title: entry.title.clone(), children: kids, page_count: None };
                    }
                    marklore_core::index_list::FolderMatch::Unreadable => {
                        return Node { kind: Kind::Unreadable, title: entry.title.clone(), children: kids, page_count: None };
                    }
                    marklore_core::index_list::FolderMatch::None => {}
                }
            }
            // A folder deeper than a direct child (`a/b/_目录.md`) goes by its
            // own heading, else its disk name; a missing one keeps the entry text.
            match library::linked_folder_with_count_in(folders, folder, &entry.href) {
                marklore_core::index_list::FolderMatch::One((dir, name, page_count)) => {
                    return Node { kind: Kind::Folder(dir), title: name, children: kids, page_count };
                }
                marklore_core::index_list::FolderMatch::Ambiguous => {
                    return Node { kind: Kind::Ambiguous, title: entry.title.clone(), children: kids, page_count: None };
                }
                marklore_core::index_list::FolderMatch::Unreadable => {
                    return Node { kind: Kind::Unreadable, title: entry.title.clone(), children: kids, page_count: None };
                }
                marklore_core::index_list::FolderMatch::None => {}
            }
            let title = entry.title.clone();
            let resolved = spelled_note(folder, &entry.address.target).and_then(|spelled| {
                match library::resolve_path_on_disk_in(folders, Some(folder), &spelled) {
                    marklore_core::index_list::FolderMatch::One(real) if real.is_file() => {
                        return Some(Kind::Note(real));
                    }
                    marklore_core::index_list::FolderMatch::Ambiguous => {
                        return Some(Kind::Ambiguous);
                    }
                    marklore_core::index_list::FolderMatch::Unreadable => {
                        return Some(Kind::Unreadable);
                    }
                    _ => {}
                }
                if spelled.is_file() {
                    return Some(Kind::LinkedNote(spelled));
                }
                None
            });
            match resolved {
                Some(kind) => Node { kind, title, children: kids, page_count: None },
                None => Node { kind: Kind::Missing, title, children: kids, page_count: None },
            }
        }
        for root in entries.iter().filter(|e| e.parent.is_none()) {
            rows.push(build(&mut folders, root, entries, folder, &items, &names, &mut listed, &as_node));
        }
    }
    // `library::list` already puts folders first, then names in order.
    let rest: Vec<Node> = items.iter().zip(&listed).filter(|(_, l)| !**l).map(|(e, _)| as_node(e, None)).collect();
    if listing.index.is_none() {
        rows.extend(rest);
    } else if !rest.is_empty() {
        rows.push(Node { kind: Kind::Group, title: "未列入目录".into(), children: rest, page_count: None }); // i18n-key
    }
    Ok(FolderData { heading, rows })
}

/// The rows of one folder (Electron `folderRows`).
#[cfg(test)]
pub(crate) fn folder_rows(folder: &Path) -> std::io::Result<Vec<Node>> {
    folder_data(folder).map(|d| d.rows)
}

enum Loaded {
    Loading,
    Ready {
        heading: Option<String>,
        rows: Rc<Vec<Node>>,
        at: Instant,
        disk_gen: u64,
        stale: bool,
        refreshing: bool,
    },
    Failed {
        disk_gen: u64,
    },
}

/// What a click on a row asks the shell for.
#[derive(Clone)]
pub(crate) enum Open {
    Note(PathBuf),
    Folder(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FlatRow {
    pub id_path: String,
    pub fold_key: String,
    pub level: usize,
    pub kind: Kind,
    pub title: String,
    pub expandable: bool,
    pub closed: bool,
    pub count: usize,
    pub unlisted: bool,
    pub ancestor_rails: Vec<(usize, String)>,
    pub top_pad: f32,
}

#[cfg(feature = "shot")]
#[derive(Default)]
struct StartShotBounds {
    rows: HashMap<String, Bounds<Pixels>>,
    twisties: HashMap<String, Bounds<Pixels>>,
    rails: HashMap<String, Bounds<Pixels>>,
}

#[derive(Default)]
struct FoldWriter {
    latest: AtomicU64,
    io: Mutex<()>,
}

impl FoldWriter {
    fn next_seq(&self) -> u64 {
        self.latest.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn write_if_latest(&self, seq: u64, path: &Path, text: &str) -> std::io::Result<bool> {
        let _guard = self.io.lock().unwrap_or_else(|e| e.into_inner());
        if self.latest.load(Ordering::Acquire) != seq {
            return Ok(false);
        }
        crate::settings::write_atomic(path, text.as_bytes())?;
        Ok(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartAction {
    OpenFile,
    OpenFolder,
    NewNote,
    OpenShowcase,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartFocus {
    Action(StartAction),
    ClearRecent,
    Recent(usize),
    Row(String),
}

impl StartFocus {
    #[cfg(feature = "shot")]
    fn id_str(&self) -> String {
        match self {
            Self::Action(StartAction::OpenFile) => "action:open".to_string(),
            Self::Action(StartAction::OpenFolder) => "action:folder".to_string(),
            Self::Action(StartAction::NewNote) => "action:new".to_string(),
            Self::Action(StartAction::OpenShowcase) => "action:showcase".to_string(),
            Self::ClearRecent => "recent:clear".to_string(),
            Self::Recent(i) => format!("recent:{i}"),
            Self::Row(fk) => format!("row:{fk}"),
        }
    }
}

pub(crate) fn start_focus_order(library: bool, recent_len: usize, rows: &[FlatRow]) -> Vec<StartFocus> {
    let mut order = Vec::with_capacity(4 + usize::from(recent_len > 0) + recent_len + rows.len());
    order.push(StartFocus::Action(StartAction::OpenFile));
    order.push(StartFocus::Action(StartAction::OpenFolder));
    order.push(StartFocus::Action(StartAction::NewNote));
    if !library {
        order.push(StartFocus::Action(StartAction::OpenShowcase));
    }
    if recent_len > 0 {
        order.push(StartFocus::ClearRecent);
    }
    for i in 0..recent_len {
        order.push(StartFocus::Recent(i));
    }
    for r in rows {
        order.push(StartFocus::Row(r.fold_key.clone()));
    }
    order
}

pub(crate) fn step_start_tab(
    order: &[StartFocus],
    current: Option<&StartFocus>,
    back: bool,
) -> Option<StartFocus> {
    use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
    let cur = current.and_then(|c| order.iter().position(|x| x == c));
    step_list_cursor(cur, ListStep::By(if back { -1 } else { 1 }), order.len(), |_| true, ListEdge::Wrap)
        .map(|ix| order[ix].clone())
}

pub(crate) fn step_start_arrow(
    current: Option<&StartFocus>,
    key: &str,
    library: bool,
    recent_len: usize,
    rows: &[FlatRow],
) -> Option<StartFocus> {
    let actions: &[StartAction] = if library {
        &[
            StartAction::OpenFile,
            StartAction::OpenFolder,
            StartAction::NewNote,
        ]
    } else {
        &[
            StartAction::OpenFile,
            StartAction::OpenFolder,
            StartAction::NewNote,
            StartAction::OpenShowcase,
        ]
    };
    let last_action = *actions.last().expect("non-empty actions");
    match current {
        None => match key {
            "down" => {
                if recent_len > 0 {
                    Some(StartFocus::Recent(0))
                } else if let Some(first) = rows.first() {
                    Some(StartFocus::Row(first.fold_key.clone()))
                } else {
                    Some(StartFocus::Action(StartAction::OpenFile))
                }
            }
            "up" => {
                if let Some(last) = rows.last() {
                    Some(StartFocus::Row(last.fold_key.clone()))
                } else if recent_len > 0 {
                    Some(StartFocus::Recent(recent_len - 1))
                } else {
                    Some(StartFocus::Action(last_action))
                }
            }
            _ => None,
        },
        Some(StartFocus::Action(a)) => {
            let ix = actions.iter().position(|x| x == a).unwrap_or(0);
            if library {
                match key {
                    "left" => Some(StartFocus::Action(actions[ix.saturating_sub(1)])),
                    "right" => Some(StartFocus::Action(actions[(ix + 1).min(actions.len() - 1)])),
                    _ => None,
                }
            } else {
                match key {
                    "up" => Some(StartFocus::Action(actions[ix.saturating_sub(1)])),
                    "down" => {
                        if ix + 1 < actions.len() {
                            Some(StartFocus::Action(actions[ix + 1]))
                        } else if recent_len > 0 {
                            Some(StartFocus::Recent(0))
                        } else {
                            Some(StartFocus::Action(actions[ix]))
                        }
                    }
                    _ => None,
                }
            }
        }
        Some(StartFocus::ClearRecent) => match key {
            "down" => (recent_len > 0).then_some(StartFocus::Recent(0)),
            "up" => {
                if !library {
                    Some(StartFocus::Action(last_action))
                } else {
                    Some(StartFocus::ClearRecent)
                }
            }
            _ => None,
        },
        Some(StartFocus::Recent(i)) => {
            if recent_len == 0 {
                return None;
            }
            match key {
                "up" => {
                    if *i > 0 {
                        Some(StartFocus::Recent(i - 1))
                    } else if !library {
                        Some(StartFocus::Action(last_action))
                    } else {
                        Some(StartFocus::Recent(0))
                    }
                }
                "down" => Some(StartFocus::Recent((*i + 1).min(recent_len - 1))),
                _ => None,
            }
        }
        Some(StartFocus::Row(fk)) => {
            use crate::ctxmenu::{ListEdge, ListStep};
            use crate::indexrow::HorizontalStep;
            let h = HierarchyList::from_rows(project_start_rows(rows, false));
            match key {
                "up" | "down" => h
                    .step_cursor(h.index_of_id(fk), ListStep::By(if key == "down" { 1 } else { -1 }), ListEdge::Clamp)
                    .and_then(|i| h.row(i))
                    .map(|r| StartFocus::Row(r.id.clone())),
                "left" | "right" => match h.step_horizontal(h.index_of_id(fk)?, key == "right", false) {
                    HorizontalStep::Focus(next) => Some(StartFocus::Row(h.row(next)?.id.clone())),
                    _ => None,
                },
                _ => None,
            }
        }
    }
}

use crate::indexrow::{Disclosure, HierarchyList, HierarchyRow, RowRole};

fn project_start_rows(rows: &[FlatRow], with_header: bool) -> Vec<HierarchyRow> {
    with_header
        .then(|| HierarchyRow::meta("", "start:header", 0, RowRole::Passive))
        .into_iter()
        .chain(rows.iter().map(|r| {
            HierarchyRow::node(
                r.fold_key.clone(),
                format!("{}:{}", r.id_path, r.fold_key),
                r.level.saturating_sub(1),
                Disclosure::from_state(r.expandable, r.closed),
                Some(r.fold_key.clone()),
                if r.kind == Kind::Group { RowRole::Group } else { RowRole::Item },
            )
        }))
        .collect()
}

fn extract_start_descendants(rows: &[FlatRow], key: &str) -> Option<(usize, Vec<FlatRow>)> {
    let h = HierarchyList::from_rows(project_start_rows(rows, false));
    let (anchor_ix, range) = h.descendant_range_by_fold_key(key)?;
    Some((anchor_ix, rows[range].to_vec()))
}

pub(crate) struct StartContents {
    focus: FocusHandle,
    kb_focus: Option<StartFocus>,
    roots: Vec<PathBuf>,
    recent_shown: Vec<PathBuf>,
    /// The headings of the index pages among them, which name them.
    recent_headings: HashMap<PathBuf, String>,
    shell_weak: Option<WeakEntity<Shell>>,
    folds: HashMap<String, bool>,
    fold_writer: Arc<FoldWriter>,
    loaded: HashMap<String, (PathBuf, Loaded)>,
    disk_gen: u64,
    flat_rows: Vec<FlatRow>,
    hierarchy: HierarchyList,
    rows_dirty: bool,
    list_initialized: bool,
    list: ListState,
    smooth: Rc<crate::smooth_scroll::SmoothScroller>,
    scrollbar: Rc<crate::scrollbar::Scrollbar>,
    /// Hidden since last drawn: folders shown again are read again.
    stale: bool,
    guides: Rc<RowGuides>,
    /// The preview card, and the row it is open for: that row stays lit.
    peek: Option<(Entity<NotePeek>, Subscription)>,
    peek_open: Option<String>,
    on_open: Option<Rc<dyn Fn(Open, OpenDisposition, &mut Window, &mut App)>>,
    fold_clips: HashMap<crate::motion::FoldKey, Vec<FlatRow>>,
    pending_expand_key: Option<String>,
    fold_rev: u64,
    last_had_library: Option<bool>,
    nav_size: f32,
    cached_vp_h: f32,
    #[cfg(feature = "shot")]
    shot_bounds: Rc<RefCell<StartShotBounds>>,
}

fn folds_path() -> PathBuf {
    crate::desktop::data_path("marklore-gate.start-folds")
}

fn node_target(node: &Node) -> Option<String> {
    match &node.kind {
        Kind::Folder(p) | Kind::Note(p) | Kind::LinkedNote(p) => Some(library::exact_path_key(p)),
        Kind::Missing | Kind::Ambiguous | Kind::Unreadable | Kind::Group => None,
    }
}

fn node_children(node: &Node) -> Vec<&Node> {
    node.children.iter().collect()
}

/// What an open folder lists: the pages `nested` under its entry, then its `own` rows without
/// the pages `listed` already.
fn merge_folder_children(nested: &[Node], own: &[Node], listed: &HashSet<String>) -> Vec<Node> {
    fn left(rows: &[&Node], listed: &HashSet<String>) -> Vec<Node> {
        indexrow::rows_not_listed(rows, listed, &node_target, &node_children)
            .into_iter()
            .filter_map(|node| {
                let children = left(&node_children(node), listed);
                (node.kind != Kind::Group || !children.is_empty()).then(|| Node {
                    kind: node.kind.clone(),
                    title: node.title.clone(),
                    children,
                    page_count: node.page_count,
                })
            })
            .collect()
    }
    let own: Vec<&Node> = own.iter().collect();
    let mut all = nested.to_vec();
    all.extend(left(&own, listed));
    all
}

fn count_descendants(nodes: &[Node]) -> usize {
    nodes
        .iter()
        .filter(|n| n.kind != Kind::Group)
        .map(|n| 1 + count_descendants(&n.children))
        .sum()
}

/// `listed`: what the rows above lead to, which the folders under them leave out.
/// `get_folder` gives what is known of a folder's contents and is told whether the folder is
/// open: only an open one is worth reading.
fn flatten_subtree(
    node: &Node,
    level: usize,
    parent_key: &str,
    id_path: String,
    top_pad: f32,
    listed: &HashSet<String>,
    unlisted: bool,
    folds: &HashMap<String, bool>,
    get_folder: &mut dyn FnMut(&Path, bool) -> Option<(Option<String>, Rc<Vec<Node>>)>,
    out: &mut Vec<FlatRow>,
) {
    let start = out.len();
    let key = node.key(parent_key);
    let lazy = matches!(node.kind, Kind::Folder(_));
    let closed = folds.get(&key).copied().unwrap_or(level >= 2);
    let known = match &node.kind {
        Kind::Folder(folder) => get_folder(folder, !closed),
        _ => None,
    };
    let own_pages = if node.kind == Kind::Group { Vec::new() } else { node_children(node) };
    let listed = indexrow::also_listed(listed, &own_pages, &node_target, &node_children);
    let merged = known.as_ref().map(|(_, rows)| merge_folder_children(&node.children, rows, &listed));
    // The pages nested here leave out what moved up beside them as well.
    let beside = match &known {
        Some((_, rows)) if !closed && !node.children.is_empty() => {
            let own: Vec<&Node> = rows.iter().collect();
            indexrow::joined(&listed, indexrow::moved_up_targets(&own, &listed, &node_target, &node_children))
        }
        _ => Cow::Borrowed(&*listed),
    };
    let nested = count_descendants(&node.children);
    let count = match node.kind {
        Kind::Group => node.children.len(),
        Kind::Folder(ref folder) => {
            let own = merged.as_ref().map(|rows| count_descendants(rows) - nested);
            indexrow::closed_count(nested, own, node.page_count, &library::exact_path_key(folder), &listed)
        }
        Kind::Note(_) | Kind::LinkedNote(_) => nested,
        Kind::Missing | Kind::Ambiguous | Kind::Unreadable => 0,
    };
    let heading_override = known.and_then(|(heading, _)| heading).filter(|_| level == 1 && !closed);
    let children: Option<Vec<Node>> = if lazy {
        merged.filter(|_| !closed)
    } else if !node.children.is_empty() {
        Some(node.children.clone())
    } else {
        None
    };
    let expandable = if lazy {
        children.as_ref().is_none_or(|c| !c.is_empty())
    } else {
        !node.children.is_empty()
    };
    out.push(FlatRow {
        id_path: id_path.clone(),
        fold_key: key.clone(),
        level,
        kind: node.kind.clone(),
        title: heading_override.unwrap_or_else(|| node.title.clone()),
        expandable,
        closed,
        count,
        unlisted,
        ancestor_rails: Vec::new(),
        top_pad,
    });
    if expandable && !closed
        && let Some(kids) = children
    {
        // What a folder lists is listed, whether or not the folder itself is.
        let child_unlisted = node.kind == Kind::Group || (unlisted && !lazy);
        let siblings: Vec<&Node> = kids.iter().filter(|k| lazy && k.kind != Kind::Group).collect();
        let under_nested = indexrow::also_listed(&beside, &siblings, &node_target, &node_children);
        let under_own = indexrow::also_listed(&listed, &siblings, &node_target, &node_children);
        for (i, child) in kids.iter().enumerate() {
            flatten_subtree(
                child,
                level + 1,
                &key,
                format!("{id_path}.{i}"),
                space::S0,
                if i < node.children.len() { &under_nested } else { &under_own },
                child_unlisted,
                folds,
                get_folder,
                out,
            );
        }
    }
    if level == 1 {
        let h = HierarchyList::from_rows(project_start_rows(&out[start..], false));
        for (i, row) in out[start..].iter_mut().enumerate() {
            row.ancestor_rails = h.ancestor_rails(i);
        }
    }
}

/// The height a row of the list takes, before it is measured.
fn row_step(row: &FlatRow, ui: crate::shell_style::UiScale) -> f32 {
    ui.row_h + row.top_pad
}

impl StartContents {
    fn new(cx: &mut Context<Self>) -> Self {
        let folds = if crate::appshell::scripted() {
            HashMap::new()
        } else {
            std::fs::read_to_string(folds_path())
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        };
        let list = ListState::new(1, ListAlignment::Top, px(crate::scrollbar::OVERDRAW))
            .measure_in_idle_frames();
        let hierarchy = HierarchyList::default();
        let smooth = Rc::new(crate::smooth_scroll::SmoothScroller::for_view(
            list.clone(),
            cx.entity_id(),
        ));
        Self {
            focus: cx.focus_handle(),
            kb_focus: None,
            roots: Vec::new(),
            recent_shown: Vec::new(),
            recent_headings: HashMap::new(),
            shell_weak: None,
            folds,
            fold_writer: Arc::default(),
            loaded: HashMap::new(),
            disk_gen: 0,
            flat_rows: Vec::new(),
            hierarchy,
            rows_dirty: true,
            list_initialized: false,
            list,
            smooth,
            scrollbar: Rc::new(crate::scrollbar::Scrollbar::default()),
            stale: false,
            guides: Rc::default(),
            peek: None,
            peek_open: None,
            on_open: None,
            fold_clips: HashMap::new(),
            pending_expand_key: None,
            fold_rev: 0,
            last_had_library: None,
            nav_size: crate::shell_style::ui_scale().sm.size,
            cached_vp_h: crate::motion::FOLD_SHORT_PX,
            #[cfg(feature = "shot")]
            shot_bounds: Rc::new(RefCell::new(StartShotBounds::default())),
        }
    }

    /// The shell's contents list; a click on a page opens it in the shell.
    pub(crate) fn entity(cx: &mut Context<crate::shell::Shell>) -> gpui::Entity<Self> {
        let shell = cx.weak_entity();
        cx.new(|cx| {
            let mut s = Self::new(cx);
            s.shell_weak = Some(shell.clone());
            s.on_open = Some(Rc::new(move |open, disposition, window, cx| {
                let _ = shell.update(cx, |sh, cx| sh.open_start_entry(open, disposition, window, cx));
            }));
            s
        })
    }

    /// Updates the start page's roots and recent notes (called from `Shell::start_page`).
    pub(crate) fn sync_page(
        &mut self,
        roots: Vec<PathBuf>,
        recent: Vec<PathBuf>,
        shell: WeakEntity<Shell>,
        cx: &mut Context<Self>,
    ) {
        if roots != self.roots {
            self.roots = roots;
            self.loaded.retain(|_, (p, _)| self.roots.iter().any(|r| marklore_core::backlinks::is_within(r, p)));
            self.fold_clips.clear();
            self.pending_expand_key = None;
            self.fold_rev = self.fold_rev.wrapping_add(1);
            self.rows_dirty = true;
        }
        let changed = recent != self.recent_shown;
        if changed {
            self.recent_shown = recent;
            self.rows_dirty = true;
        }
        if changed || self.stale {
            self.read_recent_headings(cx);
        }
        self.sanitize_kb_focus();
        self.shell_weak = Some(shell);
    }

    fn read_recent_headings(&self, cx: &mut Context<Self>) {
        let is_index = |p: &&PathBuf| p.file_name().and_then(|n| n.to_str()).is_some_and(treeops::is_index_name);
        let pages: Vec<PathBuf> = self.recent_shown.iter().filter(is_index).cloned().collect();
        if pages.is_empty() {
            return;
        }
        let shown = self.recent_shown.clone();
        cx.spawn(async move |this, cx| {
            let read = async move {
                pages.into_iter().filter_map(|p| library::file_leading_heading(&p).map(|h| (p, h))).collect()
            };
            let headings: HashMap<PathBuf, String> = cx.background_executor().spawn(read).await;
            let _ = this.update(cx, |s, cx| {
                if s.recent_shown == shown && s.recent_headings != headings {
                    s.recent_headings = headings;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Follows the preview card, for the row it is open for.
    pub(crate) fn watch_peek(&mut self, peek: &Entity<NotePeek>, cx: &mut Context<Self>) {
        if self.peek.is_some() {
            return;
        }
        let sub = cx.observe(peek, |s, peek, cx| {
            let open = peek.read(cx).contents_row(cx.entity_id()).map(str::to_owned);
            if s.peek_open != open {
                s.peek_open = open;
                cx.notify();
            }
        });
        self.peek = Some((peek.clone(), sub));
    }

    /// The preview of row `key` for the note at `path`, and whether its card
    /// is open. `list` is this page.
    fn peek_row(&self, list: EntityId, key: &str, path: &Path, cx: &App) -> Option<(ContentsRow, bool)> {
        let (peek, _) = self.peek.as_ref()?;
        let root = self.roots.iter().filter(|r| path.starts_with(r)).max_by_key(|r| r.components().count());
        let row = ContentsRow::new(peek, list, key, path, root.cloned(), cx)?;
        Some((row, self.peek_open.as_deref() == Some(key)))
    }

    fn sanitize_kb_focus(&mut self) {
        let valid = match &self.kb_focus {
            None => true,
            Some(StartFocus::Action(StartAction::OpenShowcase)) => self.roots.is_empty(),
            Some(StartFocus::Action(_)) => true,
            Some(StartFocus::ClearRecent) => !self.recent_shown.is_empty(),
            Some(StartFocus::Recent(i)) => *i < self.recent_shown.len(),
            Some(StartFocus::Row(fk)) => {
                !self.roots.is_empty() && self.flat_rows.iter().any(|r| r.fold_key == *fk)
            }
        };
        if !valid {
            self.kb_focus = None;
        }
    }

    pub(crate) fn clear_kb_focus(&mut self, cx: &mut Context<Self>) {
        if self.kb_focus.take().is_some() {
            cx.notify();
        }
    }

    /// Ends the page's glide and lets go of its scrollbar thumb: either would
    /// pull the page back from where it is put next.
    fn stop_scrolling(&self) {
        self.smooth.cancel();
        self.scrollbar.cancel(&self.list);
    }

    fn reveal_kb_focus(&self) {
        self.stop_scrolling();
        match &self.kb_focus {
            Some(StartFocus::Action(_)) | Some(StartFocus::ClearRecent) | Some(StartFocus::Recent(_)) => {
                self.hierarchy.reveal_index(0);
            }
            Some(StartFocus::Row(fk)) => {
                self.hierarchy.reveal_id(fk);
            }
            None => {}
        }
    }

    pub(crate) fn handle_key_event(
        &mut self,
        ev: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;
        if mods.alt {
            return false;
        }
        if matches!(key, "enter" | "space") && !mods.shift {
            let Some(target) = self.kb_focus.clone() else {
                return false;
            };
            self.activate_kb_focus(&target, OpenDisposition::of(mods), window, cx);
            return true;
        }
        if mods.control || mods.platform {
            return false;
        }
        if matches!((key, mods.shift), ("menu", false) | ("f10", true))
            && let Some(StartFocus::Row(fk)) = &self.kb_focus
            && let Some(i) = self.hierarchy.index_of_id(fk)
            && let Some(row) = i.checked_sub(1).and_then(|i| self.flat_rows.get(i))
            && let Some((path, is_dir)) = row.kind.menu_target()
            && let Some(shell) = self.shell_weak.clone()
        {
            let viewport = self.list.viewport_bounds();
            let in_view = || self.list.bounds_for_item(i).filter(|b| b.intersects(&viewport));
            let bounds = in_view().unwrap_or_else(|| {
                self.stop_scrolling();
                self.hierarchy.reveal_index(i);
                in_view().unwrap_or(viewport)
            });
            let pos = crate::ctxmenu::anchor_point_for_bounds(bounds);
            crate::treedialogs::defer_library_menu(shell, path, is_dir, pos, true, window, cx);
            return true;
        }
        if key == "tab" {
            let order = start_focus_order(!self.roots.is_empty(), self.recent_shown.len(), &self.flat_rows);
            if let Some(next) = step_start_tab(&order, self.kb_focus.as_ref(), mods.shift) {
                self.kb_focus = Some(next);
                self.reveal_kb_focus();
                cx.notify();
            }
            return true;
        }
        if mods.shift {
            return false;
        }
        if matches!(key, "up" | "down" | "left" | "right") {
            if matches!(key, "left" | "right")
                && let Some(StartFocus::Row(fk)) = &self.kb_focus
                && let Some(ix) = self.hierarchy.index_of_id(fk)
            {
                match self.hierarchy.step_horizontal(ix, key == "right", false) {
                    indexrow::HorizontalStep::Open(_) => {
                        self.set_closed(fk.clone(), false, cx);
                        return true;
                    }
                    indexrow::HorizontalStep::Close(_) => {
                        self.set_closed(fk.clone(), true, cx);
                        return true;
                    }
                    _ => {}
                }
            }
            let library = !self.roots.is_empty();
            if let Some(next) = step_start_arrow(
                self.kb_focus.as_ref(),
                key,
                library,
                self.recent_shown.len(),
                &self.flat_rows,
            ) {
                self.kb_focus = Some(next);
                self.reveal_kb_focus();
                cx.notify();
            }
            return true;
        }
        self.handle_key_scroll(key, window, cx)
    }

    fn activate_kb_focus(
        &mut self,
        target: &StartFocus,
        disposition: OpenDisposition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            StartFocus::Action(act) => {
                let Some(sh) = self.shell_weak.clone() else { return };
                let act = *act;
                window.defer(cx, move |w, cx| {
                    let _ = sh.update(cx, |s, cx| match act {
                        StartAction::OpenFile => s.open_files_dialog_with(disposition, w, cx),
                        StartAction::OpenFolder => s.open_folder_dialog(w, cx),
                        StartAction::NewNote => s.new_note_with(disposition, w, cx),
                        StartAction::OpenShowcase => s.open_showcase(w, cx),
                    });
                });
            }
            StartFocus::ClearRecent => {
                let Some(sh) = self.shell_weak.clone() else { return };
                self.kb_focus = None;
                window.defer(cx, move |_, cx| {
                    let _ = sh.update(cx, |s, cx| s.clear_recent(cx));
                });
                cx.notify();
            }
            StartFocus::Recent(i) => {
                let Some(sh) = self.shell_weak.clone() else { return };
                let ix = *i;
                window.defer(cx, move |w, cx| {
                    let _ = sh.update(cx, |s, cx| s.open_recent_with(ix, disposition, w, cx));
                });
            }
            StartFocus::Row(fk) => {
                let Some(row) = self.flat_rows.iter().find(|r| r.fold_key == *fk).cloned() else {
                    return;
                };
                match row.kind {
                    Kind::Note(p) | Kind::LinkedNote(p) => {
                        if let Some(f) = self.on_open.clone() {
                            window.defer(cx, move |w, cx| f(Open::Note(p), disposition, w, cx));
                        }
                    }
                    Kind::Folder(p) => {
                        if let Some(f) = self.on_open.clone() {
                            window.defer(cx, move |w, cx| f(Open::Folder(p), disposition, w, cx));
                        }
                    }
                    Kind::Group if row.expandable => {
                        self.set_closed(row.fold_key, !row.closed, cx);
                    }
                    Kind::Group | Kind::Missing | Kind::Ambiguous | Kind::Unreadable => {}
                }
            }
        }
    }

    pub(crate) fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// The start page left the window: it stops scrolling, and what is shown next time is read again.
    pub(crate) fn hidden(&mut self, cx: &mut Context<Self>) {
        if self.stale {
            return;
        }
        self.stop_scrolling();
        if let Some((peek, _)) = &self.peek {
            // Called while the window is drawn: the card goes with the next frame.
            let (peek, list) = (peek.clone(), cx.entity_id());
            cx.defer(move |cx| peek.update(cx, |p, cx| p.close_contents(Some(list), cx)));
        }
        self.stale = true;
    }

    pub(crate) fn page_scroll(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let view = f32::from(self.list.viewport_bounds().size.height);
        if view <= 0.0 {
            return;
        }
        let step = view * 0.875;
        self.smooth
            .clone()
            .scroll_by(if down { step } else { -step }, window, cx);
        cx.notify();
    }

    pub(crate) fn scroll_edge(&mut self, end: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.stop_scrolling();
        if end {
            self.list.scroll_to_end();
        } else {
            self.list.scroll_to(gpui::ListOffset::default());
        }
        cx.notify();
    }

    pub(crate) fn handle_key_scroll(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match key {
            "pageup" => self.page_scroll(false, window, cx),
            "pagedown" => self.page_scroll(true, window, cx),
            "home" => self.scroll_edge(false, window, cx),
            "end" => self.scroll_edge(true, window, cx),
            _ => return false,
        }
        true
    }

    fn start_viewport_h(&self) -> f32 {
        let h = f32::from(self.list.viewport_bounds().size.height);
        if h > 1.0 { h.max(crate::motion::FOLD_SHORT_PX) } else { self.cached_vp_h }
    }

    fn measure_descendants_h(&self, desc: &[FlatRow], row_start_ix: usize) -> f32 {
        let ui = crate::shell_style::ui_scale();
        desc.iter()
            .enumerate()
            .map(|(i, row)| {
                self.list
                    .item_span(row_start_ix + 1 + i)
                    .map(|(_, h)| f32::from(h))
                    .filter(|&h| h > 0.5)
                    .unwrap_or_else(|| row_step(row, ui))
            })
            .sum()
    }

    fn finish_fold_motions(&mut self, save_for_reversal: bool, cx: &mut Context<Self>) {
        let (ranges, _) = crate::motion::fold_finish_all(cx.entity_id(), save_for_reversal);
        if !self.fold_clips.is_empty() || self.pending_expand_key.is_some() {
            self.fold_clips.clear();
            self.pending_expand_key = None;
            self.rows_dirty = true;
        }
        let count = self.list.item_count();
        for r in &ranges {
            let lo = r.start.0.min(count);
            let hi = r.end.0.min(count);
            if lo < hi {
                self.list.remeasure_items(lo..hi);
            }
        }
        if !ranges.is_empty() || self.rows_dirty {
            cx.notify();
        }
    }

    fn set_closed(&mut self, key: String, closed: bool, cx: &mut Context<Self>) {
        let animate = crate::motion::enabled(cx);
        let owner = cx.entity_id();
        let anim_key = crate::motion::FoldKey::StartGroup(key.clone());
        let already_animating = self.fold_clips.contains_key(&anim_key);
        let collapse_snap = if !already_animating && closed && animate {
            extract_start_descendants(&self.flat_rows, &key).map(|(anchor_ix, desc)| {
                let open_h = self.measure_descendants_h(&desc, anchor_ix + 1);
                (anchor_ix, desc, open_h)
            })
        } else {
            None
        };

        self.folds.insert(key.clone(), closed);
        self.rows_dirty = true;

        let fctx = indexrow::FoldMotionCtx {
            owner,
            rev: self.fold_rev,
            mode: 0,
            viewport_h: self.start_viewport_h(),
            animate,
        };
        let snap = collapse_snap.map(|(a, d, h)| (a + 1, d, Some(h)));
        self.pending_expand_key = (!already_animating && snap.is_none() && !closed && animate).then(|| key.clone());
        let anchor_item = self.hierarchy.index_of_id(&key).unwrap_or(1);
        fctx.finish_toggle(&mut self.fold_clips, anim_key, already_animating, anchor_item, snap, closed);

        if !crate::appshell::scripted() {
            let text = serde_json::to_string(&self.folds).unwrap_or_default();
            let path = folds_path();
            let writer = self.fold_writer.clone();
            let seq = writer.next_seq();
            cx.background_executor().spawn(async move {
                let _ = writer.write_if_latest(seq, &path, &text);
            }).detach();
        }
        cx.notify();
    }

    /// Marks loaded folders and recent index headings affected by watcher events
    /// stale so the open start page refreshes off the UI thread without polling.
    pub(crate) fn on_disk_changes(
        &mut self,
        rescan: bool,
        dirs: &[PathBuf],
        notes: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        use marklore_core::backlinks::{is_within, same_path};
        if self.roots.is_empty() && self.recent_shown.is_empty() {
            return;
        }
        self.disk_gen = self.disk_gen.wrapping_add(1);
        let mut any_marked = rescan;
        let mut retry_failed = Vec::new();
        for (key, (folder, entry)) in self.loaded.iter_mut() {
            let hit = rescan
                || dirs
                    .iter()
                    .any(|d| same_path(folder, d) || is_within(folder, d) || is_within(d, folder))
                || notes
                    .iter()
                    .any(|n| n.parent().is_some_and(|p| same_path(folder, p)));
            if !hit {
                continue;
            }
            match entry {
                Loaded::Ready { stale, .. } => {
                    *stale = true;
                    any_marked = true;
                }
                Loaded::Failed { .. } => {
                    retry_failed.push(key.clone());
                    any_marked = true;
                }
                Loaded::Loading => {
                    any_marked = true;
                }
            }
        }
        for key in retry_failed {
            self.loaded.remove(&key);
        }
        if any_marked {
            self.rows_dirty = true;
            if !self.stale {
                cx.notify();
            }
        }
        if !self.stale {
            let recent_hit = rescan
                || self.recent_shown.iter().any(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(treeops::is_index_name)
                        && (notes.iter().any(|n| same_path(p, n))
                            || dirs.iter().any(|d| is_within(d, p)))
                });
            if recent_hit {
                self.read_recent_headings(cx);
            }
        }
    }

    /// The heading and rows of a folder, read in the background the first time it
    /// is `open` (and again once shown after a while or invalidated by the watcher).
    fn folder_entry(&mut self, folder: &Path, open: bool, cx: &mut Context<Self>) -> Option<(Option<String>, Rc<Vec<Node>>)> {
        let key = marklore_core::backlinks::path_key(folder);
        let cur_gen = self.disk_gen;
        let (cached, start_read) = match self.loaded.get_mut(&key) {
            Some((_, Loaded::Ready { heading, rows, at, stale, refreshing, .. })) => {
                if !open {
                    if self.stale && at.elapsed().as_secs() >= FRESH_SECS {
                        *stale = true;
                    }
                    return (!*stale).then(|| (heading.clone(), rows.clone()));
                }
                let need_read = *stale || (self.stale && at.elapsed().as_secs() >= FRESH_SECS);
                let start = need_read && !*refreshing;
                if start {
                    *refreshing = true;
                }
                (Some((heading.clone(), rows.clone())), start)
            }
            Some((_, Loaded::Loading)) => return None,
            Some((_, entry @ Loaded::Failed { .. })) => {
                let Loaded::Failed { disk_gen } = *entry else { unreachable!() };
                let start = open && (self.stale || disk_gen != cur_gen);
                if start {
                    *entry = Loaded::Loading;
                }
                (None, start)
            }
            None => {
                if open {
                    self.loaded.insert(key.clone(), (folder.to_path_buf(), Loaded::Loading));
                }
                (None, open)
            }
        };
        if start_read {
            let path = folder.to_path_buf();
            let req_gen = cur_gen;
            cx.spawn(async move |this, cx| {
                let read = path.clone();
                let result = cx.background_executor().spawn(async move { folder_data(&read) }).await;
                let _ = this.update(cx, |s, cx| {
                    let key = marklore_core::backlinks::path_key(&path);
                    let changed_during_load = s.disk_gen != req_gen;
                    let next = match result {
                        Ok(data) => {
                            let same = matches!(
                                s.loaded.get(&key),
                                Some((_, Loaded::Ready { heading: old_h, rows: old_r, .. }))
                                    if *old_h == data.heading && **old_r == data.rows
                            );
                            let at = Instant::now();
                            if same {
                                if let Some((_, Loaded::Ready { at: old, stale, refreshing, disk_gen, .. })) =
                                    s.loaded.get_mut(&key)
                                {
                                    *old = at;
                                    *disk_gen = req_gen;
                                    *refreshing = false;
                                    let was_stale = *stale;
                                    *stale = changed_during_load;
                                    if was_stale || changed_during_load {
                                        s.rows_dirty = true;
                                        cx.notify();
                                    }
                                    return;
                                }
                            }
                            Loaded::Ready {
                                heading: data.heading,
                                rows: Rc::new(data.rows),
                                at,
                                disk_gen: req_gen,
                                stale: changed_during_load,
                                refreshing: false,
                            }
                        }
                        Err(e) => {
                            crate::log(&format!("start contents: {}: {e}", path.display()));
                            Loaded::Failed { disk_gen: req_gen }
                        }
                    };
                    s.loaded.insert(key, (path, next));
                    s.rows_dirty = true;
                    cx.notify();
                });
            })
            .detach();
        }
        cached
    }

    fn collect_flat_rows(&mut self, cx: &mut Context<Self>) -> Vec<FlatRow> {
        let roots = self.roots.clone();
        let folds = self.folds.clone();
        let mut out = Vec::new();
        for (i, root) in roots.iter().enumerate() {
            let name = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| crate::ai_settings::plain(root));
            let node = Node {
                kind: Kind::Folder(root.clone()),
                title: name,
                children: Vec::new(),
                page_count: None,
            };
            let top_pad = if i > 0 { space::S2 } else { space::S0 };
            flatten_subtree(
                &node,
                1,
                "",
                i.to_string(),
                top_pad,
                &HashSet::new(),
                false,
                &folds,
                &mut |folder, open| self.folder_entry(folder, open, cx),
                &mut out,
            );
        }
        out
    }

    fn row_heights(&self, ui: crate::shell_style::UiScale) -> Vec<gpui::Pixels> {
        let library = !self.roots.is_empty();
        let recent_len = self.recent_shown.len();
        let recent_h = if recent_len == 0 {
            space::S0
        } else {
            css::SECTION_GAP + ui.row_h + (recent_len as f32) * (ui.row_h + css::LIST_GAP)
        };
        let brand_h = ui.brand_title_lh.max(ui.control_h);
        let slot0_h = if library {
            css::LIB_TOP
                + brand_h
                + css::SECTION_GAP
                + ui.lib_action_h
                + recent_h
                + css::SECTION_GAP
                + ui.sm.line_height
                + css::CONTENTS_HEAD_GAP
        } else {
            css::TOP
                + brand_h
                + css::BRAND_SUBTITLE_GAP
                + ui.md.line_height
                + css::SECTION_GAP
                + (ui.control_h * 4.0)
                + (css::LIST_GAP * 3.0)
                + recent_h
                + css::SECTION_GAP
        };
        let mut hints = Vec::with_capacity(1 + self.flat_rows.len());
        hints.push(px(slot0_h));
        let last_ix = self.flat_rows.len().saturating_sub(1);
        for (i, row) in self.flat_rows.iter().enumerate() {
            let bottom = if i == last_ix { css::SECTION_GAP } else { space::S0 };
            hints.push(px(row_step(row, ui) + bottom));
        }
        hints
    }

    fn sync_list(
        &mut self,
        resized: bool,
        ui: crate::shell_style::UiScale,
        cx: &mut Context<Self>,
    ) {
        let library = !self.roots.is_empty();
        if !self.rows_dirty && self.list_initialized {
            if self.stale && library {
                let _ = self.collect_flat_rows(cx);
            }
            return;
        }
        let mut next_rows = if library {
            self.collect_flat_rows(cx)
        } else {
            Vec::new()
        };
        let owner = cx.entity_id();
        let animate = crate::motion::enabled(cx);
        self.fold_clips
            .retain(|k, _| crate::motion::fold_state(owner, k).is_some());
        let mut fold_started_anchor = None;
        if let Some(pend) = self.pending_expand_key.clone() {
            if !animate {
                self.pending_expand_key = None;
            } else {
                let waiting_load = self.roots.iter().any(|r| {
                    matches!(
                        self.loaded.get(&marklore_core::backlinks::path_key(r)),
                        Some((_, Loaded::Loading))
                    )
                }) || self.loaded.values().any(|(_, l)| matches!(l, Loaded::Loading));
                if let Some((anchor_ix, desc)) = extract_start_descendants(&next_rows, &pend)
                    && !desc.is_empty()
                {
                    self.pending_expand_key = None;
                    next_rows.drain(anchor_ix + 1..anchor_ix + 1 + desc.len());
                    let open_h: f32 = desc.iter().map(|r| row_step(r, ui)).sum();
                    let anchor_item = anchor_ix + 1;
                    let fctx = indexrow::FoldMotionCtx {
                        owner,
                        rev: self.fold_rev,
                        mode: 0,
                        viewport_h: self.start_viewport_h(),
                        animate: true,
                    };
                    if fctx.start(
                        &mut self.fold_clips,
                        crate::motion::FoldKey::StartGroup(pend),
                        anchor_item,
                        desc,
                        Some(open_h),
                        true,
                    ) {
                        fold_started_anchor = Some(anchor_item);
                    }
                } else if !waiting_load {
                    self.pending_expand_key = None;
                }
            }
        }
        indexrow::drain_fold_clips(&mut next_rows, &mut self.fold_clips, |rows, key| {
            let crate::motion::FoldKey::StartGroup(fk) = key else { return None };
            HierarchyList::from_rows(project_start_rows(rows, false))
                .descendant_range_by_fold_key(fk)
                .map(|(_, r)| r)
        });
        self.flat_rows = next_rows;
        let restored_top = self.list_initialized.then(|| self.list.logical_scroll_top());
        let next_h_rows = project_start_rows(&self.flat_rows, true);
        let can_splice = self.list_initialized && self.last_had_library == Some(library);
        if resized {
            self.smooth.cancel();
        }
        let anchors: Vec<usize> = fold_started_anchor.into_iter().collect();
        let splice = self.hierarchy.sync_variable_list(
            &mut self.list,
            Some(&self.scrollbar),
            next_h_rows,
            can_splice,
            resized,
            restored_top,
            &anchors,
        );
        if splice.is_none() {
            self.smooth.cancel();
            self.smooth = Rc::new(crate::smooth_scroll::SmoothScroller::for_view(
                self.list.clone(),
                cx.entity_id(),
            ));
        }
        self.last_had_library = Some(library);
        self.list_initialized = true;
        self.rows_dirty = false;
        self.sanitize_kb_focus();
    }

    fn flat_row_display_title(row: &FlatRow) -> String {
        if row.kind == Kind::Group {
            marklore_core::i18n::t("未列入目录").to_string()
        } else if row.kind == Kind::Ambiguous {
            indexrow::ambiguous_row_title(&row.title)
        } else {
            row.title.clone()
        }
    }

    /// `guide`: where the row notes its fold guide lines; `None` for a row in a moving fold.
    fn render_flat_row(&self, this: &WeakEntity<Self>, row: &FlatRow, guide: Option<&SlotGuide>, ui: crate::shell_style::UiScale, cx: &App) -> AnyElement {
        let p = crate::theme::palette();
        let is_group = row.kind == Kind::Group;
        let is_missing = row.kind == Kind::Missing;
        let is_folder = matches!(row.kind, Kind::Folder(_));
        let kind = if is_group {
            indexrow::RowKind::UnlistedGroup
        } else if is_missing {
            indexrow::RowKind::Missing
        } else if is_folder {
            indexrow::RowKind::Folder
        } else {
            indexrow::RowKind::Note
        };
        let look = indexrow::row_look(kind, row.unlisted, ui, p);
        let id_base = format!("start-ix:{}", row.id_path);
        let focused = matches!(&self.kb_focus, Some(StartFocus::Row(fk)) if fk == &row.fold_key);

        let fk = row.fold_key.clone();
        let closed = row.closed;
        let tw_click = this.clone();
        #[cfg(feature = "shot")]
        let twisty_bounds: Option<Box<dyn Fn(Bounds<Pixels>)>> = {
            let map = self.shot_bounds.clone();
            let title = row.title.clone();
            Some(Box::new(move |bounds| {
                map.borrow_mut().twisties.entry(title.clone()).or_insert(bounds);
            }))
        };
        let twisty = indexrow::render_twisty(
            SharedString::from(format!("{id_base}:twisty")),
            SharedString::from(format!("{id_base}:arrow")),
            row.expandable,
            closed,
            &row.fold_key,
            guide,
            ui,
            p,
            move |_, cx| {
                let _ = tw_click.update(cx, |s, cx| {
                    s.kb_focus = None;
                    s.set_closed(fk.clone(), !closed, cx);
                });
            },
            #[cfg(feature = "shot")]
            twisty_bounds,
        );

        let folder_icon_el = is_folder.then(|| indexrow::render_folder_icon(ui, p));

        let clickable = !matches!(row.kind, Kind::Missing | Kind::Ambiguous | Kind::Unreadable | Kind::Group);
        let (peek, peek_open) = match &row.kind {
            // A note may be listed twice: the place in the list tells the rows apart.
            Kind::Note(note) | Kind::LinkedNote(note) => {
                self.peek_row(this.entity_id(), &format!("{}:{}", row.id_path, row.fold_key), note, cx).unzip()
            }
            _ => (None, None),
        };
        let peek_open = peek_open.unwrap_or(false);
        let tip = match &row.kind {
            Kind::Ambiguous => Some(indexrow::ambiguous_link_hint().to_owned()),
            Kind::Folder(p) | Kind::Note(p) | Kind::LinkedNote(p) if !peek_open => Some(crate::ai_settings::plain(p)),
            _ => None,
        };
        let display_title = Self::flat_row_display_title(row);
        let title_el = indexrow::render_title(
            SharedString::from(format!("{id_base}:title")),
            display_title,
            &look,
            clickable,
            tip,
            p,
            cx,
        );
        let missing_tag_el = is_missing.then(|| indexrow::render_missing_tag(ui, p, cx));
        let count_el = (!is_missing && row.expandable && row.closed && row.count > 0)
            .then(|| indexrow::render_count(row.count, None, ui, p, cx));
        let center_line = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_baseline()
            .gap(px(space::S1))
            .child(title_el)
            .children(missing_tag_el);

        let open_kind = match &row.kind {
            Kind::Folder(p) => Some(Open::Folder(p.clone())),
            Kind::Note(p) | Kind::LinkedNote(p) => Some(Open::Note(p.clone())),
            _ => None,
        };
        let open_mid = open_kind.clone();
        let on_open = self.on_open.clone();
        let on_open_mid = on_open.clone();
        let fold_key = row.fold_key.clone();
        let expandable = row.expandable;
        let click_this = this.clone();
        let menu = self.shell_weak.clone().filter(|_| guide.is_some()).zip(row.kind.menu_target());

        let row_div = indexrow::row_shell(
            SharedString::from(format!("{id_base}:row")),
            SharedString::from(format!("{id_base}:grp")),
            is_folder,
            false,
            gpui::transparent_black(),
            (focused || peek_open).then_some(p.hover),
            clickable || (is_group && expandable),
            ui,
            p,
        )
        .when_some(peek, |d, row| row.follow(d))
        .when_some(menu, |d, (shell, (path, is_dir))| {
            d.on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                cx.stop_propagation();
                crate::treedialogs::defer_library_menu(shell.clone(), path.clone(), is_dir, ev.position, false, window, cx);
            })
        })
        .when(focused, |d| {
            d.child(
                crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Row),
            )
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev: &gpui::ClickEvent, window, cx| {
            let _ = click_this.update(cx, |s, cx| s.clear_kb_focus(cx));
            let disposition = OpenDisposition::of_click(ev);
            match &open_kind {
                Some(Open::Note(p)) => {
                    if let Some(f) = &on_open {
                        f(Open::Note(p.clone()), disposition, window, cx);
                    }
                }
                Some(Open::Folder(p)) => {
                    if let Some(f) = &on_open {
                        f(Open::Folder(p.clone()), disposition, window, cx);
                    }
                }
                // A group has no page of its own: its title/row folds it.
                None if expandable => {
                    let _ = click_this.update(cx, |s, cx| s.set_closed(fold_key.clone(), !closed, cx));
                }
                None => {}
            }
        })
        .on_aux_click(move |ev: &gpui::ClickEvent, window, cx| {
            if ev.is_middle_click()
                && let Some(kind) = &open_mid
                && let Some(f) = &on_open_mid
            {
                cx.stop_propagation();
                f(kind.clone(), OpenDisposition::NewTab, window, cx);
            }
        })
        .child(twisty)
        .children(folder_icon_el)
        .child(center_line)
        .children(count_el);

        #[cfg(feature = "shot")]
        let row_div = {
            let map = self.shot_bounds.clone();
            let title = row.title.clone();
            row_div.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        map.borrow_mut().rows.entry(title.clone()).or_insert(bounds);
                    },
                )
                .absolute()
                .inset_0(),
            )
        };

        #[cfg(feature = "shot")]
        let rail_bounds: Option<Rc<dyn Fn(String, Bounds<Pixels>)>> = {
            let map = self.shot_bounds.clone();
            Some(Rc::new(move |rkey, bounds| {
                map.borrow_mut().rails.entry(rkey).or_insert(bounds);
            }))
        };
        let rails = indexrow::render_ancestor_rails(
            &row.ancestor_rails,
            guide,
            p,
            #[cfg(feature = "shot")]
            rail_bounds,
        );

        indexrow::wrap_row_with_rails(
            row_div.into_any_element(),
            rails,
            row.level.saturating_sub(1),
            row.top_pad,
            None,
        )
    }

    #[cfg(feature = "shot")]
    pub(crate) fn script_state(&self) -> String {
        let (offset, content, view) = crate::scrollbar::estimated_metrics(&self.list);
        let thumb = self.scrollbar.snapshot().map_or_else(
            || "none".to_string(),
            |(top, h, f, _)| format!("{:.1},{:.1},{:.3}", f32::from(top), f32::from(h), f),
        );
        let loading = self
            .loaded
            .values()
            .filter(|(_, v)| matches!(v, Loaded::Loading))
            .count();
        let loaded = self
            .loaded
            .values()
            .filter(|(_, v)| matches!(v, Loaded::Ready { .. }))
            .count();
        let first = self.flat_rows.first().map_or("-", |r| r.title.as_str());
        let last = self.flat_rows.last().map_or("-", |r| r.title.as_str());
        let vp = self.list.viewport_bounds();
        let last_visible = if self.flat_rows.is_empty() {
            false
        } else {
            self.list
                .bounds_for_item(self.flat_rows.len())
                .is_some_and(|b| {
                    b.size.height > px(0.0)
                        && b.top() >= vp.top() - px(1.0)
                        && b.bottom() <= vp.bottom() + px(1.0)
                })
        };
        format!(
            "rows={} loading={loading} loaded={loaded} offset={:.1} content={:.1} view={:.1} thumb={thumb} first={first} last={last} last_visible={last_visible} folds={}",
            self.flat_rows.len(),
            f32::from(offset),
            f32::from(content),
            f32::from(view),
            self.folds.len(),
        )
    }

    #[cfg(feature = "shot")]
    pub(crate) fn script_focus(&self) -> String {
        match &self.kb_focus {
            Some(StartFocus::Row(fk)) => {
                if let Some(r) = self.flat_rows.iter().find(|r| r.fold_key == *fk) {
                    format!("row:{}", r.title)
                } else {
                    StartFocus::Row(fk.clone()).id_str()
                }
            }
            Some(f) => f.id_str(),
            None => "none".to_string(),
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn script_bounds(&self, arg: &str) -> Result<String, String> {
        let (kind, target) = arg
            .trim()
            .split_once(' ')
            .ok_or("expected <row|twisty|rail> <title>")?;
        let target = target.trim();
        let b = self.shot_bounds.borrow();
        let bounds = match kind {
            "row" => b
                .rows
                .get(target)
                .copied()
                .ok_or_else(|| format!("row {target:?} not painted"))?,
            "twisty" => b
                .twisties
                .get(target)
                .copied()
                .ok_or_else(|| format!("twisty {target:?} not painted"))?,
            "rail" => {
                let fk = self
                    .flat_rows
                    .iter()
                    .find(|r| r.title == target)
                    .map(|r| r.fold_key.as_str())
                    .unwrap_or(target);
                b.rails
                    .get(fk)
                    .copied()
                    .ok_or_else(|| format!("rail {target:?} not painted"))?
            }
            _ => return Err(format!("unknown start-bounds kind {kind:?}")),
        };
        Ok(format!(
            "center=({:.1},{:.1}) rect=({:.1},{:.1},{:.1},{:.1})",
            f32::from(bounds.center().x),
            f32::from(bounds.center().y),
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        ))
    }
}

impl Render for StartContents {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.cached_vp_h = self.start_viewport_h();
        let owner = cx.entity_id();
        let scroll_top_ix = if crate::motion::fold_has_active(owner) {
            self.list.logical_scroll_top().item_ix
        } else {
            0
        };
        let step = crate::motion::fold_step(owner, self.fold_rev, 0, scroll_top_ix, window, cx);
        if step.scroll_adjust.abs() > 0.01 {
            self.list.scroll_by(px(step.scroll_adjust));
        }
        let count = self.list.item_count();
        for r in step.remeasure {
            let lo = r.start.0.min(count);
            let hi = r.end.0.min(count);
            if lo < hi {
                self.list.remeasure_items(lo..hi);
            }
        }
        if !step.settled.is_empty() {
            let mut dirty = false;
            for k in &step.settled {
                if self.fold_clips.remove(k).is_some() {
                    dirty = true;
                }
            }
            if dirty {
                self.rows_dirty = true;
            }
        }
        let ui = crate::shell_style::ui_scale();
        let nav_size = ui.sm.size;
        let resized = self.nav_size != nav_size;
        if resized {
            self.nav_size = nav_size;
            self.rows_dirty = true;
        }
        if self.rows_dirty || self.stale || !self.list_initialized {
            self.sync_list(resized, ui, cx);
        }
        self.stale = false;
        #[cfg(feature = "shot")]
        {
            let mut b = self.shot_bounds.borrow_mut();
            b.rows.clear();
            b.twisties.clear();
            b.rails.clear();
        }
        let p = crate::theme::palette();
        let entity = cx.entity();
        let list_entity = entity.clone();
        let heights = entity.clone();
        let weak = entity.downgrade();
        let shell_weak = self.shell_weak.clone();
        let recent = self.recent_shown.clone();
        let library = !self.roots.is_empty();
        let fold_moving = !self.fold_clips.is_empty() || crate::motion::fold_has_active(owner);
        let guide_entity = entity.clone();
        let guides = foldguide::render_row_guides(
            self.guides.clone(),
            self.list.clone(),
            fold_moving,
            px(0.0),
            p.paper,
            move |fold_key, w, cx| {
                guide_entity.update(cx, |s, cx| {
                    w.focus(&s.focus, cx);
                    s.clear_kb_focus(cx);
                    s.set_closed(fold_key.to_string(), true, cx);
                });
            },
        );

        div()
            .id("start-page")
            .key_context("StartPage")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(p.paper)
            .font(ui_font(cx))
            .on_mouse_down(MouseButton::Left, cx.listener(|s, _, w, cx| {
                w.focus(&s.focus, cx);
                s.clear_kb_focus(cx);
            }))
            .on_key_down(cx.listener(|s, ev: &gpui::KeyDownEvent, w, cx| {
                if s.handle_key_event(ev, w, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|s, _: &crate::appshell::StartPageUp, w, cx| s.page_scroll(false, w, cx)))
            .on_action(cx.listener(|s, _: &crate::appshell::StartPageDown, w, cx| s.page_scroll(true, w, cx)))
            .on_action(cx.listener(|s, _: &crate::appshell::StartHome, w, cx| s.scroll_edge(false, w, cx)))
            .on_action(cx.listener(|s, _: &crate::appshell::StartEnd, w, cx| s.scroll_edge(true, w, cx)))
            .when(cfg!(feature = "shot"), |d| {
                #[cfg(feature = "shot")]
                {
                    d.child(crate::chromefont::probe("start-page"))
                }
                #[cfg(not(feature = "shot"))]
                d
            })
            .child(
                gpui::canvas(
                    move |bounds, _, cx| {
                        let page = heights.read(cx);
                        page.list.sync_item_height_hints(bounds.size.width, false, || page.row_heights(ui));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                list(self.list.clone(), move |ix, _, cx| {
                    let sc = list_entity.read(cx);
                    if ix == 0 {
                        let header = match &shell_weak {
                            Some(sh) => Shell::render_start_header(
                                sh.clone(),
                                &recent,
                                &sc.recent_headings,
                                library,
                                sc.kb_focus.as_ref(),
                                |path| sc.peek_row(owner, &format!("recent:{}", lower(path)), path, cx),
                            ),
                            None => div().into_any_element(),
                        };
                        return div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .child(header)
                            .into_any_element();
                    }
                    let row_ix = ix - 1;
                    let Some(row) = sc.flat_rows.get(row_ix) else {
                        return div().into_any_element();
                    };
                    let is_last = row_ix + 1 == sc.flat_rows.len();
                    let guide = sc.guides.slot(ix);
                    let row_el = sc.render_flat_row(&weak, row, Some(&guide), ui, cx);
                    let key = crate::motion::FoldKey::StartGroup(row.fold_key.clone());
                    let fold_clip = sc.fold_clips.get(&key).and_then(|children| {
                        indexrow::render_fold_clip(
                            owner,
                            key,
                            children.len(),
                            sc.cached_vp_h,
                            ui,
                            |i| row_step(&children[i], ui),
                            |i| sc.render_flat_row(&weak, &children[i], None, ui, cx),
                        )
                    });
                    div()
                        .relative()
                        .w_full()
                        .flex()
                        .justify_center()
                        .child(guide.begin())
                        .child(
                            div()
                                .w(px(css::LIB_WIDTH))
                                .max_w_full()
                                .px(px(css::SIDE))
                                .when(is_last && fold_clip.is_none(), |d| d.pb(px(css::SECTION_GAP)))
                                .child(row_el)
                                .children(fold_clip),
                        )
                        .into_any_element()
                })
                .size_full(),
            )
            .child(guides)
            .child(crate::motion::fold_input_guard_element(entity, Self::finish_fold_motions))
            .child(crate::smooth_scroll::wheel_for_scroller(
                "start-page-smooth",
                self.list.clone(),
                self.smooth.clone(),
                None,
            ))
            .child(self.scrollbar.render(
                self.list.clone(),
                p.ink,
                self.smooth.clone(),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn path(&self) -> &Path { &self.0 }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    fn fixture(name: &str) -> Fixture {
        let dir = Fixture(std::env::temp_dir().join(format!("marklore-start-{name}-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(dir.path());
        std::fs::create_dir_all(dir.path()).unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("_目录.md"),
            "# Course\n\n- [Real numbers](Real.md)\n  - [Sequences](Seq.md)\n- [Part 2](Part2/_目录.md)\n- [Deep](Part2/Series.md)\n- [Gone](Gone.md)\n",
        )
        .unwrap();
        std::fs::write(root.join("Real.md"), "# Real\n").unwrap();
        std::fs::write(root.join("Seq.md"), "x\n").unwrap();
        std::fs::write(root.join("Extra.md"), "# Extra page\n").unwrap();
        std::fs::create_dir(root.join("Part2")).unwrap();
        std::fs::write(root.join("Part2").join("Series.md"), "# Series\n").unwrap();
        dir
    }

    /// The names of `marklore-core`'s table of notes, linked below the folder.
    #[test]
    fn note_names() {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/note-names.tsv");
        let dir = Fixture(std::env::temp_dir().join(format!("marklore-start-names-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(dir.path());
        std::fs::create_dir_all(dir.path().join("a")).unwrap();
        for row in table.lines().skip(1) {
            let row: Vec<&str> = row.split('\t').collect();
            std::fs::write(dir.path().join("a").join(row[0]), "x\n").unwrap();
            std::fs::write(dir.path().join("_目录.md"), format!("- [x](a/{})\n", row[0])).unwrap();
            let rows = folder_data(dir.path()).unwrap().rows;
            assert_eq!(matches!(rows[0].kind, Kind::Note(_)), row[1] == "yes", "{}", row[0]);
        }
    }

    include!("../../marklore-core/tests/fixtures/rules/hold.rs");

    /// The index texts of `marklore-core`'s table, in a folder that holds what
    /// they list, show every entry at its level under its title.
    #[test]
    fn index_entries() {
        fn shown(rows: &[Node], depth: usize, out: &mut Vec<(usize, String)>) {
            for row in rows.iter().filter(|row| row.kind != Kind::Group) {
                out.push((depth, row.title.clone()));
                shown(&row.children, depth + 1, out);
            }
        }
        let table = include_str!("../../marklore-core/tests/fixtures/rules/index-entries.tsv");
        for row in table.lines().skip(1) {
            let [what, text, entries, _, others] = row.split('\t').collect::<Vec<_>>()[..] else { panic!("{row}") };
            let text = text.replace('␊', "\n").replace('␍', "\r").replace('␉', "\t").replace("<BOM>", "\u{feff}");
            let dir = Fixture(std::env::temp_dir().join(format!("marklore-start-entries-{}", std::process::id())));
            let _ = std::fs::remove_dir_all(dir.path());
            std::fs::create_dir_all(dir.path().join("a").join("b")).unwrap();
            std::fs::write(dir.path().join("_目录.md"), text).unwrap();
            let mut want = Vec::new();
            let mut names = Vec::new();
            for entry in entries.split(" | ") {
                let [depth, name, title] = entry.splitn(3, ':').collect::<Vec<_>>()[..] else { panic!("{entry}") };
                want.push((depth.parse::<usize>().unwrap(), title.to_string()));
                names.push(name);
            }
            let names = names.into_iter().filter(|name| !name.is_empty());
            if hold(dir.path(), names.chain(others.split(" | "))) {
                let mut got = Vec::new();
                shown(&folder_data(dir.path()).unwrap().rows, 0, &mut got);
                assert_eq!(got, want, "{what}");
            }
        }
    }

    #[test]
    fn edited_index_outlines_on_the_start_page() {
        fn outline(rows: &[Node], parent: &str, out: &mut Vec<String>) {
            for node in rows.iter().filter(|r| r.kind != Kind::Group) {
                out.push(format!("{}:{parent}", node.title));
                outline(&node.children, &node.title, out);
            }
        }
        let dir = Fixture(std::env::temp_dir().join(format!("marklore-start-edits-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(dir.path());
        std::fs::create_dir_all(dir.path()).unwrap();
        for name in ["a.md", "b.md", "c.md", "d.md", "new.md"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let table = include_str!("../../marklore-core/tests/fixtures/rules/index-edits.tsv");
        for row in table.lines().skip(1) {
            let [_, _, _, text, parents] = row.split('\t').collect::<Vec<_>>()[..] else { panic!("{row}") };
            for eol in ["\n", "\r\n"] {
                for end in ["", eol] {
                    let page = text.replace('␊', eol).replace('␉', "\t") + end;
                    std::fs::write(dir.path().join("SUMMARY.md"), page).unwrap();
                    let mut got = Vec::new();
                    outline(&folder_data(dir.path()).unwrap().rows, "-", &mut got);
                    assert_eq!(got.join(" "), parents, "{row}");
                }
            }
        }
    }

    #[test]
    fn rows_follow_the_index_then_the_unlisted_group() {
        let dir = fixture("index");
        let data = folder_data(dir.path()).unwrap();
        assert_eq!(data.heading.as_deref(), Some("Course"));
        let rows = data.rows;
        let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
        // A folder without its own index heading goes by its disk name, not the entry text.
        assert_eq!(titles, ["Real numbers", "Part2", "Deep", "Gone", "未列入目录"]);
        assert_eq!(rows[0].children.len(), 1);
        assert_eq!(rows[0].children[0].title, "Sequences");
        assert!(matches!(rows[1].kind, Kind::Folder(_)));
        assert!(matches!(&rows[2].kind, Kind::Note(p) if p.ends_with("Series.md")));
        assert_eq!(rows[3].kind, Kind::Missing);
        assert_eq!(rows[4].kind, Kind::Group);
        assert_eq!(rows[4].children.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Extra page"]);
    }

    #[test]
    fn merge_folder_children_keeps_both_case_distinct_files() {
        let a_upper = Node {
            kind: Kind::Note(PathBuf::from("/kb/sub/A.md")),
            title: "Upper".into(),
            children: Vec::new(),
            page_count: None,
        };
        let a_lower = Node {
            kind: Kind::Note(PathBuf::from("/kb/sub/a.md")),
            title: "Lower".into(),
            children: Vec::new(),
            page_count: None,
        };
        let listed = HashSet::from([library::exact_path_key(Path::new("/kb/sub/A.md"))]);
        let merged = merge_folder_children(&[], &[a_upper, a_lower.clone()], &listed);
        assert_eq!(merged, vec![a_lower]);
    }

    #[test]
    fn a_listed_folder_goes_by_its_own_index_heading() {
        let dir = fixture("own-heading");
        std::fs::write(dir.path().join("Part2").join("_目录.md"), "# Second Part\n\n- [Series](Series.md)\n").unwrap();
        let rows = folder_data(dir.path()).unwrap().rows;
        let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["Real numbers", "Second Part", "Deep", "Gone", "未列入目录"]);
        assert!(matches!(&rows[1].kind, Kind::Folder(p) if p.ends_with("Part2")));
    }

    #[test]
    fn a_folder_linked_deeper_goes_by_its_own_heading_else_its_disk_name() {
        let dir = fixture("deeper-folder");
        let root = dir.path();
        let b = root.join("Part2").join("B");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::create_dir_all(root.join("Part2").join("C")).unwrap();
        std::fs::write(b.join("_目录.md"), "# Own Heading\n").unwrap();
        std::fs::write(
            root.join("_目录.md"),
            "- [Alias](Part2/B/_目录.md)\n  - [Real](Real.md)\n- [Other](<Part2/C/>)\n- [Gone](Part2/Gone/_目录.md)\n",
        )
        .unwrap();
        let rows = folder_data(root).unwrap().rows;
        let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(&titles[..3], ["Own Heading", "C", "Gone"]);
        assert!(matches!(&rows[0].kind, Kind::Folder(p) if *p == b));
        assert_eq!(rows[0].children.len(), 1);
        assert!(matches!(rows[2].kind, Kind::Missing));
    }

    #[test]
    fn a_folder_without_index_lists_its_entries() {
        let dir = fixture("plain");
        let rows = folder_rows(&dir.path().join("Part2")).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Series");
    }

    #[test]
    fn flatten_uses_root_heading_keeps_closed_subfolders_lazy_and_builds_rails() {
        let dir = fixture("flatten");
        let root_path = dir.path().to_path_buf();
        let part2_path = root_path.join("Part2");
        let root_node = Node {
            kind: Kind::Folder(root_path.clone()),
            title: "fallback".into(),
            children: Vec::new(),
            page_count: None,
        };
        let root_data = folder_data(&root_path).unwrap();
        let mut loaded_calls = Vec::new();
        let folds = HashMap::new();
        let mut flat = Vec::new();
        flatten_subtree(
            &root_node,
            1,
            "",
            "0".into(),
            0.0,
            &HashSet::new(),
            false,
            &folds,
            &mut |folder, open| {
                if open {
                    loaded_calls.push(folder.to_path_buf());
                }
                if folder == root_path {
                    Some((root_data.heading.clone(), Rc::new(root_data.rows.clone())))
                } else {
                    None
                }
            },
            &mut flat,
        );
        // Only root (level 1) is open by default; Part2 (level 2) stays lazy and is never asked for as open.
        assert_eq!(loaded_calls, vec![root_path.clone()]);
        assert_eq!(flat[0].title, "Course");
        assert_eq!(flat[0].level, 1);
        assert!(!flat[0].closed);
        assert!(flat[0].ancestor_rails.is_empty());

        let part2_row = flat.iter().find(|r| r.title == "Part2").unwrap();
        assert_eq!(part2_row.level, 2);
        assert!(part2_row.closed);
        assert_eq!(part2_row.ancestor_rails, vec![(0, format!("folder:{}", lower(&root_path)))]);

        // Unfolding Real numbers adds level-3 nested page with two ancestor rails.
        let real_key = format!("note:{}", lower(&root_path.join("Real.md")));
        let mut open_folds = HashMap::new();
        open_folds.insert(real_key.clone(), false);
        let mut flat_open = Vec::new();
        flatten_subtree(
            &root_node,
            1,
            "",
            "0".into(),
            0.0,
            &HashSet::new(),
            false,
            &open_folds,
            &mut |folder, open| {
                if folder == root_path {
                    Some((root_data.heading.clone(), Rc::new(root_data.rows.clone())))
                } else {
                    assert!(!open || folder != part2_path, "closed subfolder must stay lazy");
                    None
                }
            },
            &mut flat_open,
        );
        let seq_row = flat_open.iter().find(|r| r.title == "Sequences").unwrap();
        assert_eq!(seq_row.level, 3);
        assert_eq!(
            seq_row.ancestor_rails,
            vec![(0, format!("folder:{}", lower(&root_path))), (1, real_key)]
        );
    }

    #[test]
    fn deeper_paths_stay_inside() {
        let dir = Fixture(std::env::temp_dir().join(format!("marklore-start-deeper-inside-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(dir.path());
        let folder = dir.path().join("F");
        std::fs::create_dir_all(folder.join("a")).unwrap();
        std::fs::create_dir_all(folder.join("a b")).unwrap();
        let inside_a = folder.join("a").join("b.md");
        let inside_b = folder.join("a b").join("c.md");
        let outside = dir.path().join("x.md");
        std::fs::write(&inside_a, "# Inside A\n").unwrap();
        std::fs::write(&inside_b, "# Inside B\n").unwrap();
        std::fs::write(&outside, "# Outside\n").unwrap();
        let abs_outside = outside.to_string_lossy().replace('\\', "/");
        let index = format!(
            "- [ok1](a/b.md)\n\
             - [ok2](<a b/c.md>)\n\
             - [esc](../x.md)\n\
             - [abs](<{abs_outside}>)\n\
             - [web](https://x.org/a.md)\n\
             - [dir](a/b)\n"
        );
        std::fs::write(folder.join("_目录.md"), index).unwrap();
        let rows = folder_data(&folder).unwrap().rows;
        let find = |title: &str| rows.iter().find(|r| r.title == title).unwrap();
        assert_eq!(find("ok1").kind, Kind::Note(inside_a));
        assert_eq!(find("ok2").kind, Kind::Note(inside_b));
        assert_eq!(find("esc").kind, Kind::Missing);
        assert_eq!(find("abs").kind, Kind::Missing);
        assert_eq!(find("web").kind, Kind::Missing);
        assert_eq!(find("dir").kind, Kind::Missing);
    }

    #[test]
    fn folder_data_keeps_ambiguity_distinct_and_lists_sub_once() {
        let dir = Fixture(std::env::temp_dir().join(format!("marklore-start-ambig-reads-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(dir.path());
        let folder = dir.path().join("F");
        let sub = folder.join("Sub");
        std::fs::create_dir_all(&sub).unwrap();
        let mut index = String::new();
        for i in 0..30 {
            let name = format!("n{i:02}.md");
            std::fs::write(sub.join(&name), format!("# N{i}\n")).unwrap();
            index.push_str(&format!("- [n{i}](Sub/{name})\n"));
        }
        std::fs::write(folder.join("_目录.md"), &index).unwrap();
        let _ = treeops::take_folder_reads();
        let _ = treeops::take_folder_paths();
        let rows = folder_data(&folder).unwrap().rows;
        // The folder itself is in no entry: it stands in the group behind them.
        assert_eq!(rows.len(), 31);
        assert!(rows[..30].iter().all(|r| matches!(r.kind, Kind::Note(_))));
        assert_eq!(rows[30].kind, Kind::Group);
        // The whole load, including the first enumeration and all targets.
        assert_eq!(treeops::take_folder_reads(), 2);
        assert_eq!(treeops::take_folder_paths(), [folder.clone(), sub.clone()]);

        // On a case-sensitive disk, two spellings differing only in case yield
        // `Kind::Ambiguous` rather than `Kind::Missing`.
        std::fs::write(sub.join("Dup.md"), "# Upper\n").unwrap();
        match std::fs::write(sub.join("dup.md"), "# Lower\n") {
            Ok(()) if std::fs::symlink_metadata(sub.join("Dup.md")).is_ok()
                && std::fs::symlink_metadata(sub.join("dup.md")).is_ok() =>
            {
                let entries: Vec<String> = std::fs::read_dir(&sub)
                    .unwrap()
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                if entries.iter().any(|n| n == "Dup.md") && entries.iter().any(|n| n == "dup.md") {
                    std::fs::write(folder.join("_目录.md"), "- [d](Sub/DUP.md)\n").unwrap();
                    let amb_rows = folder_data(&folder).unwrap().rows;
                    assert_eq!(amb_rows[0].kind, Kind::Ambiguous);
                }
            }
            Ok(()) => {}
            Err(e) => panic!("write dup.md failed: {e}"),
        }
    }

    #[test]
    fn fold_writer_drops_superseded_snapshots_and_serializes_latest() {
        static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = loop {
            let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("marklore-folds-{}-{n}", std::process::id()));
            match std::fs::create_dir(&p) {
                Ok(()) => break Fixture(p),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create temp dir failed: {e}"),
            }
        };
        let path = dir.path().join("marklore-gate.start-folds");
        let writer = Arc::new(FoldWriter::default());

        // Superseded snapshot does not overwrite the newer one, before or after the newer write.
        let s1 = writer.next_seq();
        let s2 = writer.next_seq();
        assert!(!writer.write_if_latest(s1, &path, "{\"a\":true}").unwrap());
        assert!(!path.exists());
        assert!(writer.write_if_latest(s2, &path, "{\"a\":true,\"b\":false}").unwrap());
        assert!(!writer.write_if_latest(s1, &path, "{\"a\":true}").unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\":true,\"b\":false}");

        // Concurrent older writer waiting on the IO mutex drops out once a newer seq is issued.
        let s3 = writer.next_seq();
        let guard = writer.io.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let w1 = writer.clone();
        let p1 = path.clone();
        let h1 = std::thread::spawn(move || {
            let _ = tx.send(());
            w1.write_if_latest(s3, &p1, "{\"stale\":true}").unwrap()
        });
        rx.recv().unwrap();
        let s4 = writer.next_seq();
        drop(guard);
        let w2 = writer.clone();
        let p2 = path.clone();
        let h2 = std::thread::spawn(move || w2.write_if_latest(s4, &p2, "{\"latest\":false}").unwrap());
        assert!(!h1.join().unwrap());
        assert!(h2.join().unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"latest\":false}");
    }

    fn test_row(title: &str, fold_key: &str, level: usize, expandable: bool, closed: bool) -> FlatRow {
        FlatRow {
            id_path: fold_key.to_string(),
            fold_key: fold_key.to_string(),
            level,
            kind: Kind::Note(PathBuf::from(format!("{title}.md"))),
            title: title.to_string(),
            expandable,
            closed,
            count: 0,
            unlisted: false,
            ancestor_rails: Vec::new(),
            top_pad: 0.0,
        }
    }

    #[test]
    fn start_tab_and_arrow_navigation_cover_actions_recent_and_contents() {
        let rows = vec![
            test_row("Root", "folder:/kb", 1, true, false),
            test_row("Alpha", "note:/kb/alpha.md", 2, false, false),
            test_row("Closed", "folder:/kb/closed", 2, true, true),
        ];
        let order = start_focus_order(true, 2, &rows);
        assert_eq!(
            order,
            vec![
                StartFocus::Action(StartAction::OpenFile),
                StartFocus::Action(StartAction::OpenFolder),
                StartFocus::Action(StartAction::NewNote),
                StartFocus::ClearRecent,
                StartFocus::Recent(0),
                StartFocus::Recent(1),
                StartFocus::Row("folder:/kb".into()),
                StartFocus::Row("note:/kb/alpha.md".into()),
                StartFocus::Row("folder:/kb/closed".into()),
            ]
        );
        let no_lib_order = start_focus_order(false, 1, &[]);
        assert_eq!(
            no_lib_order,
            vec![
                StartFocus::Action(StartAction::OpenFile),
                StartFocus::Action(StartAction::OpenFolder),
                StartFocus::Action(StartAction::NewNote),
                StartFocus::Action(StartAction::OpenShowcase),
                StartFocus::ClearRecent,
                StartFocus::Recent(0),
            ]
        );
        assert_eq!(
            start_focus_order(false, 0, &[]),
            vec![
                StartFocus::Action(StartAction::OpenFile),
                StartFocus::Action(StartAction::OpenFolder),
                StartFocus::Action(StartAction::NewNote),
                StartFocus::Action(StartAction::OpenShowcase),
            ]
        );
        // Tab from None -> first; Shift+Tab from first -> last; Tab from last -> first.
        let f0 = step_start_tab(&order, None, false).unwrap();
        assert_eq!(f0, StartFocus::Action(StartAction::OpenFile));
        assert_eq!(
            step_start_tab(&order, Some(&StartFocus::Action(StartAction::NewNote)), false).unwrap(),
            StartFocus::ClearRecent
        );
        assert_eq!(
            step_start_tab(&order, Some(&StartFocus::ClearRecent), false).unwrap(),
            StartFocus::Recent(0)
        );
        assert_eq!(
            step_start_tab(&order, Some(&StartFocus::Recent(0)), true).unwrap(),
            StartFocus::ClearRecent
        );
        assert_eq!(
            step_start_tab(&order, Some(&f0), true).unwrap(),
            StartFocus::Row("folder:/kb/closed".into())
        );
        assert_eq!(
            step_start_tab(&order, Some(&StartFocus::Row("folder:/kb/closed".into())), false).unwrap(),
            f0
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::ClearRecent), "down", false, 2, &[]),
            Some(StartFocus::Recent(0))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::ClearRecent), "up", false, 2, &[]),
            Some(StartFocus::Action(StartAction::OpenShowcase))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::ClearRecent), "up", true, 2, &rows),
            Some(StartFocus::ClearRecent)
        );

        // Arrows in recent list stay within recent list when library is open.
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Recent(0)), "down", true, 2, &rows),
            Some(StartFocus::Recent(1))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Recent(1)), "down", true, 2, &rows),
            Some(StartFocus::Recent(1))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Recent(0)), "up", true, 2, &rows),
            Some(StartFocus::Recent(0))
        );

        // Arrows in contents rows: down/up, right into open child, left to parent.
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row("folder:/kb".into())), "right", true, 2, &rows),
            Some(StartFocus::Row("note:/kb/alpha.md".into()))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row("note:/kb/alpha.md".into())), "left", true, 2, &rows),
            Some(StartFocus::Row("folder:/kb".into()))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row("note:/kb/alpha.md".into())), "down", true, 2, &rows),
            Some(StartFocus::Row("folder:/kb/closed".into()))
        );

        // Without library: arrows move vertically across all 4 actions and recent list.
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Action(StartAction::NewNote)), "down", false, 2, &[]),
            Some(StartFocus::Action(StartAction::OpenShowcase))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Action(StartAction::OpenShowcase)), "down", false, 2, &[]),
            Some(StartFocus::Recent(0))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Recent(0)), "up", false, 2, &[]),
            Some(StartFocus::Action(StartAction::OpenShowcase))
        );
        assert_eq!(
            step_start_arrow(None, "up", false, 0, &[]),
            Some(StartFocus::Action(StartAction::OpenShowcase))
        );
    }

    #[test]
    fn characterize_start_tab_empty_single_absent_and_missing_stop() {
        let empty: [StartFocus; 0] = [];
        assert_eq!(step_start_tab(&empty, None, false), None);
        assert_eq!(step_start_tab(&empty, Some(&StartFocus::ClearRecent), true), None);

        let single = [StartFocus::ClearRecent];
        assert_eq!(step_start_tab(&single, None, false), Some(StartFocus::ClearRecent));
        assert_eq!(step_start_tab(&single, None, true), Some(StartFocus::ClearRecent));
        assert_eq!(
            step_start_tab(&single, Some(&StartFocus::ClearRecent), false),
            Some(StartFocus::ClearRecent)
        );
        assert_eq!(
            step_start_tab(&single, Some(&StartFocus::ClearRecent), true),
            Some(StartFocus::ClearRecent)
        );
        assert_eq!(
            step_start_tab(&single, Some(&StartFocus::Recent(9)), false),
            Some(StartFocus::ClearRecent)
        );

        let order = start_focus_order(false, 0, &[]);
        assert_eq!(
            step_start_tab(&order, None, true),
            Some(StartFocus::Action(StartAction::OpenShowcase))
        );
        assert_eq!(
            step_start_tab(&order, Some(&StartFocus::Row("gone".into())), false),
            Some(StartFocus::Action(StartAction::OpenFile))
        );
        assert_eq!(
            step_start_tab(&order, Some(&StartFocus::Row("gone".into())), true),
            Some(StartFocus::Action(StartAction::OpenShowcase))
        );
    }

    #[test]
    fn pin_start_merge_order_expand_collapse_visibility_and_arrow_clamps() {
        let dir = Fixture(
            std::env::temp_dir().join(format!("marklore-start-merge-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(dir.path());
        let root = dir.path();
        std::fs::create_dir_all(root.join("Topic")).unwrap();
        std::fs::create_dir_all(root.join("Plain").join("SubDir")).unwrap();
        std::fs::create_dir_all(root.join("ZedDir")).unwrap();

        std::fs::write(
            root.join("_目录.md"),
            "# Main\n\n- [Topic](Topic/_目录.md)\n  - [Inline](Topic/Inline.md)\n- [Plain](Plain/)\n",
        )
        .unwrap();
        std::fs::write(
            root.join("Topic").join("_目录.md"),
            "# Topic Head\n\n- [Inline](Inline.md)\n- [Own](Own.md)\n",
        )
        .unwrap();
        std::fs::write(root.join("Topic").join("Inline.md"), "# Inline\n").unwrap();
        std::fs::write(root.join("Topic").join("Own.md"), "# Own\n").unwrap();
        std::fs::write(root.join("Topic").join("Extra.md"), "# Extra\n").unwrap();
        std::fs::write(root.join("Plain").join("b.md"), "# B\n").unwrap();
        std::fs::write(root.join("Plain").join("a.md"), "# A\n").unwrap();
        std::fs::write(root.join("Unlisted.md"), "# Unlisted\n").unwrap();

        let root_data = folder_data(root).unwrap();
        let topic_data = folder_data(&root.join("Topic")).unwrap();
        let plain_data = folder_data(&root.join("Plain")).unwrap();

        let root_node = Node {
            kind: Kind::Folder(root.to_path_buf()),
            title: "fallback".into(),
            children: Vec::new(),
            page_count: None,
        };
        let run_flatten = |folds: &HashMap<String, bool>| -> Vec<FlatRow> {
            let mut out = Vec::new();
            flatten_subtree(
                &root_node,
                1,
                "",
                "0".into(),
                0.0,
                &HashSet::new(),
                false,
                folds,
                &mut |folder, _| {
                    if folder == root {
                        Some((root_data.heading.clone(), Rc::new(root_data.rows.clone())))
                    } else if folder == root.join("Topic") {
                        Some((topic_data.heading.clone(), Rc::new(topic_data.rows.clone())))
                    } else if folder == root.join("Plain") {
                        Some((plain_data.heading.clone(), Rc::new(plain_data.rows.clone())))
                    } else {
                        None
                    }
                },
                &mut out,
            );
            out
        };

        // Default folds: level-1 root open; level-2 groups/folders closed.
        let mut folds = HashMap::new();
        let base_rows = run_flatten(&folds);
        assert_eq!(
            base_rows
                .iter()
                .map(|r| (r.title.as_str(), r.level, r.closed))
                .collect::<Vec<_>>(),
            vec![
                ("Main", 1, false),
                ("Topic Head", 2, true),
                ("Plain", 2, true),
                ("未列入目录", 2, true),
            ]
        );

        // Expand Topic, Plain, and root unlisted group: inline child merges ahead of Topic's index without duplicate,
        // Plain (no index) lists subfolders before sorted notes, and root unlisted group lists folder before note.
        let topic_key = format!("folder:{}", lower(&root.join("Topic")));
        let plain_key = format!("folder:{}", lower(&root.join("Plain")));
        let root_key = format!("folder:{}", lower(root));
        let unlisted_key = format!("group:{root_key}");
        folds.insert(topic_key.clone(), false);
        folds.insert(plain_key.clone(), false);
        folds.insert(unlisted_key.clone(), false);
        let open_rows = run_flatten(&folds);
        assert_eq!(
            open_rows
                .iter()
                .map(|r| (r.title.as_str(), r.level, r.expandable, r.closed))
                .collect::<Vec<_>>(),
            vec![
                ("Main", 1, true, false),
                ("Topic Head", 2, true, false),
                ("Inline", 3, false, true),
                ("Own", 3, false, true),
                ("未列入目录", 3, true, true),
                ("Plain", 2, true, false),
                ("SubDir", 3, true, true),
                ("A", 3, false, true),
                ("B", 3, false, true),
                ("未列入目录", 2, true, false),
                ("ZedDir", 3, true, true),
                ("Unlisted", 3, false, true),
            ]
        );

        // Collapsing level-1 root stays lazy (uses node's own folder title) and hides all descendants;
        // re-expanding restores the heading and open child groups.
        folds.insert(root_key.clone(), true);
        let collapsed_root = run_flatten(&folds);
        assert_eq!(collapsed_root.len(), 1);
        assert_eq!((collapsed_root[0].title.as_str(), collapsed_root[0].closed), ("fallback", true));
        folds.insert(root_key.clone(), false);
        assert_eq!(run_flatten(&folds).len(), open_rows.len());

        // Arrow traversal clamps at first and last contents row (never crossing into Recent/Action or wrapping).
        let first_fk = open_rows.first().unwrap().fold_key.clone();
        let last_fk = open_rows.last().unwrap().fold_key.clone();
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row(first_fk.clone())), "up", true, 2, &open_rows),
            Some(StartFocus::Row(first_fk.clone()))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row(last_fk.clone())), "down", true, 2, &open_rows),
            Some(StartFocus::Row(last_fk))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row(first_fk)), "left", true, 2, &open_rows),
            None
        );
        let own_fk = open_rows.iter().find(|r| r.title == "Own").unwrap().fold_key.clone();
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row(own_fk.clone())), "left", true, 2, &open_rows),
            Some(StartFocus::Row(topic_key))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row(own_fk)), "right", true, 2, &open_rows),
            None
        );
        let subdir_fk = open_rows.iter().find(|r| r.title == "SubDir").unwrap().fold_key.clone();
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row(plain_key)), "right", true, 2, &open_rows),
            Some(StartFocus::Row(subdir_fk.clone()))
        );
        assert_eq!(
            step_start_arrow(Some(&StartFocus::Row(subdir_fk)), "right", true, 2, &open_rows),
            None
        );
    }

    #[cfg(feature = "shot")]
    fn menu_window<'a>(root: &Path, cx: &'a mut gpui::TestAppContext) -> (Entity<Shell>, &'a mut gpui::VisualTestContext) {
        let mut roots = crate::settings::LibraryRoots::default();
        roots.add(root.to_owned());
        let settings = root.join("settings.cfg");
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::ctxmenu::bind_keys(cx);
            crate::treedialogs::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            let mut s = Shell::new(None, Default::default(), style, "test-contents", 18, settings, w, cx);
            s.sidebar_visible = true;
            let mut tree = crate::tree::Tree::new(roots, cx);
            tree.refresh_all(cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(gpui::size(px(1280.0), px(1000.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        (shell, vcx)
    }

    #[cfg(feature = "shot")]
    fn right_press(vcx: &mut gpui::VisualTestContext, at: gpui::Point<Pixels>) {
        vcx.simulate_mouse_move(at, None, Default::default());
        vcx.simulate_mouse_down(at, MouseButton::Right, Default::default());
        vcx.simulate_mouse_up(at, MouseButton::Right, Default::default());
        vcx.run_until_parked();
    }

    #[cfg(feature = "shot")]
    fn check_menu(shell: &Entity<Shell>, path: &Path, vcx: &mut gpui::VisualTestContext) {
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            let target = s.tree_target_for_path(path, cx).unwrap();
            let expected = crate::treedialogs::build_tree_menu_entries(
                &target, s.tree_queue.last_move(), &crate::settings::current().search_exclude,
            );
            let menu = s.tree_menu.as_ref().expect("library menu");
            assert!(menu.focus.is_focused(w));
            assert_eq!(menu.target.path, path);
            assert_eq!(menu.items, expected);
            assert!(s.editor().is_none_or(|ed| ed.read(cx).ctx_menu.is_none()));
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn start_rows_keep_focus_and_selection_and_create_in_the_clicked_folder() {
        let dir = fixture("start-menu");
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("Part2");
        let note = root.join("Real.md");
        std::fs::write(root.join("_目录.md"), "# Course\n\n- [Real](Real.md)\n- [Part2](Part2/)\n- [Gone](Gone.md)\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = menu_window(&root, &mut cx);
        let sc = vcx.update(|w, cx| {
            let sc = shell.read(cx).start_contents.clone();
            shell.update(cx, |s, cx| s.tree.as_mut().unwrap().focus_row(root.clone(), w, cx));
            let focus = sc.read(cx).focus.clone();
            w.focus(&focus, cx);
            sc
        });
        let at = |title: &str, vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| sc.read(cx).shot_bounds.borrow().rows[title].center())
        };
        let gone = at("Gone", vcx);
        right_press(vcx, gone);
        assert!(vcx.update(|_, cx| shell.read(cx).tree_menu.is_none()));
        let real = at("Real", vcx);
        vcx.simulate_mouse_move(real, None, Default::default());
        vcx.simulate_modifiers_change(gpui::Modifiers { control: true, ..Default::default() });
        vcx.executor().advance_clock(crate::shell_style::motion::LINK_PREVIEW_CTRL);
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| sc.read(cx).peek_open.is_some()));
        vcx.simulate_modifiers_change(Default::default());
        right_press(vcx, real);
        check_menu(&shell, &note, vcx);
        assert!(vcx.update(|_, cx| sc.read(cx).peek_open.is_none()));
        vcx.simulate_keystrokes("escape");
        assert!(vcx.update(|w, cx| sc.read(cx).focus.is_focused(w)));
        vcx.simulate_keystrokes("down down");
        for key in ["menu", "shift-f10"] {
            vcx.simulate_keystrokes(key);
            check_menu(&shell, &note, vcx);
            assert!(vcx.update(|_, cx| shell.read(cx).tree_menu.as_ref().unwrap().selected.is_some()));
            vcx.simulate_keystrokes("escape");
            assert!(vcx.update(|w, cx| sc.read(cx).focus.is_focused(w)));
        }
        right_press(vcx, real);
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            let ix = crate::treedialogs::find_tree_menu_entry(&s.tree_menu.as_ref().unwrap().items, "rename").unwrap();
            assert!(s.activate_tree_menu_entry(ix, w, cx));
            assert!(s.tree_input.read(cx).is_focused(w));
            s.close_tree_dialog(w, cx);
            assert!(sc.read(cx).focus.is_focused(w));
        }));
        vcx.run_until_parked();
        let sub = at("Part2", vcx);
        right_press(vcx, sub);
        check_menu(&shell, &folder, vcx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            assert_eq!(s.tree.as_ref().unwrap().selected_row.as_ref(), Some(&root));
            let ix = crate::treedialogs::find_tree_menu_entry(&s.tree_menu.as_ref().unwrap().items, "new-note").unwrap();
            assert!(s.activate_tree_menu_entry(ix, w, cx));
            assert!(s.tree_input.read(cx).is_focused(w));
            s.tree_input.update(cx, |f, cx| f.set_text("Created", cx));
            s.submit_tree_dialog(w, cx);
        }));
        vcx.run_until_parked();
        assert!(folder.join("Created.md").is_file());
        assert!(!root.join("Created.md").exists());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn index_rows_share_the_tree_menu_and_prose_and_missing_rows_keep_the_page_menu() {
        use crate::indexview::IndexSlot;
        use crate::modes::Mode;

        let dir = fixture("index-menu");
        let root = dir.path().canonicalize().unwrap();
        let index = root.join("_目录.md");
        let folder = root.join("Part2");
        let note = root.join("Real.md");
        std::fs::create_dir(folder.join("Sub")).unwrap();
        std::fs::write(&index, "# Course\n\nIntroduction\n\n- [Real](Real.md)\n- [Part2](Part2/)\n- [Gone](Gone.md)\n- [Web](https://example.org/)\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = menu_window(&root, &mut cx);
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        let row = |href: &str, vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let e = shell.read(cx).editor().unwrap().read(cx);
                let ix = e.index_view.as_ref().unwrap();
                let id = ix.slots.iter().find_map(|slot| match slot {
                    IndexSlot::Entry(r) if r.href == href => Some(&r.ix_id),
                    _ => None,
                }).expect("listed row");
                ix.shot_bounds.borrow().rows[id].center()
            })
        };
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open(&index, OpenDisposition::Default, w, cx)));
        let ed = vcx.update(|_, cx| shell.read(cx).editor().unwrap().clone());
        for mode in [Mode::Read, Mode::Edit] {
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
            draw(vcx);
            let prose = vcx.update(|_, cx| {
                let ix = ed.read(cx).index_view.as_ref().unwrap();
                ix.shot_bounds.borrow().prose.iter().max_by_key(|(block, _)| **block).unwrap().1.center()
            });
            for at in [prose, row("Gone.md", vcx), row("https://example.org/", vcx)] {
                right_press(vcx, at);
                vcx.update(|w, cx| {
                    assert!(shell.read(cx).tree_menu.is_none());
                    assert!(ed.read(cx).ctx_menu.is_some());
                    ed.update(cx, |e, cx| e.close_ctx_menu(true, w, cx));
                });
                draw(vcx);
            }
            for (href, path) in [("Real.md", &note), ("Part2/", &folder)] {
                let at = row(href, vcx);
                right_press(vcx, at);
                check_menu(&shell, path, vcx);
                vcx.simulate_keystrokes("escape");
                assert!(vcx.update(|w, cx| ed.read(cx).focus.is_focused(w)));
            }
        }
        let at = row("Real.md", vcx);
        vcx.simulate_click(at, Default::default());
        draw(vcx);
        for key in ["shift-f10", "menu"] {
            vcx.simulate_keystrokes(key);
            check_menu(&shell, &note, vcx);
            vcx.simulate_keystrokes("escape");
            assert!(vcx.update(|w, cx| ed.read(cx).focus.is_focused(w)));
        }
        vcx.simulate_mouse_down(at, MouseButton::Right, Default::default());
        vcx.simulate_mouse_move(at + gpui::point(px(0.0), px(40.0)), MouseButton::Right, Default::default());
        assert!(vcx.update(|_, cx| ed.read(cx).index_view.as_ref().unwrap().drag.is_none()));
        vcx.simulate_mouse_up(at, MouseButton::Right, Default::default());
        check_menu(&shell, &note, vcx);
        vcx.simulate_keystrokes("escape");

        let draft = "# Course\n\nUnsaved\n\n- [Real](Real.md)\n";
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.replace_text_in_memory(draft.into(), cx)));
        draw(vcx);
        let at = row("Real.md", vcx);
        right_press(vcx, at);
        check_menu(&shell, &note, vcx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            let ix = crate::treedialogs::find_tree_menu_entry(&s.tree_menu.as_ref().unwrap().items, "new-child").unwrap();
            assert!(s.activate_tree_menu_entry(ix, w, cx));
            assert!(s.tree_dialog.is_none());
            assert!(ed.read(cx).focus.is_focused(w));
            assert!(ed.read(cx).has_changes());
            assert_eq!(ed.read(cx).note_text(), draft);
        }));

        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_folder_page(folder.clone(), OpenDisposition::Default, w, cx)));
        draw(vcx);
        for (href, path) in [("Series.md", folder.join("Series.md")), ("Sub/", folder.join("Sub"))] {
            let at = row(href, vcx);
            right_press(vcx, at);
            check_menu(&shell, &path, vcx);
            vcx.simulate_keystrokes("escape");
            vcx.update(|w, cx| {
                let e = shell.read(cx).editor().unwrap().read(cx);
                assert!(e.is_generated_index() && e.focus.is_focused(w));
            });
        }

        let parent = row("Series.md", vcx);
        right_press(vcx, parent);
        let generated = vcx.update(|w, cx| shell.update(cx, |s, cx| {
            let id = s.editor().unwrap().entity_id();
            let ix = crate::treedialogs::find_tree_menu_entry(&s.tree_menu.as_ref().unwrap().items, "new-child").unwrap();
            assert!(s.activate_tree_menu_entry(ix, w, cx));
            assert!(matches!(s.tree_dialog, Some(crate::treedialogs::TreeDialog::AskCreateIndex { .. })));
            s.submit_tree_dialog(w, cx);
            id
        }));
        draw(vcx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            assert!(s.tree_input.read(cx).is_focused(w));
            s.tree_input.update(cx, |f, cx| f.set_text("Child", cx));
            s.submit_tree_dialog(w, cx);
        }));
        draw(vcx);
        assert!(folder.join("Child.md").is_file());
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            let tab = s.index_of(generated).unwrap();
            s.activate(tab, w, cx);
        }));
        draw(vcx);
        vcx.update(|_, cx| {
            let e = shell.read(cx).editor().unwrap().read(cx);
            assert!(!e.is_generated_index());
            let ix = e.index_view.as_ref().unwrap();
            assert!(ix.slots.windows(2).any(|pair| matches!((&pair[0], &pair[1]),
                (IndexSlot::Entry(p), IndexSlot::Entry(c))
                    if p.href == "Series.md" && c.href == "Child.md" && c.level == p.level + 1 && !c.missing
            )));
        });
    }

    /// A scroll moves the painted rows without painting them again.
    #[cfg(feature = "shot")]
    #[test]
    fn a_scrolled_index_row_opens_its_own_menu() {
        use crate::indexview::IndexSlot;
        use crate::modes::Mode;

        let dir = fixture("index-menu-scroll");
        let root = dir.path().canonicalize().unwrap();
        let index = root.join("_目录.md");
        let mut text = String::from("# Course\n\n");
        for n in 0..80 {
            std::fs::write(root.join(format!("N{n:02}.md")), "x\n").unwrap();
            if n < 60 {
                text.push_str(&format!("- [N{n:02}](N{n:02}.md)\n"));
            }
        }
        std::fs::write(&index, text).unwrap();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = menu_window(&root, &mut cx);
        vcx.update(|w, cx| {
            w.set_scroll_layers(true);
            shell.update(cx, |s, cx| s.open(&index, OpenDisposition::Default, w, cx));
        });
        let ed = vcx.update(|_, cx| shell.read(cx).editor().unwrap().clone());
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        draw(vcx);
        // Where a slot is now, by the list and not by what was painted.
        let live = |e: &crate::editor::Editor, is: &dyn Fn(&IndexSlot) -> bool| {
            let slot = e.index_view.as_ref().unwrap().slots.iter().position(is).expect("a slot");
            (slot, e.list.bounds_for_item(slot))
        };
        let row = |name: &'static str| move |slot: &IndexSlot| match slot {
            IndexSlot::Entry(r) => r.href == name,
            IndexSlot::UnlistedItem { child, .. } => child.name == name,
            _ => false,
        };
        let center = |name: &'static str, vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| live(ed.read(cx), &row(name)).1.expect("a row on screen").center())
        };

        // Before the next paint: N15 is where N05 was painted.
        let at = center("N05.md", vcx);
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let by = live(e, &row("N15.md")).1.unwrap().top() - live(e, &row("N05.md")).1.unwrap().top();
            e.list.scroll_by(by);
            assert!(live(e, &row("N15.md")).1.unwrap().contains(&at));
            assert!(e.try_open_index_ctx_menu(at, w, cx));
        }));
        vcx.run_until_parked();
        check_menu(&shell, &root.join("N15.md"), vcx);
        vcx.simulate_keystrokes("escape");
        draw(vcx);

        // After turns of the wheel, enough of them for the list to become a layer.
        let before = center("N25.md", vcx);
        vcx.simulate_mouse_move(before, None, Default::default());
        for _ in 0..4 {
            vcx.simulate_event(gpui::ScrollEvent {
                position: before,
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-40.0))),
                ..Default::default()
            });
            draw(vcx);
        }
        let after = center("N25.md", vcx);
        assert!(after.y < before.y, "the wheel moved the rows");
        right_press(vcx, after);
        check_menu(&shell, &root.join("N25.md"), vcx);
        vcx.simulate_keystrokes("escape");
        draw(vcx);

        // By keyboard, a row that was scrolled away comes back for its menu, here to the lower edge.
        let reveal = |name: &'static str, vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| ed.update(cx, |e, cx| {
                e.list.scroll_to_reveal_item(live(e, &row(name)).0);
                cx.notify();
            }));
            draw(vcx);
        };
        reveal("N59.md", vcx);
        let last = center("N59.md", vcx);
        vcx.simulate_click(last, Default::default());
        draw(vcx);
        reveal("N05.md", vcx);
        vcx.simulate_keystrokes("shift-f10");
        check_menu(&shell, &root.join("N59.md"), vcx);
        let menu_at = vcx.update(|_, cx| shell.read(cx).tree_menu.as_ref().unwrap().pos);
        let row_at = center("N59.md", vcx);
        assert!((menu_at.y - row_at.y).abs() < px(40.0), "{menu_at:?} is not at the row {row_at:?}");
        vcx.simulate_keystrokes("escape");

        // Rows that the page does not list.
        let to_end = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| ed.update(cx, |e, cx| {
                e.list.scroll_to_reveal_item(e.index_view.as_ref().unwrap().slots.len() - 1);
                w.refresh();
                cx.notify();
            }));
            draw(vcx);
        };
        to_end(vcx);
        let toggle = vcx.update(|_, cx| {
            ed.read(cx).index_view.as_ref().unwrap().shot_bounds.borrow().unlisted_toggle.expect("the toggle").center()
        });
        vcx.simulate_click(toggle, Default::default());
        draw(vcx);
        to_end(vcx);
        let at = vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.list.scroll_by(px(-60.0));
            let at = live(e, &row("N75.md")).1.expect("a row on screen").center();
            assert!(e.try_open_index_ctx_menu(at, w, cx));
            at
        }));
        vcx.run_until_parked();
        check_menu(&shell, &root.join("N75.md"), vcx);
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tree_menu.as_ref().unwrap().pos), at);
    }

    /// The rows of a folder linked twice have the same ids in both places.
    #[cfg(feature = "shot")]
    #[test]
    fn a_folder_listed_twice_has_a_menu_on_the_rows_of_both() {
        use crate::indexview::IndexSlot;

        let dir = fixture("index-menu-twice");
        let root = dir.path().canonicalize().unwrap();
        let index = root.join("_目录.md");
        let note = root.join("Part2").join("Series.md");
        std::fs::write(&index, "# Course\n\n- [One](Part2/)\n- [Two](Part2/)\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx) = menu_window(&root, &mut cx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open(&index, OpenDisposition::Default, w, cx)));
        let ed = vcx.update(|_, cx| shell.read(cx).editor().unwrap().clone());
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        draw(vcx);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            let ix = e.index_view.as_mut().unwrap();
            for slot in &ix.slots {
                if let IndexSlot::Entry(r) = slot {
                    e.modes.folds.folded.insert(format!("+{}", r.fold_key));
                }
            }
            ix.mark_dirty();
            cx.notify();
        }));
        draw(vcx);
        draw(vcx);
        let rows: Vec<_> = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let slots = &e.index_view.as_ref().unwrap().slots;
            slots.iter().enumerate().filter_map(|(i, slot)| match slot {
                IndexSlot::Entry(r) if r.child_path.as_deref() == Some(note.as_path()) => {
                    Some((r.ix_id.clone(), e.list.bounds_for_item(i).expect("a row on screen").center()))
                }
                _ => None,
            }).collect()
        });
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, rows[1].0);
        for (_, at) in rows {
            right_press(vcx, at);
            check_menu(&shell, &note, vcx);
            vcx.simulate_keystrokes("escape");
            draw(vcx);
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn ctrl_over_a_listed_note_or_a_recent_one_previews_it_until_the_page_goes() {
        use crate::shell_style::motion;
        use gpui::{Modifiers, VisualTestContext, point, size};
        use crate::settings::LibraryRoots;

        let dir = fixture("peek");
        let lib = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let index = lib.join("_目录.md");
        let mut index_text = std::fs::read_to_string(&index).unwrap();
        for i in 0..40 {
            index_text.push_str(&format!("- [Filler {i}](Extra.md)\n"));
        }
        std::fs::write(&index, index_text).unwrap();
        let recent = crate::appshell::Recent { entries: vec![lib.join("Extra.md"), index.clone()] };

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::treedialogs::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.path().join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let mut s = Shell::new(None, recent, style, "test-start-peek", 18, settings_path, window, cx);
            s.sidebar_visible = false;
            let mut roots = LibraryRoots::default();
            roots.add(lib);
            let mut tree = crate::tree::Tree::new(roots, cx);
            tree.refresh_all(cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(size(px(1280.0), px(1000.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        let sc = vcx.update(|_, cx| shell.read(cx).start_contents.clone());
        let heading = library::file_leading_heading(&index);
        assert!(heading.is_some());
        assert_eq!(vcx.update(|_, cx| sc.read(cx).recent_headings.get(&index).cloned()), heading);
        // The row the card is open for, and the one the page keeps lit.
        let shown = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let open = shell.read(cx).note_peek().read(cx).contents_row(sc.entity_id()).map(str::to_owned);
                assert_eq!(sc.read(cx).peek_open, open);
                open
            })
        };
        let rest = |vcx: &mut VisualTestContext, time| {
            vcx.executor().advance_clock(time);
            vcx.run_until_parked();
        };
        let ctrl = Modifiers { control: true, ..Default::default() };

        // Resting without Ctrl opens nothing; Ctrl then opens the note.
        let listed = vcx.update(|_, cx| sc.read(cx).shot_bounds.borrow().rows["Real numbers"].center());
        vcx.simulate_mouse_move(listed, None, Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL * 4);
        assert_eq!(shown(vcx), None);
        vcx.simulate_modifiers_change(ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert!(shown(vcx).is_some_and(|key| key.ends_with("real.md")));

        // The recent note above it: the card changes over sooner.
        let recent = crate::appshell::recent_item_bounds(0).expect("the recent row was painted").center();
        vcx.simulate_mouse_move(recent, None, ctrl);
        rest(vcx, motion::PEEK_RETARGET_HOVER);
        assert!(shown(vcx).is_some_and(|key| key.starts_with("recent:") && key.ends_with("extra.md")));

        // Beside both, the card closes.
        vcx.simulate_mouse_move(point(px(3.0), px(990.0)), None, Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!(shown(vcx), None);

        // After the row's menu the next move finds the row again. The wheel
        // cancels the wait even though no card has been painted yet.
        vcx.simulate_mouse_move(listed, None, Modifiers::default());
        vcx.simulate_mouse_down(listed, gpui::MouseButton::Right, Modifiers::default());
        vcx.simulate_mouse_up(listed, gpui::MouseButton::Right, Modifiers::default());
        assert!(vcx.update(|_, cx| shell.read(cx).tree_menu.is_some()));
        vcx.simulate_keystrokes("escape");
        assert!(vcx.update(|_, cx| shell.read(cx).tree_menu.is_none()));
        vcx.simulate_mouse_move(listed + point(px(1.0), px(0.0)), None, Modifiers::default());
        vcx.simulate_modifiers_change(ctrl);
        let waiting = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_waiting_for_contents())
        };
        assert!(waiting(vcx));
        vcx.simulate_event(gpui::ScrollEvent {
            position: listed,
            delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
            modifiers: ctrl,
            touch_phase: gpui::TouchPhase::Moved,
            source: Default::default(),
        });
        assert!(waiting(vcx), "Ctrl+touchpad does not cancel contents wait");
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        vcx.simulate_event(gpui::ScrollEvent {
            position: listed,
            delta: gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            modifiers: Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: Default::default(),
        });
        assert!(waiting(vcx), "upward wheel at top does not cancel contents wait");
        vcx.simulate_event(gpui::ScrollEvent {
            position: listed,
            delta: gpui::ScrollDelta::Lines(point(0.0, -1.0)),
            modifiers: Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: Default::default(),
        });
        assert!(!waiting(vcx));
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!(shown(vcx), None);
        vcx.update(|w, cx| {
            sc.update(cx, |s, cx| {
                s.list.scroll_to(gpui::ListOffset::default());
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.simulate_mouse_move(point(px(3.0), px(990.0)), None, Modifiers::default());

        // A note takes the page's place: its card goes with it.
        vcx.simulate_mouse_move(listed, None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert!(shown(vcx).is_some());
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.new_note(w, cx)));
        vcx.run_until_parked();
        assert_eq!(shown(vcx), None);
    }

    #[test]
    fn closed_folders_carry_page_counts_and_unlisted_rows_are_tagged() {
        let dir = fixture("counts-unlisted");
        let root_path = dir.path().to_path_buf();
        let plain = root_path.join("Plain");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(plain.join("p.md"), "# P\n").unwrap();
        let idx = root_path.join("_目录.md");
        let mut idx_text = std::fs::read_to_string(&idx).unwrap();
        idx_text.push_str("- [Plain](Plain/)\n");
        std::fs::write(&idx, idx_text).unwrap();

        let root_data = folder_data(&root_path).unwrap();
        let part2_node = root_data.rows.iter().find(|n| n.title == "Part2").unwrap();
        assert_eq!(part2_node.page_count, Some(1));

        let root_node = Node {
            kind: Kind::Folder(root_path.clone()),
            title: "fallback".into(),
            children: Vec::new(),
            page_count: None,
        };
        let mut folds = HashMap::new();
        let unlisted_key = format!("group:folder:{}", lower(&root_path));
        folds.insert(unlisted_key, false);
        let mut flat = Vec::new();
        flatten_subtree(
            &root_node,
            1,
            "",
            "0".into(),
            0.0,
            &HashSet::new(),
            false,
            &folds,
            &mut |folder, _| {
                (folder == root_path)
                    .then(|| (root_data.heading.clone(), Rc::new(root_data.rows.clone())))
            },
            &mut flat,
        );
        // Sibling `Deep` points to Part2/Series.md, so Part2 hides its raw count until read.
        let part2_row = flat.iter().find(|r| r.title == "Part2").unwrap();
        assert_eq!(part2_row.count, 0);
        assert!(!part2_row.unlisted);

        let plain_row = flat.iter().find(|r| r.title == "Plain").unwrap();
        assert_eq!(plain_row.count, 1);
        assert!(!plain_row.unlisted);

        let group_row = flat.iter().find(|r| r.kind == Kind::Group).unwrap();
        assert_eq!(group_row.count, 1);
        assert!(!group_row.unlisted);

        let extra_row = flat.iter().find(|r| r.title == "Extra page").unwrap();
        assert!(extra_row.unlisted);
    }

    #[test]
    fn a_page_listed_as_a_sibling_of_its_folder_is_deduplicated_and_excluded_from_count() {
        let dir = fixture("sibling-dedup");
        let root = dir.path();
        let topic = root.join("Topic");
        std::fs::create_dir_all(&topic).unwrap();
        std::fs::write(
            root.join("_目录.md"),
            "- [Topic](Topic/_目录.md)\n- [Solo](Topic/Solo.md)\n",
        )
        .unwrap();
        std::fs::write(topic.join("_目录.md"), "- [Solo](Solo.md)\n- [Own](Own.md)\n").unwrap();
        std::fs::write(topic.join("Solo.md"), "# Solo\n").unwrap();
        std::fs::write(topic.join("Own.md"), "# Own\n").unwrap();

        let key = |folder: &Path| format!("folder:{}", lower(folder));
        let count = |rows: &[FlatRow]| {
            let row = rows.iter().find(|r| matches!(&r.kind, Kind::Folder(p) if *p == topic)).unwrap();
            assert!(row.closed);
            row.count
        };
        let mut folds = HashMap::new();
        let mut read = Read::new();
        read_folder(&mut read, root);
        assert_eq!(count(&library_rows(root, &folds, &read)), 0);

        read_folder(&mut read, &topic);
        assert_eq!(count(&library_rows(root, &folds, &read)), 1);

        folds.insert(key(&topic), false);
        let rows = library_rows(root, &folds, &read);
        let listed: Vec<(&str, usize)> = rows
            .iter()
            .filter(|r| r.level > 1 && r.kind != Kind::Group)
            .map(|r| (r.title.as_str(), r.level))
            .collect();
        assert_eq!(listed, [("Topic", 2), ("Own", 3), ("Solo", 2)]);
    }

    type Read = HashMap<PathBuf, (Option<String>, Rc<Vec<Node>>)>;

    fn read_folder(read: &mut Read, folder: &Path) {
        let data = folder_data(folder).unwrap();
        read.insert(folder.to_path_buf(), (data.heading, Rc::new(data.rows)));
    }

    /// The rows of the library at `root`, of which the folders in `read` are read.
    fn library_rows(root: &Path, folds: &HashMap<String, bool>, read: &Read) -> Vec<FlatRow> {
        let node = Node {
            kind: Kind::Folder(root.to_path_buf()),
            title: "Library".into(),
            children: Vec::new(),
            page_count: None,
        };
        let mut out = Vec::new();
        flatten_subtree(
            &node,
            1,
            "",
            "0".into(),
            0.0,
            &HashSet::new(),
            false,
            folds,
            &mut |folder, _| read.get(folder).cloned(),
            &mut out,
        );
        out
    }

    #[test]
    fn a_closed_folder_counts_the_pages_it_lists_when_open() {
        let dir = fixture("closed-count");
        let root = dir.path();
        let (topic, plain) = (root.join("Topic"), root.join("Plain"));
        std::fs::create_dir_all(&topic).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(
            root.join("_目录.md"),
            "- [Topic](Topic/_目录.md)\n  - [Inline](Topic/Inline.md)\n- [Plain](Plain/)\n",
        )
        .unwrap();
        std::fs::write(
            topic.join("_目录.md"),
            "- [Inline](Inline.md)\n  - [Under](Under.md)\n- [Own](Own.md)\n",
        )
        .unwrap();
        for name in ["Inline", "Under", "Own", "Extra"] {
            std::fs::write(topic.join(format!("{name}.md")), format!("# {name}\n")).unwrap();
        }
        std::fs::write(plain.join("a.md"), "# A\n").unwrap();
        std::fs::write(plain.join("b.md"), "# B\n").unwrap();

        let count = |rows: &[FlatRow], folder: &Path| {
            let row = rows.iter().find(|r| matches!(&r.kind, Kind::Folder(p) if p == folder)).unwrap();
            assert!(row.closed);
            row.count
        };
        let mut folds = HashMap::new();
        let mut read = Read::new();
        read_folder(&mut read, root);
        let rows = library_rows(root, &folds, &read);
        // Topic's own pages may include the one nested under it: no number yet.
        assert_eq!(count(&rows, &topic), 0);
        assert_eq!(count(&rows, &plain), 2);

        // What was read comes before what was counted earlier.
        std::fs::write(plain.join("c.md"), "# C\n").unwrap();
        read_folder(&mut read, &topic);
        read_folder(&mut read, &plain);
        let rows = library_rows(root, &folds, &read);
        assert_eq!(count(&rows, &topic), 3);
        assert_eq!(count(&rows, &plain), 3);

        folds.insert(format!("folder:{}", lower(&topic)), false);
        let rows = library_rows(root, &folds, &read);
        let listed: Vec<&str> =
            rows.iter().filter(|r| r.level == 3 && r.kind != Kind::Group).map(|r| r.title.as_str()).collect();
        assert_eq!(listed, ["Inline", "Under", "Own"]);
    }

    #[test]
    fn a_page_listed_levels_above_a_folder_is_left_out_and_not_counted() {
        let dir = fixture("listed-above");
        let root = dir.path();
        let (a, b) = (root.join("A"), root.join("A").join("B"));
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(root.join("_目录.md"), "- [A](A/_目录.md)\n  - [Xx](A/B/Xx.md)\n").unwrap();
        std::fs::write(a.join("_目录.md"), "- [B](B/_目录.md)\n").unwrap();
        std::fs::write(b.join("_目录.md"), "- [Xx](Xx.md)\n- [Yy](Yy.md)\n").unwrap();
        for name in ["Xx", "Yy"] {
            std::fs::write(b.join(format!("{name}.md")), format!("# {name}\n")).unwrap();
        }
        let key = |folder: &Path| format!("folder:{}", lower(folder));
        let count = |rows: &[FlatRow]| {
            let row = rows.iter().find(|r| matches!(&r.kind, Kind::Folder(p) if *p == b)).unwrap();
            assert!(row.closed);
            row.count
        };
        let mut folds = HashMap::from([(key(&a), false)]);
        let mut read = Read::new();
        read_folder(&mut read, root);
        read_folder(&mut read, &a);
        // One of the two pages counted in B may be the one listed under A.
        assert_eq!(count(&library_rows(root, &folds, &read)), 0);
        read_folder(&mut read, &b);
        assert_eq!(count(&library_rows(root, &folds, &read)), 1);

        folds.insert(key(&b), false);
        let rows = library_rows(root, &folds, &read);
        let listed: Vec<(&str, usize)> = rows
            .iter()
            .filter(|r| r.level > 1 && r.kind != Kind::Group)
            .map(|r| (r.title.as_str(), r.level))
            .collect();
        assert_eq!(listed, [("A", 2), ("Xx", 3), ("B", 3), ("Yy", 4)]);
    }

    #[test]
    fn a_page_listed_above_is_left_out_of_the_unlisted_group() {
        let dir = fixture("listed-above-group");
        let root = dir.path();
        let a = root.join("A");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(root.join("_目录.md"), "- [A](A/_目录.md)\n  - [Xx](A/Xx.md)\n").unwrap();
        std::fs::write(a.join("_目录.md"), "- [Own](Own.md)\n").unwrap();
        for name in ["Xx", "Own", "Zz"] {
            std::fs::write(a.join(format!("{name}.md")), format!("# {name}\n")).unwrap();
        }
        let key = format!("folder:{}", lower(&a));
        let group = format!("group:{key}");
        let folds = HashMap::from([(key, false), (group.clone(), false)]);
        let mut read = Read::new();
        read_folder(&mut read, root);
        read_folder(&mut read, &a);
        let rows = library_rows(root, &folds, &read);
        assert_eq!(rows.iter().filter(|r| r.title == "Xx").count(), 1);
        assert_eq!(rows.iter().find(|r| r.fold_key == group).unwrap().count, 1);
        assert!(rows.iter().any(|r| r.title == "Zz" && r.unlisted));

        // Nothing is left for the group.
        std::fs::remove_file(a.join("Zz.md")).unwrap();
        read_folder(&mut read, &a);
        let rows = library_rows(root, &folds, &read);
        assert_eq!(rows.iter().filter(|r| r.title == "Xx").count(), 1);
        assert!(rows.iter().all(|r| r.fold_key != group));
    }

    #[test]
    fn a_page_moved_up_beside_a_deeper_folder_is_not_listed_in_it_again() {
        let dir = fixture("moved-up");
        let root = dir.path();
        let (a, b) = (root.join("A"), root.join("A").join("B"));
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(root.join("_目录.md"), "- [A](A/_目录.md)\n  - [B](A/B/_目录.md)\n").unwrap();
        std::fs::write(a.join("_目录.md"), "- [B](B/_目录.md)\n  - [Yy](B/Yy.md)\n").unwrap();
        std::fs::write(b.join("_目录.md"), "- [Xx](Xx.md)\n- [Yy](Yy.md)\n").unwrap();
        for name in ["Xx", "Yy"] {
            std::fs::write(b.join(format!("{name}.md")), format!("# {name}\n")).unwrap();
        }
        let key = |folder: &Path| format!("folder:{}", lower(folder));
        let count = |rows: &[FlatRow]| {
            let row = rows.iter().find(|r| matches!(&r.kind, Kind::Folder(p) if *p == b)).unwrap();
            assert!(row.closed);
            row.count
        };
        let mut folds = HashMap::from([(key(&a), false)]);
        let mut read = Read::new();
        read_folder(&mut read, root);
        read_folder(&mut read, &a);
        // One of the two pages counted in B stands beside it.
        assert_eq!(count(&library_rows(root, &folds, &read)), 0);
        read_folder(&mut read, &b);
        assert_eq!(count(&library_rows(root, &folds, &read)), 1);

        folds.insert(key(&b), false);
        let rows = library_rows(root, &folds, &read);
        let listed: Vec<(&str, usize)> = rows
            .iter()
            .filter(|r| r.level > 1 && r.kind != Kind::Group)
            .map(|r| (r.title.as_str(), r.level))
            .collect();
        assert_eq!(listed, [("A", 2), ("B", 3), ("Xx", 4), ("Yy", 3)]);
    }

    #[test]
    fn what_an_unlisted_folder_lists_is_listed() {
        let dir = fixture("unlisted-folder");
        let root = dir.path();
        let zed = root.join("Zed");
        std::fs::create_dir_all(&zed).unwrap();
        std::fs::write(zed.join("_目录.md"), "- [One](One.md)\n").unwrap();
        std::fs::write(zed.join("One.md"), "# One\n").unwrap();
        std::fs::write(zed.join("Two.md"), "# Two\n").unwrap();
        let mut read = Read::new();
        read_folder(&mut read, root);
        read_folder(&mut read, &zed);
        let zed_key = format!("folder:{}", lower(&zed));
        let folds = HashMap::from([
            (format!("group:folder:{}", lower(root)), false),
            (format!("group:{zed_key}"), false),
            (zed_key, false),
        ]);
        let rows = library_rows(root, &folds, &read);
        let folder = rows.iter().find(|r| matches!(&r.kind, Kind::Folder(p) if *p == zed)).unwrap();
        assert!(folder.unlisted);
        let unlisted = |title: &str| rows.iter().find(|r| r.title == title).unwrap().unlisted;
        assert!(!unlisted("One"));
        assert!(unlisted("Two"));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn leaving_the_start_page_stops_its_glide() {
        let dir = fixture("glide");
        let index: String = (0..300).map(|n| format!("- [Note{n:03}](n{n:03}.md)\n")).collect();
        std::fs::write(dir.path().join("_目录.md"), index).unwrap();
        let root = dir.path().to_path_buf();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let (sc, vcx) = cx.add_window_view(move |_, cx| {
            let mut s = StartContents::new(cx);
            s.folds.clear();
            s.roots = vec![root];
            s
        });
        vcx.simulate_resize(gpui::size(px(900.0), px(400.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            sc.update(cx, |s, cx| {
                s.page_scroll(true, w, cx);
                assert!(s.smooth.is_animating());
                s.hidden(cx);
                assert!(!s.smooth.is_animating());
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_open_start_page_follows_navigation_size_and_keeps_the_place() {
        use gpui::{ListOffset, size};

        let mut settings = crate::settings::current();
        settings.ui_size = 10;
        settings.body_size = 9;
        crate::settings::set(settings.clone());
        let dir = fixture("rescale");
        // More rows than the list measures while idle: the far ones keep their estimates.
        let index: String = (0..300).map(|n| format!("- [Note{n:03}](n{n:03}.md)\n")).collect();
        std::fs::write(dir.path().join("_目录.md"), index).unwrap();
        let root = dir.path().to_path_buf();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (sc, vcx) = cx.add_window_view(move |_, cx| {
            let mut s = StartContents::new(cx);
            s.folds.clear();
            s.roots = vec![root];
            s
        });
        vcx.simulate_resize(size(px(900.0), px(400.0)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            sc.update(cx, |s, cx| {
                s.list.scroll_to(ListOffset { item_ix: 100, offset_in_item: px(20.0) });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let state = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let s = sc.read(cx);
                assert!(!s.list.is_item_measured(290));
                assert_eq!(s.list.idle_unmeasured(), 0);
                let far = s.list.item_span(290).expect("an estimate for every row").1;
                (s.nav_size, s.list.logical_scroll_top(), f32::from(far))
            })
        };
        let (small, _, far) = state(vcx);
        let rh10 = crate::shell_style::ui_scale_for(10).row_h;
        assert_eq!(small, 10.0);
        assert_eq!(far, rh10);

        // Reading size and width leave both the row and the offset in it alone.
        settings.body_size = 36;
        crate::settings::set(settings.clone());
        vcx.simulate_resize(size(px(1920.0), px(400.0)));
        vcx.run_until_parked();
        let (wide, top, far) = state(vcx);
        assert_eq!((wide, far), (small, rh10));
        assert_eq!(top.item_ix, 100);
        assert!((f32::from(top.offset_in_item) - 20.0).abs() < 0.5);

        settings.ui_size = 14;
        crate::settings::set(settings);
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let (large, top, far) = state(vcx);
        let rh14 = crate::shell_style::ui_scale_for(14).row_h;
        assert_eq!((large, far), (14.0, rh14));
        assert_eq!(top.item_ix, 100);
        let expected_off = 20.0 * rh14 / rh10;
        assert!((f32::from(top.offset_in_item) - expected_off).abs() < 0.5, "{:?}", top.offset_in_item);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_start_live_keys_offscreen_reveal_fold_scroll_anchor_and_depth_indent() {
        use gpui::{ListOffset, size};

        let dir = Fixture(
            std::env::temp_dir().join(format!("marklore-start-live-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(dir.path());
        let root = dir.path();
        std::fs::create_dir_all(root).unwrap();
        let mut idx = String::from(
            "# Live Root\n\n- [GroupA](a.md)\n  - [Child1](a1.md)\n    - [Deep1](a1_deep.md)\n",
        );
        std::fs::write(root.join("a.md"), "# GroupA\n").unwrap();
        std::fs::write(root.join("a1.md"), "# Child1\n").unwrap();
        std::fs::write(root.join("a1_deep.md"), "# Deep1\n").unwrap();
        for k in 2..=6usize {
            idx.push_str(&format!("  - [Child{k}](a{k}.md)\n"));
            std::fs::write(root.join(format!("a{k}.md")), format!("# Child{k}\n")).unwrap();
        }
        for n in 1..=20usize {
            idx.push_str(&format!("- [Note{n:02}](n{n:02}.md)\n"));
            std::fs::write(root.join(format!("n{n:02}.md")), format!("# Note{n:02}\n")).unwrap();
        }
        std::fs::write(root.join("_目录.md"), idx).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let root_path = root.to_path_buf();
        let recent_note = root.join("a.md");
        let (sc, vcx) = cx.add_window_view(move |window, cx| {
            let mut s = StartContents::new(cx);
            s.folds.clear();
            s.roots = vec![root_path];
            s.recent_shown = vec![recent_note];
            window.focus(&s.focus, cx);
            s
        });
        vcx.simulate_resize(size(px(900.0), px(260.0)));
        vcx.run_until_parked();

        // Tab crosses Action -> ClearRecent -> Recent -> first contents Row.
        let mut tab_stops = Vec::new();
        for _ in 0..6 {
            vcx.simulate_keystrokes("tab");
            vcx.run_until_parked();
            tab_stops.push(vcx.update(|_, cx| sc.read(cx).script_focus()));
        }
        assert_eq!(
            tab_stops,
            vec![
                "action:open",
                "action:folder",
                "action:new",
                "recent:clear",
                "recent:0",
                "row:Live Root",
            ]
        );

        // Step down to GroupA, expand GroupA and Child1 via Right arrow, and verify painted indentation per depth.
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| sc.read(cx).script_focus()), "row:GroupA");
        // Right expands GroupA, second Right enters Child1, third Right expands Child1, fourth Right enters Deep1.
        for expected in ["row:GroupA", "row:Child1", "row:Child1", "row:Deep1"] {
            vcx.simulate_keystrokes("right");
            vcx.run_until_parked();
            assert_eq!(vcx.update(|_, cx| sc.read(cx).script_focus()), expected);
        }
        vcx.update(|_, cx| {
            let s = sc.read(cx);
            let b = s.shot_bounds.borrow();
            let x1 = f32::from(b.rows.get("Live Root").expect("L1 painted").origin.x);
            let x2 = f32::from(b.rows.get("GroupA").expect("L2 painted").origin.x);
            let x3 = f32::from(b.rows.get("Child1").expect("L3 painted").origin.x);
            let x4 = f32::from(b.rows.get("Deep1").expect("L4 painted").origin.x);
            use crate::shell_style::sidebar;
            let step = crate::indexrow::indent_px(1);
            assert!(((x2 - x1) - step).abs() < 0.5);
            assert!(((x3 - x2) - step).abs() < 0.5);
            assert!(((x4 - x3) - step).abs() < 0.5);

            let root_fk = s.flat_rows[0].fold_key.clone();
            let group_fk = s.flat_rows.iter().find(|r| r.title == "GroupA").unwrap().fold_key.clone();
            let tw1 = f32::from(b.twisties.get("Live Root").expect("L1 twisty painted").center().x);
            let tw2 = f32::from(b.twisties.get("GroupA").expect("L2 twisty painted").center().x);
            // The guide stands clear of the next twisty.
            let rail = b.rails.get(&root_fk).expect("rail 0 painted");
            assert_eq!(rail.size.width, px(sidebar::GUIDE));
            assert!(rail.right() <= b.twisties["GroupA"].left());
            assert_eq!(b.twisties["GroupA"].size, size(px(21.0), px(26.0)));
            let r0 = f32::from(rail.right()) - sidebar::GUIDE * 0.5;
            let r1 = f32::from(b.rails.get(&group_fk).expect("rail 1 painted").right()) - sidebar::GUIDE * 0.5;
            assert!((r0 - tw1).abs() <= 1.0, "rail 0 ({r0}) aligns under L1 twisty ({tw1})");
            assert!((r1 - tw2).abs() <= 1.0, "rail 1 ({r1}) aligns under L2 twisty ({tw2})");
            assert!(((r1 - r0) - step).abs() < 0.5);
        });

        // Collapse Child1 and GroupA via Left arrow.
        for expected in ["row:Child1", "row:Child1", "row:GroupA", "row:GroupA"] {
            vcx.simulate_keystrokes("left");
            vcx.run_until_parked();
            assert_eq!(vcx.update(|_, cx| sc.read(cx).script_focus()), expected);
        }
        assert!(vcx.update(|_, cx| !sc.read(cx).flat_rows.iter().any(|r| r.title == "Child1")));

        // Stepping Down off screen reveals the last row into the 260px viewport and clamps at the end.
        for _ in 0..25 {
            vcx.simulate_keystrokes("down");
        }
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = sc.read(cx);
            assert_eq!(s.script_focus(), "row:Note20");
            assert!(s.list.logical_scroll_top().item_ix > 0);
            assert!(s.script_state().contains("last_visible=true"), "state={}", s.script_state());
        });

        // Tab from last row wraps to action:open and reveals the header slot (item 0),
        // whatever thumb is held.
        vcx.update(|_, cx| {
            let s = sc.read(cx);
            s.scrollbar.hold_for_test(&s.list, &s.smooth);
        });
        vcx.simulate_keystrokes("tab");
        vcx.update(|_, cx| assert!(!sc.read(cx).scrollbar.is_held()));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = sc.read(cx);
            assert_eq!(s.script_focus(), "action:open");
            assert_eq!(s.list.logical_scroll_top().item_ix, 0);
        });

        // Scroll anchoring when a fold opens above the viewport: scroll to Note10 (item 12),
        // then expand GroupA (item 2, above viewport) and verify Note10 stays anchored at the top.
        let group_a_fk = vcx.update(|_, cx| {
            sc.update(cx, |s, cx| {
                s.list.scroll_to(ListOffset { item_ix: 12, offset_in_item: px(0.0) });
                cx.notify();
                s.flat_rows.iter().find(|r| r.title == "GroupA").unwrap().fold_key.clone()
            })
        });
        vcx.run_until_parked();
        let (anchor_title, anchor_y_before) = vcx.update(|_, cx| {
            let s = sc.read(cx);
            let top = s.list.logical_scroll_top();
            assert_eq!(top.item_ix, 12);
            let title = s.flat_rows[top.item_ix - 1].title.clone();
            let y = f32::from(s.shot_bounds.borrow().rows.get(&title).expect("anchor row painted").origin.y);
            (title, y)
        });
        assert_eq!(anchor_title, "Note10");

        vcx.update(|_, cx| sc.update(cx, |s, cx| s.set_closed(group_a_fk, false, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = sc.read(cx);
            let top = s.list.logical_scroll_top();
            // GroupA opened 6 level-3 children (Child1..Child6; Deep1 stays closed under Child1).
            assert_eq!(top.item_ix, 12 + 6);
            assert_eq!(s.flat_rows[top.item_ix - 1].title, anchor_title);
            let y_after = f32::from(
                s.shot_bounds
                    .borrow()
                    .rows
                    .get(&anchor_title)
                    .expect("anchor row still painted")
                    .origin.y,
            );
            assert!(
                (y_after - anchor_y_before).abs() < 1.0,
                "anchor y drifted: before={anchor_y_before} after={y_after}"
            );
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn open_start_page_counts_follow_outside_changes_for_closed_and_reclosed_folders() {
        use gpui::size;

        let dir = Fixture(
            std::env::temp_dir().join(format!("marklore-start-watch-counts-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(dir.path());
        let root = dir.path();
        let plain = root.join("Plain");
        let deep = root.join("A").join("B");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(
            root.join("_目录.md"),
            "# Root\n\n- [Plain](Plain/)\n- [Deep](A/B/_目录.md)\n",
        )
        .unwrap();
        std::fs::write(plain.join("p1.md"), "# P1\n").unwrap();
        std::fs::write(deep.join("_目录.md"), "# Deep\n\n- [d1](d1.md)\n").unwrap();
        std::fs::write(deep.join("d1.md"), "# D1\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let root_path = root.to_path_buf();
        let (sc, vcx) = cx.add_window_view(move |_, cx| {
            let mut s = StartContents::new(cx);
            s.folds.clear();
            s.roots = vec![root_path];
            s
        });
        vcx.simulate_resize(size(px(900.0), px(400.0)));
        vcx.run_until_parked();

        let count_of = |vcx: &mut gpui::VisualTestContext, title: &str| {
            vcx.update(|_, cx| {
                sc.read(cx)
                    .flat_rows
                    .iter()
                    .find(|r| r.title == title)
                    .map(|r| r.count)
            })
        };
        assert_eq!(count_of(vcx, "Plain"), Some(1));
        assert_eq!(count_of(vcx, "Deep"), Some(1));

        // Open and close Plain so it is cached in `loaded`, then add files to both folders.
        let plain_key = format!("folder:{}", lower(&plain));
        vcx.update(|_, cx| sc.update(cx, |s, cx| s.set_closed(plain_key.clone(), false, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| sc.update(cx, |s, cx| s.set_closed(plain_key, true, cx)));
        vcx.run_until_parked();

        std::fs::write(plain.join("p2.md"), "# P2\n").unwrap();
        std::fs::write(deep.join("d2.md"), "# D2\n").unwrap();
        std::fs::write(deep.join("_目录.md"), "# Deep\n\n- [d1](d1.md)\n- [d2](d2.md)\n").unwrap();
        vcx.update(|_, cx| {
            sc.update(cx, |s, cx| {
                s.on_disk_changes(
                    false,
                    &[plain.clone(), deep.clone()],
                    &[plain.join("p2.md"), deep.join("_目录.md")],
                    cx,
                );
            });
        });
        vcx.run_until_parked();

        assert_eq!(count_of(vcx, "Plain"), Some(2));
        assert_eq!(count_of(vcx, "Deep"), Some(2));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn loaded_folder_cache_matches_case_insensitively() {
        let mut cx = gpui::TestAppContext::single();
        let (sc, _) = cx.add_window_view(|_, cx| StartContents::new(cx));
        cx.update(|cx| {
            sc.update(cx, |s, cx| {
                let upper = PathBuf::from("/kb/Part2");
                let lower_dir = PathBuf::from("/kb/part2");
                s.roots = vec![PathBuf::from("/kb")];
                s.loaded.insert(
                    marklore_core::backlinks::path_key(&upper),
                    (
                        upper.clone(),
                        Loaded::Ready {
                            heading: None,
                            rows: Rc::new(Vec::new()),
                            at: Instant::now(),
                            disk_gen: 0,
                            stale: false,
                            refreshing: false,
                        },
                    ),
                );
                assert!(s.loaded.contains_key(&marklore_core::backlinks::path_key(&lower_dir)));
                assert!(s.folder_entry(&lower_dir, false, cx).is_some());
                s.on_disk_changes(false, &[lower_dir.clone()], &[], cx);
                assert!(s.folder_entry(&upper, false, cx).is_none());
                assert!(s.loaded.len() == 1);
            });
        });
    }

    /// The lines of the start page's contents are those of an index page.
    #[cfg(feature = "shot")]
    #[test]
    fn a_line_stays_lit_along_its_rows_and_a_press_on_it_folds() {
        use gpui::{Modifiers, Point, VisualTestContext, point, size};

        let dir = Fixture(std::env::temp_dir().join(format!("marklore-start-guide-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(dir.path());
        std::fs::create_dir_all(dir.path()).unwrap();
        let mut index = String::from("# Guide Root\n\n");
        for n in 1..=6 {
            index.push_str(&format!("- [Note{n}](n{n}.md)\n"));
            std::fs::write(dir.path().join(format!("n{n}.md")), format!("# Note{n}\n")).unwrap();
        }
        std::fs::write(dir.path().join("_目录.md"), index).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let root = dir.path().to_path_buf();
        let (sc, vcx) = cx.add_window_view(move |window, cx| {
            let mut s = StartContents::new(cx);
            s.folds.clear();
            s.roots = vec![root];
            window.focus(&s.focus, cx);
            s
        });
        vcx.simulate_resize(size(px(900.0), px(1000.0)));
        vcx.run_until_parked();
        let on_line = |vcx: &mut VisualTestContext, title: &str| {
            vcx.update(|_, cx| {
                let s = sc.read(cx);
                let bounds = s.shot_bounds.borrow();
                let line = bounds.rails.get(&s.flat_rows[0].fold_key).expect("the line is painted");
                point(line.center().x, bounds.rows.get(title).expect("the row is painted").center().y)
            })
        };
        let lit = |vcx: &mut VisualTestContext| vcx.update(|_, cx| sc.read(cx).guides.drawn_key());
        let lit_at = |vcx: &mut VisualTestContext, at: Point<Pixels>| {
            vcx.simulate_mouse_move(at, None, Modifiers::default());
            vcx.run_until_parked();
            lit(vcx)
        };
        let root_key = vcx.update(|_, cx| sc.read(cx).flat_rows[0].fold_key.clone());
        let (from, to) = (on_line(vcx, "Note1"), on_line(vcx, "Note6"));
        let mut at = from;
        while at.y < to.y {
            assert_eq!(lit_at(vcx, at).as_ref(), Some(&root_key), "{at:?}, from {from:?} to {to:?}");
            at.y += px(5.0);
        }
        vcx.simulate_keystrokes("ctrl-f9");
        assert_eq!(lit(vcx).as_ref(), Some(&root_key), "after a key");
        assert_eq!(lit_at(vcx, point(to.x - px(10.0), to.y)).as_ref(), Some(&root_key));
        assert_eq!(lit_at(vcx, point(to.x - px(13.0), to.y)), None);

        lit_at(vcx, to);
        vcx.simulate_mouse_down(to, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = sc.read(cx);
            assert!(s.flat_rows[0].closed, "folded before the button comes up");
            assert!(s.flat_rows.iter().all(|row| row.title != "Note1"));
        });
    }

    #[test]
    fn ambiguous_entry_shows_case_hint_on_start_page() {
        let row = FlatRow {
            id_path: "ambig".into(),
            fold_key: "ambiguous::X".into(),
            level: 1,
            kind: Kind::Ambiguous,
            title: "X".into(),
            expandable: false,
            closed: false,
            count: 0,
            unlisted: false,
            ancestor_rails: Vec::new(),
            top_pad: 0.0,
        };
        let shown = StartContents::flat_row_display_title(&row);
        assert_eq!(shown, indexrow::ambiguous_row_title("X"));
        assert!(shown.contains("请按文件名的实际大小写修改链接"), "{shown}");

        let dir = Fixture(
            marklore_core::paths::canonical_temp_dir()
                .join(format!("marklore-start-ambig-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(dir.path());
        std::fs::create_dir_all(dir.path()).unwrap();
        std::fs::write(dir.path().join("Dup.md"), "# Upper\n").unwrap();
        if std::fs::File::create_new(dir.path().join("dup.md")).is_ok() {
            std::fs::write(dir.path().join("_目录.md"), "- [X](DUP.md)\n").unwrap();
            let data = folder_data(dir.path()).unwrap();
            assert_eq!(data.rows.len(), 2);
            assert_eq!(data.rows[0].kind, Kind::Ambiguous);
            assert_eq!(data.rows[1].kind, Kind::Group);
            assert_eq!(data.rows[1].title, "未列入目录");
            let unlisted: Vec<&str> = data.rows[1]
                .children
                .iter()
                .filter_map(|n| match &n.kind {
                    Kind::Note(p) => p.file_name().and_then(|s| s.to_str()),
                    _ => None,
                })
                .collect();
            assert!(unlisted.contains(&"Dup.md") && unlisted.contains(&"dup.md"), "{unlisted:?}");
            let node_row = FlatRow { kind: data.rows[0].kind.clone(), title: data.rows[0].title.clone(), ..row };
            assert_eq!(StartContents::flat_row_display_title(&node_row), indexrow::ambiguous_row_title("X"));
        }
    }

    #[test]
    fn explicit_ambiguous_index_file_is_not_opened_or_followed_on_start_page() {
        let dir = Fixture(
            marklore_core::paths::canonical_temp_dir()
                .join(format!("marklore-start-explicit-ambig-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(dir.path());
        let sub = dir.path().join("Sub");
        let deep = dir.path().join("a").join("Sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(sub.join("SUMMARY.md"), "# Upper\n").unwrap();
        if std::fs::File::create_new(sub.join("summary.md")).is_ok() {
            std::fs::write(sub.join("summary.md"), "# Lower\n").unwrap();
            std::fs::write(deep.join("SUMMARY.md"), "# Deep Upper\n").unwrap();
            std::fs::write(deep.join("summary.md"), "# Deep Lower\n").unwrap();
            std::fs::write(
                dir.path().join("_目录.md"),
                "- [Direct](Sub/SuMmArY.md)\n- [Deep](a/Sub/SuMmArY.md)\n",
            )
            .unwrap();
            let data = folder_data(dir.path()).unwrap();
            assert_eq!(data.rows[0].kind, Kind::Ambiguous);
            assert_eq!(data.rows[0].title, "Direct");
            assert_eq!(data.rows[0].kind.menu_target(), None);
            assert_eq!(data.rows[1].kind, Kind::Ambiguous);
            assert_eq!(data.rows[1].title, "Deep");
            assert_eq!(data.rows[1].kind.menu_target(), None);
            // Neither direct folder `Sub` nor `a` was consumed as listed.
            let group = data.rows.iter().find(|r| r.kind == Kind::Group).expect("unlisted group");
            let names: Vec<&str> = group
                .children
                .iter()
                .filter_map(|n| match &n.kind {
                    Kind::Folder(p) => p.file_name().and_then(|s| s.to_str()),
                    _ => None,
                })
                .collect();
            assert!(names.contains(&"Sub"), "{names:?}");
        }
    }
}
