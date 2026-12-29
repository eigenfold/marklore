//! Document outline panel (`大纲`) matching Electron's `src/outline.js` and
//! `src/layout.css` (`#outline`), using `uniform_list` virtualization (as `tree.rs`)
//! and zero per-frame animations in rows so scrolling stays composited.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, KeyBinding, MouseButton, StyleRefinement,
    UniformListScrollHandle, Window, actions, div, px,
};
use marklore_core::edit::{Flat, TextPath};
use marklore_core::outline::OutlineItem;
#[cfg(feature = "shot")]
use marklore_core::outline::heading_ancestors;

use crate::ctxmenu::{ListEdge, ListStep};
use crate::editor::Editor;
use crate::icons::{self, Icon};
use crate::indexrow::{Disclosure, HierarchyList, HierarchyRow, RowRole};
use crate::indexview::IndexSlot;
use crate::shell::Shell;
use crate::shell_style::{outline as ocss, sidebar as css, ui_font};
use crate::textblock::{Formulas, InlineLabel, TextStyle};

type OnSelect = Rc<dyn Fn(usize, TextPath, &mut Window, &mut App)>;
type OnEscape = Rc<dyn Fn(&mut Window, &mut App)>;

actions!(
    outline,
    [
        OutlineUp,
        OutlineDown,
        OutlineHome,
        OutlineEnd,
        OutlineActivate,
        OutlineFoldActivate,
        OutlineFoldActivateAll,
        OutlineTab,
        OutlineShiftTab,
        OutlineEscape,
    ]
);

struct OutlineKeysBound;
impl gpui::Global for OutlineKeysBound {}

#[cfg(feature = "shot")]
static OUTLINE_RENDER_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "shot")]
pub(crate) fn outline_render_count() -> u64 {
    OUTLINE_RENDER_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn bind_keys(cx: &mut App) {
    if cx.has_global::<OutlineKeysBound>() {
        return;
    }
    cx.set_global(OutlineKeysBound);
    let list_ctx = Some("OutlineList");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", OutlineUp, list_ctx),
        KeyBinding::new("down", OutlineDown, list_ctx),
        KeyBinding::new("home", OutlineHome, list_ctx),
        KeyBinding::new("end", OutlineEnd, list_ctx),
        KeyBinding::new("enter", OutlineActivate, list_ctx),
        KeyBinding::new("space", OutlineActivate, list_ctx),
        KeyBinding::new("tab", OutlineTab, list_ctx),
        KeyBinding::new("shift-tab", OutlineShiftTab, list_ctx),
        KeyBinding::new("escape", OutlineEscape, list_ctx),
    ]);
    let fold_ctx = Some("OutlineFoldButton");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("enter", OutlineFoldActivate, fold_ctx),
        KeyBinding::new("space", OutlineFoldActivate, fold_ctx),
        KeyBinding::new("shift-enter", OutlineFoldActivateAll, fold_ctx),
        KeyBinding::new("shift-space", OutlineFoldActivateAll, fold_ctx),
        KeyBinding::new("tab", OutlineTab, fold_ctx),
        KeyBinding::new("shift-tab", OutlineShiftTab, fold_ctx),
        KeyBinding::new("escape", OutlineEscape, fold_ctx),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutlineNavKey {
    Up,
    Down,
    Home,
    End,
}

impl OutlineNavKey {
    fn to_step(self, has_anchor: bool) -> ListStep {
        match self {
            Self::Home => ListStep::Edge(false),
            Self::End => ListStep::Edge(true),
            Self::Down if has_anchor => ListStep::By(1),
            Self::Up if has_anchor => ListStep::By(-1),
            Self::Down | Self::Up => ListStep::Edge(false),
        }
    }
}

fn project_outline_rows(items: &[OutlineItem]) -> Vec<HierarchyRow> {
    items
        .iter()
        .enumerate()
        .map(|(ix, it)| {
            let id = if it.id.is_empty() { format!("outline:{ix}") } else { it.id.clone() };
            let key = format!("{ix}:{}:{id}", it.depth);
            HierarchyRow::node(id, key.clone(), it.depth, Disclosure::None, (!it.is_anchor).then_some(key), RowRole::Item)
        })
        .collect()
}

pub(crate) fn math_block_display_label(tex: &str, fallback: &str) -> String {
    let formatted = marklore_math::layout(tex, true)
        .ok()
        .map(|f| marklore_core::ctxanchor::format_block_label(&f.plain_text()))
        .unwrap_or_default();
    if formatted.is_empty() {
        fallback.to_string()
    } else {
        formatted
    }
}

pub(crate) fn resolve_outline_math_labels(items: &Rc<Vec<OutlineItem>>) -> Rc<Vec<OutlineItem>> {
    if !items.iter().any(|it| it.anchor_math.is_some()) {
        return items.clone();
    }
    let mut resolved = (**items).clone();
    for item in &mut resolved {
        if let Some(tex) = item.anchor_math.take() {
            item.label = math_block_display_label(&tex, &item.id);
        }
    }
    Rc::new(resolved)
}

pub struct OutlineView {
    items: Rc<Vec<OutlineItem>>,
    hierarchy: HierarchyList,
    #[allow(dead_code)]
    heading_indices: Vec<usize>,
    current: Option<usize>,
    pinned: Option<usize>,
    focused: Option<usize>,
    following: bool,
    /// Electron `sawOffscreen` / `cameBackInView`: after the reader scrolls the
    /// panel by hand, following resumes once the marked entry went out of the
    /// panel's view and came back into it.
    saw_offscreen: bool,
    came_back: bool,
    /// Row height of the last render, for `in_view`.
    row_h: Cell<f32>,
    scroll: UniformListScrollHandle,
    on_select: OnSelect,
    on_escape: OnEscape,
    /// The note's text style and formula cache, for rows drawn with their
    /// formatting (`OutlineItem::rich`).
    style: TextStyle,
    formulas: Formulas,
    list_focus: RefCell<Option<FocusHandle>>,
    expand_focus: RefCell<Option<FocusHandle>>,
    collapse_focus: RefCell<Option<FocusHandle>>,
    focus_subs: Vec<gpui::Subscription>,
}

impl OutlineView {
    pub fn new(on_select: OnSelect, on_escape: OnEscape, style: TextStyle) -> Self {
        Self {
            items: Rc::new(Vec::new()),
            hierarchy: HierarchyList::default(),
            heading_indices: Vec::new(),
            current: None,
            pinned: None,
            focused: None,
            following: true,
            saw_offscreen: false,
            came_back: false,
            row_h: Cell::new(crate::shell_style::ui_scale().row_h),
            scroll: UniformListScrollHandle::default(),
            on_select,
            on_escape,
            style,
            formulas: Formulas::default(),
            list_focus: RefCell::new(None),
            expand_focus: RefCell::new(None),
            collapse_focus: RefCell::new(None),
            focus_subs: Vec::new(),
        }
    }

    pub(crate) fn has_any_focus(&self, window: &Window) -> bool {
        self.list_focus.borrow().as_ref().is_some_and(|f| f.is_focused(window))
            || self.expand_focus.borrow().as_ref().is_some_and(|f| f.is_focused(window))
            || self.collapse_focus.borrow().as_ref().is_some_and(|f| f.is_focused(window))
    }

    pub(crate) fn list_focus_handle(&self, cx: &App) -> FocusHandle {
        self.list_focus
            .borrow_mut()
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0))
            .clone()
    }

    pub(crate) fn fold_focus_handle(&self, expand: bool, cx: &App) -> FocusHandle {
        let cell = if expand { &self.expand_focus } else { &self.collapse_focus };
        cell.borrow_mut()
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0))
            .clone()
    }

    fn reset_following(&mut self) {
        self.following = true;
        self.saw_offscreen = false;
        self.came_back = false;
    }

    #[cfg(feature = "shot")]
    pub(crate) fn scroll_offset_y(&self) -> f32 {
        -f32::from(self.scroll.0.borrow().base_handle.offset().y)
    }

    /// Scrolls the panel in one step, without a wheel's easing.
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn scroll_to_offset_y(&self, y: f32) {
        self.scroll.0.borrow().base_handle.set_offset(gpui::point(px(0.0), px(-y)));
    }

    /// Whether entry `ix` shows whole in the panel (Electron `inView`).
    fn in_view(&self, ix: usize) -> bool {
        let state = self.scroll.0.borrow();
        let height = f32::from(state.base_handle.bounds().size.height);
        if height <= 0.0 {
            return false;
        }
        let row_h = self.row_h.get();
        let top = ix as f32 * row_h + f32::from(state.base_handle.offset().y);
        top >= -1.0 && top + row_h <= height + 1.0
    }

    /// Electron `syncManualScroll`.
    fn sync_manual_scroll(&mut self) {
        let shown = match self.active_index() {
            None => f32::from(self.scroll.0.borrow().base_handle.offset().y) >= 0.0,
            Some(ix) => self.in_view(ix),
        };
        if !shown {
            self.saw_offscreen = true;
            self.came_back = false;
        } else if self.saw_offscreen {
            self.came_back = true;
        }
    }

    pub fn set_items(&mut self, items: Rc<Vec<OutlineItem>>, reset: bool, cx: &mut Context<Self>) {
        let items = resolve_outline_math_labels(&items);
        let same_labels = self.items.len() == items.len()
            && self.items.iter().zip(items.iter()).all(|(a, b)| {
                a.level == b.level
                    && a.depth == b.depth
                    && a.label == b.label
                    && a.id == b.id
                    && a.is_anchor == b.is_anchor
                    && a.is_index_entry == b.is_index_entry
            });
        let same_all = same_labels && *self.items == *items;
        if same_all && !reset {
            return;
        }
        self.items = items;
        self.hierarchy = HierarchyList::uniform(self.scroll.clone(), project_outline_rows(&self.items));
        self.heading_indices = heading_indices(&self.items);
        if reset || !same_labels {
            self.pinned = None;
            self.current = None;
            self.focused = None;
            self.reset_following();
            self.hierarchy.scroll_to_top();
        } else {
            self.pinned = self.pinned.filter(|&p| p < self.hierarchy.len());
            self.focused = self.focused.filter(|&f| f < self.hierarchy.len());
        }
        cx.notify();
    }

    pub fn set_spy_current(&mut self, spy_ix: Option<usize>, cx: &mut Context<Self>) {
        if self.pinned.is_some() {
            return;
        }
        if self.current == spy_ix {
            return;
        }
        // The note scrolled: following resumes once the marked entry came
        // back into the panel's view (Electron `spy`).
        if !self.following && self.came_back && self.current.is_some_and(|ix| self.in_view(ix)) {
            self.reset_following();
        }
        self.current = spy_ix;
        if !self.following {
            self.sync_manual_scroll();
        } else if let Some(ix) = spy_ix {
            self.hierarchy.reveal_index(ix);
        }
        cx.notify();
    }

    pub fn pin_and_select(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(ix).cloned() else {
            return;
        };
        self.pinned = Some(ix);
        self.current = Some(ix);
        self.focused = Some(ix);
        self.reset_following();
        self.hierarchy.reveal_index(ix);
        // Deferred: the shell may be mid-update (a script step, a key binding).
        let on_select = self.on_select.clone();
        window.defer(cx, move |window, cx| on_select(ix, item.path, window, cx));
        cx.notify();
    }

    pub(crate) fn move_focus(&mut self, key: OutlineNavKey, cx: &mut Context<Self>) {
        let anchor = self.focused.or_else(|| self.active_index());
        let Some(next) = self
            .hierarchy
            .step_and_reveal(anchor, key.to_step(anchor.is_some()), ListEdge::Clamp)
        else {
            return;
        };
        self.focused = Some(next);
        self.following = false;
        self.sync_manual_scroll();
        cx.notify();
    }

    fn ensure_focused_and_reveal(&mut self) {
        let anchor = self.focused.or_else(|| self.active_index()).filter(|&i| i < self.hierarchy.len());
        let step = anchor.map_or(ListStep::Edge(false), |_| ListStep::By(0));
        self.focused = self.hierarchy.step_and_reveal(anchor, step, ListEdge::Clamp);
    }

    pub(crate) fn activate_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self
            .focused
            .or_else(|| self.active_index())
            .filter(|&i| i < self.items.len())
        else {
            return;
        };
        self.pin_and_select(ix, window, cx);
    }

    pub(crate) fn handle_row_key(
        &mut self,
        ix: usize,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if matches!(key, "enter" | "space") {
            self.pin_and_select(ix, window, cx);
            true
        } else {
            false
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn focused_row(&self) -> Option<usize> {
        self.focused
    }

    #[cfg(feature = "shot")]
    pub(crate) fn focus_list_for_script(&mut self, cx: &mut Context<Self>) -> FocusHandle {
        self.ensure_focused_and_reveal();
        cx.notify();
        self.list_focus_handle(cx)
    }

    pub fn release_pin(&mut self, cx: &mut Context<Self>) -> bool {
        if self.pinned.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }

    #[cfg(feature = "shot")]
    pub fn items(&self) -> &[OutlineItem] {
        &self.items
    }

    pub fn active_index(&self) -> Option<usize> {
        self.pinned.or(self.current)
    }

    #[cfg(feature = "shot")]
    pub fn pinned(&self) -> Option<usize> {
        self.pinned
    }

    #[cfg(feature = "shot")]
    pub fn heading_path(&self) -> Vec<String> {
        heading_ancestors(&self.items, self.active_index())
            .into_iter()
            .filter_map(|ix| self.items.get(ix).map(|it| it.label.clone()))
            .collect()
    }
}

impl Render for OutlineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "shot")]
        OUTLINE_RENDER_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        bind_keys(cx);
        let p = crate::theme::palette();
        let nc = crate::theme::nav_chrome();
        if self.items.is_empty() {
            if let Some(fh) = self.list_focus.borrow().as_ref() {
                let _ = fh.clone().tab_stop(false);
                if fh.is_focused(window) {
                    let on_escape = self.on_escape.clone();
                    window.defer(cx, move |window, cx| on_escape(window, cx));
                }
            }
            let sm = crate::shell_style::ui_scale().sm;
            return div()
                .size_full()
                .px(px(crate::shell_style::space::S2))
                .py(px(crate::shell_style::space::S2))
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .text_color(p.muted)
                .child(marklore_core::i18n::t("暂无标题"))
                .into_any_element();
        }

        let list_focus = self
            .list_focus_handle(cx)
            .tab_stop(!self.items.is_empty())
            .tab_index(0);
        if self.focus_subs.is_empty() {
            let fh = list_focus.clone();
            self.focus_subs.push(cx.on_focus(&fh, window, |this, _, cx| {
                this.ensure_focused_and_reveal();
                cx.notify();
            }));
            self.focus_subs.push(cx.on_blur(&fh, window, |_, _, cx| {
                cx.notify();
            }));
        }
        let list_focused = list_focus.is_focused(window);
        let focused_row = list_focused.then_some(self.focused).flatten();

        let ui = crate::shell_style::ui_scale();
        let nav_size = ui.sm.size;
        let row_h = ui.row_h;
        self.row_h.set(row_h);
        let nested = self.items.iter().any(|i| i.depth > 0);
        let active = self.active_index();
        let items = self.items.clone();
        let view = cx.entity();
        let mut label_style = self.style.clone();
        label_style.font = ui_font(cx);
        label_style.font.weight = css::ROW_WEIGHT;
        label_style.size = px(nav_size);
        label_style.line_height = ui.sm.line_height / ui.sm.size;
        label_style.code_bg = p.inline_code_bg;
        let formulas = self.formulas.clone();

        let view_weak = view.downgrade();
        let on_scroll_hook: crate::smooth_scroll::OnScrollHook = Rc::new(move |_, cx| {
            let _ = view_weak.update(cx, |this, _| {
                this.following = false;
                this.sync_manual_scroll();
            });
        });
        let hierarchy = self.hierarchy.clone();
        let wrap = div()
            .id("outline-list-wrap")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&list_focus)
            .key_context("OutlineList")
            .on_action(cx.listener(|this, _: &OutlineUp, _, cx| {
                this.move_focus(OutlineNavKey::Up, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &OutlineDown, _, cx| {
                this.move_focus(OutlineNavKey::Down, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &OutlineHome, _, cx| {
                this.move_focus(OutlineNavKey::Home, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &OutlineEnd, _, cx| {
                this.move_focus(OutlineNavKey::End, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &OutlineActivate, window, cx| {
                this.activate_focused(window, cx);
                cx.stop_propagation();
            }))
            .on_action(|_: &OutlineTab, window, cx| {
                window.focus_next(cx);
                window.refresh();
                cx.stop_propagation();
            })
            .on_action(|_: &OutlineShiftTab, window, cx| {
                window.focus_prev(cx);
                window.refresh();
                cx.stop_propagation();
            })
            .on_action(cx.listener(|this, _: &OutlineEscape, window, cx| {
                let on_escape = this.on_escape.clone();
                on_escape(window, cx);
                cx.stop_propagation();
            }))
            .on_scroll(cx.listener(|this, _, _, _| {
                this.following = false;
                this.sync_manual_scroll();
            }));

        self.hierarchy
            .mount_uniform(
                wrap,
                "outline-list",
                "outline-list-smooth",
                Some(on_scroll_hook),
                move |range, _, _cx| {
                    range
                        .map(|ix| {
                            let item = &items[ix];
                            let is_current = active == Some(ix);
                            let is_focused_row = focused_row == Some(ix);
                            let indent = hierarchy.row_indent_px(ix, ocss::INDENT_BASE, ocss::INDENT_STEP, None);
                            let weight = css::ROW_WEIGHT;
                            let text_color = if is_current {
                                p.accent
                            } else if item.is_anchor {
                                p.muted
                            } else if nested && item.depth == 0 {
                                nc.outline_top
                            } else if item.depth >= 2 {
                                nc.outline_deep
                            } else {
                                p.muted
                            };
                            let entity = view.clone();
                            let element = div()
                                .id(("outline-row", ix))
                                .relative()
                                .w_full()
                                .h(px(row_h))
                                .pl(px(indent))
                                .pr(px(ocss::ROW_RIGHT))
                                .py(px(ocss::ROW_Y))
                                .rounded(px(css::RADIUS))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(crate::shell_style::space::S1))
                                .text_size(px(ui.sm.size))
                                .line_height(px(ui.sm.line_height))
                                .font_weight(weight)
                                .text_color(text_color)
                                .tooltip(crate::tooltip::Tooltip::text(item.label.clone()))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, window, cx| {
                                    entity.update(cx, |v, cx| v.pin_and_select(ix, window, cx));
                                })
                                .when(is_focused_row, |d| {
                                    d.child(
                                        crate::shell_style::focus::ring(css::RADIUS, crate::shell_style::focus::Kind::Row),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(crate::shell_style::space::S1))
                                        .overflow_hidden()
                                        .when(item.is_anchor, |d| {
                                            d.child(
                                                div()
                                                    .flex_none()
                                                    .text_size(px(ui.xs.size))
                                                    .opacity(0.75)
                                                    .child("◇"),
                                            )
                                        })
                                        .child(match &item.rich {
                                            // Formatting, code and formulas drawn (`renderHeadingLabel`).
                                            Some(rich) => div().flex_1().min_w_0().overflow_hidden().child(InlineLabel {
                                                flat: Flat::from_inlines(rich),
                                                hits: Vec::new(),
                                                hit_bg: p.hover,
                                                style: label_style.clone(),
                                                formulas: formulas.clone(),
                                                wrap: false,
                                            }),
                                            None => div()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(item.label.clone()),
                                        }),
                                )
                                .when(item.count > 0, |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .px(px(crate::shell_style::space::S1))
                                            .rounded(px(crate::shell_style::radius::PILL))
                                            .bg(p.backlink_badge_bg)
                                            .text_color(p.backlink_badge_fg)
                                            .text_size(px(ui.xs.size))
                                            .line_height(px(ui.xs.line_height))
                                            .font_features(crate::shell_style::tabular_nums())
                                            .child(item.count.to_string()),
                                    )
                                });
                            let idle = if is_current || is_focused_row {
                                p.hover
                            } else {
                                gpui::transparent_black()
                            };
                            crate::motion::HoverTint {
                                id: ("outline-row-tint", ix).into(),
                                element: element.bg(idle),
                                idle,
                                hover: p.hover,
                                pressed: None,
                                // `[aria-current]` keeps its accent on hover.
                                text: (!is_current).then_some((text_color, p.ink)),
                                text_fade: false,
                                timing: (crate::motion::BUTTON_TINT, crate::motion::EASE, crate::motion::EASE),
                                on_hover: |_: &bool, _: &mut Window, _: &mut App| {},
                            }.into_any_element()
                        })
                        .collect()
                },
            )
            .into_any_element()
    }
}

/// Renders the `大纲` panel section inside a left or right dock.
pub(super) fn outline_panel_section(
    view: Entity<OutlineView>,
    header_left: f32,
    header_right: f32,
    stacked_second: bool,
    ui: crate::shell_style::UiScale,
) -> AnyElement {
    let p = crate::theme::palette();
    let outline_header = marklore_core::i18n::t("大纲");
    #[cfg(feature = "shot")]
    crate::script::i18n::record_chrome("outline:header", outline_header);
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .px(px(css::PANEL_X))
        .pt(px(css::PANEL_TOP))
        .pb(px(css::PANEL_BOTTOM))
        .gap(px(css::GAP))
        .when(stacked_second, |d| d.border_t_1().border_color(p.line))
        .child(
            div()
                .id("outline-header")
                .group("outline-header")
                .h(px(ui.control_h))
                .flex_none()
                .flex()
                .items_center()
                .pl(px(header_left))
                .pr(px(header_right))
                .gap(px(ui.header_tracking))
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(ui.header_tracking))
                        .text_size(px(ui.xs.size))
                        .font_weight(css::HEADER_WEIGHT)
                        .text_color(p.muted)
                        .when(marklore_core::i18n::is_en(), |d| d.child(outline_header))
                        .when(!marklore_core::i18n::is_en(), |d| {
                            d.children(outline_header.chars().map(|c| c.to_string()))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .child(FoldButton {
                            view: view.clone(),
                            id: "outline-expand",
                            icon: Icon::FoldExpand,
                        })
                        .child(FoldButton {
                            view: view.clone(),
                            id: "outline-collapse",
                            icon: Icon::FoldCollapse,
                        }),
                ),
        )
        // Cached: a frame of the note scrolling reuses the panel as drawn;
        // it renders again only when it is notified (a new current entry).
        .child(view.cached(StyleRefinement::default().flex_1().min_h_0().w_full()))
        .into_any_element()
}

pub(crate) fn expand_tooltip(state: crate::sectionfold::OutlineFoldState) -> String {
    match state.too_large_count {
        Some(count) if state.is_index => {
            marklore_core::i18n::tf!("展开一层（下一层有 {count} 项，请到子目录里展开）", count => count)
        }
        Some(count) => marklore_core::i18n::tf!("展开一层（下一层有 {count} 项，请分别展开）", count => count),
        None => marklore_core::i18n::t("展开一层（Alt+Shift+]）").to_string(),
    }
}

/// The header's fold buttons (`#outline-expand`, `#outline-collapse`). Electron
/// enables them only in Read mode (`noteFoldState`: `active.mode !== "read"`
/// disables them); in Read mode they unfold and fold a level of sections,
/// Shift+click on the second folds them all (`sectionfold.rs`). They show on
/// header hover or focus (DESIGN audit item 17), dimmed while disabled.
#[derive(IntoElement)]
struct FoldButton {
    view: Entity<OutlineView>,
    id: &'static str,
    icon: Icon,
}

impl RenderOnce for FoldButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        bind_keys(cx);
        let p = crate::theme::palette();
        let expand = self.id == "outline-expand";
        let state = crate::sectionfold::outline_fold_state();
        let enabled = if expand { state.can_expand } else { state.can_collapse };
        let tip: gpui::SharedString = if expand {
            expand_tooltip(state).into()
        } else {
            marklore_core::i18n::t("折叠一层（Alt+Shift+[，Shift+点击全部折叠）").into()
        };
        let shown = if enabled { 1.0 } else { crate::shell_style::tabs::DISABLED_OPACITY };
        let fh = self
            .view
            .read(cx)
            .fold_focus_handle(expand, cx)
            .tab_stop(enabled)
            .tab_index(0);
        if !enabled && fh.is_focused(window) {
            let other_enabled = if expand { state.can_collapse } else { state.can_expand };
            let ov = self.view.read(cx);
            if other_enabled {
                let next = ov.fold_focus_handle(!expand, cx);
                window.defer(cx, move |w, cx| w.focus(&next, cx));
            } else if !ov.items.is_empty() {
                let next = ov.list_focus_handle(cx);
                window.defer(cx, move |w, cx| w.focus(&next, cx));
            } else {
                let on_escape = ov.on_escape.clone();
                window.defer(cx, move |w, cx| on_escape(w, cx));
            }
        }
        let is_focused = enabled && fh.is_focused(window);
        let view_esc = self.view.clone();
        icons::compact_icon_box(self.id, self.icon, p.ink)
            .relative()
            .track_focus(&fh)
            .key_context("OutlineFoldButton")
            .opacity(if is_focused { shown } else { 0.0 })
            .group_hover("outline-header", move |s| s.opacity(shown))
            .on_action(|_: &OutlineTab, window, cx| {
                window.focus_next(cx);
                window.refresh();
                cx.stop_propagation();
            })
            .on_action(|_: &OutlineShiftTab, window, cx| {
                window.focus_prev(cx);
                window.refresh();
                cx.stop_propagation();
            })
            .on_action(move |_: &OutlineEscape, window, cx| {
                let on_escape = view_esc.read(cx).on_escape.clone();
                on_escape(window, cx);
                cx.stop_propagation();
            })
            .when(is_focused, |d| {
                d.bg(p.hover).child(
                    crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button),
                )
            })
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .active(move |s| s.bg(p.pressed))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |ev, window, cx| {
                        let action: Box<dyn gpui::Action> = if expand {
                            Box::new(crate::modes::UnfoldLevel)
                        } else if ev.modifiers().shift {
                            Box::new(crate::modes::FoldAll)
                        } else {
                            Box::new(crate::modes::FoldLevel)
                        };
                        window.dispatch_action(action, cx);
                    })
                    .on_action(move |_: &OutlineFoldActivate, window, cx| {
                        let action: Box<dyn gpui::Action> = if expand {
                            Box::new(crate::modes::UnfoldLevel)
                        } else {
                            Box::new(crate::modes::FoldLevel)
                        };
                        window.dispatch_action(action, cx);
                        cx.stop_propagation();
                    })
                    .on_action(move |_: &OutlineFoldActivateAll, window, cx| {
                        let action: Box<dyn gpui::Action> = if expand {
                            Box::new(crate::modes::UnfoldLevel)
                        } else {
                            Box::new(crate::modes::FoldAll)
                        };
                        window.dispatch_action(action, cx);
                        cx.stop_propagation();
                    })
            })
            .tooltip(crate::tooltip::Tooltip::text(tip))
    }
}

/// Wraps one or two side-panel sections into a left or right `.dock` container.
pub(super) fn dock_container(
    viewport: f32,
    right_side: bool,
    panels: Vec<AnyElement>,
    chrome: crate::theme::ChromeColors,
    cx: &App,
) -> AnyElement {
    let overlay_max = if right_side {
        ocss::OVERLAY_MAX_RIGHT
    } else {
        css::OVERLAY_MAX
    };
    let overlay = viewport <= overlay_max;
    let theme = crate::theme::current();
    div()
        .w_full()
        .flex_none()
        .h_full()
        .flex()
        .flex_col()
        .overflow_hidden()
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
        .font(ui_font(cx))
        .bg(chrome.panel)
        .when(!overlay && !right_side, |d| d.border_r_1().border_color(chrome.line))
        .when(!overlay && right_side, |d| d.border_l_1().border_color(chrome.line))
        .children(panels)
        .into_any_element()
}

pub(super) fn toggle_button(visible: bool, ui: crate::shell_style::UiScale, cx: &Context<Shell>) -> AnyElement {
    let p = crate::theme::palette();
    let icon_color = if visible { p.accent } else { p.muted };
    let button = crate::icons::standard_icon_box_for("outline-toggle", crate::icons::Icon::Outline, icon_color, ui)
        .cursor_pointer()
        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("切换大纲")))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|s, _, window, cx| s.toggle_outline(window, cx)));
    crate::motion::button_tint(button, "outline-toggle", p.hover, p.pressed).into_any_element()
}

pub(crate) fn heading_indices(items: &[OutlineItem]) -> Vec<usize> {
    items
        .iter()
        .enumerate()
        .filter_map(|(ix, it)| (!it.is_anchor).then_some(ix))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SpyHeadingCacheKey {
    items_ptr: usize,
    items_len: usize,
    doc_rev: u64,
    blocks_len: usize,
    first_sig: Option<(bool, usize)>,
    last_sig: Option<(bool, usize)>,
}

impl SpyHeadingCacheKey {
    fn from_editor(ed: &Editor, items: &[OutlineItem]) -> Self {
        Self {
            items_ptr: items.as_ptr() as usize,
            items_len: items.len(),
            doc_rev: ed.doc_rev(),
            blocks_len: ed.doc.blocks.len(),
            first_sig: items.first().map(|it| (it.is_anchor, it.path.block)),
            last_sig: items.last().map(|it| (it.is_anchor, it.path.block)),
        }
    }
}

thread_local! {
    static SPY_HEADING_CACHE: RefCell<Vec<(SpyHeadingCacheKey, Vec<usize>)>> =
        const { RefCell::new(Vec::new()) };
}

fn with_cached_heading_indices<R>(
    key: SpyHeadingCacheKey,
    items: &[OutlineItem],
    f: impl FnOnce(&[usize]) -> R,
) -> R {
    SPY_HEADING_CACHE.with(|cache| {
        {
            let entries = cache.borrow();
            if let Some((_, indices)) = entries.iter().rfind(|(k, _)| *k == key) {
                return f(indices);
            }
        }
        let indices = heading_indices(items);
        let result = f(&indices);
        let mut entries = cache.borrow_mut();
        if !entries.iter().any(|(k, _)| *k == key) {
            if entries.len() >= 4 {
                entries.remove(0);
            }
            entries.push((key, indices));
        }
        result
    })
}

/// Binary-searches `items` using precomputed `heading_indices` for the last
/// shown heading whose top is at or above the reading line, a little below
/// where a jump lands a heading. At the end of a note that scrolls, that is the
/// last one, which may be unable to reach the line.
pub(crate) fn compute_spy_current_with_headings(
    ed: &Editor,
    items: &[OutlineItem],
    heading_indices: &[usize],
) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let view = ed.list.viewport_bounds();
    if view.size.height <= px(0.0) {
        return None;
    }
    let reading_line = view.origin.y + ed.block_jump_inset() + px(crate::shell_style::space::S2);
    let scroll_top = ed.list.logical_scroll_top();
    let scrolled = scroll_top.item_ix > 0 || scroll_top.offset_in_item > px(0.0);
    let at_end = scrolled && ed.is_at_doc_bottom(view);
    if ed.is_index_view() {
        let Some(ix) = ed.index_view.as_ref() else {
            return None;
        };
        let passed = items.partition_point(|item| {
            if at_end {
                return true;
            }
            let slot_ix = item.path.block;
            if let Some(b) = ed.list.bounds_for_item(slot_ix) {
                let top_inset = if slot_ix == 0 { ed.note_top_inset } else { px(0.0) };
                let top_pad = match ix.slots.get(slot_ix) {
                    Some(IndexSlot::Prose { space_above, .. }) => px(*space_above),
                    Some(IndexSlot::Entry(r)) if r.level == 1 && r.first_top_in_run => {
                        px(crate::shell_style::space::S2)
                    }
                    _ => px(0.0),
                };
                return b.origin.y + top_inset + top_pad <= reading_line;
            }
            slot_ix < scroll_top.item_ix
        });
        return (passed > 0).then(|| passed - 1);
    }
    let passed = heading_indices.partition_point(|&ix| {
        if at_end {
            return true;
        }
        let item = &items[ix];
        // A section folded away has no height: its headings pass with its end.
        let folded = ed.folded_away(item.path.block);
        if !folded && let Some((b, _)) = ed.painted.get(&item.path) {
            return b.origin.y <= reading_line;
        }
        if let Some(b) = ed.list.bounds_for_item(item.path.block) {
            if item.path.steps.is_empty() && !folded {
                let space_above = ed
                    .places
                    .get(item.path.block)
                    .map_or(0.0, |p| p.space_above);
                return b.origin.y + px(space_above) <= reading_line;
            }
            return b.bottom() <= reading_line;
        }
        item.path.block < scroll_top.item_ix
    });
    heading_indices[..passed].iter().rev().copied().find(|&ix| {
        let path = &items[ix].path;
        !ed.folded_away(path.block) && !ed.doc.is_folded_away(path)
    })
}

/// The entry of `items` to mark for where the note is scrolled, as Electron
/// `src/outline.js::spy`, except that a heading folded away is never marked:
/// the nearest shown heading above it is.
pub(crate) fn compute_spy_current(ed: &Editor, items: &[OutlineItem]) -> Option<usize> {
    if items.is_empty() || ed.is_index_view() {
        return compute_spy_current_with_headings(ed, items, &[]);
    }
    if std::ptr::eq(items, ed.outline_items.as_slice()) {
        let key = SpyHeadingCacheKey::from_editor(ed, items);
        return with_cached_heading_indices(key, items, |indices| {
            compute_spy_current_with_headings(ed, items, indices)
        });
    }
    let indices = heading_indices(items);
    compute_spy_current_with_headings(ed, items, &indices)
}

/// Per top-level block of `doc`, its outline contribution signature.
pub(crate) fn outline_flags(
    doc: &marklore_core::doc::Document,
) -> Vec<marklore_core::outline::BlockOutlineSig> {
    doc.blocks
        .iter()
        .map(|e| marklore_core::outline::block_outline_sig(&e.block))
        .collect()
}

/// Updates `flags` and `items` incrementally after an edit replacing `lo..old_hi`
/// with `lo..new_hi` when no touched or inserted block changes the outline
/// (including in-place edits inside a container whose heading paths and text
/// did not change).
pub(crate) fn splice_if_spared(
    doc: &marklore_core::doc::Document,
    flags: &mut Vec<marklore_core::outline::BlockOutlineSig>,
    items: &mut Rc<Vec<marklore_core::outline::OutlineItem>>,
    touch: Option<crate::sections::EditTouch>,
    doc_rev: u64,
) -> bool {
    let Some(t) = touch else {
        return false;
    };
    if t.rev != doc_rev
        || t.lo > t.old_hi
        || t.old_hi > flags.len()
        || t.lo > t.new_hi
        || t.new_hi > doc.blocks.len()
        || flags.len() - (t.old_hi - t.lo) + (t.new_hi - t.lo) != doc.blocks.len()
    {
        return false;
    }
    let new_sigs: Vec<marklore_core::outline::BlockOutlineSig> = (t.lo..t.new_hi)
        .map(|i| marklore_core::outline::block_outline_sig(&doc.blocks[i].block))
        .collect();
    if t.old_hi == t.new_hi {
        let spared = flags[t.lo..t.old_hi]
            .iter()
            .zip(&new_sigs)
            .all(|(old, new)| !old.opaque && !new.opaque && old.headings == new.headings);
        return spared;
    }
    if flags[t.lo..t.old_hi].iter().any(marklore_core::outline::BlockOutlineSig::affects_outline)
        || new_sigs.iter().any(marklore_core::outline::BlockOutlineSig::affects_outline)
    {
        return false;
    }
    flags.splice(t.lo..t.old_hi, new_sigs);
    let delta = t.new_hi as isize - t.old_hi as isize;
    let list = Rc::make_mut(items);
    for item in list.iter_mut() {
        if item.path.block >= t.old_hi {
            item.path.block = (item.path.block as isize + delta) as usize;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sections::EditTouch;
    use marklore_core::doc::Document;

    fn step_outline_focus(
        len: usize,
        focused: Option<usize>,
        active: Option<usize>,
        key: OutlineNavKey,
    ) -> Option<usize> {
        let rows = (0..len).map(|i| HierarchyRow::flat(i.to_string())).collect();
        let anchor = focused.or(active);
        HierarchyList::from_rows(rows).step_cursor(anchor, key.to_step(anchor.is_some()), ListEdge::Clamp)
    }

    #[test]
    fn an_edit_in_a_plain_paragraph_spares_the_outline() {
        let before = Document::open("# T\n\nOne.\n\n## A\n\nTwo.\n");
        let mut flags = outline_flags(&before);
        let mut items = Rc::new(marklore_core::outline::extract_outline(&before));
        assert_eq!(
            flags.iter().map(marklore_core::outline::BlockOutlineSig::affects_outline).collect::<Vec<_>>(),
            vec![true, false, true, false]
        );
        let after = Document::open("# T\n\nOne more.\n\n## A\n\nTwo.\n");
        assert!(splice_if_spared(&after, &mut flags, &mut items, Some(EditTouch { lo: 1, old_hi: 2, new_hi: 2, rev: 7 }), 7));
        // Another edit came since (another revision), or none was recorded.
        assert!(!splice_if_spared(&after, &mut flags, &mut items, Some(EditTouch { lo: 1, old_hi: 2, new_hi: 2, rev: 6 }), 7));
        assert!(!splice_if_spared(&after, &mut flags, &mut items, None, 7));
        // The paragraph became a heading.
        let heading = Document::open("# T\n\n## One\n\n## A\n\nTwo.\n");
        assert!(!splice_if_spared(&heading, &mut flags, &mut items, Some(EditTouch { lo: 1, old_hi: 2, new_hi: 2, rev: 7 }), 7));
        // The heading's text changed.
        let renamed = Document::open("# T\n\nOne.\n\n## B\n\nTwo.\n");
        assert!(!splice_if_spared(&renamed, &mut flags, &mut items, Some(EditTouch { lo: 2, old_hi: 3, new_hi: 3, rev: 7 }), 7));
        // Plain paragraph split / multi-line paste shifts subsequent heading blocks.
        let longer = Document::open("# T\n\nOne.\n\nNew.\n\nNew2.\n\n## A\n\nTwo.\n");
        assert!(splice_if_spared(&longer, &mut flags, &mut items, Some(EditTouch { lo: 1, old_hi: 2, new_hi: 4, rev: 7 }), 7));
        let expected = marklore_core::outline::extract_outline(&longer);
        assert_eq!(items.iter().map(|i| (&i.id, i.path.block)).collect::<Vec<_>>(),
                   expected.iter().map(|i| (&i.id, i.path.block)).collect::<Vec<_>>());
    }

    #[test]
    fn an_edit_in_a_plain_column_paragraph_spares_the_outline() {
        let col_doc = |left: &str, right: &str| {
            Document::open(&format!(
                "# Title\n\n<div class=\"columns\">\n<div class=\"column\">\n\n{left}\n\n</div>\n<div class=\"column\">\n\n{right}\n\n</div>\n</div>\n\n## After\n"
            ))
        };
        let before = col_doc("## Left\n\nLeft body.", "Right body.");
        let mut flags = outline_flags(&before);
        let mut items = Rc::new(marklore_core::outline::extract_outline(&before));
        let touch = Some(EditTouch { lo: 1, old_hi: 2, new_hi: 2, rev: 9 });
        // Typing in a plain paragraph in the other column spares the outline.
        let edited_plain = col_doc("## Left\n\nLeft body.", "Right body typed.");
        assert!(splice_if_spared(&edited_plain, &mut flags, &mut items, touch, 9));
        // Editing the heading text invalidates the outline.
        let edited_head = col_doc("## Left Renamed\n\nLeft body.", "Right body.");
        assert!(!splice_if_spared(&edited_head, &mut flags, &mut items, touch, 9));
        // Shifting a heading's path inside the column invalidates the outline.
        let shifted_head = col_doc("New intro.\n\n## Left\n\nLeft body.", "Right body.");
        assert!(!splice_if_spared(&shifted_head, &mut flags, &mut items, touch, 9));
        // Adding a heading in the plain column invalidates the outline.
        let added_head = col_doc("## Left\n\nLeft body.", "## Right\n\nRight body.");
        assert!(!splice_if_spared(&added_head, &mut flags, &mut items, touch, 9));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn typing_in_a_plain_column_paragraph_reuses_the_cached_outline() {
        use gpui::EntityInputHandler;
        use marklore_core::edit::{Caret, Step, TextPath};

        let src = "# Title\n\n<div class=\"columns\">\n<div class=\"column\">\n\n## Left\n\nLeft body.\n\n</div>\n<div class=\"column\">\n\nRight body.\n\n</div>\n</div>\n\n## After\n";
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window(
            std::path::PathBuf::new(),
            src,
            &mut cx,
            |e, _| {
                e.caret = Caret {
                    path: TextPath { block: 1, steps: vec![Step::Column(1, 0)], cell: None },
                    at: "Right body.".len(),
                };
            },
        );
        cx.run_until_parked();
        let before = cx.read(|cx| ed.read(cx).outline_items.clone());
        let win = cx.windows()[0];
        cx.update_window(win, |_, window, cx| {
            ed.update(cx, |e, cx| {
                e.replace_text_in_range(None, " typed", window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let after = cx.read(|cx| ed.read(cx).outline_items.clone());
        assert!(
            Rc::ptr_eq(&before, &after),
            "typing in a plain column paragraph rebuilt the outline"
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn typing_in_an_index_heading_refreshes_the_outline_without_rebuilding_slots() {
        use crate::indexview::{FolderInfo, LoadStatus};
        use gpui::EntityInputHandler;
        use marklore_core::edit::{Caret, TextPath};

        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window(
            std::path::PathBuf::from("outline-index-test").join("SUMMARY.md"),
            "# Index\n\n## Topic\n\n- [Page](page.md)\n",
            &mut cx,
            |e, _| {
                let mut folder = FolderInfo::new(e.index_folder_path().unwrap());
                folder.status = LoadStatus::Ready;
                folder.has_presented = true;
                e.index_view.as_mut().unwrap().folder = Some(folder);
            },
        );
        let win = cx.windows()[0];
        cx.update_window(win, |_, window, cx| {
            ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let slots_rev = cx.read(|cx| {
            let e = ed.read(cx);
            assert!(e.is_index_view() && e.editable);
            assert!(e.outline_items.iter().any(|item| item.level == 2 && item.id == "topic"));
            let ix = e.index_view.as_ref().unwrap();
            assert_eq!(ix.outline_slots_rev, ix.slots_rev);
            ix.slots_rev
        });

        cx.update_window(win, |_, window, cx| {
            ed.update(cx, |e, cx| {
                e.caret = Caret { path: TextPath::top(1), at: "Topic".len() };
                e.replace_text_in_range(None, " renamed", window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let e = ed.read(cx);
            assert_eq!(e.index_view.as_ref().unwrap().slots_rev, slots_rev);
            let heading = e.outline_items.iter().find(|item| item.level == 2 && !item.is_index_entry).unwrap();
            assert_eq!(heading.label, "Topic renamed");
            assert_eq!(heading.id, "topic-renamed");
        });
    }

    #[test]
    fn outline_math_anchors_resolve_to_rendered_unicode_never_raw_tex() {
        let src = concat!(
            "# Title\n\n",
            "<a id=\"eq-ft\"></a>\n\n",
            "$$\n\\hat{f}(\\omega) = \\int_{-\\infty}^{\\infty} f(t) e^{-i \\omega t} \\, dt \\tag{1}\n$$\n\n",
            "<a id=\"eq-parseval\"></a>\n\n",
            "$$\n\\begin{align}\n\\int_{-\\infty}^{\\infty} |f(t)|^2 \\, dt &= \\frac{1}{2\\pi} \\int_{-\\infty}^{\\infty} |\\hat{f}(\\omega)|^2 \\, d\\omega \\tag{2} \\\\\n\\|f\\|_2^2 &= \\frac{1}{2\\pi} \\|\\hat{f}\\|_2^2\n\\end{align}\n$$\n\n",
            "<a id=\"eq-bad\"></a>\n\n",
            "$$\n\\unknowncmd{x}\n$$\n"
        );
        let doc = Document::open(src);
        let raw = Rc::new(marklore_core::outline::extract_outline_with_anchors(
            &doc,
            marklore_core::outline::AnchorOutlineMode::All,
            &std::collections::HashMap::new(),
        ));
        let resolved = resolve_outline_math_labels(&raw);
        assert_eq!(resolved.len(), 3);
        for item in resolved.iter() {
            assert!(item.anchor_math.is_none());
            assert!(!item.label.contains('\\'), "raw TeX leaked: {:?}", item.label);
            assert!(!item.label.contains("\\begin"), "raw TeX leaked: {:?}", item.label);
        }
        assert!(resolved[0].label.contains("f(ω)") || resolved[0].label.contains("∫"), "got {:?}", resolved[0].label);
        assert!(resolved[1].label.contains("∫") || resolved[1].label.contains("f(t)"), "got {:?}", resolved[1].label);
        assert_eq!(resolved[2].label, "eq-bad");
    }

    #[test]
    fn rich_outline_ellipsis_cuts_overflowing_formatted_row_and_keeps_fitting_row() {
        use crate::inlinelabel::{ellipsis_cut_index, truncate_flat_with_ellipsis};
        use marklore_core::{Inline, Marks};

        let inlines = vec![
            Inline::Text {
                text: "Section ".into(),
                marks: Marks { strong: true, ..Default::default() },
            },
            Inline::Code { text: "alpha_beta".into(), marks: Marks::default() },
            Inline::Text { text: " 中文".into(), marks: Marks::default() },
            Inline::math("x^2"),
        ];
        let flat = Flat::from_inlines(&inlines);
        let measure = |at: usize| flat.text[..at].chars().count() as f32 * 10.0;

        // Fits within max_width -> None (no ellipsis).
        assert_eq!(ellipsis_cut_index(&flat.text, 500.0, 12.0, measure), None);

        // Overflows -> cuts at char boundary leaving room for ellipsis and keeps prior marks/atoms.
        let cut = ellipsis_cut_index(&flat.text, 135.0, 12.0, measure).expect("should truncate");
        assert!(flat.text.is_char_boundary(cut));
        let truncated = truncate_flat_with_ellipsis(&flat, cut);
        assert!(truncated.text.ends_with('…'));
        assert!(truncated.text.len() < flat.text.len() + '…'.len_utf8());
        assert_eq!(truncated.marks_at(0), Marks { strong: true, ..Default::default() });
        assert!(truncated.atoms.is_empty());

        // Very narrow -> cuts down to 0 and shows just "…".
        let zero_cut = ellipsis_cut_index(&flat.text, 8.0, 12.0, measure).expect("should truncate");
        assert_eq!(zero_cut, 0);
        assert_eq!(truncate_flat_with_ellipsis(&flat, zero_cut).text, "…");
    }

    #[test]
    fn outline_expand_tooltip_includes_count_when_next_level_exceeds_300() {
        use crate::sectionfold::{MAX_NEXT_ROWS, OutlineFoldState, Sections};
        use std::collections::HashSet;

        let mut heads = vec![(0usize, 1u8, "h0".to_string())];
        for k in 0..=MAX_NEXT_ROWS {
            heads.push((k + 1, 2, format!("h{}", k + 1)));
        }
        let sections = Sections::build(&heads, heads.len() + 1, |_| true);
        let folded: HashSet<String> = ["h0".to_string()].into_iter().collect();

        let state = sections.outline_fold_state(&folded);
        assert!(!state.can_expand);
        assert_eq!(state.too_large_count, Some(MAX_NEXT_ROWS + 1));
        assert_eq!(
            expand_tooltip(state),
            format!("展开一层（下一层有 {} 项，请分别展开）", MAX_NEXT_ROWS + 1)
        );
        assert_eq!(
            expand_tooltip(OutlineFoldState {
                is_index: true,
                ..state
            }),
            format!("展开一层（下一层有 {} 项，请到子目录里展开）", MAX_NEXT_ROWS + 1)
        );
        assert_eq!(
            expand_tooltip(OutlineFoldState {
                can_expand: true,
                too_large_count: None,
                ..state
            }),
            "展开一层（Alt+Shift+]）"
        );
    }

    #[test]
    fn step_outline_focus_moves_and_clamps_across_whole_list() {
        assert_eq!(step_outline_focus(0, None, None, OutlineNavKey::Down), None);
        assert_eq!(step_outline_focus(5, None, None, OutlineNavKey::Down), Some(0));
        assert_eq!(step_outline_focus(5, None, Some(2), OutlineNavKey::Down), Some(3));
        assert_eq!(step_outline_focus(5, None, Some(2), OutlineNavKey::Up), Some(1));
        assert_eq!(step_outline_focus(5, Some(0), None, OutlineNavKey::Up), Some(0));
        assert_eq!(step_outline_focus(5, Some(4), None, OutlineNavKey::Down), Some(4));
        assert_eq!(step_outline_focus(50, Some(2), None, OutlineNavKey::End), Some(49));
        assert_eq!(step_outline_focus(50, Some(49), None, OutlineNavKey::Home), Some(0));
    }

    #[test]
    fn heading_indices_cache_filters_anchors_and_invalidates_on_key_change() {
        let doc = Document::open("# Title\n\n## One\n\n<a id=\"a1\"></a>\n\nBody.\n\n## Two\n");
        let items = marklore_core::outline::extract_outline_with_anchors(
            &doc,
            marklore_core::outline::AnchorOutlineMode::All,
            &std::collections::HashMap::new(),
        );
        assert_eq!(items.len(), 3);
        assert_eq!(heading_indices(&items), vec![0, 2]);
        assert!(heading_indices(&[]).is_empty());

        let only_anchors = Document::open("<a id=\"only\"></a>\n");
        let anchor_items = marklore_core::outline::extract_outline_with_anchors(
            &only_anchors,
            marklore_core::outline::AnchorOutlineMode::All,
            &std::collections::HashMap::new(),
        );
        assert!(heading_indices(&anchor_items).is_empty());

        let mk_key = |doc_rev: u64, slice: &[OutlineItem]| SpyHeadingCacheKey {
            items_ptr: slice.as_ptr() as usize,
            items_len: slice.len(),
            doc_rev,
            blocks_len: 4,
            first_sig: slice.first().map(|it| (it.is_anchor, it.path.block)),
            last_sig: slice.last().map(|it| (it.is_anchor, it.path.block)),
        };
        let k1 = mk_key(10, &items);
        let first = with_cached_heading_indices(k1, &items, |idx| (idx.as_ptr() as usize, idx.to_vec()));
        let second = with_cached_heading_indices(k1, &items, |idx| (idx.as_ptr() as usize, idx.to_vec()));
        assert_eq!(first, second);

        let k2 = mk_key(11, &anchor_items);
        let third = with_cached_heading_indices(k2, &anchor_items, |idx| idx.to_vec());
        assert!(third.is_empty());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_outline_depth_indent_clamped_keys_offscreen_reveal_spy_and_note_fold_sync() {
        use gpui::{ListOffset, px, size};
        use std::path::PathBuf;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            std::env::temp_dir().join(format!("marklore-outline-pin-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();

        let mut note = String::from(
            "# Sole Title\n\nIntro.\n\n## `D0`\n\nBody 0.\n\n### `D1`\n\nBody 1.\n\n#### `D2`\n\nBody 2.\n\n##### `D3`\n\nBody 3.\n\n",
        );
        for i in 1..=18usize {
            note.push_str(&format!(
                "## Sec {i:02}\n\nParagraph A for section {i:02}.\n\nParagraph B for section {i:02}.\n\n"
            ));
        }
        let note_path = dir.0.join("note.md");
        std::fs::write(&note_path, &note).unwrap();
        let settings_path = dir.0.join("settings.cfg");

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::modes::bind_keys(cx);
            super::bind_keys(cx);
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
        };
        let open_note = note_path.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            let mut s = Shell::new(
                Some(open_note),
                Default::default(),
                style,
                "test-outline-pin",
                18,
                settings_path,
                window,
                cx,
            );
            s.outline_visible = true;
            s
        });
        vcx.simulate_resize(size(px(1280.0), px(360.0)));
        vcx.run_until_parked();

        // 1. Row order and fixed 28 px row height (sole leading H1 omitted; depths 0..=3).
        let total = vcx.update(|_, cx| {
            let s = shell.read(cx);
            let ov = s.outline_view.read(cx);
            let pairs: Vec<(String, usize)> = ov
                .items()
                .iter()
                .map(|it| (it.label.clone(), it.depth))
                .collect();
            assert_eq!(
                &pairs[..5],
                &[
                    ("D0".into(), 0),
                    ("D1".into(), 1),
                    ("D2".into(), 2),
                    ("D3".into(), 3),
                    ("Sec 01".into(), 0),
                ]
            );
            assert_eq!(pairs.len(), 22);
            assert_eq!(pairs.last().unwrap(), &("Sec 18".into(), 0));

            let lb = ov.scroll.0.borrow().base_handle.bounds();
            assert!(lb.size.height > px(0.0));
            let contents_h = ov
                .scroll
                .0
                .borrow()
                .last_item_size
                .expect("outline uniform_list measured")
                .contents
                .height;
            assert_eq!(contents_h, px(pairs.len() as f32 * crate::shell_style::ui_scale().row_h));
            assert!(!ov.in_view(21), "last row starts off screen in 360px window");
            pairs.len()
        });

        // 2. Keyboard traversal: clamps at 0 and len - 1, Home/End jumps, and off-screen reveal.
        vcx.update(|window, cx| {
            let ov = shell.read(cx).outline_view.clone();
            let fh = ov.update(cx, |v, cx| v.focus_list_for_script(cx));
            window.focus(&fh, cx);
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).outline_view.read(cx).focused_row()), Some(0));

        vcx.simulate_keystrokes("up");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let ov = shell.read(cx).outline_view.read(cx);
            assert_eq!(ov.focused_row(), Some(0), "Up at row 0 clamps at 0");
            assert_eq!(ov.scroll_offset_y(), 0.0);
        });

        for _ in 0..15 {
            vcx.simulate_keystrokes("down");
        }
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let ov = shell.read(cx).outline_view.read(cx);
            assert_eq!(ov.focused_row(), Some(15));
            assert!(ov.scroll_offset_y() > 0.0, "scrolled down to reveal off-screen row 15");
            assert!(ov.in_view(15));
        });

        let last = total - 1;
        vcx.simulate_keystrokes("end");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let ov = shell.read(cx).outline_view.read(cx);
            assert_eq!(ov.focused_row(), Some(last));
            assert!(ov.in_view(last));
        });

        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| shell.read(cx).outline_view.read(cx).focused_row()),
            Some(last),
            "Down at last row clamps at len - 1"
        );

        vcx.simulate_keystrokes("home");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let ov = shell.read(cx).outline_view.read(cx);
            assert_eq!(ov.focused_row(), Some(0));
            assert_eq!(ov.scroll_offset_y(), 0.0);
            assert!(ov.in_view(0));
        });

        // 3. Scroll-spy current-heading tracking and pin/release sync.
        let sec12_block = vcx.update(|_, cx| {
            let (ov, ed) = {
                let s = shell.read(cx);
                (s.outline_view.clone(), s.editor().unwrap().clone())
            };
            ov.update(cx, |ov, cx| {
                ov.reset_following();
                ov.release_pin(cx);
            });
            let block = ov.read(cx).items()[15].path.block;
            ed.update(cx, |e, cx| {
                e.list.scroll_to(ListOffset { item_ix: block, offset_in_item: px(0.0) });
                cx.notify();
            });
            block
        });
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            let ed = s.editor().unwrap().read(cx);
            let spy = compute_spy_current(ed, &ed.outline_items);
            assert_eq!(spy, Some(15), "spy tracks scrolled block {sec12_block}");
            let ov = s.outline_view.read(cx);
            assert_eq!(ov.active_index(), Some(15));
            assert!(ov.in_view(15), "following outline auto-reveals spy heading");
        });

        // 4. Fold controls kept in step with the note, visible rows preserved across note folds,
        //    and activating a folded subheading unfolds its ancestor sections.
        let d3_block = vcx.update(|window, cx| {
            let s = shell.read(cx);
            let st = crate::sectionfold::outline_fold_state();
            assert!(!st.can_expand && st.can_collapse);
            let block = s.outline_view.read(cx).items()[3].path.block;
            let collapse_fh = s.outline_view.read(cx).fold_focus_handle(false, cx);
            window.focus(&collapse_fh, cx);
            window.refresh();
            block
        });
        vcx.run_until_parked();

        // Shift+Enter on #outline-collapse dispatches FoldAll: all 22 headings remain in OutlineView,
        // fold state flips to can_expand=true, can_collapse=false, and focus hands off to #outline-expand.
        // The next frame draws the buttons again, without being asked from outside.
        vcx.simulate_keystrokes("shift-enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| w.simulate_next_frame(cx));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let s = shell.read(cx);
            let ov = s.outline_view.read(cx);
            assert_eq!(ov.items().len(), 22, "regular note folding keeps all headings visible in outline");
            let st = crate::sectionfold::outline_fold_state();
            assert!(st.can_expand && !st.can_collapse);
            assert!(ov.fold_focus_handle(true, cx).is_focused(window));
            let ed_check = s.editor().unwrap().clone();
            assert!(ed_check.update(cx, |e, _| e.hidden_blocks()[d3_block]));
        });

        // Pin & activate folded subheading D3 (index 3) from OutlineView: unfolds D0..D2 in the note.
        vcx.update(|window, cx| {
            let ov = shell.read(cx).outline_view.clone();
            let fh = ov.update(cx, |v, cx| {
                v.focused = Some(3);
                v.focus_list_for_script(cx)
            });
            window.focus(&fh, cx);
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert_eq!(s.outline_view.read(cx).pinned(), Some(3));
            let ed = s.editor().unwrap().clone();
            assert!(!ed.update(cx, |e, _| e.hidden_blocks()[d3_block]));
            let st = crate::sectionfold::outline_fold_state();
            assert!(st.can_collapse);
        });

        // 5. Direct OutlineView row painting (outside Shell's `view.cached` subscene) pins
        //    per-depth indentation `INDENT_BASE + depth * INDENT_STEP` and 28 px row stride.
        let (items, style_ov) = vcx.update(|_, cx| {
            let s = shell.read(cx);
            (
                Rc::new(s.outline_view.read(cx).items()[..4].to_vec()),
                s.style.clone(),
            )
        });
        let (direct_ov, direct_vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            let mut v = OutlineView::new(Rc::new(|_, _, _, _| {}), Rc::new(|_, _| {}), style_ov);
            v.set_items(items, true, cx);
            v
        });
        direct_vcx.simulate_resize(size(px(300.0), px(300.0)));
        direct_vcx.run_until_parked();
        direct_vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let lb = direct_ov.read(cx).scroll.0.borrow().base_handle.bounds();
            let sf = w.scale_factor();
            let code_bg = crate::theme::palette().ink.opacity(0.08);
            let mut code_quads: Vec<(f32, f32)> = w
                .painted_quads()
                .into_iter()
                .filter_map(|q| {
                    let (qx, qy) = (q.bounds.origin.x.as_f32() / sf, q.bounds.origin.y.as_f32() / sf);
                    (q.background.as_solid() == Some(code_bg)
                        && qx >= f32::from(lb.left())
                        && qx < f32::from(lb.right())
                        && qy >= f32::from(lb.top()) - 1.0
                        && qy <= f32::from(lb.bottom()) + 1.0)
                        .then_some((qx - f32::from(lb.left()), qy))
                })
                .collect();
            code_quads.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            code_quads.dedup_by(|a, b| (a.0 - b.0).abs() < 0.5 && (a.1 - b.1).abs() < 0.5);
            assert_eq!(code_quads.len(), 4, "expected 4 inline-code heading quads in outline");
            for depth in 0..=3usize {
                let expected = ocss::INDENT_BASE + (depth as f32) * ocss::INDENT_STEP;
                assert!(
                    (code_quads[depth].0 - expected).abs() < 0.75,
                    "depth {depth}: got x={}, expected {expected}",
                    code_quads[depth].0
                );
                if depth > 0 {
                    assert!(
                        ((code_quads[depth].1 - code_quads[depth - 1].1) - crate::shell_style::ui_scale().row_h).abs() < 0.75
                    );
                }
            }
        });
    }

    /// `text` in a window 500 px high, in `mode`.
    #[cfg(feature = "shot")]
    fn open_for_spy<'a>(
        cx: &'a mut gpui::TestAppContext,
        text: String,
        body_size: u16,
        mode: crate::modes::Mode,
    ) -> (Entity<Editor>, &'a mut gpui::VisualTestContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let mut style = crate::editor::state_tests::test_style();
            style.size = px(f32::from(body_size));
            Editor::from_text("Note.md".into(), text, None, style, "test", body_size, Default::default(), cx)
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(500.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
        vcx.run_until_parked();
        (ed, vcx)
    }

    /// Scrolls the note as `scroll` does, then the label of the entry marked.
    #[cfg(feature = "shot")]
    fn spy_after(
        ed: &Entity<Editor>,
        vcx: &mut gpui::VisualTestContext,
        scroll: impl FnOnce(&gpui::ListState),
    ) -> Option<String> {
        ed.update(vcx, |e, cx| {
            scroll(&e.list);
            cx.notify();
        });
        vcx.run_until_parked();
        ed.read_with(vcx, |e, _| {
            compute_spy_current(e, &e.outline_items).map(|ix| e.outline_items[ix].label.clone())
        })
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_end_of_a_note_that_scrolls_marks_its_last_heading() {
        use crate::modes::Mode;

        for mode in [Mode::Read, Mode::Edit] {
            let body = "Body.\n\n".repeat(60);
            let long = format!("# Title\n\n## First\n\n{body}## Near\n\nNear the end.\n\n## Last\n\nThe end.\n");
            let mut cx = gpui::TestAppContext::single();
            let (ed, vcx) = open_for_spy(&mut cx, long, 18, mode);
            assert_eq!(spy_after(&ed, vcx, |list| list.scroll_to_end()).as_deref(), Some("Last"), "{mode:?}");

            // All of a short note is on screen: its end says nothing about the place read.
            let short = "## First\n\n## Last\n\nThe end.\n".to_string();
            let mut cx = gpui::TestAppContext::single();
            let (ed, vcx) = open_for_spy(&mut cx, short, 18, mode);
            assert_ne!(spy_after(&ed, vcx, |list| list.scroll_to_end()).as_deref(), Some("Last"), "{mode:?}");
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_heading_jumped_to_stays_marked_after_a_small_scroll() {
        use crate::modes::Mode;

        for mode in [Mode::Read, Mode::Edit] {
            let body = "Body.\n\n".repeat(60);
            let text = format!("# Title\n\n## First\n\n{body}## Middle\n\n{body}");
            let mut cx = gpui::TestAppContext::single();
            let (ed, vcx) = open_for_spy(&mut cx, text, 18, mode);
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    let path = e.outline_items.iter().find(|i| i.label == "Middle").unwrap().path.clone();
                    e.scroll_to_outline_path(&path, w, cx);
                })
            });
            vcx.run_until_parked();
            for _ in 0..30 {
                if !ed.read_with(vcx, |e, _| e.has_outline_target()) {
                    break;
                }
                vcx.update(|w, cx| {
                    w.simulate_next_frame(cx);
                    w.refresh();
                });
                vcx.run_until_parked();
            }
            assert!(!ed.read_with(vcx, |e, _| e.has_outline_target()), "{mode:?}: the jump ended");
            let marked = spy_after(&ed, vcx, |list| list.scroll_by(px(-3.0)));
            assert_eq!(marked.as_deref(), Some("Middle"), "{mode:?}");
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_heading_folded_away_leaves_the_shown_one_above_it_marked() {
        let body = "Body.\n\n".repeat(60);
        let text = format!(
            "# Title\n\n## Top\n\n### Inner\n\nInner text.\n\n## After\n\n<details>\n<summary>More</summary>\n\n### Within\n\nText.\n\n</details>\n\n{body}"
        );
        // At this size the space above a heading is taller than the reading line is low.
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = open_for_spy(&mut cx, text, 36, crate::modes::Mode::Read);
        let (after, details) = ed.update(vcx, |e, cx| {
            let block = |label: &str| e.outline_items.iter().find(|i| i.label == label).unwrap().path.block;
            let (top, after, details) = (block("Top"), block("After"), block("Within"));
            let map = e.sections();
            let section = map.list.iter().position(|s| s.head == top).unwrap();
            e.toggle_section(section, cx);
            e.doc.set_folded(&TextPath::top(details), true);
            assert!(e.doc.is_folded_away(&e.outline_items.iter().find(|i| i.label == "Within").unwrap().path));
            (after, details)
        });
        vcx.run_until_parked();

        let to = |item_ix| gpui::ListOffset { item_ix, offset_in_item: px(0.0) };
        // The folded section ends right above the screen, the next heading is below the line.
        assert_eq!(spy_after(&ed, vcx, |list| list.scroll_to(to(after))).as_deref(), Some("Top"));
        assert!(ed.read_with(vcx, |e, _| e.folded_away(after - 1)));
        // Below the folded `<details>`, whose heading comes after "After".
        assert_eq!(spy_after(&ed, vcx, |list| list.scroll_to(to(details + 1))).as_deref(), Some("After"));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_index_note_fold_and_unfold_updates_visible_outline_rows() {
        use gpui::{px, size};
        use std::path::PathBuf;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            std::env::temp_dir().join(format!("marklore-outline-ix-fold-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        let folder = dir.0.join("Book");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("alpha.md"), "# Alpha\n").unwrap();
        std::fs::write(folder.join("beta.md"), "# Beta\n").unwrap();
        std::fs::write(folder.join("gamma.md"), "# Gamma\n").unwrap();
        let index_path = folder.join("_目录.md");
        std::fs::write(
            &index_path,
            "# Book\n\n## Part A\n\n- [Alpha](alpha.md)\n- [Beta](beta.md)\n\n## Part B\n\n- [Gamma](gamma.md)\n",
        )
        .unwrap();
        let settings_path = dir.0.join("settings.cfg");

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::modes::bind_keys(cx);
            crate::indexview::bind_keys(cx);
            super::bind_keys(cx);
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
        };
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            let mut s = Shell::new(
                Some(index_path),
                Default::default(),
                style,
                "test-outline-ix-fold",
                18,
                settings_path,
                window,
                cx,
            );
            s.outline_visible = true;
            s
        });
        vcx.simulate_resize(size(px(1280.0), px(600.0)));
        vcx.run_until_parked();

        let labels = |vcx: &mut gpui::VisualTestContext, shell: &Entity<Shell>| -> Vec<String> {
            vcx.update(|_, cx| {
                shell
                    .read(cx)
                    .outline_view
                    .read(cx)
                    .items()
                    .iter()
                    .map(|it| it.label.clone())
                    .collect()
            })
        };

        assert_eq!(
            labels(vcx, &shell),
            vec!["Part A", "Alpha", "Beta", "Part B", "Gamma"]
        );

        // Fold ## sections in the index note via #outline-collapse: folded index entries leave OutlineView.
        vcx.update(|window, cx| {
            let fh = shell.read(cx).outline_view.read(cx).fold_focus_handle(false, cx);
            window.focus(&fh, cx);
            window.refresh();
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        assert_eq!(labels(vcx, &shell), vec!["Part A", "Part B"]);
        assert!(vcx.update(|_, _| crate::sectionfold::outline_fold_state().can_expand));

        // Unfold via #outline-expand: index entries reappear in OutlineView in interleaved order.
        vcx.update(|window, cx| {
            let fh = shell.read(cx).outline_view.read(cx).fold_focus_handle(true, cx);
            window.focus(&fh, cx);
            window.refresh();
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        assert_eq!(
            labels(vcx, &shell),
            vec!["Part A", "Alpha", "Beta", "Part B", "Gamma"]
        );
    }
}
