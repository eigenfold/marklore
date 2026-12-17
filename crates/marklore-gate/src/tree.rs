//! Flat visible rows and range rendering adapted from Ely's lists/tree/{model,row}.rs,
//! copyright (c) 2026 Ely GPUI Component contributors. Sidebar geometry adapted from
//! Quiet.md src/sidebar.rs, copyright (c) 2026 s1dashu. MIT, see THIRD_PARTY.md.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, Bounds, Context, CursorStyle, DispatchPhase, Empty, Entity, FocusHandle, Keystroke, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent, ScrollStrategy, UniformListScrollHandle, Window, canvas, div, px};
use marklore_core::i18n::{is_en, t, tf};
use marklore_core::library::{self, Entry};
use marklore_core::treeops::{self, DropPlace, IndexEdit};

use crate::icons::{self, Icon};
use crate::settings::LibraryRoots;
use crate::shell::Shell;
use crate::shell_style::{focus, sidebar as css, space, tabular_nums, typography, ui_font};
use crate::treedialogs::{TreeIndexRequest, TreeRenameKey, TreeTrashKey};

#[path = "tree_index.rs"]
mod tree_index;
use tree_index::*;

#[path = "tree_badges.rs"]
mod tree_badges;
pub(crate) use tree_badges::{BadgeCheck, BadgeWork, Rechecks};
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
            Self { entries, extra_notes, listed, index_name, index_missing, heading, child_indexes, listed_folders, links, cache_gen: 0 },
            treeops::CaseRecoveryReport::default(),
        ))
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
}

impl NavKey {
    fn from_keystroke(stroke: &Keystroke) -> Option<Self> {
        let m = stroke.modifiers;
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

fn plan_nav_key(rows: &[Row], cur: Option<usize>, key: NavKey, is_expanded: impl Fn(&Row) -> bool) -> NavOutcome {
    let nav = |r: &Row| !r.input;
    match key {
        NavKey::Up => match cur {
            Some(ix) => rows[..ix].iter().rposition(nav).map_or(NavOutcome::None, NavOutcome::MoveTo),
            None => rows.iter().rposition(nav).map_or(NavOutcome::None, NavOutcome::MoveTo),
        },
        NavKey::Down => match cur {
            Some(ix) => rows[ix + 1..].iter().position(nav).map_or(NavOutcome::None, |d| NavOutcome::MoveTo(ix + 1 + d)),
            None => rows.iter().position(nav).map_or(NavOutcome::None, NavOutcome::MoveTo),
        },
        NavKey::Right => {
            let Some(ix) = cur else { return NavOutcome::None };
            let row = &rows[ix];
            if !(row.separator || row.entry.directory || row.has_pages) {
                return NavOutcome::None;
            }
            if !is_expanded(row) {
                return NavOutcome::Expand(ix);
            }
            let Some(next) = rows.get(ix + 1) else { return NavOutcome::None };
            if !nav(next) {
                return NavOutcome::None;
            }
            let is_child = if row.separator {
                !next.separator && next.depth >= row.depth
            } else {
                next.depth > row.depth
            };
            if is_child { NavOutcome::MoveTo(ix + 1) } else { NavOutcome::None }
        }
        NavKey::Left => {
            let Some(ix) = cur else { return NavOutcome::None };
            let row = &rows[ix];
            if (row.separator || row.entry.directory || row.has_pages) && is_expanded(row) {
                return NavOutcome::Collapse(ix);
            }
            rows[..ix].iter().rposition(|r| nav(r) && r.depth < row.depth)
                .map_or(NavOutcome::None, NavOutcome::MoveTo)
        }
        NavKey::Enter => {
            let Some(ix) = cur else { return NavOutcome::None };
            let row = &rows[ix];
            if !nav(row) {
                NavOutcome::None
            } else if row.separator || row.entry.directory {
                NavOutcome::Toggle(ix)
            } else {
                NavOutcome::OpenNote(ix)
            }
        }
    }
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
    loading: HashSet<PathBuf>,
    rows: Vec<Row>,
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
    preview: SidebarHoverPreview,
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
            && let Some((name, missing)) = rows.child_indexes.get(folder).or_else(|| {
                rows.child_indexes
                    .iter()
                    .find(|(p, _)| marklore_core::backlinks::same_path(p, folder))
                    .map(|(_, info)| info)
            })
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
            children: HashMap::new(),
            folded: FoldedProbes::default(),
            badges: BadgeDeps::default(),
            loading: HashSet::new(),
            rows: Vec::new(),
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
            preview: SidebarHoverPreview::default(),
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

    pub fn refresh_all(&mut self, moves: &[(PathBuf, PathBuf)], cx: &mut Context<Shell>) {
        if !moves.is_empty() {
            let moves_str: Vec<(String, String)> = moves
                .iter()
                .map(|(f, t)| (f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned()))
                .collect();
            self.expanded = self
                .expanded
                .iter()
                .map(|p| PathBuf::from(treeops::moved_path_of(&p.to_string_lossy(), &moves_str)))
                .collect();
            self.folded_pages = self
                .folded_pages
                .iter()
                .map(|p| PathBuf::from(treeops::moved_path_of(&p.to_string_lossy(), &moves_str)))
                .collect();
            self.unlisted_open = self
                .unlisted_open
                .iter()
                .map(|p| PathBuf::from(treeops::moved_path_of(&p.to_string_lossy(), &moves_str)))
                .collect();
            if let Some(sel) = self.selected_row.take() {
                self.selected_row = Some(PathBuf::from(treeops::moved_path_of(
                    &sel.to_string_lossy(),
                    &moves_str,
                )));
            }
            if let Some(sel) = self.selected_unlisted.take() {
                self.selected_unlisted = Some(PathBuf::from(treeops::moved_path_of(
                    &sel.to_string_lossy(),
                    &moves_str,
                )));
            }
            if let Some(folder) = self.focused_folder.take() {
                self.focused_folder = Some(PathBuf::from(treeops::moved_path_of(
                    &folder.to_string_lossy(),
                    &moves_str,
                )));
            }
        }
        let roots = &self.roots;
        let outside = self.outside.as_deref();
        self.expanded.retain(|p| roots.root_for(p).is_some() || outside.is_some_and(|r| p.starts_with(r)));
        self.unlisted_open.retain(|p| roots.root_for(p).is_some() || outside.is_some_and(|r| p.starts_with(r)));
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
        self.children.clear();
        self.folded = FoldedProbes::default();
        self.badges = BadgeDeps::default();
        self.loading.clear();
        self.focus_index_btn = false;
        let folders: Vec<PathBuf> = self.expanded.iter().map(PathBuf::as_path)
            .chain(self.top_folders().filter(|p| !self.top_folded(p)))
            .chain(self.focused_folder.as_deref())
            .map(Path::to_owned).collect();
        // Whether each is still there is found off the UI thread (#T358).
        for folder in folders {
            self.fetch_listing(folder, true, cx);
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
        let mut hidden_below = None;
        let mut separated = false;
        for (ix, entry) in entries.iter().enumerate() {
            if hidden_below.is_some_and(|depth| entry.depth > depth) { continue; }
            if !entry.directory && treeops::is_index_name(&entry.name) {
                continue;
            }
            let unlisted = listing.is_unlisted(entry);
            if !separated && unlisted {
                separated = true;
                rows.push(Row {
                    entry: Entry {
                        name: String::new(),
                        label: t("未列入目录").into(),
                        path: folder.to_path_buf(),
                        directory: false,
                        depth: 0,
                        excerpt: None,
                        page_count: None,
                    },
                    depth: level,
                    has_pages: false,
                    sortable: false,
                    input: false,
                    index_name: None,
                    missing_count: 0,
                    closed_count: None,
                    separator: true,
                    unlisted_count,
                    unlisted_open: show_unlisted,
                });
            }
            if unlisted && !show_unlisted {
                continue;
            }
            let has_pages = !entry.directory && entries.get(ix + 1).is_some_and(|next| next.depth > entry.depth);
            hidden_below = (has_pages && folded.contains(&entry.path)).then_some(entry.depth);
            let depth = level + entry.depth;
            let (index_name, missing_count) = if entry.directory {
                if let Some(sub) = find_folder_rows_in(children, &entry.path) {
                    (sub.index_name.clone(), sub.index_missing)
                } else if let Some((name, missing)) = listing.child_indexes.get(&entry.path).or_else(|| {
                    listing
                        .child_indexes
                        .iter()
                        .find(|(p, _)| marklore_core::backlinks::same_path(p, &entry.path))
                        .map(|(_, info)| info)
                }) {
                    (Some(name.clone()), *missing)
                } else {
                    (None, 0)
                }
            } else {
                (None, 0)
            };
            let closed_count = if entry.directory {
                let cached = find_folder_rows_in(children, &entry.path).map(|f| f.entries.as_slice());
                closed_folder_count(expanded.contains(&entry.path), cached, entry.page_count)
            } else if has_pages {
                closed_parent_note_count(folded.contains(&entry.path), entries, ix)
            } else {
                None
            };
            rows.push(Row {
                entry: entry.clone(),
                depth,
                has_pages,
                sortable: listing.sortable(entry),
                input: false,
                index_name,
                missing_count,
                closed_count,
                separator: false,
                unlisted_count: 0,
                unlisted_open: false,
            });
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
        self.rows.clear();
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
                    entry: Entry {
                        name,
                        label,
                        path: path.clone(),
                        directory: true,
                        depth: 0,
                        excerpt: None,
                        page_count: None,
                    },
                    depth: 0,
                    has_pages: false,
                    sortable: false,
                    input: false,
                    index_name,
                    missing_count,
                    closed_count,
                    separator: false,
                    unlisted_count: 0,
                    unlisted_open: false,
                });
                if !folded {
                    Self::visit_folder(&path, 1, &self.expanded, &self.folded_pages, &self.unlisted_open, &self.children, &mut self.rows);
                }
            }
        }
        if let Some(TreeEditing::New { parent, child }) = &self.editing {
            let insert_at = if self.focused_folder.as_ref() == Some(parent) && !*child {
                Some((0, 0))
            } else if let Some(ix) = self.rows.iter().position(|r| !r.separator && &r.entry.path == parent) {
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
                let entry = Entry {
                    name: String::new(),
                    label: String::new(),
                    path: PathBuf::new(),
                    directory: false,
                    depth: 0,
                    excerpt: None,
                    page_count: None,
                };
                self.rows.insert(at, Row {
                    entry,
                    depth,
                    has_pages: false,
                    sortable: false,
                    input: true,
                    index_name: None,
                    missing_count: 0,
                    closed_count: None,
                    separator: false,
                    unlisted_count: 0,
                    unlisted_open: false,
                });
            }
        }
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
        let target = match &editing {
            Some(TreeEditing::Rename(p)) | Some(TreeEditing::New { parent: p, .. }) => Some(p.clone()),
            None => None,
        };
        self.editing = editing;
        self.rebuild();
        if let Some(p) = target { self.follow(&p); }
        cx.notify();
    }

    pub fn fetch(&mut self, path: PathBuf, cx: &mut Context<Shell>) {
        self.fetch_listing(path, false, cx);
    }

    /// `quiet`: a folder no longer there, found off the UI thread, is let go
    /// without a message (and stops being the focused folder).
    fn fetch_listing(&mut self, path: PathBuf, quiet: bool, cx: &mut Context<Shell>) {
        let Some(list_root) = self.root_for(&path).map(Path::to_owned) else { return };
        if self.children.contains_key(&path) || !self.loading.insert(path.clone()) { return; }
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
                    if tree.focused_folder.as_ref() == Some(&path) {
                        tree.focused_folder = None;
                        tree.rebuild();
                        cx.notify();
                    }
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
                            Ok((entries, recovery)),
                        ) {
                            tree.listing_landed(&folder, fetch_gen, &mut again);
                            let reveal = selected.as_deref().filter(|p| p.starts_with(&folder));
                            if let Some(p) = reveal {
                                tree.unfold_page_ancestors(p);
                                tree.reveal_unlisted_in_folder(&folder, p);
                            }
                            if has_case_temps {
                                recover_folder = Some(folder.clone());
                            }
                            cache_updates.push((folder, gen_opt));
                            tree.rebuild();
                            if let Some(p) = tree.keep_relisted_focus().or(selected) { tree.follow(&p); }
                        }
                    }
                    Err(e) => shell.show_toast(format!("{}: {e}", path.display()), false, cx),
                }
                if !cache_updates.is_empty() {
                    shell.notify_index_views_tree_cache_updated(&cache_updates, cx);
                }
                if let Some(folder) = recover_folder {
                    crate::treedialogs::TreeOpJob::enqueue_case_temp_recovery(shell, vec![folder], cx);
                }
                cx.notify();
                shell.recheck_badges(again, cx);
            });
        }).detach();
    }

    fn follow(&self, path: &Path) {
        if self.drag.is_some() { return; }
        let path = tree_row_path(path);
        if let Some(ix) = self.rows.iter().position(|r| {
            !r.separator && marklore_core::backlinks::same_path(&r.entry.path, path)
        }) {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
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
                && self.reveal_unlisted_in_folder(parent, item)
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
        active.map(tree_row_path).and_then(|p| {
            self.rows
                .iter()
                .position(|r| !r.separator && !r.input && marklore_core::backlinks::same_path(&r.entry.path, p))
        })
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
        } else if row.has_pages {
            !self.folded_pages.contains(&row.entry.path)
        } else {
            false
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
        if !self.unlisted_open.remove(folder) {
            self.unlisted_open.insert(folder.to_path_buf());
        }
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
        if !self.top_folded(path) { self.fetch(path.to_owned(), cx); }
        self.rebuild();
        self.notify_rows(cx);
    }

    fn toggle_child(&mut self, folder: PathBuf, cx: &mut Context<Shell>) {
        if !self.expanded.remove(&folder) {
            self.expanded.insert(folder.clone());
            self.fetch(folder, cx);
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
                let has_case_temps = treeops::folder_has_case_rename_temps(&folder);
                let rows = tree_badges::load_folder_rows(&root, &folder, other_formats, false, &watch_roots).unwrap();
                (folder, rows, has_case_temps)
            }).collect::<Vec<_>>()
        });
        cx.spawn(async move |shell, cx| {
            let results = job.await;
            let _ = shell.update(cx, |shell, cx| {
                let Some(tree) = shell.tree.as_mut().filter(|t| t.listing_epoch == epoch) else { return };
                tree.relisting -= 1;
                for (folder, _, _) in &results {
                    if let Some(n) = tree.relisting_folders.get_mut(folder) {
                        *n = n.saturating_sub(1);
                        if *n == 0 {
                            tree.relisting_folders.remove(folder);
                        }
                    }
                }
                if other_formats != crate::settings::current().other_formats { return; }
                let mut recovery_folders = Vec::new();
                let mut cache_updates = Vec::with_capacity(results.len());
                let mut again = Rechecks::default();
                for (folder, result, has_case_temps) in results {
                    if let Some((folder, gen_opt, _)) = apply_folder_listing(
                        &mut tree.children,
                        &mut tree.applied_cache_gen,
                        &mut tree.focused_folder,
                        folder,
                        relist_gen,
                        result.map_err(|_| ()),
                    ) {
                        tree.listing_landed(&folder, relist_gen, &mut again);
                        if has_case_temps && gen_opt.is_some() {
                            recovery_folders.push(folder.clone());
                        }
                        cache_updates.push((folder, gen_opt));
                    }
                }
                if !cache_updates.is_empty() {
                    tree.rebuild();
                    if let Some(path) = tree.keep_relisted_focus() { tree.follow(&path); }
                    shell.notify_index_views_tree_cache_updated(&cache_updates, cx);
                    if !recovery_folders.is_empty() {
                        crate::treedialogs::TreeOpJob::enqueue_case_temp_recovery(
                            shell,
                            recovery_folders,
                            cx,
                        );
                    }
                }
                cx.notify();
                shell.recheck_badges(again, cx);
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
    #[cfg(feature = "fast")]
    fn set_tree_drag_fast(&self, pause: bool, cx: &gpui::App) {
        if let Some(ed) = self.editor() {
            let overdraw = if pause { px(0.0) } else { px(crate::scrollbar::OVERDRAW) };
            let e = ed.read(cx);
            e.list.set_overdraw(overdraw);
            e.list.pause_idle_measure(pause);
        }
    }

    #[cfg(not(feature = "fast"))]
    fn set_tree_drag_fast(&self, _pause: bool, _cx: &gpui::App) {}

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
                self.start_tree_drop_move(&drag.source.path, &target, window, cx);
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
        let outcome = plan_nav_key(&tree.rows, cur, key, |r| tree.is_row_expanded(r));
        match outcome {
            NavOutcome::None => {
                if tree.focus_index_btn {
                    tree.focus_index_btn = false;
                    cx.notify();
                }
            }
            NavOutcome::MoveTo(ix) => {
                tree.set_focus_index(ix);
                tree.kb_tip = true;
                tree.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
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
                self.open(&path, window, cx);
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

    fn is_sidebar_preview_open(&self, cx: &gpui::App) -> bool {
        let pk = self.note_peek().read(cx);
        pk.is_visible() && pk.is_tree_active()
    }

    pub(crate) fn sidebar_preview_bounds(&self, cx: &gpui::App) -> Option<Bounds<Pixels>> {
        let pk = self.note_peek().read(cx);
        pk.is_visible().then(|| pk.card_bounds()).flatten()
    }

    pub(crate) fn dismiss_sidebar_preview(&mut self, cx: &mut Context<Self>) -> bool {
        let mut had = false;
        if let Some(tree) = self.tree.as_mut() {
            had |= tree.preview.pending.take().is_some();
            had |= tree.preview.leave_timer.take().is_some();
            had |= tree.preview.active_note.take().is_some();
        }
        let pk = self.note_peek().clone();
        had |= pk.update(cx, |p, cx| p.is_tree_active() && p.dismiss(false, None, cx));
        had
    }

    fn build_tree_peek_request(
        &self,
        path: PathBuf,
        row_bounds: Bounds<Pixels>,
        viewport_w: f32,
        trigger: crate::linkpreview::PeekTrigger,
        cx: &gpui::App,
    ) -> Option<crate::linkpreview::PeekRequest> {
        let tree = self.tree.as_ref()?;
        let width = if viewport_w <= css::OVERLAY_MAX { css::width(viewport_w) } else { tree.dock.shown };
        let right_side = tree.dock.right_side;
        let pane_bounds = if right_side {
            gpui::Bounds::new(gpui::point(px(viewport_w - width), row_bounds.origin.y), gpui::size(px(width), row_bounds.size.height))
        } else {
            gpui::Bounds::new(gpui::point(px(0.0), row_bounds.origin.y), gpui::size(px(width), row_bounds.size.height))
        };
        let library_root = tree.root_for(&path).map(Path::to_owned);
        let live_doc = self.open_tab_live_doc(&path, false, cx);
        Some(crate::linkpreview::PeekRequest {
            path,
            library_root,
            location: crate::linkpreview::PeekLocation::Top,
            placement: crate::linkpreview::PeekPlacement::BesidePane {
                row_bounds,
                pane_bounds,
                prefer_right: !right_side,
            },
            trigger,
            source: crate::linkpreview::PeekSourceKind::TreeRow,
            return_focus: (trigger == crate::linkpreview::PeekTrigger::Explicit).then(|| tree.focus.clone()),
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
        let Some(row) = tree.rows.get(ix).filter(|r| !r.separator && !r.input && !r.entry.directory) else {
            return false;
        };
        let path = row.entry.path.clone();
        let bounds = tree
            .row_bounds
            .borrow()
            .get(&path)
            .copied()
            .unwrap_or_else(|| tree.scroll.0.borrow().base_handle.bounds());
        let vp_w = f32::from(window.viewport_size().width);
        let Some(req) = self.build_tree_peek_request(path.clone(), bounds, vp_w, crate::linkpreview::PeekTrigger::Explicit, cx) else {
            return false;
        };
        if let Some(tree) = self.tree.as_mut() {
            tree.preview.active_note = Some(path);
        }
        let pk = self.note_peek().clone();
        pk.update(cx, |p, cx| p.toggle(req, window, cx));
        true
    }

    fn retarget_tree_peek(&mut self, path: &Path, viewport_w: f32, cx: &mut Context<Self>) {
        if !self.is_sidebar_preview_open(cx) {
            return;
        }
        let Some(tree) = self.tree.as_ref() else { return };
        let bounds = tree
            .row_bounds
            .borrow()
            .get(path)
            .copied()
            .unwrap_or_else(|| tree.scroll.0.borrow().base_handle.bounds());
        let trigger = if self.note_peek().read(cx).source() == Some(&crate::linkpreview::PeekSourceKind::TreeRow) {
            crate::linkpreview::PeekTrigger::Explicit
        } else {
            crate::linkpreview::PeekTrigger::ListCtrlHover
        };
        let Some(req) = self.build_tree_peek_request(path.to_path_buf(), bounds, viewport_w, trigger, cx) else {
            return;
        };
        if let Some(tree) = self.tree.as_mut() {
            tree.preview.active_note = Some(path.to_path_buf());
        }
        let pk = self.note_peek().clone();
        pk.update(cx, |p, cx| p.retarget_if_open(req, crate::shell_style::motion::PEEK_RETARGET_KEY, cx));
    }

    fn arm_sidebar_preview(&mut self, path: PathBuf, bounds: Bounds<Pixels>, viewport_w: f32, cx: &mut Context<Self>) {
        if !sidebar_preview_allowed(crate::settings::current().link_preview) {
            return;
        }
        let card_open = self.is_sidebar_preview_open(cx);
        let pk = self.note_peek().clone();
        pk.update(cx, |p, _| p.cancel_leave());
        let Some(tree) = self.tree.as_mut() else { return };
        tree.preview.leave_timer = None;
        let delay = if card_open {
            crate::shell_style::motion::PEEK_RETARGET_HOVER
        } else {
            crate::shell_style::motion::LINK_PREVIEW_CTRL
        };
        let target_path = path.clone();
        tree.preview.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let ready = this
                .update(cx, |shell, cx| {
                    let cfg = crate::settings::current();
                    if !sidebar_preview_allowed(cfg.link_preview) {
                        return None;
                    }
                    let blocked = shell.has_l3_modal(cx) || shell.tree_menu.is_some();
                    let still_ok = {
                        let tree = shell.tree.as_mut()?;
                        tree.preview.pending = None;
                        let still_same = tree.preview.hovered.as_ref().is_some_and(|(p, _)| *p == target_path);
                        tree.preview.ctrl && still_same && !blocked && tree.drag.is_none() && tree.resize.is_none()
                    };
                    if !still_ok {
                        return None;
                    }
                    let req = shell.build_tree_peek_request(
                        target_path.clone(),
                        bounds,
                        viewport_w,
                        crate::linkpreview::PeekTrigger::ListCtrlHover,
                        cx,
                    )?;
                    if let Some(tree) = shell.tree.as_mut() {
                        tree.preview.active_note = Some(target_path);
                    }
                    Some((shell.note_peek().clone(), req))
                })
                .ok()
                .flatten();
            if let Some((pk, req)) = ready {
                pk.update(cx, |p, cx| p.request(req, cx));
            }
        }));
    }

    fn schedule_sidebar_preview_leave(&mut self, cx: &mut Context<Self>) {
        let card_open = self.is_sidebar_preview_open(cx);
        if let Some(tree) = self.tree.as_mut() {
            tree.preview.pending = None;
            tree.preview.leave_timer = None;
            if !card_open {
                tree.preview.active_note = None;
            }
        }
        if card_open {
            let pk = self.note_peek().clone();
            pk.update(cx, |p, cx| {
                if p.is_tree_active() {
                    p.schedule_leave(cx);
                }
            });
        }
    }

    pub(crate) fn update_sidebar_preview_hover(
        &mut self,
        pos: Point<Pixels>,
        ctrl: bool,
        pressed: bool,
        viewport_w: f32,
        cx: &mut Context<Self>,
    ) {
        let over_peek = self.sidebar_preview_bounds(cx).is_some_and(|b| b.contains(&pos));
        let is_explicit = {
            let pk = self.note_peek().read(cx);
            pk.is_tree_active() && pk.is_explicit()
        };
        let mode_off = !sidebar_preview_allowed(crate::settings::current().link_preview);
        let modal_or_menu = self.has_l3_modal(cx) || self.tree_menu.is_some();
        let dragging_pane = self.tree.as_ref().is_some_and(|t| t.drag.is_some() || t.resize.is_some());
        if crate::linkpreview::list_peek_hover_blocked(
            is_explicit,
            mode_off,
            modal_or_menu,
            dragging_pane,
            pressed,
            over_peek,
        ) {
            if let Some(tree) = self.tree.as_mut() {
                tree.preview.hovered = None;
                tree.preview.ctrl = ctrl;
            }
            self.dismiss_sidebar_preview(cx);
            return;
        }
        if over_peek {
            if let Some(tree) = self.tree.as_mut() {
                tree.preview.leave_timer = None;
                tree.preview.ctrl = ctrl;
            }
            self.note_peek().clone().update(cx, |p, _| p.cancel_leave());
            return;
        }
        if pressed || mode_off {
            if let Some(tree) = self.tree.as_mut() {
                tree.preview.hovered = None;
                tree.preview.pending = None;
                tree.preview.ctrl = ctrl;
            }
            return;
        }
        let card_open = self.is_sidebar_preview_open(cx);
        if !ctrl && !card_open && self.tree.as_ref().is_none_or(|t| t.preview.pending.is_none() && t.preview.hovered.is_none()) {
            if let Some(tree) = self.tree.as_mut() {
                tree.preview.ctrl = false;
            }
            return;
        }
        let (in_list, hit) = {
            let Some(tree) = self.tree.as_ref() else { return };
            let list_bounds = tree.scroll.0.borrow().base_handle.bounds();
            if !list_bounds.contains(&pos) {
                (false, None)
            } else {
                let hit = tree.row_bounds.borrow().iter().find_map(|(p, b)| {
                    if !b.contains(&pos) {
                        return None;
                    }
                    let is_note = tree.rows.iter().any(|r| {
                        !r.separator && !r.input && !r.entry.directory && r.entry.path == *p
                    });
                    is_note.then(|| (p.clone(), *b))
                });
                (true, hit)
            }
        };
        let keep_open = crate::linkpreview::list_peek_pointer_inside(in_list, over_peek);
        let mut arm = None;
        let mut leave = false;
        let mut cancel_peek_leave = card_open && keep_open;
        {
            let Some(tree) = self.tree.as_mut() else { return };
            tree.preview.ctrl = ctrl;
            if let Some((path, bounds)) = hit {
                let same_hover = tree.preview.hovered.as_ref().is_some_and(|(p, _)| *p == path);
                tree.preview.hovered = Some((path.clone(), bounds));
                if !ctrl {
                    tree.preview.pending = None;
                    if !card_open {
                        tree.preview.active_note = None;
                    }
                } else {
                    tree.preview.leave_timer = None;
                    cancel_peek_leave = true;
                    if !(card_open && tree.preview.active_note.as_ref() == Some(&path))
                        && !(same_hover && tree.preview.pending.is_some())
                    {
                        arm = Some((path, bounds));
                    }
                }
            } else {
                tree.preview.hovered = None;
                tree.preview.pending = None;
                if card_open && !keep_open {
                    leave = true;
                } else if !card_open {
                    tree.preview.active_note = None;
                }
            }
        }
        if cancel_peek_leave {
            self.note_peek().clone().update(cx, |p, _| p.cancel_leave());
        }
        if leave {
            self.schedule_sidebar_preview_leave(cx);
        } else if let Some((path, bounds)) = arm {
            self.arm_sidebar_preview(path, bounds, viewport_w, cx);
        }
    }

    pub(crate) fn on_sidebar_preview_modifiers(
        &mut self,
        ev: &ModifiersChangedEvent,
        viewport_w: f32,
        cx: &mut Context<Self>,
    ) {
        let ctrl = ev.modifiers.control || ev.modifiers.platform;
        if !sidebar_preview_allowed(crate::settings::current().link_preview) {
            if let Some(tree) = self.tree.as_mut() {
                tree.preview.ctrl = ctrl;
                tree.preview.pending = None;
            }
            if !self.note_peek().read(cx).is_explicit() {
                self.dismiss_sidebar_preview(cx);
            }
            return;
        }
        let card_open = self.is_sidebar_preview_open(cx);
        let blocked = self.has_l3_modal(cx) || self.tree_menu.is_some();
        let arm = {
            let Some(tree) = self.tree.as_mut() else { return };
            tree.preview.ctrl = ctrl;
            if !ctrl {
                tree.preview.pending = None;
                if !card_open {
                    tree.preview.active_note = None;
                }
                None
            } else if let Some((path, bounds)) = tree.preview.hovered.clone() {
                if card_open && tree.preview.active_note.as_ref() == Some(&path) {
                    tree.preview.leave_timer = None;
                    None
                } else if tree.preview.pending.is_none()
                    && !blocked
                    && tree.drag.is_none()
                    && tree.resize.is_none()
                {
                    Some((path, bounds))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((path, bounds)) = arm {
            self.arm_sidebar_preview(path, bounds, viewport_w, cx);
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
    let p = ctx.palette;
    let row_hovered = ctx.hovered_ix == Some(ix) || ctx.preview_row.as_ref() == Some(&row.entry.path);
    if row.separator {
        let xs = typography::CHROME_XS;
        let folder = &row.entry.path;
        let open = row.unlisted_open;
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
                    open,
                    move |turn| icons::icon(Icon::ChevronRight, css::ARROW_SIZE, chevron_color)
                        .relative().top(px(-turn * css::ARROW_SIZE / 24.0)),
                )))
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap()
                .text_size(px(xs.size)).line_height(px(xs.line_height)).font_weight(xs.weight)
                .text_color(p.muted).child(t("未列入目录")))
            .child(div().flex_none().ml(px(space::S1))
                .text_size(px(xs.size)).line_height(px(xs.line_height)).font_weight(xs.weight)
                .font_features(tabular_nums()).text_color(p.muted).child(row.unlisted_count.to_string()));
        return div().w_full().h(px(css::ROW)).flex().items_center().overflow_hidden()
            .children((0..row.depth).map(|_| div().flex_none().ml(px(css::STEP)).w(px(css::GUIDE)).h_full().bg(p.line)))
            .child(btn).into_any_element();
    }
    let entry = &row.entry;
    let renaming = matches!(&tree.editing, Some(TreeEditing::Rename(p)) if *p == entry.path);
    if row.input || renaming {
        return name_box_row(state, row, renaming, ix);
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
    let show_closed = row.closed_count.filter(|_| !outside && !(directory && excluded));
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
    let expanded = if top { !tree.top_folded(&path) }
        else if directory { tree.expanded.contains(&path) }
        else { !tree.folded_pages.contains(&path) };

    let needs_group = has_idx_btn;
    let group = needs_group.then(|| format!("library-row-{ix}"));
    let page_group = has_pages.then(|| format!("page-twisty-{ix}"));
    let needs_arrow = directory || has_pages;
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
        .when(directory, |d| d.pr(px(folder_right_pad)).line_height(px(css::FOLDER_LINE)))
        .when(!directory, |d| d.pr(px(css::NOTE_RIGHT)).line_height(px(css::NOTE_LINE)))
        .when(current || drop_into || row_hovered, |d| d.bg(p.hover))
        .when(hover_expands_pad && row_hovered, |d| d.pr(px(hover_pad)))
        .when_some(leading, |d, el| d.child(el))
        .child(title_cell(tree, entry, ix, row.depth, row_focused && tree.kb_tip, ctx))
        .when(outside, |d| d.child(div().flex_none().ml(px(space::S1))
            .text_size(px(typography::CHROME_XS.size)).text_color(p.muted).child(t("不在笔记库中"))))
        .when(row.missing_count > 0, |d| {
            d.child(render_missing_pill(("missing-pill", ix), row.missing_count, true))
        })
        .when_some(show_closed.filter(|_| !has_idx_btn), |d, count| {
            let xs = typography::CHROME_XS;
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
            let xs = typography::CHROME_XS;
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
            d.child(div().absolute().left_0().right_0().h(px(DROP_LINE)).bg(p.accent)
                .when(place == DropPlace::Before, |line| line.top_0())
                .when(place == DropPlace::After, |line| line.bottom_0()))
        })
        .when(directory && excluded, |d| {
            let xs = crate::shell_style::typography::CHROME_XS;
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

    div().w_full().h(px(css::ROW)).flex().overflow_hidden()
        .children((0..row.depth).map(|_| div().flex_none().ml(px(css::STEP)).w(px(css::GUIDE)).h_full().bg(p.line)))
        .child(button).into_any_element()
}

/// Whether a one-line label `text_w` wide is cut off in a box `box_w` wide.
fn is_clipped(text_w: f32, box_w: f32) -> bool {
    text_w > box_w + 0.5
}

/// `path` as the library names it: its root folder and the path below it,
/// never a drive path.
fn library_path(root: Option<&Path>, path: &Path) -> String {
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
    entry: &Entry,
    ix: usize,
    row_depth: usize,
    focus_tip: bool,
    ctx: &tree_view::TreeRowRenderCtx,
) -> AnyElement {
    let label: gpui::SharedString = entry.label.clone().into();
    let renamed = entry.directory && entry.label != entry.name;
    let already_clipped = tree.clipped.borrow().contains(&entry.path);
    let max_glyphs_w = label
        .chars()
        .map(|c| if c.is_ascii() { 0.78 } else { 1.15 })
        .sum::<f32>()
        * ctx.nav_size;
    let min_box_w = tree.dock.shown
        - (row_depth as f32 * css::STEP)
        - css::ROW_LEFT
        - css::ARROW_COL
        - css::ARROW_GAP
        - css::NOTE_RIGHT
        - 24.0;
    let need_measure = focus_tip || already_clipped || min_box_w <= 0.0 || max_glyphs_w >= min_box_w;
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
            let now = if !was && max_glyphs_w <= box_w {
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
    let xs = typography::CHROME_XS;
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
fn name_box_row(state: &Shell, row: &Row, renaming: bool, ix: usize) -> AnyElement {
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
        .id(("tree-name", ix))
        .flex_1()
        .min_w_0()
        .h(px(24.0))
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
    div()
        .w_full()
        .h(px(css::ROW))
        .flex()
        .items_center()
        .overflow_hidden()
        .children((0..row.depth).map(|_| div().flex_none().ml(px(css::STEP)).w(px(css::GUIDE)).h_full().bg(p.line)))
        .child(lead)
        .child(input)
        .into_any_element()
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
            let ctrl = ev.modifiers.control || ev.modifiers.platform;
            let need = owner.upgrade().is_some_and(|shell| {
                let s = shell.read(cx);
                let drag = s.tree.as_ref().is_some_and(|t| t.drag.is_some());
                let over_peek = s.sidebar_preview_bounds(cx).is_some_and(|b| b.contains(&ev.position));
                if s.is_search_results_shown() {
                    let over_list = s.search.as_ref().is_some_and(|sr| {
                        sr.hover_row.is_some()
                            || sr.peek_pending.is_some()
                            || sr.list_bounds.get().is_some_and(|b| b.contains(&ev.position))
                    });
                    drag || over_list
                        || s.note_peek().read(cx).is_search_active()
                        || (ctrl && s.sidebar_preview_bounds(cx).is_some())
                        || over_peek
                } else {
                    s.tree.as_ref().is_some_and(|t| {
                        t.drag.is_some()
                            || t.preview.hovered.is_some()
                            || t.preview.pending.is_some()
                            || t.preview.active_note.is_some()
                            || t.preview.leave_timer.is_some()
                            || t.scroll.0.borrow().base_handle.bounds().contains(&ev.position)
                    }) || (ctrl && s.sidebar_preview_bounds(cx).is_some())
                        || over_peek
                }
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
                let vw = f32::from(window.viewport_size().width);
                if s.is_search_results_shown() {
                    s.update_search_peek_hover(ev.position, ctrl, ev.pressed_button.is_some(), vw, cx);
                } else {
                    s.update_sidebar_preview_hover(
                        ev.position,
                        ctrl,
                        ev.pressed_button.is_some(),
                        vw,
                        cx,
                    );
                }
            });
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
                if s.sidebar_preview_bounds(cx).is_some_and(|b| b.contains(&ev.position)) {
                    return false;
                }
                if s.is_search_results_shown() {
                    s.search.as_ref().is_some_and(|sr| {
                        let in_list = sr.list_bounds.get().is_some_and(|b| b.contains(&ev.position));
                        in_list
                            && (sr.peek_pending.is_some()
                                || s.note_peek().read(cx).is_search_active())
                    })
                } else {
                    s.tree.as_ref().is_some_and(|t| {
                        t.scroll.0.borrow().base_handle.bounds().contains(&ev.position)
                            && (t.kb_tip
                                || t.preview.pending.is_some()
                                || t.preview.leave_timer.is_some()
                                || t.preview.active_note.is_some()
                                || s.is_sidebar_preview_open(cx))
                    })
                }
            });
            if !need {
                return;
            }
            let _ = owner.update(cx, |s, cx| {
                if s.is_search_results_shown() {
                    s.dismiss_search_peek(cx);
                } else {
                    s.dismiss_sidebar_preview(cx);
                    if let Some(tree) = s.tree.as_mut() && tree.kb_tip {
                        tree.kb_tip = false;
                        cx.notify();
                    }
                }
            });
        });
        let owner = drag_owner.clone();
        window.on_modifiers_changed(move |ev: &ModifiersChangedEvent, window, cx| {
            let ctrl = ev.modifiers.control || ev.modifiers.platform;
            let need = owner.upgrade().is_some_and(|shell| {
                let s = shell.read(cx);
                if s.is_search_results_shown() {
                    s.search.as_ref().is_some_and(|sr| {
                        sr.hover_ctrl != ctrl
                            && (sr.hover_row.is_some()
                                || sr.peek_pending.is_some()
                                || s.note_peek().read(cx).is_search_active())
                    })
                } else {
                    s.tree.as_ref().is_some_and(|t| {
                        t.preview.ctrl != ctrl
                            && (t.preview.hovered.is_some()
                                || t.preview.pending.is_some()
                                || t.preview.active_note.is_some()
                                || s.is_sidebar_preview_open(cx))
                    })
                }
            });
            if !need {
                return;
            }
            let _ = owner.update(cx, |s, cx| {
                let vw = f32::from(window.viewport_size().width);
                if s.is_search_results_shown() {
                    s.on_search_peek_modifiers(ev, vw, cx);
                } else {
                    s.on_sidebar_preview_modifiers(ev, vw, cx);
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
                            s.open_folder_page(folder, false, w, cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    IndexBtnKeyAction::Pass => {}
                }
            }
            let m = ev.keystroke.modifiers;
            if crate::keys::primary_modifier(&m) && m.shift && !m.alt && matches!(ev.keystroke.key.as_str(), "." | ">") {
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
                && (s.tree_drag_end(None, w, cx) || s.dismiss_sidebar_preview(cx) || s.exit_tree_focus_folder(cx))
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
        .child(div().h(px(css::HEADER_HEIGHT)).flex_none().flex().items_center()
            .pl(px(header_left))
            .pr(px(header_right))
            .gap(px(css::HEADER_TRACKING))
            .text_size(px(css::HEADER_FONT)).font_weight(css::HEADER_WEIGHT).text_color(p.muted)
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
                        .text_size(px(typography::CHROME_SM.size)).text_color(p.muted)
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
    result: Result<(FolderRows, treeops::CaseRecoveryReport), ()>,
) -> Option<(PathBuf, Option<u64>, treeops::CaseRecoveryReport)> {
    if applied_gen.get(&folder).is_some_and(|&cur| req_gen <= cur) {
        return None;
    }
    applied_gen.insert(folder.clone(), req_gen);
    match result {
        Ok((mut entries, recovery)) => {
            entries.cache_gen = req_gen;
            children.insert(folder.clone(), entries);
            Some((folder, Some(req_gen), recovery))
        }
        // Gone: its parent's listing no longer shows it.
        Err(()) => {
            if focused_folder.as_ref() == Some(&folder) {
                *focused_folder = None;
            }
            children.remove(&folder);
            Some((folder, None, treeops::CaseRecoveryReport::default()))
        }
    }
}
