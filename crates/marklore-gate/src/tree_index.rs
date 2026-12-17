//! Helpers and UI sub-elements for folder index badges, open-index buttons,
//! and tree focus-bar controls.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(feature = "shot")]
use std::{cell::Cell, rc::Rc};

use gpui::prelude::*;
#[cfg(feature = "shot")]
use gpui::canvas;
use gpui::{AnyElement, Bounds, ElementId, Entity, Keystroke, MouseButton, MouseDownEvent, Pixels, Task, div, px};
use marklore_core::library::Entry;
use marklore_core::treeops;

use crate::icons::{self, Icon};
use crate::shell::Shell;
use crate::shell_style::{focus, radius, sidebar as css, space, tabular_nums, typography};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IndexBtnKeyAction {
    FocusBtn,
    UnfocusBtn,
    BlurLeave,
    Open,
    Pass,
}

/// Probes a folder on disk for an index file and counts any missing entries
/// ([`marklore_core::library::probe_folder_index`]).
#[cfg(test)]
pub(super) fn probe_folder_index(folder: &Path) -> Option<(String, usize)> {
    marklore_core::library::probe_folder_index(folder)
}

/// Plans keyboard transitions between a tree row and its inline open-index button.
pub(super) fn plan_index_btn_key(
    btn_focused: bool,
    has_btn: bool,
    stroke: &Keystroke,
) -> IndexBtnKeyAction {
    let m = stroke.modifiers;
    let key = stroke.key.as_str();
    if crate::keys::primary_modifier(&m) && !m.shift && !m.alt && key == "enter" {
        return if has_btn { IndexBtnKeyAction::Open } else { IndexBtnKeyAction::Pass };
    }
    if !m.control && !m.alt && !m.platform && key == "tab" {
        if m.shift {
            return if btn_focused { IndexBtnKeyAction::UnfocusBtn } else { IndexBtnKeyAction::Pass };
        }
        if btn_focused {
            return IndexBtnKeyAction::BlurLeave;
        }
        return if has_btn { IndexBtnKeyAction::FocusBtn } else { IndexBtnKeyAction::Pass };
    }
    if btn_focused && !m.control && !m.shift && !m.alt && !m.platform {
        if key == "escape" {
            return IndexBtnKeyAction::UnfocusBtn;
        }
        if (key == "enter" || key == "space") && has_btn {
            return IndexBtnKeyAction::Open;
        }
    }
    IndexBtnKeyAction::Pass
}

/// Maps an index file path to its owning folder row path; passes all other paths through.
pub(super) fn tree_row_path(path: &Path) -> &Path {
    if path.file_name().and_then(|n| n.to_str()).is_some_and(treeops::is_index_name) {
        path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(path)
    } else {
        path
    }
}

/// Returns the tooltip label for a folder's open-index button, or `None` when absent.
pub(super) fn folder_index_button_label(
    index_name: Option<&str>,
    is_dir: bool,
    top: bool,
    outside: bool,
) -> Option<String> {
    if !is_dir {
        return None;
    }
    if let Some(name) = index_name {
        Some(marklore_core::i18n::tf!("打开目录（{name}）", name => name))
    } else if top && !outside {
        Some(marklore_core::i18n::t("打开目录").to_string())
    } else {
        None
    }
}

/// Computes the collapsed child count badge for a folder row, excluding index files.
pub(super) fn closed_folder_count(
    expanded: bool,
    cached_entries: Option<&[Entry]>,
    page_count: Option<usize>,
) -> Option<usize> {
    if expanded {
        return None;
    }
    if let Some(entries) = cached_entries {
        let n = entries.iter().filter(|e| !treeops::is_index_name(&e.name)).count();
        return (n > 0).then_some(n);
    }
    page_count.filter(|&n| n > 0)
}

/// Renders the red pill badge showing how many index entries are missing in a folder.
pub(super) fn render_missing_pill(
    id: impl Into<ElementId>,
    count: usize,
    left_margin: bool,
) -> AnyElement {
    let p = crate::theme::palette();
    let xs = typography::CHROME_XS;
    let tip = marklore_core::i18n::tf!("{count} 项不存在，打开目录页修复", count => count);
    div()
        .id(id)
        .flex_none()
        .when(left_margin, |d| d.ml(px(space::S1)))
        .h(px(space::S4))
        .px(px(space::S1))
        .rounded(px(radius::SM))
        .bg(p.danger_soft)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(xs.size))
        .line_height(px(xs.line_height))
        .font_weight(xs.weight)
        .font_features(tabular_nums())
        .text_color(p.danger)
        .tooltip(crate::tooltip::Tooltip::text(tip))
        .child(count.to_string())
        .into_any_element()
}

fn open_index_icon_button(
    id: impl Into<ElementId>,
    hover_group: impl Into<gpui::SharedString>,
    always_visible: bool,
    current: bool,
    btn_focused: bool,
    label: String,
    folder: PathBuf,
    shell: Entity<Shell>,
) -> gpui::Stateful<gpui::Div> {
    let p = crate::theme::palette();
    icons::compact_icon_box(
        id,
        Icon::Outline,
        if current || btn_focused { p.accent } else { p.muted },
    )
    .cursor_pointer()
    .when(!always_visible, |b| b.invisible().group_hover(hover_group, |s| s.visible()))
    .relative()
    .when(btn_focused, |b| b.child(focus::ring(radius::SM, focus::Kind::Button)))
    .hover(move |s| s.bg(p.pressed).text_color(p.ink))
    .active(move |s| s.bg(p.pressed))
    .tooltip(crate::tooltip::Tooltip::text(label))
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        shell.update(cx, |s, cx| {
            s.dismiss_sidebar_preview(cx);
            s.open_folder_page(folder.clone(), false, window, cx);
        });
    })
}

/// Renders the trailing open-index button container for a folder tree row.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_row_index_button(
    ix: usize,
    hover_group: String,
    focused: bool,
    current: bool,
    btn_focused: bool,
    label: String,
    folder: PathBuf,
    shell: Entity<Shell>,
    #[cfg(feature = "shot")] bounds_map: std::rc::Rc<
        std::cell::RefCell<HashMap<PathBuf, Bounds<Pixels>>>,
    >,
) -> AnyElement {
    #[cfg(feature = "shot")]
    let bounds_folder = folder.clone();
    let idx_btn = open_index_icon_button(
        ("folder-index-open", ix),
        hover_group,
        focused,
        current,
        btn_focused,
        label,
        folder,
        shell,
    );
    let wrap = div()
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(space::INSET_HAIR))
        .w(px(icons::COMPACT_BOX))
        .flex()
        .items_center()
        .justify_center()
        .child(idx_btn);
    #[cfg(feature = "shot")]
    let wrap = wrap.child(
        canvas(
            |_, _, _| (),
            move |bounds, _, _, _| {
                bounds_map.borrow_mut().insert(bounds_folder.clone(), bounds);
            },
        )
        .absolute()
        .inset_0(),
    );
    wrap.into_any_element()
}

/// Renders the breadcrumb header bar when the library tree is focused on a folder.
pub(super) fn render_focus_bar(
    folder: &Path,
    name: String,
    index_info: Option<(&str, usize)>,
    is_root: bool,
    outside: bool,
    shell: Entity<Shell>,
    #[cfg(feature = "shot")] focus_header_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
) -> AnyElement {
    let p = crate::theme::palette();
    let sm = typography::CHROME_SM;
    let focus_missing = index_info.map_or(0, |(_, n)| n);
    let focus_idx_label =
        folder_index_button_label(index_info.map(|(n, _)| n), true, is_root, outside);
    let focus_path = folder.to_path_buf();
    let menu_owner = shell.clone();
    let exit_owner = shell.clone();
    let bar = div()
        .id("tree-focus-header")
        .group("tree-focus-header")
        .w_full()
        .h(px(css::HEADER_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(space::S1))
        .px(px(space::S1))
        .rounded(px(radius::SM))
        .cursor_pointer()
        .hover(move |s| s.bg(p.hover))
        .active(move |s| s.bg(p.pressed))
        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("返回全部文件夹 (Esc / Alt+←)")))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, w, cx| {
            cx.stop_propagation();
            menu_owner.update(cx, |s, cx| {
                s.dismiss_sidebar_preview(cx);
                if let Some(target) = s.tree_target_for_path(&focus_path, cx) {
                    s.open_tree_menu(target, ev.position, w, cx);
                }
            });
        })
        .on_click(move |_, w, cx| {
            exit_owner.update(cx, |s, cx| {
                s.exit_tree_focus_folder(cx);
                if let Some(t) = &s.tree {
                    w.focus(&t.focus, cx);
                }
            });
        })
        .child(
            div()
                .flex_none()
                .size(px(icons::COMPACT_BOX))
                .flex()
                .items_center()
                .justify_center()
                .child(icons::icon(Icon::ChevronLeft, icons::COMPACT_GLYPH, p.muted)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .font_weight(sm.weight)
                .text_color(p.ink)
                .child(name),
        )
        .when(focus_missing > 0, |d| {
            d.child(render_missing_pill("tree-focus-missing", focus_missing, false))
        })
        .when_some(focus_idx_label, |d, label| {
            d.child(open_index_icon_button(
                "tree-focus-index-open",
                "tree-focus-header",
                false,
                false,
                false,
                label,
                folder.to_path_buf(),
                shell.clone(),
            ))
        });
    #[cfg(feature = "shot")]
    let bar = bar.child(
        canvas(move |b, _, _| focus_header_bounds.set(Some(b)), |_, _, _, _| ())
            .absolute()
            .inset_0(),
    );
    bar.into_any_element()
}

pub(super) const DRAG_EDGE: f32 = 48.0;
pub(super) const DROP_LINE: f32 = 2.0;

pub(super) fn width_max(viewport: f32, other_dock: f32) -> f32 {
    css::WIDTH_MAX.min(viewport - other_dock - css::READING_MIN).max(css::WIDTH_MIN)
}

pub(super) fn settle_width(raw: f32, snap_at: f32, release: bool, max: f32) -> f32 {
    let w = if (raw - snap_at).abs() <= css::WIDTH_SNAP {
        snap_at
    } else if release {
        (raw / css::WIDTH_GRID).round() * css::WIDTH_GRID
    } else {
        raw
    };
    w.clamp(css::WIDTH_MIN, max)
}

#[derive(Clone, Copy, Default)]
pub(super) struct DockGeometry {
    pub shown: f32,
    pub max: f32,
    pub snap_at: f32,
    pub right_side: bool,
}

#[derive(Clone, Copy)]
pub(super) struct ResizeDrag {
    pub start_x: f32,
    pub start_w: f32,
    pub before: Option<f32>,
}

#[derive(Default)]
pub(super) struct SidebarHoverPreview {
    pub hovered: Option<(PathBuf, Bounds<Pixels>)>,
    pub active_note: Option<PathBuf>,
    pub pending: Option<Task<()>>,
    pub leave_timer: Option<Task<()>>,
    pub ctrl: bool,
}

pub(super) fn sidebar_preview_allowed(mode: crate::settings::LinkPreviewMode) -> bool {
    mode != crate::settings::LinkPreviewMode::Off
}

const TITLE_WIDTH_CACHE_MAX: usize = 2048;

#[derive(Default)]
pub(super) struct TitleWidthCache {
    font_family: gpui::SharedString,
    size_bits: u32,
    scale_bits: u32,
    widths: HashMap<gpui::SharedString, f32>,
}

impl TitleWidthCache {
    pub(super) fn width_or_measure(
        &mut self,
        font_family: &gpui::SharedString,
        size_px: f32,
        scale: f32,
        label: &gpui::SharedString,
        measure: impl FnOnce() -> f32,
    ) -> f32 {
        let size_bits = size_px.to_bits();
        let scale_bits = scale.to_bits();
        if self.font_family != *font_family
            || self.size_bits != size_bits
            || self.scale_bits != scale_bits
        {
            self.widths.clear();
            self.font_family = font_family.clone();
            self.size_bits = size_bits;
            self.scale_bits = scale_bits;
        }
        if let Some(&w) = self.widths.get(label) {
            return w;
        }
        if self.widths.len() >= TITLE_WIDTH_CACHE_MAX {
            self.widths.clear();
        }
        let w = measure();
        self.widths.insert(label.clone(), w);
        w
    }
}

pub(super) fn drag_scroll_speed(y: f32, top: f32, bottom: f32) -> f32 {
    let zone = DRAG_EDGE.min((bottom - top) / 3.0);
    if zone <= 0.0 { return 0.0; }
    let speed = |distance: f32| (2.0 + 20.0 * (distance / zone).min(1.0).powi(2)).round();
    if y < top + zone { -speed(top + zone - y) }
    else if y > bottom - zone { speed(y - (bottom - zone)) }
    else { 0.0 }
}
