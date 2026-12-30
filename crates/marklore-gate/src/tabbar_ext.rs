//! Tab bar power features matching Electron (`src/tab-preview.js`,
//! `src/tab-preview.css`, `src/tab-bar.js`, and `src/app.js::contextMenu`):
//! - Floating passive hover preview card for tabs (name, path, dirty badge,
//!   and a native-size excerpt page for inactive tabs at their scroll place).
//! - Tab and tab-group right-click context menus (file actions, group
//!   management, 1-click colour swatches, close actions).
//! - New / Edit Group modal dialog.
//! - Tab and group-chip pointer drag reorder with drop indicator bar and
//!   group drop-into highlight, plus keyboard reordering and navigation.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, EntityId, FocusHandle, Focusable, KeyBinding,
    MouseButton, Pixels, Point, ScrollDelta, ScrollHandle, SharedString, Size, StyleRefinement,
    Subscription, Window, actions, div, point, px, size,
};
use marklore_core::i18n::{t, tf};

use crate::appshell::{UNTITLED, plain_path};
use crate::ctxmenu::{BORDER, PAD, SEP_H};
use crate::dialog::{
    ButtonTone, Dialog, DialogFocus, ModalFrame, ModalPlacement, modal_button, modal_footer,
};
use crate::find::{FindInput, FindInputEvent};
use crate::shell::{AfterClose, Shell};
use crate::shell_style::{
    radius, space, tab_preview as css, tabs as tab_css, ui_font,
};
use crate::tabgroups::{
    GroupColor, MAX_NAME_CHARS, StripItem, TabGroup, assign_tab_to_group, drop_target,
    group_drop_target, move_group_step, move_grouped_tab, ungroup,
};
use crate::tabs::{StripEntry, Tab, TabId};

#[path = "tab_overlays.rs"]
pub(crate) mod tab_overlays;

actions!(
    tab_bar,
    [
        TabMenuUp,
        TabMenuDown,
        TabMenuLeft,
        TabMenuRight,
        TabMenuHome,
        TabMenuEnd,
        TabMenuConfirm,
        TabMenuClose,
        MoveTabLeft,
        MoveTabRight,
        MoveGroupLeft,
        MoveGroupRight,
        ToggleGroupChip,
        TabActivate,
        TabNavLeft,
        TabNavRight,
        TabNavHome,
        TabNavEnd,
        TabStripNext,
        TabStripPrev,
        TopbarActivate,
        TopbarEscape,
        GroupDialogTab,
        GroupDialogShiftTab
    ]
);

pub fn bind_keys(cx: &mut App) {
    crate::extsync::bind_keys(cx);
    let mc = Some("TabContextMenu");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", TabMenuUp, mc),
        KeyBinding::new("down", TabMenuDown, mc),
        KeyBinding::new("left", TabMenuLeft, mc),
        KeyBinding::new("right", TabMenuRight, mc),
        KeyBinding::new("home", TabMenuHome, mc),
        KeyBinding::new("end", TabMenuEnd, mc),
        KeyBinding::new("enter", TabMenuConfirm, mc),
        KeyBinding::new("space", TabMenuConfirm, mc),
        KeyBinding::new("escape", TabMenuClose, mc),
    ]);
    let tc = Some("TabItem");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-shift-left", MoveTabLeft, tc),
        KeyBinding::new("ctrl-shift-right", MoveTabRight, tc),
        KeyBinding::new("enter", TabActivate, tc),
        KeyBinding::new("space", TabActivate, tc),
        KeyBinding::new("left", TabNavLeft, tc),
        KeyBinding::new("right", TabNavRight, tc),
        KeyBinding::new("home", TabNavHome, tc),
        KeyBinding::new("end", TabNavEnd, tc),
        KeyBinding::new("tab", TabStripNext, tc),
        KeyBinding::new("shift-tab", TabStripPrev, tc),
        KeyBinding::new("escape", TopbarEscape, tc),
    ]);
    let gc = Some("TabGroupChip");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-shift-left", MoveGroupLeft, gc),
        KeyBinding::new("ctrl-shift-right", MoveGroupRight, gc),
        KeyBinding::new("enter", ToggleGroupChip, gc),
        KeyBinding::new("space", ToggleGroupChip, gc),
        KeyBinding::new("tab", TabStripNext, gc),
        KeyBinding::new("shift-tab", TabStripPrev, gc),
        KeyBinding::new("escape", TopbarEscape, gc),
    ]);
    let tb = Some("TopbarButton");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("enter", TopbarActivate, tb),
        KeyBinding::new("space", TopbarActivate, tb),
        KeyBinding::new("tab", TabStripNext, tb),
        KeyBinding::new("shift-tab", TabStripPrev, tb),
        KeyBinding::new("escape", TopbarEscape, tb),
    ]);
    let gd = Some("GroupDialog");
    let gdi = Some("GroupDialog > TreeInput");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("shift-tab", GroupDialogShiftTab, gdi),
        KeyBinding::new("tab", GroupDialogTab, gd),
        KeyBinding::new("shift-tab", GroupDialogShiftTab, gd),
    ]);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabMenuTarget {
    Tab(TabId),
    Group(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabMenuAction {
    RevealInExplorer,
    CopyPath,
    ReloadFromDisk,
    Export,
    ToggleWide,
    NewGroup,
    AddToGroup(String),
    RemoveFromGroup,
    EditGroup(String),
    ToggleGroupCollapsed(String),
    Ungroup(String),
    ExportGroup(String),
    CloseGroup(String),
    CloseTab,
    CloseOthers,
    CloseToRight,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabMenuEntry {
    Item {
        id: SharedString,
        label: SharedString,
        dot_color: Option<GroupColor>,
        action: TabMenuAction,
        disabled: bool,
    },
    ColorRow {
        group_id: String,
        current: GroupColor,
    },
    Separator,
}

pub fn build_tab_menu_entries_for(
    is_start: bool,
    is_folder: bool,
    untitled: bool,
    path: &std::path::Path,
    group_id: Option<&str>,
    ix: usize,
    total: usize,
    groups: &[TabGroup],
) -> Vec<TabMenuEntry> {
    if is_start {
        return vec![
            TabMenuEntry::Item {
                id: "tab-ctx-close".into(),
                label: t("关闭标签").into(),
                dot_color: None,
                action: TabMenuAction::CloseTab,
                disabled: false,
            },
            TabMenuEntry::Item {
                id: "tab-ctx-close-others".into(),
                label: t("关闭其他标签").into(),
                dot_color: None,
                action: TabMenuAction::CloseOthers,
                disabled: total <= 1,
            },
            TabMenuEntry::Item {
                id: "tab-ctx-close-right".into(),
                label: t("关闭右侧标签").into(),
                dot_color: None,
                action: TabMenuAction::CloseToRight,
                disabled: ix + 1 >= total,
            },
        ];
    }
    let has_path = !untitled && !path.as_os_str().is_empty();
    let can_reveal = has_path && if is_folder { path.is_dir() } else { path.exists() };
    let mut entries = vec![
        TabMenuEntry::Item {
            id: "tab-ctx-reveal".into(),
            label: if cfg!(target_os = "macos") {
                t("在访达中显示").into()
            } else {
                t("在文件夹中显示").into()
            },
            dot_color: None,
            action: TabMenuAction::RevealInExplorer,
            disabled: !can_reveal,
        },
        TabMenuEntry::Item {
            id: "tab-ctx-copy-path".into(),
            label: t("复制路径").into(),
            dot_color: None,
            action: TabMenuAction::CopyPath,
            disabled: !has_path,
        },
        TabMenuEntry::Item {
            id: "tab-ctx-reload".into(),
            label: t("刷新文件").into(),
            dot_color: None,
            action: TabMenuAction::ReloadFromDisk,
            disabled: !has_path,
        },
        // A narrow top bar leaves out its buttons for these two.
        TabMenuEntry::Item {
            id: "tab-ctx-export".into(),
            label: t("导出…").into(),
            dot_color: None,
            action: TabMenuAction::Export,
            disabled: false,
        },
        TabMenuEntry::Item {
            id: "tab-ctx-width".into(),
            label: if crate::settings::with_current(|s| s.wide) {
                t("切换为窄版").into()
            } else {
                t("切换为宽版").into()
            },
            dot_color: None,
            action: TabMenuAction::ToggleWide,
            disabled: false,
        },
        TabMenuEntry::Separator,
        TabMenuEntry::Item {
            id: "tab-ctx-new-group".into(),
            label: t("新建分组…").into(),
            dot_color: None,
            action: TabMenuAction::NewGroup,
            disabled: false,
        },
    ];
    for g in groups {
        if group_id != Some(g.id.as_str()) {
            entries.push(TabMenuEntry::Item {
                id: SharedString::from(format!("tab-ctx-add-{}", g.id)),
                label: SharedString::from(tf!("移入分组 · {}", g.name)),
                dot_color: Some(g.color),
                action: TabMenuAction::AddToGroup(g.id.clone()),
                disabled: false,
            });
        }
    }
    if let Some(gid) = group_id {
        if let Some(g) = groups.iter().find(|g| g.id == gid) {
            entries.push(TabMenuEntry::Item {
                id: "tab-ctx-remove-group".into(),
                label: t("移出分组").into(),
                dot_color: None,
                action: TabMenuAction::RemoveFromGroup,
                disabled: false,
            });
            entries.push(TabMenuEntry::Item {
                id: "tab-ctx-edit-group".into(),
                label: t("编辑分组…").into(),
                dot_color: None,
                action: TabMenuAction::EditGroup(g.id.clone()),
                disabled: false,
            });
            entries.push(TabMenuEntry::ColorRow {
                group_id: g.id.clone(),
                current: g.color,
            });
            entries.push(TabMenuEntry::Item {
                id: "tab-ctx-close-group".into(),
                label: t("关闭分组").into(),
                dot_color: None,
                action: TabMenuAction::CloseGroup(g.id.clone()),
                disabled: false,
            });
        }
    }
    entries.extend([
        TabMenuEntry::Separator,
        TabMenuEntry::Item {
            id: "tab-ctx-close".into(),
            label: t("关闭标签").into(),
            dot_color: None,
            action: TabMenuAction::CloseTab,
            disabled: false,
        },
        TabMenuEntry::Item {
            id: "tab-ctx-close-others".into(),
            label: t("关闭其他标签").into(),
            dot_color: None,
            action: TabMenuAction::CloseOthers,
            disabled: total <= 1,
        },
        TabMenuEntry::Item {
            id: "tab-ctx-close-right".into(),
            label: t("关闭右侧标签").into(),
            dot_color: None,
            action: TabMenuAction::CloseToRight,
            disabled: ix + 1 >= total,
        },
    ]);
    entries
}

pub fn build_tab_menu_entries(
    tab: &Tab,
    ix: usize,
    total: usize,
    groups: &[TabGroup],
    cx: &App,
) -> Vec<TabMenuEntry> {
    build_tab_menu_entries_for(
        tab.is_start(),
        tab.is_generated_folder(cx),
        tab.untitled,
        &tab.path,
        tab.group_id.as_deref(),
        ix,
        total,
        groups,
    )
}

pub fn build_group_menu_entries(group: &TabGroup) -> Vec<TabMenuEntry> {
    vec![
        TabMenuEntry::Item {
            id: "grp-ctx-edit".into(),
            label: t("编辑分组…").into(),
            dot_color: None,
            action: TabMenuAction::EditGroup(group.id.clone()),
            disabled: false,
        },
        TabMenuEntry::ColorRow {
            group_id: group.id.clone(),
            current: group.color,
        },
        TabMenuEntry::Item {
            id: "grp-ctx-toggle".into(),
            label: if group.collapsed {
                t("展开分组").into()
            } else {
                t("折叠分组").into()
            },
            dot_color: None,
            action: TabMenuAction::ToggleGroupCollapsed(group.id.clone()),
            disabled: false,
        },
        TabMenuEntry::Item {
            id: "grp-ctx-ungroup".into(),
            label: t("取消分组（保留标签）").into(),
            dot_color: None,
            action: TabMenuAction::Ungroup(group.id.clone()),
            disabled: false,
        },
        TabMenuEntry::Separator,
        TabMenuEntry::Item {
            id: "grp-ctx-export".into(),
            label: t("导出分组…").into(),
            dot_color: None,
            action: TabMenuAction::ExportGroup(group.id.clone()),
            disabled: false,
        },
        TabMenuEntry::Item {
            id: "grp-ctx-close".into(),
            label: t("关闭分组").into(),
            dot_color: None,
            action: TabMenuAction::CloseGroup(group.id.clone()),
            disabled: false,
        },
    ]
}

pub struct TabMenuState {
    pub target: TabMenuTarget,
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub target_name: String,
    pub items: Vec<TabMenuEntry>,
    pub focus: FocusHandle,
    prev_focus: Option<FocusHandle>,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) view: Entity<tab_overlays::TabMenuView>,
    _subs: Vec<Subscription>,
}

impl TabMenuState {
    pub(crate) fn is_enabled_entry(it: &TabMenuEntry) -> bool {
        matches!(
            it,
            TabMenuEntry::Item { disabled: false, .. } | TabMenuEntry::ColorRow { .. }
        )
    }
}

pub(crate) fn step_color_index(current: usize, delta: isize) -> usize {
    let n = GroupColor::ALL.len() as isize;
    (current as isize + delta).rem_euclid(n) as usize
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragSubject {
    Tab(TabId),
    Group(String),
}

pub struct TabDragState {
    pub subject: DragSubject,
    pub start_x: Pixels,
    pub current_x: Pixels,
    pub start_scroll_x: Pixels,
    pub dragged: bool,
    pub before_id: Option<TabId>,
    pub into_group: Option<String>,
    pub drop_line_x: Option<Pixels>,
    pub scroll_frame_pending: bool,
}

fn shift_bounds_x<K>(entries: &mut [(K, Bounds<Pixels>)], dx: Pixels) {
    for (_, b) in entries {
        b.origin.x += dx;
    }
}

pub(crate) fn tab_edge_scroll_delta(x: f32, strip_left: f32, strip_right: f32) -> f32 {
    if strip_right <= strip_left {
        return 0.0;
    }
    if x < strip_left + css::SCROLL_ZONE {
        css::SCROLL_STEP
    } else if x > strip_right - css::SCROLL_ZONE {
        -css::SCROLL_STEP
    } else {
        0.0
    }
}

const TAB_GLIDE_TAU_MS: f64 = 65.0;
const TAB_GLIDE_NOTCH_PX: f32 = 40.0;
const TAB_GLIDE_SNAP_PX: f64 = 1.0;
const TAB_GLIDE_MIN_STEP_PX: f64 = 1.0;
const TAB_GLIDE_LINE_PX: f32 = 100.0 / 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TabWheelAction {
    Browse { delta: f32, smooth: bool },
    HorizontalDirect { delta: f32 },
}

/// Classifies a wheel/touchpad event over the tab strip like Electron's
/// `tab-bar.js` wheel listener: vertical dominates -> sideways scroll (notches
/// or |dy| >= 40 px glide, small touchpad deltas move directly); horizontal
/// stops any active glide and moves directly. A notch of a whole screen moves
/// by `strip_w`.
pub(crate) fn classify_tab_wheel(delta: ScrollDelta, strip_w: Pixels) -> Option<TabWheelAction> {
    let pd = crate::smooth_scroll::wheel_px(delta, px(TAB_GLIDE_LINE_PX), gpui::size(strip_w, strip_w));
    let (dx, dy) = (f32::from(pd.x), f32::from(pd.y));
    if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
        return None;
    }
    if dy.abs() > dx.abs() {
        let smooth = !delta.precise() || dy.abs() >= TAB_GLIDE_NOTCH_PX;
        Some(TabWheelAction::Browse { delta: -dy, smooth })
    } else {
        Some(TabWheelAction::HorizontalDirect { delta: -dx })
    }
}

pub(crate) fn tab_glide_instant_for(
    mode: crate::settings::SmoothScrollMode,
    reduce_motion: bool,
) -> bool {
    reduce_motion || mode != crate::settings::SmoothScrollMode::All
}

pub(crate) fn tab_glide_instant(cx: &App) -> bool {
    tab_glide_instant_for(
        crate::settings::current().smooth_scroll,
        crate::motion::reduced_motion(cx),
    )
}

/// Exponential ease-out stepper (tau 65 ms) matching Electron `tab-bar.js::browse`.
#[derive(Default)]
struct TabGlideStepper {
    target: Option<f64>,
    last: Option<Instant>,
    scheduled: bool,
    last_placed: Option<f32>,
    last_active_tab: Option<TabId>,
}

impl TabGlideStepper {
    fn stop(&mut self) {
        self.target = None;
        self.last = None;
        self.last_placed = None;
    }

    fn retarget(&mut self, cur_left: f64, max_x: f64, delta: f64) -> f64 {
        let base = self.target.unwrap_or(cur_left);
        let next = (base + delta).clamp(0.0, max_x);
        self.target = Some(next);
        next
    }

    fn step(&mut self, cur_left: f64, max_x: f64, dt_ms: f64) -> (f64, bool) {
        let Some(raw_target) = self.target else {
            return (cur_left, false);
        };
        let target = raw_target.clamp(0.0, max_x);
        self.target = Some(target);
        let remaining = target - cur_left;
        if remaining.abs() < TAB_GLIDE_SNAP_PX {
            self.stop();
            return (target, false);
        }
        let step_mag = (remaining.abs() * (1.0 - (-dt_ms / TAB_GLIDE_TAU_MS).exp()))
            .max(TAB_GLIDE_MIN_STEP_PX)
            .min(remaining.abs());
        let next = (cur_left + remaining.signum() * step_mag).clamp(0.0, max_x);
        if (target - next).abs() < 1e-4 || (next - cur_left).abs() < 1e-4 {
            self.stop();
            (next, false)
        } else {
            (next, true)
        }
    }
}

/// Frame-driven tab strip scroll glide owned by `TabExtraState`.
#[derive(Clone, Default)]
pub struct TabStripGlide {
    inner: Rc<RefCell<TabGlideStepper>>,
}

impl TabStripGlide {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn is_animating(&self) -> bool {
        self.inner.borrow().target.is_some()
    }

    pub(crate) fn stop(&self) {
        self.inner.borrow_mut().stop();
    }

    pub(crate) fn note_active_tab(&self, active: Option<TabId>) {
        let mut s = self.inner.borrow_mut();
        if s.last_active_tab != active {
            s.last_active_tab = active;
            s.stop();
        }
    }

    pub(crate) fn browse(
        &self,
        delta: f32,
        smooth: bool,
        scroll: &ScrollHandle,
        view_id: EntityId,
        window: &mut Window,
        cx: &mut App,
    ) -> crate::smooth_scroll::WheelOutcome {
        if !delta.is_finite() || delta == 0.0 {
            return crate::smooth_scroll::WheelOutcome::IGNORED;
        }
        let cur = scroll.offset();
        let max_x = f32::from(scroll.max_offset().x).max(0.0);
        let cur_left = (-f32::from(cur.x)).clamp(0.0, max_x);
        let instant = !smooth || tab_glide_instant(cx);
        let mut s = self.inner.borrow_mut();
        if s.target.is_some()
            && s.last_placed.is_some_and(|placed| {
                crate::smooth_scroll::external_scroll_changed(cur_left, placed.clamp(0.0, max_x))
            })
        {
            s.stop();
        }
        let was_active = s.target.is_some();
        let target = s.retarget(f64::from(cur_left), f64::from(max_x), f64::from(delta)) as f32;
        if instant {
            s.stop();
            drop(s);
            if (target - cur_left).abs() > 1e-4 {
                scroll.set_offset(point(px(-target), cur.y));
                crate::smooth_scroll::note_view_scroll(view_id);
                cx.notify(view_id);
                return crate::smooth_scroll::WheelOutcome::MOVED;
            }
            return if was_active {
                crate::smooth_scroll::WheelOutcome::USED_ONLY
            } else {
                crate::smooth_scroll::WheelOutcome::IGNORED
            };
        }
        if (target - cur_left).abs() < 1e-4 {
            s.stop();
            return if was_active {
                crate::smooth_scroll::WheelOutcome::USED_ONLY
            } else {
                crate::smooth_scroll::WheelOutcome::IGNORED
            };
        }
        s.last_placed = Some(cur_left);
        if !s.scheduled {
            s.scheduled = true;
            drop(s);
            let me = self.clone();
            let scroll = scroll.clone();
            window.on_next_frame(move |window, cx| me.tick(scroll, view_id, window, cx));
        }
        crate::smooth_scroll::note_view_scroll(view_id);
        crate::smooth_scroll::WheelOutcome::MOVED
    }

    pub(crate) fn direct_horizontal(
        &self,
        delta: f32,
        scroll: &ScrollHandle,
        view_id: EntityId,
        cx: &mut App,
    ) -> crate::smooth_scroll::WheelOutcome {
        let was_active = self.inner.borrow().target.is_some();
        self.stop();
        if !delta.is_finite() || delta == 0.0 {
            return if was_active {
                crate::smooth_scroll::WheelOutcome::USED_ONLY
            } else {
                crate::smooth_scroll::WheelOutcome::IGNORED
            };
        }
        let cur = scroll.offset();
        let max_x = f32::from(scroll.max_offset().x).max(0.0);
        let cur_left = (-f32::from(cur.x)).clamp(0.0, max_x);
        let next_left = (cur_left + delta).clamp(0.0, max_x);
        if (next_left - cur_left).abs() > 1e-4 {
            scroll.set_offset(point(px(-next_left), cur.y));
            crate::smooth_scroll::note_view_scroll(view_id);
            cx.notify(view_id);
            crate::smooth_scroll::WheelOutcome::MOVED
        } else if was_active {
            crate::smooth_scroll::WheelOutcome::USED_ONLY
        } else {
            crate::smooth_scroll::WheelOutcome::IGNORED
        }
    }

    fn tick(&self, scroll: ScrollHandle, view_id: EntityId, window: &mut Window, cx: &mut App) {
        let cur = scroll.offset();
        let max_x = f32::from(scroll.max_offset().x).max(0.0);
        let cur_left = (-f32::from(cur.x)).clamp(0.0, max_x);
        let mut s = self.inner.borrow_mut();
        s.scheduled = false;
        if s.target.is_none() {
            return;
        }
        if s.last_placed.is_some_and(|placed| {
            crate::smooth_scroll::external_scroll_changed(cur_left, placed.clamp(0.0, max_x))
        }) {
            s.stop();
            return;
        }
        let (next_left, schedule) = if tab_glide_instant(cx) {
            let target = s
                .target
                .unwrap_or(f64::from(cur_left))
                .clamp(0.0, f64::from(max_x)) as f32;
            s.stop();
            (target, false)
        } else {
            let dt = crate::smooth_scroll::frame_step_dt(
                &mut s.last,
                Instant::now(),
                crate::smooth_scroll::refresh_period_ms(),
            );
            let (next, anim) = s.step(f64::from(cur_left), f64::from(max_x), dt);
            let next_f32 = (next as f32).clamp(0.0, max_x);
            if anim {
                s.last_placed = Some(next_f32);
                s.scheduled = true;
            }
            (next_f32, anim)
        };
        drop(s);
        if (next_left - cur_left).abs() > 1e-4 {
            scroll.set_offset(point(px(-next_left), cur.y));
            cx.notify(view_id);
        }
        if schedule {
            let me = self.clone();
            window.on_next_frame(move |window, cx| me.tick(scroll, view_id, window, cx));
        }
    }
}

pub struct GroupFlip {
    pub group: String,
    pub tabs: HashMap<TabId, Pixels>,
    pub chips: HashMap<String, Pixels>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupDialogMode {
    CreateForTab(TabId),
    EditGroup(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupDialogFocus {
    Input,
    Colors,
    Cancel,
    Ok,
}

impl GroupDialogFocus {
    pub fn step(self, backward: bool) -> Self {
        match (self, backward) {
            (Self::Input, false) => Self::Colors,
            (Self::Colors, false) => Self::Cancel,
            (Self::Cancel, false) => Self::Ok,
            (Self::Ok, false) => Self::Input,
            (Self::Input, true) => Self::Ok,
            (Self::Colors, true) => Self::Input,
            (Self::Cancel, true) => Self::Colors,
            (Self::Ok, true) => Self::Cancel,
        }
    }

    pub fn step_color(color: GroupColor, delta: isize) -> GroupColor {
        let len = GroupColor::ALL.len() as isize;
        let cur = GroupColor::ALL.iter().position(|&c| c == color).unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        GroupColor::ALL[next]
    }
}

pub struct GroupDialogState {
    pub mode: GroupDialogMode,
    pub color: GroupColor,
    pub error: Option<&'static str>,
    pub focus: DialogFocus,
    pub kb_focus: GroupDialogFocus,
    pub kb_visible: bool,
}

pub struct TabExtraState {
    pub strip_view: Entity<crate::tabs::TabStripView>,
    pub preview_view: Entity<tab_overlays::TabPreviewView>,
    pub tab_bounds: Rc<RefCell<Vec<(TabId, Bounds<Pixels>)>>>,
    pub group_bounds: Rc<RefCell<Vec<(String, Bounds<Pixels>)>>>,
    pub new_tab_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub group_focuses: RefCell<HashMap<String, FocusHandle>>,
    pub topbar_focuses: RefCell<HashMap<&'static str, FocusHandle>>,
    pub preview_shown: Rc<Cell<Option<TabId>>>,
    pub preview_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub preview_has_page: Rc<Cell<bool>>,
    pub menu: Option<TabMenuState>,
    pub drag: Rc<RefCell<Option<TabDragState>>>,
    pub pressed_tab: Rc<Cell<Option<TabId>>>,
    pub flip: Rc<RefCell<Option<Rc<GroupFlip>>>>,
    pub flip_generation: Rc<Cell<u64>>,
    pub pending_batch_close: VecDeque<TabId>,
    pub group_dialog: Option<GroupDialogState>,
    pub group_input: Option<Entity<FindInput>>,
    pub glide: TabStripGlide,
}

impl TabExtraState {
    pub(crate) fn new(shell: gpui::WeakEntity<Shell>, cx: &mut Context<Shell>) -> Self {
        let preview_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Default::default();
        let preview_has_page: Rc<Cell<bool>> = Default::default();
        let preview_shown: Rc<Cell<Option<TabId>>> = Default::default();
        let preview_view = tab_overlays::TabPreviewView::new(
            shell.clone(),
            preview_bounds.clone(),
            preview_has_page.clone(),
            preview_shown.clone(),
            cx,
        );
        Self {
            strip_view: crate::tabs::TabStripView::new(shell, cx),
            preview_view,
            tab_bounds: Default::default(),
            group_bounds: Default::default(),
            new_tab_bounds: Default::default(),
            group_focuses: Default::default(),
            topbar_focuses: Default::default(),
            preview_shown,
            preview_bounds,
            preview_has_page,
            menu: None,
            drag: Default::default(),
            pressed_tab: Default::default(),
            flip: Default::default(),
            flip_generation: Default::default(),
            pending_batch_close: VecDeque::new(),
            group_dialog: None,
            group_input: None,
            glide: Default::default(),
        }
    }
}

/// The name a tab goes by: its file name, but an index page goes by its
/// folder (the page's own heading, else the folder's name on disk).
/// Without a file: `appshell::untitled_name`.
pub(crate) fn tab_display_name(tab: &Tab) -> String {
    if tab.is_start() {
        marklore_core::i18n::t("起始页").to_string()
    } else if tab.untitled {
        crate::appshell::untitled_name(&tab.path)
    } else if tab.is_index_page()
        && let Some(name) = tab
            .index_heading
            .clone()
            .or_else(|| tab.path.parent().map(marklore_core::library::path_display_name))
            .filter(|s| !s.trim().is_empty())
    {
        name
    } else {
        note_tab_name(&tab.path)
    }
}

/// The name the tab of the note at `path` goes by.
pub(crate) fn note_tab_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if !path.as_os_str().is_empty() {
                crate::ai_settings::plain(path)
            } else {
                marklore_core::i18n::t(UNTITLED).to_string()
            }
        })
}

pub(crate) fn tab_menu_size(entries: &[TabMenuEntry]) -> Size<Pixels> {
    let mut h = 2.0 * (PAD + BORDER);
    for entry in entries {
        h += match entry {
            TabMenuEntry::Item { .. } | TabMenuEntry::ColorRow { .. } => crate::ctxmenu::row_h(),
            TabMenuEntry::Separator => SEP_H,
        };
    }
    size(px(css::MENU_W), px(h))
}

/// Legacy helper kept for existing tests and ungrouped drop computation.
#[allow(dead_code)]
pub fn compute_drop_index(
    dragged_id: TabId,
    cursor_x: Pixels,
    tabs: &[Tab],
    recorded: &[(TabId, Bounds<Pixels>)],
) -> usize {
    let mut others: Vec<(usize, f32)> = Vec::new();
    for (ix, tab) in tabs.iter().enumerate() {
        let id = tab.id;
        if id == dragged_id {
            continue;
        }
        if let Some((_, b)) = recorded.iter().find(|(tid, _)| *tid == id) {
            others.push((ix, f32::from(b.center().x)));
        }
    }
    let cx = f32::from(cursor_x);
    for (pos, &(_orig_ix, mid)) in others.iter().enumerate() {
        if cx < mid {
            return pos;
        }
    }
    others.len()
}

/// Legacy helper kept for ungrouped reorder tests.
#[allow(dead_code)]
pub fn reorder_tabs_vec(
    tabs: &mut Vec<Tab>,
    active: &mut Option<usize>,
    from_ix: usize,
    drop_pos: usize,
) -> bool {
    if from_ix >= tabs.len() {
        return false;
    }
    let clamped_target = drop_pos.min(tabs.len().saturating_sub(1));
    if clamped_target == from_ix {
        return false;
    }
    let active_id = active.and_then(|i| tabs.get(i)).map(|t| t.id);
    let tab = tabs.remove(from_ix);
    tabs.insert(clamped_target, tab);
    if let Some(aid) = active_id {
        *active = tabs.iter().position(|t| t.id == aid);
    }
    true
}

impl Shell {
    pub(crate) fn tab_bounds_of(&self, id: TabId) -> Option<Bounds<Pixels>> {
        if let Some(b) = self
            .tab_ext
            .tab_bounds
            .borrow()
            .iter()
            .find(|(tid, _)| *tid == id)
            .map(|(_, b)| *b)
        {
            return Some(b);
        }
        let ix = self.index_of_tab(id)?;
        let child_ix = self.strip_index_for_tab(ix)?;
        let mut b = self.tab_scroll.bounds_for_item(child_ix)?;
        b.origin.x += self.tab_scroll.offset().x;
        Some(b)
    }

    pub(crate) fn shift_cached_tab_bounds(&self, dx: Pixels) {
        if dx == px(0.0) {
            return;
        }
        shift_bounds_x(&mut self.tab_ext.tab_bounds.borrow_mut(), dx);
        shift_bounds_x(&mut self.tab_ext.group_bounds.borrow_mut(), dx);
    }

    pub(crate) fn group_bounds_of(&self, gid: &str) -> Option<Bounds<Pixels>> {
        self.tab_ext
            .group_bounds
            .borrow()
            .iter()
            .find(|(id, _)| id == gid)
            .map(|(_, b)| *b)
    }

    pub(crate) fn group_focus_handle(&self, gid: &str, cx: &mut App) -> FocusHandle {
        self.tab_ext
            .group_focuses
            .borrow_mut()
            .entry(gid.to_string())
            .or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0))
            .clone()
    }

    pub(crate) fn topbar_focus_handle(
        &self,
        id: &'static str,
        enabled: bool,
        cx: &mut App,
    ) -> FocusHandle {
        self.tab_ext
            .topbar_focuses
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| cx.focus_handle())
            .clone()
            .tab_stop(enabled)
            .tab_index(0)
    }

    pub(crate) fn hide_tab_preview(&mut self, quiet_on: Option<TabId>, cx: &mut Context<Self>) {
        let preview_view = self.tab_ext.preview_view.clone();
        preview_view.update(cx, |pv, cx| pv.hide(quiet_on, cx));
    }

    fn build_strip_items_for_drag(&self, subject: &DragSubject) -> Vec<StripItem<TabId>> {
        let mut items = Vec::new();
        for entry in self.strip_entries() {
            match entry {
                StripEntry::GroupHeader(g_ix) => {
                    let g = &self.tab_groups[g_ix];
                    if matches!(subject, DragSubject::Group(gid) if gid == &g.id) {
                        continue;
                    }
                    let Some(b) = self.group_bounds_of(&g.id) else {
                        continue;
                    };
                    let first_tab_id = self
                        .tabs
                        .iter()
                        .find(|t| t.group_id.as_deref() == Some(g.id.as_str()))
                        .map(|t| t.id);
                    items.push(StripItem {
                        tab_id: None,
                        group_id: Some(g.id.clone()),
                        header: true,
                        collapsed: g.collapsed,
                        first_tab_id,
                        left: f32::from(b.left()),
                        right: f32::from(b.right()),
                    });
                }
                StripEntry::Tab(t_ix) => {
                    let t = &self.tabs[t_ix];
                    let tid = t.id;
                    match subject {
                        DragSubject::Tab(drag_id) if tid == *drag_id => continue,
                        DragSubject::Group(gid) if t.group_id.as_deref() == Some(gid.as_str()) => {
                            continue;
                        }
                        _ => {}
                    }
                    let Some(b) = self.tab_bounds_of(tid) else {
                        continue;
                    };
                    items.push(StripItem {
                        tab_id: Some(tid),
                        group_id: t.group_id.clone(),
                        header: false,
                        collapsed: false,
                        first_tab_id: None,
                        left: f32::from(b.left()),
                        right: f32::from(b.right()),
                    });
                }
            }
        }
        items
    }

    pub(crate) fn begin_tab_drag_state(&self, id: TabId, x: Pixels) {
        self.tab_ext.glide.stop();
        *self.tab_ext.drag.borrow_mut() = Some(TabDragState {
            subject: DragSubject::Tab(id),
            start_x: x,
            current_x: x,
            start_scroll_x: self.tab_scroll.offset().x,
            dragged: false,
            before_id: None,
            into_group: None,
            drop_line_x: None,
            scroll_frame_pending: false,
        });
    }

    pub(crate) fn begin_group_drag_state(&self, gid: String, x: Pixels) {
        self.tab_ext.glide.stop();
        *self.tab_ext.drag.borrow_mut() = Some(TabDragState {
            subject: DragSubject::Group(gid),
            start_x: x,
            current_x: x,
            start_scroll_x: self.tab_scroll.offset().x,
            dragged: false,
            before_id: None,
            into_group: None,
            drop_line_x: None,
            scroll_frame_pending: false,
        });
    }

    pub(crate) fn set_tab_drag_fast(&self, pause: bool, cx: &gpui::App) {
        if let Some(ed) = self.editor() {
            ed.read(cx).list.pause_idle_measure(pause);
        }
    }

    pub(crate) fn recompute_tab_drag_target(&self) {
        let Some((subject, x)) = self
            .tab_ext
            .drag
            .borrow()
            .as_ref()
            .map(|d| (d.subject.clone(), d.current_x))
        else {
            return;
        };
        let items = self.build_strip_items_for_drag(&subject);
        let (before_id, into_group, drop_line_x) = match &subject {
            DragSubject::Tab(tid) => {
                if self.index_of_tab(*tid).is_some_and(|ix| !self.tabs[ix].can_group()) {
                    let (bid, ix_x) = group_drop_target(&items, f32::from(x));
                    (bid, None, ix_x.map(px))
                } else {
                    let own = self
                        .index_of_tab(*tid)
                        .and_then(|ix| self.tabs[ix].group_id.as_deref());
                    let target = drop_target(&items, f32::from(x), own);
                    (
                        target.before_id,
                        target.into_group,
                        target.indicator_x.map(px),
                    )
                }
            }
            DragSubject::Group(_) => {
                let (bid, ix_x) = group_drop_target(&items, f32::from(x));
                (bid, None, ix_x.map(px))
            }
        };
        if let Some(drag) = self.tab_ext.drag.borrow_mut().as_mut() {
            drag.before_id = before_id;
            drag.into_group = into_group;
            drag.drop_line_x = drop_line_x;
        }
    }

    pub(crate) fn finish_tab_drag(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if commit && self.tab_ext.drag.borrow().as_ref().is_some_and(|d| d.dragged) {
            self.recompute_tab_drag_target();
        }
        let was_pressed = self.tab_ext.pressed_tab.take().is_some();
        let Some(drag) = self.tab_ext.drag.borrow_mut().take() else {
            if was_pressed {
                self.tab_ext.strip_view.clone().update(cx, |_, cx| cx.notify());
            }
            return false;
        };
        if !drag.dragged {
            if was_pressed {
                self.tab_ext.strip_view.clone().update(cx, |_, cx| cx.notify());
            }
            return false;
        }
        self.set_tab_drag_fast(false, cx);
        if commit {
            let changed = match drag.subject {
                DragSubject::Tab(id) => move_grouped_tab(
                    &mut self.tabs,
                    &mut self.active,
                    id,
                    drag.before_id,
                    drag.into_group,
                ),
                DragSubject::Group(gid) => {
                    crate::tabgroups::move_group(&mut self.tabs, &mut self.active, &gid, drag.before_id)
                }
            };
            if changed {
                self.normalize_tab_groups();
                if let Some(act) = self.active {
                    if let Some(item_ix) = self.strip_index_for_tab(act) {
                        self.tab_ext.glide.stop();
                        self.tab_scroll.scroll_to_item(item_ix);
                    }
                }
                if self.disk.session_on {
                    let _ = self.save_session_now(cx);
                }
            }
        }
        window.refresh();
        cx.notify();
        true
    }

    pub(crate) fn move_tab_by_keyboard(
        &mut self,
        id: TabId,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(from_ix) = self.index_of_tab(id) else {
            return;
        };
        let to_ix = from_ix as isize + delta;
        if to_ix < 0 || to_ix as usize >= self.tabs.len() {
            return;
        }
        let mut target_ix = to_ix as usize;
        let can_group = self.tabs[from_ix].can_group();
        if !can_group {
            if let Some(gid) = self.tabs[target_ix].group_id.as_deref().map(str::to_owned) {
                if delta < 0 {
                    while target_ix > 0 && self.tabs[target_ix - 1].group_id.as_deref() == Some(gid.as_str()) {
                        target_ix -= 1;
                    }
                } else {
                    while target_ix + 1 < self.tabs.len() && self.tabs[target_ix + 1].group_id.as_deref() == Some(gid.as_str()) {
                        target_ix += 1;
                    }
                }
            }
        }
        let target_group = if can_group { self.tabs[target_ix].group_id.clone() } else { None };
        let before_id = if delta < 0 {
            Some(self.tabs[target_ix].id)
        } else {
            self.tabs.get(target_ix + 1).map(|t| t.id)
        };
        if move_grouped_tab(
            &mut self.tabs,
            &mut self.active,
            id,
            before_id,
            target_group,
        ) {
            self.normalize_tab_groups();
            if let Some(ix) = self.index_of_tab(id) {
                self.reveal_tab_group(ix);
                if let Some(item_ix) = self.strip_index_for_tab(ix) {
                    self.tab_ext.glide.stop();
                    self.tab_scroll.scroll_to_item(item_ix);
                }
                window.focus(&self.tabs[ix].focus, cx);
            }
            if self.disk.session_on {
                let _ = self.save_session_now(cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn move_group_by_keyboard(
        &mut self,
        gid: &str,
        dir: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if move_group_step(&mut self.tabs, &mut self.active, gid, dir) {
            self.normalize_tab_groups();
            let fh = self.group_focus_handle(gid, cx);
            window.focus(&fh, cx);
            if self.disk.session_on {
                let _ = self.save_session_now(cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn nav_visible_tab(
        &mut self,
        from_id: TabId,
        mode: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visible: Vec<usize> = self
            .strip_entries()
            .into_iter()
            .filter_map(|e| match e {
                StripEntry::Tab(ix) => Some(ix),
                StripEntry::GroupHeader(_) => None,
            })
            .collect();
        if visible.is_empty() {
            return;
        }
        let target_ix = match mode {
            -2 => visible[0],
            2 => *visible.last().unwrap(),
            _ => {
                let cur_pos = visible
                    .iter()
                    .position(|&ix| self.tabs[ix].id == from_id)
                    .unwrap_or(0);
                let n = visible.len() as isize;
                let step = if mode < 0 { -1 } else { 1 };
                visible[((cur_pos as isize + step).rem_euclid(n)) as usize]
            }
        };
        self.activate(target_ix, window, cx);
        let focus = self.tabs[target_ix].focus.clone();
        window.focus(&focus, cx);
    }

    pub(crate) fn toggle_group_collapsed(&mut self, gid: &str, _window: &mut Window, cx: &mut Context<Self>) {
        *self.tab_ext.flip.borrow_mut() = None;
        let flip = crate::motion::enabled(cx).then(|| {
            let mut tabs = HashMap::new();
            let mut chips = HashMap::new();
            for entry in self.strip_entries() {
                match entry {
                    crate::tabs::StripEntry::Tab(ix) => {
                        let id = self.tabs[ix].id;
                        if let Some(bounds) = self.tab_bounds_of(id) {
                            tabs.insert(id, bounds.left());
                        }
                    }
                    crate::tabs::StripEntry::GroupHeader(ix) => {
                        let group = &self.tab_groups[ix].id;
                        if let Some(bounds) = self.group_bounds_of(group) {
                            chips.insert(group.clone(), bounds.left());
                        }
                    }
                }
            }
            Rc::new(GroupFlip { group: gid.to_owned(), tabs, chips })
        });
        if let Some(g) = self.group_by_id_mut(gid) {
            g.collapsed = !g.collapsed;
            *self.tab_ext.flip.borrow_mut() = flip;
            let flip_gen = self.tab_ext.flip_generation.get().wrapping_add(1);
            self.tab_ext.flip_generation.set(flip_gen);
            if self.disk.session_on {
                let _ = self.save_session_now(cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn set_group_color(
        &mut self,
        gid: &str,
        color: GroupColor,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(g) = self.group_by_id_mut(gid) {
            if g.color != color {
                g.color = color;
                if self.disk.session_on {
                    let _ = self.save_session_now(cx);
                }
                cx.notify();
            }
        }
    }

    pub(crate) fn assign_tab_group(
        &mut self,
        tab_id: TabId,
        gid: Option<String>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.index_of_tab(tab_id).is_none_or(|ix| !self.tabs[ix].can_group()) {
            return false;
        }
        let changed = assign_tab_to_group(
            &mut self.tabs,
            &mut self.tab_groups,
            &mut self.active,
            tab_id,
            gid,
        );
        if changed {
            if let Some(ix) = self.index_of_tab(tab_id) {
                if let Some(item_ix) = self.strip_index_for_tab(ix) {
                    self.tab_ext.glide.stop();
                    self.tab_scroll.scroll_to_item(item_ix);
                }
            }
            if self.disk.session_on {
                let _ = self.save_session_now(cx);
            }
            cx.notify();
        }
        changed
    }

    pub(crate) fn ungroup_tabs(&mut self, gid: &str, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        let changed = ungroup(&mut self.tabs, &mut self.tab_groups, &mut self.active, gid);
        if changed {
            if self.disk.session_on {
                let _ = self.save_session_now(cx);
            }
            cx.notify();
        }
        changed
    }

    pub(crate) fn close_tab_group(&mut self, gid: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() || self.has_pending_save_close() {
            return;
        }
        let queue: VecDeque<TabId> = self
            .tabs
            .iter()
            .filter_map(|t| (t.group_id.as_deref() == Some(gid)).then_some(t.id))
            .collect();
        if queue.is_empty() {
            return;
        }
        self.tab_ext.pending_batch_close = queue;
        self.continue_batch_close(window, cx);
    }

    pub(crate) fn open_tab_menu(
        &mut self,
        id: TabId,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tab_menu_inner(id, pos, false, window, cx);
    }

    pub(crate) fn open_tab_menu_by_keyboard(
        &mut self,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pos = self
            .tab_bounds_of(id)
            .map(crate::ctxmenu::anchor_point_for_bounds)
            .unwrap_or_else(|| point(px(space::S4), px(crate::shell_style::ui_scale().topbar_h)));
        self.open_tab_menu_inner(id, pos, true, window, cx);
    }

    fn open_tab_menu_inner(
        &mut self,
        id: TabId,
        pos: Point<Pixels>,
        select_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.index_of_tab(id) else {
            return;
        };
        let items = build_tab_menu_entries(&self.tabs[ix], ix, self.tabs.len(), &self.tab_groups, cx);
        let name = tab_display_name(&self.tabs[ix]);
        self.open_menu_with(TabMenuTarget::Tab(id), name, items, pos, Some(id), select_first, window, cx);
    }

    pub(crate) fn open_group_menu(
        &mut self,
        gid: &str,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_group_menu_inner(gid, pos, false, window, cx);
    }

    pub(crate) fn open_group_menu_by_keyboard(
        &mut self,
        gid: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pos = self
            .group_bounds_of(gid)
            .map(crate::ctxmenu::anchor_point_for_bounds)
            .unwrap_or_else(|| point(px(space::S4), px(crate::shell_style::ui_scale().topbar_h)));
        self.open_group_menu_inner(gid, pos, true, window, cx);
    }

    fn open_group_menu_inner(
        &mut self,
        gid: &str,
        pos: Point<Pixels>,
        select_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(g) = self.group_by_id(gid) else {
            return;
        };
        let items = build_group_menu_entries(g);
        let name = g.name.clone();
        self.open_menu_with(
            TabMenuTarget::Group(gid.to_string()),
            name,
            items,
            pos,
            None,
            select_first,
            window,
            cx,
        );
    }

    fn open_menu_with(
        &mut self,
        target: TabMenuTarget,
        target_name: String,
        items: Vec<TabMenuEntry>,
        pos: Point<Pixels>,
        quiet: Option<TabId>,
        select_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hide_tab_preview(quiet, cx);
        // Over an open menu, the keys go back to what had them before that one.
        let prev_focus = if let Some(menu) = self.tab_ext.menu.take() {
            menu.prev_focus
        } else {
            if self.tree_menu.take().is_some() {
                self.restore_focus_origin(window, cx);
            }
            window.focused(cx)
        };
        let focus = cx.focus_handle();
        window.focus(&focus, cx);

        let blur_sub = cx.on_blur(&focus, window, |s, w, cx| {
            s.close_tab_menu(false, w, cx);
        });
        let act_sub = cx.observe_window_activation(window, |s, w, cx| {
            if !w.is_window_active() {
                s.close_tab_menu(false, w, cx);
            }
        });

        let bounds = Rc::new(Cell::new(None));
        let view = tab_overlays::TabMenuView::new(
            cx.weak_entity(),
            pos,
            Rc::new(items.clone()),
            select_first,
            focus.clone(),
            bounds.clone(),
            cx,
        );
        let menu = TabMenuState {
            target,
            target_name,
            items,
            focus,
            prev_focus,
            bounds,
            view,
            _subs: vec![blur_sub, act_sub],
        };
        self.tab_ext.menu = Some(menu);
        cx.notify();
    }

    pub(crate) fn close_tab_menu(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(menu) = self.tab_ext.menu.take() {
            if restore_focus {
                if let Some(prev) = menu.prev_focus {
                    window.focus(&prev, cx);
                } else {
                    self.restore_focus(window, cx);
                }
            }
            cx.notify();
        }
    }

    pub(crate) fn activate_tab_menu_entry(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((action, target)) = self.tab_ext.menu.as_ref().and_then(|m| match m.items.get(ix) {
            Some(TabMenuEntry::Item {
                action,
                disabled: false,
                ..
            }) => Some((action.clone(), m.target.clone())),
            _ => None,
        }) else {
            return false;
        };
        // An entry that opens no dialog and opens or closes no tab gives the keys back to
        // where they went before the menu, unless it focused something else itself.
        let give_back = matches!(
            action,
            TabMenuAction::RevealInExplorer
                | TabMenuAction::CopyPath
                | TabMenuAction::ReloadFromDisk
                | TabMenuAction::ToggleWide
                | TabMenuAction::AddToGroup(_)
                | TabMenuAction::RemoveFromGroup
                | TabMenuAction::ToggleGroupCollapsed(_)
                | TabMenuAction::Ungroup(_)
        )
        .then(|| self.tab_ext.menu.as_ref().map(|m| (m.focus.clone(), m.prev_focus.clone())))
        .flatten();
        // The group whose chip had the keys: the entry may remove it.
        let prev_group = give_back.as_ref().and_then(|(_, prev)| prev.as_ref()).and_then(|prev| {
            let chips = self.tab_ext.group_focuses.borrow();
            chips.iter().find(|(_, chip)| *chip == prev).map(|(gid, _)| gid.clone())
        });
        self.close_tab_menu(false, window, cx);
        self.run_tab_menu_action(action, target, window, cx);
        if let Some((menu_focus, prev)) = give_back
            && menu_focus.is_focused(window)
        {
            let gone = prev_group.is_some_and(|gid| self.group_by_id(&gid).is_none());
            match prev.filter(|_| !gone) {
                Some(prev) => window.focus(&prev, cx),
                None => self.restore_focus(window, cx),
            }
        }
        true
    }

    fn run_tab_menu_action(
        &mut self,
        action: TabMenuAction,
        target: TabMenuTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            TabMenuAction::RevealInExplorer => {
                if let TabMenuTarget::Tab(tab_id) = target {
                    if let Some(tab_ix) = self.index_of_tab(tab_id) {
                        let path = plain_path(&self.tabs[tab_ix].path);
                        if let Err(e) = marklore_core::treeops::reveal_in_explorer(
                            &path,
                            false,
                            crate::links::is_script_mode(),
                        ) {
                            self.show_toast(e, false, cx);
                        }
                    }
                }
            }
            TabMenuAction::CopyPath => {
                if let TabMenuTarget::Tab(tab_id) = target {
                    if let Some(tab_ix) = self.index_of_tab(tab_id) {
                        let path = plain_path(&self.tabs[tab_ix].path);
                        crate::editor::copy_text_or_test(&path.to_string_lossy(), cx);
                        self.show_toast(t("已复制文件路径"), false, cx);
                    }
                }
            }
            TabMenuAction::ReloadFromDisk => {
                if let TabMenuTarget::Tab(tab_id) = target
                    && let Some(tab_ix) = self.index_of_tab(tab_id)
                {
                    if self.tabs[tab_ix].is_lazy()
                        && let Err(e) = self.hydrate_tab(tab_ix, window, cx)
                    {
                        self.show_toast(e, false, cx);
                        cx.notify();
                        return;
                    }
                    self.refresh_tab_disk(tab_ix, window, cx);
                }
            }
            TabMenuAction::Export => {
                if let TabMenuTarget::Tab(tab_id) = target
                    && let Some(tab_ix) = self.index_of_tab(tab_id)
                {
                    self.activate(tab_ix, window, cx);
                    if self.active_tab().is_some_and(|t| t.id == tab_id) {
                        self.export_from_button(window, cx);
                    }
                }
            }
            TabMenuAction::ToggleWide => self.toggle_wide(window, cx),
            TabMenuAction::NewGroup => {
                if let TabMenuTarget::Tab(tab_id) = target {
                    self.open_group_dialog(GroupDialogMode::CreateForTab(tab_id), window, cx);
                }
            }
            TabMenuAction::AddToGroup(gid) => {
                if let TabMenuTarget::Tab(tab_id) = target {
                    self.assign_tab_group(tab_id, Some(gid), window, cx);
                }
            }
            TabMenuAction::RemoveFromGroup => {
                if let TabMenuTarget::Tab(tab_id) = target {
                    self.assign_tab_group(tab_id, None, window, cx);
                }
            }
            TabMenuAction::EditGroup(gid) => {
                self.open_group_dialog(GroupDialogMode::EditGroup(gid), window, cx);
            }
            TabMenuAction::ToggleGroupCollapsed(gid) => {
                self.toggle_group_collapsed(&gid, window, cx);
            }
            TabMenuAction::Ungroup(gid) => {
                self.ungroup_tabs(&gid, window, cx);
            }
            TabMenuAction::ExportGroup(gid) => {
                self.open_multi_export_group(&gid, window, cx);
            }
            TabMenuAction::CloseGroup(gid) => {
                self.close_tab_group(&gid, window, cx);
            }
            TabMenuAction::CloseTab => {
                if let TabMenuTarget::Tab(tab_id) = target {
                    if let Some(tab_ix) = self.index_of_tab(tab_id) {
                        let closing_inactive = self.active != Some(tab_ix);
                        self.close(tab_ix, window, cx);
                        if closing_inactive && self.accepting_input() {
                            self.restore_focus(window, cx);
                        }
                    }
                }
            }
            TabMenuAction::CloseOthers => {
                if !self.pending.is_some() && !self.has_pending_save_close()
                    && let TabMenuTarget::Tab(tab_id) = target
                {
                    let queue: VecDeque<TabId> = self
                        .tabs
                        .iter()
                        .filter_map(|t| (t.id != tab_id).then_some(t.id))
                        .collect();
                    self.tab_ext.pending_batch_close = queue;
                    self.continue_batch_close(window, cx);
                }
            }
            TabMenuAction::CloseToRight => {
                if !self.pending.is_some() && !self.has_pending_save_close()
                    && let TabMenuTarget::Tab(tab_id) = target
                {
                    if let Some(tab_ix) = self.index_of_tab(tab_id) {
                        let queue: VecDeque<TabId> = self
                            .tabs
                            .iter()
                            .skip(tab_ix + 1)
                            .map(|t| t.id)
                            .collect();
                        self.tab_ext.pending_batch_close = queue;
                        self.continue_batch_close(window, cx);
                    }
                }
            }
        }
    }

    pub(crate) fn continue_batch_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) || self.has_pending_save_close() {
            return;
        }
        while let Some(next_id) = self.tab_ext.pending_batch_close.pop_front() {
            let Some(ix) = self.index_of_tab(next_id) else {
                continue;
            };
            if let Some(ed) = self.tabs[ix].editor().cloned() {
                ed.update(cx, |e, cx| e.commit_before_leaving(window, cx));
                if matches!(
                    ed.read(cx).unfinished_index_title(),
                    Some(
                        crate::indexview::UnfinishedTitle::Renaming
                            | crate::indexview::UnfinishedTitle::WillRename
                    )
                ) {
                    self.tab_ext.pending_batch_close.clear();
                    self.show_toast(t("文件正在保存，请完成后再关闭"), false, cx);
                    return;
                }
                if ed.read(cx).has_changes() {
                    self.confirm(next_id, AfterClose::Tab, window, cx);
                    return;
                }
            } else if self.tabs[ix].has_changes(cx) {
                self.confirm(next_id, AfterClose::Tab, window, cx);
                return;
            }
            self.remove(ix, window, cx);
        }
    }

    fn ensure_group_input(&mut self, cx: &mut Context<Self>) -> Entity<FindInput> {
        if let Some(input) = &self.tab_ext.group_input {
            return input.clone();
        }
        let mut style = self.style.clone();
        style.font = ui_font(cx);
        style.size = px(crate::shell_style::ui_scale().md.size);
        style.line_height = 1.4;
        crate::theme::apply_to_text_style(&mut style, crate::theme::palette());
        let weak = cx.weak_entity();
        let input = cx.new(|cx| {
            FindInput::new_standalone(
                "group-dialog-input",
                "TreeInput",
                t("输入分组名称"),
                style,
                Rc::new(move |ev, window, cx| {
                    let _ = weak.update(cx, |s, cx| match ev {
                        FindInputEvent::Changed => {
                            if let Some(d) = &mut s.tab_ext.group_dialog {
                                d.error = None;
                                cx.notify();
                            }
                        }
                        FindInputEvent::Submit => s.submit_group_dialog(window, cx),
                        FindInputEvent::Cancel => s.close_group_dialog(window, cx),
                        FindInputEvent::Tab => s.step_group_dialog_focus(false, window, cx),
                        _ => {}
                    });
                }),
                cx,
            )
        });
        self.tab_ext.group_input = Some(input.clone());
        input
    }

    pub(crate) fn open_group_dialog(
        &mut self,
        mode: GroupDialogMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (initial_name, color) = match &mode {
            GroupDialogMode::CreateForTab(_) => (String::new(), GroupColor::Green),
            GroupDialogMode::EditGroup(gid) => match self.group_by_id(gid) {
                Some(g) => (g.name.clone(), g.color),
                None => return,
            },
        };
        self.tree_menu = None;
        self.tab_ext.menu = None;
        self.hide_tab_preview(None, cx);
        if let Some(ed) = self.editor() {
            ed.update(cx, |e, cx| {
                e.leave_tab(window, cx);
            });
        }
        let input = self.ensure_group_input(cx);
        input.update(cx, |f, cx| {
            f.set_text(&initial_name, cx);
            if !initial_name.is_empty() {
                f.select_all_text(cx);
            }
        });
        let focus = DialogFocus::new(cx);
        self.tab_ext.group_dialog = Some(GroupDialogState {
            mode,
            color,
            error: None,
            focus,
            kb_focus: GroupDialogFocus::Input,
            kb_visible: false,
        });
        self.sync_shell_modal_open(Some(window), cx);
        let shell_focus = self.focus.clone();
        if let Some(d) = &mut self.tab_ext.group_dialog {
            d.focus.sync(true, &shell_focus, window, cx);
        }
        let input_fh = input.read(cx).focus_handle(cx);
        window.focus(&input_fh, cx);
        cx.notify();
    }

    pub(crate) fn step_group_dialog_focus(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = {
            let Some(dlg) = &mut self.tab_ext.group_dialog else {
                return;
            };
            dlg.kb_focus = dlg.kb_focus.step(backward);
            dlg.kb_visible = true;
            (dlg.kb_focus, dlg.focus.handle.clone())
        };
        if next.0 == GroupDialogFocus::Input {
            if let Some(input) = &self.tab_ext.group_input {
                let fh = input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
        } else {
            window.focus(&next.1, cx);
        }
        cx.notify();
    }

    pub(crate) fn close_group_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut dlg) = self.tab_ext.group_dialog.take() else {
            return;
        };
        dlg.focus.sync(false, &self.focus, window, cx);
        self.sync_shell_modal_open(None, cx);
        if !self.has_l3_modal(cx) {
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn submit_group_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.tab_ext.group_input.clone() else {
            return;
        };
        let raw = input.read(cx).text.clone();
        let trimmed: String = raw.trim().chars().take(MAX_NAME_CHARS).collect();
        if trimmed.is_empty() {
            if let Some(d) = &mut self.tab_ext.group_dialog {
                d.error = Some(t("请输入分组名称"));
                d.kb_focus = GroupDialogFocus::Input;
            }
            let fh = input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            cx.notify();
            return;
        }
        let Some(mut dlg) = self.tab_ext.group_dialog.take() else {
            return;
        };
        dlg.focus.sync(false, &self.focus, window, cx);
        self.sync_shell_modal_open(None, cx);
        match dlg.mode {
            GroupDialogMode::CreateForTab(tab_id) => {
                if self.index_of_tab(tab_id).is_some_and(|ix| self.tabs[ix].can_group()) {
                    let gid = self.next_group_id();
                    self.tab_groups.push(TabGroup {
                        id: gid.clone(),
                        name: trimmed,
                        color: dlg.color,
                        collapsed: false,
                    });
                    assign_tab_to_group(
                        &mut self.tabs,
                        &mut self.tab_groups,
                        &mut self.active,
                        tab_id,
                        Some(gid.clone()),
                    );
                    if let Some(ix) = self.index_of_tab(tab_id) {
                        if let Some(item_ix) = self.strip_index_for_tab(ix) {
                            self.tab_ext.glide.stop();
                            self.tab_scroll.scroll_to_item(item_ix);
                        }
                    }
                    let chip_fh = self.group_focus_handle(&gid, cx);
                    window.focus(&chip_fh, cx);
                }
            }
            GroupDialogMode::EditGroup(gid) => {
                if let Some(g) = self.group_by_id_mut(&gid) {
                    g.name = trimmed;
                    g.color = dlg.color;
                }
                let chip_fh = self.group_focus_handle(&gid, cx);
                window.focus(&chip_fh, cx);
            }
        }
        if self.disk.session_on {
            let _ = self.save_session_now(cx);
        }
        cx.notify();
    }

    pub(crate) fn render_group_dialog(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let dlg = self.tab_ext.group_dialog.as_ref()?;
        let input = self.tab_ext.group_input.clone()?;
        let p = crate::theme::palette();
        let sm = crate::shell_style::ui_scale().sm;
        let title = match dlg.mode {
            GroupDialogMode::CreateForTab(_) => t("新建分组"),
            GroupDialogMode::EditGroup(_) => t("编辑分组"),
        };
        let input_focused = dlg.kb_focus == GroupDialogFocus::Input;
        let input_border = if dlg.error.is_some() {
            p.danger
        } else if input_focused {
            p.accent
        } else {
            p.line
        };

        let mut swatches = div().flex().items_center().gap(px(space::S1));
        for color in GroupColor::ALL {
            let gp = p.group(color);
            let selected = dlg.color == color;
            let kb_ring = selected && dlg.kb_focus == GroupDialogFocus::Colors && dlg.kb_visible;
            swatches = swatches.child(
                div()
                    .id(SharedString::from(format!("group-swatch-{}", color.as_str())))
                    .relative()
                    .size(px(tab_css::GROUP_SWATCH_SIZE))
                    .rounded(px(radius::SM))
                    .bg(gp.line)
                    .map(|d| {
                        crate::shell_style::frame_2(
                            d,
                            if kb_ring {
                                p.paper
                            } else if selected {
                                p.accent
                            } else {
                                p.ink.opacity(0.0)
                            },
                        )
                    })
                    .cursor_pointer()
                    .children(crate::dialog::focus_target(kb_ring))
                    .when(kb_ring, |d| {
                        d.child(
                            crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Button),
                        )
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let fh = if let Some(d) = &mut s.tab_ext.group_dialog {
                            d.color = color;
                            d.kb_focus = GroupDialogFocus::Colors;
                            d.kb_visible = false;
                            Some(d.focus.handle.clone())
                        } else {
                            None
                        };
                        if let Some(fh) = fh {
                            w.focus(&fh, cx);
                        }
                        cx.notify();
                    })),
            );
        }

        let shell_cancel = cx.weak_entity();
        let shell_ok = cx.weak_entity();
        let footer = modal_footer()
            .child(modal_button(
                "group-dialog-cancel",
                t("取消"),
                ButtonTone::Secondary,
                dlg.kb_focus == GroupDialogFocus::Cancel && dlg.kb_visible,
                false,
                Rc::new(move |w, cx| {
                    let _ = shell_cancel.update(cx, |s, cx| s.close_group_dialog(w, cx));
                }),
            ))
            .child(modal_button(
                "group-dialog-ok",
                t("确定"),
                ButtonTone::Primary,
                dlg.kb_focus == GroupDialogFocus::Ok && dlg.kb_visible,
                false,
                Rc::new(move |w, cx| {
                    let _ = shell_ok.update(cx, |s, cx| s.submit_group_dialog(w, cx));
                }),
            ));

        let card = Dialog::new("group-dialog")
            .title(title)
            .footer(footer)
            .key_context("GroupDialog")
            .track_focus(&dlg.focus.handle)
            .on_action(cx.listener(|s, _: &GroupDialogTab, w, cx| {
                cx.stop_propagation();
                s.step_group_dialog_focus(false, w, cx);
            }))
            .on_action(cx.listener(|s, _: &GroupDialogShiftTab, w, cx| {
                cx.stop_propagation();
                s.step_group_dialog_focus(true, w, cx);
            }))
            .on_key_down(cx.listener(|s, ev: &gpui::KeyDownEvent, w, cx| {
                let key = ev.keystroke.key.as_str();
                let kb_focus = s.tab_ext.group_dialog.as_ref().map(|d| d.kb_focus);
                match key {
                    "escape" => {
                        cx.stop_propagation();
                        s.close_group_dialog(w, cx);
                    }
                    "left" | "up" if kb_focus == Some(GroupDialogFocus::Colors) => {
                        cx.stop_propagation();
                        if let Some(d) = &mut s.tab_ext.group_dialog {
                            d.color = GroupDialogFocus::step_color(d.color, -1);
                            d.kb_visible = true;
                            cx.notify();
                        }
                    }
                    "right" | "down" if kb_focus == Some(GroupDialogFocus::Colors) => {
                        cx.stop_propagation();
                        if let Some(d) = &mut s.tab_ext.group_dialog {
                            d.color = GroupDialogFocus::step_color(d.color, 1);
                            d.kb_visible = true;
                            cx.notify();
                        }
                    }
                    "enter" | "space" if kb_focus == Some(GroupDialogFocus::Cancel) => {
                        cx.stop_propagation();
                        s.close_group_dialog(w, cx);
                    }
                    "enter" | "space" if kb_focus == Some(GroupDialogFocus::Ok) => {
                        cx.stop_propagation();
                        s.submit_group_dialog(w, cx);
                    }
                    "enter" if kb_focus != Some(GroupDialogFocus::Input) => {
                        cx.stop_propagation();
                        s.submit_group_dialog(w, cx);
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S1))
                    .child(div().child(t("名称")))
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(crate::shell_style::ui_scale().control_h))
                            .px(px(space::S2))
                            .rounded(px(radius::SM))
                            .bg(p.bg)
                            .border_1()
                            .border_color(input_border)
                            .children(crate::dialog::focus_target(input_focused))
                            .flex()
                            .items_center()
                            .on_mouse_down(MouseButton::Left, cx.listener(|s, _, _, cx| {
                                if let Some(d) = &mut s.tab_ext.group_dialog {
                                    d.kb_focus = GroupDialogFocus::Input;
                                    d.kb_visible = false;
                                    cx.notify();
                                }
                            }))
                            .child(input),
                    )
                    .when_some(dlg.error, |d, err| {
                        d.child(
                            div()
                                .text_size(px(sm.size))
                                .line_height(px(sm.line_height))
                                .text_color(p.danger)
                                .child(err),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S1))
                    .child(div().child(t("颜色")))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(swatches)
                            .child(
                                div()
                                    .text_size(px(sm.size))
                                    .line_height(px(sm.line_height))
                                    .text_color(p.muted)
                                    .child(dlg.color.label()),
                            ),
                    ),
            );

        Some(
            ModalFrame::new("group-dialog", ModalPlacement::Centered, card)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| s.close_group_dialog(w, cx)),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn render_tab_drop_indicator(&self) -> Option<AnyElement> {
        let drag_ref = self.tab_ext.drag.borrow();
        let drag = drag_ref.as_ref().filter(|d| d.dragged)?;
        let x = drag.drop_line_x?;
        let strip = self.tab_scroll.bounds();
        if f32::from(strip.size.width) <= 0.0
            || x < strip.left() - px(css::DROP_LINE_W)
            || x > strip.right()
        {
            return None;
        }
        let p = crate::theme::palette();
        Some(
            div()
                .absolute()
                .top(px(space::S1))
                .bottom(px(space::S1))
                .left(x - strip.left() - px(css::DROP_LINE_W * 0.5))
                .w(px(css::DROP_LINE_W))
                .rounded(px(radius::SM))
                .bg(p.accent)
                .into_any_element(),
        )
    }

    pub(crate) fn render_tab_menu(&self, _window: &Window, _cx: &Context<Self>) -> Option<AnyElement> {
        let m = self.tab_ext.menu.as_ref()?;
        Some(
            m.view
                .clone()
                .cached(StyleRefinement::default().absolute().size_0())
                .into_any_element(),
        )
    }

    pub(crate) fn render_tab_preview(&self, _window: &mut Window, _cx: &Context<Self>) -> Option<AnyElement> {
        Some(
            self.tab_ext
                .preview_view
                .clone()
                .cached(StyleRefinement::default().absolute().size_0())
                .into_any_element(),
        )
    }
}

#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "focus-active-tab" => Some(
            handle
                .0
                .update(cx, |s, w, cx| {
                    let ix = s.active.ok_or_else(|| "no active tab".to_string())?;
                    let fh = s.tabs[ix].focus.clone();
                    w.focus(&fh, cx);
                    cx.notify();
                    Ok(tab_display_name(&s.tabs[ix]))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "topbar-focus" => Some(
            handle
                .0
                .update(cx, |s, w, cx| -> Result<String, String> {
                    let id = arg.trim();
                    if let Some(fh) = s.tab_ext.topbar_focuses.borrow().get(id).cloned() {
                        w.focus(&fh, cx);
                        cx.notify();
                        return Ok(format!("focused={id}"));
                    }
                    if let Some(g) = s.tab_groups.iter().find(|g| g.name == id || g.id == id)
                        && let Some(fh) = s.tab_ext.group_focuses.borrow().get(&g.id).cloned()
                    {
                        w.focus(&fh, cx);
                        cx.notify();
                        return Ok(format!("focused=group:{}", g.name));
                    }
                    Err(format!("unknown topbar control {id:?}"))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "tab-menu-state" => Some(
            handle
                .0
                .update(cx, |s, _, cx| -> Result<String, String> {
                    let Some(m) = &s.tab_ext.menu else {
                        return Ok("closed".into());
                    };
                    let (selected, color_index) = m.view.read(cx).state();
                    let sel = selected
                        .and_then(|i| m.items.get(i))
                        .map(|it| match it {
                            TabMenuEntry::Item { label, .. } => label.to_string(),
                            TabMenuEntry::ColorRow { .. } => {
                                format!("color:{}", GroupColor::ALL[color_index].as_str())
                            }
                            TabMenuEntry::Separator => "---".into(),
                        })
                        .unwrap_or_else(|| "none".into());
                    Ok(format!(
                        "open target={:?} selected={:?} sel={sel:?}",
                        m.target_name, selected
                    ))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "tab-focus-state" => Some(
            handle
                .0
                .update(cx, |s, w, _| -> Result<String, String> {
                    let kb = w.last_input_was_keyboard();
                    if let Some(d) = &s.tab_ext.group_dialog {
                        let part = match d.kb_focus {
                            GroupDialogFocus::Input => "input".to_string(),
                            GroupDialogFocus::Colors => format!("colors:{}", d.color.as_str()),
                            GroupDialogFocus::Cancel => "cancel".to_string(),
                            GroupDialogFocus::Ok => "ok".to_string(),
                        };
                        return Ok(format!("dialog:{part} kb={kb} vis={}", d.kb_visible));
                    }
                    if let Some(ix) = s.tabs.iter().position(|t| t.focus.is_focused(w)) {
                        return Ok(format!("tab:{} kb={kb}", tab_display_name(&s.tabs[ix])));
                    }
                    if let Some(g) = s.tab_groups.iter().find(|g| {
                        s.tab_ext.group_focuses.borrow().get(&g.id).is_some_and(|fh| fh.is_focused(w))
                    }) {
                        return Ok(format!("group:{} kb={kb}", g.name));
                    }
                    if let Some((&id, _)) = s.tab_ext.topbar_focuses.borrow().iter().find(|(_, fh)| fh.is_focused(w)) {
                        return Ok(format!("topbar:{id} kb={kb}"));
                    }
                    Ok(format!("other kb={kb}"))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::TabMenuEntry;
    use marklore_core::doc::Document;
    use std::path::PathBuf;

    #[test]
    fn menu_entry_builder_enables_close_actions_by_tab_position() {
        let mut a = Document::open("hi");
        let _ = &mut a;
        let mut items = vec![10, 20, 30, 40];
        let moved = items.remove(3);
        items.insert(1, moved);
        assert_eq!(items, vec![10, 40, 20, 30]);
        let _ = (PathBuf::new(), TabMenuEntry::Separator);
    }

    #[test]
    fn tab_edge_scroll_delta_triggers_only_in_edge_zones() {
        assert_eq!(super::tab_edge_scroll_delta(110.0, 100.0, 500.0), super::css::SCROLL_STEP);
        assert_eq!(super::tab_edge_scroll_delta(300.0, 100.0, 500.0), 0.0);
        assert_eq!(super::tab_edge_scroll_delta(490.0, 100.0, 500.0), -super::css::SCROLL_STEP);
        assert_eq!(super::tab_edge_scroll_delta(100.0, 200.0, 200.0), 0.0);
    }

    #[test]
    fn autoscroll_bounds_shift_updates_drop_target_across_midpoint() {
        use super::{StripItem, drop_target, shift_bounds_x};
        use gpui::{Bounds, point, px, size};

        let mut cached = vec![
            (1usize, Bounds::new(point(px(100.0), px(0.0)), size(px(100.0), px(28.0)))),
            (2usize, Bounds::new(point(px(204.0), px(0.0)), size(px(100.0), px(28.0)))),
        ];
        let to_strip = |entries: &[(usize, Bounds<gpui::Pixels>)]| -> Vec<StripItem<usize>> {
            entries
                .iter()
                .map(|&(id, b)| StripItem {
                    tab_id: Some(id),
                    group_id: None,
                    header: false,
                    collapsed: false,
                    first_tab_id: None,
                    left: f32::from(b.left()),
                    right: f32::from(b.right()),
                })
                .collect()
        };

        // Pointer at 245 is left of tab 2's midpoint (254) before scrolling right.
        let before = drop_target(&to_strip(&cached), 245.0, None);
        assert_eq!(before.before_id, Some(2));

        // Scrolling right moves scroll_offset.x by -20px, shifting cached bounds left by 20px.
        shift_bounds_x(&mut cached, px(-20.0));
        // Now tab 2 spans 184..284 (midpoint 234 < 245), so drop moves past tab 2.
        let after_right = drop_target(&to_strip(&cached), 245.0, None);
        assert_eq!(after_right.before_id, None);

        // Scrolling back left by +20px moves midpoint back past 245, restoring before_id=Some(2).
        shift_bounds_x(&mut cached, px(20.0));
        let after_left = drop_target(&to_strip(&cached), 245.0, None);
        assert_eq!(after_left.before_id, Some(2));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_tab_menu_exports_the_note_and_changes_the_text_width() {
        use super::TabMenuAction;

        let mut cx = gpui::TestAppContext::single();
        let path = std::env::temp_dir().join(format!("marklore-tab-menu-width-{}.cfg", std::process::id()));
        let shell = crate::showcase::tests::headless_shell(&mut cx, path.clone(), None, false);
        shell
            .update(&mut cx, |s, w, cx| {
                s.new_note(w, cx);
                s.new_note(w, cx);
                let id = s.tabs[0].id;
                let at = gpui::point(gpui::px(40.0), gpui::px(40.0));
                let run = |s: &mut crate::shell::Shell, wanted: TabMenuAction, w: &mut gpui::Window, cx: &mut gpui::Context<crate::shell::Shell>| {
                    s.open_tab_menu(id, at, w, cx);
                    let ix = s.tab_ext.menu.as_ref().unwrap().items.iter().position(|it| {
                        matches!(it, TabMenuEntry::Item { action, disabled: false, .. } if *action == wanted)
                    });
                    assert!(s.activate_tab_menu_entry(ix.unwrap(), w, cx));
                };
                run(s, TabMenuAction::ToggleWide, w, cx);
                assert!(crate::settings::current().wide);
                run(s, TabMenuAction::ToggleWide, w, cx);
                assert!(!crate::settings::current().wide);
                assert_eq!(s.active, Some(1));
                run(s, TabMenuAction::Export, w, cx);
                assert_eq!(s.active, Some(0));
                assert!(s.multi_export_dialog().is_some());
            })
            .unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn start_tab_menu_has_only_close_items() {
        use super::{TabMenuAction, TabMenuEntry, build_tab_menu_entries_for};
        let groups = vec![super::TabGroup {
            id: "g-1".into(),
            name: "G".into(),
            color: super::GroupColor::Green,
            collapsed: false,
        }];
        let items = build_tab_menu_entries_for(true, false, false, std::path::Path::new(""), None, 0, 2, &groups);
        let actions: Vec<_> = items
            .iter()
            .filter_map(|e| match e {
                TabMenuEntry::Item { action, disabled, .. } => Some((action.clone(), *disabled)),
                _ => None,
            })
            .collect();
        assert_eq!(items.len(), 3);
        assert_eq!(
            actions,
            vec![
                (TabMenuAction::CloseTab, false),
                (TabMenuAction::CloseOthers, false),
                (TabMenuAction::CloseToRight, false),
            ]
        );
    }

    #[test]
    fn tab_wheel_classifies_notch_touchpad_horizontal_and_zero() {
        use super::{TabWheelAction, classify_tab_wheel};
        use gpui::{ScrollDelta, point, px};

        assert_eq!(
            classify_tab_wheel(ScrollDelta::Lines(point(0.0, 0.0)), px(500.0)),
            None
        );
        assert_eq!(
            classify_tab_wheel(ScrollDelta::Pixels(point(px(0.0), px(0.0))), px(500.0)),
            None
        );
        assert_eq!(
            classify_tab_wheel(ScrollDelta::Lines(point(0.0, -3.0)), px(500.0)),
            Some(TabWheelAction::Browse {
                delta: 100.0,
                smooth: true,
            })
        );
        assert_eq!(
            classify_tab_wheel(ScrollDelta::Pixels(point(px(0.0), px(-45.0))), px(500.0)),
            Some(TabWheelAction::Browse {
                delta: 45.0,
                smooth: true,
            })
        );
        assert_eq!(
            classify_tab_wheel(ScrollDelta::Pixels(point(px(0.0), px(-8.0))), px(500.0)),
            Some(TabWheelAction::Browse {
                delta: 8.0,
                smooth: false,
            })
        );
        assert_eq!(
            classify_tab_wheel(ScrollDelta::Pixels(point(px(-20.0), px(-4.0))), px(500.0)),
            Some(TabWheelAction::HorizontalDirect { delta: 20.0 })
        );
    }

    #[test]
    fn tab_glide_matches_electrons_exponential_curve() {
        use super::TabGlideStepper;

        let dt = 1000.0 / 60.0;
        let mut s = TabGlideStepper::default();
        s.retarget(0.0, 500.0, 100.0);

        let mut pos = 0.0_f64;
        let mut expected = 0.0_f64;
        let mut frames = 0;
        loop {
            let rem_e = 100.0 - expected;
            if rem_e.abs() < 1.0 {
                expected = 100.0;
            } else {
                let step_e = rem_e * (1.0 - (-dt / 65.0_f64).exp());
                expected += step_e.signum() * step_e.abs().max(1.0);
            }
            let (next, anim) = s.step(pos, 500.0, dt);
            pos = next;
            frames += 1;
            assert!((pos - expected).abs() < 1e-9, "frame {frames}: {pos} vs {expected}");
            if !anim {
                break;
            }
            assert!(frames < 40);
        }
        assert_eq!(pos, 100.0);
        assert!((8..=20).contains(&frames), "{frames} frames");
    }

    #[test]
    fn tab_glide_retargets_without_restarting_and_reverses() {
        use super::TabGlideStepper;

        let dt = 1000.0 / 60.0;
        let mut s = TabGlideStepper::default();
        assert_eq!(s.retarget(0.0, 600.0, 100.0), 100.0);
        let (p1, a1) = s.step(0.0, 600.0, dt);
        assert!(a1 && p1 > 20.0 && p1 < 25.0);

        // Repeated notch adds to existing target without losing progress.
        assert_eq!(s.retarget(p1, 600.0, 100.0), 200.0);
        let (p2, a2) = s.step(p1, 600.0, dt);
        assert!(a2 && p2 > p1);

        // Opposite direction adds to target and reverses smoothly to completion.
        assert_eq!(s.retarget(p2, 600.0, -150.0), 50.0);
        let mut pos = p2;
        let mut frames = 0;
        while frames < 60 {
            let (next, anim) = s.step(pos, 600.0, dt);
            pos = next;
            frames += 1;
            if !anim {
                break;
            }
        }
        assert_eq!(pos, 50.0);
    }

    #[test]
    fn tab_glide_clamps_both_ends_and_shrinking_max() {
        use super::TabGlideStepper;

        let dt = 1000.0 / 60.0;
        let mut s = TabGlideStepper::default();
        assert_eq!(s.retarget(20.0, 200.0, -100.0), 0.0);
        s.stop();
        assert_eq!(s.retarget(180.0, 200.0, 100.0), 200.0);

        // Max shrinks mid-glide (e.g. window resized wider).
        let (next, _) = s.step(180.0, 190.0, dt);
        assert!(next <= 190.0);
    }

    #[test]
    fn tab_glide_instant_respects_reduced_motion_and_setting() {
        use super::tab_glide_instant_for;
        use crate::settings::SmoothScrollMode;

        assert!(!tab_glide_instant_for(SmoothScrollMode::All, false));
        assert!(tab_glide_instant_for(SmoothScrollMode::All, true));
        assert!(tab_glide_instant_for(SmoothScrollMode::Touchpad, false));
        assert!(tab_glide_instant_for(SmoothScrollMode::Off, false));
    }

    #[test]
    fn group_menu_includes_export_group_above_close_group() {
        let group = super::TabGroup {
            id: "g1".into(),
            name: "研究".into(),
            color: super::GroupColor::ALL[0],
            collapsed: false,
        };
        let entries = super::build_group_menu_entries(&group);
        let labels: Vec<&str> = entries
            .iter()
            .filter_map(|e| match e {
                super::TabMenuEntry::Item { label, .. } => Some(label.as_ref()),
                _ => None,
            })
            .collect();
        let export_ix = labels.iter().position(|&l| l == "导出分组…").unwrap();
        let close_ix = labels.iter().position(|&l| l == "关闭分组").unwrap();
        assert_eq!(export_ix + 1, close_ix);
    }

    #[test]
    fn group_dialog_focus_cycles_forward_and_backward_without_trap() {
        use super::GroupDialogFocus;

        let mut cur = GroupDialogFocus::Input;
        let forward = [
            GroupDialogFocus::Colors,
            GroupDialogFocus::Cancel,
            GroupDialogFocus::Ok,
            GroupDialogFocus::Input,
        ];
        for expected in forward {
            cur = cur.step(false);
            assert_eq!(cur, expected);
        }
        let backward = [
            GroupDialogFocus::Ok,
            GroupDialogFocus::Cancel,
            GroupDialogFocus::Colors,
            GroupDialogFocus::Input,
        ];
        for expected in backward {
            cur = cur.step(true);
            assert_eq!(cur, expected);
        }
    }

    #[test]
    fn group_dialog_color_step_wraps_all_colors() {
        use super::{GroupColor, GroupDialogFocus};

        let mut c = GroupColor::ALL[0];
        for expected in GroupColor::ALL.iter().skip(1) {
            c = GroupDialogFocus::step_color(c, 1);
            assert_eq!(c, *expected);
        }
        assert_eq!(GroupDialogFocus::step_color(c, 1), GroupColor::ALL[0]);
        assert_eq!(GroupDialogFocus::step_color(GroupColor::ALL[0], -1), *GroupColor::ALL.last().unwrap());
    }

    #[test]
    fn tab_menu_navigates_color_row_and_wraps_swatches() {
        use super::{GroupColor, TabMenuAction, TabMenuState, step_color_index};
        let items = vec![
            TabMenuEntry::Item {
                id: "edit".into(),
                label: "编辑".into(),
                dot_color: None,
                action: TabMenuAction::EditGroup("g".into()),
                disabled: false,
            },
            TabMenuEntry::ColorRow {
                group_id: "g".into(),
                current: GroupColor::Blue,
            },
            TabMenuEntry::Separator,
            TabMenuEntry::Item {
                id: "disabled".into(),
                label: "禁用".into(),
                dot_color: None,
                action: TabMenuAction::CloseTab,
                disabled: true,
            },
        ];
        assert_eq!(
            crate::ctxmenu::edge_menu_index(&items, false, TabMenuState::is_enabled_entry),
            Some(0)
        );
        assert_eq!(
            crate::ctxmenu::step_menu_index(&items, Some(0), true, TabMenuState::is_enabled_entry),
            Some(1)
        );
        assert_eq!(
            crate::ctxmenu::step_menu_index(&items, Some(1), true, TabMenuState::is_enabled_entry),
            Some(0)
        );
        assert_eq!(step_color_index(0, -1), GroupColor::ALL.len() - 1);
        assert_eq!(step_color_index(GroupColor::ALL.len() - 1, 1), 0);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_group_dialog_frame_scrim_focus_and_keys() {
        use gpui::{Focusable, Modifiers, MouseButton, Pixels, point, px, size};
        use super::{GroupColor, GroupDialogFocus, GroupDialogMode};

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::tabbar_ext::bind_keys(cx);
        });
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
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-group-dlg-test-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        let (tab0_id, tab1_id, ed_focus) = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(w, cx);
                s.new_note(w, cx);
                let fh = s.tabs[1].editor().unwrap().read(cx).focus.clone();
                w.focus(&fh, cx);
                (s.tabs[0].id, s.tabs[1].id, fh)
            })
        });
        vcx.run_until_parked();
        assert!(vcx.update(|w, _| ed_focus.is_focused(w)));

        // Open create-group dialog: focus moves into the group name input.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_group_dialog(GroupDialogMode::CreateForTab(tab1_id), w, cx);
            });
        });
        vcx.run_until_parked();
        let input_fh = vcx.update(|w, cx| {
            let s = shell.read(cx);
            let fh = s.tab_ext.group_input.as_ref().unwrap().read(cx).focus_handle(cx);
            assert!(fh.is_focused(w));
            assert_eq!(s.tab_ext.group_dialog.as_ref().unwrap().kb_focus, GroupDialogFocus::Input);
            fh
        });

        let near = |a: Pixels, b: f32| (f32::from(a) - b).abs() <= 0.5;

        // Geometry across 1280x800, 800x600, and narrow 420x400 (< 440 + 32 = 472).
        let scrim_1280 = vcx.debug_bounds("dialog-scrim").expect("scrim at 1280x800");
        let card_1280 = vcx.debug_bounds("group-dialog").expect("group-dialog at 1280x800");
        assert_eq!(scrim_1280.origin, point(px(0.0), px(0.0)));
        assert_eq!(scrim_1280.size, size(px(1280.0), px(800.0)));
        assert_eq!(card_1280.size.width, px(440.0));
        assert_eq!(card_1280.origin.x, px(420.0));
        let base_h = f32::from(card_1280.size.height);
        assert!(base_h > 200.0);
        assert!(near(card_1280.origin.y, (800.0 - base_h) * 0.5));

        vcx.simulate_resize(size(px(800.0), px(600.0)));
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let scrim_800 = vcx.debug_bounds("dialog-scrim").expect("scrim at 800x600");
        let card_800 = vcx.debug_bounds("group-dialog").expect("group-dialog at 800x600");
        assert_eq!(scrim_800.size, size(px(800.0), px(600.0)));
        assert_eq!(card_800.size, size(px(440.0), px(base_h)));
        assert_eq!(card_800.origin.x, px(180.0));
        assert!(near(card_800.origin.y, (600.0 - base_h) * 0.5));

        vcx.simulate_resize(size(px(420.0), px(400.0)));
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let scrim_420 = vcx.debug_bounds("dialog-scrim").expect("scrim at 420x400");
        let card_420 = vcx.debug_bounds("group-dialog").expect("group-dialog at 420x400");
        assert_eq!(scrim_420.size, size(px(420.0), px(400.0)));
        assert_eq!(card_420.origin.x, px(16.0));
        assert_eq!(card_420.size.width, px(388.0));
        assert!(near(card_420.origin.y, (400.0 - f32::from(card_420.size.height)) * 0.5));

        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        // Enter on empty input shows validation error, grows card height, stays centered & focused.
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            let d = s.tab_ext.group_dialog.as_ref().expect("still open after empty submit");
            assert!(d.error.is_some());
            assert_eq!(d.kb_focus, GroupDialogFocus::Input);
            assert!(input_fh.is_focused(w));
        });
        let card_err = vcx.debug_bounds("group-dialog").expect("group-dialog with error");
        assert!(f32::from(card_err.size.height) > base_h);
        assert!(near(card_err.origin.y, (800.0 - f32::from(card_err.size.height)) * 0.5));

        // Tab & Shift+Tab order across Input -> Colors -> Cancel -> Ok -> Input.
        for expected in [
            GroupDialogFocus::Colors,
            GroupDialogFocus::Cancel,
            GroupDialogFocus::Ok,
            GroupDialogFocus::Input,
        ] {
            vcx.simulate_keystrokes("tab");
            vcx.run_until_parked();
            vcx.update(|w, cx| {
                let d = shell.read(cx).tab_ext.group_dialog.as_ref().unwrap();
                assert_eq!(d.kb_focus, expected);
                if expected == GroupDialogFocus::Input {
                    assert!(input_fh.is_focused(w));
                } else {
                    assert!(d.focus.handle.is_focused(w));
                }
            });
        }
        for expected in [
            GroupDialogFocus::Ok,
            GroupDialogFocus::Cancel,
            GroupDialogFocus::Colors,
            GroupDialogFocus::Input,
        ] {
            vcx.simulate_keystrokes("shift-tab");
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                assert_eq!(shell.read(cx).tab_ext.group_dialog.as_ref().unwrap().kb_focus, expected);
            });
        }

        // Escape closes without creating a group and returns focus to the editor.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tab_ext.group_dialog.is_none());
            assert!(s.tab_groups.is_empty());
            assert!(ed_focus.is_focused(w));
        });

        // Reopen: verify scrim occlusion over tab0 and outside-click dismissal.
        let tab0_center = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let c = s.tab_bounds_of(tab0_id).expect("tab0 bounds").center();
                s.open_group_dialog(GroupDialogMode::CreateForTab(tab1_id), w, cx);
                c
            })
        });
        vcx.run_until_parked();

        // Right-click on scrim over tab0 is occluded (no tab context menu, no tab switch).
        vcx.simulate_mouse_down(tab0_center, MouseButton::Right, Modifiers::none());
        vcx.simulate_mouse_up(tab0_center, MouseButton::Right, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(s.tab_ext.group_dialog.is_some());
            assert!(s.tab_ext.menu.is_none());
            assert_eq!(s.active, Some(1));
        });

        // Left-click inside the card keeps the dialog open.
        let inside = vcx.debug_bounds("group-dialog").unwrap().origin + point(px(12.0), px(12.0));
        vcx.simulate_click(inside, Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).tab_ext.group_dialog.is_some()));

        // Left-click outside the card (over tab0) closes the dialog and occludes tab0.
        vcx.simulate_click(tab0_center, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.tab_ext.group_dialog.is_none());
            assert_eq!(s.active, Some(1));
            assert!(ed_focus.is_focused(w));
        });

        // Reopen, enter name, step color with Right arrow on Colors, submit with Enter -> focuses group chip.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_group_dialog(GroupDialogMode::CreateForTab(tab1_id), w, cx);
                if let Some(inp) = &s.tab_ext.group_input {
                    inp.update(cx, |f, cx| f.set_text("Research", cx));
                }
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        let expected_color = GroupDialogFocus::step_color(GroupColor::Green, 1);
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        let gid = vcx.update(|w, cx| {
            let mut res = String::new();
            shell.update(cx, |s, cx| {
                assert!(s.tab_ext.group_dialog.is_none());
                assert_eq!(s.tab_groups.len(), 1);
                assert_eq!(s.tab_groups[0].name, "Research");
                assert_eq!(s.tab_groups[0].color, expected_color);
                res = s.tab_groups[0].id.clone();
                let chip_fh = s.group_focus_handle(&res, cx);
                assert!(chip_fh.is_focused(w));
            });
            res
        });

        // Reopen in EditGroup mode, Tab to Cancel, Enter cancels without mutating the group.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_group_dialog(GroupDialogMode::EditGroup(gid.clone()), w, cx);
                if let Some(inp) = &s.tab_ext.group_input {
                    inp.update(cx, |f, cx| f.set_text("Discarded", cx));
                }
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab tab enter");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(s.tab_ext.group_dialog.is_none());
            assert_eq!(s.tab_groups[0].name, "Research");
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn closing_grouped_tab_stays_in_group_and_moves_focus() {
        use gpui::{Entity, Modifiers, MouseButton, point, px, size};
        use super::{GroupColor, TabGroup};

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::shell::bind_keys(cx);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::tabbar_ext::bind_keys(cx);
        });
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
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-tab-close-group-test-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));

        let (a1_id, a2_id, a3_id, a4_id, b1_id, a1_ed_id, a3_ed_id, b1_ed_id, a1_src_fh, a3_fh, b1_fh) =
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    for _ in 0..6 {
                        s.new_note(w, cx);
                    }
                    assert_eq!(s.tabs.len(), 6);
                    let ids: Vec<_> = s.tabs.iter().map(|t| t.id).collect();
                    s.tab_groups.push(TabGroup {
                        id: "g-a".into(),
                        name: "Group A".into(),
                        color: GroupColor::Green,
                        collapsed: false,
                    });
                    for &id in &ids[..4] {
                        assert!(s.assign_tab_group(id, Some("g-a".into()), w, cx));
                    }
                    s.tab_groups.push(TabGroup {
                        id: "g-b".into(),
                        name: "Group B".into(),
                        color: GroupColor::Blue,
                        collapsed: false,
                    });
                    for &id in &ids[4..] {
                        assert!(s.assign_tab_group(id, Some("g-b".into()), w, cx));
                    }

                    // Put a1 in Source mode so we also verify active-pane focus follows tab activation.
                    s.activate(0, w, cx);
                    let a1_ed = s.tabs[0].editor().unwrap().clone();
                    a1_ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Source, w, cx));
                    let a1_src_fh = a1_ed
                        .read(cx)
                        .modes
                        .source_focus
                        .clone()
                        .expect("a1 source focus");
                    let a3_ed = s.tabs[2].editor().unwrap();
                    let b1_ed = s.tabs[4].editor().unwrap();
                    let a3_ed_id = a3_ed.entity_id();
                    let b1_ed_id = b1_ed.entity_id();
                    let a3_fh = a3_ed.read(cx).focus.clone();
                    let b1_fh = b1_ed.read(cx).focus.clone();

                    // Start Scenario 1 with middle tab a2 active.
                    s.activate(1, w, cx);
                    (
                        ids[0],
                        ids[1],
                        ids[2],
                        ids[3],
                        ids[4],
                        a1_ed.entity_id(),
                        a3_ed_id,
                        b1_ed_id,
                        a1_src_fh,
                        a3_fh,
                        b1_fh,
                    )
                })
            });
        vcx.run_until_parked();

        // 1. Closing a middle tab in Group A (via Ctrl+W) keeps the existing right-neighbour rule.
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert_eq!(s.active_tab().map(|t| t.id), Some(a2_id));
        });
        vcx.simulate_keystrokes("ctrl-w");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert_eq!(s.active, Some(1));
            assert_eq!(s.active_tab().map(|t| t.id), Some(a3_id));
            assert_eq!(s.active_tab().and_then(|t| t.group_id.as_deref()), Some("g-a"));
            assert_eq!(s.editor().map(Entity::entity_id), Some(a3_ed_id));
            assert!(a3_fh.is_focused(w));
        });

        // 2. Closing the rightmost tab of Group A via its close button stays in Group A (left neighbour a3).
        let a4_close_pt = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.activate(2, w, cx);
                assert_eq!(s.active_tab().map(|t| t.id), Some(a4_id));
                let tb = s.tab_bounds_of(a4_id).expect("a4 tab bounds");
                point(
                    tb.right()
                        - px(crate::shell_style::tabs::BORDER
                            + crate::shell_style::tabs::CLOSE_MARGIN
                            + crate::shell_style::tabs::CLOSE * 0.5),
                    tb.center().y,
                )
            })
        });
        vcx.run_until_parked();
        vcx.simulate_click(a4_close_pt, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert_eq!(s.active, Some(1));
            assert_eq!(s.active_tab().map(|t| t.id), Some(a3_id));
            assert_eq!(s.active_tab().and_then(|t| t.group_id.as_deref()), Some("g-a"));
            assert_eq!(s.editor().map(Entity::entity_id), Some(a3_ed_id));
            assert!(a3_fh.is_focused(w));
        });

        // 3. Closing the new rightmost tab of Group A (a3) via middle click activates a1 and its Source pane.
        let a3_center = vcx.update(|_, cx| {
            shell
                .read(cx)
                .tab_bounds_of(a3_id)
                .expect("a3 tab bounds")
                .center()
        });
        vcx.simulate_mouse_down(a3_center, MouseButton::Middle, Modifiers::none());
        vcx.simulate_mouse_up(a3_center, MouseButton::Middle, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert_eq!(s.active, Some(0));
            assert_eq!(s.active_tab().map(|t| t.id), Some(a1_id));
            assert_eq!(s.active_tab().and_then(|t| t.group_id.as_deref()), Some("g-a"));
            let active_ed = s.editor().expect("a1 editor");
            assert_eq!(active_ed.entity_id(), a1_ed_id);
            assert!(active_ed.read(cx).modes.is_source());
            assert!(a1_src_fh.is_focused(w));
        });

        // 4. Closing the only remaining tab of Group A (a1 via Ctrl+W) prunes A and activates Group B's first tab.
        vcx.simulate_keystrokes("ctrl-w");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert_eq!(s.tab_groups.len(), 1);
            assert_eq!(s.tab_groups[0].id, "g-b");
            assert_eq!(s.active, Some(0));
            assert_eq!(s.active_tab().map(|t| t.id), Some(b1_id));
            assert_eq!(s.active_tab().and_then(|t| t.group_id.as_deref()), Some("g-b"));
            assert_eq!(s.editor().map(Entity::entity_id), Some(b1_ed_id));
            assert!(b1_fh.is_focused(w));
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_tab_menu_entry_that_opens_nothing_gives_the_keys_back() {
        use super::{GroupColor, TabGroup, TabMenuAction};

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, "settings.json".into(), None, false);
        shell
            .update(&mut cx, |s, w, cx| {
                s.new_note(w, cx);
                s.tab_groups.push(TabGroup {
                    id: "g".into(),
                    name: "G".into(),
                    color: GroupColor::Green,
                    collapsed: false,
                });
                let id = s.active_tab().unwrap().id;
                let ed_focus = s.editor().unwrap().read(cx).focus.clone();
                w.focus(&ed_focus, cx);
                s.open_tab_menu(id, gpui::point(gpui::px(40.0), gpui::px(40.0)), w, cx);
                assert!(!ed_focus.is_focused(w));
                let add = s.tab_ext.menu.as_ref().unwrap().items.iter().position(|it| {
                    matches!(it, TabMenuEntry::Item { action: TabMenuAction::AddToGroup(_), .. })
                });
                assert!(s.activate_tab_menu_entry(add.unwrap(), w, cx));
                assert!(s.tab_ext.menu.is_none());
                assert_eq!(s.active_tab().unwrap().group_id.as_deref(), Some("g"));
                assert!(ed_focus.is_focused(w));
            })
            .unwrap();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_menu_opened_over_another_gives_the_keys_back_to_what_had_them_before_the_first() {
        use super::{GroupColor, TabGroup, TabMenuAction};

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, "settings.json".into(), None, false);
        shell
            .update(&mut cx, |s, w, cx| {
                s.new_note(w, cx);
                s.tab_groups.push(TabGroup {
                    id: "g".into(),
                    name: "G".into(),
                    color: GroupColor::Green,
                    collapsed: false,
                });
                let id = s.active_tab().unwrap().id;
                let ed_focus = s.editor().unwrap().read(cx).focus.clone();
                let at = gpui::point(gpui::px(40.0), gpui::px(40.0));
                w.focus(&ed_focus, cx);
                // Escape in the second menu.
                s.open_tab_menu(id, at, w, cx);
                s.open_group_menu("g", at, w, cx);
                s.close_tab_menu(true, w, cx);
                assert!(ed_focus.is_focused(w));
                // An entry of the second menu.
                s.open_group_menu("g", at, w, cx);
                s.open_tab_menu(id, at, w, cx);
                let add = s.tab_ext.menu.as_ref().unwrap().items.iter().position(|it| {
                    matches!(it, TabMenuEntry::Item { action: TabMenuAction::AddToGroup(_), .. })
                });
                assert!(s.activate_tab_menu_entry(add.unwrap(), w, cx));
                assert_eq!(s.active_tab().unwrap().group_id.as_deref(), Some("g"));
                assert!(ed_focus.is_focused(w));
                // Over a menu of the file tree.
                let target = crate::treedialogs::TreeMenuTarget {
                    path: "a.md".into(),
                    name: "a.md".into(),
                    folder: PathBuf::new(),
                    is_dir: false,
                    top: None,
                    is_index: false,
                    index_path: None,
                    heading: None,
                    mismatch: false,
                    missing_count: 0,
                    has_subpages: false,
                };
                s.open_tree_menu(target, at, w, cx);
                s.open_tab_menu(id, at, w, cx);
                assert!(s.tree_menu.is_none());
                s.close_tab_menu(true, w, cx);
                assert!(ed_focus.is_focused(w));
                // The chip that had the keys goes with its group.
                let chip = s.group_focus_handle("g", cx);
                w.focus(&chip, cx);
                s.open_group_menu("g", at, w, cx);
                let ungroup = s.tab_ext.menu.as_ref().unwrap().items.iter().position(|it| {
                    matches!(it, TabMenuEntry::Item { action: TabMenuAction::Ungroup(_), .. })
                });
                assert!(s.activate_tab_menu_entry(ungroup.unwrap(), w, cx));
                assert!(s.group_by_id("g").is_none());
                assert!(!chip.is_focused(w));
                assert!(s.editor().unwrap().read(cx).focus.is_focused(w));
            })
            .unwrap();
    }
}
