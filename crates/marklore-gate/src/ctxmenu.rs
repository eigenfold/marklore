// Copyright (c) 2026 s1dashu (quiet-md, MIT License)
// Copy-adapted from quiet-md/src/editor/ctxmenu.rs, quiet-md/src/design/menu.rs,
// quiet-md/src/editor/overlays.rs, and quiet-md/src/editor/view.rs.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

//! Note right-click context menu: Electron-matched entries (`剪切`, `复制`,
//! `粘贴`, `全选`) with keyboard hints, pointer-relative placement flipped
//! inside the window, keyboard navigation, selection-preserving right-click,
//! and dismissal on Esc / outside click / scroll / focus loss.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use marklore_core::i18n::t;

use gpui::prelude::*;
use gpui::{
    Anchor, AnchoredPositionMode, AnyElement, App, Bounds, Context, CursorStyle, Div, ElementId,
    Entity, FocusHandle, Hsla, KeyBinding, MouseButton, Pixels, Point, SharedString, Size,
    Stateful, Subscription, Task, WeakEntity, Window, actions, anchored, canvas, deferred, div,
    point, px, size,
};
use marklore_core::edit::Caret;

use crate::editor::{Cut, Editor, Paste, SelectAll};
use crate::icons::{self, Icon};
use crate::shell_style::{elevation, layout, motion, radius, space, typography, ui_font};

actions!(
    ctx_menu,
    [
        CtxMenuUp,
        CtxMenuDown,
        CtxMenuLeft,
        CtxMenuRight,
        CtxMenuHome,
        CtxMenuEnd,
        CtxMenuConfirm,
        CtxMenuClose,
        CtxMenuTab,
        CtxMenuShiftTab,
        CtxMenuPickHeader,
        OpenContextMenu
    ]
);

pub fn bind_keys(cx: &mut App) {
    let c = Some("ContextMenu");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", CtxMenuUp, c),
        KeyBinding::new("down", CtxMenuDown, c),
        KeyBinding::new("left", CtxMenuLeft, c),
        KeyBinding::new("right", CtxMenuRight, c),
        KeyBinding::new("home", CtxMenuHome, c),
        KeyBinding::new("end", CtxMenuEnd, c),
        KeyBinding::new("enter", CtxMenuConfirm, c),
        KeyBinding::new("space", CtxMenuConfirm, c),
        KeyBinding::new("escape", CtxMenuClose, c),
        KeyBinding::new("tab", CtxMenuTab, c),
        KeyBinding::new("shift-tab", CtxMenuShiftTab, c),
        // The open table picker's `H` (`tablepicker.rs`).
        KeyBinding::new("h", CtxMenuPickHeader, c),
        KeyBinding::new("shift-h", CtxMenuPickHeader, c),
    ]);
    for surface in [
        "Editor",
        "SourceView",
        "IndexView",
        "LibraryTree",
        "TabItem",
        "TabGroupChip",
    ] {
        let s = Some(surface);
        crate::keys::bind_keys(cx, [
            KeyBinding::new("shift-f10", OpenContextMenu, s),
            KeyBinding::new("menu", OpenContextMenu, s),
        ]);
    }
}

/// Movement command for [`step_list_cursor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListStep {
    /// Step by a signed offset (`+1` forward/down, `-1` backward/up, `±k` page).
    By(isize),
    /// Jump to the first (`false`) or last (`true`) available stop.
    Edge(bool),
}

/// Boundary policy for [`step_list_cursor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListEdge {
    Wrap,
    Clamp,
}

/// Steps an optional index across `0..len`, skipping unavailable stops and
/// wrapping or clamping at both ends.
pub(crate) fn step_list_cursor(
    current: Option<usize>,
    step: ListStep,
    len: usize,
    is_available: impl Fn(usize) -> bool,
    edge: ListEdge,
) -> Option<usize> {
    let first = || (0..len).find(|&i| is_available(i));
    let last = || (0..len).rfind(|&i| is_available(i));
    let delta = match step {
        ListStep::Edge(false) => return first(),
        ListStep::Edge(true) => return last(),
        ListStep::By(d) => d,
    };
    let Some(cur) = current else {
        return if delta >= 0 { first() } else { last() };
    };
    if len == 0 {
        return None;
    }
    let c = cur.min(len - 1);
    let (mut m, mut r, mut c_avail) = (0usize, 0usize, false);
    for i in 0..len {
        if is_available(i) {
            r += usize::from(i < c);
            c_avail |= i == c;
            m += 1;
        }
    }
    if m == 0 {
        return None;
    }
    let raw = r as isize + delta - isize::from(!c_avail && delta > 0);
    let target = match edge {
        ListEdge::Wrap => raw.rem_euclid(m as isize) as usize,
        ListEdge::Clamp => raw.clamp(0, m as isize - 1) as usize,
    };
    (0..len).filter(|&i| is_available(i)).nth(target)
}

/// Shared keyboard navigation step across enabled menu entries (`TabContextMenu`,
/// `ContextMenu`, etc.) wrapping at both ends.
pub(crate) fn step_menu_index<T>(
    items: &[T],
    current: Option<usize>,
    forward: bool,
    is_enabled: impl Fn(&T) -> bool,
) -> Option<usize> {
    let cur = current.filter(|&i| i < items.len() && is_enabled(&items[i]));
    step_list_cursor(
        cur,
        ListStep::By(if forward { 1 } else { -1 }),
        items.len(),
        |i| is_enabled(&items[i]),
        ListEdge::Wrap,
    )
}

/// Shared keyboard jump to the first or last enabled menu entry.
pub(crate) fn edge_menu_index<T>(
    items: &[T],
    last: bool,
    is_enabled: impl Fn(&T) -> bool,
) -> Option<usize> {
    step_list_cursor(None, ListStep::Edge(last), items.len(), |i| is_enabled(&items[i]), ListEdge::Wrap)
}

/// Shared 2px inset accent focus ring (`DESIGN.md` §10) for keyboard-selected menu rows.
pub(crate) fn menu_row_focus_ring() -> Div {
    crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Row)
}

/// Shared 1px horizontal divider row (`SEP_H` = 9px total) inside context menus.
pub(crate) fn menu_separator() -> Div {
    div()
        .flex_none()
        .h(px(BORDER))
        .my(px(space::S1))
        .mx(px(space::S2))
        .bg(crate::theme::palette().line)
}

/// Leading visual slot on a context-menu row (`DESIGN.md` §8, §11).
#[derive(Clone, Copy)]
pub(crate) enum MenuLead {
    #[allow(dead_code)]
    Icon(Icon, Hsla),
    Swatch(Hsla),
}

#[derive(Clone)]
enum MenuTrail {
    None,
    Shortcut(SharedString),
    Chevron,
    Check,
}

type MenuHandler = Box<dyn Fn(&mut Window, &mut App)>;

/// Shared selectable context-menu row (`DESIGN.md` §10, §11) used by editor/source,
/// library-tree, tab/group, and note-peek context menus.
pub(crate) struct MenuRow<'a> {
    id: ElementId,
    label: SharedString,
    detail: Option<&'a str>,
    wrap_label: bool,
    lead: Option<MenuLead>,
    trail: MenuTrail,
    selected: bool,
    kb_ring: bool,
    disabled: bool,
    danger: bool,
    on_hover: Option<MenuHandler>,
    on_click: Option<MenuHandler>,
}

impl<'a> MenuRow<'a> {
    pub(crate) fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: None,
            wrap_label: false,
            lead: None,
            trail: MenuTrail::None,
            selected: false,
            kb_ring: false,
            disabled: false,
            danger: false,
            on_hover: None,
            on_click: None,
        }
    }

    pub(crate) fn shortcut(mut self, text: &str) -> Self {
        if !text.is_empty() {
            self.trail = MenuTrail::Shortcut(SharedString::from(
                crate::keys::shortcut_label(text).into_owned(),
            ));
        }
        self
    }

    pub(crate) fn submenu_chevron(mut self) -> Self { self.trail = MenuTrail::Chevron; self }
    pub(crate) fn checked(mut self) -> Self { self.trail = MenuTrail::Check; self }
    pub(crate) fn leading(mut self, lead: MenuLead) -> Self { self.lead = Some(lead); self }
    pub(crate) fn detail(mut self, detail: Option<&'a str>) -> Self { self.detail = detail; self }
    pub(crate) fn wrap_label(mut self, wrap: bool) -> Self { self.wrap_label = wrap; self }
    pub(crate) fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    pub(crate) fn danger(mut self, danger: bool) -> Self { self.danger = danger; self }

    pub(crate) fn selected(mut self, selected: bool, kb_ring: bool) -> Self {
        self.selected = selected;
        self.kb_ring = kb_ring;
        self
    }

    pub(crate) fn on_hover(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_hover = Some(Box::new(f));
        self
    }

    pub(crate) fn on_click(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }

    pub(crate) fn render(self) -> Stateful<Div> {
        let p = crate::theme::palette();
        let md = typography::CHROME_MD;
        let is_checked = matches!(self.trail, MenuTrail::Check);
        let is_sel = !self.disabled && self.selected;
        let row_h = if self.detail.is_some() { DETAIL_ROW_H } else { ROW_H };

        let mut row = div()
            .id(self.id)
            .relative()
            .flex_none()
            .when(!self.wrap_label, |d| d.h(px(row_h)))
            .when(self.wrap_label, |d| {
                d.min_h(px(row_h)).py(px(space::INSET_HAIR))
            })
            .mx(px(PAD))
            .px(px(space::S2))
            .rounded(px(radius::SM))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S2))
            .text_size(px(md.size))
            .line_height(px(md.line_height))
            .when(self.danger, |d| d.text_color(p.danger))
            .when(!self.danger && is_checked, |d| d.text_color(p.accent));

        if let Some(lead) = self.lead {
            row = row.child(match lead {
                MenuLead::Icon(icon, color) => {
                    icons::icon(icon, icons::COMPACT_GLYPH, color).into_any_element()
                }
                MenuLead::Swatch(color) => div()
                    .size(px(crate::shell_style::tabs::GROUP_DOT_SIZE))
                    .rounded(px(radius::PILL))
                    .flex_none()
                    .bg(color)
                    .into_any_element(),
            });
        }

        if let Some(sub) = self.detail {
            let sm = typography::CHROME_SM;
            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(div().child(self.label))
                    .child(
                        div()
                            .text_size(px(sm.size))
                            .line_height(px(sm.line_height))
                            .text_color(p.muted)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(SharedString::from(sub.to_owned())),
                    ),
            );
        } else if self.wrap_label {
            row = row.child(div().flex_grow(1.0).min_w_0().child(self.label));
        } else {
            row = row.child(
                div()
                    .flex_grow(1.0)
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.label),
            );
        }

        match self.trail {
            MenuTrail::None => {}
            MenuTrail::Check => {
                row = row.child(icons::icon(Icon::Check, icons::COMPACT_GLYPH, p.accent));
            }
            MenuTrail::Chevron => {
                row = row.child(icons::icon(Icon::ChevronRight, icons::COMPACT_GLYPH, p.muted));
            }
            MenuTrail::Shortcut(sc) => {
                let xs = typography::CHROME_XS;
                row = row.child(
                    div()
                        .flex_none()
                        .text_size(px(xs.size))
                        .line_height(px(xs.line_height))
                        .text_color(p.muted)
                        .child(sc),
                );
            }
        }

        if self.disabled {
            row.opacity(0.45)
                .cursor(CursorStyle::Arrow)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        } else {
            let hover_bg = if self.danger { p.danger_soft } else { p.hover };
            let on_hover = self.on_hover;
            let on_click = self.on_click;
            row.cursor_pointer()
                .when(is_sel, |d| d.bg(hover_bg))
                .when(is_sel && self.kb_ring, |d| d.child(menu_row_focus_ring()))
                .when_some(on_hover, |d, f| {
                    d.on_mouse_move(move |_, w, cx| f(w, cx))
                })
                .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                    cx.stop_propagation();
                    if let Some(f) = &on_click {
                        f(w, cx);
                    }
                })
        }
    }
}

/// Shared menu anchor point below-left of a focused tab, chip, or caret bounds.
pub(crate) fn anchor_point_for_bounds(bounds: Bounds<Pixels>) -> Point<Pixels> {
    point(bounds.left() + px(space::S2), bounds.bottom() + px(space::S1))
}

fn caret_menu_anchor_in_viewport(
    caret: Option<Bounds<Pixels>>,
    cell: Option<Bounds<Pixels>>,
    viewport: Bounds<Pixels>,
    toolbar_cover: Pixels,
) -> Point<Pixels> {
    let uncovered_top = (viewport.top() + toolbar_cover).min(viewport.bottom());
    let visible = Bounds::from_corners(point(viewport.left(), uncovered_top), viewport.bottom_right());
    caret
        .filter(|cb| crate::source::bounds_intersects_viewport(*cb, visible))
        .map(anchor_point_for_bounds)
        .or_else(|| {
            cell.filter(|cb| crate::source::bounds_intersects_viewport(*cb, visible))
                .map(anchor_point_for_bounds)
        })
        .unwrap_or_else(|| point(viewport.origin.x + px(space::S6), uncovered_top + px(space::S6)))
}

pub const MENU_W: f32 = 200.0;
pub const PAD: f32 = space::S1;
pub const ROW_H: f32 = layout::ROW_H;
pub const DETAIL_ROW_H: f32 = 44.0;
pub const SEP_H: f32 = 9.0;
pub const BORDER: f32 = 1.0;
pub const EDGE: f32 = layout::POPUP_CLAMP_MARGIN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtxAction {
    RepairLink,
    EditLink,
    OpenLink,
    RemoveLink,
    CopyAnchorLink,
    MarkForAi,
    Cut,
    Copy,
    Paste,
    SelectAll,
    InsertImage,
    ToggleDetails,
    ToggleDetailsOpen(bool),
    AddProperty,
    AddDefaultProperties,
    /// A table entry (`tablemenu.rs`).
    Table(crate::tablemenu::TableAction),
}

impl CtxAction {
    pub fn is_destructive(self) -> bool {
        matches!(
            self,
            Self::RemoveLink
                | Self::Table(
                    crate::tablemenu::TableAction::DeleteRow
                        | crate::tablemenu::TableAction::DeleteColumn
                        | crate::tablemenu::TableAction::DeleteTable
                )
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    Item {
        id: &'static str,
        label: &'static str,
        shortcut: &'static str,
        action: CtxAction,
        disabled: bool,
    },
    Submenu {
        id: &'static str,
        label: &'static str,
        items: Vec<MenuEntry>,
        disabled: bool,
    },
    Separator,
}

pub fn with_details_entries(
    mut items: Vec<MenuEntry>,
    in_table: bool,
    details_open: Option<bool>,
    editable: bool,
    composing: bool,
) -> Vec<MenuEntry> {
    if in_table {
        return items;
    }
    let disabled = !editable || composing;
    let added = match details_open {
        Some(is_open) => vec![
            MenuEntry::Item {
                id: "ctx-details-open",
                label: t("默认展开"),
                shortcut: "",
                action: CtxAction::ToggleDetailsOpen(is_open),
                disabled,
            },
            MenuEntry::Item {
                id: "ctx-details-lift",
                label: t("取消折叠块"),
                shortcut: "Ctrl+Shift+D",
                action: CtxAction::ToggleDetails,
                disabled,
            },
        ],
        None => vec![MenuEntry::Item {
            id: "ctx-details-wrap",
            label: t("折叠块"),
            shortcut: "Ctrl+Shift+D",
            action: CtxAction::ToggleDetails,
            disabled,
        }],
    };
    let at = items
        .iter()
        .position(|e| matches!(e, MenuEntry::Item { action: CtxAction::Table(_), .. }))
        .or_else(|| {
            items
                .iter()
                .position(|e| matches!(e, MenuEntry::Item { action: CtxAction::Cut, .. }))
        })
        .unwrap_or(items.len());
    items.splice(at..at, added);
    items
}

/// Builds the Read-mode note context menu matching Electron (`src/app.js` `#content`):
/// `修复链接…` (when on a broken link in a saved note), `复制` (when text is
/// selected), `复制指向这里的链接`, `标记给 AI…` (when selected + available), and
/// `添加属性` / `添加默认属性` (enabled in Read mode). No Edit-only items appear.
#[allow(clippy::too_many_arguments)]
pub fn build_read_entries(
    broken_link: bool,
    has_file: bool,
    has_selection: bool,
    anchor: Option<&crate::ctxprops::AnchorCtx>,
    ai_mark: bool,
    has_front: bool,
    can_add_defaults: bool,
    is_diff: bool,
    is_generated_index: bool,
    composing: bool,
) -> Vec<MenuEntry> {
    let mut items = Vec::new();
    if broken_link && has_file && !is_diff {
        items.push(MenuEntry::Item {
            id: "ctx-repair-link",
            label: t("修复链接…"),
            shortcut: "",
            action: CtxAction::RepairLink,
            disabled: composing,
        });
        items.push(MenuEntry::Separator);
    }
    if has_selection {
        items.push(MenuEntry::Item {
            id: "ctx-copy",
            label: t("复制"),
            shortcut: "Ctrl+C",
            action: CtxAction::Copy,
            disabled: false,
        });
    }
    if let Some(ctx) = anchor {
        items.push(MenuEntry::Item {
            id: "ctx-copy-anchor",
            label: t("复制指向这里的链接"),
            shortcut: "",
            action: CtxAction::CopyAnchorLink,
            disabled: !ctx.has_file,
        });
    }
    if ai_mark {
        items.push(MenuEntry::Item {
            id: "ctx-mark-for-ai",
            label: t("标记给 AI…"),
            shortcut: "Ctrl+Alt+M",
            action: CtxAction::MarkForAi,
            disabled: is_diff || composing,
        });
    }
    if !is_diff && !is_generated_index {
        items = crate::ctxprops::with_property_entries(
            items,
            has_front,
            can_add_defaults,
            true,
            composing,
        );
    }
    while matches!(items.last(), Some(MenuEntry::Separator)) {
        items.pop();
    }
    items
}

/// Builds the note context menu entries for the current editor state.
#[cfg(test)]
pub fn build_entries(
    editable: bool,
    has_selection: bool,
    has_text: bool,
    composing: bool,
) -> Vec<MenuEntry> {
    build_entries_with_link(editable, has_selection, has_text, composing, None, false)
}

/// Builds the note context menu entries, prepending link actions (matching
/// Electron's `src/rich/menu.js` order and position) when inside a link or
/// over a single-block selection.
pub fn build_entries_with_link(
    editable: bool,
    has_selection: bool,
    has_text: bool,
    composing: bool,
    link: Option<&crate::linkbox::LinkTarget>,
    can_add_link: bool,
) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    if let Some(target) = link.filter(|t| t.existing) {
        entries.push(MenuEntry::Item {
            id: "ctx-edit-link",
            label: t("编辑链接"),
            shortcut: "",
            action: CtxAction::EditLink,
            disabled: !editable || composing,
        });
        if !target.href.is_empty() {
            entries.push(MenuEntry::Item {
                id: "ctx-open-link",
                label: t("打开链接"),
                shortcut: "",
                action: CtxAction::OpenLink,
                disabled: false,
            });
        }
        entries.push(MenuEntry::Item {
            id: "ctx-remove-link",
            label: t("移除链接"),
            shortcut: "",
            action: CtxAction::RemoveLink,
            disabled: !editable || composing,
        });
        entries.push(MenuEntry::Separator);
    } else if can_add_link {
        entries.push(MenuEntry::Item {
            id: "ctx-add-link",
            label: t("添加链接…"),
            shortcut: "Ctrl+K",
            action: CtxAction::EditLink,
            disabled: !editable || composing,
        });
        entries.push(MenuEntry::Separator);
    }
    entries.extend([
        MenuEntry::Item {
            id: "ctx-cut",
            label: t("剪切"),
            shortcut: "Ctrl+X",
            action: CtxAction::Cut,
            disabled: !editable || !has_selection || composing,
        },
        MenuEntry::Item {
            id: "ctx-copy",
            label: t("复制"),
            shortcut: "Ctrl+C",
            action: CtxAction::Copy,
            disabled: !has_selection,
        },
        MenuEntry::Item {
            id: "ctx-paste",
            label: t("粘贴"),
            shortcut: "Ctrl+V",
            action: CtxAction::Paste,
            disabled: !editable || composing,
        },
        MenuEntry::Separator,
        MenuEntry::Item {
            id: "ctx-select-all",
            label: t("全选"),
            shortcut: "Ctrl+A",
            action: CtxAction::SelectAll,
            disabled: !has_text || composing,
        },
    ]);
    entries
}

fn is_entry_enabled(e: &MenuEntry) -> bool {
    matches!(
        e,
        MenuEntry::Item { disabled: false, .. } | MenuEntry::Submenu { disabled: false, .. }
    )
}

/// Steps keyboard selection forward or backward over enabled items, wrapping at ends.
pub fn step_selection(
    entries: &[MenuEntry],
    current: Option<usize>,
    forward: bool,
) -> Option<usize> {
    step_menu_index(entries, current, forward, is_entry_enabled)
}

/// Jumps keyboard selection to the first or last enabled item.
pub fn edge_selection(entries: &[MenuEntry], last: bool) -> Option<usize> {
    edge_menu_index(entries, last, is_entry_enabled)
}

fn item_matches(label: &str, action: CtxAction, needle: &str, lower: &str) -> bool {
    label == needle
        || match action {
            CtxAction::RepairLink => {
                lower == "repair-link"
                    || lower == "repair link"
                    || needle == "修复链接" // i18n-ignore
                    || needle == "修复链接…" // i18n-ignore
            }
            CtxAction::EditLink => {
                lower == "edit-link"
                    || lower == "edit link"
                    || lower == "add-link"
                    || lower == "add link"
                    || needle == "添加链接" // i18n-ignore
            }
            CtxAction::OpenLink => lower == "open-link" || lower == "open link",
            CtxAction::RemoveLink => lower == "remove-link" || lower == "remove link",
            CtxAction::CopyAnchorLink => {
                lower == "copy-anchor"
                    || lower == "copy anchor"
                    || lower == "copy-link-here"
                    || lower == "copy link here"
            }
            CtxAction::Cut => lower == "cut",
            CtxAction::Copy => lower == "copy",
            CtxAction::MarkForAi => lower == "mark-for-ai",
            CtxAction::Paste => lower == "paste",
            CtxAction::SelectAll => {
                lower == "select-all" || lower == "selectall" || lower == "select all"
            }
            CtxAction::InsertImage => lower == "insert-image" || lower == "insert image",
            CtxAction::ToggleDetails => {
                lower == "toggle-details"
                    || lower == "details"
                    || needle == "折叠块" // i18n-ignore
                    || needle == "取消折叠块" // i18n-ignore
            }
            CtxAction::ToggleDetailsOpen(_) => {
                lower == "default-open" || lower == "details-open" || needle == "默认展开" // i18n-ignore
            }
            CtxAction::AddProperty => lower == "add-property" || lower == "add property",
            CtxAction::AddDefaultProperties => {
                lower == "add-default-properties" || lower == "add default properties"
            }
            CtxAction::Table(a) => lower == a.alias(),
        }
}

/// Finds an enabled entry path `(top_index, Option<submenu_child_index>)` by
/// Chinese label or lowercase English alias, searching submenus as well.
pub fn find_entry_path(entries: &[MenuEntry], name: &str) -> Option<(usize, Option<usize>)> {
    let needle = name.trim();
    let lower = needle.to_ascii_lowercase();
    for (i, e) in entries.iter().enumerate() {
        match e {
            MenuEntry::Item {
                label,
                action,
                disabled: false,
                ..
            } => {
                if item_matches(label, *action, needle, &lower) {
                    return Some((i, None));
                }
            }
            MenuEntry::Submenu {
                items,
                disabled: false,
                ..
            } => {
                for (j, child) in items.iter().enumerate() {
                    if let MenuEntry::Item {
                        label,
                        action,
                        disabled: false,
                        ..
                    } = child
                    {
                        if item_matches(label, *action, needle, &lower) {
                            return Some((i, Some(j)));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Finds an enabled top-level entry by Chinese label or lowercase English alias.
#[allow(dead_code)]
pub fn find_entry_by_name(entries: &[MenuEntry], name: &str) -> Option<usize> {
    find_entry_path(entries, name).and_then(|(i, sub)| sub.is_none().then_some(i))
}

/// Total menu panel size from its entries.
pub fn menu_size(entries: &[MenuEntry]) -> Size<Pixels> {
    let mut h = 2.0 * (PAD + BORDER);
    for entry in entries {
        h += match entry {
            MenuEntry::Item { .. } | MenuEntry::Submenu { .. } => ROW_H,
            MenuEntry::Separator => SEP_H,
        };
    }
    size(px(MENU_W), px(h))
}

/// Window-space bounds of top-level row `sub_ix` derived from the menu panel `origin`.
pub(crate) fn submenu_row_rect(
    origin: Point<Pixels>,
    items: &[MenuEntry],
    sub_ix: usize,
) -> Bounds<Pixels> {
    submenu_row_rect_with_border(origin, items, sub_ix, BORDER)
}

fn submenu_row_rect_with_border(
    origin: Point<Pixels>,
    items: &[MenuEntry],
    sub_ix: usize,
    border: f32,
) -> Bounds<Pixels> {
    let mut y = border + PAD;
    for entry in items.iter().take(sub_ix) {
        y += match entry {
            MenuEntry::Item { .. } | MenuEntry::Submenu { .. } => ROW_H,
            MenuEntry::Separator => SEP_H,
        };
    }
    Bounds::new(
        point(origin.x + px(border + PAD), origin.y + px(y)),
        size(px(MENU_W - 2.0 * (border + PAD)), px(ROW_H)),
    )
}

fn should_schedule_submenu(
    selected: Option<usize>,
    open_submenu: Option<usize>,
    has_pending_task: bool,
    ix: usize,
) -> bool {
    !(selected == Some(ix) && (open_submenu == Some(ix) || has_pending_task))
}

/// Places the menu at `pointer`, flipping across the pointer when it would
/// cross the right or bottom margin, then clamping within `EDGE` of `viewport`.
pub fn place_menu(
    pointer: Point<Pixels>,
    menu_sz: Size<Pixels>,
    viewport: Size<Pixels>,
) -> Point<Pixels> {
    let (px_x, px_y) = (f32::from(pointer.x), f32::from(pointer.y));
    let (mw, mh) = (f32::from(menu_sz.width), f32::from(menu_sz.height));
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));

    let raw_x = if px_x + mw + EDGE <= vw { px_x } else { px_x - mw };
    let raw_y = if px_y + mh + EDGE <= vh { px_y } else { px_y - mh };

    let max_x = (vw - mw - EDGE).max(EDGE);
    let max_y = (vh - mh - EDGE).max(EDGE);
    point(px(raw_x.clamp(EDGE, max_x)), px(raw_y.clamp(EDGE, max_y)))
}

/// Returns `true` if a right-click hitting `hit` at `pointer` falls inside `sel`
/// (`(start, end)` in reading order). At exact boundary offsets, `sel_rects` keeps
/// clicks on the selected text inside while rejecting clicks far in margin whitespace.
pub fn caret_in_selection(
    sel: &(Caret, Caret),
    hit: &Caret,
    pointer: Point<Pixels>,
    sel_rects: &[Bounds<Pixels>],
) -> bool {
    let key = (&hit.path, hit.at);
    let start_key = (&sel.0.path, sel.0.at);
    let end_key = (&sel.1.path, sel.1.at);
    if key < start_key || key > end_key {
        return false;
    }
    if key > start_key && key < end_key {
        return true;
    }
    // Boundary hit: require the pointer to be on/adjacent to a selected glyph rect.
    sel_rects.iter().any(|r| {
        pointer.x >= r.left() - px(2.0)
            && pointer.x <= r.right() + px(2.0)
            && pointer.y >= r.top() - px(2.0)
            && pointer.y <= r.bottom() + px(2.0)
    })
}

/// Isolated note/source right-click context menu view so row hover,
/// submenu delays, and keyboard navigation notify only the menu.
pub struct CtxMenuView {
    editor: WeakEntity<Editor>,
    pos: Point<Pixels>,
    items: Rc<Vec<MenuEntry>>,
    selected: Option<usize>,
    open_submenu: Option<usize>,
    sub_selected: Option<usize>,
    focus: FocusHandle,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    submenu_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    row_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    row_bounds_origin: Option<Point<Pixels>>,
    submenu_task: Option<Task<()>>,
    /// The table picker beside `插入表格`, while that row is open.
    picker: Option<(Entity<crate::tablepicker::TablePicker>, Subscription)>,
}

impl CtxMenuView {
    pub(crate) fn state(&self) -> (Option<usize>, Option<usize>, Option<usize>) {
        (self.selected, self.open_submenu, self.sub_selected)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn row_bound(&self, ix: usize) -> Option<Bounds<Pixels>> {
        self.row_bounds.borrow().get(&ix).copied()
    }

    /// Select a row from outside (a menu opened from the keyboard starts on
    /// its first enabled row), closing any open submenu.
    pub(crate) fn set_selected(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        self.selected = ix;
        self.open_submenu = None;
        self.sub_selected = None;
        self.submenu_task = None;
        cx.notify();
    }

    /// `插入表格` opens the table picker beside it, as a submenu row does.
    fn is_picker_row(&self, ix: usize) -> bool {
        matches!(
            self.items.get(ix),
            Some(MenuEntry::Item {
                action: CtxAction::Table(crate::tablemenu::TableAction::InsertTable),
                disabled: false,
                ..
            })
        )
    }

    fn open_picker_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selected = Some(ix);
        self.open_submenu = Some(ix);
        self.sub_selected = None;
        self.submenu_task = None;
        cx.notify();
    }

    fn clear_hover(&mut self, cx: &mut Context<Self>) {
        if self.selected.take().is_some() || self.open_submenu.take().is_some() {
            self.sub_selected = None;
            self.submenu_task = None;
            cx.notify();
        }
    }

    fn hover_top_row(&mut self, ix: usize, opens_sub: bool, cx: &mut Context<Self>) {
        if opens_sub {
            if should_schedule_submenu(
                self.selected,
                self.open_submenu,
                self.submenu_task.is_some(),
                ix,
            ) {
                self.schedule_submenu(ix, cx);
            }
        } else if self.selected != Some(ix) || self.open_submenu.is_some() {
            self.selected = Some(ix);
            self.open_submenu = None;
            self.sub_selected = None;
            self.submenu_task = None;
            cx.notify();
        }
    }

    /// Passes a key to the open table picker; `false` when it is not open.
    fn pick_key(&mut self, key: crate::tablepicker::PickKey, cx: &mut Context<Self>) -> bool {
        let Some((picker, _)) = self.open_submenu.filter(|&ix| self.is_picker_row(ix)).and(self.picker.as_ref()) else {
            return false;
        };
        picker.update(cx, |p, cx| p.key(key, cx));
        true
    }

    /// The table picker for the open `插入表格` row, made on first use.
    fn table_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<crate::tablepicker::TablePicker> {
        if let Some((picker, _)) = &self.picker {
            return picker.clone();
        }
        let picker = cx.new(|cx| crate::tablepicker::TablePicker::new(false, cx));
        let editor = self.editor.clone();
        let sub = cx.subscribe_in(&picker, window, move |m, _, ev, window, cx| {
            use crate::tablepicker::PickerEvent;
            match *ev {
                PickerEvent::Insert(shape) => {
                    let _ = editor.update(cx, |e, cx| e.insert_table_from_ctx(Some(shape), window, cx));
                }
                PickerEvent::Custom => {
                    let _ = editor.update(cx, |e, cx| e.insert_table_from_ctx(None, window, cx));
                }
                PickerEvent::Close | PickerEvent::Back => {
                    m.open_submenu = None;
                    m.picker = None;
                    cx.notify();
                }
            }
        });
        self.picker = Some((picker.clone(), sub));
        picker
    }

    fn schedule_submenu(&mut self, sub_ix: usize, cx: &mut Context<Self>) {
        self.selected = Some(sub_ix);
        if self.open_submenu == Some(sub_ix) {
            self.submenu_task = None;
            cx.notify();
            return;
        }
        let delay = Duration::from_millis(motion::SUBMENU_OPEN_MS);
        self.submenu_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |v, cx| {
                if v.selected == Some(sub_ix) {
                    v.submenu_task = None;
                    v.open_submenu = Some(sub_ix);
                    v.sub_selected = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}

pub struct ContextMenuState {
    pub pos: Point<Pixels>,
    pub items: Vec<MenuEntry>,
    pub link_target: Option<crate::linkbox::LinkTarget>,
    pub anchor_spot: Option<marklore_core::ctxanchor::AnchorSpot>,
    /// The table cell right-clicked, or where a new table would go.
    pub table_spot: Option<crate::tablemenu::TableSpot>,
    pub details_target: Option<marklore_core::edit::TextPath>,
    pub source_target: Option<gpui::Entity<crate::source::SourceView>>,
    pub focus: FocusHandle,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub submenu_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) view: Entity<CtxMenuView>,
    _subs: Vec<Subscription>,
}

impl Editor {
    #[allow(clippy::too_many_arguments)]
    fn make_ctx_menu(
        &self,
        pos: Point<Pixels>,
        items: Vec<MenuEntry>,
        selected: Option<usize>,
        link_target: Option<crate::linkbox::LinkTarget>,
        anchor_spot: Option<marklore_core::ctxanchor::AnchorSpot>,
        table_spot: Option<crate::tablemenu::TableSpot>,
        details_target: Option<marklore_core::edit::TextPath>,
        source_target: Option<gpui::Entity<crate::source::SourceView>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ContextMenuState {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let blur_sub = cx.on_blur(&focus, window, |e, w, cx| {
            e.close_ctx_menu(false, w, cx);
        });
        let act_sub = cx.observe_window_activation(window, |e, w, cx| {
            if !w.is_window_active() {
                e.close_ctx_menu(false, w, cx);
            }
        });
        let bounds = Rc::new(Cell::new(None));
        let submenu_bounds = Rc::new(Cell::new(None));
        let editor = cx.weak_entity();
        let view_items = Rc::new(items.clone());
        let view_focus = focus.clone();
        let view_bounds = bounds.clone();
        let view_sub_bounds = submenu_bounds.clone();
        let view = cx.new(|_| CtxMenuView {
            editor,
            pos,
            items: view_items,
            selected,
            open_submenu: None,
            sub_selected: None,
            focus: view_focus,
            bounds: view_bounds,
            submenu_bounds: view_sub_bounds,
            row_bounds: Rc::new(RefCell::new(HashMap::new())),
            row_bounds_origin: None,
            submenu_task: None,
            picker: None,
        });
        ContextMenuState {
            pos,
            items,
            link_target,
            anchor_spot,
            table_spot,
            details_target,
            source_target,
            focus,
            bounds,
            submenu_bounds,
            view,
            _subs: vec![blur_sub, act_sub],
        }
    }

    #[allow(dead_code)]
    pub(crate) fn ctx_menu_bounds(&self) -> Option<Bounds<Pixels>> {
        self.ctx_menu.as_ref().and_then(|m| m.bounds.get())
    }

    pub(crate) fn ctx_menu_view(&self) -> Option<Entity<CtxMenuView>> {
        self.ctx_menu.as_ref().map(|m| m.view.clone())
    }

    pub(crate) fn ctx_menu_contains(&self, pos: Point<Pixels>) -> bool {
        self.ctx_menu.as_ref().is_some_and(|m| {
            m.bounds.get().is_some_and(|b| b.contains(&pos))
                || m.submenu_bounds.get().is_some_and(|b| b.contains(&pos))
        })
    }

    pub(crate) fn close_ctx_menu(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(menu) = self.ctx_menu.take() {
            if restore_focus {
                if let Some(src) = menu.source_target {
                    let focus = src.read(cx).focus.clone();
                    window.focus(&focus, cx);
                } else {
                    window.focus(&self.focus, cx);
                }
            }
            cx.notify();
        }
    }

    /// Opens the Source-mode right-click context menu (`剪切`, `复制`, `粘贴`,
    /// `全选`) with Electron's CodeMirror states.
    pub(crate) fn open_source_ctx_menu(
        &mut self,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(src) = self
            .modes
            .source
            .clone()
            .filter(|_| self.modes.is_source() || self.is_split_shown())
        else {
            return;
        };
        self.ctx_menu = None;
        let (editable, has_sel, has_text, composing) = {
            let s = src.read(cx);
            (!s.is_read_only(), s.buf.has_sel(), s.has_text(), s.marked.is_some())
        };
        let items = build_entries_with_link(editable, has_sel, has_text, composing, None, false);
        self.ctx_menu = Some(self.make_ctx_menu(
            pos,
            items,
            None,
            None,
            None,
            None,
            None,
            Some(src),
            window,
            cx,
        ));
        cx.notify();
    }

    pub(crate) fn open_custom_ctx_menu(
        &mut self,
        pos: Point<Pixels>,
        items: Vec<MenuEntry>,
        anchor_spot: Option<marklore_core::ctxanchor::AnchorSpot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ctx_menu = None;
        self.ctx_menu = Some(self.make_ctx_menu(
            pos,
            items,
            None,
            None,
            anchor_spot,
            None,
            None,
            None,
            window,
            cx,
        ));
        cx.notify();
    }

    /// Opens the right-click context menu at `pos` (window coordinates).
    /// Right-clicking inside an active selection preserves it; right-clicking
    /// outside moves the caret there first and clears any selection.
    pub(crate) fn open_ctx_menu(
        &mut self,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !can_open_ctx_menu(self.modes.source_pending, self.painted_doc_rev, self.doc_rev) {
            self.commit_pending_source(cx);
            return;
        }
        // Drop any old menu and its subscriptions before creating new ones.
        self.ctx_menu = None;
        self.close_link_box(false, window, cx);
        self.dismiss_link_tooltip(false, cx);
        self.dragging = false;
        self.autoscroll = None;
        self.pressed = None;
        self.marked = None;
        self.sync_cached_hit_positions();

        let mut hit_link = None;
        let mut hit_path = None;
        let node_sel = self.node_selection().map(|p| p.cloned());
        let under = self.painted_for(pos).find(|(_, (b, _))| b.contains(&pos)).map(|(p, (b, l))| (p.clone(), *b, l.clone()));
        if let Some((path, bounds, lay)) = under {
            hit_path = Some(path.clone());
            let local = pos - bounds.origin;
            let at = lay.index_for(local);
            let hit = Caret { path: path.clone(), at };
            let in_sel = self.text_hit_in_selection(
                &path,
                &hit,
                pos,
                node_sel.as_ref(),
                Some((&bounds, &*lay)),
            ) || self.cells.sel.as_ref().is_some_and(|r| {
                path.cell.is_some_and(|(row, col)| {
                    marklore_core::edit::TextPath { cell: None, ..path.clone() } == r.table && r.contains(row, col)
                })
            });
            if !in_sel {
                self.move_to(hit, false, cx);
            }
            if self.sel().is_none() && self.node_selection().is_none() {
                if let Some((range, meta, _)) = lay.link_at(local) {
                    hit_link = Some(crate::linkbox::LinkTarget {
                        path,
                        range,
                        existing: true,
                        href: meta.dest.clone(),
                        title: meta.title.clone(),
                    });
                }
            }
        }

        // On a table cell's padding, put the caret in that cell (clearing any
        // outside selection) as Electron's `onMenu` does.
        let table_cell = self.table_hits.cell_at(pos);
        if let Some((ref tpath, row, col)) = table_cell {
            let cell_path = marklore_core::edit::TextPath {
                cell: Some((row, col)),
                ..tpath.clone()
            };
            let in_cell_sel = self
                .node_selection()
                .is_some_and(|np| np.is_none_or(|p| *p == *tpath))
                || self
                    .sel()
                    .is_some_and(|(s, e)| s.path == cell_path && e.path == cell_path)
                || self
                    .cells
                    .sel
                    .as_ref()
                    .is_some_and(|r| r.table == *tpath && r.contains(row, col));
            if hit_path.as_ref() != Some(&cell_path)
                && !in_cell_sel
                && self.doc.flat(&cell_path).is_some()
            {
                self.move_to(Caret { path: cell_path.clone(), at: 0 }, false, cx);
            }
            if hit_path.is_none() {
                hit_path = Some(cell_path);
            }
        }

        // On a code block's padded body (outside its text), target that code
        // block rather than falling back to the caret's container (T332).
        if hit_path.is_none()
            && let Some(path) = self.code_body_at(pos)
        {
            let painted_code = self.painted.get(&path);
            let hit = painted_code
                .map(|(bounds, lay)| {
                    let local = pos - bounds.origin;
                    let y = local.y.max(px(0.0)).min((bounds.size.height - px(1.0)).max(px(0.0)));
                    Caret { path: path.clone(), at: lay.index_for(point(local.x, y)) }
                })
                .unwrap_or_else(|| Caret { path: path.clone(), at: 0 });
            let in_code_sel = self.text_hit_in_selection(
                &path,
                &hit,
                pos,
                node_sel.as_ref(),
                painted_code.map(|(bounds, lay)| (bounds, &**lay)),
            );
            if !in_code_sel && self.doc.flat(&path).is_some() {
                self.move_to(hit, false, cx);
            }
            hit_path = Some(path);
        }

        let resolved_target = crate::linkbox::resolve_link_target(&self.doc, &self.caret, self.sel());
        self.finish_open_ctx_menu(pos, hit_path, hit_link, table_cell, resolved_target, false, window, cx);
    }

    fn text_hit_in_selection(
        &self,
        path: &marklore_core::edit::TextPath,
        hit: &Caret,
        pos: Point<Pixels>,
        node_sel: Option<&Option<marklore_core::edit::TextPath>>,
        painted: Option<(&Bounds<Pixels>, &crate::textblock::BlockLayout)>,
    ) -> bool {
        node_sel.is_some_and(|np| {
            np.as_ref().is_none_or(|p| path.block == p.block && path.steps.starts_with(&p.steps))
        }) || self.sel().is_some_and(|sel| {
            let rects: Vec<Bounds<Pixels>> = painted
                .and_then(|(bounds, lay)| {
                    self.selected_in(path).map(|r| {
                        lay.rects(r.start..r.end.min(lay.len()))
                            .into_iter()
                            .map(|b| Bounds {
                                origin: bounds.origin + b.origin,
                                size: b.size,
                            })
                            .collect()
                    })
                })
                .unwrap_or_default();
            caret_in_selection(&sel, hit, pos, &rects)
        })
    }

    /// Opens the editor context menu anchored at the active caret or table cell
    /// (`Shift+F10` / `Menu`), preserving the current selection and pre-selecting
    /// the first enabled entry for keyboard navigation.
    pub(crate) fn open_ctx_menu_at_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !can_open_ctx_menu(self.modes.source_pending, self.painted_doc_rev, self.doc_rev) {
            self.commit_pending_source(cx);
            return;
        }
        self.ctx_menu = None;
        self.close_link_box(false, window, cx);
        self.dismiss_link_tooltip(false, cx);
        self.dragging = false;
        self.autoscroll = None;
        self.pressed = None;
        self.marked = None;

        let valid_cell = self.valid_cell_sel();
        let table_cell = valid_cell
            .as_ref()
            .map(|sel| (sel.table.clone(), sel.head.0, sel.head.1))
            .or_else(|| {
                self.caret.path.cell.map(|(r, c)| {
                    (
                        marklore_core::edit::TextPath { cell: None, ..self.caret.path.clone() },
                        r,
                        c,
                    )
                })
            });
        self.sync_cached_hit_positions();
        let caret_bounds = self.painted.get(&self.caret.path).map(|(bounds, lay)| {
            let r = lay.caret_rect(self.caret.at, self.upstream);
            Bounds {
                origin: bounds.origin + r.origin,
                size: r.size,
            }
        });
        let cell_bounds = table_cell.as_ref().and_then(|(tp, r, _)| {
            self.table_hits
                .tables()
                .into_iter()
                .find(|(p, _)| p == tp)
                .and_then(|(_, b)| b.rows.get(b.shown_row(*r)).copied())
        });
        let pos = caret_menu_anchor_in_viewport(
            caret_bounds,
            cell_bounds,
            self.list.viewport_bounds(),
            self.toolbar_cover(),
        );
        let resolved_target = crate::linkbox::resolve_link_target(&self.doc, &self.caret, self.sel());
        self.finish_open_ctx_menu(pos, None, None, table_cell, resolved_target, true, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_open_ctx_menu(
        &mut self,
        pos: Point<Pixels>,
        pointer_hit: Option<marklore_core::edit::TextPath>,
        hit_link: Option<crate::linkbox::LinkTarget>,
        table_cell: Option<(marklore_core::edit::TextPath, usize, usize)>,
        resolved_target: Option<crate::linkbox::LinkTarget>,
        keyboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mut link_target, mut can_add_link) = match resolved_target {
            Some(t) if t.existing => (Some(t), false),
            Some(t) => (Some(t), true),
            None => (hit_link, false),
        };
        // Link entries for a table cell only with that cell under the pointer
        // where shown, never for the caret left in one scrolled out of view.
        let cell_path = table_cell.as_ref().map(|(tpath, row, col)| marklore_core::edit::TextPath {
            cell: Some((*row, *col)),
            ..tpath.clone()
        });
        if link_target
            .as_ref()
            .is_some_and(|t| (t.path.cell.is_some() || cell_path.is_some()) && cell_path.as_ref() != Some(&t.path))
        {
            link_target = None;
            can_add_link = false;
        }
        let anchor_path = if keyboard { Some(&self.caret.path) } else { pointer_hit.as_ref() };
        let anchor_ctx = self.anchor_at_menu_pos(pos, anchor_path);
        let has_sel = self.selection_range().is_some() || self.cells.sel.is_some() || self.node_selection().is_some();
        let in_table = table_cell.is_some();
        let broken_link = link_target
            .as_ref()
            .is_some_and(|t| t.existing && self.is_broken_missing_file(&t.href));
        let (items, table_spot, details_target) = if !self.editable {
            let has_file = !self.file.as_os_str().is_empty() && self.file.is_file();
            let items = build_read_entries(
                broken_link,
                has_file,
                has_sel,
                anchor_ctx.as_ref().filter(|_| !in_table),
                self.ai_mark_selection().is_some() && !self.modes.is_source(),
                self.doc.has_frontmatter(),
                self.can_add_default_properties(),
                self.is_diff(),
                self.is_generated_index(),
                self.marked.is_some(),
            );
            if items.is_empty() {
                return;
            }
            (items, None, None)
        } else {
            let mut items = build_entries_with_link(
                self.editable,
                has_sel,
                !self.doc.blocks.is_empty(),
                self.marked.is_some(),
                link_target.as_ref(),
                can_add_link,
            );
            if broken_link {
                items.splice(
                    0..0,
                    [
                        MenuEntry::Item {
                            id: "ctx-repair-link",
                            label: t("修复链接…"),
                            shortcut: "",
                            action: CtxAction::RepairLink,
                            disabled: !self.editable || self.marked.is_some(),
                        },
                        MenuEntry::Separator,
                    ],
                );
            }
            let details_target = if in_table {
                None
            } else {
                self.doc.enclosing_details(&self.caret.path)
            };
            let details_open = details_target
                .as_ref()
                .and_then(|p| self.doc.fold(p).map(|f| f.open));
            let mut items = crate::ctxprops::with_anchor_entry(items, anchor_ctx.as_ref(), in_table);
            if self.ai_mark_selection().is_some() && !self.modes.is_source() {
                let after = items.iter().rposition(|item| matches!(item,
                    MenuEntry::Item { action: CtxAction::Copy | CtxAction::CopyAnchorLink, .. }))
                    .map_or(items.len(), |i| i + 1);
                items.insert(after, MenuEntry::Item {
                    id: "ctx-mark-for-ai",
                    label: t("标记给 AI…"),
                    shortcut: "Ctrl+Alt+M",
                    action: CtxAction::MarkForAi,
                    disabled: self.is_diff() || self.marked.is_some(),
                });
            }
            let (items, table_spot) = self.with_table_entries(items, table_cell, pointer_hit.as_ref());
            let items = crate::imginsert::with_image_entry(
                items,
                in_table,
                self.editable,
                self.marked.is_some(),
            );
            let items = with_details_entries(
                items,
                in_table,
                details_open,
                self.editable,
                self.marked.is_some(),
            );
            let items = if self.is_diff() {
                items
            } else {
                crate::ctxprops::with_property_entries(
                    items,
                    self.doc.has_frontmatter(),
                    self.can_add_default_properties(),
                    self.editable,
                    self.marked.is_some(),
                )
            };
            (items, table_spot, details_target)
        };
        let anchor_spot = anchor_ctx.map(|a| a.spot);
        let selected = keyboard.then(|| edge_selection(&items, false)).flatten();
        self.ctx_menu = Some(self.make_ctx_menu(
            pos,
            items,
            selected,
            link_target,
            anchor_spot,
            table_spot,
            details_target,
            None,
            window,
            cx,
        ));
        cx.notify();
    }

    pub(crate) fn activate_ctx_entry(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((action, link_target)) = self.ctx_menu.as_ref().and_then(|m| match m.items.get(ix) {
            Some(MenuEntry::Item { action, disabled: false, .. }) => {
                Some((*action, m.link_target.clone()))
            }
            _ => None,
        }) else {
            return false;
        };
        self.execute_ctx_action(action, link_target, window, cx)
    }

    pub(crate) fn activate_ctx_submenu_entry(
        &mut self,
        sub_ix: usize,
        child_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((action, link_target)) = self.ctx_menu.as_ref().and_then(|m| {
            let MenuEntry::Submenu { items, disabled: false, .. } = m.items.get(sub_ix)? else {
                return None;
            };
            match items.get(child_ix) {
                Some(MenuEntry::Item { action, disabled: false, .. }) => {
                    Some((*action, m.link_target.clone()))
                }
                _ => None,
            }
        }) else {
            return false;
        };
        self.execute_ctx_action(action, link_target, window, cx)
    }

    fn execute_ctx_action(
        &mut self,
        action: CtxAction,
        link_target: Option<crate::linkbox::LinkTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let table_spot = self.ctx_menu.as_ref().and_then(|m| m.table_spot.clone());
        let anchor_spot = self.ctx_menu.as_ref().and_then(|m| m.anchor_spot.clone());
        let details_target = self.ctx_menu.as_ref().and_then(|m| m.details_target.clone());
        let source_target = self.ctx_menu.as_ref().and_then(|m| m.source_target.clone());
        if action == CtxAction::RepairLink {
            self.close_ctx_menu(true, window, cx);
            if let Some(target) = link_target {
                self.open_repair_dialog(target.href, window, cx);
            }
            return true;
        }
        if action == CtxAction::EditLink {
            self.close_ctx_menu(false, window, cx);
            if let Some(target) = link_target {
                self.open_link_box_for(target, window, cx);
            } else {
                self.open_link_box(window, cx);
            }
            return true;
        }
        if action == CtxAction::AddProperty {
            self.close_ctx_menu(false, window, cx);
            self.ask_property(window, cx);
            return true;
        }
        if action == CtxAction::CopyAnchorLink {
            let restore = anchor_spot.as_ref().is_some_and(|s| s.id.is_some());
            self.close_ctx_menu(restore, window, cx);
            if let Some(spot) = anchor_spot {
                self.activate_copy_anchor(spot, window, cx);
            }
            return true;
        }
        self.close_ctx_menu(true, window, cx);
        if let Some(src) = source_target {
            let editor_weak = cx.weak_entity();
            window.defer(cx, move |_, cx| {
                let copied = src.update(cx, |s, cx| match action {
                    CtxAction::Cut => {
                        s.copy(true, cx);
                        false
                    }
                    CtxAction::Copy => s.copy(false, cx),
                    CtxAction::Paste => {
                        s.paste(cx);
                        false
                    }
                    CtxAction::SelectAll => {
                        s.select_all_text(cx);
                        false
                    }
                    _ => false,
                });
                if copied {
                    let _ = editor_weak.update(cx, |e, cx| e.show_toast(t("已复制"), cx));
                }
            });
            return true;
        }
        match action {
            CtxAction::RepairLink
            | CtxAction::EditLink
            | CtxAction::AddProperty
            | CtxAction::CopyAnchorLink => {}
            CtxAction::OpenLink => {
                if let Some(target) = link_target {
                    self.open_link(&target.href, window, cx);
                }
            }
            CtxAction::RemoveLink => {
                if let Some(target) = link_target {
                    self.apply_remove_link(&target.path, target.range, cx);
                }
            }
            CtxAction::Cut => window.dispatch_action(Box::new(Cut), cx),
            CtxAction::Copy => {
                if self.copy_with_html(cx) {
                    self.show_toast(t("已复制"), cx);
                }
            }
            CtxAction::MarkForAi => crate::aimarks::request_mark(window, cx),
            CtxAction::Paste => window.dispatch_action(Box::new(Paste), cx),
            CtxAction::SelectAll => window.dispatch_action(Box::new(SelectAll), cx),
            CtxAction::InsertImage => self.pick_and_insert_image(window, cx),
            CtxAction::ToggleDetails => self.toggle_toolbar_details(cx),
            CtxAction::ToggleDetailsOpen(_) => {
                if let Some(target) = details_target {
                    self.toggle_details_default_open(target, cx);
                }
            }
            CtxAction::AddDefaultProperties => self.add_default_properties(window, cx),
            CtxAction::Table(a) => {
                self.run_table_action(a, table_spot, cx);
            }
        }
        true
    }

    pub(crate) fn render_ctx_menu(
        &self,
        _window: &Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Mounted as a cached sibling view of `Editor` in `Shell::render`
        // so hover and keyboard navigation never rebuild `Editor`.
        None
    }
}

impl Render for CtxMenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::current();
        let p = crate::theme::palette_for(theme);
        let paper = p.paper;
        let ink = p.ink;
        let md = typography::CHROME_MD;
        let font = ui_font(cx);

        let sz = menu_size(&self.items);
        let origin = place_menu(self.pos, sz, window.viewport_size());
        if self.row_bounds_origin != Some(origin) {
            self.row_bounds.borrow_mut().clear();
            self.row_bounds_origin = Some(origin);
        }
        let bounds_cell = self.bounds.clone();

        let make_panel = |id: &'static str, width: f32| {
            elevation::apply_depth(
                div()
                    .id(id)
                    .occlude()
                    .min_w(px(width))
                    .py(px(PAD))
                    .bg(paper)
                    .rounded(px(radius::MD))
                    .font(font.clone())
                    .text_size(px(md.size))
                    .line_height(px(md.line_height))
                    .text_color(ink),
                elevation::Elevation::L2,
                theme,
            )
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        };

        let mut panel = make_panel("ctx-menu", MENU_W);

        for (ix, entry) in self.items.iter().enumerate() {
            let (id, label, shortcut, disabled, destructive, is_checked, is_sub) = match entry {
                MenuEntry::Separator => {
                    panel = panel.child(menu_separator());
                    continue;
                }
                MenuEntry::Item { id, label, shortcut, action, disabled } => (
                    *id,
                    *label,
                    *shortcut,
                    *disabled,
                    action.is_destructive(),
                    matches!(action, CtxAction::ToggleDetailsOpen(true)),
                    false,
                ),
                MenuEntry::Submenu { id, label, disabled, .. } => {
                    (*id, *label, "", *disabled, false, false, true)
                }
            };
            let opens_sub = is_sub || self.is_picker_row(ix);
            let is_sel =
                !disabled && (self.selected == Some(ix) || (opens_sub && self.open_submenu == Some(ix)));
            let show_kb_ring =
                is_sel && window.last_input_was_keyboard() && self.open_submenu.is_none();
            let view_hover = cx.weak_entity();
            let view_click = cx.weak_entity();
            let ed_click = self.editor.clone();
            let mut row = MenuRow::new(id, label)
                .selected(is_sel, show_kb_ring)
                .disabled(disabled)
                .danger(destructive)
                .on_hover(move |_, cx| {
                    let _ = view_hover.update(cx, |m, cx| m.hover_top_row(ix, opens_sub, cx));
                })
                .on_click(move |window, cx| {
                    if opens_sub {
                        let _ = view_click.update(cx, |m, cx| m.open_picker_row(ix, cx));
                    } else if let Some(ed) = ed_click.upgrade() {
                        ed.update(cx, |e, cx| {
                            e.activate_ctx_entry(ix, window, cx);
                        });
                    }
                });
            row = if is_checked {
                row.checked()
            } else if opens_sub {
                row.submenu_chevron()
            } else {
                row.shortcut(shortcut)
            };
            let mut el = row.render().when(disabled, |d| {
                d.on_mouse_move(cx.listener(|m, _, _, cx| m.clear_hover(cx)))
            });
            if opens_sub {
                let row_bounds_map = self.row_bounds.clone();
                el = el.child(
                    canvas(|_, _, _| (), move |bounds, _, _, _| {
                        row_bounds_map.borrow_mut().insert(ix, bounds);
                    })
                    .absolute()
                    .inset_0(),
                );
            }
            panel = panel.child(el);
        }

        panel = panel.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    bounds_cell.set(Some(bounds));
                    #[cfg(feature = "shot")]
                    crate::chromefont::record(
                        "ctx-menu",
                        window.text_style().font_family.as_ref(),
                        false,
                    );
                    #[cfg(not(feature = "shot"))]
                    let _ = window;
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        );

        let picker_ix = self.open_submenu.filter(|&ix| self.is_picker_row(ix));
        if picker_ix.is_none() {
            self.picker = None;
        }
        let picker_el = picker_ix.map(|sub_ix| {
            let picker = self.table_picker(window, cx);
            let sub_sz = picker.read(cx).model.panel_size();
            let border = if elevation::depth(elevation::Elevation::L2, theme).border_color.is_some() { BORDER } else { 0.0 };
            let row_rect = self
                .row_bounds
                .borrow()
                .get(&sub_ix)
                .copied()
                .unwrap_or_else(|| submenu_row_rect_with_border(origin, &self.items, sub_ix, border));
            let vp = window.viewport_size();
            let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
            let (sw, sh) = (f32::from(sub_sz.width), f32::from(sub_sz.height));
            let right_x = f32::from(row_rect.right()) + space::S1;
            let raw_x = if right_x + sw + EDGE <= vw { right_x } else { f32::from(row_rect.left()) - sw - space::S1 };
            let raw_y = f32::from(row_rect.top()) - space::S2;
            let sub_origin = point(
                px(raw_x.clamp(EDGE, (vw - sw - EDGE).max(EDGE))),
                px(raw_y.clamp(EDGE, (vh - sh - EDGE).max(EDGE))),
            );
            let sub_bounds_cell = self.submenu_bounds.clone();
            // Pinned to the top left: without an inset the measuring canvas
            // sat below the picker, so the picker's own area counted as
            // outside the menu and a click there closed it.
            let tracked = div().relative().child(picker).child(
                canvas(|_, _, _| (), move |bounds, _, _, _| sub_bounds_cell.set(Some(bounds)))
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            );
            deferred(
                anchored()
                    .position_mode(AnchoredPositionMode::Window)
                    .position(sub_origin)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(EDGE))
                    .child(tracked),
            )
            .with_priority(elevation::z::FLOAT_CARD)
        });

        let submenu_el = self.open_submenu.and_then(|sub_ix| {
            let MenuEntry::Submenu {
                items: sub_items,
                disabled: false,
                ..
            } = self.items.get(sub_ix)?
            else {
                return None;
            };
            let border = if elevation::depth(elevation::Elevation::L2, theme)
                .border_color
                .is_some()
            {
                BORDER
            } else {
                0.0
            };
            let row_rect = self
                .row_bounds
                .borrow()
                .get(&sub_ix)
                .copied()
                .unwrap_or_else(|| submenu_row_rect_with_border(origin, &self.items, sub_ix, border));
            let sub_sz = menu_size(sub_items);
            let vp = window.viewport_size();
            let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
            let (sw, sh) = (f32::from(sub_sz.width), f32::from(sub_sz.height));
            let right_x = f32::from(row_rect.right()) + space::S1;
            let raw_x = if right_x + sw + EDGE <= vw {
                right_x
            } else {
                f32::from(row_rect.left()) - sw - space::S1
            };
            let raw_y = f32::from(row_rect.top()) - PAD;
            let sub_origin = point(
                px(raw_x.clamp(EDGE, (vw - sw - EDGE).max(EDGE))),
                px(raw_y.clamp(EDGE, (vh - sh - EDGE).max(EDGE))),
            );
            let sub_bounds_cell = self.submenu_bounds.clone();
            let mut sub_panel = make_panel("ctx-submenu", MENU_W);
            for (c_ix, child) in sub_items.iter().enumerate() {
                match child {
                    MenuEntry::Separator => {
                        sub_panel = sub_panel.child(menu_separator());
                    }
                    MenuEntry::Item {
                        id,
                        label,
                        shortcut,
                        action,
                        disabled,
                    } => {
                        let is_sel = !disabled && self.sub_selected == Some(c_ix);
                        let show_kb_ring = is_sel && window.last_input_was_keyboard();
                        let view_hover = cx.weak_entity();
                        let ed_sub = self.editor.clone();
                        sub_panel = sub_panel.child(
                            MenuRow::new(*id, *label)
                                .shortcut(shortcut)
                                .selected(is_sel, show_kb_ring)
                                .disabled(*disabled)
                                .danger(action.is_destructive())
                                .on_hover(move |_, cx| {
                                    let _ = view_hover.update(cx, |m, cx| {
                                        if m.sub_selected != Some(c_ix) {
                                            m.sub_selected = Some(c_ix);
                                            cx.notify();
                                        }
                                    });
                                })
                                .on_click(move |window, cx| {
                                    if let Some(ed) = ed_sub.upgrade() {
                                        ed.update(cx, |e, cx| {
                                            e.activate_ctx_submenu_entry(sub_ix, c_ix, window, cx);
                                        });
                                    }
                                })
                                .render(),
                        );
                    }
                    MenuEntry::Submenu { .. } => {}
                }
            }
            sub_panel = sub_panel.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        sub_bounds_cell.set(Some(bounds));
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
            Some(
                deferred(
                    anchored()
                        .position_mode(AnchoredPositionMode::Window)
                        .position(sub_origin)
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(EDGE))
                        .child(sub_panel),
                )
                .with_priority(elevation::z::FLOAT_CARD),
            )
        });
        let submenu_el = submenu_el.or(picker_el);
        if submenu_el.is_none() {
            self.submenu_bounds.set(None);
        }

        let ed_confirm = self.editor.clone();
        let ed_close = self.editor.clone();
        div()
            .absolute()
            .top_0()
            .left_0()
            .track_focus(&self.focus)
            .key_context("ContextMenu")
            .on_action(cx.listener(|m, _: &CtxMenuUp, _, cx| {
                if m.pick_key(crate::tablepicker::PickKey::Up, cx) {
                    return;
                }
                if let Some(sub_ix) = m.open_submenu {
                    if let Some(MenuEntry::Submenu { items, .. }) = m.items.get(sub_ix) {
                        m.sub_selected = step_selection(items, m.sub_selected, false);
                    }
                } else {
                    m.selected = step_selection(&m.items, m.selected, false);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|m, _: &CtxMenuDown, _, cx| {
                if m.pick_key(crate::tablepicker::PickKey::Down, cx) {
                    return;
                }
                if let Some(sub_ix) = m.open_submenu {
                    if let Some(MenuEntry::Submenu { items, .. }) = m.items.get(sub_ix) {
                        m.sub_selected = step_selection(items, m.sub_selected, true);
                    }
                } else {
                    m.selected = step_selection(&m.items, m.selected, true);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|m, _: &CtxMenuRight, _, cx| {
                if m.pick_key(crate::tablepicker::PickKey::Right, cx) {
                    return;
                }
                if let Some(ix) = m.selected.filter(|&ix| m.is_picker_row(ix)) {
                    m.open_picker_row(ix, cx);
                    return;
                }
                if let Some(ix) = m.selected
                    && let Some(MenuEntry::Submenu { items, disabled: false, .. }) = m.items.get(ix)
                {
                    m.open_submenu = Some(ix);
                    m.sub_selected = edge_selection(items, false);
                    m.submenu_task = None;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|m, _: &CtxMenuLeft, _, cx| {
                if m.pick_key(crate::tablepicker::PickKey::Left, cx) {
                    return;
                }
                if m.open_submenu.take().is_some() {
                    m.sub_selected = None;
                    m.submenu_task = None;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|m, _: &CtxMenuHome, _, cx| {
                if m.pick_key(crate::tablepicker::PickKey::Home, cx) {
                    return;
                }
                if let Some(sub_ix) = m.open_submenu {
                    if let Some(MenuEntry::Submenu { items, .. }) = m.items.get(sub_ix) {
                        m.sub_selected = edge_selection(items, false);
                    }
                } else {
                    m.selected = edge_selection(&m.items, false);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|m, _: &CtxMenuEnd, _, cx| {
                if let Some(sub_ix) = m.open_submenu {
                    if let Some(MenuEntry::Submenu { items, .. }) = m.items.get(sub_ix) {
                        m.sub_selected = edge_selection(items, true);
                    }
                } else {
                    m.selected = edge_selection(&m.items, true);
                }
                cx.notify();
            }))
            .on_action(cx.listener(move |m, _: &CtxMenuConfirm, window, cx| {
                if m.pick_key(crate::tablepicker::PickKey::Confirm, cx) {
                    return;
                }
                if let Some(ix) = m.selected.filter(|&ix| m.is_picker_row(ix)) {
                    m.open_picker_row(ix, cx);
                    return;
                }
                if let (Some(sub_ix), Some(child_ix)) = (m.open_submenu, m.sub_selected) {
                    if let Some(ed) = ed_confirm.upgrade() {
                        ed.update(cx, |e, cx| {
                            e.activate_ctx_submenu_entry(sub_ix, child_ix, window, cx);
                        });
                    }
                    return;
                }
                if let Some(ix) = m.selected {
                    if let Some(MenuEntry::Submenu { items, disabled: false, .. }) = m.items.get(ix) {
                        m.open_submenu = Some(ix);
                        m.sub_selected = edge_selection(items, false);
                        m.submenu_task = None;
                        cx.notify();
                    } else if let Some(ed) = ed_confirm.upgrade() {
                        ed.update(cx, |e, cx| {
                            e.activate_ctx_entry(ix, window, cx);
                        });
                    }
                }
            }))
            .on_action(cx.listener(move |m, _: &CtxMenuClose, window, cx| {
                if m.pick_key(crate::tablepicker::PickKey::Close, cx) {
                    return;
                }
                if m.open_submenu.take().is_some() {
                    m.sub_selected = None;
                    m.submenu_task = None;
                    cx.notify();
                    return;
                }
                if let Some(ed) = ed_close.upgrade() {
                    ed.update(cx, |e, cx| e.close_ctx_menu(true, window, cx));
                }
            }))
            .on_action(cx.listener(|m, _: &CtxMenuTab, _, cx| {
                m.pick_key(crate::tablepicker::PickKey::Tab, cx);
            }))
            .on_action(cx.listener(|m, _: &CtxMenuShiftTab, _, cx| {
                m.pick_key(crate::tablepicker::PickKey::ShiftTab, cx);
            }))
            .on_action(cx.listener(|m, _: &CtxMenuPickHeader, _, cx| {
                m.pick_key(crate::tablepicker::PickKey::Header, cx);
            }))
            .on_key_down(|_, _, cx| cx.stop_propagation())
            .child(
                deferred(
                    anchored()
                        .position_mode(AnchoredPositionMode::Window)
                        .position(origin)
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(EDGE))
                        .child(panel),
                )
                .with_priority(elevation::z::FLOAT_MENU),
            )
            .children(submenu_el)
            .into_any_element()
    }
}

pub(crate) fn can_open_ctx_menu(
    source_pending: bool,
    painted_doc_rev: u64,
    doc_rev: u64,
) -> bool {
    !crate::editor::is_preview_paint_stale(source_pending, painted_doc_rev, doc_rev)
}

#[cfg(feature = "shot")]
fn fmt_bounds(b: Option<Bounds<Pixels>>) -> String {
    match b {
        Some(r) => format!(
            "{:.0},{:.0},{:.0},{:.0}",
            f32::from(r.origin.x),
            f32::from(r.origin.y),
            f32::from(r.size.width),
            f32::from(r.size.height),
        ),
        None => "none".into(),
    }
}

#[cfg(feature = "shot")]
fn find_row_center(
    s: &crate::shell::Shell,
    needle: &str,
    window: &Window,
    cx: &App,
) -> Result<(usize, Point<Pixels>), String> {
    let ed = s.editor().ok_or_else(|| "no active note".to_string())?;
    let e = ed.read(cx);
    let m = e.ctx_menu.as_ref().ok_or_else(|| "ctx_menu closed".to_string())?;
    let ix = m
        .items
        .iter()
        .position(|ent| match ent {
            MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label == needle,
            MenuEntry::Separator => false,
        })
        .ok_or_else(|| format!("ctx_menu row {needle:?} not found"))?;
    let v = m.view.read(cx);
    let rect = v.row_bounds.borrow().get(&ix).copied().unwrap_or_else(|| {
        let origin = m
            .bounds
            .get()
            .map(|b| b.origin)
            .unwrap_or_else(|| place_menu(m.pos, menu_size(&m.items), window.viewport_size()));
        submenu_row_rect(origin, &m.items, ix)
    });
    Ok((ix, rect.center()))
}

#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "ctx-menu-at-caret" => Some(
            handle
                .0
                .update(cx, |s, w, cx| -> Result<String, String> {
                    let ed = s.editor().cloned().ok_or_else(|| "no active note".to_string())?;
                    ed.update(cx, |e, cx| {
                        e.open_ctx_menu_at_caret(w, cx);
                        Ok(String::new())
                    })
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "ctx-menu-state" => Some(
            handle
                .0
                .update(cx, |s, _, cx| -> Result<String, String> {
                    let ed = s.editor().ok_or_else(|| "no active note".to_string())?;
                    let e = ed.read(cx);
                    let Some(m) = &e.ctx_menu else {
                        return Ok("closed".into());
                    };
                    let (selected, open_submenu, sub_selected) = m.view.read(cx).state();
                    let sel_label = selected
                        .and_then(|i| m.items.get(i))
                        .map(|ent| match ent {
                            MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                            MenuEntry::Separator => "---",
                        })
                        .unwrap_or("none");
                    let sub_label = open_submenu
                        .and_then(|si| match m.items.get(si) {
                            Some(MenuEntry::Submenu { items, .. }) => sub_selected.and_then(|ci| items.get(ci)),
                            _ => None,
                        })
                        .map(|ent| match ent {
                            MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                            MenuEntry::Separator => "---",
                        })
                        .unwrap_or("none");
                    Ok(format!(
                        "open items={} selected={:?} sel={sel_label:?} sub={:?} sub_sel={sub_label:?}",
                        m.items.len(),
                        selected,
                        open_submenu,
                    ))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "ctx-submenu-state" => Some(
            handle
                .0
                .update(cx, |s, _, cx| -> Result<String, String> {
                    let ed = s.editor().ok_or_else(|| "no active note".to_string())?;
                    let e = ed.read(cx);
                    let Some(m) = &e.ctx_menu else {
                        return Ok("closed".into());
                    };
                    let v = m.view.read(cx);
                    let (_, open_submenu, sub_selected) = v.state();
                    let sub_items: Vec<&str> = open_submenu
                        .and_then(|si| match m.items.get(si) {
                            Some(MenuEntry::Submenu { items, .. }) => Some(items),
                            _ => None,
                        })
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|ent| match ent {
                                    MenuEntry::Item { label, .. } => Some(*label),
                                    _ => None,
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let sub_sel = open_submenu
                        .and_then(|si| match m.items.get(si) {
                            Some(MenuEntry::Submenu { items, .. }) => sub_selected.and_then(|ci| items.get(ci)),
                            _ => None,
                        })
                        .map(|ent| match ent {
                            MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                            MenuEntry::Separator => "---",
                        })
                        .unwrap_or("none");
                    let row_b = open_submenu.and_then(|si| v.row_bounds.borrow().get(&si).copied());
                    Ok(format!(
                        "open_sub={open_submenu:?} painted={} sub_items={} labels=[{}] sub_bounds={} main_bounds={} row_bounds={} sub_sel={sub_sel:?}",
                        m.submenu_bounds.get().is_some(),
                        sub_items.len(),
                        sub_items.join(","),
                        fmt_bounds(m.submenu_bounds.get()),
                        fmt_bounds(m.bounds.get()),
                        fmt_bounds(row_b),
                    ))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "ctx-menu-hover-row" | "ctx-menu-click-row" => {
            let needle = arg.trim();
            let click = cmd == "ctx-menu-click-row";
            let res = handle
                .0
                .update(cx, |s, w, cx| find_row_center(s, needle, w, cx))
                .map_err(|e| e.to_string())
                .and_then(|r| r);
            Some(res.and_then(|(ix, pos)| {
                let any: gpui::AnyWindowHandle = (*handle).into();
                cx.update_window(any, |_, w, cx| {
                    let modifiers = gpui::Modifiers::default();
                    w.dispatch_event(
                        gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                            position: pos,
                            pressed_button: None,
                            modifiers,
                        }),
                        cx,
                    );
                    if click {
                        w.dispatch_event(
                            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                                button: MouseButton::Left,
                                position: pos,
                                modifiers,
                                click_count: 1,
                                first_mouse: false,
                            }),
                            cx,
                        );
                        w.dispatch_event(
                            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                                button: MouseButton::Left,
                                position: pos,
                                modifiers,
                                click_count: 1,
                            }),
                            cx,
                        );
                    }
                })
                .map_err(|e| e.to_string())?;
                Ok(format!("ix={ix} at {:.0},{:.0}", f32::from(pos.x), f32::from(pos.y)))
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marklore_core::edit::TextPath;

    fn disabled_flags(entries: &[MenuEntry]) -> Vec<bool> {
        entries
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item { disabled, .. } | MenuEntry::Submenu { disabled, .. } => {
                    Some(*disabled)
                }
                MenuEntry::Separator => None,
            })
            .collect()
    }

    #[test]
    fn menu_model_enables_and_disables_entries_by_state() {
        assert_eq!(disabled_flags(&build_entries(true, true, true, false)), vec![false, false, false, false]);
        assert_eq!(disabled_flags(&build_entries(true, false, true, false)), vec![true, true, false, false]);
        assert_eq!(disabled_flags(&build_entries(false, true, true, false)), vec![true, false, true, false]);
        assert_eq!(disabled_flags(&build_entries(false, false, true, false)), vec![true, true, true, false]);
        assert_eq!(disabled_flags(&build_entries(true, false, false, false)), vec![true, true, false, true]);
        assert_eq!(disabled_flags(&build_entries(true, true, true, true)), vec![true, false, true, true]);
    }

    #[test]
    fn keyboard_navigation_skips_disabled_items_and_separators() {
        let entries = build_entries(true, false, true, false);
        assert_eq!(step_selection(&entries, None, true), Some(2));
        assert_eq!(step_selection(&entries, Some(2), true), Some(4));
        assert_eq!(step_selection(&entries, Some(4), true), Some(2));
        assert_eq!(step_selection(&entries, None, false), Some(4));
        assert_eq!(step_selection(&entries, Some(4), false), Some(2));
        assert_eq!(edge_selection(&entries, false), Some(2));
        assert_eq!(edge_selection(&entries, true), Some(4));

        let none = build_entries(false, false, false, false);
        assert_eq!(step_selection(&none, None, true), None);
        assert_eq!(edge_selection(&none, false), None);
    }

    #[test]
    fn placement_flips_and_clamps_to_viewport_margin() {
        let vp = size(px(1000.0), px(780.0));
        let sz = menu_size(&build_entries(true, true, true, false));
        let mh = f32::from(sz.height);

        // Interior: stays at pointer.
        assert_eq!(place_menu(point(px(200.0), px(200.0)), sz, vp), point(px(200.0), px(200.0)));
        // Near right & bottom edges: flips left & above pointer.
        assert_eq!(
            place_menu(point(px(950.0), px(730.0)), sz, vp),
            point(px(950.0 - MENU_W), px(730.0 - mh))
        );
        // Near top-left corner: clamps to EDGE.
        assert_eq!(place_menu(point(px(2.0), px(2.0)), sz, vp), point(px(EDGE), px(EDGE)));
        // Tiny viewport: clamps to EDGE.
        let tiny = size(px(120.0), px(100.0));
        assert_eq!(place_menu(point(px(80.0), px(80.0)), sz, tiny), point(px(EDGE), px(EDGE)));
    }

    #[test]
    fn submenu_row_rect_accounts_for_items_and_separators() {
        let entries = vec![
            MenuEntry::Item { id: "a", label: "A", shortcut: "", action: CtxAction::Copy, disabled: false },
            MenuEntry::Separator,
            MenuEntry::Submenu { id: "s", label: "表格", items: Vec::new(), disabled: false },
        ];
        let origin = point(px(100.0), px(200.0));
        let rect = submenu_row_rect(origin, &entries, 2);
        assert_eq!(rect.origin.x, px(100.0 + BORDER + PAD));
        assert_eq!(rect.origin.y, px(200.0 + BORDER + PAD + ROW_H + SEP_H));
        assert_eq!(rect.size, size(px(MENU_W - 2.0 * (BORDER + PAD)), px(ROW_H)));
        assert_eq!(rect.bottom() + px(PAD + BORDER), origin.y + menu_size(&entries).height);
    }

    #[test]
    fn selection_hit_test_preserves_inside_and_clears_outside() {
        let sel = (
            Caret { path: TextPath::top(0), at: 5 },
            Caret { path: TextPath::top(0), at: 12 },
        );
        let rects = vec![Bounds::new(point(px(100.0), px(200.0)), size(px(80.0), px(28.0)))];

        // Strictly inside selection.
        assert!(caret_in_selection(
            &sel,
            &Caret { path: TextPath::top(0), at: 8 },
            point(px(140.0), px(214.0)),
            &rects
        ));
        // Outside selection.
        assert!(!caret_in_selection(
            &sel,
            &Caret { path: TextPath::top(0), at: 2 },
            point(px(60.0), px(214.0)),
            &rects
        ));
        // Boundary hit inside rect vs far outside rect in line margin.
        assert!(caret_in_selection(
            &sel,
            &Caret { path: TextPath::top(0), at: 12 },
            point(px(179.0), px(214.0)),
            &rects
        ));
        assert!(!caret_in_selection(
            &sel,
            &Caret { path: TextPath::top(0), at: 12 },
            point(px(400.0), px(214.0)),
            &rects
        ));
    }

    #[test]
    fn link_entries_appear_first_in_electron_order() {
        let target = crate::linkbox::LinkTarget {
            path: TextPath::top(0),
            range: 0..4,
            existing: true,
            href: "https://example.com".into(),
            title: String::new(),
        };
        let entries = build_entries_with_link(true, false, true, false, Some(&target), false);
        let labels: Vec<&str> = entries
            .iter()
            .map(|e| match e {
                MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                MenuEntry::Separator => "---",
            })
            .collect();
        assert_eq!(
            labels,
            vec!["编辑链接", "打开链接", "移除链接", "---", "剪切", "复制", "粘贴", "---", "全选"]
        );

        let empty_href = crate::linkbox::LinkTarget { href: String::new(), ..target };
        let entries_no_open = build_entries_with_link(true, false, true, false, Some(&empty_href), false);
        let labels_no_open: Vec<&str> = entries_no_open
            .iter()
            .map(|e| match e {
                MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                MenuEntry::Separator => "---",
            })
            .collect();
        assert_eq!(
            labels_no_open,
            vec!["编辑链接", "移除链接", "---", "剪切", "复制", "粘贴", "---", "全选"]
        );

        let entries_add = build_entries_with_link(true, true, true, false, None, true);
        let labels_add: Vec<&str> = entries_add
            .iter()
            .map(|e| match e {
                MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                MenuEntry::Separator => "---",
            })
            .collect();
        assert_eq!(
            labels_add,
            vec!["添加链接…", "---", "剪切", "复制", "粘贴", "---", "全选"]
        );
        assert!(CtxAction::RemoveLink.is_destructive());
        assert!(!CtxAction::Copy.is_destructive());
    }

    #[test]
    fn stale_preview_paint_drops_context_menu_while_fresh_allows() {
        assert!(!super::can_open_ctx_menu(true, 4, 4));
        assert!(!super::can_open_ctx_menu(false, 3, 4));
        assert!(!super::can_open_ctx_menu(false, u64::MAX, 4));
        assert!(super::can_open_ctx_menu(false, 4, 4));
    }

    #[test]
    fn details_entries_appear_in_block_group_only_outside_tables() {
        let base = crate::tablemenu::with_table_entries(
            build_entries(true, false, true, false),
            false,
            true,
            false,
        );
        let outside = with_details_entries(base.clone(), false, None, true, false);
        let labels = |entries: &[MenuEntry]| -> Vec<&str> {
            entries
                .iter()
                .map(|e| match e {
                    MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                    MenuEntry::Separator => "---",
                })
                .collect()
        };
        assert_eq!(
            labels(&outside),
            vec!["折叠块", "插入表格", "---", "剪切", "复制", "粘贴", "---", "全选"]
        );

        let inside_open = with_details_entries(base.clone(), false, Some(true), true, false);
        assert_eq!(
            labels(&inside_open),
            vec!["默认展开", "取消折叠块", "插入表格", "---", "剪切", "复制", "粘贴", "---", "全选"]
        );
        assert!(matches!(
            inside_open[0],
            MenuEntry::Item { action: CtxAction::ToggleDetailsOpen(true), .. }
        ));

        let in_table = with_details_entries(base, true, Some(false), true, false);
        assert_eq!(labels(&in_table), vec!["插入表格", "---", "剪切", "复制", "粘贴", "---", "全选"]);
    }

    #[test]
    fn read_menu_matches_electron_items_and_hides_edit_only_actions() {
        use crate::ctxprops::AnchorCtx;
        use marklore_core::ctxanchor::AnchorSpot;

        let anchor = AnchorCtx {
            spot: AnchorSpot { id: None, label: "Para".into(), insert: None },
            has_file: true,
        };
        let rows = |entries: &[MenuEntry]| -> Vec<(&'static str, bool)> {
            entries
                .iter()
                .map(|e| match e {
                    MenuEntry::Item { label, disabled, .. }
                    | MenuEntry::Submenu { label, disabled, .. } => (*label, *disabled),
                    MenuEntry::Separator => ("---", false),
                })
                .collect()
        };

        // Plain paragraph in Read mode, no front matter
        let plain = build_read_entries(false, true, false, Some(&anchor), false, false, true, false, false, false);
        assert_eq!(
            rows(&plain),
            vec![
                ("复制指向这里的链接", false),
                ("---", false),
                ("添加属性", false),
                ("添加默认属性", false),
            ]
        );

        // Broken link + selection + AI mark + partial front matter
        let broken = build_read_entries(true, true, true, Some(&anchor), true, true, true, false, false, false);
        assert_eq!(
            rows(&broken),
            vec![
                ("修复链接…", false),
                ("---", false),
                ("复制", false),
                ("复制指向这里的链接", false),
                ("标记给 AI…", false),
                ("---", false),
                ("添加默认属性", false),
            ]
        );

        // Full front matter + unsaved file: anchor disabled, no broken-link repair, no trailing separator
        let unsaved_anchor = AnchorCtx { has_file: false, ..anchor };
        let full = build_read_entries(true, false, false, Some(&unsaved_anchor), false, true, false, false, false, false);
        assert_eq!(rows(&full), vec![("复制指向这里的链接", true)]);
    }

    #[test]
    fn shared_menu_helpers_step_and_jump_enabled_rows() {
        let items = [false, true, false, true, true];
        assert_eq!(edge_menu_index(&items, false, |e| *e), Some(1));
        assert_eq!(edge_menu_index(&items, true, |e| *e), Some(4));
        assert_eq!(step_menu_index(&items, None, true, |e| *e), Some(1));
        assert_eq!(step_menu_index(&items, None, false, |e| *e), Some(4));
        assert_eq!(step_menu_index(&items, Some(1), true, |e| *e), Some(3));
        assert_eq!(step_menu_index(&items, Some(4), true, |e| *e), Some(1));
        assert_eq!(step_menu_index(&items, Some(1), false, |e| *e), Some(4));
        assert_eq!(edge_menu_index(&[false, false], false, |e| *e), None);

        let b = Bounds::new(point(px(100.0), px(40.0)), size(px(80.0), px(20.0)));
        assert_eq!(anchor_point_for_bounds(b), point(px(108.0), px(64.0)));
    }

    #[test]
    fn characterize_menu_stepping_empty_single_absent_and_disabled() {
        let empty: [bool; 0] = [];
        assert_eq!(step_menu_index(&empty, None, true, |e| *e), None);
        assert_eq!(step_menu_index(&empty, None, false, |e| *e), None);
        assert_eq!(step_menu_index(&empty, Some(0), true, |e| *e), None);
        assert_eq!(edge_menu_index(&empty, false, |e| *e), None);
        assert_eq!(edge_menu_index(&empty, true, |e| *e), None);

        let all_off = [false, false];
        assert_eq!(step_menu_index(&all_off, None, true, |e| *e), None);
        assert_eq!(step_menu_index(&all_off, Some(0), false, |e| *e), None);
        assert_eq!(edge_menu_index(&all_off, true, |e| *e), None);

        let single = [false, true, false];
        assert_eq!(step_menu_index(&single, None, true, |e| *e), Some(1));
        assert_eq!(step_menu_index(&single, None, false, |e| *e), Some(1));
        assert_eq!(step_menu_index(&single, Some(1), true, |e| *e), Some(1));
        assert_eq!(step_menu_index(&single, Some(1), false, |e| *e), Some(1));
        assert_eq!(edge_menu_index(&single, false, |e| *e), Some(1));
        assert_eq!(edge_menu_index(&single, true, |e| *e), Some(1));

        let mixed = [false, true, false, true, true];
        assert_eq!(step_menu_index(&mixed, Some(2), true, |e| *e), Some(1));
        assert_eq!(step_menu_index(&mixed, Some(2), false, |e| *e), Some(4));
        assert_eq!(step_menu_index(&mixed, Some(99), true, |e| *e), Some(1));
        assert_eq!(step_menu_index(&mixed, Some(99), false, |e| *e), Some(4));
    }

    #[test]
    fn list_cursor_covers_wrap_clamp_edges_deltas_and_predicate() {
        let avail = [false, true, false, true, true, false];
        assert_eq!(step_list_cursor(None, ListStep::By(1), 0, |_| true, ListEdge::Wrap), None);
        assert_eq!(step_list_cursor(Some(0), ListStep::By(1), 2, |_| false, ListEdge::Clamp), None);
        assert_eq!(step_list_cursor(None, ListStep::Edge(false), avail.len(), |i| avail[i], ListEdge::Clamp), Some(1));
        assert_eq!(step_list_cursor(None, ListStep::Edge(true), avail.len(), |i| avail[i], ListEdge::Clamp), Some(4));
        assert_eq!(step_list_cursor(Some(1), ListStep::By(-1), avail.len(), |i| avail[i], ListEdge::Clamp), Some(1));
        assert_eq!(step_list_cursor(Some(4), ListStep::By(1), avail.len(), |i| avail[i], ListEdge::Clamp), Some(4));
        assert_eq!(step_list_cursor(Some(1), ListStep::By(5), avail.len(), |i| avail[i], ListEdge::Clamp), Some(4));
        assert_eq!(step_list_cursor(Some(4), ListStep::By(1), avail.len(), |i| avail[i], ListEdge::Wrap), Some(1));
        assert_eq!(step_list_cursor(Some(2), ListStep::By(1), avail.len(), |i| avail[i], ListEdge::Wrap), Some(3));
        assert_eq!(step_list_cursor(Some(2), ListStep::By(-1), avail.len(), |i| avail[i], ListEdge::Wrap), Some(1));
    }

    #[test]
    fn caret_menu_anchor_intersects_uncovered_viewport() {
        let viewport = Bounds::new(point(px(200.0), px(50.0)), size(px(800.0), px(600.0)));
        let toolbar_cover = px(40.0);
        // Uncovered viewport top is 90, S6 = 24 => fallback (224, 114).
        let fallback = point(px(224.0), px(114.0));

        // 1) Visible caret uses caret bottom-left anchor.
        let visible_caret = Bounds::new(point(px(300.0), px(120.0)), size(px(2.0), px(20.0)));
        assert_eq!(
            caret_menu_anchor_in_viewport(Some(visible_caret), None, viewport, toolbar_cover),
            anchor_point_for_bounds(visible_caret)
        );

        // 2) Caret hidden entirely under editing toolbar (y = 60..80 < uncovered top 90) falls back.
        let covered_caret = Bounds::new(point(px(300.0), px(60.0)), size(px(2.0), px(20.0)));
        assert_eq!(
            caret_menu_anchor_in_viewport(Some(covered_caret), None, viewport, toolbar_cover),
            fallback
        );

        // 3) Off-screen caret with visible cell falls back to cell anchor.
        let offscreen_caret = Bounds::new(point(px(300.0), px(-120.0)), size(px(2.0), px(20.0)));
        let visible_cell = Bounds::new(point(px(260.0), px(150.0)), size(px(120.0), px(28.0)));
        assert_eq!(
            caret_menu_anchor_in_viewport(
                Some(offscreen_caret),
                Some(visible_cell),
                viewport,
                toolbar_cover
            ),
            anchor_point_for_bounds(visible_cell)
        );

        // 4) Both caret and cell off-screen fall back to top-left below toolbar.
        let offscreen_cell = Bounds::new(point(px(260.0), px(700.0)), size(px(120.0), px(28.0)));
        assert_eq!(
            caret_menu_anchor_in_viewport(
                Some(offscreen_caret),
                Some(offscreen_cell),
                viewport,
                toolbar_cover
            ),
            fallback
        );
    }

    #[test]
    fn submenu_hover_guard_preserves_pending_timer_on_same_row_jitter() {
        // First hover over row 0 schedules.
        assert!(should_schedule_submenu(None, None, false, 0));
        // Repeated mouse moves on row 0 while its 120 ms timer is pending do NOT reset it.
        assert!(!should_schedule_submenu(Some(0), None, true, 0));
        // Once open on row 0, moves on row 0 do NOT reschedule.
        assert!(!should_schedule_submenu(Some(0), Some(0), false, 0));
        // Moving to another submenu row (1) always schedules, even while row 0 is pending or open.
        assert!(should_schedule_submenu(Some(0), None, true, 1));
        assert!(should_schedule_submenu(Some(0), Some(0), false, 1));
        // After keyboard Left closed row 0 (no pending task), hovering row 0 schedules again.
        assert!(should_schedule_submenu(Some(0), None, false, 0));
    }

    #[test]
    fn submenu_row_rect_with_border_zero_matches_light_panel_inset() {
        let entries = vec![
            MenuEntry::Submenu { id: "s0", label: "行与列", items: Vec::new(), disabled: false },
            MenuEntry::Submenu { id: "s1", label: "列对齐", items: Vec::new(), disabled: false },
        ];
        let origin = point(px(108.0), px(228.0));
        let light = submenu_row_rect_with_border(origin, &entries, 1, 0.0);
        assert_eq!(light.origin, point(px(108.0 + PAD), px(228.0 + PAD + ROW_H)));
        assert_eq!(light.size, size(px(MENU_W - 2.0 * PAD), px(ROW_H)));
        let dark = submenu_row_rect_with_border(origin, &entries, 1, BORDER);
        assert_eq!(dark.origin, point(px(108.0 + BORDER + PAD), px(228.0 + BORDER + PAD + ROW_H)));
    }

    #[cfg(feature = "shot")]
    fn shot_style() -> crate::textblock::TextStyle {
        let font = gpui::font("sans");
        crate::textblock::TextStyle {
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
        }
    }

    /// The editor with its menu over it, as the shell draws them.
    #[cfg(feature = "shot")]
    struct Host(Entity<Editor>);

    #[cfg(feature = "shot")]
    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let menu = self.0.read(cx).ctx_menu_view();
            div()
                .size_full()
                .child(self.0.clone())
                .children(menu.map(|v| v.cached(gpui::StyleRefinement::default().absolute().size_0())))
        }
    }

    /// A window with an editor on `text` in Edit mode, and that editor.
    #[cfg(feature = "shot")]
    fn shot_editor<'a>(cx: &'a mut gpui::TestAppContext, text: &str) -> (Entity<Editor>, &'a mut gpui::VisualTestContext) {
        let text = text.to_string();
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let ed = cx.new(|cx| {
                Editor::from_text(
                    std::path::PathBuf::from("Note.md"), text, None, shot_style(), "test", 100, std::path::PathBuf::new(), cx,
                )
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
        vcx.run_until_parked();
        (ed, vcx)
    }

    /// A click on `首行为表头` in the picker beside `插入表格` toggles it and
    /// leaves the menu, the picker and the menu's focus as they were.
    #[cfg(feature = "shot")]
    #[test]
    fn a_header_toggle_click_keeps_the_menu_and_the_picker_open() {
        let saved = crate::settings::current();
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) =
            shot_editor(&mut cx, "First paragraph of the note.\n\nSecond paragraph.\n\nThird paragraph.\n\nFourth paragraph.\n");
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu_at_caret(w, cx)));
        vcx.run_until_parked();
        let (view, ix) = vcx.update(|_, cx| {
            let m = ed.read(cx).ctx_menu.as_ref().expect("the menu opens");
            let v = m.view.read(cx);
            let ix = (0..m.items.len()).find(|&i| v.is_picker_row(i)).unwrap_or_else(|| {
                let rows: Vec<String> = m
                    .items
                    .iter()
                    .map(|e| match e {
                        MenuEntry::Item { label, disabled, .. } => format!("{label}{}", if *disabled { "(off)" } else { "" }),
                        MenuEntry::Submenu { label, .. } => format!("{label}>"),
                        MenuEntry::Separator => "-".into(),
                    })
                    .collect();
                { let e = ed.read(cx); panic!("no 插入表格 row in {rows:?}; editable={} mode={:?} doc_editable={} rich={}", e.editable, e.modes.mode, e.doc.editable(), e.rich_active()) }
            });
            (m.view.clone(), ix)
        });
        vcx.update(|_, cx| view.update(cx, |m, cx| m.open_picker_row(ix, cx)));
        vcx.run_until_parked();
        let panel = vcx
            .update(|_, cx| ed.read(cx).ctx_menu.as_ref().and_then(|m| m.submenu_bounds.get()))
            .expect("the picker is painted");
        let was = vcx.update(|_, cx| view.read(cx).picker.as_ref().map(|(p, _)| p.read(cx).model.header)).expect("a picker");
        let at = crate::tablepicker::header_row_center(panel);
        vcx.simulate_mouse_move(at, None, gpui::Modifiers::default());
        vcx.simulate_click(at, gpui::Modifiers::default());
        vcx.update(|w, cx| {
            let m = ed.read(cx).ctx_menu.as_ref().expect("the menu stays open");
            assert!(m.focus.is_focused(w), "the menu keeps the focus");
            let v = m.view.read(cx);
            assert_eq!(v.open_submenu, Some(ix), "the picker stays open");
            let (p, _) = v.picker.as_ref().expect("the same picker");
            assert_eq!(p.read(cx).model.header, !was, "the click toggles 首行为表头");
        });
        crate::settings::set(saved);
    }

    /// A right-click on selected text in a quote, the selection begun in the
    /// paragraph before it, keeps the selection, and both picker routes put
    /// the table in the quote, after the block clicked.
    #[cfg(feature = "shot")]
    #[test]
    fn a_right_click_in_a_selection_places_the_table_at_the_block_clicked() {
        use marklore_core::edit::{Caret, Step};
        let quote = |i| TextPath { steps: vec![Step::Quote(i)], ..TextPath::top(1) };
        for grid in [true, false] {
            let mut cx = gpui::TestAppContext::single();
            let (ed, vcx) = shot_editor(&mut cx, "First paragraph.\n\n> Quoted one.\n>\n> Quoted two.\n");
            vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    e.anchor = Some(Caret { path: TextPath::top(0), at: 2 });
                    e.caret = Caret { path: quote(0), at: 6 };
                    cx.notify();
                })
            });
            vcx.run_until_parked();
            let pos = vcx.update(|_, cx| {
                let (b, lay) = ed.read(cx).painted.get(&quote(0)).cloned().expect("the quote is painted");
                let r = lay.caret_rect(2, false);
                b.origin + r.origin + point(px(1.0), r.size.height / 2.0)
            });
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu(pos, w, cx)));
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let m = e.ctx_menu.as_ref().expect("the menu opens");
                assert_eq!(m.table_spot, Some(crate::tablemenu::TableSpot::After(quote(0))));
                let sel = e.sel().map(|(a, b)| (a.path, b.path));
                assert_eq!(sel, Some((TextPath::top(0), quote(0))), "the selection stays");
            });
            if grid {
                let shape = crate::editor::toolbar::markdown::TableShape { columns: 2, rows: 2, header: true, row_header: false };
                vcx.update(|w, cx| ed.update(cx, |e, cx| e.insert_table_from_ctx(Some(shape), w, cx)));
                vcx.update(|_, cx| {
                    let doc = &ed.read(cx).doc;
                    assert_eq!(doc.blocks.len(), 2, "nothing goes at the top level");
                    assert!(doc.table_cells(&quote(1)).is_some(), "the table follows the block clicked");
                    assert_eq!(doc.flat(&quote(2)).map(|f| f.text.clone()).as_deref(), Some("Quoted two."));
                });
            } else {
                // 自定义尺寸… opens the size form, which inserts there.
                vcx.update(|w, cx| ed.update(cx, |e, cx| e.insert_table_from_ctx(None, w, cx)));
                vcx.update(|_, cx| assert_eq!(ed.read(cx).table_form_spot(), Some(quote(0))));
            }
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn refusing_a_table_after_an_unclosed_quote_fence_keeps_undo_history() {
        use crate::tablemenu::{TableAction, TableSpot};
        use marklore_core::edit::Step;

        let source = "Before.\n\n> ~~~text\n> sample\n";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            assert!(e.run_table_action(TableAction::InsertTable, Some(TableSpot::After(TextPath::top(0))), cx));
            assert!(e.doc.table_at(&TextPath::top(1)).is_some());
            let edited = e.doc.save();
            let past = e.undo.past.len();
            let code = TextPath { steps: vec![Step::Quote(0)], ..TextPath::top(2) };
            assert!(e.doc.is_code(&code));
            assert!(!e.run_table_action(TableAction::InsertTable, Some(TableSpot::After(code)), cx));
            assert_eq!(e.doc.save(), edited);
            // Undo skips identical snapshots, so also check no entry was added.
            assert_eq!(e.undo.past.len(), past);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn refusing_a_lossy_table_fallback_keeps_undo_history() {
        use marklore_core::edit::Step;

        let source = "Before.\n\n<details open>\n<summary>Summary</summary>\n\n123.  Item\n\n      ```text\n      sample\n      ```\n\n      After\n\n</details>\n";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            use crate::tablemenu::{TableAction, TableSpot};

            assert!(e.run_table_action(TableAction::InsertTable, Some(TableSpot::After(TextPath::top(0))), cx));
            let edited = e.doc.save();
            let past = e.undo.past.len();
            let path = TextPath { steps: vec![Step::Details(1), Step::List(0, 2)], ..TextPath::top(2) };
            assert_eq!(e.doc.flat(&path).unwrap().text, "After");
            e.caret = Caret { path, at: 0 };
            let caret = e.caret.clone();
            let shape = crate::editor::toolbar::markdown::TableShape { columns: 2, rows: 2, header: true, row_header: false };
            e.insert_shaped_table(shape, cx);

            assert_eq!(e.caret, caret);
            assert_eq!(e.doc.save(), edited);
            assert_eq!(e.undo.past.len(), past);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn refusing_a_table_paste_preserves_an_earlier_quote_edit_and_undo() {
        use marklore_core::edit::Step;

        let fence = ">~~~text\n>sample\n>~~~\n";
        let source = format!("{fence}>\n>after\n");
        let prose = TextPath { steps: vec![Step::Quote(1)], ..TextPath::top(0) };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, &source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.caret = Caret { path: prose.clone(), at: 5 };
            e.paste_text_with_mode("X", false, cx);
            let edited = e.doc.save();
            assert_eq!(edited, source.replace("after", "afterX"));
            e.caret.at = 0;
            let caret = e.caret.clone();
            let past = e.undo.past.len();
            let future = e.undo.future.len();
            let revision = e.doc_rev;

            e.paste_text_with_mode(marklore_core::table::NEW_TABLE, true, cx);

            assert!(e.img_insert.toast.is_some());
            assert_eq!(e.caret, caret);
            assert_eq!(e.doc.flat(&prose).unwrap().text, "afterX");
            assert_eq!(e.doc_rev, revision);
            assert_eq!(e.doc.save(), edited);
            assert_eq!(e.undo.past.len(), past);
            assert_eq!(e.undo.future.len(), future);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);

            e.caret = caret;
            e.paste_text_with_mode(marklore_core::table::NEW_TABLE, true, cx);
            let table = marklore_core::table::NEW_TABLE.lines().map(|row| format!(">{row}\n")).collect::<String>();
            assert_eq!(e.doc.save(), format!("{fence}{table}>\n>after\n"));
            assert!(e.doc.table_at(&prose).is_some());
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_table_pasted_after_a_deleted_one_keeps_the_rest_and_undo() {
        use crate::tablemenu::{TableAction, TableSpot};
        use marklore_core::edit::Step;

        let source = "<details open>\n<summary>Summary</summary>\n\n123. Item\n\n     | Existing |\n     | --- |\n\n     ```text\n     sample\n     ```\n\n     After\n\n</details>\n";
        let child = |i| TextPath { steps: vec![Step::Details(1), Step::List(0, i)], ..TextPath::top(0) };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            let path = child(1);
            assert!(e.doc.table_at(&path).is_some());
            assert!(e.run_table_action(TableAction::DeleteTable, Some(TableSpot::Cell { path, row: 0, col: 0 }), cx));
            assert!(e.doc.is_code(&child(1)));
            assert_eq!(e.doc.flat(&child(2)).unwrap().text, "After");
            e.caret = Caret { path: child(2), at: 0 };
            let edited = e.doc.save();

            e.paste_text_with_mode("| Replacement |\n| --- |", true, cx);

            assert_eq!(e.caret, Caret { path: child(3), at: 0 });
            assert!(e.doc.table_at(&child(2)).is_some());
            assert_eq!(e.doc.flat(&child(3)).unwrap().text, "After");
            let lines = |text: &str| -> Vec<String> {
                text.lines().filter(|line| !line.trim().is_empty()).map(str::to_owned).collect()
            };
            let wanted = source
                .replace("     | Existing |\n     | --- |\n", "")
                .replace("     After\n", "     | Replacement |\n     | --- |\n     After\n");
            assert_eq!(lines(&e.doc.save()), lines(&wanted));
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), edited);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn refusing_insert_table_on_a_list_item_keeps_its_open_fence_eof() {
        use crate::tablemenu::{TableAction, TableSpot};
        use marklore_core::edit::Step;

        let source = "123.  Item\n\n      ```text\n      sample\n\n\n\n";
        let child = |i| TextPath { steps: vec![Step::List(0, i)], ..TextPath::top(0) };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.caret = Caret { path: child(0), at: 0 };
            let caret = e.caret.clone();
            let code = e.doc.code_at(&child(1)).unwrap().text;
            let past = e.undo.past.len();
            let revision = e.doc_rev;

            assert!(!e.run_table_action(TableAction::InsertTable, Some(TableSpot::After(child(0))), cx));

            assert_eq!(e.caret, caret);
            assert_eq!(e.doc.code_at(&child(1)).unwrap().text, code);
            assert_eq!(e.doc.save(), source);
            assert_eq!(e.doc_rev, revision);
            assert_eq!(e.undo.past.len(), past);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn insert_table_menu_targets_the_first_of_two_identical_fences() {
        use crate::tablemenu::{TableAction, TableSpot};
        use marklore_core::edit::Step;

        let head = "123. Item\n\n";
        let fence = "     ```text\n     sample\n     ```\n";
        let between = "\n     Between\n\n";
        let source = format!("{head}{fence}{between}{fence}");
        let child = |i| TextPath { steps: vec![Step::List(0, i)], ..TextPath::top(0) };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, &source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            assert!(e.doc.is_code(&child(1)));
            assert_eq!(e.doc.node(&child(1)), e.doc.node(&child(3)));
            let past = e.undo.past.len();

            assert!(e.run_table_action(TableAction::InsertTable, Some(TableSpot::After(child(1))), cx));

            let table = marklore_core::table::NEW_TABLE.lines().map(|row| format!("     {row}\n")).collect::<String>();
            assert_eq!(e.doc.save(), format!("{head}{fence}{table}{between}{fence}"));
            assert!(e.doc.table_at(&child(2)).is_some());
            assert_eq!(e.doc.node(&child(1)), e.doc.node(&child(4)));
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn refusing_a_mixed_table_paste_that_cannot_promote_an_overflow_row() {
        let source = "| Cell suffix |\n| --- |\n| Next | extra text |\n";
        let caret = Caret { path: TextPath { cell: Some((0, 0)), ..TextPath::top(0) }, at: "Cell".len() };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.caret = caret.clone();
            let revision = e.doc_rev;
            let past = e.undo.past.len();
            let future = e.undo.future.len();

            e.paste_text_with_mode("| New |\n| --- |\n\nNote", true, cx);

            assert_eq!(e.doc.save(), source);
            assert_eq!(e.doc.blocks.len(), 1);
            assert_eq!(e.caret, caret);
            assert_eq!(e.doc_rev, revision);
            assert_eq!(e.undo.past.len(), past);
            assert_eq!(e.undo.future.len(), future);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn mixed_table_paste_keeps_link_source_in_a_promoted_row() {
        let source = "| Heading |\n| --- |\n| Next [](agenda.md) item |";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            let caret = Caret { path: TextPath { cell: Some((0, 0)), ..TextPath::top(0) }, at: "He".len() };
            e.caret = caret.clone();
            let past = e.undo.past.len();
            e.paste_text_with_mode("| New |\n| --- |\n\nNote", true, cx);
            let saved = e.doc.save();
            assert!(saved.ends_with("\n\n| Next [](agenda.md) item |\n| --- |"), "{saved:?}");
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            assert_eq!(e.caret, caret);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), saved);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn refusing_a_mixed_table_paste_that_drops_split_row_bytes() {
        let source = "| Head |\n| --- |\n| Body suffix | extra text |\n| Next |\n";
        let caret = Caret { path: TextPath { cell: Some((1, 0)), ..TextPath::top(0) }, at: "Body".len() };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.caret = caret.clone();
            let revision = e.doc_rev;
            let past = e.undo.past.len();
            let future = e.undo.future.len();

            e.paste_text_with_mode("| New |\n| --- |\n\nNote", true, cx);

            assert_eq!(e.doc.save(), source);
            assert_eq!(e.doc.blocks.len(), 1);
            assert_eq!(e.caret, caret);
            assert_eq!(e.doc_rev, revision);
            assert_eq!(e.undo.past.len(), past);
            assert_eq!(e.undo.future.len(), future);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn mixed_table_paste_carries_retained_cell_entities_into_the_reopen() {
        let table = "| AlphaBeta | &amp;copy; |\n| --- | --- |\n";
        // In the body-row case the upper table must rewrite the row because
        // the blank cell inserted at the end has no alignment.
        let body = "| A | B | C |\n| --- | --- | ---: |\n| &amp;copy; | AlphaBeta | Tail |\n";
        for (source, row, col, kept) in [
            (table.to_string(), 0, 0, 1),
            (format!("{table}| Later | row |\n"), 0, 0, 1),
            (body.to_string(), 1, 1, 0),
        ] {
            let caret = Caret { path: TextPath { cell: Some((row, col)), ..TextPath::top(0) }, at: "Alpha".len() };
            let retained = TextPath { cell: Some((row, kept)), ..TextPath::top(0) };
            let mut cx = gpui::TestAppContext::single();
            let (ed, vcx) = shot_editor(&mut cx, &source);
            vcx.update(|window, cx| ed.update(cx, |e, cx| {
                e.caret = caret.clone();
                assert_eq!(e.doc.flat(&retained).unwrap().text, "&copy;");
                let past = e.undo.past.len();

                e.paste_text_with_mode("| New |\n| --- |\n\nNote", true, cx);

                let saved = e.doc.save();
                let reopened = marklore_core::Document::open(&saved);
                let retained_after = TextPath { block: if row == 0 { 3 } else { 0 }, ..retained.clone() };
                assert_eq!(reopened.flat(&retained_after).unwrap().text, "&copy;");
                assert!(saved.contains("&amp;copy;"), "{saved:?}");
                assert_eq!(e.undo.past.len(), past + 1);
                e.undo(&crate::editor::Undo, window, cx);
                assert_eq!(e.doc.save(), source);
                assert_eq!(e.doc.flat(&retained).unwrap().text, "&copy;");
                assert_eq!(e.caret, caret);
                e.redo(&crate::editor::Redo, window, cx);
                assert_eq!(e.doc.save(), saved);
            }));
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn refusing_a_mixed_table_paste_that_changes_the_active_cell_head() {
        let source = "| A | B | C |\n| --- | --- | ---: |\n| Keep | &amp;copy;AlphaBeta | Tail |";
        let caret = Caret { path: TextPath { cell: Some((1, 1)), ..TextPath::top(0) }, at: "&copy;Alpha".len() };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.caret = caret.clone();
            let cell = e.doc.flat(&caret.path).unwrap();
            assert_eq!(cell.text, "&copy;AlphaBeta");
            let revision = e.doc_rev;
            let past = e.undo.past.len();
            let future = e.undo.future.len();

            e.paste_text_with_mode("| New |\n| --- |\n\nNote", true, cx);

            assert_eq!(e.doc.save(), source);
            assert_eq!(e.doc.blocks.len(), 1);
            assert_eq!(e.doc.flat(&caret.path), Some(cell));
            assert_eq!(e.caret, caret);
            assert_eq!(e.doc_rev, revision);
            assert_eq!(e.undo.past.len(), past);
            assert_eq!(e.undo.future.len(), future);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn mixed_table_paste_keeps_retained_cells_on_both_sides() {
        let source = "| Left | AlphaBeta | Right |\n| --- | --- | --- |\n";
        let cell = |block, col| TextPath { cell: Some((0, col)), ..TextPath::top(block) };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.caret = Caret { path: cell(0, 1), at: "Alpha".len() };
            let left = e.doc.flat(&cell(0, 0)).unwrap();
            let right = e.doc.flat(&cell(0, 2)).unwrap();

            e.paste_text_with_mode("| New |\n| --- |\n\nNote", true, cx);

            let reopened = marklore_core::Document::open(&e.doc.save());
            assert_eq!(reopened.flat(&cell(0, 0)), Some(left));
            assert_eq!(reopened.flat(&cell(3, 2)), Some(right));
            assert_eq!(reopened.flat(&cell(1, 0)).unwrap().text, "New");
            assert_eq!(reopened.flat(&TextPath::top(2)).unwrap().text, "NoteBeta");
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn mixed_table_paste_keeps_link_source_in_the_split_row() {
        let source = "| AlphaBeta | Next [](agenda.md) item |\n| --- | --- |";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.caret = Caret { path: TextPath { cell: Some((0, 0)), ..TextPath::top(0) }, at: "Alpha".len() };
            let past = e.undo.past.len();
            e.paste_text_with_mode("| New |\n| --- |\n\nNote", true, cx);
            let saved = e.doc.save();
            assert!(saved.contains("\n\n|   | Next [](agenda.md) item |\n"), "{saved:?}");
            let reopened = marklore_core::Document::open(&saved);
            assert_eq!(reopened.flat(&TextPath::top(2)).unwrap().text, "NoteBeta");
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), saved);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn mixed_table_paste_accepts_and_keeps_the_compact_untouched_row() {
        let source = "| AlphaBeta | Right |\n| --- | --- |\n|Next|Item|";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            let caret = Caret { path: TextPath { cell: Some((0, 0)), ..TextPath::top(0) }, at: "Alpha".len() };
            e.caret = caret.clone();
            let past = e.undo.past.len();
            e.paste_text_with_mode("| New |\n| --- |\n\nNote", true, cx);
            let saved = e.doc.save();
            assert!(saved.ends_with("\n|Next|Item|"), "{saved:?}");
            let reopened = marklore_core::Document::open(&saved);
            let lower = reopened.table_at(&TextPath::top(3)).unwrap();
            assert_eq!(lower.rows[1][0].text, "Next");
            assert_eq!(lower.rows[1][1].text, "Item");
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            assert_eq!(e.caret, caret);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), saved);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn refusing_a_mixed_table_paste_in_a_cell_keeps_the_suffix_and_history() {
        let source = "| Cell suffix |\n| --- |\n| Next |\n\nFollowing prose.\n";
        let before = source.replace("Following prose.", "Following prose");
        let after = source.replace("Following prose.", "Following prose. Additional.");
        let caret = Caret { path: TextPath { cell: Some((0, 0)), ..TextPath::top(0) }, at: 5 };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, &before);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.caret = Caret { path: TextPath::top(1), at: "Following prose".len() };
            e.paste_text_with_mode(".", false, cx);
            assert_eq!(e.doc.save(), source);
            e.undo.close();
            e.paste_text_with_mode(" Additional.", false, cx);
            assert_eq!(e.doc.save(), after);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);

            e.caret = caret.clone();
            assert_eq!(e.doc.flat(&caret.path).unwrap().text, "Cell suffix");
            let revision = e.doc_rev;
            let past = e.undo.past.len();
            let future = e.undo.future.len();
            assert!(past > 0 && future > 0);

            e.paste_text_with_mode("| New |\n| --- |\n\n~~~\ncode", true, cx);

            assert_eq!(e.doc.blocks.len(), 2);
            assert_eq!(e.doc.flat(&caret.path).unwrap().text, "Cell suffix");
            assert_eq!(e.doc.flat(&TextPath::top(1)).unwrap().text, "Following prose.");
            assert_eq!(e.doc.save(), source);
            assert_eq!(e.caret, caret);
            assert_eq!(e.doc_rev, revision);
            assert_eq!(e.undo.past.len(), past);
            assert_eq!(e.undo.future.len(), future);

            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), after);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), before);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn keyboard_insert_table_refuses_after_an_unclosed_pre_block() {
        let source = "<pre>\nraw\n";
        let path = TextPath::top(0);
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            assert!(matches!(e.doc.node(&path), Some(marklore_core::Block::Raw { kind: marklore_core::RawKind::Html, .. })));
            e.caret = Caret { path: path.clone(), at: 0 };
            e.set_node_sel(Some(path.clone()));
            e.open_ctx_menu_at_caret(w, cx);
            let menu = e.ctx_menu.as_ref().expect("the keyboard menu opens");
            assert_eq!(menu.table_spot, Some(crate::tablemenu::TableSpot::After(path.clone())));
            let past = e.undo.past.len();
            let future = e.undo.future.len();
            let revision = e.doc_rev;
            let shape = crate::editor::toolbar::markdown::TableShape { columns: 2, rows: 2, header: true, row_header: false };

            e.insert_table_from_ctx(Some(shape), w, cx);

            assert_eq!(e.doc.blocks.len(), 1);
            assert_eq!(e.doc.save(), source);
            assert_eq!(e.node_selected(), Some(&path));
            assert_eq!(e.doc_rev, revision);
            assert_eq!(e.undo.past.len(), past);
            assert_eq!(e.undo.future.len(), future);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn keyboard_insert_table_from_an_open_inline_formula_is_undoable() {
        let source = "$x$\n";
        let path = TextPath::top(0);
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            let saved = crate::settings::current();
            let mut settings = saved.clone();
            settings.formula_edit = crate::settings::FormulaEditMode::Inline;
            crate::settings::set(settings);
            e.click(Caret { path: path.clone(), at: 0 }, false, 1, Some(0), w, cx);
            e.release(w, cx);
            crate::settings::set(saved);
            assert_eq!(e.doc.flat(&path).unwrap().text, "$x$");
            assert!(e.snapshot().inline_source.is_some());
        }));
        vcx.run_until_parked();
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.open_ctx_menu_at_caret(w, cx);
            let menu = e.ctx_menu.as_ref().expect("the keyboard menu opens");
            assert_eq!(menu.table_spot, Some(crate::tablemenu::TableSpot::After(path.clone())));
            let past = e.undo.past.len();
            let shape = crate::editor::toolbar::markdown::TableShape { columns: 2, rows: 2, header: true, row_header: false };

            e.insert_table_from_ctx(Some(shape), w, cx);

            assert!(e.doc.table_at(&TextPath::top(1)).is_some());
            assert!(e.doc.flat(&path).unwrap().sources().is_empty());
            assert_eq!(e.undo.past.len(), past + 1);
            let inserted = e.doc.save();
            e.undo(&crate::editor::Undo, w, cx);
            assert_eq!(e.doc.save(), source);
            e.redo(&crate::editor::Redo, w, cx);
            assert_eq!(e.doc.save(), inserted);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn toolbar_insert_table_reopens_the_split_suffix() {
        let source = "left/_right_\n";
        let caret = Caret { path: TextPath::top(0), at: "left/".len() };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.caret = caret;
            let past = e.undo.past.len();
            let shape = crate::editor::toolbar::markdown::TableShape { columns: 2, rows: 2, header: true, row_header: false };

            e.insert_shaped_table(shape, cx);

            let saved = e.doc.save();
            let reopened = marklore_core::Document::open(&saved);
            assert_eq!(reopened.blocks.len(), 3);
            assert!(reopened.table_at(&TextPath::top(1)).is_some());
            let suffix = TextPath::top(2);
            assert_eq!(reopened.node(&suffix), e.doc.node(&suffix));
            let right = reopened.flat(&suffix).unwrap();
            assert_eq!(right.text, "right");
            assert!(right.marks_at(1).em);
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), saved);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn table_paste_reopens_the_emphasized_suffix_and_keeps_undo_history() {
        let source = "left/_right_\n";
        let expected = "left/\n\n| New |\n| --- |\n\n_right_\n";
        let caret = Caret { path: TextPath::top(0), at: "left/".len() };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.caret = caret;
            let past = e.undo.past.len();

            e.paste_text_with_mode("| New |\n| --- |", true, cx);

            assert_eq!(e.doc.save(), expected);
            let reopened = marklore_core::Document::open(expected);
            let suffix = TextPath::top(2);
            assert_eq!(reopened.node(&suffix), e.doc.node(&suffix));
            let right = reopened.flat(&suffix).unwrap();
            assert_eq!(right.text, "right");
            assert!(right.marks_at(1).em);
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), expected);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn table_paste_reopens_the_suffix_even_when_it_also_appears_in_the_head() {
        let source = "left/_right_\n";
        let caret = Caret { path: TextPath::top(0), at: "left/".len() };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.caret = caret.clone();
            let head = e.doc.flat(&caret.path).unwrap();
            let past = e.undo.past.len();

            e.paste_text_with_mode("_right_\n\n| New |\n| --- |", true, cx);

            let saved = e.doc.save();
            let reopened = marklore_core::Document::open(&saved);
            assert_eq!(reopened.blocks.len(), 3);
            assert_eq!(reopened.flat(&caret.path), Some(head));
            assert_eq!(reopened.flat(&TextPath { cell: Some((0, 0)), ..TextPath::top(1) }).unwrap().text, "New");
            let suffix = TextPath::top(2);
            assert_eq!(reopened.node(&suffix), e.doc.node(&suffix));
            let right = reopened.flat(&suffix).unwrap();
            assert_eq!(right.text, "right");
            assert!(right.marks_at(1).em);
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), saved);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn table_paste_reopens_a_multiline_suffix_inside_its_quote() {
        let source = "left/right\ncontinued";
        let clip = "| New |\n| --- |\n\n> Note-";
        let expected = "left/\n\n| New |\n| --- |\n\n> Note-right\n> continued";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.caret = Caret { path: TextPath::top(0), at: "left/".len() };
            let past = e.undo.past.len();

            e.paste_text_with_mode(clip, true, cx);

            let saved = e.doc.save();
            assert_eq!(saved, expected);
            let reopened = marklore_core::Document::open(&saved);
            let quote = TextPath { steps: vec![marklore_core::edit::Step::Quote(0)], ..TextPath::top(2) };
            assert_eq!(reopened.node(&quote), e.doc.node(&quote));
            assert_eq!(reopened.flat(&quote).unwrap().text, "Note-right\ncontinued");
            assert_eq!(reopened.table_at(&TextPath::top(1)).unwrap().rows[0][0].text, "New");
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), saved);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn table_paste_extends_bold_text_before_the_split() {
        let source = "**Alpha**/Beta";
        let clip = "**X**\n\n| New |\n| --- |";
        let expected = "**AlphaX**\n\n| New |\n| --- |\n\n/Beta";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            let head = TextPath::top(0);
            e.caret = Caret { path: head.clone(), at: "Alpha".len() };
            let past = e.undo.past.len();

            e.paste_text_with_mode(clip, true, cx);

            let saved = e.doc.save();
            assert_eq!(saved, expected);
            let reopened = marklore_core::Document::open(&saved);
            assert_eq!(reopened.node(&head), e.doc.node(&head));
            assert_eq!(reopened.table_at(&TextPath::top(1)).unwrap().rows[0][0].text, "New");
            assert_eq!(reopened.flat(&TextPath::top(2)).unwrap().text, "/Beta");
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), expected);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_keyboard_menu_places_the_table_at_the_selection_start() {
        use marklore_core::edit::Step;

        let start = TextPath::top(0);
        let quote = TextPath { steps: vec![Step::Quote(0)], ..TextPath::top(1) };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, "First paragraph.\n\n> Quoted one.\n");
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.anchor = Some(Caret { path: start.clone(), at: 2 });
            e.caret = Caret { path: quote.clone(), at: 6 };
            cx.notify();
        }));
        vcx.run_until_parked();
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu_at_caret(w, cx)));
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let menu = e.ctx_menu.as_ref().expect("the keyboard menu opens");
            assert_eq!(menu.table_spot, Some(crate::tablemenu::TableSpot::After(start.clone())));
            assert_eq!(e.sel().map(|(a, b)| (a.path, b.path)), Some((start, quote)));
        });
        let shape = crate::editor::toolbar::markdown::TableShape { columns: 2, rows: 2, header: true, row_header: false };
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.insert_table_from_ctx(Some(shape), w, cx)));
        vcx.update(|_, cx| {
            let doc = &ed.read(cx).doc;
            assert!(doc.table_cells(&TextPath::top(1)).is_some());
            assert!(matches!(doc.node(&TextPath::top(2)), Some(marklore_core::Block::Quote(_))));
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn preflight_table_paste_leaves_commit_to_shared_paste_path() {
        let source = "left/_right_\n";
        let caret = Caret { path: TextPath::top(0), at: "left/".len() };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.caret = caret.clone();
            let past = e.undo.past.len();
            let revision = e.doc_rev;
            assert!(matches!(
                e.preflight_table_paste("| New |\n| --- |", cx),
                crate::tablemenu::TablePastePreflight::Prepared(_)
            ));
            assert_eq!(e.doc.save(), source);
            assert_eq!(e.caret, caret);
            assert_eq!(e.doc_rev, revision);
            assert_eq!(e.undo.past.len(), past);
        }));

        let cell_source = "| AlphaBeta | Next [](agenda.md) item |\n| --- | --- |";
        let (ed, vcx) = shot_editor(&mut cx, cell_source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.caret = Caret { path: TextPath { cell: Some((0, 0)), ..TextPath::top(0) }, at: "Alpha".len() };
            let past = e.undo.past.len();
            assert!(e.paste_cells_with("| New |\n| --- |\n\nNote", true, None, cx));
            let saved = e.doc.save();
            assert!(saved.contains("\n\n|   | Next [](agenda.md) item |\n"), "{saved:?}");
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), cell_source);
        }));

        let quote_source = "> Quoted\n";
        let (ed, vcx) = shot_editor(&mut cx, quote_source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.set_node_sel(Some(TextPath::top(0)));
            let past = e.undo.past.len();
            e.paste_text_with_mode("| New |\n| --- |", true, cx);
            assert!(e.doc.table_at(&TextPath::top(0)).is_some());
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), quote_source);

            e.set_node_sel(None);
            e.quote_gap = Some((0, true));
            e.paste_text_with_mode("| New |\n| --- |", true, cx);
            assert!(e.doc.table_at(&TextPath::top(1)).is_some());
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), quote_source);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn table_paste_over_selection_in_duplicate_paragraph_round_trips() {
        let clip = "| New |\n| --- |";

        let mid_source = "left/mid/right\n\nleft/mid/right\n";
        let mid_expected = "left/\n\n| New |\n| --- |\n\nright\n\nleft/mid/right\n";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, mid_source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.anchor = Some(Caret { path: TextPath::top(0), at: "left/".len() });
            e.caret = Caret { path: TextPath::top(0), at: "left/mid/".len() };
            let past = e.undo.past.len();

            e.paste_text_with_mode(clip, true, cx);

            let saved = e.doc.save();
            assert!(e.img_insert.toast.is_none());
            assert_eq!(saved, mid_expected);
            assert_eq!(e.doc.table_at(&TextPath::top(1)).unwrap().rows[0][0].text, "New");
            assert_eq!(e.doc.flat(&TextPath::top(0)).unwrap().text, "left/");
            assert_eq!(e.doc.flat(&TextPath::top(2)).unwrap().text, "right");
            assert_eq!(e.doc.flat(&TextPath::top(3)).unwrap().text, "left/mid/right");
            assert_eq!(e.caret, Caret { path: TextPath::top(2), at: 0 });
            assert_eq!(marklore_core::Document::open(&saved).save(), saved);
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), mid_source);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), saved);
        }));

        let prefix_source = "left/_right_\n\nleft/_right_\n";
        let prefix_expected = "| New |\n| --- |\n\n_right_\n\nleft/_right_\n";
        let (ed, vcx) = shot_editor(&mut cx, prefix_source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.anchor = Some(Caret { path: TextPath::top(0), at: 0 });
            e.caret = Caret { path: TextPath::top(0), at: "left/".len() };
            let past = e.undo.past.len();

            e.paste_text_with_mode(clip, true, cx);

            let saved = e.doc.save();
            assert!(e.img_insert.toast.is_none());
            assert_eq!(saved, prefix_expected);
            assert_eq!(e.doc.table_at(&TextPath::top(0)).unwrap().rows[0][0].text, "New");
            assert_eq!(e.doc.flat(&TextPath::top(1)).unwrap().text, "right");
            assert_eq!(e.doc.flat(&TextPath::top(2)).unwrap().text, "left/right");
            assert_eq!(e.caret, Caret { path: TextPath::top(1), at: 0 });
            assert_eq!(marklore_core::Document::open(&saved).save(), saved);
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), prefix_source);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), saved);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn table_paste_into_paragraph_matches_document_paste() {
        let source = "left/_right_\n\nAfter.\n";
        let clip = "| New |\n| --- |\n| 1 |";
        let caret = Caret { path: TextPath::top(0), at: "left/".len() };

        let mut expected_doc = marklore_core::Document::open(source);
        let expected_caret = expected_doc.paste(&caret, clip);
        let expected_saved = expected_doc.save();

        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|window, cx| ed.update(cx, |e, cx| {
            e.caret = caret.clone();
            let past = e.undo.past.len();

            e.paste_text_with_mode(clip, true, cx);

            assert_eq!(e.doc.save(), expected_saved);
            assert_eq!(e.caret, expected_caret);
            assert_eq!(e.doc.blocks.len(), expected_doc.blocks.len());
            for (got, want) in e.doc.blocks.iter().zip(&expected_doc.blocks) {
                assert_eq!(got.block, want.block);
                assert_eq!(got.origin, want.origin);
            }
            assert_eq!(e.undo.past.len(), past + 1);
            e.undo(&crate::editor::Undo, window, cx);
            assert_eq!(e.doc.save(), source);
            e.redo(&crate::editor::Redo, window, cx);
            assert_eq!(e.doc.save(), expected_saved);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn stale_prepared_table_paste_is_ignored_after_doc_rev_change() {
        let source = "left/_right_\n";
        let caret = Caret { path: TextPath::top(0), at: "left/".len() };
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(&mut cx, source);
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.caret = caret.clone();
            let crate::tablemenu::TablePastePreflight::Prepared(prepared) =
                e.preflight_table_paste("| New |\n| --- |", cx)
            else {
                panic!("expected prepared table paste");
            };

            e.paste_text_with_mode("X", false, cx);
            let edited = e.doc.save();
            let after_caret = e.caret.clone();

            let mut slot = Some(prepared);
            assert!(!e.commit_prepared_table_paste(&mut slot));
            assert!(slot.is_none());
            assert_eq!(e.doc.save(), edited);
            assert_eq!(e.caret, after_caret);
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_right_click_on_code_padding_targets_the_code_block_in_a_quote() {
        use marklore_core::edit::Step;

        let quote = |i| TextPath { steps: vec![Step::Quote(i)], ..TextPath::top(1) };
        let (quote_intro, quote_code, quote_after) = (quote(0), quote(1), quote(2));
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = shot_editor(
            &mut cx,
            "First paragraph.\n\n> Quoted intro.\n>\n> ```rust\n> let x = 1;\n> ```\n",
        );

        let (pad_pos, text_pos) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.caret.path, TextPath::top(0));
            let (code_text_bounds, _) = e.painted.get(&quote_code).expect("the code block text is painted");
            let (_, clip) = e
                .code_clips_sink()
                .borrow()
                .get(&quote_code)
                .copied()
                .expect("the code block body is recorded");
            let body_bounds = clip.bounds();
            let pad_pos = point((body_bounds.left() + code_text_bounds.left()) / 2.0, code_text_bounds.center().y);
            assert!(body_bounds.contains(&pad_pos), "pad_pos should sit inside the code body");
            assert!(!code_text_bounds.contains(&pad_pos), "pad_pos should sit outside the code text");
            assert!(
                e.painted_for(pad_pos).find(|(_, (b, _))| b.contains(&pad_pos)).is_none(),
                "plain text hit-test must miss the padding"
            );
            assert_eq!(e.code_body_at(pad_pos), Some(quote_code.clone()));

            let (intro_bounds, intro_lay) = e.painted.get(&quote_intro).expect("the quote intro is painted");
            let r = intro_lay.caret_rect(2, false);
            let text_pos = intro_bounds.origin + r.origin + point(px(1.0), r.size.height / 2.0);
            (pad_pos, text_pos)
        });

        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu(pad_pos, w, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let m = e.ctx_menu.as_ref().expect("the menu opens on code padding");
            assert_eq!(m.table_spot, Some(crate::tablemenu::TableSpot::After(quote_code.clone())));
            assert_eq!(e.caret.path, quote_code);
        });

        // A right-click on plain text still resolves as before.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu(text_pos, w, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            let m = e.ctx_menu.as_ref().expect("the menu opens on plain text");
            assert_eq!(m.table_spot, Some(crate::tablemenu::TableSpot::After(quote_intro.clone())));
            assert_eq!(e.caret.path, quote_intro);
        });

        // Right-clicking the code padding while the caret is elsewhere in the quote
        // places the inserted table after the code block, not after the caret's paragraph.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu(pad_pos, w, cx)));
        vcx.run_until_parked();
        let shape = crate::editor::toolbar::markdown::TableShape {
            columns: 2,
            rows: 2,
            header: true,
            row_header: false,
        };
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.insert_table_from_ctx(Some(shape), w, cx)));
        vcx.update(|_, cx| {
            let doc = &ed.read(cx).doc;
            assert_eq!(doc.blocks.len(), 2, "nothing goes at the top level");
            assert_eq!(doc.flat(&quote_intro).map(|f| f.text).as_deref(), Some("Quoted intro."));
            assert!(doc.is_code(&quote_code), "code block stays at quote(1)");
            assert!(doc.table_cells(&quote_after).is_some(), "table goes right after the code block");
        });
    }
}
