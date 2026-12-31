//! Adapted from Ely's navigation/editor_tabs.rs (EditorTabs::render).
//! Copyright (c) 2026 Ely GPUI Component contributors. MIT, see THIRD_PARTY.md.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, Context, DispatchPhase, Element, ElementId, Entity, EntityId, FocusHandle,
    GlobalElementId, Hsla, InspectorElementId, LayoutId, MouseButton, Pixels, ScrollHandle, SharedString,
    StyleRefinement, Subscription, WeakEntity, Window, canvas, container_query, div, linear_color_stop,
    linear_gradient, point, px};

use marklore_core::i18n::{t, t_plural, tf};

use crate::{ctxmenu::OpenContextMenu, editor::Editor, history::NavTarget, icons::{self, Icon}, shell::Shell,
    shell_style::{radius, space, tabs as css, tabular_nums, ui_font},
    tabbar_ext::{
        DragSubject, MoveGroupLeft, MoveGroupRight, MoveTabLeft, MoveTabRight, TabActivate,
        TabNavEnd, TabNavHome, TabNavLeft, TabNavRight, TabStripGlide, TabStripNext,
        TabStripPrev, TabWheelAction, ToggleGroupChip, TopbarActivate, TopbarEscape,
        classify_tab_wheel, tab_display_name,
    }};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TabId(u64);

impl TabId {
    pub(crate) fn next() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self(NEXT_ID.fetch_add(1, Ordering::Relaxed))
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for TabId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

pub(crate) enum TabBody {
    Editor(Entity<Editor>),
    Lazy(Box<crate::session::TabState>),
    Start,
}

enum TopbarBtn {
    Open,
    Save,
    Export,
    WidthToggle,
    Theme,
    Settings,
}

#[cfg(feature = "shot")]
#[derive(Clone, Default)]
pub(crate) struct TopbarShotBounds {
    pub open: Option<Bounds<Pixels>>,
    pub save: Option<Bounds<Pixels>>,
    pub export: Option<Bounds<Pixels>>,
    pub width_toggle: Option<Bounds<Pixels>>,
    pub theme: Option<Bounds<Pixels>>,
    pub settings: Option<Bounds<Pixels>>,
    pub wide: bool,
    pub has_note: bool,
}

#[cfg(feature = "shot")]
thread_local! {
    static TOPBAR_SHOT: RefCell<TopbarShotBounds> = RefCell::new(TopbarShotBounds::default());
}

#[cfg(feature = "shot")]
pub(crate) fn shot_topbar_bounds() -> TopbarShotBounds {
    TOPBAR_SHOT.with(|b| b.borrow().clone())
}

#[cfg(feature = "shot")]
thread_local! {
    static TAB_STRIP_RENDER_COUNT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(all(test, feature = "shot"))]
pub(crate) fn tab_strip_render_count() -> u64 {
    TAB_STRIP_RENDER_COUNT.get()
}

#[cfg(feature = "shot")]
fn wrap_topbar_shot_btn(el: AnyElement, btn: TopbarBtn) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .child(el)
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    TOPBAR_SHOT.with(|cell| {
                        let mut b = cell.borrow_mut();
                        match btn {
                            TopbarBtn::Open => b.open = Some(bounds),
                            TopbarBtn::Save => b.save = Some(bounds),
                            TopbarBtn::Export => b.export = Some(bounds),
                            TopbarBtn::WidthToggle => b.width_toggle = Some(bounds),
                            TopbarBtn::Theme => b.theme = Some(bounds),
                            TopbarBtn::Settings => b.settings = Some(bounds),
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
        .into_any_element()
}

#[cfg(not(feature = "shot"))]
fn wrap_topbar_shot_btn(el: AnyElement, _btn: TopbarBtn) -> AnyElement {
    el
}

pub(super) struct Tab {
    pub id: TabId,
    pub path: PathBuf,
    pub body: TabBody,
    pub dirty: bool,
    pub untitled: bool,
    /// The heading of an index page, which names the tab instead of the file
    /// (`tab_display_name`); none for any other tab.
    pub index_heading: Option<String>,
    /// The `doc_rev` of the open editor from which `index_heading` was last read.
    pub(crate) index_heading_rev: Option<u64>,
    pub group_id: Option<String>,
    pub focus: FocusHandle,
    pub _observer: Option<Subscription>,
}

impl Tab {
    pub(crate) fn editor(&self) -> Option<&Entity<Editor>> {
        match &self.body {
            TabBody::Editor(ed) => Some(ed),
            TabBody::Lazy(_) | TabBody::Start => None,
        }
    }

    pub(crate) fn is_lazy(&self) -> bool {
        matches!(self.body, TabBody::Lazy(_))
    }

    pub(crate) fn lazy_state(&self) -> Option<&crate::session::TabState> {
        match &self.body {
            TabBody::Lazy(st) => Some(st),
            TabBody::Editor(_) | TabBody::Start => None,
        }
    }

    /// The unsaved in-memory text of a file-backed tab, whether loaded or lazy.
    pub(crate) fn open_draft_text(&self, cx: &App) -> Option<String> {
        match &self.body {
            TabBody::Editor(ed) => {
                ed.read(cx).open_page_draft()
            }
            TabBody::Lazy(st) => (!self.untitled && !st.generated)
                .then(|| st.file_draft.as_ref().filter(|fd| fd.text != fd.base).map(|fd| fd.text.clone()))
                .flatten(),
            TabBody::Start => None,
        }
    }

    /// The live in-memory text of a file-backed tab if present without loading from disk.
    pub(crate) fn in_memory_text(&self, cx: &App) -> Option<String> {
        match &self.body {
            TabBody::Editor(ed) => Some(ed.read(cx).written_text()),
            TabBody::Lazy(st) => (!self.untitled && !st.generated)
                .then(|| st.file_draft.as_ref().map(|fd| fd.text.clone()))
                .flatten(),
            TabBody::Start => None,
        }
    }

    pub(crate) fn remap_lazy_path(&mut self, next_path: PathBuf) {
        self.path = next_path.clone();
        if let TabBody::Lazy(st) = &mut self.body {
            st.path = next_path;
        }
    }

    pub(crate) fn apply_tree_move(
        &mut self,
        next_path: PathBuf,
        root: Option<&Path>,
        cx: &mut Context<Shell>,
    ) {
        let was_index = self.is_index_page();
        if let Some(ed) = self.editor().cloned() {
            self.path = next_path.clone();
            ed.update(cx, |ed, cx| ed.set_file_path(next_path, cx));
            self.invalidate_index_heading();
            self.sync_index_heading(cx);
        } else {
            self.remap_lazy_path(next_path);
            if was_index != self.is_index_page() {
                self.sync_lazy_index_heading(root);
            }
        }
    }

    pub(crate) fn sync_lazy_index_text(&mut self, text: Option<&(String, String)>) -> bool {
        if !self.is_index_page() || !self.lazy_state().is_some_and(|st| st.file_draft.is_none()) {
            return false;
        }
        let Some((_, after)) = text else { return false };
        let heading = marklore_core::treeops::leading_heading(after).map(|h| h.title);
        if self.index_heading != heading {
            self.index_heading = heading;
            return true;
        }
        false
    }

    pub(crate) fn apply_lazy_draft_patch(
        &mut self,
        patch: &marklore_core::treeops::DraftPatch,
    ) -> Option<(String, marklore_core::treeops::AppliedDraftPatch)> {
        if self.untitled || crate::diffview::is_diff(&self.path) {
            return None;
        }
        let is_index = self.is_index_page();
        let (live_before, applied, dirty, heading) = match &mut self.body {
            TabBody::Lazy(st) if !st.generated => {
                let fd = st.file_draft.as_mut()?;
                let live_before = fd.text.clone();
                let applied = marklore_core::treeops::apply_draft_patch_preserving_edits(&live_before, patch);
                fd.text = applied.text.clone();
                let heading = is_index
                    .then(|| marklore_core::treeops::leading_heading(&fd.text).map(|h| h.title))
                    .flatten();
                let dirty = st.has_unsaved_draft();
                (live_before, applied, dirty, heading)
            }
            _ => return None,
        };
        self.dirty = dirty;
        if is_index {
            self.index_heading = heading;
        }
        Some((live_before, applied))
    }

    pub(crate) fn apply_lazy_disk_rewrite(
        &mut self,
        was_patched: bool,
        rewrite: Option<(&PathBuf, &str, &str)>,
    ) -> LazyRewriteOutcome {
        let mut out = LazyRewriteOutcome {
            changed: false,
            skipped_conflicts: 0,
            undo_update: None,
            open_copy: None,
        };
        if self.untitled || !self.is_lazy() || crate::diffview::is_diff(&self.path) {
            return out;
        }
        let is_index = self.is_index_page();
        let untouched = |rewrite: Option<(&PathBuf, &str, &str)>| {
            rewrite.map(|(p, before, after)| marklore_core::treeops::OpenCopy::untouched(p.clone(), before, after))
        };
        let (new_dirty, new_heading) = match &mut self.body {
            TabBody::Lazy(st) if st.generated => return out,
            TabBody::Lazy(st) if st.file_draft.is_none() => {
                if is_index && let Some((_, _, after_t)) = rewrite {
                    let heading = marklore_core::treeops::leading_heading(after_t).map(|h| h.title);
                    if self.index_heading != heading {
                        self.index_heading = heading;
                        out.changed = true;
                    }
                }
                return out;
            }
            TabBody::Lazy(st) => {
                let Some(fd) = st.file_draft.as_mut() else { return out };
                let has_changes = fd.text != fd.base;
                let saved_matches = rewrite.is_some_and(|(_, before_t, _)| fd.base == before_t);
                let mut next_heading = None;
                match (has_changes, was_patched, saved_matches) {
                    (false, _, _) => {
                        if let Some((_, before_t, after_t)) = rewrite {
                            if fd.base == before_t {
                                next_heading = is_index.then(|| {
                                    marklore_core::treeops::leading_heading(after_t).map(|h| h.title)
                                });
                                st.file_draft = None;
                                out.changed = true;
                            } else if fd.base != after_t {
                                out.skipped_conflicts = 1;
                                out.open_copy = untouched(rewrite);
                            }
                        }
                    }
                    (true, true, true) => {
                        if let Some((_, _, after_t)) = rewrite {
                            fd.base = after_t.to_string();
                            if !st.has_unsaved_draft() {
                                st.file_draft = None;
                            }
                            out.changed = true;
                        }
                    }
                    (true, false, true) => {
                        if let Some((p, before_t, after_t)) = rewrite {
                            let live_before = fd.text.clone();
                            let patch = marklore_core::treeops::DraftPatch::from_texts(
                                p.clone(),
                                before_t.to_string(),
                                after_t.to_string(),
                            );
                            let applied = marklore_core::treeops::apply_draft_patch_preserving_edits(&live_before, &patch);
                            fd.text = applied.text.clone();
                            fd.base = after_t.to_string();
                            next_heading = is_index.then(|| {
                                marklore_core::treeops::leading_heading(&fd.text).map(|h| h.title)
                            });
                            if !st.has_unsaved_draft() {
                                st.file_draft = None;
                            }
                            out.skipped_conflicts = applied.skipped.len();
                            out.open_copy = Some(marklore_core::treeops::OpenCopy::new(&patch, &applied));
                            out.undo_update = (!applied.applied_edits.is_empty())
                                .then_some((p.clone(), live_before, applied));
                            out.changed = true;
                        }
                    }
                    _ => {
                        let after = rewrite.map(|(_, _, after)| after);
                        if !was_patched && after != Some(fd.base.as_str()) {
                            out.skipped_conflicts = 1;
                            out.open_copy = untouched(rewrite);
                        }
                    }
                }
                (st.has_unsaved_draft(), next_heading)
            }
            _ => return out,
        };
        if out.changed {
            self.dirty = new_dirty;
            if let Some(heading) = new_heading {
                self.index_heading = heading;
            }
        }
        out
    }

    pub(crate) fn is_note_tab(&self) -> bool {
        !self.is_start()
    }

    pub(crate) fn editor_id(&self) -> Option<EntityId> {
        self.editor().map(Entity::entity_id)
    }

    pub(crate) fn is_start(&self) -> bool {
        matches!(self.body, TabBody::Start)
    }

    /// What the history remembers of this tab.
    pub(crate) fn nav_target(&self, cx: &App) -> Option<NavTarget> {
        if self.is_start() {
            None
        } else if self.untitled {
            Some(NavTarget::Untitled(self.id))
        } else if self.is_generated_folder(cx) {
            Some(NavTarget::Folder(self.path.clone()))
        } else {
            Some(NavTarget::File(self.path.clone()))
        }
    }

    pub(crate) fn is_generated_folder(&self, cx: &App) -> bool {
        match &self.body {
            TabBody::Editor(ed) => ed.read(cx).is_generated_index(),
            TabBody::Lazy(st) => st.generated,
            TabBody::Start => false,
        }
    }

    /// Whether the tab shows the index page a folder has as a file.
    pub(crate) fn is_index_page(&self) -> bool {
        self.is_note_tab() && !self.untitled && crate::indexview::is_index_file(&self.path)
    }

    pub(crate) fn invalidate_index_heading(&mut self) {
        self.index_heading_rev = None;
    }

    /// Keeps `index_heading` as the page now has it, skipping re-extraction
    /// when `doc_rev` has not changed; returns whether the heading changed.
    pub(crate) fn sync_index_heading(&mut self, cx: &App) -> bool {
        let (heading, rev) = match self.editor() {
            Some(ed) if self.is_index_page() => {
                let e = ed.read(cx);
                let rev = e.doc_rev();
                if self.index_heading_rev == Some(rev) {
                    return false;
                }
                (marklore_core::breadcrumb::leading_h1_title(&e.doc), Some(rev))
            }
            _ => (None, None),
        };
        self.index_heading_rev = rev;
        let changed = self.index_heading != heading;
        self.index_heading = heading;
        changed
    }

    /// Keeps `index_heading` for a lazy tab directly from its own draft or
    /// file, a file in the library `root` if it is in one.
    pub(crate) fn sync_lazy_index_heading(&mut self, root: Option<&Path>) -> bool {
        self.index_heading_rev = None;
        let heading = match self.lazy_state() {
            Some(st) if self.is_index_page() => match &st.file_draft {
                Some(draft) => marklore_core::treeops::leading_heading(&draft.text).map(|h| h.title),
                None => marklore_core::library::leading_heading_in(root, &self.path),
            },
            _ => None,
        };
        let changed = self.index_heading != heading;
        self.index_heading = heading;
        changed
    }

    pub(crate) fn has_changes(&self, cx: &App) -> bool {
        match &self.body {
            TabBody::Editor(ed) => ed.read(cx).has_changes(),
            TabBody::Lazy(st) => st.has_unsaved_draft(),
            TabBody::Start => false,
        }
    }

    pub(crate) fn is_countable(&self) -> bool {
        !self.is_start()
    }

    pub(crate) fn can_group(&self) -> bool {
        !self.is_start()
    }
}

impl crate::tabgroups::GroupedTab for Tab {
    type Id = TabId;
    fn tab_id(&self) -> TabId {
        self.id
    }
    fn group_id(&self) -> Option<&str> {
        self.can_group().then_some(self.group_id.as_deref()).flatten()
    }
    fn set_group_id(&mut self, group_id: Option<String>) {
        if self.can_group() {
            self.group_id = group_id;
        } else {
            self.group_id = None;
        }
    }
}

pub(crate) struct LazyRewriteOutcome {
    pub changed: bool,
    pub skipped_conflicts: usize,
    pub undo_update: Option<(PathBuf, String, marklore_core::treeops::AppliedDraftPatch)>,
    pub open_copy: Option<marklore_core::treeops::OpenCopy>,
}

pub(crate) enum StripEntry {
    GroupHeader(usize),
    Tab(usize),
}

/// What a tree operation changed in the text of the open notes.
pub(crate) struct DraftsPatched {
    pub patched_count: usize,
    pub patched_links: usize,
    pub skipped_conflicts: usize,
    /// Every note the operation had a patch for, by `path_key`.
    pub patched_keys: HashSet<String>,
    pub pending_updates: Vec<crate::treedialogs::PendingDraftUndoUpdate>,
    /// The notes that stand in `pending_updates`, by `path_key`.
    pub updated_keys: HashSet<String>,
    pub lazy_changed: bool,
    pub open_copies: Vec<marklore_core::treeops::OpenCopy>,
}

impl Shell {
    pub(crate) fn apply_outcome_draft_patches(
        &mut self,
        patches: &[marklore_core::treeops::DraftPatch],
        has_undo: bool,
        cx: &mut Context<Self>,
    ) -> DraftsPatched {
        let mut patched_count = 0usize;
        let mut patched_links = 0usize;
        let mut skipped_conflicts = 0usize;
        let mut pending_updates: Vec<crate::treedialogs::PendingDraftUndoUpdate> = Vec::new();
        let mut updated_keys = HashSet::new();
        let mut patched_keys = HashSet::with_capacity(patches.len());
        let mut open_copies = Vec::new();
        let mut lazy_changed = false;
        for patch in patches {
            let key = marklore_core::treeops::path_key(&patch.path.to_string_lossy());
            patched_keys.insert(key.clone());
            let mut live_before_and_applied: Option<(String, marklore_core::treeops::AppliedDraftPatch)> = None;
            for tab in &mut self.tabs {
                if marklore_core::treeops::path_key(&tab.path.to_string_lossy()) != key {
                    continue;
                }
                let applied_pair = if let Some(ed_ent) = tab.editor().cloned() {
                    let live_before = ed_ent.read(cx).page_text();
                    let applied = ed_ent.update(cx, |ed, cx| ed.apply_draft_patch(patch, crate::editor::PatchUndo::Tree, cx));
                    skipped_conflicts += applied.skipped.len();
                    Some((live_before, applied))
                } else if let Some((live_before, applied)) = tab.apply_lazy_draft_patch(patch) {
                    skipped_conflicts += applied.skipped.len();
                    lazy_changed |= !applied.applied_edits.is_empty();
                    Some((live_before, applied))
                } else {
                    None
                };
                open_copies.extend(applied_pair.iter().map(|(_, applied)| marklore_core::treeops::OpenCopy::new(patch, applied)));
                if let Some((live_before, applied)) = applied_pair
                    && live_before_and_applied.as_ref().is_none_or(|(_, kept)| kept.applied_edits.is_empty())
                {
                    live_before_and_applied = Some((live_before, applied));
                }
            }
            // A draft closed while the operation ran took nothing: there is nothing to undo in it.
            let (live_before, applied) = live_before_and_applied.unwrap_or_else(|| {
                let text = patch.base_text.clone();
                (
                    text.clone(),
                    marklore_core::treeops::AppliedDraftPatch {
                        text,
                        applied_edits: Vec::new(),
                        skipped: Vec::new(),
                    },
                )
            });
            if !applied.applied_edits.is_empty() {
                patched_count += 1;
                patched_links += usize::from(patch.applied_links(&live_before, &applied));
            }
            if has_undo
                && (applied.applied_edits.is_empty() || live_before != patch.base_text)
                && updated_keys.insert(key)
            {
                pending_updates.push(crate::treedialogs::PendingDraftUndoUpdate {
                    path: patch.path.clone(),
                    live_before,
                    applied,
                });
            }
        }
        DraftsPatched {
            patched_count,
            patched_links,
            skipped_conflicts,
            patched_keys,
            pending_updates,
            updated_keys,
            lazy_changed,
            open_copies,
        }
    }

    pub(crate) fn apply_lazy_outcome_rewrites(
        &mut self,
        rewritten_keys: &HashSet<String>,
        patched_keys: &HashSet<String>,
        disk_rewrite_map: &std::collections::HashMap<String, (&PathBuf, &str, &str)>,
        has_undo: bool,
        updated_keys: &mut HashSet<String>,
        pending_updates: &mut Vec<crate::treedialogs::PendingDraftUndoUpdate>,
        open_copies: &mut Vec<marklore_core::treeops::OpenCopy>,
    ) -> (usize, bool) {
        let mut skipped_conflicts = 0usize;
        let mut lazy_changed = false;
        for tab in &mut self.tabs {
            if !tab.is_lazy() {
                continue;
            }
            let key = marklore_core::treeops::path_key(&tab.path.to_string_lossy());
            if !rewritten_keys.contains(&key) {
                continue;
            }
            let out = tab.apply_lazy_disk_rewrite(
                patched_keys.contains(&key),
                disk_rewrite_map.get(&key).copied(),
            );
            skipped_conflicts += out.skipped_conflicts;
            lazy_changed |= out.changed;
            open_copies.extend(out.open_copy);
            if has_undo
                && let Some((path, live_before, applied)) = out.undo_update
                && updated_keys.insert(key)
            {
                pending_updates.push(crate::treedialogs::PendingDraftUndoUpdate {
                    path,
                    live_before,
                    applied,
                });
            }
        }
        (skipped_conflicts, lazy_changed)
    }

    pub(crate) fn strip_entries(&self) -> Vec<StripEntry> {
        let mut out = Vec::with_capacity(self.tabs.len() + self.tab_groups.len());
        let mut placed: HashSet<&str> = HashSet::new();
        for (ix, tab) in self.tabs.iter().enumerate() {
            if let Some(gid) = tab.group_id.as_deref() {
                if let Some(g_ix) = self.tab_groups.iter().position(|g| g.id == gid) {
                    if placed.insert(gid) {
                        out.push(StripEntry::GroupHeader(g_ix));
                    }
                    if !self.tab_groups[g_ix].collapsed {
                        out.push(StripEntry::Tab(ix));
                    }
                    continue;
                }
            }
            out.push(StripEntry::Tab(ix));
        }
        out
    }

    pub(crate) fn strip_index_for_tab(&self, tab_ix: usize) -> Option<usize> {
        let entries = self.strip_entries();
        if let Some(pos) = entries
            .iter()
            .position(|e| matches!(e, StripEntry::Tab(ix) if *ix == tab_ix))
        {
            return Some(pos);
        }
        let gid = self.tabs.get(tab_ix)?.group_id.as_deref()?;
        let g_ix = self.tab_groups.iter().position(|g| g.id == gid)?;
        entries
            .iter()
            .position(|e| matches!(e, StripEntry::GroupHeader(ix) if *ix == g_ix))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabIndicator {
    None,
    Dirty,
    DraftOverCap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TabFaceSpec {
    pub(super) icon: Option<Icon>,
    pub(super) indicator: TabIndicator,
    pub(super) text: Option<String>,
}

/// Idle colours and label weight of a tab (`bright` is active or pressed).
pub(crate) struct TabLook {
    pub(crate) bg: Hsla,
    pub(crate) border: Hsla,
    pub(crate) ink: Hsla,
    pub(crate) icon: Hsla,
    pub(crate) weight: gpui::FontWeight,
}

pub(crate) fn tab_look(bright: bool, active: bool, focused: bool) -> TabLook {
    let p = crate::theme::palette();
    let focused_inactive = !bright && !active && focused;
    TabLook {
        bg: if bright {
            p.tab_active
        } else if focused_inactive {
            p.tab_inactive_hover
        } else {
            p.tab_inactive
        },
        border: if bright { p.line } else { p.ink.opacity(0.) },
        ink: if bright || focused_inactive { p.ink } else { p.muted },
        icon: if bright || focused { p.ink } else { p.muted },
        weight: if bright { css::ACTIVE_WEIGHT } else { css::LABEL_WEIGHT },
    }
}

/// The room left and right of the name in a tab `width` wide inside.
pub(super) fn label_pads(width: f32) -> (f32, f32) {
    if width <= css::INITIAL_ONLY {
        (0.0, 0.0)
    } else if width <= css::NARROW {
        (css::NARROW_LEFT, css::NARROW_RIGHT)
    } else {
        (css::LABEL_LEFT, css::LABEL_RIGHT)
    }
}

pub(super) fn tab_face_spec(
    tab_icon: Option<Icon>,
    name: &str,
    dirty: bool,
    draft_over_cap: bool,
    width: f32,
) -> TabFaceSpec {
    let initial = width <= css::INITIAL_ONLY;
    if let Some(ic) = tab_icon
        && initial
    {
        let indicator = if draft_over_cap {
            TabIndicator::DraftOverCap
        } else if dirty {
            TabIndicator::Dirty
        } else {
            TabIndicator::None
        };
        return TabFaceSpec {
            icon: Some(ic),
            indicator,
            text: None,
        };
    }
    let indicator = if draft_over_cap {
        TabIndicator::DraftOverCap
    } else {
        TabIndicator::None
    };
    TabFaceSpec {
        icon: tab_icon,
        indicator,
        text: Some(title(name, dirty && !draft_over_cap, width)),
    }
}

fn title(name: &str, dirty: bool, width: f32) -> String {
    if width <= css::INITIAL_ONLY {
        let mut initial = String::from(if dirty { "●" } else { "" });
        initial.extend(name.trim().chars().take(1));
        return initial;
    }
    let shown = if width <= css::NARROW { marklore_core::treeops::base_name(name) } else { name };
    format!("{}{shown}", if dirty { "● " } else { "" })
}

fn fade(bg: Hsla) -> gpui::Background {
    linear_gradient(90., linear_color_stop(bg.opacity(0.), 0.), linear_color_stop(bg, 1.))
}

type ChipBounds = Rc<RefCell<Vec<(String, Bounds<Pixels>)>>>;

enum StripTravel {
    Still,
    Drag(Pixels),
    Flip { from: Pixels, progress: f32 },
    Enter { chip: String, bounds: ChipBounds, progress: f32 },
}

impl StripTravel {
    fn offset(&self, final_x: Pixels) -> Pixels {
        match self {
            Self::Still => px(0.0),
            Self::Drag(delta) => *delta,
            Self::Flip { from, progress } => (*from - final_x) * (1.0 - progress),
            Self::Enter { chip, bounds, progress } => {
                let start = bounds.borrow().iter().find(|(id, _)| id == chip).map_or(final_x, |(_, b)| b.right());
                (start - final_x).min(px(0.0)) * (1.0 - progress)
            }
        }
    }
}

/// Only the face moves in prepaint. Layout, focus and pointer handlers stay
/// on the enclosing control, where the final flex layout put them.
struct TabFace {
    child: AnyElement,
    offset: Rc<Cell<Pixels>>,
}

impl TabFace {
    fn new(child: impl IntoElement, offset: &Rc<Cell<Pixels>>) -> Self {
        Self { child: child.into_any_element(), offset: offset.clone() }
    }
}

impl Element for TabFace {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> { None }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        window.with_element_offset(point(self.offset.get(), px(0.0)), |window| self.child.prepaint(window, cx));
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.paint(window, cx);
    }
}

#[derive(IntoElement)]
struct StripControl<H: Fn(&bool, &mut Window, &mut App) + 'static> {
    tint: crate::motion::HoverTint<H>,
    travel: StripTravel,
    radius: f32,
    offset: Rc<Cell<Pixels>>,
    record: Box<dyn FnOnce(Bounds<Pixels>)>,
    children: Vec<AnyElement>,
}

impl<H: Fn(&bool, &mut Window, &mut App) + 'static> RenderOnce for StripControl<H> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (mut control, tint_face) = self.tint.control_with_face(window, cx);
        let mut face = div().absolute().inset_0().rounded(px(self.radius));
        if let Some(tint_face) = tint_face {
            face = face.child(tint_face);
        } else if !matches!(self.travel, StripTravel::Still) {
            face.style().background = control.style().background.take();
        }
        if !matches!(self.travel, StripTravel::Still) {
            face = face.border_1();
            face.style().border_color = control.style().border_color.take();
            if let StripTravel::Enter { progress, .. } = self.travel {
                control = control.opacity(progress);
            }
        }
        let face = TabFace::new(face, &self.offset);
        let offset = self.offset;
        let travel = self.travel;
        let record = self.record;
        let bounds = canvas(move |bounds, _, _| {
            offset.set(travel.offset(bounds.left()));
            record(bounds);
        }, |_, _, _, _| {}).absolute().inset_0();
        control.child(bounds).child(face).children(self.children)
    }
}

fn get_group_focus(shell_ent: &Entity<Shell>, gid: &str, cx: &mut App) -> FocusHandle {
    if let Some(fh) = shell_ent
        .read(cx)
        .tab_ext
        .group_focuses
        .borrow()
        .get(gid)
        .cloned()
    {
        return fh;
    }
    let fh = cx.focus_handle().tab_stop(true).tab_index(0);
    shell_ent
        .read(cx)
        .tab_ext
        .group_focuses
        .borrow_mut()
        .insert(gid.to_string(), fh.clone());
    fh
}

fn get_topbar_focus(shell_ent: &Entity<Shell>, id: &'static str, enabled: bool, cx: &mut App) -> FocusHandle {
    let existing = shell_ent
        .read(cx)
        .tab_ext
        .topbar_focuses
        .borrow()
        .get(id)
        .cloned();
    let fh = match existing {
        Some(fh) => fh,
        None => {
            let fh = cx.focus_handle();
            shell_ent
                .read(cx)
                .tab_ext
                .topbar_focuses
                .borrow_mut()
                .insert(id, fh.clone());
            fh
        }
    };
    fh.tab_stop(enabled).tab_index(0)
}

fn group_chip_element(
    shell_ent: &Entity<Shell>,
    g_ix: usize,
    travel: StripTravel,
    window: &Window,
    cx: &mut Context<TabStripView>,
) -> AnyElement {
    let p = crate::theme::palette();
    let (
        gid,
        color,
        collapsed,
        group_name,
        count,
        any_dirty,
        active_name,
        is_dragged,
        is_drop_into,
        bounds_slot,
    ) = {
        let shell = shell_ent.read(cx);
        let group = &shell.tab_groups[g_ix];
        let gid = group.id.clone();
        let color = group.color;
        let collapsed = group.collapsed;
        let group_name = group.name.clone();
        let mut count = 0usize;
        let mut any_dirty = false;
        let mut active_name = None;
        for (ix, t) in shell.tabs.iter().enumerate() {
            if t.group_id.as_deref() == Some(gid.as_str()) {
                count += 1;
                if t.dirty {
                    any_dirty = true;
                }
                if shell.active == Some(ix) {
                    active_name = Some(tab_display_name(t));
                }
            }
        }
        let is_dragged = shell
            .tab_ext
            .drag
            .borrow()
            .as_ref()
            .is_some_and(|d| d.dragged && matches!(&d.subject, DragSubject::Group(id) if id == &gid));
        let is_drop_into = shell
            .tab_ext
            .drag
            .borrow()
            .as_ref()
            .is_some_and(|d| d.dragged && d.into_group.as_deref() == Some(gid.as_str()));
        (
            gid,
            color,
            collapsed,
            group_name,
            count,
            any_dirty,
            active_name,
            is_dragged,
            is_drop_into,
            shell.tab_ext.group_bounds.clone(),
        )
    };
    let gp = p.group(color);

    let show_counts = crate::settings::current().group_counts;
    let mut tip = format!("{group_name} · {}", t_plural(count, "{n} 篇", "{n} note", "{n} notes"));
    if let Some(an) = active_name {
        tip.push_str(&tf!(" · 当前：{an}", an => an));
    }

    let ui = crate::shell_style::ui_scale();
    let tab_font = ui.sm.size;
    let tab_line = ui.sm.line_height;
    let focus = get_group_focus(shell_ent, &gid, cx);
    let focused_kb = focus.is_focused(window) && window.last_input_was_keyboard();

    let gid_down = gid.clone();
    let gid_right = gid.clone();
    let gid_click = gid.clone();
    let gid_bounds = gid.clone();
    let gid_left_act = gid.clone();
    let gid_right_act = gid.clone();
    let gid_toggle_act = gid.clone();
    let gid_menu_act = gid.clone();
    let offset = Rc::new(Cell::new(px(0.0)));

    let sh_left = shell_ent.clone();
    let sh_right = shell_ent.clone();
    let sh_toggle = shell_ent.clone();
    let sh_menu = shell_ent.clone();
    let sh_esc = shell_ent.clone();
    let sh_down = shell_ent.clone();
    let sh_rclick = shell_ent.clone();
    let sh_click = shell_ent.clone();

    let mut label_row = div()
        .min_w_0()
        .flex()
        .items_center()
        .overflow_hidden()
        .text_size(px(tab_font))
        .line_height(px(tab_line))
        .font_weight(css::LABEL_WEIGHT)
        .child(
            div()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(group_name),
        );
    if collapsed && show_counts {
        label_row = label_row.child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .font_features(tabular_nums())
                .child(format!(" · {count}")),
        );
    }
    if any_dirty {
        label_row = label_row.child(div().flex_none().whitespace_nowrap().child(" ●"));
    }

    let element = div()
        .id(SharedString::from(format!("tab-group-{gid}")))
        .key_context("TabGroupChip")
        .track_focus(&focus)
        .on_action(move |_: &MoveGroupLeft, w, cx| {
            sh_left.update(cx, |s, cx| s.move_group_by_keyboard(&gid_left_act, -1, w, cx));
        })
        .on_action(move |_: &MoveGroupRight, w, cx| {
            sh_right.update(cx, |s, cx| s.move_group_by_keyboard(&gid_right_act, 1, w, cx));
        })
        .on_action(move |_: &ToggleGroupChip, w, cx| {
            sh_toggle.update(cx, |s, cx| s.toggle_group_collapsed(&gid_toggle_act, w, cx));
        })
        .on_action(move |_: &OpenContextMenu, w, cx| {
            cx.stop_propagation();
            sh_menu.update(cx, |s, cx| s.open_group_menu_by_keyboard(&gid_menu_act, w, cx));
        })
        .on_action(cx.listener(|_, _: &TabStripNext, w, cx| {
            w.focus_next(cx);
            cx.notify();
        }))
        .on_action(cx.listener(|_, _: &TabStripPrev, w, cx| {
            w.focus_prev(cx);
            cx.notify();
        }))
        .on_action(move |_: &TopbarEscape, w, cx| {
            cx.stop_propagation();
            sh_esc.update(cx, |s, cx| s.restore_focus(w, cx));
        })
        .flex_none()
        .relative()
        .max_w(px(css::GROUP_CHIP_MAX_W))
        .h(px(crate::shell_style::ui_scale().badge_h))
        .ml(px(css::GROUP_CHIP_ML))
        .px(px(css::GROUP_CHIP_PAD_X))
        .rounded(px(css::GROUP_CHIP_RADIUS))
        .border_1()
        .border_color(p.ink.opacity(0.))
        .bg(gp.fill)
        .text_color(gp.ink)
        .flex()
        .items_center()
        .cursor_pointer()
        .when(is_dragged, |d| d.opacity(css::DISABLED_OPACITY))
        .tooltip(crate::tooltip::Tooltip::text(tip))
        .on_mouse_down(MouseButton::Left, cx.listener(move |_, ev: &gpui::MouseDownEvent, _, cx| {
            let preview_view = {
                let s = sh_down.read(cx);
                s.begin_group_drag_state(gid_down.clone(), ev.position.x);
                s.tab_ext.preview_view.clone()
            };
            if preview_view.read(cx).is_active() {
                preview_view.update(cx, |pv, cx| pv.hide(None, cx));
            }
            cx.notify();
        }))
        .on_mouse_down(MouseButton::Right, move |ev: &gpui::MouseDownEvent, w, cx| {
            cx.stop_propagation();
            sh_rclick.update(cx, |s, cx| s.open_group_menu(&gid_right, ev.position, w, cx));
        })
        .on_click(move |_, w, cx| {
            sh_click.update(cx, |s, cx| {
                if s.finish_tab_drag(true, w, cx) {
                    return;
                }
                s.toggle_group_collapsed(&gid_click, w, cx);
            });
        });
    let mut children = vec![TabFace::new(label_row, &offset).into_any_element()];
    if focused_kb {
        children.push(
            TabFace::new(
                crate::shell_style::focus::ring(css::GROUP_CHIP_RADIUS, crate::shell_style::focus::Kind::Line),
                &offset,
            )
            .into_any_element(),
        );
    }
    if is_drop_into {
        children.push(crate::shell_style::frame_2(div().absolute().inset_0().rounded(px(css::GROUP_CHIP_RADIUS)), gp.line)
            .into_any_element());
    }
    StripControl {
        tint: crate::motion::HoverTint {
            id: SharedString::from(format!("tab-group-hover-{gid}")).into(),
            element, idle: gp.fill, hover: gp.fill_hover, pressed: None, text: Some((gp.ink, gp.ink)), text_fade: true,
            timing: (crate::motion::GROUP_TINT, crate::motion::EASE_GEOMETRY, crate::motion::EASE_OUT),
            on_hover: |_: &bool, _: &mut Window, _: &mut App| {},
        },
        travel,
        radius: css::GROUP_CHIP_RADIUS,
        offset,
        record: Box::new(move |b| {
            let mut v = bounds_slot.borrow_mut();
            if let Some(slot) = v.iter_mut().find(|(id, _)| *id == gid_bounds) {
                slot.1 = b;
            } else {
                v.push((gid_bounds, b));
            }
        }),
        children,
    }.into_any_element()
}

fn close_tab_with_overlays(s: &mut Shell, id: TabId, w: &mut Window, cx: &mut Context<Shell>) {
    let Some(ix) = s.index_of_tab(id) else {
        return;
    };
    let menu_focused = s.tab_ext.menu.as_ref().is_some_and(|m| m.focus.is_focused(w));
    let closing_inactive = s.active != Some(ix);
    s.close_tab_menu(false, w, cx);
    s.hide_tab_preview(None, cx);
    s.close(ix, w, cx);
    if menu_focused && closing_inactive && s.accepting_input() {
        s.restore_focus(w, cx);
    }
}

fn tab_element(
    shell_ent: &Entity<Shell>,
    ix: usize,
    child_ix: usize,
    viewport: f32,
    travel: StripTravel,
    window: &Window,
    cx: &mut Context<TabStripView>,
) -> AnyElement {
    let p = crate::theme::palette();
    let (
        id,
        id_u64,
        active,
        bright,
        tab_icon,
        name,
        dirty,
        draft_over_cap,
        focused,
        tab_kb_focused,
        tab_focus,
        scroll,
        dragged_this,
        bounds_slot,
    ) = {
        let shell = shell_ent.read(cx);
        let tab = &shell.tabs[ix];
        let id = tab.id;
        let id_u64 = id.as_u64();
        let active = shell.active == Some(ix);
        // The bright face follows the press immediately. Widths change only on activation.
        let bright = shell.tab_ext.pressed_tab.get().map_or(active, |pressed| pressed == id);
        let is_start = tab.is_start();
        let is_folder = tab.is_generated_folder(cx);
        let tab_icon = if is_start {
            Some(Icon::Home)
        } else if is_folder || tab.is_index_page() {
            Some(Icon::Folder)
        } else {
            None
        };
        let name = tab_display_name(tab);
        let dirty = !is_start && !is_folder && tab.dirty;
        let draft_over_cap = dirty && tab.editor_id().is_some_and(|eid| shell.disk.draft_over_cap.contains(&eid));
        let focused = tab.focus.contains_focused(window, cx); // CSS :focus-within includes the close button.
        let tab_kb_focused = tab.focus.is_focused(window) && window.last_input_was_keyboard();
        let tab_focus = tab.focus.clone().tab_stop(active).tab_index(0);
        let dragged_this = shell
            .tab_ext
            .drag
            .borrow()
            .as_ref()
            .is_some_and(|d| d.dragged && matches!(d.subject, DragSubject::Tab(tid) if tid == id));
        (
            id,
            id_u64,
            active,
            bright,
            tab_icon,
            name,
            dirty,
            draft_over_cap,
            focused,
            tab_kb_focused,
            tab_focus,
            shell.tab_scroll.clone(),
            dragged_this,
            shell.tab_ext.tab_bounds.clone(),
        )
    };
    let group = format!("tab-{id}");
    let shell_close = shell_ent.clone();
    let shell_esc = shell_ent.clone();
    let sh_close_click = shell_ent.clone();
    let close_tab = move |_: &gpui::ClickEvent, w: &mut Window, cx: &mut App| {
        cx.stop_propagation();
        sh_close_click.update(cx, |s, cx| close_tab_with_overlays(s, id, w, cx));
    };
    let content_group = group.clone();
    let offset = Rc::new(Cell::new(px(0.0)));
    let content_offset = offset.clone();
    let look = tab_look(bright, active, focused);
    let icon_color = look.icon;
    let label_weight = look.weight;
    let content = container_query(move |size, _, _| {
        let width = f32::from(size.width);
        let narrow = width <= css::NARROW;
        let initial = width <= css::INITIAL_ONLY;
        let ui = crate::shell_style::ui_scale();
        let tab_font = ui.sm.size;
        let tab_line = ui.sm.line_height;
        let initial_font = ui.tab_initial_size;
        let initial_line = ui.tab_initial_lh;
        let mut label = div().relative().min_w_0().h_full().flex_1().flex().items_center()
            .overflow_hidden().border_1().border_color(p.ink.opacity(0.))
            .text_size(px(tab_font)).line_height(px(tab_line))
            .font_weight(label_weight);
        if initial {
            label = label.justify_center().text_size(px(initial_font)).line_height(px(initial_line));
        } else {
            let (left, right) = label_pads(width);
            label = label.py(px(css::LABEL_Y)).pl(px(left)).pr(px(right));
        }
        let face = tab_face_spec(tab_icon, &name, dirty, draft_over_cap, width);
        let indicator_el = match face.indicator {
            TabIndicator::DraftOverCap => Some(
                div()
                    .flex_none()
                    .text_color(p.danger)
                    .child(if initial { "⚠" } else { "⚠ " }),
            ),
            TabIndicator::Dirty => Some(div().flex_none().child("●")),
            TabIndicator::None => None,
        };
        let icon_el = face.icon.map(|ic| {
            let el = icons::icon(ic, icons::COMPACT_GLYPH, icon_color).flex_none();
            if initial { el } else { el.mr(px(space::S1)) }
        });
        if initial {
            label = label.children(indicator_el).children(icon_el);
        } else {
            label = label.children(icon_el).children(indicator_el);
        }
        if let Some(text) = face.text {
            label = label.child(
                div()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .when(!narrow, |d| d.text_ellipsis())
                    .child(text),
            );
        }
        if narrow && !initial {
            let normal = if bright { p.tab_active } else if focused { p.tab_inactive_hover } else { p.tab_inactive };
            label = label.child(div().absolute().right_0().top_0().bottom_0().w(px(css::FADE))
                .bg(fade(normal)).when(!bright && !active, |d|
                    d.group_hover(content_group.clone(), |s| s.bg(fade(p.tab_inactive_hover)))));
        }
        let mut row = div().size_full().flex().items_center().child(TabFace::new(label, &content_offset));
        if !narrow {
            // tab-bar.js overflow(): hide an edge-clipped close target but leave its slot.
            let clipped = scroll.bounds_for_item(child_ix).is_some_and(|b| {
                let view = scroll.bounds();
                let left = b.left() + scroll.offset().x + px(css::BORDER);
                let right = left + size.width - px(css::CLOSE_MARGIN);
                let close_left = right - px(css::CLOSE);
                (close_left.min(view.right()) - left.max(view.left())) < px(css::MIN)
                    || close_left < view.left() || right > view.right()
            });
            let slot = div().size(px(css::CLOSE)).mr(px(css::CLOSE_MARGIN)).flex_none();
            if clipped {
                row = row.child(slot);
            } else {
                let close_group = format!("close-{id}");
                let shell_close = shell_close.clone();
                let shell_esc = shell_esc.clone();
                row = row.child(slot.id(("close-tab", id_u64)).group(close_group.clone())
                    .key_context("TopbarButton").tab_index(0)
                    .flex().items_center().justify_center().rounded(px(css::BUTTON_RADIUS))
                    .border_1().border_color(p.ink.opacity(0.))
                    .when(!active && !focused, |d| d.opacity(0.).group_hover(content_group, |s| s.opacity(1.)))
                    .focus(|s| s.opacity(1.))
                    .focus_visible(move |s| s.opacity(1.).border_color(p.accent))
                    .on_action(move |_: &TopbarActivate, w, cx| {
                        cx.stop_propagation();
                        shell_close.update(cx, |s, cx| close_tab_with_overlays(s, id, w, cx));
                    })
                    .on_action(|_: &TabStripNext, w, cx| {
                        cx.stop_propagation();
                        w.focus_next(cx);
                        w.refresh();
                    })
                    .on_action(|_: &TabStripPrev, w, cx| {
                        cx.stop_propagation();
                        w.focus_prev(cx);
                        w.refresh();
                    })
                    .on_action(move |_: &TopbarEscape, w, cx| {
                        cx.stop_propagation();
                        shell_esc.update(cx, |s, cx| s.restore_focus(w, cx));
                    })
                    .child(TabFace::new(div().size_full().flex().items_center().justify_center()
                        .rounded(px(css::BUTTON_RADIUS)).group_hover(close_group.clone(), |s| s.bg(p.hover))
                        .child(icons::icon(Icon::Close, css::CLOSE_ICON, p.muted)
                            .group_hover(close_group, |s| s.text_color(p.ink))), &content_offset))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(close_tab));
            }
        }
        row
    });

    let sh_ml = shell_ent.clone();
    let sh_mr = shell_ent.clone();
    let sh_act = shell_ent.clone();
    let sh_menu = shell_ent.clone();
    let sh_nl = shell_ent.clone();
    let sh_nr = shell_ent.clone();
    let sh_nh = shell_ent.clone();
    let sh_ne = shell_ent.clone();
    let sh_esc = shell_ent.clone();
    let sh_down = shell_ent.clone();
    let sh_rdown = shell_ent.clone();
    let sh_up = shell_ent.clone();
    let sh_uout = shell_ent.clone();
    let sh_click = shell_ent.clone();
    let sh_mid = shell_ent.clone();
    let sh_hov = shell_ent.clone();

    let element = div().id(("tab", id_u64)).group(group).key_context("TabItem").track_focus(&tab_focus)
        .on_action(move |_: &MoveTabLeft, w, cx| {
            sh_ml.update(cx, |s, cx| s.move_tab_by_keyboard(id, -1, w, cx));
        })
        .on_action(move |_: &MoveTabRight, w, cx| {
            sh_mr.update(cx, |s, cx| s.move_tab_by_keyboard(id, 1, w, cx));
        })
        .on_action(move |_: &TabActivate, w, cx| {
            cx.stop_propagation();
            sh_act.update(cx, |s, cx| {
                if let Some(ix) = s.index_of_tab(id) { s.activate(ix, w, cx); }
            });
        })
        .on_action(move |_: &OpenContextMenu, w, cx| {
            cx.stop_propagation();
            sh_menu.update(cx, |s, cx| s.open_tab_menu_by_keyboard(id, w, cx));
        })
        .on_action(move |_: &TabNavLeft, w, cx| {
            sh_nl.update(cx, |s, cx| s.nav_visible_tab(id, -1, w, cx));
        })
        .on_action(move |_: &TabNavRight, w, cx| {
            sh_nr.update(cx, |s, cx| s.nav_visible_tab(id, 1, w, cx));
        })
        .on_action(move |_: &TabNavHome, w, cx| {
            sh_nh.update(cx, |s, cx| s.nav_visible_tab(id, -2, w, cx));
        })
        .on_action(move |_: &TabNavEnd, w, cx| {
            sh_ne.update(cx, |s, cx| s.nav_visible_tab(id, 2, w, cx));
        })
        .on_action(cx.listener(|_, _: &TabStripNext, w, cx| {
            w.focus_next(cx);
            cx.notify();
        }))
        .on_action(cx.listener(|_, _: &TabStripPrev, w, cx| {
            w.focus_prev(cx);
            cx.notify();
        }))
        .on_action(move |_: &TopbarEscape, w, cx| {
            cx.stop_propagation();
            sh_esc.update(cx, |s, cx| s.restore_focus(w, cx));
        })
        .flex_initial().flex_basis(px(css::BASIS)).w(px(css::BASIS))
        .min_w(px(css::min_width(active, viewport)))
        .h(px(crate::shell_style::ui_scale().control_h)).rounded(px(css::RADIUS)).border_1().cursor_pointer()
        .border_color(look.border)
        .bg(look.bg)
        .text_color(look.ink)
        .when(dragged_this, |d| d.opacity(css::DISABLED_OPACITY))
        .on_mouse_down(MouseButton::Left, cx.listener(move |_, ev: &gpui::MouseDownEvent, _, cx| {
            let preview_view = {
                let s = sh_down.read(cx);
                s.tab_ext.pressed_tab.set(Some(id));
                s.begin_tab_drag_state(id, ev.position.x);
                s.tab_ext.preview_view.clone()
            };
            if preview_view.read(cx).is_active() {
                preview_view.update(cx, |pv, cx| pv.hide(Some(id), cx));
            }
            cx.notify();
        }))
        .on_mouse_down(MouseButton::Right, move |ev: &gpui::MouseDownEvent, w, cx| {
            cx.stop_propagation();
            sh_rdown.update(cx, |s, cx| s.open_tab_menu(id, ev.position, w, cx));
        })
        .on_mouse_up(MouseButton::Left, cx.listener(move |_, _, _, cx| {
            if sh_up.read(cx).tab_ext.pressed_tab.take().is_some() { cx.notify(); }
        }))
        .on_mouse_up_out(MouseButton::Left, cx.listener(move |_, _, _, cx| {
            let slot = &sh_uout.read(cx).tab_ext.pressed_tab;
            if slot.get() == Some(id) { slot.set(None); cx.notify(); }
        }))
        .on_click(move |_, w, cx| {
            sh_click.update(cx, |s, cx| {
                if s.finish_tab_drag(true, w, cx) {
                    return;
                }
                if let Some(ix) = s.index_of_tab(id) { s.activate(ix, w, cx); }
            });
        })
        .on_aux_click(move |e: &gpui::ClickEvent, w, cx| {
            if e.is_middle_click() {
                cx.stop_propagation();
                sh_mid.update(cx, |s, cx| close_tab_with_overlays(s, id, w, cx));
            }
        })
        .relative();
    let hover = move |on: &bool, _: &mut Window, cx: &mut App| {
        let preview_view = {
            let s = sh_hov.read(cx);
            if s.tab_ext.drag.borrow().is_some() {
                return;
            }
            s.tab_ext.preview_view.clone()
        };
        preview_view.update(cx, |pv, cx| pv.hover_tab(id, *on, cx));
    };
    // One element shape in every state: a press re-renders the tab between mouse
    // down and up, and a changed shape drops GPUI's pending click (no switch).
    // The pressed or active tab takes no hover tint; a press shows at once
    // (its own tween key), as in Electron (tab-bar.css: no transition).
    let (tween, idle, hover_fill, text) = if bright || active {
        let fill = if bright { p.tab_active } else { p.tab_inactive };
        ("tab-still", fill, fill, None)
    } else {
        let (idle, ink) = if focused { (p.tab_inactive_hover, p.ink) } else { (p.tab_inactive, p.muted) };
        ("tab-hover", idle, p.tab_inactive_hover, Some((ink, p.ink)))
    };
    let mut children = vec![content.into_any_element()];
    if tab_kb_focused {
        children.push(
            TabFace::new(
                crate::shell_style::focus::ring(css::RADIUS, crate::shell_style::focus::Kind::Line),
                &offset,
            )
            .into_any_element(),
        );
    }
    StripControl {
        tint: crate::motion::HoverTint {
            id: (tween, id_u64).into(), element, idle, hover: hover_fill,
            pressed: None, text, text_fade: false,
            timing: (crate::motion::BUTTON_TINT, crate::motion::EASE, crate::motion::EASE),
            on_hover: hover,
        },
        travel,
        radius: css::RADIUS,
        offset,
        record: Box::new(move |b| {
            let mut v = bounds_slot.borrow_mut();
            if let Some(slot) = v.iter_mut().find(|(tid, _)| *tid == id) {
                slot.1 = b;
            } else {
                v.push((id, b));
            }
        }),
        children,
    }.into_any_element()
}

fn tab_strip_wheel(scroll: ScrollHandle, glide: TabStripGlide, shell_id: EntityId) -> impl IntoElement {
    let scroll_bounds = scroll.clone();
    canvas(
        move |_, window, _| window.insert_hitbox(scroll_bounds.bounds(), gpui::HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let scroll = scroll;
            let glide = glide;
            window.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                    return;
                }
                if crate::smooth_scroll::ctrl_wheel_action_at(ev, cx.background_executor().now())
                    != crate::smooth_scroll::CtrlWheel::Pass
                {
                    cx.stop_propagation();
                    return;
                }
                let outcome = match classify_tab_wheel(ev.delta, scroll.bounds().size.width) {
                    Some(TabWheelAction::Browse { delta, smooth }) => {
                        glide.browse(delta, smooth, &scroll, shell_id, window, cx)
                    }
                    Some(TabWheelAction::HorizontalDirect { delta }) => {
                        glide.direct_horizontal(delta, &scroll, shell_id, cx)
                    }
                    None => crate::smooth_scroll::WheelOutcome::IGNORED,
                };
                if outcome.used {
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_0()
}

fn browse_button(
    scroll: ScrollHandle,
    glide: TabStripGlide,
    shell_id: EntityId,
    back: bool,
    width: f32,
) -> AnyElement {
    // Prepaint after the strip so disabled state uses this frame's clamped scroll offset.
    container_query(move |_, _, _| {
        let p = crate::theme::palette();
        let left = -scroll.offset().x;
        let epsilon = px(css::OVERFLOW_EPSILON);
        let enabled = if back { left >= epsilon } else { scroll.max_offset().x - left > epsilon };
        let scroll = scroll.clone();
        let glide = glide.clone();
        div().id(if back { "tabs-back" } else { "tabs-forward" })
            .size_full().flex().items_center().justify_center().rounded(px(css::BUTTON_RADIUS))
            .child(icons::icon(if back { Icon::ChevronLeft } else { Icon::ChevronRight }, css::NAV_ICON, p.ink))
            .when(!enabled, |d| d.opacity(css::DISABLED_OPACITY))
            .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(p.hover))
                .on_click(move |_, window, cx| {
                    let step = f32::from(scroll.bounds().size.width) * css::BROWSE_FRACTION;
                    let delta = if back { -step } else { step };
                    glide.browse(delta, true, &scroll, shell_id, window, cx);
                }))
    }).w(px(width)).h(px(crate::shell_style::ui_scale().row_h)).flex_none().into_any_element()
}

fn topbar_kb_wrap_with(
    fh: FocusHandle,
    id: &'static str,
    enabled: bool,
    el: AnyElement,
    on_activate: Rc<dyn Fn(&mut Window, &mut App)>,
    on_next: Rc<dyn Fn(&mut Window, &mut App)>,
    on_prev: Rc<dyn Fn(&mut Window, &mut App)>,
    on_escape: Rc<dyn Fn(&mut Window, &mut App)>,
    window: &Window,
) -> AnyElement {
    let focused_kb = enabled && fh.is_focused(window) && window.last_input_was_keyboard();
    div()
        .id(SharedString::from(format!("kb-{id}")))
        .relative()
        .flex_none()
        .key_context("TopbarButton")
        .track_focus(&fh)
        .on_action(move |_: &TopbarActivate, w, cx| {
            cx.stop_propagation();
            if enabled {
                on_activate(w, cx);
            }
        })
        .on_action(move |_: &TabStripNext, w, cx| {
            cx.stop_propagation();
            on_next(w, cx);
        })
        .on_action(move |_: &TabStripPrev, w, cx| {
            cx.stop_propagation();
            on_prev(w, cx);
        })
        .on_action(move |_: &TopbarEscape, w, cx| {
            cx.stop_propagation();
            on_escape(w, cx);
        })
        .child(el)
        .when(focused_kb, |d| {
            d.child(crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Button))
        })
        .into_any_element()
}

fn topbar_kb_wrap(
    shell: &mut Shell,
    id: &'static str,
    enabled: bool,
    el: AnyElement,
    on_activate: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
    window: &Window,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let fh = shell.topbar_focus_handle(id, enabled, cx);
    let sh_act = cx.entity();
    let sh_next = cx.entity();
    let sh_prev = cx.entity();
    let sh_esc = cx.entity();
    topbar_kb_wrap_with(
        fh,
        id,
        enabled,
        el,
        Rc::new(move |w, cx| sh_act.update(cx, |s, cx| on_activate(s, w, cx))),
        Rc::new(move |w, cx| {
            w.focus_next(cx);
            sh_next.update(cx, |s, cx| {
                s.tab_ext.strip_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        }),
        Rc::new(move |w, cx| {
            w.focus_prev(cx);
            sh_prev.update(cx, |s, cx| {
                s.tab_ext.strip_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        }),
        Rc::new(move |w, cx| sh_esc.update(cx, |s, cx| s.restore_focus(w, cx))),
        window,
    )
}

fn history_controls(shell: &mut Shell, ui: crate::shell_style::UiScale, window: &Window, cx: &mut Context<Shell>) -> AnyElement {
    let p = crate::theme::palette();
    let can_back = shell.can_navigate(-1, cx);
    let can_fwd = shell.can_navigate(1, cx);
    let mut btn = |id: &'static str, ic: Icon, tip: SharedString, enabled: bool, dir: i32| {
        let mut b = icons::standard_icon_box_for(id, ic, p.ink, ui)
            .tooltip(crate::tooltip::Tooltip::text(tip));
        if !enabled {
            b = b.opacity(css::DISABLED_OPACITY);
        } else {
            b = b
                .cursor_pointer()
                .hover(|s| s.bg(p.hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |s, _, w, cx| s.travel_history(dir, w, cx)));
        }
        topbar_kb_wrap(shell, id, enabled, b.into_any_element(), move |s, w, cx| s.travel_history(dir, w, cx), window, cx)
    };
    let back_el = btn(
        "history-back",
        Icon::ChevronLeft,
        SharedString::from(crate::keys::adapt_nav_shortcuts_in_text(t("后退 · Alt+←")).into_owned()),
        can_back,
        -1,
    );
    let fwd_el = btn(
        "history-forward",
        Icon::ChevronRight,
        SharedString::from(crate::keys::adapt_nav_shortcuts_in_text(t("前进 · Alt+→")).into_owned()),
        can_fwd,
        1,
    );
    div()
        .id("history-controls")
        .flex_none()
        .flex()
        .items_center()
        .gap(px(0.))
        .child(back_el)
        .child(fwd_el)
        .into_any_element()
}

pub(crate) fn tab_entry_visible(
    item_bounds: Option<Bounds<Pixels>>,
    view_bounds: Bounds<Pixels>,
    scroll_x: Pixels,
    overscan: Pixels,
) -> bool {
    if view_bounds.size.width <= px(1.0) {
        return true;
    }
    let Some(b) = item_bounds else {
        return true;
    };
    let left = b.left() + scroll_x;
    let right = b.right() + scroll_x;
    right >= view_bounds.left() - overscan && left <= view_bounds.right() + overscan
}

pub struct TabStripView {
    shell: WeakEntity<Shell>,
}

impl TabStripView {
    pub(crate) fn new(shell: WeakEntity<Shell>, cx: &mut Context<Shell>) -> Entity<Self> {
        let shell_ent = cx.entity();
        cx.new(|strip_cx| {
            strip_cx.observe(&shell_ent, |_, _, cx| cx.notify()).detach();
            Self { shell }
        })
    }

    pub(crate) fn update_tab_drag(
        &mut self,
        x: Pixels,
        pressed_left: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shell) = self.shell.upgrade() else {
            return;
        };
        if !pressed_left {
            shell.update(cx, |s, cx| {
                let _ = s.finish_tab_drag(false, window, cx);
            });
            return;
        }
        let (start_x, was_dragged) = {
            let s = shell.read(cx);
            let borrow = s.tab_ext.drag.borrow();
            let Some(drag) = borrow.as_ref() else {
                return;
            };
            (drag.start_x, drag.dragged)
        };
        let became_dragged = !was_dragged && f32::from(x - start_x).abs() > crate::shell_style::tab_preview::DRAG_SLOP;
        if became_dragged {
            let preview_view = {
                let s = shell.read(cx);
                s.set_tab_drag_fast(true, cx);
                *s.tab_ext.flip.borrow_mut() = None;
                s.tab_ext.pressed_tab.set(None);
                s.tab_ext.preview_view.clone()
            };
            if preview_view.read(cx).is_active() {
                preview_view.update(cx, |pv, cx| pv.hide(None, cx));
            }
        }
        let is_dragged = was_dragged || became_dragged;
        let s = shell.read(cx);
        if is_dragged {
            if let Some(drag) = s.tab_ext.drag.borrow_mut().as_mut() {
                drag.current_x = x;
                drag.dragged = true;
            }
            s.recompute_tab_drag_target();
            self.step_tab_drag_autoscroll(window, cx);
            cx.notify();
        } else if let Some(drag) = s.tab_ext.drag.borrow_mut().as_mut() {
            drag.current_x = x;
        }
    }

    fn step_tab_drag_autoscroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = self.shell.upgrade() else {
            return;
        };
        let need_schedule = {
            let s = shell.read(cx);
            let Some((x, dragged, frame_pending)) = s
                .tab_ext
                .drag
                .borrow()
                .as_ref()
                .map(|d| (d.current_x, d.dragged, d.scroll_frame_pending))
            else {
                return;
            };
            if !dragged {
                return;
            }
            let strip_bounds = s.tab_scroll.bounds();
            let delta = crate::tabbar_ext::tab_edge_scroll_delta(
                f32::from(x),
                f32::from(strip_bounds.left()),
                f32::from(strip_bounds.right()),
            );
            if delta == 0.0 {
                return;
            }
            let before = s.tab_scroll.offset();
            let max_x = s.tab_scroll.max_offset().x;
            let next_x = (before.x + px(delta)).clamp(-max_x, px(0.0));
            if next_x == before.x {
                return;
            }
            s.tab_scroll.set_offset(point(next_x, before.y));
            s.shift_cached_tab_bounds(next_x - before.x);
            s.recompute_tab_drag_target();
            let sched = !frame_pending;
            if sched {
                if let Some(drag) = s.tab_ext.drag.borrow_mut().as_mut() {
                    drag.scroll_frame_pending = true;
                }
            }
            sched
        };
        cx.notify();
        if !need_schedule {
            return;
        }
        let owner = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = owner.update(cx, |strip, cx| {
                let Some(shell) = strip.shell.upgrade() else {
                    return;
                };
                {
                    let s = shell.read(cx);
                    let mut drag_ref = s.tab_ext.drag.borrow_mut();
                    let Some(drag) = drag_ref.as_mut() else {
                        return;
                    };
                    if !drag.scroll_frame_pending {
                        return;
                    }
                    drag.scroll_frame_pending = false;
                }
                strip.step_tab_drag_autoscroll(window, cx);
            });
        });
    }
}

impl Render for TabStripView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "shot")]
        TAB_STRIP_RENDER_COUNT.set(TAB_STRIP_RENDER_COUNT.get() + 1);
        let Some(shell_ent) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        let viewport = f32::from(window.viewport_size().width);
        let strip_id = cx.entity_id();
        let drag_titlebar = crate::winchrome::transparent_titlebar();
        let sh_new = shell_ent.clone();
        let sh_nav = cx.entity();
        let sh_prev = cx.entity();
        let sh_next_shell = shell_ent.clone();
        let sh_prev_shell = shell_ent.clone();
        let sh_esc = shell_ent.clone();
        let (
            fullscreen,
            slot_strip,
            tab_scroll,
            glide,
            group_bounds,
            tab_bounds,
            drop_indicator,
            new_tab_bounds,
            minimum,
            visible_count,
            has_flip,
            flip_gen,
            entries,
        ) = {
            let shell = shell_ent.read(cx);
            shell.tab_ext.glide.note_active_tab(shell.active_tab().map(|t| t.id));
            let fullscreen = shell.is_fullscreen_ui(window);
            let slot_strip = shell.win_chrome.bounds.clone();
            let entries = shell.strip_entries();
            let minimum = strip_minimum(&entries, shell.active, viewport);
            let visible_count = entries.len();
            (
                fullscreen,
                slot_strip,
                shell.tab_scroll.clone(),
                shell.tab_ext.glide.clone(),
                shell.tab_ext.group_bounds.clone(),
                shell.tab_ext.tab_bounds.clone(),
                shell.render_tab_drop_indicator(),
                shell.tab_ext.new_tab_bounds.clone(),
                minimum,
                visible_count,
                shell.tab_ext.flip.borrow().is_some(),
                shell.tab_ext.flip_generation.get(),
                entries,
            )
        };

        let (flip_progress, flipping) = if has_flip {
            crate::motion::enter_progress(
                ("tab-fold", flip_gen),
                (crate::motion::TAB_FOLD, crate::motion::EASE_GEOMETRY),
                window,
                cx,
            )
        } else {
            (1.0, false)
        };

        enum PreparedItem {
            Group {
                g_ix: usize,
                travel: StripTravel,
            },
            Tab {
                t_ix: usize,
                child_ix: usize,
                travel: StripTravel,
            },
            CulledTab,
        }

        let (prepared, group_lines) = {
            let shell = shell_ent.read(cx);
            if !flipping {
                *shell.tab_ext.flip.borrow_mut() = None;
            }
            let flip = shell.tab_ext.flip.borrow().clone();
            let drag = shell
                .tab_ext
                .drag
                .borrow()
                .as_ref()
                .filter(|d| d.dragged)
                .map(|d| (d.subject.clone(), d.current_x - d.start_x + d.start_scroll_x - shell.tab_scroll.offset().x));
            let group_lines: Vec<(String, crate::tabgroups::GroupColor, TabId)> =
                if flip.is_none() && drag.is_none() && !shell.tab_groups.is_empty() {
                    shell
                        .tab_groups
                        .iter()
                        .filter(|g| !g.collapsed)
                        .filter_map(|g| {
                            let last_id = shell
                                .tabs
                                .iter()
                                .rev()
                                .find(|t| t.group_id.as_deref() == Some(g.id.as_str()))
                                .map(|t| t.id)?;
                            Some((g.id.clone(), g.color, last_id))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
            let last_group_tabs: HashSet<TabId> = group_lines.iter().map(|(_, _, id)| *id).collect();
            let view_bounds = shell.tab_scroll.bounds();
            let scroll_x = shell.tab_scroll.offset().x;
            let overscan = px(css::BASIS);
            let mut culled_ids: Vec<TabId> = Vec::new();

            let prepared: Vec<PreparedItem> = entries
                .into_iter()
                .enumerate()
                .map(|(child_ix, entry)| match entry {
                    StripEntry::GroupHeader(g_ix) => {
                        let gid = &shell.tab_groups[g_ix].id;
                        let travel = if let Some((DragSubject::Group(held), delta)) = &drag
                            && held == gid
                        {
                            StripTravel::Drag(*delta)
                        } else if let Some(&from) = flip.as_ref().and_then(|flip| flip.chips.get(gid)) {
                            StripTravel::Flip { from, progress: flip_progress }
                        } else {
                            StripTravel::Still
                        };
                        PreparedItem::Group { g_ix, travel }
                    }
                    StripEntry::Tab(t_ix) => {
                        let tab = &shell.tabs[t_ix];
                        let id = tab.id;
                        let active = shell.active == Some(t_ix);
                        let dragged_this = drag
                            .as_ref()
                            .is_some_and(|(subj, _)| matches!(subj, DragSubject::Tab(held) if *held == id));
                        let focused = tab.focus.contains_focused(window, cx);
                        let keep_live = active
                            || dragged_this
                            || focused
                            || flip.is_some()
                            || last_group_tabs.contains(&id)
                            || tab_entry_visible(
                                shell.tab_scroll.bounds_for_item(child_ix),
                                view_bounds,
                                scroll_x,
                                overscan,
                            );
                        if !keep_live {
                            culled_ids.push(id);
                            return PreparedItem::CulledTab;
                        }
                        let travel = if let Some((DragSubject::Tab(held), delta)) = &drag
                            && *held == id
                        {
                            StripTravel::Drag(*delta)
                        } else if let Some(flip) = &flip {
                            match flip.tabs.get(&id) {
                                Some(&from) => StripTravel::Flip { from, progress: flip_progress },
                                None if tab.group_id.as_deref() == Some(flip.group.as_str()) => StripTravel::Enter {
                                    chip: flip.group.clone(),
                                    bounds: shell.tab_ext.group_bounds.clone(),
                                    progress: flip_progress,
                                },
                                None => StripTravel::Still,
                            }
                        } else {
                            StripTravel::Still
                        };
                        PreparedItem::Tab { t_ix, child_ix, travel }
                    }
                })
                .collect();
            if !culled_ids.is_empty() {
                shell
                    .tab_ext
                    .tab_bounds
                    .borrow_mut()
                    .retain(|(tid, _)| !culled_ids.contains(tid));
            }
            (prepared, group_lines)
        };

        let children: Vec<AnyElement> = prepared
            .into_iter()
            .map(|item| match item {
                PreparedItem::Group { g_ix, travel } => {
                    group_chip_element(&shell_ent, g_ix, travel, window, cx)
                }
                PreparedItem::Tab { t_ix, child_ix, travel } => {
                    tab_element(&shell_ent, t_ix, child_ix, viewport, travel, window, cx)
                }
                PreparedItem::CulledTab => div()
                    .flex_initial()
                    .flex_basis(px(css::BASIS))
                    .w(px(css::BASIS))
                    .min_w(px(css::min_width(false, viewport)))
                    .h(px(crate::shell_style::ui_scale().control_h))
                    .into_any_element(),
            })
            .collect();
        let new_fh = get_topbar_focus(&shell_ent, "new-note", true, cx);

        let sh_leave = shell_ent.clone();
        let tabs = div().id("note-tabs").flex_initial().min_w_0().h_full().flex().items_center()
            .gap(px(css::GAP)).overflow_hidden().overflow_x_scroll().track_scroll(&tab_scroll)
            .on_hover(move |on: &bool, _, cx| {
                if !*on {
                    let preview_view = sh_leave.read(cx).tab_ext.preview_view.clone();
                    preview_view.update(cx, |pv, cx| pv.leave_strip(cx));
                }
            })
            .children(children)
            .child(tab_strip_wheel(tab_scroll.clone(), glide.clone(), strip_id));
        let group_lines_el = (!group_lines.is_empty()).then(|| {
            let tab_scroll = tab_scroll.clone();
            let lines = canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    let strip_bounds = tab_scroll.bounds();
                    let g_map = group_bounds.borrow();
                    let t_map = tab_bounds.borrow();
                    for (gid, color, last_tab_id) in &group_lines {
                        let first = g_map.iter().find(|(id, _)| id == gid).map(|(_, b)| *b);
                        let last = t_map.iter().find(|(tid, _)| *tid == *last_tab_id).map(|(_, b)| *b);
                        if let (Some(first_b), Some(last_b)) = (first, last) {
                            let left = (first_b.left() + px(css::GROUP_LINE_INSET)).max(strip_bounds.left());
                            let right = (last_b.right() - px(css::GROUP_LINE_INSET)).min(strip_bounds.right());
                            if right > left {
                                let y = last_b.bottom() + px(css::GROUP_LINE_BOTTOM);
                                let line_bounds = gpui::Bounds {
                                    origin: gpui::point(left, y),
                                    size: gpui::size(right - left, px(css::GROUP_LINE_H)),
                                };
                                let gp = crate::theme::palette().group(*color);
                                window.paint_quad(
                                    gpui::fill(line_bounds, gp.line).corner_radii(px(css::GROUP_LINE_RADIUS)),
                                );
                            }
                        }
                    }
                },
            )
            .absolute()
            .inset_0();
            if !crate::motion::enabled(cx) {
                return lines.into_any_element();
            }
            crate::motion::fade("tab-group-lines", div().absolute().inset_0().child(lines),
                crate::motion::GROUP_LINES, cx)
        });
        let new_btn = topbar_kb_wrap_with(
            new_fh,
            "new-note",
            true,
            crate::appshell::new_note_button(self.shell.clone(), new_tab_bounds),
            Rc::new(move |w, cx| sh_new.update(cx, |s, cx| s.open_start_tab(w, cx))),
            Rc::new(move |w, cx| {
                w.focus_next(cx);
                sh_nav.update(cx, |_, cx| cx.notify());
                sh_next_shell.update(cx, |_, cx| cx.notify());
            }),
            Rc::new(move |w, cx| {
                w.focus_prev(cx);
                sh_prev.update(cx, |_, cx| cx.notify());
                sh_prev_shell.update(cx, |_, cx| cx.notify());
            }),
            Rc::new(move |w, cx| sh_esc.update(cx, |s, cx| s.restore_focus(w, cx))),
            window,
        );
        let ui = crate::shell_style::ui_scale();
        let new_w = ui.row_h + css::GAP;
        container_query(move |size, _, _| {
            // Measure the strip without navigation buttons, so they disappear again on resize.
            let overflow = minimum > f32::from(size.width) - css::SPACER_MIN - new_w + css::OVERFLOW_EPSILON;
            let nav = css::nav_width(viewport, ui);
            div().relative().size_full().flex().items_center()
                .when(overflow, |d| d.pl(px(nav)))
                .child(div().relative().min_w_0().h_full().flex().items_center()
                    .child(tabs)
                    .children(group_lines_el)
                    .children(drop_indicator)
                    .child(crate::winchrome::track_bounds(slot_strip.clone(), |b, bounds| {
                        b.tabs_strip = Some(bounds);
                    })))
                .when(overflow, |d| d.child(browse_button(tab_scroll.clone(), glide.clone(), strip_id, false, nav)))
                .child(div().flex_none().when(visible_count > 0, |d| d.ml(px(css::GAP))).child(new_btn))
                .child(
                    div()
                        .id("topbar-drag-space")
                        .relative()
                        .flex_1()
                        .min_w(px(css::SPACER_MIN))
                        .h_full()
                        .when(drag_titlebar && !fullscreen, |d| {
                            let d = d.window_control_area(gpui::WindowControlArea::Drag);
                            if cfg!(target_os = "macos") {
                                d.on_mouse_down(MouseButton::Left, |ev, window, _| {
                                    if ev.click_count == 2 {
                                        window.titlebar_double_click();
                                    }
                                })
                            } else {
                                d
                            }
                        })
                        .child(crate::winchrome::track_bounds(slot_strip, |b, bounds| {
                            b.drag_space = Some(bounds);
                        })),
                )
                .when(overflow, |d| d.child(div().absolute().left_0().top_0().h_full().flex().items_center()
                    .child(browse_button(tab_scroll, glide, strip_id, true, nav))))
        })
        .size_full()
        .into_any_element()
    }
}

/// The label of a window started by opening a file: its tabs are not kept.
fn temporary_button(viewport: f32, ui: crate::shell_style::UiScale, cx: &Context<Shell>) -> AnyElement {
    use crate::shell_style::space;
    let p = crate::theme::palette();
    let sm = ui.sm;
    let label = t("临时窗口");
    let wide = viewport > css::TEMPORARY_ICON_ONLY;
    icons::standard_icon_box_for("temporary-window", Icon::Clock, p.accent, ui)
        .when(wide, |d| {
            d.w(gpui::auto())
                .px(px(space::S2))
                .gap(px(space::S1))
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .font_weight(sm.weight)
                .text_color(p.ink)
                .whitespace_nowrap()
                .child(label)
        })
        .bg(p.accent_soft)
        .cursor_pointer()
        .hover(move |s| s.bg(p.hover))
        .active(move |s| s.bg(p.pressed))
        .tooltip(crate::tooltip::Tooltip::text(t("临时窗口：关闭后不保留这里的标签页")))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|s, _, w, cx| s.ask_keep_window(w, cx)))
        .into_any_element()
}

/// Width of `temporary_button` at this window width.
fn temporary_width(viewport: f32, ui: crate::shell_style::UiScale, window: &Window, cx: &App) -> f32 {
    use crate::shell_style::chrome_text_width;
    if viewport <= css::TEMPORARY_ICON_ONLY {
        return ui.row_h;
    }
    let label = chrome_text_width(t("临时窗口"), ui.sm, window, cx);
    2.0 * space::S2 + icons::STANDARD_GLYPH + space::S1 + label
}

/// The narrowest the group chips and tabs of the strip can be, side by side.
fn strip_minimum(entries: &[StripEntry], active: Option<usize>, viewport: f32) -> f32 {
    let items: f32 = entries
        .iter()
        .map(|entry| match entry {
            StripEntry::GroupHeader(_) => css::GROUP_CHIP_MIN_W + css::GROUP_CHIP_ML,
            StripEntry::Tab(ix) => css::min_width(active == Some(*ix), viewport),
        })
        .sum();
    items + entries.len().saturating_sub(1) as f32 * css::GAP
}

/// How many of the buttons in `optional` (their widths with the gap beside them,
/// the least needed first) the top bar leaves out so that a row of `full` fits
/// into `room`, and whether it is still too wide without them.
fn topbar_left_out(full: f32, room: f32, optional: &[f32]) -> (usize, bool) {
    let mut over = full - room;
    let mut left_out = 0;
    while over > 0.0 && left_out < optional.len() {
        over -= optional[left_out];
        left_out += 1;
    }
    (left_out, over > 0.0)
}

pub(super) fn strip(shell: &mut Shell, viewport: f32, window: &mut Window, chrome: crate::theme::ChromeColors, cx: &mut Context<Shell>) -> AnyElement {
    shell.win_chrome.reset_frame();
    let own = crate::winchrome::own_window_controls();
    let fullscreen = shell.is_fullscreen_ui(window);
    let slot = shell.win_chrome.bounds.clone();
    let strip_el = shell
        .tab_ext
        .strip_view
        .clone()
        .cached(StyleRefinement::default().size_full());
    let has_note = shell.editor().is_some();
    let cfg = crate::settings::current();
    #[cfg(feature = "shot")]
    TOPBAR_SHOT.with(|b| {
        *b.borrow_mut() = TopbarShotBounds {
            wide: cfg.wide,
            has_note,
            ..TopbarShotBounds::default()
        };
    });
    let marks_el = shell.ai_marks_button(cx);
    let proposals_el = shell.proposals_button(cx);
    let temporary = shell.disk.kept_session.is_some();
    let gap = css::bar_gap(viewport);
    let inset = crate::winchrome::topbar_left_inset(fullscreen);
    // What the row needs, in its order, comes from the window's width and from
    // what is shown alone, so a window of one width always shows the same.
    let ui = crate::shell_style::ui_scale_for(cfg.ui_size);
    let button = ui.row_h;
    let note_tools = if has_note { 2.0 * (css::GAP + button) } else { 0.0 };
    let tabs_need = strip_minimum(&shell.strip_entries(), shell.active, viewport).min(2.0 * css::nav_width(viewport, ui));
    let row = [
        cfg.show_history_buttons.then_some(2.0 * button),
        Some(button + note_tools),
        Some(tabs_need + button + css::GAP + css::SPACER_MIN),
        temporary.then(|| temporary_width(viewport, ui, window, cx)),
        shell.editor().map(|ed| crate::modes::mode_switch_width(ed, window, cx)),
        has_note.then_some(css::BORDER + 2.0 * css::RULE_MARGIN),
        marks_el.is_some().then_some(button),
        proposals_el.is_some().then_some(button),
        Some(3.0 * button + 2.0 * gap),
        own.then(|| crate::winchrome::window_controls_width(fullscreen)),
    ];
    let full = row.iter().flatten().map(|w| w + gap).sum::<f32>() - gap
        + inset
        + css::bar_padding(viewport) * if own { 1.0 } else { 2.0 };
    // Theme, width, back and forward, export; then open and save, before a button is cut off.
    let optional = [
        button + gap,
        button + gap,
        if cfg.show_history_buttons { 2.0 * button + gap } else { 0.0 },
        if has_note { button + css::GAP } else { 0.0 },
        if has_note { button + css::GAP } else { button },
        if has_note { button } else { 0.0 },
    ];
    let (left_out, too_narrow) = topbar_left_out(full, viewport, &optional);
    let [show_theme, show_width, show_history, show_export, show_open, show_save]: [bool; 6] =
        std::array::from_fn(|ix| ix >= left_out);
    let open_el = show_open.then(|| {
        topbar_kb_wrap(
            shell,
            "topbar-open",
            true,
            wrap_topbar_shot_btn(Shell::open_button(cx), TopbarBtn::Open),
            |s, w, cx| s.open_files_dialog(w, cx),
            window,
            cx,
        )
    });
    let save_el = (has_note && show_save).then(|| {
        topbar_kb_wrap(
            shell,
            "topbar-save",
            true,
            wrap_topbar_shot_btn(Shell::save_button(cx), TopbarBtn::Save),
            |s, w, cx| s.save_active(w, cx),
            window,
            cx,
        )
    });
    let export_el = (has_note && show_export).then(|| {
        topbar_kb_wrap(
            shell,
            "topbar-export",
            true,
            wrap_topbar_shot_btn(
                Shell::export_button(cx),
                TopbarBtn::Export,
            ),
            |s, w, cx| s.export_from_button(w, cx),
            window,
            cx,
        )
    });
    let doc_tools = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(css::GAP))
        .children(open_el)
        .children(save_el)
        .children(export_el);
    let history_el = (cfg.show_history_buttons && show_history)
        .then(|| history_controls(shell, ui, window, cx));
    let width_el = show_width.then(|| {
        topbar_kb_wrap(
            shell,
            "width-toggle",
            true,
            wrap_topbar_shot_btn(Shell::width_toggle_button(cfg.wide, cx), TopbarBtn::WidthToggle),
            |s, w, cx| s.toggle_wide(w, cx),
            window,
            cx,
        )
    });
    let theme_el = show_theme.then(|| {
        topbar_kb_wrap(
            shell,
            "theme-toggle",
            true,
            wrap_topbar_shot_btn(Shell::theme_button(cx), TopbarBtn::Theme),
            |s, w, cx| s.toggle_theme(w, cx),
            window,
            cx,
        )
    });
    let settings_el = topbar_kb_wrap(
        shell,
        "settings-open",
        true,
        wrap_topbar_shot_btn(Shell::settings_button(cx), TopbarBtn::Settings),
        |s, w, cx| s.open_settings(None, w, cx),
        window,
        cx,
    );
    let temporary_el = temporary.then(|| {
        topbar_kb_wrap(
            shell,
            "temporary-window",
            true,
            temporary_button(viewport, ui, cx),
            |s, w, cx| s.ask_keep_window(w, cx),
            window,
            cx,
        )
    });
    // Everything but the window's own buttons: a row still too wide is cut off here.
    let tools = div().flex_1().min_w_0().h_full().flex().items_center().gap(px(gap))
        .when(too_narrow, |d| d.overflow_hidden())
        .children(history_el)
        .child(doc_tools)
        .child(div().flex_1().min_w_0().h_full().when(too_narrow, |d| d.overflow_hidden()).child(strip_el))
        .children(temporary_el)
        .when(has_note, |d| {
            d.children(crate::modes::mode_switch(shell.editor(), window, cx).map(|el| {
                div()
                    .relative()
                    .flex_none()
                    .child(el)
                    .child(crate::winchrome::track_bounds(slot.clone(), |b, bounds| {
                        b.mode_switch = Some(bounds);
                    }))
            }))
            .child(div().w(px(css::BORDER)).h(px(css::RULE_HEIGHT)).mx(px(css::RULE_MARGIN)).flex_none().bg(chrome.line))
        })
        .children(marks_el)
        .children(proposals_el)
        .children(width_el)
        .children(theme_el)
        .child(settings_el);
    div().id("app-topbar").relative().h(px(crate::shell_style::ui_scale().topbar_h)).flex_none().w_full().flex().items_center().gap(px(gap))
        .pl(px(css::bar_padding(viewport) + inset))
        .pr(px(if own { 0.0 } else { css::bar_padding(viewport) }))
        .font(ui_font(cx)).bg(chrome.panel).border_b_1().border_color(chrome.line)
        .child(tools)
        .children(crate::winchrome::window_controls(shell, window, cx))
        .child(crate::winchrome::track_bounds(slot, |b, bounds| {
            b.topbar = Some(bounds);
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{TabFaceSpec, TabIndicator, tab_entry_visible, tab_face_spec, title, topbar_left_out};
    use crate::icons::Icon;
    use gpui::{Bounds, point, px, size};

    #[test]
    fn the_top_bar_leaves_out_the_least_needed_buttons_until_the_row_fits() {
        let optional = [32.0, 32.0, 60.0, 32.0, 32.0, 28.0];
        assert_eq!(topbar_left_out(500.0, 500.0, &optional), (0, false));
        assert_eq!(topbar_left_out(500.0, 499.0, &optional), (1, false));
        assert_eq!(topbar_left_out(500.0, 468.0, &optional), (1, false));
        assert_eq!(topbar_left_out(500.0, 467.0, &optional), (2, false));
        assert_eq!(topbar_left_out(500.0, 376.0, &optional), (3, false));
        assert_eq!(topbar_left_out(500.0, 344.0, &optional), (4, false));
        assert_eq!(topbar_left_out(500.0, 284.0, &optional), (6, false));
        assert_eq!(topbar_left_out(500.0, 283.0, &optional), (6, true));
        // Back and forward are not shown: the next button goes in their place.
        let no_history = [32.0, 32.0, 0.0, 32.0, 32.0, 28.0];
        assert_eq!(topbar_left_out(500.0, 430.0, &no_history), (4, false));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_narrow_window_keeps_its_own_buttons_and_leaves_out_the_theme_button_first() {
        let mut settings = crate::settings::current();
        settings.show_history_buttons = true;
        settings.show_source_button = true;
        crate::settings::set(settings);
        let mut cx = gpui::TestAppContext::single();
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let path = std::env::temp_dir().join(format!("marklore-topbar-width-test-{}.cfg", std::process::id()));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(None, Default::default(), style, "test", 18, path, window, cx)
        });
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.new_note(w, cx)));
        let mut shown_at = |width: f32| {
            vcx.simulate_resize(size(px(width), px(600.0)));
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
            let bar = super::shot_topbar_bounds();
            let own = vcx.update(|_, cx| shell.read(cx).win_chrome.bounds.borrow().clone());
            let settings = bar.settings.expect("the settings button is always there");
            assert!(settings.right() <= px(width), "{width}: {settings:?}");
            crate::winchrome::check_no_overlap(&own, width).unwrap();
            (bar.theme.is_some(), bar.open.is_some())
        };
        assert_eq!(shown_at(1200.0), (true, true));
        assert!(!shown_at(480.0).0);
        assert_eq!(shown_at(1200.0), (true, true));
    }

    #[test]
    fn narrow_icon_tabs_keep_dirty_and_draft_over_cap_indicators() {
        let folder = Some(Icon::Folder);
        assert_eq!(
            tab_face_spec(folder, "Guide", false, false, 32.),
            TabFaceSpec { icon: folder, indicator: TabIndicator::None, text: None }
        );
        assert_eq!(
            tab_face_spec(folder, "Guide", true, false, 32.),
            TabFaceSpec { icon: folder, indicator: TabIndicator::Dirty, text: None }
        );
        assert_eq!(
            tab_face_spec(folder, "Guide", true, true, 32.),
            TabFaceSpec { icon: folder, indicator: TabIndicator::DraftOverCap, text: None }
        );
        assert_eq!(
            tab_face_spec(folder, "Guide", true, false, 120.),
            TabFaceSpec { icon: folder, indicator: TabIndicator::None, text: Some("● Guide".into()) }
        );
        assert_eq!(
            tab_face_spec(folder, "Guide", true, true, 120.),
            TabFaceSpec { icon: folder, indicator: TabIndicator::DraftOverCap, text: Some("Guide".into()) }
        );
        assert_eq!(
            tab_face_spec(None, "note.md", true, false, 32.),
            TabFaceSpec { icon: None, indicator: TabIndicator::None, text: Some("●n".into()) }
        );
        assert_eq!(
            tab_face_spec(None, "note.md", true, true, 32.),
            TabFaceSpec { icon: None, indicator: TabIndicator::DraftOverCap, text: Some("n".into()) }
        );
    }

    #[test]
    fn labels_follow_electrons_content_box_thresholds() {
        assert_eq!(title("🍃.field.MD", true, 85.), "● 🍃.field.MD");
        assert_eq!(title("🍃.field.MD", true, 84.), "● 🍃.field");
        assert_eq!(title("alpha.beta", false, 33.), "alpha.beta");
        assert_eq!(title("🍃.field.MD", true, 32.), "●🍃");
        assert_eq!(title("  中.md", false, 26.), "中");
    }

    #[test]
    fn tab_entry_culling_respects_viewport_scroll_and_overscan() {
        let vp = Bounds::new(point(px(100.0), px(0.0)), size(px(400.0), px(32.0)));
        let overscan = px(180.0);
        // Unlaid-out view or item stays visible.
        assert!(tab_entry_visible(None, vp, px(0.0), overscan));
        assert!(tab_entry_visible(
            Some(Bounds::new(point(px(2000.0), px(0.0)), size(px(100.0), px(32.0)))),
            Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(32.0))),
            px(0.0),
            overscan,
        ));
        // Inside viewport.
        assert!(tab_entry_visible(
            Some(Bounds::new(point(px(200.0), px(0.0)), size(px(120.0), px(32.0)))),
            vp,
            px(0.0),
            overscan,
        ));
        // Within overscan right of viewport (vp.right = 500, +180 = 680).
        assert!(tab_entry_visible(
            Some(Bounds::new(point(px(620.0), px(0.0)), size(px(120.0), px(32.0)))),
            vp,
            px(0.0),
            overscan,
        ));
        // Far right past overscan.
        assert!(!tab_entry_visible(
            Some(Bounds::new(point(px(700.0), px(0.0)), size(px(120.0), px(32.0)))),
            vp,
            px(0.0),
            overscan,
        ));
        // Scrolling right by 400 (scroll_x = -400) brings x=700 into 300..420 (visible!).
        assert!(tab_entry_visible(
            Some(Bounds::new(point(px(700.0), px(0.0)), size(px(120.0), px(32.0)))),
            vp,
            px(-400.0),
            overscan,
        ));
        // Far left item at x=100..220 scrolled by -500 sits at -400..-280 (past 100 - 180 = -80).
        assert!(!tab_entry_visible(
            Some(Bounds::new(point(px(100.0), px(0.0)), size(px(120.0), px(32.0)))),
            vp,
            px(-500.0),
            overscan,
        ));
    }
}
