// Copyright (c) 2026 s1dashu (quiet-md, MIT License)
// Floating popover color picker with active swatch ring and hex input adapted
// from quiet-md/src/board/chrome/color_picker.rs, paired with Marklore's
// Electron palette and geometry (src/color-picker.js & src/editing.css).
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

//! Highlight and text-color palette popover opened from the selection bubble
//! (Electron `src/color-picker.js`, `src/text-colors.js`, `src/editing.css`).

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, Focusable, Hsla, KeyBinding, MouseButton, Pixels, Size,
    Window, actions, div, px, size,
};
use marklore_core::i18n::t;
use marklore_core::htmlmark::{
    HIGHLIGHT_COLORS, PaintKind, TEXT_COLORS, apply_paint_selection, parse_css_color,
    validate_hex_color,
};

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::editor::Editor;
use crate::find::FindInputEvent;
use crate::floating::{AnchoredOverlay, FloatSlot, FloatSpec, Popup, Side};
use crate::htmlstyle::rgba8_to_hsla;
use crate::shell_style::focus::{self, Kind};
use crate::shell_style::{frame_2, layout, radius, space, ui_font};
use crate::tooltip::Tooltip;

const PICKER_W: f32 = 216.0;
const PICKER_H: f32 = 128.0;

actions!(
    colorpicker,
    [
        PickerLeft,
        PickerRight,
        PickerUp,
        PickerDown,
        PickerHome,
        PickerEnd,
        PickerTab,
        PickerShiftTab,
        PickerConfirm,
        PickerCancel,
        PickerSwallow,
    ]
);

struct ColorPickerKeysBound;
impl gpui::Global for ColorPickerKeysBound {}

pub(crate) fn ensure_keys_bound(cx: &mut App) {
    if cx.has_global::<ColorPickerKeysBound>() {
        return;
    }
    cx.set_global(ColorPickerKeysBound);
    let p = Some("ColorPicker && !ColorInput");
    let pi = Some("ColorPicker > ColorInput");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("left", PickerLeft, p),
        KeyBinding::new("right", PickerRight, p),
        KeyBinding::new("up", PickerUp, p),
        KeyBinding::new("down", PickerDown, p),
        KeyBinding::new("home", PickerHome, p),
        KeyBinding::new("end", PickerEnd, p),
        KeyBinding::new("tab", PickerTab, p),
        KeyBinding::new("shift-tab", PickerShiftTab, p),
        KeyBinding::new("enter", PickerConfirm, p),
        KeyBinding::new("space", PickerConfirm, p),
        KeyBinding::new("escape", PickerCancel, p),
        KeyBinding::new("backspace", PickerSwallow, p),
        KeyBinding::new("delete", PickerSwallow, p),
        KeyBinding::new("pageup", PickerSwallow, p),
        KeyBinding::new("pagedown", PickerSwallow, p),
        KeyBinding::new("ctrl-z", PickerSwallow, p),
        KeyBinding::new("ctrl-y", PickerSwallow, p),
        KeyBinding::new("ctrl-shift-z", PickerSwallow, p),
        KeyBinding::new("ctrl-s", PickerSwallow, p),
        KeyBinding::new("ctrl-f", PickerSwallow, p),
        KeyBinding::new("ctrl-k", PickerSwallow, p),
        KeyBinding::new("ctrl-b", PickerSwallow, p),
        KeyBinding::new("ctrl-i", PickerSwallow, p),
        // Overrides find::bind_keys Swallow on ColorInput when inside ColorPicker.
        KeyBinding::new("tab", PickerTab, pi),
        KeyBinding::new("shift-tab", PickerShiftTab, pi),
        KeyBinding::new("up", PickerUp, pi),
        KeyBinding::new("down", PickerDown, pi),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerFocus {
    Swatch(usize),
    Input,
    Apply,
    Clear,
}

pub fn step_swatch(ix: usize, len: usize, delta: isize) -> usize {
    step_list_cursor(Some(ix), ListStep::By(delta), len, |_| true, ListEdge::Wrap).unwrap_or(0)
}

pub fn step_picker_tab(cur: PickerFocus, last_swatch: usize, delta: isize) -> PickerFocus {
    let stops = [
        PickerFocus::Swatch(last_swatch),
        PickerFocus::Input,
        PickerFocus::Apply,
        PickerFocus::Clear,
    ];
    let cur = match cur {
        PickerFocus::Swatch(_) => stops[0],
        other => other,
    };
    crate::dialog::step_focus_order(&stops, cur, delta < 0)
}

#[derive(Clone)]
pub struct OpenColorPicker {
    pub kind: PaintKind,
    pub anchor: Bounds<Pixels>,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub error: Option<&'static str>,
    pub focus: FocusHandle,
    pub focused: PickerFocus,
    pub last_swatch: usize,
    pub(crate) return_focus: Option<FocusHandle>,
    /// Measured size and kept side (`floating.rs`).
    pub(crate) slot: FloatSlot,
}

#[derive(Default)]
pub struct ColorPickerState {
    pub open: Option<OpenColorPicker>,
}

impl ColorPickerState {
    pub fn remembered(&self, kind: PaintKind) -> String {
        crate::settings::remembered_color(kind)
    }

    pub fn set_remembered(&mut self, kind: PaintKind, hex: String) {
        let _ = crate::settings::save_remembered_color(&crate::settings_path(), kind, &hex);
    }

    /// Display color for the bubble's bottom indicator bar and swatch preview.
    pub fn display_hsla(&self, kind: PaintKind, hex: impl AsRef<str>, dark: bool) -> Hsla {
        let hex = hex.as_ref();
        let palette = match kind {
            PaintKind::Highlight => HIGHLIGHT_COLORS,
            PaintKind::Color => TEXT_COLORS,
        };
        if dark {
            if let Some(&(_, _, dark_hex)) = palette.iter().find(|&&(_, light_hex, _)| light_hex.eq_ignore_ascii_case(hex)) {
                if let Some(c) = parse_css_color(dark_hex) {
                    return rgba8_to_hsla(c);
                }
            }
        }
        parse_css_color(hex)
            .map(rgba8_to_hsla)
            .unwrap_or_else(|| crate::theme::palette().accent)
    }
}

/// How the color picker is placed (`floating.rs`): below its button, else
/// above it, clear of `avoid`.
pub(crate) fn color_picker_spec<'a>(
    anchor: Bounds<Pixels>,
    box_sz: Size<Pixels>,
    viewport: Bounds<Pixels>,
    avoid: &'a [Bounds<Pixels>],
) -> FloatSpec<'a> {
    FloatSpec::new(anchor, box_sz, viewport, Side::Below).avoid(avoid)
}

impl Editor {
    pub(crate) fn color_picker_bounds(&self) -> Option<Bounds<Pixels>> {
        self.color_picker.open.as_ref().and_then(|o| o.bounds.get())
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn color_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.color_picker.open.is_some() && self.color_input.read(cx).is_focused(window)
    }

    pub(crate) fn apply_paint(
        &mut self,
        kind: PaintKind,
        color: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(src) = self.toolbar_source() {
            if src.read(cx).marked.is_some() || self.has_l3_modal() {
                return false;
            }
            let normalized = match color {
                Some(raw) => {
                    let Some(hex) = validate_hex_color(raw) else { return false };
                    self.color_picker.set_remembered(kind, hex.clone());
                    Some(hex)
                }
                None => None,
            };
            cx.defer(move |cx| src.update(cx, |view, cx| {
                crate::editor::toolbar::apply_source_paint(view, kind, normalized.as_deref(), cx);
            }));
            return true;
        }
        // The whole note (Ctrl+A) is painted over its text, as bold is.
        let whole = self.node_selection() == Some(None);
        if !self.can_format()
            || self.marked.is_some()
            || self.modal_dialog.is_some()
            || self.link_box.is_some()
            || (!whole
                && (self.doc.is_code(&self.caret.path)
                    || self.doc.is_frontmatter(&self.caret.path)
                    || self.doc.is_math_display(&self.caret.path)))
        {
            return false;
        }
        let sel = if whole { self.whole_note_text_range() } else { self.sel() };
        let Some((s, e)) = sel else { return false };
        let normalized = match color {
            Some(raw) => {
                let Some(hex) = validate_hex_color(raw) else {
                    return false;
                };
                Some(hex)
            }
            None => None,
        };
        self.stored_marks = None;
        let changed = self.edit_blocks_isolated(
            s.path.block,
            e.path.block + 1,
            |doc| apply_paint_selection(doc, &s, &e, kind, normalized.as_deref()),
            cx,
        );
        if let Some(hex) = normalized {
            self.color_picker.set_remembered(kind, hex);
        }
        if changed && whole {
            self.set_node_sel(None);
        }
        if !changed {
            cx.notify();
        }
        true
    }

    pub(crate) fn open_color_picker(
        &mut self,
        kind: PaintKind,
        anchor: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let whole = self.node_selection() == Some(None);
        if (self.toolbar_source().is_none() && (!self.can_format() || (self.sel().is_none() && !whole)))
            || self.has_l3_modal()
        {
            return;
        }
        if self.color_picker.open.as_ref().is_some_and(|o| o.kind == kind) {
            self.close_color_picker(true, window, cx);
            return;
        }
        self.close_ctx_menu(false, window, cx);
        self.close_link_box(false, window, cx);
        self.dismiss_link_tooltip(false, cx);

        ensure_keys_bound(cx);
        let remembered = self.color_picker.remembered(kind);
        let palette = match kind {
            PaintKind::Highlight => HIGHLIGHT_COLORS,
            PaintKind::Color => TEXT_COLORS,
        };
        let initial_swatch = palette
            .iter()
            .position(|&(_, light_hex, _)| light_hex.eq_ignore_ascii_case(&remembered))
            .unwrap_or(0);
        let input = self.color_input.clone();
        input.update(cx, |inp, cx| {
            inp.set_text(&remembered, cx);
            inp.select_all_text(cx);
        });
        let picker_focus = cx.focus_handle();
        window.focus(&picker_focus, cx);

        self.color_picker.open = Some(OpenColorPicker {
            kind,
            anchor,
            bounds: Rc::new(Cell::new(None)),
            error: None,
            focus: picker_focus,
            focused: PickerFocus::Swatch(initial_swatch),
            last_swatch: initial_swatch,
            return_focus: None,
            slot: FloatSlot::default(),
        });
        cx.notify();
    }

    fn effective_picker_focus(&self, window: &Window, cx: &App) -> Option<PickerFocus> {
        let open = self.color_picker.open.as_ref()?;
        if self.color_input.read(cx).is_focused(window) {
            return Some(PickerFocus::Input);
        }
        if !open.focus.is_focused(window) {
            return None;
        }
        Some(match open.focused {
            PickerFocus::Input => PickerFocus::Swatch(open.last_swatch),
            other => other,
        })
    }

    fn set_picker_focus(
        &mut self,
        next: PickerFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.color_picker.open else {
            return;
        };
        open.focused = next;
        if let PickerFocus::Swatch(ix) = next {
            open.last_swatch = ix;
        }
        let target_focus = if next == PickerFocus::Input {
            let input = self.color_input.clone();
            let focus = input.read(cx).focus_handle(cx);
            input.update(cx, |inp, cx| inp.select_all_text(cx));
            focus
        } else {
            open.focus.clone()
        };
        window.focus(&target_focus, cx);
        cx.notify();
    }

    fn picker_move_horizontal(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cur) = self.effective_picker_focus(window, cx) else {
            return;
        };
        let Some(open) = self.color_picker.open.as_ref() else {
            return;
        };
        let len = match open.kind {
            PaintKind::Highlight => HIGHLIGHT_COLORS.len(),
            PaintKind::Color => TEXT_COLORS.len(),
        };
        match cur {
            PickerFocus::Swatch(ix) => {
                self.set_picker_focus(PickerFocus::Swatch(step_swatch(ix, len, delta)), window, cx);
            }
            PickerFocus::Apply if delta < 0 => {
                self.set_picker_focus(PickerFocus::Input, window, cx);
            }
            _ => {}
        }
    }

    fn picker_move_vertical(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cur) = self.effective_picker_focus(window, cx) else {
            return;
        };
        let Some(open) = self.color_picker.open.as_ref() else {
            return;
        };
        let len = match open.kind {
            PaintKind::Highlight => HIGHLIGHT_COLORS.len(),
            PaintKind::Color => TEXT_COLORS.len(),
        };
        let last_swatch = open.last_swatch.min(len.saturating_sub(1));
        let next = match cur {
            PickerFocus::Swatch(ix) => PickerFocus::Swatch(step_swatch(ix, len, delta)),
            PickerFocus::Input | PickerFocus::Apply => {
                if delta < 0 {
                    PickerFocus::Swatch(last_swatch)
                } else {
                    PickerFocus::Clear
                }
            }
            PickerFocus::Clear => {
                if delta < 0 {
                    PickerFocus::Input
                } else {
                    PickerFocus::Swatch(last_swatch)
                }
            }
        };
        self.set_picker_focus(next, window, cx);
    }

    fn picker_home_end(&mut self, end: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cur) = self.effective_picker_focus(window, cx) else {
            return;
        };
        let Some(open) = self.color_picker.open.as_ref() else {
            return;
        };
        let len = match open.kind {
            PaintKind::Highlight => HIGHLIGHT_COLORS.len(),
            PaintKind::Color => TEXT_COLORS.len(),
        };
        if matches!(cur, PickerFocus::Swatch(_))
            && let Some(ix) = step_list_cursor(None, ListStep::Edge(end), len, |_| true, ListEdge::Wrap)
        {
            self.set_picker_focus(PickerFocus::Swatch(ix), window, cx);
        }
    }

    fn picker_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cur) = self.effective_picker_focus(window, cx) else {
            return;
        };
        let Some(open) = self.color_picker.open.as_ref() else {
            return;
        };
        let len = match open.kind {
            PaintKind::Highlight => HIGHLIGHT_COLORS.len(),
            PaintKind::Color => TEXT_COLORS.len(),
        };
        let next = step_picker_tab(cur, open.last_swatch.min(len.saturating_sub(1)), delta);
        self.set_picker_focus(next, window, cx);
    }

    fn picker_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cur) = self.effective_picker_focus(window, cx) else {
            return;
        };
        let Some(kind) = self.color_picker.open.as_ref().map(|o| o.kind) else {
            return;
        };
        let palette = match kind {
            PaintKind::Highlight => HIGHLIGHT_COLORS,
            PaintKind::Color => TEXT_COLORS,
        };
        match cur {
            PickerFocus::Swatch(ix) => {
                if let Some(&(_, light_hex, _)) = palette.get(ix) {
                    self.pick_color_and_close(Some(light_hex), window, cx);
                }
            }
            PickerFocus::Input | PickerFocus::Apply => {
                let raw = self.color_input.read(cx).text.clone();
                self.pick_color_and_close(Some(&raw), window, cx);
            }
            PickerFocus::Clear => {
                self.pick_color_and_close(None, window, cx);
            }
        }
    }

    pub(crate) fn close_color_picker(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = self.color_picker.open.take() {
            if restore_focus {
                let button_id = match open.kind {
                    PaintKind::Highlight => "highlight",
                    PaintKind::Color => "color",
                };
                let restored = open.return_focus.is_some()
                    && self.focus_toolbar_button(button_id, window, cx);
                if !restored {
                    self.focus_toolbar_target(window, cx);
                }
            }
            cx.notify();
        }
    }

    pub(crate) fn pick_color_and_close(
        &mut self,
        color: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(open) = self.color_picker.open.clone() else {
            return false;
        };
        if let Some(raw) = color {
            let Some(hex) = validate_hex_color(raw) else {
                if let Some(o) = &mut self.color_picker.open {
                    o.error = Some(t("请输入 #RRGGBB"));
                }
                cx.notify();
                return false;
            };
            self.apply_paint(open.kind, Some(&hex), cx);
        } else {
            self.apply_paint(open.kind, None, cx);
        }
        if let Some(o) = &mut self.color_picker.open {
            o.return_focus = None;
        }
        self.close_color_picker(true, window, cx);
        true
    }

    pub(crate) fn on_color_input_event(
        &mut self,
        ev: FindInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            FindInputEvent::Submit => {
                let raw = self.color_input.read(cx).text.clone();
                self.pick_color_and_close(Some(&raw), window, cx);
            }
            FindInputEvent::Cancel => self.close_color_picker(true, window, cx),
            FindInputEvent::Changed => {
                if let Some(o) = &mut self.color_picker.open {
                    if o.error.take().is_some() {
                        cx.notify();
                    }
                }
            }
            FindInputEvent::ShiftSubmit | FindInputEvent::Up | FindInputEvent::Down | FindInputEvent::Tab => {}
        }
    }

    pub(crate) fn render_color_picker(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self.color_picker.open.as_ref()?;
        let kind = open.kind;
        let theme = crate::theme::current();
        let dark = theme.is_dark();
        let p = crate::theme::palette_for(theme);
        let remembered = self.color_picker.remembered(kind);
        let palette = match kind {
            PaintKind::Highlight => HIGHLIGHT_COLORS,
            PaintKind::Color => TEXT_COLORS,
        };
        let input_focused = self.color_input.read(cx).is_focused(window);
        let eff_focus = self.effective_picker_focus(window, cx);
        let input_text = self.color_input.read(cx).text.clone();
        let preview_color = validate_hex_color(&input_text)
            .map(|h| self.color_picker.display_hsla(kind, &h, dark))
            .unwrap_or_else(|| self.color_picker.display_hsla(kind, &remembered, dark));

        let est_h = if open.error.is_some() { PICKER_H + 24.0 } else { PICKER_H };
        let est = size(px(PICKER_W), px(est_h));
        let viewport = self.popup_viewport(window);
        let avoid = self.popup_avoid(Popup::ColorPicker);
        let spec = color_picker_spec(open.anchor, est, viewport, &avoid);
        let keyboard = focus::visible(window);
        let sm = crate::shell_style::ui_scale().sm;

        let mut swatches = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(space::S1));
        for (ix, &(label, light_hex, dark_hex)) in palette.iter().enumerate() {
            let swatch_hex = if dark { dark_hex } else { light_hex };
            let swatch_bg = parse_css_color(swatch_hex)
                .map(rgba8_to_hsla)
                .unwrap_or(p.accent);
            let active = remembered.eq_ignore_ascii_case(light_hex);
            let swatch_focused = eff_focus == Some(PickerFocus::Swatch(ix)) && keyboard;
            let mut btn = div()
                .id(("color-swatch", ix))
                .relative()
                .flex_none()
                .size(px(24.0))
                .rounded(px(radius::SM))
                .cursor_pointer()
                .tooltip(Tooltip::text(label))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |e, _, window, cx| {
                    e.pick_color_and_close(Some(light_hex), window, cx);
                }));
            if active {
                // The remembered color: a muted frame around a smaller swatch.
                btn = frame_2(btn, p.muted).p(px(space::INSET_HAIR)).child(
                    div()
                        .size_full()
                        .rounded(px(radius::concentric(radius::SM, space::INSET_HAIR)))
                        .bg(swatch_bg),
                );
            } else {
                btn = btn.bg(swatch_bg);
            }
            if swatch_focused {
                btn = btn.child(focus::ring(radius::SM, Kind::Button));
            }
            swatches = swatches.child(btn);
        }

        let input_border = if open.error.is_some() {
            p.danger
        } else if input_focused {
            p.accent
        } else {
            p.line
        };

        let hover_bg = p.hover;
        let apply_focused = eff_focus == Some(PickerFocus::Apply);
        let apply_btn = div()
            .id("color-picker-apply")
            .relative()
            .flex_none()
            .h(px(crate::shell_style::ui_scale().row_h))
            .px(px(space::S2))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_size(px(sm.size))
            .line_height(px(sm.line_height))
            .text_color(p.ink)
            .when(apply_focused, |d| d.bg(hover_bg))
            .when(apply_focused && keyboard, |d| d.child(focus::ring(radius::SM, Kind::Button)))
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|e, _, window, cx| {
                let raw = e.color_input.read(cx).text.clone();
                e.pick_color_and_close(Some(&raw), window, cx);
            }))
            .child(t("应用"));

        let input_box = div()
            .relative()
            .flex_1()
            .min_w(px(64.0))
            .h(px(crate::shell_style::ui_scale().row_h))
            .child(
                div()
                    .size_full()
                    .px(px(space::S1))
                    .rounded(px(radius::SM))
                    .border_1()
                    .border_color(input_border)
                    .bg(p.bg)
                    .flex()
                    .items_center()
                    .child(self.color_input.clone()),
            );

        let custom_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(space::S1))
            .h(px(crate::shell_style::ui_scale().row_h))
            .child(
                div()
                    .flex_none()
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(p.ink)
                    .child(t("自定义")),
            )
            .child(
                div()
                    .flex_none()
                    .size(px(20.0))
                    .rounded(px(radius::SM))
                    .bg(preview_color),
            )
            .child(input_box)
            .child(apply_btn);

        let clear_label = match kind {
            PaintKind::Highlight => t("清除高亮"),
            PaintKind::Color => t("恢复默认颜色"),
        };
        let clear_focused = eff_focus == Some(PickerFocus::Clear);
        let clear_ink = p.ink;
        let clear_btn = div()
            .id("color-picker-clear")
            .relative()
            .w_full()
            .h(px(crate::shell_style::ui_scale().row_h))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_size(px(sm.size))
            .line_height(px(sm.line_height))
            .text_color(if clear_focused { clear_ink } else { p.muted })
            .when(clear_focused, |d| d.bg(hover_bg))
            .when(clear_focused && keyboard, |d| d.child(focus::ring(radius::SM, Kind::Button)))
            .hover(move |s| s.bg(hover_bg).text_color(clear_ink))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|e, _, window, cx| {
                e.pick_color_and_close(None, window, cx);
            }))
            .child(clear_label);

        let mut panel = div()
            .id("text-color-picker")
            .track_focus(&open.focus)
            .key_context("ColorPicker")
            .on_action(cx.listener(|e, _: &PickerLeft, w, cx| e.picker_move_horizontal(-1, w, cx)))
            .on_action(cx.listener(|e, _: &PickerRight, w, cx| e.picker_move_horizontal(1, w, cx)))
            .on_action(cx.listener(|e, _: &PickerUp, w, cx| e.picker_move_vertical(-1, w, cx)))
            .on_action(cx.listener(|e, _: &PickerDown, w, cx| e.picker_move_vertical(1, w, cx)))
            .on_action(cx.listener(|e, _: &PickerHome, w, cx| e.picker_home_end(false, w, cx)))
            .on_action(cx.listener(|e, _: &PickerEnd, w, cx| e.picker_home_end(true, w, cx)))
            .on_action(cx.listener(|e, _: &PickerTab, w, cx| e.picker_tab(1, w, cx)))
            .on_action(cx.listener(|e, _: &PickerShiftTab, w, cx| e.picker_tab(-1, w, cx)))
            .on_action(cx.listener(|e, _: &PickerConfirm, w, cx| e.picker_confirm(w, cx)))
            .on_action(cx.listener(|e, _: &PickerCancel, w, cx| e.close_color_picker(true, w, cx)))
            .on_action(cx.listener(|_, _: &PickerSwallow, _, _| {}))
            .min_w(px(PICKER_W))
            .p(px(space::S3))
            .rounded(px(radius::MD))
            .bg(p.paper)
            .text_color(p.ink)
            .font(ui_font(cx))
            .text_size(px(sm.size))
            .line_height(px(sm.line_height))
            .flex()
            .flex_col()
            .gap(px(space::S3))
            .child(swatches)
            .child(custom_row);

        if let Some(err) = open.error {
            panel = panel.child(
                div()
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(p.danger)
                    .child(err),
            );
        }

        panel = panel.child(clear_btn);
        Some(
            AnchoredOverlay::new(Popup::ColorPicker, &open.slot, spec)
                .track_bounds(open.bounds.clone(), "color-picker")
                .render(panel, cx),
        )
    }
}

#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    _arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    if cmd != "color-picker-focus" {
        return None;
    }
    let any: gpui::AnyWindowHandle = (*handle).into();
    let entity = match handle.entity(cx) {
        Ok(e) => e.clone(),
        Err(e) => return Some(Err(e)),
    };
    Some(
        cx.update_window(any, |_, window, cx| {
            let ed = entity.read(cx);
            let editor_focused = ed.focus.is_focused(window);
            match &ed.color_picker.open {
                Some(open) => {
                    let input_focused = ed.color_input.read(cx).is_focused(window);
                    let picker_focused = open.focus.is_focused(window);
                    let eff = ed.effective_picker_focus(window, cx);
                    Ok(format!(
                        "open focus={eff:?} input_focused={input_focused} picker_focused={picker_focused} editor_focused={editor_focused} remembered={}",
                        ed.color_picker.remembered(open.kind)
                    ))
                }
                None => Ok(format!(
                    "closed editor_focused={editor_focused} hl={} col={}",
                    ed.color_picker.remembered(PaintKind::Highlight),
                    ed.color_picker.remembered(PaintKind::Color)
                )),
            }
        })
        .map_err(|e| e.to_string())
        .and_then(|r| r),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floating;
    use gpui::point;

    const EDGE_MARGIN: f32 = layout::POPUP_CLAMP_MARGIN;

    #[test]
    fn color_picker_places_below_and_flips_or_clamps() {
        let vp = Bounds::new(point(px(0.0), px(0.0)), size(px(1000.0), px(780.0)));
        let sz = size(px(PICKER_W), px(PICKER_H));
        let place = |a: Bounds<Pixels>| floating::place_floating(color_picker_spec(a, sz, vp, &[])).origin;
        let gap = layout::POPUP_GAP;

        let mid = Bounds::new(point(px(200.0), px(200.0)), size(px(30.0), px(30.0)));
        assert_eq!(place(mid), point(px(200.0), px(230.0 + gap)));

        let bot = Bounds::new(point(px(200.0), px(720.0)), size(px(30.0), px(30.0)));
        assert_eq!(place(bot), point(px(200.0), px(720.0 - PICKER_H - gap)));

        let right = Bounds::new(point(px(920.0), px(200.0)), size(px(30.0), px(30.0)));
        assert_eq!(place(right), point(px(1000.0 - PICKER_W - EDGE_MARGIN), px(230.0 + gap)));
    }

    #[test]
    fn step_swatch_and_tab_cycle_all_palette_controls() {
        assert_eq!(step_swatch(0, 6, 1), 1);
        assert_eq!(step_swatch(0, 6, -1), 5);
        assert_eq!(step_swatch(5, 6, 1), 0);

        assert_eq!(step_picker_tab(PickerFocus::Swatch(2), 2, 1), PickerFocus::Input);
        assert_eq!(step_picker_tab(PickerFocus::Input, 2, 1), PickerFocus::Apply);
        assert_eq!(step_picker_tab(PickerFocus::Apply, 2, 1), PickerFocus::Clear);
        assert_eq!(step_picker_tab(PickerFocus::Clear, 2, 1), PickerFocus::Swatch(2));

        assert_eq!(step_picker_tab(PickerFocus::Swatch(4), 4, -1), PickerFocus::Clear);
        assert_eq!(step_picker_tab(PickerFocus::Clear, 4, -1), PickerFocus::Apply);
        assert_eq!(step_picker_tab(PickerFocus::Apply, 4, -1), PickerFocus::Input);
        assert_eq!(step_picker_tab(PickerFocus::Input, 4, -1), PickerFocus::Swatch(4));
    }

    #[test]
    fn characterize_color_picker_swatch_and_tab_edge_cases() {
        assert_eq!(step_swatch(0, 0, 1), 0);
        assert_eq!(step_swatch(0, 0, -1), 0);
        assert_eq!(step_swatch(0, 1, 1), 0);
        assert_eq!(step_swatch(0, 1, -1), 0);
        assert_eq!(step_swatch(9, 4, 1), 0);
        assert_eq!(step_swatch(9, 4, -1), 2);

        // Any active Swatch(ix) steps to Input forward and Clear backward, returning to last_swatch.
        assert_eq!(step_picker_tab(PickerFocus::Swatch(0), 3, 1), PickerFocus::Input);
        assert_eq!(step_picker_tab(PickerFocus::Swatch(0), 3, -1), PickerFocus::Clear);
        assert_eq!(step_picker_tab(PickerFocus::Clear, 3, 0), PickerFocus::Swatch(3));
    }

    #[test]
    #[cfg(feature = "shot")]
    fn the_whole_note_takes_highlight_and_text_colour_and_stays_selected() {
        use marklore_core::edit::{Caret, TextPath};
        // The note painted from its first to its last letter, as a selection would be.
        let painted = |src: &str, kind: PaintKind, color: Option<&str>| {
            let mut doc = marklore_core::Document::open(src);
            let end = doc.flat(&TextPath::top(1)).unwrap().text.len();
            let (s, e) = (Caret { path: TextPath::top(0), at: 0 }, Caret { path: TextPath::top(1), at: end });
            assert!(apply_paint_selection(&mut doc, &s, &e, kind, color));
            doc.save()
        };
        let src = "One\n\nTwo\n";
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), src, &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    e.move_to(e.caret.clone(), false, cx);
                    e.set_node_sel(None);
                    // The button.
                    assert!(e.apply_paint(PaintKind::Highlight, Some("#ffeb3b"), cx));
                    let highlighted = painted(src, PaintKind::Highlight, Some("#ffeb3b"));
                    assert_eq!(e.doc.save(), highlighted);
                    assert_eq!(e.node_selection(), Some(None));
                    // The picker.
                    let anchor = Bounds::new(point(px(0.0), px(0.0)), size(px(20.0), px(20.0)));
                    e.open_color_picker(PaintKind::Color, anchor, w, cx);
                    assert!(e.color_picker.open.is_some());
                    assert!(e.pick_color_and_close(Some("#e53935"), w, cx));
                    let coloured = painted(&highlighted, PaintKind::Color, Some("#e53935"));
                    assert_eq!(e.doc.save(), coloured);
                    assert_eq!(e.node_selection(), Some(None));
                    // Removing the colour.
                    assert!(e.apply_paint(PaintKind::Color, None, cx));
                    assert_eq!(e.doc.save(), painted(&coloured, PaintKind::Color, None));
                    assert_eq!(e.node_selection(), Some(None));
                });
            })
            .unwrap();
    }
}
