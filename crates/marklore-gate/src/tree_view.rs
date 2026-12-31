use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Empty, Entity, FocusHandle, Font, MouseButton, Pixels, Point,
    Render, RenderOnce, WeakEntity, Window, canvas, div, px,
};
use marklore_core::treeops::CaseTwins;

use super::{
    LibraryRoots, Tree, TreeDrop, TreeEditing, folder_index_button_label, icons,
    indexrow, render_tree_row, space, tree_row_path,
};
use crate::editor::OpenDisposition;
use crate::motion;
use crate::shell::Shell;
use crate::theme::Palette;

impl TreeEditing {
    pub(crate) fn target_path(&self) -> &Path {
        match self {
            Self::Rename(p) => p,
            Self::New { parent, .. } => parent,
        }
    }

    pub(crate) fn remap(&mut self, moves: &[(String, String)], twins: &CaseTwins) {
        match self {
            Self::Rename(p) => {
                *p = PathBuf::from(twins.moved_path(&p.to_string_lossy(), moves));
            }
            Self::New { parent, .. } => {
                *parent = PathBuf::from(twins.moved_path(&parent.to_string_lossy(), moves));
            }
        }
    }
}

pub(crate) fn remap_name_prompt(
    dlg: &mut Option<crate::treedialogs::TreeDialog>,
    moves: &[(String, String)],
    twins: &CaseTwins,
) {
    if moves.is_empty() {
        return;
    }
    let Some(crate::treedialogs::TreeDialog::NamePrompt { kind, folder, .. }) = dlg.as_mut() else {
        return;
    };
    let old_folder = folder.clone();
    match kind {
        crate::treedialogs::NamePromptKind::Rename { old_name, .. } => {
            let next = PathBuf::from(twins.moved_path(
                &old_folder.join(&*old_name).to_string_lossy(),
                moves,
            ));
            if let Some(parent) = next.parent() {
                *folder = parent.to_path_buf();
            }
            if let Some(name) = next.file_name().map(|n| n.to_string_lossy().into_owned()) {
                *old_name = name;
            }
        }
        crate::treedialogs::NamePromptKind::CreateChildPage { under_name } => {
            let next = PathBuf::from(twins.moved_path(
                &old_folder.join(&*under_name).to_string_lossy(),
                moves,
            ));
            if let Some(parent) = next.parent() {
                *folder = parent.to_path_buf();
            }
            if let Some(name) = next.file_name().map(|n| n.to_string_lossy().into_owned()) {
                *under_name = name;
            }
        }
        crate::treedialogs::NamePromptKind::CreateNote
        | crate::treedialogs::NamePromptKind::CreateFolder => {
            *folder = PathBuf::from(twins.moved_path(
                &old_folder.to_string_lossy(),
                moves,
            ));
        }
    }
}

pub(super) fn sync_name_prompt_with_editing(
    dlg: &mut Option<crate::treedialogs::TreeDialog>,
    editing: &TreeEditing,
) {
    let Some(crate::treedialogs::TreeDialog::NamePrompt { kind, folder, .. }) = dlg.as_mut() else {
        return;
    };
    match (editing, kind) {
        (TreeEditing::Rename(path), crate::treedialogs::NamePromptKind::Rename { old_name, .. }) => {
            if let Some(parent) = path.parent() {
                *folder = parent.to_path_buf();
            }
            if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
                *old_name = name;
            }
        }
        (
            TreeEditing::New { parent, child: true },
            crate::treedialogs::NamePromptKind::CreateChildPage { under_name },
        ) => {
            if let Some(dir) = parent.parent() {
                *folder = dir.to_path_buf();
            }
            if let Some(name) = parent.file_name().map(|n| n.to_string_lossy().into_owned()) {
                *under_name = name;
            }
        }
        (
            TreeEditing::New { parent, child: false },
            crate::treedialogs::NamePromptKind::CreateNote
            | crate::treedialogs::NamePromptKind::CreateFolder,
        ) => {
            *folder = parent.clone();
        }
        _ => {}
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum TreePressTarget {
    Unlisted(PathBuf),
    Page(PathBuf),
    Row(PathBuf),
}

pub(super) fn on_left_press<D: gpui::InteractiveElement>(
    el: D,
    press: Rc<RefCell<Option<(TreePressTarget, Point<Pixels>)>>>,
    target: TreePressTarget,
    stop_prop: bool,
    on_release: impl Fn(&mut Window, &mut App) + 'static,
) -> D {
    let press_dn = press.clone();
    let target_dn = target.clone();
    el.capture_any_mouse_down(move |ev, window, _| {
        if ev.button == MouseButton::Left {
            window.prevent_default();
            *press_dn.borrow_mut() = Some((target_dn.clone(), ev.position));
        }
    })
    .on_mouse_up(MouseButton::Left, move |_, window, cx| {
        if stop_prop {
            cx.stop_propagation();
        }
        let matched = !cx.has_active_drag()
            && press.borrow().as_ref().is_some_and(|(t, _)| *t == target);
        *press.borrow_mut() = None;
        if matched {
            on_release(window, cx);
        }
    })
}

pub(super) struct TreeRowRenderCtx {
    pub(super) palette: &'static Palette,
    pub(super) ui: crate::shell_style::UiScale,
    pub(super) ui_font: Font,
    pub(super) nav_size: f32,
    pub(super) search_exclude: Vec<String>,
    pub(super) active_row_path: Option<PathBuf>,
    pub(super) tree_focused: bool,
    /// The last input was the keyboard (`focus::visible`), so rings may show.
    pub(super) keyboard: bool,
    pub(super) hovered_ix: Option<usize>,
    /// The note whose preview card is open from its row.
    pub(super) preview_row: Option<PathBuf>,
    pub(super) press_target: Rc<RefCell<Option<(TreePressTarget, Point<Pixels>)>>>,
}

/// The edge of a tree row (`DESIGN.md` §10), as `(accent 1 px edge, focus
/// ring)`: the `focus::ring` row box shows only while the tree holds focus
/// after keyboard input, so a mouse click never draws it; a selected row that
/// is not the open note otherwise keeps its `1 px` accent edge.
pub(super) fn row_focus_look(selected: bool, current: bool, focused: bool, keyboard: bool) -> (bool, bool) {
    let ring = focused && keyboard;
    (selected && !current && !ring, ring)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TreeListSnapshot {
    rows_rev: u64,
    theme: crate::theme::Theme,
    settings_rev: u64,
    active_path: Option<PathBuf>,
    selected_row: Option<PathBuf>,
    selected_unlisted: Option<PathBuf>,
    focus_index_btn: bool,
    focused: bool,
    /// The tree holds focus after keyboard input: its focus ring shows.
    kb_ring: bool,
    editing: Option<TreeEditing>,
    drag_drop: Option<TreeDrop>,
    dragging: bool,
    kb_tip: bool,
    focused_folder: Option<PathBuf>,
}

#[derive(Clone)]
pub(super) struct TreeListProps {
    shell: WeakEntity<Shell>,
    snap: TreeListSnapshot,
}

impl PartialEq for TreeListProps {
    fn eq(&self, other: &Self) -> bool {
        self.shell.entity_id() == other.shell.entity_id() && self.snap == other.snap
    }
}

pub(super) struct TreeListView {
    props: Rc<RefCell<TreeListProps>>,
    focus_subs: Option<(FocusHandle, Vec<gpui::Subscription>)>,
    press_target: Rc<RefCell<Option<(TreePressTarget, Point<Pixels>)>>>,
    hovered_ix: Rc<Cell<Option<usize>>>,
    pointer_pos: Rc<Cell<Option<Point<Pixels>>>>,
    list_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    drawn_row_h: Rc<Cell<f32>>,
    /// The note whose preview card is open from its row, and the
    /// subscription that keeps it current as the card opens and closes.
    preview_row: Option<PathBuf>,
    peek_sub: Option<gpui::Subscription>,
}

impl TreeListView {
    fn new(props: Rc<RefCell<TreeListProps>>) -> Self {
        Self {
            props,
            focus_subs: None,
            press_target: Rc::new(RefCell::new(None)),
            hovered_ix: Rc::new(Cell::new(None)),
            pointer_pos: Rc::new(Cell::new(None)),
            list_bounds: Rc::new(Cell::new(None)),
            drawn_row_h: Rc::new(Cell::new(0.0)),
            preview_row: None,
            peek_sub: None,
        }
    }
}

/// The tree row whose preview card is open: it keeps its hover background
/// while the pointer is on the card.
fn tree_preview_row(shell: &Shell, cx: &App) -> Option<PathBuf> {
    shell.note_peek().read(cx).tree_row().map(Path::to_owned)
}

fn start_tree_row_drag(
    shell: &Entity<Shell>,
    path: &Path,
    window: &mut Window,
    cx: &mut App,
) {
    shell.update(cx, |shell, cx| {
        let Some(entry) = shell.tree.as_ref().and_then(|t| {
            if t.drag.is_some() {
                return None;
            }
            t.rows.iter().find_map(|r| {
                let top = t.focused_folder.is_none() && r.entry.directory && r.depth == 0;
                (!r.separator
                    && !r.input
                    && !top
                    && !marklore_core::treeops::is_index_name(&r.entry.name)
                    && r.entry.path == path)
                    .then(|| r.entry.clone())
            })
        }) else {
            return;
        };
        shell.tree_drag_start(&entry, window, cx);
    });
}

pub(super) fn row_ix_at(
    list_bounds: Bounds<Pixels>,
    scroll_y: Pixels,
    pos: Point<Pixels>,
    rows_len: usize,
    row_h: f32,
) -> Option<usize> {
    if !list_bounds.contains(&pos) {
        return None;
    }
    let rel_y = f32::from(pos.y - list_bounds.origin.y - scroll_y);
    if rel_y < 0.0 {
        return None;
    }
    let ix = (rel_y / row_h) as usize;
    (ix < rows_len).then_some(ix)
}

fn is_name_box_row(tree: &Tree, ix: usize) -> bool {
    tree.rows.get(ix).is_some_and(|row| {
        row.input
            || matches!(
                &tree.editing,
                Some(TreeEditing::Rename(p)) if marklore_core::backlinks::same_path(p, &row.entry.path)
            )
    })
}

pub(super) fn hovered_row_at(
    tree: &Tree,
    list_bounds: Bounds<Pixels>,
    scroll_y: Pixels,
    pos: Point<Pixels>,
    active_drag: bool,
    row_h: f32,
) -> Option<usize> {
    if active_drag || tree.drag.is_some() {
        return None;
    }
    let ix = row_ix_at(list_bounds, scroll_y, pos, tree.rows.len(), row_h)?;
    (!is_name_box_row(tree, ix)).then_some(ix)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TreeRowClick {
    Drop,
    ToggleTop,
    ToggleChild,
    OpenNote,
}

pub(super) fn classify_tree_click(
    roots: Option<(&LibraryRoots, Option<&Path>)>,
    path: &Path,
    top: bool,
    directory: bool,
) -> TreeRowClick {
    if !roots.is_some_and(|(r, out)| r.root_for(path).is_some() || out.is_some_and(|o| path.starts_with(o))) {
        return TreeRowClick::Drop;
    }
    if top {
        TreeRowClick::ToggleTop
    } else if directory {
        TreeRowClick::ToggleChild
    } else {
        TreeRowClick::OpenNote
    }
}

fn row_indent(tree: &Tree, ix: usize) -> Pixels {
    px(indexrow::indent_px(tree.hierarchy.row(ix).map_or(0, |r| r.depth)))
}

fn populate_visible_row_bounds(state: &Shell, list_bounds: Bounds<Pixels>, row_h: f32) {
    let Some(tree) = state.tree.as_ref() else {
        return;
    };
    let scroll_y = tree.scroll.0.borrow().base_handle.offset().y;
    let scroll_top = (-f32::from(scroll_y)).max(0.0);
    let rh = row_h;
    let first = (scroll_top / rh).floor() as usize;
    let end = ((scroll_top + f32::from(list_bounds.size.height)) / rh)
        .ceil()
        .min(tree.rows.len() as f32) as usize;
    let mut row_bounds = tree.row_bounds.borrow_mut();
    row_bounds.clear();
    #[cfg(feature = "shot")]
    let mut unlisted_bounds = tree.unlisted_bounds.borrow_mut();
    #[cfg(feature = "shot")]
    unlisted_bounds.clear();
    for ix in first..end.min(tree.rows.len()) {
        let row = &tree.rows[ix];
        let renaming = matches!(&tree.editing, Some(TreeEditing::Rename(p)) if marklore_core::backlinks::same_path(p, &row.entry.path));
        if row.input || renaming {
            continue;
        }
        let indent = row_indent(tree, ix);
        let b = Bounds {
            origin: gpui::point(
                list_bounds.origin.x + indent,
                list_bounds.origin.y + scroll_y + px(ix as f32 * rh),
            ),
            size: gpui::size((list_bounds.size.width - indent).max(px(0.0)), px(rh)),
        };
        if row.separator {
            #[cfg(feature = "shot")]
            unlisted_bounds.insert(row.entry.path.clone(), b);
        } else {
            row_bounds.insert(row.entry.path.clone(), b);
        }
    }
}

fn tree_row_press_target(
    state: &Shell,
    ix: usize,
    pos: Point<Pixels>,
    list_bounds: Bounds<Pixels>,
) -> Option<TreePressTarget> {
    let tree = state.tree.as_ref()?;
    let row = tree.rows.get(ix)?;
    let renaming = matches!(&tree.editing, Some(TreeEditing::Rename(p)) if marklore_core::backlinks::same_path(p, &row.entry.path));
    if row.input || renaming || pos.x < list_bounds.origin.x + row_indent(tree, ix) {
        return None;
    }
    if row.separator {
        return Some(TreePressTarget::Unlisted(row.entry.path.clone()));
    }
    let dir = row.entry.directory;
    let top = tree.focused_folder.is_none() && dir && row.depth == 0;
    let outside = top && tree.outside.as_ref() == Some(&row.entry.path);
    let has_idx = folder_index_button_label(row.index_name.as_deref(), dir, top, outside).is_some();
    if has_idx && pos.x >= list_bounds.right() - px(space::INSET_HAIR + icons::COMPACT_BOX + 2.0) {
        return None;
    }
    Some(TreePressTarget::Row(row.entry.path.clone()))
}

/// The row of a note at `pos`.
fn note_row_at(state: &Shell, list_bounds: Bounds<Pixels>, scroll_y: Pixels, pos: Point<Pixels>, row_h: f32) -> Option<TreePressTarget> {
    let tree = state.tree.as_ref()?;
    let ix = row_ix_at(list_bounds, scroll_y, pos, tree.rows.len(), row_h)?;
    let target = tree_row_press_target(state, ix, pos, list_bounds)?;
    let row = &tree.rows[ix];
    (!row.separator && !row.entry.directory).then_some(target)
}

fn handle_tree_row_click(
    shell: &Entity<Shell>,
    target: TreePressTarget,
    disposition: OpenDisposition,
    window: &mut Window,
    cx: &mut App,
) {
    shell.update(cx, |shell, cx| match target {
        TreePressTarget::Unlisted(folder) => {
            if let Some(tree) = shell.tree.as_mut().filter(|t| t.root_for(&folder).is_some()) {
                tree.selected_unlisted = Some(folder.clone());
                tree.selected_row = None;
                tree.toggle_unlisted(&folder, cx);
                window.focus(&tree.focus, cx);
            }
        }
        TreePressTarget::Row(path) => {
            shell.dismiss_list_peek(cx);
            let Some((top, dir)) = shell.tree.as_ref().and_then(|t| {
                let r = t.rows.iter().find(|r| !r.separator && r.entry.path == path)?;
                Some((
                    t.focused_folder.is_none() && r.entry.directory && r.depth == 0,
                    r.entry.directory,
                ))
            }) else {
                return;
            };
            let plan = classify_tree_click(
                shell.tree.as_ref().map(|t| (&t.roots, t.outside.as_deref())),
                &path,
                top,
                dir,
            );
            if let Some(tree) = (plan != TreeRowClick::Drop).then(|| shell.tree.as_mut()).flatten() {
                tree.selected_row = Some(path.clone());
                tree.selected_unlisted = None;
                tree.focus_index_btn = false;
                tree.kb_tip = false;
                if plan == TreeRowClick::ToggleChild {
                    tree.toggle_child(path.clone(), cx);
                }
            } else {
                return;
            }
            if plan == TreeRowClick::ToggleTop {
                shell.toggle_tree_folder(&path, cx);
            } else if plan == TreeRowClick::OpenNote {
                shell.open(&path, disposition, window, cx);
            }
            if let Some(tree) = &shell.tree {
                window.focus(&tree.focus, cx);
            }
        }
        TreePressTarget::Page(_) => {}
    });
}

fn handle_tree_row_right_click(
    shell: &Entity<Shell>,
    ix: usize,
    pos: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    shell.update(cx, |shell, cx| {
        let Some((rpath, top)) = shell.tree.as_ref().and_then(|t| {
            let row = t.rows.get(ix)?;
            let renaming = matches!(&t.editing, Some(TreeEditing::Rename(p)) if marklore_core::backlinks::same_path(p, &row.entry.path));
            if row.separator || row.input || renaming {
                return None;
            }
            Some((
                row.entry.path.clone(),
                t.focused_folder.is_none() && row.entry.directory && row.depth == 0,
            ))
        }) else {
            return false;
        };
        shell.dismiss_list_peek(cx);
        if let Some(tree) = shell.tree.as_mut() {
            tree.kb_tip = false;
            tree.focus_index_btn = false;
            tree.selected_unlisted = None;
        }
        if let Some(target) = shell.tree_target_for_row(&rpath, top, cx) {
            shell.open_tree_menu(target, pos, window, cx);
        }
        true
    })
}

impl Render for TreeListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell_weak = self.props.borrow().shell.clone();
        let Some(shell) = shell_weak.upgrade() else {
            return div().size_full().into_any_element();
        };
        let state = shell.read(cx);
        let Some(tree) = state.tree.as_ref() else {
            return div().size_full().into_any_element();
        };
        *tree.list_view.borrow_mut() = Some(cx.weak_entity());
        #[cfg(feature = "shot")]
        tree.index_btn_bounds.borrow_mut().clear();
        let settings = crate::settings::current();
        let ui = crate::shell_style::ui_scale_for(settings.ui_size);
        let row_h = ui.row_h;
        let prev_row_h = self.drawn_row_h.replace(row_h);
        if prev_row_h > 0.0 && (prev_row_h - row_h).abs() > 1e-3 {
            let base = tree.scroll.0.borrow().base_handle.clone();
            let mut offset = base.offset();
            if offset.y < px(0.0) {
                offset.y = px(f32::from(offset.y) * (row_h / prev_row_h));
                base.set_offset(offset);
            }
        }
        let focus_handle = tree.focus.clone();
        self.preview_row = tree_preview_row(state, cx);
        if let Some(bounds) = self.list_bounds.get() {
            let scroll_y = tree.scroll.0.borrow().base_handle.offset().y;
            let next_ix = self.pointer_pos.get().and_then(|pos| {
                hovered_row_at(tree, bounds, scroll_y, pos, cx.has_active_drag(), row_h)
            });
            self.hovered_ix.set(next_ix);
        }
        let row_ctx = Rc::new(TreeRowRenderCtx {
            palette: crate::theme::palette(),
            ui,
            ui_font: crate::shell_style::ui_font(cx),
            nav_size: ui.sm.size,
            search_exclude: settings.search_exclude,
            active_row_path: state.active_path().map(|p| tree_row_path(p).to_path_buf()),
            tree_focused: focus_handle.is_focused(window),
            keyboard: crate::shell_style::focus::visible(window),
            hovered_ix: self.hovered_ix.get(),
            preview_row: self.preview_row.clone(),
            press_target: self.press_target.clone(),
        });
        let list_shell = shell.clone();
        let (rows, wheel_handle) = tree.hierarchy.uniform_element("library-tree", move |range, _window, cx| {
            let state = list_shell.read(cx);
            let Some(tree) = state.tree.as_ref() else {
                return range.map(|_| Empty.into_any_element()).collect();
            };
            range
                .map(|ix| render_tree_row(&list_shell, state, tree, ix, &row_ctx))
                .collect()
        });
        if self
            .focus_subs
            .as_ref()
            .is_none_or(|(fh, _)| fh != &focus_handle)
        {
            let sh_focus = shell_weak.clone();
            let sh_blur = shell_weak.clone();
            let subs = vec![
                cx.on_focus(&focus_handle, window, move |_, window, cx| {
                    let _ = sh_focus.update(cx, |s, cx| s.capture_focus_origin(window, cx));
                    cx.notify();
                }),
                cx.on_blur(&focus_handle, window, move |_, window, cx| {
                    let _ = sh_blur.update(cx, |s, cx| s.capture_focus_origin(window, cx));
                    cx.notify();
                }),
            ];
            self.focus_subs = Some((focus_handle.clone(), subs));
        }
        if self.peek_sub.is_none() {
            let peek = shell.read(cx).note_peek().clone();
            self.peek_sub = Some(cx.observe(&peek, |v: &mut TreeListView, peek, cx| {
                let row = peek.read(cx).tree_row().map(Path::to_owned);
                if v.preview_row != row {
                    v.preview_row = row;
                    cx.notify();
                }
            }));
        }
        let view_id = cx.entity_id();
        let list_bounds_paint = self.list_bounds.clone();
        let bounds_shell = shell_weak.clone();
        let scroll_shell = shell_weak.clone();
        let (bounds_dn, bounds_up, bounds_rt, bounds_mv) = (
            self.list_bounds.clone(),
            self.list_bounds.clone(),
            self.list_bounds.clone(),
            self.list_bounds.clone(),
        );
        let (scroll_dn, scroll_up, scroll_rt, scroll_mv) = (
            wheel_handle.clone(),
            wheel_handle.clone(),
            wheel_handle.clone(),
            wheel_handle.clone(),
        );
        let (bounds_mid_dn, bounds_mid_up) = (self.list_bounds.clone(), self.list_bounds.clone());
        let (scroll_mid_dn, scroll_mid_up) = (wheel_handle.clone(), wheel_handle.clone());
        let (press_mid_dn, press_mid_up) = (self.press_target.clone(), self.press_target.clone());
        let (shell_mid_dn, shell_mid_up) = (shell.clone(), shell.clone());
        let (shell_dn, shell_up, shell_rt, shell_mv) =
            (shell.clone(), shell.clone(), shell.clone(), shell);
        let (press_dn, press_up, press_mv) = (
            self.press_target.clone(),
            self.press_target.clone(),
            self.press_target.clone(),
        );
        let (hovered_dn, hovered_mv, hovered_up, hovered_ex, hovered_paint) = (
            self.hovered_ix.clone(),
            self.hovered_ix.clone(),
            self.hovered_ix.clone(),
            self.hovered_ix.clone(),
            self.hovered_ix.clone(),
        );
        let (pointer_dn, pointer_mv, pointer_up, pointer_rt, pointer_ex, pointer_scroll, pointer_paint) = (
            self.pointer_pos.clone(),
            self.pointer_pos.clone(),
            self.pointer_pos.clone(),
            self.pointer_pos.clone(),
            self.pointer_pos.clone(),
            self.pointer_pos.clone(),
            self.pointer_pos.clone(),
        );
        let (shell_ex, scroll_ex) = (shell_weak.clone(), wheel_handle.clone());
        let bounds_ex = self.list_bounds.clone();
        div()
            .id("library-tree-view")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .capture_any_mouse_down(move |ev, window, cx| {
                if ev.button != MouseButton::Left {
                    return;
                }
                pointer_dn.set(Some(ev.position));
                let Some(bounds) = bounds_dn.get() else {
                    return;
                };
                let (hover_ix, target) = {
                    let state = shell_dn.read(cx);
                    let Some(tree) = state.tree.as_ref() else {
                        return;
                    };
                    let scroll_y = scroll_dn.offset().y;
                    let hover_ix = hovered_row_at(tree, bounds, scroll_y, ev.position, cx.has_active_drag(), row_h);
                    let target = row_ix_at(bounds, scroll_y, ev.position, tree.rows.len(), row_h)
                        .and_then(|ix| tree_row_press_target(state, ix, ev.position, bounds));
                    (hover_ix, target)
                };
                if hovered_dn.get() != hover_ix {
                    hovered_dn.set(hover_ix);
                    cx.notify(view_id);
                }
                if let Some(target) = target {
                    window.prevent_default();
                    *press_dn.borrow_mut() = Some((target, ev.position));
                }
            })
            .on_mouse_move(move |ev, window, cx| {
                pointer_mv.set(Some(ev.position));
                if ev.pressed_button == Some(MouseButton::Left) {
                    let start_path = press_mv.borrow().as_ref().and_then(|(t, down_pos)| {
                        let d = f32::from(ev.position.x - down_pos.x)
                            .hypot(f32::from(ev.position.y - down_pos.y));
                        if d > space::S1 {
                            match t {
                                TreePressTarget::Row(p) => Some(p.clone()),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    });
                    if let Some(path) = start_path {
                        *press_mv.borrow_mut() = None;
                        if hovered_mv.replace(None).is_some() {
                            cx.notify(view_id);
                        }
                        start_tree_row_drag(&shell_mv, &path, window, cx);
                        return;
                    }
                }
                let next_ix = bounds_mv.get().and_then(|b| {
                    let state = shell_mv.read(cx);
                    let tree = state.tree.as_ref()?;
                    hovered_row_at(tree, b, scroll_mv.offset().y, ev.position, cx.has_active_drag(), row_h)
                });
                if next_ix != hovered_mv.get() {
                    hovered_mv.set(next_ix);
                    cx.notify(view_id);
                }
            })
            .on_mouse_up(MouseButton::Left, move |ev, window, cx| {
                pointer_up.set(Some(ev.position));
                let Some((target, _)) = press_up.borrow_mut().take() else {
                    return;
                };
                if cx.has_active_drag() {
                    return;
                }
                let Some(bounds) = bounds_up.get() else {
                    return;
                };
                let (next_ix, matched) = {
                    let state = shell_up.read(cx);
                    let Some(tree) = state.tree.as_ref() else {
                        return;
                    };
                    let scroll_y = scroll_up.offset().y;
                    let hover_ix = hovered_row_at(tree, bounds, scroll_y, ev.position, false, row_h);
                    let matched = row_ix_at(bounds, scroll_y, ev.position, tree.rows.len(), row_h)
                        .and_then(|ix| tree_row_press_target(state, ix, ev.position, bounds))
                        .as_ref()
                        == Some(&target);
                    (hover_ix, matched)
                };
                if hovered_up.get() != next_ix {
                    hovered_up.set(next_ix);
                    cx.notify(view_id);
                }
                if matched {
                    handle_tree_row_click(&shell_up, target, OpenDisposition::of(&ev.modifiers), window, cx);
                }
            })
            // The middle button opens a note in a new tab.
            .on_mouse_down(MouseButton::Middle, move |ev, _, cx| {
                let target = bounds_mid_dn
                    .get()
                    .filter(|_| !cx.has_active_drag())
                    .and_then(|bounds| note_row_at(shell_mid_dn.read(cx), bounds, scroll_mid_dn.offset().y, ev.position, row_h));
                *press_mid_dn.borrow_mut() = target.map(|target| (target, ev.position));
            })
            .on_mouse_up(MouseButton::Middle, move |ev, window, cx| {
                let Some((target, _)) = press_mid_up.borrow_mut().take() else {
                    return;
                };
                let released = bounds_mid_up
                    .get()
                    .and_then(|bounds| note_row_at(shell_mid_up.read(cx), bounds, scroll_mid_up.offset().y, ev.position, row_h));
                if released.as_ref() == Some(&target) {
                    handle_tree_row_click(&shell_mid_up, target, OpenDisposition::NewTab, window, cx);
                }
            })
            .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                pointer_rt.set(Some(ev.position));
                let Some(bounds) = bounds_rt.get() else {
                    return;
                };
                let len = shell_rt.read(cx).tree.as_ref().map_or(0, |t| t.rows.len());
                let Some(ix) = row_ix_at(bounds, scroll_rt.offset().y, ev.position, len, row_h) else {
                    return;
                };
                if handle_tree_row_right_click(&shell_rt, ix, ev.position, window, cx) {
                    cx.stop_propagation();
                }
            })
            .on_hover(move |hovered, window, cx| {
                if !*hovered {
                    pointer_ex.set(None);
                    if hovered_ex.replace(None).is_some() {
                        cx.notify(view_id);
                    }
                } else if !window.last_input_was_touch() {
                    let pos = window.mouse_position();
                    pointer_ex.set(Some(pos));
                    let next_ix = bounds_ex.get().and_then(|b| {
                        let shell = shell_ex.upgrade()?;
                        let state = shell.read(cx);
                        let tree = state.tree.as_ref()?;
                        hovered_row_at(tree, b, scroll_ex.offset().y, pos, cx.has_active_drag(), row_h)
                    });
                    if hovered_ex.replace(next_ix) != next_ix {
                        cx.notify(view_id);
                    }
                }
            })
            .child(rows.flex_1().min_h_0())
            .child(crate::smooth_scroll::wheel_for_handle(
                "library-tree-smooth",
                wheel_handle,
                Some(Rc::new(move |window, cx| {
                    if !window.last_input_was_touch() {
                        pointer_scroll.set(Some(window.mouse_position()));
                    }
                    if let Some(shell) = scroll_shell.upgrade() {
                        shell.update(cx, |s, cx| s.on_sidebar_list_scrolled(cx));
                    }
                })),
            ))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        list_bounds_paint.set(Some(bounds));
                        if let Some(s) = bounds_shell.upgrade() {
                            let state = s.read(cx);
                            populate_visible_row_bounds(state, bounds, row_h);
                            if let Some(tree) = state.tree.as_ref() {
                                let scroll_y = tree.scroll.0.borrow().base_handle.offset().y;
                                let next_ix = pointer_paint.get().and_then(|pos| {
                                    hovered_row_at(tree, bounds, scroll_y, pos, cx.has_active_drag(), row_h)
                                });
                                if hovered_paint.get() != next_ix {
                                    hovered_paint.set(next_ix);
                                    window.on_next_frame(move |_, cx| {
                                        cx.notify(view_id);
                                    });
                                }
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    }
}

#[derive(IntoElement)]
struct TreeListElement {
    key: usize,
    props: TreeListProps,
}

impl RenderOnce for TreeListElement {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if let Some(shell) = self.props.shell.upgrade() {
            let state = shell.read(cx);
            self.props.snap.active_path = state.active_path().map(Path::to_path_buf);
            self.props.snap.kb_ring = crate::shell_style::focus::visible(window)
                && state.tree.as_ref().is_some_and(|t| t.focus.is_focused(window));
        }
        motion::keyed_view(
            ("tree-list-view", self.key).into(),
            window,
            cx,
            TreeListView::new,
            self.props,
        )
        .cached(gpui::StyleRefinement::default().flex_1().min_h_0().w_full())
    }
}

pub(super) fn render_tree_list(tree: &Tree, cx: &Context<Shell>) -> AnyElement {
    let shell_weak = cx.weak_entity();
    let entity_id = cx.entity_id();
    let props = TreeListProps {
        shell: shell_weak,
        snap: TreeListSnapshot {
            rows_rev: tree.rows_rev,
            theme: crate::theme::current(),
            settings_rev: crate::settings::revision(),
            active_path: None,
            selected_row: tree.selected_row.clone(),
            selected_unlisted: tree.selected_unlisted.clone(),
            focus_index_btn: tree.focus_index_btn,
            focused: false,
            kb_ring: false,
            editing: tree.editing.clone(),
            drag_drop: tree.drag.as_ref().and_then(|d| d.drop.clone()),
            dragging: tree.drag.is_some(),
            kb_tip: tree.kb_tip,
            focused_folder: tree.focused_folder.clone(),
        },
    };
    TreeListElement {
        key: entity_id.as_u64() as usize,
        props,
    }
    .into_any_element()
}

pub(super) fn notify_list_view(
    slot: &Rc<RefCell<Option<WeakEntity<TreeListView>>>>,
    cx: &mut App,
) -> bool {
    let Some(view) = slot.borrow().as_ref().and_then(WeakEntity::upgrade) else {
        return false;
    };
    cx.notify(view.entity_id());
    true
}

#[cfg(all(test, feature = "shot"))]
pub(super) fn shot_hovered_ix(
    slot: &Rc<RefCell<Option<WeakEntity<TreeListView>>>>,
    cx: &App,
) -> Option<usize> {
    slot.borrow()
        .as_ref()
        .and_then(WeakEntity::upgrade)
        .and_then(|v| v.read(cx).hovered_ix.get())
}

#[cfg(feature = "shot")]
thread_local! {
    static TREE_HEADER_SHOT: RefCell<(Option<Bounds<Pixels>>, Option<Bounds<Pixels>>)> = const { RefCell::new((None, None)) };
}

#[cfg(feature = "shot")]
pub(super) fn clear_tree_header_shot() {
    TREE_HEADER_SHOT.with(|c| *c.borrow_mut() = (None, None));
}

#[cfg(feature = "shot")]
pub(crate) fn shot_tree_header_bounds() -> (Option<Bounds<Pixels>>, Option<Bounds<Pixels>>) {
    TREE_HEADER_SHOT.with(|c| *c.borrow())
}

#[cfg(feature = "shot")]
pub(super) fn wrap_tree_header_btn(el: AnyElement, is_refresh: bool) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .child(el)
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    TREE_HEADER_SHOT.with(|c| {
                        let mut slot = c.borrow_mut();
                        if is_refresh {
                            slot.0 = Some(bounds);
                        } else {
                            slot.1 = Some(bounds);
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
pub(super) fn wrap_tree_header_btn(el: AnyElement, _is_refresh: bool) -> AnyElement {
    el
}

#[cfg(test)]
pub(super) fn test_snapshot(rows_rev: u64, focused: bool, kb_ring: bool) -> TreeListSnapshot {
    TreeListSnapshot {
        rows_rev,
        theme: crate::theme::Theme::Light,
        settings_rev: 0,
        active_path: None,
        selected_row: None,
        selected_unlisted: None,
        focus_index_btn: false,
        focused,
        kb_ring,
        editing: None,
        drag_drop: None,
        dragging: false,
        kb_tip: false,
        focused_folder: None,
    }
}
