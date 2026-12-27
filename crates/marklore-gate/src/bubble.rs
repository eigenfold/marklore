// Copyright (c) 2026 s1dashu (quiet-md, MIT License)
// Floating toolbar, toggle button, separator, and deferred anchor wrapper
// adapted from quiet-md/src/design/toolbar.rs, quiet-md/src/design/menu.rs,
// and quiet-md/src/editor/overlays.rs. The anchor wrapper is in floating.rs.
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

//! Floating selection formatting toolbar (Electron `src/rich/bubble.js` &
//! `src/selection-tools.css`): appears above a non-empty selection (flipping
//! below near the top edge), hides while dragging, typing, or scrolling, and
//! triggers bold, italic, strike, link, inline code, and inline formula actions.
//! Drawing builds on Quiet.md's floating `Toolbar` / `Toggle` / `ButtonGroupSeparator`
//! / `at` overlay pattern.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Div, ElementId, FocusHandle, Hsla, Interactivity, KeyBinding, MouseButton,
    Pixels, Size, Stateful, Window, actions, canvas, div, point, px, size,
};
use marklore_core::htmlmark::PaintKind;
use marklore_core::rules::FormatMark;

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::editor::Editor;
use crate::floating::{AnchoredOverlay, FloatSlot, FloatSpec, Popup, Side};
use crate::icons::{self, Icon};
use crate::shell_style::focus::{self, Kind};
use crate::shell_style::{radius, space, ui_font};
use crate::tooltip::Tooltip;

actions!(
    bubble,
    [
        FocusBubble,
        BubbleLeft,
        BubbleRight,
        BubbleDown,
        BubbleHome,
        BubbleEnd,
        BubbleConfirm,
        BubbleOpenPicker,
        BubbleClose,
    ]
);

pub fn bind_keys(cx: &mut App) {
    crate::keys::bind_keys(cx, [KeyBinding::new("alt-f10", FocusBubble, Some("Editor"))]);
    let b = Some("SelectionBubble");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("left", BubbleLeft, b),
        KeyBinding::new("right", BubbleRight, b),
        KeyBinding::new("up", BubbleLeft, b),
        KeyBinding::new("down", BubbleDown, b),
        KeyBinding::new("tab", BubbleRight, b),
        KeyBinding::new("shift-tab", BubbleLeft, b),
        KeyBinding::new("home", BubbleHome, b),
        KeyBinding::new("end", BubbleEnd, b),
        KeyBinding::new("enter", BubbleConfirm, b),
        KeyBinding::new("space", BubbleConfirm, b),
        KeyBinding::new("escape", BubbleClose, b),
        KeyBinding::new("shift-f10", BubbleOpenPicker, b),
    ]);
}

pub fn step_bubble_index(current: Option<usize>, len: usize, delta: isize) -> Option<usize> {
    step_list_cursor(current, ListStep::By(delta), len, |_| true, ListEdge::Wrap)
}

const DEFAULT_BAR_W: f32 = 288.0;
const DEFAULT_BAR_H: f32 = 36.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BubbleAction {
    Bold,
    Italic,
    Strike,
    Highlight,
    Color,
    Link,
    Code,
    InlineMath,
    MarkForAi,
}

impl BubbleAction {
    pub const ALL: [BubbleAction; 9] = [
        BubbleAction::Bold,
        BubbleAction::Italic,
        BubbleAction::Strike,
        BubbleAction::Highlight,
        BubbleAction::Color,
        BubbleAction::Link,
        BubbleAction::Code,
        BubbleAction::InlineMath,
        BubbleAction::MarkForAi,
    ];

    pub const READ: [BubbleAction; 8] = [
        BubbleAction::Bold,
        BubbleAction::Italic,
        BubbleAction::Strike,
        BubbleAction::Highlight,
        BubbleAction::Color,
        BubbleAction::Link,
        BubbleAction::Code,
        BubbleAction::MarkForAi,
    ];

    pub fn actions_for(edit_mode: bool) -> &'static [BubbleAction] {
        if edit_mode { &Self::ALL } else { &Self::READ }
    }

    pub fn id(self) -> &'static str {
        match self {
            BubbleAction::Bold => "bubble-bold",
            BubbleAction::Italic => "bubble-italic",
            BubbleAction::Strike => "bubble-strike",
            BubbleAction::Highlight => "bubble-highlight",
            BubbleAction::Color => "bubble-color",
            BubbleAction::Link => "bubble-link",
            BubbleAction::Code => "bubble-inline",
            BubbleAction::InlineMath => "bubble-inline-math",
            BubbleAction::MarkForAi => "bubble-mark-for-ai",
        }
    }

    pub fn label(self) -> &'static str {
        use marklore_core::i18n::t;
        match self {
            BubbleAction::Bold => t("粗体"),
            BubbleAction::Italic => t("斜体"),
            BubbleAction::Strike => t("删除线"),
            BubbleAction::Highlight => t("高亮"),
            BubbleAction::Color => t("文字颜色"),
            BubbleAction::Link => t("链接"),
            BubbleAction::Code => t("行内代码"),
            BubbleAction::InlineMath => t("行内公式"),
            BubbleAction::MarkForAi => t("标记给 AI…"),
        }
    }

    pub fn paint_kind(self) -> Option<PaintKind> {
        match self {
            BubbleAction::Highlight => Some(PaintKind::Highlight),
            BubbleAction::Color => Some(PaintKind::Color),
            _ => None,
        }
    }

    /// The text style the action puts on and takes off, for those that do.
    pub(crate) fn format_mark(self) -> Option<FormatMark> {
        match self {
            BubbleAction::Bold => Some(FormatMark::Strong),
            BubbleAction::Italic => Some(FormatMark::Em),
            BubbleAction::Strike => Some(FormatMark::Strike),
            BubbleAction::Code => Some(FormatMark::Code),
            _ => None,
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim() {
            "bold" | "粗体" | "加粗" => Some(BubbleAction::Bold), // i18n-ignore
            "italic" | "斜体" => Some(BubbleAction::Italic), // i18n-ignore
            "strike" | "删除线" => Some(BubbleAction::Strike), // i18n-ignore
            "highlight" | "高亮" => Some(BubbleAction::Highlight), // i18n-ignore
            "color" | "文字颜色" => Some(BubbleAction::Color), // i18n-ignore
            "link" | "链接" => Some(BubbleAction::Link), // i18n-ignore
            "inline" | "code" | "行内代码" => Some(BubbleAction::Code), // i18n-ignore
            "inlineMath" | "inline-math" | "math" | "行内公式" => Some(BubbleAction::InlineMath), // i18n-ignore
            "mark-for-ai" | "标记给 AI…" => Some(BubbleAction::MarkForAi), // i18n-ignore
            _ => None,
        }
    }
}

/// Selection anchor bounds & measured floating bar state.
pub struct BubbleState {
    pub anchor: Option<(Bounds<Pixels>, Bounds<Pixels>)>,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub buttons: Rc<RefCell<HashMap<BubbleAction, Bounds<Pixels>>>>,
    pub focus: FocusHandle,
    pub active_idx: Option<usize>,
    pub shown: bool,
    /// Measured size and kept side (`floating.rs`).
    pub slot: FloatSlot,
}

impl BubbleState {
    pub fn new(cx: &mut Context<Editor>) -> Self {
        Self {
            anchor: None,
            bounds: Rc::new(Cell::new(None)),
            buttons: Rc::new(RefCell::new(HashMap::new())),
            focus: cx.focus_handle(),
            active_idx: None,
            shown: false,
            slot: FloatSlot::default(),
        }
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    pub fn clear_shown(&mut self) {
        self.shown = false;
        self.active_idx = None;
        self.bounds.set(None);
        self.buttons.borrow_mut().clear();
        self.slot.reset();
    }
}

/// The bubble's anchor: from the selection start's top-left to its end's
/// bottom, so the bubble sits above the start or, flipped, below the end.
fn bubble_anchor(start: Bounds<Pixels>, end: Bounds<Pixels>) -> Bounds<Pixels> {
    let right = start.right().max(start.left() + px(1.0));
    Bounds::from_corners(start.origin, point(right, end.bottom().max(start.bottom())))
}

/// How the bubble is placed (`floating.rs`): above the selection start,
/// else below its end, clear of `avoid`. `None` when the selection lies
/// outside `viewport`.
pub(crate) fn bubble_spec<'a>(
    start: Bounds<Pixels>,
    end: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    bar_size: Size<Pixels>,
    avoid: &'a [Bounds<Pixels>],
) -> Option<FloatSpec<'a>> {
    if end.bottom() < viewport.top() || start.top() > viewport.bottom() {
        return None;
    }
    Some(FloatSpec::new(bubble_anchor(start, end), bar_size, viewport, Side::Above).avoid(avoid))
}

fn icon_for(action: BubbleAction) -> Icon {
    match action {
        BubbleAction::Bold => Icon::Bold,
        BubbleAction::Italic => Icon::Italic,
        BubbleAction::Strike => Icon::Strike,
        BubbleAction::Highlight => Icon::Highlight,
        BubbleAction::Color => Icon::TextColor,
        BubbleAction::Link => Icon::Link,
        BubbleAction::Code => Icon::Code,
        BubbleAction::InlineMath => Icon::InlineMath,
        BubbleAction::MarkForAi => Icon::Comment,
    }
}

/// Square toolbar toggle adapted from Quiet.md `design::toolbar::Toggle`, sized
/// to Electron's 30x30 selection button with hover fill and tooltip.
#[derive(IntoElement)]
struct BubbleToggle {
    action: BubbleAction,
    base: Stateful<Div>,
    label: String,
    glyph: AnyElement,
    indicator: Option<Hsla>,
    focused: bool,
    /// The selection has the style: pressing the button takes it off.
    on: bool,
    box_size: f32,
    bounds_map: Option<(BubbleAction, Rc<RefCell<HashMap<BubbleAction, Bounds<Pixels>>>>)>,
}

impl BubbleToggle {
    fn new(action: BubbleAction, glyph: AnyElement, box_size: f32) -> Self {
        Self {
            action,
            base: div().id(action.id()),
            label: action.label().to_string(),
            glyph,
            indicator: None,
            focused: false,
            on: false,
            box_size,
            bounds_map: None,
        }
    }

    fn tooltip_text(mut self, text: impl Into<String>) -> Self {
        self.label = text.into();
        self
    }

    fn indicator_bar(mut self, color: Hsla) -> Self {
        self.indicator = Some(color);
        self
    }

    fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    fn record_bounds(
        mut self,
        action: BubbleAction,
        map: Rc<RefCell<HashMap<BubbleAction, Bounds<Pixels>>>>,
    ) -> Self {
        self.bounds_map = Some((action, map));
        self
    }
}

impl InteractiveElement for BubbleToggle {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for BubbleToggle {}

impl RenderOnce for BubbleToggle {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let hover_bg = if self.on {
            crate::theme::palette().accent_soft
        } else {
            crate::theme::bubble_palette().hover
        };
        let ring = self.focused && focus::visible(window);
        let has_bar = self.indicator.is_some();
        let mut d = self
            .base
            .relative()
            .flex_none()
            .size(px(self.box_size))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .justify_center()
            .when(has_bar, |el| el.pb(px(space::INSET_HAIR)))
            // Without motion the tint below fills only on hover.
            .when(self.focused || self.on, |el| el.bg(hover_bg))
            .when(ring, |el| el.child(focus::ring(radius::SM, Kind::Button)))
            .cursor_pointer()
            .tooltip(Tooltip::text(self.label))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.glyph);
        if let Some(bar_color) = self.indicator {
            d = d.child(
                div()
                    .absolute()
                    .bottom(px(space::INSET_HAIR))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w(px(space::S4))
                            .h(px(space::INSET_HAIR))
                            .rounded(px(radius::PILL))
                            .bg(bar_color),
                    ),
            );
        }
        if let Some((action, btn_map)) = self.bounds_map {
            d = d.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        btn_map.borrow_mut().insert(action, bounds);
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        }
        crate::motion::HoverTint {
            id: (ElementId::from(self.action.id()), "fill").into(),
            element: d,
            idle: if self.focused || self.on { hover_bg } else { gpui::transparent_black() },
            hover: hover_bg,
            pressed: None,
            text: None,
            text_fade: false,
            timing: (crate::motion::BUTTON_TINT, crate::motion::EASE, crate::motion::EASE),
            on_hover: |_: &bool, _: &mut Window, _: &mut App| {},
        }
    }
}

/// Vertical divider adapted from Quiet.md `design::toolbar::ButtonGroupSeparator`.
#[derive(IntoElement)]
struct BubbleSeparator;

impl RenderOnce for BubbleSeparator {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .flex_none()
            .w(px(1.0))
            .h(px(space::S4))
            .mx(px(space::INSET_HAIR))
            .bg(crate::theme::bubble_palette().border)
    }
}

impl Editor {
    pub(crate) fn compute_selection_anchor(&self) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        let (s, e) = self.sel()?;
        let viewport = self.list.viewport_bounds();
        if viewport.size.height <= px(0.0) {
            return None;
        }
        let in_view = |b: &Bounds<Pixels>| b.bottom() > viewport.top() && b.top() < viewport.bottom();
        let start_rect = self.painted.get(&s.path).filter(|(b, _)| in_view(b)).and_then(|(bounds, lay)| {
            let to = if s.path == e.path { e.at } else { lay.len() };
            let r = lay
                .rects(s.at..to)
                .into_iter()
                .next()
                .unwrap_or_else(|| lay.caret_rect(s.at, false));
            Some(Bounds { origin: bounds.origin + r.origin, size: r.size })
        });
        let end_rect = self.painted.get(&e.path).filter(|(b, _)| in_view(b)).and_then(|(bounds, lay)| {
            let from = if s.path == e.path { s.at } else { 0 };
            let r = lay
                .rects(from..e.at)
                .into_iter()
                .last()
                .unwrap_or_else(|| lay.caret_rect(e.at, false));
            Some(Bounds { origin: bounds.origin + r.origin, size: r.size })
        });
        match (start_rect, end_rect) {
            (Some(sr), Some(er)) => Some((sr, er)),
            (Some(sr), None) => {
                // End scrolled below viewport: keep start rect so bubble places above it.
                let er = Bounds::new(
                    point(sr.origin.x, viewport.bottom()),
                    size(px(2.0), sr.size.height),
                );
                Some((sr, er))
            }
            (None, Some(er)) => {
                // Start scrolled above viewport: place fake start above ceiling so bubble flips below end.
                let sr = Bounds::new(
                    point(er.origin.x, viewport.top() - px(1.0)),
                    size(px(2.0), er.size.height),
                );
                Some((sr, er))
            }
            (None, None) => {
                // Check if any block strictly between s and e is painted.
                let any_mid = self.painted.iter().any(|(p, (b, _))| *p > s.path && *p < e.path && in_view(b));
                if any_mid {
                    let sr = Bounds::new(point(viewport.left() + px(40.0), viewport.top()), size(px(2.0), px(20.0)));
                    let er = Bounds::new(point(viewport.left() + px(40.0), viewport.bottom()), size(px(2.0), px(20.0)));
                    Some((sr, er))
                } else {
                    None
                }
            }
        }
    }

    pub(crate) fn snapshot_bubble_anchor(&mut self) {
        self.bubble.anchor = if !self.dragging && self.sel().is_some() {
            self.compute_selection_anchor()
        } else {
            None
        };
    }

    pub(crate) fn sync_bubble_after_paint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.bubble.is_shown() && self.bubble.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        if self.dragging || self.sel().is_none() {
            if self.bubble.anchor.take().is_some() || self.bubble.is_shown() {
                self.bubble.clear_shown();
                window.request_animation_frame();
            }
            return;
        }
        let next = self.compute_selection_anchor();
        if next != self.bubble.anchor {
            self.bubble.anchor = next;
            window.request_animation_frame();
        }
    }

    pub(crate) fn bubble_actions(&self) -> &'static [BubbleAction] {
        BubbleAction::actions_for(self.editable)
    }

    pub(crate) fn apply_bubble_action(
        &mut self,
        action: BubbleAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_format() || !self.bubble_actions().contains(&action) {
            return;
        }
        if let Some(kind) = action.paint_kind() {
            self.close_color_picker(true, window, cx);
            let hex = self.color_picker.remembered(kind);
            self.apply_paint(kind, Some(&hex), cx);
            return;
        }
        self.close_color_picker(false, window, cx);
        if let Some(kind) = action.format_mark() {
            match kind {
                FormatMark::Code => self.toggle_code(cx),
                _ => self.toggle_format(kind, cx),
            }
            return;
        }
        match action {
            BubbleAction::Bold
            | BubbleAction::Italic
            | BubbleAction::Strike
            | BubbleAction::Code
            | BubbleAction::Highlight
            | BubbleAction::Color => unreachable!(),
            BubbleAction::InlineMath => self.apply_inline_math(cx),
            BubbleAction::MarkForAi => crate::aimarks::request_mark(window, cx),
            BubbleAction::Link => {
                self.open_link_box(window, cx);
            }
        }
    }

    /// Where the editor's anchored popups live: the note's view, or the
    /// window before the view has been laid out.
    pub(crate) fn popup_viewport(&self, window: &Window) -> Bounds<Pixels> {
        let vb = self.list.viewport_bounds();
        if vb.size.width > px(0.0) && vb.size.height > px(0.0) {
            vb
        } else {
            Bounds::new(point(px(0.0), px(0.0)), window.viewport_size())
        }
    }

    /// What an anchored popup `me` keeps clear of (`floating.rs` rule 4):
    /// the edit toolbar band, the find bar, the selection bubble and an open
    /// image bar, in window coordinates.
    pub(crate) fn popup_avoid(&self, me: Popup) -> Vec<Bounds<Pixels>> {
        let vb = self.list.viewport_bounds();
        let cover = self.toolbar_cover().min(vb.size.height);
        let mut out = Vec::with_capacity(4);
        if cover > px(0.0) {
            out.push(Bounds::new(vb.origin, size(vb.size.width, cover)));
        }
        out.extend(self.find_bar_bounds());
        if me != Popup::Bubble && self.bubble.is_shown() {
            out.extend(self.bubble.bounds.get());
        }
        if me != Popup::ImageBar {
            out.extend(self.image_bar_bounds());
        }
        out
    }

    pub(crate) fn bubble_bounds(&self) -> Option<Bounds<Pixels>> {
        self.bubble.bounds.get()
    }

    pub(crate) fn focus_bubble(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.bubble.is_shown() || !self.can_format() || self.sel().is_none() {
            return;
        }
        if !self.bubble.focus.is_focused(window) {
            self.bubble.active_idx = Some(0);
            window.focus(&self.bubble.focus, cx);
            cx.notify();
        }
    }

    pub(crate) fn move_bubble_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.bubble_actions().len();
        self.bubble.active_idx = step_bubble_index(self.bubble.active_idx, len, delta);
        cx.notify();
    }

    pub(crate) fn jump_bubble_focus(&mut self, end: bool, cx: &mut Context<Self>) {
        let len = self.bubble_actions().len();
        self.bubble.active_idx = step_list_cursor(None, ListStep::Edge(end), len, |_| true, ListEdge::Wrap);
        cx.notify();
    }

    pub(crate) fn activate_focused_bubble(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let actions = self.bubble_actions();
        let Some(idx) = self.bubble.active_idx else {
            return;
        };
        let Some(&action) = actions.get(idx) else {
            return;
        };
        self.bubble.active_idx = None;
        self.apply_bubble_action(action, window, cx);
        if action != BubbleAction::Link {
            window.focus(&self.focus, cx);
        }
    }

    pub(crate) fn handle_bubble_down(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let actions = self.bubble_actions();
        if self
            .bubble
            .active_idx
            .and_then(|idx| actions.get(idx))
            .is_some_and(|action| action.paint_kind().is_some())
        {
            self.open_focused_bubble_picker(window, cx);
        } else {
            self.move_bubble_focus(1, cx);
        }
    }

    pub(crate) fn open_focused_bubble_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let actions = self.bubble_actions();
        let Some(idx) = self.bubble.active_idx else {
            return;
        };
        let Some(&action) = actions.get(idx) else {
            return;
        };
        let Some(kind) = action.paint_kind() else {
            return;
        };
        let anchor = self
            .bubble
            .buttons
            .borrow()
            .get(&action)
            .copied()
            .or_else(|| self.bubble.bounds.get())
            .unwrap_or_else(|| {
                let b = px(crate::shell_style::ui_scale().row_h);
                Bounds::new(point(px(0.0), px(0.0)), size(b, b))
            });
        self.bubble.active_idx = None;
        self.open_color_picker(kind, anchor, window, cx);
    }

    pub(crate) fn blur_bubble_to_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bubble.active_idx = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(crate) fn render_bubble(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bubble_focused = self.bubble.focus.is_focused(window);
        let can_show = !self.dragging && self.can_format()
            && !self.doc.is_code(&self.caret.path)
            && !self.doc.is_frontmatter(&self.caret.path)
            && self.doc.frontmatter_card_slot(&self.caret.path).is_none()
            && !self
                .anchor
                .as_ref()
                .is_some_and(|a| self.doc.frontmatter_card_slot(&a.path).is_some())
            && !self.doc.is_math_display(&self.caret.path)
            && !self.touches_raw_html_slot()
            && self.math_pop.is_none()
            // An image click selects the image for its popover, which has its own rows.
            && !self.image_owns_selection()
            && self.sel().is_some()
            && self.marked.is_none()
            && !self.smooth_scroll.is_animating()
            && self.modal_dialog.is_none()
            && self.ctx_menu.is_none()
            && self.link_box.is_none()
            // One transient popup per selection: the picker replaces the bubble.
            && self.color_picker.open.is_none()
            && (self.focus.is_focused(window) || bubble_focused);
        if !can_show {
            self.bubble.clear_shown();
            return None;
        }
        let Some((start_rect, end_rect)) = self.bubble.anchor else {
            self.bubble.clear_shown();
            return None;
        };
        let viewport = self.list.viewport_bounds();
        let bar_sz = size(px(DEFAULT_BAR_W), px(DEFAULT_BAR_H));
        let avoid = self.popup_avoid(Popup::Bubble);
        let Some(spec) = bubble_spec(start_rect, end_rect, viewport, bar_sz, &avoid) else {
            self.bubble.clear_shown();
            return None;
        };
        let slot = self.bubble.slot.clone();

        self.bubble.shown = true;
        let actions = self.bubble_actions();
        self.bubble.buttons.borrow_mut().retain(|k, _| actions.contains(k));
        let focused_idx = if bubble_focused {
            let clamped = self
                .bubble
                .active_idx
                .unwrap_or(0)
                .min(actions.len().saturating_sub(1));
            self.bubble.active_idx = Some(clamped);
            Some(clamped)
        } else {
            self.bubble.active_idx = None;
            None
        };
        let dark = crate::theme::current().is_dark();
        let ink = crate::theme::bubble_palette().ink;
        let box_size = crate::shell_style::ui_scale().row_h;
        let mut row = div().flex().flex_row().items_center().gap(px(space::INSET_HAIR));

        for (ix, &action) in actions.iter().enumerate() {
            if matches!(action, BubbleAction::Highlight | BubbleAction::Link) {
                row = row.child(BubbleSeparator);
            }
            let on = self.bubble_action_on(action);
            let color = if on { crate::theme::palette().accent } else { ink };
            let glyph = icons::icon(icon_for(action), icons::STANDARD_GLYPH, color).into_any_element();
            let mut btn = BubbleToggle::new(action, glyph, box_size)
                .on(on)
                .focused(focused_idx == Some(ix))
                .record_bounds(action, self.bubble.buttons.clone())
                .on_click(cx.listener(move |e, _, window, cx| {
                    e.bubble.active_idx = None;
                    e.apply_bubble_action(action, window, cx);
                    if action != BubbleAction::Link && e.bubble.focus.is_focused(window) {
                        window.focus(&e.focus, cx);
                    }
                }));
            if let Some(kind) = action.paint_kind() {
                let hex = self.color_picker.remembered(kind);
                let bar_color = self.color_picker.display_hsla(kind, &hex, dark);
                let btn_map = self.bubble.buttons.clone();
                btn = btn
                    .indicator_bar(bar_color)
                    .tooltip_text(color_button_tooltip(action.label(), &hex))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |e, ev: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            let anchor = btn_map
                                .borrow()
                                .get(&action)
                                .copied()
                                .unwrap_or_else(|| {
                                    Bounds::new(
                                        ev.position,
                                        size(px(box_size), px(box_size)),
                                    )
                                });
                            e.open_color_picker(kind, anchor, window, cx);
                        }),
                    );
            }
            row = row.child(btn);
        }

        // Electron `selection-tools.css` geometry on Quiet.md's `Toolbar` surface.
        let bp = crate::theme::bubble_palette();
        let bar = div()
            .id("rich-selection-bubble")
            .track_focus(&self.bubble.focus)
            .key_context("SelectionBubble")
            .on_action(cx.listener(|e, _: &BubbleLeft, _, cx| e.move_bubble_focus(-1, cx)))
            .on_action(cx.listener(|e, _: &BubbleRight, _, cx| e.move_bubble_focus(1, cx)))
            .on_action(cx.listener(|e, _: &BubbleDown, window, cx| e.handle_bubble_down(window, cx)))
            .on_action(cx.listener(|e, _: &BubbleHome, _, cx| e.jump_bubble_focus(false, cx)))
            .on_action(cx.listener(|e, _: &BubbleEnd, _, cx| e.jump_bubble_focus(true, cx)))
            .on_action(cx.listener(|e, _: &BubbleConfirm, window, cx| e.activate_focused_bubble(window, cx)))
            .on_action(cx.listener(|e, _: &BubbleOpenPicker, window, cx| e.open_focused_bubble_picker(window, cx)))
            .on_action(cx.listener(|e, _: &BubbleClose, window, cx| e.blur_bubble_to_editor(window, cx)))
            .p(px(space::S1))
            .rounded(px(radius::MD))
            .bg(bp.bg)
            .text_color(bp.ink)
            .font(ui_font(cx))
            .child(row);
        Some(AnchoredOverlay::new(Popup::Bubble, &slot, spec).track_bounds(self.bubble.bounds.clone(), "bubble").render(bar, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floating;
    use crate::shell_style::layout;
    use gpui::Point;

    const EDGE_MARGIN: f32 = layout::POPUP_CLAMP_MARGIN;

    #[test]
    fn button_order_matches_electron() {
        assert_eq!(
            BubbleAction::actions_for(true),
            &[
                BubbleAction::Bold,
                BubbleAction::Italic,
                BubbleAction::Strike,
                BubbleAction::Highlight,
                BubbleAction::Color,
                BubbleAction::Link,
                BubbleAction::Code,
                BubbleAction::InlineMath,
                BubbleAction::MarkForAi,
            ]
        );
        assert_eq!(
            BubbleAction::actions_for(false),
            &[
                BubbleAction::Bold,
                BubbleAction::Italic,
                BubbleAction::Strike,
                BubbleAction::Highlight,
                BubbleAction::Color,
                BubbleAction::Link,
                BubbleAction::Code,
                BubbleAction::MarkForAi,
            ]
        );
    }

    fn place_bubble(
        s: Bounds<Pixels>,
        e: Bounds<Pixels>,
        vp: Bounds<Pixels>,
        bar: Size<Pixels>,
        avoid: &[Bounds<Pixels>],
    ) -> Option<Point<Pixels>> {
        bubble_spec(s, e, vp, bar, avoid).map(|spec| floating::place_floating(spec).origin)
    }

    #[test]
    fn place_bubble_above_flips_below_near_top_and_clamps_sides() {
        let vp = Bounds::new(point(px(0.0), px(40.0)), size(px(1000.0), px(740.0)));
        let bar = size(px(208.0), px(42.0));

        // Interior: above selection start, left-aligned.
        let s = Bounds::new(point(px(200.0), px(200.0)), size(px(60.0), px(24.0)));
        assert_eq!(place_bubble(s, s, vp, bar, &[]), Some(point(px(200.0), px(200.0 - 42.0 - 8.0))));

        // Near top edge: flips below selection end.
        let top = Bounds::new(point(px(200.0), px(60.0)), size(px(60.0), px(24.0)));
        assert_eq!(place_bubble(top, top, vp, bar, &[]), Some(point(px(200.0), px(60.0 + 24.0 + 8.0))));

        // Near right edge: clamped with EDGE_MARGIN.
        let right = Bounds::new(point(px(900.0), px(200.0)), size(px(60.0), px(24.0)));
        assert_eq!(
            place_bubble(right, right, vp, bar, &[]),
            Some(point(px(1000.0 - 208.0 - EDGE_MARGIN), px(200.0 - 42.0 - 8.0)))
        );

        // Near left edge: clamped with EDGE_MARGIN.
        let left = Bounds::new(point(px(2.0), px(200.0)), size(px(60.0), px(24.0)));
        assert_eq!(
            place_bubble(left, left, vp, bar, &[]),
            Some(point(px(EDGE_MARGIN), px(200.0 - 42.0 - 8.0)))
        );

        // Off-screen above or below viewport: hidden.
        let above_vp = Bounds::new(point(px(200.0), px(10.0)), size(px(60.0), px(20.0)));
        assert_eq!(place_bubble(above_vp, above_vp, vp, bar, &[]), None);
        let below_vp = Bounds::new(point(px(200.0), px(800.0)), size(px(60.0), px(20.0)));
        assert_eq!(place_bubble(below_vp, below_vp, vp, bar, &[]), None);

        // When find bar occupies top-right and above-bubble would overlap it, flip below.
        let find_bar = Bounds::new(point(px(580.0), px(48.0)), size(px(408.0), px(36.0)));
        let near_find = Bounds::new(point(px(620.0), px(96.0)), size(px(80.0), px(24.0)));
        assert_eq!(
            place_bubble(near_find, near_find, vp, bar, &[find_bar]),
            Some(point(px(620.0), px(96.0 + 24.0 + 8.0)))
        );
    }

    #[test]
    fn step_bubble_index_wraps_for_read_and_edit_lengths() {
        assert_eq!(step_bubble_index(None, 0, 1), None);
        assert_eq!(step_bubble_index(None, 7, 1), Some(0));
        assert_eq!(step_bubble_index(None, 7, -1), Some(6));
        assert_eq!(step_bubble_index(Some(0), 7, -1), Some(6));
        assert_eq!(step_bubble_index(Some(6), 7, 1), Some(0));
        assert_eq!(step_bubble_index(Some(2), 7, 1), Some(3));
        assert_eq!(step_bubble_index(Some(7), 8, 1), Some(0));
        assert_eq!(step_bubble_index(Some(0), 8, -1), Some(7));
    }

    #[test]
    fn characterize_bubble_stepping_empty_single_absent_and_bounds() {
        assert_eq!(step_bubble_index(None, 0, -1), None);
        assert_eq!(step_bubble_index(Some(0), 0, 1), None);
        assert_eq!(step_bubble_index(Some(0), 0, -1), None);

        assert_eq!(step_bubble_index(None, 1, 1), Some(0));
        assert_eq!(step_bubble_index(None, 1, -1), Some(0));
        assert_eq!(step_bubble_index(Some(0), 1, 1), Some(0));
        assert_eq!(step_bubble_index(Some(0), 1, -1), Some(0));

        assert_eq!(step_bubble_index(None, 4, 0), Some(0));
        assert_eq!(step_bubble_index(Some(9), 4, 1), Some(0));
        assert_eq!(step_bubble_index(Some(9), 4, -1), Some(2));
    }

    /// The bubble's buttons that are on over `from..to` of a note's first text.
    #[cfg(feature = "shot")]
    fn on_over(source: &str, from: usize, to: usize) -> Vec<&'static str> {
        use marklore_core::edit::Caret;
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    let path = e.doc.text_paths()[0].clone();
                    e.move_to(Caret { path: path.clone(), at: from }, false, cx);
                    e.move_to(Caret { path, at: to }, true, cx);
                    let shown = e.bubble_actions().iter().filter(|&&a| e.bubble_action_on(a));
                    shown.map(|a| a.id()).collect()
                })
            })
            .unwrap()
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_bubble_shows_the_styles_the_whole_selection_has() {
        let (bold, code) = (BubbleAction::Bold.id(), BubbleAction::Code.id());
        assert!(on_over("a **bold** c\n", 0, 6).is_empty());
        assert_eq!(on_over("a **bold** c\n", 2, 6), [bold]);
        assert_eq!(on_over("> **bold**\n", 0, 4), [bold]);
        // Pressing takes inline code off as soon as a part of the selection is code.
        assert_eq!(on_over("a `c`\n", 0, 3), [code]);
        // Colours are applied again, never taken off, by a press.
        assert!(on_over("<mark>lit</mark>\n", 0, 3).is_empty());
    }

    #[test]
    fn color_button_tooltip_mentions_down_arrow_shortcut() {
        assert_eq!(
            color_button_tooltip("高亮", "#fde68a"),
            "高亮 · #fde68a · 左键应用，右键或 ↓ 选色"
        );
        assert_eq!(
            color_button_tooltip("文字颜色", "#dc2626"),
            "文字颜色 · #dc2626 · 左键应用，右键或 ↓ 选色"
        );
    }
}

pub(crate) fn color_button_tooltip(label: &str, hex: &str) -> String {
    marklore_core::i18n::tf!("{label} · {hex} · 左键应用，右键或 ↓ 选色", label => label, hex => hex)
}

#[cfg(feature = "shot")]
impl crate::editor::Editor {
    pub(crate) fn bubble_color_tooltips(&self) -> String {
        self.bubble_actions()
            .into_iter()
            .filter_map(|action| {
                let kind = action.paint_kind()?;
                let hex = self.color_picker.remembered(kind);
                Some(color_button_tooltip(action.label(), &hex))
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }
}
