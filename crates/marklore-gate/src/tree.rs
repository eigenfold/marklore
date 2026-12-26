//! Flat visible rows and range rendering adapted from Ely's lists/tree/{model,row}.rs,
//! copyright (c) 2026 Ely GPUI Component contributors. Sidebar geometry adapted from
//! Quiet.md src/sidebar.rs, copyright (c) 2026 s1dashu. MIT, see THIRD_PARTY.md.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, Bounds, Context, CursorStyle, DispatchPhase, Empty, Entity, FocusHandle, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent, UniformListScrollHandle, Window, canvas, div, px};
use marklore_core::i18n::{is_en, t, tf};
use marklore_core::library::{self, Entry};
use marklore_core::treeops::{self, DropPlace, IndexEdit};

use crate::editor::OpenDisposition;
use crate::icons::{self, Icon};
use crate::indexrow::{Disclosure, HierarchyList, HierarchyRow, HorizontalStep, RowRole, VerticalStep};
use crate::linkpreview::{
    ListPeek, PeekLocation, PeekPlacement, PeekRequest, PeekSourceKind, PeekTrigger, list_peek_hover_blocked,
    wait_to_peek,
};
use crate::settings::LibraryRoots;
use crate::shell::Shell;
use crate::shell_style::{focus, sidebar as css, space, tabular_nums, ui_font};
use crate::treedialogs::{TreeIndexRequest, TreeRenameKey, TreeTrashKey};

#[path = "tree_index.rs"]
mod tree_index;
use tree_index::*;

#[path = "tree_badges.rs"]
mod tree_badges;
pub(crate) use tree_badges::{BadgeCheck, BadgeWork, Rechecks, path_via_link};
use tree_badges::{BadgeDeps, FoldedProbes, FolderLinks};

#[path = "tree_keys.rs"]
mod tree_keys;
pub(crate) use tree_keys::bind_keys;
#[cfg(feature = "shot")]
pub(crate) use tree_keys::try_step;
#[path = "tree_view.rs"]
mod tree_view;
#[cfg(test)]
use tree_view::{TreeRowClick, classify_tree_click};
#[cfg(feature = "shot")]
pub(crate) use tree_view::shot_tree_header_bounds;

struct Row {
    entry: Entry,
    depth: usize,
    has_pages: bool,
    sortable: bool,
    // The name box of a new entry (Electron library.js askName's `.tree-new`).
    input: bool,
    index_name: Option<String>,
    missing_count: usize,
    closed_count: Option<usize>,
    separator: bool,
    unlisted_count: usize,
    unlisted_open: bool,
}

impl Row {
    fn is_note(&self) -> bool {
        !self.separator && !self.input && !self.entry.directory
    }

    fn new(entry: Entry, depth: usize) -> Self {
        Self {
            entry, depth, has_pages: false, sortable: false, input: false, index_name: None,
            missing_count: 0, closed_count: None, separator: false, unlisted_count: 0, unlisted_open: false,
        }
    }

    fn synthetic(path: PathBuf, name: String, label: String, directory: bool, depth: usize) -> Self {
        Self::new(Entry { path, name, label, directory, depth: 0, excerpt: None, page_count: None }, depth)
    }
}

fn project_rows(rows: &[Row], is_expanded: impl Fn(&Row) -> bool) -> Vec<HierarchyRow> {
    rows.iter().map(|r| {
        let path = r.entry.path.to_string_lossy();
        let (id, role) = if r.input {
            ("input".into(), RowRole::InlineInput)
        } else if r.separator {
            (format!("unlisted:{path}"), RowRole::Group)
        } else {
            (path.into_owned(), RowRole::Item)
        };
        let expandable = !r.input && (r.separator || r.entry.directory || r.has_pages);
        let disclosure = Disclosure::from_state(expandable, !is_expanded(r));
        let fold_key = expandable.then(|| id.clone());
        HierarchyRow::node(id.clone(), id, r.depth, disclosure, fold_key, role)
    }).collect()
}

fn find_folder_rows_in<'a>(
    children: &'a HashMap<PathBuf, FolderRows>,
    folder: &Path,
) -> Option<&'a FolderRows> {
    if let Some(rows) = children.get(folder) {
        return Some(rows);
    }
    children
        .iter()
        .find(|(p, _)| marklore_core::backlinks::same_path(p, folder))
        .map(|(_, rows)| rows)
}

fn title_in_children<'a>(
    children: &'a HashMap<PathBuf, FolderRows>,
    path: &Path,
) -> Option<&'a str> {
    let rows = find_folder_rows_in(children, path.parent()?)?;
    let entry = rows
        .entries
        .iter()
        .chain(&rows.extra_notes)
        .find(|e| marklore_core::backlinks::same_path(&e.path, path))?;
    (!entry.directory && entry.label != entry.name).then_some(entry.label.as_str())
}

#[cfg_attr(test, derive(Default))]
struct FolderRows {
    entries: Vec<Entry>,
    extra_notes: Vec<Entry>,
    listed: Option<HashSet<String>>,
    index_name: Option<String>,
    index_missing: usize,
    /// The heading of this folder's own index (its display name; top rows).
    heading: Option<String>,
    child_indexes: HashMap<PathBuf, (String, usize)>,
    /// Child folders this folder's index lists: their rows show a page count.
    listed_folders: HashSet<PathBuf>,
    /// What its badges checked (#T335).
    links: FolderLinks,
    unreadable: Vec<library::UnreadableEntry>,
    cache_gen: u64,
}

impl FolderRows {
    fn load(
        root: &Path,
        folder: &Path,
        other_formats: bool,
    ) -> std::io::Result<(Self, treeops::CaseRecoveryReport)> {
        let listing = library::list_with_diffs_and_extras(root, folder, other_formats)?;
        let entries = listing.entries;
        let extra_notes = listing.extra_notes;
        let names: Vec<_> = entries
            .iter()
            .filter(|entry| !entry.directory)
            .map(|entry| entry.name.as_str())
            .collect();
        let index_name = treeops::find_index_name(&names).map(str::to_string);
        let mut own_links = Vec::new();
        let (listed, heading) = match index_name.as_deref() {
            Some(index) => {
                let index_path = folder.join(index);
                match std::fs::read_to_string(&index_path) {
                    Ok(text) => {
                        let heading = treeops::leading_heading(&text).map(|h| h.title);
                        let listed = treeops::parse_index(&text).entries.iter()
                            .filter_map(|entry| treeops::child_name(&entry.href))
                            .map(|name| name.to_lowercase())
                            .collect();
                        own_links = library::index_links(folder, &index_path, &text);
                        (Some(listed), heading)
                    }
                    Err(_) => (Some(HashSet::new()), None),
                }
            }
            None => (None, None),
        };
        let index_missing = own_links.iter().filter(|l| !l.present).count();
        // The listing read each child index once for its row and its badge (#T319).
        let (child_indexes, listed_folders) = (listing.child_indexes, listing.listed_folders);
        let links = FolderLinks {
            own: own_links,
            children: listing.child_index_links,
            via_links: HashSet::new(),
            child_index_dirs: Vec::new(),
        };
        Ok((
            Self { entries, extra_notes, listed, index_name, index_missing, heading, child_indexes, listed_folders, links, unreadable: listing.unreadable, cache_gen: 0 },
            treeops::CaseRecoveryReport::default(),
        ))
    }

    fn child_index(&self, folder: &Path) -> Option<&(String, usize)> {
        self.child_indexes.get(folder).or_else(|| {
            self.child_indexes.iter()
                .find(|(p, _)| marklore_core::backlinks::same_path(p, folder))
                .map(|(_, info)| info)
        })
    }

    fn sortable(&self, entry: &Entry) -> bool {
        !treeops::is_index_name(&entry.name)
            && self.listed.as_ref().is_none_or(|names| names.contains(&entry.name.to_lowercase()))
    }

    fn is_unlisted(&self, entry: &Entry) -> bool {
        self.listed.as_ref().is_some_and(|names| {
            !treeops::is_index_name(&entry.name) && !names.contains(&entry.name.to_lowercase())
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
struct TreeDrop {
    target: PathBuf,
    place: DropPlace,
    directory: bool,
}

struct TreeDrag {
    source: Entry,
    pointer: Point<Pixels>,
    drop: Option<TreeDrop>,
    frame_pending: bool,
}

#[derive(Clone, Copy)]
enum TreeKey {
    Shift { up: bool },
    Indent,
    Outdent,
}

impl TreeKey {
    fn from_keystroke(stroke: &gpui::Keystroke) -> Option<Self> {
        let m = stroke.modifiers;
        if !m.alt || m.control || m.platform { return None; }
        match (m.shift, stroke.key.as_str()) {
            (false, "up") => Some(Self::Shift { up: true }),
            (false, "down") => Some(Self::Shift { up: false }),
            (true, "right") => Some(Self::Indent),
            (true, "left") => Some(Self::Outdent),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavKey {
    Up,
    Down,
    Right,
    Left,
    Enter,
    /// `Ctrl+Enter`: the note in a new tab.
    OpenNewTab,
}

impl NavKey {
    fn from_keystroke(stroke: &Keystroke) -> Option<Self> {
        let m = stroke.modifiers;
        if crate::keys::primary_modifier(&m) && !m.alt && !m.shift && stroke.key == "enter" { return Some(Self::OpenNewTab); }
        if m.control || m.alt || m.shift || m.platform { return None; }
        match stroke.key.as_str() {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "right" => Some(Self::Right),
            "left" => Some(Self::Left),
            "enter" => Some(Self::Enter),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavOutcome {
    MoveTo(usize),
    Expand(usize),
    Collapse(usize),
    Toggle(usize),
    OpenNote(usize),
    None,
}

fn nav_step(list: &HierarchyList, rows: &[Row], cur: Option<usize>, key: NavKey) -> NavOutcome {
    if matches!(key, NavKey::Up | NavKey::Down) {
        return match list.step_vertical_with_prose(cur, if key == NavKey::Up { -1 } else { 1 }, false) {
            VerticalStep::Row(i) => NavOutcome::MoveTo(i),
            _ => NavOutcome::None,
        };
    }
    let Some(ix) = cur else { return NavOutcome::None };
    let row = &rows[ix];
    if matches!(key, NavKey::Enter | NavKey::OpenNewTab) {
        let folds = row.separator || row.entry.directory;
        return if row.input || (folds && key == NavKey::OpenNewTab) { NavOutcome::None }
            else if folds { NavOutcome::Toggle(ix) }
            else { NavOutcome::OpenNote(ix) };
    }
    // Right enters the adjacent row only. Unlisted items align with their
    // separator, so Left from one still returns to the enclosing folder.
    match list.step_horizontal_with(ix, key == NavKey::Right, false, || {
        let next = list.row(ix + 1)?;
        let child = if row.separator { next.role != RowRole::Group && next.depth >= row.depth }
            else { next.parent == Some(ix) };
        (child && next.role.is_navigable()).then_some(ix + 1)
    }) {
        HorizontalStep::Open(i) => NavOutcome::Expand(i),
        HorizontalStep::Close(i) => NavOutcome::Collapse(i),
        HorizontalStep::Focus(i) => NavOutcome::MoveTo(i),
        _ => NavOutcome::None,
    }
}

#[cfg(test)]
fn plan_nav_key(rows: &[Row], cur: Option<usize>, key: NavKey, is_expanded: impl Fn(&Row) -> bool) -> NavOutcome {
    nav_step(&HierarchyList::from_rows(project_rows(rows, is_expanded)), rows, cur, key)
}

fn closed_parent_note_count(folded: bool, entries: &[Entry], ix: usize) -> Option<usize> {
    if !folded {
        return None;
    }
    let base = entries.get(ix)?.depth;
    let n = entries[ix + 1..].iter().take_while(|e| e.depth > base).count();
    (n > 0).then_some(n)
}

/// A name typed in place, as Electron's askName: over the entry renamed, or
/// in a new row at the top of a folder (a child page: after its note).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeEditing {
    Rename(PathBuf),
    New { parent: PathBuf, child: bool },
}

pub(crate) use tree_view::remap_name_prompt;
use tree_view::sync_name_prompt_with_editing;

pub(super) struct Tree {
    pub roots: LibraryRoots,
    pub outside: Option<PathBuf>,
    outside_folded: bool,
    // Relative paths in the original one-folder scripts use the first folder.
    #[cfg(feature = "shot")]
    pub root: PathBuf,
    children: HashMap<PathBuf, FolderRows>,
    folded: FoldedProbes,
    /// The cached badges' entries by path (#T352).
    badges: BadgeDeps,
    expanded: HashSet<PathBuf>,
    folded_pages: HashSet<PathBuf>,
    unlisted_open: HashSet<PathBuf>,
    unlisted_closed: HashSet<PathBuf>,
    loading: HashSet<PathBuf>,
    unread: HashMap<PathBuf, tree_badges::Unread>,
    rows: Vec<Row>,
    hierarchy: HierarchyList,
    scroll: UniformListScrollHandle,
    drag: Option<TreeDrag>,
    rebuild_after_drag: bool,
    listing_epoch: u64,
    cache_gen_seq: u64,
    applied_cache_gen: HashMap<PathBuf, u64>,
    relisting: usize,
    probing: usize,
    relisting_folders: HashMap<PathBuf, usize>,
    focus_after_relist: Option<PathBuf>,
    pub selected_row: Option<PathBuf>,
    selected_place: tree_badges::SelectedPlace,
    selected_unlisted: Option<PathBuf>,
    focus_index_btn: bool,
    pub focus: FocusHandle,
    empty_focuses: [FocusHandle; 2],
    pub row_bounds: Rc<RefCell<HashMap<PathBuf, Bounds<Pixels>>>>,
    #[cfg(feature = "shot")]
    pub index_btn_bounds: Rc<RefCell<HashMap<PathBuf, Bounds<Pixels>>>>,
    /// Rows whose title was cut off when last painted (their tooltip).
    clipped: Rc<RefCell<HashSet<PathBuf>>>,
    title_widths: Rc<RefCell<TitleWidthCache>>,
    kb_tip: bool,
    #[cfg(feature = "shot")]
    pub unlisted_bounds: Rc<RefCell<HashMap<PathBuf, Bounds<Pixels>>>>,
    focused_folder: Option<PathBuf>,
    #[cfg(feature = "shot")]
    pub focus_header_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    pub editing: Option<TreeEditing>,
    /// The dragged dock width (None: the responsive default), the drag on
    /// its edge, the edge's focus and where the dock was laid out.
    width: Option<f32>,
    resize: Option<ResizeDrag>,
    resize_editor: Option<Entity<crate::editor::Editor>>,
    pub resize_focus: FocusHandle,
    dock: DockGeometry,
    /// The wait for the preview of a row, of the tree or of the search results in its place.
    preview: ListPeek,
    rows_rev: u64,
    list_view: Rc<RefCell<Option<gpui::WeakEntity<tree_view::TreeListView>>>>,
    #[cfg(feature = "shot")]
    pub resize_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
}

impl Tree {
    #[cfg(feature = "shot")]
    pub fn idle(&self) -> bool { self.loading.is_empty() && self.relisting == 0 && self.probing == 0 }

    /// A note's title as the tree shows it (its leading heading), once its
    /// folder was listed (library.js `noteTitles`).
    pub fn title_of(&self, path: &Path) -> Option<&str> {
        title_in_children(&self.children, path)
    }

    fn next_cache_gen(&mut self) -> u64 {
        self.cache_gen_seq = self.cache_gen_seq.wrapping_add(1);
        self.cache_gen_seq
    }

    fn find_folder_rows(&self, folder: &Path) -> Option<&FolderRows> {
        find_folder_rows_in(&self.children, folder)
    }

    fn is_folder_refreshing(&self, folder: &Path) -> bool {
        self.loading
            .iter()
            .any(|p| marklore_core::backlinks::same_path(p, folder))
            || self
                .relisting_folders
                .iter()
                .any(|(p, &n)| n > 0 && marklore_core::backlinks::same_path(p, folder))
    }

    pub fn cached_folder_snapshot(&self, folder: &Path) -> Option<(&[Entry], &[Entry], u64, bool)> {
        let rows = self.find_folder_rows(folder)?;
        Some((
            &rows.entries,
            &rows.extra_notes,
            rows.cache_gen,
            self.is_folder_refreshing(folder),
        ))
    }

    pub fn folder_cache_gen(&self, folder: &Path) -> Option<(u64, bool)> {
        let refreshing = self.is_folder_refreshing(folder);
        self.find_folder_rows(folder)
            .map(|r| (r.cache_gen, refreshing))
            .or_else(|| refreshing.then_some((0, true)))
    }

    pub fn cached_folders_under(&self, folder: &Path) -> Vec<PathBuf> {
        self.children
            .keys()
            .filter(|p| tree_badges::is_strict_descendant(folder, p))
            .cloned()
            .collect()
    }

    /// Whether the index of `parent`, as last listed, lists its child folder
    /// `folder` (its row then shows a page count).
    pub(crate) fn folder_listed_in(&self, parent: &Path, folder: &Path) -> bool {
        self.find_folder_rows(parent).is_some_and(|rows| {
            rows.listed_folders.contains(folder)
                || rows.listed_folders.iter().any(|p| marklore_core::backlinks::same_path(p, folder))
        })
    }

    pub(crate) fn folder_index_info(&self, folder: &Path) -> Option<(&str, usize)> {
        if let Some(rows) = self.find_folder_rows(folder) {
            return rows.index_name.as_deref().map(|n| (n, rows.index_missing));
        }
        if let Some(parent) = folder.parent()
            && let Some(rows) = self.find_folder_rows(parent)
            && let Some((name, missing)) = rows.child_index(folder)
        {
            return Some((name.as_str(), *missing));
        }
        self.folded.indexes
            .get(folder)
            .or_else(|| {
                self.folded.indexes
                    .iter()
                    .find(|(p, _)| marklore_core::backlinks::same_path(p, folder))
                    .map(|(_, info)| info)
            })
            .map(|(name, missing)| (name.as_str(), *missing))
    }

    /// A folder's display name as the tree shows it: the heading of its own
    /// index, as last listed or probed (painting reads no files), else its
    /// name on disk.
    pub(crate) fn folder_label(&self, folder: &Path) -> String {
        let same = |p: &Path| marklore_core::backlinks::same_path(p, folder);
        let heading = if let Some(rows) = self.find_folder_rows(folder) {
            rows.heading.clone()
        } else if let Some(rows) = folder.parent().and_then(|p| self.find_folder_rows(p))
            && let Some(entry) = rows.entries.iter().find(|e| e.directory && same(&e.path))
        {
            Some(entry.label.clone())
        } else {
            self.folded.headings.iter().find(|(p, _)| same(p)).map(|(_, h)| h.clone())
        };
        heading
            .filter(|h| !h.trim().is_empty())
            .unwrap_or_else(|| folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned())
    }

    pub fn index_path_for_folder(&self, folder: &Path) -> Option<PathBuf> {
        self.folder_index_info(folder).map(|(name, _)| folder.join(name))
    }

    pub fn missing_count_for_folder(&self, folder: &Path) -> usize {
        self.folder_index_info(folder).map_or(0, |(_, n)| n)
    }

    pub fn missing_count_for(&self, path: &Path) -> usize {
        if path.file_name().and_then(|n| n.to_str()).is_some_and(treeops::is_index_name) {
            path.parent().map_or(0, |p| self.missing_count_for_folder(p))
        } else {
            self.missing_count_for_folder(path)
        }
    }

    pub fn new(roots: LibraryRoots, cx: &mut Context<Shell>) -> Self {
        Self {
            #[cfg(feature = "shot")]
            root: PathBuf::new(),
            roots,
            outside: None,
            outside_folded: false,
            expanded: HashSet::new(),
            folded_pages: HashSet::new(),
            unlisted_open: HashSet::new(),
            unlisted_closed: HashSet::new(),
            children: HashMap::new(),
            folded: FoldedProbes::default(),
            badges: BadgeDeps::default(),
            loading: HashSet::new(),
            unread: HashMap::new(),
            rows: Vec::new(),
            hierarchy: HierarchyList::default(),
            scroll: Default::default(),
            drag: None,
            rebuild_after_drag: false,
            listing_epoch: 0,
            cache_gen_seq: 0,
            applied_cache_gen: HashMap::new(),
            relisting: 0,
            probing: 0,
            relisting_folders: HashMap::new(),
            focus_after_relist: None,
            selected_row: None,
            selected_place: Default::default(),
            selected_unlisted: None,
            focus_index_btn: false,
            focus: cx.focus_handle(),
            empty_focuses: [
                cx.focus_handle().tab_stop(true).tab_index(0),
                cx.focus_handle().tab_stop(true).tab_index(0),
            ],
            row_bounds: Rc::new(RefCell::new(HashMap::new())),
            #[cfg(feature = "shot")]
            index_btn_bounds: Rc::new(RefCell::new(HashMap::new())),
            clipped: Rc::default(),
            title_widths: Rc::default(),
            kb_tip: false,
            #[cfg(feature = "shot")]
            unlisted_bounds: Rc::new(RefCell::new(HashMap::new())),
            focused_folder: None,
            #[cfg(feature = "shot")]
            focus_header_bounds: Rc::new(std::cell::Cell::new(None)),
            editing: None,
            width: crate::settings::current().library_width.map(f32::from),
            resize: None,
            resize_editor: None,
            resize_focus: cx.focus_handle(),
            dock: DockGeometry::default(),
            preview: ListPeek::default(),
            rows_rev: 0,
            list_view: Rc::new(RefCell::new(None)),
            #[cfg(feature = "shot")]
            resize_bounds: Rc::new(std::cell::Cell::new(None)),
        }
    }

    /// The library dock's width this frame, `other_dock` wide on the far
    /// side and the reading column `column` wide with its padding.
    pub fn dock_width(&mut self, viewport: f32, other_dock: f32, column: f32, right_side: bool) -> f32 {
        let max = width_max(viewport, other_dock);
        let shown = self.width.map_or_else(|| css::width(viewport), |w| w.clamp(css::WIDTH_MIN, max));
        self.dock = DockGeometry { shown, max, snap_at: viewport - other_dock - column, right_side };
        shown
    }

    pub(crate) fn pane_bounds(&self, row_bounds: Bounds<Pixels>, viewport_w: f32) -> (Bounds<Pixels>, bool) {
        let width = if viewport_w <= css::OVERLAY_MAX {
            css::width(viewport_w)
        } else {
            self.dock.shown
        };
        let right_side = self.dock.right_side;
        let pane_bounds = if right_side {
            gpui::Bounds::new(
                gpui::point(px(viewport_w - width), row_bounds.origin.y),
                gpui::size(px(width), row_bounds.size.height),
            )
        } else {
            gpui::Bounds::new(
                gpui::point(px(0.0), row_bounds.origin.y),
                gpui::size(px(width), row_bounds.size.height),
            )
        };
        (pane_bounds, !right_side)
    }

    fn note_at(&self, pos: Point<Pixels>) -> Option<PathBuf> {
        let bounds = self.row_bounds.borrow();
        let (path, _) = bounds.iter().find(|(path, b)| {
            b.contains(&pos) && self.rows.iter().any(|r| r.is_note() && r.entry.path == **path)
        })?;
        Some(path.clone())
    }

    pub(crate) fn is_dragging_or_resizing(&self) -> bool {
        self.drag.is_some() || self.resize.is_some()
    }

    /// The width to save in settings (None: the default).
    pub fn width_setting(&self) -> Option<u16> {
        self.width.map(|w| w.round() as u16)
    }

    #[cfg(feature = "shot")]
    pub fn debug_width(&self) -> String {
        let d = self.dock;
        format!("sidebar={:.0} max={:.0} snap={:.0} stored={:?}", d.shown, d.max, d.snap_at, self.width_setting())
    }

    fn top_folders(&self) -> impl Iterator<Item = &Path> {
        self.outside.as_deref().into_iter().chain(self.roots.paths())
    }

    pub fn root_for(&self, path: &Path) -> Option<&Path> {
        self.roots.root_for(path).or_else(|| self.outside.as_deref().filter(|p| path.starts_with(p)))
    }

    fn top_folded(&self, path: &Path) -> bool {
        if self.outside.as_deref() == Some(path) {
            self.outside_folded
        } else {
            self.roots.folded(path)
        }
    }

    pub fn order_changed(&mut self) {
        self.rebuild();
    }

    pub fn follow_outside(&mut self, path: Option<&Path>, cx: &mut Context<Shell>) -> bool {
        let next = path
            .filter(|p| self.roots.root_for(p).is_none())
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty());
        if self.outside.as_deref() == next { return false; }
        self.outside = next.map(Path::to_owned);
        self.outside_folded = false;
        self.refresh_all(&[], cx);
        true
    }

    fn remap_paths(&mut self, moves_str: &[(String, String)]) {
        self.expanded = self
            .expanded
            .iter()
            .map(|p| PathBuf::from(treeops::moved_path_of(&p.to_string_lossy(), moves_str)))
            .collect();
        self.folded_pages = self
            .folded_pages
            .iter()
            .map(|p| PathBuf::from(treeops::moved_path_of(&p.to_string_lossy(), moves_str)))
            .collect();
        self.remap_unlisted(moves_str);
        self.reselect_moved(moves_str);
        if let Some(sel) = self.selected_row.take() {
            self.selected_row = Some(PathBuf::from(treeops::moved_path_of(
                &sel.to_string_lossy(),
                moves_str,
            )));
        }
        if let Some(sel) = self.selected_unlisted.take() {
            self.selected_unlisted = Some(PathBuf::from(treeops::moved_path_of(
                &sel.to_string_lossy(),
                moves_str,
            )));
        }
        if let Some(folder) = self.focused_folder.take() {
            self.focused_folder = Some(PathBuf::from(treeops::moved_path_of(
                &folder.to_string_lossy(),
                moves_str,
            )));
        }
        if let Some(editing) = self.editing.as_mut() {
            editing.remap(moves_str);
        }
        let old_children = std::mem::take(&mut self.children);
        for (dir, mut rows) in old_children {
            let next_dir = PathBuf::from(treeops::moved_path_of(&dir.to_string_lossy(), moves_str));
            for entry in rows.entries.iter_mut().chain(rows.extra_notes.iter_mut()) {
                let next = PathBuf::from(treeops::moved_path_of(&entry.path.to_string_lossy(), moves_str));
                if next != entry.path {
                    if let Some(name) = next.file_name().map(|n| n.to_string_lossy().into_owned()) {
                        if entry.label == entry.name {
                            entry.label = name.clone();
                        }
                        entry.name = name;
                    }
                    entry.path = next;
                }
            }
            rows.child_indexes = rows
                .child_indexes
                .into_iter()
                .map(|(k, v)| (PathBuf::from(treeops::moved_path_of(&k.to_string_lossy(), moves_str)), v))
                .collect();
            rows.listed_folders = rows
                .listed_folders
                .into_iter()
                .map(|k| PathBuf::from(treeops::moved_path_of(&k.to_string_lossy(), moves_str)))
                .collect();
            self.children.insert(next_dir, rows);
        }
    }

    pub(crate) fn follow_moves(&mut self, moves: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
        if moves.is_empty() {
            return Vec::new();
        }
        for (f, t) in moves {
            let step = [(f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned())];
            self.remap_paths(&step);
        }
        self.show_edited_row();
        self.rebuild();
        let mut relist = Vec::new();
        for (from, to) in moves {
            if self.find_folder_rows(to).is_some() {
                relist.push(to.clone());
            }
            for cached in self.children.keys() {
                if tree_badges::is_strict_descendant(to, cached) {
                    relist.push(cached.clone());
                }
            }
            for parent in [from.parent(), to.parent()].into_iter().flatten() {
                if self.find_folder_rows(parent).is_some() {
                    relist.push(parent.to_path_buf());
                }
            }
        }
        relist
    }

    fn editing_target(&self) -> Option<PathBuf> {
        self.editing.as_ref().map(|e| e.target_path().to_path_buf())
    }

    fn editing_target_present(&self) -> bool {
        match &self.editing {
            None => true,
            Some(TreeEditing::Rename(path)) => self.rows.iter().any(|r| {
                !r.separator && !r.input && marklore_core::backlinks::same_path(&r.entry.path, path)
            }),
            Some(TreeEditing::New { parent, child: false }) => {
                if !self.rows.iter().any(|r| r.input) {
                    return false;
                }
                if self
                    .focused_folder
                    .as_deref()
                    .is_some_and(|f| marklore_core::backlinks::same_path(f, parent))
                    || self
                        .top_folders()
                        .any(|f| marklore_core::backlinks::same_path(f, parent))
                {
                    self.find_folder_rows(parent).is_some()
                } else {
                    self.rows.iter().any(|r| {
                        !r.separator
                            && !r.input
                            && r.entry.directory
                            && marklore_core::backlinks::same_path(&r.entry.path, parent)
                    })
                }
            }
            Some(TreeEditing::New { parent, child: true }) => {
                self.rows.iter().any(|r| r.input)
                    && self.rows.iter().any(|r| {
                        !r.separator
                            && !r.input
                            && !r.entry.directory
                            && marklore_core::backlinks::same_path(&r.entry.path, parent)
                    })
            }
        }
    }

    pub fn refresh_all(&mut self, moves: &[(PathBuf, PathBuf)], cx: &mut Context<Shell>) {
        if !moves.is_empty() {
            let moves_str: Vec<(String, String)> = moves
                .iter()
                .map(|(f, t)| (f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned()))
                .collect();
            self.remap_paths(&moves_str);
        }
        self.retain_unlisted();
        let roots = &self.roots;
        let outside = self.outside.as_deref();
        self.expanded.retain(|p| roots.root_for(p).is_some() || outside.is_some_and(|r| p.starts_with(r)));
        if self.selected_unlisted.as_ref().is_some_and(|p| roots.root_for(p).is_none() && !outside.is_some_and(|r| p.starts_with(r))) {
            self.selected_unlisted = None;
        }
        if let Some(f) = &self.focused_folder
            && roots.root_for(f).is_none()
            && !outside.is_some_and(|r| f.starts_with(r))
        {
            self.focused_folder = None;
        }
        self.listing_epoch += 1;
        self.relisting = 0;
        self.probing = 0;
        self.relisting_folders.clear();
        self.applied_cache_gen.clear();
        self.folded = FoldedProbes::default();
        self.badges = BadgeDeps::default();
        self.loading.clear();
        self.unread.clear();
        self.focus_index_btn = false;
        let mut folders: Vec<PathBuf> = Vec::new();
        for p in self
            .expanded
            .iter()
            .map(PathBuf::as_path)
            .chain(self.top_folders().filter(|p| !self.top_folded(p)))
            .chain(self.focused_folder.as_deref())
        {
            if !folders.iter().any(|existing| marklore_core::backlinks::same_path(existing, p)) {
                folders.push(p.to_owned());
            }
        }
        self.children
            .retain(|k, _| folders.iter().any(|f| marklore_core::backlinks::same_path(k, f)));
        // Whether each is still there is found off the UI thread (#T358).
        for folder in folders {
            self.fetch_listing(folder, true, true, cx);
        }
        let folded_tops: Vec<PathBuf> = self.top_folders().filter(|p| self.top_folded(p)).map(Path::to_owned).collect();
        self.probe_folded_roots(folded_tops, cx);
        self.rebuild();
        cx.notify();
    }

    #[cfg(feature = "shot")]
    pub fn debug_rows(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|r| {
                let rel = self.root_for(&r.entry.path)
                    .and_then(|root| r.entry.path.strip_prefix(root).ok())
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|| ".".to_string());
                let rel = if rel.is_empty() { ".".to_string() } else { rel };
                if r.separator {
                    format!(
                        "sep:{rel}:d={}:{}:count={}:{}",
                        r.depth,
                        r.entry.label,
                        r.unlisted_count,
                        if r.unlisted_open { "open" } else { "closed" }
                    )
                } else {
                    let kind = if r.entry.directory { "dir" } else { "file" };
                    format!("{kind}:{rel}:d={}:{}", r.depth, r.entry.label)
                }
            })
            .collect()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn debug_drag(&self) -> String {
        let Some(drag) = &self.drag else { return "idle".into() };
        let Some(drop) = &drag.drop else { return "dragging without target".into() };
        let target = self.root_for(&drop.target)
            .and_then(|root| drop.target.strip_prefix(root).ok()).unwrap_or(&drop.target);
        let target = target.to_string_lossy().replace('\\', "/");
        format!("{:?} {}", drop.place, if target.is_empty() { "." } else { &target })
    }

    fn visit_folder(
        folder: &Path,
        level: usize,
        expanded: &HashSet<PathBuf>,
        folded: &HashSet<PathBuf>,
        unlisted_open: &HashSet<PathBuf>,
        children: &HashMap<PathBuf, FolderRows>,
        rows: &mut Vec<Row>,
    ) {
        let Some(listing) = children.get(folder) else { return };
        let entries = &listing.entries;
        let unlisted_count = entries.iter().filter(|e| listing.is_unlisted(e)).count();
        let show_unlisted = unlisted_open.contains(folder);
        let mut separated = false;
        let visible = HierarchyList::visible_rows(entries, |ix, entry| {
            let closed = !entry.directory && folded.contains(&entry.path)
                && !treeops::is_index_name(&entry.name) && (show_unlisted || !listing.is_unlisted(entry));
            closed_parent_note_count(closed, entries, ix)
        });
        for (ix, entry, hidden) in visible {
            if !entry.directory && treeops::is_index_name(&entry.name) {
                continue;
            }
            let unlisted = listing.is_unlisted(entry);
            if !separated && unlisted {
                separated = true;
                rows.push(Row {
                    separator: true,
                    unlisted_count,
                    unlisted_open: show_unlisted,
                    ..Row::synthetic(folder.to_owned(), String::new(), t("未列入目录").into(), false, level)
                });
            }
            if unlisted && !show_unlisted {
                continue;
            }
            let depth = level + entry.depth;
            let mut row = Row::new(entry.clone(), depth);
            row.sortable = listing.sortable(entry);
            if entry.directory {
                let sub = find_folder_rows_in(children, &entry.path);
                if let Some(sub) = sub {
                    row.index_name = sub.index_name.clone();
                    row.missing_count = sub.index_missing;
                } else if let Some((name, missing)) = listing.child_index(&entry.path) {
                    row.index_name = Some(name.clone());
                    row.missing_count = *missing;
                }
                row.closed_count = closed_folder_count(
                    expanded.contains(&entry.path), sub.map(|f| f.entries.as_slice()), entry.page_count,
                );
            } else {
                row.has_pages = entries.get(ix + 1).is_some_and(|next| next.depth > entry.depth);
                row.closed_count = hidden;
            }
            rows.push(row);
            if entry.directory && expanded.contains(&entry.path) {
                Self::visit_folder(&entry.path, depth + 1, expanded, folded, unlisted_open, children, rows);
            }
        }
    }

    fn rebuild(&mut self) {
        if self.drag.is_some() {
            self.rebuild_after_drag = true;
            return;
        }
        self.rows_rev = self.rows_rev.wrapping_add(1);
        #[cfg(feature = "shot")]
        {
            let first = self.roots.paths().next().or(self.outside.as_deref()).map(Path::to_owned);
            self.root = first.unwrap_or_default();
        }
        let top: Vec<_> = self.top_folders().map(|p| (p.to_owned(), self.top_folded(p))).collect();
        let before = std::mem::take(&mut self.rows);
        if let Some(folder) = self.focused_folder.clone() {
            Self::visit_folder(&folder, 0, &self.expanded, &self.folded_pages, &self.unlisted_open, &self.children, &mut self.rows);
        } else {
            for (path, folded) in top {
                let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
                let label = self.folder_label(&path);
                let cached = self.find_folder_rows(&path).map(|f| f.entries.as_slice());
                let closed_count = closed_folder_count(!folded, cached, None);
                let (index_name, missing_count) = self
                    .folder_index_info(&path)
                    .map_or((None, 0), |(n, m)| (Some(n.to_string()), m));
                self.rows.push(Row {
                    index_name, missing_count, closed_count,
                    ..Row::synthetic(path.clone(), name, label, true, 0)
                });
                if !folded {
                    Self::visit_folder(&path, 1, &self.expanded, &self.folded_pages, &self.unlisted_open, &self.children, &mut self.rows);
                }
            }
        }
        if let Some(TreeEditing::New { parent, child }) = &self.editing {
            let insert_at = if self
                .focused_folder
                .as_deref()
                .is_some_and(|f| marklore_core::backlinks::same_path(f, parent))
                && !*child
            {
                Some((0, 0))
            } else if let Some(ix) = self
                .rows
                .iter()
                .position(|r| !r.separator && marklore_core::backlinks::same_path(&r.entry.path, parent))
            {
                let depth = self.rows[ix].depth + 1;
                // A folder's new entry goes first in it; a child page after its
                // note and the pages already under it.
                let mut at = ix + 1;
                if *child {
                    while at < self.rows.len() && self.rows[at].depth >= depth { at += 1; }
                }
                Some((at, depth))
            } else {
                None
            };
            if let Some((at, depth)) = insert_at {
                self.rows.insert(at, Row {
                    input: true,
                    ..Row::synthetic(PathBuf::new(), String::new(), String::new(), false, depth)
                });
            }
        }
        let rows = project_rows(&self.rows, |r| self.is_row_expanded(r));
        self.hierarchy = HierarchyList::uniform(self.scroll.clone(), rows);
        self.keep_selected_place(before);
    }

    /// Starts or ends a name typed in place; a new entry's folder is opened.
    pub fn set_editing(&mut self, editing: Option<TreeEditing>, cx: &mut Context<Shell>) {
        self.focus_index_btn = false;
        if let Some(TreeEditing::New { parent, child: false }) = &editing {
            if self.focused_folder.as_ref() == Some(parent) {
                self.fetch(parent.clone(), cx);
            } else if self.top_folded(parent) {
                self.toggle_top(parent, cx);
            } else if self.expanded.insert(parent.clone()) {
                self.fetch(parent.clone(), cx);
            }
        }
        if let Some(TreeEditing::New { parent, child: true }) = &editing {
            self.folded_pages.remove(parent);
        }
        let target = editing.as_ref().map(|e| e.target_path().to_owned());
        if let Some(path) = &target && self.active_index(path).is_none() {
            let renaming = matches!(editing, Some(TreeEditing::Rename(_)));
            if self.focused_folder.as_ref().is_some_and(|f| !path.starts_with(f) || (renaming && path == f)) {
                self.set_focused_folder(None, cx);
            }
            if self.focused_folder.is_none() && let Some(root) = self.root_for(path).filter(|p| self.top_folded(p)).map(Path::to_owned) {
                self.toggle_top(&root, cx);
            }
            self.reveal(path, cx);
        }
        self.editing = editing;
        self.rebuild();
        if let Some(p) = target { self.follow(&p); }
        cx.notify();
    }

    pub fn fetch(&mut self, path: PathBuf, cx: &mut Context<Shell>) {
        self.fetch_listing(path, false, false, cx);
    }

    /// `quiet`: a folder no longer there, found off the UI thread, is let go
    /// without a message (and stops being the focused folder).
    fn fetch_listing(&mut self, path: PathBuf, quiet: bool, force: bool, cx: &mut Context<Shell>) {
        let Some(list_root) = self.root_for(&path).map(Path::to_owned) else { return };
        if (!force && self.children.contains_key(&path)) || !self.loading.insert(path.clone()) { return; }
        let epoch = self.listing_epoch;
        let fetch_gen = self.next_cache_gen();
        let folder = path.clone();
        let watch_roots: Vec<PathBuf> = self.roots.paths().map(Path::to_owned).collect();
        let other_formats = crate::settings::current().other_formats;
        let job = cx.background_executor().spawn(async move {
            let start = crate::trace::begin();
            let loaded = tree_badges::load_folder_rows(&list_root, &folder, other_formats, quiet, &watch_roots)?;
            let has_case_temps = treeops::folder_has_case_rename_temps(&folder);
            Some((loaded, has_case_temps, start))
        });
        cx.spawn(async move |shell, cx| {
            let listed = job.await;
            let _ = shell.update(cx, |shell, cx| {
                let selected = shell.active_path().map(Path::to_owned);
                let Some(tree) = shell.tree.as_mut().filter(|t| t.listing_epoch == epoch) else { return };
                if other_formats != crate::settings::current().other_formats { tree.loading.remove(&path); return; }
                tree.loading.remove(&path);
                let Some((result, has_case_temps, start)) = listed else {
                    if tree.asked_again(&path, fetch_gen) { return shell.reconcile_tree_editing(cx); }
                    tree.applied_cache_gen.insert(path.clone(), fetch_gen);
                    tree.children.retain(|k, _| !marklore_core::backlinks::same_path(k, &path));
                    tree.expanded.retain(|k| !marklore_core::backlinks::same_path(k, &path));
                    if tree
                        .focused_folder
                        .as_deref()
                        .is_some_and(|f| marklore_core::backlinks::same_path(f, &path))
                    {
                        tree.focused_folder = None;
                    }
                    tree.rebuild();
                    shell.reconcile_tree_editing(cx);
                    cx.notify();
                    return;
                };
                let mut recover_folder = None;
                let mut cache_updates = Vec::new();
                let mut again = Rechecks::default();
                match result {
                    Ok((entries, recovery)) => {
                        crate::trace::end(start, "library-list", &format!("entries={}", entries.entries.len()));
                        if let Some((folder, gen_opt, _)) = apply_folder_listing(
                            &mut tree.children,
                            &mut tree.applied_cache_gen,
                            &mut tree.focused_folder,
                            path.clone(),
                            fetch_gen,
                            Some(Ok((entries, recovery))),
                        ) {
                            tree.listing_landed(&folder, fetch_gen, &mut again);
                            let reveal = selected.as_deref().filter(|p| p.starts_with(&folder));
                            if let Some(p) = reveal {
                                tree.unfold_page_ancestors(p);
                                tree.reveal_unlisted_on_fetch(&folder, p);
                            }
                            if has_case_temps {
                                recover_folder = Some(folder.clone());
                            }
                            cache_updates.push((folder, gen_opt));
                            tree.show_edited_row();
                            tree.rebuild();
                            if let Some(p) = tree.editing_target().or_else(|| tree.keep_relisted_focus()).or(selected) {
                                tree.follow(&p);
                            }
                        }
                    }
                    Err(e) => {
                        tree.retry_listing(&path, fetch_gen, cx);
                        shell.show_toast(format!("{}: {e}", marklore_core::paths::display_path(&path)), false, cx);
                    }
                }
                if !cache_updates.is_empty() {
                    shell.notify_index_views_tree_cache_updated(&cache_updates, cx);
                }
                if let Some(folder) = recover_folder {
                    crate::treedialogs::TreeOpJob::enqueue_case_temp_recovery(shell, vec![folder], cx);
                }
                shell.reconcile_tree_editing(cx);
                cx.notify();
                shell.recheck_badges(again, cx);
            });
        }).detach();
    }

    fn active_index(&self, path: &Path) -> Option<usize> {
        let path = tree_row_path(path);
        self.rows.iter().position(|r| !r.separator && !r.input && marklore_core::backlinks::same_path(&r.entry.path, path))
    }

    fn follow(&self, path: &Path) {
        // Of a folder given a new entry, the box for its name is shown.
        let naming = matches!(&self.editing, Some(TreeEditing::New { parent, .. }) if parent == path);
        let ix = self.rows.iter().position(|r| naming && r.input).or_else(|| self.active_index(path));
        if self.drag.is_none() && let Some(ix) = ix {
            self.hierarchy.reveal_index(ix);
        }
    }

    #[cfg(feature = "shot")]
    pub fn focus_row(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Shell>) {
        self.selected_row = Some(path.clone());
        self.selected_unlisted = None;
        self.focus_index_btn = false;
        self.kb_tip = true;
        self.follow(&path);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    #[cfg(feature = "shot")]
    pub(crate) fn debug_current_state(&self, active: Option<&Path>) -> String {
        let rel_of = |p: &Path| {
            self.root_for(p)
                .and_then(|root| p.strip_prefix(root).ok())
                .map(|r| {
                    let s = r.to_string_lossy().replace('\\', "/");
                    if s.is_empty() { ".".to_string() } else { s }
                })
                .unwrap_or_else(|| p.to_string_lossy().replace('\\', "/"))
        };
        let current = active
            .map(tree_row_path)
            .filter(|p| {
                self.rows
                    .iter()
                    .any(|r| !r.separator && !r.input && marklore_core::backlinks::same_path(&r.entry.path, p))
                    || self
                        .focused_folder
                        .as_deref()
                        .is_some_and(|f| marklore_core::backlinks::same_path(f, p))
            })
            .map(rel_of)
            .unwrap_or_else(|| "none".into());
        let missing: Vec<String> = self
            .rows
            .iter()
            .filter(|r| !r.separator && !r.input && r.missing_count > 0)
            .map(|r| format!("{}:{}", rel_of(&r.entry.path), r.missing_count))
            .collect();
        format!("current={current} btn_focus={} missing=[{}]", self.focus_index_btn, missing.join(","))
    }

    #[cfg(feature = "shot")]
    pub fn debug_focus(&self) -> String {
        if let Some(p) = &self.selected_row {
            p.strip_prefix(&self.root).unwrap_or(p).to_string_lossy().replace('\\', "/")
        } else if let Some(p) = &self.selected_unlisted {
            let rel = p.strip_prefix(&self.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
            format!("sep:{}", if rel.is_empty() { "." } else { &rel })
        } else {
            String::new()
        }
    }

    pub(super) fn focus_after_index_edit(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Shell>) {
        self.selected_row = Some(path.clone());
        self.selected_unlisted = None;
        self.focus_after_relist = Some(path);
        window.focus(&self.focus, cx);
    }

    fn keep_relisted_focus(&mut self) -> Option<PathBuf> {
        if self.drag.is_some() { return None; }
        let path = self.focus_after_relist.clone()?;
        if let Some(parent) = path.parent() && !self.children.contains_key(parent) { return None; }
        self.focus_after_relist = None;
        if self.selected_row.as_ref() != Some(&path) { return None; }
        if self.unfold_page_ancestors(&path) { self.rebuild(); }
        Some(path)
    }

    fn reveal_unlisted_in_folder(&mut self, folder: &Path, target: &Path) -> bool {
        let row_target = tree_row_path(target);
        let Some(listing) = self.find_folder_rows(folder) else { return false };
        let open = row_target
            .ancestors()
            .take_while(|p| *p != folder && p.starts_with(folder))
            .any(|item| {
                item.parent().is_some_and(|p| marklore_core::backlinks::same_path(p, folder))
                    && listing
                        .entries
                        .iter()
                        .any(|e| marklore_core::backlinks::same_path(&e.path, item) && listing.is_unlisted(e))
            });
        open && self.unlisted_open.insert(folder.to_path_buf())
    }

    pub fn reveal(&mut self, path: &Path, cx: &mut Context<Shell>) {
        let path = tree_row_path(path);
        let mut changed = self.unfold_page_ancestors(path);
        let Some(root) = self.root_for(path).map(Path::to_owned) else { return };
        if let Some(focused) = self.focused_folder.as_deref()
            && !path.starts_with(focused)
        {
            if changed { self.rebuild(); }
            return;
        }
        let stop = self.focused_folder.clone().unwrap_or(root);
        for item in path.ancestors().take_while(|p| *p != stop && p.starts_with(&stop)) {
            if let Some(parent) = item.parent()
                && self.unlisted_revealed(parent, item)
            {
                changed = true;
            }
        }
        for folder in path.ancestors().skip(1).take_while(|p| *p != stop && p.starts_with(&stop)).map(Path::to_owned) {
            changed |= self.expanded.insert(folder.clone());
            self.fetch(folder, cx);
        }
        if changed { self.rebuild(); }
        self.follow(path);
    }

    pub fn focus_folder(&mut self, folder: PathBuf, cx: &mut Context<Shell>) {
        self.focused_folder = Some(folder.clone());
        self.focus_index_btn = false;
        self.kb_tip = false;
        if let Some(sel) = &self.selected_row && !sel.starts_with(&folder) {
            self.selected_row = None;
        }
        if let Some(sel) = &self.selected_unlisted && !sel.starts_with(&folder) {
            self.selected_unlisted = None;
        }
        self.fetch(folder, cx);
        self.rebuild();
        cx.notify();
    }

    pub fn exit_focus_folder(&mut self, cx: &mut Context<Shell>) -> bool {
        let Some(folder) = self.focused_folder.take() else { return false };
        self.focus_index_btn = false;
        self.kb_tip = false;
        self.selected_row = Some(folder.clone());
        self.selected_unlisted = None;
        self.rebuild();
        self.follow(&folder);
        cx.notify();
        true
    }

    fn focused_index(&self, active: Option<&Path>) -> Option<usize> {
        if let Some(p) = &self.selected_row {
            return self.rows.iter().position(|r| !r.separator && !r.input && r.entry.path == *p);
        }
        if let Some(p) = &self.selected_unlisted {
            return self.rows.iter().position(|r| r.separator && r.entry.path == *p);
        }
        active.and_then(|p| self.active_index(p))
    }

    fn selected_index_btn_folder(&self, active: Option<&Path>) -> Option<PathBuf> {
        let ix = self.focused_index(active)?;
        let row = self.rows.get(ix)?;
        let top = self.focused_folder.is_none() && row.entry.directory && row.depth == 0;
        let outside = top && self.outside.as_ref() == Some(&row.entry.path);
        folder_index_button_label(row.index_name.as_deref(), row.entry.directory, top, outside)
            .map(|_| row.entry.path.clone())
    }

    fn set_focus_index(&mut self, ix: usize) {
        self.focus_index_btn = false;
        let Some(r) = self.rows.get(ix) else { return };
        if r.separator {
            self.selected_unlisted = Some(r.entry.path.clone());
            self.selected_row = None;
        } else if !r.input {
            self.selected_row = Some(r.entry.path.clone());
            self.selected_unlisted = None;
        }
    }

    fn is_row_expanded(&self, row: &Row) -> bool {
        if row.separator {
            row.unlisted_open
        } else if self.focused_folder.is_none() && row.entry.directory && row.depth == 0 {
            !self.top_folded(&row.entry.path)
        } else if row.entry.directory {
            self.expanded.contains(&row.entry.path)
        } else {
            row.has_pages && !self.folded_pages.contains(&row.entry.path)
        }
    }

    pub fn focused_folder(&self) -> Option<&Path> {
        self.focused_folder.as_deref()
    }

    pub fn set_focused_folder(&mut self, folder: Option<PathBuf>, cx: &mut Context<Shell>) {
        self.focused_folder = folder.clone();
        if let Some(f) = folder {
            self.fetch(f, cx);
        }
        self.rebuild();
    }

    fn notify_rows(&self, cx: &mut Context<Shell>) {
        if !self.rows.is_empty() && tree_view::notify_list_view(&self.list_view, cx) {
            return;
        }
        cx.notify();
    }

    pub fn toggle_unlisted(&mut self, folder: &Path, cx: &mut Context<Shell>) {
        self.toggle_unlisted_state(folder);
        self.kb_tip = false;
        self.rebuild();
        self.notify_rows(cx);
    }

    pub fn unlisted_open_paths(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.unlisted_open.iter().cloned().collect();
        out.sort();
        out
    }

    pub fn set_unlisted_open_paths(&mut self, paths: Vec<PathBuf>) {
        self.unlisted_open = paths.into_iter().collect();
        self.unlisted_closed.clear();
        self.rebuild();
    }

    // Index parents are sibling files on disk. Reveal them as well as physical folders.
    fn unfold_page_ancestors(&mut self, path: &Path) -> bool {
        let mut changed = false;
        if self.folded_pages.is_empty() { return false; }
        let Some(root) = self.root_for(path).map(Path::to_owned) else { return false };
        for child in path.ancestors().take_while(|p| p.starts_with(&root) && *p != root) {
            let Some(entries) = child.parent().and_then(|p| self.children.get(p)).map(|r| &r.entries) else { continue };
            let Some(ix) = entries.iter().position(|e| e.path == child) else { continue };
            let mut depth = entries[ix].depth;
            for parent in entries[..ix].iter().rev() {
                if depth == 0 { break; }
                if parent.depth < depth {
                    changed |= self.folded_pages.remove(&parent.path);
                    depth = parent.depth;
                }
            }
        }
        changed
    }

    fn toggle_page(&mut self, path: &Path, cx: &mut Context<Shell>) {
        if !self.folded_pages.remove(path) { self.folded_pages.insert(path.to_owned()); }
        self.rebuild();
        self.notify_rows(cx);
    }

    pub fn toggle_top(&mut self, path: &Path, cx: &mut Context<Shell>) {
        if self.outside.as_deref() == Some(path) {
            self.outside_folded = !self.outside_folded;
        } else {
            self.roots.toggle(path);
        }
        if !self.top_folded(path) { self.fetch_opened(path.to_owned(), cx); }
        self.rebuild();
        self.notify_rows(cx);
    }

    fn toggle_child(&mut self, folder: PathBuf, cx: &mut Context<Shell>) {
        if !self.expanded.remove(&folder) {
            self.expanded.insert(folder.clone());
            self.fetch_opened(folder, cx);
        }
        self.rebuild();
        self.notify_rows(cx);
    }

    pub fn refresh_parent(&mut self, file: &Path, cx: &mut Context<Shell>) {
        if let Some(parent) = file.parent() {
            if self.children.remove(parent).is_some() {
                self.listing_dropped(parent);
                self.fetch(parent.to_path_buf(), cx);
            } else if file.file_name().and_then(|n| n.to_str()).is_some_and(treeops::is_index_name) {
                if let Some(grandparent) = parent.parent()
                    && self.children.remove(grandparent).is_some()
                {
                    self.listing_dropped(grandparent);
                    self.fetch(grandparent.to_path_buf(), cx);
                } else {
                    // A folded top folder, under the spelling it is configured with.
                    let (_, tops) = self.relist_targets(Some(vec![parent.to_path_buf()]));
                    if !tops.is_empty() {
                        self.probe_folded_roots(tops, cx);
                    }
                }
            }
        }
    }

    /// What `relist` reads for these folders (`None`: every listed folder):
    /// listings, and folded top folders not listed, which are probed. A
    /// folder gone is found by the listing or probe, off the UI thread.
    fn relist_targets(&self, folders: Option<Vec<PathBuf>>) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let tops: Vec<(PathBuf, bool)> = self.top_folders().map(|t| (t.to_path_buf(), self.top_folded(t))).collect();
        relist_targets_in(&self.children, &self.loading, &tops, folders)
    }

    /// Lists these folders again where they are listed (`None`: every
    /// listed folder), after other programs changed them (`extsync.rs`). The
    /// rows stay as they are until the new listing replaces them, and what
    /// is expanded, folded and selected is kept (Electron's library refresh).
    pub fn relist(&mut self, folders: Option<Vec<PathBuf>>, cx: &mut Context<Shell>) {
        let (listed, folded_tops) = self.relist_targets(folders);
        if !folded_tops.is_empty() {
            self.probe_folded_roots(folded_tops, cx);
        }
        if listed.is_empty() {
            return;
        }
        self.relisting += 1;
        let other_formats = crate::settings::current().other_formats;
        let epoch = self.listing_epoch;
        let relist_gen = self.next_cache_gen();
        let requests: Vec<_> = listed.into_iter().filter_map(|p| {
            let root = self.root_for(&p)?.to_owned();
            Some((root, p))
        }).collect();
        for (_, folder) in &requests {
            *self.relisting_folders.entry(folder.clone()).or_default() += 1;
        }
        let watch_roots: Vec<PathBuf> = self.roots.paths().map(Path::to_owned).collect();
        let job = cx.background_executor().spawn(async move {
            requests.into_iter().map(|(root, folder)| {
                let rows = tree_badges::load_folder_rows(&root, &folder, other_formats, true, &watch_roots);
                let has_case_temps = rows.as_ref().is_some_and(Result::is_ok)
                    && treeops::folder_has_case_rename_temps(&folder);
                (folder, rows, has_case_temps)
            }).collect::<Vec<_>>()
        });
        cx.spawn(async move |shell, cx| {
            let results = job.await;
            let _ = shell.update(cx, |shell, cx| {
                shell.apply_relist_results(epoch, relist_gen, other_formats, results, cx);
            });
        }).detach();
    }

    fn drop_at(&self, position: Point<Pixels>) -> Option<TreeDrop> {
        let drag = self.drag.as_ref()?;
        let scroll = self.scroll.0.borrow();
        let bounds = scroll.base_handle.bounds();
        if !bounds.contains(&position) { return None; }
        // UniformList reports the viewport as `item` and the sum of all
        // row heights as `contents`.
        let height = f32::from(scroll.last_item_size?.contents.height) / self.rows.len() as f32;
        if height <= 0.0 { return None; }
        let row_offset = f32::from(position.y - bounds.top() - scroll.base_handle.offset().y) / height;
        let target = self.rows.get(row_offset.floor() as usize)?;
        if target.separator || target.input || treeops::is_index_name(&target.entry.name)
            || target.depth == 0 && self.outside.as_ref() == Some(&target.entry.path)
        {
            return None;
        }
        let at = row_offset.fract();
        let source = &drag.source;
        let place = if target.entry.directory {
            if target.sortable && at < 0.25 { DropPlace::Before }
            else if target.sortable && at > 0.75 { DropPlace::After }
            else { DropPlace::Into }
        } else if source.directory {
            if at < 0.5 { DropPlace::Before } else { DropPlace::After }
        } else if at < 0.3 {
            DropPlace::Before
        } else if at > 0.7 {
            DropPlace::After
        } else {
            DropPlace::Into
        };

        let path = &target.entry.path;
        let allowed = if target.entry.directory && place == DropPlace::Into {
            source.path.parent() != Some(path.as_path()) && !path.starts_with(&source.path)
        } else {
            target.sortable && source.path.parent() == path.parent() && source.path != *path
        };
        allowed.then(|| TreeDrop { target: path.clone(), place, directory: target.entry.directory })
    }

    fn follow_drag(&mut self, position: Point<Pixels>, window: &Window, cx: &mut Context<Shell>) {
        let drop = self.drop_at(position);
        let Some(drag) = self.drag.as_mut() else { return };
        drag.pointer = position;
        if drag.drop != drop {
            drag.drop = drop;
            cx.notify();
        }
        if drag.frame_pending { return; }
        let scroll = &self.scroll.0.borrow().base_handle;
        let bounds = scroll.bounds();
        if position.x < bounds.left() - px(DRAG_EDGE) || position.x > bounds.right() + px(DRAG_EDGE) {
            return;
        }
        let speed = drag_scroll_speed(f32::from(position.y), f32::from(bounds.top()), f32::from(bounds.bottom()));
        let before = scroll.offset();
        let y = (before.y - px(speed)).clamp(-scroll.max_offset().y, px(0.0));
        if y == before.y { return; }
        scroll.set_offset(Point { x: before.x, y });
        drag.frame_pending = true;
        cx.notify();
        let owner = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = owner.update(cx, |shell, cx| {
                if !cx.has_active_drag() {
                    shell.tree_drag_end(None, window, cx);
                    return;
                }
                let Some(tree) = shell.tree.as_mut() else { return };
                let Some(drag) = tree.drag.as_mut() else { return };
                if !drag.frame_pending { return; }
                drag.frame_pending = false;
                let pointer = drag.pointer;
                tree.follow_drag(pointer, window, cx);
            });
        });
    }

    fn end_drag(&mut self, cx: &mut Context<Shell>) -> Option<TreeDrag> {
        let drag = self.drag.take()?;
        if std::mem::take(&mut self.rebuild_after_drag) { self.rebuild(); }
        if let Some(path) = self.keep_relisted_focus() { self.follow(&path); }
        cx.notify();
        Some(drag)
    }

    fn key_edit(&self, key: TreeKey) -> Result<Option<TreeIndexRequest>, String> {
        let Some(path) = self.selected_row.as_ref() else { return Ok(None) };
        let Some(folder) = path.parent().and_then(|p| self.children.get(p)) else { return Ok(None) };
        let Some(at) = folder.entries.iter().position(|e| e.path == *path) else { return Ok(None) };
        let current = &folder.entries[at];
        if treeops::is_index_name(&current.name) || current.directory && !matches!(key, TreeKey::Shift { .. }) {
            return Ok(None);
        }
        if !folder.sortable(current) {
            return Err(tf!("“{}”未列入目录，请先把它拖进目录", current.name));
        }
        let sibling = |up| {
            let candidate = |entry: &&Entry| entry.depth == current.depth && folder.sortable(entry);
            let same_level = |entry: &&Entry| entry.depth >= current.depth;
            if up {
                folder.entries[..at].iter().rev().take_while(same_level).find(candidate)
            } else {
                folder.entries[at + 1..].iter().take_while(same_level).find(candidate)
            }
        };
        let indexed = folder.listed.is_some();
        let edit = match key {
            TreeKey::Shift { up } => {
                let Some(other) = sibling(up) else { return Ok(None) };
                if indexed {
                    let place = if up { DropPlace::Before } else { DropPlace::After };
                    IndexEdit::Drop { target: other.name.clone(), place }
                } else {
                    IndexEdit::Shift { up }
                }
            }
            TreeKey::Indent => {
                if !indexed && sibling(true).is_none_or(|e| e.directory) {
                    return Err(t("上面没有可作为上级的笔记").into());
                }
                IndexEdit::Indent
            }
            TreeKey::Outdent => {
                if !indexed { return Err(t("已在最上一层").into()); }
                IndexEdit::Outdent
            }
        };
        Ok(Some(TreeIndexRequest { source: path.clone(), edit, keep_focus: true }))
    }

    #[cfg(feature = "shot")]
    pub(crate) fn scroll_offset_y(&self) -> f32 {
        -f32::from(self.scroll.0.borrow().base_handle.offset().y)
    }
}

impl Shell {
    fn apply_relist_results(&mut self, epoch: u64, relist_gen: u64, other_formats: bool, results: Vec<(PathBuf, Option<std::io::Result<(FolderRows, treeops::CaseRecoveryReport)>>, bool)>, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.as_mut().filter(|t| t.listing_epoch == epoch) else { return };
        tree.relisting -= 1;
        for (folder, _, _) in &results {
            if let Some(n) = tree.relisting_folders.get_mut(folder) {
                *n = n.saturating_sub(1);
                if *n == 0 { tree.relisting_folders.remove(folder); }
            }
        }
        if other_formats != crate::settings::current().other_formats { return; }
        let (mut recovery_folders, mut cache_updates, mut again) = (Vec::new(), Vec::with_capacity(results.len()), Rechecks::default());
        for (folder, result, has_case_temps) in results {
            if matches!(result, Some(Err(_))) { tree.retry_listing(&folder, relist_gen, cx); }
            if result.is_none() && tree.asked_again(&folder, relist_gen) { continue; }
            if let Some((folder, gen_opt, _)) = apply_folder_listing(&mut tree.children, &mut tree.applied_cache_gen, &mut tree.focused_folder, folder, relist_gen, result) {
                tree.listing_landed(&folder, relist_gen, &mut again);
                if has_case_temps && gen_opt.is_some() { recovery_folders.push(folder.clone()); }
                cache_updates.push((folder, gen_opt));
            }
        }
        let showing_gone = tree.showing_gone(&cache_updates);
        if !showing_gone.is_empty() { tree.relist(Some(showing_gone), cx); }
        if !cache_updates.is_empty() {
            tree.show_edited_row();
            tree.rebuild();
            if let Some(path) = tree.editing_target().or_else(|| tree.keep_relisted_focus()) { tree.follow(&path); }
            self.notify_index_views_tree_cache_updated(&cache_updates, cx);
            if !recovery_folders.is_empty() { crate::treedialogs::TreeOpJob::enqueue_case_temp_recovery(self, recovery_folders, cx); }
        }
        self.reconcile_tree_editing(cx);
        cx.notify();
        self.recheck_badges(again, cx);
    }

    fn reconcile_tree_editing(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.as_mut() else { return };
        if tree.editing.is_none() || !tree.loading.is_empty() || tree.relisting > 0 {
            return;
        }
        if tree.editing_target_present() {
            if let Some(editing) = tree.editing.clone() {
                sync_name_prompt_with_editing(&mut self.tree_dialog, &editing);
            }
            return;
        }
        tree.editing = None;
        tree.rebuild();
        let cancelled = matches!(
            self.tree_dialog,
            Some(crate::treedialogs::TreeDialog::NamePrompt { .. })
        );
        if cancelled {
            self.tree_dialog = None;
            let shell = cx.entity().downgrade();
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
                    let _ = shell.update(cx, |s, cx| s.restore_focus_origin(window, cx));
                });
            });
        }
        cx.notify();
    }

    fn set_tree_drag_fast(&self, pause: bool, cx: &gpui::App) {
        if let Some(ed) = self.editor() {
            let overdraw = if pause { px(0.0) } else { px(crate::scrollbar::OVERDRAW) };
            let e = ed.read(cx);
            e.list.set_overdraw(overdraw);
            e.list.pause_idle_measure(pause);
        }
    }

    pub(crate) fn refresh_library_tree(&mut self, cx: &mut Context<Self>) {
        self.clear_library_search(cx);
        if let Some(tree) = self.tree.as_mut() {
            tree.refresh_all(&[], cx);
        }
        cx.notify();
    }

    fn tree_drag_start(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.as_mut() else { return };
        window.focus(&tree.focus, cx);
        let pointer = window.mouse_position();
        tree.drag = Some(TreeDrag { source: entry.clone(), pointer, drop: None, frame_pending: false });
        tree.follow_drag(pointer, window, cx);
        self.set_tree_drag_fast(true, cx);
        cx.notify();
    }

    fn tree_drag_end(&mut self, position: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(tree) = self.tree.as_mut() else { return false };
        let drop = position.and_then(|p| tree.drop_at(p));
        let Some(drag) = tree.end_drag(cx) else { return false };
        self.set_tree_drag_fast(false, cx);
        cx.stop_active_drag(window);
        if let Some(drop) = drop {
            let target = drop.target;
            let into_folder = drop.place == DropPlace::Into && drop.directory;
            if into_folder {
                self.confirm_move(&drag.source.path, &target, window, cx);
            } else if let Some(name) = target.file_name() {
                self.start_tree_index(TreeIndexRequest {
                    source: drag.source.path,
                    edit: IndexEdit::Drop { target: name.to_string_lossy().into_owned(), place: drop.place },
                    keep_focus: false,
                }, window, cx);
            }
        }
        true
    }

    fn tree_key(&mut self, key: TreeKey, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(tree) = self.tree.as_ref().filter(|t| t.drag.is_none() && t.editing.is_none()) else { return false };
        match tree.key_edit(key) {
            Ok(Some(request)) => self.start_tree_index(request, window, cx),
            Ok(None) => return false,
            Err(e) => self.show_toast(e, false, cx),
        }
        true
    }

    fn tree_nav_key(&mut self, key: NavKey, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let active = self.active_path().map(Path::to_owned);
        let Some(tree) = self.tree.as_mut().filter(|t| t.drag.is_none() && t.editing.is_none()) else { return false };
        let cur = tree.focused_index(active.as_deref());
        match nav_step(&tree.hierarchy, &tree.rows, cur, key) {
            NavOutcome::None => {
                if tree.focus_index_btn {
                    tree.focus_index_btn = false;
                    cx.notify();
                }
            }
            NavOutcome::MoveTo(ix) => {
                tree.set_focus_index(ix);
                tree.kb_tip = true;
                tree.hierarchy.reveal_index(ix);
                let note_path = (!tree.rows[ix].separator && !tree.rows[ix].input && !tree.rows[ix].entry.directory)
                    .then(|| tree.rows[ix].entry.path.clone());
                cx.notify();
                if let Some(path) = note_path {
                    self.retarget_tree_peek(&path, f32::from(window.viewport_size().width), cx);
                }
            }
            NavOutcome::Expand(ix) | NavOutcome::Collapse(ix) | NavOutcome::Toggle(ix) => {
                tree.focus_index_btn = false;
                tree.kb_tip = false;
                let row = &tree.rows[ix];
                let path = row.entry.path.clone();
                let is_sep = row.separator;
                let is_dir = row.entry.directory;
                let is_top = tree.focused_folder.is_none() && is_dir && row.depth == 0;
                if is_sep {
                    tree.toggle_unlisted(&path, cx);
                } else if is_top {
                    self.toggle_tree_folder(&path, cx);
                } else if is_dir {
                    tree.toggle_child(path, cx);
                } else {
                    tree.toggle_page(&path, cx);
                }
            }
            NavOutcome::OpenNote(ix) => {
                tree.focus_index_btn = false;
                tree.kb_tip = false;
                let path = tree.rows[ix].entry.path.clone();
                let disposition = if key == NavKey::OpenNewTab { OpenDisposition::NewTab } else { OpenDisposition::Default };
                self.open(&path, disposition, window, cx);
            }
        }
        true
    }

    fn start_library_resize(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let active_ed = self.editor().cloned();
        let prev_ed = {
            let Some(tree) = self.tree.as_mut() else { return };
            window.focus(&tree.resize_focus, cx);
            if ev.click_count >= 2 {
                tree.resize = None;
                let prev = tree.resize_editor.take();
                if let Some(ed) = prev {
                    crate::editsplit::set_split_drag_lists_fast(&ed, false, cx);
                }
                self.set_library_width(None, cx);
                return;
            }
            let start_w = tree.width.unwrap_or(tree.dock.shown);
            tree.resize = Some(ResizeDrag { start_x: f32::from(ev.position.x), start_w, before: tree.width });
            tree.resize_editor.take()
        };
        if let Some(ed) = prev_ed {
            crate::editsplit::set_split_drag_lists_fast(&ed, false, cx);
        }
        if let Some(ed) = active_ed {
            crate::editsplit::set_split_drag_lists_fast(&ed, true, cx);
            if let Some(tree) = self.tree.as_mut() {
                tree.resize_editor = Some(ed);
            }
        }
        cx.notify();
    }

    /// Whether the library dock's inner edge is currently being dragged.
    pub(crate) fn is_library_resizing(&self) -> bool {
        self.tree.as_ref().is_some_and(|t| t.resize.is_some())
    }

    /// The pointer moved while the library dock's edge is held (`Shell`'s
    /// mouse-move listener, as the split divider's drag).
    pub(crate) fn update_library_resize(&mut self, x: Pixels, pressed: bool, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.as_mut() else { return };
        let Some(drag) = tree.resize else { return };
        if !pressed {
            self.finish_library_resize(cx);
            return;
        }
        let dx = f32::from(x) - drag.start_x;
        let raw = drag.start_w + if tree.dock.right_side { -dx } else { dx };
        let w = settle_width(raw, tree.dock.snap_at, false, tree.dock.max);
        if tree.width != Some(w) {
            tree.width = Some(w);
            cx.notify();
        }
    }

    pub(crate) fn finish_library_resize(&mut self, cx: &mut Context<Self>) {
        let (drag_ed, unchanged) = {
            let Some(tree) = self.tree.as_mut() else { return };
            let Some(drag) = tree.resize.take() else { return };
            (tree.resize_editor.take(), tree.width == drag.before)
        };
        if let Some(ed) = drag_ed {
            crate::editsplit::set_split_drag_lists_fast(&ed, false, cx);
        }
        if unchanged {
            cx.notify();
            return;
        }
        let w = self.tree.as_ref().and_then(|t| t.width.map(|w| settle_width(w, t.dock.snap_at, true, t.dock.max)));
        self.set_library_width(w, cx);
    }

    fn set_library_width(&mut self, width: Option<f32>, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.as_mut() else { return };
        tree.width = width;
        self.save_library_roots(cx);
        cx.notify();
    }

    pub(crate) fn exit_tree_focus_folder(&mut self, cx: &mut Context<Self>) -> bool {
        self.tree.as_mut().is_some_and(|t| t.exit_focus_folder(cx))
    }

    /// `←`/`→` move the focused edge 16 px (`Shift`: 48), `Home` resets it.
    fn library_resize_key(&mut self, stroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(tree) = self.tree.as_ref() else { return false };
        let m = stroke.modifiers;
        if m.control || m.alt || m.platform { return false; }
        let step = if m.shift { css::WIDTH_KEY_STEP_BIG } else { css::WIDTH_KEY_STEP };
        let next = match stroke.key.as_str() {
            "home" => None,
            key @ ("left" | "right") => {
                let wider = (key == "right") != tree.dock.right_side;
                let w = tree.width.unwrap_or(tree.dock.shown) + if wider { step } else { -step };
                Some(w.clamp(css::WIDTH_MIN, tree.dock.max))
            }
            _ => return false,
        };
        self.set_library_width(next, cx);
        true
    }

    /// Ends the wait for a row's preview and closes the card of a tree or
    /// search row, unless it is pinned; whether there was one of them.
    pub(crate) fn dismiss_list_peek(&mut self, cx: &mut Context<Self>) -> bool {
        let waited = self.stop_sidebar_wait();
        let pk = self.note_peek().clone();
        waited | pk.update(cx, |p, cx| p.is_sidebar_active() && p.dismiss(false, None, cx))
    }

    /// The search results go or change: nothing opens for their rows any more.
    pub(crate) fn dismiss_search_peek(&mut self, cx: &mut Context<Self>) {
        self.stop_sidebar_wait();
        let pk = self.note_peek().clone();
        pk.update(cx, |p, cx| p.is_search_active() && p.dismiss(false, None, cx));
    }

    pub(crate) fn stop_sidebar_wait(&mut self) -> bool {
        self.tree.as_mut().is_some_and(|tree| tree.preview.stop_waiting())
    }

    fn build_tree_peek_request(
        &self,
        path: PathBuf,
        viewport_w: f32,
        trigger: PeekTrigger,
        cx: &gpui::App,
    ) -> Option<PeekRequest> {
        let tree = self.tree.as_ref()?;
        let row_bounds = tree
            .row_bounds
            .borrow()
            .get(&path)
            .copied()
            .unwrap_or_else(|| tree.scroll.0.borrow().base_handle.bounds());
        let (pane_bounds, prefer_right) = tree.pane_bounds(row_bounds, viewport_w);
        let live_doc = self.open_tab_live_doc(&path, false, cx);
        Some(PeekRequest {
            library_root: tree.root_for(&path).map(Path::to_owned),
            location: PeekLocation::Top,
            placement: PeekPlacement::BesidePane { row_bounds, pane_bounds, prefer_right },
            trigger,
            source: PeekSourceKind::TreeRow { path: path.clone() },
            path,
            return_focus: (trigger == PeekTrigger::Explicit).then(|| tree.focus.clone()),
            step: None,
            on_open: None,
            above_modal: false,
            live_doc: Some(live_doc),
        })
    }

    fn toggle_tree_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let active = self.active_path().map(Path::to_owned);
        let Some(tree) = self.tree.as_ref().filter(|t| t.drag.is_none() && t.editing.is_none()) else { return false };
        let Some(ix) = tree.focused_index(active.as_deref()) else { return false };
        let Some(path) = tree.rows.get(ix).filter(|r| r.is_note()).map(|r| r.entry.path.clone()) else {
            return false;
        };
        let vp_w = f32::from(window.viewport_size().width);
        let Some(req) = self.build_tree_peek_request(path, vp_w, PeekTrigger::Explicit, cx) else {
            return false;
        };
        let pk = self.note_peek().clone();
        pk.update(cx, |p, cx| p.toggle(req, window, cx));
        true
    }

    fn retarget_tree_peek(&mut self, path: &Path, viewport_w: f32, cx: &mut Context<Self>) {
        let pk = self.note_peek().clone();
        if !pk.read(cx).is_tree_active() {
            return;
        }
        if let Some(req) = self.build_tree_peek_request(path.to_path_buf(), viewport_w, PeekTrigger::Explicit, cx) {
            pk.update(cx, |p, cx| p.retarget_if_open(req, crate::shell_style::motion::PEEK_RETARGET_KEY, cx));
        }
    }

    /// Where the list the sidebar shows was drawn: the search results or the tree.
    fn sidebar_list_bounds(&self) -> Option<Bounds<Pixels>> {
        if self.is_search_results_shown() {
            return self.search.as_ref()?.list_bounds.get();
        }
        Some(self.tree.as_ref()?.scroll.0.borrow().base_handle.bounds())
    }

    pub(crate) fn is_over_sidebar_list(&self, pos: Point<Pixels>) -> bool {
        self.sidebar_visible && self.sidebar_list_bounds().is_some_and(|b| b.contains(&pos))
    }

    /// Menus and dialogs block hover previews throughout the window.
    pub(crate) fn is_peek_blocked(&self, cx: &gpui::App) -> bool {
        self.has_l3_modal(cx) || self.tree_menu.is_some() || self.tab_ext.menu.is_some()
            || self.ai_marks.has_popup(cx)
            || self.editor().is_some_and(|ed| ed.read(cx).blocks_hover_peek())
    }

    /// Whether a contents row belonging to `surface` may open a preview at `pos`.
    /// Rows of the active dialog/popup/menu are allowed through while everything behind stays blocked.
    pub(crate) fn allows_contents_peek(
        &self,
        surface: crate::linkpreview::ContentsSurface,
        pos: Point<Pixels>,
        cx: &gpui::App,
    ) -> bool {
        use crate::linkpreview::ContentsSurface;
        if surface != ContentsSurface::AiMarks && self.ai_marks.has_popup(cx) {
            return false;
        }
        match surface {
            ContentsSurface::Page => self.allows_page_peek(pos, cx),
            ContentsSurface::AiMarks => {
                !self.has_l3_modal(cx)
                    && self.tree_menu.is_none()
                    && self.tab_ext.menu.is_none()
                    && !self.editor().is_some_and(|ed| {
                        let e = ed.read(cx);
                        e.dragging || e.ctx_menu.is_some()
                    })
            }
            ContentsSurface::LinkPicker => {
                !self.has_shell_modal(cx)
                    && self.tree_menu.is_none()
                    && self.tab_ext.menu.is_none()
                    && self.editor().is_some_and(|ed| {
                        let e = ed.read(cx);
                        e.link_picker.open
                            && !e.dragging
                            && !e.shell_modal_open
                            && e.modal_dialog.is_none()
                            && e.backlinks.repair_dialog.is_none()
                            && e.ctx_menu.is_none()
                            && !e.breadcrumb.has_open_menu()
                            && (e.toolbar.is_link_form() || (e.link_box.is_some() && e.toolbar.form.is_none()))
                    })
            }
            ContentsSurface::RepairDialog => {
                !self.has_shell_modal(cx)
                    && self.tree_menu.is_none()
                    && self.tab_ext.menu.is_none()
                    && self.editor().is_some_and(|ed| {
                        let e = ed.read(cx);
                        e.backlinks.repair_dialog.is_some()
                            && !e.dragging
                            && !e.shell_modal_open
                            && e.modal_dialog.is_none()
                            && e.toolbar.form.is_none()
                            && e.ctx_menu.is_none()
                    })
            }
            ContentsSurface::BreadcrumbMenu => {
                !self.has_l3_modal(cx)
                    && self.tree_menu.is_none()
                    && self.tab_ext.menu.is_none()
                    && self.editor().is_some_and(|ed| {
                        let e = ed.read(cx);
                        e.breadcrumb.has_open_menu()
                            && !e.dragging
                            && !e.has_l3_modal()
                            && e.ctx_menu.is_none()
                            && e.link_box.is_none()
                    })
            }
        }
    }

    /// The row at `pos` that can show its note in a card.
    fn sidebar_note_at(&self, pos: Point<Pixels>) -> Option<PeekSourceKind> {
        if self.is_search_results_shown() {
            let row = self.search.as_ref()?.note_row_at(pos)?;
            return Some(PeekSourceKind::SearchResult { row });
        }
        let path = self.tree.as_ref()?.note_at(pos)?;
        Some(PeekSourceKind::TreeRow { path })
    }

    pub(crate) fn sidebar_waiting(&self) -> bool {
        self.tree.as_ref().is_some_and(|tree| tree.preview.is_waiting())
    }

    /// Whether a move, or a change of Ctrl, at `pos` can matter to the
    /// previews of the sidebar's rows.
    fn list_peek_wants(&self, pos: Point<Pixels>, ctrl: bool, cx: &gpui::App) -> bool {
        let pk = self.note_peek().read(cx);
        self.sidebar_waiting()
            || pk.is_sidebar_active()
            || (ctrl && self.is_over_sidebar_list(pos))
            || (pk.has_leave_timer() && pk.card_bounds().is_some_and(|b| b.contains(&pos)))
    }

    /// Follows the pointer over the tree or the search results: with Ctrl
    /// held, the note of the row it rests on opens in a card, which closes
    /// again soon after the pointer has left both.
    fn hover_list_peek(&mut self, pos: Point<Pixels>, ctrl: bool, pressed: bool, window: &Window, cx: &mut Context<Self>) {
        let pk = self.note_peek().clone();
        if pk.read(cx).holds_grant_dialog() {
            self.stop_sidebar_wait();
            pk.update(cx, |p, _| p.cancel_leave());
            return;
        }
        let (over_card, card_open, is_explicit) = {
            let p = pk.read(cx);
            let open = p.is_sidebar_active();
            (p.card_bounds().is_some_and(|b| b.contains(&pos)), open, open && p.is_explicit())
        };
        let mode_off = crate::settings::current().link_preview == crate::settings::LinkPreviewMode::Off;
        let modal_or_menu = self.is_peek_blocked(cx);
        let dragging_pane = self.tree.as_ref().is_some_and(Tree::is_dragging_or_resizing);
        if list_peek_hover_blocked(is_explicit, mode_off, modal_or_menu, dragging_pane, pressed, over_card) {
            self.dismiss_list_peek(cx);
            return;
        }
        let over_list = !over_card && self.is_over_sidebar_list(pos);
        if over_card || (card_open && over_list) {
            pk.update(cx, |p, _| p.cancel_leave());
        } else if card_open {
            pk.update(cx, |p, cx| p.schedule_leave(cx));
        }
        let row = (over_list && !pressed).then(|| self.sidebar_note_at(pos)).flatten();
        let open = pk.read(cx).source().cloned();
        let Some(row) = self.tree.as_mut().and_then(|tree| tree.preview.hover(row, ctrl, open.as_ref())) else {
            return;
        };
        let rested = row.clone();
        let viewport_w = f32::from(window.viewport_size().width);
        let task = wait_to_peek(&pk, &row, window, cx, move |shell: &mut Self, pointer, cx| {
            let tree = shell.tree.as_mut()?;
            if !tree.preview.finish_wait(&rested) || tree.is_dragging_or_resizing() {
                return None;
            }
            let pos = pointer?;
            // The rows may have changed under the pointer meanwhile.
            if shell.is_peek_blocked(cx)
                || shell.note_peek().read(cx).contains_pointer(pos)
                || !shell.is_over_sidebar_list(pos)
                || shell.sidebar_note_at(pos).as_ref() != Some(&rested)
            {
                return None;
            }
            match rested {
                PeekSourceKind::TreeRow { path } => {
                    shell.build_tree_peek_request(path, viewport_w, PeekTrigger::ListCtrlHover, cx)
                }
                PeekSourceKind::SearchResult { row } => {
                    shell.build_search_peek_request(row, PeekTrigger::ListCtrlHover, None, viewport_w, cx)
                }
                _ => None,
            }
        });
        if let Some(tree) = self.tree.as_mut() {
            tree.preview.wait(row, task);
        }
    }

    /// Ctrl, or another modifier, went down or up with the pointer resting at
    /// `pointer` (`None`: outside the window): the previews that wait for it
    /// start or stop, as they do when the pointer moves.
    pub(crate) fn on_peek_modifiers(
        &mut self,
        ev: &gpui::ModifiersChangedEvent,
        pointer: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ctrl = crate::keys::primary_or_ctrl(&ev.modifiers);
        let pos = pointer.unwrap_or_else(|| window.mouse_position());
        if self.sidebar_visible && (pointer.is_some() || !ctrl) && self.list_peek_wants(pos, ctrl, cx) {
            self.hover_list_peek(pos, ctrl, false, window, cx);
        }
        // What lies above the page keeps Ctrl from it; a hovered popup/dialog row checks its own surface.
        let surface = self.note_peek().read(cx).hovered_contents_surface();
        let ctrl_for_contents = ctrl && pointer.is_some_and(|pos| self.allows_contents_peek(surface, pos, cx));
        self.note_peek().clone().update(cx, |p, cx| p.follow_contents(ctrl_for_contents, pos, window, cx));
        let pointer = pointer.filter(|&pos| !ctrl || self.allows_page_peek(pos, cx));
        if let Some(ed) = self.editor().cloned() {
            ed.update(cx, |ed, cx| ed.on_link_modifiers_changed(ctrl, pointer, window, cx));
        }
    }

    /// A shortcut with Ctrl was pressed: Ctrl was not held to see a preview.
    pub(crate) fn stop_peek_waits(&mut self, cx: &mut Context<Self>) {
        self.stop_sidebar_wait();
        self.note_peek().clone().update(cx, |p, _| p.stop_contents_wait());
        if let Some(ed) = self.editor().cloned() {
            ed.update(cx, |ed, cx| ed.stop_peek_waits(cx));
        }
    }
}

/// The 8 px strip on the library dock's inner edge, `edge` from the window
/// side, that drags its width (T46): the dock's own 1 px line at rest, a
/// 2 px accent line on hover, while dragged and when focused.
pub(super) fn resize_handle(tree: &Tree, edge: f32, window: &Window, cx: &Context<Shell>) -> AnyElement {
    let p = crate::theme::palette();
    let right_side = tree.dock.right_side;
    let active = tree.resize.is_some() || tree.resize_focus.is_focused(window);
    let at = px(edge - css::HANDLE_HIT / 2.0);
    let handle = div().id("library-resize").group("library-resize")
        .absolute().top_0().bottom_0().w(px(css::HANDLE_HIT))
        .when(!right_side, |d| d.left(at))
        .when(right_side, |d| d.right(at))
        .flex().justify_center()
        .cursor(CursorStyle::ResizeColumn)
        .focusable().tab_stop(true).track_focus(&tree.resize_focus)
        .on_mouse_down(MouseButton::Left, cx.listener(|s, ev: &MouseDownEvent, w, cx| {
            cx.stop_propagation();
            s.start_library_resize(ev, w, cx);
        }))
        .on_key_down(cx.listener(|s, ev: &gpui::KeyDownEvent, w, cx| {
            let m = ev.keystroke.modifiers;
            if !m.control && !m.alt && !m.platform {
                match ev.keystroke.key.as_str() {
                    "tab" => {
                        if m.shift { w.focus_prev(cx); } else { w.focus_next(cx); }
                        w.refresh();
                        return cx.stop_propagation();
                    }
                    "escape" => {
                        s.restore_focus_origin(w, cx);
                        return cx.stop_propagation();
                    }
                    _ => {}
                }
            }
            if s.library_resize_key(&ev.keystroke, cx) { cx.stop_propagation(); }
        }))
        .child(div().h_full().w(px(css::HANDLE_LINE))
            .when(active, |d| d.bg(p.accent))
            .group_hover("library-resize", move |s| s.bg(p.accent)));
    #[cfg(feature = "shot")]
    let handle = {
        let cell = tree.resize_bounds.clone();
        handle.child(canvas(move |b, _, _| cell.set(Some(b)), |_, _, _, _| ()).absolute().inset_0())
    };
    handle.into_any_element()
}

fn render_tree_row(
    shell: &Entity<Shell>,
    state: &Shell,
    tree: &Tree,
    ix: usize,
    ctx: &tree_view::TreeRowRenderCtx,
) -> AnyElement {
    let Some(row) = tree.rows.get(ix) else { return Empty.into_any_element(); };
    let Some(node) = tree.hierarchy.row(ix) else { return Empty.into_any_element(); };
    let expanded = node.disclosure == Disclosure::Open;
    let p = ctx.palette;
    let frame = div().w_full().h(px(crate::shell_style::ui_scale().row_h)).flex().overflow_hidden()
        .children((0..node.depth).map(|_| div().flex_none().ml(px(css::STEP)).w(px(css::GUIDE)).h_full().bg(p.line)));
    let row_hovered = ctx.hovered_ix == Some(ix) || ctx.preview_row.as_ref() == Some(&row.entry.path);
    if row.separator {
        let xs = crate::shell_style::ui_scale().xs;
        let folder = &row.entry.path;
        let selected = tree.selected_unlisted.as_ref() == Some(folder);
        let focused = selected && ctx.tree_focused;
        let (edge, ring) = tree_view::row_focus_look(selected, false, focused, ctx.keyboard);
        let chevron_color = if row_hovered { p.ink } else { p.muted };
        let btn = div()
            .relative().flex_1().min_w_0().h_full().flex().items_center()
            .rounded(px(css::RADIUS)).cursor_pointer().border_1()
            .border_color(if edge { p.accent } else { p.ink.opacity(0.) })
            .pl(px(css::ROW_LEFT)).pr(px(css::NOTE_RIGHT)).gap(px(css::ARROW_GAP))
            .when(row_hovered, |d| d.bg(p.hover))
            .when(ring, |d| d.child(focus::ring(css::RADIUS, focus::Kind::Row)))
            .child(div().flex_none().w(px(css::ARROW_COL)).h(px(css::ARROW_HEIGHT)).flex().items_center().justify_center()
                .child(crate::motion::disclosure(
                    (gpui::ElementId::from("unlisted-chevron"), folder.to_string_lossy().into_owned()),
                    expanded,
                    move |turn| icons::icon(Icon::ChevronRight, css::ARROW_SIZE, chevron_color)
                        .relative().top(px(-turn * css::ARROW_SIZE / 24.0)),
                )))
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap()
                .text_size(px(xs.size)).line_height(px(xs.line_height)).font_weight(xs.weight)
                .text_color(p.muted).child(t("未列入目录")))
            .child(div().flex_none().ml(px(space::S1))
                .text_size(px(xs.size)).line_height(px(xs.line_height)).font_weight(xs.weight)
                .font_features(tabular_nums()).text_color(p.muted).child(row.unlisted_count.to_string()));
        return frame.items_center().child(btn).into_any_element();
    }
    let entry = &row.entry;
    let renaming = matches!(&tree.editing, Some(TreeEditing::Rename(p)) if marklore_core::backlinks::same_path(p, &entry.path));
    if row.input || renaming {
        return name_box_row(frame, state, row, renaming);
    }
    let current = ctx.active_row_path.as_deref().is_some_and(|p| {
        marklore_core::backlinks::same_path(p, &entry.path)
    });
    let selected = tree.selected_row.as_ref() == Some(&entry.path);
    let focused = selected && ctx.tree_focused;
    let path = entry.path.clone();
    let directory = entry.directory;
    let has_pages = row.has_pages;
    let top = tree.focused_folder.is_none() && directory && row.depth == 0;
    let outside = top && tree.outside.as_ref() == Some(&path);
    let idx_btn_label = folder_index_button_label(row.index_name.as_deref(), directory, top, outside);
    let has_idx_btn = idx_btn_label.is_some();
    let excluded = !ctx.search_exclude.is_empty() && marklore_core::excluded::is_excluded_path(&ctx.search_exclude, &path);
    let btn_focused = focused && has_idx_btn && tree.focus_index_btn;
    let row_focused = focused && !btn_focused;
    let (row_edge, row_ring) = tree_view::row_focus_look(selected, current, row_focused, ctx.keyboard);
    let has_status = outside || (directory && excluded);
    let show_closed = row.closed_count.filter(|_| !has_status);
    let hover_pad = icons::COMPACT_BOX + space::S1;
    let folder_right_pad = if has_idx_btn && (focused || show_closed.is_some()) {
        hover_pad
    } else {
        css::FOLDER_RIGHT
    };
    let hover_expands_pad = has_idx_btn && !focused && show_closed.is_none();
    let drop = tree.drag.as_ref().and_then(|drag| drag.drop.as_ref())
        .filter(|drop| drop.target == entry.path).map(|drop| drop.place);
    let drop_into = drop == Some(DropPlace::Into);

    let needs_group = has_idx_btn;
    let group = needs_group.then(|| format!("library-row-{ix}"));
    let page_group = has_pages.then(|| format!("page-twisty-{ix}"));
    let needs_arrow = node.disclosure != Disclosure::None;
    let chevron_color = if row_hovered { p.ink } else { p.muted };
    let page_group_glyph = page_group.clone();
    let arrow = needs_arrow.then(|| {
        div().flex_none().w(px(css::ARROW_COL)).h(px(css::ARROW_HEIGHT))
            .flex().items_center().justify_center()
            .child(crate::motion::disclosure(
                (gpui::ElementId::from("library-chevron"), path.to_string_lossy().into_owned()),
                expanded,
                move |turn| {
                    let ic = icons::icon(Icon::ChevronRight, css::ARROW_SIZE, chevron_color)
                        .relative().top(px(-turn * css::ARROW_SIZE / 24.0));
                    if let Some(pg) = page_group_glyph.clone() {
                        ic.group_hover(pg, |s| s.text_color(p.ink))
                    } else {
                        ic
                    }
                },
            ))
    });
    let leading: Option<AnyElement> = if let Some(arrow_group) = page_group {
        let owner = shell.clone();
        let page = path.clone();
        let page_press = page.clone();
        Some(tree_view::on_left_press(
            div().group(arrow_group).h_full().flex().items_center()
                .pl(px(css::ROW_LEFT)).pr(px(css::ARROW_GAP)).children(arrow),
            ctx.press_target.clone(),
            tree_view::TreePressTarget::Page(page_press),
            true,
            move |_, cx| {
                owner.update(cx, |s, cx| if let Some(t) = s.tree.as_mut().filter(|t| t.root_for(&page).is_some()) { t.toggle_page(&page, cx); });
            },
        ).into_any_element())
    } else {
        arrow.map(IntoElement::into_any_element)
    };
    let no_twisty_pl = if needs_arrow { css::ROW_LEFT } else { css::ROW_LEFT + css::ARROW_COL + css::ARROW_GAP };
    let button = div().when_some(group.clone(), |d, g| d.group(g)).relative().flex_1().min_w_0().h_full()
        .flex().items_center().rounded(px(css::RADIUS)).cursor_pointer()
        .border_1().border_color(if drop_into || row_edge { p.accent } else { p.ink.opacity(0.) })
        .when(row_ring, |d| d.child(focus::ring(css::RADIUS, focus::Kind::Row)))
        .when(!has_pages, |d| d.pl(px(no_twisty_pl)).gap(px(css::ARROW_GAP)))
        .py(px(css::ROW_Y))
        .text_size(px(ctx.nav_size))
        .font_weight(css::ROW_WEIGHT)
        .text_color(if current { p.accent } else if excluded { p.muted } else { p.ink })
        .when(directory, |d| d.pr(px(folder_right_pad)).line_height(px(crate::shell_style::ui_scale().md.line_height)))
        .when(!directory, |d| d.pr(px(css::NOTE_RIGHT)).line_height(px(crate::shell_style::ui_scale().md.line_height)))
        .when(current || drop_into || row_hovered, |d| d.bg(p.hover))
        .when(hover_expands_pad && row_hovered, |d| d.pr(px(hover_pad)))
        .when_some(leading, |d, el| d.child(el))
        .child(title_cell(tree, row, ix, row_focused && tree.kb_tip, has_status, ctx))
        .when(outside, |d| d.child(div().flex_none().ml(px(space::S1))
            .text_size(px(crate::shell_style::ui_scale().xs.size)).text_color(p.muted).child(t("不在笔记库中"))))
        .when(row.missing_count > 0, |d| {
            d.child(render_missing_pill(("missing-pill", ix), row.missing_count, true))
        })
        .when_some(show_closed.filter(|_| !has_idx_btn), |d, count| {
            let xs = crate::shell_style::ui_scale().xs;
            d.child(
                div()
                    .flex_none()
                    .ml(px(space::S1))
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .font_weight(xs.weight)
                    .font_features(tabular_nums())
                    .text_color(p.muted)
                    .child(count.to_string()),
            )
        })
        .when_some(show_closed.filter(|_| has_idx_btn && !focused), |d, count| {
            let xs = crate::shell_style::ui_scale().xs;
            let hide_grp = group.clone().unwrap_or_default();
            d.child(
                div()
                    .absolute()
                    .top(px(space::S1))
                    .bottom(px(space::S1))
                    .right(px(space::S2))
                    .flex()
                    .items_center()
                    .group_hover(hide_grp, |s| s.invisible())
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .font_weight(xs.weight)
                    .font_features(tabular_nums())
                    .text_color(p.muted)
                    .child(count.to_string()),
            )
        })
        .when_some(idx_btn_label, |d, label| {
            d.child(render_row_index_button(
                ix,
                group.unwrap_or_default(),
                focused,
                current,
                btn_focused && ctx.keyboard,
                label,
                entry.path.clone(),
                shell.clone(),
                #[cfg(feature = "shot")]
                tree.index_btn_bounds.clone(),
            ))
        })
        .when_some(drop.filter(|place| *place != DropPlace::Into), |d, place| {
            d.child(div().absolute().left_0().right_0().h(px(css::DROP_LINE)).bg(p.accent)
                .when(place == DropPlace::Before, |line| line.top_0())
                .when(place == DropPlace::After, |line| line.bottom_0()))
        })
        .when(directory && excluded, |d| {
            let xs = crate::shell_style::ui_scale().xs;
            d.child(
                div()
                    .flex_none()
                    .ml(px(crate::shell_style::space::S2))
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .font_weight(xs.weight)
                    .text_color(p.muted)
                    .child(t("不参与搜索")),
            )
        });

    frame.child(button).into_any_element()
}

/// The dock estimate omits the badges. For those rows use the title's
/// actual bounds after layout, including any translated status label.
fn title_needs_measure(row: &Row, has_status: bool, max_glyphs_w: f32, min_box_w: f32) -> bool {
    has_status || row.missing_count > 0 || row.closed_count.is_some() || max_glyphs_w >= min_box_w
}

/// Whether a one-line label `text_w` wide is cut off in a box `box_w` wide.
fn is_clipped(text_w: f32, box_w: f32) -> bool {
    text_w > box_w + 0.5
}

/// `path` as the library names it: its root folder and the path below it,
/// never a drive path.
pub(crate) fn library_path(root: Option<&Path>, path: &Path) -> String {
    let name = |p: &Path| p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned();
    match root.and_then(|r| Some((r, path.strip_prefix(r).ok()?))) {
        Some((r, rel)) if !rel.as_os_str().is_empty() => {
            format!("{}/{}", name(r), rel.to_string_lossy().replace('\\', "/"))
        }
        _ => name(path),
    }
}

/// A row's title, ellipsised; only when it is actually cut off, an L1
/// tooltip after 500 ms with the full title and its library path (T46).
/// A folder shown by its index heading always has the tooltip: its library
/// path ends in the folder's name on disk.
fn title_cell(
    tree: &Tree,
    row: &Row,
    ix: usize,
    focus_tip: bool,
    has_status: bool,
    ctx: &tree_view::TreeRowRenderCtx,
) -> AnyElement {
    let entry = &row.entry;
    let label: gpui::SharedString = entry.label.clone().into();
    let renamed = entry.directory && entry.label != entry.name;
    let already_clipped = tree.clipped.borrow().contains(&entry.path);
    let max_glyphs_w = label
        .chars()
        .map(|c| if c.is_ascii() { 0.78 } else { 1.15 })
        .sum::<f32>()
        * ctx.nav_size;
    let min_box_w = tree.dock.shown
        - tree.hierarchy.row_indent_px(ix, 0.0, css::STEP + css::GUIDE, None)
        - css::ROW_LEFT
        - css::ARROW_COL
        - css::ARROW_GAP
        - css::NOTE_RIGHT
        - 24.0;
    let need_measure = title_needs_measure(row, has_status, max_glyphs_w, min_box_w);
    if !focus_tip && !already_clipped && !need_measure && !renamed {
        return div()
            .relative()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(label)
            .into_any_element();
    }
    let measure = {
        let (clipped, widths, list_view, path, label) = (
            tree.clipped.clone(), tree.title_widths.clone(), tree.list_view.clone(), entry.path.clone(), label.clone(),
        );
        let font = ctx.ui_font.clone();
        let nav_size = ctx.nav_size;
        canvas(move |bounds, window, cx| {
            let box_w = f32::from(bounds.size.width);
            let was = clipped.borrow().contains(&path);
            let now = if !was && !need_measure && max_glyphs_w <= box_w {
                false
            } else {
                let w = widths.borrow_mut().width_or_measure(&font.family, nav_size, window.scale_factor(), &label, || {
                    let run = gpui::TextRun {
                        len: label.len(), font: font.clone(), color: gpui::Hsla::default(),
                        background_color: None, underline: None, strikethrough: None,
                    };
                    f32::from(window.text_system().shape_line(label.clone(), px(nav_size), &[run], None).width)
                });
                is_clipped(w, box_w)
            };
            if now != was {
                let mut clipped = clipped.borrow_mut();
                if now { clipped.insert(path); } else { clipped.remove(&path); }
                if now {
                    let list_view = list_view.clone();
                    window.defer(cx, move |_, cx| { tree_view::notify_list_view(&list_view, cx); });
                    if focus_tip { window.refresh(); }
                }
            }
        }, |_, _, _, _| ()).absolute().inset_0()
    };
    let text = div().relative().w_full().overflow_hidden().text_ellipsis().whitespace_nowrap()
        .child(label.clone()).child(measure);
    if !focus_tip && !already_clipped && !renamed {
        return div().flex_1().min_w_0().child(text).into_any_element();
    }
    let root = tree.root_for(&entry.path).map(Path::to_path_buf);
    let (clipped, path) = (tree.clipped.clone(), entry.path.clone());
    let tip_path = path.clone();
    let xs = crate::shell_style::ui_scale().xs;
    let tip = crate::tooltip::TooltipTrigger::new(("tree-title", ix), text, move |_, _| {
        let rel = library_path(root.as_deref(), &tip_path);
        div().flex().flex_col().child(label.clone())
            .child(div().text_size(px(xs.size)).line_height(px(xs.line_height))
                .text_color(crate::theme::palette().muted).child(rel))
            .into_any_element()
    })
    .delay(std::time::Duration::from_millis(crate::shell_style::motion::TOOLTIP_HOVER_MS))
    .shown_if(move |_| renamed || clipped.borrow().contains(&path))
    .open_now(focus_tip);
    div().flex_1().min_w_0().child(tip).into_any_element()
}

// library-index.css #tree .tree-name (with .tree-new and summary > .tree-name):
// a 1px accent border on the paper, 4px 6px padding, 5px radius.
fn name_box_row(frame: gpui::Div, state: &Shell, row: &Row, renaming: bool) -> AnyElement {
    let p = crate::theme::palette();
    // A row's name starts after its 1 px border, the left pad, the chevron
    // column and its gap; the box's border and 4 px padding come out of that,
    // so the typed name sits exactly where the sibling names do.
    let pad = crate::shell_style::space::S1;
    let name_x = 1.0 + css::ROW_LEFT + css::ARROW_COL + css::ARROW_GAP;
    let lead_w = name_x - 1.0 - pad;
    let lead = div()
        .flex_none()
        .w(px(lead_w))
        .h_full()
        .flex()
        .items_center()
        .pl(px(1.0 + css::ROW_LEFT + (css::ARROW_COL - css::ARROW_SIZE) / 2.0))
        .when(renaming && row.entry.directory, |d| {
            d.child(icons::icon(Icon::ChevronDown, css::ARROW_SIZE, p.muted))
        });
    let input = div()
        .id("tree-name")
        .flex_1()
        .min_w_0()
        .h(px(crate::shell_style::ui_scale().row_h - 2.0 * crate::shell_style::space::INSET_HAIR))
        .my(px(crate::shell_style::space::INSET_HAIR))
        .mr(px(crate::shell_style::space::INSET_HAIR))
        .px(px(pad))
        .rounded(px(css::RADIUS))
        .border_1()
        .border_color(p.accent)
        .bg(p.paper)
        .flex()
        .items_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(state.tree_input.clone());
    frame.items_center().child(lead).child(input).into_any_element()
}

/// `search`: the library search box, and its results in the rows' place while
/// a query has some (`libsearch.rs`).
pub(super) fn sidebar(tree: &Tree, right_side: bool, overlay: bool, two_btns: bool,
                      search: Option<(AnyElement, Option<AnyElement>)>,
                      chrome: crate::theme::ChromeColors, window: &Window, cx: &Context<Shell>) -> AnyElement {
    let (search_box, results) = search.map_or((None, None), |(b, r)| (Some(b), r));
    #[cfg(feature = "shot")]
    tree.focus_header_bounds.set(None);
    #[cfg(feature = "shot")]
    tree_view::clear_tree_header_shot();
    let p = crate::theme::palette();
    let shell = cx.entity();
    let drag_owner = shell.downgrade();
    // Mouse capture listeners also see motion and release beside the list.
    let drag_events = canvas(|_, _, _| (), move |_, _, window, _| {
        let owner = drag_owner.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture { return; }
            let ctrl = crate::keys::primary_or_ctrl(&ev.modifiers);
            let need = owner.upgrade().is_some_and(|shell| {
                let s = shell.read(cx);
                s.tree.as_ref().is_some_and(|t| t.drag.is_some()) || s.list_peek_wants(ev.position, ctrl, cx)
            });
            if !need {
                return;
            }
            let _ = owner.update(cx, |s, cx| {
                if s.tree.as_ref().is_some_and(|t| t.drag.is_some()) {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        if let Some(tree) = s.tree.as_mut().filter(|tree| tree.drag.is_some()) {
                            tree.follow_drag(ev.position, window, cx);
                        }
                    } else {
                        s.tree_drag_end(None, window, cx);
                    }
                }
                s.hover_list_peek(ev.position, ctrl, ev.pressed_button.is_some(), window, cx);
            });
        });
        // A Ctrl+click opens the row's note; its preview must not follow.
        let owner = drag_owner.clone();
        window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture {
                let _ = owner.update(cx, |s, _| s.stop_sidebar_wait());
            }
        });
        let owner = drag_owner.clone();
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && ev.button == MouseButton::Left
                && owner
                    .upgrade()
                    .is_some_and(|s| s.read(cx).tree.as_ref().is_some_and(|t| t.drag.is_some()))
                && owner.update(cx, |s, cx| s.tree_drag_end(Some(ev.position), window, cx)).unwrap_or(false)
            {
                cx.stop_propagation();
            }
        });
        let owner = drag_owner.clone();
        window.on_mouse_event(move |ev: &ScrollEvent, phase, _, cx| {
            if phase != DispatchPhase::Capture { return; }
            let need = owner.upgrade().is_some_and(|shell| {
                let s = shell.read(cx);
                let pk = s.note_peek().read(cx);
                !pk.card_bounds().is_some_and(|b| b.contains(&ev.position))
                    && s.is_over_sidebar_list(ev.position)
                    && (pk.is_sidebar_active()
                        || s.tree.as_ref().is_some_and(|t| t.kb_tip || t.preview.is_waiting()))
            });
            if !need {
                return;
            }
            let _ = owner.update(cx, |s, cx| {
                s.dismiss_list_peek(cx);
                if let Some(tree) = s.tree.as_mut() && tree.kb_tip {
                    tree.kb_tip = false;
                    cx.notify();
                }
            });
        });
    }).absolute();
    let theme = crate::theme::current();
    let header_left = if !right_side && two_btns {
        super::shell_style::outline::HEADER_LEFT_TWO
    } else if right_side {
        css::HEADER_RIGHT
    } else {
        css::HEADER_LEFT
    };
    let header_right = if right_side && two_btns {
        super::shell_style::outline::HEADER_RIGHT_TWO
    } else if right_side {
        css::HEADER_LEFT
    } else {
        css::HEADER_RIGHT
    };
    div().w_full().flex_none().h_full().flex().flex_col().overflow_hidden()
        .track_focus(&tree.focus)
        .key_context("LibraryTree")
        .on_key_down(cx.listener(|s, ev: &gpui::KeyDownEvent, w, cx| {
            if tree_keys::handle_empty_tree_key(s, ev, w, cx) {
                cx.stop_propagation();
                return;
            }
            let active = s.active_path().map(Path::to_owned);
            if let Some(tree) = s.tree.as_mut().filter(|t| t.drag.is_none() && t.editing.is_none()) {
                let target_folder = tree.selected_index_btn_folder(active.as_deref());
                match plan_index_btn_key(tree.focus_index_btn, target_folder.is_some(), &ev.keystroke) {
                    IndexBtnKeyAction::FocusBtn => {
                        tree.focus_index_btn = true;
                        tree.kb_tip = false;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    IndexBtnKeyAction::UnfocusBtn => {
                        tree.focus_index_btn = false;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    IndexBtnKeyAction::BlurLeave => {
                        tree.focus_index_btn = false;
                        cx.notify();
                        return;
                    }
                    IndexBtnKeyAction::Open => {
                        tree.focus_index_btn = false;
                        if let Some(folder) = target_folder {
                            s.open_folder_page(folder, OpenDisposition::Default, w, cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    IndexBtnKeyAction::Pass => {}
                }
            }
            let m = ev.keystroke.modifiers;
            if tree_keys::shows_only_folder(&ev.keystroke) {
                if let Some(tree) = s.tree.as_mut()
                    && let Some(sel) = tree.selected_row.clone()
                    && tree.rows.iter().any(|r| !r.separator && r.entry.directory && r.entry.path == sel)
                {
                    tree.focus_folder(sel, cx);
                    cx.stop_propagation();
                    return;
                }
            }
            if !m.control && !m.shift && !m.alt && !m.platform && ev.keystroke.key == "space"
                && s.tree.as_ref().is_some_and(|t| t.drag.is_none() && t.editing.is_none() && t.focus.is_focused(w))
                && s.toggle_tree_peek(w, cx)
            {
                if let Some(tree) = s.tree.as_mut() { tree.kb_tip = false; }
                cx.stop_propagation();
                return;
            }
            if !m.control && !m.shift && !m.alt && !m.platform && ev.keystroke.key == "escape"
                && (s.tree_drag_end(None, w, cx) || s.dismiss_list_peek(cx) || s.exit_tree_focus_folder(cx))
            {
                if let Some(tree) = s.tree.as_mut() { tree.kb_tip = false; }
                cx.stop_propagation();
                return;
            }
            if !m.control && !m.shift && m.alt && !m.platform && ev.keystroke.key == "left"
                && s.exit_tree_focus_folder(cx)
            {
                cx.stop_propagation();
                return;
            }
            if TreeKey::from_keystroke(&ev.keystroke).is_some_and(|key| s.tree_key(key, w, cx)) {
                if let Some(tree) = s.tree.as_mut() {
                    tree.focus_index_btn = false;
                    tree.kb_tip = false;
                }
                cx.stop_propagation();
                return;
            }
            if NavKey::from_keystroke(&ev.keystroke).is_some_and(|key| s.tree_nav_key(key, w, cx)) {
                cx.stop_propagation();
                return;
            }
            if let Some(tree) = s.tree.as_mut() && tree.kb_tip {
                tree.kb_tip = false;
                cx.notify();
            }
        }))
        .on_action(cx.listener(|s, _: &crate::history::NavBack, _, cx| {
            if !s.exit_tree_focus_folder(cx) {
                cx.propagate();
            }
        }))
        .on_action(cx.listener(|s, _: &TreeRenameKey, w, cx| s.trigger_tree_rename(w, cx)))
        .on_action(cx.listener(|s, _: &TreeTrashKey, w, cx| s.trigger_tree_trash(w, cx)))
        .on_action(cx.listener(|s, _: &crate::ctxmenu::OpenContextMenu, w, cx| {
            tree_keys::open_tree_menu_by_keyboard(s, w, cx);
        }))
        .when(overlay, |d| {
            crate::shell_style::elevation::apply_depth(
                d.absolute()
                    .top_0()
                    .when(!right_side, |d| d.left_0())
                    .when(right_side, |d| d.right_0())
                    .occlude(),
                crate::shell_style::elevation::Elevation::L2,
                theme,
            )
        })
        .font(ui_font(cx)).bg(chrome.panel)
        .when(!overlay && !right_side, |d| d.border_r_1().border_color(chrome.line))
        .when(!overlay && right_side, |d| d.border_l_1().border_color(chrome.line))
        .px(px(css::PANEL_X)).pt(px(css::PANEL_TOP)).pb(px(css::PANEL_BOTTOM)).gap(px(css::GAP))
        .child(div().h(px(crate::shell_style::ui_scale().control_h)).flex_none().flex().items_center()
            .pl(px(header_left))
            .pr(px(header_right))
            .gap(px(crate::shell_style::ui_scale().header_tracking))
            .text_size(px(crate::shell_style::ui_scale().xs.size)).font_weight(css::HEADER_WEIGHT).text_color(p.muted)
            .when(is_en(), |d| d.child(t("笔记库")))
            .when(!is_en(), |d| d.children(t("笔记库").chars().map(|c| c.to_string())))
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(space::INSET_HAIR))
                    .child(tree_view::wrap_tree_header_btn(
                        icons::compact_icon_box("library-refresh", Icon::Refresh, p.muted)
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.ink))
                            .active(move |s| s.bg(p.pressed))
                            .tooltip(crate::tooltip::Tooltip::text(t("刷新文件树")))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|s, _, _, cx| s.refresh_library_tree(cx)))
                            .into_any_element(),
                        true,
                    ))
                    .child(tree_view::wrap_tree_header_btn(
                        icons::compact_icon_box("library-add-folder", Icon::Plus, p.muted)
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.ink))
                            .active(move |s| s.bg(p.pressed))
                            .tooltip(crate::tooltip::Tooltip::text(t("打开文件夹")))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|s, _, w, cx| s.open_folder_dialog(w, cx)))
                            .into_any_element(),
                        false,
                    )),
            ))
        .children(search_box)
        .child(results.unwrap_or_else(|| {
            let focus_bar = tree.focused_folder.as_ref().map(|folder| {
                render_focus_bar(
                    folder,
                    tree.folder_label(folder),
                    tree.folder_index_info(folder),
                    tree.roots.index_of(folder).is_some(),
                    tree.outside.as_deref() == Some(folder.as_path()),
                    cx.entity().clone(),
                    #[cfg(feature = "shot")]
                    tree.focus_header_bounds.clone(),
                )
            });
            let body = if tree.rows.is_empty() {
                if tree.focused_folder.is_some() {
                    div().px(px(space::S2)).py(px(space::S1))
                        .text_size(px(crate::shell_style::ui_scale().sm.size)).text_color(p.muted)
                        .child(t("此文件夹为空"))
                        .into_any_element()
                } else {
                    tree_keys::render_empty_placeholder(tree, window, cx)
                }
            } else {
                tree_view::render_tree_list(tree, cx)
            };
            if let Some(bar) = focus_bar {
                div().flex_1().min_h_0().flex().flex_col().gap(px(space::S1))
                    .child(bar).child(body).into_any_element()
            } else {
                body
            }
        }))
        .child(drag_events).into_any_element()
}

pub(super) fn toggle_button(visible: bool, cx: &Context<Shell>) -> AnyElement {
    let p = crate::theme::palette();
    let icon_color = if visible { p.accent } else { p.muted };
    let button = crate::icons::standard_icon_box("sidebar-toggle", crate::icons::Icon::Folder, icon_color)
        .cursor_pointer()
        .tooltip(crate::tooltip::Tooltip::text(t("切换文件夹浏览")))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|s, _, window, cx| s.toggle_sidebar(window, cx)));
    crate::motion::button_tint(button, "sidebar-toggle", p.hover, p.pressed).into_any_element()
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;

/// See `Tree::relist_targets`; `tops` are the top folders and whether each
/// is folded, `loading` the folders whose first listing is under way (it
/// may predate the change: listed again too, the newer listing wins).
fn relist_targets_in(
    children: &HashMap<PathBuf, FolderRows>,
    loading: &HashSet<PathBuf>,
    tops: &[(PathBuf, bool)],
    folders: Option<Vec<PathBuf>>,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    use marklore_core::backlinks::same_path;
    let mut listed: Vec<PathBuf> = Vec::new();
    let mut folded_tops: Vec<PathBuf> = Vec::new();
    let push_unique = |list: &mut Vec<PathBuf>, p: PathBuf| {
        if !list.iter().any(|x| same_path(x, &p)) {
            list.push(p);
        }
    };
    let listed_key = |p: &Path| {
        children.keys().find(|k| same_path(k, p)).or_else(|| loading.iter().find(|k| same_path(k, p))).cloned()
    };
    match folders {
        Some(f) => {
            for p in f {
                if let Some(key) = listed_key(&p) {
                    push_unique(&mut listed, key);
                } else if let Some((top, _)) = tops.iter().find(|(t, folded)| *folded && same_path(t, &p)) {
                    // Probed under the spelling it is configured with (#T302).
                    push_unique(&mut folded_tops, top.clone());
                } else if let Some(key) = p.parent().and_then(listed_key) {
                    push_unique(&mut listed, key);
                }
            }
        }
        None => {
            listed = children.keys().cloned().collect();
            for p in loading {
                push_unique(&mut listed, p.clone());
            }
            for (top, folded) in tops {
                if *folded && find_folder_rows_in(children, top).is_none() {
                    push_unique(&mut folded_tops, top.clone());
                }
            }
        }
    }
    (listed, folded_tops)
}

/// Applies a folder listing stamped with `req_gen` when no newer generation has
/// already been applied for `folder`; older out-of-order arrivals are dropped.
fn apply_folder_listing(
    children: &mut HashMap<PathBuf, FolderRows>,
    applied_gen: &mut HashMap<PathBuf, u64>,
    focused_folder: &mut Option<PathBuf>,
    folder: PathBuf,
    req_gen: u64,
    result: Option<std::io::Result<(FolderRows, treeops::CaseRecoveryReport)>>,
) -> Option<(PathBuf, Option<u64>, treeops::CaseRecoveryReport)> {
    if applied_gen.get(&folder).is_some_and(|&cur| req_gen <= cur) {
        return None;
    }
    match result {
        Some(Ok((mut entries, recovery))) => {
            applied_gen.insert(folder.clone(), req_gen);
            entries.cache_gen = req_gen;
            tree_badges::keep_previous_unreadable(find_folder_rows_in(children, &folder), &mut entries);
            children.insert(folder.clone(), entries);
            Some((folder, Some(req_gen), recovery))
        }
        // Confirmed gone: its parent's listing no longer shows it.
        None => {
            applied_gen.insert(folder.clone(), req_gen);
            if focused_folder.as_ref() == Some(&folder) {
                *focused_folder = None;
            }
            children.remove(&folder);
            Some((folder, None, treeops::CaseRecoveryReport::default()))
        }
        // Transient error (e.g. timeout): keep cached rows and editing state.
        Some(Err(_)) => None,
    }
}
