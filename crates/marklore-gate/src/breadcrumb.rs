// Copyright (c) 2026 Ely GPUI Component contributors (Ely-GPUI-Components, MIT)
// Copyright (c) 2026 eigenfold (Marklore, MIT)
//
// Crumb/sibling dropdown interaction pattern adapted from
// `Ely-GPUI-Components/crates/ely-core/src/navigation/breadcrumb.rs`;
// single-line bar geometry, truncation, and sibling menu styling match
// Marklore Electron `src/breadcrumb.js` and `src/breadcrumb.css`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, KeyBinding, MouseButton, Pixels, Point,
    ScrollHandle, Size, Task, Window, actions, canvas, div, point, px, size,
};
use marklore_core::breadcrumb::{
    BreadcrumbCache, BreadcrumbData, BreadcrumbSegment, SegmentKind, leading_h1_title,
    plain_breadcrumb_for_folder, plain_breadcrumb_for_note, resolve_breadcrumb_with_roots,
    resolve_folder_breadcrumb_with_roots,
};

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::editor::{Editor, EditorEvent, OpenDisposition, OpenTarget, on_open_click};
use crate::floating::{FloatSpec, Side, mount_in_window, place_floating, record_bounds};
use crate::icons::{self, Icon};
use crate::shell_style::{breadcrumb as bcss, radius, space, ui_font};

actions!(
    breadcrumb,
    [
        BreadcrumbOpenMenu,
        BreadcrumbMenuUp,
        BreadcrumbMenuDown,
        BreadcrumbMenuHome,
        BreadcrumbMenuEnd,
        BreadcrumbMenuConfirm,
        BreadcrumbMenuOpenNewTab,
        BreadcrumbMenuClose,
        BreadcrumbSegActivate,
        BreadcrumbSegOpenNewTab,
        BreadcrumbBarPrev,
        BreadcrumbBarNext,
        BreadcrumbBarEscape,
        BreadcrumbBarTab,
        BreadcrumbBarShiftTab,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let seg = Some("BreadcrumbSeg");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("enter", BreadcrumbSegActivate, seg),
        KeyBinding::new("space", BreadcrumbSegActivate, seg),
        KeyBinding::new("ctrl-enter", BreadcrumbSegOpenNewTab, seg),
        KeyBinding::new("left", BreadcrumbBarPrev, seg),
        KeyBinding::new("right", BreadcrumbBarNext, seg),
        KeyBinding::new("escape", BreadcrumbBarEscape, seg),
        KeyBinding::new("tab", BreadcrumbBarTab, seg),
        KeyBinding::new("shift-tab", BreadcrumbBarShiftTab, seg),
    ]);
    let sep = Some("BreadcrumbSep");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("down", BreadcrumbOpenMenu, sep),
        KeyBinding::new("enter", BreadcrumbOpenMenu, sep),
        KeyBinding::new("space", BreadcrumbOpenMenu, sep),
        KeyBinding::new("left", BreadcrumbBarPrev, sep),
        KeyBinding::new("right", BreadcrumbBarNext, sep),
        KeyBinding::new("escape", BreadcrumbMenuClose, sep),
        KeyBinding::new("tab", BreadcrumbBarTab, sep),
        KeyBinding::new("shift-tab", BreadcrumbBarShiftTab, sep),
    ]);
    let menu = Some("BreadcrumbMenu");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", BreadcrumbMenuUp, menu),
        KeyBinding::new("down", BreadcrumbMenuDown, menu),
        KeyBinding::new("home", BreadcrumbMenuHome, menu),
        KeyBinding::new("end", BreadcrumbMenuEnd, menu),
        KeyBinding::new("enter", BreadcrumbMenuConfirm, menu),
        KeyBinding::new("space", BreadcrumbMenuConfirm, menu),
        KeyBinding::new("ctrl-enter", BreadcrumbMenuOpenNewTab, menu),
        KeyBinding::new("escape", BreadcrumbMenuClose, menu),
        KeyBinding::new("tab", BreadcrumbBarTab, menu),
        KeyBinding::new("shift-tab", BreadcrumbBarShiftTab, menu),
    ]);
}

fn step_segment_index(len: usize, current: usize, forward: bool) -> Option<usize> {
    step_list_cursor(Some(current), ListStep::By(if forward { 1 } else { -1 }), len, |_| true, ListEdge::Clamp)
}

fn step_sibling_selection(len: usize, current: Option<usize>, forward: bool) -> Option<usize> {
    step_list_cursor(current, ListStep::By(if forward { 1 } else { -1 }), len, |_| true, ListEdge::Wrap)
}

fn edge_sibling_selection(len: usize, end: bool) -> Option<usize> {
    step_list_cursor(None, ListStep::Edge(end), len, |_| true, ListEdge::Wrap)
}

fn place_breadcrumb_menu(anchor: Bounds<Pixels>, sibling_count: usize, viewport: Size<Pixels>) -> Point<Pixels> {
    let est_h = (sibling_count as f32 * crate::shell_style::ui_scale().row_h + space::S2).min(bcss::MENU_MAX_H);
    place_floating(FloatSpec {
        gap: space::S1,
        inside: false,
        ..FloatSpec::in_window(anchor, size(px(220.0), px(est_h)), viewport, Side::Below)
    })
    .origin
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeparatorKind {
    None,
    Static,
    Button(usize),
}

pub(crate) fn segment_separators(segments: &[BreadcrumbSegment]) -> Vec<SeparatorKind> {
    let last = segments.len().saturating_sub(1);
    segments
        .iter()
        .enumerate()
        .map(|(ix, seg)| {
            if seg.siblings.iter().any(|s| !s.current) {
                SeparatorKind::Button(ix)
            } else if ix < last {
                SeparatorKind::Static
            } else {
                SeparatorKind::None
            }
        })
        .collect()
}

/// What an arrow of the path line takes up, and how strong it is at rest.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SeparatorLook {
    pub width: f32,
    pub margin: f32,
    pub opacity: f32,
}

impl SeparatorKind {
    pub(crate) fn look(self) -> SeparatorLook {
        match self {
            Self::Button(_) => SeparatorLook { width: bcss::SEP_BTN_W, margin: 1.0, opacity: bcss::BTN_OPACITY },
            Self::Static => SeparatorLook { width: bcss::SEP_W, margin: 0.0, opacity: bcss::STATIC_OPACITY },
            Self::None => SeparatorLook::default(),
        }
    }
}

/// The padding of a name in the path line on its left and right, and its colour at rest.
pub(crate) fn segment_look(ix: usize, clickable: bool) -> (f32, f32, gpui::Hsla) {
    let nc = crate::theme::nav_chrome();
    if clickable {
        (space::S1, space::S1, nc.bc_ink)
    } else {
        (if ix == 0 { 0.0 } else { space::INSET_HAIR }, space::INSET_HAIR, nc.bc_current)
    }
}

static BREADCRUMB_CACHE: OnceLock<BreadcrumbCache> = OnceLock::new();

pub(crate) fn shared_cache() -> &'static BreadcrumbCache {
    BREADCRUMB_CACHE.get_or_init(BreadcrumbCache::new)
}

pub(crate) fn invalidate_breadcrumb_cache(folders: Option<&[PathBuf]>) {
    match folders {
        Some(paths) => shared_cache().invalidate_folders(paths),
        None => shared_cache().invalidate_all(),
    }
}

pub(crate) fn invalidate_breadcrumb_for_library_changes(changes: &[crate::backlinks::LibraryChange]) {
    let mut paths = Vec::new();
    for ch in changes {
        match ch {
            crate::backlinks::LibraryChange::All => {
                invalidate_breadcrumb_cache(None);
                return;
            }
            crate::backlinks::LibraryChange::Folders(dirs) => paths.extend(dirs.iter().cloned()),
            crate::backlinks::LibraryChange::Notes(notes) => paths.extend(notes.iter().cloned()),
        }
    }
    if !paths.is_empty() {
        invalidate_breadcrumb_cache(Some(&paths));
    }
}

pub(crate) fn refresh_open_editor_breadcrumbs(
    tabs: Vec<(Entity<Editor>, Option<PathBuf>)>,
    roots: Vec<PathBuf>,
    cx: &mut App,
) {
    for (ed, root) in tabs {
        ed.update(cx, |ed, cx| {
            let root_changed = ed.library_root != root;
            if root_changed {
                ed.library_root = root;
            }
            if root_changed || ed.breadcrumb.active_roots() != roots.as_slice() {
                ed.refresh_breadcrumb_with_roots(Some(&roots), cx);
            }
        });
    }
}

pub(crate) fn refresh_active_breadcrumb_if_stale(ed: &Entity<Editor>, roots: Vec<PathBuf>, cx: &mut App) {
    let ver = shared_cache().version();
    ed.update(cx, |ed, cx| {
        let stale_ver = ed.breadcrumb.resolved_cache_version != ver;
        let stale_roots = ed.breadcrumb.active_roots() != roots.as_slice();
        let missing = ed.breadcrumb.data.is_none() && !ed.breadcrumb.resolving;
        if stale_ver || stale_roots || missing {
            ed.refresh_breadcrumb_with_roots(Some(&roots), cx);
        }
    });
}

pub(crate) fn handle_library_index_change(
    last_seq: &std::cell::Cell<u64>,
    changes: crate::backlinks::LibraryChanges,
    active: Option<Entity<Editor>>,
    roots: Vec<PathBuf>,
    cx: &mut App,
) {
    match changes {
        crate::backlinks::LibraryChanges::None => return,
        crate::backlinks::LibraryChanges::Events(next, evs) => {
            last_seq.set(next);
            invalidate_breadcrumb_for_library_changes(&evs);
        }
        crate::backlinks::LibraryChanges::Full(next) => {
            last_seq.set(next);
            invalidate_breadcrumb_cache(None);
        }
    }
    if let Some(ed) = active {
        refresh_active_breadcrumb_if_stale(&ed, roots, cx);
    }
}

pub(crate) fn note_focus_handles(ed: &Editor, _cx: &App) -> Vec<FocusHandle> {
    let mut out = Vec::with_capacity(2);
    let src_focus = ed
        .modes
        .source_focus
        .clone()
        .filter(|_| ed.modes.source.is_some() && (ed.modes.is_source() || ed.is_split_shown()));
    if ed.rich_target() {
        out.push(ed.focus.clone());
        if let Some(sf) = src_focus {
            out.push(sf);
        }
    } else {
        if let Some(sf) = src_focus {
            out.push(sf);
        }
        if !ed.modes.is_source() {
            out.push(ed.focus.clone());
        }
    }
    out
}

pub(crate) fn pick_restore_focus_target(
    origin: Option<&FocusHandle>,
    tree_focus: Option<&FocusHandle>,
    note_handles: &[FocusHandle],
    shell_focus: &FocusHandle,
) -> FocusHandle {
    if let Some(h) = origin
        && (tree_focus.is_some_and(|t| t == h) || note_handles.iter().any(|n| n == h))
    {
        return h.clone();
    }
    note_handles
        .first()
        .cloned()
        .unwrap_or_else(|| shell_focus.clone())
}

#[derive(Default)]
pub(crate) struct BreadcrumbState {
    pub data: Option<BreadcrumbData>,
    pub open_menu: Option<usize>,
    pub pinned: bool,
    pub selected: Option<usize>,
    pub(crate) sep_hovered: Option<usize>,
    pub(crate) menu_hovered: bool,
    pub(crate) close_timer: Option<Task<()>>,
    pub sep_anchors: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pub(crate) seg_focus: RefCell<HashMap<usize, FocusHandle>>,
    pub(crate) sep_focus: RefCell<HashMap<usize, FocusHandle>>,
    pub(crate) menu_focus: RefCell<Option<FocusHandle>>,
    pub(crate) menu_subs: Vec<gpui::Subscription>,
    pub(crate) pending_menu_focus_restore: Cell<Option<usize>>,
    pub menu_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) menu_scroll: ScrollHandle,
    pub last_title_cache: Option<String>,
    pub(crate) resolve_gen: u64,
    pub(crate) resolve_task: Option<Task<()>>,
    pub(crate) resolving: bool,
    pub(crate) resolved_target: Option<PathBuf>,
    pub(crate) resolved_roots: Vec<PathBuf>,
    pub(crate) pending_roots: Option<Vec<PathBuf>>,
    pub(crate) resolved_cache_version: u64,
    #[cfg(feature = "shot")]
    pub(crate) stale_drops: u64,
    #[cfg(feature = "shot")]
    pub(crate) last_close_caller: Option<String>,
    #[cfg(feature = "shot")]
    pub(crate) layout_items: Rc<RefCell<Vec<(String, Option<Bounds<Pixels>>)>>>,
    #[cfg(feature = "shot")]
    pub(crate) menu_row_bounds: Rc<RefCell<Vec<Option<Bounds<Pixels>>>>>,
}

impl BreadcrumbState {
    pub fn has_open_menu(&self) -> bool {
        self.open_menu.is_some()
    }

    pub(crate) fn active_roots(&self) -> &[PathBuf] {
        self.pending_roots.as_deref().unwrap_or(&self.resolved_roots)
    }

    pub(crate) fn set_sync_data(
        &mut self,
        target: Option<PathBuf>,
        roots: Vec<PathBuf>,
        data: Option<BreadcrumbData>,
    ) {
        self.resolve_gen = self.resolve_gen.wrapping_add(1);
        self.resolve_task = None;
        self.resolving = false;
        self.pending_roots = None;
        self.resolved_target = target;
        self.resolved_roots = roots;
        self.resolved_cache_version = shared_cache().version();
        self.data = data;
    }

    pub(crate) fn apply_resolved(
        &mut self,
        resolve_gen: u64,
        expected_target: &Path,
        live_target: &Path,
        expected_roots: &[PathBuf],
        live_roots: &[PathBuf],
        cache_version: u64,
        data: Option<BreadcrumbData>,
    ) -> bool {
        if self.resolve_gen != resolve_gen
            || expected_target != live_target
            || expected_roots != live_roots
        {
            #[cfg(feature = "shot")]
            {
                self.stale_drops += 1;
            }
            return false;
        }
        self.data = data;
        self.resolving = false;
        self.resolve_task = None;
        self.pending_roots = None;
        self.resolved_target = Some(live_target.to_path_buf());
        self.resolved_roots = live_roots.to_vec();
        self.resolved_cache_version = cache_version;
        true
    }

    pub(crate) fn seg_focus_handle(&self, seg_ix: usize, cx: &App) -> FocusHandle {
        self.seg_focus
            .borrow_mut()
            .entry(seg_ix)
            .or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0))
            .clone()
    }

    pub(crate) fn sep_focus_handle(&self, target_ix: usize, cx: &App) -> FocusHandle {
        self.sep_focus
            .borrow_mut()
            .entry(target_ix)
            .or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0))
            .clone()
    }

    pub(crate) fn menu_focus_handle(&self, cx: &App) -> FocusHandle {
        self.menu_focus
            .borrow_mut()
            .get_or_insert_with(|| cx.focus_handle())
            .clone()
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn focused_seg(&self, window: &Window) -> Option<usize> {
        self.seg_focus
            .borrow()
            .iter()
            .find_map(|(&ix, fh)| fh.is_focused(window).then_some(ix))
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn focused_sep(&self, window: &Window) -> Option<usize> {
        self.sep_focus
            .borrow()
            .iter()
            .find_map(|(&ix, fh)| fh.is_focused(window).then_some(ix))
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn is_menu_focused(&self, window: &Window) -> bool {
        self.menu_focus
            .borrow()
            .as_ref()
            .is_some_and(|fh| fh.is_focused(window))
    }

    #[cfg(feature = "shot")]
    pub(crate) fn menu_scroll_offset_y(&self) -> f32 {
        -f32::from(self.menu_scroll.offset().y)
    }
}

fn update_breadcrumb_leaf_title(data: &mut BreadcrumbData, title: Option<&str>, file: &std::path::Path) {
    let Some(last) = data.segments.last_mut() else {
        return;
    };
    let trimmed = title.map(str::trim).filter(|s| !s.is_empty());
    if data.kind != SegmentKind::Note {
        if matches!(last.kind, SegmentKind::Root | SegmentKind::Folder) {
            if let Some(h1) = trimmed {
                last.name = h1.to_string();
            } else if let Some(parent) = file.parent().filter(|p| !p.as_os_str().is_empty()) {
                last.name = marklore_core::library::path_display_name(parent);
            }
        }
    } else if let Some(h1) = trimmed {
        last.name = h1.to_string();
    } else if let Some(stem) = file.file_stem().and_then(|s| s.to_str()) {
        last.name = stem.to_string();
    }
}

impl Editor {
    pub(crate) fn collect_breadcrumb_roots(&self, cx: &App) -> Vec<PathBuf> {
        let idx_roots = self
            .library_index
            .as_ref()
            .map(|index| index.read(cx).roots.clone())
            .unwrap_or_default();
        let known = self.breadcrumb.active_roots();
        let mut roots = if !known.is_empty()
            && (idx_roots.is_empty()
                || (known.len() == idx_roots.len()
                    && known.iter().all(|r| idx_roots.contains(r))))
        {
            known.to_vec()
        } else {
            idx_roots
        };
        if let Some(root) = &self.library_root
            && !roots
                .iter()
                .any(|r| marklore_core::library::relative_to_root(r, root).is_ok_and(|p| p.as_os_str().is_empty()))
        {
            roots.push(root.clone());
        }
        roots
    }

    pub(crate) fn refresh_breadcrumb_with_roots(
        &mut self,
        roots: Option<&[PathBuf]>,
        cx: &mut Context<Self>,
    ) {
        if let Some(folder) = self
            .index_view
            .as_ref()
            .and_then(|ix| ix.generated_folder.clone())
        {
            self.schedule_folder_breadcrumb_resolve_with_roots(folder, roots, cx);
        } else {
            self.schedule_breadcrumb_resolve_with_roots(roots, cx);
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn schedule_breadcrumb_resolve(&mut self, cx: &mut Context<Self>) {
        self.schedule_breadcrumb_resolve_with_roots(None, cx);
    }

    pub(crate) fn schedule_breadcrumb_resolve_with_roots(
        &mut self,
        roots_override: Option<&[PathBuf]>,
        cx: &mut Context<Self>,
    ) {
        let t_ui = std::time::Instant::now();
        let roots = roots_override
            .map(|r| r.to_vec())
            .unwrap_or_else(|| self.collect_breadcrumb_roots(cx));
        let target = self.file.clone();
        if roots.is_empty() || target.as_os_str().is_empty() {
            self.breadcrumb.set_sync_data(None, roots, None);
            self.close_breadcrumb_menu(cx);
            cx.notify();
            return;
        }
        let title = leading_h1_title(&self.doc);
        let keep_existing = self.breadcrumb.data.is_some()
            && self.breadcrumb.resolved_target.as_deref() == Some(target.as_path())
            && self.breadcrumb.active_roots() == roots.as_slice();
        if !keep_existing {
            self.breadcrumb.data = plain_breadcrumb_for_note(&roots, &target, title.as_deref());
            self.breadcrumb.last_title_cache = title.clone();
            self.close_breadcrumb_menu(cx);
        }

        self.breadcrumb.resolve_gen = self.breadcrumb.resolve_gen.wrapping_add(1);
        self.breadcrumb.resolving = true;
        self.breadcrumb.pending_roots = Some(roots.clone());
        let resolve_gen = self.breadcrumb.resolve_gen;
        let cache_ver = shared_cache().version();
        let roots_bg = roots.clone();
        let target_cmp = target.clone();
        let title_bg = title;
        let bg = cx.background_executor().spawn(async move {
            resolve_breadcrumb_with_roots(&roots_bg, &target, title_bg.as_deref(), Some(shared_cache()))
        });
        self.breadcrumb.resolve_task = Some(cx.spawn(async move |this, cx| {
            let resolved = bg.await;
            let _ = this.update(cx, |ed, cx| {
                let live_roots = ed.breadcrumb.active_roots().to_vec();
                if !ed.breadcrumb.apply_resolved(
                    resolve_gen,
                    &target_cmp,
                    &ed.file,
                    &roots,
                    &live_roots,
                    cache_ver,
                    resolved,
                ) {
                    return;
                }
                let live_title = leading_h1_title(&ed.doc);
                ed.breadcrumb.last_title_cache = live_title.clone();
                let is_gen = ed.is_generated_index();
                if let Some(data) = &mut ed.breadcrumb.data
                    && !is_gen
                {
                    update_breadcrumb_leaf_title(data, live_title.as_deref(), &ed.file);
                }
                ed.close_breadcrumb_menu(cx);
                cx.notify();
            });
        }));
        if crate::trace::enabled() {
            let ui_ms = t_ui.elapsed().as_secs_f64() * 1000.0;
            crate::trace::log_line(format!(
                "TRACE breadcrumb_resolve_ui kind=note ui_ms={ui_ms:.3} gen={resolve_gen}"
            ));
        }
        cx.notify();
    }

    pub(crate) fn schedule_folder_breadcrumb_resolve(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.schedule_folder_breadcrumb_resolve_with_roots(folder, None, cx);
    }

    pub(crate) fn schedule_folder_breadcrumb_resolve_with_roots(
        &mut self,
        folder: PathBuf,
        roots_override: Option<&[PathBuf]>,
        cx: &mut Context<Self>,
    ) {
        let t_ui = std::time::Instant::now();
        let roots = roots_override
            .map(|r| r.to_vec())
            .unwrap_or_else(|| self.collect_breadcrumb_roots(cx));
        if roots.is_empty() || folder.as_os_str().is_empty() {
            self.breadcrumb.set_sync_data(None, roots, None);
            self.close_breadcrumb_menu(cx);
            cx.notify();
            return;
        }
        let keep_existing = self.breadcrumb.data.is_some()
            && self.breadcrumb.resolved_target.as_deref() == Some(folder.as_path())
            && self.breadcrumb.active_roots() == roots.as_slice();
        if !keep_existing {
            self.breadcrumb.data = plain_breadcrumb_for_folder(&roots, &folder);
            self.close_breadcrumb_menu(cx);
        }

        self.breadcrumb.resolve_gen = self.breadcrumb.resolve_gen.wrapping_add(1);
        self.breadcrumb.resolving = true;
        self.breadcrumb.pending_roots = Some(roots.clone());
        let resolve_gen = self.breadcrumb.resolve_gen;
        let cache_ver = shared_cache().version();
        let roots_bg = roots.clone();
        let folder_cmp = folder.clone();
        let bg = cx.background_executor().spawn(async move {
            resolve_folder_breadcrumb_with_roots(&roots_bg, &folder, Some(shared_cache()))
        });
        self.breadcrumb.resolve_task = Some(cx.spawn(async move |this, cx| {
            let resolved = bg.await;
            let _ = this.update(cx, |ed, cx| {
                let live_folder = ed.index_folder_path().unwrap_or_default();
                let live_roots = ed.breadcrumb.active_roots().to_vec();
                if !ed.breadcrumb.apply_resolved(
                    resolve_gen,
                    &folder_cmp,
                    &live_folder,
                    &roots,
                    &live_roots,
                    cache_ver,
                    resolved,
                ) {
                    return;
                }
                if ed.is_generated_index()
                    && let Some(title) = ed
                        .breadcrumb
                        .data
                        .as_ref()
                        .and_then(|d| d.segments.last())
                        .map(|s| s.name.clone())
                        .filter(|s| !s.is_empty())
                {
                    ed.apply_generated_folder_title(&title);
                }
                ed.close_breadcrumb_menu(cx);
                cx.notify();
            });
        }));
        if crate::trace::enabled() {
            let ui_ms = t_ui.elapsed().as_secs_f64() * 1000.0;
            crate::trace::log_line(format!(
                "TRACE breadcrumb_resolve_ui kind=folder ui_ms={ui_ms:.3} gen={resolve_gen}"
            ));
        }
        cx.notify();
    }

    /// Updates the leaf breadcrumb segment's display name when the note's
    /// leading level-1 heading changes during editing (without disk I/O).
    pub(crate) fn refresh_breadcrumb_title(&mut self) {
        if self.is_generated_index() {
            return;
        }
        let Some(data) = &mut self.breadcrumb.data else {
            return;
        };
        let title = leading_h1_title(&self.doc);
        if self.breadcrumb.last_title_cache == title {
            return;
        }
        self.breadcrumb.last_title_cache = title.clone();
        update_breadcrumb_leaf_title(data, title.as_deref(), &self.file);
    }

    #[track_caller]
    pub(crate) fn close_breadcrumb_menu(&mut self, cx: &mut Context<Self>) {
        self.breadcrumb.close_timer = None;
        self.breadcrumb.pinned = false;
        self.breadcrumb.selected = None;
        self.breadcrumb.menu_hovered = false;
        self.breadcrumb.menu_subs.clear();
        self.close_contents_peek(crate::linkpreview::ContentsSurface::BreadcrumbMenu, cx);
        if let Some(prev) = self.breadcrumb.open_menu.take() {
            self.breadcrumb.pending_menu_focus_restore.set(Some(prev));
            #[cfg(feature = "shot")]
            {
                let loc = std::panic::Location::caller();
                self.breadcrumb.last_close_caller = Some(format!("{}:{}", loc.file(), loc.line()));
            }
            self.breadcrumb.menu_bounds.set(None);
            self.breadcrumb.menu_scroll.set_offset(point(px(0.0), px(0.0)));
            cx.notify();
        }
    }

    fn sep_is_button(&self, ix: usize) -> bool {
        self.has_breadcrumb_bar()
            && self.breadcrumb.data.as_ref().is_some_and(|d| {
                matches!(
                    segment_separators(&d.segments).get(ix),
                    Some(SeparatorKind::Button(_))
                )
            })
    }

    fn restore_opener_or_origin(&mut self, opener: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = opener
            && self.sep_is_button(ix)
        {
            let focus = self.breadcrumb.sep_focus_handle(ix, cx);
            window.focus(&focus, cx);
        } else {
            self.focus_note_from_breadcrumb(window, cx);
        }
    }

    #[track_caller]
    pub(crate) fn close_breadcrumb_menu_restore_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opener = self.breadcrumb.open_menu;
        self.close_breadcrumb_menu(cx);
        self.breadcrumb.pending_menu_focus_restore.set(None);
        self.restore_opener_or_origin(opener, window, cx);
    }

    fn tab_from_breadcrumb_menu(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let opener = self.breadcrumb.open_menu;
        self.close_breadcrumb_menu(cx);
        self.breadcrumb.pending_menu_focus_restore.set(None);
        if let Some(ix) = opener
            && self.sep_is_button(ix)
        {
            let focus = self.breadcrumb.sep_focus_handle(ix, cx);
            window.focus(&focus, cx);
        } else {
            self.focus_note_from_breadcrumb(window, cx);
        }
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        window.refresh();
    }

    pub(crate) fn reconcile_breadcrumb_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pending = self.breadcrumb.pending_menu_focus_restore.take();
        if self.breadcrumb.is_menu_focused(window)
            && (pending.is_some() || !self.breadcrumb.has_open_menu())
        {
            let ed = cx.entity();
            window.defer(cx, move |window, cx| {
                let _ = ed.update(cx, |e, cx| {
                    if e.breadcrumb.is_menu_focused(window) {
                        e.restore_opener_or_origin(pending, window, cx);
                    }
                });
            });
            return;
        }
        let seg_stale = self.breadcrumb.focused_seg(window).is_some_and(|ix| {
            !self.has_breadcrumb_bar()
                || self
                    .breadcrumb
                    .data
                    .as_ref()
                    .and_then(|d| d.segments.get(ix))
                    .is_none_or(|s| !s.clickable)
        });
        let sep_stale = self
            .breadcrumb
            .focused_sep(window)
            .is_some_and(|ix| !self.sep_is_button(ix));
        if seg_stale || sep_stale {
            let ed = cx.entity();
            window.defer(cx, move |window, cx| {
                let _ = ed.update(cx, |e, cx| e.focus_note_from_breadcrumb(window, cx));
            });
        }
    }

    pub(crate) fn open_breadcrumb_menu(
        &mut self,
        seg_ix: usize,
        pin: bool,
        focus_menu: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.breadcrumb.close_timer = None;
        self.breadcrumb.pending_menu_focus_restore.set(None);
        #[cfg(feature = "shot")]
        {
            self.breadcrumb.last_close_caller = None;
        }
        if self.breadcrumb.open_menu != Some(seg_ix) {
            self.close_contents_peek(crate::linkpreview::ContentsSurface::BreadcrumbMenu, cx);
            self.dismiss_link_preview(false, cx);
            self.breadcrumb.open_menu = Some(seg_ix);
            self.breadcrumb.pinned = pin;
            self.breadcrumb.selected = focus_menu.then_some(0);
            self.breadcrumb.menu_hovered = false;
            self.breadcrumb.menu_bounds.set(None);
            self.breadcrumb.menu_scroll.set_offset(point(px(0.0), px(0.0)));
        } else if pin {
            self.breadcrumb.pinned = true;
            if focus_menu && self.breadcrumb.selected.is_none() {
                self.breadcrumb.selected = Some(0);
            }
        }
        if focus_menu {
            let focus = self.breadcrumb.menu_focus_handle(cx);
            window.focus(&focus, cx);
            let blur_sub = cx.on_blur(&focus, window, |ed, w, cx| {
                let in_preview = ed.note_peek().is_some_and(|pk| {
                    let pk = pk.read(cx);
                    pk.is_card_focused(w)
                        && pk.is_surface_active(crate::linkpreview::ContentsSurface::BreadcrumbMenu)
                        && pk.contents_row(cx.entity_id()).is_some()
                });
                if !in_preview {
                    ed.close_breadcrumb_menu(cx);
                }
            });
            let act_sub = cx.observe_window_activation(window, |ed, w, cx| {
                if !w.is_window_active() {
                    ed.close_breadcrumb_menu(cx);
                }
            });
            self.breadcrumb.menu_subs = vec![blur_sub, act_sub];
            if let Some(pk) = self.note_peek() {
                let card = pk.read(cx).card_focus_handle().clone();
                let card_blur = cx.on_blur(&card, window, |ed, w, cx| {
                    if !ed.breadcrumb.is_menu_focused(w) {
                        ed.close_breadcrumb_menu(cx);
                    }
                });
                self.breadcrumb.menu_subs.push(card_blur);
            }
        }
        cx.notify();
    }

    pub(crate) fn click_breadcrumb_sep(
        &mut self,
        seg_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.breadcrumb.close_timer = None;
        if self.breadcrumb.open_menu == Some(seg_ix) {
            if !self.breadcrumb.pinned {
                self.open_breadcrumb_menu(seg_ix, true, false, window, cx);
            } else {
                self.close_breadcrumb_menu(cx);
            }
        } else {
            self.open_breadcrumb_menu(seg_ix, true, false, window, cx);
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn toggle_breadcrumb_menu(&mut self, seg_ix: usize, cx: &mut Context<Self>) {
        self.breadcrumb.close_timer = None;
        if self.breadcrumb.open_menu == Some(seg_ix) {
            self.close_breadcrumb_menu(cx);
        } else {
            self.close_contents_peek(crate::linkpreview::ContentsSurface::BreadcrumbMenu, cx);
            self.dismiss_link_preview(false, cx);
            #[cfg(feature = "shot")]
            {
                self.breadcrumb.last_close_caller = None;
            }
            self.breadcrumb.open_menu = Some(seg_ix);
            self.breadcrumb.pinned = true;
            self.breadcrumb.selected = None;
            self.breadcrumb.menu_bounds.set(None);
            self.breadcrumb.menu_scroll.set_offset(point(px(0.0), px(0.0)));
            cx.notify();
        }
    }

    fn schedule_breadcrumb_close(&mut self, cx: &mut Context<Self>) {
        self.breadcrumb.close_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(bcss::CLOSE_GRACE_MS))
                .await;
            let _ = this.update(cx, |ed, cx| {
                ed.breadcrumb.close_timer = None;
                let peek_holding = ed.note_peek().is_some_and(|pk| {
                    let p = pk.read(cx);
                    p.is_surface_active(crate::linkpreview::ContentsSurface::BreadcrumbMenu)
                        && !p.has_leave_timer()
                });
                if !ed.breadcrumb.pinned
                    && !ed.breadcrumb.menu_hovered
                    && !peek_holding
                    && ed.breadcrumb.sep_hovered != ed.breadcrumb.open_menu
                {
                    ed.close_breadcrumb_menu(cx);
                }
            });
        }));
    }

    pub(crate) fn on_breadcrumb_peek_closed(&mut self, cx: &mut Context<Self>) {
        if !self.breadcrumb.pinned
            && self.breadcrumb.has_open_menu()
            && !self.breadcrumb.menu_hovered
            && self.breadcrumb.sep_hovered != self.breadcrumb.open_menu
        {
            self.schedule_breadcrumb_close(cx);
        }
    }

    fn on_breadcrumb_sep_hover(&mut self, seg_ix: usize, hovered: bool, cx: &mut Context<Self>) {
        if hovered {
            self.breadcrumb.sep_hovered = Some(seg_ix);
            self.breadcrumb.close_timer = None;
            if self.breadcrumb.open_menu != Some(seg_ix) {
                self.close_contents_peek(crate::linkpreview::ContentsSurface::BreadcrumbMenu, cx);
                self.dismiss_link_preview(false, cx);
                #[cfg(feature = "shot")]
                {
                    self.breadcrumb.last_close_caller = None;
                }
                self.breadcrumb.open_menu = Some(seg_ix);
                self.breadcrumb.pinned = false;
                self.breadcrumb.selected = None;
                self.breadcrumb.menu_hovered = false;
                self.breadcrumb.menu_bounds.set(None);
                self.breadcrumb.menu_scroll.set_offset(point(px(0.0), px(0.0)));
                cx.notify();
            }
        } else {
            if self.breadcrumb.sep_hovered == Some(seg_ix) {
                self.breadcrumb.sep_hovered = None;
            }
            if !self.breadcrumb.pinned
                && self.breadcrumb.open_menu == Some(seg_ix)
                && !self.breadcrumb.menu_hovered
            {
                self.schedule_breadcrumb_close(cx);
            }
        }
    }

    fn on_breadcrumb_menu_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.breadcrumb.menu_hovered = hovered;
        if hovered {
            self.breadcrumb.close_timer = None;
        } else if !self.breadcrumb.pinned
            && self.breadcrumb.open_menu.is_some()
            && self.breadcrumb.sep_hovered != self.breadcrumb.open_menu
        {
            self.schedule_breadcrumb_close(cx);
        }
    }

    fn open_menu_siblings_len(&self) -> usize {
        let Some(seg_ix) = self.breadcrumb.open_menu else {
            return 0;
        };
        self.breadcrumb
            .data
            .as_ref()
            .and_then(|d| d.segments.get(seg_ix))
            .map_or(0, |s| s.siblings.len())
    }

    fn move_breadcrumb_selection(&mut self, forward: bool, cx: &mut Context<Self>) {
        let next = step_sibling_selection(self.open_menu_siblings_len(), self.breadcrumb.selected, forward);
        self.select_breadcrumb_row(next, cx);
    }

    fn select_breadcrumb_edge(&mut self, end: bool, cx: &mut Context<Self>) {
        self.select_breadcrumb_row(edge_sibling_selection(self.open_menu_siblings_len(), end), cx);
    }

    fn select_breadcrumb_row(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        self.breadcrumb.selected = row;
        if let Some(ix) = row {
            self.breadcrumb.menu_scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn confirm_breadcrumb_selection(&mut self, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(seg_ix), Some(sib_ix)) = (self.breadcrumb.open_menu, self.breadcrumb.selected)
        else {
            return;
        };
        self.activate_breadcrumb_sibling(seg_ix, sib_ix, disposition, window, cx);
    }

    pub(crate) fn focus_breadcrumb_segment(
        &mut self,
        seg_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let len = self.breadcrumb.data.as_ref().map_or(0, |d| d.segments.len());
        if seg_ix >= len {
            return;
        }
        let fh = self.breadcrumb.seg_focus_handle(seg_ix, cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(crate) fn focus_note_from_breadcrumb(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_breadcrumb_menu(cx);
        self.breadcrumb.pending_menu_focus_restore.set(None);
        let note_fs = note_focus_handles(self, cx);
        if let Some(shell) = self.ai_marks.shell.as_ref().and_then(|w| w.upgrade()) {
            let _ = shell.update(cx, |s, cx| s.restore_focus_origin_with(&note_fs, window, cx));
        } else if let Some(target) = note_fs.first() {
            window.focus(target, cx);
        }
        cx.notify();
    }

    pub(crate) fn activate_breadcrumb_segment(
        &mut self,
        seg_ix: usize,
        disposition: OpenDisposition,
        cx: &mut Context<Self>,
    ) {
        self.close_breadcrumb_menu(cx);
        let Some(seg) = self
            .breadcrumb
            .data
            .as_ref()
            .and_then(|d| d.segments.get(seg_ix))
            .cloned()
        else {
            return;
        };
        if !seg.clickable {
            return;
        }
        let Some(path) = seg.path else { return };
        let target = match seg.kind {
            SegmentKind::Root | SegmentKind::Folder => OpenTarget::Folder(path),
            SegmentKind::Note => OpenTarget::Note { path, anchor: None },
            SegmentKind::Page => return,
        };
        self.emit_event(EditorEvent::Open { target, disposition }, cx);
    }

    pub(crate) fn activate_breadcrumb_sibling(
        &mut self,
        seg_ix: usize,
        sib_ix: usize,
        disposition: OpenDisposition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sib = self
            .breadcrumb
            .data
            .as_ref()
            .and_then(|d| d.segments.get(seg_ix))
            .and_then(|s| s.siblings.get(sib_ix))
            .cloned();
        let was_menu_focused = self.breadcrumb.is_menu_focused(window);
        let opener = self.breadcrumb.open_menu;
        self.close_breadcrumb_menu(cx);
        self.breadcrumb.pending_menu_focus_restore.set(None);
        let Some(sib) = sib.filter(|s| !s.current) else {
            if was_menu_focused {
                self.restore_opener_or_origin(opener, window, cx);
            }
            return;
        };
        let Some(path) = sib.path else {
            if was_menu_focused {
                self.restore_opener_or_origin(opener, window, cx);
            }
            return;
        };
        let target = match sib.kind {
            SegmentKind::Root | SegmentKind::Folder => OpenTarget::Folder(path),
            SegmentKind::Note => OpenTarget::Note { path, anchor: None },
            SegmentKind::Page => {
                if was_menu_focused {
                    self.restore_opener_or_origin(opener, window, cx);
                }
                return;
            }
        };
        self.emit_event(EditorEvent::Open { target, disposition }, cx);
    }

    pub(crate) fn has_breadcrumb_bar(&self) -> bool {
        !self.modes.is_source()
            && crate::settings::current().show_breadcrumb
            && self
                .breadcrumb
                .data
                .as_ref()
                .is_some_and(|d| !d.segments.is_empty())
    }

    pub(crate) fn breadcrumb_anchor_contains(&self, pos: gpui::Point<Pixels>) -> bool {
        let Some(ix) = self.breadcrumb.open_menu else {
            return false;
        };
        self.breadcrumb
            .sep_anchors
            .borrow()
            .get(&ix)
            .is_some_and(|b| b.contains(&pos))
    }

    /// Height of the breadcrumb row above the note's first block. Without a
    /// breadcrumb (single file, or the setting off) the note keeps this inset,
    /// so its first line never sits right under the top bar.
    pub(crate) fn breadcrumb_bar_height_for(ui: crate::shell_style::UiScale) -> f32 {
        space::S3 + ui.badge_h + space::S2
    }

    pub(crate) fn breadcrumb_bar_height() -> f32 {
        Self::breadcrumb_bar_height_for(crate::shell_style::ui_scale())
    }

    pub(crate) fn render_breadcrumb_bar(
        &self,
        this: &Entity<Editor>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        if !crate::settings::current().show_breadcrumb {
            return None;
        }
        let data = self.breadcrumb.data.as_ref()?;
        if data.segments.is_empty() {
            return None;
        }
        let p = crate::theme::palette();
        let nc = crate::theme::nav_chrome();
        self.breadcrumb.sep_anchors.borrow_mut().clear();
        #[cfg(feature = "shot")]
        self.breadcrumb.layout_items.borrow_mut().clear();

        let mut row = div()
            .id("note-breadcrumb")
            .relative()
            .w_full()
            .pt(px(space::S3))
            .pb(px(space::S2))
            .flex()
            .items_center()
            .flex_nowrap()
            .overflow_hidden()
            .font(ui_font(cx))
            .text_size(px(crate::shell_style::ui_scale().xs.size))
            .line_height(px(crate::shell_style::ui_scale().xs.line_height))
            .text_color(nc.bc_ink)
            .when(cfg!(feature = "shot"), |d| {
                #[cfg(feature = "shot")]
                {
                    d.child(crate::chromefont::probe("breadcrumb-bar"))
                }
                #[cfg(not(feature = "shot"))]
                d
            });

        let seg_count = data.segments.len();
        let seps = segment_separators(&data.segments);
        for (ix, seg) in data.segments.iter().enumerate() {
            let label = div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(seg.name.clone());

            #[cfg(feature = "shot")]
            let seg_slot = {
                let mut items = self.breadcrumb.layout_items.borrow_mut();
                let slot = items.len();
                items.push((format!("seg:{ix}:{}", seg.name), None));
                slot
            };

            let seg_focus = self
                .breadcrumb
                .seg_focus_handle(ix, cx)
                .tab_stop(seg.clickable)
                .tab_index(0);
            let seg_focused = seg_focus.is_focused(window);
            let ed_activate = this.clone();
            let ed_new_tab = this.clone();
            let ed_prev = this.clone();
            let ed_next = this.clone();
            let ed_esc = this.clone();
            let (pad_left, pad_right, ink) = segment_look(ix, seg.clickable);

            let mut item_div = div()
                .id(("bc-seg", ix))
                .relative()
                .flex_initial()
                .min_w_0()
                .max_w(px(bcss::ITEM_MAX_W))
                .h(px(crate::shell_style::ui_scale().badge_h))
                .flex()
                .items_center()
                .rounded(px(radius::SM))
                .track_focus(&seg_focus)
                .key_context("BreadcrumbSeg")
                .tooltip(crate::tooltip::Tooltip::text(seg.name.clone()))
                .pl(px(pad_left))
                .pr(px(pad_right))
                .text_color(ink)
                .when(seg.clickable, |d| {
                    let ed = this.clone();
                    d.when(ix == 0, |d| d.ml(px(-pad_left)))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover).text_color(p.ink))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .map(|d| {
                            on_open_click(d, move |ev, _, cx| {
                                ed.update(cx, |e, cx| e.activate_breadcrumb_segment(ix, OpenDisposition::of_click(ev), cx));
                            })
                        })
                })
                .when(seg_focused, |d| d.bg(p.hover).text_color(p.ink))
                .on_action(move |_: &BreadcrumbSegActivate, _, cx| {
                    ed_activate.update(cx, |e, cx| e.activate_breadcrumb_segment(ix, OpenDisposition::Default, cx));
                    cx.stop_propagation();
                })
                .on_action(move |_: &BreadcrumbSegOpenNewTab, _, cx| {
                    ed_new_tab.update(cx, |e, cx| e.activate_breadcrumb_segment(ix, OpenDisposition::NewTab, cx));
                    cx.stop_propagation();
                })
                .on_action(move |_: &BreadcrumbBarPrev, window, cx| {
                    if let Some(prev) = step_segment_index(seg_count, ix, false) {
                        ed_prev.update(cx, |e, cx| e.focus_breadcrumb_segment(prev, window, cx));
                    }
                    cx.stop_propagation();
                })
                .on_action(move |_: &BreadcrumbBarNext, window, cx| {
                    if let Some(next) = step_segment_index(seg_count, ix, true) {
                        ed_next.update(cx, |e, cx| e.focus_breadcrumb_segment(next, window, cx));
                    }
                    cx.stop_propagation();
                })
                .on_action(move |_: &BreadcrumbBarEscape, window, cx| {
                    ed_esc.update(cx, |e, cx| e.focus_note_from_breadcrumb(window, cx));
                    cx.stop_propagation();
                })
                .on_action(|_: &BreadcrumbBarTab, window, cx| {
                    window.focus_next(cx);
                    window.refresh();
                    cx.stop_propagation();
                })
                .on_action(|_: &BreadcrumbBarShiftTab, window, cx| {
                    window.focus_prev(cx);
                    window.refresh();
                    cx.stop_propagation();
                })
                .child(label);
            if seg_focused {
                item_div = item_div.child(
                    crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Button),
                );
            }
            #[cfg(feature = "shot")]
            let item_div = {
                let items = self.breadcrumb.layout_items.clone();
                item_div.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, _, _| {
                            if let Some(entry) = items.borrow_mut().get_mut(seg_slot) {
                                entry.1 = Some(bounds);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            };
            row = row.child(item_div);

            let sep = seps.get(ix).copied().unwrap_or(SeparatorKind::None);
            let look = sep.look();
            match sep {
                SeparatorKind::Button(target_ix) => {
                    let is_open = self.breadcrumb.open_menu == Some(target_ix);
                    let sep_focus = self.breadcrumb.sep_focus_handle(target_ix, cx);
                    let is_focused = sep_focus.is_focused(window);
                    let ed_hover = this.clone();
                    let ed_click = this.clone();
                    let ed_open = this.clone();
                    let ed_close = this.clone();
                    let ed_sep_prev = this.clone();
                    let ed_sep_next = this.clone();
                    let anchors = self.breadcrumb.sep_anchors.clone();
                    #[cfg(feature = "shot")]
                    let (btn_slot, layout_items) = {
                        let mut items = self.breadcrumb.layout_items.borrow_mut();
                        let slot = items.len();
                        items.push((format!("btn:{target_ix}"), None));
                        (slot, self.breadcrumb.layout_items.clone())
                    };
                    let sep_btn = div()
                        .id(("bc-sep", ix))
                        .relative()
                        .flex_none()
                        .w(px(look.width))
                        .h(px(crate::shell_style::ui_scale().badge_h))
                        .mx(px(look.margin))
                        .rounded(px(radius::SM))
                        .when(is_focused, |d| {
                            d.child(crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Button))
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .track_focus(&sep_focus)
                        .key_context("BreadcrumbSep")
                        .opacity(if is_open || is_focused { 1.0 } else { look.opacity })
                        .when(is_open || is_focused, |d| d.bg(p.hover))
                        .hover(move |s| s.bg(p.hover).opacity(1.0))
                        .when(!is_open, |d| d.tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("切换同级条目"))))
                        .on_hover(move |hovered, _, cx| {
                            ed_hover.update(cx, |e, cx| e.on_breadcrumb_sep_hover(target_ix, *hovered, cx));
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            ed_click.update(cx, |e, cx| e.click_breadcrumb_sep(target_ix, window, cx));
                        })
                        .on_action(move |_: &BreadcrumbOpenMenu, window, cx| {
                            ed_open.update(cx, |e, cx| e.open_breadcrumb_menu(target_ix, true, true, window, cx));
                        })
                        .on_action(move |_: &BreadcrumbBarPrev, window, cx| {
                            ed_sep_prev.update(cx, |e, cx| e.focus_breadcrumb_segment(target_ix, window, cx));
                            cx.stop_propagation();
                        })
                        .on_action(move |_: &BreadcrumbBarNext, window, cx| {
                            if target_ix + 1 < seg_count {
                                ed_sep_next.update(cx, |e, cx| e.focus_breadcrumb_segment(target_ix + 1, window, cx));
                            }
                            cx.stop_propagation();
                        })
                        .on_action(|_: &BreadcrumbBarTab, window, cx| {
                            window.focus_next(cx);
                            window.refresh();
                            cx.stop_propagation();
                        })
                        .on_action(|_: &BreadcrumbBarShiftTab, window, cx| {
                            window.focus_prev(cx);
                            window.refresh();
                            cx.stop_propagation();
                        })
                        .on_action(move |_: &BreadcrumbMenuClose, window, cx| {
                            ed_close.update(cx, |e, cx| {
                                if e.breadcrumb.has_open_menu() {
                                    e.close_breadcrumb_menu_restore_focus(window, cx);
                                } else {
                                    e.focus_note_from_breadcrumb(window, cx);
                                }
                            });
                            cx.stop_propagation();
                        })
                        .child(icons::icon(
                            Icon::ChevronRight,
                            icons::COMPACT_GLYPH,
                            if is_open || is_focused { p.ink } else { nc.bc_ink },
                        ))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, _, _| {
                                    anchors.borrow_mut().insert(target_ix, bounds);
                                    #[cfg(feature = "shot")]
                                    if let Some(entry) = layout_items.borrow_mut().get_mut(btn_slot) {
                                        entry.1 = Some(bounds);
                                    }
                                },
                            )
                            .absolute()
                            .inset_0(),
                        );
                    row = row.child(sep_btn);
                }
                SeparatorKind::Static => {
                    let static_div = div()
                        .relative()
                        .flex_none()
                        .w(px(look.width))
                        .h(px(crate::shell_style::ui_scale().badge_h))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(look.opacity)
                        .child(icons::icon(
                            Icon::ChevronRight,
                            icons::COMPACT_GLYPH,
                            nc.bc_ink,
                        ));
                    #[cfg(feature = "shot")]
                    let static_div = {
                        let static_slot = {
                            let mut items = self.breadcrumb.layout_items.borrow_mut();
                            let slot = items.len();
                            items.push((format!("static:{ix}"), None));
                            slot
                        };
                        let items = self.breadcrumb.layout_items.clone();
                        static_div.child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, _, _| {
                                    if let Some(entry) = items.borrow_mut().get_mut(static_slot) {
                                        entry.1 = Some(bounds);
                                    }
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                    };
                    row = row.child(static_div);
                }
                SeparatorKind::None => {}
            }
        }
        Some(row.into_any_element())
    }

    pub(crate) fn render_breadcrumb_menu(
        &self,
        this: &Entity<Editor>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        if !crate::settings::current().show_breadcrumb {
            return None;
        }
        let seg_ix = self.breadcrumb.open_menu?;
        let data = self.breadcrumb.data.as_ref()?;
        let seg = data.segments.get(seg_ix)?;
        if seg.siblings.is_empty() {
            return None;
        }
        let anchor = self.breadcrumb.sep_anchors.borrow().get(&seg_ix).copied()?;
        let p = crate::theme::palette();
        let origin = place_breadcrumb_menu(anchor, seg.siblings.len(), window.viewport_size());

        let has_folders = seg
            .siblings
            .iter()
            .any(|s| matches!(s.kind, SegmentKind::Root | SegmentKind::Folder));
        let menu_focus = self.breadcrumb.menu_focus_handle(cx);
        let menu_focused = menu_focus.is_focused(window);
        let ed_menu_hover = this.clone();

        let mut panel = crate::shell_style::elevation::apply_depth(
            div()
                .id("breadcrumb-menu")
                .min_w(px(180.0))
                .max_w(px(bcss::MENU_MAX_W))
                .max_h(px(bcss::MENU_MAX_H))
                .overflow_y_scroll()
                .track_scroll(&self.breadcrumb.menu_scroll)
                .p(px(space::S1))
                .rounded(px(radius::MD))
                .bg(p.paper)
                .font(ui_font(cx)),
            crate::shell_style::elevation::Elevation::L1,
            crate::theme::current(),
        )
        .flex()
        .flex_col();

        #[cfg(feature = "shot")]
        {
            let mut rb = self.breadcrumb.menu_row_bounds.borrow_mut();
            rb.clear();
            rb.resize(seg.siblings.len(), None);
        }
        let peek_entity = self.note_peek();
        let list_id = this.entity_id();
        for (sib_ix, sib) in seg.siblings.iter().enumerate() {
            let is_dir = matches!(sib.kind, SegmentKind::Root | SegmentKind::Folder);
            let ring = menu_focused && self.breadcrumb.selected == Some(sib_ix);
            let (peek_row, peek_lit) = if sib.kind == SegmentKind::Note
                && let Some(pk) = peek_entity
                && let Some(path) = sib.path.as_deref()
            {
                let key = format!("breadcrumb:{seg_ix}:{sib_ix}:{}", sib.name);
                let root = self.library_root_for_path(path, cx);
                let row = crate::linkpreview::ContentsRow::new(pk, list_id, &key, path, root, cx).map(|r| {
                    r.in_popup(
                        crate::linkpreview::ContentsSurface::BreadcrumbMenu,
                        self.breadcrumb.menu_bounds.clone(),
                        None,
                        false,
                    )
                });
                (row, self.prose_peek.is_contents_source(&key))
            } else {
                (None, false)
            };
            let ed = this.clone();
            let ed_watch = this.downgrade();
            let mut item = div()
                .id(("bc-menu-item", sib_ix))
                .flex_none()
                .w_full()
                .h(px(crate::shell_style::ui_scale().row_h))
                .relative()
                .px(px(space::S2))
                .rounded(px(radius::SM))
                .when(ring || peek_lit, |d| d.bg(p.hover))
                .when(ring, |d| {
                    d.child(crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Row))
                })
                .flex()
                .items_center()
                .gap(px(space::S2))
                .cursor_pointer()
                .text_size(px(crate::shell_style::ui_scale().md.size))
                .line_height(px(crate::shell_style::ui_scale().md.line_height))
                .text_color(if sib.current { p.accent } else { p.ink })
                .hover(move |s| s.bg(p.hover))
                .when(!peek_lit, |d| d.tooltip(crate::tooltip::Tooltip::text(sib.name.clone())))
                .when_some(peek_row, |d, pr| {
                    pr.follow_with(d, move |on, _, cx| {
                        if on {
                            let _ = ed_watch.update(cx, |e, cx| e.watch_peek(cx));
                        }
                    })
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .map(|d| {
                    on_open_click(d, move |ev, window, cx| {
                        ed.update(cx, |e, cx| e.activate_breadcrumb_sibling(seg_ix, sib_ix, OpenDisposition::of_click(ev), window, cx));
                    })
                });

            #[cfg(feature = "shot")]
            {
                let rb = self.breadcrumb.menu_row_bounds.clone();
                item = item.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, _, _| {
                            if let Some(slot) = rb.borrow_mut().get_mut(sib_ix) {
                                *slot = Some(bounds);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                );
            }

            if has_folders {
                let icon_slot = div()
                    .flex_none()
                    .size(px(space::S4))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(is_dir, |d| {
                        d.child(icons::icon(Icon::Folder, icons::COMPACT_GLYPH, p.muted))
                    });
                item = item.child(icon_slot);
            }

            item = item
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(sib.name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .size(px(space::S4))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(sib.current, |d| {
                            d.child(icons::icon(Icon::Check, icons::COMPACT_GLYPH, p.accent))
                        }),
                );
            panel = panel.child(item);
        }

        panel = panel.child(crate::smooth_scroll::wheel_for_handle(
            "breadcrumb-menu-smooth",
            self.breadcrumb.menu_scroll.clone(),
            None,
        ));

        let frame = div()
            .id("breadcrumb-menu-frame")
            .relative()
            .occlude()
            .font(ui_font(cx))
            .on_hover(move |hovered, _, cx| {
                ed_menu_hover.update(cx, |e, cx| e.on_breadcrumb_menu_hover(*hovered, cx));
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(panel)
            .child(record_bounds(self.breadcrumb.menu_bounds.clone(), Some("breadcrumb-menu")));

        let ed_up = this.clone();
        let ed_down = this.clone();
        let ed_home = this.clone();
        let ed_end = this.clone();
        let ed_confirm = this.clone();
        let ed_close = this.clone();
        let ed_tab = this.clone();
        let ed_shift_tab = this.clone();
        let ed_new_tab = this.clone();

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .track_focus(&menu_focus)
                .key_context("BreadcrumbMenu")
                .on_action(move |_: &BreadcrumbMenuUp, _, cx| {
                    ed_up.update(cx, |e, cx| e.move_breadcrumb_selection(false, cx));
                })
                .on_action(move |_: &BreadcrumbMenuDown, _, cx| {
                    ed_down.update(cx, |e, cx| e.move_breadcrumb_selection(true, cx));
                })
                .on_action(move |_: &BreadcrumbMenuHome, _, cx| {
                    ed_home.update(cx, |e, cx| e.select_breadcrumb_edge(false, cx));
                })
                .on_action(move |_: &BreadcrumbMenuEnd, _, cx| {
                    ed_end.update(cx, |e, cx| e.select_breadcrumb_edge(true, cx));
                })
                .on_action(move |_: &BreadcrumbMenuConfirm, window, cx| {
                    ed_confirm.update(cx, |e, cx| e.confirm_breadcrumb_selection(OpenDisposition::Default, window, cx));
                })
                .on_action(move |_: &BreadcrumbMenuOpenNewTab, window, cx| {
                    ed_new_tab.update(cx, |e, cx| e.confirm_breadcrumb_selection(OpenDisposition::NewTab, window, cx));
                })
                .on_action(move |_: &BreadcrumbMenuClose, window, cx| {
                    ed_close.update(cx, |e, cx| e.close_breadcrumb_menu_restore_focus(window, cx));
                })
                .on_action(move |_: &BreadcrumbBarTab, window, cx| {
                    ed_tab.update(cx, |e, cx| e.tab_from_breadcrumb_menu(true, window, cx));
                    cx.stop_propagation();
                })
                .on_action(move |_: &BreadcrumbBarShiftTab, window, cx| {
                    ed_shift_tab.update(cx, |e, cx| e.tab_from_breadcrumb_menu(false, window, cx));
                    cx.stop_propagation();
                })
                .child(mount_in_window(origin, crate::shell_style::elevation::z::FLOAT_MENU, frame))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{SeparatorKind, segment_separators, step_sibling_selection, update_breadcrumb_leaf_title};
    use marklore_core::breadcrumb::{BreadcrumbData, BreadcrumbSegment, SegmentKind, SiblingItem};
    use std::path::Path;

    fn seg(name: &str, kind: SegmentKind, siblings: &[(&str, bool)]) -> BreadcrumbSegment {
        BreadcrumbSegment {
            name: name.to_string(),
            kind,
            path: None,
            file_name: None,
            clickable: kind != SegmentKind::Note,
            current: kind == SegmentKind::Note,
            siblings: siblings
                .iter()
                .map(|&(n, cur)| SiblingItem {
                    name: n.to_string(),
                    kind,
                    path: None,
                    file_name: None,
                    current: cur,
                })
                .collect(),
        }
    }

    #[test]
    fn segment_separators_matches_electron_rule() {
        let segs = vec![
            seg("lib", SegmentKind::Root, &[]),
            seg("sub", SegmentKind::Folder, &[("sub", true), ("other", false)]),
            seg("gamma", SegmentKind::Note, &[("beta", false), ("gamma", true)]),
        ];
        assert_eq!(
            segment_separators(&segs),
            vec![SeparatorKind::Static, SeparatorKind::Button(1), SeparatorKind::Button(2)]
        );

        let solo = vec![
            seg("lib", SegmentKind::Root, &[]),
            seg("other", SegmentKind::Folder, &[("sub", false), ("other", true)]),
            seg("solo", SegmentKind::Note, &[("solo", true)]),
        ];
        assert_eq!(
            segment_separators(&solo),
            vec![SeparatorKind::Static, SeparatorKind::Button(1), SeparatorKind::None]
        );

        assert_eq!(segment_separators(&segs[..1]), vec![SeparatorKind::None]);

        let multi_root_only = vec![seg("lib1", SegmentKind::Root, &[("lib1", true), ("lib2", false)])];
        assert_eq!(segment_separators(&multi_root_only), vec![SeparatorKind::Button(0)]);

        let multi_root_chain = vec![
            seg("lib1", SegmentKind::Root, &[("lib1", true), ("lib2", false)]),
            seg("sub", SegmentKind::Folder, &[("sub", true)]),
            seg("gamma", SegmentKind::Note, &[("beta", false), ("gamma", true)]),
        ];
        assert_eq!(
            segment_separators(&multi_root_chain),
            vec![SeparatorKind::Button(0), SeparatorKind::Static, SeparatorKind::Button(2)]
        );
    }

    #[test]
    fn step_sibling_selection_wraps_around() {
        assert_eq!(step_sibling_selection(0, None, true), None);
        assert_eq!(step_sibling_selection(3, None, true), Some(0));
        assert_eq!(step_sibling_selection(3, None, false), Some(2));
        assert_eq!(step_sibling_selection(3, Some(0), true), Some(1));
        assert_eq!(step_sibling_selection(3, Some(2), true), Some(0));
        assert_eq!(step_sibling_selection(3, Some(0), false), Some(2));
        assert_eq!(step_sibling_selection(1, Some(0), true), Some(0));
        assert_eq!(step_sibling_selection(1, Some(0), false), Some(0));
    }

    #[test]
    fn refresh_breadcrumb_leaf_never_falls_back_to_index_filename() {
        let mut root_idx = BreadcrumbData {
            root_name: "Guide".into(),
            root_path: "/lib".into(),
            kind: SegmentKind::Folder,
            segments: vec![seg("Guide", SegmentKind::Root, &[])],
        };
        update_breadcrumb_leaf_title(&mut root_idx, None, Path::new("/lib/_目录.md"));
        assert_eq!(root_idx.segments[0].name, "lib");
        update_breadcrumb_leaf_title(&mut root_idx, Some("New Guide"), Path::new("/lib/_目录.md"));
        assert_eq!(root_idx.segments[0].name, "New Guide");

        // A folder's name is its own index heading, whatever its parent's entry says:
        // editing that heading renames the path line's folder; no heading, the disk name.
        let mut folder_from_own = BreadcrumbData {
            root_name: "Guide".into(),
            root_path: "/lib".into(),
            kind: SegmentKind::Folder,
            segments: vec![
                seg("Guide", SegmentKind::Root, &[]),
                seg("01", SegmentKind::Folder, &[]),
            ],
        };
        update_breadcrumb_leaf_title(&mut folder_from_own, Some("Own Heading"), Path::new("/lib/01/_目录.md"));
        assert_eq!(folder_from_own.segments[1].name, "Own Heading");
        update_breadcrumb_leaf_title(&mut folder_from_own, None, Path::new("/lib/01/_目录.md"));
        assert_eq!(folder_from_own.segments[1].name, "01");
    }

    #[test]
    fn apply_resolved_drops_stale_generation_target_and_roots() {
        let mut st = super::BreadcrumbState::default();
        st.resolve_gen = 3;
        st.resolving = true;
        let cur_path = Path::new("/lib/cur.md");
        let old_path = Path::new("/lib/old.md");
        let roots_a = vec![std::path::PathBuf::from("/lib")];
        let roots_b = vec![std::path::PathBuf::from("/lib"), std::path::PathBuf::from("/extra")];
        let fresh = BreadcrumbData {
            root_name: "lib".into(),
            root_path: "/lib".into(),
            kind: SegmentKind::Note,
            segments: vec![seg("cur", SegmentKind::Note, &[])],
        };
        let stale = BreadcrumbData {
            root_name: "lib".into(),
            root_path: "/lib".into(),
            kind: SegmentKind::Note,
            segments: vec![seg("old", SegmentKind::Note, &[])],
        };

        assert!(!st.apply_resolved(2, cur_path, cur_path, &roots_a, &roots_a, 1, Some(stale.clone())));
        assert!(st.data.is_none());
        assert!(st.resolving);

        assert!(!st.apply_resolved(3, old_path, cur_path, &roots_a, &roots_a, 1, Some(stale.clone())));
        assert!(st.data.is_none());
        assert!(st.resolving);

        assert!(!st.apply_resolved(3, cur_path, cur_path, &roots_a, &roots_b, 1, Some(stale)));
        assert!(st.data.is_none());
        assert!(st.resolving);

        assert!(st.apply_resolved(3, cur_path, cur_path, &roots_b, &roots_b, 4, Some(fresh.clone())));
        assert!(!st.resolving);
        assert_eq!(st.data.as_ref().unwrap().segments[0].name, "cur");
        assert_eq!(st.resolved_target.as_deref(), Some(cur_path));
        assert_eq!(st.resolved_roots, roots_b);
        assert_eq!(st.resolved_cache_version, 4);

        // Sync update bumps resolve_gen so any in-flight resolve from gen 3 is rejected.
        st.set_sync_data(Some(cur_path.to_path_buf()), roots_a.clone(), Some(fresh));
        assert_eq!(st.resolve_gen, 4);
        assert!(!st.apply_resolved(3, cur_path, cur_path, &roots_a, &roots_a, 4, None));
    }

    #[test]
    fn step_segment_index_clamps_to_segment_bounds() {
        assert_eq!(super::step_segment_index(0, 0, true), None);
        assert_eq!(super::step_segment_index(1, 0, false), Some(0));
        assert_eq!(super::step_segment_index(1, 0, true), Some(0));
        assert_eq!(super::step_segment_index(3, 0, false), Some(0));
        assert_eq!(super::step_segment_index(3, 0, true), Some(1));
        assert_eq!(super::step_segment_index(3, 1, false), Some(0));
        assert_eq!(super::step_segment_index(3, 1, true), Some(2));
        assert_eq!(super::step_segment_index(3, 2, true), Some(2));
        assert_eq!(super::step_segment_index(3, 2, false), Some(1));
    }

    #[test]
    fn characterize_breadcrumb_menu_placement_and_edges() {
        use gpui::{Bounds, point, px, size};
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1000.0), px(800.0));

        // Room below (3 siblings -> est_h = 3 * 28 + 8 = 92; 4 px gap below anchor).
        assert_eq!(
            super::place_breadcrumb_menu(b(120.0, 48.0, 16.0, 20.0), 3, vp),
            point(px(120.0), px(72.0))
        );

        // No room below (740 + 4 + 92 = 836 > 792): flips above (720 - 4 - 92 = 624).
        assert_eq!(
            super::place_breadcrumb_menu(b(120.0, 720.0, 16.0, 20.0), 3, vp),
            point(px(120.0), px(624.0))
        );

        // Near left and right window edges: clamped inside 8 px margin against 220 px estimated width.
        assert_eq!(
            super::place_breadcrumb_menu(b(2.0, 48.0, 16.0, 20.0), 3, vp),
            point(px(8.0), px(72.0))
        );
        assert_eq!(
            super::place_breadcrumb_menu(b(860.0, 48.0, 16.0, 20.0), 3, vp),
            point(px(772.0), px(72.0))
        );

        // Long sibling list (20 siblings -> est_h capped at MENU_MAX_H = 360):
        // fits below near top bar, flips above in a lower split pane (500 - 4 - 360 = 136).
        assert_eq!(
            super::place_breadcrumb_menu(b(120.0, 48.0, 16.0, 20.0), 20, vp),
            point(px(120.0), px(72.0))
        );
        assert_eq!(
            super::place_breadcrumb_menu(b(120.0, 500.0, 16.0, 20.0), 20, vp),
            point(px(120.0), px(136.0))
        );

        // Home/End edge jumps on empty, single, and multi-item sibling lists.
        assert_eq!(super::edge_sibling_selection(0, false), None);
        assert_eq!(super::edge_sibling_selection(0, true), None);
        assert_eq!(super::edge_sibling_selection(1, false), Some(0));
        assert_eq!(super::edge_sibling_selection(1, true), Some(0));
        assert_eq!(super::edge_sibling_selection(4, false), Some(0));
        assert_eq!(super::edge_sibling_selection(4, true), Some(3));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_breadcrumb_menu_window_geometry_and_keys() {
        use gpui::{prelude::*, point, px, size};
        use std::path::PathBuf;

        struct Host(gpui::Entity<crate::editor::Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
                gpui::div().size_full().child(self.0.clone())
            }
        }

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            super::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let ed = crate::editor::state_tests::test_editor(
                PathBuf::from("/lib/sub/gamma.md"),
                "# Gamma\n\nBody.\n",
                cx,
            );
            ed.update(cx, |e, _| {
                let data = BreadcrumbData {
                    root_name: "lib".into(),
                    root_path: "/lib".into(),
                    kind: SegmentKind::Note,
                    segments: vec![
                        seg("lib", SegmentKind::Root, &[]),
                        seg("sub", SegmentKind::Folder, &[("sub", true), ("other", false), ("third", false)]),
                        seg("gamma", SegmentKind::Note, &[("alpha", false), ("beta", false), ("gamma", true)]),
                    ],
                };
                e.breadcrumb.set_sync_data(
                    Some(PathBuf::from("/lib/sub/gamma.md")),
                    vec![PathBuf::from("/lib")],
                    Some(data),
                );
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();

        let ed = vcx.update(|_, cx| host.read(cx).0.clone());

        // Focus separator 1 and open its 3-sibling menu with Down.
        vcx.update(|w, cx| {
            let fh = ed.read(cx).breadcrumb.sep_focus_handle(1, cx);
            w.focus(&fh, cx);
        });
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();

        let (anchor1, painted1) = vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert_eq!(e.breadcrumb.open_menu, Some(1));
            assert_eq!(e.breadcrumb.selected, Some(0));
            assert!(e.breadcrumb.is_menu_focused(w));
            let a = e.breadcrumb.sep_anchors.borrow()[&1];
            let m = e.breadcrumb.menu_bounds.get().expect("breadcrumb menu painted");
            (a, m)
        });
        assert_eq!(painted1.origin, point(anchor1.origin.x.max(px(8.0)), anchor1.bottom() + px(4.0)));

        // Wrapping Up/Down arrows and Home/End in BreadcrumbMenu.
        vcx.simulate_keystrokes("up");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).breadcrumb.selected), Some(2));
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).breadcrumb.selected), Some(0));
        vcx.simulate_keystrokes("end");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).breadcrumb.selected), Some(2));
        vcx.simulate_keystrokes("home");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).breadcrumb.selected), Some(0));

        // Escape closes the menu and restores focus to the trigger separator.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert_eq!(e.breadcrumb.open_menu, None);
            assert_eq!(e.breadcrumb.focused_sep(w), Some(1));
        });

        // Reopen and press Tab: closes the menu and advances into the bar's traversal (separator 2).
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).breadcrumb.open_menu), Some(1));
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert_eq!(e.breadcrumb.open_menu, None);
            assert!(!e.breadcrumb.is_menu_focused(w));
            assert_eq!(e.breadcrumb.focused_sep(w), Some(2));
        });

        // Reopen on separator 1 and press Shift-Tab: closes and steps backward to segment 1.
        vcx.update(|w, cx| {
            let fh = ed.read(cx).breadcrumb.sep_focus_handle(1, cx);
            w.focus(&fh, cx);
        });
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("shift-tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert_eq!(e.breadcrumb.open_menu, None);
            assert_eq!(e.breadcrumb.focused_seg(w), Some(1));
        });

        // Long 20-sibling list in a short 340 px window: capped by MENU_MAX_H (360 px) and snapped to 8 px top margin.
        let many: Vec<(&str, bool)> = (0..20).map(|i| ("item", i == 0)).collect();
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                if let Some(d) = &mut e.breadcrumb.data {
                    d.segments[1] = seg("sub", SegmentKind::Folder, &many);
                }
                e.open_breadcrumb_menu(1, true, true, w, cx);
            });
        });
        vcx.run_until_parked();
        let tall_bounds = vcx.update(|_, cx| ed.read(cx).breadcrumb.menu_bounds.get().unwrap());
        assert_eq!(tall_bounds.size.height, px(super::bcss::MENU_MAX_H));
        // The keys bring the chosen row into view.
        for (key, row) in [("end", 19), ("home", 0), ("up", 19)] {
            vcx.simulate_keystrokes(key);
            vcx.run_until_parked();
            let painted = vcx.update(|_, cx| ed.read(cx).breadcrumb.menu_row_bounds.borrow()[row].expect("row painted"));
            assert!(
                painted.top() >= tall_bounds.top() - px(0.5) && painted.bottom() <= tall_bounds.bottom() + px(0.5),
                "{key}"
            );
            assert_eq!(painted.size.height, px(crate::shell_style::ui_scale().row_h), "a long list does not squeeze its rows");
        }

        vcx.simulate_resize(size(px(1000.0), px(340.0)));
        vcx.run_until_parked();
        let short_bounds = vcx.update(|_, cx| ed.read(cx).breadcrumb.menu_bounds.get().unwrap());
        assert_eq!(short_bounds.origin.y, px(crate::shell_style::layout::POPUP_CLAMP_MARGIN));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn breadcrumb_menu_note_previews_skip_folders_close_with_menu_and_block_behind() {
        use gpui::{Bounds, Modifiers, Pixels, ScrollDelta, ScrollEvent, TouchPhase, VisualTestContext, point, px, size};
        use std::path::PathBuf;
        use crate::linkpreview::ContentsSurface;
        use crate::shell_style::motion;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-breadcrumb-peek-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )));
        let lib = dir.0.join("Vault");
        let other_dir = lib.join("other");
        std::fs::create_dir_all(&other_dir).unwrap();
        let lib = lib.canonicalize().unwrap_or(lib);
        let alpha = lib.join("alpha.md");
        let beta = lib.join("beta.md");
        let other_dir = lib.join("other");
        std::fs::write(&alpha, "# Alpha\n\nAlpha body.\n").unwrap();
        std::fs::write(&beta, "# Beta\n\nBeta body.\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            super::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.0.join("settings.cfg");
        let beta_open = beta.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            window.set_script_active(true);
            crate::shell::Shell::new(Some(beta_open), Default::default(), style, "test-breadcrumb-peek", 18, settings_path, window, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();

        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("editor open"));
        let lib_c = lib.clone();
        let alpha_c = alpha.clone();
        let beta_c = beta.clone();
        let other_c = other_dir.clone();
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                let data = BreadcrumbData {
                    root_name: "Vault".into(),
                    root_path: lib_c.clone(),
                    kind: SegmentKind::Note,
                    segments: vec![
                        seg("Vault", SegmentKind::Root, &[]),
                        BreadcrumbSegment {
                            name: "beta".into(),
                            kind: SegmentKind::Note,
                            path: Some(beta_c.clone()),
                            file_name: Some("beta.md".into()),
                            clickable: false,
                            current: true,
                            siblings: {
                                let mut s = vec![
                                    SiblingItem { name: "other".into(), kind: SegmentKind::Folder, path: Some(other_c), file_name: Some("other".into()), current: false },
                                    SiblingItem { name: "alpha".into(), kind: SegmentKind::Note, path: Some(alpha_c.clone()), file_name: Some("alpha.md".into()), current: false },
                                    SiblingItem { name: "beta".into(), kind: SegmentKind::Note, path: Some(beta_c.clone()), file_name: Some("beta.md".into()), current: true },
                                ];
                                for i in 0..20 {
                                    s.push(SiblingItem {
                                        name: format!("extra-{i}"),
                                        kind: SegmentKind::Note,
                                        path: Some(alpha_c.clone()),
                                        file_name: Some(format!("extra-{i}.md")),
                                        current: false,
                                    });
                                }
                                s
                            },
                        },
                    ],
                };
                e.breadcrumb.set_sync_data(Some(beta_c), vec![lib_c], Some(data));
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.open_breadcrumb_menu(1, true, true, w, cx));
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        let overlaps = |a: Bounds<Pixels>, b: Bounds<Pixels>| {
            a.left() < b.right() && a.right() > b.left() && a.top() < b.bottom() && a.bottom() > b.top()
        };
        let rest = |vcx: &mut VisualTestContext, time| {
            vcx.executor().advance_clock(time);
            vcx.run_until_parked();
        };
        let ctrl = Modifiers { control: true, ..Default::default() };
        let (folder_row, alpha_row, menu_b) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let s = shell.read(cx);
            assert!(s.is_peek_blocked(cx));
            let rows = e.breadcrumb.menu_row_bounds.borrow();
            let fr = rows[0].expect("folder row painted");
            let ar = rows[1].expect("alpha row painted");
            let mb = e.breadcrumb.menu_bounds.get().expect("menu painted");
            assert!(!s.allows_contents_peek(ContentsSurface::Page, ar.center(), cx));
            assert!(s.allows_contents_peek(ContentsSurface::BreadcrumbMenu, ar.center(), cx));
            (fr, ar, mb)
        });

        // Folder siblings never open a preview card.
        vcx.simulate_mouse_move(folder_row.center(), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()));

        // Note sibling opens beside the menu when Ctrl is held.
        vcx.simulate_mouse_move(alpha_row.center(), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let card_b = vcx.update(|_, cx| {
            let pk = shell.read(cx).note_peek().read(cx);
            assert!(pk.is_visible());
            assert!(pk.is_surface_active(ContentsSurface::BreadcrumbMenu));
            assert_eq!(pk.active_path(), Some(alpha.as_path()));
            pk.card_bounds().expect("card painted")
        });
        assert!(!overlaps(card_b, menu_b));
        assert!(!overlaps(card_b, alpha_row));

        // The menu and its preview keep focus between them until the user leaves both.
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_keystrokes("f2");
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            assert!(shell.read(cx).note_peek().read(cx).is_card_focused(w));
            assert_eq!(ed.read(cx).breadcrumb.open_menu, Some(1));
        });
        vcx.simulate_keystrokes("f2");
        assert!(vcx.update(|w, cx| ed.read(cx).breadcrumb.is_menu_focused(w)));

        // Escape closes the card first while keeping the menu open.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(!shell.read(cx).note_peek().read(cx).is_visible());
            assert_eq!(ed.read(cx).breadcrumb.open_menu, Some(1));
        });

        // Scrolling over the menu closes an open card.
        vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
        vcx.simulate_mouse_move(alpha_row.center(), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert!(vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_surface_active(ContentsSurface::BreadcrumbMenu)));
        vcx.simulate_event(ScrollEvent {
            position: alpha_row.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
            modifiers: ctrl,
            touch_phase: TouchPhase::Moved,
            source: Default::default(),
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()), "Ctrl+touchpad keeps preview open");
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        vcx.simulate_event(ScrollEvent {
            position: alpha_row.center(),
            delta: ScrollDelta::Lines(point(0.0, 1.0)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: Default::default(),
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()), "upward wheel at top keeps preview open");
        vcx.simulate_event(ScrollEvent {
            position: alpha_row.center(),
            delta: ScrollDelta::Lines(point(0.0, -1.0)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: Default::default(),
        });
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.breadcrumb.menu_scroll.set_offset(point(px(0.0), px(0.0)));
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        // Closing the menu closes a preview opened from it.
        vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
        vcx.simulate_mouse_move(alpha_row.center(), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert!(vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_surface_active(ContentsSurface::BreadcrumbMenu)));
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.close_breadcrumb_menu(cx)));
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()));

        // A click outside the focused preview closes the keyboard menu too.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_breadcrumb_menu(1, true, true, w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
        vcx.simulate_mouse_move(alpha_row.center(), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_keystrokes("f2");
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            assert!(shell.read(cx).note_peek().read(cx).is_card_focused(w));
            assert!(ed.read(cx).breadcrumb.has_open_menu());
        });
        vcx.simulate_click(point(px(640.0), px(720.0)), Modifiers::default());
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| ed.read(cx).breadcrumb.has_open_menu()));

        // A modal dialog blocks BreadcrumbMenu previews as well.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.open_breadcrumb_menu(1, true, true, w, cx);
                e.open_dialog(
                    crate::dialog::ModalDialog {
                        title: "Wait".into(),
                        message: "Modal".into(),
                        buttons: Vec::new(),
                        default_ix: 0,
                        cancel_ix: 0,
                    },
                    w,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).allows_contents_peek(ContentsSurface::BreadcrumbMenu, alpha_row.center(), cx)));
    }
}
