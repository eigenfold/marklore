//! Window ownership of the library and its live note editors.
//! Sidebar/editor split adapted from Quiet.md src/app.rs. Copyright (c) 2026
//! s1dashu. MIT, see THIRD_PARTY.md.
use std::path::{Path, PathBuf};
use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Entity, FocusHandle, KeyBinding, KeyDownEvent, MouseButton, NavigationDirection, ScrollHandle, Window, actions, div, px};
use marklore_core::i18n::{t, tf};

use crate::{appshell::Opener, dialog::{ButtonTone, DialogButton, DialogFocus, ModalDialog}, editor::{Editor, OpenDisposition, OpenTarget},
    find::{FindInput, SearchEvent},
    history::{HardwareNavDedup, NavBack, NavBackHardware, NavEntry, NavForward, NavForwardHardware, NavTarget, NavigationHistory},
    outline::{OutlineView, compute_spy_current, dock_container, outline_panel_section, toggle_button as outline_toggle_button},
    settings::{LibraryPlacement, OutlinePlacement, Settings},
    settings_ui::{OpenSelect, PageId, SettingsPanelState, apply_setting_kv, row_select_options, search_rows},
    tabs::{self, Tab, TabBody, TabId}, textblock::TextStyle, theme::Theme, tree::{self, Tree},
    treedialogs::{ShellToast, TreeDialog, TreeMenuState}};

actions!(library_shell, [NextTab, PreviousTab, CloseTab, OpenSettings]);

/// Not there, while its drive or share is.
fn is_deleted(path: &Path, probe: fn(&Path) -> std::io::Result<bool>) -> bool {
    matches!(probe(path), Ok(false))
        && path.ancestors().last().is_some_and(|root| matches!(probe(root), Ok(true)))
}

pub fn bind_keys(cx: &mut App) {
    crate::propcard::ensure_keys_bound(cx);
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-tab", NextTab, Some("Library")),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, Some("Library")),
        KeyBinding::new("ctrl-w", CloseTab, Some("Library")),
        KeyBinding::new("ctrl-,", OpenSettings, None),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DockPanels {
    pub library: bool,
    pub outline: bool,
}

impl DockPanels {
    pub(crate) const fn is_empty(self) -> bool {
        !self.library && !self.outline
    }
}

/// Which panels stand in the left (`[0]`) and right (`[1]`) docks.
/// When both panels share one side, the library stands above the outline
/// in one column (`render_dock`); a hidden panel is omitted.
pub(crate) fn dock_sides(
    library: LibraryPlacement,
    show_library: bool,
    outline: OutlinePlacement,
    show_outline: bool,
) -> [DockPanels; 2] {
    let mut sides = [DockPanels { library: false, outline: false }; 2];
    if show_library {
        match library {
            LibraryPlacement::Left => sides[0].library = true,
            LibraryPlacement::Right => sides[1].library = true,
            LibraryPlacement::Hidden => {}
        }
    }
    if show_outline {
        match outline {
            OutlinePlacement::Left => sides[0].outline = true,
            OutlinePlacement::Right => sides[1].outline = true,
            OutlinePlacement::Hidden => {}
        }
    }
    sides
}

#[derive(Clone, Copy)]
pub(crate) enum AfterClose {
    Tab,
    Window,
}

pub(crate) struct Confirmation {
    pub(crate) id: TabId,
    pub(crate) after: AfterClose,
}

#[derive(Clone, Copy)]
pub(super) enum Choice { Save, Discard, Cancel }

pub struct Shell {
    pub(super) tree: Option<Tree>,
    pub(super) library_index: Option<Entity<crate::backlinks::LibraryIndex>>,
    pub(crate) search: Option<crate::libsearch::LibrarySearch>,
    pub(super) tabs: Vec<Tab>,
    pub(super) tab_groups: Vec<crate::tabgroups::TabGroup>,
    pub(super) group_seq: u64,
    pub(super) active: Option<usize>,
    pub(super) tab_scroll: ScrollHandle,
    pub(crate) tab_ext: crate::tabbar_ext::TabExtraState,
    pub(super) sidebar_visible: bool,
    last_library_side: LibraryPlacement,
    pub(super) outline_view: Entity<OutlineView>,
    pub(super) outline_visible: bool,
    pub(super) last_outline_side: OutlinePlacement,
    pub(super) message: Option<String>,
    pub(crate) pending: Option<Confirmation>,
    pub(crate) dialog_focus: DialogFocus,
    pub(crate) settings_panel: Option<SettingsPanelState>,
    pub(super) settings_last_page: PageId,
    settings_focus: DialogFocus,
    pub(super) settings_search: Entity<FindInput>,
    pub(crate) exporting: bool,
    multi_export: Option<Entity<crate::export_ui::MultiExportDialog>>,
    pub(crate) nav_history: NavigationHistory,
    pub(crate) nav_dedup: HardwareNavDedup,
    pub(crate) replaying_history: bool,
    pub(crate) tree_menu: Option<TreeMenuState>,
    pub(crate) tree_dialog: Option<TreeDialog>,
    pub(crate) tree_dialog_focus: DialogFocus,
    pub(crate) tree_input: Entity<FindInput>,
    pub(crate) tree_queue: crate::treedialogs::TreeWriteQueue,
    pub(crate) toast: Option<ShellToast>,
    pub(crate) toast_gen: u64,
    /// The folder watcher, conflicts with the disk and the session (`extsync.rs`, `session.rs`).
    pub(crate) disk: crate::extsync::DiskState,
    /// Notes opened lately, for the start page (`appshell.rs`).
    pub(crate) recent: crate::appshell::Recent,
    pub(crate) start_contents: Entity<crate::startcontents::StartContents>,
    pub(crate) ai_marks: crate::aimarks::AiMarks,
    showcase: crate::showcase::ShowcaseState,
    /// Untitled notes made so far (each gets its own place until Save As).
    pub(crate) untitled_seq: usize,
    pub(crate) win_chrome: crate::winchrome::WinChromeState,
    pub(crate) desktop: crate::desktop::DesktopState,
    fonts: crate::fonts::FontStore,
    note_peek: Entity<crate::linkpreview::NotePeek>,
    overlay_docks: [crate::floating::BoundsCell; 2],
    pub(crate) split_drag: crate::editsplit::SplitDragState,
    window_resize: crate::winresize::WindowResizeState,
    file_drop_over: bool,
    #[cfg(feature = "shot")]
    pub(crate) icon_sheet: bool,
    pub(crate) focus: FocusHandle,
    focus_origin: Option<FocusHandle>,
    modal_return_focus: Option<crate::appshell::SaveAsFocus>,
    pub(crate) style: TextStyle,
    pub(crate) last_vp_w: f32,
    backend: &'static str,
    settings: PathBuf,
    window_handle: gpui::AnyWindowHandle,
}

impl Shell {
    /// `file`: a note, or a folder to open as the library; None: the start page.
    pub fn new(file: Option<PathBuf>, recent: crate::appshell::Recent, style: TextStyle, backend: &'static str,
               body_size: u16, settings: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::settings_ui::bind_keys(cx);
        let start = crate::trace::begin();
        let initial_cfg = crate::settings::current();
        let sidebar_visible = initial_cfg.library_placement != LibraryPlacement::Hidden;
        let last_library_side = match initial_cfg.library_placement {
            LibraryPlacement::Right => LibraryPlacement::Right,
            _ => LibraryPlacement::Left,
        };
        let outline_visible = initial_cfg.outline_placement != OutlinePlacement::Hidden;
        let last_outline_side = match initial_cfg.outline_placement {
            OutlinePlacement::Left => OutlinePlacement::Left,
            _ => OutlinePlacement::Right,
        };
        let weak_outline = cx.weak_entity();
        let weak_esc = weak_outline.clone();
        let outline_view = cx.new(|_| OutlineView::new(
            std::rc::Rc::new(move |_, path, window, cx| {
                let _ = weak_outline.update(cx, |s, cx| if let Some(ed) = s.editor().cloned() { ed.update(cx, |e, cx| e.scroll_to_outline_path(&path, window, cx)); });
            }),
            std::rc::Rc::new(move |window, cx| {
                let w = weak_esc.clone();
                window.defer(cx, move |w2, cx| { let _ = w.update(cx, |s, cx| s.restore_focus_origin(w2, cx)); });
            }),
            style.clone(),
        ));
        let weak_search = cx.weak_entity();
        let settings_search = cx.new(|cx| {
            FindInput::new_search(
                "settings-search",
                "SettingsSearch",
                marklore_core::i18n::t("搜索设置"),
                false,
                move |ev, window, cx| {
                    let _ = weak_search.update(cx, |shell, cx| match ev {
                        SearchEvent::Query(_) | SearchEvent::Cleared => shell.on_settings_search_change(cx),
                        SearchEvent::Cancel => shell.on_settings_escape(window, cx),
                        SearchEvent::Submit(_) => shell.on_settings_search_submit(window, cx),
                        SearchEvent::Tab => crate::settings_ui::tab_settings(shell, false, window, cx),
                        SearchEvent::StepList(_) => {}
                    });
                },
                cx,
            )
        });
        let weak_tree = cx.weak_entity();
        let tree_input = cx.new(|cx| {
            FindInput::new_search(
                "tree-dialog-input",
                "TreeInput",
                t("输入名称"),
                false,
                move |ev, window, cx| {
                    let _ = weak_tree.update(cx, |shell, cx| shell.on_tree_input_event(ev, window, cx));
                },
                cx,
            )
        });
        let note_peek = Self::build_note_peek(style.clone(), settings.clone(), cx);
        let mut shell = Self {
            tree: None, library_index: None, search: None, tabs: Vec::new(), tab_groups: Vec::new(), group_seq: 0, active: None, tab_scroll: ScrollHandle::new(),
            tab_ext: crate::tabbar_ext::TabExtraState::new(cx.weak_entity(), cx), sidebar_visible, last_library_side, outline_view, outline_visible,
            last_outline_side, message: None, pending: None,
            dialog_focus: DialogFocus::new(cx),
            settings_panel: None,
            settings_last_page: PageId::default(),
            settings_focus: DialogFocus::new(cx),
            settings_search,
            exporting: false,
            multi_export: None,
            nav_history: NavigationHistory::default(),
            nav_dedup: HardwareNavDedup::default(),
            replaying_history: false,
            tree_menu: None,
            tree_dialog: None,
            tree_dialog_focus: DialogFocus::new(cx),
            tree_input,
            tree_queue: crate::treedialogs::TreeWriteQueue::new(
                marklore_core::treeops::UndoBatch::load_with_backups(&crate::last_move_path(), &crate::backups_dir()),
            ),
            toast: None,
            toast_gen: 0,
            disk: Default::default(),
            recent,
            start_contents: crate::startcontents::StartContents::entity(cx),
            ai_marks: crate::aimarks::AiMarks::new(window, cx),
            showcase: Default::default(),
            untitled_seq: 0,
            win_chrome: Default::default(),
            desktop: crate::desktop::DesktopState::new(crate::appshell::scripted()),
            fonts: crate::fonts::FontStore::default(),
            note_peek,
            overlay_docks: Default::default(),
            split_drag: crate::editsplit::SplitDragState::new(cx),
            window_resize: crate::winresize::WindowResizeState::new(window.viewport_size()),
            file_drop_over: false,
            #[cfg(feature = "shot")]
            icon_sheet: false,
            focus: cx.focus_handle(), focus_origin: None, modal_return_focus: None, style, last_vp_w: f32::from(window.viewport_size().width), backend, settings, window_handle: window.window_handle(),
        };
        let folder = file.as_ref().filter(|p| p.is_dir());
        // A scripted single-note fixture with no library setting keeps its
        // original viewport. An explicit empty list tests the live layout.
        if folder.is_some() || initial_cfg.library_roots.is_some() || file.is_none() || !crate::appshell::scripted() {
            let mut roots = initial_cfg.library_roots.unwrap_or_default().canonicalized();
            if let Some(folder) = folder {
                let root = folder.canonicalize().unwrap_or_else(|_| folder.clone());
                // As in `open_library`: a library added anew is not open to AI.
                if roots.add(root.clone()) {
                    crate::ai_settings::close_library(&root);
                }
            }
            let mut tree = Tree::new(roots, cx);
            tree.refresh_all(cx);
            shell.tree = Some(tree);
            if folder.is_some() && !crate::appshell::scripted() {
                shell.save_library_roots(cx);
            }
            shell.sync_library_services(cx);
        }
        // Before the return for a start without a file: both belong to every window.
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| weak.update(cx, |shell, cx|
            shell.request_window_close(window, cx)).unwrap_or(true));
        let peek_key_shell = cx.weak_entity();
        let peek_key_win = window.window_handle();
        cx.intercept_keystrokes(move |ev, window, cx| {
            if window.window_handle() != peek_key_win {
                return;
            }
            if crate::keys::primary_or_ctrl(&ev.keystroke.modifiers) {
                let _ = peek_key_shell.update(cx, |s, cx| s.stop_peek_waits(cx));
            }
            if ev.keystroke.modifiers.modified()
                || (ev.keystroke.key != "escape" && ev.keystroke.key != "f2")
            {
                return;
            }
            let Some(shell_ent) = peek_key_shell.upgrade() else {
                return;
            };
            let peek = {
                let s = shell_ent.read(cx);
                let pk = s.note_peek.read(cx);
                let allowed = pk.is_visible() && !pk.has_modal() && (!s.has_l3_modal(cx) || pk.is_above_modal());
                (!(ev.keystroke.key == "escape" && s.file_drop_over) && allowed).then(|| s.note_peek.clone())
            };
            let Some(pk) = peek else {
                return;
            };
            let handled = if ev.keystroke.key == "f2" {
                pk.update(cx, |pk, cx| pk.toggle_card_focus(window, cx));
                true
            } else {
                pk.update(cx, |pk, cx| pk.handle_escape(window, cx))
            };
            if handled {
                cx.stop_propagation();
            }
        })
        .detach();
        let Some(file) = file else {
            window.focus(&shell.focus, cx);
            shell.start_disk_watch(window, cx);
            if !crate::appshell::scripted() {
                shell.refresh_jump_list();
            }
            return shell;
        };
        if file.is_dir() {
            window.focus(&shell.focus, cx);
            crate::trace::end(start, "library-shell", "first layout queued");
        } else if crate::diffview::is_diff(&file) {
            window.focus(&shell.focus, cx);
            shell.open_paths(vec![file], window, cx);
        } else {
            let canon = file.canonicalize().unwrap_or_else(|_| file.clone());
            let display_path = if shell.tree.is_some() { canon.clone() } else { file };
            let lib_root = shell.library_root_for(&canon).map(Path::to_owned);
            let open_text = match marklore_core::library::read_text_capped(&canon) {
                Ok(text) => Ok(text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
                Err(e) => Err(e.to_string()),
            };
            match open_text {
                Ok(text) => {
                    let editor = if lib_root.is_some() {
                        shell.make_editor(canon.clone(), text, lib_root, cx)
                    } else {
                        let ed = cx.new(|cx| Editor::from_text(
                            display_path.clone(), text, None, shell.style.clone(), backend,
                            body_size, shell.settings.clone(), cx,
                        ));
                        shell.wire_editor(&ed, cx);
                        ed
                    };
                    shell.insert_tab(display_path, editor, false, cx);
                    shell.recent_add(&canon, cx);
                    shell.activate(0, window, cx);
                }
                Err(msg) => {
                    crate::log(&format!("open refused: {}: {msg}", marklore_core::paths::display_path(&display_path)));
                    shell.show_toast(msg, false, cx);
                    window.focus(&shell.focus, cx);
                }
            }
        }
        shell.start_disk_watch(window, cx);
        if !crate::appshell::scripted() {
            shell.refresh_jump_list();
        }
        shell
    }

    pub(crate) fn note_peek(&self) -> &Entity<crate::linkpreview::NotePeek> { &self.note_peek }

    pub(crate) fn is_window_resizing(&self) -> bool { self.window_resize.is_active() }

    pub(crate) fn settings_path(&self) -> &Path { &self.settings }

    pub(crate) fn library_root_for(&self, path: &Path) -> Option<&Path> {
        self.tree.as_ref()?.roots.root_for(path)
    }

    pub(crate) fn tree_root_for(&self, path: &Path) -> Option<&Path> {
        self.tree.as_ref()?.root_for(path)
    }

    pub(crate) fn follow_active_tree(&mut self, cx: &mut Context<Self>) {
        let path = self.active.and_then(|i| self.tabs.get(i))
            .filter(|t| !t.untitled && !t.is_start())
            .map(|t| t.path.as_path());
        if let Some(tree) = self.tree.as_mut()
            && tree.follow_outside(path, cx)
        {
            self.library_search_outside_changed(cx);
            self.follow_disk(cx);
        }
    }

    /// Saves the library's folders, their folded state and the sidebar's
    /// dragged width when they changed.
    pub(crate) fn save_library_roots(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let mut next = crate::settings::current();
        let roots_changed = next.library_roots.as_ref() != Some(&tree.roots);
        if roots_changed || next.library_width != tree.width_setting() {
            if roots_changed {
                next.library_roots = Some(tree.roots.clone());
            }
            next.library_width = tree.width_setting();
            if let Err(e) = next.save(&self.settings) {
                crate::log(&format!("save settings failed: {e}"));
                self.show_toast(tf!("保存设置失败：{e}", e => e), false, cx);
            }
            crate::settings::set(next);
        }
        if roots_changed {
            self.sync_open_tab_roots(cx);
        }
    }

    fn sync_open_tab_roots(&self, cx: &mut Context<Self>) {
        let roots = self.roots();
        let tabs: Vec<_> = self.tabs.iter().filter(|t| !t.untitled && !t.is_start())
            .filter_map(|t| t.editor().cloned().map(|ed| (ed, self.library_root_for(&t.path).map(Path::to_owned))))
            .collect();
        for (ed, root) in &tabs {
            ed.update(cx, |ed, cx| ed.set_library_root(root.clone(), cx));
        }
        crate::breadcrumb::refresh_open_editor_breadcrumbs(tabs, roots, cx);
    }

    pub(crate) fn toggle_tree_folder(&mut self, path: &Path, cx: &mut Context<Self>) {
        if let Some(tree) = self.tree.as_mut() {
            tree.toggle_top(path, cx);
            if tree.outside.as_deref() != Some(path) {
                self.save_library_roots(cx);
            }
        }
    }

    pub(crate) fn attach_missing_library_index(&self, ed: &Entity<Editor>, cx: &mut Context<Self>) {
        if let Some(index) = &self.library_index
            && ed.read(cx).library_index.is_none() && !ed.read(cx).is_diff()
        {
            ed.update(cx, |e, cx| e.attach_library_index(index.clone(), cx));
        }
    }

    pub(crate) fn sync_library_services(&mut self, cx: &mut Context<Self>) {
        let roots = self.roots();
        if let Some(index) = &self.library_index {
            index.update(cx, |idx, cx| idx.set_roots(roots.clone(), cx));
            self.update_search_roots(roots, cx);
        } else if !roots.is_empty() {
            let excluded = crate::settings::current().search_exclude;
            let index = cx.new(|cx| crate::backlinks::LibraryIndex::new(roots.clone(), excluded, cx));
            let last_seq = std::cell::Cell::new(0u64);
            cx.observe(&index, move |shell, idx, cx| {
                let ch = idx.read(cx).changes_since(last_seq.get());
                crate::breadcrumb::handle_library_index_change(&last_seq, ch, shell.editor().cloned(), shell.roots(), cx);
            }).detach();
            if self.search.is_some() {
                self.attach_search_index(roots, &index, cx);
            } else {
                self.init_library_search(roots, Some(&index), self.style.clone(), cx);
            }
            self.library_index = Some(index);
        } else if self.tree.is_some() && self.search.is_none() {
            self.init_library_search(roots, None, self.style.clone(), cx);
        }
        for ed in self.tabs.iter().filter_map(|tab| tab.editor()) {
            self.attach_missing_library_index(ed, cx);
        }
        self.sync_open_tab_roots(cx);
        self.follow_disk(cx);
        crate::ai_settings::sync_access(self, cx);
        self.schedule_session_save(cx);
    }

    fn handle_editor_event(&mut self, editor: &Entity<Editor>, event: &crate::editor::EditorEvent, window: Option<&mut Window>, cx: &mut Context<Self>) {
        crate::editor::record_shell_event_delivery(event.kind_name());
        let ed_id = editor.entity_id();
        match event {
            crate::editor::EditorEvent::LibraryCreated(path) => {
                crate::breadcrumb::invalidate_breadcrumb_cache(Some(std::slice::from_ref(path)));
                if let Some(tree) = self.tree.as_mut() { tree.refresh_parent(path, cx); }
                self.forget_saved_identities_under(path, cx);
            }
            crate::editor::EditorEvent::RepairRequest { note_path, href, target, action, message } => {
                if let Some(window) = window {
                    self.enqueue_tree_op(crate::treedialogs::TreeOpJob::BacklinkRepair {
                        editor_id: ed_id, note_path: note_path.clone(), href: href.clone(),
                        target: target.clone(), action: action.clone(), message: message.clone(),
                    }, window, cx);
                }
            }
            crate::editor::EditorEvent::SaveRequest => {
                if self.blocks_shell_keys(cx) { return; }
                if let Some(window) = window {
                    let rename_heading = !self.index_of(ed_id).is_some_and(|ix| {
                        self.tabs[ix].editor().is_some_and(|e| e.read(cx).is_diff())
                    });
                    self.enqueue_save_editor(ed_id, rename_heading, crate::treedialogs::SaveAfter::None, window, cx);
                }
            }
            crate::editor::EditorEvent::Open { target, disposition } => {
                if let Some(window) = window {
                    let opener = self.index_of(ed_id).map_or(Opener::Elsewhere, |ix| Opener::Tab(self.tabs[ix].id));
                    self.follow_link(target.clone(), *disposition, opener, window, cx);
                }
            }
            crate::editor::EditorEvent::HeadingJump { origin, dest } => {
                if !self.replaying_history
                    && let Some(target) = self.index_of(ed_id).and_then(|ix| self.tabs[ix].nav_target(cx))
                {
                    let origin = NavEntry { target: target.clone(), anchor: origin.clone() };
                    if self.nav_history.visit(NavEntry { target, anchor: dest.clone() }, Some(origin)) {
                        self.follow_disk(cx);
                    }
                    cx.notify();
                }
            }
            crate::editor::EditorEvent::OutlineItems(items) => {
                if self.editor().is_some_and(|e| e.entity_id() == ed_id) {
                    self.outline_view.update(cx, |ov, cx| ov.set_items(items.clone(), false, cx));
                }
            }
            crate::editor::EditorEvent::OutlineSpy(spy) => {
                if self.editor().is_some_and(|e| e.entity_id() == ed_id) {
                    self.outline_view.update(cx, |ov, cx| ov.set_spy_current(*spy, cx));
                }
            }
            crate::editor::EditorEvent::ManualScroll => {
                self.outline_view.update(cx, |ov, cx| ov.release_pin(cx));
            }
            crate::editor::EditorEvent::Zoomed => self.follow_body_size(editor, cx),
        }
    }

    fn wire_editor(&self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let weak_read = cx.weak_entity();
        let win = self.window_handle;
        let weak_ev = weak.clone();
        // Detached: GPUI clears listeners for `editor` in `release_dropped_entities`.
        gpui::App::subscribe(cx, editor, move |editor, event: &crate::editor::EditorEvent, cx| {
            let Some(shell) = weak_ev.upgrade() else { return };
            if event.needs_window() {
                let _ = win.update(cx, |_, window, cx| { shell.update(cx, |s, cx| s.handle_editor_event(&editor, event, Some(window), cx)); });
            } else {
                shell.update(cx, |s, cx| s.handle_editor_event(&editor, event, None, cx));
            }
        }).detach();
        let lib = self.library_index.clone();
        let bc_roots = self.roots();
        let ed_weak = editor.downgrade();
        editor.update(cx, |ed, cx| {
            ed.mark_shell_wired();
            ed.ai_marks.shell = Some(weak.clone());
            ed.ai_marks.share_popup(&self.ai_marks);
            let ed_jump = ed_weak.clone();
            ed.on_heading_jump = Some(std::rc::Rc::new(move |origin, dest, _window, cx| {
                let ed_jump = ed_jump.clone();
                cx.defer(move |cx| { let _ = ed_jump.update(cx, |e, cx| e.emit_event(crate::editor::EditorEvent::HeadingJump { origin, dest }, cx)); });
            }));
            ed.on_read_open_note = Some(std::rc::Rc::new(move |path, cx| {
                let shell = weak_read.upgrade()?.read(cx);
                let target_key = marklore_core::backlinks::path_key(path);
                let tab = shell.tabs.iter().find(|t| t.editor().is_some() && marklore_core::backlinks::path_key(&t.path) == target_key)?;
                let tab_ed = tab.editor()?.read(cx);
                (!tab_ed.is_diff()).then(|| (tab_ed.doc.save(), tab_ed.is_dirty()))
            }));
            ed.set_note_peek(self.note_peek.clone());
            let weak_cache = weak.clone();
            ed.on_cached_folder = Some(std::rc::Rc::new(move |folder, cx| {
                let shell = weak_cache.upgrade()?.read(cx);
                shell.cached_index_folder(folder).map(|(children, _, _)| children)
            }));
            let ed_created = ed_weak.clone();
            ed.on_library_created = Some(std::rc::Rc::new(move |path, cx| {
                let ed_created = ed_created.clone();
                cx.defer(move |cx| { let _ = ed_created.update(cx, |e, cx| e.emit_event(crate::editor::EditorEvent::LibraryCreated(path), cx)); });
            }));
            if let Some(lib_idx) = lib.filter(|_| !ed.is_diff()) {
                ed.attach_library_index(lib_idx, cx);
            }
            ed.schedule_breadcrumb_resolve_with_roots(Some(&bc_roots), cx);
        });
    }

    pub(crate) fn cached_index_folder(
        &self,
        folder: &Path,
    ) -> Option<(Vec<crate::indexview::FolderChild>, u64, bool)> {
        let (entries, extra_notes, cache_gen, refreshing) =
            self.tree.as_ref()?.cached_folder_snapshot(folder)?;
        let mut children: Vec<crate::indexview::FolderChild> = entries
            .iter()
            .chain(extra_notes.iter())
            .filter(|e| e.directory || marklore_core::treeops::is_markdown_path(&e.name))
            .map(|e| {
                let heading = (!e.directory && e.label != e.name).then(|| e.label.clone());
                // A folder's label is its own index's heading (its display name).
                let title = if e.directory {
                    (e.label != e.name).then(|| e.label.clone())
                } else {
                    heading.clone()
                };
                crate::indexview::FolderChild {
                    name: e.name.clone(),
                    path: e.path.clone(),
                    directory: e.directory,
                    title,
                    heading,
                    excerpt: e.excerpt.clone(),
                    page_count: e.page_count,
                }
            })
            .collect();
        children.sort_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| marklore_core::library::name_order(&a.name, &b.name))
        });
        Some((children, cache_gen, refreshing))
    }

    pub(crate) fn read_open_note_prefix(
        &self,
        path: &Path,
        max_bytes: usize,
        cx: &App,
    ) -> Option<(String, bool)> {
        let target_key = marklore_core::backlinks::path_key(path);
        let tab = self
            .tabs
            .iter()
            .find(|t| t.editor().is_some() && marklore_core::backlinks::path_key(&t.path) == target_key)?;
        let tab_ed = tab.editor()?.read(cx);
        if tab_ed.is_diff() {
            return None;
        }
        let prefix = tab_ed.excerpt_prefix(max_bytes);
        Some((prefix, tab_ed.is_dirty()))
    }

    pub(crate) fn folder_cache_gen(&self, folder: &Path) -> Option<(u64, bool)> {
        self.tree.as_ref()?.folder_cache_gen(folder)
    }

    pub(crate) fn cached_subfolders_under(
        &self,
        folder: &Path,
    ) -> std::collections::HashMap<String, (Vec<crate::indexview::FolderChild>, u64, bool)> {
        let mut out = std::collections::HashMap::new();
        let Some(tree) = &self.tree else {
            return out;
        };
        for sub in tree.cached_folders_under(folder) {
            if let Some(snap) = self.cached_index_folder(&sub) {
                let key = crate::ai_settings::plain(&sub)
                    .replace('\\', "/")
                    .to_lowercase();
                out.insert(key, snap);
            }
        }
        out
    }

    pub(crate) fn snapshot_open_notes_filtered(
        &self,
        exclude_editor: Option<gpui::EntityId>,
        max_prefix_bytes: usize,
        mut classify: impl FnMut(&Path) -> (bool, bool),
        cx: &App,
    ) -> (
        std::collections::HashMap<String, String>,
        std::collections::HashMap<String, String>,
    ) {
        let mut prefixes = std::collections::HashMap::new();
        let mut index_texts = std::collections::HashMap::new();
        for tab in &self.tabs {
            let Some(ed_ent) = tab.editor() else { continue; };
            if exclude_editor == Some(ed_ent.entity_id()) {
                continue;
            }
            let (want_prefix, want_index) = classify(&tab.path);
            if !want_prefix && !want_index {
                continue;
            }
            let tab_ed = ed_ent.read(cx);
            if tab_ed.is_diff() {
                continue;
            }
            let p_low = crate::ai_settings::plain(&tab.path)
                .replace('\\', "/")
                .to_lowercase();
            if want_prefix {
                prefixes.insert(p_low.clone(), tab_ed.excerpt_prefix(max_prefix_bytes));
            }
            if want_index {
                index_texts.insert(p_low, tab_ed.note_text());
            }
        }
        (prefixes, index_texts)
    }

    pub(crate) fn notify_index_views_tree_cache_updated(
        &self,
        updated: &[(PathBuf, Option<u64>)],
        cx: &mut Context<Self>,
    ) {
        if updated.is_empty() {
            return;
        }
        for tab in &self.tabs {
            let Some(ed) = tab.editor().cloned() else { continue; };
            let matches: Vec<(PathBuf, Option<u64>)> = {
                let r = ed.read(cx);
                let Some(ix) = r.index_view.as_ref() else {
                    continue;
                };
                let Some(f) = ix.folder.as_ref() else {
                    continue;
                };
                updated
                    .iter()
                    .filter(|(dir, _)| {
                        marklore_core::backlinks::same_path(dir, &f.folder_path)
                            || ix.subfolders.values().any(|sub| marklore_core::backlinks::same_path(dir, &sub.folder_path))
                            || f.children
                                .iter()
                                .any(|c| c.directory && marklore_core::backlinks::same_path(dir, &c.path))
                    })
                    .cloned()
                    .collect()
            };
            if !matches.is_empty() {
                ed.update(cx, |e, cx| {
                    for (dir, new_gen) in matches {
                        e.on_tree_cache_updated(&dir, new_gen, cx);
                    }
                });
            }
        }
    }

    pub(crate) fn can_navigate(&self, direction: i32, cx: &App) -> bool {
        let shown = self.active_tab().and_then(|tab| tab.nav_target(cx));
        self.nav_history.can(direction, shown.as_ref(), crate::settings::current().navigation_current_only)
    }

    /// The history entry of the tab in front as it is, at the heading `id` if one was asked for.
    pub(crate) fn nav_entry(&self, id: Option<String>, cx: &App) -> Option<NavEntry> {
        let tab = self.active_tab()?;
        Some(NavEntry { target: tab.nav_target(cx)?, anchor: tab.editor()?.read(cx).nav_anchor(id) })
    }

    /// The tab at `ix`, once `old`, now shows another file: so does its history.
    pub(crate) fn follow_new_target(&mut self, ix: usize, old: Option<NavTarget>, cx: &App) {
        if let (Some(old), Some(new)) = (old, self.tabs[ix].nav_target(cx)) {
            self.nav_history.replace(&old, &new);
        }
    }

    pub(crate) fn travel_history(&mut self, direction: i32, window: &mut Window, cx: &mut Context<Self>) {
        self.travel_history_with_probe(direction, Path::try_exists, window, cx);
    }

    pub(crate) fn travel_history_with_probe(
        &mut self, direction: i32, probe: fn(&Path) -> std::io::Result<bool>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        if self.blocks_shell_keys(cx) {
            return;
        }
        let current_only = crate::settings::with_current(|s| s.navigation_current_only);
        let shown = self.active_tab().and_then(|t| t.nav_target(cx));
        let Some(dest) = self.nav_history.destination(direction, shown.as_ref(), current_only).cloned() else { return };
        if dest.target.path().is_some_and(|p| self.rename_held(p)) {
            return;
        }
        if let Some(ix) = self.tabs.iter().position(|t| t.nav_target(cx).as_ref() == Some(&dest.target)) {
            let id = self.tabs[ix].id;
            return self.replay_step(direction, current_only, window, cx, |shell, w, cx| {
                shell.activate(ix, w, cx);
                Ok(Some(id))
            });
        }
        let target = match &dest.target {
            NavTarget::File(path) => OpenTarget::note(path),
            NavTarget::Folder(path) => OpenTarget::Folder(path.clone()),
            NavTarget::Untitled(_) => return,
        };
        let from = self.nav_history.cursor_index();
        let snapshot = self.open_snapshot(cx);
        let read = cx.background_executor().spawn(async move {
            let page = crate::appshell::OpenPage::prepare(target, &snapshot);
            let deleted = page.is_err() && dest.target.path().is_some_and(|p| is_deleted(p, probe));
            (page, deleted, dest, snapshot)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (page, deleted, dest, snapshot) = read.await;
            let _ = this.update_in(cx, |s, w, cx| {
                let now = crate::settings::current();
                let next = s.nav_history.destination(direction, shown.as_ref(), current_only);
                if s.blocks_shell_keys(cx) || now.navigation_current_only != current_only
                    || snapshot != s.open_snapshot(cx)
                    || from != s.nav_history.cursor_index()
                    || next != Some(&dest) || next.and_then(|e| e.target.path()) != dest.target.path()
                    || dest.target.path().is_some_and(|p| s.rename_held(p))
                {
                    return;
                }
                if deleted {
                    s.nav_history.remove(&dest.target);
                    s.follow_disk(cx);
                    cx.notify();
                    s.travel_history_with_probe(direction, probe, w, cx);
                } else {
                    s.replay_step(direction, current_only, w, cx, |shell, w, cx| {
                        shell.open_target(page?, OpenDisposition::Default, shell.front_opener(), w, cx)
                    });
                }
            });
        }).detach();
    }

    fn replay_step(
        &mut self,
        direction: i32,
        current_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        show: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> Result<Option<TabId>, String>,
    ) {
        let from = self.nav_history.cursor_index();
        let shown = self.nav_entry(None, cx);
        let Some(destination) = self.nav_history.go(direction, shown, current_only) else { return };
        self.replaying_history = true;
        let opened = show(self, window, cx);
        if let Ok(Some(id)) = &opened
            && self.active_tab().is_some_and(|tab| tab.id == *id)
            && let Some(ed) = self.editor().cloned()
        {
            if let Some(ix) = self.active
                && matches!(&destination.target, NavTarget::Folder(_))
                && !self.tabs[ix].is_generated_folder(cx)
            {
                self.follow_new_target(ix, Some(destination.target), cx);
                self.follow_disk(cx);
            }
            ed.update(cx, |ed, cx| ed.restore_nav_anchor(&destination.anchor, window, cx));
        } else {
            self.nav_history.stay_at(from);
            if let Err(e) = opened {
                self.show_toast(e, false, cx);
            }
        }
        self.replaying_history = false;
        cx.notify();
    }

    pub(crate) fn hardware_navigate(
        &mut self,
        direction: i32,
        source: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.nav_dedup.should_ignore(direction, source) {
            return;
        }
        self.travel_history(direction, window, cx);
    }

    pub(crate) fn open_note_link(
        &mut self,
        path: PathBuf,
        anchor: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.follow_link(OpenTarget::Note { path, anchor }, OpenDisposition::Default, Opener::Elsewhere, window, cx);
    }

    pub(super) fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|ix| self.tabs.get(ix))
    }

    pub(super) fn editor(&self) -> Option<&Entity<Editor>> {
        self.active_tab().and_then(Tab::editor)
    }

    pub(super) fn active_path(&self) -> Option<&Path> {
        self.active_tab().filter(|t| !t.is_start()).map(|t| t.path.as_path())
    }

    pub(super) fn index_of(&self, id: gpui::EntityId) -> Option<usize> {
        self.tabs.iter().position(|t| t.editor_id() == Some(id))
    }

    pub(crate) fn index_of_tab(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub(crate) fn start_tab_index(&self) -> Option<usize> {
        self.tabs.iter().position(Tab::is_start)
    }

    pub(crate) fn note_tab_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.is_countable()).count()
    }

    pub(crate) fn is_showing_start(&self) -> bool {
        self.active.is_none() || self.active_tab().is_some_and(Tab::is_start)
    }

    pub(crate) fn drop_start_tab(&mut self, start_ix: usize) {
        if start_ix >= self.tabs.len() || !self.tabs[start_ix].is_start() {
            return;
        }
        let closing_id = self.tabs[start_ix].id;
        self.tabs.remove(start_ix);
        self.tab_ext.tab_bounds.borrow_mut().retain(|(tid, _)| *tid != closing_id);
        if let Some(act) = self.active {
            if act == start_ix {
                self.active = None;
            } else if start_ix < act {
                self.active = Some(act - 1);
            }
        }
    }

    pub(crate) fn make_editor(
        &self,
        path: PathBuf,
        text: String,
        library_root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Entity<Editor> {
        let cfg = crate::settings::current();
        let mut style = self.style.clone();
        crate::settings::apply_to_text_style(&mut style, &cfg, self.style.dpr, cx);
        crate::theme::apply_to_text_style(&mut style, crate::theme::palette());
        let editor = cx.new(|cx| {
            Editor::from_text(
                path,
                text,
                library_root,
                style,
                self.backend,
                cfg.body_size,
                self.settings.clone(),
                cx,
            )
        });
        self.wire_editor(&editor, cx);
        editor
    }

    pub(crate) fn next_group_id(&mut self) -> String {
        loop {
            self.group_seq += 1;
            let id = format!("g-{}", self.group_seq);
            if !self.tab_groups.iter().any(|g| g.id == id) {
                return id;
            }
        }
    }

    pub(crate) fn normalize_tab_groups(&mut self) {
        crate::tabgroups::normalize_groups(&mut self.tabs, &mut self.tab_groups, &mut self.active);
        let groups = &self.tab_groups;
        self.tab_ext.group_focuses.borrow_mut().retain(|gid, _| groups.iter().any(|g| g.id == *gid));
        self.tab_ext.group_bounds.borrow_mut().retain(|(gid, _)| groups.iter().any(|g| g.id == *gid));
    }

    pub(crate) fn group_by_id(&self, id: &str) -> Option<&crate::tabgroups::TabGroup> {
        self.tab_groups.iter().find(|g| g.id == id)
    }

    pub(crate) fn group_by_id_mut(&mut self, id: &str) -> Option<&mut crate::tabgroups::TabGroup> {
        self.tab_groups.iter_mut().find(|g| g.id == id)
    }

    pub(crate) fn reveal_tab_group(&mut self, tab_ix: usize) {
        if let Some(gid) = self.tabs.get(tab_ix).and_then(|t| t.group_id.clone()) {
            let clear_flip = self.tab_ext.flip.borrow().as_ref().is_some_and(|flip| flip.group == gid);
            if clear_flip {
                *self.tab_ext.flip.borrow_mut() = None;
            }
            if let Some(g) = self.group_by_id_mut(&gid) {
                g.collapsed = false;
            }
        }
    }

    pub(crate) fn make_editor_tab(
        &self,
        path: PathBuf,
        editor: Entity<Editor>,
        untitled: bool,
        cx: &mut Context<Self>,
    ) -> Tab {
        self.sync_note_shell_modal(&editor, cx);
        let observer = self.observe_editor(&editor, cx);
        let mut tab = Tab {
            id: TabId::next(),
            path,
            body: TabBody::Editor(editor),
            dirty: false,
            untitled,
            index_heading: None,
            index_heading_rev: None,
            group_id: None,
            focus: cx.focus_handle(),
            _observer: Some(observer),
        };
        tab.sync_index_heading(cx);
        tab
    }

    pub(crate) fn insert_tab(&mut self, path: PathBuf, editor: Entity<Editor>, untitled: bool, cx: &mut Context<Self>) -> usize {
        let tab = self.make_editor_tab(path, editor, untitled, cx);
        let ix = crate::tabgroups::insert_derived_tab(&mut self.tabs, &self.tab_groups, tab, None, &mut self.active);
        self.follow_disk(cx);
        ix
    }

    pub(crate) fn open_note_paths(&self) -> Vec<PathBuf> {
        self.tabs.iter().filter(|t| t.is_note_tab()).map(|t| t.path.clone()).collect()
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn has_pending_confirm(&self) -> bool {
        self.pending.is_some() || self.multi_export.is_some() || self.disk.quit_prompt.is_some()
    }

    /// Whether a question about closing the window is open.
    pub(crate) fn asks_to_close_window(&self) -> bool {
        self.disk.quit_prompt.is_some() || self.pending.as_ref().is_some_and(|p| matches!(p.after, AfterClose::Window))
    }

    pub(crate) fn has_pending_save_close(&self) -> bool {
        self.tree_queue.is_save_close()
    }

    pub(crate) fn note_focus_handles(&self, cx: &App) -> Vec<FocusHandle> {
        match self.editor() {
            Some(e) => crate::breadcrumb::note_focus_handles(e.read(cx), cx),
            None if self.is_showing_start() => vec![self.start_contents.read(cx).focus_handle()],
            None => Vec::new(),
        }
    }

    pub(crate) fn capture_focus_origin(&mut self, window: &Window, cx: &App) {
        let tree_f = self.tree.as_ref().filter(|_| self.sidebar_visible).map(|t| &t.focus);
        let note_fs = self.note_focus_handles(cx);
        if let Some(h) = note_fs.iter().find(|h| h.is_focused(window)).or_else(|| tree_f.filter(|t| t.is_focused(window))) {
            self.focus_origin = Some(h.clone());
        }
    }

    pub(crate) fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(self.note_focus_handles(cx).first().unwrap_or(&self.focus), cx);
        self.capture_focus_origin(window, cx);
    }

    pub(crate) fn restore_focus_origin_with(&self, note_fs: &[FocusHandle], window: &mut Window, cx: &mut Context<Self>) {
        let tree_f = self.tree.as_ref().filter(|_| self.sidebar_visible).map(|t| &t.focus);
        window.focus(&crate::breadcrumb::pick_restore_focus_target(self.focus_origin.as_ref(), tree_f, note_fs, &self.focus), cx);
    }

    pub(crate) fn restore_focus_origin(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_focus_origin_with(&self.note_focus_handles(cx), window, cx);
    }

    pub(super) fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_with_reveal(ix, true, window, cx);
    }

    pub(crate) fn activate_with_reveal(&mut self, ix: usize, reveal_group: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() { return; }
        let Some(ix) = self.ensure_tab_hydrated_for_activate(ix, window, cx) else { return; };
        let origin = if self.replaying_history { None } else { self.nav_entry(None, cx) };
        if self.active != Some(ix) {
            self.leave_proposal_review(window, cx);
            if let Some(old) = self.editor().cloned() {
                old.update(cx, |e, cx| {
                    e.leave_tab(window, cx);
                    e.painted.clear();
                    e.active = None;
                    e.formulas.borrow_mut().clear();
                    e.images.update(cx, |store, cx| store.release_bitmaps(cx));
                });
            }
            self.on_tab_activated_for_peek(ix, cx);
        }
        self.active = Some(ix);
        self.sync_shell_modal_open(cx);
        if reveal_group {
            self.reveal_tab_group(ix);
        }
        if !self.focus_top_l3_modal(window, cx) {
            self.restore_focus(window, cx);
        }
        if let Some(item_ix) = self.strip_index_for_tab(ix) {
            self.tab_scroll.scroll_to_item(item_ix);
        }
        if !self.replaying_history {
            match self.nav_entry(None, cx) {
                Some(shown) => {
                    if self.nav_history.visit(shown, origin) {
                        self.follow_disk(cx);
                    }
                }
                None => self.nav_history.update(origin),
            }
        }
        self.follow_active_tree(cx);
        if self.tabs[ix].editor().is_some() {
            if let Some(tree) = self.tree.as_mut() { tree.reveal(&self.tabs[ix].path, cx); }
        }
        if let Some(ed) = self.editor().cloned() {
            let items = ed.read(cx).outline_items.clone();
            let spy = compute_spy_current(ed.read(cx), &items);
            self.outline_view.update(cx, |ov, cx| {
                ov.set_items(items, true, cx);
                ov.set_spy_current(spy, cx);
            });
            ed.update(cx, |e, _| e.reset_spy_cache());
            crate::breadcrumb::refresh_active_breadcrumb_if_stale(&ed, self.roots(), cx);
        } else {
            self.outline_view.update(cx, |ov, cx| {
                ov.set_items(std::rc::Rc::new(Vec::new()), true, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn cycle(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) {
            return;
        }
        if let Some(ix) = self.active {
            let n = self.tabs.len();
            self.activate((ix + if backwards { n - 1 } else { 1 }) % n, window, cx);
        }
    }

    /// A note of the tree or of the search.
    pub(super) fn open(&mut self, path: &Path, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        if !self.blocks_shell_keys(cx) && self.tree.is_some() {
            self.open_or_tell(OpenTarget::note(path), disposition, Opener::Elsewhere, window, cx);
        }
    }

    pub(super) fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) || self.has_pending_save_close() || ix >= self.tabs.len() { return; }
        let id = self.tabs[ix].id;
        if let Some(ed) = self.tabs[ix].editor().cloned() {
            // A keyboard close can arrive while a field still has focus.
            ed.update(cx, |e, cx| e.commit_before_leaving(window, cx));
            if self.tab_write_busy(&ed, cx) {
                self.show_toast(t("文件正在保存，请完成后再关闭"), false, cx);
                return;
            }
        }
        let Some(ix) = self.index_of_tab(id) else { return };
        if self.tabs[ix].has_changes(cx) {
            self.confirm(id, AfterClose::Tab, window, cx);
        } else {
            self.remove(ix, window, cx);
        }
    }

    /// `remove`; keys held in a field that stays, `held`, are there afterwards, not in the note shown next.
    pub(crate) fn remove_beside(&mut self, ix: usize, held: Option<&FocusHandle>, window: &mut Window, cx: &mut Context<Self>) {
        let origin = self.focus_origin.clone();
        self.remove(ix, window, cx);
        if let Some(held) = held {
            window.focus(held, cx);
            self.focus_origin = origin;
        }
    }

    /// What the tab at `ix` has on the screen, before it closes or another one takes its place.
    pub(crate) fn clear_closing_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tab_menu(false, window, cx);
        self.hide_tab_preview(None, cx);
        if let Some(ed) = self.tabs[ix].editor().cloned() {
            ed.update(cx, |e, cx| {
                e.painted.clear();
                e.active = None;
                e.formulas.borrow_mut().clear();
                e.images.update(cx, |store, cx| store.release_bitmaps(cx));
            });
        }
    }

    /// `closed` is out of the strip.
    pub(crate) fn forget_closed_tab(&mut self, closed: Tab, cx: &mut Context<Self>) {
        self.follow_disk(cx);
        self.schedule_session_save(cx);
        if let Some(ed_id) = closed.editor_id() {
            self.tree_queue.end_pick(ed_id);
            self.disk.forget(ed_id);
            self.drop_proposal_tab(ed_id, cx);
            #[cfg(feature = "shot")]
            {
                crate::diagram_view::clear_editor_paint_state(ed_id);
                crate::rawdraw::codetoolbar::clear_editor_shot_toolbars(ed_id);
            }
        }
        self.tab_ext.tab_bounds.borrow_mut().retain(|(tid, _)| *tid != closed.id);
    }

    pub(crate) fn remove(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(previous) = self.active else { return };
        let closing_id = self.tabs[ix].id;
        if self.pending.as_ref().is_some_and(|p| p.id == closing_id) {
            self.pending = None;
            self.message = None;
            self.abort_save_close(true, true, window, cx);
        }
        let closing_note = self.tabs[ix].nav_target(cx);
        let closing_group = crate::tabgroups::GroupedTab::group_id(&self.tabs[ix]).map(str::to_owned);
        let menu_had_focus = self
            .tab_ext
            .menu
            .as_ref()
            .is_some_and(|m| m.focus.is_focused(window));
        self.clear_closing_tab(ix, window, cx);
        let closing_focus = self.tabs[ix].focus.contains_focused(window, cx) || menu_had_focus;
        let closed = self.tabs.remove(ix);
        if let Some(note) = closing_note {
            self.nav_history.remove(&note);
        }
        self.forget_closed_tab(closed, cx);
        let only_start = should_collapse_only_start(&self.tabs, Tab::is_start);
        if only_start {
            for tab in self.tabs.drain(..) {
                self.tab_ext.tab_bounds.borrow_mut().retain(|(tid, _)| *tid != tab.id);
            }
        }
        if !only_start && ix != previous {
            self.active = Some(if ix < previous { previous - 1 } else { previous });
            self.normalize_tab_groups();
            if closing_focus && !self.focus_top_l3_modal(window, cx) { self.restore_focus(window, cx); }
            return cx.notify();
        }
        self.active = None;
        self.normalize_tab_groups();
        if let Some(next_ix) = crate::tabgroups::next_active_after_close(
            &self.tabs,
            ix,
            closing_group.as_deref(),
        ) {
            self.activate(next_ix, window, cx);
        } else {
            self.on_tab_activated_for_peek(ix, cx);
            self.follow_active_tree(cx);
            self.outline_view.update(cx, |ov, cx| {
                ov.set_items(std::rc::Rc::new(Vec::new()), true, cx);
            });
            if !self.focus_top_l3_modal(window, cx) { self.restore_focus(window, cx); }
            cx.notify();
        }
    }

    pub(crate) fn confirm(&mut self, id: TabId, after: AfterClose, window: &mut Window, cx: &mut Context<Self>) {
        self.before_shell_modal_open(false, window, cx);
        self.pending = Some(Confirmation { id, after });
        self.message = None;
        self.sync_shell_modal_open(cx);
        self.dialog_focus.open_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn reopen_confirm(&mut self, id: TabId, after: AfterClose, err: String, window: &mut Window, cx: &mut Context<Self>) {
        self.message = Some(err);
        self.pending = Some(Confirmation { id, after });
        self.sync_shell_modal_open(cx);
        self.dialog_focus.open_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn finish_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let quit = self.disk.quit_after_close;
        window.remove_window();
        if quit {
            cx.defer(|cx| cx.quit());
        }
    }

    pub(crate) fn flush_for_app_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.disk.closing {
            return;
        }
        let _ = self.settle_index_titles_before_leaving(window, cx);
        let _ = self.flush_session_for_close(cx);
        self.save_window_bounds(window, cx);
        self.disk.closing = true;
    }

    pub(crate) fn request_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.desktop.status.portable_busy {
            self.show_toast(t("正在迁移数据，完成后重启 Marklore"), false, cx);
            return false;
        }
        if self.blocks_shell_keys(cx) {
            return false;
        }
        if self.disk.closing {
            return true;
        }
        if self.has_pending_save_close() || self.tree_ops_busy() {
            self.show_toast(t("文件正在保存，请完成后再关闭"), false, cx);
            return false;
        }
        match self.settle_index_titles_before_leaving(window, cx) {
            Some((_, crate::indexview::UnfinishedTitle::Renaming | crate::indexview::UnfinishedTitle::WillRename)) => {
                // The rename starts after this call and needs the window.
                self.show_toast(t("文件正在保存，请完成后再关闭"), false, cx);
                return false;
            }
            Some((id, crate::indexview::UnfinishedTitle::Held(_))) => {
                // A recovery draft has no words of a field, so it is asked about as a closing tab is.
                self.confirm(id, AfterClose::Window, window, cx);
                return false;
            }
            Some((_, crate::indexview::UnfinishedTitle::Label)) | None => {}
        }
        let failure = self.flush_session_for_close(cx);
        let dirty = self.tabs.iter().any(|t| t.has_changes(cx));
        if let Some(error) = failure {
            self.open_quit_prompt(crate::session::QuitPrompt::WriteError { error, dirty }, window, cx);
            return false;
        }
        if dirty {
            self.open_quit_prompt(crate::session::QuitPrompt::Dirty, window, cx);
            return false;
        }
        if !crate::ai_settings::access_in_force() {
            self.open_quit_prompt(crate::session::QuitPrompt::AccessNotInForce, window, cx);
            return false;
        }
        self.save_window_bounds(window, cx);
        self.disk.closing = true;
        true
    }

    #[cfg(feature = "shot")]
    pub(crate) fn quit_prompt_debug_state(&self, cx: &Context<Self>) -> String {
        match &self.disk.quit_prompt {
            Some(prompt) => self.build_quit_dialog(prompt, cx).debug_state(),
            None => "closed".into(),
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn press_quit_prompt(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let Some(prompt) = self.disk.quit_prompt.clone() else {
            return Err("quit prompt is closed".into());
        };
        let dlg = self.build_quit_dialog(&prompt, cx);
        let needle = name.trim();
        let lower = needle.to_ascii_lowercase();
        let ix = dlg.find_button(needle).or_else(|| match lower.as_str() {
            "keep" | "quit" | "confirm" | "force" => Some(1),
            _ => None,
        }).ok_or_else(|| format!("button {name:?} not found in quit prompt"))?;
        let label = dlg.buttons[ix].label.to_string();
        let choice = if ix == 0 {
            crate::session::QuitChoice::Cancel
        } else {
            crate::session::QuitChoice::Quit
        };
        self.answer_quit_prompt(choice, window, cx);
        Ok(label)
    }

    pub(super) fn answer(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.take() else { return };
        self.message = None;
        self.dialog_focus.close();
        self.sync_shell_modal_open(cx);
        let Some(ix) = self.index_of_tab(pending.id) else {
            return self.abort_save_close(false, true, window, cx);
        };
        if matches!(choice, Choice::Save) {
            if let Err(e) = self.hydrate_tab(ix, window, cx) {
                self.abort_save_close(false, true, window, cx);
                self.show_toast(e, false, cx);
                return;
            }
            if self.tabs[ix].untitled {
                self.abort_save_close(false, false, window, cx);
                self.save_as_dialog(ix, Some(pending.after), window, cx);
                return cx.notify();
            }
            let Some(ed_id) = self.tabs[ix].editor_id() else {
                return self.abort_save_close(false, true, window, cx);
            };
            let rename_heading = !self.tabs[ix].editor().is_some_and(|e| e.read(cx).is_diff());
            self.enqueue_save_editor(
                ed_id,
                rename_heading,
                crate::treedialogs::SaveAfter::ConfirmClose(pending.after),
                window,
                cx,
            );
            return cx.notify();
        }
        if matches!(choice, Choice::Cancel) {
            return self.abort_save_close(false, true, window, cx);
        }
        self.abort_save_close(false, false, window, cx);
        match pending.after {
            AfterClose::Tab => {
                self.remove(ix, window, cx);
                self.continue_batch_close(window, cx);
            }
            AfterClose::Window => {
                let path = self.tabs[ix].path.clone();
                let untitled = self.tabs[ix].untitled;
                self.clear_closing_draft(&path, untitled);
                self.remove(ix, window, cx);
                if self.request_window_close(window, cx) {
                    self.finish_window_close(window, cx);
                }
            }
        }
    }

    pub(crate) fn close_prompt_message(&self, ix: usize) -> String {
        let tab = &self.tabs[ix];
        let mut msg = crate::tabbar_ext::tab_display_name(tab);
        let shared = self.tabs.iter().any(|t| t.id != tab.id && crate::tabbar_ext::tab_display_name(t) == msg);
        if shared && tab.is_note_tab() && !tab.untitled {
            msg.push('\n');
            msg.push_str(&match self.library_root_for(&tab.path) {
                Some(root) => crate::tree::library_path(Some(root), &tab.path),
                None => crate::ai_settings::plain(&tab.path),
            });
        }
        if let Some(error) = &self.message { msg.push('\n'); msg.push_str(error); }
        msg
    }

    fn prompt(&self, ix: usize, cx: &Context<Self>) -> AnyElement {
        let message = self.close_prompt_message(ix);
        let buttons = [("save-cancel", t("取消"), Choice::Cancel, ButtonTone::Secondary),
            ("save-discard", t("放弃修改"), Choice::Discard, ButtonTone::Secondary), ("save-save", t("保存"), Choice::Save, ButtonTone::Primary)]
            .into_iter().map(|(id, label, choice, tone)| {
                let shell = cx.weak_entity();
                DialogButton { id: id.into(), label: label.into(), tone,
                    on_press: std::rc::Rc::new(move |window, cx| {
                        let _ = shell.update(cx, |s, cx| s.answer(choice, window, cx));
                    }) }
            }).collect();
        ModalDialog { title: t("保存修改？").into(), message: message.into(), buttons,
            default_ix: 2, cancel_ix: 0 }.render(&self.dialog_focus)
    }

    pub(crate) fn theme(&self) -> Theme {
        crate::theme::current()
    }

    pub(crate) fn handle_second_instance(
        &mut self,
        paths: Vec<PathBuf>,
        background: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::desktop::should_show_on_second_instance(background, &paths) {
            crate::log("second-instance: background no-op");
            return;
        }
        crate::log(&format!("second-instance: {} path(s)", paths.len()));
        if paths.is_empty() && !self.has_l3_modal(cx) {
            // A normal start asks for the saved tabs.
            self.keep_window(window, cx);
        }
        let mut files = Vec::new();
        for p in paths {
            if p.is_dir() {
                if let Err(e) = self.open_library(p, window, cx) {
                    self.show_toast(e, false, cx);
                }
            } else {
                files.push(p);
            }
        }
        if !files.is_empty() {
            self.open_paths(files, window, cx);
        }
        self.desktop.restore_hidden_window();
        if !crate::appshell::scripted() {
            window.activate_window();
            cx.activate(true);
        }
        if !self.focus_top_l3_modal(window, cx) && !self.blocks_shell_keys(cx) {
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn desktop_register(&mut self, cx: &mut Context<Self>) {
        let was = self.desktop.status.registered;
        let other = crate::settings::current().other_formats;
        match self.desktop.register(other) {
            Ok(()) => {
                let msg = if was { t("已更新文件关联") } else { t("已注册文件关联") };
                self.show_toast(msg, true, cx);
            }
            Err(e) => self.show_toast(e, false, cx),
        }
        cx.notify();
    }

    pub(crate) fn desktop_open_defaults(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = self.desktop.open_defaults() {
            self.show_toast(e, false, cx);
        }
        cx.notify();
    }

    fn sync_dock_visibility(&mut self, next: &Settings) {
        self.sidebar_visible = next.library_placement != LibraryPlacement::Hidden;
        if self.sidebar_visible { self.last_library_side = next.library_placement; }
        self.outline_visible = next.outline_placement != OutlinePlacement::Hidden;
        if self.outline_visible { self.last_outline_side = next.outline_placement; }
    }

    /// Updates the window's note style and keeps any open settings picture in step.
    pub(crate) fn update_note_style(
        &mut self,
        cx: &mut App,
        edit: impl FnOnce(&mut TextStyle, &mut App),
    ) {
        edit(&mut self.style, cx);
        if let Some(panel) = &self.settings_panel {
            panel.set_note_style(&self.style, cx);
        }
    }

    pub(crate) fn apply_settings(&mut self, next: Settings, window: &mut Window, cx: &mut Context<Self>) {
        let prev = crate::settings::current();
        let layout_change = crate::settings::LayoutChange::between(&prev, &next);
        let layout_changed = layout_change.any();
        let theme_changed = prev.theme != next.theme;
        let excluded_changed = prev.search_exclude != next.search_exclude;
        let outline_anchors_changed = prev.outline_anchors != next.outline_anchors;
        let other_formats_changed = prev.other_formats != next.other_formats;
        let split_changed = prev.rich_edit != next.rich_edit || prev.edit_split != next.edit_split;
        let only_split_changed = prev.split != next.split
            && Settings {
                split: prev.split,
                ..next.clone()
            } == prev;
        let only_dock_changed = (prev.library_placement != next.library_placement
            || prev.outline_placement != next.outline_placement)
            && Settings {
                library_placement: prev.library_placement,
                outline_placement: prev.outline_placement,
                ..next.clone()
            } == prev;

        crate::settings::set(next.clone());
        if let Some(panel) = &self.settings_panel {
            panel.show_change(layout_change, cx);
        }
        if let Err(e) = next.save(&self.settings) {
            crate::log(&format!("save settings failed: {e}"));
            self.show_toast(tf!("保存设置失败：{e}", e => e), false, cx);
        }
        if only_split_changed {
            self.note_peek.update(cx, |pk, cx| pk.apply_settings(self.style.clone(), next.preview_size, cx));
            self.settings_search.update(cx, |_, cx| cx.notify());
            cx.notify();
            return;
        }
        if next.library_placement == LibraryPlacement::Hidden {
            self.dismiss_list_peek(cx);
        }
        if only_dock_changed {
            self.sync_dock_visibility(&next);
            if self.outline_visible && prev.outline_placement == OutlinePlacement::Hidden {
                self.outline_view.update(cx, |_, cx| cx.notify());
            } else if !self.outline_visible && self.outline_view.read(cx).has_any_focus(window) {
                self.restore_focus_origin(window, cx);
            }
            if self.settings_panel.is_some() {
                self.settings_search.update(cx, |_, cx| cx.notify());
            }
            if self.last_vp_w <= crate::shell_style::sidebar::OVERLAY_MAX
                || self.last_vp_w <= crate::shell_style::outline::OVERLAY_MAX_RIGHT
            {
                if let Some(ed) = self.editor() {
                    ed.update(cx, |_, cx| cx.notify());
                }
            }
            cx.notify();
            return;
        }
        crate::ai_settings::sync_access(self, cx);
        if other_formats_changed {
            if let Err(e) = self.desktop.set_other_formats(next.other_formats) {
                self.show_toast(e, false, cx);
            }
            if let Some(tree) = self.tree.as_mut() {
                tree.refresh_all(cx);
            }
        }
        if excluded_changed {
            if let Some(index) = &self.library_index {
                let list = next.search_exclude.clone();
                index.update(cx, |lib, cx| lib.set_excluded(list, cx));
            }
            self.library_search_refresh(cx);
        }
        if theme_changed {
            crate::theme::set(next.theme);
            crate::theme::apply_window_theme(next.theme, cx);
        }
        if prev.language != next.language { self.apply_language(next.language, window, cx); }
        cx.set_text_rendering_mode(next.text_rendering.to_gpui_mode());
        self.sync_dock_visibility(&next);
        if !self.outline_visible && self.outline_view.read(cx).has_any_focus(window) {
            self.restore_focus_origin(window, cx);
        }
        crate::rawdraw::invalidate_color_caches();
        crate::fonts::ensure_registered_for_settings(&next, cx);
        let dpr = window.scale_factor();
        self.last_vp_w = f32::from(window.viewport_size().width);
        self.update_note_style(cx, |style, cx| {
            crate::theme::apply_to_text_style(style, crate::theme::palette());
            crate::settings::apply_to_text_style(style, &next, dpr, cx);
        });
        for ed in self.tabs.iter().filter_map(|tab| tab.editor()) {
            ed.update(cx, |ed, cx| {
                if outline_anchors_changed {
                    ed.outline_dirty = true;
                }
                ed.apply_settings(&next, layout_changed, dpr, cx);
                if split_changed {
                    ed.apply_edit_split_settings(window, cx);
                }
            });
        }
        if layout_changed {
            self.remeasure_open_review(cx);
        }
        self.note_peek.update(cx, |pk, cx| pk.apply_settings(self.style.clone(), next.preview_size, cx));
        cx.notify();
        // Every cached view (the outline, the inputs) is built anew.
        window.refresh();
    }

    /// Re-applies `TextStyle` across the shell and open notes when downloaded
    /// reading/UI/code fonts are registered or removed.
    pub(crate) fn fonts_store(&mut self) -> &mut crate::fonts::FontStore {
        &mut self.fonts
    }

    #[cfg(feature = "shot")]
    pub(crate) fn fonts_store_ref(&self) -> &crate::fonts::FontStore {
        &self.fonts
    }

    pub(crate) fn refresh_fonts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = crate::settings::current();
        crate::fonts::ensure_registered_for_settings(&s, cx);
        let dpr = window.scale_factor();
        self.last_vp_w = f32::from(window.viewport_size().width);
        let p = crate::theme::palette();
        self.update_note_style(cx, |style, cx| {
            crate::theme::apply_to_text_style(style, p);
            crate::settings::apply_to_text_style(style, &s, dpr, cx);
        });
        for tab in &self.tabs {
            if let Some(ed) = tab.editor() {
                ed.update(cx, |ed, cx| {
                    ed.apply_settings(&s, true, dpr, cx);
                });
            }
        }
        self.note_peek.update(cx, |pk, cx| pk.apply_settings(self.style.clone(), s.preview_size, cx));
        self.outline_view.update(cx, |_, cx| cx.notify());
        self.settings_search.update(cx, |_, cx| cx.notify());
        cx.notify();
        window.refresh();
    }

    pub(crate) fn set_theme(&mut self, next: Theme, window: &mut Window, cx: &mut Context<Self>) {
        let mut s = crate::settings::current();
        s.theme = next;
        self.apply_settings(s, window, cx);
    }

    pub(crate) fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_theme(self.theme().toggle(), window, cx);
    }

    pub(crate) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut s = crate::settings::current();
        if s.library_placement == LibraryPlacement::Hidden {
            s.library_placement = self.last_library_side;
        } else {
            self.last_library_side = s.library_placement;
            s.library_placement = LibraryPlacement::Hidden;
        }
        self.apply_settings(s, window, cx);
    }

    pub(crate) fn show_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar_visible {
            let mut s = crate::settings::current();
            s.library_placement = self.last_library_side;
            self.apply_settings(s, window, cx);
        }
    }

    pub(crate) fn toggle_outline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut s = crate::settings::current();
        if s.outline_placement == OutlinePlacement::Hidden {
            s.outline_placement = self.last_outline_side;
        } else {
            self.last_outline_side = s.outline_placement;
            s.outline_placement = OutlinePlacement::Hidden;
        }
        self.apply_settings(s, window, cx);
    }

    pub(crate) fn open_settings(&mut self, page: Option<PageId>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_inner(page, window, cx);
    }
    fn open_settings_inner(&mut self, page: Option<PageId>, window: &mut Window, cx: &mut Context<Self>) {
        let allowed = match self.top_l3_modal(cx) {
            None => !self.blocks_shell_keys(cx),
            Some(crate::appshell::TopModal::Settings) => self.tree_dialog.is_none(),
            Some(_) => false,
        };
        if !allowed { return; }
        let opening = self.settings_panel.is_none();
        if opening { self.before_shell_modal_open(true, window, cx); } else { self.dismiss_shell_menus(cx); }
        let target_page = Some(page.unwrap_or(self.settings_last_page)).filter(|p| PageId::visible().contains(p)).unwrap_or(PageId::Appearance);
        self.settings_last_page = target_page;
        if target_page == PageId::System { self.desktop.refresh_status(); }
        self.fonts.ensure_system_fonts(cx);
        if opening {
            let mut panel = SettingsPanelState::new(target_page);
            panel.init_controls(&self.style, cx);
            self.settings_panel = Some(panel);
            self.sync_shell_modal_open(cx);
            self.settings_search.update(cx, |f, cx| f.set_text("", cx));
            self.settings_focus.open_focus(window, cx);
        } else if let Some(panel) = &mut self.settings_panel {
            panel.show_page(target_page, cx);
            panel.open_select = None;
            panel.clear_kb_focus();
            panel.clear_info();
            panel.clear_anchors();
            panel.pane_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        }
        cx.notify();
    }

    pub(crate) fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_panel.is_some() { self.close_settings(window, cx); } else { self.open_settings(None, window, cx); }
    }
    pub(crate) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_panel.take().is_none() { return; }
        self.settings_search.update(cx, |f, cx| f.set_text("", cx));
        self.settings_focus.close();
        self.finish_shell_modal_close(window, cx);
        cx.notify();
    }

    pub(crate) fn select_settings_page(&mut self, page: PageId, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_settings_search(false, window, cx);
        self.settings_last_page = page;
        if page == PageId::System {
            self.desktop.refresh_status();
        }
        if let Some(panel) = &mut self.settings_panel {
            panel.show_page(page, cx);
            panel.highlighted_row = None;
            panel.open_select = None;
            panel.clear_kb_focus();
            panel.clear_info();
            panel.clear_anchors();
            panel.pane_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        }
        cx.notify();
    }

    pub(crate) fn toggle_settings_group(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.settings_panel else {
            return;
        };
        let now_open = panel.toggle_group(id);
        panel.open_select = None;
        panel.clear_anchors();
        if !now_open
            && let Some(info_key) = panel.info_open
            && crate::settings_ui::ROWS.iter().any(|r| r.key == info_key && r.group == id)
        {
            panel.info_open = None;
            panel.info_hover = None;
            panel.info_timer = None;
        }
        cx.notify();
    }

    pub(crate) fn clear_settings_search(&mut self, focus_input: bool, window: &mut Window, cx: &mut Context<Self>) {
        if focus_input {
            crate::find::search_field::clear_and_focus(&self.settings_search, window, cx);
        } else {
            self.settings_search.update(cx, |f, cx| f.set_text("", cx));
        }
        if let Some(panel) = &mut self.settings_panel {
            panel.clear_kb_focus();
            panel.clear_info();
        }
        self.on_settings_search_change(cx);
    }

    pub(crate) fn on_settings_search_change(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.settings_panel {
            panel.open_select = None;
            panel.clear_anchors();
            panel.pane_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        }
        cx.notify();
    }

    pub(crate) fn on_settings_search_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let search = self.settings_search.read(cx);
        if search.marked.is_some() {
            return;
        }
        let query = search.committed_text().into_owned();
        if let Some(hit) = search_rows(&query, &crate::settings::current(), &self.desktop.status)
            .first()
            .and_then(|g| g.rows.first().copied())
        {
            self.pick_settings_search_hit(hit.page, hit.key, window, cx);
        }
    }

    pub(crate) fn on_settings_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.settings_panel {
            if panel.open_select.take().is_some() {
                cx.notify();
                return;
            }
        }
        if !self.settings_search.read(cx).committed_text().is_empty() {
            self.clear_settings_search(true, window, cx);
            return;
        }
        self.close_settings(window, cx);
    }

    pub(crate) fn pick_settings_search_hit(
        &mut self,
        page: PageId,
        key: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let info = crate::settings_ui::hit_info_key(key, &self.settings_search.read(cx).committed_text());
        self.clear_settings_search(false, window, cx);
        self.settings_last_page = page;
        if let Some(panel) = &mut self.settings_panel {
            panel.show_page(page, cx);
            panel.open_select = None;
            panel.clear_info();
            panel.clear_anchors();
            if let Some(row) = crate::settings_ui::ROWS.iter().find(|r| r.key == key)
                && crate::settings_ui::is_collapsible_group(row.group)
            {
                panel.set_group_expanded(row.group, true);
            }
            let note = crate::settings_ui::row_note_for_key(key, &crate::settings::current());
            if info != key || !note.is_empty() {
                panel.info_open = Some(info);
            }
            panel.highlighted_row = Some(key);
            if page != PageId::Shortcuts { panel.set_pending_focus(crate::settings_ui::PendingFocus::RowControl(key)); }
            panel.highlight_gen = panel.highlight_gen.wrapping_add(1);
            let hgen = panel.highlight_gen;
            *panel.pending_scroll_row.borrow_mut() = Some(key);
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(
                        crate::shell_style::motion::SETTINGS_HIGHLIGHT_MS,
                    ))
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    if let Some(p) = &mut shell.settings_panel {
                        if p.highlight_gen == hgen {
                            p.highlighted_row = None;
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
        let target_fh = if key == "property-template" {
            self.settings_panel
                .as_ref()
                .and_then(|p| p.template_input.as_ref())
                .map(|t| t.read(cx).focus.clone())
        } else {
            None
        };
        window.focus(&target_fh.unwrap_or_else(|| self.settings_focus.handle.clone()), cx);
        cx.notify();
    }

    pub(crate) fn hover_settings_info(
        &mut self,
        key: &'static str,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &mut self.settings_panel else {
            return;
        };
        if hovered {
            if panel.info_open == Some(key) {
                return;
            }
            panel.info_hover = Some(key);
            let delay = std::time::Duration::from_millis(
                crate::shell_style::motion::INFO_TOOLTIP_HOVER_MS,
            );
            panel.info_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |shell, cx| {
                    if let Some(p) = &mut shell.settings_panel
                        && p.info_hover == Some(key)
                    {
                        p.info_open = Some(key);
                        cx.notify();
                    }
                });
            }));
        } else if panel.info_hover == Some(key) {
            panel.info_hover = None;
            panel.info_timer = None;
            if panel.info_open == Some(key) {
                panel.info_open = None;
                cx.notify();
            }
        }
    }

    pub(crate) fn show_settings_info(
        &mut self,
        key: &'static str,
        toggle_on_click: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &mut self.settings_panel else {
            return;
        };
        panel.info_timer = None;
        let pinned = panel.info_open == Some(key) && panel.info_hover != Some(key);
        panel.info_hover = None;
        panel.info_open = if toggle_on_click && pinned {
            None
        } else {
            Some(key)
        };
        cx.notify();
    }

    pub(crate) fn hide_settings_info(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.settings_panel
            && panel.info_open == Some(key)
        {
            panel.info_open = None;
            cx.notify();
        }
    }

    pub(crate) fn settings_focus_handle(&self) -> gpui::FocusHandle {
        self.settings_focus.handle.clone()
    }

    pub(crate) fn clear_settings_kb_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = &self.settings_panel {
            panel.clear_kb_focus();
        }
        window.focus(&self.settings_focus.handle, cx);
    }

    /// Tooltips hide at once on scroll (DESIGN §7).
    pub(crate) fn hide_all_settings_info(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.settings_panel
            && (panel.info_open.is_some() || panel.info_hover.is_some())
        {
            panel.info_open = None;
            panel.info_hover = None;
            panel.info_timer = None;
            cx.notify();
        }
    }

    pub(crate) fn toggle_settings_select(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.settings_panel else {
            return;
        };
        panel.info_open = None;
        panel.info_hover = None;
        panel.info_timer = None;
        if panel.open_select.as_ref().is_some_and(|o| o.row_key == key) {
            panel.open_select = None;
            cx.notify();
            return;
        }
        let s = crate::settings::current();
        if crate::settings_ui::is_key_disabled(key, &s) {
            return;
        }
        let Some((options, selected_ix)) = row_select_options(key, &s) else {
            return;
        };
        let Some(anchor) = panel.select_anchors.borrow().get(key).copied() else {
            return;
        };
        panel.open_select = Some(OpenSelect::new(key, options, selected_ix, anchor));
        cx.notify();
    }

    pub(crate) fn close_settings_select(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.settings_panel {
            if panel.open_select.take().is_some() {
                cx.notify();
            }
        }
    }

    pub(crate) fn pick_settings_select(
        &mut self,
        key: &'static str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = &mut self.settings_panel {
            panel.open_select = None;
        }
        let mut next = crate::settings::current();
        if apply_setting_kv(&mut next, key, value).is_ok() {
            self.apply_settings(next, window, cx);
            if !value.starts_with("family:") {
                for id in crate::settings_ui::reading_preset_packs(key, value) {
                    self.fonts.start_download(id, window, cx);
                }
            }
        } else {
            cx.notify();
        }
    }

    pub(crate) fn on_settings_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        crate::settings_ui::on_key_down(self, ev, window, cx);
    }

    pub(crate) fn allows_page_peek(&self, pos: gpui::Point<gpui::Pixels>, cx: &App) -> bool {
        !self.is_peek_blocked(cx)
            && !self.is_over_sidebar_list(pos)
            && !self.overlay_docks.iter().any(|cell| cell.get().is_some_and(|b| b.contains(&pos)))
    }

    pub(crate) fn top_shell_modal(&self, cx: &gpui::App) -> Option<crate::appshell::TopModal> {
        use crate::appshell::TopModal as M;
        if self.disk.quit_prompt.is_some() { Some(M::QuitPrompt) }
        else if self.showcase.has_prompt() { Some(M::ShowcasePrompt) }
        else if self.pending.is_some() { Some(M::CloseConfirm) }
        else if self.tree_dialog.as_ref().is_some_and(|d| !matches!(d, TreeDialog::NamePrompt { .. })) { Some(M::TreeDialog) }
        else if self.settings_panel.is_some() { Some(M::Settings) }
        else if self.tab_ext.group_dialog.is_some() { Some(M::GroupDialog) }
        else if self.multi_export.is_some() { Some(M::MultiExport) }
        else if self.note_peek.read(cx).has_modal() { Some(M::PeekModal) }
        else { None }
    }
    pub(crate) fn has_shell_modal(&self, cx: &gpui::App) -> bool { self.top_shell_modal(cx).is_some() }
    pub(crate) fn top_l3_modal(&self, cx: &gpui::App) -> Option<crate::appshell::TopModal> {
        self.top_shell_modal(cx).or_else(|| self.editor().and_then(|ed| ed.read(cx).top_own_l3_modal()).map(crate::appshell::TopModal::Editor))
    }
    pub(crate) fn has_l3_modal(&self, cx: &gpui::App) -> bool { self.top_l3_modal(cx).is_some() }
    pub(crate) fn capture_modal_return_focus(&mut self, w: &Window, cx: &App) {
        self.modal_return_focus = Some(crate::appshell::SaveAsFocus::capture_window(self, w, cx));
    }
    pub(crate) fn set_modal_return_focus_if_empty(&mut self, saved: crate::appshell::SaveAsFocus) {
        if self.modal_return_focus.is_none() { self.modal_return_focus = Some(saved); }
    }
    pub(crate) fn take_modal_return_focus(&mut self) -> Option<crate::appshell::SaveAsFocus> { self.modal_return_focus.take() }
    pub(crate) fn multi_export_focus_handle(&self, cx: &App) -> Option<FocusHandle> { self.multi_export.as_ref().map(|d| d.read(cx).focus.handle.clone()) }

    pub(crate) fn showcase(&self) -> &crate::showcase::ShowcaseState {
        &self.showcase
    }

    pub(crate) fn showcase_mut(&mut self) -> &mut crate::showcase::ShowcaseState {
        &mut self.showcase
    }

    pub(crate) fn set_multi_export(&mut self, dlg: Option<Entity<crate::export_ui::MultiExportDialog>>) {
        self.multi_export = dlg;
    }

    pub(crate) fn take_multi_export(&mut self) -> Option<Entity<crate::export_ui::MultiExportDialog>> {
        self.multi_export.take()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn multi_export_dialog(&self) -> Option<Entity<crate::export_ui::MultiExportDialog>> {
        self.multi_export.clone()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn file_drop_over(&self) -> bool {
        self.file_drop_over
    }

    fn set_file_drop_over(&mut self, over: bool, cx: &mut Context<Self>) {
        if self.file_drop_over != over {
            self.file_drop_over = over;
            cx.notify();
        }
    }

    fn clear_file_drop(&mut self, cx: &mut Context<Self>) {
        let was_over = self.file_drop_over;
        self.file_drop_over = false;
        if let Some(ed) = self.editor().cloned() {
            ed.update(cx, |e, cx| e.clear_image_drop_state(cx));
        }
        if was_over {
            cx.notify();
        }
    }

    fn handle_window_file_drop(
        &mut self,
        paths: &gpui::ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::imginsert::{DropClassification, classify_drop, format_drop_errors, plan_non_image_drop};

        if self.has_l3_modal(cx) {
            self.clear_file_drop(cx);
            return;
        }
        self.set_file_drop_over(false, cx);
        match classify_drop(paths.paths()) {
            DropClassification::Empty => self.clear_file_drop(cx),
            DropClassification::MixedError => {
                self.clear_file_drop(cx);
                self.show_toast(t("请将笔记文件和图片分开拖入，以免插入到错误的笔记。"), false, cx);
            }
            DropClassification::Images(images) => {
                if let Some(ed) = self.editor().cloned() {
                    ed.update(cx, |e, cx| e.on_dropped_images(&images, window, cx));
                } else {
                    self.show_toast(t("请先保存笔记，再插入本地图片。"), false, cx);
                }
            }
            DropClassification::NonImages(files) => {
                self.clear_file_drop(cx);
                match plan_non_image_drop(&files, crate::settings::current().other_formats) {
                    Err(msg) => self.show_toast(msg, false, cx),
                    Ok(mut plan) => {
                        let failed = self.open_each(std::mem::take(&mut plan.to_open), OpenDisposition::Default, Opener::Elsewhere, window, cx);
                        plan.errors.extend(failed);
                        if let Some(msg) = format_drop_errors(&plan.errors) {
                            self.show_toast(msg, false, cx);
                        }
                        cx.notify();
                    }
                }
            }
        }
    }

    pub(crate) fn toggle_wide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut next = crate::settings::current();
        next.wide = !next.wide;
        self.apply_settings(next, window, cx);
    }

    pub(super) fn open_button(cx: &Context<Self>) -> AnyElement {
        let p = crate::theme::palette();
        crate::icons::topbar_icon_box("topbar-open", crate::icons::Icon::Open, false)
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed))
            .tooltip(crate::tooltip::Tooltip::text(t("打开文件 Ctrl+O")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|shell, _, window, cx| shell.open_files_dialog(window, cx)))
            .into_any_element()
    }

    pub(super) fn save_button(cx: &Context<Self>) -> AnyElement {
        let p = crate::theme::palette();
        crate::icons::topbar_icon_box("topbar-save", crate::icons::Icon::Save, false)
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed))
            .tooltip(crate::tooltip::Tooltip::text(t("保存 Ctrl+S")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|shell, _, window, cx| shell.save_active(window, cx)))
            .into_any_element()
    }

    pub(super) fn width_toggle_button(wide: bool, cx: &Context<Self>) -> AnyElement {
        let p = crate::theme::palette();
        let tip = if wide { t("切换为窄版") } else { t("切换为宽版") };
        crate::icons::topbar_icon_box("width-toggle", crate::icons::Icon::Width, wide)
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed))
            .tooltip(crate::tooltip::Tooltip::text(tip))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|shell, _, window, cx| shell.toggle_wide(window, cx)))
            .into_any_element()
    }

    pub(super) fn settings_button(cx: &Context<Self>) -> AnyElement {
        let p = crate::theme::palette();
        crate::icons::topbar_icon_box("settings-open", crate::icons::Icon::Settings, false)
            .group("settings-open-btn")
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed))
            .tooltip(crate::tooltip::Tooltip::text(t("设置 (Ctrl+,)")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|shell, _, window, cx| shell.open_settings(None, window, cx)))
            .into_any_element()
    }

    pub(super) fn theme_button(cx: &Context<Self>) -> AnyElement {
        let p = crate::theme::palette();
        crate::icons::topbar_icon_box("theme-toggle", crate::icons::Icon::Theme, false)
            .group("theme-toggle-btn")
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed))
            .tooltip(crate::tooltip::Tooltip::text(t("切换深浅主题")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|shell, _, window, cx| shell.toggle_theme(window, cx)))
            .into_any_element()
    }

    pub(crate) fn is_fullscreen_ui(&self, window: &Window) -> bool {
        #[cfg(feature = "shot")]
        if let Some(fs) = self.win_chrome.scripted_fullscreen {
            return fs;
        }
        window.is_fullscreen()
    }

    pub(crate) fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.toggle_fullscreen();
        #[cfg(feature = "shot")]
        if crate::appshell::is_scripted() {
            self.win_chrome.scripted_fullscreen = Some(!self.is_fullscreen_ui(window));
        }
        cx.notify();
        window.defer(cx, |w, _| w.refresh());
    }

    pub(crate) fn sync_window_title(&mut self, window: &mut Window) {
        let active = self.active_tab().filter(|t| !t.is_start());
        let name = active.map(crate::tabbar_ext::tab_display_name);
        let dirty = active.is_some_and(|t| t.dirty);
        let mut title = crate::winchrome::window_title(name.as_deref(), dirty);
        if self.disk.kept_session.is_some() {
            title.push_str(t("（临时窗口）"));
        }
        if title != self.win_chrome.last_title {
            window.set_window_title(&title);
            self.win_chrome.last_title = title;
        }
    }

    #[cfg(feature = "shot")]
    fn render_icon_sheet(&self, cx: &Context<Self>) -> AnyElement {
        use crate::icons::{Icon, compact_icon_box, standard_icon_box};
        use crate::shell_style::{space, ui_font};

        let p = crate::theme::palette();
        let ui = crate::shell_style::ui_scale();
        let xs = ui.xs;
        let sm = ui.sm;
        let surface = |label: &'static str, bg: gpui::Hsla| {
            let mut cells = Vec::with_capacity(Icon::ALL.len());
            for (ix, ic) in Icon::ALL.iter().copied().enumerate() {
                cells.push(
                    div()
                        .w(px(136.0))
                        .h(px(ui.row_h))
                        .flex()
                        .items_center()
                        .child(compact_icon_box(("sheet-12", ix), ic, p.ink))
                        .child(standard_icon_box(("sheet-16", ix), ic, p.ink))
                        .child(
                            div()
                                .min_w_0()
                                .pl(px(space::S1))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(xs.size))
                                .line_height(px(xs.line_height))
                                .text_color(p.muted)
                                .child(ic.name()),
                        ),
                );
            }
            div()
                .flex_1()
                .w_full()
                .bg(bg)
                .p(px(space::S2))
                .flex()
                .flex_col()
                .gap(px(space::S1))
                .child(
                    div()
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .font_weight(sm.weight_strong)
                        .text_color(p.ink)
                        .child(label),
                )
                .child(div().flex().flex_wrap().gap(px(space::S1)).children(cells))
        };

        div()
            .id("icon-sheet")
            .size_full()
            .flex()
            .flex_col()
            .font(ui_font(cx))
            .child(surface("Icons 12 px / 16 px on paper", p.paper))
            .child(div().h(px(1.0)).w_full().bg(p.line))
            .child(surface("Icons 12 px / 16 px on panel", p.panel))
            .into_any_element()
    }

    pub fn accepting_input(&self) -> bool { self.pending.is_none() && self.disk.quit_prompt.is_none() }

    #[cfg(feature = "shot")]
    pub(crate) fn panel_scroll_offset(&self, kind: &str, cx: &App) -> Result<f32, String> {
        match kind.trim() {
            "settings" => self
                .settings_panel
                .as_ref()
                .map(|p| -f32::from(p.pane_scroll.offset().y))
                .ok_or_else(|| "settings panel is closed".into()),
            "tree" => self
                .tree
                .as_ref()
                .map(Tree::scroll_offset_y)
                .ok_or_else(|| "no library tree".into()),
            "outline" => Ok(self.outline_view.read(cx).scroll_offset_y()),
            "search" => self
                .search
                .as_ref()
                .and_then(crate::libsearch::LibrarySearch::scroll_offset_y)
                .ok_or_else(|| "library search results are closed".into()),
            "breadcrumb" => self
                .editor()
                .and_then(|ed| {
                    let ed = ed.read(cx);
                    ed.breadcrumb
                        .has_open_menu()
                        .then(|| ed.breadcrumb.menu_scroll_offset_y())
                })
                .ok_or_else(|| "breadcrumb menu is closed".into()),
            other => Err(format!(
                "unknown panel {other:?}; expected settings, tree, outline, search or breadcrumb"
            )),
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn mem_tabs(&self) -> Vec<(bool, Entity<Editor>)> {
        self.tabs
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.editor().map(|ed| (self.active == Some(i), ed.clone())))
            .collect()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn library_index_mem(&self, cx: &App) -> Option<marklore_index::store::StoreMemStats> {
        self.library_index
            .as_ref()
            .map(|idx| idx.read(cx).mem_stats())
    }
}

#[cfg(feature = "shot")]
thread_local! {
    static SHELL_RENDER_COUNT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "shot")]
pub(crate) fn shell_render_count() -> u64 {
    SHELL_RENDER_COUNT.get()
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "shot")]
        SHELL_RENDER_COUNT.set(SHELL_RENDER_COUNT.get() + 1);
        self.sync_ai_marks_on_render(cx);
        self.sync_window_title(window);
        let p = crate::theme::palette();
        let chrome = crate::theme::chrome(window, cx);
        let showing_start = self.is_showing_start();
        let start_el = showing_start.then(|| self.start_page(cx));
        if !showing_start {
            self.start_contents.update(cx, |s, cx| s.hidden(cx));
        }
        let vp_size = window.viewport_size();
        let viewport = f32::from(vp_size.width);
        self.last_vp_w = viewport;
        let cfg = crate::settings::current();
        let dpr = window.scale_factor();
        if self.style.dpr != dpr {
            self.update_note_style(cx, |style, cx| {
                crate::settings::apply_to_text_style(style, &cfg, dpr, cx);
            });
            self.note_peek.update(cx, |pk, cx| pk.apply_settings(self.style.clone(), cfg.preview_size, cx));
        }
        let lib_btn_right = match cfg.library_placement {
            LibraryPlacement::Right => true,
            LibraryPlacement::Left => false,
            LibraryPlacement::Hidden => self.last_library_side == LibraryPlacement::Right,
        };
        let out_btn_right = match cfg.outline_placement {
            OutlinePlacement::Right => true,
            OutlinePlacement::Left => false,
            OutlinePlacement::Hidden => self.last_outline_side == OutlinePlacement::Right,
        };
        let show_lib = self.tree.is_some()
            && cfg.library_placement != LibraryPlacement::Hidden
            && self.sidebar_visible;
        let show_out = cfg.outline_placement != OutlinePlacement::Hidden && self.outline_visible;
        let search_focus = crate::libsearch::focus_state(self, window, cx);

        let base_overlay = [
            viewport <= crate::shell_style::sidebar::OVERLAY_MAX,
            viewport <= crate::shell_style::outline::OVERLAY_MAX_RIGHT,
        ];
        let sides = dock_sides(cfg.library_placement, show_lib, cfg.outline_placement, show_out);
        let slides = [false, true].map(|right_side| {
            let id = if right_side { "right-dock-slide" } else { "left-dock-slide" };
            let side = sides[usize::from(right_side)];
            crate::motion::dock_slide(id, side.library, side.outline, base_overlay[usize::from(right_side)], window, cx)
        });

        // The library's dock takes the width dragged on its edge (T46); the
        // outline on its own keeps the responsive width.
        let out_w = crate::shell_style::sidebar::width(viewport);
        let lib_slide = slides[usize::from(lib_btn_right)];
        let lib_docked = self.tree.is_some()
            && lib_slide.visible
            && lib_slide.show_lib
            && !base_overlay[usize::from(lib_btn_right)];
        let other_w = if slides[usize::from(!lib_btn_right)].docked_flow { out_w } else { 0.0 };
        let column = cfg.narrow_column_width_px(f32::from(self.style.size)) + 2.0 * crate::shell_style::layout::NOTE_PAD_X;
        let lib_w = match self.tree.as_mut() {
            Some(tree) if lib_docked => tree.dock_width(viewport, other_w, column, lib_btn_right),
            _ => out_w,
        };
        let ui = crate::shell_style::ui_scale();
        let lib_handle = self.tree.as_ref().filter(|_| lib_docked && !lib_slide.sliding)
            .map(|tree| tree::resize_handle(tree, lib_w, window, cx));
        let render_dock = |right_side: bool, window: &Window, cx: &Context<Self>| -> Option<AnyElement> {
            let slide = slides[usize::from(right_side)];
            let has_lib = self.tree.is_some() && slide.show_lib;
            let has_out = slide.show_out;
            if !slide.visible || (!has_lib && !has_out) {
                return None;
            }
            let overlay = base_overlay[usize::from(right_side)];
            let two_btns = self.tree.is_some() && lib_btn_right == out_btn_right;
            let toggle_count = if two_btns { 2 } else { 1 };
            if has_lib && !has_out {
                let search = crate::libsearch::sidebar_parts(self, search_focus, cx);
                return Some(tree::sidebar(self.tree.as_ref().unwrap(), right_side, overlay, toggle_count, ui, search, chrome, window, cx));
            }
            let (header_left, header_right) = crate::shell_style::sidebar_header_insets(
                right_side,
                if has_lib { 0 } else { toggle_count },
                ui,
            );
            let out_section = outline_panel_section(
                self.outline_view.clone(),
                header_left,
                header_right,
                has_lib,
                ui,
            );
            if !has_lib {
                return Some(dock_container(viewport, right_side, vec![out_section], chrome, cx));
            }
            let lib_wrap = div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(tree::sidebar(self.tree.as_ref().unwrap(), right_side, false, toggle_count, ui,
                    crate::libsearch::sidebar_parts(self, search_focus, cx), chrome, window, cx))
                .into_any_element();
            Some(dock_container(viewport, right_side, vec![lib_wrap, out_section], chrome, cx))
        };

        let dock_w_at = |right_side: bool| {
            if right_side == lib_btn_right && slides[usize::from(right_side)].show_lib {
                lib_w
            } else {
                out_w
            }
        };
        let spacer_bg = if self.active.is_some() { p.reading_paper } else { chrome.paper };
        let place_dock = |right_side: bool, el: Option<AnyElement>| -> (Option<AnyElement>, Option<AnyElement>) {
            let bounds = &self.overlay_docks[usize::from(right_side)];
            bounds.set(None);
            let Some(el) = el else {
                return (None, None);
            };
            let dock_w = dock_w_at(right_side);
            let slide = slides[usize::from(right_side)];
            let as_overlay = base_overlay[usize::from(right_side)] || slide.sliding;
            let dx = px(if right_side { slide.shift } else { -slide.shift });
            let wrapper = div()
                .relative()
                .h_full()
                .w(px(dock_w))
                .flex_none()
                .when(as_overlay, |d| {
                    d.absolute()
                        .top_0()
                        .when(right_side, |d| d.right_0())
                        .when(!right_side, |d| d.left_0())
                        .occlude()
                        .child(crate::floating::record_bounds(bounds.clone(), None))
                })
                .when(slide.opacity < 1.0, |d| d.opacity(slide.opacity))
                .child(crate::motion::SlideOffset::new(dx, el))
                .into_any_element();
            if !as_overlay {
                (Some(wrapper), None)
            } else {
                let float = gpui::deferred(wrapper)
                    .with_priority(crate::shell_style::elevation::z::FLOAT_COMPACT)
                    .into_any_element();
                if slide.docked_flow {
                    (Some(div().w(px(dock_w)).h_full().flex_none().bg(spacer_bg).into_any_element()), Some(float))
                } else {
                    (None, Some(float))
                }
            }
        };
        let (left_flow, left_float) = place_dock(false, render_dock(false, window, cx));
        let (right_flow, right_float) = place_dock(true, render_dock(true, window, cx));
        let left_docked = slides[0].docked_flow;
        let right_docked = slides[1].docked_flow;
        let left_overlay = slides[0].visible && base_overlay[0];
        let right_overlay = slides[1].visible && base_overlay[1];
        let left_btns = usize::from(self.tree.is_some() && !lib_btn_right) + usize::from(!out_btn_right);
        let right_btns = usize::from(self.tree.is_some() && lib_btn_right) + usize::from(out_btn_right);
        let chrome_insets = crate::shell_style::ChromeInsets {
            left_toggle_clear: if left_docked { 0.0 } else { crate::shell_style::left_toggle_clearance(left_btns, ui) },
            right_toggle_clear: if right_docked { 0.0 } else { crate::shell_style::right_toggle_clearance(right_btns, ui) },
            left_overlay_w: if left_overlay { dock_w_at(false) } else { 0.0 },
            right_overlay_w: if right_overlay { dock_w_at(true) } else { 0.0 },
            editor_w: (viewport - if left_docked { dock_w_at(false) } else { 0.0 } - if right_docked { dock_w_at(true) } else { 0.0 }).max(0.0),
            preview_w: 0.0,
        };
        let has_top_banner = self.active_conflict().is_some_and(|(_, c)| !c.hidden)
            || self.has_proposal_bar(cx)
            || (self.pending.is_none() && self.message.is_some());
        let editor_insets = if has_top_banner {
            crate::shell_style::ChromeInsets {
                left_toggle_clear: 0.0,
                right_toggle_clear: 0.0,
                ..chrome_insets
            }
        } else {
            chrome_insets
        };
        // A review takes the whole width, also over a split note.
        let is_split = self.editor().is_some_and(|e| {
            e.read(cx).is_split_shown() && !self.is_reviewing(e.entity_id(), cx)
        });
        let preview_w = if is_split {
            crate::winresize::split_preview_width(
                chrome_insets.editor_w,
                self.split_drag.live_split.unwrap_or(cfg.split as f32),
            )
        } else {
            chrome_insets.editor_w
        };
        let editor_insets = crate::shell_style::ChromeInsets {
            preview_w,
            ..editor_insets
        };
        let active_ed = self.editor().cloned();
        let pane_resizing = self.split_drag.resizing || self.is_library_resizing();
        self.window_resize.sync(vp_size, active_ed.as_ref(), pane_resizing, cx, |s, cx| {
            let active = s.editor().cloned();
            let resizing = s.split_drag.resizing || s.is_library_resizing();
            s.window_resize.finish(active.as_ref(), resizing, cx);
        });
        if let Some(ed) = self.editor() {
            ed.read(cx).chrome_insets.set(editor_insets);
        }
        let (left_toggles, right_toggles) = {
            use crate::shell_style::layout;
            let mut left_group: Vec<AnyElement> = Vec::new();
            let mut right_group: Vec<AnyElement> = Vec::new();
            if self.tree.is_some() {
                let btn = tree::toggle_button(show_lib, ui, cx);
                if lib_btn_right {
                    right_group.push(btn);
                } else {
                    left_group.push(btn);
                }
            }
            let out_btn = outline_toggle_button(show_out, ui, cx);
            if out_btn_right {
                // On the right side, outline sits to the left of the library folder icon.
                right_group.insert(0, out_btn);
            } else {
                left_group.push(out_btn);
            }
            let toggle_row = |right_side: bool, group: Vec<AnyElement>, floating: bool| -> Option<AnyElement> {
                (!group.is_empty()).then(|| {
                    let edge = px(crate::shell_style::corner_toggle_edge(right_side));
                    let row = div()
                        .absolute()
                        .top(px(layout::PANEL_PAD_Y))
                        .when(!right_side, |d| d.left(edge))
                        .when(right_side, |d| d.right(edge))
                        .h(px(ui.control_h))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(crate::shell_style::CORNER_TOGGLE_GAP))
                        .children(group);
                    if floating {
                        gpui::deferred(row)
                            .with_priority(crate::shell_style::elevation::z::FLOAT_COMPACT)
                            .into_any_element()
                    } else {
                        row.into_any_element()
                    }
                })
            };
            (
                toggle_row(false, left_group, left_float.is_some()),
                toggle_row(true, right_group, right_float.is_some()),
            )
        };
        let mount_docks = |mut workspace: gpui::Div, editor_col: gpui::AnyElement| -> gpui::Div {
            if let Some(el) = left_flow {
                workspace = workspace.child(el);
            }
            workspace = workspace.child(editor_col);
            if let Some(el) = right_flow {
                workspace = workspace.child(el);
            }
            if let Some(el) = left_float {
                workspace = workspace.child(el);
            }
            if let Some(el) = right_float {
                workspace = workspace.child(el);
            }
            if let Some(el) = lib_handle {
                workspace = workspace.child(el);
            }
            if let Some(el) = left_toggles {
                workspace = workspace.child(el);
            }
            if let Some(el) = right_toggles {
                workspace = workspace.child(el);
            }
            workspace
        };

        #[cfg(feature = "shot")]
        if self.icon_sheet {
            return self.render_icon_sheet(cx);
        }

        let mut shell = {
            let active_editor = self.editor().cloned();
            let overlay_owner = active_editor.clone();
            let is_split = active_editor
                .as_ref()
                .is_some_and(|ed| ed.read(cx).is_split_shown());
            let content = match active_editor {
                Some(ed) => {
                    if let Some(review) = self.proposal_review_pane(&ed, cx) {
                        review
                    } else if is_split {
                        self.render_split_panes(&ed, window, cx)
                    } else {
                        ed.into_any_element()
                    }
                }
                None => start_el.unwrap_or_else(|| div().into_any_element()),
            };
            let editor_column = div().flex_1().min_w_0().h_full().flex().flex_col()
                .when(self.accepting_input(), |d| d.children(self.message.clone().map(|msg| {
                    use crate::shell_style::space;
                    let sm = crate::shell_style::ui_scale().sm;
                    div()
                        .min_h(px(crate::shell_style::ui_scale().control_h))
                        .flex()
                        .items_center()
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.danger)
                        .pl(px(chrome_insets.left_toggle_clear.max(space::S3)))
                        .pr(px(chrome_insets.right_toggle_clear.max(space::S3)))
                        .py(px(space::S1))
                        .child(msg)
                })))
                .children(self.conflict_bar(chrome_insets, cx))
                .children(self.proposal_bar(chrome_insets, cx))
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .child(content)
                        .children(overlay_owner.map(|ed| crate::motion::note_hover_overlay_layer(&ed, window, cx))),
                );
            let workspace = mount_docks(
                div().relative().flex_1().min_h_0().w_full().flex(),
                editor_column.into_any_element(),
            );
            let strip_el = tabs::strip(self, viewport, window, chrome, cx);
            div().relative().size_full().flex().flex_col()
                .bg(chrome.paper).text_color(p.ink).font(crate::shell_style::ui_font(cx))
                .track_focus(&self.focus).key_context("Library")
                .map(|d| crate::modes::shell_actions(d, cx))
                .map(|d| crate::appshell::shell_actions(d, cx))
                .on_mouse_down(MouseButton::Left, cx.listener(|s, ev: &gpui::MouseDownEvent, w, cx| {
                    s.close_tree_menu(false, w, cx);
                    s.close_tab_menu(false, w, cx);
                    s.on_shell_pointer_down_for_peek(ev.position, cx);
                }))
                .on_mouse_down(MouseButton::Right, cx.listener(|s, ev: &gpui::MouseDownEvent, w, cx| {
                    s.close_tree_menu(false, w, cx);
                    s.close_tab_menu(false, w, cx);
                    s.on_shell_pointer_down_for_peek(ev.position, cx);
                }))
                .on_mouse_move({
                    let shell = cx.entity().downgrade();
                    move |ev: &gpui::MouseMoveEvent, w, cx| {
                        let Some(shell) = shell.upgrade() else { return };
                        let strip = shell.update(cx, |s, cx| s.handle_shell_mouse_move(ev, w, cx));
                        if let Some(v) = strip { v.update(cx, |v, cx| v.update_tab_drag(ev.position.x, ev.pressed_button == Some(MouseButton::Left), w, cx)); }
                    }
                })
                .on_mouse_up(MouseButton::Left, cx.listener(|s, _, w, cx| s.handle_shell_mouse_up(w, cx)))
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Navigate(NavigationDirection::Back), cx.listener(|s, _, w, cx| {
                    cx.stop_propagation();
                    s.hardware_navigate(-1, "mouse", w, cx);
                }))
                .on_mouse_up(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(|s, _, w, cx| {
                    cx.stop_propagation();
                    s.hardware_navigate(1, "mouse", w, cx);
                }))
                .on_action(cx.listener(|s, _: &crate::libsearch::SearchLibrary, w, cx| s.focus_library_search(w, cx)))
                .on_action(cx.listener(|s, _: &NextTab, w, cx| s.cycle(false, w, cx)))
                .on_action(cx.listener(|s, _: &PreviousTab, w, cx| s.cycle(true, w, cx)))
                .on_action(cx.listener(|s, _: &CloseTab, w, cx| {
                    if let Some(ix) = s.active { s.close(ix, w, cx); }
                }))
                .on_action(cx.listener(|s, _: &OpenSettings, w, cx| s.toggle_settings(w, cx)))
                .on_action(cx.listener(|s, _: &NavBack, w, cx| s.travel_history(-1, w, cx)))
                .on_action(cx.listener(|s, _: &NavForward, w, cx| s.travel_history(1, w, cx)))
                .on_action(cx.listener(|s, _: &NavBackHardware, w, cx| s.hardware_navigate(-1, "key", w, cx)))
                .on_action(cx.listener(|s, _: &NavForwardHardware, w, cx| s.hardware_navigate(1, "key", w, cx)))
                .on_action(cx.listener(|s, _: &crate::winchrome::ToggleFullScreen, w, cx| s.toggle_fullscreen(w, cx)))
                .on_action(cx.listener(|_, _: &crate::menu_bar::MinimizeWindow, w, _| w.minimize_window()))
                .on_action(cx.listener(|_, _: &crate::menu_bar::ZoomWindow, w, _| w.zoom_window()))
                .on_action(cx.listener(|s, _: &crate::editor::ToggleBold, _, cx| {
                    if !s.has_l3_modal(cx) && let Some(src) = s.editor().and_then(|e| e.read(cx).toolbar_source()) {
                        src.update(cx, |v, cx| v.format(crate::sourceedit::Format::Bold, cx));
                    }
                }))
                .on_action(cx.listener(|s, _: &crate::editor::ToggleItalic, _, cx| {
                    if !s.has_l3_modal(cx) && let Some(src) = s.editor().and_then(|e| e.read(cx).toolbar_source()) {
                        src.update(cx, |v, cx| v.format(crate::sourceedit::Format::Italic, cx));
                    }
                }))
                .on_action(cx.listener(|s, _: &crate::editor::EditLink, w, cx| {
                    if !s.has_l3_modal(cx) && let Some(ed) = s.editor().cloned() && ed.read(cx).toolbar_source().is_some() {
                        ed.update(cx, |e, cx| e.open_source_link_form(w, cx));
                    }
                }))
                .on_action(cx.listener(|s, _: &crate::editor::toolbar::ToggleCode, _, cx| {
                    if !s.has_l3_modal(cx) && let Some(ed) = s.editor().cloned() && ed.read(cx).toolbar_source().is_some() {
                        ed.update(cx, |e, cx| e.run_toggle_code(cx));
                    }
                }))
                .on_action(cx.listener(|s, _: &crate::editor::toolbar::ToggleDetails, _, cx| {
                    if !s.has_l3_modal(cx) && let Some(src) = s.editor().and_then(|e| e.read(cx).toolbar_source()) {
                        src.update(cx, |v, cx| {
                            v.markdown_key(|b| Some(crate::editor::toolbar::markdown::details(b)), cx);
                        });
                    }
                }))
                .on_action(cx.listener(|s, _: &crate::editor::toolbar::InsertFootnote, _, cx| {
                    if !s.has_l3_modal(cx) && let Some(src) = s.editor().and_then(|e| e.read(cx).toolbar_source()) {
                        src.update(cx, |v, cx| {
                            v.markdown_key(|b| Some(crate::editor::toolbar::markdown::footnote(b)), cx);
                        });
                    }
                }))
                .child(crate::linkpreview::contents_events(self.note_peek.downgrade()))
                .child(strip_el).child(workspace)
        };
        if self.file_drop_over && (!cx.has_active_drag() || self.has_l3_modal(cx)) {
            self.file_drop_over = false;
        }
        if !self.has_l3_modal(cx) {
            if let Some(ed) = self.editor() {
                let (ctx_view, math_view) = {
                    let e = ed.read(cx);
                    (e.ctx_menu_view(), e.math_pop_view())
                };
                if let Some(v) = ctx_view {
                    shell = shell.child(v.cached(gpui::StyleRefinement::default().absolute().size_0()));
                }
                if let Some(v) = math_view {
                    shell = shell.child(v.cached(gpui::StyleRefinement::default().absolute().size_0()));
                }
            }
            if let Some(menu) = self.render_tree_menu(window, cx) {
                shell = shell.child(menu);
            }
            if let Some(menu) = self.render_tab_menu(window, cx) {
                shell = shell.child(menu);
            }
            if let Some(preview) = self.render_tab_preview(window, cx) {
                shell = shell.child(preview);
            }
        }
        let peek_visible = {
            let pk = self.note_peek.read(cx);
            pk.is_visible() && (!self.has_l3_modal(cx) || (pk.is_above_modal() && !pk.has_modal()))
        };
        if peek_visible
            && let Some(preview) = crate::linkpreview::render_peek_card(&self.note_peek, window, cx)
        {
            shell = shell.child(preview);
        }
        if let Some(toast) = self.render_shell_toast(cx) {
            shell = shell.child(toast);
        }
        if let Some(marks) = self.render_ai_marks(window, cx) {
            shell = shell.child(marks);
        }
        if let Some(proposals) = self.render_proposals_overlay(window, cx) {
            shell = shell.child(proposals);
        }
        if let Some(quit_prompt) = self.disk.quit_prompt.clone() {
            shell = shell.child(self.build_quit_dialog(&quit_prompt, cx).render(&self.dialog_focus));
        } else if let Some(showcase_dlg) = self.render_showcase_dialog(cx) {
            shell = shell.child(showcase_dlg);
        } else if let Some(ix) = self.pending.as_ref().and_then(|p| self.index_of_tab(p.id)) {
            shell = shell.child(self.prompt(ix, cx));
        } else if let Some(tree_dlg) = self.render_tree_dialog(cx) {
            shell = shell.child(tree_dlg);
        } else if let Some(panel) = &self.settings_panel {
            let (modal, close_popups) = crate::settings_ui::render_modal(
                panel,
                &self.settings_focus,
                &self.settings_search,
                &self.desktop.status,
                window,
                cx,
            );
            if close_popups {
                let shell_weak = cx.weak_entity();
                window.defer(cx, move |_, cx| {
                    let _ = shell_weak.update(cx, |s, cx| {
                        s.close_settings_select(cx);
                        s.hide_all_settings_info(cx);
                    });
                });
            }
            shell = shell.child(modal);
        } else if let Some(grp_dlg) = self.render_group_dialog(cx) {
            shell = shell.child(grp_dlg);
        } else if let Some(multi_dlg) = &self.multi_export {
            shell = shell.child(multi_dlg.clone());
        } else if let Some(peek_dlg) = self.note_peek.read(cx).render_modal() {
            shell = shell.child(peek_dlg);
        }
        if self.file_drop_over && !self.has_l3_modal(cx) {
            shell = shell.child(
                gpui::deferred(
                    div()
                        .absolute()
                        .inset_0()
                        .on_drop::<gpui::ExternalPaths>(cx.listener(|s, paths, w, cx| {
                            s.handle_window_file_drop(paths, w, cx);
                        }))
                        .on_file_drop_exit(cx.listener(|s, _, _, cx| s.clear_file_drop(cx)))
                        .child(crate::imginsert::window_drop_overlay_box()),
                )
                .with_priority(crate::shell_style::elevation::z::MODAL),
            );
        }
        shell
            .on_modifiers_changed(cx.listener(|s, ev, w, cx| {
                s.on_peek_modifiers(ev, crate::linkpreview::resting_pointer(w), w, cx);
            }))
            .capture_key_down(cx.listener(|s, ev: &KeyDownEvent, _, cx| {
                if s.file_drop_over && ev.keystroke.key == "escape" {
                    s.clear_file_drop(cx);
                    cx.stop_propagation();
                }
            }))
            .on_drag_move::<gpui::ExternalPaths>(cx.listener(
                |s, ev: &gpui::DragMoveEvent<gpui::ExternalPaths>, _, cx| {
                    s.set_file_drop_over(ev.bounds.contains(&ev.event.position) && !s.has_l3_modal(cx), cx);
                },
            ))
            .on_drop::<gpui::ExternalPaths>(cx.listener(|s, paths, w, cx| {
                s.handle_window_file_drop(paths, w, cx);
            }))
            .on_file_drop_exit(cx.listener(|s, _, _, cx| s.clear_file_drop(cx)))
            .into_any_element()
    }
}

pub(crate) const TOAST_UNDO_DURATION_MS: u64 = 9000;

pub(crate) const fn toast_duration_ms(can_undo: bool) -> u64 {
    if can_undo {
        TOAST_UNDO_DURATION_MS
    } else {
        crate::shell_style::motion::TOAST_DURATION_MS
    }
}

pub(crate) fn should_collapse_only_start<T>(tabs: &[T], is_start: impl Fn(&T) -> bool) -> bool {
    !tabs.is_empty() && tabs.iter().all(is_start)
}

#[cfg(test)]
mod tests {
    use super::{should_collapse_only_start, toast_duration_ms};

    #[test]
    fn collapse_only_start_matches_electron() {
        assert!(!should_collapse_only_start::<bool>(&[], |&b| b));
        assert!(should_collapse_only_start(&[true], |&b| b));
        assert!(!should_collapse_only_start(&[false], |&b| b));
        assert!(!should_collapse_only_start(&[false, true], |&b| b));
    }

    #[test]
    fn toast_duration_matches_electron_five_and_nine_seconds() {
        assert_eq!(toast_duration_ms(false), 5000);
        assert_eq!(toast_duration_ms(true), 9000);
    }

    // A note left through the Start tab is found again where it was left.
    #[cfg(feature = "shot")]
    #[test]
    fn back_past_the_start_tab_finds_the_place_in_the_note() {
        use marklore_core::edit::TextPath;
        let dir = std::env::temp_dir().join(format!("marklore-back-start-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.md"), dir.join("b.md"));
        std::fs::write(&a, "Line.\n\n".repeat(60)).unwrap();
        std::fs::write(&b, "# B\n").unwrap();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), Some(Vec::new()), true);
        shell.update(&mut cx, |s, w, cx| s.open_paths(vec![a.clone()], w, cx)).unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, w, cx| {
                let ed = s.editor().unwrap().clone();
                ed.update(cx, |e, _| {
                    e.caret.path = TextPath::top(40);
                    e.caret.at = 2;
                });
                s.open_start_tab(w, cx);
                assert!(s.editor().is_none());
                assert!(s.can_navigate(-1, cx));
            })
            .unwrap();
        cx.run_until_parked();
        shell.update(&mut cx, |s, w, cx| s.open_paths(vec![b.clone()], w, cx)).unwrap();
        cx.run_until_parked();
        shell
            .update(&mut cx, |s, w, cx| {
                s.travel_history(-1, w, cx);
                let e = s.editor().unwrap().read(cx);
                assert_eq!((e.caret.path.clone(), e.caret.at), (TextPath::top(40), 2));
            })
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
