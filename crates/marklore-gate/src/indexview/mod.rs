//! Folder index page view (`_目录.md`, `SUMMARY.md`) in Read and Edit mode,
//! first ported from Electron's `src/folder-index-view.js`; the gate now leads this page's design
//! (`DESIGN.md` §2), and Electron follows.
//!
//! Renders the index file's Markdown link lists as a virtualized outline of the
//! folder's pages while keeping front matter, headings, prose, and other blocks
//! rendered as in any note. Source mode shows the Markdown as written.


mod actions;
pub(crate) use actions::index_slot_top_pad;
mod create;
mod hover;
mod load;
mod render;
mod slots;
mod title;
pub(crate) use title::{RenameFollow, RenameRequest, TitleEditState};
#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "shot"))]
mod section_fold_tests;
#[cfg(all(test, feature = "shot"))]
mod group_fold_tests;
#[cfg(all(test, feature = "shot"))]
mod layout_tests;
#[cfg(all(test, feature = "shot"))]
mod peek_tests;
#[cfg(test)]
mod status_tests;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, Context, Entity, Pixels, Point, Subscription, Task, Window, actions,
    div, prelude::*,
};
use marklore_core::breadcrumb::folder_display_name;
use marklore_core::index_list::{
    self, FolderNames, IndexScan, Place as IndexPlace, explicit_folder_index_name,
};
use marklore_core::linktarget::{LinkTarget, Place};
use marklore_core::{Block, Document, RawKind, treeops};

use crate::backlinks::LibraryChange;
use crate::editor::{Editor, OpenDisposition};
use crate::editor::hitmap::HitMap;
use marklore_core::edit::Caret;
use crate::find::FindInput;
use crate::foldguide::{self, RowGuides};
use crate::sectionfold::Level;
pub(crate) use load::format_case_recovery_toast;
#[cfg(test)]
pub(crate) use create::{NewPageError, created_dest, new_page_write};
pub(crate) use actions::current_scan;
#[cfg(test)]
pub(crate) use actions::{MissingCreated, MissingMake, missing_entry_write};
use actions::parse_missing_create_target;
use load::{folder_entry_row_title, status_check_key};
use slots::resolve_subfolder;
pub(crate) const AUTO_COLLAPSE_THRESHOLD: usize = 12;
pub(super) const READ_BYTES_LIMIT: u64 = 4 * 1024;
pub(super) const EXCERPT_READ_BYTES_LIMIT: u64 = 4 * 1024;
pub(super) const EXCERPT_LIMIT: usize = 200;
pub(super) const MAX_NEXT_ROWS: usize = 300;
pub(super) const DRAG_THRESHOLD_PX: f32 = 4.0;
pub(super) const DRAG_SOURCE_OPACITY: f32 = 0.45;
pub(super) const DROP_BEFORE_RATIO: f32 = 0.3;
pub(super) const DROP_AFTER_RATIO: f32 = 0.7;
pub(super) const MAX_PAGE_NAME_UTF16: usize = 120;
pub(super) const UNLISTED_PENDING_KEY: &str = "\0unlisted";

actions!(
    indexview,
    [
        IxIndent,
        IxOutdent,
        IxMoveUp,
        IxMoveDown,
        IxRename,
        IxNewPage,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let ctx = Some("IndexView");
    crate::keys::bind_keys(cx, [
        gpui::KeyBinding::new("alt-shift-right", IxIndent, ctx),
        gpui::KeyBinding::new("alt-shift-left", IxOutdent, ctx),
        gpui::KeyBinding::new("alt-up", IxMoveUp, ctx),
        gpui::KeyBinding::new("alt-down", IxMoveDown, ctx),
        gpui::KeyBinding::new("f2", IxRename, ctx),
        gpui::KeyBinding::new("ctrl-shift-n", IxNewPage, ctx),
    ]);
}

pub(crate) fn is_index_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(treeops::is_index_name)
}

#[derive(Clone, Debug)]
pub(crate) struct CreatedPageEffect {
    pub(crate) folder: PathBuf,
    pub(crate) path: PathBuf,
    pub(crate) title: String,
    pub(crate) initial_text: String,
    pub(crate) file_id: Option<treeops::FileIdentity>,
    pub(crate) add_on_restore: bool,
    pub(crate) is_folder: bool,
    pub(crate) starter_index_name: Option<String>,
    /// For a re-create still waiting in the queue (`file_id` none yet): the
    /// identity its write records once it runs, so an undo that comes
    /// before the step settles recycles exactly what that write made.
    pub(crate) created: Option<std::sync::Arc<std::sync::OnceLock<treeops::FileIdentity>>>,
    /// For an undo whose queued recycle has not settled (`add_on_restore`
    /// with no `file_id` yet): set once that recycle ran, true when it
    /// succeeded, so a redo queued behind a failed one writes nothing.
    pub(crate) recycled: Option<std::sync::Arc<std::sync::OnceLock<bool>>>,
}

impl CreatedPageEffect {
    pub(crate) fn inverted(&self) -> Self {
        Self {
            folder: self.folder.clone(),
            path: self.path.clone(),
            title: self.title.clone(),
            initial_text: self.initial_text.clone(),
            file_id: self.file_id.clone(),
            add_on_restore: !self.add_on_restore,
            is_folder: self.is_folder,
            starter_index_name: self.starter_index_name.clone(),
            created: self.created.clone(),
            recycled: self.recycled.clone(),
        }
    }

    /// The identity a recycle checks: the settled one, else what the
    /// queued re-create recorded (none while it has not run or failed).
    pub(crate) fn expected_id(&self) -> Option<treeops::FileIdentity> {
        self.file_id.clone().or_else(|| self.created.as_ref().and_then(|c| c.get().cloned()))
    }

    /// A re-create whose queued write has not settled this step yet.
    pub(crate) fn waits_for_create(&self) -> bool {
        self.file_id.is_none() && self.created.is_some()
    }

    /// A redo queued behind a recycle that failed (or never ran): there is
    /// nothing it undid, so the redo leaves the disk alone.
    pub(crate) fn recycle_failed(&self) -> bool {
        self.recycled.as_ref().is_some_and(|c| c.get() != Some(&true))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FolderChild {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) directory: bool,
    pub(crate) title: Option<String>,
    pub(crate) heading: Option<String>,
    pub(crate) excerpt: Option<String>,
    pub(crate) page_count: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadStatus {
    Idle,
    Loading,
    Ready,
    Error,
}

#[derive(Clone, Debug)]
pub(crate) struct FolderInfo {
    pub(crate) status: LoadStatus,
    pub(crate) has_presented: bool,
    pub(crate) stale: bool,
    pub(crate) seeded_tree_gen: Option<u64>,
    pub(crate) unlisted_meta_loaded: bool,
    pub(crate) folder_path: PathBuf,
    pub(crate) children: Vec<FolderChild>,
    pub(super) by_name: FolderNames,
    pub(crate) excerpts: HashMap<String, String>,
    pub(crate) asked: HashSet<String>,
    statuses: HashMap<String, load::StatusCheckOutcome>,
    pub(crate) checking: HashSet<String>,
    /// The path each status key checks, lowercased: a change there, inside
    /// the folder or not, checks it again (#T349); the path itself, `file_only`,
    /// and the observation generation of its last published result.
    status_targets: HashMap<String, (String, PathBuf, bool, u64)>,
    pub(crate) version: u64,
}

/// What a status check learns of the folder its link reaches.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LinkedFolder {
    /// Its own heading, else its disk name.
    pub(crate) name: String,
    /// Known only through a link to its index file: a change inside a folder without one does
    /// not check the link again.
    pub(crate) page_count: Option<usize>,
}

impl FolderInfo {
    pub(super) fn new(folder_path: PathBuf) -> Self {
        Self {
            status: LoadStatus::Idle,
            has_presented: false,
            stale: false,
            seeded_tree_gen: None,
            unlisted_meta_loaded: true,
            folder_path,
            children: Vec::new(),
            by_name: FolderNames::unreadable(),
            excerpts: HashMap::new(),
            asked: HashSet::new(),
            statuses: HashMap::new(),
            checking: HashSet::new(),
            status_targets: HashMap::new(),
            version: 0,
        }
    }

    pub(super) fn remove_excerpt_key(&mut self, key: &str) -> bool {
        let mut removed = false;
        if self.excerpts.remove(key).is_some() {
            removed = true;
        }
        if self.asked.remove(key) {
            removed = true;
        }
        removed
    }

    fn resolved(&self, key: &str) -> Option<&PathBuf> {
        match &self.statuses.get(key)?.probe {
            TargetProbe::Found { path, .. } => Some(path),
            _ => None,
        }
    }

    fn linked(&self, key: &str) -> Option<&LinkedFolder> {
        self.statuses.get(key)?.linked.as_ref()
    }

    fn present(&self, key: &str) -> Option<bool> {
        match &self.statuses.get(key)?.probe {
            TargetProbe::Found { .. } => Some(true),
            TargetProbe::Missing => Some(false),
            TargetProbe::Ambiguous | TargetProbe::Unreadable => None,
        }
    }

    pub(super) fn set_children(&mut self, children: Vec<FolderChild>) {
        self.by_name = FolderNames::new(children.iter().map(|c| c.name.as_str()));
        self.children = children;
    }

    pub(super) fn child(&self, name: Option<&str>) -> Option<&FolderChild> {
        let name = name?;
        if self.status != LoadStatus::Ready {
            return None;
        }
        self.by_name.find(name).and_then(|ix| self.children.get(ix))
    }

    pub(super) fn add_child(&mut self, child: FolderChild) {
        let mut children = std::mem::take(&mut self.children);
        children.retain(|c| c.name != child.name);
        children.push(child);
        children.sort_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| marklore_core::library::name_order(&a.name, &b.name))
        });
        self.set_children(children);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SubfolderInfo {
    pub(crate) status: LoadStatus,
    pub(crate) folder_path: PathBuf,
    pub(crate) index_path: Option<PathBuf>,
    pub(crate) index_scan: Option<std::sync::Arc<IndexScan>>,
    live_scan: Option<std::sync::Arc<IndexScan>>,
    pub(crate) items: Vec<FolderChild>,
    pub(super) by_name: FolderNames,
    pub(crate) seeded_tree_gen: Option<u64>,
    pub(crate) stale: bool,
}

impl SubfolderInfo {
    pub(super) fn new(folder_path: PathBuf) -> Self {
        Self {
            status: LoadStatus::Loading,
            folder_path,
            index_path: None,
            index_scan: None,
            live_scan: None,
            items: Vec::new(),
            by_name: FolderNames::unreadable(),
            seeded_tree_gen: None,
            stale: false,
        }
    }

    pub(super) fn set_items(&mut self, items: Vec<FolderChild>) {
        self.by_name = FolderNames::new(items.iter().map(|c| c.name.as_str()));
        self.items = items;
    }

    pub(super) fn child(&self, name: Option<&str>) -> Option<&FolderChild> {
        self.by_name.find(name?).and_then(|ix| self.items.get(ix))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RelocateChoice {
    pub(crate) href: String,
    pub(crate) label: String,
}

#[derive(Clone, Debug)]
pub(crate) struct RelocateMenu {
    pub(crate) entry_line: usize,
    pub(crate) doc_rev: u64,
    pub(crate) orig_href: String,
    pub(crate) choices: Vec<RelocateChoice>,
    pub(crate) selected: usize,
    pub(crate) bounds: Option<Bounds<Pixels>>,
    pub(crate) loading: bool,
    pub(crate) request_id: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct EntryRowData {
    pub(crate) ix_id: String,
    pub(crate) level: usize,
    pub(crate) line: Option<usize>,
    pub(crate) line_start: Option<usize>,
    pub(crate) entry_index: Option<usize>,
    pub(crate) href: String,
    pub(crate) title: String,
    /// A folder entry's display name (its own index heading, else its disk
    /// name) where the row shows the parent's entry text: the outline uses it.
    pub(crate) folder_name: Option<String>,
    pub(crate) written: String,
    pub(crate) rest: String,
    pub(crate) excerpt_key: Option<String>,
    pub(crate) is_folder: bool,
    pub(crate) missing: bool,
    pub(crate) ambiguous: bool,
    pub(crate) unreadable: bool,
    pub(crate) can_create_missing: bool,
    pub(crate) can_unify: bool,
    pub(crate) expandable: bool,
    pub(crate) closed: bool,
    pub(crate) default_closed: bool,
    pub(crate) fold_key: String,
    pub(crate) total_count: usize,
    pub(crate) own_folder: bool,
    pub(crate) child_path: Option<PathBuf>,
    pub(crate) child_name: Option<String>,
    pub(crate) owner_folder: PathBuf,
    pub(crate) first_top_in_run: bool,
    /// Open ancestor fold keys from level 1 down to `level - 1`, for drawing continuous guide rails.
    pub(crate) ancestor_rails: Vec<(usize, String)>,
    pub(crate) block_ix: Option<usize>,
    pub(crate) run_idx: Option<usize>,
    pub(crate) run_entry_ord: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IxRowAction {
    CreateMissing,
    RelocateMissing,
    RemoveMissing,
    UnifyUnlisted,
    AddUnlisted,
    NewPage,
    NewFolder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewEntryKind {
    Page,
    Folder,
}

impl NewEntryKind {
    /// The row the entry stands in once it is made.
    pub(super) fn row_kind(self) -> crate::indexrow::RowKind {
        match self {
            Self::Page => crate::indexrow::RowKind::Note,
            Self::Folder => crate::indexrow::RowKind::Folder,
        }
    }
}

/// What the rows of an index page are laid out for, read once for each drawing of the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct IndexLayout {
    pub(crate) excerpt_mode: crate::settings::IndexExcerptMode,
    pub(crate) note_px: f32,
    pub(crate) nav_size: f32,
    pub(crate) ui: crate::shell_style::UiScale,
    pub(crate) col_w: f32,
}

#[cfg(all(test, feature = "shot"))]
thread_local! {
    /// How often this thread read the layout from the settings.
    static LAYOUT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl IndexLayout {
    fn read(note_px: f32) -> Self {
        #[cfg(all(test, feature = "shot"))]
        LAYOUT_READS.with(|n| n.set(n.get() + 1));
        crate::settings::with_current(|s| {
            let ui = crate::shell_style::ui_scale_for(s.ui_size);
            Self {
                excerpt_mode: s.index_excerpt,
                note_px,
                nav_size: ui.sm.size,
                ui,
                col_w: s.column_width_px(note_px),
            }
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) enum IndexSlot {
    Loading,
    Empty(&'static str),
    Prose {
        block_ix: usize,
        space_above: f32,
    },
    RunHeader {
        run_idx: usize,
        count: usize,
        expandable: bool,
        any_open: bool,
        show_add: bool,
        block_ix: Option<usize>,
    },
    Entry(Box<EntryRowData>),
    Body {
        block_ix: Option<usize>,
        level: usize,
        text: String,
    },
    NewPageRow {
        level: usize,
        ancestor_rails: Vec<(usize, String)>,
        block_ix: Option<usize>,
    },
    RunFooter {
        run_idx: usize,
        is_edit: bool,
        block_ix: Option<usize>,
    },
    UnlistedHeader {
        count: usize,
        open: bool,
    },
    UnlistedItem {
        child: FolderChild,
        display: String,
        can_unify: bool,
    },
}

impl IndexSlot {
    pub(crate) fn block_ix(&self) -> Option<usize> {
        match self {
            Self::Prose { block_ix, .. } => Some(*block_ix),
            Self::Body { block_ix, .. }
            | Self::RunHeader { block_ix, .. }
            | Self::RunFooter { block_ix, .. }
            | Self::NewPageRow { block_ix, .. } => *block_ix,
            Self::Entry(r) => r.block_ix,
            _ => None,
        }
    }
}

/// What handing in the title being typed came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TitleHandIn {
    /// Written into the page's text.
    Written,
    /// Nothing new was typed.
    Nothing,
    /// A note/folder rename is queued or awaiting confirmation; the field stays open.
    Queued,
    /// It cannot be written now: the field stays open with the words.
    Held,
}

/// The state of an unfinished index title in an editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnfinishedTitle {
    /// A note/folder rename is already queued or waiting for its link confirmation.
    Renaming,
    /// Handing it in will queue a note/folder rename.
    WillRename,
    /// Cannot be written right now; carries the reason.
    Held(&'static str),
    /// Can be written into the index page as a label edit.
    Label,
}

pub(crate) struct NewPageState {
    pub(crate) kind: NewEntryKind,
    pub(crate) run_idx: usize,
    pub(crate) parent_ix_id: Option<String>,
    pub(crate) parent_entry_index: Option<usize>,
    pub(crate) input: Entity<FindInput>,
    /// Submitted: its create waits in the tree write queue.
    pub(crate) queued: bool,
    pub(crate) _left_subs: [Subscription; 2],
}

#[derive(Clone, Debug)]
pub(crate) enum IxDragSource {
    Entry {
        ix_id: String,
        entry_index: usize,
        line: usize,
        href: String,
        doc_rev: u64,
    },
    Unlisted {
        child: FolderChild,
        display: String,
        doc_rev: u64,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct PaintedRowBound {
    pub(crate) entry_index: usize,
    pub(crate) line: usize,
    pub(crate) href: String,
    pub(crate) bounds: Bounds<Pixels>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IxDropTarget {
    pub(crate) ix_id: String,
    pub(crate) entry_index: usize,
    pub(crate) place: IndexPlace,
}

#[derive(Clone, Debug)]
pub(crate) struct IxDragState {
    pub(crate) source: IxDragSource,
    pub(crate) start_pos: Point<Pixels>,
    pub(crate) active: bool,
    pub(crate) drop: Option<IxDropTarget>,
}

#[derive(Clone, Debug)]
pub(crate) struct PendingIndexRename {
    pub(crate) move_id: u64,
    pub(crate) doc_rev: u64,
    pub(crate) text: String,
    pub(crate) line: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct JustUndidIndexRename {
    pub(crate) doc_rev: u64,
    pub(crate) text: String,
}

#[derive(Clone, Debug)]
pub(super) struct ClickedRowTarget {
    pub(super) ix_id: String,
    pub(super) entry_index: usize,
    pub(super) line: usize,
    pub(super) line_start: Option<usize>,
    pub(super) href: String,
    pub(super) doc_rev: u64,
}

#[derive(Clone, Debug)]
pub(super) struct NewPageParent {
    pub(super) row: ClickedRowTarget,
    pub(super) fold_key: String,
    pub(super) default_closed: bool,
    pub(super) child_path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum IndexOp {
    Indent,
    Outdent,
    Shift(isize),
    Remove,
}

#[derive(Clone, Debug)]
pub(crate) struct ExcerptRequest {
    pub(super) excerpt_key: String,
    pub(super) path: PathBuf,
    pub(super) title: String,
}

#[cfg(feature = "shot")]
#[derive(Default)]
pub(crate) struct IndexShotBounds {
    pub(crate) rows: HashMap<String, Bounds<Pixels>>,
    pub(crate) twisties: HashMap<String, Bounds<Pixels>>,
    pub(crate) rails: HashMap<String, Bounds<Pixels>>,
    /// Icon buttons by `<kind>:<target>`; the run header's new page / new folder buttons
    /// are `run-add:<run>` / `run-add-folder:<run>`.
    pub(crate) actions: HashMap<String, Bounds<Pixels>>,
    pub(crate) run_headers: HashMap<usize, Bounds<Pixels>>,
    pub(crate) run_footers: HashMap<usize, Bounds<Pixels>>,
    pub(crate) unlisted_toggle: Option<Bounds<Pixels>>,
    pub(crate) unlisted_rows: HashMap<String, Bounds<Pixels>>,
    pub(crate) prose: HashMap<usize, Bounds<Pixels>>,
    pub(crate) comments: HashMap<usize, Bounds<Pixels>>,
    pub(crate) loading: Vec<Bounds<Pixels>>,
    pub(crate) create_index_cta: Option<Bounds<Pixels>>,
}

pub(crate) struct IndexViewState {
    pub(crate) generated_folder: Option<PathBuf>,
    pub(crate) doc_rev: u64,
    pub(crate) mode_is_edit: bool,
    pub(crate) scan: Arc<IndexScan>,
    pub(crate) folder: Option<FolderInfo>,
    pub(crate) subfolders: HashMap<String, SubfolderInfo>,
    pub(crate) sub_version: u64,
    pub(crate) slots: Vec<IndexSlot>,
    pub(crate) hierarchy: crate::indexrow::HierarchyList,
    pub(crate) block_to_first_item: Vec<usize>,
    pub(crate) item_to_block: Vec<Option<usize>>,
    pub(crate) doc_block_count: usize,
    pub(crate) index_runs_sig: u64,
    pub(crate) last_raw_open_block: Option<usize>,
    pub(crate) last_details_sig: u64,
    pub(crate) slots_rev: u64,
    pub(crate) outline_slots_rev: u64,
    pub(crate) list_rev: u64,
    pub(crate) list_gen: u64,
    pub(crate) list_initialized: bool,
    /// The layout the page is drawn with.
    pub(crate) layout: Option<IndexLayout>,
    /// The layout the list's row heights were made for.
    pub(crate) list_layout: Option<IndexLayout>,
    pub(crate) last_fold_rev: (u64, bool),
    pub(crate) last_lib_change_seq: u64,
    pub(crate) tray_open: bool,
    pub(crate) focused_ix_id: Option<String>,
    pub(crate) focused_action: Option<usize>,
    pub(crate) hover: Rc<RefCell<hover::IndexHoverState>>,
    pub(crate) guides: Rc<RowGuides>,
    pub(crate) relocate: Option<RelocateMenu>,
    pub(crate) relocate_seq: u64,
    pub(crate) relocate_task: Option<Task<()>>,
    pub(crate) focus_line_after: Option<usize>,
    pub(crate) new_page: Option<NewPageState>,
    pub(crate) last_edit_delta: Option<(u64, u64, index_list::TextChange)>,
    pub(crate) pending_rename: Option<PendingIndexRename>,
    pub(crate) just_undid_rename: Option<JustUndidIndexRename>,
    pub(crate) drag: Option<IxDragState>,
    /// The index's own rows that can be edited, by row id.
    pub(crate) row_bounds: HitMap<HashMap<String, PaintedRowBound>>,
    pub(crate) folder_task: Option<Task<()>>,
    pub(crate) prep_gen: u64,
    /// Entries created, deleted or renamed elsewhere while a cold snapshot
    /// is prepared, lowercased: the statuses it seeded that checked one of
    /// them are checked again when it lands (None: too many to keep, all
    /// are).
    pub(crate) prep_changes: Option<Vec<String>>,
    pub(crate) excerpt_queue: VecDeque<ExcerptRequest>,
    pub(crate) excerpt_task: Option<Task<()>>,
    pub(crate) excerpt_gen: u64,
    pub(crate) excerpt_in_flight_stale: HashSet<String>,
    pub(crate) status_queue: VecDeque<(String, PathBuf, bool)>,
    pub(crate) status_task: Option<Task<()>>,
    pub(crate) status_gen: u64,
    pub(crate) sub_tasks: HashMap<String, Task<()>>,
    pub(crate) too_large_sig: Option<(String, usize)>,
    pub(crate) fold_clips: HashMap<crate::motion::FoldKey, Vec<IndexSlot>>,
    /// Rows of motions cut short, until the rebuilt list holds them again.
    pub(crate) finished_clips: HashMap<crate::motion::FoldKey, Vec<IndexSlot>>,
    /// Groups (or the unlisted tray) whose unfold motion starts once their
    /// rows are built: one for a click, a level for the outline's unfold.
    pub(crate) pending_expand_folds: Vec<String>,
    /// The heading block a level of section folds keeps the view on; its
    /// row is known once the list is rebuilt.
    pub(crate) section_fold_anchor: Option<usize>,
    /// The group (fold key) a level of group folds keeps the view on; its
    /// row is known once the list is rebuilt (#T355).
    pub(crate) group_fold_anchor: Option<String>,
    /// The last input was the keyboard when the slots were last rendered
    /// (`focus::visible`), so the focus rings of rows and buttons show.
    pub(crate) kb_focus: Cell<bool>,
    #[cfg(feature = "shot")]
    pub(crate) shot_bounds: Rc<RefCell<IndexShotBounds>>,
}

impl IndexViewState {
    pub(crate) fn new() -> Self {
        Self::with_generated(None)
    }

    pub(crate) fn new_generated(folder_path: PathBuf) -> Self {
        Self::with_generated(Some(folder_path))
    }

    fn with_generated(generated_folder: Option<PathBuf>) -> Self {
        Self {
            generated_folder,
            doc_rev: 0,
            mode_is_edit: false,
            scan: Arc::new(index_list::scan_index("")),
            folder: None,
            subfolders: HashMap::new(),
            sub_version: 0,
            slots: Vec::new(),
            hierarchy: crate::indexrow::HierarchyList::default(),
            block_to_first_item: Vec::new(),
            item_to_block: Vec::new(),
            doc_block_count: 0,
            index_runs_sig: 0,
            last_raw_open_block: None,
            last_details_sig: 0,
            slots_rev: 0,
            outline_slots_rev: u64::MAX,
            list_rev: u64::MAX,
            list_gen: 0,
            list_initialized: false,
            layout: None,
            list_layout: None,
            last_fold_rev: (u64::MAX, false),
            last_lib_change_seq: 0,
            tray_open: false,
            focused_ix_id: None,
            focused_action: None,
            hover: Rc::new(RefCell::new(hover::IndexHoverState::default())),
            guides: Rc::default(),
            relocate: None,
            relocate_seq: 0,
            relocate_task: None,
            focus_line_after: None,
            new_page: None,
            last_edit_delta: None,
            pending_rename: None,
            just_undid_rename: None,
            drag: None,
            row_bounds: HitMap::default(),
            folder_task: None,
            prep_gen: 0,
            prep_changes: Some(Vec::new()),
            excerpt_queue: VecDeque::new(),
            excerpt_task: None,
            excerpt_gen: 0,
            excerpt_in_flight_stale: HashSet::new(),
            status_queue: VecDeque::new(),
            status_task: None,
            status_gen: 0,
            sub_tasks: HashMap::new(),
            too_large_sig: None,
            fold_clips: HashMap::new(),
            finished_clips: HashMap::new(),
            pending_expand_folds: Vec::new(),
            section_fold_anchor: None,
            group_fold_anchor: None,
            kb_focus: Cell::new(false),
            #[cfg(feature = "shot")]
            shot_bounds: Rc::new(RefCell::new(IndexShotBounds::default())),
        }
    }

    pub(crate) fn mark_dirty(&mut self) {
        self.slots_rev = self.slots_rev.wrapping_add(1);
    }

    /// Changes when the slots do, and their painted places are out of date.
    fn geometry_sig(&self) -> (u64, u64, usize) {
        let rev = self.slots_rev.wrapping_mul(31).wrapping_add(self.status_gen);
        (self.doc_rev, rev, self.slots.len())
    }

    pub(crate) fn clear_rejected_cold_prep(&mut self, req_prep_gen: u64) -> bool {
        if self.prep_gen != req_prep_gen {
            return false;
        }
        self.folder_task = None;
        let was_unpresented_loading = self
            .folder
            .as_ref()
            .is_some_and(|f| f.status == LoadStatus::Loading && !f.has_presented);
        if was_unpresented_loading {
            self.folder = None;
            self.mark_dirty();
        }
        was_unpresented_loading
    }

    pub(crate) fn close_relocate(&mut self) -> bool {
        self.relocate_task = None;
        self.relocate.take().is_some()
    }

    pub(crate) fn on_document_replaced(&mut self) {
        self.close_relocate();
        self.last_edit_delta = None;
        self.pending_rename = None;
        self.just_undid_rename = None;
        // The rows on hand are the old document's: a scroll position to
        // restore waits for the new ones.
        self.mark_dirty();
    }

    pub(crate) fn invalidate_folder(&mut self) {
        self.prep_gen = self.prep_gen.wrapping_add(1);
        self.folder_task = None;
        if let Some(f) = &mut self.folder {
            f.status = LoadStatus::Idle;
            f.stale = false;
            f.asked.clear();
            f.excerpts.clear();
            f.statuses.clear();
            f.status_targets.clear();
            f.checking.clear();
            f.version += 1;
        }
        self.excerpt_queue.clear();
        self.excerpt_task = None;
        self.excerpt_gen = self.excerpt_gen.wrapping_add(1);
        self.excerpt_in_flight_stale.clear();
        self.status_queue.clear();
        self.status_task = None;
        self.status_gen = self.status_gen.wrapping_add(1);
        self.subfolders.clear();
        self.sub_tasks.clear();
        self.sub_version += 1;
        self.too_large_sig = None;
        self.mark_dirty();
    }

    pub(crate) fn invalidate_if_tree_cache_stale(
        &mut self,
        folder: &Path,
        new_gen: Option<u64>,
    ) -> bool {
        let folder_low = path_lower(folder);
        let mut touched = false;
        if let Some(info) = &mut self.folder {
            if path_lower(&info.folder_path) == folder_low
                && info
                    .seeded_tree_gen
                    .is_some_and(|seeded_gen| new_gen != Some(seeded_gen))
            {
                info.stale = true;
                info.excerpts.clear();
                info.asked.clear();
                info.statuses.clear();
                info.checking.clear();
                info.version += 1;
                self.excerpt_queue.clear();
                self.excerpt_task = None;
                self.excerpt_gen = self.excerpt_gen.wrapping_add(1);
                self.excerpt_in_flight_stale.clear();
                self.status_queue.clear();
                self.status_task = None;
                self.status_gen = self.status_gen.wrapping_add(1);
                touched = true;
            }
        }
        let mut stale_sub_lowers: Vec<String> = Vec::new();
        for sub in self.subfolders.values_mut() {
            let sub_path = &sub.folder_path;
            if path_lower(sub_path) == folder_low
                && sub
                    .seeded_tree_gen
                    .is_some_and(|seeded_gen| new_gen != Some(seeded_gen))
            {
                sub.stale = true;
                self.sub_version += 1;
                stale_sub_lowers.push(path_lower(sub_path));
                touched = true;
            }
        }
        if !stale_sub_lowers.is_empty() {
            if let Some(info) = &mut self.folder {
                for c in &mut info.children {
                    if c.directory && stale_sub_lowers.contains(&path_lower(&c.path)) {
                        c.page_count = None;
                    }
                }
                info.excerpts
                    .retain(|k, _| !stale_sub_lowers.iter().any(|s| is_same_or_under(k, s)));
                info.asked
                    .retain(|k| !stale_sub_lowers.iter().any(|s| is_same_or_under(k, s)));
                info.version += 1;
            }
            self.excerpt_queue
                .retain(|req| !stale_sub_lowers.iter().any(|s| is_same_or_under(&req.excerpt_key, s)));
        }
        if touched {
            self.mark_dirty();
        }
        touched
    }

    /// Entries created, deleted or renamed by other programs, anywhere: the
    /// links whose status checked one of them, or a path under one, are
    /// checked again (#T349), and only those (#T358): the other checks under
    /// way go on. Their marks stay until the new check lands. While a cold
    /// snapshot is prepared, the changes are kept for it.
    pub(crate) fn recheck_link_targets(&mut self, changed: &[PathBuf]) -> bool {
        let Some(f) = &mut self.folder else { return false };
        if changed.is_empty() {
            return false;
        }
        let lowers: Vec<String> = changed.iter().map(|p| path_lower(p)).collect();
        if f.status == LoadStatus::Loading
            && let Some(kept) = &mut self.prep_changes
        {
            kept.extend(lowers.iter().cloned());
            if kept.len() > PREP_CHANGES_MAX {
                self.prep_changes = None;
            }
        }
        let stale = stale_status_keys(f, Some(&lowers));
        if stale.is_empty() {
            return false;
        }
        // A check queued and not started yet looks after the change; one
        // under way may have looked before it, and is asked for again.
        let queued: HashSet<&str> = self.status_queue.iter().map(|(k, ..)| k.as_str()).collect();
        for key in stale.iter().filter(|k| !queued.contains(k.as_str())) {
            f.checking.remove(key);
        }
        f.version += 1;
        self.mark_dirty();
        true
    }

    /// A cold snapshot prepared off the UI thread landed: the statuses it
    /// seeded that checked an entry changed meanwhile are checked again
    /// (review folders6 #1). Their marks stay until the new check lands.
    pub(crate) fn revalidate_prepared_statuses(&mut self, info: &mut FolderInfo) {
        let kept = self.prep_changes.replace(Vec::new());
        if kept.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        for key in stale_status_keys(info, kept.as_deref()) {
            info.checking.remove(&key);
        }
    }

    pub(crate) fn apply_library_changes(
        &mut self,
        self_file: &Path,
        changes: &[LibraryChange],
    ) -> bool {
        let self_lower = path_lower(self_file);
        let mut touched = false;
        for change in changes {
            match change {
                LibraryChange::All => {
                    if let Some(f) = &mut self.folder {
                        f.stale = true;
                        f.excerpts.clear();
                        f.asked.clear();
                        f.statuses.clear();
                        f.checking.clear();
                        f.version += 1;
                    }
                    self.excerpt_queue.clear();
                    self.excerpt_task = None;
                    self.excerpt_gen = self.excerpt_gen.wrapping_add(1);
                    self.excerpt_in_flight_stale.clear();
                    self.status_queue.clear();
                    self.status_task = None;
                    self.status_gen = self.status_gen.wrapping_add(1);
                    for sub in self.subfolders.values_mut() {
                        sub.stale = true;
                    }
                    self.sub_version += 1;
                    self.too_large_sig = None;
                    touched = true;
                }
                LibraryChange::Folders(dirs) => {
                    let dir_lowers: Vec<String> = dirs.iter().map(|d| path_lower(d)).collect();
                    let mut root_touched = false;
                    if let Some(f) = &mut self.folder {
                        let f_low = path_lower(&f.folder_path);
                        if dir_lowers.iter().any(|d| d == &f_low) {
                            f.stale = true;
                            f.statuses.clear();
                            f.checking.clear();
                            f.version += 1;
                            root_touched = true;
                        } else if dir_lowers.iter().any(|d| is_same_or_under(d, &f_low)) {
                            // Also when no child is listed yet: a cold snapshot being
                            // prepared may hold the descendant's listing from before.
                            f.stale = true;
                            f.statuses.clear();
                            f.checking.clear();
                            for c in &mut f.children {
                                if c.directory {
                                    let c_low = path_lower(&c.path);
                                    if dir_lowers
                                        .iter()
                                        .any(|d| is_same_or_under(d, &c_low) || is_same_or_under(&c_low, d))
                                    {
                                        c.page_count = None;
                                    }
                                }
                            }
                            f.version += 1;
                            root_touched = true;
                        }
                    }
                    if root_touched {
                        touched = true;
                        self.status_queue.clear();
                        self.status_task = None;
                        self.status_gen = self.status_gen.wrapping_add(1);
                    }
                    for sub in self.subfolders.values_mut() {
                        let s_low = path_lower(&sub.folder_path);
                        if dir_lowers
                            .iter()
                            .any(|d| is_same_or_under(&s_low, d) || is_same_or_under(d, &s_low))
                        {
                            for item in &mut sub.items {
                                if item.directory {
                                    let i_low = path_lower(&item.path);
                                    if dir_lowers.iter().any(|d| is_same_or_under(d, &i_low)) {
                                        item.page_count = None;
                                    }
                                }
                            }
                            sub.stale = true;
                            self.sub_version += 1;
                            touched = true;
                        }
                    }
                }
                LibraryChange::Notes(paths) => {
                    // A folder linked deeper than a direct child shows its index's heading and count.
                    let is_index = |p: &&PathBuf| {
                        p.file_name().and_then(|n| n.to_str()).is_some_and(marklore_core::treeops::is_index_name)
                    };
                    let indexes: Vec<PathBuf> = paths.iter().filter(is_index).cloned().collect();
                    touched |= self.recheck_link_targets(&indexes);
                    for p in paths {
                        let p_low = path_lower(p);
                        if p_low == self_lower {
                            continue;
                        }
                        let mut keys = vec![p_low.clone()];
                        let parent_low = p.parent().map(path_lower);
                        let in_own = self.folder.as_ref().is_some_and(|f| {
                            parent_low
                                .as_deref()
                                .is_some_and(|par| par == path_lower(&f.folder_path))
                        });
                        if in_own {
                            if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                                keys.push(format!("own:{}", fname.to_lowercase()));
                            }
                            if let Some(f) = &mut self.folder {
                                f.stale = true;
                                f.version += 1;
                                touched = true;
                            }
                        } else if let Some(par) = parent_low.as_deref() {
                            if let Some(f) = &mut self.folder {
                                let mut cleared_child_count = false;
                                for c in &mut f.children {
                                    if c.directory && path_lower(&c.path) == par {
                                        c.page_count = None;
                                        cleared_child_count = true;
                                    }
                                }
                                if cleared_child_count {
                                    f.stale = true;
                                    f.version += 1;
                                    touched = true;
                                }
                            }
                        }
                        for key in &keys {
                            self.excerpt_queue.retain(|req| &req.excerpt_key != key);
                            if self.excerpt_task.is_some() {
                                self.excerpt_in_flight_stale.insert(key.clone());
                            }
                            if let Some(f) = &mut self.folder {
                                if f.remove_excerpt_key(key) {
                                    f.version += 1;
                                    touched = true;
                                }
                            }
                        }
                        for sub in self.subfolders.values_mut() {
                            let s_low = path_lower(&sub.folder_path);
                            if parent_low.as_deref().is_some_and(|par| par == s_low) {
                                sub.stale = true;
                                self.sub_version += 1;
                                touched = true;
                            } else if let Some(par) = parent_low.as_deref() {
                                for item in &mut sub.items {
                                    if item.directory && path_lower(&item.path) == par {
                                        item.page_count = None;
                                        sub.stale = true;
                                        self.sub_version += 1;
                                        touched = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if touched {
            self.mark_dirty();
        }
        touched
    }
}

pub(crate) fn settle_fold_motions(ed: &mut Editor, settled: &[crate::motion::FoldKey]) {
    let Some(ix) = &mut ed.index_view else { return };
    let mut changed = false;
    for k in settled {
        if matches!(
            k,
            crate::motion::FoldKey::IndexGroup(_)
                | crate::motion::FoldKey::IndexUnlisted
                | crate::motion::FoldKey::Section(_)
        ) && ix.fold_clips.remove(k).is_some()
        {
            changed = true;
        }
    }
    if changed {
        ix.mark_dirty();
    }
}

pub(crate) fn clear_fold_motions(ed: &mut Editor) {
    if let Some(ix) = &mut ed.index_view {
        ix.section_fold_anchor = None;
        ix.group_fold_anchor = None;
        if !ix.fold_clips.is_empty() || !ix.pending_expand_folds.is_empty() {
            ix.finished_clips = std::mem::take(&mut ix.fold_clips);
            ix.pending_expand_folds.clear();
            ix.mark_dirty();
        }
    }
}

/// Changes kept while a cold snapshot is prepared, at most this many.
const PREP_CHANGES_MAX: usize = 1024;

/// The status keys of `info` whose check looked at one of `changed`
/// (lowercased), or under one (None: every key checked).
fn stale_status_keys(info: &FolderInfo, changed: Option<&[String]>) -> Vec<String> {
    info.status_targets
        .iter()
        .filter(|(_, (t, _, _, _))| changed.is_none_or(|c| c.iter().any(|c| is_same_or_under(t, c))))
        .map(|(k, _)| k.clone())
        .collect()
}

pub(super) fn is_same_or_under(path_low: &str, dir_low: &str) -> bool {
    path_low == dir_low
        || path_low
            .strip_prefix(dir_low)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn path_lower(p: &Path) -> String {
    crate::ai_settings::plain(p)
        .replace('\\', "/")
        .to_lowercase()
}

pub(super) fn fold_key_for(name: Option<&str>, href: &str, title: &str, scope: &str) -> String {
    let tail = name
        .filter(|s| !s.is_empty())
        .or_else(|| (!href.is_empty()).then_some(href))
        .unwrap_or(title)
        .to_lowercase();
    if scope.is_empty() {
        format!("ix:{tail}")
    } else {
        format!("ix:{}/{tail}", scope.to_lowercase())
    }
}

pub(super) fn is_entry_closed(folded: &HashSet<String>, f_key: &str, default_closed: bool) -> bool {
    if folded.contains(f_key) {
        return true;
    }
    if folded.contains(&format!("+{f_key}")) {
        return false;
    }
    default_closed
}

pub(super) fn set_entry_closed(
    folded: &mut HashSet<String>,
    f_key: &str,
    default_closed: bool,
    closed: bool,
) {
    folded.remove(f_key);
    folded.remove(&format!("+{f_key}"));
    if closed != default_closed {
        if closed {
            folded.insert(f_key.to_string());
        } else {
            folded.insert(format!("+{f_key}"));
        }
    }
}

pub(super) fn resolve_relative_target(folder: &Path, target: &LinkTarget) -> Option<PathBuf> {
    let has_non_cur_segment = target.path.split(std::path::is_separator).any(|p| !p.is_empty() && p != ".");
    if target.place != Place::Relative || !has_non_cur_segment {
        return None;
    }
    target.file(&folder.join(treeops::starter_index_name_for(None)))
}

pub(super) fn resolve_relative_local_path(folder: &Path, href: &str) -> Option<PathBuf> {
    resolve_relative_target(folder, &LinkTarget::written(href))
}

pub(crate) fn entry_default_closed(
    root_entry_count: usize,
    level: usize,
    nested: bool,
    is_folder: bool,
) -> bool {
    if is_folder || root_entry_count > AUTO_COLLAPSE_THRESHOLD {
        true
    } else {
        level >= 2 || nested
    }
}


pub(super) fn path_component_eq(a: &std::path::Component<'_>, b: &std::path::Component<'_>) -> bool {
    use std::path::Component;
    match (a, b) {
        (Component::Prefix(pa), Component::Prefix(pb)) => {
            let sa = pa.as_os_str().to_string_lossy().replace('\\', "/");
            let sb = pb.as_os_str().to_string_lossy().replace('\\', "/");
            #[cfg(windows)]
            {
                sa.eq_ignore_ascii_case(&sb)
            }
            #[cfg(not(windows))]
            {
                sa == sb
            }
        }
        (Component::RootDir, Component::RootDir)
        | (Component::CurDir, Component::CurDir)
        | (Component::ParentDir, Component::ParentDir) => true,
        (Component::Normal(na), Component::Normal(nb)) => {
            #[cfg(windows)]
            {
                na.eq_ignore_ascii_case(nb)
            }
            #[cfg(not(windows))]
            {
                na == nb
            }
        }
        _ => false,
    }
}

pub(super) fn strip_library_prefix(root: &Path, path: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Some(rel.to_path_buf());
    }
    let root_plain = marklore_core::paths::strip_verbatim_path(root);
    let path_plain = marklore_core::paths::strip_verbatim_path(path);
    let mut root_comps = root_plain.components();
    let mut path_comps = path_plain.components();
    loop {
        match (root_comps.next(), path_comps.next()) {
            (None, None) => return Some(PathBuf::new()),
            (None, Some(first_rel)) => {
                let mut rel = PathBuf::from(first_rel.as_os_str());
                for p in path_comps {
                    rel.push(p.as_os_str());
                }
                return Some(rel);
            }
            (Some(_), None) => return None,
            (Some(rc), Some(pc)) => {
                if !path_component_eq(&rc, &pc) {
                    return None;
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EntryMatchState {
    Present,
    Missing,
    Ambiguous,
    Unreadable,
}

pub(super) struct MatchedEntry<'a> {
    pub(super) child: Option<&'a FolderChild>,
    pub(super) state: EntryMatchState,
    pub(super) is_folder: bool,
}

/// One match for the preload walk and the drawn row, including whether the
/// containing folder has actually been listed.
fn match_entry<'a>(
    entry: &index_list::IndexListEntry,
    key: &str,
    info: Option<&'a FolderInfo>,
    sub: Option<&'a SubfolderInfo>,
    nested: bool,
) -> MatchedEntry<'a> {
    let listing = if nested {
        sub.filter(|s| s.status == LoadStatus::Ready).map(|s| (&s.by_name, s.items.as_slice()))
    } else {
        info.filter(|f| f.status == LoadStatus::Ready).map(|f| (&f.by_name, f.children.as_slice()))
    };
    let direct = listing.zip(entry.name.as_deref()).map(|((names, items), n)| {
        names.resolve(n).map(|ix| &items[ix])
    });
    let child = direct.as_ref().and_then(|m| match m {
        index_list::FolderMatch::One(c) => Some(*c),
        _ => None,
    });
    let ambiguous = matches!(direct, Some(index_list::FolderMatch::Ambiguous))
        || info.and_then(|f| f.statuses.get(key)).is_some_and(|o| o.probe == TargetProbe::Ambiguous);
    let unreadable = matches!(direct, Some(index_list::FolderMatch::Unreadable))
        || info.and_then(|f| f.statuses.get(key)).is_some_and(|o| o.probe == TargetProbe::Unreadable);
    let checked_missing = info.and_then(|f| f.present(key)) == Some(false);
    let missing = entry.address.target.place == Place::Relative && !ambiguous && !unreadable && (
        if explicit_folder_index_name(&entry.href).is_some() {
            checked_missing || (listing.is_some() && entry.name.is_some() && child.is_none())
        } else if let Some(name) = &entry.name {
            listing.is_some() && child.is_none() && !index_list::is_attachment(name)
        } else {
            listing.is_some() && checked_missing
        }
    );
    let is_folder = index_list::folder_entry(&entry.href, |_| child.is_some_and(|c| c.directory));
    let state = if ambiguous {
        EntryMatchState::Ambiguous
    } else if unreadable {
        EntryMatchState::Unreadable
    } else if missing {
        EntryMatchState::Missing
    } else {
        EntryMatchState::Present
    };
    MatchedEntry { child, state, is_folder }
}

/// Four-way result of probing an index-page link target on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TargetProbe {
    Found { path: PathBuf, is_dir: bool },
    Ambiguous,
    Unreadable,
    Missing,
}

/// Evaluates an index-page link target on disk using `folders`, keeping
/// `Ambiguous` and `Unreadable` distinct from `Missing`.
pub(crate) fn probe_index_link_target_in(
    folders: &mut treeops::Listings,
    library_root: Option<&Path>,
    path: &Path,
    file_only: bool,
) -> TargetProbe {
    probe_index_link_target_with(folders, library_root, path, file_only, false)
}

pub(crate) fn probe_index_link_target_with(
    folders: &mut treeops::Listings,
    library_root: Option<&Path>,
    path: &Path,
    file_only: bool,
    allow_fast: bool,
) -> TargetProbe {
    match marklore_core::library::resolve_path_on_disk_with(folders, library_root, path, allow_fast) {
        index_list::FolderMatch::Ambiguous => TargetProbe::Ambiguous,
        index_list::FolderMatch::Unreadable => TargetProbe::Unreadable,
        index_list::FolderMatch::None => TargetProbe::Missing,
        index_list::FolderMatch::One(valid) => match fs::symlink_metadata(&valid) {
            Ok(m) if !marklore_core::library::link(&m) && (!file_only || m.is_file()) => {
                TargetProbe::Found { path: valid, is_dir: m.is_dir() }
            }
            _ => TargetProbe::Missing,
        },
    }
}

pub(super) fn resolve_library_path_in(
    folders: &mut treeops::Listings,
    library_root: Option<&Path>,
    path: &Path,
) -> index_list::FolderMatch<PathBuf> {
    marklore_core::library::resolve_path_on_disk_in(folders, library_root, path)
}

#[cfg(test)]
pub(super) fn resolve_library_path(library_root: Option<&Path>, path: &Path) -> Option<PathBuf> {
    resolve_library_path_in(&mut treeops::Listings::default(), library_root, path).one()
}

pub(super) fn is_single_normal_component(name: &std::ffi::OsStr) -> bool {
    let mut comps = Path::new(name).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(seg)), None) if seg == name
    )
}

pub(super) fn resolve_child_in_library_in(
    folders: &mut treeops::Listings,
    library_root: Option<&Path>,
    parent_dir: &Path,
    child_name: impl AsRef<std::ffi::OsStr>,
) -> index_list::FolderMatch<PathBuf> {
    let child_name = child_name.as_ref();
    if !is_single_normal_component(child_name) {
        return index_list::FolderMatch::None;
    }
    resolve_library_path_in(folders, library_root, &parent_dir.join(child_name))
}

#[cfg(test)]
pub(super) fn resolve_child_in_library(
    library_root: Option<&Path>,
    parent_dir: &Path,
    child_name: impl AsRef<std::ffi::OsStr>,
) -> Option<PathBuf> {
    resolve_child_in_library_in(&mut treeops::Listings::default(), library_root, parent_dir, child_name).one()
}


pub(crate) fn normalize_legacy_generated_folds(entries: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let (plus, rest) = match entry.strip_prefix('+') {
            Some(r) => ("+", r),
            None => ("", entry.as_str()),
        };
        if rest.starts_with("ix:") {
            out.push(entry.clone());
        } else if let Some(path) = rest.strip_prefix("folder:") {
            let trimmed = path.trim_end_matches(['/', '\\']);
            if let Some(seg) = trimmed.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()) {
                out.push(format!("{plus}ix:{}", seg.to_lowercase()));
            }
        }
    }
    out
}

pub(crate) fn index_slots_ready(ix: &IndexViewState) -> bool {
    ix.list_initialized
        && ix.slots_rev == ix.list_rev
        && ix.folder.as_ref().is_some_and(|f| f.has_presented || f.status != LoadStatus::Loading)
        && !ix.slots.iter().any(|s| matches!(s, IndexSlot::Loading))
}

pub(super) fn index_runs_sig(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (bi, entry) in doc.blocks.iter().enumerate() {
        if let Block::Raw {
            kind: RawKind::IndexRun,
            source,
            ..
        } = &entry.block
        {
            bi.hash(&mut h);
            source.hash(&mut h);
        }
    }
    h.finish()
}

fn details_state_sig(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    fn hash_block(b: &Block, h: &mut std::collections::hash_map::DefaultHasher) {
        if let Block::Details { fold, children } = b {
            fold.folded.hash(h);
            for child in children {
                hash_block(child, h);
            }
        }
    }
    for (bi, entry) in doc.blocks.iter().enumerate() {
        if matches!(&entry.block, Block::Details { .. }) {
            bi.hash(&mut h);
            hash_block(&entry.block, &mut h);
        }
    }
    h.finish()
}

impl Editor {
    pub(crate) fn open_checked_doc(file: &Path, text: &str) -> (Document, Option<crate::diffview::Offsets>, bool) {
        if !crate::diffview::is_diff(file) && is_index_file(file) {
            let (d, ok) = Self::open_doc_checked_for_file(file, text);
            (d, None, ok)
        } else {
            crate::diffview::reader_checked(text, crate::diffview::is_diff(file))
        }
    }

    pub(crate) fn open_reader_doc(&self, text: &str) -> (Document, Option<crate::diffview::Offsets>) {
        if !self.is_diff() && is_index_file(&self.file) {
            (Self::open_doc_for_file(&self.file, text), None)
        } else {
            crate::diffview::reader(text, self.is_diff())
        }
    }

    pub(crate) fn finish_edited_doc(&mut self, lo: usize, old_hi: usize, new_hi: usize, cx: &mut Context<Self>) {
        self.blocks_edited(lo, old_hi, new_hi);
        self.settle();
        self.on_find_doc_edited(cx);
        self.request_reveal();
        cx.notify();
    }

    /// Blocks `lo..old_hi` of the note became `lo..new_hi`: the list, the
    /// outline and what is kept by a block's place follow.
    pub(crate) fn blocks_edited(&mut self, lo: usize, old_hi: usize, new_hi: usize) {
        let refs_changed = self.undo.sync_span(&self.doc, lo, old_hi, new_hi, self.doc_rev());
        self.note_outline_touch(lo, old_hi, new_hi);
        self.sync_list_after_doc_edit(lo, old_hi, new_hi);
        if refs_changed && !self.is_index_view() {
            self.note_heights_all();
        }
    }

    pub(crate) fn find_match_list_item(&self, block: usize, slot: Option<usize>) -> Option<usize> {
        match slot {
            Some(s) if self.is_index_view() => self.index_find_list_item(block, s),
            _ => self.block_to_list_item(block),
        }
    }

    pub(crate) fn open_doc_for_file(file: &Path, text: &str) -> Document {
        if is_index_file(file) {
            Document::open_index(text)
        } else {
            Document::open(text)
        }
    }

    pub(crate) fn open_doc_checked_for_file(file: &Path, text: &str) -> (Document, bool) {
        if is_index_file(file) {
            Document::open_index_checked(text)
        } else {
            Document::open_checked(text)
        }
    }

    pub(crate) fn is_index_view(&self) -> bool {
        self.index_view.is_some() && !self.is_diff() && !self.modes.is_source()
    }

    /// The layout of this page's index rows.
    pub(crate) fn index_layout(&self) -> IndexLayout {
        let note_px = f32::from(self.style.size);
        self.index_view
            .as_ref()
            .filter(|_| self.is_index_view())
            .and_then(|ix| ix.layout)
            .filter(|layout| layout.note_px == note_px)
            .unwrap_or_else(|| IndexLayout::read(note_px))
    }

    pub(crate) fn index_row_focused(&self) -> bool {
        self.is_index_view()
            && (self.title_edit().is_some()
                || self.index_view.as_ref().is_some_and(|ix| {
                    ix.focused_ix_id.is_some() || ix.new_page.is_some()
                }))
    }

    pub(crate) fn clear_index_focus(&mut self) {
        if let Some(ix) = &mut self.index_view {
            ix.focused_ix_id = None;
            ix.focused_action = None;
        }
    }

    pub(crate) fn block_to_list_item(&self, block_ix: usize) -> Option<usize> {
        if let Some(ix) = &self.index_view
            && self.is_index_view()
        {
            ix.block_to_first_item
                .get(block_ix)
                .copied()
                .filter(|&i| i < ix.slots.len() && i < self.list.item_count())
        } else {
            (block_ix < self.list.item_count()).then_some(block_ix)
        }
    }

    pub(crate) fn list_item_to_block(&self, item_ix: usize) -> Option<usize> {
        if let Some(ix) = &self.index_view
            && self.is_index_view()
        {
            ix.item_to_block.get(item_ix).copied().flatten()
        } else {
            (item_ix < self.doc.blocks.len()).then_some(item_ix)
        }
    }

    pub(crate) fn block_slot_ranges(&self) -> Option<Vec<Option<(usize, usize)>>> {
        let ix = self.index_view.as_ref().filter(|_| self.is_index_view())?;
        let mut ranges = vec![None; self.doc.blocks.len()];
        for (slot_ix, b) in ix.item_to_block.iter().enumerate() {
            if let Some(bi) = *b
                && bi < ranges.len()
            {
                ranges[bi] = Some(match ranges[bi] {
                    Some((first, _)) => (first, slot_ix),
                    None => (slot_ix, slot_ix),
                });
            }
        }
        Some(ranges)
    }

    pub(crate) fn collect_section_clip_slots_for(
        &self,
        key: &str,
        head: usize,
        end: usize,
    ) -> (Vec<IndexSlot>, Option<f32>) {
        let Some(ix) = self.index_view.as_ref().filter(|_| self.is_index_view()) else {
            return (Vec::new(), None);
        };
        let mut slots_out = Vec::new();
        let mut sum_h = 0.0f32;
        let mut all_measured = true;
        for (slot_ix, slot) in ix.slots.iter().enumerate() {
            let Some(b) = ix.item_to_block.get(slot_ix).copied().flatten() else {
                continue;
            };
            if b > head && b < end {
                if matches!(slot, IndexSlot::Prose { .. }) && self.block_has_no_row_height(b) {
                    continue;
                }
                slots_out.push(slot.clone());
                if let Some((_, height)) = self.list.item_span(slot_ix) {
                    let pad = render::slot_bottom_pad(self.viewport_h, slot_ix, ix.slots.len());
                    let h = f32::from(height - pad);
                    if h > 0.5 {
                        sum_h += h;
                    } else {
                        all_measured = false;
                    }
                } else {
                    all_measured = false;
                }
            }
        }
        if slots_out.is_empty()
            && let Some(rows) = ix.finished_clips.get(&crate::motion::FoldKey::Section(key.to_string()))
        {
            return (rows.clone(), None);
        }
        let open_h = (all_measured && !slots_out.is_empty() && sum_h > 0.5).then_some(sum_h);
        (slots_out, open_h)
    }

    pub(crate) fn insert_section_fold_clip(&mut self, key: String, slots: Vec<IndexSlot>) {
        if let Some(ix) = &mut self.index_view
            && !slots.is_empty()
        {
            ix.fold_clips
                .insert(crate::motion::FoldKey::Section(key), slots);
        }
    }

    pub(crate) fn render_section_clip_slot(
        &self,
        this: &Entity<Editor>,
        slot: &IndexSlot,
        col_w: Pixels,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let Some(ix) = &self.index_view else {
            return div().into_any_element();
        };
        render::render_clip_non_prose_slot(self, this, ix, slot, col_w, window, cx)
    }

    pub(crate) fn remeasure_doc_block(&mut self, block_ix: usize) {
        if let Some(item_ix) = self.block_to_list_item(block_ix) {
            self.invalidate_drawn_layout();
            self.list.remeasure_items(item_ix..item_ix + 1);
        }
    }

    pub(crate) fn scroll_block_to_reveal(&mut self, block_ix: usize) {
        if let Some(ix) = self.block_to_list_item(block_ix) {
            self.stop_scrolling();
            self.list.scroll_to_reveal_item(ix);
        }
    }

    pub(crate) fn sync_list_after_replace(&mut self, lo: usize, old_hi: usize, new_hi: usize) {
        if self.is_index_view() {
            if let Some(ix) = &mut self.index_view {
                ix.mark_dirty();
            }
            return;
        }
        self.sync_list_after_doc_edit(lo, old_hi, new_hi);
    }

    pub(crate) fn finish_travel_restore(
        &mut self,
        snap: crate::undo::Snapshot,
        here: &mut crate::undo::Snapshot,
        cx: &mut Context<Self>,
    ) {
        let (index_page_op, index_line, cur_line) =
            (snap.index_page_op.clone(), snap.index_line, self.index_focused_entry_line());
        let before = self.is_index_view().then(|| self.written_text());
        let keep_unlisted = self.has_unfinished_index_title();
        self.clear_image_on_history(cx);
        self.restore(snap, cx);
        if let Some(before) = before {
            let change = index_list::difference(&before, &self.written_text());
            actions::lead_title_edit(self, &before, change.as_ref(), keep_unlisted, cx);
        }
        if let Some(op) = index_page_op {
            here.index_page_op = self.apply_index_page_op_for_snapshot(op, cx);
        }
        here.index_line = cur_line;
        if let Some(ix) = &mut self.index_view {
            ix.focus_line_after = index_line;
            ix.mark_dirty();
        }
    }

    pub(crate) fn render_list_item(
        &self,
        this: &Entity<Editor>,
        ix: usize,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        if self.is_index_view() {
            self.render_index_list_item(this, ix, window, cx)
        } else {
            let b = self.render_block(this, ix, window, cx);
            if ix == 0 {
                div().w_full().pt(self.note_top_inset).child(b).into_any_element()
            } else {
                b
            }
        }
    }

    pub(crate) fn index_focused_entry_line(&self) -> Option<usize> {
        actions::focused_entry_row(self).and_then(|r| r.line)
    }

    pub(crate) fn apply_index_page_op_for_snapshot(
        &mut self,
        op: CreatedPageEffect,
        cx: &mut Context<Self>,
    ) -> Option<CreatedPageEffect> {
        actions::apply_created_page_effect(self, op, cx)
    }

    pub(crate) fn sync_list_after_doc_edit(&mut self, lo: usize, old_hi: usize, new_hi: usize) {
        if self.is_index_view() {
            let cur_blocks = self.doc.blocks.len();
            let cur_sig = index_runs_sig(&self.doc);
            let same_shape = self
                .index_view
                .as_ref()
                .is_some_and(|ix| ix.doc_block_count == cur_blocks && ix.index_runs_sig == cur_sig);
            if same_shape {
                for b in lo..new_hi {
                    self.remeasure_doc_block(b);
                }
            } else if let Some(ix) = &mut self.index_view {
                ix.mark_dirty();
            }
            return;
        }
        if old_hi > lo && new_hi > lo {
            self.list.remeasure_items(lo..lo + 1);
            if old_hi != lo + 1 || new_hi != lo + 1 {
                self.list.splice(lo + 1..old_hi, new_hi - lo - 1);
            }
        } else if old_hi != new_hi {
            self.list.splice(lo..old_hi, new_hi - lo);
            let count = self.list.item_count();
            if new_hi < count {
                self.list.remeasure_items(new_hi..new_hi + 1);
            }
            if lo > 0 && lo <= count {
                self.list.remeasure_items(lo - 1..lo);
            }
        }
        self.note_edited_heights(lo, old_hi, new_hi);
    }

    pub(crate) fn land_caret_from_index(&mut self, block_ix: usize, from_top: bool) {
        self.clear_index_focus();
        self.stored_marks = None;
        self.anchor = None;
        self.quote_gap = None;
        self.block_gap = None;
        self.active = None;
        self.upstream = false;
        let path = marklore_core::edit::TextPath::top(block_ix);
        if self.doc.is_frontmatter(&path) && self.prop_card.source_open != Some(block_ix) {
            if let Some(target) = if from_top {
                self.prop_focus_order(block_ix).first().cloned()
            } else {
                self.prop_focus_order(block_ix).last().cloned()
            } {
                self.prop_card.focused_target = Some(target);
                return;
            }
        }
        let paths = self.doc.text_paths_in(block_ix);
        if let Some(tp) = if from_top { paths.first() } else { paths.last() } {
            let at = self.column_in(tp, from_top);
            self.caret = Caret { path: tp.clone(), at };
        } else {
            self.caret = Caret { path: path.clone(), at: 0 };
            self.set_node_sel(Some(path));
        }
    }

    pub(crate) fn try_enter_index_from_prose(
        &mut self,
        block_ix: usize,
        forward: bool,
        select: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if select || !self.is_index_view() || self.marked.is_some() {
            return false;
        }
        let Some(cur_item) = self.block_to_list_item(block_ix) else {
            return false;
        };
        let is_gen = self.is_generated_index();
        let next_focus = {
            let Some(ix) = &self.index_view else {
                return false;
            };
            slots::next_focusable_from_prose(&ix.slots, cur_item, forward, is_gen)
        };
        let Some((slot_ix, id)) = next_focus else {
            return false;
        };
        self.clear_node_sel();
        self.anchor = None;
        self.block_gap = None;
        self.quote_gap = None;
        self.active = None;
        slots::focus_slot_at(self, slot_ix, id, cx);
        true
    }

    pub(crate) fn prepare_index_view_render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.is_index_view() {
            return false;
        }
        let raw_open = self.raw_block_open().map(|p| p.block);
        let details_sig = details_state_sig(&self.doc);
        let (prev_raw_open, prev_details_sig) = self
            .index_view
            .as_ref()
            .map_or((None, 0), |ix| (ix.last_raw_open_block, ix.last_details_sig));
        load::sync_index_view(self, cx);
        if raw_open != prev_raw_open {
            if let Some(b) = prev_raw_open {
                self.remeasure_doc_block(b);
            }
            if let Some(b) = raw_open {
                self.remeasure_doc_block(b);
            }
        }
        if details_sig != prev_details_sig {
            let detail_blocks: Vec<usize> = self
                .doc
                .blocks
                .iter()
                .enumerate()
                .filter_map(|(bi, e)| matches!(&e.block, Block::Details { .. }).then_some(bi))
                .collect();
            for b in detail_blocks {
                self.remeasure_doc_block(b);
            }
        }
        if window.last_input_was_touch()
            && let Some(ix) = &mut self.index_view
        {
            ix.hover.borrow_mut().clear_row_hover(cx);
        }
        if let Some(ix) = &mut self.index_view {
            ix.hover.borrow_mut().sync_geometry_sig(ix.geometry_sig(), |id| {
                ix.slots.iter().position(|s| matches!(s, IndexSlot::Entry(r) if r.ix_id == id))
            });
            ix.last_raw_open_block = raw_open;
            ix.last_details_sig = details_sig;
            ix.row_bounds.begin(ix.doc_rev);
            #[cfg(feature = "shot")]
            {
                let mut b = ix.shot_bounds.borrow_mut();
                b.rows.clear();
                b.twisties.clear();
                b.rails.clear();
                b.actions.clear();
                b.run_headers.clear();
                b.run_footers.clear();
                b.unlisted_toggle = None;
                b.unlisted_rows.clear();
                b.prose.clear();
                b.comments.clear();
                b.loading.clear();
                b.create_index_cta = None;
            }
        }
        self.index_view.as_ref().is_some_and(index_slots_ready)
    }

    pub(crate) fn render_index_list_item(
        &self,
        this: &Entity<Editor>,
        ix: usize,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let is_read = self.modes.is_read();
        let el = render::render_index_slot(self, this, ix, is_read, window, cx);
        let mut wrap = div().relative().w_full();
        if ix == 0 {
            wrap = wrap.pt(self.note_top_inset);
        }
        if let Some(view) = &self.index_view {
            let hover = view.hover.clone();
            wrap = wrap.child(view.guides.slot(ix).begin()).child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        hover.borrow_mut().record_slot_origin(ix, bounds.origin);
                    },
                )
                .absolute()
                .inset_0(),
            );
        }
        wrap.child(el).into_any_element()
    }

    pub(crate) fn render_index_overlays(
        &mut self,
        this: &Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.is_index_view() {
            return None;
        }
        let (hover, guides, list_gen, fold_moving) = {
            let ix = self.index_view.as_ref()?;
            let moving = !ix.fold_clips.is_empty() || crate::motion::fold_has_active(cx.entity_id());
            (ix.hover.clone(), ix.guides.clone(), ix.list_gen, moving)
        };
        let popover = render::render_relocate_popover(self, this, cx);
        let ed = this.clone();
        let guides = foldguide::render_row_guides(
            guides, self.list.clone(), fold_moving, self.toolbar_cover(), crate::theme::palette().reading_paper,
            move |fold_key, window, cx| {
                ed.update(cx, |e, cx| {
                    window.focus(&e.focus, cx);
                    render::toggle_index_fold_by_key(e, fold_key, cx);
                });
            },
        );
        Some(
            div()
                .absolute()
                .inset_0()
                .child(guides)
                .child(hover::render_hover_overlay(
                    hover, self.list.clone(), list_gen, fold_moving, self.toolbar_cover(),
                    crate::indexrow::excerpt_size(self.index_layout().nav_size),
                ))
                .children(popover)
                .into_any_element(),
        )
    }

    pub(crate) fn cancel_index_drag(&mut self, cx: &mut Context<Self>) -> bool {
        if self.index_view.as_mut().is_some_and(|ix| ix.drag.take().is_some()) {
            cx.notify();
            return true;
        }
        false
    }

    pub(crate) fn handle_index_drag_move(&mut self, pos: Point<Pixels>, pressed_left: bool, cx: &mut Context<Self>) {
        if !self.is_index_view() {
            return;
        }
        if self.index_view.as_ref().is_some_and(|ix| ix.drag.is_some()) {
            if pressed_left {
                actions::index_drag_move(self, pos, cx);
            } else {
                self.cancel_index_drag(cx);
            }
        }
    }

    pub(crate) fn is_moving_index_row(&self) -> bool {
        self.index_view.as_ref().is_some_and(|ix| ix.drag.as_ref().is_some_and(|drag| drag.active))
    }

    /// The button came up: a press that moved no row is over. A row being
    /// moved waits for [`Self::handle_index_drag_up`].
    pub(crate) fn end_index_press(&mut self) {
        if let Some(ix) = &mut self.index_view {
            ix.drag.take_if(|drag| !drag.active);
        }
    }

    pub(crate) fn handle_index_drag_up(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        if self.is_index_view() && self.index_view.as_ref().is_some_and(|ix| ix.drag.is_some()) {
            actions::index_drag_end(self, pos, cx);
            return true;
        }
        false
    }

    pub(crate) fn try_open_index_ctx_menu(
        &mut self,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_index_view() {
            return false;
        }
        actions::open_index_ctx_menu(self, pos, window, cx);
        true
    }

    pub(crate) fn try_index_vertical(&mut self, down: bool, select: bool, cx: &mut Context<Self>) -> bool {
        if !select && self.index_row_focused() {
            slots::handle_index_key_nav(self, if down { 1 } else { -1 }, cx);
            return true;
        }
        false
    }

    pub(crate) fn try_index_step(&mut self, forward: bool, select: bool, cx: &mut Context<Self>) -> bool {
        if !select && self.index_row_focused() {
            slots::handle_index_arrow_lr(self, forward, cx);
            return true;
        }
        false
    }

    pub(crate) fn try_index_line_edge(&mut self, end: bool, select: bool, cx: &mut Context<Self>) -> bool {
        if !select && self.index_row_focused() {
            slots::handle_index_home_end(self, end, cx);
            return true;
        }
        false
    }

    pub(crate) fn try_index_tab(&mut self, back: bool, cx: &mut Context<Self>) -> bool {
        if self.index_row_focused() {
            slots::handle_index_tab(self, back, cx);
            return true;
        }
        false
    }

    pub(crate) fn try_index_enter(&mut self, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.index_row_focused() {
            slots::handle_index_activate(self, false, disposition, window, cx);
            return true;
        }
        false
    }

    pub(crate) fn try_index_delete(&mut self, cx: &mut Context<Self>) -> bool {
        if self.index_row_focused() {
            actions::index_edit_focused(self, IndexOp::Remove, cx);
            return true;
        }
        false
    }

    pub(crate) fn try_index_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if actions::cancel_index_inline_edits(self, true, window, cx) {
            return true;
        }
        if self.is_index_view() && self.index_view.as_mut().is_some_and(IndexViewState::close_relocate) {
            cx.notify();
            return true;
        }
        false
    }

    pub(crate) fn bind_index_extra_actions(d: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        d.on_action(cx.listener(|e, _: &IxIndent, _, cx| {
            if !e.has_l3_modal() && e.index_row_focused() {
                actions::index_edit_focused(e, IndexOp::Indent, cx);
            }
        }))
        .on_action(cx.listener(|e, _: &IxOutdent, _, cx| {
            if !e.has_l3_modal() && e.index_row_focused() {
                actions::index_edit_focused(e, IndexOp::Outdent, cx);
            }
        }))
        .on_action(cx.listener(|e, _: &IxMoveUp, _, cx| {
            if !e.has_l3_modal() && e.index_row_focused() {
                actions::index_edit_focused(e, IndexOp::Shift(-1), cx);
            }
        }))
        .on_action(cx.listener(|e, _: &IxMoveDown, _, cx| {
            if !e.has_l3_modal() && e.index_row_focused() {
                actions::index_edit_focused(e, IndexOp::Shift(1), cx);
            }
        }))
        .on_action(cx.listener(|e, _: &IxRename, w, cx| {
            if !e.has_l3_modal() && e.index_row_focused() {
                actions::start_focused_title_edit(e, w, cx);
            }
        }))
        .on_action(cx.listener(|e, _: &IxNewPage, w, cx| {
            if !e.has_l3_modal()
                && e.is_index_view()
                && e.index_row_focused()
                && e.modes.mode == crate::modes::Mode::Edit
                && !e.is_diff()
                && !e.is_generated_index()
                && !actions::index_has_inline_edit(e)
            {
                let run_idx = slots::focused_run_idx(e);
                actions::start_index_new_entry(e, NewEntryKind::Page, run_idx, None, w, cx);
            }
        }))
        .on_action(cx.listener(|e, _: &crate::ctxmenu::OpenContextMenu, w, cx| {
            if !e.has_l3_modal() && e.is_index_view() && e.index_row_focused() {
                cx.stop_propagation();
                actions::open_index_ctx_menu_by_keyboard(e, w, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_key_down(cx.listener(|e, ev: &gpui::KeyDownEvent, w, cx| {
            if !e.index_row_focused()
                || !e.focus.is_focused(w)
                || actions::index_has_inline_edit(e)
                || e.has_l3_modal()
                || e.ctx_menu.is_some()
            {
                return;
            }
            let key = ev.keystroke.key.as_str();
            let mods = &ev.keystroke.modifiers;
            if key == "enter" && mods.alt && !mods.control && !mods.platform && !mods.shift {
                slots::handle_index_activate(e, true, OpenDisposition::Default, w, cx);
                cx.stop_propagation();
            } else if key == "space" && !mods.alt && !mods.control && !mods.platform && !mods.shift {
                slots::handle_index_activate(e, false, OpenDisposition::Default, w, cx);
                cx.stop_propagation();
            }
        }))
    }

    pub(crate) fn index_find_list_item(&self, block: usize, slot: usize) -> Option<usize> {
        let ix = self.index_view.as_ref()?;
        if let Some(found) = ix.slots.iter().position(|s| match s {
            IndexSlot::Entry(r) => r.block_ix == Some(block) && r.run_entry_ord == Some(slot),
            _ => false,
        }) {
            return Some(found);
        }
        self.block_to_list_item(block)
    }

    pub(crate) fn unfold_index_entry_for_find(&mut self, block: usize, slot: usize) -> bool {
        let keys: Vec<(String, bool)> = {
            let Some(ix) = &self.index_view else {
                return false;
            };
            let is_gen = ix.generated_folder.is_some();
            if is_gen {
                return false;
            }
            let mut cur_run = 0usize;
            let mut run_idx = None;
            for (bi, entry) in self.doc.blocks.iter().enumerate() {
                if matches!(
                    &entry.block,
                    Block::Raw {
                        kind: RawKind::IndexRun,
                        ..
                    }
                ) {
                    if bi == block {
                        run_idx = Some(cur_run);
                        break;
                    }
                    cur_run += 1;
                }
            }
            let Some(run) = run_idx.and_then(|r| ix.scan.runs.get(r)) else {
                return false;
            };
            let mut ord = 0usize;
            let mut target_ei = None;
            fn find_nth(
                scan: &IndexScan,
                ei: usize,
                want: usize,
                ord: &mut usize,
                out: &mut Option<usize>,
            ) {
                if out.is_some() {
                    return;
                }
                if *ord == want {
                    *out = Some(ei);
                    return;
                }
                *ord += 1;
                for &ch in &scan.entries[ei].children {
                    find_nth(scan, ch, want, ord, out);
                }
            }
            for &r in &run.roots {
                find_nth(&ix.scan, r, slot, &mut ord, &mut target_ei);
            }
            let Some(ei) = target_ei else {
                return false;
            };
            let root_entry_count = ix.scan.entries.len();
            let mut out = Vec::new();
            let mut cur = ix.scan.entries[ei].parent;
            while let Some(pi) = cur {
                let pe = &ix.scan.entries[pi];
                let child_info = ix.folder.as_ref().and_then(|inf| inf.child(pe.name.as_deref()));
                let is_folder = index_list::folder_entry(&pe.href, |n| {
                    ix.folder.as_ref().and_then(|inf| inf.child(Some(n))).is_some_and(|c| c.directory)
                });
                let title = if is_folder {
                    let fname = child_info
                        .map(|c| c.name.as_str())
                        .or(pe.name.as_deref())
                        .unwrap_or("");
                    folder_entry_row_title(
                        &pe.title,
                        fname,
                        child_info.and_then(|c| c.title.as_deref()),
                    )
                } else {
                    child_info
                        .and_then(|c| c.title.clone())
                        .unwrap_or_else(|| pe.title.clone())
                };
                let fk = fold_key_for(pe.name.as_deref(), &pe.href, &title, "");
                let def = entry_default_closed(root_entry_count, 1 + pe.depth, false, is_folder);
                if is_entry_closed(&self.modes.folds.folded, &fk, def) {
                    out.push((fk, def));
                }
                cur = pe.parent;
            }
            out
        };
        if keys.is_empty() {
            return false;
        }
        for (fk, def) in keys {
            set_entry_closed(&mut self.modes.folds.folded, &fk, def, false);
        }
        self.modes.folds.changed();
        if let Some(ix) = &mut self.index_view {
            ix.mark_dirty();
        }
        true
    }

    pub(crate) fn is_generated_index(&self) -> bool {
        self.index_view
            .as_ref()
            .is_some_and(|ix| ix.generated_folder.is_some())
    }

    pub(crate) fn index_folder_path(&self) -> Option<PathBuf> {
        if let Some(folder) = self
            .index_view
            .as_ref()
            .and_then(|ix| ix.generated_folder.as_ref())
        {
            return Some(folder.clone());
        }
        self.file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
    }

    pub(crate) fn apply_generated_folder_title(&mut self, title: &str) {
        if title.is_empty() {
            return;
        }
        let synthetic = format!("# {title}\n");
        if synthetic != *self.saved_text() {
            let doc = Document::open(&synthetic);
            let outline_anchors_mode = crate::settings::current().outline_anchors;
            self.outline_items = Rc::new(marklore_core::outline::extract_outline_with_anchors(
                &doc,
                outline_anchors_mode.to_core(),
                &std::collections::HashMap::new(),
            ));
            self.swap_generated_index_document(doc, synthetic);
        }
    }

    pub(crate) fn enable_generated_index(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.modes.mode = crate::modes::Mode::Read;
        self.editable = false;
        self.set_dirty(false);
        self.index_view = Some(IndexViewState::new_generated(folder.clone()));
        let roots = self.collect_breadcrumb_roots(cx);
        let placeholder = marklore_core::breadcrumb::plain_breadcrumb_for_folder(&roots, &folder);
        let title = placeholder
            .as_ref()
            .and_then(|d| d.segments.last())
            .map(|s| s.name.clone())
            .unwrap_or_else(|| marklore_core::library::path_display_name(&folder));
        self.apply_generated_folder_title(&title);
        self.schedule_folder_breadcrumb_resolve(folder, cx);
        cx.notify();
    }

    pub(crate) fn reload_generated_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(folder) = self
            .index_view
            .as_ref()
            .and_then(|ix| ix.generated_folder.clone())
        {
            crate::breadcrumb::invalidate_breadcrumb_cache(Some(std::slice::from_ref(&folder)));
            self.schedule_folder_breadcrumb_resolve(folder, cx);
        }
        if let Some(ix) = &mut self.index_view {
            ix.invalidate_folder();
        }
        cx.notify();
    }

    pub(crate) fn loaded_index_subfolders(&self) -> Vec<PathBuf> {
        self.index_view
            .as_ref()
            .map(|ix| ix.subfolders.values().map(|sub| sub.folder_path.clone()).collect())
            .unwrap_or_default()
    }

    /// The paths this index page's link marks checked, with their rule,
    /// observed status, observation generation, and whether a directory
    /// ancestor under a library root is a link (#T358, #T368).
    pub(crate) fn index_link_targets(&self) -> Vec<(PathBuf, crate::watch::TargetRule, Option<bool>, u64, bool)> {
        let Some(f) = self.index_view.as_ref().filter(|_| self.is_index_view()).and_then(|ix| ix.folder.as_ref()) else {
            return Vec::new();
        };
        f.status_targets
            .iter()
            .filter_map(|(key, (_, path, file_only, obs_gen))| {
                use crate::watch::TargetRule;
                let outcome = f.statuses.get(key)?;
                let library_root = self.library_root.clone();
                let rule = TargetRule::IndexLink { library_root, file_only: *file_only };
                Some((path.clone(), rule, f.present(key), *obs_gen, outcome.via_link))
            })
            .collect()
    }

    pub(crate) fn notify_shell_follow_disk(&self, cx: &mut Context<Self>) {
        let Some(shell) = self.ai_marks.shell.clone() else {
            return;
        };
        cx.spawn(async move |_, cx| {
            let _ = shell.update(cx, |s, cx| s.follow_disk(cx));
        })
        .detach();
    }

    pub(crate) fn index_fold_outline_state(&self) -> crate::sectionfold::OutlineFoldState {
        let Some(ix) = &self.index_view else {
            return crate::sectionfold::OutlineFoldState::default();
        };
        let mut can_collapse = false;
        let mut shallowest_closed_level: Option<usize> = None;
        let mut closed_at_level: Vec<(usize, &EntryRowData)> = Vec::new();
        for slot in &ix.slots {
            if let IndexSlot::Entry(row) = slot {
                if !row.expandable {
                    continue;
                }
                if !row.closed {
                    can_collapse = true;
                } else {
                    match shallowest_closed_level {
                        Some(lv) if row.level < lv => {
                            shallowest_closed_level = Some(row.level);
                            closed_at_level.clear();
                            closed_at_level.push((row.level, row));
                        }
                        Some(lv) if row.level == lv => {
                            closed_at_level.push((row.level, row));
                        }
                        None => {
                            shallowest_closed_level = Some(row.level);
                            closed_at_level.push((row.level, row));
                        }
                        _ => {}
                    }
                }
            }
        }
        let too_large_count = if closed_at_level.is_empty() {
            None
        } else {
            let est: usize = closed_at_level.iter().map(|(_, r)| r.total_count.max(1)).sum();
            let sig = format!(
                "{}:{}:{}",
                shallowest_closed_level.unwrap_or(1),
                ix.folder.as_ref().map_or(0, |f| f.version),
                self.modes.folds.folded.len()
            );
            if let Some((_, c)) = ix
                .too_large_sig
                .as_ref()
                .filter(|(s, c)| s == &sig && *c > MAX_NEXT_ROWS)
            {
                Some(*c)
            } else if est > MAX_NEXT_ROWS {
                Some(est)
            } else {
                None
            }
        };
        let ix_can_expand = !closed_at_level.is_empty() && too_large_count.is_none();
        let sec_state = if self.modes.is_read() {
            self.cached_sections()
                .map(|map| map.outline_fold_state(&self.modes.folds.folded))
                .unwrap_or_default()
        } else {
            crate::sectionfold::OutlineFoldState::default()
        };
        crate::sectionfold::OutlineFoldState {
            can_expand: ix_can_expand || sec_state.can_expand,
            can_collapse: can_collapse || sec_state.can_collapse,
            too_large_count: if sec_state.can_expand {
                None
            } else {
                too_large_count.or(sec_state.too_large_count)
            },
            is_index: true,
        }
    }

    pub(crate) fn index_fold_level_state(&self) -> (bool, bool) {
        let s = self.index_fold_outline_state();
        (s.can_expand, s.can_collapse)
    }

    pub(crate) fn index_fold_level(&mut self, step: Level, cx: &mut Context<Self>) -> bool {
        if !self.is_index_view() {
            return false;
        }
        let sec_state = if self.modes.is_read() {
            let map = self.sections();
            map.outline_fold_state(&self.modes.folds.folded)
        } else {
            crate::sectionfold::OutlineFoldState::default()
        };
        let ix_can_collapse = self.index_view.as_ref().is_some_and(|ix| {
            ix.slots
                .iter()
                .any(|s| matches!(s, IndexSlot::Entry(r) if r.expandable && !r.closed))
        });
        let (can_expand, _) = self.index_fold_level_state();
        match step {
            Level::Collapse => {
                if !ix_can_collapse {
                    return sec_state.can_collapse && self.fold_section_level(Level::Collapse, cx);
                }
                let mut deepest = 0usize;
                let mut targets = Vec::new();
                if let Some(ix) = &self.index_view {
                    for slot in &ix.slots {
                        if let IndexSlot::Entry(row) = slot {
                            if row.expandable && !row.closed {
                                if row.level > deepest {
                                    deepest = row.level;
                                    targets.clear();
                                    targets.push((row.fold_key.clone(), row.default_closed));
                                } else if row.level == deepest {
                                    targets.push((row.fold_key.clone(), row.default_closed));
                                }
                            }
                        }
                    }
                }
                if targets.is_empty() {
                    return sec_state.can_collapse && self.fold_section_level(Level::Collapse, cx);
                }
                self.fold_index_targets(targets, true, false, cx);
                cx.notify();
                true
            }
            Level::CollapseAll => {
                let mut changed = false;
                if ix_can_collapse {
                    let targets: Vec<(String, bool)> = self
                        .index_view
                        .as_ref()
                        .map(|ix| {
                            ix.slots
                                .iter()
                                .filter_map(|s| match s {
                                    IndexSlot::Entry(r) if r.expandable => {
                                        Some((r.fold_key.clone(), r.default_closed))
                                    }
                                    _ => None,
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    self.fold_index_targets(targets, true, true, cx);
                    changed = true;
                }
                if sec_state.can_collapse && self.fold_section_level(Level::CollapseAll, cx) {
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
                changed
            }
            Level::Expand if can_expand => {
                if sec_state.can_expand && self.fold_section_level(Level::Expand, cx) {
                    return true;
                }
                let mut shallowest = usize::MAX;
                let mut targets = Vec::new();
                let mut est = 0usize;
                if let Some(ix) = &self.index_view {
                    for slot in &ix.slots {
                        if let IndexSlot::Entry(row) = slot {
                            if row.expandable && row.closed {
                                if row.level < shallowest {
                                    shallowest = row.level;
                                    targets.clear();
                                    est = 0;
                                    targets.push((row.fold_key.clone(), row.default_closed));
                                    est += row.total_count.max(1);
                                } else if row.level == shallowest {
                                    targets.push((row.fold_key.clone(), row.default_closed));
                                    est += row.total_count.max(1);
                                }
                            }
                        }
                    }
                }
                if targets.is_empty() {
                    return false;
                }
                if est > MAX_NEXT_ROWS {
                    let sig = format!(
                        "{shallowest}:{}:{}",
                        self.index_view
                            .as_ref()
                            .and_then(|ix| ix.folder.as_ref())
                            .map_or(0, |f| f.version),
                        self.modes.folds.folded.len()
                    );
                    if let Some(ix) = &mut self.index_view {
                        ix.too_large_sig = Some((sig, est));
                    }
                    return false;
                }
                self.fold_index_targets(targets, false, false, cx);
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// Sets an outline +/- step's group `targets` closed or open, each group
    /// moving as a click on it does (#T318); `reset` first drops every
    /// group's own fold (fold all).
    fn fold_index_targets(&mut self, targets: Vec<(String, bool)>, closed: bool, reset: bool, cx: &mut Context<Self>) {
        let (moving, changed_count) = self
            .index_view
            .as_ref()
            .map(|ix| actions::level_fold_moving(&ix.slots, &targets, closed))
            .unwrap_or_default();
        let change = move |ed: &mut Self| {
            let folded = &mut ed.modes.folds.folded;
            if reset {
                folded.retain(|k| !k.starts_with("ix:") && !k.starts_with("+ix:"));
            }
            for (fk, def) in targets {
                set_entry_closed(folded, &fk, def, closed);
            }
        };
        actions::fold_index_level(self, &moving, changed_count, closed, change, cx);
    }
    pub(crate) fn excerpt_prefix(&self, max_bytes: usize) -> String {
        let prefix_slice = |s: &str| -> String {
            if s.len() <= max_bytes {
                return s.to_string();
            }
            let mut end = max_bytes;
            while end > 0 && !s.is_char_boundary(end) {
                end -= 1;
            }
            s[..end].to_string()
        };
        if self.modes.is_source() || self.modes.source_pending() {
            prefix_slice(&self.modes.source_text.borrow())
        } else if let Some(v) = &self.modes.verbatim {
            prefix_slice(v)
        } else if !self.is_dirty() && !self.saved_text().is_empty() {
            prefix_slice(self.saved_text())
        } else {
            self.doc.save_prefix(max_bytes)
        }
    }

    pub(crate) fn on_tree_cache_updated(
        &mut self,
        folder: &Path,
        new_gen: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        load::on_tree_cache_updated(self, folder, new_gen, cx);
    }

    /// See `IndexViewState::recheck_link_targets` (#T349).
    pub(crate) fn recheck_index_link_targets(&mut self, changed: &[PathBuf], cx: &mut Context<Self>) {
        if self.index_view.as_mut().is_some_and(|ix| ix.recheck_link_targets(changed)) {
            cx.notify();
        }
    }

    pub(crate) fn invalidate_index_from_changes(
        &mut self,
        changes: &[LibraryChange],
        cx: &mut Context<Self>,
    ) {
        load::invalidate_index_from_changes(self, changes, cx);
    }

    pub(crate) fn try_index_rename_history(
        &mut self,
        redo: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.index_view.is_none() || self.is_diff() {
            return false;
        }
        if redo {
            self.try_redo_index_rename_guard(cx)
        } else {
            self.try_undo_index_rename(window, cx)
        }
    }

    pub(crate) fn try_undo_index_rename(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        actions::try_undo_index_rename(self, window, cx)
    }

    pub(crate) fn try_redo_index_rename_guard(&mut self, cx: &mut Context<Self>) -> bool {
        actions::try_redo_index_rename_guard(self, cx)
    }

    pub(crate) fn restore_index_snapshot(
        &mut self,
        raw_text: String,
        index_line: Option<usize>,
        page_op: Option<CreatedPageEffect>,
        cx: &mut Context<Self>,
    ) -> Option<CreatedPageEffect> {
        actions::restore_index_snapshot(self, raw_text, index_line, page_op, cx)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn apply_relocate_choice(
        &mut self,
        choice_ix: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        actions::apply_relocate_choice(self, choice_ix, cx)
    }

    pub(crate) fn scroll_to_index_outline(
        &mut self,
        path: &marklore_core::edit::TextPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        actions::scroll_to_index_outline(self, path, window, cx);
    }

    pub(crate) fn request_create_index_for_generated(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = self
            .index_view
            .as_ref()
            .and_then(|ix| ix.generated_folder.clone())
        else {
            return;
        };
        let Some(shell) = self.ai_marks.shell.clone() else {
            return;
        };
        let ed_id = cx.entity_id();
        window.defer(cx, move |w, cx| {
            let _ = shell.update(cx, |s, cx| {
                crate::treedialogs::open_create_index_for_editor(s, folder, ed_id, w, cx);
            });
        });
    }

    pub(crate) fn upgrade_generated_to_index_file(
        &mut self,
        path: PathBuf,
        text: String,
        lib_root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.index_view = None;
        self.set_file_path_with_root(path, lib_root, cx);
        self.apply_document_text(text, false, cx);
        self.refresh_breadcrumb(cx);
        self.undo.clear();
        self.set_mode(crate::modes::Mode::Edit, window, cx);
    }

    /// Where the row in slot `slot_ix` is now. Scrolling moves a row without painting it again.
    pub(crate) fn index_row_bounds(&self, slot_ix: usize) -> Option<Bounds<Pixels>> {
        let ix = self.index_view.as_ref().filter(|ix| ix.doc_rev == self.doc_rev())?;
        let live = self.list.bounds_for_item(slot_ix)?;
        ix.hover.borrow().row_at(ix.geometry_sig(), slot_ix, live.origin)
    }

    pub(crate) fn index_entry_source_range_at(
        &self,
        pos: Point<Pixels>,
        source_text: &str,
    ) -> Option<std::ops::Range<usize>> {
        let ix = self.index_view.as_ref().filter(|_| self.is_index_view())?;
        let rows = ix.row_bounds.get(self.doc_rev())?;
        let line = rows.values().find(|b| b.bounds.contains(&pos))?.line;
        marklore_core::properties::line_byte_range(source_text, line)
    }

    pub(crate) fn has_index_inline_edit(&self) -> bool {
        self.title_edit().is_some()
            || self.index_view.as_ref().is_some_and(|ix| ix.new_page.is_some())
    }

    /// Takes what is typed on the page: a title is handed in, a name of a new page is dropped.
    pub(crate) fn commit_index_inline_edits(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TitleHandIn {
        actions::commit_active_inline_edits(self, window, cx)
    }

    /// As `commit_index_inline_edits`; true when a title cannot be written now or waits for a
    /// rename. Its field keeps the focus when held, and what was to take its place must not happen.
    pub(crate) fn index_title_keeps(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match actions::commit_active_inline_edits(self, window, cx) {
            TitleHandIn::Held => actions::focus_open_title(self, window, cx),
            TitleHandIn::Queued => true,
            TitleHandIn::Written | TitleHandIn::Nothing => false,
        }
    }

    pub(crate) fn commit_index_title_edit_quiet(&mut self, cx: &mut Context<Self>) {
        actions::hand_in_index_title(self, false, None, cx);
    }

    /// The state of an unfinished title being typed on this page, if any.
    pub(crate) fn unfinished_index_title(&self) -> Option<UnfinishedTitle> {
        actions::unfinished_index_title(self)
    }

    pub(crate) fn has_unfinished_index_title_in(&self, scan: &Arc<IndexScan>) -> bool {
        actions::unfinished_index_title_in(self, scan).is_some()
    }

    pub(crate) fn has_unfinished_index_title(&self) -> bool {
        self.unfinished_index_title().is_some()
    }

    /// Typed on the page and not handed in yet. A frozen title belongs to its rename.
    pub(crate) fn has_pending_index_input(&self) -> bool {
        matches!(self.unfinished_index_title(), Some(s) if s != UnfinishedTitle::Renaming)
            || self.index_view.as_ref().is_some_and(|ix| ix.new_page.is_some())
    }

    pub(crate) fn reconcile_title_edit_after_replace(
        &mut self,
        keep_unlisted: bool,
        cx: &mut Context<Self>,
    ) {
        actions::reconcile_title_edit_after_replace(self, keep_unlisted, cx);
    }

    pub(crate) fn settle_index_rename(
        &mut self,
        request: &RenameRequest,
        committed: bool,
        focus_field: bool,
        follow: Option<RenameFollow<'_>>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        actions::settle_index_rename(self, request, committed, focus_field, follow, window, cx)
    }

    /// The title being typed whose entry is not in the list, for the place above the list.
    pub(crate) fn render_unlisted_title(&self, cx: &App) -> Option<AnyElement> {
        render::render_unlisted_title(self, cx)
    }

    pub(crate) fn pending_index_title_note_text(&self) -> Option<String> {
        actions::pending_index_title_note_text(self)
    }
}

#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    _arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "index-menu-focus-state" => Some(
            handle
                .0
                .update(cx, |s, w, cx| -> Result<String, String> {
                    let ed = s.editor().ok_or_else(|| "no active note".to_string())?;
                    let e = ed.read(cx);
                    let ix_id = e
                        .index_view
                        .as_ref()
                        .and_then(|ix| ix.focused_ix_id.clone());
                    let row_bounds = e.index_view.as_ref().and_then(|ix| {
                        let id = ix.focused_ix_id.as_deref()?;
                        e.index_row_bounds(slots::live_hierarchy(ix).index_of_id(id)?).map(|b| {
                            format!(
                                "({:.0},{:.0},{:.0},{:.0})",
                                f32::from(b.origin.x),
                                f32::from(b.origin.y),
                                f32::from(b.size.width),
                                f32::from(b.size.height),
                            )
                        })
                    });
                    let editor_focused = e.focus.is_focused(w);
                    let Some(m) = &e.ctx_menu else {
                        return Ok(format!(
                            "closed editor_focused={editor_focused} ix_id={ix_id:?} row_bounds={row_bounds:?}"
                        ));
                    };
                    Ok(format!(
                        "open menu_focused={} editor_focused={editor_focused} selected={:?} items={} pos=({:.0},{:.0}) row_bounds={row_bounds:?} ix_id={ix_id:?}",
                        m.focus.is_focused(w),
                        m.view.read(cx).state().0,
                        m.items.len(),
                        f32::from(m.pos.x),
                        f32::from(m.pos.y),
                    ))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        _ => None,
    }
}
