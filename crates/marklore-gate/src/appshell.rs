//! The app shell, as Electron's File menu and start page have it
//! (`desktop/main.mjs` menu and `pickFiles` / `pickFolder` / `saveAs`,
//! `desktop/recent.mjs`, `commands` and `showRecent` in `src/app.js`,
//! `syncName` in `src/library.js`):
//!
//! - `Ctrl+O` opens notes (several at once), `Ctrl+Shift+O` a folder as the
//!   library, `Ctrl+N` a new untitled note in Edit, `Ctrl+Shift+S` Save As.
//! - The start page, shown when no note is open: the three actions and the
//!   notes opened lately (at most 12 kept, 8 shown; `marklore-gate.recent`
//!   next to the exe, as Electron keeps `recent.json` beside its session).
//! - A note saved with a new leading heading is renamed after it.
//!
//! Native dialogs come from GPUI (`prompt_for_paths`, `prompt_for_new_path`).
//! A scripted run never shows one: `dialog-answer` gives the next answer.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, Context, Entity, Focusable, KeyBinding, MouseButton, Pixels, WeakEntity, Window, actions, div, px};
#[cfg(feature = "shot")]
use gpui::canvas;
#[cfg(not(windows))]
use gpui::PathPromptOptions;
use marklore_core::backlinks::same_path;
use marklore_core::i18n::{lookup_en, t, tf};
use marklore_core::treeops::{self, CaseTwins};

use crate::editor::{Editor, OpenDisposition, OpenTarget};
use crate::icons::{self, Icon};
use crate::session::MAX_TABS;
use crate::shell::{AfterClose, Shell};
use crate::tabs::{Tab, TabId};
use crate::textblock::TextStyle;
use crate::shell_style::{radius, start as css};

/// Which full-window (L3) modal is currently on top, in `Shell::render` priority order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TopModal {
    QuitPrompt,
    ShowcasePrompt,
    CloseConfirm,
    TreeDialog,
    Settings,
    GroupDialog,
    MultiExport,
    PeekModal,
    Editor(crate::editor::EditorL3Modal),
}

/// Captured before a modal or native picker, carried until the last one closes.
#[derive(Default)]
pub(crate) struct SaveAsFocus {
    tab: Option<TabId>,
    focused: Option<gpui::WeakFocusHandle>,
    title: Option<gpui::EntityId>,
}

impl SaveAsFocus {
    pub(crate) fn from_focus(
        shell: &Shell,
        focused: Option<gpui::FocusHandle>,
        window: &Window,
        cx: &App,
    ) -> Self {
        let tab = shell.active_tab().map(|t| t.id);
        let title = shell.editor().and_then(|ed| {
            ed.read(cx)
                .title_edit()
                .filter(|f| {
                    let fh = gpui::Focusable::focus_handle(f.input().read(cx), cx);
                    focused.as_ref() == Some(&fh) || f.input().read(cx).is_focused(window)
                })
                .map(|f| f.input().entity_id())
        });
        Self {
            tab,
            focused: focused.map(|f| f.downgrade()),
            title,
        }
    }

    pub(crate) fn capture_window(shell: &Shell, window: &Window, cx: &App) -> Self {
        Self::from_focus(shell, window.focused(cx), window, cx)
    }

    pub(crate) fn capture(shell: &Shell, id: gpui::EntityId, window: &Window, cx: &App) -> Self {
        if shell.editor().is_some_and(|ed| ed.entity_id() == id) {
            Self::capture_window(shell, window, cx)
        } else {
            Self::default()
        }
    }

    pub(crate) fn restore(&self, shell: &mut Shell, id: gpui::EntityId, window: &mut Window, cx: &mut Context<Shell>) {
        let left_at = self.focused.as_ref().and_then(|h| h.upgrade());
        if shell.can_return_focus_to(id, &[left_at.as_ref()], window, cx).is_none() {
            return;
        }
        if let Some(handle) = shell.valid_saved_focus(self, window, cx) {
            window.focus(&handle, cx);
        } else {
            shell.restore_focus(window, cx);
        }
    }
}

impl Shell {
    /// Returns the active editor `id` when focus may safely be returned to it:
    /// no shell modal or toolbar form is open, and focus is either absent, on
    /// the shell root, or still at one of `allowed`.
    pub(crate) fn can_return_focus_to(
        &self,
        id: gpui::EntityId,
        allowed: &[Option<&gpui::FocusHandle>],
        window: &Window,
        cx: &App,
    ) -> Option<Entity<Editor>> {
        let ed = self.editor().filter(|ed| ed.entity_id() == id)?;
        if self.blocks_shell_keys(cx) || !self.accepting_input() || ed.read(cx).toolbar.form.is_some() {
            return None;
        }
        if window.focused(cx).is_some_and(|now| {
            now != self.focus && !allowed.iter().any(|h| *h == Some(&now))
        }) {
            return None;
        }
        Some(ed.clone())
    }

    /// Whether focus may return to an index page or its open title field after
    /// an index rename finishes, fails, or is undone.
    pub(crate) fn can_return_index_rename_focus(
        &self,
        id: gpui::EntityId,
        window: &Window,
        cx: &App,
    ) -> bool {
        let Some(ed) = self.editor().filter(|ed| ed.entity_id() == id) else {
            return false;
        };
        let (ed_focus, field_focus) = {
            let e = ed.read(cx);
            let field = e
                .title_edit()
                .map(|te| gpui::Focusable::focus_handle(te.input().read(cx), cx));
            (e.focus.clone(), field)
        };
        self.can_return_focus_to(id, &[Some(&ed_focus), field_focus.as_ref()], window, cx)
            .is_some()
    }

    /// Whether closing the tab holding `ed` must wait for an in-flight write
    /// or a title rename that is waiting or queued.
    pub(crate) fn tab_write_busy(&self, ed: &Entity<Editor>, cx: &App) -> bool {
        self.tree_queue.has_write_of(ed.entity_id())
            || matches!(
                ed.read(cx).unfinished_index_title(),
                Some(
                    crate::indexview::UnfinishedTitle::Renaming
                        | crate::indexview::UnfinishedTitle::WillRename
                )
            )
    }
}

/// Where the wish to open something comes from: it decides the place of a new tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Opener {
    /// The tree, the search, the AI marks, a drop, the system: at the end.
    Elsewhere,
    /// Something in this tab: after it, in its group.
    Tab(TabId),
    /// The request that has just opened this tab: after it.
    After(TabId),
}

/// Anything that can change the destination while an open waits for the disk.
#[derive(PartialEq)]
pub(crate) struct OpenSnapshot {
    front: Option<TabId>,
    tabs: Vec<(TabId, PathBuf, bool)>,
    roots: crate::settings::LibraryRoots,
    other_formats: bool,
    open_in_current_tab: bool,
    replaceable: bool,
}

/// Disk-dependent parts of opening a page. History prepares them before
/// returning to the window, including the check for an already open alias.
pub(crate) struct OpenPage {
    path: PathBuf,
    anchor: Option<String>,
    generated: bool,
    via_index: bool,
    prepared: Option<(Option<TabId>, Option<String>)>,
}

impl OpenPage {
    fn resolve(target: OpenTarget) -> Result<Self, String> {
        let (path, anchor, generated, via_index) = match target {
            OpenTarget::Note { path, anchor } => (path, anchor, false, false),
            OpenTarget::Folder(path) => {
                let path = path.canonicalize().unwrap_or(path);
                if let Some(index) = treeops::find_index_file(&path) {
                    (index.canonicalize().unwrap_or(index), None, false, true)
                } else if path.is_dir() {
                    (path, None, true, false)
                } else {
                    return Err(t("该文件夹已不存在").into());
                }
            }
        };
        if !generated {
            crate::diffview::check_open(&path)?;
        }
        Ok(Self { path, anchor, generated, via_index, prepared: None })
    }

    fn matches(&self, path: &Path, generated: bool) -> bool {
        self.generated == generated && (same_path(path, &self.path) || path.canonicalize().is_ok_and(|p| p == self.path))
    }

    fn read(&self, root: Option<&Path>) -> Result<String, String> {
        match root {
            Some(root) => crate::diffview::read_library_file(root, &self.path),
            None => crate::diffview::read_standalone_file(&self.path),
        }
    }

    pub(crate) fn prepare(
        target: OpenTarget,
        snapshot: &OpenSnapshot,
    ) -> Result<Self, String> {
        let mut page = Self::resolve(target)?;
        let existing = snapshot.tabs.iter().find(|(_, path, generated)| page.matches(path, *generated)).map(|t| t.0);
        let text = (existing.is_none() && !page.generated).then(|| page.read(snapshot.roots.root_for(&page.path))).transpose()?;
        page.prepared = Some((existing, text));
        Ok(page)
    }
}

actions!(
    app_shell,
    [
        OpenFile,
        OpenFolder,
        NewNote,
        NewTab,
        SaveAs,
        RefreshDisk,
        StartPageUp,
        StartPageDown,
        StartHome,
        StartEnd,
    ]
);

pub fn bind_keys(cx: &mut App) {
    crate::aimarks::bind_keys(cx);
    crate::tree::bind_keys(cx);
    let start_ctx = Some("StartPage");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-o", OpenFile, None),
        KeyBinding::new("ctrl-shift-o", OpenFolder, None),
        KeyBinding::new("ctrl-n", NewNote, None),
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-shift-s", SaveAs, None),
        KeyBinding::new("ctrl-r", RefreshDisk, None),
        KeyBinding::new("pageup", StartPageUp, start_ctx),
        KeyBinding::new("pagedown", StartPageDown, start_ctx),
        KeyBinding::new("home", StartHome, start_ctx),
        KeyBinding::new("end", StartEnd, start_ctx),
    ]);
}

/// The name an unsaved new note shows (Electron's `t("未命名.md")`).
pub const UNTITLED: &str = "未命名.md"; // i18n-key
/// Electron keeps 12 recent notes and shows 8 on the start page.
pub const RECENT_LIMIT: usize = 12;
pub const RECENT_SHOWN: usize = 8;
const RECENT_HEADER: &str = "marklore-gate recent 1";

static SCRIPTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The answers a script gives the next dialogs (None: cancelled).
    static ANSWERS: RefCell<VecDeque<Option<Vec<PathBuf>>>> = const { RefCell::new(VecDeque::new()) };
}

#[cfg(feature = "shot")]
thread_local! {
    static RECENT_BOUNDS: RefCell<Vec<Bounds<Pixels>>> = const { RefCell::new(Vec::new()) };
}

#[cfg(feature = "shot")]
fn record_recent_bounds(i: usize, b: Bounds<Pixels>) {
    RECENT_BOUNDS.with(|slots| {
        let mut slots = slots.borrow_mut();
        if slots.len() <= i {
            slots.resize(i + 1, Bounds::default());
        }
        slots[i] = b;
    });
}

#[cfg(feature = "shot")]
pub(crate) fn recent_item_bounds(ix: usize) -> Option<Bounds<Pixels>> {
    RECENT_BOUNDS.with(|slots| slots.borrow().get(ix).copied().filter(|b| b.size.width > px(0.0)))
}

/// Called once at start: a scripted run shows no dialog and keeps no
/// recent list from earlier runs.
pub fn set_scripted(on: bool) {
    SCRIPTED.store(on, Ordering::Relaxed);
}

pub(crate) fn scripted() -> bool {
    SCRIPTED.load(Ordering::Relaxed)
}

#[cfg(feature = "shot")]
pub(crate) fn is_scripted() -> bool {
    scripted()
}

pub fn recent_path() -> PathBuf {
    crate::desktop::data_path("marklore-gate.recent")
}

/// A path as the user wrote it: without the verbatim prefix that canonical paths
/// carry on Windows. A volume without a drive letter keeps it: the path has no
/// other form.
pub fn plain_path(p: &Path) -> PathBuf {
    let plain = marklore_core::paths::strip_verbatim_path(p);
    if absolute(&plain) { plain.into_owned() } else { p.to_path_buf() }
}

/// Where a note that was never saved lives until Save As: a folder that
/// does not exist, so that nothing on disk is ever taken for it.
pub(crate) fn untitled_path_named(n: usize, title: &str) -> PathBuf {
    let name = if title.trim().is_empty() { t(UNTITLED) } else { title };
    std::env::temp_dir().join(format!("marklore-untitled-{}-{n}", std::process::id())).join(name)
}

fn untitled_path(n: usize) -> PathBuf {
    untitled_path_named(n, t(UNTITLED))
}

/// The name a note without a file goes by: that of `path`, which a restored draft
/// keeps from its lost note, or, for a note never saved, the default name in the
/// language shown, whichever language `path` was made in.
pub(crate) fn untitled_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if name.trim().is_empty() || name == UNTITLED || lookup_en(UNTITLED).is_some_and(|en| name == en) {
        t(UNTITLED).to_string()
    } else {
        name.into_owned()
    }
}

/// A Windows path from the root (`D:\`, `\\server`), as Electron's
/// `path.isAbsolute` takes it, on any host.
fn absolute(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let b = s.as_bytes();
    matches!(b.first(), Some(b'\\' | b'/')) || (b.len() > 2 && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
}

/// Notes opened lately, newest first (Electron's `recent.mjs`): only notes
/// opened on purpose (a file picked, the start page, a search result, Save
/// As, the note given at start), not the session's tabs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recent {
    pub entries: Vec<PathBuf>,
}

/// All windows share one file. Await the preceding write off the UI thread.
#[derive(Default)]
struct RecentWrites(Option<gpui::Task<()>>);
impl gpui::Global for RecentWrites {}

/// The write of the recent list still under way, which quitting waits for.
pub(crate) fn take_recent_write(cx: &mut App) -> Option<gpui::Task<()>> {
    cx.default_global::<RecentWrites>().0.take()
}

impl Recent {
    fn same(a: &Path, b: &Path) -> bool {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    }

    pub fn add(&mut self, p: &Path) {
        let p = plain_path(p);
        self.entries.retain(|e| !Self::same(e, &p));
        self.entries.insert(0, p);
        self.entries.truncate(RECENT_LIMIT);
    }

    /// Notes renamed or moved in Marklore keep their place, under the new
    /// path (`[[old, new]]` of notes or folders). Returns whether it changed.
    pub fn rename(&mut self, moves: &[(PathBuf, PathBuf)], twins: &CaseTwins) -> bool {
        let moves: Vec<(String, String)> = moves
            .iter()
            .map(|(a, b)| (plain_path(a).to_string_lossy().into_owned(), plain_path(b).to_string_lossy().into_owned()))
            .collect();
        let mut next: Vec<PathBuf> = Vec::new();
        for p in &self.entries {
            let moved = PathBuf::from(twins.moved_path(&p.to_string_lossy(), &moves));
            if !next.iter().any(|e| Self::same(e, &moved)) {
                next.push(moved);
            }
        }
        let changed = next != self.entries;
        self.entries = next;
        changed
    }

    /// Notes (or folders of them) gone to the Recycle Bin, `twins` beside them.
    pub fn remove_under(&mut self, gone: &Path, twins: &CaseTwins) -> bool {
        let gone = plain_path(gone).to_string_lossy().into_owned();
        let before = self.entries.len();
        self.entries.retain(|p| !twins.under(&p.to_string_lossy(), &gone));
        self.entries.len() != before
    }

    /// Vanished notes are dropped for good. Returns whether any were.
    pub fn retain_present(&mut self, exists: impl Fn(&Path) -> bool) -> bool {
        let before = self.entries.len();
        self.entries.retain(|p| exists(p));
        self.entries.len() != before
    }

    pub fn encode(&self) -> String {
        let mut out = format!("{RECENT_HEADER}\n");
        for p in &self.entries {
            out.push_str(&p.to_string_lossy());
            out.push('\n');
        }
        out
    }

    /// Absolute paths only; a damaged file is an empty list.
    pub fn decode(text: &str) -> Recent {
        let mut lines = text.lines();
        if lines.next().map(|l| l.trim_start_matches('\u{feff}')) != Some(RECENT_HEADER) {
            return Recent::default();
        }
        let mut r = Recent::default();
        for l in lines {
            // Lists saved by earlier versions hold notes on a network share as `\\?\UNC\…`.
            let p = plain_path(Path::new(l.trim_end_matches('\r')));
            if absolute(&p) && !r.entries.iter().any(|e| Self::same(e, &p)) {
                r.entries.push(p);
            }
        }
        r.entries.truncate(RECENT_LIMIT);
        r
    }

    pub fn load(path: &Path) -> Recent {
        std::fs::read_to_string(path).map(|t| Recent::decode(&t)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        crate::settings::write_atomic(path, self.encode().as_bytes())
    }
}

/// Where Save As writes, from the path the dialog gave.
#[derive(Debug, PartialEq)]
pub enum SaveAsTarget {
    /// The note's own file: an ordinary save.
    Same,
    Other(PathBuf),
}

/// Text and title of the question before Save As replaces a file, in the language of the app.
#[cfg(any(windows, test))]
pub(crate) fn save_overwrite_prompt(file_name: &str) -> (String, String) {
    (tf!("“{file_name}”已存在。\n要替换它吗？", file_name => file_name), t("确认另存为").into())
}

fn take_native_save_overwrite(path: &Path) -> Option<marklore_core::treeops::FileIdentity> {
    #[cfg(windows)]
    {
        gpui_fast_windows::take_save_dialog_overwrite(path).map(|info| {
            marklore_core::treeops::FileIdentity {
                volume_or_dev: info.volume,
                file_id: info.file_id,
                size: info.size,
                modified: info.modified,
                born: None,
            }
        })
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Electron's `saveAs` rules: a name without an extension the library
/// opens gets `.md` (the dialog's Markdown filter); a file open in another
/// tab is refused, as two tabs on one file would overwrite each other.
pub fn save_as_target(chosen: &Path, current: Option<&Path>, others: &[PathBuf]) -> Result<SaveAsTarget, String> {
    let name = chosen.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if name.trim().is_empty() {
        return Err(t("名称不能为空").into());
    }
    let target = match treeops::openable_extension(&name) {
        Some(_) => chosen.to_path_buf(),
        None => chosen.with_file_name(format!("{name}.md")),
    };
    if current.is_some_and(|c| same_path(c, &target)) {
        return Ok(SaveAsTarget::Same);
    }
    if others.iter().any(|o| same_path(o, &target)) {
        return Err(t("目标已在其他标签页打开，请切换到该标签页保存，或选择其他文件名。").into());
    }
    Ok(SaveAsTarget::Other(target))
}

impl Shell {
    /// A dialog, a note's or the library's own (settings, a confirmation,
    /// a tree prompt) is open: the shell's keys wait.
    pub(crate) fn blocks_shell_keys(&self, cx: &App) -> bool {
        self.has_l3_modal(cx) || self.tree_dialog.is_some()
    }

    /// Switches to tab `ix` unless a dialog or name prompt blocks shell actions.
    pub(crate) fn select_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) {
            return;
        }
        self.activate(ix, window, cx);
    }

    pub(crate) fn dismiss_shell_menus(&mut self, cx: &mut Context<Self>) {
        self.tree_menu = None;
        self.tab_ext.menu = None;
        self.hide_tab_preview(None, cx);
    }

    /// Ends any in-progress tree, tab, split, library-width, or editor drag without committing.
    pub(crate) fn cancel_active_drags_for_modal(&mut self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.tree.as_ref().is_some_and(|t| t.is_dragging()) {
            if let Some(w) = window.as_deref_mut() {
                self.tree_drag_end(None, w, cx);
            } else if let Some(tree) = self.tree.as_mut() {
                let _ = tree.end_drag(cx);
                self.set_tree_drag_fast(false, cx);
            }
        }
        if let Some(w) = window.as_deref_mut() {
            let _ = self.finish_tab_drag(false, w, cx);
        } else if self.tab_ext.drag.borrow_mut().take().is_some() {
            self.tab_ext.pressed_tab.set(None);
            self.set_tab_drag_fast(false, cx);
        }
        if self.split_drag.resizing {
            self.split_drag.resizing = false;
            self.split_drag.captured_anchor = None;
            self.split_drag.live_split = None;
            if let Some(ed) = self.split_drag.drag_editor.take() {
                let clear_live = !self.is_window_resizing() && !self.is_library_resizing();
                crate::editsplit::set_split_drag_lists_fast(&ed, false, clear_live, cx);
            }
        }
        if self.is_library_resizing() {
            self.cancel_library_resize(cx);
        }
        if let Some(ed) = self.editor().cloned() {
            ed.update(cx, |e, cx| {
                e.stop_drag();
                e.cancel_index_drag(cx);
                e.stop_source_scrolling(cx);
            });
        }
    }

    pub(crate) fn handle_shell_mouse_move(
        &mut self,
        ev: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::tabs::TabStripView>> {
        let split_or_lib = self.split_drag.resizing || self.is_library_resizing();
        let tab_drag = self.tab_ext.drag.borrow().is_some();
        if self.has_l3_modal(cx) {
            if split_or_lib || tab_drag {
                self.cancel_active_drags_for_modal(Some(window), cx);
            }
            return None;
        }
        let left_down = ev.pressed_button == Some(MouseButton::Left);
        if split_or_lib {
            self.update_split_drag(ev.position.x, left_down, window, cx);
            self.update_library_resize(ev.position.x, left_down, cx);
        }
        tab_drag.then(|| self.tab_ext.strip_view.clone())
    }

    pub(crate) fn handle_shell_mouse_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_l3_modal(cx) {
            self.cancel_active_drags_for_modal(Some(window), cx);
            return;
        }
        let _ = self.finish_split_drag(window, cx);
        self.finish_library_resize(cx);
        let _ = self.finish_tab_drag(true, window, cx);
    }

    /// Runs once right before a Shell-owned L3 modal becomes visible: captures return
    /// focus (if no modal is already open), clears stale batch-close runs when requested,
    /// closes menus/previews, cancels drags, and leaves the active note's editing state once.
    pub(crate) fn before_shell_modal_open(
        &mut self,
        clear_batch_close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_l3_modal(cx) {
            self.capture_modal_return_focus(window, cx);
        }
        if clear_batch_close {
            self.tab_ext.pending_batch_close.clear();
        }
        self.dismiss_shell_menus(cx);
        self.cancel_active_drags_for_modal(Some(window), cx);
        if let Some(ed) = self.editor().cloned() {
            ed.update(cx, |e, cx| e.leave_tab(window, cx));
        }
    }

    /// Tells a single loaded note the window's current `shell_modal_open` flag.
    pub(crate) fn sync_note_shell_modal(&self, ed: &Entity<Editor>, cx: &mut Context<Self>) {
        let open = self.has_shell_modal(cx);
        if ed.read(cx).shell_modal_open() != open {
            ed.update(cx, |e, cx| e.sync_shell_modal(open, cx));
        }
    }

    /// Runs after `NotePeek` opens its own grant/external-link dialog so `Shell`
    /// captures return focus, cancels drags/menus, leaves the active note, and syncs state.
    pub(crate) fn on_peek_modal_opened(
        &mut self,
        prev: Option<gpui::FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.note_peek().read(cx).has_modal() {
            return;
        }
        let saved = SaveAsFocus::from_focus(self, prev, window, cx);
        self.set_modal_return_focus_if_empty(saved);
        self.tab_ext.pending_batch_close.clear();
        self.dismiss_shell_menus(cx);
        self.cancel_active_drags_for_modal(Some(window), cx);
        if let Some(ed) = self.editor().cloned() {
            ed.update(cx, |e, cx| e.leave_tab(window, cx));
        }
        self.sync_shell_modal_open(cx);
        self.focus_top_l3_modal(window, cx);
        cx.notify();
    }

    /// Computes `shell_modal_open` from the window's modal state and pushes it to every loaded note.
    pub(crate) fn sync_shell_modal_open(&mut self, cx: &mut Context<Self>) {
        let open = self.has_shell_modal(cx);
        if open {
            self.cancel_active_drags_for_modal(None, cx);
        }
        let editors: Vec<Entity<Editor>> = self.tabs.iter().filter_map(|t| t.editor().cloned()).collect();
        for ed in editors {
            if ed.read(cx).shell_modal_open() != open {
                ed.update(cx, |e, cx| e.sync_shell_modal(open, cx));
            }
        }
    }

    /// Checks that the saved control still belongs to the active tab or a visible dock.
    /// Both modal restoration and Save As use this check.
    pub(crate) fn valid_saved_focus(
        &self,
        saved: &SaveAsFocus,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::FocusHandle> {
        let same_tab = saved.tab == self.active_tab().map(|t| t.id);
        if saved.title.is_some() {
            if !same_tab {
                return None;
            }
            let ed = self.editor()?;
            let field = ed.read(cx).title_edit()?;
            if !field.renaming() && saved.title == Some(field.input().entity_id()) {
                return Some(gpui::Focusable::focus_handle(field.input().read(cx), cx));
            }
            return None;
        }
        let handle = saved.focused.as_ref()?.upgrade()?;
        if handle == self.focus {
            return None;
        }
        // The tree can open and close a question before its first frame.
        if self.tree.as_ref().is_some_and(|t| t.focus == handle) {
            return self.sidebar_visible.then_some(handle);
        }
        if window.focused(cx).as_ref() != Some(&handle) && !handle.is_rendered(window) {
            return None;
        }
        if self.sidebar_visible && self.search.as_ref().is_some_and(|s| {
            s.list_focus == handle || gpui::Focusable::focus_handle(s.input.read(cx), cx) == handle
        }) {
            return Some(handle);
        }
        if self.outline_visible && self.outline_view.read(cx).has_focus_handle(&handle) {
            return Some(handle);
        }
        if !same_tab {
            return None;
        }
        if self.is_showing_start() && self.start_contents.read(cx).focus_handle() == handle {
            return Some(handle);
        }
        if let Some(ed) = self.editor() {
            let e = ed.read(cx);
            if e.focus == handle && !e.modes.is_source() {
                return Some(handle);
            }
            if e.modes.source_focus.as_ref() == Some(&handle)
                && e.modes.source.is_some()
                && (e.modes.is_source() || e.is_split_shown())
            {
                return Some(handle);
            }
            if e.find.as_ref().is_some_and(|f| {
                gpui::Focusable::focus_handle(e.find_input.read(cx), cx) == handle
                    || (f.replace_open && gpui::Focusable::focus_handle(f.replace_input.read(cx), cx) == handle)
            }) {
                return Some(handle);
            }
            if e.toolbar_form_owns_focus(&handle, cx) {
                return Some(handle);
            }
        }
        None
    }

    /// Gives keyboard focus to the topmost open L3 modal, returning whether one existed.
    pub(crate) fn focus_top_l3_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(top) = self.top_l3_modal(cx) else {
            return false;
        };
        match top {
            TopModal::QuitPrompt | TopModal::ShowcasePrompt | TopModal::CloseConfirm => {
                let fh = self.dialog_focus.handle.clone();
                window.focus(&fh, cx);
                true
            }
            TopModal::TreeDialog => {
                let fh = match &self.tree_dialog {
                    Some(crate::treedialogs::TreeDialog::PickFolder {
                        kb_focus: crate::treedialogs::PickFolderFocus::Input,
                        ..
                    }) => self.tree_input.read(cx).focus_handle(cx),
                    _ => self.tree_dialog_focus.handle.clone(),
                };
                window.focus(&fh, cx);
                true
            }
            TopModal::Settings => {
                let fh = self.settings_focus_handle();
                window.focus(&fh, cx);
                true
            }
            TopModal::GroupDialog => {
                let fh = self.tab_ext.group_dialog.as_ref().and_then(|d| {
                    if d.kb_focus == crate::tabbar_ext::GroupDialogFocus::Input {
                        self.tab_ext
                            .group_input
                            .as_ref()
                            .map(|inp| inp.read(cx).focus_handle(cx))
                            .or_else(|| Some(d.focus.handle.clone()))
                    } else {
                        Some(d.focus.handle.clone())
                    }
                });
                if let Some(fh) = fh {
                    window.focus(&fh, cx);
                    true
                } else {
                    false
                }
            }
            TopModal::MultiExport => {
                if let Some(fh) = self.multi_export_focus_handle(cx) {
                    window.focus(&fh, cx);
                    true
                } else {
                    false
                }
            }
            TopModal::PeekModal => {
                let fh = self.note_peek().read(cx).modal_focus_handle().clone();
                window.focus(&fh, cx);
                true
            }
            TopModal::Editor(_) => self
                .editor()
                .cloned()
                .is_some_and(|ed| ed.update(cx, |e, cx| e.focus_own_l3_modal(window, cx))),
        }
    }

    /// Restores keyboard focus after a Shell-owned L3 modal closes: topmost remaining modal,
    /// active tree name prompt, validated saved pre-modal control, or active note.
    pub(crate) fn restore_after_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_top_l3_modal(window, cx) {
            return;
        }
        if matches!(self.tree_dialog, Some(crate::treedialogs::TreeDialog::NamePrompt { .. })) {
            let fh = self.tree_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            return;
        }
        let saved = self.take_modal_return_focus();
        if let Some(fh) = saved.as_ref().and_then(|s| self.valid_saved_focus(s, window, cx)) {
            window.focus(&fh, cx);
            self.capture_focus_origin(window, cx);
        } else {
            self.restore_focus(window, cx);
        }
    }

    /// Syncs `shell_modal_open` across all loaded notes and restores focus appropriately.
    pub(crate) fn finish_shell_modal_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_shell_modal_open(cx);
        self.restore_after_modal(window, cx);
    }

    pub(crate) fn recent_add(&mut self, p: &Path, cx: &mut App) {
        if self.tabs.iter().any(|t| t.untitled && t.path == p) {
            return;
        }
        self.recent.add(p);
        self.save_recent(cx);
    }

    pub(crate) fn recent_moved(&mut self, moves: &[(PathBuf, PathBuf)], twins: &CaseTwins, cx: &mut App) {
        if self.recent.rename(moves, twins) {
            self.save_recent(cx);
        }
    }

    pub(crate) fn recent_trashed(&mut self, gone: &Path, twins: &CaseTwins, cx: &mut App) {
        if self.recent.remove_under(gone, twins) {
            self.save_recent(cx);
        }
    }

    /// Whether a tab of a note that `goes` to the Recycle Bin has unsaved
    /// changes, said in a toast: such a note does not go there.
    pub(crate) fn changes_keep_from_trash(&mut self, goes: impl Fn(&Path) -> bool, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.tabs.iter().find(|tab| tab.has_changes(cx) && goes(&tab.path)) else { return false };
        let tab_name = tab.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.show_toast(tf!("{tab_name} 有未保存的修改，请先保存或关闭", tab_name => tab_name), false, cx);
        true
    }

    /// `target` went to the Recycle Bin, `twins` beside it: its tabs close,
    /// except one changed while it was moved, whose text is nowhere else. The
    /// keys stay where they are unless that place closes too.
    pub(crate) fn close_trashed_tabs(
        &mut self,
        target: &Path,
        twins: &CaseTwins,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note_peek().clone().update(cx, |pk, cx| pk.on_path_deleted(target, twins, cx));
        let target_str = target.to_string_lossy();
        let gone = |tab: &&crate::tabs::Tab| {
            !tab.is_start() && twins.under(&tab.path.to_string_lossy(), &target_str)
        };
        let ids: Vec<_> = self.tabs.iter().rev().filter(gone).map(|tab| tab.id).collect();
        let held = window.focused(cx).filter(|field| {
            let closes = self.tabs.iter().any(|tab| {
                tab.focus.contains_focused(window, cx)
                    || ids.contains(&tab.id)
                        && tab.editor().is_some_and(|ed| {
                            let ed = ed.read(cx);
                            ed.focus.contains_focused(window, cx)
                                || crate::breadcrumb::note_focus_handles(ed, cx).contains(field)
                        })
            });
            !closes
                && *field != self.focus
                && *field != self.split_drag.divider_focus
                && self.tab_ext.menu.as_ref().is_none_or(|menu| menu.focus != *field)
        });
        if let Some(tree) = self.tree.as_mut().filter(|tree| held.as_ref() == Some(&tree.focus)) {
            tree.keep_selected_in_view();
        }
        for id in ids {
            // Closing the last note takes the start page with it.
            let Some(ix) = self.index_of_tab(id) else { continue };
            if let Some(ed) = self.tabs[ix].editor().cloned() {
                ed.update(cx, |ed, cx| if ed.can_save() { ed.commit_edits_quiet(cx) });
            }
            let tab = &self.tabs[ix];
            if tab.has_changes(cx) {
                let file_name = crate::tabbar_ext::tab_display_name(tab);
                self.show_toast(tf!("保留当前内容：{file_name} 已不在磁盘上", file_name => file_name), false, cx);
            } else {
                self.remove_beside(ix, held.as_ref(), window, cx);
            }
        }
        let kept: Vec<_> = self.tabs.iter().filter_map(|tab| tab.nav_target(cx)).collect();
        self.nav_history.remove_where(|note| {
            note.path().is_some_and(|path| twins.under(&path.to_string_lossy(), &target_str)) && !kept.contains(note)
        });
        self.follow_disk(cx);
    }

    pub(crate) fn refresh_jump_list(&mut self) {
        if let Err(e) = self.desktop.refresh_jump_list(&self.recent.entries) {
            crate::log(&format!("jump list not updated: {e}"));
        }
    }

    pub(crate) fn apply_language(
        &mut self,
        pref: crate::settings::Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use marklore_core::i18n::{set_lang, t};
        set_lang(pref.resolve());
        crate::menu_bar::install(cx);
        self.sync_window_title(window);
        self.settings_search
            .update(cx, |input, cx| input.set_placeholder(t("搜索设置"), cx));
        self.tree_input
            .update(cx, |input, cx| input.set_placeholder(t("输入名称"), cx));
        if let Some(group_input) = &self.tab_ext.group_input {
            group_input.update(cx, |input, cx| input.set_placeholder(t("输入分组名称"), cx));
        }
        if let Some(panel) = self.settings_panel.as_mut() {
            panel.open_select = None;
        }
        if let Some(search) = &self.search {
            search
                .input
                .update(cx, |input, cx| input.set_placeholder(t("搜索笔记…"), cx));
        }
        self.refresh_jump_list();
        for tab in &self.tabs {
            if let Some(ed) = tab.editor() {
                ed.update(cx, |ed, cx| ed.refresh_language(cx));
            }
        }
        self.outline_view.update(cx, |_, cx| cx.notify());
        self.start_contents.update(cx, |_, cx| cx.notify());
        cx.notify();
        cx.refresh_windows();
    }

    fn save_recent(&mut self, cx: &mut App) {
        // A test run must not write over the list of the app installed on the same computer.
        if !cfg!(test) {
            let recent = self.recent.clone();
            let previous = take_recent_write(cx);
            let write = cx.background_executor().spawn(async move {
                if let Some(previous) = previous {
                    previous.await;
                }
                if let Err(e) = recent.save(&recent_path()) {
                    crate::log(&format!("recent list not written: {e}"));
                }
            });
            cx.default_global::<RecentWrites>().0 = Some(write);
        }
        self.refresh_jump_list();
    }

    fn saved_tab_path(&self, ix: usize, cx: &App) -> Option<&Path> {
        let tab = self.tabs.get(ix)?;
        (tab.is_note_tab()
            && !tab.untitled
            && !tab.is_generated_folder(cx)
            && !tab.path.as_os_str().is_empty())
        .then_some(tab.path.as_path())
    }

    /// What Save As of the tab `ix` asks: where the picker opens and the name it proposes.
    pub(crate) fn save_as_request(&self, ix: usize, cx: &App) -> crate::pickers::SaveDialogRequest {
        let tab = &self.tabs[ix];
        let name = if tab.untitled { untitled_name(&tab.path) } else { tab.path.file_name().unwrap_or_default().to_string_lossy().into_owned() };
        let target_note = self.saved_tab_path(ix, cx);
        let active_note = self.active.and_then(|active_ix| self.saved_tab_path(active_ix, cx));
        let first_root = self.tree.as_ref().and_then(|t| t.roots.paths().next());
        crate::pickers::save_as_request(target_note, active_note, first_root, name)
    }

    /// Asks for files or a folder, then `then` with what was picked (None:
    /// cancelled). A scripted run takes the next `dialog-answer` instead.
    fn ask_open(
        &mut self,
        req: crate::pickers::OpenDialogRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Shell, Option<Vec<PathBuf>>, &mut Window, &mut Context<Shell>) + 'static,
    ) {
        if scripted() {
            #[cfg(feature = "shot")]
            crate::pickers::record_open(&req);
            let answer = ANSWERS.with(|a| a.borrow_mut().pop_front()).flatten();
            return then(self, answer, window, cx);
        }
        #[cfg(windows)]
        {
            let owner = crate::open_dialog::active_window();
            cx.spawn_in(window, async move |this, cx| {
                let answer = match cx
                    .background_executor()
                    .spawn(async move { crate::open_dialog::choose_open(owner, req) })
                    .await
                {
                    Ok(res) => res,
                    Err(e) => {
                        crate::log(&format!("open dialog failed: {e}"));
                        None
                    }
                };
                let _ = this.update_in(cx, |s, w, cx| then(s, answer, w, cx));
            })
            .detach();
        }
        #[cfg(not(windows))]
        {
            let options = PathPromptOptions {
                files: !req.directories,
                directories: req.directories,
                multiple: req.multiple,
                prompt: req.title.map(Into::into),
            };
            let rx = cx.prompt_for_paths(options);
            cx.spawn_in(window, async move |this, cx| {
                let answer = rx.await.ok().and_then(|r| r.ok()).flatten();
                let _ = this.update_in(cx, |s, w, cx| then(s, answer, w, cx));
            })
            .detach();
        }
    }

    fn ask_new_path(
        &mut self,
        req: crate::pickers::SaveDialogRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(
            &mut Shell,
            Option<PathBuf>,
            Option<marklore_core::treeops::FileIdentity>,
            &mut Window,
            &mut Context<Shell>,
        ) + 'static,
    ) {
        if scripted() {
            #[cfg(feature = "shot")]
            crate::pickers::record_save(&req);
            let answer = ANSWERS.with(|a| a.borrow_mut().pop_front()).flatten().and_then(|v| v.into_iter().next());
            if !(cfg!(feature = "shot") && answer.as_deref() == Some(Path::new("__native__"))) {
                return then(self, answer, None, window, cx);
            }
        }
        let folder = req.start_folder.unwrap_or_default();
        let name = req.suggested_name;
        let rx = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let answer = rx.await.ok().and_then(|r| r.ok()).flatten();
            let overwrite = answer.as_deref().and_then(take_native_save_overwrite);
            let _ = this.update_in(cx, |s, w, cx| then(s, answer, overwrite, w, cx));
        })
        .detach();
    }

    /// `Ctrl+O`: notes picked in the system's dialog, each in its tab.
    pub(crate) fn open_files_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_files_dialog_with(OpenDisposition::Default, window, cx);
    }

    pub(crate) fn open_files_dialog_with(&mut self, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) {
            return;
        }
        let req = crate::pickers::open_files_request(crate::settings::current().other_formats);
        self.ask_open(req, window, cx, move |s, picked, w, cx| {
            if let Some(paths) = picked {
                s.open_paths_inner(paths, disposition, w, cx);
            }
            s.restore_focus(w, cx);
        });
    }

    /// Opens each note (an open one is shown again, its unsaved edits kept);
    /// files of other kinds are named in one message.
    pub(crate) fn open_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_paths_inner(paths, OpenDisposition::Default, window, cx);
    }

    pub(crate) fn open_paths_inner(&mut self, paths: Vec<PathBuf>, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        let opener = match self.active_tab() {
            Some(tab) if tab.is_start() => Opener::Tab(tab.id),
            _ => Opener::Elsewhere,
        };
        let failed = self.open_each(paths.into_iter().take(MAX_TABS).collect(), disposition, opener, window, cx);
        if !failed.is_empty() {
            self.show_toast(failed.join(t("；")), false, cx);
        }
        cx.notify();
    }

    /// The first of `paths` as asked, each other one in its own tab. Returns
    /// what stood in the way.
    pub(crate) fn open_each(
        &mut self,
        paths: Vec<PathBuf>,
        mut disposition: OpenDisposition,
        mut opener: Opener,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<String> {
        let mut failed = Vec::new();
        for path in paths {
            let opened = validate_open_path(&path).and_then(|()| {
                let path = path.canonicalize().unwrap_or(path);
                self.open_target(OpenPage::resolve(OpenTarget::note(&path))?, disposition, opener, window, cx).map(|tab| (path, tab))
            });
            match opened {
                Ok((path, tab)) => {
                    self.recent_add(&path, cx);
                    if let Some(tab) = tab {
                        disposition = OpenDisposition::NewTab;
                        if opener != Opener::Elsewhere {
                            opener = Opener::After(tab);
                        }
                    }
                }
                Err(e) => failed.push(e),
            }
        }
        failed
    }

    /// The one way to open a note or a folder's page. An open one is shown
    /// again, its unsaved edits kept. The tab it is in now; None when nothing
    /// came to the front or into the strip.
    pub(crate) fn open_target(
        &mut self,
        mut page: OpenPage,
        disposition: OpenDisposition,
        mut opener: Opener,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<TabId>, String> {
        if self.pending.is_some() {
            return Ok(None);
        }
        let start = self.start_giving_way(opener);
        if page.via_index && start.is_none() {
            opener = Opener::Elsewhere;
        }
        let (open, text) = page.prepared.take().unwrap_or_else(|| {
            let tab = self.tabs.iter().find(|tab| tab.is_note_tab() && page.matches(&tab.path, tab.is_generated_folder(cx)));
            (tab.map(|tab| tab.id), None)
        });
        let anchor = page.anchor.take();
        if let Some(id) = open {
            if page.via_index {
                self.recent_add(&page.path, cx);
            }
            if start.is_some() && disposition == OpenDisposition::NewTab {
                return Ok(None);
            }
            let left = self.editor().map(|ed| ed.entity_id());
            if let Some(start) = start {
                self.drop_start_tab(start);
            }
            if let Some(ix) = self.index_of_tab(id) {
                self.activate(ix, window, cx);
            }
            let shown = self.index_of_tab(id).and_then(|ix| self.tabs[ix].editor().cloned());
            if let (Some(anchor), Some(ed)) = (anchor, shown) {
                if left == Some(ed.entity_id()) {
                    ed.update(cx, |ed, cx| ed.scroll_to_heading(&anchor, window, cx));
                } else {
                    ed.update(cx, |ed, cx| ed.scroll_to_heading_internal(&anchor, false, window, cx));
                    self.nav_history.update(self.nav_entry(Some(anchor), cx));
                }
            }
            return Ok(Some(id));
        }
        let gives_way = self.giving_way(disposition, opener, window, cx);
        self.check_tab_limit(gives_way)?;
        let tab = if page.generated {
            self.make_generated_folder_tab(page.path, cx).0
        } else {
            let root = self.library_root_for(&page.path).map(Path::to_owned);
            let text = match text {
                Some(text) => text,
                None => page.read(root.as_deref())?,
            };
            let ed = self.make_editor(page.path.clone(), text, root, cx);
            if page.via_index {
                self.recent_add(&page.path, cx);
            }
            self.make_editor_tab(page.path, ed, false, cx)
        };
        if let (Some(anchor), Some(ed)) = (&anchor, tab.editor()) {
            ed.update(cx, |ed, _| ed.queue_pending_anchor(anchor.clone()));
        }
        let id = self.place_tab(tab, gives_way, opener, window, cx);
        if anchor.is_some() && self.active_tab().is_some_and(|tab| tab.id == id) {
            self.nav_history.update(self.nav_entry(anchor, cx));
            window.refresh();
        }
        Ok(Some(id))
    }

    /// `open_target`; what stands in the way is told, the keys in the note in front.
    pub(crate) fn open_or_tell(
        &mut self,
        target: OpenTarget,
        disposition: OpenDisposition,
        opener: Opener,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_page(OpenPage::resolve(target), disposition, opener, window, cx);
    }

    fn show_page(
        &mut self, page: Result<OpenPage, String>, disposition: OpenDisposition, opener: Opener,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        if let Err(e) = page.and_then(|page| self.open_target(page, disposition, opener, window, cx)) {
            self.show_toast(e, false, cx);
            self.restore_focus(window, cx);
            cx.notify();
        }
    }

    /// A heading in a preview belongs to the note on the card, even if another
    /// tab is in front. Use the open buffer before resolving any aliases.
    fn open_preview_note(
        &mut self, path: PathBuf, anchor: Option<String>, disposition: OpenDisposition,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        let opener = self.front_opener();
        if let Some(tab) = self.tabs.iter().find(|t| t.editor().is_some() && same_path(&t.path, &path)) {
            let page = OpenPage {
                path, anchor, generated: tab.is_generated_folder(cx), via_index: false,
                prepared: Some((Some(tab.id), None)),
            };
            return self.show_page(Ok(page), disposition, opener, window, cx);
        }
        let snapshot = self.open_snapshot(cx);
        let read = cx.background_executor().spawn(async move {
            let target = OpenTarget::Note { path: path.canonicalize().unwrap_or(path), anchor };
            (OpenPage::prepare(target, &snapshot), snapshot)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (page, snapshot) = read.await;
            let _ = this.update_in(cx, |shell, w, cx| {
                if shell.open_snapshot(cx) == snapshot {
                    shell.show_page(page, disposition, opener, w, cx);
                }
            });
        }).detach();
    }

    /// A link followed: its note as the disk spells it.
    pub(crate) fn follow_link(
        &mut self,
        target: OpenTarget,
        disposition: OpenDisposition,
        opener: Opener,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match target {
            OpenTarget::Note { path, anchor } => OpenTarget::Note { path: path.canonicalize().unwrap_or(path), anchor },
            folder => folder,
        };
        self.open_or_tell(target, disposition, opener, window, cx);
    }

    /// What is asked for in the tab in front.
    pub(crate) fn front_opener(&self) -> Opener {
        self.active_tab().map_or(Opener::Elsewhere, |tab| Opener::Tab(tab.id))
    }

    /// Room for one more note, once the tab giving way is gone.
    fn check_tab_limit(&self, gives_way: Option<usize>) -> Result<(), String> {
        let freed = gives_way.is_some_and(|ix| self.tabs[ix].is_countable());
        if self.note_tab_count() - usize::from(freed) < MAX_TABS {
            return Ok(());
        }
        Err(t("最多同时打开 100 个标签页，请先关闭一些笔记。").into())
    }

    /// The start page in front, when what is opened from it takes its place
    /// (or goes behind it).
    fn start_giving_way(&self, opener: Opener) -> Option<usize> {
        let ix = self.active.filter(|&ix| self.tabs.get(ix).is_some_and(Tab::is_start))?;
        let from_start = match opener {
            Opener::Elsewhere => false,
            Opener::Tab(id) => self.tabs[ix].id == id,
            Opener::After(_) => true,
        };
        from_start.then_some(ix)
    }

    /// The tab in front, when what is opened takes its place: the start page
    /// for what is opened from it and, where notes open in the current tab, any
    /// that closing would ask nothing about and no file work still needs. Text
    /// still in a field is taken over first, as closing does.
    fn giving_way(&mut self, disposition: OpenDisposition, opener: Opener, window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        if disposition == OpenDisposition::NewTab {
            return None;
        }
        let start = self.start_giving_way(opener);
        if start.is_some() || !crate::settings::with_current(|s| s.open_in_current_tab) {
            return start;
        }
        let front = self.active_tab()?.id;
        if let Some(ed) = self.editor().cloned() {
            ed.update(cx, |ed, cx| ed.commit_before_leaving(window, cx));
        }
        self.index_of_tab(front).filter(|&ix| self.replaceable(ix, cx))
    }

    fn replaceable(&self, ix: usize, cx: &App) -> bool {
        !self.tabs[ix].has_changes(cx) && !self.file_work_needs(ix, cx)
    }

    pub(crate) fn open_snapshot(&self, cx: &App) -> OpenSnapshot {
        let (other_formats, open_in_current_tab) = crate::settings::with_current(|s| (s.other_formats, s.open_in_current_tab));
        OpenSnapshot {
            front: self.active_tab().map(|t| t.id),
            tabs: self.tabs.iter().filter(|t| t.is_note_tab())
                .map(|t| (t.id, t.path.clone(), t.is_generated_folder(cx))).collect(),
            roots: self.tree.as_ref().map(|t| t.roots.clone()).unwrap_or_default(),
            other_formats,
            open_in_current_tab,
            replaceable: open_in_current_tab && self.active.is_some_and(|ix| self.replaceable(ix, cx)
                && self.tabs[ix].editor().is_none_or(|ed| !ed.read(cx).has_active_input(cx))),
        }
    }

    /// Whether the tab at `ix` holds what a file does not: a write or an import
    /// under way comes back to it, or its note is gone or changed on the disk.
    fn file_work_needs(&self, ix: usize, cx: &App) -> bool {
        self.has_pending_save_close() || self.tabs[ix].editor().is_some_and(|ed| {
            self.tree_queue.needs_editor(ed.entity_id()) || ed.read(cx).img_insert.busy || self.disk.differs(ed.entity_id())
        })
    }

    /// Puts a new tab to the front, in the place of the one giving way or into
    /// the strip; behind the start page that keeps its tab.
    fn place_tab(&mut self, tab: Tab, gives_way: Option<usize>, opener: Opener, window: &mut Window, cx: &mut Context<Self>) -> TabId {
        let id = tab.id;
        let behind = gives_way.is_none() && self.start_giving_way(opener).is_some();
        let ix = match (gives_way, opener) {
            (Some(ix), _) => {
                self.replace_tab(ix, tab, window, cx);
                ix
            }
            (None, Opener::After(prev)) => self.insert_tab_after(prev, tab),
            (None, Opener::Tab(prev)) if behind => self.insert_tab_after(prev, tab),
            (None, Opener::Tab(prev)) => {
                crate::tabgroups::insert_derived_tab(&mut self.tabs, &self.tab_groups, tab, Some(prev), &mut self.active)
            }
            (None, Opener::Elsewhere) => {
                crate::tabgroups::insert_derived_tab(&mut self.tabs, &self.tab_groups, tab, None, &mut self.active)
            }
        };
        if gives_way.is_none() {
            self.follow_disk(cx);
        }
        if behind {
            self.schedule_session_save(cx);
            cx.notify();
        } else {
            self.activate(ix, window, cx);
        }
        id
    }

    /// Closes the tab at `ix`, the one in front, and puts `tab` into its place
    /// and group. The history keeps the note and where it was read.
    fn replace_tab(&mut self, ix: usize, mut tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_proposal_review(window, cx);
        if let Some(entry) = self.nav_entry(None, cx) {
            let note = entry.target.clone();
            self.nav_history.update(Some(entry));
            if matches!(note, crate::history::NavTarget::Untitled(_)) {
                self.nav_history.remove(&note);
            }
        }
        self.clear_closing_tab(ix, window, cx);
        tab.group_id = self.tabs[ix].group_id.clone();
        let closed = std::mem::replace(&mut self.tabs[ix], tab);
        self.active = None;
        self.forget_closed_tab(closed, cx);
    }

    /// `tab` right after `prev`, or after the end of its group.
    fn insert_tab_after(&mut self, prev: TabId, tab: Tab) -> usize {
        let after = self.index_of_tab(prev).map(|ix| match self.tabs[ix].group_id.as_deref() {
            Some(group) => self.tabs.iter().rposition(|t| t.group_id.as_deref() == Some(group)).unwrap_or(ix),
            None => ix,
        });
        let at = after.map_or(self.tabs.len(), |ix| ix + 1);
        self.tabs.insert(at, tab);
        if let Some(active) = self.active.as_mut().filter(|active| at <= **active) {
            *active += 1;
        }
        at
    }

    /// `Ctrl+Shift+O`: add the picked folder to the library.
    pub(crate) fn open_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) {
            return;
        }
        let req = crate::pickers::open_folder_request(
            self.active.and_then(|ix| self.saved_tab_path(ix, cx)),
        );
        self.ask_open(req, window, cx, |s, picked, w, cx| {
            if let Some(folder) = picked.and_then(|v| v.into_iter().next()) {
                if let Err(e) = s.open_library(folder, w, cx) {
                    s.show_toast(e, false, cx);
                }
            }
            s.restore_focus(w, cx);
        });
    }

    /// Add a folder without changing the open notes or the other roots.
    pub(crate) fn open_library(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned();
        if !folder.is_dir() {
            return Err(tf!("“{name}”不是文件夹", name => name));
        }
        let root = folder.canonicalize().map_err(|e| tf!("“{name}”：{e}", name => name, e => e))?;
        let tree = self.tree.get_or_insert_with(|| crate::tree::Tree::new(Default::default(), cx));
        if !tree.roots.add(root.clone()) {
            return Ok(());
        }
        // Older versions kept the permission of a library that was removed.
        crate::ai_settings::close_library(&root);
        self.library_membership_changed(cx);
        if self.is_showing_start() {
            window.focus(&self.focus, cx);
        }
        cx.notify();
        Ok(())
    }

    pub(crate) fn move_library_root(&mut self, path: &Path, step: isize, cx: &mut Context<Self>) {
        if let Some(tree) = &mut self.tree && tree.roots.move_by(path, step) {
            tree.order_changed();
            self.save_library_roots(cx);
            self.schedule_session_save(cx);
            crate::ai_settings::sync_access(self, cx);
            cx.notify();
        }
    }

    pub(crate) fn remove_library_root(&mut self, path: &Path, cx: &mut Context<Self>) {
        if let Some(tree) = &mut self.tree && tree.roots.remove(path) {
            // Saved with the changed list of libraries just below.
            crate::ai_settings::close_library(path);
            self.library_membership_changed(cx);
        }
    }

    /// The body text size was changed in `from`: the other notes and their
    /// source views take it over, as after a change in Settings. The preview
    /// card is independent of the body size.
    pub(crate) fn follow_body_size(&mut self, from: &Entity<Editor>, cx: &mut Context<Self>) {
        let (body_size, size) = {
            let ed = from.read(cx);
            (ed.body_size, ed.style.size)
        };
        self.update_note_style(cx, |style, _| style.size = size);
        for ed in self.tabs.iter().filter_map(|tab| tab.editor()) {
            ed.update(cx, |ed, cx| ed.take_body_size(body_size, cx));
        }
        cx.notify();
    }

    fn library_membership_changed(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.as_mut() else { return; };
        let path = self.active.and_then(|i| self.tabs.get(i))
            .filter(|t| t.is_note_tab() && !t.untitled).map(|t| t.path.as_path());
        if !tree.follow_outside(path, cx) {
            tree.refresh_all(cx);
        }
        if let Some(path) = path { tree.reveal(path, cx); }
        self.save_library_roots(cx);
        self.sync_library_services(cx);
        cx.notify();
    }

    /// `+` / `Ctrl+T`: open or switch to the singleton Start tab (no-op when 0 tabs).
    pub(crate) fn open_start_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) || self.tabs.is_empty() {
            return;
        }
        if let Some(ix) = self.start_tab_index() {
            self.activate(ix, window, cx);
            return;
        }
        self.tabs.push(crate::tabs::Tab {
            id: crate::tabs::TabId::next(),
            path: PathBuf::new(),
            body: crate::tabs::TabBody::Start,
            dirty: false,
            untitled: false,
            index_heading: None,
            index_heading_rev: None,
            group_id: None,
            focus: cx.focus_handle(),
            _observer: None,
        });
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    /// `Ctrl+N`: an untitled note in a new tab, in Edit with the caret in it
    /// (Electron's `commands.new` and `editNewNote`). Empty, it is no
    /// unsaved change; saving it asks where (Save As).
    pub(crate) fn new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_note_with(OpenDisposition::Default, window, cx);
    }

    pub(crate) fn new_note_with(&mut self, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) {
            return;
        }
        let opener = self.front_opener();
        let gives_way = self.start_giving_way(opener).filter(|_| disposition == OpenDisposition::Default);
        if let Err(e) = self.check_tab_limit(gives_way) {
            self.show_toast(e, false, cx);
            return;
        }
        self.untitled_seq += 1;
        let path = untitled_path(self.untitled_seq);
        let cfg = crate::settings::current();
        let initial_text = if cfg.new_note_properties {
            marklore_core::ctxanchor::template_note(
                &cfg.property_template,
                "",
                crate::ctxprops::current_now(),
            )
        } else {
            String::new()
        };
        let editor = self.make_editor(path.clone(), initial_text, None, cx);
        let tab = self.make_editor_tab(path, editor.clone(), true, cx);
        editor.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, window, cx));
        self.place_tab(tab, gives_way, opener, window, cx);
    }

    /// `Ctrl+S` (every frame of the note: Edit, Read, Source): the note
    /// saved through the serialized tree-write queue, then renamed when its
    /// leading heading changed; an untitled note asks where to go.
    pub(crate) fn save_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) {
            return;
        }
        let Some(ix) = self.active else { return };
        if self.tabs[ix].is_generated_folder(cx) {
            self.show_toast(t("自动生成的目录为只读视图"), false, cx);
            return;
        }
        let Some(ed) = self.tabs[ix].editor() else { return };
        if self.tabs[ix].untitled {
            return self.save_as_dialog(ix, None, window, cx);
        }
        let rename_heading = !ed.read(cx).is_diff();
        let ed_id = ed.entity_id();
        self.enqueue_save_editor(
            ed_id,
            rename_heading,
            crate::treedialogs::SaveAfter::None,
            window,
            cx,
        );
    }

    pub(crate) fn finish_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.request_window_close(window, cx) {
            self.finish_window_close(window, cx);
        } else if !self.asks_to_close_window() {
            self.cancel_save_close(true);
        }
    }

    pub(crate) fn abort_save_close(
        &mut self,
        clear_modal: bool,
        closing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if clear_modal {
            self.dialog_focus.close();
            self.sync_shell_modal_open(cx);
        }
        if closing {
            self.cancel_save_close(true);
            self.restore_after_modal(window, cx);
        }
        if clear_modal || closing {
            cx.notify();
        }
    }

    /// `Ctrl+Shift+S` (and saving an untitled note): asks where, then
    /// writes there; the tab then holds that file. `after`: a tab or the
    /// window closing once it is saved.
    pub(crate) fn save_as_dialog(&mut self, ix: usize, after: Option<AfterClose>, window: &mut Window, cx: &mut Context<Self>) {
        if after.is_none() && self.blocks_shell_keys(cx) {
            return;
        }
        let Some(tab) = self.tabs.get(ix) else {
            self.abort_save_close(false, after.is_some(), window, cx);
            return;
        };
        if tab.is_generated_folder(cx) {
            self.abort_save_close(false, after.is_some(), window, cx);
            self.show_toast(t("自动生成的目录为只读视图"), false, cx);
            return;
        }
        if tab.is_lazy()
            && let Err(e) = self.hydrate_tab(ix, window, cx)
        {
            self.abort_save_close(false, after.is_some(), window, cx);
            self.show_toast(e, false, cx);
            return;
        }
        let Some(tab) = self.tabs.get(ix) else {
            self.abort_save_close(false, after.is_some(), window, cx);
            return;
        };
        let Some(ed) = tab.editor() else {
            self.abort_save_close(false, after.is_some(), window, cx);
            return;
        };
        let id = ed.entity_id();
        if !self.tree_queue.begin_pick(id) {
            return self.abort_save_close(false, after.is_some(), window, cx);
        }
        let focus = SaveAsFocus::capture(self, id, window, cx);
        let req = self.save_as_request(ix, cx);
        if after.is_some() {
            self.set_save_close_active(true);
        }
        self.ask_new_path(req, window, cx, move |s, chosen, overwrite, w, cx| {
            s.tree_queue.end_pick(id);
            if after.is_some() {
                s.set_save_close_active(false);
            }
            let (Some(ix), Some(chosen)) = (s.index_of(id), chosen) else {
                s.cancel_save_close(after.is_some());
                return focus.restore(s, id, w, cx);
            };
            s.save_as_picked(ix, &chosen, overwrite, after, focus, w, cx);
            cx.notify();
        });
    }

    pub(crate) fn finish_save_as_other(
        &mut self,
        editor_id: gpui::EntityId,
        target: PathBuf,
        folder: PathBuf,
        root: Option<PathBuf>,
        text: String,
        wrote_disk: bool,
        saved_id: Option<marklore_core::treeops::FileIdentity>,
        after: Option<crate::shell::AfterClose>,
        cx: &mut Context<Self>,
    ) -> Option<(usize, bool)> {
        let cur_ix = self.index_of(editor_id)?;
        let ed = self.tabs[cur_ix].editor().cloned()?;
        let old_path = self.tabs[cur_ix].path.clone();
        let notify_created = |shell: &mut Self, target: &Path, folder: PathBuf, root: &Option<PathBuf>, text: &str, cx: &mut Context<Self>| {
            if let Some(lib) = shell
                .library_index
                .clone()
                .filter(|_| root.is_some() && crate::treedialogs::should_index_saved_file(target))
            {
                lib.update(cx, |l, cx| l.on_file_created(target, text, cx));
            }
            if let Some(tree) = shell.tree.as_mut() {
                tree.relist(Some(vec![folder]), cx);
            }
            shell.recent_add(target, cx);
        };
        if target != old_path && ed.read(cx).has_unfinished_index_title() {
            notify_created(self, &target, folder, &root, &text, cx);
            let name = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.show_toast(
                marklore_core::i18n::tf!("已另存副本“{}”；原页的标题尚未写入。", name),
                false,
                cx,
            );
            return Some((cur_ix, false));
        }
        let was_untitled = self.tabs[cur_ix].untitled;
        let was_shown = self.tabs[cur_ix].nav_target(cx);
        if matches!(after, Some(crate::shell::AfterClose::Window)) {
            self.clear_closing_draft(&old_path, was_untitled);
        }
        self.tabs[cur_ix].path = target.clone();
        self.tabs[cur_ix].untitled = false;
        self.tabs[cur_ix].invalidate_index_heading();
        ed.update(cx, |e, cx| {
            e.set_file_path_with_root(target.clone(), root.clone(), cx);
            if target != old_path {
                // A copy of an index page: the pages stay the index's own.
                e.undo.forget_index_effects();
                if let Some(ix) = &mut e.index_view {
                    ix.on_document_replaced();
                }
            }
            e.apply_save_result(&text, wrote_disk.then_some(saved_id.clone()), cx);
        });
        self.follow_new_target(cur_ix, was_shown, cx);
        self.tabs[cur_ix].sync_index_heading(cx);
        self.attach_missing_library_index(&ed, cx);
        self.disk.forget(editor_id);
        notify_created(self, &target, folder, &root, &text, cx);
        self.follow_active_tree(cx);
        if let Some(tree) = self.tree.as_mut() {
            tree.reveal(&target, cx);
        }
        self.follow_disk(cx);
        let draft_unchanged = ed.read(cx).is_all_in(&text);
        Some((cur_ix, draft_unchanged))
    }

    /// Header slot (Marklore title, action row, recent notes, and library label)
    /// rendered inside `StartContents`'s virtualized list.
    pub(crate) fn render_start_header(
        shell: WeakEntity<Shell>,
        shown: &[PathBuf],
        headings: &std::collections::HashMap<PathBuf, String>,
        library: bool,
        focused: Option<&crate::startcontents::StartFocus>,
        peek_row: impl Fn(&Path) -> Option<(crate::linkpreview::ContentsRow, bool)>,
    ) -> AnyElement {
        use crate::startcontents::{StartAction, StartFocus};
        let p = crate::theme::palette();
        let ui = crate::shell_style::ui_scale();
        let (md, sm, xs, lg) = (ui.md, ui.sm, ui.xs, ui.lg);
        let action = |id: &'static str,
                      target: StartAction,
                      icon: Icon,
                      label: &'static str,
                      keys: &'static str,
                      run: fn(&mut Shell, OpenDisposition, &mut Window, &mut Context<Shell>)| {
            let sh_click = shell.clone();
            let sh_aux = shell.clone();
            let is_focused = focused == Some(&StartFocus::Action(target));
            div()
                .id(id)
                .relative()
                .h(px(if library { ui.lib_action_h } else { ui.control_h }))
                .px(px(if library { css::LIB_ACTION_PAD_X } else { css::ROW_PAD_X }))
                .flex()
                .items_center()
                .gap(px(css::ROW_GAP))
                .rounded(px(radius::SM))
                .when(is_focused, |d| d.bg(p.hover))
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .active(move |s| s.bg(p.pressed))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |ev: &gpui::ClickEvent, w, cx| {
                    let disposition = OpenDisposition::of_click(ev);
                    let _ = sh_click.update(cx, |s, cx| {
                        s.start_contents.update(cx, |sc, cx| sc.clear_kb_focus(cx));
                        run(s, disposition, w, cx);
                    });
                })
                .on_aux_click(move |ev: &gpui::ClickEvent, w, cx| {
                    if ev.is_middle_click() {
                        cx.stop_propagation();
                        let _ = sh_aux.update(cx, |s, cx| {
                            s.start_contents.update(cx, |sc, cx| sc.clear_kb_focus(cx));
                            run(s, OpenDisposition::NewTab, w, cx);
                        });
                    }
                })
                .when(is_focused, |d| {
                    d.child(
                        crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Row),
                    )
                })
                .child(icons::icon(icon, icons::STANDARD_GLYPH, p.muted))
                .child(
                    div()
                        .when(!library, |d| d.flex_1())
                        .min_w_0()
                        .text_size(px(md.size))
                        .line_height(px(md.line_height))
                        .text_color(p.ink)
                        .child(label),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(xs.size))
                        .line_height(px(xs.line_height))
                        .text_color(p.muted)
                        .child(crate::keys::shortcut_label(keys).into_owned()),
                )
        };
        let actions = div()
            .flex()
            .flex_col()
            .when(library, |d| d.flex_row().flex_wrap())
            .gap(px(css::LIST_GAP))
            .child(action("start-open", StartAction::OpenFile, Icon::Open, t("打开文件"), "Ctrl+O", Shell::open_files_dialog_with))
            .child(action("start-folder", StartAction::OpenFolder, Icon::Folder, t("打开文件夹"), "Ctrl+Shift+O", |s, _, w, cx| {
                s.open_folder_dialog(w, cx)
            }))
            .child(action("start-new", StartAction::NewNote, Icon::Plus, t("新建笔记"), "Ctrl+N", Shell::new_note_with))
            .when(!library, |d| {
                d.child(action("start-showcase", StartAction::OpenShowcase, Icon::Notebook, t("打开示例库"), "", |s, _, w, cx| {
                    s.open_showcase(w, cx)
                }))
            });

        #[cfg(feature = "shot")]
        RECENT_BOUNDS.with(|slots| slots.borrow_mut().clear());
        let recent = (!shown.is_empty()).then(|| {
            let sh_clear = shell.clone();
            let clear_focused = focused == Some(&StartFocus::ClearRecent);
            let header = div()
                .h(px(ui.row_h))
                .px(px(css::ROW_PAD_X))
                .flex()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(xs.size))
                        .line_height(px(xs.line_height))
                        .font_weight(xs.weight_strong)
                        .text_color(p.muted)
                        .child(t("最近打开")),
                )
                .child(
                    div()
                        .id("recent-clear")
                        .relative()
                        .h(px(css::CLEAR_H))
                        .px(px(css::CLEAR_PAD_X))
                        .flex()
                        .items_center()
                        .rounded(px(radius::SM))
                        .text_size(px(xs.size))
                        .text_color(if clear_focused { p.ink } else { p.muted })
                        .when(clear_focused, |d| d.bg(p.hover))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover).text_color(p.ink))
                        .active(move |s| s.bg(p.pressed))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            let _ = sh_clear.update(cx, |s, cx| {
                                s.start_contents.update(cx, |sc, cx| sc.clear_kb_focus(cx));
                                s.clear_recent(cx);
                            });
                        })
                        .when(clear_focused, |d| d.child(crate::ctxmenu::menu_row_focus_ring()))
                        .child(t("清除记录")),
                );
            let rows = shown.iter().enumerate().map(|(i, path)| {
                let (name, folder) = recent_entry_display(path, headings.get(path).map(String::as_str));
                let full = path.to_string_lossy().into_owned();
                let sh_click = shell.clone();
                let sh_aux = shell.clone();
                let is_focused = focused == Some(&StartFocus::Recent(i));
                let (peek, peek_open) = peek_row(path).unzip();
                let peek_open = peek_open.unwrap_or(false);
                div()
                    .id(("recent-item", i))
                    .relative()
                    .h(px(ui.row_h))
                    .px(px(css::ROW_PAD_X))
                    .flex()
                    .items_center()
                    .gap(px(css::ROW_GAP))
                    .rounded(px(radius::SM))
                    .when(is_focused || peek_open, |d| d.bg(p.hover))
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .active(move |s| s.bg(p.pressed))
                    .when(!peek_open, |d| d.tooltip(crate::tooltip::Tooltip::text(full)))
                    .when_some(peek, |d, row| row.follow(d))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |ev: &gpui::ClickEvent, w, cx| {
                        let disposition = OpenDisposition::of_click(ev);
                        let _ = sh_click.update(cx, |s, cx| {
                            s.start_contents.update(cx, |sc, cx| sc.clear_kb_focus(cx));
                            s.open_recent_with(i, disposition, w, cx);
                        });
                    })
                    .on_aux_click(move |ev: &gpui::ClickEvent, w, cx| {
                        if ev.is_middle_click() {
                            cx.stop_propagation();
                            let _ = sh_aux.update(cx, |s, cx| {
                                s.start_contents.update(cx, |sc, cx| sc.clear_kb_focus(cx));
                                s.open_recent_with(i, OpenDisposition::NewTab, w, cx);
                            });
                        }
                    })
                    .when(is_focused, |d| {
                        d.child(
                            crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Row),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink(1.0)
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(sm.size))
                            .line_height(px(sm.line_height))
                            .text_color(p.ink)
                            .child(name),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(xs.size))
                            .line_height(px(xs.line_height))
                            .text_color(p.muted)
                            .child(folder),
                    )
                    .when(cfg!(feature = "shot"), |d| {
                        #[cfg(feature = "shot")]
                        {
                            d.child(
                                canvas(
                                    |_, _, _| (),
                                    move |b, _, _, _| record_recent_bounds(i, b),
                                )
                                .absolute()
                                .inset_0(),
                            )
                        }
                        #[cfg(not(feature = "shot"))]
                        d
                    })
            });
            div().flex().flex_col().gap(px(css::LIST_GAP)).child(header).children(rows)
        });

        div()
            .w(px(if library { css::LIB_WIDTH } else { css::WIDTH }))
            .max_w_full()
            .px(px(css::SIDE))
            .pt(px(if library { css::LIB_TOP } else { css::TOP }))
            .when(!library, |d| d.pb(px(css::SECTION_GAP)))
            .flex()
            .flex_col()
            .gap(px(css::SECTION_GAP))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(css::BRAND_SUBTITLE_GAP))
                    .child(
                        div()
                            .px(px(css::ROW_PAD_X))
                            .flex()
                            .items_center()
                            .gap(px(css::BRAND_GAP))
                            .child(icons::brand_logo(ui.control_h))
                            .child(
                                div()
                                    .text_size(px(ui.brand_title_size))
                                    .line_height(px(ui.brand_title_lh))
                                    .font_weight(lg.weight_strong)
                                    .text_color(p.ink)
                                    .child("Marklore"),
                            ),
                    )
                    .when(!library, |d| {
                        d.child(
                            div()
                                .px(px(css::ROW_PAD_X))
                                .text_size(px(md.size))
                                .line_height(px(md.line_height))
                                .text_color(p.muted)
                                .child(t("打开一篇笔记，或选择一个文件夹。")),
                        )
                    }),
            )
            .child(actions)
            .children(recent)
            .when(library, |d| {
                d.child(
                    div()
                        .px(px(css::ROW_PAD_X))
                        .pb(px(css::CONTENTS_HEAD_GAP))
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.muted)
                        .child(t("笔记库")),
                )
            })
            .into_any_element()
    }

    /// The start page (Electron's `#home`): open a note, a folder or a new
    /// note, and the notes opened lately. Notes gone from the disk leave the
    /// list for good as it is shown.
    pub(crate) fn start_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.recent.retain_present(Path::is_file) {
            self.save_recent(cx);
        }
        let roots = self.roots();
        let library = !roots.is_empty();
        let shown: Vec<PathBuf> = self
            .recent
            .entries
            .iter()
            .take(if library { css::LIB_RECENT } else { RECENT_SHOWN })
            .cloned()
            .collect();
        let shell = cx.weak_entity();
        let peek = self.note_peek().clone();
        self.start_contents.update(cx, |s, cx| {
            s.sync_page(roots, shown, shell, cx);
            s.watch_peek(&peek, cx);
        });
        self.start_contents.clone().into_any_element()
    }

    pub(crate) fn open_recent_with(&mut self, i: usize, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.recent.entries.get(i).cloned() else { return };
        if !p.is_file() {
            self.recent.retain_present(Path::is_file);
            self.save_recent(cx);
            self.show_toast(t("该文件已不存在"), false, cx);
            return cx.notify();
        }
        self.open_paths_inner(vec![p], disposition, window, cx);
    }

    pub(crate) fn make_generated_folder_tab(
        &self,
        folder: PathBuf,
        cx: &mut Context<Self>,
    ) -> (crate::tabs::Tab, gpui::Entity<crate::editor::Editor>) {
        let lib_root = self.tree_root_for(&folder).map(Path::to_owned);
        let title = folder
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| crate::ai_settings::plain(&folder));
        let ed = self.make_editor(folder.clone(), format!("# {title}\n"), lib_root, cx);
        ed.update(cx, |e, cx| e.enable_generated_index(folder.clone(), cx));
        let tab = self.make_editor_tab(folder, ed.clone(), false, cx);
        (tab, ed)
    }

    pub(crate) fn open_folder_page(&mut self, folder: PathBuf, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        self.open_or_tell(OpenTarget::Folder(folder), disposition, self.front_opener(), window, cx);
    }

    /// A page of the start page's contents: a note opens; a folder opens its
    /// index page, else opens the read-only generated index view.
    pub(crate) fn open_start_entry(&mut self, open: crate::startcontents::Open, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        use crate::startcontents::Open;
        let note = match open {
            Open::Note(p) => p,
            Open::Folder(folder) => {
                self.open_folder_page(folder, disposition, window, cx);
                return;
            }
        };
        if !note.is_file() {
            self.show_toast(t("该文件已不存在"), false, cx);
            return cx.notify();
        }
        self.open_paths_inner(vec![note], disposition, window, cx);
    }

    pub(crate) fn clear_recent(&mut self, cx: &mut Context<Self>) {
        self.recent.entries.clear();
        self.save_recent(cx);
        cx.notify();
    }
}

/// The name of a recent note and the folder it stands in. An index page goes by
/// its `heading`, or its folder's name while that is not known.
fn recent_entry_display(path: &Path, heading: Option<&str>) -> (String, String) {
    if let Some(name) = marklore_core::library::index_page_name(path, heading) {
        let folder = path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return (name, folder);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let folder = path
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    (name, folder)
}

pub(crate) fn validate_open_path(path: &Path) -> Result<(), String> {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    if treeops::openable_extension(&name).is_none() {
        return Err(tf!("{name}：不支持的文件类型", name => name));
    }
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(_) => Err(tf!("{name}：不是普通文件", name => name)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(tf!("{name}：文件不存在", name => name)),
        Err(e) => Err(tf!("{name}：{e}", name => name, e => e)),
    }
}

/// The `+` after the tabs (Electron's `#new`, "新建标签页 Ctrl+T").
pub(crate) fn new_note_button(shell: WeakEntity<Shell>, bounds_slot: Rc<Cell<Option<Bounds<Pixels>>>>) -> AnyElement {
    let p = crate::theme::palette();
    let button = icons::standard_icon_box("new-note", Icon::Plus, p.muted)
        .relative()
        .cursor_pointer()
        .tooltip(crate::tooltip::Tooltip::text(t("新建标签页 Ctrl+T")))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            let _ = shell.update(cx, |s, cx| s.open_start_tab(window, cx));
        })
        .child(crate::floating::record_bounds(bounds_slot, None));
    crate::motion::button_tint(button, "new-note", p.hover, p.pressed).into_any_element()
}

/// The shell's keys on its root (both layouts). `Ctrl+S` is taken on the
/// way down to the note, so that a save can rename the note after it and an
/// untitled note can ask where to go.
pub(crate) fn shell_actions<E: InteractiveElement>(d: E, cx: &mut Context<Shell>) -> E {
    d.on_action(cx.listener(|s, _: &OpenFile, w, cx| s.open_files_dialog(w, cx)))
        .on_action(cx.listener(|s, _: &crate::aimarks::CreateMark, w, cx| s.new_ai_mark(w, cx)))
        .on_action(cx.listener(|s, _: &OpenFolder, w, cx| s.open_folder_dialog(w, cx)))
        .on_action(cx.listener(|s, _: &NewNote, w, cx| s.new_note(w, cx)))
        .on_action(cx.listener(|s, _: &NewTab, w, cx| s.open_start_tab(w, cx)))
        .on_action(cx.listener(|s, _: &SaveAs, w, cx| {
            if let Some(ix) = s.active {
                s.save_as_dialog(ix, None, w, cx);
            }
        }))
        .on_action(cx.listener(|s, _: &RefreshDisk, w, cx| s.refresh_active_disk(w, cx)))
        .capture_action(cx.listener(|s, _: &crate::editor::Save, w, cx| {
            if s.active.is_some() {
                cx.stop_propagation();
                s.save_active(w, cx);
            }
        }))
        .on_key_down(cx.listener(|s, ev: &gpui::KeyDownEvent, w, cx| {
            if s.is_showing_start()
                && !s.blocks_shell_keys(cx)
                && s.focus.is_focused(w)
                && s.start_contents.update(cx, |sc, cx| sc.handle_key_event(ev, w, cx))
            {
                cx.stop_propagation();
            }
        }))
}

/// Script steps (`script.rs`): `dialog-answer <path>[|<path>…]|cancel` (the
/// next dialog's answer), `app-state`, `recent-state`, `recent-open <n>`,
/// `recent-clear`, `recent-load`, `new-note`, `start-state`, `start-bounds`.
#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "dialog-answer" | "picker-open" | "picker-log" | "app-state" | "recent-state" | "recent-load" | "recent-open" | "recent-clear" | "new-note" | "start-open-folder" | "start-open-folder-keep" | "open-folder" | "start-state" | "start-bounds" => Some(script_step(&handle.0, cmd, arg, cx)),
        _ => None,
    }
}

#[cfg(feature = "shot")]
fn script_step(shell: &gpui::WindowHandle<Shell>, cmd: &str, arg: &str, cx: &mut App) -> Result<String, String> {
    match cmd {
        "dialog-answer" => {
            let answer = (arg.trim() != "cancel").then(|| arg.split('|').map(|s| PathBuf::from(s.trim())).collect::<Vec<_>>());
            ANSWERS.with(|a| a.borrow_mut().push_back(answer));
            Ok(String::new())
        }
        "picker-open" => shell
            .update(cx, |s, w, cx| {
                let mut parts = arg.split_whitespace();
                match parts.next().unwrap_or("") {
                    "files" => s.open_files_dialog(w, cx),
                    "folder" => s.open_folder_dialog(w, cx),
                    "image" => {
                        let ed = s.editor().cloned().ok_or("no active note")?;
                        ed.update(cx, |e, cx| e.pick_and_insert_image(w, cx));
                    }
                    "save-as" => {
                        let ix = match parts.next() {
                            Some(raw) => raw.parse::<usize>().map_err(|_| "expected tab index".to_string())?,
                            None => s.active.ok_or("no active tab")?,
                        };
                        s.save_as_dialog(ix, None, w, cx);
                    }
                    other => return Err(format!("unknown picker {other:?}")),
                }
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "picker-log" => {
            let items = crate::pickers::take_recorded();
            Ok(if items.is_empty() { "none".into() } else { items.join(" || ") })
        }
        "app-state" => shell.read(cx).map(|s| app_state(s, cx)).map_err(|e| e.to_string()),
        "recent-state" => shell.read(cx).map(|s| recent_state(&s.recent)).map_err(|e| e.to_string()),
        "recent-load" => shell
            .update(cx, |s, _, cx| {
                s.recent = Recent::load(&recent_path());
                s.refresh_jump_list();
                cx.notify();
                recent_state(&s.recent)
            })
            .map_err(|e| e.to_string()),
        "recent-open" => shell
            .update(cx, |s, w, cx| {
                let n: usize = arg.trim().parse().map_err(|_| "expected a number".to_string())?;
                s.open_recent_with(n.saturating_sub(1), OpenDisposition::Default, w, cx);
                Ok(app_state(s, cx))
            })
            .map_err(|e| e.to_string())?,
        "recent-clear" => shell
            .update(cx, |s, _, cx| {
                s.clear_recent(cx);
                recent_state(&s.recent)
            })
            .map_err(|e| e.to_string()),
        "new-note" => shell
            .update(cx, |s, w, cx| {
                s.new_note(w, cx);
                app_state(s, cx)
            })
            .map_err(|e| e.to_string()),
        "start-open-folder" | "start-open-folder-keep" => shell
            .update(cx, |s, w, cx| {
                let disposition = if cmd == "start-open-folder-keep" { OpenDisposition::NewTab } else { OpenDisposition::Default };
                s.open_start_entry(crate::startcontents::Open::Folder(PathBuf::from(arg.trim())), disposition, w, cx);
                app_state(s, cx)
            })
            .map_err(|e| e.to_string()),
        "open-folder" => shell
            .update(cx, |s, w, cx| {
                s.open_folder_page(PathBuf::from(arg.trim()), OpenDisposition::Default, w, cx);
                app_state(s, cx)
            })
            .map_err(|e| e.to_string()),
        "start-state" => shell
            .read(cx)
            .map(|s| s.start_contents.read(cx).script_state())
            .map_err(|e| e.to_string()),
        "start-bounds" => shell
            .read(cx)
            .map_err(|e| e.to_string())
            .and_then(|s| s.start_contents.read(cx).script_bounds(arg)),
        _ => Err(format!("unknown step {cmd:?}")),
    }
}

#[cfg(feature = "shot")]
fn recent_state(r: &Recent) -> String {
    let names: Vec<String> = r.entries.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
    format!("recent={} [{}]", names.len(), names.join(", "))
}

#[cfg(feature = "shot")]
fn app_state(s: &Shell, cx: &App) -> String {
    let tabs: Vec<String> = s
        .tabs
        .iter()
        .map(|t| {
            if t.is_start() {
                return "起始页*start".to_string(); // i18n-ignore
            }
            let name = t.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if t.is_generated_folder(cx) {
                return format!("{name}*folder");
            }
            let mut mark = String::new();
            if t.untitled {
                mark.push_str("*untitled");
            }
            if let Some(ed) = t.editor() {
                let ed = ed.read(cx);
                if ed.has_changes() {
                    mark.push_str("*dirty");
                }
                if ed.library_root.is_some() {
                    mark.push_str("*lib");
                }
            } else if t.is_lazy() {
                if t.has_changes(cx) {
                    mark.push_str("*dirty");
                }
                if s.library_root_for(&t.path).is_some() {
                    mark.push_str("*lib");
                }
            }
            format!("{name}{mark}")
        })
        .collect();
    let library = s.tree.as_ref().and_then(|t| t.roots.paths().next()).and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "-".into());
    let active = s.active_path().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "-".into());
    let mode = s.editor().map(|e| e.read(cx).modes.mode.name()).unwrap_or("-");
    format!("library={library} tabs=[{}] active={active} mode={mode} start_page={}", tabs.join(", "), s.is_showing_start())
}


impl Shell {
    pub(crate) fn open_tab_live_doc(
        &self,
        path: &Path,
        need_source: bool,
        cx: &App,
    ) -> Option<crate::linkpreview::LivePreviewDoc> {
        let target_key = marklore_core::backlinks::path_key(path);
        let tab = self
            .tabs
            .iter()
            .find(|t| t.editor().is_some() && marklore_core::backlinks::path_key(&t.path) == target_key)?;
        let tab_ed = tab.editor()?.read(cx);
        (!tab_ed.is_diff()).then(|| crate::linkpreview::LivePreviewDoc::of(tab_ed, need_source))
    }

    pub(super) fn build_note_peek(
        style: TextStyle,
        settings_path: PathBuf,
        cx: &mut Context<Self>,
    ) -> Entity<crate::linkpreview::NotePeek> {
        let weak_peek = cx.weak_entity();
        let peek = cx.new(|cx| {
            let w_tab = weak_peek.clone();
            let w_note = weak_peek.clone();
            let w_link = weak_peek.clone();
            let w_diag = weak_peek.clone();
            let w_toast = weak_peek.clone();
            let w_info = weak_peek.clone();
            let w_insert = weak_peek.clone();
            let w_guides = weak_peek.clone();
            crate::linkpreview::NotePeek::new(
                style,
                crate::linkpreview::NotePeekHost {
                    on_open_tab_doc: std::rc::Rc::new(move |path, need_source, cx| {
                        w_tab.upgrade()?.read(cx).open_tab_live_doc(path, need_source, cx)
                    }),
                    on_open_note: std::rc::Rc::new(move |path, anchor, disposition, window, cx| {
                        let _ = w_note.update(cx, |shell, cx| {
                            shell.open_preview_note(path, anchor, disposition, window, cx);
                        });
                    }),
                    on_open_link: std::rc::Rc::new(move |base_path, dest, disposition, window, cx| {
                        let _ = w_link.update(cx, |shell, cx| {
                            use crate::links::ResolvedLink;
                            let resolved = crate::links::resolve_link(&base_path, &dest);
                            if let ResolvedLink::Heading { anchor } = resolved {
                                shell.open_preview_note(base_path, Some(anchor), disposition, window, cx);
                            } else if let Some(ed) = shell.editor().cloned() {
                                ed.update(cx, |e, cx| e.open_resolved_link(resolved, disposition, window, cx));
                            } else {
                                match resolved {
                                    ResolvedLink::Note { path, anchor, .. } => {
                                        shell.follow_link(OpenTarget::Note { path, anchor }, disposition, shell.front_opener(), window, cx);
                                    }
                                    ResolvedLink::Folder { path, .. } => shell.open_folder_page(path, disposition, window, cx),
                                    ResolvedLink::Web(url) => {
                                        let pk = shell.note_peek().clone();
                                        pk.update(cx, |pk, cx| pk.confirm_external_link(url, window, cx));
                                    }
                                    _ => {}
                                }
                            }
                        });
                    }),
                    on_open_diagram: std::rc::Rc::new(move |compiled, window, cx| {
                        let _ = w_diag.update(cx, |shell, cx| {
                            if let Some(ed) = shell.editor().cloned() {
                                ed.update(cx, |e, cx| e.open_diagram_viewer_compiled(compiled, window, cx));
                            }
                        });
                    }),
                    on_toast: std::rc::Rc::new(move |msg, cx| {
                        let _ = w_toast.update(cx, |shell, cx| shell.show_toast(msg, false, cx));
                    }),
                    active_note_info: std::rc::Rc::new(move |cx| {
                        let Some(shell_ent) = w_info.upgrade() else {
                            return (None, false, false);
                        };
                        let shell = shell_ent.read(cx);
                        let active_path = shell
                            .active
                            .and_then(|i| shell.tabs.get(i))
                            .filter(|t| !t.untitled && !t.is_start())
                            .map(|t| t.path.clone());
                        let (can_insert, edit_toolbar) = shell
                            .editor()
                            .map(|ed| {
                                let e = ed.read(cx);
                                (e.can_insert_link_at_caret(), e.edit_toolbar_visible())
                            })
                            .unwrap_or((false, false));
                        (active_path, can_insert, edit_toolbar)
                    }),
                    on_insert_link: std::rc::Rc::new(move |label, dest, window, cx| {
                        let Some(shell_ent) = w_insert.upgrade() else {
                            return false;
                        };
                        let Some(ed) = shell_ent.read(cx).editor().cloned() else {
                            return false;
                        };
                        let inserted = ed.update(cx, |e, cx| e.insert_link_at_caret(&label, &dest, cx));
                        if inserted {
                            let focus = ed.read(cx).focus.clone();
                            window.focus(&focus, cx);
                        }
                        inserted
                    }),
                    on_modal_opened: {
                        let w_modal = weak_peek.clone();
                        std::rc::Rc::new(move |prev, window, cx| {
                            let w_modal = w_modal.clone();
                            window.defer(cx, move |w, cx| {
                                let _ = w_modal.update(cx, |shell, cx| {
                                    shell.on_peek_modal_opened(prev, w, cx);
                                });
                            });
                        })
                    },
                    on_modal_closed: {
                        let w_modal = weak_peek.clone();
                        std::rc::Rc::new(move |window, cx| {
                            let w_modal = w_modal.clone();
                            window.defer(cx, move |w, cx| {
                                let _ = w_modal.update(cx, |shell, cx| {
                                    shell.finish_shell_modal_close(w, cx);
                                });
                            });
                        })
                    },
                    snap_guides: std::rc::Rc::new(move |viewport, cx| {
                        w_guides
                            .upgrade()
                            .map(|s| s.read(cx).peek_snap_guides(viewport))
                            .unwrap_or_default()
                    }),
                    settings_path,
                },
                cx,
            )
        });
        cx.observe(&peek, |shell, _, cx| {
            shell.sync_shell_modal_open(cx);
            cx.notify();
        })
        .detach();
        peek
    }

    pub(crate) fn peek_snap_guides(&self, viewport: f32) -> crate::linkpreview::float_win::SnapGuides {
        let cfg = crate::settings::current();
        let show_lib = self.tree.is_some()
            && cfg.library_placement != crate::settings::LibraryPlacement::Hidden
            && self.sidebar_visible;
        let show_out = cfg.outline_placement != crate::settings::OutlinePlacement::Hidden
            && self.outline_visible;
        let left_dock = viewport > crate::shell_style::sidebar::OVERLAY_MAX
            && ((show_lib && cfg.library_placement == crate::settings::LibraryPlacement::Left)
                || (show_out && cfg.outline_placement == crate::settings::OutlinePlacement::Left));
        let right_dock = viewport > crate::shell_style::outline::OVERLAY_MAX_RIGHT
            && ((show_lib && cfg.library_placement == crate::settings::LibraryPlacement::Right)
                || (show_out && cfg.outline_placement == crate::settings::OutlinePlacement::Right));
        let w = crate::shell_style::sidebar::width(viewport);
        crate::linkpreview::float_win::SnapGuides {
            left_dock_right: left_dock.then_some(w),
            right_dock_left: right_dock.then_some((viewport - w).max(0.0)),
        }
    }

    /// Closes the previews of the tab that was active. `ix` is the tab now
    /// active; there is none after the last one closed.
    pub(crate) fn on_tab_activated_for_peek(&self, ix: usize, cx: &mut Context<Self>) {
        let is_untitled = self.tabs.get(ix).is_some_and(|t| t.untitled);
        let new_focus = self
            .tabs
            .get(ix)
            .and_then(|t| t.editor())
            .map(|ed| ed.read(cx).focus.clone());
        let pk = self.note_peek().clone();
        pk.update(cx, |pk, cx| {
            pk.close_contents(None, cx);
            if pk.is_pinned() {
                pk.set_return_focus(new_focus);
            } else if is_untitled || pk.is_prose_active() || pk.is_backlink_active() {
                pk.dismiss(false, None, cx);
            }
        });
    }

    pub(crate) fn on_shell_pointer_down_for_peek(
        &self,
        pos: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let pk = self.note_peek().clone();
        let (needs_dismiss, has_menu, contains) = {
            let p = pk.read(cx);
            (p.needs_dismiss(), p.has_ctx_menu(), p.contains_pointer(pos))
        };
        if has_menu && !contains {
            pk.update(cx, |p, cx| p.close_ctx_menu(cx));
        }
        if needs_dismiss && !contains {
            pk.update(cx, |p, cx| {
                p.dismiss(false, None, cx);
            });
        }
    }

    pub(crate) fn open_showcase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) || self.showcase().is_busy() {
            return;
        }
        let (source, exe_dir, docs_dir) = crate::showcase::resolve_inputs(self.showcase());
        let lang = crate::showcase::ui_showcase_lang();
        self.showcase_mut().busy = true;
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    marklore_core::showcase::prepare_open(
                        lang,
                        source,
                        exe_dir.as_deref(),
                        docs_dir.as_deref(),
                    )
                })
                .await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.showcase_mut().busy = false;
                s.showcase_mut().task = None;
                match res {
                    Ok(marklore_core::showcase::ShowcaseOpenOutcome::Ready(folder)) => {
                        s.finish_open_showcase(folder, w, cx);
                    }
                    Ok(marklore_core::showcase::ShowcaseOpenOutcome::Exists {
                        parent,
                        target,
                        next_copy,
                        reason,
                    }) => {
                        if !s.has_l3_modal(cx) {
                            s.open_showcase_prompt(
                                crate::showcase::ShowcasePrompt {
                                    lang,
                                    parent,
                                    existing: target,
                                    next_copy,
                                    reason,
                                },
                                w,
                                cx,
                            );
                        }
                    }
                    Err(e) => {
                        s.show_toast(e.user_message(), false, cx);
                        cx.notify();
                    }
                }
            });
        });
        self.showcase_mut().task = Some(task);
    }

    fn open_showcase_prompt(
        &mut self,
        prompt: crate::showcase::ShowcasePrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.before_shell_modal_open(true, window, cx);
        self.toast = None;
        self.showcase_mut().prompt = Some(prompt);
        self.sync_shell_modal_open(cx);
        self.dialog_focus.open_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn answer_showcase_prompt(
        &mut self,
        choice: crate::showcase::ShowcaseChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.showcase_mut().prompt.take() else {
            return;
        };
        self.dialog_focus.close();
        match choice {
            crate::showcase::ShowcaseChoice::Cancel => {
                self.finish_shell_modal_close(window, cx);
                cx.notify();
            }
            crate::showcase::ShowcaseChoice::OpenExisting => {
                self.sync_shell_modal_open(cx);
                self.finish_open_showcase(prompt.existing, window, cx);
            }
            crate::showcase::ShowcaseChoice::NewCopy => {
                self.sync_shell_modal_open(cx);
                if self.showcase().is_busy() {
                    return;
                }
                self.showcase_mut().busy = true;
                let (lang, parent) = (prompt.lang, prompt.parent);
                let task = cx.spawn_in(window, async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move { marklore_core::showcase::extract_new_copy(lang, &parent) })
                        .await;
                    let _ = this.update_in(cx, |s, w, cx| {
                        s.showcase_mut().busy = false;
                        s.showcase_mut().task = None;
                        match res {
                            Ok(folder) => s.finish_open_showcase(folder, w, cx),
                            Err(e) => {
                                s.show_toast(e.user_message(), false, cx);
                                cx.notify();
                            }
                        }
                    });
                });
                self.showcase_mut().task = Some(task);
            }
        }
    }

    fn finish_open_showcase(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.open_library(folder.clone(), window, cx) {
            self.show_toast(e, false, cx);
            return;
        }
        self.open_folder_page(folder, OpenDisposition::Default, window, cx);
    }

    pub(crate) fn render_showcase_dialog(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let prompt = self.showcase().prompt.as_ref()?;
        Some(
            crate::showcase::build_conflict_dialog(prompt, cx.weak_entity())
                .render(&self.dialog_focus),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn recent_keeps_twelve_newest_first_without_duplicates() {
        let mut r = Recent::default();
        for i in 0..14 {
            r.add(&p(&format!(r"D:\n\{i}.md")));
        }
        assert_eq!(r.entries.len(), RECENT_LIMIT);
        assert_eq!(r.entries[0], p(r"D:\n\13.md"));
        // Again (another case, a canonical spelling): to the top, once.
        r.add(&p(r"\\?\D:\N\5.MD"));
        assert_eq!(r.entries[0], p(r"D:\N\5.MD"));
        assert_eq!(r.entries.iter().filter(|e| e.to_string_lossy().to_lowercase() == r"d:\n\5.md").count(), 1);
    }

    #[test]
    fn recent_follows_renames_and_trash_and_survives_a_damaged_file() {
        let mut r = Recent::default();
        for s in [r"D:\lib\a.md", r"D:\lib\Sub\b.md", r"D:\other\c.md"] {
            r.add(&p(s));
        }
        let alone = CaseTwins::read::<&Path>([]);
        assert!(r.rename(&[(p(r"\\?\D:\lib\Sub"), p(r"\\?\D:\lib\Moved"))], &alone));
        assert!(r.entries.contains(&p(r"D:\lib\Moved\b.md")));
        assert!(!r.rename(&[(p(r"D:\none.md"), p(r"D:\x.md"))], &alone));
        assert!(r.remove_under(&p(r"D:\lib"), &alone));
        assert_eq!(r.entries, vec![p(r"D:\other\c.md")]);
        assert!(r.retain_present(|_| false));
        assert!(r.entries.is_empty());

        let mut r = Recent::default();
        r.add(&p(r"C:\笔记 库\甲.md"));
        r.add(&p(r"E:\b.md"));
        assert_eq!(Recent::decode(&r.encode()), r);
        assert_eq!(Recent::decode("garbage\nC:\\a.md\n"), Recent::default());
        assert_eq!(Recent::decode(&format!("{RECENT_HEADER}\nrelative.md\nC:\\a.md\nc:\\A.md\n")).entries, vec![p(r"C:\a.md")]);
    }

    #[test]
    fn recent_shows_notes_on_a_network_share_as_the_user_writes_them() {
        let saved = format!("{RECENT_HEADER}\n\\\\?\\UNC\\srv\\share\\a.md\n\\\\srv\\Share\\A.md\n\\\\?\\D:\\b.md\n");
        let mut r = Recent::decode(&saved);
        assert_eq!(r.entries, vec![p(r"\\srv\share\a.md"), p(r"D:\b.md")]);
        r.add(&p(r"\\?\UNC\srv\share\a.md"));
        assert_eq!(r.entries, vec![p(r"\\srv\share\a.md"), p(r"D:\b.md")]);
        let alone = CaseTwins::read::<&Path>([]);
        assert!(r.rename(&[(p(r"\\?\UNC\srv\share\a.md"), p(r"\\?\UNC\srv\share\sub\a.md"))], &alone));
        assert_eq!(r.entries[0], p(r"\\srv\share\sub\a.md"));
        assert!(r.remove_under(&p(r"\\?\UNC\srv\share\sub"), &alone));
        assert_eq!(r.entries, vec![p(r"D:\b.md")]);
    }

    #[test]
    fn save_as_targets_follow_electrons_rules() {
        let cur = p(r"D:\lib\a.md");
        let others = vec![p(r"D:\lib\b.md")];
        assert_eq!(save_as_target(&p(r"D:\lib\c"), Some(&cur), &others), Ok(SaveAsTarget::Other(p(r"D:\lib\c.md"))));
        assert_eq!(save_as_target(&p(r"D:\lib\c.txt"), Some(&cur), &others), Ok(SaveAsTarget::Other(p(r"D:\lib\c.txt"))));
        assert_eq!(save_as_target(&p(r"D:\lib\v1.2"), None, &others), Ok(SaveAsTarget::Other(p(r"D:\lib\v1.2.md"))));
        assert_eq!(save_as_target(&p(r"D:\LIB\A.md"), Some(&cur), &others), Ok(SaveAsTarget::Same));
        assert!(save_as_target(&p(r"D:\lib\B.MD"), Some(&cur), &others).is_err());
        assert!(save_as_target(&p(r"D:\lib\b"), None, &others).is_err());
    }

    #[test]
    fn plain_paths_drop_the_verbatim_prefix_where_a_plain_form_exists() {
        assert_eq!(plain_path(&p(r"\\?\D:\a\b.md")), p(r"D:\a\b.md"));
        assert_eq!(plain_path(&p(r"\\?\UNC\srv\share\b.md")), p(r"\\srv\share\b.md"));
        let tail = format!(r"srv\share\{}\{}\note.md", "d".repeat(120), "e".repeat(120));
        let share = format!(r"\\{tail}");
        assert!(share.encode_utf16().count() >= 260);
        assert_eq!(plain_path(&p(&format!(r"\\?\UNC\{tail}"))), p(&share));
        let volume = r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\b.md";
        assert_eq!(plain_path(&p(volume)), p(volume));
        assert_eq!(plain_path(&p(r"D:\a.md")), p(r"D:\a.md"));
    }

    /// `std::fs` puts the prefix back by itself where a path is too long without it.
    #[cfg(windows)]
    #[test]
    fn a_note_under_a_long_path_is_found_by_its_plain_form() {
        let root = std::env::temp_dir().join(format!("marklore-long-path-{}", std::process::id()));
        let dir = root.join("d".repeat(120)).join("e".repeat(120));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("note.md"), "Text\n").unwrap();
        let long = std::fs::canonicalize(dir.join("note.md")).unwrap();
        let mut recent = Recent::default();
        recent.add(&long);
        let entry = recent.entries[0].to_string_lossy().into_owned();
        assert!(!entry.starts_with(r"\\?\") && entry.encode_utf16().count() >= 260, "{entry}");
        assert!(!recent.retain_present(Path::is_file));
        assert_eq!(std::fs::read_to_string(&recent.entries[0]).unwrap(), "Text\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_as_asks_in_the_language_of_the_app() {
        use marklore_core::i18n::{Lang, lang, set_lang};
        let before = lang();
        set_lang(Lang::En);
        let (text, title) = save_overwrite_prompt("a.md");
        assert!(text.contains("a.md") && text.contains("already exists"), "{text}");
        assert_eq!(title, "Confirm Save As");
        set_lang(Lang::Zh);
        assert_eq!(save_overwrite_prompt("a.md").1, "确认另存为");
        set_lang(before);
    }

    #[test]
    fn validate_open_path_distinguishes_missing_file_from_unsupported_type() {
        let dir = std::env::temp_dir().join(format!("marklore-validate-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dir.md")).unwrap();
        let existing = dir.join("note.md");
        std::fs::write(&existing, "# hi\n").unwrap();

        assert_eq!(validate_open_path(&existing), Ok(()));

        let missing = dir.join("missing.md");
        let err_missing = validate_open_path(&missing).unwrap_err();
        assert!(err_missing.contains("文件不存在"), "unexpected: {err_missing}");
        assert!(!err_missing.contains("不支持的文件类型"), "unexpected: {err_missing}");

        let bad_ext = dir.join("pic.png");
        std::fs::write(&bad_ext, "png").unwrap();
        let err_ext = validate_open_path(&bad_ext).unwrap_err();
        assert!(err_ext.contains("不支持的文件类型"), "unexpected: {err_ext}");

        let err_dir = validate_open_path(&dir.join("dir.md")).unwrap_err();
        assert!(err_dir.contains("不是普通文件"), "unexpected: {err_dir}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_zoom_in_one_note_reaches_the_other_notes_and_new_ones() {
        let dir = std::env::temp_dir().join(format!("marklore-shared-zoom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        let (a, b) = shell
            .update(&mut cx, |s, _, cx| {
                let [a, b] = ["a.md", "b.md"].map(|name| {
                    let path = dir.join(name);
                    let ed = s.make_editor(path.clone(), "text\n".into(), None, cx);
                    s.insert_tab(path, ed.clone(), false, cx);
                    ed
                });
                (a, b)
            })
            .unwrap();
        shell.update(&mut cx, |_, _, cx| a.update(cx, |e, cx| e.set_body_size(20, cx))).unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, cx| {
                let size = a.read(cx).style.size;
                assert_eq!((b.read(cx).body_size, b.read(cx).style.size), (20, size));
                assert_eq!(s.style.size, size);
                let new = s.make_editor(dir.join("c.md"), "text\n".into(), None, cx);
                assert_eq!(new.read(cx).body_size, 20);
                // The next step starts from the size in force, whichever note it is made in.
                b.update(cx, |e, cx| e.set_body_size(e.body_size + 1, cx));
            })
            .unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, _, cx| {
                assert_eq!(a.read(cx).body_size, 21);
                assert_eq!(a.read(cx).style.size, b.read(cx).style.size);
                assert_eq!(crate::settings::Settings::load(s.settings_path()).body_size, 21);
            })
            .unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_removed_library_is_no_longer_open_to_ai_when_it_is_added_again() {
        let dir = std::env::temp_dir().join(format!("marklore-ai-removed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("lib");
        std::fs::create_dir_all(&folder).unwrap();
        let root = folder.canonicalize().unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(vec![root.clone()]), false);
        shell
            .update(&mut cx, |s, w, cx| {
                let other = crate::ai_settings::plain(&dir.join("other"));
                let mut open = crate::settings::current();
                open.ai_libraries = vec![crate::ai_settings::plain(&root), other.clone()];
                crate::settings::set(open);
                s.remove_library_root(&root, cx);
                assert_eq!(crate::settings::current().ai_libraries, vec![other.clone()]);
                let saved = crate::settings::Settings::load(s.settings_path());
                assert_eq!(saved.ai_libraries, vec![other.clone()]);
                // Left by an older version.
                let mut open = crate::settings::current();
                open.ai_libraries.push(crate::ai_settings::plain(&root));
                crate::settings::set(open);
                s.open_library(folder.clone(), w, cx).unwrap();
                assert_eq!(crate::settings::current().ai_libraries, vec![other]);
            })
            .unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_entry_display_names_index_pages_by_heading_or_folder() {
        let lib = Path::new("Library");
        let shown = |path: &str, heading| recent_entry_display(&lib.join(path), heading);
        let pair = |name: &str, folder: &str| (name.to_string(), folder.to_string());
        assert_eq!(shown("Chapter1/_目录.md", Some("第一章")), pair("第一章", "Library"));
        assert_eq!(shown("Chapter2/SUMMARY.md", None), pair("Chapter2", "Library"));
        assert_eq!(shown("Chapter1/intro.md", None), pair("intro.md", "Chapter1"));
    }

    /// Opening through the rows, links and keys of a drawn window.
    #[cfg(feature = "shot")]
    mod opening {
        use super::*;
        use crate::modes::Mode;
        use gpui::{Modifiers, Point, TestAppContext, VisualTestContext};

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Press {
            Plain,
            Ctrl,
            Middle,
        }

        fn opens_in_current_tab(on: bool) {
            let mut settings = crate::settings::current();
            settings.open_in_current_tab = on;
            crate::settings::set(settings);
        }

        struct Desk<'a> {
            dir: PathBuf,
            shell: Entity<Shell>,
            vcx: &'a mut VisualTestContext,
        }

        impl Drop for Desk<'_> {
            fn drop(&mut self) {
                opens_in_current_tab(false);
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }

        impl<'a> Desk<'a> {
            /// The notes a to e (a links to b, a part of b, c and the folder
            /// sub, which has no index page) and one in sub, none open.
            fn new(name: &str, cx: &'a mut TestAppContext) -> Self {
                let dir = marklore_core::paths::canonical_temp_dir()
                    .join(format!("marklore-opening-{name}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                let lib = dir.join("lib");
                std::fs::create_dir_all(lib.join("sub")).unwrap();
                let long = "text\n\n".repeat(80);
                let notes = [
                    ("a.md", "# A\n\n[B](b.md) and [part](b.md#two) and [C](c.md) and [Sub](sub/)\n".to_string()),
                    ("b.md", format!("# B\n\n{long}## Two\n\n{long}")),
                    ("c.md", "# C\n\ntext\n".into()),
                    ("d.md", "# D\n\ntext\n".into()),
                    ("e.md", "# E\n\ntext\n".into()),
                    ("sub/f.md", "# F\n\ntext\n".into()),
                ];
                for (note, text) in &notes {
                    std::fs::write(lib.join(note), text).unwrap();
                }
                let settings = dir.join("settings.cfg");
                cx.update(|cx| {
                    cx.set_reduce_motion(true);
                    crate::editor::bind_keys(cx);
                    crate::shell::bind_keys(cx);
                    crate::find::bind_keys(cx);
                    crate::treedialogs::bind_keys(cx);
                    crate::tree::bind_keys(cx);
                });
                let style = crate::initial_text_style(&crate::settings::current());
                let (shell, vcx) = cx.add_window_view(move |w, cx| {
                    w.set_scroll_layers(false);
                    let mut s = Shell::new(None, Default::default(), style, "test-opening", 18, settings, w, cx);
                    s.sidebar_visible = true;
                    let mut roots = crate::settings::LibraryRoots::default();
                    roots.add(lib);
                    let mut tree = crate::tree::Tree::new(roots, cx);
                    tree.refresh_all(cx);
                    s.tree = Some(tree);
                    s
                });
                vcx.simulate_resize(gpui::size(px(1280.0), px(900.0)));
                let mut desk = Self { dir, shell, vcx };
                desk.draw();
                desk
            }

            fn path(&self, note: &str) -> PathBuf {
                self.dir.join("lib").join(note)
            }

            fn draw(&mut self) {
                self.vcx.run_until_parked();
                self.vcx.update(|w, cx| w.draw(cx).clear(cx));
                self.vcx.run_until_parked();
            }

            fn with<R>(&mut self, f: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) -> R) -> R {
                let shell = self.shell.clone();
                self.vcx.update(|w, cx| shell.update(cx, |s, cx| f(s, w, cx)))
            }

            fn act(&mut self, f: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>)) {
                self.with(f);
                self.draw();
            }

            fn press(&mut self, at: Point<Pixels>, press: Press) {
                let modifiers = Modifiers { control: press == Press::Ctrl, ..Default::default() };
                let button = if press == Press::Middle { MouseButton::Middle } else { MouseButton::Left };
                self.vcx.simulate_mouse_move(at, None, modifiers);
                self.vcx.simulate_mouse_down(at, button, modifiers);
                self.vcx.simulate_mouse_up(at, button, modifiers);
                self.draw();
            }

            /// Presses the row of `note` in the tree.
            fn tree(&mut self, note: &str, press: Press) {
                let path = self.path(note);
                let at = self.with(|s, _, _| s.tree.as_ref().unwrap().row_bounds.borrow()[&path].center());
                self.press(at, press);
            }

            /// Presses the `n`th link of the note in front.
            fn link(&mut self, n: usize, press: Press) {
                let at = self.with(|s, _, cx| {
                    let ed = s.editor().unwrap().read(cx);
                    let (bounds, layout) = &ed.painted[&marklore_core::edit::TextPath::top(1)];
                    bounds.origin + layout.rects(layout.links[n].0.clone())[0].center()
                });
                self.press(at, press);
            }

            fn mode(&mut self, mode: Mode) {
                self.act(|s, w, cx| {
                    let ed = s.editor().unwrap().clone();
                    ed.update(cx, |e, cx| e.set_mode(mode, w, cx));
                });
            }

            /// Puts the focus into the note in front.
            fn focus(&mut self) {
                self.act(|s, w, cx| {
                    let focus = s.editor().unwrap().read(cx).focus.clone();
                    w.focus(&focus, cx);
                });
            }

            fn keys(&mut self, keys: &str) {
                self.vcx.simulate_keystrokes(keys);
                self.draw();
            }

            /// The only row of the folder page in front.
            fn index_row(&mut self) -> (String, Point<Pixels>) {
                self.with(|s, _, cx| {
                    let ed = s.editor().unwrap().read(cx);
                    let bounds = ed.index_view.as_ref().unwrap().shot_bounds.borrow();
                    assert_eq!(bounds.rows.len(), 1);
                    let (id, row) = bounds.rows.iter().next().unwrap();
                    (id.clone(), row.center())
                })
            }

            fn text(&mut self) -> String {
                self.with(|s, _, cx| s.editor().unwrap().read(cx).note_text())
            }

            /// What the watcher tells after `note` got `text` from outside.
            fn changed(&self, note: &str, text: &str) -> crate::watch::Batch {
                let path = self.path(note);
                std::fs::write(&path, text).unwrap();
                let change = crate::watch::Change { path, action: crate::watch::Action::Modified };
                crate::watch::Batch { changes: vec![change], ..Default::default() }
            }

            /// Unsaved text in the note in front.
            fn write(&mut self, text: &str) {
                self.act(|s, _, cx| {
                    let ed = s.editor().unwrap().clone();
                    ed.update(cx, |e, cx| e.replace_text_in_memory(text.into(), cx));
                    assert!(ed.read(cx).has_changes());
                });
            }

            /// A note moved in the tree, on the disk and in the window.
            fn moved(&mut self, from: &str, to: &str) {
                let (from, to) = (self.path(from), self.path(to));
                std::fs::rename(&from, &to).unwrap();
                let moves = [(from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned())];
                self.act(|s, _, cx| {
                    crate::treedialogs::remap_tabs_for_moves(s, &moves, &CaseTwins::read(moves.iter().map(|(from, _)| from)), &Default::default(), cx);
                });
            }

            /// Puts the tab in front into the group `g`.
            fn group(&mut self) {
                self.act(|s, _, _| {
                    s.tab_groups.push(crate::tabgroups::TabGroup {
                        id: "g".into(),
                        name: "G".into(),
                        color: crate::tabgroups::GroupColor::Green,
                        collapsed: false,
                    });
                    let ix = s.active.unwrap();
                    s.tabs[ix].group_id = Some("g".into());
                });
            }

            /// The tabs in order: `*` before the one in front, `+` after one
            /// with unsaved changes, the group after a slash.
            fn strip(&mut self) -> String {
                self.with(|s, _, cx| {
                    let name = |(ix, tab): (usize, &Tab)| {
                        let front = if s.active == Some(ix) { "*" } else { "" };
                        let name = match tab.path.file_stem() {
                            Some(stem) => stem.to_string_lossy().into_owned(),
                            None => "start".into(),
                        };
                        let changed = if tab.has_changes(cx) { "+" } else { "" };
                        let group = tab.group_id.as_ref().map(|g| format!("/{g}")).unwrap_or_default();
                        format!("{front}{name}{changed}{group}")
                    };
                    s.tabs.iter().enumerate().map(name).collect::<Vec<_>>().join(" ")
                })
            }
        }

        #[test]
        fn each_note_gets_its_tab_and_an_open_one_is_shown_again() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("tabs", &mut cx);
            for note in ["a.md", "b.md", "c.md"] {
                desk.tree(note, Press::Plain);
            }
            assert_eq!(desk.strip(), "a b *c");
            desk.write("# C\n\nunsaved\n");
            desk.tree("a.md", Press::Plain);
            assert_eq!(desk.strip(), "*a b c+");

            // Read: a click on a link. Edit: with Ctrl.
            desk.mode(Mode::Read);
            desk.link(0, Press::Plain);
            assert_eq!(desk.strip(), "a *b c+");
            desk.tree("a.md", Press::Plain);
            desk.mode(Mode::Edit);
            desk.link(2, Press::Plain);
            assert_eq!(desk.strip(), "*a b c+");
            desk.link(2, Press::Ctrl);
            assert_eq!(desk.strip(), "a b *c+");

            // A folder without an index page: its contents, once.
            for _ in 0..2 {
                desk.tree("a.md", Press::Plain);
                desk.mode(Mode::Read);
                desk.link(3, Press::Plain);
                assert_eq!(desk.strip(), "a b c+ *sub");
            }
            assert!(desk.with(|s, _, cx| s.tabs[3].is_generated_folder(cx)));
        }

        #[test]
        fn a_link_opens_in_the_group_of_its_note_and_the_tree_at_the_end() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("groups", &mut cx);
            desk.tree("a.md", Press::Plain);
            desk.tree("d.md", Press::Plain);
            desk.tree("a.md", Press::Plain);
            desk.group();
            desk.mode(Mode::Read);
            desk.link(2, Press::Plain);
            assert_eq!(desk.strip(), "a/g *c/g d");
            desk.tree("e.md", Press::Plain);
            assert_eq!(desk.strip(), "a/g c/g d *e");
        }

        #[test]
        fn the_start_page_gives_its_place_or_stays_in_front() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("start", &mut cx);
            let [c, d, e] = ["c.md", "d.md", "e.md"].map(|note| desk.path(note));
            desk.tree("a.md", Press::Plain);
            desk.act(|s, w, cx| s.open_start_tab(w, cx));
            assert_eq!(desk.strip(), "a *start");
            desk.act(|s, w, cx| s.open_paths_inner(vec![d.clone(), e.clone()], OpenDisposition::NewTab, w, cx));
            assert_eq!(desk.strip(), "a *start d e");
            // An open note takes nothing away; the others follow it.
            desk.act(|s, w, cx| s.open_paths(vec![d.clone(), c.clone()], w, cx));
            assert_eq!(desk.strip(), "a d *c e");
            desk.act(|s, w, cx| s.open_start_tab(w, cx));
            let f = desk.path("sub/f.md");
            desk.act(|s, w, cx| s.open_paths(vec![f.clone(), e.clone()], w, cx));
            assert_eq!(desk.strip(), "a d c *e f");
            // From the tree it stays where it is.
            desk.act(|s, w, cx| s.open_start_tab(w, cx));
            desk.tree("b.md", Press::Plain);
            assert_eq!(desk.strip(), "a d c e f start *b");
        }

        #[test]
        fn a_tab_closed_by_hand_leaves_the_history() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("closed", &mut cx);
            for note in ["a.md", "b.md", "c.md"] {
                desk.tree(note, Press::Plain);
            }
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "a *b c");
            desk.act(|s, w, cx| s.travel_history(1, w, cx));
            assert_eq!(desk.strip(), "a b *c");
            desk.act(|s, w, cx| s.close(2, w, cx));
            assert_eq!(desk.strip(), "a *b");
            assert!(!desk.with(|s, _, cx| s.can_navigate(1, cx)));
        }

        #[test]
        fn the_history_follows_a_first_save_and_a_move_and_forgets_the_trashed() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("paths", &mut cx);
            desk.tree("a.md", Press::Plain);
            desk.act(|s, w, cx| s.new_note(w, cx));
            desk.write("text\n");
            let new = desk.path("new.md");
            desk.act(|s, w, cx| s.enqueue_save_as_to(1, &new, None, None, w, cx));
            desk.tree("b.md", Press::Plain);
            assert_eq!(desk.strip(), "a new *b");
            desk.moved("a.md", "sub/a2.md");
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "a2 *new b");
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "*a2 new b");
            desk.act(|s, w, cx| s.close_trashed_tabs(&new, &CaseTwins::read([&new]), w, cx));
            desk.act(|s, w, cx| s.travel_history(1, w, cx));
            assert_eq!(desk.strip(), "a2 *b");
        }

        #[test]
        fn no_more_than_a_hundred_notes_are_open() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("limit", &mut cx);
            let notes: Vec<_> = (0..MAX_TABS).map(|n| desk.path(&format!("sub/n{n:03}.md"))).collect();
            for note in &notes {
                std::fs::write(note, "text\n").unwrap();
            }
            desk.act(|s, w, cx| s.open_paths(notes.clone(), w, cx));
            assert_eq!(desk.with(|s, _, _| (s.tabs.len(), s.active, s.toast.is_none())), (MAX_TABS, Some(MAX_TABS - 1), true));
            let (more, open) = (desk.path("d.md"), notes[3].clone());
            desk.act(|s, w, cx| s.open(&more, OpenDisposition::Default, w, cx));
            assert_eq!(desk.with(|s, _, _| (s.tabs.len(), s.toast.is_some())), (MAX_TABS, true));
            desk.act(|s, w, cx| s.open(&open, OpenDisposition::Default, w, cx));
            assert_eq!(desk.with(|s, _, _| s.active), Some(3));
        }

        #[test]
        fn in_the_current_tab_a_note_takes_the_place_of_the_one_in_front() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("in-place", &mut cx);
            opens_in_current_tab(true);
            desk.tree("a.md", Press::Plain);
            desk.tree("d.md", Press::Ctrl);
            assert_eq!(desk.strip(), "a *d");
            // Open in another tab: that one comes to the front.
            desk.tree("a.md", Press::Plain);
            assert_eq!(desk.strip(), "*a d");
            desk.group();
            desk.mode(Mode::Read);
            desk.link(2, Press::Plain);
            assert_eq!(desk.strip(), "*c/g d");
            desk.tree("e.md", Press::Plain);
            assert_eq!(desk.strip(), "*e/g d");

            // With unsaved text it stays.
            desk.write("# E\n\nunsaved\n");
            desk.tree("a.md", Press::Plain);
            assert_eq!(desk.strip(), "e+/g d *a");
            desk.mode(Mode::Read);
            desk.link(3, Press::Plain);
            assert_eq!(desk.strip(), "e+/g d *sub");
            // The start page and a folder page as well as a note.
            desk.act(|s, w, cx| s.open_start_tab(w, cx));
            desk.tree("b.md", Press::Plain);
            assert_eq!(desk.strip(), "e+/g d sub *b");
            desk.tree("d.md", Press::Plain);
            desk.act(|s, w, cx| s.close(2, w, cx));
            assert_eq!(desk.strip(), "e+/g *d b");

            // Of several files the first; the others get tabs.
            let files = ["a.md", "c.md"].map(|note| desk.path(note)).to_vec();
            desk.act(|s, w, cx| s.open_paths(files, w, cx));
            assert_eq!(desk.with(|s, _, _| s.tabs.len()), 4);
            assert!(!desk.strip().contains('d'));
        }

        #[test]
        fn ctrl_and_the_middle_button_open_a_new_tab() {
            for current in [false, true] {
                let mut cx = TestAppContext::single();
                let mut desk = Desk::new(&format!("new-tab-{current}"), &mut cx);
                opens_in_current_tab(current);
                desk.tree("a.md", Press::Plain);
                desk.tree("d.md", Press::Ctrl);
                assert_eq!(desk.strip(), "a *d");
                desk.tree("a.md", Press::Plain);
                desk.tree("c.md", Press::Middle);
                assert_eq!(desk.strip(), "a d *c");
                desk.tree("sub", Press::Middle);
                assert_eq!(desk.strip(), "a d *c");
                desk.tree("a.md", Press::Plain);
                desk.mode(Mode::Read);
                desk.link(0, Press::Middle);
                assert_eq!(desk.strip(), "a d c *b");
                desk.tree("a.md", Press::Plain);
                desk.mode(Mode::Edit);
                desk.link(3, Press::Middle);
                assert_eq!(desk.strip(), "a d c b *sub");
                let (_, row) = desk.index_row();
                desk.press(row, Press::Middle);
                assert_eq!(desk.strip(), "a d c b sub *f");
            }
        }

        #[test]
        fn ctrl_enter_opens_a_new_tab() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("ctrl-enter", &mut cx);
            opens_in_current_tab(true);
            desk.tree("a.md", Press::Plain);
            desk.act(|s, w, cx| {
                let focus = s.tree.as_ref().unwrap().focus.clone();
                w.focus(&focus, cx);
            });
            desk.keys("down ctrl-enter");
            assert_eq!(desk.strip(), "a *b");
            // The third link of a note being read.
            desk.tree("a.md", Press::Plain);
            desk.mode(Mode::Read);
            desk.focus();
            desk.keys("tab tab tab ctrl-enter");
            assert_eq!(desk.strip(), "a b *c");
            // A row of a folder page.
            desk.tree("a.md", Press::Plain);
            desk.link(3, Press::Plain);
            assert_eq!(desk.strip(), "*sub b c");
            let (id, _) = desk.index_row();
            desk.focus();
            desk.act(|s, _, cx| {
                let ed = s.editor().unwrap().clone();
                ed.update(cx, |e, _| e.index_view.as_mut().unwrap().focused_ix_id = Some(id));
            });
            desk.keys("ctrl-enter");
            assert_eq!(desk.strip(), "sub b c *f");
        }

        #[test]
        fn back_brings_a_replaced_note_to_its_place() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("back", &mut cx);
            opens_in_current_tab(true);
            desk.tree("a.md", Press::Plain);
            desk.mode(Mode::Read);
            desk.link(1, Press::Plain);
            desk.draw();
            assert_eq!(desk.strip(), "*b");
            let place = |desk: &mut Desk| desk.with(|s, _, cx| s.nav_entry(None, cx).unwrap().anchor.block);
            let two = place(&mut desk);
            assert!(two > 0);
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "*a");
            desk.act(|s, w, cx| s.travel_history(1, w, cx));
            desk.draw();
            assert_eq!(desk.strip(), "*b");
            assert_eq!(place(&mut desk), two);

            // Unsaved text in front: the note of the step gets a tab.
            desk.write("# B\n\nunsaved\n");
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "b+ *a");
            desk.act(|s, w, cx| s.travel_history(1, w, cx));
            assert_eq!(desk.strip(), "*b+ a");
        }

        #[test]
        fn back_follows_a_replaced_note_moved_or_trashed() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("back-moved", &mut cx);
            opens_in_current_tab(true);
            desk.tree("a.md", Press::Plain);
            desk.tree("b.md", Press::Plain);
            assert_eq!(desk.strip(), "*b");
            desk.moved("a.md", "sub/a2.md");
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "*a2");
            desk.tree("c.md", Press::Plain);
            assert_eq!(desk.strip(), "*c");
            let gone = desk.path("sub/a2.md");
            desk.act(|s, w, cx| s.close_trashed_tabs(&gone, &CaseTwins::read([&gone]), w, cx));
            assert!(!desk.with(|s, _, cx| s.can_navigate(-1, cx)));
        }

        #[test]
        fn a_note_opened_again_follows_the_disk_and_the_tree() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("again", &mut cx);
            opens_in_current_tab(true);
            desk.tree("a.md", Press::Plain);
            desk.tree("c.md", Press::Plain);
            desk.tree("a.md", Press::Plain);
            assert_eq!(desk.strip(), "*a");
            let batch = desk.changed("a.md", "# A\n\nfrom outside\n");
            desk.act(|s, w, cx| s.on_disk_batch(batch, w, cx));
            assert_eq!(desk.text(), "# A\n\nfrom outside\n");
            desk.moved("a.md", "sub/a2.md");
            assert_eq!(desk.strip(), "*a2");

            // The note is replaced while its new text is still being read.
            let batch = desk.changed("sub/a2.md", "# A\n\nlater\n");
            let c = desk.path("c.md");
            desk.act(|s, w, cx| {
                s.on_disk_batch(batch, w, cx);
                s.open(&c, OpenDisposition::Default, w, cx);
            });
            assert_eq!((desk.strip().as_str(), desk.text().as_str()), ("*c", "# C\n\ntext\n"));
        }

        #[test]
        fn a_note_being_saved_keeps_its_tab() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("saving", &mut cx);
            opens_in_current_tab(true);
            desk.tree("c.md", Press::Plain);
            desk.write("# C\n\nsaved\n");
            let d = desk.path("d.md");
            desk.act(|s, w, cx| {
                s.save_active(w, cx);
                s.open(&d, OpenDisposition::Default, w, cx);
            });
            assert_eq!((desk.strip().as_str(), desk.text().as_str()), ("c *d", "# D\n\ntext\n"));
            assert_eq!(std::fs::read_to_string(desk.path("c.md")).unwrap(), "# C\n\nsaved\n");

            // Its old text is back before the write is done: unsaved once it is.
            desk.tree("c.md", Press::Plain);
            desk.mode(Mode::Edit);
            desk.focus();
            desk.act(|s, _, cx| {
                let ed = s.editor().unwrap().clone();
                ed.update(cx, |e, cx| {
                    let caret = marklore_core::edit::Caret { path: marklore_core::edit::TextPath::top(1), at: 0 };
                    e.place(caret, false, cx);
                });
            });
            desk.vcx.simulate_input("x");
            desk.draw();
            assert_eq!(desk.text(), "# C\n\nxsaved\n");
            let next = desk.path("e.md");
            desk.act(|s, w, cx| {
                s.save_active(w, cx);
                let ed = s.editor().unwrap().clone();
                ed.update(cx, |e, cx| e.undo(&crate::editor::Undo, w, cx));
                assert!(!ed.read(cx).has_changes());
                assert_eq!(ed.read(cx).note_text(), "# C\n\nsaved\n");
                s.open(&next, OpenDisposition::Default, w, cx);
            });
            assert_eq!(desk.strip(), "c+ d *e");
            assert_eq!(std::fs::read_to_string(desk.path("c.md")).unwrap(), "# C\n\nxsaved\n");
        }

        #[test]
        fn only_the_editor_waiting_for_its_copy_keeps_its_tab() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("copy", &mut cx);
            opens_in_current_tab(true);
            desk.tree("c.md", Press::Plain);
            let id = desk.with(|s, w, cx| {
                let id = s.editor().unwrap().entity_id();
                s.save_as_dialog(0, None, w, cx);
                assert!(s.tree_queue.needs_editor(id));
                assert!(!s.tree_queue.begin_pick(id));
                id
            });
            let [d, e, copy] = ["d.md", "e.md", "copy.md"].map(|name| desk.path(name));
            desk.act(|s, w, cx| s.open_paths(vec![d], w, cx));
            assert_eq!(desk.strip(), "c *d");
            desk.act(|s, w, cx| s.open_paths(vec![e], w, cx));
            assert_eq!(desk.strip(), "c *e");
            desk.vcx.simulate_new_path_selection(|_| Some(copy.clone()));
            desk.draw();
            assert_eq!(std::fs::read_to_string(copy).unwrap(), "# C\n\ntext\n");
            assert_eq!(desk.strip(), "copy *e");
            assert!(!desk.with(|s, _, _| s.tree_queue.needs_editor(id)));
            desk.act(|s, w, cx| s.save_as_dialog(0, None, w, cx));
            desk.vcx.simulate_new_path_selection(|_| None);
            desk.draw();
            assert!(!desk.with(|s, _, _| s.tree_queue.needs_editor(id)));
            desk.act(|s, w, cx| {
                s.save_as_dialog(0, None, w, cx);
                s.close(0, w, cx);
                assert!(!s.tree_queue.needs_editor(id));
            });
            assert_eq!(desk.strip(), "*e", "the open dialog does not hold the tab");
            desk.vcx.simulate_new_path_selection(|_| None);
            desk.draw();
        }

        #[test]
        fn another_editors_running_and_queued_saves_leave_the_front_free() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("owners", &mut cx);
            opens_in_current_tab(true);
            desk.tree("c.md", Press::Plain);
            let [d, e] = ["d.md", "e.md"].map(|name| desk.path(name));
            desk.act(|s, w, cx| {
                let running = s.editor().unwrap().entity_id();
                s.save_active(w, cx);
                assert!(s.tree_queue.needs_editor(running));
                s.open(&d, OpenDisposition::Default, w, cx);
                assert_eq!(s.tabs.len(), 2);
                let queued = s.editor().unwrap().entity_id();
                assert_ne!(running, queued);
                s.save_active(w, cx);
                assert!(s.tree_queue.needs_editor(queued));
                s.open(&e, OpenDisposition::Default, w, cx);
                assert_eq!(s.tabs.len(), 3);
                s.open(&d.with_file_name("b.md"), OpenDisposition::Default, w, cx);
            });
            assert_eq!(desk.strip(), "c d *b");
        }

        #[test]
        fn manual_missing_survives_a_read_error_until_a_copy_is_saved() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("manual", &mut cx);
            opens_in_current_tab(true);
            desk.tree("c.md", Press::Plain);
            let c = desk.path("c.md");
            std::fs::remove_file(&c).unwrap();
            desk.act(|s, w, cx| s.refresh_active_disk(w, cx));
            assert!(desk.with(|s, _, _| s.disk.differs(s.editor().unwrap().entity_id())));
            std::fs::create_dir(&c).unwrap();
            desk.act(|s, w, cx| s.refresh_active_disk(w, cx));
            desk.tree("d.md", Press::Plain);
            assert_eq!(desk.strip(), "c *d");
            let copy = desk.path("rescued.md");
            desk.act(|s, w, cx| s.enqueue_save_as_to(0, &copy, None, None, w, cx));
            assert_eq!(std::fs::read_to_string(copy).unwrap(), "# C\n\ntext\n");
            desk.act(|s, w, cx| s.activate(0, w, cx));
            desk.tree("e.md", Press::Plain);
            assert_eq!(desk.strip(), "*e d");
        }

        #[test]
        fn a_note_gone_or_changed_on_the_disk_keeps_its_tab() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("differs", &mut cx);
            opens_in_current_tab(true);
            desk.tree("c.md", Press::Plain);
            let old = desk.text();
            desk.write("# C\n\nunsaved\n");
            let batch = desk.changed("c.md", "# C\n\nfrom outside\n");
            desk.act(|s, w, cx| s.on_disk_batch(batch, w, cx));
            desk.act(|s, _, cx| {
                let ed = s.editor().unwrap().clone();
                ed.update(cx, |e, cx| e.replace_text_in_memory(old, cx));
                assert!(!ed.read(cx).has_changes());
            });
            desk.tree("d.md", Press::Plain);
            assert_eq!(desk.strip(), "c *d");

            let path = desk.path("d.md");
            std::fs::remove_file(&path).unwrap();
            let change = crate::watch::Change { path, action: crate::watch::Action::Removed };
            let batch = crate::watch::Batch { changes: vec![change], ..Default::default() };
            desk.act(|s, w, cx| s.on_disk_batch(batch, w, cx));
            desk.tree("e.md", Press::Plain);
            assert_eq!(desk.strip(), "c d *e");
        }

        #[test]
        fn back_converts_source_lines_and_blocks_in_both_directions() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("back-mode", &mut cx);
            desk.tree("b.md", Press::Plain);
            for (from, to, at, expected) in [(Mode::Source, Mode::Read, 40, 20), (Mode::Edit, Mode::Source, 20, 40)] {
                desk.mode(from);
                desk.act(|s, _, cx| {
                    let mut here = s.nav_entry(None, cx).unwrap();
                    assert_eq!(here.anchor.in_source, from == Mode::Source);
                    here.anchor.block = at;
                    here.anchor.offset_y = 0.0;
                    let mut next = here.clone();
                    next.anchor.block = 0;
                    s.nav_history.visit(next, Some(here));
                });
                desk.mode(to);
                desk.with(|s, w, cx| {
                    s.travel_history(-1, w, cx);
                    let anchor = s.nav_entry(None, cx).unwrap().anchor;
                    assert_eq!(anchor.in_source, to == Mode::Source);
                    assert_eq!(anchor.block, expected);
                });
            }
        }

        #[test]
        fn unmapped_index_positions_leave_both_views_in_place() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("unmapped", &mut cx);
            let index = desk.path("sub/SUMMARY.md");
            let text = format!("# Contents\n\n<!-- hidden -->\n\n{}", "body\n\n".repeat(80));
            std::fs::write(&index, text).unwrap();
            desk.act(|s, w, cx| s.open(&index, OpenDisposition::Default, w, cx));
            desk.mode(Mode::Read);
            let row = desk.with(|s, w, cx| {
                let ed = s.editor().unwrap().clone();
                ed.update(cx, |e, cx| {
                    let ix = e.index_view.as_ref().unwrap();
                    assert!(crate::indexview::index_slots_ready(ix));
                    let row = ix.item_to_block.iter().position(Option::is_none).unwrap();
                    let mut hidden = e.nav_anchor(None);
                    hidden.in_source = true;
                    hidden.block = 2;
                    assert!(e.anchor_for_mode(&hidden, cx).is_none());
                    e.list.scroll_to(gpui::ListOffset { item_ix: 10, offset_in_item: px(0.0) });
                    let before = e.nav_anchor(None);
                    assert_ne!(before.block, hidden.block);
                    e.restore_nav_anchor(&hidden, w, cx);
                    assert_eq!(e.nav_anchor(None), before);
                    crate::history::NavAnchor { block: row, ..before }
                })
            });
            desk.mode(Mode::Source);
            desk.with(|s, w, cx| {
                let ed = s.editor().unwrap().clone();
                ed.update(cx, |e, cx| {
                    let before = e.nav_anchor(None);
                    assert!(before.in_source);
                    assert_ne!(before.block, row.block);
                    assert!(e.anchor_for_mode(&row, cx).is_none());
                    e.restore_nav_anchor(&row, w, cx);
                    assert_eq!(e.nav_anchor(None), before);
                });
            });
        }

        #[test]
        fn back_waits_for_a_history_only_rename_over_another_note() {
            use crate::watch::{Action, Batch, Change};
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("back-rename", &mut cx);
            opens_in_current_tab(true);
            desk.tree("b.md", Press::Plain);
            let text = desk.text();
            desk.tree("c.md", Press::Plain);
            let [a, b, old] = ["a.md", "b.md", "old.md"].map(|n| desk.path(n));
            std::fs::rename(&a, &old).unwrap();
            std::fs::rename(&b, &a).unwrap();
            std::fs::remove_file(&old).unwrap();
            let batch = Batch {
                changes: vec![
                    Change { path: a.clone(), action: Action::RenamedFrom },
                    Change { path: old.clone(), action: Action::RenamedTo },
                    Change { path: b.clone(), action: Action::RenamedFrom },
                    Change { path: a.clone(), action: Action::RenamedTo },
                    Change { path: old.clone(), action: Action::Removed },
                ],
                renames: vec![(a.clone(), old), (b, a)],
                ..Default::default()
            };
            desk.act(|s, w, cx| {
                s.on_disk_batch(batch, w, cx);
                s.travel_history(-1, w, cx);
            });
            assert_eq!(desk.strip(), "*c");
            assert!(desk.with(|s, _, cx| s.can_navigate(-1, cx)));
            desk.vcx.executor().advance_clock(crate::extsync::RENAME_HOLD);
            desk.draw();
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "*a");
            assert_eq!(desk.text(), text);

            let outside = desk.dir.join("outside");
            std::fs::create_dir(&outside).unwrap();
            let note = outside.join("lone.md");
            std::fs::write(&note, "# Lone\n").unwrap();
            assert!(!desk.with(|s, _, _| s.disk.watches_folder(&outside)));
            desk.act(|s, w, cx| s.open(&note, OpenDisposition::Default, w, cx));
            desk.tree("c.md", Press::Plain);
            assert_eq!(desk.strip(), "*c");
            assert!(desk.with(|s, _, _| s.disk.watches_folder(&outside)));
            desk.act(|s, w, cx| s.close_trashed_tabs(&note, &CaseTwins::read([&note]), w, cx));
            assert!(!desk.with(|s, _, _| s.disk.watches_folder(&outside)));
        }

        #[test]
        fn a_late_history_read_never_overrides_a_new_visit() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("late-back", &mut cx);
            opens_in_current_tab(true);
            desk.tree("a.md", Press::Plain);
            desk.tree("c.md", Press::Plain);
            let d = desk.path("d.md");
            desk.act(|s, w, cx| {
                s.travel_history(-1, w, cx);
                s.open(&d, OpenDisposition::Default, w, cx);
            });
            assert_eq!(desk.strip(), "*d");
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "*c");
            let cursor = desk.with(|s, _, _| s.nav_history.cursor_index());
            opens_in_current_tab(false);
            desk.act(|s, w, cx| {
                s.travel_history(-1, w, cx);
                opens_in_current_tab(true);
            });
            assert_eq!(desk.strip(), "*c");
            assert_eq!(desk.with(|s, _, _| s.nav_history.cursor_index()), cursor);
            let other = desk.dir.join("other");
            std::fs::create_dir(&other).unwrap();
            let roots = desk.with(|s, w, cx| {
                s.travel_history(-1, w, cx);
                let roots = &mut s.tree.as_mut().unwrap().roots;
                let old = roots.clone();
                assert!(roots.add(other));
                old
            });
            desk.draw();
            assert_eq!(desk.strip(), "*c");
            assert_eq!(desk.with(|s, _, _| s.nav_history.cursor_index()), cursor);
            desk.act(|s, w, cx| {
                s.tree.as_mut().unwrap().roots = roots;
                s.travel_history(-1, w, cx);
                let ed = s.editor().unwrap().clone();
                ed.update(cx, |e, cx| e.replace_text_in_memory("mine".into(), cx));
            });
            assert_eq!(desk.strip(), "*c+");
            assert_eq!(desk.with(|s, _, _| s.nav_history.cursor_index()), cursor);
            // A dirty tab cannot give way under either setting. The setting
            // itself must still invalidate a pending forward step.
            desk.act(|s, w, cx| {
                s.travel_history(1, w, cx);
                opens_in_current_tab(false);
            });
            assert_eq!(desk.strip(), "*c+");
            assert_eq!(desk.with(|s, _, _| s.nav_history.cursor_index()), cursor);
            opens_in_current_tab(true);
            std::fs::remove_file(desk.path("a.md")).unwrap();
            desk.act(|s, w, cx| {
                let ed = s.editor().unwrap().clone();
                ed.update(cx, |e, cx| e.replace_text_in_memory(e.saved_text().clone(), cx));
                s.travel_history_with_probe(-1, |path| {
                    if path.parent().is_some() {
                        Err(std::io::ErrorKind::PermissionDenied.into())
                    } else {
                        Ok(true)
                    }
                }, w, cx);
            });
            assert_eq!(desk.strip(), "*c");
            assert_eq!(desk.with(|s, _, _| s.nav_history.cursor_index()), cursor);
            assert!(desk.with(|s, _, cx| s.can_navigate(-1, cx)));
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "*c");
            assert!(!desk.with(|s, _, cx| s.can_navigate(-1, cx)));
        }

        #[test]
        fn generated_page_follows_a_chain_and_is_never_read_as_text() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("generated", &mut cx);
            let [from, middle, to] = ["sub", "middle", "end"].map(|n| desk.path(n));
            desk.act(|s, w, cx| s.open_folder_page(from.clone(), OpenDisposition::Default, w, cx));
            let checks = desk.with(|s, _, _| s.disk.disk_checks);
            std::fs::rename(&from, &middle).unwrap();
            std::fs::rename(&middle, &to).unwrap();
            let batch = crate::watch::Batch {
                renames: vec![(from, middle.clone()), (middle, to.clone())],
                rescan: true,
                ..Default::default()
            };
            desk.act(|s, w, cx| s.on_disk_batch(batch, w, cx));
            desk.vcx.executor().advance_clock(crate::extsync::RENAME_HOLD);
            desk.draw();
            desk.with(|s, _, cx| {
                let ed = s.editor().unwrap();
                assert_eq!(s.active_path(), Some(to.as_path()));
                assert_eq!(ed.read(cx).file, to);
                assert_eq!(ed.read(cx).index_folder_path(), Some(to.clone()));
                assert!(ed.read(cx).is_generated_index());
                assert!(!s.disk.differs(ed.entity_id()));
                assert!(s.nav_history.paths().contains(&to));
                assert_eq!(s.disk.disk_checks, checks);
            });
            desk.act(|s, w, cx| s.new_note(w, cx));
            desk.act(|s, w, cx| s.on_disk_batch(crate::watch::Batch { rescan: true, ..Default::default() }, w, cx));
            assert!(!desk.with(|s, _, _| s.disk.differs(s.editor().unwrap().entity_id())));
            assert_eq!(desk.with(|s, _, _| s.disk.disk_checks), checks);
        }

        #[test]
        fn opening_a_new_index_replaces_the_folder_history_and_parent_watch() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("new-index", &mut cx);
            opens_in_current_tab(true);
            let outside = desk.dir.join("outside");
            let folder = outside.join("chapter");
            std::fs::create_dir_all(&folder).unwrap();
            desk.act(|s, w, cx| s.open_folder_page(folder.clone(), OpenDisposition::Default, w, cx));
            desk.tree("c.md", Press::Plain);
            assert_eq!(desk.strip(), "*c");
            assert!(desk.with(|s, _, _| s.disk.watches_folder(&outside)));
            let index = folder.join("SUMMARY.md");
            std::fs::write(&index, "# Chapter\n").unwrap();
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            desk.with(|s, _, _| {
                assert_eq!(s.active_path(), Some(index.as_path()));
                assert!(s.nav_history.paths().contains(&index));
                assert!(!s.nav_history.paths().contains(&folder));
                assert!(!s.disk.watches_folder(&outside));
                assert!(s.disk.watches_folder(&folder));
            });
            desk.act(|s, w, cx| s.close(0, w, cx));
            desk.with(|s, _, cx| {
                assert!(!s.can_navigate(-1, cx));
                assert!(!s.nav_history.paths().contains(&index));
                assert!(!s.disk.watches_folder(&folder));
            });
        }

        #[test]
        fn back_works_with_no_note_open() {
            let mut cx = TestAppContext::single();
            let mut desk = Desk::new("back-empty", &mut cx);
            opens_in_current_tab(true);
            desk.tree("a.md", Press::Plain);
            desk.tree("c.md", Press::Plain);
            assert_eq!(desk.strip(), "*c");
            desk.act(|s, w, cx| s.close(0, w, cx));
            assert!(desk.with(|s, _, cx| s.can_navigate(-1, cx)));
            desk.act(|s, w, cx| s.travel_history(-1, w, cx));
            assert_eq!(desk.strip(), "*a");
        }

        #[test]
        fn a_replacement_is_kept_in_the_session_and_within_the_limit() {
            let mut cx = TestAppContext::single();
            let _epoch = crate::session::SESSION_EPOCH_TEST.lock().unwrap_or_else(|e| e.into_inner());
            let mut desk = Desk::new("session", &mut cx);
            let notes: Vec<_> = (0..MAX_TABS).map(|n| desk.path(&format!("sub/n{n:03}.md"))).collect();
            for note in &notes {
                std::fs::write(note, "text\n").unwrap();
            }
            desk.act(|s, w, cx| s.open_paths(notes.clone(), w, cx));
            opens_in_current_tab(true);
            // The window's first size settles, which notifies the open note.
            desk.vcx.executor().advance_clock(crate::shell_style::motion::RESIZE_SETTLE);
            desk.draw();
            let d = desk.path("d.md");
            desk.act(|s, w, cx| {
                s.disk.session_on = true;
                s.disk.session_debounce = None;
                s.open(&d, OpenDisposition::Default, w, cx);
                assert!(s.disk.session_debounce.is_some());
            });
            assert_eq!(desk.with(|s, _, _| (s.tabs.len(), s.active, s.toast.is_none())), (MAX_TABS, Some(MAX_TABS - 1), true));
            let session = desk.with(|s, _, cx| s.capture_session(cx)).unwrap();
            assert_eq!(session.tabs.len(), MAX_TABS);
            assert!(session.tabs.last().is_some_and(|tab| same_path(&tab.path, &d)));
            assert!(session.active.as_ref().is_some_and(|path| same_path(path, &d)));
            let path = desk.dir.join("settings.session");
            assert!(!path.exists());
            desk.vcx.executor().advance_clock(std::time::Duration::from_millis(crate::session::DEBOUNCE_MS));
            desk.draw();
            desk.with(|s, _, _| {
                s.disk.session_on = false;
                assert!(s.disk.session_debounce.is_none());
                assert!(!s.disk.session_written.is_empty());
            });
            let loaded = crate::session::Session::load(&path).unwrap();
            assert_eq!(loaded.tabs.len(), MAX_TABS);
            for (tab, original) in loaded.tabs.iter().zip(&notes).take(MAX_TABS - 1) {
                assert!(same_path(&tab.path, original));
            }
            assert!(same_path(&loaded.tabs.last().unwrap().path, &d));
            assert!(loaded.active.is_some_and(|path| same_path(&path, &d)));
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn l3_modal_rules_table() {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/l3-modals.tsv");
        for row in table.lines().skip(1).filter(|row| !row.trim().is_empty()) {
            // A thread of its own for each: what a thread keeps by entity id would
            // otherwise meet the entities of the next app, whose ids start anew.
            let ran = std::thread::scope(|scope| scope.spawn(|| l3_modal_row(row)).join());
            if let Err(panic) = ran {
                std::panic::resume_unwind(panic);
            }
        }
    }

    #[cfg(feature = "shot")]
    fn l3_modal_row(row: &str) {
        use crate::modes::Mode;
        use gpui::{EntityInputHandler as _, Modifiers, TestAppContext};
        use marklore_core::edit::{Caret, TextPath};

        let mut settings = crate::settings::current();
        settings.edit_split = false;
        crate::settings::set(settings);

        let b_text = format!("# Different Heading\n\n{}", "paragraph line\n\n".repeat(80));
        let a_text = format!("```mermaid\ngraph TD\nA-->B\n```\n\n[b](b.md)\n\n{}", "paragraph line\n\n".repeat(80));
        let img_text = format!("![pic](../outside.png)\n\n{}", "paragraph line\n\n".repeat(80));
        let cols: Vec<&str> = row.split('\t').collect();
        let [case, note_col, win_col, toast_col, keys_col, wheel_col] = cols[..] else {
            panic!("bad row: {row:?}");
        };
        let want_note = note_col == "yes";
        let want_win = win_col == "yes";
        let want_toast = toast_col == "yes";
        let want_keys = keys_col == "yes";
        let want_wheel = wheel_col == "yes";
        let is_source_case = case.starts_with("source-");

        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-l3-modals-{case}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        let sub = lib.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let a_path = lib.join("a.md");
        let b_path = lib.join("b.md");
        let img_path = lib.join("img.md");
        let outside_img = dir.join("outside.png");
        std::fs::write(&a_path, &a_text).unwrap();
        std::fs::write(&b_path, &b_text).unwrap();
        std::fs::write(&img_path, &img_text).unwrap();
        std::fs::write(&outside_img, [
            0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
            0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
            0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41,
            0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
            0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
            0x42, 0x60, 0x82,
        ]).unwrap();
        if case == "tree-pick-index-issue" {
            std::fs::write(lib.join("SUMMARY.md"), "- [One](missing1.md)\n- [Two](missing2.md)\n").unwrap();
        } else if case == "tree-ask-index-repair" {
            std::fs::write(lib.join("SUMMARY.md"), "- [One](missing1.md)\n").unwrap();
        }
        let settings_path = dir.join("settings.cfg");

        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::bind_all(cx);
        });
        let style = crate::editor::state_tests::test_style();
        let lib_for_shell = lib.clone();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            let mut s = Shell::new(None, Default::default(), style, "test-l3", 18, settings_path, w, cx);
            s.sidebar_visible = true;
            let mut roots = crate::settings::LibraryRoots::default();
            roots.add(lib_for_shell);
            let mut tree = crate::tree::Tree::new(roots, cx);
            tree.refresh_all(cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        let (tid0, ed0) = vcx.update(|w, cx| {
            w.activate_window();
            shell.update(cx, |s, cx| {
                let open_first = if case == "editor-image-grant" { img_path.clone() } else { a_path.clone() };
                s.open_paths(vec![open_first, b_path.clone()], w, cx);
                assert_eq!(s.tabs.len(), 2, "{case}");
                for tab in &s.tabs {
                    if let Some(ed) = tab.editor() {
                        ed.update(cx, |e, cx| {
                            e.set_mode(Mode::Edit, w, cx);
                            if e.doc.blocks.len() > 2 {
                                e.move_to(Caret { path: TextPath::top(2), at: 0 }, false, cx);
                            }
                        });
                    }
                }
                s.activate_with_reveal(0, true, w, cx);
                (s.tabs[0].id, s.tabs[0].editor().cloned().unwrap())
            })
        });
        let pump = |vcx: &mut gpui::VisualTestContext| {
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
        };
        let wait_until = |vcx: &mut gpui::VisualTestContext, label: &str, pred: &dyn Fn(&mut gpui::VisualTestContext) -> bool| {
            for _ in 0..80 {
                if pred(vcx) {
                    return;
                }
                vcx.executor().advance_clock(std::time::Duration::from_millis(20));
                vcx.run_until_parked();
                vcx.update(|w, cx| w.draw(cx).clear(cx));
            }
            assert!(pred(vcx), "{case}: timed out waiting for {label}");
        };
        pump(vcx);

        if is_source_case {
            vcx.update(|w, cx| ed0.update(cx, |e, cx| e.set_mode(Mode::Source, w, cx)));
            pump(vcx);
        }

        let trigger_reload_disk = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| {
                if is_source_case {
                    let src = ed0.read(cx).modes.source.clone().unwrap();
                    src.update(cx, |v, cx| v.replace_text_in_range(None, "EDIT\n", w, cx));
                } else {
                    ed0.update(cx, |e, cx| e.paste_text("EDIT\n", cx));
                }
            });
            std::fs::write(&a_path, format!("external\n\n{a_text}")).unwrap();
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.refresh_tab_disk(0, w, cx)));
            wait_until(vcx, "disk conflict", &|vcx| {
                vcx.update(|_, cx| shell.read(cx).active_conflict().is_some())
            });
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.conflict_load(w, cx)));
        };

        match case {
            "none" => {}
            "settings" => {
                vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_settings(None, w, cx)));
            }
            "close-confirm" | "source-close-confirm" => {
                vcx.update(|w, cx| shell.update(cx, |s, cx| s.confirm(tid0, AfterClose::Tab, w, cx)));
            }
            "quit-prompt" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| s.open_quit_prompt(crate::session::QuitPrompt::Dirty, w, cx));
                });
            }
            "quit-prompt-write-error" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.open_quit_prompt(
                            crate::session::QuitPrompt::WriteError { error: "disk full".into(), dirty: true },
                            w,
                            cx,
                        );
                    });
                });
            }
            "quit-prompt-access" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.open_quit_prompt(crate::session::QuitPrompt::AccessNotInForce, w, cx);
                    });
                });
            }
            "showcase-prompt" => {
                let prompt = crate::showcase::ShowcasePrompt {
                    lang: marklore_core::showcase::ShowcaseLang::En,
                    parent: dir.clone(),
                    existing: dir.join("ex"),
                    next_copy: dir.join("next"),
                    reason: marklore_core::showcase::ConflictReason::Foreign,
                };
                vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_showcase_prompt(prompt, w, cx)));
            }
            "group-dialog" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.open_group_dialog(crate::tabbar_ext::GroupDialogMode::CreateForTab(tid0), w, cx);
                    });
                });
            }
            "group-dialog-edit" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.open_group_dialog(crate::tabbar_ext::GroupDialogMode::CreateForTab(tid0), w, cx);
                        if let Some(inp) = s.tab_ext.group_input.clone() {
                            inp.update(cx, |i, cx| i.set_text("GroupA", cx));
                        }
                        s.submit_group_dialog(w, cx);
                        let gid = s.tab_groups[0].id.clone();
                        s.open_group_dialog(crate::tabbar_ext::GroupDialogMode::EditGroup(gid), w, cx);
                    });
                });
            }
            "multi-export" => {
                vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_multi_export_picker(w, cx)));
            }
            "tree-confirm-trash" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.tree.as_mut().unwrap().selected_row = Some(b_path.clone());
                        s.trigger_tree_trash(w, cx);
                    });
                });
            }
            "tree-ask-create-index" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        crate::treedialogs::open_create_index_for_editor(s, sub.clone(), ed0.entity_id(), w, cx);
                    });
                });
            }
            "tree-pick-folder" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        let target = s.tree_target_for_row(&b_path, false, cx).expect("b.md tree target");
                        s.enqueue_tree_op(crate::treedialogs::TreeOpJob::OpenPickFolder { target }, w, cx);
                    });
                });
                wait_until(vcx, "PickFolder", &|vcx| {
                    vcx.update(|_, cx| matches!(shell.read(cx).tree_dialog, Some(crate::treedialogs::TreeDialog::PickFolder { .. })))
                });
            }
            "tree-ask-links" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.open_name_prompt(
                            crate::treedialogs::NamePromptKind::Rename {
                                old_name: "b.md".into(),
                                is_dir: false,
                            },
                            lib.clone(),
                            "b.md",
                            w,
                            cx,
                        );
                        s.tree_input.update(cx, |inp, cx| inp.set_text("b-renamed.md", cx));
                        s.submit_tree_dialog(w, cx);
                    });
                });
                wait_until(vcx, "AskLinks", &|vcx| {
                    vcx.update(|_, cx| matches!(shell.read(cx).tree_dialog, Some(crate::treedialogs::TreeDialog::AskLinks { .. })))
                });
            }
            "tree-ask-unify" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.start_unify_note(&b_path, w, cx);
                    });
                });
                wait_until(vcx, "AskUnify", &|vcx| {
                    vcx.update(|_, cx| matches!(shell.read(cx).tree_dialog, Some(crate::treedialogs::TreeDialog::AskUnify { .. })))
                });
            }
            "tree-pick-index-issue" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.enqueue_tree_op(
                            crate::treedialogs::TreeOpJob::StartRepairIndex { folder: lib.clone() },
                            w,
                            cx,
                        );
                    });
                });
                wait_until(vcx, "PickIndexIssue", &|vcx| {
                    vcx.update(|_, cx| matches!(shell.read(cx).tree_dialog, Some(crate::treedialogs::TreeDialog::PickIndexIssue { .. })))
                });
            }
            "tree-ask-index-repair" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.enqueue_tree_op(
                            crate::treedialogs::TreeOpJob::StartRepairIndex { folder: lib.clone() },
                            w,
                            cx,
                        );
                    });
                });
                wait_until(vcx, "AskIndexRepair", &|vcx| {
                    vcx.update(|_, cx| matches!(shell.read(cx).tree_dialog, Some(crate::treedialogs::TreeDialog::AskIndexRepair { .. })))
                });
            }
            "peek-external-link" => {
                let peek = vcx.update(|_, cx| shell.read(cx).note_peek().clone());
                vcx.update(|w, cx| {
                    peek.update(cx, |pk, cx| pk.confirm_external_link("https://example.com".into(), w, cx));
                });
            }
            "peek-image-grant" => {
                let peek = vcx.update(|_, cx| shell.read(cx).note_peek().clone());
                let lib_for_peek = lib.clone();
                let img_for_peek = img_path.clone();
                vcx.update(|_, cx| {
                    peek.update(cx, |pk, cx| {
                        pk.request(
                            crate::linkpreview::PeekRequest {
                                path: img_for_peek,
                                library_root: Some(lib_for_peek),
                                location: crate::linkpreview::PeekLocation::Top,
                                placement: crate::linkpreview::PeekPlacement::InlineRect(gpui::Bounds::new(
                                    gpui::point(px(100.0), px(100.0)),
                                    gpui::size(px(100.0), px(24.0)),
                                )),
                                trigger: crate::linkpreview::PeekTrigger::Explicit,
                                source: crate::linkpreview::PeekSourceKind::ProseLink { href: "img.md".into() },
                                return_focus: None,
                                step: None,
                                on_open: None,
                                above_modal: false,
                                live_doc: None,
                            },
                            cx,
                        );
                    });
                });
                wait_until(vcx, "peek image grant target", &|vcx| {
                    vcx.update(|w, cx| {
                        peek.update(cx, |pk, cx| pk.script_image_grant("../outside.png", w, cx).is_ok())
                    })
                });
            }
            "editor-modal" => {
                vcx.update(|w, cx| {
                    ed0.update(cx, |e, cx| {
                        e.open_dialog(
                            crate::dialog::ModalDialog {
                                title: "T".into(),
                                message: "M".into(),
                                buttons: Vec::new(),
                                default_ix: 0,
                                cancel_ix: 0,
                            },
                            w,
                            cx,
                        );
                    });
                });
            }
            "editor-external-link" => {
                vcx.update(|w, cx| {
                    ed0.update(cx, |e, cx| {
                        e.open_resolved_link(
                            crate::links::ResolvedLink::Web("https://example.com".into()),
                            OpenDisposition::Default,
                            w,
                            cx,
                        );
                    });
                });
            }
            "editor-image-grant" => {
                wait_until(vcx, "editor image grant target", &|vcx| {
                    vcx.update(|w, cx| {
                        ed0.update(cx, |e, cx| e.script_image_grant("../outside.png", w, cx).is_ok())
                    })
                });
            }
            "editor-reload-disk" | "source-editor-reload-disk" => {
                trigger_reload_disk(vcx);
            }
            "editor-keep-window" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.disk.kept_session = Some(crate::session::Session::default());
                        s.ask_keep_window(w, cx);
                    });
                });
            }
            "repair-dialog" => {
                vcx.update(|w, cx| {
                    ed0.update(cx, |e, cx| e.open_repair_dialog("missing.md".into(), w, cx));
                });
            }
            "diagram-viewer" => {
                vcx.update(|w, cx| {
                    ed0.update(cx, |e, cx| e.open_diagram_viewer(&TextPath::top(0), w, cx).unwrap());
                });
                wait_until(vcx, "diagram viewer compiled", &|vcx| {
                    vcx.update(|_, cx| !ed0.read(cx).viewer_is_loading())
                });
            }
            "toolbar-form" => {
                vcx.update(|w, cx| {
                    ed0.update(cx, |e, cx| e.open_table_form(w, cx));
                });
            }
            "tree-rename" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.open_name_prompt(
                            crate::treedialogs::NamePromptKind::Rename {
                                old_name: "b.md".into(),
                                is_dir: false,
                            },
                            lib.clone(),
                            "b.md",
                            w,
                            cx,
                        );
                    });
                });
            }
            "settings-plus-confirm-close-settings" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.open_settings(None, w, cx);
                        s.confirm(tid0, AfterClose::Tab, w, cx);
                        s.close_settings(w, cx);
                    });
                });
            }
            "settings-plus-confirm-close-confirm" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.open_settings(None, w, cx);
                        s.confirm(tid0, AfterClose::Tab, w, cx);
                        s.answer(crate::shell::Choice::Cancel, w, cx);
                    });
                });
            }
            "settings-after-tab-switch" => {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        s.open_settings(None, w, cx);
                        s.activate_with_reveal(1, true, w, cx);
                    });
                });
            }
            other => panic!("unknown l3-modals case: {other}"),
        }

        pump(vcx);

        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().unwrap());
        let src_ent = vcx.update(|_, cx| ed.read(cx).modes.source.clone());
        let (before_scroll, pos, before_viewer, before_text, before_mode) = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.show_toast("shell-toast", false, cx);
                assert_eq!(s.has_l3_modal(cx), want_win, "{case}: window_blocked");
                assert_eq!(s.render_shell_toast(cx).is_none(), want_toast, "{case}: shell toast");
                assert_eq!(s.blocks_shell_keys(cx), want_keys, "{case}: blocks_shell_keys");
            });
            ed.update(cx, |e, cx| {
                e.show_toast("editor-toast", cx);
                assert_eq!(e.has_l3_modal(), want_note, "{case}: note_blocked");
                assert_eq!(e.image_editing(), !want_note, "{case}: image_editing");
                assert_eq!(e.render_toast(cx).is_none(), want_toast, "{case}: editor toast");
                if is_source_case {
                    let s = src_ent.as_ref().unwrap().read(cx);
                    (
                        s.list.logical_scroll_top(),
                        s.list.viewport_bounds().center(),
                        e.viewer_state(w),
                        s.buf.text.clone(),
                        e.modes.mode,
                    )
                } else {
                    (
                        e.list.logical_scroll_top(),
                        e.list.viewport_bounds().center(),
                        e.viewer_state(w),
                        e.note_text(),
                        e.modes.mode,
                    )
                }
            })
        });

        vcx.simulate_mouse_move(pos, None, Modifiers::none());
        vcx.simulate_event(gpui::ScrollEvent {
            position: pos,
            delta: gpui::ScrollDelta::Lines(gpui::point(0.0, -3.0)),
            ..Default::default()
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let cur_scroll = if is_source_case {
                src_ent.as_ref().unwrap().read(cx).list.logical_scroll_top()
            } else {
                ed.read(cx).list.logical_scroll_top()
            };
            assert_eq!(cur_scroll == before_scroll, want_wheel, "{case}: wheel_stopped (lines)");
            if case == "diagram-viewer" {
                assert_ne!(before_viewer.as_deref(), Some("loading"), "{case}: viewer compiled");
                assert_ne!(ed.read(cx).viewer_state(w), before_viewer, "{case}: viewer takes wheel");
            }
        });

        let after_lines_scroll = vcx.update(|_, cx| {
            if is_source_case {
                src_ent.as_ref().unwrap().read(cx).list.logical_scroll_top()
            } else {
                ed.read(cx).list.logical_scroll_top()
            }
        });
        vcx.simulate_event(gpui::ScrollEvent {
            position: pos,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-60.0))),
            ..Default::default()
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let cur_scroll = if is_source_case {
                src_ent.as_ref().unwrap().read(cx).list.logical_scroll_top()
            } else {
                ed.read(cx).list.logical_scroll_top()
            };
            assert_eq!(cur_scroll == after_lines_scroll, want_wheel, "{case}: wheel_stopped (pixels)");
        });

        if want_note {
            vcx.update(|w, cx| {
                if is_source_case {
                    let s = src_ent.as_ref().unwrap();
                    let fh = s.read(cx).focus.clone();
                    w.focus(&fh, cx);
                    s.update(cx, |v, cx| v.replace_text_in_range(None, "Z", w, cx));
                    assert_eq!(s.read(cx).buf.text, before_text, "{case}: source typing blocked");
                } else {
                    ed.update(cx, |e, cx| {
                        let fh = e.focus.clone();
                        w.focus(&fh, cx);
                        e.replace_text_in_range(None, "Z", w, cx);
                        assert_eq!(e.note_text(), before_text, "{case}: typing blocked");
                    });
                }
            });
            let mode_key = if is_source_case { "ctrl-1" } else { "ctrl-3" };
            vcx.simulate_keystrokes(mode_key);
            vcx.simulate_keystrokes("ctrl-tab");
            vcx.simulate_keystrokes("ctrl-r");
            vcx.simulate_keystrokes("backspace");
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.modes.mode, before_mode, "{case}: mode key blocked");
                if case == "diagram-viewer" {
                    assert!(e.diagram_viewer.is_some(), "{case}: viewer stays open under ctrl-3");
                }
            });
        }

        if case == "toolbar-form" {
            let form_b = vcx.update(|_, cx| ed.read(cx).toolbar_form_bounds()).expect("toolbar form bounds");
            // On the page: a press on a button beside it would also do what the button does.
            let page = vcx.update(|_, cx| ed.read(cx).list.viewport_bounds());
            let outside = gpui::point(page.center().x, page.bottom() - px(20.0));
            assert!(!form_b.contains(&outside), "{case}: outside point");
            vcx.simulate_mouse_down(outside, MouseButton::Left, Modifiers::none());
            vcx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
            vcx.run_until_parked();
            assert!(vcx.update(|_, cx| ed.read(cx).toolbar.form.is_none()), "{case}: outside click closes L2 form");
        }

        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let before_active = s.active;
                s.cycle(false, w, cx);
                assert_eq!(s.active == before_active, want_keys, "{case}: shortcuts_stopped");
            });
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    fn make_modal_test_window<'a>(
        label: &str,
        cx: &'a mut gpui::TestAppContext,
        setup_files: impl FnOnce(&Path, &Path),
    ) -> (PathBuf, PathBuf, gpui::Entity<Shell>, &'a mut gpui::VisualTestContext) {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-modal-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        setup_files(&dir, &lib);
        let settings_path = dir.join("settings.cfg");
        let mut settings = crate::settings::current();
        settings.edit_split = false;
        crate::settings::set(settings);
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::bind_all(cx);
        });
        let style = crate::editor::state_tests::test_style();
        let lib_for_shell = lib.clone();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            let mut s = Shell::new(None, Default::default(), style, "test-modal", 18, settings_path, w, cx);
            s.sidebar_visible = true;
            let mut roots = crate::settings::LibraryRoots::default();
            roots.add(lib_for_shell);
            let mut tree = crate::tree::Tree::new(roots, cx);
            tree.refresh_all(cx);
            s.tree = Some(tree);
            s
        });
        vcx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        vcx.update(|w, _| w.activate_window());
        vcx.run_until_parked();
        (dir, lib, shell, vcx)
    }

    #[cfg(feature = "shot")]
    #[test]
    fn modal_stack_closing_order_and_focus_restoration() {
        use crate::modes::Mode;
        use gpui::TestAppContext;

        let mut cx = TestAppContext::single();
        let (dir, lib, shell, vcx) = make_modal_test_window("stack-focus", &mut cx, |_, lib| {
            std::fs::write(lib.join("a.md"), "# Alpha\n\nBody text.\n").unwrap();
            std::fs::write(lib.join("b.md"), "# Beta\n\nMore text.\n").unwrap();
            std::fs::write(lib.join("SUMMARY.md"), "# Dir\n\n- [Alpha](a.md)\n").unwrap();
        });
        let a_path = lib.join("a.md");
        let b_path = lib.join("b.md");
        let idx_path = lib.join("SUMMARY.md");

        let (tid0, ed0) = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![a_path.clone(), b_path.clone()], w, cx);
                // Opening b activated the second tab. Find and Source below belong to the first.
                s.select_tab(0, w, cx);
                assert_eq!(s.editor(), s.tabs[0].editor());
                (s.tabs[0].id, s.tabs[0].editor().cloned().unwrap())
            })
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        // (a) Library tree focus restored after closing CloseConfirm then Settings.
        let tree_fh = vcx.update(|w, cx| {
            let fh = shell.read(cx).tree.as_ref().unwrap().focus.clone();
            w.focus(&fh, cx);
            shell.update(cx, |s, cx| {
                s.open_settings(None, w, cx);
                s.confirm(tid0, AfterClose::Tab, w, cx);
            });
            fh
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(shell.read(cx).dialog_focus.handle.is_focused(w), "top CloseConfirm owns focus");
            shell.update(cx, |s, cx| s.answer(crate::shell::Choice::Cancel, w, cx));
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(shell.read(cx).settings_focus_handle().is_focused(w), "remaining Settings owns focus");
            shell.update(cx, |s, cx| s.close_settings(w, cx));
        });
        vcx.run_until_parked();
        assert!(vcx.update(|w, _| tree_fh.is_focused(w)), "tree focus restored");

        // (b) Find input focus restored after Settings closes.
        let find_fh = vcx.update(|w, cx| {
            ed0.update(cx, |e, cx| {
                e.open_find(w, cx);
                let fh = e.find_input.read(cx).focus_handle(cx);
                w.focus(&fh, cx);
                fh
            })
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_settings(None, w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_settings(w, cx)));
        vcx.run_until_parked();
        assert!(vcx.update(|w, _| find_fh.is_focused(w)), "find input focus restored");

        // (c) Source pane focus restored after Settings closes.
        let src_fh = vcx.update(|w, cx| {
            ed0.update(cx, |e, cx| {
                e.close_find(w, cx);
                e.set_mode(Mode::Source, w, cx);
                let fh = e.modes.source_focus.clone().unwrap();
                w.focus(&fh, cx);
                fh
            })
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_settings(None, w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_settings(w, cx)));
        vcx.run_until_parked();
        assert!(vcx.update(|w, _| src_fh.is_focused(w)), "source pane focus restored");

        // (d) Fallback to active note when saved pre-modal control (tree) is hidden.
        let ed_fh = vcx.update(|w, cx| {
            ed0.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
            w.focus(&tree_fh, cx);
            shell.update(cx, |s, cx| {
                s.open_settings(None, w, cx);
                s.sidebar_visible = false;
                s.close_settings(w, cx);
            });
            ed0.read(cx).focus.clone()
        });
        vcx.run_until_parked();
        assert!(vcx.update(|w, _| !tree_fh.is_focused(w) && ed_fh.is_focused(w)), "fallback to active note when tree hidden");

        // (e) Index title rename field: focus returns to the note when closing modal ends/keeps edit.
        let idx_ed = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![idx_path.clone()], w, cx);
                let ed = s.editor().cloned().unwrap();
                ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
                ed
            })
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let row_pos = vcx.update(|_, cx| {
            idx_ed.read(cx).index_view.as_ref().and_then(|ix| ix.shot_bounds.borrow().rows.values().next().map(|b| b.center()))
        });
        if let Some(pos) = row_pos {
            vcx.simulate_mouse_move(pos, None, gpui::Modifiers::none());
            vcx.simulate_mouse_down(pos, MouseButton::Left, gpui::Modifiers::none());
            vcx.simulate_mouse_up(pos, MouseButton::Left, gpui::Modifiers::none());
            vcx.simulate_keystrokes("f2");
            vcx.run_until_parked();
            let title_fh = vcx.update(|_, cx| {
                idx_ed.read(cx).title_edit().map(|te| te.input().read(cx).focus_handle(cx))
            });
            if let Some(tfh) = title_fh {
                vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_settings(None, w, cx)));
                vcx.run_until_parked();
                vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_settings(w, cx)));
                vcx.run_until_parked();
                let idx_focus = vcx.update(|_, cx| idx_ed.read(cx).focus.clone());
                assert!(vcx.update(|w, _| tfh.is_focused(w) || idx_focus.is_focused(w)), "index title or note focus valid after close");
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn diagram_viewer_blocks_mode_switch_keeps_zoom_and_restores_focus() {
        use crate::modes::Mode;
        use gpui::TestAppContext;
        use marklore_core::edit::TextPath;

        let mut cx = TestAppContext::single();
        let (dir, lib, shell, vcx) = make_modal_test_window("diagram-viewer", &mut cx, |_, lib| {
            std::fs::write(lib.join("d.md"), "```mermaid\ngraph TD\nA-->B\n```\n\nBody.\n").unwrap();
        });
        let ed = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![lib.join("d.md")], w, cx);
                let ed = s.editor().cloned().unwrap();
                ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
                ed
            })
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let orig_focus = vcx.update(|w, cx| {
            let fh = ed.read(cx).focus.clone();
            w.focus(&fh, cx);
            ed.update(cx, |e, cx| e.open_diagram_viewer(&TextPath::top(0), w, cx).unwrap());
            fh
        });
        for _ in 0..80 {
            if vcx.update(|_, cx| !ed.read(cx).viewer_is_loading()) {
                break;
            }
            vcx.executor().advance_clock(std::time::Duration::from_millis(20));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        }
        let (before_viewer, pos) = vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(!e.viewer_is_loading());
            (e.viewer_state(w), e.list.viewport_bounds().center())
        });
        vcx.simulate_keystrokes("ctrl-3");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.modes.mode, Mode::Edit, "ctrl-3 blocked under diagram viewer");
            assert!(e.diagram_viewer.is_some(), "viewer stays open");
        });
        vcx.simulate_event(gpui::ScrollEvent {
            position: pos,
            delta: gpui::ScrollDelta::Lines(gpui::point(0.0, -3.0)),
            ..Default::default()
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert_ne!(ed.read(cx).viewer_state(w), before_viewer, "wheel zooms viewer");
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(ed.read(cx).diagram_viewer.is_none(), "escape closes viewer");
            assert!(orig_focus.is_focused(w), "focus restored to editor");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn failed_save_from_confirm_reopens_confirm_with_synced_state_and_focus() {
        use crate::modes::Mode;
        use gpui::TestAppContext;

        let mut cx = TestAppContext::single();
        let (dir, lib, shell, vcx) = make_modal_test_window("reopen-confirm", &mut cx, |_, lib| {
            std::fs::write(lib.join("a.md"), "# A\n\nOriginal.\n").unwrap();
        });
        let a_path = lib.join("a.md");
        let (tid0, ed0) = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![a_path.clone()], w, cx);
                let ed = s.tabs[0].editor().cloned().unwrap();
                ed.update(cx, |e, cx| {
                    e.set_mode(Mode::Edit, w, cx);
                    e.paste_text("Dirty", cx);
                });
                (s.tabs[0].id, ed)
            })
        });
        vcx.run_until_parked();
        // Replacing the target file with a directory makes saving fail on Windows and Linux alike.
        std::fs::remove_file(&a_path).unwrap();
        std::fs::create_dir(&a_path).unwrap();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.confirm(tid0, AfterClose::Tab, w, cx);
                s.answer(crate::shell::Choice::Save, w, cx);
            });
        });
        for _ in 0..80 {
            if vcx.update(|_, cx| shell.read(cx).pending.is_some()) {
                break;
            }
            vcx.executor().advance_clock(std::time::Duration::from_millis(20));
            vcx.run_until_parked();
        }
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.pending.is_some(), "confirm reopened on save failure");
            assert!(s.message.is_some(), "save failure message shown in confirm");
            assert!(s.has_l3_modal(cx), "shell modal state synced");
            assert!(ed0.read(cx).shell_modal_open(), "editor shell_modal_open synced");
            assert!(s.dialog_focus.handle.is_focused(w), "reopened confirm owns keyboard");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tree_drag_cancelled_when_settings_opens() {
        use gpui::{Modifiers, TestAppContext};

        let mut cx = TestAppContext::single();
        let (dir, lib, shell, vcx) = make_modal_test_window("tree-drag", &mut cx, |_, lib| {
            std::fs::write(lib.join("a.md"), "# A\n").unwrap();
            std::fs::write(lib.join("b.md"), "# B\n").unwrap();
            std::fs::create_dir_all(lib.join("sub")).unwrap();
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let (b_pos, sub_pos) = vcx.update(|_, cx| {
            let tree = shell.read(cx).tree.as_ref().unwrap();
            let b = tree.row_bounds.borrow()[&lib.join("b.md")].center();
            let s = tree.row_bounds.borrow()[&lib.join("sub")].center();
            (b, s)
        });
        vcx.simulate_mouse_down(b_pos, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(sub_pos, Some(MouseButton::Left), Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).tree.as_ref().unwrap().is_dragging()), "drag started before Settings");
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_settings(None, w, cx)));
        vcx.run_until_parked();
        vcx.simulate_mouse_up(sub_pos, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(!s.tree.as_ref().unwrap().is_dragging(), "drag cleared");
            assert!(s.tree_dialog.is_none(), "no move dialog committed");
            assert!(lib.join("b.md").exists(), "file not moved");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn source_mode_blocked_under_dialog_and_draws_editor_confirm_with_full_scrim() {
        use crate::modes::Mode;
        use gpui::{EntityInputHandler as _, TestAppContext};

        let mut cx = TestAppContext::single();
        let (dir, lib, shell, vcx) = make_modal_test_window("source-scrim", &mut cx, |_, lib| {
            std::fs::write(lib.join("s.md"), "line\n\n".repeat(60)).unwrap();
        });
        let ed = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![lib.join("s.md")], w, cx);
                let ed = s.editor().cloned().unwrap();
                ed.update(cx, |e, cx| e.set_mode(Mode::Source, w, cx));
                ed
            })
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let src = vcx.update(|_, cx| ed.read(cx).modes.source.clone().unwrap());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.open_dialog(
                    crate::dialog::ModalDialog {
                        title: "Confirm".into(),
                        message: "Body".into(),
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
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let scrim = vcx.debug_bounds("dialog-scrim").expect("editor confirm scrim in Source mode");
        assert_eq!(scrim.size, gpui::size(px(1280.0), px(800.0)), "scrim covers full viewport");
        let (before_text, before_scroll, pos) = vcx.update(|_, cx| {
            let s = src.read(cx);
            (s.buf.text.clone(), s.list.logical_scroll_top(), s.list.viewport_bounds().center())
        });
        vcx.simulate_event(gpui::ScrollEvent {
            position: pos,
            delta: gpui::ScrollDelta::Lines(gpui::point(0.0, -3.0)),
            ..Default::default()
        });
        vcx.update(|w, cx| {
            src.update(cx, |v, cx| v.replace_text_in_range(None, "Z", w, cx));
        });
        vcx.simulate_keystrokes("ctrl-b");
        vcx.simulate_keystrokes("ctrl-s");
        vcx.simulate_keystrokes("ctrl-1");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = src.read(cx);
            assert_eq!(s.buf.text, before_text, "source typing and format blocked");
            assert_eq!(s.list.logical_scroll_top(), before_scroll, "source wheel blocked");
            assert_eq!(ed.read(cx).modes.mode, Mode::Source, "mode switch blocked");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn repair_dialog_arrows_step_candidates_and_blocks_peek_insert_link() {
        use crate::modes::Mode;
        use gpui::TestAppContext;

        let mut cx = TestAppContext::single();
        let (dir, lib, shell, vcx) = make_modal_test_window("repair-arrows", &mut cx, |_, lib| {
            std::fs::create_dir_all(lib.join("sub1")).unwrap();
            std::fs::create_dir_all(lib.join("sub2")).unwrap();
            std::fs::write(lib.join("a.md"), "First paragraph.\n\n[broken](target.md)\n").unwrap();
            std::fs::write(lib.join("sub1/target.md"), "# T1\n").unwrap();
            std::fs::write(lib.join("sub2/target.md"), "# T2\n").unwrap();
        });
        let a_path = lib.join("a.md");
        let lib_idx = vcx.update(|_, cx| cx.new(|cx| crate::backlinks::LibraryIndex::new(vec![lib.clone()], vec![], cx)));
        let ed = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![a_path.clone()], w, cx);
                let ed = s.editor().cloned().unwrap();
                ed.update(cx, |e, cx| {
                    e.set_mode(Mode::Edit, w, cx);
                    e.attach_library_index(lib_idx.clone(), cx);
                });
                ed
            })
        });
        for _ in 0..80 {
            let ready = vcx.update(|_, cx| {
                lib_idx.read(cx).repair_options_for_dialog(&a_path, "target.md").0.is_some_and(|o| o.candidates.len() >= 2)
            });
            if ready {
                break;
            }
            vcx.executor().advance_clock(std::time::Duration::from_millis(20));
            vcx.run_until_parked();
        }
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_repair_dialog("target.md".into(), w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let scrim = vcx.debug_bounds("dialog-scrim").expect("repair dialog scrim");
        assert_eq!(scrim.size, gpui::size(px(1280.0), px(800.0)), "repair scrim covers full viewport");
        let (sel0, caret0) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(!e.can_insert_link_at_caret(), "preview card insert link blocked under repair dialog");
            (e.backlinks.repair_dialog.as_ref().unwrap().selected, e.caret.clone())
        });
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_ne!(e.backlinks.repair_dialog.as_ref().unwrap().selected, sel0, "down steps candidate");
            assert_eq!(e.caret, caret0, "editor caret unchanged");
        });
        vcx.simulate_keystrokes("up");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.backlinks.repair_dialog.as_ref().unwrap().selected, sel0, "up steps candidate back");
            assert_eq!(e.caret, caret0, "editor caret unchanged");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn batch_close_cleared_when_modal_intervenes() {
        use gpui::TestAppContext;

        let mut cx = TestAppContext::single();
        let (dir, lib, shell, vcx) = make_modal_test_window("batch-close", &mut cx, |_, lib| {
            std::fs::write(lib.join("a.md"), "# A\n").unwrap();
            std::fs::write(lib.join("b.md"), "# B\n").unwrap();
        });
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![lib.join("a.md"), lib.join("b.md")], w, cx);
                s.tab_ext.pending_batch_close.push_back(s.tabs[1].id);
                s.open_settings(None, w, cx);
            });
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).tab_ext.pending_batch_close.is_empty()), "batch close cleared on Settings open");
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_settings(w, cx)));
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tabs.len()), 2, "stale batch close does not resume");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn second_instance_keeps_keyboard_on_open_modal() {
        use gpui::TestAppContext;

        let mut cx = TestAppContext::single();
        let (dir, lib, shell, vcx) = make_modal_test_window("second-inst", &mut cx, |_, lib| {
            std::fs::write(lib.join("a.md"), "# A\n").unwrap();
        });
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![lib.join("a.md")], w, cx);
                s.open_settings(None, w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(shell.read(cx).settings_focus_handle().is_focused(w));
            shell.update(cx, |s, cx| s.handle_second_instance(Vec::new(), false, w, cx));
        });
        vcx.run_until_parked();
        assert!(vcx.update(|w, cx| shell.read(cx).settings_focus_handle().is_focused(w)), "second instance keeps focus on Settings");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
